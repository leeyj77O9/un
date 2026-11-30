//! List operations.

use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
use std::sync::Arc;

use crate::obj::{
    alloc, cmp_obj, eq_obj, err, obj, obj_from_value, seq_len, stored_from_obj, stored_from_value,
    unrt_obj_float, unrt_obj_int, unrt_obj_none, value_from_obj, StoredValue, NObj,
};
use crate::value::{Value128, TAG_INT};

// D-107: the per-cell `Mutex<Vec<u64>>` is gone. A list's element vector is an
// **immutable published snapshot**: every element word is written once, then a
// fresh whole snapshot is published with a single `Release` CAS. Readers take
// one `Acquire` load and borrow the snapshot — no lock, no torn lanes, no
// `'static` alias to a mutable vector. `NObj.a` still mirrors the length as a
// hint; `NObj.b` is the opaque registry index, so the C handle stays `u64`.
struct ListSnapshot {
    elems: Vec<StoredValue>,
}
struct ListCell {
    current: AtomicPtr<ListSnapshot>,
}
// Append-only handle registry, itself published as an immutable snapshot.
// There is no mutex anywhere on the lookup path: a miss loads the registry,
// `list_new` clones-and-CASes a replacement, and old registries are leaked.
struct ListRegistry {
    cells: Vec<Arc<ListCell>>,
}
static LIST_REGISTRY: AtomicPtr<ListRegistry> = AtomicPtr::new(std::ptr::null_mut());

fn registry() -> &'static ListRegistry {
    loop {
        let p = LIST_REGISTRY.load(Ordering::Acquire);
        if !p.is_null() {
            // SAFETY: published with Release, never freed.
            return unsafe { &*p };
        }
        let empty = Box::into_raw(Box::new(ListRegistry { cells: Vec::new() }));
        if LIST_REGISTRY
            .compare_exchange_weak(
                std::ptr::null_mut(),
                empty,
                Ordering::Release,
                Ordering::Relaxed,
            )
            .is_ok()
        {
            return unsafe { &*empty };
        }
        // SAFETY: another thread won; our box was never published.
        unsafe { drop(Box::from_raw(empty)) };
    }
}

// W-2026-11-29-PERF-V6-LISTCACHE: the immutable handle->cell mapping skips the
// registry lock. Slots are claimed once and never overwritten: a reader that
// sees the fully published key cannot observe a pointer for a different handle.
const LIST_CACHE_SLOTS: usize = 1024;
static LIST_CACHE_KEYS: [AtomicU64; LIST_CACHE_SLOTS] =
    [const { AtomicU64::new(0) }; LIST_CACHE_SLOTS];
static LIST_CACHE_PTRS: [AtomicU64; LIST_CACHE_SLOTS] =
    [const { AtomicU64::new(0) }; LIST_CACHE_SLOTS];

fn list_cell(p: u64) -> &'static ListCell {
    // `alloc` returns 8-byte-aligned leaked boxes, so bits 3..12 give a cheap
    // direct-mapped index with no hashing.
    let slot = ((p >> 3) as usize) & (LIST_CACHE_SLOTS - 1);
    let key = LIST_CACHE_KEYS[slot].load(Ordering::Acquire);
    if key == p {
        let ptr = LIST_CACHE_PTRS[slot].load(Ordering::Relaxed) as *const ListCell;
        // SAFETY: the registry keeps the `Arc` alive for the whole process and
        // never overwrites a fully published slot.
        return unsafe { &*ptr };
    }
    // Cache miss preserves the existing out-of-range/invalid-handle behaviour:
    // indexing an unpublished index still panics, as it did before.
    let idx = unsafe { obj(p).b as usize };
    let mut spins = 0usize;
    let cell = loop {
        if let Some(cell) = registry().cells.get(idx) {
            break cell.clone();
        }
        // A concurrent `list_new` may be publishing this index. Bound the
        // spin so a genuinely invalid handle still fails instead of hanging
        // (the old Vec indexing panicked on the same condition).
        if spins >= 64 {
            panic!("list handle index out of bounds: {idx}");
        }
        spins += 1;
        std::hint::spin_loop();
    };
    let ptr = Arc::as_ptr(&cell);
    // Bit 0 is a pending marker (real handles are 8-byte aligned). Store the
    // pointer before publishing the final key; readers' Acquire pairs with it.
    if LIST_CACHE_KEYS[slot]
        .compare_exchange(0, p | 1, Ordering::AcqRel, Ordering::Relaxed)
        .is_ok()
    {
        LIST_CACHE_PTRS[slot].store(ptr as u64, Ordering::Relaxed);
        LIST_CACHE_KEYS[slot].store(p, Ordering::Release);
    }
    // SAFETY: the leaked registry keeps the `Arc` alive for the process.
    unsafe { &*ptr }
}

