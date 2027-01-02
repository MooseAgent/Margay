//! CUBIC as `net/ipv4/tcp_cubic.c` of Linux has it since before RFC 9438, and ns-3's `TcpCubic`
//! after it. cwnd goes up a segment at a time, toward the next whole segment of the function.
//! Reno's window grows by 3 (1 - beta) / (1 + beta) segments per RTT for good, and until the
//! first loss cwnd by a twentieth. HyStart ends slow start where a queue begins.
//! simplified: time is exact, where Linux counts jiffies, and an ACK train has no allowance for
//! segmentation offload

use super::{Config, cbrt};
use crate::kernel::{Duration, Time};
use crate::model::tcp::{Ack, Cause, CongestionControl, Window};

/// windows in segments
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LinuxCubic {
    config: Config,
    hystart: bool,
    /// cwnd before the last reduction, as fast convergence left it. 0 before the first and
    /// after a timeout
    w_max: u64,
    epoch: Option<Epoch>,
    /// acknowledged and not yet in cwnd
    cwnd_cnt: u64,
    min_rtt: Duration,
    round: Option<Round>,
}

/// a congestion avoidance stage
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Epoch {
    start: Time,
    /// microseconds from `start` to the plateau, and where that is
    k: u64,
    origin: u64,
    /// what Reno would have by now, and what is acknowledged and not yet in it
    w_est: u64,
    est_cnt: u64,
}

/// a round trip of slow start
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Round {
    began: Time,
    /// when the latest ACK of its train came
    last: Time,
    /// bytes to be acknowledged until it is over
    left: u64,
    /// the least RTT, and of how many up to 8
    rtt: Duration,
    samples: u32,
}

/// in segments, for HyStart
const LOW_WINDOW: u64 = 16;
/// between two ACKs of a train
const ACK_DELTA: Duration = Duration::from_ms(2);
const DELAY_MIN: Duration = Duration::from_ms(4);
const DELAY_MAX: Duration = Duration::from_ms(16);

impl LinuxCubic {
    #[track_caller]
    pub const fn new(config: Config, hystart: bool) -> LinuxCubic {
        config.check();
        LinuxCubic {
            config,
            hystart,
            w_max: 0,
            epoch: None,
            cwnd_cnt: 0,
            min_rtt: Duration::from_ps(u64::MAX),
            round: None,
        }
    }

    /// HyStart (Ha and Rhee, Computer Networks 2011): the ACKs of a round trip have come in one
    /// train for half an RTT, or their RTTs are longer than the least by an eighth
    fn has_queue(&mut self, cwnd: u64, ack: &Ack) -> bool {
        let round = self.round.get_or_insert(Round {
            began: ack.now,
            last: ack.now,
            left: cwnd,
            rtt: ack.rtt,
            samples: 0,
        });
        let is_last = round.left <= ack.acked;
        round.left -= ack.acked.min(round.left);
        let mut found = false;
        if cwnd >= LOW_WINDOW * ack.mss {
            if ack.now - round.last <= ACK_DELTA {
                round.last = ack.now;
                found = (ack.now - round.began) * 2 > self.min_rtt;
            }
            round.rtt = round.rtt.min(ack.rtt);
            if round.samples < 8 {
                round.samples += 1;
            } else {
                let eighth = Duration::from_ps(self.min_rtt.as_ps() / 8);
                found |= round.rtt > self.min_rtt + eighth.clamp(DELAY_MIN, DELAY_MAX);
            }
        }
        if is_last {
            self.round = None;
        }
        found
    }

