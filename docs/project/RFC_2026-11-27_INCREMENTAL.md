# RFC_2026-11-27_INCREMENTAL.md — 증분 컴파일·캐시 설계 RFC

> Work ID: W-2026-11-27-BIG-03 / 세션: `ARC-00 + CMP-05` (조사·설계 서브에이전트)
> 작성일: 2026-11-27 / 상태: **제안(Proposal) — 코드 수정 없음, 커밋 없음, `main.un` 미수정**
>
> 작업 트리: `C:\Users\User\.local\share\opencode\worktree\20fb9f\big-03-incremental`
> (detached HEAD `9262c46`). 지시문에 적힌 경로에는 `20fb9f` 단계가 생략되어 있어
> 실제 존재하는 위 경로를 사용했다. 산출물은 **이 문서 1개**뿐이다.
> 인용된 `path:line`은 위 HEAD의 파일을 정적 확인한 결과다. 아래에서 **제안**으로
> 표시한 항목만 설계안이고, 나머지는 코드·문서에서 확인한 현재 사실이다.
>
> **(2026-11-27 각주 — 캐시 현재 digest 게이트 구현 완료)** 제안한 모듈 캐시 내용
> 무효화가 구현·승인됐다(`fe959eb`/`3c80a18`, `docs/project/DECISIONS.md` D-100):
> 유효키 `(canonical path, source digest)`, 정리는 `module_cache_remove` 경유, 공개 API
> 불변. 아래 "제안" 본문은 historical 스냅샷으로 그대로 보존한다.
>
> 선행 문서: `docs/spec/ARCHITECTURE.md:156-212`, `docs/project/DECISIONS.md`
> D-093(`1310-1335`) / D-094(`1337-1360`), `docs/OPENCODE_SESSION_SYSTEM.md:118-165`,
> `docs/guides/CLI.md:303-313`.

---

## 0. 결론 요약

1. 현재 재컴파일 단위는 **"프로세스 전체 소스" 또는 "전체 exe"**다. 더 작은 단위로
   존재하는 것은 `un build`의 exe 캐시(`rust/src/main.rs:1065-1104`)와 런타임 모듈
   캐시(`rust/src/module.rs:68-72`, `279-284`)뿐이고, 후자는 **경로만 키**이며 내용
   해시가 없다.
2. typeck/TIR은 **단일 `CheckedProgram` / 단일 `TirProgram` 가정**이다
   (`rust/src/typeck.rs:1843-1896`, `rust/src/tir.rs:2767-2783`). 모듈별로 쪼개면
   class id(`u16`)와 proto/statement 순서를 전역에서 다시 조립하지 않는 한
   캐시된 TIR·JIT 엔트리가 다른 클래스를 가리킬 수 있다.
3. D-093/D-094와의 충돌은 **없다**. 단, 재컴파일마다 **새 `Program.id`를 발급**하고
   `jit_cache::clear_program` / `vm::clear_plan_cache` / `unregister_class`를
   호출하는 기존 내부 경로(`rust/src/runtime/world/modules.rs:82-90`)를 그대로 써야
   한다. 공개 ABI(`unrt_*`/`nrt_*`) 확장은 이 Work에 승인이 없으므로 사용하지 않는다
   (`docs/project/DECISIONS.md:1354-1355`, `1329`).
4. Work는 **스파이크 → 캐시 키/무효화 설계 → 구현** 3단계로 분해한다(§4).
5. byte-identical 게이트는 "기본 경로 무변경 + 캐시 히트 시 진단 재생 + 새 program id +
   전역 결정적 순서"를 지킬 때만 유지된다(§5).

---

## 1. 현재 전체 재컴파일 비용 구조와 캐시 무효화 단위

### 1.1 `un run` — 매 실행 전체 소스를 다시 컴파일

