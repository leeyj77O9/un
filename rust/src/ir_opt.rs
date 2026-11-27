//! Opt-in TIR cleanup pass (RFC step 1, W-2026-11-27-IR-P1).
//!
//! This module is deliberately *not* part of the bytecode pipeline: `Op`,
//! `.unbc`, its magic/version/flags and every public ABI are untouched.  The
//! pass only rewrites `TirProgram` after lowering, and only when the process
//! environment sets `UV_TIR_SSA=1`.  With the gate off the functions here are
//! never called, so every existing entry point (`un run`, `un native`,
//! `un obj`, `un build`, JIT TIR entries) keeps its current behaviour.
//!
//! Phase-1 transformations (all semantics preserving):
//!
//! 1. **Unreachable suffix removal** — statements after an unconditional
//!    terminator in the same basic block are dropped.
//! 2. **Literal constant propagation** — a `Local(s)` read is replaced by the
//!    literal when `s` has a single dominating top-level `Let(s, literal)`, no
//!    `Set`, no capture by a closure and a matching declared `TirTy`.
//! 3. **Dead store elimination** — a `Let`/`Set` whose slot has *zero* reads
//!    anywhere in the function is removed; if its right-hand side may have
//!    side effects the store is downgraded to `ExprStmt` instead of dropped.
//! 4. **Slot use-count recomputation / compaction** — after the rewrites the
//!    slot declarations are renumbered in the same order `tir::collect_decls`
//!    walks them, so `TirProgram::validate()` still accepts the program and
//!    codegen sees a dense, correctly typed slot table.
//!
//! Every transformation is guarded by whole-function analyses rather than
//! optimistic local reasoning; if a proof cannot be made the statement is
//! left alone.  The unit tests at the bottom exercise the gate, the structural
//! invariants and equivalence of observable results on a small TIR subset.

use crate::tir::{TirExpr, TirFn, TirPattern, TirProgram, TirStmt, TirTy};
use std::collections::{HashMap, HashSet};

/// Parse the opt-in gate strictly: only the exact value `1` enables the pass.
/// Kept as a pure helper so the gate can be unit-tested without mutating the
/// process environment.
fn gate_enabled(raw: Option<&str>) -> bool {
    raw == Some("1")
}

/// True only when `UV_TIR_SSA=1`.  Default (unset / any other value) is off.
pub fn enabled() -> bool {
    gate_enabled(std::env::var("UV_TIR_SSA").ok().as_deref())
}

/// Run every Phase-1 transformation over the whole program.  Called from
/// `TirProgram::lower_with_options` immediately after `pad_default_args()` and
/// before `validate()`, so the optimized program is validated as well.
pub fn optimize_program(program: &mut TirProgram) {
    for f in &mut program.functions {
        optimize_fn(f);
    }
}

fn optimize_fn(f: &mut TirFn) {
    // (1) Kill code that can never execute.
    strip_block(&mut f.body);

    // (2) Whole-function read counts drive both the constant-propagation
    // safety proof and dead-store elimination.
    let mut counts = use_counts(f);
    let consts = const_candidates(f, &counts);
    propagate_literals_fn(f, &consts);

    // (3) Recompute counts after propagation: slots whose only reads were the
    // propagated `Local`s are now dead stores.
    counts = use_counts(f);
    drop_dead_stores_fn(f, &counts);

    // (4) Recompute counts once more after the rewrites and compact the slot
    // table so declaration order and codegen slot types stay consistent.
    let _counts_after = use_counts(f);
    compact_slots(f);
}

// ---------------------------------------------------------------------------
// Analysis: slot reads
// ---------------------------------------------------------------------------

/// Number of reads of every local slot, including closure captures and the
/// implicit reads performed by loop/match machinery.  Globals use a separate
/// index space and are intentionally not counted here.
fn use_counts(f: &TirFn) -> Vec<usize> {
    let mut counts = vec![0usize; f.locals.len()];
    for d in f.defaults.iter().flatten() {
        count_expr(d, &mut counts);
    }
    count_stmts(&f.body, &mut counts);
    counts
}

fn bump(counts: &mut [usize], slot: u16) {
    if let Some(c) = counts.get_mut(slot as usize) {
        *c += 1;
    }
}

fn count_expr(e: &TirExpr, counts: &mut [usize]) {
    match e {
        TirExpr::Local(s) => bump(counts, *s),
        TirExpr::Int(_)
        | TirExpr::Float(_)
        | TirExpr::Bool(_)
        | TirExpr::Str(_)
        | TirExpr::GlobalGet(_)
        | TirExpr::NoneValue
        | TirExpr::EmptyCollection { .. } => {}
        TirExpr::Promote(a)
        | TirExpr::BoxObj(a)
        | TirExpr::Un(_, a)
        | TirExpr::CastInt(a)
        | TirExpr::CastFloat(a)
        | TirExpr::Len(a)
        | TirExpr::ListPop(a)
        | TirExpr::DictKeys(a)
        | TirExpr::DictValues(a)
        | TirExpr::MemberGet { receiver: a, .. }
        | TirExpr::Located { inner: a, .. } => count_expr(a, counts),
        TirExpr::Bin(_, a, b)
        | TirExpr::Cmp(_, a, b)
        | TirExpr::ListPopAt(a, b)
        | TirExpr::ListContains(a, b)
        | TirExpr::ListIndexOf(a, b)
        | TirExpr::ListRemove(a, b)
        | TirExpr::DictGet(a, b)
        | TirExpr::ListGet(a, b) => {
            count_expr(a, counts);
            count_expr(b, counts);
        }
        TirExpr::Select { cond, then_expr, else_expr } => {
            count_expr(cond, counts);
            count_expr(then_expr, counts);
            count_expr(else_expr, counts);
        }
        TirExpr::List(items) | TirExpr::Math(_, items) => {
            for item in items {
                count_expr(item, counts);
            }
        }
        TirExpr::Dict(entries) => {
            for (k, v) in entries {
                count_expr(k, counts);
                count_expr(v, counts);
            }
        }
        TirExpr::ListRepeat { value, len, .. } => {
            count_expr(value, counts);
            count_expr(len, counts);
        }
        TirExpr::NativeCallExpr { args, .. }
        | TirExpr::ClassNew { args, .. }
        | TirExpr::MethodCall { args, .. }
        | TirExpr::Call(_, args) => {
            for a in args {
                count_expr(a, counts);
            }
        }
        TirExpr::CallObj { callee, args, .. } => {
            count_expr(callee, counts);
            for a in args {
                count_expr(a, counts);
            }
        }
        TirExpr::Await { operand, .. } => count_expr(operand, counts),
        TirExpr::MakeClosure { captures, .. } => {
            // A captured slot is observable from the closure body.
            for s in captures {
                bump(counts, *s);
            }
        }
        TirExpr::Slice { list, start, end, step } => {
            count_expr(list, counts);
            for bound in [start, end, step].into_iter().flatten() {
                count_expr(bound, counts);
            }
        }
    }
}

fn count_pattern(p: &TirPattern, counts: &mut [usize]) {
    match p {
        TirPattern::Wildcard | TirPattern::Type { .. } => {}
        TirPattern::Bind(s) => bump(counts, *s),
        TirPattern::Literal(e) => count_expr(e, counts),
        TirPattern::Tuple(items) | TirPattern::Or(items) => {
            for item in items {
                count_pattern(item, counts);
            }
        }
        TirPattern::Class { inner, .. } | TirPattern::Variant { inner, .. } => {
            count_pattern(inner, counts)
        }
        TirPattern::Fields(fields) => {
            for (_, p) in fields {
                count_pattern(p, counts);
            }
        }
    }
}

fn count_stmts(body: &[TirStmt], counts: &mut [usize]) {
    for s in body {
        count_stmt(s, counts);
    }
}

