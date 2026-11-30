# docs/spec/ARCHITECTURE.md

How the Rust implementation of Un is put together. This document describes
the code as it is today; `docs/project/PROJECT_AUDIT.md` records the audit findings
and `docs/project/REFACTOR_LOG.md` records what landed.

## 1. Overview

```
   .un source ──► Lexer ──► Parser ──► Optimizer (desugar+fold) ──► Bytecode compiler
                                                                          │
                            .unbc container ◄────────────────────────────┘
                                    │                                        │
                                    ▼                                        ▼
                          unbc::read (validate) ────────────► Register VM  ──►  Cranelift JIT
                                                                   │             (Int/Float subset)
                                                                   ▼
                                                          runtime::obj / collections / iters
                                                                   │
                                                                   ▼
                                                        native::* (io, fs, re, math, ...)
```

On the interpreter path (`un run`, deprecated `un native`, also `un obj` and `un build --embed`)
the runtime is single-threaded and cooperative: `go`/`wait`, `pool` and `lock` all
execute on the calling thread (historical basis: `docs/project/DECISIONS.md`
D-012, D-054). **As of D-101 (`e95c693`) the default plain no-VM `un build` is the
exception**: its TIR `MakeClosure`/`Await` carries `parallel = true` and calls
`unrt_go`/`unrt_wait` on a thread pool, with no flag required. `--parallel`/
`UN_PARALLEL=1` are retained but now only gate the thread-backed `flow`/`pool`/
`atomic` shims. VM-facing lowering keeps deferred cooperative execution.

## 2. Pipeline

| Stage | Module | Notes |
| --- | --- | --- |
| lex | `rust/src/lexer.rs` | indentation-based tokens; `Source` is mutated to record ignored new lines |
| parse | `rust/src/parser.rs` | recursive descent with a precedence table (`get_binary_precedence`); `Rc<Source>` is the only shared state |
| optimize | `rust/src/optimize.rs` | constant folding + dead-branch elimination + desugaring (`desugar_local`) in a single bottom-up pass |
| compile | `rust/src/compiler.rs` | stack machine → `Proto` per function; slot table for locals; peephole fuses `a*b+c` into `FusedIntMulAdd` |
| translate | `rust/src/vm/transfer.rs` | stack → register translation; register count is `locals + max_stack_depth + 1`, capped at 256 |
| validate | `rust/src/bytecode/mod.rs` | opcode contract, register limit, source-map length + span bounds invariant |
| execute | `rust/src/vm/mod.rs` | register VM; `match` dispatch on `Op` |
| typeck | `rust/src/typeck.rs` | Compile Mode: static checks, inference and diagnostics (`un check`) |
| tir | `rust/src/tir.rs` | Compile Mode: typed IR, core eligibility, generic monomorphization |
| natcode | `rust/src/natcode.rs` | Compile Mode: Cranelift native codegen; in-process entries in `jit_cache::TIR_FNS` (**deprecated** TIR→VM JIT path, D-105 — removal planned in Phase 3; `un obj`/`un build` codegen is unaffected) |
| objify | `rust/src/objify.rs` | `.unbc` → relocatable `.obj` (Int core subset) |
| debug | `rust/src/dap.rs` | opt-in `un dap` stdio DAP (bytecode-only phase 1); `.unbc` source_map → source-line 검증, 기본 경로 무변경 |
| abi | `rust/src/unrt.rs`, `rust/nrt/` | `unrt_*`/`nrt_*` C ABI; `libnrt.a` is the no-VM runtime behind plain `un build` |

Compile Mode's `parse → optimize → typeck → tir → natcode` pipeline and the
`.obj`/no-VM executable path are documented in
[`COMPILE_DESIGN.md`](../compile/COMPILE_DESIGN.md) and
[`OBJ_MILESTONES.md`](../compile/OBJ_MILESTONES.md).

