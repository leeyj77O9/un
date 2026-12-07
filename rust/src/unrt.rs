
use std::process;
use std::sync::atomic::AtomicPtr;

use crate::bytecode::unbc;
use crate::native;
use crate::runtime::world;
use crate::source::Source;
use crate::vm::{err_header, err_message, panic_display, Outcome, VM};


use std::sync::atomic::{AtomicU8, Ordering};

static PENDING_ERROR: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
static PENDING_TAG: AtomicU8 = AtomicU8::new(0);
#[no_mangle]
pub extern "C" fn unrt_write_error(err: u64) -> u64 {
    let _ = store_pending(err);
    0}

fn store_pending(err: u64) {
    if let Some(prev) = take_pending_inner() {
        drop(prev);
    }
    PENDING_ERROR.store(err as *mut u8, Ordering::Relaxed);
    PENDING_TAG.store(1, Ordering::Release);
}

fn take_pending_inner() -> Option<crate::runtime::obj::Obj> {
    if PENDING_TAG.swap(0, Ordering::Acquire) != 1 {
        return None;
    }
    let ptr = PENDING_ERROR.swap(std::ptr::null_mut(), Ordering::Relaxed);
    if ptr.is_null() {
        return None;
    }
    let raw = ptr as *const std::cell::RefCell<crate::runtime::obj::ObjData>;
    unsafe { Some(std::rc::Rc::from_raw(raw)) }
}

#[no_mangle]
pub extern "C" fn unrt_is_pending() -> u64 {
    if PENDING_TAG.load(Ordering::Acquire) == 1 {
        PENDING_ERROR.load(Ordering::Relaxed) as u64
    } else {
        0
    }
}

#[no_mangle]
pub extern "C" fn unrt_make_int_div_zero() -> u64 {
    to_raw(crate::runtime::obj::err("int division by zero"))
}

#[no_mangle]
pub extern "C" fn unrt_make_math_expected_pos() -> u64 {
    to_raw(crate::runtime::obj::err("expected value greater than 0"))
}

#[no_mangle]
pub extern "C" fn unrt_make_math_sqrt_neg() -> u64 {
    to_raw(crate::runtime::obj::err("cannot compute sqrt of a negative number"))
}

#[no_mangle]
pub extern "C" fn unrt_make_mod_zero_panic() -> u64 {
    to_raw(crate::runtime::obj::divide_by_zero())
}

#[no_mangle]
pub extern "C" fn unrt_take_error() -> u64 {
    match take_pending_inner() {
        Some(o) => to_raw(o),
        None => 0,
    }
}

#[no_mangle]
pub extern "C" fn unrt_dump_uncaught() -> ! {
    let err = take_pending_inner();
    let mut message = String::from("<no pending error>");
    if let Some(err) = err {
        let payload = crate::runtime::obj::payload_ref(&err);
        match &*payload {
            crate::runtime::obj::Payload::Error { header, message: m } => {
                if header == "error" || header == "Error" {
                    message = format!("error: {m}");
                } else {
                    message = format!("error: {header}: {m}");
                }
            }
            crate::runtime::obj::Payload::Panic { name, message: m } => {
                message = format!("{name}: {m}");
            }
            other => {
                message = format!("error: {other:?}");
            }
        }
    }
    println!("{message}");
    std::io::Write::flush(&mut std::io::stdout()).ok();
    process::exit(1);
}

#[no_mangle]
pub extern "C" fn unrt_class_new(
    name_ptr: *const u8,
    name_len: usize,
    args: *const u64,
    argc: usize,
) -> u64 {
    if name_ptr.is_null() {
        return to_raw(crate::runtime::obj::err("unrt_class_new: null class name"));
    }
    let name_bytes = unsafe { std::slice::from_raw_parts(name_ptr, name_len) };
    let Ok(name) = std::str::from_utf8(name_bytes) else {
        return to_raw(crate::runtime::obj::err("unrt_class_new: class name is not utf-8"));
    };
    let values: Vec<crate::runtime::obj::Obj> = (0..argc)
        .map(|i| {
            borrow_obj(unsafe { *args.add(i) }).unwrap_or_else(crate::runtime::obj::none)
        })
        .collect();
    let Some(class) = crate::runtime::world::get_class(name) else {
        // TIR lowers `Enum.variant(payload)` to `ClassNew { name: "Enum",
        // args: [Str(variant), BoxObj(payload)] }` so plain builds and VM
        // builds share one layout (NRT registers the synthetic class). In the
        // VM the enum value must be a real `collections::variant` object.
        let variant = values.first().and_then(|v| match crate::runtime::obj::payload(v) {
            crate::runtime::obj::Payload::Str(s) => Some(s.to_string()),
            _ => None,
        });
        let Some(variant) = variant else {
            return to_raw(crate::runtime::obj::err(format!(
                "class '{name}' not registered"
            )));
        };
        let payload = values.get(1).cloned().unwrap_or_else(crate::runtime::obj::none);
        return to_raw(crate::runtime::collections::variant(name, &variant, 0, payload));
    };
    let instance = crate::runtime::obj::clone_obj(&class);
    to_raw(crate::runtime::obj::init(&instance, &values))
}

#[no_mangle]
pub extern "C" fn unrt_method_call(
    obj: u64,
    name_ptr: *const u8,
    name_len: usize,
    args: *const u64,
    argc: usize,
) -> u64 {
    if name_ptr.is_null() {
        return to_raw(crate::runtime::obj::err("unrt_method_call: null member name"));
    }
    let Some(o) = borrow_obj(obj) else {
        return to_raw(crate::runtime::obj::err("unrt_method_call: null receiver"));
    };
    let name_bytes = unsafe { std::slice::from_raw_parts(name_ptr, name_len) };
    let Ok(name) = std::str::from_utf8(name_bytes) else {
        return to_raw(crate::runtime::obj::err("unrt_method_call: member name is not utf-8"));
    };
    let member = crate::runtime::obj::get_attr(&o, name);
    let values: Vec<crate::runtime::obj::Obj> = (0..argc)
        .map(|i| {
            borrow_obj(unsafe { *args.add(i) }).unwrap_or_else(crate::runtime::obj::none)
        })
        .collect();
    to_raw(crate::runtime::obj::call_args(
        &member,
        &crate::runtime::function::Args::positional(values),
    ))
}

#[no_mangle]
pub extern "C" fn unrt_bool_from_obj(o: u64) -> i64 {
    let Some(o) = borrow_obj(o) else {
        return 0;
    };
    match crate::runtime::obj::payload(&o) {
        crate::runtime::obj::Payload::Bool(b) => b as i64,
        _ => 0,
    }
}

#[no_mangle]
pub extern "C" fn unrt_register_classes(bytes: *const u8, len: usize) -> i32 {
    if bytes.is_null() || len == 0 {
        return 0;
    }
    let slice = unsafe { std::slice::from_raw_parts(bytes, len) };
    let program = match crate::bytecode::unbc::read(slice) {
        Ok(program) => program,
        Err(message) => {
            eprintln!("unrt_register_classes: {message}");
            return 1;
        }
    };
    let entry = program
        .protos
        .iter()
        .position(|p| program.names[p.name] == "<classes_init>");
    let Some(entry) = entry else {
        return 0;
    };
    let source = crate::source::Source::new(
        program.source_path.clone(),
        program.source.clone().unwrap_or_default().as_str(),
    );
    let flow = match crate::vm::VM::run_proto(std::rc::Rc::new(program), std::rc::Rc::new(source), entry) {
        Ok(outcome) => outcome,
        Err(message) => {
            eprintln!("un: class initialization failed: {message}");
            return 1;
        }
    };
    match flow {
        crate::vm::Outcome::Value(_) | crate::vm::Outcome::Return(..) => 0,
        crate::vm::Outcome::Error(e) => {
            eprintln!("un: class initialization failed: {}", e.message);
            1
        }
        crate::vm::Outcome::Propagate(obj, _, _) => {
            eprintln!(
                "un: class initialization failed: {}",
                crate::runtime::obj::display(&obj)
            );
            1
        }
        crate::vm::Outcome::Panic(obj) => {
            eprintln!(
                "un: class initialization failed: {}",
                crate::vm::panic_display(&obj)
            );
            1
        }
        crate::vm::Outcome::Break(_, _) => {
            eprintln!("un: class initialization failed: 'break' outside loop");
            1
        }
        crate::vm::Outcome::Skip(_, _) => {
            eprintln!("un: class initialization failed: 'skip' outside loop");
            1
        }
    }
}

