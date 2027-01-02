//! CUBIC (RFC 9438): in congestion avoidance cwnd is a cubic function of the time since
//! the stage began, with its plateau where the last reduction found cwnd, and never
//! below what Reno would have. in integers: bytes and microseconds.
//! simplified: no HyStart++, and time in which a flow has nothing to send counts

mod linux;

pub use linux::LinuxCubic;

use super::Cause;
use super::congestion::{Ack, CongestionControl, Window};
use crate::kernel::Time;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    /// C, in thousandths of a segment per second cubed. a million at most
    pub c: u32,
    /// beta_cubic, in thousandths
    pub beta: u32,
    pub fast_convergence: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cubic {
    config: Config,
    /// cwnd before the last reduction, as fast convergence left it. 0 after a timeout
    w_max: u64,
    /// cwnd before the last reduction
    cwnd_prior: u64,
    epoch: Option<Epoch>,
}

/// a congestion avoidance stage
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Epoch {
    start: Time,
    /// microseconds from `start` to the plateau
    k: u64,
    /// the plateau
    w_max: u64,
    /// W_est, what Reno would have by now, in bytes times 2^20
    w_est: u128,
    /// W_est has reached `cwnd_prior` and grows a segment per RTT from there
    as_reno: bool,
    /// of the last increase, in parts of that cwnd of a byte
    rest: u128,
}

/// a stage this long has its window where the function has it at the end of them. their cube times
/// `Config::c` and an MSS fits in 127 bits
const LONGEST: u64 = 1_000_000_000;
const FRACTION: u32 = 20;

impl Config {
    #[track_caller]
    const fn check(&self) {
        assert!(
            self.c > 0 && self.c <= 1_000_000,
            "c has to be from 1 to 1,000,000"
        );
        assert!(self.beta < 1_000, "beta has to be less than 1,000");
    }
}

impl Cubic {
    #[track_caller]
    pub const fn new(config: Config) -> Cubic {
        config.check();
        Cubic {
            config,
            w_max: 0,
            cwnd_prior: 0,
            epoch: None,
        }
    }

    /// W_cubic at `t` microseconds into `epoch`, in bytes: C (t - K)^3 + W_max
    fn w_cubic(&self, epoch: &Epoch, t: u64, mss: u64) -> u64 {
        let from_plateau = i128::from(t.min(LONGEST)) - i128::from(epoch.k);
        // segments and seconds to bytes and microseconds
        let above =
            from_plateau.pow(3) * i128::from(self.config.c) * i128::from(mss) / 10i128.pow(21);
        (i128::from(epoch.w_max) + above).max(0) as u64
    }
}

impl CongestionControl for Cubic {
    #[inline(always)]
    fn takes_deliveries(&self) -> bool {
        false
    }

    fn on_ack(&mut self, window: &mut Window, ack: &Ack) {
        let (mut acked, mss) = (ack.acked, ack.mss);
        // slow start as in RFC 5681, a segment an ACK at most. what an ACK has beyond
        // ssthresh counts above it
        if window.cwnd < window.ssthresh {
            let below = acked.min(mss).min(window.ssthresh - window.cwnd);
            window.cwnd += below;
            acked -= below;
            if window.cwnd < window.ssthresh || acked == 0 {
                return;
            }
        }
        let cwnd = window.cwnd;
        let Config { c, beta, .. } = self.config;
        let mut epoch = self.epoch.unwrap_or_else(|| {
            // a stage that begins above the old plateau has its plateau where it begins
            let w_max = self.w_max.max(cwnd);
            let cube = u128::from(w_max - cwnd) * 10u128.pow(21) / u128::from(u64::from(c) * mss);
            Epoch {
                start: ack.now,
                k: cbrt(cube),
                w_max,
                w_est: u128::from(cwnd) << FRACTION,
                as_reno: false,
                rest: 0,
            }
        });
        // alpha_cubic = 3 (1 - beta) / (1 + beta) segments per RTT until W_est is where
        // cwnd was before the reduction, then 1
        let (alpha, of) = match epoch.as_reno {
            true => (1, 1),
            false => (3 * (1_000 - u128::from(beta)), 1_000 + u128::from(beta)),
        };
        epoch.w_est +=
            ((alpha * u128::from(mss) * u128::from(acked)) << FRACTION) / (of * u128::from(cwnd));
        let w_est = (epoch.w_est >> FRACTION) as u64;
        epoch.as_reno |= w_est >= self.cwnd_prior;
        let t = (ack.now - epoch.start).as_ps() / 1_000_000;
        if self.w_cubic(&epoch, t, mss) < w_est {
            window.cwnd = cwnd.max(w_est);
        } else {
            let ahead = t + ack.srtt.as_ps() / 1_000_000;
            let target = self
                .w_cubic(&epoch, ahead, mss)
                .clamp(cwnd, cwnd + cwnd / 2);
            // the RFC adds (target - cwnd) / cwnd an ACK, one for each segment. counted by
            // the byte, cwnd is at the target in an RTT however many segments an ACK covers
            let more = u128::from(target - cwnd) * u128::from(acked) + epoch.rest;
            window.cwnd += (more / u128::from(cwnd)) as u64;
            epoch.rest = more % u128::from(cwnd);
        }
        self.epoch = Some(epoch);
    }

