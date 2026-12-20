//! Un archivo de audio corto (mensaje de voz o sonido del soundboard)
//! decodificado sobre la marcha a tramas de 20 ms, 48 kHz estéreo: en
//! memoria solo están los bytes comprimidos y una trama.

use std::sync::Arc;

use lewton::audio::{PreviousWindowRight, read_audio_packet_generic};
use lewton::header::{IdentHeader, SetupHeader, read_header_ident, read_header_setup};
use lewton::samples::InterleavedSamples;
use nanomp3_core::MAX_SAMPLES_PER_FRAME;

use crate::{Decoder, OggReader, Resampler, StereoFrame};

/// 120 ms a 48 kHz, el paquete Opus más largo.
const MAX_OPUS: usize = 5760;
/// Antes de un salto se decodifica esto para que el códec se asiente.
const SETTLE: u64 = 3840;

enum Kind {
    Opus(Opus),
    Vorbis(Box<Vorbis>),
    Mp3 {
        at: usize,
        decoder: Box<nanomp3_core::Decoder>,
    },
}

struct Opus {
    ogg: OggReader,
    decoder: Decoder,
    /// Muestras que sobran al principio (y las que se saltan).
    skip: u64,
    /// Las que quedan por sonar.
    left: u64,
    pre_skip: u64,
    total: u64,
}

struct Vorbis {
    ogg: OggReader,
    ident: IdentHeader,
    setup: SetupHeader,
    previous: PreviousWindowRight,
}

pub struct Clip {
    data: Arc<[u8]>,
    kind: Kind,
    packet: Vec<u8>,
    /// Estéreo a 48 kHz listo para salir.
    ready: Vec<f32>,
    /// `None` si ya está a 48 kHz.
    resampler: Option<(u32, Resampler)>,
}

impl Clip {
    /// Reconoce Ogg Opus, Ogg Vorbis y MP3 por su contenido.
    pub fn open(data: Arc<[u8]>) -> Option<Self> {
        let mut packet = Vec::new();
        let kind = if data.starts_with(b"OggS") {
            let mut ogg = OggReader::default();
            if !ogg.packet(&data, &mut packet) {
                return None;
            }
            if packet.starts_with(b"OpusHead") {
                let pre_skip = u64::from(u16::from_le_bytes([*packet.get(10)?, *packet.get(11)?]));
                let total = OggReader::end_granule(&data)?.saturating_sub(pre_skip);
                ogg.packet(&data, &mut packet);
                Kind::Opus(Opus {
                    ogg,
                    decoder: Decoder::new().ok()?,
                    skip: pre_skip,
                    left: total,
                    pre_skip,
                    total,
                })
            } else {
                let ident = read_header_ident(&packet).ok()?;
                // Los comentarios no interesan.
                if !ogg.packet(&data, &mut packet) || !ogg.packet(&data, &mut packet) {
                    return None;
                }
                let blocks = (ident.blocksize_0, ident.blocksize_1);
                let setup = read_header_setup(&packet, ident.audio_channels, blocks).ok()?;
                packet = Vec::new();
                Kind::Vorbis(Box::new(Vorbis {
                    ogg,
                    ident,
                    setup,
                    previous: PreviousWindowRight::new(),
                }))
            }
        } else if data.starts_with(b"ID3") || matches!(data.get(..2), Some([0xff, b]) if *b >= 0xe0)
        {
            Kind::Mp3 {
                at: id3_len(&data),
                decoder: Box::new(nanomp3_core::Decoder::new()),
            }
        } else {
            return None;
        };
        Some(Self {
            data,
            kind,
            packet,
            ready: Vec::new(),
            resampler: None,
        })
    }

    /// Duración en muestras a 48 kHz, si el formato la dice sin decodificar.
    pub fn samples(&self) -> Option<u64> {
        match &self.kind {
            Kind::Opus(o) => Some(o.total),
            _ => None,
        }
    }

    /// Salta a esa muestra (solo Opus). Vuelve a leer desde el principio
    /// sin decodificar lo anterior: son unos milisegundos.
    pub fn seek(&mut self, sample: u64) -> bool {
        let Kind::Opus(o) = &mut self.kind else {
            return false;
        };
        let Ok(fresh) = Decoder::new() else {
            return false;
        };
        let sample = sample.min(o.total);
        o.decoder = fresh;
        o.ogg = OggReader::default();
        self.ready.clear();
        // Las dos cabeceras.
        for _ in 0..2 {
            o.ogg.packet(&self.data, &mut self.packet);
        }
        let target = o.pre_skip + sample;
        let mut passed = 0;
        loop {
            let before = o.ogg.clone();
            if !o.ogg.packet(&self.data, &mut self.packet) {
                break;
            }
            let len = opus_samples(&self.packet);
            if passed + len + SETTLE > target {
                o.ogg = before;
                break;
            }
            passed += len;
        }
        o.skip = target - passed;
        o.left = o.total - sample;
        true
    }

