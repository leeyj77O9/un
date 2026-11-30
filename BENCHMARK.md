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

- 측정 일시: 2026-11-30 17:56:51 +09:00
- ENV|un|os=Un 0.1.0|plat=windows|arch=X64|cpu=16|64=true|depth=1000
- ENV|node|os=Windows 10 Home|plat=win32|arch=x64|cpu=16|64=true|model=AMD Ryzen 7 9800X3D 8-Core Processor           
- ENV|python|os=Windows-10-10.0.19045-SP0|plat=win32|arch=AMD64|cpu=16|64=True|impl=CPython|version=3.13.17
- ENV|un_commit|46b5b9d
- 측정 커밋: 46b5b9d
- Un 실행 파일: `rust\target\release\un.exe` (UV_JIT=0은 VM, 기본은 JIT)

## 3. Executive Summary

- Un JIT은 Python보다 기하평균 **3.694x 빠르다**.
- Un JIT은 Node.js보다 기하평균 **18.244x 느리다**.
- Un VM은 Python보다 기하평균 **2.378x 느리다**.
- Un VM은 Node.js보다 기하평균 **160.304x 느리다**.
- Python은 Node.js보다 기하평균 **67.400x 느리다**.
- Un VM은 순수 인터프리터라 Int 루프 구간에서 JIT보다 수백 배 느리다. JIT 범위(IntVec/IntDict/class-method intrinsic)를 벗어나면 VM과 동일하게 인터프리터로 실행되어 두 값은 같아진다.

### 기하평균 요약

| 지표 (기하평균) | 값 | 해석 |
|---|---|---|
| Un JIT / Python | 3.694x | >1 = Un이 빠름 |
| Un JIT / Node.js | 0.055x  | >1 = Un이 빠름 |
| Un VM / Python | 0.420x | >1 = Un이 빠름 |
| Un VM / Node.js  | 0.006x  | >1 = Un이 빠름 |
| Python / Node.js | 0.015x  | >1 = Python이 빠름 |

## 4. Results (all)

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1034.6630 | 2.8684 | 2.8699 | 2409.8102 | 9.5899 | 840.123 | 3.343 |
| fib24 | 1 | 139.0944 | 1.9403 | 0.1361 | 3.3397 | 0.2674 | 1.721 | 0.138 |
| native_fib24 | 1 | 139.2621 | 138.1866 | 0.1340 | 3.1382 | 0.2662 | 0.023 | 0.002 |
| nested_sum_200 | 40000 | 6.8420 | 0.0182 | 0.0117 | 16.6778 | 0.0463 | 916.363 | 2.544 |
| qsort500 | 500 | 12.5352 | 0.8525 | 1.4366 | 0.8786 | 0.0945 | 1.031 | 0.111 |
| mergesort1000 | 1000 | 30.0126 | 1.5320 | 1.6996 | 2.1221 | 0.0834 | 1.385 | 0.054 |
| rle1994 | 1994 | 5.4019 | 5.5345 | 2.3034 | 2.5434 | 0.0485 | 0.460 | 0.009 |
| dict5000 | 10000 | 2.4594 | 0.2806 | 0.6313 | 5.5128 | 0.1415 | 19.646 | 0.504 |
| iter10000 | 30000 | 14.0048 | 15.2112 | 1.3193 | 4.7318 | 0.2171 | 0.311 | 0.014 |
| math10000 | 10000 | 14.4595 | 0.0263 | 0.0273 | 4.7655 | 0.0621 | 181.198 | 2.361 |
| class1000 | 1000 | 2.7247 | 0.5894 | 0.1471 | 1.3251 | 0.0067 | 2.248 | 0.011 |
| sieve30000 | 30000 | 38.9090 | 2.4457 | 1.9746 | 14.3456 | 0.2349 | 5.866 | 0.096 |
| matrix48 | 110592 | 44.4458 | 11.3654 | 4.2577 | 21.4889 | 0.2113 | 1.891 | 0.019 |
| sin20000 | 20000 | 16.1012 | 0.5383 | 0.5481 | 5.7154 | 0.1517 | 10.617 | 0.282 |
| call200000 | 200000 | 200.9064 | 0.6852 | 0.7621 | 145.5907 | 3.9543 | 212.479 | 5.771 |
| regex6000 | 6000 | 1.4180 | 1.1876 | 1.3854 | 2.6540 | 0.0647 | 2.235 | 0.054 |
| str_unicode | 2000 | 3.9962 | 3.6383 | 0.8449 | 2.3744 | 0.1894 | 0.653 | 0.052 |
| except10000 | 10000 | 3.4802 | 0.0265 | 0.0244 | 3.2626 | 0.0214 | 123.117 | 0.808 |
| match20000 | 20000 | 28.6932 | 31.6055 | 0.0307 | 10.4543 | 0.0677 | 0.331 | 0.002 |
| closure20000 | 20000 | 20.0052 | 21.0226 | 0.1971 | 7.6423 | 0.0285 | 0.364 | 0.001 |
| inherit1000 | 1000 | 1.9108 | 1.9859 | 0.3176 | 0.9663 | 0.0135 | 0.487 | 0.007 |
| set5000 | 5000 | 4.7175 | 5.0772 | 0.8370 | 1.8864 | 0.0345 | 0.372 | 0.007 |
| enum10000 | 10000 | 7.3039 | 7.1413 | 0.4867 | 4.9371 | 0.0124 | 0.691 | 0.002 |
| modimport2000 | 2000 | 0.3800 | 0.0044 | 0.0030 | 0.3348 | 0.0027 | 76.091 | 0.614 |
| nanbox20000 | 20000 | 13.1981 | 12.1338 | 0.0311 | 7.4138 | 0.0164 | 0.611 | 0.001 |
| dict_str5000 | 10000 | 5.4244 | 5.4429 | 1.2763 | N/A | N/A | N/A | N/A |
| bytes_ops | 10000 | 13.8053 | 14.0030 | 1.8093 | N/A | N/A | N/A | N/A |
| slice_ops | 4000 | 4.4295 | 4.4345 | 1.3361 | N/A | N/A | N/A | N/A |

