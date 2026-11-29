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

- 측정 일시: 2026-11-29 08:51:47 +09:00
- ENV|un|os=Un 0.1.0|plat=windows|arch=X64|cpu=16|64=true|depth=1000
- ENV|node|os=Windows 10 Home|plat=win32|arch=x64|cpu=16|64=true|model=AMD Ryzen 7 9800X3D 8-Core Processor           
- ENV|python|os=Windows-10-10.0.19045-SP0|plat=win32|arch=AMD64|cpu=16|64=True|impl=CPython|version=3.13.17
- ENV|un_commit|1452307
- 측정 커밋: 1452307
- Un 실행 파일: `rust\target\release\un.exe` (UV_JIT=0은 VM, 기본은 JIT)

## 3. Executive Summary

- Un JIT은 Python보다 기하평균 **3.638x 빠르다**.
- Un JIT은 Node.js보다 기하평균 **18.753x 느리다**.
- Un VM은 Python보다 기하평균 **2.395x 느리다**.
- Un VM은 Node.js보다 기하평균 **163.348x 느리다**.
- Python은 Node.js보다 기하평균 **68.215x 느리다**.
- Un VM은 순수 인터프리터라 Int 루프 구간에서 JIT보다 수백 배 느리다. JIT 범위(IntVec/IntDict/class-method intrinsic)를 벗어나면 VM과 동일하게 인터프리터로 실행되어 두 값은 같아진다.

### 기하평균 요약

| 지표 (기하평균) | 값 | 해석 |
|---|---|---|
| Un JIT / Python | 3.638x | >1 = Un이 빠름 |
| Un JIT / Node.js | 0.053x  | >1 = Un이 빠름 |
| Un VM / Python | 0.418x | >1 = Un이 빠름 |
| Un VM / Node.js  | 0.006x  | >1 = Un이 빠름 |
| Python / Node.js | 0.015x  | >1 = Python이 빠름 |

