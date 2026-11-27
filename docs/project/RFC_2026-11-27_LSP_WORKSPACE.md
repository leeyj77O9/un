# RFC_2026-11-27_LSP_WORKSPACE.md — LSP 워크스페이스 전역 인덱스 / Code Action / `lsp.rs` 모듈화 RFC

> Work ID: W-2026-11-27-BIG-10 / 세션: TOOL-08 (도구·플랫폼)
> 작성일: 2026-11-27 / 상태: **제안(Proposal) — 조사·설계 문서만. 구현 없음, 커밋 없음, `review` 없음.**
>
> 이 문서는 지정 worktree(`20fb9f/big-10-lsp-index`)에 **신규 문서 1개만** 작성한 결과다.
> `rust/**`, `test/**`, `scripts/**`, `main.un`, 기존 문서는 일체 변경하지 않았다.
> 인용된 `path:line`은 2026-11-27 작업 트리(`main` @ `9262c46`)를 정적 확인한 기준이다.
>
> **범위 제외(재제안 금지)**: 저장소 외부 VS Code 확장 경로 권한 결정은 거부된 사안이므로
> 본 RFC에서 다시 제안하지 않는다. `C:/dev/un-vscode/**` 파일은 현재 구현의 근거로만 읽었고
> 변경 제안·접근 권한 요청은 하지 않는다(소유 경계 자체는 `docs/SESSION_ARCHITECTURE.md:373-374`,
> `docs/OPENCODE_SESSION_SYSTEM.md:172`에 기록된 현재 상태를 인용할 뿐이다).

---

## 0. 결론 요약

1. 현재 LSP 분석은 **문서 1개 단위**다. `analyze()`는 단일 문서를 lex/parse/walk하고(`rust/src/lsp.rs:1768-1807`), `Server`의 모든 캐시는 URI를 키로 한다(`rust/src/lsp.rs:2345-2365`). `references`/`rename`은 분석된 그 URI 안에서만 심볼을 찾는다(`rust/src/lsp.rs:4106-4180`).
2. 워크스페이스 전역 인덱스는 **기존의 `module_indexes` / `module_file_cache`를 일반화**하는 방향으로 설계한다. 새 프로토콜을 추가하지 않고 `initialize`의 workspace roots(`rust/src/lsp.rs:3626-3642`)와 `use` 해석(`rust/src/lsp.rs:2435-2452`)의 역방향 그래프를 이용한다(§1).
3. `codeActionProvider`는 **현재 advertisement에도, dispatch에도, VS Code 클라이언트에도 없다**(`rust/src/lsp.rs:3645-3695`, `rust/src/lsp.rs:4181`, `C:/dev/un-vscode/extension.js:352-598`). 새 LSP capability/요청 메서드는 서버의 공개 프로토콜 계약을 바꾸므로 **구현 착수 전 ARC-00 사전 승인 대상**이다(§2).
4. `lsp.rs`는 4,512줄 단일 파일이며(`rust/src/lsp.rs:1`, `rust/src/lsp.rs:4244-4512`의 tests 포함), 이미 내부 `mod docs`로 분리 전례가 있다(`rust/src/lsp.rs:452-567`). `lsp::run()` 진입점(`rust/src/lsp.rs:4214`, 호출부 `rust/src/main.rs:50`)을 유지하면 내부 모듈 분리는 공개 계약을 바꾸지 않는다(§3).
5. 세 Work(A 인덱스 → B code action → C 시맨틱 리팩터링)는 순차 의존이며(§4), 모두 `un lsp` 전용 경로에 머물러 **byte-identical 게이트의 비교 대상이 아니다**(`rust/src/main.rs:43-50`, §5).

---

## 1. 현재 URI 단위 분석 한계와 workspace 전역 인덱스 설계

### 1.1 현재 구조 — 근거

