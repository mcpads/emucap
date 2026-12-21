# Build the emucap-compatible MesenCE host from a pinned upstream revision.
param([switch]$PrintPatchset)
$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$Here = Split-Path -Parent $MyInvocation.MyCommand.Path
$LockFile = Join-Path $Here "upstream.lock"
$DefaultWork = Join-Path $Here "work"
$Work = if ($env:EMUCAP_MESEN_WORK) { $env:EMUCAP_MESEN_WORK } else { $DefaultWork }

function Get-LockValue([string]$Name) {
    $line = Get-Content -LiteralPath $LockFile | Where-Object { $_ -like "$Name=*" } | Select-Object -First 1
    if (-not $line) { throw "missing $Name in $LockFile" }
    return $line.Substring($Name.Length + 1)
}

function Invoke-Native([string]$Command, [string[]]$Arguments) {
    & $Command @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Command failed with exit code $LASTEXITCODE"
    }
}

$MesenRepo = Get-LockValue "MESEN_REPO"
$MesenTag = Get-LockValue "MESEN_TAG"
$MesenCommit = Get-LockValue "MESEN_COMMIT"
$MesenHostApi = [int](Get-LockValue "MESEN_HOST_API")
$MesenPatchsetHash = Get-LockValue "MESEN_PATCHSET_SHA256"
if ($MesenPatchsetHash -notmatch '^[0-9a-f]{64}$') {
    throw "invalid MESEN_PATCHSET_SHA256 in $LockFile"
}

# Match the POSIX byte order for the ASCII patch names.
$PatchDir = Join-Path $Here "patches"
[string[]]$Patches = @(Get-ChildItem -LiteralPath $PatchDir -File -Filter "*.patch" |
    ForEach-Object { $_.FullName })
[Array]::Sort($Patches, [StringComparer]::Ordinal)
if ($Patches.Count -eq 0 -or (Split-Path -Leaf $Patches[0]) -cne "0000-baseline.patch") {
    throw "missing Mesen baseline patch"
}
$patchStream = [System.IO.MemoryStream]::new()
try {
    foreach ($Patch in $Patches) {
        if (-not (Test-Path -LiteralPath $Patch)) { throw "missing Mesen patch: $Patch" }
        $bytes = [System.IO.File]::ReadAllBytes($Patch)
        $patchStream.Write($bytes, 0, $bytes.Length)
    }
    $patchBytes = $patchStream.ToArray()
} finally {
    $patchStream.Dispose()
}
$sha = [System.Security.Cryptography.SHA256]::Create()
try {
    $ActualPatchsetHash = -join ($sha.ComputeHash($patchBytes) | ForEach-Object { $_.ToString("x2") })
} finally {
    $sha.Dispose()
}
if ($PrintPatchset) {
    Write-Output $ActualPatchsetHash
    return
}
if ($ActualPatchsetHash -ne $MesenPatchsetHash) {
    throw "Mesen patch stack does not match upstream.lock: expected=$MesenPatchsetHash actual=$ActualPatchsetHash"
}

