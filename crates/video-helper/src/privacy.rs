//! Máscaras y lupa sobre NV12 compacto, antes de publicar el fotograma.
//! El escalado BGRA por CPU toma muestras puntuales. Se redondean las máscaras
//! hacia fuera a bloques 2×2 para no dejar color privado en la crominancia.
use crate::capture::Picked;
use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, INVALID_HANDLE_VALUE, LPARAM, POINT, RECT},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint},
    System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    },
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        WindowsAndMessaging::{
            EnumWindows, GetCursorPos, GetWindowRect, GetWindowThreadProcessId, IsIconic,
            IsWindowVisible,
        },
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rect(i64, i64, i64, i64);

impl Rect {
    fn checked(r: RECT) -> Option<Self> {
        (r.right > r.left && r.bottom > r.top).then_some(Self(
            r.left.into(),
            r.top.into(),
            r.right.into(),
            r.bottom.into(),
        ))
    }

    fn union(self, r: Self) -> Self {
        Self(
            self.0.min(r.0),
            self.1.min(r.1),
            self.2.max(r.2),
            self.3.max(r.3),
        )
    }

    fn project(self, screen: Self, (w, h): (usize, usize)) -> (usize, usize, usize, usize) {
        let range = |a: i64, b: i64, origin: i64, end: i64, pixels: usize| {
            let span = end - origin;
            let scale = |n: i64| (n - origin).clamp(0, span) * pixels as i64;
            (
                (scale(a) / span) as usize & !1,
                ((scale(b) + span - 1) / span + 1) as usize & !1,
            )
        };
        let (left, right) = range(self.0, self.2, screen.0, screen.2, w);
        let (top, bottom) = range(self.1, self.3, screen.1, screen.3, h);
        (left, top, right, bottom)
    }
}

fn cover(data: &mut [u8], size: (usize, usize), screen: Rect, rect: Rect) {
    let (w, h) = size;
    let (l, t, r, b) = rect.project(screen, size);
    let (y, uv) = data.split_at_mut(w * h);
    for row in t..b {
        y[row * w + l..row * w + r].fill(16);
    }
    for row in t / 2..b / 2 {
        uv[row * w + l..row * w + r].fill(128);
    }
}

fn black(data: &mut [u8], (w, h): (usize, usize)) {
    let (y, uv) = data.split_at_mut(w * h);
    y.fill(16);
    uv.fill(128);
}

fn monitor(x: i32, y: i32, expected: Option<isize>) -> Option<Rect> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: consultas de lectura con estructura de salida inicializada.
    unsafe {
        let handle = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL);
        if handle.is_null()
            || expected.is_some_and(|id| id != handle as isize)
            || GetMonitorInfoW(handle, &mut info) == 0
        {
            return None;
        }
    }
    Rect::checked(info.rcMonitor)
}

fn position(hwnd: HWND) -> Option<Rect> {
    let mut rect = RECT::default();
    // SAFETY: salida propia. Windows valida el HWND.
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return None;
    }
    Rect::checked(rect)
}

// Misma identidad que el selector. La lista de procesos incluye aplicaciones
// elevadas sin tener que abrirlas. Un PID desconocido nunca se da por seguro.
fn public_processes(apps: &[String]) -> Option<HashSet<u32>> {
    let mut public = HashSet::new();
    if apps.is_empty() {
        return Some(public);
    }
    // SAFETY: instantánea propia, con cierre único y tamaño de entrada inicializado.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more != 0 {
            if let Some(len) = entry.szExeFile.iter().position(|&c| c == 0)
                && len != 0
                && len < entry.szExeFile.len() - 1
                && let Ok(name) = String::from_utf16(&entry.szExeFile[..len])
                && !apps.contains(&name.to_lowercase())
            {
                public.insert(entry.th32ProcessID);
            }
            more = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    Some(public)
}

type Windows = HashMap<isize, Rect>;

fn snapshot(rules: &crate::effects::Effects) -> Option<Windows> {
    unsafe extern "system" fn each(hwnd: HWND, param: LPARAM) -> i32 {
        // SAFETY: EnumWindows es síncrono y recibe la dirección de la lista local.
        unsafe { &mut *(param as *mut Vec<HWND>) }.push(hwnd);
        1
    }
    let mut all: Vec<HWND> = Vec::new();
    // SAFETY: la lista vive hasta el final de la enumeración.
    if unsafe { EnumWindows(Some(each), &raw mut all as LPARAM) } == 0 {
        return None;
    }
    let mut current = Windows::new();
    let public = public_processes(&rules.apps)?;
    for hwnd in all {
        let key = hwnd as isize;
        // Ante reutilización del HWND se prefiere tapar de más.
        let chosen = rules.windows.iter().any(|&(id, _)| id == key);
        if !chosen && rules.apps.is_empty() {
            continue;
        }
        // SAFETY: consultas de lectura con HWND enumerado y salida propia.
        unsafe {
            if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                continue;
            }
            if !chosen {
                let mut pid = 0;
                if GetWindowThreadProcessId(hwnd, &mut pid) == 0 {
                    return None;
                }
                if public.contains(&pid) {
                    continue;
                }
            }
        }
        current.insert(key, position(hwnd)?);
    }
    Some(current)
}

