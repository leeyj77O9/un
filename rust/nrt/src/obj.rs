//! Core object model and scalar/error bridges.

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use crate::value::{Value128, TAG_BOOL, TAG_ERR, TAG_FLOAT, TAG_INT, TAG_NONE, TAG_PTR};

#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct NObj {
    // 0 Int, 1 Float, 2 Bool, 3 List, 4 None, 5 Error, 6 Str, 7 Dict,
    // 8 Closure, 9 Instance, 10 Panic, 11 HttpClient, 12 WebSocket, 13 Bytes,
    // 14 Tup, 15 Set (14/15 reserved by ARC-00 for W-2026-11-24-TUPLETAG).
    pub(crate) tag: i64,
    pub(crate) a: i64,
    pub(crate) b: i64,
}

// Tagged sequence objects (Tuple/Set) store an opaque handle in `a` and the
// element count in `b`. Nothing else in NRT inspects `a`/`b` generically for
// these tags, so the layout is private to the helpers below.
pub(crate) const TAG_TUP: i64 = 14;
pub(crate) const TAG_SET: i64 = 15;

// Cache window for boxed small integers (loop indices, zero fills).
const SMALL_INTS: i64 = 16384;

// Immutable small integers are pre-built in a static array so the hot path is
// a bounds check plus an address computation — no OnceLock, no atomic load,
// no lazy Box allocation. These objects are never mutated (tag 0 is an
// immutable Int); all `obj_mut` call sites in NRT operate on list/instance
// objects created by `alloc`, never on these handles.
const fn small_int(v: usize) -> NObj {
    NObj { tag: 0, a: v as i64, b: 0 }
}
static SMALL_INT_OBJS: [NObj; SMALL_INTS as usize] = {
    let mut arr = [small_int(0); SMALL_INTS as usize];
    let mut i = 1;
    while i < SMALL_INTS as usize {
        arr[i] = small_int(i);
        i += 1;
    }
    arr
};

// Objects are intentionally leaked: the process is short-lived, so there is
// no need to track allocations for deallocation.
//
// P01 A-13: the former process-global `PENDING: AtomicU64` error cell moved to
// a task-local cell in `trace.rs` (P04). The three `unrt_*` error ABI functions
// below keep their exact signatures and behavior; only their backing storage
// is now per-task so parallel workers cannot overwrite each other's errors.

pub(crate) unsafe fn alloc(o: NObj) -> u64 {
    Box::into_raw(Box::new(o)) as u64
}
pub(crate) unsafe fn obj(p: u64) -> &'static NObj {
    &*(p as *const NObj)
}
// P01 A-04 (S2): `obj_mut` used to alias a leaked `NObj` as `&'static mut`.
// Mutation now goes through `with_obj_mut`: a per-handle lock is held only for
// the duration of a closure, so no `&mut NObj` escapes the call. The registry
// itself is a short-lived `Mutex` used only to look up (and clone) the handle's
// `Arc`, so nested calls on *distinct* handles cannot deadlock on the registry.
// A-08 invariant: `SMALL_INT_OBJS` is immutable and never passed here; every
// handle reaching `with_obj_mut` comes from `alloc` and is never freed.
static OBJ_LOCKS: LazyLock<Mutex<HashMap<u64, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn obj_lock(p: u64) -> Arc<Mutex<()>> {
    let mut locks = OBJ_LOCKS.lock().unwrap();
    locks.entry(p).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
}

/// Mutate the `NObj` behind `p` under a per-handle lock. The closure may only
/// write scalar fields; it must not call back into helpers that read the same
/// object (all current callers only update a length/marker word).
pub(crate) fn with_obj_mut<R>(p: u64, f: impl FnOnce(&mut NObj) -> R) -> R {
    debug_assert_ne!(p, 0, "null object handle passed to with_obj_mut");
    let lock = obj_lock(p);
    let _guard = lock.lock().unwrap();
    // SAFETY: `p` is a leaked `Box<NObj>` (never a small-int slot), the
    // per-handle lock excludes concurrent mutations, and the guard keeps the
    // `&mut` confined to this stack frame.
    f(unsafe { &mut *(p as *mut NObj) })
}

// ---- Tag 14 (Tuple) / 15 (Set) -------------------------------------------
// Replicas of the VM's `collections::tup` / `collections::set` value model:
// elements are opaque boxed handles, stored in first-occurrence order.

// P01 A-07 (S2): the element vector used to be aliased as `&'static mut` via a
// raw pointer in `NObj.a`. It now lives in a handle-indexed table of locked
// cells; helpers hand out lock-scoped borrows and never expose a `'static`
// alias. `NObj.b` still mirrors the length, so the C ABI handle (a `u64` index
// encoded as `i64`) and all output stay unchanged.
//
// W-2026-11-29-PERF-V5-SETHASH: a Set also carries a value->bucket index beside
// the order-preserving vector. The vector stays the single source of truth for
// output/iteration order; the index only short-circuits membership scans. Both
// live in the same cell (hence under the same lock), so they can never disagree
// and the existing global/per-handle lock boundaries are unchanged.
struct SeqData {
    items: Vec<u64>,
    /// `None` for tuples and for sets tainted by a key whose equality is not
    /// representable by `SetKey` (Bool, NaN Float, non-primitive tags). Those
    /// sets keep the original linear scan, so cross-type/non-transitive
    /// `set_key_eq` semantics stay byte-identical.
    index: Option<HashMap<SetKey, Vec<usize>>>,
}

/// Hash-side projection of `set_key_eq`. Only keys whose equality relation is
/// captured without false negatives get a hash key; everything else falls back
/// to the original scan.
#[derive(Clone, PartialEq, Eq, Hash)]
enum SetKey {
    /// Canonical f64 bits of an Int or a non-NaN Float. Int is projected via
    /// `as f64` so the cross-type Int/Float equality in `set_key_eq` remains a
    /// no-false-negative key. Collisions are resolved by verifying candidates
    /// with `set_key_eq`, so precision loss beyond 2^53 cannot change results.
    Num(u64),
    /// Str compared by content, exactly like `set_key_eq`'s `(6, 6)` arm.
    Str(String),
}

fn canonical_num_bits(f: f64) -> u64 {
    // `set_key_eq` treats +0 and -0 as equal; unify them into one bucket key.
    if f == 0.0 { 0 } else { f.to_bits() }
}

/// Return a hash key only for values that are safe to index. Bool and NaN
/// Float are deliberately excluded: `set_key_eq` considers them equal to
/// *every* Int/Float (a non-transitive relation a hash bucket cannot express
/// without changing results). Non-primitive tags use `eq_obj`/`cmp_obj` and
/// likewise stay on the legacy path.
fn set_key(p: u64) -> Option<SetKey> {
    unsafe {
        let o = obj(p);
        match o.tag {
            0 => Some(SetKey::Num(canonical_num_bits(o.a as f64))),
            1 => {
                let f = f64::from_bits(o.a as u64);
                if f.is_nan() { None } else { Some(SetKey::Num(canonical_num_bits(f))) }
            }
            6 => Some(SetKey::Str(crate::strings::str_of(p).clone())),
            _ => None,
        }
    }
}

static SEQ_DATA: Mutex<Vec<Arc<Mutex<SeqData>>>> = Mutex::new(Vec::new());

/// Access the whole sequence cell (items + optional set index) under its lock.
/// Callers must check the tag first; no `&'static mut` escapes this call.
fn with_seq_data<R>(p: u64, f: impl FnOnce(&mut SeqData) -> R) -> R {
    let idx = unsafe { obj(p).a as usize };
    let cell = SEQ_DATA.lock().unwrap()[idx].clone();
    let mut guard = cell.lock().unwrap();
    f(&mut guard)
}

