//! Port of AetherEngine's `BedRegression` (Audio/Spatial/BedRegression.swift).
//!
//! Every output is a per-band linear combination of the stream's own channel bed: `W = R · A`
//! (TrueHD), or `W = D + (R − D · F) · A` when the elements are folded into the bed at known gains
//! (DTS:X). `A` is the least-squares regression of the elements on the bed, `R` the elements'
//! gains into the layout. The element signals never reach an output.
//!
//! The arithmetic follows the Swift call for call (same vDSP functions, same order, same
//! Float/Double split), see `vdsp`.

use super::layout::{BedFold, Layout, Role};
use super::panner::AllocentricPanner;
use super::placement::GainSnapshot;
use super::trace;
use super::vdsp::{self, SplitD, SplitF};

pub const FFT_SIZE: usize = 2048;
pub const HOP: usize = 512;
pub const LATENCY: usize = FFT_SIZE;
const BAND_COUNT: usize = 64;
const SMOOTHING: f64 = 0.5;
const REGULARIZATION: f64 = 1e-3;
const ENERGY_BOUNDS: (f64, f64) = (0.9, 1.6);
const FOLDED_ENERGY_BOUNDS: (f64, f64) = (0.5, 2.5);

struct Split<T> { re: Vec<T>, im: Vec<T> }
impl<T: Copy + Default> Split<T> {
    fn new(count: usize) -> Self { Split { re: vec![T::default(); count.max(1)], im: vec![T::default(); count.max(1)] } }
    fn clear(&mut self) { for v in self.re.iter_mut() { *v = T::default(); } for v in self.im.iter_mut() { *v = T::default(); } }
}
impl Split<f32> { fn at(&mut self, o: usize) -> SplitF { SplitF { realp: unsafe { self.re.as_mut_ptr().add(o) }, imagp: unsafe { self.im.as_mut_ptr().add(o) } } } }
impl Split<f64> { fn at(&mut self, o: usize) -> SplitD { SplitD { realp: unsafe { self.re.as_mut_ptr().add(o) }, imagp: unsafe { self.im.as_mut_ptr().add(o) } } } }

/// A float buffer whose data starts 32 bytes past a 64-byte boundary.
///
/// vDSP_DFT_Execute takes a different code path when both output planes are 64-byte aligned, and
/// that path rounds differently (measured on macOS 27, M-series: two result classes, decided by the
/// output pointers alone). AetherEngine's planes are Swift Arrays, whose elements sit 32 bytes into
/// their heap block, so with a 64-byte-aligned block they never take the aligned path. Pinning the
/// phase here makes the result independent of where the allocator puts the buffer, and equal to
/// Aether's.
struct Phased { buf: Vec<f32>, start: usize, len: usize }
impl Phased {
    fn new(len: usize) -> Self {
        let buf = vec![0f32; len + 32];
        let addr = buf.as_ptr() as usize;
        let start = ((32 + 64 - addr % 64) % 64) / 4;
        Phased { buf, start, len }
    }
    fn as_ptr(&self) -> *const f32 { self.buf[self.start..].as_ptr() }
    fn as_mut_ptr(&mut self) -> *mut f32 { self.buf[self.start..].as_mut_ptr() }
}
impl std::ops::Index<usize> for Phased { type Output = f32; fn index(&self, i: usize) -> &f32 { &self.buf[self.start + i] } }
impl std::ops::Deref for Phased { type Target = [f32]; fn deref(&self) -> &[f32] { &self.buf[self.start..self.start + self.len] } }

