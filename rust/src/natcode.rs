
#[cfg(test)]
use crate::jit_cache::ArgKind;
use crate::objify::EmitOutcome;
use crate::tir::{abi_kind, elem_of_tir, seq_elem_tir, tir_is_ref, tir_of_elem, TirBinOp, TirCmp, TirExpr, TirFn, TirMatchArm, TirPattern, TirProgram, TirStmt, TirTy, TirUnOp};
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::immediates::Ieee64;
use cranelift_codegen::ir::TrapCode;
use cranelift_codegen::ir::{types, Block, AbiParam, BlockArg, InstBuilder, MemFlagsData, UserFuncName};
use cranelift_codegen::isa::CallConv;
use cranelift_codegen::settings::{self, Configurable};
use std::path::Path;

use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{Linkage, Module, default_libcall_names};
use cranelift_object::{ObjectBuilder, ObjectModule};
use cranelift_native;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NativeMode {
    Vm,
    Obj,
}

// Value128 tag lanes. These mirror `rust/nrt/src/value.rs` and are duplicated
// here because `nrt` is a staticlib with no Rust dependency from `unvm` — the
// same single-source-per-crate arrangement `jit_cache.rs` uses for JIT tags.
// D-106: lo lane = tag, hi lane = payload; two I64 registers under SystemV.
const V128_TAG_INT: i64 = 0;
const V128_TAG_FLOAT: i64 = 1;
const V128_TAG_BOOL: i64 = 3;
const V128_TAG_NONE: i64 = 4;
const V128_TAG_PTR: i64 = 6;

/// Tag lane for a statically typed TIR value. Scalars are known at compile
/// time, so no runtime tag test is emitted on the scalar path.
fn v128_tag(ty: &TirTy) -> i64 {
    match ty {
        TirTy::Int => V128_TAG_INT,
        TirTy::Float => V128_TAG_FLOAT,
        TirTy::Bool => V128_TAG_BOOL,
        // Every other TIR type is an opaque NRT heap handle at the ABI boundary.
        _ => V128_TAG_PTR,
    }
}

/// Restore the local SSA type from an I64 payload lane. Float travels as its
/// exact f64 bits; Bool as a zero-extended I64. This is the inverse of the
/// conversion applied when a value is written into a two-lane parameter/return.
fn lane_to_ssa(
    v: cranelift_codegen::ir::Value,
    ty: &TirTy,
    builder: &mut FunctionBuilder,
) -> cranelift_codegen::ir::Value {
    match ty {
        TirTy::Float => builder.ins().bitcast(types::F64, MemFlagsData::new(), v),
        TirTy::Bool => builder.ins().ireduce(types::I8, v),
        _ => v,
    }
}

/// Expand one SSA value into the two lanes of a `Value128` argument. The tag
/// is derived statically from the TIR type; no runtime tag test is emitted.
/// The payload is the unmodified SSA value: `Int` is an inline i64, `Float`
/// an exact f64 bit pattern, `Bool` a zero-extended 0/1 and every heap type
/// an opaque handle — exactly the representation the closure/adapter surface
/// carries, so both surfaces agree on what a payload lane means.
fn ssa_to_word(
    v: cranelift_codegen::ir::Value,
    ty: &TirTy,
    builder: &mut FunctionBuilder,
) -> [cranelift_codegen::ir::Value; 2] {
    let tag = builder.ins().iconst(types::I64, v128_tag(ty));
    let payload = match ty {
        TirTy::Float => builder.ins().bitcast(types::I64, MemFlagsData::new(), v),
        TirTy::Bool => builder.ins().uextend(types::I64, v),
        _ => v,
    };
    [tag, payload]
}

/// Emit one call to a two-lane `extern "sysv64"` NRT bridge and return its
/// `(tag, payload)` result lanes. `args` are the flattened ABI lanes; use
/// `ssa_to_word` for each value-carrying argument. The payload lane has the
/// same SSA representation `unbox_obj` produced (inline scalar for
/// Int/Float/Bool, opaque handle for heap values), so downstream slots are
/// unchanged. The tag lane is kept for word-aware error gates; no runtime
/// test chooses between representations at any site.
fn call_v128_parts<M: Module>(
    callee: cranelift_codegen::ir::FuncRef,
    args: &[cranelift_codegen::ir::Value],
    builder: &mut FunctionBuilder,
    _module: &mut M,
) -> (cranelift_codegen::ir::Value, cranelift_codegen::ir::Value) {
    let res = builder.ins().call(callee, args);
    let results = builder.inst_results(res);
    (results[0], results[1])
}

/// Narrow a word-returning NRT call to its payload lane — the direct-call
/// counterpart of `unbox_obj`. Callers pass the flattened lanes prepared by
/// `ssa_to_word`; the returned value is already in local SSA form for heap
/// types and is restored to I8/F64 for Bool/Float.
fn call_v128_value<M: Module>(
    callee: cranelift_codegen::ir::FuncRef,
    args: &[cranelift_codegen::ir::Value],
    ty: &TirTy,
    builder: &mut FunctionBuilder,
    module: &mut M,
) -> cranelift_codegen::ir::Value {
    let (_tag, payload) = call_v128_parts(callee, args, builder, module);
    lane_to_ssa(payload, ty, builder)
}

#[cfg(test)]
impl ArgKind {
    /// Derive the JIT parameter class from the single `TirTy` ABI table.
    /// Object-handle kinds are passed as i64 bits, exactly like Int.
    pub(crate) fn from_tir(ty: TirTy) -> Self {
        match abi_kind(ty) {
            0 => ArgKind::Int,
            1 => ArgKind::Float,
            2 => ArgKind::Bool,
            _ => ArgKind::Int,
        }
    }
}

/// Conservative "this function can never reach an uncaught runtime error"
/// analysis over the TIR call graph.
///
/// `TirExpr::Call` in `NativeMode::Obj` normally brackets each direct call with
/// `nrt_push_frame` / `nrt_pop_frame` so an uncaught error can print a full
/// traceback. A function whose body is built purely from scalar arithmetic,
/// control flow and calls to other such functions can never have a traceback
/// dumped while its frame is live, so the two FFI calls are pure overhead
/// there. The analysis is a least fixpoint: a function is pure only when every
/// local operation is pure and every callee is pure as well (cycles such as
/// recursive `fib` settle to "pure" if no impure operation exists anywhere in
/// the strongly connected component). Unknown/foreign operations are treated
/// as impure, so this never removes a frame that could be observable.
///
/// Returns `(per_function_purity, closure_calls_frame_free)`. The second value
/// is true only when `MakeClosure` is present and *every* function it can
/// materialise is itself error-free. `MakeClosure` is the sole TIR producer of
/// callable values, so that is the complete target set for a `CallObj`; it is
/// also used for the per-call-site decision at indirect calls.
fn compute_error_free(tir: &TirProgram) -> (Vec<bool>, bool) {
    /// Only a zero divisor makes the Int `//` / `%` guard raise. Unwrap the
    /// source-span wrapper so a literal divisor is still recognised.
    fn nonzero_const(e: &TirExpr) -> bool {
        match e {
            TirExpr::Int(v) => *v != 0,
            TirExpr::Located { inner, .. } => nonzero_const(inner),
            _ => false,
        }
    }

    fn expr_error_free(e: &TirExpr, pure: &[bool], closures_ok: bool) -> bool {
        match e {
            TirExpr::Int(_) | TirExpr::Float(_) | TirExpr::Bool(_) | TirExpr::Local(_)
            | TirExpr::Promote(_) | TirExpr::CastInt(_) | TirExpr::CastFloat(_)
            | TirExpr::Cmp(_, _, _) | TirExpr::Un(_, _) => true,
            TirExpr::Bin(op, a, b) => {
                let op_ok = match op {
                    // A nonzero constant divisor makes the zero guard dead.
                    // Float division/remainder never raises in this language.
                    TirBinOp::IDiv | TirBinOp::Div | TirBinOp::Mod => nonzero_const(b),
                    TirBinOp::Add
                    | TirBinOp::Sub
                    | TirBinOp::Mul
                    | TirBinOp::BAnd
                    | TirBinOp::BOr
                    | TirBinOp::BXor
                    | TirBinOp::Shl
                    | TirBinOp::Shr => true,
                };
                op_ok
                    && expr_error_free(a, pure, closures_ok)
                    && expr_error_free(b, pure, closures_ok)
            }
            TirExpr::Select { cond, then_expr, else_expr } => {
                expr_error_free(cond, pure, closures_ok)
                    && expr_error_free(then_expr, pure, closures_ok)
                    && expr_error_free(else_expr, pure, closures_ok)
            }
            TirExpr::Located { inner, .. } => expr_error_free(inner, pure, closures_ok),
            TirExpr::Call(i, args) => {
                pure.get(*i as usize).copied().unwrap_or(false)
                    && args.iter().all(|a| expr_error_free(a, pure, closures_ok))
            }
            // A typed indirect call is error-free when every possible callee
            // is an error-free lambda and the static signature is scalar. The
            // `unrt_call_obj` "not callable" / tag-mismatch paths are excluded
            // by the typed `func(..) -> scalar` call site.
            TirExpr::CallObj { callee, args, ret } => {
                closures_ok
                    && matches!(ret, TirTy::Int | TirTy::Float | TirTy::Bool)
                    && expr_error_free(callee, pure, closures_ok)
                    && args.iter().all(|a| expr_error_free(a, pure, closures_ok))
            }
            // Everything else touches the heap / NRT / an error gate.
            _ => false,
        }
    }

    /// Simple patterns have no NRT lookup bridge on their matching path.
    fn pattern_error_free(p: &TirPattern, pure: &[bool], closures_ok: bool) -> bool {
        match p {
            TirPattern::Wildcard | TirPattern::Bind(_) => true,
            TirPattern::Literal(e) => expr_error_free(e, pure, closures_ok),
            TirPattern::Tuple(items) | TirPattern::Or(items) => {
                items.iter().all(|p| pattern_error_free(p, pure, closures_ok))
            }
            // Type/Class/Variant/Fields probes go through NRT lookups.
            _ => false,
        }
    }

    /// An unguarded wildcard/bind arm always wins, so the emitted no-match
    /// bridge at the end of the arm chain is unreachable.
    fn pattern_catch_all(p: &TirPattern) -> bool {
        match p {
            TirPattern::Wildcard | TirPattern::Bind(_) => true,
            TirPattern::Or(items) => items.iter().any(pattern_catch_all),
            _ => false,
        }
    }

    fn stmt_error_free(s: &TirStmt, pure: &[bool], closures_ok: bool) -> bool {
        match s {
            TirStmt::Let(_, e) | TirStmt::Set(_, e) | TirStmt::ExprStmt(e) => {
                expr_error_free(e, pure, closures_ok)
            }
            TirStmt::Return(Some(e)) => expr_error_free(e, pure, closures_ok),
            TirStmt::Return(None) | TirStmt::Break | TirStmt::Skip => true,
            TirStmt::If { cond, then_body, else_body } => {
                expr_error_free(cond, pure, closures_ok)
                    && then_body.iter().all(|s| stmt_error_free(s, pure, closures_ok))
                    && else_body.iter().all(|s| stmt_error_free(s, pure, closures_ok))
            }
            TirStmt::While { cond, body } => {
                expr_error_free(cond, pure, closures_ok)
                    && body.iter().all(|s| stmt_error_free(s, pure, closures_ok))
            }
            TirStmt::ForRange { start, end, step, body, .. } => {
                expr_error_free(start, pure, closures_ok)
                    && expr_error_free(end, pure, closures_ok)
                    && expr_error_free(step, pure, closures_ok)
                    && body.iter().all(|s| stmt_error_free(s, pure, closures_ok))
            }
            TirStmt::Match { arms, .. } => {
                arms.iter().any(|arm| arm.guard.is_none() && pattern_catch_all(&arm.pattern))
                    && arms.iter().all(|arm| {
                        pattern_error_free(&arm.pattern, pure, closures_ok)
                            && arm.guard.as_ref().is_none_or(|g| {
                                expr_error_free(g, pure, closures_ok)
                            })
                            && arm.body.iter().all(|s| stmt_error_free(s, pure, closures_ok))
                    })
            }
            // Collection/class/native/try statements all carry error paths.
            _ => false,
        }
    }

    let fns = &tir.functions;
    let closure_targets = make_closure_indices(tir, false);
    let all_closures_pure = |pure: &[bool]| {
        !closure_targets.is_empty()
            && closure_targets
                .iter()
                .all(|&i| pure.get(i).copied().unwrap_or(false))
    };
    let mut pure = vec![true; fns.len()];
    loop {
        let closures_ok = all_closures_pure(&pure);
        let mut changed = false;
        for (i, f) in fns.iter().enumerate() {
            if !pure[i] {
                continue;
            }
            let ok = f.body.iter().all(|s| stmt_error_free(s, &pure, closures_ok))
                && f.defaults.iter().flatten().all(|e| expr_error_free(e, &pure, closures_ok));
            if !ok {
                pure[i] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let closure_calls_frame_free = all_closures_pure(&pure);
    (pure, closure_calls_frame_free)
}

fn emit_trap_stub(
    module: &mut ObjectModule,
    fid: cranelift_module::FuncId,
    sig: &cranelift_codegen::ir::Signature,
) -> Result<(), String> {
    let mut ctx = module.make_context();
    ctx.func.signature = sig.clone();
    ctx.func.name = UserFuncName::user(0, fid.as_u32());
    let mut bctx = FunctionBuilderContext::new();
    let mut b = FunctionBuilder::new(&mut ctx.func, &mut bctx);
    let blk = b.create_block();
    b.append_block_params_for_function_params(blk);
    b.switch_to_block(blk);
    b.ins().trap(TrapCode::STACK_OVERFLOW);
    b.seal_all_blocks();
    b.finalize(module.target_config());
    module.define_function(fid, &mut ctx).map_err(|e| format!("trap stub: {e:?}"))
}

/// True only when the plain no-VM lowering actually produced parallel `go`/`wait`
/// nodes. Used to gate the three `unrt_*` imports so programs without parallel
/// ops emit exactly the same code as before.
fn tir_has_parallel_ops(tir: &TirProgram) -> bool {
    fn expr_has(e: &TirExpr) -> bool {
        match e {
            TirExpr::MakeClosure { parallel, .. } | TirExpr::Await { parallel, .. } => *parallel,
            TirExpr::Promote(a) | TirExpr::BoxObj(a) | TirExpr::Un(_, a) | TirExpr::CastInt(a)
            | TirExpr::CastFloat(a) | TirExpr::Len(a) | TirExpr::ListPop(a)
            | TirExpr::ListPopAt(a, _) | TirExpr::ListContains(a, _) | TirExpr::ListIndexOf(a, _)
            | TirExpr::ListRemove(a, _) | TirExpr::DictKeys(a) | TirExpr::DictValues(a)
            | TirExpr::ListGet(a, _) | TirExpr::DictGet(a, _) | TirExpr::MemberGet { receiver: a, .. }
            | TirExpr::CallObj { callee: a, .. } | TirExpr::Located { inner: a, .. } => expr_has(a),
            TirExpr::Select { cond, then_expr, else_expr } => {
                expr_has(cond) || expr_has(then_expr) || expr_has(else_expr)
            }
            TirExpr::Bin(_, a, b) | TirExpr::Cmp(_, a, b)
            | TirExpr::ListRepeat { value: a, len: b, .. } => expr_has(a) || expr_has(b),
            TirExpr::List(elems) | TirExpr::Call(_, elems) | TirExpr::Math(_, elems)
            | TirExpr::NativeCallExpr { args: elems, .. } | TirExpr::ClassNew { args: elems, .. }
            | TirExpr::MethodCall { args: elems, .. } => elems.iter().any(expr_has),
            TirExpr::Dict(entries) => entries.iter().any(|(k, v)| expr_has(k) || expr_has(v)),
            TirExpr::Slice { list, start, end, step } => {
                expr_has(list)
                    || start.as_ref().is_some_and(|e| expr_has(e))
                    || end.as_ref().is_some_and(|e| expr_has(e))
                    || step.as_ref().is_some_and(|e| expr_has(e))
            }
            TirExpr::Int(_) | TirExpr::Float(_) | TirExpr::Bool(_) | TirExpr::Str(_)
            | TirExpr::Local(_) | TirExpr::GlobalGet(_) | TirExpr::NoneValue
            | TirExpr::EmptyCollection { .. } => false,
        }
    }
    fn stmt_has(s: &TirStmt) -> bool {
        match s {
            TirStmt::Let(_, e) | TirStmt::Set(_, e) | TirStmt::ExprStmt(e)
            | TirStmt::Throw(e) | TirStmt::GlobalSet(_, e) | TirStmt::Return(Some(e)) => expr_has(e),
            TirStmt::If { cond, then_body, else_body } => {
                expr_has(cond) || then_body.iter().any(stmt_has) || else_body.iter().any(stmt_has)
            }
            TirStmt::While { cond, body } | TirStmt::ForEach { collection: cond, body, .. } => {
                expr_has(cond) || body.iter().any(stmt_has)
            }
            TirStmt::ForRange { start, end, step, body, .. } => {
                expr_has(start) || expr_has(end) || expr_has(step) || body.iter().any(stmt_has)
            }
            TirStmt::ListSet { list, index, value } | TirStmt::DictSet { dict: list, key: index, value } => {
                expr_has(list) || expr_has(index) || expr_has(value)
            }
            TirStmt::MemberSet { receiver, value, .. } => expr_has(receiver) || expr_has(value),
            TirStmt::ListAdd { receiver, arg } | TirStmt::ListInsert { receiver, arg, .. } => {
                expr_has(receiver) || expr_has(arg)
            }
            TirStmt::ListReverse { receiver } | TirStmt::ListSort { receiver }
            | TirStmt::ListClear { receiver } | TirStmt::DictClear { receiver } => expr_has(receiver),
            TirStmt::Try { body, catch_body, finally_body, .. } => {
                body.iter().any(stmt_has)
                    || catch_body.iter().any(stmt_has)
                    || finally_body.as_ref().is_some_and(|b| b.iter().any(stmt_has))
            }
            TirStmt::Match { scrutinee, arms, result, .. } => {
                let _ = (scrutinee, result);
                arms.iter().any(|arm| {
                    arm.guard.as_ref().is_some_and(expr_has) || arm.body.iter().any(stmt_has)
                })
            }
            TirStmt::SetSlice { list, value, start, end, step } => {
                expr_has(list)
                    || expr_has(value)
                    || start.as_ref().is_some_and(|e| expr_has(e))
                    || end.as_ref().is_some_and(|e| expr_has(e))
                    || step.as_ref().is_some_and(|e| expr_has(e))
            }
            TirStmt::NativeCall { args, .. } => args.iter().any(expr_has),
            TirStmt::Return(None) | TirStmt::Break | TirStmt::Skip => false,
        }
    }
    tir.functions.iter().any(|f| {
        f.body.iter().any(stmt_has) || f.defaults.iter().flatten().any(expr_has)
    })
}

/// Indices of `go`-synthesized task thunks in a plain no-VM build.
///
/// They share the `__lambda_N` name shape with ordinary lambdas so traceback
/// frames match the VM, but they must stay in the direct-call `propagate` set:
/// NRT invokes them as tasks and needs the trailing i64 error flag to park a
/// failed task's error for `unrt_wait` instead of dumping it on the worker.
fn tir_parallel_task_indices(tir: &TirProgram) -> HashSet<usize> {
    make_closure_indices(tir, true)
}

/// Every function materialised as a first-class callable by `MakeClosure`.
/// `parallel_only` narrows this to the `go` task thunks used by plain builds.
fn make_closure_indices(tir: &TirProgram, parallel_only: bool) -> HashSet<usize> {
    fn expr_collect(e: &TirExpr, out: &mut HashSet<usize>, parallel_only: bool) {
        match e {
            TirExpr::MakeClosure { func_index, parallel, .. } => {
                if !parallel_only || *parallel {
                    out.insert(*func_index as usize);
                }
            }
            TirExpr::Await { operand, .. } => expr_collect(operand, out, parallel_only),
            TirExpr::Promote(a) | TirExpr::BoxObj(a) | TirExpr::Un(_, a) | TirExpr::CastInt(a)
            | TirExpr::CastFloat(a) | TirExpr::Len(a) | TirExpr::ListPop(a)
            | TirExpr::ListPopAt(a, _) | TirExpr::ListContains(a, _) | TirExpr::ListIndexOf(a, _)
            | TirExpr::ListRemove(a, _) | TirExpr::DictKeys(a) | TirExpr::DictValues(a)
            | TirExpr::ListGet(a, _) | TirExpr::DictGet(a, _) | TirExpr::MemberGet { receiver: a, .. }
            | TirExpr::CallObj { callee: a, .. } | TirExpr::Located { inner: a, .. } => {
                expr_collect(a, out, parallel_only)
            }
            TirExpr::Select { cond, then_expr, else_expr } => {
                expr_collect(cond, out, parallel_only);
                expr_collect(then_expr, out, parallel_only);
                expr_collect(else_expr, out, parallel_only);
            }
            TirExpr::Bin(_, a, b) | TirExpr::Cmp(_, a, b)
            | TirExpr::ListRepeat { value: a, len: b, .. } => {
                expr_collect(a, out, parallel_only);
                expr_collect(b, out, parallel_only);
            }
            TirExpr::List(elems) | TirExpr::Call(_, elems) | TirExpr::Math(_, elems)
            | TirExpr::NativeCallExpr { args: elems, .. } | TirExpr::ClassNew { args: elems, .. }
            | TirExpr::MethodCall { args: elems, .. } => {
                for e in elems { expr_collect(e, out, parallel_only); }
            }
            TirExpr::Dict(entries) => {
                for (k, v) in entries {
                    expr_collect(k, out, parallel_only);
                    expr_collect(v, out, parallel_only);
                }
            }
            TirExpr::Slice { list, start, end, step } => {
                expr_collect(list, out, parallel_only);
                if let Some(e) = start { expr_collect(e, out, parallel_only); }
                if let Some(e) = end { expr_collect(e, out, parallel_only); }
                if let Some(e) = step { expr_collect(e, out, parallel_only); }
            }
            TirExpr::Int(_) | TirExpr::Float(_) | TirExpr::Bool(_) | TirExpr::Str(_)
            | TirExpr::Local(_) | TirExpr::GlobalGet(_) | TirExpr::NoneValue
            | TirExpr::EmptyCollection { .. } => {}
        }
    }
    fn stmt_collect(s: &TirStmt, out: &mut HashSet<usize>, parallel_only: bool) {
        match s {
            TirStmt::Let(_, e) | TirStmt::Set(_, e) | TirStmt::ExprStmt(e)
            | TirStmt::Throw(e) | TirStmt::GlobalSet(_, e) | TirStmt::Return(Some(e)) => {
                expr_collect(e, out, parallel_only)
            }
            TirStmt::If { cond, then_body, else_body } => {
                expr_collect(cond, out, parallel_only);
                for s in then_body { stmt_collect(s, out, parallel_only); }
                for s in else_body { stmt_collect(s, out, parallel_only); }
            }
            TirStmt::While { cond, body } | TirStmt::ForEach { collection: cond, body, .. } => {
                expr_collect(cond, out, parallel_only);
                for s in body { stmt_collect(s, out, parallel_only); }
            }
            TirStmt::ForRange { start, end, step, body, .. } => {
                expr_collect(start, out, parallel_only);
                expr_collect(end, out, parallel_only);
                expr_collect(step, out, parallel_only);
                for s in body { stmt_collect(s, out, parallel_only); }
            }
            TirStmt::ListSet { list, index, value } | TirStmt::DictSet { dict: list, key: index, value } => {
                expr_collect(list, out, parallel_only);
                expr_collect(index, out, parallel_only);
                expr_collect(value, out, parallel_only);
            }
            TirStmt::MemberSet { receiver, value, .. } => {
                expr_collect(receiver, out, parallel_only);
                expr_collect(value, out, parallel_only);
            }
            TirStmt::ListAdd { receiver, arg } | TirStmt::ListInsert { receiver, arg, .. } => {
                expr_collect(receiver, out, parallel_only);
                expr_collect(arg, out, parallel_only);
            }
            TirStmt::ListReverse { receiver } | TirStmt::ListSort { receiver }
            | TirStmt::ListClear { receiver } | TirStmt::DictClear { receiver } => {
                expr_collect(receiver, out, parallel_only)
            }
            TirStmt::Try { body, catch_body, finally_body, .. } => {
                for s in body { stmt_collect(s, out, parallel_only); }
                for s in catch_body { stmt_collect(s, out, parallel_only); }
                if let Some(b) = finally_body {
                    for s in b { stmt_collect(s, out, parallel_only); }
                }
            }
            TirStmt::Match { scrutinee, arms, result, .. } => {
                let _ = (scrutinee, result);
                for arm in arms {
                    if let Some(g) = &arm.guard { expr_collect(g, out, parallel_only); }
                    for s in &arm.body { stmt_collect(s, out, parallel_only); }
                }
            }
            TirStmt::SetSlice { list, value, start, end, step } => {
                expr_collect(list, out, parallel_only);
                expr_collect(value, out, parallel_only);
                if let Some(e) = start { expr_collect(e, out, parallel_only); }
                if let Some(e) = end { expr_collect(e, out, parallel_only); }
                if let Some(e) = step { expr_collect(e, out, parallel_only); }
            }
            TirStmt::NativeCall { args, .. } => {
                for a in args { expr_collect(a, out, parallel_only); }
            }
            TirStmt::Return(None) | TirStmt::Break | TirStmt::Skip => {}
        }
    }
    let mut out = HashSet::new();
    for f in &tir.functions {
        for s in &f.body { stmt_collect(s, &mut out, parallel_only); }
        for d in f.defaults.iter().flatten() { expr_collect(d, &mut out, parallel_only); }
    }
    out
}

/// Non-parallel `MakeClosure` targets: the lambdas that can materialise a
/// first-class callable consumed by `CallObj`. `go` task thunks carry
/// `parallel: true` and produce opaque future handles instead, so they are
/// deliberately excluded here. `MakeClosure` is the sole TIR producer of
/// callable values, which makes this the complete static target set for any
/// indirect call in the program.
fn callobj_closure_targets(tir: &TirProgram) -> HashSet<usize> {
    let all = make_closure_indices(tir, false);
    let parallel = make_closure_indices(tir, true);
    all.difference(&parallel).copied().collect()
}

pub fn obj_compile(
    _program_id: u64,
    tir: &TirProgram,
    output: &Path,
    entry: Option<&str>,
) -> Result<EmitOutcome, String> {
    if tir.functions.is_empty() {
        return Err("no core functions found (nothing is eligible for native code)".to_string());
    }
    let entry_name = entry.unwrap_or("main");
    let parallel = tir_has_parallel_ops(tir);
    let entry_index = tir
        .functions
        .iter()
        .position(|f| f.name == entry_name)
        .ok_or_else(|| {
            format!("entry function '{entry_name}' is not in the compile-mode core subset")
        })?;

    let mut flag_builder = settings::builder();
    let _ = flag_builder.set("is_pic", "false");
    // A propagating generated function returns (tag, payload, error flag).
    // SystemV has RAX/RDX for the first two; this flag exposes RCX for the
    // third. All such functions are generated callers/callees, never the
    // `extern "sysv64"` NRT bridges, so the D-106 two-lane boundary is intact.
    let _ = flag_builder.set("enable_llvm_abi_extensions", "true");
    let native = cranelift_native::builder()
        .map_err(|e| format!("native ISA unsupported: {e:?}"))?;
    let isa = native
        .finish(settings::Flags::new(flag_builder))
        .map_err(|e| format!("ISA finish: {e:?}"))?;
    let object_builder = ObjectBuilder::new(isa, "un_object", default_libcall_names())
        .map_err(|e| format!("object builder: {e:?}"))?;
    let mut module = ObjectModule::new(object_builder);

    // Direct-call error propagation (W-2026-11-26-CROSSTHROW). Plain functions
    // gain a trailing i64 error flag so a compiled caller can route a callee's
    // error into its own catch handler instead of letting the callee dump an
    // uncaught trace. `un_main` keeps the public `() -> i64` ABI; lambdas and
    // class methods remain single-result because NRT calls them indirectly and
    // would ignore the extra flag.
    let method_names: HashSet<&str> = tir
        .class_methods
        .iter()
        .flat_map(|m| m.keys().map(String::as_str))
        .collect();
    let parallel_tasks = if parallel {
        tir_parallel_task_indices(tir)
    } else {
        HashSet::new()
    };
    let propagate: HashSet<usize> = (0..tir.functions.len())
        .filter(|&i| {
            i != entry_index
                && (parallel_tasks.contains(&i)
                    || !tir.functions[i].name.starts_with("__lambda_"))
                && !method_names.contains(tir.functions[i].name.as_str())
        })
        .collect();

    // Every generated body is a two-lane Value128 function (`un_v128_*`).
    // The exported `un_main` / `un_tir_N` symbols are thin single-word adapters
    // for the unchanged standalone driver and NRT indirect-call shim (D-106).
    let mut fids: HashMap<usize, cranelift_module::FuncId> = HashMap::new();
    let mut legacy_fids: HashMap<usize, cranelift_module::FuncId> = HashMap::new();
    let mut skipped: Vec<String> = Vec::new();
    for (i, f) in tir.functions.iter().enumerate() {
        let is_entry = i == entry_index;
        let legacy_symbol = if is_entry {
            "un_main".to_string()
        } else {
            format!("un_tir_{i}")
        };
        let inner_symbol = if is_entry {
            "un_v128_main".to_string()
        } else {
            format!("un_v128_{i}")
        };
        let internal_sig = internal_signature(&module, f, NativeMode::Obj, propagate.contains(&i));
        let legacy_sig = legacy_signature(&module, f, NativeMode::Obj, propagate.contains(&i));
        // Method pointers are referenced from the generated driver, so every
        // emitted function must be link-visible, not just the entry point.
        let linkage = Linkage::Export;
        match module.declare_function(&inner_symbol, linkage, &internal_sig) {
            Ok(fid) => {
                fids.insert(i, fid);
            }
            Err(e) => skipped.push(format!("{}: declare {inner_symbol}: {e:?}", f.name)),
        }
        match module.declare_function(&legacy_symbol, linkage, &legacy_sig) {
            Ok(fid) => {
                legacy_fids.insert(i, fid);
            }
            Err(e) => skipped.push(format!("{}: declare {legacy_symbol}: {e:?}", f.name)),
        }
    }

    let (error_free, closure_calls_frame_free) = compute_error_free(tir);
    let callobj_targets = callobj_closure_targets(tir);
    let mut emitted: Vec<String> = Vec::new();
    for (i, f) in tir.functions.iter().enumerate() {
        let (Some(&fid), Some(&legacy_fid)) = (fids.get(&i), legacy_fids.get(&i)) else {
            skipped.push(format!("{}: declaration failed", f.name));
            continue;
        };
        let internal_sig = internal_signature(&module, f, NativeMode::Obj, propagate.contains(&i));
        let legacy_sig = legacy_signature(&module, f, NativeMode::Obj, propagate.contains(&i));
        let needs_frame = error_free.get(i).copied().map(|p| !p).unwrap_or(true);
        let guard = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            emit_internal(f, &mut module, &fids, fid, &internal_sig, &tir.functions, &tir.class_field_order, NativeMode::Obj, needs_frame, closure_calls_frame_free, propagate.contains(&i), &propagate, parallel, &callobj_targets)
        }));
        match guard {
            Ok(Ok(())) => {
                match emit_legacy_adapter(f, &mut module, legacy_fid, fid, &legacy_sig, propagate.contains(&i)) {
                    Ok(()) => emitted.push(f.name.clone()),
                    Err(()) => skipped.push(format!("{}: legacy adapter failed", f.name)),
                }
            }
            _ => {
                skipped.push(format!("{}: emission failed (trap stub emitted)", f.name));
                let _ = emit_trap_stub(&mut module, fid, &internal_sig);
                let _ = emit_trap_stub(&mut module, legacy_fid, &legacy_sig);
            }
        }
    }

    let entry_emitted = tir
        .functions
        .iter()
        .position(|f| f.name == entry_name)
        .map(|i| emitted.contains(&tir.functions[i].name))
        .unwrap_or(false);
    if !entry_emitted {
        let reasons = skipped.join("; ");
        return Err(format!(
            "entry function '{entry_name}' was rejected (check the emitted/skipped lists). {reasons}"
        ));
    }

    let product = module.finish();
    let bytes = product
        .emit()
        .map_err(|e| format!("object emission failed: {e}"))?;
    std::fs::write(output, bytes).map_err(|e| format!("cannot write {}: {e}", output.display()))?;

    let mut class_methods = Vec::new();
    for (class_id, class_name) in tir.class_names.iter().enumerate() {
        let Some(method_names) = tir.class_methods.get(class_id) else { continue };
        for method_name in method_names.keys() {
            let exact = tir.functions.iter().enumerate().find(|(_, f)| {
                &f.name == method_name
                    && f.params.first() == Some(&crate::tir::TirTy::Class(class_id as u16))
            });
            let by_name = tir.functions.iter().enumerate().find(|(_, f)| &f.name == method_name);
            if let Some((tir_i, f)) = exact.or(by_name) {
                let ret_kind = f.ret.map_or(3, abi_kind);
                class_methods.push((class_name.clone(), method_name.clone(), tir_i, f.params.len(), ret_kind));
            }
        }
    }
    Ok(EmitOutcome {
        emitted,
        skipped,
        output: output.to_path_buf(),
        class_methods,
    })
}

fn declare_import<M: Module>(
    module: &mut M,
    name: &str,
    params: Vec<types::Type>,
    ret: Option<types::Type>,
) -> Result<cranelift_module::FuncId, ()> {
    let mut sig = module.make_signature();
    for t in params {
        sig.params.push(AbiParam::new(t));
    }
    if let Some(r) = ret {
        sig.returns.push(AbiParam::new(r));
    }
    module.declare_function(name, Linkage::Import, &sig).map_err(|_| ())
}

