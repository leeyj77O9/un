# BENCHMARK.md

Un 벤치마크 결과입니다. 실행: `scripts\bench.ps1 -Group all -Report` (Windows)

## 1. Benchmark Overview

Un(Rust 바이트코드 컴파일러 + 레지스터 VM + Cranelift JIT)을 CPython 3.13과 Node.js 26과
비교하기 위한 벤치마크다. 각 테스트는 bench/<name>.un, bench/node/<name>.mjs,
bench/python/<name>.py의 세 파일이 **같은 알고리즘, 같은 입력, 같은 검증**을 공유한다.

| 노드 | 내용 |
|---|---|
| 측정 언어 | Un VM (UV_JIT=0), Un JIT(기본), standalone exe(un build), CPython, Node.js |
| 측정 방식 | 언어 3레인(Un VM/Un JIT, Python, Node): 워밍업 2회 → reps=7회 / Exe: 워밍업 1회 + 7회, Median 비교 |
| 저장 위치 | bench/results/<timestamp>/results.csv, results.json, results.md |
| 보고서 | 이 문서(BENCHMARK.md)은 -Report로 자동 생성된다 |
| 비교 지표 | 중앙값, 종합은 기하평균(∏ rᵢ^(1/n)) |

## 2. Environment

- 측정 일시: 2026-11-30 17:32:37 +09:00
- ENV|un|os=Un 0.1.0|plat=windows|arch=X64|cpu=16|64=true|depth=1000
- ENV|node|os=Windows 10 Home|plat=win32|arch=x64|cpu=16|64=true|model=AMD Ryzen 7 9800X3D 8-Core Processor           
- ENV|python|os=Windows-10-10.0.19045-SP0|plat=win32|arch=AMD64|cpu=16|64=True|impl=CPython|version=3.13.17
- ENV|un_commit|86249ea
- 측정 커밋: 86249ea
- Un 실행 파일: `rust\target\release\un.exe` (UV_JIT=0은 VM, 기본은 JIT)

## 3. Executive Summary

- Un JIT은 Python보다 기하평균 **3.730x 빠르다**.
- Un JIT은 Node.js보다 기하평균 **18.371x 느리다**.
- Un VM은 Python보다 기하평균 **2.503x 느리다**.
- Un VM은 Node.js보다 기하평균 **171.516x 느리다**.
- Python은 Node.js보다 기하평균 **68.534x 느리다**.
- Un VM은 순수 인터프리터라 Int 루프 구간에서 JIT보다 수백 배 느리다. JIT 범위(IntVec/IntDict/class-method intrinsic)를 벗어나면 VM과 동일하게 인터프리터로 실행되어 두 값은 같아진다.

### 기하평균 요약

| 지표 (기하평균) | 값 | 해석 |
|---|---|---|
| Un JIT / Python | 3.730x | >1 = Un이 빠름 |
| Un JIT / Node.js | 0.054x  | >1 = Un이 빠름 |
| Un VM / Python | 0.400x | >1 = Un이 빠름 |
| Un VM / Node.js  | 0.006x  | >1 = Un이 빠름 |
| Python / Node.js | 0.015x  | >1 = Python이 빠름 |

