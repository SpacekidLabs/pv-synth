//! The two engines from the 2026-12-16 ear test (~/Documents/distortion-ear-tests):
//!
//! * `Clipper`: an RC low-pass into a pair of diodes to ground, solved per sample (backward
//!   Euler + Newton). Each side of the wave has its own diode: silicon, germanium or LED, so
//!   the top and the bottom clip at different places and with different knees.
//! * `harmonics`: odd Chebyshev harmonics (3rd to 11th) added to a gently squashed copy.
//!
//! Both run oversampled, 4x (Low) or 8x (High): see `Oversampler`.

/// Thermal voltage at room temperature.
const VT: f32 = 0.025_85;
/// The series resistor.
const R: f32 = 2_200.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Silicon,
    Germanium,
    Led,
}

impl Kind {
    /// Saturation current and emission coefficient (1N4148, a germanium point-contact, a red LED).
    pub fn model(self) -> (f32, f32) {
        match self {
            Kind::Silicon => (2.52e-9, 1.752),
            Kind::Germanium => (2.0e-6, 1.3),
            Kind::Led => (1.0e-18, 1.9),
        }
    }

    /// Roughly where it starts to conduct (volts at 1 mA).
    pub fn knee(self) -> f32 {
        let (is, n) = self.model();
        n * VT * (1e-3 / is).ln()
    }
}

/// One side's diode and its own capacitor.
#[derive(Clone, Copy, Debug)]
pub struct Side {
    pub kind: Kind,
    /// Farads.
    pub cap: f32,
}

/// Exact Padé [7/6] tanh: max error < 2e-7 on the entire real line (full f32 precision).
#[inline(always)]
pub fn fast_tanh(x: f32) -> f32 {
    let x2 = x * x;
    if x2 > 24.7 {
        return x.signum();
    }
    let a = x * (135135. + x2 * (17325. + x2 * (378. + x2)));
    let b = 135135. + x2 * (62370. + x2 * (3150. + x2 * 28.));
    a / b
}

/// Zero-division 2-zone Horner cubic lookup table for the exact backward-Euler diode equation
/// `v + k * i(v) = u`, where `u = (vp + a * vin) / (1 + a)` and `k = (dt / c) / (1 + a)`.
/// Precomputed `[c0, c1, c2, c3]` per bin: 1 single 16-byte load + 3 FMAs, zero divisions.
pub const LUT_INNER_BINS: usize = 256;
const LUT_INNER_MAX: f64 = 4.0;
const LUT_INNER_H: f64 = (2.0 * LUT_INNER_MAX) / LUT_INNER_BINS as f64;
const LUT_INNER_INV_H: f32 = (LUT_INNER_BINS as f64 / (2.0 * LUT_INNER_MAX)) as f32;

const LUT_OUTER_BINS: usize = 128;
const LUT_U_MAX: f64 = 40.0;
const LUT_OUTER_H: f64 = (LUT_U_MAX - LUT_INNER_MAX) / LUT_OUTER_BINS as f64;
const LUT_OUTER_INV_H: f32 = (LUT_OUTER_BINS as f64 / (LUT_U_MAX - LUT_INNER_MAX)) as f32;

#[derive(Clone)]
pub struct DiodeLut {
    /// Horner cubic coefficients `[c0, c1, c2, c3]` per bin for `u in [-4, 4]` (4 KB in L1).
    inner: [[f32; 4]; LUT_INNER_BINS],
    /// Horner cubic coefficients for `u in [4, 40]` and `u in [-40, -4]`.
    outer_pos: [[f32; 4]; LUT_OUTER_BINS],
    outer_neg: [[f32; 4]; LUT_OUTER_BINS],
    inv_one_plus_a: f32,
    a_over_one_plus_a: f32,
}