#[allow(dead_code)]
pub struct BedRegression {
    pub layout: Layout,
    pub bed_roles: Vec<Role>,
    pub folds: Vec<BedFold>,
    n: usize, h: usize, bins: usize,
    outputs: usize, lfe_output: usize,
    bed_inputs: Vec<usize>, bed_lfe: Option<usize>,
    fallback: Vec<f32>, fold_gains: Vec<f32>,
    bounds: (f64, f64), bands: usize, scale: f32,
    element_count: usize,
    element_history: Vec<f32>, bed_history: Vec<f32>,
    element_hop: Vec<f32>, bed_hop: Vec<f32>,
    filled: usize, accumulators: Vec<f32>, ready: Vec<f32>,
    consumed: i64, written: i64,
    snapshot: GainSnapshot, has_snapshot: bool,
    gain_ring: [Vec<f32>; 3], gain_ring_newest: usize, gain_ring_count: usize,
    stat: Split<f64>,
    window: Vec<f32>, forward: vdsp::Setup, inverse: vdsp::Setup,
    frame_buf: Vec<f32>, even_buf: Vec<f32>, odd_buf: Vec<f32>, spec_re: Phased, spec_im: Phased,
    spectra: Split<f32>, lfe_re: Vec<f32>, lfe_im: Vec<f32>, active: Vec<bool>,
    spectra_d: Split<f64>, banded: Split<f64>, bed_conj: Split<f64>,
    banded_index: Vec<f64>, bed_conj_index: Vec<f64>,
    product: Split<f64>, band_edges: Vec<usize>, band_position: Vec<f32>,
    weights: Split<f32>, interpolated: Split<f32>,
    element_gains: Vec<f64>, bed_fallback: Vec<f64>,
    cholesky: Split<f64>, inverse_l: Split<f64>, inverse_lh: Split<f64>, inverse_m: Split<f64>,
    regression: Split<f64>, mix: Split<f64>, mix_cov: Split<f64>,
    out_re: Vec<f32>, out_im: Vec<f32>, time_buf: Vec<f32>,
    hops: u64,
}

unsafe impl Send for BedRegression {}

impl Drop for BedRegression {
    fn drop(&mut self) { unsafe { vdsp::vDSP_DFT_DestroySetup(self.forward); vdsp::vDSP_DFT_DestroySetup(self.inverse); } }
}

