# RFC 2026-11-27 — Un 패키지 매니저 (opt-in 매니페스트 / 락파일)

> 상태: **조사 완료 / RFC 초안**. 구현·커밋·`review` 없음.
> Work ID: `W-2026-11-27-BIG-05` / 요청 세션: ARC-00 / 산출물: 이 문서 **1개**.
> 근거 표기: 모든 `path:line`은 `C:\dev\un` @ HEAD `9262c46` 기준(worktree 동일 커밋).
> 문서 규칙: `[현행]`은 코드·문서에서 확인한 사실, `[제안]`은 새 설계다. `[제안]`에는
> 왜 그 필드/규칙이 필요한지 기존 코드 근거를 붙인다. 근거 없는 단정은 쓰지 않는다.

---

## 0. 조사 기준 — 현행 `use` 해석 계약

이 절은 이하 모든 영향 분석의 전제다.

| # | 사실 | 근거 |
|---|---|---|
| A | `use` 경로는 파서가 `Const::Str`로 스탬프하고 그 값이 `Op::Use` 이름으로 전달된다. 상대 깊이는 `.` 반복 + `segments.join(".")`로 인코딩된다. | `rust/src/parser.rs:337-346`, `rust/src/parser.rs:387-411` |
| B | VM은 이름을 `.`로 split 한다. **bare 단일 이름 + native registry 등록**인 경우에만 `modules::include`가 우선하고, 나머지는 `module::import_file`다. 과거 마지막 세그먼트로 native를 고르던 버그가 명시적으로 수정돼 있다. | `rust/src/vm/mod.rs:1351-1362`, `rust/src/native/mod.rs:43-59` |
| C | 일반 import는 importing 파일 디렉터리를 먼저, 없으면 `Global.PATH`를 찾는다. 문서도 같은 순서를 명시한다. | `rust/src/module.rs:224-235`, `docs/guides/CLI.md:46-48`, `docs/guides/CLI.ko.md:45-48`, `AGENTS.md:226-227` |
| D | `Global.PATH`는 CLI가 cwd로 초기화하고(`native::init` → `world::set_path`) resolver가 `world::path()`로 읽는다. `Runner.Load`도 `Global.PATH` 기준이다. | `rust/src/main.rs:266-267`, `rust/src/native/mod.rs:35-37`, `rust/src/runtime/world/modules.rs:98-103`, `rust/src/module.rs:53`, `rust/src/module.rs:231`, `AGENTS.md:220`, `AGENTS.md:292` |
| E | 명시적 상대 import(`.` / `..`)는 importing 파일 기준 디렉터리에서만 찾고 cwd fallback이 **없다**. | `rust/src/module.rs:35-46`, `rust/src/module.rs:237-269` |
| F | 파일 우선, 그 다음 `dir/mod.un`, 그 다음 정렬된 모든 `.un` 병합. 디렉터리 모듈은 여러 program id를 만든다. | `rust/src/module.rs:119-169`, `test/fixtures/dirmod/mod.un:1-3`, `test/fixtures/dirall/a.un:1` |
| G | 캐시 키는 `canonicalize(full_path)` 결과 문자열이며 실패 시 원문 경로다. 히트 시 exports를 clone하고 파일을 재실행하지 않는다. 순환 감지도 같은 키를 쓴다. | `rust/src/module.rs:68-79`, `rust/src/module.rs:279-284`, `rust/src/runtime/world/modules.rs:32-37`, `rust/src/runtime/world/modules.rs:92-97` |
| H | program id는 전역 atomic으로 실행마다 증가하고, `load_file`가 캡처해 `CachedModule`에 저장된다. | `rust/src/bytecode/mod.rs:159-179`, `rust/src/module.rs:98-109`, `rust/src/module.rs:204`, `rust/src/runtime/world/modules.rs:17-30` |
| I | 에러 캐럿은 모듈 자체 `Source`를 사용하고 파일 라벨은 `file_stem`이다. import 내부 오류는 모듈 파일/라인 + `use` 라인 프레임으로 표시된다. | `rust/src/error.rs:82-108`, `rust/src/source.rs:37-42`, `rust/src/vm/mod.rs:1363-1374`, `rust/src/runtime/context.rs:125-163`, `docs/guides/CLI.md:101-113` |
| J | module/alias 객체의 타입 이름은 이름 기준 `intern_type` 캐시에 저장된다. cache 조회 경로도 있다. | `rust/src/runtime/world/caches.rs:15-39`, `rust/src/runtime/modules.rs:26`, `rust/src/runtime/modules.rs:69`, `rust/src/runtime/modules.rs:83` |
| K | unload는 D-094에서 opt-in으로 허용됐지만 **공개 API 노출은 별도 승인**이며 `unrt_*` C ABI 노출은 재승인 대상이다. | `docs/project/DECISIONS.md:1337-1360` (특히 `1354-1355`), `docs/spec/ARCHITECTURE.md:198-203` |

