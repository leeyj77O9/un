# Test Guide

This document explains how the Un test suite is organized and how to run it.
`.un` scripts are executed by the interpreter and their results are aggregated
by the PowerShell runner (`scripts/test.ps1`); Rust-side unit and integration
tests run separately via `cargo test --release --workspace`.

## Running the tests

Run everything from the repository root (`C:\dev\un`):

```powershell
# Rebuild, then run the whole suite
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/test.ps1 -Rebuild

# One group
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/test.ps1 -Group unit
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/test.ps1 -Group integration
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/test.ps1 -Group negative
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/test.ps1 -Group known

# One script
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/test.ps1 -File test/unit/native/str.un
```

The runner shells out to `rust\target\release\un.exe run <file>` and aggregates:

- the `=== Result: N passed, M failed ===` line that each script prints through
  `assert.summary()`,
- exit codes and message substrings for the negative manifest,
- the current status of files listed in `test/KnownFailures.txt`,
- the documented divergences listed in `test/KnownDivergent.txt`.

Overall exit code is `0` when every positive script passes, every negative
expectation matches, and no known failure has been fixed silently.

Direct single-file runs work too. Build once with `-Rebuild` (or by hand) and run:

```powershell
.\rust\target\release\un.exe run test\unit\native\str.un
```

Rebuild the release binary with

```powershell
rustup run stable-x86_64-pc-windows-gnu cargo build --release --manifest-path rust\Cargo.toml
```

Never run Debug builds; the reader path is not supported.

## Layout

```
test/
|-- assert.un               shared assertion module
|-- test_suite.un           canonical smoke suite (109 assertions)
|-- MANIFEST.txt            group|path list executed by scripts/test.ps1
|-- KnownFailures.txt       scripts that are expected to fail today
|-- KnownDivergent.txt      scripts whose behaviour diverges on purpose
|-- unit/
|   |-- lexer/            literals, escapes, comments
|   |-- parser/           precedence, statement/function/class structure
|   |-- runtime/          operators, scope, control flow, functions, classes,
|   |                     async, errors, date, builtins
|   `-- native/           str, list, dict, set, tup, math, iter, re, random,
|                         inspect, os, sys, fs, io, flow, http, ws
|-- integration/          modules, concurrency, recursion, algorithms
|-- regression/           defects.un (documented behaviour vs actual behaviour)
|-- negative/             crash/parse-error scripts + manifest.txt
`-- fixtures/             import fixtures: circular/, rel_test/, dirmod/, dirall/,
                          circular_main.un
```

Counts (2026-11-27; the 2026-11-23 baseline was 50 files / 1606 assertions):

| Group | Files | Assertions |
|---|---|---|
| suite | 1 | 109 |
| unit + integration + regression | 50 | (1638 - 109) |
| **Positive total** | **51** | **1638** |
| negative (exit-code checks) | 51 checks | 51 matched + 0 documented divergences |
| known (documented defects) | 0 | none registered |
| fixtures (not run directly) | 10 | n/a |

## Manifests

`test/MANIFEST.txt` — one `group|path` line per script. Groups: `suite`,
`unit`, `integration`, `regression`, `known`, `negative`. Files under
`test/fixtures/` are import fixtures; the ones whose behaviour is verified by
exit code are registered in the negative manifest, not in `MANIFEST.txt`.

`test/negative/manifest.txt` — one `<path>|<expected exit code>|<expected
substring>` line per script. An empty substring means only the exit code is
checked. Scripts that crash the process (uncaught exception, stack overflow)
must be verified here: they cannot report a result.

`test/KnownFailures.txt` — one path per line. The runner executes these files
with `-Group known`, reports them as `KNOWN FAIL`, and excludes them from the
positive totals. If one of them starts passing, the runner reports
`KNOWN FIXED` and exits non-zero, so the manifest must be cleaned up.

`test/KnownDivergent.txt` — one path per line. Reserved for checks that fail
for documented reasons. Currently empty; the earlier entries were repaired or
moved into meaningful tests (2026-11-16), and `scripts/test.ps1` passes with
0 documented divergences.

## Test file conventions

