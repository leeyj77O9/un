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

- 측정 일시: 2026-11-28 08:20:57 +09:00
- ENV|un|os=Un 0.1.0|plat=windows|arch=X64|cpu=16|64=true|depth=1000
- ENV|node|os=Windows 10 Home|plat=win32|arch=x64|cpu=16|64=true|model=AMD Ryzen 7 9800X3D 8-Core Processor           
- ENV|python|os=Windows-10-10.0.19045-SP0|plat=win32|arch=AMD64|cpu=16|64=True|impl=CPython|version=3.13.17
- ENV|un_commit|ed6702b
- 측정 커밋: ed6702b
- Un 실행 파일: `rust\target\release\un.exe` (UV_JIT=0은 VM, 기본은 JIT)

## 3. Executive Summary

- Un JIT은 Python보다 기하평균 **3.647x 빠르다**.
- Un JIT은 Node.js보다 기하평균 **18.846x 느리다**.
- Un VM은 Python보다 기하평균 **2.408x 느리다**.
- Un VM은 Node.js보다 기하평균 **165.478x 느리다**.
- Python은 Node.js보다 기하평균 **68.724x 느리다**.
- Un VM은 순수 인터프리터라 Int 루프 구간에서 JIT보다 수백 배 느리다. JIT 범위(IntVec/IntDict/class-method intrinsic)를 벗어나면 VM과 동일하게 인터프리터로 실행되어 두 값은 같아진다.

### 기하평균 요약

| 지표 (기하평균) | 값 | 해석 |
|---|---|---|
| Un JIT / Python | 3.647x | >1 = Un이 빠름 |
| Un JIT / Node.js | 0.053x  | >1 = Un이 빠름 |
| Un VM / Python | 0.415x | >1 = Un이 빠름 |
| Un VM / Node.js  | 0.006x  | >1 = Un이 빠름 |
| Python / Node.js | 0.015x  | >1 = Python이 빠름 |

## 4. Results (all)

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1006.0255 | 2.9007 | 2.8571 | 2.9046 | 2332.7620 | 9.5693 | 804.207 | 3.299 |
| fib24 | 1 | 133.4117 | 1.9305 | 130.1557 | 0.1310 | 3.1479 | 0.2691 | 1.631 | 0.139 |
| native_fib24 | 1 | 135.8671 | 131.7466 | 135.2971 | 0.1304 | 3.1386 | 0.2681 | 0.024 | 0.002 |
| nested_sum_200 | 40000 | 6.8643 | 0.0182 | 0.0114 | 0.0121 | 16.0237 | 0.0469 | 880.423 | 2.577 |
| qsort500 | 500 | 12.0800 | 0.8223 | 14.4286 | 1.3603 | 0.8852 | 0.0967 | 1.076 | 0.118 |
| mergesort1000 | 1000 | 29.9882 | 1.5209 | 31.1429 | 1.5211 | 2.2110 | 0.0653 | 1.454 | 0.043 |
| rle1994 | 1994 | 5.3867 | 5.1548 | 7.8571 | 4.2036 | 2.3001 | 0.0356 | 0.446 | 0.007 |
| dict5000 | 10000 | 2.5139 | 0.2602 | 2.4286 | 0.6077 | 5.2681 | 0.1400 | 20.246 | 0.538 |
| iter10000 | 30000 | 14.2815 | 15.3044 | 24.8571 | 2.0289 | 4.5597 | 0.1565 | 0.298 | 0.010 |
| math10000 | 10000 | 14.0054 | 0.0283 | 0.0257 | 0.0273 | 4.6319 | 0.0626 | 163.671 | 2.212 |
| class1000 | 1000 | 2.7051 | 0.5933 | 1.9471 | 0.2627 | 1.3048 | 0.0063 | 2.199 | 0.011 |
| sieve30000 | 30000 | 38.2831 | 2.4781 | 42.7143 | 3.7270 | 14.0086 | 0.2233 | 5.653 | 0.090 |
| matrix48 | 110592 | 44.3374 | 11.3307 | 58.4286 | 5.4399 | 21.9131 | 0.2036 | 1.934 | 0.018 |
| sin20000 | 20000 | 16.4530 | 0.5392 | 0.5357 | 0.5384 | 5.6841 | 0.1503 | 10.542 | 0.279 |
| call200000 | 200000 | 202.6053 | 0.6851 | 154.0329 | 8.3742 | 137.3314 | 3.8171 | 200.455 | 5.572 |
| regex6000 | 6000 | 1.5183 | 1.2984 | 240.8571 | 71.2160 | 2.6735 | 0.0739 | 2.059 | 0.057 |
| str_unicode | 2000 | 3.7661 | 3.7044 | 2.4286 | 0.6741 | 2.2845 | 0.1803 | 0.617 | 0.049 |
| except10000 | 10000 | 3.5353 | 0.0264 | 0.0000 | 0.0244 | 3.2734 | 0.0215 | 123.992 | 0.814 |
| match20000 | 20000 | 28.4599 | 30.5361 | 20.8571 | 0.8481 | 10.0849 | 0.0489 | 0.330 | 0.002 |
| closure20000 | 20000 | 19.8427 | 20.7016 | 22.8571 | 1.7529 | 7.5174 | 0.0286 | 0.363 | 0.001 |
| inherit1000 | 1000 | 1.8128 | 1.8993 | 1.7143 | 0.1713 | 0.9598 | 0.0182 | 0.505 | 0.010 |
| set5000 | 5000 | 4.6511 | 4.6625 | 5.5714 | 1.5236 | 1.8325 | 0.0333 | 0.393 | 0.007 |
| enum10000 | 10000 | 7.1343 | 7.0123 | 7.1429 | 0.6114 | 4.6572 | 0.0123 | 0.664 | 0.002 |
| modimport2000 | 2000 | 0.3932 | 0.0044 | 0.0000 | 0.0031 | 0.3381 | 0.0026 | 76.841 | 0.591 |
| nanbox20000 | 20000 | 12.1785 | 12.1217 | 0.0000 | 0.0271 | 7.3309 | 0.0165 | 0.605 | 0.001 |
| dict_str5000 | 10000 | 6.3216 | 5.5181 | 15.7143 | 4.1406 | N/A | N/A | N/A | N/A |
| bytes_ops | 10000 | 13.5966 | 13.6293 | 12.7143 | 1.7146 | N/A | N/A | N/A | N/A |
| slice_ops | 4000 | 4.2782 | 4.2326 | 7.8571 | 1.4237 | N/A | N/A | N/A | N/A |

