# RFC: 크로스 컴파일 타깃 일반화 (조사 + 스파이크 계획)

- Work ID: `W-2026-11-27-BIG-06`
- 세션: ARC-00 + NRT-06 (조사/계획 전담)
- 상태: **조사 완료 / 스파이크 계획만**. 구현·빌드·게이트 실행 없음. `review`/`merged` 아님.
- 산출물: 본 문서 **1개 파일**. 코드, `main.un`, 커밋, 크로스 빌드, 게이트 실행은 하지 않음.
- 근거 방식: **정적 코드 독해만**. 아래 모든 주장은 `path:line`으로 확인한 사실이거나, 사실에 근거해 **미실측/확인 필요**로 명시한 제안이다. 실행으로 확인한 수치는 없다.
- 권한 근거: `docs/**`·`.github/workflows/**`·toolchain·vendor·linker·CI는 ARC-00 소유/사전 승인 대상(`docs/OPENCODE_SESSION_SYSTEM.md:131,186`), `unrt_*`/`nrt_*` C ABI 역시 사전 승인 대상(동 문서 `:182,196`). `scripts/exe-diff.ps1`은 QA-09 소유(동 문서 `:141`), `rust/src/main.rs`는 ARC-00 통합 소유(동 문서 `:154-165`).

## 0. 표기

- **확인됨**: 파일을 열어 `path:line`에서 직접 읽은 내용.
- **제안 / 미실측**: 위 확인됨 사실로부터 도출한 계획. 스파이크에서 실행·검증해야 하며, 지금은 통과로 간주하지 않는다.
- **문서 기준값**: 타 문서에 적힌 과거 측정치. 이 세션에서 재측정하지 않았다.

---

## 1. Windows/GNU 하드코딩 지점과 Linux/GNU 첫 타깃 스파이크 계획

### 1.1 확인된 하드코딩 목록

