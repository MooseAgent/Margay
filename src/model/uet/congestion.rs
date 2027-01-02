//! congestion control at the sender of a PDC, by a window of bytes in flight

use super::Path;
use crate::kernel::{Duration, Time};
use crate::model::Either;
use crate::model::program::Signal;
use crate::model::program::telemetry::TelemetryHeader;
use std::fmt::Debug;
use std::hash::Hash;

/// there is something to send, for the first time or after a time without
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

/// what an ACK or a NACK tells the sender
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Feedback<'a, T> {
    pub now: Time,
    /// that have arrived since the last ACK, which the receiver counts in units of 256, or of the
    /// packet that a NACK is for. headers included
    pub bytes: u64,
    /// in flight, without these
    pub in_flight: u64,
    /// the packet that caused it came with ECN-CE
    pub marked: bool,
    /// of that packet, if it is known which transmission of it has arrived
    pub rtt: Option<Duration>,
    /// of that packet
    pub path: Path,
    /// of the bottleneck on the way, where the program of the switches has one
    pub signal: Option<Signal>,
    /// what switches wrote into the header of that packet. none if it was a probe
    pub telemetry: Option<&'a T>,
}

impl<'a, T> Feedback<'a, T> {
    /// zero but for these: a test of an algorithm sets what it looks at
    pub fn new(now: Time, bytes: u64) -> Feedback<'a, T> {
        Feedback {
            now,
            bytes,
            in_flight: 0,
            marked: false,
            rtt: None,
            path: Path { port: 0, ev: 0 },
            signal: None,
            telemetry: None,
        }
    }
}

/// why a packet has to be sent again that arrived
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum NackCause {
    /// on the way a switch has cut it to its header
    Trimmed,
    /// the switch of the receiver has
    TrimmedLastHop {
        /// the receiver gives credit (RCCC), which is there for the last hop
        rccc: bool,
    },
}

/// of one PDC, cloned from the one that its `Uet` was made with. `Option` of one and `()` can do
/// without a window. what goes by the paths of a PDC, or by what others have found out, is a
/// `PathSelection`, which can hold a packet back as well
pub trait CongestionControl: Clone + Send {
    /// what a data packet collects on its way and its ACK or NACK brings back
    type Telemetry: Copy + Eq + Hash + Debug + Default + Send + TelemetryHeader;

    /// most bytes in flight, headers included. none: as many as there are. asked for after each of
    /// the calls below, as nothing else can change it
    fn window(&self) -> Option<u64>;

    /// before all others, and again after each time without something to send. an algorithm that
    /// holds another one passes it on
    fn start(&mut self, start: &Start);

    fn on_ack(&mut self, feedback: &Feedback<Self::Telemetry>);

    fn on_nack(&mut self, feedback: &Feedback<Self::Telemetry>, cause: NackCause);

    /// a packet of `bytes` is taken for lost
    fn on_loss(&mut self, now: Time, bytes: u64);
}

/// no congestion control
impl CongestionControl for () {
    type Telemetry = ();

    fn window(&self) -> Option<u64> {
        None
    }

    fn start(&mut self, _: &Start) {}

    fn on_ack(&mut self, _: &Feedback<()>) {}

    fn on_nack(&mut self, _: &Feedback<()>, _: NackCause) {}

    fn on_loss(&mut self, _: Time, _: u64) {}
}

/// with or without one
impl<C: CongestionControl> CongestionControl for Option<C> {
    type Telemetry = C::Telemetry;

    fn window(&self) -> Option<u64> {
        self.as_ref()?.window()
    }

    fn start(&mut self, start: &Start) {
        if let Some(control) = self {
            control.start(start);
        }
    }

    fn on_ack(&mut self, feedback: &Feedback<C::Telemetry>) {
        if let Some(control) = self {
            control.on_ack(feedback);
        }
    }

    fn on_nack(&mut self, feedback: &Feedback<C::Telemetry>, cause: NackCause) {
        if let Some(control) = self {
            control.on_nack(feedback, cause);
        }
    }

    fn on_loss(&mut self, now: Time, bytes: u64) {
        if let Some(control) = self {
            control.on_loss(now, bytes);
        }
    }
}

/// hosts of a network that differ in theirs
impl<A, B> CongestionControl for Either<A, B>
where
    A: CongestionControl,
    B: CongestionControl<Telemetry = A::Telemetry>,
{
    type Telemetry = A::Telemetry;

    fn window(&self) -> Option<u64> {
        match self {
            Either::First(control) => control.window(),
            Either::Second(control) => control.window(),
        }
    }

    fn start(&mut self, start: &Start) {
        match self {
            Either::First(control) => control.start(start),
            Either::Second(control) => control.start(start),
        }
    }

    fn on_ack(&mut self, feedback: &Feedback<A::Telemetry>) {
        match self {
            Either::First(control) => control.on_ack(feedback),
            Either::Second(control) => control.on_ack(feedback),
        }
    }

    fn on_nack(&mut self, feedback: &Feedback<A::Telemetry>, cause: NackCause) {
        match self {
            Either::First(control) => control.on_nack(feedback, cause),
            Either::Second(control) => control.on_nack(feedback, cause),
        }
    }

    fn on_loss(&mut self, now: Time, bytes: u64) {
        match self {
            Either::First(control) => control.on_loss(now, bytes),
            Either::Second(control) => control.on_loss(now, bytes),
        }
    }
}