## 5. Basic operations

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1006.0255 | 2.9007 | 2.8571 | 2.9046 | 2332.7620 | 9.5693 | 804.207 | 3.299 |

## 6. Control flow

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| nested_sum_200 | 40000 | 6.8643 | 0.0182 | 0.0114 | 0.0121 | 16.0237 | 0.0469 | 880.423 | 2.577 |
| sieve30000 | 30000 | 38.2831 | 2.4781 | 42.7143 | 3.7270 | 14.0086 | 0.2233 | 5.653 | 0.090 |

## 7. Function calls

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| call200000 | 200000 | 202.6053 | 0.6851 | 154.0329 | 8.3742 | 137.3314 | 3.8171 | 200.455 | 5.572 |
| fib24 | 1 | 133.4117 | 1.9305 | 130.1557 | 0.1310 | 3.1479 | 0.2691 | 1.631 | 0.139 |

## 8. Collections

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| dict5000 | 10000 | 2.5139 | 0.2602 | 2.4286 | 0.6077 | 5.2681 | 0.1400 | 20.246 | 0.538 |
| class1000 | 1000 | 2.7051 | 0.5933 | 1.9471 | 0.2627 | 1.3048 | 0.0063 | 2.199 | 0.011 |
| rle1994 | 1994 | 5.3867 | 5.1548 | 7.8571 | 4.2036 | 2.3001 | 0.0356 | 0.446 | 0.007 |

## 9. Algorithms

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| qsort500 | 500 | 12.0800 | 0.8223 | 14.4286 | 1.3603 | 0.8852 | 0.0967 | 1.076 | 0.118 |
| mergesort1000 | 1000 | 29.9882 | 1.5209 | 31.1429 | 1.5211 | 2.2110 | 0.0653 | 1.454 | 0.043 |
| matrix48 | 110592 | 44.3374 | 11.3307 | 58.4286 | 5.4399 | 21.9131 | 0.2036 | 1.934 | 0.018 |
| math10000 | 10000 | 14.0054 | 0.0283 | 0.0257 | 0.0273 | 4.6319 | 0.0626 | 163.671 | 2.212 |
| sin20000 | 20000 | 16.4530 | 0.5392 | 0.5357 | 0.5384 | 5.6841 | 0.1503 | 10.542 | 0.279 |
| regex6000 | 6000 | 1.5183 | 1.2984 | 240.8571 | 71.2160 | 2.6735 | 0.0739 | 2.059 | 0.057 |
| iter10000 | 30000 | 14.2815 | 15.3044 | 24.8571 | 2.0289 | 4.5597 | 0.1565 | 0.298 | 0.010 |

