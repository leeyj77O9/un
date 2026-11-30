# Design: 128-bit tagged value representation for the no-VM exe

**Date:** 2026-11-30
**Status:** design settled 2026-11-30 (builder-check questions resolved by the user); implementation plan pending
**Owner:** ARC-00 (coordination); CMP-05 (compiler/VM/JIT), NRT-06 (nrt runtime), QA-09 (gates)

## Intent and why

The benchmark still has 18 of 25 exe lanes slower than Node.js/V8: rle 47.5×,
enum 39.2×, set 24.3×, inherit 23.5×, class 22×, regex 21.4×, mergesort 20.4×,
matrix 20.2×, qsort 15.2×, sieve 8.4×, closure 6.9×.

Root-cause analysis (measured, not guessed):

1. **Boxed representation.** Every value is a 24-byte `NObj {tag,a,b}` plus a
   separately heap-allocated payload (`rust/nrt/src/obj.rs:9-16,53-55`). Integer
   arithmetic is already emitted as direct Cranelift `iadd`/`fadd`
   (`rust/src/natcode.rs:5207-5236`), but values cross module boundaries as
   boxed handles, so box/unbox and pointer chasing happen at every call.
2. **Per-element lock.** List reads take an atomic cache lookup plus a
   per-cell `Mutex` (`rust/nrt/src/list.rs:37-69`). D-101 makes real threads the
   default in plain builds, so the lock is required. D-104 proved that reducing
   FFI count alone gives ~0% (a fused checked getter missed the lock cost), so
   the lock and boxed payload — not FFI frequency — dominate.
3. **String/collection allocation and dynamic dispatch.** Each concat allocates
   a `String` and an `NObj` (`rust/nrt/src/strings.rs:78-92`); native calls walk
   a string-match dispatch chain (`rust/nrt/src/native.rs:761-781`).
4. **Indirect calls.** V11 devirtualization improved closure 4.59×, proving
   call overhead is material; multi-target and class-method calls remain indirect.

V2–V11 and the D-104 ABI experiment exhausted incremental wins. The remaining
gap is the representation itself: V8 keeps small integers and doubles inline in
a tagged word and uses monomorphic machine code; Un boxes everything and locks
per element. The user chose a full representation change over incremental
hardening.

## Goals

- Represent Int (full i64 range), Float (full f64 range), Bool, None and heap
  pointers in one 128-bit value with no heap allocation for scalars.
- Keep every observable behavior byte-identical: `un run`, plain `un build`,
  `un build --embed`, `un obj`, JIT bail semantics, error strings, tracebacks.
- Close or substantially narrow the 18 slow lanes; do not trade correctness for
  speed.
- Keep the existing gate battery at its current strength (no skipped tests, no
  weakened thresholds).

## Non-goals

- Changing language semantics, `Op` discriminants, the `.unbc` wire format, or
  the set of supported language features.
- Adding a garbage collector or weak references (D-093).
- Making V8-style adaptive profiling/JIT (approach C from the brainstorm).
- Replacing the bytecode JIT or the cooperative `un run` execution model.

## Anti-goals (would make this a failure even if fast)

- Silently narrowing Int to 48/52 bits. The i64 extremes are test-visible:
  `test/unit/parser/const_fold.un:9-16`, `test/unit/native/types.un:39-40`,
  `test/compile/exceptions.un:88`, `test/unit/native/math.un:44-46`.
- Leaving two value representations live in the exe lane without an explicit,
  measured conversion boundary — that would add a new box/unbox hop and could
  be slower than today.
- Weakening `differential`, `exe-diff`, `unbc-roundtrip`, or strict canaries to
  get green.

## Constraints (frozen invariants from AGENTS.md / architecture-audit)

- `Op` is `#[repr(u8)]` with frozen discriminants; `.unbc` magic/version and
  opcode bytes are a wire format. `.unbc` does not encode runtime values, so a
  runtime representation change should not touch it — this must be verified,
  not assumed.
