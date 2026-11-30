//! Native dict objects (tag 7): insertion-ordered key/value pairs with a
//! value-based hash index. Keys remain opaque object handles at the C ABI;
//! the index only speeds up lookup, while `eq_obj` stays authoritative.

use crate::obj::{alloc, eq_obj, err, obj, obj_from_value, value_from_obj, NObj};
use crate::value::Value128;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::Arc;

/// Deterministic, allocation-free hasher for the internal integer-keyed
/// indexes. `RandomState`'s SipHash setup dominates short dict lookups; the
/// in-process index only needs good distribution, not DoS resistance, and
/// collisions are still resolved by `eq_obj` / exact i64 comparison.
#[derive(Default)]
struct FastHasher(u64);

impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        // Generic fallback (only used if a non-integer key reaches an index).
        let mut h = self.0 ^ 0x9e3779b97f4a7c15;
        for &b in bytes {
            h = (h ^ b as u64).wrapping_mul(0xff51afd7ed558ccd);
        }
        self.0 = splitmix64(h);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = splitmix64(i);
    }
    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.0 = splitmix64(i as u64);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = splitmix64(i as u64);
    }
    #[inline]
    fn write_i32(&mut self, i: i32) {
        self.0 = splitmix64(i as u64);
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = splitmix64(i as u64);
    }
}

type FastIndex = HashMap<u64, Vec<usize>, BuildHasherDefault<FastHasher>>;
type FastIntMap = HashMap<i64, (i64, usize), BuildHasherDefault<FastHasher>>;

struct DictData {
    pairs: Vec<(u64, u64)>,
    /// hash -> candidate indices, in insertion order.
    index: FastIndex,
    /// Number of keys per equivalence class (numeric, str, other). Used to
    /// skip the cross-type fallback scan when all keys share the lookup class.
    class_counts: [usize; 3],
    /// Direct storage for statically typed `dict[int, int]`: key -> (value,
    /// index in `pairs` so len()/display() stay correct). Empty otherwise.
    int_map: FastIntMap,
    int_only: bool,
}

/// Equivalence class used by `cmp_obj`: numeric (Int/Float/Bool), Str, other.
fn key_class(p: u64) -> usize {
    unsafe {
        match obj(p).tag {
            0 | 1 | 2 => 0,
            6 => 1,
            _ => 2,
        }
    }
}

/// A value-based hash consistent with `eq_obj`: Int, Float and Bool compare
/// numerically, so they share one canonical f64 bucket. Str hashes by content;
/// everything else shares a tag bucket. `find` also falls back to a full scan
/// because `cmp_obj` has a permissive cross-type `_ => Equal` arm.
fn hash_obj(p: u64) -> u64 {
    unsafe {
        let o = obj(p);
        match o.tag {
            // Integers dominate dict benchmarks; SipHash setup per operation
            // costs more than the lookup itself. splitmix64 is plenty for this
            // in-process index (collisions are resolved by `eq_obj`).
            0 | 2 => splitmix64((o.a as f64).to_bits()),
            1 => splitmix64(o.a as u64),
            6 => {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                crate::strings::str_of(p).as_bytes().hash(&mut h);
                h.finish()
            }
            _ => splitmix64(o.tag as u64),
        }
    }
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e3779b97f4a7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

// D-107: the per-cell `Mutex<DictData>` is gone. A dict's key/value pairs and
// their indexes form one immutable published snapshot; writes clone, mutate a
// private copy, and publish with a single Release CAS. Readers borrow the
// snapshot directly (one Acquire load), so they never block and cannot see a
// half-updated pair/index. `NObj.b` remains an opaque registry index so the C
// ABI handle is unchanged.
struct DictCell {
    current: AtomicPtr<DictData>,
}
// Lock-free append-only registry, published as immutable snapshots like lists.
struct DictRegistry {
    cells: Vec<Arc<DictCell>>,
}
static DICT_REGISTRY: AtomicPtr<DictRegistry> = AtomicPtr::new(std::ptr::null_mut());

fn dict_registry() -> &'static DictRegistry {
    loop {
        let p = DICT_REGISTRY.load(Ordering::Acquire);
        if !p.is_null() {
            return unsafe { &*p };
        }
        let empty = Box::into_raw(Box::new(DictRegistry { cells: Vec::new() }));
        if DICT_REGISTRY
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
        unsafe { drop(Box::from_raw(empty)) };
    }
}