---

## 1. manifest / lockfile 스키마와 버전 정책 초안

### 1.1 설계 전제 (현행 근거)

- `[현행]` resolver는 경로 존재 여부만 검사한다(`module_exists`: `rust/src/module.rs:270-278`). `use` 문자열/경로에 버전을 담는 필드는 이 함수와 `resolve_module`(`rust/src/module.rs:224-235`)에 없다. 따라서 아래 버전 필드는 전부 `[제안]`이며 **현행 동작을 설명하는 것이 아니다**.
- `[현행]` native module은 파일이 아니라 `native::init`의 명시적 등록 테이블에서 온다(`rust/src/native/mod.rs:43-59`, `rust/src/runtime/modules.rs:44-53`). 락파일은 파일 기반 의존성만 해시로 고정할 수 있다.
- `[현행]` 빌드 캐시 키는 "소스 바이트(인라인된 사용자 모듈 포함) + 입력 경로 + 플래그 + toolchain/rustc/linker/un.exe/libnrt.a 신원"이다(`docs/guides/CLI.md:303-313`). 락파일 해시의 재료도 최소한 **소스 바이트와 경로**여야 한다는 근거가 여기 있다.

### 1.2 manifest — `un.toml` [제안]

```toml
schema_version = 1
name = "my-app"
version = "0.1.0"
requires = ">=0.1, <1"          # 해석 규칙 미정: §1.4

[resolve]
mode = "manifest"               # 파일이 있으면 opt-in 활성화. 없으면 현행 경로 100%
native_first = true             # 현행 우선순위 보존: rust/src/vm/mod.rs:1355-1358

[deps]
utils = { path = "vendor/utils", version = "1.2.3" }
"pkg.core" = { path = "../core", version = "~1.4" }
```

| 필드 | 제안 이유 / 근거 |
|---|---|
| `schema_version` | `.unbc`는 `MAGIC`/`VERSION`을 헤더에 두고 reader가 버전 불일치를 거부한다(`rust/src/bytecode/mod.rs:12-13`, `rust/src/bytecode/unbc.rs:39-40`, `rust/src/bytecode/unbc.rs:244-246`). 같은 엄격성을 텍스트 포맷에 적용한다. |
| `name` / `version` | `use`의 별칭·모듈 객체는 이름 기준으로 intern된다(`rust/src/runtime/world/caches.rs:29-39`, `rust/src/runtime/modules.rs:26`, `rust/src/runtime/modules.rs:69`). 이름 충돌을 감지하기 위한 선언 필드다. 비교 규칙은 §1.4. |
| `requires` | 엔진 버전 게이트용이나 현행 저장소에 엔진 버전 비교 코드가 없다(`rust/src/module.rs:224-278`). **[제안 단계에서는 기록만 하고 강제는 하지 않는다]** — 강제는 별도 승인. |
| `[resolve].mode` | opt-in 스위치. 부재 시 현행 resolver를 그대로 호출해야 한다(`docs/project/DECISIONS.md:1343-1344`, `rust/src/vm/mod.rs:1360-1362`). |
| `[resolve].native_first` | 현행 계약은 bare native 이름이 파일보다 우선한다(`rust/src/vm/mod.rs:1355-1358`). 기본값 `true`로 고정해 manifest가 있어도 우선순위를 바꾸지 않는다. |
| `[deps]` 키 | `module::import_file`가 `name_parts.join(".")`로 모듈 이름을 만들고(`rust/src/module.rs:63-66`), 별칭은 `Op::Use` 플래그로 전달된다(`rust/src/vm/mod.rs:1331-1337`). 키=모듈 이름, 별칭=호출부 지정으로 1:1 대응시킨다. |
| `[deps].path` | 현행 유일한 해석 재료는 상대/절대 파일 경로다(`rust/src/module.rs:224-269`). 원격 레지스트리는 이 RFC 범위 밖이다(네트워크 fetch 코드 없음; `rust/src/native/mod.rs:58`의 `http`는 언어 모듈 등록일 뿐 패키지 fetch가 아니다). |

