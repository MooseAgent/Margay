//! what a configuration has to keep to. a value without a meaning is refused before the run, in
//! words that name its field. `track_caller`: the panic is at the line of the study

use super::classes::CLASSES;
use super::rate::Rate;
use crate::kernel::Duration;
use std::fmt::Debug;
use std::ops::{Range, RangeBounds, RangeInclusive};

/// of a transport: a full packet has payload, and is no longer than a packet can be
#[track_caller]
pub(super) fn check_sizes(mss: u32, header_size: u32) {
    assert!(mss > 0, "mss is 0, and a full packet has payload");
    assert!(
        mss.saturating_add(header_size) <= u16::MAX.into(),
        "mss is {mss} and header_size {header_size}, and a packet has 65,535 bytes at most"
    );
}

/// of a packet without payload. one without bytes would take no time
#[track_caller]
pub(super) fn check_control(name: &str, bytes: u32) {
    assert!(
        (1..=u16::MAX.into()).contains(&bytes),
        "{name} is {bytes}, and a packet has 1 to 65,535 bytes"
    );
}

#[track_caller]
pub(super) fn check_class(name: &str, class: u8) {
    assert!(
        usize::from(class) < CLASSES,
        "{name} is {class}, and the classes of a port are 0 to 31"
    );
}

#[track_caller]
pub(super) fn check_sorted<T: PartialOrd + Debug>(name: &str, thresholds: &[T]) {
    assert!(
        thresholds.is_sorted(),
        "{name} is {thresholds:?}, and each has to be as high as the one before it"
    );
}

/// of limits between traffic classes: what is above the last goes `thresholds.len()` after `first`
#[track_caller]
pub(super) fn check_thresholds<T: PartialOrd + Debug>(name: &str, thresholds: &[T], first: u8) {
    check_sorted(name, thresholds);
    let last = usize::from(first) + thresholds.len();
    assert!(
        last < CLASSES,
        "{name} leads from class {first} to {last}, and the classes of a port are 0 to 31"
    );
}

/// NaN is in no range
#[track_caller]
pub(super) fn check_range<T: PartialOrd + Debug>(
    name: &str,
    value: T,
    range: impl RangeBounds<T> + Debug,
) {
    assert!(
        range.contains(&value),
        "{name} is {value:?}, and has to be in {range:?}"
    );
}

pub(super) const SHARE: RangeInclusive<f64> = 0.0..=1.0;
pub(super) const NOT_NEGATIVE: Range<f64> = 0.0..f64::INFINITY;

#[track_caller]
pub(super) fn check_positive(name: &str, value: f64) {
    assert!(
        value > 0.0 && value.is_finite(),
        "{name} is {value:?}, and has to be above 0 and finite"
    );
}

/// of 2 fields, each with its name
#[track_caller]
pub(super) fn check_order<T: PartialOrd + Debug>(least: (&str, T), most: (&str, T)) {
    let ((name, value), (limit, at)) = (least, most);
    assert!(
        value <= at,
        "{name} is {value:?}, and has to be {limit} at most, which is {at:?}"
    );
}

#[track_caller]
pub(super) fn check_less<T: PartialOrd + Debug>(less: (&str, T), more: (&str, T)) {
    let ((name, value), (limit, at)) = (less, more);
    assert!(
        value < at,
        "{name} is {value:?}, and has to be less than {limit}, which is {at:?}"
    );
}

#[track_caller]
pub(super) fn check_rate(name: &str, rate: Rate) {
    assert!(rate.0 > 0, "{name} is 0, and has to be 1 bit/s at least");
}

/// between which a flow sends
#[track_caller]
pub(super) fn check_rates(min_rate: Rate, line_rate: Rate) {
    check_rate("line_rate", line_rate);
    check_order(("min_rate", min_rate), ("line_rate", line_rate));
}

/// a run has 106 of them, so that a few of these times after one another are still in it
pub(super) const DAY: Duration = Duration::from_s(86_400);

/// of a time that a timer waits. with 0 it would go off again and again at the same time
#[track_caller]
pub(super) fn check_wait(name: &str, time: Duration) {
    assert!(
        (Duration::from_ps(1)..=DAY).contains(&time),
        "{name} is {time}, and has to be from 1 ps to 1 day"
    );
}

/// the same in a constant, which cannot write numbers: `message` names the field and the range
#[track_caller]
pub(super) const fn check_const_wait(time: Duration, message: &str) {
    assert!(
        time.as_ps() > 0 && time.as_ps() <= DAY.as_ps(),
        "{}",
        message
    );
}

/// of one that can also be 0
#[track_caller]
pub(super) fn check_span(name: &str, time: Duration) {
    assert!(
        time <= DAY,
        "{name} is {time}, and has to be from 0 to 1 day"
    );
}

/// of a schedule of slots that starts over after all of them
#[track_caller]
pub(super) fn check_cycle(slots: (&str, u32), slot: (&str, Duration)) {
    let ((slots, count), (name, time)) = (slots, slot);
    check_wait(name, time);
    assert!(
        u128::from(time.as_ps()) * u128::from(count) <= DAY.as_ps().into(),
        "{slots} is {count} and {name} {time}, and all of them have to take 1 day at most"
    );
}