fn dict_cell(p: u64) -> &'static DictCell {
    let idx = unsafe { obj(p).b as usize };
    let mut spins = 0usize;
    let cell = loop {
        if let Some(cell) = dict_registry().cells.get(idx) {
            break cell.clone();
        }
        // Same bounded retry as list_cell: an invalid handle must not hang.
        if spins >= 64 {
            panic!("dict handle index out of bounds: {idx}");
        }
        spins += 1;
        std::hint::spin_loop();
    };
    let ptr = Arc::as_ptr(&cell);
    // SAFETY: the leaked registry holds the `Arc` for the process lifetime.
    unsafe { &*ptr }
}

fn data(p: u64) -> &'static DictData {
    let ptr = dict_cell(p).current.load(Ordering::Acquire);
    debug_assert!(!ptr.is_null(), "dict cell without a published snapshot");
    // SAFETY: snapshots are boxed, published once with Release, never freed.
    unsafe { &*ptr }
}

fn publish(cell: &'static DictCell, old: &'static DictData, next: DictData) -> bool {
    let new = Box::into_raw(Box::new(next));
    let expected = old as *const DictData as *mut DictData;
    match cell.current.compare_exchange(expected, new, Ordering::Release, Ordering::Relaxed) {
        Ok(_) => true,
        Err(_) => {
            // SAFETY: this box was never published, so nobody can read it.
            unsafe { drop(Box::from_raw(new)) };
            false
        }
    }
}

fn clone_data(d: &DictData) -> DictData {
    DictData {
        pairs: d.pairs.clone(),
        index: d.index.clone(),
        class_counts: d.class_counts,
        int_map: d.int_map.clone(),
        int_only: d.int_only,
    }
}

/// D-107 writer loop: every failed CAS restarts from the newest snapshot.
fn update<R>(p: u64, f: impl Fn(&DictData) -> (DictData, R)) -> R {
    let cell = dict_cell(p);
    loop {
        let old = data_of(cell);
        let (next, out) = f(old);
        if publish(cell, old, next) {
            return out;
        }
    }
}

