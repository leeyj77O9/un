# RFC 2026-11-27 — Memory Release 계약 재검토 (초안)

> **상태: DRAFT / 사용자 승인 전. 구현 착수 금지.**
>
> - Work ID: `W-2026-11-27-BIG-08`
> - 작성 세션: NRT-06 (조사 + RFC 문서 1개 한정. 코드 / 커밋 / `main.un` 수정 없음)
> - 산출물: 이 파일 하나 (`docs/project/RFC_2026-11-27_MEMORY_RELEASE.md`)
> - 근거 규칙: **사실 주장에는 모두 `path:line`을 붙인다.** 측정하지 않은 수치는 쓰지 않는다.
>   "제안" 표시가 붙은 항목은 아래 §1.4 승인 게이트를 통과하기 전까지 **현재 계약이 아니다.**
> - 문서 소유권: `docs/**`는 ARC-00 소유(`docs/OPENCODE_SESSION_SYSTEM.md:131`). 이 파일은
>   상위 세션이 지정한 초안 산출물이며, 승인·통합은 ARC-00과 사용자가 수행한다.
> - 이 문서는 **과거에 명시적으로 거부된 결정을 뒤집는 제안**을 다룬다. 충돌 지점은 §1.2에
>   표로 적었다. 승인 없이 기존 계약이 바뀌었다고 해석해서는 안 된다.

---

## 0. 요약

현재 계약은 "GC 없음 / `Weak` 없음 / 객체는 유계 누수 / 해제는 실행 경계에서만 / NRT는
의도적 누수"이다(`docs/project/DECISIONS.md:1303-1336`, `docs/project/DECISIONS.md:1337-1360`,
`docs/spec/ARCHITECTURE.md:204-212`). 본 RFC는 이 계약을 **회수 가능(reclaimable) 핸들 + 명시적
수명 종료** 쪽으로 바꾸는 초안과, 그렇게 할 때 깨지는 안전 가정·ABI·의미론을 정리한다.
결론은 **현재 착수 비추천**이다(§5). 착수 전 필요한 근거 목록도 §5.2에 적었다.

---

## 1. 새 계약 초안과 사용자 승인 게이트 (D-093/D-094 뒤집기)

### 1.1 현재 계약 — 사실

| 항목 | 현재 계약 | 근거 |
|---|---|---|
| GC | 도입하지 않는다. 외부 crate 없이 marking collector를 만드는 비용과 byte-identical 게이트 위험이 이득보다 크다 | `docs/project/DECISIONS.md:1310-1311` |
| `Weak` 전환 | `ObjData.self_` / `FnData.closure` / `Scope.slots`의 `Weak` 전환을 하지 않는다. 순환은 "유계 누수"로 분류 | `docs/project/DECISIONS.md:1312-1316`, `docs/project/TECHNICAL_DEBT.md:28` |
| JIT 코드 메모리 | 실행 경계 4곳에서만 명시 해제. `clear()` 이후 JIT 재진입은 계약 위반 | `docs/project/DECISIONS.md:1317-1321`, `docs/spec/ARCHITECTURE.md:204-207` |
| 실행 중 재클레이밍 | 두지 않는다. `PLAN_CACHE`는 상한 64 FIFO. 모듈 unload/hot-reload는 미설계, 필요하면 opt-in 별도 결정 | `docs/project/DECISIONS.md:1322-1323`, `docs/spec/ARCHITECTURE.md:177-183`, `docs/project/TECHNICAL_DEBT.md:15` |
| NRT 메모리 | 의도적 누수. `Box::into_raw`, 작은 정수 0..16383 정적 배열. bump arena는 **측정 후 필요할 때만** 별도 제안. 현재 allocator pressure가 유의미하지 않아 도입하지 않음 | `docs/project/DECISIONS.md:1324-1326`, `rust/nrt/src/obj.rs:24-43`, `rust/nrt/src/obj.rs:45-46`, `rust/nrt/src/obj.rs:53-58` |
| 장기 실행 | 누적이 예상되므로 호스트가 프로세스를 재시작하는 전제를 문서화 | `docs/project/DECISIONS.md:1327-1328`, `docs/spec/ARCHITECTURE.md:208-212` |
| opt-in unload | 심볼·레지스트리·JIT 정리로 **한정**. 객체 메모리는 회수 못 하고 유계 누수로 남음 | `docs/project/DECISIONS.md:1343-1351`, `docs/spec/ARCHITECTURE.md:198-203` |

