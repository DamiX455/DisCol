param(
    # release (por defecto) o debug: la carpeta target de la app que lo recibe.
    [ValidateSet("release", "debug")]
    [string]$Perfil = "release",
    # Sin OpenH264 de reserva: solo los MFT de Windows (ver crates/video-helper/README.md).
    [switch]$SoloMft
)

# Compila dl-video-helper.exe (workspace aparte: crates/video-helper), lo
# copia junto a app.exe, que lo busca en su misma carpeta para enviar la
# pantalla y la camara, y recompila la app con su huella SHA-256. El mismo
# auxiliar decodifica el video entrante (camaras y Go Live) por hardware y
# devuelve imagenes del tamano del panel. Sin el auxiliar la app funciona igual,
# pero los botones Pantalla y Camara muestran un error y el video entrante se
# decodifica en la CPU de la app (unos 20 MB mas de RAM).
#
#   powershell -File tools\build-video-helper.ps1            # target\release
#   powershell -File tools\build-video-helper.ps1 -Perfil debug
#
# Requiere CMake en el PATH solo si se compila OpenH264 (por defecto).
$ErrorActionPreference = "Stop"
$raiz = Split-Path -Parent $PSScriptRoot
$manifiesto = Join-Path $raiz "crates\video-helper\Cargo.toml"

# En release: el runtime de C va dentro (un Windows limpio no trae
# vcruntime140.dll) y las rutas de este PC no quedan escritas en el exe.
if ($Perfil -eq "release") {
    $env:CARGO_ENCODED_RUSTFLAGS = @(
        "-Ctarget-feature=+crt-static",
        "--remap-path-prefix=$env:USERPROFILE=~",
        "--remap-path-prefix=$raiz=discol"
    ) -join [char]0x1f
    # Lo mismo para las librerías en C (opus escribe su ruta en los asserts).
    $env:CFLAGS = "/d1trimfile:$env:USERPROFILE\.cargo\registry\src\"
}

$args_cargo = @("build", "--manifest-path", $manifiesto)
if ($Perfil -eq "release") { $args_cargo += "--release" }
if ($SoloMft) { $args_cargo += "--no-default-features" }
& cargo @args_cargo
if ($LASTEXITCODE -ne 0) {
    Write-Error "No se pudo compilar dl-video-helper."
    exit $LASTEXITCODE
}

$origen = Join-Path $raiz "crates\video-helper\target\$Perfil\dl-video-helper.exe"
$destino = Join-Path $raiz "target\$Perfil"
New-Item -ItemType Directory -Force $destino | Out-Null
Copy-Item -Force $origen $destino
$auxiliar = Join-Path $destino "dl-video-helper.exe"
"Copiado: {0}" -f $auxiliar

# LilyMusic: el motor de musica, un proceso aparte que la app abre al usarla.
$args_lily = @("build", "--manifest-path", (Join-Path $raiz "Cargo.toml"), "-p", "lily-engine")
if ($Perfil -eq "release") { $args_lily += "--release" }
& cargo @args_lily
if ($LASTEXITCODE -ne 0) {
    Write-Error "No se pudo compilar lily-engine."
    exit $LASTEXITCODE
}

# E11: app.exe solo lanza el auxiliar cuya huella SHA-256 lleva dentro.
# build.rs la lee de este archivo; se recompila la app para embeberla.
$huella = (Get-FileHash -Algorithm SHA256 $auxiliar).Hash.ToLowerInvariant()
Set-Content -NoNewline -Encoding ascii (Join-Path $destino "dl-video-helper.sha256") $huella
"Huella: {0}" -f $huella
$args_app = @("build", "--manifest-path", (Join-Path $raiz "Cargo.toml"), "-p", "app")
if ($Perfil -eq "release") { $args_app += "--release" }
# build.rs no vigila la huella mientras falta: esta variable lo hace releer.
$env:DL_HELPER_REHASH = $huella
& cargo @args_app
Remove-Item Env:DL_HELPER_REHASH
if ($LASTEXITCODE -ne 0) {
    Write-Error "No se pudo recompilar la app con la huella del auxiliar."
    exit $LASTEXITCODE
}
