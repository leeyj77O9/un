
use cranelift_jit::JITModule;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::LazyLock;
use std::sync::Mutex;
use std::sync::OnceLock;

/// JIT view of the `Value128` tag table. These values are intentionally
/// duplicated from `rust/nrt/src/value.rs`: `nrt` is a `staticlib` and `unvm`
/// has no Rust dependency on it (D-109 in `docs/project/DECISIONS.md`). Keep
/// both tables in lockstep by hand. Tag 2 is reserved here and has no
/// `Value128` constructor: it means "bail -> re-run in the interpreter", never
/// a materialized value and never a user-visible error.
pub const TAG_INT: i64 = 0;     // Value128::int      — payload: full i64
pub const TAG_FLOAT: i64 = 1;   // Value128::float    — payload: exact f64 bits
pub const TAG_BAIL: i64 = 2;    // reserved JIT-only sentinel
pub const TAG_BOOL: i64 = 3;    // Value128::boolean  — payload: 0 / 1
pub const TAG_NONE: i64 = 4;    // Value128::none     — was 5; collided with TAG_ERR
pub const TAG_ERR: i64 = 5;     // Value128::err      — heap error handle, never a JIT result
pub const TAG_INTLIST: i64 = 6; // Value128::ptr      — IntVec handle (NRT TAG_PTR)
pub const TAG_PTR: i64 = TAG_INTLIST;

/// One 128-bit word written through the hidden result pointer and one 128-bit
/// host -> JIT argument. `lo` is the tag lane, `hi` the 64-bit payload, in the
/// same order as `Value128` (D-106: two I64 lanes, RDI/RSI under SystemV).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JitResultWord {
    pub lo: i64,
    pub hi: i64,
}

impl JitResultWord {
    pub const fn new(tag: i64, payload: i64) -> Self {
        Self { lo: tag, hi: payload }
    }

    /// The canonical forced-bail result: tag 2 with a zero payload.
    pub const fn bail() -> Self {
        Self::new(TAG_BAIL, 0)
    }

    pub const fn tag(&self) -> i64 {
        self.lo
    }

    pub const fn payload(&self) -> i64 {
        self.hi
    }
}

/// One 128-bit host -> JIT argument; the lane order matches [`JitResultWord`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JitArg {
    pub tag: i64,
    pub payload: i64,
}

impl JitArg {
    /// Encode an argument's payload lane using its statically known kind.
    pub const fn from_kind(kind: ArgKind, payload: i64) -> Self {
        Self { tag: kind.tag_lane(), payload }
    }
}

/// Byte offsets into the 16-byte hidden result slot. Kept in lockstep with
/// `vm::jit_call`'s `[i64; 2]` out buffer and every JIT-side store.
pub const RESULT_TAG_OFFSET: i32 = 0;
pub const RESULT_VALUE_OFFSET: i32 = 8; // the payload lane

/// Return-kind *bits* used by `jit_bc::ret_kinds` to describe which runtime
/// tags a callee may produce. These are bit flags, not tags: a proto that can
/// return either an Int or an IntList carries `RET_INT | RET_INTLIST`.
pub const RET_INT: u8 = 0x1;
pub const RET_FLOAT: u8 = 0x2;
pub const RET_BOOL: u8 = 0x4;
pub const RET_INTLIST: u8 = 0x8;
const RET_INT_OR_INTLIST: u8 = RET_INT | RET_INTLIST;

/// Map a pure `RET_*` kind to the single tag the JIT expects in the hidden
/// pointer. The heterogeneous `RET_INT | RET_INTLIST` case normalizes to
/// `TAG_INTLIST` because such a callee materializes its Ints as list handles
/// before returning. `None` means no single tag compare can validate it, so
/// the caller must reject the proto.
pub fn ret_kind_to_tag(kind: u8) -> Option<i64> {
    match kind {
        RET_INT => Some(TAG_INT),
        RET_FLOAT => Some(TAG_FLOAT),
        RET_BOOL => Some(TAG_BOOL),
        RET_INTLIST => Some(TAG_INTLIST),
        RET_INT_OR_INTLIST => Some(TAG_INTLIST),
        _ => None,
    }
}

