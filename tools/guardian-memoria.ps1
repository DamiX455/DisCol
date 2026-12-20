param(
    # app_mock.exe de release: cargo build --release -p app --features mock --example app_mock
    [Parameter(Mandatory = $true)][string]$Exe,
    # dl-video-helper.exe cuya huella lleva dentro $Exe (tools/build-video-helper.ps1).
    # Sin él la fase de vídeo se omite: la app decodificaría en su propia CPU.
    [string]$Auxiliar = "",
    # Tope absoluto en cualquier momento, en MB de memoria privada.
    [double]$Tope = 25
)

# Guardián de la memoria: falla (código 1) si app_mock pasa de su presupuesto
# en alguna fase, o del tope en cualquier instante (muestras cada 100 ms).
# Cuenta la MEMORIA PRIVADA (commit), que no baja al recortar el conjunto de
# trabajo: las DLL compartidas del sistema no entran y se muestran aparte (WS).
# app_mock lleva dentro los servidores falsos (cerca de 1 MB, más en llamada),
# así que estos números quedan por encima de los de la app real.
$ErrorActionPreference = "Stop"

# Presupuesto por fase en MB: lo medido el 2026-12-20 más un margen del 10 %.
# Objetivos para la app real: 10 en uso medio, 16 en uso alto y 4 en la
# bandeja. Los dos primeros se vigilan aquí; el de la bandeja no se alcanza:
# sin contar el montón, Windows ya carga unos 2,8 MB a un proceso con ventana.
# El arranque de la cuenta grande mide 15, pero una de cada quince veces da un
# pico suelto de 20 de menos de un segundo al llegar las primeras fotos.
# Desde la 0.3.0 las cámaras se abren solas: en el guion toda llamada lleva
# la de Ana a la vista (unos 3 MB más). Pásale siempre -Auxiliar: sin él la
# app decodifica en su CPU y una llamada llega a 30 MB.
$presupuesto = @{
    "arranque y tres canales (pico)" = 13.2
    "ventana en reposo"              = 7.9
    "bandeja"                        = 6.3
    "ventana otra vez"               = 8.0
    "llamada"                        = 12.7
    "llamada con cámara"             = 16.0
    "cuenta grande: arranque (pico)" = 21.5
    "cuenta grande: en reposo"       = 10.5
    "cuenta grande: bandeja"         = 9.2
    "uso largo: antes"               = 14.2
    "uso largo: 40 canales (pico)"   = 16.0
    "uso largo: después"             = 14.6
    "vídeo en pantalla completa"     = 20.0
}

$dir = Join-Path $env:TEMP "discol-guardian"
New-Item -ItemType Directory -Force $dir | Out-Null
$nombre = "discol_guardian_$PID"
$copia = Join-Path $dir "$nombre.exe"
Copy-Item $Exe $copia -Force
$conVideo = $Auxiliar -ne ""
if ($conVideo) { Copy-Item $Auxiliar (Join-Path $dir "dl-video-helper.exe") -Force }
else { Remove-Item (Join-Path $dir "dl-video-helper.exe") -ErrorAction SilentlyContinue }

Add-Type -Namespace DisCol -Name Ventana -MemberDefinition '[DllImport("user32.dll")] public static extern bool ShowWindowAsync(IntPtr h, int c);'
$script:fallos = 0
function Test-Guion {
    # $Fases: nombre, desde, hasta (s), si vale el máximo o el final y si
    # la ventana (la de este app_mock) se maximiza antes. Con Contra, además
    # no puede pasar de lo que midió esa otra fase más Margen: lo que crece
    # con el uso y no vuelve es una fuga, aunque quepa en el presupuesto.
    param([hashtable]$Entorno, [object[]]$Fases)
    Get-ChildItem Env:DL_MOCK_* | Remove-Item
    foreach ($k in $Entorno.Keys) { Set-Item "Env:$k" $Entorno[$k] }
    $p = Start-Process -FilePath $copia -PassThru
    $reloj = [Diagnostics.Stopwatch]::StartNew()
    $pico = 0.0
    $medido = @{}
    try {
        foreach ($f in $Fases) {
            $max = 0.0; $priv = 0.0
            if ($f.Maximizar) { $p.Refresh(); [void][DisCol.Ventana]::ShowWindowAsync($p.MainWindowHandle, 3) }
            while ($reloj.Elapsed.TotalSeconds -lt $f.Hasta) {
                $p.Refresh()
                if ($p.HasExited) { throw "app_mock terminó antes de tiempo en «$($f.Nombre)»." }
                $priv = $p.PrivateMemorySize64 / 1MB
                $pico = [Math]::Max($pico, $priv)
                if ($reloj.Elapsed.TotalSeconds -ge $f.Desde) { $max = [Math]::Max($max, $priv) }
                Start-Sleep -Milliseconds 100
            }
            $valor = if ($f.Pico) { $max } else { $priv }
            $limite = $presupuesto[$f.Nombre]
            $medido[$f.Nombre] = $valor
            if ($f.Contra) { $limite = [Math]::Min($limite, $medido[$f.Contra] + $f.Margen) }
            $bien = $valor -le $limite
            if (-not $bien) { $script:fallos++ }
            "{0,-5} {1,-32} {2,6:N1} MB de {3,5:N1}   (WS {4:N1})" -f $(if ($bien) { "ok" } else { "FALLA" }), $f.Nombre, $valor, $limite, ($p.WorkingSet64 / 1MB)
        }
        $bien = $pico -le $Tope
        if (-not $bien) { $script:fallos++ }
        "{0,-5} {1,-32} {2,6:N1} MB de {3,5:N1}" -f $(if ($bien) { "ok" } else { "FALLA" }), "máximo del guion", $pico, $Tope
    }
    finally {
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
        $p.WaitForExit()
        foreach ($k in $Entorno.Keys) { Remove-Item "Env:$k" -ErrorAction SilentlyContinue }
    }
}

