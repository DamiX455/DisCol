//! Memoria para la imagen del fondo a tamaño de ventana (3 MB a 1920×1080,
//! 5,5 a 2560×1440), respaldada por un archivo temporal que se borra solo al
//! cerrarlo. Windows puede soltar esas páginas cuando haga falta RAM: no son
//! memoria privada de la app. Si no se puede, memoria normal.

pub struct Pages {
    #[cfg(windows)]
    view: Option<(View, std::fs::File)>,
    plain: Vec<u8>,
}

impl Pages {
    pub fn new(len: usize) -> Pages {
        #[cfg(windows)]
        let view = mapped(len).ok();
        #[cfg(windows)]
        let len = if view.is_some() { 0 } else { len };
        Pages {
            #[cfg(windows)]
            view,
            plain: vec![0; len],
        }
    }

    pub fn bytes(&mut self) -> &mut [u8] {
        #[cfg(windows)]
        if let Some((view, _)) = &mut self.view {
            // SAFETY: `view` son `len` bytes propios, escribibles y vivos
            // hasta su `drop`; el préstamo es exclusivo.
            return unsafe { std::slice::from_raw_parts_mut(view.at.cast(), view.len) };
        }
        &mut self.plain
    }
}

impl AsRef<[u8]> for Pages {
    fn as_ref(&self) -> &[u8] {
        #[cfg(windows)]
        if let Some((view, _)) = &self.view {
            // SAFETY: como en `bytes`; nadie más abre el archivo para escribir.
            return unsafe { std::slice::from_raw_parts(view.at.cast(), view.len) };
        }
        &self.plain
    }
}

#[cfg(windows)]
struct View {
    at: *mut std::ffi::c_void,
    len: usize,
}

// SAFETY: solo un puntero a memoria del proceso, con un dueño.
#[cfg(windows)]
unsafe impl Send for View {}

#[cfg(windows)]
impl Drop for View {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        // SAFETY: la vista que devolvió MapViewOfFile, una sola vez.
        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at }) };
    }
}

#[cfg(windows)]
fn mapped(len: usize) -> std::io::Result<(View, std::fs::File)> {
    use std::io::Error;
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE,
    };
    /// FILE_ATTRIBUTE_TEMPORARY: Windows evita escribirlo en el disco.
    const TEMPORARY: u32 = 0x100;
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!("discol-fondo-{}-{n}.tmp", std::process::id());
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(0)
        .attributes(TEMPORARY)
        .custom_flags(DELETE_ON_CLOSE)
        .open(std::env::temp_dir().join(name))?;
    file.set_len(len as u64)?;
    // SAFETY: un archivo abierto para leer y escribir, del tamaño pedido.
    let mapping = unsafe {
        CreateFileMappingW(
            file.as_raw_handle(),
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            0,
            std::ptr::null(),
        )
    };
    if mapping.is_null() {
        return Err(Error::last_os_error());
    }
    // SAFETY: el mapa recién creado, entero. La vista lo mantiene vivo.
    let at = unsafe { MapViewOfFile(mapping, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, len) }.Value;
    let error = Error::last_os_error();
    // SAFETY: el identificador de CreateFileMappingW, una vez.
    unsafe { CloseHandle(mapping) };
    if at.is_null() {
        return Err(error);
    }
    Ok((View { at, len }, file))
}

#[cfg(test)]
#[test]
fn keeps_what_is_written_and_leaves_no_file() {
    let mut p = Pages::new(300_000);
    #[cfg(windows)]
    assert!(p.view.is_some());
    p.bytes()[299_999] = 7;
    assert_eq!(p.as_ref()[299_999], 7);
    assert_eq!(p.as_ref().len(), 300_000);
    drop(p);
    let mine = format!("discol-fondo-{}-", std::process::id());
    // Otras pruebas del mismo proceso también los crean y los sueltan.
    let left = || {
        let files = std::fs::read_dir(std::env::temp_dir()).unwrap();
        files
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(&mine))
    };
    let start = std::time::Instant::now();
    while left() {
        assert!(start.elapsed().as_secs() < 20);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
