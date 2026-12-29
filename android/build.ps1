# Builds dist\FileTransfer-<version>.apk. -Tools is a folder with `sdk` (Android SDK and NDK) and `jdk`.
# With -Tools '' the installed ones are used, as set in ANDROID_HOME and JAVA_HOME.
param([string]$Tools = 'D:\Android', [string[]]$Abis = @('arm64-v8a', 'armeabi-v7a', 'x86_64'))
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
if ($Tools) {
    $env:JAVA_HOME = "$Tools\jdk"; $env:ANDROID_HOME = "$Tools\sdk"
    $env:ANDROID_USER_HOME = "$Tools\user"; $env:GRADLE_USER_HOME = "$Tools\gradle-home"
}
$ndk = "$env:ANDROID_HOME\ndk\28.2.13676358"
if (-not (Test-Path $ndk)) { throw "NDK not found: $ndk" }
$bin = $ndk + '\toolchains\llvm\prebuilt\windows-x86_64\bin'
$targets = @{ 'arm64-v8a' = 'aarch64-linux-android'; 'armeabi-v7a' = 'armv7-linux-androideabi'; 'x86_64' = 'x86_64-linux-android' }
$libs = "$PSScriptRoot\app\src\main\jniLibs"
Push-Location $root
try {
    $list = foreach ($abi in $Abis) {
        $t = $targets[$abi]; $u = $t.Replace('-', '_')
        $clang = "$bin\$($t.Replace('armv7-', 'armv7a-'))29-clang.cmd"
        Set-Item "env:CC_$u" $clang; Set-Item "env:AR_$u" "$bin\llvm-ar.exe"
        Set-Item "env:CARGO_TARGET_$($u.ToUpper())_LINKER" $clang
        '--target'; $t
    }
    cargo build --release -p ft-android @list
    if ($LASTEXITCODE) { throw 'cargo build failed' }
    if (Test-Path $libs) { Remove-Item -Recurse $libs }
    foreach ($abi in $Abis) {
        New-Item -ItemType Directory -Force "$libs\$abi" | Out-Null
        Copy-Item "target\$($targets[$abi])\release\libft_android.so" "$libs\$abi\"
    }
    $sign = "$PSScriptRoot\signing"
    if (-not (Test-Path "$sign\release.jks")) {
        if ($env:CI) { throw 'the signing key is missing' }
        # Every later version must be signed with this same key, or phones refuse the update.
        New-Item -ItemType Directory -Force $sign | Out-Null
        $b = New-Object byte[] 24; [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($b)
        $pw = -join ($b | ForEach-Object { $_.ToString('x2') })
        $env:FT_PW = $pw
        & "$env:JAVA_HOME\bin\keytool.exe" -genkeypair -keystore "$sign\release.jks" -alias filetransfer -keyalg RSA -keysize 4096 `
            -validity 20000 -dname 'CN=FileTransfer' -storepass:env FT_PW -keypass:env FT_PW
        if ($LASTEXITCODE) { throw 'could not create the signing key' }
        [IO.File]::WriteAllText("$sign\keystore.properties", "password=$pw`n")
    }
    & "$PSScriptRoot\gradlew.bat" -p $PSScriptRoot --console=plain -q :app:assembleRelease
    if ($LASTEXITCODE) { throw 'gradle build failed' }
    $version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "([\d.]+)"').Groups[1].Value
    New-Item -ItemType Directory -Force dist | Out-Null
    Copy-Item "$PSScriptRoot\app\build\outputs\apk\release\app-release.apk" "dist\FileTransfer-$version.apk"
    Get-Item "dist\FileTransfer-$version.apk" | Select-Object FullName, Length
} finally { Pop-Location }
