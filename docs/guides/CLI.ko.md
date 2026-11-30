# CLI 설명서 (`un`)

`un`은 Un 언어의 명령행 인터페이스입니다 — Rust로 작성된 바이트코드 컴파일러 +
레지스터 기반 VM(`unvm`, 라이브러리/툴체인 이름)입니다. 이 문서는 `un` 바이너리만
다루고, 언어 자체는 `README.md`(영문) / `docs/README.ko.md`(국문), 바이트코드 포맷은
`docs/spec/BYTECODE.md`를 참고하세요.

> **명칭 이력**: CLI 바이너리는 2026-11-19에 `unvm`에서 `un`으로 개명되었습니다.
> 라이브러리 crate, WASM 플레이그라운드(`unvm-playground`), 테스트 픽스처, 그리고
> 일부 옛 문서는 여전히 `unvm` 이름을 씁니다.
>
> English version: `docs/guides/CLI.md`

## 빌드

```powershell
rustup run stable-x86_64-pc-windows-gnu cargo build --release --manifest-path rust/Cargo.toml
```

Windows(GNU 툴체인)에서는 `rust\target\release\un.exe`가 생성됩니다. `un`을
어디서든 실행하고 싶으면 이 디렉터리를 `PATH`에 추가하세요.

## 사용법

    un <command> [args]

| 명령 | 용도 |
|---|---|
| `un run <file.un>` | 스크립트를 컴파일하고 실행 |
| `un run <file.unbc>` | 미리 컴파일된 바이트코드 실행 (예: `un run hello.un.unbc`) |
| `un compile <file.un>` | 스크립트를 `<file.un>.unbc`로 컴파일 |
| `un check <file.un>` | **실험적**: 정적 타입 분석만 (compile mode) |
| `un native <file.un>` | **지원 중단 예정(D-105, 3단계 제거)**: 정적 분석 + native 실행 (compile mode). 현재는 여전히 동작하며 stderr 경고를 출력한다. 대신 `un check` + `un build` 사용 |
| `un obj <file.un|file.unbc> [-o out.obj] [--entry name]` | **실험적**: 소스/바이트코드를 재배치 가능한 오브젝트 파일(Windows/GNU는 COFF .obj)로 번역; `.unbc`는 core Int 부분집합만, 소스 경로는 Str/리스트/딕트/클래스/예외까지 네이티브 지원 |
| `un build <file.un> [-o out.exe] [--embed] [--allow-dynamic] [--opt-level N] [--parallel]` | **실험적**: 소스를 재배치 가능한 오브젝트로 컴파일해 독립 실행형으로 링크 (rustup self-contained mingw gcc 경유); `--embed`는 .unbc와 VM 런타임을 실행형에 구워 임의의 Un 프로그램을 단일 exe로; `N=0|1|2|3|s|z`는 생성 드라이버의 rustc opt-level(기본 0); `--parallel`은 plain 전용(실제 `go`/`wait` 병렬, thread-backed `flow`/`atomic`)이며 `--embed`와 함께 쓰면 exit 2 |
| `un dis <file.un>` | 라인 번호와 함께 스택 바이트코드 덤프 |
| `un dis-reg <file.un>` | 바이트코드의 register-plan 형태 덤프 |
| `un tokens <file.un>` | 토큰 스트림 출력 |
| `un ast <file.un>` | AST 출력 |
| `un desugar <file.un>` | desugar된 최적화 AST 출력 |
| `un opt <file.un>` | 옵티마이저 패스 수와 최적화된 AST 출력 |
| `un help` | 사용법 요약 |
| `un lsp` | stdin/stdout으로 언어 서버를 실행 (`un-language` VS Code 확장이 사용; 진단, 선택적 Compile Mode 진단, 호버, 정의로 이동, 계층 심볼, 참조 찾기, 이름 변경, 접기, 자동완성(멤버 추천 포함), 시그니처 도움말, 스니펫, semantic tokens) |
| `un dap` | **실험적**: stdin/stdout으로 바이트코드 전용 Debug Adapter Protocol 서버를 실행. `un run`으로 스크립트를 실행하고 `.unbc` source map으로 중단점을 검증(일시정지/스텝/스택/변수 검사 없음) |

