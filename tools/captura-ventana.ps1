param(
    [string]$Proceso = "app_mock",
    [Parameter(Mandatory = $true)][string]$Salida
)

# Saves the main window of $Proceso as a PNG with PrintWindow
# (PW_RENDERFULLCONTENT). Only reads the window: it never sends clicks or
# keys, and it does not bring the window to the front.
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class Captura {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
}
"@
[void][Captura]::SetProcessDPIAware()

$p = Get-Process -Name $Proceso -ErrorAction SilentlyContinue |
    Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
if (-not $p) {
    Write-Error "No hay ventana visible de '$Proceso'."
    exit 1
}
$r = New-Object Captura+RECT
[void][Captura]::GetWindowRect($p.MainWindowHandle, [ref]$r)
$w = $r.R - $r.L
$h = $r.B - $r.T
$bmp = New-Object System.Drawing.Bitmap $w, $h
$g = [System.Drawing.Graphics]::FromImage($bmp)
$dc = $g.GetHdc()
$ok = [Captura]::PrintWindow($p.MainWindowHandle, $dc, 2)
$g.ReleaseHdc($dc)
$g.Dispose()
if (-not $ok) {
    Write-Error "PrintWindow falló."
    exit 1
}
$bmp.Save($Salida, [System.Drawing.Imaging.ImageFormat]::Png)
$bmp.Dispose()
"Captura guardada: $Salida ($w x $h)"
