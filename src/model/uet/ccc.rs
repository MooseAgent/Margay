//! the congestion control of a PDC at its sender: a window, credit from the receiver (RCCC), or
//! both (UE 1.1, 3.6.12)

use super::Config;
use super::congestion::{CongestionControl, Feedback, NackCause, Start};
use super::rccc::Credit;
use crate::kernel::{Duration, Time};

/// a window that no PDC can fill, as good as none. larger ones are this
const ENDLESS: u64 = 1 << 62;

#[derive(Clone)]
pub(super) struct Ccc<C> {
    congestion: C,
    /// its window, which only what it is told can change
    window: u64,
    /// bytes that left and have not arrived, were not NACKed and are not taken for lost. below zero
    /// at times: the receiver rounds what it counts up to 256 bytes
    in_flight: i64,
    credit: Option<Credit>,
    /// nominal bytes of the packets to send, those to send again included
    backlog: u64,
    /// since when it has had a backlog and no credit, or since it asked again
    dry: Option<Time>,
    /// how often it asked again
    again: u32,
}

impl<C: CongestionControl> Ccc<C> {
    pub fn new(config: &Config, congestion: C) -> Ccc<C> {
        let credit = |rccc| Credit::new(rccc, config.packet());
        let mut ccc = Ccc {
            congestion,
            window: 0,
            in_flight: 0,
            credit: config.rccc.as_ref().map(credit),
            backlog: 0,
            dry: None,
            again: 0,
        };
        ccc.look();
        ccc
    }

    fn look(&mut self) {
        let window = self.congestion.window();
        self.window = window.map_or(ENDLESS, |window| window.min(ENDLESS));
    }

    pub fn congestion(&self) -> &C {
        &self.congestion
    }

    /// nothing is in flight: every transmission has left the window once, because it arrived, was
    /// NACKed or was taken for lost
    pub fn drained(&self) -> bool {
        (-255..=0).contains(&self.in_flight)
    }

    /// there is something to send again, after a time without
    pub fn restart(&mut self, config: &Config, now: Time) {
        self.again = 0;
        self.congestion.start(&Start {
            now,
            mss: config.mss,
            mtu: config.packet(),
        });
        self.look();
    }

    /// `bytes` more to send
    pub fn add(&mut self, bytes: u64) {
        self.backlog += bytes;
    }

    /// `bytes` need not be sent after all
    pub fn remove(&mut self, bytes: u64) {
        self.backlog -= bytes;
    }

    /// the window has room for one more packet
    fn has_room(&self, config: &Config) -> bool {
        self.window as i64 - self.in_flight >= config.packet().into()
    }

    pub fn can_send(&self, config: &Config) -> bool {
        self.backlog > 0
            && self.has_room(config)
            && self.credit.as_ref().is_none_or(Credit::has_some)
    }

    /// a packet of `bytes` leaves. whether it is to ask for an ACK, and its credit_target.
    /// `busy`: PDCs of the host with something to send
    #[inline(always)]
    pub fn on_send(&mut self, config: &Config, bytes: u64, busy: usize) -> (bool, u32) {
        self.backlog -= bytes;
        self.in_flight += bytes as i64;
        // the window is full, or too small for the receiver to ACK on its own account
        let mut ask = !self.has_room(config) || self.window < config.ack_gen_trigger.into();
        let Some(limits) = &config.rccc else {
            return (ask, 0);
        };
        let useful = self.useful(config);
        let Some(credit) = &mut self.credit else {
            return (ask, 0);
        };
        credit.spend(bytes);
        // uet-htsim's rule, which the standard lacks. the next packet may be a long time in
        // coming, and until then a receiver that waits for more bytes would not ACK this one
        ask |= !credit.has_some();
        (ask, credit.tell(limits, useful, busy))
    }

    /// the backlog as far as the window lets it go
    fn useful(&self, config: &Config) -> u64 {
        self.backlog.min(self.window + u64::from(config.packet()))
    }

    #[inline(always)]
    pub fn on_ack(&mut self, feedback: Feedback<C::Telemetry>) {
        let feedback = self.arrived(feedback);
        self.congestion.on_ack(&feedback);
        self.look();
        self.answered();
    }

