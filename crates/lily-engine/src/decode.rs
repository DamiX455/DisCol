//! De un archivo o un flujo a PCM estéreo: MP3, AAC, ALAC, FLAC, Vorbis y WAV
//! con Symphonia, y Opus con la misma libopus que usa la voz.

use std::io::{self, Read, Seek, SeekFrom};

use lily_proto::{Code, Fault};
use symphonia::core::audio::{Channels, Position};
use symphonia::core::codecs::audio::well_known::CODEC_ID_OPUS;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;
use symphonia::core::units::{Time, TimeBase, Timestamp};

use crate::net::Result;

/// Errores seguidos de descodificación antes de dejar la canción.
const MAX_BAD: u32 = 60;
const RATES: std::ops::RangeInclusive<u32> = 6_000..=768_000;

pub struct Decoder {
    /// Solo falta mientras se vuelve a abrir.
    format: Option<Box<dyn FormatReader>>,
    codec: Codec,
    track: u32,
    base: TimeBase,
    /// La de lo último que salió: una emisora puede cambiarla sobre la marcha.
    pub rate: u32,
    /// 0 si no se sabe.
    pub dur_ms: u64,
    /// Con la red de por medio se salta calculando, sin leerlo todo.
    coarse: bool,
    bad: u32,
    /// Ya llegó al final una vez.
    ended: bool,
    /// Muestras por tirar tras un salto, para caer en el sitio exacto.
    skip: u64,
    scratch: Vec<f32>,
}

enum Codec {
    Symphonia(Box<dyn AudioDecoder>),
    Opus(Box<opus::Decoder>, f32),
}

fn unsupported() -> Fault {
    Fault::new(Code::Unsupported, "Ese formato no se puede reproducir.")
}

fn fixed() -> Fault {
    Fault::new(Code::Unsupported, "Esta canción no permite saltar.")
}

fn fault(error: &Error) -> Fault {
    match error {
        Error::IoError(e) if e.kind() == io::ErrorKind::TimedOut => {
            Fault::new(Code::Timeout, "La canción tardó demasiado en llegar.")
        }
        Error::IoError(e) if e.kind() == io::ErrorKind::UnexpectedEof => unsupported(),
        Error::IoError(_) => Fault::new(Code::Network, "Se cortó la canción."),
        _ => unsupported(),
    }
}

impl Decoder {
    /// `hint` es la extensión o el tipo; solo ayuda a acertar antes.
    pub fn open(source: Box<dyn MediaSource>, hint: &str, coarse: bool) -> Result<Self> {
        let source = strip(source).map_err(|e| fault(&Error::IoError(e)))?;
        let stream = MediaSourceStream::new(source, Default::default());
        let mut guess = Hint::new();
        if hint.contains('/') {
            guess.mime_type(hint);
        } else if !hint.is_empty() {
            guess.with_extension(hint);
        }
        let format = probe(&guess, stream)?;
        let (track, codec, base, rate, dur_ms) = Self::pick(&*format)?;
        Ok(Self {
            format: Some(format),
            codec,
            track,
            base,
            rate,
            dur_ms,
            coarse,
            bad: 0,
            ended: false,
            skip: 0,
            scratch: Vec::new(),
        })
    }

    fn pick(format: &dyn FormatReader) -> Result<(u32, Codec, TimeBase, u32, u64)> {
        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(unsupported)?;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(unsupported)?;
        let opus = params.codec == CODEC_ID_OPUS;
        let rate = if opus {
            48_000
        } else {
            params.sample_rate.ok_or_else(unsupported)?
        };
        if !RATES.contains(&rate) {
            return Err(unsupported());
        }
        let codec = if opus {
            let head = params.extra_data.as_deref().unwrap_or_default();
            // Más de dos canales van repartidos en varios flujos: no se admite.
            if head.get(9).is_some_and(|n| *n > 2) {
                return Err(unsupported());
            }
            let gain = match (head.get(16), head.get(17)) {
                (Some(a), Some(b)) => f32::from(i16::from_le_bytes([*a, *b])) / 256.,
                _ => 0.,
            };
            let decoder =
                opus::Decoder::new(48_000, opus::Channels::Stereo).map_err(|_| unsupported())?;
            Codec::Opus(Box::new(decoder), 10f32.powf(gain.clamp(-30., 30.) / 20.))
        } else {
            let options = AudioDecoderOptions::default();
            let decoder = symphonia::default::get_codecs()
                .make_audio_decoder(params, &options)
                .map_err(|e| fault(&e))?;
            Codec::Symphonia(decoder)
        };
        let base = track
            .time_base
            .or_else(|| TimeBase::try_from_recip(rate))
            .ok_or_else(unsupported)?;
        let dur_ms = match (track.duration, track.num_frames) {
            (Some(d), _) => base
                .calc_duration(d)
                .map_or(0, |t| t.as_millis().max(0) as u64),
            (None, Some(n)) => n.saturating_mul(1000) / u64::from(rate),
            _ => 0,
        };
        Ok((track.id, codec, base, rate, dur_ms))
    }