/// Bit positions inside the second JIT argument (`param_tags`, host -> JIT).
///
/// **Two disjoint bit spaces — do not merge them:**
/// * low bits `1 << pos` (plus [`PARAM_MASK_UNSAFE_SHIFT`] for class methods)
///   are the bytecode JIT's *unsafe-param mask*: they mark parameters whose
///   handle/foreign value must bail rather than reach arithmetic;
/// * [`PARAM_MASK_FLOAT_BASE`] / [`PARAM_MASK_BOOL_BASE`] are the high bits
///   `jit_fast` sets for Float/Bool arguments. Those live in the host->JIT
///   `param_tags` word but are never consumed by the unsafe-param check.
pub const PARAM_MASK_FLOAT_BASE: usize = 32;
pub const PARAM_MASK_BOOL_BASE: usize = 40;
/// Class-method calls reserve argument slot 0 for the receiver, so the
/// unsafe-param bit for user argument `k` is `1 << (k + PARAM_MASK_UNSAFE_SHIFT)`.
pub const PARAM_MASK_UNSAFE_SHIFT: usize = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ArgKind {
    Unbc,
    Int,
    Float,
    Bool,
}

impl ArgKind {
    /// Tag lane for a 128-bit argument of this kind. `Unbc` is the bytecode
    /// JIT's opaque handle (an IntVec handle or a class-method receiver), so
    /// it travels as a heap pointer just like NRT `Value128::ptr`.
    pub const fn tag_lane(self) -> i64 {
        match self {
            ArgKind::Unbc => TAG_PTR,
            ArgKind::Int => TAG_INT,
            ArgKind::Float => TAG_FLOAT,
            ArgKind::Bool => TAG_BOOL,
        }
    }
}

#[derive(Clone)]
pub struct JitEntry {
    pub ptr: *const u8,
    pub arity: u32,
    pub arg_kinds: Vec<ArgKind>,
}

pub static JIT_DEPTH: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub static JIT_MAX_DEPTH: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(crate::runtime::function::MAX_RECURSION_DEPTH);

pub(crate) fn sync_max_jit_depth(depth: usize) {
    JIT_MAX_DEPTH.store(depth, std::sync::atomic::Ordering::Relaxed);
}

#[no_mangle]
pub extern "C" fn un_jit_depth_enter() -> i64 {
    let depth = JIT_DEPTH.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    let max = JIT_MAX_DEPTH.load(std::sync::atomic::Ordering::Relaxed);
    if max == 0 || depth < max {
        0
    } else {
        JIT_DEPTH.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        1
    }
}

#[no_mangle]
pub extern "C" fn un_jit_depth_exit() -> i64 {
    JIT_DEPTH.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    0
}

unsafe impl Send for JitEntry {}

static JIT_MODULES: LazyLock<Mutex<HashMap<u64, Vec<JITModule>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn stash_module(program_id: u64, module: JITModule) {
    JIT_MODULES
        .lock()
        .expect("jit_cache")
        .entry(program_id)
        .or_default()
        .push(module);
}

/// Bytecode-JIT compiled entries (`.unbc` -> native, registered by `jit_bc`).
static JIT_FNS: LazyLock<Mutex<HashMap<u64, HashMap<u32, JitEntry>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Number of native JIT invocations that actually reached `vm::jit_call`.
/// Used by regression tests to prove the JIT is really executing, not merely
/// registering a stub that always falls back to the interpreter.
pub static JIT_NATIVE_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

pub fn jit_native_calls() -> usize {
    JIT_NATIVE_CALLS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
pub fn reset_jit_native_calls() {
    JIT_NATIVE_CALLS.store(0, std::sync::atomic::Ordering::Relaxed);
}

/// One process-wide snapshot of `UV_JIT`, read exactly once. `jit_enabled`
/// and `jit_strict` share it so they can never disagree about the same env
/// value (e.g. `2`/`strict` must be both enabled and strict). The fast path is
/// two atomic loads through `OnceLock`, with no mutex and no env lookup.
#[derive(Clone, Copy)]
struct JitConfig {
    enabled: bool,
    strict: u8,
}

fn jit_config() -> &'static JitConfig {
    static CONFIG: OnceLock<JitConfig> = OnceLock::new();
    CONFIG.get_or_init(|| {
        let raw = std::env::var("UV_JIT").ok();
        let value = raw.as_deref().map(str::trim);
        let enabled = match value {
            None => true,
            Some(v) => {
                v != "0" && !v.eq_ignore_ascii_case("false") && !v.eq_ignore_ascii_case("off")
            }
        };
        // Preserve the original parsing exactly: only "2" / "strict" enable
        // the canary; every other value (including "0") leaves strict off.
        let strict = match value {
            Some("2") => 2,
            Some(v) if v.eq_ignore_ascii_case("strict") => 2,
            _ => 0,
        };
        JitConfig { enabled, strict }
    })
}

pub fn jit_enabled() -> bool {
    jit_config().enabled
}

pub fn jit_strict() -> u8 {
    jit_config().strict
}

pub fn jit_debug() -> bool {
    static JIT_DEBUG: OnceLock<bool> = OnceLock::new();
    *JIT_DEBUG.get_or_init(|| std::env::var_os("UV_JIT_DEBUG").is_some())
}

