//! Contenedor Ogg, lo justo: escribir un mensaje de voz (Opus mono) y leer
//! los paquetes del primer flujo de un archivo ajeno. El lector nunca se
//! sale de los datos ni reserva más que un paquete.

/// Paquete más grande que se acepta (las tablas de Vorbis son lo mayor).
const MAX_PACKET: usize = 256 * 1024;
const HEADER: usize = 27;

const CRC: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut r = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            r = (r << 1) ^ (if r >> 31 == 1 { 0x04c1_1db7 } else { 0 });
            bit += 1;
        }
        table[i] = r;
        i += 1;
    }
    table
};

fn crc(data: &[u8]) -> u32 {
    data.iter()
        .fold(0, |r, &b| (r << 8) ^ CRC[((r >> 24) as u8 ^ b) as usize])
}

/// Tramas de 20 ms por página: un segundo.
const PAGE_PACKETS: usize = 50;

/// Escribe un Ogg Opus mono en memoria, paquete a paquete.
pub struct OggWriter {
    out: Vec<u8>,
    lacing: Vec<u8>,
    body: Vec<u8>,
    serial: u32,
    page: u32,
    granule: u64,
    pre_skip: u64,
}

impl OggWriter {
    /// `pre_skip`: el retardo del codificador, en muestras.
    pub fn new(serial: u32, pre_skip: u16) -> Self {
        let mut w = Self {
            out: Vec::new(),
            lacing: Vec::with_capacity(PAGE_PACKETS),
            body: Vec::new(),
            serial,
            page: 0,
            granule: 0,
            pre_skip: pre_skip.into(),
        };
        let mut head = Vec::with_capacity(19);
        head.extend_from_slice(b"OpusHead\x01\x01");
        head.extend_from_slice(&pre_skip.to_le_bytes());
        head.extend_from_slice(&48_000u32.to_le_bytes());
        head.extend_from_slice(&[0, 0, 0]);
        w.add(&head);
        w.flush(2, 0);
        let mut tags = Vec::with_capacity(22);
        tags.extend_from_slice(b"OpusTags");
        tags.extend_from_slice(&6u32.to_le_bytes());
        tags.extend_from_slice(b"DisCol");
        tags.extend_from_slice(&0u32.to_le_bytes());
        w.add(&tags);
        w.flush(0, 0);
        w
    }

    fn add(&mut self, packet: &[u8]) {
        for _ in 0..packet.len() / 255 {
            self.lacing.push(255);
        }
        self.lacing.push((packet.len() % 255) as u8);
        self.body.extend_from_slice(packet);
    }

    fn flush(&mut self, flags: u8, granule: u64) {
        let start = self.out.len();
        self.out.extend_from_slice(b"OggS\0");
        self.out.push(flags);
        self.out.extend_from_slice(&granule.to_le_bytes());
        self.out.extend_from_slice(&self.serial.to_le_bytes());
        self.out.extend_from_slice(&self.page.to_le_bytes());
        self.out.extend_from_slice(&[0; 4]);
        self.out.push(self.lacing.len() as u8);
        self.out.append(&mut self.lacing);
        self.out.append(&mut self.body);
        let sum = crc(&self.out[start..]);
        self.out[start + 22..start + 26].copy_from_slice(&sum.to_le_bytes());
        self.page += 1;
    }

    /// Un paquete Opus de 20 ms (menos de 1275 bytes).
    pub fn push(&mut self, packet: &[u8]) {
        // Se vacía antes de añadir: la última página queda para `finish`.
        if !self.lacing.is_empty() && self.lacing.len() + packet.len() / 255 + 1 > PAGE_PACKETS {
            self.flush(0, self.granule);
        }
        self.add(packet);
        self.granule += crate::FRAME_SAMPLES as u64;
    }

    /// Bytes escritos hasta ahora.
    pub fn size(&self) -> usize {
        self.out.len() + self.body.len()
    }

    /// Cierra el flujo: suenan exactamente `samples` muestras.
    pub fn finish(mut self, samples: u64) -> Vec<u8> {
        let end = (self.pre_skip + samples).min(self.granule);
        self.flush(4, end);
        self.out.shrink_to_fit();
        self.out
    }
}

/// Posición de lectura dentro de unos datos Ogg que guarda el llamador.
#[derive(Default, Clone)]
pub struct OggReader {
    /// Siguiente página.
    page: usize,
    serial: Option<u32>,
    /// Tabla de segmentos de la página actual: lo que queda por leer.
    segments: (usize, usize),
    body: usize,
}

struct Page<'a> {
    flags: u8,
    granule: u64,
    serial: u32,
    segments: (usize, usize),
    end: usize,
    lacing: &'a [u8],
}

