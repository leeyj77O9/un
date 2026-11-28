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

- 측정 일시: 2026-11-28 16:02:40 +09:00
- ENV|un|os=Un 0.1.0|plat=windows|arch=X64|cpu=16|64=true|depth=1000
- ENV|node|os=Windows 10 Home|plat=win32|arch=x64|cpu=16|64=true|model=AMD Ryzen 7 9800X3D 8-Core Processor           
- ENV|python|os=Windows-10-10.0.19045-SP0|plat=win32|arch=AMD64|cpu=16|64=True|impl=CPython|version=3.13.17
- ENV|un_commit|f50886c
- 측정 커밋: f50886c
- Un 실행 파일: `rust\target\release\un.exe` (UV_JIT=0은 VM, 기본은 JIT)

## 3. Executive Summary

- Un JIT은 Python보다 기하평균 **3.682x 빠르다**.
- Un JIT은 Node.js보다 기하평균 **18.472x 느리다**.
- Un VM은 Python보다 기하평균 **2.355x 느리다**.
- Un VM은 Node.js보다 기하평균 **160.174x 느리다**.
- Python은 Node.js보다 기하평균 **68.014x 느리다**.
- Un VM은 순수 인터프리터라 Int 루프 구간에서 JIT보다 수백 배 느리다. JIT 범위(IntVec/IntDict/class-method intrinsic)를 벗어나면 VM과 동일하게 인터프리터로 실행되어 두 값은 같아진다.

### 기하평균 요약

| 지표 (기하평균) | 값 | 해석 |
|---|---|---|
| Un JIT / Python | 3.682x | >1 = Un이 빠름 |
| Un JIT / Node.js | 0.054x  | >1 = Un이 빠름 |
| Un VM / Python | 0.425x | >1 = Un이 빠름 |
| Un VM / Node.js  | 0.006x  | >1 = Un이 빠름 |
| Python / Node.js | 0.015x  | >1 = Python이 빠름 |

## 4. Results (all)

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1016.1833 | 2.8443 | 2.8571 | 2.9130 | 2356.9269 | 9.5681 | 828.649 | 3.364 |
| fib24 | 1 | 133.8171 | 1.9355 | 126.9929 | 0.1300 | 3.1922 | 0.2674 | 1.649 | 0.138 |
| native_fib24 | 1 | 135.2662 | 137.7648 | 131.1471 | 0.1328 | 3.1878 | 0.2683 | 0.023 | 0.002 |
| nested_sum_200 | 40000 | 6.7993 | 0.0182 | 0.0114 | 0.0118 | 16.1272 | 0.0466 | 886.110 | 2.560 |
| qsort500 | 500 | 11.9653 | 0.8417 | 14.2857 | 1.4033 | 0.8972 | 0.0936 | 1.066 | 0.111 |
| mergesort1000 | 1000 | 30.1338 | 1.5026 | 31.4286 | 1.5534 | 2.1994 | 0.0725 | 1.464 | 0.048 |
| rle1994 | 1994 | 5.4891 | 5.2047 | 8.1429 | 4.3046 | 2.3455 | 0.0340 | 0.451 | 0.007 |
| dict5000 | 10000 | 2.4703 | 0.2601 | 2.4286 | 0.6139 | 5.6452 | 0.1410 | 21.704 | 0.542 |
| iter10000 | 30000 | 14.4056 | 15.1540 | 25.0000 | 2.0240 | 4.7863 | 0.1957 | 0.316 | 0.013 |
| math10000 | 10000 | 13.8386 | 0.0279 | 0.0257 | 0.0249 | 4.6816 | 0.0626 | 167.799 | 2.244 |
| class1000 | 1000 | 2.6951 | 0.6386 | 1.9371 | 0.2663 | 1.3309 | 0.0082 | 2.084 | 0.013 |
| sieve30000 | 30000 | 39.0331 | 2.4772 | 43.7143 | 3.6963 | 14.5227 | 0.1949 | 5.863 | 0.079 |
| matrix48 | 110592 | 44.7147 | 11.3380 | 45.1429 | 10.8931 | 22.2087 | 0.2089 | 1.959 | 0.018 |
| sin20000 | 20000 | 15.9293 | 0.5391 | 0.5371 | 0.5429 | 5.7373 | 0.1519 | 10.642 | 0.282 |
| call200000 | 200000 | 201.9674 | 0.6850 | 156.6100 | 8.4329 | 139.1630 | 3.8196 | 203.158 | 5.576 |
| regex6000 | 6000 | 1.2382 | 1.2192 | 1.2857 | 1.3907 | 2.6705 | 0.0831 | 2.190 | 0.068 |
| str_unicode | 2000 | 3.7045 | 3.7044 | 4.0000 | 1.1113 | 2.2769 | 0.1843 | 0.615 | 0.050 |
| except10000 | 10000 | 3.5322 | 0.0263 | 0.0000 | 0.0246 | 3.2866 | 0.0214 | 124.966 | 0.814 |
| match20000 | 20000 | 28.6248 | 30.7406 | 20.8571 | 0.8397 | 10.2707 | 0.0665 | 0.334 | 0.002 |
| closure20000 | 20000 | 19.6687 | 20.5761 | 16.5714 | 2.1070 | 7.3308 | 0.0281 | 0.356 | 0.001 |
| inherit1000 | 1000 | 1.8166 | 1.9493 | 2.1429 | 0.4510 | 0.9508 | 0.0139 | 0.488 | 0.007 |
| set5000 | 5000 | 5.0078 | 4.6724 | 8.7143 | 4.2029 | 1.7536 | 0.0334 | 0.375 | 0.007 |
| enum10000 | 10000 | 7.0169 | 6.9817 | 7.0000 | 0.6056 | 5.2132 | 0.0125 | 0.747 | 0.002 |
| modimport2000 | 2000 | 0.3898 | 0.0045 | 0.0000 | 0.0031 | 0.3347 | 0.0027 | 74.378 | 0.600 |
| nanbox20000 | 20000 | 12.1641 | 12.6496 | 0.0000 | 0.0310 | 7.5165 | 0.0165 | 0.594 | 0.001 |
| dict_str5000 | 10000 | 5.4819 | 5.4858 | 5.2857 | 1.3547 | N/A | N/A | N/A | N/A |
| bytes_ops | 10000 | 13.7382 | 13.8642 | 12.1429 | 1.7623 | N/A | N/A | N/A | N/A |
| slice_ops | 4000 | 4.3068 | 4.3482 | 5.0000 | 1.2757 | N/A | N/A | N/A | N/A |

