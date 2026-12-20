//! Protocolo del modo de decodificación (`--source decode`). Rust puro: la
//! app lo incluye con `#[path]`, igual que `ipc.rs`.
//!
//! Cada mensaje: `[longitud u32 LE][tipo u8][ancho u16 LE][alto u16 LE][datos]`.
//! La longitud cuenta el tipo, las dimensiones y los datos (no el prefijo).
//! - App → auxiliar, [`AU`]: una unidad de acceso H.264 Annex B ya descifrada
//!   (DAVE) y el tamaño del panel en píxeles físicos.
//! - Auxiliar → app, [`PICTURE`]: una imagen RGB24 compacta ya escalada al
//!   panel (ancho × alto × 3 bytes). La app no ve nunca la resolución real.
//! - Auxiliar → app, [`KEYFRAME`]: el decodificador perdió la referencia y
//!   necesita un IDR (la app manda un PLI).
//! - Auxiliar → app, [`READY`]: el decodificador abrió; `ancho` = 1 si es por
//!   hardware (DXVA) y 0 si es por software.
use std::io::{ErrorKind::InvalidData, Result};

pub const HEADER: usize = 5;
/// Igual que el reensamblador RTP de la app.
pub const MAX_AU: usize = 1024 * 1024;
/// La imagen más grande que se devuelve: 1920 × 1080 (el panel a pantalla
/// completa). Las fuentes 2K o 4K se reducen en el auxiliar.
pub const MAX_W: u16 = 1920;
pub const MAX_H: u16 = 1080;
pub const MAX_PICTURE: usize = MAX_W as usize * MAX_H as usize * 3;
pub const MAX_BODY: usize = HEADER + MAX_PICTURE;

pub const AU: u8 = 1;
pub const PICTURE: u8 = 2;
pub const KEYFRAME: u8 = 3;
pub const READY: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub kind: u8,
    pub w: u16,
    pub h: u16,
    /// Bytes de datos que siguen a la cabecera.
    pub len: usize,
}

impl Header {
    /// Valida el prefijo y la cabecera antes de reservar o leer los datos.
    pub fn parse(prefix: [u8; 4], head: [u8; HEADER]) -> Result<Self> {
        let body = u32::from_le_bytes(prefix) as usize;
        if !(HEADER..=MAX_BODY).contains(&body) {
            return Err(InvalidData.into());
        }
        let header = Self {
            kind: head[0],
            w: u16::from_le_bytes([head[1], head[2]]),
            h: u16::from_le_bytes([head[3], head[4]]),
            len: body - HEADER,
        };
        header.validate()?;
        Ok(header)
    }

    fn validate(&self) -> Result<()> {
        let sized = (1..=MAX_W).contains(&self.w) && (1..=MAX_H).contains(&self.h);
        let ok = match self.kind {
            AU => sized && (1..=MAX_AU).contains(&self.len),
            PICTURE => sized && self.len == usize::from(self.w) * usize::from(self.h) * 3,
            KEYFRAME | READY => self.len == 0,
            _ => false,
        };
        if ok { Ok(()) } else { Err(InvalidData.into()) }
    }

    /// Los nueve bytes que preceden a los datos.
    pub fn encode(&self) -> Result<[u8; 4 + HEADER]> {
        self.validate()?;
        let mut out = [0; 4 + HEADER];
        out[..4].copy_from_slice(&((HEADER + self.len) as u32).to_le_bytes());
        out[4] = self.kind;
        out[5..7].copy_from_slice(&self.w.to_le_bytes());
        out[7..9].copy_from_slice(&self.h.to_le_bytes());
        Ok(out)
    }
}

/// El tamaño de la imagen que cabe en `panel` sin deformarse, como mucho
/// [`MAX_W`] × [`MAX_H`] y nunca mayor que la fuente.
pub fn fit((w, h): (u32, u32), panel: (u16, u16)) -> (u16, u16) {
    let max_w = u32::from(panel.0.clamp(1, MAX_W));
    let max_h = u32::from(panel.1.clamp(1, MAX_H));
    let (w, h) = (w.max(1), h.max(1));
    let (tw, th) = if w <= max_w && h <= max_h {
        (w, h)
    } else if u64::from(w) * u64::from(max_h) >= u64::from(h) * u64::from(max_w) {
        (
            max_w,
            ((u64::from(h) * u64::from(max_w) + u64::from(w) / 2) / u64::from(w)) as u32,
        )
    } else {
        (
            ((u64::from(w) * u64::from(max_h) + u64::from(h) / 2) / u64::from(h)) as u32,
            max_h,
        )
    };
    (tw.clamp(1, max_w) as u16, th.clamp(1, max_h) as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(h: Header) -> Result<Header> {
        let wire = h.encode()?;
        Header::parse(wire[..4].try_into().unwrap(), wire[4..].try_into().unwrap())
    }

    #[test]
    fn dipc_header_roundtrip_and_limits() {
        let au = Header {
            kind: AU,
            w: 1280,
            h: 720,
            len: 10,
        };
        assert_eq!(roundtrip(au).unwrap(), au);
        let pic = Header {
            kind: PICTURE,
            w: 4,
            h: 2,
            len: 24,
        };
        assert_eq!(roundtrip(pic).unwrap(), pic);
        for bad in [
            Header { len: 23, ..pic },
            Header { w: 0, ..pic },
            Header { len: 0, ..au },
            Header {
                len: MAX_AU + 1,
                ..au
            },
            Header { w: MAX_W + 1, ..au },
            Header { kind: 9, ..au },
            Header {
                kind: KEYFRAME,
                w: 1,
                h: 1,
                len: 1,
            },
        ] {
            assert!(bad.encode().is_err(), "{bad:?}");
        }
        // Un prefijo enorme se rechaza antes de reservar nada.
        assert!(Header::parse(u32::MAX.to_le_bytes(), [AU, 1, 0, 1, 0]).is_err());
        assert!(Header::parse(4u32.to_le_bytes(), [AU, 1, 0, 1, 0]).is_err());
    }

    #[test]
    fn dipc_fit_keeps_aspect_and_caps() {
        assert_eq!(fit((2560, 1440), (1280, 720)), (1280, 720));
        assert_eq!(fit((2560, 1440), (4000, 4000)), (1920, 1080));
        assert_eq!(fit((640, 360), (1280, 720)), (640, 360));
        assert_eq!(fit((1920, 1080), (800, 800)), (800, 450));
        assert_eq!(fit((1080, 1920), (800, 800)), (450, 800));
        assert_eq!(fit((0, 0), (0, 0)), (1, 1));
    }
}
