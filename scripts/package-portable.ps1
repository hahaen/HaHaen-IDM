$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root "src-tauri\target\release\HaHaen-IDM.exe"
$portable = Join-Path $root "portable"
$zip = Join-Path $root "HaHaen-IDM-portable.zip"

if (-not (Test-Path -LiteralPath $exe)) {
  throw "Executable not found: $exe. Run pnpm tauri build first."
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