| 지점 | 확인 내용 |
|---|---|
| `rust/src/runner.rs:21-28` | `compile_source`가 호출될 때마다 `lex → parse → optimize → compiler::compile`을 소스 전체에 대해 수행. 부분 컴파일 API 없음. |
| `rust/src/module.rs:170-207` | 모듈 파일 하나를 읽어 `Source`를 만들고 `compile_source`로 **새 `Program`을 매번 생성**(`190`), `VM::with_context`로 top-level을 실행(`205-207`). |
| `rust/src/module.rs:68-72` | 프로세스 내 모듈 캐시 히트 시 `exports`만 반환. 런타임 재컴파일을 피하지만 프로세스 간에는 유지되지 않는다. |
| `rust/src/module.rs:279-284` | 모듈 캐시 키는 `std::fs::canonicalize(full_path)` 문자열 **또는 원본 경로**. 파일 내용·mtime·해시는 포함되지 않는다. |
| `rust/src/module.rs:152-155` | 디렉터리 모듈은 파일을 정렬한 뒤 순서대로 `load_file`하여 `program_id`를 수집. 순서 자체가 관측 가능한 top-level side effect 순서다. |
| `rust/src/module.rs:31-46`, `74-79` | 상대 import 경로 해석과 `loading_add` 기반 순환 import 검사. 캐시 키 설계가 이 경로를 우회하면 안 된다. |

즉 `un run`은 이미 "모듈 단위 컴파일"을 하지만, **캐시 단위는 경로뿐**이고
컴파일 산출물(bytecode/TIR/native)은 프로세스가 바뀌면 사라진다.

### 1.2 `un check` / `un obj` / `un native` — 단일 분석 단위

| 지점 | 확인 내용 |
|---|---|
| `rust/src/main.rs:346`, `355` | `un check` 계열: `check_program(&source, &root)` 한 번 → `TirProgram::lower(&source, &root, &checked, &[])` 한 번. |
| `rust/src/main.rs:526`, `535`, `542` | `un obj`: 동일하게 `check_program` → `lower` → `obj_compile(0, &lowered, ...)` 한 번. |
| `rust/src/typeck.rs:5773-5782` | `check_program`은 `Checker::new(source, root, opts).run()`으로 단일 `(source, root)`만 받는다. |
| `rust/src/typeck.rs:1843-1896` | `check_all`이 `self.root`를 두 번 순회(seed pass `1868`, 본 pass `1882`)해 `CheckedProgram` 하나를 만든다. |
| `rust/src/typeck.rs:177-192` | `CheckedProgram`은 `sigs/classes/aliases/functions/fn_by_span/generics/call_instances/enums`를 **프로그램 전체 단위**로 보관. |
| `rust/src/tir.rs:2767-2783` | `lower`는 `checked: &CheckedProgram` 하나와 `global_names`를 받아 `expand_generics`/`collect_fn_nodes`를 전역으로 수행. |
| `rust/src/tir.rs:816-818`, `2764-2769` | `lower`는 `parallel=false` 래퍼이고 기존 진입점(`un run`, `un native`, `un check`, `un obj`, `--embed`)이 이 래퍼를 그대로 쓴다. |

### 1.3 `un build` — 인라인 + exe 단위 캐시

| 지점 | 확인 내용 |
|---|---|
| `rust/src/main.rs:581-585` | `inline_user_modules_text`는 user module을 **텍스트로 인라인**한다(이름을 망글링해 span 일관성 유지). |
| `rust/src/main.rs:1418-1454`, `1478` | plain build는 인라인된 문자열을 다시 `Source` → lex → parse → optimize → typecheck → TIR로 전체 파이프라인을 돈다. |
| `rust/src/main.rs:1046-1063` | 캐시에는 `rustc`/`gcc`/`un.exe`/`libnrt.a`·`libunvm.a`의 identity가 들어간다. |
| `rust/src/main.rs:1065-1104` | 키 = 버전 문자열 + input + **원본 source bytes 전체** + 인라인 결과 전체 + `embed`/`dynamic`/`parallel` 플래그 + opt level + target triple + toolchain identity. |
| `rust/src/main.rs:1256-1272` | 히트 시 캐시된 exe를 복사하고 진단을 재생한 뒤 즉시 반환(전체 rebuild 생략). |
| `docs/guides/CLI.md:303-313` | 위 동작의 사용자 문서. 캐시 위치 `%TEMP%\un-build-cache-v1`, `UV_BUILD_CACHE=0`으로 비활성화. |