#[no_mangle]
pub extern "C" fn unvm_run_embedded(bytes: *const u8, len: usize) -> i32 {
    if bytes.is_null() || len == 0 {
        return 1;
    }
    let data = unsafe { std::slice::from_raw_parts(bytes, len) }.to_vec();
    let program = match unbc::read(&data) {
        Ok(program) => program,
        Err(message) => {
            eprintln!("unvm_run_embedded: {message}");
            return 1;
        }
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    native::init(cwd.to_str().unwrap_or("."));

    let text = program.source.clone().unwrap_or_default();
    let source = std::rc::Rc::new(Source::new(&program.source_path, &text));
    let mut vm = match VM::new(std::rc::Rc::new(program), source.clone()) {
        Ok(vm) => vm,
        Err(message) => {
            eprintln!("unvm_run_embedded: vm: {message}");
            return 1;
        }
    };
    let code = match vm.run() {
        Outcome::Value(_) => {
            world::flush_stdout();
            0
        }
        Outcome::Error(e) => {
            world::flush_stdout();
            let root = Some((
                e.source.clone().unwrap_or_else(|| source.clone()),
                e.start,
            ));
            if let Some(trace) = crate::runtime::context::trace_string(&vm.ctx, root.as_ref().map(|(s, st)| (s.as_ref(), *st))) {
                print!("{trace}");
            }
            print!("{}\n", e.display(&source));
            1
        }
        Outcome::Propagate(_, _, _) | Outcome::Return(_, _, _) | Outcome::Break(_, _) | Outcome::Skip(_, _) => {
            world::flush_stdout();
            print!("unvm_run_embedded: uncaught error\n");
            let _ = err_header;
            let _ = err_message;
            1
        }
        Outcome::Panic(o) => {
            world::flush_stdout();
            print!("{}\n", panic_display(&o));
            1
        }
    };
    // An embed host may call this entry point repeatedly in one process. The
    // vendored Cranelift backend leaks JIT code memory on Drop, so free it at
    // the run boundary just like the CLI (main.rs) and playground do.
    // Flush above guarantees no in-flight JIT frame remains here.
    crate::jit_cache::clear();
    code
}

#[no_mangle]
pub extern "C" fn unvm_run_file(path_ptr: *const u8, path_len: usize) -> i32 {
    if path_ptr.is_null() || path_len == 0 {
        return 1;
    }
    let path = unsafe { std::slice::from_raw_parts(path_ptr, path_len) };
    let Ok(path) = std::str::from_utf8(path) else {
        return 1;
    };
    let Ok(bytes) = std::fs::read(path) else {
        return 1;
    };
    unvm_run_embedded(bytes.as_ptr(), bytes.len())
}

#[no_mangle]
pub extern "C" fn unrt_list_new() -> u64 {
    to_raw(crate::runtime::collections::list(Vec::new()))
}

#[no_mangle]
pub extern "C" fn unrt_list_push(list: u64, item: u64) -> u64 {
    let Some(list) = borrow_obj(list) else {
        return to_raw(crate::runtime::obj::err("unrt: list argument is not a list"));
    };
    let Some(item) = borrow_obj(item) else {
        return to_raw(crate::runtime::obj::err("unrt: item is not an object"));
    };
    match crate::runtime::obj::payload(&list) {
        crate::runtime::obj::Payload::List(vec) => {
            vec.borrow_mut().push(item);
            to_raw(list)
        }
        _ => to_raw(crate::runtime::obj::err("unrt: push target is not a list")),
    }
}

#[no_mangle]
pub extern "C" fn unrt_list_pop(list: u64) -> u64 {
    let Some(list) = borrow_obj(list) else {
        return to_raw(crate::runtime::obj::err("unrt: list argument is not a list"));
    };
    match crate::runtime::obj::payload(&list) {
        crate::runtime::obj::Payload::List(vec) => {
            match vec.borrow_mut().pop() {
                Some(v) => to_raw(v),
                None => to_raw(crate::runtime::obj::err("list index out of range")),
            }
        }
        _ => to_raw(crate::runtime::obj::err("unrt: pop target is not a list")),
    }
}

#[no_mangle]
pub extern "C" fn unrt_list_pop_at(list: u64, idx: i64) -> u64 {
    let Some(list) = borrow_obj(list) else {
        return to_raw(crate::runtime::obj::err("unrt: list argument is not a list"));
    };
    match crate::runtime::obj::payload(&list) {
        crate::runtime::obj::Payload::List(vec) => {
            let count = vec.borrow().len() as i64;
            let mut i = idx;
            if i < 0 {
                i = i.saturating_add(count);
            }
            if i < 0 || i >= count {
                return to_raw(crate::runtime::obj::err("list index out of range"));
            }
            let value = vec.borrow_mut().remove(i as usize);
            to_raw(value)
        }
        _ => to_raw(crate::runtime::obj::err("unrt: pop target is not a list")),
    }
}

#[no_mangle]
pub extern "C" fn unrt_list_sort(list: u64) -> u64 {
    let Some(list) = borrow_obj(list) else {
        return to_raw(crate::runtime::obj::err("unrt: list argument is not a list"));
    };
    match crate::runtime::obj::payload(&list) {
        crate::runtime::obj::Payload::List(vec) => {
            let mut items = vec.borrow().clone();
            items.sort_by(|a, b| match crate::runtime::obj::compare_to(a, b) {
                Ok(order) => order.cmp(&0),
                Err(_) => std::cmp::Ordering::Equal,
            });
            *vec.borrow_mut() = items;
            to_raw(crate::runtime::obj::none())
        }
        _ => to_raw(crate::runtime::obj::err("unrt: sort target is not a list")),
    }
}

#[no_mangle]
pub extern "C" fn unrt_list_reverse(list: u64) -> u64 {
    let Some(list) = borrow_obj(list) else {
        return to_raw(crate::runtime::obj::err("unrt: list argument is not a list"));
    };
    match crate::runtime::obj::payload(&list) {
        crate::runtime::obj::Payload::List(vec) => {
            vec.borrow_mut().reverse();
            to_raw(crate::runtime::obj::none())
        }
        _ => to_raw(crate::runtime::obj::err("unrt: reverse target is not a list")),
    }
}

#[no_mangle]
pub extern "C" fn unrt_list_insert(list: u64, item: u64, idx: i64) -> u64 {
    let Some(list) = borrow_obj(list) else {
        return to_raw(crate::runtime::obj::err("unrt: list argument is not a list"));
    };
    let Some(item) = borrow_obj(item) else {
        return to_raw(crate::runtime::obj::err("unrt: item is not an object"));
    };
    match crate::runtime::obj::payload(&list) {
        crate::runtime::obj::Payload::List(vec) => {
            let mut items = vec.borrow_mut();
            let base = idx.max(0).min(items.len() as i64) as usize;
            items.insert(base, item);
            to_raw(crate::runtime::obj::none())
        }
        _ => to_raw(crate::runtime::obj::err("unrt: insert target is not a list")),
    }
}

#[no_mangle]
pub extern "C" fn unrt_list_index_of(list: u64, item: u64) -> i64 {
    let Some(list) = borrow_obj(list) else {
        return -1;
    };
    let Some(item) = borrow_obj(item) else {
        return -1;
    };
    match crate::runtime::obj::payload(&list) {
        crate::runtime::obj::Payload::List(vec) => {
            for (i, entry) in vec.borrow().iter().enumerate() {
                if crate::runtime::obj::key_eq(entry, &item) {
                    return i as i64;
                }
            }
            -1
        }
        _ => -1,
    }
}

#[no_mangle]
pub extern "C" fn unrt_list_contains(list: u64, item: u64) -> i64 {
    (unrt_list_index_of(list, item) >= 0) as i64
}

#[no_mangle]
pub extern "C" fn unrt_list_len(list: u64) -> i64 {
    let Some(list) = borrow_obj(list) else {
        return -1;
    };
    match crate::runtime::obj::payload(&list) {
        crate::runtime::obj::Payload::List(vec) => vec.borrow().len() as i64,
        _ => -1,
    }
}

#[no_mangle]
pub extern "C" fn unrt_list_get(list: u64, idx: i64) -> u64 {
    let Some(list) = borrow_obj(list) else {
        return to_raw(crate::runtime::obj::err("unrt: list argument is not a list"));
    };
    match crate::runtime::obj::payload(&list) {
        crate::runtime::obj::Payload::List(vec) => {
            let i = if idx < 0 {
                vec.borrow().len() as i64 + idx
            } else {
                idx
            };
            if i < 0 || i >= vec.borrow().len() as i64 {
                return to_raw(crate::runtime::obj::err("index out of range"));
            }
            to_raw(vec.borrow()[i as usize].clone())
        }
        _ => to_raw(crate::runtime::obj::err("unrt: get target is not a list")),
    }
}

/// ARC-00: sequence probes for native (no-VM) nested pattern matching.
/// `unrt_match_seq_len` mirrors `obj::unpack_items`: both lists and tuples are
/// sequences, everything else reports -1. `unrt_match_seq_get` returns a boxed
/// element handle, or 0 (never a valid handle) for a wrong type or bad index;
/// failure is a non-match, not a native error.
#[no_mangle]
pub extern "C" fn unrt_match_seq_len(value: u64) -> i64 {
    let Some(value) = borrow_obj(value) else {
        return -1;
    };
    match crate::runtime::obj::payload(&value) {
        crate::runtime::obj::Payload::List(items) => items.borrow().len() as i64,
        crate::runtime::obj::Payload::Tup(items, _) => items.len() as i64,
        _ => -1,
    }
}

#[no_mangle]
pub extern "C" fn unrt_match_seq_get(value: u64, idx: i64) -> u64 {
    let Some(value) = borrow_obj(value) else {
        return 0;
    };
    let items: Vec<crate::runtime::obj::Obj> = match crate::runtime::obj::payload(&value) {
        crate::runtime::obj::Payload::List(items) => items.borrow().clone(),
        crate::runtime::obj::Payload::Tup(items, _) => items.to_vec(),
        _ => return 0,
    };
    let i = if idx < 0 { items.len() as i64 + idx } else { idx };
    if i < 0 || i >= items.len() as i64 {
        return 0;
    }
    to_raw(items[i as usize].clone())
}

/// ABI name of a value (exact match, no inheritance): mirrors the VM's
/// `obj::type_name` — used by class/variant patterns (`Pattern::Class`/
/// `Pattern::Variant`), which the VM also matches by exact type name.
#[no_mangle]
pub extern "C" fn unrt_obj_type_name(value: u64, name_ptr: *const u8, name_len: usize) -> i64 {
    let Some(value) = borrow_obj(value) else {
        return 0;
    };
    if name_ptr.is_null() {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(name_ptr, name_len) };
    let Ok(name) = std::str::from_utf8(bytes) else {
        return 0;
    };
    (crate::runtime::obj::type_name(&value).as_ref() == name) as i64
}

/// Member lookup by position in `all_names`: mirrors the VM's
/// `Pattern::Fields` lookup (`collections::all_names(o).get(index)` +
/// `obj::get_attr`); 0 when the value has no such member.
#[no_mangle]
pub extern "C" fn unrt_obj_field_at(obj: u64, index: i64) -> u64 {
    let Some(o) = borrow_obj(obj) else {
        return 0;
    };
    if index < 0 {
        return 0;
    }
    let names = crate::runtime::collections::all_names(&o);
    let Some(name) = names.get(index as usize) else {
        return 0;
    };
    match crate::runtime::obj::member(&o, name) {
        Some(m) => to_raw(m),
        None => 0,
    }
}

/// ARC-00: runtime `is` test for bare type-name patterns. Uses the same
/// `Types::accepts` path as the VM's `is_obj`, so inheritance and a custom
/// `__is__` follow the interpreter when this bridge is linked into an embed
/// executable. Plain builds use the `libnrt.a` implementation instead.
#[no_mangle]
pub extern "C" fn unrt_type_is(value: u64, name_ptr: *const u8, name_len: usize) -> i64 {
    let Some(value) = borrow_obj(value) else {
        return 0;
    };
    if name_ptr.is_null() {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(name_ptr, name_len) };
    let Ok(name) = std::str::from_utf8(bytes) else {
        return 0;
    };
    if name == "any" || name == "obj" {
        return 1;
    }
    // User-defined `__is__` dispatch, mirroring the VM's `obj_is`
    // (`try_method(o, "__is__", ..)` path).
    if let Some(method) = crate::runtime::obj::member(&value, "__is__") {
        let rhs = crate::runtime::world::class_tobj(name);
        if let Some(result) = crate::runtime::obj::invoke(&method, &[rhs]) {
            return matches!(
                crate::runtime::obj::payload(&result),
                crate::runtime::obj::Payload::Bool(true)
            ) as i64;
        }
    }
    let rhs = crate::runtime::world::class_tobj(name);
    let crate::runtime::obj::Payload::TObj(t) = crate::runtime::obj::payload(&rhs) else {
        return 0;
    };
    let types = crate::runtime::obj::types_of(&value);
    if t.accepts(&types) { 1 } else { 0 }
}

#[no_mangle]
pub extern "C" fn unrt_list_from_ints(ptr: *const i64, len: i64) -> u64 {
    if ptr.is_null() || len < 0 {
        return to_raw(crate::runtime::obj::err("unrt: bad ints pointer"));
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
    let items: Vec<crate::runtime::obj::Obj> = slice
        .iter()
        .map(|&v| crate::runtime::obj::int(v))
        .collect();
    to_raw(crate::runtime::collections::list(items))
}

#[no_mangle]
pub extern "C" fn unrt_list_from_floats(ptr: *const f64, len: i64) -> u64 {
    if ptr.is_null() || len < 0 {
        return to_raw(crate::runtime::obj::err("unrt: bad floats pointer"));
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
    let items: Vec<crate::runtime::obj::Obj> = slice
        .iter()
        .map(|&v| crate::runtime::obj::float(v))
        .collect();
    to_raw(crate::runtime::collections::list(items))
}

#[no_mangle]
pub extern "C" fn unrt_list_from_elems(ptr: *const u64, len: i64) -> u64 {
    if ptr.is_null() || len < 0 {
        return to_raw(crate::runtime::obj::err("unrt_list_from_elems: bad pointer"));
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
    let items: Vec<crate::runtime::obj::Obj> = slice.iter().map(|&o| borrow_obj(o).unwrap_or_else(crate::runtime::obj::none)).collect();
    to_raw(crate::runtime::collections::list(items))
}

#[no_mangle]
pub extern "C" fn unrt_list_repeat_int(value: i64, len: i64) -> u64 {
    if len < 0 {
        return to_raw(crate::runtime::obj::err("expected all items in 'size' list to be non-negative integers"));
    }
    let items: Vec<crate::runtime::obj::Obj> =
        (0..len).map(|_| crate::runtime::obj::int(value)).collect();
    to_raw(crate::runtime::collections::list(items))
}

#[no_mangle]
pub extern "C" fn unrt_list_repeat_float(value: f64, len: i64) -> u64 {
    if len < 0 {
        return to_raw(crate::runtime::obj::err("expected all items in 'size' list to be non-negative integers"));
    }
    let items: Vec<crate::runtime::obj::Obj> =
        (0..len).map(|_| crate::runtime::obj::float(value)).collect();
    to_raw(crate::runtime::collections::list(items))
}

#[no_mangle]
pub extern "C" fn unrt_int_from_obj(o: u64) -> i64 {
    let Some(o) = borrow_obj(o) else {
        return 0;
    };
    match crate::runtime::obj::payload(&o) {
        crate::runtime::obj::Payload::Int(v) => v,
        _ => 0,
    }
}

#[no_mangle]
pub extern "C" fn unrt_float_from_obj(o: u64) -> f64 {
    let Some(o) = borrow_obj(o) else {
        return f64::NAN;
    };
    match crate::runtime::obj::payload(&o) {
        crate::runtime::obj::Payload::Float(v) => v,
        _ => f64::NAN,
    }
}

#[no_mangle]
pub extern "C" fn unrt_get_class(ptr: *const u8, len: usize) -> u64 {
    if ptr.is_null() {
        return to_raw(crate::runtime::obj::err("unrt: get_class called with a null name"));
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    let Ok(name) = std::str::from_utf8(slice) else {
        return to_raw(crate::runtime::obj::err("unrt: get_class called with a non-UTF-8 name"));
    };
    match crate::runtime::world::get_class(&name) {
        Some(_) => to_raw(crate::runtime::world::class_tobj(&name)),
        None => to_raw(crate::runtime::obj::err(format!("class '{name}' not found"))),
    }
}

#[no_mangle]
pub extern "C" fn unrt_member_get(obj: u64, name_ptr: *const u8, name_len: usize) -> u64 {
    let Some(obj) = borrow_obj(obj) else {
        return to_raw(crate::runtime::obj::err("unrt: member access on a null object"));
    };
    if name_ptr.is_null() {
        return to_raw(crate::runtime::obj::err("unrt: null member name"));
    }
    let slice = unsafe { std::slice::from_raw_parts(name_ptr, name_len) };
    let Ok(name) = std::str::from_utf8(slice) else {
        return to_raw(crate::runtime::obj::err("unrt: member access with a non-UTF-8 name"));
    };
    to_raw(crate::runtime::obj::get_attr(&obj, name))
}

#[no_mangle]
pub extern "C" fn unrt_member_set(obj: u64, name_ptr: *const u8, name_len: usize, value: u64) -> u64 {
    let Some(obj) = borrow_obj(obj) else {
        return to_raw(crate::runtime::obj::err("unrt: member access on a null object"));
    };
    let Some(value) = borrow_obj(value) else {
        return to_raw(crate::runtime::obj::err("unrt: member set with a null value"));
    };
    if name_ptr.is_null() {
        return to_raw(crate::runtime::obj::err("unrt: null member name"));
    }
    let slice = unsafe { std::slice::from_raw_parts(name_ptr, name_len) };
    let Ok(name) = std::str::from_utf8(slice) else {
        return to_raw(crate::runtime::obj::err("unrt: member set with a non-UTF-8 name"));
    };
    to_raw(crate::runtime::obj::set_attr(&obj, name, &value))
}

#[no_mangle]
pub extern "C" fn unrt_obj_eq(a: u64, b: u64) -> i64 {
    let Some(a) = borrow_obj(a) else {
        return 0;
    };
    let Some(b) = borrow_obj(b) else {
        return 0;
    };
    crate::runtime::obj::key_eq(&a, &b) as i64
}

#[no_mangle]
pub extern "C" fn unrt_len(o: u64) -> u64 {
    let Some(o) = borrow_obj(o) else {
        return to_raw(crate::runtime::obj::err("unrt: len() argument is not an object"));
    };
    to_raw(crate::runtime::obj::len(&o))
}

#[no_mangle]
pub extern "C" fn unrt_obj_is_err(o: u64) -> i64 {
    let Some(o) = borrow_obj(o) else {
        return 1;
    };
    let payload = crate::runtime::obj::payload_ref(&o);
    matches!(
        &*payload,
        crate::runtime::obj::Payload::Error { .. } | crate::runtime::obj::Payload::Panic { .. }
    ) as i64
}

#[no_mangle]
pub extern "C" fn unrt_dict_from_pairs(pairs: *const u64, len: i64) -> u64 {
    if pairs.is_null() || len < 0 {
        return to_raw(crate::runtime::obj::err("unrt: bad dict pairs pointer"));
    }
    let slice = unsafe { std::slice::from_raw_parts(pairs, (2 * len) as usize) };
    let mut entries = Vec::with_capacity(len as usize);
    for chunk in slice.chunks_exact(2) {
        let Some(key) = borrow_obj(chunk[0]) else {
            return to_raw(crate::runtime::obj::err("unrt: dict key is not an object"));
        };
        let Some(value) = borrow_obj(chunk[1]) else {
            return to_raw(crate::runtime::obj::err("unrt: dict value is not an object"));
        };
        entries.push((key, value));
    }
    to_raw(crate::runtime::collections::dict(entries))
}

#[no_mangle]
pub extern "C" fn unrt_dict_set(dict: u64, key: u64, value: u64) -> u64 {
    let Some(dict) = borrow_obj(dict) else {
        return to_raw(crate::runtime::obj::err("unrt: dict argument is not a dict"));
    };
    let Some(key) = borrow_obj(key) else {
        return to_raw(crate::runtime::obj::err("unrt: dict key is not an object"));
    };
    let Some(value) = borrow_obj(value) else {
        return to_raw(crate::runtime::obj::err("unrt: dict value is not an object"));
    };
    match crate::runtime::obj::payload(&dict) {
        crate::runtime::obj::Payload::Dict(km) => {
            to_raw(crate::runtime::collections::dict_set_item(&km, &key, &value))
        }
        _ => to_raw(crate::runtime::obj::err("unrt: set target is not a dict")),
    }
}

#[no_mangle]
pub extern "C" fn unrt_list_set(list: u64, idx: i64, value: u64) -> u64 {
    let Some(list) = borrow_obj(list) else {
        return to_raw(crate::runtime::obj::err("unrt: list argument is not a list"));
    };
    let Some(value) = borrow_obj(value) else {
        return to_raw(crate::runtime::obj::err("unrt: list value is not an object"));
    };
    match crate::runtime::obj::payload(&list) {
        crate::runtime::obj::Payload::List(vec) => {
            let count = vec.borrow().len() as i64;
            let mut i = idx;
            if i < 0 || i >= count {
                i = i.saturating_add(count);
            }
            if i < 0 || i >= count {
                return to_raw(crate::runtime::obj::err("list index out of range"));
            }
            vec.borrow_mut()[i as usize] = value.clone();
            to_raw(value)
        }
        _ => to_raw(crate::runtime::obj::err("unrt: set target is not a list")),
    }
}

/// Fused `list[int]` write for the standalone native path (matching the NRT
/// ABI). Takes the value as a raw i64 so the caller does not need a boxing FFI,
/// and returns the `list` handle on success (or an error Obj for an
/// out-of-range index). The generated code compares the result against the
/// input list handle via `emit_self_return_gate`, preserving the same error,
/// catch and traceback behaviour as the boxed path.
#[no_mangle]
pub extern "C" fn unrt_list_set_int(list: u64, idx: i64, value: i64) -> u64 {
    let Some(list) = borrow_obj(list) else {
        return to_raw(crate::runtime::obj::err("unrt: list argument is not a list"));
    };
    match crate::runtime::obj::payload(&list) {
        crate::runtime::obj::Payload::List(vec) => {
            let count = vec.borrow().len() as i64;
            let mut i = idx;
            if i < 0 || i >= count {
                i = i.saturating_add(count);
            }
            if i < 0 || i >= count {
                return to_raw(crate::runtime::obj::err("list index out of range"));
            }
            let boxed = crate::runtime::obj::int(value);
            vec.borrow_mut()[i as usize] = boxed;
            to_raw(list)
        }
        _ => to_raw(crate::runtime::obj::err("unrt: set target is not a list")),
    }
}

#[no_mangle]
pub extern "C" fn unrt_dict_get(dict: u64, key: u64) -> u64 {
    let Some(dict) = borrow_obj(dict) else {
        return to_raw(crate::runtime::obj::err("unrt: dict argument is not a dict"));
    };
    let Some(key) = borrow_obj(key) else {
        return to_raw(crate::runtime::obj::err("unrt: dict key is not an object"));
    };
    match crate::runtime::obj::payload(&dict) {
        crate::runtime::obj::Payload::Dict(km) => {
            to_raw(crate::runtime::collections::dict_get_item(&km, &key))
        }
        _ => to_raw(crate::runtime::obj::err("unrt: lookup target is not a dict")),
    }
}

/// Fused `dict[int, int]` lookup for the standalone native path (matching the
/// NRT ABI). On success returns the raw i64 value and writes 0 to `err_out`.
/// On failure writes the error Obj handle to `err_out` and returns 0. The
/// generated code checks `err_out` and routes the handle through the regular
/// error gate, preserving source span, message and catch semantics.
#[no_mangle]
pub extern "C" fn unrt_dict_get_int(dict: u64, key: i64, err_out: *mut u64) -> i64 {
    unsafe { *err_out = 0 };
    let Some(dict) = borrow_obj(dict) else {
        unsafe {
            *err_out = to_raw(crate::runtime::obj::err("unrt: dict argument is not a dict"));
        }
        return 0;
    };
    let key_obj = crate::runtime::obj::int(key);
    let value = match crate::runtime::obj::payload(&dict) {
        crate::runtime::obj::Payload::Dict(km) => {
            crate::runtime::collections::dict_get_item(&km, &key_obj)
        }
        _ => {
            unsafe {
                *err_out = to_raw(crate::runtime::obj::err("unrt: lookup target is not a dict"));
            }
            return 0;
        }
    };
    if crate::runtime::obj::is_err(&value) || crate::runtime::obj::is_panic(&value) {
        unsafe { *err_out = to_raw(value) };
        return 0;
    }
    match crate::runtime::obj::payload(&value) {
        crate::runtime::obj::Payload::Int(v) => v,
        _ => 0,
    }
}


#[no_mangle]
pub extern "C" fn unvm_exit(code: i32) -> ! {
    process::exit(code)
}


fn borrow_obj(ptr: u64) -> Option<crate::runtime::obj::Obj> {
    // Shared with the Value128 bridge (D-110): one implementation of the
    // "clone an Rc without consuming the caller's raw handle" rule.
    crate::runtime::obj::obj_from_raw(ptr)
}

fn to_raw(o: crate::runtime::obj::Obj) -> u64 {
    std::rc::Rc::into_raw(o) as u64
}

#[no_mangle]
pub extern "C" fn unrt_init() {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    crate::native::init(cwd.to_str().unwrap_or("."));
}

#[no_mangle]
pub extern "C" fn unrt_flush_stdout() {
    crate::runtime::world::flush_stdout();
}

#[no_mangle]
pub extern "C" fn unrt_obj_int(v: i64) -> u64 {
    to_raw(crate::runtime::obj::int(v))
}

#[no_mangle]
pub extern "C" fn unrt_obj_bool(v: i64) -> u64 {
    to_raw(crate::runtime::obj::boolean(v != 0))
}

#[no_mangle]
pub extern "C" fn unrt_obj_float(v: f64) -> u64 {
    to_raw(crate::runtime::obj::float(v))
}

#[no_mangle]
pub extern "C" fn unrt_obj_none() -> u64 {
    to_raw(crate::runtime::obj::none())
}

// ---- Task 6 / D-110: VM-side Value128 boundary bridges ---------------------
//
// Additive `extern "sysv64"` symbols mirroring NRT's scalar bridges (Task 2).
// The interpreter itself never calls them: `un run` keeps its boxed `Obj`
// representation, and these are the only places where a `Value128` word is
// converted to or from an `Obj`. Generated code can migrate to them in
// Tasks 7/8; the original `extern "C"` u64 surface stays untouched today.
// Tags come from `jit_cache.rs` (D-109) — NRT is a staticlib and cannot be
// imported here.

/// Full-range Int value word; no heap box and no overflow fallback (D-110).
///
/// `extern "sysv64"` on native (D-108); wasm32 does not support `sysv64`,
/// so `wasm32-unknown-unknown` uses `extern "C"`. Symbol name, parameters,
/// return type, and behavior are unchanged; `VmValue128` is `#[repr(C)]`.
#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn unrt_int(v: i64) -> crate::runtime::obj::VmValue128 {
    crate::runtime::obj::VmValue128::new(crate::jit_cache::TAG_INT, v)
}

/// Full-range Int value word; no heap box and no overflow fallback (D-110).
#[cfg(not(target_arch = "wasm32"))]
#[no_mangle]
pub extern "sysv64" fn unrt_int(v: i64) -> crate::runtime::obj::VmValue128 {
    crate::runtime::obj::VmValue128::new(crate::jit_cache::TAG_INT, v)
}

/// Float value word carrying the exact `f64` bit pattern (NaN / `-0.0` / ±Inf).
#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn unrt_float(v: f64) -> crate::runtime::obj::VmValue128 {
    crate::runtime::obj::VmValue128::new(crate::jit_cache::TAG_FLOAT, v.to_bits() as i64)
}

/// Float value word carrying the exact `f64` bit pattern (NaN / `-0.0` / ±Inf).
#[cfg(not(target_arch = "wasm32"))]
#[no_mangle]
pub extern "sysv64" fn unrt_float(v: f64) -> crate::runtime::obj::VmValue128 {
    crate::runtime::obj::VmValue128::new(crate::jit_cache::TAG_FLOAT, v.to_bits() as i64)
}

/// Bool value word; `hi` holds `0` or `1`.
#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn unrt_bool(v: i64) -> crate::runtime::obj::VmValue128 {
    crate::runtime::obj::VmValue128::new(crate::jit_cache::TAG_BOOL, (v != 0) as i64)
}

/// Bool value word; `hi` holds `0` or `1`.
#[cfg(not(target_arch = "wasm32"))]
#[no_mangle]
pub extern "sysv64" fn unrt_bool(v: i64) -> crate::runtime::obj::VmValue128 {
    crate::runtime::obj::VmValue128::new(crate::jit_cache::TAG_BOOL, (v != 0) as i64)
}

/// None value word; no payload.
#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn unrt_none() -> crate::runtime::obj::VmValue128 {
    crate::runtime::obj::VmValue128::new(crate::jit_cache::TAG_NONE, 0)
}

/// None value word; no payload.
#[cfg(not(target_arch = "wasm32"))]
#[no_mangle]
pub extern "sysv64" fn unrt_none() -> crate::runtime::obj::VmValue128 {
    crate::runtime::obj::VmValue128::new(crate::jit_cache::TAG_NONE, 0)
}

/// Value128-accepting form of `unrt_obj_int` for generated code not yet
/// migrated to scalar words. The decode goes through the D-110 boundary.
#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn unrt_obj_int_v128(
    v: crate::runtime::obj::VmValue128,
) -> u64 {
    to_raw(crate::runtime::obj::obj_from_value(v))
}

