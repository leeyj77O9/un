//! List operations.

use std::alloc::{alloc as sys_alloc, Layout};
use std::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::obj::{
    alloc, cmp_obj, eq_obj, err, obj, obj_from_value, seq_len, unrt_obj_float, unrt_obj_int,
    unrt_obj_none, value_from_obj, NObj,
};
use crate::value::Value128;

// W-2026-12-01-PHASE2-LISTLOCK: element access no longer takes a lock.
//
// A list handle is a leaked `NObj` whose `b` carries a `*const ListCell`. The
// cell has a stable address and lives for the whole process, exactly like the
// `*const FieldBlock` that `class.rs:427` already stores in `b` for instances.
// `NObj.b` is NRT-internal: `rust/src/unrt.rs` (the VM bridge) never reads it,
// and `dict.rs` keeps its own table-index meaning for tag 7.
//
// A list is a chain of immutable *generations*:
//
//   ListSnap { ptr: *const AtomicU64, cap: usize, len: AtomicUsize }
//   ListCell { snap: AtomicPtr<ListSnap>, grow: Mutex<()> }
//
// A reader takes no lock: `cell.snap.load(Acquire)` picks a generation, and
// `len` and the element are read from **that same snap**. Reading `len` from
// the snap is what keeps the read inside that snap's own `cap` — pairing an
// older `ptr` with a separately-atomic `len` would read past a grown buffer.
// Nothing is ever freed: the cell, every snap, and every element buffer are
// leaked, so a reader that keeps an older generation can never touch freed
// memory, and `alloc` never recycles a handle, so the cache cannot suffer an ABA.
// (Trade-off, F-1/TD: this accumulates; acceptable for a short-lived no-VM
// exe and NRT's existing process-lifetime arena, NOT a bound for long-running
// processes. Safe reclamation would need epoch/hazard-pointer tracking.)
//
// Writers run under `cell.grow`, and each operation publishes its result the
// way a mutex unlock would:
//   append  — store the slot (Release), then publish `len` (Release): a reader
//           that sees the new length also sees the element, and can never see
//           a `len` covering a slot that is not written yet.
//   pop     — publish the shorter `len` first, so the popped slot is never
//           inside the published range.
//   set     — one Release word store: readers see the old word or the new one.
//   clear   — `len = 0`.
//   insert / remove / reverse / sort / step-1 slice splice — copy-on-write: a
//           brand-new snap is published, so a reader sees the whole old list
//           or the whole new list, never a half-shifted array. These ops are
//           already O(n), so the extra copy is a constant factor.
// Growth is capacity doubling only (`cap == 0` -> 1, else `cap * 2`) and old
// generations are never freed. Per-push copy-on-write was rejected: mergesort's
// merge loop would copy O(n^2 log n) words, far more than an uncontended mutex.
//
// `NObj.a` stays the length mirror for `unrt_list_len` and is updated on every
// mutation, and the process-global `LIST_DATA` table is gone: cells are leaked.

struct ListSnap {
    ptr: *const AtomicU64,
    cap: usize,
    len: AtomicUsize,
}

pub(crate) struct ListCell {
    snap: AtomicPtr<ListSnap>,
    grow: Mutex<()>,
}

// W-2026-11-29-PERF-V6-LISTCACHE kept as-is, now mapping `handle -> cell`.
// A per-thread (thread_local!) cache was measured and rejected: its TLS lookup
// cost more than the uncontended global mutex.
const LIST_CACHE_SLOTS: usize = 1024;
static LIST_CACHE_KEYS: [AtomicU64; LIST_CACHE_SLOTS] =
    [const { AtomicU64::new(0) }; LIST_CACHE_SLOTS];
static LIST_CACHE_PTRS: [AtomicU64; LIST_CACHE_SLOTS] =
    [const { AtomicU64::new(0) }; LIST_CACHE_SLOTS];

/// Allocate a zero-initialised element buffer of exactly `cap` words. The
/// buffer is never freed: NRT leaks every value it publishes.
unsafe fn alloc_elements(cap: usize) -> *const AtomicU64 {
    if cap == 0 {
        return std::ptr::dangling::<AtomicU64>();
    }
    let layout = Layout::array::<AtomicU64>(cap).expect("list element capacity");
    let p = sys_alloc(layout) as *mut AtomicU64;
    if p.is_null() {
        panic!("out of memory allocating a list buffer");
    }
    for i in 0..cap {
        p.add(i).write(AtomicU64::new(0));
    }
    p
}

