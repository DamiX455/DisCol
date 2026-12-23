//! Conversión directa de BGRA con stride a NV12 compacto, sin copiar la pantalla completa.

/// Salida por defecto (720p30, la calidad de Discord sin Nitro).
pub const DEFAULT_MAX: (u32, u32) = (1280, 720);
/// Lo máximo que se codifica: 4K (calidad «Fuente» con Nitro).
pub const LIMIT: (u32, u32) = (3840, 2160);

#[cfg(test)]
pub fn scale_to_720p(width: u32, height: u32) -> Option<(usize, usize)> {
    scale_to(width, height, DEFAULT_MAX)
}

/// Encaja `width × height` en `max` sin deformar ni ampliar, con lados pares.
pub fn scale_to(width: u32, height: u32, max: (u32, u32)) -> Option<(usize, usize)> {
    let (w, h) = (u64::from(width), u64::from(height));
    let (mw, mh) = (u64::from(max.0), u64::from(max.1));
    if w < 2 || h < 2 || mw < 2 || mh < 2 {
        return None;
    }
    let (w, h) = if w <= mw && h <= mh {
        (w, h)
    } else if w * mh >= h * mw {
        (mw, h * mw / w)
    } else {
        (w * mh / h, mh)
    };
    // Cada par de filas y columnas comparte una muestra de croma 4:2:0.
    (w >= 2 && h >= 2).then_some((w as usize & !1, h as usize & !1))
}

pub fn convert_bgra(
    src: &[u8],
    width: u32,
    height: u32,
    pitch: u32,
    (w, h): (usize, usize),
    dst: &mut Vec<u8>,
) -> Result<(), &'static str> {
    if width < 2
        || height < 2
        || !(2..=LIMIT.0 as usize).contains(&w)
        || !(2..=LIMIT.1 as usize).contains(&h)
        || (w | h) & 1 != 0
    {
        return Err("dimensiones de captura inválidas");
    }
    if u64::from(pitch) < u64::from(width) * 4
        || u64::from(pitch) * u64::from(height) > src.len() as u64
    {
        return Err("búfer BGRA truncado");
    }
    dst.resize(w * h * 3 / 2, 0);
    let (y, uv) = dst.split_at_mut(w * h);
    // El ancho ya está acotado y cada desplazamiento cabe en el pitch (u32).
    let mut offsets = [0u32; LIMIT.0 as usize];
    let columns = &mut offsets[..w];
    for (x, col) in columns.iter_mut().enumerate() {
        *col = ((2 * x + 1) as u64 * u64::from(width) / (2 * w) as u64 * 4) as u32;
    }
    // BT.601 de rango limitado. Se promedia la crominancia del bloque de 2 x 2.
    for row in (0..h).step_by(2) {
        let offset = |r: usize| (2 * r + 1) * height as usize / (2 * h) * pitch as usize;
        let (top, bottom) = (offset(row), offset(row + 1));
        for col in (0..w).step_by(2) {
            let pos = row * w + col;
            let mut r = 0;
            let mut g = 0;
            let mut b = 0;
            for (ix, iy) in [
                (top + columns[col] as usize, pos),
                (top + columns[col + 1] as usize, pos + 1),
                (bottom + columns[col] as usize, pos + w),
                (bottom + columns[col + 1] as usize, pos + w + 1),
            ] {
                let (blue, green, red) = (src[ix] as i32, src[ix + 1] as i32, src[ix + 2] as i32);
                y[iy] = (16 + ((66 * red + 129 * green + 25 * blue + 128) >> 8)) as u8;
                r += red;
                g += green;
                b += blue;
            }
            let i = row / 2 * w + col;
            uv[i] = (128 + ((-38 * r - 74 * g + 112 * b + 512) >> 10)) as u8;
            uv[i + 1] = (128 + ((112 * r - 94 * g - 18 * b + 512) >> 10)) as u8;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_to_720p_keeps_aspect() {
        for (input, expected) in [
            ((1920, 1080), (1280, 720)),
            ((3840, 2160), (1280, 720)),
            ((1080, 1920), (404, 720)),
            ((1600, 1200), (960, 720)),
            ((2560, 1080), (1280, 540)),
            ((640, 480), (640, 480)),
            ((639, 479), (638, 478)),
        ] {
            assert_eq!(scale_to_720p(input.0, input.1), Some(expected));
        }
        assert!(scale_to_720p(0, 100).is_none());
        assert_eq!(scale_to(3840, 2160, (2560, 1440)), Some((2560, 1440)));
        assert_eq!(scale_to(1920, 1080, (2560, 1440)), Some((1920, 1080)));
        assert_eq!(scale_to(3440, 1440, (1920, 1080)), Some((1920, 802)));
        assert!(scale_to_720p(u32::MAX, 1).is_none());
    }

    #[test]
    fn bgra_scales_the_last_column_at_the_width_limit() {
        let w = LIMIT.0 as usize;
        let pitch = w * 8 + 4;
        let mut src = vec![0; pitch * 2];
        src[w * 8 - 4..w * 8].fill(255);
        let mut nv12 = Vec::new();
        convert_bgra(&src, LIMIT.0 * 2, 2, pitch as u32, (w, 2), &mut nv12).unwrap();
        assert_eq!(&nv12[w - 2..w + 1], &[16, 235, 16]);
    }

    #[test]
    fn bgra_reads_pitched_rows() {
        let bgra = [
            0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 255, 0, 0,
            0, 0,
        ];
        let mut nv12 = Vec::new();
        convert_bgra(&bgra, 2, 2, 12, (2, 2), &mut nv12).unwrap();
        assert_eq!(nv12, [16, 235, 235, 16, 128, 128]);
        assert!(convert_bgra(&bgra[..10], 2, 2, 12, (2, 2), &mut nv12).is_err());
    }
}