| 지점 | 확인 내용 |
|---|---|
| `rust/src/lsp.rs:1768-1769` | `analyze(text, name)` 주석이 "Analyzes a single Un document (lex + parse + symbol collection, no VM)"라고 명시. 입력은 텍스트+이름 하나. |
| `rust/src/lsp.rs:436-448` | `Analysis`는 `source`, `root`, `tokens`, `defs`, `uses`, `type_spans`, `namespace_spans`, `use_aliases`, `module_uses`, `var_class_hints`, `error`만 보유 — 단일 문서의 심볼 표. |
| `rust/src/lsp.rs:2345-2365` | `Server.documents`, `analyses`, `module_indexes`는 `HashMap<String, …>`로 **URI 키**; `module_file_cache`만 canonical path 키(`rust/src/lsp.rs:2183-2188`). |
| `rust/src/lsp.rs:2403-2427` | `analyze_uri()`는 `self.documents.get(uri)`만 읽고, 캐시 히트도 정확한 텍스트 비교로 판정. 다른 URI를 참조하지 않는다. |
| `rust/src/lsp.rs:2435-2452` | `resolve_document_modules()`는 **그 문서의** `analysis.module_uses`만 `workspace_roots`에 해석한다. |
| `rust/src/lsp.rs:2456-2469` | `load_module_analysis()`는 모듈 파일을 요청 시 1개씩 읽어 캐시한다. 열린 문서가 디스크 사본보다 우선한다(`2459-2461`). |
| `rust/src/lsp.rs:2471-2475` | `invalidate_module_cache()`는 전달된 URI 1개의 경로만 제거한다. |
| `rust/src/lsp.rs:3729-3762` | `didOpen`/`didChange`는 해당 URI의 캐시만 무효화하고 그 URI의 진단만 재발행한다. |
| `rust/src/lsp.rs:1809-1853` | `reference_sites()`는 인자로 받은 `Analysis` 하나의 `defs`/`uses`만 순회한다. |
| `rust/src/lsp.rs:4106-4132`, `rust/src/lsp.rs:4134-4180` | `references`는 만든 location 모두에 같은 `uri`를 넣고, `rename`의 `changes`도 `(uri, …)` 한 항목만 만든다. |
| `rust/src/lsp.rs:2649-2721` | `diagnostics_for()`도 `analyze_uri(uri)` 1개에서 진단을 만들고 `compile_mode`일 때만 `typeck::check_program`을 호출한다(`2692-2712`). |
| `rust/src/lsp.rs:3944-4000` | `definition`은 `use_segment_target`/`module_member_target`로 **예외적으로** 다른 파일을 보지만(`3958-3985`), 최종 fallback은 같은 문서의 `defs`다(`3986-3997`). 범용 워크스페이스 검색은 아니다. |

### 1.2 한계 (위 근거에서 직접 도출되는 것만)

- **L1 — 참조/리네임이 문서 경계를 넘지 못한다**: `reference_sites()`가 단일 `Analysis`만 보고(`rust/src/lsp.rs:1809-1853`), `rename` 응답이 단일 URI만 담는다(`rust/src/lsp.rs:4173-4179`).
- **L2 — 모듈 변경의 전파가 없다**: `didChange`가 자기 URI만 무효화하므로(`rust/src/lsp.rs:3758-3760`), 모듈을 `use`하는 다른 열린 문서의 캐시(`rust/src/lsp.rs:2405-2409`)는 갱신되지 않는다.
- **L3 — 역방향 의존을 알 수 없다**: `ResolvedModuleUse`는 "이 문서가 어떤 파일을 쓰는지"만 담는다(`rust/src/lsp.rs:2317-2322`, `2435-2452`). "이 파일을 누가 쓰는지"를 저장하는 구조는 없다.
- **L4 — 인덱스 재구성 비용이 URI별로 반복된다**: `initialize`가 `module_indexes`를 비우고(`rust/src/lsp.rs:3643`), 다음 요청에서 문서별로 다시 해석한다(`rust/src/lsp.rs:2411-2419`).
- **L5 — 워크스페이스 심볼 검색 capability가 없다**: advertisement 목록(`rust/src/lsp.rs:3645-3695`)에 `workspaceSymbolProvider`가 없고, dispatch에도 `workspace/*` 분기가 없다(`rust/src/lsp.rs:3601-4184`). **본 RFC는 L5를 해결 대상에 넣지 않는다** — 새 capability이므로 §2의 승인 절차를 별도로 밟아야 한다.