### 1.2 충돌 매트릭스 — 초안이 뒤집는 조항

| 초안 조항 | 뒤집히는 기존 조항 | 충돌 내용 |
|---|---|---|
| A. 객체 메모리를 실행 경계에서 회수 | D-093 §5 (`docs/project/DECISIONS.md:1324-1326`), D-094 §2 (`docs/project/DECISIONS.md:1345-1348`), `docs/spec/ARCHITECTURE.md:198-203` | "의도적 누수 / 유계 누수 유지"를 "회수"로 반전 |
| B. 실행 중에도 도달 불가 객체 회수 허용 | D-093 §4 (`docs/project/DECISIONS.md:1322-1323`), `docs/spec/ARCHITECTURE.md:182-183` | "실행 중 재클레이밍 정책 없음"을 반전 |
| C. `self_` / `closure`를 `Weak`로 전환 + escape 시 강참조 승격 | D-093 §2 (`docs/project/DECISIONS.md:1312-1316`), TD-22 (`docs/project/TECHNICAL_DEBT.md:28`), `docs/spec/ARCHITECTURE.md:208-212` | "Weak 전환 하지 않는다"를 명시적으로 반전 |
| D. NRT `u64` 핸들을 generation/회수 가능 핸들로 교체 | D-093 §5 (`docs/project/DECISIONS.md:1324-1326`), `rust/nrt/src/obj.rs:45-58`, `rust/nrt/src/class.rs:270-278` | "해제 코드 없음 / offset 기반 불투명 핸들"을 반전 |
| E. opt-in unload의 의미 확장 (객체 회수 포함) | D-094 §2 (`docs/project/DECISIONS.md:1345-1348`), D-094 §5 (`docs/project/DECISIONS.md:1354-1355`) | "객체 메모리는 회수 못 함"을 반전 + C ABI 노출 시 재승인 |

### 1.3 새 계약 초안 (제안 — 승인 전 무효)

1. **수명 종료를 명시적 이벤트로 둔다.** 객체는 (a) 실행 경계, (b) opt-in unload,
   (c) 실행 중 도달 불가 판정의 세 경로 중 하나로만 회수된다. 기본 경로는 현상 유지이며,
   회수는 opt-in으로만 켠다(현재 기본 경로 무변경 계약: `docs/project/DECISIONS.md:1343-1344`).
2. **회수 가능 핸들은 generation을 갖는다.** NRT의 opaque `u64`는 "포인터/오프셋 + generation"
   로 바꾸고, 회수된 슬롯의 재사용 시 이전 핸들은 거부한다(현재는 offset 자체가 핸들:
   `rust/nrt/src/class.rs:273-276`).
3. **강참조는 escape 시점에만 승격한다.** `self_`/`closure`의 기본 소유는 `Weak`로 두되,
   bound-method 획득과 lambda escape가 확인되면 강참조로 승격한다(현재는 항상 강참조:
   `rust/src/runtime/obj.rs:694`, `rust/src/runtime/obj.rs:966`).
4. **JIT 진입 중 객체는 pin된다.** JIT 프레임이 살아 있는 동안 raw receiver가 가리키는 객체는
   회수 후보에서 제외한다(현재 raw receiver: `rust/src/runtime/obj.rs:492`, `rust/src/runtime/obj.rs:516`,
   `rust/src/runtime/obj.rs:544`, `rust/src/runtime/obj.rs:578`).
5. **게이트는 현상 유지 + 신규 추가.** 기존 전체 게이트와 byte-identical 비교는 그대로 통과해야
   하고, 회수 경로는 전용 fixture로 별도 검증한다(기존 검증 기준: `docs/project/DECISIONS.md:1335-1336`,
   `docs/project/DECISIONS.md:1359-1360`).

### 1.4 사용자 승인 게이트 (필수)

이 초안은 아래 승인을 **모두** 받기 전까지 착수할 수 없다.

