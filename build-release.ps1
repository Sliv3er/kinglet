# Builds dist\Kinglet.exe. The C runtime goes into the exe, so it runs on any Windows 10 or 11
# without installing anything. A folder of its own keeps the development build untouched.
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot
$env:Path += ";$env:USERPROFILE\.cargo\bin"
# Panic messages hold source paths. Without the two remaps the exe would carry the name of
# whoever built it.
$env:CARGO_ENCODED_RUSTFLAGS = @(
    "-Ctarget-feature=+crt-static"
    "--remap-path-prefix=$env:USERPROFILE\.cargo=cargo"
    "--remap-path-prefix=$PSScriptRoot=kinglet"
) -join [char]0x1f
cargo build --release --locked --target-dir target\release-build
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release-build\release\kinglet.exe dist\Kinglet.exe -Force
