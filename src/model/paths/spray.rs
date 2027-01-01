//! a path for each packet: the entropy values (EVs) that a sender uses on one plane, and which of
//! them its next packet takes (UE 1.1, 3.6.16). the standard leaves the scheme to the
//! implementation: `Oblivious`, `Bitmap`, `Recycle` and `Reps` are uet-htsim's, and `Retire` is MRC's

use super::{Endpoint, Fate, Feedback, Outgoing, Path, PathSelection, Probed, Route};
use crate::kernel::{Duration, Time};
use crate::model::checks::{check_range, check_wait};
use crate::model::{HostId, Multipath, Random};
use std::collections::{BTreeSet, VecDeque};
use std::convert::Infallible;

/// each connection has EVs of its own, and learns by itself which are good
#[derive(Clone)]
pub struct Spray {
    spraying: Spraying,
    evs: u16,
    random: Random,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Spraying {
    /// 3.6.16.3: every EV once, then all again in another order
    Oblivious,
    /// 3.6.16.4: as `Oblivious`, but an EV is passed over once after its packet was
    /// marked, 4 times after it was trimmed, 15 times after it was lost
    Bitmap,
    /// EQDS: as `Oblivious`, but an EV is passed over once after a packet was marked or trimmed
    SkipOnce,
    /// the EV of an ACK without ECN-CE goes first. with none at hand, `Bitmap`
    Recycle,
    /// REPS (Bonato et al., arXiv 2407.21625): keeps the last `kept` EVs of ACKs without
    /// ECN-CE and uses each once. with none at hand, a random one. once a packet is lost it
    /// goes round those it has for `freeze`, and then starts over with 16 random ones
    Reps { kept: u16, freeze: Duration },
    /// an EV is passed over once after its packet was marked or trimmed. one that lost a
    /// packet is replaced by a spare, and is used again only after probes have come back.
    /// a sender has as many spares as it uses. without a spare it has one EV less, and
    /// without an EV it waits for the probes
    Retire {
        /// how many in a row must come back
        probes: u32,
        /// from one to the next, longer than an RTT
        interval: Duration,
    },
}

/// the EVs of one connection at one port, each by its index
#[derive(Clone, Debug)]
pub struct EvSet {
    spraying: Spraying,
    evs: Evs,
    in_use: Vec<u16>,
    /// per EV: times it is still to be passed over
    skip: Box<[u8]>,
    /// how many to use at a time
    wanted: u16,
    /// place in the round over `in_use`, and what the places of this round are xored with
    at: u32,
    xor: u32,
    kept: Kept,
}

/// what only one way to spray keeps
#[derive(Clone, Debug)]
enum Kept {
    Nothing,
    /// `Recycle`: to use again first, oldest first
    Good(VecDeque<u16>),
    Ring(Box<Ring>),
    Retired(Box<Retired>),
}

/// `Spraying::Retire`
#[derive(Clone, Debug)]
struct Retired {
    spare: VecDeque<u16>,
    bad: Vec<Bad>,
    /// where probes go: the port and the host
    to: (u32, HostId),
    /// when the latest left
    asked: Time,
    /// a timer is pending for the next
    waits: bool,
}

/// the EVs that REPS keeps
#[derive(Clone, Default, Debug)]
struct Ring {
    /// the oldest makes room for the next
    evs: Vec<u16>,
    /// where the next goes
    head: usize,
    /// how many of the latest were not used yet
    fresh: usize,
    /// frozen until then, and which is next
    frozen: Option<(Time, usize)>,
    /// packets still to go on random EVs
    explore: u32,
}

/// the entropy value of an index
#[derive(Clone, Debug)]
enum Evs {
    /// this plus the index. switches hash it, so any numbers do
    From(u32),
    Listed(Box<[u32]>),
}

/// an EV that lost a packet: ASSUMED_BAD in MRC
#[derive(Clone, Copy, Debug)]
struct Bad {
    index: u16,
    /// probes in a row that came back
    passed: u32,
    /// the latest probe is not back
    out: bool,
}

impl Spray {
    /// each connection uses `evs` EVs at a time on each plane, and draws them from `random`
    #[track_caller]
    pub fn new(spraying: Spraying, evs: u16, random: Random) -> Spray {
        check_range("evs", evs, 1..=u16::MAX);
        match spraying {
            Spraying::Reps { kept, .. } => check_range("kept", kept, 1..=u16::MAX),
            Spraying::Retire { probes, interval } => {
                // as many again are spares
                check_range("evs", evs, 1..=u16::MAX / 2);
                check_range("probes", probes, 1..=u32::MAX);
                check_wait("interval", interval);
            }
            _ => {}
        }
        Spray {
            spraying,
            evs,
            random,
        }
    }
}

impl PathSelection for Spray {
    type Connection = EvSet;
    type Message = Infallible;
    type Timer = ();

