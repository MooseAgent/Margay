//! NSCC, network signal-based congestion control (UE 1.1, 3.6.13): the sender's side.
//! one window for all the paths a flow is sprayed on. ECN says what the queue is
//! becoming and delay what it was: both low, the window grows, both high, it shrinks.
//! whole numbers throughout, where the pseudocode has floating point of no set precision.
//! not written: the receiver's window penalty (3.6.13.2), delay from CSIG (3.6.13.10)

use crate::kernel::{Duration, Time};
use crate::model::Speed;

/// parts per million
const PPM: u128 = 1_000_000;

/// Table 3-97. `presets::ue_1_1::nscc` gives its defaults for a network
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    /// nominal size of a full packet, in bytes
    pub mtu: u64,
    /// config_base_rtt: the RTT of a full packet on the longest path with nothing queued
    pub base_rtt: Duration,
    /// of the sender's link: the window's bound follows the base RTT at this speed
    pub speed: Speed,
    /// bound on cwnd while the base RTT is `base_rtt`, in bytes. never below `mtu`
    pub max_wnd: u64,
    pub target_qdelay: Duration,
    /// an average delay above this starts quick adapt without a loss
    pub qa_threshold: Duration,
    /// in parts per million, as are `max_md_jump` and `fi_scale`
    pub gamma: u32,
    /// the least a multiplicative decrease leaves of cwnd
    pub max_md_jump: u32,
    /// fair increase: bytes, before the division by cwnd
    pub fi: u64,
    /// fast increase, per byte received
    pub fi_scale: u32,
    /// bytes added once per `adjust_period`
    pub eta: u64,
    /// proportional increase per byte received and second of delay below target: bytes,
    /// before the division by cwnd
    pub alpha: u64,
    /// accumulated changes are applied once this many bytes are received
    pub adjust_bytes: u64,
    /// or after this long
    pub adjust_period: Duration,
    /// quick adapt runs when less than `max_wnd >> qa_gate` arrived in the last interval
    pub qa_gate: u32,
    pub quick_adapt: bool,
    /// the "delay ~= 0" of fast increase: below this
    pub fast_increase_below: Duration,
    /// the average delay is left to the implementation. this is uet-htsim's: an EWMA
    /// with this gain in parts per million
    pub delay_gain: u32,
    /// in it a sample above target on a packet without ECN-CE counts as this share of
    /// the base RTT, in parts per million: the queue it waited in has drained since
    pub drained_delay: u32,
    /// an ACK whose RTT is not valid still moves the window, with the average delay for
    /// its own: uet-htsim's rule. the standard lets it change `inflight` only
    pub average_for_invalid: bool,
}

/// a NACK's cause, as far as NSCC tells causes apart
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub(super) enum Nack {
    Trimmed,
    /// no congestion response if RCCC is on too: it handles the last hop
    TrimmedLastHop {
        rccc: bool,
    },
    Other,
}

/// Table 3-98
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Nscc {
    cwnd: u64,
    /// below zero at times: the receiver rounds what it counts up to 256 bytes
    inflight: i64,
    base_rtt: Duration,
    max_wnd: u64,
    /// arrived since quick adapt last looked
    achieved_bytes: u64,
    /// arrived since changes were last applied
    received_bytes: u64,
    fi_count: u64,
    trigger_qa: bool,
    /// `None` until the first ACK or NACK
    qa_endtime: Option<Time>,
    bytes_to_ignore: u64,
    bytes_ignored: u64,
    /// window increase not yet applied: bytes times bytes
    inc_bytes: u128,
    last_adjust_time: Time,
    increase_mode: bool,
    last_dec_time: Time,
    avg_delay: Duration,
}

