# 128-bit Tagged Value Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the boxed `NObj` value word with a 128-bit tagged value across the no-VM exe lane, redesign shared-collection storage to lock-free, and keep all other execution lanes byte-identical.

**Architecture:** Introduce one `Value128` type as the single source of truth for tags, then migrate vertical slices: spike the ABI → scalar values → heap pointers and storage → natcode/objify → JIT boundary → VM bridge → remaining symbols → gate/benchmark cutover. Additive first, old `u64` symbols removed only after the new path passes every gate.

**Tech Stack:** Rust 2021, Cranelift 0.137.1 (i128 two-register ABI), Windows GNU toolchain, PowerShell gate scripts.

**Spec:** `docs/superpowers/specs/2026-11-30-tagged-value-design.md` (read this first; it carries the user's three scope decisions and the ARC-00 calls).

## Global Constraints

- `Op` is `#[repr(u8)]` with frozen discriminants; never renumber or delete an opcode (`rust/src/bytecode/instr.rs`).
- `.unbc` magic/version and opcode bytes are a frozen wire format: `scripts/unbc-roundtrip.ps1 -IncludeNegative` must stay 51/51 + 42 identical.
- JIT tag contract has one source (`rust/src/jit_cache.rs`); tag 2 means bail → interpreter, never a user-visible error.
- Cache keys are opaque monotone `Program.id`, never `Rc::as_ptr`.
- Error strings and traceback text are test-visible contracts (`test/negative/manifest.txt`).
- No new external crates; `vendor/` patches only.
- `cargo build --release --workspace` must stay 0 errors / 0 warnings.
- `main.un` is the user's scratch file — never modify or stage it.
- `README.md` ↔ `docs/README.ko.md` stay a pair for user-facing changes.
- No commit without explicit user request per task (AGENTS.md §11).
- Toolchain prefix: `rustup run stable-x86_64-pc-windows-gnu`.
- **Value-word ABI on `x86_64-pc-windows-gnu` is `extern "sysv64"` (Rust) and
  `CallConv::SystemV` (Cranelift).** `extern "C"` uses a hidden pointer in RCX
  plus XMM0 and cannot carry two integer lanes — proven by D-106 spike. Every
  value-carrying symbol and generated caller must switch together, including
  the `--embed` in-process VM path; a mixed surface silently breaks the ABI.
  Object-file entry points (`un_main`, driver) must stay on a matching
  convention or be switched deliberately.
- Blocking gate: `scripts/bench-report.ps1 -Gate -Threshold 10` against the pre-change `results.json` whose absolute path is recorded in Task 9; `bench.ps1 -Compare` is advisory only.

## Review Focus

1. **i64 extremes** — `i64::MIN`/`MAX` must round-trip through `Value128` unchanged. Test: `test/unit/parser/const_fold.un:9-16` plus a new NRT unit test asserting raw word round-trip; owned by Task 2.
2. **Float bit identity** — NaN, `-0.0`, `±Inf` must keep exact bits with no nanbox collision. Test: new NRT unit test in `value.rs`; owned by Task 2.
3. **Concurrent shared collection under D-101** — lock-free list/dict reads must not race with writes on real `go`/`wait` threads. Test: extend `rust/nrt/src/list.rs` concurrency test and `scripts/gowait-parallel.ps1` (9/9 preserved); owned by Task 3.
4. **Error/traceback byte identity** — a 128-bit error value crossing the ABI must produce identical stderr and caret positions. Test: `scripts/exe-diff.ps1` 78/0 + `test/negative/manifest.txt` via `scripts/test.ps1`; owned by Task 8.
5. **`.unbc` wire stability and JIT bail** — widening the JIT result word must not change `.unbc` bytes or turn tag 2 into an error. Test: `unbc-roundtrip.ps1 -IncludeNegative` + strict canary 5/5; owned by Task 6.

---

### Task 0: ABI spike — Cranelift ↔ Rust 128-bit roundtrip

**Files:**
- Create: `rust/nrt/src/value_spike.rs` (throwaway, deleted at task end)
- Modify: `rust/nrt/src/lib.rs` (temporary `#[cfg(test)]` module hook)

**Interfaces:**
- Consumes: nothing.
- Produces: a written decision (in the task commit message + `DECISIONS.md` D-NNN) of the exact Rust `extern "C"` signature and Cranelift call signature that carry a 128-bit value on `stable-x86_64-pc-windows-gnu`.

- [ ] **Step 1: Write the failing test**

In `value_spike.rs`, declare `#[no_mangle] pub extern "C" fn spike_echo(v: u128) -> u128` returning its input, and a `#[test]` that calls it with `[0, 1, i64::MIN as u128, u64::MAX as u128, f64::NAN.to_bits() as u128]`.

- [ ] **Step 2: Run the test to confirm the Rust side compiles**

Run: `rustup run stable-x86_64-pc-windows-gnu cargo test --release -p nrt spike_echo -- --nocapture`
Expected: PASS for the Rust-to-Rust call; record the symbol name.

- [ ] **Step 3: Add a Cranelift caller**

Using `JITBuilder` as in `rust/src/natcode.rs:132`, build a one-function module that declares `spike_echo` with two `I64` params and two `I64` returns, calls it with a known pair, and returns the pair. Assert the observed bits equal the input in a `#[test]`.

- [ ] **Step 4: Run and record the ABI decision**

Run: `rustup run stable-x86_64-pc-windows-gnu cargo test --release -p nrt spike_clif_roundtrip -- --nocapture`
Expected: PASS with exact bit equality. If the two-register convention differs from the assumption, fix the signature in this task only and re-run. Delete `value_spike.rs` and the lib.rs hook afterward.

- [ ] **Step 5: Commit**

`git add docs/project/DECISIONS.md && git commit -m "spike: prove 128-bit value ABI between Cranelift and NRT"`

---

### Task 1: Define `Value128` as single source of truth

**Files:**
- Create: `rust/nrt/src/value.rs`
- Modify: `rust/nrt/src/lib.rs` (export module)

**Interfaces:**
- Consumes: ABI decision from Task 0.
- Produces: `pub struct Value128 { lo: u64, hi: u64 }` with `const fn` constructors `int(i64)`, `float(f64)`, `boolean(bool)`, `none()`, `ptr(u64)`, `err(u64)`; accessors `tag()`, `as_i64()`, `as_f64()`, `as_ptr()`; and `pub const` tag values. All NRT and compiler code will import these constants instead of duplicating literals.

- [ ] **Step 1: Write the failing contract test**

In `value.rs` `#[cfg(test)] mod tests`, assert every constructor's `tag()` matches its own constant, and that constructors are `const fn` (use them in a `const`).

- [ ] **Step 2: Run to see it fail**

Run: `rustup run stable-x86_64-pc-windows-gnu cargo test --release -p nrt value::tests`
Expected: FAIL — module does not exist yet.

- [ ] **Step 3: Implement `Value128`**

Define the struct, tag constants and constructors. Keep `lo`/`hi` public to the crate so later tasks can pattern-match without accessors in hot paths. Document the bit layout at the top of the file.

- [ ] **Step 4: Run the test**

Run: `rustup run stable-x86_64-pc-windows-gnu cargo test --release -p nrt value::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

`git add rust/nrt/src/value.rs rust/nrt/src/lib.rs && git commit -m "feat(nrt): add Value128 tagged value type"`

---

### Task 2: Scalar values — Int/Float/Bool/None through `Value128`

**Files:**
- Modify: `rust/nrt/src/obj.rs`, `rust/nrt/src/native.rs`, `rust/nrt/src/value.rs`
- Test: `rust/nrt/src/value.rs` (new tests), `test/unit/parser/const_fold.un`, `test/unit/native/types.un`

**Interfaces:**
- Consumes: `Value128` from Task 1.
- Produces: `unrt_int`, `unrt_float`, `unrt_bool`, `unrt_none` returning `Value128`; `unrt_obj_int`/`unrt_obj_float` accepting `Value128`. Error tag remains a heap handle per spec.

- [ ] **Step 1: Add round-trip tests for Review Focus 1 and 2**

In `value.rs`, add `int_extremes_round_trip` asserting `Value128::int(i64::MIN).as_i64() == i64::MIN` and `i64::MAX`; add `float_bits_round_trip` asserting bit equality for `NAN`, `-0.0`, `±Inf`, and a normal value.

- [ ] **Step 2: Run and confirm failure**

Run: `rustup run stable-x86_64-pc-windows-gnu cargo test --release -p nrt value::tests`
Expected: FAIL — constructors not yet used by `unrt_*` bridges.

- [ ] **Step 3: Migrate scalar bridges**

Change only the scalar constructors/accessors in `obj.rs` and `native.rs` to `Value128`; leave every other symbol on `u64` for now. Keep the old functions as `#[no_mangle]` aliases with their original signatures so this slice stays compilable.

- [ ] **Step 4: Run scalar tests and the fast gates**

Run: `cargo test --release -p nrt value::tests`, `powershell -File scripts\test.ps1`, `powershell -File scripts\unbc-roundtrip.ps1 -IncludeNegative`
Expected: all PASS; test.ps1 1638/0; unbc 51/51 + 42 identical.

- [ ] **Step 5: Commit**

`git add rust/nrt/src/{obj.rs,native.rs,value.rs} && git commit -m "feat(nrt): scalar values use Value128"`

---

### Task 3: Heap pointers and lock-free collection storage

**Files:**
- Modify: `rust/nrt/src/list.rs`, `dict.rs`, `class.rs`, `obj.rs`, `value.rs`
- Test: `rust/nrt/src/list.rs` concurrency test, `scripts/gowait-parallel.ps1`

**Interfaces:**
- Consumes: `Value128::ptr(u64)` from Task 1; concurrency rule written to `DECISIONS.md` at the start of this task.
- Produces: `unrt_list_get`/`set`/`push`/`pop` and dict/class field ops taking/returning `Value128`; shared collection reads using atomic snapshots instead of `Mutex<Vec<u64>>`.

- [ ] **Step 1: Write the concurrency contract and the failing test**

Append to `DECISIONS.md` the lock-free synchronization rule (which concurrent reads/writes are legal and what orders them). In `list.rs`, add a test with N reader threads and one writer on the same list handle asserting every observed element is a valid old-or-new value, never torn.

- [ ] **Step 2: Run and confirm failure**

Run: `rustup run stable-x86_64-pc-windows-gnu cargo test --release -p nrt list::tests::concurrent_snapshot`
Expected: FAIL — storage is still `Mutex<Vec<u64>>`.

- [ ] **Step 3: Replace per-cell storage**

Replace `LIST_DATA: Mutex<Vec<Arc<Mutex<Vec<u64>>>>>` with an atomic-snapshot representation that preserves D-101 `go`/`wait` semantics and the decision in Step 1. Migrate list symbols to `Value128` while keeping `u64` aliases until Task 9.

- [ ] **Step 4: Run NRT tests and concurrency gate**

Run: `cargo test --release -p nrt`, `powershell -File scripts\gowait-parallel.ps1`
Expected: all PASS; gowait 9/9.

- [ ] **Step 5: Commit**

`git add docs/project/DECISIONS.md rust/nrt/src/{list.rs,dict.rs,class.rs,obj.rs} && git commit -m "refactor(nrt): lock-free Value128 collection storage"`

---

### Task 4: natcode and objify emit `Value128`

**Files:**
- Modify: `rust/src/natcode.rs`, `rust/src/objify.rs`
- Test: `rust/src/natcode.rs` codegen tests, `scripts/exe-diff.ps1`

**Interfaces:**
- Consumes: `Value128` ABI from Tasks 2–3; Task 0's signature decision.
- Produces: plain-exe functions whose parameters, locals and returns are two-lane values; `un obj` emits matching symbols.

- [ ] **Step 1: Add a codegen assertion**

In `natcode.rs` tests, assert that for `NativeMode::Obj` a function `fn f(x: int) -> int` declares its signature with two `I64` lanes for `x` and for the return, and that no `unrt_obj_int` box call is emitted on the scalar path.

- [ ] **Step 2: Run and confirm failure**

Run: `rustup run stable-x86_64-pc-windows-gnu cargo test --release -p unvm natcode::tests`
Expected: FAIL — signatures still single-lane.

- [ ] **Step 3: Widen internal signatures and calls**

Change `internal_signature` and all `emit_*` value paths in `natcode.rs` and `objify.rs` to the two-lane convention using `CallConv::SystemV`; keep scalar arithmetic as direct `iadd`/`fadd` on the lanes (`natcode.rs:5207-5236` pattern). Verify `un_main`/driver entry points stay on a matching convention (D-106 concern 2).

- [ ] **Step 4: Run build, tests and exe-diff**

Run: `cargo build --release --workspace`, `cargo test --release --workspace`, `powershell -File scripts\exe-diff.ps1`
Expected: build 0/0, tests PASS, exe-diff 78/0.

- [ ] **Step 5: Commit**

`git add rust/src/natcode.rs rust/src/objify.rs && git commit -m "refactor(codegen): emit 128-bit Value128 in plain build"`

---

### Task 5: JIT boundary — arguments and result

**Files:**
- Modify: `rust/src/jit_cache.rs`, `rust/src/jit_bc.rs`, `rust/src/jit_fast.rs`, `rust/src/vm/mod.rs`
- Test: `rust/src/vm/tests.rs`, `test/jit/strict*.un`

**Interfaces:**
- Consumes: Task 4's two-lane convention.
- Produces: `JitEntry` and `vm::jit_call` using two-lane args and a 128-bit result word; `ArgKind`/`param_tags` re-derived; tag 2 still means bail.

- [ ] **Step 1: Add Review Focus 5 tests**

In `vm/tests.rs`, assert the hidden result slot is 16 bytes and that a forced tag-2 result re-runs the proto in the interpreter with byte-identical output.

- [ ] **Step 2: Run and confirm failure**

Run: `rustup run stable-x86_64-pc-windows-gnu cargo test --release -p unvm vm::tests`
Expected: FAIL — result slot still 8 bytes.

- [ ] **Step 3: Widen JIT call contract**

Change the result pointer, `ArgKind` payload encoding and `vm::jit_call` to two lanes; keep eligibility and bail semantics unchanged. Update `jit_cache.rs` tag constants to import from `nrt::value` rather than duplicating.

- [ ] **Step 4: Run differential and strict canaries**

Run: `powershell -File scripts\differential.ps1`, then `UV_JIT=2` on all five `test/jit/strict*.un` files, `powershell -File scripts\unbc-roundtrip.ps1 -IncludeNegative`
Expected: differential 102/0; canaries 5/5 exit 0; unbc 51/51 + 42 identical.

- [ ] **Step 5: Commit**

`git add rust/src/jit_cache.rs rust/src/jit_bc.rs rust/src/jit_fast.rs rust/src/vm/mod.rs rust/src/vm/tests.rs && git commit -m "refactor(jit): widen call contract to Value128"`

---

### Task 6: VM interpreter bridge and `unrt.rs`

**Files:**
- Modify: `rust/src/runtime/obj.rs`, `rust/src/unrt.rs` (+ VM payload files as needed)
- Test: `scripts/differential.ps1`, `scripts/test.ps1`

**Interfaces:**
- Consumes: Task 5's JIT contract.
- Produces: a documented decision (builder's call from the spec) of convert-vs-represent for `Obj`, implemented so `un run` stays byte-identical.

- [ ] **Step 1: Record the decision and add a bridge test**

Append the convert-vs-represent decision to `DECISIONS.md`. Add a test that runs one `.un` fixture through `un run` and the plain exe and compares stdout byte-for-byte (the `exe-diff` pattern) for a scalar + list + error case.

- [ ] **Step 2: Run and confirm failure**

Run: `powershell -File scripts\exe-diff.ps1`
Expected: FAIL for the new case — bridge not implemented.

- [ ] **Step 3: Implement the chosen bridge**

Add `Value128 ↔ Obj` conversion at the boundary only; do not change VM internal representation unless the recorded decision says so.

- [ ] **Step 4: Run full gates**

Run: `powershell -File scripts\exe-diff.ps1`, `powershell -File scripts\differential.ps1`, `powershell -File scripts\test.ps1`
Expected: 78/0, 102/0, 1638/0.

- [ ] **Step 5: Commit**

`git add docs/project/DECISIONS.md rust/src/runtime/obj.rs rust/src/unrt.rs && git commit -m "feat(vm): bridge interpreter values to Value128"`

---

### Task 7: Migrate remaining `unrt_*` symbols

**Files:**
- Modify: all remaining `rust/nrt/src/*.rs` files with `#[no_mangle] pub extern "C"` value parameters
- Test: `scripts/compile-check.ps1`, `scripts/edge-fuzz.ps1`

**Interfaces:**
- Consumes: Tasks 2–3 and 5.
- Produces: ~80 value-carrying symbols (including `*mut u64` out-params and `*const u64` arrays) on `Value128`; `u64` aliases still present.

- [ ] **Step 1: Generate and commit the symbol inventory**

Produce a table of every `#[no_mangle] pub extern "C"` symbol whose signature mentions `u64` and classify it value-carrying vs opaque handle. Commit the table as `docs/project/VALUE128_ABI_INVENTORY.md`.

- [ ] **Step 2: Migrate in batches with a gate after each**

For each batch (native dispatch, collections, class, strings, parallel, error), change signatures to `Value128`, run `cargo build --release --workspace` and `cargo test --release --workspace`. Expected: 0/0 and all tests PASS after each batch.

- [ ] **Step 3: Run consumer gates**

Run: `powershell -File scripts\compile-check.ps1`, `powershell -File scripts\edge-fuzz.ps1`
Expected: 42/0 and 7/0.

- [ ] **Step 4: Commit**

`git add rust/nrt/src docs/project/VALUE128_ABI_INVENTORY.md && git commit -m "refactor(nrt): migrate remaining unrt_* symbols to Value128"`

---

### Task 8: Remove the old `u64` ABI and verify error paths

**Files:**
- Modify: all files touched in Tasks 2–7 (remove compatibility aliases)
- Test: `scripts/test.ps1`, `scripts/exe-diff.ps1`, `test/negative/manifest.txt`

**Interfaces:**
- Consumes: Task 7.
- Produces: a single `Value128` ABI with no dual surface.

- [ ] **Step 1: Add Review Focus 4 test**

Add a negative fixture whose error crosses three call frames and compare `un run` vs plain exe stderr byte-for-byte. Run it and confirm FAIL while aliases remain (the old path bypasses the new tag).

- [ ] **Step 2: Remove aliases and fix any divergence**

Delete the temporary `u64` aliases. Keep error objects, pending cells, traceback frames, and `unrt_wait` trace merging per the spec's ARC-00 call.

- [ ] **Step 3: Run full gate battery**

Run: `cargo build --release --workspace`, `cargo test --release --workspace`, `scripts/test.ps1`, `scripts/differential.ps1`, `scripts/unbc-roundtrip.ps1 -IncludeNegative`, `scripts/compile-check.ps1`, `scripts/exe-diff.ps1`, `scripts/edge-fuzz.ps1`, `scripts/gowait-parallel.ps1`, strict canaries 5/5.
Expected: 0/0, 484 passed, 1638/0, 102/0, 51+42/0, 42/0, 78/0, 7/0, 9/9, 5/5.

- [ ] **Step 4: Commit**

`git add -A && git commit -m "refactor: remove u64 ABI aliases, single Value128 surface"`

---

### Task 9: Benchmark promotion and docs

**Files:**
- Modify: `README.md`, `docs/README.ko.md`, `AGENTS.md`, `docs/spec/ARCHITECTURE.md`, `docs/spec/BYTECODE.md`, `docs/project/DECISIONS.md`
- Test: `scripts/bench.ps1 -Group all -Report`, `scripts/bench-report.ps1 -Gate -Threshold 10`

**Interfaces:**
- Consumes: Task 8.
- Produces: final BENCHMARK.md and a recorded promotion decision.

- [ ] **Step 1: Freeze the baseline artifact**

Copy the pre-change `bench/results/<stamp>/results.json` path into `DECISIONS.md` as the blocking-gate baseline. Record the absolute path verbatim.

- [ ] **Step 2: Run the new benchmark**

Run: `powershell -File scripts\bench.ps1 -Group all -Report`
Expected: exit 0; BENCHMARK.md regenerated with both the old and new numbers available in `bench/results/`.

- [ ] **Step 3: Run the blocking gate**

Run: `powershell -File scripts\bench-report.ps1 -Gate -Threshold 10`
Expected: `GATE OK`. Any lane regressing >10% blocks promotion and returns to Task 3/4.

- [ ] **Step 4: Update paired docs**

Update `README.md` and `docs/README.ko.md` together; record the measured deltas in `DECISIONS.md`.

- [ ] **Step 5: Commit**

`git add -A && git commit -m "docs: record Value128 rollout and benchmark promotion"`

---

## Self-Review

- **Spec coverage:** tasks 0–9 cover ABI spike, `Value128`, scalar/heap migration, lock-free storage, natcode/objify, JIT, VM bridge, remaining symbols, alias removal, gate/benchmark, and paired docs. The spec's delegated builder decisions are placed in the owning task's Step 1 (concurrency rule, VM bridge, header renumbering, lane order is fixed by the task sequence, worktree split is an execution detail).
- **Step scan:** every step names one action and a checkable result; no TBD lines remain.
- **Type consistency:** `Value128`, `Value128::int/float/boolean/none/ptr/err`, `tag()/as_i64()/as_f64()/as_ptr()` are used consistently across Tasks 1–8.
- **Review Focus:** all five items have a named owning task with a concrete test.
- **Proportion:** the plan is shorter than the full implementation it describes; no function bodies are transcribed except the Task 0 spike signature and Test 1 assertions.
