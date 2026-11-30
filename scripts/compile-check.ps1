<#
.SYNOPSIS
    Compile Mode 검증 러너. test/compile/*.un을 `un run`과 `un build`(embed exe)로 각각 실행하고
    stdout/stderr/exit code를 바이트 비교한다. 또한 `un check`의 종료 코드를 확인한다.
.DESCRIPTION
    실행: powershell -File scripts\compile-check.ps1
    - 각 test/compile/*.un: `un run` vs `un build --embed --allow-dynamic` exe의
      exit code 일치 + stdout/stderr 바이트 일치 + `un check` exit 0 → PASS/FAIL 집계.
      (이 fixture들은 test.assert 같은 미등록 모듈을 import 하므로 plain build 대신
       --embed를 쓴다. 어떤 프로그램이든 임베드해 실행할 수 있어 검증 건수가 유지된다.)
      바이트 비교는 scripts\exe-diff.ps1의 Invoke-Raw/Check-Case와 같은 규칙을 쓴다.
    - 어노테이션 누락 프로그램: `un check`는 exit 1 + "requires a type annotation" (this is the
      documented difference: compile mode rejects what the interpreter accepts)
    - errors/*: `un check` exit 1 + errors/manifest.txt의 기대 부분문자열.
#>
$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root
$Exe = Join-Path $Root "rust\target\release\un.exe"
if (-not (Test-Path $Exe)) {
    Write-Host "missing executable: $Exe" -ForegroundColor Red
    exit 1
}

$Tmp = Join-Path $env:TEMP ("compile_check_" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $Tmp -Force | Out-Null

function Invoke-Raw {
    # Spawns a process with System.Diagnostics.Process and returns raw stdout/
    # stderr bytes plus the exit code (no console re-encoding anywhere).
    param(
        [string]$FilePath,
        [string[]]$ArgumentList,
        [string]$Tag,
        [string]$WorkDir,
        [int]$TimeoutMs = 60000
    )
    $argStr = ($ArgumentList | ForEach-Object {
        if ($_ -match '\s') { '"' + $_ + '"' } else { $_ }
    }) -join ' '
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $FilePath
    $psi.Arguments = $argStr
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.UseShellExecute = $false
    $psi.WorkingDirectory = $WorkDir
    $p = New-Object System.Diagnostics.Process
    $p.StartInfo = $psi
    if (-not $p.Start()) {
        return @{ code = -1; out = @(); err = @(); timeout = $false }
    }
    if (-not $p.WaitForExit($TimeoutMs)) {
        try { $p.Kill() } catch {}
        return @{ code = -1; out = @(); err = @(); timeout = $true }
    }
    $outMs = New-Object System.IO.MemoryStream
    $errMs = New-Object System.IO.MemoryStream
    # Tiny outputs only; re-reading after exit avoids the 4KB pipe deadlock.
    $p.StandardOutput.BaseStream.CopyTo($outMs)
    $p.StandardError.BaseStream.CopyTo($errMs)
    return @{ code = $p.ExitCode; out = $outMs.ToArray(); err = $errMs.ToArray(); timeout = $false }
}

function Bytes-Equal([byte[]]$a, [byte[]]$b) {
    if ($a.Length -ne $b.Length) { return $false }
    return [System.Linq.Enumerable]::SequenceEqual([byte[]]$a, [byte[]]$b)
}

function Invoke-Check {
    # `un check` only needs the exit code + a diagnostic substring, so text is enough.
    # No param() block: implicit $args collects all positional arguments
    # (a declared [string[]]$args silently collects only the first one on PS 5.1).
    $prev = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    $out = & $Exe $args 2>&1
    $code = $LASTEXITCODE
    $ErrorActionPreference = $prev
    return @{ code = $code; text = ($out -join "`n") }
}

$pass = 0; $fail = 0
$files = Get-ChildItem (Join-Path $Root "test\compile") -Filter *.un -File | Sort-Object Name
foreach ($f in $files) {
    $exePath = Join-Path $Tmp ($f.BaseName + ".exe")
    $run = Invoke-Raw -FilePath $Exe -ArgumentList @("run", $f.FullName) -Tag "run" -WorkDir $Root
    $build = Invoke-Raw -FilePath $Exe -ArgumentList @("build", "--embed", "--allow-dynamic", $f.FullName, "-o", $exePath) -Tag "build" -WorkDir $Root
    $chk = Invoke-Check check $f.FullName

    $why = @()
    if ($build.code -ne 0) { $why += "build exit $($build.code)" }
    if ($run.code -ne 0) { $why += "run exit $($run.code)" }
    if ($chk.code -ne 0) { $why += "check exit $($chk.code)" }
    if ($build.code -eq 0 -and $run.code -eq 0) {
        # Do not name this `$exe`: PowerShell variables are case-insensitive and
        # that would clobber the `$Exe` path used by every case in this script.
        $builtExe = Invoke-Raw -FilePath $exePath -ArgumentList @() -Tag "exe" -WorkDir $Root
        if (-not (Bytes-Equal $run.out $builtExe.out)) { $why += "stdout differs" }
        if (-not (Bytes-Equal $run.err $builtExe.err)) { $why += "stderr differs" }
        if ($run.code -ne $builtExe.code) { $why += "exit code $($run.code) != $($builtExe.code)" }
    }
    if (Test-Path $exePath) { Remove-Item $exePath -Force -ErrorAction SilentlyContinue }

    if ($why.Count -eq 0) {
        Write-Host "[PASS] $($f.Name)" -ForegroundColor Green
        $pass += 1
    } else {
        Write-Host "[FAIL] $($f.Name) ($($why -join ', '))" -ForegroundColor Red
        $fail += 1
    }
}

# 어노테이션이 없는 프로그램은 compile mode가 거부한다 (인터프리터와의 문서화된 차이).
$tmpSource = Join-Path $Tmp "untyped.un"
Set-Content -Path $tmpSource -Value "fn add(a, b)`n    -> a + b`nfn main() -> int`n    -> add(1, 2)`nmain()`n" -Encoding ascii
$chk = Invoke-Check check $tmpSource
$expected = ($chk.code -eq 1) -and ($chk.text -match "requires a type annotation")
if ($expected) {
    Write-Host "[PASS] untyped-source-rejected" -ForegroundColor Green
    $pass += 1
} else {
    Write-Host "[FAIL] untyped-source-rejected (check=$($chk.code))" -ForegroundColor Red
    $fail += 1
}

# 거부가 예정된 프로그램들: `un check`가 exit 1이며 기대 부분문자열이 있어야 한다.
$errorsDir = Join-Path $Root "test\compile\errors"
$errorsManifest = Join-Path $errorsDir "manifest.txt"
if (Test-Path $errorsManifest) {
    $expected = @{}
    Get-Content $errorsManifest | ForEach-Object {
        $line = $_.Trim()
        if ($line -eq '' -or $line.StartsWith('#')) { return }
        $sep = $line.IndexOf('|')
        if ($sep -lt 1) { Write-Host "[BAD] errors manifest row: $line" -ForegroundColor Red; $fail += 1; return }
        $key = Split-Path $line.Substring(0, $sep).Trim() -Leaf
        $expected[$key] = $line.Substring($sep + 1).Trim()
    }
    foreach ($f in Get-ChildItem $errorsDir -Filter *.un -File | Sort-Object Name) {
        $key = $f.Name
        $sub = $expected[$key]
        if (-not $sub) {
            Write-Host "[FAIL] $key (missing manifest row)" -ForegroundColor Red
            $fail += 1
            continue
        }
        $chk = Invoke-Check check $f.FullName
        $ok = ($chk.code -eq 1) -and ($chk.text -match [regex]::Escape($sub))
        if ($ok) {
            Write-Host "[PASS] errors/$key" -ForegroundColor Green
            $pass += 1
        } else {
            Write-Host "[FAIL] errors/$key (check=$($chk.code))" -ForegroundColor Red
            $fail += 1
        }
    }
}

Remove-Item $Tmp -Recurse -Force -ErrorAction SilentlyContinue
Write-Host ""
Write-Host "compile-check: $pass passed, $fail failed"
if ($fail -gt 0) { exit 1 }