/// Value128-accepting form of `unrt_obj_int` for generated code not yet
/// migrated to scalar words. The decode goes through the D-110 boundary.
#[cfg(not(target_arch = "wasm32"))]
#[no_mangle]
pub extern "sysv64" fn unrt_obj_int_v128(
    v: crate::runtime::obj::VmValue128,
) -> u64 {
    to_raw(crate::runtime::obj::obj_from_value(v))
}

/// Value128-accepting form of `unrt_obj_float`, bit-exact.
#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn unrt_obj_float_v128(
    v: crate::runtime::obj::VmValue128,
) -> u64 {
    to_raw(crate::runtime::obj::obj_from_value(v))
}

/// Value128-accepting form of `unrt_obj_float`, bit-exact.
#[cfg(not(target_arch = "wasm32"))]
#[no_mangle]
pub extern "sysv64" fn unrt_obj_float_v128(
    v: crate::runtime::obj::VmValue128,
) -> u64 {
    to_raw(crate::runtime::obj::obj_from_value(v))
}

/// Borrow an owned raw handle and encode it as a canonical value word.
/// **Does not consume the input handle** (D-110 fix round 1): `obj_from_raw`
/// clones, `value_from_obj` borrows, and the temporary clone is dropped at
/// the end of the arm. The word is `Copy`/non-owning, so no strong ref is
/// transferred into it — the caller still owns `o`.
#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn unrt_value_from_obj(o: u64) -> crate::runtime::obj::VmValue128 {
    match crate::runtime::obj::obj_from_raw(o) {
        Some(obj) => crate::runtime::obj::value_from_obj(&obj),
        None => crate::runtime::obj::VmValue128::new(crate::jit_cache::TAG_PTR, 0),
    }
}