fn count_stmt(s: &TirStmt, counts: &mut [usize]) {
    match s {
        TirStmt::Let(_, e)
        | TirStmt::Set(_, e)
        | TirStmt::ExprStmt(e)
        | TirStmt::Throw(e)
        | TirStmt::GlobalSet(_, e) => count_expr(e, counts),
        TirStmt::If { cond, then_body, else_body } => {
            count_expr(cond, counts);
            count_stmts(then_body, counts);
            count_stmts(else_body, counts);
        }
        TirStmt::While { cond, body } => {
            count_expr(cond, counts);
            count_stmts(body, counts);
        }
        TirStmt::ForEach { var, collection, body } => {
            bump(counts, *var);
            count_expr(collection, counts);
            count_stmts(body, counts);
        }
        TirStmt::ForRange { var, start, end, step, body } => {
            bump(counts, *var);
            count_expr(start, counts);
            count_expr(end, counts);
            count_expr(step, counts);
            count_stmts(body, counts);
        }
        TirStmt::ListSet { list, index, value }
        | TirStmt::DictSet { dict: list, key: index, value } => {
            count_expr(list, counts);
            count_expr(index, counts);
            count_expr(value, counts);
        }
        TirStmt::MemberSet { receiver, value, .. } => {
            count_expr(receiver, counts);
            count_expr(value, counts);
        }
        TirStmt::ListAdd { receiver, arg } => {
            count_expr(receiver, counts);
            count_expr(arg, counts);
        }
        TirStmt::ListInsert { receiver, arg, index } => {
            count_expr(receiver, counts);
            count_expr(arg, counts);
            count_expr(index, counts);
        }
        TirStmt::ListReverse { receiver }
        | TirStmt::ListSort { receiver }
        | TirStmt::ListClear { receiver }
        | TirStmt::DictClear { receiver } => count_expr(receiver, counts),
        TirStmt::Try { body, var, catch_body, finally_body } => {
            if let Some(slot) = var {
                bump(counts, *slot);
            }
            count_stmts(body, counts);
            count_stmts(catch_body, counts);
            if let Some(fb) = finally_body {
                count_stmts(fb, counts);
            }
        }
        TirStmt::NativeCall { args, .. } => {
            for a in args {
                count_expr(a, counts);
            }
        }
        TirStmt::SetSlice { list, value, start, end, step } => {
            count_expr(list, counts);
            count_expr(value, counts);
            for bound in [start, end, step].into_iter().flatten() {
                count_expr(bound, counts);
            }
        }
        TirStmt::Match { scrutinee, arms, result, .. } => {
            bump(counts, *scrutinee);
            bump(counts, *result);
            for arm in arms {
                count_pattern(&arm.pattern, counts);
                if let Some(guard) = &arm.guard {
                    count_expr(guard, counts);
                }
                count_stmts(&arm.body, counts);
            }
        }
        TirStmt::Break | TirStmt::Skip | TirStmt::Return(None) => {}
        TirStmt::Return(Some(e)) => count_expr(e, counts),
    }
}

// ---------------------------------------------------------------------------
// (1) Unreachable suffix removal
// ---------------------------------------------------------------------------

fn strip_block(body: &mut Vec<TirStmt>) {
    for s in body.iter_mut() {
        strip_nested(s);
    }
    // `Break`/`Skip` are intentionally not treated as unconditional block
    // terminators; only returns/throws and fully terminating branches are.
    if let Some(pos) = body.iter().position(block_terminates) {
        body.truncate(pos + 1);
    }
}

fn block_terminates(s: &TirStmt) -> bool {
    match s {
        TirStmt::Return(_) | TirStmt::Throw(_) => true,
        TirStmt::If { then_body, else_body, .. } => {
            body_terminates(then_body) && body_terminates(else_body)
        }
        TirStmt::Match { arms, .. } => {
            !arms.is_empty() && arms.iter().all(|arm| body_terminates(&arm.body))
        }
        _ => false,
    }
}

fn body_terminates(body: &[TirStmt]) -> bool {
    body.iter().any(block_terminates)
}