/// One element slot of a generation. `i` is always `< cap` of the snap it
/// belongs to, which is what keeps every read inside the published buffer.
/// The returned reference is `'static` because every generation buffer is
/// leaked for the lifetime of the process.
fn elem(ptr: *const AtomicU64, i: usize) -> &'static AtomicU64 {
    unsafe { &*ptr.add(i) }
}

fn cell_of(p: u64) -> &'static ListCell {
    // `alloc` returns 8-byte-aligned leaked boxes, so the low pointer bits are
    // zero; bits 3..12 give a cheap direct-mapped index with no hashing.
    let slot = ((p >> 3) as usize) & (LIST_CACHE_SLOTS - 1);
    let key = LIST_CACHE_KEYS[slot].load(Ordering::Acquire);
    if key == p {
        unsafe { &*(LIST_CACHE_PTRS[slot].load(Ordering::Relaxed) as *const ListCell) }
    } else {
        // Cache miss: `NObj.b` is the cell pointer, written once in `list_new`
        // and never mutated afterwards, so the mapping is immutable. Claim an
        // empty slot with a pending marker (real handles are 8-byte aligned,
        // so bit 0 is never set); the slot is never overwritten, so a reader
        // that sees a fully published key can never observe a pointer
        // belonging to a different handle.
        let cell = unsafe { &*(obj(p).b as *const ListCell) };
        if LIST_CACHE_KEYS[slot]
            .compare_exchange(0, p | 1, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            LIST_CACHE_PTRS[slot].store(cell as *const ListCell as u64, Ordering::Relaxed);
            LIST_CACHE_KEYS[slot].store(p, Ordering::Release);
        }
        cell
    }
}

fn snap_of(p: u64) -> &'static ListSnap {
    unsafe { &*cell_of(p).snap.load(Ordering::Acquire) }
}

/// Read one element lock-free. `None` means the same out-of-range the old
/// locked path reported.
pub(crate) fn list_read_at(list: u64, idx: i64) -> Option<u64> {
    let snap = snap_of(list);
    let len = snap.len.load(Ordering::Acquire);
    index_of(len, idx).map(|i| elem(snap.ptr, i).load(Ordering::Acquire))
}

/// Replica of the old `index(v, idx)`: a negative index gets exactly one
/// `+ len` adjustment, and only `0 <= i < len` is in range.
fn index_of(len: usize, idx: i64) -> Option<usize> {
    let i = if idx < 0 { len as i64 + idx } else { idx };
    if i >= 0 && (i as usize) < len { Some(i as usize) } else { None }
}
fn index(v: &[u64], idx: i64) -> Option<usize> {
    index_of(v.len(), idx)
}

/// Published element count (the generation's own `len`), used where the D-107
/// rule requires the published length instead of the `NObj.a` mirror.
pub(crate) fn list_len(list: u64) -> i64 {
    snap_of(list).len.load(Ordering::Acquire) as i64
}

/// Lock-free snapshot of a whole generation. All former read-only `with_list`
/// users use this: the result is a private `Vec`, so no alias escapes.
pub(crate) fn list_snapshot(list: u64) -> Vec<u64> {
    let snap = snap_of(list);
    let len = snap.len.load(Ordering::Acquire);
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        out.push(elem(snap.ptr, i).load(Ordering::Acquire));
    }
    out
}

/// Exclusive writer for one cell, handed out only while `grow` is held.
pub(crate) struct ListWriter {
    cell: &'static ListCell,
    snap: &'static ListSnap,
}