파일 인자에 확장자가 없으면 `.un`이 자동으로 붙습니다. 경로는 현재 작업 디렉터리
기준으로 해석합니다. import되는 모듈은 importing 파일 기준 상대 경로를 먼저 찾고,
없으면 `Global.PATH` 기준으로 찾습니다. 디렉터리 모듈은 `mod.un` 또는 디렉터리
내 모든 `.un` 파일을 로드합니다.

## 종료 코드

| 코드 | 의미 |
|---|---|
| 0 | 성공 |
| 1 | 미처리 오류 (파싱/컴파일 오류, 런타임 오류, 스택 오버플로) |
| 2 | 사용법 오류 (인자 오류, 예: 파일명 누락; `--parallel`과 `--embed` 동시 사용) |

## `un run <file.un>`

파일을 파싱·최적화·컴파일하고 실행합니다. 출력은 stdout으로 나가며, 오류도
stdout으로 출력됩니다(인터프리터가 죽기 전에 flush됩니다).

    $ cat hello.un
    use io

    fn main()
        io.write("hello, un")

    main()

    $ un run hello.un
    hello, un

### 오류와 트레이스

미처리 오류는 raise 지점의 위치, 오류가 지나온 프레임들의 트레이스(선택), 메시지를
출력한 뒤 종료 코드 1로 끝납니다.

```text
fn inner()
    -> 1 / 0

fn outer()
    inner()

outer()
```

    $ un run example.un
    un: error trace
        -> <module>  <example>, line [9]
             outer()
        -> outer     <example>, line [7]
             inner()

    <example>, line [4], column [8]
        -> 1 / 0
           ^^^^^
    error: int division by zero

규칙:

- 프레임은 outermost-first로 나열되며 각 프레임 아래에 소스 라인이 표시됩니다.
  프레임의 위치 표기(`<file>, line [N]`)는 에러 캐럿 블록과 동일한 규칙을 씁니다.
  모듈 스코프는 `<module>`, 익명 `fn ... ->`는 `<lambda>`로 표시됩니다.
- 프레임이 1개뿐이면 출력하지 않습니다 — caret 블록이 이미 raise 지점을 보여주므로.
- 반복되는 프레임은 `... (repeated N more times)`로 접힙니다.
- 트레이스가 10개 프레임을 넘으면 compact 모드로 전환합니다: 라인 정보만 출력하고
  소스 라인은 생략합니다(예: 교차 재귀).
- `catch`는 트레이스를 클리어합니다 — 잡힌 오류 그 자체는 아무것도 출력하지 않습니다.
- 모듈: import된 모듈 내부에서 발생한 오류는 모듈 기준 파일/라인으로 표시되며,
  import를 유발한 `use` 라인이 프레임으로 기록됩니다.

자주 나오는 메시지들(오류 사례별 exit code/stderr 계약은 `test/negative/manifest.txt`
참고): `error: int division by zero`, `error: key '<key>' not found in dictionary`,
`circular import detected: '<path>'`, `error: maximum recursion depth exceeded`,
`error: undefined variable '<name>'`.

## `un run <file.unbc>` / `un compile`

`un compile <file.un>`은 소스 옆에 `<file.un>.unbc`를 작성합니다(전체 파일명에
`.unbc`를 덧붙이므로 `hello.un`은 `hello.un.unbc`로 컴파일되고,
`un run hello.un.unbc`로 실행합니다). 소스 자체도 임베드되어 오류 표시에 쓰입니다.
`.unbc`는 자급 바이트코드 컨테이너입니다(opcode 스트림, proto, 상수 풀, 이름 테이블,
source map, 소스 자체). 로딩 시 경계 검증을 수행 — 잘린 파일, 범위를 벗어난 span,
끝 쓰레기 바이트는 VM이 시작되기 전에 거부됩니다.

