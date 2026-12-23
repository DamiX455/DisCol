//! Lo justo de MP4 para un vídeo H.264 en bucle: dónde está cada fotograma, y
//! guardar el que el usuario ha puesto.

use crate::h264::{Result, bounded_sps};
use std::ops::Range;

pub struct Track {
    pub sps: Range<usize>,
    pub pps: Range<usize>,
    pub frames: usize,
    /// Lo que dura cada fotograma, en microsegundos.
    pub every: u64,
    /// Tablas de tamaños, de trozos y de fotogramas por trozo.
    sizes: Range<usize>,
    chunks: Range<usize>,
    wide: bool,
    runs: Range<usize>,
}

/// Por dónde va la lectura, para no recorrer las tablas en cada fotograma.
#[derive(Clone, Copy, Default)]
pub struct Cursor {
    frame: usize,
    chunk: usize,
    run: usize,
    /// Fotogramas leídos del trozo y octetos que ocupan.
    inside: usize,
    offset: usize,
}

fn be32(d: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(*d.get(at..)?.first_chunk()?) as usize)
}

/// Las cajas que hay en `within`.
fn boxes(d: &[u8], within: Range<usize>) -> impl Iterator<Item = ([u8; 4], Range<usize>)> + '_ {
    let mut at = within.start;
    std::iter::from_fn(move || {
        if at + 8 > within.end {
            return None;
        }
        let name = *d.get(at + 4..)?.first_chunk()?;
        let (mut size, mut body) = (be32(d, at)?, at + 8);
        if size == 1 {
            size = be32(d, at + 8)?.checked_shl(32)? | be32(d, at + 12)?;
            body += 8;
        } else if size == 0 {
            size = within.end - at;
        }
        let end = at.checked_add(size)?;
        if end > within.end || end < body {
            return None;
        }
        at = end;
        Some((name, body..end))
    })
}

fn find(d: &[u8], within: Range<usize>, path: &[&[u8; 4]]) -> Option<Range<usize>> {
    let (name, rest) = path.split_first()?;
    let found = boxes(d, within).find(|b| b.0 == **name)?.1;
    if rest.is_empty() {
        Some(found)
    } else {
        find(d, found, rest)
    }
}

impl Track {
    pub fn open(d: &[u8]) -> Result<Track> {
        Self::parse(d).ok_or("no es un MP4 con vídeo H.264")
    }

    fn parse(d: &[u8]) -> Option<Track> {
        let moov = find(d, 0..d.len(), &[b"moov"])?;
        boxes(d, moov)
            .filter(|b| b.0 == *b"trak")
            .find_map(|(_, trak)| Self::video(d, trak))
    }

    fn video(d: &[u8], trak: Range<usize>) -> Option<Track> {
        let mdia = find(d, trak, &[b"mdia"])?;
        let clock = find(d, mdia.clone(), &[b"mdhd"])?;
        let scale = be32(
            d,
            clock.start + if *d.get(clock.start)? == 1 { 20 } else { 12 },
        )? as u64;
        let table = find(d, mdia, &[b"minf", b"stbl"])?;
        let part = |name| find(d, table.clone(), &[name]);
        let list = |r: Range<usize>, skip: usize, each: usize| -> Option<Range<usize>> {
            let n = be32(d, r.start + skip)?;
            let from = r.start + skip + 4;
            let to = from.checked_add(n.checked_mul(each)?)?;
            (to <= r.end).then_some(from..to)
        };
        let kinds = part(b"stsd")?;
        let entry = find(d, kinds.start + 8..kinds.end, &[b"avc1"])?;
        let config = find(d, entry.start + 78..entry.end, &[b"avcC"])?;
        // Los tamaños de cada NAL van en cuatro octetos.
        if d.get(config.start + 4)? & 3 != 3 {
            return None;
        }
        let sized = |at: usize| {
            let n = usize::from(u16::from_be_bytes(*d.get(at..)?.first_chunk()?));
            (at + 2 + n <= config.end).then_some(at + 2..at + 2 + n)
        };
        let sps = sized(config.start + 6)?;
        let pps = sized(sps.end + 1)?;
        let sizes = list(part(b"stsz")?, 8, 4)?;
        let (wide, chunks) = match part(b"stco") {
            Some(r) => (false, list(r, 4, 4)?),
            None => (true, list(part(b"co64")?, 4, 8)?),
        };
        let runs = list(part(b"stsc")?, 4, 12)?;
        let times = list(part(b"stts")?, 4, 8)?;
        let every = (be32(d, times.start + 4)? as u64 * 1_000_000).checked_div(scale)?;
        let frames = sizes.len() / 4;
        if frames == 0 || runs.is_empty() || !(4_000..=2_000_000).contains(&every) {
            return None;
        }
        Some(Track {
            sps,
            pps,
            frames,
            every,
            sizes,
            chunks,
            wide,
            runs,
        })
    }