/// Borrow an owned raw handle and encode it as a canonical value word.
/// **Does not consume the input handle** (D-110 fix round 1): `obj_from_raw`
/// clones, `value_from_obj` borrows, and the temporary clone is dropped at
/// the end of the arm. The word is `Copy`/non-owning, so no strong ref is
/// transferred into it — the caller still owns `o`.
#[cfg(not(target_arch = "wasm32"))]
#[no_mangle]
pub extern "sysv64" fn unrt_value_from_obj(o: u64) -> crate::runtime::obj::VmValue128 {
    match crate::runtime::obj::obj_from_raw(o) {
        Some(obj) => crate::runtime::obj::value_from_obj(&obj),
        None => crate::runtime::obj::VmValue128::new(crate::jit_cache::TAG_PTR, 0),
    }
}

/// Decode a value word back into a NEW owned raw handle for legacy consumers.
/// Heap words are borrowed, so `obj_from_value` clones without consuming the
/// word and `to_raw` transfers that clone out. The caller owns the returned
/// handle and is responsible for releasing it; the word remains reusable.
#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn unrt_obj_from_value(v: crate::runtime::obj::VmValue128) -> u64 {
    to_raw(crate::runtime::obj::obj_from_value(v))
}

/// Decode a value word back into a NEW owned raw handle for legacy consumers.
/// Heap words are borrowed, so `obj_from_value` clones without consuming the
/// word and `to_raw` transfers that clone out. The caller owns the returned
/// handle and is responsible for releasing it; the word remains reusable.
#[cfg(not(target_arch = "wasm32"))]
#[no_mangle]
pub extern "sysv64" fn unrt_obj_from_value(v: crate::runtime::obj::VmValue128) -> u64 {
    to_raw(crate::runtime::obj::obj_from_value(v))
}