    /// Añade a `out` el siguiente trozo, en estéreo intercalado y todo a la
    /// misma frecuencia, la de `rate`. `false` al terminar.
    pub fn next(&mut self, out: &mut Vec<f32>) -> Result<bool> {
        loop {
            let format = self.format.as_mut().ok_or_else(unsupported)?;
            let packet = match format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => {
                    self.ended = true;
                    return Ok(false);
                }
                Err(Error::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    self.ended = true;
                    return Ok(false);
                }
                Err(Error::ResetRequired) => {
                    // Emisoras Ogg: cada canción es un flujo nuevo.
                    let (track, codec, base, rate, _) = Self::pick(&**format)?;
                    (self.track, self.codec, self.base) = (track, codec, base);
                    (self.rate, self.skip) = (rate, 0);
                    continue;
                }
                Err(Error::DecodeError(_)) if self.bad < MAX_BAD => {
                    self.bad += 1;
                    continue;
                }
                Err(e) => return Err(fault(&e)),
            };
            if !format.metadata().is_latest() {
                format.metadata().skip_to_latest();
            }
            if packet.track_id != self.track {
                continue;
            }
            let from = out.len();
            match self.decode(&packet, out) {
                Ok(()) => self.bad = 0,
                Err(fault) => {
                    self.bad += 1;
                    if self.bad > MAX_BAD {
                        return Err(fault);
                    }
                    continue;
                }
            }
            if self.skip > 0 {
                let drop = self.skip.min(((out.len() - from) / 2) as u64);
                self.skip -= drop;
                out.drain(from..from + drop as usize * 2);
            }
            if out.len() > from {
                return Ok(true);
            }
        }
    }

    fn decode(&mut self, packet: &Packet, out: &mut Vec<f32>) -> Result<()> {
        match &mut self.codec {
            Codec::Symphonia(decoder) => {
                let audio = decoder.decode(packet).map_err(|e| fault(&e))?;
                let (planes, rate) = (audio.num_planes(), audio.spec().rate());
                if audio.frames() == 0 {
                    return Ok(());
                }
                if planes == 0 || !RATES.contains(&rate) {
                    return Err(unsupported());
                }
                self.rate = rate;
                self.scratch.resize(audio.samples_interleaved(), 0.);
                audio.copy_to_slice_interleaved(&mut self.scratch);
                stereo(&self.scratch, planes, audio.spec().channels(), out);
            }
            Codec::Opus(decoder, gain) => {
                // 120 ms es lo más largo que puede traer un paquete.
                self.scratch.resize(5760 * 2, 0.);
                let frames = decoder
                    .decode_float(&packet.data, &mut self.scratch, false)
                    .map_err(|_| unsupported())?;
                let from = (packet.trim_start.get() as usize).min(frames);
                let to = frames
                    .saturating_sub(packet.trim_end.get() as usize)
                    .max(from);
                out.extend(self.scratch[from * 2..to * 2].iter().map(|s| s * *gain));
            }
        }
        Ok(())
    }

    /// El lector de M4A no sabe volver atrás una vez que llegó al final
    /// (Symphonia 0.6.1): se abre otra vez sobre el mismo archivo.
    fn reopen(&mut self) -> Result<()> {
        if self
            .format
            .as_ref()
            .is_none_or(|f| f.format_info().short_name != "isomp4")
        {
            return Ok(());
        }
        let mut stream = self.format.take().ok_or_else(unsupported)?.into_inner();
        if !stream.is_seekable() {
            return Err(fixed());
        }
        stream
            .seek(SeekFrom::Start(0))
            .map_err(|e| fault(&Error::IoError(e)))?;
        self.format = Some(probe(Hint::new().with_extension("m4a"), stream)?);
        Ok(())
    }

    /// Va a `ms` y devuelve dónde cayó de verdad.
    pub fn seek(&mut self, ms: u64) -> Result<u64> {
        let ms = if self.dur_ms > 0 {
            ms.min(self.dur_ms.saturating_sub(200))
        } else {
            ms
        };
        let mode = if self.coarse {
            SeekMode::Coarse
        } else {
            SeekMode::Accurate
        };
        let to = SeekTo::Time {
            time: Time::from_millis_u64(ms),
            track_id: Some(self.track),
        };
        if std::mem::take(&mut self.ended) {
            self.reopen()?;
        }
        let format = self.format.as_mut().ok_or_else(unsupported)?;
        let seeked = format.seek(mode, to).map_err(|e| match e {
            Error::SeekError(_) => fixed(),
            e => fault(&e),
        })?;
        match &mut self.codec {
            Codec::Symphonia(decoder) => decoder.reset(),
            Codec::Opus(decoder, _) => {
                let _ = decoder.reset_state();
            }
        }
        let time = |ts: Timestamp| {
            self.base
                .calc_time(ts)
                .map_or(ms, |t| t.as_millis().max(0) as u64)
        };
        let actual = time(seeked.actual_ts);
        // Si cayó un poco antes, se tira lo que sobra.
        self.skip = 0;
        if actual < ms && ms - actual < 5_000 {
            self.skip = (ms - actual) * u64::from(self.rate) / 1000;
            return Ok(ms);
        }
        Ok(actual)
    }
}

