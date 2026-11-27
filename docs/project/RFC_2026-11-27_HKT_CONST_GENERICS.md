# RFC 2026-11-27 — HKT / const generic 도입 설계 조사

| 항목 | 값 |
|---|---|
| Work ID | `W-2026-11-27-BIG-09` |
| 작성 세션 | CMP-05 (Compile Mode) |
| 상태 | 조사 + 설계 제안 (구현 없음, `review`/`merged` 아님, 커밋 없음) |
| 산출물 | 이 문서 **한 파일** (`docs/project/RFC_2026-11-27_HKT_CONST_GENERICS.md`) |
| 근거 규칙 | 추측 금지. 모든 판단에 `path:line` 근거를 붙인다. 확인되지 않은 것은 "확인 필요"로 표시한다. |

> **(2026-11-27 각주 — 양쪽 435 정렬)** 이 RFC가 인용하는 현재 기준 문서와
> `docs/project/DECISIONS.md` D-100 검증 항목의 `cargo test --release --workspace`
> 수치를 **435 passed**(HEAD `3c80a18`)로 정렬했다. 아래 본문(예: ROADMAP `:43`의 430
> 인용)은 작성 시점 historical 스냅샷으로 보존하며, "승인 전까지 구현 지시 아님"
> 계약도 그대로다. 이 RFC 자체는 미승인이다.

## 0. 범위와 소유권

- 작업 지시상 작업 디렉터리는 `C:\Users\User\.local\share\opencode\worktree\big-09-hkt`였으나 해당 경로는 존재하지 않아(`Test-Path` = `False`), 실제 조사는 현 세션의 작업 디렉터리 `C:\dev\un`에서 수행했다.
- `docs/**`의 주 소유자는 ARC-00이다 (`docs/OPENCODE_SESSION_SYSTEM.md:131`). 이 문서는 CMP-05가 ARC-00에 제출하는 **설계 제안**이며, 승인 전까지 구현 지시나 인터페이스 합의로 쓰지 않는다. 승인 대상 목록은 `docs/OPENCODE_SESSION_SYSTEM.md:176-186`, 통보 매트릭스는 `:190-200`에 있다.
- 코드 수정, 테스트 실행 결과 확정, `main.un` 접근, 커밋은 이 작업 범위에 포함되지 않는다 (`docs/OPENCODE_SESSION_SYSTEM.md:167-172`, `AGENTS.md:12`, `AGENTS.md:298-299`).
- 제네릭 제약의 **전용 결정 기록은 `DECISIONS.md`에서 확인되지 않았다**. `[T:`, `numeric`, `type parameter` 등의 항목이 없고, 가장 가까운 서술은 타입 별칭 union 예시 `Id = int | float`(`DECISIONS.md:1435`)와 타입 이름 패턴 결정(`DECISIONS.md:1426-1445`)이다. 실제 제약 구현 근거는 `docs/compile/COMPILE_PROGRESS.md:48-57`, `AGENTS.md:218`, `docs/SESSION_ARCHITECTURE.md:51,57-58`에 있으므로 이 문서는 그쪽을 기준으로 삼는다.
- HKT/const generic은 현재 보류 항목이다 (`docs/project/COMPILER_LANGUAGE_ROADMAP.md:48`, `:62`; `docs/SESSION_ARCHITECTURE.md:58` "HKT / 명시적 variance | 미구현 | 코드에 대응 타입·문법 없음").

---

## 1. 현재 구조: `Ty::Generic` + 문자열 제약, kind 표현 부재

### 1.1 타입 표현은 "proper type 한 종(sort)"만 갖는다

`Ty`는 16개 variant를 가지며(`rust/src/typeck.rs:22-49`), 타입 파라미터는 `Generic { id: u32, name: Rc<str> }` 하나다 (`rust/src/typeck.rs:38-40`). `id`는 선언마다 유일하고(`:38-39`), `name`은 표시용으로만 쓰인다(`rust/src/typeck.rs:113`).