| # | 위치 (`path:line`) | 확인된 내용 | 타깃 일반화 시 영향 |
|---|---|---|---|
| H1 | `rust-toolchain.toml:1-6` | 채널 `stable-x86_64-pc-windows-gnu`, `targets = ["wasm32-unknown-unknown"]`, 주석에 "Linux/macOS builds are not supported by this toolchain" | 호스트/타깃 선택이 파일 수준에서 고정 |
| H2 | `rust/src/main.rs:556-579` | `find_gnu_toolchain()`가 `USERPROFILE`/`HOME`→`.rustup/toolchains`→`lib/rustlib/x86_64-pc-windows-gnu/bin/self-contained/x86_64-w64-mingw32-gcc.exe`(`:569,572`)와 `bin/rustc.exe`(`:573`)를 탐색 | 타깃별 rustlib triple, 링커 파일명, `.exe` 접미어가 고정 |
| H3 | `rust/src/main.rs:1101` | 빌드 캐시 키에 `"x86_64-pc-windows-gnu"` 리터럴을 `cache_push`. 키 계약은 `:1065-1067`에 "target triple 포함"으로 문서화 | triple이 리터럴이라 타깃 파라미터화 시 키 계산부 변경 필요 |
| H4 | `rust/src/main.rs:1327-1328`, `rust/src/main.rs:1686-1687` | 오류 메시지가 "stable-x86_64-pc-windows-gnu toolchain (with the self-contained mingw gcc)"를 이름으로 지정 | 진단 문자열도 타깃 의존 |
| H5 | `rust/src/main.rs:1341-1391` (embed 링크) | `--target x86_64-pc-windows-gnu`(`:1344`), `linker=<gcc>`(`:1350`), `link-arg=<libunvm.a>`(`:1352`), `-lmingw32/-lmsvcrt/-lmingwex/-lkernel32/-lgcc/-lntdll/-luserenv/-lws2_32/-ldbghelp/-lsynchronization`(`:1354-1388`) | 타깃별 링커 프로파일 필요. 라이브러리 집합이 Windows 전용 |
| H6 | `rust/src/main.rs:1697-1747` (plain 링크) | `--target` 리터럴(`:1700`), `linker=<gcc>`(`:1706`), `.obj` + `libnrt.a`(`:1708-1709`), H5와 동일 계열 Windows 라이브러리(`:1712-1744`) | H5와 별도 중복 구현. 두 곳을 함께 바꿔야 함 |
| H7 | `rust/src/main.rs:1334-1336`, `rust/src/main.rs:1691-1695` | `libunvm.a`/`libnrt.a`를 `current_exe()`와 **같은 디렉터리**에서 찾음 | `--target` 빌드 산출물은 `target/<triple>/release/`에 놓이므로 경로 해석이 달라짐(경로 자체는 미실측) |
| H8 | `rust/Cargo.toml:33-36`, `vendor/README.md:1-10` | `region`/`cranelift-jit`/`icache-coherence` 패치가 조건 없이 적용. 목적은 `windows-sys 0.52.0`의 `dlltool.exe` 요구 회피 | 패치 자체는 `cfg(windows)`로 격리되어 있음(H9). Linux 경로는 기존 backend 사용 |
| H9 | `vendor/region/src/os/windows.rs:1-29`, `vendor/region/src/os/mod.rs:1-17`, `vendor/icache-coherence/src/lib.rs:14-17`, `vendor/icache-coherence/src/win.rs:7-11`, `vendor/cranelift-jit/src/backend.rs:680-688` | kernel32 raw FFI는 `#[cfg(windows)]`/`#[cfg(target_os = "windows")]` 아래. `region`은 `#[cfg(unix)]`/`#[cfg(any(target_os="linux", target_os="android"))]` backend와 `linux.rs`/`unix.rs`를 보유 | Linux 빌드에서 이 FFI가 선택되지 않는 것은 코드상 확인. 실제 컴파일 성공 여부는 미실측 |
| H10 | `rust/nrt/src/native.rs:18-32,1005-1006,1020-1022` | `OS_NAME_WINDOWS="windows"`, `ARCH_X64="X64"`, `SEP_WINDOWS="\\"`, `PATHSEP_WINDOWS=";"`, `LINESEP_WINDOWS="\r\n"`. 소비처: `os/sys.name`은 `cfg!(windows)`가 아니면 `"unknown"`(`:1005`), `os/sys.arch`는 항상 `"X64"`(`:1006`), `sep/pathsep/linesep`는 항상 Windows 값(`:1020-1022`). 주석(`:24-27`)에 "Plain builds are shipped for x86_64-pc-windows-gnu today ... Widening platform coverage is a separate decision ... because it would change non-Windows output" | 플랫폼 값이 NRT에 상수 고정. VM 측과 불일치 시 byte 동치 게이트가 깨짐(§3.2 R3) |
| H11 | `rust/src/native/os.rs:220-236,241-243,258-266`, `rust/src/error.rs:4-9` | VM은 `arch_impl`을 `cfg!(target_arch)`로, `version_impl`을 `std::env::consts::OS`로, `sep/pathsep/linesep`를 `cfg!(target_os)`/`error::nl()`로 계산 | H10과 같은 값을 **타깃에서** 계산하므로, NRT 상수가 Windows로 남으면 출력이 달라짐 |
| H12 | `scripts/test.ps1:45`, `scripts/bench.ps1:74`, `scripts/compile-bench.ps1:21`, `scripts/unbc-roundtrip.ps1:47`, `scripts/differential.ps1:35` | `$Toolchain = "stable-x86_64-pc-windows-gnu"` / 오류 메시지에 같은 문자열 | 스크립트 소유자(QA-09/BENCH-10) 승인 후 환경변수화 필요 |
| H13 | `scripts/obj-demo.ps1:44-49` | mingw gcc 절대 경로를 하드코딩하고 `rustc` 호출에 `--target` 없음 | 링크 호출 세 번째 지점 |
| H14 | `scripts/exe-diff.ps1:21`, `scripts/exe-diff.ps1:61`, `scripts/exe-diff.ps1:103,114,125,174`, `scripts/exe-diff.ps1:122,132` | `rust\target\release\un.exe` 경로, `libnrt.a`/`libunvm.a` 진단, 산출물 `.exe` 접미어, "VM fallback ~17 MB" 기준과 10 MB 임계값 | 경로 구분자·접미어·크기 기준이 타깃/호스트 의존 |
| H15 | `.github/workflows/build.yml:16,22-27,29-37,39-47,49-63,70-86,88-123,125-128` | 단일 job `runs-on: windows-latest`, 모든 스텝 `shell: powershell`, GNU toolchain 설치(`:25-27`), WASM도 같은 Windows job 안에서 빌드(`:34-37`). `matrix` 키는 `.github/workflows/` 전역에서 미검출 | OS/셸/triple 매트릭스가 없음 |
| H16 | `.github/workflows/dispatch-playground.yml:20` | `ubuntu-latest` 사용하지만 API dispatch만 수행, 빌드 스텝 없음 | "CI에 Linux가 없다"는 근거로 오인하면 안 됨 |
| H17 | `docs/guides/COMPILED_LANGUAGE.md:261,286`, `docs/project/COMPILER_LANGUAGE_ROADMAP.md:49,62` | 크로스 컴파일은 보류 Work(`TOOL3`)로, "현재 Windows/GNU + wasm32만 확인", "Windows/GNU·wasm32 외 타깃 지원 여부 = 확인 필요" | 본 RFC가 채워야 할 문서상 공백 |
| H18 | `docs/guides/COMPILED_LANGUAGE.md:261` ↔ `rust/src/main.rs:881-909` | 문서는 근거를 `main.rs:893-895`로 가리키지만, 그 줄은 현재 `replace_alias()`의 문자열/주석 처리임 | 스파이크 착수 전 근거 링크 정정 필요(문서 드리프트, 확인됨) |

