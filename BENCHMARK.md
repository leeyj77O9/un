# BENCHMARK.md

Un 벤치마크 결과입니다. 실행: `scripts\bench.ps1 -Group all -Report` (Windows)

## 1. Benchmark Overview

Un(Rust 바이트코드 컴파일러 + 레지스터 VM + Cranelift JIT)을 CPython 3.13과 Node.js 26과
비교하기 위한 벤치마크다. 각 테스트는 bench/<name>.un, bench/node/<name>.mjs,
bench/python/<name>.py의 세 파일이 **같은 알고리즘, 같은 입력, 같은 검증**을 공유한다.

| 노드 | 내용 |
|---|---|
| 측정 언어 | Un VM (UV_JIT=0), Un JIT(기본), Compile Mode(un native), standalone exe(un build), CPython, Node.js |
| 측정 방식 | 언어 3레인: 워밍업 2회 → reps=7회 / Compile: 자체 타이밍 1회 / Exe: 워밍업 1회 + 7회, Median 비교 |
| 저장 위치 | bench/results/<timestamp>/results.csv, results.json, results.md |
| 보고서 | 이 문서(BENCHMARK.md)은 -Report로 자동 생성된다 |
| 비교 지표 | 중앙값, 종합은 기하평균(∏ rᵢ^(1/n)) |

## 2. Environment

- 측정 일시: 2026-11-28 17:42:43 +09:00
- ENV|un|os=Un 0.1.0|plat=windows|arch=X64|cpu=16|64=true|depth=1000
- ENV|node|os=Windows 10 Home|plat=win32|arch=x64|cpu=16|64=true|model=AMD Ryzen 7 9800X3D 8-Core Processor           
- ENV|python|os=Windows-10-10.0.19045-SP0|plat=win32|arch=AMD64|cpu=16|64=True|impl=CPython|version=3.13.17
- ENV|un_commit|704ddbb
- 측정 커밋: 704ddbb
- Un 실행 파일: `rust\target\release\un.exe` (UV_JIT=0은 VM, 기본은 JIT)

## 3. Executive Summary

- Un JIT은 Python보다 기하평균 **3.576x 빠르다**.
- Un JIT은 Node.js보다 기하평균 **18.865x 느리다**.
- Un VM은 Python보다 기하평균 **2.423x 느리다**.
- Un VM은 Node.js보다 기하평균 **163.443x 느리다**.
- Python은 Node.js보다 기하평균 **67.453x 느리다**.
- Un VM은 순수 인터프리터라 Int 루프 구간에서 JIT보다 수백 배 느리다. JIT 범위(IntVec/IntDict/class-method intrinsic)를 벗어나면 VM과 동일하게 인터프리터로 실행되어 두 값은 같아진다.

### 기하평균 요약

| 지표 (기하평균) | 값 | 해석 |
|---|---|---|
| Un JIT / Python | 3.576x | >1 = Un이 빠름 |
| Un JIT / Node.js | 0.053x  | >1 = Un이 빠름 |
| Un VM / Python | 0.413x | >1 = Un이 빠름 |
| Un VM / Node.js  | 0.006x  | >1 = Un이 빠름 |
| Python / Node.js | 0.015x  | >1 = Python이 빠름 |

