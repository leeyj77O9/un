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

- 측정 일시: 2026-11-27 05:30:10 +09:00
- ENV|un|os=Un 0.1.0|plat=windows|arch=X64|cpu=16|64=true|depth=1000
- ENV|node|os=Windows 10 Home|plat=win32|arch=x64|cpu=16|64=true|model=AMD Ryzen 7 9800X3D 8-Core Processor           
- ENV|python|os=Windows-10-10.0.19045-SP0|plat=win32|arch=AMD64|cpu=16|64=True|impl=CPython|version=3.13.17
- ENV|un_commit|9526cbb
- 측정 커밋: 9526cbb
- Un 실행 파일: `rust\target\release\un.exe` (UV_JIT=0은 VM, 기본은 JIT)

## 3. Executive Summary

- Un JIT은 Python보다 기하평균 **3.552x 빠르다**.
- Un JIT은 Node.js보다 기하평균 **19.716x 느리다**.
- Un VM은 Python보다 기하평균 **2.423x 느리다**.
- Un VM은 Node.js보다 기하평균 **169.714x 느리다**.
- Python은 Node.js보다 기하평균 **70.035x 느리다**.
- Un VM은 순수 인터프리터라 Int 루프 구간에서 JIT보다 수백 배 느리다. JIT 범위(IntVec/IntDict/class-method intrinsic)를 벗어나면 VM과 동일하게 인터프리터로 실행되어 두 값은 같아진다.

### 기하평균 요약

| 지표 (기하평균) | 값 | 해석 |
|---|---|---|
| Un JIT / Python | 3.552x | >1 = Un이 빠름 |
| Un JIT / Node.js | 0.051x  | >1 = Un이 빠름 |
| Un VM / Python | 0.413x | >1 = Un이 빠름 |
| Un VM / Node.js  | 0.006x  | >1 = Un이 빠름 |
| Python / Node.js | 0.014x  | >1 = Python이 빠름 |