### 1.2 첫 타깃 제안: `x86_64-unknown-linux-gnu` (제안 / 미실측)

근거는 모두 위 확인 항목이다.

1. 핸들 전달이 `u64` 고정이라(`rust/nrt/src/abi.rs:3-10`, `rust/nrt/src/obj.rs:53-57`) **포인터 폭이 64비트인 타깃**이 위험 항목 하나를 줄인다. VM도 `is_64bit`를 `cfg!(target_pointer_width = "64")`로 노출한다(`rust/src/native/os.rs:241-243`). 32비트 타깃은 이번 범위 밖으로 둔다(제안).
2. `vendor/region`이 Linux/unix backend를 이미 보유하고 Windows 전용 패치가 `cfg(windows)`로 격리되어 있다(`vendor/region/src/os/mod.rs:7-17`, `vendor/region/src/os/windows.rs:1-5`, `vendor/icache-coherence/src/lib.rs:14-17`). 따라서 vendor 패치 자체가 Linux 진입을 막는다고 **단정할 수 없다** — 실제 컴파일은 미실측.
3. 이미 wasm32 빌드 스텝이 존재해 "두 번째 타깃" 경로 자체는 전례가 있다(`.github/workflows/build.yml:34-37`). 다만 wasm32와 네이티브 Linux는 별개 경로이며, wasm에서 JIT가 비활성인 문제는 이번 범위와 다르다.

### 1.3 스파이크 단계 (모두 **미실행**)

각 단계의 "확인 명령"은 스파이크에서 실행할 **제안**이며, 이 세션에서는 실행하지 않았다.

| 단계 | 목적 | 근거 | 확인 명령(미실행) | 완료 판정(제안) |
|---|---|---|---|---|
| S0 | 전제 확인: Linux GNU 호스트에 `rustc`/링커가 있는가, 타깃 std 설치가 가능한가 | H1,H2 | `rustup toolchain install stable-x86_64-unknown-linux-gnu --profile minimal`, `rustc -vV`, `cc --version` | 버전 출력 확보 후 기록. 실패 시 여기서 blocked |
| S1 | `find_gnu_toolchain()`을 `(triple) -> (rustc, linker)` 형태로 파라미터화하는 설계 확정 | H2,H4 | 코드 독해 + ARC-00 승인 요청 | main.rs 변경 승인 문서화 (구현은 P1) |
| S2 | 타깃별 정적 라이브러리 산출 위치 확인 | H7, `rust/Cargo.toml:19-22`, `rust/nrt/Cargo.toml:8-10` | `cargo build --release --target x86_64-unknown-linux-gnu -p nrt -p unvm` 후 `target/x86_64-unknown-linux-gnu/release/libnrt.a`, `libunvm.a` 존재 확인 | 두 파일 경로를 실측으로 기록 |
| S3 | Linux 링커 프로파일 도출 | H5,H6,H9 | 최소 driver를 `cc`/`rustc`로 링크해 실행; `file`, `ldd`로 산출물 확인 | 링크 성공 + 실행 가능 확인. 라이브러리 목록은 추측하지 않고 링크 오류를 보며 확정 |
| S4 | 플랫폼 값 파라미터화의 출력 영향 범위 측정 | H10,H11 | `os.name/arch/sep/pathsep/linesep/is_64bit`를 출력하는 픽스처를 VM과 plain exe 양쪽에서 실행 | 둘의 stdout이 byte 동일한지 실측. 다르면 ABI/출력 변경 승인 게이트로 상정 |
| S5 | 게이트 재정의 초안 확정 | H14, `scripts/exe-diff.ps1:74-98,100-147` | Linux 빌드에서 `un run` vs 빌드 산출물 byte 비교를 수동 수행 | 비교 결과를 근거로 §3.3 형태 확정. 자동화는 P5 |