`un run file.un`과 `un run file.unbc`는 바이트 동일한 출력을 만듭니다. 이는 CI에서
검증됩니다(`scripts/unbc-roundtrip.ps1`). 바이트코드 포맷은 `docs/spec/BYTECODE.md`에
문서화되어 있으며, `Op` 값은 고정(`#[repr(u8)]`)이므로 어떤 빌드에서 만든 `.unbc`도
이후 빌드에서 계속 로드할 수 있습니다.

## 진단 명령

아래 명령들은 파이프라인(`Source -> Lexer -> Parser -> Optimizer -> Compiler -> VM`)을
들여다보는 창입니다. 전부 파일 인자 1개를 받습니다.

### `un tokens`

토큰당 한 줄씩 출력: `Type start..end<옵션 "span 텍스트">`. 출력의 빈 줄은 빈
span에 대응합니다(예: `Dedent 27..27`).

    $ un tokens add.un
    Func 0..2 "fn"
    Identifier 3..6 "add"
    LParen 6..7 "("
    Identifier 7..8 "a"
    Comma 8..9 ","
    Identifier 10..11 "b"
    RParen 11..12 ")"
    NewLine 12..13 "\n"
    Indent 13..17 "    "
    Return 17..19 "->"
    ...

### `un ast` / `un desugar` / `un opt`

AST의 들여쓴 pretty-print입니다. `un ast`는 파싱된 트리를, `un desugar`는
desugar 이후 트리를, `un opt`는 옵티마이저 패스 수와 fold된 트리를 출력합니다.
예시(`un opt add.un`):

    passes: 1
    Block 0..36
      Function 0..25
        Identifier 3..6 "add"
        Tuple 6..12
          Parameter 7..8
            Identifier 7..8 "a"
          Parameter 10..11
            Identifier 10..11 "b"
        Block 17..25
          Return 17..25
            Binary 20..25
              Identifier 20..21 "a"
              Identifier 24..25 "b"
      Call 27..36
        Identifier 27..30 "add"
        Tuple 30..36
          Integer 31..32 1
          Integer 34..35 2

(이 입력에서는 `un desugar`가 같은 트리를 출력합니다. 옵티마이저는 상수 표현식만
fold 하므로 단순한 프로그램은 영향이 없습니다.)

### `un dis`

모든 proto의 스택 바이트코드를 덤프합니다(`names`, `consts`, proto별 코드),
명령어별 라인 번호 포함:

    $ un dis add.un
    names: ["<module>", "add", "a", "b", "a", "b", "add"]
    consts: [Int(1), Int(2)]
    proto 0 name "<module>" flags 0x0000 code 11
       0 MakeFunc flags 000001 op     0 depth   1 line 1
       1 Unwrap flags 000000 op     0 depth   1 line 1
       2 Pop flags 000000 op     0 depth   0 line 1
       3 LoadName flags 000000 op     0 depth   1 line 4
       ...
    proto 1 name "add" flags 0x0001 code 7
       0 LoadName flags 000000 op     0 depth   1 line 2
       ...

### `un dis-reg`

같은 프로그램을 VM이 실제로 실행하는 register plan 형태로 변환한 것입니다
(scratch base, register 수, 명령어별 operand):

    $ un dis-reg add.un
    proto 0 name "<module>" scratch_base 0 reg_count 4 code 11
      params: []
      locals raw: [] names arena: ["add"]
       0 MakeFunc a 0 b 0 c 0 d 0 flags 000001
       ...

## 환경 변수