## 10. Runtime & Memory

Un에는 힙 메모리 측정 API가 없어서 VM/JIT의 heap 사용량은 측정하지 못한다. Node와 Python은
인터프리터 heap(heapUsed / tracemalloc)만 측정하며 RSS는 아니다.

| Benchmark | Node heap delta (MB) | Python heap delta (MB) |
|---|---:|---:|
| int_ops | 0.239 | 0.000 |
| fib24 | 0.730 | 0.000 |
| native_fib24 | 0.875 | 0.000 |
| nested_sum_200 | 0.738 | 0.000 |
| qsort500 | 0.224 | 0.007 |
| mergesort1000 | 1.195 | 0.015 |
| rle1994 | 1.097 | 0.000 |
| dict5000 | 1.244 | 0.000 |
| iter10000 | 0.333 | 0.001 |
| math10000 | 0.912 | 0.000 |
| class1000 | 0.437 | 0.000 |
| sieve30000 | 1.934 | 0.000 |
| matrix48 | 1.174 | 0.000 |
| sin20000 | 0.894 | 0.000 |
| call200000 | 0.895 | 0.000 |
| regex6000 | 1.492 | 0.000 |
| str_unicode | 0.709 | 0.000 |
| except10000 | 0.725 | 0.000 |
| match20000 | 0.570 | 0.000 |
| closure20000 | 0.693 | 0.000 |
| inherit1000 | -0.135 | 0.000 |
| set5000 | 1.151 | 0.000 |
| enum10000 | 0.875 | 0.000 |
| modimport2000 | 0.027 | 0.000 |
| nanbox20000 | 0.751 | 0.000 |
| dict_str5000 | N/A | N/A |
| bytes_ops | N/A | N/A |
| slice_ops | N/A | N/A |

## 11. Concurrency

- **N/A** — Un의 pool/go/lock은 단일 스레드 협력형 shim이므로(TD-39)
  진정한 병렬성을 측정할 수 없고, 언어별 동시성 모델이 달라 공정할 비교가 성립하지 않는다.

### Native/Exe 픽스처 주의 (2026-11-28)
- regex6000, str_unicode: plain core에 re.find_all, str.split, to_upper가 없어
  문자 스캔/리터럴 기반 근사 픽스처다. 같은 알고리즘이 아니므로 VM/JIT/Python/Node와
  직접 비교하지 말 것.
- closure20000: 캡처 lambda 대신 annotated class 기반 캡처로 대체했다.
- set5000: core에 set.add/in lowering이 없어 dict[int,int] 기반으로 대체했다.
- matrix48: 중첩 리스트 인덱싱 대신 평면 list[int]를 사용한다(체크섬 동일).
- inherit1000: 정수 보간 f-string 대신 상수 문자열을 사용한다(메서드 동작 동일).
- modimport2000: 동일 파일 내 2단계 호출로 대체했다(실제 사용자 모듈 import 아님).
- nanbox20000: core의 정수 전용 // 제한으로 float(i // 3)를 사용한다(양수 입력 동일).
- dict_str5000: core 제한으로 키 생성을 측정 구간에 포함한다.
- slice_ops: for v in xs[2:8] 형태로 Slice lowering을 유지한다.

## 12. Overall Comparison

6레인 전체 결과는 §4 Results (all)과 완전히 같다. 중복 표를 생략하고 §4를 기준으로 사용한다.
원시 통계는 bench/results/<timestamp>/results.json, 요약 차트와 CV/95% CI/이상치는
bench/report.html에서 확인할 수 있다.

## 13. Performance Analysis