---

## 2. `libnrt.a` / `libunvm.a` 타깃별 재생성 전략과 링커 호출 변경 범위

### 2.1 현재 산출·소비 경로 (확인됨)

| 항목 | 위치 (`path:line`) | 내용 |
|---|---|---|
| `libunvm.a` 산출 선언 | `rust/Cargo.toml:6-12` | `crate-type = ["rlib", "staticlib"]`, 주석에 "`un build --embed`가 전체 VM을 번들" |
| `libnrt.a` 산출 선언 | `rust/nrt/Cargo.toml:6-10` | `crate-type = ["staticlib"]`, VM 비의존 |
| 동시 빌드 보장 | `rust/Cargo.toml:18-22` | workspace `default-members = [".", "nrt"]`, 주석에 release 빌드가 `libnrt.a`도 만들어야 함을 명시 |
| CI 산출 | `.github/workflows/build.yml:29-32` | `cargo build --release` (호스트 타깃, `--target` 없음) → `target/release/` |
| 소비 1: 캐시 신원 | `rust/src/main.rs:1050-1062` | `current.with_file_name(if embed {"libunvm.a"} else {"libnrt.a"})`의 해시 + `tool_identity(&rustc, "-vV")`, `tool_identity(&gcc, "--version")`를 키에 포함 |
| 소비 2: embed 링크 | `rust/src/main.rs:1333-1340` | `libunvm.a` 없으면 exit 1 |
| 소비 3: plain 링크 | `rust/src/main.rs:1690-1695` | `libnrt.a` 없으면 exit 1, `println!("un build: no-VM native runtime (no libunvm.a)")`는 `:1696` |
| 소비 4: CI/게이트 진단 | `.github/workflows/build.yml:61`, `scripts/exe-diff.ps1:61,122,132` | 두 라이브러리 존재 여부를 오류 메시지/크기 기준에 사용 |

### 2.2 재생성 전략 (제안 / 미실측)

1. 두 정적 라이브러리를 **triple별 산출물**로 취급한다. `un build`는 `current_exe()` 옆이 아니라 `target/<triple>/release/`(cross) 또는 `target/release/`(host)에서 해석한다. 경로 자체는 S2에서 실측 확정(§1.3).
2. `build_toolchain_identity()`(`rust/src/main.rs:1050-1062`)는 **해당 triple의** 라이브러리 해시와 **해당 triple의** rustc/링커 버전을 써야 한다. 현재는 `find_gnu_toolchain()`이 단일 쌍을 반환하므로(H2) 이 함수가 triple 인자를 받도록 바꾸는 것이 선행이다.
3. `crate-type`과 라이브러리 이름(`rust/Cargo.toml:12`, `rust/nrt/Cargo.toml:10`)은 변경하지 않는다. 이는 공개 ABI 표면이며 승인 대상이다(`docs/OPENCODE_SESSION_SYSTEM.md:182-186`).
4. `rust/src/main.rs:1696`의 no-VM 마커 문자열은 **byte 단위로 유지**한다. `scripts/exe-diff.ps1:129`가 정확히 이 문자열을 검사한다.
5. 캐시 키의 triple 리터럴(`rust/src/main.rs:1101`)을 변수로 바꾸되, **triple을 키에서 제거하지 않는다**. 현재 키 정의가 triple 포함을 보장하고 있고(`:1065-1067`) 캐시 항목은 키로 파일명을 만드므로(`:1106-1108`) 타깃 간 충돌은 키에 triple을 남겨야 방지된다(추론, 미실측).

### 2.3 링커 호출 변경 범위