/// Reconoce el formato y lee su cabecera.
fn probe(hint: &Hint, stream: MediaSourceStream<'static>) -> Result<Box<dyn FormatReader>> {
    let mut format = symphonia::default::get_probe()
        .probe(
            hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| fault(&e))?;
    // Carátulas y etiquetas ya leídas: aquí no sirven y ocupan.
    format.metadata().skip_to_latest();
    Ok(format)
}

/// Cuánto de cada altavoz va a la izquierda y a la derecha. Vienen en el
/// orden de sus posiciones.
fn sides(count: usize, layout: &Channels) -> Vec<[f32; 2]> {
    const REST: f32 = 0.7;
    let places = match layout {
        // Un WAV de 4 o 5 canales sin decir cuáles llega como «los primeros»,
        // que incluyen el de graves; en la práctica son frontales y traseros.
        Channels::Positioned(p) if p.bits() == 0xf => QUAD,
        Channels::Positioned(p) if p.bits() == 0x1f => QUAD | Position::FRONT_CENTER,
        Channels::Positioned(p) => *p,
        _ => Position::empty(),
    };
    if places.iter().count() != count {
        // Sin posiciones, lo normal es que vayan por parejas.
        let pair =
            |i: usize| [[1., 0.], [0., 1.], [REST, 0.], [0., REST]][i % 2 + 2 * (i / 2).min(1)];
        return (0..count).map(pair).collect();
    }
    let left = Position::REAR_LEFT
        | Position::SIDE_LEFT
        | Position::FRONT_LEFT_CENTER
        | Position::FRONT_LEFT_WIDE
        | Position::TOP_FRONT_LEFT
        | Position::TOP_REAR_LEFT
        | Position::TOP_SIDE_LEFT
        | Position::BOTTOM_FRONT_LEFT;
    let right = Position::REAR_RIGHT
        | Position::SIDE_RIGHT
        | Position::FRONT_RIGHT_CENTER
        | Position::FRONT_RIGHT_WIDE
        | Position::TOP_FRONT_RIGHT
        | Position::TOP_REAR_RIGHT
        | Position::TOP_SIDE_RIGHT
        | Position::BOTTOM_FRONT_RIGHT;
    let gains = |place: Position| {
        if place == Position::FRONT_LEFT {
            [1., 0.]
        } else if place == Position::FRONT_RIGHT {
            [0., 1.]
        } else if (Position::LFE1 | Position::LFE2).contains(place) {
            // Los graves ya van también en los demás.
            [0.; 2]
        } else if left.contains(place) {
            [REST, 0.]
        } else if right.contains(place) {
            [0., REST]
        } else {
            [REST; 2]
        }
    };
    places.iter().map(gains).collect()
}

const QUAD: Position = Position::FRONT_LEFT
    .union(Position::FRONT_RIGHT)
    .union(Position::REAR_LEFT)
    .union(Position::REAR_RIGHT);

