# RustPad build script
# Installs Rust and the MSVC build tools if missing, builds a release exe,
# copies it to .\dist and optionally creates a desktop shortcut.
#
# Usage:  .\build.ps1            (or double-click build.bat)
#         .\build.ps1 -Run       build, then launch RustPad
#         .\build.ps1 -Clean     wipe previous build output first

param(
    [switch]$Run,
    [switch]$Clean
)

$ErrorActionPreference = 'Stop'
Set-Location -Path $PSScriptRoot

function Step($msg) { Write-Host "`n==> $msg" -ForegroundColor Cyan }
function Fail($msg) { Write-Host "`nERROR: $msg" -ForegroundColor Red; exit 1 }
function Has($cmd)  { [bool](Get-Command $cmd -ErrorAction SilentlyContinue) }

function Refresh-Path {
    $machine = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    $user    = [Environment]::GetEnvironmentVariable('Path', 'User')
    $env:Path = "$machine;$user;$env:USERPROFILE\.cargo\bin"
}

# ---------------------------------------------------------------- MSVC build tools
Step 'Checking for Visual C++ build tools'
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$vcPath = $null
if (Test-Path $vswhere) {
    $vcPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
}
if (-not $vcPath) {
    if (-not (Has 'winget')) {
        Fail "Visual C++ build tools are missing and winget is not available.`nInstall 'Build Tools for Visual Studio' with the 'Desktop development with C++' workload from:`nhttps://visualstudio.microsoft.com/visual-cpp-build-tools/`nthen run this script again."
    }
    Write-Host 'Installing Visual Studio Build Tools (C++). This is a large download and may take a while.'
    Write-Host 'Accept the administrator prompt when it appears.'
    winget install --id Microsoft.VisualStudio.2022.BuildTools -e `
        --accept-source-agreements --accept-package-agreements `
        --override '--quiet --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended'
    if ($LASTEXITCODE -ne 0) { Fail 'Build Tools installation failed.' }
} else {
    Write-Host "Found: $vcPath"
}

# ---------------------------------------------------------------- Rust
Step 'Checking for Rust'
Refresh-Path
if (-not (Has 'cargo')) {
    if (Has 'winget') {
        Write-Host 'Installing rustup with winget...'
        winget install --id Rustlang.Rustup -e --accept-source-agreements --accept-package-agreements
    } else {
        Write-Host 'Downloading rustup-init.exe...'
        $init = Join-Path $env:TEMP 'rustup-init.exe'
        Invoke-WebRequest -Uri 'https://win.rustup.rs/x86_64' -OutFile $init -UseBasicParsing
        & $init -y --default-toolchain stable --default-host x86_64-pc-windows-msvc
    }
    Refresh-Path
    if (-not (Has 'cargo')) { Fail 'Rust was installed but cargo is not on PATH. Open a new terminal and run this script again.' }
}

if (Has 'rustup') {
    $toolchains = (& rustup toolchain list) -join "`n"
    if ($toolchains -notmatch 'stable') {
        Write-Host 'Installing stable toolchain...'
        & rustup default stable-x86_64-pc-windows-msvc
    } else {
        & rustup update stable --no-self-update | Out-Null
    }
}
Write-Host (& cargo --version)

# ---------------------------------------------------------------- build
if ($Clean) {
    Step 'Cleaning previous build'
    & cargo clean
}

Step 'Building RustPad (release). First build downloads and compiles dependencies, give it a few minutes.'
& cargo build --release
if ($LASTEXITCODE -ne 0) { Fail 'cargo build failed. See the errors above.' }

# ---------------------------------------------------------------- output
Step 'Copying to .\dist'
$dist = Join-Path $PSScriptRoot 'dist'
New-Item -ItemType Directory -Force -Path $dist | Out-Null
$exe = Join-Path $dist 'RustPad.exe'
Copy-Item -Force (Join-Path $PSScriptRoot 'target\release\rustpad.exe') $exe
$size = [math]::Round((Get-Item $exe).Length / 1MB, 1)
Write-Host "Built: $exe ($size MB)" -ForegroundColor Green

$answer = Read-Host "`nCreate a desktop shortcut? (y/N)"
if ($answer -match '^[yY]') {
    $lnk = Join-Path ([Environment]::GetFolderPath('Desktop')) 'RustPad.lnk'
    $shell = New-Object -ComObject WScript.Shell
    $sc = $shell.CreateShortcut($lnk)
    $sc.TargetPath = $exe
    $sc.WorkingDirectory = $dist
    $sc.Save()
    Write-Host "Shortcut created: $lnk"
}

if ($Run) {
    Start-Process $exe
}

Write-Host "`nDone." -ForegroundColor Green