| 호출부 (`path:line`) | 현재 고정 요소 | 변경 범위 (제안) | 소유/승인 |
|---|---|---|---|
| `rust/src/main.rs:1341-1391` | `--target`(`:1344`), `linker=gcc`(`:1350`), `link-arg=<libunvm.a>`(`:1352`), Windows/GNU 라이브러리 나열(`:1354-1388`) | triple → `(rustc, linker, libs, staticlib_path)` 프로파일로 치환. 라이브러리 목록은 Linux에서 재도출 | ARC-00 (`docs/OPENCODE_SESSION_SYSTEM.md:154,165`) |
| `rust/src/main.rs:1697-1747` | `--target`(`:1700`), `linker=gcc`(`:1706`), `.obj`(`:1708`), `libnrt.a`(`:1709`), Windows 라이브러리(`:1712-1744`) | 위와 동일. **현재 두 구현이 중복**되므로 공통 프로파일 헬퍼로 합치는 것이 범위 최소화에 유리(제안) | ARC-00 |
| `rust/src/main.rs:556-579` | rustlib triple·gcc 파일명·`rustc.exe` | triple 인자화. Linux에서는 `bin/rustc`(`.exe` 없음)와 시스템 링커 경로를 반환하도록 확장 | ARC-00 + NRT-06 입력 |
| `rust/src/main.rs:1050-1062,1083-1103` | lib 옆 배치 가정 + triple 리터럴(`:1101`) | per-triple lib 경로/해시, per-triple linker identity, triple 변수 | ARC-00 |
| `scripts/obj-demo.ps1:44-49` | mingw gcc 절대경로, `--target` 없음 | 타깃 인자화 | QA-09 (`docs/OPENCODE_SESSION_SYSTEM.md:143`) |
| `scripts/test.ps1:45`, `scripts/bench.ps1:74`, `scripts/compile-bench.ps1:21`, `scripts/unbc-roundtrip.ps1:47`, `scripts/differential.ps1:35` | `$Toolchain` 문자열 | 환경변수/매트릭스 값 주입 | QA-09 / BENCH-10 (동 문서 `:137-146`) |
| `.github/workflows/build.yml:22-37` | toolchain install + WASM 빌드 | 매트릭스 triple에 따라 install/target add 분기 | ARC-00 (동 문서 `:131,186`) |

---

## 3. `unrt_*` C ABI / 핸들 표현의 타깃 의존 위험과 `exe-diff` 게이트 재정의

### 3.1 ABI·핸들 근거 (확인됨)

| 주제 | 위치 (`path:line`) | 내용 |
|---|---|---|
| 호출 규약 전제 | `rust/nrt/src/abi.rs:3-10` | Cranelift는 Float을 XMM(`f64`), Int/Bool/핸들을 GPR로 보낸다. 모든 non-Float를 `u64`로 전달하는 이유는 "object handles are pointer-sized" |
| 시그니처 복원 | `rust/nrt/src/abi.rs:40-81,117-129` | `transmute::<usize, extern "C" fn(...)>`로 실제 C 시그니처를 재구성. Float 마스크로 `f64`/`u64` 분기, 반환도 `f64` 또는 `u64` |
| 값 레이아웃 | `rust/nrt/src/obj.rs:7-16` | `NObj`는 `#[repr(C)]`에 `tag/a/b: i64` — 필드 폭은 고정 |
| 핸들 표현 | `rust/nrt/src/obj.rs:53-57` | `Box::into_raw(...) as u64` / `p as *const NObj` — 포인터↔`u64` 왕복 |
| VM 측 오류 핸들 | `rust/src/unrt.rs:14-15,17-19,21-27,41-48` | `AtomicPtr<u8>`에 `err as *mut u8` 저장, `as u64`로 반환 — 같은 포인터↔`u64` 패턴 |
| 플랫폼 상수 | `rust/nrt/src/native.rs:18-32,1005-1006,1020-1022` | OS/arch/구분자/개행이 Windows 값으로 고정되어 소비됨. 버전 문자열은 `CARGO_PKG_VERSION` 사용(`:22`) |
| VM 측 플랫폼 값 | `rust/src/native/os.rs:220-236,241-243,258-266`, `rust/src/error.rs:4-9` | `cfg!(target_arch)`, `std::env::consts::OS`, `cfg!(target_os)`, `error::nl()`로 타깃에서 계산 |

### 3.2 위험 항목