/// Mutate the element vector of a Tuple/Set handle under its cell's lock.
/// Read-only helpers (tuple get, display, bytes probing) keep this narrower
/// API and are unaffected by the set index.
pub(crate) fn with_seq_items<R>(p: u64, f: impl FnOnce(&mut Vec<u64>) -> R) -> R {
    with_seq_data(p, |d| f(&mut d.items))
}
/// Element count of a Tuple/Set, read from the published item vector rather
/// than the non-atomic `NObj.b` mirror (same round-1 data-race fix as lists).
/// Kept `unsafe fn` so existing call sites stay unchanged.
pub(crate) unsafe fn seq_len(p: u64) -> i64 {
    with_seq_items(p, |v| v.len() as i64)
}
fn seq_new(tag: i64, data: SeqData) -> u64 {
    let len = data.items.len() as i64;
    let idx = {
        let mut table = SEQ_DATA.lock().unwrap();
        let idx = table.len();
        table.push(Arc::new(Mutex::new(data)));
        idx
    };
    unsafe { alloc(NObj { tag, a: idx as i64, b: len }) }
}
pub(crate) fn tuple_new(items: Vec<u64>) -> u64 {
    seq_new(TAG_TUP, SeqData { items, index: None })
}
/// Value equality used by `KeyMap` in the VM (`obj::key_eq`, obj.rs:304):
/// same-type primitives compare by value, numeric types compare across
/// Int/Float/Bool, Str by content, and unrelated types are *not* equal.
/// `cmp_obj` alone cannot be used here because its catch-all arm is Equal.
fn set_key_eq(a: u64, b: u64) -> bool {
    unsafe {
        let (x, y) = (obj(a), obj(b));
        match (x.tag, y.tag) {
            (0, 0) | (2, 2) => x.a == y.a,
            (1, 1) => f64::from_bits(x.a as u64) == f64::from_bits(y.a as u64),
            (0, 1) | (1, 0) | (0, 2) | (2, 0) | (1, 2) | (2, 1) => {
                cmp_obj(a, b) == std::cmp::Ordering::Equal
            }
            (6, 6) => crate::strings::str_of(a) == crate::strings::str_of(b),
            (t, u) if t == u => eq_obj(a, b),
            _ => false,
        }
    }
}

/// Shared insert used by both `set_new` and `set_add_item`. Returns `true`
/// only when a new key was appended. The Vec stays in first-occurrence order;
/// the hash bucket is only a candidate filter — every candidate is still
/// verified with the original `set_key_eq`, so canonical-key collisions cannot
/// change dedup results.
fn set_insert(data: &mut SeqData, key: u64) -> bool {
    if let Some(k) = set_key(key) {
        if let Some(index) = data.index.as_mut() {
            let found = index
                .get(&k)
                .map_or(false, |bucket| bucket.iter().any(|&i| set_key_eq(data.items[i], key)));
            if found {
                return false;
            }
            let i = data.items.len();
            data.items.push(key);
            index.entry(k).or_default().push(i);
            return true;
        }
    }
    // Legacy path: special keys and sets already tainted by one. Bool/NaN
    // cross-type equality is non-transitive, so a scan is the only exact
    // way to preserve the stored set.
    if data.items.iter().any(|p| set_key_eq(*p, key)) {
        return false;
    }
    data.items.push(key);
    if set_key(key).is_none() {
        // Once a special key is stored, every later op must scan: its equality
        // reaches across all Int/Float values and cannot be bucketed.
        data.index = None;
    }
    true
}

/// VM `collections::set` dedups through `KeyMap::try_insert`: the first
/// occurrence of an equivalent key wins and insertion order is preserved.
pub(crate) fn set_new(items: Vec<u64>) -> u64 {
    let mut data = SeqData {
        items: Vec::with_capacity(items.len()),
        index: Some(HashMap::new()),
    };
    for item in items {
        set_insert(&mut data, item);
    }
    seq_new(TAG_SET, data)
}

/// W-2026-11-28-NRT-06: in-place `set.add`, reached from the existing
/// `("set", "add")` `unrt_call_native` dispatch (no new C ABI symbol).
///
/// Reuses the same `set_key_eq` as `set_new`/`set_get` (VM `KeyMap::try_insert`
/// semantics: first occurrence wins) and returns `true` only when a key was
/// actually inserted, matching `collections::dict_add_item` in the VM's
/// `set_add`. The mirrored length in `NObj.b` is kept in sync so `set.len`
/// and `unrt_len` stay correct after an add.
pub(crate) fn set_add_item(set: u64, key: u64) -> bool {
    if unsafe { obj(set).tag } != TAG_SET {
        return false;
    }
    with_seq_data(set, |data| {
        if !set_insert(data, key) {
            return false;
        }
        let len = data.items.len() as i64;
        // Same nesting as `unrt_list_push`: the length mirror is updated
        // while the cell is still locked, so concurrent adds to the same
        // handle cannot leave a stale `b` behind.
        with_obj_mut(set, |o| o.b = len);
        true
    })
}

/// W-2026-11-28-NRT-06: `set.contains`, reached from the existing
/// `("set", "contains")` `unrt_call_native` dispatch. Uses the same key
/// equality as `set.add`, matching the VM's `map_contains`.
pub(crate) fn set_contains_item(set: u64, key: u64) -> bool {
    if unsafe { obj(set).tag } != TAG_SET {
        return false;
    }
    with_seq_data(set, |data| {
        if let (Some(k), Some(index)) = (set_key(key), data.index.as_ref()) {
            return index
                .get(&k)
                .map_or(false, |bucket| bucket.iter().any(|&i| set_key_eq(data.items[i], key)));
        }
        data.items.iter().any(|p| set_key_eq(*p, key))
    })
}

pub(crate) fn int_of(p: u64) -> i64 {
    unsafe { if obj(p).tag == 0 { obj(p).a } else { 0 } }
}
pub(crate) fn float_of(p: u64) -> f64 {
    unsafe {
        if obj(p).tag == 1 {
            f64::from_bits(obj(p).a as u64)
        } else {
            0.0
        }
    }
}
pub(crate) fn bool_of(p: u64) -> bool {
    unsafe { obj(p).tag == 2 && obj(p).a != 0 }
}
pub(crate) fn cmp_obj(a: u64, b: u64) -> std::cmp::Ordering {
    unsafe {
        let (x, y) = (obj(a), obj(b));
        match (x.tag, y.tag) {
            (0, 0) | (2, 2) => x.a.cmp(&y.a),
            (1, 1) => f64::from_bits(x.a as u64)
                .partial_cmp(&f64::from_bits(y.a as u64))
                .unwrap_or(std::cmp::Ordering::Equal),
            (0, 1) => (x.a as f64)
                .partial_cmp(&f64::from_bits(y.a as u64))
                .unwrap_or(std::cmp::Ordering::Equal),
            (1, 0) => f64::from_bits(x.a as u64)
                .partial_cmp(&(y.a as f64))
                .unwrap_or(std::cmp::Ordering::Equal),
            (6, 6) => crate::strings::str_of(a).cmp(crate::strings::str_of(b)),
            // Bytes (tag 13) and the legacy List<Int> bytes value (tag 3)
            // compare by content. A non-byte List is never equal to bytes.
            (13, 13) | (13, 3) | (3, 13) => crate::bytes_native::bytes_cmp(a, b)
                .unwrap_or(std::cmp::Ordering::Less),
            _ => std::cmp::Ordering::Equal,
        }
    }
}
pub(crate) fn eq_obj(a: u64, b: u64) -> bool {
    unsafe {
        let (x, y) = (obj(a), obj(b));
        match (x.tag, y.tag) {
            (13, _) | (_, 13) => {
                crate::bytes_native::bytes_cmp(a, b) == Some(std::cmp::Ordering::Equal)
            }
            // The VM's `list_binop` compares List payloads element-wise even
            // when their type names differ (`bytes` vs `list`). This keeps
            // `unrt_obj_eq` byte-identical for both bytes representations.
            (3, 3) => {
                let left = crate::list::with_list(a, |v| v.clone());
                let right = crate::list::with_list(b, |v| v.clone());
                left.len() == right.len()
                    && left.iter().zip(right.iter()).all(|(x, y)| eq_obj(*x, *y))
            }
            _ => cmp_obj(a, b) == std::cmp::Ordering::Equal,
        }
    }
}
/// Element stringification shared by tags 14/15. The VM's
/// `collections::tup_to_str` / `set_to_str` map `obj::display` over the
/// elements and join with ", " — unlike `list_to_str`, they do **not** quote
/// Str elements (`("a", 1)` prints as `(a, 1)` in `un run`).
fn display_seq(p: u64, open: char, close: char) -> String {
    // Snapshot under the lock, then release before recursing into `display`
    // (a nested Tuple/Set would otherwise try to lock its own cell here).
    let items = with_seq_items(p, |v| v.clone());
    let parts: Vec<String> = items.iter().map(|v| display(*v)).collect();
    format!("{}{}{}", open, parts.join(", "), close)
}

