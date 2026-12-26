//! Deterministic 64-bit LCG pseudo-random generator shared by procedural scatter evaluators.

pub(crate) struct Rng(u64);

impl Rng {
    #[inline]
    pub fn with_salt(seed: u64, salt: u64) -> Self {
        Self(seed ^ salt)
    }

    #[inline]
    pub fn next_f32(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 40) as u32) as f32 / ((1u32 << 24) as f32)
    }

    #[inline]
    pub fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next_f32()
    }
}