## 4. Results (all)

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1011.4962 | 2.8454 | 2.8571 | 2.8634 | 2379.1149 | 9.5834 | 836.127 | 3.368 |
| fib24 | 1 | 138.3313 | 1.9439 | 136.1829 | 0.1353 | 3.4190 | 0.2699 | 1.759 | 0.139 |
| native_fib24 | 1 | 142.0195 | 133.1074 | 138.4629 | 0.1314 | 3.2924 | 0.2702 | 0.025 | 0.002 |
| nested_sum_200 | 40000 | 6.9193 | 0.0182 | 0.0129 | 0.0116 | 15.7370 | 0.0237 | 864.670 | 1.302 |
| qsort500 | 500 | 11.7541 | 0.8604 | 14.1429 | 1.3679 | 0.8665 | 0.0847 | 1.007 | 0.098 |
| mergesort1000 | 1000 | 29.7212 | 1.5518 | 31.0000 | 1.5656 | 2.2081 | 0.0681 | 1.423 | 0.044 |
| rle1994 | 1994 | 5.3033 | 5.2109 | N/A | N/A | 2.4067 | 0.0425 | 0.462 | 0.008 |
| dict5000 | 10000 | 2.4783 | 0.2604 | 2.5714 | 0.6331 | 5.3894 | 0.1394 | 20.697 | 0.535 |
| iter10000 | 30000 | 14.4389 | 15.9468 | 25.1429 | 2.0667 | 4.7246 | 0.2006 | 0.296 | 0.013 |
| math10000 | 10000 | 15.8566 | 0.0262 | 0.0286 | 0.0260 | 4.6788 | 0.0625 | 178.580 | 2.385 |
| class1000 | 1000 | 3.2301 | 0.6106 | 1.9900 | 0.2712 | 1.3326 | 0.0071 | 2.182 | 0.012 |
| sieve30000 | 30000 | 39.4846 | 2.4501 | 43.7143 | 3.6640 | 13.9806 | 0.2152 | 5.706 | 0.088 |
| matrix48 | 110592 | 43.8171 | 11.8782 | N/A | N/A | 22.0896 | 0.2063 | 1.860 | 0.017 |
| sin20000 | 20000 | 16.1711 | 0.5426 | 0.5457 | 0.5546 | 5.9264 | 0.1520 | 10.922 | 0.280 |
| call200000 | 200000 | 211.0082 | 0.7049 | 157.0186 | 8.5473 | 142.3826 | 3.8201 | 201.990 | 5.419 |
| regex6000 | 6000 | 1.3335 | 1.2642 | N/A | N/A | 2.6535 | 0.0701 | 2.099 | 0.055 |
| str_unicode | 2000 | 3.5631 | 3.8345 | N/A | N/A | 2.4188 | 0.2057 | 0.631 | 0.054 |
| except10000 | 10000 | 3.5249 | 0.0525 | N/A | N/A | 3.2156 | 0.0220 | 61.250 | 0.419 |
| match20000 | 20000 | 29.4484 | 31.7626 | N/A | N/A | 10.0511 | 0.0523 | 0.316 | 0.002 |
| closure20000 | 20000 | 19.2303 | 20.8562 | N/A | N/A | 7.3240 | 0.0280 | 0.351 | 0.001 |
| inherit1000 | 1000 | 1.8766 | 2.0070 | N/A | N/A | 0.9657 | 0.0145 | 0.481 | 0.007 |
| set5000 | 5000 | 6.3432 | 4.8248 | N/A | N/A | 1.7924 | 0.0409 | 0.371 | 0.008 |
| enum10000 | 10000 | 7.1825 | 6.8977 | N/A | N/A | 4.9576 | 0.0124 | 0.719 | 0.002 |
| modimport2000 | 2000 | 0.3760 | 0.0045 | N/A | N/A | 0.3298 | 0.0026 | 73.289 | 0.578 |
| nanbox20000 | 20000 | 12.5320 | 12.7809 | N/A | N/A | 7.4874 | 0.0165 | 0.586 | 0.001 |
| dict_str5000 | 10000 | 5.6935 | 5.5452 | N/A | N/A | N/A | N/A | N/A | N/A |
| bytes_ops | 10000 | 14.0431 | 13.9312 | N/A | N/A | N/A | N/A | N/A | N/A |
| slice_ops | 4000 | 4.4865 | 4.4624 | N/A | N/A | N/A | N/A | N/A | N/A |

## 5. Basic operations

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| int_ops | 1000000 | 1011.4962 | 2.8454 | 2.8571 | 2.8634 | 2379.1149 | 9.5834 | 836.127 | 3.368 |

## 6. Control flow

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| nested_sum_200 | 40000 | 6.9193 | 0.0182 | 0.0129 | 0.0116 | 15.7370 | 0.0237 | 864.670 | 1.302 |
| sieve30000 | 30000 | 39.4846 | 2.4501 | 43.7143 | 3.6640 | 13.9806 | 0.2152 | 5.706 | 0.088 |

## 7. Function calls

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| call200000 | 200000 | 211.0082 | 0.7049 | 157.0186 | 8.5473 | 142.3826 | 3.8201 | 201.990 | 5.419 |
| fib24 | 1 | 138.3313 | 1.9439 | 136.1829 | 0.1353 | 3.4190 | 0.2699 | 1.759 | 0.139 |

## 8. Collections

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| dict5000 | 10000 | 2.4783 | 0.2604 | 2.5714 | 0.6331 | 5.3894 | 0.1394 | 20.697 | 0.535 |
| class1000 | 1000 | 3.2301 | 0.6106 | 1.9900 | 0.2712 | 1.3326 | 0.0071 | 2.182 | 0.012 |
| rle1994 | 1994 | 5.3033 | 5.2109 | N/A | N/A | 2.4067 | 0.0425 | 0.462 | 0.008 |

## 9. Algorithms