| 변수 | 의미 |
|---|---|
| (없음) | 기본값: 적격 Int/Float 부분집합에 임베디드 Cranelift JIT 활성화 |
| `UV_JIT=0` | 인터프리터만 사용 (`scripts/differential.ps1`이 JIT on/off를 바이트 단위로 비교할 때 사용) |
| `UV_JIT=2` | strict canary: JIT 적격 proto가 하나라도 인터프리터로 fallback 되면 프로세스가 종료 코드 2로 죽는다 (CI의 JIT 회귀 감지용) |
| `UN_PARALLEL=1` | plain `un build` 실행형이 생성 드라이버에서 `un_main` 호출 전에 설정한다. `flow`/`pool`/`atomic` 핸들을 thread-backed로 전환한다. plain build는 D-101부터 `go`/`wait`를 기본 병렬로 실행하므로 이 플래그는 `go`/`wait`에 불필요하다. `un run`/`un native`(deprecated)/`un obj`/`--embed` 경로에서는 설정되지 않으며 deferred cooperative로 동작 |
| `UV_TIR_SSA=1` | opt-in TIR 정리 pass(`rust/src/ir_opt.rs`): 도달 불가·dead-store 정리와 상수 전파. 기본 off이며 `Op`/`.unbc` 변경·성능 주장 없음 |

## 실험적 (개발 중, 변경될 수 있음)

아래는 진행 중인 compile mode에서 나온 명령들로, 완전한 타입 어노테이션이 붙은
시그니처를 요구하며 아직 안정적 CLI 계약의 일부가 아닙니다.

### `un check <file.un>`

정적 타입 분석만 수행 — 실행하지 않습니다. 타입 검사에 실패하면
`compile error:` 진단을 출력하고 종료 코드 1, 성공하면 0을 반환합니다.

    $ un check hello.un
    <hello.un>, line [1], column [8]
        fn add(a, b)
               ^
    compile error: parameter 'a' of 'add' requires a type annotation
    ...
    un: 3 compile-mode error(s)

### `un native <file.un>` — 지원 중단 예정

> **지원 중단 예정(D-105, 3단계 중 2단계).** `un native`는 현재도 동작하지만
> deprecated이며 3단계에서 제거됩니다. 정적 타입 검사는 `un check`, 네이티브 실행은
> `un build`(plain/`--embed`)를 대신 사용하세요. 호출할 때마다 **stderr**에 아래
> 한 줄 경고를 출력합니다(stdout·exit code는 변하지 않습니다):
>
> ```text
> un native is deprecated and will be removed; use 'un check' (typecheck) and 'un build' (native exe) instead
> ```

정적 분석 + native 실행 (compile mode의 `un run`에 해당). `un check`와 동일하게
어노테이션 요구사항이 적용됩니다. core에 들어가는 함수는 TIR → Cranelift 엔트리로
`jit_cache::TIR_FNS`에 등록하고 나머지는 VM에서 실행하는데, 이 TIR→VM JIT 경로도
명령과 함께 deprecated입니다.

### `un obj <file.un|file.unbc> [-o out.obj] [--entry name]`

소스 또는 바이트코드를 재배치 가능한 네이티브 오브젝트 파일(`.obj`,
Windows/GNU는 COFF)로 되돌립니다. `un compile`이 생성한 `.unbc`를 읽거나
(`core Int` 부분집합만), `.un` 소스의 경우 `parse → optimize → typeck → TIR`
파이프라인을 거쳐 core subset을 Cranelift로 기계어로 하강합니다. 소스 경로는
`if`/`while`/`for` 루프도 네이티브로 컴파일합니다. 진입 proto(기본 `main`)는
`un_main`으로 export되며 C ABI(`() -> i64`)를 따르므로 실행형으로 링크할 수
있습니다. Un의 모든 값은 i64로 하강합니다. 부분집합 밖을 쓰는 proto는
`skipped:` 경고와 함께 제외되며, 정적 스크린은 통과했지만 lowering에 실패한
proto는 trap stub으로 정의되어 링크를 유지합니다(호출 시 트랩). 마일스톤은
`docs/compile/OBJ_MILESTONES.md`를 참고하세요.

