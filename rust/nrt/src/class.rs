//! Native class objects. Class descriptors are registered from the generated
//! driver (`nrt_register_*`), so no bytecode or VM class registry is needed.

use std::cell::RefCell;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::obj::{
    alloc, err, obj, obj_from_value, stored_none, stored_ptr_from_obj, value_from_obj, StoredValue,
    NObj,
};
use crate::value::Value128;

// `std::env::var_os` on Windows performs an OS call; `unrt_class_new` sits on
// the hot path of class benchmarks and must not pay for it per instance.
static CLASS_DEBUG: OnceLock<bool> = OnceLock::new();
#[inline(always)]
fn class_debug() -> bool {
    *CLASS_DEBUG.get_or_init(|| std::env::var_os("NRT_CLASS_DEBUG").is_some())
}

static CLASSES: Mutex<Vec<ClassData>> = Mutex::new(Vec::new());
/// Frozen registry used on the hot path: no lock, populated by the generated
/// driver after all `nrt_register_*` calls.
static FROZEN: std::sync::OnceLock<Vec<ClassData>> = std::sync::OnceLock::new();

pub(crate) fn classes() -> Option<&'static Vec<ClassData>> {
    FROZEN.get().or_else(|| {
        // Fallback for callers that did not freeze (e.g. a dynamically built
        // class); registration is complete in plain `un build` executables.
        None
    })
}

#[no_mangle]
pub extern "C" fn nrt_freeze_classes() {
    if FROZEN.get().is_none() {
        let mut guard = CLASSES.lock().unwrap();
        let data = std::mem::take(&mut *guard);
        let _ = FROZEN.set(data);
    }
}

/// 0 Int, 1 Float, 2 Bool, 3 object handle (also used for `self`).
pub(crate) type Kind = u8;
#[derive(Clone)]
pub(crate) struct Method {
    pub(crate) name: String,
    pub(crate) ptr: usize,
    /// Parameter kinds excluding `self`, stored inline to avoid a heap clone
    /// on every method call. MAX_CORE_ARITY is 8, plus one `self` slot.
    pub(crate) param_kinds: [Kind; 9],
    pub(crate) kinds_len: usize,
    pub(crate) ret_kind: Kind,
}

pub(crate) struct ClassData {
    pub(crate) name: String,
    pub(crate) fields: Vec<String>,
    pub(crate) field_names: Vec<String>,
    pub(crate) methods: Vec<Method>,
    /// Registered base class names (for type patterns with inheritance).
    pub(crate) parents: Vec<String>,
}

fn name_of(ptr: *const u8, len: usize) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    String::from_utf8_lossy(bytes).into_owned()
}

/// Borrow the static name bytes embedded by codegen. Runtime lookups compare
/// raw bytes directly, avoiding a `String` allocation per member access.
fn bytes_of(ptr: *const u8, len: usize) -> &'static [u8] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

/// Decode the field-index token emitted by natcode when a receiver's class and
/// member are both known at compile time. The token is `[0xFF, u64 LE]`; `0xFF`
/// is not a valid UTF-8 byte, so it cannot collide with a user field name.
#[inline(always)]
fn fast_field_index(name: &[u8]) -> Option<usize> {
    if name.len() == 9 && name[0] == 0xFF {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&name[1..]);
        Some(u64::from_le_bytes(bytes) as usize)
    } else {
        None
    }
}

// --- Internal name -> registry-index caches ---------------------------------
// Codegen embeds one static byte string per name reference, so the same
// `(pointer, length)` pair repeats on every call. A direct-mapped cache turns
// the repeated linear scans in `unrt_class_new`, `unrt_member_get/set` and
// `unrt_method_call` into a single indexed probe.
//
// P02: the three former `static mut` arrays are thread-local `RefCell`s. A
// plain native exe is single-threaded, so the hit/write sequence is unchanged
// byte-for-byte; an opt-in worker gets its own cache and can never race
// another worker on a slot. A hit is still validated against the frozen
// registry before use, so a stale slot can only fall back to the original
// linear search — it can never return a wrong index or change an error
// message.
const NAME_CACHE_SLOTS: usize = 16;
const NO_OWNER: usize = usize::MAX;
/// (name pointer, name length, owner id, resolved index)
type NameCacheEntry = (u64, usize, usize, usize);
type NameCache = RefCell<[NameCacheEntry; NAME_CACHE_SLOTS]>;

