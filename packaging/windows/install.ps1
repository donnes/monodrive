# Installs Monodrive for this user, from the folder this script is in:
# monodrive.exe into %LOCALAPPDATA%\Programs\Monodrive and a Start menu
# shortcut. Nothing needs an administrator.
#
#   powershell -ExecutionPolicy Bypass -File install.ps1              installs, or replaces what's installed
#   powershell -ExecutionPolicy Bypass -File install.ps1 -Uninstall   removes what it installed
param([switch]$Uninstall)
$ErrorActionPreference = "Stop"
$folder = Join-Path $env:LOCALAPPDATA "Programs\Monodrive"
$exe = Join-Path $folder "monodrive.exe"
$shortcut = Join-Path ([Environment]::GetFolderPath("Programs")) "Monodrive.lnk"

if ($Uninstall) {
    Remove-Item -LiteralPath $shortcut -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $folder -Recurse -ErrorAction SilentlyContinue
    "Removed Monodrive. Its settings and index stay in $env:LOCALAPPDATA\Monodrive."
    return
}

New-Item -ItemType Directory -Force -Path $folder | Out-Null
# A running Monodrive can't be replaced, but it can step aside.
if (Test-Path -LiteralPath $exe) {
    $old = Join-Path $folder ".monodrive-old.exe"
    Remove-Item -LiteralPath $old -ErrorAction SilentlyContinue
    Move-Item -LiteralPath $exe -Destination $old
}
Copy-Item -LiteralPath (Join-Path $PSScriptRoot "monodrive.exe") -Destination $exe
$link = (New-Object -ComObject WScript.Shell).CreateShortcut($shortcut)
$link.TargetPath = $exe
$link.WorkingDirectory = $env:USERPROFILE
$link.Save()
"Installed Monodrive in $folder. Open it from the Start menu."
