//! H.264 en RTP (RFC 6184, modo 1). Un receptor por SSRC enfocado.

use std::time::{Duration, Instant};

use crate::protocol::VideoSsrc;
use crate::{RtpHeader, rtcp};

pub const MAX_FRAME: usize = 1024 * 1024;
pub const MTU: usize = 1200;
// Cabecera RTP + BEDE y playout-delay + etiqueta AEAD + sufijo.
pub(crate) const PAYLOAD: usize = MTU - 12 - 8 - 16 - 4;
const START: &[u8] = &[0, 0, 0, 1];
const MAX_IN_FLIGHT: usize = 3;
const MAX_REORDER: u16 = 64;
const OLD_PACKET_LIMIT: u8 = 64;
const PLI_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone, Copy)]
pub struct VideoPacket<'a> {
    pub header: RtpHeader,
    pub marker: bool,
    pub payload: &'a [u8],
}

/// RFC 4588. Se conserva el marcador y el timestamp del paquete autenticado.
pub fn rtx_unwrap(packet: VideoPacket<'_>, stream: VideoSsrc) -> Option<VideoPacket<'_>> {
    if Some(packet.header.ssrc) != stream.rtx_ssrc {
        return None;
    }
    let (osn, payload) = packet.payload.split_first_chunk::<2>()?;
    if payload.is_empty() {
        return None;
    }
    Some(VideoPacket {
        header: RtpHeader {
            ssrc: stream.ssrc,
            seq: u16::from_be_bytes(*osn),
            ..packet.header
        },
        marker: packet.marker,
        payload,
    })
}

// Aceptar ambos prefijos Annex B. No recortar ceros ni el tráiler DAVE.
fn nals(mut frame: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        let data = frame
            .strip_prefix(START)
            .or_else(|| frame.strip_prefix(&[0, 0, 1]))?;
        let end = data
            .windows(3)
            .position(|w| w == [0, 0, 1])
            .map_or(data.len(), |i| {
                if i > 0 && data[i - 1] == 0 { i - 1 } else { i }
            });
        let (nal, rest) = data.split_at(end);
        frame = rest;
        Some(nal)
    })
}

fn valid_nal(nal: &[u8]) -> bool {
    nal.len() >= 2 && nal[0] & 0x80 == 0 && matches!(nal[0] & 31, 1..=23)
}

pub(crate) fn valid_frame(frame: &[u8]) -> bool {
    if frame.len() > MAX_FRAME {
        return false;
    }
    let mut size = 0;
    for nal in nals(frame) {
        size += START.len() + nal.len();
        if !valid_nal(nal) || size > MAX_FRAME {
            return false;
        }
    }
    size != 0
}

/// Cargas de envío de SELECT_PROTOCOL. La recepción sigue en H.264.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Codec {
    #[default]
    H264,
    Hevc,
    Av1,
}
impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Self::H264 => "H264",
            Self::Hevc => "H265",
            Self::Av1 => "AV1",
        }
    }
    pub fn pt(self) -> u8 {
        match self {
            Self::H264 => 101,
            Self::Hevc => 103,
            Self::Av1 => 105,
        }
    }
    pub fn negotiated(name: Option<&str>, available: u8) -> Option<Self> {
        match name {
            None => Some(Self::H264),
            Some(n) if n.eq_ignore_ascii_case("H264") => Some(Self::H264),
            Some(n)
                if available & 1 != 0
                    && (n.eq_ignore_ascii_case("H265") || n.eq_ignore_ascii_case("HEVC")) =>
            {
                Some(Self::Hevc)
            }
            Some(n) if available & 2 != 0 && n.eq_ignore_ascii_case("AV1") => Some(Self::Av1),
            _ => None,
        }
    }
    pub(crate) fn valid(self, frame: &[u8]) -> bool {
        if frame.is_empty() || frame.len() > MAX_FRAME {
            return false;
        }
        match self {
            Self::H264 => valid_frame(frame),
            Self::Hevc => {
                let mut units = nals(frame).peekable();
                units.peek().is_some()
                    && units.all(|n| {
                        n.len() >= 3 && n[0] & 128 == 0 && n[1] & 7 != 0 && (n[0] >> 1) < 48
                    })
            }
            Self::Av1 => {
                let mut rest = frame;
                let mut last = None;
                while !rest.is_empty() {
                    let Some((unit, tail)) = obu(rest) else {
                        return false;
                    };
                    let kind = (unit[0] >> 3) & 15;
                    if kind != 2 {
                        last = Some(kind);
                    }
                    rest = tail;
                }
                !matches!(last, None | Some(8 | 15))
            }
        }
    }
}

// Un OBU con tamaño LEB128, o el último sin tamaño (incluye el tráiler DAVE).
fn obu(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let h = *data.first()?;
    let mut pos = 1 + usize::from(h & 4 != 0);
    if h & 0x81 != 0 || data.len() <= pos {
        return None;
    }
    if h & 2 == 0 {
        return Some((data, &[]));
    }
    let mut size = 0usize;
    for shift in (0..28).step_by(7) {
        let b = *data.get(pos)?;
        pos += 1;
        size |= usize::from(b & 127) << shift;
        if b < 128 {
            return data.split_at_checked(pos + size);
        }
    }
    None
}

