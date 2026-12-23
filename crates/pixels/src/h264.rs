//! Descodificador H.264 para los fondos en bucle. Solo entiende lo que
//! escribe `tools/fondos`: perfil base (CAVLC), una porción por fotograma, un
//! fotograma de referencia y sin filtro de bordes. Cualquier otra cosa es un
//! error, no una imagen rota.
//!
//! Los fotogramas se escriben uno sobre otro en un anillo: el nuevo empieza
//! unas filas por encima del anterior, las justas para que lo que aún hay que
//! leer de este siga entero. Así basta con la memoria de un fotograma
//! (3,3 MB a 1920×1080) en vez de los 27 MB de openh264.

#[rustfmt::skip]
mod tables;

use tables::*;

pub type Result<T> = std::result::Result<T, &'static str>;
type Mv = [i16; 2];

/// Lector de bits que se salta los octetos de relleno de H.264 (00 00 03).
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    acc: u64,
    left: u32,
    zeros: u8,
    /// Octetos inventados tras el final.
    past: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Bits<'a> {
        let mut bits = Bits {
            data,
            at: 0,
            acc: 0,
            left: 0,
            zeros: 0,
            past: 0,
        };
        bits.fill();
        bits
    }

    /// Deja al menos 57 bits en `acc`.
    #[inline]
    fn fill(&mut self) {
        while self.left <= 56 {
            let byte = match self.data.get(self.at) {
                Some(3) if self.zeros >= 2 => {
                    self.zeros = 0;
                    self.at += 1;
                    continue;
                }
                Some(&b) => b,
                None => {
                    self.past += 1;
                    0
                }
            };
            self.at += 1;
            self.zeros = if byte == 0 {
                (self.zeros + 1).min(2)
            } else {
                0
            };
            self.acc |= u64::from(byte) << (56 - self.left);
            self.left += 8;
        }
    }

    #[inline]
    fn need(&mut self, n: u32) {
        if self.left < n {
            self.fill();
        }
    }

    #[inline]
    fn skip(&mut self, n: u32) {
        self.acc <<= n;
        self.left -= n;
    }

    #[inline]
    fn peek(&self, n: u32) -> usize {
        (self.acc >> (64 - n)) as usize
    }

    /// `n` bits, de 1 a 32.
    #[inline]
    fn get(&mut self, n: u32) -> u32 {
        self.need(n);
        let v = self.peek(n) as u32;
        self.skip(n);
        v
    }

    #[inline]
    fn flag(&mut self) -> bool {
        self.get(1) == 1
    }

    #[inline]
    fn ue(&mut self) -> Result<u32> {
        self.need(41);
        let zeros = self.acc.leading_zeros();
        if zeros > 20 {
            return Err("código demasiado largo");
        }
        let n = 2 * zeros + 1;
        let v = self.peek(n) as u32 - 1;
        self.skip(n);
        Ok(v)
    }

    #[inline]
    fn se(&mut self) -> Result<i32> {
        let v = self.ue()? as i32;
        Ok(if v & 1 == 1 { (v + 1) / 2 } else { -(v / 2) })
    }

    /// Se ha leído más allá del final.
    fn dry(&self) -> bool {
        self.past * 8 > self.left
    }

    /// Al principio del octeto siguiente.
    fn align(&mut self) {
        let n = self.left % 8;
        if n > 0 {
            self.skip(n);
        }
    }
}

/// Lo que hace falta del SPS y el PPS.
#[derive(Clone, Copy)]
struct Header {
    mbs: (usize, usize),
    /// Lo que se ve: ancho y alto recortados.
    size: (usize, usize),
    frame_num_bits: u32,
    poc_type: u32,
    poc_bits: u32,
    /// Filas que puede bajar o subir un vector.
    reach: usize,
    qp: i32,
    chroma_qp: i32,
    bottom_poc: bool,
    deblock_control: bool,
    redundant: bool,
}

fn header(sps: &[u8], pps: &[u8]) -> Result<Header> {
    let mut b = Bits::new(sps.get(1..).ok_or("SPS vacío")?);
    let profile = b.get(8);
    b.get(16);
    b.ue()?;
    if profile != 66 {
        return Err("perfil distinto del base");
    }
    let frame_num_bits = b.ue()? + 4;
    let poc_type = b.ue()?;
    let poc_bits = if poc_type == 0 { b.ue()? + 4 } else { 0 };
    if frame_num_bits > 16 || poc_bits > 16 || poc_type == 1 || poc_type > 2 {
        return Err("orden de fotogramas desconocido");
    }
    if b.ue()? > 1 {
        return Err("más de un fotograma de referencia");
    }
    b.flag();
    let mbs = (b.ue()? as usize + 1, b.ue()? as usize + 1);
    if mbs.0 > 256 || mbs.1 > 256 {
        return Err("vídeo demasiado grande");
    }
    if !b.flag() {
        return Err("vídeo entrelazado");
    }
    b.flag();
    let mut size = (mbs.0 * 16, mbs.1 * 16);
    if b.flag() {
        let crop = [
            b.ue()? as usize,
            b.ue()? as usize,
            b.ue()? as usize,
            b.ue()? as usize,
        ];
        // Solo sobra por la derecha y por abajo.
        if crop[0] != 0 || crop[2] != 0 || crop[1] * 2 >= size.0 || crop[3] * 2 >= size.1 {
            return Err("recorte desconocido");
        }
        size = (size.0 - crop[1] * 2, size.1 - crop[3] * 2);
    }
    let reach = if b.flag() { reach(&mut b)? } else { None };
    if b.dry() {
        return Err("SPS cortado");
    }

    let mut b = Bits::new(pps.get(1..).ok_or("PPS vacío")?);
    b.ue()?;
    b.ue()?;
    if b.flag() {
        return Err("CABAC");
    }
    let bottom_poc = b.flag();
    if b.ue()? != 0 {
        return Err("grupos de porciones");
    }
    let refs = b.ue()?;
    b.ue()?;
    let weighted = b.get(3);
    let qp = 26 + b.se()?;
    b.se()?;
    let chroma_qp = b.se()?;
    let deblock_control = b.flag();
    let constrained = b.flag();
    let redundant = b.flag();
    if refs != 0 || weighted != 0 || constrained || !(0..52).contains(&qp) || b.dry() {
        return Err("PPS desconocido");
    }
    if !(-12..=12).contains(&chroma_qp) {
        return Err("PPS desconocido");
    }
    Ok(Header {
        mbs,
        size,
        frame_num_bits,
        poc_type,
        poc_bits,
        reach: reach.unwrap_or(usize::MAX),
        qp,
        chroma_qp,
        bottom_poc,
        deblock_control,
        redundant,
    })
}

/// Del VUI interesa una sola cosa: cuánto se mueven los vectores en vertical.
fn reach(b: &mut Bits) -> Result<Option<usize>> {
    if b.flag() && b.get(8) == 255 {
        b.get(32);
    }
    if b.flag() {
        b.flag();
    }
    if b.flag() {
        b.get(4);
        if b.flag() {
            b.get(24);
        }
    }
    if b.flag() {
        b.ue()?;
        b.ue()?;
    }
    if b.flag() {
        b.get(32);
        b.get(32);
        b.flag();
    }
    // Los datos del HRD no los escribe nadie que no los necesite.
    if b.flag() || b.flag() {
        return Ok(None);
    }
    b.flag();
    if !b.flag() {
        return Ok(None);
    }
    b.flag();
    for _ in 0..3 {
        b.ue()?;
    }
    let vertical = b.ue()?;
    Ok((vertical <= 16).then(|| (1 << vertical) / 4))
}

