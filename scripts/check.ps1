# -Headless skips checks that need an interactive desktop: the native UI test on a
# private desktop and the executable smoke run that registers a real tray icon.
# CI uses it; local checks run the full set.
param([switch]$Headless)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot
try {
    Write-Output '==> cargo fmt --check'
    & cargo fmt --check
    if ($LASTEXITCODE -ne 0) { throw 'cargo fmt --check failed' }

    $testFilter = @()
    if ($Headless) { $testFilter = @('--', '--skip', 'native_ui_') }

    Write-Output '==> cargo clippy --all-targets -- -D warnings'
    & cargo clippy --locked --all-targets -- -D warnings
    if ($LASTEXITCODE -ne 0) { throw 'cargo clippy failed' }

    Write-Output '==> cargo test'
    & cargo test --locked @testFilter
    if ($LASTEXITCODE -ne 0) { throw 'cargo test failed' }

    Write-Output '==> cargo llvm-cov (95% core production line coverage gate)'
    $covJsonRaw = & cargo llvm-cov --locked --json @testFilter
    if ($LASTEXITCODE -ne 0) { throw 'cargo llvm-cov failed' }
    $covData = $covJsonRaw | ConvertFrom-Json

    $coreNames = @(
        'version.rs',
        'cli.rs',
        'm3u.rs',
        'icy.rs',
        'framing.rs',
        'paths.rs',
        'prefetch.rs',
        'settings_model.rs',
        'startup_logic.rs',
        'state.rs',
        'state_file.rs',
        'tray_menu.rs'
    )

    $coreCovered = 0
    $coreTotal = 0
    $adapterCovered = 0
    $adapterTotal = 0

    foreach ($fileEntry in $covData.data[0].files) {
        $fullPath = [string]$fileEntry.filename
        if (-not (Test-Path -LiteralPath $fullPath)) {
            continue
        }
        if (-not $fullPath.StartsWith($repoRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
            continue
        }
        $rel = $fullPath.Substring($repoRoot.Length).TrimStart('\', '/')
        if (-not $rel.StartsWith('src\', [System.StringComparison]::OrdinalIgnoreCase) -and
            -not $rel.StartsWith('src/', [System.StringComparison]::OrdinalIgnoreCase)) {
            continue
        }

        # Exclude #[cfg(test)] bodies from the denominator by finding the first #[cfg(test)] line.
        $sourceLines = Get-Content -LiteralPath $fullPath
        $testStartLine = [int]::MaxValue
        for ($i = 0; $i -lt $sourceLines.Count; $i++) {
            if ($sourceLines[$i] -match '^\s*#\[cfg\(test\)\]') {
                $testStartLine = $i + 1
                break
            }
        }

        # Derive per-line execution counts from LLVM segments before $testStartLine.
        $lineHits = @{}
        foreach ($seg in $fileEntry.segments) {
            $line = [int]$seg[0]
            $count = [int64]$seg[2]
            $hasCount = [bool]$seg[3]
            $isRegionEntry = [bool]$seg[4]
            if ($hasCount -and $isRegionEntry -and $line -lt $testStartLine) {
                if (-not $lineHits.ContainsKey($line) -or $count -gt $lineHits[$line]) {
                    $lineHits[$line] = $count
                }
            }
        }

        $fileTotal = $lineHits.Count
        $fileCovered = @($lineHits.Values | Where-Object { $_ -gt 0 }).Count
        $leaf = Split-Path -Leaf $fullPath

        if ($coreNames -contains $leaf) {
            $coreTotal += $fileTotal
            $coreCovered += $fileCovered
            $pct = if ($fileTotal -gt 0) { [math]::Round(($fileCovered * 100.0) / $fileTotal, 2) } else { 100.0 }
            Write-Output ("  [CORE]    {0,-18} {1,4}/{2,-4} ({3:F2}%)" -f $leaf, $fileCovered, $fileTotal, $pct)
        } else {
            $adapterTotal += $fileTotal
            $adapterCovered += $fileCovered
            $pct = if ($fileTotal -gt 0) { [math]::Round(($fileCovered * 100.0) / $fileTotal, 2) } else { 100.0 }
            Write-Output ("  [ADAPTER] {0,-18} {1,4}/{2,-4} ({3:F2}%)" -f $leaf, $fileCovered, $fileTotal, $pct)
        }
    }

    if ($coreTotal -eq 0) { throw 'No core lines measured by llvm-cov' }
    $corePct = [math]::Round(($coreCovered * 100.0) / $coreTotal, 2)
    $adapterPct = if ($adapterTotal -gt 0) { [math]::Round(($adapterCovered * 100.0) / $adapterTotal, 2) } else { 0.0 }
    Write-Output ("Core production line coverage:    {0}/{1} ({2:F2}%)" -f $coreCovered, $coreTotal, $corePct)
    Write-Output ("Adapter production line coverage: {0}/{1} ({2:F2}%)" -f $adapterCovered, $adapterTotal, $adapterPct)
    if ($corePct -lt 95.0) {
        throw "Core production line coverage $corePct% is below the 95% gate."
    }

    Write-Output '==> Release build (scripts/build-release.ps1)'
    & (Join-Path $PSScriptRoot 'build-release.ps1')

    $exe = Join-Path $repoRoot 'target\release\tray-radio.exe'
    $size = (Get-Item -LiteralPath $exe).Length
    Write-Output ("Release executable size: {0:N0} bytes" -f $size)

    Write-Output '==> Release --version check'
    $cargoVersion = ((& cargo metadata --locked --no-deps --format-version 1) | ConvertFrom-Json).packages[0].version
    $verOut = (& $exe --version | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or $verOut -ne "TrayRadio $cargoVersion") {
        throw "Unexpected --version output: '$verOut' (exit $LASTEXITCODE)"
    }
    Write-Output "  --version: $verOut"

    if ($Headless) {
        Write-Output '==> Headless: skipped the --development smoke run (needs the notification area)'
    } else {
        Write-Output '==> Quiet --development --smoke-seconds 1 check'
        & $exe --development --smoke-seconds 1
        if ($LASTEXITCODE -ne 0) {
            throw "Smoke run failed with exit code $LASTEXITCODE"
        }
    }
    Write-Output 'All checks passed.'
} finally {
    Pop-Location
}