/// The currently published, immutable snapshot (D-107 read path).
fn snapshot(cell: &'static ListCell) -> &'static ListSnapshot {
    let p = cell.current.load(Ordering::Acquire);
    debug_assert!(!p.is_null(), "list cell without a published snapshot");
    // SAFETY: snapshots are boxed, published once with Release, and never freed.
    unsafe { &*p }
}

/// Atomically replace `old` with a fresh snapshot. Losers discard their own
/// unpublished box; no lock is held and no reader can observe the discards.
fn publish(cell: &'static ListCell, old: &'static ListSnapshot, elems: Vec<StoredValue>) -> bool {
    let new = Box::into_raw(Box::new(ListSnapshot { elems }));
    let expected = old as *const ListSnapshot as *mut ListSnapshot;
    match cell.current.compare_exchange(expected, new, Ordering::Release, Ordering::Relaxed) {
        Ok(_) => true,
        Err(_) => {
            // SAFETY: this box was never published, so nobody can read it.
            unsafe { drop(Box::from_raw(new)) };
            false
        }
    }
}

/// D-107 writer loop: rebuild from the *latest* snapshot after a failed CAS.
/// The closure must be repeatable and its side effects idempotent (all current
/// callers only mirror a length word or allocate a fresh error object).
fn update<R>(p: u64, f: impl Fn(&[StoredValue]) -> (Vec<StoredValue>, R)) -> R {
    let cell = list_cell(p);
    loop {
        let old = snapshot(cell);
        let (elems, out) = f(&old.elems);
        if publish(cell, old, elems) {
            return out;
        }
    }
}

/// Legacy `Vec<u64>` view for callers not yet migrated to `Value128`. The
/// vector is a private copy: no mutable reference to published storage escapes.
/// `Fn` (not `FnOnce`) is required because a failed CAS re-runs the closure.
pub(crate) fn with_list<R>(p: u64, f: impl Fn(&mut Vec<u64>) -> R) -> R {
    update(p, |elems| {
        let mut handles: Vec<u64> = elems.iter().map(|e| e.handle).collect();
        let out = f(&mut handles);
        (handles.into_iter().map(stored_from_obj).collect(), out)
    })
}

pub(crate) fn list_new(items: Vec<u64>) -> u64 {
    let len = items.len() as i64;
    let elems = items.into_iter().map(stored_from_obj).collect();
    let cell = Arc::new(ListCell {
        current: AtomicPtr::new(Box::into_raw(Box::new(ListSnapshot { elems }))),
    });
    let idx = loop {
        let old = registry();
        let idx = old.cells.len();
        let mut cells = old.cells.clone();
        cells.push(cell.clone());
        let new = Box::into_raw(Box::new(ListRegistry { cells }));
        if LIST_REGISTRY
            .compare_exchange(
                old as *const ListRegistry as *mut ListRegistry,
                new,
                Ordering::Release,
                Ordering::Relaxed,
            )
            .is_ok()
        {
            break idx;
        }
        // SAFETY: our registry was never published; the cell itself is shared
        // with the winning snapshot, so only the wrapper is dropped.
        unsafe { drop(Box::from_raw(new)) };
    };
    unsafe { alloc(NObj { tag: 3, a: len, b: idx as i64 }) }
}

fn index<T>(v: &[T], idx: i64) -> Option<usize> {
    let i = if idx < 0 { v.len() as i64 + idx } else { idx };
    if i >= 0 && (i as usize) < v.len() { Some(i as usize) } else { None }
}

/// One stored element from a single published snapshot: the word and its
/// legacy handle are read together, so no lane mix is possible.
fn stored_at(list: u64, idx: i64) -> Option<StoredValue> {
    let s = snapshot(list_cell(list));
    index(s.elems.as_slice(), idx).map(|i| s.elems[i])
}

/// List length comes from the published snapshot, never from the non-atomic
/// `NObj.a` mirror. Writers still update that mirror under `with_obj_mut`, so
/// no unsynchronized i64 read of a concurrently written word can occur
/// (round-1 critical fix, D-107). `NObj` layout is unchanged.
pub(crate) fn list_len(list: u64) -> i64 {
    snapshot(list_cell(list)).elems.len() as i64
}

/// Canonical word of one element (one Acquire load, no lock). Test-facing:
/// production bridges call `stored_at` directly so they also get the handle.
#[cfg(test)]
fn list_word_at(list: u64, idx: i64) -> Option<Value128> {
    stored_at(list, idx).map(|e| e.word)
}

#[no_mangle]
pub extern "C" fn unrt_len(o: u64) -> u64 {
    // The VM bridge returns an object handle, not a raw i64.
    let n = unsafe {
        match obj(o).tag {
            3 => list_len(o),
            6 => crate::strings::str_of(o).encode_utf16().count() as i64,
            // Dedicated bytes handle: length is mirrored in `b` by
            // `bytes_native::bytes_obj`, matching the VM's List-backed bytes.
            13 => crate::bytes_native::bytes_len(o),
            7 => crate::dict::len(o),
            // Tuple/Set lengths are mirrored in `b` by `obj::seq_new`.
            14 | 15 => seq_len(o),
            _ => 0,
        }
    };
    unrt_obj_int(n)
}
#[no_mangle]
pub extern "C" fn unrt_list_len(list: u64) -> i64 {
    list_len(list)
}
#[no_mangle]
pub extern "C" fn unrt_list_new() -> u64 {
    list_new(Vec::new())
}
#[no_mangle]
pub extern "C" fn unrt_list_push(list: u64, item: u64) -> u64 {
    with_list(list, |v| {
        v.push(item);
        let len = v.len() as i64;
        crate::obj::with_obj_mut(list, |o| o.a = len);
    });
    list
}

/// Value128 append: stores the canonical word and publishes a fresh snapshot
/// with a Release CAS. Concurrent appends all survive the retry loop.
#[no_mangle]
pub extern "sysv64" fn unrt_list_push_v128(list: u64, item: Value128) -> Value128 {
    let stored = stored_from_value(item);
    update(list, |elems| {
        let mut next = elems.to_vec();
        next.push(stored);
        let len = next.len() as i64;
        crate::obj::with_obj_mut(list, |o| o.a = len);
        (next, ())
    });
    Value128::ptr(list)
}
#[no_mangle]
pub extern "C" fn unrt_list_get(list: u64, idx: i64) -> u64 {
    match stored_at(list, idx) {
        Some(e) => e.handle,
        None => err("list index out of range"),
    }
}

/// Value128 read of one element. One Acquire load of the published snapshot;
/// the word cannot mix lanes from two writes (D-107). The legacy `u64` symbol
/// above stays untouched until Task 8.
#[no_mangle]
pub extern "sysv64" fn unrt_list_get_v128(list: u64, idx: i64) -> Value128 {
    match stored_at(list, idx) {
        Some(e) => e.word,
        None => Value128::err(err("list index out of range")),
    }
}
/// ARC-00: sequence probes for nested pattern matching. Mirrors the VM's
/// `obj::unpack_items` (lists and tuples are both sequences); invalid inputs
/// report failure through -1 / 0 instead of raising a native error, so a
/// pattern miss stays an ordinary non-match.
#[no_mangle]
pub extern "C" fn unrt_match_seq_len(value: u64) -> i64 {
    unsafe {
        match obj(value).tag {
            3 => list_len(value),
            14 => crate::obj::seq_len(value),
            _ => -1,
        }
    }
}
#[no_mangle]
pub extern "C" fn unrt_match_seq_get(value: u64, idx: i64) -> u64 {
    unsafe {
        match obj(value).tag {
            3 => stored_at(value, idx).map_or(0, |e| e.handle),
            14 => crate::obj::with_seq_items(value, |v| index(v, idx).map_or(0, |i| v[i])),
            _ => 0,
        }
    }
}

/// Fused read for statically typed `list[int]`: returns the raw i64 and skips
/// the box/unbox FFI round trip. Out-of-range writes a pending error, which the
/// runtime reports at exit just like the boxed path.
#[no_mangle]
pub extern "C" fn unrt_list_get_int(list: u64, idx: i64) -> i64 {
    match stored_at(list, idx) {
        Some(e) if e.word.tag() == TAG_INT => e.word.as_i64(),
        Some(_) => 0,
        None => {
            crate::obj::unrt_write_error(err("list index out of range"));
            0
        }
    }
}

#[no_mangle]
pub extern "C" fn unrt_list_set(list: u64, idx: i64, value: u64) -> u64 {
    match with_list(list, |v| match index(v, idx) {
        Some(i) => { v[i] = value; Ok(()) }
        None => Err(crate::obj::err("list index out of range")),
    }) {
        Ok(()) => list,
        Err(e) => e,
    }
}

/// Value128 write: a CAS retry publishes one complete word, never two lanes.
#[no_mangle]
pub extern "sysv64" fn unrt_list_set_v128(list: u64, idx: i64, value: Value128) -> Value128 {
    let stored = stored_from_value(value);
    match update(list, |elems| match index(elems, idx) {
        Some(i) => {
            let mut next = elems.to_vec();
            next[i] = stored;
            (next, Ok(()))
        }
        None => (elems.to_vec(), Err(err("list index out of range"))),
    }) {
        Ok(()) => Value128::ptr(list),
        Err(e) => Value128::err(e),
    }
}

/// Raw-i64 write for statically typed `list[int]`: boxes the value once and
/// stores the handle directly, skipping the generated-code boxing round trip.
/// On an out-of-range index it returns the exact same error object as
/// `unrt_list_set` ("list index out of range").
#[no_mangle]
pub extern "C" fn unrt_list_set_int(list: u64, idx: i64, value: i64) -> u64 {
    match with_list(list, |v| match index(v, idx) {
        Some(i) => { v[i] = crate::obj::unrt_obj_int(value); Ok(()) }
        None => Err(err("list index out of range")),
    }) {
        Ok(()) => list,
        Err(e) => e,
    }
}

#[no_mangle]
pub extern "C" fn unrt_list_pop(list: u64) -> u64 {
    with_list(list, |v| {
        let res = v.pop().unwrap_or_else(|| err("list index out of range"));
        let len = v.len() as i64;
        crate::obj::with_obj_mut(list, |o| o.a = len);
        res
    })
}

/// Value128 pop: the removed word comes from the same snapshot the CAS
/// retires, so the returned value and the new length agree with that commit.
#[no_mangle]
pub extern "sysv64" fn unrt_list_pop_v128(list: u64) -> Value128 {
    update(list, |elems| {
        let mut next = elems.to_vec();
        let res = next
            .pop()
            .map(|e| e.word)
            .unwrap_or_else(|| Value128::err(err("list index out of range")));
        let len = next.len() as i64;
        crate::obj::with_obj_mut(list, |o| o.a = len);
        (next, res)
    })
}
#[no_mangle]
pub extern "C" fn unrt_list_pop_at(list: u64, idx: i64) -> u64 {
    with_list(list, |v| match index(v, idx) {
        Some(i) => {
            let res = v.remove(i);
            let len = v.len() as i64;
            crate::obj::with_obj_mut(list, |o| o.a = len);
            res
        }
        None => err("list index out of range"),
    })
}
#[no_mangle]
pub extern "C" fn unrt_list_insert(list: u64, item: u64, idx: i64) -> u64 {
    with_list(list, |v| {
        let i = if idx < 0 { v.len() as i64 + idx } else { idx };
        let i = i.clamp(0, v.len() as i64) as usize;
        v.insert(i, item);
        let len = v.len() as i64;
        crate::obj::with_obj_mut(list, |o| o.a = len);
    });
    list
}
#[no_mangle]
pub extern "C" fn unrt_list_reverse(list: u64) -> u64 {
    with_list(list, |v| v.reverse());
    list
}
#[no_mangle]
pub extern "C" fn unrt_list_sort(list: u64) -> u64 {
    // Sort a private snapshot outside the CAS loop: `cmp_obj` can re-enter
    // NRT helpers and must never run while holding an update in flight.
    let mut sorted = with_list(list, |v| v.clone());
    sorted.sort_by(|a, b| cmp_obj(*a, *b));
    with_list(list, |v| { *v = sorted.clone(); });
    list
}
#[no_mangle]
pub extern "C" fn unrt_list_contains(list: u64, item: u64) -> i64 {
    let s = snapshot(list_cell(list));
    if s.elems.iter().any(|e| eq_obj(e.handle, item)) { 1 } else { 0 }
}
#[no_mangle]
pub extern "C" fn unrt_list_index_of(list: u64, item: u64) -> i64 {
    snapshot(list_cell(list))
        .elems
        .iter()
        .position(|e| eq_obj(e.handle, item))
        .map_or(-1, |i| i as i64)
}
#[no_mangle]
pub extern "C" fn unrt_list_from_ints(ptr: *const i64, len: i64) -> u64 {
    if ptr.is_null() || len < 0 { return err("bad list"); }
    let items: Vec<u64> = unsafe { std::slice::from_raw_parts(ptr, len as usize) }
        .iter()
        .map(|v| unrt_obj_int(*v))
        .collect();
    list_new(items)
}
#[no_mangle]
pub extern "C" fn unrt_list_from_elems(ptr: *const u64, len: i64) -> u64 {
    if ptr.is_null() || len < 0 { return err("bad list"); }
    let items = unsafe { std::slice::from_raw_parts(ptr, len as usize) }.to_vec();
    list_new(items)
}
#[no_mangle]
pub extern "C" fn unrt_list_from_floats(ptr: *const f64, len: i64) -> u64 {
    if ptr.is_null() || len < 0 { return err("bad list"); }
    let items: Vec<u64> = unsafe { std::slice::from_raw_parts(ptr, len as usize) }
        .iter()
        .map(|v| unrt_obj_float(*v))
        .collect();
    list_new(items)
}
#[no_mangle]
pub extern "C" fn unrt_list_repeat_int(value: i64, len: i64) -> u64 {
    // Every element has the same value; share a single boxed object.
    let item = unrt_obj_int(value);
    list_new(vec![item; len.max(0) as usize])
}
#[no_mangle]
pub extern "C" fn unrt_list_repeat_float(value: f64, len: i64) -> u64 {
    list_new((0..len.max(0)).map(|_| unrt_obj_float(value)).collect())
}

// ---- Task 7 remaining list bridges ----------------------------------------
//
// Additive siblings: each legacy `u64` symbol above stays untouched until Task
// 8. The `list` receiver remains an opaque storage handle; values crossing the
// ABI become `Value128`. Borrowed words are decoded inside the call only —
// NRT heap objects are leaked, so a decoded handle never dangles (D-110).

#[no_mangle]
pub extern "sysv64" fn unrt_len_v128(o: u64) -> Value128 {
    value_from_obj(unrt_len(o))
}

#[no_mangle]
pub extern "sysv64" fn unrt_list_new_v128() -> Value128 {
    Value128::ptr(unrt_list_new())
}

#[no_mangle]
pub extern "sysv64" fn unrt_match_seq_len_v128(value: Value128) -> i64 {
    unrt_match_seq_len(obj_from_value(value))
}

#[no_mangle]
pub extern "sysv64" fn unrt_match_seq_get_v128(value: Value128, idx: i64) -> Value128 {
    value_from_obj(unrt_match_seq_get(obj_from_value(value), idx))
}

#[no_mangle]
pub extern "sysv64" fn unrt_list_set_int_v128(list: u64, idx: i64, value: i64) -> Value128 {
    value_from_obj(unrt_list_set_int(list, idx, value))
}

#[no_mangle]
pub extern "sysv64" fn unrt_list_pop_at_v128(list: u64, idx: i64) -> Value128 {
    value_from_obj(unrt_list_pop_at(list, idx))
}

#[no_mangle]
pub extern "sysv64" fn unrt_list_insert_v128(list: u64, item: Value128, idx: i64) -> Value128 {
    value_from_obj(unrt_list_insert(list, obj_from_value(item), idx))
}

#[no_mangle]
pub extern "sysv64" fn unrt_list_reverse_v128(list: u64) -> Value128 {
    value_from_obj(unrt_list_reverse(list))
}

#[no_mangle]
pub extern "sysv64" fn unrt_list_sort_v128(list: u64) -> Value128 {
    value_from_obj(unrt_list_sort(list))
}

#[no_mangle]
pub extern "sysv64" fn unrt_list_contains_v128(list: u64, item: Value128) -> i64 {
    unrt_list_contains(list, obj_from_value(item))
}

#[no_mangle]
pub extern "sysv64" fn unrt_list_index_of_v128(list: u64, item: Value128) -> i64 {
    unrt_list_index_of(list, obj_from_value(item))
}

#[no_mangle]
pub extern "sysv64" fn unrt_list_from_ints_v128(ptr: *const i64, len: i64) -> Value128 {
    value_from_obj(unrt_list_from_ints(ptr, len))
}

/// `*const u64` value array becomes `*const Value128`; handles are derived from
/// the words only for the duration of this call.
#[no_mangle]
pub extern "sysv64" fn unrt_list_from_elems_v128(ptr: *const Value128, len: i64) -> Value128 {
    if ptr.is_null() || len < 0 {
        return Value128::err(err("bad list"));
    }
    let words = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
    let handles: Vec<u64> = words.iter().map(|w| obj_from_value(*w)).collect();
    value_from_obj(unrt_list_from_elems(handles.as_ptr(), len))
}

#[no_mangle]
pub extern "sysv64" fn unrt_list_from_floats_v128(ptr: *const f64, len: i64) -> Value128 {
    value_from_obj(unrt_list_from_floats(ptr, len))
}

#[no_mangle]
pub extern "sysv64" fn unrt_list_repeat_int_v128(value: i64, len: i64) -> Value128 {
    value_from_obj(unrt_list_repeat_int(value, len))
}

#[no_mangle]
pub extern "sysv64" fn unrt_list_repeat_float_v128(value: f64, len: i64) -> Value128 {
    value_from_obj(unrt_list_repeat_float(value, len))
}

// ---------------------------------------------------------------------------
// Slice support (plain no-VM executables).
//
// These are `pub(crate)` on purpose: exposing new `unrt_*` C ABI symbols needs
// ARC-00 approval (SESSION_ARCHITECTURE.md §4 / §8.1). Until that approval is
// granted the functionality is reachable through the *existing*
// `unrt_call_native` dispatch using module "list" (see `dispatch` below):
//
//   ("list", "slice")     [list, start, end, step]       -> new list handle
//   ("list", "set_slice") [list, value, start, end, step] -> same list handle
//   ("list", "clear")     [list]                         -> same list handle
//
// `start` / `end` / `step` are boxed handles; tag 4 (`unrt_obj_none()`) means
// "omitted", exactly like the VM's `Option<Obj> = None`.
// ---------------------------------------------------------------------------

/// Replica of `runtime::collections::slice_indices` (rust/src/runtime/collections.rs:502).
/// Negative explicit bounds get exactly one `+ len` adjustment, then the
/// result is clamped per the step direction: `[0, len]` for forward slices and
/// `[-1, len-1]` for reverse slices. Omitted reverse bounds default to
/// `len-1` / `-1`.
pub(crate) fn slice_indices(
    len: i64,
    start: u64,
    end: u64,
    step: u64,
) -> Result<(i64, i64, i64), u64> {
    unsafe {
        let st = match obj(step).tag {
            4 => 1,
            0 => obj(step).a,
            _ => return Err(err("slice step must be int")),
        };
        if st == 0 {
            return Err(err("slice step cannot be zero"));
        }

        // `None` (tag 4) == omitted bound. An explicit bound must be an Int;
        // as in the VM it is adjusted once for negatives and only clamped
        // afterwards.
        let bound = |p: u64, label: &str| -> Result<Option<i64>, u64> {
            match obj(p).tag {
                4 => Ok(None),
                0 => {
                    let mut i = obj(p).a;
                    if i < 0 {
                        i = i.wrapping_add(len);
                    }
                    Ok(Some(i))
                }
                _ => Err(err(&format!("slice {label} must be int"))),
            }
        };

        let mut a = match bound(start, "start")? {
            Some(i) => i,
            None => if st < 0 { len - 1 } else { 0 },
        };
        let mut b = match bound(end, "end")? {
            Some(i) => i,
            None => if st < 0 { -1 } else { len },
        };

        if st < 0 {
            if a > len - 1 { a = len - 1; }
            if a < -1 { a = -1; }
            if b > len - 1 { b = len - 1; }
            if b < -1 { b = -1; }
        } else {
            if a > len { a = len; }
            if a < 0 { a = 0; }
            if b > len { b = len; }
            if b < 0 { b = 0; }
        }
        Ok((a, b, st))
    }
}

/// Replica of `runtime::collections::slice_positions` (rust/src/runtime/collections.rs:582).
/// `i128` keeps the loop correct even when a bound is `i64::MIN`/`i64::MAX`.
pub(crate) fn slice_positions(len: i64, start: i64, end: i64, step: i64) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i = start as i128;
    let limit = end as i128;
    let st = step as i128;
    if st > 0 {
        while i < limit {
            if i >= 0 && i < len as i128 { out.push(i as usize); }
            i += st;
        }
    } else {
        while i > limit {
            if i >= 0 && i < len as i128 { out.push(i as usize); }
            i += st;
        }
    }
    out
}