/// El mismo SPS diciendo que ningún vector baja ni sube más de `REACH` filas,
/// y el tamaño del vídeo. openh264 no lo cuenta, y sin saberlo el anillo
/// ocuparía el doble.
pub fn bounded_sps(sps: &[u8], pps: &[u8]) -> Result<(Vec<u8>, (usize, usize))> {
    let head = header(sps, pps)?;
    let mut bits: Vec<bool> = Vec::new();
    let ue = |bits: &mut Vec<bool>, v: usize| {
        let n = (v + 1).ilog2();
        bits.extend(std::iter::repeat_n(false, n as usize));
        bits.extend((0..=n).rev().map(|i| (v + 1) >> i & 1 == 1));
    };
    ue(&mut bits, 0);
    ue(&mut bits, head.frame_num_bits as usize - 4);
    ue(&mut bits, head.poc_type as usize);
    if head.poc_type == 0 {
        ue(&mut bits, head.poc_bits as usize - 4);
    }
    ue(&mut bits, 1);
    bits.push(false);
    ue(&mut bits, head.mbs.0 - 1);
    ue(&mut bits, head.mbs.1 - 1);
    // Sin entrelazar, y lo que sobra por la derecha y por abajo.
    bits.extend([true, true, true]);
    for spare in [
        0,
        head.mbs.0 * 16 - head.size.0,
        0,
        head.mbs.1 * 16 - head.size.1,
    ] {
        ue(&mut bits, spare / 2);
    }
    // Del VUI, solo los límites.
    bits.push(true);
    bits.extend([false; 8]);
    bits.extend([true, true]);
    for v in [0, 0, 13, (REACH * 4).ilog2() as usize, 0, 1] {
        ue(&mut bits, v);
    }
    bits.push(true);
    let mut out = sps[..4].to_vec();
    let mut zeros = 0;
    for byte in bits.chunks(8) {
        let byte = byte
            .iter()
            .enumerate()
            .fold(0, |b, (i, &on)| b | u8::from(on) << (7 - i));
        if zeros == 2 && byte <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    Ok((out, head.size))
}

/// Hasta dónde llegan los vectores de openh264.
const REACH: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Kind {
    #[default]
    None,
    Intra,
    Inter,
}

/// El borde de un macrobloque que ven sus vecinos.
#[derive(Clone, Copy, Default)]
struct Edge {
    kind: Kind,
    mv: [Mv; 4],
    /// Coeficientes por bloque: cuatro de luma y dos de cada croma.
    count: [u8; 8],
    mode: [u8; 4],
}

/// Los vectores de los vecinos y del propio macrobloque, en bloques de 4×4.
struct Motion {
    mv: [[Mv; 6]; 5],
    /// 0: hay vector; -1: vecino sin vector; -2: no existe o aún no se sabe.
    have: [[i8; 6]; 5],
}

impl Motion {
    fn new(left: &Edge, top: &Edge, corner: (Kind, Mv), right: Option<&Edge>) -> Motion {
        let code = |k: Kind| match k {
            Kind::None => -2,
            Kind::Intra => -1,
            Kind::Inter => 0,
        };
        let mut m = Motion {
            mv: [[[0; 2]; 6]; 5],
            have: [[-2; 6]; 5],
        };
        m.have[0][0] = code(corner.0);
        m.mv[0][0] = corner.1;
        for i in 0..4 {
            m.have[0][i + 1] = code(top.kind);
            m.mv[0][i + 1] = top.mv[i];
            m.have[i + 1][0] = code(left.kind);
            m.mv[i + 1][0] = left.mv[i];
        }
        if let Some(right) = right {
            m.have[0][5] = code(right.kind);
            m.mv[0][5] = right.mv[0];
        }
        m
    }

    /// Vecinos de la izquierda, de arriba y de arriba a la derecha.
    fn around(&self, x: usize, y: usize, w: usize) -> [(i8, Mv); 3] {
        let at = |y: usize, x: usize| (self.have[y][x], self.mv[y][x]);
        let mut c = at(y, x + 1 + w);
        if c.0 == -2 {
            c = at(y, x);
        }
        [at(y + 1, x), at(y, x + 1), c]
    }

    fn median(&self, x: usize, y: usize, w: usize) -> Mv {
        let [a, b, c] = self.around(x, y, w);
        let mut one = [a, b, c].into_iter().filter(|n| n.0 == 0);
        match one.clone().count() {
            1 => return one.next().unwrap().1,
            0 if b.0 == -2 && c.0 == -2 => return a.1,
            _ => {}
        }
        std::array::from_fn(|i| {
            let (a, b, c) = (a.1[i], b.1[i], c.1[i]);
            a.max(b).min(a.min(b).max(c))
        })
    }

    fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, mv: Mv) {
        for j in y + 1..=y + h {
            self.mv[j][x + 1..=x + w].fill(mv);
            self.have[j][x + 1..=x + w].fill(0);
        }
    }
}

struct Plane {
    px: Vec<u8>,
    stride: usize,
    /// Filas del anillo y de la imagen.
    ring: usize,
    height: usize,
}

impl Plane {
    fn new(stride: usize, height: usize, gap: usize) -> Plane {
        let ring = height + gap;
        // El margen final deja copiar de 24 en 24 desde cualquier sitio.
        Plane {
            px: vec![0; ring * stride + 32],
            stride,
            ring,
            height,
        }
    }

    #[inline]
    fn row(&self, first: usize, y: usize) -> usize {
        let y = first + y;
        (if y >= self.ring { y - self.ring } else { y }) * self.stride
    }

    /// Un trozo de la imagen que empieza en la fila `first` del anillo. Si se
    /// sale, se copia a `out` (filas de `CUT`) con el borde repetido; si no, se
    /// lee donde está.
    #[inline]
    fn piece<'a>(
        &'a self,
        first: usize,
        (x, y): (i32, i32),
        (w, h): (usize, usize),
        out: &'a mut Cut,
    ) -> Piece<'a> {
        let inside = x >= 0 && x as usize + w <= self.stride;
        if inside && y >= 0 && y as usize + h <= self.height {
            let from = self.row(first, y as usize);
            if from + h * self.stride <= self.ring * self.stride {
                return Piece {
                    px: &self.px[from + x as usize..],
                    pitch: self.stride,
                };
            }
        }
        for (j, out) in out.as_chunks_mut::<CUT>().0[..h].iter_mut().enumerate() {
            let y = (y + j as i32).clamp(0, self.height as i32 - 1) as usize;
            let line = &self.px[self.row(first, y)..][..self.stride];
            for (i, out) in out[..w].iter_mut().enumerate() {
                *out = line[(x + i as i32).clamp(0, self.stride as i32 - 1) as usize];
            }
        }
        Piece {
            px: out,
            pitch: CUT,
        }
    }
}

/// Un trozo de 21×21 con sitio para leer cada fila de 24 en 24.
const CUT: usize = 24;
type Cut = [u8; CUT * 22];

pub struct Decoder {
    head: Header,
    luma: Plane,
    chroma: [Plane; 2],
    /// Filas entre un fotograma y el siguiente en el anillo.
    gap: usize,
    /// Fila del anillo donde empieza el último fotograma.
    first: usize,
    top: Vec<Edge>,
    /// Macrobloques que han cambiado desde la última vez que se miró, un bit
    /// por columna.
    changed: Vec<[u64; 4]>,
    ready: bool,
    /// El procesador tiene lo que piden las funciones de `both!`.
    pub(crate) fast: bool,
}

