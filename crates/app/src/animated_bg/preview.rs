//! Lo que se ve en Ajustes › Fondos: la miniatura de cada fondo y, bajo el
//! puntero, el vídeo en pequeño. Nada de esto se queda en memoria al salir.

use super::reel::{Reel, Sink, Source, band};
use dl_pixels::film::{Area, pitch};
use dl_pixels::reduce::Reducer;
use slint::{Color, Image, Rgb8Pixel, SharedPixelBuffer};
use std::io;

/// Ancho aproximado de las miniaturas.
const WIDTH: usize = 320;
/// Fotogramas por segundo de la vista previa.
pub const FPS: u64 = 15;

fn image(size: (usize, usize), px: impl Iterator<Item = [u8; 3]>) -> Image {
    let mut out = SharedPixelBuffer::<Rgb8Pixel>::new(size.0 as u32, size.1 as u32);
    for (to, [r, g, b]) in out.make_mut_slice().iter_mut().zip(px) {
        *to = Rgb8Pixel { r, g, b };
    }
    Image::from_rgb8(out)
}

fn rgb(px: &u32) -> [u8; 3] {
    let [_, r, g, b] = px.to_be_bytes();
    [r, g, b]
}

/// La miniatura de uno incluido, que ya va hecha.
pub fn packed(jpeg: &[u8]) -> Image {
    let Ok(image_) = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg) else {
        return Image::default();
    };
    let small = image_.into_rgb8();
    let size = (small.width() as usize, small.height() as usize);
    image(size, small.pixels().map(|p| p.0))
}

/// Un fondo en pequeño: quieto, o avanzando a cada `step`.
pub struct Preview {
    reel: Reel,
    small: Reducer,
    band: Vec<u32>,
}

impl Preview {
    pub fn open(source: &Source) -> io::Result<Preview> {
        let reel = source.open()?;
        let size = reel.size();
        Ok(Preview {
            small: Reducer::new(size, size.0.div_ceil(WIDTH).max(1)),
            band: band(size.0),
            reel,
        })
    }

    /// El siguiente, según los que pasan por segundo.
    pub fn step(&mut self) -> io::Result<()> {
        let every = self.reel.every().max(1);
        let n = if self.reel.frame() == 0 {
            1
        } else {
            (1_000_000 / FPS / every).max(1) as usize
        };
        let pitch = pitch(self.reel.size().0);
        let small = &mut self.small;
        let mut out = |a: Area, px: &[u32]| small.feed(a.y, a.rows(px, pitch));
        self.reel.advance(
            n,
            true,
            Some(Sink {
                band: &mut self.band,
                out: &mut out,
            }),
        )?;
        self.small.flush();
        Ok(())
    }

    pub fn moves(&self) -> bool {
        self.reel.every() > 0
    }

    pub fn image(&self) -> Image {
        image(self.small.size, self.small.px.iter().map(rgb))
    }

    /// El color que domina, sin contar lo gris.
    pub fn accent(&self) -> Option<Color> {
        accent(self.small.px.iter().map(rgb))
    }
}

fn accent(px: impl Iterator<Item = [u8; 3]>) -> Option<Color> {
    let mut sum = [0u64; 3];
    for p in px {
        let (high, low) = (p[0].max(p[1]).max(p[2]), p[0].min(p[1]).min(p[2]));
        for (sum, v) in sum.iter_mut().zip(p) {
            *sum += u64::from(v) * (1 + u64::from(high - low));
        }
    }
    let peak = sum.into_iter().max().filter(|p| *p > 0)?;
    let [r, g, b] = sum.map(|n| (n * 255 / peak) as u8);
    Some(Color::from_rgb_u8(r, g, b))
}

#[cfg(test)]
mod tests {
    use super::super::{bucle, catalog};
    use super::*;

    fn size(image: slint::Image) -> (u32, u32) {
        (image.size().width, image.size().height)
    }

    #[test]
    fn previews_are_small_and_move() {
        let art = &catalog::all()[0];
        assert_eq!(
            size(packed(&std::fs::read(&art.thumb).unwrap())),
            (320, 180)
        );
        assert_eq!(size(packed(b"roto")), (0, 0));
        let mut p = Preview::open(&Source::File(art.video.clone())).unwrap();
        p.step().unwrap();
        assert!(p.moves() && size(p.image()) == (320, 180));
        let first = p.small.px.clone();
        p.step().unwrap();
        assert!(p.reel.frame() == 3 && p.small.px != first);
    }

    #[test]
    fn own_files_have_a_thumbnail_too() {
        let path = std::env::temp_dir().join(format!("discol-mini-{}.bucle", std::process::id()));
        std::fs::write(&path, bucle::tests::sample(640, 360, &[40, 200])).unwrap();
        let mut p = Preview::open(&Source::File(path.clone())).unwrap();
        p.step().unwrap();
        assert_eq!(size(p.image()), (320, 180));
        std::fs::remove_file(path).unwrap();
        assert!(Preview::open(&Source::File("no-existe.bucle".into())).is_err());
    }

    #[test]
    fn dominant_hue() {
        assert_eq!(accent([].into_iter()), None);
        assert_eq!(accent([[0; 3]].into_iter()), None);
        assert_eq!(
            accent([[40; 3]].into_iter()),
            Some(Color::from_rgb_u8(255, 255, 255))
        );
        // Mucho gris y poco rojo: manda el rojo.
        let c = accent([[90; 3], [90; 3], [200, 10, 10]].into_iter()).unwrap();
        assert!(c.red() == 255 && c.green() < 60);
    }
}