/// The pre-Value128, single-word signature. Only used for the exported
/// `un_main` / `un_tir_N` adapter symbols that the standalone driver and the
/// NRT indirect-call shim (`nrt/src/abi.rs`) still call on Windows fastcall.
/// Task 7/8 migrate those callers; the adapters keep this slice byte-identical.
fn legacy_signature<M: Module>(module: &M, f: &TirFn, mode: NativeMode, propagate_error: bool) -> cranelift_codegen::ir::Signature {
    let mut sig = module.make_signature();
    for t in &f.params {
        sig.params.push(AbiParam::new(match t {
            TirTy::Int => types::I64,
            TirTy::Float => types::F64,
            TirTy::Bool => types::I8,
            TirTy::Bytes | TirTy::Str | TirTy::ListInt | TirTy::ListFloat | TirTy::ListClass(_) | TirTy::DictStrInt | TirTy::DictStrFloat | TirTy::DictIntInt | TirTy::Class(_) | TirTy::ErrorObj | TirTy::Lambda(_) | TirTy::ListLambda | TirTy::Obj | TirTy::ListGen(_) | TirTy::DictGen(_, _) | TirTy::SetGen(_) | TirTy::TupleGen(_) => types::I64,
        }));
    }
    match &f.ret {
        Some(TirTy::Int) => sig.returns.push(AbiParam::new(types::I64)),
        Some(TirTy::Float) => sig.returns.push(AbiParam::new(types::F64)),
        Some(TirTy::Bool) => sig.returns.push(AbiParam::new(types::I8)),
        Some(TirTy::Bytes) | Some(TirTy::Str) => sig.returns.push(AbiParam::new(types::I64)),
        Some(TirTy::ListInt | TirTy::ListFloat | TirTy::ListClass(_) | TirTy::DictStrInt | TirTy::DictStrFloat | TirTy::DictIntInt | TirTy::Class(_) | TirTy::ErrorObj | TirTy::Lambda(_) | TirTy::ListLambda | TirTy::Obj | TirTy::ListGen(_) | TirTy::DictGen(_, _) | TirTy::SetGen(_) | TirTy::TupleGen(_)) => sig.returns.push(AbiParam::new(types::I64)),
        None => {
            if mode == NativeMode::Obj {
                sig.returns.push(AbiParam::new(types::I64));
            }
        }
    }
    if propagate_error {
        sig.returns.push(AbiParam::new(types::I64));
    }
    sig
}

/// Value128 signature for a generated function: every value parameter and
/// return is a pair of I64 lanes `(tag, payload)` in RDI/RSI → RAX/RDX
/// (`CallConv::SystemV`, D-106). A trailing I64 error flag is preserved for
/// internal direct-call error propagation.
fn internal_signature<M: Module>(module: &M, f: &TirFn, _mode: NativeMode, propagate_error: bool) -> cranelift_codegen::ir::Signature {
    let mut sig = module.make_signature();
    sig.call_conv = CallConv::SystemV;
    for _ in &f.params {
        sig.params.push(AbiParam::new(types::I64)); // lo: tag
        sig.params.push(AbiParam::new(types::I64)); // hi: payload
    }
    sig.returns.push(AbiParam::new(types::I64)); // lo: tag
    sig.returns.push(AbiParam::new(types::I64)); // hi: payload
    if propagate_error {
        sig.returns.push(AbiParam::new(types::I64));
    }
    sig
}

/// Declare an `extern "sysv64"` NRT bridge. Value128 parameters are passed as
/// two I64 lanes; scalar/non-value parameters keep their original types.
fn declare_v128_import<M: Module>(
    module: &mut M,
    name: &str,
    params: Vec<types::Type>,
    ret: Option<types::Type>,
) -> Result<cranelift_module::FuncId, ()> {
    let mut sig = module.make_signature();
    sig.call_conv = CallConv::SystemV;
    for t in params {
        sig.params.push(AbiParam::new(t));
    }
    if let Some(r) = ret {
        sig.returns.push(AbiParam::new(r));
    }
    module.declare_function(name, Linkage::Import, &sig).map_err(|_| ())
}

/// Declare a direct-call `unrt_*_v128` bridge that returns a full `Value128`
/// word: two I64 result lanes (tag, payload). Value-carrying parameters are
/// supplied as a (tag, payload) pair; plain i64/pointer/f64-bit parameters
/// occupy one lane each. These imports are the *direct-call* half of the
/// controlled dual surface (D-108): the original u64 aliases stay declared
/// for closure/adapter callers, which keep `unbox_obj`.
fn declare_word_import<M: Module>(
    module: &mut M,
    name: &str,
    params: Vec<types::Type>,
) -> Result<cranelift_module::FuncId, ()> {
    let mut sig = module.make_signature();
    sig.call_conv = CallConv::SystemV;
    for t in params {
        sig.params.push(AbiParam::new(t));
    }
    sig.returns.push(AbiParam::new(types::I64));
    sig.returns.push(AbiParam::new(types::I64));
    module.declare_function(name, Linkage::Import, &sig).map_err(|_| ())
}

/// Emit the exported single-word adapter for a two-lane generated function.
///
/// The standalone driver (`main.rs`) and NRT's indirect-call shim
/// (`nrt/src/abi.rs`) still call `un_main` / `un_tir_N` with the Windows
/// fastcall single-word ABI. This adapter converts their scalar/handle words
/// into `(tag, payload)` lanes, calls the two-lane body, and extracts the
/// payload lane back. It is the only intentional convention boundary in this
/// migration slice; Task 7/8 remove it together with the old callers.
fn emit_legacy_adapter<M: Module>(
    f: &TirFn,
    module: &mut M,
    fid: cranelift_module::FuncId,
    target: cranelift_module::FuncId,
    legacy_sig: &cranelift_codegen::ir::Signature,
    propagate_error: bool,
) -> Result<(), ()> {
    let mut ctx = module.make_context();
    ctx.func.signature = legacy_sig.clone();
    ctx.func.name = UserFuncName::user(0, fid.as_u32());
    let mut bctx = FunctionBuilderContext::new();
    let mut b = FunctionBuilder::new(&mut ctx.func, &mut bctx);
    let blk = b.create_block();
    b.append_block_params_for_function_params(blk);
    let args = b.block_params(blk).to_vec();
    b.switch_to_block(blk);

    let mut call_args = Vec::with_capacity(args.len() * 2);
    for (arg, ty) in args.iter().zip(f.params.iter()) {
        let tag = b.ins().iconst(types::I64, v128_tag(ty));
        let payload = match ty {
            TirTy::Float => b.ins().bitcast(types::I64, MemFlagsData::new(), *arg),
            TirTy::Bool => b.ins().uextend(types::I64, *arg),
            _ => *arg,
        };
        call_args.push(tag);
        call_args.push(payload);
    }
    let target_ref = module.declare_func_in_func(target, b.func);
    let res = b.ins().call(target_ref, &call_args);
    let results = b.inst_results(res).to_vec();
    // results[0] = tag lane, results[1] = payload lane, results[2] = error flag.
    let payload = results.get(1).copied().ok_or(())?;
    let returned = match &f.ret {
        Some(TirTy::Float) => b.ins().bitcast(types::F64, MemFlagsData::new(), payload),
        Some(TirTy::Bool) => b.ins().ireduce(types::I8, payload),
        _ => payload,
    };
    let mut returns = vec![returned];
    if propagate_error {
        returns.push(*results.get(2).ok_or(())?);
    }
    b.ins().return_(&returns);
    b.seal_all_blocks();
    b.finalize(module.target_config());
    module.define_function(fid, &mut ctx).map_err(|_| ())
}

fn emit_exit_depth<M: Module>(
    builder: &mut FunctionBuilder,
    module: &mut M,
    fid_exit: cranelift_module::FuncId,
    acquired: cranelift_codegen::ir::Value,
) {
    let one = builder.ins().iconst(types::I8, 1);
    let is_one = builder.ins().icmp(IntCC::Equal, acquired, one);
    let do_blk = builder.create_block();
    let skip_blk = builder.create_block();
    builder.ins().brif(is_one, do_blk, &[], skip_blk, &[]);
    builder.switch_to_block(do_blk);
    let exit_ref = module.declare_func_in_func(fid_exit, builder.func);
    builder.ins().call(exit_ref, &[]);
    builder.ins().jump(skip_blk, &[]);
    builder.seal_block(do_blk);
    builder.seal_block(skip_blk);
    builder.switch_to_block(skip_blk);
}

/// Collect the defer flush sequence appended by `tir::emit_defer_flushes`.
///
/// DEFERRING lowers each `defer` into a Bool flag (`Let(slot, Bool(true))`)
/// and appends `If { cond: Local(slot), then_body }` flushes at every exit, in
/// reverse registration order. The final flush suffix at the end of `f.body`
/// is therefore the complete LIFO sequence; exception propagation needs that
/// same sequence before the error is dumped. Only trailing `If`s whose flag
/// is set by a top-level `Let(slot, Bool(true))` qualify, so ordinary user
/// conditionals are left alone.
fn collect_defer_flushes(f: &TirFn) -> Vec<(u16, Vec<TirStmt>)> {
    let mut out = Vec::new();
    for stmt in f.body.iter().rev() {
        match stmt {
            TirStmt::If { cond: TirExpr::Local(slot), then_body, else_body }
                if else_body.is_empty()
                    && f.locals.get(*slot as usize) == Some(&TirTy::Bool)
                    && f.body.iter().any(|s| {
                        matches!(s, TirStmt::Let(s, TirExpr::Bool(true)) if *s == *slot)
                    }) =>
            {
                out.push((*slot, then_body.clone()));
            }
            _ => break,
        }
    }
    // Walked the suffix backwards; restore the LIFO drain order.
    out.reverse();
    out
}

struct FnEmit<'a> {
    internal_fids: &'a HashMap<usize, cranelift_module::FuncId>,
    fns: &'a [TirFn],
    vars: &'a [Variable],
    local_tys: &'a [TirTy],
    /// Class field declaration order, mirroring `nrt_register_field` order.
    /// Lets a statically known receiver resolve `self.field` to a layout
    /// index without a runtime string lookup.
    class_field_order: &'a [Vec<String>],
    fid_exit: Option<cranelift_module::FuncId>,
    acquired: Variable,
    bail_blk: Block,
    /// Shared landing block for errors that cannot be caught here.
    /// Reached only from panic sites and from the top-level entry: it drains
    /// defers and dumps the uncaught error, mirroring the VM's `end_call`.
    defer_drain_blk: Block,
    /// Landing block for catchable errors with no local handler in a compiled
    /// callee. Drains this function's defers, then returns the error flag to
    /// the caller so the caller's own handler (or its drain) can take it.
    /// Equals `defer_drain_blk` when `propagate_error` is false.
    error_route_blk: Block,
    /// True for plain Obj-mode functions that return an extra i64 error flag
    /// (0 = clean return, 1 = propagating error). The entry `un_main`, lambdas
    /// and class methods keep their public single-result ABI and still dump.
    propagate_error: bool,
    /// Direct-call targets compiled with the extra error flag. Lambdas and
    /// class methods are indirect through NRT and therefore excluded.
    propagate_targets: &'a HashSet<usize>,
    /// Defer bodies in LIFO order, extracted from the tail of `f.body`.
    defer_flushes: Vec<(u16, Vec<TirStmt>)>,
    /// While emitting a defer body, catchable errors are diverted here instead
    /// of reaching a handler or the propagating-error route: the VM's
    /// `function::end_call` replaces the call result with a defer's
    /// `Flow::Propagate` and keeps draining, so an error raised *inside* a
    /// defer does not escape and does not stop the remaining defers.
    /// The second field is the handler depth at defer entry: handlers pushed
    /// by a `try` nested in the defer body still win. `clear_error` is true
    /// for a normal flush (no outer error to preserve) and false while
    /// draining an exception, where the pending error belongs to the caller.
    /// Panics never use this route (D-092/D-093) and keep their own drain.
    defer_swallow: Option<(Block, usize, bool)>,
    loop_breaks: Vec<Block>,
    loop_skips: Vec<Block>,
    terminated: bool,
    mode: NativeMode,
    needs_frame: bool,
    /// True when every function materialised by `MakeClosure` is error-free.
    /// A typed scalar-return `CallObj` then needs no caller trace frame: the
    /// callee cannot raise and NRT's tag/arity checks are static guarantees.
    closure_calls_frame_free: bool,
    /// Lambdas that can be materialised as first-class callables by a
    /// non-parallel `MakeClosure`. Used to devirtualize a `CallObj` when the
    /// program has a single such target (or the callee's static type names a
    /// concrete member of this set). An empty set disables devirtualization.
    callobj_targets: &'a HashSet<usize>,
    active_handlers: Vec<cranelift_codegen::ir::Block>,
    current_span: Option<(usize, usize)>,
    unrt_str_new: Option<cranelift_module::FuncId>,
    unrt_call_native: Option<cranelift_module::FuncId>,
    unrt_none: Option<cranelift_module::FuncId>,
    /// Value128-aware boxing bridges (extern "sysv64", two I64 lanes in).
    unrt_obj_int_v128: Option<cranelift_module::FuncId>,
    unrt_obj_bool: Option<cranelift_module::FuncId>,
    unrt_obj_float_v128: Option<cranelift_module::FuncId>,
    /// Direct-call half of the controlled dual surface (D-108): these
    /// `unrt_*_v128` bridges return a two-lane word and are used only at
    /// statically known direct NRT call sites, which take the payload lane
    /// and skip `unbox_obj`. The original u64 aliases (declared below) stay
    /// on the closure/adapter path as the explicit conversion boundary.
    unrt_list_get_v128: Option<cranelift_module::FuncId>,
    unrt_list_set_v128: Option<cranelift_module::FuncId>,
    unrt_list_push_v128: Option<cranelift_module::FuncId>,
    unrt_list_insert_v128: Option<cranelift_module::FuncId>,
    unrt_list_pop_v128: Option<cranelift_module::FuncId>,
    unrt_dict_get_v128: Option<cranelift_module::FuncId>,
    unrt_dict_set_v128: Option<cranelift_module::FuncId>,
    unrt_member_get_v128: Option<cranelift_module::FuncId>,
    unrt_member_set_v128: Option<cranelift_module::FuncId>,
    unrt_str_cat_v128: Option<cranelift_module::FuncId>,
    /// Word-aware error predicate for direct-call error gates. It consumes
    /// both lanes so an inline scalar payload is never dereferenced as a
    /// handle; no runtime tag dispatch is emitted in generated code.
    unrt_obj_is_err_v128: Option<cranelift_module::FuncId>,
    unrt_list_len: Option<cranelift_module::FuncId>,
    unrt_list_get: Option<cranelift_module::FuncId>,
    unrt_list_get_int: Option<cranelift_module::FuncId>,
    /// Sequence-pattern probes: length of a list/tuple (-1 for other values)
    /// and a boxed element handle (0 for out of range / wrong type).
    unrt_match_seq_len: Option<cranelift_module::FuncId>,
    unrt_match_seq_get: Option<cranelift_module::FuncId>,
    /// Runtime `is` test used by type-name patterns (`Pattern::Type` in the VM).
    unrt_type_is: Option<cranelift_module::FuncId>,
    unrt_list_from_ints: Option<cranelift_module::FuncId>,
    unrt_list_from_floats: Option<cranelift_module::FuncId>,
    unrt_list_from_elems: Option<cranelift_module::FuncId>,
    unrt_list_repeat_int: Option<cranelift_module::FuncId>,
    unrt_list_repeat_float: Option<cranelift_module::FuncId>,
    unrt_int_from_obj: Option<cranelift_module::FuncId>,
    unrt_float_from_obj: Option<cranelift_module::FuncId>,
    unrt_dict_from_pairs: Option<cranelift_module::FuncId>,
    unrt_dict_get_int: Option<cranelift_module::FuncId>,
    unrt_dict_set_int: Option<cranelift_module::FuncId>,
    unrt_dict_keys: Option<cranelift_module::FuncId>,
    unrt_dict_values: Option<cranelift_module::FuncId>,
    unrt_dict_clear: Option<cranelift_module::FuncId>,
    unrt_list_set_int: Option<cranelift_module::FuncId>,
    unrt_write_error: Option<cranelift_module::FuncId>,
    nrt_set_error_site: Option<cranelift_module::FuncId>,
    nrt_push_frame: Option<cranelift_module::FuncId>,
    nrt_pop_frame: Option<cranelift_module::FuncId>,
    unrt_obj_closure: Option<cranelift_module::FuncId>,
    unrt_call_obj: Option<cranelift_module::FuncId>,
    /// Plain no-VM build symbols: declared when the TIR actually contains a
    /// parallel `go`/`wait`; `None` everywhere else so the plain-build object
    /// stream is unchanged.
    unrt_go: Option<cranelift_module::FuncId>,
    unrt_wait_v128: Option<cranelift_module::FuncId>,
    /// Mirrors `emit_internal`'s flag; gates the two emission branches.
    parallel: bool,
    unrt_global_get: Option<cranelift_module::FuncId>,
    unrt_global_set: Option<cranelift_module::FuncId>,
    unrt_take_error: Option<cranelift_module::FuncId>,
    unrt_dump_uncaught: Option<cranelift_module::FuncId>,
    unrt_make_int_div_zero: Option<cranelift_module::FuncId>,
    unrt_make_mod_zero_panic: Option<cranelift_module::FuncId>,
    unrt_make_math_expected_pos: Option<cranelift_module::FuncId>,
    unrt_make_math_sqrt_neg: Option<cranelift_module::FuncId>,
    unrt_class_new: Option<cranelift_module::FuncId>,
    unrt_member_get: Option<cranelift_module::FuncId>,
    /// Positional field lookup for `TirPattern::Fields`: the member at index
    /// `i` of `collections::all_names(value)` (0 when absent), mirroring the
    /// VM's `Pattern::Fields` positional arm.
    unrt_obj_field_at: Option<cranelift_module::FuncId>,
    unrt_obj_type_name: Option<cranelift_module::FuncId>,
    unrt_method_call: Option<cranelift_module::FuncId>,
    unrt_bool_from_obj: Option<cranelift_module::FuncId>,
    unrt_list_pop_at: Option<cranelift_module::FuncId>,
    unrt_list_sort: Option<cranelift_module::FuncId>,
    unrt_list_reverse: Option<cranelift_module::FuncId>,
    unrt_list_index_of: Option<cranelift_module::FuncId>,
    unrt_list_contains: Option<cranelift_module::FuncId>,
    unrt_obj_is_err: Option<cranelift_module::FuncId>,
    unrt_obj_is_panic: Option<cranelift_module::FuncId>,
    unrt_obj_eq: Option<cranelift_module::FuncId>,
    unrt_len: Option<cranelift_module::FuncId>,
    /// Dynamic (tagged) dispatch helpers. Only present in Obj mode; Vm-mode
    /// functions that touch `TirTy::Obj` are bailed to the interpreter.
    unrt_dyn_bin: Option<cranelift_module::FuncId>,
    unrt_dyn_un: Option<cranelift_module::FuncId>,
    str_literals: HashMap<Vec<u8>, cranelift_module::DataId>,
    str_literal_count: u32,
    fn_index: u32,
    math_ffi_fids: std::collections::HashMap<String, cranelift_module::FuncId>,
}

fn embed_str_bytes<M: Module>(
    emitter: &mut FnEmit,
    module: &mut M,
    builder: &mut FunctionBuilder,
    bytes: &[u8],
) -> cranelift_codegen::ir::GlobalValue {
    let data_id = match emitter.str_literals.get(bytes) {
        Some(id) => *id,
        None => {
            let name = format!("un_str_{}_{}", emitter.fn_index, emitter.str_literal_count);
            emitter.str_literal_count += 1;
            let data_id = module
                .declare_data(&name, Linkage::Local, false, false)
                .expect("declare embedded bytes data");
            let mut desc = cranelift_module::DataDescription::new();
            desc.define(bytes.to_vec().into_boxed_slice());
            desc.set_align(1);
            module
                .define_data(data_id, &desc)
                .expect("define embedded bytes data");
            emitter.str_literals.insert(bytes.to_vec(), data_id);
            data_id
        }
    };
    module.declare_data_in_func(data_id, builder.func)
}

/// Run the function's defers in LIFO order, mirroring the VM's `end_call`
/// drain on `Flow::Propagate`. The caller supplies the terminal action (dump
/// for panics / the top-level entry, or an error-flag return for propagation).
fn emit_defer_drain_seq<M: Module>(
    emitter: &mut FnEmit<'_>,
    builder: &mut FunctionBuilder,
    module: &mut M,
    f: &TirFn,
) {
    let drain = emitter.defer_flushes.clone();
    for (slot, body) in &drain {
        let flag = builder.use_var(emitter.vars[*slot as usize]);
        let run_blk = builder.create_block();
        let skip_blk = builder.create_block();
        builder.ins().brif(flag, run_blk, &[], skip_blk, &[]);
        builder.switch_to_block(run_blk);
        // Clear the flag before running the body so a nested error that
        // re-enters the drain cannot run this defer twice. The VM's
        // `pop_defer` likewise removes a defer before executing it.
        let zero = builder.ins().iconst(types::I8, 0);
        builder.def_var(emitter.vars[*slot as usize], zero);
        // A catchable error raised by this defer is consumed locally; control
        // rejoins the drain at the next defer. Panics still leave via their
        // own gate, which jumps back here to finish the drain before dumping.
        let swallow_blk = builder.create_block();
        let handler_depth = emitter.active_handlers.len();
        emitter.defer_swallow = Some((swallow_blk, handler_depth, false));
        emitter.terminated = false;
        let terminated = emit_block(body, emitter, builder, module, f);
        emitter.defer_swallow = None;
        if !terminated {
            builder.ins().jump(skip_blk, &[]);
        }
        builder.seal_block(run_blk);
        builder.switch_to_block(swallow_blk);
        builder.ins().jump(skip_blk, &[]);
        builder.seal_block(swallow_blk);
        builder.switch_to_block(skip_blk);
        builder.seal_block(skip_blk);
    }
    emitter.terminated = false;
}

fn emit_internal<M: Module>(
    f: &TirFn,
    module: &mut M,
    internal_fids: &HashMap<usize, cranelift_module::FuncId>,
    func_id: cranelift_module::FuncId,
    sig: &cranelift_codegen::ir::Signature,
    fns: &[TirFn],
    class_field_order: &[Vec<String>],
    mode: NativeMode,
    needs_frame: bool,
    closure_calls_frame_free: bool,
    propagate_error: bool,
    propagate_targets: &HashSet<usize>,
    parallel: bool,
    callobj_targets: &HashSet<usize>,
) -> Result<(), ()> {
    // The JIT depth guards belong to the removed `un native` Vm path; Obj
    // mode (plain `un build` / `un obj`) never acquires them.
    let fid_enter: Option<cranelift_module::FuncId> = None;
    let fid_exit: Option<cranelift_module::FuncId> = None;
    let mut func_ctx = module.make_context();
    let mut builder_ctx = FunctionBuilderContext::new();
    func_ctx.func.signature = sig.clone();
    func_ctx.func.name = UserFuncName::user(0, func_id.as_u32());
    let mut builder = FunctionBuilder::new(&mut func_ctx.func, &mut builder_ctx);

    let unrt_none = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_obj_none", vec![], Some(types::I64))?)
    } else {
        None
    };
    let unrt_str_new = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_str_from_bytes",
            vec![types::I64, types::I64],
            Some(types::I64),
        )?)
    } else {
        None
    };
    // Task 2's Value128 bridges: `extern "sysv64"` with (tag, payload) lanes.
    // The legacy u64 symbols stay untouched for the other, not-yet-migrated
    // callers; Task 8 renames these bridges to the canonical symbol names.
    let unrt_obj_int_v128 = if mode == NativeMode::Obj {
        Some(declare_v128_import(module, "unrt_obj_int_v128", vec![types::I64, types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_obj_bool = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_obj_bool", vec![types::I8], Some(types::I64))?)
    } else {
        None
    };
    let unrt_obj_float_v128 = if mode == NativeMode::Obj {
        Some(declare_v128_import(module, "unrt_obj_float_v128", vec![types::I64, types::I64], Some(types::I64))?)
    } else {
        None
    };
    // Direct-call Value128 bridges. A value-carrying parameter occupies a
    // (tag, payload) lane pair; plain i64/pointer parameters occupy one lane.
    let mut direct_v128 = |name: &str, params: Vec<types::Type>| {
        if mode == NativeMode::Obj {
            Some(declare_word_import(module, name, params).expect("declare direct unrt_*_v128 import"))
        } else {
            None
        }
    };
    let unrt_list_get_v128 = direct_v128("unrt_list_get_v128", vec![types::I64, types::I64]);
    let unrt_list_set_v128 = direct_v128("unrt_list_set_v128", vec![types::I64, types::I64, types::I64, types::I64]);
    let unrt_list_push_v128 = direct_v128("unrt_list_push_v128", vec![types::I64, types::I64, types::I64]);
    let unrt_list_insert_v128 = direct_v128("unrt_list_insert_v128", vec![types::I64, types::I64, types::I64, types::I64]);
    let unrt_list_pop_v128 = direct_v128("unrt_list_pop_v128", vec![types::I64]);
    let unrt_dict_get_v128 = direct_v128("unrt_dict_get_v128", vec![types::I64, types::I64, types::I64]);
    let unrt_dict_set_v128 = direct_v128("unrt_dict_set_v128", vec![types::I64, types::I64, types::I64, types::I64, types::I64]);
    let unrt_member_get_v128 = direct_v128("unrt_member_get_v128", vec![types::I64, types::I64, types::I64]);
    let unrt_member_set_v128 = direct_v128("unrt_member_set_v128", vec![types::I64, types::I64, types::I64, types::I64, types::I64]);
    let unrt_str_cat_v128 = direct_v128("unrt_str_concat_v128", vec![types::I64, types::I64, types::I64, types::I64]);
    let unrt_obj_is_err_v128 = if mode == NativeMode::Obj {
        Some(declare_v128_import(module, "unrt_obj_is_err_v128", vec![types::I64, types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_call_native = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_call_native",
            vec![types::I64, types::I64, types::I64, types::I64, types::I64, types::I64],
            Some(types::I64),
        )?)
    } else {
        None
    };
    let unrt_list_len = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_list_len", vec![types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_list_get = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_list_get", vec![types::I64, types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_list_get_int = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_list_get_int", vec![types::I64, types::I64], Some(types::I64))?)
    } else {
        None
    };
    // ARC-00: new ABI symbols for nested tuple/list pattern decomposition.
    // They report failure through sentinel values instead of error objects, so
    // a non-match never raises as a native error (VM `match_pattern` returns
    // false in the same situations).
    let unrt_match_seq_len = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_match_seq_len", vec![types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_match_seq_get = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_match_seq_get", vec![types::I64, types::I64], Some(types::I64))?)
    } else {
        None
    };
    // ARC-00: one new ABI symbol for bare type-name patterns. The native side
    // checks a boxed handle against a registered type name using the same
    // semantics as the VM's `is_obj` (primitives, `any`/`obj`, class names).
    let unrt_type_is = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_type_is",
            vec![types::I64, types::I64, types::I64],
            Some(types::I64),
        )?)
    } else {
        None
    };
    let unrt_list_from_ints = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_list_from_ints", vec![types::I64, types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_list_from_floats = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_list_from_floats", vec![types::I64, types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_list_from_elems = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_list_from_elems",
            vec![types::I64, types::I64],
            Some(types::I64),
        )?)
    } else {
        None
    };
    let unrt_list_repeat_int = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_list_repeat_int",
            vec![types::I64, types::I64],
            Some(types::I64),
        )?)
    } else {
        None
    };
    let unrt_list_repeat_float = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_list_repeat_float",
            vec![types::F64, types::I64],
            Some(types::I64),
        )?)
    } else {
        None
    };
    let unrt_int_from_obj = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_int_from_obj", vec![types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_float_from_obj = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_float_from_obj", vec![types::I64], Some(types::F64))?)
    } else {
        None
    };
    let unrt_dict_from_pairs = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_dict_from_pairs", vec![types::I64, types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_dict_get_int = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_dict_get_int",
            vec![types::I64, types::I64, types::I64],
            Some(types::I64),
        )?)
    } else {
        None
    };
    let unrt_obj_is_err = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_obj_is_err", vec![types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_obj_is_panic = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_obj_is_panic", vec![types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_dict_set_int = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_dict_set_int", vec![types::I64, types::I64, types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_dict_keys = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_dict_keys", vec![types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_dict_values = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_dict_values", vec![types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_dict_clear = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_dict_clear", vec![types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_list_set_int = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_list_set_int", vec![types::I64, types::I64, types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_write_error = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_write_error", vec![types::I64], None)?)
    } else {
        None
    };
    let nrt_set_error_site = if mode == NativeMode::Obj {
        Some(declare_import(module, "nrt_set_error_site", vec![types::I64, types::I64], None)?)
    } else { None };
    let nrt_push_frame = if mode == NativeMode::Obj {
        Some(declare_import(module, "nrt_push_frame", vec![types::I64, types::I64, types::I64, types::I64], None)?)
    } else { None };
    let nrt_pop_frame = if mode == NativeMode::Obj {
        Some(declare_import(module, "nrt_pop_frame", vec![], None)?)
    } else { None };
    let unrt_obj_closure = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_obj_closure",
            vec![types::I64, types::I64, types::I64],
            Some(types::I64),
        )?)
    } else { None };
    let unrt_call_obj = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_call_obj",
            vec![types::I64, types::I64, types::I64],
            Some(types::I64),
        )?)
    } else { None };
    // W-2026-11-27-P06-CMP: the scheduler C ABI. `uintptr_t` is I64 on the
    // single supported target (x86_64). Declared only for the plain-build
    // parallel path; programs without parallel ops never reference these symbols.
    let unrt_go = if mode == NativeMode::Obj && parallel {
        Some(declare_import(
            module,
            "unrt_go",
            vec![types::I64, types::I64, types::I64],
            Some(types::I64),
        )?)
    } else { None };
    let unrt_wait_v128 = if mode == NativeMode::Obj && parallel {
        Some(declare_v128_import(
            module,
            "unrt_wait_v128",
            vec![types::I64, types::I64, types::I64],
            Some(types::I64),
        )?)
    } else { None };
    // `unrt_trace` is part of the agreed ABI and is registered for the
    // parallel object, but the compiler never calls it: NRT serializes the
    // worker trace into `unrt_wait`'s thread-local error buffer instead.
    let _unrt_trace = if mode == NativeMode::Obj && parallel {
        Some(declare_import(
            module,
            "unrt_trace",
            vec![types::I64, types::I64, types::I64],
            Some(types::I64),
        )?)
    } else { None };
    let unrt_global_get = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_global_get", vec![types::I64], Some(types::I64))?)
    } else { None };
    let unrt_global_set = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_global_set", vec![types::I64, types::I64], Some(types::I64))?)
    } else { None };
    let unrt_take_error = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_take_error", vec![], Some(types::I64))?)
    } else {
        None
    };
    let unrt_dump_uncaught = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_dump_uncaught", vec![], None)?)
    } else {
        None
    };
    let unrt_make_int_div_zero = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_make_int_div_zero", vec![], Some(types::I64))?)
    } else {
        None
    };
    let unrt_make_mod_zero_panic = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_make_mod_zero_panic", vec![], Some(types::I64))?)
    } else {
        None
    };
    let unrt_make_math_expected_pos = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_make_math_expected_pos",
            vec![],
            Some(types::I64),
        )?)
    } else {
        None
    };
    let unrt_make_math_sqrt_neg = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_make_math_sqrt_neg",
            vec![],
            Some(types::I64),
        )?)
    } else {
        None
    };
    let unrt_class_new = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_class_new",
            vec![types::I64, types::I64, types::I64, types::I64],
            Some(types::I64),
        )?)
    } else {
        None
    };
    let unrt_member_get = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_member_get",
            vec![types::I64, types::I64, types::I64],
            Some(types::I64),
        )?)
    } else {
        None
    };
    // ARC-00: reuse the existing ABI (implemented by both `unrt.rs` and
    // `libnrt.a`) for positional field destructuring; no new symbol needed.
    let unrt_obj_field_at = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_obj_field_at",
            vec![types::I64, types::I64],
            Some(types::I64),
        )?)
    } else {
        None
    };
    let unrt_obj_type_name = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_obj_type_name",
            vec![types::I64, types::I64, types::I64],
            Some(types::I64),
        )?)
    } else {
        None
    };
    let unrt_method_call = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_method_call",
            vec![types::I64, types::I64, types::I64, types::I64, types::I64],
            Some(types::I64),
        )?)
    } else {
        None
    };
    let unrt_bool_from_obj = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_bool_from_obj", vec![types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_list_pop_at = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_list_pop_at", vec![types::I64, types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_list_sort = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_list_sort", vec![types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_list_reverse = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_list_reverse", vec![types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_list_index_of = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_list_index_of", vec![types::I64, types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_list_contains = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_list_contains", vec![types::I64, types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_len = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_len", vec![types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_obj_eq = if mode == NativeMode::Obj {
        Some(declare_import(module, "unrt_obj_eq", vec![types::I64, types::I64], Some(types::I64))?)
    } else {
        None
    };
    let unrt_dyn_bin = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_dyn_bin",
            vec![types::I64, types::I64, types::I64],
            Some(types::I64),
        )?)
    } else {
        None
    };
    let unrt_dyn_un = if mode == NativeMode::Obj {
        Some(declare_import(
            module,
            "unrt_dyn_un",
            vec![types::I64, types::I64],
            Some(types::I64),
        )?)
    } else {
        None
    };

    let vars: Vec<Variable> = f
        .locals
        .iter()
        .map(|t| {
            builder.declare_var(match t {
                TirTy::Int => types::I64,
                TirTy::Float => types::F64,
                TirTy::Bool => types::I8,
                TirTy::Bytes | TirTy::Str | TirTy::ListInt | TirTy::ListFloat | TirTy::ListClass(_) | TirTy::DictStrInt | TirTy::DictStrFloat | TirTy::DictIntInt | TirTy::Class(_) | TirTy::ErrorObj | TirTy::Lambda(_) | TirTy::ListLambda | TirTy::Obj | TirTy::ListGen(_) | TirTy::DictGen(_, _) | TirTy::SetGen(_) | TirTy::TupleGen(_) => types::I64,
            })
        })
        .collect();
    let acquired = builder.declare_var(types::I8);

    let entry = builder.create_block(); 
    builder.append_block_params_for_function_params(entry);
    let incoming = builder.block_params(entry).to_vec();
    builder.switch_to_block(entry);

    // Two-lane ABI: incoming[2*i] is the tag lane (known statically from TIR),
    // incoming[2*i + 1] is the payload lane. The tag lane is deliberately not
    // read on the scalar path; no runtime tag dispatch is emitted.
    for (i, var) in vars.iter().enumerate().take(f.params.len()) {
        let lane = incoming[2 * i + 1];
        let v = lane_to_ssa(lane, &f.params[i], &mut builder);
        builder.def_var(*var, v);
    }
    for (var, ty) in vars.iter().skip(f.params.len()).zip(&f.locals[f.params.len()..]) {
        match ty {
            TirTy::Int => {
                let zero = builder.ins().iconst(types::I64, 0);
                builder.def_var(*var, zero);
            }
            TirTy::Float => {
                let zero = builder.ins().f64const(0.0);
                builder.def_var(*var, zero);
            }
            TirTy::Bool => {
                let zero = builder.ins().iconst(types::I8, 0);
                builder.def_var(*var, zero);
            }
            TirTy::Bytes | TirTy::Str => {
                let v = match unrt_none {
                    Some(id) => {
                        let none_ref = module.declare_func_in_func(id, builder.func);
                        let res = builder.ins().call(none_ref, &[]);
                        builder.inst_results(res)[0]
                    }
                    None => builder.ins().iconst(types::I64, 0),
                };
                builder.def_var(*var, v);
            }
            TirTy::ListInt | TirTy::ListFloat | TirTy::ListClass(_) | TirTy::DictStrInt | TirTy::DictStrFloat | TirTy::DictIntInt | TirTy::Class(_) | TirTy::ErrorObj | TirTy::Lambda(_) | TirTy::ListLambda | TirTy::Obj | TirTy::ListGen(_) | TirTy::DictGen(_, _) | TirTy::SetGen(_) | TirTy::TupleGen(_) => {
                let v = match unrt_none {
                    Some(id) => {
                        let none_ref = module.declare_func_in_func(id, builder.func);
                        let res = builder.ins().call(none_ref, &[]);
                        builder.inst_results(res)[0]
                    }
                    None => builder.ins().iconst(types::I64, 0),
                };
                builder.def_var(*var, v);
            }
        }
    }
    let (body_entry, bail_entry) = if let Some(fid_enter) = fid_enter {
        let enter_ref = module.declare_func_in_func(fid_enter, builder.func);
        let enter_res = builder.ins().call(enter_ref, &[]);
        let too_deep_i64 = builder.inst_results(enter_res)[0];
        let too_deep = builder.ins().ireduce(types::I8, too_deep_i64);
        builder.def_var(acquired, too_deep);
        let zero_i8 = builder.ins().iconst(types::I8, 0);
        let entered = builder.ins().icmp(IntCC::Equal, too_deep, zero_i8);
        let body_entry = builder.create_block();
        let bail_entry = builder.create_block();
        builder.ins().brif(entered, body_entry, &[], bail_entry, &[]);
        (body_entry, Some(bail_entry))
    } else {
        let zero = builder.ins().iconst(types::I8, 0);
        builder.def_var(acquired, zero);
        (entry, None)
    };
    if let Some(bail_entry) = bail_entry {
        builder.switch_to_block(bail_entry);
        emit_internal_return(
            f,
            &mut builder,
            module,
            fid_exit,
            acquired,
            None,
            true,
            mode,
            propagate_error,
            None,
        );
        builder.seal_block(bail_entry);
    }

    let bail_blk = builder.create_block();
    let defer_drain_blk = builder.create_block();
    let propagate_blk = builder.create_block();
    let error_route_blk = if propagate_error { propagate_blk } else { defer_drain_blk };
    let defer_flushes = collect_defer_flushes(f);

    // `fid_enter == None` returns `body_entry == entry`; `entry` is already
    // active and (unterminated) not filled, which `switch_to_block` rejects.
    // Only switch when a separate `body_entry` was created and `entry` was
    // already terminated (`brif` / `emit_internal_return` above). No semantic
    // change; release `debug_assert`s hide this on non-debug builds.
    if body_entry != entry {
        builder.switch_to_block(body_entry);
    }
    let mut emitter = FnEmit {
        internal_fids,
        fns,
        vars: &vars,
        local_tys: &f.locals,
        class_field_order,
        fid_exit,
        acquired,
        bail_blk,
        defer_drain_blk,
        error_route_blk,
        propagate_error,
        propagate_targets,
        defer_flushes,
        defer_swallow: None,
        loop_breaks: Vec::new(),
        loop_skips: Vec::new(),
        terminated: false,
        mode,
        needs_frame,
        closure_calls_frame_free,
        callobj_targets,
        active_handlers: Vec::new(),
        current_span: None,
        unrt_str_new,
        unrt_call_native,
        unrt_none,
        unrt_obj_int_v128,
        unrt_obj_bool,
        unrt_obj_float_v128,
        unrt_list_get_v128,
        unrt_list_set_v128,
        unrt_list_push_v128,
        unrt_list_insert_v128,
        unrt_list_pop_v128,
        unrt_dict_get_v128,
        unrt_dict_set_v128,
        unrt_member_get_v128,
        unrt_member_set_v128,
        unrt_str_cat_v128,
        unrt_obj_is_err_v128,
        unrt_list_len,
        unrt_list_get,
        unrt_list_get_int,
        unrt_match_seq_len,
        unrt_match_seq_get,
        unrt_type_is,
        unrt_list_from_ints,
        unrt_list_from_floats,
        unrt_list_from_elems,
        unrt_list_repeat_int,
        unrt_list_repeat_float,
        unrt_int_from_obj,
        unrt_float_from_obj,
        unrt_dict_from_pairs,
        unrt_dict_get_int,
        unrt_dict_set_int,
        unrt_dict_keys,
        unrt_dict_values,
        unrt_dict_clear,
        unrt_list_set_int,
        unrt_write_error,
        nrt_set_error_site,
        nrt_push_frame,
        nrt_pop_frame,
        unrt_obj_closure,
        unrt_call_obj,
        unrt_go,
        unrt_wait_v128,
        parallel,
        unrt_global_get,
        unrt_global_set,
        unrt_take_error,
        unrt_dump_uncaught,
        unrt_make_int_div_zero,
        unrt_make_math_expected_pos,
        unrt_make_math_sqrt_neg,
        unrt_make_mod_zero_panic,
        unrt_class_new,
        unrt_member_get,
        unrt_obj_field_at,
        unrt_obj_type_name,
        unrt_method_call,
        unrt_bool_from_obj,
        unrt_list_pop_at,
        unrt_list_sort,
        unrt_list_reverse,
        unrt_list_index_of,
        unrt_list_contains,
        unrt_obj_is_err,
        unrt_obj_is_panic,
        unrt_obj_eq,
        unrt_len,
        unrt_dyn_bin,
        unrt_dyn_un,
        str_literals: HashMap::new(),
        str_literal_count: 0,
        fn_index: f.index as u32,
        math_ffi_fids: std::collections::HashMap::new(),
    };
    for stmt in &f.body {
        if emitter.terminated {
            continue;
        }
        emit_stmt(stmt, &mut emitter, &mut builder, module, f);
    }
    if !emitter.terminated {
        match f.ret {
            None => emit_internal_return(
                f,
                &mut builder,
                module,
                fid_exit,
                acquired,
                None,
                false,
                mode,
                propagate_error,
                None,
            ),
            Some(_) => emit_internal_return(
                f,
                &mut builder,
                module,
                fid_exit,
                acquired,
                None,
                true,
                mode,
                propagate_error,
                None,
            ),
        }
    }
    builder.seal_block(body_entry);

    // Panic / top-level error path: drain defers, then dump the uncaught error
    // exactly as the interpreter's `report()` does. Panics never reach a catch
    // handler, including one in a compiled caller.
    builder.switch_to_block(defer_drain_blk);
    if emitter.mode == NativeMode::Obj {
        emit_defer_drain_seq(&mut emitter, &mut builder, module, f);
        let d_id = emitter.unrt_dump_uncaught.expect("unrt import required");
        let d_ref = module.declare_func_in_func(d_id, builder.func);
        let _ = builder.ins().call(d_ref, &[]);
        builder.ins().trap(TrapCode::unwrap_user(3));
    } else {
        // Vm mode has no NRT error bridge. Defer execution belongs to the
        // interpreter, which re-runs a bailed function; draining here would
        // double-run defers. Bail back to the interpreter instead.
        builder.ins().jump(bail_blk, &[]);
    }
    builder.seal_block(defer_drain_blk);

    // Catchable errors with no handler inside a compiled callee: drain this
    // function's defers (the VM's `end_call` on `Flow::Propagate`) and hand the
    // error back to the caller via the trailing flag. The error itself stays in
    // NRT's pending slot so the caller's handler can take it with its trace and
    // source site intact.
    if propagate_error {
        builder.switch_to_block(propagate_blk);
        emit_defer_drain_seq(&mut emitter, &mut builder, module, f);
        let one = builder.ins().iconst(types::I64, 1);
        emit_internal_return(
            f,
            &mut builder,
            module,
            fid_exit,
            acquired,
            None,
            false,
            mode,
            true,
            Some(one),
        );
        builder.seal_block(propagate_blk);
    }

    builder.switch_to_block(bail_blk);
    emit_internal_return(
        f,
        &mut builder,
        module,
        fid_exit,
        acquired,
        None,
        true,
        mode,
        propagate_error,
        None,
    );
    builder.seal_block(bail_blk);

    builder.seal_all_blocks();
    builder.finalize(module.target_config());
    #[cfg(test)]
    test_clif_capture::set(func_ctx.func.to_string());
    match module.define_function(func_id, &mut func_ctx) {
        Ok(()) => Ok(()),
        Err(error) => {
            if std::env::var_os("UV_TIR_DEBUG").is_some() {
                eprintln!("TIRDBG define_function failed for '{}' sig={:?}: {error:?}", f.name, func_ctx.func.signature);
            }
            Err(())
        }
    }
}