## 4. Results (all)

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1211.2411 | 3.0675 | 2.9336 | 2677.4781 | 10.0169 | 872.853 | 3.265 |
| fib24 | 1 | 158.3645 | 1.9461 | 0.1405 | 3.3050 | 0.2676 | 1.698 | 0.138 |
| native_fib24 | 1 | 145.9592 | 135.7282 | 0.1378 | 3.3045 | 0.2664 | 0.024 | 0.002 |
| nested_sum_200 | 40000 | 7.0508 | 0.0181 | 0.0121 | 17.3447 | 0.0230 | 958.271 | 1.271 |
| qsort500 | 500 | 11.7555 | 0.8497 | 1.4946 | 0.8599 | 0.0894 | 1.012 | 0.105 |
| mergesort1000 | 1000 | 30.7515 | 1.5388 | 1.6759 | 2.2377 | 0.0942 | 1.454 | 0.061 |
| rle1994 | 1994 | 5.4245 | 5.3011 | 2.1233 | 2.4789 | 0.0435 | 0.468 | 0.008 |
| dict5000 | 10000 | 2.5100 | 0.2619 | 0.6640 | 5.9257 | 0.1184 | 22.626 | 0.452 |
| iter10000 | 30000 | 15.2035 | 15.9983 | 1.3177 | 4.9087 | 0.2047 | 0.307 | 0.013 |
| math10000 | 10000 | 14.9290 | 0.0263 | 0.0285 | 4.7802 | 0.0627 | 181.757 | 2.384 |
| class1000 | 1000 | 2.7428 | 0.5822 | 0.1527 | 1.3295 | 0.0071 | 2.284 | 0.012 |
| sieve30000 | 30000 | 55.0478 | 2.4613 | 1.9377 | 14.6400 | 0.2485 | 5.948 | 0.101 |
| matrix48 | 110592 | 45.8710 | 11.4331 | 4.6169 | 21.8861 | 0.2127 | 1.914 | 0.019 |
| sin20000 | 20000 | 16.6804 | 0.5430 | 0.6049 | 5.8286 | 0.1543 | 10.734 | 0.284 |
| call200000 | 200000 | 358.5178 | 0.6858 | 0.7471 | 140.4946 | 3.8197 | 204.862 | 5.570 |
| regex6000 | 6000 | 1.6190 | 1.2681 | 1.4433 | 2.6829 | 0.0952 | 2.116 | 0.075 |
| str_unicode | 2000 | 3.8384 | 3.6932 | 0.8297 | 2.3297 | 0.1882 | 0.631 | 0.051 |
| except10000 | 10000 | 3.6297 | 0.0265 | 0.0244 | 3.4006 | 0.0216 | 128.325 | 0.815 |
| match20000 | 20000 | 29.7244 | 31.5830 | 0.0303 | 10.1689 | 0.0523 | 0.322 | 0.002 |
| closure20000 | 20000 | 21.1692 | 21.1305 | 0.2087 | 7.5341 | 0.0278 | 0.357 | 0.001 |
| inherit1000 | 1000 | 1.8219 | 1.9705 | 0.3346 | 0.9760 | 0.0207 | 0.495 | 0.011 |
| set5000 | 5000 | 4.7131 | 4.6413 | 0.7894 | 1.8572 | 0.0414 | 0.400 | 0.009 |
| enum10000 | 10000 | 7.1554 | 7.4386 | 0.4649 | 4.9287 | 0.0124 | 0.663 | 0.002 |
| modimport2000 | 2000 | 0.3855 | 0.0046 | 0.0030 | 0.3373 | 0.0027 | 73.326 | 0.587 |
| nanbox20000 | 20000 | 12.7150 | 12.2820 | 0.0310 | 7.4371 | 0.0166 | 0.606 | 0.001 |
| dict_str5000 | 10000 | 5.6243 | 5.6091 | 1.2707 | N/A | N/A | N/A | N/A |
| bytes_ops | 10000 | 14.2006 | 14.1400 | 1.8464 | N/A | N/A | N/A | N/A |
| slice_ops | 4000 | 4.5700 | 5.2913 | 1.4004 | N/A | N/A | N/A | N/A |

## 5. Basic operations

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1211.2411 | 3.0675 | 2.9336 | 2677.4781 | 10.0169 | 872.853 | 3.265 |

## 6. Control flow

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| nested_sum_200 | 40000 | 7.0508 | 0.0181 | 0.0121 | 17.3447 | 0.0230 | 958.271 | 1.271 |
| sieve30000 | 30000 | 55.0478 | 2.4613 | 1.9377 | 14.6400 | 0.2485 | 5.948 | 0.101 |

## 7. Function calls

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| call200000 | 200000 | 358.5178 | 0.6858 | 0.7471 | 140.4946 | 3.8197 | 204.862 | 5.570 |
| fib24 | 1 | 158.3645 | 1.9461 | 0.1405 | 3.3050 | 0.2676 | 1.698 | 0.138 |

## 8. Collections

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| dict5000 | 10000 | 2.5100 | 0.2619 | 0.6640 | 5.9257 | 0.1184 | 22.626 | 0.452 |
| class1000 | 1000 | 2.7428 | 0.5822 | 0.1527 | 1.3295 | 0.0071 | 2.284 | 0.012 |
| rle1994 | 1994 | 5.4245 | 5.3011 | 2.1233 | 2.4789 | 0.0435 | 0.468 | 0.008 |

## 9. Algorithms

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| qsort500 | 500 | 11.7555 | 0.8497 | 1.4946 | 0.8599 | 0.0894 | 1.012 | 0.105 |
| mergesort1000 | 1000 | 30.7515 | 1.5388 | 1.6759 | 2.2377 | 0.0942 | 1.454 | 0.061 |
| matrix48 | 110592 | 45.8710 | 11.4331 | 4.6169 | 21.8861 | 0.2127 | 1.914 | 0.019 |
| math10000 | 10000 | 14.9290 | 0.0263 | 0.0285 | 4.7802 | 0.0627 | 181.757 | 2.384 |
| sin20000 | 20000 | 16.6804 | 0.5430 | 0.6049 | 5.8286 | 0.1543 | 10.734 | 0.284 |
| regex6000 | 6000 | 1.6190 | 1.2681 | 1.4433 | 2.6829 | 0.0952 | 2.116 | 0.075 |
| iter10000 | 30000 | 15.2035 | 15.9983 | 1.3177 | 4.9087 | 0.2047 | 0.307 | 0.013 |