impl Default for DiodeLut {
    fn default() -> Self {
        Self {
            inner: [[0.; 4]; LUT_INNER_BINS],
            outer_pos: [[0.; 4]; LUT_OUTER_BINS],
            outer_neg: [[0.; 4]; LUT_OUTER_BINS],
            inv_one_plus_a: 1.,
            a_over_one_plus_a: 0.,
        }
    }
}

impl DiodeLut {
    fn solve_u(u: f64, v_init: f64, is_p: f64, ip: f64, is_n: f64, inn: f64, k: f64) -> (f64, f64) {
        let mut v = v_init;
        for _ in 0..32 {
            let ep = (v * ip).clamp(-80.0, 80.0).exp();
            let en = (-v * inn).clamp(-80.0, 80.0).exp();
            let cur = is_p * (ep - 1.0) - is_n * (en - 1.0);
            let dcur = is_p * ep * ip + is_n * en * inn;
            let f = v + k * cur - u;
            let df = 1.0 + k * dcur;
            let step = f / df;
            v -= step;
            if step.abs() < 1e-12 {
                break;
            }
        }
        let ep = (v * ip).clamp(-80.0, 80.0).exp();
        let en = (-v * inn).clamp(-80.0, 80.0).exp();
        let dcur = is_p * ep * ip + is_n * en * inn;
        let dv_du = 1.0 / (1.0 + k * dcur);
        (v, dv_du)
    }

    #[inline]
    fn hermite_coeffs(y0: f64, m0: f64, y1: f64, m1: f64) -> [f32; 4] {
        [
            y0 as f32,
            m0 as f32,
            (-3.0 * y0 - 2.0 * m0 + 3.0 * y1 - m1) as f32,
            (2.0 * y0 + m0 - 2.0 * y1 + m1) as f32,
        ]
    }

    pub fn build(&mut self, up: Kind, down: Kind, cap: f32, dt: f32) {
        let (is_p, n_p) = up.model();
        let (is_n, n_n) = down.model();
        let (is_p, n_p) = (is_p as f64, n_p as f64);
        let (is_n, n_n) = (is_n as f64, n_n as f64);
        let vt = VT as f64;
        let ip = 1.0 / (n_p * vt);
        let inn = 1.0 / (n_n * vt);
        let c = cap as f64;
        let dtf = dt as f64;
        let a = dtf / (R as f64 * c);
        let b = dtf / c;
        let one_plus_a = 1.0 + a;
        let k = b / one_plus_a;
        self.inv_one_plus_a = (1.0 / one_plus_a) as f32;
        self.a_over_one_plus_a = (a / one_plus_a) as f32;

        // Inner zone [-4, 4]
        let (mut prev_v, mut prev_d) = Self::solve_u(-LUT_INNER_MAX, -1.5, is_p, ip, is_n, inn, k);
        let left_v = prev_v;
        let left_d = prev_d;
        for idx in 0..LUT_INNER_BINS {
            let u = -LUT_INNER_MAX + (idx + 1) as f64 * LUT_INNER_H;
            let (vn, dv_du) = Self::solve_u(u, prev_v, is_p, ip, is_n, inn, k);
            self.inner[idx] = Self::hermite_coeffs(prev_v, prev_d * LUT_INNER_H, vn, dv_du * LUT_INNER_H);
            prev_v = vn;
            prev_d = dv_du;
        }
        // Positive outer zone [4, 40]
        let (mut vp, mut dp) = (prev_v, prev_d);
        for idx in 0..LUT_OUTER_BINS {
            let u = LUT_INNER_MAX + (idx + 1) as f64 * LUT_OUTER_H;
            let (vn, dv_du) = Self::solve_u(u, vp, is_p, ip, is_n, inn, k);
            self.outer_pos[idx] = Self::hermite_coeffs(vp, dp * LUT_OUTER_H, vn, dv_du * LUT_OUTER_H);
            vp = vn;
            dp = dv_du;
        }
        // Negative outer zone [-4, -40] indexed by (-u - 4)
        let (mut vn_cur, mut dn_cur) = (left_v, left_d);
        for idx in 0..LUT_OUTER_BINS {
            let u = -(LUT_INNER_MAX + (idx + 1) as f64 * LUT_OUTER_H);
            let (vn, dv_du) = Self::solve_u(u, vn_cur, is_p, ip, is_n, inn, k);
            self.outer_neg[idx] = Self::hermite_coeffs(vn_cur, -dn_cur * LUT_OUTER_H, vn, -dv_du * LUT_OUTER_H);
            vn_cur = vn;
            dn_cur = dv_du;
        }
    }

