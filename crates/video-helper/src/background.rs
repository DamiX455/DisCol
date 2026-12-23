//! El vídeo que alguien pone de fondo, convertido a lo que sabe leer
//! `dl-pixels`: H.264 básico, a 30 por segundo, de hasta 1920 × 1080, una
//! porción por fotograma y sin filtro de bordes. Sin sonido ni superficies
//! D3D, y con un final que enlaza con el principio.
//!
//! Llega la ruta (u16 y UTF-8) y sale cada fotograma con su longitud (u32),
//! con el SPS y el PPS en el primero. Una longitud 0 cierra bien el vídeo.
use crate::{Result, pipe::Pipe, scale};
use openh264::{OpenH264API, encoder as oh, formats::YUVSlices};
use openh264_sys2 as sys;
use std::{collections::VecDeque, os::windows::io::OwnedHandle, path::Path};
use windows::{
    Win32::Media::MediaFoundation::*,
    core::{HSTRING, Interface},
};

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const FPS: i64 = 30;
/// Se queda con los primeros 20 segundos.
const FRAMES: usize = 20 * FPS as usize;
/// Fotogramas en los que el final se funde con el principio.
const BLEND: usize = 12;
/// Bytes por fotograma, de media: 12 Mb/s. Más gastaría procesador al verlo.
const AVERAGE: usize = 50_000;
/// Lo que puede pesar el vídeo entero, que se guarda en memoria hasta el
/// final: algo menos de lo que acepta la app (60 MB).
const MOST: usize = 56 << 20;
/// Calidades que se prueban, de mejor a peor, hasta caber en ese tope.
const QUALITY: [i32; 5] = [23, 29, 35, 42, 50];

pub fn run(pipe: Pipe, parent: OwnedHandle) -> Result<()> {
    let mut bytes = [0; 2];
    pipe.read_exact(&parent, &mut bytes);
    let mut name = vec![0; usize::from(u16::from_le_bytes(bytes))];
    pipe.read_exact(&parent, &mut name);
    let name = std::str::from_utf8(&name)?;
    let path = Path::new(name);
    if !path.is_absolute()
        || name.contains('\0')
        || !path.is_file()
        || path.metadata()?.len() > 512 << 20
        || !path.extension().is_some_and(|e| {
            ["mp4", "m4v", "mov"]
                .iter()
                .any(|k| e.eq_ignore_ascii_case(k))
        })
    {
        return Err("vídeo inválido".into());
    }
    for qp in QUALITY {
        if let Some(video) = convert(name, qp)? {
            pipe.send(&video)?;
            return pipe.send(&0u32.to_le_bytes());
        }
    }
    Err("sin calidad posible".into())
}

/// El vídeo entero, ya con las longitudes. `None`: no cabe con esa calidad.
fn convert(name: &str, qp: i32) -> Result<Option<Vec<u8>>> {
    let mut reader = Reader::open(name)?;
    let mut encoder = Encoder::new(reader.size, qp)?;
    let (mut turn, mut out, mut frames, mut fits) = (Loop::default(), Vec::new(), 0usize, true);
    let mut put = |frame: &[u8]| {
        frames += 1;
        let start = out.len();
        out.extend([0; 4]);
        encoder.push(frame, &mut out)?;
        let len = (out.len() - start - 4) as u32;
        out[start..start + 4].copy_from_slice(&len.to_le_bytes());
        fits &= small_enough(out.len(), frames, qp);
        Ok(fits)
    };
    let (mut at, mut held) = (0, None::<Vec<u8>>);
    while let Some((slot, frame)) = reader.next()? {
        // Cada imagen dura hasta que llega la siguiente.
        let slot = slot.clamp(at, FRAMES);
        if let Some(held) = &held {
            for _ in at..slot {
                if !turn.push(held.clone(), &mut put)? {
                    return Ok(None);
                }
            }
        }
        (at, held) = (slot, Some(frame));
        if slot == FRAMES {
            break;
        }
    }
    if at < FRAMES {
        turn.push(held.ok_or("vídeo vacío")?, &mut put)?;
    }
    turn.finish(&mut put)?;
    Ok(fits.then_some(out))
}