#[no_mangle]
pub extern "C" fn unrt_str_from_bytes(ptr: *const u8, len: usize) -> u64 {
    if ptr.is_null() {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    let s = String::from_utf8_lossy(bytes).into_owned();
    to_raw(crate::runtime::obj::str(&s))
}

#[no_mangle]
pub extern "C" fn unrt_str_concat(a: u64, b: u64) -> u64 {
    let (Some(a), Some(b)) = (borrow_obj(a), borrow_obj(b)) else {
        return to_raw(crate::runtime::obj::err("unrt: str concat needs two values"));
    };
    let ab = a.borrow();
    let bb = b.borrow();
    match (&*ab, &*bb) {
        (
            crate::runtime::obj::ObjData {
                payload: crate::runtime::obj::Payload::Str(x),
                ..
            },
            crate::runtime::obj::ObjData {
                payload: crate::runtime::obj::Payload::Str(y),
                ..
            },
        ) => to_raw(crate::runtime::obj::str(&format!("{x}{y}"))),
        _ => to_raw(crate::runtime::obj::err("unrt: str concat needs two Str")),
    }
}

/// VM-side counterpart of NRT's `list.slice` / `list.set_slice` / `list.clear`
/// dispatch. The 3 bound arguments are boxed handles (tag 4 `none` = omitted).
fn list_dispatch(module: &str, member: &str, args: &[crate::runtime::obj::Obj]) -> Option<u64> {
    if module != "list" {
        return None;
    }
    use crate::runtime::obj::{self, Obj, Payload};
    let none_if_omitted = |o: &Obj| {
        if obj::is_none(o) { None } else { Some(o.clone()) }
    };
    match (member, args) {
        ("slice", [list, start, end, step]) => {
            let out = obj::slice(
                list,
                none_if_omitted(start),
                none_if_omitted(end),
                none_if_omitted(step),
            );
            Some(to_raw(out))
        }
        ("set_slice", [list, value, start, end, step]) => {
            let start = none_if_omitted(start);
            let end = none_if_omitted(end);
            let step = none_if_omitted(step);
            let out = match obj::payload(list) {
                Payload::List(v) => v,
                _ => return Some(to_raw(obj::err("slice assignment only supports list"))),
            };
            let count = out.borrow().len() as i64;
            let (a, mut b, st) = match crate::runtime::collections::slice_indices(count, &start, &end, &step) {
                Ok(v) => v,
                Err(e) => return Some(to_raw(e)),
            };
            // Snapshot before mutation: `xs[1:3] = xs` must be safe.
            let converted = obj::to_list(value);
            let rhs = match obj::payload(&converted) {
                Payload::List(v) => v.borrow().clone(),
                _ => return Some(to_raw(obj::err("slice assignment value must be list"))),
            };
            if st != 1 {
                let positions = crate::runtime::collections::slice_positions(count, a, b, st);
                if positions.len() != rhs.len() {
                    return Some(to_raw(obj::err(&format!(
                        "attempt to assign sequence of size {} to extended slice of size {}",
                        rhs.len(),
                        positions.len()
                    ))));
                }
                for (index, item) in positions.into_iter().zip(rhs) {
                    let r = crate::runtime::collections::list_set_item(&out, &obj::int(index as i64), &item);
                    if obj::is_err(&r) { return Some(to_raw(r)); }
                }
                return Some(to_raw(list.clone()));
            }
            if b < a { b = a; }
            let slice_len = b - a;
            let common = slice_len.min(rhs.len() as i64);
            for i in 0..common {
                let r = crate::runtime::collections::list_set_item(&out, &obj::int(a + i), &rhs[i as usize]);
                if obj::is_err(&r) { return Some(to_raw(r)); }
            }
            for i in common..rhs.len() as i64 {
                let r = crate::runtime::collections::list_insert(&out, &rhs[i as usize], &obj::int(a + i));
                if let Err(e) = r { return Some(to_raw(e)); }
            }
            for _ in rhs.len() as i64..slice_len {
                let r = crate::runtime::collections::list_remove_at(&out, &obj::int(a + rhs.len() as i64));
                if let Err(e) = r { return Some(to_raw(e)); }
            }
            Some(to_raw(list.clone()))
        }
        ("clear", [list]) => match obj::payload(list) {
            Payload::List(v) => {
                v.borrow_mut().clear();
                Some(to_raw(list.clone()))
            }
            _ => Some(to_raw(obj::err("unrt: clear target is not a list"))),
        },
        _ => None,
    }
}

#[no_mangle]
pub extern "C" fn unrt_call_native(
    module: *const u8,
    module_len: usize,
    member: *const u8,
    member_len: usize,
    args: *const u64,
    argc: usize,
) -> u64 {
    let module_bytes = unsafe { std::slice::from_raw_parts(module, module_len) };
    let member_bytes = unsafe { std::slice::from_raw_parts(member, member_len) };
    let (Some(module), Some(member)) = (
        std::str::from_utf8(module_bytes).ok(),
        std::str::from_utf8(member_bytes).ok(),
    ) else {
        return to_raw(crate::runtime::obj::err("unrt: invalid utf-8 module or member name"));
    };
    let values: Vec<crate::runtime::obj::Obj> = (0..argc)
        .map(|i| {
            borrow_obj(unsafe { *args.add(i) }).unwrap_or_else(crate::runtime::obj::none)
        })
        .collect();
    // A dynamic index lowered from `x[i]` where `x` has an opaque/`any` type
    // (e.g. a variant payload binder). NRT already exposes the same
    // `("tuple", "get", [obj, int])` shape; the VM uses `obj::get_item`.
    if module == "tuple" && member == "get" && values.len() == 2 {
        return to_raw(crate::runtime::obj::get_item(&values[0], &values[1]));
    }
    // Slice/clear are not registered as VM native members. Handle them here
    // with the same runtime helpers the interpreter uses so `--embed` stays
    // byte-identical with `un run`.
    if let Some(out) = list_dispatch(module, member, &values) {
        return out;
    }
    let Some(members) = crate::runtime::world::native_members(module) else {
        return to_raw(crate::runtime::obj::err(format!(
            "unrt: native module '{module}' not registered"
        )));
    };
    let Some((_, callable)) = members.iter().find(|(k, _)| k == member) else {
        return to_raw(crate::runtime::obj::err(format!(
            "unrt: native '{module}.{member}' not found"
        )));
    };
    let result = crate::runtime::obj::call_args(
        callable,
        &crate::runtime::function::Args::positional(values),
    );
    to_raw(result)
}

#[no_mangle]
pub extern "C" fn unrt_call_obj(callable: u64, args: *const u64, argc: usize) -> u64 {
    let Some(c) = borrow_obj(callable) else {
        return to_raw(crate::runtime::obj::err("unrt: null callable"));
    };
    let values: Vec<crate::runtime::obj::Obj> = (0..argc)
        .map(|i| {
            borrow_obj(unsafe { *args.add(i) }).unwrap_or_else(crate::runtime::obj::none)
        })
        .collect();
    let result =
        crate::runtime::obj::call_args(&c, &crate::runtime::function::Args::positional(values));
    to_raw(result)
}

// ---------------------------------------------------------------------------
// W-2026-11-27-P06-CMP — `--parallel` link-safety provision for `--embed`.
//
// `un build --parallel` is plain-native-only (ARC-00 rejects it on the embed
// path), so `--embed` never emits these calls: its `go`/`wait` keeps the
// deferred cooperative semantics of the VM. The symbols are still defined
// here so that an object linked against `libunvm.a` always resolves. When a
// task *is* registered (Rust-side only, see `register_inline_task`) it is run
// immediately on the calling thread — the "inline fallback" — and its result
// is memoized like the real scheduler's.
// ---------------------------------------------------------------------------

type InlineTask = Box<dyn FnOnce(&[u64]) -> (u64, u64) + Send>;

static INLINE_TASKS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<i64, InlineTask>>> =
    std::sync::OnceLock::new();
static INLINE_RESULTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<u64, (u64, u64)>>> =
    std::sync::OnceLock::new();
static NEXT_INLINE_HANDLE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Rust-only registration hook for an inline task body (never used by the
/// VM's deferred lowering; kept so the fallback can actually execute a task
/// if a future embed path registers one).
pub fn register_inline_task(index: i64, task: InlineTask) {
    INLINE_TASKS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap()
        .insert(index, task);
}

#[no_mangle]
pub extern "C" fn unrt_go(func_index: i64, caps: *const u64, cap_count: usize) -> u64 {
    let args: Vec<u64> = if caps.is_null() || cap_count == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(caps, cap_count) }.to_vec()
    };
    let task = INLINE_TASKS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap()
        .remove(&func_index);
    let Some(task) = task else {
        store_pending(to_raw(crate::runtime::obj::err(
            "unrt_go: parallel tasks require a plain native build",
        )));
        return 0;
    };
    let (value, tag) = task(&args);
    let handle = NEXT_INLINE_HANDLE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    INLINE_RESULTS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap()
        .insert(handle, (value, tag));
    handle
}

