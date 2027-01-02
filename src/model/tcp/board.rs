//! what a sender with SACK (RFC 2018) knows of its segments: which have arrived, which are
//! lost as RACK has it (RFC 8985), which goes next, and how fast the path delivers
//! (draft-ietf-ccwg-bbr, section 4.1)

use super::Tdn;
use super::congestion::{LostSegment, RateSample};
use crate::kernel::{Duration, Time};
use crate::model::Rate;
use std::collections::VecDeque;
use std::ops::Range;

/// a segment goes by its number: `n` starts at byte `n * mss`
#[derive(Clone)]
pub(super) struct Board {
    mss: u64,
    /// of the flow, in bytes
    size: u64,
    /// `snd_una`
    una: u64,
    /// `una` and all that left after it
    segments: VecDeque<Sent>,
    /// to be sent again, in the order found. void once it has arrived
    lost: VecDeque<u64>,
    /// all that were ever taken for lost
    lost_bytes: u64,
    /// bytes that have arrived, and when the last of them did
    delivered: u64,
    delivered_at: Time,
    /// when the segment left that the last rate sample was for
    first_sent: Time,
    /// until `delivered` has reached this, samples say less than the path could do
    app_limited_until: u64,
    /// of the TDN in use
    lane: Lane,
    others: Vec<Lane>,
}

/// the segments that left in one TDN, by the last time each did
#[derive(Clone)]
struct Lane {
    tdn: Tdn,
    /// bytes sent, and neither arrived nor lost
    in_flight: u64,
    /// segments that have arrived after one that has not
    sacked: u32,
    /// everything before it has arrived, is lost, left more than once, or in another TDN
    oldest: u64,
    /// what left again, and when. void once it has arrived or left again since
    again: VecDeque<(Time, u64)>,
    min_rtt: Duration,
    /// of what has arrived, the segment that left last, and its RTT
    rack: (Time, u64),
    rack_rtt: Duration,
    /// one past the highest number that has arrived
    fack: u64,
    /// a segment that left once has arrived after a later one
    reordered: bool,
    /// the window for reordering, in quarters of `min_rtt`. it grows once `una` has passed
    /// `grown`, and is back at one after so many recoveries (RFC 8985, 6.2)
    window: u64,
    grown: u64,
    recoveries: u8,
    /// bytes the last ACK was the first to tell of
    news: u64,
    /// when the next segment is due to be taken for lost
    due: Option<Time>,
}

