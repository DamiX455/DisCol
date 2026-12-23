# Instala DisCol para el usuario actual, sin permisos de administrador:
#   - copia target\release\app.exe como DisCol.exe, junto con dl-video-helper.exe,
#     lily-engine.exe y el icono, en %LOCALAPPDATA%\Programs\DisCol;
#   - crea el acceso directo «DisCol» en el menú Inicio (lo encuentra la
#     búsqueda de Windows) y otro en el escritorio.
# Antes: powershell -File tools\build-video-helper.ps1 (compila la app y el auxiliar).
# Uso:   powershell -ExecutionPolicy Bypass -File tools\instalar-discol.ps1
param([switch]$SinEscritorio)

$ErrorActionPreference = "Stop"
$raiz = Split-Path -Parent $PSScriptRoot
$origen = Join-Path $raiz "target\release"
$destino = Join-Path $env:LOCALAPPDATA "Programs\DisCol"

foreach ($f in @("app.exe", "dl-video-helper.exe", "lily-engine.exe")) {
    if (-not (Test-Path (Join-Path $origen $f))) {
        throw "Falta $f en $origen. Ejecuta antes tools\build-video-helper.ps1."
    }
}

# Una instancia abierta bloquea la copia: se cierra solo DisCol.
Get-Process -Name "DisCol", "lily-engine" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300

New-Item -ItemType Directory -Force $destino | Out-Null
Copy-Item (Join-Path $origen "app.exe") (Join-Path $destino "DisCol.exe") -Force
Copy-Item (Join-Path $origen "dl-video-helper.exe") (Join-Path $destino "dl-video-helper.exe") -Force
Copy-Item (Join-Path $origen "lily-engine.exe") (Join-Path $destino "lily-engine.exe") -Force
Copy-Item (Join-Path $PSScriptRoot "discol.ico") (Join-Path $destino "discol.ico") -Force

$shell = New-Object -ComObject WScript.Shell
function New-Acceso([string]$ruta) {
    $lnk = $shell.CreateShortcut($ruta)
    $lnk.TargetPath = Join-Path $destino "DisCol.exe"
    $lnk.WorkingDirectory = $destino
    $lnk.IconLocation = (Join-Path $destino "discol.ico") + ",0"
    $lnk.Description = "DisCol: cliente de Discord ligero"
    $lnk.Save()
}

$inicio = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\DisCol.lnk"
New-Acceso $inicio
Write-Output "Menú Inicio: $inicio"
if (-not $SinEscritorio) {
    $escritorio = Join-Path ([Environment]::GetFolderPath("Desktop")) "DisCol.lnk"
    New-Acceso $escritorio
    Write-Output "Escritorio:  $escritorio"
}
Write-Output "Instalado en $destino"