#[cfg(target_arch = "x86_64")]
fn fast() -> bool {
    use std::arch::is_x86_feature_detected as has;
    has!("avx2") && has!("bmi1") && has!("bmi2") && has!("lzcnt")
}
#[cfg(not(target_arch = "x86_64"))]
fn fast() -> bool {
    false
}

/// Una función compilada dos veces: para cualquier procesador y para los que
/// tienen AVX2, que descodifican una quinta parte más deprisa.
macro_rules! both {
    ($name:ident, $fast:ident, $any:ident $(<$w:ident>)?, ($($a:ident: $t:ty),*) $(-> $r:ty)?) => {
        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = "avx2,bmi1,bmi2,lzcnt")]
        fn $fast $(<const $w: usize>)? ($($a: $t),*) $(-> $r)? {
            $any $(::<$w>)? ($($a),*)
        }
        #[inline]
        fn $name $(<const $w: usize>)? (_fast: bool, $($a: $t),*) $(-> $r)? {
            #[cfg(target_arch = "x86_64")]
            if _fast {
                // SAFETY: solo es cierto si el procesador lo tiene (`fast`).
                return unsafe { $fast $(::<$w>)? ($($a),*) };
            }
            $any $(::<$w>)? ($($a),*)
        }
    };
}
both!(add, add_fast, add_any, (px: &mut [u8], to: usize, stride: usize, c: &mut [i32; 16]));
both!(quarter, quarter_fast, quarter_any<W>, (src: Piece, fx: i32, fy: i32, h: usize, out: &mut Block));
both!(eighth, eighth_fast, eighth_any<W>, (src: Piece, fx: i32, fy: i32, h: usize, out: &mut Block));
both!(coefficients, coefficients_fast, coefficients_any, (b: &mut Bits, table: usize, from: usize, max: usize, scale: Option<(&[i32; 16], u32)>, out: &mut [i32; 16]) -> Result<u8>);

/// Un fotograma por filas de macrobloques, para convertirlo sin copiarlo.
pub struct Strip<'a> {
    pub luma: &'a [u8],
    pub chroma: [&'a [u8]; 2],
    /// De luma; el de croma es la mitad.
    pub stride: usize,
    /// Filas de luma que se ven.
    pub rows: usize,
}

impl Decoder {
    pub fn new(sps: &[u8], pps: &[u8]) -> Result<Decoder> {
        let head = header(sps, pps)?;
        let (w, h) = (head.mbs.0 * 16, head.mbs.1 * 16);
        // Alcance del vector, más el propio macrobloque y las tres filas de
        // más que lee el filtro de medio píxel.
        let gap = (head.reach.min(h) + 16 + 3).next_multiple_of(16);
        Ok(Decoder {
            head,
            luma: Plane::new(w, h, gap),
            chroma: [
                Plane::new(w / 2, h / 2, gap / 2),
                Plane::new(w / 2, h / 2, gap / 2),
            ],
            gap,
            first: 0,
            top: vec![Edge::default(); head.mbs.0],
            changed: vec![[0; 4]; head.mbs.1],
            ready: false,
            fast: fast(),
        })
    }

    /// Lo que se ve, en píxeles.
    pub fn size(&self) -> (usize, usize) {
        self.head.size
    }

    pub fn strips(&self) -> usize {
        self.head.mbs.1
    }

    /// Las 16 filas de la tira `i` del último fotograma.
    pub fn strip(&self, i: usize) -> Strip<'_> {
        let half = self.luma.stride / 2;
        let c = |p: &'_ Plane| p.row(self.first / 2, i * 8);
        Strip {
            luma: &self.luma.px[self.luma.row(self.first, i * 16)..][..16 * half * 2],
            chroma: [
                &self.chroma[0].px[c(&self.chroma[0])..][..8 * half],
                &self.chroma[1].px[c(&self.chroma[1])..][..8 * half],
            ],
            stride: self.luma.stride,
            rows: (self.head.size.1.saturating_sub(i * 16)).min(16),
        }
    }

    /// Columnas de la tira `i` que han cambiado, un bit por macrobloque, y a
    /// partir de aquí ninguna.
    pub fn take_changed(&mut self, i: usize) -> [u64; 4] {
        std::mem::take(&mut self.changed[i])
    }

    /// Todo está por mirar otra vez.
    pub fn touch(&mut self) {
        self.changed.fill([!0; 4]);
    }

    /// Descodifica una NAL sin su prefijo. `false`: no era un fotograma.
    pub fn decode(&mut self, nal: &[u8]) -> Result<bool> {
        let (&kind, data) = nal.split_first().ok_or("NAL vacía")?;
        let idr = match kind & 31 {
            1 => false,
            5 => true,
            _ => return Ok(false),
        };
        if kind >> 5 & 3 == 0 {
            return Err("fotograma que no sirve de referencia");
        }
        let mut b = Bits::new(data);
        let (intra, qp) = self.slice_header(&mut b, idr)?;
        if !intra && !self.ready {
            return Err("falta el fotograma completo");
        }
        let last = self.first;
        self.first = (last + self.luma.ring - self.gap) % self.luma.ring;
        self.ready = false;
        Frame {
            dec: self,
            b,
            last,
            qp,
            left: Edge::default(),
            corner: (Kind::None, [0; 2]),
        }
        .slice(intra)?;
        self.ready = true;
        Ok(true)
    }

    fn slice_header(&self, b: &mut Bits, idr: bool) -> Result<(bool, i32)> {
        let h = &self.head;
        if b.ue()? != 0 {
            return Err("más de una porción por fotograma");
        }
        let intra = match b.ue()? {
            0 | 5 => false,
            2 | 7 => true,
            _ => return Err("tipo de porción desconocido"),
        };
        b.ue()?;
        b.get(h.frame_num_bits);
        if idr {
            b.ue()?;
        }
        if h.poc_type == 0 {
            b.get(h.poc_bits);
            if h.bottom_poc {
                b.se()?;
            }
        }
        if h.redundant {
            b.ue()?;
        }
        if !intra {
            if b.flag() && b.ue()? != 0 {
                return Err("más de un fotograma de referencia");
            }
            if b.flag() {
                // Con una sola referencia, el orden la deja donde estaba.
                loop {
                    match b.ue()? {
                        0 | 1 => _ = b.ue()?,
                        3 => break,
                        _ => return Err("referencia a largo plazo"),
                    }
                }
            }
        }
        if idr {
            b.get(2);
        } else if b.flag() {
            return Err("referencias marcadas a mano");
        }
        let qp = h.qp + b.se()?;
        if !(0..52).contains(&qp) {
            return Err("cuantificador imposible");
        }
        if !h.deblock_control || b.ue()? != 1 {
            return Err("vídeo con filtro de bordes");
        }
        Ok((intra, qp))
    }
}

/// Descodificación de un fotograma.
struct Frame<'a, 'b> {
    dec: &'a mut Decoder,
    b: Bits<'b>,
    /// Fila del anillo del fotograma anterior.
    last: usize,
    qp: i32,
    left: Edge,
    corner: (Kind, Mv),
}

/// Dónde está cada macrobloque.
#[derive(Clone, Copy)]
struct At {
    x: usize,
    y: usize,
    luma: usize,
    chroma: usize,
}

/// Bloques de 4×4 en el orden en que vienen.
const ORDER: [(usize, usize); 16] = [
    (0, 0),
    (1, 0),
    (0, 1),
    (1, 1),
    (2, 0),
    (3, 0),
    (2, 1),
    (3, 1),
    (0, 2),
    (1, 2),
    (0, 3),
    (1, 3),
    (2, 2),
    (3, 2),
    (2, 3),
    (3, 3),
];

/// Vecino que no existe, en la cuenta de coeficientes.
const NONE: u8 = 64;