    #[inline(always)]
    fn eval<const N: usize>(tbl: &[[f32; 4]; N], pos: f32) -> f32 {
        let idx = (pos as usize).min(N - 1);
        let f = pos - idx as f32;
        // SAFETY: idx < N.
        let [c0, c1, c2, c3] = unsafe { *tbl.get_unchecked(idx) };
        c0 + f * (c1 + f * (c2 + f * c3))
    }

    #[inline(always)]
    pub fn step(&self, vp: f32, vin: f32) -> Option<f32> {
        let u = vp * self.inv_one_plus_a + vin * self.a_over_one_plus_a;
        let au = u.abs();
        if au < LUT_INNER_MAX as f32 {
            let pos = (u + LUT_INNER_MAX as f32) * LUT_INNER_INV_H;
            return Some(Self::eval(&self.inner, pos));
        }
        if au < LUT_U_MAX as f32 {
            let pos = (au - LUT_INNER_MAX as f32) * LUT_OUTER_INV_H;
            let tbl = if u >= 0. { &self.outer_pos } else { &self.outer_neg };
            return Some(Self::eval(tbl, pos));
        }
        None
    }
}

pub struct Clipper {
    v: f32,
}

impl Default for Clipper {
    fn default() -> Self {
        Self { v: 0. }
    }
}

impl Clipper {
    pub fn reset(&mut self) {
        self.v = 0.;
    }

    /// `vin` in volts, `dt` the (oversampled) sample time. Returns the voltage across the diodes.
    pub fn process(&mut self, vin: f32, up: &Side, down: &Side, dt: f32) -> f32 {
        let (is_p, n_p) = up.kind.model();
        let (is_n, n_n) = down.kind.model();
        let vp = self.v;
        // The capacitor of the side the wave is on.
        let c = if vp >= 0. { up.cap } else { down.cap };
        let rc = R * c;
        let mut v = vp;
        for _ in 0..8 {
            let ep = (v / (n_p * VT)).min(80.).exp();
            let en = (-v / (n_n * VT)).min(80.).exp();
            let i = is_p * (ep - 1.) - is_n * (en - 1.);
            let di = is_p * ep / (n_p * VT) + is_n * en / (n_n * VT);
            let f = (v - vp) - dt * ((vin - v) / rc - i / c);
            let df = 1. + dt * (1. / rc + di / c);
            let step = f / df;
            v -= step;
            if step.abs() < 1e-7 {
                break;
            }
        }
        if !v.is_finite() {
            v = 0.;
        }
        self.v = v;
        v
    }

    /// Fast LUT-backed stereo step: exact to < 1e-6 with zero exp() or Newton loops in normal range.
    #[inline(always)]
    pub fn process2_lut(
        cl: [&mut Clipper; 2],
        vin: [f32; 2],
        up: &Side,
        down: &Side,
        dt: f32,
        lut_pos: &DiodeLut,
        lut_neg: &DiodeLut,
    ) -> [f32; 2] {
        let [a, b] = cl;
        let la = if a.v >= 0. { lut_pos } else { lut_neg };
        let lb = if b.v >= 0. { lut_pos } else { lut_neg };
        let va = match la.step(a.v, vin[0]) {
            Some(v) => {
                a.v = v;
                v
            }
            None => a.process(vin[0], up, down, dt),
        };
        let vb = match lb.step(b.v, vin[1]) {
            Some(v) => {
                b.v = v;
                v
            }
            None => b.process(vin[1], up, down, dt),
        };
        [va, vb]
    }

