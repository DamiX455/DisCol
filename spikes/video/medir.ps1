# Compila las dos variantes del spike de vídeo y mide RAM y CPU decodificando
# el fixture 720p30 en bucle durante 20 s (medir-ram muestrea 15 s).
param([string]$Fixture = "fixtures\chigh-720p30-1s.h264")
$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath $PSScriptRoot
$env:CARGO_TARGET_DIR = Join-Path $PSScriptRoot 'target'
$env:Path = "$HOME\.cargo\bin;$env:Path"

cargo build --release --no-default-features | Out-Host
New-Item -ItemType Directory -Force target\sin-mf | Out-Null
Copy-Item target\release\video-spike.exe target\sin-mf\video-spike.exe -Force
cargo build --release | Out-Host
New-Item -ItemType Directory -Force target\con-mf | Out-Null
Copy-Item target\release\video-spike.exe target\con-mf\video-spike.exe -Force
"Tamaño sin MF: {0} B; con MF: {1} B" -f (Get-Item target\sin-mf\video-spike.exe).Length, (Get-Item target\con-mf\video-spike.exe).Length

$casos = @(
    @('sin-mf', 'nada', ''),
    @('sin-mf', 'openh264', ''),
    @('sin-mf', 'openh264', '--rgba'),
    @('con-mf', 'mf', ''),
    @('con-mf', 'mf', '--rgba')
)
foreach ($c in $casos) {
    $exe = "target\$($c[0])\video-spike.exe"
    $out = Join-Path $env:CARGO_TARGET_DIR "salida-$($c[1])$($c[2]).txt"
    $argumentos = @($c[1], $Fixture, '20') + @($c[2] | Where-Object { $_ })
    $p = Start-Process -FilePath $exe -ArgumentList $argumentos -RedirectStandardOutput $out -PassThru -NoNewWindow
    Start-Sleep -Milliseconds 2500
    $mods = (Get-Process -Id $p.Id).Modules |
        Where-Object { $_.ModuleName -match 'd3d|dxgi|dxva|mfplat|msmpeg2vdec' } | ForEach-Object ModuleName
    "== $($c[0]) $($c[1]) $($c[2])  módulos: $($mods -join ', ')"
    powershell -NoProfile -File ..\..\tools\medir-ram.ps1 -Proceso video-spike -Segundos 15 -Intervalo 500 |
        Select-Object -Last 3
    $p.WaitForExit()
    Get-Content $out | Select-Object -Last 2
}