### 1.3 lockfile — `un.lock` [제안]

```toml
schema_version = 1

[[package]]
spec = "utils"                  # use 경로 문자열 (rust/src/module.rs:63)
canonical = "<canonicalize 결과>"  # 캐시 키와 동일 (rust/src/module.rs:279-284)
kind = "file"                   # file | dir-mod | dir-all | native
sha256 = "<소스 바이트 해시>"     # docs/guides/CLI.md:305 (build cache key 근거)
alias = "utils"                 # rust/src/vm/mod.rs:1331-1337
members = []                    # dir-all일 때 정렬된 .un 목록 (rust/src/module.rs:146-155)
```

| 규칙 | 근거 |
|---|---|
| 엔트리 키는 `canonical` 문자열 하나. `spec` 별칭은 참조용 보조 필드다. | 캐시가 canonicalize 경로로 키를 잡으므로(`rust/src/module.rs:279-284`, `rust/src/runtime/world/modules.rs:32-37`) 락파일이 다른 키를 쓰면 캐시와 이중 관리가 된다. |
| `kind`는 네 종류만 둔다. | 파일/`mod.un`/전체 `.un`은 `load_inner`의 세 분기(`rust/src/module.rs:119-169`), native는 registry 분기(`rust/src/vm/mod.rs:1357-1358`)다. |
| `sha256`은 소스 바이트(인라인 사용자 모듈 포함) 기준. | 빌드 캐시가 같은 재료를 키에 포함한다(`docs/guides/CLI.md:305-306`). |
| **`program_id`는 락파일에 기록하지 않는다.** | id는 프로세스/실행별 atomic 값이고(`rust/src/bytecode/mod.rs:174-179`), reimport는 새 id를 받는 것이 계약이다(`rust/src/runtime/world/modules.rs:50-51`, `rust/src/runtime/world/modules.rs:199-236`). 영속화하면 unload/JIT 정리 대상과 어긋난다(`rust/src/runtime/world/modules.rs:82-90`). |
| native 의존성은 이름만 기록하고 해시/경로를 갖지 않는다. | native 멤버는 `world::register_native` 테이블에서 로드된다(`rust/src/native/mod.rs:43-59`, `rust/src/runtime/modules.rs:44-53`). |
| `members`는 정렬 순서를 보존한다. | 디렉터리 모듈이 `files.sort()` 후 로드한다(`rust/src/module.rs:146-155`). |

### 1.4 버전 정책 초안

