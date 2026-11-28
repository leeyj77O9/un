//! Native string objects (tag 6). The payload is an owned `String`.

use crate::obj::{alloc, err, obj, NObj};

pub(crate) unsafe fn str_of(p: u64) -> &'static String {
    &*(obj(p).a as *const String)
}
pub(crate) fn str_new(s: String) -> u64 {
    unsafe {
        let p = Box::into_raw(Box::new(s));
        alloc(NObj { tag: 6, a: p as i64, b: 0 })
    }
}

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
        str_new(format!("{}{}", str_of(a), str_of(b)))
    }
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
        return str_new(s[start..start + 1].to_string());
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
    use super::{str_new, str_split, str_to_upper};
    use crate::obj::{display, unrt_obj_int, unrt_obj_none};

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
