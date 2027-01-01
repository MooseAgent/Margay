//! Bolt (Arslan et al., NSDI 2023), algorithm 2 of the paper: a switch with a queue tells the
//! sender at once, which takes a packet off its window. a flag that comes back with an ACK
//! adds one: every switch on the path had room for it. `program::bolt` is what the switches do.
//! the paper does not say whether senders pace. these do, their window over the base RTT:
//! switches take the flag back from most packets of a train

use super::congestion::{CongestionControl, Feedback, Progress, Start};
use crate::kernel::{Duration, Time};
use crate::model::Rate;
use crate::model::checks::{check_range, check_rate, check_wait};
use crate::model::port::Speed;
use crate::model::program::telemetry::TelemetryHeader;

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// of the NIC
    pub line_rate: Rate,
    pub base_rtt: Duration,
    /// in packets
    pub initial_window: u32,
}

/// what the header of a packet has for Bolt. a sender sets `first`, `last` and `inc`
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub struct Header {
    /// of the first window of a flow, which no other flow made room for
    pub first: bool,
    /// of the last window: an RTT from now its bytes leave room behind
    pub last: bool,
    /// the window may grow. a switch without room takes it back
    pub inc: bool,
    /// a switch has notified the sender about this packet, and no other shall
    pub dec: bool,
    /// in a notification: bytes the switch had queued for a link, and the speed of that
    pub congestion: Option<(u32, Speed)>,
}

impl TelemetryHeader for Header {}

#[derive(Clone, Debug)]
pub struct Bolt {
    config: Config,
    mss: u32,
    mtu: u32,
    /// cwnd in packets, 1 at least
    window: u32,
    rtt: Duration,
    /// last_dec_time
    decreased: Time,
    /// seq_no_at_last_ai: the window grows by a packet when this byte is acknowledged
    round: u64,
}

impl Bolt {
    #[track_caller]
    pub fn new(config: Config) -> Bolt {
        check_rate("line_rate", config.line_rate);
        check_wait("base_rtt", config.base_rtt);
        check_range("initial_window", config.initial_window, 1..=u32::MAX);
        Bolt {
            config,
            mss: 1,
            mtu: 1,
            window: config.initial_window,
            rtt: config.base_rtt,
            decreased: Time::ZERO,
            round: 0,
        }
    }

    /// of payload
    fn bytes(&self) -> u64 {
        u64::from(self.window) * u64::from(self.mss)
    }
}

impl CongestionControl for Bolt {
    type Telemetry = Header;

    fn start(&mut self, start: &Start) {
        (self.mss, self.mtu) = (start.mss, start.mtu);
    }

    fn stamp(&mut self, Progress { offset, size }: Progress) -> Header {
        Header {
            first: offset < self.bytes(),
            last: size - offset <= self.bytes(),
            inc: true,
            dec: false,
            congestion: None,
        }
    }

    fn on_ack(&mut self, ack: &Feedback<Header>) {
        self.rtt = ack.rtt;
        let mut more = u32::from(ack.telemetry.inc);
        if ack.acknowledged >= self.round {
            more += 1;
            self.round = ack.next;
        }
        self.window = self.window.saturating_add(more);
    }

    /// the flow drains its share of the queue, a packet at a time, within the RTT to the switch
    fn on_notification(&mut self, now: Time, left: Time, notification: &Header) {
        let Some((queue, speed)) = notification.congestion else {
            return;
        };
        let rate = Rate::per(self.bytes(), self.rtt).0 as f64;
        let share = (rate / Rate::of(speed).0 as f64).min(1.0);
        let packets = f64::from(queue) / f64::from(self.mss) * share;
        let pause = (now - left).as_ps() as f64 / packets;
        if (now - self.decreased).as_ps() as f64 >= pause {
            self.window = (self.window - 1).max(1);
            self.decreased = now;
        }
    }

    fn rate(&mut self, _: Time) -> Rate {
        let bytes = u64::from(self.window) * u64::from(self.mtu);
        Rate::per(bytes, self.config.base_rtt).min(self.config.line_rate)
    }

    fn window(&self) -> Option<u64> {
        Some(self.bytes())
    }
}
