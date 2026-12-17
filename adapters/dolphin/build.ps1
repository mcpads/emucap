# Build the pinned Dolphin native adapter on Windows.
#
# Requirements: Visual Studio 2026 with MSVC and a Windows SDK, plus Git, CMake and Ninja.
#
#   build.ps1 [-Src <source-directory>] [-Jobs 2]
param(
  [string]$Src = "",
  [ValidateRange(1, 64)]
  [int]$Jobs = 2,
  [switch]$PrintPatchset
)
$ErrorActionPreference = "Stop"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
if (-not $Src) { $Src = Join-Path $here "work\dolphin-src" }

function Invoke-NativeChecked([string]$Program, [string[]]$Arguments, [string]$FailureMessage) {
  # Windows PowerShell 5.1 surfaces native stderr as error records.  Commands
  # such as Git use stderr for normal progress, so decide success from the
  # process exit code while retaining the script-wide fail-fast preference.
  $previousPreference = $ErrorActionPreference
  $exitCode = $null
  try {
    $ErrorActionPreference = "Continue"
    & $Program @Arguments
    $exitCode = $LASTEXITCODE
  } finally {
    $ErrorActionPreference = $previousPreference
  }
  if ($null -eq $exitCode -or $exitCode -ne 0) {
    throw "$FailureMessage (exit code $exitCode)"
  }
}

$lock = @{}
foreach ($line in Get-Content -LiteralPath (Join-Path $here "upstream.lock")) {
  if ($line -match '^([^=]+)=(.*)$') {
    $lock[$matches[1]] = $matches[2]
  }
}
foreach ($key in @("DOLPHIN_REPO", "DOLPHIN_COMMIT", "DOLPHIN_HOST_API", "DOLPHIN_PATCHSET_SHA256")) {
  if (-not $lock.ContainsKey($key) -or -not $lock[$key]) {
    throw "upstream.lock is missing $key"
  }
}

# Match the bytewise patch order used by the Unix recipe and lock manifest.
[string[]]$patchNames = @(Get-ChildItem -LiteralPath (Join-Path $here "patches") -File -Filter "*.patch" | ForEach-Object { $_.Name })
[Array]::Sort($patchNames, [StringComparer]::Ordinal)
if ($patchNames.Count -eq 0 -or $patchNames[0] -cne "0000-baseline.patch") {
  throw "Missing Dolphin baseline patch"
}

