//! I420 → RGBA (BT.601, rango limitado) en enteros, sin asignar memoria.

use crate::Frame;

pub fn i420_to_rgba(f: &Frame<'_>, out: &mut [u8]) {
    for row in 0..f.height {
        let y_row = &f.y.data[row * f.y.stride..][..f.width];
        let u_row = &f.u.data[(row / 2) * f.u.stride..];
        let v_row = &f.v.data[(row / 2) * f.v.stride..];
        let dst = &mut out[row * f.width * 4..][..f.width * 4];
        for (x, px) in dst.chunks_exact_mut(4).enumerate() {
            let c = i32::from(y_row[x]) - 16;
            let d = i32::from(u_row[x / 2]) - 128;
            let e = i32::from(v_row[x / 2]) - 128;
            let r = (298 * c + 409 * e + 128) >> 8;
            let g = (298 * c - 100 * d - 208 * e + 128) >> 8;
            let b = (298 * c + 516 * d + 128) >> 8;
            px[0] = r.clamp(0, 255) as u8;
            px[1] = g.clamp(0, 255) as u8;
            px[2] = b.clamp(0, 255) as u8;
            px[3] = 255;
        }
    }
}