- 전반적으로 Un JIT은 Python보다 기하평균 **3.647x 빠르다**.
- 전반적으로 Un JIT은 Node.js보다 기하평균 **18.846배 느리다**.
- Int 루프로 이루어진 구간은 Native로 컴파일된다: int_ops는 Python보다 804.207x, call200000은 200.455x(Int 함수의 native 직접 호출), nested_sum_200은 880.423x 빠르다.
- Node.js와 비교해서도 Int 루프 구간의 Un JIT은 강하다: int_ops 3.299x, call200000 5.572x, nested_sum_200 2.577x (1보다 크면 Un이 빠름).
- 아직 인터프리터로 실행되는 구간: 고차 함수·클로저(qsort500), 문자열/정규식, 객체 메서드 다발, math10000/sin20000(math 내재 함수, JIT 범위 밖).
- Node가 강한 지점: 문자열/정규식/리스트 기반 정렬/객체 메서드, V8 JIT으로 웜업된 호출 경로.
- Un VM은 순수 인터프리터 실행이라 모든 구간에서 JIT보다 크게 느리다. JIT과 VM의 차이는 위 합성 벤치에서 직접 확인된다.

## 14. Performance Regression

측정 편차는 크지 않지만 기계 상태에 좌우된다. 10% 초과 증가만 회귀로 표시한다.
비교 기준: bench\results\20261128-080521\results.csv (다른 실행).