## 5. Basic operations

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1016.1833 | 2.8443 | 2.8571 | 2.9130 | 2356.9269 | 9.5681 | 828.649 | 3.364 |

## 6. Control flow

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| nested_sum_200 | 40000 | 6.7993 | 0.0182 | 0.0114 | 0.0118 | 16.1272 | 0.0466 | 886.110 | 2.560 |
| sieve30000 | 30000 | 39.0331 | 2.4772 | 43.7143 | 3.6963 | 14.5227 | 0.1949 | 5.863 | 0.079 |

## 7. Function calls

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| call200000 | 200000 | 201.9674 | 0.6850 | 156.6100 | 8.4329 | 139.1630 | 3.8196 | 203.158 | 5.576 |
| fib24 | 1 | 133.8171 | 1.9355 | 126.9929 | 0.1300 | 3.1922 | 0.2674 | 1.649 | 0.138 |

## 8. Collections

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| dict5000 | 10000 | 2.4703 | 0.2601 | 2.4286 | 0.6139 | 5.6452 | 0.1410 | 21.704 | 0.542 |
| class1000 | 1000 | 2.6951 | 0.6386 | 1.9371 | 0.2663 | 1.3309 | 0.0082 | 2.084 | 0.013 |
| rle1994 | 1994 | 5.4891 | 5.2047 | 8.1429 | 4.3046 | 2.3455 | 0.0340 | 0.451 | 0.007 |

## 9. Algorithms

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| qsort500 | 500 | 11.9653 | 0.8417 | 14.2857 | 1.4033 | 0.8972 | 0.0936 | 1.066 | 0.111 |
| mergesort1000 | 1000 | 30.1338 | 1.5026 | 31.4286 | 1.5534 | 2.1994 | 0.0725 | 1.464 | 0.048 |
| matrix48 | 110592 | 44.7147 | 11.3380 | 45.1429 | 10.8931 | 22.2087 | 0.2089 | 1.959 | 0.018 |
| math10000 | 10000 | 13.8386 | 0.0279 | 0.0257 | 0.0249 | 4.6816 | 0.0626 | 167.799 | 2.244 |
| sin20000 | 20000 | 15.9293 | 0.5391 | 0.5371 | 0.5429 | 5.7373 | 0.1519 | 10.642 | 0.282 |
| regex6000 | 6000 | 1.2382 | 1.2192 | 1.2857 | 1.3907 | 2.6705 | 0.0831 | 2.190 | 0.068 |
| iter10000 | 30000 | 14.4056 | 15.1540 | 25.0000 | 2.0240 | 4.7863 | 0.1957 | 0.316 | 0.013 |