1. **스키마 버전은 엄격 비교**한다: 기록된 `schema_version`이 지원 값과 다르면 `.unbc` reader가 `VERSION` 불일치를 거부하듯 거부한다(`rust/src/bytecode/unbc.rs:244-246`).
2. **필드 추가는 additive**: optional 필드/플래그는 `.unbc`가 `VERSION`을 올리지 않고 헤더 플래그·새 태그를 추가한 방식(`rust/src/bytecode/unbc.rs:6-11`, `rust/src/bytecode/unbc.rs:18-20`, `rust/src/bytecode/unbc.rs:26-33`)을 따라, 알 수 없는 키는 무시하고 기존 reader가 계속 읽을 수 있게 한다. layout 재배열은 스키마 버전 승격 대상이다.
3. **`Op` / `.unbc` `MAGIC` / `VERSION`은 변경하지 않는다**: 패키지 매니저는 소스 해석 단계 기능이고, `.unbc` 포맷은 별도 승인 대상이다(`rust/src/bytecode/unbc.rs:9`, `rust/src/bytecode/unbc.rs:19`, `rust/src/bytecode/mod.rs:12-13`, `docs/guides/CLI.md:34`).
4. **의존성 버전 문자열 비교 규칙은 미정**: 현행 코드에는 버전 비교 근거가 없으므로(`rust/src/module.rs:224-278`, `rust/src/native/mod.rs:43-59`) 초안에서는 `version`을 락파일에 **기록만** 하고, 불일치 시 거부/경고 중 어떤 쪽으로 할지는 구현 전 별도 승인 사항으로 남긴다. 추측으로 정책을 확정하지 않는다.

---

## 2. `use` 경로 해석/우선순위 변경이 미치는 영향

### 2.1 traceback caret

- `[현행]` caret 라벨은 `Source::name()` = `file_stem`이고, 줄/열/캐럿 길이는 해당 `Source`에서 계산된다(`rust/src/error.rs:82-108`, `rust/src/source.rs:37-42`, `rust/src/source.rs:48-64`). 프레임도 `source.name()`을 `<...>`로 감싼다(`rust/src/runtime/context.rs:125-163`).
- `[현행]` import 내부 오류는 모듈의 `Source`로 캐럿을 그리고, `use`를 실행한 라인이 프레임으로 추가된다(`rust/src/vm/mod.rs:1363-1374`, `rust/src/module.rs:187-189`, `docs/guides/CLI.md:111-113`, `docs/guides/CLI.ko.md:111-112`). 픽스처는 `test/fixtures/traceback_import/main.un:1`과 `test/fixtures/traceback_import/mod.un:1-4`이며, negative manifest는 여기서 `un: error trace` 부분 문자열만 검사한다(`test/negative/manifest.txt:56`, 형식은 `AGENTS.md:263-264`).
- [영향] 우선순위 변경으로 **다른 파일이 선택되면** 캐럿의 파일 라벨·줄·열·소스 텍스트가 바뀐다. file_stem이 같으면 라벨은 같아 보이나 줄/열이 달라질 수 있다(`rust/src/source.rs:37-42`). 즉 caret은 "경로 해석 결과의 함수"이며, 경로를 바꾸는 기능은 반드시 traceback 기대값을 함께 재정의해야 한다.
- [제안] manifest가 선택한 파일도 동일하게 `Source::new(해결된_경로, 텍스트)`로 만들어 `LangError.with_source`에 넣는다(`rust/src/module.rs:183`, `rust/src/module.rs:190-195`, `rust/src/error.rs:73-76`). 경로를 별도 라벨로 덮어쓰지 않는다 — 현행 라벨 규칙을 그대로 유지하기 위해서다(`rust/src/source.rs:37-42`).

### 2.2 모듈 캐시