fn data_of(cell: &'static DictCell) -> &'static DictData {
    let ptr = cell.current.load(Ordering::Acquire);
    // SAFETY: same invariant as `data`.
    unsafe { &*ptr }
}

fn with_data<R>(p: u64, f: impl Fn(&mut DictData) -> R) -> R {
    update(p, |d| {
        let mut next = clone_data(d);
        let out = f(&mut next);
        (next, out)
    })
}
pub(crate) fn len(p: u64) -> i64 {
    data(p).pairs.len() as i64
}
pub(crate) fn display_dict(p: u64) -> String {
    // The snapshot is immutable; release it before `display` can re-enter a
    // nested dict handle.
    let d = data(p);
    let parts: Vec<String> = d
        .pairs
        .iter()
        .map(|(k, v)| format!("{}:{}", crate::obj::display(*k), crate::obj::display(*v)))
        .collect();
    format!("{{{}}}", parts.join(", "))
}
fn dict_new(pairs_vec: Vec<(u64, u64)>) -> u64 {
    let mut index: FastIndex = HashMap::default();
    let mut class_counts = [0usize; 3];
    let mut int_map: FastIntMap = HashMap::default();
    let mut int_only = true;
    for (i, (k, v)) in pairs_vec.iter().enumerate() {
        index.entry(hash_obj(*k)).or_default().push(i);
        class_counts[key_class(*k)] += 1;
        if unsafe { obj(*k).tag == 0 && obj(*v).tag == 0 } {
            int_map.insert(unsafe { obj(*k).a }, (unsafe { obj(*v).a }, i));
        } else {
            int_only = false;
        }
    }
    let cell = Arc::new(DictCell {
        current: AtomicPtr::new(Box::into_raw(Box::new(DictData {
            pairs: pairs_vec,
            index,
            class_counts,
            int_map,
            int_only,
        }))),
    });
    let idx = loop {
        let old = dict_registry();
        let idx = old.cells.len();
        let mut cells = old.cells.clone();
        cells.push(cell.clone());
        let new = Box::into_raw(Box::new(DictRegistry { cells }));
        if DICT_REGISTRY
            .compare_exchange(
                old as *const DictRegistry as *mut DictRegistry,
                new,
                Ordering::Release,
                Ordering::Relaxed,
            )
            .is_ok()
        {
            break idx;
        }
        unsafe { drop(Box::from_raw(new)) };
    };
    unsafe { alloc(NObj { tag: 7, a: 0, b: idx as i64 }) }
}

/// Find the first entry matching `key` inside one published snapshot; returns
/// (pair index, hash). Callers read the value from that *same* snapshot, so a
/// concurrent insert cannot invalidate the index between the two steps.
fn find_in(d: &DictData, key: u64) -> Option<(usize, u64)> {
    let h = hash_obj(key);
    if let Some(candidates) = d.index.get(&h) {
        for &i in candidates {
            if i < d.pairs.len() && eq_obj(d.pairs[i].0, key) {
                return Some((i, h));
            }
        }
    }
    // `cmp_obj` treats cross-type keys as equal in several cases. Only pay
    // for the linear fallback when the dict actually contains another key
    // class; homogeneous dicts (the common case) stay O(1).
    let cls = key_class(key);
    if (0..3).any(|c| c != cls && d.class_counts[c] > 0) {
        for (i, (k, _)) in d.pairs.iter().enumerate() {
            if eq_obj(*k, key) {
                return Some((i, h));
            }
        }
    }
    None
}

#[no_mangle]
pub extern "C" fn unrt_dict_from_pairs(ptr: *const u64, len: i64) -> u64 {
    if ptr.is_null() || len < 0 {
        return err("unrt: bad dict pairs pointer");
    }
    let raw = unsafe { std::slice::from_raw_parts(ptr, (len * 2) as usize) };
    let mut out = Vec::with_capacity(len as usize);
    for chunk in raw.chunks_exact(2) {
        if chunk[0] == 0 || chunk[1] == 0 {
            return err("unrt: dict key or value is not an object");
        }
        out.push((chunk[0], chunk[1]));
    }
    dict_new(out)
}

/// Single-snapshot lookup shared by the `u64` and `Value128` bridges. Error
/// handles and messages are unchanged from the original implementation.
fn dict_get_impl(dict: u64, key: u64) -> Result<u64, u64> {
    unsafe {
        if obj(dict).tag != 7 {
            return Err(err("unrt: dict argument is not a dict"));
        }
        if key == 0 {
            return Err(err("unrt: dict key is not an object"));
        }
        let d = data(dict);
        if d.int_only && obj(key).tag == 0 {
            return match d.int_map.get(&obj(key).a).copied() {
                Some((v, _)) => Ok(crate::obj::unrt_obj_int(v)),
                None => Err(err(&format!(
                    "key '{}' not found in dictionary",
                    crate::obj::display(key)
                ))),
            };
        }
        match find_in(d, key) {
            Some((i, _)) => Ok(d.pairs[i].1),
            None => Err(err(&format!(
                "key '{}' not found in dictionary",
                crate::obj::display(key)
            ))),
        }
    }
}

#[no_mangle]
pub extern "C" fn unrt_dict_get(dict: u64, key: u64) -> u64 {
    match dict_get_impl(dict, key) {
        Ok(v) => v,
        Err(e) => e,
    }
}

/// Value128 dict read: key and result are two-lane words (`extern "sysv64"`).
#[no_mangle]
pub extern "sysv64" fn unrt_dict_get_v128(dict: u64, key: Value128) -> Value128 {
    let key_handle = obj_from_value(key);
    match dict_get_impl(dict, key_handle) {
        Ok(v) => value_from_obj(v),
        Err(e) => Value128::err(e),
    }
}

/// Raw-i64 read for statically typed `dict[int, int]`.
///
/// Success writes `0` to `err_out` and returns the value directly, skipping
/// boxing/unboxing and the boxed-key hash lookup. Failure writes the exact
/// same error object `unrt_dict_get` would produce to `err_out` and returns
/// `0`; the generated call site keeps its usual span/error-site handling.
#[no_mangle]
pub extern "C" fn unrt_dict_get_int(dict: u64, key: i64, err_out: *mut u64) -> i64 {
    unsafe {
        if obj(dict).tag != 7 {
            if !err_out.is_null() {
                *err_out = err("unrt: dict argument is not a dict");
            }
            return 0;
        }
        // Same handle the boxed path receives from `wrap_as_obj(Int)`, so
        // `display()` produces a byte-identical message for missing keys.
        // One snapshot serves both the index probe and the value read.
        let key_h = crate::obj::unrt_obj_int(key);
        let d = data(dict);
        let found = if d.int_only {
            d.int_map.get(&key).copied().map(|(v, _)| v)
        } else {
            find_in(d, key_h).map(|(i, _)| crate::obj::int_of(d.pairs[i].1))
        };
        match found {
            Some(v) => {
                if !err_out.is_null() {
                    *err_out = 0;
                }
                v
            }
            None => {
                let e = err(&format!(
                    "key '{}' not found in dictionary",
                    crate::obj::display(key_h)
                ));
                if !err_out.is_null() {
                    *err_out = e;
                }
                0
            }
        }
    }
}

/// Update/insert a pair in a private `DictData` copy using the published
/// index. Shared by the generic boxed path and the typed int path.
fn insert_pair(d: &mut DictData, key: u64, value: u64) {
    if let Some((i, _)) = find_in(d, key) {
        d.pairs[i].1 = value;
    } else {
        let idx = d.pairs.len();
        let h = hash_obj(key);
        d.pairs.push((key, value));
        d.index.entry(h).or_default().push(idx);
        d.class_counts[key_class(key)] += 1;
    }
}

/// Fast path for statically typed `dict[int, int]`: raw i64 key/value, no
/// boxing, no SipHash, no `eq_obj`. Always returns the dict handle and never
/// produces an error object (the generated call site relies on this contract).
#[no_mangle]
pub extern "C" fn unrt_dict_set_int(dict: u64, key: i64, value: i64) -> u64 {
    // Exactly one published snapshot: the `int_only` probe and the mutation
    // happen inside the same private copy, so a later transition of that flag
    // can never make us mutate a different dict version (round-1 finding).
    with_data(dict, |d| {
        if d.int_only {
            if let Some(&(_, i)) = d.int_map.get(&key) {
                d.pairs[i].1 = crate::obj::unrt_obj_int(value);
                d.int_map.insert(key, (value, i));
            } else {
                let idx = d.pairs.len();
                let key_h = crate::obj::unrt_obj_int(key);
                let value_h = crate::obj::unrt_obj_int(value);
                // `int_map` is authoritative for int-only dicts; `pairs` only
                // backs len()/display(), so the hash bucket index is unnecessary.
                d.pairs.push((key_h, value_h));
                d.int_map.insert(key, (value, idx));
            }
        } else {
            let key_h = crate::obj::unrt_obj_int(key);
            let value_h = crate::obj::unrt_obj_int(value);
            insert_pair(d, key_h, value_h);
        }
    });
    dict
}

/// Snapshot the dict keys into a new list, in insertion order. Mirrors the
/// VM's `dict.keys()` native method (`KeyMap.keys()`).
#[no_mangle]
pub extern "C" fn unrt_dict_keys(dict: u64) -> u64 {
    unsafe {
        if obj(dict).tag != 7 {
            return err("unrt: keys target is not a dict");
        }
        let keys: Vec<u64> = data(dict).pairs.iter().map(|(k, _)| *k).collect();
        crate::list::unrt_list_from_elems(keys.as_ptr(), keys.len() as i64)
    }
}

/// Snapshot the dict values into a new list, in insertion order. Mirrors the
/// VM's `dict.values()` native method (`KeyMap.values()`).
#[no_mangle]
pub extern "C" fn unrt_dict_values(dict: u64) -> u64 {
    unsafe {
        if obj(dict).tag != 7 {
            return err("unrt: values target is not a dict");
        }
        let values: Vec<u64> = data(dict).pairs.iter().map(|(_, v)| *v).collect();
        crate::list::unrt_list_from_elems(values.as_ptr(), values.len() as i64)
    }
}

/// Remove every entry from a dict. Returns the dict handle on success (so the
/// existing self-return error gate applies) and an error handle otherwise.
#[no_mangle]
pub extern "C" fn unrt_dict_clear(dict: u64) -> u64 {
    unsafe {
        if obj(dict).tag != 7 {
            return err("unrt: clear target is not a dict");
        }
        with_data(dict, |d| {
            d.pairs.clear();
            d.index.clear();
            d.class_counts = [0; 3];
            d.int_map.clear();
            // Keep `int_only`: it is a property of the dict's key/value types,
            // not of its current contents, and the fast paths rely on it.
        });
    }
    dict
}

fn dict_set_impl(dict: u64, key: u64, value: u64) -> Result<(), u64> {
    unsafe {
        if obj(dict).tag != 7 {
            return Err(err("unrt: dict argument is not a dict"));
        }
        if key == 0 || value == 0 {
            return Err(err("unrt: dict key or value is not an object"));
        }
        // Find, insert and refresh `int_map` in one private copy, then publish
        // once: no reader can observe a pair without its matching index entry.
        with_data(dict, |d| {
            insert_pair(d, key, value);
            if d.int_only && obj(key).tag == 0 && obj(value).tag == 0 {
                let idx = d.pairs.len() - 1;
                d.int_map.insert(obj(key).a, (obj(value).a, idx));
            }
        });
    }
    Ok(())
}

#[no_mangle]
pub extern "C" fn unrt_dict_set(dict: u64, key: u64, value: u64) -> u64 {
    match dict_set_impl(dict, key, value) {
        Ok(()) => dict,
        Err(e) => e,
    }
}

/// Value128 dict write: both key and value are two-lane words.
#[no_mangle]
pub extern "sysv64" fn unrt_dict_set_v128(dict: u64, key: Value128, value: Value128) -> Value128 {
    match dict_set_impl(dict, obj_from_value(key), obj_from_value(value)) {
        Ok(()) => Value128::ptr(dict),
        Err(e) => Value128::err(e),
    }
}

// ---- Task 7 remaining collection bridges ----------------------------------
//
// Every wrapper below is additive: the legacy `u64` symbol stays byte-for-byte
// unchanged until Task 8 cutover. `dict`/`list` receiver handles stay `u64`
// (opaque storage handles, as in the Task 3 bridges); only values crossing the
// ABI become `Value128`.

/// Word array in (key, value pairs) → new dict word. Decoded handles live only
/// inside this call (D-110 borrow-only contract).
#[no_mangle]
pub extern "sysv64" fn unrt_dict_from_pairs_v128(ptr: *const Value128, len: i64) -> Value128 {
    if ptr.is_null() || len < 0 {
        return Value128::err(err("unrt: bad dict pairs pointer"));
    }
    let words = unsafe { std::slice::from_raw_parts(ptr, (len * 2) as usize) };
    let handles: Vec<u64> = words.iter().map(|w| obj_from_value(*w)).collect();
    value_from_obj(unrt_dict_from_pairs(handles.as_ptr(), len))
}

/// Typed int read with a value-carrying error out-param. A successful legacy
/// out-param is the null handle `0`; that maps to `Value128::ptr(0)` (a null
/// pointer word), and a failure maps to `Value128::err(handle)` — both keep the
/// generated call site's "is the out-param nonzero" contract intact.
#[no_mangle]
pub extern "sysv64" fn unrt_dict_get_int_v128(
    dict: u64,
    key: i64,
    err_out: *mut Value128,
) -> i64 {
    let mut legacy_err = 0u64;
    let value = unrt_dict_get_int(dict, key, &mut legacy_err);
    if !err_out.is_null() {
        let word = if legacy_err == 0 {
            Value128::ptr(0)
        } else {
            Value128::err(legacy_err)
        };
        unsafe { *err_out = word };
    }
    value
}

#[no_mangle]
pub extern "sysv64" fn unrt_dict_set_int_v128(dict: u64, key: i64, value: i64) -> Value128 {
    Value128::ptr(unrt_dict_set_int(dict, key, value))
}

#[no_mangle]
pub extern "sysv64" fn unrt_dict_keys_v128(dict: u64) -> Value128 {
    value_from_obj(unrt_dict_keys(dict))
}

#[no_mangle]
pub extern "sysv64" fn unrt_dict_values_v128(dict: u64) -> Value128 {
    value_from_obj(unrt_dict_values(dict))
}

#[no_mangle]
pub extern "sysv64" fn unrt_dict_clear_v128(dict: u64) -> Value128 {
    value_from_obj(unrt_dict_clear(dict))
}

/// W-2026-11-26-P02B A-06 / D-107: direct tests of the `with_data` snapshot
/// update. No `&'static mut` escapes, and every ABI-visible value stays
/// byte-identical.
#[cfg(test)]
mod p02b_tests {
    use super::*;
    use crate::obj::{display, int_of, unrt_obj_int};
    use std::thread;

    fn empty_dict() -> u64 {
        let pairs = vec![unrt_obj_int(0), unrt_obj_int(0)];
        let d = unrt_dict_from_pairs(pairs.as_ptr(), 1);
        unrt_dict_clear(d);
        d
    }

    #[test]
    fn a06_with_data_preserves_pairs_index_and_int_map() {
        let d = empty_dict();
        unrt_dict_set(d, unrt_obj_int(1), unrt_obj_int(10));
        unrt_dict_set_int(d, 2, 20);
        assert_eq!(len(d), 2);
        assert_eq!(display(d), "{1:10, 2:20}");
        assert_eq!(int_of(unrt_dict_get(d, unrt_obj_int(1))), 10);
        assert_eq!(unrt_dict_get_int(d, 2, std::ptr::null_mut()), 20);

        with_data(d, |data| {
            assert_eq!(data.pairs.len(), 2);
            assert!(data.int_only);
            assert_eq!(data.int_map.get(&1).map(|v| v.0), Some(10));
            assert_eq!(data.int_map.get(&2).map(|v| v.0), Some(20));
        });
        assert_eq!(display(unrt_dict_keys(d)), "[1, 2]");
        assert_eq!(display(unrt_dict_values(d)), "[10, 20]");

        unrt_dict_clear(d);
        assert_eq!(len(d), 0);
        assert_eq!(display(d), "{}");
        with_data(d, |data| assert!(data.index.is_empty() && data.int_map.is_empty()));
    }

    #[test]
    fn v128_dict_bridges_roundtrip_and_keep_u64_alias() {
        let d = empty_dict();
        assert_eq!(
            unrt_dict_set_v128(d, Value128::int(1), Value128::int(42)),
            Value128::ptr(d)
        );
        assert_eq!(unrt_dict_get_v128(d, Value128::int(1)), Value128::int(42));
        assert_eq!(
            unrt_dict_set_v128(d, Value128::int(1), Value128::int(43)),
            Value128::ptr(d)
        );
        assert_eq!(unrt_dict_get_v128(d, Value128::int(1)), Value128::int(43));
        // The legacy u64 symbol sees the same boxed value.
        assert_eq!(display(unrt_dict_get(d, unrt_obj_int(1))), "43");
        let missing = unrt_dict_get_v128(d, Value128::int(2));
        assert_eq!(missing.tag(), crate::value::TAG_ERR);
        assert_eq!(display(missing.as_ptr()), "key '2' not found in dictionary");
    }

    /// Task 7 collections batch: word arrays, self-return bridges and the
    /// `*mut Value128` error out-param must reproduce the legacy semantics.
    #[test]
    fn task7_dict_v128_bridges_roundtrip() {
        let pairs = [Value128::int(1), Value128::int(10), Value128::int(2), Value128::int(20)];
        let d = unrt_dict_from_pairs_v128(pairs.as_ptr(), 2);
        assert_eq!(display(d.as_ptr()), "{1:10, 2:20}");
        assert_eq!(unrt_dict_get_int_v128(d.as_ptr(), 1, std::ptr::null_mut()), 10);

        let mut err_word = Value128::int(999);
        assert_eq!(unrt_dict_get_int_v128(d.as_ptr(), 1, &mut err_word), 10);
        assert_eq!(err_word, Value128::ptr(0));

        assert_eq!(unrt_dict_get_int_v128(d.as_ptr(), 3, &mut err_word), 0);
        assert_eq!(err_word.tag(), crate::value::TAG_ERR);
        assert_eq!(display(err_word.as_ptr()), "key '3' not found in dictionary");

        assert_eq!(unrt_dict_set_int_v128(d.as_ptr(), 3, 30), d);
        assert_eq!(display(unrt_dict_values_v128(d.as_ptr()).as_ptr()), "[10, 20, 30]");
        assert_eq!(display(unrt_dict_keys_v128(d.as_ptr()).as_ptr()), "[1, 2, 3]");
        assert_eq!(unrt_dict_clear_v128(d.as_ptr()), d);
        assert_eq!(len(d.as_ptr()), 0);
    }

    #[test]
    fn a06_with_data_serializes_concurrent_writers() {
        let d = empty_dict();
        let threads: Vec<_> = (0..4)
            .map(|base| {
                let d = d;
                thread::spawn(move || {
                    for i in 0..100 {
                        unrt_dict_set_int(d, base * 100 + i, i);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(len(d), 400);
        with_data(d, |data| {
            for base in 0..4 {
                for i in 0..100 {
                    let key = base * 100 + i;
                    assert_eq!(data.int_map.get(&key).map(|v| v.0), Some(i));
                }
            }
        });
    }
}