thread_local! {
    static CLASS_ID_CACHE: NameCache =
        RefCell::new([(0, 0, NO_OWNER, NO_OWNER); NAME_CACHE_SLOTS]);
    static FIELD_IDX_CACHE: NameCache =
        RefCell::new([(0, 0, NO_OWNER, NO_OWNER); NAME_CACHE_SLOTS]);
    static METHOD_IDX_CACHE: NameCache =
        RefCell::new([(0, 0, NO_OWNER, NO_OWNER); NAME_CACHE_SLOTS]);
}

#[inline(always)]
fn name_cache_slot(name_ptr: *const u8, name_len: usize, owner: usize) -> usize {
    ((name_ptr as usize >> 4) ^ name_len.wrapping_mul(31) ^ owner.wrapping_mul(131))
        & (NAME_CACHE_SLOTS - 1)
}

/// Probe the cache; on miss run `search`, then cache a successful result.
/// `in_bounds` guards the cached index against the frozen registry.
///
/// The registry is immutable after `nrt_freeze_classes` (the only path that
/// makes `classes()` return `Some`), and codegen names are static byte strings,
/// so `(pointer, length)` identity plus an index bounds check is sufficient —
/// re-comparing the name bytes on every hit would cost as much as the scan.
#[inline(always)]
fn cached_index<S>(
    cache: &'static std::thread::LocalKey<NameCache>,
    name: &[u8],
    name_ptr: *const u8,
    owner: usize,
    in_bounds: impl Fn(usize) -> bool,
    search: S,
) -> Option<usize>
where
    S: FnOnce() -> Option<usize>,
{
    let slot = name_cache_slot(name_ptr, name.len(), owner);
    let e = cache.with(|c| c.borrow()[slot]);
    if e.0 == name_ptr as u64
        && e.1 == name.len()
        && e.2 == owner
        && e.3 != NO_OWNER
        && in_bounds(e.3)
    {
        return Some(e.3);
    }
    let found = search();
    if let Some(i) = found {
        cache.with(|c| c.borrow_mut()[slot] = (name_ptr as u64, name.len(), owner, i));
    }
    found
}

#[no_mangle]
pub extern "C" fn nrt_register_class(name_ptr: *const u8, name_len: usize) -> i64 {
    let mut classes = CLASSES.lock().unwrap();
    let id = classes.len();
    classes.push(ClassData {
        name: name_of(name_ptr, name_len),
        fields: Vec::new(),
        field_names: Vec::new(),
        methods: Vec::new(),
        parents: Vec::new(),
    });
    id as i64
}

/// Register a base class of an already-registered class (inheritance data for
/// type patterns). Repeated registrations of the same parent are ignored.
#[no_mangle]
pub extern "C" fn nrt_register_class_parent(
    class_id: i64,
    parent_name_ptr: *const u8,
    parent_len: usize,
) {
    if class_id < 0 {
        return;
    }
    let parent = name_of(parent_name_ptr, parent_len);
    if parent.is_empty() {
        return;
    }
    let mut classes = CLASSES.lock().unwrap();
    if let Some(class) = classes.get_mut(class_id as usize) {
        if !class.parents.iter().any(|p| *p == parent) {
            class.parents.push(parent);
        }
    }
}

