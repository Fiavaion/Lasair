# Builds the Lasair installers (FR-H5, PRD A68) with WiX Toolset v5:
#   dist\Lasair-<version>-windows-x64.msi        the app, the CLI, the
#       examples and Packs, the bundled CPython (python-build-standalone, pinned in
#       packaging\python-runtime.env and checked by SHA-256) and the AI Host
#   dist\Lasair-<version>-windows-x64-setup.exe  a Burn bundle: the
#       Microsoft Visual C++ runtime, then that MSI (bundle.wxs)
# Unsigned by default; signs the executables, the MSI and the bundle when a
# certificate is configured. See docs/install.md.
#
#   pwsh packaging/windows/build-msi.ps1 [-SkipBuild] [-FfmpegOnly]
#
# -FfmpegOnly (with LSR_BUNDLE_FFMPEG=1) builds FFmpeg and stops: a later run
# finds it in target\ffmpeg. The release workflow runs FFmpeg's own configure
# and make this way before the signing certificate is there.
#
# Needs: Rust (MSVC), the .NET SDK and WiX v5 with two extensions:
#   dotnet tool install --global wix --version 5.0.2
#   wix extension add -g WixToolset.BootstrapperApplications.wixext/5.0.2 WixToolset.Util.wixext/5.0.2
# (Util: the MSI's quiet uninstall action and the bundle's registry search)
# (the script adds the extensions itself when they are missing).
#
# Environment (all optional):
#   LSR_VERSION                  version (default: the workspace version)
#   LSR_VCREDIST                 path to vc_redist.x64.exe; otherwise it is
#                                downloaded from Microsoft into $LSR_DIST\tools.
#                                Either way it must carry a valid Microsoft
#                                Authenticode signature
#   LSR_VCREDIST_SHA256          also require this SHA-256 of it
#   CARGO_TARGET_DIR             as for cargo (default: target)
#   LSR_DIST                     output folder (default: dist)
#   LSR_WIN_SIGN_THUMBPRINT      SHA-1 thumbprint of a code-signing certificate
#                                in the certificate store (or a hardware token), or:
#   LSR_WIN_SIGN_PFX             path to a .pfx file, with
#   LSR_WIN_SIGN_PFX_PASSWORD    its password
#   LSR_WIN_TIMESTAMP_URL        RFC 3161 timestamp server
#                                (default http://timestamp.digicert.com)
#   LSR_BUNDLE_FFMPEG=1          also build the LGPL FFmpeg from its pinned
#                                source release (packaging\ffmpeg\build-ffmpeg.sh,
#                                run in MSYS2's bash with MSVC), build the
#                                programs with the `ffmpeg` feature against it
#                                and install its four DLLs beside them (PRD A23).
#                                Off by default until a dry run has been
#                                checked; without it only HAP and stills play.
#                                Needs MSYS2 (LSR_MSYS2, default C:\msys64) with
#                                make, diffutils, pkgconf and nasm, and Visual
#                                Studio's C++ build tools (found with vswhere)
#
# THIRD-PARTY-NOTICES.txt (every Rust crate's licence, CPython's and, when
# bundled, FFmpeg's) is generated with cargo-about at the version pinned in
# packaging\tools.env (about.toml), rendered by packaging\third-party-notices.py
# with packaging\notices-copyright.toml, and installed beside the executables:
#   cargo install cargo-about --locked --features cli --version <that version>
param([switch]$SkipBuild, [switch]$FfmpegOnly)
$ErrorActionPreference = 'Stop'

$root = (Resolve-Path "$PSScriptRoot\..\..").Path
Set-Location $root
$version = $env:LSR_VERSION
if (-not $version) {
    $version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' |
        Select-Object -First 1).Matches[0].Groups[1].Value
}
# MSI versions are numeric (major.minor.build): drop a pre-release suffix.
$msiVersion = ($version -split '[-+]')[0]
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "$root\target" }
$dist = if ($env:LSR_DIST) { $env:LSR_DIST } else { "$root\dist" }
$bin = "$target\release"
$tools = "$dist\tools"
New-Item -ItemType Directory -Force $tools | Out-Null