    /// Dónde está el fotograma siguiente; tras el último, vuelve al primero.
    pub fn next(&self, d: &[u8], at: &mut Cursor) -> Result<Range<usize>> {
        self.step(d, at).ok_or("MP4 cortado")
    }

    fn step(&self, d: &[u8], at: &mut Cursor) -> Option<Range<usize>> {
        if at.frame == self.frames {
            *at = Cursor::default();
        }
        let run = self.runs.start + at.run * 12;
        let place = self.chunks.start + at.chunk * if self.wide { 8 } else { 4 };
        if place >= self.chunks.end {
            return None;
        }
        let base = if self.wide {
            be32(d, place)? << 32 | be32(d, place + 4)?
        } else {
            be32(d, place)?
        };
        let size = be32(d, self.sizes.start + at.frame * 4)?;
        let from = base.checked_add(at.offset)?;
        let range = from..from.checked_add(size)?;
        d.get(range.clone())?;
        at.frame += 1;
        at.inside += 1;
        at.offset += size;
        if at.inside >= be32(d, run + 4)? {
            at.chunk += 1;
            (at.inside, at.offset) = (0, 0);
            if run + 12 < self.runs.end && be32(d, run + 12)? == at.chunk + 1 {
                at.run += 1;
            }
        }
        Some(range)
    }
}

impl Cursor {
    /// Fotogramas leídos en esta vuelta.
    pub fn frame(&self) -> usize {
        self.frame
    }
}

/// Las NAL de un fotograma.
pub fn nals(frame: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = frame;
    std::iter::from_fn(move || {
        let (size, after) = rest.split_first_chunk::<4>()?;
        let (nal, after) = after.split_at_checked(u32::from_be_bytes(*size) as usize)?;
        rest = after;
        Some(nal)
    })
}

/// Guarda fotogramas H.264 (Annex B) en un MP4 de una sola pista.
#[derive(Default)]
pub struct Writer {
    data: Vec<u8>,
    sizes: Vec<u32>,
    sps: Vec<u8>,
    pps: Vec<u8>,
}

/// Las NAL de un fotograma en Annex B, sin sus prefijos.
fn units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mark = |d: &[u8]| d.windows(3).position(|p| p == [0, 0, 1]);
    let mut rest = mark(data).map_or(&[][..], |i| &data[i + 3..]);
    std::iter::from_fn(move || {
        let end = mark(rest).unwrap_or(rest.len());
        let nal = &rest[..end];
        rest = rest.get(end + 3..).unwrap_or_default();
        // Los ceros del final son del prefijo siguiente.
        nal.iter().rposition(|&b| b != 0).map(|last| &nal[..=last])
    })
}

fn boxed(name: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let size = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut out = (size as u32).to_be_bytes().to_vec();
    out.extend(name);
    parts.iter().for_each(|p| out.extend(*p));
    out
}

fn words(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|v| v.to_be_bytes()).collect()
}