/// True when `id` itself or any registered ancestor is named `name`.
pub(crate) fn class_chain_accepts(id: usize, name: &str) -> bool {
    let Some(cs) = classes() else {
        return false;
    };
    let mut seen = vec![id];
    let mut stack = vec![id];
    while let Some(cur) = stack.pop() {
        let Some(class) = cs.get(cur) else {
            continue;
        };
        if class.name == name {
            return true;
        }
        for parent in &class.parents {
            if let Some(pid) = cs.iter().position(|c| c.name == *parent) {
                if seen.contains(&pid) {
                    continue;
                }
                seen.push(pid);
                stack.push(pid);
            }
        }
    }
    false
}

/// Registered name of a class instance's class id (tag-9 `a` field).
/// Used by type-name patterns to compare a receiver against a class name.
pub(crate) fn class_name(id: usize) -> Option<&'static str> {
    classes().and_then(|cs| cs.get(id)).map(|c| c.name.as_str())
}

#[no_mangle]
pub extern "C" fn nrt_register_field(class_id: i64, name_ptr: *const u8, name_len: usize) {
    if let Some(class) = CLASSES.lock().unwrap().get_mut(class_id as usize) {
        let n = name_of(name_ptr, name_len);
        class.field_names.push(n.clone());
        class.fields.push(n);
    }
}

#[no_mangle]
pub extern "C" fn nrt_register_method(
    class_id: i64,
    name_ptr: *const u8,
    name_len: usize,
    fn_ptr: usize,
    kinds_ptr: *const u8,
    kinds_len: usize,
    ret_kind: u8,
) {
    let mut param_kinds = [0u8; 9];
    let kinds = if kinds_ptr.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(kinds_ptr, kinds_len.min(9)) }
    };
    param_kinds[..kinds.len()].copy_from_slice(kinds);
    if let Some(class) = CLASSES.lock().unwrap().get_mut(class_id as usize) {
        class.methods.push(Method {
            name: name_of(name_ptr, name_len),
            ptr: fn_ptr,
            param_kinds,
            kinds_len: kinds.len(),
            ret_kind,
        });
    }
}
pub(crate) fn box_return(raw: u64, kind: u8) -> u64 {
    match kind {
        0 => crate::obj::unrt_obj_int(raw as i64),
        1 => crate::obj::unrt_obj_float(f64::from_bits(raw)),
        2 => crate::obj::unrt_obj_bool((raw & 0xff) as i64),
        _ => raw,
    }
}

// Indirect calls now go through `abi::call_native_typed`, which reconstructs
// the Cranelift C signature (including XMM Float arguments/returns) from the
// registered parameter kinds. The former all-`u64` shim is intentionally gone:
// it silently passed Float values in general-purpose registers.

// D-107: instance fields are packed into a bump arena of atomic cells. The
// arena `Vec` is append-only (only a new instance grows it) and `NObj.b` stores
// the block's offset, so indices stay stable across growth. Each field holds a
// pointer to an immutable `StoredValue`, published with Release and read with
// Acquire — no per-access lock, no torn 128-bit word. Published words are never
// freed (existing leaked-object model), so an Acquire pointer cannot dangle.
struct FieldCell {
    value: AtomicPtr<StoredValue>,
}

/// One leaked, immutable-length block per instance. `NObj.b` carries a pointer
/// to the block's `Vec` header; the buffer is never reallocated after creation,
/// so every field address is stable and readers need no registry lock at all.
type FieldBlock = Vec<Arc<FieldCell>>;

fn new_field_block(n: usize) -> &'static FieldBlock {
    let none = stored_none() as *const StoredValue as *mut StoredValue;
    let cells: FieldBlock = (0..n)
        .map(|_| Arc::new(FieldCell { value: AtomicPtr::new(none) }))
        .collect();
    Box::leak(Box::new(cells))
}

fn field_cells(p: u64) -> &'static FieldBlock {
    let ptr = unsafe { obj(p).b as *const FieldBlock };
    // SAFETY: `alloc(NObj { b: block_ptr })` is the only producer; the boxed
    // header and its buffer are leaked and never mutated structurally.
    unsafe { &*ptr }
}