따라서 **모듈 한 줄 변경도 source bytes와 인라인 텍스트를 바꾸므로 exe 캐시 전체가
무효화**된다. 현재 무효화 단위는 `main.rs:1083-1103`가 만든 단일 digest 하나다.

### 1.4 프로세스 내 JIT/plan 캐시

| 지점 | 확인 내용 |
|---|---|
| `rust/src/jit_cache.rs:106-129` | `JIT_MODULES`, `JIT_FNS`, `TIR_FNS` 모두 키가 `(program_id, proto_index)` 계열. `TIR_FNS`는 AUDIT-001 이후 `JIT_FNS`와 분리. |
| `rust/src/vm/mod.rs:1848-1852` | `PLAN_CACHE`는 thread-local, 상한 64 FIFO. |
| `rust/src/vm/mod.rs:1981-2002` | `plan_for`의 키는 `program.id`. FIFO eviction은 오래된 `Rc<Program>`/`Rc<Plan>`을 버린다. |
| `docs/spec/ARCHITECTURE.md:156-159`, `177-183` | 모든 per-program JIT 상태는 포인터가 아닌 단조 증가 `Program.id`로 키잉. 재할당 주소 재사용으로 stale entry가 나오지 않도록 설계됨. |

### 1.5 캐시 무효화 단위 **제안** (설계안)

아래는 제안이며 현재 코드의 사실이 아니다. 목표는 "재사용은 모듈 단위, 무효화 판정은
내용 해시 단위, 최종 조립은 전역 결정적 순서"다.

| 층 | 제안 키 | 재사용 단위 | 무효화 트리거 |
|---|---|---|---|
| 소스/모듈 | `(canonical path, content hash, source normalization 결과)` | 개별 `.un` 파일. 현재 `module.rs:279-284`의 경로 키에 내용 해시를 추가. | 파일 내용 변경. 경로만 같고 내용이 다르면 미스. |
| 분석 | `(entry hash, 정렬된 module hash 목록, CheckOptions/flag)` | `CheckedProgram` 조립 결과. 개별 모듈 typeck 결과는 캐시하되 **전역 조립은 항상 다시 실행**. | 위 목록의 어느 항목이든 변경. |
| TIR/native | `(분석 키, global_names, parallel flag, class id 배열)` | `TirProgram` 및 native artifact. class id는 전역 정렬 결과로 재계산(§2.2). | class 집합/이름/필드 순서 변경. |
| exe | `(분석 키, TIR 키, inlined text digest, flags, toolchain identity)` | `un build` 산출물 exe 단위는 유지. | 위 항목 중 하나라도 변경. 부분 relink는 도입하지 않음. |
| JIT/plan | `(신규 Program.id, proto_index)` | 런타임 엔트리. 재컴파일 시 이전 id를 **재사용하지 않고** `clear_program`/`clear_plan_cache` 호출. | 모든 재컴파일. |

`main.rs:1081-1095`의 `inline_user_modules_text` 호출은 이미 "모듈 내용이 키에 들어간다"는
전제를 구현해 두었다. 제안은 그 인라인 blob을 **모듈별 digest 목록으로 분해**해
"어느 모듈이 바뀌었는지"를 판별 가능하게 만드는 확장이다. 단, 최종 exe digest는
현재와 동일한 입력 집합을 유지해야 한다(§5).

---

## 2. typeck/TIR 분석 단위를 모듈별로 쪼갤 때의 순서 의존 위험

### 2.1 typeck은 단일 루트·단일 결과를 전제

- `rust/src/typeck.rs:1843-1896`: `check_all`은 `self.root` 하나를 시드 pass(`1868`)와
  본 pass(`1882`)로 두 번 순회하고, `CheckedProgram` 하나를 `std::mem::take`로 완성한다.
