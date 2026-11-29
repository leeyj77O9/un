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

- 측정 일시: 2026-11-30 01:24:11 +09:00
- ENV|un|os=Un 0.1.0|plat=windows|arch=X64|cpu=16|64=true|depth=1000
- ENV|node|os=Windows 10 Home|plat=win32|arch=x64|cpu=16|64=true|model=AMD Ryzen 7 9800X3D 8-Core Processor           
- ENV|python|os=Windows-10-10.0.19045-SP0|plat=win32|arch=AMD64|cpu=16|64=True|impl=CPython|version=3.13.17
- ENV|un_commit|58abe87
- 측정 커밋: 58abe87
- Un 실행 파일: `rust\target\release\un.exe` (UV_JIT=0은 VM, 기본은 JIT)

## 3. Executive Summary

- Un JIT은 Python보다 기하평균 **3.617x 빠르다**.
- Un JIT은 Node.js보다 기하평균 **18.621x 느리다**.
- Un VM은 Python보다 기하평균 **2.424x 느리다**.
- Un VM은 Node.js보다 기하평균 **163.251x 느리다**.
- Python은 Node.js보다 기하평균 **67.356x 느리다**.
- Un VM은 순수 인터프리터라 Int 루프 구간에서 JIT보다 수백 배 느리다. JIT 범위(IntVec/IntDict/class-method intrinsic)를 벗어나면 VM과 동일하게 인터프리터로 실행되어 두 값은 같아진다.

### 기하평균 요약

| 지표 (기하평균) | 값 | 해석 |
|---|---|---|
| Un JIT / Python | 3.617x | >1 = Un이 빠름 |
| Un JIT / Node.js | 0.054x  | >1 = Un이 빠름 |
| Un VM / Python | 0.413x | >1 = Un이 빠름 |
| Un VM / Node.js  | 0.006x  | >1 = Un이 빠름 |
| Python / Node.js | 0.015x  | >1 = Python이 빠름 |

