<#
.SYNOPSIS
    Build locale di UniNote per Windows x64 (MSVC) con GTK4/Libadwaita da gvsbuild.

.DESCRIPTION
    - Scarica (se assente) il bundle GTK4 gvsbuild e lo estrae in -GtkRoot.
    - Configura PATH/PKG_CONFIG_PATH/LIB/INCLUDE per la build MSVC.
    - Compila `uninote-app` in release.
    - Con -WithPdfium scarica pdfium.dll e la copia accanto all'eseguibile.

    Prerequisiti: Visual Studio Build Tools (C++), Rust MSVC, pkg-config
    (es. `choco install pkgconfiglite`).

.EXAMPLE
    .\scripts\windows\build.ps1 -WithPdfium

.NOTES
    Il backend PDF su Windows è Pdfium: senza pdfium.dll l'app si avvia ma
    import/export PDF restituiscono errore finché la DLL non è disponibile.
#>
param(
    [string]$GvsbuildVersion = "2026.10.0",
    [string]$GvsbuildSha256 = "8005b860447e73b10c7f508b1f348e2b6390e01dd61fd5c617b8190a046022fe",
    [string]$GtkRoot = "C:\gtk4",
    [switch]$WithPdfium,
    [string]$PdfiumVersion = "chromium/8206",
    [string]$PdfiumSha256 = "6b24b1d1247e2471ef90042546ec8500bffc3d6948b03c367bc148e87dd45489",
    [switch]$SkipDownload
)

$ErrorActionPreference = "Stop"

function Assert-Sha256 {
    param([string]$Path, [string]$Expected)
    $actual = (Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $Expected.ToLowerInvariant()) {
        throw "Checksum SHA-256 non valido per $Path: atteso $Expected, ottenuto $actual"
    }
}

function Find-GtkPrefix {
    param([string]$Root)
    $dll = Get-ChildItem -Path $Root -Recurse -Filter "gtk-4*.dll" -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if (-not $dll) {
        throw "gtk-4 non trovata sotto $Root: bundle gvsbuild non valido."
    }
    return $dll.Directory.Parent.FullName
}

if (-not $SkipDownload) {
    $expected = Join-Path $GtkRoot "bin"
    if (-not (Test-Path $expected)) {
        $zip = Join-Path $env:TEMP "GTK4_Gvsbuild_$($GvsbuildVersion)_x64.zip"
        $url = "https://github.com/wingtk/gvsbuild/releases/download/$GvsbuildVersion/GTK4_Gvsbuild_$($GvsbuildVersion)_x64.zip"
        Write-Host "Download GTK4 gvsbuild $GvsbuildVersion..."
        Invoke-WebRequest -Uri $url -OutFile $zip
        Assert-Sha256 -Path $zip -Expected $GvsbuildSha256
        New-Item -ItemType Directory -Force -Path $GtkRoot | Out-Null
        Write-Host "Estrazione in $GtkRoot..."
        Expand-Archive -Path $zip -DestinationPath $GtkRoot -Force
    }
}

$gtk = Find-GtkPrefix -Root $GtkRoot
Write-Host "GTK prefix: $gtk"

$env:GTK_PREFIX = $gtk
$env:PATH = "$gtk\bin;$env:PATH"
$env:PKG_CONFIG_PATH = "$gtk\lib\pkgconfig;$gtk\share\pkgconfig"
$env:LIB = "$gtk\lib;$env:LIB"
$env:INCLUDE = "$gtk\include;$gtk\include\cairo;$gtk\include\glib-2.0;$gtk\include\gobject-introspection-1.0;$gtk\lib\glib-2.0\include;$env:INCLUDE"

if (-not (Get-Command pkg-config -ErrorAction SilentlyContinue)) {
    throw "pkg-config non trovato nel PATH. Installalo con: choco install pkgconfiglite"
}

Write-Host "Build uninote-app (release)..."
$exe = Join-Path (Get-Location) "target\release\uninote.exe"
# Rimuove un eventuale eseguibile stantio: un fallimento di cargo non deve
# lasciare passare una build vecchia.
if (Test-Path $exe) {
    Remove-Item -Force $exe
}
cargo build -p uninote-app --release --locked
if ($LASTEXITCODE -ne 0) {
    throw "cargo build è terminato con codice $LASTEXITCODE"
}
if (-not (Test-Path $exe)) {
    throw "Build terminata ma $exe non esiste."
}

if ($WithPdfium) {
    $pdfiumUrl = "https://github.com/bblanchon/pdfium-binaries/releases/download/$PdfiumVersion/pdfium-win-x64.tgz"
    $tgz = Join-Path $env:TEMP "pdfium-win-x64.tgz"
    $extract = Join-Path $env:TEMP "uninote-pdfium"
    Write-Host "Download Pdfium ($PdfiumVersion)..."
    Invoke-WebRequest -Uri $pdfiumUrl -OutFile $tgz
    Assert-Sha256 -Path $tgz -Expected $PdfiumSha256
    Remove-Item -Recurse -Force $extract -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force -Path $extract | Out-Null
    tar -xzf $tgz -C $extract
    if ($LASTEXITCODE -ne 0) {
        throw "Estrazione Pdfium fallita (exit code $LASTEXITCODE)"
    }
    $dll = Get-ChildItem -Path $extract -Recurse -Filter "pdfium.dll" | Select-Object -First 1
    if (-not $dll) { throw "pdfium.dll non trovata nell'archivio." }
    $license = Get-ChildItem -Path $extract -Recurse -Filter "LICENSE" -File | Select-Object -First 1
    if (-not $license) { throw "LICENSE di Pdfium non trovata nell'archivio." }
    Copy-Item $dll.FullName (Join-Path (Split-Path $exe) "pdfium.dll") -Force
    Copy-Item $license.FullName (Join-Path (Split-Path $exe) "pdfium-LICENSE.txt") -Force
    Write-Host "pdfium.dll e pdfium-LICENSE.txt copiate accanto a uninote.exe"
}

Write-Host ""
Write-Host "Build completata: $exe"
Write-Host "Esegui con: $exe --version"
