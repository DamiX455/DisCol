//! Las cámaras conectadas, para elegir una cuando hay varias.
//!
//! Se listan con el administrador de dispositivos de Windows, sin abrir
//! ninguna ni arrancar el auxiliar. La elegida se guarda como la huella de
//! su enlace (`ipc::camera_id`), que es lo que recibe el auxiliar.

use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(windows)]
use crate::share::camera_id;

/// 0: la primera que ofrezca Windows.
static CHOSEN: AtomicU64 = AtomicU64::new(0);

pub fn chosen() -> u64 {
    CHOSEN.load(Ordering::Relaxed)
}

pub fn choose(id: u64) {
    CHOSEN.store(id, Ordering::Relaxed);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Camera {
    pub id: u64,
    pub name: String,
}

/// Los textos separados por ceros de una lista de Windows.
fn strings(list: &[u16]) -> impl Iterator<Item = &[u16]> {
    list.split(|&c| c == 0).filter(|s| !s.is_empty())
}

#[cfg(not(windows))]
pub fn list() -> Vec<Camera> {
    Vec::new()
}

#[cfg(windows)]
pub fn list() -> Vec<Camera> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_Interface_List_SizeW,
        CM_Get_Device_Interface_ListW, CR_SUCCESS,
    };
    /// `KSCATEGORY_VIDEO_CAMERA`, la clase que también enumera el auxiliar.
    const VIDEO_CAMERA: windows_sys::core::GUID =
        windows_sys::core::GUID::from_u128(0xe532_3777_f976_4f5b_9b55_b946_99c4_6e44);
    let mut len = 0;
    // SAFETY: clase constante y una salida u32; sin identificador de equipo.
    let ok = unsafe {
        CM_Get_Device_Interface_List_SizeW(
            &mut len,
            &VIDEO_CAMERA,
            std::ptr::null(),
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    if ok != CR_SUCCESS || !(2..=64 * 1024).contains(&len) {
        return Vec::new();
    }
    let mut buf = vec![0u16; len as usize];
    // SAFETY: el búfer tiene los `len` caracteres que se declaran.
    let ok = unsafe {
        CM_Get_Device_Interface_ListW(
            &VIDEO_CAMERA,
            std::ptr::null(),
            buf.as_mut_ptr(),
            len,
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    if ok != CR_SUCCESS {
        return Vec::new();
    }
    strings(&buf)
        .enumerate()
        .map(|(i, link)| Camera {
            id: camera_id(link.iter().copied()),
            name: name_of(link).unwrap_or_else(|| tf!("Cámara {}", i + 1)),
        })
        .collect()
}

/// El nombre que enseña Windows del dispositivo de ese enlace.
#[cfg(windows)]
fn name_of(link: &[u16]) -> Option<String> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_DevNode_PropertyW, CM_Get_Device_Interface_PropertyW, CM_LOCATE_DEVNODE_NORMAL,
        CM_Locate_DevNodeW, CR_SUCCESS,
    };
    use windows_sys::Win32::Devices::Properties::{DEVPKEY_Device_InstanceId, DEVPKEY_NAME};
    let mut link = link.to_vec();
    link.push(0);
    let mut text = [0u16; 512];
    let (mut kind, mut size) = (0, size_of_val(&text) as u32);
    // SAFETY: enlace terminado en cero y búfer con su tamaño en bytes.
    let ok = unsafe {
        CM_Get_Device_Interface_PropertyW(
            link.as_ptr(),
            &DEVPKEY_Device_InstanceId,
            &mut kind,
            text.as_mut_ptr().cast(),
            &mut size,
            0,
        )
    };
    if ok != CR_SUCCESS {
        return None;
    }
    text[511] = 0;
    let mut node = 0;
    // SAFETY: identificador terminado en cero que acaba de dar Windows.
    let ok = unsafe { CM_Locate_DevNodeW(&mut node, text.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) };
    if ok != CR_SUCCESS {
        return None;
    }
    text.fill(0);
    size = size_of_val(&text) as u32;
    // SAFETY: nodo válido y el mismo búfer con su tamaño en bytes.
    let ok = unsafe {
        CM_Get_DevNode_PropertyW(
            node,
            &DEVPKEY_NAME,
            &mut kind,
            text.as_mut_ptr().cast(),
            &mut size,
            0,
        )
    };
    let name = (ok == CR_SUCCESS).then(|| strings(&text).next().map(String::from_utf16_lossy))?;
    name.filter(|n| !n.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_lists_are_split_on_zeros() {
        let list: Vec<u16> = "uno\0dos\0\0".encode_utf16().collect();
        let parts: Vec<String> = strings(&list).map(String::from_utf16_lossy).collect();
        assert_eq!(parts, ["uno", "dos"]);
        assert_eq!(strings(&[0, 0]).count(), 0);
    }

    /// Enumerar no falla ni repite, haya cámaras o no.
    #[test]
    fn listing_is_harmless() {
        let all = list();
        assert!(all.iter().all(|c| c.id != 0 && !c.name.is_empty()));
    }
}