impl BedRegression {
    pub fn new(layout: Layout, bed_roles: Vec<Role>, folds: Vec<BedFold>) -> Self {
        let n = FFT_SIZE; let h = HOP; let bins = FFT_SIZE / 2 + 1;
        let outputs = layout.channel_count();
        let lfe_output = layout.lfe_index();
        let bed_lfe = bed_roles.iter().position(|r| *r == Role::Lfe);
        let bed_inputs: Vec<usize> = (0..bed_roles.len()).filter(|&i| bed_roles[i] != Role::Lfe).collect();
        let nb = bed_inputs.len();

        let panner = AllocentricPanner::new(layout);
        let mut fallback = vec![0f32; outputs * nb];
        let mut row: Vec<f32> = Vec::new();
        for (j, &plane) in bed_inputs.iter().enumerate() {
            let position = match bed_roles[plane] {
                Role::Bed(speaker) => {
                    if let Some(direct) = layout.speakers().iter().position(|s| *s == speaker) {
                        fallback[direct * nb + j] = 1.0;
                        continue;
                    }
                    speaker.position()
                }
                Role::Fixed(p) => p,
                _ => [0.5, 0.5, 0.0],
            };
            panner.point_gains(position, &mut row);
            for c in 0..outputs { fallback[c * nb + j] = row[c]; }
        }
        let bounds = if folds.is_empty() { ENERGY_BOUNDS } else { FOLDED_ENERGY_BOUNDS };
        let elements = folds.iter().map(|f| f.element as i64).max().unwrap_or(-1) + 1;
        let mut fold_gains = vec![0f32; elements as usize * outputs];
        for fold in &folds {
            let Some(j) = bed_inputs.iter().position(|&p| p == fold.plane) else { continue };
            for c in 0..outputs { fold_gains[fold.element * outputs + c] -= fold.gain * fallback[c * nb + j]; }
        }

        let mut edges = vec![0usize];
        for i in 0..BAND_COUNT {
            let e = (2.0 * (bins as f64 / 2.0).powf(i as f64 / (BAND_COUNT - 1) as f64)).round() as usize;
            if e > *edges.last().unwrap() { edges.push(e.min(bins)); }
        }
        if *edges.last().unwrap() < bins { edges.push(bins); }
        let bands = edges.len() - 1;
        let mut centers = vec![0f32; bands];
        for b in 0..bands { centers[b] = (edges[b] + edges[b + 1] - 1) as f32 / 2.0; }
        let mut position = vec![0f32; bins];
        let mut lower = 0usize;
        for k in 0..bins {
            let fk = k as f32;
            while lower + 1 < bands && centers[lower + 1] <= fk { lower += 1; }
            let upper = (lower + 1).min(bands - 1);
            let mut t: f32 = 0.0;
            if upper != lower && fk > centers[lower] {
                let v = (fk - centers[lower]) / (centers[upper] - centers[lower]);
                t = if v < 1.0 { v } else { 1.0 }; // Swift min(1, v): v < 1 ? v : 1
            }
            position[k] = lower as f32 + t;
        }

        let size = FFT_SIZE;
        let window: Vec<f32> = (0..size).map(|i| (0.5f32 - 0.5f32 * (2.0f32 * super::layout::SWIFT_FLOAT_PI * i as f32 / size as f32).cos()).sqrt()).collect();
        let scale = 1.0f32 / (2.0 * size as f32 * 2.0);
        let forward = unsafe { vdsp::vDSP_DFT_zrop_CreateSetup(std::ptr::null_mut(), size, vdsp::FORWARD) };
        let inverse = unsafe { vdsp::vDSP_DFT_zrop_CreateSetup(forward, size, vdsp::INVERSE) };

        let mut conj_index = vec![0f64; bins * nb];
        for k in 0..bins { for j in 0..nb { conj_index[k * nb + j] = (j * bins + k) as f64; } }
        let mut bed_fallback = vec![0f64; outputs * nb];
        for o in 0..outputs { if o == lfe_output { continue; } for j in 0..nb { bed_fallback[o * nb + j] = fallback[o * nb + j] as f64; } }

        let mut r = BedRegression {
            layout, bed_roles: bed_roles.clone(), folds, n, h, bins, outputs, lfe_output,
            bed_inputs, bed_lfe, fallback, fold_gains, bounds, bands, scale,
            element_count: 0, element_history: Vec::new(), bed_history: vec![0.0; bed_roles.len() * n],
            element_hop: Vec::new(), bed_hop: vec![0.0; bed_roles.len() * h],
            filled: 0, accumulators: vec![0.0; outputs * n], ready: vec![0.0; outputs * h],
            consumed: 0, written: 0, snapshot: GainSnapshot::default(), has_snapshot: false,
            gain_ring: [Vec::new(), Vec::new(), Vec::new()], gain_ring_newest: 0, gain_ring_count: 0,
            stat: Split::new(bands * nb * nb),
            window, forward, inverse,
            frame_buf: vec![0.0; n], even_buf: vec![0.0; n / 2], odd_buf: vec![0.0; n / 2], spec_re: Phased::new(n / 2), spec_im: Phased::new(n / 2),
            spectra: Split::new(nb * bins), lfe_re: vec![0.0; bins], lfe_im: vec![0.0; bins], active: Vec::new(),
            spectra_d: Split::new(nb * bins), banded: Split::new(nb * bins), bed_conj: Split::new(bins * nb),
            banded_index: Vec::new(), bed_conj_index: conj_index,
            product: Split::new(bands * nb * nb), band_edges: edges, band_position: position,
            weights: Split::new(outputs * nb * (bands + 1)), interpolated: Split::new(bins),
            element_gains: Vec::new(), bed_fallback,
            cholesky: Split::new(nb * nb), inverse_l: Split::new(nb * nb), inverse_lh: Split::new(nb * nb), inverse_m: Split::new(nb * nb),
            regression: Split::new(0), mix: Split::new(outputs * nb), mix_cov: Split::new(outputs * nb),
            out_re: vec![0.0; outputs * bins], out_im: vec![0.0; outputs * bins], time_buf: vec![0.0; n],
            hops: 0,
        };
        r.rebuild_banded_index();
        r
    }

    pub fn backlog(&self) -> usize { (self.consumed - self.written) as usize }

    pub fn reset(&mut self) {
        for v in self.element_history.iter_mut() { *v = 0.0; }
        for v in self.bed_history.iter_mut() { *v = 0.0; }
        for v in self.accumulators.iter_mut() { *v = 0.0; }
        for v in self.ready.iter_mut() { *v = 0.0; }
        self.stat.clear();
        self.gain_ring_count = 0;
        self.has_snapshot = false;
        self.filled = 0;
        self.consumed = 0;
        self.written = 0;
    }

    pub fn set_gains(&mut self, source: &GainSnapshot) {
        self.snapshot = source.clone();
        self.has_snapshot = true;
    }