fn skip_delimiters(mut rest: &[u8]) -> Option<&[u8]> {
    while rest.first().is_some_and(|h| (h >> 3) & 15 == 2) {
        rest = obu(rest)?.1;
    }
    Some(rest)
}
pub fn packetize_as(
    codec: Codec,
    keyframe: bool,
    mut header: RtpHeader,
    frame: &[u8],
    mut emit: impl FnMut(VideoPacket<'_>) -> Option<()>,
) -> Option<u16> {
    if codec == Codec::H264 {
        return packetize(header, frame, emit);
    }
    if !codec.valid(frame) {
        return None;
    }
    let mut buf = [0u8; PAYLOAD];
    let mut send = |payload: &[u8], marker| {
        emit(VideoPacket {
            header,
            marker,
            payload,
        })?;
        header.seq = header.seq.wrapping_add(1);
        Some(())
    };
    if codec == Codec::Hevc {
        // RFC 7798, una NAL o FU sin DONL.
        let mut units = nals(frame).peekable();
        while let Some(nal) = units.next() {
            let last = units.peek().is_none();
            if nal.len() <= PAYLOAD {
                send(nal, last)?;
                continue;
            }
            buf[0] = (nal[0] & 0x81) | (49 << 1);
            buf[1] = nal[1];
            let chunks = nal[2..].chunks(PAYLOAD - 3);
            let count = chunks.len();
            for (i, part) in chunks.enumerate() {
                let end = i + 1 == count;
                buf[2] = ((nal[0] >> 1) & 63) | ((i == 0) as u8) << 7 | (end as u8) << 6;
                buf[3..3 + part.len()].copy_from_slice(part);
                send(&buf[..3 + part.len()], end && last)?;
            }
        }
    } else {
        // AV1 RTP, W=1. El receptor reconstruye los tamaños de los OBU intermedios.
        let mut rest = skip_delimiters(frame)?;
        let mut new_sequence = keyframe;
        while !rest.is_empty() {
            let (unit, tail) = obu(rest)?;
            let tail = skip_delimiters(tail)?;
            let h = unit[0];
            let head = 1 + usize::from(h & 4 != 0);
            let mut pos = head;
            if h & 2 != 0 {
                while unit[pos] & 128 != 0 {
                    pos += 1
                }
                pos += 1;
            }
            let mut first = true;
            loop {
                let start = if first { 1 + head } else { 1 };
                let n = (unit.len() - pos).min(PAYLOAD - start);
                let end = pos + n == unit.len();
                buf[0] = 0x10
                    | ((!first as u8) << 7)
                    | ((!end as u8) << 6)
                    | ((std::mem::take(&mut new_sequence) as u8) << 3);
                if first {
                    buf[1..start].copy_from_slice(&unit[..head]);
                    buf[1] &= !2;
                }
                buf[start..start + n].copy_from_slice(&unit[pos..pos + n]);
                send(&buf[..start + n], end && tail.is_empty())?;
                if end {
                    break;
                }
                first = false;
                pos += n;
            }
            rest = tail;
        }
    }
    Some(header.seq)
}

#[test]
fn av1_delimiters_and_sequence_bit() {
    for key in [false, true] {
        let mut flags = Vec::new();
        packetize_as(
            Codec::Av1,
            key,
            RtpHeader {
                seq: 0,
                ts: 0,
                ssrc: 1,
            },
            &[
                0x12, 0, 0x2a, 1, 9, 0x12, 0, 0x0a, 1, 8, 0x32, 1, 7, 0x12, 0,
            ],
            |p| {
                flags.push((p.payload[0] & 8, p.payload[1], p.marker));
                Some(())
            },
        )
        .unwrap();
        assert_eq!(
            flags,
            [
                (if key { 8 } else { 0 }, 0x28, false),
                (0, 8, false),
                (0, 0x30, true)
            ]
        );
    }
}
#[test]
fn negotiated_payloads_and_markers() {
    assert_eq!(Codec::negotiated(Some("AV1"), 1), None);
    assert_eq!(Codec::negotiated(None, 3), Some(Codec::H264));
    for (codec, prefix) in [
        (Codec::Hevc, &[0u8, 0, 0, 1, 38, 1][..]),
        (Codec::Av1, &[8][..]),
    ] {
        assert_eq!(Codec::negotiated(Some(codec.name()), 3), Some(codec));
        let mut f = prefix.to_vec();
        f.resize(1800, 7);
        let mut markers = Vec::new();
        packetize_as(
            codec,
            true,
            RtpHeader {
                seq: 1,
                ssrc: 2,
                ts: 3,
            },
            &f,
            |p| {
                assert!(p.payload.len() <= PAYLOAD);
                markers.push(p.marker);
                Some(())
            },
        )
        .unwrap();
        assert_eq!(markers, [false, true]);
    }
}

pub fn is_keyframe(frame: &[u8]) -> bool {
    nals(frame).any(|nal| valid_nal(nal) && nal[0] & 31 == 5)
}

/// Una AU Annex B, ya cifrada por DAVE. El llamador pone el tiempo a 90 kHz.
/// Emite cargas prestadas y devuelve la siguiente secuencia libre.
pub fn packetize(
    mut header: RtpHeader,
    frame: &[u8],
    mut emit: impl FnMut(VideoPacket<'_>) -> Option<()>,
) -> Option<u16> {
    if !valid_frame(frame) {
        return None;
    }
    let mut send = |payload: &[u8], marker| {
        emit(VideoPacket {
            header,
            marker,
            payload,
        })?;
        header.seq = header.seq.wrapping_add(1);
        Some(())
    };
    let mut buf = [0u8; PAYLOAD];
    let mut units = nals(frame).peekable();
    while let Some(nal) = units.next() {
        if nal[0] & 31 == 7
            && let Some(&pps) = units.peek()
            && pps[0] & 31 == 8
            && 5 + nal.len() + pps.len() <= PAYLOAD
        {
            buf[0] = (nal[0].max(pps[0]) & 0x60) | 24;
            let mut offset = 1;
            for unit in [nal, pps] {
                buf[offset..offset + 2].copy_from_slice(&(unit.len() as u16).to_be_bytes());
                offset += 2;
                buf[offset..offset + unit.len()].copy_from_slice(unit);
                offset += unit.len();
            }
            units.next();
            send(&buf[..offset], units.peek().is_none())?;
            continue;
        }
        let last = units.peek().is_none();
        if nal.len() <= PAYLOAD {
            send(nal, last)?;
            continue;
        }
        buf[0] = (nal[0] & 0x60) | 28;
        let chunks = nal[1..].chunks(PAYLOAD - 2);
        let count = chunks.len();
        for (i, chunk) in chunks.enumerate() {
            let end = i + 1 == count;
            buf[1] = (nal[0] & 31) | (u8::from(i == 0) << 7) | (u8::from(end) << 6);
            buf[2..2 + chunk.len()].copy_from_slice(chunk);
            send(&buf[..2 + chunk.len()], last && end)?;
        }
    }
    Some(header.seq)
}

struct Pending {
    seq: u16,
    marker: bool,
    payload: Box<[u8]>,
}

#[derive(Default)]
struct Frame {
    ts: u32,
    bytes: Vec<u8>,
    fu: Option<u8>,
    pending: Vec<Pending>,
    buffered: usize,
}

impl Frame {
    fn append(&mut self, bytes: &[u8]) -> Option<()> {
        let size = self.bytes.len().checked_add(bytes.len())?;
        if size > MAX_FRAME - self.buffered {
            return None;
        }
        if size > self.bytes.capacity() {
            let target = size.max(self.bytes.capacity() * 2).min(MAX_FRAME);
            self.bytes
                .try_reserve_exact(target - self.bytes.len())
                .ok()?;
        }
        self.bytes.extend_from_slice(bytes);
        Some(())
    }

    fn single(&mut self, nal: &[u8]) -> Option<()> {
        if !valid_nal(nal) {
            return None;
        }
        self.append(START)?;
        self.append(nal)
    }

    fn decode(&mut self, payload: &[u8], marker: bool) -> Option<()> {
        let (&indicator, mut rest) = payload.split_first()?;
        let kind = indicator & 31;
        if indicator & 0x80 != 0 || (kind != 28 && self.fu.is_some()) {
            return None;
        }
        match kind {
            1..=23 => self.single(payload)?,
            24 if !rest.is_empty() => {
                while !rest.is_empty() {
                    let (size, data) = rest.split_first_chunk::<2>()?;
                    let (nal, tail) =
                        data.split_at_checked(usize::from(u16::from_be_bytes(*size)))?;
                    self.single(nal)?;
                    rest = tail;
                }
            }
            28 => {
                let (&flags, chunk) = rest.split_first()?;
                let start = flags & 0x80 != 0;
                let end = flags & 0x40 != 0;
                let header = (indicator & 0x60) | (flags & 31);
                if chunk.is_empty() || start && end || !matches!(flags & 31, 1..=23) {
                    return None;
                }
                if start && self.fu.is_none() {
                    self.append(START)?;
                    self.append(&[header])?;
                    self.fu = Some(header);
                } else if start || self.fu != Some(header) {
                    return None;
                }
                self.append(chunk)?;
                if end {
                    self.fu = None;
                }
            }
            _ => return None,
        }
        if marker && self.fu.is_some() {
            return None;
        }
        Some(())
    }

    // La cola de reordenación cuenta contra el mismo MiB.
    fn buffer(&mut self, packet: VideoPacket<'_>) -> Option<()> {
        if packet.payload.is_empty()
            || packet.payload.len() > MAX_FRAME - self.bytes.len() - self.buffered
        {
            return None;
        }
        self.buffered += packet.payload.len();
        self.pending.push(Pending {
            seq: packet.header.seq,
            marker: packet.marker,
            payload: packet.payload.into(),
        });
        Some(())
    }
}

/// Por SSRC enfocado, hasta 3 fotogramas en curso × 1 MiB = 3 MiB de datos
/// de vídeo. Cada fotograma comparte su MiB con su cola de reordenación.
/// El cálculo excluye metadatos y capacidad sin usar de los búferes.
pub struct Depacketizer {
    sender: u32,
    media: u32,
    // Las secuencias pertenecen al SSRC. Una RTX puede cerrar el fotograma
    // anterior aunque ya se haya recibido el principio del siguiente.
    next_seq: Option<u16>,
    closed: Option<u32>,
    old_packets: u8,
    last_old_seq: u16,
    frames: Vec<Frame>,
    need_idr: bool,
    gap_pli: bool,
    last_pli: Option<Instant>,
    last_report: Duration,
}

impl Depacketizer {
    pub fn new(sender: u32, media: u32) -> Self {
        Self {
            sender,
            media,
            next_seq: None,
            closed: None,
            old_packets: 0,
            last_old_seq: 0,
            frames: Vec::new(),
            need_idr: true,
            gap_pli: false,
            last_pli: None,
            last_report: Duration::ZERO,
        }
    }

    fn close(&mut self, ts: u32) {
        self.closed = Some(ts);
        self.frames.retain(|f| (f.ts.wrapping_sub(ts) as i32) > 0);
    }

    fn discard(&mut self, ts: u32) {
        self.close(ts);
        self.need_idr = true;
    }

    fn note_old_packet(&mut self, seq: u16) {
        // Las copias de una misma RTX no indican un reinicio del emisor.
        if self.old_packets != 0 && seq == self.last_old_seq {
            return;
        }
        self.last_old_seq = seq;
        self.old_packets += 1;
        if self.old_packets == OLD_PACKET_LIMIT {
            // Reinicio del emisor con el mismo SSRC. Conservar los relojes RTCP.
            self.frames.clear();
            self.next_seq = None;
            self.closed = None;
            self.old_packets = 0;
            self.need_idr = true;
            self.gap_pli = false;
        }
    }

    fn has_pending(&self) -> bool {
        self.frames.iter().any(|f| !f.pending.is_empty())
    }

    // La secuencia es común a todas las AU. Incluso al saltar un marcador
    // o descartar una AU, retirar las cargas que ya no pueden consumirse.
    fn advance_past(&mut self, seq: u16) {
        let next = seq.wrapping_add(1);
        self.next_seq = Some(next);
        for frame in &mut self.frames {
            frame.pending.retain(|p| {
                if p.seq.wrapping_sub(next) <= MAX_REORDER {
                    return true;
                }
                frame.buffered -= p.payload.len();
                false
            });
        }
        if !self.has_pending() {
            self.gap_pli = false;
        }
    }

    fn decode(&mut self, i: usize, seq: u16, marker: bool, payload: &[u8]) -> Option<Vec<u8>> {
        self.advance_past(seq);
        let frame = &mut self.frames[i];
        let ts = frame.ts;
        if frame.decode(payload, marker).is_none() || (marker && !frame.pending.is_empty()) {
            self.discard(ts);
            return None;
        }
        if !marker {
            return None;
        }
        let bytes = std::mem::take(&mut frame.bytes);
        if i > 0 {
            self.need_idr = true;
        }
        self.close(ts);
        if self.need_idr {
            if !is_keyframe(&bytes) {
                return None;
            }
            self.need_idr = false;
            self.gap_pli = false;
        }
        Some(bytes)
    }

    /// Tras recibir un fotograma de push, drenar los demás que la misma
    /// retransmisión haya desbloqueado, hasta recibir None.
    pub fn take_ready(&mut self) -> Option<Vec<u8>> {
        loop {
            let next = self.next_seq?;
            let (i, j) =
                self.frames.iter().enumerate().find_map(|(i, f)| {
                    f.pending.iter().position(|p| p.seq == next).map(|j| (i, j))
                })?;
            let frame = &mut self.frames[i];
            let p = frame.pending.swap_remove(j);
            frame.buffered -= p.payload.len();
            if let Some(bytes) = self.decode(i, p.seq, p.marker, &p.payload) {
                return Some(bytes);
            }
        }
    }

    /// Solo acepta cargas autenticadas del flujo primario, incluidas las reparadas.
    /// Devuelve el fotograma completo para DAVE. Consultar take_pli tras cada push.
    pub fn push(&mut self, packet: VideoPacket<'_>) -> Option<Vec<u8>> {
        let RtpHeader { seq, ts, ssrc } = packet.header;
        if ssrc != self.media {
            return None;
        }
        let mut distance = seq.wrapping_sub(*self.next_seq.get_or_insert(seq));
        if (distance as i16) < 0 {
            self.note_old_packet(seq);
            return None;
        }
        if let Some(last) = self.closed
            && (ts.wrapping_sub(last) as i32) <= 0
        {
            // Consumir solo la continuación inmediata de una AU descartada.
            if distance == 0 {
                self.advance_past(seq);
            }
            if ts == last {
                self.old_packets = 0;
            } else {
                self.note_old_packet(seq);
            }
            return self.take_ready();
        }
        let before_window =
            self.frames.len() == MAX_IN_FLIGHT && (ts.wrapping_sub(self.frames[0].ts) as i32) < 0;
        if before_window {
            self.note_old_packet(seq);
            return None;
        }
        self.old_packets = 0;
        if distance > 0 {
            if self
                .frames
                .iter()
                .any(|f| f.pending.iter().any(|p| p.seq == seq))
            {
                return None;
            }
            // Si ya hay un marcador en cola y llegamos a otra AU, saltar
            // la incompleta por ese límite seguro, sin bloquear el próximo IDR.
            let boundary = self
                .frames
                .iter()
                .rev()
                .filter(|f| (ts.wrapping_sub(f.ts) as i32) > 0)
                .find_map(|f| {
                    f.pending
                        .iter()
                        .find(|p| p.marker && (seq.wrapping_sub(p.seq) as i16) > 0)
                        .map(|p| (f.ts, p.seq))
                });
            if let Some((old, end)) = boundary {
                self.discard(old);
                self.advance_past(end);
                distance = seq.wrapping_sub(end.wrapping_add(1));
            }
        }
        let i = if let Some(i) = self.frames.iter().position(|f| f.ts == ts) {
            i
        } else {
            if self.frames.len() == MAX_IN_FLIGHT {
                self.discard(self.frames[0].ts);
            }
            let i = self
                .frames
                .partition_point(|f| (ts.wrapping_sub(f.ts) as i32) > 0);
            self.frames.insert(
                i,
                Frame {
                    ts,
                    ..Frame::default()
                },
            );
            i
        };
        if distance > 0 {
            if !self.has_pending() {
                self.gap_pli = true;
            }
            let pending: usize = self.frames.iter().map(|f| f.pending.len()).sum();
            if distance > MAX_REORDER
                || pending >= usize::from(MAX_REORDER)
                || self.frames[i].buffer(packet).is_none()
            {
                self.discard(ts);
                self.advance_past(seq);
            }
            return self.take_ready();
        }
        self.decode(i, seq, packet.marker, packet.payload)
            .or_else(|| self.take_ready())
    }

    /// El decodificador o DAVE rechazaron un fotograma: descartar los
    /// dependientes hasta el próximo IDR y pedirlo con take_pli.
    pub fn request_keyframe(&mut self) {
        self.need_idr = true;
    }

    /// Consultar al enfocar y también sin tráfico. Un hueco reparable pide
    /// un PLI puntual. Mientras falte un IDR, repetir como máximo cada 500 ms.
    pub fn take_pli(&mut self, now: Instant) -> Option<[u8; 12]> {
        if !self.need_idr && !self.gap_pli {
            return None;
        }
        if self
            .last_pli
            .is_some_and(|last| now.saturating_duration_since(last) < PLI_INTERVAL)
        {
            return None;
        }
        self.gap_pli = false;
        self.last_pli = Some(now);
        Some(rtcp::pli(self.sender, self.media))
    }

    /// Tiempo transcurrido desde que se enfocó este flujo. El llamador cifra
    /// y envía como máximo un RR por intervalo, sin ráfagas tras una pausa.
    pub fn poll_report(&mut self, elapsed: Duration) -> Option<[u8; 8]> {
        if elapsed.saturating_sub(self.last_report) < rtcp::REPORT_INTERVAL {
            return None;
        }
        self.last_report = elapsed;
        Some(rtcp::receiver_report(self.sender))
    }
}

#[cfg(test)]
pub(crate) const FIXTURE: &[u8] =
    include_bytes!("../../../spikes/video/fixtures/cb-720p30-1s.h264");

#[cfg(test)]
pub(crate) fn fixture_frames() -> Vec<&'static [u8]> {
    // En este flujo x264 los P empiezan por 00 00 00 01 41. El IDR incluye SPS/PPS/SEI.
    let mut starts = vec![0];
    starts.extend(
        FIXTURE
            .windows(5)
            .enumerate()
            .filter_map(|(i, w)| (w == [0, 0, 0, 1, 0x41]).then_some(i)),
    );
    starts.push(FIXTURE.len());
    starts.windows(2).map(|p| &FIXTURE[p[0]..p[1]]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(seq: u16, ts: u32, marker: bool, payload: &[u8]) -> VideoPacket<'_> {
        VideoPacket {
            header: RtpHeader { seq, ts, ssrc: 9 },
            marker,
            payload,
        }
    }

    #[test]
    fn closed_progress_does_not_strand_pending_even_across_wrap() {
        let mut rx = Depacketizer::new(7, 9);
        rx.push(p(65533, 10, true, &[0x65, 1])).unwrap();
        for i in 0..128u16 {
            let seq = 65534u16.wrapping_add(2 * i);
            rx.push(p(seq.wrapping_add(1), 20, false, &[0x41, 1]));
            rx.push(p(seq, 10, false, &[0x41, 1]));
            rx.push(p(seq.wrapping_add(1), 10, false, &[0x41, 1]));
            let next = rx.next_seq.unwrap();
            let pending = rx.frames.iter().flat_map(|f| &f.pending);
            assert!(pending.clone().count() <= 64);
            assert!(
                pending
                    .clone()
                    .all(|p| p.seq.wrapping_sub(next) <= MAX_REORDER)
            );
            for frame in &rx.frames {
                assert_eq!(
                    frame.buffered,
                    frame.pending.iter().map(|p| p.payload.len()).sum::<usize>()
                );
            }
        }
    }

    #[test]
    fn forward_jump_purges_future_timestamp_with_stale_sequence() {
        let mut rx = Depacketizer::new(7, 9);
        rx.push(p(1, 10, true, &[0x65, 1])).unwrap();
        for seq in 3..=66 {
            assert!(rx.push(p(seq, 40, false, &[0x41, 3])).is_none());
        }
        assert_eq!(rx.frames[0].pending.len(), 64);
        assert!(rx.push(p(100, 20, false, &[0x41, 2])).is_none());
        assert!(!rx.has_pending());
        assert!(rx.frames.iter().all(|f| f.buffered == 0));
        assert_eq!(
            rx.push(p(101, 40, true, &[0x65, 4])),
            Some(vec![0, 0, 0, 1, 0x65, 4])
        );
    }

    #[test]
    fn closed_continuation_unlocks_complete_buffered_frame() {
        let mut rx = Depacketizer::new(7, 9);
        rx.push(p(1, 10, true, &[0x65, 1])).unwrap();
        assert!(rx.push(p(3, 20, true, &[0x41, 3])).is_none());
        assert_eq!(
            rx.push(p(2, 10, false, &[0x41, 2])),
            Some(vec![0, 0, 0, 1, 0x41, 3])
        );
    }

    #[test]
    fn first_p_frame_dropped_and_pli_requested() {
        let mut rx = Depacketizer::new(7, 9);
        let now = Instant::now();
        assert_eq!(rx.take_pli(now), Some(rtcp::pli(7, 9)));
        assert!(rx.push(p(1, 10, true, &[0x41, 1])).is_none());
        assert_eq!(
            rx.push(p(2, 11, true, &[0x65, 2])).unwrap(),
            [0, 0, 0, 1, 0x65, 2]
        );
        assert!(rx.push(p(3, 12, true, &[0x41, 3])).is_some());
        assert!(rx.take_pli(now + Duration::from_millis(500)).is_none());
    }

    #[test]
    fn pli_repeated_while_waiting_idr() {
        let mut rx = Depacketizer::new(7, 9);
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(rx.take_pli(start), Some(rtcp::pli(7, 9)));
        assert!(rx.push(p(1, 10, true, &[0x41, 1])).is_none());
        assert!(rx.take_pli(at(499)).is_none());
        assert_eq!(rx.take_pli(at(500)), Some(rtcp::pli(7, 9)));
        assert!(rx.take_pli(at(500)).is_none());
        // Ni otra pérdida adelanta el reintento ni una pausa acumula envíos.
        assert!(rx.push(p(2, 11, true, &[])).is_none());
        assert!(rx.take_pli(at(999)).is_none());
        assert_eq!(rx.take_pli(at(2100)), Some(rtcp::pli(7, 9)));
        assert!(rx.take_pli(at(2101)).is_none());
        assert!(rx.push(p(3, 12, true, &[0x65, 3])).is_some());
        assert!(rx.take_pli(at(2600)).is_none());
    }

    #[test]
    fn repaired_gap_cancels_deferred_pli() {
        let mut rx = Depacketizer::new(7, 9);
        let now = Instant::now();
        assert!(rx.take_pli(now).is_some());
        assert!(rx.push(p(1, 10, true, &[0x65, 1])).is_some());
        assert!(rx.push(p(3, 12, true, &[0x41, 3])).is_none());
        assert!(rx.take_pli(now + Duration::from_millis(499)).is_none());
        assert!(rx.push(p(2, 11, true, &[0x41, 2])).is_some());
        assert!(rx.take_ready().is_some());
        assert!(rx.take_pli(now + Duration::from_millis(500)).is_none());
    }

    #[test]
    fn discarded_frame_stays_closed_after_many_fragments() {
        let mut rx = Depacketizer::new(7, 9);
        assert!(rx.push(p(1, 10, false, &[])).is_none());
        // La secuencia avanza y el timestamp sigue en la misma AU descartada.
        for seq in 2..66 {
            assert!(rx.push(p(seq, 10, false, &[0x41, 1])).is_none());
        }
        assert!(rx.push(p(66, 10, true, &[0x65, 2])).is_none());
        assert!(rx.push(p(67, 11, true, &[0x65, 3])).is_some());
    }

    #[test]
    fn repeated_old_packets_do_not_restart_across_wrap() {
        let mut rx = Depacketizer::new(7, 9);
        assert!(rx.push(p(u16::MAX, u32::MAX, true, &[0x65, 1])).is_some());
        for _ in 0..OLD_PACKET_LIMIT {
            assert!(rx.push(p(u16::MAX, u32::MAX, true, &[0x65, 1])).is_none());
        }
        assert!(rx.take_pli(Instant::now()).is_none());
        assert!(rx.push(p(0, 0, true, &[0x41, 2])).is_some());
    }

    #[test]
    fn backwards_jump_resets_and_requests_idr() {
        // Retrocede solo la secuencia o solo el timestamp.
        for (seq, ts) in [(1, 20_000), (10_003, 1)] {
            let mut rx = Depacketizer::new(7, 9);
            let now = Instant::now();
            assert!(rx.push(p(10_000, 10_000, true, &[0x65, 1])).is_some());
            // Un paquete en orden corta la racha anterior.
            assert!(rx.push(p(7, 9000, true, &[0x41, 2])).is_none());
            assert!(rx.push(p(10_001, 10_001, true, &[0x41, 3])).is_some());
            // Este SPS pendiente no debe reaparecer en el IDR del nuevo emisor.
            assert!(rx.push(p(10_002, 20_065, false, &[0x67, 1])).is_none());
            let mut foreign = p(7, 9000, true, &[0x41, 4]);
            foreign.header.ssrc = 8;
            assert!(rx.push(foreign).is_none());
            for i in 0..63 {
                assert!(
                    rx.push(p(seq + i, ts + u32::from(i), true, &[0x41, 5]))
                        .is_none()
                );
            }
            assert!(rx.take_pli(now).is_none());
            assert!(rx.push(p(seq + 63, ts + 63, true, &[0x41, 6])).is_none());
            assert_eq!(rx.take_pli(now), Some(rtcp::pli(7, 9)));
            assert!(rx.push(p(seq + 64, ts + 64, true, &[0x41, 7])).is_none());
            assert_eq!(
                rx.push(p(seq + 65, ts + 65, true, &[0x65, 8])).unwrap(),
                [0, 0, 0, 1, 0x65, 8]
            );
            assert!(rx.push(p(seq + 66, ts + 66, true, &[0x41, 9])).is_some());
        }
    }

    #[test]
    fn receiver_report_every_five_seconds() {
        let mut rx = Depacketizer::new(7, 9);
        for (ms, due) in [
            (0, false),
            (4999, false),
            (5000, true),
            (5001, false),
            (10000, true),
            (27500, true),
            (27500, false),
        ] {
            assert_eq!(
                rx.poll_report(Duration::from_millis(ms)),
                due.then_some([0x80, 201, 0, 1, 0, 0, 0, 7])
            );
        }
    }

    #[test]
    fn one_repair_releases_two_markers_across_wrap() {
        let mut rx = Depacketizer::new(7, 9);
        assert!(rx.push(p(65533, u32::MAX - 1, true, &[0x65, 1])).is_some());
        assert!(
            rx.push(p(65534, u32::MAX, false, &[0x7c, 0x85, 1]))
                .is_none()
        );
        assert!(rx.push(p(0, 0, true, &[0x41, 3])).is_none());
        assert!(rx.take_pli(Instant::now()).is_some());
        assert_eq!(
            rx.push(p(65535, u32::MAX, true, &[0x7c, 0x45, 2])).unwrap(),
            [0, 0, 0, 1, 0x65, 1, 2]
        );
        assert_eq!(rx.take_ready().unwrap(), [0, 0, 0, 1, 0x41, 3]);
        assert!(rx.take_ready().is_none());
    }

    #[test]
    fn pending_packets_share_the_frame_cap() {
        let mut rx = Depacketizer::new(7, 9);
        let now = Instant::now();
        assert!(rx.push(p(9, 0, true, &[0x65, 1])).is_some());
        assert!(rx.push(p(10, 1, false, &[0x7c, 0x85, 1])).is_none());
        assert!(rx.push(p(12, 1, false, &[0x7c, 5, 3])).is_none());
        assert!(rx.take_pli(now).is_some());
        assert!(rx.push(p(13, 1, true, &vec![1; 1024 * 1024])).is_none());
        assert!(rx.take_pli(now + Duration::from_millis(500)).is_some());
        assert!(rx.push(p(14, 2, true, &[0x41, 9])).is_none());
        assert!(rx.push(p(15, 3, true, &[0x65, 9])).is_some());
    }

    #[test]
    fn fu_a_reassembly() {
        let mut rx = Depacketizer::new(7, 9);
        assert!(rx.push(p(65534, 20, false, &[0x7c, 0x85, 1])).is_none());
        assert!(rx.push(p(65535, 20, false, &[0x7c, 0x05, 2, 3])).is_none());
        assert!(rx.push(p(0, 20, false, &[0x7c, 0x45, 4])).is_none());
        let frame = rx.push(p(1, 20, true, &[0x61, 9])).unwrap();
        assert_eq!(frame, [0, 0, 0, 1, 0x65, 1, 2, 3, 4, 0, 0, 0, 1, 0x61, 9]);
        assert!(is_keyframe(&frame));
        assert!(rx.take_pli(Instant::now()).is_none());
        assert!(rx.push(p(1, 20, true, &[0x61, 9])).is_none());
        assert!(!is_keyframe(&rx.push(p(2, 21, true, &[0x41, 1])).unwrap()));
    }

    #[test]
    fn stap_a_split() {
        let mut rx = Depacketizer::new(7, 9);
        let stap = [0x78, 0, 2, 0x67, 1, 0, 3, 0x68, 2, 3];
        assert!(rx.push(p(1, 2, false, &stap)).is_none());
        let frame = rx.push(p(2, 2, true, &[0x65, 0, 0xfa, 0xfa])).unwrap();
        assert_eq!(
            frame,
            [
                0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 3, 0, 0, 0, 1, 0x65, 0, 0xfa, 0xfa
            ]
        );
        let mut types = vec![];
        assert_eq!(
            packetize(p(5, 10, false, &[]).header, &frame, |packet| {
                if !packet.marker {
                    assert_eq!(packet.payload, stap);
                }
                types.push(packet.payload[0] & 31);
                Some(())
            }),
            Some(7)
        );
        assert_eq!(types, [24, 5]);
    }

    #[test]
    fn frame_cap_1mib() {
        let mut exact = vec![5; 1024 * 1024 - 4];
        exact[0] = 0x65;
        let mut rx = Depacketizer::new(7, 9);
        let now = Instant::now();
        assert_eq!(rx.push(p(1, 1, true, &exact)).unwrap().len(), 1024 * 1024);
        exact.push(7);
        assert!(rx.push(p(2, 2, true, &exact)).is_none());
        assert!(rx.take_pli(now).is_some());
        assert!(rx.push(p(3, 3, false, &[0x7c, 0x85, 2])).is_none());
        exact[..2].copy_from_slice(&[0x7c, 0x45]);
        assert!(rx.push(p(4, 3, true, &exact)).is_none());
        assert!(rx.take_pli(now + Duration::from_millis(500)).is_some());
        assert!(rx.push(p(5, 3, true, &[0x65, 4])).is_none());
    }

    #[test]
    fn loss_requests_keyframe() {
        let mut rx = Depacketizer::new(7, 9);
        let now = Instant::now();
        assert!(rx.push(p(0, 9, true, &[0x65, 1])).is_some());
        assert!(rx.push(p(1, 10, false, &[0x7c, 0x85, 1])).is_none());
        assert!(rx.push(p(3, 10, true, &[0x7c, 0x45, 3])).is_none());
        assert_eq!(
            rx.take_pli(now),
            Some([0x81, 206, 0, 2, 0, 0, 0, 7, 0, 0, 0, 9])
        );
        assert!(rx.take_pli(now).is_none());
        assert!(rx.push(p(4, 11, true, &[0x41, 9])).is_none());
        assert!(rx.push(p(5, 12, true, &[0x41, 7])).is_none());
        assert_eq!(
            rx.push(p(6, 13, true, &[0x65, 8])).unwrap(),
            [0, 0, 0, 1, 0x65, 8]
        );
        assert!(rx.push(p(7, 14, true, &[0x41, 6])).is_some());
        assert!(rx.push(p(9, 16, true, &[0x41, 6])).is_none());
        assert!(rx.take_pli(now + Duration::from_millis(500)).is_some());
    }

    #[test]
    fn bounded_timestamps_and_malformed_payloads() {
        for bad in [
            &[][..],
            &[0x78],
            &[0x78, 0],
            &[0x78, 0, 0],
            &[0x78, 0, 2, 0x67],
            &[0x78, 0, 1, 0x78],
            &[0x7c],
            &[0x7c, 0x85],
            &[0x7c, 0xc5, 1],
            &[0x7c, 0x45, 1],
            &[0x7c, 0x85, 1],
            &[0x7c, 0x98, 1],
            &[0x7d, 7],
            &[0xe5, 1],
        ] {
            let mut rx = Depacketizer::new(7, 9);
            assert!(rx.push(p(0, 9, true, &[0x65, 1])).is_some());
            assert!(rx.push(p(1, 10, true, bad)).is_none());
            assert!(rx.take_pli(Instant::now()).is_some(), "{bad:?}");
            assert!(rx.push(p(2, 10, true, &[0x65, 3])).is_none());
        }
        let mut rx = Depacketizer::new(7, 9);
        assert!(rx.push(p(0, 0, true, &[0x65, 1])).is_some());
        for i in 1..=3 {
            assert!(rx.push(p(i, i.into(), false, &[0x67, 1])).is_none());
        }
        assert!(rx.push(p(4, 4, false, &[0x67, 4])).is_none());
        assert!(rx.take_pli(Instant::now()).is_some());
        assert!(rx.push(p(5, 1, true, &[0x65, 1])).is_none());
        let frame = rx.push(p(6, 4, true, &[0x65, 2])).unwrap();
        assert_eq!(frame, [0, 0, 0, 1, 0x67, 4, 0, 0, 0, 1, 0x65, 2]);
    }

    #[test]
    fn rtx_unwrap() {
        let stream = VideoSsrc {
            ssrc: 9,
            rtx_ssrc: Some(19),
        };
        let mut rx = Depacketizer::new(7, 9);
        assert!(rx.push(p(1, 7, false, &[0x7c, 0x85, 1])).is_none());
        assert!(rx.push(p(3, 7, true, &[0x7c, 0x45, 3])).is_none());
        let mut packet = p(90, 7, false, &[0, 2, 0x7c, 5, 2]);
        assert!(super::rtx_unwrap(packet, stream).is_none());
        packet.header.ssrc = 19;
        let repair = super::rtx_unwrap(packet, stream).unwrap();
        assert_eq!(
            repair.header,
            RtpHeader {
                seq: 2,
                ts: 7,
                ssrc: 9
            }
        );
        assert_eq!(repair.payload, &[0x7c, 5, 2]);
        assert_eq!(rx.push(repair).unwrap(), [0, 0, 0, 1, 0x65, 1, 2, 3]);
        assert!(rx.push(repair).is_none());
        for len in 0..=2 {
            assert!(
                super::rtx_unwrap(
                    VideoPacket {
                        payload: &packet.payload[..len],
                        ..packet
                    },
                    stream
                )
                .is_none()
            );
        }
    }

    #[test]
    fn late_marker_repairs_previous_timestamp() {
        for rtx in [false, true] {
            let mut rx = Depacketizer::new(7, 9);
            let now = Instant::now();
            assert!(rx.push(p(0, 9, true, &[0x65, 1])).is_some());
            assert!(rx.push(p(1, 10, false, &[0x7c, 0x85, 1])).is_none());
            assert!(rx.push(p(3, 20, false, &[0x5c, 0x81, 3])).is_none());
            assert!(rx.take_pli(now).is_some());
            let late = if rtx {
                let mut repair = p(91, 10, true, &[0, 2, 0x7c, 0x45, 2]);
                repair.header.ssrc = 19;
                super::rtx_unwrap(
                    repair,
                    VideoSsrc {
                        ssrc: 9,
                        rtx_ssrc: Some(19),
                    },
                )
                .unwrap()
            } else {
                p(2, 10, true, &[0x7c, 0x45, 2])
            };
            assert_eq!(rx.push(late).unwrap(), [0, 0, 0, 1, 0x65, 1, 2]);
            assert_eq!(
                rx.push(p(4, 20, true, &[0x5c, 0x41, 4])).unwrap(),
                [0, 0, 0, 1, 0x41, 3, 4]
            );
            assert!(rx.take_pli(now + Duration::from_millis(500)).is_none());
        }
    }

    #[test]
    fn stale_timestamp_does_not_hide_a_gap() {
        let mut rx = Depacketizer::new(7, 9);
        assert!(rx.push(p(1, 1, true, &[0x65, 1])).is_some());
        assert!(rx.push(p(2, 2, false, &[0x5c, 0x81, 2])).is_none());
        assert!(rx.push(p(4, 1, true, &[0x65, 9])).is_none());
        assert!(rx.push(p(5, 2, true, &[0x5c, 0x41, 5])).is_none());
        assert!(rx.take_pli(Instant::now()).is_some());
    }

    #[test]
    fn packetize_roundtrip() {
        let frames = fixture_frames();
        assert_eq!(frames.len(), 30);
        let mut rx = Depacketizer::new(7, 9);
        let mut seq = 65530;
        let mut restored = Vec::new();
        let mut fragments = 0;
        for (i, input) in frames.iter().enumerate() {
            let ts = 3000 * i as u32;
            let mut result = None;
            let next = packetize(p(seq, ts, false, &[]).header, input, |packet| {
                assert_eq!(packet.header, RtpHeader { seq, ts, ssrc: 9 });
                assert!(packet.payload.len() + 40 <= 1200);
                if packet.payload[0] & 31 == 28 {
                    fragments += 1;
                }
                seq = seq.wrapping_add(1);
                assert!(result.is_none());
                result = rx.push(packet);
                assert_eq!(packet.marker, result.is_some());
                Some(())
            });
            assert_eq!(next, Some(seq));
            let frame = result.unwrap();
            assert_eq!(is_keyframe(&frame), i == 0);
            // Verificar todos los prefijos de 4 B. Reponer solo la convención
            // de x264 (4 al empezar cada AU y en SPS/PPS, 3 en las demás).
            let mut start = 0;
            for (offset, w) in frame.windows(3).enumerate() {
                if w != [0, 0, 1] {
                    continue;
                }
                assert!(offset >= 1 && frame[offset - 1] == 0);
                restored.extend_from_slice(&frame[start..offset - 1]);
                if offset == 1 || matches!(frame[offset + 3] & 31, 7 | 8) {
                    restored.push(0);
                }
                start = offset;
            }
            restored.extend_from_slice(&frame[start..]);
        }
        assert!(fragments > 0);
        assert_eq!(restored.len(), 332729);
        assert!(restored == FIXTURE);
        assert!(rx.take_pli(Instant::now()).is_none());
    }
}