/// Mezcla cualquier número de canales en dos.
fn stereo(input: &[f32], channels: usize, layout: &Channels, out: &mut Vec<f32>) {
    // Un archivo roto puede traer NaN o valores disparatados.
    let ok = |s: f32| if s.is_finite() { s.clamp(-4., 4.) } else { 0. };
    match channels {
        1 => out.extend(input.iter().flat_map(|s| [ok(*s); 2])),
        2 => out.extend(input.iter().map(|s| ok(*s))),
        _ => {
            let sides = sides(channels, layout);
            out.extend(input.chunks_exact(channels).flat_map(|f| {
                let (mut l, mut r) = (0., 0.);
                for (s, [to_l, to_r]) in f.iter().zip(&sides) {
                    l += s * to_l;
                    r += s * to_r;
                }
                [ok(l * 0.6), ok(r * 0.6)]
            }));
        }
    }
}

/// Quita del principio lo que puede ocupar megas sin sonar: las etiquetas
/// ID3 y, en FLAC, todo menos los datos del sonido y la tabla de saltos.
fn strip(mut source: Box<dyn MediaSource>) -> io::Result<Box<dyn MediaSource>> {
    if !source.is_seekable() {
        return Ok(source);
    }
    let mut start = 0u64;
    let mut head = [0; 10];
    for _ in 0..4 {
        source.seek(SeekFrom::Start(start))?;
        let n = read_some(&mut source, &mut head)?;
        if n < 10 || &head[..3] != b"ID3" {
            break;
        }
        let size = head[6..10]
            .iter()
            .fold(0u64, |n, b| (n << 7) | u64::from(b & 0x7f));
        start += 10 + size + if head[5] & 0x10 != 0 { 10 } else { 0 };
    }
    let mut prefix = Vec::new();
    let mut skip = start;
    if &head[..4] == b"fLaC" {
        let mut at = start + 4;
        for _ in 0..128 {
            source.seek(SeekFrom::Start(at))?;
            let mut block = [0; 4];
            source.read_exact(&mut block)?;
            let size = u32::from_be_bytes([0, block[1], block[2], block[3]]);
            let kind = block[0] & 0x7f;
            if (kind == 0 && size == 34 && prefix.is_empty())
                || (kind == 3 && size <= 64 * 1024 && !prefix.is_empty())
            {
                if prefix.is_empty() {
                    prefix.extend_from_slice(b"fLaC");
                }
                prefix.extend_from_slice(&[kind, block[1], block[2], block[3]]);
                let from = prefix.len();
                prefix.resize(from + size as usize, 0);
                source.read_exact(&mut prefix[from..])?;
            }
            at += 4 + u64::from(size);
            if block[0] & 0x80 != 0 {
                break;
            }
        }
        if prefix.is_empty() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // El último bloque conservado lleva la marca de final.
        let last = if prefix.len() > 42 { 42 } else { 4 };
        prefix[last] |= 0x80;
        skip = at;
    }
    source.seek(SeekFrom::Start(skip))?;
    let len = source
        .byte_len()
        .map(|n| n.saturating_sub(skip) + prefix.len() as u64);
    Ok(Box::new(Spliced {
        prefix,
        skip,
        source,
        at: 0,
        len,
    }))
}

fn read_some(source: &mut Box<dyn MediaSource>, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match source.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// `prefix` seguido de `source` desde `skip`.
struct Spliced {
    prefix: Vec<u8>,
    skip: u64,
    source: Box<dyn MediaSource>,
    at: u64,
    len: Option<u64>,
}

impl Read for Spliced {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let head = self.prefix.len() as u64;
        let n = if self.at < head {
            let rest = &self.prefix[self.at as usize..];
            let n = rest.len().min(out.len());
            out[..n].copy_from_slice(&rest[..n]);
            n
        } else {
            self.source.read(out)?
        };
        self.at += n as u64;
        Ok(n)
    }
}

impl Seek for Spliced {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
            SeekFrom::End(by) => self.len.and_then(|n| n.checked_add_signed(by)),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        let inside = at.saturating_sub(self.prefix.len() as u64);
        self.source.seek(SeekFrom::Start(self.skip + inside))?;
        self.at = at;
        Ok(at)
    }
}

impl MediaSource for Spliced {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        self.len
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    /// Tres segundos de un tono de 440 Hz en cada formato.
    const FILES: [(&str, &[u8]); 5] = [
        ("mp3", include_bytes!("../pruebas/tono.mp3")),
        ("flac", include_bytes!("../pruebas/tono.flac")),
        ("ogg", include_bytes!("../pruebas/tono.ogg")),
        ("m4a", include_bytes!("../pruebas/tono.m4a")),
        ("opus", include_bytes!("../pruebas/tono.opus")),
    ];