## 5. Basic operations

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1034.6630 | 2.8684 | 2.8699 | 2409.8102 | 9.5899 | 840.123 | 3.343 |

## 6. Control flow

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| nested_sum_200 | 40000 | 6.8420 | 0.0182 | 0.0117 | 16.6778 | 0.0463 | 916.363 | 2.544 |
| sieve30000 | 30000 | 38.9090 | 2.4457 | 1.9746 | 14.3456 | 0.2349 | 5.866 | 0.096 |

## 7. Function calls

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| call200000 | 200000 | 200.9064 | 0.6852 | 0.7621 | 145.5907 | 3.9543 | 212.479 | 5.771 |
| fib24 | 1 | 139.0944 | 1.9403 | 0.1361 | 3.3397 | 0.2674 | 1.721 | 0.138 |

## 8. Collections

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| dict5000 | 10000 | 2.4594 | 0.2806 | 0.6313 | 5.5128 | 0.1415 | 19.646 | 0.504 |
| class1000 | 1000 | 2.7247 | 0.5894 | 0.1471 | 1.3251 | 0.0067 | 2.248 | 0.011 |
| rle1994 | 1994 | 5.4019 | 5.5345 | 2.3034 | 2.5434 | 0.0485 | 0.460 | 0.009 |

## 9. Algorithms

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| qsort500 | 500 | 12.5352 | 0.8525 | 1.4366 | 0.8786 | 0.0945 | 1.031 | 0.111 |
| mergesort1000 | 1000 | 30.0126 | 1.5320 | 1.6996 | 2.1221 | 0.0834 | 1.385 | 0.054 |
| matrix48 | 110592 | 44.4458 | 11.3654 | 4.2577 | 21.4889 | 0.2113 | 1.891 | 0.019 |
| math10000 | 10000 | 14.4595 | 0.0263 | 0.0273 | 4.7655 | 0.0621 | 181.198 | 2.361 |
| sin20000 | 20000 | 16.1012 | 0.5383 | 0.5481 | 5.7154 | 0.1517 | 10.617 | 0.282 |
| regex6000 | 6000 | 1.4180 | 1.1876 | 1.3854 | 2.6540 | 0.0647 | 2.235 | 0.054 |
| iter10000 | 30000 | 14.0048 | 15.2112 | 1.3193 | 4.7318 | 0.2171 | 0.311 | 0.014 |

## 10. Runtime & Memory

Un에는 힙 메모리 측정 API가 없어서 VM/JIT의 heap 사용량은 측정하지 못한다. Node와 Python은
인터프리터 heap(heapUsed / tracemalloc)만 측정하며 RSS는 아니다.