    fn reduce(&mut self, cause: Cause, window: &Window, flight: u64, mss: u64) -> u64 {
        let (cwnd, beta) = (window.cwnd, u128::from(self.config.beta));
        self.w_max = match cause {
            // RFC 9438, 4.8: the next stage has its plateau where it begins
            Cause::Timeout => 0,
            // 4.7: a flow that lost again below its plateau leaves room for the others
            _ if self.config.fast_convergence && cwnd < self.w_max => {
                (u128::from(cwnd) * (1_000 + beta) / 2_000) as u64
            }
            _ => cwnd,
        };
        (self.cwnd_prior, self.epoch) = (cwnd, None);
        ((u128::from(flight) * beta / 1_000) as u64).max(2 * mss)
    }

    /// 4.9
    fn undo(&mut self, before: &Cubic) {
        *self = *before;
    }
}

/// the largest whole number whose cube is no more than `n`
fn cbrt(n: u128) -> u64 {
    let (mut low, mut high) = (0u128, 1u128 << 43);
    while low + 1 < high {
        let middle = low.midpoint(high);
        match middle.checked_pow(3).is_some_and(|cube| cube <= n) {
            true => low = middle,
            false => high = middle,
        }
    }
    low as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::Duration;

    pub const MSS: u64 = 1_460;
    pub const RTT: Duration = Duration::from_ms(100);

    /// as RFC 9438 has it
    fn made(fast_convergence: bool) -> Cubic {
        Cubic::new(Config {
            c: 400,
            beta: 700,
            fast_convergence,
        })
    }

    #[test]
    fn cube_roots_are_whole_and_never_above() {
        for (n, root) in [(0, 0), (1, 1), (7, 1), (8, 2), (26, 2), (27, 3)] {
            assert_eq!(cbrt(n), root);
        }
        assert_eq!(cbrt(10u128.pow(30)), 10u64.pow(10));
        assert_eq!(cbrt(10u128.pow(30) - 1), 10u64.pow(10) - 1);
        let most = cbrt(u128::MAX);
        assert!(u128::from(most).checked_pow(3).is_some());
        assert!(u128::from(most + 1).checked_pow(3).is_none());
    }

    /// a flow whose cwnd was `before` segments when a loss was found, at the end of its
    /// recovery. then `rtts` round trips of 100 ms, each with ACKs of `covers` segments,
    /// evenly spread. returns cwnd in segments after each
    pub fn after_a_loss<C: CongestionControl>(
        cubic: &mut C,
        before: u64,
        rtts: u32,
        covers: u64,
    ) -> Vec<f64> {
        let mut window = Window {
            cwnd: before * MSS,
            ssthresh: u64::MAX,
        };
        window.ssthresh = cubic.reduce(Cause::DupAcks, &window, before * MSS, MSS);
        window.cwnd = window.ssthresh;
        let mut trace = Vec::new();
        for trip in 0..u64::from(rtts) {
            let acks = window.cwnd / (covers * MSS);
            for ack in 0..acks {
                let now = Time::ZERO + RTT * trip + Duration::from_ps(RTT.as_ps() * ack / acks);
                let ack = Ack {
                    now,
                    mss: MSS,
                    acked: covers * MSS,
                    srtt: RTT,
                    rtt: RTT,
                    ece: false,
                    signal: None,
                };
                cubic.on_ack(&mut window, &ack);
            }
            trace.push(window.cwnd as f64 / MSS as f64);
        }
        trace
    }

    /// RFC 9438, Figure 1 and Figure 2: from 0.7 of 1,000 segments the window is back at
    /// 1,000 after K = cbrt(1,000 * 0.3 / 0.4) = 9.09 s, 37.5 below it at half of K, and
    /// 300 above at twice K. cwnd follows the function a round trip ahead, where it rises
    /// by 10 segments a round trip at most over this stretch. however many segments an ACK
    /// covers, the window is the same
    #[test]
    fn the_window_is_the_cubic_function_of_time() {
        for covers in [1, 2, 8] {
            let mut cubic = made(false);
            let cwnd = after_a_loss(&mut cubic, 1_000, 182, covers);
            assert_eq!(cubic.epoch.unwrap().k, 9_085_602);
            let at = |seconds: f64| cwnd[(seconds * 10.0) as usize - 1];
            assert!((at(9.1) - 1_000.0).abs() < 1.0, "{covers}: {}", at(9.1));
            assert!((at(4.5) - 962.5).abs() < 5.0, "{covers}: {}", at(4.5));
            assert!((at(18.2) - 1_300.0).abs() < 12.0, "{covers}: {}", at(18.2));
            assert!(cwnd.windows(2).all(|pair| pair[0] <= pair[1]));
            assert!((cwnd[0] - 700.0).abs() < 12.0, "{covers}: {}", cwnd[0]);
        }
    }

    /// RFC 5681, equation 2: in slow start an ACK is worth a segment at most
    #[test]
    fn slow_start_counts_a_segment_an_ack() {
        let mut cubic = made(true);
        let mut window = Window {
            cwnd: 10 * MSS,
            ssthresh: 12 * MSS,
        };
        let mut cwnd = Vec::new();
        for _ in 0..3 {
            let ack = Ack {
                now: Time::ZERO,
                mss: MSS,
                acked: 2 * MSS,
                srtt: RTT,
                rtt: RTT,
                ece: false,
                signal: None,
            };
            cubic.on_ack(&mut window, &ack);
            cwnd.push(window.cwnd / MSS);
        }
        // the second ACK reaches ssthresh, and its other segment counts above it
        assert_eq!(cwnd, [11, 12, 12]);
        assert!(cubic.epoch.is_some());
    }

    /// 4.3: from 0.7 of 12 segments the cubic function needs K = 2.08 s to add 3.6
    /// segments, and Reno's rate adds them in 0.7 s: the window follows that rate,
    /// alpha = 0.529 of a segment for each window acknowledged, until it is where it was,
    /// and a segment for each window from there. a round trip acknowledges the whole
    /// segments of a window, so it adds that share of the rate
    #[test]
    fn a_small_window_grows_as_reno_would() {
        let mut cubic = made(false);
        let cwnd = after_a_loss(&mut cubic, 12, 14, 1);
        let (alpha, mut want) = (3.0 * 0.3 / 1.7, 8.4f64);
        for (trip, cwnd) in cwnd.iter().enumerate() {
            for _ in 0..want as u32 {
                want += if want < 12.0 { alpha } else { 1.0 } / want;
            }
            assert!((cwnd - want).abs() < 0.01, "{trip}: {cwnd} for {want}");
        }
        assert!(cwnd[13] > 17.0, "{}", cwnd[13]);
    }

    /// 4.7: a loss below the plateau puts the next plateau at cwnd (1 + beta) / 2
    #[test]
    fn fast_convergence_lowers_the_plateau() {
        for (fast, plateau) in [(true, 595 * MSS), (false, 700 * MSS)] {
            let mut cubic = made(fast);
            after_a_loss(&mut cubic, 1_000, 1, 1);
            let window = Window {
                cwnd: 700 * MSS,
                ssthresh: 700 * MSS,
            };
            let ssthresh = cubic.reduce(Cause::DupAcks, &window, 700 * MSS, MSS);
            assert_eq!((cubic.w_max, ssthresh), (plateau, 490 * MSS));
        }
    }

    /// 4.9: what was no loss leaves no trace in the function
    #[test]
    fn a_reduction_for_nothing_is_taken_back() {
        let mut cubic = made(true);
        after_a_loss(&mut cubic, 1_000, 10, 1);
        let before = cubic;
        let window = Window {
            cwnd: 800 * MSS,
            ssthresh: 700 * MSS,
        };
        cubic.reduce(Cause::Timeout, &window, 800 * MSS, MSS);
        assert_ne!(cubic, before);
        cubic.undo(&before);
        assert_eq!(cubic, before);
    }

    /// 4.8: after a timeout the stage has its plateau where it begins, and the window
    /// rises from there at once: convex
    #[test]
    fn after_a_timeout_the_plateau_is_where_the_stage_begins() {
        let mut cubic = made(true);
        let mut window = Window {
            cwnd: 1_000 * MSS,
            ssthresh: u64::MAX,
        };
        window.ssthresh = cubic.reduce(Cause::Timeout, &window, 1_000 * MSS, MSS);
        assert_eq!(window.ssthresh, 700 * MSS);
        // slow start is over at ssthresh
        window.cwnd = window.ssthresh;
        let ack = Ack {
            now: Time::ZERO,
            mss: MSS,
            acked: MSS,
            srtt: RTT,
            rtt: RTT,
            ece: false,
            signal: None,
        };
        cubic.on_ack(&mut window, &ack);
        let epoch = cubic.epoch.unwrap();
        assert_eq!((epoch.k, epoch.w_max), (0, 700 * MSS));
    }
}