| Benchmark | 언어 | 변화 | 판정 |
|---|---|---|---|
| int_ops | unjit | +1.9% | 보통 |
| int_ops | compile | +0.0% | 보통 |
| int_ops | build | +1.5% | 보통 |
| int_ops | python | -1.4% | 보통 |
| int_ops | node | +0.0% | 보통 |
| fib24 | unjit | -2.5% | 보통 |
| fib24 | compile | -1.6% | 보통 |
| fib24 | build | +0.7% | 보통 |
| fib24 | python | -1.1% | 보통 |
| fib24 | node | +0.3% | 보통 |
| native_fib24 | unjit | -3.9% | 보통 |
| native_fib24 | compile | +5.9% | 보통 |
| native_fib24 | build | +0.4% | 보통 |
| native_fib24 | python | -1.5% | 보통 |
| native_fib24 | node | -0.3% | 보통 |
| nested_sum_200 | unjit | +0.6% | 보통 |
| nested_sum_200 | compile | +0.0% | 보통 |
| nested_sum_200 | build | +5.6% | 보통 |
| nested_sum_200 | python | +2.4% | 보통 |
| nested_sum_200 | node | -3.3% | 보통 |
| qsort500 | unjit | -2.3% | 보통 |
| qsort500 | compile | +0.0% | 보통 |
| qsort500 | build | -0.1% | 보통 |
| qsort500 | python | +2.3% | 보통 |
| qsort500 | node | -25.4% | 개선 |
| mergesort1000 | unjit | -0.8% | 보통 |
| mergesort1000 | compile | -0.5% | 보통 |
| mergesort1000 | build | +0.6% | 보통 |
| mergesort1000 | python | +1.5% | 보통 |
| mergesort1000 | node | -1.8% | 보통 |
| rle1994 | unjit | +0.9% | 보통 |
| rle1994 | compile | -3.5% | 보통 |
| rle1994 | build | -0.6% | 보통 |
| rle1994 | python | -5.3% | 보통 |
| rle1994 | node | +20.3% | 회귀 |
| dict5000 | unjit | -0.3% | 보통 |
| dict5000 | compile | +0.0% | 보통 |
| dict5000 | build | -0.2% | 보통 |
| dict5000 | python | -3.0% | 보통 |
| dict5000 | node | +16.4% | 회귀 |
| iter10000 | unjit | +1.3% | 보통 |
| iter10000 | compile | -1.1% | 보통 |
| iter10000 | build | -0.5% | 보통 |
| iter10000 | python | -2.1% | 보통 |
| iter10000 | node | +8.2% | 보통 |
| math10000 | unjit | +1.4% | 보통 |
| math10000 | compile | +0.0% | 보통 |
| math10000 | build | -2.7% | 보통 |
| math10000 | python | +4.5% | 보통 |
| math10000 | node | +0.2% | 보통 |
| class1000 | unjit | -0.8% | 보통 |
| class1000 | compile | +0.3% | 보통 |
| class1000 | build | -0.3% | 보통 |
| class1000 | python | +0.0% | 보통 |
| class1000 | node | -21.2% | 개선 |
| sieve30000 | unjit | +0.1% | 보통 |
| sieve30000 | compile | -0.7% | 보통 |
| sieve30000 | build | +1.7% | 보통 |
| sieve30000 | python | -0.6% | 보통 |
| sieve30000 | node | +8.2% | 보통 |
| matrix48 | unjit | +0.0% | 보통 |
| matrix48 | compile | -1.0% | 보통 |
| matrix48 | build | +0.1% | 보통 |
| matrix48 | python | +3.0% | 보통 |
| matrix48 | node | -1.9% | 보통 |
| sin20000 | unjit | +0.0% | 보통 |
| sin20000 | compile | -0.5% | 보통 |
| sin20000 | build | +0.2% | 보통 |
| sin20000 | python | +0.9% | 보통 |
| sin20000 | node | -3.9% | 보통 |
| call200000 | unjit | -0.2% | 보통 |
| call200000 | compile | -10.6% | 개선 |
| call200000 | build | +0.0% | 보통 |
| call200000 | python | -0.9% | 보통 |
| call200000 | node | -2.1% | 보통 |
| regex6000 | unjit | -0.4% | 보통 |
| regex6000 | compile | -1.6% | 보통 |
| regex6000 | build | +0.3% | 보통 |
| regex6000 | python | -2.3% | 보통 |
| regex6000 | node | -1.9% | 보통 |
| str_unicode | unjit | +0.3% | 보통 |
| str_unicode | compile | +0.0% | 보통 |
| str_unicode | build | -4.7% | 보통 |
| str_unicode | python | -1.6% | 보통 |
| str_unicode | node | -23.6% | 개선 |
| except10000 | unjit | +0.0% | 보통 |
| except10000 | build | +0.0% | 보통 |
| except10000 | python | -0.3% | 보통 |
| except10000 | node | +0.9% | 보통 |
| match20000 | unjit | -0.5% | 보통 |
| match20000 | compile | -2.0% | 보통 |
| match20000 | build | +0.1% | 보통 |
| match20000 | python | +1.2% | 보통 |
| match20000 | node | -38.8% | 개선 |
| closure20000 | unjit | -0.1% | 보통 |
| closure20000 | compile | +0.6% | 보통 |
| closure20000 | build | +0.2% | 보통 |
| closure20000 | python | -1.0% | 보통 |
| closure20000 | node | +0.4% | 보통 |
| inherit1000 | unjit | -1.3% | 보통 |
| inherit1000 | compile | +0.0% | 보통 |
| inherit1000 | build | -1.3% | 보통 |
| inherit1000 | python | -0.3% | 보통 |
| inherit1000 | node | +56.9% | 회귀 |
| set5000 | unjit | -1.8% | 보통 |
| set5000 | compile | +2.6% | 보통 |
| set5000 | build | -0.6% | 보통 |
| set5000 | python | +1.3% | 보통 |
| set5000 | node | +0.3% | 보통 |
| enum10000 | unjit | -0.2% | 보통 |
| enum10000 | compile | -3.8% | 보통 |
| enum10000 | build | -0.7% | 보통 |
| enum10000 | python | -4.4% | 보통 |
| enum10000 | node | -3.1% | 보통 |
| modimport2000 | unjit | +0.0% | 보통 |
| modimport2000 | build | +0.0% | 보통 |
| modimport2000 | python | +0.4% | 보통 |
| modimport2000 | node | -3.7% | 보통 |
| nanbox20000 | unjit | +0.7% | 보통 |
| nanbox20000 | build | +0.0% | 보통 |
| nanbox20000 | python | -3.3% | 보통 |
| nanbox20000 | node | +1.2% | 보통 |
| dict_str5000 | unjit | +1.5% | 보통 |
| dict_str5000 | compile | -1.8% | 보통 |
| dict_str5000 | build | -0.5% | 보통 |
| bytes_ops | unjit | +0.3% | 보통 |
| bytes_ops | compile | +0.0% | 보통 |
| bytes_ops | build | -3.9% | 보통 |
| slice_ops | unjit | -2.1% | 보통 |
| slice_ops | compile | +3.8% | 보통 |
| slice_ops | build | -2.7% | 보통 |

## 15. Historical Comparison

이전 결과(20261128-080521) 대비 10% 초과 변동 항목은 §14의 판정 열(회귀/개선)과 같으므로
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