    const HANDLES_INIT: bool = false;

    fn connect<E: Endpoint<Spray>>(&mut self, route: Route, endpoint: &mut E) -> EvSet {
        let directory = endpoint.directory();
        let routes = (directory.multipath(), directory.paths(route.from, route.to));
        let to = (route.port, route.host);
        EvSet::new((self.spraying, self.evs), routes, to, &mut self.random)
    }

    #[inline(always)]
    fn next<E: Endpoint<Spray>>(
        &mut self,
        evs: &mut EvSet,
        _: Outgoing,
        endpoint: &mut E,
    ) -> Option<Path> {
        if let Kept::Retired(_) = evs.kept {
            evs.keep_probing(endpoint);
            if evs.in_use.is_empty() {
                return None;
            }
        }
        Some(evs.next(&mut self.random))
    }

    #[inline(always)]
    fn feedback<E: Endpoint<Spray>>(
        &mut self,
        evs: &mut EvSet,
        feedback: Feedback,
        endpoint: &mut E,
    ) {
        if evs.feedback(endpoint.now(), feedback.path, feedback.fate) {
            evs.keep_probing(endpoint);
        }
    }

    fn probed<E: Endpoint<Spray>>(&mut self, evs: Option<&mut EvSet>, probed: Probed, _: &mut E) {
        if let Some(evs) = evs {
            evs.passed(probed.path, probed.sent);
        }
    }

    fn timer<E: Endpoint<Spray>>(&mut self, evs: Option<&mut EvSet>, (): (), endpoint: &mut E) {
        if let Some(evs) = evs {
            evs.probe(endpoint);
        }
    }
}

impl EvSet {
    /// `evs`: how many to use at a time. `multipath` and `paths`: what an entropy value means to the
    /// switches, and the shortest paths to the receiver. with source routing an EV is a path, and
    /// each path has as many EVs as any other
    fn new(
        (spraying, evs): (Spraying, u16),
        (multipath, paths): (Multipath, u32),
        to: (u32, HostId),
        random: &mut Random,
    ) -> EvSet {
        let spares = match spraying {
            Spraying::Retire { .. } => evs,
            _ => 0,
        };
        let count = evs + spares;
        let (known, count) = match multipath {
            Multipath::SourceRouting => {
                let routed = sample(count.into(), paths.max(1), random);
                let each = usize::from(count) / routed.len();
                let listed: Box<[u32]> = vec![routed; each].concat().into();
                let count = listed.len() as u16;
                (Evs::Listed(listed), count)
            }
            _ => (Evs::From(random.next() as u32), count),
        };
        let wanted = evs.min(count);
        let kept = match spraying {
            Spraying::Oblivious | Spraying::Bitmap | Spraying::SkipOnce => Kept::Nothing,
            Spraying::Recycle => Kept::Good(VecDeque::new()),
            Spraying::Reps { .. } => Kept::Ring(Box::default()),
            Spraying::Retire { .. } => Kept::Retired(Box::new(Retired {
                spare: (wanted..count).collect(),
                bad: Vec::new(),
                to,
                asked: Time::ZERO,
                waits: false,
            })),
        };
        EvSet {
            spraying,
            evs: known,
            wanted,
            in_use: (0..wanted).collect(),
            at: 0,
            xor: random.below(u64::from(wanted).next_power_of_two()) as u32,
            skip: vec![0; count.into()].into(),
            kept,
        }
    }

    /// EVs that lost a packet and are not used now. `Spraying::Retire` only
    pub fn retired(&self) -> usize {
        match &self.kept {
            Kept::Retired(retired) => retired.bad.len(),
            _ => 0,
        }
    }

    /// the EV of the next packet. only while one is in use
    fn next(&mut self, random: &mut Random) -> Path {
        let index = match &mut self.kept {
            Kept::Ring(ring) => {
                (ring.next()).unwrap_or_else(|| random.below(self.in_use.len() as u64) as u16)
            }
            Kept::Good(good) => good.pop_front().unwrap_or_else(|| self.in_turn(random)),
            Kept::Nothing | Kept::Retired(_) => self.in_turn(random),
        };
        self.path(index)
    }

