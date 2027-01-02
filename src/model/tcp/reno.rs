//! Reno (RFC 5681): slow start, one segment more per RTT, half the flight on a loss

use super::Cause;
use super::congestion::{Ack, CongestionControl, Window};

/// additive increase in congestion avoidance: one segment per RTT (RFC 5681)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Increase {
    /// per ACK, by mss * acked / cwnd: that RFC's equation 3 without its rounding, as
    /// ns-2 computes it
    PerAck,
    /// one segment once as many are acknowledged as cwnd has, which that RFC recommends
    PerWindow {
        /// the count starts again when cwnd is reduced: Linux and ns-2, but not ns-3
        restart: bool,
        /// a part of a segment in cwnd counts as one: ns-2, but not Linux and ns-3
        round_up: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Reno {
    increase: Increase,
    abc_limit: u32,
    /// acknowledged in congestion avoidance and not yet in cwnd. `Increase::PerWindow`:
    /// bytes. `Increase::PerAck`: bytes times mss, less than one byte of cwnd
    cwnd_cnt: u64,
}

impl Reno {
    /// `abc_limit`: full segments one ACK may count for, L of RFC 3465. RFC 5681 has 1,
    /// so that a window grows half as fast with delayed ACKs. Linux has no limit,
    /// `u32::MAX`
    #[track_caller]
    pub const fn new(increase: Increase, abc_limit: u32) -> Reno {
        assert!(abc_limit > 0, "abc_limit is 0, and has to be 1 at least");
        Reno {
            increase,
            abc_limit,
            cwnd_cnt: 0,
        }
    }
}

impl CongestionControl for Reno {
    #[inline(always)]
    fn takes_deliveries(&self) -> bool {
        false
    }

    /// slow start below ssthresh. `PerAck` is RFC 5681 to the letter. `PerWindow` is
    /// Linux's tcp_slow_start and tcp_cong_avoid_ai in bytes: slow start ends at
    /// ssthresh, and the rest of the ACK counts toward congestion avoidance
    #[inline(always)]
    fn on_ack(&mut self, window: &mut Window, ack: &Ack) {
        let Window { cwnd, ssthresh } = window;
        let mss = ack.mss;
        let mut acked = ack.acked.min(mss.saturating_mul(self.abc_limit.into()));
        let Increase::PerWindow { round_up, .. } = self.increase else {
            if *cwnd < *ssthresh {
                *cwnd += acked;
                return;
            }
            self.cwnd_cnt += acked.saturating_mul(mss);
            let more = self.cwnd_cnt / *cwnd;
            self.cwnd_cnt -= more * *cwnd;
            *cwnd += more;
            return;
        };
        let below = acked.min(ssthresh.saturating_sub(*cwnd));
        *cwnd += below;
        acked -= below;
        // most ACKs, without a division: less than the whole segments of cwnd
        if self.cwnd_cnt + acked + mss <= *cwnd {
            self.cwnd_cnt += acked;
            return;
        }
        let whole = match round_up {
            true => cwnd.div_ceil(mss),
            false => (*cwnd / mss).max(1),
        } * mss;
        // counted at a larger cwnd: no more than a segment for it
        if self.cwnd_cnt >= whole {
            self.cwnd_cnt = 0;
            *cwnd += mss;
        }
        self.cwnd_cnt += acked;
        let windows = self.cwnd_cnt / whole;
        self.cwnd_cnt -= windows * whole;
        *cwnd += windows * mss;
    }

    fn reduce(&mut self, _: Cause, _: &Window, flight: u64, mss: u64) -> u64 {
        if let Increase::PerWindow { restart: true, .. } = self.increase {
            self.cwnd_cnt = 0;
        }
        (flight / 2).max(2 * mss)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::{Duration, Time};

    const SEGMENT: u64 = 1_460;

    /// congestion avoidance with a window of `segments`
    fn avoiding(segments: u64) -> Window {
        Window {
            cwnd: segments * SEGMENT,
            ssthresh: SEGMENT,
        }
    }

    /// one full segment is acknowledged
    fn acknowledge(reno: &mut Reno, window: &mut Window) {
        let ack = Ack {
            now: Time::ZERO,
            mss: SEGMENT,
            acked: SEGMENT,
            srtt: Duration::ZERO,
            rtt: Duration::ZERO,
            ece: false,
            signal: None,
        };
        reno.on_ack(window, &ack);
    }

    /// RFC 5681, equation 3, with nothing rounded away. at 1,000 segments an
    /// acknowledgement is worth 1.46 bytes. 100 of them: 213,160,000 over a window
    /// that goes from 1,460,000 to 1,460,145 is 145.99 bytes
    #[test]
    fn a_smooth_window_loses_no_part_of_a_byte() {
        let (mut reno, mut window) = (Reno::new(Increase::PerAck, 1), avoiding(1_000));
        for _ in 0..100 {
            acknowledge(&mut reno, &mut window);
        }
        assert_eq!(window.cwnd, 1_000 * SEGMENT + 145);
        // below the threshold every byte counts, and a segment may carry the window past it
        window.ssthresh = window.cwnd + 1;
        acknowledge(&mut reno, &mut window);
        assert_eq!(window.cwnd, 1_001 * SEGMENT + 145);
    }

    const fn stepped(restart: bool, round_up: bool) -> Reno {
        Reno::new(Increase::PerWindow { restart, round_up }, u32::MAX)
    }

    /// a window of 3.5 segments has 3 in flight, and grows by one when these are acknowledged.
    /// in ns-2 it takes 4
    #[test]
    fn a_part_of_a_segment_counts_as_one_in_ns_2() {
        for (round_up, steps) in [
            (false, [0, 0, 1, 1, 1, 1, 2, 2, 2]),
            (true, [0, 0, 0, 1, 1, 1, 1, 1, 2]),
        ] {
            let (mut reno, mut window) = (stepped(true, round_up), avoiding(3));
            window.cwnd += SEGMENT / 2;
            for grown in steps {
                acknowledge(&mut reno, &mut window);
                assert_eq!(window.cwnd, (3 + grown) * SEGMENT + SEGMENT / 2);
            }
        }
    }

    /// Linux's way: a segment once a window is acknowledged, ten acknowledgements at ten
    /// segments and eleven at eleven
    #[test]
    fn a_stepped_window_grows_once_a_window_is_acknowledged() {
        let (mut reno, mut window) = (stepped(true, false), avoiding(10));
        for acknowledged in 1..=21 {
            acknowledge(&mut reno, &mut window);
            let grown = [0, 10, 21].iter().filter(|at| **at <= acknowledged).count() as u64 - 1;
            assert_eq!(window.cwnd, (10 + grown) * SEGMENT, "{acknowledged}");
        }
        // slow start ends at the threshold, and the rest of the bytes count above it
        let (mut reno, mut window) = (stepped(true, false), avoiding(3));
        window.ssthresh = 3 * SEGMENT + 730;
        acknowledge(&mut reno, &mut window);
        assert_eq!((window.cwnd, reno.cwnd_cnt), (3 * SEGMENT + 730, 730));
        // a cut starts the count again in Linux and not in ns-3. ssthresh is half of what
        // is unacknowledged, two segments at least
        for (restart, left) in [(true, 0), (false, 730)] {
            let mut cut = Reno {
                increase: stepped(restart, false).increase,
                ..reno
            };
            let ssthresh = cut.reduce(Cause::DupAcks, &window, 10 * SEGMENT, SEGMENT);
            assert_eq!((cut.cwnd_cnt, ssthresh), (left, 5 * SEGMENT));
            assert_eq!(
                cut.reduce(Cause::Timeout, &window, SEGMENT, SEGMENT),
                2 * SEGMENT
            );
        }
        // what was counted at a larger window is worth one segment and no more
        let (mut reno, mut window) = (stepped(true, false), avoiding(4));
        reno.cwnd_cnt = 9 * SEGMENT;
        acknowledge(&mut reno, &mut window);
        assert_eq!((window.cwnd, reno.cwnd_cnt), (5 * SEGMENT, SEGMENT));
    }
}
