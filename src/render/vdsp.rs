//! The vDSP calls BedRegression makes, with vDSP's exact semantics.
//!
//! On macOS these are Accelerate itself, called in the same order with the same arguments as
//! AetherEngine's Swift, which is what makes the output bit-identical to it. Elsewhere (and on macOS
//! with the `portable-dsp` feature) they are plain Rust implementations of the same definitions:
//! the same mathematics, but not the same rounding as Accelerate's vectorised kernels, so that
//! output is close to, not identical with, Aether's (see README, "Validation").
#![allow(non_snake_case, clippy::too_many_arguments)]

pub type Len = usize;
pub type Stride = isize;

#[repr(C)] #[derive(Clone, Copy)] pub struct SplitF { pub realp: *mut f32, pub imagp: *mut f32 }
#[repr(C)] #[derive(Clone, Copy)] pub struct SplitD { pub realp: *mut f64, pub imagp: *mut f64 }

pub const FORWARD: i64 = 1;
pub const INVERSE: i64 = -1;

#[cfg(all(target_os = "macos", not(feature = "portable-dsp")))]
mod imp {
    use super::*;
    use std::ffi::c_void;
    pub type Setup = *mut c_void;
    #[link(name = "Accelerate", kind = "framework")]
    unsafe extern "C" {
        pub fn vDSP_DFT_zrop_CreateSetup(previous: Setup, length: Len, direction: i64) -> Setup;
        pub fn vDSP_DFT_DestroySetup(setup: Setup);
        pub fn vDSP_DFT_Execute(setup: Setup, ir: *const f32, ii: *const f32, or: *mut f32, oi: *mut f32);
        pub fn vDSP_vmul(a: *const f32, ia: Stride, b: *const f32, ib: Stride, c: *mut f32, ic: Stride, n: Len);
        pub fn vDSP_vadd(a: *const f32, ia: Stride, b: *const f32, ib: Stride, c: *mut f32, ic: Stride, n: Len);
        pub fn vDSP_vsmul(a: *const f32, ia: Stride, b: *const f32, c: *mut f32, ic: Stride, n: Len);
        pub fn vDSP_vclr(c: *mut f32, ic: Stride, n: Len);
        pub fn vDSP_vfill(a: *const f32, c: *mut f32, ic: Stride, n: Len);
        pub fn vDSP_ctoz(c: *const f32, ic: Stride, z: *const SplitF, iz: Stride, n: Len);
        pub fn vDSP_ztoc(z: *const SplitF, iz: Stride, c: *mut f32, ic: Stride, n: Len);
        pub fn vDSP_vspdp(a: *const f32, ia: Stride, c: *mut f64, ic: Stride, n: Len);
        pub fn vDSP_vdpsp(a: *const f64, ia: Stride, c: *mut f32, ic: Stride, n: Len);
        pub fn vDSP_vindexD(a: *const f64, b: *const f64, ib: Stride, c: *mut f64, ic: Stride, n: Len);
        pub fn vDSP_vsmulD(a: *const f64, ia: Stride, b: *const f64, c: *mut f64, ic: Stride, n: Len);
        pub fn vDSP_vsmaD(a: *const f64, ia: Stride, b: *const f64, c: *const f64, ic: Stride, d: *mut f64, id: Stride, n: Len);
        pub fn vDSP_vaddD(a: *const f64, ia: Stride, b: *const f64, ib: Stride, c: *mut f64, ic: Stride, n: Len);
        pub fn vDSP_dotprD(a: *const f64, ia: Stride, b: *const f64, ib: Stride, c: *mut f64, n: Len);
        pub fn vDSP_mmulD(a: *const f64, ia: Stride, b: *const f64, ib: Stride, c: *mut f64, ic: Stride, m: Len, n: Len, p: Len);
        pub fn vDSP_zmmulD(a: *const SplitD, ia: Stride, b: *const SplitD, ib: Stride, c: *const SplitD, ic: Stride, m: Len, n: Len, p: Len);
        pub fn vDSP_vlint(a: *const f32, b: *const f32, ib: Stride, c: *mut f32, ic: Stride, n: Len, m: Len);
        pub fn vDSP_zvma(a: *const SplitF, ia: Stride, b: *const SplitF, ib: Stride, c: *const SplitF, ic: Stride, d: *const SplitF, id: Stride, n: Len);
    }
    pub const BACKEND: &str = "accelerate";
}

#[cfg(not(all(target_os = "macos", not(feature = "portable-dsp"))))]
mod imp {
    //! Reference implementations of the vDSP definitions (Apple's documentation of each function).
    use super::*;
    use realfft::{RealFftPlanner, RealToComplex, ComplexToReal, num_complex::Complex};
    use std::sync::Arc;
    pub const BACKEND: &str = "portable";

