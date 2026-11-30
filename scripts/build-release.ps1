param([switch]$Offline)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

# Builds target\release\tray-radio.exe with the release profile (speed: opt-level 3,
# fat LTO, one codegen unit). Environment rustflags replace the ones in
# .cargo/config.toml, so the static CRT and x86-64-v2 CPU baseline are repeated
# here, together with path remapping that keeps local source, toolchain and
# dependency-cache paths out of the binary.
$repoRoot = Split-Path -Parent $PSScriptRoot
$previousFlags = $env:CARGO_ENCODED_RUSTFLAGS
$flags = @('-C', 'target-feature=+crt-static', '-C', 'target-cpu=x86-64-v2')
if ($previousFlags) {
    $flags += $previousFlags.Split([char]31)
} elseif ($env:RUSTFLAGS) {
    $flags += $env:RUSTFLAGS -split '\s+' | Where-Object { $_ }
}
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
# More specific mappings come last so they win. Both path spellings can occur.
foreach ($mapping in @(
    @($env:USERPROFILE, '/user'),
    @($cargoHome, '/cargo'),
    @($rustupHome, '/rustup'),
    @($repoRoot, '/build')
)) {
    if ($mapping[0]) {
        $path = [IO.Path]::GetFullPath($mapping[0]).TrimEnd('\', '/')
        $flags += "--remap-path-prefix=$path=$($mapping[1])"
        $flags += "--remap-path-prefix=$($path.Replace('\', '/'))=$($mapping[1])"
    }
}

Push-Location -LiteralPath $repoRoot
try {
    $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]31
    $arguments = @('build', '--release', '--locked')
    if ($Offline) { $arguments += '--offline' }
    & cargo @arguments
    if ($LASTEXITCODE -ne 0) { throw 'Release build failed.' }
} finally {
    $env:CARGO_ENCODED_RUSTFLAGS = $previousFlags
    Pop-Location
}