## 4. Results (all)

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1005.8058 | 2.8603 | 3.0000 | 2.9827 | 2427.0175 | 9.6472 | 848.519 | 3.373 |
| fib24 | 1 | 140.5609 | 1.9337 | 138.3371 | 0.1314 | 3.1784 | 0.2683 | 1.644 | 0.139 |
| native_fib24 | 1 | 136.5263 | 142.8247 | 131.4386 | 0.1310 | 3.1671 | 0.2673 | 0.022 | 0.002 |
| nested_sum_200 | 40000 | 6.8642 | 0.0181 | 0.0114 | 0.0122 | 16.1998 | 0.0238 | 895.017 | 1.315 |
| qsort500 | 500 | 12.4058 | 0.8536 | 15.1429 | 1.4076 | 0.8838 | 0.0873 | 1.035 | 0.102 |
| mergesort1000 | 1000 | 31.6608 | 1.5106 | 32.4286 | 1.5854 | 2.1172 | 0.1048 | 1.402 | 0.069 |
| rle1994 | 1994 | 5.4106 | 5.3589 | 7.8571 | 4.3706 | 2.5662 | 0.0345 | 0.479 | 0.006 |
| dict5000 | 10000 | 2.4896 | 0.2605 | 2.4286 | 0.6523 | 5.5331 | 0.1534 | 21.240 | 0.589 |
| iter10000 | 30000 | 15.3342 | 18.6190 | 26.4286 | 2.0350 | 4.5913 | 0.2040 | 0.247 | 0.011 |
| math10000 | 10000 | 13.8807 | 0.0267 | 0.0243 | 0.0247 | 4.5358 | 0.0628 | 169.880 | 2.352 |
| class1000 | 1000 | 2.7585 | 0.6061 | 1.9500 | 0.2639 | 1.2818 | 0.0101 | 2.115 | 0.017 |
| sieve30000 | 30000 | 38.2651 | 2.4865 | 42.8571 | 3.8659 | 14.2659 | 0.2142 | 5.737 | 0.086 |
| matrix48 | 110592 | 45.4478 | 11.3469 | 44.4286 | 11.1704 | 22.0433 | 0.2136 | 1.943 | 0.019 |
| sin20000 | 20000 | 16.2487 | 0.5383 | 0.5586 | 0.5531 | 5.6539 | 0.1530 | 10.503 | 0.284 |
| call200000 | 200000 | 209.8966 | 0.6850 | 158.6114 | 8.3416 | 137.2378 | 3.8158 | 200.347 | 5.571 |
| regex6000 | 6000 | 1.4641 | 1.4381 | 1.1429 | 1.5227 | 2.7170 | 0.0983 | 1.889 | 0.068 |
| str_unicode | 2000 | 3.9407 | 4.0128 | 4.0000 | 1.1353 | 2.2999 | 0.1865 | 0.573 | 0.046 |
| except10000 | 10000 | 3.6673 | 0.0265 | 0.0000 | 0.0246 | 3.4359 | 0.0217 | 129.657 | 0.819 |
| match20000 | 20000 | 28.8367 | 32.1570 | 21.2857 | 0.8599 | 10.0809 | 0.0625 | 0.313 | 0.002 |
| closure20000 | 20000 | 20.4250 | 21.1652 | 21.4286 | 2.0024 | 7.3419 | 0.0286 | 0.347 | 0.001 |
| inherit1000 | 1000 | 1.8822 | 1.9991 | 2.0000 | 0.4259 | 0.9642 | 0.0105 | 0.482 | 0.005 |
| set5000 | 5000 | 4.8525 | 4.7610 | 8.4286 | 4.2404 | 1.7557 | 0.0369 | 0.369 | 0.008 |
| enum10000 | 10000 | 7.0023 | 6.9964 | 7.0000 | 0.6066 | 4.7385 | 0.0124 | 0.677 | 0.002 |
| modimport2000 | 2000 | 0.3769 | 0.0045 | 0.0000 | 0.0031 | 0.3264 | 0.0026 | 72.533 | 0.578 |
| nanbox20000 | 20000 | 11.8878 | 12.5032 | 0.0000 | 0.0309 | 7.5248 | 0.0165 | 0.602 | 0.001 |
| dict_str5000 | 10000 | 5.8031 | 5.4531 | 5.7143 | 1.3466 | N/A | N/A | N/A | N/A |
| bytes_ops | 10000 | 13.6364 | 13.9358 | 11.8571 | 1.8033 | N/A | N/A | N/A | N/A |
| slice_ops | 4000 | 4.3741 | 4.3204 | 4.5714 | 1.3186 | N/A | N/A | N/A | N/A |

## 5. Basic operations

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1005.8058 | 2.8603 | 3.0000 | 2.9827 | 2427.0175 | 9.6472 | 848.519 | 3.373 |