## 4. Results (all)

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1018.3588 | 2.8431 | 2.8571 | 3.0057 | 2397.1411 | 10.2034 | 843.143 | 3.589 |
| fib24 | 1 | 136.2857 | 1.9636 | 128.3386 | 0.1331 | 3.2099 | 0.2689 | 1.635 | 0.137 |
| native_fib24 | 1 | 149.0477 | 128.8533 | 134.7843 | 0.1305 | 3.2068 | 0.2674 | 0.025 | 0.002 |
| nested_sum_200 | 40000 | 6.8657 | 0.0183 | 0.0114 | 0.0116 | 15.9156 | 0.0463 | 869.705 | 2.530 |
| qsort500 | 500 | 11.8868 | 0.8518 | 14.8571 | 1.4296 | 0.8778 | 0.0989 | 1.031 | 0.116 |
| mergesort1000 | 1000 | 30.3127 | 1.5137 | 31.4286 | 1.6866 | 2.1718 | 0.0676 | 1.435 | 0.045 |
| rle1994 | 1994 | 5.3396 | 5.3078 | 8.1429 | 1.9754 | 2.3123 | 0.0408 | 0.436 | 0.008 |
| dict5000 | 10000 | 2.5533 | 0.2619 | 2.4286 | 0.6163 | 5.3979 | 0.1261 | 20.611 | 0.481 |
| iter10000 | 30000 | 14.6044 | 18.2505 | 25.4286 | 1.3054 | 4.5656 | 0.2110 | 0.250 | 0.012 |
| math10000 | 10000 | 13.5699 | 0.0280 | 0.0257 | 0.0268 | 4.6415 | 0.0628 | 165.768 | 2.243 |
| class1000 | 1000 | 2.7369 | 0.5959 | 1.9186 | 0.1489 | 1.2744 | 0.0057 | 2.139 | 0.010 |
| sieve30000 | 30000 | 38.3688 | 2.4715 | 42.5714 | 1.9724 | 14.2435 | 0.2122 | 5.763 | 0.086 |
| matrix48 | 110592 | 44.9860 | 11.3749 | 44.2857 | 4.1986 | 21.9152 | 0.2046 | 1.927 | 0.018 |
| sin20000 | 20000 | 15.6683 | 0.5392 | 0.5357 | 0.5453 | 5.6613 | 0.1519 | 10.499 | 0.282 |
| call200000 | 200000 | 197.3888 | 0.6872 | 156.0457 | 0.7492 | 142.5422 | 3.8493 | 207.425 | 5.601 |
| regex6000 | 6000 | 1.4581 | 1.2606 | 1.2857 | 1.4107 | 2.7115 | 0.0856 | 2.151 | 0.068 |
| str_unicode | 2000 | 3.8713 | 3.6362 | 4.5714 | 0.8749 | 2.3075 | 0.1973 | 0.635 | 0.054 |
| except10000 | 10000 | 3.8445 | 0.0272 | 0.0000 | 0.0247 | 3.2532 | 0.0214 | 119.603 | 0.787 |
| match20000 | 20000 | 28.9579 | 30.8321 | 21.1429 | 0.0300 | 9.8209 | 0.0787 | 0.319 | 0.003 |
| closure20000 | 20000 | 20.1305 | 21.9882 | 21.5714 | 0.2083 | 7.3897 | 0.0282 | 0.336 | 0.001 |
| inherit1000 | 1000 | 1.8331 | 1.9228 | 2.1429 | 0.3189 | 0.9424 | 0.0115 | 0.490 | 0.006 |
| set5000 | 5000 | 4.6043 | 4.6478 | 8.2857 | 0.7750 | 1.8259 | 0.0331 | 0.393 | 0.007 |
| enum10000 | 10000 | 7.6320 | 6.9199 | 7.5714 | 0.4651 | 4.8652 | 0.0125 | 0.703 | 0.002 |
| modimport2000 | 2000 | 0.3954 | 0.0045 | 0.0000 | 0.0030 | 0.3353 | 0.0027 | 74.511 | 0.600 |
| nanbox20000 | 20000 | 12.1920 | 12.0890 | 0.0000 | 0.0309 | 7.3558 | 0.0164 | 0.608 | 0.001 |
| dict_str5000 | 10000 | 5.4309 | 5.4948 | 5.2857 | 1.2689 | N/A | N/A | N/A | N/A |
| bytes_ops | 10000 | 13.5803 | 14.4019 | 13.2857 | 1.8373 | N/A | N/A | N/A | N/A |
| slice_ops | 4000 | 4.2627 | 4.2928 | 5.4286 | 1.3586 | N/A | N/A | N/A | N/A |

## 5. Basic operations

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1018.3588 | 2.8431 | 2.8571 | 3.0057 | 2397.1411 | 10.2034 | 843.143 | 3.589 |

## 6. Control flow

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| nested_sum_200 | 40000 | 6.8657 | 0.0183 | 0.0114 | 0.0116 | 15.9156 | 0.0463 | 869.705 | 2.530 |
| sieve30000 | 30000 | 38.3688 | 2.4715 | 42.5714 | 1.9724 | 14.2435 | 0.2122 | 5.763 | 0.086 |

## 7. Function calls

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| call200000 | 200000 | 197.3888 | 0.6872 | 156.0457 | 0.7492 | 142.5422 | 3.8493 | 207.425 | 5.601 |
| fib24 | 1 | 136.2857 | 1.9636 | 128.3386 | 0.1331 | 3.2099 | 0.2689 | 1.635 | 0.137 |

## 8. Collections

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| dict5000 | 10000 | 2.5533 | 0.2619 | 2.4286 | 0.6163 | 5.3979 | 0.1261 | 20.611 | 0.481 |
| class1000 | 1000 | 2.7369 | 0.5959 | 1.9186 | 0.1489 | 1.2744 | 0.0057 | 2.139 | 0.010 |
| rle1994 | 1994 | 5.3396 | 5.3078 | 8.1429 | 1.9754 | 2.3123 | 0.0408 | 0.436 | 0.008 |

