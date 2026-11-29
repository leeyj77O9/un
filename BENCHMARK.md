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

- 측정 일시: 2026-11-29 18:31:11 +09:00
- ENV|un|os=Un 0.1.0|plat=windows|arch=X64|cpu=16|64=true|depth=1000
- ENV|node|os=Windows 10 Home|plat=win32|arch=x64|cpu=16|64=true|model=AMD Ryzen 7 9800X3D 8-Core Processor           
- ENV|python|os=Windows-10-10.0.19045-SP0|plat=win32|arch=AMD64|cpu=16|64=True|impl=CPython|version=3.13.17
- ENV|un_commit|c7f0119
- 측정 커밋: c7f0119
- Un 실행 파일: `rust\target\release\un.exe` (UV_JIT=0은 VM, 기본은 JIT)

## 3. Executive Summary

- Un JIT은 Python보다 기하평균 **3.687x 빠르다**.
- Un JIT은 Node.js보다 기하평균 **17.883x 느리다**.
- Un VM은 Python보다 기하평균 **2.377x 느리다**.
- Un VM은 Node.js보다 기하평균 **156.727x 느리다**.
- Python은 Node.js보다 기하평균 **65.928x 느리다**.
- Un VM은 순수 인터프리터라 Int 루프 구간에서 JIT보다 수백 배 느리다. JIT 범위(IntVec/IntDict/class-method intrinsic)를 벗어나면 VM과 동일하게 인터프리터로 실행되어 두 값은 같아진다.

### 기하평균 요약

| 지표 (기하평균) | 값 | 해석 |
|---|---|---|
| Un JIT / Python | 3.687x | >1 = Un이 빠름 |
| Un JIT / Node.js | 0.056x  | >1 = Un이 빠름 |
| Un VM / Python | 0.421x | >1 = Un이 빠름 |
| Un VM / Node.js  | 0.006x  | >1 = Un이 빠름 |
| Python / Node.js | 0.015x  | >1 = Python이 빠름 |