## 10. Runtime & Memory

Un에는 힙 메모리 측정 API가 없어서 VM/JIT의 heap 사용량은 측정하지 못한다. Node와 Python은
인터프리터 heap(heapUsed / tracemalloc)만 측정하며 RSS는 아니다.

| Benchmark | Node heap delta (MB) | Python heap delta (MB) |
|---|---:|---:|
| int_ops | 0.626 | 0.000 |
| fib24 | 0.884 | 0.000 |
| native_fib24 | 0.730 | 0.000 |
| nested_sum_200 | 0.752 | 0.000 |
| qsort500 | 0.154 | 0.007 |
| mergesort1000 | 1.225 | 0.015 |
| rle1994 | 1.098 | 0.000 |
| dict5000 | 1.131 | 0.000 |
| iter10000 | 0.834 | 0.001 |
| math10000 | 0.912 | 0.000 |
| class1000 | -0.309 | 0.000 |
| sieve30000 | 1.848 | 0.000 |
| matrix48 | 1.183 | 0.000 |
| sin20000 | 0.899 | 0.000 |
| call200000 | 0.953 | 0.000 |
| regex6000 | 1.351 | 0.000 |
| str_unicode | 1.386 | 0.000 |
| except10000 | 0.732 | 0.000 |
| match20000 | 1.153 | 0.000 |
| closure20000 | 0.253 | 0.000 |
| inherit1000 | -0.847 | 0.000 |
| set5000 | 0.520 | 0.000 |
| enum10000 | 0.874 | 0.000 |
| modimport2000 | 0.276 | 0.000 |
| nanbox20000 | 0.895 | 0.000 |
| dict_str5000 | N/A | N/A |
| bytes_ops | N/A | N/A |
| slice_ops | N/A | N/A |

## 11. Concurrency

- **N/A** — Un의 pool/go/lock은 단일 스레드 협력형 shim이므로(TD-39)
  진정한 병렬성을 측정할 수 없고, 언어별 동시성 모델이 달라 공정할 비교가 성립하지 않는다.

### Native/Exe 픽스처 상태 (2026-11-28)
- re.find_all, str.split/to_upper, set.add/contains/in, 중첩 리스트 인덱싱,
  f-string 정수 보간, float //, list[str].add, Slice 대입은 plain core에서 구현되어
  각 픽스처가 원본 알고리즘을 사용한다(기대값 VM/plain 동일 확인).
- closure20000: 캡처 lambda 의미는 유지하되, 반복문 지역 캡처가 VM(by-reference)과
  plain(by-value)에서 달라 adder 10개를 명시 바인딩했다. 연산 결과는 동일(5400).
- matrix48: list[list[int]] 반환이 core 제한이라 checksum만 int로 반환한다.
  시간 측정 범위와 연산 횟수는 원본과 동일하다.
- inherit1000: 파생 클래스 __init__가 상속 필드를 직접 쓰지 못해 name: str을
  재선언했다. 메서드 동작과 결과는 동일하다.
- modimport2000: exe 레인은 실제 사용자 모듈 import를 사용한다. Compile Mode
  (un native)는 모듈 함수를 core로 등록하지 않아 동일 연산의 로컬 함수를 사용한다.

## 12. Overall Comparison

6레인 전체 결과는 §4 Results (all)과 완전히 같다. 중복 표를 생략하고 §4를 기준으로 사용한다.
원시 통계는 bench/results/<timestamp>/results.json, 요약 차트와 CV/95% CI/이상치는
bench/report.html에서 확인할 수 있다.

## 13. Performance Analysis