- `[현행]` 캐시 키는 canonicalize 경로이고, 히트 시 `exports`를 clone해 반환하며 모듈 top-level를 재실행하지 않는다(`rust/src/module.rs:68-72`, `rust/src/module.rs:279-284`, `rust/src/runtime/world/modules.rs:32-37`). 순환 감지도 같은 키를 쓴다(`rust/src/module.rs:74-79`, `rust/src/runtime/world/modules.rs:92-97`).
- `[현행]` 캐시 엔트리는 `exports`, `program_id`, `extra_program_ids`, `class_names`를 담는다(`rust/src/runtime/world/modules.rs:17-30`). `class_names`는 load 전후 class registry diff로 채운다(`rust/src/module.rs:80-109`).
- [영향] 우선순위가 바뀌어 **canonical 경로가 달라지면** 새 캐시 엔트리가 생기고 top-level side effect가 한 번 더 실행된다(=현행과 동작 차이). 반대로 같은 canonical 경로로 수렴하면 캐시 히트가 유지된다. `canonicalize`를 우회하는 manifest 경로 전달은 이 불변을 깨뜨린다(`rust/src/module.rs:279-284`).
- [영향] alias/module 객체의 타입 이름은 이름 기준 intern이므로(`rust/src/runtime/world/caches.rs:15-39`, `rust/src/runtime/modules.rs:26`, `rust/src/runtime/modules.rs:69`, `rust/src/runtime/modules.rs:83`), 서로 다른 두 경로에 같은 alias를 주면 객체 타입 라벨이 충돌한다. manifest는 scope 내 alias 유일성을 검사해야 한다.
- [제안] manifest로 선택된 경로도 **`module::load(full_path, trace)` 진입점**을 그대로 통과시켜 canonicalize·순환 감지·class diff를 단일 소스로 유지한다(`rust/src/module.rs:68-111`, `rust/src/vm/mod.rs:1361`). resolver 앞단에서 별도 캐시를 만들지 않는다.

### 2.3 program id / JIT·PLAN 정리

- `[현행]` id는 `next_program_id()` atomic으로 발급되고(`rust/src/bytecode/mod.rs:174-179`), `load_file`가 `program.id`를 캡처해(`rust/src/module.rs:204`) `CachedModule`에 저장된다(`rust/src/module.rs:98-109`). 디렉터리 모듈은 파일 수만큼 id를 만든다(`rust/src/module.rs:127-163`, 검증 테스트 `rust/src/runtime/world/modules.rs:238-276`).
- `[현행]` unload 시 이 id로 `jit_cache::clear_program`과 `vm::clear_plan_cache`를 호출한다(`rust/src/runtime/world/modules.rs:82-90`, `rust/src/runtime/world/modules.rs:366-382`). reimport는 새 id를 받는다(`rust/src/runtime/world/modules.rs:199-236`).
- [영향] 우선순위 변경으로 같은 모듈이 **두 번 로드되면** 새 program id와 새 JIT/TIR 엔트리가 생기고, 기존 엔트리만 정리하면 새 쪽이 남는다. id를 락파일에 고정하면 reimport 계약(`rust/src/runtime/world/modules.rs:50-51`)과 충돌한다.
- [제안] 락파일에는 id를 쓰지 않는다(§1.3). 해석 결과는 항상 canonical 경로로 표현하고, program id 추적은 `CachedModule`에만 둔다(`rust/src/runtime/world/modules.rs:17-30`).

### 2.4 `.unbc` 바이트

- `[현행]` `Program.source_path`는 직렬화되는 필드다(`rust/src/bytecode/mod.rs:160-172`, `rust/src/bytecode/unbc.rs:45`). 따라서 해석 결과 경로 문자열이 바뀌면 `.unbc` 바이트도 바뀐다.
- `[현행]` roundtrip 게이트는 stdout/stderr/exit code 바이트 비교다(`AGENTS.md:253-255`). [영향] manifest가 켜진 프로그램의 `.unbc`를 게이트 입력에 넣으면 비교 기준 경로가 달라질 수 있으므로, **기본 게이트는 manifest 없는 경로로만 실행**하고 manifest 케이스는 별도 fixture로 분리한다(§5).

---

## 3. opt-in 적용 방안 — manifest 없으면 기존 동작 100% 유지