## 6. Control flow

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| nested_sum_200 | 40000 | 6.8642 | 0.0181 | 0.0114 | 0.0122 | 16.1998 | 0.0238 | 895.017 | 1.315 |
| sieve30000 | 30000 | 38.2651 | 2.4865 | 42.8571 | 3.8659 | 14.2659 | 0.2142 | 5.737 | 0.086 |

## 7. Function calls

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| call200000 | 200000 | 209.8966 | 0.6850 | 158.6114 | 8.3416 | 137.2378 | 3.8158 | 200.347 | 5.571 |
| fib24 | 1 | 140.5609 | 1.9337 | 138.3371 | 0.1314 | 3.1784 | 0.2683 | 1.644 | 0.139 |

## 8. Collections

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| dict5000 | 10000 | 2.4896 | 0.2605 | 2.4286 | 0.6523 | 5.5331 | 0.1534 | 21.240 | 0.589 |
| class1000 | 1000 | 2.7585 | 0.6061 | 1.9500 | 0.2639 | 1.2818 | 0.0101 | 2.115 | 0.017 |
| rle1994 | 1994 | 5.4106 | 5.3589 | 7.8571 | 4.3706 | 2.5662 | 0.0345 | 0.479 | 0.006 |

## 9. Algorithms

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| qsort500 | 500 | 12.4058 | 0.8536 | 15.1429 | 1.4076 | 0.8838 | 0.0873 | 1.035 | 0.102 |
| mergesort1000 | 1000 | 31.6608 | 1.5106 | 32.4286 | 1.5854 | 2.1172 | 0.1048 | 1.402 | 0.069 |
| matrix48 | 110592 | 45.4478 | 11.3469 | 44.4286 | 11.1704 | 22.0433 | 0.2136 | 1.943 | 0.019 |
| math10000 | 10000 | 13.8807 | 0.0267 | 0.0243 | 0.0247 | 4.5358 | 0.0628 | 169.880 | 2.352 |
| sin20000 | 20000 | 16.2487 | 0.5383 | 0.5586 | 0.5531 | 5.6539 | 0.1530 | 10.503 | 0.284 |
| regex6000 | 6000 | 1.4641 | 1.4381 | 1.1429 | 1.5227 | 2.7170 | 0.0983 | 1.889 | 0.068 |
| iter10000 | 30000 | 15.3342 | 18.6190 | 26.4286 | 2.0350 | 4.5913 | 0.2040 | 0.247 | 0.011 |

## 10. Runtime & Memory

Un에는 힙 메모리 측정 API가 없어서 VM/JIT의 heap 사용량은 측정하지 못한다. Node와 Python은
인터프리터 heap(heapUsed / tracemalloc)만 측정하며 RSS는 아니다.

| Benchmark | Node heap delta (MB) | Python heap delta (MB) |
|---|---:|---:|
| int_ops | 0.723 | 0.000 |
| fib24 | 0.731 | 0.000 |
| native_fib24 | 0.938 | 0.000 |
| nested_sum_200 | 0.738 | 0.000 |
| qsort500 | 0.175 | 0.007 |
| mergesort1000 | 0.258 | 0.015 |
| rle1994 | 1.169 | 0.000 |
| dict5000 | 1.298 | 0.000 |
| iter10000 | 0.366 | 0.001 |
| math10000 | 0.643 | 0.000 |
| class1000 | 0.292 | 0.000 |
| sieve30000 | 1.705 | 0.000 |
| matrix48 | 1.192 | 0.000 |
| sin20000 | 0.899 | 0.000 |
| call200000 | 0.773 | 0.000 |
| regex6000 | 1.386 | 0.000 |
| str_unicode | 1.393 | 0.000 |
| except10000 | 0.736 | 0.000 |
| match20000 | 1.111 | 0.000 |
| closure20000 | 0.253 | 0.000 |
| inherit1000 | -0.126 | 0.000 |
| set5000 | 0.909 | 0.000 |
| enum10000 | 0.731 | 0.000 |
| modimport2000 | 0.428 | 0.000 |
| nanbox20000 | 0.895 | 0.000 |
| dict_str5000 | N/A | N/A |
| bytes_ops | N/A | N/A |
| slice_ops | N/A | N/A |