## 9. Algorithms

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| qsort500 | 500 | 11.8868 | 0.8518 | 14.8571 | 1.4296 | 0.8778 | 0.0989 | 1.031 | 0.116 |
| mergesort1000 | 1000 | 30.3127 | 1.5137 | 31.4286 | 1.6866 | 2.1718 | 0.0676 | 1.435 | 0.045 |
| matrix48 | 110592 | 44.9860 | 11.3749 | 44.2857 | 4.1986 | 21.9152 | 0.2046 | 1.927 | 0.018 |
| math10000 | 10000 | 13.5699 | 0.0280 | 0.0257 | 0.0268 | 4.6415 | 0.0628 | 165.768 | 2.243 |
| sin20000 | 20000 | 15.6683 | 0.5392 | 0.5357 | 0.5453 | 5.6613 | 0.1519 | 10.499 | 0.282 |
| regex6000 | 6000 | 1.4581 | 1.2606 | 1.2857 | 1.4107 | 2.7115 | 0.0856 | 2.151 | 0.068 |
| iter10000 | 30000 | 14.6044 | 18.2505 | 25.4286 | 1.3054 | 4.5656 | 0.2110 | 0.250 | 0.012 |

## 10. Runtime & Memory

Un에는 힙 메모리 측정 API가 없어서 VM/JIT의 heap 사용량은 측정하지 못한다. Node와 Python은
인터프리터 heap(heapUsed / tracemalloc)만 측정하며 RSS는 아니다.

| Benchmark | Node heap delta (MB) | Python heap delta (MB) |
|---|---:|---:|
| int_ops | 0.043 | 0.000 |
| fib24 | 0.938 | 0.000 |
| native_fib24 | 0.876 | 0.000 |
| nested_sum_200 | 0.740 | 0.000 |
| qsort500 | 0.168 | 0.007 |
| mergesort1000 | 1.226 | 0.015 |
| rle1994 | 1.186 | 0.000 |
| dict5000 | 1.229 | 0.000 |
| iter10000 | 0.906 | 0.001 |
| math10000 | 0.661 | 0.000 |
| class1000 | -0.961 | 0.000 |
| sieve30000 | 1.955 | 0.000 |
| matrix48 | 1.218 | 0.000 |
| sin20000 | 0.737 | 0.000 |
| call200000 | 0.916 | 0.000 |
| regex6000 | 1.466 | 0.000 |
| str_unicode | 1.386 | 0.000 |
| except10000 | 0.737 | 0.000 |
| match20000 | 1.184 | 0.000 |
| closure20000 | 0.785 | 0.000 |
| inherit1000 | -0.273 | 0.000 |
| set5000 | 1.151 | 0.000 |
| enum10000 | 0.874 | 0.000 |
| modimport2000 | 0.428 | 0.000 |
| nanbox20000 | 0.736 | 0.000 |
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

- 전반적으로 Un JIT은 Python보다 기하평균 **3.617x 빠르다**.
- 전반적으로 Un JIT은 Node.js보다 기하평균 **18.621배 느리다**.
- Int 루프로 이루어진 구간은 Native로 컴파일된다: int_ops는 Python보다 843.143x, call200000은 207.425x(Int 함수의 native 직접 호출), nested_sum_200은 869.705x 빠르다.
- Node.js와 비교해서도 Int 루프 구간의 Un JIT은 강하다: int_ops 3.589x, call200000 5.601x, nested_sum_200 2.530x (1보다 크면 Un이 빠름).
- 아직 인터프리터로 실행되는 구간: 고차 함수·클로저(qsort500), 문자열/정규식, 객체 메서드 다발, math10000/sin20000(math 내재 함수, JIT 범위 밖).
- Node가 강한 지점: 문자열/정규식/리스트 기반 정렬/객체 메서드, V8 JIT으로 웜업된 호출 경로.
- Un VM은 순수 인터프리터 실행이라 모든 구간에서 JIT보다 크게 느리다. JIT과 VM의 차이는 위 합성 벤치에서 직접 확인된다.