fn field_ptr(cell: &FieldCell) -> &'static StoredValue {
    let p = cell.value.load(Ordering::Acquire);
    debug_assert!(!p.is_null(), "field read before publication");
    // SAFETY: published with Release; never freed.
    unsafe { &*p }
}

/// Fill a freshly reserved block. Used before the instance handle exists.
fn fill_field_block(block: &'static FieldBlock, value: u64) {
    let stored = stored_ptr_from_obj(value) as *const StoredValue as *mut StoredValue;
    for cell in block {
        cell.value.store(stored, Ordering::Release);
    }
}

/// Snapshot an instance's legacy field handles. No lock is held, so nested
/// `display` / `eq_obj` calls can re-enter freely.
pub(crate) fn instance_fields(p: u64) -> Vec<u64> {
    field_cells(p).iter().map(|c| field_ptr(c).handle).collect()
}

/// Read one field's canonical 128-bit word from a single published cell.
fn field_word(p: u64, index: usize) -> Value128 {
    let cells = field_cells(p);
    field_ptr(&cells[index]).word
}

/// Publish one field word with a Release CAS. A failed CAS retries from the
/// latest published value; a concurrent writer never blocks this one.
fn field_set_word(p: u64, index: usize, word: Value128) {
    let cells = field_cells(p);
    let cell = &cells[index];
    let stored = crate::obj::stored_ptr_from_value(word) as *const StoredValue as *mut StoredValue;
    loop {
        let old = cell.value.load(Ordering::Acquire);
        match cell.value.compare_exchange_weak(
            old,
            stored,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return,
            Err(_) => continue,
        }
    }
}

/// Mutate an instance's legacy field handles via CAS publication. The closure
/// runs on a private snapshot and must be repeatable; a failed CAS re-runs it
/// against the newest published values (D-107).
pub(crate) fn with_instance_fields<R>(p: u64, f: impl Fn(&mut [u64]) -> R) -> R {
    let cells = field_cells(p);
    loop {
        let handles: Vec<u64> = cells.iter().map(|c| field_ptr(c).handle).collect();
        let mut next = handles.clone();
        let out = f(&mut next);
        let mut committed = true;
        for (cell, (before, after)) in cells.iter().zip(handles.iter().zip(next.iter())) {
            if before == after {
                continue;
            }
            let old = cell.value.load(Ordering::Acquire);
            let new = stored_ptr_from_obj(*after) as *const StoredValue as *mut StoredValue;
            if cell
                .value
                .compare_exchange(old, new, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                committed = false;
                break;
            }
        }
        if committed {
            return out;
        }
    }
}

