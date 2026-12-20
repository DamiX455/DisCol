//! RTP v2 para Opus, H.264 y RTX de Discord.

pub const OPUS: u8 = 120;
pub const H264: u8 = 101;
pub const RTX: u8 = 102;
const HEADER_LEN: usize = 12;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RtpHeader {
    pub seq: u16,
    pub ts: u32,
    pub ssrc: u32,
}

impl RtpHeader {
    /// Audio saliente sin CSRC, relleno ni extensión.
    pub(crate) fn to_bytes(self) -> [u8; HEADER_LEN] {
        let mut bytes = [0; HEADER_LEN];
        bytes[..2].copy_from_slice(&[0x80, OPUS]);
        bytes[2..4].copy_from_slice(&self.seq.to_be_bytes());
        bytes[4..8].copy_from_slice(&self.ts.to_be_bytes());
        bytes[8..].copy_from_slice(&self.ssrc.to_be_bytes());
        bytes
    }
}

/// Devuelve los datos de extensión seguidos de la carga, sin autenticar.
/// En rtpsize ese bloque aún incluye la etiqueta y el contador.
pub fn parse_rtp(packet: &[u8]) -> Option<(RtpHeader, &[u8])> {
    let parsed = split(packet)?;
    Some((parsed.header, parsed.body))
}

pub(crate) struct Packet<'a> {
    pub header: RtpHeader,
    pub aad: &'a [u8],
    pub body: &'a [u8],
    pub extension_len: usize,
    pub padded: bool,
}

pub(crate) fn split(packet: &[u8]) -> Option<Packet<'_>> {
    let base = packet.first_chunk::<HEADER_LEN>()?;
    let flags = base[0];
    // La lista negociada excluye también RTCP (200–206).
    if flags >> 6 != 2 || !matches!(base[1] & 0x7f, OPUS | H264 | RTX) {
        return None;
    }
    let csrc = usize::from(flags & 0x0f);
    let extended = flags & 0x10 != 0;
    // Solo el preámbulo de la extensión (perfil y longitud) forma parte del AAD.
    let aad_len = HEADER_LEN + 4 * (csrc + usize::from(extended));
    let (aad, body) = packet.split_at_checked(aad_len)?;
    let extension_len = if extended {
        usize::from(u16::from_be_bytes(*aad.last_chunk::<2>()?)) * 4
    } else {
        0
    };
    if body.len() <= extension_len {
        return None;
    }
    Some(Packet {
        header: RtpHeader {
            seq: u16::from_be_bytes(base[2..4].try_into().ok()?),
            ts: u32::from_be_bytes(base[4..8].try_into().ok()?),
            ssrc: u32::from_be_bytes(base[8..12].try_into().ok()?),
        },
        aad,
        body,
        extension_len,
        padded: flags & 0x20 != 0,
    })
}

/// Giro de la cámara en cuartos de vuelta a la derecha, de la extensión
/// `urn:3gpp:video-orientation` (ID 4 en UDP). Los móviles la mandan en el
/// último paquete de cada IDR. `None` si este paquete no la lleva.
pub(crate) fn orientation(profile: &[u8], mut data: &[u8]) -> Option<u8> {
    const ID: u8 = 4;
    if profile != [0xbe, 0xde] {
        return None;
    }
    while let [head, rest @ ..] = data {
        match head >> 4 {
            0 => data = rest,
            15 => return None,
            id => {
                let value = rest.get(..usize::from(head & 15) + 1)?;
                if id == ID {
                    return Some(value[0] & 3);
                }
                data = &rest[value.len()..];
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtp_with_extension() {
        let mut packet = [
            0x92, 0xf8, 0x12, 0x34, 0, 1, 2, 3, 0x11, 0x22, 0x33, 0x44, 0, 0, 0, 7, 0, 0, 0,
            8, // dos CSRC
            0xbe, 0xde, 0, 1, // perfil y longitud en palabras
            0x10, 0x80, 0, 0, 0xf8, 0xff, 0xfe,
        ];
        let (header, body) = parse_rtp(&packet).unwrap();
        assert_eq!(
            header,
            RtpHeader {
                seq: 0x1234,
                ts: 0x10203,
                ssrc: 0x1122_3344
            }
        );
        assert_eq!(body, &[0x10, 0x80, 0, 0, 0xf8, 0xff, 0xfe]);
        for len in 0..=28 {
            assert_eq!(parse_rtp(&packet[..len]), None);
        }
        packet[22..24].fill(0xff);
        assert_eq!(parse_rtp(&packet), None);
        packet[0] = 0x8f;
        assert_eq!(parse_rtp(&packet), None);
        packet[0] = 0x40;
        assert_eq!(parse_rtp(&packet), None);
    }

    #[test]
    fn camera_orientation_extension() {
        let one = [0xbe, 0xde];
        assert_eq!(orientation(&one, &[0x62, 0, 0, 0]), None);
        assert_eq!(orientation(&one, &[0x62, 0, 0, 0, 0x40, 1, 0, 0]), Some(1));
        // Relleno antes; el bit de cámara trasera (8) no cuenta.
        assert_eq!(orientation(&one, &[0, 0, 0x40, 0x0b]), Some(3));
        // Otra forma de extensión, truncada o terminada antes.
        assert_eq!(orientation(&[0x10, 0], &[0x40, 1]), None);
        assert_eq!(orientation(&one, &[0x41, 1]), None);
        assert_eq!(orientation(&one, &[0xf0, 0x40, 1, 0]), None);
    }

    #[test]
    fn video_payloads_and_rtcp_feedback() {
        let mut packet = [0; 16];
        packet[0] = 0x80;
        for pt in [101, 102, 229, 230] {
            packet[1] = pt;
            assert!(parse_rtp(&packet).is_some());
        }
        for pt in 200..=206 {
            packet[1] = pt;
            assert!(crate::rtcp::is_rtcp(&packet));
            assert!(parse_rtp(&packet).is_none());
        }
    }

    #[test]
    fn rtcp_ignored() {
        let mut packet = [0; 48];
        packet[0] = 0x80;
        packet[1] = 120;
        assert!(parse_rtp(&packet).is_some());
        for pt in 72..=76 {
            for marker in [0, 0x80] {
                packet[1] = pt | marker;
                assert_eq!(parse_rtp(&packet), None);
            }
        }
    }
}
