#Requires -Version 7
# Builds the Windows installer, `package/out/Thalvi-in-Blood_VERSION_x64-setup.exe`. See "Packages" in the README.
# Needs `blood`, Rust, LLVM 21 and makensis (NSIS 3) on PATH, or makensis given with -MakeNsis.
param([string]$MakeNsis = 'makensis')
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$blood = Split-Path $PSScriptRoot
$out = Join-Path $PSScriptRoot 'out'
$stage = Join-Path $out 'windows'
$icon = Join-Path (Split-Path $blood) 'crates/thalvi-app/icons/icon.ico'

$version = [regex]::Match((Get-Content -Raw "$blood/start.blood"), 'const VERSION: str = "([^"]+)"').Groups[1].Value
if ($version -notmatch '^(\d+)\.(\d+)\.(\d+)(?:-dev\.(\d+))?$') { throw "start.blood names no version such as 1.2.3 or 1.2.3-dev.4" }
$numbers = $Matches[1], $Matches[2], $Matches[3], ($Matches[4] ?? '0')

if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force "$stage/licenses" | Out-Null

function Build-Program([string]$Folder, [string]$Entry, [string]$File, [string]$Title) {
    Push-Location $Folder
    try { blood build $Entry --release -o "$stage/$File" } finally { Pop-Location }
    $resources = Join-Path $out "$File.res"
    Push-Location "$PSScriptRoot/win"
    try { llvm-rc /D "VERSION=`"$version`"" /D "COMMAS=$($numbers -join ',')" /D "FILE=`"$File`"" /D "TITLE=`"$Title`"" /FO $resources app.rc } finally { Pop-Location }
    & "$PSScriptRoot/win/resources.ps1" "$stage/$File" $resources
    Remove-Item $resources
}
Build-Program $blood 'thalvi.main' 'thalvi.exe' 'Thalvi in Blood'
Build-Program "$blood/settings" 'thalvi_settings.main' 'thalvi-settings.exe' 'Thalvi in Blood settings'

# TinyASR, which `thalvi` loads from beside itself. Cargo.lock pins its commit.
cargo build --release --locked --manifest-path "$blood/tinyasr/Cargo.toml" --target-dir "$out/tinyasr"
Copy-Item "$out/tinyasr/release/tinyasr.dll" $stage

# Not part of Windows. Microsoft lets programs ship it beside them.
$runtime = Get-ChildItem 'C:/Program Files*/Microsoft Visual Studio/*/*/VC/Redist/MSVC/*/x64/Microsoft.VC*.CRT/vcruntime140.dll' |
    Sort-Object { [version]$_.VersionInfo.FileVersionRaw } | Select-Object -Last 1
if (-not $runtime) { throw 'vcruntime140.dll is missing: install the Visual Studio C++ build tools' }
Copy-Item $runtime $stage

$toolchain = Split-Path (Split-Path (Get-Command blood).Source)
Copy-Item "$(Split-Path $blood)/LICENSE" "$stage/licenses/thalvi.txt"
Copy-Item "$blood/LICENSE-webrtc" "$stage/licenses/webrtc.txt"
Copy-Item "$blood/tinyasr/LICENSE" "$stage/licenses/tinyasr.txt"
Copy-Item "$toolchain/LICENSE" "$stage/licenses/blood.txt"
Copy-Item "$toolchain/THIRD-PARTY-NOTICES.md" "$stage/licenses/blood-third-party.md"

$installer = Join-Path $out "Thalvi-in-Blood_${version}_x64-setup.exe"
$size = [math]::Ceiling((Get-ChildItem -Recurse -File $stage | Measure-Object Length -Sum).Sum / 1KB)
& $MakeNsis -V2 -WX "-DSTAGE=$stage" "-DVERSION=$version" "-DCOMMAS=$($numbers -join '.')" "-DSIZE=$size" "-DICON=$icon" "-DOUT=$installer" "$PSScriptRoot/win/thalvi.nsi"
Get-Item $installer | ForEach-Object { "$($_.FullName): $($_.Length) bytes, $size KB installed" }
