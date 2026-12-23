//! RTCP reducido para vídeo.

/// El llamador programa el envío de RR mientras recibe vídeo.
pub const REPORT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Nack {
    pub pid: u16,
    pub blp: u16,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Rtcp {
    Pli {
        sender: u32,
        media: u32,
    },
    Nack {
        sender: u32,
        media: u32,
        entries: Vec<Nack>,
    },
    ReceiverReport {
        sender: u32,
    },
}

pub fn pli(sender: u32, media: u32) -> [u8; 12] {
    let mut p = [0x81, 206, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0];
    p[4..8].copy_from_slice(&sender.to_be_bytes());
    p[8..].copy_from_slice(&media.to_be_bytes());
    p
}

/// RFC 4585. Cada PID va seguido por una máscara de los 16 paquetes siguientes.
pub fn nack(sender: u32, media: u32, entries: &[Nack]) -> Option<Vec<u8>> {
    let words = u16::try_from(entries.len()).ok()?.checked_add(2)?;
    if entries.is_empty() {
        return None;
    }
    let mut p = Vec::with_capacity(12 + 4 * entries.len());
    p.extend_from_slice(&[0x81, 205]);
    p.extend_from_slice(&words.to_be_bytes());
    p.extend_from_slice(&sender.to_be_bytes());
    p.extend_from_slice(&media.to_be_bytes());
    for entry in entries {
        p.extend_from_slice(&entry.pid.to_be_bytes());
        p.extend_from_slice(&entry.blp.to_be_bytes());
    }
    Some(p)
}

/// RR sin bloques de estadísticas (RC = 0).
pub fn receiver_report(sender: u32) -> [u8; 8] {
    let mut p = [0x80, 201, 0, 1, 0, 0, 0, 0];
    p[4..].copy_from_slice(&sender.to_be_bytes());
    p
}

pub fn is_rtcp(packet: &[u8]) -> bool {
    matches!(packet, [flags, 200..=206, ..] if flags >> 6 == 2)
}

fn split(packet: &[u8]) -> Option<(&[u8], &[u8])> {
    if !is_rtcp(packet) {
        return None;
    }
    let [_, _, hi, lo] = *packet.first_chunk::<4>()?;
    let len = (usize::from(u16::from_be_bytes([hi, lo])) + 1) * 4;
    packet.split_at_checked(len)
}

pub(crate) fn valid_datagram(mut packet: &[u8]) -> bool {
    if packet.len() < 8 {
        return false;
    }
    while !packet.is_empty() {
        let Some((p, rest)) = split(packet) else {
            return false;
        };
        if p.len() < 8 {
            return false;
        }
        packet = rest;
    }
    true
}

/// Fracción perdida en el bloque de nuestro SSRC de un RR o SR autenticado.
pub fn report_loss(mut packet: &[u8], ssrc: u32) -> Option<u32> {
    while !packet.is_empty() {
        let (p, rest) = split(packet)?;
        packet = rest;
        let offset = match p[1] {
            200 => 28,
            201 => 8,
            _ => continue,
        };
        for block in p
            .get(offset..)?
            .as_chunks::<24>()
            .0
            .iter()
            .take((p[0] & 31) as usize)
        {
            if block[..4] == ssrc.to_be_bytes() {
                return Some((u32::from(block[4]) * 1000 + 128) / 256);
            }
        }
    }
    None
}

#[test]
fn report_by_source() {
    let mut rr = [0u8; 32];
    rr[..4].copy_from_slice(&[129, 201, 0, 7]);
    rr[11] = 7;
    rr[12] = 32;
    assert_eq!(report_loss(&rr, 7), Some(125));
    assert_eq!(report_loss(&rr, 8), None);
    assert_eq!(report_loss(&rr[..24], 7), None);
}

// Tras split la longitud es múltiplo de cuatro. Un NACK necesita una entrada.
fn feedback_media(p: &[u8]) -> Option<u32> {
    match (*p.first_chunk::<2>()?, p.len()) {
        ([0x81, 206], 12) | ([0x81, 205], 16..) => Some(u32::from_be_bytes(*p[8..].first_chunk()?)),
        // FIR (RFC 5104): el flujo va en la entrada, no en la cabecera.
        ([0x84, 206], 20..) if (p.len() - 12).is_multiple_of(8) => {
            Some(u32::from_be_bytes(*p[12..].first_chunk()?))
        }
        _ => None,
    }
}

/// Un único paquete RTCP ya autenticado y sin relleno. Rechaza NACK de
/// más de 64 entradas antes de reservar memoria.
pub fn parse(packet: &[u8]) -> Option<Rtcp> {
    let (p, []) = split(packet)? else {
        return None;
    };
    let sender = u32::from_be_bytes(*p.get(4..)?.first_chunk()?);
    if p[..2] == [0x80, 201] && p.len() == 8 {
        return Some(Rtcp::ReceiverReport { sender });
    }
    let media = feedback_media(p)?;
    if p[1] == 206 {
        // FIR pide lo mismo que PLI.
        return Some(Rtcp::Pli { sender, media });
    }
    if p.len() > 12 + 4 * MAX_NACK_LOSSES {
        return None;
    }
    let entries = p[12..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|e| Nack {
            pid: u16::from_be_bytes([e[0], e[1]]),
            blp: u16::from_be_bytes([e[2], e[3]]),
        })
        .collect();
    Some(Rtcp::Nack {
        sender,
        media,
        entries,
    })
}

/// Notificar al auxiliar una sola vez por datagrama, también en RTCP compuesto.
pub fn requests_keyframe(mut packet: &[u8], ssrc: u32) -> bool {
    let mut requested = false;
    while !packet.is_empty() {
        let Some((p, rest)) = split(packet) else {
            return false;
        };
        if !requested && let Some(media) = feedback_media(p) {
            // Un FIR puede pedir un IDR a más de un emisor en el mismo bloque.
            requested = media == ssrc
                || (p[0] == 0x84
                    && p[20..]
                        .as_chunks::<8>()
                        .0
                        .iter()
                        .any(|e| e[..4] == ssrc.to_be_bytes()));
        }
        packet = rest;
    }
    requested
}

/// Máximo de secuencias expandidas por datagrama, incluyendo las que ya
/// no están en la caché RTX y las que se repiten dentro de un RTCP compuesto.
pub const MAX_NACK_LOSSES: usize = 64;

/// Visita hasta [`MAX_NACK_LOSSES`] pérdidas del flujo `ssrc` en los primeros
/// 64 bloques de un datagrama compuesto.
pub fn nacked(packet: &[u8], ssrc: u32, mut lost: impl FnMut(u16)) {
    nacked_while(packet, ssrc, |seq| {
        lost(seq);
        true
    });
}

/// Como [`nacked`]. Devolver false al agotar el presupuesto RTX o cancelar
/// la emisión. La decisión de pedir IDR sigue en [`requests_keyframe`].
pub fn nacked_while(mut packet: &[u8], ssrc: u32, mut lost: impl FnMut(u16) -> bool) {
    let mut remaining = MAX_NACK_LOSSES;
    // Limitar también la búsqueda entre bloques de otros flujos.
    for _ in 0..64 {
        let Some((p, rest)) = split(packet) else {
            return;
        };
        if p[1] == 205 && feedback_media(p) == Some(ssrc) {
            for e in p[12..].as_chunks::<4>().0 {
                let pid = u16::from_be_bytes([e[0], e[1]]);
                let blp = u16::from_be_bytes([e[2], e[3]]);
                let mut mask = (u32::from(blp) << 1) | 1;
                while mask != 0 {
                    let offset = mask.trailing_zeros() as u16;
                    remaining -= 1;
                    if !lost(pid.wrapping_add(offset)) || remaining == 0 {
                        return;
                    }
                    mask &= mask - 1;
                }
            }
        }
        packet = rest;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excessive_nack_entries_do_not_allocate_or_hide_idr() {
        let packet = nack(1, 9, &[Nack { pid: 3, blp: 0 }; 65]).unwrap();
        assert!(parse(&packet).is_none());
        assert!(requests_keyframe(&packet, 9));
        let mut compound = receiver_report(1).repeat(64);
        compound.extend(packet);
        let mut visits = 0;
        nacked(&compound, 9, |_| visits += 1);
        assert_eq!(visits, 0);
        assert!(requests_keyframe(&compound, 9));
    }

    #[test]
    fn nack_budget_counts_expanded_losses_across_compound() {
        let request = nack(
            1,
            9,
            &[Nack {
                pid: 65535,
                blp: 0xffff,
            }; 3],
        )
        .unwrap();
        let mut packet = request.repeat(168);
        packet.extend(pli(1, 7));
        let mut lost = Vec::new();
        nacked(&packet, 9, |seq| lost.push(seq));
        assert_eq!(lost.len(), 64);
        assert_eq!(&lost[..3], &[65535, 0, 1]);
        lost.clear();
        nacked_while(&packet, 9, |seq| {
            lost.push(seq);
            lost.len() < 2
        });
        assert_eq!(lost, [65535, 0]);
        assert!(requests_keyframe(&packet, 7));
    }

    #[test]
    fn nack_pli_parse() {
        let p = [0x81, 206, 0, 2, 0, 0, 0, 7, 0, 0, 0, 9];
        assert_eq!(pli(7, 9), p);
        assert_eq!(
            parse(&p),
            Some(Rtcp::Pli {
                sender: 7,
                media: 9
            })
        );
        let n = [
            0x81, 205, 0, 4, 0, 0, 0, 7, 0, 0, 0, 9, 0xff, 0xff, 0, 3, 0, 17, 0x80, 0,
        ];
        let entries = [
            Nack { pid: 65535, blp: 3 },
            Nack {
                pid: 17,
                blp: 0x8000,
            },
        ];
        assert_eq!(nack(7, 9, &entries).unwrap(), n);
        assert_eq!(
            parse(&n),
            Some(Rtcp::Nack {
                sender: 7,
                media: 9,
                entries: entries.to_vec()
            })
        );
        assert!(nack(7, 9, &[]).is_none());
        for packet in [&p[..], &n[..]] {
            assert!(requests_keyframe(packet, 9));
            assert!(!requests_keyframe(packet, 8));
            for i in 0..packet.len() {
                assert!(parse(&packet[..i]).is_none());
                assert!(!requests_keyframe(&packet[..i], 9));
            }
            let mut bad = packet.to_vec();
            bad[0] = 0x82;
            assert!(parse(&bad).is_none());
            assert!(!requests_keyframe(&bad, 9));
            // Intercambiar los tipos deja un NACK vacío o un PLI demasiado largo.
            bad.copy_from_slice(packet);
            bad[1] = if bad[1] == 205 { 206 } else { 205 };
            assert!(!requests_keyframe(&bad, 9));
        }
        assert!(parse(&[0x81, 205, 0, 2, 0, 0, 0, 7, 0, 0, 0, 9]).is_none());
    }

    #[test]
    fn fir_checks_all_complete_entries() {
        let mut fir = [
            0x84, 206, 0, 6, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 9, 1, 0, 0, 0, 0, 0, 0, 8, 2, 0, 0, 0,
        ];
        assert!(requests_keyframe(&fir, 9));
        assert!(requests_keyframe(&fir, 8));
        assert!(!requests_keyframe(&fir, 7));
        fir[3] = 5;
        assert!(!requests_keyframe(&fir[..24], 9));
        assert!(parse(&fir[..24]).is_none());
    }

    #[test]
    fn fir_also_asks_for_a_keyframe() {
        let fir = [
            0x84, 206, 0, 4, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 9, 1, 0, 0, 0,
        ];
        assert!(requests_keyframe(&fir, 9));
        assert!(!requests_keyframe(&fir, 8));
        assert!(!requests_keyframe(&fir[..16], 9));
    }

    #[test]
    fn minimal_rr_and_compound_feedback() {
        let rr = [0x80, 201, 0, 1, 0, 0, 0, 7];
        assert_eq!(receiver_report(7), rr);
        assert_eq!(parse(&rr), Some(Rtcp::ReceiverReport { sender: 7 }));
        assert!(!requests_keyframe(&rr, 9));
        let mut compound = rr.to_vec();
        compound.extend_from_slice(&[0x81, 206, 0, 2, 0, 0, 0, 7, 0, 0, 0, 9]);
        assert!(requests_keyframe(&compound, 9));
        compound.extend_from_slice(&rr);
        compound.pop();
        assert!(!requests_keyframe(&compound, 9));
    }

    #[test]
    fn nacked_lists_pid_and_mask_in_compound() {
        let mut compound = receiver_report(1).to_vec();
        compound.extend(
            nack(
                1,
                9,
                &[Nack {
                    pid: 65535,
                    blp: 0b101,
                }],
            )
            .unwrap(),
        );
        compound.extend(nack(1, 8, &[Nack { pid: 3, blp: 0 }]).unwrap());
        let mut lost = Vec::new();
        nacked(&compound, 9, |s| lost.push(s));
        assert_eq!(lost, [65535, 0, 2]);
        lost.clear();
        nacked(&pli(1, 9), 9, |s| lost.push(s));
        nacked(&compound[..10], 9, |s| lost.push(s));
        assert!(lost.is_empty());
    }
}