    /// Takes `frame_count` frames (None: silence) and writes completed frames into `output`
    /// (one plane per layout channel) from `out_offset`. Returns how many.
    pub fn process(&mut self, elements: Option<&[Vec<f32>]>, bed: Option<&[Vec<f32>]>, frame_count: usize,
                   output: &mut [Vec<f32>], out_offset: usize) -> usize {
        let count = elements.map(|e| e.len()).unwrap_or(self.element_count);
        if count != self.element_count { self.resize_elements(count); }
        let h = self.h;
        let mut taken = 0usize;
        let mut out = 0usize;
        while taken < frame_count {
            let take = (h - self.filled).min(frame_count - taken);
            for c in 0..self.element_count {
                let dst = c * h + self.filled;
                match elements {
                    Some(e) => self.element_hop[dst..dst + take].copy_from_slice(&e[c][taken..taken + take]),
                    None => self.element_hop[dst..dst + take].fill(0.0),
                }
            }
            for c in 0..self.bed_roles.len() {
                let dst = c * h + self.filled;
                match bed {
                    Some(b) if c < b.len() => self.bed_hop[dst..dst + take].copy_from_slice(&b[c][taken..taken + take]),
                    _ => self.bed_hop[dst..dst + take].fill(0.0),
                }
            }
            let skip = 0i64.max((take as i64).min(LATENCY as i64 - self.consumed)) as usize;
            if take > skip {
                for c in 0..self.outputs {
                    let src = c * h + self.filled + skip;
                    output[c][out_offset + out..out_offset + out + take - skip].copy_from_slice(&self.ready[src..src + take - skip]);
                }
                out += take - skip;
            }
            self.consumed += take as i64;
            self.filled += take;
            taken += take;
            if self.filled == h {
                self.filled = 0;
                self.process_hop();
            }
        }
        self.written += out as i64;
        out
    }

    /// The frames still inside, run out with silence, then a reset.
    pub fn drain(&mut self, output: &mut [Vec<f32>], out_offset: usize) -> usize {
        let pending = self.backlog();
        if pending == 0 { self.reset(); return 0; }
        let mut out = 0usize;
        let mut remaining = LATENCY as i64;
        let mut cursor = out_offset;
        while remaining > 0 && out < pending {
            let step = (remaining as usize).min(self.h);
            let got = self.process(None, None, step, output, cursor);
            let keep = got.min(pending - out);
            out += keep;
            cursor += keep;
            remaining -= step as i64;
        }
        self.reset();
        out
    }

    fn resize_elements(&mut self, count: usize) {
        let nb = self.bed_inputs.len();
        let old_rows = nb + self.element_count;
        let rows = nb + count;
        let (n, h, outputs, bins, bands) = (self.n, self.h, self.outputs, self.bins, self.bands);
        self.element_count = count;
        self.element_history = vec![0.0; count * n];
        self.element_hop = vec![0.0; count * h];
        self.active = vec![false; count];
        for r in self.gain_ring.iter_mut() { *r = vec![0.0; count * outputs]; }
        self.gain_ring_count = 0;
        let mut resized = Split::<f64>::new(bands * rows * nb);
        for b in 0..bands {
            let (s, d) = (b * old_rows * nb, b * rows * nb);
            resized.re[d..d + nb * nb].copy_from_slice(&self.stat.re[s..s + nb * nb]);
            resized.im[d..d + nb * nb].copy_from_slice(&self.stat.im[s..s + nb * nb]);
        }
        self.stat = resized;
        self.spectra = Split::new(rows * bins);
        self.spectra_d = Split::new(rows * bins);
        self.banded = Split::new(rows * bins);
        self.product = Split::new(bands * rows * nb);
        self.regression = Split::new(count * nb);
        self.element_gains = vec![0.0; outputs * count];
        self.rebuild_banded_index();
    }

    fn rebuild_banded_index(&mut self) {
        let rows = self.bed_inputs.len() + self.element_count;
        let bins = self.bins;
        self.banded_index = vec![0.0; rows * bins];
        for b in 0..self.bands {
            let e0 = self.band_edges[b];
            let m = self.band_edges[b + 1] - e0;
            for r in 0..rows { for k in 0..m { self.banded_index[rows * e0 + r * m + k] = (r * bins + e0 + k) as f64; } }
        }
    }

    fn process_hop(&mut self) {
        let (n, h) = (self.n, self.h);
        shift_in(&mut self.element_history, &self.element_hop, self.element_count, n, h);
        shift_in(&mut self.bed_history, &self.bed_hop, self.bed_roles.len(), n, h);
        self.push_gains();
        self.transform_inputs();
        self.accumulate_statistics();
        let gains = if self.gain_ring_count > 0 { Some(self.gain_ring[(self.gain_ring_newest + 3 - (self.gain_ring_count - 1)) % 3].clone()) } else { None };
        self.solve_weights(gains.as_deref());
        self.apply_weights();
        self.synthesize();
        self.hops += 1;
    }

