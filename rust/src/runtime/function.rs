use std::cell::RefCell;
use std::rc::Rc;
use crate::ast::Node;
use crate::bytecode::Program;
use crate::error::LangError;
use crate::runtime::collections;
use crate::runtime::context::{self, Context};
use crate::runtime::obj::{self, Obj, ObjData, Payload};
use crate::runtime::scope::{self, Scope};
use crate::runtime::types::Types;
use crate::runtime::world;
use crate::source::Source;
pub const MAX_RECURSION_DEPTH: usize = 1000;
#[derive(Clone)]
pub struct ArgData {
    pub name: String,
    pub type_name: Types,
    pub essential: bool,
    pub optional: bool,
    pub positional: bool,
    pub keyword: bool,

    pub default: Option<Obj>,
}
impl ArgData {

    pub fn essential(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            type_name: Types::single("any"),
            essential: true,
            optional: false,
            positional: false,
            keyword: false,
            default: Some(obj::null()),
        }
    }
}
pub struct Args {
    pub values: Vec<Obj>,
    pub names: Vec<String>,
}
impl Args {
    pub fn positional(values: Vec<Obj>) -> Self {
        Self { values, names: Vec::new() }
    }
    pub fn named(values: Vec<Obj>, mut names: Vec<String>) -> Self {

        while names.len() < values.len() {
            names.push(String::new());
        }
        Self { values, names }
    }
    fn count(&self) -> usize {
        self.values.len()
    }
}
pub enum Flow {
    Return(Obj),
    Propagate(Obj),

    Error(LangError),

    Panic(Obj),

    Break(usize, usize),

    Skip(usize, usize),
    Normal,
}
pub type FnCell = Rc<RefCell<FnData>>;
pub enum Body {

    Nodes(Rc<Vec<Node>>),

    Proto {
        index: usize,
        program: Rc<Program>,
    },