- JIT tag contract has one source (`rust/src/jit_cache.rs`); tag 2 means bail
  and must re-run in the interpreter. A 128-bit result word changes the hidden
  result pointer layout.
- Cache keys are opaque monotone `Program.id`, never `Rc::as_ptr`.
- Error strings are a test-visible contract (`test/negative/manifest.txt`).
- Paired user docs `README.md` ↔ `docs/README.ko.md` must stay in sync.
- `main.un` is the user's scratch file — never modify or stage it.
- Public `unrt_*`/`nrt_*` ABI changes require explicit user/ARC-00 approval;
  this design has been approved in principle (user selected B2) but exact
  signatures are still subject to the approval recorded in D-NNN to be written.

## Approaches considered

| Approach | What it is | Trade-off | Verdict |
| --- | --- | --- | --- |
| A | Incrementally inline hot paths and remove locks on statically single-threaded programs | Medium risk, proven patterns (V6–V11), but leaves boxed model in place | Set aside at user's direction |
| B1 | 64-bit nanbox: Float inline, Int stays boxed | Lowest risk, only float lanes improve | Rejected — too narrow |
| B3 | 64-bit Smi-style: Int 48-bit inline with overflow box, Float nanbox | Preserves semantics, most loop values inline, but every lowering needs an inline/boxed branch | Rejected at user's direction |
| **B2** | **128-bit tagged value: Int, Float, Bool, None and pointers all inline** | **Full coverage, no overflow fallback; but every FFI/JIT/VM boundary becomes 2 registers** | **Chosen** |
| B4 | Force Int to 52 bits, error on overflow | Breaks i64 range tests | Rejected — semantic change |

B2 was chosen because it is the only option that removes the boxed
representation everywhere without a dual-path fallback, at the cost of a much
wider ABI change.

## Decided design (what the builder should implement)

- **Value word:** 128 bits, little-endian, with a 3-bit tag in the low bits of
  the first 64-bit lane: Int, Float, Bool/None, heap pointer, error. Exact tag
  assignment is a builder decision to be recorded in a single source of truth
  mirroring `jit_cache.rs`'s current role.
- **Int:** full i64 in bits 64..127 (or the upper lane of the chosen layout).
  No overflow fallback — the full range must round-trip.
- **Float:** full f64, bits 64..127, disjoint tag from Int so no NaN payload
  trick is needed. This is the reason 128 bits were chosen over 64.
- **Heap values:** Str/List/Dict/Set/Class/Closure/Instance/Bytes/Tup carry a
  pointer in the payload lane. The pointed-to objects may keep their current
  `NObj`-like headers; the *value* crossing the ABI is the 128-bit word.
- **Scope — full redesign (user decision):** this change is **not** limited to
  the value word. The per-cell `Mutex` storage behind lists/dicts/sets/classes
  (`rust/nrt/src/list.rs:15-69`, `class.rs` FIELD_ARENA) is redesigned so value
  word and storage are handled together. D-104 showed FFI-count-only changes
  miss the lock cost, so leaving storage untouched would not close the gap.
- **C ABI — full approval (user decision):** all `unrt_*` functions that carry
  values change to the 128-bit word, including out-parameters and array
  pointers currently typed `*mut u64`/`*const u64` (e.g. `unrt_go`, `unrt_wait`,
  `unrt_list_from_elems`, `unrt_dict_from_pairs`, `unrt_take_error`,
  `unrt_write_error`). Roughly 80 exported symbols are in scope. The old
  `u64` surface may be removed after cutover; no dual-representation surface is
  retained long-term. On the Windows GNU target this is a two-register ABI; the
  exact signature attribute and calling convention are a builder decision that
  must be validated with a tiny Cranelift↔Rust roundtrip spike before mass
  migration. **Spike result (D-106):** on `x86_64-pc-windows-gnu` the required
  convention is `extern "sysv64"` (Rust) + `CallConv::SystemV` (Cranelift),
  two `I64` lanes in RDI/RSI → RAX/RDX. `extern "C"` passes a pointer in RCX
  plus XMM0 and cannot carry the two lanes.