    fn push_gains(&mut self) {
        let (k_count, outputs) = (self.element_count, self.outputs);
        if !(self.has_snapshot && self.snapshot.positions.len() == k_count && self.snapshot.layout_gains.len() == k_count * outputs) { return; }
        self.gain_ring_newest = (self.gain_ring_newest + 1) % 3;
        self.gain_ring_count = (self.gain_ring_count + 1).min(3);
        let ring = &mut self.gain_ring[self.gain_ring_newest];
        for k in 0..k_count {
            let placed = self.snapshot.positions[k].is_some();
            for c in 0..outputs {
                ring[k * outputs + c] = if placed && c != self.lfe_output { self.snapshot.layout_gains[k * outputs + c] } else { 0.0 };
            }
        }
    }

    /// `spectrum(source, re, im)`.
    unsafe fn spectrum(&mut self, source: *const f32, re: *mut f32, im: *mut f32) {
        unsafe {
            let n = self.n;
            vdsp::vDSP_vmul(source, 1, self.window.as_ptr(), 1, self.frame_buf.as_mut_ptr(), 1, n);
            let split = SplitF { realp: self.even_buf.as_mut_ptr(), imagp: self.odd_buf.as_mut_ptr() };
            vdsp::vDSP_ctoz(self.frame_buf.as_ptr(), 2, &split, 1, n / 2);
            vdsp::vDSP_DFT_Execute(self.forward, self.even_buf.as_ptr(), self.odd_buf.as_ptr(), self.spec_re.as_mut_ptr(), self.spec_im.as_mut_ptr());
            let half = n / 2;
            std::ptr::copy_nonoverlapping(self.spec_re.as_ptr(), re, half);
            std::ptr::copy_nonoverlapping(self.spec_im.as_ptr(), im, half);
            *re.add(half) = self.spec_im[0];
            *im = 0.0;
            *im.add(half) = 0.0;
        }
    }

    fn transform_inputs(&mut self) {
        let (bins, nb, n, outputs) = (self.bins, self.bed_inputs.len(), self.n, self.outputs);
        unsafe {
            for j in 0..nb {
                let plane = self.bed_inputs[j];
                let src = self.bed_history.as_ptr().add(plane * n);
                let (re, im) = (self.spectra.re.as_mut_ptr().add(j * bins), self.spectra.im.as_mut_ptr().add(j * bins));
                self.spectrum(src, re, im);
            }
            if let Some(lfe) = self.bed_lfe {
                let src = self.bed_history.as_ptr().add(lfe * n);
                let (re, im) = (self.lfe_re.as_mut_ptr(), self.lfe_im.as_mut_ptr());
                self.spectrum(src, re, im);
            }
            let ring_index = if self.gain_ring_count > 0 { Some((self.gain_ring_newest + 3 - (self.gain_ring_count - 1)) % 3) } else { None };
            for k in 0..self.element_count {
                let mut placed = false;
                if let Some(ri) = ring_index {
                    for c in 0..outputs { if self.gain_ring[ri][k * outputs + c] != 0.0 { placed = true; break; } }
                }
                self.active[k] = placed;
                let row = (nb + k) * bins;
                if !placed {
                    vdsp::vDSP_vclr(self.spectra.re.as_mut_ptr().add(row), 1, bins);
                    vdsp::vDSP_vclr(self.spectra.im.as_mut_ptr().add(row), 1, bins);
                    continue;
                }
                let src = self.element_history.as_ptr().add(k * n);
                let (re, im) = (self.spectra.re.as_mut_ptr().add(row), self.spectra.im.as_mut_ptr().add(row));
                self.spectrum(src, re, im);
            }
        }
    }

