//! Vídeo del chat. Cada orden confirma la lectura del fotograma anterior.
//! El ayudante alterna los dos planos RGB. Solo se tocan las páginas usadas.
use std::{
    io,
    os::windows::io::{FromRawHandle, OwnedHandle},
};
use windows_sys::Win32::{Foundation::*, System::Memory::*};
pub const SLOT: usize = 1280 * 720 * 3;
pub const MAX_URL: usize = 4096;
pub const END: u32 = u32::MAX;
pub type Packet = [u8; 16];

pub fn pack(fields: [u32; 4]) -> Packet {
    let mut p = [0; 16];
    for (b, f) in p.as_chunks_mut::<4>().0.iter_mut().zip(fields) {
        b.copy_from_slice(&f.to_le_bytes());
    }
    p
}
pub fn unpack(p: Packet) -> [u32; 4] {
    std::array::from_fn(|i| u32::from_le_bytes(p[i * 4..i * 4 + 4].try_into().unwrap()))
}
pub fn valid_url(url: &str) -> bool {
    let Some((host, _)) = url.strip_prefix("https://").and_then(|s| s.split_once('/')) else {
        return false;
    };
    url.len() <= MAX_URL
        && !host.is_empty()
        && !host.contains(['@', '?', '#', '%'])
        && !url
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
}

pub struct Planes {
    _file: OwnedHandle,
    base: MEMORY_MAPPED_VIEW_ADDRESS,
}
impl Planes {
    pub fn open(key: u128, create: bool) -> io::Result<Self> {
        let name: Vec<u16> = format!("Local\\DisColPlay{key:032x}\0")
            .encode_utf16()
            .collect();
        // SAFETY: nombre terminado en cero, sin archivo en disco ni herencia.
        let raw = unsafe {
            if create {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    std::ptr::null(),
                    PAGE_READWRITE,
                    0,
                    (2 * SLOT) as u32,
                    name.as_ptr(),
                )
            } else {
                OpenFileMappingW(FILE_MAP_WRITE, 0, name.as_ptr())
            }
        };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: handle nuevo válido, con un solo propietario.
        let file = unsafe { OwnedHandle::from_raw_handle(raw) };
        // SAFETY: consulta inmediata del resultado de CreateFileMappingW.
        if create && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        // SAFETY: el tamaño está acotado y el handle permanece abierto.
        let base = unsafe { MapViewOfFile(raw, FILE_MAP_WRITE, 0, 0, 2 * SLOT) };
        if base.Value.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { _file: file, base })
    }
    /// El emisor no vuelve a escribir hasta recibir la próxima orden.
    pub fn pixels(&mut self, slot: usize, n: usize) -> &mut [u8] {
        assert!(slot < 2 && n <= SLOT);
        // SAFETY: plano dentro de la vista, acceso exclusivo por turno del pipe.
        unsafe { std::slice::from_raw_parts_mut(self.base.Value.cast::<u8>().add(slot * SLOT), n) }
    }
}
impl Drop for Planes {
    fn drop(&mut self) {
        // SAFETY: vista válida, ya no se prestan píxeles.
        unsafe {
            UnmapViewOfFile(self.base);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn play_wire_roundtrip() {
        let p = [400, 300, END, 123];
        assert_eq!(unpack(pack(p)), p);
        assert!(!valid_url("http://cdn.discordapp.com/x.mp4"));
        assert!(!valid_url("https://foo@bar/x"));
        assert!(valid_url("https://host/x?key=1"));
        let key = u128::from(std::process::id());
        let mut a = Planes::open(key, true).unwrap();
        let mut b = Planes::open(key, false).unwrap();
        a.pixels(1, 3).copy_from_slice(&[4, 5, 6]);
        assert_eq!(b.pixels(1, 3), [4, 5, 6]);
        assert_eq!(b.pixels(0, 3), [0; 3]);
    }
}
