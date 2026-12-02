use crate::ast::{Const, Node, NodeKind};
use crate::error::LangError;
use crate::source::Source;
use crate::token::TokenType;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

const MAX_ERRORS: usize = 50;
const MAX_ALIAS_DEPTH: usize = 8;

/// FE-01 adds `NodeKind::{TypeAlias, Guard, OrPattern, Bytes}` in parallel.
/// This worktree does not own `ast.rs`, so matching the derived `Debug` name
/// keeps this module source-compatible both before and after those variants
/// land (and avoids depending on their exact discriminants).
fn kind_is(node: &Node, name: &str) -> bool {
    format!("{:?}", node.kind) == name
}


#[derive(Clone, PartialEq)]
pub enum Ty {
    Int,
    Float,
    Bool,
    Str,
    /// Binary byte string produced by `bytes.*` / `fs.read_bytes` (NAT-07).
    /// It is a distinct static type so binary data is not silently treated as
    /// `str` or `list[int]`. Runtime representation is owned by RT-03/NAT-07.
    Bytes,
    None_,
    List(Rc<Ty>),
    Dict(Rc<Ty>, Rc<Ty>),
    Set(Rc<Ty>),
    Tuple(Rc<[Ty]>),
    Union(Rc<[Ty]>),
    Any,
    /// A function type parameter. `id` is unique per declaration; two
    /// declarations both naming their parameter `T` never compare equal.
    Generic { id: u32, name: Rc<str> },
    Class(Rc<str>),
    Func {
        params: Rc<[Ty]>,
        names: Rc<[String]>,
        ret: Rc<Ty>,
        /// Minimum number of arguments (trailing params may have defaults).
        required: usize,
    },
    Unknown,
}

impl Ty {
    fn list(elem: Ty) -> Ty {
        Ty::List(Rc::new(elem))
    }
    fn dict(k: Ty, v: Ty) -> Ty {
        Ty::Dict(Rc::new(k), Rc::new(v))
    }
    fn tuple(items: Vec<Ty>) -> Ty {
        Ty::Tuple(items.into())
    }
    pub fn union(members: Vec<Ty>) -> Ty {
        let mut flat: Vec<Ty> = Vec::new();
        for member in members {
            match member {
                Ty::Union(inner) => flat.extend(inner.iter().cloned()),
                other => flat.push(other),
            }
        }
        if flat.iter().any(|t| matches!(t, Ty::Any)) {
            return Ty::Any;
        }
        let mut uniq: Vec<Ty> = Vec::new();
        for t in flat {
            if !uniq.contains(&t) {
                uniq.push(t);
            }
        }
        match uniq.len() {
            0 => Ty::None_,
            1 => uniq.pop().unwrap(),
            _ => {
                uniq.sort_by_key(type_sort_key);
                Ty::Union(uniq.into())
            }
        }
    }
    pub fn display(&self) -> String {
        match self {
            Ty::Int => "int".to_string(),
            Ty::Float => "float".to_string(),
            Ty::Bool => "bool".to_string(),
            Ty::Str => "str".to_string(),
            Ty::Bytes => "bytes".to_string(),
            Ty::None_ => "none".to_string(),
            Ty::List(item) => format!("list[{}]", item.display()),
            Ty::Dict(k, v) => format!("dict[{}, {}]", k.display(), v.display()),
            Ty::Set(item) => format!("set[{}]", item.display()),
            Ty::Tuple(items) => {
                let inner = items
                    .iter()
                    .map(|t| t.display())
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("tuple[{inner}]")
            }
            Ty::Union(members) => members
                .iter()
                .map(|t| t.display())
                .collect::<Vec<_>>()
                .join(" | "),
            Ty::Any => "any".to_string(),
            Ty::Generic { name, .. } => name.to_string(),
            Ty::Class(name) => name.to_string(),
            Ty::Func { params, ret, .. } => {
                let inner = params
                    .iter()
                    .map(|t| t.display())
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("fn({inner}) -> {}", ret.display())
            }
            Ty::Unknown => "<unknown>".to_string(),
        }
    }
    fn is_numeric(&self) -> bool {
        matches!(self, Ty::Int | Ty::Float | Ty::Any | Ty::Generic { .. })
    }
    fn is_integer_ish(&self) -> bool {
        matches!(self, Ty::Int | Ty::Any)
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.display())
    }
}

impl fmt::Debug for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.display())
    }
}

fn type_sort_key(t: &Ty) -> String {
    t.display()
}


#[derive(Clone, Debug)]
pub struct FnSig {
    pub name: String,
    pub params: Vec<Ty>,
    pub param_names: Vec<String>,
    pub ret: Ty,
    pub required: usize,
    pub is_method: bool,
    pub receiver: usize,
    pub variadic: bool,
}

#[derive(Clone)]
pub struct FnCheck {
    pub sig: FnSig,
    pub locals: Vec<(String, Ty)>,
    pub local_types: HashMap<String, Ty>,
}

/// Concrete type arguments inferred at one call site of a generic function.
#[derive(Clone, Debug)]
pub struct CallInstance {
    pub callee: String,
    pub type_args: Vec<Ty>,
    /// Values of `const` type parameters, aligned with `type_args`. `None`
    /// marks an ordinary (type-only) parameter. Kept out-of-band so the `Ty`
    /// enum and its exhaustive consumers (natcode, TIR) stay unchanged.
    pub const_args: Vec<Option<i64>>,
}

#[derive(Default)]
pub struct CheckedProgram {
    pub sigs: HashMap<String, FnSig>,
    pub classes: HashMap<String, ClassInfo>,
    pub aliases: HashMap<String, Ty>,
    pub functions: Vec<FnCheck>,
    pub fn_by_span: HashMap<usize, usize>,
    /// Type parameters per generic function, in declaration order.
    pub fn_generics: HashMap<String, Vec<(String, u32)>>,
    /// Type-variable id -> bound name (`numeric`, `int`, `str`, class name, ...).
    pub generic_bounds: HashMap<u32, String>,
    /// Type-variable ids declared with a `const` bound (`[N: const int]`).
    /// Their values are carried by `CallInstance::const_args`, not by `Ty`.
    pub const_generics: HashSet<u32>,
    /// Inferred instantiations, keyed by the call node's source start offset.
    pub call_instances: HashMap<usize, CallInstance>,
    /// Top-level `enum Name` declarations (D-096/D-097 variant patterns).
    pub enums: Vec<String>,
}

/// Static information for an `enum Name[T]` with data-carrying variants.
#[derive(Clone, Default)]
struct EnumInfo {
    generics: Vec<(String, u32)>,
    /// Data-carrying variants (`NAME: Ty`), which are constructor functions.
    variants: HashMap<String, Ty>,
    /// Plain / explicitly valued variants (`NAME`, `NAME = 5`), which are Int
    /// values at runtime. Used to type `Enum.NAME` value references as `int`
    /// instead of `any`, matching the VM and the no-VM native build.
    value_variants: HashSet<String>,
}

#[derive(Clone, Default)]
pub struct ClassInfo {
    /// Class type parameters, in declaration order.
    pub generics: Vec<(String, u32)>,
    pub fields: HashMap<String, Ty>,
    pub methods: HashMap<String, Ty>,
    pub bases: Vec<String>,
    pub has_getattr: bool,
    pub setters: Vec<String>,
    pub ctor_params: Vec<(String, Ty)>,
    pub ctor_required: usize,
    /// Declared field order (positional ctor argument order).
    pub field_order: Vec<String>,
}




#[derive(Clone)]
struct DeclFn<'a> {
    name: String,
    node: &'a Node,
    is_method: bool,
    class_name: Option<String>,
}

/// Options for static checking. The default preserves the established
/// behaviour (`un check`, `un native`, `un obj`, LSP, playground). `un build`
/// opts into `forbid_dynamic` so a compiled executable has no dynamic escapes.
#[derive(Default, Clone, Copy)]
pub struct CheckOptions {
    pub forbid_dynamic: bool,
}

/// Signature of a synthetic method on a native handle class (`http_client`,
/// `web_socket`). These classes are not declared in Un source; the native
/// dispatch table owns their implementations.
fn native_method(params: &[Ty], names: &[&str], ret: Ty) -> Ty {
    Ty::Func {
        params: Rc::from(params),
        names: Rc::from(names.iter().map(|n| (*n).to_string()).collect::<Vec<_>>()),
        ret: Rc::new(ret),
        required: params.len(),
    }
}

/// Synthetic handle classes backed by the cooperative `flow` shim (NRT tag
/// 16). Their methods are typed here but dispatched through
/// `("flow", "<kind>.<method>")` at runtime, never through a class registry.
fn is_flow_class(name: &str) -> bool {
    matches!(name, "lock" | "pool" | "future" | "atomic_int" | "atomic_bool")
}

fn native_handle_classes() -> HashMap<String, ClassInfo> {
    let mut out = HashMap::new();
    let str_ = Ty::Str;
    let int = Ty::Int;
    let bool_ = Ty::Bool;
    let none = Ty::None_;
    let mut http = ClassInfo::default();
    http.methods.insert(
        "set_header".into(),
        native_method(&[str_.clone(), str_.clone()], &["key", "value"], none.clone()),
    );
    http.methods
        .insert("clear_headers".into(), native_method(&[], &[], none.clone()));
    for name in ["get", "delete"] {
        http.methods
            .insert(name.into(), native_method(&[str_.clone()], &["url"], str_.clone()));
    }
    for name in ["post", "put", "patch"] {
        http.methods.insert(
            name.into(),
            native_method(&[str_.clone(), str_.clone()], &["url", "body"], str_.clone()),
        );
    }
    http.methods
        .insert("head".into(), native_method(&[str_.clone()], &["url"], int.clone()));
    http.methods.insert(
        "options".into(),
        native_method(&[str_.clone()], &["url"], Ty::list(Ty::Str)),
    );
    out.insert("http_client".into(), http);

    let mut ws = ClassInfo::default();
    ws.methods.insert(
        "send".into(),
        native_method(&[str_.clone()], &["text"], none.clone()),
    );
    ws.methods
        .insert("receive".into(), native_method(&[], &[], str_.clone()));
    ws.methods
        .insert("close".into(), native_method(&[], &[], none));
    ws.methods
        .insert("is_open".into(), native_method(&[], &[], bool_));
    out.insert("web_socket".into(), ws);

    // Cooperative `flow`/`atomic` handles. Only the method return types are
    // significant: `check_call` keeps flow calls permissive because
    // `pool.map`/`submit` take rest arguments and these values used to be
    // typed as `any` before NRT gained the tag-16 shim.
    let mut lock = ClassInfo::default();
    lock.methods.insert(
        "acquire".into(),
        native_method(&[], &[], Ty::Class(Rc::from("lock"))),
    );
    lock.methods
        .insert("try_acquire".into(), native_method(&[], &[], Ty::Bool));
    lock.methods.insert(
        "release".into(),
        native_method(&[], &[], Ty::Class(Rc::from("lock"))),
    );
    lock.methods
        .insert("dispose".into(), native_method(&[], &[], Ty::None_));
    out.insert("lock".into(), lock);

    let mut pool = ClassInfo::default();
    pool.methods.insert(
        "map".into(),
        native_method(&[Ty::Any], &["vargs"], Ty::list(Ty::Int)),
    );
    pool.methods.insert(
        "submit".into(),
        native_method(&[Ty::Any], &["args"], Ty::Class(Rc::from("future"))),
    );
    pool.methods
        .insert("close".into(), native_method(&[], &[], Ty::None_));
    out.insert("pool".into(), pool);

    let mut future = ClassInfo::default();
    future.methods
        .insert("value".into(), native_method(&[], &[], Ty::Any));
    future.methods
        .insert("wait".into(), native_method(&[], &[], Ty::Any));
    out.insert("future".into(), future);

    let mut atomic_int = ClassInfo::default();
    atomic_int
        .methods
        .insert("get".into(), native_method(&[], &[], Ty::Int));
    atomic_int.methods.insert(
        "set".into(),
        native_method(&[Ty::Int], &["value"], Ty::None_),
    );
    atomic_int.methods.insert(
        "add".into(),
        native_method(&[Ty::Int], &["value"], Ty::Int),
    );
    atomic_int
        .methods
        .insert("inc".into(), native_method(&[], &[], Ty::Int));
    atomic_int
        .methods
        .insert("dec".into(), native_method(&[], &[], Ty::Int));
    atomic_int.methods.insert(
        "exchange".into(),
        native_method(&[Ty::Int], &["value"], Ty::Int),
    );
    atomic_int.methods.insert(
        "compare_and_swap".into(),
        native_method(&[Ty::Int, Ty::Int], &["expected", "newValue"], Ty::Bool),
    );
    out.insert("atomic_int".into(), atomic_int);

    let mut atomic_bool = ClassInfo::default();
    atomic_bool
        .methods
        .insert("get".into(), native_method(&[], &[], Ty::Bool));
    atomic_bool.methods.insert(
        "set".into(),
        native_method(&[Ty::Bool], &["value"], Ty::None_),
    );
    atomic_bool.methods.insert(
        "exchange".into(),
        native_method(&[Ty::Bool], &["value"], Ty::Bool),
    );
    atomic_bool.methods.insert(
        "compare_and_swap".into(),
        native_method(&[Ty::Bool, Ty::Bool], &["expected", "newValue"], Ty::Bool),
    );
    out.insert("atomic_bool".into(), atomic_bool);
    out
}

pub struct Checker<'a> {
    source: &'a Source,
    root: &'a Node,
    strict_dynamic: bool,
    errors: Vec<LangError>,
    aliases: HashMap<String, Ty>,
    /// Textual right-hand side of each alias, keyed by alias name. `aliases`
    /// stores the resolved `Ty` (both `i32` and `u32` collapse to `Ty::Int`),
    /// which cannot carry the width needed for a range check; this parallel
    /// table keeps the original spelling so alias chains resolve to the same
    /// bounds as the spelled-out annotation.
    alias_text: HashMap<String, String>,
    functions: Vec<DeclFn<'a>>,
    classes: HashMap<String, ClassInfo>,
    class_order: Vec<String>,
    globals: HashMap<String, Ty>,
    import_names: Vec<String>,
    enums: Vec<String>,
    enum_infos: HashMap<String, EnumInfo>,
    current_ret: Option<Ty>,
    fn_sigs: HashMap<String, FnSig>,
    sigs_by_span: HashMap<usize, FnSig>,
    /// Type parameters of each declared function, keyed by function name.
    fn_generics: HashMap<String, Vec<(String, u32)>>,
    generic_bounds: HashMap<u32, String>,
    const_generics: HashSet<u32>,
    /// Type parameters currently in scope while parsing annotations/checking a body.
    active_generics: HashMap<String, u32>,
    next_generic_id: u32,
    call_instances: HashMap<usize, CallInstance>,
    /// Concrete type arguments of a generic class instance, keyed by the AST
    /// node that produced it (currently constructor calls). The tuple carries
    /// the class name so a same-named variable from another class cannot be
    /// mistaken for an instance of this one.
    class_expr_args: HashMap<usize, (String, Vec<Ty>)>,
    /// Concrete type arguments of variables bound to a generic class instance.
    class_var_args: HashMap<String, (String, Vec<Ty>)>,
    /// Type arguments written explicitly in an annotation (`b: Box[int]`),
    /// keyed by the annotation node's source start offset.
    class_annotation_args: HashMap<usize, (String, Vec<Ty>)>,
    /// Per-function parameter class instantiations written in annotations.
    fn_param_class_args: HashMap<String, Vec<Option<(String, Vec<Ty>)>>>,
    /// Annotation-driven class arguments pending for the constructor call
    /// that is about to be checked (keyed by the call node's start offset).
    pending_class_args: HashMap<usize, (String, Vec<Ty>)>,
    /// Constant integer value of a checked binary expression, keyed by the
    /// expression node's start offset. This is the bridge between `check_binop`
    /// and fixed-width range checks at assignment sites: an expression that
    /// involved a fixed-width variable still has a statically known value here.
    expr_consts: HashMap<usize, i128>,
    silence: u32,
    checked_functions: Vec<FnCheck>,
    checked_by_span: HashMap<usize, usize>,
}

impl<'a> Checker<'a> {
    fn new(source: &'a Source, root: &'a Node, opts: CheckOptions) -> Self {
        Self {
            source,
            root,
            strict_dynamic: opts.forbid_dynamic,
            errors: Vec::new(),
            aliases: HashMap::new(),
            alias_text: HashMap::new(),
            functions: Vec::new(),
            classes: native_handle_classes(),
            class_order: Vec::new(),
            globals: HashMap::new(),
            import_names: Vec::new(),
            enums: Vec::new(),
            enum_infos: HashMap::new(),
            current_ret: None,
            fn_sigs: HashMap::new(),
            sigs_by_span: HashMap::new(),
            fn_generics: HashMap::new(),
            generic_bounds: HashMap::new(),
            const_generics: HashSet::new(),
            active_generics: HashMap::new(),
            next_generic_id: 0,
            call_instances: HashMap::new(),
            class_expr_args: HashMap::new(),
            class_var_args: HashMap::new(),
            class_annotation_args: HashMap::new(),
            fn_param_class_args: HashMap::new(),
            pending_class_args: HashMap::new(),
            expr_consts: HashMap::new(),
            silence: 0,
            checked_functions: Vec::new(),
            checked_by_span: HashMap::new(),
        }
    }

    fn span(&self, node: &Node) -> (usize, usize) {
        (node.start, node.length)
    }

    fn error(&mut self, node: &Node, message: impl Into<String>) {
        if self.errors.len() >= MAX_ERRORS || self.silence > 0 {
            return;
        }
        let (start, length) = self.span(node);
        self.errors
            .push(LangError::new(start, length, message).with_header("compile error"));
    }

    fn error_span(&mut self, start: usize, length: usize, message: impl Into<String>) {
        if self.errors.len() >= MAX_ERRORS || self.silence > 0 {
            return;
        }
        self.errors
            .push(LangError::new(start, length, message).with_header("compile error"));
    }

    fn text_of(&self, node: &Node) -> String {
        // FE-01 carries the complete `func(...) -> ...` spelling in a
        // `Const::Str` on the annotation node. Prefer it when present so the
        // resolver sees the whole type even if the node span is narrower.
        // The same applies to qualified fixed-width atoms (`types.u32`).
        if let Some(Const::Str(value)) = &node.value {
            let trimmed = value.trim_start();
            if trimmed.starts_with("func(") || contains_qualified_fixed_width(trimmed) {
                return value.clone();
            }
            // `optimize::fresh_temp` stores compiler-generated temporary names
            // in a `Const::Str` with a zero-length span, using a `\u{1}` marker
            // that cannot appear in source identifiers. Reading the empty span
            // makes every temp collide on the name `""` (e.g. `tmp[dkey] += 1`
            // desugars to two temps that both bind `""`), which in turn makes
            // typeck report bogus assignments such as `str` -> `dict[str, int]`.
            // Only these temps take the carried name; ordinary identifiers and
            // type-parameter nodes (whose `Const::Str` holds a generic bound)
            // must keep reading their source span.
            if node.kind == NodeKind::Identifier && value.starts_with('\u{1}') {
                return value.clone();
            }
        }
        self.source.span(node.start, node.length)
    }

    /// Constant integer value of an expression. Binary nodes reuse the value
    /// recorded by `check_binary` right after `check_binop` ran on them, so the
    /// range check at an assignment sees exactly the expression whose type was
    /// just inferred (including operands that are fixed-width variables).
    fn const_int_expr(&self, node: &Node, env: &Env) -> Option<i128> {
        if let Some(value) = self.expr_consts.get(&node.start) {
            return Some(*value);
        }
        const_int_value(node, self.source, env)
    }

    pub fn run(mut self) -> Result<CheckedProgram, Vec<LangError>> {
        self.collect_block(self.root);
        let checked = self.check_all();
        if self.errors.is_empty() {
            Ok(checked)
        } else {
            Err(self.errors)
        }
    }
}



impl<'a> Checker<'a> {
    fn try_type_text(&self, text: &str) -> Option<Ty> {
        self.try_union_text(text.trim(), 0)
    }

    fn try_union_text(&self, text: &str, depth: usize) -> Option<Ty> {
        if depth > MAX_ALIAS_DEPTH {
            return None;
        }
        let alts = split_union(text);
        if alts.iter().any(|a| a.trim().is_empty()) {
            return None;
        }
        let mut members = Vec::with_capacity(alts.len());
        for alt in alts {
            members.push(self.try_atom_text(alt.trim(), depth)?);
        }
        Some(Ty::union(members))
    }

    fn try_atom_text(&self, text: &str, depth: usize) -> Option<Ty> {
        // FE-01 hands the whole `func(...) -> ...` spelling to us as one text
        // atom. Parse it structurally here so implicit aliases
        // (`F = func(int) -> int`) resolve to a real `Ty::Func` as well.
        let trimmed = text.trim();
        if trimmed.starts_with("func(") {
            let (params_text, ret_text) = split_func_text(trimmed)?;
            let params: Vec<Ty> = if params_text.trim().is_empty() {
                Vec::new()
            } else {
                split_top_level(params_text, ',')
                    .iter()
                    .map(|param| self.try_union_text(param.trim(), depth + 1))
                    .collect::<Option<Vec<_>>>()?
            };
            let ret = self.try_union_text(ret_text, depth + 1)?;
            return Some(func_ty(params, ret));
        }
        if let Some(open) = find_top_bracket(text) {
            let head = text[..open].trim();
            if !matches!(head, "list" | "set" | "dict" | "tuple") {
                return None;
            }
            let close = text.rfind(']')?;
            let parts = split_top_level(&text[open + 1..close], ',');
            let args: Vec<Ty> = parts
                .iter()
                .map(|p| self.try_union_text(p.trim(), depth + 1))
                .collect::<Option<Vec<_>>>()?;
            return match head {
                "list" if args.len() == 1 => Some(Ty::list(args.into_iter().next().unwrap())),
                "set" if args.len() == 1 => Some(Ty::Set(Rc::new(args.into_iter().next().unwrap()))),
                "dict" if args.len() == 2 => {
                    let mut it = args.into_iter();
                    Some(Ty::dict(it.next().unwrap(), it.next().unwrap()))
                }
                "tuple" => Some(Ty::Tuple(args.into())),
                _ => None,
            };
        }
        let name = text.trim();
        match name {
            "int" => Some(Ty::Int),
            "float" => Some(Ty::Float),
            "bool" => Some(Ty::Bool),
            "str" => Some(Ty::Str),
            "bytes" => Some(Ty::Bytes),
            "none" => Some(Ty::None_),
            "any" => Some(Ty::Any),
            _ => {
                if let Some(alias) = self.aliases.get(name) {
                    return Some(alias.clone());
                }
                if self.classes.contains_key(name) {
                    return Some(Ty::Class(Rc::from(name)));
                }
                None
            }
        }
    }

    fn parse_type_text(&mut self, text: &str, span: (usize, usize), depth: usize) -> Ty {
        if depth > MAX_ALIAS_DEPTH {
            self.error_span(span.0, span.1, "type alias nesting too deep (cycle?)");
            return Ty::Unknown;
        }
        let alts = split_union(text);
        if alts.iter().any(|a| a.is_empty()) {
            self.error_span(span.0, span.1, "empty alternative in type union");
            return Ty::Unknown;
        }
        if self.strict_dynamic && alts.len() > 1 {
            self.error_span(
                span.0,
                span.1,
                "union type is not allowed in un build (fully typed mode); use a concrete type, or run with `un run`",
            );
        }
        let mut members = Vec::with_capacity(alts.len());
        for alt in alts {
            members.push(self.parse_type_atom(alt.trim(), span, depth));
        }
        Ty::union(members)
    }

    fn parse_type_atom(&mut self, text: &str, span: (usize, usize), depth: usize) -> Ty {
        // Handle function types before the generic (`head[...]`) path: a `func`
        // annotation carries its parameters in parentheses, and the `->` return
        // separator must not be mistaken for a union or a class annotation arg.
        if text.trim_start().starts_with("func(") {
            if let Some((params_text, ret_text)) = split_func_text(text) {
                let params: Vec<Ty> = if params_text.trim().is_empty() {
                    Vec::new()
                } else {
                    split_top_level(params_text, ',')
                        .iter()
                        .map(|param| self.parse_type_text(param.trim(), span, depth + 1))
                        .collect()
                };
                let ret = self.parse_type_text(ret_text, span, depth + 1);
                return func_ty(params, ret);
            }
            self.error_span(
                span.0,
                span.1,
                "malformed function type; expected `func(...) -> Type`",
            );
            return Ty::Unknown;
        }
        if let Some(open) = find_top_bracket(text) {
            let head = text[..open].trim();
            let Some(close) = text.rfind(']') else {
                self.error_span(span.0, span.1, "unbalanced `[` in type annotation");
                return Ty::Unknown;
            };
            let inner = &text[open + 1..close];
            let parts = split_top_level(inner, ',');
            let args: Vec<Ty> = parts
                .iter()
                .map(|part| self.parse_type_text(part.trim(), span, depth + 1))
                .collect();
            match head {
                "list" | "set" => {
                    if args.len() != 1 {
                        self.error_span(span.0, span.1, format!("'{head}' takes exactly one type argument"));
                        return Ty::Unknown;
                    }
                    let item = args.into_iter().next().unwrap();
                    if head == "list" {
                        return Ty::list(item);
                    }
                    return Ty::Set(Rc::new(item));
                }
                "dict" => {
                    if args.len() != 2 {
                        self.error_span(span.0, span.1, "'dict' takes exactly two type arguments");
                        return Ty::Unknown;
                    }
                    let mut it = args.into_iter();
                    let k = it.next().unwrap();
                    let v = it.next().unwrap();
                    return Ty::dict(k, v);
                }
                "tuple" => {
                    if args.len() == 1 {
                        return Ty::Tuple(Rc::from(vec![args[0].clone()]));
                    }
                    return Ty::tuple(args);
                }
                _ if self.classes.contains_key(head) => {
                    let expected = self
                        .classes
                        .get(head)
                        .map(|info| info.generics.len())
                        .unwrap_or(0);
                    if args.len() != expected {
                        self.error_span(
                            span.0,
                            span.1,
                            format!("class '{head}' takes exactly {expected} type arguments"),
                        );
                        return Ty::Unknown;
                    }
                    return Ty::Class(Rc::from(head));
                }
                _ => {
                    self.error_span(span.0, span.1, format!("unknown generic type '{head}'"));
                    return Ty::Unknown;
                }
            }
        }
        self.resolve_type_atom(text, span, depth)
    }

    fn resolve_type_atom(&mut self, name: &str, span: (usize, usize), depth: usize) -> Ty {
        // `types.u32` resolves exactly like bare `u32`: the import check,
        // the Float/Int mapping and the unknown-type diagnostic all stay shared.
        let name = strip_types_qualifier(name);
        match name {
            "int" => Ty::Int,
            "float" => Ty::Float,
            "bool" => Ty::Bool,
            "str" => Ty::Str,
            "bytes" => Ty::Bytes,
            "none" => Ty::None_,
            "any" => {
                if self.strict_dynamic {
                    self.error_span(
                        span.0,
                        span.1,
                        "type 'any' is not allowed in un build (fully typed mode); use a concrete type, or run with `un run`",
                    );
                }
                Ty::Any
            }
            n if is_fixed_width_alias(n) => {
                if self.import_names.iter().any(|i| i == "types") {
                    match n {
                        "f32" | "f64" => Ty::Float,
                        _ => Ty::Int,
                    }
                } else {
                    if depth == 0 {
                        self.error_span(
                            span.0,
                            span.1,
                            format!("unknown type '{n}'"),
                        );
                    }
                    Ty::Unknown
                }
            }
            _ => {
                if let Some(&id) = self.active_generics.get(name) {
                    return Ty::Generic { id, name: Rc::from(name) };
                }
                if let Some(alias) = self.aliases.get(name) {
                    return alias.clone();
                }
                if self.classes.contains_key(name) {
                    return Ty::Class(Rc::from(name));
                }
                if self.enums.iter().any(|n| n == name) {
                    let is_value_enum = self.enum_infos.get(name).map(|i| i.variants.is_empty()).unwrap_or(false);
                    if is_value_enum {
                        return Ty::Int;
                    }
                    return Ty::Any;
                }
                if self.import_names.iter().any(|n| n == name) {
                    return Ty::Any;
                }
                if depth == 0 {
                    self.error_span(span.0, span.1, format!("unknown type '{name}'"));
                }
                Ty::Unknown
            }
        }
    }

    fn parse_annotation_node(&mut self, node: &Node) -> Ty {
        let text = self.text_of(node);
        let span = self.span(node);
        let ty = self.parse_type_text(&text, span, 0);
        if let Some(open) = find_top_bracket(&text) {
            let head = text[..open].trim();
            // `func(int) -> list[int]` has a top-level `[` in the return type;
            // that bracket is not a class annotation argument list.
            if head == "func" || head.starts_with("func(") {
                return ty;
            }
            if self.classes.contains_key(head) {
                let close = text.rfind(']').unwrap_or(text.len());
                let inner = &text[open + 1..close];
                let args = split_top_level(inner, ',')
                    .iter()
                    .map(|part| self.parse_type_text(part.trim(), span, 1))
                    .collect();
                self.class_annotation_args
                    .insert(node.start, (head.to_string(), args));
            }
        }
        ty
    }

    /// Resolve the bounds of a fixed-width annotation through alias chains.
    ///
    /// `fixed_width_bounds` only sees the annotation's spelling, so an alias
    /// hides the actual width. Follow `alias_text` (alias names take priority
    /// over built-in width names, so `type u32 = types.i32` inherits i32
    /// bounds), with a visited set and a depth cap so cyclic aliases cannot
    /// loop forever. Non-fixed-width aliases simply yield `None`.
    fn fixed_width_bounds_resolved(&self, text: &str) -> Option<(&'static str, (i128, i128))> {
        let mut current = text.trim().to_string();
        let mut visited = HashSet::new();
        for _ in 0..=MAX_ALIAS_DEPTH {
            if !visited.insert(current.clone()) {
                return None;
            }
            if let Some(target) = self.alias_text.get(&current) {
                current = target.trim().to_string();
                continue;
            }
            return fixed_width_bounds(&current);
        }
        None
    }
}