    /// the caller adds the packet to the backlog, as after `on_loss`
    pub fn on_nack(&mut self, feedback: Feedback<C::Telemetry>, last_hop: bool) {
        let rccc = self.credit.is_some();
        let cause = match last_hop {
            true => NackCause::TrimmedLastHop { rccc },
            false => NackCause::Trimmed,
        };
        let feedback = self.arrived(feedback);
        self.congestion.on_nack(&feedback, cause);
        self.look();
        self.answered();
    }

    /// what `feedback` is about is no longer in flight
    #[inline(always)]
    fn arrived<'a>(&mut self, feedback: Feedback<'a, C::Telemetry>) -> Feedback<'a, C::Telemetry> {
        self.in_flight -= feedback.bytes as i64;
        Feedback {
            in_flight: self.in_flight.max(0) as u64,
            ..feedback
        }
    }

    pub fn on_loss(&mut self, now: Time, bytes: u64) {
        self.in_flight -= bytes as i64;
        self.congestion.on_loss(now, bytes);
        self.look();
        self.answered();
    }

    /// a packet of `bytes` that was taken for lost has arrived, before it was sent again. the ACK
    /// counts it too, and takes it out of what is in flight a second time
    pub fn on_spurious_loss(&mut self, bytes: u64) {
        self.in_flight += bytes as i64;
    }

    fn answered(&mut self) {
        if let Some(credit) = &mut self.credit {
            credit.answered();
        }
    }

    pub fn on_credit(&mut self, given: u32) {
        if let Some(credit) = &mut self.credit {
            credit.receive(given);
        }
    }

    /// credit_target for a Credit Request CP: there is no credit, and the receiver does not
    /// know how much is wanted, or has given none until `ask_again`
    pub fn ask(&mut self, config: &Config, now: Time, rto: Duration, busy: usize) -> Option<u32> {
        let (credit, limits) = self.credit.as_ref().zip(config.rccc.as_ref())?;
        if self.backlog == 0 || credit.has_some() {
            self.dry = None;
            return None;
        }
        let (useful, again) = (self.useful(config), self.ask_again(rto));
        let credit = self.credit.as_mut()?;
        let news = credit.ask(limits, useful, busy);
        if again.is_some_and(|at| now < at) {
            return news;
        }
        self.dry = Some(now);
        if again.is_none() {
            return news;
        }
        self.again += 1;
        Some(credit.tell(limits, useful, busy))
    }

    /// when `ask` gives a credit_target although it is no news. the standard has an RTO for
    /// this (3.6.14.3). it doubles each time, or a large incast fills the receiver's link with
    /// requests
    pub fn ask_again(&self, rto: Duration) -> Option<Time> {
        Some(self.dry? + rto.times(1 << self.again.min(16)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Speed;
    use crate::model::presets::uet_htsim_65ea315::{nscc, uet};
    use crate::model::uet::Nscc;

    /// 1.5 BDP of 100 Gb/s and 12 µs are 225,000 bytes, and a packet has 4,150
    #[test]
    fn a_full_window_stops_the_sender() {
        let speed = Speed::gbps(100);
        let config = uet(speed, 1 << 20);
        let nscc = Nscc::new(nscc(speed, Duration::from_us(12), true));
        let mut ccc = Ccc::new(&config, nscc);
        ccc.add(1 << 20);
        let asks: Vec<bool> = std::iter::from_fn(|| {
            let may = ccc.can_send(&config);
            may.then(|| ccc.on_send(&config, config.packet().into(), 1).0)
        })
        .collect();
        // 225,000 / 4,150, rounded down. only the last one asks for an ACK
        assert_eq!(asks.len(), 54);
        assert_eq!(asks.iter().position(|ask| *ask), Some(53));
        let mut ccc = Ccc::new(&config, ());
        ccc.add(1 << 20);
        let sent = std::iter::from_fn(|| {
            let may = ccc.can_send(&config);
            may.then(|| ccc.on_send(&config, 1 << 12, 1))
        });
        assert!(sent.map(|(ask, _)| ask).eq([false; 256]));
    }
}
