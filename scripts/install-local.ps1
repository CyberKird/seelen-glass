# Installs a local build of the fork into a stable folder and runs it from there,
# so the logon task and shortcuts never point into target/ (which every rebuild touches).
#
#   powershell -ExecutionPolicy Bypass -File scripts\install-local.ps1 [-Profile fast]
#
# The first run from a new folder asks for UAC once: the service re-registers its
# logon task with the new path.

param(
    [string]$Profile = "fast",
    [string]$Destination = (Join-Path $env:LOCALAPPDATA "Programs\seelen-glass")
)

$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
$source = Join-Path $repo "target\$Profile"
if (-not (Test-Path (Join-Path $source "seelen-ui.exe"))) {
    throw "No build found in $source. Build first: cargo build --profile $Profile --features custom-protocol"
}

# stop only the instances that run from the build folder or the install folder
$folders = @($source, $Destination) | ForEach-Object { [IO.Path]::GetFullPath($_).TrimEnd('\') }
$running = Get-CimInstance Win32_Process -Filter "Name='seelen-ui.exe'" |
    Where-Object { $_.ExecutablePath -and ($folders -contains (Split-Path -Parent $_.ExecutablePath)) }
foreach ($process in $running) {
    $slu = Join-Path (Split-Path -Parent $process.ExecutablePath) "slu.exe"
    if (Test-Path $slu) { & $slu quit | Out-Null }
}
$deadline = (Get-Date).AddSeconds(15)
while ((Get-Date) -lt $deadline -and ($running | Where-Object { Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue })) {
    Start-Sleep -Milliseconds 300
}
foreach ($process in $running) { Stop-Process -Id $process.ProcessId -Force -ErrorAction SilentlyContinue }

New-Item -ItemType Directory -Force -Path $Destination | Out-Null
Get-ChildItem $Destination -Filter "*.old*" -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
foreach ($file in "seelen-ui.exe", "slu-service.exe", "slu.exe", "sluhk.dll", "SHA256SUMS", "SHA256SUMS.sig") {
    $target = Join-Path $Destination $file
    if (Test-Path $target) {
        try {
            Remove-Item $target -Force
        } catch {
            # in use (the service keeps running): a running file can still be renamed
            Rename-Item $target "$file.old$([DateTime]::Now.Ticks)" -Force
        }
    }
    Copy-Item (Join-Path $source $file) $target -Force
}
$static = Join-Path $Destination "static"
if (Test-Path $static) { Remove-Item $static -Recurse -Force }
Copy-Item (Join-Path $source "static") $static -Recurse -Force

# Start menu shortcut
$shortcut = Join-Path ([Environment]::GetFolderPath("Programs")) "Seelen Glass.lnk"
$shell = New-Object -ComObject WScript.Shell
$link = $shell.CreateShortcut($shortcut)
$link.TargetPath = Join-Path $Destination "seelen-ui.exe"
$link.WorkingDirectory = $Destination
$link.Save()

Start-Process (Join-Path $Destination "seelen-ui.exe") -WorkingDirectory $Destination
Write-Host "Installed to $Destination and started."
