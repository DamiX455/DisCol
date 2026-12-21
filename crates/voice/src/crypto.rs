//! Cifrado de transporte rtpsize. La carga puede estar ya cifrada por DAVE.

use std::fmt;

use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{AeadInPlace, KeyInit, Nonce};
use chacha20poly1305::XChaCha20Poly1305;
use zeroize::Zeroizing;

use crate::rtp::{self, RtpHeader};
use crate::{
    protocol::VideoSsrc,
    rtcp,
    video_rtp::{self, VideoPacket},
};

const TAG_LEN: usize = 16;
const SUFFIX_LEN: usize = 4;

// Al soltar el transporte, RustCrypto borra la clave XChaCha o las subclaves
// AES con zeroize. Solo el estado AES necesita una reserva al crear la sesión.
enum Cipher {
    Aes(Box<Aes256Gcm>),
    XChaCha(XChaCha20Poly1305),
}

/// Conservar el transporte al reanudar la sesión. Crear otro exige clave nueva.
pub struct Transport {
    cipher: Cipher,
    next_nonce: Option<u32>,
}

impl fmt::Debug for Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transport").finish_non_exhaustive()
    }
}

// El sufijo va al principio del nonce de 12 o 24 bytes. El resto es cero.
fn nonce<C: AeadInPlace>(suffix: &[u8; SUFFIX_LEN]) -> Nonce<C> {
    let mut value = Nonce::<C>::default();
    value[..SUFFIX_LEN].copy_from_slice(suffix);
    value
}

impl Transport {
    /// Usa el modo y la clave de Session Description. Rechaza modos desconocidos.
    pub fn new(mode: impl AsRef<str>, key: impl Into<Zeroizing<[u8; 32]>>) -> Option<Self> {
        let key = key.into();
        let cipher = match mode.as_ref() {
            "aead_aes256_gcm_rtpsize" => Cipher::Aes(Box::new(Aes256Gcm::new((&*key).into()))),
            "aead_xchacha20_poly1305_rtpsize" => {
                Cipher::XChaCha(XChaCha20Poly1305::new((&*key).into()))
            }
            _ => return None,
        };
        Some(Self {
            cipher,
            next_nonce: Some(1),
        })
    }

    /// Escribe cabecera, carga cifrada, etiqueta y contador en orden de red.
    /// Devuelve None y vacía la salida si falta audio o se agotaron los nonces.
    pub fn seal(&mut self, header: RtpHeader, payload: &[u8], out: &mut Vec<u8>) -> Option<()> {
        out.clear();
        if payload.is_empty() {
            return None;
        }
        self.seal_parts(&header.to_bytes(), &[], payload, out)
    }

    // Un solo contador para todos los tipos de paquete con la misma clave.
    fn seal_parts(
        &mut self,
        aad: &[u8],
        extension: &[u8],
        payload: &[u8],
        out: &mut Vec<u8>,
    ) -> Option<()> {
        let counter = self.next_nonce?;
        let suffix = counter.to_be_bytes();
        out.try_reserve(aad.len() + extension.len() + payload.len() + TAG_LEN + SUFFIX_LEN)
            .ok()?;
        out.extend_from_slice(aad);
        out.extend_from_slice(extension);
        out.extend_from_slice(payload);

        // Secuencia 1..=MAX, 0. Después de cero se requiere una clave nueva.
        self.next_nonce = (counter != 0).then_some(counter.wrapping_add(1));
        let body = &mut out[aad.len()..];
        let tag = match &self.cipher {
            Cipher::Aes(c) => c.encrypt_in_place_detached(&nonce::<Aes256Gcm>(&suffix), aad, body),
            Cipher::XChaCha(c) => {
                c.encrypt_in_place_detached(&nonce::<XChaCha20Poly1305>(&suffix), aad, body)
            }
        };
        let Ok(tag) = tag else {
            out.clear();
            return None;
        };
        out.extend_from_slice(&tag);
        out.extend_from_slice(&suffix);
        Some(())
    }

    /// RTCP rtpsize autentica en claro los primeros 8 bytes, incluido el SSRC.
    pub fn seal_rtcp(&mut self, plain: &[u8], out: &mut Vec<u8>) -> Option<()> {
        out.clear();
        if !rtcp::valid_datagram(plain) {
            return None;
        }
        self.seal_parts(&plain[..8], &[], &plain[8..], out)
    }