## 4. Results (all)

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1010.5413 | 2.9529 | 2.8571 | 3.0221 | 2403.8450 | 9.9946 | 814.062 | 3.385 |
| fib24 | 1 | 139.4262 | 1.9375 | 137.5571 | 0.1342 | 3.3124 | 0.2666 | 1.710 | 0.138 |
| native_fib24 | 1 | 145.5019 | 140.9431 | 131.8771 | 0.1328 | 3.1744 | 0.2684 | 0.023 | 0.002 |
| nested_sum_200 | 40000 | 6.8749 | 0.0182 | 0.0114 | 0.0120 | 15.6760 | 0.0468 | 861.319 | 2.571 |
| qsort500 | 500 | 11.8899 | 0.8634 | 14.7143 | 1.4284 | 0.8737 | 0.0849 | 1.012 | 0.098 |
| mergesort1000 | 1000 | 31.0733 | 1.5401 | 33.1429 | 1.5863 | 2.1738 | 0.0733 | 1.411 | 0.048 |
| rle1994 | 1994 | 5.9792 | 5.4419 | 8.0000 | 4.4151 | 2.5380 | 0.0442 | 0.466 | 0.008 |
| dict5000 | 10000 | 2.6469 | 0.2607 | 2.5714 | 0.6259 | 5.4571 | 0.1799 | 20.932 | 0.690 |
| iter10000 | 30000 | 14.6441 | 14.9390 | 25.5714 | 2.1321 | 4.6739 | 0.1787 | 0.313 | 0.012 |
| math10000 | 10000 | 14.0600 | 0.0282 | 0.0257 | 0.0261 | 4.7135 | 0.0625 | 167.145 | 2.216 |
| class1000 | 1000 | 2.7640 | 0.6050 | 2.0057 | 0.2574 | 1.2945 | 0.0061 | 2.140 | 0.010 |
| sieve30000 | 30000 | 39.0226 | 2.4767 | 43.0000 | 3.8424 | 14.7601 | 0.2232 | 5.960 | 0.090 |
| matrix48 | 110592 | 45.2422 | 11.5944 | 46.0000 | 11.0866 | 22.2073 | 0.1845 | 1.915 | 0.016 |
| sin20000 | 20000 | 16.4003 | 0.5398 | 0.5571 | 0.5548 | 5.6837 | 0.1589 | 10.529 | 0.294 |
| call200000 | 200000 | 203.3056 | 0.6854 | 156.8014 | 0.7503 | 142.0747 | 4.0119 | 207.287 | 5.853 |
| regex6000 | 6000 | 1.2144 | 1.4670 | 1.2857 | 1.4771 | 2.7174 | 0.0805 | 1.852 | 0.055 |
| str_unicode | 2000 | 3.6921 | 3.5889 | 3.8571 | 1.1466 | 2.4028 | 0.1851 | 0.670 | 0.052 |
| except10000 | 10000 | 3.6415 | 0.0264 | 0.0000 | 0.0243 | 3.3199 | 0.0214 | 125.754 | 0.811 |
| match20000 | 20000 | 30.0506 | 30.7414 | 21.8571 | 0.0309 | 10.5866 | 0.0478 | 0.344 | 0.002 |
| closure20000 | 20000 | 20.0392 | 21.2505 | 22.5714 | 1.2634 | 7.5484 | 0.0286 | 0.355 | 0.001 |
| inherit1000 | 1000 | 1.9782 | 1.9253 | 2.1429 | 0.4260 | 0.9656 | 0.0180 | 0.502 | 0.009 |
| set5000 | 5000 | 4.9648 | 4.7637 | 8.7143 | 0.8216 | 1.8370 | 0.0331 | 0.386 | 0.007 |
| enum10000 | 10000 | 6.9895 | 7.2235 | 7.2857 | 0.6591 | 4.9173 | 0.0123 | 0.681 | 0.002 |
| modimport2000 | 2000 | 0.3816 | 0.0051 | 0.0000 | 0.0030 | 0.3347 | 0.0027 | 65.627 | 0.529 |
| nanbox20000 | 20000 | 12.6141 | 12.2956 | 0.0000 | 0.0309 | 7.4495 | 0.0165 | 0.606 | 0.001 |
| dict_str5000 | 10000 | 5.5508 | 5.6776 | 5.7143 | 1.4067 | N/A | N/A | N/A | N/A |
| bytes_ops | 10000 | 14.2982 | 13.4825 | 12.7143 | 1.8123 | N/A | N/A | N/A | N/A |
| slice_ops | 4000 | 4.5120 | 4.4733 | 4.4286 | 1.3207 | N/A | N/A | N/A | N/A |

## 5. Basic operations

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1010.5413 | 2.9529 | 2.8571 | 3.0221 | 2403.8450 | 9.9946 | 814.062 | 3.385 |

## 6. Control flow

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| nested_sum_200 | 40000 | 6.8749 | 0.0182 | 0.0114 | 0.0120 | 15.6760 | 0.0468 | 861.319 | 2.571 |
| sieve30000 | 30000 | 39.0226 | 2.4767 | 43.0000 | 3.8424 | 14.7601 | 0.2232 | 5.960 | 0.090 |

## 7. Function calls

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| call200000 | 200000 | 203.3056 | 0.6854 | 156.8014 | 0.7503 | 142.0747 | 4.0119 | 207.287 | 5.853 |
| fib24 | 1 | 139.4262 | 1.9375 | 137.5571 | 0.1342 | 3.3124 | 0.2666 | 1.710 | 0.138 |

## 8. Collections

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| dict5000 | 10000 | 2.6469 | 0.2607 | 2.5714 | 0.6259 | 5.4571 | 0.1799 | 20.932 | 0.690 |
| class1000 | 1000 | 2.7640 | 0.6050 | 2.0057 | 0.2574 | 1.2945 | 0.0061 | 2.140 | 0.010 |
| rle1994 | 1994 | 5.9792 | 5.4419 | 8.0000 | 4.4151 | 2.5380 | 0.0442 | 0.466 | 0.008 |