| Benchmark | Node heap delta (MB) | Python heap delta (MB) |
|---|---:|---:|
| int_ops | 0.871 | 0.000 |
| fib24 | 0.875 | 0.000 |
| native_fib24 | 0.876 | 0.000 |
| nested_sum_200 | 0.897 | 0.000 |
| qsort500 | 0.181 | 0.007 |
| mergesort1000 | 0.356 | 0.015 |
| rle1994 | 1.027 | 0.000 |
| dict5000 | 1.289 | 0.000 |
| iter10000 | 0.847 | 0.001 |
| math10000 | 0.248 | 0.000 |
| class1000 | 0.437 | 0.000 |
| sieve30000 | 1.750 | 0.000 |
| matrix48 | 1.184 | 0.000 |
| sin20000 | 0.736 | 0.000 |
| call200000 | 0.752 | 0.000 |
| regex6000 | 1.376 | 0.000 |
| str_unicode | 1.396 | 0.000 |
| except10000 | 0.737 | 0.000 |
| match20000 | 1.125 | 0.000 |
| closure20000 | 0.768 | 0.000 |
| inherit1000 | -0.107 | 0.000 |
| set5000 | 0.520 | 0.000 |
| enum10000 | 0.084 | 0.000 |
| modimport2000 | 0.232 | 0.000 |
| nanbox20000 | 0.249 | 0.000 |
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

- 전반적으로 Un JIT은 Python보다 기하평균 **3.694x 빠르다**.
- 전반적으로 Un JIT은 Node.js보다 기하평균 **18.244배 느리다**.
- Int 루프로 이루어진 구간은 Native로 컴파일된다: int_ops는 Python보다 840.123x, call200000은 212.479x(Int 함수의 native 직접 호출), nested_sum_200은 916.363x 빠르다.
- Node.js와 비교해서도 Int 루프 구간의 Un JIT은 강하다: int_ops 3.343x, call200000 5.771x, nested_sum_200 2.544x (1보다 크면 Un이 빠름).
- 아직 인터프리터로 실행되는 구간: 고차 함수·클로저(qsort500), 문자열/정규식, 객체 메서드 다발, math10000/sin20000(math 내재 함수, JIT 범위 밖).
- Node가 강한 지점: 문자열/정규식/리스트 기반 정렬/객체 메서드, V8 JIT으로 웜업된 호출 경로.
- Un VM은 순수 인터프리터 실행이라 모든 구간에서 JIT보다 크게 느리다. JIT과 VM의 차이는 위 합성 벤치에서 직접 확인된다.

## 14. Performance Regression

측정 편차는 크지 않지만 기계 상태에 좌우된다. 10% 초과 증가만 회귀로 표시한다.
비교 기준: bench\results\20261130-091034\results.csv (다른 실행).