/// Sigue cabiendo tras `frames` fotogramas. A la peor calidad se le perdona la
/// media, nunca el total.
fn small_enough(bytes: usize, frames: usize, qp: i32) -> bool {
    // El primero pesa mucho más que el resto: se cuentan tres segundos.
    let last = qp == QUALITY[QUALITY.len() - 1];
    bytes <= MOST && (last || bytes < AVERAGE * frames.max(90))
}

// ------------------------------------------------------------------ bucle

/// Gira el vídeo: empieza en el fotograma `BLEND` y acaba con los primeros,
/// fundidos con el final si el vídeo no enlazaba ya por sí mismo.
#[derive(Default)]
struct Loop {
    head: Vec<Vec<u8>>,
    tail: VecDeque<Vec<u8>>,
    /// Lo que cambia cada imagen respecto a la anterior.
    steps: Vec<u32>,
}

impl Loop {
    fn push(
        &mut self,
        frame: Vec<u8>,
        out: &mut impl FnMut(&[u8]) -> Result<bool>,
    ) -> Result<bool> {
        if let Some(last) = self.tail.back().or(self.head.last()) {
            self.steps.push(difference(last, &frame));
        }
        if self.head.len() < BLEND {
            self.head.push(frame);
            return Ok(true);
        }
        self.tail.push_back(frame);
        if self.tail.len() <= BLEND {
            return Ok(true);
        }
        let ready = self.tail.pop_front().ok_or("cola vacía")?;
        out(&ready)
    }

    fn finish(mut self, out: &mut impl FnMut(&[u8]) -> Result<bool>) -> Result<()> {
        if self.tail.len() < BLEND {
            // Los muy cortos salen tal cual, desde el primero.
            for frame in self.head.iter().chain(&self.tail) {
                out(frame)?;
            }
            return Ok(());
        }
        if self.closes() {
            for frame in self.tail.iter().chain(&self.head) {
                out(frame)?;
            }
            return Ok(());
        }
        for (i, (end, start)) in self.tail.iter_mut().zip(&self.head).enumerate() {
            let new = i as u32 + 1;
            let old = BLEND as u32 + 1 - new;
            for (a, b) in end.iter_mut().zip(start) {
                *a = ((u32::from(*a) * old + u32::from(*b) * new) / (old + new)) as u8;
            }
            out(end)?;
        }
        Ok(())
    }

    /// Del último al primero no cambia más del doble que en sus pasos grandes
    /// (como en `tools/fondos`). Se compara con esos y no con la media:
    /// algunos avanzan a saltos.
    fn closes(&mut self) -> bool {
        let (Some(last), Some(first)) = (self.tail.back(), self.head.first()) else {
            return true;
        };
        let gap = difference(last, first);
        self.steps.sort_unstable();
        let big = self.steps.get(self.steps.len() * 95 / 100);
        gap <= big.map_or(0, |b| b * 2)
    }
}

/// Diferencia de luz entre dos imágenes, en una muestra repartida.
fn difference(a: &[u8], b: &[u8]) -> u32 {
    let light = a.len() * 2 / 3;
    let pairs = a[..light].iter().zip(&b[..light]).step_by(61);
    pairs.map(|(a, b)| u32::from(a.abs_diff(*b))).sum()
}

// ---------------------------------------------------------------- lectura

/// Lee un vídeo en I420, ya a su tamaño final. Windows lo da en RGB: así
/// recorta, endereza el color y cambia de tamaño siempre él, venga como venga.
struct Reader {
    reader: IMFSourceReader,
    size: (usize, usize),
    start: Option<i64>,
}

