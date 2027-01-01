use super::port::Speed;
use crate::kernel::Duration;

/// bits a second
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Debug)]
pub struct Rate(pub u64);

/// bits of a byte, times picoseconds of a second
const PER_BYTE: u128 = 8_000_000_000_000;

impl Rate {
    pub const fn gbps(gbps: u64) -> Rate {
        Rate(gbps * 1_000_000_000)
    }

    pub const fn mbps(mbps: u64) -> Rate {
        Rate(mbps * 1_000_000)
    }

    /// of a link: whole bits a second
    pub const fn of(speed: Speed) -> Rate {
        Rate((8 * PER_BYTE) as u64 / speed.time(8).as_ps())
    }

    /// `bytes` in `time`
    pub fn per(bytes: u64, time: Duration) -> Rate {
        let rate = u128::from(bytes) * PER_BYTE / u128::from(time.as_ps().max(1));
        Rate(u64::try_from(rate).unwrap_or(u64::MAX))
    }

    /// that `bytes` take
    pub fn time(self, bytes: u64) -> Duration {
        let ps = u128::from(bytes) * PER_BYTE / u128::from(self.0.max(1));
        Duration::from_ps(u64::try_from(ps).unwrap_or(u64::MAX / 2))
    }

    /// bytes in `time`
    pub fn bytes(self, time: Duration) -> u64 {
        let bytes = u128::from(self.0) * u128::from(time.as_ps()) / PER_BYTE;
        u64::try_from(bytes).unwrap_or(u64::MAX)
    }

    pub(super) fn times(self, factor: f64) -> Rate {
        Rate((self.0 as f64 * factor) as u64)
    }

    pub(super) fn plus(self, more: Rate) -> Rate {
        Rate(self.0.saturating_add(more.0))
    }
}