    pub struct SetupImpl { n: usize, fwd: Arc<dyn RealToComplex<f32>>, inv: Arc<dyn ComplexToReal<f32>>, direction: i64 }
    pub type Setup = *mut SetupImpl;

    pub unsafe fn vDSP_DFT_zrop_CreateSetup(_previous: Setup, length: Len, direction: i64) -> Setup {
        let mut planner = RealFftPlanner::<f32>::new();
        Box::into_raw(Box::new(SetupImpl { n: length, fwd: planner.plan_fft_forward(length), inv: planner.plan_fft_inverse(length), direction }))
    }
    pub unsafe fn vDSP_DFT_DestroySetup(setup: Setup) { unsafe { drop(Box::from_raw(setup)); } }
    /// Packed real DFT on even/odd split input. Forward: 2·X[k], X[N/2] in Oi[0]. Inverse: the
    /// unnormalised real inverse of the packed spectrum (DC in Ir[0], Nyquist in Ii[0]).
    pub unsafe fn vDSP_DFT_Execute(setup: Setup, ir: *const f32, ii: *const f32, or: *mut f32, oi: *mut f32) {
        unsafe {
            let s = &*setup;
            let n = s.n; let h = n / 2;
            let ir = std::slice::from_raw_parts(ir, h); let ii = std::slice::from_raw_parts(ii, h);
            let or = std::slice::from_raw_parts_mut(or, h); let oi = std::slice::from_raw_parts_mut(oi, h);
            if s.direction == FORWARD {
                let mut x = vec![0f32; n];
                for k in 0..h { x[2 * k] = ir[k]; x[2 * k + 1] = ii[k]; }
                let mut spec = vec![Complex::new(0f32, 0f32); h + 1];
                s.fwd.process(&mut x, &mut spec).unwrap();
                or[0] = 2.0 * spec[0].re; oi[0] = 2.0 * spec[h].re;
                for k in 1..h { or[k] = 2.0 * spec[k].re; oi[k] = 2.0 * spec[k].im; }
            } else {
                let mut spec = vec![Complex::new(0f32, 0f32); h + 1];
                spec[0] = Complex::new(ir[0], 0.0); spec[h] = Complex::new(ii[0], 0.0);
                for k in 1..h { spec[k] = Complex::new(ir[k], ii[k]); }
                let mut x = vec![0f32; n];
                s.inv.process(&mut spec, &mut x).unwrap();
                for k in 0..h { or[k] = x[2 * k]; oi[k] = x[2 * k + 1]; }
            }
        }
    }
    macro_rules! at { ($p:expr, $i:expr, $s:expr) => { *$p.offset(($i as isize) * $s) } }
    pub unsafe fn vDSP_vmul(a: *const f32, ia: Stride, b: *const f32, ib: Stride, c: *mut f32, ic: Stride, n: Len) { unsafe { for i in 0..n { at!(c, i, ic) = at!(a, i, ia) * at!(b, i, ib); } } }
    pub unsafe fn vDSP_vadd(a: *const f32, ia: Stride, b: *const f32, ib: Stride, c: *mut f32, ic: Stride, n: Len) { unsafe { for i in 0..n { at!(c, i, ic) = at!(a, i, ia) + at!(b, i, ib); } } }
    pub unsafe fn vDSP_vsmul(a: *const f32, ia: Stride, b: *const f32, c: *mut f32, ic: Stride, n: Len) { unsafe { let s = *b; for i in 0..n { at!(c, i, ic) = at!(a, i, ia) * s; } } }
    pub unsafe fn vDSP_vclr(c: *mut f32, ic: Stride, n: Len) { unsafe { for i in 0..n { at!(c, i, ic) = 0.0; } } }
    pub unsafe fn vDSP_vfill(a: *const f32, c: *mut f32, ic: Stride, n: Len) { unsafe { let s = *a; for i in 0..n { at!(c, i, ic) = s; } } }
    pub unsafe fn vDSP_ctoz(c: *const f32, ic: Stride, z: *const SplitF, iz: Stride, n: Len) { unsafe { let z = *z; for i in 0..n { at!(z.realp, i, iz) = *c.offset(i as isize * ic); at!(z.imagp, i, iz) = *c.offset(i as isize * ic + 1); } } }
    pub unsafe fn vDSP_ztoc(z: *const SplitF, iz: Stride, c: *mut f32, ic: Stride, n: Len) { unsafe { let z = *z; for i in 0..n { *c.offset(i as isize * ic) = at!(z.realp, i, iz); *c.offset(i as isize * ic + 1) = at!(z.imagp, i, iz); } } }
    pub unsafe fn vDSP_vspdp(a: *const f32, ia: Stride, c: *mut f64, ic: Stride, n: Len) { unsafe { for i in 0..n { at!(c, i, ic) = at!(a, i, ia) as f64; } } }
    pub unsafe fn vDSP_vdpsp(a: *const f64, ia: Stride, c: *mut f32, ic: Stride, n: Len) { unsafe { for i in 0..n { at!(c, i, ic) = at!(a, i, ia) as f32; } } }
    pub unsafe fn vDSP_vindexD(a: *const f64, b: *const f64, ib: Stride, c: *mut f64, ic: Stride, n: Len) { unsafe { for i in 0..n { at!(c, i, ic) = *a.add(at!(b, i, ib) as usize); } } }
    pub unsafe fn vDSP_vsmulD(a: *const f64, ia: Stride, b: *const f64, c: *mut f64, ic: Stride, n: Len) { unsafe { let s = *b; for i in 0..n { at!(c, i, ic) = at!(a, i, ia) * s; } } }
    pub unsafe fn vDSP_vsmaD(a: *const f64, ia: Stride, b: *const f64, c: *const f64, ic: Stride, d: *mut f64, id: Stride, n: Len) { unsafe { let s = *b; for i in 0..n { at!(d, i, id) = at!(a, i, ia) * s + at!(c, i, ic); } } }
    pub unsafe fn vDSP_vaddD(a: *const f64, ia: Stride, b: *const f64, ib: Stride, c: *mut f64, ic: Stride, n: Len) { unsafe { for i in 0..n { at!(c, i, ic) = at!(a, i, ia) + at!(b, i, ib); } } }
    pub unsafe fn vDSP_dotprD(a: *const f64, ia: Stride, b: *const f64, ib: Stride, c: *mut f64, n: Len) { unsafe { let mut s = 0.0; for i in 0..n { s += at!(a, i, ia) * at!(b, i, ib); } *c = s; } }
    pub unsafe fn vDSP_mmulD(a: *const f64, ia: Stride, b: *const f64, ib: Stride, c: *mut f64, ic: Stride, m: Len, n: Len, p: Len) {
        unsafe { for i in 0..m { for j in 0..n { let mut s = 0.0; for k in 0..p { s += at!(a, i * p + k, ia) * at!(b, k * n + j, ib); } at!(c, i * n + j, ic) = s; } } }
    }
    pub unsafe fn vDSP_zmmulD(a: *const SplitD, ia: Stride, b: *const SplitD, ib: Stride, c: *const SplitD, ic: Stride, m: Len, n: Len, p: Len) {
        unsafe {
            let (a, b, c) = (*a, *b, *c);
            for i in 0..m { for j in 0..n {
                let (mut sr, mut si) = (0.0, 0.0);
                for k in 0..p {
                    let (ar, ai) = (at!(a.realp, i * p + k, ia), at!(a.imagp, i * p + k, ia));
                    let (br, bi) = (at!(b.realp, k * n + j, ib), at!(b.imagp, k * n + j, ib));
                    sr += ar * br - ai * bi; si += ar * bi + ai * br;
                }
                at!(c.realp, i * n + j, ic) = sr; at!(c.imagp, i * n + j, ic) = si;
            } }
        }
    }
    pub unsafe fn vDSP_vlint(a: *const f32, b: *const f32, ib: Stride, c: *mut f32, ic: Stride, n: Len, _m: Len) {
        unsafe { for i in 0..n { let x = at!(b, i, ib); let k = x.trunc(); let f = x - k; let k = k as usize;
            let a0 = *a.add(k); let a1 = *a.add(k + 1); at!(c, i, ic) = a0 + f * (a1 - a0); } }
    }
    pub unsafe fn vDSP_zvma(a: *const SplitF, ia: Stride, b: *const SplitF, ib: Stride, c: *const SplitF, ic: Stride, d: *const SplitF, id: Stride, n: Len) {
        unsafe { let (a, b, c, d) = (*a, *b, *c, *d);
            for i in 0..n {
                let (ar, ai) = (at!(a.realp, i, ia), at!(a.imagp, i, ia));
                let (br, bi) = (at!(b.realp, i, ib), at!(b.imagp, i, ib));
                let (cr, ci) = (at!(c.realp, i, ic), at!(c.imagp, i, ic));
                at!(d.realp, i, id) = cr + (ar * br - ai * bi); at!(d.imagp, i, id) = ci + (ar * bi + ai * br);
            } }
    }
}

pub use imp::*;