$recordHeaders = @("EmuCapPPCDispatch.h", "EmuCapPPCFrame.h", "EmuCapPPCWindow.inl", "EmuCapPPCSave.inl", "EmuCapRecordWindow.h", "EmuCapRecordSink.h")
function Get-LowerSha256([string]$Path) {
  (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

$digestInputs = @("EmuCap.cpp", "EmuCap.h", "EmuCapInput.cpp", "EmuCapInput.h", "EmuCapTemporal.h", "EmuCapPacing.h", "EmuCapAudio.h", "EmuCapOwner.h", "EmuCapWire.h", "EmuCapOwned.inl", "../_common/emucap_front_auth.h")
$digestInputs += @($recordHeaders | Where-Object { Test-Path -LiteralPath (Join-Path $here $_) })
$digestInputs += "../_common/emucap_instruction_block.h"
$digestInputs += $patchNames | ForEach-Object { "patches/$_" }
$manifestLines = foreach ($relative in $digestInputs) {
  $nativePath = Join-Path $here ($relative -replace '/', [System.IO.Path]::DirectorySeparatorChar)
  "$(Get-LowerSha256 $nativePath)  $relative"
}
$manifestBytes = [System.Text.UTF8Encoding]::new($false).GetBytes(
  (($manifestLines -join "`n") + "`n")
)
$sha = [System.Security.Cryptography.SHA256]::Create()
try {
  $patchset = (
    [System.BitConverter]::ToString($sha.ComputeHash($manifestBytes)) -replace '-', ''
  ).ToLowerInvariant()
} finally {
  $sha.Dispose()
}
if ($PrintPatchset) {
  Write-Output $patchset
  return
}
if ($lock.DOLPHIN_PATCHSET_SHA256 -ne "pending" -and
    $patchset -ne $lock.DOLPHIN_PATCHSET_SHA256) {
  throw "patchset digest differs from upstream.lock"
}

if (-not (Test-Path -LiteralPath (Join-Path $Src ".git") -PathType Container)) {
  New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Src) | Out-Null
  Invoke-NativeChecked git @("clone", "--filter=blob:none", $lock.DOLPHIN_REPO, $Src) "failed to clone Dolphin"
}

Invoke-NativeChecked git @("-C", $Src, "fetch", "--depth", "1", "origin", $lock.DOLPHIN_COMMIT) "failed to fetch the pinned Dolphin revision"
Invoke-NativeChecked git @("-C", $Src, "checkout", "--detach", $lock.DOLPHIN_COMMIT) "failed to check out the pinned Dolphin revision"
# SPIRV-Cross contains generated reference filenames that exceed Win32's
# legacy MAX_PATH limit. Keep long-path handling scoped to this Git command;
# changing the runner-wide Git configuration would outlive this build.
Invoke-NativeChecked git @("-c", "core.longpaths=true", "-C", $Src, "submodule", "update", "--init", "--recursive", "--depth", "1", "--jobs", "4") "failed to update Dolphin submodules"

# Include every upstream file from the pinned series when reusing the checkout.
# Git reports paths relative to the source root, even for newly created headers.
$patchFiles = @($patchNames | ForEach-Object { Join-Path $here "patches/$_" })
$stats = Invoke-NativeChecked git (@("-C", $Src, "apply", "--numstat", "--") + $patchFiles) "failed to list Dolphin patch targets"
$targets = @($stats | ForEach-Object {
  $path = ($_ -split "\t", 3)[2]
  if ($path -notmatch '^(?:[A-Za-z0-9_-][A-Za-z0-9_.-]*/)*[A-Za-z0-9_-][A-Za-z0-9_.-]*$' -or
      (Test-Path -LiteralPath (Join-Path $Src $path) -PathType Container)) {
    throw "invalid Dolphin patch target: $path"
  }
  $path
} | Sort-Object -Unique)
if (-not $targets.Count) { throw "missing Dolphin patch targets" }
$tracked = @(Invoke-NativeChecked git (@("-C", $Src, "ls-files", "--") + $targets) "failed to identify tracked patch targets")
if ($tracked.Count) {
  Invoke-NativeChecked git (@("-C", $Src, "checkout", "--") + $tracked) "failed to restore tracked patch targets"
}
Invoke-NativeChecked git (@("-C", $Src, "clean", "-fq", "--") + $targets) "failed to remove patch-created files"
Invoke-NativeChecked git @(
  "-C", $Src, "clean", "-fdq", "--",
  "Source/Core/Core/EmuCap.cpp", "Source/Core/Core/EmuCap.h",
  "Source/Core/Core/EmuCapInput.cpp", "Source/Core/Core/EmuCapInput.h",
  "Source/Core/Core/EmuCapTemporal.h", "Source/Core/Core/EmuCapOwner.h",
  "Source/Core/Core/EmuCapWire.h", "Source/Core/Core/EmuCapOwned.inl",
  "Source/Core/Core/EmuCapPacing.h", "Source/Core/Core/EmuCapAudio.h",
  "Source/Core/Core/EmuCapFrontAuth.h"
) "failed to clean stale adapter sources"

foreach ($h in $recordHeaders) {
  $rel = "Source/Core/Core/$h"
  Invoke-NativeChecked git @("-C",$Src,"clean","-fdq","--",$rel) "failed to clear old recording header"
  if (Test-Path -LiteralPath (Join-Path $here $h)) {
    Copy-Item -LiteralPath (Join-Path $here $h) -Destination (Join-Path $Src $rel) -Force
  }
}
Copy-Item -LiteralPath (Join-Path $here "../_common/emucap_instruction_block.h") -Destination (Join-Path $Src "Source/Core/Core/EmuCapInstructionBlock.h") -Force
Copy-Item -LiteralPath (Join-Path $here "EmuCap.cpp") `
  -Destination (Join-Path $Src "Source\Core\Core\EmuCap.cpp") -Force
Copy-Item -LiteralPath (Join-Path $here "EmuCap.h") `
  -Destination (Join-Path $Src "Source\Core\Core\EmuCap.h") -Force
Copy-Item -LiteralPath (Join-Path $here "EmuCapInput.cpp") `
  -Destination (Join-Path $Src "Source\Core\Core\EmuCapInput.cpp") -Force
Copy-Item -LiteralPath (Join-Path $here "EmuCapInput.h") `
  -Destination (Join-Path $Src "Source\Core\Core\EmuCapInput.h") -Force
Copy-Item -LiteralPath (Join-Path $here "EmuCapTemporal.h") `
  -Destination (Join-Path $Src "Source\Core\Core\EmuCapTemporal.h") -Force
foreach ($source in @("EmuCapOwner.h", "EmuCapWire.h", "EmuCapOwned.inl")) {
  Copy-Item -LiteralPath (Join-Path $here $source) -Destination (Join-Path $Src "Source\Core\Core\$source") -Force
}
Copy-Item -LiteralPath (Join-Path $here "EmuCapPacing.h") `
  -Destination (Join-Path $Src "Source\Core\Core\EmuCapPacing.h") -Force

Copy-Item -LiteralPath (Join-Path $here "EmuCapAudio.h") `
  -Destination (Join-Path $Src "Source\Core\Core\EmuCapAudio.h") -Force
Copy-Item -LiteralPath (Join-Path $here "..\_common\emucap_front_auth.h") `
  -Destination (Join-Path $Src "Source\Core\Core\EmuCapFrontAuth.h") -Force

foreach ($patchName in $patchNames) {
  $patch = Get-Item -LiteralPath (Join-Path (Join-Path $here "patches") $patchName)
  Write-Output "[patch] applying $($patch.Name)"
  Invoke-NativeChecked git @("-C", $Src, "apply", "--check", $patch.FullName) "patch does not apply cleanly: $($patch.Name)"
  Invoke-NativeChecked git @("-C", $Src, "apply", $patch.FullName) "failed to apply patch: $($patch.Name)"
}

$vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path -LiteralPath $vswhere -PathType Leaf)) {
  throw "Visual Studio Installer vswhere.exe was not found"
}
$installation = Invoke-NativeChecked $vswhere @("-latest", "-products", "*", "-version", "[18.0,19.0)", "-requires", "Microsoft.VisualStudio.Component.VC.Tools.x86.x64", "-property", "installationPath") "Visual Studio 2026 discovery failed"
if (-not $installation) { throw "Visual Studio 2026 C++ tools were not found" }
$vcvars = Join-Path $installation "VC\Auxiliary\Build\vcvars64.bat"
$armHost = Join-Path $installation "VC\Auxiliary\Build\vcvarsarm64_amd64.bat"
$hostCpu = Get-CimInstance Win32_Processor -Property Architecture -ErrorAction SilentlyContinue | Select-Object -First 1
if ($hostCpu.Architecture -eq 12 -and
    (Test-Path -LiteralPath $armHost -PathType Leaf)) {
  $vcvars = $armHost
}
if (-not (Test-Path -LiteralPath $vcvars -PathType Leaf)) { throw "Visual Studio vcvars64.bat was not found" }

