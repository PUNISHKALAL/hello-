$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot -Parent)
$log = Join-Path (Get-Location) 'install-log.txt'
Set-Content $log "Tweenline setup $(Get-Date)"

function Note($text) { Write-Host $text; Add-Content $log $text }
# Shows a command's output and also keeps it in the log file.
function Run([scriptblock]$command) {
    $ErrorActionPreference = 'Continue'
    & $command 2>&1 | ForEach-Object { Note "$_" }
}
# Whatever goes wrong, say why and keep the window open.
trap {
    Note ''
    Note "SETUP FAILED: $_"
    Note "Details were saved to $log"
    Read-Host 'Press Enter to close'
    exit 1
}

function Refresh-Path {
    $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' +
                [Environment]::GetEnvironmentVariable('Path', 'User') + ';' +
                (Join-Path $env:USERPROFILE '.cargo\bin')
}
function Has($name) { [bool](Get-Command $name -ErrorAction SilentlyContinue) }
function Get-Tool($command, $id, $label) {
    if (Has $command) { return }
    if (-not (Has winget)) { throw "$label is missing and winget is not available. Install $label yourself, then run this again." }
    $answer = Read-Host "$label is needed and not installed. Download and install it now? (y/n)"
    if ($answer -ne 'y') { throw "Setup stopped: $label is required." }
    winget install --exact --id $id
    Refresh-Path
    if (-not (Has $command)) { throw "$label was installed. Restart the PC, then run install.bat again." }
}

Refresh-Path
Note 'Checking Rust and FFmpeg...'
Get-Tool 'rustup' 'Rustlang.Rustup' 'Rust (to build the app)'
Get-Tool 'ffmpeg' 'Gyan.FFmpeg' 'FFmpeg (to export video)'

# The GNU toolchain brings its own linker, so Visual Studio is not needed.
$toolchain = 'stable-x86_64-pc-windows-gnu'
Note 'Setting up Rust...'
Run { rustup toolchain install $toolchain --profile minimal --force-non-host }
if ($LASTEXITCODE -ne 0) { throw 'Could not set up Rust. See the messages above.' }

Get-Process tweenline -ErrorAction SilentlyContinue | Stop-Process -Force
Note 'Building Tweenline...'
Run { rustup run $toolchain cargo build --release }
if ($LASTEXITCODE -ne 0) { throw 'The build failed. See the messages above.' }

$dir = Join-Path $env:LOCALAPPDATA 'Programs\Tweenline'
New-Item -ItemType Directory -Force $dir | Out-Null
Copy-Item 'target\release\tweenline.exe', 'tweenline.ico' $dir -Force
$shell = New-Object -ComObject WScript.Shell
foreach ($folder in [Environment]::GetFolderPath('Desktop'), [Environment]::GetFolderPath('Programs')) {
    $link = $shell.CreateShortcut((Join-Path $folder 'Tweenline.lnk'))
    $link.TargetPath = Join-Path $dir 'tweenline.exe'
    $link.IconLocation = Join-Path $dir 'tweenline.ico'
    $link.WorkingDirectory = $dir
    $link.Save()
}
Write-Host ''
Note 'Done. Tweenline is on your desktop and in the Start menu.'
Start-Process (Join-Path $dir 'tweenline.exe')
Read-Host 'Press Enter to close'
exit 0
