//! Miniaturas RGB de 3 × 2, precalculadas para no volver a abrir los seis recursos.
use slint::Color;
use std::io::{Read, Seek, SeekFrom};

const BUILT: [[[u8; 3]; 6]; 6] = [
    [
        [13, 9, 4],
        [33, 20, 9],
        [6, 3, 1],
        [9, 6, 3],
        [23, 14, 6],
        [4, 2, 1],
    ],
    [
        [5, 9, 15],
        [23, 32, 42],
        [17, 25, 33],
        [5, 11, 17],
        [10, 16, 23],
        [9, 15, 21],
    ],
    [
        [13, 15, 19],
        [17, 19, 24],
        [12, 13, 17],
        [15, 17, 21],
        [46, 50, 62],
        [28, 31, 39],
    ],
    [
        [1, 2, 2],
        [2, 2, 2],
        [1, 2, 2],
        [21, 6, 3],
        [14, 5, 2],
        [16, 5, 2],
    ],
    [
        [14, 19, 22],
        [38, 50, 56],
        [39, 51, 56],
        [24, 31, 35],
        [32, 42, 46],
        [29, 37, 41],
    ],
    [
        [24, 46, 61],
        [30, 60, 74],
        [18, 43, 52],
        [10, 25, 29],
        [12, 32, 36],
        [7, 18, 22],
    ],
];

fn mean(pixels: &[[u8; 3]]) -> Option<Color> {
    let mut sum = [0u32; 3];
    for pixel in pixels {
        for (s, c) in sum.iter_mut().zip(pixel) {
            *s += u32::from(*c)
        }
    }
    let peak = *sum.iter().max()?;
    if peak == 0 {
        return None;
    }
    let [r, g, b] = sum.map(|n| (n * 255 / peak) as u8);
    Some(Color::from_rgb_u8(r, g, b))
}

// DCBUCLE2 guarda tiras JPEG independientes. Solo se decodifican tres,
// una por vez, con límites antes de reservar memoria.
fn sample(mut file: std::fs::File) -> Option<Color> {
    let mut h = [0u8; 26];
    file.read_exact(&mut h).ok()?;
    let word = |i: usize| u16::from_le_bytes([h[i], h[i + 1]]);
    let (height, strip) = (word(10), word(12));
    if &h[..8] != b"DCBUCLE2" || !(2..=4096).contains(&height) || !(8..=256).contains(&strip) {
        return None;
    }
    let n = usize::from(height.div_ceil(strip));
    let mut sizes = vec![0u8; 4 * n];
    file.read_exact(&mut sizes).ok()?;
    let mut at = 26
        + 4 * n as u64
        + 68 * u64::from(h[16])
        + u64::from(u32::from_le_bytes(h[22..].try_into().ok()?));
    let mut pixels = Vec::new();
    for (i, &b) in sizes.as_chunks::<4>().0.iter().enumerate() {
        let size = u32::from_le_bytes(b);
        if [n / 6, n / 2, n * 5 / 6].contains(&i) {
            if size > 1 << 20 {
                return None;
            }
            file.seek(SeekFrom::Start(at)).ok()?;
            let mut data = vec![0; size as usize];
            file.read_exact(&mut data).ok()?;
            let mut reader = image::ImageReader::with_format(
                std::io::Cursor::new(data),
                image::ImageFormat::Jpeg,
            );
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(4096);
            limits.max_image_height = Some(256);
            limits.max_alloc = Some(8 << 20);
            reader.limits(limits);
            let thumb = reader.decode().ok()?.thumbnail_exact(8, 1).to_rgb8();
            pixels.extend(thumb.pixels().map(|p| p.0));
        }
        at += u64::from(size);
    }
    mean(&pixels)
}

pub(super) fn background(photo: i32) -> Option<Color> {
    match photo {
        1..=6 => mean(&BUILT[(photo - 1) as usize]),
        7 => sample(std::fs::File::open(super::path()?.with_file_name("propia.bucle")).ok()?),
        8 => {
            let path = super::path()?;
            let mut ini = String::new();
            std::fs::File::open(path.with_file_name("ventana.ini"))
                .ok()?
                .take(1024)
                .read_to_string(&mut ini)
                .ok()?;
            let name = ini.lines().find_map(|l| l.strip_prefix("fondo=bucle:"))?;
            if name.contains(['/', '\\', ':']) || !name.ends_with(".bucle") {
                return None;
            }
            sample(std::fs::File::open(path.with_file_name("fondos").join(name)).ok()?)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dominant_hue() {
        assert_eq!(mean(&[]), None);
        assert_eq!(mean(&[[0; 3]]), None);
        assert_eq!(
            mean(&[[20, 0, 0], [0, 10, 0]]),
            Some(Color::from_rgb_u8(255, 127, 0))
        );
        assert_eq!(mean(&[[40; 3]]), Some(Color::from_rgb_u8(255, 255, 255)));
        assert_eq!(background(4).unwrap().red(), 255);
    }
}