# Texto: tres canales con fotos, reposo, bandeja y vuelta.
Test-Guion @{ DL_MOCK_GUION = "1"; DL_MOCK_OCULTAR = "38"; DL_MOCK_MOSTRAR = "48" } @(
    @{ Nombre = "arranque y tres canales (pico)"; Desde = 0; Hasta = 12; Pico = $true }
    @{ Nombre = "ventana en reposo"; Desde = 12; Hasta = 37 }
    @{ Nombre = "bandeja"; Desde = 38; Hasta = 47 }
    @{ Nombre = "ventana otra vez"; Desde = 48; Hasta = 75 }
)
# Quince servidores grandes: miles de canales, roles y emojis, 40 autores.
Test-Guion @{ DL_MOCK_GUION = "1"; DL_MOCK_GRANDE = "15"; DL_MOCK_OCULTAR = "38" } @(
    @{ Nombre = "cuenta grande: arranque (pico)"; Desde = 0; Hasta = 12; Pico = $true }
    @{ Nombre = "cuenta grande: en reposo"; Desde = 12; Hasta = 37 }
    @{ Nombre = "cuenta grande: bandeja"; Desde = 38; Hasta = 47 }
)
# Uso largo: 40 canales seguidos en esos servidores, con fotos, historial
# hacia arriba y lista de miembros, en una llamada: su reloj pinta cada segundo
# y la ventana nunca llega a estar en reposo. Al volver a #general y descansar, la
# memoria tiene que ser casi la de antes del paseo.
Test-Guion @{ DL_MOCK_GUION = "1"; DL_MOCK_GRANDE = "15"; DL_MOCK_VOZ = "8"; DL_MOCK_LARGO = "25:40" } @(
    @{ Nombre = "uso largo: antes"; Desde = 0; Hasta = 25 }
    @{ Nombre = "uso largo: 40 canales (pico)"; Desde = 25; Hasta = 43; Pico = $true }
    @{ Nombre = "uso largo: después"; Desde = 43; Hasta = 60; Contra = "uso largo: antes"; Margen = 0.8 }
)
# Voz y, con el auxiliar, la cámara de otra persona.
$voz = @{ DL_MOCK_GUION = "1"; DL_MOCK_VOZ = "8" }
$fases = @(@{ Nombre = "llamada"; Desde = 8; Hasta = 35 })
if ($conVideo) {
    $voz.DL_MOCK_VER_CAMARA = "36"
    $voz.DL_MOCK_COMPLETA = "51"
    $fases += @{ Nombre = "llamada con cámara"; Desde = 36; Hasta = 50; Pico = $true }
    $fases += @{ Nombre = "vídeo en pantalla completa"; Desde = 50; Hasta = 65; Pico = $true; Maximizar = $true }
}
else { "--    llamada con cámara y pantalla completa: omitidas (falta -Auxiliar)" }
Test-Guion $voz $fases

Remove-Item $copia -Force -ErrorAction SilentlyContinue
if ($script:fallos -gt 0) { "Guardián: $($script:fallos) presupuesto(s) superado(s)."; exit 1 }
"Guardián: todo dentro del presupuesto."