- `rust/src/typeck.rs:1400-1405`: `use`는 `import_names`에 이름만 수집한다.
- `rust/src/typeck.rs:1865-1867`, `1879-1881`: 그 이름들은 전부 `Ty::Any`로 시드된다.
  즉 **현재 typeck은 import된 모듈의 시그니처를 갖지 않는다**. 모듈별 typeck 결과를
  캐싱하려면 이 `Any` 관점을 그대로 유지하거나, 변경하려면 CMP-05 + ARC-00 승인이
  필요하다(`docs/OPENCODE_SESSION_SYSTEM.md:157`, `176-186`).
- `rust/src/typeck.rs:5777-5782`: 진입점 시그니처 자체가 `(source, root)` 1쌍이다.

**위험**: 모듈 A의 typeck 결과를 캐시하고 모듈 B만 다시 검사하면, A가 노출한 이름의
타입이 `Any`로 남거나(현재 의미론 유지 시 문제 없음) 반대로 B가 A의 class/alias를
참조할 때 A의 `checked.classes`/`aliases`가 병합되지 않아 진단이 달라진다.

### 2.2 class id / TIR 순서 의존

| 지점 | 확인 내용 |
|---|---|
| `rust/src/tir.rs:1096-1097` | `ClassTable::new`는 `checked.classes.keys()`를 모아 **`sort_unstable()`** 한다. class id는 이 정렬 순서의 인덱스다. |
| `rust/src/tir.rs:1110-1113` | 이름 → `u16` id 매핑이 인덱스로 만들어진다. |
| `rust/src/tir.rs:1102-1108`, `1191-1197`, `1199-1213` | enum 이름도 정렬·추가되고, methods/setters/field_order가 같은 `names` 순서로 병렬 배열을 이룬다. |
| `rust/src/natcode.rs:745-750` | native codegen은 `tir.class_names.iter().enumerate()`의 `class_id`로 `class_methods`를 인덱싱한다. |
| `rust/src/natcode.rs:4197-4198` | 호출부도 `TirTy::Class(class_id)`로 receiver를 비교한다. |
| `docs/spec/ARCHITECTURE.md:194-197` | `class_layouts`는 이름 키, append-dedup, **재정렬 금지**. 같은 이름·다른 필드 순서의 두 번째 class는 정확도는 유지되고 JIT 속도만 저하(TD-51). |

**위험**: 모듈별 TIR을 따로 만들면 각 모듈의 classes 집합에 대한 로컬 `u16` id가
전체 프로그램 기준 id와 달라진다. 예컨대 전체 정렬에서 3번이던 class가 모듈 단위
정렬에서 0번이 되면, 이전에 캐시된 native/JIT 엔트리의 `TirTy::Class(3)`은 다른
클래스를 가리킨다. `jit_cache.rs:119-129`의 키는 `(program_id, proto_index)`뿐이라
class id 변화를 감지하지 못한다.

**완화 계약(제안)**: 캐시 가능한 것은 "개별 모듈의 원시 AST/의존 정보"까지만 하고,
`ClassTable::new`에 해당하는 **전역 정렬·조립 단계는 항상 새로 실행**한다. 조립 결과의
class id 배열을 TIR/native 캐시 키에 포함시키고, 배열이 달라지면 캐시를 미스로 처리한다.
`ARCHITECTURE.md:194-197`의 non-reorder 계약을 모듈 분할 후에도 그대로 유지한다.

### 2.3 `Program.id` / JIT cache 순서 의존

| 지점 | 확인 내용 |
|---|---|
| `rust/src/bytecode/mod.rs:174-179` | `PROGRAM_ID_SEQ`는 전역 `AtomicU64`, `next_program_id()`는 단조 증가값을 반환. 주소 재사용과 무관. |
| `rust/src/module.rs:204-205` | 모듈 로드 시 `program.id`를 캐시 `CachedModule`에 저장(다이렉트 모듈 `100-108`, 디렉터리 모듈 `135`, `154-155`). |
| `rust/src/jit_cache.rs:224-255` | bytecode JIT와 TIR 엔트리는 각각 `(program_id, proto_index)`로 등록·조회. |
| `rust/src/vm/mod.rs:1981-2002` | `PLAN_CACHE`도 `program.id` 키. |
| `docs/spec/ARCHITECTURE.md:156-163`, `198-203` | id는 단조 증가이고, `clear_program(id)`가 정확히 한 program의 코드를 해제. 재진입은 계약 위반. |
| `rust/src/runtime/world/modules.rs:50-51` | unload 후 같은 경로를 다시 import하면 **새 id로 새 program**이 컴파일된다. |