1. **사용자 명시 승인**: D-093/D-094를 명시적으로 supersede하는지 여부. 과거 결정이 이미
   "Accepted"로 확정되어 있으므로(`docs/project/DECISIONS.md:1303`, `docs/project/DECISIONS.md:1337`),
   묵인이나 일반 지시로 뒤집을 수 없다(운영 규칙: `docs/OPENCODE_SESSION_SYSTEM.md:40`,
   `docs/OPENCODE_SESSION_SYSTEM.md:73`).
2. **ARC-00 승인**: 공개 인터페이스/ABI 변경 사전 승인 대상 — `ObjData`, `Payload`, C ABI,
   `unrt_*`/`nrt_*` 심볼, `JitEntry`(`docs/OPENCODE_SESSION_SYSTEM.md:176-186`).
3. **공동 승인**: ABI 변경은 CMP-05 + NRT-06 공동 설계(`docs/OPENCODE_SESSION_SYSTEM.md:196`,
   `docs/OPENCODE_SESSION_SYSTEM.md:541`), `ObjData` 변경은 RT-03/JIT-04/NAT-07/CMP-05/NRT-06
   통보(`docs/OPENCODE_SESSION_SYSTEM.md:194`), `jit_cache.rs` 변경은 JIT-04 협의
   (`docs/OPENCODE_SESSION_SYSTEM.md:159`).
4. **문서 동기화**: `docs/project/DECISIONS.md`, `docs/spec/ARCHITECTURE.md`,
   `docs/project/TECHNICAL_DEBT.md`의 TD-03/TD-05/TD-22 상태를 함께 갱신해야 한다
   (`docs/project/DECISIONS.md:1329-1331`, `docs/project/TECHNICAL_DEBT.md:15`,
   `docs/project/TECHNICAL_DEBT.md:16`, `docs/project/TECHNICAL_DEBT.md:28`).

---

## 2. 객체 수명 / 해제 시점, JIT raw receiver, `unsafe impl Send` 재검증

### 2.1 현재 수명 계약 — 사실

- VM 측 객체는 `Obj = Rc<RefCell<ObjData>>`이다(`rust/src/runtime/obj.rs:11`). 해제는 RC가 0이 될 때
  일어나고, 순환(`TD-22`/`TD-09`)은 수집되지 않는다(`docs/project/DECISIONS.md:1305-1308`,
  `docs/project/TECHNICAL_DEBT.md:18`, `docs/project/TECHNICAL_DEBT.md:28`).
- NRT 측 객체는 `Box::into_raw`로 할당되고 해제 코드가 없다(`rust/nrt/src/obj.rs:45-46`,
  `rust/nrt/src/obj.rs:53-58`). 인스턴스 필드는 bump arena의 오프셋으로 저장되며, "instance fields
  never need deallocation (plain executables are short-lived)"이 전제다
  (`rust/nrt/src/class.rs:270-278`).
- JIT 코드 메모리는 vendored Cranelift의 Drop이 `mem::forget`하므로 `jit_cache::clear_program` /
  `clear()`가 유일한 해제 경로다(`docs/project/DECISIONS.md:1317-1318`,
  `rust/src/jit_cache.rs:258-276`). `clear_program`은 `module.free_memory()`를 호출한다
  (`rust/src/jit_cache.rs:274-276`).

### 2.2 실행 경계 vs 실행 중 — 사실 및 제안 경계

**현재 사실:** 해제는 실행 경계에서만 일어난다.

- `jit_cache::clear()` 호출은 정확히 4곳: CLI 정상(`rust/src/main.rs:28`), CLI 에러
  (`rust/src/main.rs:1864`), embed 종료(`rust/src/unrt.rs:307`), playground 매 실행
  (`docs/project/DECISIONS.md:1319-1320`, `docs/spec/ARCHITECTURE.md:204-207`).
- 실행 중에는 재클레이밍이 없다. `PLAN_CACHE`는 64개 FIFO로 증가만 제한하고, "module unload is
  still not designed"(`docs/spec/ARCHITECTURE.md:177-183`, `docs/project/DECISIONS.md:1322-1323`).
