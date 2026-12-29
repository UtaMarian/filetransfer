# Builds the release program and dist\FileTransfer-<version>-x64.msi. Needs Rust and WiX 5.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$version = [regex]::Match((Get-Content "$root\Cargo.toml" -Raw), '(?m)^version = "([\d.]+)"').Groups[1].Value
New-Item -ItemType Directory -Force "$root\dist" | Out-Null
Push-Location $root
try {
    cargo build --release -p filetransfer
    if ($LASTEXITCODE) { throw 'cargo build failed' }
    Set-Location $PSScriptRoot
    foreach ($ext in 'UI', 'Firewall') {
        wix extension add "WixToolset.$ext.wixext/5.0.2"
        if ($LASTEXITCODE) { throw "could not get the WiX $ext extension" }
    }
    $msi = "$root\dist\FileTransfer-$version-x64.msi"
    wix build FileTransfer.wxs -arch x64 -pdbtype none -d "Version=$version" -d "BinDir=$root\target\release" `
        -ext WixToolset.UI.wixext -ext WixToolset.Firewall.wixext -o $msi
    if ($LASTEXITCODE) { throw 'wix build failed' }
    Get-Item $msi | Select-Object FullName, Length
} finally { Pop-Location }