### `un build <file.un> [-o out.exe] [--embed] [--allow-dynamic] [--opt-level N] [--parallel]`

소스에서 독립 실행형 네이티브 실행형까지 한 명령으로 수행합니다. 위 과정으로
오브젝트 파일을 방출한 뒤, `un_main()`을 호출하고 i64 결과를 출력하는 작은
드라이버를 생성해 rustup의 self-contained mingw gcc로 링크합니다. **plain exe는
VM을 전혀 포함하지 않습니다**: `libnrt.a`(독립 네이티브 런타임)를 링크하며 약
5 MB입니다. Str/리스트/딕트(제네릭 elem kind 포함), 클래스(상속 포함), 예외,
기본값 인자, 클로저, 단순 사용자 모듈 import/전역, VM과 byte-identical한
traceback을 네이티브로 실행합니다. 동적 `Any`/Union, 시간 기반 `random`, 모듈
최상위 부수 효과가 있는 프로그램은 `--embed`를 쓰라는 안내와 함께 거부됩니다.

**진입점의 동작.** plain native exe는 Un `main` 함수만 실행합니다(진입 proto를 `un_main`으로 export). 모듈 최상위 문장은 실행되지 않으며, 프로세스 종료 코드는 `main()`의 반환값입니다. 진입 로직은 `fn main()` 안에 써야 합니다. 이에 반해 `un run` / `un native`(deprecated) / `--embed`는 인터프리터 의미론입니다 — 모듈 최상위 문장이 한 번 실행되고, `main()`은 파일이 직접 호출할 때만 실행됩니다.

`--embed`를 쓰면 같은 명령으로 프로그램의 `.unbc` 이미지를 드라이버에 구워
`libunvm.a`(전체 VM 런타임, 정적 링크)와 함께 링크합니다. embed 모드는
**모든 Un 프로그램**(class, collection, IO, 문자열 보간 등)에서 완전하게
동작하며, 단일 자체 완결 실행형을 만듭니다. 자세한 것은
`docs/compile/OBJ_MILESTONES.md`를 참고하세요.

**`--parallel` (plain build 전용, 유지되지만 선택 사항).** plain `un build` 실행형은
`e95c693`(D-101)부터 `go`/`wait`를 **기본적으로** 실제 워커 스레드에서 실행합니다.
플래그는 여전히 생성 드라이버에서 `UN_PARALLEL=1`을 설정하지만 이제 `flow`/`pool`/`atomic`
핸들을 `RefCell` shim 대신 thread-backed로 전환하는 데만 쓰이며 **`go`/`wait`에는
필요하지 않습니다**. `un run`, `un native`(deprecated), `un obj`, `--embed`는 deferred cooperative
의미론을 유지합니다. `--embed`와의 상호배제는 유지되어 함께 쓰면
`un build: --parallel requires a plain build; drop --embed` 메시지를 출력하고 exit 2로
끝납니다. 기존 opt-in 전용 서술은 D-099 historical 문구입니다.

**빌드 캐시.** 성공한 빌드는 `%TEMP%\un-build-cache-v1`(OS temp 디렉터리; 저장소에는
산출물을 추가하지 않음)에 캐시됩니다. 캐시 키에는 소스 바이트(인라인된 사용자 모듈 포함),
입력 경로, `embed`/`allow-dynamic`/`opt-level` 플래그와 `parallel`/`cooperative` 마커,
target triple, rustc·링커·`un.exe`·정적 런타임 라이브러리(`libnrt.a` / `libunvm.a`)의
식별자가 포함됩니다. 캐시 hit는 요청한 출력 경로로 exe를 복사하고 miss 때 캡처한
`skipped:` 경고와 rustc 진단을 재생하므로 stdout/stderr/exit code가 새 빌드와 같습니다.
`UV_BUILD_CACHE=0`(또는 `off`, `false`)로 끄고 항상 재빌드할 수 있으며, 캐시 디렉터리를
지워도 안전합니다.