### 1.3 제안: `WorkspaceIndex` (아직 구현되지 않은 설계)

기존 캐시를 없애지 않고 **감싸는** 형태로 추가한다.

```text
WorkspaceIndex (Server 소유, rust/src/lsp.rs:2345-2365 확장)
├─ files: HashMap<path_key, FileEntry>        // path_key: rust/src/lsp.rs:2183-2188
│    FileEntry { text, Rc<Analysis>, resolved_uses, dirty }
│    // Analysis: rust/src/lsp.rs:436-448, resolved_uses: rust/src/lsp.rs:2317-2322
├─ importers: HashMap<path_key, HashSet<path_key>>   // L3 해소: module_files()의 역방향
│    // 정방향은 rust/src/lsp.rs:2435-2452가 이미 계산
└─ symbols: HashMap<(name, scope), Vec<(path_key, start, end)>>
     // defs/uses 수집은 rust/src/lsp.rs:1809-1853의 기준을 재사용
```

설계 원칙:

1. **프로토콜 불변**: URI 기반 `textDocument/*` 요청/응답 형태는 그대로 둔다(`rust/src/lsp.rs:3601-4184`). 인덱스는 서버 내부 파생 데이터다.
2. **열린 문서 우선 유지**: `load_module_analysis()`의 "열린 문서 > 디스크" 우선순위(`rust/src/lsp.rs:2459-2461`)를 `FileEntry` 해석에도 그대로 적용한다.
3. **해석 규칙 재사용**: 경로常态화·모듈 후보·상대 import는 기존 함수를 그대로 호출한다 — `path_key`(`2183`), `module_candidate`(`2192`), `resolve_module_root`(`2217`), `relative_base`(`2250`), `resolve_use_root`(`2268`), `module_files`(`2283`). 새 규칙을 만들지 않는다.
4. **무효화**: `didOpen`/`didChange`가 들어오면 해당 `path_key`를 dirty로 만들고, `importers` 역방향으로 도달 가능한 열린 문서의 `analyses`만 재계산 후 `publish_diagnostics()`(`rust/src/lsp.rs:2723-2733`)로 재발행한다. `initialize`의 `module_indexes.clear()`(`rust/src/lsp.rs:3643`)에 맞춰 인덱스도 clear/rebuild 한다.
5. **범위 제한**: Phase 1(§4 Work A)에서는 인덱스를 **completion/definition의 기존 cross-file 경로**(`rust/src/lsp.rs:2533-2584`, `2586-2647`)와 진단 무효화에만 연결한다. `references`/`rename`을 워크스페이스 전체로 넓히는 것은 새 동작이므로 Work C에서 별도 승인 후 다룬다.
6. **신규 모듈 등록**: `rust/src/lsp/index.rs` 같은 새 파일 추가는 "신규 모듈 등록"으로 ARC-00 승인 대상이다(`docs/OPENCODE_SESSION_SYSTEM.md:185`). 승인 전에는 `lsp.rs` 내부에 `mod index`로 먼저 두는 것도 동일 승인 대상이다.

---

## 2. `codeActionProvider` 부재 — 새 capability는 공개 인터페이스(ARC-00 승인 대상)

### 2.1 부재 근거

| 지점 | 확인 내용 |
|---|---|
| `rust/src/lsp.rs:3645-3695` | `initialize` 응답의 capabilities는 `textDocumentSync`, `completionProvider`, `signatureHelpProvider`, `definitionProvider`, `hoverProvider`, `inlayHintProvider`, `documentSymbolProvider`, `foldingRangeProvider`, `referencesProvider`, `renameProvider`, `semanticTokensProvider` 뿐. **`codeActionProvider` 없음.** |
| `rust/src/lsp.rs:3601-4184` | `handle_message`의 request 분기에 `textDocument/codeAction` 또는 `codeAction/resolve` 없음. 미지원 요청은 `-32601 method not found`로 응답한다(`rust/src/lsp.rs:4181`). |
| `C:/dev/un-vscode/extension.js:352-598` | 클라이언트가 등록하는 provider는 completion/inlay/signature/definition/hover/semanticTokens/folding/reference/rename/documentSymbol. `registerCodeActionsProvider` 없음. |
| `C:/dev/un-vscode/package.json:4` | 확장 설명도 "diagnostics, hover, go-to-definition, symbols, completion"만 나열(code action 없음). |