## 4. Results (all)

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1006.5631 | 2.8503 | 2.8571 | 2.9520 | 2356.6701 | 9.5704 | 826.815 | 3.358 |
| fib24 | 1 | 139.5221 | 1.9345 | 135.4029 | 0.1352 | 3.2512 | 0.2684 | 1.681 | 0.139 |
| native_fib24 | 1 | 152.8340 | 134.4269 | 138.3443 | 0.1327 | 3.5709 | 0.2674 | 0.027 | 0.002 |
| nested_sum_200 | 40000 | 6.9820 | 0.0183 | 0.0114 | 0.0126 | 16.1629 | 0.0473 | 883.219 | 2.585 |
| qsort500 | 500 | 12.4526 | 0.8501 | 14.4286 | 1.5567 | 0.8688 | 0.0891 | 1.022 | 0.105 |
| mergesort1000 | 1000 | 30.7091 | 1.5031 | 33.0000 | 1.7324 | 2.2364 | 0.1179 | 1.488 | 0.078 |
| rle1994 | 1994 | 5.3313 | 5.5274 | 8.1429 | 2.0239 | 2.4130 | 0.0326 | 0.437 | 0.006 |
| dict5000 | 10000 | 2.5827 | 0.2607 | 2.5714 | 0.6189 | 5.3818 | 0.1419 | 20.644 | 0.544 |
| iter10000 | 30000 | 14.2990 | 15.7129 | 24.8571 | 1.3333 | 4.8669 | 0.1787 | 0.310 | 0.011 |
| math10000 | 10000 | 13.5030 | 0.0279 | 0.0243 | 0.0277 | 4.6563 | 0.0673 | 166.892 | 2.412 |
| class1000 | 1000 | 2.9643 | 0.6076 | 2.0243 | 0.1511 | 1.3229 | 0.0064 | 2.177 | 0.011 |
| sieve30000 | 30000 | 39.4404 | 2.5736 | 44.2857 | 2.0443 | 14.4594 | 0.2372 | 5.618 | 0.092 |
| matrix48 | 110592 | 46.1267 | 12.1364 | 48.0000 | 4.3570 | 23.1710 | 0.2168 | 1.909 | 0.018 |
| sin20000 | 20000 | 16.6313 | 0.5442 | 0.5514 | 0.5583 | 5.9683 | 0.1559 | 10.967 | 0.286 |
| call200000 | 200000 | 202.8119 | 0.6934 | 155.0171 | 0.7542 | 141.9749 | 3.9842 | 204.752 | 5.746 |
| regex6000 | 6000 | 1.2322 | 1.2312 | 1.4286 | 1.4299 | 2.7204 | 0.1274 | 2.210 | 0.103 |
| str_unicode | 2000 | 3.6148 | 3.8380 | 3.7143 | 0.8590 | 2.2812 | 0.1898 | 0.594 | 0.049 |
| except10000 | 10000 | 3.5028 | 0.0265 | 0.0000 | 0.0243 | 3.4130 | 0.0218 | 128.792 | 0.823 |
| match20000 | 20000 | 32.5869 | 30.7301 | 21.7143 | 0.0300 | 9.9034 | 0.0742 | 0.322 | 0.002 |
| closure20000 | 20000 | 20.3055 | 20.8555 | 21.2857 | 0.9236 | 7.8386 | 0.0279 | 0.376 | 0.001 |
| inherit1000 | 1000 | 1.8370 | 1.9436 | 2.1429 | 0.3219 | 0.9477 | 0.0138 | 0.488 | 0.007 |
| set5000 | 5000 | 4.8227 | 4.5738 | 8.5714 | 0.8046 | 1.8550 | 0.0378 | 0.406 | 0.008 |
| enum10000 | 10000 | 7.1574 | 7.3673 | 7.5714 | 0.4684 | 4.9812 | 0.0123 | 0.676 | 0.002 |
| modimport2000 | 2000 | 0.3913 | 0.0046 | 0.0000 | 0.0030 | 0.3338 | 0.0026 | 72.565 | 0.565 |
| nanbox20000 | 20000 | 12.0424 | 12.1976 | 0.0000 | 0.0310 | 7.4245 | 0.0160 | 0.609 | 0.001 |
| dict_str5000 | 10000 | 5.7099 | 5.7604 | 5.5714 | 1.3196 | N/A | N/A | N/A | N/A |
| bytes_ops | 10000 | 13.9790 | 13.8841 | 13.1429 | 1.8447 | N/A | N/A | N/A | N/A |
| slice_ops | 4000 | 4.3305 | 4.2632 | 4.4286 | 1.3354 | N/A | N/A | N/A | N/A |

## 5. Basic operations

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1006.5631 | 2.8503 | 2.8571 | 2.9520 | 2356.6701 | 9.5704 | 826.815 | 3.358 |

## 6. Control flow

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| nested_sum_200 | 40000 | 6.9820 | 0.0183 | 0.0114 | 0.0126 | 16.1629 | 0.0473 | 883.219 | 2.585 |
| sieve30000 | 30000 | 39.4404 | 2.5736 | 44.2857 | 2.0443 | 14.4594 | 0.2372 | 5.618 | 0.092 |

## 7. Function calls

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| call200000 | 200000 | 202.8119 | 0.6934 | 155.0171 | 0.7542 | 141.9749 | 3.9842 | 204.752 | 5.746 |
| fib24 | 1 | 139.5221 | 1.9345 | 135.4029 | 0.1352 | 3.2512 | 0.2684 | 1.681 | 0.139 |

## 8. Collections

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| dict5000 | 10000 | 2.5827 | 0.2607 | 2.5714 | 0.6189 | 5.3818 | 0.1419 | 20.644 | 0.544 |
| class1000 | 1000 | 2.9643 | 0.6076 | 2.0243 | 0.1511 | 1.3229 | 0.0064 | 2.177 | 0.011 |
| rle1994 | 1994 | 5.3313 | 5.5274 | 8.1429 | 2.0239 | 2.4130 | 0.0326 | 0.437 | 0.006 |