#[no_mangle]
pub extern "C" fn unrt_class_new(
    name_ptr: *const u8,
    name_len: usize,
    args: *const u64,
    argc: usize,
) -> u64 {
    let name = bytes_of(name_ptr, name_len);
    let registry = match classes() {
        Some(c) => c,
        None => return err("class registry is not frozen"),
    };
    let id = cached_index(
        &CLASS_ID_CACHE,
        name,
        name_ptr,
        NO_OWNER,
        |i| i < registry.len(),
        || registry.iter().position(|c| c.name.as_bytes() == name),
    );
    let Some(id) = id else {
        return err(&format!("class '{}' not registered", String::from_utf8_lossy(name)));
    };
    // `none` is immutable; `new_field_block` pre-fills every field with the
    // one shared canonical None word (D-107).
    let nfields = registry[id].fields.len();
    let fields = new_field_block(nfields);
    let none = stored_none().handle;
    fill_field_block(fields, none);
    // The leaked block owns the atomic field cells; `b` is its header address.
    let instance = unsafe {
        alloc(NObj { tag: 9, a: id as i64, b: fields as *const FieldBlock as i64 })
    };

    // Copy the descriptor out before calling: `__init__` writes fields via
    // `unrt_member_set`, which locks the same registry (Mutex is not reentrant).
    let init = registry[id]
        .methods
        .iter()
        .find(|m| m.name == "__init__")
        .map(|m| (m.ptr, m.param_kinds, m.kinds_len, m.ret_kind));
    if let Some((f, kinds, kinds_len, ret_kind)) = init {
        if class_debug() {
            eprintln!("NRT class_new id={id} argc={argc} kinds_len={kinds_len}");
        }
        let supplied = unsafe { std::slice::from_raw_parts(args, argc) };
        let n = supplied.len().min(8);
        let mut call_args = [0u64; 9];
        call_args[0] = instance;
        call_args[1..=n].copy_from_slice(&supplied[..n]);
        let _ = call_native_at(f, &kinds[..kinds_len], &call_args[..n + 1], ret_kind);
    } else {
        let call_args = unsafe { std::slice::from_raw_parts(args, argc) };
        with_instance_fields(instance, |f| {
            for (i, v) in call_args.iter().enumerate().take(f.len()) {
                f[i] = *v;
            }
        });
    }
    instance
}

pub(crate) fn call_native_at(ptr: usize, kinds: &[Kind], args: &[u64], ret_kind: Kind) -> u64 {
    // `args` starts with `self` (an object handle). Remaining values arrive as
    // boxed handles from the bridge but the emitted function expects raw
    // scalars for Int/Float/Bool parameters, so unbox according to `kinds`.
    // MAX_CORE_ARITY is 8, plus one `self` handle.
    let mut a = [0u64; 9];
    let mut k = [3u8; 9]; // self is an object handle in a GPR
    a[0] = args[0];
    for (i, kind) in kinds.iter().enumerate() {
        let p = args.get(i + 1).copied().unwrap_or_else(|| crate::obj::unrt_obj_int(0));
        a[i + 1] = match kind {
            0 => crate::obj::unrt_int_from_obj(p) as u64,
            1 => crate::obj::float_of(p).to_bits(),
            2 => crate::obj::unrt_bool_from_obj(p) as u64,
            _ => p,
        };
        k[i + 1] = *kind;
    }
    let n = kinds.len() + 1;
    crate::abi::call_native_typed(ptr, &a[..n], &k[..n], ret_kind)
}

#[no_mangle]
pub extern "C" fn unrt_method_call(
    obj_handle: u64,
    name_ptr: *const u8,
    name_len: usize,
    args: *const u64,
    argc: usize,
) -> u64 {
    let name = bytes_of(name_ptr, name_len);
    unsafe {
        let tag = obj(obj_handle).tag;
        if tag == 11 || tag == 12 {
            // Native opaque handles (`http_client` / `web_socket`) dispatch
            // through the same table as their module-level constructors.
            let supplied = std::slice::from_raw_parts(args, argc);
            let mut call_args = [0u64; 9];
            call_args[0] = obj_handle;
            let n = supplied.len().min(8);
            call_args[1..=n].copy_from_slice(&supplied[..n]);
            let module = if tag == 11 { "http_client" } else { "web_socket" };
            let member = std::str::from_utf8(name).unwrap_or("");
            return crate::net_native::dispatch(module, member, &call_args[..=n])
                .unwrap_or_else(|| err("unrt_method_call: unknown native method"));
        }
        if tag != 9 {
            return err("unrt_method_call: receiver is not a class instance");
        }
    }
    let id = unsafe { obj(obj_handle).a as usize };
    let mut call_args = [0u64; 9];
    call_args[0] = obj_handle;
    let supplied = unsafe { std::slice::from_raw_parts(args, argc) };
    let n = supplied.len().min(8);
    call_args[1..=n].copy_from_slice(&supplied[..n]);
    // Copy the descriptor out before invoking: the method body calls back into
    // `unrt_member_get/set`, which locks the same registry mutex.
    let registry = match classes() {
        Some(c) => c,
        None => return err("class registry is not frozen"),
    };
    let method_idx = cached_index(
        &METHOD_IDX_CACHE,
        name,
        name_ptr,
        id,
        |i| registry.get(id).map_or(false, |c| i < c.methods.len()),
        || registry.get(id).and_then(|c| c.methods.iter().position(|m| m.name.as_bytes() == name)),
    );
    let method = method_idx.and_then(|i| {
        registry
            .get(id)
            .and_then(|c| c.methods.get(i))
            .map(|m| (m.ptr, m.param_kinds, m.kinds_len, m.ret_kind))
    });
    let Some((f, kinds, kinds_len, ret_kind)) = method else {
        return err(&format!(
            "class '{}' has no method '{}'",
            registry.get(id).map(|c| c.name.as_str()).unwrap_or("?"),
            String::from_utf8_lossy(name)
        ));
    };
    let raw = call_native_at(f, &kinds[..kinds_len], &call_args[..n + 1], ret_kind);
    box_return(raw, ret_kind)
}

