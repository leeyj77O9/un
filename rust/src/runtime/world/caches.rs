
use super::WORLD;
use std::cell::RefCell;
use crate::runtime::obj::{Obj, int_obj, plain, str_obj};

pub const MAX_POOL_SIZE: usize = 10000;
pub const MAX_POOLED_LEN: usize = 1000;

pub(crate) const REGISTERED_TYPES: &[&str] = &[
    "obj", "error", "null", "none", "any", "int", "float", "bool", "str", "date", "list", "tuple",
    "set", "dict", "func", "iter", "spread", "future", "type", "module", "T", "U", "...", "skip",
    "break", "__uninitialized__",
];

pub(crate) fn with_intern_type<R>(
    name: &str,
    f: impl FnOnce(Option<&std::rc::Rc<str>>) -> R,
) -> R {
    WORLD.with(|w| {
        let w = w.borrow();
        match w.type_cache.get(name) {
            Some(t) => f(Some(t)),
            None => f(None),
        }
    })
}


pub fn intern_type(name: &str) -> std::rc::Rc<str> {
    WORLD.with(|w| {
        let mut w = w.borrow_mut();
        if let Some(t) = w.type_cache.get(name) {
            return t.clone();
        }
        let t: std::rc::Rc<str> = std::rc::Rc::from(name);
        w.type_cache.insert(name.to_owned(), t.clone());
        t
    })
}
pub fn obj_type() -> std::rc::Rc<str> {
    WORLD.with(|w| w.borrow().type_cache["obj"].clone())
}
pub fn str_type() -> std::rc::Rc<str> {
    WORLD.with(|w| w.borrow().type_cache["str"].clone())
}
pub fn int_type() -> std::rc::Rc<str> {
    WORLD.with(|w| w.borrow().type_cache["int"].clone())
}
pub fn bool_type() -> std::rc::Rc<str> {
    WORLD.with(|w| w.borrow().type_cache["bool"].clone())
}
pub fn none_type() -> std::rc::Rc<str> {
    WORLD.with(|w| w.borrow().type_cache["none"].clone())
}

pub fn none_obj() -> Obj {
    WORLD.with(|w| {
        let mut w = w.borrow_mut();
        if let Some(n) = &w.none {
            return n.clone();
        }
        let o = plain(w.type_cache["none"].clone());
        w.none = Some(o.clone());
        o
    })
}
pub fn null_obj() -> Obj {
    WORLD.with(|w| {
        let mut w = w.borrow_mut();
        if let Some(n) = &w.null {
            return n.clone();
        }
        let o = plain(w.type_cache["null"].clone());
        w.null = Some(o.clone());
        o
    })
}

// ---------------------------------------------------------------------------
// Dedicated thread-local caches for the hot singleton / small-int objects.
//
// These used to be fields of the giant `WORLD` RefCell, so every int/bool/
// sentinel lookup paid a `WORLD.with(|w| w.borrow_mut())` plus a Vec/Option
// lookup and an `Rc` clone. `int_ops` touches them millions of times, so the
// accumulated WORLD traffic was measurable. Keeping them in their own
// thread_local removes that round trip while preserving identity semantics:
// one canonical `Rc` per value, shared for the lifetime of the cache.
// ---------------------------------------------------------------------------

const INT_CACHE_LOW: i64 = -1024;
const INT_CACHE_HIGH: i64 = 100000;

struct ObjCaches {
    int_cache: Vec<Obj>,
    uninitialized: Option<Obj>,
    true_: Option<Obj>,
    false_: Option<Obj>,
    /// Interned type names cached here so creating Int/Float values does not
    /// borrow the large global WORLD RefCell every time.
    int_type: Option<std::rc::Rc<str>>,
    float_type: Option<std::rc::Rc<str>>,
}

impl ObjCaches {
    fn new() -> Self {
        Self {
            int_cache: Vec::new(),
            uninitialized: None,
            true_: None,
            false_: None,
            int_type: None,
            float_type: None,
        }
    }
}