| Benchmark | iters | Un VM (ms) | Un JIT (ms) | Native (ms) | Exe (ms) | Python (ms) | Node (ms) | JIT/Python | JIT/Node |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| qsort500 | 500 | 11.7541 | 0.8604 | 14.1429 | 1.3679 | 0.8665 | 0.0847 | 1.007 | 0.098 |
| mergesort1000 | 1000 | 29.7212 | 1.5518 | 31.0000 | 1.5656 | 2.2081 | 0.0681 | 1.423 | 0.044 |
| matrix48 | 110592 | 43.8171 | 11.8782 | N/A | N/A | 22.0896 | 0.2063 | 1.860 | 0.017 |
| math10000 | 10000 | 15.8566 | 0.0262 | 0.0286 | 0.0260 | 4.6788 | 0.0625 | 178.580 | 2.385 |
| sin20000 | 20000 | 16.1711 | 0.5426 | 0.5457 | 0.5546 | 5.9264 | 0.1520 | 10.922 | 0.280 |
| regex6000 | 6000 | 1.3335 | 1.2642 | N/A | N/A | 2.6535 | 0.0701 | 2.099 | 0.055 |
| iter10000 | 30000 | 14.4389 | 15.9468 | 25.1429 | 2.0667 | 4.7246 | 0.2006 | 0.296 | 0.013 |

## 10. Runtime & Memory

Un에는 힙 메모리 측정 API가 없어서 VM/JIT의 heap 사용량은 측정하지 못한다. Node와 Python은
인터프리터 heap(heapUsed / tracemalloc)만 측정하며 RSS는 아니다.

| Benchmark | Node heap delta (MB) | Python heap delta (MB) |
|---|---:|---:|
| int_ops | 0.196 | 0.000 |
| fib24 | 0.873 | 0.000 |
| native_fib24 | 0.873 | 0.000 |
| nested_sum_200 | 0.973 | 0.000 |
| qsort500 | 0.254 | 0.007 |
| mergesort1000 | 1.175 | 0.015 |
| rle1994 | 1.046 | 0.000 |
| dict5000 | 0.944 | 0.000 |
| iter10000 | 0.890 | 0.001 |
| math10000 | 0.908 | 0.000 |
| class1000 | -0.474 | 0.000 |
| sieve30000 | 1.839 | 0.000 |
| matrix48 | 1.178 | 0.000 |
| sin20000 | 0.911 | 0.000 |
| call200000 | 0.973 | 0.000 |
| regex6000 | 1.335 | 0.000 |
| str_unicode | 1.327 | 0.000 |
| except10000 | 0.769 | 0.000 |
| match20000 | 1.209 | 0.000 |
| closure20000 | 0.774 | 0.000 |
| inherit1000 | -0.254 | 0.000 |
| set5000 | 0.484 | 0.000 |
| enum10000 | 0.725 | 0.000 |
| modimport2000 | 0.029 | 0.000 |
| nanbox20000 | 0.871 | 0.000 |
| dict_str5000 | N/A | N/A |
| bytes_ops | N/A | N/A |
| slice_ops | N/A | N/A |

## 11. Concurrency

- **N/A** — Un의 pool/go/lock은 단일 스레드 협력형 shim이므로(TD-39)
  진정한 병렬성을 측정할 수 없고, 언어별 동시성 모델이 달라 공정할 비교가 성립하지 않는다.

## 12. Overall Comparison

6레인 전체 결과는 §4 Results (all)과 완전히 같다. 중복 표를 생략하고 §4를 기준으로 사용한다.
원시 통계는 bench/results/<timestamp>/results.json, 요약 차트와 CV/95% CI/이상치는
bench/report.html에서 확인할 수 있다.

## 13. Performance Analysis

- 전반적으로 Un JIT은 Python보다 기하평균 **3.552x 빠르다**.
- 전반적으로 Un JIT은 Node.js보다 기하평균 **19.716배 느리다**.
- Int 루프로 이루어진 구간은 Native로 컴파일된다: int_ops는 Python보다 836.127x, call200000은 201.990x(Int 함수의 native 직접 호출), nested_sum_200은 864.670x 빠르다.
- Node.js와 비교해서도 Int 루프 구간의 Un JIT은 강하다: int_ops 3.368x, call200000 5.419x, nested_sum_200 1.302x (1보다 크면 Un이 빠름).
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

