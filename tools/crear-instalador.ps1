# Crea el asistente de instalación: dist\DisCol-Instalador.exe y el mismo en .zip.
# Antes: powershell -File tools\build-video-helper.ps1 (compila la app y el auxiliar).
# Necesita Inno Setup 6: winget install JRSoftware.InnoSetup
# Uso:   powershell -ExecutionPolicy Bypass -File tools\crear-instalador.ps1
$ErrorActionPreference = "Stop"
$raiz = Split-Path -Parent $PSScriptRoot
$origen = Join-Path $raiz "target\release"

# La app solo lanza el auxiliar cuya huella lleva dentro: no se mezclan versiones.
$huella = (Get-FileHash -Algorithm SHA256 (Join-Path $origen "dl-video-helper.exe")).Hash
if ($huella -ne (Get-Content (Join-Path $origen "dl-video-helper.sha256")).Trim()) {
    throw "El auxiliar no corresponde a la app. Ejecuta antes tools\build-video-helper.ps1."
}

$iscc = @("$env:LOCALAPPDATA\Programs", ${env:ProgramFiles(x86)}, $env:ProgramFiles) |
    ForEach-Object { Join-Path $_ "Inno Setup 6\ISCC.exe" } | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw "Falta Inno Setup 6: winget install JRSoftware.InnoSetup" }

$version = (Select-String -Path (Join-Path $raiz "crates\app\Cargo.toml") -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
& $iscc /Qp "/DVersion=$version" (Join-Path $PSScriptRoot "instalador.iss")
if ($LASTEXITCODE -ne 0) { throw "No se pudo crear el instalador." }
$salida = Get-Item (Join-Path $raiz "dist\DisCol-Instalador.exe")
"{0}: {1:n1} MB" -f $salida.FullName, ($salida.Length / 1MB)
$zip = Join-Path $raiz "dist\DisCol-Instalador.zip"
Compress-Archive -LiteralPath $salida.FullName -DestinationPath $zip -Force
$zip
