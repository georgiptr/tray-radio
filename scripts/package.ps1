param([switch]$Offline)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

# Builds the release executable and creates
# dist\TrayRadio-X.Y.Z-windows-x64-portable.zip containing TrayRadio-X.Y.Z\ with
# tray-radio.exe, LICENSE, README.md and THIRD_PARTY_LICENSES.txt.
# Never launches the app and uploads nothing.
$repoRoot = Split-Path -Parent $PSScriptRoot
$appName = 'TrayRadio'
$target = 'x86_64-pc-windows-msvc'

Push-Location -LiteralPath $repoRoot
try {
    if ($Offline) {
        & (Join-Path $PSScriptRoot 'build-release.ps1') -Offline
    } else {
        & (Join-Path $PSScriptRoot 'build-release.ps1')
    }

    $metadataArgs = @('metadata', '--locked', '--format-version', '1', '--filter-platform', $target)
    if ($Offline) { $metadataArgs += '--offline' }
    $metadataText = & cargo @metadataArgs
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read locked dependency metadata.' }
    $metadata = $metadataText | ConvertFrom-Json
    $rootId = $metadata.resolve.root
    $root = $metadata.packages | Where-Object { $_.id -eq $rootId }
    $version = $root.version

    # Crates reachable from the app through normal (non-dev, non-build) dependencies.
    # Proc-macro crates run only at compile time, so they and their dependencies
    # are not part of the executable.
    $nodes = @{}
    foreach ($node in $metadata.resolve.nodes) { $nodes[$node.id] = $node }
    $procMacros = [Collections.Generic.HashSet[string]]::new()
    foreach ($package in $metadata.packages) {
        if (@($package.targets | Where-Object { $_.kind -contains 'proc-macro' }).Count -gt 0) {
            $null = $procMacros.Add($package.id)
        }
    }
    $shipped = [Collections.Generic.HashSet[string]]::new()
    $queue = [Collections.Generic.Queue[string]]::new()
    $queue.Enqueue($rootId)
    while ($queue.Count -gt 0) {
        $id = $queue.Dequeue()
        foreach ($dep in $nodes[$id].deps) {
            $normal = @($dep.dep_kinds | Where-Object { $null -eq $_.kind }).Count -gt 0
            if ($normal -and -not $procMacros.Contains($dep.pkg) -and $shipped.Add($dep.pkg)) { $queue.Enqueue($dep.pkg) }
        }
    }

    $notices = [Collections.Generic.List[string]]::new()
    $notices.Add("Third-party licenses for $appName $version")
    $notices.Add('The following crates are compiled into tray-radio.exe.')
    foreach ($package in $metadata.packages | Where-Object { $shipped.Contains($_.id) } | Sort-Object name, version) {
        $notices.Add('=' * 78)
        $notices.Add("$($package.name) $($package.version) - license: $($package.license)")
        $folder = Split-Path -Parent $package.manifest_path
        $licenseFiles = @(Get-ChildItem -LiteralPath $folder -File |
            Where-Object { $_.Name -match '^(LICENSE|COPYING|NOTICE|UNLICENSE)' } |
            Sort-Object Name)
        if ($licenseFiles.Count -eq 0) { throw "Missing license text for $($package.name) $($package.version)" }
        foreach ($license in $licenseFiles) {
            $notices.Add("--- $($license.Name) ---")
            $notices.Add([IO.File]::ReadAllText($license.FullName).TrimEnd())
        }
    }

    $stageRoot = Join-Path $repoRoot ('target\package\' + [Guid]::NewGuid().ToString('N'))
    $stage = Join-Path $stageRoot "$appName-$version"
    New-Item -ItemType Directory -Path $stage | Out-Null
    Copy-Item -LiteralPath (Join-Path $repoRoot 'target\release\tray-radio.exe') -Destination $stage
    Copy-Item -LiteralPath (Join-Path $repoRoot 'LICENSE') -Destination $stage
    Copy-Item -LiteralPath (Join-Path $repoRoot 'README.md') -Destination $stage
    [IO.File]::WriteAllText((Join-Path $stage 'THIRD_PARTY_LICENSES.txt'), ($notices -join "`r`n") + "`r`n", [Text.UTF8Encoding]::new($false))

    $dist = Join-Path $repoRoot 'dist'
    New-Item -ItemType Directory -Force -Path $dist | Out-Null
    $zip = Join-Path $dist "$appName-$version-windows-x64-portable.zip"
    if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip }
    Compress-Archive -LiteralPath $stage -DestinationPath $zip
    Remove-Item -LiteralPath $stageRoot -Recurse -Force

    $hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Output "Created $([IO.Path]::GetFileName($zip)) ($((Get-Item -LiteralPath $zip).Length) bytes)"
    Write-Output "SHA-256 $hash"
    Write-Output "Shipped crates: $($shipped.Count). Nothing was launched or uploaded."
} finally {
    Pop-Location
}