fn is_fixed_width_alias(name: &str) -> bool {
    matches!(
        name,
        "u8" | "u16" | "u32" | "u64" | "i8" | "i16" | "i32" | "i64" | "f32" | "f64"
    )
}

/// FE-01 hands a qualified fixed-width annotation over as one text atom
/// (`types.u32`). Strip the `types.` qualifier so the qualified spelling takes
/// exactly the same resolution and range-check path as the bare `u32` spelling.
/// Anything else is returned unchanged.
fn strip_types_qualifier(name: &str) -> &str {
    let trimmed = name.trim();
    if let Some(rest) = trimmed.strip_prefix("types.") {
        let rest = rest.trim();
        if is_fixed_width_alias(rest) {
            return rest;
        }
    }
    name
}

/// Resolve a fixed-width type name on the right of `x is T`, accepting both
/// the bare (`u32`) and the qualified (`types.u32`) spelling. FE-01 leaves
/// the qualified form as a `Property` expression, so its source text is used
/// and then folded by `strip_types_qualifier`, exactly as for annotations.
///
/// Fixed-width names are only known when `types` is imported, keeping the
/// unknown/undefined diagnostic for code that has not imported the module.
/// Every other RHS returns `None` so the caller keeps its existing path.
fn imported_fixed_width_is_ty(checker: &Checker<'_>, rhs: &Node) -> Option<Ty> {
    if !matches!(rhs.kind, NodeKind::Identifier | NodeKind::Property) {
        return None;
    }
    let name = checker.text_of(rhs);
    let bare = strip_types_qualifier(&name);
    if !is_fixed_width_alias(bare) || !checker.import_names.iter().any(|i| i == "types") {
        return None;
    }
    Some(if matches!(bare, "f32" | "f64") { Ty::Float } else { Ty::Int })
}

/// True when a `Const::Str` annotation atom mentions a `types.<fixed-width>`
/// spelling anywhere (including nested text such as `list[types.u32]`), so
/// `text_of` must prefer the carried text over the node's source span.
fn contains_qualified_fixed_width(text: &str) -> bool {
    let mut offset = 0;
    while let Some(rel) = text[offset..].find("types.") {
        let start = offset + rel + "types.".len();
        let after = &text[start..];
        let name_len = after
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        if is_fixed_width_alias(&after[..name_len]) {
            return true;
        }
        offset = start;
    }
    false
}

fn fixed_width_bounds(name: &str) -> Option<(&'static str, (i128, i128))> {
    Some(match strip_types_qualifier(name) {
        "u8" => ("u8", (0, 255)),
        "u16" => ("u16", (0, u16::MAX as i128)),
        "u32" => ("u32", (0, u32::MAX as i128)),
        "u64" => ("u64", (0, i64::MAX as i128)),
        "i8" => ("i8", (i8::MIN as i128, i8::MAX as i128)),
        "i16" => ("i16", (i16::MIN as i128, i16::MAX as i128)),
        "i32" => ("i32", (i32::MIN as i128, i32::MAX as i128)),
        "i64" => ("i64", (i64::MIN as i128, i64::MAX as i128)),
        _ => return None,
    })
}