impl Lane {
    fn new(tdn: Tdn) -> Lane {
        Lane {
            tdn,
            in_flight: 0,
            sacked: 0,
            oldest: 0,
            again: VecDeque::new(),
            min_rtt: Duration::MAX,
            rack: (Time::ZERO, 0),
            rack_rtt: Duration::ZERO,
            fack: 0,
            reordered: false,
            window: 1,
            grown: 0,
            recoveries: 0,
            news: 0,
            due: None,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Sent {
    at: Time,
    fate: Fate,
    /// it left more than once
    again: bool,
    app_limited: bool,
    tdn: Tdn,
    /// what the board had when it left. it counts in `in_flight` itself
    delivered: u64,
    delivered_at: Time,
    first_sent: Time,
    in_flight: u64,
    lost_bytes: u64,
    /// once it has arrived, a later number up to which all have
    skip: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fate {
    InFlight,
    Lost,
    Arrived,
}

impl Board {
    /// `tdns` of them, with the first in use
    pub fn new(mss: u64, size: u64, now: Time, tdns: u8) -> Board {
        Board {
            mss,
            size,
            una: 0,
            segments: VecDeque::new(),
            lost: VecDeque::new(),
            lost_bytes: 0,
            delivered: 0,
            delivered_at: now,
            first_sent: now,
            app_limited_until: 0,
            lane: Lane::new(Tdn(0)),
            others: (1..tdns).map(|tdn| Lane::new(Tdn(tdn))).collect(),
        }
    }

    /// the flow is `bytes` longer. it was a whole number of segments
    pub fn extend(&mut self, bytes: u64) {
        self.size += bytes;
    }

    /// from now on segments leave in `tdn`, and what is asked is about those that did
    pub fn use_tdn(&mut self, tdn: Tdn) {
        if let Some(other) = self.others.iter_mut().find(|lane| lane.tdn == tdn) {
            std::mem::swap(&mut self.lane, other);
        }
    }

    #[inline(always)]
    fn lane(&mut self, tdn: Tdn) -> &mut Lane {
        if self.lane.tdn != tdn
            && let Some(at) = self.others.iter().position(|lane| lane.tdn == tdn)
        {
            return &mut self.others[at];
        }
        &mut self.lane
    }

    pub fn in_flight(&self) -> u64 {
        self.lane.in_flight
    }

    pub fn in_flight_in_all(&self) -> u64 {
        let others = self.others.iter().map(|lane| lane.in_flight);
        self.lane.in_flight + others.sum::<u64>()
    }

    /// segments, and when the first of them left. each may arrive twice, if what was taken
    /// for lost was not
    pub fn retransmits_in_flight(&self) -> (u32, Option<Time>) {
        let again = |sent: &&Sent| sent.again && sent.fate == Fate::InFlight;
        let left = || self.segments.iter().filter(again).map(|sent| sent.at);
        (left().count() as u32, left().min())
    }

    /// bytes the last ACK was the first to tell of
    pub fn news(&self) -> u64 {
        self.lane.news
    }

    /// the same of every TDN
    pub fn news_of_all(&self) -> u64 {
        self.news() + self.others.iter().map(|lane| lane.news).sum::<u64>()
    }

    /// when the next segment of any TDN is due to be taken for lost
    pub fn due(&self) -> Option<Time> {
        let others = self.others.iter().filter_map(|lane| lane.due);
        self.lane.due.into_iter().chain(others).min()
    }

    pub fn delivered(&self) -> u64 {
        self.delivered
    }

    /// something has arrived after a segment that has not
    pub fn has_gap(&self) -> bool {
        self.lane.sacked > 0 || self.others.iter().any(|lane| lane.sacked > 0)
    }

    /// number after the last one sent
    fn end(&self) -> u64 {
        self.una + self.segments.len() as u64
    }

    fn sent(&mut self, number: u64) -> &mut Sent {
        &mut self.segments[(number - self.una) as usize]
    }

    fn bytes(&self, number: u64) -> u64 {
        self.mss.min(self.size - number * self.mss)
    }

    /// the segment to send next, by its first byte: the first of the lost, else a new one
    pub fn next(&mut self) -> Option<u64> {
        while let Some(&number) = self.lost.front() {
            if number >= self.una && self.sent(number).fate == Fate::Lost {
                return Some(number * self.mss);
            }
            self.lost.pop_front();
        }
        let new = self.end() * self.mss;
        (new < self.size).then_some(new)
    }

    /// the first that left once and is still in flight
    pub fn left_once(&mut self) -> Option<u64> {
        self.lane.oldest = self.lane.oldest.max(self.una);
        while self.lane.oldest < self.end() {
            let sent = *self.sent(self.lane.oldest);
            if sent.fate == Fate::InFlight && !sent.again {
                return Some(self.lane.oldest * self.mss);
            }
            self.lane.oldest += 1;
        }
        None
    }

    /// the last one sent, by its first byte
    pub fn last(&self) -> u64 {
        (self.end() - 1) * self.mss
    }

    /// the segment at `seq` leaves. returns the TDN it last left in, if it left before
    pub fn leaves(&mut self, seq: u64, now: Time) -> Option<Tdn> {
        let (number, bytes) = (seq / self.mss, self.bytes(seq / self.mss));
        if self.segments.is_empty() {
            (self.first_sent, self.delivered_at) = (now, now);
        }
        let again = number < self.end();
        let before = again.then(|| *self.sent(number));
        // `left_once` and the probe of RFC 8985 send one that is still in flight
        if let Some(sent) = before.filter(|sent| sent.fate == Fate::InFlight) {
            self.lane(sent.tdn).in_flight -= bytes;
        }
        self.lane.in_flight += bytes;
        let sent = Sent {
            at: now,
            fate: Fate::InFlight,
            again,
            app_limited: self.delivered < self.app_limited_until,
            delivered: self.delivered,
            delivered_at: self.delivered_at,
            first_sent: self.first_sent,
            in_flight: self.lane.in_flight,
            lost_bytes: self.lost_bytes,
            skip: number + 1,
            tdn: self.lane.tdn,
        };
        if again {
            *self.sent(number) = sent;
            self.lane.again.push_back((now, number));
        } else {
            self.segments.push_back(sent);
        }
        before.map(|sent| sent.tdn)
    }

    /// what is in flight now will say nothing of what the path could do
    pub fn mark_app_limited(&mut self) {
        self.app_limited_until = self.delivered + self.lane.in_flight.max(1);
    }

    /// an ACK up to byte `ack` and for the bytes of `sack`, brought about by a segment that
    /// left at `ts`. returns the segment that left last of those that it is the first to tell of
    #[inline]
    pub fn acknowledge(&mut self, now: Time, ack: u64, sack: Range<u64>, ts: Time) -> Option<Sent> {
        let mut newest = None;
        self.lane.news = 0;
        self.others.iter_mut().for_each(|lane| lane.news = 0);
        let until = ack.div_ceil(self.mss);
        while self.una < until {
            let sent = *self.sent(self.una);
            if sent.fate == Fate::Arrived {
                self.lane(sent.tdn).sacked -= 1;
            } else {
                self.arrives(self.una, now, ts, &mut newest);
            }
            self.segments.pop_front();
            self.una += 1;
        }
        let end = sack.end.div_ceil(self.mss).min(self.end());
        let mut number = self.not_arrived(sack.start / self.mss);
        while number < end {
            self.arrives(number, now, ts, &mut newest);
            let tdn = self.sent(number).tdn;
            self.lane(tdn).sacked += 1;
            number = self.not_arrived(number);
        }
        newest.map(|(_, sent)| sent)
    }

    /// the first from `number` on that is not known to have arrived
    fn not_arrived(&mut self, number: u64) -> u64 {
        let number = number.max(self.una);
        let mut at = number;
        while at < self.end() && self.sent(at).fate == Fate::Arrived {
            at = self.sent(at).skip;
        }
        if at > number {
            self.sent(number).skip = at;
        }
        at
    }

    fn arrives(&mut self, number: u64, now: Time, ts: Time, newest: &mut Option<(u64, Sent)>) {
        let bytes = self.bytes(number);
        let sent = *self.sent(number);
        self.sent(number).fate = Fate::Arrived;
        self.delivered += bytes;
        self.delivered_at = now;
        if newest.is_none_or(|(last, known)| (sent.at, number) > (known.at, last)) {
            *newest = Some((number, sent));
            self.first_sent = sent.at;
        }
        let lane = self.lane(sent.tdn);
        if sent.fate == Fate::InFlight {
            lane.in_flight -= bytes;
        }
        lane.news += bytes;
        // an ACK of what left before it left again is for the time before. RFC 8985 also takes
        // an RTT below the least so far for one, but a short segment has that, and the echo is
        // exact here
        let rtt = now - sent.at;
        if !sent.again || ts >= sent.at {
            lane.min_rtt = lane.min_rtt.min(rtt);
            if (sent.at, number) >= lane.rack {
                (lane.rack, lane.rack_rtt) = ((sent.at, number), rtt);
            }
        }
        if number >= lane.fack {
            lane.fack = number + 1;
        } else if !sent.again {
            lane.reordered = true;
        }
    }

    /// the rate of delivery from when `sent` left to `now`. a sample over less than an RTT is none
    pub fn sample(&self, sent: Sent, now: Time) -> Option<RateSample> {
        let interval = (sent.at - sent.first_sent).max(now - sent.delivered_at);
        let delivered = self.delivered - sent.delivered;
        (interval >= self.lane.min_rtt && interval > Duration::ZERO).then(|| RateSample {
            rate: Rate::per(delivered, interval),
            prior_delivered: sent.delivered,
            delivered,
            in_flight: sent.in_flight,
            lost: self.lost_bytes - sent.lost_bytes,
            app_limited: sent.app_limited,
        })
    }

    /// how much later than the others a segment may arrive and not be taken for lost
    pub fn reordering_window(&self, recovering: bool, srtt: Duration) -> Duration {
        let lane = &self.lane;
        if !lane.reordered && (recovering || lane.sacked >= 3) {
            Duration::ZERO
        } else {
            Duration::from_ps(lane.min_rtt.as_ps() / 4 * lane.window).min(srtt)
        }
    }

    /// what left again for nothing has arrived too: the window grows, once in an RTT
    pub fn arrived_twice(&mut self) {
        if self.una >= self.lane.grown {
            (self.lane.grown, self.lane.recoveries) = (self.end(), 16);
            self.lane.window += 1;
        }
    }

    pub fn recovered(&mut self) {
        self.lane.recoveries = self.lane.recoveries.saturating_sub(1);
        if self.lane.recoveries == 0 {
            self.lane.window = 1;
        }
    }

    /// what is taken for lost and has not left again is only late
    pub fn restore(&mut self) {
        let lost = std::mem::take(&mut self.lost);
        for &number in lost.iter().rev() {
            if number < self.una || self.sent(number).fate != Fate::Lost {
                continue;
            }
            let (bytes, sent) = (self.bytes(number), *self.sent(number));
            if sent.tdn != self.lane.tdn {
                self.lost.push_front(number);
                continue;
            }
            self.sent(number).fate = Fate::InFlight;
            self.lane.in_flight += bytes;
            if sent.again {
                self.lane.again.push_front((sent.at, number));
            }
        }
        (self.lane.oldest, self.lane.reordered) = (self.una, true);
    }

    /// takes for lost what left before a segment that has arrived, and calls `tell` for each.
    /// it is due an RTT and `window` after it left if both left in one TDN, and after
    /// `overdue` if not. returns how many bytes
    pub fn detect(
        &mut self,
        now: Time,
        (window, overdue): (Duration, Duration),
        mut tell: impl FnMut(&LostSegment),
    ) -> u64 {
        let (rack, rack_rtt) = (self.lane.rack, self.lane.rack_rtt);
        let latest = self.others.iter().fold(rack, |at, lane| at.max(lane.rack));
        let limit = |at: Time, number: u64| {
            if (at, number) < rack {
                Some(at + rack_rtt + window)
            } else {
                ((at, number) < latest).then(|| at + overdue)
            }
        };
        let (mut lost, mut due) = (0, None);
        self.lane.oldest = self.lane.oldest.max(self.una);
        while self.lane.oldest < self.end() {
            let number = self.lane.oldest;
            let sent = *self.sent(number);
            if sent.fate == Fate::InFlight && !sent.again && sent.tdn == self.lane.tdn {
                let Some(at) = limit(sent.at, number) else {
                    break;
                };
                if at > now {
                    due = Some(at);
                    break;
                }
                lost += self.lose(number, now, &mut tell);
            }
            self.lane.oldest += 1;
        }
        while let Some(&(at, number)) = self.lane.again.front() {
            if self.is_in_flight_since(number, at) {
                let Some(at) = limit(at, number) else {
                    break;
                };
                if at > now {
                    due = Some(due.map_or(at, |due: Time| due.min(at)));
                    break;
                }
                lost += self.lose(number, now, &mut tell);
            }
            self.lane.again.pop_front();
        }
        self.lane.due = due;
        lost
    }

    /// takes for lost what left once and has 3 segments after it that have arrived (RFC 6675).
    /// returns how many bytes
    pub fn detect_by_count(&mut self, now: Time, mut tell: impl FnMut(&LostSegment)) -> u64 {
        let (mut later, mut third) = (0, self.lane.fack);
        while later < 3 && third > self.una {
            third -= 1;
            later += u32::from(self.sent(third).fate == Fate::Arrived);
        }
        let mut lost = 0;
        self.lane.oldest = self.lane.oldest.max(self.una);
        while later == 3 && self.lane.oldest < third {
            let (number, sent) = (self.lane.oldest, *self.sent(self.lane.oldest));
            if sent.fate == Fate::InFlight && !sent.again {
                lost += self.lose(number, now, &mut tell);
            }
            self.lane.oldest += 1;
        }
        lost
    }

    fn is_in_flight_since(&mut self, number: u64, at: Time) -> bool {
        number >= self.una && {
            let sent = self.sent(number);
            sent.fate == Fate::InFlight && sent.at == at
        }
    }

    fn lose(&mut self, number: u64, now: Time, tell: &mut impl FnMut(&LostSegment)) -> u64 {
        let (bytes, sent) = (self.bytes(number), *self.sent(number));
        self.sent(number).fate = Fate::Lost;
        self.lost.push_back(number);
        self.lane(sent.tdn).in_flight -= bytes;
        self.lost_bytes += bytes;
        tell(&LostSegment {
            now,
            bytes,
            in_flight: sent.in_flight,
            lost: self.lost_bytes - sent.lost_bytes,
            app_limited: sent.app_limited,
            delivered: self.delivered,
            sent: sent.at,
        });
        bytes
    }

    /// the RTO has expired: the first segment is lost, and what left more than an RTT and
    /// `window` ago. without a window all are
    pub fn expire(
        &mut self,
        now: Time,
        window: Option<Duration>,
        mut tell: impl FnMut(&LostSegment),
    ) {
        self.lost.clear();
        self.lane.due = None;
        self.others.iter_mut().for_each(|lane| lane.due = None);
        for number in self.una..self.end() {
            let sent = *self.sent(number);
            let rack_rtt = self.lane(sent.tdn).rack_rtt;
            let late = window.is_none_or(|window| sent.at + rack_rtt + window <= now);
            let late = late || number == self.una;
            if sent.fate == Fate::Lost {
                self.lost.push_back(number);
            } else if sent.fate == Fate::InFlight && late {
                self.lose(number, now, &mut tell);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MSS: u64 = 1_000;
    const LATE: Duration = Duration::from_ms(1);

    fn at(us: u64) -> Time {
        Time::ZERO + Duration::from_us(us)
    }

    /// segments 0 to 9 of a long flow have left, 1 us apart
    fn ten() -> Board {
        let mut board = Board::new(MSS, 1 << 40, at(0), 1);
        for number in 0..10 {
            let seq = board.next().unwrap();
            assert_eq!(seq, number * MSS);
            assert_eq!(board.leaves(seq, at(number)), None);
        }
        board
    }

    /// the ACK for segment `number`, which left once, 100 us later: `ack` segments in order
    /// and the block of those from `sack.0` to `sack.1`
    fn acknowledge(
        board: &mut Board,
        number: u64,
        ack: u64,
        sack: (u64, u64),
    ) -> Option<RateSample> {
        let (ts, sack) = (at(number), sack.0 * MSS..sack.1 * MSS);
        let now = ts + Duration::from_us(100);
        let newest = board.acknowledge(now, ack * MSS, sack, ts)?;
        board.sample(newest, now)
    }

    /// by hand. the first ACK comes after 100 us and tells of 1 segment, the tenth after
    /// 109 us of 10. what left on the first ACK arrives 100 us later as the eleventh, and
    /// the ten since then took those 100 us
    #[test]
    fn a_rate_is_what_came_over_the_longer_of_two_times() {
        let mut board = ten();
        let first = acknowledge(&mut board, 0, 1, (0, 0)).unwrap();
        assert_eq!((board.news(), first.rate), (MSS, Rate::mbps(80)));
        assert_eq!(board.leaves(10 * MSS, at(100)), None);
        for number in 1..9 {
            acknowledge(&mut board, number, number + 1, (0, 0));
        }
        let tenth = acknowledge(&mut board, 9, 10, (0, 0)).unwrap();
        assert_eq!(tenth.rate, Rate::per(10 * MSS, Duration::from_us(109)));
        let next = board.acknowledge(at(200), 11 * MSS, 0..0, at(100));
        let next = board.sample(next.unwrap(), at(200)).unwrap();
        assert_eq!((next.rate, next.prior_delivered), (Rate::mbps(800), MSS));
        assert_eq!((board.in_flight(), board.delivered()), (0, 11 * MSS));
    }

    /// segment 0 is lost. one that left after it has arrived, and it is given a quarter of
    /// an RTT more, until three have. sent again and lost again, it is found by what left
    /// after that
    #[test]
    fn a_segment_is_lost_once_later_ones_have_arrived() {
        let mut board = ten();
        let window = |board: &Board| board.reordering_window(false, Duration::from_ms(1));
        acknowledge(&mut board, 1, 0, (1, 2));
        let quarter = window(&board);
        assert_eq!(quarter, Duration::from_us(25));
        assert_eq!(board.detect(at(101), (quarter, LATE), |_| {}), 0);
        assert_eq!(board.due(), Some(at(125)));
        acknowledge(&mut board, 2, 0, (1, 3));
        acknowledge(&mut board, 3, 0, (1, 4));
        let window = window(&board);
        assert_eq!(board.detect(at(103), (window, LATE), |_| {}), MSS);
        assert_eq!(board.in_flight(), 6 * MSS);
        assert_eq!(board.next(), Some(0));
        assert_eq!(board.leaves(0, at(103)), Some(Tdn(0)));
        // and a new one after it
        assert_eq!(board.next(), Some(10 * MSS));
        board.leaves(10 * MSS, at(104));
        for number in 4..10 {
            acknowledge(&mut board, number, 0, (1, number + 1));
            assert_eq!(
                board.detect(at(100 + number), (Duration::ZERO, LATE), |_| {}),
                0
            );
            assert_eq!(board.due(), None);
        }
        acknowledge(&mut board, 104, 0, (1, 11));
        assert_eq!(board.detect(at(204), (Duration::ZERO, LATE), |_| {}), MSS);
        assert_eq!((board.next(), board.in_flight()), (Some(0), 0));
    }

    /// what comes after a gap in the ACKs is not taken in twice, and a segment that comes
    /// late is reordering
    #[test]
    fn a_segment_is_lost_by_count_once() {
        let mut board = ten();
        // 0 and 2 are missing
        for (number, sack, want) in [(1, (1, 2), 0), (3, (3, 4), 0), (4, (3, 5), MSS)] {
            acknowledge(&mut board, number, 0, sack);
            assert_eq!(board.detect_by_count(at(200), |_| {}), want, "{number}");
        }
        assert_eq!(board.next(), Some(0));
        board.leaves(0, at(201));
        acknowledge(&mut board, 5, 0, (3, 6));
        assert_eq!(board.detect_by_count(at(202), |_| {}), MSS);
        assert_eq!(board.next(), Some(2 * MSS));
        board.leaves(2 * MSS, at(203));
        // both are lost again, and that nothing shows
        for number in 6..10 {
            acknowledge(&mut board, number, 0, (3, number + 1));
            assert_eq!(board.detect_by_count(at(204), |_| {}), 0);
        }
        assert_eq!((board.in_flight(), board.due()), (2 * MSS, None));
    }

    #[test]
    fn a_segment_arrives_once() {
        let mut board = ten();
        let news = |board: &mut Board, number, ack, sack| {
            acknowledge(board, number, ack, sack);
            board.news() / MSS
        };
        assert_eq!(news(&mut board, 2, 0, (2, 3)), 1);
        assert_eq!(news(&mut board, 5, 0, (5, 6)), 1);
        // the ACKs for 3 and 7 were lost
        assert_eq!(news(&mut board, 4, 0, (2, 6)), 2);
        assert_eq!(news(&mut board, 8, 0, (2, 9)), 3);
        assert_eq!(board.in_flight(), 3 * MSS);
        assert!(board.lane.reordered && board.has_gap());
        assert_eq!(news(&mut board, 1, 0, (1, 9)), 1);
        assert_eq!(news(&mut board, 0, 9, (0, 0)), 1);
        assert!(!board.has_gap());
        assert_eq!(board.in_flight(), MSS);
    }

    /// ten segments leave in one TDN and four in the next, which arrive first. that is no
    /// loss, for a long time. segment 0 is lost once three later ones of its own TDN have
    /// arrived, and is sent again in the other. those after them are lost when the time is up
    #[test]
    fn a_segment_is_lost_by_what_its_own_tdn_delivers() {
        let mut board = ten();
        board.others.push(Lane::new(Tdn(1)));
        board.use_tdn(Tdn(1));
        assert_eq!(board.in_flight(), 0);
        (10..14).for_each(|number| assert_eq!(board.leaves(number * MSS, at(number)), None));
        let detect = |board: &mut Board, now| {
            [0, 1].map(|tdn| {
                board.use_tdn(Tdn(tdn));
                let window = board.reordering_window(false, Duration::from_ms(1));
                board.detect(at(now), (window, LATE), |_| {}) / MSS
            })
        };
        acknowledge(&mut board, 13, 0, (10, 14));
        assert_eq!((board.news(), board.in_flight()), (4 * MSS, 0));
        assert_eq!(detect(&mut board, 500), [0, 0]);
        assert_eq!(board.due(), Some(at(0) + LATE));
        for number in 1..4 {
            acknowledge(&mut board, number, 0, (1, number + 1));
            assert_eq!(board.news(), 0);
        }
        assert_eq!(detect(&mut board, 103), [1, 0]);
        assert_eq!(board.next(), Some(0));
        assert_eq!(board.leaves(0, at(501)), Some(Tdn(0)));
        assert_eq!(board.in_flight(), MSS);
        board.use_tdn(Tdn(0));
        assert_eq!(board.in_flight(), 6 * MSS);
        assert_eq!(board.in_flight_in_all(), 7 * MSS);
        assert_eq!(board.due(), Some(at(4) + LATE));
        assert_eq!(detect(&mut board, 1_009), [6, 0]);
    }

    /// an RTO takes the first for lost, and what left an RTT ago, not what left since
    #[test]
    fn an_rto_spares_what_has_just_left() {
        let mut board = ten();
        acknowledge(&mut board, 0, 1, (0, 0));
        board.leaves(10 * MSS, at(1_000));
        board.expire(at(1_050), Some(Duration::ZERO), |_| {});
        assert_eq!(board.in_flight(), MSS);
        let again = std::iter::from_fn(|| {
            let seq = board.next().filter(|seq| *seq < 11 * MSS)?;
            board.leaves(seq, at(1_051));
            Some(seq / MSS)
        });
        assert_eq!(again.collect::<Vec<_>>(), (1..10).collect::<Vec<_>>());
    }
}