## 9. Algorithms

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| qsort500 | 500 | 12.4526 | 0.8501 | 14.4286 | 1.5567 | 0.8688 | 0.0891 | 1.022 | 0.105 |
| mergesort1000 | 1000 | 30.7091 | 1.5031 | 33.0000 | 1.7324 | 2.2364 | 0.1179 | 1.488 | 0.078 |
| matrix48 | 110592 | 46.1267 | 12.1364 | 48.0000 | 4.3570 | 23.1710 | 0.2168 | 1.909 | 0.018 |
| math10000 | 10000 | 13.5030 | 0.0279 | 0.0243 | 0.0277 | 4.6563 | 0.0673 | 166.892 | 2.412 |
| sin20000 | 20000 | 16.6313 | 0.5442 | 0.5514 | 0.5583 | 5.9683 | 0.1559 | 10.967 | 0.286 |
| regex6000 | 6000 | 1.2322 | 1.2312 | 1.4286 | 1.4299 | 2.7204 | 0.1274 | 2.210 | 0.103 |
| iter10000 | 30000 | 14.2990 | 15.7129 | 24.8571 | 1.3333 | 4.8669 | 0.1787 | 0.310 | 0.011 |

## 10. Runtime & Memory

Un에는 힙 메모리 측정 API가 없어서 VM/JIT의 heap 사용량은 측정하지 못한다. Node와 Python은
인터프리터 heap(heapUsed / tracemalloc)만 측정하며 RSS는 아니다.

| Benchmark | Node heap delta (MB) | Python heap delta (MB) |
|---|---:|---:|
| int_ops | 0.621 | 0.000 |
| fib24 | 0.477 | 0.000 |
| native_fib24 | 0.625 | 0.000 |
| nested_sum_200 | 0.631 | 0.000 |
| qsort500 | 0.162 | 0.007 |
| mergesort1000 | 1.240 | 0.015 |
| rle1994 | 1.094 | 0.000 |
| dict5000 | 1.197 | 0.000 |
| iter10000 | 0.352 | 0.001 |
| math10000 | 0.249 | 0.000 |
| class1000 | 0.437 | 0.000 |
| sieve30000 | 1.968 | 0.000 |
| matrix48 | 1.150 | 0.000 |
| sin20000 | 0.881 | 0.000 |
| call200000 | 0.896 | 0.000 |
| regex6000 | 1.283 | 0.000 |
| str_unicode | 1.454 | 0.000 |
| except10000 | 0.737 | 0.000 |
| match20000 | 1.139 | 0.000 |
| closure20000 | 0.758 | 0.000 |
| inherit1000 | -0.886 | 0.000 |
| set5000 | 1.151 | 0.000 |
| enum10000 | 0.880 | 0.000 |
| modimport2000 | -0.231 | 0.000 |
| nanbox20000 | 0.750 | 0.000 |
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

- 전반적으로 Un JIT은 Python보다 기하평균 **3.687x 빠르다**.
- 전반적으로 Un JIT은 Node.js보다 기하평균 **17.883배 느리다**.
- Int 루프로 이루어진 구간은 Native로 컴파일된다: int_ops는 Python보다 826.815x, call200000은 204.752x(Int 함수의 native 직접 호출), nested_sum_200은 883.219x 빠르다.
- Node.js와 비교해서도 Int 루프 구간의 Un JIT은 강하다: int_ops 3.358x, call200000 5.746x, nested_sum_200 2.585x (1보다 크면 Un이 빠름).
- 아직 인터프리터로 실행되는 구간: 고차 함수·클로저(qsort500), 문자열/정규식, 객체 메서드 다발, math10000/sin20000(math 내재 함수, JIT 범위 밖).
- Node가 강한 지점: 문자열/정규식/리스트 기반 정렬/객체 메서드, V8 JIT으로 웜업된 호출 경로.
- Un VM은 순수 인터프리터 실행이라 모든 구간에서 JIT보다 크게 느리다. JIT과 VM의 차이는 위 합성 벤치에서 직접 확인된다.

