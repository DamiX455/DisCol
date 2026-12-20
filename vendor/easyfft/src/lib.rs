//! See DISCOL.md: a small stand-in for easyfft with only what nnnoiseless
//! calls. Same conventions: neither direction is normalized.

pub use num_complex;

use num_complex::Complex32;
use std::f32::consts::TAU;
use std::ops::{Deref, MulAssign};
use std::sync::{Arc, Mutex};

pub mod prelude {
    pub use crate::dyn_size::realfft::{DynRealFft, DynRealIfft};
}

/// A complex FFT of `n` points plus the table that turns it into a real one
/// of `2 * n`.
struct Plan {
    n: usize,
    /// Radices from the outermost split to the innermost.
    radices: Vec<usize>,
    /// `e^(-2πi k / 2n)` for `k < 2n`.
    roots: Vec<Complex32>,
}

impl Plan {
    fn new(n: usize) -> Self {
        let mut radices = Vec::new();
        let mut rest = n;
        for p in [4, 2, 3, 5] {
            while rest % p == 0 {
                radices.push(p);
                rest /= p;
            }
        }
        assert!(n > 0 && rest == 1, "easyfft: {} points not supported", 2 * n);
        let roots = (0..2 * n)
            .map(|k| {
                let (sin, cos) = (std::f64::consts::TAU * k as f64 / (2 * n) as f64).sin_cos();
                Complex32::new(cos as f32, -sin as f32)
            })
            .collect();
        Self { n, radices, roots }
    }

    /// The plans made so far; nnnoiseless only ever needs one.
    fn get(n: usize) -> Arc<Self> {
        static PLANS: Mutex<Vec<Arc<Plan>>> = Mutex::new(Vec::new());
        let mut plans = PLANS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(plan) = plans.iter().find(|p| p.n == n) {
            return Arc::clone(plan);
        }
        let plan = Arc::new(Plan::new(n));
        plans.push(Arc::clone(&plan));
        plan
    }

    /// Forward transform of the points `input[0], input[step], …`.
    fn run(&self, input: &[Complex32], step: usize, out: &mut [Complex32], radices: &[usize]) {
        let Some((&p, inner)) = radices.split_first() else {
            out[0] = input[0];
            return;
        };
        let m = out.len() / p;
        for (j, part) in out.chunks_exact_mut(m).enumerate() {
            self.run(&input[j * step..], step * p, part, inner);
        }
        // Roots of this level: e^(-2πi k / (p * m)) is `roots[k * 2 * step]`.
        for k in 0..m {
            let mut t = [Complex32::default(); 5];
            t[0] = out[k];
            for j in 1..p {
                t[j] = out[k + j * m] * self.roots[j * k * 2 * step];
            }
            let t = butterfly(p, &t);
            for j in 0..p {
                out[k + j * m] = t[j];
            }
        }
    }
}

/// Multiplies by `-i`.
fn turn(z: Complex32) -> Complex32 {
    Complex32::new(z.im, -z.re)
}

#[inline(always)]
fn butterfly(p: usize, t: &[Complex32; 5]) -> [Complex32; 5] {
    let mut o = [Complex32::default(); 5];
    match p {
        2 => {
            o[0] = t[0] + t[1];
            o[1] = t[0] - t[1];
        }
        3 => {
            let sum = t[1] + t[2];
            let side = turn(t[1] - t[2]) * (TAU / 3.0).sin();
            let mid = t[0] - sum * 0.5;
            o[0] = t[0] + sum;
            o[1] = mid + side;
            o[2] = mid - side;
        }
        4 => {
            let (a, b) = (t[0] + t[2], t[0] - t[2]);
            let (c, d) = (t[1] + t[3], turn(t[1] - t[3]));
            o[0] = a + c;
            o[1] = b + d;
            o[2] = a - c;
            o[3] = b - d;
        }
        _ => {
            let (c1, c2) = ((TAU / 5.0).cos(), (2.0 * TAU / 5.0).cos());
            let (s1, s2) = ((TAU / 5.0).sin(), (2.0 * TAU / 5.0).sin());
            let (a, b) = (t[1] + t[4], t[2] + t[3]);
            let (d, e) = (turn(t[1] - t[4]), turn(t[2] - t[3]));
            o[0] = t[0] + a + b;
            let (m1, n1) = (t[0] + a * c1 + b * c2, d * s1 + e * s2);
            let (m2, n2) = (t[0] + a * c2 + b * c1, d * s2 - e * s1);
            o[1] = m1 + n1;
            o[4] = m1 - n1;
            o[2] = m2 + n2;
            o[3] = m2 - n2;
        }
    }
    o
}

thread_local! {
    /// Work space of the transforms of this thread.
    static SCRATCH: std::cell::RefCell<[Vec<Complex32>; 2]> = const {
        std::cell::RefCell::new([Vec::new(), Vec::new()])
    };
}

fn with_scratch<R>(n: usize, f: impl FnOnce(&mut [Complex32], &mut [Complex32]) -> R) -> R {
    SCRATCH.with_borrow_mut(|[a, b]| {
        a.resize(n, Complex32::default());
        b.resize(n, Complex32::default());
        f(&mut a[..n], &mut b[..n])
    })
}

pub mod dyn_size {
    pub mod realfft {
        pub use crate::{DynRealDft, DynRealFft, DynRealIfft};
    }
}

/// Bins `0..=len / 2` of a real signal of `len` samples.
#[derive(Debug, Clone)]
pub struct DynRealDft<T> {
    original_length: usize,
    inner: Box<[num_complex::Complex<T>]>,
}