/// Process-wide snapshot of `UV_JIT_DEBUG_IF`, read once with the same
/// `OnceLock` pattern as `jit_debug()` / `jit_config()`. Guards the expensive
/// per-instruction return-flow trace prints in the JIT analysis passes.
pub fn jit_debug_if() -> bool {
    static JIT_DEBUG_IF: OnceLock<bool> = OnceLock::new();
    *JIT_DEBUG_IF.get_or_init(|| std::env::var_os("UV_JIT_DEBUG_IF").is_some())
}

static JIT_LAZY_ATTEMPTED: LazyLock<Mutex<HashSet<u64>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

pub fn mark_jit_lazy_attempted(program_id: u64) {
    JIT_LAZY_ATTEMPTED.lock().expect("jit_cache").insert(program_id);
}

pub fn jit_lazy_attempted(program_id: u64) -> bool {
    JIT_LAZY_ATTEMPTED
        .lock()
        .map(|s| s.contains(&program_id))
        .unwrap_or(true)
}

pub fn register_jit_entry(program_id: u64, proto_index: u32, entry: JitEntry) {
    if !jit_enabled() {
        return;
    }
    JIT_FNS
        .lock()
        .expect("jit_cache")
        .entry(program_id)
        .or_default()
        .insert(proto_index, entry);
}

pub fn get_jit_entry(program_id: u64, proto_index: u32) -> Option<JitEntry> {
    if !jit_enabled() {
        return None;
    }
    JIT_FNS.lock().ok()?.get(&program_id)?.get(&proto_index).cloned()
}

pub fn clear_program(program_id: u64) -> usize {
    let (entries, modules) = {
        let mut fns = JIT_FNS.lock().expect("jit_cache");
        let mut modules = JIT_MODULES.lock().expect("jit_cache");
        let entries = fns.remove(&program_id).map(|m| m.len()).unwrap_or(0);
        let modules = modules.remove(&program_id).unwrap_or_default();
        (entries, modules)
    };
    JIT_LAZY_ATTEMPTED
        .lock()
        .expect("jit_cache")
        .remove(&program_id);
    for module in modules {
        unsafe { module.free_memory() };
    }
    entries
}

pub fn clear() {
    let modules = std::mem::take(&mut *JIT_MODULES.lock().expect("jit_cache"));
    crate::runtime::int_dict::clear();
    crate::runtime::int_list::clear();
    crate::runtime::int_class::clear();
    JIT_LAZY_ATTEMPTED.lock().expect("jit_cache").clear();
    JIT_FNS.lock().expect("jit_cache").clear();
    for (_id, modules) in modules.into_iter() {
        for module in modules {
            unsafe { module.free_memory() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D-109: the duplicated JIT tag table must stay collision-free with
    /// `rust/nrt/src/value.rs`. Pin every value and the reserved bail slot so
    /// a silent renumbering cannot corrupt bail semantics.
    #[test]
    fn jit_tag_table_matches_value128_and_reserves_bail() {
        assert_eq!(
            (TAG_INT, TAG_FLOAT, TAG_BAIL, TAG_BOOL, TAG_NONE, TAG_ERR, TAG_PTR),
            (0, 1, 2, 3, 4, 5, 6)
        );
        let materialized = [TAG_INT, TAG_FLOAT, TAG_BOOL, TAG_NONE, TAG_ERR, TAG_PTR];
        for (i, a) in materialized.iter().enumerate() {
            assert!(*a >= 0 && *a < 8, "tag {a} does not fit the 3-bit field");
            for b in materialized.iter().skip(i + 1) {
                assert_ne!(a, b, "two constructors share a tag");
            }
            assert_ne!(*a, TAG_BAIL, "bail must never be a materialized tag");
        }
        assert_eq!(std::mem::size_of::<JitResultWord>(), 16);
        assert_eq!(std::mem::size_of::<JitArg>(), 16);
        assert_eq!(JitResultWord::bail().tag(), TAG_BAIL);
        assert_eq!(ArgKind::Int.tag_lane(), TAG_INT);
        assert_eq!(ArgKind::Unbc.tag_lane(), TAG_PTR);
    }

    #[test]
    fn bytecode_entries_register_and_clear() {
        // Use a key that cannot collide with a real program id.
        let id = u64::MAX - 4242;
        let entry = JitEntry {
            ptr: std::ptr::null(),
            arity: 1,
            arg_kinds: Vec::new(),
        };
        register_jit_entry(id, 0, entry);
        assert!(get_jit_entry(id, 0).is_some());
        assert_eq!(clear_program(id), 1);
        assert!(get_jit_entry(id, 0).is_none());
    }
}
