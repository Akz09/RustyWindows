# Builds dist\ferro-setup.exe, one file that contains everything. Needs only rustup's "gnu" toolchain.
. "$PSScriptRoot\tools\env.ps1"
Push-Location $PSScriptRoot
try {
    cargo build --release -p ferro-shell -p ferro-files -p ferro-launch
    if ($LASTEXITCODE) { throw 'build failed' }
    # The setup embeds the three programs built above.
    $env:FERRO_BIN = "$env:CARGO_TARGET_DIR\release".Replace('\', '/')
    cargo build --release -p ferro-setup
    if ($LASTEXITCODE) { throw 'setup build failed' }
    New-Item -ItemType Directory -Force dist | Out-Null
    Copy-Item "$env:CARGO_TARGET_DIR\release\ferro-setup.exe" dist -Force
    Get-Item dist\ferro-setup.exe | Select-Object Name, Length, LastWriteTime
} finally { Pop-Location }