pub(crate) fn display(p: u64) -> String {
    unsafe {
        match obj(p).tag {
            0 => obj(p).a.to_string(),
            1 => fmt_double(f64::from_bits(obj(p).a as u64)),
            2 => {
                if obj(p).a != 0 {
                    "true".into()
                } else {
                    "false".into()
                }
            }
            3 => {
                // Snapshot before recursing into `display` on the elements.
                let elems = crate::list::with_list(p, |v| v.clone());
                let parts: Vec<String> = elems.iter().map(|v| {
                    if obj(*v).tag == 6 {
                        format!("'{}'", display(*v))
                    } else {
                        display(*v)
                    }
                }).collect();
                format!("[{}]", parts.join(", "))
            }
            4 => "none".into(),
            5 | 10 => {
                let (ptr, len) = (obj(p).a as *const u8, obj(p).b as usize);
                String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).into_owned()
            }
            6 => crate::strings::str_of(p).clone(),
            7 => crate::dict::display_dict(p),
            8 => crate::closure::display_closure(p),
            9 => crate::class::display_instance(p),
            11 => "http_client".into(),
            12 => "web_socket".into(),
            13 => crate::bytes_native::display_bytes(p),
            14 => display_seq(p, '(', ')'),
            15 => display_seq(p, '{', '}'),
            _ => "value".into(),
        }
    }
}
/// Deliberately duplicated from the VM's `runtime::prims::fmt_double` so this
/// runtime stays independent of `libunvm`. Keep both implementations — and
/// both parity tests — in lockstep; this is a replica, not a shared crate.
pub(crate) fn fmt_double(v: f64) -> String {
    if v.is_nan() { return "NaN".to_string(); }
    if v.is_infinite() { return if v > 0.0 { "∞".to_string() } else { "-∞".to_string() }; }
    if v == 0.0 { return if v.is_sign_negative() { "-0".to_string() } else { "0".to_string() }; }
    let neg = v < 0.0;
    let abs = v.abs();
    let sci = format!("{abs:e}");
    let (mant, exp) = match sci.split_once('e') {
        Some((m, e)) => (m, e.parse::<i64>().unwrap_or(0)),
        None => (sci.as_str(), 0),
    };
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let body = if exp >= 17 || exp <= -5 {
        let sign = if exp < 0 { "-" } else { "+" };
        let ae = exp.unsigned_abs();
        let pad = if ae < 10 { format!("0{ae}") } else { ae.to_string() };
        if digits.len() <= 1 {
            format!("{digits}E{sign}{pad}")
        } else {
            format!("{}.{}E{sign}{pad}", &digits[..1], &digits[1..])
        }
    } else {
        format!("{abs}")
    };
    if neg { format!("-{body}") } else { body }
}

/// Build an error object with an owned message. Callers may pass `format!`
/// results; leaking the string is safe because the process is short-lived.
pub(crate) fn err(msg: &str) -> u64 {
    let leaked: &'static str = Box::leak(msg.to_string().into_boxed_str());
    unsafe { alloc(NObj { tag: 5, a: leaked.as_ptr() as i64, b: leaked.len() as i64 }) }
}
/// Normalize a thrown payload into a tag-5 Error object.
///
/// `throw("msg")` parks the *payload* (often a Str handle) in the task-local
/// pending cell; `emit_error_gate` only recognizes tag 5/10 objects. The opt-in
/// parallel wait bridge calls this before handing a worker error to the
/// waiter's gate so the error is dispatched exactly like a direct call.
pub(crate) fn ensure_error_obj(p: u64) -> u64 {
    if p == 0 {
        return 0;
    }
    // Raw small integers are never object handles (real handles are heap
    // pointers or entries in the immutable small-int table at high addresses).
    if p < 16384 {
        return err(&p.to_string());
    }
    match unsafe { obj(p).tag } {
        5 | 10 => p,
        _ => err(&display(p)),
    }
}

/// Uncatchable panic: like an error but printed without source location/trace.
pub(crate) fn panic_err(msg: &str) -> u64 {
    let leaked: &'static str = Box::leak(msg.to_string().into_boxed_str());
    unsafe { alloc(NObj { tag: 10, a: leaked.as_ptr() as i64, b: leaked.len() as i64 }) }
}

#[no_mangle]
pub extern "C" fn unrt_init() {}
#[no_mangle]
pub extern "C" fn unrt_flush_stdout() {
    let _ = std::io::stdout().flush();
}

// ---- Stored collection values (Task 3) -----------------------------------
//
// A published collection element carries both representations: the canonical
// 128-bit word used by the new `_v128` ABI and the legacy boxed handle used by
// the still-live `u64` ABI (and by generated code until Task 8). Both fields are
// immutable after publication, so an `Acquire` load of the containing snapshot
// yields a word that cannot mix lanes from two writes (D-107).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StoredValue {
    pub(crate) word: Value128,
    pub(crate) handle: u64,
}

/// Canonical word for a boxed handle. Scalars are decoded from the immutable
/// boxed object; heap handles are carried verbatim in a pointer-tagged word.
pub(crate) fn value_from_obj(p: u64) -> Value128 {
    if p == 0 {
        return Value128::ptr(0);
    }
    unsafe {
        match obj(p).tag {
            0 => Value128::int(obj(p).a),
            1 => Value128::float(f64::from_bits(obj(p).a as u64)),
            2 => Value128::boolean(obj(p).a != 0),
            4 => Value128::none(),
            // Errors (and uncatchable panics) stay heap objects; only the tag
            // moves into the word, matching the spec's error decision.
            5 | 10 => Value128::err(p),
            _ => Value128::ptr(p),
        }
    }
}

/// Boxed handle for a canonical word; inverse of `value_from_obj` up to
/// allocation identity (small ints are interned by `unrt_obj_int`).
pub(crate) fn obj_from_value(v: Value128) -> u64 {
    match v.tag() {
        TAG_INT => unrt_obj_int(v.as_i64()),
        TAG_FLOAT => unrt_obj_float(v.as_f64()),
        TAG_BOOL => unrt_obj_bool(v.as_i64()),
        TAG_NONE => unrt_obj_none(),
        TAG_PTR | TAG_ERR => v.as_ptr(),
        _ => 0,
    }
}

pub(crate) fn stored_from_obj(p: u64) -> StoredValue {
    StoredValue { word: value_from_obj(p), handle: p }
}

pub(crate) fn stored_from_value(v: Value128) -> StoredValue {
    StoredValue { word: v, handle: obj_from_value(v) }
}

/// Shared immutable None word for class fields that have not been written.
pub(crate) fn stored_none() -> &'static StoredValue {
    static S: OnceLock<StoredValue> = OnceLock::new();
    S.get_or_init(|| stored_from_obj(unrt_obj_none()))
}

// Field/element slots store an atomic pointer to an immutable `StoredValue`.
// Hot loop bodies write small ints constantly; share pre-built words so a
// store does not need an allocation (mirrors `SMALL_INT_OBJS` above).
static STORED_SMALL_INTS: OnceLock<Vec<StoredValue>> = OnceLock::new();
fn small_stored(v: i64) -> &'static StoredValue {
    // Pointer-to-integer casts are not allowed in const eval, so the table is
    // initialised once at runtime from the immutable small-int object array.
    let table = STORED_SMALL_INTS.get_or_init(|| {
        (0..SMALL_INTS)
            .map(|i| StoredValue {
                word: Value128::int(i),
                handle: std::ptr::addr_of!(SMALL_INT_OBJS[i as usize]) as u64,
            })
            .collect()
    });
    &table[v as usize]
}