    fn accumulate_statistics(&mut self) {
        let nb = self.bed_inputs.len();
        let rows = nb + self.element_count;
        let bins = self.bins;
        if nb == 0 { return; }
        let total = rows * bins;
        unsafe {
            vdsp::vDSP_vspdp(self.spectra.re.as_ptr(), 1, self.spectra_d.re.as_mut_ptr(), 1, total);
            vdsp::vDSP_vspdp(self.spectra.im.as_ptr(), 1, self.spectra_d.im.as_mut_ptr(), 1, total);
            vdsp::vDSP_vindexD(self.spectra_d.re.as_ptr(), self.banded_index.as_ptr(), 1, self.banded.re.as_mut_ptr(), 1, total);
            vdsp::vDSP_vindexD(self.spectra_d.im.as_ptr(), self.banded_index.as_ptr(), 1, self.banded.im.as_mut_ptr(), 1, total);
            let bed_count = bins * nb;
            let w: f64 = 1.0 - SMOOTHING;
            let minus_w = -w;
            vdsp::vDSP_vindexD(self.spectra_d.re.as_ptr(), self.bed_conj_index.as_ptr(), 1, self.bed_conj.re.as_mut_ptr(), 1, bed_count);
            vdsp::vDSP_vindexD(self.spectra_d.im.as_ptr(), self.bed_conj_index.as_ptr(), 1, self.bed_conj.im.as_mut_ptr(), 1, bed_count);
            vdsp::vDSP_vsmulD(self.bed_conj.re.as_ptr(), 1, &w, self.bed_conj.re.as_mut_ptr(), 1, bed_count);
            vdsp::vDSP_vsmulD(self.bed_conj.im.as_ptr(), 1, &minus_w, self.bed_conj.im.as_mut_ptr(), 1, bed_count);
            for b in 0..self.bands {
                let e0 = self.band_edges[b];
                let m = self.band_edges[b + 1] - e0;
                let a = self.banded.at(rows * e0);
                let c = self.bed_conj.at(e0 * nb);
                let p = self.product.at(b * rows * nb);
                vdsp::vDSP_zmmulD(&a, 1, &c, 1, &p, 1, rows, nb, m);
            }
            let smoothing = SMOOTHING;
            let count = self.bands * rows * nb;
            vdsp::vDSP_vsmaD(self.stat.re.as_ptr(), 1, &smoothing, self.product.re.as_ptr(), 1, self.stat.re.as_mut_ptr(), 1, count);
            vdsp::vDSP_vsmaD(self.stat.im.as_ptr(), 1, &smoothing, self.product.im.as_ptr(), 1, self.stat.im.as_mut_ptr(), 1, count);
        }
    }