    Native(Rc<dyn Fn(&Scope) -> Obj>),
}
impl Clone for Body {
    fn clone(&self) -> Self {
        match self {
            Body::Nodes(n) => Body::Nodes(n.clone()),
            Body::Proto { index, program } => Body::Proto {
                index: *index,
                program: program.clone(),
            },
            Body::Native(f) => Body::Native(f.clone()),
        }
    }
}
pub struct FnData {
    pub name: Option<String>,
    pub args: Rc<RefCell<Vec<ArgData>>>,
    pub return_type: Types,
    pub closure: Context,
    pub property: Option<Obj>,
    pub body: Body,
    local_names_cache: RefCell<Option<Rc<Vec<String>>>>,
}
pub fn fn_cell(o: &Obj) -> Option<FnCell> {
    match obj::payload(o) {
        Payload::Func(c) => Some(c),
        _ => None,
    }
}
pub fn lfn(name: Option<String>, args: Vec<ArgData>, return_type: Types, body: Vec<Node>, closure: Context) -> Obj {
    obj::obj_new(
        "func",
        Payload::Func(Rc::new(RefCell::new(FnData {
            name,
            args: Rc::new(RefCell::new(args)),
            return_type,
            closure,
            property: None,
            body: Body::Nodes(Rc::new(body)),
            local_names_cache: RefCell::new(None),
        }))),
    )
}
pub fn proto_fn(
    name: Option<String>,
    args: Vec<ArgData>,
    return_type: Types,
    proto_index: usize,
    program: Rc<Program>,
    closure: Context,
) -> Obj {
    obj::obj_new(
        "func",
        Payload::Func(Rc::new(RefCell::new(FnData {
            name,
            args: Rc::new(RefCell::new(args)),
            return_type,
            closure,
            property: None,
            body: Body::Proto {
                index: proto_index,
                program,
            },
            local_names_cache: RefCell::new(None),
        }))),
    )
}
pub fn nfn(name: &str, args: Vec<ArgData>, host: Rc<dyn Fn(&Scope) -> Obj>) -> Obj {
    nfn_in(name, args, default_closure(), host)
}
pub fn nfn_in(name: &str, args: Vec<ArgData>, closure: Context, host: Rc<dyn Fn(&Scope) -> Obj>) -> Obj {
    obj::obj_new(
        "func",
        Payload::Func(Rc::new(RefCell::new(FnData {
            name: Some(name.to_owned()),
            args: Rc::new(RefCell::new(args)),
            return_type: Types::single("any"),
            closure,
            property: None,
            body: Body::Native(host),
            local_names_cache: RefCell::new(None),
        }))),
    )
}
pub fn default_closure() -> Context {
    context::new(scope::empty(), Rc::new(Source::new("", "")), context::new_frames())
}
pub fn set_property(fn_obj: &Obj, property: Option<Obj>) {
    if let Some(cell) = fn_cell(fn_obj) {
        cell.borrow_mut().property = property;
    }
}
pub fn bind_self(fn_obj: &Obj, receiver: &Obj) {
    {
        let mut d = fn_obj.borrow_mut();
        d.self_ = Some(receiver.clone());
        d.super_ = receiver.borrow().super_.clone();
    }
}
/// Interpreter bookkeeping for one Un call: the callee context/scope plus the
/// closure and pre-call depth needed to restore state in `end_call`. This is
/// neither a trace frame (`context::Frame`) nor an argument container (`Args`).
pub struct CallFrame {
    pub ctx: Context,
    pub scope: Scope,
    closure: Context,
    depth: usize,
}
enum Fatal {
    Error(LangError),
    Panic(Obj),
    Break,
    Skip,
}
pub fn begin_call(f: &Obj, args: &Args) -> Result<CallFrame, Obj> {
    let Some(cell) = fn_cell(f) else {
        return Err(obj::err(format!(
            "unsupported operand type(s) for (): '{}'",
            obj::type_name(f)
        )));
    };
    let closure = cell.borrow().closure.clone();
    let depth = context::call_depth(&closure);
    if depth >= world::max_recursion_depth() {
        return Err(obj::err("maximum recursion depth exceeded"));
    }
    let parent = { closure.borrow().scope.clone() };
    let scope = scope::new(Some(parent), true);
    let error = bind(f, &scope, args);
    if !obj::is_none(&error) {
        return Err(error);
    }
    context::set_call_depth(&closure, depth + 1);
    let (source, frames, trace) = {
        let c = closure.borrow();
        (c.source.clone(), c.frames.clone(), c.trace.clone())
    };
    let ctx = context::new(scope.clone(), source, frames);
    ctx.borrow_mut().trace = trace;
    Ok(CallFrame {
        ctx,
        scope,
        closure,
        depth,
    })
}
pub fn end_call(frame: &CallFrame, result: Obj) -> Obj {
    let mut result = result;

    while let Some(defer) = context::pop_defer(&frame.ctx) {
        match defer {
            context::Defer::Node(node) => {
                match world::execute(&frame.ctx, std::slice::from_ref(&node)) {
                    Flow::Return(v) | Flow::Propagate(v) => result = v,
                    _ => {}
                }
            }
            context::Defer::Proto { index, program } => {
                match world::execute_proto(&program, &frame.ctx, index) {

                    Flow::Return(v) => {
                        if !obj::is_none(&v) {
                            result = v;
                        }
                    }
                    Flow::Propagate(v) => result = v,
                    _ => {}
                }
            }
        }
    }
    while let Some(u) = context::pop_using(&frame.ctx) {
        obj::exit(&u);
    }
    context::set_call_depth(&frame.closure, frame.depth);
    result
}
pub fn arg_count(f: &Obj) -> usize {
    let Some(cell) = fn_cell(f) else {
        return 0;
    };
    let args = cell.borrow().args.clone();
    let list = args.borrow();
    list.iter()
        .filter(|arg| arg.name != "self" && arg.name != "super")
        .count()
}
pub fn fn_call(f: &Obj, args: &Args) -> Obj {    let Some(cell) = fn_cell(f) else {
        return obj::err(format!(
            "unsupported operand type(s) for (): '{}'",
            obj::type_name(f)
        ));
    };
    let (closure, host) = {
        let cell = cell.borrow();
        let closure = cell.closure.clone();
        let host = match &cell.body {
            Body::Native(g) => Some(g.clone()),
            _ => None,
        };
        (closure, host)
    };
    if let Some(host) = host {
        let depth = context::call_depth(&closure);
        context::set_call_depth(&closure, depth + 1);
        if depth >= world::max_recursion_depth() {
            context::set_call_depth(&closure, depth);
            return obj::err("maximum recursion depth exceeded");
        }
        let parent = context::scope(&closure);
        let scope = scope::new(Some(parent), true);
        let error = bind_with_cell(&cell, f, &scope, args);
        if !obj::is_none(&error) {
            context::set_call_depth(&closure, depth);
            return error;
        }
        let value = host(&scope);
        context::set_call_depth(&closure, depth);
        return value;
    }
    if let Some(result) = match &cell.borrow().body {
        Body::Proto { index, program } => {
            let bound = f.borrow().self_.clone();
            // A bare function value cannot be represented by the JIT (it lowers
            // to the i64 call-candidate sentinel), so such programs must stay
            // on the interpreter for both call paths.
            if crate::vm::jit_value_safe(program) {
                crate::jit_fast::try_call_jit(program, *index, args, bound)
            } else {
                None
            }
        }
        _ => None,
    } {
        return result;
    }
    let frame = match begin_call(f, args) {
        Ok(frame) => frame,
        Err(error) => return error,
    };

    let body = cell.borrow().body.clone();
    let outcome = match &body {
        Body::Nodes(n) => {
            let nodes = n.clone();
            Ok(match world::execute(&frame.ctx, &nodes) {
                Flow::Return(v) => v,
                Flow::Propagate(e) => e,
                _ => obj::none(),
            })
        }
        Body::Proto { index, program } => {
            let index = *index;
            match world::execute_proto(program, &frame.ctx, index) {
                Flow::Return(v) => Ok(v),
                Flow::Propagate(e) => Ok(e),
                Flow::Normal => Ok(obj::none()),

                Flow::Error(e) => Err(Fatal::Error(e)),
                Flow::Panic(o) => Err(Fatal::Panic(o)),
                Flow::Break(_, _) => Err(Fatal::Break),
                Flow::Skip(_, _) => Err(Fatal::Skip),
            }
        }
        Body::Native(_) => unreachable!(),
    };
    let result = match outcome {
        Ok(value) => value,
        Err(Fatal::Error(e)) => obj::err(e.message),
        Err(Fatal::Panic(o)) => o,
        Err(Fatal::Break) => obj::err("'break' outside loop"),
        Err(Fatal::Skip) => obj::err("'skip' outside loop"),
    };
    end_call(&frame, result)
}
thread_local! {
    static EMPTY_NAMES: Rc<Vec<String>> = Rc::new(Vec::new());
}
pub fn fn_local_names(cell: &FnCell) -> Rc<Vec<String>> {
    {
        let c = cell.borrow();
        let cache = c.local_names_cache.borrow_mut().take();
        if let Some(cache) = cache {
            *c.local_names_cache.borrow_mut() = Some(cache.clone());
            return cache;
        }
    }
    let computed = {
        let c = cell.borrow();
        match &c.body {
            Body::Proto { index, program } => {
                let proto = &program.protos[*index];
                if proto.locals.is_empty() {
                    Rc::new(Vec::new())
                } else {
                    let names: Vec<String> = proto
                        .locals
                        .iter()
                        .map(|&pi| program.names[proto.names[pi]].clone())
                        .collect();
                    Rc::new(names)
                }
            }
            _ => c_empty_names(),
        }
    };
    *cell.borrow_mut().local_names_cache.borrow_mut() = Some(computed.clone());
    computed
}
fn c_empty_names() -> Rc<Vec<String>> {
    EMPTY_NAMES.with(|e| e.clone())
}