impl Writer {
    pub fn push(&mut self, frame: &[u8]) {
        let before = self.data.len();
        for nal in units(frame) {
            match nal[0] & 31 {
                7 => self.sps = nal.to_vec(),
                8 => self.pps = nal.to_vec(),
                1 | 5 => {
                    self.data.extend((nal.len() as u32).to_be_bytes());
                    self.data.extend(nal);
                }
                _ => {}
            }
        }
        self.sizes.push((self.data.len() - before) as u32);
    }

    /// Octetos guardados.
    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn finish(self, fps: u32) -> Result<Vec<u8>> {
        let (sps, size) = bounded_sps(&self.sps, &self.pps)?;
        if self.sizes.contains(&0) || self.sizes.is_empty() || self.data.len() > 1 << 30 {
            return Err("fotograma vacío");
        }
        let frames = self.sizes.len() as u32;
        let (w, h) = (size.0 as u32, size.1 as u32);
        // El reloj cuenta fotogramas.
        let matrix = words(&[1 << 16, 0, 0, 0, 1 << 16, 0, 0, 0, 1 << 30]);
        let still = |n: usize| vec![0; n];
        let mvhd = [
            words(&[0, 0, 0, fps, frames, 1 << 16, 1 << 24, 0, 0]),
            matrix.clone(),
            still(24),
            words(&[2]),
        ];
        let tkhd = [
            words(&[3, 0, 0, 1, 0, frames, 0, 0, 0, 0]),
            matrix,
            words(&[w << 16, h << 16]),
        ];
        let avcc = [
            &[1, sps[1], sps[2], sps[3], 0xff, 0xe1][..],
            &(sps.len() as u16).to_be_bytes(),
            &sps,
            &[1],
            &(self.pps.len() as u16).to_be_bytes(),
            &self.pps,
        ];
        let avc1 = [
            words(&[
                0,
                1,
                0,
                0,
                0,
                0,
                w << 16 | h,
                72 << 16,
                72 << 16,
                0,
                1 << 16,
            ]),
            still(30),
            vec![0, 24, 255, 255],
            boxed(b"avcC", &avcc),
        ];
        let join = |parts: &[Vec<u8>]| parts.concat();
        let table = |name, head: &[u32], rows: &[u32]| boxed(name, &[&words(head), &words(rows)]);
        let ftyp = boxed(b"ftyp", &[b"isom\0\0\x02\0isomiso2avc1mp41"]);
        let first = ftyp.len() as u32 + 8;
        let stbl = [
            boxed(
                b"stsd",
                &[&words(&[0, 1]), &boxed(b"avc1", &[&join(&avc1)])],
            ),
            table(b"stts", &[0, 1], &[frames, 1]),
            table(b"stss", &[0, 1], &[1]),
            table(b"stsc", &[0, 1], &[1, frames, 1]),
            table(b"stsz", &[0, 0, frames], &self.sizes),
            table(b"stco", &[0, 1], &[first]),
        ];
        let dref = boxed(b"dref", &[&words(&[0, 1]), &table(b"url ", &[1], &[])]);
        let minf = [
            table(b"vmhd", &[1, 0, 0], &[]),
            boxed(b"dinf", &[&dref]),
            boxed(b"stbl", &[&join(&stbl)]),
        ];
        let mdia = [
            table(b"mdhd", &[0, 0, 0, fps, frames, 0x55c4 << 16], &[]),
            boxed(b"hdlr", &[&words(&[0, 0]), b"vide", &still(13)]),
            boxed(b"minf", &[&join(&minf)]),
        ];
        let trak = [
            boxed(b"tkhd", &[&join(&tkhd)]),
            boxed(b"mdia", &[&join(&mdia)]),
        ];
        let moov = [
            boxed(b"mvhd", &[&join(&mvhd)]),
            boxed(b"trak", &[&join(&trak)]),
        ];
        Ok([
            ftyp,
            boxed(b"mdat", &[&self.data]),
            boxed(b"moov", &[&join(&moov)]),
        ]
        .concat())
    }
}