impl ListWriter {
    fn len(&self) -> usize {
        self.snap.len.load(Ordering::Relaxed)
    }
    fn get(&self, i: usize) -> u64 {
        elem(self.snap.ptr, i).load(Ordering::Relaxed)
    }
    /// Single-word update: readers see the old word or the new word.
    fn set(&self, i: usize, value: u64) {
        elem(self.snap.ptr, i).store(value, Ordering::Release)
    }
    fn snapshot(&self) -> Vec<u64> {
        let len = self.len();
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            out.push(self.get(i));
        }
        out
    }
    fn push(&mut self, value: u64) {
        let len = self.len();
        if len < self.snap.cap {
            // In-place append: the slot is published before the length.
            elem(self.snap.ptr, len).store(value, Ordering::Release);
            self.snap.len.store(len + 1, Ordering::Release);
        } else {
            // Capacity doubling only. The old generation keeps its own frozen
            // `len`, so a reader that still holds it stays inside its `cap`.
            let cap = if self.snap.cap == 0 { 1 } else { self.snap.cap * 2 };
            let ptr = unsafe { alloc_elements(cap) };
            for i in 0..len {
                elem(ptr, i).store(elem(self.snap.ptr, i).load(Ordering::Relaxed), Ordering::Relaxed);
            }
            elem(ptr, len).store(value, Ordering::Relaxed);
            let snap = Box::leak(Box::new(ListSnap {
                ptr,
                cap,
                len: AtomicUsize::new(len + 1),
            }));
            self.cell.snap.store(snap as *mut ListSnap, Ordering::Release);
            self.snap = snap;
        }
    }
    fn pop(&mut self) -> Option<u64> {
        let len = self.len();
        if len == 0 {
            return None;
        }
        let value = self.get(len - 1);
        // Publish the shorter length first: the popped slot leaves the range.
        self.snap.len.store(len - 1, Ordering::Release);
        Some(value)
    }
    fn clear(&self) {
        self.snap.len.store(0, Ordering::Release);
    }
    /// Copy-on-write: publish a complete new generation so a reader never sees
    /// a half-applied multi-slot mutation (insert shift, splice, reverse, sort).
    fn publish(&mut self, items: Vec<u64>) {
        let cap = items.len();
        let ptr = unsafe { alloc_elements(cap) };
        for (i, item) in items.iter().enumerate() {
            elem(ptr, i).store(*item, Ordering::Relaxed);
        }
        let snap = Box::leak(Box::new(ListSnap {
            ptr,
            cap,
            len: AtomicUsize::new(cap),
        }));
        self.cell.snap.store(snap as *mut ListSnap, Ordering::Release);
        self.snap = snap;
    }
}

/// Mutate one cell under its `grow` mutex. Callers must check the tag first.
pub(crate) fn with_cell<R>(p: u64, f: impl FnOnce(&mut ListWriter) -> R) -> R {
    let cell = cell_of(p);
    let guard = cell.grow.lock().unwrap();
    // Every writer publishes with Release before unlocking, so an Acquire load
    // after acquiring `grow` sees the newest generation and all its words.
    let snap = unsafe { &*cell.snap.load(Ordering::Acquire) };
    let mut writer = ListWriter { cell, snap };
    let out = f(&mut writer);
    drop(guard);
    out
}

pub(crate) fn list_new(items: Vec<u64>) -> u64 {
    let len = items.len();
    let cap = len;
    let ptr = unsafe { alloc_elements(cap) };
    unsafe {
        for (i, item) in items.iter().enumerate() {
            elem(ptr, i).store(*item, Ordering::Relaxed);
        }
        let snap = Box::leak(Box::new(ListSnap {
            ptr,
            cap,
            len: AtomicUsize::new(len),
        }));
        let cell = Box::leak(Box::new(ListCell {
            snap: AtomicPtr::new(snap as *mut ListSnap),
            grow: Mutex::new(()),
        }));
        alloc(NObj { tag: 3, a: len as i64, b: cell as *const ListCell as i64 })
    }
}