pub fn bind(f: &Obj, scope: &Scope, args: &Args) -> Obj {
    let Some(cell) = fn_cell(f) else {
        return obj::none();
    };
    bind_with_cell(&cell, f, scope, args)
}
fn bind_with_cell(cell: &FnCell, f: &Obj, scope: &Scope, args: &Args) -> Obj {
    {
        let names = fn_local_names(&cell);
        if !names.is_empty() {
            scope::preseed_slots(scope, &names);
        }
    }
    let property = cell.borrow().property.clone();
    let (self_, super_) = {
        let fb = f.borrow();
        (
            fb.self_.clone().unwrap_or_else(obj::none),
            fb.super_.clone().unwrap_or_else(obj::none),
        )
    };
    scope::set_local(scope, "self", self_.clone());
    scope::set_local(scope, "super", super_.clone());
    if let Some(prop) = property {
        scope::set_local(scope, "field", field_ref(&self_, &prop));
    }
    if let Some(result) = try_bind_simple_positional_with_cell(cell, f, scope, args) {
        return result;
    }
    let arg_list = cell.borrow().args.clone();
    let (values, names) = unpack_args(args);
    let mut positional: Vec<Obj> = Vec::new();
    let mut keyword: Vec<(String, Obj)> = Vec::new();
    for i in 0..values.len() {
        let name = names[i].clone();
        if name.is_empty() {
            positional.push(values[i].clone());
            continue;
        }
        if keyword.iter().any(|(k, _)| *k == name) {
            return obj::err(format!("multiple values for argument '{name}'"));
        }
        keyword.push((name, values[i].clone()));
    }
    let mut pos_index = 0usize;
    let mut star: Option<ArgData> = None;
    let mut kw: Option<ArgData> = None;
    let mut keyword_only = false;
    {
        let list = arg_list.borrow();
        for arg in list.iter() {
            if arg.name == "self" || arg.name == "super" {
                continue;
            }
            if arg.positional {
                star = Some(arg.clone());
                keyword_only = true;
                continue;
            }
            if arg.keyword {
                kw = Some(arg.clone());
                continue;
            }
            let value = if !keyword_only && pos_index < positional.len() {
                let v = positional[pos_index].clone();
                pos_index += 1;
                v
            } else if let Some(idx) = keyword.iter().position(|(k, _)| *k == arg.name) {
                keyword.remove(idx).1
            } else if !arg.essential {
                arg.default.clone().unwrap_or_else(obj::none)
            } else {
                return obj::err(format!("missing required argument '{}'", arg.name));
            };
            scope::set_local(scope, &arg.name, value);
        }
    }
    match star {
        Some(s) => {
            let rest = positional[pos_index..].to_vec();
            scope::set_local(scope, &s.name, collections::tup(rest, Vec::new()));
        }
        None => {
            if pos_index < positional.len() {
                return obj::err("too many positional arguments");
            }
        }
    }
    match kw {
        Some(k) => {
            let entries: Vec<(Obj, Obj)> =
                keyword.into_iter().map(|(name, v)| (obj::str(&name), v)).collect();
            scope::set_local(scope, &k.name, collections::dict(entries));
        }
        None => {
            if !keyword.is_empty() {
                return obj::err(format!("unexpected keyword argument '{}'", keyword[0].0));
            }
        }
    }
    obj::none()
}
fn try_bind_simple_positional_with_cell(
    cell: &FnCell,
    _f: &Obj,
    scope: &Scope,
    args: &Args,
) -> Option<Obj> {
    for i in 0..args.count() {
        if args.names.get(i).is_some_and(|n| !n.is_empty())
            || matches!(obj::payload(&args.values[i]), Payload::Spread(..))
        {
            return None;
        }
    }
    let arg_list = cell.borrow().args.clone();
    let mut bindable = 0usize;
    {
        let list = arg_list.borrow();
        for arg in list.iter() {
            if arg.name == "self" || arg.name == "super" {
                continue;
            }
            if arg.positional || arg.keyword {
                return None;
            }
            if bindable < args.count() {
                scope::set_local(scope, &arg.name, args.values[bindable].clone());
                bindable += 1;
                continue;
            }
            if !arg.essential {
                scope::set_local(scope, &arg.name, arg.default.clone().unwrap_or_else(obj::none));
                bindable += 1;
                continue;
            }
            return Some(obj::err(format!("missing required argument '{}'", arg.name)));
        }
    }
    if args.count() > bindable {
        return Some(obj::err("too many positional arguments"));
    }
    Some(obj::none())
}
pub fn unpack_args(args: &Args) -> (Vec<Obj>, Vec<String>) {
    let mut values: Vec<Obj> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for i in 0..args.count() {
        match obj::payload(&args.values[i]) {
            Payload::Spread(items) => {
                for v in items.iter() {
                    values.push(v.clone());
                    names.push(args.names.get(i).cloned().unwrap_or_default());
                }
            }
            _ => {
                values.push(args.values[i].clone());
                names.push(args.names.get(i).cloned().unwrap_or_default());
            }
        }
    }
    (values, names)
}
pub fn fn_repr(f: &Obj) -> String {
    let cell = fn_cell(f).expect("func payload");
    let list = cell.borrow().args.clone();
    let list = list.borrow();
    let args = list
        .iter()
        .map(|a| format!("{}: {}", a.name, a.type_name.display()))
        .collect::<Vec<_>>()
        .join(", ");
    let ret = display_return_type(&cell.borrow()).display().to_string();
    let name = cell.borrow().name.clone().unwrap_or_default();
    format!("fn {name}({args}) -> {ret}")
}
/// Byte index of the first top-level `->` (bracket depth 0) in `text`.
fn top_level_return_arrow(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth: usize = 0;
    let mut i = 0;
    while i + 1 < bytes.len() {
        match bytes[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b'-' if depth == 0 && bytes[i + 1] == b'>' => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

/// `fn foo(a: int) -> int` yields `int`. A second top-level `->` (an expression
/// body on the same line) and arrows nested inside a type (`func(int) -> int`)
/// are ignored so the result is always the declared return type text.
fn declared_return_text(line: &str) -> Option<&str> {
    let start = top_level_return_arrow(line)? + 2;
    let rest = &line[start..];
    let end = top_level_return_arrow(rest).unwrap_or(rest.len());
    let text = rest[..end].trim();
    (!text.is_empty()).then_some(text)
}

/// NRT renders only `int`, `float`, `bool` and `any` (`kind_name` in
/// `nrt/src/closure.rs`); every object-handle type collapses to `any`. The VM
/// must use the same vocabulary for byte-identical output.
fn nrt_display_type(text: &str) -> Types {
    match text.trim() {
        "int" => Types::single("int"),
        "float" => Types::single("float"),
        "bool" => Types::single("bool"),
        _ => Types::single("any"),
    }
}

fn is_any(t: &Types) -> bool {
    matches!(t, Types::Single(n) if &**n == "any")
}

fn declared_function_name(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix("fn ")?;
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    (!rest[..end].is_empty()).then_some(&rest[..end])
}

/// Locate the `fn <name>` declaration line near `probe`. `fn_span` covers the
/// whole function and is the primary anchor; the earliest `source_map` entry
/// is the fallback for `.unbc` programs, where `fn_span` is not serialised.
fn declared_line(source: &Source, probe: usize, name: &str) -> Option<String> {
    let mut pos = probe.min(source.code.len());
    while pos > 0 && source.code.get(pos - 1) != Some(&'\n') {
        pos -= 1;
    }
    for _ in 0..4 {
        let line = source.get_line_text(pos);
        if declared_function_name(&line) == Some(name) {
            return Some(line);
        }
        if pos == 0 {
            break;
        }
        pos -= 1;
        while pos > 0 && source.code.get(pos - 1) != Some(&'\n') {
            pos -= 1;
        }
    }
    None
}

/// The VM stores `any` as the runtime return type of every compiled function,
/// while plain builds render the compiled return kind. Recover the declared
/// return type from the function's source declaration so `io.write(fn_value)`
/// is byte-identical across VM / `un native` / plain `un build`. This touches
/// the display string only: `ObjData`/`Payload` stay unchanged.
fn display_return_type(cell: &FnData) -> Types {
    if !is_any(&cell.return_type) {
        return cell.return_type.clone();
    }
    let Some(name) = cell.name.as_deref() else {
        return cell.return_type.clone();
    };
    // Lambdas and synthesised protos have no declared return annotation.
    if name.is_empty() || name == "lambda" || name.starts_with("__") {
        return cell.return_type.clone();
    }
    let Body::Proto { index, program } = &cell.body else {
        return cell.return_type.clone();
    };
    let Some(proto) = program.protos.get(*index) else {
        return cell.return_type.clone();
    };
    // `.unbc` images carry the declared annotation on the proto itself, so it
    // is the primary source: it is available even when `fn_span` was dropped
    // by serialisation or the image has no embedded source at all. The text is
    // interned in `Program::names`, and `nrt_display_type` keeps the exact same
    // vocabulary as the source-text fallback below (and NRT's `kind_name`).
    if let Some(text) = proto
        .declared_ret
        .and_then(|name_index| program.names.get(name_index))
    {
        return nrt_display_type(text);
    }
    let probe = proto
        .fn_span
        .map(|s| s.0)
        .or_else(|| proto.source_map.iter().map(|(start, _)| *start).min());
    let Some(probe) = probe else {
        return cell.return_type.clone();
    };
    let source = context::source(&cell.closure);
    let Some(line) = declared_line(&source, probe, name) else {
        return cell.return_type.clone();
    };
    match declared_return_text(&line) {
        Some(text) => nrt_display_type(text),
        None => cell.return_type.clone(),
    }
}

pub fn fn_to_str(f: &Obj) -> String {
    let cell = fn_cell(f).expect("func payload");
    let list = cell.borrow().args.clone();
    let list = list.borrow();
    let args = list
        .iter()
        .map(|a| a.type_name.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let ret = display_return_type(&cell.borrow()).display();
    format!("fn({args}) -> {ret}")
}
pub fn fn_clone(f: &Obj) -> Obj {
    let Some(cell) = fn_cell(f) else {
        return obj::plain(obj::type_name(f));
    };
    let data = {
        let c = cell.borrow();
        let cache = c.local_names_cache.borrow_mut().take();
        let result = FnData {
            name: c.name.clone(),
            args: c.args.clone(),
            return_type: c.return_type.clone(),
            closure: c.closure.clone(),
            property: c.property.clone(),
            body: c.body.clone(),
            local_names_cache: RefCell::new(cache.clone()),
        };
        *c.local_names_cache.borrow_mut() = cache;
        result
    };
    let src = f.borrow();
    let created = ObjData {
        type_name: src.type_name.clone(),
        self_: src.self_.clone(),
        super_: src.super_.clone(),
        parents: src.parents.clone(),
        members: src.members.clone(),
        annotations: src.annotations.clone(),
        types: std::cell::RefCell::new(None),
        payload: Payload::Func(Rc::new(RefCell::new(data))),
    };
    Rc::new(RefCell::new(created))
}
pub fn is_func(o: &Obj) -> bool {
    matches!(obj::payload(o), Payload::Func(..))
}
pub fn is_callable(o: &Obj) -> bool {
    matches!(obj::payload(o), Payload::Func(..) | Payload::TObj(..))
}
pub type PropCell = Rc<RefCell<PropData>>;
pub struct PropData {
    pub name: String,

    pub backing: String,
    pub default: Obj,
    pub getter: Option<Obj>,
    pub setter: Option<Obj>,
}
pub fn property(name: &str) -> Obj {
    property_with(name, None, None, obj::none())
}
pub fn property_with(
    name: &str,
    getter: Option<Obj>,
    setter: Option<Obj>,
    default: Obj,
) -> Obj {
    obj::obj_new(
        "obj",
        Payload::Property(Rc::new(RefCell::new(PropData {
            name: name.to_owned(),
            backing: format!("${name}"),
            default,
            getter,
            setter,
        }))),
    )
}
pub fn prop_cell(o: &Obj) -> Option<PropCell> {
    match obj::payload(o) {
        Payload::Property(p) => Some(p),
        _ => None,
    }
}
pub fn set_prop_default(prop: &Obj, value: Obj) {
    if let Some(cell) = prop_cell(prop) {
        cell.borrow_mut().default = value;
    }
}
pub fn set_prop_getter(prop: &Obj, getter: Obj) {
    if let Some(cell) = prop_cell(prop) {
        cell.borrow_mut().getter = Some(getter);
    }
}
pub fn set_prop_setter(prop: &Obj, setter: Obj) {
    if let Some(cell) = prop_cell(prop) {
        cell.borrow_mut().setter = Some(setter);
    }
}
pub fn prop_get(prop: &Obj, instance: &Obj) -> Obj {
    let cell = prop_cell(prop).expect("property payload");
    let getter = cell.borrow().getter.clone();
    if let Some(getter) = getter {
        accessor_bind(&getter, instance, prop);
        return fn_call(&getter, &Args::positional(Vec::new()));
    }
    prop_read(prop, instance)
}
pub fn prop_set(prop: &Obj, instance: &Obj, value: Obj) -> Obj {
    let cell = prop_cell(prop).expect("property payload");
    let setter = cell.borrow().setter.clone();
    if let Some(setter) = setter {
        accessor_bind(&setter, instance, prop);
        return fn_call(&setter, &Args::positional(vec![value]));
    }
    prop_write(prop, instance, &value);
    value
}
fn accessor_bind(accessor: &Obj, instance: &Obj, prop: &Obj) {
    bind_self(accessor, instance);
    set_property(accessor, Some(prop.clone()));
}
pub fn prop_read(prop: &Obj, instance: &Obj) -> Obj {
    let cell = prop_cell(prop).expect("property payload");
    let backing = cell.borrow().backing.clone();
    let default = cell.borrow().default.clone();
    if let Some(v) = obj::member(instance, &backing) {
        return v;
    }
    let initial = obj::clone_obj(&default);
    obj::member_set(instance, &backing, &initial);
    initial
}
pub fn prop_write(prop: &Obj, instance: &Obj, value: &Obj) {
    let cell = prop_cell(prop).expect("property payload");
    let backing = cell.borrow().backing.clone();
    obj::member_set(instance, &backing, value);
}
pub fn prop_name(prop: &Obj) -> String {
    prop_cell(prop).map(|c| c.borrow().name.clone()).unwrap_or_default()
}
pub fn prop_repr(prop: &Obj) -> String {
    format!("<property {}>", prop_name(prop))
}
pub fn is_property(o: &Obj) -> bool {
    matches!(obj::payload(o), Payload::Property(..))
}
pub type FieldCell = Rc<RefCell<FieldData>>;
pub struct FieldData {
    pub owner: Obj,
    pub prop: Obj,
}
pub fn field_ref(owner: &Obj, prop: &Obj) -> Obj {
    obj::obj_new(
        "any",
        Payload::FieldRef(Rc::new(RefCell::new(FieldData {
            owner: owner.clone(),
            prop: prop.clone(),
        }))),
    )
}
pub fn field_cell(o: &Obj) -> Option<FieldCell> {
    match &*obj::payload_ref(o) {
        Payload::FieldRef(f) => Some(f.clone()),
        _ => None,
    }
}
pub fn field_get(field: &Obj) -> Obj {
    let cell = field_cell(field).expect("field payload");
    let (owner, prop) = {
        let f = cell.borrow();
        (f.owner.clone(), f.prop.clone())
    };
    prop_read(&prop, &owner)
}
pub fn field_set(field: &Obj, value: &Obj) {
    let cell = field_cell(field).expect("field payload");
    let (owner, prop) = {
        let f = cell.borrow();
        (f.owner.clone(), f.prop.clone())
    };
    prop_write(&prop, &owner, value);
}
pub fn is_field_ref(o: &Obj) -> bool {
    matches!(&*obj::payload_ref(o), Payload::FieldRef(..))
}
#[cfg(test)]
mod tests;
