//! the discounting rate estimator (DRE) of CONGA (Alizadeh et al., SIGCOMM 2014)

use crate::kernel::{Duration, Time};

/// how fast a `Dre` forgets: every `period` takes `share` off, in parts per million
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Decay {
    pub period: Duration,
    pub share: u32,
}

/// a sum of bytes that goes toward rate times `period` over `share`
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Dre {
    bytes: u64,
    /// periods from time zero to when `bytes` was right
    periods: u64,
}

impl Dre {
    pub fn bytes(&self, now: Time, decay: Decay) -> u64 {
        let kept = 1_000_000 - u64::from(decay.share);
        let passed = now.as_ps() / decay.period.as_ps() - self.periods;
        let (mut bytes, mut left) = (self.bytes, passed);
        while left > 0 && bytes > 0 {
            bytes = bytes.saturating_mul(kept) / 1_000_000;
            left -= 1;
        }
        bytes
    }

    pub fn add(&mut self, now: Time, bytes: u32, decay: Decay) {
        self.bytes = self.bytes(now, decay) + u64::from(bytes);
        self.periods = now.as_ps() / decay.period.as_ps();
    }
}