fn emit_internal_return<M: Module>(
    f: &TirFn,
    builder: &mut FunctionBuilder,
    module: &mut M,
    fid_exit: Option<cranelift_module::FuncId>,
    acquired: Variable,
    result: Option<cranelift_codegen::ir::Value>,
    _bail: bool,
    _mode: NativeMode,
    propagate_error: bool,
    error_flag: Option<cranelift_codegen::ir::Value>,
) {
    if let Some(fid_exit) = fid_exit {
        let acquired_v = builder.use_var(acquired);
        emit_exit_depth(builder, module, fid_exit, acquired_v);
    }
    // Value128 return: lo lane is the static tag, hi lane the payload bits.
    // Float payloads are bitcast to I64 so the f64 bit pattern (NaN, -0.0,
    // ±Inf) survives the two integer lanes unchanged (D-106).
    let mut returns = Vec::new();
    let (tag, payload): (i64, cranelift_codegen::ir::Value) = match (&f.ret, result) {
        (Some(ty), Some(v)) => {
            let lane = match ty {
                TirTy::Float => builder.ins().bitcast(types::I64, MemFlagsData::new(), v),
                TirTy::Bool => builder.ins().uextend(types::I64, v),
                _ => v,
            };
            (v128_tag(ty), lane)
        }
        (Some(ty), None) => {
            let zero = match ty {
                TirTy::Float => {
                    let zero = builder.ins().f64const(0.0);
                    builder.ins().bitcast(types::I64, MemFlagsData::new(), zero)
                }
                _ => builder.ins().iconst(types::I64, 0),
            };
            (v128_tag(ty), zero)
        }
        (None, _) => {
            // Obj mode always returns a value word; the Vm path is dead.
            (V128_TAG_NONE, builder.ins().iconst(types::I64, 0))
        }
    };
    returns.push(builder.ins().iconst(types::I64, tag));
    returns.push(payload);
    if propagate_error {
        let flag = error_flag.unwrap_or_else(|| builder.ins().iconst(types::I64, 0));
        returns.push(flag);
    }
    builder.ins().return_(&returns);
}

fn emit_block<M: Module>(
    body: &[TirStmt],
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
    f: &TirFn,
) -> bool {
    for stmt in body {
        if emitter.terminated {
            return true;
        }
        if emit_stmt(stmt, emitter, builder, module, f) {
            return true;
        }
    }
    false
}

/// Call the existing `unrt_call_native` bridge with already-boxed handle
/// arguments. Used by slice read/write TIR, which reuses NRT's
/// `("list", "slice" | "set_slice")` dispatch instead of adding new `unrt_*`
/// C ABI symbols.
fn emit_native_dispatch<M: Module>(
    module_name: &str,
    member: &str,
    args: &[cranelift_codegen::ir::Value],
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
    f: &TirFn,
) -> cranelift_codegen::ir::Value {
    if emitter.mode == NativeMode::Obj && emitter.needs_frame {
        if let Some(push) = emitter.nrt_push_frame {
            let gv = embed_str_bytes(emitter, module, builder, f.name.as_bytes());
            let np = builder.ins().symbol_value(types::I64, gv);
            let nl = builder.ins().iconst(types::I64, f.name.as_bytes().len() as i64);
            let (start, len) = emitter.current_span.unwrap_or((0, 0));
            let s = builder.ins().iconst(types::I64, start as i64);
            let l = builder.ins().iconst(types::I64, len as i64);
            let pr = module.declare_func_in_func(push, builder.func);
            let _ = builder.ins().call(pr, &[np, nl, s, l]);
        }
    }
    let slot = builder.create_sized_stack_slot(cranelift_codegen::ir::StackSlotData::new(
        cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
        (8 * args.len()).max(8) as u32,
        8,
    ));
    for (i, v) in args.iter().enumerate() {
        let addr = builder.ins().stack_addr(types::I64, slot, 8 * i as i32);
        builder.ins().store(cranelift_codegen::ir::MemFlagsData::new(), *v, addr, 0);
    }
    let sp = builder.ins().stack_addr(types::I64, slot, 0);
    let mod_gv = embed_str_bytes(emitter, module, builder, module_name.as_bytes());
    let member_gv = embed_str_bytes(emitter, module, builder, member.as_bytes());
    let mod_ptr = builder.ins().symbol_value(types::I64, mod_gv);
    let mod_len = builder.ins().iconst(types::I64, module_name.as_bytes().len() as i64);
    let member_ptr = builder.ins().symbol_value(types::I64, member_gv);
    let member_len = builder.ins().iconst(types::I64, member.as_bytes().len() as i64);
    let argc = builder.ins().iconst(types::I64, args.len() as i64);
    let id = emitter
        .unrt_call_native
        .expect("unrt import required for native dispatch");
    let call_ref = module.declare_func_in_func(id, builder.func);
    let res = builder.ins().call(call_ref, &[mod_ptr, mod_len, member_ptr, member_len, sp, argc]);
    let raw = builder.inst_results(res)[0];
    emit_error_gate(emitter, builder, module, raw);
    if emitter.mode == NativeMode::Obj && emitter.needs_frame {
        if let Some(pop) = emitter.nrt_pop_frame {
            let pr = module.declare_func_in_func(pop, builder.func);
            let _ = builder.ins().call(pr, &[]);
        }
    }
    raw
}

/// Box a slice bound: `None` is passed as the none handle (tag 4), which NRT's
/// `list.slice` / `list.set_slice` treat as an omitted bound.
fn emit_slice_bound<M: Module>(
    bound: Option<&TirExpr>,
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
    f: &TirFn,
) -> cranelift_codegen::ir::Value {
    match bound {
        None => {
            let id = emitter.unrt_none.expect("unrt import required for slice bounds");
            let r = module.declare_func_in_func(id, builder.func);
            let call = builder.ins().call(r, &[]);
            builder.inst_results(call)[0]
        }
        Some(expr) => {
            let (v, ty) = emit_expr(expr, emitter, builder, module, f);
            debug_assert_eq!(ty, TirTy::Int);
            wrap_as_obj(v, ty, emitter, builder, module)
        }
    }
}

/// Emit the implicit "no match case" failure. The message and error path are
/// the same as the VM's `Op::Unsupported` for `match`, so `un run` and a plain
/// `un build` print byte-identical output. The existing `unrt_write_error` /
/// `unrt_dump_uncaught` pair is reused; no new unrt symbol is introduced.
fn emit_no_match_case<M: Module>(
    span: (usize, usize),
    emitter: &mut FnEmit<'_>,
    builder: &mut FunctionBuilder,
    module: &mut M,
    f: &TirFn,
) {
    let prev = emitter.current_span;
    emitter.current_span = Some(span);
    let msg = TirExpr::Str("no match case".to_string());
    let (value, ty) = emit_expr(&msg, emitter, builder, module, f);
    let obj = wrap_as_obj(value, ty, emitter, builder, module);
    emit_set_error_site(emitter, builder, module);
    emitter.current_span = prev;
    let wid = emitter.unrt_write_error.expect("unrt import required");
    let wref = module.declare_func_in_func(wid, builder.func);
    let _ = builder.ins().call(wref, &[obj]);
    emit_error_dispatch(emitter, builder, module);
    emitter.terminated = true;
}

/// Emit one pattern test. On success control reaches `success_blk` (bind slots
/// have been written); on failure it reaches `fail_blk`, the arm's shared
/// landing pad. Sequence patterns use the two `unrt_match_seq_*` probes so a
/// non-sequence / length mismatch / short element is an ordinary non-match,
/// never a native error. Nested items are checked left to right and all bind
/// writes happen only after the corresponding item succeeded.
fn emit_match_pattern<M: Module>(
    pattern: &TirPattern,
    value: cranelift_codegen::ir::Value,
    value_ty: TirTy,
    success_blk: Block,
    fail_blk: Block,
    emitter: &mut FnEmit<'_>,
    builder: &mut FunctionBuilder,
    module: &mut M,
    f: &TirFn,
) {
    match pattern {
        TirPattern::Wildcard => {
            builder.ins().jump(success_blk, &[]);
        }
        TirPattern::Bind(slot) => {
            // Bind slots for nested patterns are typed from typeck's element
            // type, which may differ from the dynamically probed value type.
            let declared = emitter.local_tys[*slot as usize];
            let stored = coerce_value(value, value_ty, declared, emitter, builder, module);
            builder.def_var(emitter.vars[*slot as usize], stored);
            builder.ins().jump(success_blk, &[]);
        }
        TirPattern::Literal(lit) => {
            let (lit_value, lit_ty) = emit_expr(lit, emitter, builder, module, f);
            let (cond, _) = emit_cmp(
                TirCmp::Eq,
                value,
                value_ty,
                lit_value,
                lit_ty,
                emitter,
                builder,
                module,
            );
            builder.ins().brif(cond, success_blk, &[], fail_blk, &[]);
        }
        TirPattern::Tuple(items) => {
            // An empty tuple pattern never matches: VM `Pattern::Tuple`
            // rejects an empty unpack before comparing lengths.
            if items.is_empty() {
                builder.ins().jump(fail_blk, &[]);
                return;
            }
            let handle = wrap_as_obj(value, value_ty, emitter, builder, module);
            let len_id = emitter.unrt_match_seq_len.expect("unrt import required for patterns");
            let len_ref = module.declare_func_in_func(len_id, builder.func);
            let len_call = builder.ins().call(len_ref, &[handle]);
            let len = builder.inst_results(len_call)[0];
            let expected = builder.ins().iconst(types::I64, items.len() as i64);
            let equal = builder.ins().icmp(IntCC::Equal, len, expected);
            let body_blk = builder.create_block();
            builder.ins().brif(equal, body_blk, &[], fail_blk, &[]);

            builder.switch_to_block(body_blk);
            emitter.terminated = false;
            let get_id = emitter.unrt_match_seq_get.expect("unrt import required for patterns");
            let get_ref = module.declare_func_in_func(get_id, builder.func);
            let elem_ty = seq_elem_tir(value_ty);
            for (index, item) in items.iter().enumerate() {
                let idx = builder.ins().iconst(types::I64, index as i64);
                let get_call = builder.ins().call(get_ref, &[handle, idx]);
                let raw = builder.inst_results(get_call)[0];
                let zero = builder.ins().iconst(types::I64, 0);
                let got = builder.ins().icmp(IntCC::NotEqual, raw, zero);
                let item_blk = builder.create_block();
                builder.ins().brif(got, item_blk, &[], fail_blk, &[]);
                builder.switch_to_block(item_blk);
                emitter.terminated = false;

                if index == 0 {
                    // `vm::match_pattern` rejects a sequence whose first item
                    // is an error object before testing any element.
                    let err_id = emitter.unrt_obj_is_err.expect("unrt import required for patterns");
                    let err_ref = module.declare_func_in_func(err_id, builder.func);
                    let err_call = builder.ins().call(err_ref, &[raw]);
                    let is_err = builder.inst_results(err_call)[0];
                    let no_err = builder.ins().icmp(IntCC::Equal, is_err, zero);
                    let clean_blk = builder.create_block();
                    builder.ins().brif(no_err, clean_blk, &[], fail_blk, &[]);
                    builder.switch_to_block(clean_blk);
                    emitter.terminated = false;
                }

                let elem_value = unbox_obj(raw, elem_ty, emitter, builder, module);
                let next_blk = builder.create_block();
                emit_match_pattern(
                    item, elem_value, elem_ty, next_blk, fail_blk,
                    emitter, builder, module, f,
                );
                builder.switch_to_block(next_blk);
                emitter.terminated = false;
            }
            builder.ins().jump(success_blk, &[]);
        }
        TirPattern::Type { name } => {
            let handle = wrap_as_obj(value, value_ty, emitter, builder, module);
            let gv = embed_str_bytes(emitter, module, builder, name.as_bytes());
            let nptr = builder.ins().symbol_value(types::I64, gv);
            let nlen = builder.ins().iconst(types::I64, name.len() as i64);
            let id = emitter.unrt_type_is.expect("unrt import required for type patterns");
            let type_ref = module.declare_func_in_func(id, builder.func);
            let call = builder.ins().call(type_ref, &[handle, nptr, nlen]);
            let ok = builder.inst_results(call)[0];
            builder.ins().brif(ok, success_blk, &[], fail_blk, &[]);
        }
        TirPattern::Or(alternatives) => {
            emit_match_pattern_or(
                alternatives, 0, value, value_ty, success_blk, fail_blk,
                emitter, builder, module, f,
            );
        }
        TirPattern::Class { name, inner } => {
            emit_class_pattern_check(name, inner, value, value_ty, success_blk, fail_blk,
                emitter, builder, module, f);
        }
        TirPattern::Variant { enum_name, variant_name, inner } => {
            emit_variant_pattern_check(enum_name, variant_name, inner, value, value_ty,
                success_blk, fail_blk, emitter, builder, module, f);
        }
        TirPattern::Fields(fields) => {
            // Mirror `vm::match_pattern`'s `Pattern::Fields`: each entry is
            // resolved left to right against the *scrutinee* (not against the
            // previous member), and a missing/error member is a non-match.
            // Bind writes from an earlier field must not jump to `success_blk`
            // before the remaining fields have been tested, so every field
            // gets its own continuation block and only the last jumps out.
            let handle = wrap_as_obj(value, value_ty, emitter, builder, module);
            let zero = builder.ins().iconst(types::I64, 0);
            for (index, (name, pat)) in fields.iter().enumerate() {
                let member = if let Some(name) = name {
                    // Named field: resolve by the real attribute name, exactly
                    // as the VM's `obj::get_attr(value, name)` does.
                    let m = emit_member_get(handle, name, emitter, builder, module);
                    let err_id = emitter.unrt_obj_is_err.expect("unrt import required for field patterns");
                    let err_ref = module.declare_func_in_func(err_id, builder.func);
                    let err_call = builder.ins().call(err_ref, &[m]);
                    let is_err = builder.inst_results(err_call)[0];
                    let clean = builder.ins().icmp(IntCC::Equal, is_err, zero);
                    let probe_blk = builder.create_block();
                    builder.ins().brif(clean, probe_blk, &[], fail_blk, &[]);
                    builder.switch_to_block(probe_blk);
                    emitter.terminated = false;
                    m
                } else {
                    // Positional field: `unrt_obj_field_at` resolves the i-th
                    // name from `collections::all_names(value)` and reads it.
                    let at_id = emitter.unrt_obj_field_at.expect("unrt import required for field patterns");
                    let at_ref = module.declare_func_in_func(at_id, builder.func);
                    let idx = builder.ins().iconst(types::I64, index as i64);
                    let at_call = builder.ins().call(at_ref, &[handle, idx]);
                    let m = builder.inst_results(at_call)[0];
                    let found = builder.ins().icmp(IntCC::NotEqual, m, zero);
                    let probe_blk = builder.create_block();
                    builder.ins().brif(found, probe_blk, &[], fail_blk, &[]);
                    builder.switch_to_block(probe_blk);
                    emitter.terminated = false;
                    // A present member may still be an error object; the VM
                    // treats that as a non-match too.
                    let err_id = emitter.unrt_obj_is_err.expect("unrt import required for field patterns");
                    let err_ref = module.declare_func_in_func(err_id, builder.func);
                    let err_call = builder.ins().call(err_ref, &[m]);
                    let is_err = builder.inst_results(err_call)[0];
                    let clean = builder.ins().icmp(IntCC::Equal, is_err, zero);
                    let clean_blk = builder.create_block();
                    builder.ins().brif(clean, clean_blk, &[], fail_blk, &[]);
                    builder.switch_to_block(clean_blk);
                    emitter.terminated = false;
                    m
                };
                let next_blk = builder.create_block();
                emit_match_pattern(pat, member, TirTy::Obj, next_blk, fail_blk,
                    emitter, builder, module, f);
                builder.switch_to_block(next_blk);
                emitter.terminated = false;
            }
            builder.ins().jump(success_blk, &[]);
        }
    }
}

fn emit_member_get<M: Module>(value: cranelift_codegen::ir::Value, name: &str,
    emitter: &mut FnEmit<'_>, builder: &mut FunctionBuilder, module: &mut M) -> cranelift_codegen::ir::Value {
    // Pattern matching passes the result on as `TirTy::Obj`, so this site
    // deliberately keeps the boxed u64 surface + `unbox_obj` (D-108 adapter
    // boundary). The hot `TirExpr::MemberGet` path uses the direct `_v128`
    // bridge instead.
    let gv = embed_str_bytes(emitter, module, builder, name.as_bytes());
    let nptr = builder.ins().symbol_value(types::I64, gv);
    let nlen = builder.ins().iconst(types::I64, name.len() as i64);
    let id = emitter.unrt_member_get.expect("unrt import required for classes");
    let r = module.declare_func_in_func(id, builder.func);
    let res = builder.ins().call(r, &[value, nptr, nlen]);
    builder.inst_results(res)[0]
}

fn emit_class_pattern_check<M: Module>(
    name: &str, inner: &TirPattern, value: cranelift_codegen::ir::Value,
    value_ty: TirTy, success_blk: Block, fail_blk: Block,
    emitter: &mut FnEmit<'_>, builder: &mut FunctionBuilder, module: &mut M, f: &TirFn,
) {
    let handle = wrap_as_obj(value, value_ty, emitter, builder, module);
    let gv = embed_str_bytes(emitter, module, builder, name.as_bytes());
    let nptr = builder.ins().symbol_value(types::I64, gv);
    let nlen = builder.ins().iconst(types::I64, name.len() as i64);
    let id = emitter.unrt_obj_type_name.expect("unrt_obj_type_name import required for class patterns");
    let r = module.declare_func_in_func(id, builder.func);
    let res = builder.ins().call(r, &[handle, nptr, nlen]);
    let ok = builder.inst_results(res)[0];
    let zero = builder.ins().iconst(types::I64, 0);
    let is_class = builder.ins().icmp(IntCC::NotEqual, ok, zero);
    let inner_blk = builder.create_block();
    builder.ins().brif(is_class, inner_blk, &[], fail_blk, &[]);
    builder.switch_to_block(inner_blk);
    emitter.terminated = false;
    emit_match_pattern(inner, handle, value_ty, success_blk, fail_blk, emitter, builder, module, f);
}

fn emit_variant_pattern_check<M: Module>(
    enum_name: &str, variant_name: &str, inner: &TirPattern, value: cranelift_codegen::ir::Value,
    value_ty: TirTy, success_blk: Block, fail_blk: Block,
    emitter: &mut FnEmit<'_>, builder: &mut FunctionBuilder, module: &mut M, f: &TirFn,
) {
    let handle = wrap_as_obj(value, value_ty, emitter, builder, module);
    let zero = builder.ins().iconst(types::I64, 0);

    // 1) Exact enum type name — mirrors `obj::type_name(value) == enum_name`
    // in `vm::match_pattern`'s `Pattern::Variant` arm.
    let gv = embed_str_bytes(emitter, module, builder, enum_name.as_bytes());
    let nptr = builder.ins().symbol_value(types::I64, gv);
    let nlen = builder.ins().iconst(types::I64, enum_name.len() as i64);
    let id = emitter.unrt_obj_type_name.expect("unrt_obj_type_name import required for variant patterns");
    let r = module.declare_func_in_func(id, builder.func);
    let res = builder.ins().call(r, &[handle, nptr, nlen]);
    let ok = builder.inst_results(res)[0];
    let is_enum = builder.ins().icmp(IntCC::NotEqual, ok, zero);
    let marker_blk = builder.create_block();
    builder.ins().brif(is_enum, marker_blk, &[], fail_blk, &[]);

    // 2) Variant name — `collections::variant_name` reads the `__un_variant`
    // Str member. Use the existing `unrt_member_get` + `unrt_str_from_bytes` +
    // `unrt_obj_eq` ABI instead of adding a new symbol.
    builder.switch_to_block(marker_blk);
    emitter.terminated = false;
    let marker = emit_member_get(handle, "__un_variant", emitter, builder, module);
    let has_marker = builder.ins().icmp(IntCC::NotEqual, marker, zero);
    let name_blk = builder.create_block();
    builder.ins().brif(has_marker, name_blk, &[], fail_blk, &[]);

    builder.switch_to_block(name_blk);
    emitter.terminated = false;
    let egv = embed_str_bytes(emitter, module, builder, variant_name.as_bytes());
    let eptr = builder.ins().symbol_value(types::I64, egv);
    let elen = builder.ins().iconst(types::I64, variant_name.len() as i64);
    let str_id = emitter.unrt_str_new.expect("unrt_str_from_bytes import required for variant patterns");
    let str_ref = module.declare_func_in_func(str_id, builder.func);
    let expected_res = builder.ins().call(str_ref, &[eptr, elen]);
    let expected = builder.inst_results(expected_res)[0];
    let eq_id = emitter.unrt_obj_eq.expect("unrt_obj_eq import required for variant patterns");
    let eq_ref = module.declare_func_in_func(eq_id, builder.func);
    let eq_res = builder.ins().call(eq_ref, &[marker, expected]);
    let eq = builder.inst_results(eq_res)[0];
    let is_variant = builder.ins().icmp(IntCC::NotEqual, eq, zero);
    let payload_blk = builder.create_block();
    builder.ins().brif(is_variant, payload_blk, &[], fail_blk, &[]);

    // 3) Payload — `collections::variant_value` reads the `value` member
    // (not field 0, which is only positional `Pattern::Fields` lookup).
    builder.switch_to_block(payload_blk);
    emitter.terminated = false;
    let payload = emit_member_get(handle, "value", emitter, builder, module);
    let has_payload = builder.ins().icmp(IntCC::NotEqual, payload, zero);
    let match_blk = builder.create_block();
    builder.ins().brif(has_payload, match_blk, &[], fail_blk, &[]);

    builder.switch_to_block(match_blk);
    emitter.terminated = false;
    emit_match_pattern(inner, payload, TirTy::Obj, success_blk, fail_blk, emitter, builder, module, f);
}

/// Try each alternative of an alias-expanded pattern left to right. Bind slots
/// in type alternatives are empty, so no winner commit is needed here (the arm
/// machinery handles real or-pattern binds before reaching TIR).
fn emit_match_pattern_or<M: Module>(
    alternatives: &[TirPattern],
    index: usize,
    value: cranelift_codegen::ir::Value,
    value_ty: TirTy,
    success_blk: Block,
    fail_blk: Block,
    emitter: &mut FnEmit<'_>,
    builder: &mut FunctionBuilder,
    module: &mut M,
    f: &TirFn,
) {
    if index >= alternatives.len() {
        builder.ins().jump(fail_blk, &[]);
        return;
    }
    let next_blk = builder.create_block();
    emit_match_pattern(
        &alternatives[index], value, value_ty, success_blk, next_blk,
        emitter, builder, module, f,
    );
    builder.switch_to_block(next_blk);
    emitter.terminated = false;
    emit_match_pattern_or(
        alternatives, index + 1, value, value_ty, success_blk, fail_blk,
        emitter, builder, module, f,
    );
}

fn emit_match_arms<M: Module>(
    arms: &[TirMatchArm],
    index: usize,
    merge_blk: Block,
    scrut_value: cranelift_codegen::ir::Value,
    scrut_ty: TirTy,
    span: (usize, usize),
    emitter: &mut FnEmit<'_>,
    builder: &mut FunctionBuilder,
    module: &mut M,
    f: &TirFn,
) {
    if index >= arms.len() {
        // Guards make fallthrough reachable: a false guard lands here after
        // every arm has been tried, so the existing no-match bridge is used.
        emit_no_match_case(span, emitter, builder, module, f);
        return;
    }
    let arm = &arms[index];
    let body_blk = builder.create_block();
    let fail_blk = builder.create_block();
    // A true guard (or no guard) enters the body; a false guard shares the
    // pattern-miss landing pad, matching `compiler.rs::code_match`.
    let guard_blk = arm.guard.as_ref().map(|_| builder.create_block());
    let success_blk = guard_blk.unwrap_or(body_blk);
    // Bind slots are written before a guard reads them, exactly as in
    // `compiler.rs::code_match`.
    emit_match_pattern(
        &arm.pattern, scrut_value, scrut_ty, success_blk, fail_blk,
        emitter, builder, module, f,
    );
    if let (Some(guard_blk), Some(guard)) = (guard_blk, arm.guard.as_ref()) {
        builder.switch_to_block(guard_blk);
        emitter.terminated = false;
        let (cond, _) = emit_expr(guard, emitter, builder, module, f);
        builder.ins().brif(cond, body_blk, &[], fail_blk, &[]);
        builder.seal_block(guard_blk);
    }
    builder.switch_to_block(body_blk);
    emitter.terminated = false;
    let body_terminated = emit_block(&arm.body, emitter, builder, module, f);
    if !body_terminated {
        builder.ins().jump(merge_blk, &[]);
    }
    builder.seal_block(body_blk);

    builder.switch_to_block(fail_blk);
    emit_match_arms(
        arms,
        index + 1,
        merge_blk,
        scrut_value,
        scrut_ty,
        span,
        emitter,
        builder,
        module,
        f,
    );
    builder.seal_block(fail_blk);
}

