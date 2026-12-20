param(
    [string]$Proceso = "app",
    [int]$Segundos = 60,
    # Sampling interval in milliseconds.
    [int]$Intervalo = 500
)

# Samples the working set and private bytes of every process named
# $Proceso every $Intervalo ms (summed, in case there is more than one) and prints the
# peaks.
if (-not (Get-Process -Name $Proceso -ErrorAction SilentlyContinue)) {
    Write-Error "El proceso '$Proceso' no esta en ejecucion. Inicia la app y vuelve a lanzar el script."
    exit 1
}

$maxWs = 0.0
$maxPriv = 0.0
$sumWs = 0.0
$muestras = 0
$fin = (Get-Date).AddSeconds($Segundos)
while ((Get-Date) -lt $fin) {
    $ps = @(Get-Process -Name $Proceso -ErrorAction SilentlyContinue)
    if ($ps.Count -eq 0) {
        Write-Warning "El proceso '$Proceso' termino durante la medicion."
        break
    }
    $ws = ($ps | Measure-Object -Property WorkingSet64 -Sum).Sum / 1MB
    $priv = ($ps | Measure-Object -Property PrivateMemorySize64 -Sum).Sum / 1MB
    if ($ws -gt $maxWs) { $maxWs = $ws }
    if ($priv -gt $maxPriv) { $maxPriv = $priv }
    $sumWs += $ws
    $muestras++
    "{0:HH:mm:ss.f}  procesos {1}  WorkingSet {2,7:N1} MB   Private {3,7:N1} MB" -f (Get-Date), $ps.Count, $ws, $priv
    Start-Sleep -Milliseconds $Intervalo
}
if ($muestras -gt 0) {
    "Media WorkingSet: {0:N1} MB" -f ($sumWs / $muestras)
}
"Pico WorkingSet: {0:N1} MB" -f $maxWs
"Pico Private:    {0:N1} MB" -f $maxPriv