    /// how many segments acknowledged stand for one more in a window of `cwnd`
    fn count(&mut self, cwnd: u64, acked: u64, now: Time) -> u64 {
        let (c, beta) = (u64::from(self.config.c), u64::from(self.config.beta));
        let w_max = self.w_max;
        let epoch = self.epoch.get_or_insert_with(|| {
            // microseconds, and C in thousandths
            let cube = u128::from(w_max.saturating_sub(cwnd)) * 10u128.pow(21) / u128::from(c);
            Epoch {
                start: now,
                k: cbrt(cube),
                origin: w_max.max(cwnd),
                w_est: cwnd,
                est_cnt: 0,
            }
        });
        let t = (now - epoch.start + self.min_rtt).as_ps() / 1_000_000;
        let time = u128::from(t.abs_diff(epoch.k).min(super::LONGEST));
        let away = (time.pow(3) * u128::from(c) / 10u128.pow(21)) as u64;
        let target = match t < epoch.k {
            true => epoch.origin.saturating_sub(away),
            false => epoch.origin + away,
        };
        let mut count = match target > cwnd {
            true => cwnd / (target - cwnd),
            false => 100 * cwnd,
        };
        if w_max == 0 {
            count = count.min(20);
        }
        // `beta_scale`: windows to acknowledge for one segment of Reno's, in eighths
        let scale = 8 * (1_000 + beta) / 3 / (1_000 - beta);
        let for_one = (cwnd * scale / 8).max(1);
        epoch.est_cnt += acked;
        let more = epoch.est_cnt.saturating_sub(1) / for_one;
        epoch.est_cnt -= more * for_one;
        epoch.w_est += more;
        if epoch.w_est > cwnd {
            count = count.min(cwnd / (epoch.w_est - cwnd));
        }
        count.max(2)
    }
}

impl CongestionControl for LinuxCubic {
    #[inline(always)]
    fn takes_deliveries(&self) -> bool {
        false
    }

    fn on_ack(&mut self, window: &mut Window, ack: &Ack) {
        let mss = ack.mss;
        let mut acked = ack.acked;
        self.min_rtt = self.min_rtt.min(ack.rtt);
        if window.cwnd < window.ssthresh {
            // not once a loss has said how much there is room for
            if self.hystart && self.w_max == 0 && self.has_queue(window.cwnd, ack) {
                window.ssthresh = window.cwnd;
            }
            let below = acked.min(window.ssthresh - window.cwnd);
            window.cwnd += below;
            acked -= below;
        }
        let acked = acked / mss;
        if acked == 0 {
            return;
        }
        let count = self.count(window.cwnd / mss, acked, ack.now);
        // counted toward a larger number: no more than a segment for it
        let owed = self.cwnd_cnt >= count;
        self.cwnd_cnt = if owed { acked } else { self.cwnd_cnt + acked };
        window.cwnd += (u64::from(owed) + self.cwnd_cnt / count) * mss;
        self.cwnd_cnt %= count;
    }