impl Frame<'_, '_> {
    fn slice(mut self, intra: bool) -> Result<()> {
        let (w, h) = self.dec.head.mbs;
        self.dec.top.fill(Edge::default());
        let mut run = if intra { 0 } else { self.b.ue()? as usize };
        for y in 0..h {
            self.left = Edge::default();
            self.corner = (Kind::None, [0; 2]);
            let luma = self.dec.luma.row(self.dec.first, y * 16);
            let chroma = self.dec.chroma[0].row(self.dec.first / 2, y * 8);
            // Primer macrobloque de una racha idéntica al fotograma anterior.
            let mut same = None;
            for x in 0..w {
                let at = At {
                    x,
                    y,
                    luma: luma + x * 16,
                    chroma: chroma + x * 8,
                };
                let edge = if run > 0 {
                    run -= 1;
                    let mv = self.skip_vector(x);
                    if mv == [0; 2] {
                        same.get_or_insert(x);
                    } else {
                        self.keep(same.take(), at);
                        self.mark(at);
                        self.predict(at, 0, 0, 16, 16, mv);
                    }
                    Edges::inter(mv)
                } else {
                    self.keep(same.take(), at);
                    self.mark(at);
                    let edges = self.macroblock(at, intra)?;
                    if self.b.dry() {
                        return Err("fotograma cortado");
                    }
                    if !intra && (y, x) != (h - 1, w - 1) {
                        run = self.b.ue()? as usize;
                    }
                    edges
                };
                let above = &mut self.dec.top[x];
                self.corner = (above.kind, above.mv[3]);
                *above = edge.bottom;
                self.left = edge.right;
            }
            self.keep(
                same,
                At {
                    x: w,
                    y,
                    luma,
                    chroma,
                },
            );
        }
        Ok(())
    }

    fn mark(&mut self, at: At) {
        self.dec.changed[at.y][at.x / 64] |= 1 << (at.x % 64);
    }

    /// Copia de una vez los macrobloques `from..at.x`, que no han cambiado.
    fn keep(&mut self, from: Option<usize>, at: At) {
        let Some(from) = from else { return };
        let (first, last) = (self.dec.first, self.last);
        let copy = |p: &mut Plane, first: usize, last: usize, side: usize| {
            for j in 0..side {
                let to = p.row(first, at.y * side + j) + from * side;
                let src = p.row(last, at.y * side + j) + from * side;
                p.px.copy_within(src..src + (at.x - from) * side, to);
            }
        };
        copy(&mut self.dec.luma, first, last, 16);
        for p in &mut self.dec.chroma {
            copy(p, first / 2, last / 2, 8);
        }
    }

    fn motion(&self, x: usize) -> Motion {
        Motion::new(
            &self.left,
            &self.dec.top[x],
            self.corner,
            self.dec.top.get(x + 1),
        )
    }

    fn skip_vector(&self, x: usize) -> Mv {
        let (a, b) = (&self.left, &self.dec.top[x]);
        let still = |e: &Edge| e.kind == Kind::None || (e.kind == Kind::Inter && e.mv[0] == [0; 2]);
        if still(a) || still(b) {
            return [0; 2];
        }
        self.motion(x).median(0, 0, 4)
    }

    fn macroblock(&mut self, at: At, intra: bool) -> Result<Edges> {
        let kind = self.b.ue()?;
        if intra {
            return self.intra(at, kind);
        }
        if kind >= 5 {
            return self.intra(at, kind - 5);
        }
        let mut m = self.motion(at.x);
        match kind {
            0 => {
                let mv = self.vector(m.median(0, 0, 4))?;
                m.fill(0, 0, 4, 4, mv);
                self.predict(at, 0, 0, 16, 16, mv);
            }
            1 => {
                for (y, side) in [(0, 1), (2, 0)] {
                    let near = m.around(0, y, 4)[side];
                    let guess = if near.0 == 0 {
                        near.1
                    } else {
                        m.median(0, y, 4)
                    };
                    let mv = self.vector(guess)?;
                    m.fill(0, y, 4, 2, mv);
                    self.predict(at, 0, y, 16, 8, mv);
                }
            }
            2 => {
                for (x, side) in [(0, 0), (2, 2)] {
                    let near = m.around(x, 0, 2)[side];
                    let guess = if near.0 == 0 {
                        near.1
                    } else {
                        m.median(x, 0, 2)
                    };
                    let mv = self.vector(guess)?;
                    m.fill(x, 0, 2, 4, mv);
                    self.predict(at, x, 0, 8, 16, mv);
                }
            }
            _ => {
                let mut parts = [0; 4];
                for p in &mut parts {
                    *p = self.b.ue()?;
                }
                for (i, part) in parts.into_iter().enumerate() {
                    let (w, h) = match part {
                        0 => (2, 2),
                        1 => (2, 1),
                        2 => (1, 2),
                        3 => (1, 1),
                        _ => return Err("partición desconocida"),
                    };
                    for y in (0..2).step_by(h) {
                        for x in (0..2).step_by(w) {
                            let (x, y) = (i % 2 * 2 + x, i / 2 * 2 + y);
                            let mv = self.vector(m.median(x, y, w))?;
                            m.fill(x, y, w, h, mv);
                            self.predict(at, x, y, w * 4, h * 4, mv);
                        }
                    }
                }
            }
        }
        let cbp = *CBP_INTER
            .get(self.b.ue()? as usize)
            .ok_or("bloques desconocidos")?;
        let mut edges = Edges::new(Kind::Inter);
        for i in 0..4 {
            edges.bottom.mv[i] = m.mv[4][i + 1];
            edges.right.mv[i] = m.mv[i + 1][4];
        }
        if cbp > 0 {
            self.change_qp()?;
        }
        let mut count = self.counts(at.x);
        for (i, &(x, y)) in ORDER.iter().enumerate() {
            if cbp >> (i / 4) & 1 == 1 {
                let mut c = [0; 16];
                if self.luma_block(&mut count, x, y, 0, &mut c)? {
                    let stride = self.dec.luma.stride;
                    add(
                        self.dec.fast,
                        &mut self.dec.luma.px,
                        at.luma + y * 4 * stride + x * 4,
                        stride,
                        &mut c,
                    );
                }
            }
        }
        self.chroma_blocks(at, cbp >> 4, &mut edges)?;
        edges.luma(&count);
        Ok(edges)
    }

    fn vector(&mut self, guess: Mv) -> Result<Mv> {
        let (x, y) = (self.b.se()?, self.b.se()?);
        Ok([
            guess[0].wrapping_add(x as i16),
            guess[1].wrapping_add(y as i16),
        ])
    }

    fn change_qp(&mut self) -> Result<()> {
        let by = self.b.se()?;
        if !(-26..=25).contains(&by) {
            return Err("cuantificador imposible");
        }
        self.qp = (self.qp + by + 52) % 52;
        Ok(())
    }

    /// Las cuentas de los vecinos alrededor de las del macrobloque.
    fn counts(&self, x: usize) -> [[u8; 5]; 5] {
        let mut c = [[0; 5]; 5];
        let (left, top) = (&self.left, &self.dec.top[x]);
        for i in 0..4 {
            c[0][i + 1] = if top.kind == Kind::None {
                NONE
            } else {
                top.count[i]
            };
            c[i + 1][0] = if left.kind == Kind::None {
                NONE
            } else {
                left.count[i]
            };
        }
        c
    }

