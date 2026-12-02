# docs/project/TECHNICAL_DEBT.md

Register of known technical debt. Most entries were resolved or mitigated in
2026-11; the **Status** column is authoritative. Historical summaries are kept
so the reason for each decision remains auditable.

Severity:

- **high** — leaks, unbounded growth, or a correctness risk under load.
- **medium** — measurable cost, missing verification, or duplicated logic.
- **low** — cosmetic or documentation-level.

| ID | Severity | Summary | Where | Status |
| --- | --- | --- | --- | --- |
| TD-03 | medium | `PLAN_CACHE` (thread-local) keeps every loaded `Rc<Program>` and `Rc<Plan>` alive for the process lifetime. Keyed by the opaque `Program.id`, so a pointer collision cannot serve a stale plan — but the growth is unchanged; full spill/reload is a separate design problem | `rust/src/vm/mod.rs` | **Closed by contract (D-093 + D-094, 2026-11-24)**: bounded to 64 FIFO; no in-run reclamation by default. Opt-in `module_cache_remove`/`clear` now calls `vm::clear_plan_cache(program_id)` alongside JIT cleanup and unregisters module-registered classes (before/after diff tracking); object memory held by intentional cycles stays a bounded leak. API is opt-in and not exposed to the language/C ABI. |
| TD-05 | high | Native code is never freed in normal runs (the vendored Cranelift backend `mem::forget`s allocations on drop). `clear_program(program_id)` / `clear()` now free it soundly and are exercised by tests — but a whole-process boundary is required | `rust/src/jit_cache.rs`, `rust/src/vm/tests.rs` | **Resolved (2026-11-19)**: `clear()` is now wired at both CLI process-exit boundaries (`main()` on success, `report()` on any error/panic path) and at the end of every WASM playground run (each run compiles a fresh `Program` with a fresh id, so its JIT entries can never be reused — they are freed, not leaked). The residual in-flight window (raw native pointers may sit on the stack of a running JIT frame) is inherent to the vendored backend's deliberate leak-safety and is documented in `jit_cache.rs` and the ARCHITECTURE lifecycle section; no correctness exposure |
| TD-08 | medium | `obj::invoke`/`obj::call` rebuild the argument vector with `args.to_vec()` on every call | `rust/src/runtime/obj.rs:515, 520` | **Mitigated (2026-11-19)**: positional calls no longer allocate the per-argument names bookkeeping (`Args::positional` allocates a single empty `names` Vec instead of `n` empty Strings); the remaining clone of `args.values` (the `to_vec`) is intrinsic to `fn_call` taking ownership, and eliminating it is API-breaking across `invoke`/`call_args` — stays as documented debt. A/B against the pre-change baseline on `bench/funccall.un` shows no measurable regression |
| TD-09 | medium | scope::snapshot deep-clones the whole scope chain for every go future | rust/src/runtime/scope.rs:227-249, rust/src/vm/mod.rs:1225 | **Closed by design (D-080, 2026-11-19)**: fork-time capture-by-value is Un's contract; measured 200k forks ~1,058 ms with snapshot cost ~1-3 us, lost in dispatch. fork-on-write / compile-time capture-set / shallow-share rejected (semantics vs. ROI). |
| TD-10 | medium | `set_attr_from` clones the assigned value up to three times per assignment | `rust/src/runtime/obj.rs:743-770` | **Evidence-refresh (2026-11-19)**: `Obj = Rc<RefCell<ObjData>>`, so every clone here is a refcount bump, no deep data copy. The residual is inherent to the store needing its own `Rc`; the last return clone can only be eliminated with path-leaking API changes for ~1 refcount bump. Not restructured. |
| TD-11 | medium | `Source::get_line`/`get_column`/`get_line_start` scan the whole source from offset 0 | `rust/src/source.rs:38-62` | **Resolved (2026-11-19)**: a char-offset line-start index is built once at construction (post CRLF normalisation); all three accessors are O(log lines) via `binary_search`. Verified with the full gate battery (Positive 1493, Negative 41 matched, differential 88/0, cargo test 205) |
| TD-16 | medium | `plan_for` uses `.expect()`; it is safe only because every caller validates first, and the invariant is not enforced inside the function | `rust/src/vm/mod.rs:1670-1673` | **Resolved (2026-11-19)**: every acquisition of a plan is now inside `catch_unwind` — `VM::new` (both the proto-executor closure and the outer `plan_for`), and `VM::with_context` (module path, returning `Result<Self, String>`; the module loader maps it to `ModuleError::Panic`). Any invariant violation now surfaces as an Un panic object that reaches the normal error channels instead of a raw process abort |
| TD-17 | medium | `transfer.rs` hard-codes opcode indices `744..=796` in the debug dump, which goes stale silently when the opcode table changes — and could panic with an out-of-bounds index on short protos | `rust/src/vm/transfer.rs:240-244` | **Resolved (2026-11-19)**: the dump now prints a bounded ±32-instruction neighbourhood of the offending `ip`, clamped to `proto.code.len()` — always in bounds, always local to the mismatch |
| TD-39 | medium | atomic.*/pool.*/lock.* are single-thread cooperative shims (Rc<RefCell> cells, flag-not-a-mutex, inline pool.map). Documented truthfully and hardened to wrapping arithmetic (matches Un Int); atomic backed by RefCell/documented instead of Interlocked claim | rust/src/native/atomic.rs, rust/src/native/flow.rs | **Resolved (2026-11-19)**: dd/inc/dec wrapping_add/sub (was debug-panic); doc syncs to RefCell/cooperative-single-thread semantics. pool/lock remain cooperative shims by design (D-054/D-061). **(2026-11-27 각주, D-099)** 기본 경로는 deferred cooperative 유지, **`un build --parallel`(plain exe 전용)에서만 OS 스레드** 사용 — `--embed`와 상호배제. opt-in 관련 차이 TD-54/TD-55/TD-56은 2026-11-27에 모두 해결(각 항목 참조) |
| TD-40 | medium | A Rust panic inside a native call is not caught by the VM and kills the worker thread with a raw Rust panic instead of an Un error. Largely capped now (allocation limits), but any remaining overflow site still escapes | `rust/src/main.rs`, `rust/src/vm/mod.rs` | **Resolved (2026-11-19)**: audit found the surviving escapes — plan acquisition before the first step (`VM::new`, `VM::with_context`) and the proto executor closure in `VM::new`. All three are now wrapped in `catch_unwind` and produce Un panic objects (`Outcome::Panic` / `Result<_, String>` / `ModuleError::Panic`). Combined with the existing step-level `catch_unwind` (`vm/mod.rs:219`) and JIT-side guards, no known path lets a raw Rust panic escape the process boundary; main stays alive and the error prints via `report()` with exit 1 |
| TD-18 | low | Types / ObjData.{type_name,declared,types} / Payload::TObj / three string vocabularies / JIT layout keying were five parallel type representations | rust/src/runtime/types.rs, rust/src/runtime/obj.rs:153-163, rust/src/runtime/world/classes.rs | **Resolved (2026-11-19)**: \declared\ deleted (dead), \	ypes\ lazily computed on first \x is T\ read, interned-identity comparisons via Rc::ptr_eq across Obj/Stru/Enu sites; remaining hierarchies (\Types\ vs \Payload::TObj\, \class_layouts\ name keying) documented in the since-removed docs/REFACTOR_TYPES.md (git history). |
| TD-20 | low | Four "frame" types with the same word (`context::Frame`, `function::CallFrame`, `vm::ArgFrame`, `vm::TryEntry`) and two scope abstractions | `rust/src/runtime/context.rs:8-13`, `rust/src/runtime/function.rs:181-186`, `rust/src/vm/mod.rs:85-99` | **Mitigated (2026-11-27, W-2026-11-27-003-TD20)**: private `vm::ArgFrame` was a true duplicate of `function::Args` — removed, `Args` reused at all 4 sites. The other three frame types have genuinely different roles (transient call marker / call bookkeeping / exception handler) and are kept with explanatory comments; the two scope abstractions are one `Scope` plus its slot-owner cache. Public API unchanged; all gates green. |
| TD-21 | low | Four independent equality implementations (`obj::key_eq`, `collections::element_eq`, `collections::stru_eq`, `obj::base_binop`) and two clone implementations (`obj::clone_obj`, `obj::copy_obj`) | `rust/src/runtime/obj.rs:278-289`, `rust/src/runtime/collections.rs:469-494, 1271-1296` | **Mitigated (2026-11-27, W-2026-11-27-003-TD21)**: the three textually identical bool-reduction blocks in `element_eq`/`tup_in`/`stru_eq` now share private `bool_compare`. `key_eq` (dict key/IEEE/TD-50), `base_binop` (operator error semantics), deep `clone_obj` vs shallow `copy_obj` (D-026) are intentionally different and remain separate. No public API change; all gates green. |
| TD-22 | low | Instance -> member -> self_ -> instance is a permanent Rc cycle (no Weak anywhere); find_bound writes self_ on every lookup | rust/src/runtime/obj.rs:445-456, 494-505 | **Closed by contract (D-093, 2026-11-24)**: bounded intentional cycle. `self_`/closure strong refs are required by bound-method lifetime (`let f = obj.m; obj = null; f()`) and lambda escape (D-080); Weak would change semantics and risk JIT raw-receiver UAF. Reclaimed at each `world::reset()` / process exit. GC and Weak conversion explicitly rejected. |
| TD-24 | low | Removed; scope.rs no longer exposes the dead pub get_slot_name. Dead code sweeps done 2026-11-19. | rust/src/runtime/scope.rs | **Resolved (2026-11-19)**: the only dead export flagged by the 2026 audit no longer exists. |
| TD-26 | low | C#-flavoured names in the Rust API | rust/src/runtime/collections.rs:1400-1433, rust/src/runtime/obj.rs:179-217 | **Resolved (2026-11-19)**: collections.rs Clr names renamed to obj_to_string / obj_type_name. Constructor family naming (plain / int_obj / bool_obj_new / str_new / world::bool_obj) kept ??rename blast radius too large for low-severity debt and docs already say construction is layered. |
| TD-27 | low | Error strings carried .NET exception names. **These were test-visible contract** (`test/negative/manifest.txt`) and were changed together with the manifest and docs | `rust/src/runtime/obj.rs`, `test/negative/manifest.txt` | **Resolved — superseded by D-092**: built-in panics now print `error: ...`; no `System.*` name remains in the contract |
| TD-31 | low | Vendored Apache-2.0-WITH-LLVM-exception crates (`cranelift-jit`, `wasmtime-internal-jit-icache-coherence`) ship without their `LICENSE` files, and `vendor/README.md:17-18` claims they are present; no upstream revision is recorded for them | `vendor/README.md:17-18`, `vendor/cranelift-jit/`, `vendor/icache-coherence/` | **Resolved (2026-11-19)**: upstream `LICENSE` (Apache-2.0 + LLVM exception, verbatim) shipped in both crate directories; `vendor/README.md` and `vendor/THIRD_PARTY.md` updated to say so. |
| TD-38 | low | http.*_async were byte-identical aliases of the sync versions | rust/src/native/http.rs:224-275 | **Resolved (2026-11-19)**: aliases removed (D-054 ??Un is cooperative, there is no async). test/unit/native/http.un updated. |
| TD-41 | low | Checked i64 arithmetic on all date/time paths ??add_days/hours/minutes/seconds/ms, add_years, add_months, time.from_epoch(_ms) return a catchable 'date arithmetic overflowed' error instead of silent wrap | rust/src/native/date_members.rs, rust/src/native/time.rs | **Resolved (2026-11-19)**: checked_ticks helper; add_years Feb-29 clamp already pinned; pinned by assert_err cases in test/unit/runtime/date.un and test/unit/native/time.un |
| TD-43 | low | `stopwatch.elapsed` returns a `date` holding the monotonic duration (not a timestamp); `start()` resets the timer instead of resuming | `rust/src/native/stopwatch.rs:174-180, 80-89` | **Resolved (2026-11-19)**: behaviour kept and documented in README.md / docs/README.ko.md ("Semantic notes" section) |
| TD-44 | low | `sys.version`/`os.version` return a fabricated `"Microsoft Windows NT 10.0.0"` regardless of the host | `rust/src/native/sys.rs:127-133`, `rust/src/native/os.rs:231-238` | **Resolved (2026-11-19)**: `sys.version()` now returns `"Un <crate version>"` (like `sys.version`), and `os.version()` returns `"<OS family> (Un <version>)"` — honest host self-report, no fabricated OS identity. |
| TD-45 | low | math.pow/abs/gcd at the i64 boundary: pow at the exact 2^63 boundary returned the saturated Int (9223372036854775807) instead of 9223372036854775808.0 ??the pinning test passed vacuously against the lossy Int->Float comparison. math.abs(i64::MIN) returned i64::MAX. math.gcd(MIN, ...) could go negative (lcm was already correct). hypot fixed to f64::hypot (2026-11-18); lcm overflows to a catchable error | rust/src/native/math.rs | **Resolved (2026-11-19)**: pow returns the exact float at the 2^63 boundary (regression-pinned via the type() check in math.un); abs/gcd handle i64::MIN via unsigned_abs / float fallback; pinned in test/unit/native/math.un |
| TD-47 | low | `os.rs` and `sys.rs` share overlapping helper bodies (name/arch/cpuCount/is64bit/version/hostname/username/tickCount) that could drift; `io.write`/`io.read` declare unusable `stream`/`input`/`output` stub params | `rust/src/native/os.rs`, `rust/src/native/sys.rs`, `rust/src/native/io.rs` | **Evidence-refresh (2026-11-19)**: the "near-verbatim copies" claim is overstated — they meaningfully differ (`sys` exposes getcalldepth/recursionlimit/args; `os` exposes setenv/unsetenv/tickCount/exec/etc.). Dedup is not worth it; only the overlapping helpers could be factored. Won't-fix this pass. |
| TD-48 | low | dict.add on a duplicate key panics with the .NET ArgumentException ??the message is byte-identical parity (D-024) and has no test | rust/src/native/members.rs:1362-1370 | **Resolved (2026-11-19)**: behaviour kept by design (D-024); pinned by test/negative/dict_add_duplicate.un (exit 1 + System.ArgumentException). **Renamed (2026-11-20, D-092)**: `System.*` naming removed; built-in panics print `error: ...`; manifest substring updated |
| TD-49 | low | exit() with a non-int code silently exits 0; ord accepts multi-char strings and returns the first codepoint; ascii on an astral char errors while returning UTF-16 units elsewhere; inspect.delattr only removes own instance members | rust/src/native/builtin.rs, rust/src/native/codes.rs, rust/src/native/inspect.rs | **Resolved (2026-11-19)**: exit() non-int returns a catchable error (pinned in errors.un); ord accepts exactly one char (pinned by test/negative/ord_multiple_chars.un + suite tests); inspect.delattr documents its own-instance scope; astral ascii keeps UTF-16 units (parity, untouched) |
| TD-50 | low | `hash` of a NaN key is unfindable (IEEE semantics, consistent with `.NET`); document, do not "fix" | `rust/src/runtime/obj.rs:299` | **Resolved (2026-11-19)**: documented in README.md / docs/README.ko.md ("Semantic notes" section); behaviour kept (.NET / IEEE parity) |
| TD-53 | low | The Int-JIT does not lower unary `Op::Neg` — any function whose body contains one (e.g. an unary minus on a constant) is rejected and falls back to the interpreter; `0.0 - x` (fsub) works fine and is what the Float strict canary uses | `rust/src/jit_bc.rs` (no `Op::Neg` arm) | **Resolved (2026-11-19)**: `Op::Neg` now lowers Int args to `ineg` (wrapping, matching the interpreter's `wrapping_neg`) and Float args to `fneg`; Bool/none/arena handles bail to the interpreter (which raises the exact error). The Float strict canary now uses `-0.5` / `-7` to keep the arm CI-verified. |
| TD-51 | medium | JIT native emission can fail at any stage (frontend debug asserts, Cranelift verifier, `catch_unwind`) and every failure was silently swallowed into an interpreter-fallback stub: the whole JIT could be dead with every gate green (it was, between `aad0f42` and Pass 18). | `rust/src/jit_bc.rs`, `.github/workflows/build.yml` | **Mitigated (2026-11-19):** `UV_JIT=2` strict canary makes any JIT candidate that fails to compile abort the process with exit code 2 and a named proto list, instead of a silent stub. Curated canaries `test/jit/strict.un` (Int), `strict_float.un` (Float math), `strict_collections.un` (IntVec/IntDict + nested calls + zero-arg), `strict_class.un` (Int-field methods), `strict_ops.un` (FusedIntMulAdd/bit ops/constant divisors) run under `UV_JIT=2` in three CI steps. Declare failures, setup panics and intrinsic rebinds can no longer be silently skipped — all are surfaced as exit 2. Verified locally (forced stub → exit 2; all five markers pass). Remaining subclasses still print via `UV_JIT_DEBUG=1` only. |
| TD-54 | low | **opt-in documented divergence**: 병렬 plain exe(`un build --parallel`)의 `pool.submit` future는 `.value()`만 지원하고, VM(`un run`)은 `wait`만 지원한다. 기본 deferred 경로는 변하지 않는다(P09 문서화 잔여) | `rust/nrt/src/scheduler.rs`, `rust/nrt/src/native.rs`, `docs/guides/CLI*.md` | **Resolved (2026-11-27, W-2026-11-27-002/NRT)**: `unrt_call_obj`가 0인자 flow future를 `flow_method(...,"wait")`로 join하고 `unrt_obj_type_name(future,"func")`만 매칭. VM·기본 plain exe·`--parallel` exe 모두 `wait pool_future`가 같은 값을 반환(exit 0). `type()`은 계속 `"future"`. 새 C ABI 심볼 없음. |
| TD-55 | low | **opt-in documented divergence**: 병렬 task 내부 throw는 `wait` 지점의 error 메시지가 VM과 동일하지만, VM traceback 프레임(`-> <module>`, `-> go`)이 누락될 수 있다 | `rust/nrt/src/trace.rs`, `rust/nrt/src/scheduler.rs`, `scripts/gowait-parallel.ps1` | **Resolved (2026-11-27, W-2026-11-27-002/CMP+NRT)**: `install_merged`가 waiter 프레임 위에 worker 프레임을 병합하고 worker error site를 유지; parallel Await는 wait 프레임을 복원하고 `emit_set_error_site`를 호출하지 않음. 병렬 thunk 이름도 `__lambda_N`으로 통일. default/parallel traceback이 프레임·이름·error site까지 byte-identical(직접 출력 비교). |
| TD-56 | low | **잠재 이슈(확정 버그 아님)**: `rust/nrt/src/scheduler.rs`의 `cv.notify_all()`이 shared lock 없이 호출되고 `join_full`에 watchdog이 없다. 1회 30초 타임아웃이 관측됐으나 이후 100회 재현 시 재발하지 않음 | `rust/nrt/src/scheduler.rs` | **Mitigated (2026-11-27, W-2026-11-27-002/NRT)**: `Shared.completion_seq`를 두고 모든 완료 지점에서 shared lock 하에서 증가·notify. `join_inner`/`join_timeout`은 seq 변화를 조건으로 대기(wait_while)해 lost-wakeup 경로 제거. 2000태스크 단위 테스트 + 500×go/wait 20회 스트레스(0 실패) 통과. 원 관측(1회 30초 타임아웃)은 재현되지 않아 확정 버그로는 기록하지 않음. |
| TD-57 | medium | plain exe는 컬렉션 원소를 **원소마다 `Mutex` lock/unlock**으로 읽는다. `matrix48`/`set5000`/`iter10000`/`mergesort1000`/`dict5000`의 exe/Node 격차가 여기서 나온다 | `rust/nrt/src/list.rs`(44개 `with_list` call site), `rust/nrt/src/dict.rs` | **Resolved (2026-12-02, W-2026-12-01-PHASE2-LISTLOCK, D-113)**: list는 `*const ListCell` + `ListSnap` 세대 + `grow` mutex로 재작성; 읽기는 `list_read_at`/`list_snapshot`/`list_len` 락 프리, `with_list` 제거. 측정 `matrix48` −60.7% · `mergesort1000` −42.4% · `qsort500` −34.9%, 10%+ 회귀 0, bench-report `-Gate` OK, `gowait-parallel` 9/9. **잔여**: `set5000`/`dict5000`(set/dict 자체 경로)은 별도 — TD-62 참조. |
| TD-58 | low | plain exe의 `len(str)`은 호출마다 `encode_utf16()` O(n) 스캔이다. `NObj.b`에 UTF-16 길이를 미러링하는 최적화는 **측정 후 기각**됐다(concat이 매 문자마다 미러를 재스캔해 quadratic) | `rust/nrt/src/list.rs`(`unrt_len` tag-6 분기), `rust/nrt/src/strings.rs` | **Open (D-111 수락된 한계)**: 스캔 유지. 측정: `str_unicode` 6.0% 개선 vs `rle1994` 45.2%·`inherit1000` 12.3% 회귀. 안전한 형태는 모든 생성 지점(concat 포함)에서 UTF-16 길이를 함께 만드는 representation뿐이다. |
| TD-59 | medium | D-108 fastcall adapter 경계는 여전히 **boxed u64**다: closure/class 간접 호출은 핸들 왕복을 지나가므로 Value128 cutover는 통제된 dual surface다 | `rust/nrt/src/closure.rs`, `rust/src/natcode.rs`, `docs/project/VALUE128_ABI_INVENTORY.md` | **Open**: 직접 hot site는 `_v128` bridge, closure/adapter/pattern-matching/class native path는 boxed 유지(atomic cutover가 adapter 경계에서 실패). Phase 3(closure/adapter ABI 심화)가 잔여. |
| TD-60 | low | `unrt_wait_v128`는 `out_tag: *mut u64`를 유지해 Value128 word 관례와 비대칭이다 | `rust/nrt/src/`(D-106 sysv64 경계), `docs/project/VALUE128_ABI_INVENTORY.md` | **D-108 verbatim intentional 예외(비대칭이 결함이 아님)**: `unrt_wait_v128.out_tag`는 Un 값이 아닌 외부 태그 코드라 `*mut u64`로 둔다. `unrt_wait_v128` no generated-code caller; `unrt_wait.out_tag`(natcode hot + embed `rust/src/unrt.rs`, `*mut u64`)와 구분. Phase3 slice1 `*mut u8`는 **rejected**(명시 superseding 없이는 변경 안 함); **본 항목으로 open ABI 작업 아님**. |
| TD-61 | low | `scripts/obj-demo.ps1`의 `--embed` 데모가 미annoated `fn fib(n)`를 쓰고 `--allow-dynamic`를 넘기지 않아 exit 1 (`compile error: parameter 'n' of 'fib' requires a type annotation`) | `scripts/obj-demo.ps1:86-103` | **Resolved (2026-12-02, QA-09, W-2026-12-02-OBJDEMO-EMBED)**: 데모 호출에 `--allow-dynamic` 추가(1줄, 미annoated `fn fib(n)` 데모 소스는 그대로; UTF-8 BOM·LF 유지). `scripts/obj-demo.ps1` exit 0 · `obj-demo (un build --embed): 55` · `obj-demo: PASS`; obj-demo → exe-diff 78/0 → test.ps1 1638/0+Neg51/0 → compile-check 42/0 (test.ps1 rebuild 후 obj-demo 재확인). |
| TD-62 | medium | plain exe에는 V8급 adaptive optimization이 없다(inlining, inline cache, hidden class, OSR 없음). 16개 bench 행이 여전히 Node보다 느리다(최악: `iter10000`, `mergesort1000`, `dict5000`, `qsort500`) | `rust/src/natcode.rs`, `BENCHMARK.md` | **Open (구조적)**: Phase 3(closure/adapter ABI)과 Phase 4(unboxed typed array — 별도 승인 필요)가 계획된 다음 단계다. `BENCHMARK.md`는 Value128 이전 스냅샷이라 Value128 실제 이득은 미측정. |

> **(TD-49 각주 — `unrt_len` UTF-16 parity, `41c3065`)** 위 TD-49 행의
> "astral ascii keeps UTF-16 units (parity, untouched)" 서술은 historical 보존이다.
> NRT의 `unrt_len`은 VM의 UTF-16 code unit 기준 문자열 길이와 일치하도록 정렬됐고
> (`41c3065`, `fix(nrt): match VM UTF-16 string length in unrt_len`), plain exe와
> `un run`의 길이 계약이 byte-identical하다.

> **(2026-11-28 각주 — D-101/`e95c693`, 위 TD-39/TD-54/TD-55/TD-56 행 보존)** 위 행들의
> "기본 deferred cooperative" 서술은 작성 시점 historical 기록이다. plain `un build`는
> `go`/`wait`를 **기본 실제 스레드 병렬**로 실행하며 `--parallel`/`UN_PARALLEL=1`은
> `flow`/`pool`/`atomic`의 thread-backed 전환에만 필요하다. `unrt_go`/`unrt_wait`/
> `unrt_trace` 3심볼과 `--embed` 상호배제(exit 2) 계약은 유지되고, `un run`/
> `un obj`/`--embed`는 deferred를 유지한다. TD-54/55/56의 resolved/mitigated 판정은
> 변경되지 않는다. 별도 제한: const generic은 P1 당시 no-VM 전용이었으나 2026-11-28 P2에서 VM 경로 정합, DAP DWARF는
> 3단계 보류, 완전 증분 모듈 재컴파일은 컴파일러/링커 분리 대기로 blocked.

## Resolved in 2026-11

evidence and `docs/project/DECISIONS.md` for the semantics decisions):
TD-01, TD-02, TD-04, TD-05, TD-06, TD-07, TD-12, TD-13, TD-14, TD-15, TD-16, TD-19, TD-23,
TD-25, TD-28, TD-29, TD-30, TD-31, TD-32, TD-33, TD-34, TD-35, TD-36, TD-37, TD-39, TD-40, TD-41, TD-42, TD-43, TD-44, TD-45, TD-46, TD-48, TD-49, TD-50, TD-51, TD-53, TD-20, TD-21, TD-54, TD-55, TD-56.
TD-03, TD-08 (mitigated), TD-09, TD-11, TD-17, TD-18, TD-24, TD-26, TD-38 also closed in 2026-11.