- variant에는 **kind 필드가 없다**. 즉 `* -> *` 생성자와 `*` proper type을 구분하는 필드, 혹은 nat/const 값을 담는 필드가 존재하지 않는다 (`rust/src/typeck.rs:38-40`).
- `Const`는 타입 검사기가 `AST`에서 가져오지만(`rust/src/typeck.rs:1`), 타입 파라미터 노드에서 읽는 값은 `Const::Str` 뿐이다(`rust/src/typeck.rs:1212-1215`, `:2192-2195`). `Const::Int`를 타입 인자로 읽는 경로는 조사한 두 등록 지점(`rust/src/typeck.rs:1206-1221`, `:2187-2199`)에 없다.
- 명시적 타입 인자도 `parse_annotation_node`가 반환하는 `Ty`만 받는다(`rust/src/typeck.rs:4863-4872`). `identity[int](42)`에서 `int`는 적합한 타입이지 const가 아니다.

### 1.2 제약은 `HashMap<u32, String>`이다

`CheckedProgram`은 제약을 문자열로 들고 있다.

```rust
// rust/src/typeck.rs:184-189
pub fn_generics: HashMap<String, Vec<(String, u32)>>,
pub generic_bounds: HashMap<u32, String>,
```

- 등록: 제약 문자열은 `Const::Str(bound)`를 그대로 복사하며, 파라미터 이름과 다를 때만 저장한다(`rust/src/typeck.rs:1206-1221`, `:2187-2199`). 클래스 제네릭도 `collect_class`가 같은 함수를 호출한다(`rust/src/typeck.rs:1271-1277`). enum 제네릭도 동일 경로다(`rust/src/typeck.rs:1233-1238`).
- 분해: `bound_union_atoms`가 최상위 `|`만 쪼개고, 대괄호/괄호 깊이만 추적해 중첩을 센다(`rust/src/typeck.rs:5467-5489`). 구조화된 AST/`Ty`가 아니라 **문자열 분할**이다.
- 판정: `bound_ok`가 리터럴 원자 `"int"`, `"float"`, `"bool"`, `"str"`, `"list"`, `"dict"`를 문자열 비교하고, 그 외는 클래스 이름으로 취급해 `is_subclass_with`를 호출한다(`rust/src/typeck.rs:5491-5515`). 특히 `"list"`/`"dict"`는 element 개수나 정렬 정보 없는 **이름만 있는 토큰**이다(`:5508-5509`).
- 연산자 게이트도 문자열 원자에서 유도된다: `generic_bound_atoms`(`:5086-5097`), `generic_numeric_bound`(`:5099-5103`), `generic_int_bound`(`:5105-5110`), `bitwise_int_ok`(`:5112-5118`), `arithmetic_numeric_ok`(`:5120-5128`). 제약 없는 `T + T`를 막는 규칙도 `AGENTS.md:218`에 문서화돼 있다.
- 호출부 검증은 `generic_bounds.get(id)` + `bound_ok` 조합이다(`rust/src/typeck.rs:5049-5060`). 추론이 충돌하면 `any`로 widen된다(`rust/src/typeck.rs:5517-5529`, `docs/compile/COMPILE_PROGRESS.md:64-65`).

### 1.3 인스턴스 키도 타입 인자 `Vec<Ty>` 한 차원이다

```rust
// rust/src/typeck.rs:170-175
pub struct CallInstance {
    pub callee: String,
    pub type_args: Vec<Ty>,
}
```

`record_call_instance`는 `generics: &[(String, u32)]`를 `subst.get(id)`로 치환해 `Vec<Ty>`를 만든다(`rust/src/typeck.rs:4829-4849`). 따라서 호출 인스턴스의 정체성은 **callee 이름 + 구체 타입들의 벡터**이며, const 값이나 생성자(kind) 차원은 없다. 제약이 타입 수준에서 structured가 아니므로 `Vec<Ty>`에 담을 수 있는 것도 proper type뿐이다.

### 1.4 결론

현재 제네릭은 "타입 파라미터 = proper type 하나, 제약 = 자유 형식 문자열, 인스턴스 = `Vec<Ty>`"라는 3단 구조다. HKT(생성자 종)와 const generic(nat 종)은 이 3단 어느 곳에도 자리가 없다. `docs/SESSION_ARCHITECTURE.md:57-58`은 제네릭 클래스의 TIR 모노모피제이션과 HKT/variance를 각각 미구현으로 기록하고 있으며, 이 문서의 조사 결과와 일치한다.

---

## 2. HKT / const generic 도입 시 재설계 범위

### 2.1 타입 표현 (`Ty`) — 전면 재설계