    /// Un bloque de luma ya escalado, desde el coeficiente `from`. `false`:
    /// todo ceros.
    fn luma_block(
        &mut self,
        count: &mut [[u8; 5]; 5],
        x: usize,
        y: usize,
        from: usize,
        out: &mut [i32; 16],
    ) -> Result<bool> {
        let near = count[y + 1][x] + count[y][x + 1];
        let scale = (&DEQUANT[self.qp as usize % 6], self.qp as u32 / 6);
        let n = self.residual(near, from, 16 - from, Some(scale), out)?;
        count[y + 1][x + 1] = n;
        Ok(n > 0)
    }

    /// `near`: suma de las cuentas de los dos vecinos.
    fn residual(
        &mut self,
        near: u8,
        from: usize,
        max: usize,
        scale: Option<(&[i32; 16], u32)>,
        out: &mut [i32; 16],
    ) -> Result<u8> {
        let nc = if near < NONE {
            near.div_ceil(2)
        } else {
            near & 31
        };
        let table = match nc {
            0..2 => 0,
            2..4 => 1,
            4..8 => 2,
            _ => 3,
        };
        coefficients(self.dec.fast, &mut self.b, table, from, max, scale, out)
    }

    fn chroma_blocks(&mut self, at: At, cbp: u8, edges: &mut Edges) -> Result<()> {
        if cbp == 0 {
            return Ok(());
        }
        let index = (self.qp + self.dec.head.chroma_qp).clamp(0, 51);
        let qp = CHROMA_QP[index as usize];
        let (scale, shift) = (&DEQUANT[usize::from(qp % 6)], u32::from(qp / 6));
        let mut dc = [[0; 16]; 2];
        for dc in &mut dc {
            coefficients(self.dec.fast, &mut self.b, 4, 0, 4, None, dc)?;
        }
        let fast = self.dec.fast;
        for (p, dc) in dc.iter().enumerate() {
            let (a, b, c, d) = (dc[0] + dc[1], dc[0] - dc[1], dc[2] + dc[3], dc[2] - dc[3]);
            let dc = [a + c, b + d, a - c, b - d]
                .map(|v| i32::from((((v * scale[0] * 16) << shift) >> 5) as i16));
            let mut count = [[0u8; 3]; 3];
            for i in 0..2 {
                let (top, left) = (&self.dec.top[at.x], &self.left);
                count[0][i + 1] = if top.kind == Kind::None {
                    NONE
                } else {
                    top.count[4 + p * 2 + i]
                };
                count[i + 1][0] = if left.kind == Kind::None {
                    NONE
                } else {
                    left.count[4 + p * 2 + i]
                };
            }
            for (i, &dc) in dc.iter().enumerate() {
                let (x, y) = (i % 2, i / 2);
                let mut c = [0; 16];
                let mut any = dc != 0;
                if cbp == 2 {
                    let near = count[y + 1][x] + count[y][x + 1];
                    let n = self.residual(near, 1, 15, Some((scale, shift)), &mut c)?;
                    count[y + 1][x + 1] = n;
                    any |= n > 0;
                }
                if any {
                    c[0] = dc;
                    let plane = &mut self.dec.chroma[p];
                    let stride = plane.stride;
                    add(
                        fast,
                        &mut plane.px,
                        at.chroma + y * 4 * stride + x * 4,
                        stride,
                        &mut c,
                    );
                }
            }
            for i in 0..2 {
                edges.bottom.count[4 + p * 2 + i] = count[2][i + 1];
                edges.right.count[4 + p * 2 + i] = count[i + 1][2];
            }
        }
        Ok(())
    }

    /// Trae del fotograma anterior un trozo de `w`×`h`, en bloques de 4 desde
    /// la esquina del macrobloque.
    fn predict(&mut self, at: At, bx: usize, by: usize, w: usize, h: usize, mv: Mv) {
        let (mx, my) = (i32::from(mv[0]), i32::from(mv[1]));
        let (x, y) = ((at.x * 16 + bx * 4) as i32, (at.y * 16 + by * 4) as i32);
        let mut cut = [0; CUT * 22];
        let mut out = [[0; 16]; 16];
        let fast = self.dec.fast;
        let plane = &mut self.dec.luma;
        let (fx, fy) = (mx & 3, my & 3);
        if (fx, fy) == (0, 0) {
            let src = plane.piece(self.last, (x + (mx >> 2), y + (my >> 2)), (w, h), &mut cut);
            whole(src, h, &mut out);
        } else {
            let from = (x + (mx >> 2) - 2, y + (my >> 2) - 2);
            let src = plane.piece(self.last, from, (w + 5, h + 5), &mut cut);
            match w {
                16 => quarter::<16>(fast, src, fx, fy, h, &mut out),
                8 => quarter::<8>(fast, src, fx, fy, h, &mut out),
                _ => quarter::<4>(fast, src, fx, fy, h, &mut out),
            }
        }
        let to = at.luma + by * 4 * plane.stride + bx * 4;
        match w {
            16 => put::<16>(&mut plane.px, to, plane.stride, &out[..h]),
            8 => put::<8>(&mut plane.px, to, plane.stride, &out[..h]),
            _ => put::<4>(&mut plane.px, to, plane.stride, &out[..h]),
        }
        let (x, y, w, h) = (x / 2 + (mx >> 3), y / 2 + (my >> 3), w / 2, h / 2);
        for plane in &mut self.dec.chroma {
            let src = plane.piece(self.last / 2, (x, y), (w + 1, h + 1), &mut cut);
            match (w, mx & 7, my & 7) {
                (_, 0, 0) => whole(src, h, &mut out),
                (8, fx, fy) => eighth::<8>(fast, src, fx, fy, h, &mut out),
                (4, fx, fy) => eighth::<4>(fast, src, fx, fy, h, &mut out),
                (_, fx, fy) => eighth::<2>(fast, src, fx, fy, h, &mut out),
            }
            let to = at.chroma + by * 2 * plane.stride + bx * 2;
            match w {
                8 => put::<8>(&mut plane.px, to, plane.stride, &out[..h]),
                4 => put::<4>(&mut plane.px, to, plane.stride, &out[..h]),
                _ => put::<2>(&mut plane.px, to, plane.stride, &out[..h]),
            }
        }
    }