## 11. Concurrency

- **N/A** — Un의 pool/go/lock은 단일 스레드 협력형 shim이므로(TD-39)
  진정한 병렬성을 측정할 수 없고, 언어별 동시성 모델이 달라 공정할 비교가 성립하지 않는다.

### Native/Exe 픽스처 상태 (2026-11-28)
- re.find_all/re.split, str.split/to_upper, set.add/contains/in, 중첩 리스트,
  f-string 정수 보간, float //와 %, list[str].add, Slice 대입, lambda func 타입,
  loop-local annotated list, 파생 __init__의 상속 필드 쓰기는 plain core에서
  구현되어 각 픽스처가 원본 알고리즘을 사용한다(기대값 VM/plain 동일 확인).
- modimport2000: exe 레인은 실제 사용자 모듈 import를 사용한다. Compile Mode
  (un native)는 모듈 함수를 core로 등록하지 않아 동일 연산의 로컬 함수를 사용한다.

## 12. Overall Comparison

6레인 전체 결과는 §4 Results (all)과 완전히 같다. 중복 표를 생략하고 §4를 기준으로 사용한다.
원시 통계는 bench/results/<timestamp>/results.json, 요약 차트와 CV/95% CI/이상치는
bench/report.html에서 확인할 수 있다.

## 13. Performance Analysis

- 전반적으로 Un JIT은 Python보다 기하평균 **3.576x 빠르다**.
- 전반적으로 Un JIT은 Node.js보다 기하평균 **18.865배 느리다**.
- Int 루프로 이루어진 구간은 Native로 컴파일된다: int_ops는 Python보다 848.519x, call200000은 200.347x(Int 함수의 native 직접 호출), nested_sum_200은 895.017x 빠르다.
- Node.js와 비교해서도 Int 루프 구간의 Un JIT은 강하다: int_ops 3.373x, call200000 5.571x, nested_sum_200 1.315x (1보다 크면 Un이 빠름).
- 아직 인터프리터로 실행되는 구간: 고차 함수·클로저(qsort500), 문자열/정규식, 객체 메서드 다발, math10000/sin20000(math 내재 함수, JIT 범위 밖).
- Node가 강한 지점: 문자열/정규식/리스트 기반 정렬/객체 메서드, V8 JIT으로 웜업된 호출 경로.
- Un VM은 순수 인터프리터 실행이라 모든 구간에서 JIT보다 크게 느리다. JIT과 VM의 차이는 위 합성 벤치에서 직접 확인된다.

## 14. Performance Regression

측정 편차는 크지 않지만 기계 상태에 좌우된다. 10% 초과 증가만 회귀로 표시한다.
비교 기준: bench\results\20261128-171617\results.csv (다른 실행).

