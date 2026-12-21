# Build Chat for Windows and install it for the current user, with a Start
# menu shortcut. Run from anywhere: .\scripts\install-windows.ps1
#
#   -Restart   Quit the installed Chat and start the new build. Leave it off
#              when running this from inside Chat: it would close the window
#              doing the install. Without it, a running Chat keeps going and
#              the update takes effect the next time Chat starts.
#   -SkipBuild Install target\release\chat.exe as it is.
#
# Needs: Rust (rustup, MSVC toolchain), Git, and Visual Studio Build Tools with
# "Desktop development with C++" (the C compiler and the Windows SDK, whose
# fxc.exe compiles GPUI's shaders); on ARM64 also clang (LLVM). Agents also need Node.js for npx.
# CHAT_INSTALL_DIR overrides where it goes (default %LOCALAPPDATA%\Programs\Chat).
param(
    [switch]$Restart,
    [switch]$SkipBuild
)
$ErrorActionPreference = "Stop"
Set-Location (Split-Path -Parent $PSScriptRoot)

function Need($command, $hint) {
    if (-not (Get-Command $command -ErrorAction SilentlyContinue)) {
        Write-Error "$command isn't on PATH. $hint"
    }
}

if (-not $SkipBuild) {
    Need cargo "Install Rust from https://rustup.rs (the default MSVC toolchain)."
    Need git "Install Git from https://git-scm.com/download/win."
    $arm = $env:PROCESSOR_ARCHITECTURE -eq "ARM64"
    $tools = if ($arm) { "Microsoft.VisualStudio.Component.VC.Tools.ARM64" } else { "Microsoft.VisualStudio.Component.VC.Tools.x86.x64" }
    $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
    if (-not (Test-Path $vswhere)) {
        Write-Error "Visual Studio Build Tools isn't installed. Install it from https://visualstudio.microsoft.com/visual-cpp-build-tools/ with ""Desktop development with C++""."
    }
    if (-not (& $vswhere -latest -products * -requires $tools -property installationPath)) {
        $which = if ($arm) { "C++ ARM64 build tools" } else { "C++ x64/x86 build tools" }
        Write-Error "Visual Studio Build Tools has no $which. Add the ""Desktop development with C++"" workload (with the $which) in the Visual Studio Installer."
    }
    # ring, which the TLS stack uses, builds its ARM64 assembly with clang.
    if ($arm -and -not (Get-Command clang -ErrorAction SilentlyContinue)) {
        $llvm = Join-Path $env:ProgramFiles "LLVM\bin"
        if (Test-Path (Join-Path $llvm "clang.exe")) {
            $env:PATH = "$llvm;$env:PATH"
        } else {
            Write-Error "On ARM64, building needs clang. Install LLVM (winget install LLVM.LLVM) or add ""C++ Clang tools"" in the Visual Studio Installer."
        }
    }
    Write-Host "Building Chat (release)..."
    cargo build --release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
if (-not (Get-Command npx -ErrorAction SilentlyContinue)) {
    Write-Warning "npx isn't on PATH: Chat starts agents with it. Install Node.js from https://nodejs.org."
}

$built = Resolve-Path "target\release\chat.exe"
$dir = if ($env:CHAT_INSTALL_DIR) { $env:CHAT_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Programs\Chat" }
$exe = Join-Path $dir "chat.exe"
New-Item -ItemType Directory -Force -Path $dir | Out-Null

# This install's Chat, including an earlier build set aside while it ran.
$running = @(Get-Process chat, chat.old-* -ErrorAction SilentlyContinue | Where-Object { $_.Path -and (Split-Path $_.Path) -eq $dir })
if ($Restart -and $running) {
    Write-Host "Quitting Chat..."
    # Asked to close first, so it stops its agents and servers on the way out;
    # forced only if it doesn't.
    $running | ForEach-Object { [void]$_.CloseMainWindow() }
    $running | Wait-Process -Timeout 15 -ErrorAction SilentlyContinue
    $running | Where-Object { -not $_.HasExited } | Stop-Process -Force
    $running = @()
}

# Earlier builds set aside while they were running: gone once nothing uses them.
Get-ChildItem $dir -Filter "chat.old-*.exe" -ErrorAction SilentlyContinue | ForEach-Object {
    try { Remove-Item $_.FullName -Force -ErrorAction Stop } catch {}
}
# A running exe can't be overwritten but can be renamed: set it aside, so a
# Chat that's open keeps running and the next start gets the new build.
if (Test-Path $exe) {
    Rename-Item $exe "chat.old-$(Get-Date -Format yyyyMMdd-HHmmss).exe"
}
Copy-Item -Force $built $exe

$shortcut = Join-Path ([Environment]::GetFolderPath("Programs")) "Chat.lnk"
$link = (New-Object -ComObject WScript.Shell).CreateShortcut($shortcut)
$link.TargetPath = $exe
$link.WorkingDirectory = $env:USERPROFILE
$link.IconLocation = "$exe,0"
$link.Save()
# Explorer caches icons by path; have it pick up the new one.
ie4uinit.exe -show 2>$null

Write-Host "Installed to $dir."
if ($running) {
    Write-Host "Chat is open: quit it and start it again from the Start menu to use the new build."
} elseif ($Restart) {
    Start-Process $exe -WorkingDirectory $env:USERPROFILE
    Write-Host "Started Chat."
} else {
    Write-Host "Start it from the Start menu: Chat."
}