    fn solve_weights(&mut self, gains: Option<&[f32]>) {
        let nb = self.bed_inputs.len();
        let kk = self.element_count;
        let o_count = self.outputs;
        let rows = nb + kk;
        let stride = self.bands + 1;
        self.weights.clear();
        if nb == 0 { return; }
        let hop = self.hops;
        let gains = match gains { Some(g) if self.active.contains(&true) => g, _ => {
            trace::log(|| format!("reg hop {hop} fallback"));
            for r in 0..(o_count * nb) {
                let value = self.fallback[r];
                unsafe { vdsp::vDSP_vfill(&value, self.weights.re.as_mut_ptr().add(r * stride), 1, stride); }
            }
            return;
        } };
        let folded = !self.fold_gains.is_empty();
        for o in 0..o_count {
            for e in 0..kk {
                let mut g = 0.0f64;
                if o != self.lfe_output && self.active[e] {
                    g = gains[e * o_count + o] as f64;
                    if folded && e * o_count + o < self.fold_gains.len() { g += self.fold_gains[e * o_count + o] as f64; }
                }
                self.element_gains[o * kk + e] = g;
            }
        }
        let mut decisions = String::new();
        for b in 0..self.bands {
            let base = b * rows * nb;
            let mut trace_v = 0.0f64;
            for i in 0..nb { trace_v += self.stat.re[base + i * nb + i]; }
            if !(trace_v > 1e-12) { decisions.push_str(&format!(" {b}:t")); continue; }
            let reg = REGULARIZATION * trace_v / nb as f64 + 1e-15;
            if !self.factor(base, reg, nb) { decisions.push_str(&format!(" {b}:f")); continue; }
            self.invert_lower(nb);
            unsafe {
                let zh = self.inverse_lh.at(0); let z = self.inverse_l.at(0); let m_inv = self.inverse_m.at(0);
                vdsp::vDSP_zmmulD(&zh, 1, &z, 1, &m_inv, 1, nb, nb, nb);
                let cross = self.stat.at(base + nb * nb); let a = self.regression.at(0);
                vdsp::vDSP_zmmulD(&cross, 1, &m_inv, 1, &a, 1, kk, nb, nb);
                vdsp::vDSP_mmulD(self.element_gains.as_ptr(), 1, self.regression.re.as_ptr(), 1, self.mix.re.as_mut_ptr(), 1, o_count, nb, kk);
                vdsp::vDSP_mmulD(self.element_gains.as_ptr(), 1, self.regression.im.as_ptr(), 1, self.mix.im.as_mut_ptr(), 1, o_count, nb, kk);
                if folded { vdsp::vDSP_vaddD(self.mix.re.as_ptr(), 1, self.bed_fallback.as_ptr(), 1, self.mix.re.as_mut_ptr(), 1, o_count * nb); }
                let w = self.mix.at(0); let cov = self.stat.at(base); let wc = self.mix_cov.at(0);
                vdsp::vDSP_zmmulD(&w, 1, &cov, 1, &wc, 1, o_count, nb, nb);
                let mut eo_re = 0.0f64; let mut eo_im = 0.0f64;
                vdsp::vDSP_dotprD(self.mix_cov.re.as_ptr(), 1, self.mix.re.as_ptr(), 1, &mut eo_re, o_count * nb);
                vdsp::vDSP_dotprD(self.mix_cov.im.as_ptr(), 1, self.mix.im.as_ptr(), 1, &mut eo_im, o_count * nb);
                let eo = eo_re + eo_im;
                let mut g = 1.0f64;
                if eo > 1e-15 {
                    let r = eo / trace_v;
                    if r > self.bounds.1 { g = (self.bounds.1 / r).sqrt(); decisions.push_str(&format!(" {b}:u")); }
                    else if r < self.bounds.0 { g = (self.bounds.0 / r).sqrt(); decisions.push_str(&format!(" {b}:l")); }
                } else { decisions.push_str(&format!(" {b}:z")); }
                vdsp::vDSP_vsmulD(self.mix.re.as_ptr(), 1, &g, self.mix.re.as_mut_ptr(), 1, o_count * nb);
                vdsp::vDSP_vsmulD(self.mix.im.as_ptr(), 1, &g, self.mix.im.as_mut_ptr(), 1, o_count * nb);
                vdsp::vDSP_vdpsp(self.mix.re.as_ptr(), 1, self.weights.re.as_mut_ptr().add(b), stride as isize, o_count * nb);
                vdsp::vDSP_vdpsp(self.mix.im.as_ptr(), 1, self.weights.im.as_mut_ptr().add(b), stride as isize, o_count * nb);
            }
        }
        let active: String = self.active.iter().map(|a| if *a { '1' } else { '0' }).collect();
        trace::log(|| format!("reg hop {hop} active={active}{decisions}"));
        let one: f32 = 1.0;
        let bands = self.bands;
        unsafe {
            vdsp::vDSP_vsmul(self.weights.re.as_ptr().add(bands - 1), stride as isize, &one, self.weights.re.as_mut_ptr().add(bands), stride as isize, o_count * nb);
            vdsp::vDSP_vsmul(self.weights.im.as_ptr().add(bands - 1), stride as isize, &one, self.weights.im.as_mut_ptr().add(bands), stride as isize, o_count * nb);
        }
    }

    /// Cholesky factor L of the band covariance at `base` plus `reg` on the diagonal.
    fn factor(&mut self, base: usize, reg: f64, nb: usize) -> bool {
        let cr = &self.stat.re[base..]; let ci = &self.stat.im[base..];
        let lr = &mut self.cholesky.re; let li = &mut self.cholesky.im;
        for j in 0..nb {
            let mut d = cr[j * nb + j] + reg;
            for k in 0..j { d -= lr[j * nb + k] * lr[j * nb + k] + li[j * nb + k] * li[j * nb + k]; }
            if !(d > 0.0) { return false; }
            let l = d.sqrt();
            lr[j * nb + j] = l; li[j * nb + j] = 0.0;
            for i in (j + 1)..nb {
                let mut sr = cr[i * nb + j]; let mut si = ci[i * nb + j];
                for k in 0..j {
                    let (pr, pi, qr, qi) = (lr[i * nb + k], li[i * nb + k], lr[j * nb + k], li[j * nb + k]);
                    sr -= pr * qr + pi * qi;
                    si -= pi * qr - pr * qi;
                }
                lr[i * nb + j] = sr / l; li[i * nb + j] = si / l;
            }
        }
        true
    }