> **(2026-11-27 각주 — 위 Resolved 목록 보강)** 목록 끝에 추가한 **TD-20/TD-21/TD-56**은
> 상태 열 기준 **Mitigated**, **TD-54/TD-55**는 **Resolved**다. 다섯 항목 모두
> 2026-11-27에 정리되어 이 목록에 함께 수록한다. 최종 상태 판정은 위 표가 기준이며
> 기존 목록의 historical 수치는 삭제하지 않았다.

- **TD-52** (JIT locals mis-resolution, fixed 2026-11-19): the Int-JIT resolved
  frame-local slots via the program's *global* name table indexed by
  proto-local indices, so a parameter rebound in body (`n = n - 1`) made every
  subsequent `LoadName n` read the stale FFI argument register — the emitted
  native loop never observed the decremented value and spun forever
  (`while n > 0` on a rebound parameter infinite-looped in native code; only
  `UV_JIT=0` was correct). Fixed by two-step resolution through
  `proto.names` (like `analyze_return_kinds`/`arena` construction) and by
  routing `LoadName` of a locally-declared name through the local slot
  (including the ABI-parameter shadow case via `local_name_to_slot`), with the
  entry block initialising parameter-shadowing locals from the FFI args.
  Verified: probes matching the hang class (countdown/`probe5`/`m1`/`p_const`)
  now terminate and agree byte-for-byte with UV_JIT=0; differential 88/88.