#[no_mangle]
pub extern "C" fn unrt_member_get(obj_handle: u64, name_ptr: *const u8, name_len: usize) -> u64 {
    let name = bytes_of(name_ptr, name_len);
    unsafe {
        if obj(obj_handle).tag != 9 {
            return err("unrt: member access on a non-instance");
        }
    }
    let id = unsafe { obj(obj_handle).a as usize };
    let registry = match classes() {
        Some(c) => c,
        None => return err("class registry is not frozen"),
    };
    let idx = match fast_field_index(name) {
        Some(i) if registry.get(id).map_or(false, |c| i < c.fields.len()) => Some(i),
        Some(_) => None,
        None => cached_index(
            &FIELD_IDX_CACHE,
            name,
            name_ptr,
            id,
            |i| registry.get(id).map_or(false, |c| i < c.fields.len()),
            || registry.get(id).and_then(|c| c.fields.iter().position(|f| f.as_bytes() == name)),
        ),
    };
    match idx {
        Some(i) => with_instance_fields(obj_handle, |fields| fields[i]),
        None => err(&format!("class '{}' has no field '{}'", registry.get(id).map(|c| c.name.as_str()).unwrap_or("?"), String::from_utf8_lossy(name))),
    }
}

#[no_mangle]
pub extern "C" fn unrt_member_set(
    obj_handle: u64,
    name_ptr: *const u8,
    name_len: usize,
    value: u64,
) -> u64 {
    let name = bytes_of(name_ptr, name_len);
    unsafe {
        if obj(obj_handle).tag != 9 {
            return err("unrt: member set on a non-instance");
        }
    }
    let id = unsafe { obj(obj_handle).a as usize };
    let registry = match classes() {
        Some(c) => c,
        None => return err("class registry is not frozen"),
    };
    let idx = match fast_field_index(name) {
        Some(i) if registry.get(id).map_or(false, |c| i < c.fields.len()) => Some(i),
        Some(_) => None,
        None => cached_index(
            &FIELD_IDX_CACHE,
            name,
            name_ptr,
            id,
            |i| registry.get(id).map_or(false, |c| i < c.fields.len()),
            || registry.get(id).and_then(|c| c.fields.iter().position(|f| f.as_bytes() == name)),
        ),
    };
    match idx {
        Some(i) => with_instance_fields(obj_handle, |fields| fields[i] = value),
        None => return err(&format!("class '{}' has no field '{}'", registry.get(id).map(|c| c.name.as_str()).unwrap_or("?"), String::from_utf8_lossy(name))),
    }
    obj_handle
}