`Ty` 자체를 바꾸는 순간 모든 exhaustive match가 컴파일 단위로 깨진다. 조사된 소비처(전부는 아님):

| 소비처 | 근거 | 변경 성격 |
|---|---|---|
| `display` / `Display` / `Debug` / `type_sort_key` | `rust/src/typeck.rs:88-149` | 신규 variant의 출력·정렬 규칙 필요 |
| `bound_ok` | `rust/src/typeck.rs:5491-5515` | 문자열 atom 대신 structured kind 판정 |
| `assignable` / `unify_generic` / `substitute_generic` / `inferred_ret` | `rust/src/typeck.rs:5536-5608`, `:5610-5615` | kind/const 대응 통일 규칙 필요 |
| `subst_ty` | `rust/src/tir.rs:287-307` | `HashMap<u32, Ty>`만으로는 const/kind 치환 불가 |
| `mangle_ty` | `rust/src/tir.rs:309-327` | 아래 §2.3 |
| `tir_ty_from_ty` | `rust/src/tir.rs:225-284` | 신규 종을 `TirTy`로 매핑하거나 명시 거부 |
| `core_rejection_reason` / `is_core_ty` / `is_core_elem` | `rust/src/tir.rs:1753-1836` | core eligibility 재정의 |
| `ty_has_generic` | `rust/src/tir.rs:1838-1846` | 생성자 인자/const까지 재귀 필요 |
| TIR 진입 게이트 | `rust/src/tir.rs:2814-2821` | 인스턴스화 안 된 파라미터 거부 유지 |

`Ty`는 현재 `#[derive(Clone, PartialEq)]`만 가진다(`rust/src/typeck.rs:21`). 새 variant가 `Rc`/`Vec`를 담더라도 이 파생 계약을 깨뜨리면 안 된다. `Ty`/`CheckedProgram` 변경은 ARC-00 사전 승인 대상이다(`docs/OPENCODE_SESSION_SYSTEM.md:180`, `AGENTS.md:15`).

### 2.2 제약 (`generic_bounds`) — 구조화 필수

- `HashMap<u32, String>`(`rust/src/typeck.rs:187`)를 `id -> Bound` 형태로 교체해야 한다. `Bound`는 적어도 (a) proper/kind/const 종 구분, (b) constructor arity, (c) 기존 `"int" | "float"` union 의미, (d) 클래스 이름 + 상속 판정(`rust/src/typeck.rs:5511`)을 표현할 수 있어야 한다.
- 등록 경로(`rust/src/typeck.rs:1206-1221`, `:2187-2199`)가 `Const::Str` passthrough에서 structured parse로 바뀐다. FE-01 소유의 `NodeKind::TypeParams`/annotation 경로와 계약을 함께 봐야 한다(`docs/OPENCODE_SESSION_SYSTEM.md:120`, `:218`, `:332`).
- 연산자 게이트(`:5086-5128`)는 새 `Bound`에서 다시 유도돼야 한다. 기존 숫자 union 산술과 비트연산의 `int` 전용 제약(`AGENTS.md:218`)은 회귀 게이트로 고정한다.
- 호출부 검증(`:5049-5060`)과 명시적 타입 인자(`:4863-4872`)는 "인자가 그 종에 맞는가"를 검사해야 한다. 예: 생성자 `F`에 arity 1을 요구한다면 `F` 자체와 `F<int>`를 구분할 수 있어야 한다.

### 2.3 mangle — 식별자 성질 재정의 필요

현재 인코딩:

```rust
// rust/src/tir.rs:309-327, 401-405, 430-435
Ty::Any | Ty::Unknown | Ty::Generic { .. } => "any".into(),
Ty::Func { .. } => "fn".into(),
Ty::List(a) => format!("list_{}", mangle_ty(a)),
Ty::Union(members) => format!("union_{}", ...),
"__mono_{}__{}"  // name + args joined with "__"
```

문제점(모두 위 근거에서 직접 읽을 수 있음):