fn emit_stmt<M: Module>(
    stmt: &TirStmt,
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
    f: &TirFn,
) -> bool {
    match stmt {
        TirStmt::Let(slot, expr) | TirStmt::Set(slot, expr) => {
            let var = emitter.vars[*slot as usize];
            let (value, value_ty) = emit_expr(expr, emitter, builder, module, f);
            let declared = emitter.local_tys[*slot as usize];
            let value = coerce_value(value, value_ty, declared, emitter, builder, module);
            builder.def_var(var, value);
            false
        }
        TirStmt::GlobalSet(index, expr) => {
            let (value, ty) = emit_expr(expr, emitter, builder, module, f);
            let value = wrap_as_obj(value, ty, emitter, builder, module);
            let id = emitter.unrt_global_set.expect("global import required");
            let r = module.declare_func_in_func(id, builder.func);
            let idx = builder.ins().iconst(types::I64, *index as i64);
            let _ = builder.ins().call(r, &[idx, value]);
            false
        }
        TirStmt::If { cond, then_body, else_body } => {
            let (cond_v, _) = emit_expr(cond, emitter, builder, module, f);
            let then_blk = builder.create_block();
            let else_blk = builder.create_block();
            let merge_blk = builder.create_block();
            builder.ins().brif(cond_v, then_blk, &[], else_blk, &[]);

            builder.switch_to_block(then_blk);
            emitter.terminated = false;
            // A TIR defer flush clears its flag before running the body, so
            // an error inside the defer cannot re-run it via the exception
            // drain (the VM's `pop_defer` is destructive too). Catchable
            // errors raised by the body are consumed here: the VM's
            // `end_call` keeps draining and does not let a defer's error
            // escape, while panics keep their own uncatchable route.
            let prev_swallow = emitter.defer_swallow;
            let mut swallow: Option<Block> = None;
            if let TirExpr::Local(slot) = cond {
                if emitter.mode == NativeMode::Obj
                    && else_body.is_empty()
                    && emitter.defer_flushes.iter().any(|(s, _)| s == slot)
                {
                    let zero = builder.ins().iconst(types::I8, 0);
                    builder.def_var(emitter.vars[*slot as usize], zero);
                    let blk = builder.create_block();
                    emitter.defer_swallow = Some((blk, emitter.active_handlers.len(), true));
                    swallow = Some(blk);
                }
            }
            let then_terminated = emit_block(then_body, emitter, builder, module, f);
            emitter.defer_swallow = prev_swallow;
            if !then_terminated {
                builder.ins().jump(merge_blk, &[]);
            }
            builder.seal_block(then_blk);
            if let Some(blk) = swallow {
                // Catchable errors in the defer body rejoin the exit path here.
                builder.switch_to_block(blk);
                builder.ins().jump(merge_blk, &[]);
                builder.seal_block(blk);
            }

            builder.switch_to_block(else_blk);
            emitter.terminated = false;            let else_terminated = emit_block(else_body, emitter, builder, module, f);
            if !else_terminated {
                builder.ins().jump(merge_blk, &[]);
            }
            builder.seal_block(else_blk);

            builder.switch_to_block(merge_blk);
            if then_terminated && else_terminated {
                builder.ins().jump(emitter.bail_blk, &[]);
                builder.seal_block(merge_blk);
                emitter.terminated = true;
                return true;
            }
            emitter.terminated = false;
            builder.seal_block(merge_blk);
            false
        }
        TirStmt::Match { scrutinee, arms, result, result_ty, span } => {
            let _ = (result, result_ty); // arm bodies assign through TIR `Set`s
            let merge_blk = builder.create_block();
            let scrut_var = emitter.vars[*scrutinee as usize];
            let scrut_ty = emitter.local_tys[*scrutinee as usize];
            let scrut_value = builder.use_var(scrut_var);
            emit_match_arms(
                arms, 0, merge_blk, scrut_value, scrut_ty, *span,
                emitter, builder, module, f,
            );
            builder.switch_to_block(merge_blk);
            emitter.terminated = false;
            builder.seal_block(merge_blk);
            false
        }
        TirStmt::While { cond, body } => {
            let header = builder.create_block();
            let body_blk = builder.create_block();
            let exit_blk = builder.create_block();
            emitter.loop_breaks.push(exit_blk);
            emitter.loop_skips.push(header);
            builder.ins().jump(header, &[]);
            builder.switch_to_block(header);
            let (cond_v, _) = emit_expr(cond, emitter, builder, module, f);
            builder.ins().brif(cond_v, body_blk, &[], exit_blk, &[]);
            builder.switch_to_block(body_blk);
            emitter.terminated = false;            for s in body {
                if emitter.terminated {
                    break;
                }
                emit_stmt(s, emitter, builder, module, f);
            }
            if !emitter.terminated {
                builder.ins().jump(header, &[]);
            }
            builder.seal_block(body_blk);
            builder.seal_block(header);
            emitter.loop_breaks.pop();
            emitter.loop_skips.pop();
            emitter.terminated = false;
            builder.switch_to_block(exit_blk);
            builder.seal_block(exit_blk);
            false
        }
        TirStmt::ForRange { var, start, end, step, body } => {
            let start_v = emit_expr(start, emitter, builder, module, f).0;
            let end_v = emit_expr(end, emitter, builder, module, f).0;
            let step_v = emit_expr(step, emitter, builder, module, f).0;
            let step_sign = const_int_sign(step);
            let var_var = emitter.vars[*var as usize];
            builder.def_var(var_var, start_v);
            let header = builder.create_block();
            let body_blk = builder.create_block();
            let skip_blk = builder.create_block();
            let exit_blk = builder.create_block();
            emitter.loop_breaks.push(exit_blk);
            emitter.loop_skips.push(skip_blk);
            builder.ins().jump(header, &[]);
            builder.switch_to_block(header);
            let var_i = builder.use_var(var_var);
            let continue_ = if step_sign > 0 {
                builder.ins().icmp(IntCC::SignedLessThan, var_i, end_v)
            } else {
                builder.ins().icmp(IntCC::SignedGreaterThan, var_i, end_v)
            };
            builder.ins().brif(continue_, body_blk, &[], exit_blk, &[]);
            builder.switch_to_block(body_blk);
            emitter.terminated = false;            for s in body {
                if emitter.terminated {
                    break;
                }
                emit_stmt(s, emitter, builder, module, f);
            }
            if !emitter.terminated {
                builder.ins().jump(skip_blk, &[]);
            }
            builder.seal_block(body_blk);
            builder.switch_to_block(skip_blk);
            let var_i2 = builder.use_var(var_var);
            let next = builder.ins().iadd(var_i2, step_v);
            builder.def_var(var_var, next);
            builder.ins().jump(header, &[]);
            builder.seal_block(skip_blk);
            builder.seal_block(header);
            emitter.loop_breaks.pop();
            emitter.loop_skips.pop();
            emitter.terminated = false;
            builder.switch_to_block(exit_blk);
            builder.seal_block(exit_blk);
            false
        }
        TirStmt::ForEach { var, collection, body } => {
            let (col_v, col_ty) = emit_expr(collection, emitter, builder, module, f);
            let var_var = emitter.vars[*var as usize];
            let elem_ty = emitter.local_tys[*var as usize];
            let idx_var = builder.declare_var(types::I64);
            let zero = builder.ins().iconst(types::I64, 0);
            builder.def_var(idx_var, zero);
            // Tuples are tag-14 handles, so they are read with the existing
            // sequence-pattern probes. Lists ??including the snapshot returned
            // by `dict.keys()` / `dict.values()` ??keep the list ABI. No new
            // extern symbol is introduced by this path.
            let tuple_iter = matches!(col_ty, TirTy::TupleGen(_));
            let len_id = if tuple_iter {
                emitter.unrt_match_seq_len.expect("unrt import required for tuple iteration")
            } else {
                emitter.unrt_list_len.expect("unrt import required for lists")
            };
            let get_id = if tuple_iter {
                emitter.unrt_match_seq_get.expect("unrt import required for tuple iteration")
            } else if col_ty == TirTy::ListInt {
                emitter.unrt_list_get_int.expect("unrt int-list import required")
            } else {
                emitter.unrt_list_get.expect("unrt import required for lists")
            };
            // Direct list reads use the Value128 bridge and take the payload
            // lane directly (no `unbox_obj`): the tag comes from the TIR type.
            let word_get_id = if !tuple_iter && col_ty != TirTy::ListInt {
                Some(emitter.unrt_list_get_v128.expect("unrt direct list get import required"))
            } else {
                None
            };
            // The trip count only needs one FFI call when the body cannot pop
            // elements from a list. Otherwise keep the per-iteration reload.
            let hoist_len = body_preserves_list_len(body);
            let hoisted_len = if hoist_len {
                let len_ref = module.declare_func_in_func(len_id, builder.func);
                let len_res = builder.ins().call(len_ref, &[col_v]);
                Some(builder.inst_results(len_res)[0])
            } else {
                None
            };
            let header = builder.create_block();
            let body_blk = builder.create_block();
            let exit_blk = builder.create_block();
            emitter.loop_breaks.push(exit_blk);
            builder.ins().jump(header, &[]);
            builder.switch_to_block(header);
            let idx = builder.use_var(idx_var);
            let len_v = match hoisted_len {
                Some(v) => v,
                None => {
                    let len_ref = module.declare_func_in_func(len_id, builder.func);
                    let len_res = builder.ins().call(len_ref, &[col_v]);
                    builder.inst_results(len_res)[0]
                }
            };
            let cont = builder.ins().icmp(IntCC::SignedLessThan, idx, len_v);
            builder.ins().brif(cont, body_blk, &[], exit_blk, &[]);
            builder.switch_to_block(body_blk);
            let idx2 = builder.use_var(idx_var);
            let elem_val = match word_get_id {
                Some(wid) => {
                    let get_ref = module.declare_func_in_func(wid, builder.func);
                    call_v128_value(get_ref, &[col_v, idx2], &elem_ty, builder, module)
                }
                None => {
                    let get_ref = module.declare_func_in_func(get_id, builder.func);
                    let elem_res = builder.ins().call(get_ref, &[col_v, idx2]);
                    let elem_raw = builder.inst_results(elem_res)[0];
                    if col_ty == TirTy::ListInt {
                        elem_raw
                    } else {
                        unbox_obj(elem_raw, elem_ty, emitter, builder, module)
                    }
                }
            };
            builder.def_var(var_var, elem_val);
            emitter.terminated = false;
            for s in body {
                if emitter.terminated {
                    break;
                }
                emit_stmt(s, emitter, builder, module, f);
            }
            if !emitter.terminated {
                let i = builder.use_var(idx_var);
                let next = builder.ins().iadd_imm_s(i, 1);
                builder.def_var(idx_var, next);
                builder.ins().jump(header, &[]);
            }
            builder.seal_block(body_blk);
            builder.switch_to_block(exit_blk);
            emitter.loop_breaks.pop();
            emitter.loop_skips.pop();
            emitter.terminated = false;
            builder.seal_block(exit_blk);
            builder.seal_block(header);
            false
        }
        TirStmt::Return(Some(expr)) => {
            let (value, value_ty) = emit_expr(expr, emitter, builder, module, f);
            let expected = f.ret.unwrap_or(TirTy::Bool);
            let value = coerce_value(value, value_ty, expected, emitter, builder, module);
            emit_internal_return(
                f,
                builder,
                module,
                emitter.fid_exit,
                emitter.acquired,
                Some(value),
                false,
                emitter.mode,
                emitter.propagate_error,
                None,
            );
            emitter.terminated = true;
            true
        }
        TirStmt::Return(None) => {
            emit_internal_return(
                f,
                builder,
                module,
                emitter.fid_exit,
                emitter.acquired,
                None,
                false,
                emitter.mode,
                emitter.propagate_error,
                None,
            );
            emitter.terminated = true;
            true
        }
        TirStmt::Break => {
            match emitter.loop_breaks.last().copied() {
                Some(exit_blk) => {
                    builder.ins().jump(exit_blk, &[]);
                }
                None => {
                    builder.ins().jump(emitter.bail_blk, &[]);
                }
            }
            emitter.terminated = true;
            true
        }
        TirStmt::Skip => {
            match emitter.loop_skips.last().copied() {
                Some(skip_blk) => {
                    builder.ins().jump(skip_blk, &[]);
                }
                None => {
                    builder.ins().jump(emitter.bail_blk, &[]);
                }
            }
            emitter.terminated = true;
            true
        }
        TirStmt::ExprStmt(expr) => {
            let _ = emit_expr(expr, emitter, builder, module, f);
            false
        }
        TirStmt::NativeCall { module: module_name, member, args } => {
            let id = emitter
                .unrt_call_native
                .expect("unrt import required for native calls");
            let mod_gv = embed_str_bytes(emitter, module, builder, module_name.as_bytes());
            let member_gv = embed_str_bytes(emitter, module, builder, member.as_bytes());
            let arg_count = args.len();
            let slot_data = cranelift_codegen::ir::StackSlotData::new(
                cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                8 * arg_count as u32,
                8,
            );
            let slot = builder.create_sized_stack_slot(slot_data);
            for (i, arg) in args.iter().enumerate() {
                let (v, vty) = emit_expr(arg, emitter, builder, module, f);
                let wrapped = match vty {
                    TirTy::Bytes | TirTy::Str => v,
                    TirTy::ListInt | TirTy::ListFloat | TirTy::ListClass(_) | TirTy::DictStrInt | TirTy::DictStrFloat | TirTy::DictIntInt | TirTy::Class(_) | TirTy::ErrorObj | TirTy::Lambda(_) | TirTy::ListLambda | TirTy::Obj | TirTy::ListGen(_) | TirTy::DictGen(_, _) | TirTy::SetGen(_) | TirTy::TupleGen(_) => v,
                    TirTy::Int => {
                        let id = emitter.unrt_obj_int_v128.expect("unrt import required for native calls");
                        let int_ref = module.declare_func_in_func(id, builder.func);
                        let tag = builder.ins().iconst(types::I64, V128_TAG_INT);
                        let res = builder.ins().call(int_ref, &[tag, v]);
                        builder.inst_results(res)[0]
                    }
                    TirTy::Bool => {
                        let id = emitter.unrt_obj_bool.expect("unrt import required for native calls");
                        let bool_ref = module.declare_func_in_func(id, builder.func);
                        let res = builder.ins().call(bool_ref, &[v]);
                        builder.inst_results(res)[0]
                    }
                    TirTy::Float => {
                        let id = emitter.unrt_obj_float_v128.expect("unrt import required for native calls");
                        let float_ref = module.declare_func_in_func(id, builder.func);
                        let bits = builder.ins().bitcast(types::I64, MemFlagsData::new(), v);
                        let tag = builder.ins().iconst(types::I64, V128_TAG_FLOAT);
                        let res = builder.ins().call(float_ref, &[tag, bits]);
                        builder.inst_results(res)[0]
                    }
                };
                let addr = builder.ins().stack_addr(types::I64, slot, 8 * i as i32);
                builder.ins().store(cranelift_codegen::ir::MemFlagsData::new(), wrapped, addr, 0);
            }
            let sp = builder.ins().stack_addr(types::I64, slot, 0);
            let mod_ptr = builder.ins().symbol_value(types::I64, mod_gv);
            let mod_len = builder.ins().iconst(types::I64, module_name.as_bytes().len() as i64);
            let member_ptr = builder.ins().symbol_value(types::I64, member_gv);
            let member_len = builder.ins().iconst(types::I64, member.as_bytes().len() as i64);
            let argc = builder.ins().iconst(types::I64, arg_count as i64);
            let call_ref = module.declare_func_in_func(id, builder.func);
            let _ = builder.ins().call(call_ref, &[mod_ptr, mod_len, member_ptr, member_len, sp, argc]);
            false
        }
        TirStmt::ListSet { list, index, value } => {
            let (list_v, lty) = emit_expr(list, emitter, builder, module, f);
            let (idx_v, ity) = emit_expr(index, emitter, builder, module, f);
            if ity != TirTy::Int {
                panic!("list index must be int");
            }
            let (v_v, v_ty) = emit_expr(value, emitter, builder, module, f);
            // For `list[int]` with an i64 value the fused NRT ABI takes the raw
            // value, skipping the per-write boxing FFI. The result contract is
            // unchanged (returns `list` on success), so the existing
            // self-return gate still preserves errors, catch and traceback.
            let raw = if lty == TirTy::ListInt && v_ty == TirTy::Int {
                // The fused `unrt_list_set_int` bridge already takes a raw i64
                // and needs no boxing; keep its single-word surface.
                let id = emitter.unrt_list_set_int.expect("unrt int-list import required");
                let set_ref = module.declare_func_in_func(id, builder.func);
                let res = builder.ins().call(set_ref, &[list_v, idx_v, v_v]);
                builder.inst_results(res)[0]
            } else {
                // Direct call: pass the value as a (tag, payload) word and take
                // the payload lane back — no boxing FFI, no `unbox_obj`.
                let id = emitter.unrt_list_set_v128.expect("unrt direct list set import required");
                let set_ref = module.declare_func_in_func(id, builder.func);
                let [tag, payload] = ssa_to_word(v_v, &v_ty, builder);
                call_v128_value(set_ref, &[list_v, idx_v, tag, payload], &TirTy::Obj, builder, module)
            };
            // NRT returns `list` on success; only an out-of-range write yields
            // a different (error) handle, so no FFI tag checks are needed.
            emit_self_return_gate(emitter, builder, module, raw, list_v);
            false
        }
        TirStmt::ListAdd { receiver, arg } => {
            let (list_v, _) = emit_expr(receiver, emitter, builder, module, f);
            let (arg_v, arg_ty) = emit_expr(arg, emitter, builder, module, f);
            let id = emitter.unrt_list_push_v128.expect("unrt direct list push import required");
            let push_ref = module.declare_func_in_func(id, builder.func);
            let [tag, payload] = ssa_to_word(arg_v, &arg_ty, builder);
            let _ = call_v128_parts(push_ref, &[list_v, tag, payload], builder, module);
            false
        }
        TirStmt::ListInsert { receiver, arg, index } => {
            let (list_v, _) = emit_expr(receiver, emitter, builder, module, f);
            let (arg_v, arg_ty) = emit_expr(arg, emitter, builder, module, f);
            let (idx_v, ity) = emit_expr(index, emitter, builder, module, f);
            if ity != TirTy::Int {
                panic!("list insert index must be int");
            }
            let id = emitter.unrt_list_insert_v128.expect("unrt direct list insert import required");
            let insert_ref = module.declare_func_in_func(id, builder.func);
            let [tag, payload] = ssa_to_word(arg_v, &arg_ty, builder);
            let _ = call_v128_parts(insert_ref, &[list_v, tag, payload, idx_v], builder, module);
            false
        }
        TirStmt::ListReverse { receiver } => {
            let (list_v, _) = emit_expr(receiver, emitter, builder, module, f);
            let id = emitter.unrt_list_reverse.expect("unrt import required for list.reverse");
            let reverse_ref = module.declare_func_in_func(id, builder.func);
            let _ = builder.ins().call(reverse_ref, &[list_v]);
            false
        }
        TirStmt::ListSort { receiver } => {
            let (list_v, _) = emit_expr(receiver, emitter, builder, module, f);
            let id = emitter.unrt_list_sort.expect("unrt import required for list.sort");
            let sort_ref = module.declare_func_in_func(id, builder.func);
            let _ = builder.ins().call(sort_ref, &[list_v]);
            false
        }
        TirStmt::ListClear { receiver } => {
            let (list_v, _) = emit_expr(receiver, emitter, builder, module, f);
            // `unrt_list_pop` always succeeds while `len > 0`, so the loop
            // needs no error gate: the VM's `list.clear()` never raises.
            let len_id = emitter.unrt_list_len.expect("unrt list-len import required");
            let len_ref = module.declare_func_in_func(len_id, builder.func);
            let pop_id = emitter.unrt_list_pop_v128.expect("unrt direct list pop import required");
            let pop_ref = module.declare_func_in_func(pop_id, builder.func);
            let loop_blk = builder.create_block();
            let body_blk = builder.create_block();
            let done_blk = builder.create_block();
            builder.ins().jump(loop_blk, &[]);
            builder.switch_to_block(loop_blk);
            let len_res = builder.ins().call(len_ref, &[list_v]);
            let len = builder.inst_results(len_res)[0];
            let zero = builder.ins().iconst(types::I64, 0);
            let more = builder.ins().icmp(IntCC::SignedGreaterThan, len, zero);
            builder.ins().brif(more, body_blk, &[], done_blk, &[]);
            builder.switch_to_block(body_blk);
            let _ = call_v128_parts(pop_ref, &[list_v], builder, module);
            builder.ins().jump(loop_blk, &[]);
            builder.seal_block(body_blk);
            builder.seal_block(loop_blk);
            builder.switch_to_block(done_blk);
            builder.seal_block(done_blk);
            false
        }
        TirStmt::DictClear { receiver } => {
            let (dict_v, _) = emit_expr(receiver, emitter, builder, module, f);
            let id = emitter.unrt_dict_clear.expect("unrt import required for dict.clear");
            let clear_ref = module.declare_func_in_func(id, builder.func);
            let res = builder.ins().call(clear_ref, &[dict_v]);
            let raw = builder.inst_results(res)[0];
            emit_self_return_gate(emitter, builder, module, raw, dict_v);
            false
        }
        TirStmt::SetSlice { list, value, start, end, step } => {
            let (list_v, _) = emit_expr(list, emitter, builder, module, f);
            let (value_v, value_ty) = emit_expr(value, emitter, builder, module, f);
            let value_v = wrap_as_obj(value_v, value_ty, emitter, builder, module);
            let args = [
                list_v,
                value_v,
                emit_slice_bound(start.as_ref(), emitter, builder, module, f),
                emit_slice_bound(end.as_ref(), emitter, builder, module, f),
                emit_slice_bound(step.as_ref(), emitter, builder, module, f),
            ];
            let _ = emit_native_dispatch("list", "set_slice", &args, emitter, builder, module, f);
            false
        }
        TirStmt::MemberSet { receiver, member, value } => {
            let (recv, recv_ty) = emit_expr(receiver, emitter, builder, module, f);
            let (v, v_ty) = emit_expr(value, emitter, builder, module, f);
            let token = static_field_index(emitter, recv_ty, member.as_ref()).map(fast_field_name);
            let name: &[u8] = token.as_ref().map(|t| t.as_slice()).unwrap_or(member.as_bytes());
            let gv = embed_str_bytes(emitter, module, builder, name);
            let nptr = builder.ins().symbol_value(types::I64, gv);
            let nlen = builder.ins().iconst(types::I64, name.len() as i64);
            let id = emitter.unrt_member_set_v128.expect("unrt direct member set import required");
            let set_ref = module.declare_func_in_func(id, builder.func);
            let [vtag, vpayload] = ssa_to_word(v, &v_ty, builder);
            let obj = call_v128_value(
                set_ref, &[recv, nptr, nlen, vtag, vpayload], &TirTy::Obj, builder, module,
            );
            // NRT returns the receiver on success; a mismatch is the only
            // possible failure (unknown field / bad receiver).
            emit_self_return_gate(emitter, builder, module, obj, recv);
            false
        }
        TirStmt::Throw(expr) => {
            let prev = emitter.current_span;
            if let TirExpr::Located { span, inner } = expr {
                emitter.current_span = Some(*span);
                let (value, ty) = emit_expr(inner, emitter, builder, module, f);
                let obj = wrap_as_obj(value, ty, emitter, builder, module);
                emit_call_frame(emitter, builder, module, f);
                emit_set_error_site(emitter, builder, module);
                emitter.current_span = prev;
                let wid = emitter.unrt_write_error.expect("unrt import required");
                let wref = module.declare_func_in_func(wid, builder.func);
                let _ = builder.ins().call(wref, &[obj]);
                emit_error_dispatch(emitter, builder, module);
                emitter.terminated = true;
                return true;
            }
            let (value, ty) = emit_expr(expr, emitter, builder, module, f);
            let obj = wrap_as_obj(value, ty, emitter, builder, module);
            emit_call_frame(emitter, builder, module, f);
            emit_set_error_site(emitter, builder, module);
            let wid = emitter.unrt_write_error.expect("unrt import required");
            let wref = module.declare_func_in_func(wid, builder.func);
            let _ = builder.ins().call(wref, &[obj]);
            emit_error_dispatch(emitter, builder, module);
            emitter.terminated = true;
            true
        }
        TirStmt::Try { body, var, catch_body, finally_body } => {
            let success_blk = builder.create_block();
            let handler_blk = builder.create_block();
            let merge_blk = builder.create_block();
            emitter.active_handlers.push(handler_blk);
            emitter.terminated = false;
            let body_terminated = emit_block(body, emitter, builder, module, f);
            emitter.active_handlers.pop();
            if !body_terminated {
                builder.ins().jump(success_blk, &[]);
            }
            builder.switch_to_block(handler_blk);
            emitter.terminated = false;
            if let Some(slot) = var {
                let tid = emitter.unrt_take_error.expect("unrt import required");
                let snap_ref = module.declare_func_in_func(tid, builder.func);
                let res = builder.ins().call(snap_ref, &[]);
                let raw = builder.inst_results(res)[0];
                let var_var = emitter.vars[*slot as usize];
                builder.def_var(var_var, raw);
            } else {
                let tid = emitter.unrt_take_error.expect("unrt import required");
                let snap_ref = module.declare_func_in_func(tid, builder.func);
                let _ = builder.ins().call(snap_ref, &[]);
            }
            let catch_terminated = emit_block(catch_body, emitter, builder, module, f);
            if !catch_terminated {
                builder.ins().jump(success_blk, &[]);
            }
            builder.seal_block(handler_blk);
            builder.switch_to_block(success_blk);
            emitter.terminated = false;
            builder.seal_block(success_blk);
            if let Some(finally_body) = finally_body {
                let fin_terminated = emit_block(finally_body, emitter, builder, module, f);
                if fin_terminated {
                    emitter.terminated = true;
                    return true;
                }
                builder.ins().jump(merge_blk, &[]);
            } else {
                builder.ins().jump(merge_blk, &[]);
            }
            builder.switch_to_block(merge_blk);
            emitter.terminated = false;
            builder.seal_block(merge_blk);
            false
        }
        TirStmt::DictSet { dict, key, value } => {
            let (dict_v, dtype) = emit_expr(dict, emitter, builder, module, f);
            let (key_v, kty) = emit_expr(key, emitter, builder, module, f);
            if kty != TirTy::Str && kty != TirTy::Int {
                panic!("dict key must be str or int");
            }
            let (v_v, v_ty) = emit_expr(value, emitter, builder, module, f);
            if dtype == TirTy::DictIntInt && kty == TirTy::Int && v_ty == TirTy::Int {
                // The fused `unrt_dict_set_int` ABI always returns the dict
                // handle (it never produces an error object), so the two FFI
                // tag checks in `emit_error_gate` would be dead code here.
                let id = emitter.unrt_dict_set_int.expect("unrt int-dict import required");
                let f_ref = module.declare_func_in_func(id, builder.func);
                let _ = builder.ins().call(f_ref, &[dict_v, key_v, v_v]);
                return false;
            }
            let set_id = emitter.unrt_dict_set_v128.expect("unrt direct dict set import required");
            let set_ref = module.declare_func_in_func(set_id, builder.func);
            let [ktag, kpayload] = ssa_to_word(key_v, &kty, builder);
            let [vtag, vpayload] = ssa_to_word(v_v, &v_ty, builder);
            let raw = call_v128_value(
                set_ref, &[dict_v, ktag, kpayload, vtag, vpayload], &TirTy::Obj, builder, module,
            );
            // NRT returns the dict handle on success.
            emit_self_return_gate(emitter, builder, module, raw, dict_v);
            false
        }
    }
}

/// True when evaluating `e` cannot remove elements from a list. Used to decide
/// whether a `for x in list` bound can be computed once instead of every
/// iteration (the standalone NRT keeps a live list, so a `ListPop` in the body
/// could otherwise change the trip count).
fn expr_preserves_list_len(e: &TirExpr) -> bool {
    match e {
        TirExpr::ListPop(_) | TirExpr::ListPopAt(_, _) => false,
        TirExpr::Int(_) | TirExpr::Float(_) | TirExpr::Bool(_) | TirExpr::Str(_)
        | TirExpr::Local(_) | TirExpr::NoneValue | TirExpr::GlobalGet(_) => true,
        TirExpr::Promote(x) | TirExpr::BoxObj(x) | TirExpr::CastInt(x) | TirExpr::CastFloat(x)
        | TirExpr::Un(_, x) | TirExpr::Len(x) | TirExpr::MemberGet { receiver: x, .. }
        | TirExpr::DictKeys(x) | TirExpr::DictValues(x)
        | TirExpr::Located { inner: x, .. } => expr_preserves_list_len(x),
        TirExpr::ListContains(a, b) | TirExpr::ListIndexOf(a, b) => {
            expr_preserves_list_len(a) && expr_preserves_list_len(b)
        }
        // `list.remove` shrinks its receiver.
        TirExpr::ListRemove(..) => false,
        TirExpr::Select { cond, then_expr, else_expr } => {
            expr_preserves_list_len(cond)
                && expr_preserves_list_len(then_expr)
                && expr_preserves_list_len(else_expr)
        }
        TirExpr::Bin(_, a, b) | TirExpr::Cmp(_, a, b) | TirExpr::DictGet(a, b)
        | TirExpr::ListGet(a, b) => expr_preserves_list_len(a) && expr_preserves_list_len(b),
        TirExpr::List(items) => items.iter().all(expr_preserves_list_len),
        TirExpr::Dict(pairs) => pairs.iter().all(|(k, v)| {
            expr_preserves_list_len(k) && expr_preserves_list_len(v)
        }),
        TirExpr::ListRepeat { value, len, .. } => {
            expr_preserves_list_len(value) && expr_preserves_list_len(len)
        }
        TirExpr::Slice { list, start, end, step } => {
            expr_preserves_list_len(list)
                && start.as_ref().is_none_or(|e| expr_preserves_list_len(e))
                && end.as_ref().is_none_or(|e| expr_preserves_list_len(e))
                && step.as_ref().is_none_or(|e| expr_preserves_list_len(e))
        }
        TirExpr::EmptyCollection { .. } => true,
        // A call may mutate any list reachable from its arguments (or a
        // captured/global one), so never assume it preserves list length.
        TirExpr::NativeCallExpr { .. } | TirExpr::ClassNew { .. }
        | TirExpr::Math(..) | TirExpr::Call(..)
        | TirExpr::CallObj { .. } | TirExpr::Await { .. } | TirExpr::MethodCall { .. } => false,
        TirExpr::MakeClosure { .. } => true,
    }
}

/// True when none of the statements in `body` can change a list's length.
fn body_preserves_list_len(body: &[TirStmt]) -> bool {
    body.iter().all(|s| match s {
        // The only statements that grow or shrink a list.
        // Slice assignment can splice and change length.
        TirStmt::ListAdd { .. } | TirStmt::ListInsert { .. } | TirStmt::ListClear { .. }
        | TirStmt::SetSlice { .. } => false,
        TirStmt::Let(_, e) | TirStmt::Set(_, e) | TirStmt::ExprStmt(e) | TirStmt::Throw(e)
        | TirStmt::Return(Some(e)) => expr_preserves_list_len(e),
        // Indexed writes, member writes and reordering keep the length intact.
        TirStmt::Return(None) | TirStmt::Break | TirStmt::Skip | TirStmt::ListSet { .. }
        | TirStmt::DictSet { .. } | TirStmt::DictClear { .. } | TirStmt::MemberSet { .. }
        | TirStmt::GlobalSet(_, _) | TirStmt::ListReverse { .. } | TirStmt::ListSort { .. } => true,
        TirStmt::If { cond, then_body, else_body } => {
            expr_preserves_list_len(cond)
                && body_preserves_list_len(then_body)
                && body_preserves_list_len(else_body)
        }
        TirStmt::While { cond, body } => {
            expr_preserves_list_len(cond) && body_preserves_list_len(body)
        }
        TirStmt::ForRange { start, end, step, body, .. } => {
            expr_preserves_list_len(start)
                && expr_preserves_list_len(end)
                && expr_preserves_list_len(step)
                && body_preserves_list_len(body)
        }
        TirStmt::ForEach { collection, body, .. } => {
            expr_preserves_list_len(collection) && body_preserves_list_len(body)
        }
        TirStmt::NativeCall { args, .. } => args.iter().all(expr_preserves_list_len),
        TirStmt::Try { body, catch_body, finally_body, .. } => {
            body_preserves_list_len(body)
                && body_preserves_list_len(catch_body)
                && finally_body.as_ref().map_or(true, |b| body_preserves_list_len(b))
        }
        TirStmt::Match { arms, .. } => arms
            .iter()
            .all(|arm| arm.guard.as_ref().map_or(true, expr_preserves_list_len)
                && body_preserves_list_len(&arm.body)),
    })
}

fn const_int_sign(step: &TirExpr) -> i64 {
    match step {
        TirExpr::Int(v) => {
            if *v > 0 {
                1
            } else if *v < 0 {
                -1
            } else {
                0
            }
        }
        _ => 1,
    }
}

/// Static element type of a list TIR type — the type half of
/// `list_elem_unbox`, reused by direct `_v128` reads whose payload lane is
/// already the local SSA representation.
fn list_elem_ty(list_ty: &TirTy) -> TirTy {
    match list_ty {
        TirTy::ListInt => TirTy::Int,
        TirTy::ListFloat => TirTy::Float,
        TirTy::ListClass(id) => TirTy::Class(*id),
        TirTy::ListLambda => TirTy::Lambda(u32::MAX),
        TirTy::ListGen(elem) => tir_of_elem(elem.clone()),
        _ => panic!("list method requires a list"),
    }
}

