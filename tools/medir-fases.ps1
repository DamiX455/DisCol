param(
    # Ejecutable de app_mock (se copia con un nombre único para no chocar).
    [Parameter(Mandatory = $true)][string]$Exe,
    [string]$Nombre = "ram_mock",
    # Segundos en que se toma cada muestra (después del arranque).
    [int[]]$Marcas = @(3, 12, 30),
    # Segundo en que se oculta la ventana en la bandeja (0 = no).
    [int]$Ocultar = 34,
    # Muestra tras ocultar.
    [int]$TrasOcultar = 42,
    # Variables extra para app_mock, «NOMBRE=valor».
    [string[]]$Env = @()
)

# Lanza app_mock con el guion de la puerta de RAM (DL_MOCK_GUION=1: abre
# tres canales entre 3 y 6 s), toma muestras en momentos fijos y lo cierra.
# Por muestra: conjunto de trabajo (WS), WS privado (lo que enseña el
# Administrador de tareas como «Memoria»), memoria privada (commit) y el
# WS de la imagen del propio exe. También el pico de los 12 primeros
# segundos (arranque en frío).
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "perfil-memoria.ps1") -SoloTipo

$dir = Join-Path $env:TEMP "discol-ram"
New-Item -ItemType Directory -Force $dir | Out-Null
$copia = Join-Path $dir "$Nombre.exe"
Copy-Item $Exe $copia -Force

$env:DL_MOCK_GUION = "1"
if ($Ocultar -gt 0) { $env:DL_MOCK_OCULTAR = "$Ocultar" } else { Remove-Item Env:DL_MOCK_OCULTAR -ErrorAction SilentlyContinue }
foreach ($kv in $Env) { $k, $v = $kv -split "=", 2; Set-Item "Env:$k" $v }
$p = Start-Process -FilePath $copia -PassThru
$inicio = Get-Date
$picoWs = 0.0; $picoPriv = 0.0
$todas = @($Marcas) + @($(if ($Ocultar -gt 0) { $TrasOcultar }))
try {
    foreach ($m in $todas) {
        while (((Get-Date) - $inicio).TotalSeconds -lt $m) {
            $p.Refresh()
            if (((Get-Date) - $inicio).TotalSeconds -lt 12) {
                $picoWs = [Math]::Max($picoWs, $p.WorkingSet64 / 1MB)
                $picoPriv = [Math]::Max($picoPriv, $p.PrivateMemorySize64 / 1MB)
            }
            Start-Sleep -Milliseconds 200
        }
        $p.Refresh()
        $filas = [PerfilMem]::Medir($p.Id)
        $wsPriv = ($filas | Measure-Object WsPriv -Sum).Sum / 1MB
        $exeWs = ($filas | Where-Object { $_.Tipo -eq "Imagen" -and $_.Nombre -eq "$Nombre.exe" } | Measure-Object Ws -Sum).Sum / 1MB
        $dllWs = ($filas | Where-Object { $_.Tipo -eq "Imagen" -and $_.Nombre -ne "$Nombre.exe" } | Measure-Object Ws -Sum).Sum / 1MB
        "t={0,3}s  WS {1,6:N1}  WSpriv {2,6:N1}  Privada {3,6:N1}  exe {4,5:N1}  dll {5,5:N1}  hilos {6}" -f $m, ($p.WorkingSet64 / 1MB), $wsPriv, ($p.PrivateMemorySize64 / 1MB), $exeWs, $dllWs, $p.Threads.Count
    }
    "pico 0-12s: WS {0:N1}  Privada {1:N1}  CPU total {2:N2} s" -f $picoWs, $picoPriv, $p.TotalProcessorTime.TotalSeconds
}
finally {
    Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
}