| Benchmark | 언어 | 변화 | 판정 |
|---|---|---|---|
| int_ops | unjit | -0.2% | 보통 |
| int_ops | compile | +5.0% | 보통 |
| int_ops | build | +3.4% | 보통 |
| int_ops | python | +1.4% | 보통 |
| int_ops | node | +0.5% | 보통 |
| fib24 | unjit | -0.1% | 보통 |
| fib24 | compile | +7.3% | 보통 |
| fib24 | build | -3.6% | 보통 |
| fib24 | python | -2.5% | 보통 |
| fib24 | node | +0.1% | 보통 |
| native_fib24 | unjit | +2.4% | 보통 |
| native_fib24 | compile | -0.4% | 보통 |
| native_fib24 | build | -3.6% | 보통 |
| native_fib24 | python | -5.4% | 보통 |
| native_fib24 | node | -0.1% | 보통 |
| nested_sum_200 | unjit | -0.5% | 보통 |
| nested_sum_200 | compile | -11.1% | 개선 |
| nested_sum_200 | build | +4.0% | 보통 |
| nested_sum_200 | python | -0.3% | 보통 |
| nested_sum_200 | node | -49.5% | 개선 |
| qsort500 | unjit | -0.3% | 보통 |
| qsort500 | compile | +3.9% | 보통 |
| qsort500 | build | +0.1% | 보통 |
| qsort500 | python | +1.4% | 보통 |
| qsort500 | node | +3.7% | 보통 |
| mergesort1000 | unjit | +0.4% | 보통 |
| mergesort1000 | compile | -0.9% | 보통 |
| mergesort1000 | build | +0.1% | 보통 |
| mergesort1000 | python | -4.4% | 보통 |
| mergesort1000 | node | +14.5% | 회귀 |
| rle1994 | unjit | -1.0% | 보통 |
| rle1994 | compile | -5.2% | 보통 |
| rle1994 | build | +2.3% | 보통 |
| rle1994 | python | +1.5% | 보통 |
| rle1994 | node | -32.4% | 개선 |
| dict5000 | unjit | -0.1% | 보통 |
| dict5000 | compile | -5.6% | 보통 |
| dict5000 | build | +7.2% | 보통 |
| dict5000 | python | -0.8% | 보통 |
| dict5000 | node | +16.4% | 회귀 |
| iter10000 | unjit | +22.4% | 회귀 |
| iter10000 | compile | +1.1% | 보통 |
| iter10000 | build | -5.2% | 보통 |
| iter10000 | python | -5.1% | 보통 |
| iter10000 | node | +2.1% | 보통 |
| math10000 | unjit | -0.7% | 보통 |
| math10000 | compile | +0.0% | 보통 |
| math10000 | build | -4.4% | 보통 |
| math10000 | python | +3.0% | 보통 |
| math10000 | node | -0.2% | 보통 |
| class1000 | unjit | +2.0% | 보통 |
| class1000 | compile | -1.7% | 보통 |
| class1000 | build | -3.8% | 보통 |
| class1000 | python | -0.1% | 보통 |
| class1000 | node | +83.6% | 회귀 |
| sieve30000 | unjit | -6.1% | 보통 |
| sieve30000 | compile | -5.1% | 보통 |
| sieve30000 | build | -0.6% | 보통 |
| sieve30000 | python | -3.1% | 보통 |
| sieve30000 | node | +5.5% | 보통 |
| matrix48 | unjit | +0.0% | 보통 |
| matrix48 | compile | -2.2% | 보통 |
| matrix48 | build | +4.3% | 보통 |
| matrix48 | python | -0.4% | 보통 |
| matrix48 | node | +3.0% | 보통 |
| sin20000 | unjit | -0.9% | 보통 |
| sin20000 | compile | +2.9% | 보통 |
| sin20000 | build | -0.5% | 보통 |
| sin20000 | python | -0.7% | 보통 |
| sin20000 | node | +1.3% | 보통 |
| call200000 | unjit | -0.4% | 보통 |
| call200000 | compile | +2.3% | 보통 |
| call200000 | build | -1.5% | 보통 |
| call200000 | python | -4.6% | 보통 |
| call200000 | node | -4.0% | 보통 |
| regex6000 | unjit | +12.6% | 회귀 |
| regex6000 | compile | -20.0% | 개선 |
| regex6000 | build | +6.1% | 보통 |
| regex6000 | python | +5.1% | 보통 |
| regex6000 | node | -15.4% | 개선 |
| str_unicode | unjit | +4.2% | 보통 |
| str_unicode | compile | +0.0% | 보통 |
| str_unicode | build | -0.6% | 보통 |
| str_unicode | python | -3.6% | 보통 |
| str_unicode | node | -0.5% | 보통 |
| except10000 | unjit | +0.4% | 보통 |
| except10000 | build | +0.6% | 보통 |
| except10000 | python | +2.3% | 보통 |
| except10000 | node | +1.4% | 보통 |
| match20000 | unjit | +6.3% | 보통 |
| match20000 | compile | +0.0% | 보통 |
| match20000 | build | +2.0% | 보통 |
| match20000 | python | +3.5% | 보통 |
| match20000 | node | +12.4% | 회귀 |
| closure20000 | unjit | +3.9% | 보통 |
| closure20000 | python | -1.7% | 보통 |
| closure20000 | node | +2.5% | 보통 |
| inherit1000 | unjit | +4.1% | 보통 |
| inherit1000 | compile | +0.0% | 보통 |
| inherit1000 | build | -2.7% | 보통 |
| inherit1000 | python | +1.4% | 보통 |
| inherit1000 | node | -28.6% | 개선 |
| set5000 | unjit | -2.4% | 보통 |
| set5000 | compile | -4.8% | 보통 |
| set5000 | build | +0.6% | 보통 |
| set5000 | python | -2.5% | 보통 |
| set5000 | node | -15.2% | 개선 |
| enum10000 | unjit | -1.8% | 보통 |
| enum10000 | compile | -3.9% | 보통 |
| enum10000 | build | -2.6% | 보통 |
| enum10000 | python | -4.4% | 보통 |
| enum10000 | node | +0.8% | 보통 |
| modimport2000 | unjit | +0.0% | 보통 |
| modimport2000 | build | +0.0% | 보통 |
| modimport2000 | python | -4.2% | 보통 |
| modimport2000 | node | -3.7% | 보통 |
| nanbox20000 | unjit | +3.2% | 보통 |
| nanbox20000 | build | +0.0% | 보통 |
| nanbox20000 | python | +0.0% | 보통 |
| nanbox20000 | node | +0.6% | 보통 |
| dict_str5000 | unjit | -4.4% | 보통 |
| dict_str5000 | compile | +5.3% | 보통 |
| dict_str5000 | build | -3.6% | 보통 |
| bytes_ops | unjit | +2.4% | 보통 |
| bytes_ops | compile | -4.6% | 보통 |
| bytes_ops | build | +2.2% | 보통 |
| slice_ops | unjit | -5.1% | 보통 |
| slice_ops | compile | +3.2% | 보통 |
| slice_ops | build | -0.1% | 보통 |