fn list_elem_unbox<M: Module>(
    list_ty: TirTy,
    emitter: &FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
    raw: cranelift_codegen::ir::Value,
) -> (cranelift_codegen::ir::Value, TirTy) {
    match list_ty {
        TirTy::ListInt => {
            let id = emitter.unrt_int_from_obj.expect("unrt import required for list element");
            let ub_ref = module.declare_func_in_func(id, builder.func);
            let res = builder.ins().call(ub_ref, &[raw]);
            (builder.inst_results(res)[0], TirTy::Int)
        }
        TirTy::ListFloat => {
            let id = emitter.unrt_float_from_obj.expect("unrt import required for list element");
            let ub_ref = module.declare_func_in_func(id, builder.func);
            let res = builder.ins().call(ub_ref, &[raw]);
            (builder.inst_results(res)[0], TirTy::Float)
        }
        TirTy::ListClass(id) => (raw, TirTy::Class(id)),
        TirTy::ListLambda => (raw, TirTy::Lambda(u32::MAX)),
        TirTy::ListGen(elem) => {
            let ty = tir_of_elem(elem);
            (unbox_obj(raw, ty, emitter, builder, module), ty)
        }
        _ => panic!("list method requires a list"),
    }
}

/// Record a trace frame named after the current function at
/// `emitter.current_span`. Used where the VM pushes a call frame but the TIR
/// lowering has no `NativeCallExpr` to do it: raise sites (`throw(...)` is
/// lowered to `TirStmt::Throw`) and indirect class-method calls. The frame
/// stays on the NRT stack on the propagate path so `unrt_dump_uncaught` sees
/// it; on the caught path the handler's `unrt_take_error` clears the whole
/// trace (W-2026-11-26-TRACEFRAMES).
fn emit_call_frame<M: Module>(
    emitter: &mut FnEmit<'_>,
    builder: &mut FunctionBuilder,
    module: &mut M,
    f: &TirFn,
) {
    if emitter.mode != NativeMode::Obj || !emitter.needs_frame {
        return;
    }
    let Some(push) = emitter.nrt_push_frame else {
        return;
    };
    let gv = embed_str_bytes(emitter, module, builder, f.name.as_bytes());
    let np = builder.ins().symbol_value(types::I64, gv);
    let nl = builder.ins().iconst(types::I64, f.name.as_bytes().len() as i64);
    let (start, len) = emitter.current_span.unwrap_or((0, 0));
    let s = builder.ins().iconst(types::I64, start as i64);
    let l = builder.ins().iconst(types::I64, len as i64);
    let push_ref = module.declare_func_in_func(push, builder.func);
    let _ = builder.ins().call(push_ref, &[np, nl, s, l]);
}

fn emit_set_error_site<M: Module>(
    emitter: &FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
) {
    if let Some(id) = emitter.nrt_set_error_site {
        let (start, len) = emitter.current_span.unwrap_or((0, 0));
        let s = builder.ins().iconst(types::I64, start as i64);
        let l = builder.ins().iconst(types::I64, len as i64);
        let r = module.declare_func_in_func(id, builder.func);
        let _ = builder.ins().call(r, &[s, l]);
    }
}

/// Shared error dispatch for every *catchable* failure site.
///
/// A catchable error raised while emitting a defer body is swallowed: the VM's
/// `end_call` turns a defer's `Flow::Propagate` into the call's result and
/// continues the LIFO drain, so the error never reaches a caller handler or the
/// uncaught dump. Panics are intentionally excluded ??they keep jumping to
/// `defer_drain_blk` at their own sites (D-092/D-093). A `try` introduced
/// *inside* the defer body is still honored: it has pushed a handler above the
/// depth recorded when the body started.
fn emit_error_dispatch<M: Module>(
    emitter: &FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
) {
    if let Some((swallow_blk, handler_depth, clear_error)) = emitter.defer_swallow {
        if emitter.active_handlers.len() <= handler_depth {
            if clear_error {
                // No outer error is in flight: drop the swallowed error and
                // the source site/frames recorded for it, so a later uncaught
                // error cannot inherit them. `unrt_take_error` is the existing
                // NRT bridge (no new ABI symbol).
                let tid = emitter.unrt_take_error.expect("unrt import required");
                let r = module.declare_func_in_func(tid, builder.func);
                let _ = builder.ins().call(r, &[]);
            }
            // On an exception drain the pending slot already holds the error
            // that is being propagated; leave it untouched so the caller's
            // handler (or the final dump) still observes it.
            builder.ins().jump(swallow_blk, &[]);
            return;
        }
    }
    match emitter.active_handlers.last().copied() {
        Some(handler) => builder.ins().jump(handler, &[]),
        None => builder.ins().jump(emitter.error_route_blk, &[]),
    };
}

/// Fast error gate for NRT calls whose success contract is "return the input
/// handle unchanged". `unrt_list_set`, `unrt_dict_set` and `unrt_member_set`
/// all return their first argument on success and a freshly allocated error
/// object (tag 5) on failure; they never produce a panic (tag 10). Comparing
/// the result pointer against the input therefore detects every possible
/// failure with a single integer compare, replacing the two FFI tag checks in
/// `emit_error_gate`. The error path (source span, message, traceback, catch
/// dispatch) is byte-for-byte the same as the generic gate.
fn emit_self_return_gate<M: Module>(
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
    result: cranelift_codegen::ir::Value,
    expected: cranelift_codegen::ir::Value,
) {
    let ok = builder.ins().icmp(IntCC::Equal, result, expected);
    let ok_blk = builder.create_block();
    let err_blk = builder.create_block();
    builder.ins().brif(ok, ok_blk, &[], err_blk, &[]);
    builder.seal_block(ok_blk);
    builder.switch_to_block(err_blk);
    emit_set_error_site(emitter, builder, module);
    let wid = emitter.unrt_write_error.expect("unrt import required");
    let wref = module.declare_func_in_func(wid, builder.func);
    let _ = builder.ins().call(wref, &[result]);
    emit_error_dispatch(emitter, builder, module);
    builder.seal_block(err_blk);
    builder.switch_to_block(ok_blk);
}

/// Error gate for NRT calls whose contract only ever yields a regular error
/// (tag 5) on failure, never a panic (tag 10). Skips the `unrt_obj_is_panic`
/// FFI while keeping the exact same error path (span, message, traceback).
fn emit_error_gate_regular<M: Module>(
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
    obj: cranelift_codegen::ir::Value,
) {
    let is_err_id = match emitter.unrt_obj_is_err {
        Some(id) => id,
        None => return,
    };
    let is_err_ref = module.declare_func_in_func(is_err_id, builder.func);
    let res = builder.ins().call(is_err_ref, &[obj]);
    let raw = builder.inst_results(res)[0];
    let is_err = builder.ins().ireduce(types::I8, raw);
    let err_blk = builder.create_block();
    let ok_blk = builder.create_block();
    builder.ins().brif(is_err, err_blk, &[], ok_blk, &[]);
    builder.seal_block(ok_blk);
    builder.switch_to_block(err_blk);
    emit_set_error_site(emitter, builder, module);
    let wid = emitter.unrt_write_error.expect("unrt import required");
    let wref = module.declare_func_in_func(wid, builder.func);
    let _ = builder.ins().call(wref, &[obj]);
    emit_error_dispatch(emitter, builder, module);
    builder.seal_block(err_blk);
    builder.switch_to_block(ok_blk);
}

/// Word-aware counterpart of `emit_error_gate_regular` for direct `_v128`
/// call results. Both lanes are passed to `unrt_obj_is_err_v128`, which
/// decodes the tag inside NRT so an inline scalar payload is never mistaken
/// for a heap handle. The error path is byte-identical to the u64 surface.
fn emit_error_gate_word_regular<M: Module>(
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
    tag: cranelift_codegen::ir::Value,
    payload: cranelift_codegen::ir::Value,
) {
    let Some(id) = emitter.unrt_obj_is_err_v128 else {
        return;
    };
    let r = module.declare_func_in_func(id, builder.func);
    let res = builder.ins().call(r, &[tag, payload]);
    let raw = builder.inst_results(res)[0];
    let is_err = builder.ins().ireduce(types::I8, raw);
    let err_blk = builder.create_block();
    let ok_blk = builder.create_block();
    builder.ins().brif(is_err, err_blk, &[], ok_blk, &[]);
    builder.seal_block(ok_blk);
    builder.switch_to_block(err_blk);
    emit_set_error_site(emitter, builder, module);
    let wid = emitter.unrt_write_error.expect("unrt import required");
    let wref = module.declare_func_in_func(wid, builder.func);
    let _ = builder.ins().call(wref, &[payload]);
    emit_error_dispatch(emitter, builder, module);
    builder.seal_block(err_blk);
    builder.switch_to_block(ok_blk);
}

fn emit_error_gate<M: Module>(
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
    obj: cranelift_codegen::ir::Value,
) {
    // Panics bypass catch handlers and terminate, like the VM.
    if let Some(id) = emitter.unrt_obj_is_panic {
        let r = module.declare_func_in_func(id, builder.func);
        let res = builder.ins().call(r, &[obj]);
        let raw_flag = builder.inst_results(res)[0];
        let flag = builder.ins().ireduce(types::I8, raw_flag);
        let panic_blk = builder.create_block();
        let cont_blk = builder.create_block();
        builder.ins().brif(flag, panic_blk, &[], cont_blk, &[]);
        builder.seal_block(panic_blk);
        builder.switch_to_block(panic_blk);
        if let Some(w) = emitter.unrt_write_error {
            let wref = module.declare_func_in_func(w, builder.func);
            let _ = builder.ins().call(wref, &[obj]);
        }
        // Panics bypass catch handlers but still drain defers in the VM.
        builder.ins().jump(emitter.defer_drain_blk, &[]);
        builder.seal_block(cont_blk);
        builder.switch_to_block(cont_blk);
    }
    let is_err_id = match emitter.unrt_obj_is_err {
        Some(id) => id,
        None => return,
    };
    let is_err_ref = module.declare_func_in_func(is_err_id, builder.func);
    let res = builder.ins().call(is_err_ref, &[obj]);
    let raw = builder.inst_results(res)[0];
    let is_err = builder.ins().ireduce(types::I8, raw);
    let err_blk = builder.create_block();
    let ok_blk = builder.create_block();
    builder.ins().brif(is_err, err_blk, &[], ok_blk, &[]);
    builder.seal_block(ok_blk);
    builder.switch_to_block(err_blk);
    emit_set_error_site(emitter, builder, module);
    let wid = emitter.unrt_write_error.expect("unrt import required");
    let wref = module.declare_func_in_func(wid, builder.func);
    let _ = builder.ins().call(wref, &[obj]);
    emit_error_dispatch(emitter, builder, module);
    builder.seal_block(err_blk);
    builder.switch_to_block(ok_blk);
}

fn emit_int_zero_guard<M: Module>(
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
    divisor: cranelift_codegen::ir::Value,
) {
    let zero = builder.ins().iconst(types::I64, 0);
    let is_zero = builder.ins().icmp(IntCC::Equal, divisor, zero);
    let ok_blk = builder.create_block();
    if emitter.mode == NativeMode::Obj {
        let fail_blk = builder.create_block();
        builder.ins().brif(is_zero, fail_blk, &[], ok_blk, &[]);
        builder.seal_block(ok_blk);
        builder.switch_to_block(fail_blk);
        let mid = emitter.unrt_make_int_div_zero.expect("unrt import required");
        let mref = module.declare_func_in_func(mid, builder.func);
        let res = builder.ins().call(mref, &[]);
        let err = builder.inst_results(res)[0];
        emit_set_error_site(emitter, builder, module);
            let wid = emitter.unrt_write_error.expect("unrt import required");
        let wref = module.declare_func_in_func(wid, builder.func);
        let _ = builder.ins().call(wref, &[err]);
        emit_error_dispatch(emitter, builder, module);
        builder.seal_block(fail_blk);
        builder.switch_to_block(ok_blk);
    } else {
        let bail_blk = emitter.bail_blk;
        builder.ins().brif(is_zero, bail_blk, &[], ok_blk, &[]);
        builder.seal_block(ok_blk);
        builder.switch_to_block(ok_blk);
    }
}

fn emit_mod_zero_guard<M: Module>(
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
    divisor: cranelift_codegen::ir::Value,
) {
    let zero = builder.ins().iconst(types::I64, 0);
    let is_zero = builder.ins().icmp(IntCC::Equal, divisor, zero);
    let ok_blk = builder.create_block();
    if emitter.mode == NativeMode::Obj {
        let fail_blk = builder.create_block();
        builder.ins().brif(is_zero, fail_blk, &[], ok_blk, &[]);
        builder.seal_block(ok_blk);
        builder.switch_to_block(fail_blk);
        let mid = emitter.unrt_make_mod_zero_panic.expect("unrt import required");
        let mref = module.declare_func_in_func(mid, builder.func);
        let res = builder.ins().call(mref, &[]);
        let err = builder.inst_results(res)[0];
        emit_set_error_site(emitter, builder, module);
            let wid = emitter.unrt_write_error.expect("unrt import required");
        let wref = module.declare_func_in_func(wid, builder.func);
        let _ = builder.ins().call(wref, &[err]);
        // `%` by zero panics; panics bypass catch but still drain defers.
        builder.ins().jump(emitter.defer_drain_blk, &[]);
        builder.seal_block(fail_blk);
        builder.switch_to_block(ok_blk);
    } else {
        let bail_blk = emitter.bail_blk;
        builder.ins().brif(is_zero, bail_blk, &[], ok_blk, &[]);
        builder.seal_block(ok_blk);
        builder.switch_to_block(ok_blk);
    }
}

fn emit_math_sqrt_guard<M: Module>(
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
    x: cranelift_codegen::ir::Value,
) {
    let zero = builder.ins().f64const(0.0);
    let cond = builder.ins().fcmp(FloatCC::LessThan, x, zero);
    let ok_blk = builder.create_block();
    let fail_blk = builder.create_block();
    builder.ins().brif(cond, fail_blk, &[], ok_blk, &[]);
    builder.seal_block(ok_blk);
    builder.switch_to_block(fail_blk);
    if emitter.mode == NativeMode::Obj {
        let mid = emitter.unrt_make_math_sqrt_neg.expect("unrt import required");
        let mref = module.declare_func_in_func(mid, builder.func);
        let res = builder.ins().call(mref, &[]);
        let err = builder.inst_results(res)[0];
        emit_set_error_site(emitter, builder, module);
            let wid = emitter.unrt_write_error.expect("unrt import required");
        let wref = module.declare_func_in_func(wid, builder.func);
        let _ = builder.ins().call(wref, &[err]);
        emit_error_dispatch(emitter, builder, module);
    } else {
        let bail_blk = emitter.bail_blk;
        builder.ins().jump(bail_blk, &[]);
    }
    builder.seal_block(fail_blk);
    builder.switch_to_block(ok_blk);
}

fn emit_math_log_guard<M: Module>(
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
    x: cranelift_codegen::ir::Value,
) {
    let zero = builder.ins().f64const(0.0);
    let cond = builder.ins().fcmp(FloatCC::LessThanOrEqual, x, zero);
    let ok_blk = builder.create_block();
    let fail_blk = builder.create_block();
    builder.ins().brif(cond, fail_blk, &[], ok_blk, &[]);
    builder.seal_block(ok_blk);
    builder.switch_to_block(fail_blk);
    if emitter.mode == NativeMode::Obj {
        let mid = emitter.unrt_make_math_expected_pos.expect("unrt import required");
        let mref = module.declare_func_in_func(mid, builder.func);
        let res = builder.ins().call(mref, &[]);
        let err = builder.inst_results(res)[0];
        emit_set_error_site(emitter, builder, module);
            let wid = emitter.unrt_write_error.expect("unrt import required");
        let wref = module.declare_func_in_func(wid, builder.func);
        let _ = builder.ins().call(wref, &[err]);
        emit_error_dispatch(emitter, builder, module);
    } else {
        let bail_blk = emitter.bail_blk;
        builder.ins().jump(bail_blk, &[]);
    }
    builder.seal_block(fail_blk);
    builder.switch_to_block(ok_blk);
}

fn emit_math_inline<M: Module>(
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
    mf: crate::tir::MathFn,
    args: &[cranelift_codegen::ir::Value],
) -> cranelift_codegen::ir::Value {
    use crate::tir::MathFn::*;
    match mf {
        Sqrt => emit_math_sqrt_guard(emitter, builder, module, args[0]),
        Ln => emit_math_log_guard(emitter, builder, module, args[0]),
        Log => emit_math_log_guard(emitter, builder, module, args[0]),
        Log2 => emit_math_log_guard(emitter, builder, module, args[0]),
        Log10 => emit_math_log_guard(emitter, builder, module, args[0]),
        _ => {}
    }
    let fname = match mf {
        // In the standalone object build libm is already linked, so call
        // `sin` directly instead of going through NRT's one-line wrapper.
        // The Vm/JIT path keeps `un_math_sin` because JIT symbol resolution
        // only registers the `un_math_*` names.
        Sin if emitter.mode == NativeMode::Obj => "sin",
        Sin => "un_math_sin",
        Cos => "un_math_cos",
        Tan => "un_math_tan",
        Asin => "un_math_asin",
        Acos => "un_math_acos",
        Atan => "un_math_atan",
        Sqrt => "un_math_sqrt",
        Cbrt => "un_math_cbrt",
        Exp => "un_math_exp",
        Ln => "un_math_ln",
        Log => "un_math_ln",
        Log2 => "un_math_log2",
        Log10 => "un_math_log10",
        Floor => "un_math_floor",
        Ceil => "un_math_ceil",
        Trunc => "un_math_trunc",
        Abs => "un_math_abs",
        Pow => "un_math_powf",
    };
    match mf {
        Pow => emit_math_ffi_call(emitter, builder, module, "un_math_powf", args),
        Log => {
            if args.len() == 1 {
                emit_math_ffi_call(emitter, builder, module, "un_math_ln", args)
            } else {
                emit_math_ffi_call(emitter, builder, module, "un_math_log", args)
            }
        }
        _ => emit_math_ffi_call(emitter, builder, module, fname, args),
    }
}

fn emit_math_ffi_call<M: Module>(
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
    symbol: &str,
    args: &[cranelift_codegen::ir::Value],
) -> cranelift_codegen::ir::Value {
    let n_params = args.len();
    let fid = match emitter.math_ffi_fids.get(symbol) {
        Some(&fid) => fid,
        None => {
            let mut sig = module.make_signature();
            for _ in 0..n_params {
                sig.params.push(AbiParam::new(types::F64));
            }
            sig.returns.push(AbiParam::new(types::F64));
            let fid = module
                .declare_function(symbol, cranelift_module::Linkage::Import, &sig)
                .expect("declare un_math FFI import");
            emitter.math_ffi_fids.insert(symbol.to_string(), fid);
            fid
        }
    };
    let callee_ref = module.declare_func_in_func(fid, builder.func);
    let res = builder.ins().call(callee_ref, args);
    builder.inst_results(res)[0]
}

fn wrap_as_obj<M: Module>(
    v: cranelift_codegen::ir::Value,
    ty: TirTy,
    emitter: &FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
) -> cranelift_codegen::ir::Value {
    match ty {
        TirTy::Int => {
            let id = emitter.unrt_obj_int_v128.expect("unrt import required for collections");
            let int_ref = module.declare_func_in_func(id, builder.func);
            let tag = builder.ins().iconst(types::I64, V128_TAG_INT);
            let res = builder.ins().call(int_ref, &[tag, v]);
            builder.inst_results(res)[0]
        }
        TirTy::Float => {
            let id = emitter.unrt_obj_float_v128.expect("unrt import required for collections");
            let float_ref = module.declare_func_in_func(id, builder.func);
            let bits = builder.ins().bitcast(types::I64, MemFlagsData::new(), v);
            let tag = builder.ins().iconst(types::I64, V128_TAG_FLOAT);
            let res = builder.ins().call(float_ref, &[tag, bits]);
            builder.inst_results(res)[0]
        }
        TirTy::Bool => {
            let id = emitter.unrt_obj_bool.expect("unrt import required for collections");
            let bool_ref = module.declare_func_in_func(id, builder.func);
            let res = builder.ins().call(bool_ref, &[v]);
            builder.inst_results(res)[0]
        }
        TirTy::Bytes | TirTy::Str | TirTy::ListInt | TirTy::ListFloat | TirTy::ListClass(_) | TirTy::DictStrInt | TirTy::DictStrFloat
        | TirTy::DictIntInt | TirTy::Class(_) | TirTy::ErrorObj | TirTy::Lambda(_) | TirTy::ListLambda | TirTy::Obj | TirTy::ListGen(_) | TirTy::DictGen(_, _) | TirTy::SetGen(_) | TirTy::TupleGen(_) => v,
    }
}

fn unbox_obj<M: Module>(
    obj: cranelift_codegen::ir::Value,
    ty: TirTy,
    emitter: &FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
) -> cranelift_codegen::ir::Value {
    match ty {
        TirTy::Int => {
            let id = emitter.unrt_int_from_obj.expect("unrt import required for int unbox");
            let int_ref = module.declare_func_in_func(id, builder.func);
            let res = builder.ins().call(int_ref, &[obj]);
            builder.inst_results(res)[0]
        }
        TirTy::Float => {
            let id = emitter.unrt_float_from_obj.expect("unrt import required for float unbox");
            let float_ref = module.declare_func_in_func(id, builder.func);
            let res = builder.ins().call(float_ref, &[obj]);
            builder.inst_results(res)[0]
        }
        TirTy::Bool => {
            let id = emitter.unrt_bool_from_obj.expect("unrt import required for bool unbox");
            let bool_ref = module.declare_func_in_func(id, builder.func);
            let res = builder.ins().call(bool_ref, &[obj]);
            let raw = builder.inst_results(res)[0];
            builder.ins().ireduce(types::I8, raw)
        }
        _ => obj,
    }
}

/// Convert the `Value128.hi` payload written by `unrt_wait_v128` into the CLIF
/// type for the statically known TIR result type (the parallel ABI returns raw
/// bits, not an NRT boxed handle, so `unbox_obj` does not apply).
fn raw_value_for_ty(
    raw: cranelift_codegen::ir::Value,
    ty: TirTy,
    builder: &mut FunctionBuilder,
) -> cranelift_codegen::ir::Value {
    match ty {
        TirTy::Int | TirTy::Bytes | TirTy::Str | TirTy::ListInt | TirTy::ListFloat
        | TirTy::ListClass(_) | TirTy::DictStrInt | TirTy::DictStrFloat | TirTy::DictIntInt
        | TirTy::Class(_) | TirTy::ErrorObj | TirTy::Lambda(_) | TirTy::ListLambda
        | TirTy::Obj | TirTy::ListGen(_) | TirTy::DictGen(_, _) | TirTy::SetGen(_)
        | TirTy::TupleGen(_) => raw,
        TirTy::Float => builder.ins().bitcast(types::F64, MemFlagsData::new(), raw),
        TirTy::Bool => builder.ins().ireduce(types::I8, raw),
    }
}

/// Conservative static check: is this TIR expression an i64 scalar?
///
/// Used only to pick the no-dispatch f-string fast path *before* emitting any
/// code, so a rejected candidate falls through to the ordinary bridge with its
/// trace frame and argument-evaluation order unchanged. Unknown forms are
/// deliberately reported as non-Int.
fn tir_expr_static_int(e: &TirExpr, emitter: &FnEmit) -> bool {
    match e {
        TirExpr::Int(_) => true,
        TirExpr::Located { inner, .. } => tir_expr_static_int(inner, emitter),
        TirExpr::Local(slot) => emitter.local_tys.get(*slot as usize) == Some(&TirTy::Int),
        // `Len` / `CastInt` / `Call` can raise. The ordinary bridge pushes a
        // trace frame *before* evaluating the argument, so skipping it for a
        // raising arg would change the traceback. Keep them on that path.
        _ => false,
    }
}

/// Render a raw i64 as decimal bytes and hand them to the existing
/// `unrt_str_from_bytes` ABI. This is the exact rendering of the VM's
/// `Payload::Int` `to_string()` (which is what `types.str` reaches via
/// `display` on a tag-0 NObj), including `-` for negatives and the full
/// `i64::MIN` magnitude. No new C symbol is introduced.
fn emit_int_to_str_fast<M: Module>(
    v: cranelift_codegen::ir::Value,
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
) -> cranelift_codegen::ir::Value {
    // '-' + 19 digits + one slack byte is enough for every i64.
    const CAP: i64 = 22;
    let slot = builder.create_sized_stack_slot(cranelift_codegen::ir::StackSlotData::new(
        cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
        CAP as u32,
        1,
    ));
    let base = builder.ins().stack_addr(types::I64, slot, 0);
    let cap = builder.ins().iconst(types::I64, CAP);
    let zero = builder.ins().iconst(types::I64, 0);
    let neg = builder.ins().icmp(IntCC::SignedLessThan, v, zero);
    // Wrapping subtraction keeps the magnitude of i64::MIN correct (2^63).
    let neg_mag = builder.ins().isub(zero, v);
    let mag = builder.ins().select(neg, neg_mag, v);
    // The loop-exit condition is true for every value once all digits are
    // consumed, so zero must be classified from the *original* magnitude.
    let orig_zero = builder.ins().icmp(IntCC::Equal, mag, zero);
    let ten = builder.ins().iconst(types::I64, 10);
    let one = builder.ins().iconst(types::I64, 1);
    let ascii_zero_i64 = builder.ins().iconst(types::I64, b'0' as i64);
    let ascii_zero_i8 = builder.ins().iconst(types::I8, b'0' as i64);
    let ascii_minus_i8 = builder.ins().iconst(types::I8, b'-' as i64);

    let loop_blk = builder.create_block();
    let body_blk = builder.create_block();
    let exit_blk = builder.create_block();
    builder.append_block_param(loop_blk, types::I64); // magnitude
    builder.append_block_param(loop_blk, types::I64); // next write position
    builder.append_block_param(exit_blk, types::I64); // last written digit position
    builder.ins().jump(loop_blk, &[BlockArg::Value(mag), BlockArg::Value(cap)]);

    builder.switch_to_block(loop_blk);
    let cur_mag = builder.block_params(loop_blk)[0];
    let cur_pos = builder.block_params(loop_blk)[1];
    let done = builder.ins().icmp(IntCC::Equal, cur_mag, zero);
    builder.ins().brif(done, exit_blk, &[BlockArg::Value(cur_pos)], body_blk, &[]);

    builder.switch_to_block(body_blk);
    let next_pos = builder.ins().isub(cur_pos, one);
    let digit = builder.ins().urem(cur_mag, ten);
    let byte = builder.ins().iadd(digit, ascii_zero_i64);
    let byte = builder.ins().ireduce(types::I8, byte);
    let addr = builder.ins().iadd(base, next_pos);
    builder.ins().store(MemFlagsData::new(), byte, addr, 0);
    let next_mag = builder.ins().udiv(cur_mag, ten);
    builder.ins().jump(loop_blk, &[BlockArg::Value(next_mag), BlockArg::Value(next_pos)]);
    builder.seal_block(loop_blk);
    builder.seal_block(body_blk);

    builder.switch_to_block(exit_blk);
    let after_pos = builder.block_params(exit_blk)[0];
    let zero_blk = builder.create_block();
    let nonzero_blk = builder.create_block();
    let done_blk = builder.create_block();
    builder.append_block_param(nonzero_blk, types::I64);
    builder.append_block_param(done_blk, types::I64);
    builder.ins().brif(orig_zero, zero_blk, &[], nonzero_blk, &[BlockArg::Value(after_pos)]);

    builder.switch_to_block(zero_blk);
    let zero_pos = builder.ins().iconst(types::I64, CAP - 1);
    let zero_addr = builder.ins().iadd(base, zero_pos);
    builder.ins().store(MemFlagsData::new(), ascii_zero_i8, zero_addr, 0);
    builder.ins().jump(done_blk, &[BlockArg::Value(zero_pos)]);
    builder.seal_block(zero_blk);

    builder.switch_to_block(nonzero_blk);
    let np = builder.block_params(nonzero_blk)[0];
    builder.ins().jump(done_blk, &[BlockArg::Value(np)]);
    builder.seal_block(nonzero_blk);
    builder.seal_block(exit_blk);

    builder.switch_to_block(done_blk);
    let digits_start = builder.block_params(done_blk)[0];
    // The sign byte is written at `digits_start - 1`. For a positive value it
    // lies just outside [start, cap) and is therefore never read.
    let sign_pos = builder.ins().isub(digits_start, one);
    let sign_addr = builder.ins().iadd(base, sign_pos);
    builder.ins().store(MemFlagsData::new(), ascii_minus_i8, sign_addr, 0);
    let start = builder.ins().select(neg, sign_pos, digits_start);
    let len = builder.ins().isub(cap, start);
    let ptr = builder.ins().iadd(base, start);
    let id = emitter
        .unrt_str_new
        .expect("unrt_str_from_bytes import required for f-string fast path");
    let fref = module.declare_func_in_func(id, builder.func);
    let call = builder.ins().call(fref, &[ptr, len]);
    builder.seal_block(done_blk);
    builder.inst_results(call)[0]
}


/// Resolve a member name to a class field layout index when the receiver type
/// is statically known. Plain (`NativeMode::Obj`) builds use the NRT field
/// layout, which is registered in `TirProgram::class_field_order`, so the same
/// index is valid for derived instances (inherited fields come first).
/// Vm-mode builds use a different member lookup and keep the string path.
fn static_field_index(emitter: &FnEmit, recv_ty: TirTy, member: &str) -> Option<usize> {
    if emitter.mode != NativeMode::Obj {
        return None;
    }
    let TirTy::Class(id) = recv_ty else {
        return None;
    };
    emitter
        .class_field_order
        .get(id as usize)
        .and_then(|names| names.iter().position(|n| n.as_str() == member))
}

/// Encode a statically resolved field index as a synthetic member-name token.
/// `0xFF` is not a valid UTF-8 byte, so a user-written field name can never
/// collide with this token; NRT decodes it and skips the string lookup.
fn fast_field_name(index: usize) -> [u8; 9] {
    let mut token = [0u8; 9];
    token[0] = 0xFF;
    token[1..].copy_from_slice(&(index as u64).to_le_bytes());
    token
}