    /// Los próximos 20 ms; `false` cuando ya no queda nada. La última trama
    /// se completa con silencio.
    pub fn frame(&mut self, out: &mut StereoFrame) -> bool {
        while self.ready.len() < out.len() && self.more() {}
        let n = self.ready.len().min(out.len());
        out[..n].copy_from_slice(&self.ready[..n]);
        out[n..].fill(0.);
        self.ready.drain(..n);
        n > 0
    }

    /// Decodifica un paquete más en `ready`. `false`: no hay más.
    fn more(&mut self) -> bool {
        match &mut self.kind {
            Kind::Opus(o) => {
                if o.left == 0 || !o.ogg.packet(&self.data, &mut self.packet) {
                    return false;
                }
                let start = self.ready.len();
                self.ready.resize(start + 2 * MAX_OPUS, 0.);
                // Un paquete roto es un hueco, no el final.
                let n = o
                    .decoder
                    .decode_any(&self.packet, &mut self.ready[start..])
                    .unwrap_or(0);
                let cut = o.skip.min(n as u64) as usize;
                o.skip -= cut as u64;
                let keep = ((n - cut) as u64).min(o.left) as usize;
                o.left -= keep as u64;
                self.ready
                    .copy_within(start + 2 * cut..start + 2 * (cut + keep), start);
                self.ready.truncate(start + 2 * keep);
                true
            }
            Kind::Vorbis(v) => {
                if !v.ogg.packet(&self.data, &mut self.packet) {
                    return false;
                }
                let pcm = read_audio_packet_generic::<InterleavedSamples<f32>>(
                    &v.ident,
                    &v.setup,
                    &self.packet,
                    &mut v.previous,
                );
                if let Ok(pcm) = pcm {
                    let rate = v.ident.audio_sample_rate;
                    self.put(&pcm.samples, pcm.channel_count, rate);
                }
                true
            }
            Kind::Mp3 { at, decoder } => {
                let rest = self.data.get(*at..).unwrap_or(&[]);
                if rest.is_empty() {
                    return false;
                }
                let mut pcm = [0f32; MAX_SAMPLES_PER_FRAME];
                let (used, result) = decoder.decode(rest, &mut pcm);
                *at += used;
                if let Ok(info) = result {
                    let channels = usize::from(info.channels.num());
                    let n = (info.samples_produced * channels).min(pcm.len());
                    self.put(&pcm[..n], channels, info.sample_rate);
                }
                used > 0
            }
        }
    }

    /// PCM intercalado a cualquier frecuencia → `ready`.
    fn put(&mut self, pcm: &[f32], channels: usize, rate: u32) {
        let Some(frames) = pcm.len().checked_div(channels) else {
            return;
        };
        let pair = |i: usize| {
            let f = &pcm[i * channels..];
            [f[0], if channels > 1 { f[1] } else { f[0] }]
        };
        if rate == crate::SAMPLE_RATE {
            self.ready.extend((0..frames).flat_map(pair));
            return;
        }
        if self.resampler.as_ref().is_none_or(|r| r.0 != rate) {
            self.resampler = Resampler::file(rate).map(|r| (rate, r));
        }
        let Some((_, resampler)) = &mut self.resampler else {
            return;
        };
        let stereo: Vec<f32> = (0..frames).flat_map(pair).collect();
        let mut part = [0.; 512];
        let mut input = &stereo[..];
        loop {
            let (read, written) = resampler.process(input, &mut part);
            input = &input[read..];
            self.ready.extend_from_slice(&part[..written]);
            if read == 0 && written == 0 {
                break;
            }
        }
    }
}

/// Lo que ocupa la etiqueta ID3v2 del principio.
fn id3_len(data: &[u8]) -> usize {
    match data.get(..10) {
        Some(h) if h.starts_with(b"ID3") => {
            10 + h[6..]
                .iter()
                .fold(0, |n, &b| (n << 7) | usize::from(b & 0x7f))
        }
        _ => 0,
    }
}