impl Reader {
    fn open(name: &str) -> Result<Self> {
        // SAFETY: MF activo durante toda la conversión (lib.rs). Las salidas
        // COM viven en el lector y solo se elige el flujo de vídeo.
        unsafe {
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 1)?;
            let attrs = attrs.ok_or("faltan atributos")?;
            // El procesado «avanzado» es el que también cambia de tamaño.
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(name), &attrs)?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(STREAM, true)?;
            let native = reader.GetNativeMediaType(STREAM, 0)?;
            let size = native.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let (mut w, mut h) = ((size >> 32) as u32, size as u32);
            // Los de un móvil en vertical vienen tumbados: Windows los endereza.
            if native.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0) % 180 != 0 {
                (w, h) = (h, w);
            }
            if w.min(h) < 16 || w.max(h) > 8192 {
                return Err("tamaño de vídeo desconocido".into());
            }
            let most = if w < h { (1080, 1920) } else { (1920, 1080) };
            let (w, h) = scale::scale_to(w, h, most).ok_or("tamaño de vídeo desconocido")?;
            let size = (w as u64) << 32 | h as u64;
            let ty = MFCreateMediaType()?;
            ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            ty.SetUINT64(&MF_MT_FRAME_SIZE, size)?;
            reader.SetCurrentMediaType(STREAM, None, &ty)?;
            agreed(&reader, (w, h))?;
            Ok(Self {
                reader,
                size: (w, h),
                start: None,
            })
        }
    }

    /// La imagen siguiente y su sitio a 30 por segundo. `None`: se acabó.
    fn next(&mut self) -> Result<Option<(usize, Vec<u8>)>> {
        loop {
            let (mut flags, mut ts, mut sample) = (0, 0, None);
            // SAFETY: lector síncrono, salidas locales, flujo ya negociado.
            unsafe {
                self.reader.ReadSample(
                    STREAM,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )?
            };
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err("vídeo dañado".into());
            }
            // Avisa hasta de que el alto no es múltiplo de 16, y luego lo da
            // recortado como se le pidió.
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                agreed(&self.reader, self.size)?;
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(None);
            }
            let Some(sample) = sample else { continue };
            let elapsed = ts.saturating_sub(*self.start.get_or_insert(ts)).max(0);
            let slot = elapsed.saturating_mul(FPS).saturating_add(5_000_000) / 10_000_000;
            // SAFETY: la muestra es propietaria de los datos hasta liberar el búfer.
            let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
            return Ok(Some((slot as usize, picture(&buffer, self.size)?)));
        }
    }
}

/// Error si Windows no da lo que se le pidió.
fn agreed(reader: &IMFSourceReader, (w, h): (usize, usize)) -> Result<()> {
    // SAFETY: lector vivo y salidas locales.
    let (size, kind) = unsafe {
        let active = reader.GetCurrentMediaType(STREAM)?;
        (
            active.GetUINT64(&MF_MT_FRAME_SIZE)?,
            active.GetGUID(&MF_MT_SUBTYPE)?,
        )
    };
    if size == (w as u64) << 32 | h as u64 && kind == MFVideoFormat_RGB32 {
        Ok(())
    } else {
        Err("formato inesperado".into())
    }
}

fn picture(buffer: &IMFMediaBuffer, (w, h): (usize, usize)) -> Result<Vec<u8>> {
    let buffer: IMF2DBuffer = buffer.cast()?;
    let (mut top, mut pitch) = (std::ptr::null_mut(), 0);
    // SAFETY: búfer vivo y salidas locales.
    let len = unsafe {
        buffer.Lock2D(&mut top, &mut pitch)?;
        buffer.GetContiguousLength()
    };
    let (line, step) = (w * 4, pitch.unsigned_abs() as usize);
    let out = if top.is_null() || step < line || len.is_ok_and(|n| (n as usize) < line * h) {
        Err("imagen incompleta".into())
    } else {
        // `top` es siempre la fila de arriba: si el paso es negativo, la
        // última del búfer.
        let back = if pitch < 0 { step * (h - 1) } else { 0 };
        // SAFETY: son las `h` filas del formato acordado, sin escribir en ellas
        // y hasta el Unlock2D de abajo.
        let all = unsafe { std::slice::from_raw_parts(top.sub(back), step * (h - 1) + line) };
        Ok(planes((w, h), |y| {
            let y = if pitch < 0 { h - 1 - y } else { y };
            &all[y * step..][..line]
        }))
    };
    // SAFETY: el préstamo ha terminado.
    unsafe { buffer.Unlock2D()? };
    out
}