fn emit_expr<M: Module>(
    expr: &TirExpr,
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
    f: &TirFn,
) -> (cranelift_codegen::ir::Value, TirTy) {
    match expr {
        TirExpr::NoneValue => {
            let id = emitter.unrt_none.expect("unrt import required for None");
            let r = module.declare_func_in_func(id, builder.func);
            let call = builder.ins().call(r, &[]);
            (builder.inst_results(call)[0], TirTy::Str)
        }
        TirExpr::GlobalGet(index) => {
            let id = emitter.unrt_global_get.expect("global import required");
            let r = module.declare_func_in_func(id, builder.func);
            let idx = builder.ins().iconst(types::I64, *index as i64);
            let call = builder.ins().call(r, &[idx]);
            let obj = builder.inst_results(call)[0];
            (unbox_obj(obj, TirTy::Int, emitter, builder, module), TirTy::Int)
        }
        TirExpr::Located { span, inner } => {
            let prev = emitter.current_span;
            emitter.current_span = Some(*span);
            let result = emit_expr(inner, emitter, builder, module, f);
            emitter.current_span = prev;
            result
        }
        TirExpr::BoxObj(inner) => {
            let (v, ty) = emit_expr(inner, emitter, builder, module, f);
            (wrap_as_obj(v, ty, emitter, builder, module), TirTy::Obj)
        }
        TirExpr::MakeClosure { func_index, captures, parallel, .. } => {
            let index = builder.ins().iconst(types::I64, *func_index as i64);
            let slot = builder.create_sized_stack_slot(cranelift_codegen::ir::StackSlotData::new(
                cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                (8 * captures.len()) as u32,
                8,
            ));
            let capture_tys = emitter.fns.get(*func_index as usize)
                .map(|f| f.params[..captures.len().min(f.params.len())].to_vec())
                .unwrap_or_default();
            for (i, slot_idx) in captures.iter().enumerate() {
                let v = builder.use_var(emitter.vars[*slot_idx as usize]);
                let ty = capture_tys.get(i).copied().unwrap_or(TirTy::Int);
                let v = wrap_as_obj(v, ty, emitter, builder, module);
                let addr = builder.ins().stack_addr(types::I64, slot, (8 * i) as i32);
                builder.ins().store(MemFlagsData::new(), v, addr, 0);
            }
            let cap_ptr = builder.ins().stack_addr(types::I64, slot, 0);
            let cap_len = builder.ins().iconst(types::I64, captures.len() as i64);
            if emitter.parallel && *parallel {
                // Plain-build task path: the returned u64 is an opaque future
                // handle, not an NRT closure object. The thunk is registered
                // under `func_index` (`nrt_register_lambda`) by the driver.
                let id = emitter.unrt_go.expect("parallel go import required");
                let r = module.declare_func_in_func(id, builder.func);
                let call = builder.ins().call(r, &[index, cap_ptr, cap_len]);
                // Statically `Obj`: the slot carries the raw handle and only
                // `Await { parallel: true }` consumes it.
                (builder.inst_results(call)[0], TirTy::Obj)
            } else {
                let id = emitter.unrt_obj_closure.expect("closure import required");
                let r = module.declare_func_in_func(id, builder.func);
                let call = builder.ins().call(r, &[index, cap_ptr, cap_len]);
                (builder.inst_results(call)[0], TirTy::Lambda(*func_index))
            }
        }
        TirExpr::Await { operand, ret, span, parallel } => {
            let prev_span = emitter.current_span;
            emitter.current_span = Some(*span);
            if emitter.parallel && *parallel {
                // Plain no-VM build: the operand is a raw future
                // handle produced by `unrt_go` (not an NRT closure object), and
                // the scheduler does the waiting on worker threads.
                let (handle, _) = emit_expr(operand, emitter, builder, module, f);
                // TD-55: keep the wait-site frame. `unrt_wait` captures the
                // waiter's frames at call time (`install_merged`), so this
                // `main` frame is what puts `<module> -> main` in front of the
                // worker frames on the error path. It is popped only on the
                // success path; popping before the error branch would discard
                // the innermost worker frame (`boom`).
                if emitter.mode == NativeMode::Obj && emitter.needs_frame {
                    if let Some(push) = emitter.nrt_push_frame {
                        let gv = embed_str_bytes(emitter, module, builder, f.name.as_bytes());
                        let np = builder.ins().symbol_value(types::I64, gv);
                        let nl = builder.ins().iconst(types::I64, f.name.as_bytes().len() as i64);
                        let (start, len) = emitter.current_span.unwrap_or((0, 0));
                        let s = builder.ins().iconst(types::I64, start as i64);
                        let l = builder.ins().iconst(types::I64, len as i64);
                        let push_ref = module.declare_func_in_func(push, builder.func);
                        let _ = builder.ins().call(push_ref, &[np, nl, s, l]);
                    }
                }
                let out_slot = builder.create_sized_stack_slot(cranelift_codegen::ir::StackSlotData::new(
                    cranelift_codegen::ir::StackSlotKind::ExplicitSlot, 16, 8,
                ));
                let value_ptr = builder.ins().stack_addr(types::I64, out_slot, 0);
                let tag_slot = builder.create_sized_stack_slot(cranelift_codegen::ir::StackSlotData::new(
                    cranelift_codegen::ir::StackSlotKind::ExplicitSlot, 8, 8,
                ));
                let tag_ptr = builder.ins().stack_addr(types::I64, tag_slot, 0);
                let wait_id = emitter.unrt_wait_v128.expect("parallel wait import required");
                let wait_ref = module.declare_func_in_func(wait_id, builder.func);
                let wait_call = builder.ins().call(wait_ref, &[handle, value_ptr, tag_ptr]);
                let status = builder.inst_results(wait_call)[0];
                let result_ty = match *ret {
                    TirTy::Float => types::F64,
                    TirTy::Bool => types::I8,
                    _ => types::I64,
                };
                let done_blk = builder.create_block();
                builder.append_block_param(done_blk, result_ty);
                let wait_ok_blk = builder.create_block();
                let wait_err_blk = builder.create_block();
                let is_ok = builder.ins().icmp_imm_u(IntCC::Equal, status, 0);
                builder.ins().brif(is_ok, wait_ok_blk, &[], wait_err_blk, &[]);

                // Failure: `unrt_wait` restored the waiter's thread-local
                // error/trace. Route it through the same gate as every other
                // NRT call (panic bypasses handlers, regular error is catchable).
                builder.switch_to_block(wait_err_blk);
                // `unrt_wait_v128` writes the worker's error object into
                // `Value128.hi` (`out_value`) and installs its trace frames on
                // this thread. Do NOT call `unrt_take_error` here: it clears the
                // installed frames/site, which would lose the worker's
                // traceback. Feed the object straight into the normal gate,
                // which re-parks it in the thread-local pending cell for
                // `emit_error_dispatch`.
                let taken = builder.ins().load(types::I64, MemFlagsData::new(), value_ptr, 8);
                let gate_blk = builder.create_block();
                builder.append_block_param(gate_blk, types::I64);
                let synth_blk = builder.create_block();
                let is_null = builder.ins().icmp_imm_u(IntCC::Equal, taken, 0);
                builder.ins().brif(is_null, synth_blk, &[], gate_blk, &[taken.into()]);
                builder.switch_to_block(synth_blk);
                let msg = b"'wait' failed";
                let msg_gv = embed_str_bytes(emitter, module, builder, msg);
                let msg_ptr = builder.ins().symbol_value(types::I64, msg_gv);
                let msg_len = builder.ins().iconst(types::I64, msg.len() as i64);
                let str_id = emitter.unrt_str_new.expect("unrt_str_new import required for wait error");
                let str_ref = module.declare_func_in_func(str_id, builder.func);
                let made_call = builder.ins().call(str_ref, &[msg_ptr, msg_len]);
                let made = builder.inst_results(made_call)[0];
                builder.ins().jump(gate_blk, &[made.into()]);
                builder.seal_block(synth_blk);
                builder.switch_to_block(gate_blk);
                let err_obj = builder.block_params(gate_blk)[0];
                // TD-55: inline the gate instead of calling `emit_error_gate`.
                // `unrt_wait` already restored the worker's error site and
                // trace frames; `emit_set_error_site` here would overwrite the
                // throw location with the `wait` location. Panics keep the
                // same priority handling as `emit_error_gate` (write error,
                // then drain defers; no catch handler).
                if let Some(id) = emitter.unrt_obj_is_panic {
                    let r = module.declare_func_in_func(id, builder.func);
                    let res = builder.ins().call(r, &[err_obj]);
                    let raw_flag = builder.inst_results(res)[0];
                    let flag = builder.ins().ireduce(types::I8, raw_flag);
                    let panic_blk = builder.create_block();
                    let cont_blk = builder.create_block();
                    builder.ins().brif(flag, panic_blk, &[], cont_blk, &[]);
                    builder.seal_block(panic_blk);
                    builder.switch_to_block(panic_blk);
                    if let Some(w) = emitter.unrt_write_error {
                        let wref = module.declare_func_in_func(w, builder.func);
                        let _ = builder.ins().call(wref, &[err_obj]);
                    }
                    builder.ins().jump(emitter.defer_drain_blk, &[]);
                    builder.seal_block(cont_blk);
                    builder.switch_to_block(cont_blk);
                }
                // Regular catchable error: park the object returned by
                // `unrt_wait_v128` without touching the restored error site. Keep
                // `emit_error_gate`'s branch shape (err / ok blocks) so the
                // dispatch terminator and the neutral fall-through value live
                // in separate blocks.
                let err_blk = builder.create_block();
                let ok_blk = builder.create_block();
                if let Some(id) = emitter.unrt_obj_is_err {
                    let r = module.declare_func_in_func(id, builder.func);
                    let res = builder.ins().call(r, &[err_obj]);
                    let raw = builder.inst_results(res)[0];
                    let flag = builder.ins().ireduce(types::I8, raw);
                    builder.ins().brif(flag, err_blk, &[], ok_blk, &[]);
                } else {
                    builder.ins().jump(err_blk, &[]);
                }
                builder.seal_block(ok_blk);
                builder.switch_to_block(err_blk);
                let wid = emitter.unrt_write_error.expect("unrt import required");
                let wref = module.declare_func_in_func(wid, builder.func);
                let _ = builder.ins().call(wref, &[err_obj]);
                emit_error_dispatch(emitter, builder, module);
                builder.seal_block(err_blk);
                builder.switch_to_block(ok_blk);
                // The dispatch normally transfers control; this neutral value
                // only keeps the fall-through block well formed.
                let zero = builder.ins().iconst(types::I64, 0);
                let zero_val = raw_value_for_ty(zero, *ret, builder);
                builder.ins().jump(done_blk, &[zero_val.into()]);
                builder.seal_block(ok_blk);
                builder.seal_block(wait_err_blk);

                builder.switch_to_block(wait_ok_blk);
                // Balance the wait-site frame pushed above. The error path
                // deliberately leaves it in place: `install_merged` has already
                // appended the worker frames behind it.
                if emitter.mode == NativeMode::Obj && emitter.needs_frame {
                    if let Some(pop) = emitter.nrt_pop_frame {
                        let pop_ref = module.declare_func_in_func(pop, builder.func);
                        let _ = builder.ins().call(pop_ref, &[]);
                    }
                }
                let raw = builder.ins().load(types::I64, MemFlagsData::new(), value_ptr, 8);
                let val = raw_value_for_ty(raw, *ret, builder);
                builder.ins().jump(done_blk, &[val.into()]);
                builder.seal_block(wait_ok_blk);

                builder.switch_to_block(done_blk);
                emitter.current_span = prev_span;
                return (builder.block_params(done_blk)[0], *ret);
            }

            // W-2026-11-26-WAITGUARD: a non-future operand used to be passed to
            // `unrt_call_obj` unboxed (a raw scalar read as a pointer -> SIGSEGV)
            // or reported as `value is not callable`. Both differ from the VM.
            // Box the operand, check it is a future handle (go lowers to a
            // synthesized closure), and emit the VM's exact error otherwise.
            let (raw, ty) = emit_expr(operand, emitter, builder, module, f);
            let obj = wrap_as_obj(raw, ty, emitter, builder, module);

            let type_id = emitter.unrt_obj_type_name.expect("unrt_obj_type_name import required for wait");
            let name_gv = embed_str_bytes(emitter, module, builder, b"func");
            let name_ptr = builder.ins().symbol_value(types::I64, name_gv);
            let name_len = builder.ins().iconst(types::I64, 4);
            let type_ref = module.declare_func_in_func(type_id, builder.func);
            let check = builder.ins().call(type_ref, &[obj, name_ptr, name_len]);
            let is_future = builder.inst_results(check)[0];

            let ok_blk = builder.create_block();
            let err_blk = builder.create_block();
            builder.ins().brif(is_future, ok_blk, &[], err_blk, &[]);

            builder.switch_to_block(err_blk);
            emit_set_error_site(emitter, builder, module);
            let msg = b"'wait' requires Future";
            let msg_gv = embed_str_bytes(emitter, module, builder, msg);
            let msg_ptr = builder.ins().symbol_value(types::I64, msg_gv);
            let msg_len = builder.ins().iconst(types::I64, msg.len() as i64);
            let str_id = emitter.unrt_str_new.expect("unrt_str_new import required for wait error");
            let str_ref = module.declare_func_in_func(str_id, builder.func);
            let made = builder.ins().call(str_ref, &[msg_ptr, msg_len]);
            let err_obj = builder.inst_results(made)[0];
            let write_id = emitter.unrt_write_error.expect("unrt_write_error import required for wait error");
            let write_ref = module.declare_func_in_func(write_id, builder.func);
            let _ = builder.ins().call(write_ref, &[err_obj]);
            // The VM's Await error is a catchable LangError: honor an active
            // handler before falling back to the uncaught-error drain, and
            // consume it locally when raised inside a defer body. Keep the
            // original drain target (not `error_route_blk`) so await behavior
            // outside a defer stays byte-identical.
            if emitter.defer_swallow.is_some() {
                emit_error_dispatch(emitter, builder, module);
            } else if let Some(&handler) = emitter.active_handlers.last() {
                builder.ins().jump(handler, &[]);
            } else {
                builder.ins().jump(emitter.defer_drain_blk, &[]);
            }
            builder.seal_block(err_blk);

            builder.switch_to_block(ok_blk);
            if emitter.mode == NativeMode::Obj && emitter.needs_frame {
                if let Some(push) = emitter.nrt_push_frame {
                    let gv = embed_str_bytes(emitter, module, builder, f.name.as_bytes());
                    let np = builder.ins().symbol_value(types::I64, gv);
                    let nl = builder.ins().iconst(types::I64, f.name.as_bytes().len() as i64);
                    let (start, len) = emitter.current_span.unwrap_or((0, 0));
                    let s = builder.ins().iconst(types::I64, start as i64);
                    let l = builder.ins().iconst(types::I64, len as i64);
                    let push_ref = module.declare_func_in_func(push, builder.func);
                    let _ = builder.ins().call(push_ref, &[np, nl, s, l]);
                }
            }
            let slot = builder.create_sized_stack_slot(cranelift_codegen::ir::StackSlotData::new(
                cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                8,
                8,
            ));
            let ap = builder.ins().stack_addr(types::I64, slot, 0);
            let ac = builder.ins().iconst(types::I64, 0);
            let call_id = emitter.unrt_call_obj.expect("closure call import required");
            let call_ref = module.declare_func_in_func(call_id, builder.func);
            let call = builder.ins().call(call_ref, &[obj, ap, ac]);
            if emitter.mode == NativeMode::Obj && emitter.needs_frame {
                if let Some(pop) = emitter.nrt_pop_frame {
                    let pop_ref = module.declare_func_in_func(pop, builder.func);
                    let _ = builder.ins().call(pop_ref, &[]);
                }
            }
            let result = builder.inst_results(call)[0];
            emit_error_gate(emitter, builder, module, result);
            emitter.current_span = prev_span;
            (unbox_obj(result, *ret, emitter, builder, module), *ret)
        }
        TirExpr::CallObj { callee, args, ret } => {
            let (cv, _callee_ty) = emit_expr(callee, emitter, builder, module, f);
            // Indirect calls are frame-free only when the static signature is
            // scalar and every function a closure can hold is error-free.
            // Otherwise keep the caller frame exactly as before (W-2026-11-
            // 29-PERF-V2-PURITY).
            let pushed = emitter.mode == NativeMode::Obj
                && emitter.needs_frame
                && !(emitter.closure_calls_frame_free
                    && matches!(ret, TirTy::Int | TirTy::Float | TirTy::Bool));

            // W-2026-11-30-PERF-V11-DEVERT: devirtualize when the program has
            // exactly one non-parallel `MakeClosure` producer. `MakeClosure` is
            // the sole TIR source of callable values, so every typed callable
            // in such a program must be that lambda. The call is then emitted
            // as a direct Cranelift call to the same native wrapper NRT would
            // invoke, passing unboxed captures followed by unboxed arguments.
            // This skips `unrt_call_obj` (Vec builds + `call_native_typed`
            // dispatch + box/unbox of every argument and the result) while
            // calling the identical function, so error/traceback behavior is
            // unchanged. A runtime tag/capture-count guard keeps the generic
            // path for any malformed handle and preserves its exact errors.
            let devirt = if emitter.mode == NativeMode::Obj
                && emitter.unrt_call_obj.is_some()
                && emitter.callobj_targets.len() == 1
            {
                let idx = *emitter.callobj_targets.iter().next().unwrap();
                let callee_fn = &emitter.fns[idx];
                let scalar = |t: &TirTy| matches!(t, TirTy::Int | TirTy::Float | TirTy::Bool);
                if callee_fn.params.len() >= args.len()
                    && callee_fn.params.iter().all(scalar)
                    && callee_fn.ret == Some(*ret)
                    && emitter.internal_fids.contains_key(&idx)
                {
                    Some((idx, callee_fn.params.len() - args.len()))
                } else {
                    None
                }
            } else {
                None
            };

            if pushed {
                if let Some(push) = emitter.nrt_push_frame {
                    let gv = embed_str_bytes(emitter, module, builder, f.name.as_bytes());
                    let np = builder.ins().symbol_value(types::I64, gv);
                    let nl = builder.ins().iconst(types::I64, f.name.as_bytes().len() as i64);
                    let (start, len) = emitter.current_span.unwrap_or((0, 0));
                    let s = builder.ins().iconst(types::I64, start as i64);
                    let l = builder.ins().iconst(types::I64, len as i64);
                    let push_ref = module.declare_func_in_func(push, builder.func);
                    let _ = builder.ins().call(push_ref, &[np, nl, s, l]);
                }
            }

            let result_ty = match ret {
                TirTy::Float => types::F64,
                TirTy::Bool => types::I8,
                _ => types::I64,
            };

            if let Some((idx, ncap)) = devirt {
                let cap_tys = emitter.fns[idx].params[..ncap].to_vec();
                let arg_tys = emitter.fns[idx].params[ncap..].to_vec();
                let lambda_fid = emitter.internal_fids[&idx];

                // A tag-8 NObj stores its code pointer in `a` (offset 8) and a
                // pointer to NRT `ClosureData` in `b` (offset 16). `ClosureData`
                // begins with `captures: Vec<u64>`; the current GNU toolchain
                // lays a `Vec` out as (cap, ptr, len), so the element pointer is
                // at offset 8 and the count at offset 16. The guard rejects any
                // other value and falls back to `unrt_call_obj`.
                let tag = builder.ins().load(types::I64, MemFlagsData::new(), cv, 0);
                let tag_ok = builder.ins().icmp_imm_u(IntCC::Equal, tag, 8);
                let cd = builder.ins().load(types::I64, MemFlagsData::new(), cv, 16);
                let cap_ptr = builder.ins().load(types::I64, MemFlagsData::new(), cd, 8);
                let cap_len = builder.ins().load(types::I64, MemFlagsData::new(), cd, 16);
                let len_ok = builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    cap_len,
                    ncap as i64,
                );
                let mut ok = builder.ins().band(tag_ok, len_ok);
                if ncap > 0 {
                    let ptr_ok = builder.ins().icmp_imm_u(IntCC::NotEqual, cap_ptr, 0);
                    ok = builder.ins().band(ok, ptr_ok);
                }

                let fast_blk = builder.create_block();
                let slow_blk = builder.create_block();
                let done_blk = builder.create_block();
                builder.append_block_param(done_blk, result_ty);
                builder.ins().brif(ok, fast_blk, &[], slow_blk, &[]);

                // Fast path: unbox the captured values, evaluate the explicit
                // arguments as raw scalars, and call the wrapper directly.
                builder.switch_to_block(fast_blk);
                let mut call_vals = Vec::with_capacity((args.len() + ncap) * 2);
                for (i, ty) in cap_tys.iter().enumerate() {
                    let handle = builder.ins().load(
                        types::I64, MemFlagsData::new(), cap_ptr, (8 * i) as i32,
                    );
                    let v = unbox_obj(handle, *ty, emitter, builder, module);
                    call_vals.push(builder.ins().iconst(types::I64, v128_tag(ty)));
                    call_vals.push(match ty {
                        TirTy::Float => builder.ins().bitcast(types::I64, MemFlagsData::new(), v),
                        TirTy::Bool => builder.ins().uextend(types::I64, v),
                        _ => v,
                    });
                }
                for (arg, param_ty) in args.iter().zip(arg_tys.iter()) {
                    let (v, ty) = emit_expr(arg, emitter, builder, module, f);
                    let v = coerce_value(v, ty, *param_ty, emitter, builder, module);
                    call_vals.push(builder.ins().iconst(types::I64, v128_tag(param_ty)));
                    call_vals.push(match param_ty {
                        TirTy::Float => builder.ins().bitcast(types::I64, MemFlagsData::new(), v),
                        TirTy::Bool => builder.ins().uextend(types::I64, v),
                        _ => v,
                    });
                }
                let cref = module.declare_func_in_func(lambda_fid, builder.func);
                let call = builder.ins().call(cref, &call_vals);
                // results[0] is the tag lane; results[1] is the payload lane.
                let payload = builder.inst_results(call)[1];
                let raw = lane_to_ssa(payload, ret, builder);
                if pushed {
                    if let Some(pop) = emitter.nrt_pop_frame {
                        let pop_ref = module.declare_func_in_func(pop, builder.func);
                        let _ = builder.ins().call(pop_ref, &[]);
                    }
                }
                builder.ins().jump(done_blk, &[raw.into()]);
                builder.seal_block(fast_blk);

                // Slow path: the original generic FFI bridge, byte-identical
                // for malformed handles and every non-devirtualized program.
                builder.switch_to_block(slow_blk);
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    let (v, ty) = emit_expr(a, emitter, builder, module, f);
                    vals.push(wrap_as_obj(v, ty, emitter, builder, module));
                }
                let slot = builder.create_sized_stack_slot(cranelift_codegen::ir::StackSlotData::new(
                    cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                    (8 * vals.len()) as u32,
                    8,
                ));
                for (i, v) in vals.iter().enumerate() {
                    let addr = builder.ins().stack_addr(types::I64, slot, (8 * i) as i32);
                    builder.ins().store(MemFlagsData::new(), *v, addr, 0);
                }
                let ap = builder.ins().stack_addr(types::I64, slot, 0);
                let ac = builder.ins().iconst(types::I64, vals.len() as i64);
                let id = emitter.unrt_call_obj.expect("closure call import required");
                let r = module.declare_func_in_func(id, builder.func);
                let call = builder.ins().call(r, &[cv, ap, ac]);
                if pushed {
                    if let Some(pop) = emitter.nrt_pop_frame {
                        let pop_ref = module.declare_func_in_func(pop, builder.func);
                        let _ = builder.ins().call(pop_ref, &[]);
                    }
                }
                let obj = builder.inst_results(call)[0];
                emit_error_gate(emitter, builder, module, obj);
                let unboxed = unbox_obj(obj, *ret, emitter, builder, module);
                builder.ins().jump(done_blk, &[unboxed.into()]);
                builder.seal_block(slow_blk);

                builder.switch_to_block(done_blk);
                (builder.block_params(done_blk)[0], *ret)
            } else {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    let (v, ty) = emit_expr(a, emitter, builder, module, f);
                    vals.push(wrap_as_obj(v, ty, emitter, builder, module));
                }
                let slot = builder.create_sized_stack_slot(cranelift_codegen::ir::StackSlotData::new(
                    cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                    (8 * vals.len()) as u32,
                    8,
                ));
                for (i, v) in vals.iter().enumerate() {
                    let addr = builder.ins().stack_addr(types::I64, slot, (8 * i) as i32);
                    builder.ins().store(MemFlagsData::new(), *v, addr, 0);
                }
                let ap = builder.ins().stack_addr(types::I64, slot, 0);
                let ac = builder.ins().iconst(types::I64, vals.len() as i64);
                let id = emitter.unrt_call_obj.expect("closure call import required");
                let r = module.declare_func_in_func(id, builder.func);
                let call = builder.ins().call(r, &[cv, ap, ac]);
                if pushed {
                    if let Some(pop) = emitter.nrt_pop_frame {
                        let pop_ref = module.declare_func_in_func(pop, builder.func);
                        let _ = builder.ins().call(pop_ref, &[]);
                    }
                }
                let obj = builder.inst_results(call)[0];
                emit_error_gate(emitter, builder, module, obj);
                (unbox_obj(obj, *ret, emitter, builder, module), *ret)
            }
        }
        TirExpr::Int(v) => (builder.ins().iconst(types::I64, *v), TirTy::Int),
        TirExpr::Str(s) => {
            let id = emitter.unrt_str_new.expect("unrt import required for Str");
            let gv = embed_str_bytes(emitter, module, builder, s.as_bytes());
            let ptr = builder.ins().symbol_value(types::I64, gv);
            let len = builder.ins().iconst(types::I64, s.as_bytes().len() as i64);
            let str_new_ref = module.declare_func_in_func(id, builder.func);
            let res = builder.ins().call(str_new_ref, &[ptr, len]);
            let obj = builder.inst_results(res)[0];
            (obj, TirTy::Str)
        }
        TirExpr::Float(v) => (builder.ins().f64const(*v), TirTy::Float),
        TirExpr::EmptyCollection { ty } => {
            // NRT rejects a null pointer even for zero-length collections, so
            // reserve a real (unused) stack slot and pass its address.
            let slot = builder.create_sized_stack_slot(cranelift_codegen::ir::StackSlotData::new(
                cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                16,
                8,
            ));
            let ptr = builder.ins().stack_addr(types::I64, slot, 0);
            let zero = builder.ins().iconst(types::I64, 0);
            let fid = match ty {
                TirTy::ListInt => emitter.unrt_list_from_ints,
                TirTy::ListFloat => emitter.unrt_list_from_floats,
                TirTy::ListClass(_) | TirTy::ListLambda | TirTy::ListGen(_)
                | TirTy::SetGen(_) | TirTy::TupleGen(_) | TirTy::Obj => emitter.unrt_list_from_elems,
                TirTy::DictStrInt | TirTy::DictStrFloat | TirTy::DictIntInt
                | TirTy::DictGen(_, _) => emitter.unrt_dict_from_pairs,
                _ => panic!("empty collection has a non-collection type"),
            }
            .expect("unrt import required for empty collections");
            let call_ref = module.declare_func_in_func(fid, builder.func);
            let res = builder.ins().call(call_ref, &[ptr, zero]);
            let handle = builder.inst_results(res)[0];
            // An empty tuple/set literal first materialises an empty list, then
            // wraps it through NRT's `("tuple"|"set", "new")` dispatch (tags
            // 14/15) using the existing `unrt_call_native` bridge.
            let (module_name, member) = match ty {
                TirTy::TupleGen(_) => ("tuple", "new"),
                TirTy::SetGen(_) => ("set", "new"),
                _ => return (handle, *ty),
            };
            let wrapped = emit_native_dispatch(module_name, member, &[handle], emitter, builder, module, f);
            (wrapped, *ty)
        }
        TirExpr::Slice { list, start, end, step } => {
            let (list_v, list_ty) = emit_expr(list, emitter, builder, module, f);
            let args = [
                list_v,
                emit_slice_bound(start.as_deref(), emitter, builder, module, f),
                emit_slice_bound(end.as_deref(), emitter, builder, module, f),
                emit_slice_bound(step.as_deref(), emitter, builder, module, f),
            ];
            let raw = emit_native_dispatch("list", "slice", &args, emitter, builder, module, f);
            (raw, list_ty)
        }
        TirExpr::List(elements) => {
            if elements.is_empty() {
                panic!("empty list literal rejected by validator");
            }
            let slot_t = builder.create_sized_stack_slot(
                cranelift_codegen::ir::StackSlotData::new(
                    cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                    (8 * elements.len()) as u32,
                    8,
                ),
            );
            let mut elem_ty = None;
            let mut vals = Vec::with_capacity(elements.len());
            for element in elements.iter() {
                let (v, ty) = emit_expr(element, emitter, builder, module, f);
                elem_ty = Some(match elem_ty {
                    None => ty,
                    Some(prev) if prev == ty => prev,
                    // Mixed `list[any]`: every element must be a boxed handle.
                    Some(prev) if prev == TirTy::Obj || ty == TirTy::Obj => TirTy::Obj,
                    // Heterogeneous scalar lists are boxed as `any` elements.
                    Some(_) => TirTy::Obj,
                });
                vals.push((v, ty));
            }
            let elem_ty = elem_ty.expect("non-empty list");
            for (i, (v, ty)) in vals.into_iter().enumerate() {
                // Scalars box at the dynamic collection boundary; for a typed
                // `list[int]`/`list[float]` the raw value is stored directly.
                let v = if matches!(ty, TirTy::Int | TirTy::Float) && elem_ty != TirTy::Obj {
                    v
                } else {
                    wrap_as_obj(v, ty, emitter, builder, module)
                };
                let addr = builder.ins().stack_addr(types::I64, slot_t, (8 * i) as i32);
                builder.ins().store(cranelift_codegen::ir::MemFlagsData::new(), v, addr, 0);
            }
            let ptr = builder.ins().stack_addr(types::I64, slot_t, 0);
            let len = builder.ins().iconst(types::I64, elements.len() as i64);
            let (from_fid, ret_ty) = match elem_ty {
                TirTy::Int => (
                    emitter.unrt_list_from_ints.expect("unrt import required for lists"),
                    TirTy::ListInt,
                ),
                TirTy::Float => (
                    emitter.unrt_list_from_floats.expect("unrt import required for lists"),
                    TirTy::ListFloat,
                ),
                TirTy::Class(id) => (
                    emitter.unrt_list_from_elems.expect("unrt import required for class lists"),
                    TirTy::ListClass(id),
                ),
                TirTy::Lambda(_) => (
                    emitter.unrt_list_from_elems.expect("unrt import required for lambda lists"),
                    TirTy::ListLambda,
                ),
                other => (
                    emitter.unrt_list_from_elems.expect("unrt import required for generic lists"),
                    TirTy::ListGen(elem_of_tir(other)),
                ),
            };
            let from_ref = module.declare_func_in_func(from_fid, builder.func);
            let res = builder.ins().call(from_ref, &[ptr, len]);
            let obj = builder.inst_results(res)[0];
            (obj, ret_ty)
        }
        TirExpr::ClassNew { name, args, ret } => {
            let arg_vals: Vec<_> = args
                .iter()
                .map(|a| emit_expr(a, emitter, builder, module, f))
                .collect();
            let slot = builder.create_sized_stack_slot(
                cranelift_codegen::ir::StackSlotData::new(
                    cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                    (8 * arg_vals.len()) as u32,
                    8,
                ),
            );
            for (i, (v, ty)) in arg_vals.iter().enumerate() {
                let v = wrap_as_obj(*v, *ty, emitter, builder, module);
                let addr = builder.ins().stack_addr(types::I64, slot, (8 * i) as i32);
                builder.ins().store(cranelift_codegen::ir::MemFlagsData::new(), v, addr, 0);
            }
            let gv = embed_str_bytes(emitter, module, builder, name.as_bytes());
            let nptr = builder.ins().symbol_value(types::I64, gv);
            let nlen = builder.ins().iconst(types::I64, name.as_bytes().len() as i64);
            let ptr = builder.ins().stack_addr(types::I64, slot, 0);
            let argc = builder.ins().iconst(types::I64, args.len() as i64);
            let id = emitter.unrt_class_new.expect("unrt import required for classes");
            let new_ref = module.declare_func_in_func(id, builder.func);
            let res = builder.ins().call(new_ref, &[nptr, nlen, ptr, argc]);
            let obj = builder.inst_results(res)[0];
            emit_error_gate_regular(emitter, builder, module, obj);
            (obj, *ret)
        }
        TirExpr::MemberGet { receiver, member, ret } => {
            let (recv, recv_ty) = emit_expr(receiver, emitter, builder, module, f);
            let token = static_field_index(emitter, recv_ty, member.as_ref()).map(fast_field_name);
            let name: &[u8] = token.as_ref().map(|t| t.as_slice()).unwrap_or(member.as_bytes());
            let gv = embed_str_bytes(emitter, module, builder, name);
            let nptr = builder.ins().symbol_value(types::I64, gv);
            let nlen = builder.ins().iconst(types::I64, name.len() as i64);
            let id = emitter.unrt_member_get_v128.expect("unrt direct member get import required");
            let get_ref = module.declare_func_in_func(id, builder.func);
            let (tag, payload) = call_v128_parts(get_ref, &[recv, nptr, nlen], builder, module);
            emit_error_gate_word_regular(emitter, builder, module, tag, payload);
            (lane_to_ssa(payload, ret, builder), *ret)
        }
        TirExpr::MethodCall { receiver, member, args, ret } => {
            let (recv, recv_ty) = emit_expr(receiver, emitter, builder, module, f);
            // When the receiver's class and the method name are both known at
            // compile time, call the emitted native function directly. This
            // skips the `unrt_method_call` FFI, the registry name lookup and
            // the box/unbox round trip for arguments and the return value.
            // Only exact (class, name, arity) matches on scalar-returning
            // methods are eligible; anything else keeps the generic path.
            let direct = if emitter.mode == NativeMode::Obj {
                match recv_ty {
                    TirTy::Class(class_id) => emitter.fns.iter().enumerate().find_map(|(i, callee)| {
                        let first_ok = callee.params.first() == Some(&TirTy::Class(class_id));
                        let arity_ok = callee.params.len() == args.len() + 1;
                        let ret_ok = matches!(
                            callee.ret,
                            Some(TirTy::Int | TirTy::Float | TirTy::Bool)
                        );
                        if &callee.name == member.as_ref() && first_ok && arity_ok && ret_ok {
                            Some(i)
                        } else {
                            None
                        }
                    }),
                    _ => None,
                }
            } else {
                None
            };
            if let Some(index) = direct.and_then(|i| emitter.internal_fids.get(&i).copied()) {
                // Two-lane call: receiver first, then explicit arguments.
                let mut pairs: Vec<(cranelift_codegen::ir::Value, TirTy)> =
                    vec![(recv, TirTy::Obj)];
                for a in args {
                    pairs.push(emit_expr(a, emitter, builder, module, f));
                }
                let mut vals = Vec::with_capacity(pairs.len() * 2);
                for (v, ty) in pairs {
                    let tag = builder.ins().iconst(types::I64, v128_tag(&ty));
                    let lane = match ty {
                        TirTy::Float => builder.ins().bitcast(types::I64, MemFlagsData::new(), v),
                        TirTy::Bool => builder.ins().uextend(types::I64, v),
                        _ => v,
                    };
                    vals.push(tag);
                    vals.push(lane);
                }
                let mut call_result = None;
                if emitter.needs_frame {
                    if let (Some(push), Some(pop)) = (emitter.nrt_push_frame, emitter.nrt_pop_frame) {
                        let gv = embed_str_bytes(emitter, module, builder, f.name.as_bytes());
                        let np = builder.ins().symbol_value(types::I64, gv);
                        let nl = builder.ins().iconst(types::I64, f.name.as_bytes().len() as i64);
                        let (start, len) = emitter.current_span.unwrap_or((0, 0));
                        let s = builder.ins().iconst(types::I64, start as i64);
                        let l = builder.ins().iconst(types::I64, len as i64);
                        let push_ref = module.declare_func_in_func(push, builder.func);
                        let _ = builder.ins().call(push_ref, &[np, nl, s, l]);
                        let callee_ref = module.declare_func_in_func(index, builder.func);
                        let call = builder.ins().call(callee_ref, &vals);
                        // results[0] = tag lane, results[1] = payload lane.
                        call_result = Some(builder.inst_results(call)[1]);
                        let pop_ref = module.declare_func_in_func(pop, builder.func);
                        let _ = builder.ins().call(pop_ref, &[]);
                    }
                }
                let result = match call_result {
                    Some(v) => v,
                    None => {
                        let callee_ref = module.declare_func_in_func(index, builder.func);
                        let call = builder.ins().call(callee_ref, &vals);
                        builder.inst_results(call)[1]
                    }
                };
                // The returned payload lane is I64 bits; restore the SSA type
                // the surrounding scalar code expects.
                let result = lane_to_ssa(result, ret, builder);
                return (result, *ret);
            }
            let arg_vals: Vec<_> = args
                .iter()
                .map(|a| emit_expr(a, emitter, builder, module, f))
                .collect();
            let slot = builder.create_sized_stack_slot(
                cranelift_codegen::ir::StackSlotData::new(
                    cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                    (8 * arg_vals.len()) as u32,
                    8,
                ),
            );
            for (i, (v, ty)) in arg_vals.iter().enumerate() {
                let v = wrap_as_obj(*v, *ty, emitter, builder, module);
                let addr = builder.ins().stack_addr(types::I64, slot, (8 * i) as i32);
                builder.ins().store(cranelift_codegen::ir::MemFlagsData::new(), v, addr, 0);
            }
            // An indirect class-method call crosses a VM call boundary, so it
            // needs the same caller frame as a direct call. Keep it pushed on
            // the error path; pop only on success (the caught path's handler
            // clears the whole trace via `unrt_take_error`).
            let pushed = emitter.mode == NativeMode::Obj
                && emitter.needs_frame
                && emitter.nrt_push_frame.is_some()
                && emitter.nrt_pop_frame.is_some();
            if pushed {
                emit_call_frame(emitter, builder, module, f);
            }
            let gv = embed_str_bytes(emitter, module, builder, member.as_bytes());
            let nptr = builder.ins().symbol_value(types::I64, gv);
            let nlen = builder.ins().iconst(types::I64, member.as_bytes().len() as i64);
            let ptr = builder.ins().stack_addr(types::I64, slot, 0);
            let argc = builder.ins().iconst(types::I64, args.len() as i64);
            let id = emitter.unrt_method_call.expect("unrt import required for classes");
            let call_ref = module.declare_func_in_func(id, builder.func);
            let res = builder.ins().call(call_ref, &[recv, nptr, nlen, ptr, argc]);
            let obj = builder.inst_results(res)[0];
            emit_error_gate_regular(emitter, builder, module, obj);
            if pushed {
                let pop = emitter.nrt_pop_frame.expect("pop import");
                let pop_ref = module.declare_func_in_func(pop, builder.func);
                let _ = builder.ins().call(pop_ref, &[]);
            }
            let v = unbox_obj(obj, *ret, emitter, builder, module);
            (v, *ret)
        }
        TirExpr::Dict(entries) => {
            if entries.is_empty() {
                panic!("empty dict literal rejected by validator");
            }
            let slot_t = builder.create_sized_stack_slot(
                cranelift_codegen::ir::StackSlotData::new(
                    cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                    (16 * entries.len()) as u32,
                    8,
                ),
            );
            let mut key_ty = None;
            let mut elem_ty = None;
            for (i, (key, value)) in entries.iter().enumerate() {
                let (k_v, k_ty) = emit_expr(key, emitter, builder, module, f);
                if key_ty.is_none() {
                    key_ty = Some(k_ty);
                }
                let k_v = wrap_as_obj(k_v, k_ty, emitter, builder, module);
                let (v_v, v_ty) = emit_expr(value, emitter, builder, module, f);
                elem_ty = Some(match elem_ty {
                    None => v_ty,
                    Some(prev) if prev == v_ty => prev,
                    // Heterogeneous `dict[str, any]` stores boxed values.
                    Some(_) => TirTy::Obj,
                });
                let v_v = wrap_as_obj(v_v, v_ty, emitter, builder, module);
                let base = (16 * i) as i32;
                let addr = builder.ins().stack_addr(types::I64, slot_t, base);
                builder.ins().store(cranelift_codegen::ir::MemFlagsData::new(), k_v, addr, 0);
                let addr = builder.ins().stack_addr(types::I64, slot_t, base + 8);
                builder.ins().store(cranelift_codegen::ir::MemFlagsData::new(), v_v, addr, 0);
            }
            let key_ty = key_ty.expect("non-empty dict");
            let elem_ty = elem_ty.expect("non-empty dict");
            let ret_ty = match (key_ty, elem_ty) {
                (TirTy::Str, TirTy::Int) => TirTy::DictStrInt,
                (TirTy::Str, TirTy::Float) => TirTy::DictStrFloat,
                (TirTy::Int, TirTy::Int) => TirTy::DictIntInt,
                (k @ (TirTy::Str | TirTy::Int), v) => {
                    TirTy::DictGen(elem_of_tir(k), elem_of_tir(v))
                }
                _ => panic!("core dicts require str/int keys"),
            };
            let ptr = builder.ins().stack_addr(types::I64, slot_t, 0);
            let len = builder.ins().iconst(types::I64, entries.len() as i64);
            let from_id = emitter.unrt_dict_from_pairs.expect("unrt import required for dicts");
            let from_ref = module.declare_func_in_func(from_id, builder.func);
            let res = builder.ins().call(from_ref, &[ptr, len]);
            let obj = builder.inst_results(res)[0];
            (obj, ret_ty)
        }
        TirExpr::CastInt(inner) => {
            let (v, ty) = emit_expr(inner, emitter, builder, module, f);
            match ty {
                TirTy::Int => (v, TirTy::Int),
                TirTy::Float => (
                    builder.ins().fcvt_to_sint(types::I64, v),
                    TirTy::Int,
                ),
                _ => unreachable!(),
            }
        }
        TirExpr::CastFloat(inner) => {
            let (v, ty) = emit_expr(inner, emitter, builder, module, f);
            match ty {
                TirTy::Int => (
                    builder.ins().fcvt_from_sint(types::F64, v),
                    TirTy::Float,
                ),
                TirTy::Float => (v, TirTy::Float),
                _ => unreachable!(),
            }
        }
        TirExpr::Math(mf, args) => {
            let arg_vals: Vec<_> = args
                .iter()
                .map(|a| emit_expr(a, emitter, builder, module, f).0)
                .collect();
            let result = emit_math_inline(emitter, builder, module, *mf, &arg_vals);
            (result, TirTy::Float)
        }
        TirExpr::ListRepeat { value, len, ty } => {
            let (v, vty) = emit_expr(value, emitter, builder, module, f);
            let (n, nty) = emit_expr(len, emitter, builder, module, f);
            if nty != TirTy::Int {
                panic!("iter.array size must be int");
            }
            match ty {
                TirTy::ListInt => {
                    if vty != TirTy::Int {
                        panic!("iter.array int result with non-int value");
                    }
                    let id = emitter.unrt_list_repeat_int.expect("unrt import required for iter.array");
                    let fid = module.declare_func_in_func(id, builder.func);
                    let res = builder.ins().call(fid, &[v, n]);
                    (builder.inst_results(res)[0], TirTy::ListInt)
                }
                TirTy::ListFloat => {
                    if vty != TirTy::Float {
                        panic!("iter.array float result with non-float value");
                    }
                    let id = emitter.unrt_list_repeat_float.expect("unrt import required for iter.array");
                    let fid = module.declare_func_in_func(id, builder.func);
                    let res = builder.ins().call(fid, &[v, n]);
                    (builder.inst_results(res)[0], TirTy::ListFloat)
                }
                _ => unreachable!("iter.array element type"),
            }
        }
        TirExpr::NativeCallExpr { module: mod_name, member: member_name, args, ret } => {
            // W-2026-11-29-PERF-V9-FSTRING: TIR lowers each scalar f-string
            // piece to `types.str(<scalar>)`. For a statically Int piece the
            // plain bridge boxes the i64, walks the module/member match chain,
            // renders via `display`, allocates a second NObj, and brackets the
            // whole thing with a trace frame ??even though a tag-0 integer can
            // never raise. Emit its decimal rendering inline instead and reuse
            // the existing `unrt_str_from_bytes` ABI. The decision is made
            // before any code is emitted, so all other native calls (including
            // Float/Bool interpolations) keep the exact old path.
            if emitter.mode == NativeMode::Obj
                && mod_name.as_ref() == "types"
                && member_name.as_ref() == "str"
                && args.len() == 1
                && *ret == TirTy::Str
                && emitter.unrt_str_new.is_some()
                && tir_expr_static_int(&args[0], emitter)
            {
                let (v, _) = emit_expr(&args[0], emitter, builder, module, f);
                return (emit_int_to_str_fast(v, emitter, builder, module), TirTy::Str);
            }
            // `("str", "get")` is a leaf runtime index operation, like the
            // dedicated `ListGet` gate: pushing a call frame here would leave
            // two frames at an uncaught index error and make NRT dump an extra
            // `un: error trace` header that `un run` does not print. Skip the
            // frame so stdout stays byte-identical on both success and error.
            // No other member's frame behaviour changes.
            let str_index_leaf = mod_name.as_ref() == "str" && member_name.as_ref() == "get";
            if emitter.mode == NativeMode::Obj && emitter.needs_frame && !str_index_leaf {
                if let Some(push) = emitter.nrt_push_frame {
                    let gv = embed_str_bytes(emitter, module, builder, f.name.as_bytes());
                    let np = builder.ins().symbol_value(types::I64, gv);
                    let nl = builder.ins().iconst(types::I64, f.name.as_bytes().len() as i64);
                    let (start, len) = emitter.current_span.unwrap_or((0, 0));
                    let s = builder.ins().iconst(types::I64, start as i64);
                    let l = builder.ins().iconst(types::I64, len as i64);
                    let pr = module.declare_func_in_func(push, builder.func);
                    let _ = builder.ins().call(pr, &[np, nl, s, l]);
                }
            }
            let id = emitter
                .unrt_call_native
                .expect("unrt import required for native calls");
            let mod_gv = embed_str_bytes(emitter, module, builder, mod_name.as_bytes());
            let member_gv = embed_str_bytes(emitter, module, builder, member_name.as_bytes());
            let arg_count = args.len();
            let slot_data = cranelift_codegen::ir::StackSlotData::new(
                cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                (8 * arg_count) as u32,
                8,
            );
            let slot = builder.create_sized_stack_slot(slot_data);
            for (i, arg) in args.iter().enumerate() {
                let (v, vty) = emit_expr(arg, emitter, builder, module, f);
                let wrapped = wrap_as_obj(v, vty, emitter, builder, module);
                let addr = builder.ins().stack_addr(types::I64, slot, 8 * i as i32);
                builder.ins().store(cranelift_codegen::ir::MemFlagsData::new(), wrapped, addr, 0);
            }
            let sp = builder.ins().stack_addr(types::I64, slot, 0);
            let mod_ptr = builder.ins().symbol_value(types::I64, mod_gv);
            let mod_len = builder.ins().iconst(types::I64, mod_name.as_bytes().len() as i64);
            let member_ptr = builder.ins().symbol_value(types::I64, member_gv);
            let member_len = builder.ins().iconst(types::I64, member_name.as_bytes().len() as i64);
            let argc = builder.ins().iconst(types::I64, arg_count as i64);
            let call_ref = module.declare_func_in_func(id, builder.func);
            let res = builder.ins().call(call_ref, &[mod_ptr, mod_len, member_ptr, member_len, sp, argc]);
            let raw = builder.inst_results(res)[0];
            emit_error_gate(emitter, builder, module, raw);
            if emitter.mode == NativeMode::Obj && emitter.needs_frame && !str_index_leaf {
                if let Some(pop) = emitter.nrt_pop_frame {
                    let pr = module.declare_func_in_func(pop, builder.func);
                    let _ = builder.ins().call(pr, &[]);
                }
            }
            match ret {
                TirTy::Int => {
                    let ub = emitter.unrt_int_from_obj.expect("unrt import required to unbox ints");
                    let ub_ref = module.declare_func_in_func(ub, builder.func);
                    let r = builder.ins().call(ub_ref, &[raw]);
                    (builder.inst_results(r)[0], TirTy::Int)
                }
                TirTy::Float => {
                    let ub = emitter.unrt_float_from_obj.expect("unrt import required to unbox floats");
                    let ub_ref = module.declare_func_in_func(ub, builder.func);
                    let r = builder.ins().call(ub_ref, &[raw]);
                    (builder.inst_results(r)[0], TirTy::Float)
                }
                TirTy::Bool => {
                    let ub = emitter.unrt_bool_from_obj.expect("unrt import required to unbox bools");
                    let ub_ref = module.declare_func_in_func(ub, builder.func);
                    let r = builder.ins().call(ub_ref, &[raw]);
                    let ub_val = builder.inst_results(r)[0];
                    let narrowed = builder.ins().ireduce(types::I8, ub_val);
                    (narrowed, TirTy::Bool)
                }
                TirTy::Str => (raw, TirTy::Str),
                TirTy::Bytes => (raw, TirTy::Bytes),
                TirTy::Obj | TirTy::Class(_) => (raw, TirTy::Obj),
                // Tuple/set constructor and accessor dispatches return tagged
                // handles; keep their precise static type for later indexing.
                // The same applies to collections returned by native module
                // calls such as `re.find_all` -> list[str].
                TirTy::ListInt | TirTy::ListFloat | TirTy::ListLambda
                | TirTy::ListClass(_) | TirTy::ListGen(_)
                | TirTy::DictStrInt | TirTy::DictStrFloat | TirTy::DictIntInt
                | TirTy::DictGen(_, _) | TirTy::SetGen(_) | TirTy::TupleGen(_) => (raw, *ret),
                _ => unreachable!("unsupported bridged native call result"),
            }
        }
        TirExpr::Len(arg) => {
            let (arg_v, arg_ty) = emit_expr(arg, emitter, builder, module, f);
            // `unrt_len` always boxes the result as an object, which forces an
            // error gate + unbox round trip at every call site. For a
            // statically typed list `unrt_list_len` returns the raw i64 length
            // directly; the handle is a list by construction, so no error gate
            // is needed. Both the standalone NRT and the `--embed` VM bridge
            // export this symbol with the same signature.
            if matches!(
                arg_ty,
                TirTy::ListInt
                    | TirTy::ListFloat
                    | TirTy::ListClass(_)
                    | TirTy::ListLambda
                    | TirTy::ListGen(_)
            ) {
                let id = emitter.unrt_list_len.expect("unrt list-len import required");
                let len_ref = module.declare_func_in_func(id, builder.func);
                let res = builder.ins().call(len_ref, &[arg_v]);
                return (builder.inst_results(res)[0], TirTy::Int);
            }
            let id = emitter.unrt_len.expect("unrt import required for len()");
            let len_ref = module.declare_func_in_func(id, builder.func);
            let res = builder.ins().call(len_ref, &[arg_v]);
            let raw = builder.inst_results(res)[0];
            emit_error_gate_regular(emitter, builder, module, raw);
            let ub_ref = module.declare_func_in_func(emitter.unrt_int_from_obj.expect("unrt import required for int unbox"), builder.func);
            let res = builder.ins().call(ub_ref, &[raw]);
            (builder.inst_results(res)[0], TirTy::Int)
        }
        TirExpr::ListPop(receiver) => {
            let (list_v, lty) = emit_expr(receiver, emitter, builder, module, f);
            let id = emitter.unrt_list_pop_v128.expect("unrt direct list pop import required");
            let pop_ref = module.declare_func_in_func(id, builder.func);
            let (tag, payload) = call_v128_parts(pop_ref, &[list_v], builder, module);
            emit_error_gate_word_regular(emitter, builder, module, tag, payload);
            let elem_ty = list_elem_ty(&lty);
            (lane_to_ssa(payload, &elem_ty, builder), elem_ty)
        }
        TirExpr::ListPopAt(receiver, index) => {
            let (list_v, lty) = emit_expr(receiver, emitter, builder, module, f);
            let (idx_v, ity) = emit_expr(index, emitter, builder, module, f);
            if ity != TirTy::Int {
                panic!("list index must be int");
            }
            let id = emitter.unrt_list_pop_at.expect("unrt import required for list.pop");
            let pop_ref = module.declare_func_in_func(id, builder.func);
            let res = builder.ins().call(pop_ref, &[list_v, idx_v]);
            let raw = builder.inst_results(res)[0];
            emit_error_gate_regular(emitter, builder, module, raw);
            list_elem_unbox(lty, emitter, builder, module, raw)
        }
        TirExpr::ListContains(receiver, item) => {
            let (list_v, _) = emit_expr(receiver, emitter, builder, module, f);
            let (arg_v, arg_ty) = emit_expr(item, emitter, builder, module, f);
            let obj = wrap_as_obj(arg_v, arg_ty, emitter, builder, module);
            let id = emitter.unrt_list_contains.expect("unrt import required for list.contains");
            let contains_ref = module.declare_func_in_func(id, builder.func);
            let res = builder.ins().call(contains_ref, &[list_v, obj]);
            let raw = builder.inst_results(res)[0];
            let raw8 = builder.ins().ireduce(types::I8, raw);
            (raw8, TirTy::Bool)
        }
        TirExpr::ListIndexOf(receiver, item) => {
            let (list_v, _) = emit_expr(receiver, emitter, builder, module, f);
            let (arg_v, arg_ty) = emit_expr(item, emitter, builder, module, f);
            let obj = wrap_as_obj(arg_v, arg_ty, emitter, builder, module);
            let id = emitter.unrt_list_index_of.expect("unrt import required for list.index_of");
            let index_of_ref = module.declare_func_in_func(id, builder.func);
            let res = builder.ins().call(index_of_ref, &[list_v, obj]);
            let raw = builder.inst_results(res)[0];
            (raw, TirTy::Int)
        }
        TirExpr::ListRemove(receiver, item) => {
            let (list_v, _) = emit_expr(receiver, emitter, builder, module, f);
            let (arg_v, arg_ty) = emit_expr(item, emitter, builder, module, f);
            let obj = wrap_as_obj(arg_v, arg_ty, emitter, builder, module);
            // `unrt_list_index_of` + `unrt_list_pop_at` reproduce the VM's
            // `list.remove(value)`: first equal element removed, Bool returned.
            let index_id = emitter.unrt_list_index_of.expect("unrt import required for list.remove");
            let index_ref = module.declare_func_in_func(index_id, builder.func);
            let idx_res = builder.ins().call(index_ref, &[list_v, obj]);
            let idx = builder.inst_results(idx_res)[0];
            let minus_one = builder.ins().iconst(types::I64, -1);
            let found = builder.ins().icmp(IntCC::NotEqual, idx, minus_one);
            let pop_blk = builder.create_block();
            let skip_blk = builder.create_block();
            let merge_blk = builder.create_block();
            let result = builder.append_block_param(merge_blk, types::I8);
            builder.ins().brif(found, pop_blk, &[], skip_blk, &[]);
            builder.switch_to_block(pop_blk);
            let pop_id = emitter.unrt_list_pop_at.expect("unrt import required for list.remove");
            let pop_ref = module.declare_func_in_func(pop_id, builder.func);
            let _ = builder.ins().call(pop_ref, &[list_v, idx]);
            let one = builder.ins().iconst(types::I8, 1);
            builder.ins().jump(merge_blk, &[one.into()]);
            builder.seal_block(pop_blk);
            builder.switch_to_block(skip_blk);
            let zero = builder.ins().iconst(types::I8, 0);
            builder.ins().jump(merge_blk, &[zero.into()]);
            builder.seal_block(skip_blk);
            builder.seal_block(merge_blk);
            builder.switch_to_block(merge_blk);
            (result, TirTy::Bool)
        }
        TirExpr::DictKeys(receiver) | TirExpr::DictValues(receiver) => {
            let (dict_v, dty) = emit_expr(receiver, emitter, builder, module, f);
            let keys = matches!(expr, TirExpr::DictKeys(_));
            let elem = match dty {
                TirTy::DictStrInt | TirTy::DictStrFloat => crate::tir::ObjElem::Str,
                TirTy::DictIntInt => crate::tir::ObjElem::Int,
                TirTy::DictGen(k, v) => if keys { k } else { v },
                _ => panic!("dict.keys/values requires a dict"),
            };
            let id = if keys { emitter.unrt_dict_keys } else { emitter.unrt_dict_values }
                .expect("unrt import required for dict.keys/values");
            let call_ref = module.declare_func_in_func(id, builder.func);
            let res = builder.ins().call(call_ref, &[dict_v]);
            let raw = builder.inst_results(res)[0];
            emit_error_gate_regular(emitter, builder, module, raw);
            (raw, TirTy::ListGen(elem))
        }
        TirExpr::DictGet(target, key) => {
            let (dict_v, dty) = emit_expr(target, emitter, builder, module, f);
            let (key_v, kty) = emit_expr(key, emitter, builder, module, f);
            if kty != TirTy::Str && kty != TirTy::Int {
                panic!("dict key must be str or int");
            }
            // Fast path for `dict[int, int]` with an int key: the new NRT ABI
            // returns the raw i64 value and reports failures through an
            // out-parameter, avoiding key boxing + result unboxing + the
            // generic getter FFI (3 calls saved on the success path).
            if dty == TirTy::DictIntInt && kty == TirTy::Int {
                if let Some(get_id) = emitter.unrt_dict_get_int {
                    let slot = builder.create_sized_stack_slot(
                        cranelift_codegen::ir::StackSlotData::new(
                            cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
                            8,
                            8,
                        ),
                    );
                    let zero = builder.ins().iconst(types::I64, 0);
                    let err_addr = builder.ins().stack_addr(types::I64, slot, 0);
                    builder.ins().store(MemFlagsData::new(), zero, err_addr, 0);
                    let get_ref = module.declare_func_in_func(get_id, builder.func);
                    let res = builder.ins().call(get_ref, &[dict_v, key_v, err_addr]);
                    let value = builder.inst_results(res)[0];
                    let err_val = builder.ins().load(types::I64, MemFlagsData::new(), err_addr, 0);
                    let nonzero = builder.ins().icmp(IntCC::NotEqual, err_val, zero);
                    let err_blk = builder.create_block();
                    let ok_blk = builder.create_block();
                    builder.ins().brif(nonzero, err_blk, &[], ok_blk, &[]);
                    builder.switch_to_block(err_blk);
                    emit_error_gate_regular(emitter, builder, module, err_val);
                    // `emit_error_gate_regular` either jumps to a catch handler
                    // or traps; if it somehow falls through, merge into `ok_blk`.
                    builder.ins().jump(ok_blk, &[]);
                    builder.seal_block(err_blk);
                    builder.seal_block(ok_blk);
                    builder.switch_to_block(ok_blk);
                    return (value, TirTy::Int);
                }
            }
            let get_id = emitter.unrt_dict_get_v128.expect("unrt direct dict get import required");
            let get_ref = module.declare_func_in_func(get_id, builder.func);
            let [ktag, kpayload] = ssa_to_word(key_v, &kty, builder);
            let (tag, payload) = call_v128_parts(get_ref, &[dict_v, ktag, kpayload], builder, module);
            emit_error_gate_word_regular(emitter, builder, module, tag, payload);
            let vty = match dty {
                TirTy::DictStrInt | TirTy::DictIntInt => TirTy::Int,
                TirTy::DictStrFloat => TirTy::Float,
                TirTy::DictGen(_, elem) => tir_of_elem(elem),
                _ => panic!("indexing requires a dict with str/int keys"),
            };
            (lane_to_ssa(payload, &vty, builder), vty)
        }
        TirExpr::ListGet(target, index) => {
            let (list_v, lty) = emit_expr(target, emitter, builder, module, f);
            let (idx_v, ity) = emit_expr(index, emitter, builder, module, f);
            if ity != TirTy::Int {
                panic!("list index must be int");
            }
            if lty == TirTy::ListInt {
                // `unrt_list_get_int` signals out-of-range through a pending
                // error (not a return handle), so a raw call would let a plain
                // exe print 0 where `un run` errors. Keep the raw fast path
                // only when bounds are statically checked; otherwise use the
                // boxed `unrt_list_get` + error gate so span/traceback stay
                // byte-identical with `un run`.
                let len_id = emitter.unrt_list_len.expect("unrt list-len import required");
                let len_ref = module.declare_func_in_func(len_id, builder.func);
                let len_res = builder.ins().call(len_ref, &[list_v]);
                let len = builder.inst_results(len_res)[0];
                let neg_len = builder.ins().ineg(len);
                let ge_neg = builder.ins().icmp(IntCC::SignedGreaterThanOrEqual, idx_v, neg_len);
                let lt_len = builder.ins().icmp(IntCC::SignedLessThan, idx_v, len);
                let in_bounds = builder.ins().band(ge_neg, lt_len);
                let fast_blk = builder.create_block();
                let oob_blk = builder.create_block();
                let merge_blk = builder.create_block();
                let merge_val = builder.append_block_param(merge_blk, types::I64);
                builder.ins().brif(in_bounds, fast_blk, &[], oob_blk, &[]);
                // In-bounds: raw i64 read (no pending error possible).
                builder.switch_to_block(fast_blk);
                let id = emitter.unrt_list_get_int.expect("unrt int-list import required");
                let f_ref = module.declare_func_in_func(id, builder.func);
                let res = builder.ins().call(f_ref, &[list_v, idx_v]);
                let fast_val = builder.inst_results(res)[0];
                builder.ins().jump(merge_blk, &[fast_val.into()]);
                builder.seal_block(fast_blk);
                // Out-of-range: boxed read returns an error handle that the
                // regular gate routes through the same span/catch/trace code.
                builder.switch_to_block(oob_blk);
                let get_id = emitter.unrt_list_get_v128.expect("unrt direct list get import required");
                let get_ref = module.declare_func_in_func(get_id, builder.func);
                let (err_tag, err_obj) = call_v128_parts(get_ref, &[list_v, idx_v], builder, module);
                emit_error_gate_word_regular(emitter, builder, module, err_tag, err_obj);
                // The gate either traps or jumps to a handler; this jump only
                // keeps the CFG well-formed for the (unreachable) fall-through.
                let zero = builder.ins().iconst(types::I64, 0);
                builder.ins().jump(merge_blk, &[zero.into()]);
                builder.seal_block(oob_blk);
                builder.switch_to_block(merge_blk);
                return (merge_val, TirTy::Int);
            }
            let get_id = emitter.unrt_list_get_v128.expect("unrt direct list get import required");
            let get_ref = module.declare_func_in_func(get_id, builder.func);
            let (tag, raw) = call_v128_parts(get_ref, &[list_v, idx_v], builder, module);
            emit_error_gate_word_regular(emitter, builder, module, tag, raw);
            let elem_ty = list_elem_ty(&lty);
            (lane_to_ssa(raw, &elem_ty, builder), elem_ty)
        }
        TirExpr::Bool(v) => (builder.ins().iconst(types::I8, *v as i64), TirTy::Bool),
        TirExpr::Local(slot) => {
            let var = emitter.vars[*slot as usize];
            (builder.use_var(var), emitter.local_tys[*slot as usize])
        }
        TirExpr::Promote(inner) => {
            let (v, inner_ty) = emit_expr(inner, emitter, builder, module, f);
            debug_assert_eq!(inner_ty, TirTy::Int);
            (builder.ins().fcvt_from_sint(types::F64, v), TirTy::Float)
        }
        TirExpr::Select { cond, then_expr, else_expr } => {
            let (cond_v, _) = emit_expr(cond, emitter, builder, module, f);
            let (t_v, t_ty) = emit_expr(then_expr, emitter, builder, module, f);
            let (e_v, _) = emit_expr(else_expr, emitter, builder, module, f);
            (builder.ins().select(cond_v, t_v, e_v), t_ty)
        }
        TirExpr::Un(op, inner) => {
            let (value, ty) = emit_expr(inner, emitter, builder, module, f);
            match op {
                TirUnOp::Neg if ty == TirTy::Obj => {
                    let id = emitter.unrt_dyn_un.expect("dynamic dispatch import required");
                    let fref = module.declare_func_in_func(id, builder.func);
                    let code = builder.ins().iconst(types::I64, 0);
                    let res = builder.ins().call(fref, &[code, value]);
                    let obj = builder.inst_results(res)[0];
                    emit_error_gate(emitter, builder, module, obj);
                    (obj, TirTy::Obj)
                }
                TirUnOp::Neg => match ty {
                    TirTy::Int => (builder.ins().ineg(value), TirTy::Int),
                    TirTy::Float => (builder.ins().fneg(value), TirTy::Float),
                    TirTy::Str => unreachable!("validator forbids neg of str"),
                    TirTy::Bytes => unreachable!("validator forbids neg of bytes"),
                    TirTy::ListInt | TirTy::ListFloat | TirTy::ListClass(_) | TirTy::DictStrInt | TirTy::DictStrFloat | TirTy::DictIntInt | TirTy::Class(_) | TirTy::ErrorObj | TirTy::Lambda(_) | TirTy::ListLambda | TirTy::Obj | TirTy::ListGen(_) | TirTy::DictGen(_, _) | TirTy::SetGen(_) | TirTy::TupleGen(_) => {
                        unreachable!("validator forbids neg of collection")
                    }
                    TirTy::Bool => unreachable!("validator forbids neg of bool"),
                },
                TirUnOp::Not => match ty {
                    TirTy::Bool | TirTy::Int => {
                        let one = match ty {
                            TirTy::Bool => builder.ins().iconst(types::I8, 1),
                            _ => builder.ins().iconst(types::I64, 1),
                        };
                        (builder.ins().bxor(value, one), ty)
                    }
                    TirTy::Float => unreachable!("validator forbids not of float"),
                    TirTy::Str => unreachable!("validator forbids not of str"),
                    TirTy::Bytes => unreachable!("validator forbids not of bytes"),
                    TirTy::ListInt | TirTy::ListFloat | TirTy::ListClass(_) | TirTy::DictStrInt | TirTy::DictStrFloat | TirTy::DictIntInt | TirTy::Class(_) | TirTy::ErrorObj | TirTy::Lambda(_) | TirTy::ListLambda | TirTy::Obj | TirTy::ListGen(_) | TirTy::DictGen(_, _) | TirTy::SetGen(_) | TirTy::TupleGen(_) => {
                        unreachable!("validator forbids not of collection")
                    }
                },
            }
        }
        TirExpr::Bin(op, lhs, rhs) => {
            // A field read has no side effects, so an identical `self.x` on
            // both sides of an operator only needs one NRT lookup. This is
            // deliberately restricted to structurally equal `MemberGet` pairs
            // emitted back-to-back, where no mutation can happen in between.
            if let (
                TirExpr::MemberGet { receiver: r1, member: m1, .. },
                TirExpr::MemberGet { receiver: r2, member: m2, .. },
            ) = (&**lhs, &**rhs)
            {
                if m1 == m2 && format!("{r1:?}") == format!("{r2:?}") {
                    let (a, a_ty) = emit_expr(lhs, emitter, builder, module, f);
                    return emit_binop(*op, a, a_ty, a, a_ty, emitter, builder, module);
                }
            }
            let (a, a_ty) = emit_expr(lhs, emitter, builder, module, f);
            let (b, b_ty) = emit_expr(rhs, emitter, builder, module, f);
            emit_binop(*op, a, a_ty, b, b_ty, emitter, builder, module)
        }
        TirExpr::Cmp(op, lhs, rhs) => {
            // W-2026-11-29-PERF-V10-STREQ: a comparison against a statically
            // known ASCII 1-char literal reads the other Str operand's NRT
            // bytes directly. This removes both FFI calls from the hot path:
            // `unrt_str_from_bytes` (materializing the literal) and
            // `unrt_obj_eq` (comparing it). Ordering comparisons, non-ASCII /
            // multi-byte literals and non-Str operands keep the original path.
            if emitter.mode == NativeMode::Obj && matches!(*op, TirCmp::Eq | TirCmp::Ne) {
                let lhs_lit = as_str_literal(lhs);
                let rhs_lit = as_str_literal(rhs);
                let picked = lhs_lit.or(rhs_lit).filter(|s| s.len() == 1 && s.is_ascii());
                if let Some(lit) = picked {
                    let lit_is_lhs = lhs_lit.is_some();
                    let (other_expr, lit_expr) = if lit_is_lhs { (&**rhs, &**lhs) } else { (&**lhs, &**rhs) };
                    let (value, ty) = emit_expr(other_expr, emitter, builder, module, f);
                    if ty == TirTy::Str {
                        return emit_cmp_str_ascii1(*op, value, lit.as_bytes()[0], emitter, builder, module);
                    }
                    // Unexpected non-Str operand: rebuild the pure literal and
                    // defer to the generic FFI path with the original order.
                    let (literal, literal_ty) = emit_expr(lit_expr, emitter, builder, module, f);
                    return if lit_is_lhs {
                        emit_cmp(*op, literal, literal_ty, value, ty, emitter, builder, module)
                    } else {
                        emit_cmp(*op, value, ty, literal, literal_ty, emitter, builder, module)
                    };
                }
            }
            let (a, a_ty) = emit_expr(lhs, emitter, builder, module, f);
            let (b, b_ty) = emit_expr(rhs, emitter, builder, module, f);
            emit_cmp(*op, a, a_ty, b, b_ty, emitter, builder, module)
        }
        TirExpr::Call(index, args) => {
            let callee_index = *index as usize;
            let calleefid = emitter.internal_fids[&callee_index];
            let callee_ret = emitter.fns[callee_index].ret;
            let param_tys = emitter.fns[callee_index].params.clone();
            // Two-lane call: (tag, payload) per parameter.
            let mut arg_vals = Vec::with_capacity(args.len() * 2);
            for (arg, param_ty) in args.iter().zip(param_tys.iter()) {
                let (v, ty) = emit_expr(arg, emitter, builder, module, f);
                let v = coerce_value(v, ty, *param_ty, emitter, builder, module);
                let lane = match param_ty {
                    TirTy::Float => builder.ins().bitcast(types::I64, MemFlagsData::new(), v),
                    TirTy::Bool => builder.ins().uextend(types::I64, v),
                    _ => v,
                };
                arg_vals.push(builder.ins().iconst(types::I64, v128_tag(param_ty)));
                arg_vals.push(lane);
            }
            let callee_propagates = emitter.mode == NativeMode::Obj
                && emitter.propagate_targets.contains(&callee_index);
            // Record the call site so a deeper error can print a trace frame.
            // Error-free functions never contribute an observable frame, so
            // skip the two FFI round trips entirely for them.
            let pushed = emitter.mode == NativeMode::Obj
                && emitter.needs_frame
                && emitter.nrt_push_frame.is_some()
                && emitter.nrt_pop_frame.is_some();
            if pushed {
                let push = emitter.nrt_push_frame.expect("push import");
                let gv = embed_str_bytes(emitter, module, builder, f.name.as_bytes());
                let np = builder.ins().symbol_value(types::I64, gv);
                let nl = builder.ins().iconst(types::I64, f.name.as_bytes().len() as i64);
                let (start, len) = emitter.current_span.unwrap_or((0, 0));
                let s = builder.ins().iconst(types::I64, start as i64);
                let l = builder.ins().iconst(types::I64, len as i64);
                let push_ref = module.declare_func_in_func(push, builder.func);
                let _ = builder.ins().call(push_ref, &[np, nl, s, l]);
            }
            let call = {
                let callee_ref = module.declare_func_in_func(calleefid, builder.func);
                builder.ins().call(callee_ref, &arg_vals)
            };
            let mut results = builder.inst_results(call).to_vec();

            if emitter.mode == NativeMode::Obj {
                if callee_propagates {
                    let flag = results.pop().expect("propagating callee returns error flag");
                    let zero64 = builder.ins().iconst(types::I64, 0);
                    let has_error = builder.ins().icmp(IntCC::NotEqual, flag, zero64);
                    let ok_blk = builder.create_block();
                    let err_blk = builder.create_block();
                    builder.ins().brif(has_error, err_blk, &[], ok_blk, &[]);
                    builder.seal_block(ok_blk);
                    builder.seal_block(err_blk);

                    builder.switch_to_block(err_blk);
                    let swallow = emitter.defer_swallow.filter(|(_, depth, _)| {
                        emitter.active_handlers.len() <= *depth
                    });
                    match swallow {
                        Some((swallow_blk, _, clear_error)) => {
                            // A defer that calls a throwing function swallows
                            // the propagated error just like a local raise.
                            if pushed {
                                let pop = emitter.nrt_pop_frame.expect("pop import");
                                let pop_ref = module.declare_func_in_func(pop, builder.func);
                                let _ = builder.ins().call(pop_ref, &[]);
                            }
                            if clear_error {
                                let tid = emitter.unrt_take_error.expect("unrt import required");
                                let r = module.declare_func_in_func(tid, builder.func);
                                let _ = builder.ins().call(r, &[]);
                            }
                            builder.ins().jump(swallow_blk, &[]);
                        }
                        None => match emitter.active_handlers.last().copied() {
                            Some(handler) => {
                                // A caught error pops this call frame; the handler's
                                // `unrt_take_error` clears the trace anyway.
                                if pushed {
                                    let pop = emitter.nrt_pop_frame.expect("pop import");
                                    let pop_ref = module.declare_func_in_func(pop, builder.func);
                                    let _ = builder.ins().call(pop_ref, &[]);
                                }
                                builder.ins().jump(handler, &[]);
                            }
                            None => {
                                // On further propagation keep the frame pushed so
                                // the final uncaught traceback matches the old
                                // dump-inside-callee output byte for byte.
                                builder.ins().jump(emitter.error_route_blk, &[]);
                            }
                        },
                    }

                    builder.switch_to_block(ok_blk);
                    if pushed {
                        let pop = emitter.nrt_pop_frame.expect("pop import");
                        let pop_ref = module.declare_func_in_func(pop, builder.func);
                        let _ = builder.ins().call(pop_ref, &[]);
                    }
                    // results[0] is the tag lane; results[1] is the payload.
                    return match callee_ret {
                        Some(t) => (lane_to_ssa(results[1], &t, builder), t),
                        None => (builder.ins().iconst(types::I8, 0), TirTy::Bool),
                    };
                }
                if pushed {
                    let pop = emitter.nrt_pop_frame.expect("pop import");
                    let pop_ref = module.declare_func_in_func(pop, builder.func);
                    let _ = builder.ins().call(pop_ref, &[]);
                }
                return match callee_ret {
                    Some(t) => (lane_to_ssa(results[1], &t, builder), t),
                    None => (builder.ins().iconst(types::I8, 0), TirTy::Bool),
                };
            }
            let bail = results[results.len() - 1];
            let zero = builder.ins().iconst(types::I8, 0);
            let not_bailed = builder.ins().icmp(IntCC::Equal, bail, zero);
            let cont_blk = builder.create_block();
            let bail_blk = emitter.bail_blk;
            builder.ins().brif(not_bailed, cont_blk, &[], bail_blk, &[]);
            builder.seal_block(cont_blk);
            builder.switch_to_block(cont_blk);
            match callee_ret {
                Some(t) => (lane_to_ssa(results[1], &t, builder), t),
                None => (zero, TirTy::Bool),
            }
        }
    }
}