## 10. Runtime & Memory

Un에는 힙 메모리 측정 API가 없어서 VM/JIT의 heap 사용량은 측정하지 못한다. Node와 Python은
인터프리터 heap(heapUsed / tracemalloc)만 측정하며 RSS는 아니다.

| Benchmark | Node heap delta (MB) | Python heap delta (MB) |
|---|---:|---:|
| int_ops | 0.724 | 0.000 |
| fib24 | 0.873 | 0.000 |
| native_fib24 | 0.873 | 0.000 |
| nested_sum_200 | 0.767 | 0.000 |
| qsort500 | 0.140 | 0.007 |
| mergesort1000 | 0.258 | 0.015 |
| rle1994 | 1.099 | 0.000 |
| dict5000 | 1.098 | 0.000 |
| iter10000 | 0.891 | 0.001 |
| math10000 | 0.764 | 0.000 |
| class1000 | -0.285 | 0.000 |
| sieve30000 | 1.817 | 0.000 |
| matrix48 | 1.235 | 0.000 |
| sin20000 | 0.973 | 0.000 |
| call200000 | 0.911 | 0.000 |
| regex6000 | 1.245 | 0.000 |
| str_unicode | 1.442 | 0.000 |
| except10000 | 0.728 | 0.000 |
| match20000 | 1.152 | 0.000 |
| closure20000 | 0.773 | 0.000 |
| inherit1000 | -0.833 | 0.000 |
| set5000 | 0.461 | 0.000 |
| enum10000 | 0.725 | 0.000 |
| modimport2000 | 0.103 | 0.000 |
| nanbox20000 | 0.766 | 0.000 |
| dict_str5000 | N/A | N/A |
| bytes_ops | N/A | N/A |
| slice_ops | N/A | N/A |

## 11. Concurrency

- **N/A** — Un의 pool/go/lock은 단일 스레드 협력형 shim이므로(TD-39)
  진정한 병렬성을 측정할 수 없고, 언어별 동시성 모델이 달라 공정할 비교가 성립하지 않는다.

### Exe 픽스처 상태 (2026-11-28)
- re.find_all/re.split, str.split/to_upper, set.add/contains/in, 중첩 리스트,
  f-string 정수 보간, float //와 %, list[str].add, Slice 대입, lambda func 타입,
  loop-local annotated list, 파생 __init__의 상속 필드 쓰기는 plain core에서
  구현되어 각 픽스처가 원본 알고리즘을 사용한다(기대값 VM/plain 동일 확인).
- modimport2000: exe 레인은 실제 사용자 모듈 import를 사용한다.

## 12. Overall Comparison

5레인 전체 결과는 §4 Results (all)과 완전히 같다. 중복 표를 생략하고 §4를 기준으로 사용한다.
원시 통계는 bench/results/<timestamp>/results.json, 요약 차트와 CV/95% CI/이상치는
bench/report.html에서 확인할 수 있다.

## 13. Performance Analysis

- 전반적으로 Un JIT은 Python보다 기하평균 **3.730x 빠르다**.
- 전반적으로 Un JIT은 Node.js보다 기하평균 **18.371배 느리다**.
- Int 루프로 이루어진 구간은 Native로 컴파일된다: int_ops는 Python보다 872.853x, call200000은 204.862x(Int 함수의 native 직접 호출), nested_sum_200은 958.271x 빠르다.
- Node.js와 비교해서도 Int 루프 구간의 Un JIT은 강하다: int_ops 3.265x, call200000 5.570x, nested_sum_200 1.271x (1보다 크면 Un이 빠름).
- 아직 인터프리터로 실행되는 구간: 고차 함수·클로저(qsort500), 문자열/정규식, 객체 메서드 다발, math10000/sin20000(math 내재 함수, JIT 범위 밖).
- Node가 강한 지점: 문자열/정규식/리스트 기반 정렬/객체 메서드, V8 JIT으로 웜업된 호출 경로.
- Un VM은 순수 인터프리터 실행이라 모든 구간에서 JIT보다 크게 느리다. JIT과 VM의 차이는 위 합성 벤치에서 직접 확인된다.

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