fn cursor(area: Rect) -> Option<(f32, f32)> {
    let mut p = POINT::default();
    // SAFETY: salida POINT válida en el contexto DPI del fotograma.
    if unsafe { GetCursorPos(&mut p) } == 0 {
        return None;
    }
    let (x, y) = (i64::from(p.x), i64::from(p.y));
    if !(area.0..area.2).contains(&x) || !(area.1..area.3).contains(&y) {
        return None;
    }
    Some((
        (x - area.0) as f32 / (area.2 - area.0) as f32,
        (y - area.1) as f32 / (area.3 - area.1) as f32,
    ))
}

/// Hilo de selección del auxiliar. Los puntos del selector son físicos.
pub(crate) fn enable_dpi() {
    // SAFETY: solo cambia el contexto del hilo actual del auxiliar.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

#[derive(Default)]
pub(crate) struct Effects {
    monitor: Option<isize>,
    previous: Windows,
    area: Option<Rect>,
    windows: Vec<(isize, u32)>,
    apps: Vec<String>,
    lens: Lens,
}

impl Effects {
    pub(crate) fn bind_monitor(&mut self, handle: isize) {
        self.monitor = Some(handle);
    }
    pub(crate) fn animating(&self) -> bool {
        self.lens.factor > 1.0 || self.lens.since.is_some()
    }

    pub(crate) fn mask(
        &mut self,
        data: &mut [u8],
        size: (usize, usize),
        picked: Picked,
        settings: &crate::effects::Effects,
        input: (u32, u32),
    ) {
        // WGC llama desde un hilo del sistema. Restauramos su modo al terminar.
        // SAFETY: afecta únicamente al hilo actual, sin punteros de usuario.
        let old =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if old.is_null() {
            self.area = None;
            black(data, size);
            return;
        }
        let area = match picked {
            Picked::Monitor(x, y) => monitor(x, y, self.monitor),
            Picked::Window(hwnd, _) => position(hwnd as HWND),
        };

        let protect = settings.private();
        let rects = if protect && matches!(picked, Picked::Monitor(..)) {
            snapshot(settings)
        } else {
            None
        };
        // SAFETY: contexto que devolvió Windows arriba, en el mismo hilo.
        unsafe { SetThreadDpiAwarenessContext(old) };
        if protect {
            match (picked, area, rects) {
                (Picked::Monitor(..), Some(screen), Some(current))
                    if screen.2 - screen.0 == i64::from(input.0)
                        && screen.3 - screen.1 == i64::from(input.1) =>
                {
                    self.paint(data, size, settings, screen, current);
                }
                (Picked::Window(hwnd, pid), _, _)
                    if !settings.windows.iter().any(|&(id, _)| id == hwnd)
                        && (settings.apps.is_empty()
                            || public_processes(&settings.apps)
                                .is_some_and(|p| p.contains(&pid))) => {}
                _ => {
                    self.area = None;
                    black(data, size);
                }
            }
        } else {
            self.area = None;
        }
    }

    pub(crate) fn zoom(
        &mut self,
        data: &mut [u8],
        size: (usize, usize),
        picked: Picked,
        settings: &crate::effects::Effects,
    ) {
        let pointer = if settings.zoom >= 15
            && (settings.follow || self.lens.target == 1.0 || self.lens.follow)
        {
            // SAFETY: el contexto DPI se restaura en este mismo hilo.
            let old =
                unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
            if old.is_null() {
                None
            } else {
                let point = match picked {
                    Picked::Monitor(x, y) => monitor(x, y, self.monitor),
                    Picked::Window(hwnd, _) => position(hwnd as HWND),
                }
                .and_then(cursor);
                // SAFETY: contexto válido devuelto arriba por Windows.
                unsafe { SetThreadDpiAwarenessContext(old) };
                point
            }
        } else {
            None
        };
        self.lens.update(settings, pointer, Instant::now());
        if self.lens.factor > 1.0 {
            self.lens.enlarge(data, size);
        }
    }

    fn paint(
        &mut self,
        data: &mut [u8],
        size: (usize, usize),
        rules: &crate::effects::Effects,
        screen: Rect,
        current: Windows,
    ) {
        if self.area != Some(screen) || self.windows != rules.windows || self.apps != rules.apps {
            // No hay posición anterior fiable al iniciar o cambiar las reglas.
            black(data, size);
            self.windows.clone_from(&rules.windows);
            self.apps.clone_from(&rules.apps);
            self.area = Some(screen);
        } else {
            for (&id, &rect) in &current {
                let swept = self
                    .previous
                    .remove(&id)
                    .map_or(rect, |old| old.union(rect));
                cover(data, size, screen, swept);
            }
            // También al minimizar, ocultar o cerrar entre dos capturas.
            for &rect in self.previous.values() {
                cover(data, size, screen, rect);
            }
        }
        self.previous = current;
    }
}

struct Lens {
    factor: f32,
    start: f32,
    target: f32,
    since: Option<Instant>,
    center: (f32, f32),
    follow: bool,
}

impl Default for Lens {
    fn default() -> Self {
        Self {
            factor: 1.0,
            start: 1.0,
            target: 1.0,
            since: None,
            center: (0.5, 0.5),
            follow: false,
        }
    }
}

impl Lens {
    fn update(
        &mut self,
        settings: &crate::effects::Effects,
        point: Option<(f32, f32)>,
        now: Instant,
    ) {
        let target = if settings.zoom < 15 {
            1.0
        } else {
            f32::from(settings.zoom.min(40)) / 10.0
        };
        if target > 1.0 {
            if self.target == 1.0 {
                self.center = point.unwrap_or((0.5, 0.5));
            } else if (settings.follow || self.follow)
                && let Some(center) = point
            {
                self.center = center;
            }
        }
        self.follow = settings.follow;
        if self.target != target {
            self.start = self.factor;
            self.target = target;
            self.since = Some(now);
        }
        if let Some(start) = self.since {
            let t = now.saturating_duration_since(start).as_secs_f32() / 0.16;
            if t >= 1.0 || settings.instant {
                self.factor = target;
                self.since = None;
            } else {
                self.factor = self.start + (target - self.start) * t * t * (3.0 - 2.0 * t);
            }
        }
    }

    fn enlarge(&self, data: &mut [u8], (w, h): (usize, usize)) {
        // Recorte alineado con UV. Cada plano se expande desde los bordes
        // hacia el punto fijo, sin sobrescribir filas pendientes de lectura.
        let (x, width) = crop(w / 2, self.center.0, self.factor);
        let (y, height) = crop(h / 2, self.center.1, self.factor);
        let (luma, chroma) = data.split_at_mut(w * h);
        expand::<1>(luma, w, x * 2, y * 2, width * 2, height * 2);
        expand::<2>(chroma, w, x, y, width, height);
    }
}

fn crop(length: usize, center: f32, factor: f32) -> (usize, usize) {
    let span = ((length as f32 / factor).round() as usize).clamp(1, length);
    let origin = (center * length as f32 - span as f32 * 0.5).round() as usize;
    (origin.min(length - span), span)
}

fn expand<const N: usize>(
    plane: &mut [u8],
    stride: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
) {
    let rows = plane.len() / stride;
    let cols = stride / N;
    const MAX: usize = crate::scale::LIMIT.0 as usize;
    let mut row = [0u8; MAX];
    let mut lookup = [0u16; MAX];
    for (c, offset) in lookup[..cols].iter_mut().enumerate() {
        *offset = ((x + (2 * c + 1) * width / (2 * cols)) * N) as u16;
    }
    let source = |r: usize| y + (2 * r + 1) * height / (2 * rows);
    let pivot = (0..rows).find(|&r| source(r) < r).unwrap_or(rows);
    // Las filas que se leen a sí mismas van al final: otras las necesitan intactas.
    let fixed = (0..pivot).find(|&r| source(r) == r).unwrap_or(pivot);
    for r in (0..fixed).chain((pivot..rows).rev()).chain(fixed..pivot) {
        let from = source(r) * stride;
        row[..stride].copy_from_slice(&plane[from..from + stride]);
        let to = r * stride;
        let (pixels, _) = plane[to..to + stride].as_chunks_mut::<N>();
        for (pixel, &offset) in pixels.iter_mut().zip(&lookup) {
            let i = usize::from(offset);
            pixel.copy_from_slice(&row[i..i + N]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn physical_negative_origin_and_partial_overlap_round_outward() {
        let left = Rect(-1920, -240, 0, 840);
        assert_eq!(
            Rect(-2000, -239, -1916, -235).project(left, (1280, 720)),
            (0, 0, 4, 4)
        );
        assert_eq!(
            Rect(-99, -999, 400, 999).project(left, (1280, 720)),
            (1214, 0, 1280, 720)
        );
        assert_eq!(
            Rect(100, 300, 500, 600).project(left, (1280, 720)),
            (1280, 360, 1280, 560)
        );
        assert_eq!(Rect::checked(RECT::default()), None);
    }

    #[test]
    fn start_drag_new_window_minimize_and_rule_change() {
        let mut e = Effects::default();
        let screen = Rect(0, 0, 12, 4);
        let mut s = crate::effects::Effects {
            apps: vec!["privada.exe".into()],
            ..Default::default()
        };
        let mut buf = [225; 72];
        let first = Rect(0, 0, 2, 2);
        let second = Rect(6, 0, 8, 2);
        e.paint(&mut buf, (12, 4), &s, screen, Windows::from([(1, first)]));
        assert_eq!(buf[..48], [16; 48]);
        assert_eq!(buf[48..], [128; 24]);
        buf.fill(225);
        e.paint(
            &mut buf,
            (12, 4),
            &s,
            screen,
            Windows::from([(1, second), (2, Rect(11, 3, 12, 4))]),
        );
        assert_eq!(buf[..8], [16; 8]);
        assert_eq!(buf[8..12], [225; 4]);
        assert_eq!(buf[48..56], [128; 8]);
        assert_eq!(buf[70..], [128; 2]);
        buf.fill(225);
        e.paint(&mut buf, (12, 4), &s, screen, Windows::new());
        assert_eq!(buf[6], 16);
        assert_eq!(buf[0], 225);
        buf.fill(225);
        e.paint(&mut buf, (12, 4), &s, screen, Windows::new());
        assert_eq!(buf, [225; 72]);
        s.windows.push((3, 42));
        e.paint(&mut buf, (12, 4), &s, screen, Windows::new());
        assert_eq!(buf[..48], [16; 48]);
    }

    #[test]
    fn fixed_pointer_follow_transition_and_reduced_motion() {
        let mut lens = Lens::default();
        let now = Instant::now();
        let mut s = crate::effects::Effects {
            zoom: 40,
            follow: false,
            ..Default::default()
        };
        lens.update(&s, Some((0.1, 0.9)), now);
        assert_eq!(lens.factor, 1.);
        lens.update(&s, Some((0.9, 0.1)), now + Duration::from_millis(80));
        assert_eq!(lens.factor, 2.5);
        assert_eq!(lens.center, (0.1, 0.9));
        s.follow = true;
        lens.update(&s, Some((0.9, 0.1)), now + Duration::from_millis(160));
        assert_eq!(lens.factor, 4.);
        assert_eq!(lens.center, (0.9, 0.1));
        s.instant = true;
        s.zoom = 10;
        lens.update(&s, None, now + Duration::from_millis(161));
        assert_eq!(lens.factor, 1.);
        assert_eq!(crop(640, 0., 4.), (0, 160));
        assert_eq!(crop(640, 1., 4.), (480, 160));
        assert_eq!(crop(640, 0.5, 1.5), (107, 427));
    }

    #[test]
    fn magnification_cannot_recover_masked_luma_or_chroma() {
        let screen = Rect(0, 0, 8, 8);
        let mut data = [244; 96];
        cover(&mut data, (8, 8), screen, Rect(2, 2, 6, 6));
        Lens {
            factor: 2.,
            ..Default::default()
        }
        .enlarge(&mut data, (8, 8));
        assert_eq!(data[..64], [16; 64]);
        assert_eq!(data[64..], [128; 32]);
    }

    #[test]
    fn inplace_expansion_reads_original_rows_and_keeps_uv_pairs() {
        let original: Vec<u8> = (0..96).collect();
        for center in [(0., 0.), (0.5, 0.5), (1., 1.)] {
            for factor in [1.5, 2., 4.] {
                let mut data = original.clone();
                Lens {
                    center,
                    factor,
                    ..Default::default()
                }
                .enlarge(&mut data, (8, 8));
                let (x, w) = crop(4, center.0, factor);
                let (y, h) = crop(4, center.1, factor);
                for r in 0..4 {
                    for c in 0..4 {
                        let src =
                            64 + 8 * (y + (2 * r + 1) * h / 8) + 2 * (x + (2 * c + 1) * w / 8);
                        let dst = 64 + 8 * r + 2 * c;
                        assert_eq!(data[dst..dst + 2], original[src..src + 2]);
                    }
                }
            }
        }
    }
}