/// Op codes for `unrt_dyn_bin`. Keep in lockstep with `nrt/src/dynops.rs`.
fn dyn_bin_code(op: TirBinOp) -> i64 {
    match op {
        TirBinOp::Add => 0,
        TirBinOp::Sub => 1,
        TirBinOp::Mul => 2,
        TirBinOp::Div => 3,
        TirBinOp::IDiv => 4,
        TirBinOp::Mod => 5,
        TirBinOp::BAnd => 6,
        TirBinOp::BOr => 7,
        TirBinOp::BXor => 8,
        TirBinOp::Shl => 9,
        TirBinOp::Shr => 10,
    }
}

fn dyn_cmp_code(op: TirCmp) -> i64 {
    match op {
        TirCmp::Lt => 20,
        TirCmp::Le => 21,
        TirCmp::Gt => 22,
        TirCmp::Ge => 23,
        TirCmp::Eq => 24,
        TirCmp::Ne => 25,
    }
}

/// Box scalar operands, dispatch through NRT, and leave the tagged result boxed.
fn emit_dyn_bin<M: Module>(
    code: i64,
    a: cranelift_codegen::ir::Value,
    a_ty: TirTy,
    b: cranelift_codegen::ir::Value,
    b_ty: TirTy,
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
) -> cranelift_codegen::ir::Value {
    let id = emitter.unrt_dyn_bin.expect("dynamic dispatch import required");
    let fref = module.declare_func_in_func(id, builder.func);
    let op = builder.ins().iconst(types::I64, code);
    let a = wrap_as_obj(a, a_ty, emitter, builder, module);
    let b = wrap_as_obj(b, b_ty, emitter, builder, module);
    let res = builder.ins().call(fref, &[op, a, b]);
    let obj = builder.inst_results(res)[0];
    emit_error_gate(emitter, builder, module, obj);
    obj
}