    /// Devuelve el datagrama RTCP entero, listo para rtcp::parse.
    pub fn open_rtcp(&self, packet: &[u8], out: &mut Vec<u8>) -> Option<()> {
        out.clear();
        if !rtcp::is_rtcp(packet) {
            return None;
        }
        let (aad, body) = packet.split_at_checked(8)?;
        self.open_parts(aad, body, out)?;
        out.splice(..0, aad.iter().copied());
        if !rtcp::valid_datagram(out) {
            out.clear();
            return None;
        }
        Some(())
    }

    pub fn seal_video(&mut self, packet: VideoPacket<'_>, out: &mut Vec<u8>) -> Option<()> {
        self.seal_video_as(video_rtp::Codec::H264, packet, out)
    }
    pub fn seal_video_as(
        &mut self,
        codec: video_rtp::Codec,
        packet: VideoPacket<'_>,
        out: &mut Vec<u8>,
    ) -> Option<()> {
        out.clear();
        if packet.payload.is_empty() || packet.payload.len() > video_rtp::PAYLOAD {
            return None;
        }
        let mut aad = [0; 16];
        aad[..12].copy_from_slice(&packet.header.to_bytes());
        aad[0] |= 0x10;
        aad[1] = (codec.pt()) | (u8::from(packet.marker) << 7);
        aad[12..].copy_from_slice(&[0xbe, 0xde, 0, 1]);
        // Playout-delay, ID 6 de UDP, mínimo y máximo cero. Va cifrado.
        self.seal_parts(&aad, &[0x62, 0, 0, 0], packet.payload, out)
    }

    /// RFC 4588. Reenvía un paquete ya enviado por el flujo RTX: `rtx` lleva
    /// el SSRC y la secuencia de retransmisión, y la carga empieza por la
    /// secuencia original (OSN). Conserva el marcador y el timestamp.
    pub fn seal_video_rtx(
        &mut self,
        packet: VideoPacket<'_>,
        rtx: RtpHeader,
        out: &mut Vec<u8>,
    ) -> Option<()> {
        self.seal_video_rtx_as(video_rtp::Codec::H264, packet, rtx, out)
    }
    pub fn seal_video_rtx_as(
        &mut self,
        codec: video_rtp::Codec,
        packet: VideoPacket<'_>,
        rtx: RtpHeader,
        out: &mut Vec<u8>,
    ) -> Option<()> {
        out.clear();
        if packet.payload.is_empty() || packet.payload.len() > video_rtp::PAYLOAD {
            return None;
        }
        let mut aad = [0; 16];
        let header = RtpHeader {
            ts: packet.header.ts,
            ..rtx
        };
        aad[..12].copy_from_slice(&header.to_bytes());
        aad[0] |= 0x10;
        aad[1] = (codec.pt() + 1) | (u8::from(packet.marker) << 7);
        aad[12..].copy_from_slice(&[0xbe, 0xde, 0, 1]);
        let [hi, lo] = packet.header.seq.to_be_bytes();
        // Playout-delay y, ya dentro de la carga cifrada, el OSN.
        self.seal_parts(&aad, &[0x62, 0, 0, 0, hi, lo], packet.payload, out)
    }