### 2.2 승인 근거

- `docs/OPENCODE_SESSION_SYSTEM.md:600-601`은 TOOL-08의 핵심 불변 조건으로 "**LSP의 현재 JSON 및 stdio 프로토콜 계약을 보존한다**"를 명시한다. capability advertisement와 새 request method 추가는 이 계약의 직접적인 확장이다.
- 같은 문서 `docs/OPENCODE_SESSION_SYSTEM.md:176-186`은 ARC-00 사전 승인 대상에 "공개 CLI 명령 및 옵션"(`184`), "신규 모듈 등록"(`185`), "Cargo 의존성·toolchain·vendor·linker·CI 변경"(`186`)을 포함한다. `AGENTS.md:15`도 공개 인터페이스 변경을 ARC-00 사전 승인 대상으로 규정한다. LSP capability는 `un lsp`가 외부 클라이언트에 노출하는 공개 계약이므로 동일 등급으로 취급한다.
- `docs/SESSION_ARCHITECTURE.md:386`은 TOOL-08의 통보 대상에 ARC-00을 포함하고, `docs/OPENCODE_SESSION_SYSTEM.md:154-165`는 `rust/src/main.rs`를 ARC-00 공동 관리로 둔다. 다만 `lsp::run()` 진입점(`rust/src/main.rs:50`)을 유지하면 `main.rs` 수정은 필요 없다.
- `docs/SESSION_ARCHITECTURE.md:382-385`의 TOOL-08 검증 항목(`cargo test --release --workspace`, 수동 LSP smoke, `smoke.mjs`, WASM build)에 code action 검증은 아직 없다. 추가 시 QA-09와 검증 항목을 조정해야 한다(`docs/OPENCODE_SESSION_SYSTEM.md:613`).

### 2.3 따라서

- **`codeActionProvider` advertise + `textDocument/codeAction` dispatch 추가는 승인 전 구현 금지.** 승인 요청에는 (a) 제공할 action 종류, (b) advertisement JSON, (c) 클라이언트 측 대응 범위(§0 범위 제외 준수), (d) 검증 방법을 명시한다.
- 승인 없이 가능한 Work A(§4)는 **capability를 한 글자도 바꾸지 않는다**. 승인 후에만 Work B를 연다.
- VS Code 확장 쪽 수정은 본 RFC 범위 밖이다(거부된 경로 권한 결정 재제안 금지). 서버 측 설계만 제안한다.

---

## 3. 대형 단일 파일 `lsp.rs` 분리/모듈화 전략

### 3.1 현재 상태

- `rust/src/lsp.rs`는 4,512줄이다(파일 시작 `rust/src/lsp.rs:1`, `#[cfg(test)] mod tests`가 `rust/src/lsp.rs:4244`에서 시작해 `4512`에서 끝난다).
- 이미 내부 모듈 분리 전례가 있다: `mod docs`가 `rust/src/lsp.rs:452-567`에 있고, `include_str!`로 stub 문서를 읽는다(`rust/src/lsp.rs:491-494`).
- 공개 표면은 `pub fn run() -> i32` 하나다(`rust/src/lsp.rs:4214`), 호출부는 `rust/src/main.rs:50`뿐이다. `rust/src/main.rs:1`의 `mod lsp;` 선언도 그대로 유지 가능하다.

### 3.2 제안 분리 맵 (전부 이전(extraction)만, 동작 변경 없음)