**위험**: 증분 재컴파일이 "같은 모듈이므로 이전 `Program.id`를 재사용한다"고 하면
`JIT_FNS`/`TIR_FNS`/`PLAN_CACHE`가 이전 코드를 그대로 반환한다. 반대로 id를 새로
발급만 하고 이전 엔트리를 지우지 않으면 메모리와 타입 관점이 어긋난다. 따라서
"새 id 발급 + 이전 id 정리"는 한 원자적 단계여야 한다(§3).

### 2.4 proto/statement 순서

`rust/src/module.rs:152-155`는 디렉터리 모듈 파일을 정렬해 처리하고,
`rust/src/tir.rs:2787`은 `collect_fn_nodes(root)`로 함수 노드를 수집한다. 캐시된
모듈 조각을 다시 조립할 때 이 순서가 달라지면 proto index가 달라지고, proto index는
`jit_cache.rs:224-255`의 키 절반이다. 따라서 조립 순서도 §2.2의 전역 결정적 단계에서
고정해야 한다.

---

## 3. module unload(D-093/D-094)와의 충돌 여부 — 내부 API만 사용

### 3.1 결정 사항 확인

| 지점 | 확인 내용 |
|---|---|
| `docs/project/DECISIONS.md:1322-1323` | D-093 §4: `PLAN_CACHE` 64 FIFO 유지, 모듈 unload/hot-reload는 **당시 미설계**로 명시. |
| `docs/project/DECISIONS.md:1317-1321` | JIT 코드 메모리는 `clear_program`/`clear()`로만 해제, 호출 경로 4곳 확정, `clear()` 후 재진입은 계약 위반. |
| `docs/project/DECISIONS.md:1329` | D-093의 영향: 공개 API/C ABI/`Op`/`unrt_*` 심볼 변경 없음. |
| `docs/project/DECISIONS.md:1342-1351` | D-094: opt-in unload 허용. 의미는 "심볼·레지스트리·JIT 정리"로 한정, 객체 메모리는 유계 누수, 모듈→program_id 추적 신설, 재진입 금지. |
| `docs/project/DECISIONS.md:1352-1353` | reload는 top-level side effect를 다시 실행하며 **호출자가 의도적으로 상태를 초기화**하므로 `un run`과 byte-identical을 요구하지 않음. |
| `docs/project/DECISIONS.md:1354-1355` | **공개 API로 노출하려면 별도 승인**. `unrt_*` C ABI로 내보내려면 NRT-06 + CMP-05 + ARC-00 승인 재취득. |
| `docs/project/DECISIONS.md:1421-1425` | 후속: `vm::clear_plan_cache(program_id)`와 `unregister_class`까지 포함, native class는 보존. |

### 3.2 기존 내부 API (이미 구현됨)

| 지점 | 확인 내용 |
|---|---|
| `rust/src/runtime/world/modules.rs:38-60` | `module_cache_remove(key)`: 캐시 엔트리 제거 후 `release_jit` 호출. |
| `rust/src/runtime/world/modules.rs:61-90` | `module_cache_clear()`와 `release_jit`: 각 program id에 `jit_cache::clear_program`, `vm::clear_plan_cache` 호출, 모듈이 추가한 class만 `unregister_class`. |
| `rust/src/runtime/world/modules.rs:43-51` | alias `Obj`는 남고, 객체 메모리는 유계 누수, unload 후 재진입 금지, 새 import는 새 id. |
| `rust/src/jit_cache.rs:258-278` | `clear_program`이 `JIT_FNS`/`TIR_FNS`/`JIT_MODULES`/`JIT_LAZY_ATTEMPTED`에서 해당 id를 제거하고 모듈 메모리 해제. |
| `rust/src/vm/mod.rs:1854-1860` | `clear_plan_cache`는 살아있는 VM이 그 program을 실행 중이면 호출 금지. |
| `rust/src/module.rs:80-97` | class는 before/after diff로 추적. native class와 프로그램 시작 시 이미 있던 class는 보존. |
| `docs/spec/ARCHITECTURE.md:198-203` | arena/id namespace는 `clear()` 경계를 넘어 일관되어야 함. 기본 경로는 런타임에 아무것도 unload하지 않음. |

