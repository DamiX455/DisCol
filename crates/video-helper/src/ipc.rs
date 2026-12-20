//! Una trama por unidad de acceso. La longitud excluye los cuatro bytes del prefijo.
use std::io::{ErrorKind::InvalidData, Result};

pub const MAX_LEN: usize = 1024 * 1024;
const HEADER: usize = 5;
pub(crate) const MAX_PAYLOAD: usize = MAX_LEN - HEADER;
pub const KEYFRAME: u8 = 1;
pub const END: u8 = 2;
/// 20 ms de PCM estéreo de 16 bits a 48 kHz; `ts` en muestras.
pub const AUDIO: u8 = 4;
pub const AUDIO_LEN: usize = 48_000 / 50 * 4;
/// Un aviso de un byte ([`Note`]).
pub const NOTE: u8 = 8;

/// Lo que el auxiliar cuenta a la app sin dejar de emitir.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Note {
    /// Ya se captura la fuente nueva.
    Switched = 1,
    /// La fuente nueva no se pudo abrir: sigue la anterior.
    Kept = 2,
    /// El audio no se pudo abrir o se cortó; el vídeo sigue.
    AudioFailed = 3,
    /// La imagen lleva varios segundos casi toda en negro.
    Black = 4,
    /// La ventana pide a Windows que no se capture.
    Hidden = 5,
    /// Windows no permitió quitar el borde amarillo.
    Border = 6,
}

impl TryFrom<u8> for Note {
    type Error = std::io::Error;