/// Coerce a value across the scalar/dynamic boundary. `TirTy::Obj` values are
/// already boxed NObj handles, so only Int/Float/Bool need boxing/unboxing.
fn coerce_value<M: Module>(
    v: cranelift_codegen::ir::Value,
    from: TirTy,
    to: TirTy,
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
) -> cranelift_codegen::ir::Value {
    if from == to {
        return v;
    }
    if to == TirTy::Obj && matches!(from, TirTy::Int | TirTy::Float | TirTy::Bool) {
        wrap_as_obj(v, from, emitter, builder, module)
    } else if from == TirTy::Obj && matches!(to, TirTy::Int | TirTy::Float | TirTy::Bool) {
        unbox_obj(v, to, emitter, builder, module)
    } else {
        v
    }
}

fn emit_binop<M: Module>(
    op: TirBinOp,
    a: cranelift_codegen::ir::Value,
    a_ty: TirTy,
    b: cranelift_codegen::ir::Value,
    b_ty: TirTy,
    emitter: &mut FnEmit,
    builder: &mut FunctionBuilder,
    module: &mut M,
) -> (cranelift_codegen::ir::Value, TirTy) {
    // Dynamic values must be checked before Str: a Str operand paired with an
    // `any` operand still goes through tag-based dispatch.
    if a_ty == TirTy::Obj || b_ty == TirTy::Obj {
        let obj = emit_dyn_bin(dyn_bin_code(op), a, a_ty, b, b_ty, emitter, builder, module);
        return (obj, TirTy::Obj);
    }
    match op {
        TirBinOp::Add if a_ty == TirTy::Str && b_ty == TirTy::Str => {
            let id = emitter.unrt_str_cat_v128.expect("unrt direct str concat import required");
            let cat_ref = module.declare_func_in_func(id, builder.func);
            let [atag, apayload] = ssa_to_word(a, &a_ty, builder);
            let [btag, bpayload] = ssa_to_word(b, &b_ty, builder);
            let obj = call_v128_value(
                cat_ref, &[atag, apayload, btag, bpayload], &TirTy::Str, builder, module,
            );
            (obj, TirTy::Str)
        }
        TirBinOp::Add => match (a_ty, b_ty) {
            (TirTy::Int, TirTy::Int) => (builder.ins().iadd(a, b), TirTy::Int),
            (TirTy::Float, TirTy::Float) => (builder.ins().fadd(a, b), TirTy::Float),
            (TirTy::Int, TirTy::Float) | (TirTy::Float, TirTy::Int) => {
                let a = ensure_float(a, a_ty, builder);
                let b = ensure_float(b, b_ty, builder);
                (builder.ins().fadd(a, b), TirTy::Float)
            }
            (TirTy::Str, _) | (_, TirTy::Str) => unreachable!("mixed Str arithmetic rejected by validator"),
            _ => unreachable!("bool add rejected by validator"),
        },
        TirBinOp::Sub => match (a_ty, b_ty) {
            (TirTy::Int, TirTy::Int) => (builder.ins().isub(a, b), TirTy::Int),
            (TirTy::Float, TirTy::Float) => (builder.ins().fsub(a, b), TirTy::Float),
            (TirTy::Int, TirTy::Float) | (TirTy::Float, TirTy::Int) => {
                let a = ensure_float(a, a_ty, builder);
                let b = ensure_float(b, b_ty, builder);
                (builder.ins().fsub(a, b), TirTy::Float)
            }
            _ => unreachable!(),
        },
        TirBinOp::Mul => match (a_ty, b_ty) {
            (TirTy::Int, TirTy::Int) => (builder.ins().imul(a, b), TirTy::Int),
            (TirTy::Float, TirTy::Float) => (builder.ins().fmul(a, b), TirTy::Float),
            (TirTy::Int, TirTy::Float) | (TirTy::Float, TirTy::Int) => {
                let a = ensure_float(a, a_ty, builder);
                let b = ensure_float(b, b_ty, builder);
                (builder.ins().fmul(a, b), TirTy::Float)
            }
            _ => unreachable!(),
        },
        TirBinOp::Div => {
            if a_ty == TirTy::Int && b_ty == TirTy::Int {
                emit_int_zero_guard(emitter, builder, module, b);
                let a = builder.ins().fcvt_from_sint(types::F64, a);
                let b = builder.ins().fcvt_from_sint(types::F64, b);
                return (builder.ins().fdiv(a, b), TirTy::Float);
            }
            let a = ensure_float(a, a_ty, builder);
            let b = ensure_float(b, b_ty, builder);
            (builder.ins().fdiv(a, b), TirTy::Float)
        }
        TirBinOp::IDiv => {
            emit_int_zero_guard(emitter, builder, module, b);
            let minus_one = builder.ins().iconst(types::I64, -1);
            let is_m1 = builder.ins().icmp(IntCC::Equal, b, minus_one);
            let one = builder.ins().iconst(types::I64, 1);
            let int_min = builder.ins().iconst(types::I64, i64::MIN);
            let b_safe = builder.ins().select(is_m1, one, b);
            let q = builder.ins().sdiv(a, b_safe);
            let a_int_min = int_min;
            let a_is_min = builder.ins().icmp(IntCC::Equal, a, a_int_min);
            let neg_a = builder.ins().ineg(a);            let m1_res = builder.ins().select(a_is_min, int_min, neg_a);
            let wrapped = builder.ins().select(is_m1, m1_res, q);
            return (wrapped, TirTy::Int);
        }
        TirBinOp::Mod => {
            if a_ty == TirTy::Int && b_ty == TirTy::Int {
                emit_mod_zero_guard(emitter, builder, module, b);
                let minus_one = builder.ins().iconst(types::I64, -1);
                let is_m1 = builder.ins().icmp(IntCC::Equal, b, minus_one);
                let one = builder.ins().iconst(types::I64, 1);
                let b_safe = builder.ins().select(is_m1, one, b);
                let zero_v = builder.ins().iconst(types::I64, 0);
                let rem = builder.ins().srem(a, b_safe);
                let result = builder.ins().select(is_m1, zero_v, rem);
                return (result, TirTy::Int);
            }
            // Float (and mixed) `%` matches the VM's Rust `f64` remainder:
            // the sign follows the dividend and a zero divisor yields NaN
            // rather than a runtime error. `a - trunc(a/b)*b` is fmod without
            // a new C ABI symbol. `fmod(x, ±inf) == x` for finite x needs an
            // override because `0 * inf` would otherwise poison the formula.
            let a = ensure_float(a, a_ty, builder);
            let b = ensure_float(b, b_ty, builder);
            let q = builder.ins().fdiv(a, b);
            let truncated = builder.ins().trunc(q);
            let product = builder.ins().fmul(truncated, b);
            let rem = builder.ins().fsub(a, product);
            let inf = builder.ins().f64const(Ieee64::with_float(f64::INFINITY));
            let max = builder.ins().f64const(Ieee64::with_float(f64::MAX));
            let abs_b = builder.ins().fabs(b);
            let abs_a = builder.ins().fabs(a);
            let b_is_inf = builder.ins().fcmp(FloatCC::Equal, abs_b, inf);
            let a_in_range = builder.ins().fcmp(FloatCC::LessThanOrEqual, abs_a, max);
            let use_dividend = builder.ins().band(b_is_inf, a_in_range);
            let result = builder.ins().select(use_dividend, a, rem);
            (result, TirTy::Float)
        }
        TirBinOp::BAnd => match (a_ty, b_ty) {
            (TirTy::Int, TirTy::Int) => (builder.ins().band(a, b), TirTy::Int),
            (TirTy::Bool, TirTy::Bool) => (builder.ins().band(a, b), TirTy::Bool),
            _ => unreachable!(),
        },
        TirBinOp::BOr => match (a_ty, b_ty) {
            (TirTy::Int, TirTy::Int) => (builder.ins().bor(a, b), TirTy::Int),
            (TirTy::Bool, TirTy::Bool) => (builder.ins().bor(a, b), TirTy::Bool),
            _ => unreachable!(),
        },
        TirBinOp::BXor => match (a_ty, b_ty) {
            (TirTy::Int, TirTy::Int) => (builder.ins().bxor(a, b), TirTy::Int),
            (TirTy::Bool, TirTy::Bool) => (builder.ins().bxor(a, b), TirTy::Bool),
            _ => unreachable!(),
        },
        TirBinOp::Shl => {
            let mask = builder.ins().iconst(types::I64, 63);
            let b = builder.ins().band(b, mask);
            (builder.ins().ishl(a, b), TirTy::Int)
        }
        TirBinOp::Shr => {
            let mask = builder.ins().iconst(types::I64, 63);
            let b = builder.ins().band(b, mask);
            (builder.ins().sshr(a, b), TirTy::Int)
        }
    }
}

fn ensure_float(
    v: cranelift_codegen::ir::Value,
    ty: TirTy,
    builder: &mut FunctionBuilder,
) -> cranelift_codegen::ir::Value {
    match ty {
        TirTy::Float => v,
        TirTy::Int => builder.ins().fcvt_from_sint(types::F64, v),
        TirTy::Str => unreachable!("validator forbids str arithmetic"),
        TirTy::Bytes => unreachable!("validator forbids bytes arithmetic"),
        TirTy::Bool => unreachable!("validator forbids bool arithmetic"),
        TirTy::ListInt | TirTy::ListFloat | TirTy::ListClass(_) | TirTy::DictStrInt | TirTy::DictStrFloat | TirTy::DictIntInt | TirTy::Class(_) | TirTy::ErrorObj | TirTy::Lambda(_) | TirTy::ListLambda | TirTy::Obj | TirTy::ListGen(_) | TirTy::DictGen(_, _) | TirTy::SetGen(_) | TirTy::TupleGen(_) => unreachable!("validator forbids collection-class arithmetic"),
    }
}

fn emit_cmp<M: Module>(
    op: TirCmp,
    a: cranelift_codegen::ir::Value,
    a_ty: TirTy,
    b: cranelift_codegen::ir::Value,
    b_ty: TirTy,
    emitter: &mut FnEmit<'_>,
    builder: &mut FunctionBuilder,
    module: &mut M,
) -> (cranelift_codegen::ir::Value, TirTy) {
    if a_ty == TirTy::Obj || b_ty == TirTy::Obj {
        let obj = emit_dyn_bin(dyn_cmp_code(op), a, a_ty, b, b_ty, emitter, builder, module);
        let raw = unbox_obj(obj, TirTy::Bool, emitter, builder, module);
        return (raw, TirTy::Bool);
    }
    let numeric_pair = matches!((a_ty, b_ty), (TirTy::Int, TirTy::Int) | (TirTy::Int, TirTy::Float) | (TirTy::Float, TirTy::Int) | (TirTy::Float, TirTy::Float));
    if numeric_pair {
        if a_ty == TirTy::Int && b_ty == TirTy::Int {
            let cc = int_cmp(op);
            return (builder.ins().icmp(cc, a, b), TirTy::Bool);
        }
        let a = ensure_float(a, a_ty, builder);
        let b = ensure_float(b, b_ty, builder);
        if op == TirCmp::Ne {
            let eq = builder.ins().fcmp(FloatCC::Equal, a, b);
            let one = builder.ins().iconst(types::I8, 1);
            return (builder.ins().bxor(eq, one), TirTy::Bool);
        }
        let cc = float_cmp(op);
        return (builder.ins().fcmp(cc, a, b), TirTy::Bool);
    }
    if tir_is_ref(a_ty) && tir_is_ref(b_ty) {
        let id = match emitter.unrt_obj_eq {
            Some(id) => id,
            None => {
                builder.ins().jump(emitter.bail_blk, &[]);
                let zero = builder.ins().iconst(types::I64, 0);
                return (builder.ins().ireduce(types::I8, zero), TirTy::Bool);
            }
        };
        let eq_ref = module.declare_func_in_func(id, builder.func);
        let res = builder.ins().call(eq_ref, &[a, b]);
        let raw = builder.inst_results(res)[0];
        let raw8 = builder.ins().ireduce(types::I8, raw);
        if op == TirCmp::Eq {
            return (raw8, TirTy::Bool);
        }
        let one = builder.ins().iconst(types::I8, 1);
        return (builder.ins().bxor(raw8, one), TirTy::Bool);
    }
    if a_ty == TirTy::Bool && b_ty == TirTy::Bool {
        let cc = int_cmp(op);
        return (builder.ins().icmp(cc, a, b), TirTy::Bool);
    }
    unreachable!("validator forbids incomparable types")
}

/// W-2026-11-29-PERF-V10-STREQ: strip source-span wrappers so a literal that
/// reached TIR through `Located` is still recognized as a static Str value.
fn as_str_literal(expr: &TirExpr) -> Option<&str> {
    match expr {
        TirExpr::Str(s) => Some(s.as_str()),
        TirExpr::Located { inner, .. } => as_str_literal(inner),
        _ => None,
    }
}

/// Emit `value == <ASCII 1-char literal>` (or its negation) without FFI.
///
/// NRT layout assumed here (defined in `rust/nrt/src/obj.rs` and used by
/// `rust/nrt/src/strings.rs`):
///   handle -> NObj { tag: i64 @+0, a: i64 @+8, b: i64 @+16 }, tag 6 = Str
///   NObj.a -> `Box<String>`; String/Vec<u8> = { cap @+0, ptr @+8, len @+16 }
///   (the field order is pinned for the current toolchain by the unit test in
///   `rust/nrt/src/strings.rs`; `cargo test` fails loudly if it ever changes)
/// A valid one-byte UTF-8 `String` holds exactly one ASCII scalar, so
/// `len == 1 && bytes[0] == literal` is exactly Rust `String` equality.
/// Any other tag falls back to `unrt_obj_eq`, so cross-type / bytes / UTF-16
/// behavior and error strings stay byte-identical. This path is only emitted
/// in `NativeMode::Obj`, whose objects are always NRT NObj handles: `--embed`
/// bypasses natcode entirely.
fn emit_cmp_str_ascii1<M: Module>(
    op: TirCmp,
    value: cranelift_codegen::ir::Value,
    byte: u8,
    emitter: &mut FnEmit<'_>,
    builder: &mut FunctionBuilder,
    module: &mut M,
) -> (cranelift_codegen::ir::Value, TirTy) {
    let tag = builder.ins().load(types::I64, MemFlagsData::new(), value, 0);
    let six = builder.ins().iconst(types::I64, 6);
    let is_str = builder.ins().icmp(IntCC::Equal, tag, six);

    let fast_blk = builder.create_block();
    let slow_blk = builder.create_block();
    let done_blk = builder.create_block();
    let result = builder.append_block_param(done_blk, types::I8);
    builder.ins().brif(is_str, fast_blk, &[], slow_blk, &[]);

    builder.switch_to_block(fast_blk);
    let sptr = builder.ins().load(types::I64, MemFlagsData::new(), value, 8);
    let slen = builder.ins().load(types::I64, MemFlagsData::new(), sptr, 16);
    let one64 = builder.ins().iconst(types::I64, 1);
    let len_ok = builder.ins().icmp(IntCC::Equal, slen, one64);
    // String/Vec field order on this toolchain: cap @+0, data ptr @+8, len @+16.
    let bytes_ptr = builder.ins().load(types::I64, MemFlagsData::new(), sptr, 8);
    let actual = builder.ins().load(types::I8, MemFlagsData::new(), bytes_ptr, 0);
    let expected = builder.ins().iconst(types::I8, byte as i64);
    let byte_ok = builder.ins().icmp(IntCC::Equal, actual, expected);
    let eq_fast = builder.ins().band(len_ok, byte_ok);
    builder.ins().jump(done_blk, &[eq_fast.into()]);
    builder.seal_block(fast_blk);

    builder.switch_to_block(slow_blk);
    // Exact fallback: materialize the literal and reuse the existing FFI.
    let gv = embed_str_bytes(emitter, module, builder, &[byte]);
    let ptr = builder.ins().symbol_value(types::I64, gv);
    let len = builder.ins().iconst(types::I64, 1);
    let str_id = emitter.unrt_str_new.expect("unrt import required for Str");
    let str_ref = module.declare_func_in_func(str_id, builder.func);
    let res = builder.ins().call(str_ref, &[ptr, len]);
    let literal = builder.inst_results(res)[0];
    let eq_id = emitter.unrt_obj_eq.expect("unrt_obj_eq import required for Str comparison");
    let eq_ref = module.declare_func_in_func(eq_id, builder.func);
    let res = builder.ins().call(eq_ref, &[value, literal]);
    let raw = builder.inst_results(res)[0];
    let eq_slow = builder.ins().ireduce(types::I8, raw);
    builder.ins().jump(done_blk, &[eq_slow.into()]);
    builder.seal_block(slow_blk);

    builder.switch_to_block(done_blk);
    builder.seal_block(done_blk);
    if op == TirCmp::Ne {
        let one = builder.ins().iconst(types::I8, 1);
        (builder.ins().bxor(result, one), TirTy::Bool)
    } else {
        (result, TirTy::Bool)
    }
}

fn int_cmp(op: TirCmp) -> IntCC {
    match op {
        TirCmp::Lt => IntCC::SignedLessThan,
        TirCmp::Le => IntCC::SignedLessThanOrEqual,
        TirCmp::Gt => IntCC::SignedGreaterThan,
        TirCmp::Ge => IntCC::SignedGreaterThanOrEqual,
        TirCmp::Eq => IntCC::Equal,
        TirCmp::Ne => IntCC::NotEqual,
    }
}

fn float_cmp(op: TirCmp) -> FloatCC {
    match op {
        TirCmp::Lt => FloatCC::LessThan,
        TirCmp::Le => FloatCC::LessThanOrEqual,
        TirCmp::Gt => FloatCC::GreaterThan,
        TirCmp::Ge => FloatCC::GreaterThanOrEqual,
        TirCmp::Eq => FloatCC::Equal,
        TirCmp::Ne => FloatCC::NotEqual,
    }
}

#[cfg(test)]
mod parallel_codegen_tests {
    use super::*;

    fn program(parallel: bool, op_parallel: bool) -> TirProgram {
        TirProgram {
            functions: vec![TirFn {
                name: "main".into(),
                proto_span: (0, 0),
                index: 0,
                params: vec![],
                defaults: vec![],
                ret: None,
                locals: vec![],
                body: vec![
                    TirStmt::Let(0, TirExpr::MakeClosure {
                        func_index: 0,
                        captures: vec![],
                        kinds: vec![],
                        ret_kind: 3,
                        parallel: op_parallel,
                    }),
                    TirStmt::ExprStmt(TirExpr::Await {
                        operand: Box::new(TirExpr::Local(0)),
                        ret: TirTy::Int,
                        span: (0, 1),
                        parallel: op_parallel,
                    }),
                ],
            }],
            class_names: vec![],
            class_fields: vec![],
            class_methods: vec![],
            class_setters: vec![],
            class_field_order: vec![],
            class_parents: vec![],
            has_global_write: false,
            parallel,
        }
    }

    /// Builder-level proof that the default object stream cannot request the
    /// new `unrt_go`/`unrt_wait`/`unrt_trace` symbols: neither the program flag
    /// nor the per-expression flags are set, so `emit_internal` sees `None`.
    #[test]
    fn default_tir_never_requests_parallel_symbols() {
        assert!(!tir_has_parallel_ops(&program(false, false)));
        // Even a stale program flag must not emit parallel calls unless the
        // TIR actually carries a parallel node.
        assert!(!tir_has_parallel_ops(&program(true, false)));
    }

    #[test]
    fn parallel_tir_requests_parallel_symbols() {
        assert!(tir_has_parallel_ops(&program(false, true)));
        assert!(tir_has_parallel_ops(&program(true, true)));
    }
}

#[cfg(test)]
mod purity_tests {
    use super::*;

    fn fn_(name: &str, index: usize, body: Vec<TirStmt>) -> TirFn {
        TirFn {
            name: name.into(),
            proto_span: (0, 0),
            index,
            params: vec![],
            defaults: vec![],
            ret: None,
            locals: vec![],
            body,
        }
    }

    fn program(functions: Vec<TirFn>) -> TirProgram {
        TirProgram {
            functions,
            class_names: vec![],
            class_fields: vec![],
            class_methods: vec![],
            class_setters: vec![],
            class_field_order: vec![],
            class_parents: vec![],
            has_global_write: false,
            parallel: false,
        }
    }

    fn closure(index: u32) -> TirExpr {
        TirExpr::MakeClosure {
            func_index: index,
            captures: vec![],
            kinds: vec![],
            ret_kind: 0,
            parallel: false,
        }
    }

    /// The zero divisor is the only error path on Int `%`, `//` and `/`; a
    /// nonzero literal makes the emitted guard statically unreachable.
    #[test]
    fn nonzero_constant_divisor_is_error_free() {
        for op in [TirBinOp::Mod, TirBinOp::IDiv, TirBinOp::Div] {
            let p = program(vec![fn_(
                "f",
                0,
                vec![TirStmt::Return(Some(TirExpr::Bin(
                    op,
                    Box::new(TirExpr::Local(0)),
                    Box::new(TirExpr::Int(4)),
                )))],
            )]);
            let (pure, closures_ok) = compute_error_free(&p);
            assert!(pure[0], "{op:?} by 4 must be pure");
            assert!(!closures_ok, "no MakeClosure in program");
        }
    }

    /// A zero literal or a runtime divisor keeps the frame: the zero guard can
    /// still fire and print a traceback.
    #[test]
    fn zero_or_nonconstant_divisor_stays_impure() {
        for divisor in [TirExpr::Int(0), TirExpr::Local(1)] {
            let p = program(vec![fn_(
                "f",
                0,
                vec![TirStmt::Return(Some(TirExpr::Bin(
                    TirBinOp::Mod,
                    Box::new(TirExpr::Local(0)),
                    Box::new(divisor),
                )))],
            )]);
            let (pure, _) = compute_error_free(&p);
            assert!(!pure[0], "runtime/zero divisor must stay impure");
        }
    }

    /// Error paths (throw, native calls, collections) remain impure even when
    /// every arithmetic divisor is a safe constant: this is the traceback
    /// contract that must not regress.
    #[test]
    fn throw_and_native_calls_stay_impure() {
        let p = program(vec![
            fn_(
                "thrower",
                0,
                vec![
                    TirStmt::ExprStmt(TirExpr::Bin(
                        TirBinOp::Mod,
                        Box::new(TirExpr::Local(0)),
                        Box::new(TirExpr::Int(4)),
                    )),
                    TirStmt::Throw(TirExpr::Int(1)),
                ],
            ),
            fn_(
                "native",
                1,
                vec![TirStmt::NativeCall {
                    module: "io".into(),
                    member: "write".into(),
                    args: vec![TirExpr::Int(1)],
                }],
            ),
        ]);
        let (pure, _) = compute_error_free(&p);
        assert!(!pure[0], "throw must keep its frame");
        assert!(!pure[1], "native calls must keep their frame");
    }

    /// A guarded `match` without a catch-all arm can reach the no-match bridge;
    /// an unguarded wildcard arm makes that bridge unreachable.
    #[test]
    fn match_purity_requires_catch_all_arm() {
        let arm = |pattern: TirPattern| TirMatchArm {
            pattern,
            guard: None,
            body: vec![TirStmt::Return(Some(TirExpr::Int(0)))],
        };
        let mk = |arms: Vec<TirMatchArm>| {
            program(vec![fn_(
                "f",
                0,
                vec![TirStmt::Match {
                    scrutinee: 0,
                    arms,
                    result: 1,
                    result_ty: TirTy::Int,
                    span: (0, 1),
                }],
            )])
        };
        let (pure, _) = compute_error_free(&mk(vec![arm(TirPattern::Literal(TirExpr::Int(0)))]));
        assert!(!pure[0], "literal-only match can fall through");
        let (pure, _) = compute_error_free(&mk(vec![
            arm(TirPattern::Literal(TirExpr::Int(0))),
            arm(TirPattern::Wildcard),
        ]));
        assert!(pure[0], "wildcard arm makes no-match unreachable");
    }

    /// A scalar-return indirect call needs no caller frame when every function
    /// a closure can hold is error-free. `MakeClosure` is the only TIR producer
    /// of callable values, so the target set is complete.
    #[test]
    fn pure_closure_targets_enable_frame_free_callobj() {
        let p = program(vec![
            fn_(
                "main",
                0,
                vec![
                    TirStmt::Let(0, closure(1)),
                    TirStmt::ExprStmt(TirExpr::CallObj {
                        callee: Box::new(TirExpr::Local(0)),
                        args: vec![TirExpr::Int(3)],
                        ret: TirTy::Int,
                    }),
                ],
            ),
            fn_(
                "__lambda_0",
                1,
                vec![TirStmt::Return(Some(TirExpr::Bin(
                    TirBinOp::Add,
                    Box::new(TirExpr::Local(0)),
                    Box::new(TirExpr::Int(1)),
                )))],
            ),
        ]);
        let (pure, closures_ok) = compute_error_free(&p);
        assert!(pure[1], "lambda body is pure");
        assert!(closures_ok, "all closure targets are pure");
        // The caller itself is still impure (MakeClosure), so its own frame is
        // kept; only the indirect call site becomes frame-free.
        assert!(!pure[0]);
    }

    /// An impure closure target (a throw inside a lambda) or an unrecognised
    /// callable source must keep the CallObj frame: the traceback is observable.
    #[test]
    fn impure_or_unknown_closure_target_keeps_callobj_frame() {
        let callobj = TirStmt::ExprStmt(TirExpr::CallObj {
            callee: Box::new(TirExpr::Local(0)),
            args: vec![TirExpr::Int(3)],
            ret: TirTy::Int,
        });
        let p = program(vec![
            fn_("main", 0, vec![TirStmt::Let(0, closure(1)), callobj.clone()]),
            fn_("__lambda_0", 1, vec![TirStmt::Throw(TirExpr::Int(1))]),
        ]);
        let (_, closures_ok) = compute_error_free(&p);
        assert!(!closures_ok, "throwing target must keep frames");

        let p = program(vec![fn_("main", 0, vec![callobj])]);
        let (pure, closures_ok) = compute_error_free(&p);
        assert!(!closures_ok, "unknown callee source must keep frames");
        assert!(!pure[0]);
    }
}

/// Task 4 (Value128 codegen) pins. These tests assert the *emitted machine
/// signature*, not merely the absence of a box call — see the pre-flight ruling
/// in the SDD ledger. The scalar path must stay unboxed (`iadd` on the payload
/// lane, no `unrt_obj_int` call).
#[cfg(test)]
mod tests {
    use super::*;
    use cranelift_codegen::isa::CallConv;

    fn test_module() -> ObjectModule {
        let mut flag_builder = settings::builder();
        let _ = flag_builder.set("is_pic", "false");
        let native = cranelift_native::builder().expect("native ISA");
        let isa = native.finish(settings::Flags::new(flag_builder)).expect("ISA finish");
        let builder = ObjectBuilder::new(isa, "value128_codegen_test", default_libcall_names())
            .expect("object builder");
        ObjectModule::new(builder)
    }

    fn scalar_fn() -> TirFn {
        TirFn {
            name: "f".into(),
            proto_span: (0, 0),
            index: 0,
            params: vec![TirTy::Int],
            defaults: vec![],
            ret: Some(TirTy::Int),
            locals: vec![TirTy::Int],
            body: vec![TirStmt::Return(Some(TirExpr::Bin(
                TirBinOp::Add,
                Box::new(TirExpr::Local(0)),
                Box::new(TirExpr::Int(1)),
            )))],
        }
    }

    #[test]
    fn obj_scalar_signature_uses_two_i64_lanes() {
        let module = test_module();
        let sig = internal_signature(&module, &scalar_fn(), NativeMode::Obj, false);
        assert_eq!(sig.call_conv, CallConv::SystemV, "value ABI is SystemV (D-106)");
        assert_eq!(sig.params.len(), 2, "one two-lane Int parameter");
        assert!(
            sig.params.iter().all(|p| p.value_type == types::I64),
            "both parameter lanes must be I64, got {:?}",
            sig.params
        );
        assert_eq!(sig.returns.len(), 2, "one two-lane Int return");
        assert!(
            sig.returns.iter().all(|p| p.value_type == types::I64),
            "both return lanes must be I64, got {:?}",
            sig.returns
        );
    }

    /// D-108: the exported adapter deliberately stays on the single-word
    /// Windows fastcall ABI so the unchanged driver / NRT shim keep working.
    #[test]
    fn exported_adapter_keeps_single_word_fastcall() {
        let module = test_module();
        let sig = legacy_signature(&module, &scalar_fn(), NativeMode::Obj, false);
        // `extern "C"` `un_main` adapter uses the platform C calling
        // convention: `WindowsFastcall` on Windows, `SystemV` elsewhere.
        let expected_call_conv = if cfg!(windows) {
            CallConv::WindowsFastcall
        } else {
            CallConv::SystemV
        };
        assert_eq!(sig.call_conv, expected_call_conv);
        assert_eq!(sig.params.len(), 1, "single Int word on the legacy boundary");
        assert_eq!(sig.returns.len(), 1, "single Int payload on the legacy boundary");
        assert!(sig.params.iter().chain(sig.returns.iter())
            .all(|p| p.value_type == types::I64));
    }

    #[test]
    fn scalar_arithmetic_stays_unboxed_in_emitted_code() {
        let mut module = test_module();
        let f = scalar_fn();
        let sig = internal_signature(&module, &f, NativeMode::Obj, false);
        let fid = module.declare_function("test_value128_scalar", Linkage::Local, &sig).unwrap();
        let fids: HashMap<usize, cranelift_module::FuncId> = HashMap::new();
        emit_internal(
            &f, &mut module, &fids, fid, &sig, &[f.clone()], &[],
            NativeMode::Obj, false, false, false, &HashSet::new(), false, &HashSet::new(),
        )
        .expect("emit scalar function");
        let clif = test_clif_capture::take().expect("finalized CLIF");
        assert!(clif.contains("iadd"), "scalar arithmetic must stay a direct iadd: {clif}");
        assert!(
            !clif.contains("unrt_obj_int"),
            "scalar path must not box through unrt_obj_int: {clif}"
        );
    }
}

/// Test-only CLIF capture: `emit_internal` stores the finalized IR here so
/// codegen tests can inspect emitted instructions without a disassembler.
#[cfg(test)]
mod test_clif_capture {
    use std::cell::RefCell;
    thread_local! {
        static LAST: RefCell<Option<String>> = const { RefCell::new(None) };
    }
    pub(crate) fn set(clif: String) {
        LAST.with(|slot| *slot.borrow_mut() = Some(clif));
    }
    pub(crate) fn take() -> Option<String> {
        LAST.with(|slot| slot.borrow_mut().take())
    }
}