    /// Aceptar únicamente el flujo enfocado. RTX vuelve al mismo depacketizer
    /// con el SSRC y la secuencia originales, una vez autenticado el OSN.
    pub fn open_video<'a>(
        &self,
        packet: &[u8],
        stream: VideoSsrc,
        out: &'a mut Vec<u8>,
    ) -> Option<VideoPacket<'a>> {
        self.open_video_turned(packet, stream, out, &mut None)
    }

    /// Como [`Self::open_video`]; si el paquete trae la orientación de la
    /// cámara, la deja en `turn` (cuartos de vuelta a la derecha).
    pub fn open_video_turned<'a>(
        &self,
        packet: &[u8],
        stream: VideoSsrc,
        out: &'a mut Vec<u8>,
        turn: &mut Option<u8>,
    ) -> Option<VideoPacket<'a>> {
        out.clear();
        let parsed = rtp::split(packet)?;
        let rtx = match parsed.aad[1] & 0x7f {
            rtp::H264 if parsed.header.ssrc == stream.ssrc => false,
            rtp::RTX if Some(parsed.header.ssrc) == stream.rtx_ssrc => true,
            _ => return None,
        };
        self.open_with_extension(&parsed, out)?;
        if let Some(at) = parsed.aad.len().checked_sub(4)
            && parsed.extension_len > 0
            && let Some(quarter) =
                rtp::orientation(&parsed.aad[at..at + 2], &out[..parsed.extension_len])
        {
            *turn = Some(quarter);
        }
        out.drain(..parsed.extension_len);
        if rtx && out.len() <= 2 {
            out.clear();
            return None;
        }
        let packet = VideoPacket {
            header: parsed.header,
            marker: parsed.aad[1] & 0x80 != 0,
            payload: out,
        };
        if rtx {
            video_rtp::rtx_unwrap(packet, stream)
        } else {
            Some(packet)
        }
    }

    /// Autentica y devuelve solo el audio en `out`. Para filtrar por SSRC usa
    /// [`Self::open_known`]. Cualquier rechazo deja la salida vacía.
    pub fn open(&self, packet: &[u8], out: &mut Vec<u8>) -> Option<RtpHeader> {
        self.open_known(packet, out, |_| true)
    }

    /// Consulta el mapa del llamador antes de copiar o descifrar. El SSRC de
    /// la consulta aún no está autenticado y no debe crear participantes.
    pub fn open_known(
        &self,
        packet: &[u8],
        out: &mut Vec<u8>,
        known: impl FnOnce(u32) -> bool,
    ) -> Option<RtpHeader> {
        out.clear();
        let parsed = rtp::split(packet)?;
        if parsed.aad[1] & 0x7f != rtp::OPUS || !known(parsed.header.ssrc) {
            return None;
        }
        self.open_payload(&parsed, out)?;
        Some(parsed.header)
    }

    fn open_parts(&self, aad: &[u8], body: &[u8], out: &mut Vec<u8>) -> Option<()> {
        let (encrypted, suffix) = body.split_last_chunk::<SUFFIX_LEN>()?;
        let (ciphertext, tag) = encrypted.split_last_chunk::<TAG_LEN>()?;
        out.try_reserve(ciphertext.len()).ok()?;
        out.extend_from_slice(ciphertext);
        let auth = match &self.cipher {
            Cipher::Aes(c) => {
                c.decrypt_in_place_detached(&nonce::<Aes256Gcm>(suffix), aad, out, tag.into())
            }
            Cipher::XChaCha(c) => c.decrypt_in_place_detached(
                &nonce::<XChaCha20Poly1305>(suffix),
                aad,
                out,
                tag.into(),
            ),
        };
        if auth.is_err() {
            out.clear();
            return None;
        }
        Some(())
    }

    fn open_payload(&self, parsed: &rtp::Packet<'_>, out: &mut Vec<u8>) -> Option<()> {
        self.open_with_extension(parsed, out)?;
        out.drain(..parsed.extension_len);
        Some(())
    }

    /// Deja en `out` los datos de la extensión seguidos de la carga.
    fn open_with_extension(&self, parsed: &rtp::Packet<'_>, out: &mut Vec<u8>) -> Option<()> {
        if parsed.body.len() <= parsed.extension_len + TAG_LEN + SUFFIX_LEN {
            return None;
        }
        self.open_parts(parsed.aad, parsed.body, out)?;
        // La longitud del relleno también está cifrada. Debe quedar carga útil.
        if parsed.padded {
            let padding = usize::from(*out.last()?);
            if padding == 0 || padding >= out.len() - parsed.extension_len {
                out.clear();
                return None;
            }
            out.truncate(out.len() - padding);
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AES: &str = "aead_aes256_gcm_rtpsize";
    const XCHACHA: &str = "aead_xchacha20_poly1305_rtpsize";
    const HEADER: RtpHeader = RtpHeader {
        seq: 0x1234,
        ts: 0x10203,
        ssrc: 0x1122_3344,
    };
    const KEY: [u8; 32] = [0x42; 32];
    const FRAME: &[u8] = &[0xf8, 0xff, 0xfe];

    #[test]
    fn rtcp_rtpsize_and_shared_counter() {
        for mode in [AES, XCHACHA] {
            let mut tx = Transport::new(mode, KEY).unwrap();
            let mut packet = Vec::new();
            let mut out = Vec::new();
            tx.seal(HEADER, FRAME, &mut packet).unwrap();
            let pli = rtcp::pli(123, 456);
            let rr = rtcp::receiver_report(123);
            let nack = rtcp::nack(123, 456, &[rtcp::Nack { pid: 7, blp: 9 }]).unwrap();
            for (n, plain) in [(2, &pli[..]), (3, &rr[..]), (4, &nack[..])] {
                tx.seal_rtcp(plain, &mut packet).unwrap();
                assert_eq!(&packet[..8], &plain[..8]);
                assert_eq!(packet.len(), plain.len() + 20);
                assert_eq!(packet.last_chunk::<4>().unwrap(), &[0, 0, 0, n]);
                if plain.len() > 8 {
                    assert_ne!(&packet[8..plain.len()], &plain[8..]);
                }
                assert!(tx.open(&packet, &mut out).is_none());
                tx.open_rtcp(&packet, &mut out).unwrap();
                assert_eq!(out, plain);
                for i in 0..packet.len() {
                    packet[i] ^= 1;
                    assert!(tx.open_rtcp(&packet, &mut out).is_none());
                    assert!(out.is_empty());
                    packet[i] ^= 1;
                }
            }
            assert!(tx.seal_rtcp(&pli[..8], &mut packet).is_none());
            assert!(packet.is_empty());
        }
    }

    #[test]
    fn sealed_rtx_returns_the_original_packet() {
        let mut tx = Transport::new(AES, KEY).unwrap();
        let stream = VideoSsrc {
            ssrc: 9,
            rtx_ssrc: Some(10),
        };
        let original = VideoPacket {
            header: RtpHeader {
                ssrc: 9,
                ts: 3000,
                seq: 41,
            },
            marker: true,
            payload: &[0x65, 1, 2, 3],
        };
        let rtx = RtpHeader {
            ssrc: 10,
            ts: 0,
            seq: 7,
        };
        let mut wire = Vec::new();
        let mut data = Vec::new();
        tx.seal_video_rtx(original, rtx, &mut wire).unwrap();
        assert_eq!(wire[1], 0x80 | rtp::RTX);
        let back = tx.open_video(&wire, stream, &mut data).unwrap();
        assert_eq!(back.header, original.header);
        assert!(back.marker);
        assert_eq!(back.payload, original.payload);
        // Otro flujo no la acepta.
        let other = VideoSsrc {
            ssrc: 9,
            rtx_ssrc: Some(11),
        };
        assert!(tx.open_video(&wire, other, &mut data).is_none());
    }

    #[test]
    fn video_orientation_is_read_from_the_encrypted_extension() {
        let mut tx = Transport::new(AES, KEY).unwrap();
        let stream = VideoSsrc {
            ssrc: 9,
            rtx_ssrc: None,
        };
        let mut aad = [0; 16];
        aad[..12].copy_from_slice(
            &RtpHeader {
                ssrc: 9,
                ts: 1,
                seq: 1,
            }
            .to_bytes(),
        );
        aad[0] |= 0x10;
        aad[1] = rtp::H264 | 0x80;
        aad[12..].copy_from_slice(&[0xbe, 0xde, 0, 1]);
        let (mut wire, mut data, mut turn) = (Vec::new(), Vec::new(), None);
        tx.seal_parts(&aad, &[0x40, 1, 0, 0], &[0x65, 7], &mut wire)
            .unwrap();
        let packet = tx
            .open_video_turned(&wire, stream, &mut data, &mut turn)
            .unwrap();
        assert_eq!(packet.payload, [0x65, 7]);
        assert_eq!(turn, Some(1));
    }

    #[test]
    fn authenticated_rtx_uses_the_original_sequence() {
        let mut tx = Transport::new(XCHACHA, KEY).unwrap();
        let stream = VideoSsrc {
            ssrc: 9,
            rtx_ssrc: Some(19),
        };
        let mut rx = video_rtp::Depacketizer::new(7, 9);
        let mut wire = Vec::new();
        let mut data = Vec::new();
        for (seq, marker) in [(1, false), (3, true)] {
            let packet = VideoPacket {
                header: RtpHeader {
                    ssrc: 9,
                    ts: 10,
                    seq,
                },
                marker,
                payload: if marker {
                    &[0x7c, 0x45, 3]
                } else {
                    &[0x7c, 0x85, 1]
                },
            };
            tx.seal_video(packet, &mut wire).unwrap();
            assert!(
                rx.push(tx.open_video(&wire, stream, &mut data).unwrap())
                    .is_none()
            );
        }
        let mut aad = RtpHeader {
            ssrc: 19,
            ts: 10,
            seq: 99,
        }
        .to_bytes();
        aad[1] = 102;
        wire.clear();
        tx.seal_parts(&aad, &[], &[0, 2, 0x7c, 5, 2], &mut wire)
            .unwrap();
        wire[12] ^= 1;
        assert!(tx.open_video(&wire, stream, &mut data).is_none());
        wire[12] ^= 1;
        let repaired = tx.open_video(&wire, stream, &mut data).unwrap();
        assert_eq!(rx.push(repaired).unwrap(), [0, 0, 0, 1, 0x65, 1, 2, 3]);
    }

    #[test]
    fn video_rtpsize() {
        for mode in [AES, XCHACHA] {
            let mut tx = Transport::new(mode, KEY).unwrap();
            let stream = VideoSsrc {
                ssrc: HEADER.ssrc,
                rtx_ssrc: Some(91),
            };
            let mut packet = Vec::new();
            let mut out = Vec::new();
            let payload = [0x65; 1160];
            tx.seal(HEADER, FRAME, &mut packet).unwrap();
            assert!(tx.open_video(&packet, stream, &mut out).is_none());
            let p = VideoPacket {
                header: HEADER,
                marker: true,
                payload: &payload,
            };
            tx.seal_video(p, &mut packet).unwrap();
            assert_eq!(packet.len(), 1200);
            assert_eq!(packet.last_chunk::<4>().unwrap(), &[0, 0, 0, 2]);
            assert_eq!(&packet[..2], &[0x90, 0x80 | 101]);
            assert_eq!(&packet[12..16], &[0xbe, 0xde, 0, 1]);
            assert_ne!(&packet[16..20], &[0x62, 0, 0, 0]);
            assert!(tx.open(&packet, &mut out).is_none());
            let opened = tx.open_video(&packet, stream, &mut out).unwrap();
            assert_eq!(opened.header, HEADER);
            assert!(opened.marker);
            assert_eq!(opened.payload, payload);
            for i in [1, 8, 12, 16, 20, 1199] {
                packet[i] ^= 1;
                assert!(tx.open_video(&packet, stream, &mut out).is_none());
                assert!(out.is_empty());
                packet[i] ^= 1;
            }
            assert!(
                tx.seal_video(
                    VideoPacket {
                        payload: &[0; 1161],
                        ..p
                    },
                    &mut packet
                )
                .is_none()
            );
            assert!(packet.is_empty());
        }
    }

    #[test]
    fn seal_open_roundtrip_both_modes() {
        let mut packet = Vec::with_capacity(256);
        let mut out = Vec::with_capacity(160);
        let buffers = (packet.as_ptr(), out.as_ptr());
        for mode in [AES, XCHACHA] {
            let mut tx = Transport::new(mode, KEY).unwrap();
            // Mismos tipos que entrega VoiceAction::SessionDescription.
            let negotiated = mode.to_owned();
            let rx = Transport::new(negotiated, Zeroizing::new(KEY)).unwrap();
            let other_mode = if mode == AES { XCHACHA } else { AES };
            let other = Transport::new(other_mode, KEY).unwrap();
            for (n, frame) in [(1, FRAME), (2, &[0x55; 160][..])] {
                tx.seal(HEADER, frame, &mut packet).unwrap();
                assert_eq!(
                    &packet[..12],
                    &[0x80, 120, 0x12, 0x34, 0, 1, 2, 3, 0x11, 0x22, 0x33, 0x44]
                );
                assert_eq!(packet.len(), 12 + frame.len() + 16 + 4);
                assert_eq!(&packet[packet.len() - 4..], &[0, 0, 0, n]);
                assert_ne!(&packet[12..12 + frame.len()], frame);
                assert_eq!(other.open(&packet, &mut out), None);
                assert_eq!(rx.open(&packet, &mut out), Some(HEADER));
                assert_eq!(out, frame);
                assert_eq!((packet.as_ptr(), out.as_ptr()), buffers);
            }
        }
        assert!(Transport::new("xsalsa20_poly1305", KEY).is_none());
    }

    #[test]
    fn tampered_packet_rejected() {
        for mode in [AES, XCHACHA] {
            let mut transport = Transport::new(mode, KEY).unwrap();
            let mut packet = Vec::new();
            let mut out = Vec::new();
            transport.seal(HEADER, FRAME, &mut packet).unwrap();
            for i in 0..packet.len() {
                out.push(1);
                packet[i] ^= 1;
                assert_eq!(transport.open(&packet, &mut out), None, "byte {i}");
                assert!(out.is_empty());
                packet[i] ^= 1;
            }
        }
    }

    #[test]
    fn rejects_short_packets() {
        let mut transport = Transport::new(AES, KEY).unwrap();
        let mut packet = Vec::new();
        let mut out = Vec::new();
        transport.seal(HEADER, &[1], &mut packet).unwrap();
        assert_eq!(transport.open(&packet, &mut out), Some(HEADER));
        for len in 0..packet.len() {
            assert_eq!(transport.open(&packet[..len], &mut out), None);
            assert!(out.is_empty());
        }
        assert!(transport.seal(HEADER, &[], &mut packet).is_none());
        assert!(packet.is_empty());
    }

    #[test]
    fn unknown_ssrc_ignored() {
        let mut transport = Transport::new(XCHACHA, KEY).unwrap();
        let mut packet = Vec::new();
        let mut out = vec![1];
        transport.seal(HEADER, FRAME, &mut packet).unwrap();
        assert_eq!(
            transport.open_known(&packet, &mut out, |ssrc| ssrc == 7),
            None
        );
        assert!(out.is_empty());
        assert_eq!(
            transport.open_known(&packet, &mut out, |ssrc| ssrc == HEADER.ssrc),
            Some(HEADER)
        );
        assert_eq!(out, FRAME);
    }

    #[test]
    fn key_not_in_debug() {
        for mode in [AES, XCHACHA] {
            let a = Transport::new(mode, KEY).unwrap();
            let b = Transport::new(mode, [0xa5; 32]).unwrap();
            assert!(format!("{a:?}") == format!("{b:?}"));
            assert!(format!("{a:#?}") == format!("{b:#?}"));
        }
    }

    #[test]
    fn nonce_counter_wraps() {
        let mut transport = Transport::new(AES, KEY).unwrap();
        let mut packet = Vec::new();
        let mut out = Vec::new();
        transport.next_nonce = Some(u32::MAX);
        for suffix in [[0xff; 4], [0; 4]] {
            transport.seal(HEADER, FRAME, &mut packet).unwrap();
            assert_eq!(&packet[packet.len() - 4..], &suffix);
            assert_eq!(transport.open(&packet, &mut out), Some(HEADER));
        }
        assert!(transport.seal(HEADER, FRAME, &mut packet).is_none());
        assert!(packet.is_empty());
    }

    #[test]
    fn opens_authenticated_extension_and_removes_padding() {
        // Vector independiente (Python cryptography, AESGCM). Nonce 01020304 + 8 ceros.
        // En claro tras descifrar: 10 80 00 00 | f8 ff fe | 00 02.
        let mut packet = [
            0xb1, 0xf8, 0x12, 0x34, 0, 1, 2, 3, 0x11, 0x22, 0x33, 0x44, 1, 2, 3, 4, 0xbe, 0xde, 0,
            1, 215, 47, 38, 129, 210, 161, 184, 167, 223, 164, 193, 165, 141, 57, 91, 218, 134, 56,
            238, 130, 228, 164, 220, 201, 206, 1, 2, 3, 4,
        ];
        let rx = Transport::new(AES, KEY).unwrap();
        let mut out = Vec::new();
        assert_eq!(rx.open(&packet, &mut out), Some(HEADER));
        assert_eq!(out, FRAME);
        for i in [12, 16, 19, 20] {
            packet[i] ^= 1;
            assert_eq!(rx.open(&packet, &mut out), None);
            assert!(out.is_empty());
            packet[i] ^= 1;
        }
    }

    #[test]
    fn rejects_authenticated_invalid_padding() {
        // Igual que el vector anterior, pero el relleno consumiría todo el audio.
        let packet = [
            0xb1, 0xf8, 0x12, 0x34, 0, 1, 2, 3, 0x11, 0x22, 0x33, 0x44, 1, 2, 3, 4, 0xbe, 0xde, 0,
            1, 162, 187, 97, 125, 247, 183, 153, 87, 188, 177, 72, 105, 116, 190, 96, 146, 124,
            194, 33, 119, 56, 32, 77, 142, 40, 1, 2, 3, 6,
        ];
        let rx = Transport::new(AES, KEY).unwrap();
        let mut out = vec![1];
        assert_eq!(rx.open(&packet, &mut out), None);
        assert!(out.is_empty());
    }
}