1. **활성 조건**: manifest 파일이 없으면 `Op::Use` 디스패치는 현장 코드 그대로 `module::import_file(&parts, &source_path, alias, imports, Some(context::traces(&self.ctx)), &scope)`를 호출한다(`rust/src/vm/mod.rs:1360-1362`). manifest 테이블 조회 자체를 이 분기 밖에 둔다. 이는 D-094 §1 "기본 경로는 변경 없다"와 동일한 계약이다(`docs/project/DECISIONS.md:1343-1344`).
2. **우선순위 기본값**: native registry 우선 규칙(`rust/src/vm/mod.rs:1355-1358`)과 cwd fallback 규칙(`rust/src/module.rs:231-235`)을 manifest가 덮어쓰지 않는다. `[resolve].native_first = true`가 기본이며, 덮어쓰기는 opt-in 명시 시에만 허용한다(§1.2). `io.un` 같은 로컬 파일이 bare native `io`를 가리는 일은 현행에서도 일어나지 않으며, 같은 파일은 점 경로(`use test.fixtures.io_shadow.io`)로 명시할 때만 로드된다(`rust/src/vm/mod.rs:1352-1358`, `test/fixtures/io_shadow/io.un:1`, `test/integration/modules.un:60`).
3. **샌드박스 유지**: manifest 경로라도 `world::is_allowed` 검사를 우회하지 않는다(`rust/src/runtime/modules.rs:38-43`).
4. **상태 보관 위치**: manifest 테이블은 `World`의 private 필드 후보다(`rust/src/runtime/world/mod.rs:19-56`). **World 변경은 ARC-00 사전 승인 대상**이므로 승인 게이트(§5) 통과 전 코드를 쓰지 않는다(`docs/OPENCODE_SESSION_SYSTEM.md:174-186`, 특히 `179`). `set_path`/`path`는 현행 fallback 원천으로 그대로 둔다(`rust/src/runtime/world/modules.rs:98-103`).
5. **파서 구현 방식 미정**: TOML/JSON 외부 crate 추가는 새 의존성이므로 ARC-00 승인 대상이다(`docs/OPENCODE_SESSION_SYSTEM.md:74`, `docs/OPENCODE_SESSION_SYSTEM.md:186`). 초안은 crate 선택을 확정하지 않는다.
6. **공개 CLI 옵션 없음**: phase 0에서는 새 플래그를 추가하지 않는다. 현행 dispatch/help는 고정 목록이고(`rust/src/main.rs:36-57`, `rust/src/main.rs:59-67`), 공개 CLI 옵션 변경은 승인 대상이다(`docs/OPENCODE_SESSION_SYSTEM.md:184`). opt-in은 "manifest 파일 존재"로만 표현한다.
7. **핫패스 비용**: manifest 미사용 시 `module::load` 진입점과 캐시 히트 경로는 현행과 동일한 호출 수다(`rust/src/module.rs:68-72`, `rust/src/runtime/world/modules.rs:32-37`). 캐시 object caches(`rust/src/runtime/world/caches.rs:79-145`)는 건드리지 않는다.

---

## 4. 거부된 unload 공개 ABI — 재제안 없음

- `[현행]` D-094 §5: 공개 API 노출에는 별도 승인이 필요하고, `unrt_*` C ABI로 내보내려면 **NRT-06 + CMP-05 + ARC-00 승인을 다시 받아야 한다**(`docs/project/DECISIONS.md:1354-1355`). 이 RFC는 이를 재제안하지 않는다.
- `[현행]` 허용된 범위는 opt-in **내부** API다: `module_cache_remove` / `module_cache_clear` / `release_jit`(`rust/src/runtime/world/modules.rs:38-90`), `CachedModule::program_ids`(`rust/src/runtime/world/modules.rs:25-30`), `loading_add/remove`(`rust/src/runtime/world/modules.rs:92-97`), class registry diff(`rust/src/module.rs:80-109`). 계약은 D-094 §2-3(`docs/project/DECISIONS.md:1345-1351`)과 `ARCHITECTURE.md:198-203`에 있다.
- 이 RFC가 제안하는 패키지 매니저는 **unload를 호출하지 않는다**. 캐시·JIT 정리는 기존 실행 경계(`docs/spec/ARCHITECTURE.md:204-207`)와 내부 API에 맡긴다.
- 금지 사항을 명시한다: 새 `unrt_*` / `nrt_*` 심볼 없음(`docs/OPENCODE_SESSION_SYSTEM.md:182`), `nrt_supported` allowlist 변경 없음(`docs/OPENCODE_SESSION_SYSTEM.md:183`), `Op`/bytecode ABI 변경 없음(`docs/OPENCODE_SESSION_SYSTEM.md:178`).
- 메모리 계약 불변: D-093 §2의 유계 누수와 §3의 `clear()` 후 재진입 금지가 그대로 유지된다(`docs/project/DECISIONS.md:1312-1321`, `docs/project/DECISIONS.md:1347-1348`). 향후 공개 unload가 정말 필요해지면 **별도 Work ID + 별도 RFC + 재승인**으로 다룬다 — 이 문서로 승인을 갈음하지 않는다.