    fn path(&self, index: u16) -> Path {
        let entropy = self.value(index);
        Path { index, entropy }
    }

    fn value(&self, index: u16) -> u32 {
        match &self.evs {
            Evs::From(first) => first.wrapping_add(index.into()),
            Evs::Listed(listed) => listed[usize::from(index)],
        }
    }

    /// the next EV that is not to be passed over. if all are, the last one looked at
    fn in_turn(&mut self, random: &mut Random) -> u16 {
        let mut index = self.step(random);
        for _ in 1..self.in_use.len() {
            let skip = &mut self.skip[usize::from(index)];
            if *skip == 0 {
                break;
            }
            *skip -= 1;
            index = self.step(random);
        }
        index
    }

    /// the next EV of the round. after the last, a new round in another order
    fn step(&mut self, random: &mut Random) -> u16 {
        let places = (self.in_use.len() as u32).next_power_of_two();
        loop {
            if self.at >= places {
                (self.at, self.xor) = (0, random.below(places.into()) as u32);
            }
            let place = (self.at ^ self.xor) & (places - 1);
            self.at += 1;
            if let Some(index) = self.in_use.get(place as usize) {
                return *index;
            }
        }
    }

    /// what became of a packet on EV `index`. true if the EV has just been given up
    fn feedback(&mut self, now: Time, index: u16, fate: Fate) -> bool {
        let retire = matches!(self.spraying, Spraying::Retire { .. });
        let times = match (fate, self.spraying, &mut self.kept) {
            (_, Spraying::Reps { kept, freeze }, Kept::Ring(ring)) => {
                ring.feedback(now, (index, fate), kept, freeze);
                return false;
            }
            (Fate::Good, _, Kept::Good(good)) => {
                good.push_back(index);
                return false;
            }
            (Fate::Good, ..) | (_, Spraying::Oblivious, _) => return false,
            (Fate::Lost, Spraying::SkipOnce, _) => return false,
            (Fate::Lost, ..) if retire => return self.give_up(index),
            (Fate::Marked, ..) => 1,
            (Fate::Trimmed, ..) => 4,
            (Fate::Lost, ..) => 15,
        };
        let skip = &mut self.skip[usize::from(index)];
        *skip = match retire || self.spraying == Spraying::SkipOnce {
            true => 1,
            false => (*skip + times).min(15),
        };
        false
    }

    fn give_up(&mut self, index: u16) -> bool {
        let Some(place) = self.in_use.iter().position(|used| *used == index) else {
            return false;
        };
        let Kept::Retired(retired) = &mut self.kept else {
            return false;
        };
        retired.bad.push(Bad {
            index,
            passed: 0,
            out: false,
        });
        self.skip[usize::from(index)] = 0;
        match retired.spare.pop_front() {
            Some(spare) => self.in_use[place] = spare,
            None => {
                self.in_use.swap_remove(place);
            }
        }
        true
    }

    /// a probe is to go out while an EV is given up, unless one is on its way to
    fn keep_probing(&mut self, endpoint: &mut impl Endpoint<Spray>) {
        let (Spraying::Retire { interval, .. }, Kept::Retired(retired)) =
            (self.spraying, &mut self.kept)
        else {
            return;
        };
        if !retired.bad.is_empty() && !std::mem::replace(&mut retired.waits, true) {
            endpoint.timer(interval, ());
        }
    }

    /// a probe for every EV given up, if the connection has use for it. one whose last probe is
    /// not back starts to count again
    fn probe(&mut self, endpoint: &mut impl Endpoint<Spray>) {
        let Kept::Retired(retired) = &mut self.kept else {
            return;
        };
        retired.waits = false;
        if !endpoint.has_data() {
            return;
        }
        let (port, host) = retired.to;
        for bad in &mut retired.bad {
            if std::mem::replace(&mut bad.out, true) {
                bad.passed = 0;
            }
        }
        let bad: Vec<u16> = retired.bad.iter().map(|bad| bad.index).collect();
        let sent = bad
            .iter()
            .map(|index| endpoint.probe(port, host, self.path(*index)));
        let asked = sent.last();
        if let (Some(asked), Kept::Retired(retired)) = (asked, &mut self.kept) {
            retired.asked = asked;
        }
        self.keep_probing(endpoint);
    }