### 3.3 충돌 판정

- **충돌 없음**: 증분 캐시가 위 내부 함수들만 호출하고, 재컴파일된 모듈에 **새 `Program.id`**를 부여하며, 이전 id의 JIT/TIR/PLAN/class 레지스트리 엔트리를 정리하면 D-093/D-094의 계약과 같은 방향이다
  (`DECISIONS.md:1349-1351`, `modules.rs:82-90`, `ARCHITECTURE.md:156-163`).
- **충돌 있음(금지)**: (a) 이전 `Program.id`를 재사용한 캐시 히트, (b) `clear_program` 후 해당 JIT 엔트리 재진입, (c) 살아있는 VM이 실행 중인 program의 `clear_plan_cache`, (d) native class까지 지우는 over-unload, (e) 기본 경로에서 unload 실행. 각각 `jit_cache.rs:258-278`, `vm/mod.rs:1854-1860`, `module.rs:80-97`, `DECISIONS.md:1343-1344`에 반한다.
- **공개 ABI**: 이 Work에서는 `unrt_*`/`nrt_*` 심볼을 추가·변경하지 않는다. 승인 대상 목록은 `docs/OPENCODE_SESSION_SYSTEM.md:176-186`, `AGENTS.md` §공개 인터페이스에 있고 D-094 §5가 별도 승인을 요구한다(`DECISIONS.md:1354-1355`). 따라서 캐시 무효화 트리거와 unload 훅은 **내부 API로만** 설계한다.
- **byte-identical과 unload**: D-094 §4는 opt-in reload를 byte-identical 게이트 대상에서 제외한다(`DECISIONS.md:1352-1353`). 증분 캐시의 기본 경로는 이 opt-in 경로와 섞지 않고, `un run`/`un native`/`un build`의 게이트에는 영향을 주지 않아야 한다.

---

## 4. 3단계 Work 분해

### STEP 1 — 스파이크 (조사·측정만, 제품 코드 변경 없음)

- 목표: §1~§3의 사실을 실제 게이트로 재확인하고, 재컴파일 비용을 측정한다.
- 확인 항목: `module.rs:279-284`의 경로 키, `typeck.rs:1843-1896`의 단일 루트,
  `tir.rs:1096-1113`의 class id 정렬, `jit_cache.rs:119-129`/`vm/mod.rs:1981-2002`의
  id 키잉, `main.rs:1065-1104`의 exe 키.
- 실행 명령(결과는 아직 측정하지 않았으므로 보고하지 않는다):
  `scripts/test.ps1`, `scripts/differential.ps1`,
  `scripts/unbc-roundtrip.ps1 -IncludeNegative`, `scripts/bench.ps1 -Group all`.
- 산출: 측정 메모(이 RFC의 부록 또는 후속 Work 문서). 소유: CMP-05 조사 + QA-09 게이트 실행.
- 완료 조건: "어느 단위가 몇 번 다시 컴파일되는가"를 코드 근거와 게이트 결과로 설명.

### STEP 2 — 캐시 키/무효화 설계 (설정·승인)

- 목표: §1.5의 키 표를 확정하고, §2의 전역 조립 계약과 §3의 정리 순서를 ADR로 고정.
- 결정 필요 항목:
  1. 모듈 키에 포함할 해시의 범위(원본 bytes vs `Source::new` 정규화 결과 —
     `main.rs:1077-1078`이 정규화 결과를 쓰고 있음).
  2. typeck 결과 캐시의 경계(`Ty::Any` import 관점 유지 여부 — `typeck.rs:1865-1867`).
  3. class id 배열/proto 순서를 TIR 캐시 키에 포함할지(§2.2/§2.4).
  4. `Program.id` 발급과 `clear_program`/`clear_plan_cache`/`unregister_class`의 원자성.
  5. 캐시 히트 시 진단 재생 포맷(`main.rs:1125-1129`, `CLI.md:309-311`).
