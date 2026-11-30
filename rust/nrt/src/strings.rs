//! Native string objects (tag 6). The payload is an owned `String`.

use std::sync::LazyLock;

use crate::obj::{alloc, err, obj, obj_from_value, value_from_obj, NObj};
use crate::value::Value128;

pub(crate) unsafe fn str_of(p: u64) -> &'static String {
    &*(obj(p).a as *const String)
}
pub(crate) fn str_new(s: String) -> u64 {
    unsafe {
        let p = Box::into_raw(Box::new(s));
        alloc(NObj { tag: 6, a: p as i64, b: 0 })
    }
}

// W-2026-11-29-PERF-V7-STRCACHE: immutable handles for every ASCII single
// character (0..=127). `str_get` on an ASCII string returns the matching
// cached handle instead of allocating a fresh `String` (Box<str>) plus a fresh
// `NObj` (Box) on every index. Tag-6 objects are immutable in NRT:
// `with_obj_mut` is only ever called on list/set handles, and every `str_of`
// consumer is a read. So these handles can be shared exactly like
// `SMALL_INT_OBJS` in `obj.rs`. After the one-time init the hot path is a
// single atomic load plus an index; no synchronization or allocation per use.
static ASCII_CHAR_HANDLES: LazyLock<[u64; 128]> =
    LazyLock::new(|| std::array::from_fn(|i| str_new((i as u8 as char).to_string())));