# The bundled CPython: download, check against its pin, unpack (once).
$pins = @{}
foreach ($line in Get-Content "$root\packaging\python-runtime.env") {
    if ($line -match '^\s*([A-Za-z0-9_]+)=(.*)$') { $pins[$Matches[1]] = $Matches[2].Trim() }
}
$triple = 'x86_64-pc-windows-msvc'
$pySha = $pins["PBS_SHA256_$($triple -replace '-', '_')"]
if (-not $pySha) { throw "python-runtime.env pins no Python for $triple" }
$pyName = "cpython-$($pins.PBS_PYTHON)+$($pins.PBS_RELEASE)-$triple-install_only_stripped.tar.gz"
$pyArchive = "$tools\$pyName"
if (-not (Test-Path $pyArchive)) {
    $url = "https://github.com/astral-sh/python-build-standalone/releases/download/$($pins.PBS_RELEASE)/" +
        ($pyName -replace '\+', '%2B')
    Write-Host "downloading $pyName"
    Invoke-WebRequest -Uri $url -OutFile "$pyArchive.part" -UseBasicParsing
    Move-Item -Force "$pyArchive.part" $pyArchive
}
$got = (Get-FileHash -Algorithm SHA256 $pyArchive).Hash.ToLowerInvariant()
if ($got -ne $pySha) {
    Remove-Item -Force $pyArchive
    throw "$pyName has SHA-256 $got, expected $pySha (python-runtime.env)"
}
$pyOut = "$tools\python-$($pins.PBS_PYTHON)-$($pins.PBS_RELEASE)-$triple"
$stamp = "$pyOut\.sha256"
if (-not ((Test-Path $stamp) -and ((Get-Content $stamp) -eq $pySha))) {
    Remove-Item -Recurse -Force $pyOut -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force $pyOut | Out-Null
    tar -xzf $pyArchive -C $pyOut   # bsdtar, part of Windows 10 and later
    if ($LASTEXITCODE) { throw "unpacking $pyName failed" }
    # No Tk GUI toolkit (tkinter, IDLE, turtle and Tcl/Tk); pip and the C
    # headers stay (Mark, 2026-10-31).
    foreach ($p in 'tcl', 'Lib\tkinter', 'Lib\idlelib', 'Lib\turtledemo', 'Lib\turtle.py',
                   'DLLs\_tkinter.pyd', 'DLLs\tcl*.dll', 'DLLs\tk*.dll') {
        Remove-Item -Recurse -Force "$pyOut\python\$p" -ErrorAction SilentlyContinue
    }
    Set-Content -Path $stamp -Value $pySha
}
$pyHome = "$pyOut\python"
$minor = ($pins.PBS_PYTHON -split '\.')[0..1] -join ''
$pyDll = "python$minor.dll"
if (-not (Test-Path "$pyHome\$pyDll")) { throw "$pyHome\$pyDll is missing" }

# The bundled FFmpeg (LSR_BUNDLE_FFMPEG=1): built from source by the same
# script as macOS and Linux, in MSYS2's bash with the MSVC compiler, so the
# DLLs carry only FFmpeg's own LGPL code and the import libraries are MSVC's.
$bundleFfmpeg = $env:LSR_BUNDLE_FFMPEG -eq '1'
$ffmpegDlls = @('avformat-63.dll', 'avcodec-63.dll', 'avutil-61.dll', 'swscale-10.dll')
if ($bundleFfmpeg) {
    $msys = if ($env:LSR_MSYS2) { $env:LSR_MSYS2 } else { 'C:\msys64' }
    $bash = "$msys\usr\bin\bash.exe"
    if (-not (Test-Path $bash)) { throw "MSYS2 not found at $msys (set LSR_MSYS2)" }
    # The VS developer environment (cl.exe, link.exe, the Windows SDK), as
    # VsDevCmd.bat sets it, copied into this process.
    if (-not (Get-Command cl.exe -ErrorAction SilentlyContinue)) {
        $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
        $vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if (-not $vs) { throw "Visual Studio C++ build tools not found (vswhere)" }
        $vars = & cmd.exe /c "`"$vs\Common7\Tools\VsDevCmd.bat`" -arch=x64 -host_arch=x64 -no_logo && set"
        if ($LASTEXITCODE) { throw "VsDevCmd.bat failed" }
        foreach ($line in $vars) {
            if ($line -match '^([^=]+)=(.*)$') { Set-Item -Path "env:$($Matches[1])" -Value $Matches[2] }
        }
    }
    $clDir = Split-Path (Get-Command cl.exe).Source
    # MSYS2's bash with Windows' PATH after its own; MSVC's folder first, so
    # its link.exe wins over coreutils' link.
    $env:MSYSTEM = 'MSYS'
    $env:MSYS2_PATH_TYPE = 'inherit'
    $env:CHERE_INVOKING = '1'
    $script = 'export PATH="$(cygpath -u "$LSR_CL_DIR"):$PATH"; ' +
        'for t in make diff pkg-config nasm; do command -v $t > /dev/null || { echo "MSYS2 lacks $t: pacman -S --needed make diffutils pkgconf nasm" >&2; exit 1; }; done; ' +
        'p=$(packaging/ffmpeg/build-ffmpeg.sh windows target/ffmpeg) && cygpath -w "$p"'
    $env:LSR_CL_DIR = $clDir
    Push-Location $root
    $ffOut = & $bash -lc $script
    $ffStatus = $LASTEXITCODE
    Pop-Location
    if ($ffStatus) { throw "building FFmpeg failed" }
    $ffHome = ($ffOut | Select-Object -Last 1).Trim()
    foreach ($dll in $ffmpegDlls) {
        if (-not (Test-Path "$ffHome\bin\$dll")) { throw "$ffHome\bin\$dll is missing (FFmpeg's library versions changed? update `$ffmpegDlls)" }
    }
    $ffNotice = "$ffHome\share\lasair\FFmpeg-NOTICE.txt"
    $ffVersion = (Select-String -Path "$root\packaging\ffmpeg\ffmpeg.env" -Pattern '^FFMPEG_VERSION=(.*)$').Matches[0].Groups[1].Value
}
if ($FfmpegOnly) { return }

