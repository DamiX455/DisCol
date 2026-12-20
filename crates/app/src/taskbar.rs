//! No leídos en la barra de tareas: icono superpuesto (punto rojo con el
//! número de menciones) con `ITaskbarList3::SetOverlayIcon` y «(3) DisCol»
//! en el título. Solo se llama cuando cambia lo que se muestra.

use std::cell::{Cell, RefCell};

/// Lo que enseña la barra de tareas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Badge {
    #[default]
    None,
    /// Hay mensajes sin leer, sin menciones: un punto.
    Dot,
    /// Menciones sin leer.
    Count(u32),
}

/// (algo sin leer, menciones) → insignia.
pub fn badge(unread: bool, mentions: u32) -> Badge {
    if mentions > 0 {
        Badge::Count(mentions)
    } else if unread {
        Badge::Dot
    } else {
        Badge::None
    }
}

/// Título de la ventana: «(3) DisCol», «• DisCol» o «DisCol».
pub fn title(b: Badge) -> String {
    match b {
        Badge::None => "DisCol".into(),
        Badge::Dot => "• DisCol".into(),
        Badge::Count(n) => format!("({}) DisCol", n.min(999)),
    }
}

/// Texto dentro del punto: «1»…«9» o «9+»; vacío para el punto solo.
pub fn label(b: Badge) -> &'static str {
    const DIGITS: [&str; 10] = ["", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    match b {
        Badge::Count(n) if n > 9 => "9+",
        Badge::Count(n) => DIGITS[n as usize],
        _ => "",
    }
}

/// Descripción accesible del icono superpuesto.
pub fn description(b: Badge) -> String {
    match b {
        Badge::None => String::new(),
        Badge::Dot => t!("Mensajes sin leer").into(),
        Badge::Count(1) => t!("1 mención sin leer").into(),
        Badge::Count(n) => tf!("{} menciones sin leer", n),
    }
}

/// Lado del icono dibujado (Windows lo reduce al tamaño de icono pequeño).
const SIDE: usize = 32;

/// Cifras de 3×5 px (bit 2 = columna izquierda), filas de arriba abajo.
fn glyph(c: char) -> [u8; 5] {
    match c {
        '0' => [7, 5, 5, 5, 7],
        '1' => [2, 6, 2, 2, 7],
        '2' => [7, 1, 7, 4, 7],
        '3' => [7, 1, 7, 1, 7],
        '4' => [5, 5, 7, 1, 1],
        '5' => [7, 4, 7, 1, 7],
        '6' => [7, 4, 7, 5, 7],
        '7' => [7, 1, 1, 1, 1],
        '8' => [7, 5, 7, 5, 7],
        '9' => [7, 5, 7, 1, 7],
        '+' => [0, 2, 7, 2, 0],
        _ => [0; 5],
    }
}

/// BGRA de 32×32: círculo rojo con el texto en blanco (o un punto). Los
/// píxeles fuera del círculo quedan transparentes (alfa 0).
pub fn pixels(b: Badge) -> Vec<u8> {
    let mut px = vec![0u8; SIDE * SIDE * 4];
    let c = (SIDE as f32 - 1.0) / 2.0;
    // Punto solo: más pequeño, como el de Discord.
    let r = if b == Badge::Dot { 9.5 } else { 15.5 };
    for y in 0..SIDE {
        for x in 0..SIDE {
            let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2)).sqrt();
            if d <= r {
                let i = (y * SIDE + x) * 4;
                // #d83c3e en BGRA.
                px[i..i + 4].copy_from_slice(&[0x3e, 0x3c, 0xd8, 0xff]);
            }
        }
    }
    let text = label(b);
    if text.is_empty() {
        return px;
    }
    let n = text.chars().count();
    // Una cifra a escala 4 (12×20); dos a escala 3 con 2 px entre ellas.
    let (scale, gap) = if n == 1 { (4, 0) } else { (3, 2) };
    let width = n * 3 * scale + (n - 1) * gap;
    let x0 = (SIDE - width) / 2;
    let y0 = (SIDE - 5 * scale) / 2;
    for (k, ch) in text.chars().enumerate() {
        let gx = x0 + k * (3 * scale + gap);
        for (row, bits) in glyph(ch).iter().enumerate() {
            for col in 0..3 {
                if bits & (4 >> col) == 0 {
                    continue;
                }
                for dy in 0..scale {
                    for dx in 0..scale {
                        let (x, y) = (gx + col * scale + dx, y0 + row * scale + dy);
                        let i = (y * SIDE + x) * 4;
                        px[i..i + 4].copy_from_slice(&[0xff, 0xff, 0xff, 0xff]);
                    }
                }
            }
        }
    }
    px
}