- `clear_plan_cache(program_id)`는 실행 중 호출하면 안 된다 — `plan_for`가 살아 있는 VM에
  `Rc<Plan>`을 건네기 때문이다(`rust/src/vm/mod.rs:1857-1860`).
- opt-in unload도 객체 메모리는 회수하지 않는다(`docs/project/DECISIONS.md:1345-1348`).

**제안 경계 (승인 전 무효):**

| 구분 | 허용 회수 | 금지 회수 | 근거(현재 계약) |
|---|---|---|---|
| 실행 경계 (CLI 성공/에러, playground, embed 종료) | JIT 코드, arena 슬롯, 객체 전체 | 없음 — 단, `clear()` 후 JIT 재진입은 계약 위반 | `docs/spec/ARCHITECTURE.md:204-207` |
| opt-in unload | 심볼·레지스트리·JIT·PLAN + (초안) 객체 | byte-identical 게이트를 요구하지 않음 | `docs/project/DECISIONS.md:1345-1353` |
| 실행 중 | (초안) pin 없음이 확인된 객체만 | JIT 프레임이 참조 중인 raw receiver, 살아 있는 VM의 `Rc<Plan>` | `rust/src/vm/mod.rs:1859-1860` |

### 2.3 JIT raw receiver lifetime 보증 — 현재

JIT는 클래스 메서드의 slot 0을 receiver로 쓰고(`rust/src/jit_bc.rs:1033`), receiver를
`i64` raw 포인터로 intrinsic에 넘긴다:

- 이름 검사 포함 read 경로: `self_ptr`를 Layout 인덱스·이름과 함께 `un_instance_int_ok_name`에
  전달하고, 실패 시 bail(`rust/src/jit_bc.rs:2203-2223`).
- write 경로: `self_ptr`를 `un_instance_int_set_name`에 전달(`rust/src/jit_bc.rs:2261-2268`).
- 수신侧는 `&*(self_ptr as *const RefCell<ObjData>)`로 **소유권 없이 빌려온다**
  (`rust/src/runtime/obj.rs:492`, `rust/src/runtime/obj.rs:516`, `rust/src/runtime/obj.rs:544`,
  `rust/src/runtime/obj.rs:578`, `rust/src/runtime/obj.rs:618`). 이름 비교는 raw 바이트 슬라이스로
  수행한다(`rust/src/runtime/obj.rs:523`, `rust/src/runtime/obj.rs:572-573`).

따라서 현재 보증은 **"호출자가 쥔 `Rc<RefCell<ObjData>>`가 JIT 프레임 전체 동안 객체를 살려두고,
실행 중에는 객체 해제 경로가 없다"**는 것이다(`rust/src/runtime/obj.rs:11`,
`docs/project/DECISIONS.md:1312-1316`, `docs/spec/ARCHITECTURE.md:208-212`). `Weak` 전환이
거부된 이유 중 하나가 바로 이 raw receiver UAF 위험이다(`docs/spec/ARCHITECTURE.md:208-212`,
`docs/project/DECISIONS.md:1333-1334`).

**초안 요구:** 실행 중 회수를 허용하려면 이 보증을 명시적 pin으로 대체해야 한다. pin이 없으면
raw receiver가 가리키는 메모리가 JIT 프레임 도중 사라질 수 있다. pin 구현은 미설계이며,
이 문서는 설계를 승인 요청하지 않는다(§5).

### 2.4 `unsafe impl Send for JitEntry` 재검증 — 현재 근거

- `JitEntry`는 `ptr: *const u8`를 담고 `unsafe impl Send for JitEntry {}`가 있다
  (`rust/src/jit_cache.rs:71-76`, `rust/src/jit_cache.rs:104`). 포인터는 finalized function에서
  얻는다(`rust/src/jit_bc.rs:660-669`).
- 이 `Send`가 오늘 성립하는 근거는 **"vendored Cranelift backend가 실행 중 프로세스 안에서
  native code를 해제하지 않는다"**는 사실이다(`docs/spec/ARCHITECTURE.md:172-175`,
  `docs/project/TECHNICAL_DEBT.md:16`). `clear_program` / `clear()`가 유일 해제 경로이고,
  호출자는 `clear()` 이후 JIT에 진입하지 않는 계약이다(`docs/spec/ARCHITECTURE.md:204-207`,
  `rust/src/jit_cache.rs:258-276`).