| 목표 파일 | 이전할 기존 구간 |
|---|---|
| `rust/src/lsp/json.rs` | `Json`/`JsonReader`/`parse_json`/`write_json_value`/`to_json` — `rust/src/lsp.rs:23-326` |
| `rust/src/lsp/analysis.rs` | `DefKind`/`Def`/`UseSite`/`ModuleUse`/`Analysis`(`343-448`), `Walker`(`763-1362`), `fallback_analysis`(`1465-1765`), `analyze`(`1769-1807`), `reference_sites`/`symbol_scope_at`/`resolve_semantic`(`1809-1923`) |
| `rust/src/lsp/catalog.rs` | `mod docs`(`452-567`), `NativeSig`/`NativeCatalog`/`native_catalog`(`568-612`), `builtin_catalog`(`2790-2818`), completion 상수(`3459-3503`) |
| `rust/src/lsp/positions.rs` | `utf16_len`~`word_range_at`(`1986-2093`), `document_uri`(`2752-2759`), `text_document_position`(`3452-3458`) |
| `rust/src/lsp/paths.rs` | `uri_to_path`~`member_receiver_before`(`2136-2343`) |
| `rust/src/lsp/index.rs` | §1.3의 신규 `WorkspaceIndex` (기존 코드 이전 + 신규) |
| `rust/src/lsp/server.rs` | `Server`(`2345-2365`), `impl Server`(`2374-2741`), `handle_message`(`3601-4184`), `run`(`4214-4243`) |
| `rust/src/lsp/features/*.rs` | completion(`2785-2931`), hover(`3025-3111`), signature(`3112-3271`), inlay(`3354-3451`), folding/symbol(`3516-3599`) |
| `rust/src/lsp/tests.rs` 또는 각 단위의 `#[cfg(test)]` | 기존 tests(`4244-4512`) — 이동 후에도 동일 케이스 유지 |

### 3.3 제약과 순서

1. **ARC-00 승인 선행**: 새 모듈 등록/디렉터리 배치는 `docs/OPENCODE_SESSION_SYSTEM.md:185`의 승인 대상이다. 승인 전에는 코드 이동을 시작하지 않는다.
2. **`main.rs` 무변경**: `pub fn run()` 경로(`rust/src/lsp.rs:4214` → `rust/src/main.rs:50`)를 유지한다. `main.rs`는 ARC-00 공동 관리 파일이다(`docs/OPENCODE_SESSION_SYSTEM.md:154-165`).
3. **원자적 이전**: 한 Work에서 한 파일만 옮기고 `cargo build --release`로 오류 0/새 경고 0을 확인한 뒤 다음 파일로 넘어간다(기준: `AGENTS.md:283-285` — 다만 이 문서는 빌드만 수행한 설계 문서이므로 실제 빌드 결과는 Work 실행 시 재측정한다).
4. **파일 소유권**: `rust/src/lsp.rs` 및 `rust/playground/**`는 TOOL-08 소유다(`docs/SESSION_ARCHITECTURE.md:372-374`, `docs/OPENCODE_SESSION_SYSTEM.md:127`). `docs/**`는 ARC-00 소유다(`docs/OPENCODE_SESSION_SYSTEM.md:131`) — 본 RFC의 최종 통합은 ARC-00이 수행한다.
5. **병렬 금지**: 같은 `lsp.rs`를 두 세션이 동시에 수정하지 않는다(`docs/OPENCODE_SESSION_SYSTEM.md:35-38`). Work A/B/C는 한 worktree에서 순차 실행한다.

---

## 4. 3단계 Work 분해

| 단계 | Work (ARC-00이 ID 부여) | 목적 | 허용 수정 파일 | 선행 조건 | 새 capability |
|---|---|---|---|---|---|
| A | `W-…/LSP-INDEX` | §1.3의 `WorkspaceIndex` 추가, 캐시 무효화 전파, 기존 cross-file 기능의 인덱스 기반 재구성 | `rust/src/lsp.rs`(→ 승인 후 `rust/src/lsp/**`) | ARC-00의 신규 모듈 승인(`docs/OPENCODE_SESSION_SYSTEM.md:185`) | **없음** (`rust/src/lsp.rs:3645-3695` 유지) |
| B | `W-…/LSP-CODEACTION` | `codeActionProvider` advertise + `textDocument/codeAction` dispatch | `rust/src/lsp.rs`(/`lsp/**`) | A 완료 + **ARC-00의 capability 승인(§2)** | **있음 — 승인 필수** |
| C | `W-…/LSP-REFACTOR` | 인덱스 기반 워크스페이스 전체 참조/리네임, 시맨틱 리팩터링 action | `rust/src/lsp.rs`(/`lsp/**`) | A+B 완료 + 변경되는 각 동작에 대한 별도 승인 | B에서 승인된 범위를 넘으면 추가 승인 |

