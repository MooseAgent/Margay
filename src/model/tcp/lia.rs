//! linked increases (LIA, RFC 6356), the congestion avoidance of MPTCP: the subflows of a flow
//! grow no faster together than one TCP flow would on the best of their paths. slow start and
//! the reductions are Reno's

use super::Cause;
use super::congestion::{Ack, CongestionControl, Subflow, Window};

/// without `on_subflows` it is Reno, with an increase for every ACK
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Lia {
    /// `cwnd_total / alpha` of the RFC: the window of that one flow, in bytes
    linked: u64,
    /// bytes acknowledged times mss, less than one byte of cwnd
    cwnd_cnt: u64,
}

impl Lia {
    pub const fn new() -> Lia {
        Lia {
            linked: 0,
            cwnd_cnt: 0,
        }
    }
}

impl Default for Lia {
    fn default() -> Lia {
        Lia::new()
    }
}

impl CongestionControl for Lia {
    #[inline(always)]
    fn takes_deliveries(&self) -> bool {
        false
    }

    /// `alpha = cwnd_total * max(cwnd / rtt^2) / sum(cwnd / rtt)^2`, so `linked` is
    /// `cwnd * (sum(cwnd / rtt) / (cwnd / rtt))^2` for the subflow of that maximum
    fn on_subflows(&mut self, subflows: &[Subflow]) {
        let (mut total, mut best) = (0, None);
        for Subflow { window, srtt } in subflows {
            let ns = srtt.as_ps() / 1_000;
            if ns == 0 {
                continue;
            }
            // in 2^-32 bytes per ns
            let rate = window.saturating_mul(1 << 32) / ns;
            total += u128::from(rate);
            // cwnd / rtt^2 against cwnd / rtt^2, each times the RTTs of both
            let beats = |(other, of, _): (u64, u64, u64)| {
                u128::from(rate) * u128::from(of) > u128::from(other) * u128::from(ns)
            };
            if best.is_none_or(beats) {
                best = Some((rate, ns, *window));
            }
        }
        self.linked = best.map_or(0, |(rate, _, window)| {
            let share = (total << 20) / u128::from(rate.max(1));
            u64::try_from((u128::from(window) * share * share) >> 40).unwrap_or(u64::MAX)
        });
    }

    fn on_ack(&mut self, window: &mut Window, ack: &Ack) {
        let acked = ack.acked.min(ack.mss);
        if window.cwnd < window.ssthresh {
            window.cwnd += acked;
            return;
        }
        let per = window.cwnd.max(self.linked);
        self.cwnd_cnt += acked * ack.mss;
        window.cwnd += self.cwnd_cnt / per;
        self.cwnd_cnt %= per;
    }

    fn reduce(&mut self, _: Cause, _: &Window, flight: u64, mss: u64) -> u64 {
        (flight / 2).max(2 * mss)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::Duration;

    /// against the formula of the RFC, in floating point
    #[test]
    fn the_linked_window_is_that_of_the_rfc() {
        let cases: [&[(u64, u64)]; 5] = [
            &[(100_000, 50)],
            &[(100_000, 50), (100_000, 50)],
            &[(20_000, 10), (400_000, 200)],
            &[(1_460, 5), (3_000_000, 80), (90_000, 1_000)],
            &[(14_600, 100); 8],
        ];
        for case in cases {
            let subflows: Vec<_> = (case.iter())
                .map(|(window, us)| Subflow {
                    window: *window,
                    srtt: Duration::from_us(*us),
                })
                .collect();
            let mut lia = Lia::new();
            lia.on_subflows(&subflows);
            let each = || case.iter().map(|(window, us)| (*window as f64, *us as f64));
            let total: f64 = each().map(|(window, _)| window).sum();
            let most = each().map(|(window, rtt)| window / rtt / rtt);
            let sum: f64 = each().map(|(window, rtt)| window / rtt).sum();
            let alpha = total * most.fold(0.0, f64::max) / sum / sum;
            let (linked, want) = (lia.linked as f64, total / alpha);
            assert!(
                (linked / want - 1.0).abs() < 1e-3,
                "{case:?}: {linked}, want {want}"
            );
        }
    }
}
