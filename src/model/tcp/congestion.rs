//! congestion control: how cwnd grows on an ACK and where ssthresh goes on congestion.
//! the sender finds losses and recovers from them the same way for every algorithm

use super::Cause;
use super::bbr::Bbr;
use super::bbr3::Bbr3;
use super::cubic::{Cubic, LinuxCubic};
use super::lia::Lia;
use super::reno::{Increase, Reno};
use super::vegas::Vegas;
use crate::kernel::{Duration, Time};
use crate::model::Rate;
use crate::model::program::Signal;

/// of one flow, in bytes
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Window {
    pub cwnd: u64,
    pub ssthresh: u64,
}

/// an ACK of new data, with no loss recovery and no reduction under way
#[derive(Clone, Copy, Default, Debug)]
#[non_exhaustive]
pub struct Ack {
    pub now: Time,
    pub mss: u64,
    /// bytes it newly acknowledges. how many of them count is for the algorithm to say
    pub acked: u64,
    /// smoothed RTT (RFC 6298)
    pub srtt: Duration,
    /// of the segment it acknowledges
    pub rtt: Duration,
    /// ECE of the ACK: its segment came with CE, or a switch has set it
    pub ece: bool,
    /// of that segment's path
    pub signal: Option<Signal>,
}

/// one subflow of an MPTCP flow
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
#[non_exhaustive]
pub struct Subflow {
    /// cwnd in bytes, or ssthresh in fast recovery
    pub window: u64,
    /// smoothed RTT, zero before there is one
    pub srtt: Duration,
}

/// where loss recovery stands, in the names of Linux's `tcp_ca_state`
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
#[non_exhaustive]
pub enum CaState {
    #[default]
    Open,
    /// fast recovery
    Recovery,
    /// after an RTO
    Loss,
}

/// any ACK, under `Recovery::Rack`: what it says of the path, in bytes
#[derive(Clone, Copy, Default, Debug)]
#[non_exhaustive]
pub struct Delivery {
    pub now: Time,
    pub mss: u64,
    /// arrived, as this ACK is the first to say, and lost, as this ACK shows
    pub acked: u64,
    pub lost: u64,
    /// arrived so far
    pub delivered: u64,
    /// sent, and neither arrived nor lost: before this ACK, and after it
    pub prior_in_flight: u64,
    pub in_flight: u64,
    pub rtt: Duration,
    /// cwnd was all in use at some time in the last RTT
    pub cwnd_limited: bool,
    pub sample: Option<RateSample>,
    pub ca_state: CaState,
}

/// how fast segments arrived while the last of them was on its way
/// (draft-ietf-ccwg-bbr, section 4.1)
#[derive(Clone, Copy, Default, Debug)]
#[non_exhaustive]
pub struct RateSample {
    pub rate: Rate,
    /// `Delivery::delivered` when that segment left, and what has arrived since
    pub prior_delivered: u64,
    pub delivered: u64,
    /// in flight when it left, with it, and what has been lost since
    pub in_flight: u64,
    pub lost: u64,
    /// less was in flight than the path could take
    pub app_limited: bool,
}

/// a segment taken for lost under `Recovery::Rack`, in bytes
#[derive(Clone, Copy, Default, Debug)]
#[non_exhaustive]
pub struct LostSegment {
    pub now: Time,
    pub bytes: u64,
    /// in flight when it left, and what has been lost since: with it, both
    pub in_flight: u64,
    pub lost: u64,
    /// less was in flight than the path could take
    pub app_limited: bool,
    /// `Delivery::delivered` now
    pub delivered: u64,
    /// when it left
    pub sent: Time,
}

/// what an algorithm that models the path asks for
#[derive(Clone, Copy, Debug)]
pub struct Control {
    pub cwnd: u64,
    pub pacing_rate: Rate,
    /// less is in flight now than the path can take
    pub app_limited: bool,
}

/// one per flow, cloned from the one its `Tcp` was made with
pub trait CongestionControl: Clone + Send {
    /// flow `flow` starts. returns the pacing rate of an algorithm that sets one
    fn start(&mut self, _now: Time, _flow: u32, _window: &Window) -> Option<Rate> {
        None
    }

    /// a segment is lost
    fn on_loss(&mut self, _window: &Window, _lost: &LostSegment) {}

    /// false: `on_delivery` returns none, and the sender need not call it
    fn takes_deliveries(&self) -> bool {
        true
    }