/// Slice read — replica of `collections::list_slice` (rust/src/runtime/collections.rs:605).
/// The source list is snapshotted before indexing, so the result is a fresh
/// list object and the original is untouched.
pub(crate) fn slice(list: u64, start: u64, end: u64, step: u64) -> u64 {
    unsafe {
        if obj(list).tag != 3 {
            return err(&format!("unsupported slice for '{}'", crate::dynops::type_name(list)));
        }
        let mine = with_list(list, |v| v.clone());
        let len = mine.len() as i64;
        let (a, b, st) = match slice_indices(len, start, end, step) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let out = slice_positions(len, a, b, st);
        list_new(out.into_iter().map(|i| mine[i]).collect())
    }
}

/// Snapshot the RHS of a slice assignment the way the VM's
/// `obj::to_list(value)` + `borrow().clone()` does. A Str RHS becomes a list of
/// one-character strings (identical to `iters::str_list` for valid UTF-8).
fn rhs_snapshot(value: u64) -> Option<Vec<u64>> {
    unsafe {
        match obj(value).tag {
            3 => Some(with_list(value, |v| v.clone())),
            6 => Some(
                crate::strings::str_of(value)
                    .chars()
                    .map(|c| crate::strings::str_new(c.to_string()))
                    .collect(),
            ),
            _ => None,
        }
    }
}