impl Nscc {
    pub fn new(config: &Config, now: Time) -> Nscc {
        let max_wnd = config.max_wnd.max(config.mtu);
        Nscc {
            cwnd: max_wnd,
            inflight: 0,
            base_rtt: config.base_rtt,
            max_wnd,
            achieved_bytes: 0,
            received_bytes: 0,
            fi_count: 0,
            trigger_qa: false,
            qa_endtime: None,
            bytes_to_ignore: 0,
            bytes_ignored: 0,
            inc_bytes: 0,
            last_adjust_time: now,
            increase_mode: false,
            last_dec_time: now,
            avg_delay: Duration::ZERO,
        }
    }

    pub fn cwnd(&self) -> u64 {
        self.cwnd
    }

    /// prototype: as it was `time` ago, but for what is in flight
    pub fn go_on(&mut self, before: Nscc, time: Duration) {
        let inflight = self.inflight;
        *self = Nscc {
            inflight,
            last_adjust_time: before.last_adjust_time + time,
            last_dec_time: before.last_dec_time + time,
            qa_endtime: before.qa_endtime.map(|at| at + time),
            ..before
        };
    }

    pub fn inflight(&self) -> i64 {
        self.inflight
    }

    pub fn can_send(&self, config: &Config) -> bool {
        self.inflight + config.mtu as i64 <= self.cwnd as i64
    }

    /// the packet just counted by `on_send` should ask for an ACK: the window is full,
    /// or too small for the receiver's `ack_gen_trigger` bytes to arrive without one
    pub fn ack_request(&self, config: &Config, ack_gen_trigger: u64) -> bool {
        (self.cwnd as i64 - self.inflight) < config.mtu as i64 || self.cwnd < ack_gen_trigger
    }

    pub fn on_send(&mut self, bytes: u64) {
        self.inflight += bytes as i64;
    }

    /// an ACK that says `newly_rcvd_bytes` more have arrived. `marked`: the packet it
    /// acknowledges arrived with ECN-CE. `rtt`: its RTT less the receiver's service
    /// time, if the ACK can be matched to one transmission (3.6.13.1)
    pub fn on_ack(
        &mut self,
        config: &Config,
        now: Time,
        newly_rcvd_bytes: u64,
        marked: bool,
        rtt: Option<Duration>,
    ) {
        self.inflight -= newly_rcvd_bytes as i64;
        self.bytes_ignored += newly_rcvd_bytes;
        self.received_bytes += newly_rcvd_bytes;
        self.achieved_bytes += newly_rcvd_bytes;
        let delay = match rtt {
            Some(rtt) => {
                self.update_base_rtt(config, rtt);
                let delay = rtt - self.base_rtt;
                self.update_delay(config, delay, marked);
                delay
            }
            None if config.average_for_invalid => self.avg_delay,
            None => return,
        };
        if self.quick_adapt(config, now, false, marked, delay) {
            return;
        }
        match (marked, delay >= config.target_qdelay) {
            (false, true) => self.inc_bytes += u128::from(config.fi) * u128::from(newly_rcvd_bytes),
            (false, false) => self.proportional_increase(config, newly_rcvd_bytes, delay),
            (true, true) => self.multiplicative_decrease(config, now),
            // congestion to come, not yet here: often one path, which spraying moves off
            (true, false) => {}
        }
        if now - self.last_adjust_time >= config.adjust_period
            || self.received_bytes > config.adjust_bytes
        {
            self.fulfill_adjustment(config, now);
        }
    }

    /// a NACK for a packet of `bytes`. `rtt` as for `on_ack`
    pub fn on_nack(
        &mut self,
        config: &Config,
        now: Time,
        bytes: u64,
        rtt: Option<Duration>,
        cause: Nack,
    ) {
        self.inflight -= bytes as i64;
        if let Some(rtt) = rtt {
            self.update_base_rtt(config, rtt);
        }
        if cause == Nack::Other {
            return;
        }
        // a trimmed packet waited about as long as a full queue takes to drain
        self.update_delay(config, config.base_rtt, true);
        self.bytes_ignored += bytes;
        if cause == (Nack::TrimmedLastHop { rccc: true }) {
            return;
        }
        self.trigger_qa = true;
        if !self.quick_adapt(config, now, true, true, Duration::ZERO) {
            self.cwnd = self.cwnd.saturating_sub(bytes).max(config.mtu);
        }
    }