fn strip_nested(s: &mut TirStmt) {
    match s {
        TirStmt::If { then_body, else_body, .. } => {
            strip_block(then_body);
            strip_block(else_body);
        }
        TirStmt::While { body, .. }
        | TirStmt::ForRange { body, .. }
        | TirStmt::ForEach { body, .. } => strip_block(body),
        TirStmt::Try { body, catch_body, finally_body, .. } => {
            strip_block(body);
            strip_block(catch_body);
            if let Some(fb) = finally_body {
                strip_block(fb);
            }
        }
        TirStmt::Match { arms, .. } => {
            for arm in arms {
                strip_block(&mut arm.body);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// (2) Literal constant propagation
// ---------------------------------------------------------------------------

/// A literal whose static `TirTy` is known exactly.  Propagation is restricted
/// to these four forms: no arithmetic folding, no boxing, no opaque handles.
#[derive(Clone)]
struct Lit {
    expr: TirExpr,
    ty: TirTy,
}

fn as_literal(e: &TirExpr) -> Option<Lit> {
    match e {
        TirExpr::Int(v) => Some(Lit { expr: TirExpr::Int(*v), ty: TirTy::Int }),
        TirExpr::Float(v) => Some(Lit { expr: TirExpr::Float(*v), ty: TirTy::Float }),
        TirExpr::Bool(v) => Some(Lit { expr: TirExpr::Bool(*v), ty: TirTy::Bool }),
        TirExpr::Str(v) => Some(Lit { expr: TirExpr::Str(v.clone()), ty: TirTy::Str }),
        _ => None,
    }
}

fn const_candidates(f: &TirFn, counts: &[usize]) -> HashMap<u16, Lit> {
    let n = f.locals.len();
    let mut writes = vec![0usize; n];
    let mut sets = vec![false; n];
    let mut captured = HashSet::new();
    for d in f.defaults.iter().flatten() {
        scan_writes_expr(d, &mut writes, &mut sets, &mut captured);
    }
    scan_writes_stmts(&f.body, &mut writes, &mut sets, &mut captured);

    let mut out = HashMap::new();
    for (i, st) in f.body.iter().enumerate() {
        let TirStmt::Let(slot, rhs) = st else { continue };
        let s = *slot as usize;
        // A slot with no reads is handled by dead-store removal; propagating
        // it would only duplicate an unused literal.
        if s >= n || counts[s] == 0 || writes[s] != 1 || sets[s] || captured.contains(slot) {
            continue;
        }
        // Parameters are inputs and are never declared by a `Let`.
        if s < f.params.len() {
            continue;
        }
        let Some(lit) = as_literal(rhs) else { continue };
        if f.locals[s] != lit.ty {
            continue;
        }
        // Dominance proof: the declaration must be at function top level and
        // no earlier top-level statement may read the slot.  Uses inside
        // later statements (including nested loops/branches) are dominated.
        if uses_before(f, i, *slot) {
            continue;
        }
        out.insert(*slot, lit);
    }
    out
}

fn uses_before(f: &TirFn, end: usize, slot: u16) -> bool {
    for d in f.defaults.iter().flatten() {
        if expr_reads(d, slot) {
            return true;
        }
    }
    f.body[..end].iter().any(|s| stmt_reads(s, slot))
}

fn expr_reads(e: &TirExpr, slot: u16) -> bool {
    match e {
        TirExpr::Local(s) => *s == slot,
        TirExpr::Int(_)
        | TirExpr::Float(_)
        | TirExpr::Bool(_)
        | TirExpr::Str(_)
        | TirExpr::GlobalGet(_)
        | TirExpr::NoneValue
        | TirExpr::EmptyCollection { .. } => false,
        TirExpr::Promote(a)
        | TirExpr::BoxObj(a)
        | TirExpr::Un(_, a)
        | TirExpr::CastInt(a)
        | TirExpr::CastFloat(a)
        | TirExpr::Len(a)
        | TirExpr::ListPop(a)
        | TirExpr::DictKeys(a)
        | TirExpr::DictValues(a)
        | TirExpr::MemberGet { receiver: a, .. }
        | TirExpr::Located { inner: a, .. }
        | TirExpr::Await { operand: a, .. } => expr_reads(a, slot),
        TirExpr::Bin(_, a, b)
        | TirExpr::Cmp(_, a, b)
        | TirExpr::ListPopAt(a, b)
        | TirExpr::ListContains(a, b)
        | TirExpr::ListIndexOf(a, b)
        | TirExpr::ListRemove(a, b)
        | TirExpr::DictGet(a, b)
        | TirExpr::ListGet(a, b) => expr_reads(a, slot) || expr_reads(b, slot),
        TirExpr::Select { cond, then_expr, else_expr } => {
            expr_reads(cond, slot) || expr_reads(then_expr, slot) || expr_reads(else_expr, slot)
        }
        TirExpr::List(items) | TirExpr::Math(_, items) => items.iter().any(|x| expr_reads(x, slot)),
        TirExpr::Dict(entries) => entries.iter().any(|(k, v)| expr_reads(k, slot) || expr_reads(v, slot)),
        TirExpr::ListRepeat { value, len, .. } => expr_reads(value, slot) || expr_reads(len, slot),
        TirExpr::NativeCallExpr { args, .. }
        | TirExpr::ClassNew { args, .. }
        | TirExpr::MethodCall { args, .. }
        | TirExpr::Call(_, args) => args.iter().any(|a| expr_reads(a, slot)),
        TirExpr::CallObj { callee, args, .. } => {
            expr_reads(callee, slot) || args.iter().any(|a| expr_reads(a, slot))
        }
        TirExpr::MakeClosure { captures, .. } => captures.contains(&slot),
        TirExpr::Slice { list, start, end, step } => {
            expr_reads(list, slot)
                || [start, end, step]
                    .into_iter()
                    .flatten()
                    .any(|x| expr_reads(x, slot))
        }
    }
}

fn stmt_reads(s: &TirStmt, slot: u16) -> bool {
    match s {
        TirStmt::Let(_, e)
        | TirStmt::Set(_, e)
        | TirStmt::ExprStmt(e)
        | TirStmt::Throw(e)
        | TirStmt::GlobalSet(_, e) => expr_reads(e, slot),
        TirStmt::If { cond, then_body, else_body } => {
            expr_reads(cond, slot)
                || then_body.iter().any(|x| stmt_reads(x, slot))
                || else_body.iter().any(|x| stmt_reads(x, slot))
        }
        TirStmt::While { cond, body } => {
            expr_reads(cond, slot) || body.iter().any(|x| stmt_reads(x, slot))
        }
        TirStmt::ForEach { var, collection, body } => {
            *var == slot
                || expr_reads(collection, slot)
                || body.iter().any(|x| stmt_reads(x, slot))
        }
        TirStmt::ForRange { var, start, end, step, body } => {
            *var == slot
                || expr_reads(start, slot)
                || expr_reads(end, slot)
                || expr_reads(step, slot)
                || body.iter().any(|x| stmt_reads(x, slot))
        }
        TirStmt::ListSet { list, index, value }
        | TirStmt::DictSet { dict: list, key: index, value } => {
            expr_reads(list, slot) || expr_reads(index, slot) || expr_reads(value, slot)
        }
        TirStmt::MemberSet { receiver, value, .. } => {
            expr_reads(receiver, slot) || expr_reads(value, slot)
        }
        TirStmt::ListAdd { receiver, arg } => {
            expr_reads(receiver, slot) || expr_reads(arg, slot)
        }
        TirStmt::ListInsert { receiver, arg, index } => {
            expr_reads(receiver, slot) || expr_reads(arg, slot) || expr_reads(index, slot)
        }
        TirStmt::ListReverse { receiver }
        | TirStmt::ListSort { receiver }
        | TirStmt::ListClear { receiver }
        | TirStmt::DictClear { receiver } => expr_reads(receiver, slot),
        TirStmt::Try { body, var, catch_body, finally_body } => {
            *var == Some(slot)
                || body.iter().any(|x| stmt_reads(x, slot))
                || catch_body.iter().any(|x| stmt_reads(x, slot))
                || finally_body
                    .as_ref()
                    .is_some_and(|fb| fb.iter().any(|x| stmt_reads(x, slot)))
        }
        TirStmt::NativeCall { args, .. } => args.iter().any(|a| expr_reads(a, slot)),
        TirStmt::SetSlice { list, value, start, end, step } => {
            expr_reads(list, slot)
                || expr_reads(value, slot)
                || [start, end, step]
                    .into_iter()
                    .flatten()
                    .any(|x| expr_reads(x, slot))
        }
        TirStmt::Match { scrutinee, arms, result, .. } => {
            *scrutinee == slot
                || *result == slot
                || arms.iter().any(|arm| {
                    pattern_reads(&arm.pattern, slot)
                        || arm.guard.as_ref().is_some_and(|g| expr_reads(g, slot))
                        || arm.body.iter().any(|x| stmt_reads(x, slot))
                })
        }
        TirStmt::Break | TirStmt::Skip | TirStmt::Return(None) => false,
        TirStmt::Return(Some(e)) => expr_reads(e, slot),
    }
}

fn pattern_reads(p: &TirPattern, slot: u16) -> bool {
    match p {
        TirPattern::Wildcard | TirPattern::Type { .. } => false,
        TirPattern::Bind(s) => *s == slot,
        TirPattern::Literal(e) => expr_reads(e, slot),
        TirPattern::Tuple(items) | TirPattern::Or(items) => {
            items.iter().any(|x| pattern_reads(x, slot))
        }
        TirPattern::Class { inner, .. } | TirPattern::Variant { inner, .. } => {
            pattern_reads(inner, slot)
        }
        TirPattern::Fields(fields) => fields.iter().any(|(_, p)| pattern_reads(p, slot)),
    }
}

fn scan_writes_expr(
    e: &TirExpr,
    writes: &mut [usize],
    sets: &mut [bool],
    captured: &mut HashSet<u16>,
) {
    match e {
        TirExpr::Local(_)
        | TirExpr::Int(_)
        | TirExpr::Float(_)
        | TirExpr::Bool(_)
        | TirExpr::Str(_)
        | TirExpr::GlobalGet(_)
        | TirExpr::NoneValue
        | TirExpr::EmptyCollection { .. } => {}
        TirExpr::Promote(a)
        | TirExpr::BoxObj(a)
        | TirExpr::Un(_, a)
        | TirExpr::CastInt(a)
        | TirExpr::CastFloat(a)
        | TirExpr::Len(a)
        | TirExpr::ListPop(a)
        | TirExpr::DictKeys(a)
        | TirExpr::DictValues(a)
        | TirExpr::MemberGet { receiver: a, .. }
        | TirExpr::Located { inner: a, .. }
        | TirExpr::Await { operand: a, .. } => scan_writes_expr(a, writes, sets, captured),
        TirExpr::Bin(_, a, b)
        | TirExpr::Cmp(_, a, b)
        | TirExpr::ListPopAt(a, b)
        | TirExpr::ListContains(a, b)
        | TirExpr::ListIndexOf(a, b)
        | TirExpr::ListRemove(a, b)
        | TirExpr::DictGet(a, b)
        | TirExpr::ListGet(a, b) => {
            scan_writes_expr(a, writes, sets, captured);
            scan_writes_expr(b, writes, sets, captured);
        }
        TirExpr::Select { cond, then_expr, else_expr } => {
            scan_writes_expr(cond, writes, sets, captured);
            scan_writes_expr(then_expr, writes, sets, captured);
            scan_writes_expr(else_expr, writes, sets, captured);
        }
        TirExpr::List(items) | TirExpr::Math(_, items) => {
            for x in items {
                scan_writes_expr(x, writes, sets, captured);
            }
        }
        TirExpr::Dict(entries) => {
            for (k, v) in entries {
                scan_writes_expr(k, writes, sets, captured);
                scan_writes_expr(v, writes, sets, captured);
            }
        }
        TirExpr::ListRepeat { value, len, .. } => {
            scan_writes_expr(value, writes, sets, captured);
            scan_writes_expr(len, writes, sets, captured);
        }
        TirExpr::NativeCallExpr { args, .. }
        | TirExpr::ClassNew { args, .. }
        | TirExpr::MethodCall { args, .. }
        | TirExpr::Call(_, args) => {
            for a in args {
                scan_writes_expr(a, writes, sets, captured);
            }
        }
        TirExpr::CallObj { callee, args, .. } => {
            scan_writes_expr(callee, writes, sets, captured);
            for a in args {
                scan_writes_expr(a, writes, sets, captured);
            }
        }
        TirExpr::MakeClosure { captures, .. } => {
            for s in captures {
                captured.insert(*s);
            }
        }
        TirExpr::Slice { list, start, end, step } => {
            scan_writes_expr(list, writes, sets, captured);
            for bound in [start, end, step].into_iter().flatten() {
                scan_writes_expr(bound, writes, sets, captured);
            }
        }
    }
}

fn scan_writes_stmts(
    body: &[TirStmt],
    writes: &mut [usize],
    sets: &mut [bool],
    captured: &mut HashSet<u16>,
) {
    for s in body {
        scan_writes_stmt(s, writes, sets, captured);
    }
}

fn scan_writes_stmt(
    s: &TirStmt,
    writes: &mut [usize],
    sets: &mut [bool],
    captured: &mut HashSet<u16>,
) {
    match s {
        TirStmt::Let(slot, e) => {
            if let Some(w) = writes.get_mut(*slot as usize) {
                *w += 1;
            }
            scan_writes_expr(e, writes, sets, captured);
        }
        TirStmt::Set(slot, e) => {
            if let Some(v) = sets.get_mut(*slot as usize) {
                *v = true;
            }
            scan_writes_expr(e, writes, sets, captured);
        }
        TirStmt::ExprStmt(e) | TirStmt::Throw(e) | TirStmt::GlobalSet(_, e) => {
            scan_writes_expr(e, writes, sets, captured)
        }
        TirStmt::If { cond, then_body, else_body } => {
            scan_writes_expr(cond, writes, sets, captured);
            scan_writes_stmts(then_body, writes, sets, captured);
            scan_writes_stmts(else_body, writes, sets, captured);
        }
        TirStmt::While { cond, body } => {
            scan_writes_expr(cond, writes, sets, captured);
            scan_writes_stmts(body, writes, sets, captured);
        }
        TirStmt::ForRange { start, end, step, body, .. } => {
            scan_writes_expr(start, writes, sets, captured);
            scan_writes_expr(end, writes, sets, captured);
            scan_writes_expr(step, writes, sets, captured);
            scan_writes_stmts(body, writes, sets, captured);
        }
        TirStmt::ForEach { collection, body, .. } => {
            scan_writes_expr(collection, writes, sets, captured);
            scan_writes_stmts(body, writes, sets, captured);
        }
        TirStmt::ListSet { list, index, value }
        | TirStmt::DictSet { dict: list, key: index, value } => {
            scan_writes_expr(list, writes, sets, captured);
            scan_writes_expr(index, writes, sets, captured);
            scan_writes_expr(value, writes, sets, captured);
        }
        TirStmt::MemberSet { receiver, value, .. } => {
            scan_writes_expr(receiver, writes, sets, captured);
            scan_writes_expr(value, writes, sets, captured);
        }
        TirStmt::ListAdd { receiver, arg } => {
            scan_writes_expr(receiver, writes, sets, captured);
            scan_writes_expr(arg, writes, sets, captured);
        }
        TirStmt::ListInsert { receiver, arg, index } => {
            scan_writes_expr(receiver, writes, sets, captured);
            scan_writes_expr(arg, writes, sets, captured);
            scan_writes_expr(index, writes, sets, captured);
        }
        TirStmt::ListReverse { receiver }
        | TirStmt::ListSort { receiver }
        | TirStmt::ListClear { receiver }
        | TirStmt::DictClear { receiver } => scan_writes_expr(receiver, writes, sets, captured),
        TirStmt::Try { body, catch_body, finally_body, .. } => {
            scan_writes_stmts(body, writes, sets, captured);
            scan_writes_stmts(catch_body, writes, sets, captured);
            if let Some(fb) = finally_body {
                scan_writes_stmts(fb, writes, sets, captured);
            }
        }
        TirStmt::NativeCall { args, .. } => {
            for a in args {
                scan_writes_expr(a, writes, sets, captured);
            }
        }
        TirStmt::SetSlice { list, value, start, end, step } => {
            scan_writes_expr(list, writes, sets, captured);
            scan_writes_expr(value, writes, sets, captured);
            for bound in [start, end, step].into_iter().flatten() {
                scan_writes_expr(bound, writes, sets, captured);
            }
        }
        TirStmt::Match { arms, .. } => {
            for arm in arms {
                if let TirPattern::Literal(e) = &arm.pattern {
                    scan_writes_expr(e, writes, sets, captured);
                }
                if let Some(g) = &arm.guard {
                    scan_writes_expr(g, writes, sets, captured);
                }
                scan_writes_stmts(&arm.body, writes, sets, captured);
            }
        }
        TirStmt::Break | TirStmt::Skip | TirStmt::Return(None) => {}
        TirStmt::Return(Some(e)) => scan_writes_expr(e, writes, sets, captured),
    }
}

fn propagate_literals_fn(f: &mut TirFn, consts: &HashMap<u16, Lit>) {
    if consts.is_empty() {
        return;
    }
    for d in f.defaults.iter_mut().flatten() {
        propagate_expr(d, consts);
    }
    propagate_stmts(&mut f.body, consts);
}

fn propagate_expr(e: &mut TirExpr, consts: &HashMap<u16, Lit>) {
    if let TirExpr::Local(s) = e {
        if let Some(lit) = consts.get(s) {
            *e = lit.expr.clone();
            return;
        }
    }
    match e {
        TirExpr::Local(_)
        | TirExpr::Int(_)
        | TirExpr::Float(_)
        | TirExpr::Bool(_)
        | TirExpr::Str(_)
        | TirExpr::GlobalGet(_)
        | TirExpr::NoneValue
        | TirExpr::EmptyCollection { .. } => {}
        TirExpr::Promote(a)
        | TirExpr::BoxObj(a)
        | TirExpr::Un(_, a)
        | TirExpr::CastInt(a)
        | TirExpr::CastFloat(a)
        | TirExpr::Len(a)
        | TirExpr::ListPop(a)
        | TirExpr::DictKeys(a)
        | TirExpr::DictValues(a)
        | TirExpr::MemberGet { receiver: a, .. }
        | TirExpr::Located { inner: a, .. }
        | TirExpr::Await { operand: a, .. } => propagate_expr(a, consts),
        TirExpr::Bin(_, a, b)
        | TirExpr::Cmp(_, a, b)
        | TirExpr::ListPopAt(a, b)
        | TirExpr::ListContains(a, b)
        | TirExpr::ListIndexOf(a, b)
        | TirExpr::ListRemove(a, b)
        | TirExpr::DictGet(a, b)
        | TirExpr::ListGet(a, b) => {
            propagate_expr(a, consts);
            propagate_expr(b, consts);
        }
        TirExpr::Select { cond, then_expr, else_expr } => {
            propagate_expr(cond, consts);
            propagate_expr(then_expr, consts);
            propagate_expr(else_expr, consts);
        }
        TirExpr::List(items) | TirExpr::Math(_, items) => {
            for x in items {
                propagate_expr(x, consts);
            }
        }
        TirExpr::Dict(entries) => {
            for (k, v) in entries {
                propagate_expr(k, consts);
                propagate_expr(v, consts);
            }
        }
        TirExpr::ListRepeat { value, len, .. } => {
            propagate_expr(value, consts);
            propagate_expr(len, consts);
        }
        TirExpr::NativeCallExpr { args, .. }
        | TirExpr::ClassNew { args, .. }
        | TirExpr::MethodCall { args, .. }
        | TirExpr::Call(_, args) => {
            for a in args {
                propagate_expr(a, consts);
            }
        }
        TirExpr::CallObj { callee, args, .. } => {
            propagate_expr(callee, consts);
            for a in args {
                propagate_expr(a, consts);
            }
        }
        TirExpr::MakeClosure { .. } => {}
        TirExpr::Slice { list, start, end, step } => {
            propagate_expr(list, consts);
            for bound in [start, end, step].into_iter().flatten() {
                propagate_expr(bound, consts);
            }
        }
    }
}

fn propagate_stmts(body: &mut Vec<TirStmt>, consts: &HashMap<u16, Lit>) {
    for s in body.iter_mut() {
        propagate_stmt(s, consts);
    }
}

fn propagate_stmt(s: &mut TirStmt, consts: &HashMap<u16, Lit>) {
    match s {
        TirStmt::Let(_, e)
        | TirStmt::Set(_, e)
        | TirStmt::ExprStmt(e)
        | TirStmt::Throw(e)
        | TirStmt::GlobalSet(_, e) => propagate_expr(e, consts),
        TirStmt::If { cond, then_body, else_body } => {
            propagate_expr(cond, consts);
            propagate_stmts(then_body, consts);
            propagate_stmts(else_body, consts);
        }
        TirStmt::While { cond, body } => {
            propagate_expr(cond, consts);
            propagate_stmts(body, consts);
        }
        TirStmt::ForRange { start, end, step, body, .. } => {
            propagate_expr(start, consts);
            propagate_expr(end, consts);
            propagate_expr(step, consts);
            propagate_stmts(body, consts);
        }
        TirStmt::ForEach { collection, body, .. } => {
            propagate_expr(collection, consts);
            propagate_stmts(body, consts);
        }
        TirStmt::ListSet { list, index, value }
        | TirStmt::DictSet { dict: list, key: index, value } => {
            propagate_expr(list, consts);
            propagate_expr(index, consts);
            propagate_expr(value, consts);
        }
        TirStmt::MemberSet { receiver, value, .. } => {
            propagate_expr(receiver, consts);
            propagate_expr(value, consts);
        }
        TirStmt::ListAdd { receiver, arg } => {
            propagate_expr(receiver, consts);
            propagate_expr(arg, consts);
        }
        TirStmt::ListInsert { receiver, arg, index } => {
            propagate_expr(receiver, consts);
            propagate_expr(arg, consts);
            propagate_expr(index, consts);
        }
        TirStmt::ListReverse { receiver }
        | TirStmt::ListSort { receiver }
        | TirStmt::ListClear { receiver }
        | TirStmt::DictClear { receiver } => propagate_expr(receiver, consts),
        TirStmt::Try { body, catch_body, finally_body, .. } => {
            propagate_stmts(body, consts);
            propagate_stmts(catch_body, consts);
            if let Some(fb) = finally_body {
                propagate_stmts(fb, consts);
            }
        }
        TirStmt::NativeCall { args, .. } => {
            for a in args {
                propagate_expr(a, consts);
            }
        }
        TirStmt::SetSlice { list, value, start, end, step } => {
            propagate_expr(list, consts);
            propagate_expr(value, consts);
            for bound in [start, end, step].into_iter().flatten() {
                propagate_expr(bound, consts);
            }
        }
        TirStmt::Match { arms, .. } => {
            for arm in arms {
                if let TirPattern::Literal(e) = &mut arm.pattern {
                    propagate_expr(e, consts);
                }
                if let Some(g) = &mut arm.guard {
                    propagate_expr(g, consts);
                }
                propagate_stmts(&mut arm.body, consts);
            }
        }
        TirStmt::Break | TirStmt::Skip | TirStmt::Return(None) => {}
        TirStmt::Return(Some(e)) => propagate_expr(e, consts),
    }
}

// ---------------------------------------------------------------------------
// (3) Dead store elimination
// ---------------------------------------------------------------------------

/// Conservative purity proof.  Anything that can call, allocate through the
/// runtime, index, or raise is treated as impure so it can never be dropped.
fn expr_is_pure(e: &TirExpr) -> bool {
    match e {
        TirExpr::Int(_)
        | TirExpr::Float(_)
        | TirExpr::Bool(_)
        | TirExpr::Str(_)
        | TirExpr::Local(_)
        | TirExpr::NoneValue
        | TirExpr::EmptyCollection { .. } => true,
        TirExpr::Promote(a)
        | TirExpr::BoxObj(a)
        | TirExpr::Un(_, a)
        | TirExpr::CastInt(a)
        | TirExpr::CastFloat(a)
        | TirExpr::Located { inner: a, .. } => expr_is_pure(a),
        TirExpr::Bin(_, a, b) | TirExpr::Cmp(_, a, b) => expr_is_pure(a) && expr_is_pure(b),
        TirExpr::Select { cond, then_expr, else_expr } => {
            expr_is_pure(cond) && expr_is_pure(then_expr) && expr_is_pure(else_expr)
        }
        TirExpr::Math(_, args) => args.iter().all(expr_is_pure),
        _ => false,
    }
}

fn drop_dead_stores_fn(f: &mut TirFn, counts: &[usize]) {
    drop_dead_stores(&mut f.body, counts, f.params.len());
}

fn dead_store(slot: u16, counts: &[usize], params: usize) -> bool {
    (slot as usize) >= params && counts.get(slot as usize) == Some(&0)
}

/// `tir::validate_stmt` only accepts calls as `ExprStmt`.  An impure RHS that
/// is not call-shaped cannot be downgraded without producing invalid TIR, so
/// the store is kept (the transformation simply declines that case).
fn expr_as_stmt_ok(e: &TirExpr) -> bool {
    match e {
        TirExpr::Located { inner, .. } => expr_as_stmt_ok(inner),
        TirExpr::Call(..)
        | TirExpr::MethodCall { .. }
        | TirExpr::CallObj { .. }
        | TirExpr::Await { .. } => true,
        _ => false,
    }
}

fn drop_dead_stores(body: &mut Vec<TirStmt>, counts: &[usize], params: usize) {
    let mut out = Vec::with_capacity(body.len());
    for s in std::mem::take(body) {
        let (is_let, slot, e) = match s {
            TirStmt::Let(slot, e) if dead_store(slot, counts, params) => (true, slot, e),
            TirStmt::Set(slot, e) if dead_store(slot, counts, params) => (false, slot, e),
            other => {
                out.push(other);
                continue;
            }
        };
        if expr_is_pure(&e) {
            // Declaration and value are both unobservable.
            continue;
        }
        if expr_as_stmt_ok(&e) {
            // Keep the evaluation, drop only the store.
            out.push(TirStmt::ExprStmt(e));
        } else if is_let {
            // Cannot express the effect as a valid ExprStmt; keep the original
            // statement rather than dropping the effect.
            out.push(TirStmt::Let(slot, e));
        } else {
            out.push(TirStmt::Set(slot, e));
        }
    }
    *body = out;
    for s in body.iter_mut() {
        drop_dead_stores_nested(s, counts, params);
    }
}

fn drop_dead_stores_nested(s: &mut TirStmt, counts: &[usize], params: usize) {
    match s {
        TirStmt::If { then_body, else_body, .. } => {
            drop_dead_stores(then_body, counts, params);
            drop_dead_stores(else_body, counts, params);
        }
        TirStmt::While { body, .. }
        | TirStmt::ForRange { body, .. }
        | TirStmt::ForEach { body, .. } => drop_dead_stores(body, counts, params),
        TirStmt::Try { body, catch_body, finally_body, .. } => {
            drop_dead_stores(body, counts, params);
            drop_dead_stores(catch_body, counts, params);
            if let Some(fb) = finally_body {
                drop_dead_stores(fb, counts, params);
            }
        }
        TirStmt::Match { arms, .. } => {
            for arm in arms {
                drop_dead_stores(&mut arm.body, counts, params);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// (4) Slot table compaction
// ---------------------------------------------------------------------------

/// Slots that still have a declaration after the rewrites, in exactly the
/// order `tir::collect_decls` walks them.  Mirroring that order is what keeps
/// `TirProgram::validate()` happy after indices are compacted.
fn declared_slots(body: &[TirStmt], out: &mut Vec<u16>) {
    for s in body {
        match s {
            TirStmt::Let(slot, _) => push_decl(*slot, out),
            TirStmt::If { then_body, else_body, .. } => {
                declared_slots(then_body, out);
                declared_slots(else_body, out);
            }
            TirStmt::While { body, .. } => declared_slots(body, out),
            TirStmt::ForRange { var, body, .. } => {
                push_decl(*var, out);
                declared_slots(body, out);
            }
            TirStmt::ForEach { var, body, .. } => {
                push_decl(*var, out);
                declared_slots(body, out);
            }
            TirStmt::Try { body, var, catch_body, finally_body } => {
                declared_slots(body, out);
                if let Some(slot) = var {
                    push_decl(*slot, out);
                }
                declared_slots(catch_body, out);
                if let Some(fb) = finally_body {
                    declared_slots(fb, out);
                }
            }
            TirStmt::Match { arms, .. } => {
                for arm in arms {
                    pattern_decl(&arm.pattern, out);
                    declared_slots(&arm.body, out);
                }
            }
            _ => {}
        }
    }
}

fn pattern_decl(p: &TirPattern, out: &mut Vec<u16>) {
    match p {
        TirPattern::Bind(slot) => push_decl(*slot, out),
        TirPattern::Tuple(items) | TirPattern::Or(items) => {
            for item in items {
                pattern_decl(item, out);
            }
        }
        TirPattern::Class { inner, .. } | TirPattern::Variant { inner, .. } => {
            pattern_decl(inner, out)
        }
        TirPattern::Fields(fields) => {
            for (_, p) in fields {
                pattern_decl(p, out);
            }
        }
        _ => {}
    }
}

fn push_decl(slot: u16, out: &mut Vec<u16>) {
    if !out.contains(&slot) {
        out.push(slot);
    }
}

fn compact_slots(f: &mut TirFn) {
    let mut keep: Vec<u16> = (0..f.params.len() as u16).collect();
    declared_slots(&f.body, &mut keep);

    let n = f.locals.len();
    let mut map = vec![u16::MAX; n];
    for (new, old) in keep.iter().enumerate() {
        if (*old as usize) < n {
            map[*old as usize] = new as u16;
        }
    }
    // Defensive: a reference to a slot without a declaration cannot occur in
    // valid TIR, but leave it untouched rather than writing `u16::MAX` if it
    // ever does.  `validate()` will then report the inconsistency loudly.
    let remap = |s: u16| -> u16 { map.get(s as usize).copied().filter(|v| *v != u16::MAX).unwrap_or(s) };

    let new_locals: Vec<TirTy> = keep
        .iter()
        .filter_map(|old| f.locals.get(*old as usize).copied())
        .collect();
    // If a stale reference somehow survived, do not shrink the table out from
    // under it.
    if new_locals.len() == keep.len() {
        f.locals = new_locals;
    }
    for d in f.defaults.iter_mut().flatten() {
        remap_expr(d, &remap);
    }
    remap_stmts(&mut f.body, &remap);
}

fn remap_expr(e: &mut TirExpr, remap: &impl Fn(u16) -> u16) {
    match e {
        TirExpr::Local(s) => *s = remap(*s),
        TirExpr::Int(_)
        | TirExpr::Float(_)
        | TirExpr::Bool(_)
        | TirExpr::Str(_)
        | TirExpr::GlobalGet(_)
        | TirExpr::NoneValue
        | TirExpr::EmptyCollection { .. } => {}
        TirExpr::Promote(a)
        | TirExpr::BoxObj(a)
        | TirExpr::Un(_, a)
        | TirExpr::CastInt(a)
        | TirExpr::CastFloat(a)
        | TirExpr::Len(a)
        | TirExpr::ListPop(a)
        | TirExpr::DictKeys(a)
        | TirExpr::DictValues(a)
        | TirExpr::MemberGet { receiver: a, .. }
        | TirExpr::Located { inner: a, .. }
        | TirExpr::Await { operand: a, .. } => remap_expr(a, remap),
        TirExpr::Bin(_, a, b)
        | TirExpr::Cmp(_, a, b)
        | TirExpr::ListPopAt(a, b)
        | TirExpr::ListContains(a, b)
        | TirExpr::ListIndexOf(a, b)
        | TirExpr::ListRemove(a, b)
        | TirExpr::DictGet(a, b)
        | TirExpr::ListGet(a, b) => {
            remap_expr(a, remap);
            remap_expr(b, remap);
        }
        TirExpr::Select { cond, then_expr, else_expr } => {
            remap_expr(cond, remap);
            remap_expr(then_expr, remap);
            remap_expr(else_expr, remap);
        }
        TirExpr::List(items) | TirExpr::Math(_, items) => {
            for x in items {
                remap_expr(x, remap);
            }
        }
        TirExpr::Dict(entries) => {
            for (k, v) in entries {
                remap_expr(k, remap);
                remap_expr(v, remap);
            }
        }
        TirExpr::ListRepeat { value, len, .. } => {
            remap_expr(value, remap);
            remap_expr(len, remap);
        }
        TirExpr::NativeCallExpr { args, .. }
        | TirExpr::ClassNew { args, .. }
        | TirExpr::MethodCall { args, .. }
        | TirExpr::Call(_, args) => {
            for a in args {
                remap_expr(a, remap);
            }
        }
        TirExpr::CallObj { callee, args, .. } => {
            remap_expr(callee, remap);
            for a in args {
                remap_expr(a, remap);
            }
        }
        TirExpr::MakeClosure { captures, .. } => {
            for s in captures.iter_mut() {
                *s = remap(*s);
            }
        }
        TirExpr::Slice { list, start, end, step } => {
            remap_expr(list, remap);
            for bound in [start, end, step].into_iter().flatten() {
                remap_expr(bound, remap);
            }
        }
    }
}

fn remap_stmts(body: &mut Vec<TirStmt>, remap: &impl Fn(u16) -> u16) {
    for s in body.iter_mut() {
        remap_stmt(s, remap);
    }
}

fn remap_stmt(s: &mut TirStmt, remap: &impl Fn(u16) -> u16) {
    match s {
        TirStmt::Let(slot, e) | TirStmt::Set(slot, e) => {
            *slot = remap(*slot);
            remap_expr(e, remap);
        }
        TirStmt::ExprStmt(e) | TirStmt::Throw(e) | TirStmt::GlobalSet(_, e) => remap_expr(e, remap),
        TirStmt::If { cond, then_body, else_body } => {
            remap_expr(cond, remap);
            remap_stmts(then_body, remap);
            remap_stmts(else_body, remap);
        }
        TirStmt::While { cond, body } => {
            remap_expr(cond, remap);
            remap_stmts(body, remap);
        }
        TirStmt::ForRange { var, start, end, step, body } => {
            *var = remap(*var);
            remap_expr(start, remap);
            remap_expr(end, remap);
            remap_expr(step, remap);
            remap_stmts(body, remap);
        }
        TirStmt::ForEach { var, collection, body } => {
            *var = remap(*var);
            remap_expr(collection, remap);
            remap_stmts(body, remap);
        }
        TirStmt::ListSet { list, index, value }
        | TirStmt::DictSet { dict: list, key: index, value } => {
            remap_expr(list, remap);
            remap_expr(index, remap);
            remap_expr(value, remap);
        }
        TirStmt::MemberSet { receiver, value, .. } => {
            remap_expr(receiver, remap);
            remap_expr(value, remap);
        }
        TirStmt::ListAdd { receiver, arg } => {
            remap_expr(receiver, remap);
            remap_expr(arg, remap);
        }
        TirStmt::ListInsert { receiver, arg, index } => {
            remap_expr(receiver, remap);
            remap_expr(arg, remap);
            remap_expr(index, remap);
        }
        TirStmt::ListReverse { receiver }
        | TirStmt::ListSort { receiver }
        | TirStmt::ListClear { receiver }
        | TirStmt::DictClear { receiver } => remap_expr(receiver, remap),
        TirStmt::Try { body, var, catch_body, finally_body } => {
            if let Some(slot) = var {
                *slot = remap(*slot);
            }
            remap_stmts(body, remap);
            remap_stmts(catch_body, remap);
            if let Some(fb) = finally_body {
                remap_stmts(fb, remap);
            }
        }
        TirStmt::NativeCall { args, .. } => {
            for a in args {
                remap_expr(a, remap);
            }
        }
        TirStmt::SetSlice { list, value, start, end, step } => {
            remap_expr(list, remap);
            remap_expr(value, remap);
            for bound in [start, end, step].into_iter().flatten() {
                remap_expr(bound, remap);
            }
        }
        TirStmt::Match { scrutinee, arms, result, .. } => {
            *scrutinee = remap(*scrutinee);
            *result = remap(*result);
            for arm in arms {
                remap_pattern(&mut arm.pattern, remap);
                if let Some(g) = &mut arm.guard {
                    remap_expr(g, remap);
                }
                remap_stmts(&mut arm.body, remap);
            }
        }
        TirStmt::Break | TirStmt::Skip | TirStmt::Return(None) => {}
        TirStmt::Return(Some(e)) => remap_expr(e, remap),
    }
}

fn remap_pattern(p: &mut TirPattern, remap: &impl Fn(u16) -> u16) {
    match p {
        TirPattern::Wildcard | TirPattern::Type { .. } => {}
        TirPattern::Bind(s) => *s = remap(*s),
        TirPattern::Literal(e) => remap_expr(e, remap),
        TirPattern::Tuple(items) | TirPattern::Or(items) => {
            for item in items {
                remap_pattern(item, remap);
            }
        }
        TirPattern::Class { inner, .. } | TirPattern::Variant { inner, .. } => {
            remap_pattern(inner, remap)
        }
        TirPattern::Fields(fields) => {
            for (_, p) in fields {
                remap_pattern(p, remap);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn program(f: TirFn) -> TirProgram {
        TirProgram {
            functions: vec![f],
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

    fn main_fn(locals: Vec<TirTy>, body: Vec<TirStmt>) -> TirFn {
        TirFn {
            name: "main".to_string(),
            proto_span: (0, 0),
            index: 0,
            params: vec![],
            defaults: vec![],
            ret: Some(TirTy::Int),
            locals,
            body,
        }
    }

    /// Prove the pass fires on a program produced by the real frontend, not
    /// only on hand-built TIR: lower the same source twice, optimize one copy
    /// and require a structural difference plus continued validity.
    #[test]
    fn transforms_a_real_lowered_program_and_keeps_it_valid() {
        use std::rc::Rc;

        let src = "use io\n\nfn add(n: int) -> int\n    x = 5\n    -> n + x\n\nfn main() -> int\n    io.write(add(3))\n    -> 0\n\nmain()\n";
        let lower = || {
            let mut source = crate::source::Source::new("ir_opt_lowered.un", src);
            let tokens = crate::lexer::lex(&mut source).expect("lex");
            let parsed = crate::parser::parse(tokens, Rc::new(source.clone())).expect("parse");
            let root = crate::optimize::optimize(&parsed).expect("optimize").root;
            let checked = crate::typeck::check_program(&source, &root).expect("typeck");
            crate::tir::TirProgram::lower(&source, &root, &checked, &[]).expect("lower")
        };

        let baseline = lower();
        let mut optimized = lower();
        let before = format!("{:?}", baseline.functions);
        optimize_program(&mut optimized);
        let after = format!("{:?}", optimized.functions);

        assert_ne!(before, after, "the pass must actually change a real TIR program");
        optimized.validate().expect("optimized real program must validate");
        assert!(
            after.contains("Int(5)"),
            "the literal constant must survive propagation: {after}"
        );
    }

    #[test]
    fn gate_accepts_only_exact_one() {
        assert!(gate_enabled(Some("1")));
        assert!(!gate_enabled(None));
        assert!(!gate_enabled(Some("0")));
        assert!(!gate_enabled(Some("true")));
        assert!(!gate_enabled(Some("01")));
        assert!(!gate_enabled(Some("1 ")));
    }

    /// Tiny interpreter for the TIR subset used by the equivalence tests.
    /// `Call` evaluation and `NativeCall` statements append to `events` so
    /// unreachable code and side-effect preservation are observable.
    #[derive(Default)]
    struct Trace {
        slots: Vec<i64>,
        events: Vec<i64>,
    }

    fn eval(e: &TirExpr, t: &mut Trace) -> i64 {
        match e {
            TirExpr::Int(v) => *v,
            TirExpr::Bool(v) => *v as i64,
            TirExpr::Local(s) => t.slots.get(*s as usize).copied().unwrap_or(0),
            TirExpr::Call(..) => {
                t.events.push(-1);
                0
            }
            TirExpr::Bin(op, a, b) => {
                let (a, b) = (eval(a, t), eval(b, t));
                match op {
                    crate::tir::TirBinOp::Add => a.wrapping_add(b),
                    crate::tir::TirBinOp::Sub => a.wrapping_sub(b),
                    crate::tir::TirBinOp::Mul => a.wrapping_mul(b),
                    crate::tir::TirBinOp::IDiv => a.wrapping_div(b),
                    crate::tir::TirBinOp::Mod => a.wrapping_rem(b),
                    crate::tir::TirBinOp::BAnd => a & b,
                    crate::tir::TirBinOp::BOr => a | b,
                    crate::tir::TirBinOp::BXor => a ^ b,
                    _ => 0,
                }
            }
            TirExpr::Cmp(op, a, b) => {
                let (a, b) = (eval(a, t), eval(b, t));
                let yes = match op {
                    crate::tir::TirCmp::Lt => a < b,
                    crate::tir::TirCmp::Le => a <= b,
                    crate::tir::TirCmp::Gt => a > b,
                    crate::tir::TirCmp::Ge => a >= b,
                    crate::tir::TirCmp::Eq => a == b,
                    crate::tir::TirCmp::Ne => a != b,
                };
                yes as i64
            }
            _ => 0,
        }
    }

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Flow {
        Normal,
        Return(i64),
    }

    fn run(body: &[TirStmt], t: &mut Trace) -> Flow {
        for s in body {
            match s {
                TirStmt::Let(slot, e) => {
                    let v = eval(e, t);
                    if let Some(cell) = t.slots.get_mut(*slot as usize) {
                        *cell = v;
                    }
                }
                TirStmt::Set(slot, e) => {
                    let v = eval(e, t);
                    if let Some(cell) = t.slots.get_mut(*slot as usize) {
                        *cell = v;
                    }
                }
                TirStmt::ExprStmt(e) => {
                    let _ = eval(e, t);
                }
                TirStmt::NativeCall { args, .. } => {
                    for a in args {
                        let value = eval(a, t);
                        t.events.push(value);
                    }
                }
                TirStmt::Return(Some(e)) => return Flow::Return(eval(e, t)),
                TirStmt::Return(None) => return Flow::Return(0),
                TirStmt::If { cond, then_body, else_body } => {
                    let flow = if eval(cond, t) != 0 {
                        run(then_body, t)
                    } else {
                        run(else_body, t)
                    };
                    if flow != Flow::Normal {
                        return flow;
                    }
                }
                TirStmt::While { cond, body } => {
                    let mut guard = 0;
                    while eval(cond, t) != 0 && guard < 1000 {
                        guard += 1;
                        if run(body, t) != Flow::Normal {
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        Flow::Normal
    }

    fn execute(p: &TirProgram) -> (Flow, Vec<i64>) {
        let mut t = Trace {
            slots: vec![0; p.functions[0].locals.len().max(4)],
            events: Vec::new(),
        };
        let flow = run(&p.functions[0].body, &mut t);
        (flow, t.events)
    }

    #[test]
    fn unreachable_suffix_dead_store_and_propagation_are_equivalence_preserving() {
        // Slot 0: constant 7, read once -> propagated then its Let removed.
        // Slot 1: computed from slot 0 -> still needed.
        // Slot 2: dead literal -> removed.
        // Slot 3: dead call -> downgraded to ExprStmt, its effect preserved.
        // The `NativeCall` after `Return` must never be observed.
        let f = main_fn(
            vec![TirTy::Int; 4],
            vec![
                TirStmt::Let(0, TirExpr::Int(7)),
                TirStmt::Let(1, TirExpr::Bin(
                    crate::tir::TirBinOp::Add,
                    Box::new(TirExpr::Local(0)),
                    Box::new(TirExpr::Int(5)),
                )),
                TirStmt::Let(2, TirExpr::Int(99)),
                TirStmt::Let(3, TirExpr::Call(0, vec![])),
                TirStmt::NativeCall {
                    module: "io".into(),
                    member: "log".into(),
                    args: vec![TirExpr::Local(1)],
                },
                TirStmt::Return(Some(TirExpr::Local(1))),
                TirStmt::NativeCall {
                    module: "io".into(),
                    member: "log".into(),
                    args: vec![TirExpr::Int(999)],
                },
            ],
        );
        let mut p = program(f);
        p.validate().expect("original program must be valid");
        let before = execute(&p);

        optimize_program(&mut p);
        p.validate().expect("optimized program must still validate");
        let after = execute(&p);

        assert_eq!(before, after, "observable result and event trace must match");
        assert!(matches!(&after.0, Flow::Return(12)));
        assert_eq!(after.1, vec![-1, 12]);
        // Slot table was compacted: only the live slot remains.
        assert_eq!(p.functions[0].locals.len(), 1);
        let counts = use_counts(&p.functions[0]);
        assert_eq!(counts.len(), 1);
        assert!(counts.iter().all(|&c| c > 0));
    }

    #[test]
    fn pass_is_idempotent() {
        let f = main_fn(
            vec![TirTy::Int; 3],
            vec![
                TirStmt::Let(0, TirExpr::Int(3)),
                TirStmt::Let(1, TirExpr::Bin(
                    crate::tir::TirBinOp::Mul,
                    Box::new(TirExpr::Local(0)),
                    Box::new(TirExpr::Int(4)),
                )),
                TirStmt::Let(2, TirExpr::Int(100)),
                TirStmt::Return(Some(TirExpr::Local(1))),
            ],
        );
        let mut p = program(f);
        optimize_program(&mut p);
        let once = format!("{:?}", p.functions[0]);
        optimize_program(&mut p);
        let twice = format!("{:?}", p.functions[0]);
        assert_eq!(once, twice, "running the pass twice must be a no-op");
        p.validate().expect("still valid");
    }

    #[test]
    fn captured_slot_is_not_constant_propagated() {
        // A closure captures slot 0, so its value is observable from outside
        // the straight-line code and must not be folded into a literal.
        let f = TirFn {
            name: "main".to_string(),
            proto_span: (0, 0),
            index: 0,
            params: vec![],
            defaults: vec![],
            ret: Some(TirTy::Int),
            locals: vec![TirTy::Int, TirTy::Int],
            body: vec![
                TirStmt::Let(0, TirExpr::Int(5)),
                TirStmt::Let(
                    1,
                    TirExpr::MakeClosure {
                        func_index: 1,
                        captures: vec![0],
                        kinds: vec![0],
                        ret_kind: 0,
                        parallel: false,
                    },
                ),
                TirStmt::NativeCall {
                    module: "io".into(),
                    member: "log".into(),
                    args: vec![TirExpr::Local(0)],
                },
                TirStmt::Return(Some(TirExpr::Int(0))),
            ],
        };
        let mut p = program(f);
        optimize_program(&mut p);
        let body = format!("{:?}", p.functions[0].body);
        assert!(
            body.contains("Int(5)"),
            "captured literal must stay in its slot: {body}"
        );
        assert!(
            body.contains("Local(0)"),
            "captured slot read must not be folded: {body}"
        );
    }

    #[test]
    fn impure_dead_store_keeps_its_evaluation() {
        let f = main_fn(
            vec![TirTy::Int, TirTy::Int],
            vec![
                TirStmt::Let(0, TirExpr::Call(0, vec![])),
                TirStmt::Return(Some(TirExpr::Int(1))),
            ],
        );
        let mut p = program(f);
        optimize_program(&mut p);
        let body = &p.functions[0].body;
        assert!(matches!(
            body.first(),
            Some(TirStmt::ExprStmt(TirExpr::Call(..)))
        ));
        assert_eq!(body.len(), 2, "the evaluation must survive as ExprStmt");
    }

    #[test]
    fn non_call_impure_dead_store_is_kept_verbatim() {
        // `NativeCallExpr` is not a valid `ExprStmt` in TIR; the pass must not
        // drop it just because its result slot is unused.
        let f = main_fn(
            vec![TirTy::Int, TirTy::Int],
            vec![
                TirStmt::Let(0, TirExpr::NativeCallExpr {
                    module: "io".into(),
                    member: "print".into(),
                    args: vec![],
                    ret: TirTy::Int,
                }),
                TirStmt::Return(Some(TirExpr::Int(1))),
            ],
        );
        let mut p = program(f);
        p.validate().expect("original valid");
        optimize_program(&mut p);
        p.validate().expect("optimized valid");
        assert!(matches!(
            p.functions[0].body.first(),
            Some(TirStmt::Let(_, TirExpr::NativeCallExpr { .. }))
        ));
    }

    #[test]
    fn unreachable_branch_with_terminators_is_removed() {
        let f = main_fn(
            vec![TirTy::Int, TirTy::Int],
            vec![
                TirStmt::Let(0, TirExpr::Int(2)),
                TirStmt::If {
                    cond: TirExpr::Bool(true),
                    then_body: vec![TirStmt::Return(Some(TirExpr::Local(0)))],
                    else_body: vec![TirStmt::Return(Some(TirExpr::Int(0)))],
                },
                TirStmt::Let(1, TirExpr::Int(9)),
                TirStmt::Return(Some(TirExpr::Int(0))),
            ],
        );
        let mut p = program(f);
        p.validate().expect("original valid");
        optimize_program(&mut p);
        p.validate().expect("optimized valid");
        assert!(
            p.functions[0].locals.is_empty(),
            "both the unreachable declaration and the folded constant can go"
        );
        assert!(!format!("{:?}", p.functions[0].body).contains("Int(9)"));
    }
}