- 잔여 in-flight 창(실행 중 JIT 프레임 스택에 raw native pointer가 남을 수 있음)은 vendored
  backend의 의도적 leak-safety에 내재하며 문서화되어 있다(`docs/project/TECHNICAL_DEBT.md:16`).

**재검증 결론:** 실행 중 회수(reset/free)를 도입하면 위 근거가 더 이상 성립하지 않는다.
`Send`를 유지하려면 (a) 해제를 실행 경계로 한정하거나, (b) 프레임 카운트 기반 pin을 두거나,
(c) `Send`를 제거하고 스레드亲和성을 명시해야 한다. 어느 쪽도 현재 코드에 없으며, 선택은
ARC-00/JIT-04 승인 사항이다(`docs/OPENCODE_SESSION_SYSTEM.md:181`,
`docs/OPENCODE_SESSION_SYSTEM.md:452`).

---

## 3. NRT `u64` opaque handle → 회수 가능 핸들: ABI 파괴 위험

### 3.1 현재 ABI 형태 — 사실

- `NObj`는 `#[repr(C)]`의 `{ tag: i64, a: i64, b: i64 }`이고, `unrt_*` 함수는 `u64` 핸들을
  주고받는다(`rust/nrt/src/obj.rs:7-16`, `rust/nrt/src/obj.rs:337-355`,
  `rust/nrt/src/obj.rs:428`).
- 핸들은 `Box::into_raw` 결과이거나(`rust/nrt/src/obj.rs:53-58`), 인스턴스 필드의 경우
  `FIELD_ARENA`의 **오프셋**이다(`rust/nrt/src/class.rs:270-278`, `rust/nrt/src/class.rs:280-290`).
  `NObj.b`가 오프셋을 담고 `instance_fields`/`with_instance_fields`가 언락 전에 스냅샷을 만든다
  (`rust/nrt/src/class.rs:298-314`).
- `OBJ_LOCKS`는 핸들 `u64`를 키로 쓰고(`rust/nrt/src/obj.rs:66-72`), `with_obj_mut`는
  `&mut NObj`가 밖으로 새지 않게 한다(`rust/nrt/src/obj.rs:59-65`, `rust/nrt/src/obj.rs:74-75`).
- LIST/DICT도 정적 arena다: `INT_LIST_ARENA`(`rust/src/runtime/int_list.rs:302`),
  `INT_DICT_ARENA`(`rust/src/runtime/int_dict.rs:80`). 현재 `clear()`는 `slots.clear()`로
  전체 비우는 경로만 있다(`rust/src/runtime/int_list.rs:297-299`, `rust/src/runtime/int_dict.rs:75-77`).
- ABI는 C ABI이며 `unrt_*`/`nrt_*` 심볼은 사전 승인 대상이다
  (`docs/OPENCODE_SESSION_SYSTEM.md:182`, `docs/OPENCODE_SESSION_SYSTEM.md:196`).
  natcode 선언과 1:1이어야 한다(`docs/OPENCODE_SESSION_SYSTEM.md:522`,
  `docs/OPENCODE_SESSION_SYSTEM.md:541`).

### 3.2 파괴 위험

1. **주소/오프셋 의미 자체가 바뀐다.** 현재 핸들은 "그대로 역참조 가능한 값"이다
   (`rust/nrt/src/obj.rs:56-58`, `rust/nrt/src/class.rs:301`). generation 비트를 넣으려면
   `obj()`/`obj_mut()` 경로의 마스킹이 필요하고, natcode가 기대하는 `u64` 의미와 달라진다
   (`rust/nrt/src/obj.rs:53-58`, `docs/OPENCODE_SESSION_SYSTEM.md:522`).
2. **슬롯 재사용 시 stale 핸들 구분이 불가능해진다.** 현재는 핸들을 해제하지 않으므로 재사용이
   없다(`rust/nrt/src/obj.rs:45-46`). 회수 + 재사용을 넣으면 이전 핸들이 새 객체를 가리킬 수
   있다 — generation 검증이 없으면 잘못된 값이 조용히 반환된다.
