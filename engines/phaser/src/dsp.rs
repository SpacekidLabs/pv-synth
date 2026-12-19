//! Small building blocks: a random number source, biquad filters.

use std::f32::consts::TAU;

/// xorshift32: cheap, allocation-free noise.
#[derive(Clone)]
pub struct Rng(u32);

impl Rng {
    pub fn new(seed: u32) -> Self {
        Self(seed.max(1))
    }
    pub fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }
    /// 0..1
    pub fn uniform(&mut self) -> f32 {
        (self.next_u32() >> 8) as f32 / (1u32 << 24) as f32
    }
    /// -1..1
    pub fn bipolar(&mut self) -> f32 {
        self.uniform() * 2. - 1.
    }
    pub fn chance(&mut self, p: f32) -> bool {
        self.uniform() < p
    }
    /// Between `a` and `b`.
    pub fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.uniform()
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Lp,
    Hp,
    /// Band-pass, 0 dB at the centre.
    Bp,
    /// Bell; `db` is the boost or cut.
    Peak,
}

/// RBJ biquad, transposed direct form II.
#[derive(Clone, Default)]
pub struct Biquad {
    c: [f32; 5],
    z1: f32,
    z2: f32,
}

impl Biquad {
    pub fn new(kind: Kind, sr: f32, f: f32, q: f32, db: f32) -> Self {
        let mut b = Self::default();
        b.set(kind, sr, f, q, db);
        b
    }

    pub fn set(&mut self, kind: Kind, sr: f32, f: f32, q: f32, db: f32) {
        let f = f.clamp(10., sr * 0.45);
        let w = TAU * f / sr;
        let (s, c) = w.sin_cos();
        let alpha = s / (2. * q.max(0.05));
        let a = 10f32.powf(db / 40.);
        let (b0, b1, b2, a0, a1, a2) = match kind {
            Kind::Lp => ((1. - c) / 2., 1. - c, (1. - c) / 2., 1. + alpha, -2. * c, 1. - alpha),
            Kind::Hp => ((1. + c) / 2., -(1. + c), (1. + c) / 2., 1. + alpha, -2. * c, 1. - alpha),
            Kind::Bp => (alpha, 0., -alpha, 1. + alpha, -2. * c, 1. - alpha),
            Kind::Peak => (1. + alpha * a, -2. * c, 1. - alpha * a, 1. + alpha / a, -2. * c, 1. - alpha / a),
        };
        self.c = [b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0];
    }

    /// A filter that passes everything.
    pub fn flat() -> Self {
        Self { c: [1., 0., 0., 0., 0.], z1: 0., z2: 0. }
    }

    #[inline]
    pub fn run(&mut self, x: f32) -> f32 {
        let [b0, b1, b2, a1, a2] = self.c;
        let y = b0 * x + self.z1;
        self.z1 = b1 * x - a1 * y + self.z2;
        self.z2 = b2 * x - a2 * y;
        // Keep denormals and blow-ups out.
        if !y.is_finite() {
            self.reset();
            return 0.;
        }
        y
    }

    pub fn reset(&mut self) {
        self.z1 = 0.;
        self.z2 = 0.;
    }
}

/// One-pole coefficient for a time constant in seconds.
pub fn coef(sr: f32, seconds: f32) -> f32 {
    1. - (-1. / (sr * seconds.max(1e-5))).exp()
}