1. `Generic`/`Any`/`Unknown`이 전부 `"any"`로 수렴한다(`rust/src/tir.rs:318`). kind가 추가되면 이 매핑으로는 인스턴스가 충돌한다.
2. const 값을 담을 자리가 없다. `mangle_ty`는 `i64`/`u64` 리터럴을 받는 분기가 없다(`:310-326`).
3. 생성자 적용 `F<int>`와 기존 `list[int]`의 인코딩이 구분되지 않는다. `list`가 사용자 생성자 이름일 때 `list_int`(`:319`)와 충돌할 수 있다.
4. union 인코딩이 원소 순서에 의존한다(`:323`).
5. mangled 이름 자체가 인스턴스의 **신원 키**로 쓰인다: `instance_args: HashMap<String, (String, Vec<Ty>)>`(`rust/src/tir.rs:334-335`, `:406-418`), `call_names: HashMap<usize, String>`(`:332-333`, `:425-436`).

재설계 범위: (a) 주입적(injective)이고 결정적인 인코딩을 **전체 인스턴스**(callee + 종/생성자/const 인자 + 중첩 제네릭 컨텍스트)에 대해 정의할 것, (b) 생성 두 지점(`:401-405`, `:430-435`)을 원자적으로 갱신할 것, (c) `@dep:` 문자열 경로(`:426-428`)의 의미를 유지할 것. mangled 문자열은 링크/표시용 파생값으로 강등하고 신원은 별도 키로 옮기는 것을 권장한다(§3).

---

## 3. TIR monomorphization: cross-product 한계와 새 인덱스 전략

### 3.1 현재 알고리즘

`expand_generics`(`rust/src/tir.rs:340-421`)는 다음 순서다.

1. `arg_sets`를 **모든** `checked.call_instances.values()`에서 수집한다(`:365`). `Ty::Generic`을 포함하거나(`:366`) 빈 집합(`:369-371`)은 제외하고, `Vec<Ty>` 동일성으로 중복 제거한다(`:372-374`).
2. 제네릭 함수 이름마다(`:377-382`) **arity가 같은** `arg_set` 전체에 대해 인스턴스를 만든다(`:395`). 주석이 명시한다: "Instances are created for the cross product with generic functions of matching arity"(`rust/src/tir.rs:360-363`).
3. `subst`는 파라미터와 type arg를 `zip`해서 만든다(`:396-400`). 이때 키는 `u32` 타입 변수 id, 값은 `Ty` 하나다.
4. `FnCheck`를 복제해 구체 타입으로 치환(`:409-414`)하고 `out.functions`에 push(`:415-419`). `__mono_` 접두어는 사용자 함수와의 충돌을 피한다(`docs/compile/COMPILE_PROGRESS.md:40-41`).
5. 타입 변수가 남은 호출은 `@dep:`로, 해결된 호출은 mangled 이름으로 기록한다(`:423-436`). 원본 제네릭 선언은 lowering 대상에서 제외된다(`:438-449`).

### 3.2 한계

- **차원 부족**: `Vec<Ty>`에는 const 값과 생성자 종을 담을 수 없다(`:365`, `:396-400`). `fn_generics`가 `(String, u32)` 쌍만 들고 있는 한(`:185`) 파라미터별 종 정보도 없다.
- **전역 cross-product**: `arg_sets`는 callee로 필터링되지 않고(`:365-374`) arity만으로 모든 제네릭 함수에 곱해진다(`:383-395`). 인스턴스 수는 "arity k 제네릭 함수 수 × 길이 k 구체 arg set 수"의 합으로 증가하며, 도달 불가능한 조합도 생성된다. HKT(생성자 선택)와 const(값 도메인)가 추가되면 곱하는 차원이 늘어난다.
- **`@dep:`가 컨텍스트를 못 담음**: 현재는 `format!("@dep:{}", inst.callee)` 한 문자열이다(`:426-428`). 제네릭 본문 안에서 제네릭을 호출하는 경우 어떤 **바깥 인스턴스**의 치환을 이어받아야 하는지 식별하지 못한다. 기존에는 "어디서든 같은 arity 인스턴스가 존재한다"는 cross-product 가정이 이를 대신했다(`:360-363`). 새 인덱스에서는 그 가정을 제거하므로 컨텍스트를 명시해야 한다.
- **proto와 인스턴스가 1:1이 아님**: 모노모프 인스턴스는 원본 함수의 `proto_span`을 공유하고, JIT 캐시는 proto index로 키를 잡는다. 같은 proto에 둘 이상의 인스턴스가 등록되면 HashMap 덮어쓰기로 비결정적이 되므로, 현재는 shared proto의 JIT 등록을 건너뛰고 VM이 해석한다(`rust/src/natcode.rs:312-339`, `docs/compile/COMPILE_PROGRESS.md:33-35`). 새 인덱스는 이 회피책을 그대로 보존하거나, 인스턴스 단위 JIT 키를 별도로 도입해야 한다.

