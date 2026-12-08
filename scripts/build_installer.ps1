param(
    [switch]$BuildCli = $true
)

$ErrorActionPreference = "Stop"

$Root = Split-Path -Parent $PSScriptRoot
$CargoBin = Join-Path $env:USERPROFILE ".cargo\bin"
if (Test-Path -LiteralPath $CargoBin) {
    $env:PATH = "$CargoBin;$env:PATH"
}

$NsisDir = Join-Path $env:LOCALAPPDATA "tauri-tools\nsis-3.11"
$NsisExe = Join-Path $NsisDir "makensis.exe"
$NsisZip = Join-Path $env:TEMP "nsis-3.11.zip"
$NsisUtilsDll = Join-Path $env:TEMP "nsis_tauri_utils.dll"
$NsisZipSha256 = "c7d27f780ddb6cffb4730138cd1591e841f4b7edb155856901cdf5f214394fa1"
$NsisUtilsSha256 = "5ba143b5db4a87d32d6e7802e033330aae56cbceabe0d1e3ba41948385ad4709"

function Write-Utf8NoBom {
    param(
        [string]$Path,
        [string]$Content
    )

    $Utf8NoBom = [System.Text.UTF8Encoding]::new($false)
    [System.IO.File]::WriteAllText($Path, $Content, $Utf8NoBom)
}

function Write-Sha256File {
    param(
        [string]$FilePath
    )

    $Hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $FilePath).Hash.ToLowerInvariant()
    $FileName = [System.IO.Path]::GetFileName($FilePath)
    $ShaPath = "$FilePath.sha256"
    Write-Utf8NoBom -Path $ShaPath -Content "$Hash  $FileName`n"
    return $Hash
}