/// Resolve a field name for the Value128 bridges. Uses the same registry and
/// name cache as `unrt_member_get`/`set`, so error strings and lookup order are
/// identical; only the value word differs.
fn member_field_index(
    obj_handle: u64,
    name_ptr: *const u8,
    name_len: usize,
) -> Result<usize, u64> {
    let name = bytes_of(name_ptr, name_len);
    if unsafe { obj(obj_handle).tag } != 9 {
        return Err(err("unrt: member access on a non-instance"));
    }
    let id = unsafe { obj(obj_handle).a as usize };
    let Some(registry) = classes() else {
        return Err(err("class registry is not frozen"));
    };
    let idx = match fast_field_index(name) {
        Some(i) if registry.get(id).map_or(false, |c| i < c.fields.len()) => Some(i),
        Some(_) => None,
        None => cached_index(
            &FIELD_IDX_CACHE,
            name,
            name_ptr,
            id,
            |i| registry.get(id).map_or(false, |c| i < c.fields.len()),
            || registry.get(id).and_then(|c| c.fields.iter().position(|f| f.as_bytes() == name)),
        ),
    };
    idx.ok_or_else(|| {
        err(&format!(
            "class '{}' has no field '{}'",
            registry.get(id).map(|c| c.name.as_str()).unwrap_or("?"),
            String::from_utf8_lossy(name)
        ))
    })
}

/// Value128 class-field read: one Acquire load of the published field word.
#[no_mangle]
pub extern "sysv64" fn unrt_member_get_v128(
    obj_handle: u64,
    name_ptr: *const u8,
    name_len: usize,
) -> Value128 {
    match member_field_index(obj_handle, name_ptr, name_len) {
        Ok(i) => field_word(obj_handle, i),
        Err(e) => Value128::err(e),
    }
}

/// Value128 class-field write: CAS-published, so a stalled writer never blocks
/// a reader or another writer (D-107).
#[no_mangle]
pub extern "sysv64" fn unrt_member_set_v128(
    obj_handle: u64,
    name_ptr: *const u8,
    name_len: usize,
    value: Value128,
) -> Value128 {
    match member_field_index(obj_handle, name_ptr, name_len) {
        Ok(i) => {
            field_set_word(obj_handle, i, value);
            Value128::ptr(obj_handle)
        }
        Err(e) => Value128::err(e),
    }
}

/// Value128 constructor call: the `*const u64` argument array becomes
/// `*const Value128`, with handles decoded only for the duration of this call
/// (D-110). The receiver/instance handle returned by the legacy bridge is
/// re-encoded as a pointer-tagged word.
#[no_mangle]
pub extern "sysv64" fn unrt_class_new_v128(
    name_ptr: *const u8,
    name_len: usize,
    args: *const Value128,
    argc: usize,
) -> Value128 {
    let argc = if args.is_null() { 0 } else { argc };
    let handles: Vec<u64> = if argc == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(args, argc) }
            .iter()
            .map(|w| obj_from_value(*w))
            .collect()
    };
    value_from_obj(unrt_class_new(name_ptr, name_len, handles.as_ptr(), argc))
}

/// Value128 method call: argument words are decoded to the boxed handles the
/// legacy method ABI expects; the result word is re-encoded from its handle.
#[no_mangle]
pub extern "sysv64" fn unrt_method_call_v128(
    obj_handle: u64,
    name_ptr: *const u8,
    name_len: usize,
    args: *const Value128,
    argc: usize,
) -> Value128 {
    let argc = if args.is_null() { 0 } else { argc };
    let handles: Vec<u64> = if argc == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(args, argc) }
            .iter()
            .map(|w| obj_from_value(*w))
            .collect()
    };
    value_from_obj(unrt_method_call(
        obj_handle, name_ptr, name_len, handles.as_ptr(), argc,
    ))
}