#[no_mangle]
pub extern "C" fn unrt_wait(handle: u64, out_value: *mut u64, out_tag: *mut u64) -> i64 {
    let result = INLINE_RESULTS
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap()
        .remove(&handle);
    let Some((value, tag)) = result else {
        store_pending(to_raw(crate::runtime::obj::err("unrt_wait: unknown future handle")));
        return 3; // unknown
    };
    if !out_value.is_null() {
        unsafe { *out_value = value };
    }
    if !out_tag.is_null() {
        unsafe { *out_tag = tag };
    }
    0
}

#[no_mangle]
pub extern "C" fn unrt_trace(_handle: u64, _buf: *mut u8, _cap: usize) -> u64 {
    // The VM's deferred path already builds tracebacks inline; there is no
    // worker trace to serialize here.
    0
}

/// Task 6 (D-110): the new `unrt_*` value-word bridges plus the exe-diff
/// pattern on one scalar + list + error fixture. The exe comparison is the
/// byte-identical regression guard for `un run`; the bridge assertions pin the
/// actual new boundary behavior.
#[cfg(test)]
mod bridge_tests {
    use std::process::Command;

    const FIXTURE: &str = r#"use io

fn main() -> int
    n: int = 9223372036854775807
    xs: list[int] = [n, 7, 42]
    io.write(n)
    io.write(xs)
    io.write(len(xs))
    try
        io.write(xs[99])
    catch e
        io.write("caught")
    io.write(xs[0])
    -> 0

main()
"#;