fn page_at(data: &[u8], at: usize) -> Option<Page<'_>> {
    let h = data.get(at..at.checked_add(HEADER)?)?;
    if !h.starts_with(b"OggS\0") {
        return None;
    }
    let first = at + HEADER;
    let last = first + usize::from(h[26]);
    let lacing = data.get(first..last)?;
    Some(Page {
        flags: h[5],
        granule: u64::from_le_bytes(h[6..14].try_into().ok()?),
        serial: u32::from_le_bytes(h[14..18].try_into().ok()?),
        segments: (first, last),
        end: last + lacing.iter().map(|&s| usize::from(s)).sum::<usize>(),
        lacing,
    })
}

impl OggReader {
    /// Pasa a la siguiente página del flujo.
    fn turn(&mut self, data: &[u8], out: &mut Vec<u8>) -> bool {
        while let Some(p) = page_at(data, self.page) {
            self.page = p.end;
            if *self.serial.get_or_insert(p.serial) != p.serial {
                continue;
            }
            // Empieza paquete nuevo: lo que hubiera a medias se perdió.
            if p.flags & 1 == 0 {
                out.clear();
            }
            self.segments = p.segments;
            self.body = p.segments.1;
            return true;
        }
        false
    }

    /// El siguiente paquete, en `out`. `false` al acabar o si está roto.
    pub fn packet(&mut self, data: &[u8], out: &mut Vec<u8>) -> bool {
        out.clear();
        loop {
            while self.segments.0 < self.segments.1 {
                let Some(&len) = data.get(self.segments.0) else {
                    return false;
                };
                self.segments.0 += 1;
                let end = self.body + usize::from(len);
                let Some(part) = data.get(self.body..end) else {
                    return false;
                };
                if out.len() + part.len() > MAX_PACKET {
                    return false;
                }
                out.extend_from_slice(part);
                self.body = end;
                if len < 255 {
                    return true;
                }
            }
            if !self.turn(data, out) {
                return false;
            }
        }
    }

    /// Posición final del primer flujo, en muestras (sin decodificar).
    pub fn end_granule(data: &[u8]) -> Option<u64> {
        let (mut at, mut serial, mut last) = (0, None, None);
        while let Some(p) = page_at(data, at) {
            at = p.end;
            // En una página donde no termina ningún paquete no vale.
            if *serial.get_or_insert(p.serial) == p.serial
                && p.granule != u64::MAX
                && p.lacing.iter().any(|&s| s < 255)
            {
                last = Some(p.granule);
            }
        }
        last
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_the_reference() {
        // CRC-32 con polinomio 04C11DB7, inicio 0 y sin reflejar.
        assert_eq!(crc(b"123456789"), 0x89a1_897f);
    }

    #[test]
    fn written_packets_are_read_back() {
        let mut w = OggWriter::new(7, 312);
        let packets: Vec<Vec<u8>> = (0..130).map(|i| vec![i as u8; 1 + i * 7]).collect();
        for p in &packets {
            w.push(p);
        }
        let data = w.finish(130 * 960 - 400);
        assert_eq!(OggReader::end_granule(&data), Some(312 + 130 * 960 - 400));
        let mut r = OggReader::default();
        let mut p = Vec::new();
        assert!(r.packet(&data, &mut p) && p.starts_with(b"OpusHead"));
        assert!(r.packet(&data, &mut p) && p.starts_with(b"OpusTags"));
        for want in &packets {
            assert!(r.packet(&data, &mut p));
            assert_eq!(&p, want);
        }
        assert!(!r.packet(&data, &mut p));
        // Todas las sumas cuadran.
        let mut at = 0;
        while let Some(page) = page_at(&data, at) {
            let mut raw = data[at..page.end].to_vec();
            let sum = u32::from_le_bytes(raw[22..26].try_into().unwrap());
            raw[22..26].fill(0);
            assert_eq!(crc(&raw), sum);
            at = page.end;
        }
        assert_eq!(at, data.len());
    }

    #[test]
    fn broken_files_end_quietly() {
        let mut w = OggWriter::new(1, 0);
        w.push(&[1; 600]);
        let data = w.finish(960);
        let mut p = Vec::new();
        for cut in 0..data.len() {
            let mut r = OggReader::default();
            while r.packet(&data[..cut], &mut p) {}
        }
        for i in 0..data.len() {
            let mut bad = data.clone();
            bad[i] ^= 0xff;
            let mut r = OggReader::default();
            let mut n = 0;
            while r.packet(&bad, &mut p) {
                n += 1;
                assert!(n < 1000);
            }
            OggReader::end_granule(&bad);
        }
    }
}