    fn reduce(&mut self, cause: Cause, window: &Window, _: u64, mss: u64) -> u64 {
        let (cwnd, beta) = (window.cwnd / mss, u64::from(self.config.beta));
        self.w_max = match cause {
            Cause::Timeout => 0,
            _ if self.config.fast_convergence && cwnd < self.w_max => cwnd * (1_000 + beta) / 2_000,
            _ => cwnd,
        };
        (self.epoch, self.round, self.cwnd_cnt) = (None, None, 0);
        (cwnd * beta / 1_000).max(2) * mss
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{MSS, RTT, after_a_loss};
    use super::*;
    use crate::model::presets::rfc_9438::PARAMETERS;

    /// from 0.7 of 1,000 segments cwnd is back at 1,000 after K = 9.09 s and 300 above that at
    /// twice K, by the function. each is a whole number
    #[test]
    fn the_window_is_the_cubic_function_in_whole_segments() {
        let mut cubic = LinuxCubic::new(PARAMETERS, true);
        let cwnd = after_a_loss(&mut cubic, 1_000, 182, 1);
        assert_eq!(cubic.epoch.unwrap().k, 9_085_602);
        let at = |seconds: f64| cwnd[(seconds * 10.0) as usize - 1];
        assert!((at(9.1) - 1_000.0).abs() <= 1.0, "{}", at(9.1));
        assert!((at(4.5) - 962.5).abs() < 5.0, "{}", at(4.5));
        assert!((at(18.2) - 1_300.0).abs() < 12.0, "{}", at(18.2));
        assert!(cwnd.iter().all(|cwnd| cwnd.fract() == 0.0));
    }

    /// 12 segments become 8, and 15 windows of 8 make 8 segments: 14 round trips add 7 or 8,
    /// though cwnd is where it was after half of them. RFC 9438 adds a segment per RTT then
    #[test]
    fn reno_s_part_never_grows_by_a_segment_per_rtt() {
        let mut cubic = LinuxCubic::new(PARAMETERS, true);
        let cwnd = after_a_loss(&mut cubic, 12, 14, 1);
        assert_eq!((cwnd[0], cwnd[7]), (9.0, 12.0), "{cwnd:?}");
        assert!((15.0..=16.0).contains(&cwnd[13]), "{cwnd:?}");
    }

    /// ACKs of one segment, evenly over `spread`, for round trips of 100 ms
    fn slow_start(cubic: &mut LinuxCubic, spread: Duration, more: Duration, trips: u64) -> Window {
        let mut window = Window {
            cwnd: 64 * MSS,
            ssthresh: u64::MAX,
        };
        for trip in 0..trips {
            let acks = window.cwnd / MSS;
            for ack in 0..acks {
                let into = Duration::from_ps(spread.as_ps() * ack / acks);
                let rtt = if trip == 0 { RTT } else { RTT + more };
                let ack = Ack {
                    now: Time::ZERO + RTT * trip + into,
                    mss: MSS,
                    acked: MSS,
                    srtt: rtt,
                    rtt,
                    ece: false,
                    signal: None,
                };
                cubic.on_ack(&mut window, &ack);
            }
        }
        window
    }

    /// a round trip whose ACKs last longer than half of it, or whose RTTs are 12.5 ms longer,
    /// is the last one that doubles the window
    #[test]
    fn slow_start_ends_where_a_queue_begins() {
        let (ms, none) = (Duration::from_ms, Duration::ZERO);
        let new = || LinuxCubic::new(PARAMETERS, true);
        assert_eq!(slow_start(&mut new(), ms(49), none, 4).cwnd, 1_024 * MSS);
        assert_eq!(slow_start(&mut new(), none, ms(12), 4).cwnd, 1_024 * MSS);
        let train = slow_start(&mut new(), ms(80), none, 1);
        // the first ACK after 50 ms is number 42
        assert_eq!(train.ssthresh, (64 + 41) * MSS);
        let delay = slow_start(&mut new(), none, ms(13), 2);
        // the ninth has 8 before it
        assert_eq!(delay.ssthresh, (128 + 8) * MSS);
        let off = slow_start(&mut LinuxCubic::new(PARAMETERS, false), ms(80), ms(13), 4);
        assert_eq!((off.cwnd, off.ssthresh), (1_024 * MSS, u64::MAX));
    }

    /// until the first loss, and after a timeout, there is no plateau: 20 segments acknowledged
    /// are worth one
    #[test]
    fn without_a_plateau_cwnd_grows_by_a_twentieth() {
        let mut cubic = LinuxCubic::new(PARAMETERS, true);
        let start = Window {
            cwnd: 1_000 * MSS,
            ssthresh: u64::MAX,
        };
        assert_eq!(cubic.reduce(Cause::Timeout, &start, 0, MSS), 700 * MSS);
        let mut window = Window {
            cwnd: 700 * MSS,
            ssthresh: 700 * MSS,
        };
        for segment in 0..700 {
            let ack = Ack {
                now: Time::ZERO + Duration::from_us(segment),
                mss: MSS,
                acked: MSS,
                srtt: RTT,
                rtt: RTT,
                ece: false,
                signal: None,
            };
            cubic.on_ack(&mut window, &ack);
        }
        assert_eq!(window.cwnd, 735 * MSS);
    }
}