    fn output(cmd: &mut Command) -> (Vec<u8>, Vec<u8>, i32) {
        let out = cmd.output().expect("un executable must be runnable");
        (out.stdout, out.stderr, out.status.code().unwrap_or(-1))
    }

    /// Transfer an owned `Obj` into one raw handle (the caller now owns it).
    fn raw(o: crate::runtime::obj::Obj) -> u64 {
        super::to_raw(o)
    }

    /// Borrow a raw handle for an assertion; does not consume the handle.
    fn obj(handle: u64) -> crate::runtime::obj::Obj {
        crate::runtime::obj::obj_from_raw(handle).expect("valid raw handle")
    }

    /// Consume a raw handle, releasing its one owned strong ref on drop.
    fn consume(handle: u64) -> crate::runtime::obj::Obj {
        let ptr = handle as *const std::cell::RefCell<crate::runtime::obj::ObjData>;
        assert!(!ptr.is_null());
        unsafe { std::rc::Rc::from_raw(ptr) }
    }

    /// Fix round 1 / Important #2: a DIRECT bridge pin that does not depend on
    /// `un run` vs the plain exe (neither lane calls these bridges). Expected
    /// tags are LITERAL numbers, not constants imported from the module under
    /// test, so a wrong tag mapping fails here. It exercises the real pair
    /// `unrt_value_from_obj` -> `unrt_obj_from_value` plus the direct decode
    /// `obj_from_value`, for every value kind.
    #[test]
    fn bridge_round_trip_pin_rejects_wrong_tag_mapping() {
        use crate::runtime::obj::{self, Payload};

        // Int: literal tag 0, full i64 payload (no narrowing).
        for v in [i64::MIN, i64::MAX] {
            let h = raw(obj::int(v));
            let w = super::unrt_value_from_obj(h);
            assert_eq!(w.lo, 0, "Int must encode with literal tag 0");
            assert_eq!(w.hi, v, "Int must carry the full i64 payload");
            let out = super::unrt_obj_from_value(w);
            assert_eq!(obj::payload(&obj(out)), Payload::Int(v));
            assert_eq!(obj::payload(&obj::obj_from_value(w)), Payload::Int(v));
            drop(consume(h));
            drop(consume(out));
        }

        // Float: literal tag 1, exact f64 bits (NaN and -0.0 included).
        for f in [f64::NAN, -0.0] {
            let h = raw(obj::float(f));
            let w = super::unrt_value_from_obj(h);
            assert_eq!(w.lo, 1, "Float must encode with literal tag 1");
            assert_eq!(w.hi, f.to_bits() as i64, "f64 bits must be exact");
            let out = super::unrt_obj_from_value(w);
            match obj::payload(&obj(out)) {
                Payload::Float(back) => assert_eq!(back.to_bits(), f.to_bits()),
                other => panic!("Float decode changed payload: {other:?}"),
            }
            drop(consume(h));
            drop(consume(out));
        }

        // Bool: literal tag 3, payload 0/1.
        {
            let h = raw(obj::boolean(true));
            let w = super::unrt_value_from_obj(h);
            assert_eq!(w.lo, 3, "Bool must encode with literal tag 3");
            assert_eq!(w.hi, 1);
            assert!(obj::is_bool(&obj(super::unrt_obj_from_value(w))));
            drop(consume(h));
        }

        // None: literal tag 4, zero payload.
        {
            let h = raw(obj::none());
            let w = super::unrt_value_from_obj(h);
            assert_eq!(w.lo, 4, "None must encode with literal tag 4");
            assert_eq!(w.hi, 0);
            assert!(obj::is_none(&obj(super::unrt_obj_from_value(w))));
            drop(consume(h));
        }

        // Heap list: literal tag 6, payload is the borrowed pointer.
        {
            let list = crate::runtime::collections::list(vec![obj::int(1)]);
            let ptr = std::rc::Rc::as_ptr(&list) as u64 as i64;
            let h = raw(list);
            let w = super::unrt_value_from_obj(h);
            assert_eq!(w.lo, 6, "heap pointer must encode with literal tag 6");
            assert_eq!(w.hi, ptr, "heap word must carry the borrowed pointer");
            let out = super::unrt_obj_from_value(w);
            assert_eq!(out as i64, ptr);
            assert!(std::rc::Rc::ptr_eq(&obj(out), &obj(h)), "heap identity");
            drop(consume(h));
            drop(consume(out));
        }

        // Error / Panic: literal tag 5; errors stay heap objects with their
        // message intact (spec error decision).
        for (e, want_err, want_msg) in [
            (obj::err_with_header("Error", "bridge boom"), true, "bridge boom"),
            (obj::divide_by_zero(), false, "Attempted to divide by zero."),
        ] {
            let h = raw(e);
            let w = super::unrt_value_from_obj(h);
            assert_eq!(w.lo, 5, "error must encode with literal tag 5");
            let out = super::unrt_obj_from_value(w);
            match obj::payload(&obj(out)) {
                Payload::Error { message, .. } => {
                    assert!(want_err, "expected Panic, got Error");
                    assert_eq!(message, want_msg);
                }
                Payload::Panic { message, .. } => {
                    assert!(!want_err, "expected Error, got Panic");
                    assert_eq!(message, want_msg);
                }
                other => panic!("error decode changed payload: {other:?}"),
            }
            drop(consume(h));
            drop(consume(out));
        }
    }