/// Muestras a 48 kHz de un paquete Opus, por su primer byte (RFC 6716, 3.1).
fn opus_samples(packet: &[u8]) -> u64 {
    let Some(&toc) = packet.first() else {
        return 0;
    };
    let config = toc >> 3;
    let frame = match config {
        0..=11 => [480, 960, 1920, 2880][usize::from(config % 4)],
        12..=15 => [480, 960][usize::from(config % 2)],
        _ => [120, 240, 480, 960][usize::from(config % 4)],
    };
    let count = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => packet.get(1).map_or(0, |b| u64::from(b & 0x3f)),
    };
    frame * count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Encoder, FRAME_SAMPLES, OggWriter};

    /// Un tono de `hz` que cambia a `then` a la mitad.
    fn note(frames: usize, hz: f32, then: f32) -> Arc<[u8]> {
        let mut e = Encoder::note().unwrap();
        let mut w = OggWriter::new(1, e.lookahead() as u16);
        let mut buf = [0; 1500];
        for f in 0..=frames {
            let mut pcm = [0.; FRAME_SAMPLES];
            for (i, x) in pcm.iter_mut().enumerate().filter(|_| f < frames) {
                let t = (f * FRAME_SAMPLES + i) as f32 / 48_000.;
                let hz = if f < frames / 2 { hz } else { then };
                *x = (t * hz * std::f32::consts::TAU).sin() * 0.5;
            }
            let n = e.encode(&pcm, &mut buf).unwrap();
            w.push(&buf[..n]);
        }
        w.finish((frames * FRAME_SAMPLES) as u64).into()
    }

    fn all(c: &mut Clip) -> Vec<f32> {
        let mut out = Vec::new();
        let mut f = [0.; 2 * FRAME_SAMPLES];
        while c.frame(&mut f) {
            out.extend(f.iter().step_by(2));
            assert!(out.len() < 48_000 * 60);
        }
        out
    }

    fn hz(x: &[f32]) -> f32 {
        x.windows(2).filter(|w| w[0] <= 0. && w[1] > 0.).count() as f32 * 48_000. / x.len() as f32
    }

    #[test]
    fn a_recorded_note_plays_back_whole() {
        let data = note(100, 440., 440.);
        // 32 kbps: unos 4 KB por segundo.
        assert!(data.len() < 14_000, "{}", data.len());
        let mut c = Clip::open(data).unwrap();
        assert_eq!(c.samples(), Some(96_000));
        let pcm = all(&mut c);
        assert_eq!(pcm.len(), 96_000);
        assert!((hz(&pcm[4800..91_200]) - 440.).abs() < 3.);
        let peak = pcm.iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!((0.4..0.65).contains(&peak), "{peak}");
    }

    #[test]
    fn seeking_lands_where_asked() {
        let mut c = Clip::open(note(100, 300., 900.)).unwrap();
        assert!(c.seek(60_000));
        let pcm = all(&mut c);
        assert!((36_000..36_000 + 960).contains(&pcm.len()), "{}", pcm.len());
        assert!((hz(&pcm[..24_000]) - 900.).abs() < 8.);
        assert!(c.seek(0));
        let pcm = all(&mut c);
        assert!((hz(&pcm[2400..40_000]) - 300.).abs() < 8.);
        assert!(c.seek(u64::MAX));
        assert!(all(&mut c).is_empty());
    }

    #[test]
    fn garbage_is_refused_or_ends() {
        assert!(Clip::open(Arc::from(&b"RIFFxxxx"[..])).is_none());
        assert!(Clip::open(Arc::from(&b""[..])).is_none());
        assert!(Clip::open(Arc::from(&b"\xff"[..])).is_none());
        let good = note(10, 440., 440.);
        for i in (0..good.len()).step_by(3) {
            let mut bad = good.to_vec();
            bad[i] ^= 0x5a;
            if let Some(mut c) = Clip::open(bad.into()) {
                let mut f = [0.; 2 * FRAME_SAMPLES];
                for _ in 0..40 {
                    c.frame(&mut f);
                }
            }
        }
        let mut junk = vec![0xff, 0xfb, 0x90, 0x64];
        junk.resize(5000, 0x11);
        all(&mut Clip::open(junk.into()).unwrap());
    }

    /// Archivos de verdad, fuera del repositorio: `DL_CLIP=ruta;ruta`.
    #[test]
    fn real_files() {
        for path in std::env::var("DL_CLIP").iter().flat_map(|p| p.split(';')) {
            let mut c = Clip::open(std::fs::read(path).unwrap().into()).unwrap();
            let pcm = all(&mut c);
            let peak = pcm.iter().fold(0f32, |m, x| m.max(x.abs()));
            println!("{path}: {:.2} s, pico {peak:.2}", pcm.len() as f32 / 48e3);
            assert!(pcm.len() > 4800 && (0.02..2.).contains(&peak));
        }
    }

    #[test]
    fn opus_packet_lengths() {
        // SILK 20 ms, CELT 20 ms ×2 y un código 3 con tres tramas.
        assert_eq!(opus_samples(&[1 << 3]), 960);
        assert_eq!(opus_samples(&[(31 << 3) | 1]), 1920);
        assert_eq!(opus_samples(&[(31 << 3) | 3, 3]), 2880);
        assert_eq!(opus_samples(&[]), 0);
    }
}
