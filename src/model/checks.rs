//! what a configuration has to keep to. what has no meaning is refused before the run, and by every
//! transport in the same words

use super::rate::Rate;
use std::ops::RangeInclusive;

/// of a transport's configuration: a full packet has payload, and is no longer than a packet can be
pub(super) fn check_sizes(mss: u32, header: u32) {
    assert!(mss > 0, "a full packet has payload");
    assert!(
        mss.saturating_add(header) <= u16::MAX.into(),
        "a packet has 65,535 bytes at most, and {mss} of payload with {header} of headers are more"
    );
}

/// the same for a packet without payload, which a port sends in no time if it has no bytes
pub(super) fn check_control(bytes: u32) {
    assert!(
        (1..=u16::MAX.into()).contains(&bytes),
        "a packet without payload has 1 to 65,535 bytes, and not {bytes}"
    );
}

/// of a congestion control's configuration. NaN is in no range
pub(super) fn check_range(name: &str, value: f64, range: RangeInclusive<f64>) {
    let (from, to) = (range.start(), range.end());
    assert!(
        range.contains(&value),
        "{name} is {value}, and has to be from {from:e} to {to:e}"
    );
}

pub(super) const SHARE: RangeInclusive<f64> = 0.0..=1.0;
pub(super) const NOT_NEGATIVE: RangeInclusive<f64> = 0.0..=f64::MAX;
pub(super) const POSITIVE: RangeInclusive<f64> = f64::MIN_POSITIVE..=f64::MAX;

/// the same for the rates between which a flow sends
pub(super) fn check_rates(min_rate: Rate, line_rate: Rate) {
    assert!(
        Rate(0) < line_rate && min_rate <= line_rate,
        "a flow sends at {min_rate:?} or more, and at {line_rate:?} or less"
    );
}