thread_local! {
    /// Lo último aplicado (ventana, insignia), para no repetir llamadas.
    static APPLIED: Cell<Option<(isize, Badge)>> = const { Cell::new(None) };
    #[cfg(windows)]
    static LIST: RefCell<Option<win::TaskbarList>> = const { RefCell::new(None) };
}

/// Olvida lo aplicado: al volver de la bandeja el botón de la barra de
/// tareas es nuevo y hay que ponerlo otra vez.
pub fn forget() {
    APPLIED.with(|a| a.set(None));
}

/// Pone la insignia en el botón de `hwnd` si cambió.
pub fn apply(hwnd: isize, b: Badge) {
    if APPLIED.with(|a| a.get()) == Some((hwnd, b)) {
        return;
    }
    #[cfg(windows)]
    let ok = LIST.with(|l| {
        let mut l = l.borrow_mut();
        if l.is_none() {
            *l = win::TaskbarList::new();
        }
        l.as_ref().is_some_and(|list| list.set_overlay(hwnd, b))
    });
    #[cfg(not(windows))]
    let ok = true;
    if ok {
        APPLIED.with(|a| a.set(Some((hwnd, b))));
    }
}

#[cfg(windows)]
mod win {
    use super::{Badge, SIDE, description, pixels};
    use std::ffi::c_void;
    use windows_sys::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIcon, DestroyIcon};
    use windows_sys::core::GUID;

    const CLSID_TASKBAR_LIST: GUID = GUID::from_u128(0x56fdf344_fd6d_11d0_958a_006097c9a090);
    const IID_ITASKBAR_LIST3: GUID = GUID::from_u128(0xea1afb91_9e28_4b86_90e9_9e9f8a5eefaf);

    /// Tabla de `ITaskbarList3` hasta `SetOverlayIcon` (entrada 18).
    #[repr(C)]
    struct Vtbl {
        _query_interface: usize,
        _add_ref: usize,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        hr_init: unsafe extern "system" fn(*mut c_void) -> i32,
        // AddTab … ThumbBarSetImageList (entradas 4 a 17).
        _rest: [usize; 14],
        set_overlay_icon:
            unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *const u16) -> i32,
    }

    pub struct TaskbarList(*mut c_void);

    impl TaskbarList {
        pub fn new() -> Option<TaskbarList> {
            // SAFETY: COM en el hilo de la interfaz; si ya estaba iniciado
            // (winit lo hace) devuelve S_FALSE o RPC_E_CHANGED_MODE y COM
            // sigue usable. No se equilibra: vive lo que el proceso.
            unsafe {
                CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
            }
            let mut p: *mut c_void = std::ptr::null_mut();
            // SAFETY: GUIDs válidos y un puntero de salida.
            let hr = unsafe {
                CoCreateInstance(
                    &CLSID_TASKBAR_LIST,
                    std::ptr::null_mut(),
                    CLSCTX_INPROC_SERVER,
                    &IID_ITASKBAR_LIST3,
                    &mut p,
                )
            };
            if hr < 0 || p.is_null() {
                return None;
            }
            let list = TaskbarList(p);
            // SAFETY: `p` es un ITaskbarList3 vivo.
            if unsafe { (list.vtbl().hr_init)(p) } < 0 {
                return None;
            }
            Some(list)
        }

        fn vtbl(&self) -> &Vtbl {
            // SAFETY: un objeto COM empieza por el puntero a su tabla.
            unsafe { &**(self.0 as *const *const Vtbl) }
        }

        pub fn set_overlay(&self, hwnd: isize, b: Badge) -> bool {
            let icon = if b == Badge::None {
                std::ptr::null_mut()
            } else {
                let xor = pixels(b);
                // Máscara AND vacía: la transparencia la da el alfa.
                let and = [0u8; SIDE * SIDE / 8];
                // SAFETY: búferes de un icono de 32×32, 1 plano y 32 bpp.
                unsafe {
                    CreateIcon(
                        GetModuleHandleW(std::ptr::null()),
                        SIDE as i32,
                        SIDE as i32,
                        1,
                        32,
                        and.as_ptr(),
                        xor.as_ptr(),
                    )
                }
            };
            if b != Badge::None && icon.is_null() {
                return false;
            }
            let text: Vec<u16> = description(b).encode_utf16().chain(Some(0)).collect();
            // SAFETY: interfaz viva, ventana nativa de este proceso, icono
            // válido o nulo (quita la insignia) y texto terminado en NUL.
            let hr = unsafe {
                (self.vtbl().set_overlay_icon)(self.0, hwnd as *mut c_void, icon, text.as_ptr())
            };
            if !icon.is_null() {
                // La barra de tareas guarda su copia.
                // SAFETY: icono creado arriba y ya no usado.
                unsafe { DestroyIcon(icon) };
            }
            hr >= 0
        }
    }

    impl Drop for TaskbarList {
        fn drop(&mut self) {
            // SAFETY: suelta la referencia de CoCreateInstance.
            unsafe { (self.vtbl().release)(self.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_prefers_mentions_then_unread() {
        assert_eq!(badge(false, 0), Badge::None);
        assert_eq!(badge(true, 0), Badge::Dot);
        assert_eq!(badge(true, 3), Badge::Count(3));
        assert_eq!(badge(false, 2), Badge::Count(2));
    }

    #[test]
    fn titles_and_labels() {
        assert_eq!(title(Badge::None), "DisCol");
        assert_eq!(title(Badge::Dot), "• DisCol");
        assert_eq!(title(Badge::Count(3)), "(3) DisCol");
        assert_eq!(title(Badge::Count(5000)), "(999) DisCol");
        assert_eq!(label(Badge::Count(7)), "7");
        assert_eq!(label(Badge::Count(10)), "9+");
        assert_eq!(label(Badge::Dot), "");
        assert_eq!(description(Badge::Count(1)), "1 mención sin leer");
        assert_eq!(description(Badge::Count(4)), "4 menciones sin leer");
    }

    #[test]
    fn icon_is_a_red_disc_with_white_text_and_clear_corners() {
        for b in [
            Badge::Dot,
            Badge::Count(1),
            Badge::Count(8),
            Badge::Count(42),
        ] {
            let px = pixels(b);
            assert_eq!(px.len(), SIDE * SIDE * 4);
            // Esquina transparente.
            assert_eq!(&px[0..4], &[0, 0, 0, 0]);
            let white = px
                .chunks(4)
                .filter(|p| p == &[0xff, 0xff, 0xff, 0xff])
                .count();
            let red = px
                .chunks(4)
                .filter(|p| p == &[0x3e, 0x3c, 0xd8, 0xff])
                .count();
            assert!(red > 100, "{b:?}");
            if b == Badge::Dot {
                assert_eq!(white, 0);
            } else {
                assert!(white > 20, "{b:?}: {white}");
            }
        }
    }
}
