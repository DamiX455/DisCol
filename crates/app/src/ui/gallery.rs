//! Mosaico de las imágenes de un mensaje: con dos o más, cada una ocupa una
//! casilla (2, 3 o 4, y «+N» si hay más) en vez de apilarse. Cada imagen se
//! pide al tamaño de su casilla y las que no se ven no se piden.

use super::{AttachmentData, ImageReq, RowData, side_key};
use crate::bridge::ImageKey;
use dl_core::cdn;

#[path = "mosaic.rs"]
mod mosaic;
pub use mosaic::{Tile, mosaic};

/// Alto del mosaico.
pub fn height(items: &[AttachmentData]) -> i32 {
    items
        .iter()
        .filter_map(|a| a.tile)
        .map(|t| i32::from(t.y) + i32::from(t.h))
        .max()
        .unwrap_or(0)
}

/// La imagen al tamaño justo para cubrir su casilla, sin ampliarla.
fn cover(req: &ImageReq, natural: (u32, u32), tile: Tile) -> ImageReq {
    let (tw, th) = (u32::from(tile.w), u32::from(tile.h));
    let (w, h) = match natural {
        (0, _) | (_, 0) => (tw, th),
        (w, h) => {
            let scale = (f64::from(tw) / f64::from(w))
                .max(f64::from(th) / f64::from(h))
                .min(1.0);
            // Una panorámica no pide más de tres casillas de ancho.
            let side = |n: u32, max: u32| ((f64::from(n) * scale).ceil() as u32).clamp(1, max);
            (side(w, tw * 3), side(h, th * 3))
        }
    };
    let (kw, kh) = (side_key(w), side_key(h));
    ImageReq {
        key: match &req.key {
            ImageKey::Attachment(id, ..) => ImageKey::Attachment(*id, kw, kh),
            ImageKey::EmbedThumb(m, i, hash, ..) => ImageKey::EmbedThumb(*m, *i, *hash, kw, kh),
            other => other.clone(),
        },
        url: cdn::resized(&req.url, w, h, natural.0, natural.1).unwrap_or_else(|| req.url.clone()),
        w,
        h,
    }
}

/// Ordena las imágenes de cada fila en su mosaico (van al final de la lista:
/// los índices de los demás adjuntos no cambian) y quita el enlace suelto de
/// un GIF que ya se ve.
pub fn arrange(rows: &mut [RowData]) {
    for r in rows {
        let bare = match r.spans.as_slice() {
            [("link", url)] => r
                .attachments
                .iter()
                .any(|a| a.is_link_picture() && a.url == *url),
            _ => false,
        };
        if bare {
            r.spans.clear();
        }
        let in_mosaic = |a: &AttachmentData| a.image.is_some() && a.natural.is_some();
        if r.attachments.iter().filter(|a| in_mosaic(a)).count() < 2 {
            continue;
        }
        let (tiles, mut rest): (Vec<_>, Vec<_>) = std::mem::take(&mut r.attachments)
            .into_iter()
            .partition(in_mosaic);
        let dims: Vec<(u32, u32)> = tiles.iter().filter_map(|a| a.natural).collect();
        for ((mut a, tile), natural) in tiles.into_iter().zip(mosaic(&dims)).zip(dims) {
            a.image = a
                .image
                .filter(|_| tile.w > 0)
                .map(|req| cover(&req, natural, tile));
            a.tile = Some(tile);
            rest.push(a);
        }
        r.attachments = rest;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(id: u64, w: u32, h: u32) -> AttachmentData {
        super::super::attachment_data(
            &serde_json::from_str(&serde_json::json!({
                "id": id.to_string(), "filename": format!("{id}.png"),
                "url": format!("https://cdn.discordapp.com/attachments/1/{id}/a.png?ex=1"),
                "proxy_url": format!("https://media.discordapp.net/attachments/1/{id}/a.png?ex=1"),
                "width": w, "height": h
            }).to_string())
            .unwrap(),
        )
    }

    #[test]
    fn pictures_are_asked_at_the_size_of_their_tile() {
        let mut a = picture(7, 4000, 3000);
        a.tile = Some(mosaic(&[(4000, 3000), (4000, 3000)])[0]);
        let t = a.tile.unwrap();
        let req = cover(a.image.as_ref().unwrap(), a.natural.unwrap(), t);
        assert!(req.w >= u32::from(t.w) && req.h >= u32::from(t.h));
        assert!(req.w <= u32::from(t.w) + 2);
        assert_eq!(req.key, ImageKey::Attachment(7, req.w as u16, req.h as u16));
        assert!(req.url.contains(&format!("width={}", req.w)), "{}", req.url);
        assert!(req.url.contains("ex=1"));
        // Pequeña: nunca se pide más grande que el original.
        let small = picture(8, 50, 40);
        let req = cover(small.image.as_ref().unwrap(), small.natural.unwrap(), t);
        assert_eq!((req.w, req.h), (50, 40));
    }
}