## 9. Algorithms

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| qsort500 | 500 | 11.8899 | 0.8634 | 14.7143 | 1.4284 | 0.8737 | 0.0849 | 1.012 | 0.098 |
| mergesort1000 | 1000 | 31.0733 | 1.5401 | 33.1429 | 1.5863 | 2.1738 | 0.0733 | 1.411 | 0.048 |
| matrix48 | 110592 | 45.2422 | 11.5944 | 46.0000 | 11.0866 | 22.2073 | 0.1845 | 1.915 | 0.016 |
| math10000 | 10000 | 14.0600 | 0.0282 | 0.0257 | 0.0261 | 4.7135 | 0.0625 | 167.145 | 2.216 |
| sin20000 | 20000 | 16.4003 | 0.5398 | 0.5571 | 0.5548 | 5.6837 | 0.1589 | 10.529 | 0.294 |
| regex6000 | 6000 | 1.2144 | 1.4670 | 1.2857 | 1.4771 | 2.7174 | 0.0805 | 1.852 | 0.055 |
| iter10000 | 30000 | 14.6441 | 14.9390 | 25.5714 | 2.1321 | 4.6739 | 0.1787 | 0.313 | 0.012 |

## 10. Runtime & Memory

Un에는 힙 메모리 측정 API가 없어서 VM/JIT의 heap 사용량은 측정하지 못한다. Node와 Python은
인터프리터 heap(heapUsed / tracemalloc)만 측정하며 RSS는 아니다.

| Benchmark | Node heap delta (MB) | Python heap delta (MB) |
|---|---:|---:|
| int_ops | 0.726 | 0.000 |
| fib24 | 0.637 | 0.000 |
| native_fib24 | 0.876 | 0.000 |
| nested_sum_200 | 0.738 | 0.000 |
| qsort500 | 0.131 | 0.007 |
| mergesort1000 | 0.301 | 0.015 |
| rle1994 | 1.208 | 0.000 |
| dict5000 | 1.130 | 0.000 |
| iter10000 | 0.533 | 0.001 |
| math10000 | 0.878 | 0.000 |
| class1000 | 0.437 | 0.000 |
| sieve30000 | 1.732 | 0.000 |
| matrix48 | 1.178 | 0.000 |
| sin20000 | 0.896 | 0.000 |
| call200000 | 0.902 | 0.000 |
| regex6000 | 1.358 | 0.000 |
| str_unicode | 1.399 | 0.000 |
| except10000 | 0.721 | 0.000 |
| match20000 | 1.131 | 0.000 |
| closure20000 | 0.749 | 0.000 |
| inherit1000 | -0.279 | 0.000 |
| set5000 | 1.151 | 0.000 |
| enum10000 | 0.731 | 0.000 |
| modimport2000 | 0.290 | 0.000 |
| nanbox20000 | 0.631 | 0.000 |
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

- 전반적으로 Un JIT은 Python보다 기하평균 **3.638x 빠르다**.
- 전반적으로 Un JIT은 Node.js보다 기하평균 **18.753배 느리다**.
- Int 루프로 이루어진 구간은 Native로 컴파일된다: int_ops는 Python보다 814.062x, call200000은 207.287x(Int 함수의 native 직접 호출), nested_sum_200은 861.319x 빠르다.
- Node.js와 비교해서도 Int 루프 구간의 Un JIT은 강하다: int_ops 3.385x, call200000 5.853x, nested_sum_200 2.571x (1보다 크면 Un이 빠름).
- 아직 인터프리터로 실행되는 구간: 고차 함수·클로저(qsort500), 문자열/정규식, 객체 메서드 다발, math10000/sin20000(math 내재 함수, JIT 범위 밖).
- Node가 강한 지점: 문자열/정규식/리스트 기반 정렬/객체 메서드, V8 JIT으로 웜업된 호출 경로.
- Un VM은 순수 인터프리터 실행이라 모든 구간에서 JIT보다 크게 느리다. JIT과 VM의 차이는 위 합성 벤치에서 직접 확인된다.