New-Item -ItemType Directory -Force -Path $Work | Out-Null
$WorkItem = Get-Item -Force -LiteralPath $Work
if (($WorkItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
    throw "Mesen work path must not be a reparse point: $Work"
}
$Work = $WorkItem.FullName
$Marker = Join-Path $Work ".emucap-mesen-work"
if (-not (Test-Path -LiteralPath $Marker)) {
    $entries = @(Get-ChildItem -Force -LiteralPath $Work)
    if ($env:EMUCAP_MESEN_WORK -and $entries.Count -gt 0) {
        throw "EMUCAP_MESEN_WORK is not empty or emucap-owned: $Work"
    }
}

$pathHash = [System.Security.Cryptography.SHA256]::Create()
try {
    $pathBytes = [System.Text.Encoding]::UTF8.GetBytes($Work.ToLowerInvariant())
    $mutexSuffix = -join ($pathHash.ComputeHash($pathBytes) | Select-Object -First 16 | ForEach-Object { $_.ToString("x2") })
} finally {
    $pathHash.Dispose()
}
$MutexName = "Local\emucap-build-$mutexSuffix"
$BuildMutex = [System.Threading.Mutex]::new($false, $MutexName)
$MutexHeld = $false
$OwnerFile = Join-Path $Work ".build-owner.json"
$BuildEnvironmentNames = @(
    'CL', 'LINK', 'DOTNET_ROOT', 'DOTNET_ROOT_X64', 'DOTNET_HOST_PATH',
    'DOTNET_MSBUILD_SDK_RESOLVER_CLI_DIR', 'MSBuildSDKsPath',
    'MSBuildEnableWorkloadResolver'
)
$PreviousBuildEnvironment = @{}
foreach ($Name in $BuildEnvironmentNames) {
    $PreviousBuildEnvironment[$Name] = [Environment]::GetEnvironmentVariable($Name, 'Process')
}

try {
    try {
        if (-not $BuildMutex.WaitOne(0)) {
            Write-Host "Waiting for Mesen build lock: $MutexName"
            $null = $BuildMutex.WaitOne()
        }
    } catch [System.Threading.AbandonedMutexException] {
        Write-Warning "Recovered abandoned Mesen build lock: $MutexName"
    }
    $MutexHeld = $true
    @{
        pid = $PID
        start_ticks = (Get-Process -Id $PID).StartTime.ToUniversalTime().Ticks
        mutex = $MutexName
    } | ConvertTo-Json | Set-Content -Encoding UTF8 -LiteralPath $OwnerFile
    if (-not (Test-Path -LiteralPath $Marker)) {
        New-Item -ItemType File -Path $Marker | Out-Null
    }

    $Source = Join-Path $Work "mesen"
    if (Test-Path -LiteralPath $Source) {
        $SourceItem = Get-Item -Force -LiteralPath $Source
        if (($SourceItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "Mesen work source must not be a reparse point: $Source"
        }
    }
    $Origin = if ($env:EMUCAP_MESEN_SRC) { $env:EMUCAP_MESEN_SRC } else { $MesenRepo }
    if ($env:EMUCAP_MESEN_SRC -and -not (Test-Path -LiteralPath (Join-Path $Origin ".git"))) {
        throw "EMUCAP_MESEN_SRC is not a git checkout: $Origin"
    }
    if (-not (Test-Path -LiteralPath (Join-Path $Source ".git"))) {
        if ((Test-Path -LiteralPath $Source) -and @(Get-ChildItem -Force -LiteralPath $Source).Count -gt 0) {
            throw "Mesen work source exists but is not a git checkout: $Source"
        }
        New-Item -ItemType Directory -Force -Path $Source | Out-Null
        Invoke-Native "git" @("init", "-q", $Source)
        Invoke-Native "git" @("-C", $Source, "remote", "add", "origin", $Origin)
    } else {
        Invoke-Native "git" @("-C", $Source, "remote", "set-url", "origin", $Origin)
    }

    Write-Host "Fetching MesenCE $MesenTag ($MesenCommit)"
    Invoke-Native "git" @("-C", $Source, "fetch", "-q", "--depth", "1", "origin", $MesenCommit)
    Invoke-Native "git" @("-C", $Source, "checkout", "-q", "--detach", $MesenCommit)
    $Got = (& git -C $Source rev-parse HEAD).Trim()
    if ($LASTEXITCODE -ne 0 -or $Got -ne $MesenCommit) {
        throw "Mesen revision mismatch: got $Got expected $MesenCommit"
    }
    Invoke-Native "git" @("-C", $Source, "reset", "-q", "--hard", $MesenCommit)
    Invoke-Native "git" @("-C", $Source, "clean", "-fdq")
    if (Test-Path -LiteralPath (Join-Path $Source ".gitmodules")) {
        Invoke-Native "git" @("-C", $Source, "submodule", "update", "--init", "--recursive")
    }

    foreach ($Patch in $Patches) {
        Write-Host "Applying $(Split-Path -Leaf $Patch)"
        Invoke-Native "git" @("-C", $Source, "apply", "--check", $Patch)
        Invoke-Native "git" @("-C", $Source, "apply", $Patch)
    }

    # Keep Windows application resources in the Windows build identity only.
    & (Join-Path $Here "windows-app-manifest.ps1") -Path (Join-Path $Source "UI/app.manifest")

    $VsWhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio/Installer/vswhere.exe"
    $MsBuild = $null
    if (Test-Path -LiteralPath $VsWhere) {
        $MsBuild = (& $VsWhere -latest -products "*" -version "[18.0,19.0)" -requires Microsoft.Component.MSBuild -find "MSBuild\**\Bin\amd64\MSBuild.exe" | Select-Object -First 1)
    }
    if (-not $MsBuild) {
        $command = Get-Command msbuild -ErrorAction SilentlyContinue
        if ($command) { $MsBuild = $command.Source }
    }
    if (-not $MsBuild -or (Get-Item -LiteralPath $MsBuild).VersionInfo.FileMajorPart -ne 18) {
        throw "Mesen requires Visual Studio 2026 MSBuild with the MSVC v143 toolset"
    }

    $DotNet = Get-Command dotnet.exe -ErrorAction SilentlyContinue
    if (-not $DotNet) { throw ".NET 10 SDK was not found" }
    $SdkLine = @(& $DotNet.Source --list-sdks | Where-Object { $_ -match '^10\.0\.[0-9]+ \[' }) | Select-Object -Last 1
    if (-not $SdkLine -or $SdkLine -notmatch '^(\S+) \[(.+)\]$') {
        throw ".NET 10 SDK was not found through $($DotNet.Source)"
    }
    $SdkVersion = $Matches[1]
    $SdkBase = $Matches[2]
    $DotNetRoot = Split-Path -Parent $SdkBase
    $SdkRoot = Join-Path $SdkBase $SdkVersion
    $SdkDirectory = Join-Path $SdkRoot 'Sdks'
    if (-not (Test-Path -LiteralPath $SdkDirectory -PathType Container)) {
        throw ".NET SDK directory is missing: $SdkDirectory"
    }

    Write-Host "Building MesenCE locally with Visual Studio Release/x64"
    # Upstream has comments in both UTF-8 and legacy Japanese encodings. The
    # executable tokens are ASCII, but /WX otherwise turns Visual C++'s
    # locale-dependent source-decoding diagnostics into build failures.
    $env:CL = (($PreviousBuildEnvironment['CL'], '/wd4819', '/wd4828' | Where-Object { $_ }) -join ' ').Trim()
    # Record only the PDB filename in the native core's CodeView entry.
    $env:LINK = (($PreviousBuildEnvironment['LINK'], '/PDBALTPATH:%_PDB%' | Where-Object { $_ }) -join ' ').Trim()
    $env:DOTNET_ROOT = $DotNetRoot
    $env:DOTNET_ROOT_X64 = $DotNetRoot
    $env:DOTNET_HOST_PATH = $DotNet.Source
    $env:DOTNET_MSBUILD_SDK_RESOLVER_CLI_DIR = $DotNetRoot
    $env:MSBuildSDKsPath = $SdkDirectory
    # The standalone SDK has no optional workload manifests. Mesen uses none;
    # disabling that resolver lets Visual Studio MSBuild consume the SDK tree.
    $env:MSBuildEnableWorkloadResolver = 'false'
    Get-ChildItem -Recurse -File -Filter "emucap-mesen-build.json" -Path (Join-Path $Source "bin") -ErrorAction SilentlyContinue |
        Remove-Item -Force -ErrorAction SilentlyContinue
    # Build workers belong to this invocation. Disable MSBuild node reuse and
    # Roslyn's shared compiler so a completed build leaves no helper processes.
    Invoke-Native $MsBuild @((Join-Path $Source "Mesen.sln"), "/restore", "/m", "/nr:false", "/t:Rebuild", "/p:Configuration=Release", "/p:Platform=x64", "/p:UseSharedCompilation=false")
    $Binary = Get-ChildItem -Recurse -File -Filter "Mesen.exe" -Path (Join-Path $Source "bin/win-x64/Release") |
        Select-Object -First 1
    if (-not $Binary) { throw "Mesen build completed without Mesen.exe under bin/win-x64/Release" }

    $Metadata = Join-Path $Binary.DirectoryName "emucap-mesen-build.json"
    # dotnet resolves global.json from the working directory, even for an
    # absolute --project. Use the same .NET 10 SDK as the native solution.
    Push-Location -LiteralPath (Join-Path $Source "UI")
    try {
        $SelectedSdk = & $DotNet.Source --version
        if ($LASTEXITCODE -ne 0 -or $SelectedSdk -ne $SdkVersion) {
            throw "Expected .NET SDK $SdkVersion for Mesen metadata, found $SelectedSdk"
        }
        Invoke-Native $DotNet.Source @("run", "--project", (Join-Path $Here "build-metadata/BuildMetadata.csproj"),
            "--configuration", "Release", "--",
            $Binary.FullName, $MesenRepo, $MesenTag, $MesenCommit, $MesenHostApi, $MesenPatchsetHash)
    } finally {
        Pop-Location
    }

    Write-Host "OK: $($Binary.FullName)"
    Write-Host "metadata: $Metadata"
} finally {
    foreach ($Name in $BuildEnvironmentNames) {
        [Environment]::SetEnvironmentVariable($Name, $PreviousBuildEnvironment[$Name], 'Process')
    }
    Remove-Item -Force -LiteralPath $OwnerFile -ErrorAction SilentlyContinue
    if ($MutexHeld) {
        $BuildMutex.ReleaseMutex()
    }
    $BuildMutex.Dispose()
}