$bat = @"
@echo off
call "$vcvars"
if errorlevel 1 exit /b %ERRORLEVEL%
cd /d "$Src"
rem Trim __FILE__ diagnostics and the embedded PDB name in both frontends.
set "CL=%CL% /FC /d1trimfile:"%CD%""
set "LINK=%LINK% /PDBALTPATH:%%_PDB%%"
cmake --fresh -S . -B build-emucap-windows -G Ninja -DCMAKE_SYSTEM_NAME=Windows -DCMAKE_SYSTEM_PROCESSOR=AMD64 -DCMAKE_C_FLAGS_INIT=/utf-8 -DCMAKE_BUILD_TYPE=Release -DENABLE_QT=ON -DENABLE_NOGUI=ON -DUSE_SYSTEM_LIBS=OFF
if errorlevel 1 exit /b %ERRORLEVEL%
cmake --build build-emucap-windows --target dolphin-emu dolphin-nogui --parallel $Jobs
exit /b %ERRORLEVEL%
"@
$tmp = Join-Path $env:TEMP "emucap-dolphin-build-$PID.bat"
try {
  [System.IO.File]::WriteAllText($tmp, $bat, [System.Text.Encoding]::ASCII)
  Invoke-NativeChecked cmd @("/c", $tmp) "Dolphin CMake build failed"
} finally {
  Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
}

# Keep the adapter bundle layout stable while upstream builds through CMake.
$output = Join-Path $Src "Binary\x64"
New-Item -ItemType Directory -Force -Path $output | Out-Null
Copy-Item -Path (Join-Path $Src "build-emucap-windows\Binaries\*") -Destination $output -Recurse -Force

$binary = Join-Path $Src "Binary\x64\Dolphin.exe"
foreach ($name in @('Dolphin.exe', 'DolphinNoGUI.exe')) {
  $required = Join-Path $Src "Binary\x64\$name"
  if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
    throw "Dolphin build completed without the expected binary: $required"
  }
}
$sysDir = Join-Path $output "Sys"
Invoke-NativeChecked cmake @("-E","copy_directory",(Join-Path $Src "Data/Sys"),$sysDir) "failed to stage Dolphin Sys"
$tempDigest = [IO.Path]::GetTempFileName()
try {
  Invoke-NativeChecked cmake @("-DROOT=$sysDir","-DOUTPUT=$tempDigest","-P",(Join-Path $here "hash-sys.cmake")) "failed to hash Dolphin Sys"
  $sysDigest = [IO.File]::ReadAllText($tempDigest).Trim()
} finally { Remove-Item -LiteralPath $tempDigest -Force }
$executables = [ordered]@{}
foreach ($program in @("Dolphin.exe","DolphinNoGUI.exe")) {
  $executables[$program] = Get-LowerSha256 (Join-Path $output $program)
}
$metadata = [ordered]@{
  upstream = $lock.DOLPHIN_REPO
  commit = $lock.DOLPHIN_COMMIT
  host_api = [int]$lock.DOLPHIN_HOST_API
  patchset_sha256 = $patchset
  executable_sha256 = $executables
  sys_manifest_sha256 = $sysDigest
} | ConvertTo-Json
$metadataPath = Join-Path (Split-Path -Parent $binary) "emucap-dolphin-build.json"
[System.IO.File]::WriteAllText(
  $metadataPath,
  "$metadata`n",
  [System.Text.UTF8Encoding]::new($false)
)
Write-Output "[build] completed: $binary"
Write-Output "[build] metadata: $metadataPath"
