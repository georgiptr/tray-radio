# Regenerates the README screenshots in docs/images from synthetic data.
# The ignored readme_screenshot_* tests draw the tray menu and the Settings window
# off-screen (private desktop, no window appears) in light and dark themes at 2x
# scale; this script turns their raw output into PNG files.
# The acrylic backdrop cannot be captured off-screen, so the menu shows its solid
# fallback colour, and the Settings title bar is drawn to match Windows 11.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repoRoot = Split-Path -Parent $PSScriptRoot
$outDir = Join-Path $repoRoot 'docs\images'
$rawDir = Join-Path ([System.IO.Path]::GetTempPath()) ("tray-radio-screenshots-" + [guid]::NewGuid())
New-Item -ItemType Directory -Force -Path $outDir, $rawDir | Out-Null

Push-Location $repoRoot
try {
    $env:TRAYRADIO_SCREENSHOTS = $rawDir
    & cargo test --locked readme_screenshot -- --ignored
    if ($LASTEXITCODE -ne 0) { throw 'screenshot tests failed' }
} finally {
    Remove-Item Env:TRAYRADIO_SCREENSHOTS -ErrorAction SilentlyContinue
    Pop-Location
}

Add-Type -AssemblyName System.Drawing
$raw = @(Get-ChildItem -Path $rawDir -Filter '*.bgra')
if ($raw.Count -eq 0) { throw 'no screenshots were written' }
foreach ($file in $raw) {
    $bytes = [System.IO.File]::ReadAllBytes($file.FullName)
    $width = [BitConverter]::ToInt32($bytes, 0)
    $height = [BitConverter]::ToInt32($bytes, 4)
    $bitmap = New-Object System.Drawing.Bitmap($width, $height, [System.Drawing.Imaging.PixelFormat]::Format32bppPArgb)
    try {
        $rect = New-Object System.Drawing.Rectangle(0, 0, $width, $height)
        $data = $bitmap.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::WriteOnly, $bitmap.PixelFormat)
        try {
            for ($row = 0; $row -lt $height; $row++) {
                $target = [IntPtr]::Add($data.Scan0, $row * $data.Stride)
                [System.Runtime.InteropServices.Marshal]::Copy($bytes, 8 + $row * $width * 4, $target, $width * 4)
            }
        } finally {
            $bitmap.UnlockBits($data)
        }
        $png = Join-Path $outDir ($file.BaseName + '.png')
        $bitmap.Save($png, [System.Drawing.Imaging.ImageFormat]::Png)
        Write-Output ("{0} ({1}x{2})" -f (Resolve-Path -Relative $png), $width, $height)
    } finally {
        $bitmap.Dispose()
    }
}
Remove-Item -Recurse -Force $rawDir