    fn try_from(value: u8) -> Result<Self> {
        Ok(match value {
            1 => Self::Switched,
            2 => Self::Kept,
            3 => Self::AudioFailed,
            4 => Self::Black,
            5 => Self::Hidden,
            6 => Self::Border,
            _ => return Err(InvalidData.into()),
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    pub flags: u8,
    pub ts: u32,
    pub data: &'a [u8],
}

/// Validar antes de reservar memoria, incluso al leer por partes.
pub fn body_len(prefix: [u8; 4]) -> Result<usize> {
    let n = u32::from_le_bytes(prefix) as usize;
    if !(HEADER..=MAX_LEN).contains(&n) {
        return Err(InvalidData.into());
    }
    Ok(n)
}

impl<'a> Frame<'a> {
    pub fn end(ts: u32) -> Self {
        Self {
            flags: END,
            ts,
            data: &[],
        }
    }

    fn validate(&self) -> Result<()> {
        match self.flags {
            END if self.data.is_empty() => Ok(()),
            AUDIO if self.data.len() == AUDIO_LEN => Ok(()),
            NOTE if self.data.len() == 1 => Note::try_from(self.data[0]).map(drop),
            0 | KEYFRAME if (1..=MAX_PAYLOAD).contains(&self.data.len()) => Ok(()),
            _ => Err(InvalidData.into()),
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let n = HEADER + self.data.len();
        let mut out = Vec::with_capacity(n + 4);
        out.extend_from_slice(&(n as u32).to_le_bytes());
        out.push(self.flags);
        out.extend_from_slice(&self.ts.to_le_bytes());
        out.extend_from_slice(self.data);
        Ok(out)
    }

    pub fn decode(wire: &'a [u8]) -> Result<Self> {
        let (prefix, body) = wire.split_first_chunk::<4>().ok_or(InvalidData)?;
        if body_len(*prefix)? != body.len() {
            return Err(InvalidData.into());
        }
        let frame = Self {
            flags: body[0],
            ts: u32::from_le_bytes([body[1], body[2], body[3], body[4]]),
            data: &body[HEADER..],
        };
        frame.validate()?;
        Ok(frame)
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Keyframe = 1,
    Stop = 2,
    TogglePause = 3,
    /// Le siguen los [`Order::LEN`] bytes de una fuente y su calidad.
    Source = 4,
    AudioOn = 5,
    AudioOff = 6,
}

/// Fuente y calidad nuevas para una emisión en marcha (orden 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Order {
    /// Ventana (HWND y PID) o pantalla (un punto suyo).
    pub window: bool,
    pub a: i64,
    pub b: i64,
    pub size: (u32, u32),
    pub fps: u32,
    pub kbps: u32,
}

impl Order {
    pub const LEN: usize = 33;

    pub fn encode(&self) -> [u8; Self::LEN] {
        let mut out = [0; Self::LEN];
        out[0] = u8::from(self.window);
        out[1..9].copy_from_slice(&self.a.to_le_bytes());
        out[9..17].copy_from_slice(&self.b.to_le_bytes());
        for (i, v) in [self.size.0, self.size.1, self.fps, self.kbps]
            .into_iter()
            .enumerate()
        {
            out[17 + 4 * i..21 + 4 * i].copy_from_slice(&v.to_le_bytes());
        }
        out
    }

    pub fn decode(b: &[u8; Self::LEN]) -> Self {
        let long = |i: usize| i64::from_le_bytes(std::array::from_fn(|n| b[i + n]));
        let int = |i: usize| u32::from_le_bytes(std::array::from_fn(|n| b[i + n]));
        Self {
            window: b[0] != 0,
            a: long(1),
            b: long(9),
            size: (int(17), int(21)),
            fps: int(25),
            kbps: int(29),
        }
    }
}

impl TryFrom<u8> for Command {
    type Error = std::io::Error;

    fn try_from(value: u8) -> Result<Self> {
        match value {
            1 => Ok(Self::Keyframe),
            2 => Ok(Self::Stop),
            3 => Ok(Self::TogglePause),
            4 => Ok(Self::Source),
            5 => Ok(Self::AudioOn),
            6 => Ok(Self::AudioOff),
            _ => Err(InvalidData.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_frame_roundtrip() {
        let frame = Frame {
            flags: KEYFRAME,
            ts: 0x89abcdef,
            data: &[0, 0, 0, 1, 0x65, 0xb8],
        };
        let wire = frame.encode().unwrap();
        assert_eq!(
            wire,
            [
                11, 0, 0, 0, 1, 0xef, 0xcd, 0xab, 0x89, 0, 0, 0, 1, 0x65, 0xb8
            ]
        );
        assert_eq!(Frame::decode(&wire).unwrap(), frame);
        for n in 0..wire.len() {
            assert!(Frame::decode(&wire[..n]).is_err());
        }
        assert_eq!(
            Frame::end(3000).encode().unwrap(),
            [5, 0, 0, 0, 2, 184, 11, 0, 0]
        );
        assert!(Frame::decode(&[5, 0, 0, 0, 3, 0, 0, 0, 0]).is_err());
    }

    #[test]
    fn ipc_rejects_over_1mib() {
        assert_eq!(body_len(1_048_576u32.to_le_bytes()).unwrap(), 1_048_576);
        assert!(body_len(1_048_577u32.to_le_bytes()).is_err());
    }

    #[test]
    fn ipc_rejects_oversized() {
        let bytes = vec![0; MAX_LEN - 4];
        assert!(
            Frame {
                flags: 0,
                ts: 0,
                data: &bytes
            }
            .encode()
            .is_err()
        );
        let max = Frame {
            flags: 0,
            ts: 0,
            data: &bytes[1..],
        }
        .encode()
        .unwrap();
        assert!(Frame::decode(&max).is_ok());
        for len in [0u32, 4, MAX_LEN as u32 + 1, u32::MAX] {
            assert!(body_len(len.to_le_bytes()).is_err());
        }
    }

    #[test]
    fn ipc_commands() {
        for (op, cmd) in [
            (1, Command::Keyframe),
            (2, Command::Stop),
            (3, Command::TogglePause),
            (4, Command::Source),
            (5, Command::AudioOn),
            (6, Command::AudioOff),
        ] {
            assert_eq!(Command::try_from(op).unwrap(), cmd);
            assert_eq!(cmd as u8, op);
        }
        assert!(Command::try_from(0).is_err());
        assert!(Command::try_from(7).is_err());
    }

    #[test]
    fn order_roundtrip() {
        let order = Order {
            window: true,
            a: -1920,
            b: i64::MAX,
            size: (2560, 1440),
            fps: 120,
            kbps: 20_000,
        };
        assert_eq!(Order::decode(&order.encode()), order);
    }

    #[test]
    fn audio_and_notes_have_fixed_sizes() {
        let frame = |flags, data| Frame { flags, ts: 9, data }.encode();
        let pcm = [0; AUDIO_LEN];
        let wire = frame(AUDIO, &pcm[..]).unwrap();
        assert_eq!(Frame::decode(&wire).unwrap().data.len(), AUDIO_LEN);
        assert!(frame(AUDIO, &pcm[1..]).is_err());
        assert!(frame(NOTE, &[Note::Black as u8]).is_ok());
        assert!(frame(NOTE, &[0]).is_err());
        assert!(frame(NOTE, &[]).is_err());
    }
}
