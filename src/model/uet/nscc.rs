//! NSCC, network signal-based congestion control (UE 1.1, 3.6.13): the sender's side.
//! one window for all the paths a flow is sprayed on. ECN says what the queue is
//! becoming and delay what it was: both low, the window grows, both high, it shrinks.
//! whole numbers throughout, where the pseudocode has floating point of no set precision.
//! not written: the receiver's window penalty (3.6.13.2), delay from CSIG (3.6.13.10)

use super::congestion::{CongestionControl, Feedback, NackCause, Start};
use crate::kernel::{Duration, Time};
use crate::model::Speed;
use crate::model::checks::{check_range, check_span, check_wait};
use std::sync::Arc;

/// parts per million
const PPM: u32 = 1_000_000;

/// Table 3-97. `presets::ue_1_1::nscc` gives its defaults for a network
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    /// config_base_rtt: the RTT of a full packet on the longest path with nothing queued
    pub base_rtt: Duration,
    /// of the sender's link: the window's bound follows the base RTT at this speed
    pub line_rate: Speed,
    /// bound on cwnd while the base RTT is `base_rtt`, in bytes. never below a full packet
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

/// one per PDC. all that are clones of one share its parameters
#[derive(Clone, Debug)]
pub struct Nscc {
    config: Arc<Config>,
    state: State,
}

impl Nscc {
    #[track_caller]
    pub fn new(config: Config) -> Nscc {
        check_wait("base_rtt", config.base_rtt);
        check_span("target_qdelay", config.target_qdelay);
        check_range("max_md_jump", config.max_md_jump, 0..=PPM);
        check_range("qa_gate", config.qa_gate, 0..=u64::BITS - 1);
        check_range("delay_gain", config.delay_gain, 0..=PPM);
        check_range("drained_delay", config.drained_delay, 0..=PPM);
        // times the bytes of an ACK, 2^32 at most, it has to fit in 128 bits
        let (alpha, target) = (config.alpha, config.target_qdelay);
        assert!(
            u128::from(alpha) * u128::from(target.as_ps()) < 1 << 96,
            "alpha is {alpha} and target_qdelay {target}, and their product has to be below 2^96"
        );
        Nscc {
            state: State::new(&config),
            config: Arc::new(config),
        }
    }

    pub fn cwnd(&self) -> u64 {
        self.state.cwnd
    }
}

impl CongestionControl for Nscc {
    type Telemetry = ();

    #[inline(always)]
    fn window(&self) -> Option<u64> {
        Some(self.state.cwnd)
    }

    fn start(&mut self, start: &Start) {
        self.state.start(start);
    }

    #[inline(always)]
    fn on_ack(&mut self, feedback: &Feedback<()>) {
        self.state.on_ack(&self.config, feedback);
    }

    fn on_nack(&mut self, feedback: &Feedback<()>, cause: NackCause) {
        self.state.on_nack(&self.config, feedback, cause);
    }

    fn on_loss(&mut self, _: Time, bytes: u64) {
        self.state.on_loss(bytes);
    }
}

/// Table 3-98, without `inflight`
#[derive(Clone, PartialEq, Eq, Debug)]
struct State {
    /// bytes of a full packet. 0 before `start`
    mtu: u64,
    cwnd: u64,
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

impl State {
    fn new(config: &Config) -> State {
        State {
            mtu: 0,
            cwnd: config.max_wnd,
            base_rtt: config.base_rtt,
            max_wnd: config.max_wnd,
            achieved_bytes: 0,
            received_bytes: 0,
            fi_count: 0,
            trigger_qa: false,
            qa_endtime: None,
            bytes_to_ignore: 0,
            bytes_ignored: 0,
            inc_bytes: 0,
            last_adjust_time: Time::ZERO,
            increase_mode: false,
            last_dec_time: Time::ZERO,
            avg_delay: Duration::ZERO,
        }
    }

    /// what arrived while there was nothing to send says nothing of the path, so quick adapt starts
    /// over. the standard has no rule for this
    fn start(&mut self, start: &Start) {
        if self.mtu == 0 {
            self.mtu = start.mtu.into();
            self.max_wnd = self.max_wnd.max(self.mtu);
            self.cwnd = self.max_wnd;
            (self.last_adjust_time, self.last_dec_time) = (start.now, start.now);
        }
        self.achieved_bytes = 0;
        self.qa_endtime = None;
        self.trigger_qa = false;
    }

