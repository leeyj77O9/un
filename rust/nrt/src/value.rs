//! The 128-bit tagged value word — single source of truth for NRT value tags.
//!
//! # Bit layout
//!
//! The word is two little-endian 64-bit lanes, declared as `#[repr(C)]` so the
//! lane order is fixed by the C ABI (see D-106 in `docs/project/DECISIONS.md`):
//!
//! ```text
//!   lane `lo` (bits 0..64)                  lane `hi` (bits 64..128)
//!   +-------------------+-----------+       +-------------------------------+
//!   | bits 3..64: 0     | tag bits  |       | 64-bit payload                |
//!   | (reserved, zero)  | 0..3      |       |                               |
//!   +-------------------+-----------+       +-------------------------------+
//! ```
//!
//! * the **tag** lives in the low 3 bits of `lo`; all other `lo` bits are zero;
//! * the **payload** lives in `hi`: the full `i64` for Int, the exact `f64`
//!   bit pattern for Float, and a `u64` heap handle for Ptr and Error.
//!
//! Tag assignment (builder decision delegated by the spec, mirrors the role
//! `jit_cache.rs` plays for the bytecode JIT):
//!
//! | tag | meaning | payload in `hi` |
//! |---|---|---|
//! | 0 | [`TAG_INT`] — Int | `i64` (full range, no overflow box) |
//! | 1 | [`TAG_FLOAT`] — Float | `f64` bits (NaN / ±Inf / `-0.0` exact) |
//! | 2 | *reserved* — JIT bail sentinel (`jit_cache::TAG_BAIL`), never a materialized value | — |
//! | 3 | [`TAG_BOOL`] — Bool | `0` / `1` |
//! | 4 | [`TAG_NONE`] — None | `0` |
//! | 5 | [`TAG_ERR`] — Error heap handle | heap pointer |
//! | 6 | [`TAG_PTR`] — heap pointer (Str/List/Dict/Set/Class/Closure/Instance/Bytes/Tup) | heap pointer |
//! | 7 | *reserved* | — |
//!
//! Tag 2 is deliberately left unused here: the bytecode JIT already defines 2
//! as "bail → rerun in the interpreter" and Task 5 re-derives that contract on
//! this word. Tags 0/1 and Bool (3) match `jit_cache.rs`; None (4) follows the
//! existing NRT `NObj` table (`jit_cache.rs` uses 5) and is re-derived by Task 5.
//!
//! # ABI
//!
//! `#[repr(C)]` with natural alignment gives 8-byte alignment and 16 bytes
//! total. Under `extern "sysv64"` / Cranelift `CallConv::SystemV`, `lo` travels
//! in RDI and `hi` in RSI (returns in RAX/RDX) — verified by the Task 0 spike
//! (D-106). Do not add `extern "C"` value functions: on Windows GNU that is a
//! pointer-in-RCX / XMM0-return convention, not this one.
//!
//! `nrt` is a `staticlib` and `unvm` has no Rust dependency on it, so the JIT
//! tag constants in `rust/src/jit_cache.rs` are intentionally duplicated as
//! `i64` values here; keep them in sync by hand.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Value128 {
    /// Low lane: tag in bits 0..3, remaining bits reserved (zero).
    pub(crate) lo: u64,
    /// High lane: 64-bit payload (i64 / f64 bits / u64 heap handle).
    pub(crate) hi: u64,
}

// Tag values are `i64` to match `jit_cache.rs`'s `TAG_*` constants exactly.
pub const TAG_INT: i64 = 0;
pub const TAG_FLOAT: i64 = 1;
// 2 is reserved for the JIT bail sentinel — see the layout table above.
pub const TAG_BOOL: i64 = 3;
pub const TAG_NONE: i64 = 4;
pub const TAG_ERR: i64 = 5;
pub const TAG_PTR: i64 = 6;

/// Mask for the 3-bit tag field in `lo`.
pub(crate) const TAG_MASK: u64 = 0x7;

impl Value128 {
    const fn from_parts(tag: i64, payload: u64) -> Self {
        Self { lo: tag as u64, hi: payload }
    }

    /// Full-range `i64` scalar; the bit pattern is preserved exactly.
    pub const fn int(v: i64) -> Self {
        Self::from_parts(TAG_INT, v as u64)
    }

    /// Full-range `f64` scalar; NaN payloads and `-0.0` round-trip by bits.
    pub const fn float(v: f64) -> Self {
        Self::from_parts(TAG_FLOAT, v.to_bits())
    }

    /// Boolean scalar; `hi` holds `0` (false) or `1` (true).
    pub const fn boolean(v: bool) -> Self {
        Self::from_parts(TAG_BOOL, v as u64)
    }

    /// The `None` scalar; carries no payload.
    pub const fn none() -> Self {
        Self::from_parts(TAG_NONE, 0)
    }

    /// A heap pointer (Str/List/Dict/Set/Class/Closure/Instance/Bytes/Tup).
    pub const fn ptr(p: u64) -> Self {
        Self::from_parts(TAG_PTR, p)
    }