| ID | 위험 | 근거 | 상태 |
|---|---|---|---|
| R1 | 복원된 `extern "C"` 시그니처(`abi.rs:43`)와 Cranelift가 emit하는 타깃 호출 규약이 일치하는지. Windows x64 환경에서만 지금까지 동작했고, 타깃 전환 시 재검증 필요 | `rust/nrt/src/abi.rs:3-10,43,117-129` | **미실측**. S3/S4에서 확인 |
| R2 | 핸들을 `u64`로 운반하는 전제는 64비트 포인터를 가정한다. 32비트 타깃에서는 폭 불일치 가능. §1.2의 x86_64 우선 선택은 이 항목을 회피하기 위한 제안 | `rust/nrt/src/abi.rs:10`, `rust/nrt/src/obj.rs:53-57`, `rust/src/unrt.rs:25,44`, `rust/src/native/os.rs:241-243` | 코드 사실 + 추론. 32비트는 범위 밖 |
| R3 | NRT는 `os/sys.name`에 `"unknown"`(비 Windows), `os/sys.arch`에 항상 `"X64"`, `sep/pathsep/linesep`에 항상 Windows 값을 반환(`native.rs:1005-1006,1020-1022`)하는 반면, VM은 `cfg!(target_arch)`/`std::env::consts::OS`/`cfg!(target_os)`/`error::nl()`로 타깃에서 계산(`os.rs:221-236,258-266`, `error.rs:4-9`). 따라서 Linux 타깃에서 두 출력이 다름. 소스 주석도 "widening ... would change non-Windows output"라고 명시(`native.rs:26-27`) | 위 두 행 | **코드상 불일치 확인(실행은 미실측)**. 출력 변경이므로 승인 게이트 A1 대상 |
| R4 | vendor kernel32 FFI가 `cfg(windows)`로 격리되어 Linux 경로는 기존 unix/linux backend를 쓰지만, 다른 Windows 전용 심볼이 남아있는지는 컴파일 전 확인 불가 | `vendor/region/src/os/mod.rs:1-17`, `vendor/region/src/os/windows.rs:1-5`, `vendor/icache-coherence/src/lib.rs:14-17`, `vendor/cranelift-jit/src/backend.rs:680-688` | 격리 구조는 확인, 빌드 성공은 미실측 |
| R5 | traceback/stderr의 개행 및 프레임 텍스트가 `error::nl()`(`:4-9`) 경유로 타깃 의존. NRT 측 traceback 생성 경로까지 동치인지는 게이트로만 확인 가능 | `rust/src/error.rs:4-9`, `scripts/exe-diff.ps1:85-97` | 미실측 |

### 3.3 `exe-diff` 게이트 재정의 (제안 / 미실측)

현재 게이트의 확인된 계약:

- `un run`과 빌드 산출물의 **stdout/stderr/exit byte 동치**를 검사(`scripts/exe-diff.ps1:66-69,74-98`).
- 산출물을 **같은 호스트에서 직접 실행**한다(`scripts/exe-diff.ps1:83-84`). 즉 교차 OS 산출물은 이 방식으로 실행 불가.
- Part A `--embed`, Part B plain, Part C no-VM 마커 + 10 MB 크기(`scripts/exe-diff.ps1:100-147`), Part D 거부 진단(`:149-188`).
- 기준값은 문서상 **78/0**(`docs/guides/COMPILED_LANGUAGE.md:288`)이며, 이 세션에서는 재측정하지 않았다.

재정의 제안:

1. **파라미터화**: `-Target <triple>`을 받아 `un.exe` 경로(`scripts/exe-diff.ps1:21`), 산출물 접미어(`:103,114,125,174`), 라이브러리 진단 문자열(`:61`)을 유도. 경로 구분자도 함께 일반화.
2. **두 모드 분리**:
   - *same-host 모드*: `un run`과 빌드 산출물이 모두 해당 타깃 호스트에서 실행 가능한 경우. byte 동치 판정은 현행 유지(`:85-97`).
   - *cross-golden 모드*: 산출물을 호스트에서 실행할 수 없는 경우. 호스트에서 캡처한 golden stdout/stderr/exit를 기준으로 비교한다. 직접 실행 전제(`:84`) 때문에 필요해지는 모드이며, **golden 생성·검증 절차는 미실측/미정의**.
3. **플랫폼 값 픽스처**: `os.name/arch/sep/pathsep/linesep/is_64bit`를 출력하는 `.un` 픽스처를 추가해 R3를 게이트로 고정. 픽스처/매니페스트는 QA-09 소유(`docs/OPENCODE_SESSION_SYSTEM.md:128,160`).
4. **기준 재설정**: 10 MB 임계값(`scripts/exe-diff.ps1:132`)과 "~17 MB VM fallback" 주석(`:122`)은 Windows 실측 기준이다. 타깃별 기준은 실측 후 재설정하며, 임계값을 낮춰 통과시키는 방식은 금지(동 문서 `:648`).
5. **마커 유지**: no-VM 마커 검사(`scripts/exe-diff.ps1:129`)는 `rust/src/main.rs:1696`과 쌍이므로 문자열을 바꾸지 않는다(§2.2-4).

---

## 4. CI 매트릭스 / 캐시 키 triple 일반화 제안

### 4.1 현재 상태 (확인됨)