**Deprecation notice (D-105, Phase 2 of 3):** the `un native` command and its
in-process TIR→VM-JIT route (`typeck → tir → natcode::native_compile →
jit_cache::TIR_FNS → VM`) still work today but are deprecated and will be removed
in Phase 3. `un check` (typecheck) and `un build` (plain or `--embed`, native exe)
are the replacements. The `.obj`/no-VM codegen path (`natcode::obj_compile`,
`objify`, `unrt_*`/`nrt_*` ABI) is **not** deprecated.

## 3. Object model

`rust/src/runtime/obj.rs`

```rust
pub type Obj = Rc<RefCell<ObjData>>;

pub struct ObjData {
    pub type_name: Rc<str>,     // runtime type ("int", "str", class name, ...)
    pub declared: Rc<str>,
    pub types: Types,            // ["obj", "int"] style union
    pub self_: Option<Obj>,      // bound receiver (class methods)
    pub super_: Option<Obj>,
    pub parents: Vec<Obj>,
    pub members: Vec<(String, Obj)>,   // instance fields, in assignment order
    pub annotations: Vec<(String, Obj)>,
    pub payload: Payload,        // 32 variants
}
```

- Scalars are **interned**: `obj::int` → `world::int_cached` (cache window
  `-1024..100000`), `obj::str` → `world::str_pooled` (pool of ≤10,000 strings
  of ≤1,000 chars), `obj::boolean` → `world::bool_obj`.
- `Payload` carries the value: `Int`, `Float`, `Str`, `Bool`, `Date`, `List`,
  `Bytes(Vec<u8>)` (dedicated byte-string representation, D-098), `Dict`, `Set`,
  `Tup`, `Stru`, `Enu`, `Json`, `Func`, `Property`, `FieldRef`, `Iter`, `Future`,
  `Pool`, `Lock`, `AtomicInt`, `AtomicBool`, `Stream`, `Random`, `HttpClient`,
  `WebSocket`, `TObj`, `Spread`, `Stopwatch`.
  `none` and `null` have no payload variant of
  their own — they are `Plain` objects distinguished by their `type_name`.
- Attribute lookup: `get_attr_from` → instance members → bound method →
  super chain → parents; missing members raise
  `'{type}' object has no attribute '{name}'`.

### Collections

`rust/src/runtime/collections.rs` implements the `KeyMap` (insertion-ordered
bucket-chained hash table, `docs/project/DECISIONS.md` D-065) which backs `dict` and
`set`, plus `list`, `tuple`, `struct`, `enum`, `json` and `TObj` payloads.

## 4. VM

`rust/src/vm/mod.rs`

- **Locals live in the scope slot table**, not in registers. Registers hold
  expression temporaries only; the scratch area starts after the local slots
  (`transfer.rs:29`), so register pressure equals expression depth.
- **Arguments live in a separate `ArgFrame` stack** (`vm::mod::ArgFrame`).
- Closures capture the whole `Context`; there is no upvalue cell and
  `LoadUpv`/`StoreUpv` are ABI placeholders that are never emitted.
- Exception handling uses a `TryEntry` stack. The recorded handler depth
  (`TryEntry.acc_depth`) is read on handler entry to truncate the argument
  frame (`vm::mod` handler-entry `args.truncate`) — TD-12 is resolved.
- `PLAN_CACHE` (thread-local) maps `program.id` → `(Rc<Program>, Rc<Plan>)`.
  It is bounded to 64 entries with FIFO eviction by first insertion
  (`PLAN_CACHE`, `PLAN_CACHE_LIMIT = 64`); insert-beyond-limit drops the
  oldest entry's `Rc<Program>`/`Rc<Plan>`, and a later hit recompiles from
  the program passed to `plan_for`. Keys are opaque monotone `Program.id`s,
  so a pointer collision cannot serve a stale plan (TD-03 resolved).

## 5. JIT

`rust/src/jit_bc.rs`, `rust/src/jit_cache.rs`, `rust/src/jit_fast.rs`

