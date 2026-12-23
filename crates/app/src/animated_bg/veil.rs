//! Cuánto hay que oscurecer (o aclarar) los paneles para que el texto se lea
//! sobre lo más claro y lo más oscuro que pasa por detrás.

use dl_pixels::film::{Area, pitch};
use dl_pixels::reduce::sum;

/// Lo más claro y lo más oscuro de cada franja vertical del fondo en todo el
/// bucle, medido en cuadros de 16 píxeles: el gris con su misma luminancia.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Light {
    pub high: [u8; COLUMNS],
    pub low: [u8; COLUMNS],
}

pub const COLUMNS: usize = 16;
const BLOCK: usize = 16;
/// Lo que tapa un panel, como poco y como mucho.
const LEAST: f32 = 0.30;
const MOST: f32 = 0.97;
/// Lo opaco que es un panel mientras el fondo pueda atenuarse, y hasta dónde.
const PANEL: f32 = 0.5;
const DIMMEST: f32 = 0.35;

impl Default for Light {
    fn default() -> Light {
        Light {
            high: [0; COLUMNS],
            low: [255; COLUMNS],
        }
    }
}

/// No se sabe nada del fondo: puede haber de todo.
pub const ANY_LIGHT: Light = Light {
    high: [255; COLUMNS],
    low: [0; COLUMNS],
};