/// Slice assignment — replica of `vm::VM::set_slice` (rust/src/vm/mod.rs:1553).
/// The RHS is snapshotted before any mutation, so `xs[1:3] = xs` is safe.
/// Identity is preserved: the same `list` handle is returned on success.
pub(crate) fn set_slice(list: u64, value: u64, start: u64, end: u64, step: u64) -> u64 {
    if unsafe { obj(list).tag } != 3 {
        return err("slice assignment only supports list");
    }
    let count = with_list(list, |v| v.len() as i64);
    let (a, mut b, st) = match slice_indices(count, start, end, step) {
        Ok(v) => v,
        Err(e) => return e,
    };
    // Snapshot the RHS before locking the destination, so `xs[1:3] = xs`
    // cannot re-enter the same cell.
    let rhs = match rhs_snapshot(value) {
        Some(v) => v,
        None => return err("slice assignment value must be list"),
    };

    if st != 1 {
        // Extended slices may not change the list length; exactly as many
        // values as selected positions must be supplied.
        let positions = slice_positions(count, a, b, st);
        if positions.len() != rhs.len() {
            return err(&format!(
                "attempt to assign sequence of size {} to extended slice of size {}",
                rhs.len(),
                positions.len()
            ));
        }
        with_list(list, |v| {
            for (idx, item) in positions.clone().into_iter().zip(rhs.clone()) {
                v[idx] = item;
            }
        });
        return list;
    }

    // A reversed range is an empty insertion point, not an error.
    if b < a { b = a; }
    let slice_len = b - a;
    let common = slice_len.min(rhs.len() as i64);
    with_list(list, |v| {
        for i in 0..common {
            v[(a + i) as usize] = rhs[i as usize];
        }
        // Splice: insert surplus values, then drop the leftover old elements.
        for (k, item) in rhs[common as usize..].iter().enumerate() {
            v.insert((a + common + k as i64) as usize, *item);
        }
        let remove_from = (a + rhs.len() as i64) as usize;
        for _ in rhs.len() as i64..slice_len {
            if remove_from < v.len() { v.remove(remove_from); }
        }
        let len = v.len() as i64;
        crate::obj::with_obj_mut(list, |o| o.a = len);
    });
    list
}