    /// An error heap handle. Errors stay heap objects per the spec; this only
    /// carries their handle in the value word.
    pub const fn err(p: u64) -> Self {
        Self::from_parts(TAG_ERR, p)
    }

    /// The tag field (an `i64` for parity with `jit_cache::TAG_*`).
    pub const fn tag(&self) -> i64 {
        (self.lo & TAG_MASK) as i64
    }

    /// Interpret the payload as an `i64`.
    pub const fn as_i64(&self) -> i64 {
        self.hi as i64
    }

    /// Interpret the payload as an `f64` (bit-exact).
    pub const fn as_f64(&self) -> f64 {
        f64::from_bits(self.hi)
    }

    /// Interpret the payload as a heap handle.
    pub const fn as_ptr(&self) -> u64 {
        self.hi
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Using every constructor in a `const` proves they are all `const fn`.
    const C_INT: Value128 = Value128::int(42);
    const C_FLOAT: Value128 = Value128::float(1.5);
    const C_BOOL: Value128 = Value128::boolean(true);
    const C_NONE: Value128 = Value128::none();
    const C_PTR: Value128 = Value128::ptr(0x1234);
    const C_ERR: Value128 = Value128::err(0x5678);

    #[test]
    fn constructor_tags_match_constants() {
        assert_eq!(C_INT.tag(), TAG_INT);
        assert_eq!(C_FLOAT.tag(), TAG_FLOAT);
        assert_eq!(C_BOOL.tag(), TAG_BOOL);
        assert_eq!(C_NONE.tag(), TAG_NONE);
        assert_eq!(C_PTR.tag(), TAG_PTR);
        assert_eq!(C_ERR.tag(), TAG_ERR);

        // One source of truth: no two constructors may share a tag, and every
        // tag must fit the documented 3-bit tag field.
        let tags = [TAG_INT, TAG_FLOAT, TAG_BOOL, TAG_NONE, TAG_PTR, TAG_ERR];
        for (i, a) in tags.iter().enumerate() {
            assert!(*a >= 0 && *a < 8, "tag {a} does not fit in 3 bits");
            for b in tags.iter().skip(i + 1) {
                assert_ne!(a, b, "two constructors share a tag");
            }
        }
    }

    #[test]
    fn repr_c_layout_matches_abi() {
        assert_eq!(std::mem::size_of::<Value128>(), 16);
        assert_eq!(std::mem::align_of::<Value128>(), 8);
        // Tag is in the low lane; payload is the full high lane.
        assert_eq!(C_INT.lo, TAG_INT as u64);
        assert_eq!(C_INT.hi, 42u64);
        assert_eq!(C_FLOAT.hi, 1.5f64.to_bits());

        // Accessors are part of the public interface used by later tasks.
        assert_eq!(C_INT.as_i64(), 42);
        assert_eq!(C_FLOAT.as_f64(), 1.5);
        assert_eq!(C_PTR.as_ptr(), 0x1234);
        assert_eq!(C_ERR.as_ptr(), 0x5678);
    }

    /// Review Focus 1: the full `i64` range must survive the scalar bridge,
    /// not just `Value128::int` itself. The `.un` side of this contract is
    /// pinned by `test/unit/parser/const_fold.un:9-16`.
    #[test]
    fn int_extremes_round_trip() {
        for v in [i64::MIN, i64::MAX] {
            assert_eq!(Value128::int(v).as_i64(), v);
            assert_eq!(crate::obj::unrt_int(v).as_i64(), v, "unrt_int({v})");
        }
    }

    /// Review Focus 2: NaN payloads, `-0.0` and `±Inf` must keep their exact
    /// bit patterns through the scalar bridge (no nanbox collision).
    #[test]
    fn float_bits_round_trip() {
        for v in [f64::NAN, -0.0, f64::INFINITY, f64::NEG_INFINITY, 1.5] {
            assert_eq!(Value128::float(v).as_f64().to_bits(), v.to_bits());
            assert_eq!(
                crate::obj::unrt_float(v).as_f64().to_bits(),
                v.to_bits(),
                "unrt_float({v:?})"
            );
        }
    }

    /// Pre-flight ruling for Task 2: pin the migrated `unrt_obj_int` bridge
    /// itself, not only the `Value128` type. A `Value128` scalar handed to the
    /// bridge must still decode to the exact `i64` through the legacy boxed
    /// handle; the old `unrt_obj_int(i64) -> u64` alias must stay unchanged.
    #[test]
    fn obj_int_bridge_round_trip() {
        for v in [i64::MIN, -1, 0, 1, 16_384, i64::MAX] {
            let word = crate::obj::unrt_int(v);
            let handle = crate::obj::unrt_obj_int_v128(word);
            assert_eq!(crate::obj::unrt_int_from_obj(handle), v, "bridge({v})");
            assert_eq!(crate::obj::unrt_int_from_obj(crate::obj::unrt_obj_int(v)), v);
        }
    }
}