| Benchmark | 언어 | 변화 | 판정 |
|---|---|---|---|
| int_ops | unjit | +0.3% | 보통 |
| int_ops | build | -0.1% | 보통 |
| int_ops | python | +1.8% | 보통 |
| int_ops | node | -0.5% | 보통 |
| fib24 | unjit | +0.5% | 보통 |
| fib24 | build | +0.7% | 보통 |
| fib24 | python | +2.1% | 보통 |
| fib24 | node | -0.6% | 보통 |
| native_fib24 | unjit | +0.5% | 보통 |
| native_fib24 | build | +1.8% | 보통 |
| native_fib24 | python | -9.2% | 보통 |
| native_fib24 | node | -8.3% | 보통 |
| nested_sum_200 | unjit | +0.0% | 보통 |
| nested_sum_200 | build | -2.1% | 보통 |
| nested_sum_200 | python | +0.1% | 보통 |
| nested_sum_200 | node | +95.4% | 회귀 |
| qsort500 | unjit | -1.6% | 보통 |
| qsort500 | build | -2.8% | 보통 |
| qsort500 | python | +2.0% | 보통 |
| qsort500 | node | +8.1% | 보통 |
| mergesort1000 | unjit | +0.0% | 보통 |
| mergesort1000 | build | -0.7% | 보통 |
| mergesort1000 | python | -1.0% | 보통 |
| mergesort1000 | node | +26.6% | 회귀 |
| rle1994 | unjit | +6.8% | 보통 |
| rle1994 | build | +11.5% | 회귀 |
| rle1994 | python | +10.6% | 회귀 |
| rle1994 | node | +34.7% | 회귀 |
| dict5000 | unjit | +8.4% | 보통 |
| dict5000 | build | -1.3% | 보통 |
| dict5000 | python | -0.2% | 보통 |
| dict5000 | node | -1.1% | 보통 |
| iter10000 | unjit | -2.0% | 보통 |
| iter10000 | build | -5.5% | 보통 |
| iter10000 | python | +1.4% | 보통 |
| iter10000 | node | +4.2% | 보통 |
| math10000 | unjit | -6.1% | 보통 |
| math10000 | build | +0.1% | 보통 |
| math10000 | python | +2.3% | 보통 |
| math10000 | node | -0.8% | 보통 |
| class1000 | unjit | -1.6% | 보통 |
| class1000 | build | -0.2% | 보통 |
| class1000 | python | +1.6% | 보통 |
| class1000 | node | +28.8% | 회귀 |
| sieve30000 | unjit | -6.1% | 보통 |
| sieve30000 | build | -0.8% | 보통 |
| sieve30000 | python | -1.9% | 보통 |
| sieve30000 | node | +19.6% | 회귀 |
| matrix48 | unjit | -3.5% | 보통 |
| matrix48 | build | -1.7% | 보통 |
| matrix48 | python | -3.1% | 보통 |
| matrix48 | node | +0.9% | 보통 |
| sin20000 | unjit | +0.0% | 보통 |
| sin20000 | build | -1.0% | 보통 |
| sin20000 | python | -3.6% | 보통 |
| sin20000 | node | +0.5% | 보통 |
| call200000 | unjit | -0.1% | 보통 |
| call200000 | build | +1.3% | 보통 |
| call200000 | python | +1.9% | 보통 |
| call200000 | node | -1.6% | 보통 |
| regex6000 | unjit | -20.1% | 개선 |
| regex6000 | build | -4.9% | 보통 |
| regex6000 | python | -1.0% | 보통 |
| regex6000 | node | -31.3% | 개선 |
| str_unicode | unjit | -3.0% | 보통 |
| str_unicode | build | +0.6% | 보통 |
| str_unicode | python | +5.6% | 보통 |
| str_unicode | node | -18.9% | 개선 |
| except10000 | unjit | +0.8% | 보통 |
| except10000 | build | +0.0% | 보통 |
| except10000 | python | -0.8% | 보통 |
| except10000 | node | +0.0% | 보통 |
| match20000 | unjit | -1.9% | 보통 |
| match20000 | build | +2.9% | 보통 |
| match20000 | python | +8.3% | 보통 |
| match20000 | node | +10.4% | 회귀 |
| closure20000 | unjit | -1.7% | 보통 |
| closure20000 | build | +0.4% | 보통 |
| closure20000 | python | -0.4% | 보통 |
| closure20000 | node | +1.4% | 보통 |
| inherit1000 | unjit | +4.4% | 보통 |
| inherit1000 | build | +1.3% | 보통 |
| inherit1000 | python | +1.1% | 보통 |
| inherit1000 | node | -27.8% | 개선 |
| set5000 | unjit | +8.4% | 보통 |
| set5000 | build | +0.3% | 보통 |
| set5000 | python | +7.3% | 보통 |
| set5000 | node | +3.3% | 보통 |
| enum10000 | unjit | +0.5% | 보통 |
| enum10000 | build | +3.2% | 보통 |
| enum10000 | python | -3.4% | 보통 |
| enum10000 | node | -0.8% | 보통 |
| modimport2000 | unjit | -4.3% | 보통 |
| modimport2000 | build | +0.0% | 보통 |
| modimport2000 | python | -0.7% | 보통 |
| modimport2000 | node | +3.8% | 보통 |
| nanbox20000 | unjit | +0.6% | 보통 |
| nanbox20000 | build | +0.9% | 보통 |
| nanbox20000 | python | -2.6% | 보통 |
| nanbox20000 | node | +0.0% | 보통 |
| dict_str5000 | unjit | -4.1% | 보통 |
| dict_str5000 | build | -2.2% | 보통 |
| bytes_ops | unjit | -15.8% | 개선 |
| bytes_ops | build | -1.0% | 보통 |
| slice_ops | unjit | -2.1% | 보통 |
| slice_ops | build | +0.0% | 보통 |

## 15. Historical Comparison

이전 결과(20261130-091034) 대비 10% 초과 변동 항목은 §14의 판정 열(회귀/개선)과 같으므로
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