### 4.1 단계별 상세

**Work A — 인덱스**
- 변경: `Server` 필드 확장(`rust/src/lsp.rs:2345-2365`), `analyze_uri`의 캐시 경로(`2403-2427`), `invalidate_module_cache`(`2471-2475`), `didOpen`/`didChange`(`3729-3762`)에 인덱스 갱신 연결.
- 보존: `load_module_analysis`의 열린 문서 우선(`2456-2461`), `initialize`의 workspace roots 처리(`3626-3642`)와 `module_indexes.clear()`(`3643`).
- 검증: `cargo build --release --manifest-path rust/Cargo.toml`(오류 0/경고 0), `cargo test --release --workspace`, 기존 LSP unit tests(`rust/src/lsp.rs:4244-4512`), 수동 LSP smoke(`docs/SESSION_ARCHITECTURE.md:384`).
- 완료 조건: capability JSON이 `rust/src/lsp.rs:3645-3695`와 **문자 단위로 동일**하고, 기존 요청 응답이 동일.

**Work B — code action**
- 변경: `initialize` capabilities에 `codeActionProvider` 추가(`rust/src/lsp.rs:3645-3695`), `handle_message`에 `textDocument/codeAction` 분기 추가(`rust/src/lsp.rs:3601-4184`의 미지원 분기 `4181` 대체). `codeAction/resolve`가 필요하면 별도 승인.
- 비범위: VS Code 확장 수정(§0, §2.3).
- 검증: A의 검증 + 새 capability/smoke 케이스. QA-09와 검증 항목 조정(`docs/OPENCODE_SESSION_SYSTEM.md:613`, `docs/SESSION_ARCHITECTURE.md:382-385`).
- 완료 조건: ARC-00 승인 기록이 남아 있고, 미승인 action 종류를 추가하지 않았음.

**Work C — 시맨틱 리팩터링**
- 변경: `reference_sites`(`rust/src/lsp.rs:1809-1853`)를 인덱스의 여러 `Analysis`에 적용, `rename` 응답의 `changes`(`rust/src/lsp.rs:4173-4179`)를 여러 URI로 확장. `resolve_receiver_class`(`rust/src/lsp.rs:2834`) 등 기존 클래스 해석을 재사용.
- 책임: 워크스페이스 전체 리네임은 기존 동작(`rust/src/lsp.rs:4134-4180`)을 바꾸므로 opt-in/별도 승인으로 제한한다. 기본 경로는 Work A 종료 시점의 동작을 유지한다.
- 검증: `cargo test --release --workspace`, LSP 수동 smoke, differential/roundtrip 등 §5 게이트 **무변경 확인**.

### 4.2 상태 관리

각 Work는 ARC-00이 Work ID를 부여하고 `.opencode/SESSION_STATUS.md`에 상태를 기록한다(`docs/OPENCODE_SESSION_SYSTEM.md:745-751`). `review`(구현 완료)와 `merged`(통합·회귀 완료)를 구분한다(`docs/OPENCODE_SESSION_SYSTEM.md:797-805`). 본 RFC 작성 세션은 산출물 1개만 만들었으므로 **어떤 Work도 시작하지 않았다**.

---

## 5. byte-identical 게이트 영향 없음 논리