**(2026-11-28, `a24d262`)** 캐시 키가 inline blob 전체의 단일 digest 대신 **사용자 모듈
조각별 digest**(identity + digest)를 기록하며 그래프를 캐시된 exe 옆에 보관합니다.
무관한 모듈을 수정해도 캐시 hit가 유지되고, 완전 증분 모듈 재컴파일은 컴파일러/링커
분리 대기로 blocked입니다.

### `un lsp`

stdin/stdout으로 최소 JSON-RPC 언어 서버(LSP)를 실행합니다. 이것이
`un-language` VS Code 확장이 `un lsp`로 실행하는 언어 서버이며, 실행이나
디버그 경로가 아닙니다. 지원 기능:

- 푸시 진단(`textDocument/publishDiagnostics`) — lexer/parser에서 가져온
  오류를 입력하는 대로 표시(파서 fail-fast, 첫 오류만)
- Compile Mode 진단(선택) — `initializationOptions: {"compileMode": true}`를
  넘기거나 `un/compileMode` 알림(`{enabled: true}`)을 보내면
  `lex → parse → optimize → typeck`를 실행해 스팬이 있는 타입 오류를 최대
  50개까지 보고합니다. VS Code 설정 `un.lsp.compileMode`가 이 동작을 켭니다.
- `textDocument/completion` — 키워드(스니펫 포함), 기본 타입/언어 상수,
  네이티브 모듈 이름, 문서 안에서 수집한 정의 이름. `.` 뒤에는
  수신자에 따른 멤버만 제안: `self.`와 클래스의 인스턴스(`p.`)에는
  그 클래스의 메서드/속성, 네이티브 모듈 이름(`io`, `math` 등)에는
  모듈의 네이티브 멤버 이름이 제안됨. 변수의 타입을 알 수 있으면(어노테이션
  `list[int]`, 리터럴 `"..."`/`[...]`/`{...}`, 생성자 `set(...)`,
  `iter.range(...)` 등) 빌트인 타입(`str`, `list`, `dict`, `set`, `iter`,
  `date`, `stopwatch`)의 메서드도 제안됨
- `textDocument/signatureHelp` — 사용자가 정의한 함수, 생성자(`Point(` →
  `__init__`), 네이티브 모듈 함수의 시그니처를 매개변수 목록과 함께
  표시. `(`와 `,`로 트리거, `,`와 `)`로 재트리거
- `textDocument/definition` — 커서 아래 식별자의 정의로 이동(함수, 확장
  함수, 클래스, enum, 변수)
- `textDocument/hover` — 커서 아래 심볼의 선언 라인 표시
- `textDocument/documentSymbol` — 계층(클래스 > 메서드/필드, enum 멤버,
  모듈 레벨 심볼) 아웃라인. 함수 안의 지역 변수는 표시하지 않음
- `textDocument/references` — 커서에서 보이는 심볼의 모든 위치를
  스코프 인식으로 반환(같은 이름의 지역 바인딩이 모듈 바인딩보다 우선,
  `self`와 `super` 제외)
- `textDocument/rename` — 커서에서 보이는 심볼의 모든 위치에 대한
  `WorkspaceEdit`를 스코프 인식으로 생성. `self`와 `super`는 이름 변경 불가,
  새 이름은 유효한 Un 식별자여야 함