    /// a packet of `bytes` timed out, or the SACKs say it is lost
    pub fn on_inferred_loss(&mut self, config: &Config, bytes: u64) {
        self.cwnd = self.cwnd.saturating_sub(bytes).max(config.mtu);
        self.bytes_ignored += bytes;
        self.inflight -= bytes as i64;
    }

    /// a packet of `bytes` counted by `on_inferred_loss` has arrived after all, before it
    /// was sent again: `on_ack` takes it out of what is in flight a second time
    pub fn on_spurious_loss(&mut self, bytes: u64) {
        self.inflight += bytes as i64;
    }

    /// there is something to send again. what arrived while there was not says nothing of
    /// the path, so quick adapt starts over. the standard has no rule for this
    pub fn restart(&mut self) {
        self.achieved_bytes = 0;
        self.qa_endtime = None;
        self.trigger_qa = false;
    }

    fn update_base_rtt(&mut self, config: &Config, rtt: Duration) {
        if self.base_rtt > rtt {
            self.base_rtt = rtt;
            let max_wnd = config.speed.bytes(rtt * 3) / 2;
            // the standard has no floor here, and a window below a packet sends nothing
            self.max_wnd = max_wnd.max(config.mtu);
        }
    }

    fn update_delay(&mut self, config: &Config, delay: Duration, marked: bool) {
        let sample = match !marked && delay > config.target_qdelay {
            true => u128::from(self.base_rtt.as_ps()) * u128::from(config.drained_delay) / PPM,
            false => u128::from(delay.as_ps()),
        };
        let gain = u128::from(config.delay_gain);
        let average = (gain * sample + (PPM - gain) * u128::from(self.avg_delay.as_ps())) / PPM;
        self.avg_delay = Duration::from_ps(average as u64);
    }

    /// sets cwnd to what arrived in the last interval, after a loss or a long delay:
    /// that much the path to the receiver carries. at most once per base RTT plus
    /// target, and the marks of what was in flight before are then ignored.
    /// true: it ran, or this ACK is one of those to ignore
    fn quick_adapt(
        &mut self,
        config: &Config,
        now: Time,
        is_loss: bool,
        marked: bool,
        delay: Duration,
    ) -> bool {
        if !config.quick_adapt {
            return false;
        }
        let mut done_or_ignore = false;
        if self.bytes_ignored < self.bytes_to_ignore && marked {
            done_or_ignore = true;
        } else if self.qa_endtime.is_none_or(|end| now >= end) {
            if self.qa_endtime.is_some()
                && (self.trigger_qa || is_loss || delay > config.qa_threshold)
                && self.achieved_bytes < self.max_wnd >> config.qa_gate
            {
                self.cwnd = self.achieved_bytes.max(config.mtu);
                self.bytes_to_ignore = self.inflight.max(0) as u64;
                self.bytes_ignored = 0;
                self.trigger_qa = false;
                done_or_ignore = true;
            }
            self.achieved_bytes = 0;
            self.qa_endtime = Some(now + self.base_rtt + config.target_qdelay);
        }
        if done_or_ignore {
            self.inc_bytes = 0;
            self.received_bytes = 0;
        }
        done_or_ignore
    }

    fn proportional_increase(&mut self, config: &Config, newly_rcvd_bytes: u64, delay: Duration) {
        self.fast_increase(config, newly_rcvd_bytes, delay);
        if self.increase_mode {
            return;
        }
        let below = (config.target_qdelay - delay).as_ps();
        self.inc_bytes +=
            u128::from(config.alpha) * u128::from(newly_rcvd_bytes) * u128::from(below)
                / 1_000_000_000_000;
    }