    /// the probe on EV `index` that left at `sent` came back
    fn passed(&mut self, index: u16, sent: Time) {
        let (Spraying::Retire { probes, .. }, Kept::Retired(retired)) =
            (self.spraying, &mut self.kept)
        else {
            return;
        };
        // an earlier one says nothing of now
        let place = retired.bad.iter().position(|bad| bad.index == index);
        let Some(place) = place.filter(|_| sent == retired.asked) else {
            return;
        };
        let bad = &mut retired.bad[place];
        // two answers to one probe count once
        bad.passed += u32::from(std::mem::take(&mut bad.out));
        if bad.passed < probes {
            return;
        }
        retired.bad.remove(place);
        match self.in_use.len() < self.wanted.into() {
            true => self.in_use.push(index),
            false => retired.spare.push_back(index),
        }
    }
}

impl Ring {
    /// none: take a random one
    fn next(&mut self) -> Option<u16> {
        if self.explore > 0 {
            self.explore -= 1;
            return None;
        }
        let count = self.evs.len();
        if let Some((_, at)) = &mut self.frozen {
            let ev = self.evs.get(*at).copied()?;
            *at = (*at + 1) % count;
            self.fresh = self.fresh.saturating_sub(1);
            return Some(ev);
        }
        let back = self.fresh.checked_sub(1)?;
        // the oldest of the fresh ones
        let ev = self.evs[(self.head + count - self.fresh) % count];
        self.fresh = back;
        Some(ev)
    }