## 15. Historical Comparison

이전 결과(20261128-171617) 대비 10% 초과 변동 항목은 §14의 판정 열(회귀/개선)과 같으므로
중복 표를 생략한다. 전체 추적은 bench/results/<timestamp>/results.csv, 판정 기준은 §14를 참고.

## 16. Benchmark Methodology

방법론(하네스 프로토콜 BENCH/RESULT/SAMPLE/MEM, warmup/reps, 통계 정의,
회귀 게이트 기준, CSV/JSON 스키마)은 `docs/guides/BENCHMARK_GUIDE.md`가 단일 기준이다.
Compile Mode 재현 노트와 단위 차이는 `docs/compile/COMPILE_BENCHMARK.md`를 참고.

- 재생성: `powershell -NoProfile -ExecutionPolicy Bypass -File scripts\bench.ps1 -Group all -Report`
- 이 문서는 위 -Report 단일 생성기로만 갱신한다(수동 수정 금지).

## 17. Known Limitations

- Un에는 힙 메모리 측정 API가 없다(Node/Python은 tracemalloc/heapUsed 기준 참고치).
- Un의 sys.version()은 `Un <version>`, os.version()은 `<OS family> (Un <version>)`를 반환한다(TD-44 해결, 2026-11-19).
- JIT은 Int 부분집합(IntVec/IntDict/class-method intrinsic)만 native 컴파일하고 나머지는 인터프리터로 정확히 실행한다.
- Python의 시스템 PATH가 broken WindowsApps stub일 수 있다. 이 러너는 경로를 자동 탐지한다.
- Python의 tracemalloc은 Python heap만 잰다. Node의 heapUsed는 V8 heap만 잰다. 둘 다 RSS 비교가 아니다.
- 동시성 모델이 다르므로 동시성 벤치는 측정하지 않는다(TD-39).