/// Filas BGRA, de arriba abajo, a I420 en BT.709 de rango limitado, como los
/// fondos incluidos. Los lados son pares.
fn planes<'a>((w, h): (usize, usize), row: impl Fn(usize) -> &'a [u8]) -> Vec<u8> {
    let mut out = vec![0; w * h * 3 / 2];
    let (light, color) = out.split_at_mut(w * h);
    for (y, to) in light.chunks_exact_mut(w).enumerate() {
        for (to, &[b, g, r, _]) in to.iter_mut().zip(row(y).as_chunks::<4>().0) {
            let sum = 11_966 * u32::from(r) + 40_254 * u32::from(g) + 4_064 * u32::from(b);
            *to = (16 + ((sum + 0x8000) >> 16)) as u8;
        }
    }
    let (u, v) = color.split_at_mut(w * h / 4);
    let rows = u.chunks_exact_mut(w / 2).zip(v.chunks_exact_mut(w / 2));
    for (y, (u, v)) in rows.enumerate() {
        // Dos píxeles seguidos de cada fila.
        let pairs = |y| row(y).as_chunks::<8>().0;
        let squares = pairs(2 * y).iter().zip(pairs(2 * y + 1));
        for ((u, v), (over, under)) in u.iter_mut().zip(v).zip(squares) {
            let sum = |i: usize| {
                let four = [over[i], over[i + 4], under[i], under[i + 4]];
                four.into_iter().map(i32::from).sum::<i32>()
            };
            let (b, g, r) = (sum(0), sum(1), sum(2));
            let to = |n: i32| (128 + ((n + 0x20000) >> 18)) as u8;
            *u = to(28_785 * b - 22_189 * g - 6_596 * r);
            *v = to(28_784 * r - 26_145 * g - 2_639 * b);
        }
    }
    out
}

// ------------------------------------------------------------- compresión

struct Encoder {
    encoder: oh::Encoder,
    size: (usize, usize),
}

impl Encoder {
    fn new(size: (usize, usize), qp: i32) -> Result<Self> {
        let config = oh::EncoderConfig::new()
            .profile(oh::Profile::Baseline)
            .rate_control_mode(oh::RateControlMode::Off)
            .max_frame_rate(oh::FrameRate::from_hz(FPS as f32))
            .complexity(oh::Complexity::High)
            .scene_change_detect(false)
            // Solo para la imagen de prueba: al quitarla, abajo, OpenH264 se
            // rehace entero, y sin eso no haría caso del filtro de bordes.
            .background_detection(true)
            .adaptive_quantization(false)
            .skip_frames(false);
        let mut encoder = oh::Encoder::with_api_config(OpenH264API::from_source(), config)?;
        // La sesión se abre con la primera imagen: esta es de prueba y se tira.
        encoder.encode(&slices(&vec![128; size.0 * size.1 * 3 / 2], size))?;
        let mut params = sys::SEncParamExt::default();
        let key = sys::ENCODER_OPTION_SVC_ENCODE_PARAM_EXT;
        // SAFETY: la sesión ya está abierta, esta opción lee y escribe un
        // SEncParamExt completo y no quedan préstamos de la salida anterior.
        let refused = unsafe {
            let raw = encoder.raw_api();
            let read = raw.get_option(key, (&raw mut params).cast());
            // Lo que `openh264` no deja elegir: sin filtro de bordes, una sola
            // referencia y siempre la misma calidad.
            params.bEnableBackgroundDetection = false;
            params.iLoopFilterDisableIdc = 1;
            params.iNumRefFrame = 1;
            params.sSpatialLayers[0].iDLayerQp = qp;
            read | raw.set_option(key, (&raw mut params).cast())
        };
        if refused != 0 {
            return Err("OpenH264 no acepta los ajustes".into());
        }
        encoder.force_intra_frame();
        Ok(Self { encoder, size })
    }

    fn push(&mut self, i420: &[u8], out: &mut Vec<u8>) -> Result<()> {
        self.encoder
            .encode(&slices(i420, self.size))?
            .write_vec(out);
        Ok(())
    }
}