if (-not $SkipBuild) {
    # Link against the bundled runtime (python313.lib in its libs\ folder).
    $env:PYO3_PYTHON = "$pyHome\python.exe"
    if ($bundleFfmpeg) {
        $env:FFMPEG_DIR = $ffHome
        cargo build --release -p lsr-app -p lsr-cli -p lsr-plugin-ndi --features lsr-app/ffmpeg,lsr-cli/ffmpeg
    } else {
        cargo build --release -p lsr-app -p lsr-cli -p lsr-plugin-ndi
    }
    if ($LASTEXITCODE) { throw "cargo build failed" }
}
foreach ($exe in 'lasair-app.exe', 'lasair.exe', 'lsr_plugin_ndi.dll') {
    if (-not (Test-Path "$bin\$exe")) { throw "$bin\$exe is missing (build first)" }
}

# THIRD-PARTY-NOTICES.txt, as packaging/third-party-notices.sh writes it:
# the Rust crates for this target (cargo-about, as JSON), rendered by
# packaging\third-party-notices.py with the bundled Python, then the other
# components. Every command's failure stops the script.
$toolPins = @{}
foreach ($line in Get-Content "$root\packaging\tools.env") {
    if ($line -match '^\s*([A-Za-z0-9_]+)=(.*)$') { $toolPins[$Matches[1]] = $Matches[2].Trim() }
}
$aboutVersion = (& cargo about --version 2>$null) -replace '^cargo-about\s+', ''
if ($aboutVersion -ne $toolPins.CARGO_ABOUT_VERSION) {
    throw "cargo-about $($toolPins.CARGO_ABOUT_VERSION) is needed (found: $aboutVersion): cargo install cargo-about --locked --features cli --version $($toolPins.CARGO_ABOUT_VERSION)"
}
# cargo-about scans the whole workspace: the plugins that are not shipped
# (all but lsr-plugin-ndi, PRD A122) must have no dependencies, or the notices would list crates not shipped.
$metadata = cargo metadata --format-version 1 --no-deps
if ($LASTEXITCODE) { throw "cargo metadata failed" }
$plugins = ($metadata | ConvertFrom-Json).packages.name | Where-Object { $_ -like 'lsr-plugin-*' -and $_ -ne 'lsr-plugin-ndi' }
foreach ($p in $plugins) {
    $tree = cargo tree -p $p -e normal --target $triple --prefix none -f '{p}'
    if ($LASTEXITCODE) { throw "cargo tree -p $p failed" }
    if ($tree | Where-Object { $_ -notlike 'lsr-plugin-*' }) {
        throw "$p has dependencies; generate the notices per shipped package instead"
    }
}
$notices = "$dist\THIRD-PARTY-NOTICES.txt"
cargo about generate --workspace --locked --fail --target $triple -c about.toml --format json -o "$notices.json"
if ($LASTEXITCODE) { throw "cargo about failed (a crate's licence not in about.toml's accepted list?)" }
$sections = @('CPython (python-build-standalone runtime), PSF License', "$pyHome\LICENSE.txt")
if ($bundleFfmpeg) { $sections += @("FFmpeg $ffVersion (LGPL-2.1-or-later)", $ffNotice) }
& "$pyHome\python.exe" -I "$root\packaging\third-party-notices.py" "$notices.json" `
    "$root\packaging\notices-copyright.toml" $notices @sections
if ($LASTEXITCODE) { throw "writing THIRD-PARTY-NOTICES.txt failed (see the message above)" }
Remove-Item -Force "$notices.json"

function Find-SignTool {
    $cmd = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $kits = "${env:ProgramFiles(x86)}\Windows Kits\10\bin"
    $found = Get-ChildItem $kits -Recurse -Filter signtool.exe -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -match '\\x64\\' } | Sort-Object FullName -Descending |
        Select-Object -First 1
    if (-not $found) { throw "signtool.exe not found (install the Windows SDK)" }
    return $found.FullName
}

$signing = $env:LSR_WIN_SIGN_THUMBPRINT -or $env:LSR_WIN_SIGN_PFX
function Sign([string]$file) {
    if (-not $signing) { return }
    $tool = Find-SignTool
    $ts = if ($env:LSR_WIN_TIMESTAMP_URL) { $env:LSR_WIN_TIMESTAMP_URL } else { 'http://timestamp.digicert.com' }
    $signArgs = @('sign', '/fd', 'SHA256', '/td', 'SHA256', '/tr', $ts, '/d', 'Lasair')
    if ($env:LSR_WIN_SIGN_THUMBPRINT) {
        $signArgs += @('/sha1', $env:LSR_WIN_SIGN_THUMBPRINT)
    } else {
        $signArgs += @('/f', $env:LSR_WIN_SIGN_PFX)
        if ($env:LSR_WIN_SIGN_PFX_PASSWORD) { $signArgs += @('/p', $env:LSR_WIN_SIGN_PFX_PASSWORD) }
    }
    & $tool @signArgs $file
    if ($LASTEXITCODE) { throw "signing $file failed" }
}

if (-not (Get-Command wix -ErrorAction SilentlyContinue)) {
    throw "WiX v5 not found: dotnet tool install --global wix --version 5.0.2"
}
# The bundle's extensions, in WiX's per-user cache (adding one already there
# does nothing).
foreach ($ext in 'WixToolset.BootstrapperApplications.wixext', 'WixToolset.Util.wixext') {
    wix extension add -g "$ext/5.0.2"
    if ($LASTEXITCODE) { throw "wix extension add $ext failed" }
}
wix extension list -g

# The Visual C++ runtime the bundle installs. Microsoft's permalink always
# serves the latest 14.x build, so it is checked by its Authenticode
# signature (and by LSR_VCREDIST_SHA256 when that pins one).
$vcRedist = if ($env:LSR_VCREDIST) { $env:LSR_VCREDIST } else { "$tools\vc_redist.x64.exe" }
if (-not (Test-Path $vcRedist)) {
    Write-Host "downloading vc_redist.x64.exe"
    Invoke-WebRequest -Uri 'https://aka.ms/vs/17/release/vc_redist.x64.exe' -OutFile $vcRedist -UseBasicParsing
}
$vcSig = Get-AuthenticodeSignature $vcRedist
if ($vcSig.Status -ne 'Valid' -or $vcSig.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') {
    throw "$vcRedist is not validly signed by Microsoft ($($vcSig.Status): $($vcSig.SignerCertificate.Subject))"
}
if ($env:LSR_VCREDIST_SHA256) {
    $vcHash = (Get-FileHash -Algorithm SHA256 $vcRedist).Hash
    if ($vcHash -ne $env:LSR_VCREDIST_SHA256.ToUpperInvariant()) {
        throw "$vcRedist has SHA-256 $vcHash, expected $env:LSR_VCREDIST_SHA256"
    }
}
# 14.44.35211.0 -> 35211, the Bld value its installer writes to the registry.
$vcVersion = (Get-Item $vcRedist).VersionInfo.FileVersion
$vcBld = [int]($vcVersion -split '\.')[2]
Write-Host "VC++ runtime $vcVersion (Bld $vcBld)"

# Sign copies, so the target folder keeps cargo's own files.
$stage = "$dist\stage-windows"
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null
# lsr_plugin_ndi.dll opens the NDI runtime the user installs (docs/ndi.md).
Copy-Item "$bin\lasair-app.exe", "$bin\lasair.exe", "$bin\lsr_plugin_ndi.dll" $stage
if ($signing) {
    Sign "$stage\lasair-app.exe"
    Sign "$stage\lasair.exe"
    Sign "$stage\lsr_plugin_ndi.dll"
} else {
    Write-Host "no LSR_WIN_SIGN_THUMBPRINT or LSR_WIN_SIGN_PFX: unsigned (SmartScreen will warn)"
}
# FFmpeg's DLLs, installed beside the executables (which load them at
# start-up); signed like them. Every FFmpeg DLL an executable imports must be
# one of these.
$wixFfmpeg = @()
if ($bundleFfmpeg) {
    $ffStage = "$stage\ffmpeg"
    New-Item -ItemType Directory -Force $ffStage | Out-Null
    foreach ($dll in $ffmpegDlls) {
        Copy-Item "$ffHome\bin\$dll" $ffStage
        Sign "$ffStage\$dll"
    }
    # dumpbin comes with the VS environment imported above.
    $dumpbin = Get-Command dumpbin.exe -ErrorAction SilentlyContinue
    if (-not $dumpbin) { throw "dumpbin.exe not found (the Visual Studio C++ tools); it checks the FFmpeg imports" }
    foreach ($exe in 'lasair-app.exe', 'lasair.exe') {
        $deps = & $dumpbin.Source /nologo /dependents "$stage\$exe"
        if ($LASTEXITCODE) { throw "dumpbin /dependents $exe failed" }
        $imports = $deps | ForEach-Object { $_.Trim() } | Where-Object { $_ -match '^(av|sw|postproc)[a-z]*-\d+\.dll$' }
        if (-not $imports) { throw "$exe does not import FFmpeg (built without the ffmpeg feature?)" }
        foreach ($i in $imports) {
            if ($ffmpegDlls -notcontains $i) { throw "$exe imports $i, which is not a bundled FFmpeg DLL" }
        }
    }
    $wixFfmpeg = @('-d', "FfmpegDir=$ffStage")
}
# The examples without their caches.
Copy-Item -Recurse "$root\examples" "$stage\examples"
Get-ChildItem "$stage\examples" -Recurse -Directory -Force -Filter .cache |
    Remove-Item -Recurse -Force
# The AI Host (as packaging/stage-ai-host.sh): source, lock and the extras'
# hash-pinned requirements, precompiled, so the installed app starts its
# local host with no setup. Extras the user installs go to
# %LOCALAPPDATA%\Lasair\ai-host; no packages or weights are shipped.
$aiHost = "$stage\ai-host"
New-Item -ItemType Directory -Force "$aiHost\src" | Out-Null
Copy-Item "$root\ai-host\pyproject.toml", "$root\ai-host\uv.lock", "$root\ai-host\README.md" $aiHost
Copy-Item -Recurse "$root\ai-host\src\lsr_ai_host" "$aiHost\src\lsr_ai_host"
Copy-Item -Recurse "$root\ai-host\requirements" "$aiHost\requirements"
Get-ChildItem $aiHost -Recurse -Directory -Force -Filter __pycache__ | Remove-Item -Recurse -Force
Get-ChildItem $aiHost -Recurse -File -Filter *.pyc | Remove-Item -Force
& "$pyHome\python.exe" -I -B -m compileall -f -q --invalidation-mode unchecked-hash "$aiHost\src" | Out-Null
if ($LASTEXITCODE) { throw "precompiling the AI Host failed" }
if (Get-ChildItem $aiHost -Recurse -File -Include *.pyd, *.dll, *.exe, *.safetensors, *.onnx, *.bin, *.ckpt, *.pt) {
    throw "$aiHost holds binaries or weights"
}

$msi = "$dist\Lasair-$version-windows-x64.msi"
wix build packaging\windows\lasair.wxs -arch x64 -ext WixToolset.Util.wixext `
    -d "Version=$msiVersion" -d "BinDir=$stage" -d "Root=$root" -d "ExamplesDir=$stage\examples" `
    -d "PythonDir=$pyHome" -d "PythonDll=$pyDll" -d "AiHostDir=$aiHost" -d "Notices=$notices" @wixFfmpeg -o $msi
if ($LASTEXITCODE) { throw "wix build failed" }
Sign $msi

$setup = "$dist\Lasair-$version-windows-x64-setup.exe"
wix build packaging\windows\bundle.wxs -arch x64 `
    -ext WixToolset.BootstrapperApplications.wixext -ext WixToolset.Util.wixext `
    -d "Version=$msiVersion" -d "Msi=$msi" -d "Root=$root" -d "VcRedist=$vcRedist" -d "VcRedistBld=$vcBld" -o $setup
if ($LASTEXITCODE) { throw "wix build (bundle) failed" }
if ($signing) {
    # A bundle is signed twice: its engine (detached and put back), then the whole.
    $engine = "$stage\engine.exe"
    wix burn detach $setup -engine $engine
    if ($LASTEXITCODE) { throw "wix burn detach failed" }
    Sign $engine
    wix burn reattach $setup -engine $engine -o $setup
    if ($LASTEXITCODE) { throw "wix burn reattach failed" }
    Sign $setup
}
Remove-Item -Recurse -Force $stage
Remove-Item -Force $notices
foreach ($f in $msi, $setup) { (Get-FileHash -Algorithm SHA256 $f).Hash + "  " + $f }
