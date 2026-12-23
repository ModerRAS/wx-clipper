[CmdletBinding()]
param(
    [string]$Target = "x86_64-pc-windows-msvc",
    [ValidateSet("release", "debug")]
    [string]$Configuration = "release",
    [string]$InnoCompiler = $env:INNO_SETUP_COMPILER
)

$ErrorActionPreference = "Stop"
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$manifestPath = Join-Path $repoRoot "Cargo.toml"
$manifest = Get-Content -Raw -Encoding utf8 $manifestPath
$versionMatch = [regex]::Match($manifest, '(?m)^version\s*=\s*"([^"]+)"')
if (-not $versionMatch.Success) { throw "Cannot read package version from $manifestPath" }
$version = $versionMatch.Groups[1].Value
$numeric = [regex]::Match($version, '^(\d+)\.(\d+)\.(\d+)')
if (-not $numeric.Success) { throw "Unsupported package version for Windows version information: $version" }
$versionInfo = '{0}.{1}.{2}.0' -f $numeric.Groups[1].Value, $numeric.Groups[2].Value, $numeric.Groups[3].Value

if ($Target -ne "x86_64-pc-windows-msvc") {
    throw "The Inno Setup package is built for x86_64-pc-windows-msvc; got $Target"
}
$binary = Join-Path $repoRoot "target\$Target\$Configuration\wx-clipper.exe"
if (-not (Test-Path -LiteralPath $binary)) {
    $hostBinary = Join-Path $repoRoot "target\$Configuration\wx-clipper.exe"
    if (Test-Path -LiteralPath $hostBinary) { $binary = $hostBinary } else { throw "Missing release executable: $binary" }
}

$compilerCandidates = @()
if ($InnoCompiler) { $compilerCandidates += $InnoCompiler }
$fromPath = Get-Command iscc.exe -ErrorAction SilentlyContinue
if ($fromPath) { $compilerCandidates += $fromPath.Source }
if ($env:ProgramFiles) { $compilerCandidates += (Join-Path $env:ProgramFiles "Inno Setup 6\ISCC.exe") }
if (${env:ProgramFiles(x86)}) { $compilerCandidates += (Join-Path ${env:ProgramFiles(x86)} "Inno Setup 6\ISCC.exe") }
if ($env:LOCALAPPDATA) {
    $compilerCandidates += (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe")
    $compilerCandidates += (Join-Path $env:LOCALAPPDATA "Programs\InnoSetup6\ISCC.exe")
}
$compiler = $compilerCandidates | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1
if (-not $compiler) {
    throw 'Inno Setup 6 compiler (ISCC.exe) was not found. Install Inno Setup 6.3+ or set INNO_SETUP_COMPILER.'
}

$scriptPath = Join-Path $repoRoot "installer\wx-clipper.iss"
$sourceDir = Split-Path -Parent $binary
Write-Output "Using Inno Setup: $compiler"
Write-Output "Packaging: $binary"
& $compiler /Qp "/DMyAppVersion=$version" "/DMyVersionInfoVersion=$versionInfo" "/DMySourceDir=$sourceDir" $scriptPath
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$output = Join-Path $repoRoot "dist\wx-clipper-$version-x64-setup.exe"
if (-not (Test-Path -LiteralPath $output)) { throw "Expected installer was not created: $output" }
$hash = (Get-FileHash -LiteralPath $output -Algorithm SHA256).Hash.ToLowerInvariant()
Write-Output "Installer: $output"
Write-Output "SHA256: $hash"