- **Compiler/JIT:** `natcode` and `objify` emit two-lane values; the bytecode
  JIT's hidden result pointer changes from `(value,tag)` to one 128-bit word.
  `jit_bc` eligibility and bail semantics stay unchanged.
- **VM:** decide explicitly (builder call) whether the interpreter's `Obj =
  Rc<RefCell<ObjData>>` also becomes 128-bit or whether `un run` keeps its
  existing boxed representation behind a conversion bridge. State the decision
  and its measured cost in the plan.
- **Concurrency — lock-free (user decision):** shared collections are
  redesigned to lock-free/atomic storage, not left behind per-cell mutexes.
  D-101's default real-thread `go`/`wait` contract must still hold: concurrent
  reads/writes of shared lists, dicts, classes and closures need an explicit
  synchronization rule and a defined legal-access model. The rule is a builder
  decision but must be written into `DECISIONS.md` before implementation; wrong
  guesses here mean data races, not just slower code.
- **Migration:** additive first — introduce the 128-bit ABI alongside the
  current one, convert one lane (plain exe) end-to-end, verify, then cut over
  the remaining consumers and remove the old path in a separate step. The old
  `u64` surface is temporary scaffolding only.
- **Verification:** full gate battery after each vertical slice; benchmark with
  `scripts/bench.ps1 -Group all -Report` and compare against the pre-change
  CSV. Any lane regressing by more than 10% blocks promotion.

## What is left to the builder (explicitly delegated)

These are implementation calls, not user decisions:

1. Exact tag bit layout and which lane holds scalar payloads.
2. How to express the 128-bit ABI in Rust `extern "C"` and Cranelift on
   Windows GNU, proven by a throwaway spike before touching production code.
3. Whether the VM/interpreter is converted or bridged, with a measured answer.
4. Whether heap object headers stay `NObj` or shrink, and how tags are
   renumbered (keeping the frozen VM tag table in sync).
5. Order of lane migration and the exact per-slice gate subset.
6. File ownership/worktree split under `docs/OPENCODE_SESSION_SYSTEM.md`.

## User decisions from builder check

1. **Scope:** full redesign — value word *and* per-cell lock / collection
   storage. Not value-word-only, not deferred to a second phase.
2. **ABI approval:** full — ~80 value-carrying `unrt_*` symbols plus out-param
   and array-pointer forms; old `u64` surface removed after cutover.
3. **Concurrency:** lock-free redesign of shared collections under D-101's
   default real threads, with an explicit synchronization contract.

## Builder-check resolutions (ARC-00 calls; not user decisions)

A fresh reviewer raised six scope questions. Three are resolved here as my
calls; the other three are escalated to the user and are listed in the chat.

- **Error semantics:** errors remain heap objects (tags 5/10) with task-local
  pending cells, traceback registration and `unrt_wait` trace merging exactly
  as today. The value word only carries their handle; only tag numbers move.
  Rationale: changing error propagation to value-based would rewrite try/catch,
  call and parallel error paths with no measured benefit, and risks the
  byte-identical error-string/traceback contract.
- **Blocking regression gate:** `powershell -File scripts\bench-report.ps1 -Gate
  -Threshold 10` is the pass/fail check, using `bench/results/<pre-change-stamp>/
  results.json` frozen before the first migration slice (path recorded in the
  plan). Gate lanes follow `docs/guides/BENCHMARK_GUIDE.md` (`unjit`, `build`,
  `python`, `node`; `unvm` is advisory). `bench.ps1 -Compare` is advisory only
  and is not a promotion criterion.
- **JIT boundary width:** both host→JIT *arguments* and the hidden result
  pointer become two-lane 128-bit values. `ArgKind`, `param_tags` bit spaces and
  the class-method receiver slot are re-derived accordingly; eligibility and
  bail semantics stay unchanged.

## Approval gate

Nothing is implemented until this document is approved. After approval the
next step is `superpowers:writing-plans`, not implementation.