## 14. Performance Regression

측정 편차는 크지 않지만 기계 상태에 좌우된다. 10% 초과 증가만 회귀로 표시한다.
비교 기준: bench\results\20261129-075750\results.csv (다른 실행).

| Benchmark | 언어 | 변화 | 판정 |
|---|---|---|---|
| int_ops | unjit | +2.3% | 보통 |
| int_ops | compile | +0.0% | 보통 |
| int_ops | build | -1.0% | 보통 |
| int_ops | python | -2.2% | 보통 |
| int_ops | node | -0.4% | 보통 |
| fib24 | unjit | -1.6% | 보통 |
| fib24 | compile | +7.2% | 보통 |
| fib24 | build | -0.3% | 보통 |
| fib24 | python | +6.0% | 보통 |
| fib24 | node | -1.0% | 보통 |
| native_fib24 | unjit | +0.3% | 보통 |
| native_fib24 | compile | -3.4% | 보통 |
| native_fib24 | build | +1.2% | 보통 |
| native_fib24 | python | +0.4% | 보통 |
| native_fib24 | node | +0.0% | 보통 |
| nested_sum_200 | unjit | -0.5% | 보통 |
| nested_sum_200 | compile | +0.0% | 보통 |
| nested_sum_200 | build | +2.8% | 보통 |
| nested_sum_200 | python | -2.5% | 보통 |
| nested_sum_200 | node | +99.1% | 회귀 |
| qsort500 | unjit | -0.5% | 보통 |
| qsort500 | compile | +1.0% | 보통 |
| qsort500 | build | +1.6% | 보통 |
| qsort500 | python | +2.2% | 보통 |
| qsort500 | node | +1.7% | 보통 |
| mergesort1000 | unjit | -0.5% | 보통 |
| mergesort1000 | compile | +1.8% | 보통 |
| mergesort1000 | build | -0.3% | 보통 |
| mergesort1000 | python | -1.5% | 보통 |
| mergesort1000 | node | +6.9% | 보통 |
| rle1994 | unjit | +5.2% | 보통 |
| rle1994 | compile | -3.4% | 보통 |
| rle1994 | build | +3.1% | 보통 |
| rle1994 | python | +9.0% | 보통 |
| rle1994 | node | +2.6% | 보통 |
| dict5000 | unjit | -0.2% | 보통 |
| dict5000 | compile | +0.0% | 보통 |
| dict5000 | build | +4.0% | 보통 |
| dict5000 | python | +3.7% | 보통 |
| dict5000 | node | +51.7% | 회귀 |
| iter10000 | unjit | -3.9% | 보통 |
| iter10000 | compile | -0.6% | 보통 |
| iter10000 | build | +0.8% | 보통 |
| iter10000 | python | +3.1% | 보통 |
| iter10000 | node | +25.4% | 회귀 |
| math10000 | unjit | +0.7% | 보통 |
| math10000 | compile | +0.0% | 보통 |
| math10000 | build | +1.8% | 보통 |
| math10000 | python | +4.9% | 보통 |
| math10000 | node | -0.6% | 보통 |
| class1000 | unjit | +0.3% | 보통 |
| class1000 | compile | -0.5% | 보통 |
| class1000 | build | -5.4% | 보통 |
| class1000 | python | +0.1% | 보통 |
| class1000 | node | +19.6% | 회귀 |
| sieve30000 | unjit | -1.3% | 보통 |
| sieve30000 | compile | -2.0% | 보통 |
| sieve30000 | build | -0.1% | 보통 |
| sieve30000 | python | +2.0% | 보통 |
| sieve30000 | node | +4.2% | 보통 |
| matrix48 | unjit | -2.0% | 보통 |
| matrix48 | compile | -3.6% | 보통 |
| matrix48 | build | -0.5% | 보통 |
| matrix48 | python | +1.2% | 보통 |
| matrix48 | node | -17.0% | 개선 |
| sin20000 | unjit | -2.0% | 보통 |
| sin20000 | compile | +0.8% | 보통 |
| sin20000 | build | +0.0% | 보통 |
| sin20000 | python | +0.6% | 보통 |
| sin20000 | node | +3.1% | 보통 |
| call200000 | unjit | +0.0% | 보통 |
| call200000 | compile | +1.1% | 보통 |
| call200000 | build | +0.1% | 보통 |
| call200000 | python | +1.4% | 보통 |
| call200000 | node | +4.6% | 보통 |
| regex6000 | unjit | +20.6% | 회귀 |
| regex6000 | compile | +0.0% | 보통 |
| regex6000 | build | +3.0% | 보통 |
| regex6000 | python | -1.7% | 보통 |
| regex6000 | node | -3.7% | 보통 |
| str_unicode | unjit | -0.4% | 보통 |
| str_unicode | compile | -20.6% | 개선 |
| str_unicode | build | +2.3% | 보통 |
| str_unicode | python | +4.4% | 보통 |
| str_unicode | node | -16.1% | 개선 |
| except10000 | unjit | +0.0% | 보통 |
| except10000 | build | -1.2% | 보통 |
| except10000 | python | +0.2% | 보통 |
| except10000 | node | -1.4% | 보통 |
| match20000 | unjit | -1.1% | 보통 |
| match20000 | compile | +4.1% | 보통 |
| match20000 | build | +0.0% | 보통 |
| match20000 | python | +6.5% | 보통 |
| match20000 | node | -10.2% | 개선 |
| closure20000 | unjit | +2.2% | 보통 |
| closure20000 | compile | +9.0% | 보통 |
| closure20000 | build | +4.2% | 보통 |
| closure20000 | python | -3.1% | 보통 |
| closure20000 | node | +1.8% | 보통 |
| inherit1000 | unjit | -1.8% | 보통 |
| inherit1000 | compile | +0.0% | 보통 |
| inherit1000 | build | -0.6% | 보통 |
| inherit1000 | python | -1.7% | 보통 |
| inherit1000 | node | +87.5% | 회귀 |
| set5000 | unjit | -3.4% | 보통 |
| set5000 | compile | +3.4% | 보통 |
| set5000 | build | -80.6% | 개선 |
| set5000 | python | +2.4% | 보통 |
| set5000 | node | -21.7% | 개선 |
| enum10000 | unjit | +3.2% | 보통 |
| enum10000 | compile | +0.0% | 보통 |
| enum10000 | build | +0.1% | 보통 |
| enum10000 | python | -0.6% | 보통 |
| enum10000 | node | -0.8% | 보통 |
| modimport2000 | unjit | +13.3% | 회귀 |
| modimport2000 | build | -4.5% | 보통 |
| modimport2000 | python | -2.0% | 보통 |
| modimport2000 | node | +0.0% | 보통 |
| nanbox20000 | unjit | -1.0% | 보통 |
| nanbox20000 | build | -0.5% | 보통 |
| nanbox20000 | python | +0.2% | 보통 |
| nanbox20000 | node | +0.0% | 보통 |
| dict_str5000 | unjit | +4.5% | 보통 |
| dict_str5000 | compile | +0.0% | 보통 |
| dict_str5000 | build | +6.1% | 보통 |
| bytes_ops | unjit | -1.6% | 보통 |
| bytes_ops | compile | +7.2% | 보통 |
| bytes_ops | build | -1.3% | 보통 |
| slice_ops | unjit | +3.1% | 보통 |
| slice_ops | compile | +0.0% | 보통 |
| slice_ops | build | +0.7% | 보통 |

## 15. Historical Comparison

이전 결과(20261129-075750) 대비 10% 초과 변동 항목은 §14의 판정 열(회귀/개선)과 같으므로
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