### 3.3 제안: 인스턴스 단위 인덱스

기존 키를 다음과 같이 분리한다(설계 제안이며 아직 승인·구현되지 않음).

| 현재 | 제안 | 근거 |
|---|---|---|
| `Vec<Ty>` arg set (`:365`, `:372-374`) | `InstanceKey { callee, args: Vec<ArgKey> }`, `ArgKey = Type(Ty) / Constructor(..) / Const(..)` | 파라미터별 종을 `fn_generics`+새 `Bound`에서 읽어 결정 |
| mangled `String`이 신원 (`:334-335`, `:406-418`) | `instance_index: HashMap<InstanceKey, usize>` | mangled 명칭은 링크용 파생값으로 강등 |
| `call_names: HashMap<usize, String>` (`:332-333`, `:425-436`) | `HashMap<usize, InstanceKey>` | 호출 span → 인스턴스 키 직접 매핑 |
| `@dep:{callee}` (`:426-428`) | `@dep:{callee}@{enclosing InstanceKey}` | 제네릭→제네릭 호출의 치환 컨텍스트 명시 |
| 전역 arity cross-product (`:360-395`) | 구체 호출에서 시작하는 demand-driven worklist | `:360-363`의 "제네릭 본문에서만 호출되는 제네릭" 요구는 인스턴스 생성 시 callee를 재-enqueue해 충족 |

보존 조건: (a) 기존 `identity__int` 동작과 `@dep:` 연결(`docs/compile/COMPILE_PROGRESS.md:49-52`), (b) mangled 이름 중복 제거(`:406-408`)와 동등한 `InstanceKey` 중복 제거, (c) `proto_span` → proto index 매핑(`rust/src/natcode.rs:307`)과 shared-proto JIT skip(`:335-340`), (d) `MAX_CORE_ARITY = 8` 제한(`rust/src/tir.rs:1256`, `:1758-1760`, `:7154`).

---

## 4. opcode / ABI 무변경 유지 가능 여부

### 4.1 무변경이 가능한 근거

- `Op`는 `#[repr(u8)]`로 고정돼 있고 값이 바이트코드에 직접 쓰인다(`rust/src/bytecode/instr.rs:1-14`). 값 변경은 `.unbc`를 깨뜨린다(`AGENTS.md:59`, `:241`). `.unbc`는 additive 확장만 허용된 전례가 있다(`rust/src/bytecode/unbc.rs:26-32`, `DECISIONS.md:1437` — `PATTERN_TYPE = 8` 추가, `VERSION` 1 유지).
- TIR 네이티브 ABI는 hidden result pointer + `param_tags` + i64 인자이며 JIT와 동일하다(`docs/compile/COMPILE_DESIGN.md:68-77`, `:408-410`). `abi_kind` 값 0/1/2/3은 "part of the standalone runtime ABI and must not change"(`rust/src/tir.rs:205-218`).
- 핵심: 모노모피제이션은 **lower 이전**에 끝난다. `expand_generics`가 구체 타입으로 치환된 `FnCheck`를 `out.functions`에 넣고(`:409-419`), 원본 제네릭은 lowering에서 제외되며(`:438-449`), 인스턴스화 안 된 시그니처는 TIR 진입에서 거부된다(`:2814-2821`). 결과적으로 TIR은 타입 파라미터를 보지 않는다. Compile Mode 설계도 ".unbc 직렬화에는 영향 없음"이라고 명시한다(`docs/compile/COMPILE_DESIGN.md:403-404`).
- 따라서 **HKT/const가 인스턴스화 단계에서 완전히 소거된다면** 런타임 타입 적용 opcode, 새 `TirTy`, 새 `unrt_*` 심볼 없이 기존 ordinary function 경로로 내려갈 수 있다. 기존 제네릭이 그렇게 동작한다(`docs/compile/COMPILE_PROGRESS.md:49-52`, `docs/compile/COMPILE_DESIGN.md:414-417`).