    fn all(decoder: &mut Decoder) -> Vec<f32> {
        let mut out = Vec::new();
        while decoder.next(&mut out).unwrap() {
            assert!(out.len() < 48_000 * 2 * 10);
        }
        out
    }

    /// Hz contando cuándo cruza el cero.
    fn pitch(sound: &[f32], rate: u32) -> f32 {
        let left: Vec<f32> = sound.iter().step_by(2).copied().collect();
        let crosses = left.windows(2).filter(|w| w[0] < 0. && w[1] >= 0.).count();
        crosses as f32 * rate as f32 / left.len() as f32
    }

    fn check(name: &str, mut decoder: Decoder) {
        let rate = decoder.rate;
        assert!(
            decoder.dur_ms.abs_diff(3_000) < 120,
            "{name}: {} ms",
            decoder.dur_ms
        );
        let sound = all(&mut decoder);
        let ms = sound.len() as u64 / 2 * 1000 / u64::from(rate);
        assert!(ms.abs_diff(3_000) < 120, "{name}: {ms} ms");
        let middle = &sound[sound.len() / 8 * 2..sound.len() / 8 * 6];
        assert!(
            (pitch(middle, rate) - 440.).abs() < 3.,
            "{name}: {} Hz",
            pitch(middle, rate)
        );
        let power = middle.iter().map(|s| s * s).sum::<f32>() / middle.len() as f32;
        assert!(
            (power.sqrt() - 0.0625).abs() < 0.004,
            "{name}: {}",
            power.sqrt()
        );
        // Atrás desde el final, y adelante.
        for to in [500, 2_000] {
            let at = decoder.seek(to).unwrap();
            assert!(at.abs_diff(to) < 60, "{name}: {at}");
            let rest = all(&mut decoder).len() as u64 / 2 * 1000 / u64::from(rate);
            assert!(
                rest.abs_diff(3_000 - at) < 120,
                "{name}: de {at} quedan {rest}"
            );
        }
    }

    #[test]
    fn every_format_sounds_right_and_jumps() {
        for (name, data) in FILES {
            for coarse in [false, true] {
                let decoder = Decoder::open(Box::new(Cursor::new(data)), name, coarse).unwrap();
                check(name, decoder);
            }
            // El nombre puede mentir o faltar.
            let decoder = Decoder::open(Box::new(Cursor::new(data)), "", false).unwrap();
            check(name, decoder);
        }
    }

    #[test]
    fn wav_is_exact() {
        let samples: Vec<i16> = (0..2_000)
            .map(|i| (i * 13 % 9_000) as i16 - 4_500)
            .collect();
        let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0".to_vec();
        wav.extend(22_050u32.to_le_bytes());
        wav.extend((22_050u32 * 4).to_le_bytes());
        wav.extend(b"\x04\0\x10\0data");
        wav.extend((samples.len() as u32 * 2).to_le_bytes());
        wav.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
        let size = wav.len() as u32 - 8;
        wav[4..8].copy_from_slice(&size.to_le_bytes());
        let mut decoder = Decoder::open(Box::new(Cursor::new(wav)), "wav", false).unwrap();
        assert_eq!(decoder.rate, 22_050);
        let sound = all(&mut decoder);
        assert_eq!(sound.len(), samples.len());
        assert!(
            sound
                .iter()
                .zip(&samples)
                .all(|(a, b)| (a - f32::from(*b) / 32_768.).abs() < 1e-4)
        );
    }