/// Pointer to an immutable stored value derived from a legacy handle.
pub(crate) fn stored_ptr_from_obj(p: u64) -> &'static StoredValue {
    let v = value_from_obj(p);
    if v.tag() == TAG_INT && (0..SMALL_INTS).contains(&v.as_i64()) {
        return small_stored(v.as_i64());
    }
    if v == Value128::none() {
        return stored_none();
    }
    Box::leak(Box::new(StoredValue { word: v, handle: p }))
}

/// Pointer to an immutable stored value derived from a canonical word.
pub(crate) fn stored_ptr_from_value(v: Value128) -> &'static StoredValue {
    if v.tag() == TAG_INT && (0..SMALL_INTS).contains(&v.as_i64()) {
        return small_stored(v.as_i64());
    }
    if v == Value128::none() {
        return stored_none();
    }
    Box::leak(Box::new(stored_from_value(v)))
}

// ---- Value128 scalar bridges (Task 2) ------------------------------------
//
// Additive migration: these are the new two-lane scalar factories that carry
// the canonical ABI names used after the old `u64` surface is removed in Task
// 8. The `unrt_obj_*` functions below remain `#[no_mangle] extern "C"` with
// their original signatures: one C symbol cannot carry two signatures, so
// both cannot own the same name during the transition. The Value128-accepting
// forms of the two scalar box converters therefore use distinct `_v128`
// names until cutover. Callers on the generated-code side switch in Task 4.

/// Full-range Int value word — no heap box and no overflow fallback.
#[no_mangle]
pub extern "sysv64" fn unrt_int(v: i64) -> Value128 {
    Value128::int(v)
}
/// Float value word carrying the exact `f64` bit pattern (NaN / `-0.0` / ±Inf).
#[no_mangle]
pub extern "sysv64" fn unrt_float(v: f64) -> Value128 {
    Value128::float(v)
}
/// Bool value word (`hi` is `0` or `1`, matching the old `unrt_obj_bool`).
#[no_mangle]
pub extern "sysv64" fn unrt_bool(v: i64) -> Value128 {
    Value128::boolean(v != 0)
}
/// None value word; carries no payload.
#[no_mangle]
pub extern "sysv64" fn unrt_none() -> Value128 {
    Value128::none()
}
/// Value128-accepting form of `unrt_obj_int`: converts the new word back into
/// a legacy boxed handle for consumers not yet migrated. Errors stay heap
/// objects; only the tag numbers move, so this only reads the Int payload.
#[no_mangle]
pub extern "sysv64" fn unrt_obj_int_v128(v: Value128) -> u64 {
    unrt_obj_int(v.as_i64())
}
/// Value128-accepting form of `unrt_obj_float`; bit-exact, like its legacy
/// counterpart.
#[no_mangle]
pub extern "sysv64" fn unrt_obj_float_v128(v: Value128) -> u64 {
    unrt_obj_float(v.as_f64())
}

#[no_mangle]
pub extern "C" fn unrt_obj_none() -> u64 {
    unsafe { alloc(NObj { tag: 4, a: 0, b: 0 }) }
}
#[no_mangle]
pub extern "C" fn unrt_obj_int(v: i64) -> u64 {
    // Small integers are immutable and extremely common (loop indices, list
    // fills, dict keys). Return a pointer into the pre-built static array:
    // one bounds check and a multiply-add, no synchronization or allocation.
    if (0..SMALL_INTS).contains(&v) {
        return std::ptr::addr_of!(SMALL_INT_OBJS[v as usize]) as u64;
    }
    unsafe { alloc(NObj { tag: 0, a: v, b: 0 }) }
}
#[no_mangle]
pub extern "C" fn unrt_obj_float(v: f64) -> u64 {
    unsafe { alloc(NObj { tag: 1, a: v.to_bits() as i64, b: 0 }) }
}
#[no_mangle]
pub extern "C" fn unrt_obj_bool(v: i64) -> u64 {
    unsafe { alloc(NObj { tag: 2, a: if v != 0 { 1 } else { 0 }, b: 0 }) }
}
#[no_mangle]
pub extern "C" fn unrt_int_from_obj(p: u64) -> i64 {
    int_of(p)
}
#[no_mangle]
pub extern "C" fn unrt_float_from_obj(p: u64) -> f64 {
    float_of(p)
}
#[no_mangle]
pub extern "C" fn unrt_bool_from_obj(p: u64) -> i64 {
    if bool_of(p) { 1 } else { 0 }
}
#[no_mangle]
pub extern "C" fn unrt_obj_eq(a: u64, b: u64) -> i64 {
    if eq_obj(a, b) { 1 } else { 0 }
}
#[no_mangle]
pub extern "C" fn unrt_obj_is_panic(p: u64) -> i64 {
    if unsafe { obj(p).tag == 10 } { 1 } else { 0 }
}

#[no_mangle]
pub extern "C" fn unrt_obj_is_err(p: u64) -> i64 {
    // Panics (tag 10) are uncatchable, matching the VM's `obj::is_err`.
    if unsafe { obj(p).tag == 5 } { 1 } else { 0 }
}

/// ABI name of a value (exact match, no inheritance): mirrors the VM's
/// `obj::type_name` for the NRT-representable types — scalar tags map to
/// their primitive names and tag-9 instances to their registered class name.
/// Used by class/variant patterns (`Pattern::Class`/`Pattern::Variant`), which
/// the VM also matches by exact type name.
#[no_mangle]
pub extern "C" fn unrt_obj_type_name(value: u64, name_ptr: *const u8, name_len: usize) -> i64 {
    if value == 0 {
        return 0;
    }
    let name = name_of_cstr(name_ptr, name_len);
    let tag = unsafe { obj(value).tag };
    if tag == 9 {
        let matched = crate::class::class_name(unsafe { obj(value).a as usize }) == Some(name.as_str());
        return matched as i64;
    }
    let matched = match name.as_str() {
        "int" => tag == 0,
        "float" => tag == 1,
        "bool" => tag == 2,
        "list" => tag == 3,
        "none" => tag == 4,
        "str" => tag == 6,
        "dict" => tag == 7,
        // TD-54: the general Await path's WAITGUARD probes `func` on the
        // operand. A flow future is tag 16 (not a tag-8 closure), so without
        // this arm `wait pool_future` was rejected with `'wait' requires
        // Future`. `native::type_name_of` still returns "future", so `type()`
        // and `repr()` are unchanged. This is only the exact-name ABI used by
        // WAITGUARD/class patterns; `unrt_is` below is deliberately untouched.
        "func" => tag == 8 || crate::native::is_flow_future(value),
        "bytes" => tag == 13,
        "tuple" => tag == 14,
        "set" => tag == 15,
        _ => false,
    };
    matched as i64
}

/// Boxed field at a class instance's `index` (0-based), or 0 when the value
/// is not an instance or the index is out of range — mirrors the VM's
/// `collections::all_names(o).get(index)` lookup used by `Pattern::Fields`.
#[no_mangle]
pub extern "C" fn unrt_obj_field_at(value: u64, index: i64) -> u64 {
    if value == 0 || index < 0 {
        return 0;
    }
    let p = unsafe { obj(value) };
    if p.tag != 9 {
        return 0;
    }
    // Borrow the field words under the arena lock; no snapshot allocation on
    // this pattern-matching hot path. Out-of-range keeps the existing 0.
    crate::class::with_instance_fields(value, |fields| {
        fields.get(index as usize).copied().unwrap_or(0)
    })
}

/// User `__is__` dispatch for type patterns, mirroring the VM's `obj_is`
/// (the `try_method(o, "__is__", ..)` path): returns the method's result when
/// the instance carries an `__is__` member, else None.
fn user_is(value: u64, _name: &str) -> Option<i64> {
    // Only class instances carry methods. On scalars `a` is the value itself
    // (or the float bit pattern), so Int(0)/Bool(false) would alias class id 0
    // and wrongly dispatch that class's `__is__` with a non-instance `self`.
    if unsafe { obj(value).tag } != 9 {
        return None;
    }
    let id = unsafe { obj(value).a as usize };
    let registry = crate::class::classes()?;
    let class = registry.get(id)?;
    let method = class.methods.iter().find(|m| m.name == "__is__")?;
    let mut args = [0u64; 9];
    args[0] = value;
    let raw = crate::class::call_native_at(
        method.ptr,
        &method.param_kinds[..method.kinds_len],
        &args[..],
        method.ret_kind,
    );
    Some(bool_of(crate::class::box_return(raw, method.ret_kind)) as i64)
}