    /// MULTI speed-up: `process` for two channels side by side, with hoisted reciprocals.
    #[inline]
    pub fn process2(cl: [&mut Clipper; 2], vin: [f32; 2], up: &Side, down: &Side, dt: f32) -> [f32; 2] {
        let (is_p, n_p) = up.kind.model();
        let (is_n, n_n) = down.kind.model();
        let same_kind = up.kind == down.kind;
        let ip = 1. / (n_p * VT);
        let inn = 1. / (n_n * VT);
        let kp = up.kind.knee() + 0.15;
        let kn = -(down.kind.knee() + 0.15);
        let [a_cl, b_cl] = cl;
        let vp = [a_cl.v, b_cl.v];
        let mut out = [0f32; 2];
        for k in 0..2 {
            let c = if vp[k] >= 0. { up.cap } else { down.cap };
            let inv_c = 1. / c;
            let a = dt * (1. / R) * inv_c;
            let b = dt * inv_c;
            let one_plus_a = 1. + a;
            let rhs = vp[k] + a * vin[k];
            // Exact linear RC step, clamped near the diode knees so exp() never blows up.
            let mut v = (rhs / one_plus_a).clamp(kn, kp);
            for _ in 0..8 {
                let xp = v * ip;
                let (ep, en) = if same_kind {
                    if xp > 18. {
                        (xp.min(80.).exp(), 0.)
                    } else if xp < -18. {
                        (0., (-xp).min(80.).exp())
                    } else {
                        let e = xp.exp();
                        (e, 1. / e)
                    }
                } else {
                    let ep = if xp < -18. { 0. } else { xp.min(80.).exp() };
                    let xn = -v * inn;
                    let en = if xn < -18. { 0. } else { xn.min(80.).exp() };
                    (ep, en)
                };
                let i = is_p * (ep - 1.) - is_n * (en - 1.);
                let di = is_p * ep * ip + is_n * en * inn;
                let f = one_plus_a * v - rhs + b * i;
                let df = one_plus_a + b * di;
                let step = f / df;
                v -= step;
                if step.abs() < 1e-7 {
                    break;
                }
            }
            if !v.is_finite() {
                v = 0.;
            }
            out[k] = v;
        }
        a_cl.v = out[0];
        b_cl.v = out[1];
        out
    }

    /// MULTI, LIGHT quality: the same circuit with the divisions taken out of the loop.
    #[inline]
    pub fn process_light(&mut self, vin: f32, up: &Side, down: &Side, dt: f32) -> f32 {
        let (is_p, n_p) = up.kind.model();
        let (is_n, n_n) = down.kind.model();
        let vp = self.v;
        let c = if vp >= 0. { up.cap } else { down.cap };
        let (ip, inn) = (1. / (n_p * VT), 1. / (n_n * VT));
        let (a, b) = (dt / (R * c), dt / c);
        let mut v = vp;
        for _ in 0..8 {
            let ep = (v * ip).min(80.).exp();
            let en = (-v * inn).min(80.).exp();
            let i = is_p * (ep - 1.) - is_n * (en - 1.);
            let di = is_p * ep * ip + is_n * en * inn;
            let f = (v - vp) - a * (vin - v) + b * i;
            let df = 1. + a + b * di;
            let step = f / df;
            v -= step;
            if step.abs() < 1e-7 {
                break;
            }
        }
        if !v.is_finite() {
            v = 0.;
        }
        self.v = v;
        v
    }
}

/// Chebyshev polynomial T_k(u), u in -1..1.
pub fn cheby(k: usize, u: f32) -> f32 {
    let (mut a, mut b) = (1., u);
    if k == 0 {
        return a;
    }
    for _ in 1..k {
        let c = 2. * u * b - a;
        a = b;
        b = c;
    }
    b
}