/// Replica of `dict_clear`-style member helpers: empties a list in place and
/// returns the same handle. Never raises for a genuine list.
pub(crate) fn clear(list: u64) -> u64 {
    if unsafe { obj(list).tag } != 3 {
        return err("unrt: clear target is not a list");
    }
    with_list(list, |v| v.clear());
    crate::obj::with_obj_mut(list, |o| o.a = 0);
    list
}

/// Existing-ABI entry point for slice/clear operations. See the comment above
/// `slice_indices` for the module/member/argument contract.
pub(crate) fn dispatch(module: &str, member: &str, args: &[u64]) -> Option<u64> {
    if module != "list" { return None; }
    let out = match (member, args) {
        ("slice", [list, start, end, step]) => slice(*list, *start, *end, *step),
        ("set_slice", [list, value, start, end, step]) => {
            set_slice(*list, *value, *start, *end, *step)
        }
        ("clear", [list]) => clear(*list),
        // VM `native::members::list_resize` is a no-op capacity hint that
        // validates the receiver and returns `none` (tag 4). The `size`
        // argument, if any, is ignored exactly as in the VM.
        ("resize", [list, ..]) => {
            if unsafe { obj(*list).tag } == 3 { unrt_obj_none() } else { err("expected 'list' object") }
        }
        _ => return None,
    };
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obj::{display, int_of, unrt_obj_bool, unrt_obj_is_err, unrt_obj_none};

    fn list_of(values: &[i64]) -> u64 {
        list_new(values.iter().map(|v| unrt_obj_int(*v)).collect())
    }
    fn elems(p: u64) -> Vec<i64> {
        with_list(p, |v| v.iter().map(|v| int_of(*v)).collect())
    }
    fn none() -> u64 { unrt_obj_none() }
    fn assert_err(p: u64, msg: &str) {
        assert_eq!(unrt_obj_is_err(p), 1, "expected error: {msg}, got {}", display(p));
        assert_eq!(display(p), msg);
    }

    #[test]
    fn slice_read_matches_vm_normalisation() {
        let xs = list_of(&[10, 20, 30, 40, 50]);
        assert_eq!(elems(slice(xs, none(), none(), none())), [10, 20, 30, 40, 50]);
        assert_eq!(elems(slice(xs, unrt_obj_int(1), unrt_obj_int(4), none())), [20, 30, 40]);
        assert_eq!(elems(slice(xs, unrt_obj_int(-2), none(), none())), [40, 50]);
        assert_eq!(elems(slice(xs, none(), unrt_obj_int(-1), none())), [10, 20, 30, 40]);
        assert_eq!(elems(slice(xs, unrt_obj_int(-100), unrt_obj_int(100), none())), [10, 20, 30, 40, 50]);
        assert_eq!(elems(slice(xs, unrt_obj_int(10), none(), none())), Vec::<i64>::new());
        // step != 1 (forward and reverse)
        assert_eq!(elems(slice(xs, none(), none(), unrt_obj_int(2))), [10, 30, 50]);
        assert_eq!(elems(slice(xs, none(), none(), unrt_obj_int(-1))), [50, 40, 30, 20, 10]);
        assert_eq!(elems(slice(xs, unrt_obj_int(4), unrt_obj_int(0), unrt_obj_int(-2))), [50, 30]);
        // reading returns a fresh list; the source is unchanged
        assert_eq!(unrt_list_len(xs), 5);
        assert_eq!(elems(xs), [10, 20, 30, 40, 50]);
    }

    #[test]
    fn slice_read_errors_match_vm() {
        let xs = list_of(&[1, 2, 3]);
        assert_err(slice(xs, none(), none(), unrt_obj_int(0)), "slice step cannot be zero");
        assert_err(
            slice(xs, crate::strings::str_new("x".into()), none(), none()),
            "slice start must be int",
        );
        assert_err(
            slice(xs, none(), none(), crate::strings::str_new("x".into())),
            "slice step must be int",
        );
        assert_err(slice(unrt_obj_int(1), none(), none(), none()), "unsupported slice for 'int'");
    }

    #[test]
    fn slice_assign_step_one_splices_and_keeps_identity() {
        let xs = list_of(&[10, 20, 30, 40, 50]);
        let same = set_slice(xs, list_of(&[7, 8, 9]), unrt_obj_int(1), unrt_obj_int(3), none());
        assert_eq!(same, xs);
        assert_eq!(elems(xs), [10, 7, 8, 9, 40, 50]);
        assert_eq!(unrt_list_len(xs), 6);

        let xs = list_of(&[10, 20, 30, 40, 50]);
        set_slice(xs, list_of(&[7]), unrt_obj_int(1), unrt_obj_int(3), none());
        assert_eq!(elems(xs), [10, 7, 40, 50]);

        let xs = list_of(&[10, 20, 30]);
        set_slice(xs, list_of(&[7, 8]), unrt_obj_int(1), unrt_obj_int(1), none());
        assert_eq!(elems(xs), [10, 7, 8, 20, 30]);

        // reversed range == empty insertion point
        let xs = list_of(&[10, 20, 30]);
        set_slice(xs, list_of(&[7]), unrt_obj_int(2), unrt_obj_int(0), none());
        assert_eq!(elems(xs), [10, 20, 7, 30]);
    }

    #[test]
    fn slice_assign_extended_replaces_only_equal_length() {
        let xs = list_of(&[10, 20, 30, 40, 50]);
        set_slice(xs, list_of(&[1, 2, 3]), none(), none(), unrt_obj_int(2));
        assert_eq!(elems(xs), [1, 20, 2, 40, 3]);
        assert_eq!(unrt_list_len(xs), 5);

        let xs = list_of(&[10, 20, 30, 40, 50]);
        assert_err(
            set_slice(xs, list_of(&[1, 2]), none(), none(), unrt_obj_int(2)),
            "attempt to assign sequence of size 2 to extended slice of size 3",
        );
        assert_eq!(elems(xs), [10, 20, 30, 40, 50]);
    }

    #[test]
    fn slice_assign_self_rhs_is_snapshotted() {
        let xs = list_of(&[10, 20, 30, 40, 50]);
        let same = set_slice(xs, xs, none(), none(), none());
        assert_eq!(same, xs);
        assert_eq!(elems(xs), [10, 20, 30, 40, 50]);

        let xs = list_of(&[10, 20, 30, 40, 50]);
        set_slice(xs, xs, none(), none(), unrt_obj_int(-1));
        assert_eq!(elems(xs), [50, 40, 30, 20, 10]);

        // Exact case from test/unit/runtime/slice_assign.un: `a[1:3] = a`.
        let xs = list_of(&[1, 2, 3, 4, 5]);
        set_slice(xs, xs, unrt_obj_int(1), unrt_obj_int(3), none());
        assert_eq!(elems(xs), [1, 1, 2, 3, 4, 5, 4, 5]);
    }

    #[test]
    fn slice_bounds_stay_i64() {
        let xs = list_of(&[1, 2, 3]);
        let got = slice(xs, unrt_obj_int(10_000_000_000), unrt_obj_int(20_000_000_000), none());
        assert_eq!(elems(got), Vec::<i64>::new());
        let got = slice(xs, unrt_obj_int(-10_000_000_000), none(), none());
        assert_eq!(elems(got), [1, 2, 3]);
    }

    #[test]
    fn clear_empties_list_in_place() {
        let xs = list_of(&[1, 2, 3]);
        assert_eq!(clear(xs), xs);
        assert_eq!(elems(xs), Vec::<i64>::new());
        assert_eq!(unrt_list_len(xs), 0);
    }

    #[test]
    fn existing_abi_dispatch_reaches_slice_helpers() {
        let xs = list_of(&[1, 2, 3, 4]);
        let start = unrt_obj_int(1);
        let end = unrt_obj_int(3);
        let step = none();
        let got = crate::native::unrt_call_native(
            b"list\0".as_ptr(), 4, b"slice\0".as_ptr(), 5,
            [xs, start, end, step].as_ptr(), 4,
        );
        assert_eq!(elems(got), [2, 3]);

        let got = crate::native::unrt_call_native(
            b"list\0".as_ptr(), 4, b"clear\0".as_ptr(), 5,
            [xs].as_ptr(), 1,
        );
        assert_eq!(got, xs);
        assert_eq!(elems(xs), Vec::<i64>::new());
    }

    #[test]
    fn resize_is_a_noop_returning_tag_four_none() {
        let xs = list_of(&[1, 2, 3]);
        let got = crate::native::unrt_call_native(
            b"list\0".as_ptr(), 4, b"resize\0".as_ptr(), 6,
            [xs, unrt_obj_int(10)].as_ptr(), 2,
        );
        assert_eq!(unsafe { obj(got).tag }, 4);
        assert_eq!(elems(xs), [1, 2, 3]);
        let bad = crate::native::unrt_call_native(
            b"list\0".as_ptr(), 4, b"resize\0".as_ptr(), 6,
            [unrt_obj_int(1)].as_ptr(), 1,
        );
        assert_eq!(display(bad), "expected 'list' object");
    }

    #[test]
    fn str_concat_helper_matches_vm() {
        let a = crate::strings::str_new("ab".into());
        let b = crate::strings::str_new("cd".into());
        assert_eq!(display(crate::strings::unrt_str_concat(a, b)), "abcd");
        assert_eq!(
            display(crate::strings::unrt_str_concat(a, unrt_obj_int(1))),
            "unrt: str concat needs two Str",
        );
    }

    /// W-2026-11-26-P02B A-05: `with_list` returns a lock-scoped `&mut`; the
    /// element values and the mirrored length word are unchanged.
    #[test]
    fn a05_with_list_preserves_values_and_len_mirror() {
        let xs = unrt_list_new();
        unrt_list_push(xs, unrt_obj_int(10));
        unrt_list_push(xs, unrt_obj_int(20));
        assert_eq!(with_list(xs, |v| v.clone()).len(), 2);
        assert_eq!(unsafe { obj(xs).a }, 2, "NObj.a length mirror");
        assert_eq!(unrt_list_get_int(xs, 0), 10);
        assert_eq!(unrt_list_get_int(xs, 1), 20);

        crate::list::with_list(xs, |v| v[0] = unrt_obj_int(99));
        unrt_list_set(xs, 1, unrt_obj_int(77));
        unrt_list_insert(xs, unrt_obj_int(5), 0);
        assert_eq!(unrt_list_len(xs), 3);
        assert_eq!(unrt_list_pop_at(xs, 1), unrt_obj_int(99));
        assert_eq!(display(xs), "[5, 77]");
        unrt_list_reverse(xs);
        assert_eq!(display(xs), "[77, 5]");
        unrt_list_pop(xs);
        assert_eq!(unrt_list_len(xs), 1);
        clear(xs);
        assert_eq!(unrt_list_len(xs), 0);
        assert_eq!(with_list(xs, |v| v.len()), 0);
    }

    #[test]
    fn a05_with_list_serializes_concurrent_push() {
        let xs = unrt_list_new();
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let xs = xs;
                std::thread::spawn(move || {
                    for _ in 0..100 {
                        unrt_list_push(xs, unrt_obj_int(1));
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(unrt_list_len(xs), 400);
        assert_eq!(with_list(xs, |v| v.len()), 400);
        assert_eq!(display(xs).matches('1').count(), 400);
    }

    #[test]
    fn v128_bridges_roundtrip_and_keep_u64_aliases() {
        let xs = unrt_list_new();
        assert_eq!(unrt_list_push_v128(xs, Value128::int(i64::MIN)), Value128::ptr(xs));
        assert_eq!(unrt_list_push_v128(xs, Value128::float(-0.0)), Value128::ptr(xs));
        assert_eq!(unrt_list_get_v128(xs, 0), Value128::int(i64::MIN));
        assert_eq!(unrt_list_get_v128(xs, 1).as_f64().to_bits(), (-0.0f64).to_bits());
        assert_eq!(
            unrt_list_set_v128(xs, 0, Value128::int(i64::MAX)),
            Value128::ptr(xs)
        );
        assert_eq!(unrt_list_get_v128(xs, 0), Value128::int(i64::MAX));
        assert_eq!(unrt_list_pop_v128(xs), Value128::float(-0.0));
        assert_eq!(unrt_list_pop_v128(xs), Value128::int(i64::MAX));
        let missing = unrt_list_get_v128(xs, 0);
        assert_eq!(missing.tag(), crate::value::TAG_ERR);
        assert_eq!(display(missing.as_ptr()), "list index out of range");

        // The untouched u64 aliases still read the same stored values.
        unrt_list_push(xs, unrt_obj_int(i64::MIN));
        assert_eq!(int_of(unrt_list_get(xs, 0)), i64::MIN);
        assert_eq!(display(xs), "[-9223372036854775808]");
    }

    /// Task 7 collections batch: every remaining list value bridge accepts
    /// and returns words while the legacy `u64` symbols stay byte-identical.
    #[test]
    fn task7_list_v128_bridges_roundtrip() {
        let elems = [
            Value128::int(i64::MIN),
            Value128::float(1.5),
            Value128::boolean(true),
            Value128::none(),
        ];
        let xs = unrt_list_from_elems_v128(elems.as_ptr(), elems.len() as i64);
        assert_eq!(xs.tag(), crate::value::TAG_PTR);
        let h = xs.as_ptr();
        assert_eq!(unrt_len_v128(h), Value128::int(4));
        assert_eq!(unrt_list_get_v128(h, 0), Value128::int(i64::MIN));
        assert_eq!(unrt_list_get_v128(h, 1).as_f64(), 1.5);
        assert_eq!(unrt_match_seq_len_v128(xs), 4);
        assert_eq!(unrt_match_seq_get_v128(xs, 2), Value128::boolean(true));
        assert_eq!(unrt_list_get_v128(h, 3), Value128::none());
        assert_eq!(unrt_list_contains_v128(h, Value128::float(1.5)), 1);
        assert_eq!(unrt_list_index_of_v128(h, Value128::float(1.5)), 1);

        assert_eq!(unrt_list_set_int_v128(h, 0, 42), xs);
        assert_eq!(unrt_list_get_v128(h, 0), Value128::int(42));
        assert_eq!(unrt_list_insert_v128(h, Value128::int(7), 1), xs);
        assert_eq!(unrt_list_pop_at_v128(h, 1), Value128::int(7));
        assert_eq!(unrt_list_reverse_v128(h), xs);
        assert_eq!(unrt_list_get_v128(h, 0), Value128::none());
        assert_eq!(unrt_list_sort_v128(h), xs);
        assert_eq!(display(h), "[none, true, 1.5, 42]");

        let ints = [i64::MIN, 0, i64::MAX];
        let ys = unrt_list_from_ints_v128(ints.as_ptr(), 3);
        assert_eq!(unrt_list_get_v128(ys.as_ptr(), 2), Value128::int(i64::MAX));
        let floats = [-0.0f64, 1.5];
        let zs = unrt_list_from_floats_v128(floats.as_ptr(), 2);
        assert_eq!(unrt_list_get_v128(zs.as_ptr(), 0).as_f64().to_bits(), (-0.0f64).to_bits());
        let repeated = unrt_list_repeat_int_v128(9, 2);
        assert_eq!(repeated.tag(), crate::value::TAG_PTR);
        assert_eq!(unrt_list_get_v128(repeated.as_ptr(), 1), Value128::int(9));
        assert_eq!(
            unrt_list_get_v128(unrt_list_repeat_float_v128(2.5, 2).as_ptr(), 1),
            Value128::float(2.5)
        );
        assert_eq!(unrt_list_new_v128().tag(), crate::value::TAG_PTR);
    }

    /// D-107 pin, two phases:
    /// 1. A writer parks *inside* its update closure until every reader has
    ///    finished its probes. Any reader needing the writer's lock would time
    ///    out (RED on the old `Mutex<Vec<u64>>` storage).
    /// 2. A second writer publishes a new word while the readers are actively
    ///    probing, and at least one reader must observe it. Both transitions
    ///    change tag *and* payload, so a two-lane torn read matches neither.
    #[test]
    fn concurrent_snapshot() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{mpsc, Arc, Barrier};
        use std::time::{Duration, Instant};

        const READERS: usize = 4;
        const PROBES: usize = 128;
        let xs = list_of(&[11, 22]);
        let old_word = Value128::int(11);
        let new_word = Value128::float(2.5);
        let overlap_word = Value128::boolean(true);
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();

        // Phase 1: the writer holds its update open without holding a lock.
        let writer = std::thread::spawn(move || {
            let announced = AtomicBool::new(false);
            with_list(xs, |v| {
                // Only the first invocation parks. On a genuine CAS retry the
                // main thread may still own `release_tx`, so a second `recv`
                // would block forever; retry invocations skip it entirely.
                if !announced.swap(true, Ordering::Relaxed) {
                    let _ = started_tx.send(());
                    let _ = release_rx.recv();
                }
                v[0] = unrt_obj_float(2.5);
            });
        });
        started_rx.recv().unwrap();

        let (done_tx, done_rx) = mpsc::channel::<()>();
        let saw_overlap = Arc::new(AtomicBool::new(false));
        let barrier = Arc::new(Barrier::new(READERS + 1));
        let readers: Vec<_> = (0..READERS)
            .map(|_| {
                let done_tx = done_tx.clone();
                let saw_overlap = saw_overlap.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    for _ in 0..PROBES {
                        let w0 = list_word_at(xs, 0).expect("element 0 must exist");
                        let w1 = list_word_at(xs, 1).expect("element 1 must exist");
                        assert!(w0 == old_word || w0 == new_word, "torn word: {w0:?}");
                        assert_eq!(w1, Value128::int(22), "neighbouring element changed");
                    }
                    done_tx.send(()).unwrap();

                    // Phase 2: all readers are probing when the writer commits.
                    barrier.wait();
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while Instant::now() < deadline && !saw_overlap.load(Ordering::Acquire) {
                        let w0 = list_word_at(xs, 0).expect("element 0 must exist");
                        let w1 = list_word_at(xs, 1).expect("element 1 must exist");
                        assert!(w0 == new_word || w0 == overlap_word, "torn word: {w0:?}");
                        assert_eq!(w1, Value128::int(22), "neighbouring element changed");
                        if w0 == overlap_word {
                            saw_overlap.store(true, Ordering::Release);
                            break;
                        }
                        std::thread::yield_now();
                    }
                    done_tx.send(()).unwrap();
                })
            })
            .collect();

        let mut completed = 0;
        for _ in 0..READERS {
            if done_rx.recv_timeout(Duration::from_secs(3)).is_ok() {
                completed += 1;
            } else {
                break;
            }
        }
        // Always release the writer so a RED run cannot leave a stuck thread.
        let _ = release_tx.send(());
        writer.join().unwrap();

        // Phase 2: publish while readers are actively probing (barrier ensures
        // every reader has entered its polling loop before this CAS starts).
        let overlap_writer = std::thread::spawn(move || {
            let announced = AtomicBool::new(false);
            with_list(xs, |v| {
                if !announced.swap(true, Ordering::Relaxed) {
                    barrier.wait();
                }
                v[0] = unrt_obj_bool(1);
            });
        });
        for _ in 0..READERS {
            assert!(
                done_rx.recv_timeout(Duration::from_secs(3)).is_ok(),
                "readers did not finish the overlapping-probe phase"
            );
        }
        overlap_writer.join().unwrap();
        for r in readers {
            r.join().unwrap();
        }
        assert_eq!(completed, READERS, "readers must not block behind a writer");
        assert!(
            saw_overlap.load(Ordering::Acquire),
            "at least one reader must observe the concurrently published word"
        );
    }
}
