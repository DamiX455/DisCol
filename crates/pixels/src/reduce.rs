//! Imágenes más pequeñas y medias por cuadros, para las vistas previas y saber
//! qué hay detrás del texto.

/// Reduce una imagen que llega por filas completas a la media de cada
/// cuadrado de `by` píxeles.
pub struct Reducer {
    by: usize,
    pub size: (usize, usize),
    pub px: Vec<u32>,
    sums: Vec<[u32; 4]>,
    row: usize,
}

impl Reducer {
    pub fn new(from: (usize, usize), by: usize) -> Reducer {
        let size = (from.0.div_ceil(by), from.1.div_ceil(by));
        Reducer {
            by,
            size,
            px: vec![0; size.0 * size.1],
            sums: vec![[0; 4]; size.0],
            row: 0,
        }
    }

    /// Filas enteras de la imagen, desde la `y`.
    pub fn feed<'a>(&mut self, y: usize, rows: impl Iterator<Item = &'a [u32]>) {
        for (i, line) in rows.enumerate() {
            let row = (y + i) / self.by;
            if row != self.row {
                self.flush();
                self.row = row;
            }
            for (sum, px) in self.sums.iter_mut().zip(line.chunks(self.by)) {
                for p in px {
                    let [b, g, r, _] = p.to_le_bytes();
                    for (sum, v) in sum.iter_mut().zip([b, g, r, 1]) {
                        *sum += u32::from(v);
                    }
                }
            }
        }
    }

    /// Cierra la última fila de la imagen.
    pub fn flush(&mut self) {
        let Some(line) = self.px.chunks_exact_mut(self.size.0).nth(self.row) else {
            return;
        };
        for (out, sum) in line.iter_mut().zip(&mut self.sums) {
            let [b, g, r, n] = std::mem::take(sum);
            let mean = |v: u32| v.checked_div(n).map(|v| v as u8);
            if let (Some(b), Some(g), Some(r)) = (mean(b), mean(g), mean(r)) {
                *out = u32::from_le_bytes([b, g, r, 255]);
            }
        }
        self.row = 0;
    }
}

/// Suma de [r, g, b] de las columnas `from..to` de unas filas.
pub fn sum<'a>(rows: impl Iterator<Item = &'a [u32]>, from: usize, to: usize) -> [u32; 3] {
    let mut sum = [0; 3];
    for line in rows {
        for p in &line[from..to] {
            let [b, g, r, _] = p.to_le_bytes();
            for (sum, v) in sum.iter_mut().zip([r, g, b]) {
                *sum += u32::from(v);
            }
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduces_by_squares_and_keeps_the_leftovers() {
        let gray = |v: u8| u32::from_be_bytes([255, v, v, v]);
        // 6×5 en cuadrados de 4: sobran dos columnas y una fila.
        let px: Vec<u32> = (0..30)
            .map(|i| gray(if i % 6 < 4 { 40 } else { 200 }))
            .collect();
        let mut r = Reducer::new((6, 5), 4);
        r.feed(0, px[..12].chunks(6));
        r.feed(2, px[12..].chunks(6));
        r.flush();
        assert_eq!(
            (r.size, &r.px[..]),
            ((2, 2), &[gray(40), gray(200), gray(40), gray(200)][..])
        );
    }
}
