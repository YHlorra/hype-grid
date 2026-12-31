#requires -Version 7.4
[CmdletBinding()]
param([switch]$Baseline)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$nightly = 'nightly-2025-10-01'
$hostTriple = 'x86_64-pc-windows-msvc'
$root = Split-Path $PSScriptRoot
$tools = Join-Path $root 'target/coverage-tools'
$target = Join-Path $root 'target/coverage'
$run = Join-Path $target ([guid]::NewGuid().ToString('N'))
$raw = Join-Path $run 'raw'
$modules = 'ledger', 'planner', 'crash', 'authority'

# Only the child receives the compiler flags, DLL path and profile location.
function Invoke-CoverageProcess($File, $Arguments, $Timeout, $OutputFile) {
    $start = [Diagnostics.ProcessStartInfo]::new($File)
    $start.WorkingDirectory = $root
    $start.UseShellExecute = $false
    $start.Environment['PATH'] = "$sysroot\bin;$env:PATH"
    $start.Environment['RUSTFLAGS'] = '-C instrument-coverage -Z coverage-options=branch'
    $start.Environment.Remove('CARGO_ENCODED_RUSTFLAGS') | Out-Null
    $start.Environment['CARGO_PROFILE_TEST_DEBUG'] = '0'
    $start.Environment['LLVM_PROFILE_FILE'] = Join-Path $raw '%m-%p.profraw'
    foreach ($arg in $Arguments) { $start.ArgumentList.Add($arg) }
    $start.RedirectStandardOutput = [bool]$OutputFile
    $process = [Diagnostics.Process]::Start($start)
    try {
        if ($OutputFile) { $output = $process.StandardOutput.ReadToEndAsync() }
        if (!$process.WaitForExit($Timeout * 1000)) {
            $process.Kill($true)
            throw "$File exceeded $Timeout seconds"
        }
        if ($OutputFile) { $output.Result | Set-Content -LiteralPath $OutputFile -Encoding utf8 }
        if ($process.ExitCode) { throw "$File exited with $($process.ExitCode)" }
    } finally { $process.Dispose() }
}

$sysroot = rustup run $nightly rustc --print sysroot
if (!(Test-Path "$sysroot/lib/rustlib/$hostTriple/lib")) { throw "Expected $hostTriple" }
New-Item -ItemType Directory -Force $tools, $raw | Out-Null
$package = "llvm-tools-nightly-$hostTriple"
$archive = Join-Path $tools "$package.tar.xz"
# Rust's 2025-10-01 channel manifest, pkg.llvm-tools-preview.target.x86_64-pc-windows-msvc.
$sha256 = '821bac6eaa733a41889d621355bdfcfb2dbce1ac6a02f5467b45ea06f7ae3f08'
if (!(Test-Path $archive)) {
    Invoke-WebRequest "https://static.rust-lang.org/dist/2025-10-01/$package.tar.xz" `
        -OutFile $archive -ConnectionTimeoutSeconds 12 -OperationTimeoutSeconds 60
}
if ((Get-FileHash -Algorithm SHA256 $archive).Hash -ne $sha256) { throw "SHA-256 mismatch for $archive" }
$bin = "$package/llvm-tools-preview/lib/rustlib/$hostTriple/bin"
tar.exe -xf $archive -C $tools --strip-components 6 "$bin/llvm-cov.exe" "$bin/llvm-profdata.exe"

$tests = @('grid_engine', 'grid_strategy', 'funds')
$build = @('run', $nightly, 'cargo', 'test', '--locked', '--offline', '--target-dir', $target,
    '-j', '1', '--no-default-features', '-p', 'grid-engine', '-p', 'grid-strategy', '--lib', '--test', 'funds', '--no-run', '--message-format=json-render-diagnostics')
if (!$Baseline) {
    $tests += 'boundaries','fee_guard'
    $build += '--test', 'boundaries','--test','fee_guard'
}
Write-Host "Coverage output $run"
Invoke-CoverageProcess 'rustup.exe' $build 180 "$run/build.jsonl"
$artifacts = Get-Content -LiteralPath "$run/build.jsonl" -Encoding utf8 | ForEach-Object { $_ | ConvertFrom-Json } |
    Where-Object { $_.reason -eq 'compiler-artifact' -and $_.profile.test -and $_.executable }
$objects = @()
foreach ($name in $tests) {
    $exe = @($artifacts | Where-Object { $_.target.name -eq $name } | ForEach-Object executable)
    if ($exe.Count -ne 1) { throw "Expected one test executable for $name" }
    Invoke-CoverageProcess $exe[0] @('--test-threads=1') 60
    $objects += '-object', $exe[0]
}
$profile = Join-Path $run 'merged.profdata'
Invoke-CoverageProcess "$tools/llvm-profdata.exe" @('merge', '-sparse', '-j', '1', $raw, '-o', $profile) 30
$sources = $modules | ForEach-Object { if ($_ -eq 'crash') { "crates/strategy/src/$_.rs" } else { "crates/engine/src/$_.rs" } }
$common = $objects + @("-instr-profile=$profile", '-num-threads=1', '-sources') + $sources
$cov = "$tools/llvm-cov.exe"
Invoke-CoverageProcess $cov (@('report') + $common) 30 "$run/report.txt"
Get-Content -LiteralPath "$run/report.txt" -Encoding utf8
Invoke-CoverageProcess $cov (@('export') + $common) 30 "$run/coverage.json"
$files = (Get-Content -LiteralPath "$run/coverage.json" -Raw -Encoding utf8 | ConvertFrom-Json).data[0].files
foreach ($module in $modules) {
    $match = @($files | Where-Object { (Split-Path $_.filename -Leaf) -eq "$module.rs" })
    $branches = $match[0].summary.branches
    if ($match.Count -ne 1 -or !$branches.count) { throw "Missing LLVM branch data for $module" }
    if (!$Baseline -and 100 * $branches.covered -lt 95 * $branches.count) {
        throw "$module below 95% branch coverage"
    }
}