function Invoke-CargoMetadataJson {
    param(
        [string]$ManifestPath
    )

    $PreviousEncoding = $null
    $ChangedEncoding = $false
    try {
        $PreviousEncoding = [Console]::OutputEncoding
        [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
        $ChangedEncoding = $true
    } catch {}
    try {
        $Output = & cargo metadata --locked --format-version 1 --no-deps --manifest-path $ManifestPath
        if ($LASTEXITCODE -ne 0) {
            throw "cargo metadata failed with exit code $LASTEXITCODE"
        }
        return ($Output -join "`n")
    } finally {
        if ($ChangedEncoding -and $null -ne $PreviousEncoding) {
            try { [Console]::OutputEncoding = $PreviousEncoding } catch {}
        }
    }
}

function Get-WorkspaceInfo {
    $WorkspaceManifest = Join-Path $Root "Cargo.toml"
    $MetadataJson = Invoke-CargoMetadataJson -ManifestPath $WorkspaceManifest

    $Metadata = $MetadataJson | ConvertFrom-Json
    $DesktopPackage = $Metadata.packages | Where-Object { $_.name -eq "bilibilicrawler_desktop" } | Select-Object -First 1
    if (-not $DesktopPackage -or $DesktopPackage.version -notmatch '^\d+\.\d+\.\d+([+-][0-9A-Za-z.-]+)?$') {
        throw "Invalid bilibilicrawler_desktop release version in workspace Cargo.toml: $($DesktopPackage.version)"
    }

    $DesktopBinTarget = $DesktopPackage.targets | Where-Object { $_.kind -contains "bin" } | Select-Object -First 1
    $DesktopBinName = if ($DesktopBinTarget) { $DesktopBinTarget.name } else { "bilibilicrawler_desktop" }

    $CliPackage = $Metadata.packages | Where-Object { $_.name -eq "bilibili_crawler_cli" } | Select-Object -First 1
    $HasCliPackage = $null -ne $CliPackage
    $CliBinName = "bilibili-crawler"
    if ($HasCliPackage) {
        $CliBinTarget = $CliPackage.targets | Where-Object { $_.kind -contains "bin" } | Select-Object -First 1
        if ($CliBinTarget) {
            $CliBinName = $CliBinTarget.name
        }
        if ($CliPackage.version -ne $DesktopPackage.version) {
            Write-Warning "CLI package version ($($CliPackage.version)) differs from desktop version ($($DesktopPackage.version))."
        }
    }

    return [pscustomobject]@{
        Version           = $DesktopPackage.version
        TargetDirectory   = $Metadata.target_directory
        WorkspaceManifest = $WorkspaceManifest
        DesktopBinName    = $DesktopBinName
        HasCliPackage     = $HasCliPackage
        CliBinName        = $CliBinName
    }
}

function Ensure-Download {
    param(
        [string]$Url,
        [string]$Output,
        [string]$Repo,
        [string]$Tag,
        [string]$Pattern,
        [string]$ExpectedSha256
    )

    if ((Test-Path -LiteralPath $Output) -and
        ((Get-FileHash -Algorithm SHA256 -LiteralPath $Output).Hash -ieq $ExpectedSha256)) {
        return
    }
    if (Test-Path -LiteralPath $Output) {
        Remove-Item -LiteralPath $Output -Force
    }

    $CurlArgs = @("-L", "--retry", "5", "--retry-all-errors", "--retry-delay", "3", "--connect-timeout", "30")
    if ($env:SSL_CERT_FILE -and (Test-Path -LiteralPath $env:SSL_CERT_FILE)) {
        $CurlArgs += @("--cacert", $env:SSL_CERT_FILE)
    }
    $CurlArgs += @("-o", $Output, $Url)
    & curl.exe @CurlArgs
    $CurlValid = ($LASTEXITCODE -eq 0) -and (Test-Path -LiteralPath $Output) -and
        ((Get-FileHash -Algorithm SHA256 -LiteralPath $Output).Hash -ieq $ExpectedSha256)
    if (-not $CurlValid -and (Get-Command gh -ErrorAction SilentlyContinue)) {
        if (Test-Path -LiteralPath $Output) {
            Remove-Item -LiteralPath $Output -Force
        }
        gh release download $Tag --repo $Repo --pattern $Pattern --dir (Split-Path -Parent $Output) --clobber
    }
    if ((-not (Test-Path -LiteralPath $Output)) -or
        ((Get-FileHash -Algorithm SHA256 -LiteralPath $Output).Hash -ine $ExpectedSha256)) {
        throw "Failed to obtain verified bundle tool: $Url"
    }
}

function Get-FreeTcpPort {
    $TcpListener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
    try {
        $TcpListener.Start()
        return ([System.Net.IPEndPoint]$TcpListener.LocalEndpoint).Port
    } finally {
        $TcpListener.Stop()
    }
}

function Start-LocalMirror {
    param(
        [hashtable]$Routes
    )

    $HttpListener = $null
    $MirrorPort = 0
    for ($Attempt = 1; $Attempt -le 5; $Attempt++) {
        $CandidatePort = Get-FreeTcpPort
        $CandidateListener = [System.Net.HttpListener]::new()
        $CandidateListener.Prefixes.Add("http://127.0.0.1:$CandidatePort/")
        try {
            $CandidateListener.Start()
            $HttpListener = $CandidateListener
            $MirrorPort = $CandidatePort
            break
        } catch {
            try { $CandidateListener.Close() } catch {}
            if ($Attempt -eq 5) {
                throw "Failed to start local PowerShell HTTP mirror after 5 attempts: $($_.Exception.Message)"
            }
        }
    }

    $Runspace = [runspacefactory]::CreateRunspace()
    $Runspace.Open()
    $PowerShell = [powershell]::Create()
    $PowerShell.Runspace = $Runspace
    $null = $PowerShell.AddScript({
        param(
            [System.Net.HttpListener]$Listener,
            [hashtable]$AssetRoutes
        )

        while ($Listener.IsListening) {
            $Context = $null
            try {
                $Context = $Listener.GetContext()
            } catch {
                if (-not $Listener.IsListening) {
                    break
                }
                continue
            }

            $Response = $Context.Response
            try {
                $Method = $Context.Request.HttpMethod
                if ($Method -ne "GET" -and $Method -ne "HEAD") {
                    $Response.StatusCode = 405
                    $Response.ContentLength64 = 0
                    continue
                }

                $RequestPath = $Context.Request.Url.AbsolutePath
                $AssetPath = $AssetRoutes[$RequestPath]
                if (-not $AssetPath -or -not [System.IO.File]::Exists($AssetPath)) {
                    $Response.StatusCode = 404
                    $Response.ContentLength64 = 0
                    continue
                }

                $FileInfo = [System.IO.FileInfo]::new($AssetPath)
                $Response.StatusCode = 200
                $Response.ContentType = "application/octet-stream"
                $Response.ContentLength64 = $FileInfo.Length
                if ($Method -eq "GET") {
                    $Stream = [System.IO.File]::OpenRead($AssetPath)
                    try {
                        $Stream.CopyTo($Response.OutputStream)
                    } finally {
                        $Stream.Dispose()
                    }
                }
            } catch {
                try {
                    if ($Response.OutputStream.CanWrite) {
                        $Response.Abort()
                    }
                } catch {}
            } finally {
                try { $Response.Close() } catch {}
            }
        }
    }).AddArgument($HttpListener).AddArgument($Routes)

    $AsyncResult = $PowerShell.BeginInvoke()
    return [pscustomobject]@{
        Port        = $MirrorPort
        BaseUrl     = "http://127.0.0.1:$MirrorPort"
        Listener    = $HttpListener
        Runspace    = $Runspace
        PowerShell  = $PowerShell
        AsyncResult = $AsyncResult
    }
}

function Stop-LocalMirror {
    param(
        $Mirror
    )

    if (-not $Mirror) {
        return
    }
    try {
        if ($Mirror.Listener) {
            $Mirror.Listener.Stop()
            $Mirror.Listener.Close()
        }
    } catch {}
    try {
        if ($Mirror.AsyncResult -and $Mirror.AsyncResult.AsyncWaitHandle) {
            $null = $Mirror.AsyncResult.AsyncWaitHandle.WaitOne(3000)
        }
    } catch {}
    try {
        if ($Mirror.PowerShell) {
            $Mirror.PowerShell.Dispose()
        }
    } catch {}
    try {
        if ($Mirror.Runspace) {
            $Mirror.Runspace.Close()
            $Mirror.Runspace.Dispose()
        }
    } catch {}
}

function Assert-MirrorAsset {
    param(
        [string]$Url,
        [string]$ExpectedSha256,
        [string]$ProbePath
    )

    $PreviousProgress = $ProgressPreference
    $ProgressPreference = "SilentlyContinue"
    if (Test-Path -LiteralPath $ProbePath) {
        Remove-Item -LiteralPath $ProbePath -Force
    }
    try {
        Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile $ProbePath
        if ((Get-FileHash -Algorithm SHA256 -LiteralPath $ProbePath).Hash -ine $ExpectedSha256) {
            throw "Local mirror returned an unexpected file: $Url"
        }
    } finally {
        $ProgressPreference = $PreviousProgress
        if (Test-Path -LiteralPath $ProbePath) {
            Remove-Item -LiteralPath $ProbePath -Force
        }
    }
}

function Assert-PureRustPackaging {
    param(
        [string]$RepoRoot
    )

    $RootPrefix = [System.IO.Path]::GetFullPath($RepoRoot).TrimEnd('\') + '\'
    $TauriConfigPath = Join-Path $RepoRoot "desktop\src-tauri\tauri.conf.json"
    if (-not (Test-Path -LiteralPath $TauriConfigPath)) {
        throw "Missing Tauri config: $TauriConfigPath"
    }

    $TauriConfig = Get-Content -LiteralPath $TauriConfigPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($TauriConfig.bundle -and ($null -ne $TauriConfig.bundle.resources)) {
        $ResourceEntries = @()
        if ($TauriConfig.bundle.resources -is [System.Collections.IEnumerable] -and
            -not ($TauriConfig.bundle.resources -is [string])) {
            $ResourceEntries = @($TauriConfig.bundle.resources)
        } elseif ($TauriConfig.bundle.resources -is [pscustomobject]) {
            foreach ($Prop in $TauriConfig.bundle.resources.PSObject.Properties) {
                $ResourceEntries += $Prop.Name
                $ResourceEntries += [string]$Prop.Value
            }
        } else {
            $ResourceEntries = @([string]$TauriConfig.bundle.resources)
        }
        foreach ($Entry in $ResourceEntries) {
            $Normalized = ([string]$Entry).Replace('\', '/').Trim().TrimStart('./')
            if ($Normalized -match '(^|/)resources/backend(/|$)') {
                throw "desktop/src-tauri/tauri.conf.json still declares legacy '$Entry' in bundle.resources; pure-Rust builds must not bundle Python sidecar resources."
            }
        }
    }

    $StaleResourcesDir = [System.IO.Path]::GetFullPath((Join-Path $RepoRoot "desktop\src-tauri\resources"))
    $StaleBackendDir = [System.IO.Path]::GetFullPath((Join-Path $StaleResourcesDir "backend"))
    if (-not $StaleBackendDir.StartsWith($RootPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing to inspect stale backend directory outside repository: $StaleBackendDir"
    }

    if (Test-Path -LiteralPath $StaleBackendDir) {
        $LegacyRuns = Join-Path $StaleBackendDir "sidecar\_internal\analysis-runs"
        $LegacyAssets = Join-Path $StaleBackendDir "sidecar\_internal\analysis-assets"
        if ((Test-Path -LiteralPath $LegacyRuns) -or (Test-Path -LiteralPath $LegacyAssets)) {
            throw "Found legacy analysis-runs/analysis-assets under $StaleBackendDir; move user data out manually before building."
        }
        Write-Warning "Removing stale legacy Python sidecar directory before pure-Rust build: $StaleBackendDir"
        Remove-Item -LiteralPath $StaleBackendDir -Recurse -Force
        if ((Test-Path -LiteralPath $StaleResourcesDir) -and
            (@(Get-ChildItem -LiteralPath $StaleResourcesDir -Force).Count -eq 0)) {
            Remove-Item -LiteralPath $StaleResourcesDir -Force
        }
    }
}

$Workspace = Get-WorkspaceInfo
$ReleaseVersion = $Workspace.Version
Write-Host "Release version verified: $ReleaseVersion (target: $($Workspace.TargetDirectory))"

Assert-PureRustPackaging -RepoRoot $Root

$TauriNsisDir = Join-Path $env:LOCALAPPDATA "tauri\NSIS"
$TauriNsisExe = Join-Path $TauriNsisDir "makensis.exe"
$TauriNsisUtilsDll = Join-Path $TauriNsisDir "Plugins\x86-unicode\additional\nsis_tauri_utils.dll"
$HasCachedTauriNsis = (Test-Path -LiteralPath $TauriNsisExe) -and
    (Test-Path -LiteralPath $TauriNsisUtilsDll) -and
    ((Get-FileHash -Algorithm SHA256 -LiteralPath $TauriNsisUtilsDll).Hash -ieq $NsisUtilsSha256)
if ($HasCachedTauriNsis) {
    $CachedNsisVersion = (& $TauriNsisExe /VERSION 2>$null | Out-String).Trim()
    $HasCachedTauriNsis = ($LASTEXITCODE -eq 0) -and ($CachedNsisVersion -eq "v3.11")
}

$MirrorRoutes = $null
if ($HasCachedTauriNsis) {
    Write-Host "Using verified cached Tauri NSIS v3.11 toolchain: $TauriNsisDir"
    $env:PATH = "$TauriNsisDir;$env:PATH"
    if (Test-Path -LiteralPath $NsisExe) {
        $env:PATH = "$NsisDir;$env:PATH"
    }
} else {
    $NsisUrl = "https://github.com/tauri-apps/binary-releases/releases/download/nsis-3.11/nsis-3.11.zip"
    Ensure-Download -Url $NsisUrl -Output $NsisZip -Repo "tauri-apps/binary-releases" -Tag "nsis-3.11" -Pattern "nsis-3.11.zip" -ExpectedSha256 $NsisZipSha256
    $ExtractRoot = Split-Path -Parent $NsisDir
    New-Item -ItemType Directory -Force -Path $ExtractRoot | Out-Null
    Expand-Archive -LiteralPath $NsisZip -DestinationPath $ExtractRoot -Force
    if (Test-Path -LiteralPath $NsisExe) {
        $env:PATH = "$NsisDir;$env:PATH"
    }

    $NsisUtilsUrl = "https://github.com/tauri-apps/nsis-tauri-utils/releases/download/nsis_tauri_utils-v0.5.3/nsis_tauri_utils.dll"
    Ensure-Download -Url $NsisUtilsUrl -Output $NsisUtilsDll -Repo "tauri-apps/nsis-tauri-utils" -Tag "nsis_tauri_utils-v0.5.3" -Pattern "nsis_tauri_utils.dll" -ExpectedSha256 $NsisUtilsSha256

    $MirrorRoutes = @{
        "/tauri-apps/binary-releases/releases/download/nsis-3.11/nsis-3.11.zip"                       = $NsisZip
        "/tauri-apps/nsis-tauri-utils/releases/download/nsis_tauri_utils-v0.5.3/nsis_tauri_utils.dll" = $NsisUtilsDll
    }
}

$Mirror = $null
$LocationPushed = $false
$HadMirrorEnvironment = Test-Path Env:TAURI_BUNDLER_TOOLS_GITHUB_MIRROR_TEMPLATE
$PreviousMirrorEnvironment = $env:TAURI_BUNDLER_TOOLS_GITHUB_MIRROR_TEMPLATE
try {
    if ($MirrorRoutes) {
        $Mirror = Start-LocalMirror -Routes $MirrorRoutes
        $MirrorBase = $Mirror.BaseUrl
        Assert-MirrorAsset -Url "$MirrorBase/tauri-apps/binary-releases/releases/download/nsis-3.11/nsis-3.11.zip" -ExpectedSha256 $NsisZipSha256 -ProbePath (Join-Path $env:TEMP "tauri-mirror-probe-$PID.zip")
        Assert-MirrorAsset -Url "$MirrorBase/tauri-apps/nsis-tauri-utils/releases/download/nsis_tauri_utils-v0.5.3/nsis_tauri_utils.dll" -ExpectedSha256 $NsisUtilsSha256 -ProbePath (Join-Path $env:TEMP "tauri-mirror-probe-$PID.dll")
        $env:TAURI_BUNDLER_TOOLS_GITHUB_MIRROR_TEMPLATE = "$MirrorBase/<owner>/<repo>/releases/download/<version>/<asset>"
    }

    Push-Location $Root
    $LocationPushed = $true

    if (-not (Get-Command corepack -ErrorAction SilentlyContinue)) {
        throw "Corepack is required to run the pinned pnpm 10.28.0 toolchain"
    }
    $PnpmVersion = & corepack pnpm@10.28.0 --version
    if ($LASTEXITCODE -ne 0 -or $PnpmVersion.Trim() -ne "10.28.0") {
        throw "Unable to activate pinned pnpm 10.28.0"
    }
    & corepack pnpm@10.28.0 --dir desktop install --frozen-lockfile
    if ($LASTEXITCODE -ne 0) {
        throw "pnpm install failed with exit code $LASTEXITCODE"
    }

    $TargetDirFull = [System.IO.Path]::GetFullPath($Workspace.TargetDirectory)
    $TargetDirPrefix = $TargetDirFull.TrimEnd('\') + '\'
    $ReleaseDirFull = [System.IO.Path]::GetFullPath((Join-Path $TargetDirFull "release"))
    $BundleDirFull = [System.IO.Path]::GetFullPath((Join-Path $ReleaseDirFull "bundle\nsis"))
    if (-not $BundleDirFull.StartsWith($TargetDirPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing to clean NSIS output outside Cargo target directory: $BundleDirFull"
    }
    if (Test-Path -LiteralPath $BundleDirFull) {
        Remove-Item -LiteralPath $BundleDirFull -Recurse -Force
    }

    & corepack pnpm@10.28.0 --dir desktop tauri build --bundles nsis -- --locked
    if ($LASTEXITCODE -ne 0) {
        throw "tauri build failed with exit code $LASTEXITCODE"
    }
    if (-not (Test-Path -LiteralPath $BundleDirFull)) {
        throw "NSIS bundle directory was not created: $BundleDirFull"
    }

    $InstallerPath = Join-Path $BundleDirFull "BilibiliCrawler_${ReleaseVersion}_x64-setup.exe"
    if (-not (Test-Path -LiteralPath $InstallerPath)) {
        throw "Expected NSIS installer was not produced: $InstallerPath"
    }
    $InstallerFileName = "BilibiliCrawler-Setup-$ReleaseVersion-x64.exe"
    $Target = Join-Path $BundleDirFull $InstallerFileName
    Move-Item -LiteralPath $InstallerPath -Destination $Target -Force
    $InstallerSha256 = Write-Sha256File -FilePath $Target
    $InstallerBytes = [int64](Get-Item -LiteralPath $Target).Length
    Write-Host "Installer ready: $Target ($InstallerBytes bytes, SHA-256: $InstallerSha256)"

    $DesktopExeFileName = "$($Workspace.DesktopBinName).exe"
    $DesktopExePath = Join-Path $ReleaseDirFull $DesktopExeFileName
    if (-not (Test-Path -LiteralPath $DesktopExePath)) {
        throw "Expected desktop executable was not found: $DesktopExePath"
    }
    $DesktopExeBytes = [int64](Get-Item -LiteralPath $DesktopExePath).Length
    $DesktopExeSha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $DesktopExePath).Hash.ToLowerInvariant()

    $CliBuilt = $false
    $CliExeFileName = "$($Workspace.CliBinName).exe"
    $CliExeBytes = $null
    $CliExeSha256 = $null
    if ($BuildCli) {
        $CliCrateManifest = Join-Path $Root "crates\cli\Cargo.toml"
        if ($Workspace.HasCliPackage) {
            & cargo build --release --locked --manifest-path $Workspace.WorkspaceManifest -p bilibili_crawler_cli
            if ($LASTEXITCODE -ne 0) {
                throw "cargo build for bilibili_crawler_cli failed with exit code $LASTEXITCODE"
            }
            $CliSourcePath = Join-Path $ReleaseDirFull $CliExeFileName
            if (-not (Test-Path -LiteralPath $CliSourcePath)) {
                throw "Expected CLI executable was not produced: $CliSourcePath"
            }
            $CliOutputPath = Join-Path $BundleDirFull $CliExeFileName
            Copy-Item -LiteralPath $CliSourcePath -Destination $CliOutputPath -Force
            $CliExeSha256 = Write-Sha256File -FilePath $CliOutputPath
            $CliExeBytes = [int64](Get-Item -LiteralPath $CliOutputPath).Length
            $CliBuilt = $true
            Write-Host "CLI/MCP binary ready: $CliOutputPath ($CliExeBytes bytes, SHA-256: $CliExeSha256)"
        } elseif (Test-Path -LiteralPath $CliCrateManifest) {
            & cargo build --release --locked --manifest-path $CliCrateManifest
            if ($LASTEXITCODE -ne 0) {
                throw "cargo build for crates/cli failed with exit code $LASTEXITCODE"
            }
            $CliMetaJson = Invoke-CargoMetadataJson -ManifestPath $CliCrateManifest
            $CliMeta = $CliMetaJson | ConvertFrom-Json
            $CliSourcePath = Join-Path $CliMeta.target_directory "release\$CliExeFileName"
            if (-not (Test-Path -LiteralPath $CliSourcePath)) {
                throw "Expected CLI executable was not produced: $CliSourcePath"
            }
            $CliOutputPath = Join-Path $BundleDirFull $CliExeFileName
            Copy-Item -LiteralPath $CliSourcePath -Destination $CliOutputPath -Force
            $CliExeSha256 = Write-Sha256File -FilePath $CliOutputPath
            $CliExeBytes = [int64](Get-Item -LiteralPath $CliOutputPath).Length
            $CliBuilt = $true
            Write-Host "CLI/MCP binary ready: $CliOutputPath ($CliExeBytes bytes, SHA-256: $CliExeSha256)"
        } else {
            Write-Warning "Skipping CLI build: crates/cli (bilibili_crawler_cli) is not present in this checkout."
        }
    }

    if (Test-Path -LiteralPath (Join-Path $Root "desktop\src-tauri\resources\backend")) {
        throw "Unexpected legacy desktop/src-tauri/resources/backend directory exists after build."
    }

    $ManifestObject = [ordered]@{
        schema                 = 2
        version                = $ReleaseVersion
        installer_file         = $InstallerFileName
        installer_bytes        = $InstallerBytes
        installer_sha256       = $InstallerSha256
        desktop_exe_file       = $DesktopExeFileName
        desktop_exe_bytes      = $DesktopExeBytes
        desktop_exe_sha256     = $DesktopExeSha256
    }
    if ($CliBuilt) {
        $ManifestObject["cli_exe_file"] = $CliExeFileName
        $ManifestObject["cli_exe_bytes"] = $CliExeBytes
        $ManifestObject["cli_exe_sha256"] = $CliExeSha256
    }
    $ManifestObject["python_sidecar_bundled"] = $false

    $PayloadManifest = Join-Path $BundleDirFull "installer-payload-manifest.json"
    $ManifestJson = ($ManifestObject | ConvertTo-Json -Depth 4) + "`n"
    Write-Utf8NoBom -Path $PayloadManifest -Content $ManifestJson
    Write-Host "Payload manifest written: $PayloadManifest"
} finally {
    if ($LocationPushed) {
        Pop-Location
    }
    Stop-LocalMirror -Mirror $Mirror
    if ($HadMirrorEnvironment) {
        $env:TAURI_BUNDLER_TOOLS_GITHUB_MIRROR_TEMPLATE = $PreviousMirrorEnvironment
    } else {
        Remove-Item Env:TAURI_BUNDLER_TOOLS_GITHUB_MIRROR_TEMPLATE -ErrorAction SilentlyContinue
    }
}