- 승인/통보: `typeck.rs`/`tir.rs`는 CMP-05 소유·공동관리(`OPENCODE_SESSION_SYSTEM.md:124`, `157-158`),
  `jit_cache.rs`는 JIT-04 공동관리(`159`), `main.rs`는 ARC-00 통합 소유(`154`, `165`).
  공개 인터페이스 변경 없음(§3.3)이므로 ABI 승인은 불필요.
- 완료 조건: 각 키의 무효화 트리거와 게이트 무변경 논증이 문서화되고 ARC-00 승인.

### STEP 3 — 구현 (승인 후)

- 제안 순서(의존성 기준, `OPENCODE_SESSION_SYSTEM.md:784-795`의 통합 순서 준수):
  1. FE-01: `module.rs` 모듈 키에 내용 해시 추가(`module.rs:279-284`). 경로 해석·순환 검사 유지(`31-46`, `74-79`).
  2. CMP-05: 모듈별 분석 캐시 + 전역 결정적 조립(`typeck.rs:1843-1896`, `tir.rs:1096-1113`, `2767-2783`). class id/proto 순서 고정.
  3. VM-02/JIT-04: 새 `Program.id` 발급 및 stale 엔트리 정리 훅(`bytecode/mod.rs:174-179`, `jit_cache.rs:258-278`, `vm/mod.rs:1854-1860`).
  4. ARC-00: `main.rs`의 build 캐시 키를 모듈별 digest 목록으로 분해하되 최종 digest 입력 집합 유지(`main.rs:1065-1104`, `1256-1272`).
  5. QA-09: §5 게이트 전체 재실행.
- 완료 조건: STEP 2의 계약을 코드가 만족하고 §5 게이트가 모두 통과. 상태는 통합 후에만 `merged`(`OPENCODE_SESSION_SYSTEM.md:797-805`).

---

## 5. byte-identical 게이트 유지 조건

### 5.1 게이트와 비교 기준

| 게이트 | 비교 기준(코드 근거) |
|---|---|
| `scripts/test.ps1` | `test/MANIFEST.txt`의 `group|path`를 실행하고 `=== Result: N passed, M failed ===`를 집계(`test.ps1:6-8`, `96-98`, `249`). `[FAIL]`·crashed·badFiles 증가 시 exit 1(`129-134`, `269`). |
| `scripts/differential.ps1` | `UV_JIT=0` vs 기본 JIT. Positive는 stdout 동일, Negative는 exit code 동일을 요구(`differential.ps1:8-14`, `71-87`, `134-135`). |
| `scripts/unbc-roundtrip.ps1 -IncludeNegative` | `un run` vs `un compile` + `un run <file>.unbc`. stdout/stderr/exit를 **바이트 비교**(`unbc-roundtrip.ps1:9-11`, `98`, `126-135`, `182`, `204`, `211`). |
| `scripts/compile-check.ps1` | `un run` vs `un native` stdout/stderr/exit 바이트 비교 + `un check` exit 확인(`compile-check.ps1:3-9`, `101`). |
| `scripts/exe-diff.ps1` | raw stdout/stderr 바이트와 exit code 비교(`exe-diff.ps1:3-11`, `30-31`, `92-94`, `192`). |
| `scripts/edge-fuzz.ps1` | VM/JIT-off/Compile/Python/Node 간 exit code 및 출력 비교, 문서화된 차이만 예외(`edge-fuzz.ps1:3-9`, `96`, `106`, `127`). |

### 5.2 반드시 지켜야 할 조건

1. **기본 경로 무변경**: 캐시가 꺼져 있거나 미스일 때 현재 파이프라인과 같은 순서·같은
   진단을 낸다(`main.rs:1256-1272`, `CLI.md:312-313`). D-094의 opt-in unload를
   기본 경로에 섞지 않는다(`DECISIONS.md:1343-1344`).