- `textDocument/foldingRange` — 들여쓰기(`Indent`/`Dedent`) 기반 접기 범위
- `textDocument/semanticTokens/full` — AST 기반 의미 하이라이팅. 클래스,
  enum과 그 멤버, 함수/메서드, 파라미터, 변수, 속성(클래스 필드 및 `.` 뒤의
  멤버 접근), 네임스페이스(`use` 경로와 별칭), 타입 어노테이션을
  `namespace`/`class`/`enum`/`enumMember`/`parameter`/`variable`/`property`/
  `function`/`type` 범례로 표시. 멤버 접근이 `(` 바로 앞에 오면 호출로
  간주해 `function`으로 표시(`io.write(...)`, `list.map(...)`,
  `obj.method(...)`). 키워드와 문장부호는 TextMate 문법이 담당

Compile Mode 진단은 옵트인입니다. 컴파일 모드는 모든 함수에 타입 어노테이션을
요구하므로 인터프리터 모드 프로그램에는 노이즈가 됩니다. 참조 찾기/이름 변경은
현재 문서 안에서만 동작하며 파일 교차 참조는 해석하지 않습니다. 외부 의존성이
없습니다. 로그는 stderr로 나가고, VS Code 클라이언트는 이를
"Un Language Server" 출력 채널에 표시합니다.

### `un dap`

바이트코드 전용 Debug Adapter Protocol(DAP) 서버를 stdin/stdout으로 실행합니다
(`Content-Length` 프레이밍 JSON). **옵트인** 명령이므로 기존
`un run`/`compile`/`build` 실행 경로와 모든 검증 게이트에는 영향이 없습니다.

구현된 요청:

| 요청 | 동작 |
|---|---|
| `initialize` | `supportsConfigurationDoneRequest`를 알리고 `initialized` 이벤트 전송 |
| `launch` | `arguments.program`(.un 파일) 필요. 기존 `un run <program>` 경로를 자식 프로세스로 실행하고 stdout/stderr를 `output` 이벤트로 전달 |
| `setBreakpoints` | 소스를 인프로세스로 컴파일한 뒤 요청한 1-based 소스 줄을 `.unbc` `source_map`(줄 → 명령 스팬)으로 검증. 명령이 없는 줄은 메시지와 함께 `verified: false`로 반환하며 조용히 통과시키지 않음 |
| `configurationDone` | 승인 응답 |
| `threads` | 실행된 단일 main 스레드 보고 |
| `disconnect` | 자식이 살아있으면 종료하고 마지막 이벤트를 flush한 뒤 종료 |

자식 프로세스가 끝나면 `terminated`와 `exited` 이벤트를 보냅니다.

**2단계 지원 (거짓 성공 없음):** `stackTrace`, `scopes`, `variables`는 현재 VM 프레임·
스코프 슬롯·전역을 읽고, `continue`/`next`/`stepIn`/`stepOut`/`pause`는 bytecode PC
단위로 동작합니다(`9ff043f`, D-101). 중단점은 `.unbc` source map으로 검증되며 이제
실제로 "적중"해 실행을 멈춥니다. 이들을 모두 unsupported로 적었던 1단계 서술은
historical입니다.
**3단계 한계:** 네이티브/DWARF 심볼과 표현식 평가는 여전히 미지원이며 `evaluate`,
`setExpression`, `setExceptionBreakpoints`, `setFunctionBreakpoints`, `exceptionInfo`,
`source`, `restart`, `attach`는 `success: false`와 명시적인
`unsupported in bytecode-only DAP phase 2` 메시지로 응답합니다. 어댑터 자체 진단은
stderr로 나갑니다.

## 구현 참고

- Rust 2021, 단일 외부 의존성 트리(JIT용 Cranelift). 스크립트 실행에는 런타임
  의존성이 필요 없습니다.
- VM은 64 MiB 스택의 워커 스레드에서 실행되므로, 깊은 재귀는 프로세스 스택을
  오버플로하지 않고 `error: maximum recursion depth exceeded`로 종료됩니다.
- 저장소 루트의 `main.un`은 사용자 스크래치 파일로, 제품 진입점이 아니며 이
  문서의 CLI 동작 범위에서 제외됩니다.