- The JIT translates the **register plan** of a proto into Cranelift IR.
  It supports the Int subset: parameters, locals, `iter.range` loops,
  integer arithmetic (with constant divisors for `//` and `%`), comparisons,
  `FusedIntMulAdd`, plus the IntVec/IntDict and class-method intrinsics and
  the `math.<fn>` Float intrinsics (sin/sqrt/floor/… — sqrt of a negative
  number and log of a non-positive number bail to the interpreter, which
  raises the exact Un error).
- Values are tagged: `0` = Int, `1` = Float (IEEE-754 bits), `2` = runtime
  bail (the interpreter takes over), `3` = Bool, `5` = None, `6` = IntList.
  The tag is written through a hidden pointer to a `(value, tag)` pair
  (`rust/src/jit_cache.rs`: `TAG_NONE`, `TAG_INTLIST`; `4` is unused).
- Float compares (`Lt/Le/Gt/Ge/Eq/Ne`) are native; mixed Int/Float operands
  promote with `fcvt_from_sint`; NaN semantics match Rust.
- Eligibility is decided by `precheck_fn`. Compilation is **lazy**: eligible
  protos are compiled on the first call through `try_call_jit` (one attempt
  per program). Protos that cannot be compiled are not registered at all;
  the caller falls back to the interpreter. Zero-argument user functions are
  eligible; compiler-synthesized protos (`<classes_init>`, `defer`, `go`,
  `lambda`) are explicitly excluded. `UV_JIT=2` strict canaries now cover Int,
  Float math, IntVec/IntDict with nested calls, Int-field class methods, and
  arithmetic/bit ops (`test/jit/strict*.un`, 5 fixtures across 3 CI steps).
- Class methods are eligible: the hidden `self` pointer arrives as a raw
  `Rc<ObjData>` at ABI position 2 (after the hidden result pointer and the
  `param_tags` hidden argument) and is pinned to local slot 0 in the entry
  block. `self.<Int>` get/set is a **name-checked** intrinsic that verifies
  `[member name == field name ∧ payload == Int]` at call time; a mismatch
  bails to the interpreter (tag = 2). Constructors and non-Int-field methods
  still bail (by design), as do anything that cannot lift into the Int/Float
  value model.
- The JIT FFI ABI is `(hidden result ptr, param_tags: i64, args...)`.
  `param_tags` bit `p` is set iff argument `p` is a borrowed IntVec arena
  handle rather than a plain Int (plain Ints ≥ `ID_BASE` never reach the
  JIT). A per-proto entry guard reads `unsafe_param_mask` — the set of
  parameter positions that can reach an Int-consuming op — and bails the
  whole frame to the interpreter when a handle lands in one of them.
  This is what stops `xs + 1` from silently returning a handle value.
- Nested JIT calls carry list handles: `emit_user_call` accepts them
  (`int_list_foreign_seen`), and the callee prologue tags its args on entry
  "borrowed, not for free'd".
- All per-program JIT state (`JIT_FNS`, `JIT_MODULES`, `JIT_LAZY_ATTEMPTED`,
  and the `PLAN_CACHE` key) is keyed by the opaque monotone `Program.id`,
  never by pointer identity — a program dropped and re-allocated at the same
  address cannot be served stale entries.
- JIT modules are stashed in `jit_cache::JIT_MODULES` per program;
  `jit_cache::clear_program(id)` frees exactly one program's native code,
  `jit_cache::clear()` frees everything (callers must never enter JIT code
  afterwards).
- `UV_JIT=0` disables the JIT at runtime; `UV_JIT_DEBUG=1` prints the
  compile decisions.
