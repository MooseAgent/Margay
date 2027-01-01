//! the congestion control of a PDC at its sender: NSCC, RCCC or both (UE 1.1, 3.6.12)

use super::Config;
use super::nscc::{Nack, Nscc};
use super::rccc::Credit;
use crate::kernel::{Duration, Time};

#[derive(Clone)]
pub(super) struct Ccc {
    nscc: Option<Nscc>,
    /// prototype: as it was when it stopped, and when
    stopped: Option<(Option<Nscc>, Time)>,
    credit: Option<Credit>,
    /// nominal bytes of the packets to send, those to send again included
    backlog: u64,
    /// since when it has had a backlog and no credit, or since it asked again
    dry: Option<Time>,
    /// how often it asked again
    again: u32,
}

impl Ccc {
    pub fn new(config: &Config, now: Time) -> Ccc {
        Ccc {
            nscc: (config.nscc.as_ref()).map(|nscc| Nscc::new(nscc, now)),
            stopped: None,
            credit: config.rccc.as_ref().map(Credit::new),
            backlog: 0,
            dry: None,
            again: 0,
        }
    }

    /// of NSCC
    pub fn cwnd(&self) -> Option<u64> {
        Some(self.nscc.as_ref()?.cwnd())
    }

    /// of NSCC. nothing is in flight: every transmission has left the window once, because
    /// it arrived, was NACKed or was taken for lost. the receiver rounds what it counts up
    pub fn drained(&self) -> bool {
        (self.nscc.as_ref()).is_none_or(|nscc| (-255..=0).contains(&nscc.inflight()))
    }

    /// prototype: sends nothing until `go_on`
    pub fn stop(&mut self, now: Time) {
        self.stopped = Some((self.nscc.clone(), now));
    }

    pub fn go_on(&mut self, now: Time) {
        if let Some((Some(before), at)) = self.stopped.take()
            && let Some(nscc) = &mut self.nscc
        {
            nscc.go_on(before, now - at);
        }
    }

    /// there is something to send again, after a time without
    pub fn restart(&mut self) {
        self.again = 0;
        if let Some(nscc) = &mut self.nscc {
            nscc.restart();
        }
    }

    /// `bytes` more to send
    pub fn add(&mut self, bytes: u64) {
        self.backlog += bytes;
    }

    /// `bytes` need not be sent after all
    pub fn remove(&mut self, bytes: u64) {
        self.backlog -= bytes;
    }

    pub fn can_send(&self, config: &Config) -> bool {
        let window = self.nscc.as_ref().zip(config.nscc.as_ref());
        self.stopped.is_none()
            && self.backlog > 0
            && window.is_none_or(|(nscc, config)| nscc.can_send(config))
            && self.credit.as_ref().is_none_or(Credit::has_some)
    }

    /// a packet of `bytes` leaves. whether it is to ask for an ACK, and its credit_target.
    /// `busy`: PDCs of the host with something to send
    #[inline(always)]
    pub fn on_send(&mut self, config: &Config, bytes: u64, busy: usize) -> (bool, u32) {
        self.backlog -= bytes;
        let mut ask = false;
        if let Some((nscc, limits)) = self.nscc.as_mut().zip(config.nscc.as_ref()) {
            nscc.on_send(bytes);
            ask = nscc.ack_request(limits, config.ack_gen_trigger.into());
        }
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
        let window = self.nscc.as_ref().zip(config.nscc.as_ref());
        window.map_or(self.backlog, |(nscc, config)| {
            self.backlog.min(nscc.cwnd() + config.mtu)
        })
    }

    pub fn on_ack(
        &mut self,
        config: &Config,
        now: Time,
        newly_rcvd_bytes: u64,
        marked: bool,
        rtt: Option<Duration>,
    ) {
        if let Some((nscc, config)) = self.nscc.as_mut().zip(config.nscc.as_ref()) {
            nscc.on_ack(config, now, newly_rcvd_bytes, marked, rtt);
        }
        self.answered();
    }

    /// the caller adds the packet to the backlog, as after `on_inferred_loss`
    pub fn on_nack(
        &mut self,
        config: &Config,
        now: Time,
        bytes: u64,
        rtt: Option<Duration>,
        last_hop: bool,
    ) {
        let rccc = self.credit.is_some();
        if let Some((nscc, config)) = self.nscc.as_mut().zip(config.nscc.as_ref()) {
            let cause = match last_hop {
                true => Nack::TrimmedLastHop { rccc },
                false => Nack::Trimmed,
            };
            nscc.on_nack(config, now, bytes, rtt, cause);
        }
        self.answered();
    }

    pub fn on_inferred_loss(&mut self, config: &Config, bytes: u64) {
        if let Some((nscc, config)) = self.nscc.as_mut().zip(config.nscc.as_ref()) {
            nscc.on_inferred_loss(config, bytes);
        }
        self.answered();
    }

    pub fn on_spurious_loss(&mut self, bytes: u64) {
        if let Some(nscc) = &mut self.nscc {
            nscc.on_spurious_loss(bytes);
        }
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