- 전반적으로 Un JIT은 Python보다 기하평균 **3.682x 빠르다**.
- 전반적으로 Un JIT은 Node.js보다 기하평균 **18.472배 느리다**.
- Int 루프로 이루어진 구간은 Native로 컴파일된다: int_ops는 Python보다 828.649x, call200000은 203.158x(Int 함수의 native 직접 호출), nested_sum_200은 886.110x 빠르다.
- Node.js와 비교해서도 Int 루프 구간의 Un JIT은 강하다: int_ops 3.364x, call200000 5.576x, nested_sum_200 2.560x (1보다 크면 Un이 빠름).
- 아직 인터프리터로 실행되는 구간: 고차 함수·클로저(qsort500), 문자열/정규식, 객체 메서드 다발, math10000/sin20000(math 내재 함수, JIT 범위 밖).
- Node가 강한 지점: 문자열/정규식/리스트 기반 정렬/객체 메서드, V8 JIT으로 웜업된 호출 경로.
- Un VM은 순수 인터프리터 실행이라 모든 구간에서 JIT보다 크게 느리다. JIT과 VM의 차이는 위 합성 벤치에서 직접 확인된다.

## 14. Performance Regression

측정 편차는 크지 않지만 기계 상태에 좌우된다. 10% 초과 증가만 회귀로 표시한다.
비교 기준: bench\results\20261128-154024\results.csv (다른 실행).