fn slices(i420: &[u8], (w, h): (usize, usize)) -> YUVSlices<'_> {
    let (y, uv) = i420.split_at(w * h);
    let (u, v) = uv.split_at(w * h / 4);
    YUVSlices::new((y, u, v), (w, h), (w, w / 2, w / 2))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pasa `values` por el bucle, cada uno como una imagen lisa.
    fn turned(values: impl Iterator<Item = u8>) -> Vec<u8> {
        let (mut turn, mut out) = (Loop::default(), Vec::new());
        let mut put = |f: &[u8]| {
            out.push(f[0]);
            Ok(true)
        };
        for v in values {
            assert!(turn.push(vec![v; 96], &mut put).unwrap());
        }
        turn.finish(&mut put).unwrap();
        out
    }

    #[test]
    fn a_video_that_loops_keeps_every_frame() {
        // Sube y baja: del último al primero hay un paso como los demás.
        let wave = |i: usize| (i.min(100 - i) * 2) as u8;
        let expected: Vec<u8> = (0..100).map(|i| wave((i + BLEND) % 100)).collect();
        assert_eq!(turned((0..100).map(wave)), expected);
        // Y uno que no se mueve.
        assert_eq!(turned([7; 40].into_iter()), [7; 40]);
    }

    #[test]
    fn a_video_that_does_not_loop_fades_into_its_start() {
        let out = turned((0..100).map(|i| i * 2));
        assert_eq!(out.len(), 100 - BLEND);
        assert_eq!((out[0], out[75]), (24, 174));
        // El fundido va del final al principio, y de ahí al primero.
        let fade = |w: &[u8]| w[1] < w[0] && w[0] - w[1] < 20;
        assert!(out[75..].windows(2).all(fade), "{out:?}");
        assert!(out[87].abs_diff(out[0]) < 20, "{out:?}");
    }

    #[test]
    fn a_very_short_one_comes_out_whole() {
        for n in [1, 5, 12, 13, 23] {
            assert_eq!(turned(0..n), (0..n).collect::<Vec<_>>());
        }
    }

    #[test]
    fn colors_are_the_ones_of_the_bundled_videos() {
        // BT.709 de rango limitado: negro, blanco, rojo y azul.
        for (bgr, yuv) in [
            ([0, 0, 0], [16, 128, 128]),
            ([255, 255, 255], [235, 128, 128]),
            ([0, 0, 255], [63, 102, 240]),
            ([255, 0, 0], [32, 240, 118]),
        ] {
            let row = [bgr[0], bgr[1], bgr[2], 0].repeat(2);
            let [y, u, v] = yuv;
            assert_eq!(planes((2, 2), |_| &row), [y, y, y, y, u, v]);
        }
        let rows = [[0; 16], [255; 16]];
        assert_eq!(
            planes((4, 2), |y| &rows[y])[..8],
            [16, 16, 16, 16, 235, 235, 235, 235]
        );
    }

    #[test]
    fn the_whole_video_has_a_limit_at_every_quality() {
        let last = QUALITY[QUALITY.len() - 1];
        assert!(QUALITY.iter().all(|&qp| small_enough(80_000, 1, qp)));
        assert!(
            QUALITY
                .iter()
                .all(|&qp| !small_enough(MOST + 1, FRAMES, qp))
        );
        assert!(small_enough(MOST, FRAMES, last) && !small_enough(MOST, FRAMES, QUALITY[0]));
    }

    /// Lo que pide el descodificador de la app: SPS y PPS delante, una sola
    /// porción por imagen y ninguna entera después de la primera.
    #[test]
    fn the_stream_is_the_plain_kind() {
        let size = (64, 48);
        let mut encoder = Encoder::new(size, QUALITY[0]).unwrap();
        for i in 0..5u8 {
            let pixel = |p| (p % 64) as u8 * 3 + i * 9;
            let frame: Vec<u8> = (0..64 * 48 * 3 / 2).map(pixel).collect();
            let mut out = Vec::new();
            encoder.push(&frame, &mut out).unwrap();
            let starts = out.windows(4).filter(|w| w[..3] == [0, 0, 1]);
            let kinds: Vec<u8> = starts.map(|w| w[3] & 31).collect();
            assert_eq!(kinds, if i == 0 { vec![7, 8, 5] } else { vec![1] });
            if i > 0 {
                continue;
            }
            // La cabecera de la porción, hasta `disable_deblocking_filter_idc`.
            let at = out.windows(4).rposition(|w| w == [0, 0, 1, 0x65]).unwrap() + 4;
            let mut bits = out[at..]
                .iter()
                .flat_map(|b| (0..8).rev().map(move |n| b >> n & 1));
            let mut ue = |skip: usize| {
                let zeros = bits.by_ref().skip(skip).take_while(|b| *b == 0).count();
                (0..zeros).fold(1, |n, _| n * 2 + u32::from(bits.next().unwrap())) - 1
            };
            assert_eq!([ue(0), ue(0), ue(0)], [0, 2, 0]);
            // Tras 15 bits, `idr_pic_id`; tras dos más, el cuantificador.
            ue(15);
            assert_eq!((ue(2), ue(0)), (6, 1));
        }
    }
}