fn linear(v: f32) -> f32 {
    let v = v / 255.;
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn luminance([r, g, b]: [f32; 3]) -> f32 {
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

fn gray(luminance: f32) -> u8 {
    let v = if luminance <= 0.003_130_8 {
        luminance * 12.92
    } else {
        1.055 * luminance.powf(1. / 2.4) - 0.055
    };
    (v * 255.).round() as u8
}

/// Contraste WCAG entre dos luminancias.
fn contrast(a: f32, b: f32) -> f32 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

impl Light {
    /// Suma un trozo de un fondo de `width` píxeles de ancho.
    pub fn look(&mut self, area: Area, band: &[u32], width: usize) {
        for top in (0..area.h).step_by(BLOCK) {
            let rows = BLOCK.min(area.h - top);
            for from in (0..area.w).step_by(BLOCK) {
                let to = (from + BLOCK).min(area.w);
                let sum = sum(area.rows(band, pitch(width)).skip(top).take(rows), from, to);
                let n = ((to - from) * rows) as f32;
                let v = gray(luminance(sum.map(|s| s as f32 / n)));
                let column = ((area.x + from) * COLUMNS / width).min(COLUMNS - 1);
                self.high[column] = self.high[column].max(v);
                self.low[column] = self.low[column].min(v);
            }
        }
    }

    /// Lo más claro y lo más oscuro de la parte del fondo que se ve a lo ancho
    /// (de 0 a 1).
    pub fn behind(&self, shown: (f32, f32)) -> (u8, u8) {
        let n = COLUMNS as f32;
        let from = ((shown.0 * n) as usize).min(COLUMNS - 1);
        let to = ((shown.1 * n).ceil() as usize).clamp(from + 1, COLUMNS);
        (
            self.low[from..to].iter().copied().min().unwrap_or(0),
            self.high[from..to].iter().copied().max().unwrap_or(255),
        )
    }
}

/// Un panel sobre el fondo y el texto que lleva.
#[derive(Clone, Copy, Debug)]
pub struct Panel {
    pub color: [u8; 3],
    pub text: [u8; 3],
    /// El texto atenuado (fechas, nombres de canal).
    pub muted: [u8; 3],
}

/// Cuánto tiene que tapar el panel, con el fondo a toda su luz. «Oscurecer
/// detrás del texto»: poco (el texto normal cumple 4,5:1), lo justo (también el
/// atenuado) o mucho.
pub fn alpha(panel: Panel, range: (u8, u8), level: u8) -> f32 {
    let enough = |alpha: f32| {
        [range.0, range.1].into_iter().all(|v| {
            let mix = |c: u8| f32::from(v) * (1. - alpha) + f32::from(c) * alpha;
            let back = luminance(panel.color.map(mix));
            let reads = |c: [u8; 3], want| contrast(luminance(c.map(f32::from)), back) >= want;
            reads(panel.text, 4.5) && reads(panel.muted, if level == 0 { 3. } else { 4.5 })
        })
    };
    let least = (0..)
        .map(|i| LEAST + i as f32 * 0.01)
        .find(|&a| a >= MOST || enough(a))
        .unwrap_or(MOST);
    if level >= 2 {
        (least + 0.12).min(MOST)
    } else {
        least.min(MOST)
    }
}

/// Reparte ese velo: cuánto se ve el propio fondo y lo opacos que son los
/// paneles. Con todo el velo en los paneles, los huecos entre ellos brillarían
/// como rendijas.
pub fn split(alpha: f32) -> (f32, f32) {
    let light = ((1. - alpha) / (1. - PANEL)).clamp(DIMMEST, 1.);
    (light, 1. - (1. - alpha) / light)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DARK: Panel = Panel {
        color: [0; 3],
        text: [0xe6, 0xe8, 0xeb],
        muted: [0x9a, 0xa1, 0xab],
    };
    const PALE: Panel = Panel {
        color: [255; 3],
        text: [0x1d, 0x22, 0x2b],
        muted: [0x55, 0x5e, 0x6c],
    };

    /// El contraste de `text` con todo compuesto: `base` es negro o blanco,
    /// según el tema.
    fn read(p: Panel, text: [u8; 3], v: u8, light: f32, base: u8, alpha: f32) -> f32 {
        let under = f32::from(base) * (1. - light) + f32::from(v) * light;
        let back = p.color.map(|c| under * (1. - alpha) + f32::from(c) * alpha);
        contrast(luminance(text.map(f32::from)), luminance(back))
    }

    #[test]
    fn text_reads_over_the_brightest_and_the_darkest() {
        for (panel, base) in [(DARK, 0), (PALE, 255)] {
            for range in [(0, 255), (0, 40), (200, 255), (90, 160)] {
                let a = alpha(panel, range, 1);
                let (light, opaque) = split(a);
                // Con cualquier intensidad: bajarla nunca lo empeora.
                for light in [0.5, 0.75, 1.].map(|k| light * k) {
                    for v in [range.0, range.1] {
                        for text in [panel.text, panel.muted] {
                            assert!(
                                read(panel, text, v, light, base, opaque) >= 4.49,
                                "{range:?} {a}"
                            );
                        }
                    }
                }
                assert!(alpha(panel, range, 0) <= a && alpha(panel, range, 2) >= a);
            }
        }
        // Sobre un fondo casi negro el velo es el mínimo: se ve el fondo.
        assert_eq!(alpha(DARK, (0, 30), 1), LEAST);
        assert_eq!(split(LEAST), (1., LEAST));
        // Y con uno muy claro, los huecos no brillan más del doble.
        assert_eq!(split(0.75), (0.5, 0.5));
    }

    #[test]
    fn looks_by_columns_with_the_luminance_of_the_color() {
        let mut l = Light::default();
        // 256 de ancho: 16 por columna. Blanco a la izquierda, azul puro en
        // la última.
        let mut row = vec![0xff000000u32; 256];
        row[..16].fill(0xffffffff);
        row[240..].fill(0xff0000ff);
        l.look(
            Area {
                x: 0,
                y: 0,
                w: 256,
                h: 16,
            },
            &row.repeat(16),
            256,
        );
        assert_eq!((l.high[0], l.low[0], l.high[1]), (255, 255, 0));
        // El azul puro ilumina como un gris medio-oscuro, no como 18.
        assert!((70..80).contains(&l.high[15]), "{}", l.high[15]);
        // Un trozo que empieza a media imagen.
        l.look(
            Area {
                x: 16,
                y: 0,
                w: 16,
                h: 4,
            },
            &[0xff808080; 256 * 4],
            256,
        );
        assert_eq!((l.high[1], l.low[1]), (128, 0));

        assert_eq!(l.behind((0., 1.)), (0, 255));
        // Recortado a la mitad derecha, el blanco no se ve.
        assert_eq!(l.behind((0.5, 0.7)), (0, 0));
    }
}