fn int_type_cached() -> std::rc::Rc<str> {
    OBJ_CACHES.with(|c| {
        let mut c = c.borrow_mut();
        c.int_type
            .get_or_insert_with(|| WORLD.with(|w| w.borrow().type_cache["int"].clone()))
            .clone()
    })
}

pub fn float_type_cached() -> std::rc::Rc<str> {
    OBJ_CACHES.with(|c| {
        let mut c = c.borrow_mut();
        c.float_type
            .get_or_insert_with(|| WORLD.with(|w| w.borrow().type_cache["float"].clone()))
            .clone()
    })
}

thread_local! {
    static OBJ_CACHES: RefCell<ObjCaches> = RefCell::new(ObjCaches::new());
}

/// Drop and rebuild the dedicated caches. Mirrors the old behaviour where
/// `world::reset()` replaced the whole `World` (and therefore dropped these
/// fields), so stale pre-reset sentinels/ints never compare equal to fresh
/// ones and the small-int pool is rebuilt against the new interned type name.
pub(crate) fn reset_obj_caches() {
    OBJ_CACHES.with(|c| *c.borrow_mut() = ObjCaches::new());
}

pub fn uninitialized_obj() -> Obj {
    OBJ_CACHES.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(u) = &c.uninitialized {
            return u.clone();
        }
        // Lazy: only the first miss needs the WORLD interned type name.
        let type_name = WORLD.with(|w| w.borrow().type_cache["__uninitialized__"].clone());
        let o = plain(type_name);
        c.uninitialized = Some(o.clone());
        o
    })
}
pub fn is_uninitialized(o: &Obj) -> bool {
    // Immutable borrow of the dedicated cache + ptr_eq, equivalent to the old
    // immutable WORLD borrow. After reset the cache is empty, so a stale
    // pre-reset sentinel compares false just as before.
    OBJ_CACHES.with(|c| {
        c.borrow()
            .uninitialized
            .as_ref()
            .is_some_and(|u| std::rc::Rc::ptr_eq(o, u))
    })
}

pub fn bool_obj(value: bool) -> Obj {
    OBJ_CACHES.with(|c| {
        let mut c = c.borrow_mut();
        let slot = if value { &mut c.true_ } else { &mut c.false_ };
        if let Some(b) = slot {
            return b.clone();
        }
        let type_name = WORLD.with(|w| w.borrow().type_cache["bool"].clone());
        let o = crate::runtime::obj::bool_obj_new(value, type_name);
        *slot = Some(o.clone());
        o
    })
}

pub fn int_cached(value: i64) -> Obj {
    if value < INT_CACHE_LOW || value > INT_CACHE_HIGH {
        return int_obj(value, int_type_cached());
    }
    OBJ_CACHES.with(|c| {
        let mut c = c.borrow_mut();
        if c.int_cache.is_empty() {
            let int_name = WORLD.with(|w| w.borrow().type_cache["int"].clone());
            for i in INT_CACHE_LOW..=INT_CACHE_HIGH {
                c.int_cache.push(int_obj(i, int_name.clone()));
            }
        }
        c.int_cache[(value - INT_CACHE_LOW) as usize].clone()
    })
}

pub fn str_pooled(value: &str) -> Obj {
    if value.encode_utf16().count() > MAX_POOLED_LEN {
        return str_obj(std::rc::Rc::from(value), str_type());
    }
    WORLD.with(|w| {
        let mut w = w.borrow_mut();
        let key: std::rc::Rc<str> = std::rc::Rc::from(value);
        if let Some(o) = w.str_pool.get(&key) {
            return o.clone();
        }
        if w.str_pool_size >= MAX_POOL_SIZE {
            w.str_pool.clear();
            w.str_pool_size = 0;
        }
        let o = str_obj(
            key.clone(),
            w.type_cache["str"].clone(),
        );
        w.str_pool.insert(key, o.clone());
        w.str_pool_size += 1;
        o
    })
}