/// ARC-00: one new ABI symbol for bare type-name patterns (`Pattern::Type`).
/// Mirrors the VM's `is_obj` for the runtime types NRT can represent: scalar
/// tags map to their primitive type names, `any`/`obj` accept every value,
/// tag-9 instances match a registered class name in their inheritance chain,
/// and a user-defined `__is__` member dispatches first (like the VM).
#[no_mangle]
pub extern "C" fn unrt_type_is(value: u64, name_ptr: *const u8, name_len: usize) -> i64 {
    if value == 0 {
        return 0;
    }
    let name = name_of_cstr(name_ptr, name_len);
    if name == "any" || name == "obj" {
        return 1;
    }
    if let Some(result) = user_is(value, &name) {
        return result;
    }
    let tag = unsafe { obj(value).tag };
    let matched = match name.as_str() {
        "int" => tag == 0,
        "float" => tag == 1,
        "bool" => tag == 2,
        "list" => tag == 3,
        "none" => tag == 4,
        "str" => tag == 6,
        "dict" => tag == 7,
        "func" => tag == 8,
        "bytes" => tag == 13,
        "tuple" => tag == 14,
        "set" => tag == 15,
        // NRT has no first-class iterator object.
        "iter" => false,
        _ => {
            if tag == 9 {
                crate::class::class_chain_accepts(unsafe { obj(value).a as usize }, &name)
            } else {
                false
            }
        }
    };
    if matched { 1 } else { 0 }
}

// ---- Task 7 object/type probes --------------------------------------------
//
// Additive `_v128` siblings of the boxed scalar accessors, equality/type
// probes and field reader. Each decodes an incoming word to a legacy handle
// for the duration of the call only (D-110 borrow-only contract); NRT heap
// objects are leaked, so a decoded handle cannot outlive its source word.

#[no_mangle]
pub extern "sysv64" fn unrt_int_from_obj_v128(v: Value128) -> i64 {
    unrt_int_from_obj(obj_from_value(v))
}

#[no_mangle]
pub extern "sysv64" fn unrt_float_from_obj_v128(v: Value128) -> f64 {
    unrt_float_from_obj(obj_from_value(v))
}

#[no_mangle]
pub extern "sysv64" fn unrt_bool_from_obj_v128(v: Value128) -> i64 {
    unrt_bool_from_obj(obj_from_value(v))
}

#[no_mangle]
pub extern "sysv64" fn unrt_obj_eq_v128(a: Value128, b: Value128) -> i64 {
    unrt_obj_eq(obj_from_value(a), obj_from_value(b))
}

#[no_mangle]
pub extern "sysv64" fn unrt_obj_is_panic_v128(v: Value128) -> i64 {
    unrt_obj_is_panic(obj_from_value(v))
}

#[no_mangle]
pub extern "sysv64" fn unrt_obj_is_err_v128(v: Value128) -> i64 {
    unrt_obj_is_err(obj_from_value(v))
}

#[no_mangle]
pub extern "sysv64" fn unrt_obj_type_name_v128(
    value: Value128,
    name_ptr: *const u8,
    name_len: usize,
) -> i64 {
    unrt_obj_type_name(obj_from_value(value), name_ptr, name_len)
}

#[no_mangle]
pub extern "sysv64" fn unrt_obj_field_at_v128(value: Value128, index: i64) -> Value128 {
    value_from_obj(unrt_obj_field_at(obj_from_value(value), index))
}

#[no_mangle]
pub extern "sysv64" fn unrt_type_is_v128(
    value: Value128,
    name_ptr: *const u8,
    name_len: usize,
) -> i64 {
    unrt_type_is(obj_from_value(value), name_ptr, name_len)
}