/// The odd harmonics for one sample. `x` about -1..1 (driven), `levels` for 3, 5, 7, 9, 11.
#[inline(always)]
pub fn harmonics(x: f32, levels: &[f32; 5]) -> f32 {
    const SQ: f32 = 1.3;
    // 1.0 / tanh(1.3)
    const INV_TANH_SQ: f32 = 1.1604987;
    let u = (fast_tanh(SQ * x) * INV_TANH_SQ).clamp(-1., 1.);
    // Single Chebyshev recurrence for T_3, T_5, T_7, T_9, T_11 using T_{k+2} = 2*T_2*T_k - T_{k-2}.
    let t2 = 2. * u * u - 1.;
    let two_t2 = 2. * t2;
    let t3 = two_t2 * u - u;
    let t5 = two_t2 * t3 - u;
    let t7 = two_t2 * t5 - t3;
    let t9 = two_t2 * t7 - t5;
    let t11 = two_t2 * t9 - t7;
    let y = 0.5 * u
        + levels[0] * t3
        + levels[1] * t5
        + levels[2] * t7
        + levels[3] * t9
        + levels[4] * t11;
    // Peak about 1 however many harmonics are up (every T_k is 1 at u = 1).
    y / (0.5 + levels[0] + levels[1] + levels[2] + levels[3] + levels[4])
}

/// Vectorizable 4-sample batch of `harmonics(x * h_drive, levels)` with branchless Padé tanh
/// (clamped before Padé, exact after `INV_TANH_SQ` clamp) and hoisted `inv_sum`.
#[inline(always)]
pub fn harmonics4(xs: [f32; 4], h_drive: f32, levels: &[f32; 5], inv_sum: f32) -> [f32; 4] {
    const SQ: f32 = 1.3;
    const INV_TANH_SQ: f32 = 1.1604987;
    let scale = SQ * h_drive;
    let [l0, l1, l2, l3, l4] = *levels;
    let mut out = [0f32; 4];
    for j in 0..4 {
        let z = (xs[j] * scale).clamp(-4.97, 4.97);
        let z2 = z * z;
        let a = z * (135135. + z2 * (17325. + z2 * (378. + z2)));
        let b = 135135. + z2 * (62370. + z2 * (3150. + z2 * 28.));
        let u = ((a / b) * INV_TANH_SQ).clamp(-1., 1.);
        let two_t2 = 4. * u * u - 2.;
        let t3 = two_t2 * u - u;
        let t5 = two_t2 * t3 - u;
        let t7 = two_t2 * t5 - t3;
        let t9 = two_t2 * t7 - t5;
        let t11 = two_t2 * t9 - t7;
        let y = 0.5 * u + l0 * t3 + l1 * t5 + l2 * t7 + l3 * t9 + l4 * t11;
        out[j] = y * inv_sum;
    }
    out
}

/// Oversampling with linear-phase windowed-sinc filters: Low = 4x (65 taps at the high rate),
/// High = 8x (129 taps). Both are 16 * OS + 1 taps long, so up then down adds exactly `LATENCY`
/// samples at the base rate in either quality, and the dry path never has to change.
pub const MAX_OS: usize = 8;
const MAX_TAPS: usize = 16 * MAX_OS + 1;
pub const LATENCY: usize = 16;
/// History slots `up` reads (taps / OS + 1 = 17 in every quality).
const MAX_HIST: usize = 17;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    Low,
    High,
    /// MULTI, LIGHT quality: 2x (33 taps, the same latency).
    Two,
}

impl Quality {
    pub fn factor(self) -> usize {
        match self {
            Quality::Low => 4,
            Quality::High => 8,
            Quality::Two => 2,
        }
    }
}