    /// Z = L⁻¹ by forward substitution, Zᴴ beside it.
    fn invert_lower(&mut self, nb: usize) {
        let lr = &self.cholesky.re; let li = &self.cholesky.im;
        self.inverse_l.clear();
        let zr = &mut self.inverse_l.re; let zi = &mut self.inverse_l.im;
        for c in 0..nb {
            zr[c * nb + c] = 1.0 / lr[c * nb + c];
            for i in (c + 1)..nb {
                let mut sr = 0.0f64; let mut si = 0.0f64;
                for k in c..i {
                    let (ar, ai, br, bi) = (lr[i * nb + k], li[i * nb + k], zr[k * nb + c], zi[k * nb + c]);
                    sr -= ar * br - ai * bi;
                    si -= ar * bi + ai * br;
                }
                let d = lr[i * nb + i];
                zr[i * nb + c] = sr / d; zi[i * nb + c] = si / d;
            }
        }
        for r in 0..nb { for col in 0..nb {
            self.inverse_lh.re[r * nb + col] = self.inverse_l.re[col * nb + r];
            self.inverse_lh.im[r * nb + col] = -self.inverse_l.im[col * nb + r];
        } }
    }

    fn apply_weights(&mut self) {
        let (nb, o_count, bins, stride) = (self.bed_inputs.len(), self.outputs, self.bins, self.bands + 1);
        unsafe {
            vdsp::vDSP_vclr(self.out_re.as_mut_ptr(), 1, o_count * bins);
            vdsp::vDSP_vclr(self.out_im.as_mut_ptr(), 1, o_count * bins);
            let w = self.interpolated.at(0);
            for o in 0..o_count {
                if o == self.lfe_output { continue; }
                let out = SplitF { realp: self.out_re.as_mut_ptr().add(o * bins), imagp: self.out_im.as_mut_ptr().add(o * bins) };
                for j in 0..nb {
                    let row = (o * nb + j) * stride;
                    vdsp::vDSP_vlint(self.weights.re.as_ptr().add(row), self.band_position.as_ptr(), 1, self.interpolated.re.as_mut_ptr(), 1, bins, stride);
                    vdsp::vDSP_vlint(self.weights.im.as_ptr().add(row), self.band_position.as_ptr(), 1, self.interpolated.im.as_mut_ptr(), 1, bins, stride);
                    let x = self.spectra.at(j * bins);
                    vdsp::vDSP_zvma(&w, 1, &x, 1, &out, 1, &out, 1, bins);
                }
            }
            if self.bed_lfe.is_some() {
                let l = self.lfe_output * bins;
                self.out_re[l..l + bins].copy_from_slice(&self.lfe_re);
                self.out_im[l..l + bins].copy_from_slice(&self.lfe_im);
            }
        }
    }

    fn synthesize(&mut self) {
        let (n, h, bins) = (self.n, self.h, self.bins);
        let half = n / 2;
        let sc = self.scale;
        for o in 0..self.outputs {
            self.even_buf.copy_from_slice(&self.out_re[o * bins..o * bins + half]);
            self.odd_buf.copy_from_slice(&self.out_im[o * bins..o * bins + half]);
            self.odd_buf[0] = self.out_re[o * bins + half];
            unsafe {
                vdsp::vDSP_DFT_Execute(self.inverse, self.even_buf.as_ptr(), self.odd_buf.as_ptr(), self.spec_re.as_mut_ptr(), self.spec_im.as_mut_ptr());
                let split = SplitF { realp: self.spec_re.as_mut_ptr(), imagp: self.spec_im.as_mut_ptr() };
                vdsp::vDSP_ztoc(&split, 1, self.time_buf.as_mut_ptr(), 2, half);
                vdsp::vDSP_vmul(self.time_buf.as_ptr(), 1, self.window.as_ptr(), 1, self.time_buf.as_mut_ptr(), 1, n);
                vdsp::vDSP_vsmul(self.time_buf.as_ptr(), 1, &sc, self.time_buf.as_mut_ptr(), 1, n);
                let a = self.accumulators.as_mut_ptr().add(o * n);
                vdsp::vDSP_vadd(a, 1, self.time_buf.as_ptr(), 1, a, 1, n);
            }
            let a = o * n;
            self.ready[o * h..o * h + h].copy_from_slice(&self.accumulators[a..a + h]);
            self.accumulators.copy_within(a + h..a + n, a);
            self.accumulators[a + n - h..a + n].fill(0.0);
        }
    }
}

fn shift_in(history: &mut [f32], hop: &[f32], channels: usize, n: usize, h: usize) {
    for c in 0..channels {
        let p = c * n;
        history.copy_within(p + h..p + n, p);
        history[p + n - h..p + n].copy_from_slice(&hop[c * h..c * h + h]);
    }
}
