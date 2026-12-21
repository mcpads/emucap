# Build the pinned PPSSPP Headless adapter with Visual Studio 2022 and CMake.
param([ValidateRange(1, 64)][int]$Jobs = 2, [switch]$PrintPatchset)
$ErrorActionPreference = "Stop"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$work = if ($env:EMUCAP_PPSSPP_WORK) { $env:EMUCAP_PPSSPP_WORK } else { Join-Path $here "work" }

function Invoke-Checked([string]$Program, [string[]]$Arguments) {
  # Windows PowerShell 5.1 wraps a native process' stderr as non-terminating
  # error records.  Git writes routine progress there, so the script-wide
  # Stop preference must not turn successful native commands into failures.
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
    throw "$Program failed with exit code $exitCode"
  }
}

function Test-GitCommit([string]$Repository, [string]$Commit) {
  $previousPreference = $ErrorActionPreference
  $exitCode = $null
  try {
    $ErrorActionPreference = "SilentlyContinue"
    & git -C $Repository cat-file -e "$Commit^{commit}" 2>$null
    $exitCode = $LASTEXITCODE
  } finally {
    $ErrorActionPreference = $previousPreference
  }
  return ($null -ne $exitCode -and $exitCode -eq 0)
}

$lock = @{}
Get-Content -LiteralPath (Join-Path $here "upstream.lock") | ForEach-Object {
  if ($_ -match '^([^=]+)=(.*)$') { $lock[$matches[1]] = $matches[2] }
}
foreach ($key in @("PPSSPP_REPO", "PPSSPP_COMMIT", "PPSSPP_PATCHSET_SHA256")) {
  if (-not $lock[$key]) { throw "upstream.lock is missing $key" }
}
[string[]]$patches = @(Get-ChildItem -LiteralPath (Join-Path $here "patches") -Filter "*.patch" -File |
  ForEach-Object { $_.FullName })
[Array]::Sort($patches, [StringComparer]::Ordinal)
if ($patches.Count -eq 0 -or (Split-Path -Leaf $patches[0]) -cne "0000-baseline.patch" -or
    (Get-Item -LiteralPath $patches[0]).Length -eq 0) {
  throw "missing PPSSPP baseline patch"
}
$stream = [IO.MemoryStream]::new()
$sha = [Security.Cryptography.SHA256]::Create()
try {
  foreach ($patch in $patches) {
    $bytes = [IO.File]::ReadAllBytes($patch)
    $stream.Write($bytes, 0, $bytes.Length)
  }
  $digest = [BitConverter]::ToString($sha.ComputeHash($stream.ToArray())).Replace('-', '').ToLowerInvariant()
} finally { $stream.Dispose(); $sha.Dispose() }
if ($PrintPatchset) { Write-Output $digest; exit 0 }
if ($digest -ne $lock.PPSSPP_PATCHSET_SHA256) { throw "PPSSPP patch stack differs from upstream.lock" }