    /// for an algorithm that sets cwnd and the pacing rate itself, whatever the state of
    /// the sender. if it does, there is no call of `on_ack`
    fn on_delivery(&mut self, _window: &Window, _delivery: &Delivery) -> Option<Control> {
        None
    }

    /// MPTCP: all subflows of the flow, before an ACK of this one is handled
    fn on_subflows(&mut self, _subflows: &[Subflow]) {}

    /// slow start and congestion avoidance
    fn on_ack(&mut self, window: &mut Window, ack: &Ack);

    /// congestion found by `cause`, with `flight` bytes sent and not acknowledged.
    /// returns ssthresh. for `Cause::Ecn` DCTCP sets the window instead, and the call
    /// only says that cwnd is reduced
    fn reduce(&mut self, cause: Cause, window: &Window, flight: u64, mss: u64) -> u64;

    /// the last reduction was for nothing: cwnd and ssthresh are again what they were. `before`:
    /// what the algorithm was
    fn undo(&mut self, _before: &Self) {}
}

/// the algorithms written here, so that hosts of one network may differ in theirs
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Algorithm {
    Reno(Reno),
    Cubic(Cubic),
    LinuxCubic(LinuxCubic),
    Bbr(Bbr),
    Bbr3(Bbr3),
    Vegas(Vegas),
    Lia(Lia),
}

impl Algorithm {
    /// RFC 5681 to the letter
    pub const RENO: Algorithm = Algorithm::Reno(Reno::new(Increase::PerAck, 1));
    /// RFC 6356
    pub const LIA: Algorithm = Algorithm::Lia(Lia::new());
}

impl CongestionControl for Algorithm {
    fn start(&mut self, now: Time, flow: u32, window: &Window) -> Option<Rate> {
        match self {
            Algorithm::Bbr(bbr) => bbr.start(now, flow, window),
            Algorithm::Bbr3(bbr) => bbr.start(now, flow, window),
            _ => None,
        }
    }

    fn on_loss(&mut self, window: &Window, lost: &LostSegment) {
        if let Algorithm::Bbr3(bbr) = self {
            bbr.on_loss(window, lost);
        }
    }

    #[inline(always)]
    fn takes_deliveries(&self) -> bool {
        matches!(self, Algorithm::Bbr(_) | Algorithm::Bbr3(_))
    }

    fn on_delivery(&mut self, window: &Window, delivery: &Delivery) -> Option<Control> {
        match self {
            Algorithm::Bbr(bbr) => bbr.on_delivery(window, delivery),
            Algorithm::Bbr3(bbr) => bbr.on_delivery(window, delivery),
            _ => None,
        }
    }

    fn on_subflows(&mut self, subflows: &[Subflow]) {
        if let Algorithm::Lia(lia) = self {
            lia.on_subflows(subflows);
        }
    }

    #[inline(always)]
    fn on_ack(&mut self, window: &mut Window, ack: &Ack) {
        match self {
            Algorithm::Lia(lia) => lia.on_ack(window, ack),
            Algorithm::Reno(reno) => reno.on_ack(window, ack),
            Algorithm::Cubic(cubic) => cubic.on_ack(window, ack),
            Algorithm::LinuxCubic(cubic) => cubic.on_ack(window, ack),
            Algorithm::Bbr(bbr) => bbr.on_ack(window, ack),
            Algorithm::Bbr3(bbr) => bbr.on_ack(window, ack),
            Algorithm::Vegas(vegas) => vegas.on_ack(window, ack),
        }
    }

    fn reduce(&mut self, cause: Cause, window: &Window, flight: u64, mss: u64) -> u64 {
        match self {
            Algorithm::Reno(reno) => reno.reduce(cause, window, flight, mss),
            Algorithm::Cubic(cubic) => cubic.reduce(cause, window, flight, mss),
            Algorithm::LinuxCubic(cubic) => cubic.reduce(cause, window, flight, mss),
            Algorithm::Bbr(bbr) => bbr.reduce(cause, window, flight, mss),
            Algorithm::Bbr3(bbr) => bbr.reduce(cause, window, flight, mss),
            Algorithm::Vegas(vegas) => vegas.reduce(cause, window, flight, mss),
            Algorithm::Lia(lia) => lia.reduce(cause, window, flight, mss),
        }
    }

    fn undo(&mut self, before: &Algorithm) {
        if let (Algorithm::Cubic(cubic), Algorithm::Cubic(before)) = (self, before) {
            cubic.undo(before);
        }
    }
}