### 4.2 무변경이 깨지는 조건 (사전에 명시적으로 막아야 함)

- **생성자가 일급 값으로 escape**하는 경우(미적용 생성자를 인자로 전달/컬렉션에 저장): `TirTy`에 생성자 종 variant가 없고(`rust/src/tir.rs:95-130`), `abi_kind`는 나머지를 전부 handle(3)로 분류한다(`:211-217`). 이때는 새 런타임 표현이 필요하며 `TirTy`/ABI 변경 → ARC-00 사전 승인(`docs/OPENCODE_SESSION_SYSTEM.md:178,180,182`).
- **const가 호출 규약에 영향을 주는 경우**(예: 길이 N 배열을 여러 레지스터로 전달): 현재 arity 상한 8(`rust/src/tir.rs:1256`, `:1758-1760`)과 `param_tags` 비트 배치(`docs/compile/COMPILE_DESIGN.md:72-75`)이 바뀐다.
- 결론: opcode/ABI 무변경은 **"fully erased, monomorphized-only" 원칙을 수용할 때만** 성립한다. 이 원칙은 가정이 아니라 승인 게이트의 수락 조건으로 명시해야 한다.

---

## 5. 단계 분해, 승인 게이트, `nrt_supported` 경계 영향

### 5.1 승인 게이트 (코드 변경 전)

INTERFACE 변경은 모두 ARC-00 사전 승인 대상이다:

- `Op`/bytecode/`.unbc`(`docs/OPENCODE_SESSION_SYSTEM.md:178`), `Ty`/`CheckedProgram`/`TirTy`/`TirProgram`(`:180`), `JitEntry`/`EmitOutcome`(`:181`), `unrt_*`/`nrt_*` C ABI(`:182`), **`nrt_supported` allowlist 경계**(`:183`), CLI 옵션(`:184`), NodeKind/TokenType(`:120`, `:332`).
- 통보: `Ty`/`TirTy` → CMP-05, TOOL-08, JIT-04, NRT-06, QA-09(`:195`); opcode → JIT-04, CMP-05, NRT-06, QA-09(`:193`); ABI → CMP-05, NRT-06, ARC-00(`:196`).
- CMP-05 역할 경계 자체가 "Ty, TirTy, TIR ABI, nrt_supported 변경은 ARC-00 사전 승인"이라고 못 박는다(`:498`). 본 RFC는 그 승인을 요청하는 문서이며 그 자체로 승인이 아니다.

### 5.2 단계 분해 (제안)

| 단계 | 내용 (소유) | 산출/게이트 | ABI |
|---|---|---|---|
| 0 | 이 RFC 승인. 종 모델, 소거 원칙(§4.2), 일급 생성자 허용 여부 결정 (ARC-00) | 승인 기록 없이는 1단계 착수 금지 (`docs/OPENCODE_SESSION_SYSTEM.md:176-186`) | 없음 |
| 1 | `Ty`/`Bound` 구조화 + 등록·검증 경로 (CMP-05, FE-01 협의) | `cargo test --release --workspace`, `un check` negative fixture, `docs/compile/COMPILE_PROGRESS.md:56-57`의 `generic_bound` 동작 유지 | 무변경 |
| 2 | `InstanceKey` / worklist / mangle 재설계 (CMP-05) | 기존 `identity__int`·`@dep:` 동작(`docs/compile/COMPILE_PROGRESS.md:49-52`), `scripts/compile-check.ps1`, `scripts/exe-diff.ps1`, `scripts/unbc-roundtrip.ps1 -IncludeNegative` | 무변경 |
| 3 | HKT **제한 도입**: 적용된 생성자만, 전부 소거 (CMP-05) | 3레인 byte-identical (`docs/compile/COMPILE_DESIGN.md:405-417`), `UV_JIT=2` strict canary 5/5(`AGENTS.md:262`) | 무변경 |
| 4 | const generic **제한 도입**: 정수 리터럴만, 인스턴스에 구워넣기 | arity ≤ 8(`rust/src/tir.rs:1256`), 새 `unrt_*` 심볼 0 | 무변경 |
| 5 | 별도 RFC: 일급 생성자 / 런타임 kind reification | ARC-00 + JIT-04 + NRT-06 승인(`docs/OPENCODE_SESSION_SYSTEM.md:193,196`) | **변경 가능**, plain build 거부 후보 |