---

## 5. 단계 분해 + 승인 게이트 + byte-identical 검증 계획

### 5.1 단계

| 단계 | 내용 | 주 소유(근거) | 통과 게이트 |
|---|---|---|---|
| P0 | 이 RFC 승인: 스키마, `schema_version` 정책, 공개 표면 "없음" 확정 | ARC-00 (`docs/OPENCODE_SESSION_SYSTEM.md:131`, `154`) | §4의 비노출 원칙과 §1.4의 미정 항목이 승인 기록에 남을 것 |
| P1 | manifest/lockfile 파서·스키마 모듈 신설 | FE-01 (`docs/OPENCODE_SESSION_SYSTEM.md:120` — `module.rs` 소유) | 새 모듈 등록·의존성 추가 사전 승인 (`docs/OPENCODE_SESSION_SYSTEM.md:74`, `185`, `186`) |
| P2 | `module.rs` resolver에 opt-in 분기 삽입, `World` private 테이블 | FE-01 + RT-03 (`docs/OPENCODE_SESSION_SYSTEM.md:120`, `122`) | `World` 변경 ARC-00 승인 (`docs/OPENCODE_SESSION_SYSTEM.md:179`); `main.rs`는 건드리지 않음(공동 관리, `154`) |
| P3 | lockfile 기록/조회, canonical key + 소스 해시 | FE-01 / RT-03 | program id 미기록 확인(§1.3), `is_allowed` 우회 없음(§3-3) |
| P4 | fixture + 게이트 추가/등록 | QA-09 (`docs/OPENCODE_SESSION_SYSTEM.md:128`, `630-667`) | 기존 게이트 기준치 미하락, manifest 등록은 QA-09 협의(`160`) |
| P5 | 문서 갱신(필요 시 `CLI.md` ↔ `CLI.ko.md`, README 쌍) | ARC-00 (`docs/OPENCODE_SESSION_SYSTEM.md:131`) | 한/영 쌍 동시 갱신(`AGENTS.md:242-244`) |

### 5.2 승인 게이트 체크리스트

소유권/승인 기준: `docs/OPENCODE_SESSION_SYSTEM.md:174-186`.

- 공개 CLI 명령·옵션 변경 없음 (`docs/OPENCODE_SESSION_SYSTEM.md:184`) — phase 0에서는 플래그 추가 금지(§3-6).
- `Op` / bytecode / `.unbc` 포맷 변경 없음 (`docs/OPENCODE_SESSION_SYSTEM.md:178`, `rust/src/bytecode/unbc.rs:9`).
- `World` 레이아웃 변경은 사전 승인 (`docs/OPENCODE_SESSION_SYSTEM.md:179`, `rust/src/runtime/world/mod.rs:19-56`).
- `unrt_*` / `nrt_*` ABI 및 `nrt_supported` 경계 변경 없음 (`docs/OPENCODE_SESSION_SYSTEM.md:182-183`, `docs/project/DECISIONS.md:1354-1355`).
- 새 외부 crate / toolchain / vendor / CI 변경 없음 (`docs/OPENCODE_SESSION_SYSTEM.md:186`). 필요해지면 별도 승인.
- `test/**`, 매니페스트, 게이트 스크립트 변경은 QA-09와 함께 (`docs/OPENCODE_SESSION_SYSTEM.md:128`, `133-146`).

