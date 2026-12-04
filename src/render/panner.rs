//! Port of AetherEngine's `AllocentricPanner` (dual-balance panning, ITU-R BS.2127 style).

use super::layout::Layout;

#[derive(Clone)]
struct Column { x: f32, channel: usize }
#[derive(Clone)]
struct Row { y: f32, columns: Vec<Column> }
#[derive(Clone)]
struct Plane { z: f32, rows: Vec<Row> }

#[derive(Clone)]
pub struct AllocentricPanner { planes: Vec<Plane>, channel_count: usize }

impl AllocentricPanner {
    pub fn new(layout: Layout) -> Self {
        let channel_count = layout.channel_count();
        let usable: Vec<(usize, [f32; 3])> = layout.speakers().iter().enumerate()
            .filter(|(_, s)| !s.is_lfe()).map(|(c, s)| (c, s.position())).collect();
        // byZ[z][y] = [(x, channel)] in speaker order, keys sorted.
        let mut zs: Vec<f32> = Vec::new();
        for (_, p) in &usable { if !zs.contains(&p[2]) { zs.push(p[2]); } }
        zs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let planes = zs.iter().map(|&z| {
            let mut ys: Vec<f32> = Vec::new();
            for (_, p) in usable.iter().filter(|(_, p)| p[2] == z) { if !ys.contains(&p[1]) { ys.push(p[1]); } }
            ys.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let rows = ys.iter().map(|&y| {
                let mut cols: Vec<Column> = usable.iter().filter(|(_, p)| p[2] == z && p[1] == y)
                    .map(|(c, p)| Column { x: p[0], channel: *c }).collect();
                // Swift's `sorted` is not guaranteed stable, but no row holds two speakers at one x.
                cols.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap());
                Row { y, columns: cols }
            }).collect();
            Plane { z, rows }
        }).collect();
        AllocentricPanner { planes, channel_count }
    }

    /// Unit-power gains for a point at `p` (clamped to the cube), LFE 0.
    pub fn point_gains(&self, p: [f32; 3], gains: &mut Vec<f32>) {
        if gains.len() != self.channel_count { *gains = vec![0.0; self.channel_count]; }
        for g in gains.iter_mut() { *g = 0.0; }
        // simd_clamp(p, 0, 1) = simd_min(simd_max(p, 0), 1)
        let c = [p[0].max(0.0).min(1.0), p[1].max(0.0).min(1.0), p[2].max(0.0).min(1.0)];
        self.accumulate_point(c, 1.0, gains);
    }

    fn accumulate_point(&self, p: [f32; 3], weight: f32, gains: &mut [f32]) {
        balance(&self.planes, p[2], |pl| pl.z, |plane, plane_gain| {
            balance(&plane.rows, p[1], |r| r.y, |row, row_gain| {
                balance(&row.columns, p[0], |c| c.x, |column, column_gain| {
                    gains[column.channel] += weight * plane_gain * row_gain * column_gain;
                });
            });
        });
    }
}

/// Constant-power balance of `value` between the two sorted items that bracket it.
fn balance<T>(items: &[T], value: f32, key: impl Fn(&T) -> f32, mut body: impl FnMut(&T, f32)) {
    let (Some(first), Some(last)) = (items.first(), items.last()) else { return };
    if items.len() == 1 || value <= key(first) { body(first, 1.0); return; }
    if value >= key(last) { body(last, 1.0); return; }
    let mut upper = 1;
    while key(&items[upper]) < value { upper += 1; }
    let a = &items[upper - 1];
    let b = &items[upper];
    let lo = key(a);
    let hi = key(b);
    let t = if hi > lo { (value - lo) / (hi - lo) } else { 0.0 };
    let angle = t * super::layout::SWIFT_FLOAT_PI / 2.0;
    let (sin, cos) = sincos(angle);
    body(a, cos);
    body(b, sin);
}

/// sin and cos of one angle. Swift's optimiser (-O, how AetherEngine ships) merges the panner's
/// adjacent `cos(angle)` and `sin(angle)` into one `__sincosf_stret` call on Apple platforms, whose
/// last bit differs from separate `cosf`/`sinf` for some angles; this calls the same function.
#[cfg(target_os = "macos")]
fn sincos(x: f32) -> (f32, f32) {
    #[repr(C)] struct SinCos { sin: f32, cos: f32 }
    unsafe extern "C" { fn __sincosf_stret(x: f32) -> SinCos; }
    let r = unsafe { __sincosf_stret(x) };
    (r.sin, r.cos)
}

#[cfg(not(target_os = "macos"))]
fn sincos(x: f32) -> (f32, f32) { (x.sin(), x.cos()) }