- 단일 job, `runs-on: windows-latest`(`.github/workflows/build.yml:16`), `strategy.matrix` 없음(`.github/workflows/`에서 `matrix` 미검출).
- 모든 스텝이 `shell: powershell`(`.github/workflows/build.yml:23,30,35,40,45,50,55,66,71,79,84,89,98,108,126`).
- toolchain 설치/기본 설정/타깃 추가가 Windows GNU로 고정(`:25-27`), 빌드·테스트 명령도 `rustup run stable-x86_64-pc-windows-gnu`(`:32,37,47`).
- WASM은 별도 runner가 아니라 같은 Windows job 안의 별도 `--target` 스텝(`:34-37`).
- `actions/cache` 스텝은 `build.yml`에서 미검출. **CI 캐시 키는 현재 존재하지 않는다.**
- 존재하는 캐시는 `un build` 내부 캐시다: OS temp 아래 `un-build-cache-v1`(`rust/src/main.rs:1017-1019`), 키에 triple 리터럴(`:1101`)과 rustc/gcc/un/lib 신원(`:1050-1062`) 포함.
- `dispatch-playground.yml:20`의 `ubuntu-latest`는 API dispatch 전용이며 빌드와 무관(§1.1 H16).

### 4.2 제안 (미실측)

| 항목 | 제안 | 근거 |
|---|---|---|
| 매트릭스 | `strategy.matrix.include`에 `{os, triple, shell, toolchain}` 항목을 두고, 기존 Windows 항목은 현재 값(`windows-latest`, powershell, `stable-x86_64-pc-windows-gnu`, `build.yml:16,25-27`)을 그대로 유지. Linux 항목을 추가 | H15 |
| 스크립트 | `$Toolchain` 하드코딩(H12)을 매트릭스/환경변수로 주입. 셸 분기는 스텝 단위로 처리 | H12, `docs/OPENCODE_SESSION_SYSTEM.md:137-146` |
| CI 캐시 키(신규 도입 시) | `${{ matrix.triple }}` + `rust-toolchain.toml` 해시 + per-triple `libnrt.a`/`libunvm.a` 해시를 포함. 신원 계산의 선례는 `rust/src/main.rs:1050-1062` | H3, §2.2-2 |
| 로컬 캐시 키 | `rust/src/main.rs:1101`의 리터럴을 matrix/빌드 triple 변수로 대체하되 triple을 키에서 제거하지 않음 | §2.2-5 |
| WASM | 현행 Windows job 내 스텝(`.github/workflows/build.yml:34-37`)을 유지할지 별도 matrix 항목으로 분리할지는 **미확정**. 분리 시 JIT 비활성 전제를 재검토해야 함 | H15, §1.2-3 |

### 4.3 승인/통보 대상

- `.github/workflows/**`, toolchain, Cargo/vendor/linker/CI: **ARC-00 사전 승인**(`docs/OPENCODE_SESSION_SYSTEM.md:131,186`).
- 테스트 게이트 스크립트: QA-09 소유(동 문서 `:141`), 벤치 스크립트는 BENCH-10 소유(동 문서 `:144-146`). NRT-06은 직접 수정하지 않고 변경 요청을 한다(동 문서 `:165,541`).
- `unrt_*`/`nrt_*` ABI 변경은 CMP-05 공동 설계 + ARC-00 승인(동 문서 `:182,196,541`).

---

## 5. 승인 게이트와 단계 분해

### 5.1 승인 게이트

| 게이트 | 결정 내용 | 근거 | 현재 상태 |
|---|---|---|---|
| A0 | 본 RFC 승인, `x86_64-unknown-linux-gnu`를 첫 타깃으로 확정 | `docs/guides/COMPILED_LANGUAGE.md:286`(확인 필요 항목), §1.2 | 미승인 |
| A1 | `unrt_*`/`nrt_*` ABI 및 플랫폼 출력 값 변경 승인. R2/R3가 여기 걸림 | `docs/OPENCODE_SESSION_SYSTEM.md:182,196`, `rust/nrt/src/native.rs:26-27` | 미승인 |
| A2 | toolchain/linker/vendor/CI 변경 승인 | 동 문서 `:186`, `rust-toolchain.toml:1-6`, `rust/Cargo.toml:33-36` | 미승인 |
| A3 | `exe-diff` 게이트 정의 변경 승인(under QA-09) | 동 문서 `:141,648`, `scripts/exe-diff.ps1:100-147` | 미승인 |
| A4 | 통합·완료 선언(ARC-00). 게이트 미실측 항목은 `blocked`/`partial`로 유지 | 동 문서 `:797-805` | 미승인 |

### 5.2 단계 분해 (모두 `planned`, 착수 전)