- **TD-51** (see table): strict canary mitigated 2026-11-19.

- **TD-53** (see table): `Op::Neg` now lowers to `ineg` (Int, wrapping) and
  `fneg` (Float); Bool/none/arena handles bail to the interpreter. The
  Float strict canary (`test/jit/strict_float.un`) keeps the arm CI-verified.

- **TD-16 / TD-40** (see table): the only unprotected plan acquisition
  before the first step was wrapped in `catch_unwind` (VM::new both sites,
  VM::with_context, plus the module loader's `validate()`-first guard kept).
  No known Rust panic escapes the process boundary; errors print through
  `report()` and exit 1.

Closed-out notes: TD-37 kept the deliberate API shape (4xx/5xx responses
return the body, matching the .NET reference — the Un http client does not
throw on unsuccessful status); the connect/read/write timeouts, the
64 MiB response cap with Content-Length validation, the `http` scheme-guard
message, and case-insensitive `set_header` names were the defects and are
fixed. TD-36's budget is per engine attempt (10M dispatch steps) and never
reports a negative match.

## 잔여 항목 메모 (2026-11-24, DOC-01 교차 확인)

이 메모는 상태 열을 바꾸지 않는다. 상태 판정은 위 표가 기준이다.

- 여전히 잔여: **TD-10**(`set_attr_from`의 refcount-clone 잔여, 재구조화 안 함),
  **TD-20**(frame 4종 + scope 2종 중복 명칭), **TD-21**(equality 4종 + clone 2종 중복),
  **TD-47**(os/sys helper 중복은 won't-fix). 모두 low/medium의 문서화·중복 성격이다.
  > **(2026-11-27 현재 상태 각주)** 위 "여전히 잔여"의 **TD-20**/**TD-21**은 2026-11-24
  > 메모 작성 시점 스냅샷으로 historical 보존한다. 현재 상태는 위 표의
  > **Mitigated (2026-11-27)** 기준이다 — TD-20은 `vm::ArgFrame` 제거·`Args` 공용화
  > (row 26, W-2026-11-27-003-TD20), TD-21은 `bool_compare` 공유 추출
  > (row 27, W-2026-11-27-003-TD21). TD-10(evidence-refresh)/TD-47(won't-fix) 서술은 그대로 유지.
- 컴파일 언어 잔여는 `docs/project/COMPILER_LANGUAGE_ROADMAP.md` §4 참조: D-096
  class/variant pattern + named field/spread, D-095 `func(..)` 반환 타입, D-097 상속/`__is__`,
  `go`/`wait` 진짜 병렬(안 A, 미승인; opt-in 안 C는 D-099 구현 완료 — 위 TD-54/TD-55/TD-56 참조) — **(2026-11-28 갱신, D-101)** 위 "안 A 미승인"은 historical. 사용자 명시 승인으로 **안 A 구현 완료**(`e95c693`): plain `un build` 기본 병렬, `un run`은 deferred 유지,
  LANG5의 빌드 캐시 기초는 **구현 완료(2026-11-27)**.
- 확인 필요: `native/bytes.rs`의 임시 `List<Int>` 표현을 `Payload::Bytes`로 교체하는 어댑터 3함수 —
  **(2026-11-27 각주)** D-098 **구현 완료**: VM·NRT 양쪽에 `Payload::Bytes`를 추가하고 어댑터 3함수가 새 표현을 우선 사용한다. 본 메모는 당시 스냅샷으로 보존한다.
  원본 `docs/project/COMPILER_LANGUAGE_GAPS.md`는 저장소에 없어 초기 분석 근거를 직접 확인할 수 없다.

## 각주: `un native` 제거 완료 (D-105, 2026-11-30)

- **현재 상태(Phase 3 완료):** `un native` 커맨드와 in-process TIR→VM JIT 경로
  (`typeck → tir → natcode::native_compile → jit_cache::TIR_FNS → VM`)는 제거됐다.
  Phase 2의 stderr deprecation 경고도 명령과 함께 사라졌다.
- **대체 경로:** 정적 타입 검사는 `un check`, 네이티브 실행은 `un build`(plain/`--embed`).
  `.obj`/no-VM 코드젠(`natcode::obj_compile`, `objify`, `unrt_*`/`nrt_*` ABI)은 유지된다.
- **제거 순서(사용자 승인, D-105 `docs/project/DECISIONS.md:1724-1730`):**
  1. Phase 1 (Expand) — compile-check의 대체 기준을 `un run` vs `un build`로 확립하고
     게이트 동치 확인(완료, `86249ea`).
  2. Phase 2 (Migrate) — 스크립트/CI/문서를 `un check` + `un build` 기준으로 전환하고
     `un native`에 stderr deprecation notice를 추가(완료, `8f97ba7`/`46b5b9d`).
  3. Phase 3 (Contract) — 커맨드·CLI 등록·`natcode::native_compile`·`jit_cache` TIR 맵·
     `jit_fast` TIR 우선 조회 제거. bytecode JIT/differential/strict canary 무변경 확인.
     `scripts/compile-check.ps1`, `scripts/compile-bench.ps1`, `bench.ps1`(Native 레인),
     `.github/workflows/build.yml`도 함께 전환됐다.
- **인터페이스 영향:** `Op`/`.unbc`, `Ty`/`TirTy`, `unrt_*`/`nrt_*` ABI는 불변. 공개 CLI에서
  `un native`를 제거하는 것은 D-105 승인 사항이다.
- **통합 메모:** 이 문서 갱신은 CMP-05의 코드 제거 worktree와 별도다. ARC-00이 통합할 때
  코드/게이트 결과를 문서 기준과 함께 확인한다.