3. **작은 정수 캐시와 충돌한다.** 0..16383은 정적 배열 handle이다
   (`rust/nrt/src/obj.rs:24-43`). generation 인코딩은 이 범위와 구분 가능해야 한다.
4. **필드 오프셋 안정성 전제가 깨진다.** "Indices stay stable when the `Vec` grows"가
   CURRENT 전제인데(`rust/nrt/src/class.rs:274-276`), 슬롯 회수/재사용은 같은 오프셋을 다른
   필드 블록에 재할당할 수 있다.
5. **잠금 계약이 흔들린다.** `OBJ_LOCKS`는 핸들을 영구 키로 가정한다
   (`rust/nrt/src/obj.rs:66-72`). 핸들이 재사용되면 이전 `Arc<Mutex<()>>`가 새 객체에 붙을 수 있다.
6. **마이그레이션 범위가 C ABI 전체다.** `unrt_obj_*`, `unrt_class_new` 등 다수 심볼이 `u64`를
   반환한다(`rust/nrt/src/obj.rs:337-355`, `rust/nrt/src/class.rs:316-323`). 검증 없이 바꾸면
   `un build`의 no-VM exe와 VM 경로가 어긋난다(`docs/OPENCODE_SESSION_SYSTEM.md:522`).

### 3.3 호환 전략 (제안 — 승인 전 무효)

- **in-place regeneration 금지**: 기존 `u64` 심볼 시그니처는 유지하고, 회수 가능 핸들은 별도
  심볼/별도 tag 공간으로 추가한다(`docs/OPENCODE_SESSION_SYSTEM.md:182`의 승인 절차를 새로 밟는다).
- **generation은 기존 핸들 비트와 충돌하지 않는 영역에 배정** — 단, 작은 정수 캐시
  (`rust/nrt/src/obj.rs:24-43`)와 field offset(`rust/nrt/src/class.rs:273-276`)의 인코딩을
  먼저 확정해야 한다. 이 인코딩은 현재 문서화되어 있지 않다.
- **dual-run gate**: `scripts/exe-diff.ps1`로 VM vs no-VM exe의 stdout/stderr/exit byte 비교를
  유지한다(`docs/OPENCODE_SESSION_SYSTEM.md:537`, `docs/OPENCODE_SESSION_SYSTEM.md:815`).

---

## 4. bound-method `self_` / lambda escape 의미 변경 위험과 회피 전략

### 4.1 현재 의미 — 사실

- D-093 §2는 `let f = obj.m; obj = null; f()`가 동작해야 하고, lambda escape/capture-by-value가
  계약(D-080)이라고 명시한다(`docs/project/DECISIONS.md:1312-1314`).
- `find_bound`는 메서드 조회 시마다 `d.self_ = Some(o.clone())`를 쓴다
  (`rust/src/runtime/obj.rs:687-698`, 특히 `rust/src/runtime/obj.rs:694`). `bind_self`도
  receiver 강참조를 쓴다(`rust/src/runtime/obj.rs:960-969`, 특히 `rust/src/runtime/obj.rs:966`).
  `already_bound_to`는 `Rc::ptr_eq`로 동일 receiver인지 확인한다
  (`rust/src/runtime/obj.rs:971-984`).
- `FnData.closure: Context`가 함수 객체에 강참조로 들어간다(`rust/src/runtime/function.rs:99`,
  `rust/src/runtime/function.rs:110-117`, `rust/src/runtime/function.rs:202-203`).
- TD-22와 TD-09는 각각 "instance → member → self_ → instance"와
  "scope::snapshot deep-clone = fork-time capture-by-value"를 계약으로 확정했다
  (`docs/project/TECHNICAL_DEBT.md:28`, `docs/project/TECHNICAL_DEBT.md:18`).
- D-093이 근거로 든 테스트는 `test/unit/runtime/classes.un`(bound-method 수명)과
  `test/unit/runtime/async.un`(lambda escape)이다(`docs/project/DECISIONS.md:1333-1334`).

### 4.2 의미 변경 위험

1. **`Weak`로 바꾸면 bound-method 수명이 깨진다.** `obj = null` 뒤 `f()`가 동작하려면 `f`가
   receiver를 살려야 하는데(`docs/project/DECISIONS.md:1312-1313`), `Weak`는 이를 보장하지 않는다.