- **Resource lifecycle** (the part that is not obvious from the code):
  - Every program that enters the JIT goes through `jit_cache::JIT_MODULES`,
    keyed by the opaque monotone `Program.id` (never by pointer identity).
    The arenas — `INT_LIST_ARENA`, `INT_DICT_ARENA`, `INT_CLASSES` — are
    **process-lifetime and grow monotonically**; they never recycle freed
    slots. Only `jit_cache::clear()` releases them, and after that no JIT
    code may be entered: calling into a cleared module is out of contract
    (that is also what makes `unsafe impl Send for JitEntry` hold today —
    the vendored Cranelift backend never frees native code inside a running
    process, see TD-05). `clear_program(id)` frees exactly one program's
    native code and is what tests use.
  - `PLAN_CACHE` (thread-local) is bounded to `PLAN_CACHE_LIMIT = 64` entries
    with FIFO eviction by first insertion; eviction drops
    the oldest entry's `Rc<Program>`/`Rc<Plan>` and a later hit recompiles
    from the program passed to `plan_for`. Keys are opaque monotone
    `Program.id`s, so a mis-keyed cache is impossible (TD-03 resolved). This
    bounds process-lifetime growth; it is not reclamation inside a running
    program (module unload is still not designed).
  - The recursion-depth guard is an atomic counter (`JIT_DEPTH`); its bound
    (`max_recursion_depth`) is a `Relaxed` `AtomicUsize` cache that is
    refreshed by `world::set_max_recursion_depth()` (i.e. by
    `sys.setrecursionlimit`). `world::reset()` seeds it; an embedder that
    never calls `world::reset()` still starts at the default 1000, so no
    path can accidentally get "unlimited" from the API.
  - Tag = 2 (bail) is the safety valve for anything the JIT cannot prove:
    the whole proto frame re-runs on pristine arguments in the interpreter,
    producing byte-identical output — which is why "correct everywhere" is
    verifiable with a differential gate instead of per-opcode proofs.
  - `class_layouts` is keyed by class name, appended-deduplicated, never
    reordered; a second same-named class with a different field order
    silently degrades JIT to interpreter speed (the name-checked intrinsic
    still bails correctly — speed, not correctness; TD-51).
  - Wholesale native memory is only ever reclaimed at process exit. Any
    hot-reload/module-unload story must keep the arena/id namespace coherent
    across `clear()` boundaries. **D-094 permits an opt-in unload** that clears
    cache entries, caller aliases, class/layout registrations and the module's
    JIT/PLAN entries; object memory held by intentional cycles stays bounded-
    leaked (D-093 §2). The default path still unloads nothing at runtime;
    **the exception is automatic path-scoped retirement on a source-content
    change** (§8): only that path's cache/registry entries are released, never
    object memory.
  - **Execution-boundary cleanup contract (D-093)**: `jit_cache::clear()` is
    called at exactly four boundaries — CLI success (`main.rs`), CLI error
    (`report()`), every playground run, and `unvm_run_embedded()` exit
    (`unrt.rs`). After `clear()`, entering any JIT entry is out of contract.
  - **No GC / no Weak (D-093)**: the instance→bound-method→`self_`→instance
    and closure→scope→slots→Fn cycles are intentional and bounded. They are
    reclaimed by `world::reset()` / process exit. Converting them to `Weak`
    would break bound-method lifetime and lambda escape semantics and risk
    JIT raw-receiver use-after-free. Long-lived embedders restart the process.

## 6. Native modules

`rust/src/native/` — `io`, `fs`, `re`, `math`, `iter`, `time`, `os`, `sys`,
`random`, `http`, `ws`, `atomic`, `flow`, `inspect`, `builtin`, `members`,
`bytes`, `codes`, `stream`, `net`, `stopwatch`, `types`, `date_members`,
`messages`.

Registration is explicit in `native::init`; there is no attribute-based
discovery. `native/members.rs` is a large member table (the `x.m(...)`
dispatch); it delegates all semantics to `runtime::obj` and never re-implements
them.

## 7. Tests and tooling