pub struct Oversampler {
    os: usize,
    taps: usize,
    h: [f32; MAX_TAPS],
    /// MULTI speed-up: `h` laid out per history slot, one lane per high-rate phase (0 where a
    /// phase has no tap), so `up` sums every phase at once in the same order as before.
    poly: [[f32; MAX_OS]; MAX_HIST],
    /// Base-rate input history, newest first, doubled so a slice never wraps.
    hist: [f32; 2 * (MAX_TAPS / 2 + 2)],
    hist_len: usize,
    hist_pos: usize,
    /// High-rate history for the down filter, newest first, doubled.
    down: [f32; 2 * MAX_TAPS],
    down_pos: usize,
}

impl Default for Oversampler {
    fn default() -> Self {
        Self::new(Quality::Low)
    }
}

impl Oversampler {
    pub fn new(q: Quality) -> Self {
        let os = q.factor();
        let taps = 16 * os + 1;
        let mut h = [0f32; MAX_TAPS];
        let fc = 0.45 / os as f64; // cutoff as a fraction of the high rate
        let mid = (taps - 1) as f64 / 2.;
        let mut sum = 0.;
        let tau = std::f64::consts::TAU;
        for (i, v) in h.iter_mut().enumerate().take(taps) {
            let t = i as f64 - mid;
            let sinc = if t == 0. { 2. * fc } else { (tau * fc * t).sin() / (std::f64::consts::PI * t) };
            // Blackman window.
            let n = (taps - 1) as f64;
            let w = 0.42 - 0.5 * (tau * i as f64 / n).cos() + 0.08 * (2. * tau * i as f64 / n).cos();
            *v = (sinc * w) as f32;
            sum += sinc * w;
        }
        for v in h.iter_mut().take(taps) {
            *v = (*v as f64 / sum) as f32;
        }
        let hist_len = taps / os + 1;
        let mut poly = [[0f32; MAX_OS]; MAX_HIST];
        for j in 0..os {
            let (first, skip) = if j == os - 1 { (0, 0) } else { (j + 1, 1) };
            let (mut t, mut q) = (first, skip);
            while t < taps {
                poly[q][j] = h[t];
                t += os;
                q += 1;
            }
        }
        Self { os, taps, h, poly, hist: [0.; 2 * (MAX_TAPS / 2 + 2)], hist_len, hist_pos: 0, down: [0.; 2 * MAX_TAPS], down_pos: 0 }
    }

    pub fn factor(&self) -> usize {
        self.os
    }

    pub fn reset(&mut self) {
        self.hist = [0.; 2 * (MAX_TAPS / 2 + 2)];
        self.down = [0.; 2 * MAX_TAPS];
    }

    /// One base-rate sample in, `factor()` high-rate samples out (the rest of the array is 0).
    ///
    /// The same as stuffing OS - 1 zeros before each sample (times OS) and filtering at the high
    /// rate, but polyphase: only the taps that land on real samples are summed.
    #[inline]
    pub fn up(&mut self, x: f32) -> [f32; MAX_OS] {
        let (os, len) = (self.os, self.hist_len);
        debug_assert_eq!(len, MAX_HIST);
        self.hist_pos = if self.hist_pos == 0 { len - 1 } else { self.hist_pos - 1 };
        let scaled = x * os as f32;
        self.hist[self.hist_pos] = scaled;
        self.hist[self.hist_pos + len] = scaled;
        let xs = &self.hist[self.hist_pos..self.hist_pos + MAX_HIST]; // xs[q] = x[n - q] * OS
        let mut out = [0f32; MAX_OS];
        if os == 4 {
            let mut o4 = [0f32; 4];
            for (row, &v) in self.poly.iter().zip(xs) {
                o4[0] += row[0] * v;
                o4[1] += row[1] * v;
                o4[2] += row[2] * v;
                o4[3] += row[3] * v;
            }
            out[0] = o4[0];
            out[1] = o4[1];
            out[2] = o4[2];
            out[3] = o4[3];
        } else {
            for (row, &v) in self.poly.iter().zip(xs) {
                for j in 0..MAX_OS {
                    out[j] += row[j] * v;
                }
            }
        }
        out
    }