### 5.3 byte-identical 검증 계획

1. **baseline 먼저**: 코드 변경 전 HEAD `9262c46`에서 전체 게이트를 실행해 값을 재측정하고 기록한다. 문서의 기준값은 참고용이며 확정값이 아니다(`docs/OPENCODE_SESSION_SYSTEM.md:809-821`, `883`). 문서 기준: `cargo build --release` 오류 0/경고 0(`AGENTS.md:282-283`), `cargo test --release --workspace` 435 passed, `scripts/test.ps1` Positive 51 files / 1638 passed / 0 failed / 0 crashed, Negative 51 checks, differential 102 files / 0 diffs, `.unbc` roundtrip Positive 51/51 + Negative 42 identical(9 skip), compile-check 42/0, exe-diff 78/0, edge-fuzz 7/0, JIT strict canary 5/5(`AGENTS.md:257-262`).
2. **manifest 부재 경로(필수 통과 조건)**: 모든 기존 게이트를 manifest 파일 없는 상태로 실행해 baseline과 stdout/stderr/exit code가 **바이트 단위로 동일**해야 한다. 이는 opt-in 계약(`docs/project/DECISIONS.md:1343-1344`)의 직접 검증이다. 특히 `test/fixtures/traceback_import/main.un`의 negative 항목(`test/negative/manifest.txt:56`)과 상대 import/순환/디렉터리 픽스처(`AGENTS.md:272-273`, `test/fixtures/rel_test/main.un:1-4`, `test/fixtures/circular_main.un`)가 포함돼야 한다.
3. **manifest 존재 경로(별도 fixture)**: QA-09 소유의 신규 fixture에서만 manifest를 켠다. 비교 대상은 (a) 해석 결과가 현행과 같은 경우 — manifest on/off 결과가 byte-identical, (b) 의도적으로 다른 파일을 선택하는 경우 — 새 caret 기대값을 `path|exit|substring` 형식으로 명시(`AGENTS.md:263-264`, `test/negative/manifest.txt:1-16`). 기존 fixture·manifest의 기대값을 낮추거나 삭제하지 않는다(`docs/OPENCODE_SESSION_SYSTEM.md:648-653`, `805`).
4. **캐시/program id 회귀**: 기존 Rust 테스트가 그대로 통과해야 한다 — 캐시 제거/전체 제거/reimport id 갱신(`rust/src/runtime/world/modules.rs:166-236`), 디렉터리 모듈 다중 id(`238-276`), class registry 보존과 plan cache 정리(`278-382`). manifest 경로가 canonicalize를 우회하지 않는지(`rust/src/module.rs:279-284`) 별도 단위 테스트로 확인한다.
5. **실행 경계**: `un.exe` 재빌드와 그 바이너리를 쓰는 게이트를 동시에 실행하지 않는다(`docs/OPENCODE_SESSION_SYSTEM.md:76`, `821`). playground의 World reset/JIT cache clear 계약도 유지한다(`docs/OPENCODE_SESSION_SYSTEM.md:603`).
6. **완료 판정**: 코드 작성 완료는 `review`, 전체 게이트 통과 후 통합은 `merged`로 구분해 기록한다(`docs/OPENCODE_SESSION_SYSTEM.md:797-805`). 이 작업은 문서만 산출하며 **커밋·푸시·`review` 상태 전환 없음**(`docs/OPENCODE_SESSION_SYSTEM.md:40`, `885`).

---

## 부록 — 확인하지 않은 사항

- 의존성 버전 비교 규칙, 원격 레지스트리, 공개 unload API는 이 RFC에서 결정하지 않았다. 근거가 없으므로 추측하지 않고 별도 승인 사항으로 남겼다(§1.4, §4).
- 이 문서는 코드를 변경하지 않았으므로 위 게이트를 **실행하지 않았다**. 통과 여부를 주장하지 않는다(`docs/OPENCODE_SESSION_SYSTEM.md:41`, `805`).
