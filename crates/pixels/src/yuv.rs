//! De I420 (BT.709, rango limitado) a los píxeles de Windows (BGRX).

/// Una fila de un múltiplo de 16 píxeles. La croma se interpola en horizontal
/// con la muestra siguiente; si `u` y `v` acaban justo, se repite la última.
#[cfg(target_arch = "x86_64")]
pub fn row(y: &[u8], u: &[u8], v: &[u8], out: &mut [u32]) {
    use std::arch::x86_64::*;
    let n = out.len();
    assert!(n.is_multiple_of(16) && y.len() >= n && u.len() >= n / 2 && v.len() == u.len());
    // SAFETY: SSE2 está en todo x86-64 y cada lectura y escritura cae dentro
    // de lo comprobado arriba.
    unsafe {
        let zero = _mm_setzero_si128();
        let (middle, gain, black) = (
            _mm_set1_epi16(128),
            _mm_set1_epi16(18997),
            _mm_set1_epi16(-1160),
        );
        let (ub, ug) = (_mm_set1_epi16(135), _mm_set1_epi16(14));
        let (vg, vr) = (_mm_set1_epi16(34), _mm_set1_epi16(115));
        let opaque = _mm_set1_epi8(-1);
        for x in (0..n).step_by(16) {
            let chroma = |p: &[u8]| {
                let a = _mm_loadl_epi64(p.as_ptr().add(x / 2).cast());
                let b = if x / 2 + 8 < p.len() {
                    _mm_loadl_epi64(p.as_ptr().add(x / 2 + 1).cast())
                } else {
                    let last = _mm_slli_si128(_mm_cvtsi32_si128(p[x / 2 + 7].into()), 7);
                    _mm_or_si128(_mm_srli_si128(a, 1), last)
                };
                _mm_unpacklo_epi8(a, _mm_avg_epu8(a, b))
            };
            let (yy, uu, vv) = (
                _mm_loadu_si128(y.as_ptr().add(x).cast()),
                chroma(u),
                chroma(v),
            );
            let half = |yy, uu, vv| {
                let l = _mm_adds_epi16(_mm_mulhi_epu16(yy, gain), black);
                let (u, v) = (_mm_sub_epi16(uu, middle), _mm_sub_epi16(vv, middle));
                let b = _mm_adds_epi16(l, _mm_mullo_epi16(u, ub));
                let g = _mm_add_epi16(_mm_mullo_epi16(u, ug), _mm_mullo_epi16(v, vg));
                let r = _mm_adds_epi16(l, _mm_mullo_epi16(v, vr));
                (
                    _mm_srai_epi16(b, 6),
                    _mm_srai_epi16(_mm_subs_epi16(l, g), 6),
                    _mm_srai_epi16(r, 6),
                )
            };
            let low = half(
                _mm_unpacklo_epi8(yy, yy),
                _mm_unpacklo_epi8(uu, zero),
                _mm_unpacklo_epi8(vv, zero),
            );
            let high = half(
                _mm_unpackhi_epi8(yy, yy),
                _mm_unpackhi_epi8(uu, zero),
                _mm_unpackhi_epi8(vv, zero),
            );
            let b = _mm_packus_epi16(low.0, high.0);
            let g = _mm_packus_epi16(low.1, high.1);
            let r = _mm_packus_epi16(low.2, high.2);
            let (bg, ra) = (_mm_unpacklo_epi8(b, g), _mm_unpacklo_epi8(r, opaque));
            let to: *mut __m128i = out.as_mut_ptr().add(x).cast();
            _mm_storeu_si128(to, _mm_unpacklo_epi16(bg, ra));
            _mm_storeu_si128(to.add(1), _mm_unpackhi_epi16(bg, ra));
            let (bg, ra) = (_mm_unpackhi_epi8(b, g), _mm_unpackhi_epi8(r, opaque));
            _mm_storeu_si128(to.add(2), _mm_unpacklo_epi16(bg, ra));
            _mm_storeu_si128(to.add(3), _mm_unpackhi_epi16(bg, ra));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn grays_primaries_and_chroma_between_samples() {
        // Blanco, negro y el rojo puro de BT.709.
        let mut y = [235; 16];
        y[2..4].fill(16);
        y[4..6].fill(63);
        let (mut u, mut v) = ([128; 8], [128; 8]);
        (u[2], v[2]) = (102, 240);
        let mut out = [0; 16];
        super::row(&y, &u, &v, &mut out);
        let near =
            |a: u32, b: u32| (0..3).all(|c| (a >> (c * 8) & 255).abs_diff(b >> (c * 8) & 255) < 4);
        assert!(
            near(out[0], 0xffffff) && near(out[2], 0) && near(out[4], 0xff0000),
            "{out:x?}"
        );
        assert!(out.iter().all(|p| p >> 24 == 255));
        // La columna impar mezcla su croma con la siguiente; la última, no.
        assert!(out[3] & 0xff0000 > 0x100000 && near(out[15], 0xffffff));
    }
}
