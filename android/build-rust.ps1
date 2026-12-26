<#
.SYNOPSIS
Compila las librerias Rust `core-ffi` para Android (`arm64-v8a`, `armeabi-v7a`, `x86_64`) con `cargo-ndk`
y genera los bindings Kotlin de UniFFI en `android/app/src/main/java`.
#>
[CmdletBinding()]
param(
    [switch]$BindgenOnly
)

$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Push-Location $RepoRoot

try {
    if (-not $BindgenOnly) {
        if (-not (Get-Command cargo-ndk -ErrorAction SilentlyContinue)) {
            Write-Error "cargo-ndk no esta instalado. Ejecuta: cargo install cargo-ndk --version 4.1.2 --locked"
            exit 1
        }

        if (-not $env:ANDROID_NDK_HOME -or -not (Test-Path $env:ANDROID_NDK_HOME)) {
            $sdkRoot = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { Join-Path $env:LOCALAPPDATA "Android\Sdk" }
            $ndkParent = Join-Path $sdkRoot "ndk"
            if (Test-Path $ndkParent) {
                $latestNdk = Get-ChildItem $ndkParent -Directory | Sort-Object { [version]($_.Name -replace "[^0-9.].*$", "") } -Descending | Select-Object -First 1
                if ($latestNdk) {
                    $env:ANDROID_NDK_HOME = $latestNdk.FullName
                    Write-Host "ANDROID_NDK_HOME detectado automaticamente: $env:ANDROID_NDK_HOME"
                }
            }
        }

        if (-not $env:ANDROID_NDK_HOME -or -not (Test-Path $env:ANDROID_NDK_HOME)) {
            Write-Error @"
ANDROID_NDK_HOME no esta configurado ni se encontro NDK en %LOCALAPPDATA%\Android\Sdk\ndk.
Instala Android NDK (r27+ o r28+) desde Android Studio SDK Manager (SDK Tools -> NDK Side by side) y configura:
  [Environment]::SetEnvironmentVariable("ANDROID_NDK_HOME", "`$env:LOCALAPPDATA\Android\Sdk\ndk\<version>", "User")
"@
            exit 1
        }

        Write-Host "==> Compilando libcore_ffi.so para arm64-v8a, armeabi-v7a y x86_64 (alineacion ELF 16 KB)..."
        $env:CARGO_PROFILE_RELEASE_STRIP = "symbols"
        & cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 -o android/app/src/main/jniLibs build --release --locked -p core-ffi
        # Solo para Android: la biblioteca de abajo necesita sus simbolos
        Remove-Item Env:CARGO_PROFILE_RELEASE_STRIP
        if ($LASTEXITCODE -ne 0) {
            exit $LASTEXITCODE
        }

        # Quitar cualquier otra .so que deje cargo-ndk
        $jniLibsDir = Join-Path $RepoRoot "android\app\src\main\jniLibs"
        if (Test-Path $jniLibsDir) {
            Get-ChildItem -Path $jniLibsDir -Recurse -Filter "*.so" | Where-Object { $_.Name -ne "libcore_ffi.so" } | ForEach-Object {
                Remove-Item -Force $_.FullName
            }
        }
    }

    Write-Host "==> Compilando core_ffi.dll en host Windows para extraccion de metadatos UniFFI..."
    & cargo build -p core-ffi --release --locked
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }

    $hostDll = Join-Path $RepoRoot "target\release\core_ffi.dll"
    if (-not (Test-Path $hostDll)) {
        Write-Error "No se encontro $hostDll tras cargo build --release"
        exit 1
    }

    Write-Host "==> Generando bindings Kotlin con uniffi-bindgen..."
    & cargo run -p core-ffi --features bindgen --bin uniffi-bindgen --locked -- generate `
        --library target/release/core_ffi.dll `
        --language kotlin `
        --out-dir android/app/src/main/java
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }

    Write-Host "==> Listo: bindings Kotlin generados en android/app/src/main/java/uniffi/core_ffi/core_ffi.kt"
}
finally {
    Remove-Item Env:CARGO_PROFILE_RELEASE_STRIP -ErrorAction SilentlyContinue
    Pop-Location
}