2. **lambda escape/capture-by-value가 깨진다.** D-080 계약과 TD-09의 fork-time snapshot이
   강참조를 전제로 한다(`docs/project/DECISIONS.md:1313-1314`, `docs/project/TECHNICAL_DEBT.md:18`).
3. **JIT raw receiver UAF로 번진다.** `self_`가 `Weak`가 되면 receiver가 해제될 수 있고,
   §2.3의 raw 포인터가 무효가 된다(`docs/spec/ARCHITECTURE.md:208-212`).
4. **byte-identical 게이트 위험.** D-093은 `Weak` 전환의 비용/위험을 "byte-identical 게이트
   위험"으로 이미 평가했다(`docs/project/DECISIONS.md:1310-1311`,
   `docs/project/DECISIONS.md:1332-1334`).

### 4.3 회피 전략 (제안 — 승인 전 무효)

- **강참조 승격(promotion) 경로를 명시한다**: bound-method 획득(`find_bound`/`bind_self`)과
  lambda escape 시점에 `Weak` → 강참조로 승격하고, 그 외에는 `Weak`를 유지한다. 승격 시점은
  기존 `d.self_ = Some(...)` 호출부(`rust/src/runtime/obj.rs:694`, `rust/src/runtime/obj.rs:966`)
  와 1:1로 매핑되어야 한다.
- **승격 누락을 게이트로 잡는다**: `test/unit/runtime/classes.un`,
  `test/unit/runtime/async.un`을 포함한 전체 게이트를 기존 기준 그대로 통과시킨다
  (`docs/project/DECISIONS.md:1335-1336`, `AGENTS.md`의 test.ps1 기준).
- **JIT receiver는 pin으로 별도 보장**한다(§2.3). `Weak` 승격만으로는 JIT 프레임 수명을
  설명할 수 없다.
- **문서 후속**: 필요하면 TD-22/TD-09의 상태를 "Closed by contract"에서 "Superseded by RFC"
  로 바꾸고 사유를 남긴다(`docs/project/TECHNICAL_DEBT.md:28`, `docs/project/TECHNICAL_DEBT.md:18`).

---

## 5. 현재 착수 비추천 근거와 필요한 workload / bench 근거

### 5.1 현재 착수 비추천 근거 — 사실 기반

1. **이미 거부된 결정이다.** GC 금지와 `Weak` 전환 금지는 "Accepted"로 확정된 계약이다
   (`docs/project/DECISIONS.md:1303`, `docs/project/DECISIONS.md:1310-1316`). 이를 뒤집는
   측정 근거가 이 저장소에 없다.
2. **비용/이득 판정이 이미 내려져 있다.** "비용과 byte-identical 게이트 위험이 이득보다 크다"
   (`docs/project/DECISIONS.md:1310-1311`), "현재는 allocator pressure가 유의미하지 않아
   도입하지 않는다"(`docs/project/DECISIONS.md:1325-1326`). 이 판정을 뒤집을 새 수치가 없다.
3. **Un에는 힙 메모리 측정 API가 없다.** 벤치 리포트 생성기가 명시적으로 "Un에는 힙 메모리
   측정 API가 없어서 VM/JIT의 heap 사용량은 측정하지 못한다"라고 출력하고, CSV/리포트의
   heap 항목은 Node/Python뿐이다(`scripts/bench.ps1:1106-1116`, `scripts/bench.ps1:889`,
   `scripts/bench.ps1:1207-1213`). 즉 누수 규모를 현재 하네스로 정량화할 수 없다.
4. **장기 실행은 이미 "프로세스 재시작"으로 처리된다.** 계약이 호스트 재시작을 전제로
   문서화되어 있어(`docs/project/DECISIONS.md:1327-1328`, `docs/spec/ARCHITECTURE.md:208-212`),
   회수 기능의 필요성이 아직 입증되지 않았다.
5. **안전 가정이 여러 개 동시에 깨진다.** §2.3(raw receiver), §2.4(`Send`), §3(ABI),
   §4(의미론)가 모두 현재 계약에 묶여 있다. 한 번에 바꾸면 실패 원인 분리가 어렵다.