pub(crate) fn display_instance(p: u64) -> String {
    let classes = match classes() {
        Some(c) => c,
        None => return String::new(),
    };
    let id = unsafe { obj(p).a as usize };
    let Some(class) = classes.get(id) else { return String::new() };
    let fields = instance_fields(p);
    // CMP-05 lowers data-carrying enum variants to a synthetic class with the
    // `__un_variant` (Str) marker and a `value` payload field. Mirror the VM's
    // `collections::enu_to_str`: `Enum.variant(payload)`. Ordinary classes keep
    // the existing `Name(field: value, ...)` display below.
    if class.field_names.len() == 2
        && class.field_names[0] == "__un_variant"
        && class.field_names[1] == "value"
    {
        if let Some(&marker) = fields.get(0) {
            if unsafe { obj(marker).tag } == 6 {
                let variant = unsafe { crate::strings::str_of(marker) };
                let payload = fields
                    .get(1)
                    .copied()
                    .unwrap_or_else(|| crate::obj::unrt_obj_none());
                return format!(
                    "{}.{}({})",
                    class.name,
                    variant,
                    crate::obj::display(payload)
                );
            }
        }
    }
    let parts: Vec<String> = class.field_names.iter().enumerate()
        .filter_map(|(i, name)| fields.get(i).map(|v| format!("{}: {}", name, crate::obj::display(*v))))
        .collect();
    if parts.is_empty() { class.name.clone() }
    else { format!("{}({})", class.name, parts.join(", ")) }
}

#[cfg(test)]
mod p02_tests {
    use super::*;

    /// Build a tag-9 handle directly over a leaked field block. This keeps
    /// these tests independent of the process-global class registry (which
    /// other tests freeze), while exercising exactly the same field path as
    /// `unrt_class_new` / `unrt_member_get` / `unrt_member_set`.
    fn instance_at(block: &'static FieldBlock) -> u64 {
        unsafe { alloc(NObj { tag: 9, a: 0, b: block as *const FieldBlock as i64 }) }
    }

    #[test]
    fn field_block_roundtrip_via_offset_handle() {
        let n = 3;
        let block = new_field_block(n);
        let sentinel = crate::obj::unrt_obj_int(42);
        fill_field_block(block, sentinel);
        let p = instance_at(block);
        assert_eq!(instance_fields(p), vec![sentinel; n]);

        let other = crate::obj::unrt_obj_int(7);
        with_instance_fields(p, |fields| fields[1] = other);
        assert_eq!(instance_fields(p), vec![sentinel, other, sentinel]);
    }

    #[test]
    fn field_handles_survive_arena_growth() {
        // Many independent blocks stand in for the old shared arena growth:
        // every leaked block header stays valid and returns its own words.
        let mut handles = Vec::new();
        for i in 0..3000i64 {
            let block = new_field_block(2);
            let v = crate::obj::unrt_obj_int(i);
            fill_field_block(block, v);
            handles.push(instance_at(block));
        }
        for (i, p) in handles.iter().enumerate() {
            let expected = crate::obj::unrt_obj_int(i as i64);
            assert_eq!(instance_fields(*p), vec![expected, expected]);
        }
    }

    #[test]
    fn name_cache_hit_miss_and_bounds_guard() {
        let name = b"p02-cached-name\0";
        let ptr = name.as_ptr();
        let probe = || {
            cached_index(&FIELD_IDX_CACHE, name, ptr, 7, |i| i < 8, || Some(5))
        };
        assert_eq!(probe(), Some(5));
        assert_eq!(probe(), Some(5));
        assert_eq!(probe(), Some(5));

        // A different name misses the slot and caches its own result.
        let other = b"p02-other-name\0";
        assert_eq!(
            cached_index(
                &FIELD_IDX_CACHE,
                other,
                other.as_ptr(),
                7,
                |i| i < 8,
                || Some(3),
            ),
            Some(3),
        );

        // A cached index outside the registry's bounds must be treated as a
        // miss, falling back to `search` (None here) — never returned stale.
        assert_eq!(
            cached_index(&FIELD_IDX_CACHE, name, ptr, 7, |i| i < 3, || None),
            None,
        );
    }

}
