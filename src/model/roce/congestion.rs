//! congestion control that sets the rate of a flow, and its window if it has one

use crate::kernel::{Duration, Time};
use crate::model::Rate;
use crate::model::program::telemetry::TelemetryHeader;
use std::hash::Hash;

/// of a flow, before its first packet
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Start {
    pub now: Time,
    /// bytes of a full packet: of its payload, and of all of it
    pub mss: u32,
    pub mtu: u32,
}

impl Start {
    /// for a test of an algorithm
    pub fn new(now: Time, mss: u32, mtu: u32) -> Start {
        Start { now, mss, mtu }
    }
}

/// what an ACK tells the sender
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Feedback<'a, T> {
    pub now: Time,
    /// bytes acknowledged so far, and the next byte the flow will send
    pub acknowledged: u64,
    pub next: u64,
    /// a packet it acknowledges was marked CE
    pub marked: bool,
    /// from when the data packet left to now
    pub rtt: Duration,
    /// what switches wrote into the data packet
    pub telemetry: &'a T,
}

impl<'a, T> Feedback<'a, T> {
    /// zero but for these: a test of an algorithm sets what it looks at
    pub fn new(now: Time, telemetry: &'a T) -> Feedback<'a, T> {
        Feedback {
            now,
            acknowledged: 0,
            next: 0,
            marked: false,
            rtt: Duration::ZERO,
            telemetry,
        }
    }
}

/// of a flow, as a packet leaves
#[derive(Clone, Copy, Debug)]
pub struct Progress {
    /// first payload byte of the packet
    pub offset: u64,
    /// of the flow
    pub size: u64,
}

/// of one flow. an algorithm with timers works out what they did when it is next asked
pub trait CongestionControl: Clone + Send {
    /// what a data packet collects on its way and its ACK brings back
    type Telemetry: Clone + Hash + Default + Send + TelemetryHeader;

    /// before all others. an algorithm that holds another one passes it on
    fn start(&mut self, start: &Start);
    /// what a data packet leaves with
    #[inline(always)]
    fn stamp(&mut self, _: Progress) -> Self::Telemetry {
        Self::Telemetry::default()
    }
    fn on_ack(&mut self, feedback: &Feedback<Self::Telemetry>);
    /// a switch answers a packet that left at `left`, by `Header::notification`
    fn on_notification(&mut self, _now: Time, _left: Time, _notification: &Self::Telemetry) {}
    /// a NACK or a timeout sends the flow back
    fn on_loss(&mut self, _now: Time) {}
    fn rate(&mut self, now: Time) -> Rate;
    /// most bytes in flight. none for an algorithm that sets a rate alone
    fn window(&self) -> Option<u64>;
}

/// one rate for ever
#[derive(Clone, Copy, Debug)]
pub struct FixedRate(pub Rate);

impl CongestionControl for FixedRate {
    type Telemetry = ();

    fn start(&mut self, _: &Start) {}

    fn on_ack(&mut self, _: &Feedback<()>) {}

    fn rate(&mut self, _: Time) -> Rate {
        self.0
    }

    fn window(&self) -> Option<u64> {
        None
    }
}

/// the window of a rate-based algorithm that has one: what `rate` sends in a base RTT
/// (HPCC, section 3.2)
pub(super) fn window(rate: Rate, base_rtt: Option<Duration>) -> Option<u64> {
    base_rtt.map(|rtt| rate.bytes(rtt).max(1))
}