6. **승인 게이트가 아직 통과되지 않았다.** §1.4의 사용자/ARC-00/공동 승인이 없다.
   `docs/OPENCODE_SESSION_SYSTEM.md:176-186`, `docs/OPENCODE_SESSION_SYSTEM.md:452`.

> 위 1~6은 **현재 상태에 대한 사실**이다. "회수 기능이 불필요하다"는 새로운 측정 결론이
> 아니다. §5.2의 근거가 모이면 재평가할 수 있다.

### 5.2 착수 전 필요한 workload / bench 근거 목록 (요구사항 — 미측정)

아래는 **요구사항**이며, 현재 이 저장소에 해당 측정이 있다는 주장이 아니다.

| # | 필요한 근거 | 왜 필요한가 | 현재 상태(근거) |
|---|---|---|---|
| 1 | 장기 실행 embed/REPL/서버 워크로드의 RSS 시계열 | D-093 §6의 "누적 예상"을 정량화 | Un heap/RSS 측정 API 없음 (`scripts/bench.ps1:1108-1109`, `scripts/bench.ps1:1209`) |
| 2 | 순환 참조(TD-22/TD-09)의 bytes/op 누적률 | "유계 누수"가 실제로 유계인지 확인 | 계약으로만 분류됨 (`docs/project/DECISIONS.md:1315-1316`, `docs/project/TECHNICAL_DEBT.md:28`) |
| 3 | NRT arena growth 실측: `FIELD_ARENA`, `INT_LIST_ARENA`, `INT_DICT_ARENA` | "allocator pressure가 유의미하지 않음"을 재검증 | 각 arena는 정의만 있음 (`rust/nrt/src/class.rs:277-278`, `rust/src/runtime/int_list.rs:302`, `rust/src/runtime/int_dict.rs:80`) |
| 4 | bound-method / lambda escape 회귀 게이트 결과 | `Weak` 승격이 의미론을 보존하는지 | 기존 게이트 기준만 존재 (`docs/project/DECISIONS.md:1333-1336`) |
| 5 | JIT raw receiver pin 스트레스 + bail 경로 검증 | UAF 없음을 증명 | raw 참조 경로는 있으나 pin 설계 없음 (`rust/src/runtime/obj.rs:492`, `rust/src/jit_bc.rs:2203-2223`) |
| 6 | `Send` 재검증 근거 (동시 실행 중 clear 금지 증명) | `unsafe impl Send` 유지 근거 확인 | 현 근거는 "실행 중 native code 미해제" (`docs/spec/ARCHITECTURE.md:172-175`, `rust/src/jit_cache.rs:104`) |
| 7 | ABI 호환 매트릭스: `unrt_*` u64 심볼 ↔ natcode 선언 1:1 | C ABI 파괴 여부 판정 | 1:1 유지가 불변 조건 (`docs/OPENCODE_SESSION_SYSTEM.md:522`) |
| 8 | 회수 기능의 비용/이득 재측정 | D-093 §1 판정을 reversed할 근거 | 기존 판정만 있음 (`docs/project/DECISIONS.md:1310-1311`) |

**권고:** 위 1~3의 측정 인프라가 먼저 필요하다. 현재 하네스는 Un의 heap/RSS를 측정하지 못하므로
(`scripts/bench.ps1:1108-1109`), 착수 게이트를 "측정 추가 → 판정 → 승인 → 구현" 순으로 둔다.

---

## 6. 범위 및 미실측 명시

- 이 문서는 **조사 + 초안**이며 코드 변경, 테스트 실행, 커밋을 포함하지 않는다.
- 실행한 검증: 없음. 따라서 "게이트 통과"를 주장하지 않는다(운영 규칙
  `docs/OPENCODE_SESSION_SYSTEM.md:41`, `docs/OPENCODE_SESSION_SYSTEM.md:805`).
- 이 문서에 **새로 측정한 수치는 없다.** 인용된 숫자(64 FIFO, 0..16383, 4개 경계 등)는 모두
  위 `path:line`의 기존 문서/코드에서 가져온 것이다.
- §1.3/§2.2/§3.3/§4.3의 "제안"은 승인 전에는 **현재 계약이 아니다.** 승인 게이트는 §1.4.