    /// Fix round 1 / Important #1: the natural pair
    /// `unrt_value_from_obj` -> `unrt_obj_from_value` must not leak a strong
    /// ref. The old code transferred an `Rc` into a `Copy` word via
    /// `Rc::into_raw` and then borrowed it back, leaking one ref per cycle.
    #[test]
    fn value_word_round_trip_keeps_exactly_one_owned_handle() {
        use std::rc::Rc;
        let obj = crate::runtime::obj::err_with_header("Error", "count probe");
        assert_eq!(Rc::strong_count(&obj), 1);

        // Transfer the only owned Obj into one raw handle.
        let raw_handle = raw(obj);
        // Encoding is a pure borrow: repeating it must not change the count.
        for _ in 0..3 {
            let w = super::unrt_value_from_obj(raw_handle);
            assert_eq!(w.tag(), crate::jit_cache::TAG_ERR);
        }
        // Decode yields ONE new owned handle; the input handle is still ours.
        let out = super::unrt_obj_from_value(super::unrt_value_from_obj(raw_handle));
        assert_eq!(out, raw_handle, "heap word must carry the borrowed pointer");

        let a = consume(raw_handle);
        let b = consume(out);
        assert!(Rc::ptr_eq(&a, &b), "round trip must preserve identity");
        assert_eq!(
            Rc::strong_count(&a),
            2,
            "word round trip leaked a strong ref"
        );
        drop(a);
        assert_eq!(Rc::strong_count(&b), 1);
        drop(b); // count reaches 0 and the object is freed
    }

    #[test]
    fn unrt_value_word_bridges_and_plain_exe_match_interpreter() {
        use crate::jit_cache::{TAG_ERR, TAG_FLOAT, TAG_INT, TAG_NONE};

        // The additive VM-side bridges must speak the D-109 word, not a u64
        // box handle. These assertions fail to compile before Step 3 (RED).
        let v = i64::MIN;
        let word = super::unrt_int(v);
        assert_eq!(word.tag(), TAG_INT);
        assert_eq!(word.payload(), v);
        let boxed = super::unrt_obj_int_v128(word);
        assert_eq!(super::unrt_int_from_obj(boxed), v);
        let float_word = super::unrt_float(-0.0);
        assert_eq!(float_word.tag(), TAG_FLOAT);
        assert_eq!(float_word.payload(), (-0.0f64).to_bits() as i64);
        assert_eq!(super::unrt_bool(7).payload(), 1);
        assert_eq!(super::unrt_none().tag(), TAG_NONE);

        // Heap values and errors keep their Rc identity across the word.
        let err_raw = super::to_raw(crate::runtime::obj::err_with_header(
            "Error",
            "bridge boom",
        ));
        let err_word = super::unrt_value_from_obj(err_raw);
        assert_eq!(err_word.tag(), TAG_ERR);
        assert_eq!(super::unrt_obj_is_err(super::unrt_obj_from_value(err_word)), 1);

        // exe-diff pattern: one fixture, scalar + list + caught error, through
        // `un run` and a plain (no-VM) exe, compared byte-for-byte.
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root")
            .to_path_buf();
        let exe = std::env::var_os("UN_BRIDGE_EXE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                root.join("rust").join("target").join("release").join(format!(
                    "un{}",
                    std::env::consts::EXE_SUFFIX
                ))
            });
        assert!(exe.is_file(), "missing executable: {}", exe.display());
        let tmp = std::env::temp_dir().join(format!(
            "un_vm_bridge_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp).expect("temp dir");
        let source = tmp.join("bridge.un");
        let target = tmp.join("bridge.exe");
        std::fs::write(&source, FIXTURE).expect("fixture");
        let (run_out, run_err, run_code) = output(Command::new(&exe).current_dir(&root).args([
            "run",
            source.to_str().unwrap(),
        ]));
        let (build_out, build_err, build_code) = output(Command::new(&exe).current_dir(&root).args([
            "build",
            source.to_str().unwrap(),
            "-o",
            target.to_str().unwrap(),
        ]));
        assert_eq!(build_code, 0, "plain build failed: {}", String::from_utf8_lossy(&build_out));
        let (built_out, built_err, built_code) = output(Command::new(&target).current_dir(&root));
        let _ = build_err;
        assert_eq!(run_out, built_out, "`un run` stdout differs from plain exe");
        assert_eq!(run_err, built_err, "`un run` stderr differs from plain exe");
        assert_eq!(run_code, built_code, "exit codes differ");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Review Focus 4: an uncaught error that crosses three generated frames
    /// (`main -> outer -> inner`). The rendered traceback (error header, source
    /// spans and frame names; emitted on stdout) must be byte-identical between
    /// `un run` and a plain no-VM exe. Also pins the u64 error handle as the deliberate
    /// closure/adapter conversion boundary (D-108): writing and taking the
    /// pending slot round-trips the exact handle, and the slot then reads empty.
    const THREE_FRAME_FIXTURE: &str = r#"use io

fn inner() -> int
    x = 1 // 0
    -> x

fn outer() -> int
    -> inner()

fn main() -> none
    io.write(outer())

main()
"#;

    #[test]
    fn three_frame_error_word_and_output_match_plain_exe() {
        // ABI pin for the legacy u64 surface kept as the conversion boundary.
        let err = crate::runtime::obj::err_with_header("Error", "three-frame boom");
        let h = super::to_raw(err);
        assert_eq!(super::unrt_write_error(h), 0, "write sentinel must be zero");
        let taken = super::unrt_take_error();
        assert_eq!(taken, h, "u64 error handle must round-trip the pending slot");
        assert_eq!(super::unrt_take_error(), 0, "pending slot must be empty after take");
        drop(consume(taken));

        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root")
            .to_path_buf();
        let exe = std::env::var_os("UN_BRIDGE_EXE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                root.join("rust").join("target").join("release").join(format!(
                    "un{}",
                    std::env::consts::EXE_SUFFIX
                ))
            });
        assert!(exe.is_file(), "missing executable: {}", exe.display());
        let tmp = std::env::temp_dir().join(format!(
            "un_three_frame_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp).expect("temp dir");
        let source = tmp.join("three_frame.un");
        let target = tmp.join("three_frame.exe");
        std::fs::write(&source, THREE_FRAME_FIXTURE).expect("fixture");
        let (run_out, run_err, run_code) = output(Command::new(&exe).current_dir(&root).args([
            "run",
            source.to_str().unwrap(),
        ]));
        let (build_out, _build_err, build_code) = output(Command::new(&exe).current_dir(&root).args([
            "build",
            source.to_str().unwrap(),
            "-o",
            target.to_str().unwrap(),
        ]));
        assert_eq!(build_code, 0, "plain build failed: {}", String::from_utf8_lossy(&build_out));
        let (built_out, built_err, built_code) = output(Command::new(&target).current_dir(&root));

        // The VM and the no-VM runtime render uncaught-error tracebacks on
        // stdout (stderr stays empty); pin the three frame names there and
        // compare both streams byte-for-byte.
        let stdout = String::from_utf8_lossy(&run_out);
        assert!(stdout.contains("un: error trace"), "missing trace header: {stdout}");
        for frame in ["outer()", "inner()", "main()"] {
            assert!(stdout.contains(frame), "missing frame {frame:?} in: {stdout}");
        }
        assert!(stdout.contains("int division by zero"), "missing error message: {stdout}");
        assert_eq!(run_out, built_out, "`un run` stdout differs from plain exe");
        assert_eq!(run_err, built_err, "`un run` stderr differs from plain exe");
        assert_eq!(run_code, built_code, "exit codes differ");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