// ---------------------------------------------------------------------------
// Content-addressed keys for the runtime module cache.
//
// `module::load` used to key the cache by canonical path alone. In a
// long-lived process (LSP, playground, `go`/`wait`, repeated `use` after an
// edit) that kept serving exports compiled from stale source and kept the old
// program's JIT/TIR entries, translated plans and class registrations alive.
// The key stays the canonical path — the format `module_cache_get/remove`
// callers (and the unload tests) expect — but every lookup is now gated by a
// digest of exactly the source bytes `module::load_inner` compiles. When the
// digest changes the cached entry is retired through `module_cache_remove`,
// the single cleanup path that releases JIT entries, plans and module-owned
// classes. The effective key is therefore (canonical path, content digest)
// even though the map itself remains path-addressed.
// ---------------------------------------------------------------------------

thread_local! {
    static MODULE_DIGESTS: RefCell<std::collections::HashMap<String, u64>> =
        RefCell::new(std::collections::HashMap::new());
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

fn fnv1a(bytes: &[u8], seed: u64) -> u64 {
    let mut hash = seed;
    for &byte in bytes {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Resolve the actual source path a module import compiles: the `.un` file,
/// the directory's `mod.un`, or the directory itself (all `.un` children).
fn module_source_path(path: &str) -> std::path::PathBuf {
    let file = if path.ends_with(".un") {
        std::path::PathBuf::from(path)
    } else {
        std::path::PathBuf::from(format!("{path}.un"))
    };
    if file.is_file() {
        return file;
    }
    let dir = std::path::Path::new(path);
    if dir.is_dir() {
        return dir.to_path_buf();
    }
    file
}

/// Digest exactly the files `module::load_inner` would compile for `path`.
/// File names are mixed in for directory modules so adding/removing a member
/// changes the digest even when the remaining bytes are unchanged.
fn module_source_digest(path: &str) -> u64 {
    let source = module_source_path(path);
    if source.is_file() {
        return match std::fs::read(&source) {
            Ok(bytes) => fnv1a(&bytes, FNV_OFFSET),
            Err(_) => FNV_OFFSET,
        };
    }
    if source.is_dir() {
        let mod_path = source.join("mod.un");
        let files: Vec<std::path::PathBuf> = if mod_path.is_file() {
            vec![mod_path]
        } else {
            let mut files = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&source) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_file() && path.extension().map(|e| e == "un").unwrap_or(false) {
                        files.push(path);
                    }
                }
            }
            files.sort_by_key(|p| p.display().to_string());
            files
        };
        let mut buffer = Vec::new();
        for file in files {
            let name = file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            buffer.extend_from_slice(name.as_bytes());
            buffer.push(0);
            if let Ok(bytes) = std::fs::read(&file) {
                buffer.extend_from_slice(&bytes);
            }
            buffer.push(0);
        }
        return fnv1a(&buffer, FNV_OFFSET);
    }
    // Missing source: `module::load` will produce the canonical "not found"
    // panic. Keep the key stable for that path instead of varying it.
    fnv1a(path.as_bytes(), FNV_OFFSET)
}

/// Return the canonical-path cache key for a module source, first retiring
/// the cached entry when the source bytes changed since it was produced.
///
/// The retirement goes through `module_cache_remove` — the existing internal
/// cleanup path that releases JIT/TIR entries (`jit_cache::clear_program`),
/// translated plans (`vm::clear_plan_cache`) and classes introduced by the old
/// load (`unregister_class`). This happens before the caller can hit the cache,
/// so an edited module is always recompiled with a fresh `Program.id`.
/// Path resolution, class registration and traceback source paths remain the
/// caller's responsibility and are untouched.
pub(crate) fn module_cache_key(path: &str) -> String {
    let source = module_source_path(path);
    let canonical = match std::fs::canonicalize(&source) {
        Ok(resolved) => resolved.display().to_string(),
        Err(_) => source.display().to_string(),
    };
    let digest = module_source_digest(&canonical);
    let changed = MODULE_DIGESTS.with(|digests| {
        let mut digests = digests.borrow_mut();
        match digests.insert(canonical.clone(), digest) {
            Some(previous) => previous != digest,
            None => false,
        }
    });
    if changed {
        super::module_cache_remove(&canonical);
    }
    canonical
}