    fn feedback(&mut self, now: Time, (ev, fate): (u16, Fate), kept: u16, freeze: Duration) {
        if fate == Fate::Lost && self.frozen.is_none() && self.explore == 0 {
            self.frozen = Some((now.saturating_add(freeze), 0));
        }
        if self.frozen.is_some_and(|(until, _)| now > until) {
            *self = Ring {
                explore: 16,
                ..Ring::default()
            };
        }
        if fate == Fate::Good {
            match self.evs.get_mut(self.head) {
                Some(oldest) => *oldest = ev,
                None => self.evs.push(ev),
            }
            self.head = (self.head + 1) % usize::from(kept);
            self.fresh = (self.fresh + 1).min(self.evs.len());
        }
    }
}

/// `count` different numbers below `below`, or all if there are fewer, in random order:
/// Floyd's algorithm, then a shuffle
fn sample(count: u32, below: u32, random: &mut Random) -> Vec<u32> {
    let mut chosen = BTreeSet::new();
    for last in below - count.min(below)..below {
        let any = random.below(u64::from(last) + 1) as u32;
        if !chosen.insert(any) {
            chosen.insert(last);
        }
    }
    let mut chosen: Vec<u32> = chosen.into_iter().collect();
    for left in (1..chosen.len()).rev() {
        chosen.swap(left, random.below(left as u64 + 1) as usize);
    }
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Directory;

    const HASHED: (Multipath, u32) = (Multipath::Ecmp, 4);
    const INTERVAL: Duration = Duration::from_us(1);
    const RETIRE: Spraying = Spraying::Retire {
        probes: 3,
        interval: INTERVAL,
    };
    const TO: (u32, HostId) = (1, HostId(9));

    fn set(spraying: Spraying, evs: u16, routes: (Multipath, u32), random: &mut Random) -> EvSet {
        EvSet::new((spraying, evs), routes, TO, random)
    }

    /// the EVs of the next `packets` packets, by index
    fn take(paths: &mut EvSet, packets: usize, random: &mut Random) -> Vec<u16> {
        (0..packets).map(|_| paths.next(random).index).collect()
    }

    /// a host at some time, with the probes that left since it was asked, and a timer that is pending
    #[derive(Default)]
    struct Desk {
        now: Time,
        probes: Vec<Path>,
        timer: Option<Time>,
    }

    impl Endpoint<Spray> for Desk {
        fn now(&self) -> Time {
            self.now
        }
        fn host(&self) -> HostId {
            HostId(0)
        }
        fn directory(&self) -> &Directory {
            unreachable!("no connection begins")
        }
        fn has_data(&self) -> bool {
            true
        }
        fn probe(&mut self, port: u32, to: HostId, path: Path) -> Time {
            assert_eq!((port, to), TO);
            self.probes.push(path);
            self.now
        }
        fn send_message(&mut self, _: u32, _: HostId, _: Path, _: u32, message: Infallible) {
            match message {}
        }
        fn timer(&mut self, delay: Duration, (): ()) {
            assert_eq!(self.timer.replace(self.now + delay), None);
        }
    }

    impl Desk {
        /// what becomes of a packet on EV `index`. whether the EV is given up
        fn lost(&mut self, paths: &mut EvSet, index: u16) -> bool {
            let is_given_up = paths.feedback(self.now, index, Fate::Lost);
            paths.keep_probing(self);
            is_given_up
        }

        /// the timer fires. the EVs whose probes leave
        fn probes(&mut self, paths: &mut EvSet) -> Vec<Path> {
            self.now = self.timer.take().expect("an EV is given up");
            paths.probe(self);
            std::mem::take(&mut self.probes)
        }
    }

    fn sorted<T: Ord>(mut all: Vec<T>) -> Vec<T> {
        all.sort_unstable();
        all
    }

    #[test]
    fn a_round_takes_every_ev_once() {
        let mut random = Random::new(1, 0, 0);
        let mut paths = set(Spraying::Oblivious, 64, HASHED, &mut random);
        let first = take(&mut paths, 64, &mut random);
        let second = take(&mut paths, 64, &mut random);
        assert_ne!(first, second);
        assert_eq!(sorted(first), (0..64).collect::<Vec<u16>>());
        assert_eq!(sorted(second), (0..64).collect::<Vec<u16>>());
    }

    /// source routing. of 64 EVs over 48 paths 48 are left, one each. over 20 paths there
    /// are 60, three each
    #[test]
    fn a_round_takes_every_path_as_often() {
        for (count, each) in [(48, 1), (20, 3)] {
            let mut random = Random::new(1, 0, 0);
            let routed = (Multipath::SourceRouting, count);
            let mut paths = set(Spraying::Bitmap, 64, routed, &mut random);
            for _ in 0..3 {
                let mut taken = vec![0; count as usize];
                for _ in 0..count * each {
                    taken[paths.next(&mut random).entropy as usize] += 1;
                }
                assert!(taken.iter().all(|times| *times == each), "{taken:?}");
            }
        }
    }

    /// a round comes to every EV once, and one to pass over is passed over as many times.
    /// of 8 EVs, one whose packet was marked is out for 1 round, trimmed for 4 and lost for
    /// 15, of 7 packets each, and is back in the round after
    #[test]
    fn an_ev_sits_out_its_rounds() {
        let sits_out = [(Fate::Marked, 1), (Fate::Trimmed, 4), (Fate::Lost, 15)];
        for (seed, (feedback, rounds)) in (0..50).flat_map(|seed| sits_out.map(|out| (seed, out))) {
            let mut random = Random::new(seed, 0, 0);
            let mut paths = set(Spraying::Bitmap, 8, HASHED, &mut random);
            assert!(!paths.feedback(Time::ZERO, 5, feedback));
            let out = take(&mut paths, 7 * rounds, &mut random);
            assert!(!out.contains(&5), "{feedback:?}: {out:?}");
            let back = take(&mut paths, 8, &mut random);
            assert_eq!(sorted(back), (0..8).collect::<Vec<u16>>());
        }
    }

    /// REPS with room for 3: the oldest that was not used yet goes first and goes once. after
    /// a loss it goes round what it has, and 10 us later over 16 random ones to new ones
    #[test]
    fn a_ring_keeps_the_latest() {
        let us = |us| Time::ZERO + Duration::from_us(us);
        let mut ring = Ring::default();
        let good = |ring: &mut Ring, now, ev| {
            ring.feedback(us(now), (ev, Fate::Good), 3, Duration::from_us(10));
        };
        assert_eq!(ring.next(), None);
        for ev in [5, 6, 7, 8] {
            good(&mut ring, 0, ev);
        }
        assert_eq!([(); 2].map(|_| ring.next()), [Some(6), Some(7)]);
        good(&mut ring, 1, 9);
        assert_eq!([(); 3].map(|_| ring.next()), [Some(8), Some(9), None]);
        ring.feedback(us(2), (1, Fate::Lost), 3, Duration::from_us(10));
        // places 0 to 2 hold 8, 9 and 7
        let round = [(); 4].map(|_| ring.next());
        assert_eq!(round, [Some(8), Some(9), Some(7), Some(8)]);
        good(&mut ring, 13, 4);
        assert_eq!([(); 16].map(|_| ring.next()), [None; 16]);
        assert_eq!([(); 2].map(|_| ring.next()), [Some(4), None]);
    }

    #[test]
    fn a_good_ev_goes_first() {
        let mut random = Random::new(1, 0, 0);
        let mut paths = set(Spraying::Recycle, 16, HASHED, &mut random);
        paths.feedback(Time::ZERO, 9, Fate::Good);
        paths.feedback(Time::ZERO, 3, Fate::Good);
        paths.feedback(Time::ZERO, 4, Fate::Marked);
        assert_eq!(take(&mut paths, 2, &mut random), [9, 3]);
        let rest = take(&mut paths, 15, &mut random);
        assert!(!rest.contains(&4), "{rest:?}");
    }

    /// with every EV marked there is nothing better to move to: the next packet goes out
    /// all the same, and the marks are used up
    #[test]
    fn marks_on_every_ev_stop_none() {
        let mut random = Random::new(1, 0, 0);
        let mut paths = set(Spraying::Bitmap, 8, HASHED, &mut random);
        for index in 0..8 {
            paths.feedback(Time::ZERO, index, Fate::Marked);
        }
        let last = take(&mut paths, 1, &mut random)[0];
        let left = (0..8).filter(|index| paths.skip[*index] > 0);
        assert_eq!(left.collect::<Vec<_>>(), [usize::from(last)]);
    }

    /// 100 paths, 8 in use and 8 to spare. one that loses a packet goes, and a spare
    /// takes its place. it is a spare again once 3 probes in a row have come back, each before the
    /// next one left
    #[test]
    fn an_ev_that_lost_a_packet_is_probed_before_it_returns() {
        let mut random = Random::new(3, 0, 0);
        let mut desk = Desk::default();
        let routed = (Multipath::SourceRouting, 100);
        let mut paths = set(RETIRE, 8, routed, &mut random);
        let evs: BTreeSet<u32> = (0..8).map(|_| paths.next(&mut random).entropy).collect();
        assert!(evs.len() == 8 && evs.iter().all(|ev| *ev < 100));
        assert!(desk.lost(&mut paths, 2));
        assert!(!desk.lost(&mut paths, 2), "known already");
        let now = sorted(take(&mut paths, 8, &mut random));
        assert_eq!(now, [0, 1, 3, 4, 5, 6, 7, 8]);
        // two come back, one does not, or too late, and the count starts again
        for back in [true, true, false, true, true] {
            let before = desk.now;
            assert_eq!(desk.probes(&mut paths), [paths.path(2)]);
            paths.passed(2, before);
            if back {
                paths.passed(2, desk.now);
                paths.passed(2, desk.now);
            }
            assert_eq!(paths.retired(), 1);
        }
        desk.probes(&mut paths);
        paths.passed(2, desk.now);
        assert_eq!(paths.retired(), 0);
        assert_eq!(sorted(take(&mut paths, 8, &mut random)), now);
        // no more are to come
        assert!(desk.probes(&mut paths).is_empty() && desk.timer.is_none());
        // the last of eight spares: seven others go first
        for index in now {
            assert!(desk.lost(&mut paths, index));
        }
        let now = sorted(take(&mut paths, 8, &mut random));
        assert_eq!(now, [2, 9, 10, 11, 12, 13, 14, 15]);
    }

    /// four EVs in use and four to spare. once five have lost a packet, three are left and
    /// go on in turn. the first to pass its probes is the fourth again. without any there is
    /// nothing to use
    #[test]
    fn without_a_spare_the_others_go_on() {
        let mut random = Random::new(3, 0, 0);
        let mut desk = Desk::default();
        let mut paths = set(RETIRE, 4, (Multipath::SourceRouting, 4), &mut random);
        assert!((0..5).all(|index| desk.lost(&mut paths, index)));
        for _ in 0..3 {
            assert_eq!(sorted(take(&mut paths, 3, &mut random)), [5, 6, 7]);
            assert_eq!(desk.probes(&mut paths).len(), 5);
            paths.passed(1, desk.now);
        }
        let mut seen = take(&mut paths, 8, &mut random);
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen, [1, 5, 6, 7]);
        for index in seen {
            assert!(!paths.in_use.is_empty() && desk.lost(&mut paths, index));
        }
        assert!(paths.in_use.is_empty());
    }

    #[test]
    fn a_sample_has_no_number_twice() {
        let mut random = Random::new(5, 0, 0);
        for (count, below) in [
            (10, 10),
            (10, 11),
            (10, 1_000),
            (20, 7),
            (0, 5),
            (3, u32::MAX),
        ] {
            let some = sample(count, below, &mut random);
            assert_eq!(some.len() as u32, count.min(below));
            assert!(some.iter().all(|one| *one < below));
            assert_eq!(some.iter().collect::<BTreeSet<_>>().len(), some.len());
        }
    }
}