    fn intra(&mut self, at: At, kind: u32) -> Result<Edges> {
        let mut edges = Edges::new(Kind::Intra);
        if kind > 25 {
            return Err("macrobloque desconocido");
        }
        if kind == 25 {
            self.raw(at);
            edges.bottom.count = [16; 8];
            edges.right.count = [16; 8];
            return Ok(edges);
        }
        let mut modes = [[2u8; 5]; 5];
        if kind == 0 {
            for i in 0..4 {
                let or = |e: &Edge| if e.kind == Kind::None { 255 } else { e.mode[i] };
                modes[0][i + 1] = or(&self.dec.top[at.x]);
                modes[i + 1][0] = or(&self.left);
            }
            for (x, y) in ORDER {
                let (a, b) = (modes[y + 1][x], modes[y][x + 1]);
                let guess = if a == 255 || b == 255 { 2 } else { a.min(b) };
                modes[y + 1][x + 1] = if self.b.flag() {
                    guess
                } else {
                    let v = self.b.get(3) as u8;
                    v + u8::from(v >= guess)
                };
            }
            for i in 0..4 {
                edges.bottom.mode[i] = modes[4][i + 1];
                edges.right.mode[i] = modes[i + 1][4];
            }
        }
        let chroma_mode = self.b.ue()?;
        if chroma_mode > 3 {
            return Err("predicción desconocida");
        }
        let cbp = match kind {
            0 => *CBP_INTRA
                .get(self.b.ue()? as usize)
                .ok_or("bloques desconocidos")?,
            _ => ((kind - 1) / 4 % 3 * 16) as u8 + if kind > 12 { 15 } else { 0 },
        };
        if cbp > 0 || kind > 0 {
            self.change_qp()?;
        }
        let mut count = self.counts(at.x);
        let stride = self.dec.luma.stride;
        // Fila de arriba, que puede estar al otro lado del anillo.
        let up = if at.y > 0 {
            self.dec.luma.row(self.dec.first, at.y * 16 - 1) + at.x * 16
        } else {
            0
        };
        let (has_left, has_top) = (at.x > 0, at.y > 0);
        let has_right = has_top && at.x + 1 < self.dec.head.mbs.0;
        if kind == 0 {
            for (i, &(x, y)) in ORDER.iter().enumerate() {
                let to = at.luma + y * 4 * stride + x * 4;
                let above = if y == 0 {
                    up + x * 4
                } else {
                    to.wrapping_sub(stride)
                };
                let near = Near4 {
                    left: x > 0 || has_left,
                    top: y > 0 || has_top,
                    right: if y == 0 {
                        if x == 3 { has_right } else { has_top }
                    } else {
                        x != 3 && !matches!(i, 3 | 11)
                    },
                };
                self.dec.luma.intra4(to, above, near, modes[y + 1][x + 1])?;
                if cbp >> (i / 4) & 1 == 1 {
                    let mut c = [0; 16];
                    if self.luma_block(&mut count, x, y, 0, &mut c)? {
                        add(self.dec.fast, &mut self.dec.luma.px, to, stride, &mut c);
                    }
                }
            }
        } else {
            self.dec
                .luma
                .intra16(at.luma, up, has_left, has_top, (kind - 1) % 4)?;
            let mut dc = [0; 16];
            let near = count[1][0] + count[0][1];
            self.residual(near, 0, 16, None, &mut dc)?;
            let dc = hadamard(&dc, self.qp);
            for &(x, y) in &ORDER {
                let mut c = [0; 16];
                if cbp & 15 > 0 {
                    self.luma_block(&mut count, x, y, 1, &mut c)?;
                }
                c[0] = dc[y * 4 + x];
                if c != [0; 16] {
                    add(
                        self.dec.fast,
                        &mut self.dec.luma.px,
                        at.luma + y * 4 * stride + x * 4,
                        stride,
                        &mut c,
                    );
                }
            }
        }
        let up = if has_top {
            self.dec.chroma[0].row(self.dec.first / 2, at.y * 8 - 1) + at.x * 8
        } else {
            0
        };
        for plane in &mut self.dec.chroma {
            plane.intra8(at.chroma, up, has_left, has_top, chroma_mode)?;
        }
        self.chroma_blocks(at, cbp >> 4, &mut edges)?;
        edges.luma(&count);
        Ok(edges)
    }

    /// Macrobloque sin comprimir.
    fn raw(&mut self, at: At) {
        self.b.align();
        let b = &mut self.b;
        let mut read = |p: &mut Plane, to: usize, side: usize| {
            for j in 0..side {
                for px in &mut p.px[to + j * p.stride..][..side] {
                    *px = b.get(8) as u8;
                }
            }
        };
        read(&mut self.dec.luma, at.luma, 16);
        for p in &mut self.dec.chroma {
            read(p, at.chroma, 8);
        }
    }
}

/// Lo que un macrobloque deja a los de debajo y al de la derecha.
struct Edges {
    bottom: Edge,
    right: Edge,
}

impl Edges {
    fn new(kind: Kind) -> Edges {
        let e = Edge {
            kind,
            mode: [2; 4],
            ..Edge::default()
        };
        Edges {
            bottom: e,
            right: e,
        }
    }

    fn inter(mv: Mv) -> Edges {
        let e = Edge {
            kind: Kind::Inter,
            mv: [mv; 4],
            mode: [2; 4],
            ..Edge::default()
        };
        Edges {
            bottom: e,
            right: e,
        }
    }

    fn luma(&mut self, count: &[[u8; 5]; 5]) {
        for i in 0..4 {
            self.bottom.count[i] = count[4][i + 1];
            self.right.count[i] = count[i + 1][4];
        }
    }
}

struct Near4 {
    left: bool,
    top: bool,
    right: bool,
}

impl Plane {
    fn intra4(&mut self, to: usize, up: usize, near: Near4, mode: u8) -> Result<()> {
        let s = self.stride;
        // Vecinos en fila: de abajo a la izquierda (0) a arriba a la derecha
        // (12), con la esquina en el 4.
        let mut n = [0i32; 13];
        if near.left {
            for i in 0..4 {
                n[3 - i] = i32::from(self.px[to + i * s - 1]);
            }
        }
        if near.top {
            let wide = if near.right { 8 } else { 4 };
            for i in 0..wide {
                n[5 + i] = i32::from(self.px[up + i]);
            }
            if !near.right {
                let last = n[8];
                n[9..].fill(last);
            }
            if near.left {
                n[4] = i32::from(self.px[up - 1]);
            }
        }
        let ok = match mode {
            0 | 3 | 7 => near.top,
            1 | 8 => near.left,
            2 => true,
            _ => near.left && near.top,
        };
        if !ok {
            return Err("predicción sin vecinos");
        }
        let two = |i: usize| (n[i] + n[i + 1] + 1) >> 1;
        let three = |i: usize| (n[i - 1] + 2 * n[i] + n[i + 1] + 2) >> 2;
        let out: [[i32; 4]; 4] = std::array::from_fn(|y| {
            std::array::from_fn(|x| match mode {
                0 => n[5 + x],
                1 => n[3 - y],
                2 => {
                    let left: i32 = n[..4].iter().sum();
                    let top: i32 = n[5..9].iter().sum();
                    match (near.left, near.top) {
                        (true, true) => (left + top + 4) >> 3,
                        (true, false) => (left + 2) >> 2,
                        (false, true) => (top + 2) >> 2,
                        _ => 128,
                    }
                }
                3 if x + y == 6 => (n[11] + 3 * n[12] + 2) >> 2,
                3 => three(6 + x + y),
                4 => three(4 + x - y),
                5 => match (y, x) {
                    (2.., 0) => three(5 - y),
                    _ if y > 2 * x => three(4),
                    _ if y % 2 == 0 => two(4 + x - y / 2),
                    _ => three(4 + x - y / 2),
                },
                6 => match (x, y) {
                    (2.., 0) => three(3 + x),
                    _ if x > 2 * y => three(4),
                    _ if x % 2 == 0 => two(3 + x / 2 - y),
                    _ => three(4 + x / 2 - y),
                },
                7 => {
                    let i = 5 + x + y / 2;
                    if y % 2 == 0 { two(i) } else { three(i + 1) }
                }
                _ => match x + 2 * y {
                    z @ (0 | 2 | 4) => two(2 - z / 2),
                    z @ (1 | 3) => three(2 - z / 2),
                    5 => (n[1] + 3 * n[0] + 2) >> 2,
                    _ => n[0],
                },
            })
        });
        for (y, row) in out.iter().enumerate() {
            let line = self.px[to + y * s..].first_chunk_mut::<4>().unwrap();
            *line = row.map(|v| v as u8);
        }
        Ok(())
    }

    fn intra16(&mut self, to: usize, up: usize, left: bool, top: bool, mode: u32) -> Result<()> {
        self.block::<16>(to, up, left, top, [2, 1, 0, 3][mode as usize])
    }

    fn intra8(&mut self, to: usize, up: usize, left: bool, top: bool, mode: u32) -> Result<()> {
        self.block::<8>(to, up, left, top, mode)
    }