    #[inline(always)]
    fn on_ack(&mut self, config: &Config, feedback: &Feedback<()>) {
        let Feedback {
            now,
            bytes: newly_rcvd_bytes,
            in_flight,
            marked,
            rtt,
            ..
        } = *feedback;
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
        if self.quick_adapt(config, now, in_flight, false, marked, delay) {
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

    fn on_nack(&mut self, config: &Config, feedback: &Feedback<()>, cause: NackCause) {
        let Feedback {
            now,
            bytes,
            in_flight,
            rtt,
            ..
        } = *feedback;
        if let Some(rtt) = rtt {
            self.update_base_rtt(config, rtt);
        }
        // a trimmed packet waited about as long as a full queue takes to drain
        self.update_delay(config, config.base_rtt, true);
        self.bytes_ignored += bytes;
        if cause == (NackCause::TrimmedLastHop { rccc: true }) {
            return;
        }
        self.trigger_qa = true;
        if !self.quick_adapt(config, now, in_flight, true, true, Duration::ZERO) {
            self.cwnd = self.cwnd.saturating_sub(bytes).max(self.mtu);
        }
    }

    fn on_loss(&mut self, bytes: u64) {
        self.cwnd = self.cwnd.saturating_sub(bytes).max(self.mtu);
        self.bytes_ignored += bytes;
    }

    fn update_base_rtt(&mut self, config: &Config, rtt: Duration) {
        if self.base_rtt > rtt {
            self.base_rtt = rtt;
            let max_wnd = config.line_rate.bytes(rtt * 3) / 2;
            // the standard has no floor here, and a window below a packet sends nothing
            self.max_wnd = max_wnd.max(self.mtu);
        }
    }

    fn update_delay(&mut self, config: &Config, delay: Duration, marked: bool) {
        let sample = match !marked && delay > config.target_qdelay {
            true => {
                u128::from(self.base_rtt.as_ps()) * u128::from(config.drained_delay)
                    / u128::from(PPM)
            }
            false => u128::from(delay.as_ps()),
        };
        let (gain, rest) = (config.delay_gain, PPM - config.delay_gain);
        let average = (u128::from(gain) * sample
            + u128::from(rest) * u128::from(self.avg_delay.as_ps()))
            / u128::from(PPM);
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
        in_flight: u64,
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
                self.cwnd = self.achieved_bytes.max(self.mtu);
                self.bytes_to_ignore = in_flight;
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

    #[inline(always)]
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
                let more =
                    u128::from(newly_rcvd_bytes) * u128::from(config.fi_scale) / u128::from(PPM);
                self.cwnd = self.cwnd.saturating_add(more as u64).min(self.max_wnd);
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
            let ppm = u128::from(PPM);
            let over =
                u128::from(config.gamma) * u128::from(average - target) / u128::from(average);
            let keep = (ppm - over.min(ppm)).max(u128::from(config.max_md_jump));
            self.cwnd = ((u128::from(self.cwnd) * keep / ppm) as u64).max(self.mtu);
            self.last_dec_time = now;
        }
    }

    fn fulfill_adjustment(&mut self, config: &Config, now: Time) {
        let more = self.inc_bytes / u128::from(self.cwnd);
        self.cwnd = self.cwnd.saturating_add(more.min(u64::MAX.into()) as u64);
        if now - self.last_adjust_time >= config.adjust_period {
            self.last_adjust_time = now;
            self.cwnd = self.cwnd.saturating_add(config.eta);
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

    /// with what is in flight, which the transport counts
    struct Sender {
        nscc: Nscc,
        in_flight: u64,
    }

    impl Sender {
        fn new(config: Config) -> Sender {
            let mut nscc = Nscc::new(config);
            nscc.start(&Start::new(Time::ZERO, MTU as u32 - 64, MTU as u32));
            Sender { nscc, in_flight: 0 }
        }

        fn cwnd(&self) -> u64 {
            self.nscc.cwnd()
        }

        fn ack(&mut self, now: Time, bytes: u64, marked: bool, rtt: Duration) {
            self.in_flight = self.in_flight.saturating_sub(bytes);
            self.nscc.on_ack(&Feedback {
                in_flight: self.in_flight,
                marked,
                rtt: Some(rtt),
                ..Feedback::new(now, bytes, &())
            });
        }

        fn nack(&mut self, now: Time, rtt: Option<Duration>, cause: NackCause) {
            self.in_flight = self.in_flight.saturating_sub(MTU);
            let feedback = Feedback {
                in_flight: self.in_flight,
                rtt,
                ..Feedback::new(now, MTU, &())
            };
            self.nscc.on_nack(&feedback, cause);
        }
    }

    /// a flow that sent 50 packets and took 25 of them for lost: a window of 125,000
    fn halved() -> Sender {
        let mut sender = Sender::new(config());
        for _ in 0..25 {
            sender.nscc.on_loss(Time::ZERO, MTU);
        }
        sender.in_flight = 25 * MTU;
        assert_eq!(sender.cwnd(), 125_000);
        sender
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

    /// a packet of a byte over short cables has an RTT of 100 ns, in which the link carries
    /// 1,250 bytes. a full packet may go all the same, and the next once it is acknowledged
    #[test]
    fn a_window_holds_a_packet_however_short_the_rtt() {
        let mut sender = Sender::new(config());
        let mut now = Time::ZERO;
        for bytes in std::iter::once(65).chain([MTU; 20]) {
            assert!(sender.cwnd() >= MTU);
            now = now + Duration::from_ns(100);
            sender.ack(now, bytes, false, Duration::from_ns(100));
        }
        assert_eq!(sender.nscc.state.base_rtt, Duration::from_ns(100));
        assert_eq!(sender.cwnd(), MTU);
    }

    /// no mark, delay of 3 µs below a target of 9: each ACK of 4,000 bytes adds
    /// alpha x 4,000 x 6 µs = 4 x 4,000 x 4,000 x 6 / 12 = 32,000,000 to inc_bytes. the
    /// ninth takes the bytes received past 8 MTU: cwnd grows by 9 x 32,000,000 /
    /// 125,000 = 2,304, less one byte of rounding
    #[test]
    fn below_target_the_window_grows_with_the_distance() {
        let mut sender = halved();
        let rtt = BASE + Duration::from_us(3);
        for ack in 1..=9 {
            assert_eq!(sender.cwnd(), 125_000, "before ACK {ack}");
            sender.ack(us(1), MTU, false, rtt);
        }
        assert_eq!(sender.cwnd(), 125_000 + 2_303);
        // at the target the distance is nothing: fair increase, 5 MTU x 4,000 an ACK.
        // the period of 12 µs has passed, so the first ACK takes its own 80,000,000 /
        // 127,303 = 628 at once, and eta, 600
        let rtt = BASE + Duration::from_us(9);
        sender.ack(us(13), MTU, false, rtt);
        assert_eq!(sender.cwnd(), 127_303 + 628 + 600);
        // then again after 9 ACKs: 9 x 80,000,000 / 128,531 = 5,601
        for _ in 0..9 {
            assert_eq!(sender.cwnd(), 128_531);
            sender.ack(us(13), MTU, false, rtt);
        }
        assert_eq!(sender.cwnd(), 128_531 + 5_601);
    }

    /// marked and above target: cwnd shrinks by gamma times the share of the average
    /// delay above target, once per base RTT, and to no less than half
    #[test]
    fn above_target_the_window_shrinks_by_the_excess() {
        let mut sender = Sender::new(config());
        let rtt = BASE + Duration::from_us(18);
        let (mut now, mut cuts) = (us(100), Vec::new());
        for _ in 0..2_000 {
            now = now + Duration::from_ns(100);
            let (before, average) = (sender.cwnd(), sender.nscc.state.avg_delay);
            sender.ack(now, MTU, true, rtt);
            if sender.cwnd() < before {
                // the average the cut saw has this ACK's sample in it
                let seen = (average.as_ps() as f64) * 0.9875 + 18e6 * 0.0125;
                cuts.push((now, before, sender.cwnd(), seen));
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
        assert!(sender.cwnd() <= MTU + config().eta, "{}", sender.cwnd());
        // a delay of 900 µs: the first ACK puts the average at 900 / 80 = 11.25 µs, and
        // the window at 1 - 0.8 x 2.25 / 11.25 = 0.84. a base RTT later the average is
        // far above target, the share would be near 0.2, and half is kept
        let mut far = Sender::new(config());
        let rtt = BASE + Duration::from_us(900);
        let mut cuts = Vec::new();
        for ack in 0..200 {
            let before = far.cwnd();
            far.ack(us(100) + Duration::from_ns(100) * ack, 0, true, rtt);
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
        let mut sender = Sender::new(config());
        sender.in_flight = 50 * MTU;
        let rtt = BASE + Duration::from_us(30);
        sender.nack(us(100), Some(rtt), NackCause::Trimmed);
        // the first NACK only starts the interval: one packet off the window
        assert_eq!((sender.cwnd(), sender.in_flight), (221_000, 196_000));
        for _ in 0..5 {
            sender.ack(us(110), MTU, true, rtt);
        }
        // marked, but the average delay is still low: no decrease, and eta for the period
        assert_eq!(sender.cwnd(), 221_600);
        // 12 + 9 µs after the NACK. 6 ACKs make 24,000 bytes, under 225,000 / 8
        sender.ack(us(121), MTU, true, rtt);
        assert_eq!((sender.cwnd(), sender.in_flight), (24_000, 172_000));
        // 172,000 bytes were in flight: their marks do not shrink the window
        let mut later = us(200);
        for _ in 0..42 {
            later = later + Duration::from_us(1);
            sender.ack(later, MTU, true, rtt);
            assert_eq!(sender.cwnd(), 24_000);
        }
        for _ in 0..200 {
            later = later + Duration::from_us(1);
            sender.ack(later, MTU, true, rtt);
        }
        assert!(sender.cwnd() < 24_000);
    }

    #[test]
    fn quick_adapt_leaves_a_window_that_delivers() {
        let mut sender = Sender::new(config());
        let rtt = BASE + Duration::from_us(1);
        sender.nack(us(100), Some(rtt), NackCause::Trimmed);
        // one packet arrived in the interval: a window of one packet
        sender.ack(us(121), MTU, false, rtt);
        assert_eq!(sender.cwnd(), 4_000);
        // 9 ACKs make 36,000 bytes, over 225,000 / 8 = 28,125: the path delivers
        let mut sender = Sender::new(config());
        sender.nack(us(100), Some(rtt), NackCause::Trimmed);
        for _ in 0..8 {
            sender.ack(us(120), MTU, false, rtt);
        }
        sender.ack(us(121), MTU, false, rtt);
        assert!(sender.cwnd() > 200_000, "{}", sender.cwnd());
    }

    /// what a NACK takes from the window by its cause (3.6.13.5, OnNACK)
    #[test]
    fn a_nack_counts_by_its_cause() {
        let after = |cause| {
            let mut sender = Sender::new(config());
            sender.nack(us(50), None, cause);
            sender.cwnd()
        };
        assert_eq!(after(NackCause::Trimmed), 221_000);
        assert_eq!(after(NackCause::TrimmedLastHop { rccc: false }), 221_000);
        assert_eq!(after(NackCause::TrimmedLastHop { rccc: true }), 225_000);
    }

    /// once a window's worth has arrived with no delay, every byte that arrives adds a
    /// quarter of itself, up to the largest window. one ACK with delay ends it.
    /// from 125,000: 33 ACKs grow the window in proportion, 48,000,000 an ACK applied
    /// every 9, to 128,455, 131,818 and 135,095. the 34th makes 136,000 bytes arrived,
    /// more than the window, and each ACK from there adds 1,000. the 36th also applies
    /// what 6 ACKs had left: 288,000,000 / 138,095 = 2,085
    #[test]
    fn with_no_delay_the_window_grows_fast() {
        let ack = |sender: &mut Sender, delay| {
            sender.ack(us(1), MTU, false, BASE + delay);
            sender.cwnd()
        };
        let mut sender = halved();
        let cwnd: Vec<u64> = (0..121).map(|_| ack(&mut sender, Duration::ZERO)).collect();
        assert_eq!(
            [cwnd[8], cwnd[17], cwnd[26], cwnd[32]],
            [128_455, 131_818, 135_095, 135_095]
        );
        assert_eq!(
            [cwnd[33], cwnd[34], cwnd[35], cwnd[36]],
            [136_095, 137_095, 140_180, 141_180]
        );
        assert_eq!([cwnd[119], cwnd[120]], [224_180, 225_000]);
        let mut sender = halved();
        let fast = (0..40).map(|_| ack(&mut sender, Duration::ZERO)).last();
        assert_eq!(fast, Some(144_180));
        assert_eq!(ack(&mut sender, Duration::from_us(2)), 144_180);
        assert_eq!(ack(&mut sender, Duration::ZERO), 144_180);
    }

    /// a lower RTT lowers the base RTT, and the largest window with it
    #[test]
    fn the_largest_window_follows_the_base_rtt() {
        let mut sender = Sender::new(config());
        sender.ack(us(1), MTU, false, Duration::from_us(8));
        assert_eq!(sender.nscc.state.base_rtt, Duration::from_us(8));
        // 1.5 x 8 µs at 100 Gb/s
        sender.ack(us(20), MTU, false, Duration::from_us(8));
        assert_eq!(sender.cwnd(), 150_000);
    }
}