| 단계 | 담당 | 선행 | 허용 파일(제안) | 완료 조건 | 게이트 |
|---|---|---|---|---|---|
| P0 | ARC-00 | — | 본 RFC | A0 승인 기록, Work 쪼개기 확정 | A0 |
| P1 | ARC-00 (NRT-06 입력) | P0 | `rust/src/main.rs` (공동 관리, `:154`) | triple 인자화 설계가 반영되고 host 경로의 출력이 현행과 byte 동일 | A2 |
| P2 | NRT-06 + CMP-05 | P0 | `rust/nrt/**`, `rust/src/unrt.rs`, `rust/src/tir.rs`(필요 시) | R1/R2/R3에 대한 실측 결과 문서화. ABI 변경이 필요하면 제안만 하고 승인 대기 | A1 |
| P3 | ARC-00 | P1, S2 | `rust/src/main.rs`, `scripts/obj-demo.ps1`(QA-09 요청) | per-triple staticlib 경로 + 링커 프로파일 적용, Windows 경로 회귀 없음 | A2 |
| P4 | NRT-06 + NAT-07 | P2 실측 | `rust/nrt/src/native.rs` 등 플랫폼 값 산출부 | VM과 plain exe의 플랫폼 출력 byte 동치. 변경 사실 기록 | A1 |
| P5 | QA-09 | P3, P4 | `scripts/exe-diff.ps1`, `test/**` | §3.3 두 모드 동작, 기존 78/0 기준을 재측정으로 대체 | A3 |
| P6 | ARC-00 | P5 | `.github/workflows/**`, `rust-toolchain.toml`, 스크립트(소유자 승인 후) | 매트릭스/캐시 키에 triple 반영, Windows job 회귀 없음 | A2 |
| P7 | ARC-00 | P1–P6 | 문서 일괄 | 전체 게이트 재측정 + 문서 기준값 갱신. 미실측 항목 명시 | A4 |

의존성 근거: ABI/출력 값(P2,P4)이 게이트 정의(P5)보다 선행해야 하고, 게이트 정의는 CI 매트릭스(P6)보다 선행해야 한다(`docs/OPENCODE_SESSION_SYSTEM.md:782-821`). `rust/src/main.rs`가 여러 단계에서 반복 등장하므로 병렬 수정하지 않는다(동 문서 `:743,828`).

### 5.3 이 세션에서 하지 않은 것 (명시)

- 크로스 빌드/타깃 설치/게이트 실행 **없음** — §1.3의 명령은 전부 미실행.
- 제품 코드, 스크립트, CI, `main.un`, `docs/audit/evidence/**` 수정 **없음**.
- 커밋/푸시 **없음**.
- 상태를 `review` 또는 `merged`로 표시하지 않음. 산출물은 조사/계획 문서 1개뿐이다.

---

## 부록 A. 주요 근거 색인

| 주제 | `path:line` |
|---|---|
| GNU toolchain 탐색 / 링크 / 캐시 키 | `rust/src/main.rs:556-579,1000-1108,1327-1391,1686-1747` |
| 정적 라이브러리 선언과 workspace | `rust/Cargo.toml:6-12,18-22,33-36`, `rust/nrt/Cargo.toml:6-10` |
| toolchain 고정 | `rust-toolchain.toml:1-6`, `.github/workflows/build.yml:22-37` |
| vendor raw kernel32 격리 | `vendor/README.md:1-10`, `vendor/region/src/os/mod.rs:1-17`, `vendor/region/src/os/windows.rs:1-29`, `vendor/icache-coherence/src/lib.rs:14-17`, `vendor/icache-coherence/src/win.rs:7-11`, `vendor/cranelift-jit/src/backend.rs:680-688` |
| ABI/핸들/플랫폼 값 | `rust/nrt/src/abi.rs:3-10,40-81,117-129`, `rust/nrt/src/obj.rs:7-16,53-67`, `rust/src/unrt.rs:14-48`, `rust/nrt/src/native.rs:18-32,1005-1006,1020-1022`, `rust/src/native/os.rs:220-266`, `rust/src/error.rs:4-9` |
| 게이트 | `scripts/exe-diff.ps1:21,61,66-98,100-188`, `.github/workflows/build.yml:54-63`, `docs/guides/COMPILED_LANGUAGE.md:288` |
| 보류 상태 / 문서 드리프트 | `docs/guides/COMPILED_LANGUAGE.md:253-266,280-288`, `docs/project/COMPILER_LANGUAGE_ROADMAP.md:17-20,49,62`, `rust/src/main.rs:881-909` |
| 운영 규칙 | `docs/OPENCODE_SESSION_SYSTEM.md:131,137-146,154-165,182-186,196,743,797-805,828` |