1. **실행 경로가 분리되어 있다.** CLI dispatch에서 `run`/`compile`/`check`/`native`/`obj`/`build`는 각각 별도 분기고(`rust/src/main.rs:43-48`), `lsp`는 `rust/src/main.rs:50`의 별도 분기다. `lsp::run()`(`rust/src/lsp.rs:4214`)는 `un lsp`로 호출될 때만 진입한다.
2. **게이트는 `un lsp`를 호출하지 않는다.** `scripts/test.ps1`, `differential.ps1`, `unbc-roundtrip.ps1`, `compile-check.ps1`, `exe-diff.ps1`, `edge-fuzz.ps1`의 목적과 비교 대상은 `AGENTS.md:83-105`와 `AGENTS.md:256-261`에 나열돼 있고, 모두 `.un` 스크립트/`.unbc`/빌드 산출물의 stdout·stderr·exit code를 비교한다. LSP의 JSON 응답은 비교 입력에 없다.
3. **LSP는 실행 의미론을 수정하지 않는다.** `analyze()`는 lex+parse+walk만 하는 순수 로컬 연산이고(`rust/src/lsp.rs:1768-1807`), 진단의 `typeck::check_program` 호출도 `compile_mode`가 켜졌을 때 읽기 전용 검사일 뿐이다(`rust/src/lsp.rs:2692-2720`). `Op`/bytecode/`.unbc`, `Ty`/`TirTy`, `unrt_*`/`nrt_*` ABI, `nrt_supported` 경계를 건드리지 않는다(승인 대상 목록: `docs/OPENCODE_SESSION_SYSTEM.md:178-184`; AGENTS.md:15).
4. **상태가 프로세스 로컬이다.** 인덱스는 `un lsp` 프로세스의 `Server` 안에만 존재하며(`rust/src/lsp.rs:2345-2365`), 디스크에 쓰는 유일한 동작은 모듈 파일 읽기다(`rust/src/lsp.rs:2465`). `World` 초기화·JIT cache 등 실행 전역 상태를 바꾸지 않는다.
5. **따라서 기준값을 낮추지 않는다.** `AGENTS.md:258-261`의 기준(`scripts/test.ps1` Positive 51 files / 1638 passed / 0 failed, Negative 51, `cargo test --release --workspace` 435 passed, differential 102/0, roundtrip 51/51 + 42 identical, compile-check 42/0, exe-diff 78/0, edge-fuzz 7/0, strict canary 5/5)는 **변경 없이 재확인**한다. Work A/B/C 어디서도 게이트 스크립트나 manifest를 수정하지 않는다(소유: QA-09 — `docs/OPENCODE_SESSION_SYSTEM.md:128-146`).
6. **주의**: 위는 "영향이 없을 것"이라는 설계 논리이며 실제 통과 증거가 아니다. 각 Work 완료 시 §4의 검증 명령을 실행하고 결과를 기록한 뒤에만 통합 완료(`merged`)를 선언한다(`docs/OPENCODE_SESSION_SYSTEM.md:797-805`). 본 RFC 작성 단계에서는 게이트를 **실행하지 않았다**.

---

## 6. 승인 체크리스트 (구현 착수 전)

- [ ] A-1: `rust/src/lsp/index.rs`(또는 `lsp.rs` 내부 `mod index`) 신규 모듈 등록 승인 — `docs/OPENCODE_SESSION_SYSTEM.md:185`.
- [ ] B-1: `codeActionProvider` advertise 승인 — §2.2 (`docs/OPENCODE_SESSION_SYSTEM.md:600-601`, `184`).
- [ ] B-2: `textDocument/codeAction` request method 승인 — `rust/src/lsp.rs:4181`의 미지원 응답을 바꾸는 행위.
- [ ] C-1: `references`/`rename`의 워크스페이스 확장 승인 — `rust/src/lsp.rs:4106-4180`의 기존 동작 변경.
- [ ] 전 단계: QA-09에 검증 위임/통보 — `docs/SESSION_ARCHITECTURE.md:386`, `docs/OPENCODE_SESSION_SYSTEM.md:613`.

## 7. 미해결 / blocked

- 새 capability의 구체적 action 목록은 ARC-00 승인 전이므로 **미정**(추측하지 않음).
- VS Code 확장 측 provider 등록은 범위 외(§0). 클라이언트 미연결 시 서버 capability만 추가되어도 동작하지 않으므로, B 착수 전에 클라이언트侧 처리 방식을 별도 결정해야 한다 — 단, 거부된 경로 권한 결정은 재제안하지 않는다.
- 본 문서의 줄 번호는 작업 시점 스냅샷이다. Work 실행 시점에 `lsp.rs`가 이동됐다면 실제 경로로 재확인한다.

---

**보고**: 작업 결과는 "조사+설계 문서 1개 작성 / 코드·커밋 없음 / 게이트 미실행"으로 보고한다. 인터페이스 영향은 "제안 단계에서는 없음; Work B에서 ARC-00 승인 필요"다.