    /// once a window's worth has arrived with no delay at all, cwnd grows by a share
    /// of every byte that arrives, until an ACK shows delay
    fn fast_increase(&mut self, config: &Config, newly_rcvd_bytes: u64, delay: Duration) {
        if delay < config.fast_increase_below {
            self.fi_count += newly_rcvd_bytes;
            if self.fi_count > self.cwnd || self.increase_mode {
                let more = u128::from(newly_rcvd_bytes) * u128::from(config.fi_scale) / PPM;
                self.cwnd = (self.cwnd + more as u64).min(self.max_wnd);
                self.increase_mode = true;
                return;
            }
        } else {
            self.fi_count = 0;
        }
        self.increase_mode = false;
    }

    /// by the share of the average delay that is above target, times gamma: at most
    /// once per base RTT
    fn multiplicative_decrease(&mut self, config: &Config, now: Time) {
        self.increase_mode = false;
        self.fi_count = 0;
        let (average, target) = (self.avg_delay.as_ps(), config.target_qdelay.as_ps());
        if average > target && now - self.last_dec_time > self.base_rtt {
            let over =
                u128::from(config.gamma) * u128::from(average - target) / u128::from(average);
            let keep = (PPM - over.min(PPM)).max(u128::from(config.max_md_jump));
            self.cwnd = ((u128::from(self.cwnd) * keep / PPM) as u64).max(config.mtu);
            self.last_dec_time = now;
        }
    }