fn name_of_cstr(ptr: *const u8, len: usize) -> String {
    if ptr.is_null() || len == 0 {
        return String::new();
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .unwrap_or_default()
}
#[no_mangle]
pub extern "C" fn unrt_take_error() -> u64 {
    // Same three operations as before (clear depth, clear site, take+reset the
    // pending error), now on this task's thread-local state.
    crate::trace::take_error()
}
#[no_mangle]
pub extern "C" fn unrt_write_error(e: u64) -> u64 {
    crate::trace::pending_error_set(e);
    0
}
#[no_mangle]
pub extern "C" fn unrt_dump_uncaught() -> ! {
    // Snapshot first so the pending error handle survives in the snapshot;
    // resetting the task-local cell afterwards mirrors the old `swap(0, ..)`.
    // Frame/site bytes are identical because nothing mutates them in between.
    let snap = crate::trace::snapshot();
    crate::trace::pending_error_take();
    crate::trace::dump_uncaught_from(&snap)
}
#[no_mangle]
pub extern "C" fn unrt_make_int_div_zero() -> u64 {
    err("int division by zero")
}
#[no_mangle]
pub extern "C" fn unrt_make_mod_zero_panic() -> u64 {
    panic_err("Attempted to divide by zero.")
}
#[no_mangle]
pub extern "C" fn unrt_make_math_expected_pos() -> u64 {
    err("expected value greater than 0")
}
#[no_mangle]
pub extern "C" fn unrt_make_math_sqrt_neg() -> u64 {
    err("cannot compute sqrt of a negative number")
}

// ---- Task 7 error bridges --------------------------------------------------
//
// Errors remain heap objects (spec's error decision); the value word carries
// only their handle. The borrowed word is decoded inside the call and never
// persisted (D-110).

#[no_mangle]
pub extern "sysv64" fn unrt_take_error_v128() -> Value128 {
    value_from_obj(unrt_take_error())
}

#[no_mangle]
pub extern "sysv64" fn unrt_write_error_v128(e: Value128) -> Value128 {
    value_from_obj(unrt_write_error(obj_from_value(e)))
}

#[no_mangle]
pub extern "sysv64" fn unrt_make_int_div_zero_v128() -> Value128 {
    Value128::err(unrt_make_int_div_zero())
}

#[no_mangle]
pub extern "sysv64" fn unrt_make_mod_zero_panic_v128() -> Value128 {
    Value128::err(unrt_make_mod_zero_panic())
}

#[no_mangle]
pub extern "sysv64" fn unrt_make_math_expected_pos_v128() -> Value128 {
    Value128::err(unrt_make_math_expected_pos())
}

#[no_mangle]
pub extern "sysv64" fn unrt_make_math_sqrt_neg_v128() -> Value128 {
    Value128::err(unrt_make_math_sqrt_neg())
}

/// Replica of `collections::tup_get_item`: negative indices wrap once, then
/// out-of-range is the VM's exact error.
pub(crate) fn tuple_get(tup: u64, idx: i64) -> u64 {
    if unsafe { obj(tup).tag } != TAG_TUP { return err("tuple get expects a tuple"); }
    with_seq_items(tup, |items| {
        let i = if idx < 0 { items.len() as i64 + idx } else { idx };
        if i >= 0 && (i as usize) < items.len() { items[i as usize] }
        else { err("tuple index out of range") }
    })
}

/// Replica of `collections::set_get_item`: returns the stored key handle or
/// the VM's `"key {k} not found in set"` error.
pub(crate) fn set_get(set: u64, key: u64) -> u64 {
    if unsafe { obj(set).tag } != TAG_SET { return err("set get expects a set"); }
    let found = with_seq_data(set, |data| {
        if let (Some(k), Some(index)) = (set_key(key), data.index.as_ref()) {
            return index.get(&k).and_then(|bucket| {
                bucket.iter().find(|&&i| set_key_eq(data.items[i], key)).map(|&i| data.items[i])
            });
        }
        data.items.iter().find(|p| set_key_eq(**p, key)).copied()
    });
    match found {
        Some(handle) => handle,
        None => err(&format!("key {} not found in set", display(key))),
    }
}

/// Minimal existing-ABI surface for tuple/set literals. Reached through
/// `unrt_call_native` — **no new `unrt_*` C symbol** is introduced:
///
///   ("tuple", "new", [list])        -> tuple handle (tag 14)
///   ("tuple", "get", [tuple, int])  -> element handle / error
///   ("tuple", "len", [tuple])       -> int handle
///   ("set",   "new", [list])        -> set handle (tag 15, deduped)
///   ("set",   "get", [set, key])    -> stored key handle / error
///   ("set",   "len", [set])         -> int handle
///
/// `new` takes an ordinary list handle (tag 3) produced by the existing
/// `unrt_list_from_elems` / `unrt_list_new` + `unrt_list_push` ABI, so CMP-05
/// can lower a tuple/set literal without any extra extern declaration.
pub(crate) fn collections_dispatch(module: &str, member: &str, args: &[u64]) -> Option<u64> {
    let list_elems = |p: u64| -> Option<Vec<u64>> {
        if unsafe { obj(p).tag } == 3 {
            Some(crate::list::with_list(p, |v| v.clone()))
        } else {
            None
        }
    };
    let seq_len_of = |tag: i64, p: u64| -> Option<u64> {
        if unsafe { obj(p).tag } == tag {
            Some(unrt_obj_int(unsafe { seq_len(p) }))
        } else {
            None
        }
    };
    let as_index = |p: u64| -> Option<i64> {
        unsafe { if obj(p).tag == 0 { Some(obj(p).a) } else { None } }
    };
    match (module, member, args) {
        ("tuple", "new", [src]) => Some(match list_elems(*src) {
            Some(items) => tuple_new(items),
            None => err("tuple new expects a list"),
        }),
        ("tuple", "get", [tup, idx]) => Some(match as_index(*idx) {
            Some(i) if unsafe { obj(*tup).tag } == TAG_TUP => tuple_get(*tup, i),
            Some(_) => err("tuple get expects a tuple"),
            None => err("tuple index must be int"),
        }),
        ("tuple", "len", [tup]) => Some(match seq_len_of(TAG_TUP, *tup) {
            Some(n) => n,
            None => err("tuple len expects a tuple"),
        }),
        ("set", "new", [src]) => Some(match list_elems(*src) {
            Some(items) => set_new(items),
            None => err("set new expects a list"),
        }),
        ("set", "get", [set, key]) => Some(if unsafe { obj(*set).tag } == TAG_SET {
            set_get(*set, *key)
        } else {
            err("set get expects a set")
        }),
        ("set", "len", [set]) => Some(match seq_len_of(TAG_SET, *set) {
            Some(n) => n,
            None => err("set len expects a set"),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        display, fmt_double, obj, set_add_item, set_contains_item, set_key_eq, set_new,
        tuple_new, unrt_obj_bool, unrt_obj_float, unrt_obj_int, with_seq_items, TAG_SET, TAG_TUP,
    };

    fn case(v: f64, expected: &str) {
        assert_eq!(fmt_double(v), expected, "{v}");
    }

    /// Mirror of `rust/src/runtime/prims.rs::tests::double_display_matches_reference`.
    /// If the VM's expected output changes, update both tests and both copies of
    /// `fmt_double` together — plain builds must stay byte-identical with `un run`.
    #[test]
    fn double_display_matches_vm_reference() {
        case(1.0, "1");
        case(1.5, "1.5");
        case(0.0, "0");
        case(-0.0, "-0");
        case(3.0, "3");
        case(1e14, "100000000000000");
        case(1e15, "1000000000000000");
        case(1e16, "10000000000000000");
        case(9.9e15, "9900000000000000");
        case(1.2345678901234567e16, "12345678901234568");
        case(1e17, "1E+17");
        case(1.2345678901234568e20, "1.2345678901234568E+20");
        case(1e-4, "0.0001");
        case(9.9e-5, "9.9E-05");
        case(1e-5, "1E-05");
        case(1.5e-10, "1.5E-10");
        case(1.0000000000000002, "1.0000000000000002");
        case(f64::INFINITY, "∞");
        case(f64::NEG_INFINITY, "-∞");
        case(f64::NAN, "NaN");
    }

    /// Mirrors `collections::tup_to_str` / `set_to_str` and the VM tests at
    /// `rust/src/runtime/collections/tests.rs:140,248` and
    /// `rust/src/runtime/iters/tests.rs:310` (Str elements are unquoted).
    #[test]
    fn tuple_set_display_matches_vm() {
        let ints = |v: &[i64]| v.iter().map(|n| unrt_obj_int(*n)).collect::<Vec<_>>();
        assert_eq!(display(tuple_new(ints(&[1, 2, 3]))), "(1, 2, 3)");
        assert_eq!(display(set_new(ints(&[1, 2, 3]))), "{1, 2, 3}");
        assert_eq!(
            display(tuple_new(vec![crate::strings::str_new("a".into()), unrt_obj_int(1)])),
            "(a, 1)",
        );
        assert_eq!(display(set_new(vec![crate::strings::str_new("a".into())])), "{a}");
        // KeyMap::try_insert semantics: first occurrence wins, order preserved.
        assert_eq!(display(set_new(ints(&[3, 1, 3, 2]))), "{3, 1, 2}");
        // VM `key_eq`: unrelated types stay distinct, numeric types compare
        // across Int/Float (`obj.rs:304` + `base_binop` fallback).
        assert_eq!(
            display(set_new(vec![unrt_obj_int(1), crate::strings::str_new("1".into())])),
            "{1, 1}",
        );
        assert_eq!(display(set_new(vec![unrt_obj_int(1), unrt_obj_float(1.0)])), "{1}");
        // VM prints a singleton tuple without a trailing comma.
        assert_eq!(display(tuple_new(vec![])), "()");
        assert_eq!(display(tuple_new(ints(&[7]))), "(7)");
        assert_eq!(display(set_new(vec![])), "{}");
        let inner = tuple_new(ints(&[1, 2]));
        assert_eq!(display(tuple_new(vec![inner])), "((1, 2))");
    }

    #[test]
    fn tuple_set_dispatch_via_existing_abi() {
        let src = crate::list::list_new(
            [1, 2, 3].iter().map(|n| unrt_obj_int(*n)).collect::<Vec<_>>(),
        );
        let tup = crate::native::unrt_call_native(
            b"tuple\0".as_ptr(), 5, b"new\0".as_ptr(), 3, [src].as_ptr(), 1,
        );
        assert_eq!(unsafe { obj(tup).tag }, TAG_TUP);
        assert_eq!(display(tup), "(1, 2, 3)");
        let set = crate::native::unrt_call_native(
            b"set\0".as_ptr(), 3, b"new\0".as_ptr(), 3, [src].as_ptr(), 1,
        );
        assert_eq!(unsafe { obj(set).tag }, TAG_SET);
        assert_eq!(display(set), "{1, 2, 3}");

        let got = crate::native::unrt_call_native(
            b"tuple\0".as_ptr(), 5, b"get\0".as_ptr(), 3,
            [tup, unrt_obj_int(-1)].as_ptr(), 2,
        );
        assert_eq!(display(got), "3");
        let got = crate::native::unrt_call_native(
            b"tuple\0".as_ptr(), 5, b"len\0".as_ptr(), 3, [tup].as_ptr(), 1,
        );
        assert_eq!(display(got), "3");
        let got = crate::native::unrt_call_native(
            b"set\0".as_ptr(), 3, b"len\0".as_ptr(), 3, [set].as_ptr(), 1,
        );
        assert_eq!(display(got), "3");
        let got = crate::native::unrt_call_native(
            b"set\0".as_ptr(), 3, b"get\0".as_ptr(), 3,
            [set, unrt_obj_int(2)].as_ptr(), 2,
        );
        assert_eq!(display(got), "2");
    }

    /// W-2026-11-28-NRT-06: the incremental set API uses only the existing
    /// `unrt_call_native` bridge — no new `unrt_*` symbol. `new` with no
    /// argument creates an empty set (the literal path still passes a list),
    /// `add` mutates in place and reports whether the key was new, and
    /// `contains` mirrors the VM's `map_contains`.
    #[test]
    fn set_add_contains_via_existing_abi() {
        let empty = crate::native::unrt_call_native(
            b"set\0".as_ptr(), 3, b"new\0".as_ptr(), 3,
            std::ptr::null(), 0,
        );
        assert_eq!(unsafe { obj(empty).tag }, TAG_SET);
        assert_eq!(display(empty), "{}");

        let call = |member: &[u8], args: &[u64]| {
            crate::native::unrt_call_native(
                b"set\0".as_ptr(), 3, member.as_ptr(), member.len(),
                args.as_ptr(), args.len(),
            )
        };
        assert_eq!(display(call(b"add", &[empty, unrt_obj_int(1)])), "true");
        assert_eq!(display(call(b"add", &[empty, unrt_obj_int(2)])), "true");
        // Duplicate add reports false and does not grow the set.
        assert_eq!(display(call(b"add", &[empty, unrt_obj_int(1)])), "false");
        assert_eq!(display(call(b"len", &[empty])), "2");

        assert_eq!(display(call(b"contains", &[empty, unrt_obj_int(1)])), "true");
        assert_eq!(display(call(b"contains", &[empty, unrt_obj_int(9)])), "false");
        assert_eq!(display(empty), "{1, 2}");

        // Key equality matches `set_new`: int/float numeric comparison and
        // Str-by-content both work for the incremental API too.
        assert_eq!(display(call(b"add", &[empty, unrt_obj_float(3.0)])), "true");
        assert_eq!(display(call(b"contains", &[empty, unrt_obj_int(3)])), "true");
        let s = crate::strings::str_new("k".into());
        assert_eq!(display(call(b"add", &[empty, s])), "true");
        assert_eq!(
            display(call(b"contains", &[empty, crate::strings::str_new("k".into())])),
            "true"
        );

        // Direct helpers (used by the dispatch arms) agree with the bridge.
        assert!(set_add_item(empty, unrt_obj_int(4)));
        assert!(!set_add_item(empty, unrt_obj_int(4)));
        assert!(set_contains_item(empty, unrt_obj_int(4)));
        assert!(!set_contains_item(empty, unrt_obj_int(40)));
    }

    /// W-2026-11-29-PERF-V5-SETHASH: the hash index must not change stored
    /// order, dedup results, or membership — including the cross-type cases
    /// that deliberately fall back to the legacy linear scan.
    #[test]
    fn set_hash_index_preserves_legacy_semantics() {
        let legacy = |src: Vec<u64>| {
            let mut unique: Vec<u64> = Vec::new();
            for it in src {
                if !unique.iter().any(|p| set_key_eq(*p, it)) {
                    unique.push(it);
                }
            }
            unique
        };

        // Large enough to exercise many distinct hash buckets and duplicates.
        let src: Vec<u64> = (0i64..200).map(|n| unrt_obj_int(n))
            .chain((0i64..200).map(|n| unrt_obj_int(n)))
            .collect();
        let s = set_new(src.clone());
        assert_eq!(with_seq_items(s, |v| v.clone()), legacy(src));
        for n in 0..200 {
            assert!(set_contains_item(s, unrt_obj_int(n)));
        }
        for n in 200..300 {
            assert!(!set_contains_item(s, unrt_obj_int(n)));
        }

        // Cross-type numeric and Str equality, plus the tainting keys.
        let mixed = vec![
            unrt_obj_int(1),
            unrt_obj_float(1.0),
            unrt_obj_float(-0.0),
            unrt_obj_int(0),
            unrt_obj_bool(1),
            crate::strings::str_new("k".into()),
            unrt_obj_float(f64::NAN),
            unrt_obj_int(2),
        ];
        let expected = legacy(mixed.clone());
        let s = set_new(mixed.clone());
        assert_eq!(with_seq_items(s, |v| v.clone()), expected);
        // Incremental adds must agree with literal dedup as well.
        let s2 = set_new(vec![]);
        for k in &mixed {
            set_add_item(s2, *k);
        }
        assert_eq!(with_seq_items(s2, |v| v.clone()), expected);
        for k in &mixed {
            assert!(set_contains_item(s, *k));
            assert!(set_contains_item(s2, *k));
        }

        // Canonical-key collisions beyond 2^53 must be resolved by verifying
        // each bucket candidate with `set_key_eq` (no false dedup).
        let big = vec![
            unrt_obj_int(9_007_199_254_740_993),
            unrt_obj_int(9_007_199_254_740_994),
            unrt_obj_float(9_007_199_254_740_992.0),
        ];
        let s3 = set_new(big.clone());
        assert_eq!(with_seq_items(s3, |v| v.clone()), legacy(big));
    }
}

/// `unrt_type_is` tests for the NRT inheritance-chain and user-`__is__`
/// semantics (D-097 §4). The NRT class registry is a process-global
/// `OnceLock`, so one `OnceLock<Fixture>` builds and freezes the whole fixture
/// exactly once and every test borrows it — no test may register after the
/// freeze. See the work report for the observed VM-vs-NRT semantic gap.
#[cfg(test)]
mod type_is_tests {
    use super::{unrt_obj_bool, unrt_obj_int, unrt_type_is};
    use crate::value::Value128;

    struct Fixture {
        child: u64,
        unrelated: u64,
        cycle_a: u64,
        custom: u64,
    }

    static FIXTURE: std::sync::OnceLock<Fixture> = std::sync::OnceLock::new();

    /// Bool return (kind 2): `call_native_at` reconstructs
    /// `extern "C" fn(u64) -> u64` with a single `self` handle argument.
    extern "C" fn is_always_true(_self_handle: u64) -> u64 {
        1
    }

    fn register(name: &str) -> i64 {
        let mut bytes = name.as_bytes().to_vec();
        bytes.push(0);
        crate::class::nrt_register_class(bytes.as_ptr(), name.len())
    }

    fn register_parent(class_id: i64, parent: &str) {
        let mut bytes = parent.as_bytes().to_vec();
        bytes.push(0);
        crate::class::nrt_register_class_parent(class_id, bytes.as_ptr(), parent.len());
    }

    fn new_instance(name: &str) -> u64 {
        let mut bytes = name.as_bytes().to_vec();
        bytes.push(0);
        let no_args = [0u64; 1];
        crate::class::unrt_class_new(bytes.as_ptr(), name.len(), no_args.as_ptr(), 0)
    }

    fn matches(value: u64, name: &str) -> bool {
        let mut bytes = name.as_bytes().to_vec();
        bytes.push(0);
        unrt_type_is(value, bytes.as_ptr(), name.len()) == 1
    }

    fn fixture() -> &'static Fixture {
        FIXTURE.get_or_init(|| {
            // Register the `__is__` carrier first so its id is 0. A primitive
            // whose `a` field is 0 (Int(0), Bool(false)) must still not pick up
            // that class's `__is__` — the non-instance guard is asserted below.
            let custom = register("NrtCustomIs");
            let _ = register("NrtBase");
            let child = register("NrtChild");
            let _ = register("NrtUnrelated");
            let cycle_a = register("NrtCycleA");
            let cycle_b = register("NrtCycleB");
            register_parent(child, "NrtBase");
            register_parent(cycle_a, "NrtCycleB");
            register_parent(cycle_b, "NrtCycleA"); // deliberate A -> B -> A cycle
            crate::class::nrt_register_method(
                custom,
                b"__is__\0".as_ptr(),
                6,
                is_always_true as *const () as usize,
                std::ptr::null(),
                0,
                2,
            );
            crate::class::nrt_freeze_classes();
            Fixture {
                child: new_instance("NrtChild"),
                unrelated: new_instance("NrtUnrelated"),
                cycle_a: new_instance("NrtCycleA"),
                custom: new_instance("NrtCustomIs"),
            }
        })
    }

    #[test]
    fn type_name_pattern_matches_exact_and_inherited_class() {
        let f = fixture();
        assert!(matches(f.child, "NrtChild"), "exact class name");
        assert!(matches(f.child, "NrtBase"), "base class via inheritance chain");
    }

    #[test]
    fn type_name_pattern_rejects_unrelated_class() {
        let f = fixture();
        assert!(!matches(f.child, "NrtUnrelated"));
        assert!(matches(f.unrelated, "NrtUnrelated"));
        assert!(!matches(f.unrelated, "NrtBase"));
    }

    #[test]
    fn user_is_method_is_dispatched_before_inheritance() {
        let f = fixture();
        // `__is__` returns true for every name, so it wins even though the
        // class chain has no match — same priority as the VM's try_method path.
        assert!(matches(f.custom, "NrtUnrelated"));
        assert!(matches(f.custom, "int"));
    }

    #[test]
    fn cyclic_inheritance_terminates_without_false_match() {
        let f = fixture();
        assert!(matches(f.cycle_a, "NrtCycleA"), "exact match still works");
        assert!(!matches(f.cycle_a, "NrtUnrelated"), "cycle must terminate");
    }

    #[test]
    fn non_instance_values_never_dispatch_user_is() {
        // Int(0) / Bool(false) have `a == 0`, which is class id 0 here. The
        // guard must keep the `__is__` method on that class from being called
        // with a non-instance `self`.
        let _ = fixture();
        assert!(!matches(unrt_obj_int(0), "NrtUnrelated"));
        assert!(!matches(unrt_obj_bool(0), "NrtUnrelated"));
    }

    /// Task 7 class batch: constructor and method-call argument arrays are
    /// word arrays; the receiver/instance handle stays an opaque `u64`.
    #[test]
    fn task7_class_v128_bridges_roundtrip() {
        let f = fixture();
        let name = b"NrtCustomIs\0";
        let no_args: [Value128; 0] = [];
        let instance = crate::class::unrt_class_new_v128(name.as_ptr(), 11, no_args.as_ptr(), 0);
        assert_eq!(instance.tag(), crate::value::TAG_PTR);
        assert_eq!(unsafe { crate::obj::obj(instance.as_ptr()).tag }, 9);

        let method = b"__is__\0";
        assert_eq!(
            crate::class::unrt_method_call_v128(
                f.custom, method.as_ptr(), 6, no_args.as_ptr(), 0
            ),
            Value128::boolean(true)
        );
    }
}

/// W-2026-11-26-P02B: direct tests of the A-04/A-07 safe guard APIs. Values,
/// tags and handles are unchanged from the pre-conversion `&'static mut`
/// implementation; the only difference is that no mutable reference escapes.
#[cfg(test)]
mod p02b_guard_tests {
    use super::*;
    use std::thread;

    #[test]
    fn a04_with_obj_mut_updates_word_without_escaping_reference() {
        let p = unrt_obj_int(123_456); // outside the immutable small-int window
        assert_eq!(unsafe { obj(p).a }, 123_456);
        with_obj_mut(p, |o| {
            o.a += 1;
            o.b = 7;
        });
        let o = unsafe { obj(p) };
        assert_eq!(o.tag, 0, "tag is unchanged");
        assert_eq!(o.a, 123_457);
        assert_eq!(o.b, 7);
        // A-08 invariant: small integers remain immutable.
        let small = unrt_obj_int(5);
        assert_eq!(unsafe { obj(small).a }, 5);
    }

    #[test]
    fn a04_with_obj_mut_serializes_concurrent_writers() {
        let p = unrt_obj_int(1_000_000);
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let p = p;
                thread::spawn(move || {
                    for _ in 0..500 {
                        with_obj_mut(p, |o| o.a += 1);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(unsafe { obj(p).a }, 1_002_000, "no lost updates");
    }

    #[test]
    fn a07_with_seq_items_preserves_tuple_and_set_values() {
        let tup = tuple_new(vec![unrt_obj_int(1), unrt_obj_int(2), unrt_obj_int(3)]);
        assert_eq!(unsafe { obj(tup).tag }, TAG_TUP);
        assert_eq!(unsafe { seq_len(tup) }, 3);
        assert_eq!(with_seq_items(tup, |v| v.clone()).len(), 3);
        assert_eq!(display(tup), "(1, 2, 3)");
        assert_eq!(int_of(tuple_get(tup, -1)), 3);

        // Set dedup keeps first occurrence; the safe API reads the same words.
        let set = set_new(vec![unrt_obj_int(3), unrt_obj_int(1), unrt_obj_int(3)]);
        assert_eq!(unsafe { obj(set).tag }, TAG_SET);
        assert_eq!(with_seq_items(set, |v| v.clone()).len(), 2);
        assert_eq!(display(set), "{3, 1}");
        assert_eq!(int_of(set_get(set, unrt_obj_int(1))), 1);
    }

    #[test]
    fn a07_with_seq_items_allows_concurrent_reads() {
        let tup = tuple_new(vec![unrt_obj_int(7), unrt_obj_int(8)]);
        let threads: Vec<_> = (0..4)
            .map(|_| {
                thread::spawn(move || {
                    (display(tup), int_of(tuple_get(tup, 1)), with_seq_items(tup, |v| v.len()))
                })
            })
            .collect();
        for t in threads {
            assert_eq!(t.join().unwrap(), ("(7, 8)".to_string(), 8, 2));
        }
    }
}

/// Task 7 strings/object-probes batch: every probe must see the same value
/// through a `Value128` word as through the untouched legacy `u64` handle.
#[cfg(test)]
mod task7_probe_tests {
    use super::*;

    #[test]
    fn scalar_probes_roundtrip_words() {
        for v in [i64::MIN, -1, 0, 7, i64::MAX] {
            let word = Value128::int(v);
            assert_eq!(unrt_int_from_obj_v128(word), v);
            // Boxed handles are freshly allocated outside the small-int cache;
            // compare the decoded scalar, not the allocation address.
            assert_eq!(int_of(unrt_obj_int_v128(word)), v);
        }
        for v in [-0.0f64, 1.5, f64::NAN] {
            let word = Value128::float(v);
            assert_eq!(unrt_float_from_obj_v128(word).to_bits(), v.to_bits());
            assert_eq!(float_of(unrt_obj_float_v128(word)).to_bits(), v.to_bits());
        }
        assert_eq!(unrt_bool_from_obj_v128(Value128::boolean(true)), 1);
        assert_eq!(unrt_bool_from_obj_v128(Value128::boolean(false)), 0);
        assert_eq!(unrt_obj_eq_v128(Value128::int(7), Value128::int(7)), 1);
        assert_eq!(unrt_obj_eq_v128(Value128::int(7), Value128::int(8)), 0);

        let name = b"int\0";
        assert_eq!(unrt_obj_type_name_v128(Value128::int(7), name.as_ptr(), 3), 1);
        assert_eq!(unrt_type_is_v128(Value128::int(7), name.as_ptr(), 3), 1);
        let is_err = unrt_obj_is_err_v128(Value128::err(err("boom")));
        assert_eq!(is_err, 1);
    }

    #[test]
    fn field_probe_returns_none_for_non_instance() {
        assert_eq!(
            unrt_obj_field_at_v128(Value128::int(7), 0),
            Value128::ptr(0)
        );
    }

    /// Task 7 error batch: the pending-error cell is task-local, so the test
    /// clears it at the end just like the runtime's normal error gate.
    #[test]
    fn error_v128_bridges_roundtrip() {
        let word = unrt_make_int_div_zero_v128();
        assert_eq!(word.tag(), TAG_ERR);
        assert_eq!(display(word.as_ptr()), "int division by zero");
        assert_eq!(unrt_write_error_v128(word), Value128::ptr(0));

        let taken = unrt_take_error_v128();
        assert_eq!(taken.tag(), TAG_ERR);
        assert_eq!(display(taken.as_ptr()), "int division by zero");
        // A second take sees the reset cell.
        assert_eq!(unrt_take_error_v128(), Value128::ptr(0));

        for (word, expected) in [
            (unrt_make_mod_zero_panic_v128(), "Attempted to divide by zero."),
            (unrt_make_math_expected_pos_v128(), "expected value greater than 0"),
            (unrt_make_math_sqrt_neg_v128(), "cannot compute sqrt of a negative number"),
        ] {
            assert_eq!(word.tag(), TAG_ERR);
            assert_eq!(display(word.as_ptr()), expected);
        }
        unrt_take_error();
    }
}