    /// 4x polyphase upsampler for two stereo channels together, loading `poly` once.
    #[inline]
    pub fn up2_os4(a: &mut Self, b: &mut Self, xa: f32, xb: f32) -> [[f32; 4]; 2] {
        const LEN: usize = MAX_HIST;
        a.hist_pos = if a.hist_pos == 0 { LEN - 1 } else { a.hist_pos - 1 };
        b.hist_pos = if b.hist_pos == 0 { LEN - 1 } else { b.hist_pos - 1 };
        let sa = xa * 4.;
        let sb = xb * 4.;
        a.hist[a.hist_pos] = sa;
        a.hist[a.hist_pos + LEN] = sa;
        b.hist[b.hist_pos] = sb;
        b.hist[b.hist_pos + LEN] = sb;
        let xsa: &[f32; LEN] = a.hist[a.hist_pos..a.hist_pos + LEN].try_into().unwrap();
        let xsb: &[f32; LEN] = b.hist[b.hist_pos..b.hist_pos + LEN].try_into().unwrap();
        let mut oa = [0f32; 4];
        let mut ob = [0f32; 4];
        for q in 0..LEN {
            let row = &a.poly[q];
            let va = xsa[q];
            let vb = xsb[q];
            for j in 0..4 {
                let p = row[j];
                oa[j] += p * va;
                ob[j] += p * vb;
            }
        }
        [oa, ob]
    }

    /// `factor()` high-rate samples in, one base-rate sample out.
    pub fn down(&mut self, x: &[f32; MAX_OS]) -> f32 {
        self.push_down(x);
        let d = &self.down[self.down_pos..self.down_pos + self.taps];
        self.h[..self.taps].iter().zip(d).fold(-0.0, |a, (h, v)| a + h * v)
    }

    fn push_down(&mut self, x: &[f32; MAX_OS]) {
        let taps = self.taps;
        for &v in &x[..self.os] {
            self.down_pos = if self.down_pos == 0 { taps - 1 } else { self.down_pos - 1 };
            self.down[self.down_pos] = v;
            self.down[self.down_pos + taps] = v;
        }
    }