/// Evaluate a compile-time integer expression. In addition to pure literals
/// this resolves identifiers whose value is statically known (`Env::const_ints`),
/// which is what makes a fixed-width variable participate in a range check.
/// Anything not provably constant returns `None` (no false-positive errors).
fn const_int_value(node: &Node, source: &Source, env: &Env) -> Option<i128> {
    match node.kind {
        NodeKind::Identifier => env.const_ints.get(&source.span(node.start, node.length)).copied(),
        NodeKind::Integer => {
            if let Some(crate::ast::Const::Int(v)) = &node.value {
                return Some(*v as i128);
            }
            let text = source.span(node.start, node.length).replace('_', "");
            let (unsigned, negative) = match text.chars().next() {
                Some('-') => (text[1..].to_string(), true),
                _ => (text, false),
            };
            let value = if let Some(hex) = unsigned.strip_prefix("0x").or_else(|| unsigned.strip_prefix("0X")) {
                i128::from_str_radix(hex, 16).ok()?
            } else if let Some(bin) = unsigned.strip_prefix("0b").or_else(|| unsigned.strip_prefix("0B")) {
                i128::from_str_radix(bin, 2).ok()?
            } else if let Some(oct) = unsigned.strip_prefix("0o").or_else(|| unsigned.strip_prefix("0O")) {
                i128::from_str_radix(oct, 8).ok()?
            } else {
                unsigned.parse::<i128>().ok()?
            };
            Some(if negative { -value } else { value })
        }
        NodeKind::Unary => match node.op? {
            TokenType::Minus => const_int_value(node.children.first()?, source, env)?.checked_neg(),
            TokenType::Positive => const_int_value(node.children.first()?, source, env),
            TokenType::BNot => const_int_value(node.children.first()?, source, env).map(|v| !v),
            _ => None,
        },
        NodeKind::Binary => {
            let lhs = const_int_value(node.children.first()?, source, env)?;
            let rhs = const_int_value(node.children.get(1)?, source, env)?;
            match node.op? {
                TokenType::Plus => lhs.checked_add(rhs),
                TokenType::Minus => lhs.checked_sub(rhs),
                TokenType::Asterisk => lhs.checked_mul(rhs),
                TokenType::LeftShift => lhs.checked_shl(u32::try_from(rhs).ok()?),
                TokenType::RightShift => lhs.checked_shr(u32::try_from(rhs).ok()?),
                TokenType::BAnd => Some(lhs & rhs),
                TokenType::BOr => Some(lhs | rhs),
                TokenType::BXor => Some(lhs ^ rhs),
                TokenType::DoubleSlash => {
                    if rhs == 0 {
                        return None;
                    }
                    let (mut q, r) = (lhs / rhs, lhs % rhs);
                    if r != 0 && ((lhs < 0) != (rhs < 0)) {
                        q -= 1;
                    }
                    Some(q)
                }
                TokenType::Percent => {
                    if rhs == 0 {
                        return None;
                    }
                    let div = lhs / rhs;
                    let mut q = div;
                    let r = lhs % rhs;
                    if r != 0 && ((lhs < 0) != (rhs < 0)) {
                        q -= 1;
                    }
                    Some(lhs - rhs * q)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Phase-1 const argument: a plain integer literal (optionally signed).
/// Identifiers, arithmetic and other expressions are intentionally rejected so
/// a const value is always a single statically known integer.
pub(crate) fn const_arg_value(node: &Node, source: &Source) -> Option<i64> {
    match node.kind {
        NodeKind::Integer => match node.value {
            Some(Const::Int(v)) => Some(v),
            _ => source.span(node.start, node.length).replace('_', "").parse::<i64>().ok(),
        },
        NodeKind::Unary => match node.op {
            Some(TokenType::Minus) => const_arg_value(node.children.first()?, source).and_then(i64::checked_neg),
            Some(TokenType::Positive) => const_arg_value(node.children.first()?, source),
            _ => None,
        },
        _ => None,
    }
}

/// Build a `Ty::Func` from already parsed parameter/return types. Parameter
/// names follow the `arg{i}` convention used for lambdas (`check_lambda`) and
/// builtin signatures; all parameters written in the annotation are required.
fn func_ty(params: Vec<Ty>, ret: Ty) -> Ty {
    let names = (0..params.len()).map(|i| format!("arg{i}")).collect::<Vec<_>>();
    let required = params.len();
    Ty::Func {
        params: params.into(),
        names: names.into(),
        ret: Rc::new(ret),
        required,
    }
}

/// Split `func(<params>) -> <ret>` at the parenthesis that closes the parameter
/// list and the top-level `->`. Parens are tracked so a nested `func(...)` in
/// either the parameters or the return type does not end the outer list early.
fn split_func_text(text: &str) -> Option<(&str, &str)> {
    let rest = text.trim().strip_prefix("func(")?;
    let mut paren = 1i32;
    let mut bracket = 0i32;
    let mut close = None;
    for (index, ch) in rest.char_indices() {
        match ch {
            '(' => paren += 1,
            ')' => {
                paren -= 1;
                if paren == 0 {
                    close = Some(index);
                    break;
                }
            }
            '[' => bracket += 1,
            ']' => bracket -= 1,
            _ => {}
        }
    }
    let close = close?;
    let params = &rest[..close];
    let after = rest[close + 1..].trim_start();
    let ret = after.strip_prefix("->")?.trim();
    if ret.is_empty() || bracket != 0 {
        return None;
    }
    Some((params, ret))
}

fn split_union(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut paren = 0i32;
    let mut start = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => paren += 1,
            b')' => paren -= 1,
            b'[' => depth += 1,
            b']' => depth -= 1,
            b'|' if depth == 0 && paren == 0 => {
                out.push(text[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(text[start..].trim());
    out
}

fn find_top_bracket(text: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut paren = 0i32;
    for (index, ch) in text.char_indices() {
        match ch {
            '(' => paren += 1,
            ')' => paren -= 1,
            '[' if paren == 0 && depth == 0 => return Some(index),
            '[' if paren == 0 => depth += 1,
            ']' if paren == 0 => depth -= 1,
            _ => {}
        }
    }
    None
}

fn split_top_level(s: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut paren = 0i32;
    let mut start = 0usize;
    for (index, ch) in s.char_indices() {
        match ch {
            '(' => paren += 1,
            ')' => paren -= 1,
            '[' => depth += 1,
            ']' => depth -= 1,
            c if c == sep && depth == 0 && paren == 0 => {
                parts.push(s[start..index].trim());
                start = index + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(s[start..].trim());
    parts
}


impl<'a> Checker<'a> {
    fn collect_block(&mut self, node: &'a Node) {
        for child in &node.children {
            self.collect_stmt(child);
        }
    }

    fn collect_stmt(&mut self, node: &'a Node) {
        if kind_is(node, "TypeAlias") {
            self.collect_type_alias_shape(node);
            return;
        }
        match node.kind {
            NodeKind::Function | NodeKind::Extension => {
                self.collect_function_decl(node);
                if let Some(body) = body_block(node) {
                    self.collect_nested_block(body);
                }
            }
            NodeKind::Lambda => {
                if let Some(body) = body_block(node) {
                    self.collect_nested_block(body);
                }
            }
            NodeKind::Class => self.collect_class(node),
            NodeKind::Enum => self.collect_enum(node),
            NodeKind::Use => self.collect_use(node),
            NodeKind::Assign | NodeKind::Typed => {
                self.collect_module_var(node);
            }
            NodeKind::Block
            | NodeKind::If
            | NodeKind::ElIf
            | NodeKind::Else
            | NodeKind::While
            | NodeKind::For
            | NodeKind::Match
            | NodeKind::Case
            | NodeKind::Try
            | NodeKind::Catch
            | NodeKind::Finally
            | NodeKind::Using
            | NodeKind::Defer => {
                for child in &node.children {
                    self.collect_stmt(child);
                }
            }
            _ => {}
        }
    }

    fn collect_nested_block(&mut self, node: &'a Node) {
        for child in &node.children {
            self.collect_nested_stmt(child);
        }
    }

    fn collect_nested_stmt(&mut self, node: &'a Node) {
        match node.kind {
            NodeKind::Function | NodeKind::Extension => {
                self.collect_function_decl(node);
                if let Some(body) = body_block(node) {
                    self.collect_nested_block(body);
                }
            }
            NodeKind::Lambda => {
                if let Some(body) = body_block(node) {
                    self.collect_nested_block(body);
                }
            }
            NodeKind::Class => self.collect_class(node),
            NodeKind::Enum => self.collect_enum(node),
            NodeKind::Use => {}
            NodeKind::Assign | NodeKind::Typed => {}
            _ => {
                for child in &node.children {
                    self.collect_nested_stmt(child);
                }
            }
        }
    }

    fn collect_function_decl(&mut self, node: &'a Node) {
        let (name, is_method, class_name) = function_decl_name(node, self.source);
        self.functions.push(DeclFn {
            name,
            node,
            is_method,
            class_name,
        });
    }

    /// Register a declared type-parameter bound. A leading `const ` marks a
    /// value parameter: phase 1 accepts exactly `int` and records the id in
    /// `const_generics`, leaving `Ty` (and its natcode consumers) unchanged.
    fn register_generic_bound(&mut self, id: u32, name: &str, bound: &str, node: &Node, allow_const: bool) {
        let bound = bound.trim();
        let is_const = bound == "const" || bound.starts_with("const ");
        let effective = if is_const {
            bound.strip_prefix("const").unwrap_or("").trim()
        } else {
            bound
        };
        if is_const {
            if !allow_const {
                self.error(node, format!("const type parameter '{name}' is only supported on functions"));
            } else if effective != "int" {
                self.error(
                    node,
                    format!("const type parameter '{name}' must be bounded by 'int', got '{effective}'"),
                );
            }
            self.const_generics.insert(id);
        }
        // An invalid const bound already produced a diagnostic; do not also
        // register it as a type bound (that would add a misleading second error).
        let invalid_const = is_const && effective != "int";
        if !effective.is_empty() && effective != name && !invalid_const {
            self.generic_bounds.insert(id, effective.to_string());
        }
    }

    fn declare_generic_params(&mut self, tp: &Node, allow_const: bool) -> Vec<(String, u32)> {
        let mut generics = Vec::new();
        for name_node in &tp.children {
            let pname = self.text_of(name_node);
            let id = self.next_generic_id;
            self.next_generic_id += 1;
            if let Some(Const::Str(bound)) = &name_node.value {
                self.register_generic_bound(id, &pname, bound, name_node, allow_const);
            }
            generics.push((pname.clone(), id));
            self.active_generics.insert(pname, id);
        }
        generics
    }

    fn collect_enum(&mut self, node: &'a Node) {
        let Some(name) = first_identifier_text(node, self.source) else {
            return;
        };
        if !self.enums.iter().any(|n| n == &name) {
            self.enums.push(name.clone());
        }
        if self.enum_infos.contains_key(&name) {
            return;
        }
        let saved_generics = std::mem::replace(&mut self.active_generics, HashMap::new());
        let generics = node
            .children
            .iter()
            .find(|c| c.kind == NodeKind::TypeParams)
            .map(|tp| self.declare_generic_params(tp, false))
            .unwrap_or_default();
        let mut variants = HashMap::new();
        let mut value_variants = HashSet::new();
        for child in &node.children {
            match child.kind {
                NodeKind::Typed => {
                    let variant = self.text_of(&child.children[0]);
                    let type_node = &child.children[1];
                    let ty = self.parse_type_text(
                        &self.text_of(type_node),
                        self.span(type_node),
                        0,
                    );
                    variants.insert(variant, ty);
                }
                NodeKind::Identifier => {
                    // Plain value variant: auto-incremented Int at runtime.
                    value_variants.insert(self.text_of(child));
                }
                NodeKind::Assign => {
                    // Explicitly valued variant (`NAME = 5`): still an Int.
                    if let Some(target) = child.children.first() {
                        value_variants.insert(self.text_of(target));
                    }
                }
                _ => {}
            }
        }
        self.active_generics = saved_generics;
        self.enum_infos.insert(name, EnumInfo { generics, variants, value_variants });
    }

    fn collect_class(&mut self, node: &'a Node) {
        let name = first_identifier_text(node, self.source).unwrap_or_default();
        let class_tag = name.clone();
        let saved_generics = std::mem::replace(&mut self.active_generics, HashMap::new());
        let mut info = ClassInfo::default();
        if let Some(tp) = node.children.iter().find(|c| c.kind == NodeKind::TypeParams) {
            info.generics = self.declare_generic_params(tp, false);
        }
        if let Some(bases_node) = node.children.iter().find(|c| c.kind == NodeKind::ClassBases) {
            for base in &bases_node.children {
                info.bases.push(self.text_of(base));
            }
        }
        // Base-class constructor parameters are part of the derived class's
        // constructor (the VM passes base args first). Collect them up front.
        let inherited: Vec<(String, Ty)> = info.bases.iter()
            .filter_map(|base| self.classes.get(base))
            .flat_map(|base| base.ctor_params.iter().cloned())
            .collect();
        let inherited_required: usize = info.bases.iter()
            .filter_map(|base| self.classes.get(base))
            .map(|base| base.ctor_required)
            .sum();
        info.ctor_params.extend(inherited.iter().cloned());
        info.ctor_required += inherited_required;
        if let Some(params) = node.children.iter().find(|c| c.kind == NodeKind::Tuple) {
            for param in &params.children {
                let pname = param_name_text(param, self.source).unwrap_or_default();
                if pname.is_empty() {
                    continue;
                }
                let ty = param_type_node(param)
                    .map(|t| self.parse_annotation_node(t))
                    .unwrap_or(Ty::Unknown);
                merge_field(&mut info.fields, pname.clone(), ty.clone());
                info.field_order.push(pname.clone());
                let has_default = param
                    .children
                    .first()
                    .map(|p| p.kind == NodeKind::Assign)
                    .unwrap_or(false)
                    || matches!(param.children.first().map(|p| p.kind), Some(NodeKind::Assign));
                let _ = has_default;
                let essential = !matches!(param.children.first().map(|p| p.kind), Some(NodeKind::Assign));
                if essential {
                    info.ctor_required += 1;
                }
                info.ctor_params.push((pname, ty));
            }
        }
        if let Some(body) = block_of_class(node) {
            for child in &body.children {
                match child.kind {
                    NodeKind::Typed => {
                        if let Some((name, ty)) = bare_typed_member(child, self) {
                            if !info.field_order.contains(&name) { info.field_order.push(name.clone()); }
                            merge_field(&mut info.fields, name, ty);
                        }
                    }
                    NodeKind::Assign => {
                        if let Some((name, ty)) = member_field(child, self) {
                            if !info.field_order.contains(&name) { info.field_order.push(name.clone()); }
                            merge_field(&mut info.fields, name, ty);
                        }
                    }
                    _ => {}
                }
            }
            for child in &body.children {
                if child.kind == NodeKind::Function {
                    scan_self_assignments(child, &mut info.fields, self.source, &mut info.field_order);
                }
            }
            for child in &body.children {
                if child.kind == NodeKind::Function {
                    let name = first_identifier_text(child, self.source).unwrap_or_default();
                    if name == "__getattr__" {
                        info.has_getattr = true;
                    }
                    self.functions.push(DeclFn {
                        name,
                        node: child,
                        is_method: true,
                        class_name: Some(class_tag.clone()),
                    });
                } else if child.kind == NodeKind::Accessor {
                    let name = child
                        .children
                        .first()
                        .map(|c| self.text_of(c))
                        .unwrap_or_default();
                    if child.value.as_ref() == Some(&Const::Str("set".to_string())) {
                        info.setters.push(name.clone());
                    }
                    self.functions.push(DeclFn {
                        name,
                        node: child,
                        is_method: true,
                        class_name: Some(class_tag.clone()),
                    });
                }
            }
        }
        let mut merged: HashMap<String, Ty> = HashMap::new();
        for base in &info.bases {
            if let Some(base_info) = self.classes.get(base) {
                for (k, v) in &base_info.fields {
                    merged.insert(k.clone(), refine_unknown(v.clone()));
                }
            }
        }
        for (k, v) in info.fields {
            // `scan_self_assignments` seeds fields written by this class's
            // methods with `Ty::Unknown` before their types can be inferred.
            // Do not let that placeholder erase a concrete annotation inherited
            // from a base: TIR needs the annotated type to lower `self.x = ...`
            // into a typed member store instead of rejecting it as Obj vs Str.
            if matches!(v, Ty::Unknown)
                && merged
                    .get(&k)
                    .is_some_and(|inherited| !matches!(inherited, Ty::Unknown | Ty::Any))
            {
                continue;
            }
            merged.insert(k, v);
        }
        info.fields = merged;
        self.classes.insert(name.clone(), info);
        self.class_order.push(name);
        if let Some(body) = block_of_class(node) {
            for child in &body.children {
                if child.kind == NodeKind::Function {
                    if let Some(body) = body_block(child) {
                        self.collect_block(body);
                    }
                }
            }
        }
        self.active_generics = saved_generics;
    }

    fn collect_use(&mut self, node: &'a Node) {
        for name in use_bound_names(node, self.source) {
            if !self.import_names.iter().any(|n| n == &name) {
                self.import_names.push(name);
            }
        }
    }

    /// Wiring point for FE-01's explicit `type Name = Ty` declaration node.
    ///
    /// Kept shape-based (no `NodeKind::TypeAlias` reference) so this compiles
    /// before the syntax node lands. The expected shape is `children[0]` =
    /// alias name identifier, `children[1]` = type expression. ARC-00 only
    /// needs to add one `collect_stmt`/`collect_nested_stmt` arm that calls
    /// this method once FE-01 introduces the node. The legacy implicit alias
    /// (`Name = int | str`) keeps working through `collect_module_var`.
    pub fn collect_type_alias_shape(&mut self, node: &'a Node) {
        if node.children.len() < 2 {
            return;
        }
        let name = self.text_of(&node.children[0]);
        if name.is_empty() {
            return;
        }
        let target_text = self.text_of(&node.children[1]);
        let ty = self.parse_annotation_node(&node.children[1]);
        if matches!(ty, Ty::Unknown) {
            return;
        }
        self.aliases.insert(name.clone(), ty);
        self.alias_text.insert(name, target_text);
    }

    fn collect_module_var(&mut self, node: &'a Node) {
        if node.kind == NodeKind::Assign {
            if let Some(target) = node.children.first() {
                if target.kind == NodeKind::Identifier {
                    let value = &node.children[1];
                    let text = self.text_of(value);
                    if self.strict_dynamic && (text.trim() == "any" || text.contains('|')) {
                        self.error_span(
                            node.start,
                            node.length,
                            "type aliases involving 'any' or unions are not allowed in un build (fully typed mode)",
                        );
                        return;
                    }
                    if let Some(ty) = self.try_type_text(&text) {
                        let name = self.text_of(target);
                        self.aliases.insert(name.clone(), ty);
                        self.alias_text.insert(name, text);
                        return;
                    }
                }
            }
        }
        for name in assigned_names(node, self.source) {
            if !self.globals.contains_key(&name) {
                self.globals.insert(name, Ty::Unknown);
            }
        }
    }
}

fn function_decl_name(node: &Node, source: &Source) -> (String, bool, Option<String>) {
    if node.kind == NodeKind::Extension {
        let class_name = node
            .children
            .first()
            .map(|c| source.span(c.start, c.length))
            .unwrap_or_default();
        let name = node
            .children
            .get(1)
            .map(|c| source.span(c.start, c.length))
            .unwrap_or_default();
        (name, true, Some(class_name))
    } else {
        (
            first_identifier_text(node, source).unwrap_or_default(),
            false,
            None,
        )
    }
}

fn first_identifier_text(node: &Node, source: &Source) -> Option<String> {
    let name = node.children.iter().find(|c| c.kind == NodeKind::Identifier)?;
    Some(source.span(name.start, name.length))
}

fn body_block<'a>(node: &'a Node) -> Option<&'a Node> {
    node.children.iter().find(|c| c.kind == NodeKind::Block)
}

fn block_of_class<'a>(node: &'a Node) -> Option<&'a Node> {
    node.children.iter().find(|c| c.kind == NodeKind::Block)
}

fn param_name_text(param: &Node, source: &Source) -> Option<String> {
    let inner = param.children.first()?;
    match inner.kind {
        NodeKind::Identifier => Some(source.span(inner.start, inner.length)),
        NodeKind::Typed | NodeKind::Assign => {
            let name = inner.children.first()?;
            match name.kind {
                NodeKind::Typed => {
                    let n = name.children.first()?;
                    Some(source.span(n.start, n.length))
                }
                _ => Some(source.span(name.start, name.length)),
            }
        }
        NodeKind::Unary => param_name_text(inner, source),
        _ => None,
    }
}

fn param_type_node(param: &Node) -> Option<&Node> {
    let inner = param.children.first()?;
    match inner.kind {
        NodeKind::Typed => inner.children.get(1),
        NodeKind::Assign => {
            let name = inner.children.first()?;
            if name.kind == NodeKind::Typed {
                name.children.get(1)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn bare_typed_member(node: &Node, checker: &mut Checker) -> Option<(String, Ty)> {
    let name = node.children.first()?;
    if name.kind != NodeKind::Identifier {
        return None;
    }
    let ty_node = node.children.get(1)?;
    let text = checker.source.span(ty_node.start, ty_node.length);
    let ty = checker.parse_type_text(&text, (ty_node.start, ty_node.length), 0);
    Some((checker.source.span(name.start, name.length), ty))
}

fn member_field(node: &Node, checker: &mut Checker) -> Option<(String, Ty)> {
    let target = node.children.first()?;
    match target.kind {
        NodeKind::Typed => {
            let inner = target.children.first()?;
            if inner.kind != NodeKind::Identifier {
                return None;
            }
            let ty_node = target.children.get(1)?;
            let text = checker.source.span(ty_node.start, ty_node.length);
            let ty = checker.parse_type_text(&text, (ty_node.start, ty_node.length), 0);
            Some((checker.source.span(inner.start, inner.length), ty))
        }
        NodeKind::Identifier => {
            let text = checker.source.span(target.start, target.length);
            Some((text, Ty::Unknown))
        }
        _ => None,
    }
}

fn merge_field(fields: &mut HashMap<String, Ty>, name: String, ty: Ty) {
    match fields.get(&name) {
        None => {
            fields.insert(name, ty);
        }
        Some(existing) => {
            let refined = refine_unknown(existing.clone());
            if matches!(refined, Ty::Unknown | Ty::Any) {
                fields.insert(name, ty);
            } else {
                fields.insert(name, refined);
            }
        }
    }
}

fn refine_unknown(ty: Ty) -> Ty {
    match ty {
        Ty::Unknown => Ty::Any,
        other => other,
    }
}

fn scan_self_assignments(node: &Node, fields: &mut HashMap<String, Ty>, source: &Source, order: &mut Vec<String>) {
    fn visit(node: &Node, fields: &mut HashMap<String, Ty>, source: &Source, order: &mut Vec<String>) {
        if node.kind == NodeKind::Assign {
            if let Some(target) = node.children.first() {
                if target.kind == NodeKind::Property {
                    if let (Some(receiver), Some(member)) = (target.children.first(), target.children.get(1)) {
                        if receiver.kind == NodeKind::Identifier
                            && member.kind == NodeKind::Identifier
                            && source.span(receiver.start, receiver.length) == "self"
                        {
                            let name = source.span(member.start, member.length);
                            if !order.contains(&name) { order.push(name.to_string()); }
                            fields.entry(name).or_insert(Ty::Unknown);
                        }
                    }
                }
            }
        }
        for child in &node.children {
            visit(child, fields, source, order);
        }
    }
    visit(node, fields, source, order);
}

fn assigned_names(node: &Node, source: &Source) -> Vec<String> {
    let mut out = Vec::new();
    fn visit(node: &Node, source: &Source, out: &mut Vec<String>) {
        match node.kind {
            NodeKind::Assign => {
                if let Some(target) = node.children.first() {
                    match target.kind {
                        NodeKind::Identifier => out.push(source.span(target.start, target.length)),
                        NodeKind::Typed => {
                            if let Some(inner) = target.children.first() {
                                if inner.kind == NodeKind::Identifier {
                                    out.push(source.span(inner.start, inner.length));
                                }
                            }
                        }
                        NodeKind::Tuple => {
                            collect_tuple_names(target, source, out);
                        }
                        _ => {}
                    }
                }
            }
            NodeKind::Block
            | NodeKind::If
            | NodeKind::ElIf
            | NodeKind::Else
            | NodeKind::While
            | NodeKind::For
            | NodeKind::Match
            | NodeKind::Case
            | NodeKind::Try
            | NodeKind::Catch
            | NodeKind::Finally
            | NodeKind::Using
            | NodeKind::Defer => {
                for child in &node.children {
                    visit(child, source, out);
                }
            }
            NodeKind::Function | NodeKind::Lambda | NodeKind::Extension => {}
            _ => {}
        }
    }
    fn collect_tuple_names(node: &Node, source: &Source, out: &mut Vec<String>) {
        for child in &node.children {
            match child.kind {
                NodeKind::Identifier => out.push(source.span(child.start, child.length)),
                NodeKind::Typed => {
                    if let Some(inner) = child.children.first() {
                        if inner.kind == NodeKind::Identifier {
                            out.push(source.span(inner.start, inner.length));
                        }
                    }
                }
                NodeKind::Tuple => collect_tuple_names(child, source, out),
                _ => {}
            }
        }
    }
    visit(node, source, &mut out);
    out
}

fn use_bound_names(node: &Node, source: &Source) -> Vec<String> {
    let children = &node.children;
    if let Some(tuple) = children.iter().find(|c| c.kind == NodeKind::Tuple) {
        return tuple
            .children
            .iter()
            .filter(|c| c.kind == NodeKind::Identifier)
            .map(|c| source.span(c.start, c.length))
            .collect();
    }
    if children.len() >= 2 {
        if let Some(alias) = children.last() {
            if alias.kind == NodeKind::Identifier {
                return vec![source.span(alias.start, alias.length)];
            }
        }
    }
    fn last_segment<'n>(node: &'n Node) -> &'n Node {
        let mut current = node;
        loop {
            if current.kind == NodeKind::Property {
                if let Some(last) = current.children.last() {
                    current = last;
                    continue;
                }
            }
            return current;
        }
    }
    match children.first() {
        Some(path) => {
            let last = last_segment(path);
            vec![source.span(last.start, last.length)]
        }
        None => Vec::new(),
    }
}


#[derive(Clone)]
struct Env {
    scopes: Vec<HashMap<String, Ty>>,
    order: Vec<String>,
    loop_depth: u32,
    in_function: bool,
    terminated: bool,
    fixed_width: HashMap<String, (String, (i128, i128))>,
    /// Statically known integer values of variables. This mirrors `fixed_width`
    /// (flat, cleared when entering a function) and lets a range check see
    /// through `x: i8 = 127; y: i8 = x + 1` instead of only literal right-hand
    /// sides. A variable whose current value is not a known integer constant is
    /// removed here so no false-positive overflow is reported.
    const_ints: HashMap<String, i128>,
    /// Narrowed types for dotted property paths (`b.v`, `a.b.c`) established
    /// by an `is` / `is not` test. Keyed by the canonical dotted spelling so a
    /// field's declared (class-level) type is never mutated: the fact lives in
    /// the branch's environment only and is discarded by `merge_arms`.
    path_types: HashMap<String, Ty>,
}

impl Env {
    fn new() -> Self {
        Self {
            scopes: vec![HashMap::new()],
            order: Vec::new(),
            loop_depth: 0,
            in_function: false,
            terminated: false,
            fixed_width: HashMap::new(),
            const_ints: HashMap::new(),
            path_types: HashMap::new(),
        }
    }

    fn fork(&self) -> Self {
        Self {
            scopes: self.scopes.clone(),
            order: self.order.clone(),
            loop_depth: self.loop_depth,
            in_function: self.in_function,
            terminated: self.terminated,
            fixed_width: self.fixed_width.clone(),
            const_ints: self.const_ints.clone(),
            path_types: self.path_types.clone(),
        }
    }

    fn lookup(&self, name: &str) -> Option<&Ty> {
        self.scopes.iter().rev().find_map(|scope| scope.get(name))
    }

    fn declare(&mut self, name: &str, ty: Ty) {
        if let Some(scope) = self.scopes.last_mut() {
            if !scope.contains_key(name) {
                self.order.push(name.to_string());
            }
            scope.insert(name.to_string(), ty);
        }
    }

    fn set_existing(&mut self, name: &str, ty: Ty) -> bool {
        for scope in self.scopes.iter_mut().rev() {
            if scope.contains_key(name) {
                scope.insert(name.to_string(), ty);
                return true;
            }
        }
        false
    }

    fn new_names_since(&self, base_scopes: &[HashMap<String, Ty>]) -> Vec<String> {
        let mut out = Vec::new();
        for scope in &self.scopes {
            for key in scope.keys() {
                let existed = base_scopes
                    .iter()
                    .any(|base_scope| base_scope.contains_key(key));
                if !existed && !out.contains(key) {
                    out.push(key.clone());
                }
            }
        }
        out
    }

    /// Loop bodies are checked in a forked environment so that narrowing facts
    /// established inside the loop do not leak out. Declarations made in the
    /// body must still reach `FnCheck.local_types`: the TIR uses those types to
    /// assign local slots and to propagate an annotation into an empty
    /// collection literal (`row: list[int] = []`). Adopt only names that did
    /// not exist before the loop; existing bindings keep their base types.
    fn adopt_loop_names(&mut self, body: &Env) {
        for name in &body.order {
            if self.lookup(name).is_some() {
                continue;
            }
            if let Some(ty) = body.lookup(name) {
                self.declare(name, ty.clone());
            }
        }
    }
}

fn merge_arms(base: &Env, arms: &[Env]) -> Env {
    let mut out = base.clone();
    let sets: Vec<Vec<String>> = arms
        .iter()
        .map(|arm| {
            if arm.terminated {
                Vec::new()
            } else {
                arm.new_names_since(&base.scopes)
            }
        })
        .collect();
    if sets.is_empty() {
        return out;
    }
    let mut common: Vec<String> = sets[0].clone();
    for set in &sets[1..] {
        common.retain(|name| set.contains(name));
    }
    for name in common {
        let types: Vec<Ty> = arms
            .iter()
            .filter_map(|arm| arm.lookup(&name).cloned())
            .collect();
        let joined = Ty::union(types);
        if base.lookup(&name).is_none() {
            out.order.push(name.clone());
        }
        out.declare(&name, joined);
    }
    out
}


impl<'a> Checker<'a> {
    fn func_ty_for_span(&self, start: usize) -> Ty {
        match self.sigs_by_span.get(&start) {
            Some(sig) => Ty::Func {
                params: sig.params[sig.receiver..].into(),
                names: sig.param_names[sig.receiver..].into(),
                ret: Rc::new(sig.ret.clone()),
                required: sig.required.saturating_sub(sig.receiver),
            },
            None => Ty::Any,
        }
    }

    fn check_all(&mut self) -> CheckedProgram {
        let decls = std::mem::take(&mut self.functions);
        let mut sigs: HashMap<String, FnSig> = HashMap::new();
        for decl in &decls {
            let sig = self.build_sig(decl);
            self.sigs_by_span.insert(decl.node.start, sig.clone());
            sigs.insert(decl.name.clone(), sig);
        }
        self.fn_sigs = sigs;
        for decl in &decls {
            if let Some(class_name) = &decl.class_name {
                if let Some(sig) = self.sigs_by_span.get(&decl.node.start).cloned() {
                    self.classes
                        .entry(class_name.clone())
                        .or_default()
                        .methods
                        .insert(decl.name.clone(), bind_method_ty(&sig));
                }
            }
        }
        self.silence += 1;
        let mut seed_env = Env::new();
        for name in &self.import_names {
            seed_env.declare(name, Ty::Any);
        }
        self.check_module_block(self.root, &mut seed_env);
        for scope in &seed_env.scopes {
            for (name, ty) in scope {
                self.globals.insert(name.clone(), ty.clone());
            }
        }
        self.silence -= 1;
        let mut env = Env::new();
        for (name, ty) in self.globals.clone() {
            env.declare(&name, ty);
        }
        for name in &self.import_names {
            env.declare(name, Ty::Any);
        }
        self.check_module_block(self.root, &mut env);
        let functions = std::mem::take(&mut self.checked_functions);
        let fn_by_span = std::mem::take(&mut self.checked_by_span);
        CheckedProgram {
            sigs: std::mem::take(&mut self.fn_sigs),
            classes: std::mem::take(&mut self.classes),
            aliases: std::mem::take(&mut self.aliases),
            functions,
            fn_by_span,
            fn_generics: std::mem::take(&mut self.fn_generics),
            generic_bounds: std::mem::take(&mut self.generic_bounds),
            const_generics: std::mem::take(&mut self.const_generics),
            call_instances: std::mem::take(&mut self.call_instances),
            enums: std::mem::take(&mut self.enums),
        }
    }

    fn check_module_block(&mut self, node: &'a Node, env: &mut Env) {
        for child in &node.children {
            match child.kind {
                NodeKind::Function | NodeKind::Extension => {
                    let (name, is_method, class_name) = function_decl_name(child, self.source);
                    let decl = DeclFn {
                        name: name.clone(),
                        node: child,
                        is_method,
                        class_name,
                    };
                    self.check_function_inline(&decl, env, false);
                    if env.lookup(&name).is_none() {
                        env.declare(&name, self.func_ty_for_span(child.start));
                    }
                }
                NodeKind::Class => self.check_class_defaults(child, env),
                NodeKind::Enum => {}
                NodeKind::Use => {
                    for name in use_bound_names(child, self.source) {
                        env.declare(&name, Ty::Any);
                    }
                }
                _ => self.check_stmt(child, env),
            }
        }
    }

    fn check_function_inline(&mut self, decl: &DeclFn<'a>, captured: &Env, _is_method_capture: bool) {
        if self.silence > 0 {
            return;        }
        let mut env = captured.fork();
        env.in_function = true;
        env.order.clear();
        env.fixed_width.clear();
        env.const_ints.clear();
        let sig = self
            .sigs_by_span
            .get(&decl.node.start)
            .cloned()
            .unwrap_or_else(|| FnSig {
            name: decl.name.clone(),
            params: Vec::new(),
            param_names: Vec::new(),
            ret: Ty::Unknown,
            required: 0,
            is_method: decl.is_method,
            receiver: if decl.is_method { 1 } else { 0 },
            variadic: false,
        });
        let mut generics: HashMap<String, u32> = self
            .fn_generics
            .get(&decl.name)
            .map(|params| params.iter().cloned().collect())
            .unwrap_or_default();
        if let Some(class_name) = &decl.class_name {
            if let Some(info) = self.classes.get(class_name) {
                for (name, id) in &info.generics {
                    generics.insert(name.clone(), *id);
                }
            }
        }
        let saved_generics = std::mem::replace(&mut self.active_generics, generics);
        for (i, name) in sig.param_names.iter().enumerate() {
            env.declare(name, sig.params[i].clone());
        }
        if decl.node.kind == NodeKind::Accessor {
            env.declare("field", Ty::Any);
            let is_set = decl.node.value.as_ref() == Some(&Const::Str("set".to_string()));
            if is_set {
                env.declare("value", Ty::Any);
            }
        }
        if let Some(body) = body_block(decl.node) {
            let sig_ret = sig.ret.clone();
            let saved = self.current_ret.replace(sig_ret);
            self.check_block_no_terminate_reset(body, &mut env);
            self.current_ret = saved;
        }
        let mut locals = Vec::with_capacity(env.order.len());
        let mut local_types = HashMap::new();
        let mut seen = std::collections::HashSet::new();
        for name in &env.order {
            if !seen.insert(name.clone()) {
                continue;
            }
            if let Some(ty) = env.lookup(name).cloned() {
                locals.push((name.clone(), ty.clone()));
                local_types.insert(name.clone(), ty);
            }
        }
        let index = self.checked_functions.len();
        self.checked_by_span.insert(decl.node.start, index);
        self.checked_functions.push(FnCheck {
            sig,
            locals,
            local_types,
        });
        self.active_generics = saved_generics;
    }

    fn check_class_defaults(&mut self, node: &'a Node, env: &mut Env) {
        let class_name = first_identifier_text(node, self.source).unwrap_or_default();
        let Some(body) = block_of_class(node) else {
            return;
        };
        for child in &body.children {
            match child.kind {
                NodeKind::Assign => {
                    let target = child.children.first().cloned();
                    if let (Some(target), Some(value)) = (target, child.children.get(1)) {
                        let vty = self.check_expr(value, env);
                        let name = match target.kind {
                            NodeKind::Identifier => Some(self.text_of(&target)),
                            NodeKind::Typed => target
                                .children
                                .first()
                                .map(|n| self.text_of(n)),
                            _ => None,
                        };
                        if let Some(name) = name {
                            let field_ty = self
                                .classes
                                .get(&class_name)
                                .and_then(|info| info.fields.get(&name).cloned());
                            match field_ty {
                                Some(Ty::Unknown) | None => {
                                    let refined = if vty == Ty::Unknown { Ty::Any } else { vty };
                                    self.insert_class_field(&class_name, &name, refined);
                                }
                                Some(known) => {
                                    if !assignable(&known, &vty, &self.classes) {
                                        self.error(
                                            value,
                                            format!(
                                                "cannot assign value of type '{}' to field '{}' of type '{}'",
                                                vty, name, known
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                NodeKind::Typed => {}                NodeKind::Function | NodeKind::Accessor => {
                    let decl = DeclFn {
                        name: match child.kind {
                            NodeKind::Function => {
                                first_identifier_text(child, self.source).unwrap_or_default()
                            }
                            _ => child
                                .children
                                .first()
                                .map(|c| self.text_of(c))
                                .unwrap_or_default(),
                        },
                        node: child,
                        is_method: true,
                        class_name: Some(class_name.clone()),
                    };
                    self.check_function_inline(&decl, env, true);
                }
                _ => {
                    self.check_stmt(child, env);
                }
            }
        }
    }

    fn insert_class_field(&mut self, class_name: &str, name: &str, ty: Ty) {
        if let Some(info) = self.classes.get_mut(class_name) {
            info.fields.insert(name.to_string(), ty);
        }
    }

    fn refine_class_field(&mut self, class_name: &str, name: &str, ty: Ty) {
        if let Some(info) = self.classes.get_mut(class_name) {
            match info.fields.get(name) {
                Some(Ty::Unknown) => {
                    info.fields.insert(name.to_string(), ty);
                }
                None => {
                    info.fields.insert(name.to_string(), ty);
                }
                _ => {}
            }
        }
    }

    /// Raw inherited field lookup. Unlike `class_field`, the `Unknown` marker
    /// is preserved so a later assignment can refine it to the value's type.
    fn class_field_raw(&self, class_name: &str, name: &str) -> Option<Ty> {
        let mut current = Some(class_name.to_string());
        let mut seen = Vec::new();
        while let Some(name_c) = current {
            if seen.iter().any(|n| n == &name_c) {
                return None;
            }
            seen.push(name_c.clone());
            let info = self.classes.get(&name_c)?;
            if let Some(field) = info.fields.get(name) {
                return Some(field.clone());
            }
            current = info.bases.first().cloned();
        }
        None
    }

    fn class_field(&self, class_name: &str, name: &str) -> Option<Ty> {
        self.class_field_raw(class_name, name).map(refine_unknown)
    }

    fn class_method(&self, class_name: &str, name: &str) -> Option<Ty> {
        let mut current = Some(class_name.to_string());
        let mut seen = Vec::new();
        while let Some(name_c) = current {
            if seen.iter().any(|n| n == &name_c) {
                return None;
            }
            seen.push(name_c.clone());
            let info = self.classes.get(&name_c)?;
            if let Some(method) = info.methods.get(name) {
                return Some(method.clone());
            }
            current = info.bases.first().cloned();
        }
        None
    }

    fn class_has_setter(&self, class_name: &str, name: &str) -> bool {
        let mut current = Some(class_name.to_string());
        let mut seen = Vec::new();
        while let Some(name_c) = current {
            if seen.iter().any(|n| n == &name_c) {
                return false;
            }
            seen.push(name_c.clone());
            let Some(info) = self.classes.get(&name_c) else {
                return false;
            };
            if info.setters.iter().any(|s| s == name) {
                return true;
            }
            current = info.bases.first().cloned();
        }
        false
    }

    fn class_has_getattr(&self, class_name: &str) -> bool {
        let mut current = Some(class_name.to_string());
        let mut seen = Vec::new();
        while let Some(name_c) = current {
            if seen.iter().any(|n| n == &name_c) {
                return false;
            }
            seen.push(name_c.clone());
            let Some(info) = self.classes.get(&name_c) else {
                return false;
            };
            if info.has_getattr {
                return true;
            }
            current = info.bases.first().cloned();
        }
        false
    }

    fn build_sig(&mut self, decl: &DeclFn) -> FnSig {
        let node = decl.node;
        if node.kind == NodeKind::Accessor {
            let is_set = node.value.as_ref() == Some(&Const::Str("set".to_string()));
            let mut params = vec![Ty::Class(Rc::from(decl.class_name.clone().unwrap_or_default()))];
            let mut param_names = vec!["self".to_string()];
            if is_set {
                params.push(Ty::Any);
                param_names.push("value".to_string());
            }
            let ret = if is_set { Ty::None_ } else { Ty::Any };
            return FnSig {
                name: decl.name.clone(),
                params,
                param_names,
                ret,
                required: 1,
                is_method: true,
                receiver: 1,
                variadic: false,
            };
        }
        // Bring this declaration's type parameters into scope before parsing
        // annotations, so `x: T` resolves to a type variable instead of an
        // unknown type error.
        let saved_generics = std::mem::replace(&mut self.active_generics, HashMap::new());
        let mut type_params = Vec::new();
        if let Some(tp) = node.children.iter().find(|c| c.kind == NodeKind::TypeParams) {
            for name_node in &tp.children {
                let name = self.text_of(name_node);
                let id = self.next_generic_id;
                self.next_generic_id += 1;
                if let Some(Const::Str(bound)) = &name_node.value {
                    self.register_generic_bound(id, &name, bound, name_node, true);
                }
                type_params.push((name.clone(), id));
                self.active_generics.insert(name, id);
            }
        }
        // Methods see their declaring class's type parameters.
        if let Some(class_name) = &decl.class_name {
            if let Some(info) = self.classes.get(class_name) {
                for (name, id) in &info.generics {
                    self.active_generics.insert(name.clone(), *id);
                }
            }
        }
        self.fn_generics.insert(decl.name.clone(), type_params);

        let mut params: Vec<Ty> = Vec::new();
        let mut param_names: Vec<String> = Vec::new();
        let mut param_class_args: Vec<Option<(String, Vec<Ty>)>> = Vec::new();
        let mut required = 0usize;
        let mut variadic = false;
        let mut receiver = 0usize;
        if decl.is_method {
            let class_name = decl.class_name.clone().unwrap_or_default();
            params.push(Ty::Class(Rc::from(class_name)));
            param_names.push("self".to_string());
            param_class_args.push(None);
            receiver = 1;
        }
        if let Some(params_node) = node.children.iter().find(|c| c.kind == NodeKind::Tuple) {
            for param in &params_node.children {
                let pname = param_name_text(param, self.source).unwrap_or_default();
                let inner = param.children.first();
                let is_variadic = matches!(
                    inner.map(|i| i.kind),
                    Some(NodeKind::Unary)
                );
                let has_default = matches!(inner.map(|i| i.kind), Some(NodeKind::Assign));
                let ty = match param_type_node(param) {
                    Some(t) => {
                        let ty = self.parse_annotation_node(t);
                        let class_args = self.class_annotation_args.get(&t.start).cloned();
                        param_class_args.push(class_args);
                        ty
                    }
                    None => {
                        param_class_args.push(None);
                        if is_variadic {
                            if self.strict_dynamic {
                                self.error(
                                    param,
                                    format!(
                                        "parameter '*{}' of '{}' is variadic, which is not allowed in un build (fully typed mode)",
                                        pname, decl.name
                                    ),
                                );
                            }
                            Ty::Any
                        } else if pname.is_empty() {
                            if self.strict_dynamic {
                                self.error(
                                    param,
                                    format!(
                                        "unnamed parameter of '{}' is not allowed in un build (fully typed mode)",
                                        decl.name
                                    ),
                                );
                            }
                            Ty::Unknown
                        } else {
                            self.error(
                                param,
                                format!(
                                    "parameter '{pname}' of '{}' requires a type annotation",
                                    decl.name
                                ),
                            );
                            Ty::Unknown
                        }
                    }
                };
                if is_variadic {
                    variadic = true;
                } else if !has_default {
                    required += 1;
                }
                params.push(ty);
                param_names.push(pname);
            }
        }
        self.fn_param_class_args
            .insert(decl.name.clone(), param_class_args);
        let ret_child = match node.kind {
            NodeKind::Function | NodeKind::Accessor => node.children.get(3),
            NodeKind::Extension => node.children.get(4),
            _ => None,
        };
        let ret = ret_child
            .filter(|c| c.kind == NodeKind::Identifier)
            .map(|t| {
                let text = self.text_of(t);
                let (start, length) = self.span(t);
                self.parse_type_text(&text, (start, length), 0)
            });
        let ret = match ret {
            Some(Ty::Unknown) => Ty::Unknown,
            Some(ty) => ty,
            None => {
                if decl.name == "__init__" {
                    Ty::None_
                } else {
                    self.error(
                        node,
                        format!("function '{}' requires a return type annotation", decl.name),
                    );
                    Ty::Unknown
                }
            }
        };
        self.active_generics = saved_generics;
        FnSig {
            name: decl.name.clone(),
            params,
            param_names,
            ret,
            required: required + receiver,
            is_method: decl.is_method,
            receiver,
            variadic,
        }
    }
}

fn bind_method_ty(sig: &FnSig) -> Ty {
    Ty::Func {
        params: sig.params[sig.receiver..].into(),
        names: sig.param_names[sig.receiver..].into(),
        ret: Rc::new(sig.ret.clone()),
        required: sig.required.saturating_sub(sig.receiver),
    }
}


impl<'a> Checker<'a> {
    fn check_block_no_terminate_reset(&mut self, node: &'a Node, env: &mut Env) {
        for child in &node.children {
            self.check_stmt(child, env);
        }
    }

    fn check_block(&mut self, node: &'a Node, env: &mut Env) {
        for child in &node.children {
            self.check_stmt(child, env);
        }
    }

    fn check_stmt(&mut self, node: &'a Node, env: &mut Env) {
        // A type alias is a declaration, not a value: its children are the
        // name and the type-expression text, never expressions to evaluate.
        if kind_is(node, "TypeAlias") {
            return;
        }
        match node.kind {
            NodeKind::Block => self.check_block(node, env),
            NodeKind::Assign => self.check_assign(node, env),
            NodeKind::Return => self.check_return(node, env),
            NodeKind::If => self.check_if(node, env),
            NodeKind::While => self.check_while(node, env),
            NodeKind::For => self.check_for(node, env),
            NodeKind::Match => self.check_match(node, env),
            NodeKind::Break | NodeKind::Skip => {
                if env.loop_depth == 0 {
                    let kind = if node.kind == NodeKind::Break {
                        "'break' outside loop"
                    } else {
                        "'skip' outside loop"
                    };
                    self.error(node, kind);
                } else {
                    env.terminated = true;
                }
            }
            NodeKind::Try => self.check_try(node, env),
            NodeKind::Using => {
                if let Some(assign) = node.children.first() {
                    self.check_stmt(assign, env);
                }
            }
            NodeKind::Defer => {
                if let Some(body) = node.children.first() {
                    self.check_stmt(body, env);
                }
            }
            NodeKind::Use => {
                for name in use_bound_names(node, self.source) {
                    env.declare(&name, Ty::Any);
                }
            }
            NodeKind::Function | NodeKind::Extension => {
                let (name, is_method, class_name) = function_decl_name(node, self.source);
                let decl = DeclFn {
                    name: name.clone(),
                    node,
                    is_method,
                    class_name,
                };
                self.check_function_inline(&decl, env, false);
                if env.lookup(&name).is_none() {
                    env.declare(&name, self.func_ty_for_span(node.start));
                }
            }
            NodeKind::Class => {
                self.check_class_defaults(node, env);
                if let Some(name) = first_identifier_text(node, self.source) {
                    if env.lookup(&name).is_none() {
                        env.declare(&name, Ty::Any);
                    }
                }
            }
            NodeKind::Enum => {
                if let Some(name) = first_identifier_text(node, self.source) {
                    if env.lookup(&name).is_none() {
                        env.declare(&name, Ty::Any);
                    }
                }
            }
            NodeKind::Typed => {
                self.error(node, "type annotation is not a statement");
            }
            NodeKind::Branch | NodeKind::ElIf | NodeKind::IfCase => {
                let cond = node.children.first();
                let body = node.children.get(1);
                if let Some(cond) = cond {
                    self.check_condition(cond, env);
                }
                if let Some(body) = body {
                    if body.kind == NodeKind::Block {
                        self.check_block_no_terminate_reset(body, env);
                    } else {
                        self.check_stmt(body, env);
                    }
                }
            }
            NodeKind::Else => {
                for child in &node.children {
                    if child.kind == NodeKind::Block {
                        self.check_block_no_terminate_reset(child, env);
                    } else {
                        self.check_stmt(child, env);
                    }
                }
            }
            _ => {
                self.check_expr(node, env);
            }
        }
    }

    fn check_assign(&mut self, node: &'a Node, env: &mut Env) {
        let Some(target) = node.children.first() else {
            for child in &node.children {
                self.check_expr(child, env);
            }
            return;
        };
        let Some(value) = node.children.get(1) else {
            self.check_expr(target, env);
            return;
        };
        if target.kind == NodeKind::Identifier {
            let value_text = self.text_of(value);
            if self.try_type_text(&value_text).is_some()
                && self.aliases.contains_key(&self.text_of(target))
            {
                return;
            }
        }
        match target.kind {
            NodeKind::Typed => {
                let Some(inner) = target.children.first() else {
                    return;
                };
                let annotation_node = target.children.get(1);
                let annotation_text = annotation_node.map(|t| self.text_of(t));
                let ty = annotation_node
                    .map(|t| self.parse_annotation_node(t))
                    .unwrap_or(Ty::Unknown);
                let annotation_text_str = annotation_text.as_deref();
                let fixed_width = annotation_text_str
                    .and_then(|text| self.fixed_width_bounds_resolved(text));
                let value_const = self.const_int_expr(value, env);
                if let Some((fw_name, range)) = fixed_width {
                    if let Some(constant) = value_const {
                        if constant < range.0 || constant > range.1 {
                            self.error(
                                value,
                                format!(
                                    "value {constant} out of range for {fw_name} ({0}..={1})",
                                    range.0, range.1
                                ),
                            );
                        }
                    }
                }
                match inner.kind {
                    NodeKind::Identifier => {
                        if let Some(node) = annotation_node {
                            if let Some(entry) =
                                self.class_annotation_args.get(&node.start).cloned()
                            {
                                self.pending_class_args.insert(value.start, entry);
                            }
                        }
                        let vty = self.check_expr(value, env);
                        self.pending_class_args.remove(&value.start);
                        self.note_bound_class_args(inner, value);
                        // An explicit `Box[int]` annotation fixes the class
                        // instantiation for this variable and must agree with
                        // the arguments inferred at the constructor call.
                        if let Some(node) = annotation_node {
                            if let Some((class_name, expected_args)) =
                                self.class_annotation_args.get(&node.start).cloned()
                            {
                                let mismatches: Vec<(Ty, Ty)> = self
                                    .class_expr_args
                                    .get(&value.start)
                                    .filter(|(actual_name, _)| *actual_name == class_name)
                                    .map(|(_, actual_args)| {
                                        actual_args
                                            .iter()
                                            .zip(expected_args.iter())
                                            .filter(|(actual, expected)| {
                                                !assignable(expected, actual, &self.classes)
                                            })
                                            .map(|(actual, expected)| (actual.clone(), expected.clone()))
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                for (actual, expected) in mismatches {
                                    self.error(
                                        value,
                                        format!("expects '{expected}', got '{actual}'"),
                                    );
                                }
                                self.class_var_args.insert(
                                    self.text_of(inner),
                                    (class_name, expected_args),
                                );
                            }
                        }
                        let vty_is_int = vty == Ty::Int;
                        self.bind_annotated(inner, ty, vty, env);
                        let name = self.text_of(inner);
                        if let Some((fw_name, range)) = fixed_width {
                            env.fixed_width
                                .insert(name.clone(), (fw_name.to_string(), range));
                        } else {
                            env.fixed_width.remove(&name);
                        }
                        // Remember (or forget) the variable's constant value so
                        // a later `y: i8 = x + 1` can be range-checked.
                        if vty_is_int {
                            if let Some(value) = value_const {
                                env.const_ints.insert(name, value);
                            } else {
                                env.const_ints.remove(&name);
                            }
                        } else {
                            env.const_ints.remove(&name);
                        }
                    }
                    NodeKind::Tuple => {
                        let vty = self.check_expr(value, env);
                        self.bind_tuple(inner, Some(ty), vty, env, node);
                    }
                    _ => {
                        self.check_expr(value, env);
                    }
                }
            }
            NodeKind::Identifier => {
                let value_const = self.const_int_expr(value, env);
                let vty = self.check_expr(value, env);
                let name = self.text_of(target);
                self.note_bound_class_args(target, value);
                if let Some((fw_name, (lo, hi))) = env.fixed_width.get(&name).cloned() {
                    if let Some(constant) = value_const {
                        if constant < lo || constant > hi {
                            self.error(
                                value,
                                format!("value {constant} out of range for {fw_name} ({lo}..={hi})"),
                            );
                        }
                    }
                }
                if vty == Ty::Int {
                    if let Some(value) = value_const {
                        env.const_ints.insert(name.clone(), value);
                    } else {
                        env.const_ints.remove(&name);
                    }
                } else {
                    env.const_ints.remove(&name);
                }
                self.bind_name(&name, vty, env, target);
            }
            NodeKind::Tuple => {
                let vty = self.check_expr(value, env);
                self.bind_tuple(target, None, vty, env, node);
            }
            NodeKind::Property => {
                let vty = self.check_expr(value, env);
                let Some(receiver) = target.children.first() else {
                    return;
                };
                let Some(member) = target.children.get(1) else {
                    return;
                };
                let rty = self.check_expr(receiver, env);
                let member_name = self.text_of(member);
                self.assign_member(receiver, rty, &member_name, vty, node, env);
            }
            NodeKind::Index => {
                let vty = self.check_expr(value, env);
                let Some(obj) = target.children.first() else {
                    return;
                };
                let obj_ty = self.check_expr(obj, env);
                self.assign_index(target, obj_ty, vty, env);
            }
            NodeKind::Slice => {
                let vty = self.check_expr(value, env);
                let Some(obj) = target.children.first() else {
                    return;
                };
                let obj_ty = self.check_expr(obj, env);
                self.assign_index(target, obj_ty, vty, env);
            }
            _ => {
                self.check_expr(target, env);
                self.check_expr(value, env);
            }
        }
    }

    fn bind_annotated(&mut self, target: &Node, ann: Ty, vty: Ty, env: &mut Env) {
        if matches!(ann, Ty::Unknown) {
            env.declare(&self.text_of(target), Ty::Unknown);
            return;
        }
        if !assignable(&ann, &vty, &self.classes) {
            self.error(
                target,
                format!(
                    "cannot assign value of type '{}' to '{}' of type '{}'",
                    vty,
                    self.text_of(target),
                    ann
                ),
            );
        }
        env.declare(&self.text_of(target), ann);
    }

    fn bind_name(&mut self, name: &str, vty: Ty, env: &mut Env, node: &Node) {
        if let Some(current) = env.lookup(name).cloned() {
            if !assignable(&current, &vty, &self.classes) {
                self.error(
                    node,
                    format!(
                        "cannot assign value of type '{}' to '{name}' of type '{}'",
                        vty, current
                    ),
                );
            }
            let bound = if matches!(current, Ty::Unknown) { vty } else { current };
            env.set_existing(name, bound);
            return;
        }
        if let Some(current) = self.globals.get(name).cloned() {
            if !assignable(&current, &vty, &self.classes) {
                self.error(
                    node,
                    format!(
                        "cannot assign value of type '{}' to '{name}' of type '{}'",
                        vty, current
                    ),
                );
            }
            // `collect_module_var` pre-registers top-level names as Unknown;
            // replace the placeholder with the inferred type so a global class
            // instance keeps its class type in the second checking pass.
            let bound = if matches!(current, Ty::Unknown) { vty } else { current };
            env.declare(name, bound);
            return;
        }
        env.declare(name, vty);
    }

    fn bind_tuple(&mut self, target: &'a Node, _ann: Option<Ty>, vty: Ty, env: &mut Env, node: &Node) {
        let elem_tys: Vec<Ty> = match &vty {
            Ty::Tuple(items) => items.iter().cloned().collect(),
            Ty::Any => target.children.iter().map(|_| Ty::Any).collect(),
            _ => {
                self.error(
                    node,
                    format!("tuple destructure requires a tuple, got '{}'", vty),
                );
                target.children.iter().map(|_| Ty::Unknown).collect()
            }
        };
        for (index, item) in target.children.iter().enumerate() {
            let elem = elem_tys.get(index).cloned().unwrap_or(Ty::Unknown);
            match item.kind {
                NodeKind::Identifier => {
                    let name = self.text_of(item);
                    self.bind_name(&name, elem, env, item);
                }
                NodeKind::Typed => {
                    let Some(inner) = item.children.first() else {
                        continue;
                    };
                    let ty = item
                        .children
                        .get(1)
                        .map(|t| self.parse_annotation_node(t))
                        .unwrap_or(Ty::Unknown);
                    if !assignable(&ty, &elem, &self.classes) {
                        self.error(
                            item,
                            format!(
                                "tuple element type mismatch: cannot bind '{}' as '{}'",
                                elem, ty
                            ),
                        );
                    }
                    if inner.kind == NodeKind::Identifier {
                        env.declare(&self.text_of(inner), ty);
                    } else if inner.kind == NodeKind::Tuple {
                        self.bind_tuple(inner, None, elem, env, node);
                    }
                }
                NodeKind::Tuple => {
                    self.bind_tuple(item, None, elem, env, node);
                }
                _ => {
                    self.check_expr(item, env);
                }
            }
        }
    }

    fn assign_member(
        &mut self,
        receiver: &Node,
        rty: Ty,
        member: &str,
        vty: Ty,
        node: &Node,
        _env: &mut Env,
    ) {
        match &rty {
            Ty::Class(class) => {
                let class = class.to_string();
                let subst = self.receiver_subst(&class, receiver);
                if let Some(raw_field) = self.class_field_raw(&class, member) {
                    let known = substitute_generic(&raw_field, &subst);
                    let refined = refine_unknown(known.clone());
                    if !assignable(&refined, &vty, &self.classes) {
                        self.error(
                            node,
                            format!(
                                "cannot assign value of type '{}' to field '{}' of type '{}'",
                                vty, member, refined
                            ),
                        );
                    } else if matches!(known, Ty::Unknown) {
                        self.refine_class_field(&class, member, vty);
                    }
                    return;
                }
                let is_self = receiver.kind == NodeKind::Identifier && self.text_of(receiver) == "self";
                if is_self {
                    self.insert_class_field(&class, member, vty);
                    return;
                }
                if self.class_has_getattr(&class) {
                    return;
                }
                if self.class_has_setter(&class, member) {
                    return;
                }
                if self.class_method(&class, member).is_some() {
                    self.error(
                        node,
                        format!("'{class}' method '{member}' is not assignable"),
                    );
                    return;
                }
                self.error(
                    node,
                    format!("'{class}' object has no attribute '{member}'"),
                );
            }
            Ty::None_ => {
                self.error(node, "cannot assign member of 'none'");
            }
            Ty::Any | Ty::List(_) | Ty::Dict(..) | Ty::Set(_) | Ty::Tuple(_) | Ty::Str | Ty::Int | Ty::Float | Ty::Bool => {}
            other => {
                self.error(
                    node,
                    format!("member assignment on value of type '{}'", other),
                );
            }
        }
    }

    /// Element type produced when an iterable is assigned to a slice. The VM
    /// collects RHS values with `obj::to_list`, which accepts list, tuple, str,
    /// dict (as key/value pairs), runtime iterators and `__list__` dunders.
    fn slice_value_elem(&self, ty: &Ty) -> Option<Ty> {
        match ty {
            Ty::List(item) | Ty::Set(item) => Some((**item).clone()),
            Ty::Tuple(items) => Some(Ty::union(items.to_vec())),
            Ty::Str => Some(Ty::Str),
            Ty::Dict(key, value) => Some(Ty::Tuple(Rc::from(vec![(**key).clone(), (**value).clone()]))),
            // Iterators (e.g. `iter.range`) are dynamically typed at runtime.
            Ty::Any | Ty::Unknown | Ty::Class(_) | Ty::Generic { .. } => Some(Ty::Any),
            _ => None,
        }
    }

    fn assign_index(&mut self, target: &'a Node, obj_ty: Ty, vty: Ty, env: &mut Env) {
        let is_slice = target.kind == NodeKind::Slice;
        let elem = match &obj_ty {
            Ty::List(elem) => Some(refine_unknown((**elem).clone())),
            Ty::Dict(_, value) if !is_slice => Some((**value).clone()),
            Ty::Str => {
                self.error_span(target.start, target.length, "string assignment does not support item assignment");
                None
            }
            Ty::Tuple(items) => {
                self.error_span(target.start, target.length, "tuple does not support item assignment");
                let _ = items;
                None
            }
            Ty::Any => Some(Ty::Any),
            Ty::Unknown => Some(Ty::Unknown),
            _ => {
                self.error_span(
                    target.start,
                    target.length,
                    format!("value of type '{}' does not support item assignment", obj_ty),
                );
                None
            }
        };
        for index in target.children.iter().skip(1) {
            let _ = self.check_expr(index, env);
        }
        if let Some(elem) = elem {
            if is_slice {
                // A slice assignment replaces a range with *all* elements of
                // the RHS iterable, so the RHS itself must be iterable and its
                // elements must fit the list element type.
                match self.slice_value_elem(&vty) {
                    Some(item) if assignable(&elem, &item, &self.classes) => {}
                    Some(_) => self.error_span(
                        target.start,
                        target.length,
                        format!("cannot assign value of type '{}' to slice of type '{}'", vty, elem),
                    ),
                    None => self.error_span(
                        target.start,
                        target.length,
                        format!("slice assignment requires an iterable, got '{}'", vty),
                    ),
                }
            } else if !assignable(&elem, &vty, &self.classes) {
                self.error_span(
                    target.start,
                    target.length,
                    format!("cannot assign value of type '{}' to index of type '{}'", vty, elem),
                );
            }
        }
    }
}


impl<'a> Checker<'a> {
    fn check_return(&mut self, node: &'a Node, env: &mut Env) {
        let sig_ret = self.current_ret.take();
        match node.children.first() {
            None => {
                if let Some(ret) = sig_ret {
                    self.expect_return_value(ret, None, node);
                }
            }
            Some(expr) => {
                let vty = self.check_expr(expr, env);
                if let Some(ret) = sig_ret {
                    self.expect_return_value(ret, Some(vty), node);
                }
            }
        }
        env.terminated = true;
    }

    fn expect_return_value(&mut self, ret: Ty, value: Option<Ty>, node: &'a Node) {
        match value {
            None => {
                if !matches!(ret, Ty::None_ | Ty::Any | Ty::Unknown) {
                    self.error(
                        node,
                        format!("function must return a value of type '{}'", ret),
                    );
                }
            }
            Some(vty) => {
                if !assignable(&ret, &vty, &self.classes) {
                    self.error(
                        node,
                        format!(
                            "cannot return value of type '{}' from a function returning '{}'",
                            vty, ret
                        ),
                    );
                }
            }
        }
    }

    fn check_condition(&mut self, node: &'a Node, env: &mut Env) {
        let ty = self.check_expr(node, env);
        if !matches!(ty, Ty::Bool | Ty::Any | Ty::Unknown) {
            self.error(
                node,
                format!("condition must be a bool, got '{}'", ty),
            );
        }
    }

    /// FE-01 represents `case p if cond -> body` as
    /// `Case[Guard[p, cond], body]`; `Case.children[1]` stays the body.
    fn case_pattern_and_guard<'n>(&self, case: &'n Node) -> (&'n Node, Option<&'n Node>) {
        let Some(first) = case.children.first() else {
            return (case, None);
        };
        if kind_is(first, "Guard") {
            (
                first.children.first().unwrap_or(first),
                first.children.get(1),
            )
        } else {
            (first, None)
        }
    }

    /// Collect static narrowing facts from a condition. `and`-joined `is` /
    /// `is not` tests keep working exactly as before; in addition, a test may
    /// now be nested under `not` or written with a `type(x)` call as its left
    /// operand. Parentheses are erased by FE-01's parser, so `(x is T)` already
    /// takes the plain `is` path. Everything else stays ignored (no false
    /// facts).
    fn narrowing_facts(&self, cond: &Node, env: &Env) -> Vec<NarrowFact> {
        let mut out = Vec::new();
        self.collect_narrowing(cond, env, &mut out, true);
        out
    }

    /// `positive` tracks how many enclosing `not` operators wrap `cond`.
    /// Existing conditions have no `not`, so they keep their original facts.
    fn collect_narrowing(
        &self,
        cond: &Node,
        env: &Env,
        out: &mut Vec<NarrowFact>,
        positive: bool,
    ) {
        if cond.kind == NodeKind::Binary && cond.op == Some(TokenType::And) {
            for child in &cond.children {
                self.collect_narrowing(child, env, out, positive);
            }
            return;
        }
        // `not` flips the polarity of the facts it wraps. Only a single
        // recovered fact may be inverted: `not (a and b)` is an `or` by De
        // Morgan and does not narrow either operand individually.
        if cond.kind == NodeKind::Unary && cond.op == Some(TokenType::Not) {
            if let Some(inner) = cond.children.first() {
                let mut inverted = Vec::new();
                self.collect_narrowing(inner, env, &mut inverted, !positive);
                if inverted.len() == 1 {
                    out.extend(inverted);
                }
            }
            return;
        }
        if cond.kind != NodeKind::Binary
            || !matches!(cond.op, Some(TokenType::Is) | Some(TokenType::IsNot))
            || cond.children.len() != 2
        {
            return;
        }
        let lhs = &cond.children[0];
        let rhs = &cond.children[1];
        let Some(target) = self.narrowing_target(lhs, env) else {
            return;
        };
        let current = match &target {
            NarrowTarget::Name(name) => env.lookup(name).cloned(),
            NarrowTarget::Path(parts) => self.path_current_ty(env, parts),
        };
        let Some(current) = current else {
            return;
        };
        let Some(test) = is_type_rhs(self, rhs) else {
            return;
        };
        let yes = intersect_ty(&current, &test);
        let no = subtract_ty(&current, &test);
        let (when_true, when_false) = if cond.op == Some(TokenType::Is) {
            (
                yes.unwrap_or_else(|| current.clone()),
                no.unwrap_or_else(|| current.clone()),
            )
        } else {
            (
                no.unwrap_or_else(|| current.clone()),
                yes.unwrap_or_else(|| current.clone()),
            )
        };
        let (when_true, when_false) = if positive {
            (when_true, when_false)
        } else {
            (when_false, when_true)
        };
        let (name, path) = match target {
            NarrowTarget::Name(name) => (name, false),
            NarrowTarget::Path(parts) => (parts.join("."), true),
        };
        out.push(NarrowFact {
            name,
            when_true,
            when_false,
            path,
        });
    }

    /// Binding narrowed by an `is` / `is not` test. A bare identifier is the
    /// original case. `type(x) is T` narrows `x` too: the runtime `is` operator
    /// accepts the type object returned by `type()`. A locally shadowed
    /// `type` is not the builtin and is deliberately left alone. A dotted
    /// property path rooted at an identifier (`b.v`, `a.b.c`) narrows that
    /// path when every segment resolves to an annotated class field; the
    /// declared field type on the class is never mutated.
    fn narrowing_target(&self, lhs: &Node, env: &Env) -> Option<NarrowTarget> {
        if lhs.kind == NodeKind::Identifier {
            return Some(NarrowTarget::Name(self.text_of(lhs)));
        }
        if lhs.kind == NodeKind::Call
            && lhs.children.len() == 2
            && env.lookup("type").is_none()
        {
            let callee = &lhs.children[0];
            let args = &lhs.children[1];
            if callee.kind == NodeKind::Identifier
                && self.text_of(callee) == "type"
                && args.kind == NodeKind::Tuple
                && args.children.len() == 1
                && args.children[0].kind == NodeKind::Identifier
            {
                return Some(NarrowTarget::Name(self.text_of(&args.children[0])));
            }
            return None;
        }
        let parts = self.path_parts(lhs)?;
        if parts.len() < 2 || self.path_current_ty(env, &parts).is_none() {
            return None;
        }
        Some(NarrowTarget::Path(parts))
    }

    /// Split a property access rooted at a bare identifier into its canonical
    /// dotted spelling (`b`, `b.v`, `a.b.c`). The dotted spelling doubles as
    /// the lookup key in `Env::path_types`. Anything else — calls, indexing,
    /// optional chaining, non-identifier members — is deliberately ignored so
    /// no false fact is ever recorded.
    fn path_parts(&self, node: &Node) -> Option<Vec<String>> {
        if node.op == Some(TokenType::QuestionDot) {
            return None;
        }
        if node.kind == NodeKind::Identifier {
            return Some(vec![self.text_of(node)]);
        }
        if node.kind != NodeKind::Property || node.children.len() != 2 {
            return None;
        }
        let member = &node.children[1];
        if member.kind != NodeKind::Identifier {
            return None;
        }
        let mut parts = self.path_parts(&node.children[0])?;
        parts.push(self.text_of(member));
        Some(parts)
    }

    /// Static type of a dotted path, resolved through annotated class fields.
    /// A previously narrowed type in `env` wins; otherwise the receiver must
    /// be a class instance and every field segment must carry a concrete
    /// annotation. An unannotated (`Unknown`) field is left alone.
    fn path_current_ty(&self, env: &Env, parts: &[String]) -> Option<Ty> {
        if let Some(ty) = env.path_types.get(&parts.join(".")) {
            return Some(ty.clone());
        }
        let mut ty = env.lookup(&parts[0])?.clone();
        for seg in &parts[1..] {
            let Ty::Class(class) = &ty else {
                return None;
            };
            let field = self.raw_class_field(class, seg)?;
            if matches!(field, Ty::Unknown) {
                return None;
            }
            ty = field;
        }
        Some(ty)
    }

    /// Class-field lookup that preserves `Ty::Unknown` (unannotated field)
    /// instead of collapsing it to `Any` like `class_field` does. Used only
    /// to decide whether a path is safe to narrow.
    fn raw_class_field(&self, class_name: &str, name: &str) -> Option<Ty> {
        let mut current = Some(class_name.to_string());
        let mut seen = Vec::new();
        while let Some(class) = current {
            if seen.iter().any(|c| c == &class) {
                return None;
            }
            seen.push(class.clone());
            let info = self.classes.get(&class)?;
            if let Some(field) = info.fields.get(name) {
                return Some(field.clone());
            }
            current = info.bases.first().cloned();
        }
        None
    }

    fn check_if(&mut self, node: &'a Node, env: &mut Env) {
        if node.kind == NodeKind::If && has_if_cases(node) {
            self.check_if_branches(node, env);
            return;
        }
        let (cond, body, else_branch) = (
            node.children.first(),
            node.children.get(1),
            node.children.get(2),
        );
        if let Some(cond) = cond {
            self.check_condition(cond, env);
        }
        let base = env.clone();
        let facts = cond.map(|c| self.narrowing_facts(c, &base)).unwrap_or_default();
        let mut arm_envs: Vec<Env> = Vec::new();
        if let Some(body) = body {
            let mut arm = base.fork();
            apply_narrow(&mut arm, &facts, true);
            self.check_block_no_terminate_reset(body, &mut arm);
            arm_envs.push(arm);
        } else {
            arm_envs.push(base.fork());
        }
        if let Some(else_branch) = else_branch {
            let mut arm = base.fork();
            apply_narrow(&mut arm, &facts, false);
            self.check_stmt(else_branch, &mut arm);
            arm_envs.push(arm);
        } else {
            arm_envs.push(base.fork());
        }
        let merged = merge_arms(&base, &arm_envs);
        *env = merged;
    }

    fn check_if_branches(&mut self, node: &'a Node, env: &mut Env) {
        let base = env.clone();
        let mut arm_envs: Vec<Env> = Vec::new();
        // Facts accumulated from earlier conditions being false; each `elif`
        // body also sees its own condition as true, and `else` sees all false.
        let mut prior_false: Vec<NarrowFact> = Vec::new();
        for child in &node.children {
            match child.kind {
                NodeKind::Branch | NodeKind::ElIf | NodeKind::IfCase => {
                    let cond = child.children.first();
                    let body = child.children.get(1);
                    if let Some(cond) = cond {
                        self.check_condition(cond, env);
                    }
                    let mut arm = base.fork();
                    apply_narrow(&mut arm, &prior_false, false);
                    if let Some(cond) = cond {
                        let facts = self.narrowing_facts(cond, &arm);
                        apply_narrow(&mut arm, &facts, true);
                        prior_false.extend(facts);
                    }
                    if let Some(body) = body {
                        self.check_block_no_terminate_reset(body, &mut arm);
                    }
                    arm_envs.push(arm);
                }
                NodeKind::Else => {
                    let mut arm = base.fork();
                    apply_narrow(&mut arm, &prior_false, false);
                    for body in &child.children {
                        self.check_block_no_terminate_reset(body, &mut arm);
                    }
                    arm_envs.push(arm);
                }
                _ => {
                    let mut arm = base.fork();
                    self.check_stmt(child, &mut arm);
                    arm_envs.push(arm);
                }
            }
        }
        let has_else = node.children.iter().any(|c| c.kind == NodeKind::Else);
        if !has_else {
            arm_envs.push(base.fork());
        }
        let merged = merge_arms(&base, &arm_envs);
        *env = merged;
    }

    fn check_while(&mut self, node: &'a Node, env: &mut Env) {
        let cond = node.children.first();
        if let Some(cond) = cond {
            self.check_condition(cond, env);
        }
        let mut base = env.clone();
        let mut arm = base.fork();
        if let Some(cond) = cond {
            let facts = self.narrowing_facts(cond, &base);
            apply_narrow(&mut arm, &facts, true);
        }
        arm.loop_depth += 1;
        if let Some(body) = node.children.get(1) {
            self.check_block_no_terminate_reset(body, &mut arm);
        }
        base.adopt_loop_names(&arm);
        *env = base;
    }

    fn check_for(&mut self, node: &'a Node, env: &mut Env) {
        let target = node.children.first();
        let iter = node.children.get(1);
        let body = node.children.get(2);
        let elem_ty = iter.map(|i| self.check_iter_elem(i, env)).unwrap_or(Ty::Any);
        if let Some(target) = target {
            self.bind_for_target(target, elem_ty, env);
        }
        let mut base = env.clone();
        let mut arm = base.fork();
        arm.loop_depth += 1;
        if let Some(body) = body {
            self.check_block_no_terminate_reset(body, &mut arm);
        }
        base.adopt_loop_names(&arm);
        *env = base;
    }

    fn check_iter_elem(&mut self, node: &'a Node, env: &mut Env) -> Ty {
        if let Some(call) = iter_range_call(node, self.source) {
            for arg in &call.children[1].children {
                if arg.kind == NodeKind::Pair || arg.kind == NodeKind::Spread {
                    continue;
                }
                let ty = self.check_expr(arg, env);
                if !matches!(ty, Ty::Int | Ty::Any | Ty::Unknown) {
                    self.error(
                        arg,
                        format!("range bound must be an int, got '{}'", ty),
                    );
                }
            }
            return Ty::Int;
        }
        if node.kind == NodeKind::Binary && node.op == Some(TokenType::DotDot) {
            if let (Some(start), Some(end)) = (node.children.first(), node.children.get(1)) {
                let lty = self.check_expr(start, env);
                let rty = self.check_expr(end, env);
                if lty.is_integer_ish() && rty.is_integer_ish() {
                    return Ty::Int;
                }
                return Ty::Any;
            }
            return Ty::Any;
        }
        match self.check_expr(node, env) {
            Ty::List(elem) | Ty::Set(elem) => refine_unknown((*elem).clone()),
            Ty::Dict(key, _) => (*key).clone(),
            Ty::Tuple(items) => {
                Ty::union(items.iter().cloned().collect())
            }
            Ty::Str => Ty::Str,
            Ty::Any => Ty::Any,
            _ => Ty::Any,
        }
    }

    fn iter_array_sig(&mut self, node: &'a Node, env: &mut Env) -> Option<Ty> {
        let callee = node.children.first()?;
        if callee.kind != NodeKind::Property {
            return None;
        }
        let member = callee.children.get(1)?;
        let head = callee.children.first()?;
        if head.kind != NodeKind::Identifier || member.kind != NodeKind::Identifier {
            return None;
        }
        if self.text_of(head) != "iter" || self.text_of(member) != "array" {
            return None;
        }
        let args_node = node.children.get(1)?;
        if args_node.kind != NodeKind::Tuple {
            return Some(Ty::Any);
        }
        let args: Vec<&'a Node> = args_node.children.iter().collect();
        if args.len() != 2 {
            self.error(callee, format!("iter.array expects exactly 2 arguments, got {}", args.len()));
            return Some(Ty::Any);
        }
        let value_ty = self.check_expr(args[0], env);
        let size_ty = self.check_expr(args[1], env);
        if !matches!(size_ty, Ty::Int | Ty::Any) {
            self.error(args[1], format!("iter.array size must be an int, got '{}'", size_ty));
        }
        Some(match value_ty {
            Ty::Int => Ty::list(Ty::Int),
            Ty::Float => Ty::list(Ty::Float),
            other => {
                self.error(args[0], format!("iter.array value must be an int or float, got '{}'", other));
                Ty::list(Ty::Int)
            }
        })
    }

    fn iter_minmax_sig(&mut self, node: &'a Node, env: &mut Env) -> Option<Ty> {
        let callee = node.children.first()?;
        if callee.kind != NodeKind::Property {
            return None;
        }
        let member = callee.children.get(1)?;
        let head = callee.children.first()?;
        if head.kind != NodeKind::Identifier || member.kind != NodeKind::Identifier {
            return None;
        }
        let member_name = self.text_of(member);
        if self.text_of(head) != "iter" || (member_name != "min" && member_name != "max") {
            return None;
        }
        let args_node = node.children.get(1)?;
        if args_node.kind != NodeKind::Tuple {
            return Some(Ty::Any);
        }
        let args: Vec<&'a Node> = args_node.children.iter().collect();
        if args.len() != 1 {
            return Some(Ty::Any);
        }
        let arg_ty = self.check_expr(args[0], env);
        Some(match arg_ty {
            Ty::List(elem) => match elem.as_ref() {
                Ty::Int | Ty::Float => (*elem).clone(),
                _ => Ty::Any,
            },
            Ty::Any => Ty::Any,
            _ => Ty::Any,
        })
    }

    fn bind_for_target(&mut self, target: &'a Node, elem_ty: Ty, env: &mut Env) {        match target.kind {
            NodeKind::Identifier => {
                env.declare(&self.text_of(target), elem_ty);
            }
            NodeKind::Tuple => {
                let elems: Vec<Ty> = match &elem_ty {
                    Ty::Tuple(items) => items.iter().cloned().collect(),
                    _ => target.children.iter().map(|_| Ty::Any).collect(),
                };
                for (index, item) in target.children.iter().enumerate() {
                    let elem = elems.get(index).cloned().unwrap_or(Ty::Any);
                    match item.kind {
                        NodeKind::Identifier => {
                            env.declare(&self.text_of(item), elem);
                        }
                        NodeKind::Tuple => self.bind_for_target(item, elem, env),
                        _ => {
                            self.check_expr(item, env);
                        }
                    }
                }
            }
            _ => {
                self.check_expr(target, env);
            }
        }
    }

    fn check_match(&mut self, node: &'a Node, env: &mut Env) {
        let scrutinee = node.children.first();
        let scrut_ty = scrutinee.map(|s| self.check_expr(s, env)).unwrap_or(Ty::Any);
        self.check_match_exhaustive(node, &scrut_ty, env);
        let base = env.clone();
        let mut arm_envs: Vec<Env> = Vec::new();
        let mut any_arm = false;
        for child in &node.children {
            if child.kind != NodeKind::Case {
                continue;
            }
            any_arm = true;
            let (pattern, guard) = self.case_pattern_and_guard(child);
            let body = child.children.get(1);
            let mut arm = base.fork();
            self.check_pattern(pattern, &scrut_ty, &mut arm);
            if let Some(guard) = guard {
                self.check_condition(guard, &mut arm);
                let facts = self.narrowing_facts(guard, &arm);
                apply_narrow(&mut arm, &facts, true);
            }
            if let Some(body) = body {
                if body.kind == NodeKind::Block {
                    self.check_block_no_terminate_reset(body, &mut arm);
                } else {
                    self.check_stmt(body, &mut arm);
                }
            }
            arm_envs.push(arm);
        }
        if !any_arm {
            return;
        }
        let merged = merge_arms(&base, &arm_envs);
        *env = merged;
    }

    /// Static type denoted by a bare type-name pattern. `Unknown` means the
    /// name is known as a runtime type but has no precise static counterpart
    /// (`tuple`, `func`, `iter`); those still avoid a binding declaration.
    fn type_name_pattern_ty(&self, name: &str) -> Option<Ty> {
        Some(match name {
            "int" => Ty::Int,
            "float" => Ty::Float,
            "bool" => Ty::Bool,
            "str" => Ty::Str,
            "bytes" => Ty::Bytes,
            "none" => Ty::None_,
            "any" => Ty::Any,
            "list" => Ty::list(Ty::Any),
            "set" => Ty::Set(Rc::new(Ty::Any)),
            "dict" => Ty::dict(Ty::Any, Ty::Any),
            "tuple" | "func" | "iter" => Ty::Unknown,
            other => {
                if let Some(ty) = self.aliases.get(other) {
                    ty.clone()
                } else if self.classes.contains_key(other) {
                    Ty::Class(Rc::from(other))
                } else {
                    return None;
                }
            }
        })
    }

    /// A bare identifier pattern is a type test when it names a known type and
    /// is not shadowed by a local binding.
    fn pattern_type_ty(&self, pattern: &Node, env: &Env) -> Option<Ty> {
        if pattern.kind != NodeKind::Identifier {
            return None;
        }
        let name = self.text_of(pattern);
        if env.lookup(&name).is_some() {
            return None;
        }
        self.type_name_pattern_ty(&name)
    }

    fn push_type_coverage(ty: Ty, typed: &mut Vec<Ty>) {
        match ty {
            Ty::Union(members) => {
                for member in members.iter() {
                    Self::push_type_coverage(member.clone(), typed);
                }
            }
            other => typed.push(other),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_pattern_coverage(
        &mut self,
        pattern: &'a Node,
        env: &Env,
        has_wildcard: &mut bool,
        has_bool_true: &mut bool,
        has_bool_false: &mut bool,
        has_none: &mut bool,
        typed: &mut Vec<Ty>,
    ) {
        if kind_is(pattern, "OrPattern") {
            for alt in &pattern.children {
                self.collect_pattern_coverage(
                    alt,
                    env,
                    has_wildcard,
                    has_bool_true,
                    has_bool_false,
                    has_none,
                    typed,
                );
            }
            return;
        }
        match pattern.kind {
            NodeKind::Wildcard => *has_wildcard = true,
            NodeKind::Identifier => {
                if let Some(ty) = self.pattern_type_ty(pattern, env) {
                    Self::push_type_coverage(ty, typed);
                } else {
                    *has_wildcard = true;
                }
            }
            NodeKind::Boolean => match pattern.value.as_ref() {
                Some(Const::Bool(true)) => *has_bool_true = true,
                Some(Const::Bool(false)) => *has_bool_false = true,
                _ => {}
            },
            NodeKind::None => *has_none = true,
            NodeKind::Typed if pattern.children.len() == 2 => {
                typed.push(self.parse_annotation_node(&pattern.children[1]));
            }
            _ => {}
        }
    }

    fn check_match_exhaustive(&mut self, node: &'a Node, scrut_ty: &Ty, env: &Env) {
        let mut has_wildcard = false;
        let mut has_bool_true = false;
        let mut has_bool_false = false;
        let mut has_none = false;
        // A binding pattern (`x` / `x: T`) matches every value of its type,
        // while a type-name pattern (`int`, an alias, a class) covers only its
        // own type; both land in `typed` as type-level coverage.
        let mut typed: Vec<Ty> = Vec::new();
        for child in &node.children {
            if child.kind != NodeKind::Case {
                continue;
            }
            let (pattern, guard) = self.case_pattern_and_guard(child);
            // A guarded arm may fall through at runtime, so it cannot
            // discharge a static exhaustiveness obligation.
            if guard.is_some() {
                continue;
            }
            self.collect_pattern_coverage(
                pattern,
                env,
                &mut has_wildcard,
                &mut has_bool_true,
                &mut has_bool_false,
                &mut has_none,
                &mut typed,
            );
        }
        if has_wildcard {
            return;
        }
        let bool_covered = (has_bool_true && has_bool_false)
            || typed.iter().any(|t| ty_covers(t, &Ty::Bool));
        let none_covered = has_none || typed.iter().any(|t| ty_covers(t, &Ty::None_));
        let scrutinee = node.children.first();
        match scrut_ty {
            Ty::None_ => {
                if !none_covered {
                    self.error_match_exhaustive(
                        node,
                        scrutinee,
                        "expected a 'none' arm or a wildcard '_' arm",
                    );
                }
            }
            Ty::Bool => {
                if !bool_covered {
                    self.error_match_exhaustive(
                        node,
                        scrutinee,
                        "expected 'true' and 'false' arms or a wildcard '_' arm",
                    );
                }
            }
            Ty::Union(members) => {
                let uncovered: Vec<Ty> = members
                    .iter()
                    .filter(|member| {
                        let covered = match member {
                            Ty::Bool => bool_covered,
                            Ty::None_ => none_covered,
                            other => typed.iter().any(|t| ty_covers(t, other)),
                        };
                        !covered
                    })
                    .cloned()
                    .collect();
                if !uncovered.is_empty() {
                    let names = uncovered
                        .iter()
                        .map(|t| t.display())
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.error_match_exhaustive(
                        node,
                        scrutinee,
                        &format!("union arms do not cover: {names}"),
                    );
                }
            }
            Ty::Int | Ty::Float | Ty::Str | Ty::Unknown | Ty::Any | Ty::Tuple(_)
            | Ty::Generic { .. } => {
                if !typed.iter().any(|t| ty_covers(t, scrut_ty)) {
                    self.error_match_exhaustive(
                        node,
                        scrutinee,
                        "expected a wildcard '_' arm; the match arms do not cover every case",
                    );
                }
            }
            _ => {}
        }
    }

    fn error_match_exhaustive(&mut self, node: &'a Node, scrut: Option<&'a Node>, message: &str) {
        self.error(
            scrut.unwrap_or(node),
            format!("match exhaustiveness: {message}"),
        );
    }

    /// `Call` patterns come in two shapes (FE-01 contract): a class pattern
    /// `Name(a, b)` and an enum pattern `Enum.variant(a, b)`. Both carry a
    /// `Tuple` of nested sub-patterns; named fields use `Pair[name, pattern]`.
    fn check_call_pattern(&mut self, pattern: &'a Node, scrut: &Ty, env: &mut Env) {
        let Some(callee) = pattern.children.first() else {
            self.error(pattern, "invalid structural pattern (expected Name(..) or Enum.variant(..))");
            return;
        };
        let Some(args) = pattern.children.get(1) else {
            self.error(pattern, "structural pattern expects a Tuple of fields");
            return;
        };
        let items: Vec<&'a Node> = if args.kind == NodeKind::Tuple {
            args.children.iter().collect()
        } else {
            vec![args]
        };

        if callee.kind == NodeKind::Identifier {
            let name = self.text_of(callee);
            let Some(info) = self.classes.get(&name).cloned() else {
                self.error(callee, format!("unknown class pattern '{name}'"));
                return;
            };
            if let Ty::Class(actual) = scrut {
                if actual.as_ref() != &name && !is_subclass_with(&self.classes, actual, &name) {
                    self.error(
                        pattern,
                        format!("class pattern '{name}' does not match scrutinee of type '{scrut}'"),
                    );
                }
            }
            let order = info.field_order.clone();
            for (index, item) in items.iter().enumerate() {
                let (field, sub) = if item.kind == NodeKind::Pair && item.children.len() == 2 {
                    (self.text_of(&item.children[0]), &item.children[1])
                } else {
                    (order.get(index).cloned().unwrap_or_default(), *item)
                };
                let field_ty = info.fields.get(&field).cloned().unwrap_or(Ty::Any);
                self.check_pattern(sub, &field_ty, env);
            }
            return;
        }

        let Some((enum_name, variant, field, generics)) = self.enum_call_info(callee) else {
            self.error(pattern, "invalid enum variant pattern (expected Enum.variant(pattern))");
            return;
        };
        let Some(field) = field else {
            self.error(callee, format!("'{enum_name}' object has no attribute '{variant}'"));
            return;
        };
        let subst: HashMap<u32, Ty> = generics.iter().map(|(_, id)| (*id, Ty::Any)).collect();
        let binding_ty = substitute_generic(&field, &subst);
        if items.len() == 1 {
            self.check_pattern(items[0], &binding_ty, env);
            return;
        }
        let field_types: Vec<Ty> = match &binding_ty {
            Ty::Tuple(inner) => inner.iter().cloned().collect(),
            _ => vec![Ty::Any; items.len()],
        };
        for (item, ty) in items.iter().zip(field_types) {
            self.check_pattern(item, &ty, env);
        }
    }

    fn check_pattern(&mut self, pattern: &'a Node, scrut: &Ty, env: &mut Env) {
        // FE-01 or-pattern: check every alternative against the same scrutinee
        // and keep only bindings declared by all alternatives (a binding that
        // exists in just one arm cannot be referenced after the match).
        if kind_is(pattern, "OrPattern") {
            if pattern.children.is_empty() {
                self.error(pattern, "or-pattern needs at least one alternative");
                return;
            }
            let base = env.clone();
            let mut arm_envs: Vec<Env> = Vec::new();
            for alt in &pattern.children {
                let mut arm = base.fork();
                self.check_pattern(alt, scrut, &mut arm);
                arm_envs.push(arm);
            }
            let merged = merge_arms(&base, &arm_envs);
            *env = merged;
            return;
        }
        match pattern.kind {
            NodeKind::Wildcard => {
            }
            NodeKind::Identifier => {
                if self.pattern_type_ty(pattern, env).is_some() {
                    // A type-name pattern is a runtime test: an arm that cannot
                    // match the static scrutinee is dead, not a type error.
                    // It does not introduce a binding named after the type.
                } else {
                    env.declare(&self.text_of(pattern), scrut.clone());
                }
            }
            NodeKind::Tuple => {
                let elems: Vec<Ty> = match scrut {
                    Ty::Tuple(items) => items.iter().cloned().collect(),
                    Ty::Any => pattern.children.iter().map(|_| Ty::Any).collect(),
                    _ => {
                        self.error(pattern, format!("tuple pattern does not match type '{}'", scrut));
                        pattern.children.iter().map(|_| Ty::Unknown).collect()
                    }
                };
                for (index, item) in pattern.children.iter().enumerate() {
                    let elem = elems.get(index).cloned().unwrap_or(Ty::Unknown);
                    self.check_pattern(item, &elem, env);
                }
            }
            NodeKind::List => {
                // A list pattern decomposes a `list[T]`; nested patterns in the
                // elements are checked against `T` recursively.
                let elem = match scrut {
                    Ty::List(inner) => (**inner).clone(),
                    Ty::Any => Ty::Any,
                    _ => {
                        self.error(pattern, format!("list pattern does not match type '{}'", scrut));
                        Ty::Unknown
                    }
                };
                for item in &pattern.children {
                    self.check_pattern(item, &elem, env);
                }
            }
            NodeKind::Typed if pattern.children.len() == 2 => {
                // `case x: int -> ...` binds `x` at the annotated type. The
                // runtime treats it as `Bind`, so the annotation is a static
                // assertion rather than a runtime type test.
                let annotated = self.parse_annotation_node(&pattern.children[1]);
                if !matches!(scrut, Ty::Any | Ty::Unknown)
                    && !matches_pattern_ty(&annotated, scrut)
                {
                    self.error(
                        pattern,
                        format!(
                            "type pattern '{}' does not match scrutinee of type '{}'",
                            annotated, scrut
                        ),
                    );
                }
                self.check_pattern(&pattern.children[0], &annotated, env);
            }
            NodeKind::Call => self.check_call_pattern(pattern, scrut, env),

            NodeKind::Pair if pattern.children.len() == 2 => {
                // Named field inside a structural pattern. The enclosing class
                // or enum pattern supplies the precise field type; without a
                // known field this is conservatively `any`.
                self.check_pattern(&pattern.children[1], &Ty::Any, env);
            }
            _ => {
                let lit = literal_ty(pattern).unwrap_or(Ty::Any);
                if !matches!(lit, Ty::Any) && !matches_pattern_ty(&lit, scrut) {
                    self.error(
                        pattern,
                        format!(
                            "pattern of type '{}' does not match scrutinee of type '{}'",
                            lit, scrut
                        ),
                    );
                }
            }
        }
    }

    fn check_try(&mut self, node: &'a Node, env: &mut Env) {
        let base = env.clone();
        for child in &node.children {
            match child.kind {
                NodeKind::Catch => {
                    let mut arm = base.fork();
                    if let Some(var) = child.children.first() {
                        if var.kind == NodeKind::Identifier {
                            arm.declare(&self.text_of(var), Ty::Any);
                        }
                    }
                    if let Some(body) = child.children.get(1).or_else(|| child.children.last()) {
                        if body.kind == NodeKind::Block {
                            self.check_block_no_terminate_reset(body, &mut arm);
                        } else {
                            self.check_stmt(body, &mut arm);
                        }
                    }
                }
                NodeKind::Finally => {
                    let mut arm = base.fork();
                    for body in &child.children {
                        self.check_stmt(body, &mut arm);
                    }
                }
                NodeKind::Block => {
                    let mut arm = base.fork();
                    self.check_block_no_terminate_reset(child, &mut arm);
                }
                _ => {
                    self.check_stmt(child, env);
                }
            }
        }
        *env = base;
    }
}

fn has_if_cases(node: &Node) -> bool {
    node.children
        .iter()
        .any(|c| matches!(c.kind, NodeKind::Branch | NodeKind::ElIf | NodeKind::IfCase))
}

fn iter_range_call<'a>(node: &'a Node, source: &Source) -> Option<&'a Node> {
    if node.kind != NodeKind::Call {
        return None;
    }
    let callee = node.children.first()?;
    if callee.kind != NodeKind::Property {
        return None;
    }
    let member = callee.children.get(1)?;
    let recv = callee.children.first()?;
    if recv.kind == NodeKind::Identifier && member.kind == NodeKind::Identifier {
        let recv_text = source.span(recv.start, recv.length);
        let member_text = source.span(member.start, member.length);
        if recv_text == "iter" && member_text == "range" {
            return Some(node);
        }
    }
    None
}

fn literal_ty(node: &Node) -> Option<Ty> {
    if kind_is(node, "Bytes") {
        return Some(Ty::Bytes);
    }
    match node.kind {
        NodeKind::Integer => Some(Ty::Int),
        NodeKind::Float => Some(Ty::Float),
        NodeKind::String | NodeKind::FString => Some(Ty::Str),
        NodeKind::Boolean => Some(Ty::Bool),
        NodeKind::None => Some(Ty::None_),
        _ => None,
    }
}

fn matches_pattern_ty(lit: &Ty, scrut: &Ty) -> bool {
    match (lit, scrut) {
        (_, Ty::Any) | (Ty::Any, _) => true,
        (Ty::Int, Ty::Int) | (Ty::Float, Ty::Float) | (Ty::Bool, Ty::Bool) | (Ty::Str, Ty::Str) | (Ty::Bytes, Ty::Bytes) | (Ty::None_, Ty::None_) => true,
        (Ty::Int, Ty::Float) | (Ty::Float, Ty::Int) => true,
        (Ty::Union(members), _) => members.iter().any(|m| matches_pattern_ty(m, scrut)),
        (_, Ty::Union(members)) => members.iter().any(|m| matches_pattern_ty(lit, m)),
        _ => false,
    }
}

/// Best-effort static type denoted by the right-hand side of `x is T`.
/// A dynamic type value (a variable holding `type(x)`) is not resolvable.
fn is_type_rhs(checker: &Checker<'_>, rhs: &Node) -> Option<Ty> {
    // `types.u32` resolves to the same static type as bare `u32` when the
    // module is imported; otherwise both stay unresolved.
    if let Some(ty) = imported_fixed_width_is_ty(checker, rhs) {
        return Some(ty);
    }
    if rhs.kind != NodeKind::Identifier {
        return None;
    }
    let name = checker.text_of(rhs);
    Some(match name.as_str() {
        "int" => Ty::Int,
        "float" => Ty::Float,
        "bool" => Ty::Bool,
        "str" => Ty::Str,
        "bytes" => Ty::Bytes,
        "none" => Ty::None_,
        "any" => Ty::Any,
        "list" => Ty::list(Ty::Any),
        "set" => Ty::Set(Rc::new(Ty::Any)),
        "dict" => Ty::dict(Ty::Any, Ty::Any),
        other => {
            if let Some(ty) = checker.aliases.get(other) {
                ty.clone()
            } else if checker.classes.contains_key(other) {
                Ty::Class(Rc::from(other))
            } else {
                return None;
            }
        }
    })
}

/// Intersect two types for narrowing purposes. `None` means the combination
/// is empty (an unreachable branch).
fn intersect_ty(a: &Ty, b: &Ty) -> Option<Ty> {
    if matches!(a, Ty::Any) {
        return Some(b.clone());
    }
    if matches!(b, Ty::Any) {
        return Some(a.clone());
    }
    if let Ty::Union(members) = a {
        let parts: Vec<Ty> = members.iter().filter_map(|m| intersect_ty(m, b)).collect();
        return if parts.is_empty() { None } else { Some(Ty::union(parts)) };
    }
    if let Ty::Union(members) = b {
        let parts: Vec<Ty> = members.iter().filter_map(|m| intersect_ty(a, m)).collect();
        return if parts.is_empty() { None } else { Some(Ty::union(parts)) };
    }
    if a == b {
        return Some(a.clone());
    }
    // `int` and `float` are disjoint runtime tags under `is` semantics.
    if matches!((a, b), (Ty::Int, Ty::Float) | (Ty::Float, Ty::Int)) {
        return None;
    }
    None
}

/// Remove `b` from `a`. `None` means nothing remains. `Any` is treated as an
/// open domain and never narrowed by subtraction.
fn subtract_ty(a: &Ty, b: &Ty) -> Option<Ty> {
    if matches!(a, Ty::Any) {
        return Some(Ty::Any);
    }
    if matches!(b, Ty::Any) {
        return None;
    }
    if let Ty::Union(members) = a {
        let parts: Vec<Ty> = members.iter().filter_map(|m| subtract_ty(m, b)).collect();
        return if parts.is_empty() { None } else { Some(Ty::union(parts)) };
    }
    if let Ty::Union(members) = b {
        let mut current = a.clone();
        for member in members.iter() {
            match subtract_ty(&current, member) {
                Some(next) => current = next,
                None => return None,
            }
        }
        return Some(current);
    }
    if a == b {
        return None;
    }
    // Class inheritance is left intact: the declared static type stays valid
    // when a superclass test fails only for unrelated classes.
    Some(a.clone())
}

/// True when a pattern's static type covers the whole scrutinee type. `Any`
/// is open and is never covered by a concrete annotation.
fn ty_covers(covered: &Ty, scrut: &Ty) -> bool {
    if matches!(covered, Ty::Any) {
        return true;
    }
    if let Ty::Union(members) = scrut {
        return members.iter().all(|m| ty_covers(covered, m));
    }
    covered == scrut
}

/// What an `is` / `is not` test narrows: a variable name or a dotted
/// property path rooted at a variable name.
#[derive(Clone)]
enum NarrowTarget {
    Name(String),
    Path(Vec<String>),
}

/// One fact recovered from a condition: `name` is `when_true` when the
/// condition holds and `when_false` when it does not. `path` selects the
/// dotted-path slot in `Env` instead of a variable scope slot.
#[derive(Clone)]
struct NarrowFact {
    name: String,
    when_true: Ty,
    when_false: Ty,
    path: bool,
}

fn apply_narrow(env: &mut Env, facts: &[NarrowFact], positive: bool) {
    for fact in facts {
        let ty = if positive { &fact.when_true } else { &fact.when_false };
        if fact.path {
            // Never mutate the class-level field type: facts are per-branch.
            env.path_types.insert(fact.name.clone(), ty.clone());
        } else {
            env.set_existing(&fact.name, ty.clone());
        }
    }
}



impl<'a> Checker<'a> {
    fn check_expr(&mut self, node: &'a Node, env: &mut Env) -> Ty {
        // FE-01 syntax nodes (forward-compatible kind checks; see `kind_is`).
        if kind_is(node, "TypeAlias") {
            return Ty::None_;
        }
        if kind_is(node, "Bytes") {
            for child in &node.children {
                if let Some(Const::Int(v)) = child.value.as_ref() {
                    if !(0..=255).contains(v) {
                        self.error(child, "byte literal must be in 0..=255");
                    }
                }
            }
            return Ty::Bytes;
        }
        match node.kind {
            NodeKind::Integer => Ty::Int,
            NodeKind::Float => Ty::Float,
            NodeKind::String => Ty::Str,
            NodeKind::FString => {
                for child in &node.children {
                    if child.kind != NodeKind::Identifier || child.value.is_none() {
                        let _ = self.check_expr(child, env);
                    }
                }
                Ty::Str
            }
            NodeKind::Boolean => Ty::Bool,
            NodeKind::None => Ty::None_,
            NodeKind::Identifier => self.lookup_value(node, env),
            NodeKind::Tuple => self.check_tuple_literal(node, env),
            NodeKind::List => self.check_list_literal(node, env),
            NodeKind::Set => self.check_set_literal(node, env),
            NodeKind::Dict => self.check_dict_literal(node, env),
            NodeKind::Unary => self.check_unary(node, env),
            NodeKind::Binary => self.check_binary(node, env),
            NodeKind::Ternary => self.check_ternary(node, env),
            NodeKind::Call => self.check_call(node, env),
            NodeKind::Property => self.check_property(node, env),
            NodeKind::Index => self.check_index(node, env),
            NodeKind::Slice => self.check_index(node, env),
            NodeKind::Lambda => self.check_lambda(node, env),
            NodeKind::Match => {
                let scrutinee = node.children.first();
                let scrut_ty = scrutinee.map(|s| self.check_expr(s, env)).unwrap_or(Ty::Any);
                self.check_match_exhaustive(node, &scrut_ty, env);
                let mut arm_types = Vec::new();
                let base = env.clone();
                for child in &node.children {
                    if child.kind == NodeKind::Case {
                        let mut arm = base.fork();
                        let (pattern, guard) = self.case_pattern_and_guard(child);
                        self.check_pattern(pattern, &scrut_ty, &mut arm);
                        if let Some(guard) = guard {
                            self.check_condition(guard, &mut arm);
                            let facts = self.narrowing_facts(guard, &arm);
                            apply_narrow(&mut arm, &facts, true);
                        }
                        if let Some(body) = child.children.get(1) {
                            arm_types.push(self.check_expr(body, &mut arm));
                        }
                    }
                }
                if arm_types.is_empty() {
                    Ty::None_
                } else {
                    Ty::union(arm_types)
                }
            }
            NodeKind::Wildcard => Ty::Any,
            NodeKind::Typed => {
                self.error(node, "type annotation is not a value");
                Ty::Unknown
            }
            NodeKind::Tagged => {
                for child in &node.children {
                    self.check_expr(child, env);
                }
                Ty::Int
            }
            NodeKind::Spread => {
                if let Some(child) = node.children.first() {
                    self.check_expr(child, env);
                }
                Ty::Any
            }
            NodeKind::KwSpread | NodeKind::Pair => {
                for child in &node.children {
                    self.check_expr(child, env);
                }
                Ty::Any
            }
            NodeKind::Block => {
                let mut block_env = env.fork();
                for child in &node.children {
                    self.check_stmt(child, &mut block_env);
                }
                Ty::None_
            }
            NodeKind::Class => {
                Ty::Class(Rc::from(first_identifier_text(node, self.source).unwrap_or_default()))
            }
            NodeKind::Extension => Ty::Any,
            _ => {
                for child in &node.children {
                    self.check_expr(child, env);
                }
                Ty::Any
            }
        }
    }

    fn lookup_value(&mut self, node: &'a Node, env: &mut Env) -> Ty {
        let name = self.text_of(node);
        if let Some(ty) = env.lookup(&name).cloned() {
            return ty;
        }
        // A `const` type parameter is an integer value in expression position.
        // TIR substitutes the concrete value into each monomorphized instance.
        if let Some(&id) = self.active_generics.get(&name) {
            if self.const_generics.contains(&id) {
                return Ty::Int;
            }
        }
        if let Some(ty) = self.globals.get(&name).cloned() {
            return ty;
        }
        if self.aliases.contains_key(&name) {
            self.error(node, format!("'{name}' is a type alias, not a value"));
            return Ty::Unknown;
        }
        if self.classes.contains_key(&name) {
            return Ty::Class(Rc::from(name.as_str()));
        }
        if self.enums.iter().any(|n| n == &name) {
            let is_value_enum = self.enum_infos.get(&name).map(|i| i.variants.is_empty()).unwrap_or(false);
            if is_value_enum {
                return Ty::Int;
            }
            return Ty::Any;
        }
        if let Some(sig) = self.lookup_fn(&name) {
            return Ty::Func {
                params: sig.params[sig.receiver..].into(),
                names: sig.param_names[sig.receiver..].into(),
                ret: Rc::new(sig.ret.clone()),
                required: sig.required.saturating_sub(sig.receiver),
            };
        }
        if self.import_names.iter().any(|n| n == &name) {
            return Ty::Any;
        }
        if let Some(ty) = builtin_ty(&name) {
            return ty;
        }
        self.error(node, format!("undefined name '{name}'"));
        Ty::Unknown
    }

    fn lookup_fn(&self, name: &str) -> Option<FnSig> {
        self.fn_sigs.get(name).cloned()
    }

    fn check_tuple_literal(&mut self, node: &'a Node, env: &mut Env) -> Ty {
        let items: Vec<Ty> = node
            .children
            .iter()
            .map(|c| self.check_expr(c, env))
            .collect();
        Ty::tuple(items)
    }

    fn check_list_literal(&mut self, node: &'a Node, env: &mut Env) -> Ty {
        let elems: Vec<Ty> = node
            .children
            .iter()
            .filter_map(|c| match c.kind {
                NodeKind::Spread => None,
                _ => Some(self.check_expr(c, env)),
            })
            .collect();
        if elems.is_empty() {
            return Ty::list(Ty::Any);
        }
        Ty::list(Ty::union(elems))
    }

    fn check_set_literal(&mut self, node: &'a Node, env: &mut Env) -> Ty {
        let elems: Vec<Ty> = node
            .children
            .iter()
            .map(|c| self.check_expr(c, env))
            .collect();
        if elems.is_empty() {
            return Ty::Set(Rc::new(Ty::Any));
        }
        Ty::Set(Rc::new(Ty::union(elems)))
    }

    fn check_dict_literal(&mut self, node: &'a Node, env: &mut Env) -> Ty {
        let mut keys = Vec::new();
        let mut values = Vec::new();
        for child in &node.children {
            match child.kind {
                NodeKind::Pair => {
                    if let Some(key) = child.children.first() {
                        keys.push(self.check_expr(key, env));
                    }
                    if let Some(value) = child.children.get(1) {
                        values.push(self.check_expr(value, env));
                    }
                }
                NodeKind::Spread | NodeKind::KwSpread => {
                    self.check_expr(child, env);
                    keys.push(Ty::Any);
                    values.push(Ty::Any);
                }
                _ => {
                    self.check_expr(child, env);
                }
            }
        }
        let k = if keys.is_empty() { Ty::Any } else { Ty::union(keys) };
        let v = if values.is_empty() { Ty::Any } else { Ty::union(values) };
        Ty::dict(k, v)
    }

    fn check_unary(&mut self, node: &'a Node, env: &mut Env) -> Ty {
        let Some(operand) = node.children.first() else {
            return Ty::Any;
        };
        let ty = self.check_expr(operand, env);
        let kind = node.op;
        match kind {
            Some(TokenType::Minus) | Some(TokenType::Negative) | Some(TokenType::Plus) | Some(TokenType::Positive) => {
                match ty {
                    Ty::Int => Ty::Int,
                    Ty::Float => Ty::Float,
                    Ty::Any => Ty::Any,
                    _ => {
                        self.error(node, format!("unary '-' on type '{}'", ty));
                        Ty::Unknown
                    }
                }
            }
            Some(TokenType::Not) | Some(TokenType::Bang) => {
                if matches!(ty, Ty::Bool | Ty::Any) {
                    ty
                } else {
                    self.error(node, format!("'not' on type '{}'", ty));
                    Ty::Unknown
                }
            }
            Some(TokenType::BNot) => {
                if matches!(ty, Ty::Int | Ty::Any) {
                    Ty::Int
                } else {
                    self.error(node, format!("'~' on type '{}'", ty));
                    Ty::Unknown
                }
            }
            _ => Ty::Any,
        }
    }

    fn check_ternary(&mut self, node: &'a Node, env: &mut Env) -> Ty {
        let cond = node.children.first();
        if let Some(cond) = cond {
            self.check_condition(cond, env);
        }
        let mut arm_types = Vec::new();
        for child in node.children.iter().skip(1) {
            arm_types.push(self.check_expr(child, env));
        }
        if arm_types.is_empty() {
            Ty::None_
        } else {
            Ty::union(arm_types)
        }
    }

    fn check_binary(&mut self, node: &'a Node, env: &mut Env) -> Ty {
        let Some(lhs) = node.children.first() else {
            return Ty::Any;
        };
        let Some(rhs) = node.children.get(1) else {
            return Ty::Any;
        };
        let lty = self.check_expr(lhs, env);
        // `a and b` checks `b` under the facts established by `a`;
        // `a or b` checks `b` under the negation of those facts. This makes
        // `x is int and x > 0` well-typed without leaking the narrowing.
        let rty = if matches!(node.op, Some(TokenType::And) | Some(TokenType::Or)) {
            let facts = self.narrowing_facts(lhs, env);
            let mut rhs_env = env.fork();
            apply_narrow(&mut rhs_env, &facts, node.op == Some(TokenType::And));
            self.check_expr(rhs, &mut rhs_env)
        } else if matches!(node.op, Some(TokenType::Is) | Some(TokenType::IsNot)) {
            // A fixed-width type name is a runtime type test, not a value:
            // resolve it statically (like an annotation) instead of looking
            // up `u32` / `types` as a variable and diagnosing it as undefined.
            // All other RHS forms keep their existing value-checking path.
            imported_fixed_width_is_ty(self, rhs).unwrap_or_else(|| self.check_expr(rhs, env))
        } else {
            self.check_expr(rhs, env)
        };
        let span = self.span(node);
        let result = check_binop(node.op, &lty, &rty, self, span);
        // Bridge `check_binop` to fixed-width range checks: remember whenever
        // this binary expression has a statically known integer value.
        if let Some(value) = const_int_value(node, self.source, env) {
            self.expr_consts.insert(node.start, value);
        } else {
            self.expr_consts.remove(&node.start);
        }
        result
    }

    fn check_index(&mut self, node: &'a Node, env: &mut Env) -> Ty {
        let Some(obj) = node.children.first() else {
            return Ty::Any;
        };
        let obj_ty = self.check_expr(obj, env);
        if let Some(index) = node.children.get(1) {
            let _ = self.check_expr(index, env);
        }
        let elem = match obj_ty {
            Ty::List(elem) | Ty::Set(elem) => refine_unknown((*elem).clone()),
            Ty::Dict(_, value) => (*value).clone(),
            Ty::Tuple(items) => {
                if let Some(index_node) = node.children.get(1) {
                    if let NodeKind::Integer = index_node.kind {
                        if let Some(Const::Int(i)) = index_node.value {
                            let index = i as usize;
                            if let Some(elem) = items.get(index) {
                                elem.clone()
                            } else {
                                refine_unknown(Ty::union(items.iter().cloned().collect()))
                            }
                        } else {
                            refine_unknown(Ty::union(items.iter().cloned().collect()))
                        }
                    } else {
                        refine_unknown(Ty::union(items.iter().cloned().collect()))
                    }
                } else {
                    refine_unknown(Ty::union(items.iter().cloned().collect()))
                }
            }
            Ty::Str => Ty::Str,
            // D-098: a byte string indexes to an `int` byte value (0..=255),
            // matching the VM's `get_item` semantics on `Payload::Bytes`.
            Ty::Bytes => Ty::Int,
            Ty::Any => Ty::Any,
            Ty::Unknown => Ty::Unknown,
            other => {
                self.error(node, format!("value of type '{}' does not support indexing", other));
                Ty::Unknown
            }
        };
        // `xs[a:b]` is a list of the indexed collection's element type; only
        // a plain index yields the element itself. This was inferred as the
        // element type, which made `part: list[int] = xs[2:8]` fail.
        if node.kind == NodeKind::Slice {
            Ty::list(elem)
        } else {
            elem
        }
    }

    /// Remember the concrete type arguments inferred for a constructor call.
    /// `Ty::Class` (and therefore TIR) stays unchanged: the instantiation only
    /// lives in this checker's side table and is applied at member access.
    fn note_class_ctor_args(
        &mut self,
        node: &Node,
        sig_name: &str,
        generics: &[(String, u32)],
        subst: &HashMap<u32, Ty>,
    ) {
        if generics.is_empty() || !self.classes.contains_key(sig_name) {
            return;
        }
        let pending = self.pending_class_args.get(&node.start).cloned();
        let mut args = Vec::with_capacity(generics.len());
        for (index, (name, id)) in generics.iter().enumerate() {
            let inferred = subst.get(id).cloned();
            match (inferred, pending.as_ref()) {
                (Some(inferred), Some((_, expected_args))) => {
                    let expected = expected_args.get(index).cloned().unwrap_or(inferred.clone());
                    if !assignable(&expected, &inferred, &self.classes) {
                        self.error(
                            node,
                            format!("expects '{}', got '{}'", expected, inferred),
                        );
                    }
                    args.push(expected);
                }
                (Some(inferred), None) => args.push(inferred),
                (None, Some((_, expected_args))) => {
                    args.push(expected_args.get(index).cloned().unwrap_or(Ty::Any));
                }
                (None, None) => {
                    self.error(
                        node,
                        format!(
                            "cannot infer type argument '{name}' for '{sig_name}'; add a type annotation"
                        ),
                    );
                    args.push(Ty::Any);
                }
            }
        }
        self.class_expr_args
            .insert(node.start, (sig_name.to_string(), args));
    }

    /// Build a generic-id substitution from a class instance's concrete args.
    fn class_subst(&self, class_name: &str, args: &[Ty]) -> HashMap<u32, Ty> {
        let Some(info) = self.classes.get(class_name) else {
            return HashMap::new();
        };
        info.generics
            .iter()
            .zip(args.iter())
            .map(|((_, id), ty)| (*id, ty.clone()))
            .collect()
    }

    fn class_args_of(&self, node: &Node) -> Option<(String, Vec<Ty>)> {
        match node.kind {
            NodeKind::Identifier => self
                .class_var_args
                .get(&self.text_of(node))
                .cloned()
                .or_else(|| self.class_expr_args.get(&node.start).cloned()),
            _ => self.class_expr_args.get(&node.start).cloned(),
        }
    }

    /// Substitution for fields/methods of `class_name` on a receiver expression.
    fn receiver_subst(&self, class_name: &str, receiver: &Node) -> HashMap<u32, Ty> {
        self.class_args_of(receiver)
            .filter(|(name, _)| name == class_name)
            .map(|(_, args)| self.class_subst(class_name, &args))
            .unwrap_or_default()
    }

    /// Associate a bound variable with the class instantiation of its value.
    fn note_bound_class_args(&mut self, target: &Node, value: &Node) {
        if target.kind != NodeKind::Identifier {
            return;
        }
        let name = self.text_of(target);
        if let Some(entry) = self.class_args_of(value) {
            self.class_var_args.insert(name, entry);
        } else {
            self.class_var_args.remove(&name);
        }
    }

    fn check_property(&mut self, node: &'a Node, env: &mut Env) -> Ty {
        let Some(receiver) = node.children.first() else {
            return Ty::Any;
        };
        let rty = self.check_expr(receiver, env);
        let member = node
            .children
            .get(1)
            .map(|c| self.text_of(c))
            .unwrap_or_default();
        let optional = node.op == Some(TokenType::QuestionDot);
        // `Enum.VALUE` (a plain or explicitly valued member) is an Int at
        // runtime ??the VM stores it as an integer constant and the native
        // build lowers it to `TirExpr::Int`. Typing it as `any` here would
        // leave locals holding enum values as opaque handles in TIR, breaking
        // equality, dict keys and `str`/`type` in the plain build.
        if receiver.kind == NodeKind::Identifier {
            let enum_name = self.text_of(receiver);
            // A local/global binding with the enum's name shadows it, matching
            // the VM's scope-first lookup for property receivers.
            let shadowed = env.lookup(&enum_name).is_some()
                || self.globals.contains_key(&enum_name);
            if !shadowed && self.enum_infos.get(&enum_name)
                .is_some_and(|info| info.value_variants.contains(&member))
            {
                return if optional {
                    Ty::union(vec![Ty::Int, Ty::None_])
                } else {
                    Ty::Int
                };
            }
        }
        let mut ty = match &rty {
            Ty::Class(class) => {
                let class_name = class.to_string();
                let subst = self.receiver_subst(&class_name, receiver);
                if let Some(field) = self.class_field(&class_name, &member) {
                    refine_unknown(substitute_generic(&field, &subst))
                } else if let Some(method) = self.class_method(&class_name, &member) {
                    substitute_generic(&method, &subst)
                } else if self.class_has_getattr(&class_name) {
                    Ty::Any
                } else {
                    self.error(node, format!("'{class_name}' object has no attribute '{member}'"));
                    Ty::Unknown
                }
            }
            Ty::None_ => {
                if optional {
                    Ty::None_
                } else {
                    self.error(
                        node,
                        format!("member access on 'none' ('{member}')"),
                    );
                    Ty::Unknown
                }
            }
            Ty::Any | Ty::List(_) | Ty::Dict(..) | Ty::Set(_) | Ty::Tuple(_) | Ty::Str | Ty::Int | Ty::Float | Ty::Bool => {
                Ty::Any
            }
            _ => Ty::Any,
        };
        // A branch that tested `b.v is T` sees the narrowed type here. The
        // class-level field type above stays untouched, so the fact does not
        // leak to other instances, other branches, or after the branch merges.
        if let Some(parts) = self.path_parts(node) {
            if let Some(narrowed) = env.path_types.get(&parts.join(".")) {
                ty = narrowed.clone();
            }
        }
        if optional {
            Ty::union(vec![ty, Ty::None_])
        } else {
            ty
        }
    }

    fn check_lambda(&mut self, node: &'a Node, env: &mut Env) -> Ty {
        let mut lambda_env = env.fork();
        if let Some(params) = node.children.first() {
            if params.kind == NodeKind::Tuple {
                for param in &params.children {
                    if let Some(name) = param_name_text(param, self.source) {
                        if self.strict_dynamic && param_type_node(param).is_none() {
                            self.error(
                                param,
                                format!(
                                    "lambda parameter '{name}' requires a type annotation in un build (fully typed mode)"
                                ),
                            );
                        }
                        // Keep the established `Ty::Any` stub: changing it would
                        // alter `un check`/`un native` inference beyond this mode.
                        lambda_env.declare(&name, Ty::Any);
                    }
                }
            }
        }
        if let Some(body) = node.children.get(1) {
            self.check_block_no_terminate_reset(body, &mut lambda_env);
        }
        Ty::Func {
            params: vec![Ty::Any].into(),
            names: vec!["arg0".to_string()].into(),
            ret: Rc::new(Ty::Any),
            required: 0,
        }
    }

    /// Recognises `Enum.variant(...)`. The returned field type is `None` when
    /// the enum exists but the named variant does not.
    fn enum_call_info(&self, callee: &Node) -> Option<(String, String, Option<Ty>, Vec<(String, u32)>)> {
        if callee.kind != NodeKind::Property {
            return None;
        }
        let receiver = callee.children.first()?;
        if receiver.kind != NodeKind::Identifier {
            return None;
        }
        let enum_name = self.text_of(receiver);
        let info = self.enum_infos.get(&enum_name)?;
        let variant = self.text_of(callee.children.get(1)?);
        let field = info.variants.get(&variant).cloned();
        Some((enum_name, variant, field, info.generics.clone()))
    }

    fn check_data_variant_call(
        &mut self,
        node: &'a Node,
        callee: &'a Node,
        env: &mut Env,
        info: (String, String, Option<Ty>, Vec<(String, u32)>),
    ) -> Ty {
        let (enum_name, variant, field, generics) = info;
        let Some(field) = field else {
            self.error(
                callee,
                format!("'{enum_name}' object has no attribute '{variant}'"),
            );
            return Ty::Unknown;
        };
        let args = node.children.get(1);
        let count = args.map(|a| a.children.len()).unwrap_or(0);
        if count != 1 {
            self.error(
                callee,
                format!("enum variant '{enum_name}.{variant}' expects 1 argument, {count} given"),
            );
        }
        if let Some(args) = args {
            for (index, arg) in args.children.iter().enumerate() {
                let arg_ty = self.check_expr(arg, env);
                if index != 0 {
                    continue;
                }
                let mut subst = HashMap::new();
                unify_generic(&field, &arg_ty, &mut subst);
                let expected = substitute_generic(&field, &subst);
                if !assignable(&expected, &arg_ty, &self.classes) {
                    self.error(
                        arg,
                        format!(
                            "argument of enum variant '{enum_name}.{variant}' expects '{expected}', got '{arg_ty}'"
                        ),
                    );
                }
                for (name, id) in &generics {
                    if let Some(bound) = self.generic_bounds.get(id).cloned() {
                        if let Some(ty) = subst.get(id) {
                            if !bound_ok(&bound, ty, &self.classes) {
                                self.error(
                                    arg,
                                    format!(
                                        "type argument '{ty}' for '{name}' of '{enum_name}.{variant}' does not satisfy bound '{bound}'"
                                    ),
                                );
                            }
                        }
                    }
                }
            }
        }
        Ty::Any
    }

    fn check_call(&mut self, node: &'a Node, env: &mut Env) -> Ty {        let Some(callee) = node.children.first() else {
            return Ty::Any;
        };
        if let Some(info) = self.enum_call_info(callee) {
            return self.check_data_variant_call(node, callee, env, info);
        }
        match callee.kind {
            NodeKind::Identifier => {
                let name = self.text_of(callee);
                let local_fn = env.lookup(&name).cloned().or_else(|| self.globals.get(&name).cloned());
                if let Some(Ty::Func { params, names, ret, required }) = local_fn {
                    return self.apply_sig(
                        &FnSig {
                            name,
                            params: params.to_vec(),
                            param_names: names.to_vec(),
                            ret: (*ret).clone(),
                            required,
                            is_method: false,
                            receiver: 0,
                            variadic: false,
                        },
                        node,
                        0,
                        env,
                    );
                }
                if local_fn.is_some() {
                    let ty = local_fn.unwrap();
                    if matches!(ty, Ty::Any | Ty::Unknown) {
                        self.check_call_args_any(node.children.get(1), env);
                        return Ty::Any;
                    }
                    self.error(callee, format!("'{name}' of type '{ty}' is not callable"));
                    return Ty::Unknown;
                }
                if let Some(info) = self.classes.get(&name).cloned() {
                    let _ = info.ctor_required;
                    if info.ctor_params.is_empty() {
                        // A generic class may declare its constructor as an
                        // `__init__` method instead of header parameters. Use
                        // that signature so the class type arguments are
                        // inferred from the actual construction arguments.
                        if !info.generics.is_empty() {
                            if let Some(Ty::Func { params, names, required, .. }) =
                                self.class_method(&name, "__init__")
                            {
                                let init_sig = FnSig {
                                    name: name.clone(),
                                    params: params.to_vec(),
                                    param_names: names.to_vec(),
                                    ret: Ty::Class(Rc::from(name.as_str())),
                                    required,
                                    is_method: false,
                                    receiver: 0,
                                    variadic: false,
                                };
                                return self.apply_sig(&init_sig, node, 0, env);
                            }
                        }
                        self.check_call_args_any(node.children.get(1), env);
                        self.note_class_ctor_args(
                            node,
                            &name,
                            &info.generics,
                            &std::collections::HashMap::new(),
                        );
                        return Ty::Class(Rc::from(name.as_str()));
                    }
                    let ctor_sig = FnSig {
                        name: name.clone(),
                        params: info.ctor_params.iter().map(|(_, ty)| ty.clone()).collect(),
                        param_names: info.ctor_params.iter().map(|(n, _)| n.clone()).collect(),
                        ret: Ty::Class(Rc::from(name.as_str())),
                        required: info.ctor_required,
                        is_method: false,
                        receiver: 0,
                        variadic: false,
                    };
                    return self.apply_sig(&ctor_sig, node, 0, env);
                }
                if let Some(sig) = self.fn_sigs.get(&name).cloned() {
                    return self.apply_sig(&sig, node, 0, env);
                }
                if let Some(_) = self.enums.iter().find(|n| *n == &name) {
                    self.check_call_args_any(node.children.get(1), env);
                    return Ty::Any;
                }
                if self.import_names.iter().any(|n| n == &name) {
                    self.check_call_args_any(node.children.get(1), env);
                    return Ty::Any;
                }
                // `set(...)` accepts zero or more values; the generic builtin
                // signature only models one argument. Infer the element type
                // from the arguments (or `any` for an empty set) so that
                // `s: set[int] = set()` and `set(1, 2, 3)` both type-check.
                if name == "set" {
                    let mut elem = Ty::Any;
                    if let Some(args) = node.children.get(1).filter(|a| a.kind == NodeKind::Tuple) {
                        for (i, arg) in args.children.iter().enumerate() {
                            let ty = self.check_expr(arg, env);
                            if i == 0 {
                                elem = ty;
                            }
                        }
                    }
                    return Ty::Set(Rc::new(elem));
                }
                if let Some(ty) = builtin_ty(&name) {
                    if let Ty::Func { params, names, ret, required } = ty {
                        return self.apply_sig(
                            &FnSig {
                                name,
                                params: params.to_vec(),
                                param_names: names.to_vec(),
                                ret: (*ret).clone(),
                                required,
                                is_method: false,
                                receiver: 0,
                                variadic: false,
                            },
                            node,
                            0,
                            env,
                        );
                    }
                    self.check_call_args_any(node.children.get(1), env);
                    return Ty::Any;
                }
                if let Some(ty) = env.lookup(&name).cloned() {
                    if let Ty::Func { params, names, ret, required } = ty {
                        return self.apply_sig(
                            &FnSig {
                                name,
                                params: params.to_vec(),
                                param_names: names.to_vec(),
                                ret: (*ret).clone(),
                                required,
                                is_method: false,
                                receiver: 0,
                                variadic: false,
                            },
                            node,
                            0,
                            env,
                        );
                    }
                    if matches!(ty, Ty::Any | Ty::Unknown) {
                        self.check_call_args_any(node.children.get(1), env);
                        return Ty::Any;
                    }
                    self.error(node, format!("'{name}' of type '{ty}' is not callable"));
                    return Ty::Unknown;
                }
                self.error(node, format!("undefined name '{name}'"));
                Ty::Unknown
            }
            NodeKind::Property => {
                let recv_ty = self.check_expr(&callee.children[0], env);
                let member = callee.children.get(1).map(|c| self.text_of(c)).unwrap_or_default();
                let optional = callee.op == Some(TokenType::QuestionDot);
                if optional
                    && (matches!(recv_ty, Ty::None_)
                        || matches!(&recv_ty, Ty::Union(m) if m.iter().any(|t| matches!(t, Ty::None_))))
                {
                    self.check_call_args_any(node.children.get(1), env);
                    return Ty::None_;
                }
                match recv_ty {
                    Ty::Class(class) => {
                        let class_name = class.to_string();
                        // `flow` handles dispatch through the native bridge,
                        // not the class method registry. Keep argument checks
                        // permissive (rest args on `map`/`submit`, historically
                        // `any` typed) while still using the registered return
                        // type for downstream expressions.
                        if is_flow_class(&class_name) {
                            self.check_call_args_any(node.children.get(1), env);
                            return self
                                .class_method(&class_name, &member)
                                .and_then(|ty| match ty {
                                    Ty::Func { ret, .. } => Some((*ret).clone()),
                                    _ => None,
                                })
                                .unwrap_or(Ty::Any);
                        }
                        let subst = self.receiver_subst(&class_name, &callee.children[0]);
                        if let Some(field_ty) = self.class_field(&class_name, &member) {
                            let field_ty = substitute_generic(&field_ty, &subst);
                            if let Ty::Func { params, names, ret, required } = field_ty {
                                return self.apply_sig(
                                    &FnSig {
                                        name: member,
                                        params: params.to_vec(),
                                        param_names: names.to_vec(),
                                        ret: (*ret).clone(),
                                        required,
                                        is_method: false,
                                        receiver: 0,
                                        variadic: false,
                                    },
                                    node,
                                    0,
                                    env,
                                );
                            }
                            self.error(
                                callee,
                                format!("'{}' is not callable", field_ty),
                            );
                            return Ty::Unknown;
                        }
                        if let Some(method_ty) = self.class_method(&class_name, &member) {
                            let method_ty = substitute_generic(&method_ty, &subst);
                            if let Ty::Func { params, names, ret, required } = method_ty {
                                return self.apply_sig(
                                    &FnSig {
                                        name: member,
                                        params: params.to_vec(),
                                        param_names: names.to_vec(),
                                        ret: (*ret).clone(),
                                        required,
                                        is_method: false,
                                        receiver: 0,
                                        variadic: false,
                                    },
                                    node,
                                    0,
                                    env,
                                );
                            }
                        }
                        if self.class_has_getattr(&class_name) {
                            self.check_call_args_any(node.children.get(1), env);
                            return Ty::Any;
                        }
                        self.error(callee, format!("'{class_name}' object has no attribute '{member}'"));
                        Ty::Unknown
                    }
                    Ty::Any => {
                        if let Some(ty) = self.iter_array_sig(node, env) {
                            return ty;
                        }
                        if let Some(ty) = self.iter_minmax_sig(node, env) {
                            return ty;
                        }
                        if let Some(member_node) = callee.children.get(1) {
                            let member = self.text_of(member_node);
                            let module = self.text_of(&callee.children[0]);
                            if let Some(ty) = native_module_ret_type(&module, &member) {
                                self.check_call_args_any(node.children.get(1), env);
                                return ty;
                            }
                        }
                        self.check_call_args_any(node.children.get(1), env);
                        Ty::Any
                    }
                    other => {
                        let member_sig = match &other {
                            Ty::List(elem) => list_member_sig(elem, &member),
                            Ty::Dict(key, value) => dict_member_sig(key, value, &member),
                            Ty::Str => str_member_sig(&member),
                            Ty::Set(elem) => set_member_sig(elem, &member),
                            _ => None,
                        };
                        if let Some((params, param_names, required, ret)) = member_sig {
                            return self.apply_sig(
                                &FnSig {
                                    name: member,
                                    params,
                                    param_names,
                                    ret,
                                    required,
                                    is_method: false,
                                    receiver: 0,
                                    variadic: false,
                                },
                                node,
                                0,
                                env,
                            );
                        }
                        let base = match &other {
                            Ty::List(_) => "list",
                            Ty::Dict(..) => "dict",
                            _ => "value",
                        };
                        self.error(callee, format!("'{base}' object has no attribute '{member}'"));
                        Ty::Unknown
                    }
                }
            }
            NodeKind::Call => {
                let inner = self.check_expr(callee, env);
                match inner {
                    Ty::Func { params, names, ret, required } => {
                        let sig = FnSig {
                            name: "<call>".to_string(),
                            params: params.to_vec(),
                            param_names: names.to_vec(),
                            ret: (*ret).clone(),
                            required,
                            is_method: false,
                            receiver: 0,
                            variadic: false,
                        };
                        self.apply_sig(&sig, node, 0, env)
                    }
                    Ty::Any => {
                        self.check_call_args_any(node.children.get(1), env);
                        Ty::Any
                    }
                    other => {
                        self.error(callee, format!("value of type '{}' is not callable", other));
                        Ty::Unknown
                    }
                }
            }
            _ => {
                let inner = self.check_expr(callee, env);
                match inner {
                    Ty::Func { params, names, ret, required } => {
                        let sig = FnSig {
                            name: "<call>".to_string(),
                            params: params.to_vec(),
                            param_names: names.to_vec(),
                            ret: (*ret).clone(),
                            required,
                            is_method: false,
                            receiver: 0,
                            variadic: false,
                        };
                        self.apply_sig(&sig, node, 0, env)
                    }
                    Ty::Any => {
                        self.check_call_args_any(node.children.get(1), env);
                        Ty::Any
                    }
                    other => {
                        self.error(callee, format!("value of type '{}' is not callable", other));
                        Ty::Unknown
                    }
                }
            }
        }
    }

    /// Remember the concrete type arguments inferred at this call so the TIR
    /// phase can emit one monomorphized function per instantiation.
    fn record_call_instance(
        &mut self,
        node: &Node,
        sig: &FnSig,
        generics: &[(String, u32)],
        subst: &HashMap<u32, Ty>,
        const_values: &HashMap<u32, i64>,
    ) {
        if generics.is_empty() {
            return;
        }
        let type_args = generics
            .iter()
            .map(|(_, id)| {
                subst.get(id).cloned().unwrap_or_else(|| {
                    if self.const_generics.contains(id) { Ty::Int } else { Ty::Any }
                })
            })
            .collect();
        let const_args = generics
            .iter()
            .map(|(name, id)| {
                if !self.const_generics.contains(id) {
                    return None;
                }
                match const_values.get(id) {
                    Some(&value) => Some(value),
                    None => {
                        self.error(
                            node,
                            format!("cannot infer const argument '{name}' for '{}'", sig.name),
                        );
                        Some(0)
                    }
                }
            })
            .collect();
        self.call_instances.insert(
            node.start,
            CallInstance { callee: sig.name.clone(), type_args, const_args },
        );
    }

    fn apply_sig(&mut self, sig: &FnSig, node: &'a Node, receiver: usize, env: &mut Env) -> Ty {
        let args = node.children.get(1);
        let _ = receiver;
        let mut generics = self.fn_generics.get(&sig.name).cloned().unwrap_or_default();
        if generics.is_empty() {
            if let Some(info) = self.classes.get(&sig.name) {
                generics = info.generics.clone();
            }
        }
        let mut subst: HashMap<u32, Ty> = HashMap::new();
        // Const parameter values travel separately from `Ty`; ordinary
        // parameters keep the existing type-argument path unchanged.
        let mut const_values: HashMap<u32, i64> = HashMap::new();
        // Explicit type arguments: `id[int](42)` / `repeat[3]()`. They seed the
        // substitution and still unify with arguments (an incompatible pair
        // widens to any).
        if let Some(type_args) = node
            .children
            .get(2)
            .filter(|c| c.kind == NodeKind::TypeParams)
        {
            for (name_node, (name, id)) in type_args.children.iter().zip(generics.iter()) {
                if self.const_generics.contains(id) {
                    match const_arg_value(name_node, self.source) {
                        Some(value) => {
                            const_values.insert(*id, value);
                            subst.insert(*id, Ty::Int);
                        }
                        None => self.error(
                            name_node,
                            format!("const argument for '{name}' must be an integer literal"),
                        ),
                    }
                } else {
                    let ty = self.parse_annotation_node(name_node);
                    subst.insert(*id, ty);
                }
            }
        }
        let Some(args) = args else {
            self.note_class_ctor_args(node, &sig.name, &generics, &subst);
            self.record_call_instance(node, sig, &generics, &subst, &const_values);
            return inferred_ret(sig, &subst, &generics);
        };
        if args.kind != NodeKind::Tuple {
            self.check_expr(args, env);
            self.note_class_ctor_args(node, &sig.name, &generics, &subst);
            self.record_call_instance(node, sig, &generics, &subst, &const_values);
            return inferred_ret(sig, &subst, &generics);
        }
        let mut positional: Vec<&Node> = Vec::new();
        let mut kwargs: Vec<(String, &Node)> = Vec::new();
        let mut has_spread = false;
        for arg in &args.children {
            match arg.kind {
                NodeKind::Spread => {
                    has_spread = true;
                    self.check_expr(arg, env);
                }
                NodeKind::Pair => {
                    let name = arg
                        .children
                        .first()
                        .map(|c| self.text_of(c))
                        .unwrap_or_default();
                    let value = arg.children.get(1);
                    if let Some(value) = value {
                        kwargs.push((name, value));
                    }
                }
                NodeKind::KwSpread => {
                    has_spread = true;
                    self.check_expr(arg, env);
                }
                _ => positional.push(arg),
            }
        }
        let argc = positional.len();
        if !has_spread {
            let required = sig.required.saturating_sub(sig.receiver);
            let total = sig.params.len().saturating_sub(sig.receiver);
            let max = if sig.variadic { usize::MAX } else { total };
            if argc + kwargs.len() < required {
                self.error(
                    args,
                    format!(
                        "missing arguments: '{}' requires at least {} argument(s), got {}",
                        sig.name,
                        required,
                        argc + kwargs.len()
                    ),
                );
            } else if argc > max {
                self.error(
                    args,
                    format!(
                        "too many arguments: '{}' accepts at most {} argument(s), got {}",
                        sig.name, max, argc
                    ),
                );
            }
        }
        let mut bound = vec![false; sig.params.len()];
        for slot in 0..sig.receiver {
            bound[slot] = true;
        }
        let mut slot = sig.receiver;
        for arg in &positional {
            if slot >= sig.params.len() {
                self.check_expr(arg, env);
                continue;
            }
            let vty = self.check_expr(arg, env);
            // A const parameter annotated directly on a parameter (`x: N`)
            // infers its value from an integer-literal argument. An explicit
            // bracketed argument always wins.
            if let Ty::Generic { id, .. } = &sig.params[slot] {
                if self.const_generics.contains(id) && !const_values.contains_key(id) {
                    if let Some(value) = const_arg_value(arg, self.source) {
                        const_values.insert(*id, value);
                    }
                }
            }
            // A parameter annotated as `Box[int]` must receive that exact
            // instantiation, not just any `Box`.
            let param_class = self
                .fn_param_class_args
                .get(&sig.name)
                .and_then(|entries| entries.get(slot))
                .cloned()
                .flatten();
            if let Some((class_name, expected_args)) = param_class {
                let actual_class = self
                    .class_expr_args
                    .get(&arg.start)
                    .cloned()
                    .or_else(|| {
                        if arg.kind == NodeKind::Identifier {
                            self.class_var_args.get(&self.text_of(arg)).cloned()
                        } else {
                            None
                        }
                    });
                if let Some((actual_name, actual_args)) = actual_class {
                    if actual_name == class_name && actual_args.len() == expected_args.len() {
                        let mismatch = actual_args
                            .iter()
                            .zip(expected_args.iter())
                            .any(|(actual, expected)| !assignable(expected, actual, &self.classes));
                        if mismatch {
                            let expected_text = format!(
                                "{}[{}]",
                                class_name,
                                expected_args
                                    .iter()
                                    .map(|ty| ty.to_string())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            );
                            let actual_text = format!(
                                "{}[{}]",
                                actual_name,
                                actual_args
                                    .iter()
                                    .map(|ty| ty.to_string())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            );
                            self.error(
                                arg,
                                format!(
                                    "argument '{}' of '{}' expects '{}', got '{}'",
                                    sig.param_names[slot], sig.name, expected_text, actual_text
                                ),
                            );
                        }
                    }
                }
            }
            unify_generic(&sig.params[slot], &vty, &mut subst);
            let expected = &sig.params[slot];
            if !assignable(expected, &vty, &self.classes) {
                self.error(
                    arg,
                    format!(
                        "argument '{}' of '{}' expects '{}', got '{}'",
                        sig.param_names[slot], sig.name, expected, vty
                    ),
                );
            }
            bound[slot] = true;
            slot += 1;
        }
        for (name, value) in &kwargs {
            let vty = self.check_expr(value, env);
            let slot = sig
                .param_names
                .iter()
                .enumerate()
                .find(|(_, p)| *p == name)
                .map(|(i, _)| i);
            let Some(slot) = slot else {
                if sig.variadic {
                    continue;
                }
                self.error(value, format!("no parameter '{name}' in '{}'", sig.name));
                continue;
            };
            if bound[slot] {
                self.error(value, format!("parameter '{name}' is bound twice"));
                continue;
            }
            if let Ty::Generic { id, .. } = &sig.params[slot] {
                if self.const_generics.contains(id) && !const_values.contains_key(id) {
                    if let Some(value) = const_arg_value(*value, self.source) {
                        const_values.insert(*id, value);
                    }
                }
            }
            unify_generic(&sig.params[slot], &vty, &mut subst);
            let expected = &sig.params[slot];
            if !assignable(expected, &vty, &self.classes) {
                self.error(
                    *value,
                    format!(
                        "argument '{name}' of '{}' expects '{}', got '{}'",
                        sig.name, expected, vty
                    ),
                );
            }
            bound[slot] = true;
        }
        for (name, id) in &generics {
            if let (Some(bound), Some(ty)) = (self.generic_bounds.get(id), subst.get(id)) {
                if !bound_ok(bound, ty, &self.classes) {
                    self.error(
                        node,
                        format!(
                            "type argument '{ty}' for '{name}' of '{}' does not satisfy bound '{bound}'",
                            sig.name
                        ),
                    );
                }
            }
        }
        self.note_class_ctor_args(node, &sig.name, &generics, &subst);
        self.record_call_instance(node, sig, &generics, &subst, &const_values);
        inferred_ret(sig, &subst, &generics)
    }

    fn check_call_args_any(&mut self, args: Option<&'a Node>, env: &mut Env) {
        if let Some(args) = args {
            if args.kind == NodeKind::Tuple {
                for arg in &args.children {
                    self.check_expr(arg, env);
                }
            } else {
                self.check_expr(args, env);
            }
        }
    }
}







fn generic_bound_atoms(checker: &Checker, id: u32) -> Vec<String> {
    checker
        .generic_bounds
        .get(&id)
        .map(|bound| {
            bound_union_atoms(bound)
                .into_iter()
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// `int`, `float` and `int | float` constraints all support arithmetic and `%`.
fn generic_numeric_bound(checker: &Checker, id: u32) -> bool {
    let atoms = generic_bound_atoms(checker, id);
    !atoms.is_empty() && atoms.iter().all(|a| matches!(a.as_str(), "int" | "float"))
}

/// Bitwise operators need an integer constraint (`int`) only: a `float` (or
/// `int | float`) member would make the operation invalid at runtime.
fn generic_int_bound(checker: &Checker, id: u32) -> bool {
    let atoms = generic_bound_atoms(checker, id);
    !atoms.is_empty() && atoms.iter().all(|a| a == "int")
}

fn bitwise_int_ok(checker: &Checker, ty: &Ty) -> bool {
    match ty {
        Ty::Generic { id, .. } => generic_int_bound(checker, *id),
        Ty::Int | Ty::Any => true,
        _ => false,
    }
}

/// A type variable only supports arithmetic when its bound is `int`, `float`
/// or `int | float`. Without this gate an unbound `T + T` would pass `un check`
/// and fail only at runtime for types that do not define `+` (e.g. lists).
fn arithmetic_numeric_ok(checker: &Checker, ty: &Ty) -> bool {
    match ty {
        Ty::Generic { id, .. } => generic_numeric_bound(checker, *id),
        _ => ty.is_numeric(),
    }
}

/// Operators whose operand types are combined member-by-member when a union is
/// involved. Comparisons/logical operators keep their existing behaviour.
fn is_union_arith_op(op: Option<TokenType>) -> bool {
    matches!(
        op,
        Some(
            TokenType::Plus
                | TokenType::Minus
                | TokenType::Asterisk
                | TokenType::DoubleAsterisk
                | TokenType::Slash
                | TokenType::DoubleSlash
                | TokenType::Percent
                | TokenType::BAnd
                | TokenType::BOr
                | TokenType::BXor
                | TokenType::LeftShift
                | TokenType::RightShift
        )
    )
}

fn ty_members(ty: &Ty) -> Vec<&Ty> {
    match ty {
        Ty::Union(members) => members.iter().collect(),
        other => vec![other],
    }
}

/// Result of an arithmetic operator on two non-union operands. `None` means
/// the operator is not defined for that pair; the caller reports the error.
fn scalar_arith_result(
    op: Option<TokenType>,
    lty: &Ty,
    rty: &Ty,
    checker: &Checker,
) -> Option<Ty> {
    if matches!(lty, Ty::Unknown) || matches!(rty, Ty::Unknown) {
        return Some(Ty::Unknown);
    }
    match op {
        Some(TokenType::Plus)
        | Some(TokenType::Minus)
        | Some(TokenType::Asterisk)
        | Some(TokenType::DoubleAsterisk) => {
            if matches!(op, Some(TokenType::Plus)) && *lty == Ty::Str && *rty == Ty::Str {
                return Some(Ty::Str);
            }
            if arithmetic_numeric_ok(checker, lty) && arithmetic_numeric_ok(checker, rty) {
                if *lty == Ty::Int && *rty == Ty::Int {
                    return Some(Ty::Int);
                }
                if let Ty::Generic { .. } = lty {
                    return Some(lty.clone());
                }
                if let Ty::Generic { .. } = rty {
                    return Some(rty.clone());
                }
                if matches!(lty, Ty::Any) || matches!(rty, Ty::Any) {
                    return Some(Ty::Any);
                }
                return Some(Ty::Float);
            }
            if matches!(lty, Ty::Any) || matches!(rty, Ty::Any) {
                return Some(Ty::Any);
            }
            None
        }
        Some(TokenType::Slash) => {
            if arithmetic_numeric_ok(checker, lty) && arithmetic_numeric_ok(checker, rty) {
                Some(Ty::Float)
            } else if matches!(lty, Ty::Any) || matches!(rty, Ty::Any) {
                Some(Ty::Any)
            } else {
                None
            }
        }
        Some(TokenType::DoubleSlash) => {
            if arithmetic_numeric_ok(checker, lty) && arithmetic_numeric_ok(checker, rty) {
                Some(Ty::Int)
            } else if matches!(lty, Ty::Any) || matches!(rty, Ty::Any) {
                Some(Ty::Any)
            } else {
                None
            }
        }
        Some(TokenType::Percent) => {
            // `%` is now allowed for numeric-constrained type parameters and
            // yields the generic type itself. An unconstrained `T` stays an error.
            if !arithmetic_numeric_ok(checker, lty) || !arithmetic_numeric_ok(checker, rty) {
                return None;
            }
            if let Ty::Generic { .. } = lty {
                return Some(lty.clone());
            }
            if let Ty::Generic { .. } = rty {
                return Some(rty.clone());
            }
            match (lty, rty) {
                (Ty::Int, Ty::Int) => Some(Ty::Int),
                (Ty::Float, _) | (_, Ty::Float) => Some(Ty::Float),
                (Ty::Any, _) | (_, Ty::Any) => Some(Ty::Any),
                _ => None,
            }
        }
        Some(TokenType::BAnd) | Some(TokenType::BOr) | Some(TokenType::BXor)
        | Some(TokenType::LeftShift) | Some(TokenType::RightShift) => {
            // Bitwise operators require `int` on both sides; a `float` (or
            // mixed) constraint is rejected even when the other side is `Any`.
            if !bitwise_int_ok(checker, lty) || !bitwise_int_ok(checker, rty) {
                return None;
            }
            if let Ty::Generic { .. } = lty {
                return Some(lty.clone());
            }
            if let Ty::Generic { .. } = rty {
                return Some(rty.clone());
            }
            match (lty, rty) {
                (Ty::Int, Ty::Int) => Some(Ty::Int),
                (Ty::Any, _) | (_, Ty::Any) => Some(Ty::Any),
                _ => None,
            }
        }
        _ => None,
    }
}

fn check_binop(op: Option<TokenType>, lty: &Ty, rty: &Ty, checker: &mut Checker, span: (usize, usize)) -> Ty {
    if matches!(lty, Ty::Unknown) || matches!(rty, Ty::Unknown) {
        return Ty::Unknown;
    }
    if is_union_arith_op(op) {
        if matches!(lty, Ty::Union(_)) || matches!(rty, Ty::Union(_)) {
            let mut results = Vec::new();
            for l in ty_members(lty) {
                for r in ty_members(rty) {
                    match scalar_arith_result(op, l, r, checker) {
                        Some(t) => results.push(t),
                        None => {
                            checker.binary_error(span, op.unwrap(), lty, rty);
                            return Ty::Unknown;
                        }
                    }
                }
            }
            return Ty::union(results);
        }
        return match scalar_arith_result(op, lty, rty, checker) {
            Some(t) => t,
            None => {
                checker.binary_error(span, op.unwrap(), lty, rty);
                Ty::Unknown
            }
        };
    }
    match op {
        Some(TokenType::Equal) | Some(TokenType::Unequal) => {
            if eq_comparable(lty, rty) {
                return Ty::Bool;
            }
            checker.binary_error(span, op.unwrap(), lty, rty);
            Ty::Unknown
        }
        Some(TokenType::LessThan)
        | Some(TokenType::GreaterThan)
        | Some(TokenType::LessOrEqual)
        | Some(TokenType::GreaterOrEqual) => {
            if lt_comparable(lty, rty) {
                return Ty::Bool;
            }
            checker.binary_error(span, op.unwrap(), lty, rty);
            Ty::Unknown
        }
        Some(TokenType::Is) | Some(TokenType::IsNot) | Some(TokenType::In) => Ty::Bool,
        Some(TokenType::And) | Some(TokenType::Or) => {
            match (lty, rty) {
                (Ty::Bool, Ty::Bool) => Ty::Bool,
                (Ty::Any, _) | (_, Ty::Any) => Ty::Any,
                (a, b) if a == b => a.clone(),
                _ => {
                    checker.binary_error(span, op.unwrap(), lty, rty);
                    Ty::Unknown
                }
            }
        }
        Some(TokenType::Xor) => {
            if matches!(lty, Ty::Bool | Ty::Any) && matches!(rty, Ty::Bool | Ty::Any) {
                Ty::Bool
            } else if matches!(lty, Ty::Int) && matches!(rty, Ty::Int) {
                Ty::Int
            } else {
                Ty::Any
            }
        }
        Some(TokenType::DoubleQuestion) => Ty::union(vec![lty.clone(), rty.clone()]),
        Some(TokenType::DotDot) => {
            if (lty.is_integer_ish() || matches!(lty, Ty::Float)) && (rty.is_integer_ish() || matches!(rty, Ty::Float)) {
                Ty::Any            } else if matches!(lty, Ty::Any) || matches!(rty, Ty::Any) {
                Ty::Any
            } else {
                checker.binary_error(span, op.unwrap(), lty, rty);
                Ty::Unknown
            }
        }
        _ => {
            Ty::Any
        }
    }
}

fn eq_comparable(lty: &Ty, rty: &Ty) -> bool {
    match (lty, rty) {
        (Ty::Any, _) | (_, Ty::Any) => true,
        (Ty::Generic { .. }, _) | (_, Ty::Generic { .. }) => true,
        (Ty::None_, _) | (_, Ty::None_) => true,
        (Ty::Int, Ty::Int) | (Ty::Int, Ty::Float) | (Ty::Float, Ty::Int) | (Ty::Float, Ty::Float) => true,
        (Ty::Bool, Ty::Bool) => true,
        (Ty::Str, Ty::Str) => true,
        (Ty::Bytes, Ty::Bytes) => true,
        (Ty::Class(a), Ty::Class(b)) => a == b,
        (Ty::Tuple(a), Ty::Tuple(b)) => a.len() == b.len()
            && a.iter().zip(b.iter()).all(|(x, y)| eq_comparable(x, y)),
        (Ty::List(a), Ty::List(b)) => eq_comparable(a, b),
        (Ty::Set(a), Ty::Set(b)) => eq_comparable(a, b),
        (Ty::Dict(k1, v1), Ty::Dict(k2, v2)) => eq_comparable(k1, k2) && eq_comparable(v1, v2),
        (Ty::Union(members), other) | (other, Ty::Union(members)) => {
            members.iter().all(|m| eq_comparable(m, other))
        }
        _ => false,
    }
}

fn lt_comparable(lty: &Ty, rty: &Ty) -> bool {
    match (lty, rty) {
        (Ty::Any, _) | (_, Ty::Any) => true,
        (Ty::Generic { .. }, _) | (_, Ty::Generic { .. }) => true,
        (Ty::Int, Ty::Int) | (Ty::Int, Ty::Float) | (Ty::Float, Ty::Int) | (Ty::Float, Ty::Float) => true,
        (Ty::Str, Ty::Str) => true,
        (Ty::Union(members), other) | (other, Ty::Union(members)) => {
            members.iter().all(|m| lt_comparable(m, other))
        }
        _ => false,
    }
}

impl Checker<'_> {
    fn binary_error(&mut self, span: (usize, usize), op: TokenType, lty: &Ty, rty: &Ty) -> Ty {
        let name = match op {
            TokenType::Plus => "+",
            TokenType::Minus => "-",
            TokenType::Asterisk => "*",
            TokenType::Slash => "/",
            TokenType::DoubleSlash => "//",
            TokenType::Percent => "%",
            TokenType::DoubleAsterisk => "**",
            TokenType::BAnd => "&",
            TokenType::BOr => "|",
            TokenType::BXor => "^",
            TokenType::LeftShift => "<<",
            TokenType::RightShift => ">>",
            TokenType::Equal => "==",
            TokenType::Unequal => "!=",
            TokenType::LessThan => "<",
            TokenType::GreaterThan => ">",
            TokenType::LessOrEqual => "<=",
            TokenType::GreaterOrEqual => ">=",
            TokenType::And => "and",
            TokenType::Or => "or",
            TokenType::DotDot => "..",
            _ => "op",
        };
        self.error_span(span.0, span.1,
            format!("unsupported operand types for '{name}': '{}' and '{}'", lty, rty),
        );
        Ty::Unknown
    }
}

fn list_member_sig(elem: &Ty, name: &str) -> Option<(Vec<Ty>, Vec<String>, usize, Ty)> {
    let e = elem.clone();
    let list_e = Ty::list(e.clone());
    let mk = |params: Vec<(String, Ty)>, required: usize, ret: Ty| {
        let names = params.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>();
        let params = params.into_iter().map(|(_, t)| t).collect::<Vec<_>>();
        Some((params, names, required, ret))
    };
    let int = Ty::Int;
    let boolean = Ty::Bool;
    match name {
        "add" | "hpush" => mk(vec![("value".into(), e.clone())], 1, Ty::None_),
        "extend" => mk(vec![("value".into(), Ty::Any)], 1, Ty::None_),
        "insert" => mk(vec![("value".into(), e.clone()), ("index".into(), int.clone())], 2, list_e),
        "extend_insert" => mk(vec![("value".into(), Ty::Any), ("index".into(), int.clone())], 2, list_e),
        "remove" => mk(vec![("obj".into(), e.clone())], 1, boolean.clone()),
        "remove_at" => mk(vec![("index".into(), int.clone())], 1, boolean.clone()),
        "index_of" => mk(vec![("obj".into(), e.clone())], 1, int.clone()),
        "contains" => mk(vec![("obj".into(), e.clone())], 1, boolean.clone()),
        "order" => mk(vec![("fn".into(), Ty::Any)], 1, Ty::None_),
        "sort" => mk(vec![], 0, Ty::None_),
        "reverse" => mk(vec![], 0, Ty::None_),
        "clear" => mk(vec![], 0, Ty::None_),
        "binary_search" => mk(vec![("obj".into(), e.clone())], 1, int.clone()),
        "lower_bound" => mk(vec![("obj".into(), e.clone())], 1, int.clone()),
        "upper_bound" => mk(vec![("obj".into(), e.clone())], 1, int.clone()),
        "hpop" => mk(vec![], 0, e.clone()),
        "pop" => mk(vec![("index".into(), int.clone())], 0, e.clone()),
        "map" => mk(vec![("type".into(), Ty::Any)], 1, Ty::list(Ty::Any)),
        // C# `Resize([Self] List self)` is a no-arg capacity helper; Rust `Vec`
        // manages capacity itself, so the native dispatch is a no-op.
        "resize" => mk(vec![], 0, Ty::None_),
        _ => None,
    }
}

/// Str methods served by the existing `unrt_call_native("str", ...)`
/// dispatch. NRT owns the implementations; typeck only needs the signature.
fn str_member_sig(name: &str) -> Option<(Vec<Ty>, Vec<String>, usize, Ty)> {
    match name {
        "to_upper" | "to_lower" => Some((vec![], vec![], 0, Ty::Str)),
        "split" => Some((vec![Ty::Str], vec!["sep".into()], 1, Ty::list(Ty::Str))),
        _ => None,
    }
}

/// Set methods served by the existing `unrt_call_native("set", ...)`
/// dispatch. NRT owns the implementations; typeck only needs the signature.
fn set_member_sig(elem: &Ty, name: &str) -> Option<(Vec<Ty>, Vec<String>, usize, Ty)> {
    let e = elem.clone();
    match name {
        "add" => Some((vec![e], vec!["value".into()], 1, Ty::None_)),
        "contains" => Some((vec![e], vec!["value".into()], 1, Ty::Bool)),
        _ => None,
    }
}

fn dict_member_sig(key: &Ty, value: &Ty, name: &str) -> Option<(Vec<Ty>, Vec<String>, usize, Ty)> {
    let list_k = Ty::list(key.clone());
    let list_v = Ty::list(Ty::Any);
    let mk = |params: Vec<(String, Ty)>, required: usize, ret: Ty| {
        let names = params.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>();
        let params = params.into_iter().map(|(_, t)| t).collect::<Vec<_>>();
        Some((params, names, required, ret))
    };
    let boolean = Ty::Bool;
    match name {
        "add" => mk(vec![("key".into(), key.clone()), ("value".into(), value.clone())], 2, Ty::None_),
        "remove" => mk(vec![("key".into(), key.clone())], 1, boolean.clone()),
        "get" => mk(vec![("key".into(), key.clone()), ("default_value".into(), Ty::Any)], 1, value.clone()),
        "contains_key" => mk(vec![("key".into(), key.clone())], 1, boolean.clone()),
        "contains_value" => mk(vec![("value".into(), value.clone())], 1, boolean.clone()),
        "clear" => mk(vec![], 0, Ty::None_),
        "keys" => mk(vec![], 0, list_k),
        "values" => mk(vec![], 0, list_v),
        _ => None,
    }
}

/// Bind a type variable from a call-site argument. Repeated incompatible
/// bindings widen to `Any` (the dynamic escape hatch) instead of failing.
/// Split a bound expression on top-level `|` (e.g. `int | float`,
/// `list[int] | dict[str, int]`). Brackets/parens keep nested commas and
/// unions together.
fn bound_union_atoms(bound: &str) -> Vec<&str> {
    let mut atoms = Vec::new();
    let mut depth = 0usize;
    let mut last = 0usize;
    for (i, ch) in bound.char_indices() {
        match ch {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.saturating_sub(1),
            '|' if depth == 0 => {
                atoms.push(bound[last..i].trim());
                last = i + 1;
            }
            _ => {}
        }
    }
    atoms.push(bound[last..].trim());
    atoms.into_iter().filter(|atom| !atom.is_empty()).collect()
}

fn bound_ok(bound: &str, ty: &Ty, classes: &HashMap<String, ClassInfo>) -> bool {
    if matches!(ty, Ty::Any | Ty::Unknown | Ty::Generic { .. }) {
        return true;
    }
    if let Ty::Union(members) = ty {
        return members.iter().all(|m| bound_ok(bound, m, classes));
    }
    let atoms = bound_union_atoms(bound);
    if atoms.len() > 1 {
        return atoms.iter().any(|atom| bound_ok(atom, ty, classes));
    }
    let bound = atoms.first().copied().unwrap_or("");
    match bound {
        "int" => matches!(ty, Ty::Int),
        "float" => matches!(ty, Ty::Float),
        "bool" => matches!(ty, Ty::Bool),
        "str" => matches!(ty, Ty::Str),
        "list" => matches!(ty, Ty::List(_)),
        "dict" => matches!(ty, Ty::Dict(_, _)),
        other => match ty {
            Ty::Class(name) => name.as_ref() == other || is_subclass_with(classes, name, other),
            _ => false,
        },
    }
}

fn bind_inferred(subst: &mut HashMap<u32, Ty>, id: u32, actual: &Ty) {
    let value = if matches!(actual, Ty::Unknown) {
        Ty::Any
    } else {
        actual.clone()
    };
    match subst.get(&id) {
        None => {
            subst.insert(id, value);
        }
        Some(prev) if prev == &value || matches!(prev, Ty::Any) => {}
        Some(_) => {
            subst.insert(id, Ty::Any);
        }
    }
}

/// Infer type-variable bindings by matching a signature's parameter type
/// against the type of the argument supplied at the call site.
fn unify_generic(pattern: &Ty, actual: &Ty, subst: &mut HashMap<u32, Ty>) {
    match pattern {
        Ty::Generic { id, .. } => bind_inferred(subst, *id, actual),
        Ty::List(a) => {
            if let Ty::List(b) = actual {
                unify_generic(a, b, subst);
            }
        }
        Ty::Set(a) => {
            if let Ty::Set(b) = actual {
                unify_generic(a, b, subst);
            }
        }
        Ty::Dict(ka, va) => {
            if let Ty::Dict(kb, vb) = actual {
                unify_generic(ka, kb, subst);
                unify_generic(va, vb, subst);
            }
        }
        Ty::Tuple(items) => {
            if let Ty::Tuple(others) = actual {
                for (a, b) in items.iter().zip(others.iter()) {
                    unify_generic(a, b, subst);
                }
            }
        }
        Ty::Union(members) => {
            for m in members.iter() {
                unify_generic(m, actual, subst);
            }
        }
        Ty::Func { params, ret, .. } => {
            if let Ty::Func { params: others, ret: other_ret, .. } = actual {
                for (a, b) in params.iter().zip(others.iter()) {
                    unify_generic(a, b, subst);
                }
                unify_generic(ret, other_ret, subst);
            }
        }
        _ => {}
    }
}

fn substitute_generic(ty: &Ty, subst: &HashMap<u32, Ty>) -> Ty {
    match ty {
        Ty::Generic { id, .. } => subst.get(id).cloned().unwrap_or(Ty::Any),
        Ty::List(a) => Ty::List(Rc::new(substitute_generic(a, subst))),
        Ty::Set(a) => Ty::Set(Rc::new(substitute_generic(a, subst))),
        Ty::Dict(k, v) => Ty::Dict(
            Rc::new(substitute_generic(k, subst)),
            Rc::new(substitute_generic(v, subst)),
        ),
        Ty::Tuple(items) => Ty::Tuple(items.iter().map(|t| substitute_generic(t, subst)).collect()),
        Ty::Union(members) => Ty::union(members.iter().map(|t| substitute_generic(t, subst)).collect()),
        Ty::Func { params, names, ret, required } => Ty::Func {
            params: params.iter().map(|t| substitute_generic(t, subst)).collect(),
            names: names.clone(),
            ret: Rc::new(substitute_generic(ret, subst)),
            required: *required,
        },
        other => other.clone(),
    }
}

/// Substitute inferred bindings into a call's result type. Unconstrained
/// variables become `Any`, so an under-determined generic call stays dynamic.
fn inferred_ret(sig: &FnSig, subst: &HashMap<u32, Ty>, generics: &[(String, u32)]) -> Ty {
    let mut full = subst.clone();
    for (_, id) in generics {
        full.entry(*id).or_insert(Ty::Any);
    }
    substitute_generic(&sig.ret, &full)
}

pub fn assignable(target: &Ty, value: &Ty, classes: &HashMap<String, ClassInfo>) -> bool {
    if matches!(target, Ty::Any | Ty::Generic { .. })
        || matches!(value, Ty::Any | Ty::Generic { .. })
    {
        return true;
    }
    if matches!(target, Ty::Unknown) || matches!(value, Ty::Unknown) {
        return true;    }
    match (target, value) {
        (_, Ty::Union(members)) => {
            members.iter().all(|m| assignable(target, m, classes))
        }
        (Ty::Union(members), value) => {
            members.iter().any(|m| assignable(m, value, classes))
        }
        (Ty::List(a), Ty::List(b)) => assignable_elem(a, b, classes),
        (Ty::Set(a), Ty::Set(b)) => assignable_elem(a, b, classes),
        (Ty::Dict(k1, v1), Ty::Dict(k2, v2)) => {
            assignable_elem(k1, k2, classes) && assignable_elem(v1, v2, classes)
        }
        (Ty::Tuple(a), Ty::Tuple(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| assignable(x, y, classes))
        }
        (Ty::Class(a), Ty::Class(b)) => {
            if a == b {
                return true;
            }
            is_subclass_with(classes, b, a)
        }
        (Ty::Func { params: a_params, names: _, ret: a_ret, required: a_req }, Ty::Func { params: b_params, names: _, ret: b_ret, required: b_req }) => {
            // `check_lambda` types lambdas as `fn(any)->any` with required=0;
            // such a stub must fill a typed `fn(int)->int` slot.
            b_req <= a_req
                && a_params.len() == b_params.len()
                && a_params
                    .iter()
                    .zip(b_params.iter())
                    .all(|(a, b)| assignable(a, b, classes))
                && assignable(a_ret, b_ret, classes)
        }
        (Ty::Int, Ty::Int) | (Ty::Float, Ty::Float) | (Ty::Bool, Ty::Bool) | (Ty::Str, Ty::Str)
        | (Ty::Bytes, Ty::Bytes) | (Ty::None_, Ty::None_) => true,
        (Ty::Float, Ty::Int) => true,
        _ => false,
    }
}

pub(crate) fn native_module_ret_type(module: &str, member: &str) -> Option<Ty> {
    let int = Ty::Int;
    let float = Ty::Float;
    let boolean = Ty::Bool;
    let string = Ty::Str;
    match (module, member) {
        ("math", "sign") | ("math", "isqrt") => Some(int.clone()),
        ("math", "is_nan") | ("math", "is_infinite") | ("math", "is_finite") => Some(boolean.clone()),
        ("os", "pid") | ("os", "cpuCount") | ("os", "tickCount") => Some(int.clone()),
        ("os", "is64bit") => Some(boolean.clone()),
        ("os", "name") | ("os", "arch") | ("os", "hostname") | ("os", "username") | ("os", "version")
        | ("os", "sep") | ("os", "pathsep") | ("os", "linesep") => Some(string.clone()),
        ("sys", "pid") | ("sys", "cpuCount") | ("sys", "tickCount")
        | ("sys", "getcalldepth") | ("sys", "getrecursionlimit") => Some(int.clone()),
        ("sys", "is64bit") => Some(boolean.clone()),
        ("sys", "name") | ("sys", "arch") | ("sys", "hostname") | ("sys", "username") | ("sys", "version")
        | ("sys", "sep") | ("sys", "pathsep") | ("sys", "linesep") => Some(string.clone()),
        ("time", "epoch") | ("time", "epoch_ms") | ("time", "monotonic_ms") => Some(int.clone()),
        ("time", "monotonic") => Some(float.clone()),
        ("fs", "exists") | ("fs", "file") | ("fs", "dir") | ("fs", "readonly") | ("fs", "hidden") => Some(boolean.clone()),
        ("fs", "size") => Some(int.clone()),
        ("fs", "created") | ("fs", "modified") | ("fs", "accessed")
        | ("fs", "join") | ("fs", "parent") | ("fs", "name") | ("fs", "stem") | ("fs", "ext")
        | ("fs", "absolute") | ("fs", "relative") | ("fs", "normalize")
        | ("fs", "cwd") | ("fs", "temp") | ("fs", "home") | ("fs", "exe") | ("fs", "app") => Some(string.clone()),
        ("codes", "ord") | ("codes", "ascii") => Some(int.clone()),
        ("codes", "bin") | ("codes", "oct") | ("codes", "hex") | ("codes", "chr") => Some(string.clone()),
        ("random", "int") => Some(int.clone()),
        ("random", "float") => Some(float.clone()),
        ("random", "bool") | ("random", "chance") => Some(boolean.clone()),
        ("random", "uuid") => Some(string.clone()),
        ("re", "test") => Some(boolean.clone()),
        ("re", "escape") => Some(string.clone()),
        // `re.find_all` returns a list of matched strings. NRT already serves
        // this through the existing `unrt_call_native("re", "find_all")` bridge.
        ("re", "find_all") | ("re", "split") => Some(Ty::list(string.clone())),
        // NAT-07 binary I/O results (fs.read_bytes / bytes.* constructors and
        // transformations). `bytes.len`/`bytes.get` stay int and the writers
        // stay none, matching the runtime signatures.
        ("http", "connect") => Some(Ty::Class(Rc::from("http_client"))),
        ("ws", "connect") => Some(Ty::Class(Rc::from("web_socket"))),
        ("fs", "read_bytes") => Some(Ty::Bytes),
        ("fs", "write_bytes") => Some(Ty::None_),
        ("bytes", "from_str") | ("bytes", "from_list") | ("bytes", "from_hex")
        | ("bytes", "slice") | ("bytes", "concat") => Some(Ty::Bytes),
        ("bytes", "to_str") | ("bytes", "to_hex") => Some(string.clone()),
        ("bytes", "to_list") => Some(Ty::list(int.clone())),
        ("bytes", "len") | ("bytes", "get") => Some(int.clone()),
        ("bytes", "eq") | ("bytes", "is_bytes") => Some(boolean.clone()),
        // Cooperative `flow`/`atomic` handles (NRT tag 16). The synthetic
        // classes are registered in `native_handle_classes`; method calls
        // route through the existing `unrt_call_native` bridge as
        // `("flow", "<kind>.<method>")`, so no new NativeType or ABI is added.
        ("flow", "lock") => Some(Ty::Class(Rc::from("lock"))),
        ("flow", "spawn") => Some(Ty::Class(Rc::from("pool"))),
        ("atomic", "int") => Some(Ty::Class(Rc::from("atomic_int"))),
        ("atomic", "bool") => Some(Ty::Class(Rc::from("atomic_bool"))),
        _ => None,
    }
}

fn assignable_elem(a: &Ty, b: &Ty, classes: &HashMap<String, ClassInfo>) -> bool {
    if matches!(a, Ty::Any | Ty::Generic { .. }) || matches!(b, Ty::Any | Ty::Generic { .. }) {
        return true;
    }
    if matches!((a, b), (Ty::Func { .. }, Ty::Func { .. })) {
        return assignable(a, b, classes);
    }
    a == b
}

fn is_subclass_with(classes: &HashMap<String, ClassInfo>, child: &str, base: &str) -> bool {
    if child == base {
        return true;
    }
    let mut stack = vec![child.to_string()];
    let mut seen = Vec::new();
    while let Some(current) = stack.pop() {
        if seen.iter().any(|n| n == &current) {
            continue;
        }
        seen.push(current.clone());
        let Some(info) = classes.get(&current) else {
            continue;
        };
        for b in &info.bases {
            if b == base {
                return true;
            }
            stack.push(b.clone());
        }
    }
    false
}

fn builtin_ty(name: &str) -> Option<Ty> {
    fn func(params: Vec<Ty>, ret: Ty) -> Ty {
        let names = (0..params.len()).map(|i| format!("arg{i}")).collect::<Vec<_>>();
        let required = params.len();
        Ty::Func {
            params: params.into(),
            names: names.into(),
            ret: Rc::new(ret),
            required,
        }
    }
    match name {
        "int" => Some(func(vec![Ty::Any], Ty::Int)),
        "float" => Some(func(vec![Ty::Any], Ty::Float)),
        "bool" => Some(func(vec![Ty::Any], Ty::Bool)),
        "str" => Some(func(vec![Ty::Any], Ty::Str)),
        "len" => Some(func(vec![Ty::Any], Ty::Int)),
        "hash" => Some(func(vec![Ty::Any], Ty::Int)),
        "type" | "repr" => Some(func(vec![Ty::Any], Ty::Str)),
        "exit" => Some(func(vec![Ty::Any], Ty::None_)),
        "list" | "tuple" | "set" => Some(func(vec![Ty::Any], Ty::list(Ty::Any))),
        "dict" => Some(func(vec![Ty::Any], Ty::dict(Ty::Any, Ty::Any))),
        "throw" => Some(func(vec![Ty::Any], Ty::Any)),
        "throw_if" | "throw_unless" => Some(func(vec![Ty::Any, Ty::Any], Ty::Any)),
        _ => None,
    }
}



pub fn check_program(source: &Source, root: &Node) -> Result<CheckedProgram, Vec<LangError>> {
    check_program_with_options(source, root, CheckOptions::default())
}

pub fn check_program_with_options(
    source: &Source,
    root: &Node,
    opts: CheckOptions,
) -> Result<CheckedProgram, Vec<LangError>> {
    Checker::new(source, root, opts).run()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build the kind of annotation node FE-01 hands over: an `Identifier`
    /// carrying the complete `func(...) -> ...` text in a `Const::Str`.
    fn annotation_node(source: &Source, text: &str) -> Node {
        Node::new(0, source.code.len(), NodeKind::Identifier)
            .with_value(Const::Str(text.to_string()))
    }

    fn checker_for<'a>(source: &'a Source, root: &'a Node) -> Checker<'a> {
        Checker::new(source, root, CheckOptions::default())
    }

    #[test]
    fn func_annotation_parses_into_ty_func() {
        let text = "func(int, int) -> int";
        let source = Source::new("func.un", text);
        let node = annotation_node(&source, text);
        let root = Node::new(0, 0, NodeKind::Block);
        let mut checker = checker_for(&source, &root);
        let ty = checker.parse_annotation_node(&node);

        match &ty {
            Ty::Func { params, names, ret, required } => {
                assert_eq!(params.as_ref(), &[Ty::Int, Ty::Int]);
                assert_eq!(names.as_ref(), &["arg0".to_string(), "arg1".to_string()]);
                assert_eq!(**ret, Ty::Int);
                assert_eq!(*required, 2);
            }
            other => panic!("expected Ty::Func, got {}", other.display()),
        }
        assert_eq!(ty.display(), "fn(int, int) -> int");
        assert!(checker.errors.is_empty());
    }

    #[test]
    fn func_annotation_supports_nested_and_zero_arg_types() {
        let cases = [
            ("func() -> int", "fn() -> int"),
            ("func(list[int]) -> str", "fn(list[int]) -> str"),
            ("list[func(int, int) -> int]", "list[fn(int, int) -> int]"),
            ("func(func(int) -> int, int) -> int", "fn(fn(int) -> int, int) -> int"),
            ("func(int | str) -> none", "fn(int | str) -> none"),
            ("func(int) -> list[func(int, int) -> int]", "fn(int) -> list[fn(int, int) -> int]"),
        ];
        for (text, expected) in cases {
            let source = Source::new("func.un", text);
            let node = annotation_node(&source, text);
            let root = Node::new(0, 0, NodeKind::Block);
            let mut checker = checker_for(&source, &root);
            let ty = checker.parse_annotation_node(&node);
            assert_eq!(ty.display(), expected, "annotation: {text}");
            assert!(checker.errors.is_empty(), "unexpected errors for {text}");
        }
    }

    #[test]
    fn implicit_func_alias_resolves_through_text_atom() {
        let text = "func(int) -> str";
        let source = Source::new("func.un", text);
        let root = Node::new(0, 0, NodeKind::Block);
        let checker = checker_for(&source, &root);
        let ty = checker.try_type_text(text).expect("func type text should resolve");
        assert_eq!(ty.display(), "fn(int) -> str");
        match ty {
            Ty::Func { params, names, ret, required } => {
                assert_eq!(params.as_ref(), &[Ty::Int]);
                assert_eq!(names.as_ref(), &["arg0".to_string()]);
                assert_eq!(*ret, Ty::Str);
                assert_eq!(required, 1);
            }
            other => panic!("expected Ty::Func, got {}", other.display()),
        }
    }

    #[test]
    fn typechecks_function_with_func_typed_parameter() {
        // Mirrors the AST shape FE-01 produces: the `func(...)` type is a
        // single Identifier annotation node carrying the full text.
        let code = "fn apply(f: func(int) -> int, x: int) -> int\n    pass\n";
        let source = Source::new("apply.un", code);
        let head = &code[..code.find('\n').unwrap()];
        let func_text = "func(int) -> int";
        let func_start = code.find(func_text).unwrap();
        let ret_start = head.rfind("int").unwrap();
        let f_start = code.find("f:").unwrap();
        let x_start = code.find("x:").unwrap();
        let params_start = code.find('(').unwrap();
        let params_end = code.find(')').unwrap();

        let ty_node = Node::new(func_start, func_text.len(), NodeKind::Identifier)
            .with_value(Const::Str(func_text.to_string()));
        let int_ty = |at: usize| Node::new(at, 3, NodeKind::Identifier);
        let param = |name_start: usize, ty: Node| {
            Node::with_children(
                name_start,
                ty.start + ty.length - name_start,
                NodeKind::Parameter,
                None,
                vec![Node::with_children(
                    name_start,
                    ty.start + ty.length - name_start,
                    NodeKind::Typed,
                    None,
                    vec![Node::new(name_start, 1, NodeKind::Identifier), ty],
                )],
            )
        };
        let params = Node::with_children(
            params_start,
            params_end + 1 - params_start,
            NodeKind::Tuple,
            None,
            vec![
                param(f_start, ty_node),
                param(x_start, int_ty(code.find("x: int").unwrap() + 3)),
            ],
        );
        let body = Node::new(code.find("pass").unwrap(), 4, NodeKind::Block);
        let function = Node::with_children(
            0,
            head.len(),
            NodeKind::Function,
            None,
            vec![
                Node::new(code.find("apply").unwrap(), 5, NodeKind::Identifier),
                params,
                body,
                int_ty(ret_start),
            ],
        );
        let root = Node::with_children(0, code.len(), NodeKind::Block, None, vec![function]);

        let checked = check_program(&source, &root).expect("func-typed parameter should typecheck");
        let sig = checked.sigs.get("apply").expect("apply signature");
        assert_eq!(sig.param_names, vec!["f".to_string(), "x".to_string()]);
        match &sig.params[0] {
            Ty::Func { params, ret, required, .. } => {
                assert_eq!(params.as_ref(), &[Ty::Int]);
                assert_eq!(**ret, Ty::Int);
                assert_eq!(*required, 1);
            }
            other => panic!("expected Ty::Func, got {}", other.display()),
        }
        assert_eq!(sig.params[1], Ty::Int);
        assert_eq!(sig.ret, Ty::Int);
    }

    #[test]
    fn type_text_helpers_track_parentheses() {
        assert_eq!(
            split_union("func(int | str) -> int | none"),
            vec!["func(int | str) -> int", "none"]
        );
        assert_eq!(
            split_top_level("func(int, int) -> int, list[int]", ','),
            vec!["func(int, int) -> int", "list[int]"]
        );
        let text = "func(int) -> list[int]";
        assert_eq!(
            find_top_bracket(text),
            Some(text.find("list[").unwrap() + "list".len())
        );
        assert_eq!(find_top_bracket("func(list[int], int) -> int"), None);
    }

    /// FE-01 hands `types.u32` over as one `Const::Str` annotation atom. The
    /// source span here is deliberately blank so the assertion also proves
    /// `text_of` prefers the carried text over the span.
    fn qualified_annotation_node(text: &str) -> Node {
        Node::new(0, 0, NodeKind::Identifier).with_value(Const::Str(text.to_string()))
    }

    #[test]
    fn qualified_fixed_width_annotation_resolves_like_bare() {
        let cases = [
            ("types.u8", Ty::Int),
            ("types.u16", Ty::Int),
            ("types.u32", Ty::Int),
            ("types.u64", Ty::Int),
            ("types.i8", Ty::Int),
            ("types.i16", Ty::Int),
            ("types.i32", Ty::Int),
            ("types.i64", Ty::Int),
            ("types.f32", Ty::Float),
            ("types.f64", Ty::Float),
        ];
        for (text, expected) in cases {
            let source = Source::new("qualified.un", "  ");
            let node = qualified_annotation_node(text);
            let root = Node::new(0, 0, NodeKind::Block);
            let mut checker = checker_for(&source, &root);
            checker.import_names.push("types".to_string());
            let ty = checker.parse_annotation_node(&node);
            assert_eq!(ty, expected, "annotation: {text}");
            assert!(checker.errors.is_empty(), "unexpected errors for {text}");
        }
    }

    #[test]
    fn qualified_fixed_width_without_import_is_unknown() {
        let text = "types.u32";
        let source = Source::new("qualified.un", "  ");
        let node = qualified_annotation_node(text);
        let root = Node::new(0, 0, NodeKind::Block);
        let mut checker = checker_for(&source, &root);
        let ty = checker.parse_annotation_node(&node);
        assert_eq!(ty, Ty::Unknown);
        assert!(
            checker.errors.iter().any(|e| e.message.contains("unknown type 'u32'")),
            "expected the same unknown-type diagnostic as bare u32, got {:?}",
            checker.errors.iter().map(|e| e.message.clone()).collect::<Vec<_>>()
        );
    }

    /// Build the `is`-RHS node FE-01 hands over: bare fixed-width names are an
    /// `Identifier`, qualified ones a `Property` whose source text is the full
    /// `types.u32` spelling. `qualified` selects which shape to produce.
    fn is_rhs_node(code: &str, qualified: bool) -> Node {
        if qualified {
            // `x is types.u32`: receiver at 5..10, member at 11..14.
            let receiver = Node::new(5, 5, NodeKind::Identifier);
            let member = Node::new(11, 3, NodeKind::Identifier);
            Node::with_children(5, 9, NodeKind::Property, None, vec![receiver, member])
        } else {
            Node::new(5, code.len() - 5, NodeKind::Identifier)
        }
    }

    #[test]
    fn is_rhs_fixed_width_resolves_when_types_imported() {
        let cases = [
            ("x is u32", false, Ty::Int),
            ("x is f32", false, Ty::Float),
            ("x is types.u32", true, Ty::Int),
            ("x is types.f64", true, Ty::Float),
        ];
        for (code, qualified, expected) in cases {
            let source = Source::new("is.un", code);
            let rhs = is_rhs_node(code, qualified);
            let root = Node::new(0, 0, NodeKind::Block);

            let mut imported = checker_for(&source, &root);
            imported.import_names.push("types".to_string());
            assert_eq!(is_type_rhs(&imported, &rhs), Some(expected), "{code}");

            let plain = checker_for(&source, &root);
            assert_eq!(is_type_rhs(&plain, &rhs), None, "{code} (no import)");
        }
    }

    #[test]
    fn is_fixed_width_rhs_typechecks_with_import_and_stays_undefined_without() {
        let cases = [
            ("x is u32", false, "undefined name 'u32'"),
            ("x is types.u32", true, "undefined name 'types'"),
        ];
        for (code, qualified, expected_error) in cases {
            let source = Source::new("is.un", code);
            let lhs = Node::new(0, 1, NodeKind::Integer).with_value(Const::Int(1));
            let is = Node::with_children(
                0,
                code.len(),
                NodeKind::Binary,
                Some(TokenType::Is),
                vec![lhs, is_rhs_node(code, qualified)],
            );
            let root = Node::with_children(0, code.len(), NodeKind::Block, None, vec![is]);

            let mut imported = checker_for(&source, &root);
            imported.import_names.push("types".to_string());
            let errors = imported.run().err().unwrap_or_default();
            assert!(
                errors.is_empty(),
                "{code} with `use types` must typecheck: {:?}",
                errors.iter().map(|e| e.message.clone()).collect::<Vec<_>>()
            );

            let plain = checker_for(&source, &root);
            let errors = match plain.run() {
                Ok(_) => panic!("{code} without `use types` must stay undefined"),
                Err(errors) => errors,
            };
            assert!(
                errors.iter().any(|e| e.message.contains(expected_error)),
                "{code}: expected {expected_error}, got {:?}",
                errors.iter().map(|e| e.message.clone()).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn qualified_fixed_width_bounds_match_bare() {
        for qualified in ["types.u8", "types.u16", "types.u32", "types.u64",
                          "types.i8", "types.i16", "types.i32", "types.i64"] {
            let bare = &qualified["types.".len()..];
            assert_eq!(
                fixed_width_bounds(qualified),
                fixed_width_bounds(bare),
                "bounds must match for {qualified}"
            );
        }
        assert_eq!(fixed_width_bounds("types.f32"), None);
        assert_eq!(fixed_width_bounds("f32"), None);
    }

    #[test]
    fn nested_qualified_fixed_width_annotations() {
        let cases = [
            ("list[types.u32]", "list[int]", true),
            ("types.u32 | types.i64", "int", true),
            ("dict[types.i32, types.f64]", "dict[int, float]", true),
            ("func(types.u64) -> types.i8", "fn(int) -> int", true),
            ("list[types.u32]", "list[<unknown>]", false),
        ];
        for (text, expected, imported) in cases {
            let source = Source::new("qualified.un", "  ");
            let node = qualified_annotation_node(text);
            let root = Node::new(0, 0, NodeKind::Block);
            let mut checker = checker_for(&source, &root);
            if imported {
                checker.import_names.push("types".to_string());
            }
            let ty = checker.parse_annotation_node(&node);
            assert_eq!(ty.display(), expected, "annotation: {text}");
            if imported {
                assert!(checker.errors.is_empty(), "unexpected errors for {text}");
            }
        }
    }

    #[test]
    fn qualified_fixed_width_range_check_uses_bare_semantics() {
        let code = "types.u8";
        let source = Source::new("qualified.un", code);
        let ann = Node::new(0, 0, NodeKind::Identifier)
            .with_value(Const::Str("types.u8".to_string()));
        let typed = Node::with_children(
            0,
            code.len(),
            NodeKind::Typed,
            None,
            vec![Node::new(0, 1, NodeKind::Identifier), ann],
        );
        let val = Node::new(0, 1, NodeKind::Integer).with_value(Const::Int(7));
        let assign = Node::with_children(0, code.len(), NodeKind::Assign, None, vec![typed, val]);
        let root = Node::with_children(0, code.len(), NodeKind::Block, None, vec![assign]);
        let mut checker = checker_for(&source, &root);
        checker.import_names.push("types".to_string());
        assert!(matches!(checker.run(), Ok(_)), "in-range `types.u8 = 7` must typecheck");

        let ann = Node::new(0, 0, NodeKind::Identifier)
            .with_value(Const::Str("types.u8".to_string()));
        let typed = Node::with_children(
            0,
            code.len(),
            NodeKind::Typed,
            None,
            vec![Node::new(0, 1, NodeKind::Identifier), ann],
        );
        let val = Node::new(0, 1, NodeKind::Integer).with_value(Const::Int(300));
        let assign = Node::with_children(0, code.len(), NodeKind::Assign, None, vec![typed, val]);
        let root = Node::with_children(0, code.len(), NodeKind::Block, None, vec![assign]);
        let mut checker = checker_for(&source, &root);
        checker.import_names.push("types".to_string());
        let errors = match checker.run() {
            Ok(_) => panic!("out-of-range `types.u8 = 300` must be rejected"),
            Err(errors) => errors,
        };
        assert!(
            errors.iter().any(|e| e.message.contains("value 300 out of range for u8")),
            "expected the bare-u8 range diagnostic, got {:?}",
            errors.iter().map(|e| e.message.clone()).collect::<Vec<_>>()
        );
    }

    /// Build `type <name> = <target>` declarations followed by
    /// `x: <ann> = <value>`. All text is ASCII, so byte offsets are also the
    /// char offsets used by `Source`.
    fn alias_bounds_program(aliases: &[(&str, &str)], ann: &str, value: i64) -> (Source, Node) {
        let mut code = String::new();
        for (name, target) in aliases {
            code.push_str(&format!("type {name} = {target}\n"));
        }
        let value_text = value.to_string();
        code.push_str(&format!("x: {ann} = {value_text}\n"));

        let mut children = Vec::new();
        let mut cursor = 0usize;
        for (name, target) in aliases {
            let name_start = cursor + "type ".len();
            let target_start = name_start + name.len() + " = ".len();
            let name_node = Node::new(name_start, name.len(), NodeKind::Identifier);
            let target_node = Node::new(target_start, target.len(), NodeKind::Identifier)
                .with_value(Const::Str((*target).to_string()));
            children.push(Node::with_children(
                cursor,
                "type ".len() + name.len() + " = ".len() + target.len(),
                NodeKind::TypeAlias,
                None,
                vec![name_node, target_node],
            ));
            cursor += format!("type {name} = {target}\n").len();
        }
        let x_start = cursor;
        let ann_start = x_start + "x: ".len();
        let value_start = ann_start + ann.len() + " = ".len();
        let typed = Node::with_children(
            x_start,
            "x: ".len() + ann.len(),
            NodeKind::Typed,
            None,
            vec![
                Node::new(x_start, 1, NodeKind::Identifier),
                Node::new(ann_start, ann.len(), NodeKind::Identifier),
            ],
        );
        let val = Node::new(value_start, value_text.len(), NodeKind::Integer)
            .with_value(Const::Int(value));
        children.push(Node::with_children(
            x_start,
            code.len() - x_start,
            NodeKind::Assign,
            None,
            vec![typed, val],
        ));
        let root = Node::with_children(0, code.len(), NodeKind::Block, None, children);
        (Source::new("alias.un", &code), root)
    }

    fn alias_range_errors(aliases: &[(&str, &str)], ann: &str, value: i64, import_types: bool) -> Vec<LangError> {
        let (source, root) = alias_bounds_program(aliases, ann, value);
        let mut checker = checker_for(&source, &root);
        if import_types {
            checker.import_names.push("types".to_string());
        }
        match checker.run() {
            Ok(_) => Vec::new(),
            Err(errors) => errors,
        }
    }

    fn messages(errors: &[LangError]) -> Vec<String> {
        errors.iter().map(|e| e.message.clone()).collect()
    }

    #[test]
    fn alias_to_i32_applies_i32_bounds() {
        let errors = alias_range_errors(&[("MyI32", "types.i32")], "MyI32", 3_000_000_000, true);
        assert!(
            errors.iter().any(|e| e.message.contains("out of range for i32 (-2147483648..=2147483647)")),
            "expected i32 bounds through the alias, got {:?}",
            messages(&errors)
        );
        // -1 and the top edge are valid i32 values; the alias must not invent u32 bounds.
        assert!(alias_range_errors(&[("MyI32", "types.i32")], "MyI32", -1, true).is_empty());
        assert!(alias_range_errors(&[("MyI32", "types.i32")], "MyI32", i32::MAX as i64, true).is_empty());
    }

    #[test]
    fn alias_to_u32_applies_u32_bounds() {
        let errors = alias_range_errors(&[("Small", "types.u32")], "Small", -1, true);
        assert!(
            errors.iter().any(|e| e.message.contains("out of range for u32 (0..=4294967295)")),
            "expected u32 bounds through the alias, got {:?}",
            messages(&errors)
        );
        // 3000000000 is a valid u32 and must stay accepted.
        assert!(alias_range_errors(&[("Small", "types.u32")], "Small", 3_000_000_000, true).is_empty());
    }

    #[test]
    fn alias_shadowing_builtin_name_uses_target_bounds() {
        // The alias name wins over the built-in spelling: `type u32 = types.i32`
        // must inherit i32 bounds, not u32's 0..=4294967295.
        assert!(alias_range_errors(&[("u32", "types.i32")], "u32", -1, true).is_empty());
        let errors = alias_range_errors(&[("u32", "types.i32")], "u32", 3_000_000_000, true);
        assert!(
            errors.iter().any(|e| e.message.contains("out of range for i32")),
            "alias target i32 must win over the name u32, got {:?}",
            messages(&errors)
        );
    }

    #[test]
    fn qualified_annotation_keeps_its_own_bounds_under_a_shadowing_alias() {
        // `type u32 = ...` only shadows the bare spelling. The fully qualified
        // `types.u32` annotation keeps the original fixed_width_bounds path.
        assert!(alias_range_errors(&[("u32", "types.i32")], "types.u32", -1, true)
            .iter()
            .any(|e| e.message.contains("out of range for u32")));
        assert!(alias_range_errors(&[("u32", "types.i32")], "types.u32", 3_000_000_000, true).is_empty());
    }

    #[test]
    fn chained_alias_applies_terminal_bounds() {
        let aliases = [("MyU32", "types.u32"), ("Chain", "MyU32")];
        let errors = alias_range_errors(&aliases, "Chain", -1, true);
        assert!(
            errors.iter().any(|e| e.message.contains("out of range for u32")),
            "a multi-hop alias must reach the fixed-width target, got {:?}",
            messages(&errors)
        );
    }

    #[test]
    fn non_fixed_width_alias_has_no_range_check() {
        assert!(alias_range_errors(&[("Foo", "int")], "Foo", 3_000_000_000, true).is_empty());
        assert!(alias_range_errors(&[("Foo", "types.f64")], "Foo", -1, true).is_empty());
    }

    #[test]
    fn bare_and_qualified_alias_targets_share_bounds() {
        let bare = alias_range_errors(&[("Alias", "i32")], "Alias", 3_000_000_000, true);
        let qualified = alias_range_errors(&[("Alias", "types.i32")], "Alias", 3_000_000_000, true);
        assert_eq!(messages(&bare), messages(&qualified));
        assert!(bare.iter().any(|e| e.message.contains("out of range for i32")));
    }

    #[test]
    fn qualified_alias_target_without_import_keeps_unknown_diagnostic() {
        let errors = alias_range_errors(&[("Alias", "types.i32")], "Alias", 3_000_000_000, false);
        assert!(
            errors.iter().any(|e| e.message.contains("unknown type 'i32'")),
            "missing `use types` must still diagnose the unknown type, got {:?}",
            messages(&errors)
        );
    }

    #[test]
    fn cyclic_alias_bounds_resolution_terminates() {
        let source = Source::new("cycle.un", "  ");
        let root = Node::new(0, 0, NodeKind::Block);
        let mut checker = checker_for(&source, &root);
        checker.alias_text.insert("A".into(), "B".into());
        checker.alias_text.insert("B".into(), "A".into());
        assert_eq!(checker.fixed_width_bounds_resolved("A"), None);

        checker.alias_text.insert("Self".into(), "Self".into());
        assert_eq!(checker.fixed_width_bounds_resolved("Self"), None);

        for i in 0..MAX_ALIAS_DEPTH + 2 {
            checker.alias_text.insert(format!("N{i}"), format!("N{}", i + 1));
        }
        assert_eq!(checker.fixed_width_bounds_resolved("N0"), None);
    }

    #[test]
    fn qualified_fixed_width_in_fully_typed_mode_matches_bare() {
        let strict = || CheckOptions { forbid_dynamic: true };
        for (bare, qualified, expected) in [
            ("u32", "types.u32", Ty::Int),
            ("i64", "types.i64", Ty::Int),
            ("f32", "types.f32", Ty::Float),
        ] {
            for text in [bare, qualified] {
                let source = Source::new("qualified.un", text);
                let node = Node::new(0, text.len(), NodeKind::Identifier)
                    .with_value(Const::Str(text.to_string()));
                let root = Node::new(0, 0, NodeKind::Block);
                let mut checker = Checker::new(&source, &root, strict());
                checker.import_names.push("types".to_string());
                let ty = checker.parse_annotation_node(&node);
                assert_eq!(ty, expected, "fully typed annotation: {text}");
                assert!(checker.errors.is_empty(), "unexpected errors for {text}");
            }
        }

        // Unions stay rejected in `un build` for both spellings.
        for text in ["u32 | i64", "types.u32 | types.i64"] {
            let source = Source::new("qualified.un", text);
            let node = Node::new(0, text.len(), NodeKind::Identifier)
                .with_value(Const::Str(text.to_string()));
            let root = Node::new(0, 0, NodeKind::Block);
            let mut checker = Checker::new(&source, &root, strict());
            checker.import_names.push("types".to_string());
            checker.parse_annotation_node(&node);
            assert!(
                checker.errors.iter().any(|e| e.message.contains("union type is not allowed in un build")),
                "expected the fully-typed union rejection for {text}"
            );
        }
    }

    #[test]
    fn qualified_fixed_width_from_source_span() {
        // Without a Const::Str, the resolver must still read the qualifier from
        // the real source span (a plain source-level type annotation).
        let text = "types.i64";
        let source = Source::new("qualified.un", text);
        let node = Node::new(0, text.len(), NodeKind::Identifier);
        let root = Node::new(0, 0, NodeKind::Block);
        let mut checker = checker_for(&source, &root);
        checker.import_names.push("types".to_string());
        let ty = checker.parse_annotation_node(&node);
        assert_eq!(ty, Ty::Int);
        assert!(checker.errors.is_empty());
    }

    fn checked_source(text: &str) -> Result<CheckedProgram, Vec<LangError>> {
        let mut source = Source::new("const.un", text);
        let tokens = crate::lexer::lex(&mut source).expect("lex");
        let source = Rc::new(source);
        let root = crate::parser::parse(tokens, source.clone()).expect("parse");
        check_program(&source, &root)
    }

    /// Parse, typecheck and lower to core TIR. Both stages must succeed: these
    /// regressions were typeck-clean but rejected by the TIR gate.
    fn checked_and_lowered(
        text: &str,
    ) -> Result<(CheckedProgram, crate::tir::TirProgram), String> {
        let mut source = Source::new("core_regression.un", text);
        let tokens = crate::lexer::lex(&mut source).expect("lex");
        let source = Rc::new(source);
        let root = crate::parser::parse(tokens, source.clone()).expect("parse");
        let checked = check_program(&source, &root).map_err(|errors| format!("{errors:?}"))?;
        let lowered = crate::tir::TirProgram::lower(&source, &root, &checked, &[])
            .map_err(|error| error.to_string())?;
        Ok((checked, lowered))
    }

    #[test]
    fn loop_local_annotated_empty_list_reaches_tir() {
        let (checked, lowered) = checked_and_lowered(
            "fn f() -> int\n    total = 0\n    for i in 0..3\n        row: list[int] = []\n        row.add(i)\n        total += row[0]\n    -> total\n",
        )
        .expect("for-local `row: list[int] = []` must lower into core TIR");
        let f = checked.functions.iter().find(|f| f.sig.name == "f").expect("f");
        assert_eq!(
            f.local_types.get("row"),
            Some(&Ty::List(Rc::new(Ty::Int))),
            "the loop-local annotation must survive into FnCheck.local_types"
        );
        assert!(lowered.functions.iter().any(|f| f.name == "f"));
    }

    #[test]
    fn while_local_annotated_empty_list_reaches_tir() {
        let (checked, lowered) = checked_and_lowered(
            "fn f() -> int\n    i = 0\n    total = 0\n    while i < 3\n        row: list[int] = []\n        row.add(i)\n        total += row[0]\n        i += 1\n    -> total\n",
        )
        .expect("while-local `row: list[int] = []` must lower into core TIR");
        let f = checked.functions.iter().find(|f| f.sig.name == "f").expect("f");
        assert_eq!(f.local_types.get("row"), Some(&Ty::List(Rc::new(Ty::Int))));
        assert!(lowered.functions.iter().any(|f| f.name == "f"));
    }

    #[test]
    fn derived_class_keeps_inherited_annotated_field() {
        let (checked, lowered) = checked_and_lowered(
            "class Animal\n    name: str\n    fn __init__(name: str)\n        self.name = name\n\
             class Dog: Animal\n    fn __init__(name: str)\n        self.name = name\n",
        )
        .expect("derived __init__ writing an inherited annotated field must lower");
        let dog = checked.classes.get("Dog").expect("Dog");
        assert_eq!(dog.fields.get("name"), Some(&Ty::Str));
        let dog_id = lowered.class_names.iter().position(|n| n == "Dog").expect("Dog in TIR");
        assert_eq!(
            lowered.class_fields[dog_id].get("name"),
            Some(&Ty::Str),
            "TIR must carry the base field's annotated type"
        );
    }

    #[test]
    fn self_assignment_refines_unknown_class_field() {
        let (checked, lowered) = checked_and_lowered(
            "class Box\n    fn __init__(value: str)\n        self.value = value\n",
        )
        .expect("a self-assignment must refine an unannotated field for core TIR");
        let box_info = checked.classes.get("Box").expect("Box");
        assert_eq!(box_info.fields.get("value"), Some(&Ty::Str));
        assert!(lowered.class_names.iter().any(|n| n == "Box"));
    }

    #[test]
    fn const_generic_explicit_and_inferred_values() {
        let checked = checked_source(
            "fn repeat[N: const int]() -> int\n    -> N\n\
             fn bump[N: const int](x: N) -> int\n    -> x + N\n\
             repeat[3]()\n\
             bump(7)\n",
        )
        .expect("const generics should typecheck");
        assert_eq!(checked.const_generics.len(), 2);
        let explicit = checked
            .call_instances
            .values()
            .find(|inst| inst.callee == "repeat")
            .expect("explicit call instance");
        assert_eq!(explicit.const_args, vec![Some(3)]);
        let inferred = checked
            .call_instances
            .values()
            .find(|inst| inst.callee == "bump")
            .expect("inferred call instance");
        assert_eq!(inferred.const_args, vec![Some(7)]);
    }

    #[test]
    fn const_generic_rejects_non_int_bounds_and_non_literal_arguments() {
        let bound = checked_source(
            "fn bad[N: const float]() -> int\n    -> 1\n\
             bad[2]()\n",
        )
        .err()
        .expect("const float must be rejected");
        assert!(bound
            .iter()
            .any(|e| e.message.contains("const type parameter 'N' must be bounded by 'int'")));

        let argument = checked_source(
            "fn repeat[N: const int]() -> int\n    -> N\n\
             x = 3\n\
             repeat[x]()\n",
        )
        .err()
        .expect("a non-literal const argument must be rejected");
        assert!(argument
            .iter()
            .any(|e| e.message.contains("const argument for 'N' must be an integer literal")));
    }

    #[test]
    fn re_find_all_ret_type_is_a_list_of_strings() {
        assert_eq!(
            native_module_ret_type("re", "find_all"),
            Some(Ty::list(Ty::Str))
        );
        // Regression guards for neighbouring `re` entries.
        assert_eq!(native_module_ret_type("re", "test"), Some(Ty::Bool));
        assert_eq!(native_module_ret_type("re", "escape"), Some(Ty::Str));
    }

    #[test]
    fn str_and_set_core_member_signatures_are_declared() {
        let (params, _, required, ret) = str_member_sig("split").expect("str.split");
        assert_eq!(params, vec![Ty::Str]);
        assert_eq!(required, 1);
        assert_eq!(ret, Ty::list(Ty::Str));
        assert_eq!(str_member_sig("to_upper").map(|sig| sig.3), Some(Ty::Str));
        let (params, _, required, ret) =
            set_member_sig(&Ty::Int, "contains").expect("set.contains");
        assert_eq!(params, vec![Ty::Int]);
        assert_eq!(required, 1);
        assert_eq!(ret, Ty::Bool);
        assert_eq!(set_member_sig(&Ty::Int, "add").map(|sig| sig.3), Some(Ty::None_));
    }
}