    /// Predicción de un bloque entero: 0, media; 1, horizontal; 2, vertical;
    /// 3, plano inclinado.
    fn block<const N: usize>(
        &mut self,
        to: usize,
        up: usize,
        left: bool,
        top: bool,
        mode: u32,
    ) -> Result<()> {
        let s = self.stride;
        if mode == 1 && !left || mode == 2 && !top || mode == 3 && !(left && top) {
            return Err("predicción sin vecinos");
        }
        let mut l = [0u8; N];
        if left {
            for (y, l) in l.iter_mut().enumerate() {
                *l = self.px[to + y * s - 1];
            }
        }
        let mut t = [0u8; N];
        if top {
            t.copy_from_slice(&self.px[up..up + N]);
        }
        match mode {
            0 if N == 16 => {
                let v = mean(left.then_some(&l[..]), top.then_some(&t[..]));
                for y in 0..N {
                    self.px[to + y * s..][..N].fill(v);
                }
            }
            0 => {
                // La croma se promedia por cuartos.
                for (x, y) in [(0, 0), (4, 0), (0, 4), (4, 4)] {
                    let (a, b) = (left.then_some(&l[y..y + 4]), top.then_some(&t[x..x + 4]));
                    let v = match (x, y) {
                        (4, 0) if b.is_some() => mean(None, b),
                        (0, 4) if a.is_some() => mean(a, None),
                        _ => mean(a, b),
                    };
                    for j in y..y + 4 {
                        self.px[to + j * s + x..][..4].fill(v);
                    }
                }
            }
            1 => {
                for (y, &l) in l.iter().enumerate() {
                    self.px[to + y * s..][..N].fill(l);
                }
            }
            2 => {
                for y in 0..N {
                    self.px[to + y * s..][..N].copy_from_slice(&t);
                }
            }
            _ => {
                let corner = i32::from(self.px[up - 1]);
                let half = N / 2;
                let slope = |v: &[u8; N]| -> i32 {
                    (1..=half)
                        .map(|i| {
                            let low = if i == half {
                                corner
                            } else {
                                i32::from(v[half - 1 - i])
                            };
                            i as i32 * (i32::from(v[half - 1 + i]) - low)
                        })
                        .sum()
                };
                let (b, c) = if N == 16 {
                    ((5 * slope(&t) + 32) >> 6, (5 * slope(&l) + 32) >> 6)
                } else {
                    ((34 * slope(&t) + 32) >> 6, (34 * slope(&l) + 32) >> 6)
                };
                let a = 16 * (i32::from(l[N - 1]) + i32::from(t[N - 1]));
                for y in 0..N {
                    let start = a + c * (y as i32 - (half as i32 - 1)) - b * (half as i32 - 1) + 16;
                    for (x, px) in self.px[to + y * s..][..N].iter_mut().enumerate() {
                        *px = ((start + b * x as i32) >> 5).clamp(0, 255) as u8;
                    }
                }
            }
        }
        Ok(())
    }
}

fn mean(a: Option<&[u8]>, b: Option<&[u8]>) -> u8 {
    let n: usize = [a, b].iter().flatten().map(|s| s.len()).sum();
    if n == 0 {
        return 128;
    }
    let sum: usize = [a, b]
        .iter()
        .flatten()
        .flat_map(|s| s.iter())
        .map(|&v| usize::from(v))
        .sum();
    ((sum + n / 2) / n) as u8
}

/// La DC de luma de un macrobloque 16×16, ya escalada.
/// `table`: 0 a 2, por los vecinos; 3, longitud fija; 4, DC de croma.
#[inline(always)]
fn coefficients_any(
    b: &mut Bits,
    table: usize,
    from: usize,
    max: usize,
    scale: Option<(&[i32; 16], u32)>,
    out: &mut [i32; 16],
) -> Result<u8> {
    b.need(16);
    let token = match table {
        3 => match b.peek(6) as u16 {
            3 => 6 << 8,
            v => 6 << 8 | (v + 4),
        },
        4 => TOKEN_DC[b.peek(8)],
        _ => {
            let zeros = (b.acc.leading_zeros() as usize).min(15);
            TOKEN[table][zeros * 8 + (b.acc << zeros << 1 >> 61) as usize]
        }
    };
    if token == 0 {
        return Err("coeff_token desconocido");
    }
    b.skip(u32::from(token >> 8));
    let (total, ones) = (usize::from(token as u8 >> 2), usize::from(token & 3));
    if total == 0 {
        return Ok(0);
    }
    if total > max || ones > total {
        return Err("demasiados coeficientes");
    }
    let mut level = [0i32; 16];
    b.need(3);
    for l in &mut level[..ones] {
        *l = 1 - 2 * b.peek(1) as i32;
        b.skip(1);
    }
    let mut size = u32::from(total > 10 && ones < 3);
    for (i, l) in level[..total].iter_mut().enumerate().skip(ones) {
        b.need(48);
        let prefix = b.acc.leading_zeros();
        if prefix > 20 {
            return Err("nivel imposible");
        }
        b.skip(prefix + 1);
        let mut code = (prefix.min(15) << size) as i32;
        let extra = match prefix {
            14 if size == 0 => 4,
            15.. => prefix - 3,
            _ => size,
        };
        if extra > 0 {
            code += b.peek(extra) as i32;
            b.skip(extra);
        }
        if prefix >= 15 && size == 0 {
            code += 15;
        }
        if prefix >= 16 {
            code += (1 << (prefix - 3)) - 4096;
        }
        if i == ones && ones < 3 {
            code += 2;
        }
        *l = if code & 1 == 0 {
            (code + 2) >> 1
        } else {
            (-code - 1) >> 1
        };
        size = size.max(1);
        if l.abs() > 3 << (size - 1) && size < 6 {
            size += 1;
        }
    }
    b.need(9 + 11);
    let mut zeros = 0;
    if total < max {
        let entry = if max == 4 {
            ZEROS_DC[total][b.peek(3)]
        } else {
            ZEROS[total][b.peek(9)]
        };
        if entry == 0 {
            return Err("total_zeros desconocido");
        }
        b.skip(u32::from(entry >> 4));
        zeros = usize::from(entry & 15);
    }
    if zeros + total > max {
        return Err("demasiados ceros");
    }
    let mut at = from + zeros + total;
    for (i, &l) in level[..total].iter().enumerate() {
        at -= 1;
        let place = if max == 4 {
            at
        } else {
            usize::from(ZIGZAG[at & 15])
        };
        out[place] = match scale {
            Some((scale, shift)) => i32::from((l.wrapping_mul(scale[place]) << shift) as i16),
            None => i32::from(l as i16),
        };
        if zeros > 0 && i + 1 < total {
            b.need(11);
            let (run, bits) = if zeros > 6 && b.peek(3) == 0 {
                let lead = b.acc.leading_zeros();
                (lead as usize + 4, lead + 1)
            } else if zeros > 6 {
                (7 - b.peek(3), 3)
            } else {
                let entry = RUN[zeros][b.peek(3)];
                (usize::from(entry & 15), u32::from(entry >> 4))
            };
            if run > zeros || bits > 11 {
                return Err("run_before desconocido");
            }
            b.skip(bits);
            zeros -= run;
            at -= run;
        }
    }
    Ok(total as u8)
}

