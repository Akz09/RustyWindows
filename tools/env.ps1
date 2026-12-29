# Dot-source this to build Ferro with only a rustup "gnu" toolchain (no Visual Studio, no MinGW).
$env:Path = (Join-Path $env:USERPROFILE '.cargo\bin') + ";$env:Path"
# A short build folder: Windows' 260-character path limit is easy to hit otherwise.
if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'ferro-build' }