2. **히트 시 진단 재생**: `skipped:` 경고와 rustc 진단을 그대로 재생해야 한다
   (`main.rs:1065-1067`, `1125-1129`, `CLI.md:309-311`). 캐시 히트에서 stderr가
   줄어들면 `exe-diff.ps1:92-94`가 즉시 잡는다.
3. **결정적 순서**: 디렉터리 모듈 파일 정렬(`module.rs:152-155`), class 이름 정렬
   (`tir.rs:1096-1097`, `1102-1108`), class_layouts 비재정렬
   (`ARCHITECTURE.md:194-197`)을 유지해야 binary/출력이 달라지지 않는다.
4. **신선한 id + 완전한 정리**: 재컴파일마다 새 `Program.id`(`bytecode/mod.rs:174-179`)
   를 발급하고 이전 id의 JIT/TIR/PLAN/class 엔트리를 정리한다
   (`jit_cache.rs:258-278`, `vm/mod.rs:1854-1860`, `modules.rs:82-90`). 살아있는 VM이
   실행 중인 program은 정리하지 않는다(`vm/mod.rs:1859-1860`).
5. **의미론 고정**: `use` 이름을 `Ty::Any`로 두는 현재 typeck 관점
   (`typeck.rs:1865-1867`, `1879-1881`), class_parents를 NRT에 등록하지 않는 현재
   결정(`tir.rs:806-812`), JIT bail의 tag=2 인터프리터 재실행
   (`ARCHITECTURE.md:190-193`)을 바꾸지 않는다.
6. **측정과 정확성 분리**: 성능 비교는 정확성 게이트가 모두 통과한 뒤에만 수행한다
   (`OPENCODE_SESSION_SYSTEM.md:819-821`). `docs/guides/BENCHMARK_GUIDE.md`의
   기준치 갱신은 BENCH-10 소유(`OPENCODE_SESSION_SYSTEM.md:130`, `689-696`).

### 5.3 회귀 시 판정

게이트 차이가 나면 "캐시 키 누락" / "순서 비결정" / "stale JIT id" / "진단 미재생" 중
어디인지 위 조건과 근거 줄을 대조해 분류하고, 테스트를 삭제하거나 기준을 낮추지 않는다
(`OPENCODE_SESSION_SYSTEM.md:647-653`, `805`). 미실행 항목은 통과로 보고하지 않는다
(`OPENCODE_SESSION_SYSTEM.md:41`, `74-76`).

---

## 6. 근거 색인 (이 문서에서 인용한 위치)

- `rust/src/main.rs:581-585, 1046-1063, 1065-1104, 1115-1129, 1245-1272, 1290-1294, 1418-1454, 1478`
- `rust/src/module.rs:23-67, 68-72, 80-97, 100-108, 112-163, 170-207, 279-284`
- `rust/src/runner.rs:21-28`
- `rust/src/typeck.rs:1400-1405, 177-192, 1843-1896, 1865-1867, 1879-1881, 5773-5782`
- `rust/src/tir.rs:796-818, 1094-1113, 1155-1225, 2642-2645, 2764-2787, 6598-6608`
- `rust/src/natcode.rs:745-750, 4197-4198`
- `rust/src/bytecode/mod.rs:159-179`
- `rust/src/jit_cache.rs:106-129, 224-255, 258-278`
- `rust/src/vm/mod.rs:1846-1872, 1978-2002`
- `rust/src/runtime/world/modules.rs:1-30, 38-90`
- `docs/spec/ARCHITECTURE.md:140-163, 166-212`
- `docs/project/DECISIONS.md:1310-1360, 1421-1425`
- `docs/OPENCODE_SESSION_SYSTEM.md:118-165, 176-186, 784-821`
- `docs/guides/CLI.md:296-313`
- `scripts/test.ps1:6-8, 96-98, 106-134, 249, 269`
- `scripts/differential.ps1:8-14, 71-87, 134-135`
- `scripts/unbc-roundtrip.ps1:9-11, 98-135, 182, 204, 211`
- `scripts/compile-check.ps1:3-9, 101`
- `scripts/exe-diff.ps1:3-11, 30-31, 92-94, 192`
- `scripts/edge-fuzz.ps1:3-9, 96, 106, 127`