fn hadamard(c: &[i32; 16], qp: i32) -> [i32; 16] {
    let mut m = *c;
    for pass in 0..2 {
        let (step, jump) = if pass == 0 { (1, 4) } else { (4, 1) };
        for i in 0..4 {
            let at = |k: usize| i * jump + k * step;
            let (a, b, c, d) = (m[at(0)], m[at(1)], m[at(2)], m[at(3)]);
            m[at(0)] = a + b + c + d;
            m[at(1)] = a + b - c - d;
            m[at(2)] = a - b - c + d;
            m[at(3)] = a - b + c - d;
        }
    }
    let (scale, shift) = (DEQUANT[qp as usize % 6][0] * 16, qp as u32 / 6);
    m.map(|v| {
        let v = v.wrapping_mul(scale);
        let v = if shift >= 6 {
            v << (shift - 6)
        } else {
            (v + (1 << (5 - shift))) >> (6 - shift)
        };
        i32::from(v as i16)
    })
}

/// Transformada inversa de 4×4, sumada a la imagen.
#[inline(always)]
fn add_any(px: &mut [u8], to: usize, stride: usize, c: &mut [i32; 16]) {
    if c[1..] == [0; 15] {
        *c = [(c[0] + 32) >> 6; 16];
    } else {
        for i in 0..4 {
            let r = [c[i * 4], c[i * 4 + 1], c[i * 4 + 2], c[i * 4 + 3]];
            let r = wave(r);
            c[i * 4..][..4].copy_from_slice(&r);
        }
        for i in 0..4 {
            let r = wave([c[i], c[4 + i], c[8 + i], c[12 + i]]);
            for (k, v) in r.into_iter().enumerate() {
                c[k * 4 + i] = (v + 32) >> 6;
            }
        }
    }
    for (y, c) in c.as_chunks::<4>().0.iter().enumerate() {
        let line = px[to + y * stride..].first_chunk_mut::<4>().unwrap();
        for (p, c) in line.iter_mut().zip(c) {
            *p = (i32::from(*p) + c).clamp(0, 255) as u8;
        }
    }
}

#[inline(always)]
fn wave([a, b, c, d]: [i32; 4]) -> [i32; 4] {
    let (e, f, g, h) = (a + c, a - c, (b >> 1) - d, b + (d >> 1));
    [e + h, f + g, f - g, e - h]
}

#[inline(always)]
fn put<const W: usize>(px: &mut [u8], to: usize, stride: usize, rows: &[[u8; 16]]) {
    for (y, row) in rows.iter().enumerate() {
        px[to + y * stride..][..W].copy_from_slice(&row[..W]);
    }
}

type Block = [[u8; 16]; 16];

#[inline(always)]
fn six(a: i32, b: i32, c: i32, d: i32, e: i32, f: i32) -> i32 {
    a - 5 * b + 20 * c + 20 * d - 5 * e + f
}

#[inline(always)]
fn six16(a: u8, b: u8, c: u8, d: u8, e: u8, f: u8) -> i16 {
    let v = |v: u8| i16::from(v);
    v(a) + v(f) - 5 * (v(b) + v(e)) + 20 * (v(c) + v(d))
}

/// Un trozo de la imagen de donde se copia.
#[derive(Clone, Copy)]
struct Piece<'a> {
    px: &'a [u8],
    pitch: usize,
}

impl Piece<'_> {
    #[inline(always)]
    fn row(&self, y: usize) -> &[u8; CUT] {
        self.px[y * self.pitch..].first_chunk().unwrap()
    }
}

/// Un trozo sin interpolar.
#[inline]
fn whole(src: Piece, h: usize, out: &mut Block) {
    for (y, out) in out[..h].iter_mut().enumerate() {
        *out = *src.px[y * src.pitch..].first_chunk().unwrap();
    }
}

// Los filtros de medio píxel: a lo ancho, a lo alto y en el centro. `src`
// empieza dos filas y dos columnas antes del bloque.

#[inline(always)]
fn across<const W: usize>(src: Piece, down: usize, h: usize, out: &mut Block) {
    for (y, out) in out[..h].iter_mut().enumerate() {
        let r = src.row(y + 2 + down);
        for x in 0..W {
            let v = six16(r[x], r[x + 1], r[x + 2], r[x + 3], r[x + 4], r[x + 5]);
            out[x] = ((v + 16) >> 5).clamp(0, 255) as u8;
        }
    }
}

#[inline(always)]
fn upright<const W: usize>(src: Piece, right: usize, h: usize, out: &mut Block) {
    for (y, out) in out[..h].iter_mut().enumerate() {
        let r = [0, 1, 2, 3, 4, 5].map(|i| src.row(y + i));
        for (x, out) in out[..W].iter_mut().enumerate() {
            let c = x + 2 + right;
            let v = six16(r[0][c], r[1][c], r[2][c], r[3][c], r[4][c], r[5][c]);
            *out = ((v + 16) >> 5).clamp(0, 255) as u8;
        }
    }
}

#[inline(always)]
fn centre<const W: usize>(src: Piece, h: usize, out: &mut Block) {
    let mut mid = [[0i16; W]; 21];
    for (y, mid) in mid[..h + 5].iter_mut().enumerate() {
        let r = src.row(y);
        for x in 0..W {
            mid[x] = six16(r[x], r[x + 1], r[x + 2], r[x + 3], r[x + 4], r[x + 5]);
        }
    }
    for (y, out) in out[..h].iter_mut().enumerate() {
        let r: &[[i16; W]; 6] = mid[y..].first_chunk().unwrap();
        for x in 0..W {
            let v = |i: usize| i32::from(r[i][x]);
            out[x] = ((six(v(0), v(1), v(2), v(3), v(4), v(5)) + 512) >> 10).clamp(0, 255) as u8;
        }
    }
}

/// Interpolación de cuarto de píxel: medio píxel, o la media de dos vecinos.
#[inline(always)]
fn quarter_any<const W: usize>(src: Piece, fx: i32, fy: i32, h: usize, out: &mut Block) {
    let (right, below) = (usize::from(fx == 3), usize::from(fy == 3));
    let mut other = [[0; 16]; 16];
    let same = |dx: usize, dy: usize| Piece {
        px: &src.px[(2 + dy) * src.pitch + 2 + dx..],
        ..src
    };
    match (fx, fy) {
        (2, 0) => return across::<W>(src, 0, h, out),
        (0, 2) => return upright::<W>(src, 0, h, out),
        (2, 2) => return centre::<W>(src, h, out),
        (_, 0) => {
            across::<W>(src, 0, h, out);
            whole(same(right, 0), h, &mut other);
        }
        (0, _) => {
            upright::<W>(src, 0, h, out);
            whole(same(0, below), h, &mut other);
        }
        (2, _) => {
            centre::<W>(src, h, out);
            across::<W>(src, below, h, &mut other);
        }
        (_, 2) => {
            centre::<W>(src, h, out);
            upright::<W>(src, right, h, &mut other);
        }
        _ => {
            across::<W>(src, below, h, out);
            upright::<W>(src, right, h, &mut other);
        }
    }
    for (a, b) in out[..h].iter_mut().zip(&other) {
        for x in 0..W {
            a[x] = ((u16::from(a[x]) + u16::from(b[x]) + 1) >> 1) as u8;
        }
    }
}

/// Croma: bilineal en octavos.
#[inline(always)]
fn eighth_any<const W: usize>(src: Piece, fx: i32, fy: i32, h: usize, out: &mut Block) {
    let (fx, fy) = (fx as u16, fy as u16);
    let (a, b, c, d) = ((8 - fx) * (8 - fy), fx * (8 - fy), (8 - fx) * fy, fx * fy);
    for (y, out) in out[..h].iter_mut().enumerate() {
        let (r, s) = (src.row(y), src.row(y + 1));
        for x in 0..W {
            let v = |v: u8| u16::from(v);
            out[x] =
                ((a * v(r[x]) + b * v(r[x + 1]) + c * v(s[x]) + d * v(s[x + 1]) + 32) >> 6) as u8;
        }
    }
}