New-Item -ItemType Directory -Force -Path $work | Out-Null
$workItem = Get-Item -Force -LiteralPath $work
if (($workItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
  throw "PPSSPP work path must not be a reparse point: $work"
}
$work = $workItem.FullName
$marker = Join-Path $work ".emucap-ppsspp-work"
if ($env:EMUCAP_PPSSPP_WORK -and -not (Test-Path -LiteralPath $marker) -and
    @(Get-ChildItem -Force -LiteralPath $work).Count -gt 0) {
  throw "EMUCAP_PPSSPP_WORK is not empty or emucap-owned: $work"
}
$sha = [Security.Cryptography.SHA256]::Create()
try {
  $suffix = [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($work.ToLowerInvariant()))).Replace('-', '')
} finally { $sha.Dispose() }
$mutex = [Threading.Mutex]::new($false, "Local\emucap-ppsspp-build-$suffix")
$held = $false
try {
  try { $held = $mutex.WaitOne() } catch [Threading.AbandonedMutexException] { $held = $true }
  New-Item -ItemType File -Force -Path $marker | Out-Null
  $src = Join-Path $work "ppsspp"
  if ((Test-Path -LiteralPath $src) -and
      ((Get-Item -Force -LiteralPath $src).Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
    throw "PPSSPP source must not be a reparse point: $src"
  }
  if (-not (Test-Path -LiteralPath (Join-Path $src ".git"))) {
    $origin = if ($env:EMUCAP_PPSSPP_SRC) { $env:EMUCAP_PPSSPP_SRC } else { $lock.PPSSPP_REPO }
    if ((Test-Path -LiteralPath $src) -and @(Get-ChildItem -Force -LiteralPath $src).Count -gt 0) {
      throw "PPSSPP source exists but is not a git checkout: $src"
    }
    Invoke-Checked git @("init", $src)
    Invoke-Checked git @("-C", $src, "remote", "add", "origin", $origin)
  }
  if (-not (Test-GitCommit $src $lock.PPSSPP_COMMIT)) {
    Invoke-Checked git @("-C", $src, "fetch", "--depth", "1", "--update-shallow", "origin", $lock.PPSSPP_COMMIT)
  }
  Invoke-Checked git @("-C", $src, "checkout", "--detach", "--force", $lock.PPSSPP_COMMIT)
  Invoke-Checked git @("-C", $src, "clean", "-fq", "--", "Core/Debugger/WebSocket/SaveStateSubscriber.cpp",
    "Core/Debugger/WebSocket/SaveStateSubscriber.h", "Core/EmucapPacing.h", "Core/MIPS/EmucapDispatch.h")
  Invoke-Checked git @("-C", $src, "submodule", "update", "--init", "--recursive", "--depth", "1", "--jobs", "$Jobs")
  foreach ($patch in $patches) {
    Invoke-Checked git @("-C", $src, "apply", "--index", $patch)
  }

  $cmake = Get-Command cmake -ErrorAction SilentlyContinue
  if ($cmake) { $cmake = $cmake.Source } else {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
    if (-not (Test-Path -LiteralPath $vswhere)) { throw "CMake and Visual Studio Installer were not found" }
    $installation = & $vswhere -latest -products "*" -version '[17.0,18.0)' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if (-not $installation) { throw "Visual Studio 2022 C++ tools were not found" }
    $cmake = Join-Path $installation "Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe"
    if (-not (Test-Path -LiteralPath $cmake)) { throw "Install the Visual Studio CMake component" }
  }
  $build = Join-Path $src "build-headless"
  # Visual Studio reports the host CPU in CMAKE_SYSTEM_PROCESSOR on ARM Windows.
  # Bind upstream's CPU selection to the x64 target selected above, including bundled FFmpeg.
  # Recompute cached CPU options left by an earlier host-derived configure.
  Invoke-Checked $cmake @("-S", $src, "-B", $build, "-G", "Visual Studio 17 2022", "-A", "x64", "-DFORCED_CPU=x86_64", "-U", "X86", "-U", "X86_64", "-DHEADLESS=ON")
  # Keep the compiler's __FILE__ strings relative to this checkout.
  $previousCl = $env:CL
  try {
    $env:CL = ($previousCl + ' /FC /d1trimfile:"' + $src + '"').Trim()
    Invoke-Checked $cmake @("--build", $build, "--config", "Release", "--target", "PPSSPPHeadless", "--parallel", "$Jobs")
  } finally {
    $env:CL = $previousCl
  }
  $binDir = Join-Path $build "Release"
  $binary = Join-Path $binDir "PPSSPPHeadless.exe"
  if (-not (Test-Path -LiteralPath $binary -PathType Leaf)) { throw "PPSSPPHeadless.exe was not produced" }
  Copy-Item -LiteralPath (Join-Path $build "assets") -Destination $binDir -Recurse -Force
  Invoke-Checked $cmake @("-DBINARY=$binary", "-DUPSTREAM=$($lock.PPSSPP_REPO)",
    "-DCOMMIT=$($lock.PPSSPP_COMMIT)", "-DPATCHSET=$digest", "-P", (Join-Path $here "build-identity.cmake"))
  Write-Output "[build] completed: $binary"
} finally {
  if ($held) { $mutex.ReleaseMutex() }
  $mutex.Dispose()
}