    fn fulfill_adjustment(&mut self, config: &Config, now: Time) {
        self.cwnd += (self.inc_bytes / u128::from(self.cwnd)) as u64;
        if now - self.last_adjust_time >= config.adjust_period {
            self.last_adjust_time = now;
            self.cwnd += config.eta;
        }
        self.cwnd = self.cwnd.min(self.max_wnd);
        self.inc_bytes = 0;
        self.received_bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::presets::ue_1_1;

    const MTU: u64 = 4_000;
    const BASE: Duration = Duration::from_us(12);

    /// 100 Gb/s and a base RTT of 12 µs, the network the standard's constants are given
    /// for: a BDP of 150,000 bytes, a window of at most 225,000, a target of 9 µs
    fn config() -> Config {
        ue_1_1::nscc(Speed::gbps(100), BASE, MTU as u32, true)
    }

    fn us(us: u64) -> Time {
        Time::ZERO + Duration::from_us(us)
    }

    /// a flow that sent 50 packets and took 25 of them for lost: a window of 125,000
    fn halved(config: &Config) -> Nscc {
        let mut nscc = Nscc::new(config, Time::ZERO);
        for _ in 0..50 {
            nscc.on_send(MTU);
        }
        for _ in 0..25 {
            nscc.on_inferred_loss(config, MTU);
        }
        assert_eq!((nscc.cwnd(), nscc.inflight()), (125_000, 100_000));
        nscc
    }

    #[test]
    fn the_defaults_are_those_of_table_3_97() {
        let config = config();
        assert_eq!(config.max_wnd, 225_000);
        assert_eq!(config.target_qdelay, Duration::from_us(9));
        assert_eq!(
            (config.fi, config.eta, config.fi_scale),
            (20_000, 600, 250_000)
        );
        // 4 MTU / 12 µs, per second
        assert_eq!(config.alpha, 4 * MTU * 1_000_000 / 12);
        assert_eq!((config.adjust_bytes, config.adjust_period), (32_000, BASE));
        // at 400 Gb/s and 20 µs the BDP is 1,000,000: scaling_a is 20 / 3
        let large = ue_1_1::nscc(Speed::gbps(400), Duration::from_us(20), 4_000, false);
        assert_eq!(large.max_wnd, 1_500_000);
        assert_eq!(large.target_qdelay, Duration::from_us(20));
        assert_eq!(large.qa_threshold, Duration::from_us(80));
        assert_eq!(
            (large.fi, large.eta, large.fi_scale),
            (133_333, 4_000, 1_666_666)
        );
    }

    #[test]
    fn a_full_window_stops_the_sender() {
        let config = config();
        let mut nscc = Nscc::new(&config, Time::ZERO);
        let mut sent = 0;
        while nscc.can_send(&config) {
            nscc.on_send(MTU);
            sent += 1;
        }
        // 225,000 / 4,000, rounded down
        assert_eq!(sent, 56);
        assert!(nscc.ack_request(&config, 16_384));
    }

    /// a packet of a byte over short cables has an RTT of 100 ns, in which the link carries
    /// 1,250 bytes. a full packet may go all the same, and the next once it is acknowledged
    #[test]
    fn a_window_holds_a_packet_however_short_the_rtt() {
        let config = config();
        let mut nscc = Nscc::new(&config, Time::ZERO);
        let mut now = Time::ZERO;
        for bytes in std::iter::once(65).chain([MTU; 20]) {
            assert!(nscc.can_send(&config));
            nscc.on_send(bytes);
            now = now + Duration::from_ns(100);
            nscc.on_ack(&config, now, bytes, false, Some(Duration::from_ns(100)));
        }
        assert_eq!(nscc.base_rtt, Duration::from_ns(100));
        assert_eq!(nscc.cwnd(), MTU);
    }

    /// no mark, delay of 3 µs below a target of 9: each ACK of 4,000 bytes adds
    /// alpha x 4,000 x 6 µs = 4 x 4,000 x 4,000 x 6 / 12 = 32,000,000 to inc_bytes. the
    /// ninth takes the bytes received past 8 MTU: cwnd grows by 9 x 32,000,000 /
    /// 125,000 = 2,304, less one byte of rounding
    #[test]
    fn below_target_the_window_grows_with_the_distance() {
        let config = config();
        let mut nscc = halved(&config);
        let rtt = Some(BASE + Duration::from_us(3));
        for ack in 1..=9 {
            assert_eq!(nscc.cwnd(), 125_000, "before ACK {ack}");
            nscc.on_ack(&config, us(1), MTU, false, rtt);
        }
        assert_eq!(nscc.cwnd(), 125_000 + 2_303);
        // at the target the distance is nothing: fair increase, 5 MTU x 4,000 an ACK.
        // the period of 12 µs has passed, so the first ACK takes its own 80,000,000 /
        // 127,303 = 628 at once, and eta, 600
        let rtt = Some(BASE + Duration::from_us(9));
        nscc.on_ack(&config, us(13), MTU, false, rtt);
        assert_eq!(nscc.cwnd(), 127_303 + 628 + 600);
        // then again after 9 ACKs: 9 x 80,000,000 / 128,531 = 5,601
        for _ in 0..9 {
            assert_eq!(nscc.cwnd(), 128_531);
            nscc.on_ack(&config, us(13), MTU, false, rtt);
        }
        assert_eq!(nscc.cwnd(), 128_531 + 5_601);
    }

    /// marked and above target: cwnd shrinks by gamma times the share of the average
    /// delay above target, once per base RTT, and to no less than half
    #[test]
    fn above_target_the_window_shrinks_by_the_excess() {
        let config = config();
        let mut nscc = Nscc::new(&config, Time::ZERO);
        let rtt = Some(BASE + Duration::from_us(18));
        let (mut now, mut cuts) = (us(100), Vec::new());
        for _ in 0..2_000 {
            now = now + Duration::from_ns(100);
            let (before, average) = (nscc.cwnd(), nscc.avg_delay);
            nscc.on_ack(&config, now, MTU, true, rtt);
            if nscc.cwnd() < before {
                // the average the cut saw has this ACK's sample in it
                let seen = (average.as_ps() as f64) * 0.9875 + 18e6 * 0.0125;
                cuts.push((now, before, nscc.cwnd(), seen));
            }
        }
        assert!(cuts.len() > 5, "{}", cuts.len());
        for pair in cuts.windows(2) {
            assert!(pair[1].0 - pair[0].0 > BASE);
        }
        for (_, before, after, average) in cuts {
            assert!(average > 9e6);
            let keep = (1.0 - 0.8 * (average - 9e6) / average).max(0.5);
            let expected = (before as f64 * keep).max(MTU as f64);
            assert!(
                (after as f64 - expected).abs() <= 2.0,
                "{after} for {expected}"
            );
        }
        // an average of 18 µs is twice the target: 1 - 0.8 / 2 = 0.6 of the window each
        // time, until one packet is left, and eta once a period
        assert!(nscc.cwnd() <= MTU + config.eta, "{}", nscc.cwnd());
        // a delay of 900 µs: the first ACK puts the average at 900 / 80 = 11.25 µs, and
        // the window at 1 - 0.8 x 2.25 / 11.25 = 0.84. a base RTT later the average is
        // far above target, the share would be near 0.2, and half is kept
        let mut far = Nscc::new(&config, Time::ZERO);
        let rtt = Some(BASE + Duration::from_us(900));
        let mut cuts = Vec::new();
        for ack in 0..200 {
            let before = far.cwnd();
            far.on_ack(
                &config,
                us(100) + Duration::from_ns(100) * ack,
                0,
                true,
                rtt,
            );
            if far.cwnd() < before {
                cuts.push((before, far.cwnd()));
            }
        }
        // eta comes with the first cut, a period after the start, and once before the second
        assert_eq!(
            cuts,
            [(225_000, 189_000 + 600), (189_600 + 600, 190_200 / 2)]
        );
    }

    /// a trimmed packet arms quick adapt. a base RTT and a target later the window is set
    /// to what arrived meanwhile, if that is under an eighth of the largest window, and
    /// the marks of what was in flight then are passed over
    #[test]
    fn quick_adapt_sets_the_window_to_what_arrived() {
        let config = config();
        let mut nscc = Nscc::new(&config, Time::ZERO);
        for _ in 0..50 {
            nscc.on_send(MTU);
        }
        let rtt = Some(BASE + Duration::from_us(30));
        nscc.on_nack(&config, us(100), MTU, rtt, Nack::Trimmed);
        // the first NACK only starts the interval: one packet off the window
        assert_eq!((nscc.cwnd(), nscc.inflight()), (221_000, 196_000));
        for _ in 0..5 {
            nscc.on_ack(&config, us(110), MTU, true, rtt);
        }
        // marked, but the average delay is still low: no decrease, and eta for the period
        assert_eq!(nscc.cwnd(), 221_600);
        // 12 + 9 µs after the NACK. 6 ACKs make 24,000 bytes, under 225,000 / 8
        nscc.on_ack(&config, us(121), MTU, true, rtt);
        assert_eq!((nscc.cwnd(), nscc.inflight()), (24_000, 172_000));
        // 172,000 bytes were in flight: their marks do not shrink the window
        let mut later = us(200);
        for _ in 0..42 {
            later = later + Duration::from_us(1);
            nscc.on_ack(&config, later, MTU, true, rtt);
            assert_eq!(nscc.cwnd(), 24_000);
        }
        for _ in 0..200 {
            later = later + Duration::from_us(1);
            nscc.on_ack(&config, later, MTU, true, rtt);
        }
        assert!(nscc.cwnd() < 24_000);
    }

    #[test]
    fn quick_adapt_leaves_a_window_that_delivers() {
        let config = config();
        let mut nscc = Nscc::new(&config, Time::ZERO);
        let rtt = Some(BASE + Duration::from_us(1));
        nscc.on_nack(&config, us(100), MTU, rtt, Nack::Trimmed);
        // one packet arrived in the interval: a window of one packet
        nscc.on_ack(&config, us(121), MTU, false, rtt);
        assert_eq!(nscc.cwnd(), 4_000);
        // 9 ACKs make 36,000 bytes, over 225,000 / 8 = 28,125: the path delivers
        let mut nscc = Nscc::new(&config, Time::ZERO);
        nscc.on_nack(&config, us(100), MTU, rtt, Nack::Trimmed);
        for _ in 0..8 {
            nscc.on_ack(&config, us(120), MTU, false, rtt);
        }
        nscc.on_ack(&config, us(121), MTU, false, rtt);
        assert!(nscc.cwnd() > 200_000, "{}", nscc.cwnd());
    }

    /// what a NACK takes from the window by its cause (3.6.13.5, OnNACK)
    #[test]
    fn a_nack_counts_by_its_cause() {
        let config = config();
        let after = |cause| {
            let mut nscc = Nscc::new(&config, Time::ZERO);
            nscc.on_send(MTU);
            nscc.on_nack(&config, us(50), MTU, None, cause);
            (
                nscc.cwnd(),
                nscc.inflight(),
                nscc.avg_delay > Duration::ZERO,
            )
        };
        assert_eq!(after(Nack::Trimmed), (221_000, 0, true));
        assert_eq!(
            after(Nack::TrimmedLastHop { rccc: false }),
            (221_000, 0, true)
        );
        assert_eq!(
            after(Nack::TrimmedLastHop { rccc: true }),
            (225_000, 0, true)
        );
        assert_eq!(after(Nack::Other), (225_000, 0, false));
    }

    /// once a window's worth has arrived with no delay, every byte that arrives adds a
    /// quarter of itself, up to the largest window. one ACK with delay ends it.
    /// from 125,000: 33 ACKs grow the window in proportion, 48,000,000 an ACK applied
    /// every 9, to 128,455, 131,818 and 135,095. the 34th makes 136,000 bytes arrived,
    /// more than the window, and each ACK from there adds 1,000. the 36th also applies
    /// what 6 ACKs had left: 288,000,000 / 138,095 = 2,085
    #[test]
    fn with_no_delay_the_window_grows_fast() {
        let config = config();
        let ack = |nscc: &mut Nscc, delay| {
            nscc.on_ack(&config, us(1), MTU, false, Some(BASE + delay));
            nscc.cwnd()
        };
        let mut nscc = halved(&config);
        let cwnd: Vec<u64> = (0..121).map(|_| ack(&mut nscc, Duration::ZERO)).collect();
        assert_eq!(
            [cwnd[8], cwnd[17], cwnd[26], cwnd[32]],
            [128_455, 131_818, 135_095, 135_095]
        );
        assert_eq!(
            [cwnd[33], cwnd[34], cwnd[35], cwnd[36]],
            [136_095, 137_095, 140_180, 141_180]
        );
        assert_eq!([cwnd[119], cwnd[120]], [224_180, 225_000]);
        let mut nscc = halved(&config);
        let fast = (0..40).map(|_| ack(&mut nscc, Duration::ZERO)).last();
        assert_eq!(fast, Some(144_180));
        assert_eq!(ack(&mut nscc, Duration::from_us(2)), 144_180);
        assert_eq!(ack(&mut nscc, Duration::ZERO), 144_180);
    }

    /// a lower RTT lowers the base RTT, and the largest window with it
    #[test]
    fn the_largest_window_follows_the_base_rtt() {
        let config = config();
        let mut nscc = Nscc::new(&config, Time::ZERO);
        nscc.on_ack(&config, us(1), MTU, false, Some(Duration::from_us(8)));
        assert_eq!(nscc.base_rtt, Duration::from_us(8));
        // 1.5 x 8 µs at 100 Gb/s
        nscc.on_ack(&config, us(20), MTU, false, Some(Duration::from_us(8)));
        assert_eq!(nscc.cwnd(), 150_000);
    }
}
