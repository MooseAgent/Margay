//! cables that are cut with a packet on them. a port sends a packet ahead of its time, so the end
//! that hears it decides: a packet gets through if its cable is whole from its first bit to its
//! last. what has left a port by then arrives

use super::port::Port;
use crate::kernel::Time;

/// what a host, or a part of a switch, hears of its cables
#[derive(Clone, Default)]
pub(super) struct Cuts {
    cuts: Vec<Cut>,
    /// a packet that was on a cable as it was cut arrives no later
    until: Time,
}

#[derive(Clone, Copy)]
struct Cut {
    port: u32,
    from: Time,
    until: Time,
}

impl Cuts {
    /// there is something to look for
    #[inline(always)]
    pub(super) fn may_hit(&self, now: Time) -> bool {
        now <= self.until && !self.cuts.is_empty()
    }

    /// the cable at `port`, which is this one, is cut from now to `until`
    pub(super) fn begin<G: Copy>(&mut self, now: Time, at: &Port<G>, port: u32, until: Time) {
        let Some(latest) = at
            .last_arrival_after_cut(now, until)
            .filter(|_| now < until)
        else {
            return;
        };
        if now > self.until {
            self.cuts.clear();
        }
        self.until = self.until.max(latest);
        let from = now;
        self.cuts.push(Cut { port, from, until });
    }

    /// what comes over the cable at `port`, which is this one, has another speed from here on. a
    /// packet may have begun at that before a cut
    pub(super) fn at_speed<G: Copy>(&mut self, now: Time, at: &Port<G>, port: u32) {
        for cut in self.cuts.iter().filter(|cut| cut.port == port) {
            let latest = at.last_arrival_after_cut(now, cut.until);
            self.until = self.until.max(latest.unwrap_or_default());
        }
    }

    /// whether the packet that comes in now at `port`, which is this one, was on its cable as
    /// that was cut
    pub(super) fn hit<G: Copy>(&self, now: Time, at: &Port<G>, port: u32, bytes: u32) -> bool {
        let Some((first, last)) = at.sent_by_peer(now, bytes) else {
            return false;
        };
        let mut here = self.cuts.iter().filter(|cut| cut.port == port);
        here.any(|cut| first < cut.until && cut.from < last)
    }
}
