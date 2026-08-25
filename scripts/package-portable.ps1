$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root "src-tauri\target\release\HaHaen-IDM.exe"
$portable = Join-Path $root "portable"
$zip = Join-Path $root "HaHaen-IDM-portable.zip"

$tauriCli = Join-Path $root "node_modules\.bin\tauri.cmd"
if (-not (Test-Path -LiteralPath $tauriCli)) {
  throw "Tauri CLI not found: $tauriCli. Run pnpm install first."
}

Push-Location $root
& $tauriCli build --no-bundle
$buildExitCode = $LASTEXITCODE
Pop-Location
if ($buildExitCode -ne 0) {
  throw "Tauri release build failed with exit code $buildExitCode."
}

if (-not (Test-Path -LiteralPath $exe)) {
  throw "Executable not found after Tauri build: $exe"
}

if (Test-Path -LiteralPath $portable) {
  Remove-Item -LiteralPath $portable -Recurse -Force
}
New-Item -ItemType Directory -Path $portable | Out-Null
Copy-Item -LiteralPath $exe -Destination (Join-Path $portable "HaHaen-IDM.exe")
Copy-Item -LiteralPath (Join-Path $root "HaHaen-IDM-icon-v2.png") -Destination (Join-Path $portable "HaHaen-IDM-icon-v2.png")
Copy-Item -LiteralPath (Join-Path $root "src-tauri\icons\icon.ico") -Destination (Join-Path $portable "icon.ico")
Copy-Item -LiteralPath (Join-Path $root "README.md") -Destination (Join-Path $portable "README.md")
New-Item -ItemType Directory -Path (Join-Path $portable "data\temp") | Out-Null

if (Test-Path -LiteralPath $zip) {
  Remove-Item -LiteralPath $zip -Force
}
Compress-Archive -Path (Join-Path $portable "*") -DestinationPath $zip
Write-Host "Portable package created: $zip"