impl DynRealDft<f32> {
    pub fn new(zeroth_bin: f32, frequency_bins: &[Complex32], original_length: usize) -> Self {
        assert_eq!(original_length / 2, frequency_bins.len());
        let inner = [&[Complex32::new(zeroth_bin, 0.0)], frequency_bins].concat();
        Self {
            original_length,
            inner: inner.into_boxed_slice(),
        }
    }

    /// The constant offset of the signal: the zeroth bin.
    pub fn get_offset(&self) -> &f32 {
        &self.inner[0].re
    }

    pub fn get_offset_mut(&mut self) -> &mut f32 {
        &mut self.inner[0].re
    }

    /// The same bins as easyfft 0.4.2, odd upper bound included, so that the
    /// noise suppression gives the same output.
    pub fn get_frequency_bins(&self) -> &[Complex32] {
        &self.inner[1..(self.original_length - 1) / 2]
    }

    pub fn get_frequency_bins_mut(&mut self) -> &mut [Complex32] {
        &mut self.inner[1..(self.original_length - 1) / 2]
    }
}

impl<T> Deref for DynRealDft<T> {
    type Target = [num_complex::Complex<T>];

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl MulAssign<f32> for DynRealDft<f32> {
    fn mul_assign(&mut self, rhs: f32) {
        for bin in &mut *self.inner {
            *bin *= rhs;
        }
    }
}

impl MulAssign<&[f32]> for DynRealDft<f32> {
    fn mul_assign(&mut self, rhs: &[f32]) {
        assert_eq!(self.len(), rhs.len());
        for (bin, gain) in self.inner.iter_mut().zip(rhs) {
            *bin *= *gain;
        }
    }
}

pub trait DynRealFft<T> {
    fn real_fft_using(&self, output: &mut DynRealDft<T>);
}

pub trait DynRealIfft<T> {
    fn real_ifft_using(&self, output: &mut [T]);
}

impl DynRealFft<f32> for [f32] {
    fn real_fft_using(&self, output: &mut DynRealDft<f32>) {
        assert_eq!(self.len(), output.original_length);
        assert!(self.len().is_multiple_of(2), "easyfft: odd length");
        let n = self.len() / 2;
        let plan = Plan::get(n);
        with_scratch(n, |packed, z| {
            // Even samples as real parts, odd ones as imaginary parts.
            for (p, s) in packed.iter_mut().zip(self.chunks_exact(2)) {
                *p = Complex32::new(s[0], s[1]);
            }
            plan.run(packed, 1, z, &plan.radices);
            for (k, bin) in output.inner.iter_mut().enumerate() {
                let (a, b) = (z[k % n], z[(n - k) % n].conj());
                let root = if k == n { Complex32::new(-1.0, 0.0) } else { plan.roots[k] };
                *bin = ((a + b) + turn(a - b) * root) * 0.5;
            }
        });
        // Real by definition.
        output.inner[0].im = 0.0;
        output.inner[n].im = 0.0;
    }
}

impl DynRealIfft<f32> for DynRealDft<f32> {
    fn real_ifft_using(&self, output: &mut [f32]) {
        assert_eq!(output.len(), self.original_length);
        assert!(output.len().is_multiple_of(2), "easyfft: odd length");
        let n = output.len() / 2;
        let plan = Plan::get(n);
        with_scratch(n, |packed, z| {
            let bin = |k: usize| {
                let z = self.inner[k];
                // Like realfft: the ends have no imaginary part.
                if k == 0 || k == n { Complex32::new(z.re, 0.0) } else { z }
            };
            for (k, p) in packed.iter_mut().enumerate() {
                let (a, b) = (bin(k), bin(n - k).conj());
                // i * e^(+2πi k / 2n) * (a - b)
                let odd = -turn((a - b) * plan.roots[k].conj());
                // Conjugated in and out: the forward transform inverts.
                *p = (a + b + odd).conj();
            }
            plan.run(packed, 1, z, &plan.radices);
            for (s, z) in output.chunks_exact_mut(2).zip(z) {
                s[0] = z.re;
                s[1] = -z.im;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(len: usize) -> Vec<f32> {
        let mut x = 0x2545_F491u32;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x as f32 / u32::MAX as f32 - 0.5) * 2.0
            })
            .collect()
    }

    fn empty(len: usize) -> DynRealDft<f32> {
        DynRealDft::new(0.0, &vec![Complex32::default(); len / 2], len)
    }

    #[test]
    fn matches_the_direct_transform() {
        for len in [2, 4, 6, 10, 16, 60, 480, 960] {
            let s = signal(len);
            let mut dft = empty(len);
            s[..].real_fft_using(&mut dft);
            for (k, bin) in dft.iter().enumerate() {
                let (mut re, mut im) = (0f64, 0f64);
                for (i, v) in s.iter().enumerate() {
                    let a = std::f64::consts::TAU * ((k * i) % len) as f64 / len as f64;
                    re += f64::from(*v) * a.cos();
                    im -= f64::from(*v) * a.sin();
                }
                let error = (f64::from(bin.re) - re).hypot(f64::from(bin.im) - im);
                assert!(error < 1e-3, "{len} bin {k}: {error}");
            }
        }
    }

    #[test]
    fn the_inverse_gives_the_signal_back_scaled() {
        for len in [4, 60, 960] {
            let s = signal(len);
            let mut dft = empty(len);
            s[..].real_fft_using(&mut dft);
            let mut back = vec![0f32; len];
            dft.real_ifft_using(&mut back);
            for (a, b) in s.iter().zip(&back) {
                assert!((a - b / len as f32).abs() < 1e-5, "{len}: {a} {b}");
            }
        }
    }

    #[test]
    #[should_panic = "not supported"]
    fn other_lengths_are_refused() {
        let mut dft = empty(14);
        signal(14)[..].real_fft_using(&mut dft);
    }
}