## 14. Performance Regression

측정 편차는 크지 않지만 기계 상태에 좌우된다. 10% 초과 증가만 회귀로 표시한다.
비교 기준: bench\results\20261129-175843\results.csv (다른 실행).

| Benchmark | 언어 | 변화 | 판정 |
|---|---|---|---|
| int_ops | unjit | +0.0% | 보통 |
| int_ops | compile | +0.0% | 보통 |
| int_ops | build | -0.9% | 보통 |
| int_ops | python | -2.4% | 보통 |
| int_ops | node | -2.9% | 보통 |
| fib24 | unjit | -0.1% | 보통 |
| fib24 | compile | -1.0% | 보통 |
| fib24 | build | +0.5% | 보통 |
| fib24 | python | +3.0% | 보통 |
| fib24 | node | -16.0% | 개선 |
| native_fib24 | unjit | -1.4% | 보통 |
| native_fib24 | compile | +1.4% | 보통 |
| native_fib24 | build | -2.2% | 보통 |
| native_fib24 | python | +12.2% | 회귀 |
| native_fib24 | node | +0.3% | 보통 |
| nested_sum_200 | unjit | +0.0% | 보통 |
| nested_sum_200 | compile | +0.0% | 보통 |
| nested_sum_200 | build | +3.1% | 보통 |
| nested_sum_200 | python | +0.6% | 보통 |
| nested_sum_200 | node | +80.5% | 회귀 |
| qsort500 | unjit | -1.5% | 보통 |
| qsort500 | compile | -2.9% | 보통 |
| qsort500 | build | +7.2% | 보통 |
| qsort500 | python | +1.5% | 보통 |
| qsort500 | node | -10.5% | 개선 |
| mergesort1000 | unjit | +0.0% | 보통 |
| mergesort1000 | compile | +0.9% | 보통 |
| mergesort1000 | build | +3.8% | 보통 |
| mergesort1000 | python | +5.7% | 보통 |
| mergesort1000 | node | +56.6% | 회귀 |
| rle1994 | unjit | +1.8% | 보통 |
| rle1994 | compile | -1.7% | 보통 |
| rle1994 | build | -22.3% | 개선 |
| rle1994 | python | +3.0% | 보통 |
| rle1994 | node | -19.9% | 개선 |
| dict5000 | unjit | +0.3% | 보통 |
| dict5000 | compile | +0.0% | 보통 |
| dict5000 | build | -0.5% | 보통 |
| dict5000 | python | +0.5% | 보통 |
| dict5000 | node | +3.6% | 보통 |
| iter10000 | unjit | -2.1% | 보통 |
| iter10000 | compile | -4.4% | 보통 |
| iter10000 | build | -1.7% | 보통 |
| iter10000 | python | +7.2% | 보통 |
| iter10000 | node | -1.3% | 보통 |
| math10000 | unjit | +6.9% | 보통 |
| math10000 | compile | +0.0% | 보통 |
| math10000 | build | +5.1% | 보통 |
| math10000 | python | +4.0% | 보통 |
| math10000 | node | +7.2% | 보통 |
| class1000 | unjit | +2.4% | 보통 |
| class1000 | compile | +4.0% | 보통 |
| class1000 | build | +0.2% | 보통 |
| class1000 | python | +0.7% | 보통 |
| class1000 | node | +12.3% | 회귀 |
| sieve30000 | unjit | +0.9% | 보통 |
| sieve30000 | compile | +2.3% | 보통 |
| sieve30000 | build | +2.9% | 보통 |
| sieve30000 | python | -2.2% | 보통 |
| sieve30000 | node | +14.8% | 회귀 |
| matrix48 | unjit | +2.4% | 보통 |
| matrix48 | compile | +4.3% | 보통 |
| matrix48 | build | -1.2% | 보통 |
| matrix48 | python | +1.9% | 보통 |
| matrix48 | node | +3.8% | 보통 |
| sin20000 | unjit | +0.2% | 보통 |
| sin20000 | compile | -0.5% | 보통 |
| sin20000 | build | +0.7% | 보통 |
| sin20000 | python | +3.6% | 보통 |
| sin20000 | node | +0.3% | 보통 |
| call200000 | unjit | +1.2% | 보통 |
| call200000 | compile | +0.4% | 보통 |
| call200000 | build | +0.7% | 보통 |
| call200000 | python | -0.1% | 보통 |
| call200000 | node | -5.2% | 보통 |
| regex6000 | unjit | -1.1% | 보통 |
| regex6000 | compile | +11.1% | 회귀 |
| regex6000 | build | -1.1% | 보통 |
| regex6000 | python | +1.1% | 보통 |
| regex6000 | node | +77.2% | 회귀 |
| str_unicode | unjit | +1.9% | 보통 |
| str_unicode | compile | -3.7% | 보통 |
| str_unicode | build | +0.9% | 보통 |
| str_unicode | python | -4.3% | 보통 |
| str_unicode | node | +1.1% | 보통 |
| except10000 | unjit | +0.8% | 보통 |
| except10000 | build | -1.2% | 보통 |
| except10000 | python | +5.7% | 보통 |
| except10000 | node | +1.9% | 보통 |
| match20000 | unjit | -2.6% | 보통 |
| match20000 | compile | +4.8% | 보통 |
| match20000 | build | -0.5% | 보통 |
| match20000 | python | -1.4% | 보통 |
| match20000 | node | +23.5% | 회귀 |
| closure20000 | unjit | +0.7% | 보통 |
| closure20000 | compile | -2.6% | 보통 |
| closure20000 | build | -1.2% | 보통 |
| closure20000 | python | +6.9% | 보통 |
| closure20000 | node | -0.7% | 보통 |
| inherit1000 | unjit | -0.9% | 보통 |
| inherit1000 | compile | +0.0% | 보통 |
| inherit1000 | build | +0.2% | 보통 |
| inherit1000 | python | -1.4% | 보통 |
| inherit1000 | node | +16.0% | 회귀 |
| set5000 | unjit | -4.6% | 보통 |
| set5000 | compile | -1.6% | 보통 |
| set5000 | build | +1.7% | 보통 |
| set5000 | python | +3.6% | 보통 |
| set5000 | node | +14.2% | 회귀 |
| enum10000 | unjit | +2.0% | 보통 |
| enum10000 | compile | +6.0% | 보통 |
| enum10000 | build | -0.6% | 보통 |
| enum10000 | python | +2.1% | 보통 |
| enum10000 | node | +0.0% | 보통 |
| modimport2000 | unjit | +2.2% | 보통 |
| modimport2000 | build | +0.0% | 보통 |
| modimport2000 | python | -9.1% | 보통 |
| modimport2000 | node | -3.7% | 보통 |
| nanbox20000 | unjit | +0.6% | 보통 |
| nanbox20000 | build | +0.5% | 보통 |
| nanbox20000 | python | +0.5% | 보통 |
| nanbox20000 | node | -2.4% | 보통 |
| dict_str5000 | unjit | +3.1% | 보통 |
| dict_str5000 | compile | +2.6% | 보통 |
| dict_str5000 | build | +2.8% | 보통 |
| bytes_ops | unjit | -0.7% | 보통 |
| bytes_ops | compile | -1.1% | 보통 |
| bytes_ops | build | +4.7% | 보통 |
| slice_ops | unjit | -1.6% | 보통 |
| slice_ops | compile | -13.9% | 개선 |
| slice_ops | build | +0.1% | 보통 |

## 15. Historical Comparison

이전 결과(20261129-175843) 대비 10% 초과 변동 항목은 §14의 판정 열(회귀/개선)과 같으므로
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

