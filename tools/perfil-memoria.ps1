param(
    [string]$Proceso = "app",
    # Filas por grupo en la tabla de módulos.
    [int]$Top = 25,
    # Solo define el tipo [PerfilMem] (para usarlo desde otro script).
    [switch]$SoloTipo
)

# Perfil de memoria de un proceso, al estilo de VMMap: recorre todas las
# regiones (VirtualQueryEx) y pregunta página a página si está en el
# conjunto de trabajo y si es compartida (QueryWorkingSetEx). Agrupa por
# tipo (imagen de cada DLL/EXE, archivo mapeado, privada) y muestra:
#   Commit  = memoria reservada en firme (lo privado suma a «memoria privada»)
#   WS      = conjunto de trabajo (páginas residentes)
#   WSPriv  = residentes y no compartidas (lo que de verdad cuesta)
# Solo lectura: no toca el proceso medido.

$codigo = @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class PerfilMem {
    [StructLayout(LayoutKind.Sequential)]
    public struct MBI {
        public IntPtr BaseAddress; public IntPtr AllocationBase; public uint AllocationProtect;
        public ushort PartitionId; public IntPtr RegionSize; public uint State; public uint Protect; public uint Type;
    }
    [StructLayout(LayoutKind.Sequential)]
    public struct WSEX { public IntPtr VirtualAddress; public UIntPtr Attributes; }

    [DllImport("kernel32.dll", SetLastError=true)] static extern IntPtr OpenProcess(uint a, bool i, int pid);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll")] static extern IntPtr VirtualQueryEx(IntPtr h, IntPtr a, out MBI m, IntPtr l);
    [DllImport("psapi.dll")] static extern bool QueryWorkingSetEx(IntPtr h, [In, Out] WSEX[] p, int cb);
    [DllImport("psapi.dll", CharSet=CharSet.Unicode)] static extern uint GetMappedFileNameW(IntPtr h, IntPtr a, StringBuilder s, uint n);

    public class Fila { public string Tipo; public string Nombre; public long Commit; public long Ws; public long WsPriv; public long Reserva; }

    public static List<Fila> Medir(int pid) {
        IntPtr h = OpenProcess(0x0400 | 0x0010, false, pid);
        if (h == IntPtr.Zero) throw new Exception("OpenProcess falló");
        var filas = new Dictionary<string, Fila>();
        var nombres = new Dictionary<long, string>();
        long addr = 0;
        MBI m;
        int sz = Marshal.SizeOf(typeof(MBI));
        try {
        while (VirtualQueryEx(h, new IntPtr(addr), out m, new IntPtr(sz)) != IntPtr.Zero) {
            long size = m.RegionSize.ToInt64();
            long baseA = m.BaseAddress.ToInt64();
            if (m.State != 0x10000) { // no libre
                string tipo; string nombre;
                long ab = m.AllocationBase.ToInt64();
                if (m.Type == 0x1000000 || m.Type == 0x40000) {
                    tipo = m.Type == 0x1000000 ? "Imagen" : "Mapeada";
                    if (!nombres.TryGetValue(ab, out nombre)) {
                        var sb = new StringBuilder(1024);
                        nombre = GetMappedFileNameW(h, m.AllocationBase, sb, 1024) > 0 ? System.IO.Path.GetFileName(sb.ToString()) : "(sin nombre)";
                        nombres[ab] = nombre;
                    }
                } else {
                    tipo = "Privada";
                    nombre = "0x" + ab.ToString("X");
                }
                string clave = tipo + "|" + nombre;
                Fila f;
                if (!filas.TryGetValue(clave, out f)) { f = new Fila { Tipo = tipo, Nombre = nombre }; filas[clave] = f; }
                if (m.State == 0x1000) { // commit
                    // En las imágenes solo cuentan como commit las páginas escribibles (copia al escribir).
                    bool escribible = (m.Protect & (0x04 | 0x08 | 0x40 | 0x80)) != 0;
                    if (tipo != "Imagen" || escribible) f.Commit += size;
                    long n = size / 4096;
                    var ps = new WSEX[n];
                    for (long i = 0; i < n; i++) ps[i].VirtualAddress = new IntPtr(baseA + i * 4096);
                    if (QueryWorkingSetEx(h, ps, (int)(n * Marshal.SizeOf(typeof(WSEX))))) {
                        foreach (var p in ps) {
                            ulong a = p.Attributes.ToUInt64();
                            if ((a & 1) != 0) {
                                f.Ws += 4096;
                                if ((a & (1UL << 15)) == 0) f.WsPriv += 4096;
                            }
                        }
                    }
                } else {
                    f.Reserva += size;
                }
            }
            addr = baseA + size;
            if (addr <= 0 || addr >= 0x7FFFFFFFFFFF) break;
        }
        } finally { CloseHandle(h); }
        return new List<Fila>(filas.Values);
    }
}
"@
if (-not ("PerfilMem" -as [type])) { Add-Type -TypeDefinition $codigo -Language CSharp }
if ($SoloTipo) { return }

$p = Get-Process -Name $Proceso -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $p) { Write-Error "El proceso '$Proceso' no esta en ejecucion."; exit 1 }
$p.Refresh()
"{0} (pid {1}): WorkingSet {2:N1} MB  Private {3:N1} MB  hilos {4}" -f $p.ProcessName, $p.Id, ($p.WorkingSet64 / 1MB), ($p.PrivateMemorySize64 / 1MB), $p.Threads.Count

$filas = [PerfilMem]::Medir($p.Id)
$mb = { param($v) "{0,7:N2}" -f ($v / 1MB) }
""
"Por tipo            Commit     WS    WSPriv"
foreach ($g in ($filas | Group-Object Tipo)) {
    $c = ($g.Group | Measure-Object Commit -Sum).Sum
    $w = ($g.Group | Measure-Object Ws -Sum).Sum
    $wp = ($g.Group | Measure-Object WsPriv -Sum).Sum
    "{0,-12} {1} {2} {3}" -f $g.Name, (& $mb $c), (& $mb $w), (& $mb $wp)
}
""
"Top por WS (MB)                         Commit     WS    WSPriv"
$filas | Sort-Object Ws -Descending | Select-Object -First $Top | ForEach-Object {
    "{0,-8} {1,-30} {2} {3} {4}" -f $_.Tipo, ($_.Nombre.Substring(0, [Math]::Min(30, $_.Nombre.Length))), (& $mb $_.Commit), (& $mb $_.Ws), (& $mb $_.WsPriv)
}
