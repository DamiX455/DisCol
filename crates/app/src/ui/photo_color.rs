//! Solo se conserva el color de las últimas fotos, nunca sus píxeles.
use super::AttachmentData;
use crate::bridge::{ImageKey, Pixels};
use slint::Color;
use std::cell::RefCell;

thread_local! {
    static COLORS: RefCell<[Option<(u64,Color)>; 256]> = const { RefCell::new([None; 256]) };
}

fn mean(bytes: &[u8], channels: usize) -> Color {
    let mut total = [0u32; 3];
    let mut weight = 0;
    let pixels = bytes.len() / channels;
    for p in bytes
        .chunks_exact(channels)
        .step_by(pixels.div_ceil(256).max(1))
    {
        let a = u32::from(p.get(3).copied().unwrap_or(255));
        for (sum, value) in total.iter_mut().zip(p) {
            *sum += u32::from(*value) * a;
        }
        weight += a;
    }
    if weight == 0 {
        return Color::default();
    }
    let [r, g, b] = total.map(|v| (v / weight) as u8);
    Color::from_rgb_u8(r, g, b)
}

pub(super) fn remember(key: &ImageKey, px: &Pixels) {
    if let ImageKey::Attachment(id, ..) = *key {
        let color = mean(
            px.as_bytes(),
            if matches!(px, Pixels::Rgb(_)) { 3 } else { 4 },
        );
        COLORS.with_borrow_mut(|table| table[(id ^ (id >> 22)) as usize % 256] = Some((id, color)));
    }
}

// Componentes constantes de ThumbHash. https://evanw.github.io/thumbhash/
pub(super) fn thumbhash(value: &str) -> Option<[u8; 3]> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    if !(8..=128).contains(&value.len()) {
        return None;
    }
    let mut data = [0; 96];
    let n = STANDARD.decode_slice(value, &mut data).ok()?;
    let head = u32::from_le_bytes([data[0], data[1], data[2], 0]);
    if n < 5 || (head & 0x800000 != 0 && (n < 6 || data[5] & 15 == 0)) {
        return None;
    }
    let l = (head & 63) as f32 / 63.;
    let p = ((head >> 6) & 63) as f32 / 31.5 - 1.;
    let q = ((head >> 12) & 63) as f32 / 31.5 - 1.;
    let b = l - 2. * p / 3.;
    let r = (3. * l - b + q) / 2.;
    Some([r, r - q, b].map(|v| (v.clamp(0., 1.) * 255.).round() as u8))
}

#[test]
fn thumbhash_rejects_bad_headers() {
    assert_eq!(thumbhash("invalid!"), None);
    assert_eq!(thumbhash("AAAA"), None);
    let [r, g, b] = thumbhash("AAAAAAAA").unwrap();
    assert_eq!((r, b), (0, 170));
    assert!((42..=43).contains(&g));
}

pub(super) fn get(a: &AttachmentData) -> Color {
    if a.spoiler || a.blurred {
        return Color::default();
    }
    if let Some([r, g, b]) = a.placeholder {
        return Color::from_rgb_u8(r, g, b);
    }
    if let Some(ImageKey::Attachment(id, ..)) = a.image.as_ref().map(|r| &r.key) {
        return COLORS.with_borrow(|table| {
            table[(*id ^ (*id >> 22)) as usize % 256]
                .filter(|(key, _)| key == id)
                .map_or_else(Color::default, |(_, color)| color)
        });
    }
    Color::default()
}

pub(super) fn clear() {
    COLORS.with_borrow_mut(|t| t.fill(None));
}

#[test]
fn mean_skips_transparent_pixels() {
    assert_eq!(
        mean(&[200, 60, 0, 0, 20, 100], 3),
        Color::from_rgb_u8(100, 40, 50)
    );
    assert_eq!(
        mean(&[0, 0, 0, 0, 20, 40, 60, 255], 4),
        Color::from_rgb_u8(20, 40, 60)
    );
    assert_eq!(mean(&[], 3), Color::default());
}
