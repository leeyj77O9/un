
use std::rc::Rc;

use crate::bytecode::Program;
use crate::runtime::function::Args;
use crate::runtime::obj::{self, Obj};

/// Decode the 128-bit hidden result word (`tag` lane, `payload` lane) into an
/// `Obj`. `TAG_BAIL` and unknown tags return `None`, which tells the caller to
/// re-run the whole proto in the interpreter — never a user-visible error.
///
/// `TAG_INTLIST` is delegated to `on_intlist`: the caller decides whether to
/// snapshot and free the returned handle (and may reuse a borrowed argument's
/// identity). Keeping that policy in the caller keeps this conversion reusable.
fn jit_result_to_obj(
    res: crate::vm::UnJitResult,
    on_intlist: impl FnOnce(i64) -> Option<Obj>,
) -> Option<Obj> {
    match res.tag {
        crate::jit_cache::TAG_INT => Some(obj::int(res.value)),
        crate::jit_cache::TAG_FLOAT => Some(obj::float(f64::from_bits(res.value as u64))),
        crate::jit_cache::TAG_BOOL => Some(obj::boolean(res.value != 0)),
        crate::jit_cache::TAG_NONE => Some(obj::none()),
        crate::jit_cache::TAG_INTLIST => on_intlist(res.value),
        // `TAG_BAIL` and any unknown tag mean "fall back to the interpreter".
        _ => None,
    }
}

pub(crate) fn try_call_jit(
    program: &Rc<Program>,
    proto_index: usize,
    args: &Args,
    bound_receiver: Option<Obj>,
) -> Option<Obj> {
    // Fastest possible opt-out: with the bytecode JIT disabled there is no
    // native path that can serve this call. Return before touching the
    // `jit_lazy_attempted` mutex, which used to be locked on every proto call
    // under UV_JIT=0.
    if !crate::jit_cache::jit_enabled() {
        return None;
    }
    if !args.names.iter().all(|n| n.is_empty()) {
        return None;
    }
    let is_class_method = program
        .protos
        .get(proto_index)
        .and_then(|p| p.ext_type)
        .is_some();
    let entry = match crate::jit_cache::get_jit_entry(program.id, proto_index as u32) {
        Some(entry) => Some(entry),
        None => {
            if crate::jit_cache::jit_lazy_attempted(program.id) {
                None
            } else {
                crate::jit_cache::mark_jit_lazy_attempted(program.id);
                crate::jit_bc::register_eligible(program, program.id);
                crate::jit_cache::get_jit_entry(program.id, proto_index as u32)
            }
        }
    };
    let entry = entry?;
    // Every argument crosses host -> JIT as one 128-bit word (tag lane,
    // payload lane). `ArgKind` derives the tag lane; the payload is the same
    // i64 the interpreter used to pass as a bare scalar.
    let mut jit_args = Vec::with_capacity(args.values.len() + if is_class_method { 1 } else { 0 });
    // Low bits `1 << pos` mark handle-valued (unsafe) parameters and are read
    // by `jit_bc`'s unsafe-param mask. For class methods `pos` already includes
    // the receiver slot (`PARAM_MASK_UNSAFE_SHIFT`). Float/Bool tags occupy the
    // disjoint high-bit space (`PARAM_MASK_FLOAT_BASE` / `_BOOL_BASE`); never
    // conflate the two ranges.
    let mut param_tags: i64 = 0;
    let mut list_args: Vec<(Obj, i64)> = Vec::new();
    fn drain(list_args: Vec<(Obj, i64)>) {
        for (_, handle) in list_args {
            crate::runtime::int_list::un_list_int_free(handle);
        }
    }
    if is_class_method {
        let Some(receiver) = bound_receiver else {
            return None;
        };
        jit_args.push(crate::jit_cache::JitArg::from_kind(
            crate::jit_cache::ArgKind::Unbc,
            Rc::as_ptr(&receiver) as i64,
        ));
    }
    for arg in &args.values {
        let pos = jit_args.len();
        match obj::payload(arg) {
            crate::runtime::obj::Payload::Int(v) => {
                if v >= crate::runtime::int_list::id_base() {
                    return None;
                }
                jit_args.push(crate::jit_cache::JitArg::from_kind(
                    crate::jit_cache::ArgKind::Int,
                    v,
                ));
            }
            crate::runtime::obj::Payload::List(_) => {
                match crate::runtime::int_list::materialize_nested(arg) {
                    Some(handle) => {
                        param_tags |= 1i64 << pos;
                        list_args.push((arg.clone(), handle));
                        jit_args.push(crate::jit_cache::JitArg::from_kind(
                            crate::jit_cache::ArgKind::Unbc,
                            handle,
                        ));
                    }
                    None => match crate::runtime::int_list::materialize(arg) {
                        Some(handle) => {
                            param_tags |= 1i64 << pos;
                            list_args.push((arg.clone(), handle));
                            jit_args.push(crate::jit_cache::JitArg::from_kind(
                                crate::jit_cache::ArgKind::Unbc,
                                handle,
                            ));
                        }
                        None => {
                            drain(list_args);
                            return None;
                        }
                    },
                }
            }
            _ => {
                drain(list_args);
                return None;
            }
        }
    }
    if jit_args.len() != entry.arity as usize {
        drain(list_args);
        return None;
    }

    let res = crate::vm::jit_call(entry, &jit_args, param_tags);
    let mut returned_arg_identity: Option<Obj> = None;
    if !res.is_bail() && !list_args.is_empty() {
        let all_ok = list_args
            .iter()
            .all(|(_, handle)| crate::runtime::int_list::snapshot(*handle).is_some());
        if !all_ok {
            drain(list_args);
            return None;
        }
        for (original, handle) in list_args {
            let returned = res.tag == crate::jit_cache::TAG_INTLIST && res.value == handle;
            let _ = crate::runtime::int_list::sync_into(&original, handle);
            if returned {
                returned_arg_identity = Some(original.clone());
            }
            crate::runtime::int_list::un_list_int_free(handle);
        }
    } else {
        drain(list_args);
    }
    jit_result_to_obj(res, move |handle| {
        if let Some(identity) = returned_arg_identity {
            return Some(identity);
        }
        let items = crate::runtime::int_list::snapshot(handle)?;
        crate::runtime::int_list::un_list_int_free(handle);
        Some(crate::runtime::collections::list(items))
    })
}