각 단계의 회귀 기준은 실행 결과로 판정한다. 문서 간 기준치가 다르므로(`AGENTS.md:260-262`의 `435 passed` vs `docs/project/COMPILER_LANGUAGE_ROADMAP.md:43`의 `430`) 숫자를 확정값으로 쓰지 않고 실제 게이트 출력과 대조한다 (`docs/OPENCODE_SESSION_SYSTEM.md:883`, `:805`). 미실행 항목은 통과로 보고하지 않는다(`docs/OPENCODE_SESSION_SYSTEM.md:41`, `:805`).

### 5.3 `nrt_supported` 경계 영향

- `nrt_supported`는 `TirTy`와 expr/stmt 형태의 허용 목록이다(`rust/src/tir.rs:822-831`, `ty_ok`는 `:832-855`). 새 `TirTy` variant(kind/const 표현)를 추가하면 `ty_ok`에 명시적으로 넣지 않는 한 plain build는 거부한다. 반대로 허용 목록에 넣는 행위 자체가 경계 변경이며 ARC-00 승인 대상이다(`docs/OPENCODE_SESSION_SYSTEM.md:183`, `:498`).
- **권장 경계**: 인스턴스화가 완전하므로 HKT/const 프로그램의 `TirTy`는 기존 집합(Int/Float/Bool/Str/컬렉션/Class/Obj 등, `:833-854`)에 그대로 머문다. 즉 `nrt_supported`는 **수정하지 않는다**. 이것이 §4의 ABI 무변경과 같은 조건이다.
- 기존 제외 사항을 실수로 풀어주지 말아야 한다:
  - 제네릭 클래스는 `body_is_core`가 프로그램 전체를 VM 경로로 남긴다(`rust/src/tir.rs:1965-1970`; `docs/compile/COMPILE_PROGRESS.md:53-55`).
  - 인스턴스화 안 된 제네릭 시그니처는 TIR 진입에서 제외된다(`rust/src/tir.rs:2814-2821`).
  - 데이터 variant enum은 VM/Compile 경로만 동작하고 plain build는 거부한다(`docs/compile/COMPILE_PROGRESS.md:45-46`, `docs/compile/COMPILE_DESIGN.md:416-417`).
  - shared proto 인스턴스는 JIT 등록을 건너뛴다(`rust/src/natcode.rs:312-339`).
- 런타임 reification을 허용하는 단계(§5.2의 5)에서는 plain build가 명시적으로 거부하고 `--embed`를 안내해야 한다. 동일 패턴의 전례이며 조용히 잘못된 실행을 만들지 않는다(`DECISIONS.md:1439-1441`, `DECISIONS.md:1412-1413,1419`, `docs/OPENCODE_SESSION_SYSTEM.md:527`).

---

## 6. 미해결 / 확인 필요

1. `DECISIONS.md`에 제네릭 제약 전용 결정이 없는 이유와, 제약 설계를 정식 ADR로 남길 위치(§0) — ARC-00 확인 필요.
2. FE-01 소유의 `TypeParams` 노드가 제약을 이미 구조화된 형태로 담을 여지가 있는지(`docs/SESSION_ARCHITECTURE.md:218`의 approval_needed 항목) — AST 변경 범위는 이 RFC에서 결정하지 않음.
3. HKT의 허용 형태(생성자 적용만 vs 일급 생성자)와 const 값 도메인/오버플로 정책 — 0단계 승인 사항.
4. demand-driven worklist가 기존 cross-product와 **완전히 동일한 인스턴스 집합**을 만드는지 여부는 코드 변경 후 `scripts/compile-check.ps1`로 확인해야 한다. 이 문서는 설계 제안일 뿐 검증 결과를 주장하지 않는다.

---

## 7. 보고 상태

- 상태: 조사 완료 / 설계 초안 제출. 구현 없음, 테스트 미실행, `review` 아님, `merged` 아님.
- 변경 파일: `docs/project/RFC_2026-11-27_HKT_CONST_GENERICS.md` (이 파일 하나).
- 인터페이스 영향: 없음(문서만 추가). 단, 승인 시 `Ty`/`CheckedProgram`/`TirTy`/`nrt_supported` 변경이 뒤따르므로 §5.1의 사전 승인이 필요.
- 커밋: 생성하지 않음.