#[no_mangle]
pub extern "C" fn unrt_len(o: u64) -> u64 {
    // The VM bridge returns an object handle, not a raw i64.
    let n = unsafe {
        match obj(o).tag {
            3 => obj(o).a,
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
    unsafe { obj(list).a }
}
#[no_mangle]
pub extern "C" fn unrt_list_new() -> u64 {
    list_new(Vec::new())
}
#[no_mangle]
pub extern "C" fn unrt_list_push(list: u64, item: u64) -> u64 {
    with_cell(list, |w| {
        w.push(item);
        let len = w.len() as i64;
        crate::obj::with_obj_mut(list, |o| o.a = len);
    });
    list
}
#[no_mangle]
pub extern "C" fn unrt_list_get(list: u64, idx: i64) -> u64 {
    list_read_at(list, idx).unwrap_or_else(|| err("list index out of range"))
}
/// ARC-00: sequence probes for nested pattern matching. Mirrors the VM's
/// `obj::unpack_items` (lists and tuples are both sequences); invalid inputs
/// report failure through -1 / 0 instead of raising a native error, so a
/// pattern miss stays an ordinary non-match.
#[no_mangle]
pub extern "C" fn unrt_match_seq_len(value: u64) -> i64 {
    unsafe {
        match obj(value).tag {
            3 => obj(value).a,
            14 => crate::obj::seq_len(value),
            _ => -1,
        }
    }
}
#[no_mangle]
pub extern "C" fn unrt_match_seq_get(value: u64, idx: i64) -> u64 {
    unsafe {
        match obj(value).tag {
            3 => list_read_at(value, idx).unwrap_or(0),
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
    match list_read_at(list, idx) {
        Some(p) => crate::obj::int_of(p),
        None => {
            crate::obj::unrt_write_error(err("list index out of range"));
            0
        }
    }
}

#[no_mangle]
pub extern "C" fn unrt_list_set(list: u64, idx: i64, value: u64) -> u64 {
    match with_cell(list, |w| match index_of(w.len(), idx) {
        Some(i) => { w.set(i, value); Ok(()) }
        None => Err(err("list index out of range")),
    }) {
        Ok(()) => list,
        Err(e) => e,
    }
}

/// Raw-i64 write for statically typed `list[int]`: boxes the value once and
/// stores the handle directly, skipping the generated-code boxing round trip.
/// On an out-of-range index it returns the exact same error object as
/// `unrt_list_set` ("list index out of range").
#[no_mangle]
pub extern "C" fn unrt_list_set_int(list: u64, idx: i64, value: i64) -> u64 {
    match with_cell(list, |w| match index_of(w.len(), idx) {
        Some(i) => { w.set(i, crate::obj::unrt_obj_int(value)); Ok(()) }
        None => Err(err("list index out of range")),
    }) {
        Ok(()) => list,
        Err(e) => e,
    }
}

#[no_mangle]
pub extern "C" fn unrt_list_pop(list: u64) -> u64 {
    with_cell(list, |w| {
        let res = w.pop().unwrap_or_else(|| err("list index out of range"));
        let len = w.len() as i64;
        crate::obj::with_obj_mut(list, |o| o.a = len);
        res
    })
}
#[no_mangle]
pub extern "C" fn unrt_list_pop_at(list: u64, idx: i64) -> u64 {
    with_cell(list, |w| match index_of(w.len(), idx) {
        Some(i) => {
            let mut v = w.snapshot();
            let res = v.remove(i);
            w.publish(v);
            let len = w.len() as i64;
            crate::obj::with_obj_mut(list, |o| o.a = len);
            res
        }
        None => err("list index out of range"),
    })
}
#[no_mangle]
pub extern "C" fn unrt_list_insert(list: u64, item: u64, idx: i64) -> u64 {
    with_cell(list, |w| {
        let len = w.len() as i64;
        let i = if idx < 0 { len + idx } else { idx };
        let i = i.clamp(0, len) as usize;
        let mut v = w.snapshot();
        v.insert(i, item);
        w.publish(v);
        let len = w.len() as i64;
        crate::obj::with_obj_mut(list, |o| o.a = len);
    });
    list
}
#[no_mangle]
pub extern "C" fn unrt_list_reverse(list: u64) -> u64 {
    with_cell(list, |w| {
        let mut v = w.snapshot();
        v.reverse();
        w.publish(v);
    });
    list
}
#[no_mangle]
pub extern "C" fn unrt_list_sort(list: u64) -> u64 {
    // Snapshot, sort outside the writer lock, then publish a new generation:
    // `cmp_obj` can re-enter NRT helpers and must never run inside `grow`.
    let mut sorted = list_snapshot(list);
    sorted.sort_by(|a, b| cmp_obj(*a, *b));
    with_cell(list, |w| w.publish(sorted));
    list
}
#[no_mangle]
pub extern "C" fn unrt_list_contains(list: u64, item: u64) -> i64 {
    let mine = list_snapshot(list);
    if mine.iter().any(|p| eq_obj(*p, item)) { 1 } else { 0 }
}
#[no_mangle]
pub extern "C" fn unrt_list_index_of(list: u64, item: u64) -> i64 {
    list_snapshot(list)
        .iter()
        .position(|p| eq_obj(*p, item))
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

// ---------------------------------------------------------------------------
// Slice support (plain no-VM executables).
//
// These are `pub(crate)` on purpose: exposing new `unrt_*` C ABI symbols needs
// ARC-00 approval (SESSION_ARCHITECTURE.md §4 / §4.1). Until that approval is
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
        let mine = list_snapshot(list);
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
            3 => Some(list_snapshot(value)),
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
    let count = list_len(list);
    let (a, mut b, st) = match slice_indices(count, start, end, step) {
        Ok(v) => v,
        Err(e) => return e,
    };
    // Snapshot the RHS before touching the destination, so `xs[1:3] = xs`
    // cannot read a half-updated list.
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
        // Every write is a single-word update, so in-place is publish-safe.
        with_cell(list, |w| {
            for (idx, item) in positions.into_iter().zip(rhs) {
                w.set(idx, item);
            }
        });
        return list;
    }

    // A reversed range is an empty insertion point, not an error.
    if b < a { b = a; }
    let slice_len = b - a;
    let common = slice_len.min(rhs.len() as i64);
    with_cell(list, |w| {
        // Splice shifts many slots, so the result is built in a private Vec
        // and published as one new generation.
        let mut v = w.snapshot();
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
        w.publish(v);
        let len = w.len() as i64;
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
    with_cell(list, |w| w.clear());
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
    use crate::obj::{display, int_of, unrt_obj_is_err, unrt_obj_none};

    fn list_of(values: &[i64]) -> u64 {
        list_new(values.iter().map(|v| unrt_obj_int(*v)).collect())
    }
    fn elems(p: u64) -> Vec<i64> {
        list_snapshot(p).iter().map(|v| int_of(*v)).collect()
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

    /// W-2026-11-26-P02B A-05, re-expressed for W-2026-12-01-PHASE2-LISTLOCK:
    /// the writer API keeps element values and the mirrored length word
    /// consistent, and reads see the published generation.
    #[test]
    fn a05_with_list_preserves_values_and_len_mirror() {
        let xs = unrt_list_new();
        unrt_list_push(xs, unrt_obj_int(10));
        unrt_list_push(xs, unrt_obj_int(20));
        assert_eq!(list_snapshot(xs).len(), 2);
        assert_eq!(unsafe { obj(xs).a }, 2, "NObj.a length mirror");
        assert_eq!(unrt_list_get_int(xs, 0), 10);
        assert_eq!(unrt_list_get_int(xs, 1), 20);

        crate::list::with_cell(xs, |w| w.set(0, unrt_obj_int(99)));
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
        assert_eq!(list_len(xs), 0);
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
        assert_eq!(list_len(xs), 400);
        assert_eq!(display(xs).matches('1').count(), 400);
    }
}

// ---- Value128 bridges (O(1) writes via the cell writer) -------------------
#[no_mangle]
pub extern "sysv64" fn unrt_list_get_v128(list: u64, idx: i64) -> Value128 {
    match list_read_at(list, idx) {
        Some(p) => value_from_obj(p),
        None => Value128::err(err("list index out of range")),
    }
}
#[no_mangle]
pub extern "sysv64" fn unrt_list_push_v128(list: u64, item: Value128) -> Value128 {
    with_cell(list, |w| {
        w.push(obj_from_value(item));
        let len = w.len() as i64;
        crate::obj::with_obj_mut(list, |o| o.a = len);
    });
    Value128::ptr(list)
}
#[no_mangle]
pub extern "sysv64" fn unrt_list_set_v128(list: u64, idx: i64, value: Value128) -> Value128 {
    match with_cell(list, |w| match index_of(w.len(), idx) {
        Some(i) => { w.set(i, obj_from_value(value)); Ok(()) }
        None => Err(err("list index out of range")),
    }) {
        Ok(()) => Value128::ptr(list),
        Err(e) => Value128::err(e),
    }
}
#[no_mangle]
pub extern "sysv64" fn unrt_list_pop_v128(list: u64) -> Value128 {
    with_cell(list, |w| {
        let res = w.pop().map(value_from_obj).unwrap_or_else(|| Value128::err(err("list index out of range")));
        let len = w.len() as i64;
        crate::obj::with_obj_mut(list, |o| o.a = len);
        res
    })
}
#[no_mangle]
pub extern "sysv64" fn unrt_list_insert_v128(list: u64, item: Value128, idx: i64) -> Value128 {
    with_cell(list, |w| {
        let len = w.len() as i64;
        let i = if idx < 0 { len + idx } else { idx };
        let i = i.clamp(0, len) as usize;
        let mut v = w.snapshot();
        v.insert(i, obj_from_value(item));
        w.publish(v);
        let len = w.len() as i64;
        crate::obj::with_obj_mut(list, |o| o.a = len);
    });
    Value128::ptr(list)
}