- `use test.assert as assert` at the top, `assert.summary()` as the last statement.
- Space indentation. Never tabs.
- Assertions state verified behaviour. If documented behaviour and the
  implementation disagree, the assertion states the documented behaviour and the
  file goes into `test/regression/` + `test/KnownFailures.txt` (see below).
- Expected errors: `assert.assert_err(fn() -> <expression>, "substring")`.
- Do not use a global named `e`; `catch e` clobbers it. Use unique catch
  variable names per file (`err_er1`, `err_def2`, ...).
- Do not call `str()` on an error value; use an f-string (`` `{err}` ``).
- Do not call `.close()` on a stream opened with `using`, and do not `map` on a
  pool after `close()`. Both crash the process with uncaught exceptions.
- Do not test unbounded recursion in a positive file; `sys.setcalldepth` above
  the call limit kills the process. Use `test/negative/`.
- Dict literal keys must be expressions: use string keys (`{"min": 1}`), since
  bare `min`/`max` are not defined names.
- Every `fs`/`io` test writes only into a subdirectory created under
  `fs.temp()`, never into the temp root, and never walks the temp root.
- Random values must be checked as ranges, not exact values.
- Comments may be Korean; keep files UTF-8.

## Adding a test

1. Create the file in the right group directory (unit/integration/regression/negative).
2. Write assertions for behaviour you have just verified by running the file.
3. Register the path in `test/MANIFEST.txt` (positive groups) or
   `test/negative/manifest.txt` (exit-code checks).
4. Run `scripts/test.ps1 -File <path>`, then the group, then the whole suite.
5. If the assertion you want to write describes documented behaviour that the
   implementation does not satisfy, do not weaken the assertion. Put it in
   `test/regression/defects.un` (or a new regression file) and register that
   file in `test/KnownFailures.txt`.

## Current status

```
Positive: 51 files, 1638 passed, 0 failed, 0 crashed
Negative: 51 matched, 0 mismatched, 0 documented divergences
Known failures: 0 still failing, 0 unexpectedly passing
Overall exit code: 0
```

`cargo test --release --workspace` covers the Rust side (451 tests as of 2026-11-28;
the 2026-11-27 value was 435:
nrt 110 + nrt scheduler_spike 5 + unvm lib 333 + un bin 28 + playground 8, including
the JIT entry-map isolation, repeated-native-call, sandbox path-confinement, and
generic-type semantic-token regression guards). Additional runners compare
execution shapes: `scripts/differential.ps1` runs every manifest file with
`UV_JIT=0` and default JIT and diffs stdout + exit code (102 files, 0 differences);
`scripts/unbc-roundtrip.ps1 -IncludeNegative` byte-compares `un run` against
`un compile` + `un run <file>.unbc` (Positive 51/51, compilable Negative 42
identical + 9 compile-rejected skips); `scripts/compile-check.ps1` cross-checks
Compile Mode (42 passed, 0 failed); and `scripts/exe-diff.ps1` byte-compares
plain no-VM and `--embed` executables against `un run` (78 passed, 0 failed).
`scripts/edge-fuzz.ps1` runs cross-lane edge cases across VM/JIT/Compile/Python/Node
(7 cases, 0 mismatches); `UV_JIT=2` strict canary covers five JIT fixtures (5/5).
A separate opt-in-only gate, `scripts/gowait-parallel.ps1`, runs a plain-native
executable against `test/parallel/manifest.txt` (9/9 as of 2026-11-27)
and compares normalized `RESULT|` results, exit codes and error strings. It remains opt-in
as a gate, but plain `un build` now runs `go`/`wait` in parallel by default (D-101,
`e95c693`); the flag is only needed to switch `flow`/`pool`/`atomic` to thread-backed
handles. `un run` (VM), deprecated `un native` (Vm mode), `un obj`, `un build --embed` and `un check`
keep the deferred `go`/`wait` behaviour (there is no VM parallel option), so the eight
default gates above are unchanged.

All previously known failures are fixed: negative-step slicing, `upper_bound`,
`lower_bound` past-the-end, set equality, dict equality, `2 in [1, 2, 3]`,
`type(none) is none`. The regression coverage lives in
`test/regression/defects.un`, which runs as a Positive member of the
`regression` group. `test/KnownFailures.txt` is currently empty, so a file
that is added there must pass after re-measurement or be cleaned up.