| Tool | Purpose |
| --- | --- |
| `scripts/test.ps1` | runs `test/MANIFEST.txt` groups (`suite`, `unit`, `integration`, `regression`, `known`, `negative`), aggregates `N passed, M failed`, exit 1 on any `[FAIL]` |
| `test/negative/manifest.txt` | `path|expected exit|expected substring` — exit code and stderr matching for error cases |
| `test/KnownFailures.txt` | scripts that are expected to fail (currently empty) |
| `test/KnownDivergent.txt` | documented divergences (currently none registered) |
| `scripts/differential.ps1` | runs every manifest file with `UV_JIT=0` and default JIT, diffs stdout + exit code (102 files, 0 differences) |
| `scripts/unbc-roundtrip.ps1` | `.unbc` round-trip byte comparison for Positive and compilable Negative files (51/51 + 42 identical, 9 compile-rejected skips) |
| `scripts/compile-check.ps1` | Compile Mode cross-validation — 42 checks, 0 failed (19 `test/compile/*.un` + 1 untyped + 22 `test/compile/errors/*.un`) |
| `scripts/exe-diff.ps1` | no-VM/embed exe ↔ `un run` stdout/stderr/exit byte comparison (78 checks, 0 failed) |
| `scripts/edge-fuzz.ps1` | cross-lane fuzz (VM/JIT/Compile/exe/Python/Node) — 7 checks, 0 failures |
| `UV_JIT=2` strict canaries | 5 fixtures across 3 CI steps (`test/jit/strict*.un`: Int, Float, collections, class, ops), all pass |
| `scripts/bench.ps1` | warm-up + repetitions + statistics (min/median/mean/max/stddev/ops) |
| `cargo test --release --workspace` | 451 tests (nrt 110 + nrt scheduler_spike 5 + lib 333 + un bin 28 + playground 8; lexer, parser, compiler, runtime, VM, native, net/redirects + JIT/sandbox regression guards) |

The build is release-only and requires the GNU toolchain:

```bash
rustup run stable-x86_64-pc-windows-gnu cargo build --release --manifest-path rust/Cargo.toml
```

## 8. Global state

`rust/src/runtime/world/` holds the process-wide state in a thread-local
`World`, split by responsibility into submodules (`world/mod.rs` owns the
struct and the `WORLD` cell; `caches` owns interned type names and the
`int`/`str`/`bool`/`none` scalar caches; `classes` owns the class
registries — `classes`, `classes_tobj`, `original_classes`,
`original_base_types`, `class_layouts`; `modules` owns the import cache,
the working path, the global scope and the native registry; `io` owns
stdout/log/stdin and the sandbox allow-list; `depth` owns the recursion
limit; `executors` owns the hooks the CLI and the playground install to
run compiled protos). Everything the runtime mutates at runtime lives
here, so a test or the WASM playground must restore what it changes.

The import cache is addressed by canonical path but gated by an FNV-1a digest
of the exact source bytes that are compiled: when the digest changes,
`module_cache_remove` retires that path-scoped entry and releases its JIT/TIR
entries, translated plan and module-owned class/layout registrations (§5).
A fresh import of the same path compiles a new program with a new id.

## 9. Unsafe surface

| Location | Purpose | Guard |
| --- | --- | --- |
| `rust/src/runtime/obj.rs` (`un_instance_int_get` / `un_instance_int_ok` / `un_instance_int_ok_name` / `un_instance_int_set`) | direct member access for the JIT | documented `# Safety` contract, `catch_unwind`, name-checked for the class-layout intrinsic, bails to the interpreter on any mismatch |
| `rust/src/runtime/int_dict.rs` | integer-keyed dictionaries for JIT-emitted code | `Mutex` arena (poison-tolerant lock); tables are freed at JIT exits via `un_dict_int_free`; the arena itself is process-lifetime, wiped by `jit_cache::clear()` |
| `rust/src/jit_cache.rs` (`unsafe impl Send for JitEntry`) | `unsafe impl Send for JitEntry` | sound only because the vendored Cranelift backend leaks its allocations |
| `rust/src/vm/mod.rs` (`F1..F10`) | call into JIT-generated code | hidden result pointer + `param_tags` bitmask contract, arity asserted |
| `rust/src/runtime/clock.rs` | WASM host imports | WASM-only |