#[no_mangle]
pub extern "C" fn unrt_str_from_bytes(ptr: *const u8, len: usize) -> u64 {
    if ptr.is_null() {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    str_new(String::from_utf8_lossy(bytes).into_owned())
}

#[no_mangle]
pub extern "C" fn unrt_str_concat(a: u64, b: u64) -> u64 {
    unsafe {
        if obj(a).tag != 6 || obj(b).tag != 6 {
            return err("unrt: str concat needs two Str");
        }
        // W-2026-11-29-PERF-V7-STRCACHE: reserve the exact final length once and
        // copy both halves directly, instead of `format!`'s argument/formatter
        // machinery plus repeated geometric `String` growth. Bytes are identical.
        let sa = str_of(a);
        let sb = str_of(b);
        let mut joined = String::with_capacity(sa.len() + sb.len());
        joined.push_str(sa);
        joined.push_str(sb);
        str_new(joined)
    }
}

/// Task 7 string bridges: the new Str and both operands are value words.
#[no_mangle]
pub extern "sysv64" fn unrt_str_from_bytes_v128(ptr: *const u8, len: usize) -> Value128 {
    value_from_obj(unrt_str_from_bytes(ptr, len))
}

#[no_mangle]
pub extern "sysv64" fn unrt_str_concat_v128(a: Value128, b: Value128) -> Value128 {
    value_from_obj(unrt_str_concat(obj_from_value(a), obj_from_value(b)))
}

/// W-2026-11-26-STRINDEX2: `s[i]` on a Str, reached through the existing
/// `("str", "get")` `unrt_call_native` dispatch (no new C ABI symbol).
///
/// This mirrors `runtime::obj::get_item`'s `Payload::Str` arm byte for byte:
/// ASCII strings index by byte, non-ASCII strings by UTF-16 unit (an index
/// landing on a surrogate half yields U+FFFD via `from_utf16_lossy`), negative
/// indices wrap exactly once, and the two error messages are identical.
pub(crate) fn str_get(args: &[u64]) -> u64 {
    let (Some(s_handle), Some(key_handle)) = (args.first().copied(), args.get(1).copied()) else {
        return err("invalid index type");
    };
    if unsafe { obj(key_handle).tag != 0 } {
        return err("invalid index type");
    }
    if unsafe { obj(s_handle).tag != 6 } {
        return err("invalid index type");
    }
    let i = unsafe { obj(key_handle).a };
    let s = unsafe { str_of(s_handle) };
    if s.is_ascii() {
        let len = s.len() as i64;
        let mut index = i;
        if index < 0 {
            index += len;
        }
        if index < 0 || index >= len {
            return err("list index out of range");
        }
        let start = index as usize;
        // ASCII: one byte is exactly one Unicode scalar, so the byte itself
        // identifies the 1-char result. Return the pre-built immutable handle
        // instead of allocating. Content/length match `s[start..start+1]`.
        return ASCII_CHAR_HANDLES[s.as_bytes()[start] as usize];
    }
    let len = s.encode_utf16().count() as i64;
    let index = i as i32 as i64;
    let unit_index = if (0..len).contains(&index) {
        index
    } else {
        let wrapped = (i + len) as i32 as i64;
        if !(0..len).contains(&wrapped) {
            return err("list index out of range");
        }
        wrapped
    };
    let unit = s.encode_utf16().nth(unit_index as usize).unwrap_or(0);
    str_new(String::from_utf16_lossy(&[unit]))
}

/// W-2026-11-28-NRT-06: `s.to_upper()`, reached through the existing
/// `("str", "to_upper")` `unrt_call_native` dispatch (no new C ABI symbol).
///
/// Mirrors `rust/src/native/members.rs::str_to_upper` byte for byte: only a
/// tag-6 Str receiver is accepted, and `String::to_uppercase` supplies the
/// same Unicode uppercase mapping (including multi-scalar expansions such as
/// `ß` -> `SS`) as the VM, so plain builds stay identical to `un run`.
pub(crate) fn str_to_upper(args: &[u64]) -> u64 {
    let Some(s) = args.first().copied() else {
        return err("expected 'str' object");
    };
    if unsafe { obj(s).tag != 6 } {
        return err("expected 'str' object");
    }
    str_new(unsafe { str_of(s) }.to_uppercase())
}

/// W-2026-11-28-NRT-06: `s.split(sep)`, reached through the existing
/// `("str", "split")` `unrt_call_native` dispatch (no new C ABI symbol).
///
/// Mirrors `rust/src/native/members.rs::str_split`: an omitted or `none`
/// separator defaults to a single space, an empty separator splits into
/// individual Unicode scalars, and `str::split` otherwise splits on the
/// separator's byte representation. Both branches operate on Rust `String`
/// (Unicode scalar) boundaries, so a UTF-16 surrogate pair is *never* cut in
/// half — D-020's UTF-16 indexing parity is preserved without emitting lone
/// surrogates into the resulting `list[str]`.
pub(crate) fn str_split(args: &[u64]) -> u64 {
    let Some(s) = args.first().copied() else {
        return err("expected 'str' object");
    };
    if unsafe { obj(s).tag != 6 } {
        return err("expected 'str' object");
    }
    let text = unsafe { str_of(s) };
    let sep = match args.get(1).copied() {
        None => " ".to_owned(),
        Some(p) => match unsafe { obj(p).tag } {
            4 => " ".to_owned(),
            6 => unsafe { str_of(p) }.clone(),
            // VM `str_arg` rejects a non-Str with "invalid argument: value".
            _ => return err("invalid argument: value"),
        },
    };
    let parts: Vec<u64> = if sep.is_empty() {
        text.chars().map(|c| str_new(c.to_string())).collect()
    } else {
        text.split(&sep).map(|part| str_new(part.to_owned())).collect()
    };
    crate::list::list_new(parts)
}

#[cfg(test)]
mod tests {
    use super::{
        str_get, str_new, str_of, str_split, str_to_upper, unrt_str_concat,
        unrt_str_concat_v128, unrt_str_from_bytes_v128, ASCII_CHAR_HANDLES,
    };
    use crate::obj::{display, unrt_obj_int, unrt_obj_none};
    use crate::value::Value128;

    /// W-2026-11-29-PERF-V7-STRCACHE: ASCII indexing returns the shared immutable
    /// handle (no fresh allocation) while preserving content, negative wrap and
    /// the exact out-of-range error message.
    #[test]
    fn ascii_str_get_uses_cache_without_changing_content() {
        let s = str_new("abc".into());
        let a = str_get(&[s, unrt_obj_int(0)]);
        assert_eq!(a, ASCII_CHAR_HANDLES[b'a' as usize]);
        assert_eq!(unsafe { str_of(a) }, "a");
        assert_eq!(str_get(&[s, unrt_obj_int(2)]), ASCII_CHAR_HANDLES[b'c' as usize]);
        // Negative indices wrap exactly once.
        assert_eq!(str_get(&[s, unrt_obj_int(-1)]), ASCII_CHAR_HANDLES[b'c' as usize]);
        // Control characters (byte 0..=31) are cached too.
        let nul = str_get(&[str_new("\0".into()), unrt_obj_int(0)]);
        assert_eq!(nul, ASCII_CHAR_HANDLES[0]);
        assert_eq!(unsafe { str_of(nul) }, "\0");
        // Out-of-range keeps the VM's exact error.
        assert_eq!(display(str_get(&[s, unrt_obj_int(3)])), "list index out of range");
        assert_eq!(display(str_get(&[s, unrt_obj_int(-4)])), "list index out of range");
    }

    /// The non-ASCII branch is deliberately untouched: UTF-16 unit indexing,
    /// U+FFFD for a lone surrogate half, and the same negative-wrap rule.
    #[test]
    fn str_get_non_ascii_preserves_utf16_boundaries() {
        let s = str_new("aé😀b".into()); // UTF-16 units: a, é, D83D, DE00, b
        assert_eq!(unsafe { str_of(str_get(&[s, unrt_obj_int(0)])) }, "a");
        assert_eq!(unsafe { str_of(str_get(&[s, unrt_obj_int(1)])) }, "é");
        assert_eq!(unsafe { str_of(str_get(&[s, unrt_obj_int(2)])) }, "\u{FFFD}");
        assert_eq!(unsafe { str_of(str_get(&[s, unrt_obj_int(3)])) }, "\u{FFFD}");
        assert_eq!(unsafe { str_of(str_get(&[s, unrt_obj_int(4)])) }, "b");
        assert_eq!(unsafe { str_of(str_get(&[s, unrt_obj_int(-1)])) }, "b");
        assert_eq!(unsafe { str_of(str_get(&[s, unrt_obj_int(-2)])) }, "\u{FFFD}");
        assert_eq!(display(str_get(&[s, unrt_obj_int(5)])), "list index out of range");
    }

    /// Capacity-reserved concat is byte-identical to the old `format!` path,
    /// including empty operands and multi-byte scalars.
    #[test]
    fn str_concat_matches_expected_bytes() {
        let cat = |a: &str, b: &str| unsafe {
            str_of(unrt_str_concat(str_new(a.into()), str_new(b.into()))).clone()
        };
        assert_eq!(cat("ab", "cd"), "abcd");
        assert_eq!(cat("", "x"), "x");
        assert_eq!(cat("x", ""), "x");
        assert_eq!(cat("é", "😀"), "é😀");
        assert_eq!(
            display(unrt_str_concat(str_new("a".into()), unrt_obj_int(1))),
            "unrt: str concat needs two Str"
        );
    }

    /// Task 7 strings batch: both construction and concat carry value words.
    #[test]
    fn task7_str_v128_bridges_roundtrip() {
        let a = unrt_str_from_bytes_v128("é".as_ptr(), "é".len());
        let b = unrt_str_from_bytes_v128("😀".as_ptr(), "😀".len());
        assert_eq!(a.tag(), crate::value::TAG_PTR);
        let joined = unrt_str_concat_v128(a, b);
        assert_eq!(unsafe { str_of(joined.as_ptr()) }, "é😀");
        let bad = unrt_str_concat_v128(a, Value128::int(1));
        assert_eq!(bad.tag(), crate::value::TAG_ERR);
        assert_eq!(display(bad.as_ptr()), "unrt: str concat needs two Str");
        assert_eq!(unrt_str_from_bytes_v128(std::ptr::null(), 3), Value128::ptr(0));
    }

    #[test]
    fn str_split_matches_vm_semantics() {
        let comma = str_new(",".into());
        assert_eq!(display(str_split(&[str_new("a,b,c".into()), comma])), "['a', 'b', 'c']");
        assert_eq!(
            display(str_split(&[str_new("a b".into()), str_new(" ".into())])),
            "['a', 'b']"
        );

        // Omitted / explicit `none` separator both default to one space.
        let spaced = str_new("a b c".into());
        assert_eq!(display(str_split(&[spaced])), "['a', 'b', 'c']");
        assert_eq!(display(str_split(&[spaced, unrt_obj_none()])), "['a', 'b', 'c']");

        // Multi-scalar separator.
        assert_eq!(
            display(str_split(&[str_new("a::b".into()), str_new("::".into())])),
            "['a', 'b']"
        );

        // `test/unit/native/str.un:71`: `"".split(",")` -> `[""]` (one empty part).
        assert_eq!(display(str_split(&[str_new("".into()), comma])), "['']");

        // Empty separator splits into scalars.
        assert_eq!(
            display(str_split(&[str_new("ab".into()), str_new("".into())])),
            "['a', 'b']"
        );
    }

    #[test]
    fn str_split_never_cuts_a_surrogate_pair() {
        // D-020: a supplementary scalar is one element, not two UTF-16 units.
        let empty = str_new("".into());
        assert_eq!(
            display(str_split(&[str_new("a😀b".into()), empty])),
            "['a', '😀', 'b']"
        );
        // Splitting *on* a supplementary scalar keeps its neighbours intact.
        assert_eq!(
            display(str_split(&[str_new("a😀b".into()), str_new("😀".into())])),
            "['a', 'b']"
        );
    }

    #[test]
    fn str_split_rejects_bad_arguments_like_vm() {
        assert_eq!(display(str_split(&[unrt_obj_int(1)])), "expected 'str' object");
        assert_eq!(
            display(str_split(&[str_new("a".into()), unrt_obj_int(1)])),
            "invalid argument: value"
        );
    }

    #[test]
    fn str_to_upper_matches_vm_unicode_mapping() {
        assert_eq!(display(str_to_upper(&[str_new("héllo".into())])), "HÉLLO");
        // `ß` expands to `SS`, exactly like Rust's `str::to_uppercase` in the VM.
        assert_eq!(display(str_to_upper(&[str_new("straße".into())])), "STRASSE");
        assert_eq!(display(str_to_upper(&[unrt_obj_int(1)])), "expected 'str' object");
    }
}
