//! Color dominante de un avatar, oscurecido, para el fondo de su tarjeta en
//! la llamada. Se calcula una vez con los píxeles ya decodificados y se
//! guarda solo el color.

use std::cell::RefCell;

use crate::bridge::{ImageKey, Pixels, url_hash};

/// Colores recordados (16 bytes cada uno).
const MAX_TINTS: usize = 64;
/// El canal más alto del fondo: el nombre en blanco se lee siempre (más de
/// 8:1) y la tarjeta no deslumbra en negro OLED.
const MAX_CHANNEL: u32 = 84;

thread_local! {
    /// (persona, hash del avatar) → color; lo más reciente, al final.
    static TINTS: RefCell<Vec<(u64, u32, [u8; 3])>> = const { RefCell::new(Vec::new()) };
}

/// El color que más se repite (en 512 cubos), con ventaja para los vivos: un
/// dibujo con fondo gris da su color y no el gris. `None`: nada opaco.
fn dominant(bytes: &[u8], channels: usize) -> Option<[u8; 3]> {
    // Peso y sumas de cada cubo: 8 KB de pila solo durante el cálculo.
    let mut bins = [[0u32; 4]; 512];
    for px in bytes.chunks_exact(channels) {
        if channels == 4 && px[3] < 128 {
            continue;
        }
        let rgb = [px[0], px[1], px[2]].map(u32::from);
        let spread = rgb.iter().max()? - rgb.iter().min()?;
        let weight = 1 + spread / 24;
        let bin = &mut bins[((rgb[0] >> 5) << 6 | (rgb[1] >> 5) << 3 | rgb[2] >> 5) as usize];
        bin[0] += weight;
        for (sum, c) in bin[1..].iter_mut().zip(rgb) {
            *sum += c * weight;
        }
    }
    let [weight, r, g, b] = *bins.iter().max_by_key(|b| b[0])?;
    (weight > 0).then(|| [r, g, b].map(|c| (c / weight) as u8))
}

/// Baja el color hasta [`MAX_CHANNEL`] sin cambiar su tono.
fn darken(rgb: [u8; 3]) -> [u8; 3] {
    let max = u32::from(*rgb.iter().max().unwrap_or(&0)).max(MAX_CHANNEL);
    rgb.map(|c| (u32::from(c) * MAX_CHANNEL / max) as u8)
}

/// El fondo de la tarjeta de quien tiene este avatar.
pub(super) fn of(key: &ImageKey, pixels: &Pixels) -> Option<slint::Color> {
    let ImageKey::VoiceAvatar(user, hash, _) = key else {
        return None;
    };
    let hash = url_hash(hash);
    let [r, g, b] = TINTS.with_borrow_mut(|t| {
        if let Some(hit) = t.iter().find(|t| (t.0, t.1) == (*user, hash)) {
            return Some(hit.2);
        }
        let channels = match pixels {
            Pixels::Rgb(_) => 3,
            Pixels::Rgba(_) => 4,
        };
        let color = darken(dominant(pixels.as_bytes(), channels)?);
        if t.len() >= MAX_TINTS {
            t.remove(0);
        }
        t.push((*user, hash, color));
        Some(color)
    })?;
    Some(slint::Color::from_rgb_u8(r, g, b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::{Rgb8Pixel, SharedPixelBuffer};

    #[test]
    fn the_lively_color_wins() {
        // Dos tercios de gris y un tercio de azul.
        let mut px = [128u8, 128, 128].repeat(20);
        px.extend([20u8, 40, 220].repeat(10));
        assert_eq!(dominant(&px, 3), Some([20, 40, 220]));
        // Lo transparente no cuenta.
        let mut px = [255u8, 0, 0, 0].repeat(30);
        px.extend([0u8, 200, 0, 255]);
        assert_eq!(dominant(&px, 4), Some([0, 200, 0]));
        assert_eq!(dominant(&[255, 0, 0, 0], 4), None);
    }

    #[test]
    fn always_dark_enough_for_white_text() {
        assert_eq!(darken([255, 255, 255]), [84, 84, 84]);
        assert_eq!(darken([20, 40, 220]), [7, 15, 84]);
        // Uno ya oscuro no se aclara.
        assert_eq!(darken([10, 20, 30]), [10, 20, 30]);
    }

    #[test]
    fn computed_once_per_avatar() {
        let solid = |r, g, b| {
            let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(4, 4);
            buf.make_mut_slice().fill(Rgb8Pixel::new(r, g, b));
            Pixels::Rgb(buf)
        };
        let key = |hash: &str| ImageKey::VoiceAvatar(5, hash.into(), 64);
        let first = of(&key("aa"), &solid(200, 0, 0));
        assert!(first.is_some());
        // Mismo avatar a otro tamaño: el color guardado.
        assert_eq!(of(&key("aa"), &solid(0, 200, 0)), first);
        assert_ne!(of(&key("bb"), &solid(0, 200, 0)), first);
        assert_eq!(of(&ImageKey::Emoji(1, 2), &solid(1, 1, 1)), None);
    }
}