## 14. Performance Regression

측정 편차는 크지 않지만 기계 상태에 좌우된다. 10% 초과 증가만 회귀로 표시한다.
비교 기준: bench\results\20261129-182500\results.csv (다른 실행).

| Benchmark | 언어 | 변화 | 판정 |
|---|---|---|---|
| int_ops | unjit | -0.3% | 보통 |
| int_ops | compile | +0.0% | 보통 |
| int_ops | build | +1.8% | 보통 |
| int_ops | python | +1.7% | 보통 |
| int_ops | node | +6.6% | 보통 |
| fib24 | unjit | +1.5% | 보통 |
| fib24 | compile | -5.2% | 보통 |
| fib24 | build | -1.6% | 보통 |
| fib24 | python | -1.3% | 보통 |
| fib24 | node | +0.2% | 보통 |
| native_fib24 | unjit | -4.1% | 보통 |
| native_fib24 | compile | -2.6% | 보통 |
| native_fib24 | build | -1.6% | 보통 |
| native_fib24 | python | -10.2% | 개선 |
| native_fib24 | node | +0.0% | 보통 |
| nested_sum_200 | unjit | +0.0% | 보통 |
| nested_sum_200 | compile | +0.0% | 보통 |
| nested_sum_200 | build | -7.9% | 보통 |
| nested_sum_200 | python | -1.5% | 보통 |
| nested_sum_200 | node | -2.1% | 보통 |
| qsort500 | unjit | +0.2% | 보통 |
| qsort500 | compile | +3.0% | 보통 |
| qsort500 | build | -8.2% | 보통 |
| qsort500 | python | +1.0% | 보통 |
| qsort500 | node | +11.0% | 회귀 |
| mergesort1000 | unjit | +0.7% | 보통 |
| mergesort1000 | compile | -4.8% | 보통 |
| mergesort1000 | build | -2.6% | 보통 |
| mergesort1000 | python | -2.9% | 보통 |
| mergesort1000 | node | -42.7% | 개선 |
| rle1994 | unjit | -4.0% | 보통 |
| rle1994 | compile | +0.0% | 보통 |
| rle1994 | build | -2.4% | 보통 |
| rle1994 | python | -4.2% | 보통 |
| rle1994 | node | +25.2% | 회귀 |
| dict5000 | unjit | +0.5% | 보통 |
| dict5000 | compile | -5.6% | 보통 |
| dict5000 | build | -0.4% | 보통 |
| dict5000 | python | +0.3% | 보통 |
| dict5000 | node | -11.1% | 개선 |
| iter10000 | unjit | +16.1% | 회귀 |
| iter10000 | compile | +2.3% | 보통 |
| iter10000 | build | -2.1% | 보통 |
| iter10000 | python | -6.2% | 보통 |
| iter10000 | node | +18.1% | 회귀 |
| math10000 | unjit | +0.4% | 보통 |
| math10000 | compile | +5.9% | 보통 |
| math10000 | build | -3.1% | 보통 |
| math10000 | python | -0.3% | 보통 |
| math10000 | node | -6.7% | 보통 |
| class1000 | unjit | -1.9% | 보통 |
| class1000 | compile | -5.2% | 보통 |
| class1000 | build | -1.4% | 보통 |
| class1000 | python | -3.7% | 보통 |
| class1000 | node | -10.9% | 개선 |
| sieve30000 | unjit | -4.0% | 보통 |
| sieve30000 | compile | -3.9% | 보통 |
| sieve30000 | build | -3.5% | 보통 |
| sieve30000 | python | -1.5% | 보통 |
| sieve30000 | node | -10.5% | 개선 |
| matrix48 | unjit | -6.3% | 보통 |
| matrix48 | compile | -7.7% | 보통 |
| matrix48 | build | -3.6% | 보통 |
| matrix48 | python | -5.4% | 보통 |
| matrix48 | node | -5.6% | 보통 |
| sin20000 | unjit | -0.9% | 보통 |
| sin20000 | compile | -2.8% | 보통 |
| sin20000 | build | -2.3% | 보통 |
| sin20000 | python | -5.1% | 보통 |
| sin20000 | node | -2.6% | 보통 |
| call200000 | unjit | -0.9% | 보통 |
| call200000 | compile | +0.7% | 보통 |
| call200000 | build | -0.7% | 보통 |
| call200000 | python | +0.4% | 보통 |
| call200000 | node | -3.4% | 보통 |
| regex6000 | unjit | +2.4% | 보통 |
| regex6000 | compile | -10.0% | 보통 |
| regex6000 | build | -1.3% | 보통 |
| regex6000 | python | -0.3% | 보통 |
| regex6000 | node | -32.8% | 개선 |
| str_unicode | unjit | -5.3% | 보통 |
| str_unicode | compile | +23.1% | 회귀 |
| str_unicode | build | +1.8% | 보통 |
| str_unicode | python | +1.2% | 보통 |
| str_unicode | node | +4.0% | 보통 |
| except10000 | unjit | +2.6% | 보통 |
| except10000 | build | +1.8% | 보통 |
| except10000 | python | -4.7% | 보통 |
| except10000 | node | -1.8% | 보통 |
| match20000 | unjit | +0.3% | 보통 |
| match20000 | compile | -2.6% | 보통 |
| match20000 | build | +0.0% | 보통 |
| match20000 | python | -0.8% | 보통 |
| match20000 | node | +6.1% | 보통 |
| closure20000 | unjit | +5.4% | 보통 |
| closure20000 | compile | +1.3% | 보통 |
| closure20000 | build | -77.4% | 개선 |
| closure20000 | python | -5.7% | 보통 |
| closure20000 | node | +1.1% | 보통 |
| inherit1000 | unjit | -1.1% | 보통 |
| inherit1000 | compile | +0.0% | 보통 |
| inherit1000 | build | -0.9% | 보통 |
| inherit1000 | python | -0.6% | 보통 |
| inherit1000 | node | -16.7% | 개선 |
| set5000 | unjit | +1.6% | 보통 |
| set5000 | compile | -3.3% | 보통 |
| set5000 | build | -3.7% | 보통 |
| set5000 | python | -1.6% | 보통 |
| set5000 | node | -12.4% | 개선 |
| enum10000 | unjit | -6.1% | 보통 |
| enum10000 | compile | +0.0% | 보통 |
| enum10000 | build | -0.7% | 보통 |
| enum10000 | python | -2.3% | 보통 |
| enum10000 | node | +1.6% | 보통 |
| modimport2000 | unjit | -2.2% | 보통 |
| modimport2000 | build | +0.0% | 보통 |
| modimport2000 | python | +0.4% | 보통 |
| modimport2000 | node | +3.8% | 보통 |
| nanbox20000 | unjit | -0.9% | 보통 |
| nanbox20000 | build | -0.5% | 보통 |
| nanbox20000 | python | -0.9% | 보통 |
| nanbox20000 | node | +2.5% | 보통 |
| dict_str5000 | unjit | -4.6% | 보통 |
| dict_str5000 | compile | -5.1% | 보통 |
| dict_str5000 | build | -3.8% | 보통 |
| bytes_ops | unjit | +3.7% | 보통 |
| bytes_ops | compile | +1.1% | 보통 |
| bytes_ops | build | -0.4% | 보통 |
| slice_ops | unjit | +0.7% | 보통 |
| slice_ops | compile | +22.6% | 회귀 |
| slice_ops | build | +1.7% | 보통 |

## 15. Historical Comparison

이전 결과(20261129-182500) 대비 10% 초과 변동 항목은 §14의 판정 열(회귀/개선)과 같으므로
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