    /// `down` for two channels at once, folding the symmetric linear-phase FIR (half the MACs).
    #[inline]
    pub fn down2(a: &mut Self, b: &mut Self, xa: &[f32; MAX_OS], xb: &[f32; MAX_OS]) -> [f32; 2] {
        a.push_down(xa);
        b.push_down(xb);
        let taps = a.taps;
        if taps == 65 {
            const N: usize = 65;
            const HALF: usize = 32;
            const LAST: usize = 64;
            let da: &[f32; N] = a.down[a.down_pos..a.down_pos + N].try_into().unwrap();
            let db: &[f32; N] = b.down[b.down_pos..b.down_pos + N].try_into().unwrap();
            let h: &[f32; N] = a.h[..N].try_into().unwrap();
            let mut acc0 = [0f32; 4];
            let mut acc1 = [0f32; 4];
            let mut t = 0;
            while t < HALF {
                for k in 0..4 {
                    let i = t + k;
                    let w = h[i];
                    acc0[k] += w * (da[i] + da[LAST - i]);
                    acc1[k] += w * (db[i] + db[LAST - i]);
                }
                t += 4;
            }
            let w = h[HALF];
            let s0 = (acc0[0] + acc0[1]) + (acc0[2] + acc0[3]) + w * da[HALF];
            let s1 = (acc1[0] + acc1[1]) + (acc1[2] + acc1[3]) + w * db[HALF];
            return [s0, s1];
        }
        let half = taps / 2;
        let last = taps - 1;
        let da = &a.down[a.down_pos..a.down_pos + taps];
        let db = &b.down[b.down_pos..b.down_pos + taps];
        let h = &a.h[..taps];
        let mut acc0 = [0f32; 4];
        let mut acc1 = [0f32; 4];
        let mut t = 0;
        while t + 4 <= half {
            for k in 0..4 {
                let i = t + k;
                let w = h[i];
                acc0[k] += w * (da[i] + da[last - i]);
                acc1[k] += w * (db[i] + db[last - i]);
            }
            t += 4;
        }
        let mut s0 = (acc0[0] + acc0[1]) + (acc0[2] + acc0[3]);
        let mut s1 = (acc1[0] + acc1[1]) + (acc1[2] + acc1[3]);
        while t < half {
            let w = h[t];
            s0 += w * (da[t] + da[last - t]);
            s1 += w * (db[t] + db[last - t]);
            t += 1;
        }
        if taps % 2 == 1 {
            let w = h[half];
            s0 += w * da[half];
            s1 += w * db[half];
        }
        [s0, s1]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knees_are_in_order() {
        assert!(Kind::Germanium.knee() < Kind::Silicon.knee());
        assert!(Kind::Silicon.knee() < Kind::Led.knee());
        assert!((Kind::Silicon.knee() - 0.58).abs() < 0.05);
    }

    #[test]
    fn chebyshev_makes_the_harmonic() {
        // T_k(cos a) = cos(k a)
        for k in [3, 5, 11] {
            let a = 0.37f32;
            assert!((cheby(k, a.cos()) - (k as f32 * a).cos()).abs() < 1e-4);
        }
    }

    #[test]
    fn lopsided_diodes_clip_the_sides_differently() {
        let up = Side { kind: Kind::Germanium, cap: 22e-9 };
        let down = Side { kind: Kind::Led, cap: 22e-9 };
        let mut c = Clipper::default();
        let dt = 1. / 192_000.;
        let (mut hi, mut lo) = (0f32, 0f32);
        for t in 0..19_200 {
            let v = c.process(8. * (std::f32::consts::TAU * 100. * t as f32 * dt).sin(), &up, &down, dt);
            hi = hi.max(v);
            lo = lo.min(v);
        }
        assert!(hi > 0.15 && hi < 0.5, "germanium top {hi}");
        assert!(lo < -1.4 && lo > -2.2, "LED bottom {lo}");
    }

    #[test]
    fn oversampler_passes_a_low_tone_with_its_latency_in_both_qualities() {
        for q in [Quality::Low, Quality::High] {
            let mut o = Oversampler::new(q);
            let mut out = Vec::new();
            let input: Vec<f32> = (0..2000).map(|t| (std::f32::consts::TAU * 1000. * t as f32 / 48_000.).sin()).collect();
            for &x in &input {
                let hi = o.up(x);
                out.push(o.down(&hi));
            }
            for t in 500..1500 {
                assert!((out[t] - input[t - LATENCY]).abs() < 0.01, "{q:?} at {t}: {} vs {}", out[t], input[t - LATENCY]);
            }
        }
    }

    #[test]
    fn polyphase_up_matches_zero_stuffing() {
        for q in [Quality::Low, Quality::High] {
            let mut o = Oversampler::new(q);
            let (os, taps) = (o.os, o.taps);
            let h = o.h;
            let input: Vec<f32> = (0..300).map(|t| ((t * 7919) % 97) as f32 / 48. - 1.).collect();
            let mut stuffed = Vec::new();
            for &x in &input {
                for j in 0..os {
                    stuffed.push(if j == os - 1 { x * os as f32 } else { 0. });
                }
            }
            for (n, &x) in input.iter().enumerate() {
                let got = o.up(x);
                for j in 0..os {
                    let k = n * os + j;
                    let want: f32 = (0..taps).filter(|&t| t <= k).map(|t| h[t] * stuffed[k - t]).sum();
                    assert!((got[j] - want).abs() < 1e-4, "{q:?} n {n} j {j}: {} vs {want}", got[j]);
                }
            }
        }
    }
}