    /// Cuenta lo que se lee, como si costara red.
    struct Counted(Cursor<Vec<u8>>, Arc<AtomicU64>);
    impl Read for Counted {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let n = self.0.read(out)?;
            self.1.fetch_add(n as u64, Ordering::Relaxed);
            Ok(n)
        }
    }
    impl Seek for Counted {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.0.seek(to)
        }
    }
    impl MediaSource for Counted {
        fn is_seekable(&self) -> bool {
            true
        }
        fn byte_len(&self) -> Option<u64> {
            Some(self.0.get_ref().len() as u64)
        }
    }

    #[test]
    fn huge_covers_are_skipped_without_reading_them() {
        const COVER: usize = 3 << 20;
        let size = COVER as u32;
        // ID3 de 3 MB delante del MP3.
        let mut mp3 = b"ID3\x04\0\0".to_vec();
        mp3.extend([21, 14, 7, 0].map(|s| (size >> s & 0x7f) as u8));
        mp3.resize(mp3.len() + COVER, 0xff);
        mp3.extend_from_slice(FILES[0].1);
        // Carátula de 3 MB dentro del FLAC, tras los datos del sonido.
        let flac = FILES[1].1;
        let mut big = flac[..42].to_vec();
        big[4] &= 0x7f;
        big.push(6);
        big.extend_from_slice(&size.to_be_bytes()[1..]);
        big.resize(big.len() + COVER, 0);
        big.extend_from_slice(&flac[42..]);
        for (name, data) in [("mp3", mp3), ("flac", big)] {
            let total = data.len() as u64;
            let read = Arc::new(AtomicU64::new(0));
            let source = Counted(Cursor::new(data), read.clone());
            check(name, Decoder::open(Box::new(source), name, false).unwrap());
            assert!(
                read.load(Ordering::Relaxed) < total,
                "{name}: {}",
                read.load(Ordering::Relaxed)
            );
        }
    }

    #[test]
    fn broken_files_end_instead_of_hanging() {
        assert!(Decoder::open(Box::new(Cursor::new(Vec::new())), "mp3", false).is_err());
        assert!(
            Decoder::open(
                Box::new(Cursor::new(b"<html>no</html>".repeat(99))),
                "mp3",
                false
            )
            .is_err()
        );
        let mut x = 99u32;
        for (name, data) in FILES {
            for round in 0..30 {
                let mut data = data.to_vec();
                for _ in 0..20 {
                    x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    // Las primeras vueltas, en la cabecera.
                    let range = if round < 15 { 600 } else { data.len() };
                    let at = x as usize / 7 % range;
                    data[at] = (x >> 11) as u8;
                }
                if round % 5 == 0 {
                    data.truncate(data.len() / 2);
                }
                // Que falle o suene mal, pero que acabe. El hilo de la
                // canción ya recoge los fallos del descodificador.
                let _ = std::panic::catch_unwind(|| {
                    let mut decoder =
                        Decoder::open(Box::new(Cursor::new(data)), name, false).ok()?;
                    let mut out = Vec::new();
                    while decoder.next(&mut out).ok()? {
                        assert!(out.iter().all(|s| s.abs() <= 32.), "{name}");
                        if out.len() > 48_000 * 60 {
                            break;
                        }
                        out.clear();
                    }
                    decoder.seek(1_000).ok()
                });
            }
        }
    }

    #[test]
    fn any_number_of_speakers_fits_in_two() {
        let mix = |input: &[f32], layout: &Channels| {
            let mut out = Vec::new();
            stereo(input, layout.count(), layout, &mut out);
            out
        };
        let first = |n| Channels::Positioned(Position::from_count(n).unwrap());
        assert_eq!(mix(&[0.5, f32::NAN], &first(1)), [0.5, 0.5, 0., 0.]);
        assert_eq!(mix(&[0.5, -9.], &first(2)), [0.5, -4.]);
        let near = |out: Vec<f32>, l: f32, r: f32| {
            assert!(
                (out[0] - l).abs() < 1e-6 && (out[1] - r).abs() < 1e-6,
                "{out:?}"
            );
        };
        // 5.1: el centro va a los dos lados y los graves se quitan.
        near(mix(&[0., 0., 1., 1., 0., 0.], &first(6)), 0.42, 0.42);
        near(mix(&[1., 0., 0., 0., 1., 0.], &first(6)), 1.02, 0.);
        // 5.1 con los de atrás a los lados.
        let side = Position::from_bits(0x60f).unwrap();
        near(
            mix(&[0., 0., 0., 1., 0., 1.], &Channels::Positioned(side)),
            0.,
            0.42,
        );
        // Cuatro altavoces: dos delante y dos detrás, lo diga el archivo o no.
        for layout in [Channels::Positioned(QUAD), first(4), Channels::Discrete(4)] {
            near(mix(&[1., 0., 1., 0.], &layout), 1.02, 0.);
            near(mix(&[0., 1., 0., 1.], &layout), 0., 1.02);
        }
        near(mix(&[0., 0., 1., 0., 1.], &first(5)), 0.42, 0.84);
        near(mix(&[0., 1., 1.], &first(3)), 0.42, 1.02);
    }
}