| Benchmark | 언어 | 변화 | 판정 |
|---|---|---|---|
| int_ops | unjit | -0.7% | 보통 |
| int_ops | compile | +0.0% | 보통 |
| int_ops | build | -1.7% | 보통 |
| int_ops | python | -3.6% | 보통 |
| int_ops | node | -0.5% | 보통 |
| fib24 | unjit | -0.2% | 보통 |
| fib24 | compile | -7.7% | 보통 |
| fib24 | build | -2.9% | 보통 |
| fib24 | python | -6.2% | 보통 |
| fib24 | node | -0.3% | 보통 |
| native_fib24 | unjit | -3.3% | 보통 |
| native_fib24 | compile | -4.0% | 보통 |
| native_fib24 | build | -1.4% | 보통 |
| native_fib24 | python | -6.9% | 보통 |
| native_fib24 | node | -0.5% | 보통 |
| nested_sum_200 | unjit | +0.6% | 보통 |
| nested_sum_200 | compile | -11.1% | 개선 |
| nested_sum_200 | build | +0.8% | 보통 |
| nested_sum_200 | python | +1.9% | 보통 |
| nested_sum_200 | node | +99.1% | 회귀 |
| qsort500 | unjit | -1.0% | 보통 |
| qsort500 | compile | -2.0% | 보통 |
| qsort500 | build | -1.4% | 보통 |
| qsort500 | python | -0.3% | 보통 |
| qsort500 | node | +7.2% | 보통 |
| mergesort1000 | unjit | -1.0% | 보통 |
| mergesort1000 | compile | -4.3% | 보통 |
| mergesort1000 | build | -5.4% | 보통 |
| mergesort1000 | python | +3.4% | 보통 |
| mergesort1000 | node | -20.2% | 개선 |
| rle1994 | unjit | +0.2% | 보통 |
| rle1994 | compile | +1.8% | 보통 |
| rle1994 | build | -2.9% | 보통 |
| rle1994 | python | +0.3% | 보통 |
| rle1994 | node | -20.2% | 개선 |
| dict5000 | unjit | -0.1% | 보통 |
| dict5000 | compile | -5.6% | 보통 |
| dict5000 | build | -2.1% | 보통 |
| dict5000 | python | +3.1% | 보통 |
| dict5000 | node | +21.0% | 회귀 |
| iter10000 | unjit | -3.0% | 보통 |
| iter10000 | compile | -2.8% | 보통 |
| iter10000 | build | -3.9% | 보통 |
| iter10000 | python | +3.6% | 보통 |
| iter10000 | node | +12.3% | 회귀 |
| math10000 | unjit | -1.8% | 보통 |
| math10000 | compile | +0.0% | 보통 |
| math10000 | build | -2.7% | 보통 |
| math10000 | python | +5.1% | 보통 |
| math10000 | node | +0.8% | 보통 |
| class1000 | unjit | +5.1% | 보통 |
| class1000 | compile | +0.6% | 보통 |
| class1000 | build | -0.7% | 보통 |
| class1000 | python | -1.1% | 보통 |
| class1000 | node | +20.6% | 회귀 |
| sieve30000 | unjit | -5.6% | 보통 |
| sieve30000 | compile | -2.9% | 보통 |
| sieve30000 | build | -3.2% | 보통 |
| sieve30000 | python | -3.5% | 보통 |
| sieve30000 | node | -11.3% | 개선 |
| matrix48 | unjit | -3.1% | 보통 |
| matrix48 | compile | -6.5% | 보통 |
| matrix48 | build | -2.7% | 보통 |
| matrix48 | python | -0.6% | 보통 |
| matrix48 | node | -12.6% | 개선 |
| sin20000 | unjit | -0.8% | 보통 |
| sin20000 | compile | -2.6% | 보통 |
| sin20000 | build | -2.7% | 보통 |
| sin20000 | python | -4.0% | 보통 |
| sin20000 | node | +1.3% | 보통 |
| call200000 | unjit | +0.0% | 보통 |
| call200000 | compile | +1.0% | 보통 |
| call200000 | build | -0.5% | 보통 |
| call200000 | python | -2.6% | 보통 |
| call200000 | node | -1.3% | 보통 |
| regex6000 | unjit | -3.7% | 보통 |
| regex6000 | compile | +0.0% | 보통 |
| regex6000 | build | -3.3% | 보통 |
| regex6000 | python | -6.8% | 보통 |
| regex6000 | node | -15.9% | 개선 |
| str_unicode | unjit | -0.5% | 보통 |
| str_unicode | compile | +0.0% | 보통 |
| str_unicode | build | +0.7% | 보통 |
| str_unicode | python | -1.7% | 보통 |
| str_unicode | node | -5.8% | 보통 |
| except10000 | unjit | -0.8% | 보통 |
| except10000 | build | +0.0% | 보통 |
| except10000 | python | -3.4% | 보통 |
| except10000 | node | -0.9% | 보통 |
| match20000 | unjit | +0.2% | 보통 |
| match20000 | compile | -3.9% | 보통 |
| match20000 | build | -0.7% | 보통 |
| match20000 | python | +5.7% | 보통 |
| match20000 | node | +28.9% | 회귀 |
| closure20000 | unjit | -2.4% | 보통 |
| closure20000 | compile | -2.5% | 보통 |
| closure20000 | build | -4.6% | 보통 |
| closure20000 | python | -5.6% | 보통 |
| closure20000 | node | -0.4% | 보통 |
| inherit1000 | unjit | +0.6% | 보통 |
| inherit1000 | compile | +7.1% | 보통 |
| inherit1000 | build | +6.0% | 보통 |
| inherit1000 | python | -1.2% | 보통 |
| inherit1000 | node | +12.1% | 회귀 |
| set5000 | unjit | -3.1% | 보통 |
| set5000 | compile | +1.7% | 보통 |
| set5000 | build | -0.4% | 보통 |
| set5000 | python | -5.9% | 보통 |
| set5000 | node | -4.3% | 보통 |
| enum10000 | unjit | -5.2% | 보통 |
| enum10000 | compile | -3.9% | 보통 |
| enum10000 | build | -3.1% | 보통 |
| enum10000 | python | +4.8% | 보통 |
| enum10000 | node | +1.6% | 보통 |
| modimport2000 | unjit | +0.0% | 보통 |
| modimport2000 | build | +0.0% | 보통 |
| modimport2000 | python | +1.3% | 보통 |
| modimport2000 | node | +3.8% | 보통 |
| nanbox20000 | unjit | +3.6% | 보통 |
| nanbox20000 | build | +0.5% | 보통 |
| nanbox20000 | python | -0.3% | 보통 |
| nanbox20000 | node | +0.6% | 보통 |
| dict_str5000 | unjit | -3.8% | 보통 |
| dict_str5000 | compile | +0.0% | 보통 |
| dict_str5000 | build | -5.7% | 보통 |
| bytes_ops | unjit | -2.2% | 보통 |
| bytes_ops | compile | -1.2% | 보통 |
| bytes_ops | build | -0.8% | 보통 |
| slice_ops | unjit | +1.2% | 보통 |
| slice_ops | compile | +12.9% | 회귀 |
| slice_ops | build | -1.9% | 보통 |

## 15. Historical Comparison

이전 결과(20261128-154024) 대비 10% 초과 변동 항목은 §14의 판정 열(회귀/개선)과 같으므로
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

