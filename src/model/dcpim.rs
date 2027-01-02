//! dcPIM (Cai et al., SIGCOMM 2022): Parallel Iterative Matching, which schedules the crossbar
//! of a switch, between hosts. a host has a number of channels to send on and as many to
//! receive on. in a few rounds a receiver asks its senders for channels, for the flow of each
//! with the fewest packets left, the senders grant, and the receiver accepts. for as long
//! again it then sends them tokens, one for each packet, at the rate of their channels, while
//! the next rounds go on. in the first round flows with fewer packets left come first, and in
//! later ones chance decides. a flow of up to a BDP is sent at once, without channels.
//! all hosts have one clock.
//! simplified: an RTS or an ACK that is lost is not sent again. in the simulator of the authors
//! nothing does

use super::app::ReceivedFlow;
use super::checks::{
    check_control, check_less, check_range, check_sizes, check_span, check_thresholds, check_wait,
};
use super::directory::HostId;
use super::host::{Flow, Nic, Transport, resolve};
use super::packet::{Address, Packet};
use super::psn::PsnSet;
use super::random::Random;
use crate::kernel::{Duration, Time};
use std::collections::{BTreeMap, BTreeSet};

/// `presets` has that of the paper
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// payload bytes of a full packet
    pub mss: u32,
    /// header bytes of a data packet
    pub header_size: u32,
    /// bytes of any other packet
    pub control_size: u32,
    /// the time a full packet takes on the link of a host
    pub packet_time: Duration,
    /// channels of a host, each way
    pub channels: u32,
    /// rounds of a matching
    pub rounds: u32,
    /// of a request, its grant and their way: more than an RTT of control packets
    pub round_time: Duration,
    /// a flow of up to as many packets is short, and needs no tokens: a BDP
    pub short_flow_packets: u32,
    /// tokens that the flow of a receiver's only sender may have without a packet for the
    /// first of them, or else ...
    pub token_window: u32,
    /// ... one each `window_timeout`
    pub window_timeout: Duration,
    /// from the token for the last packet of a flow to the first for what is still missing
    pub resend_timeout: Duration,
    /// a token expires this long after the end of the time it was sent in
    pub token_expiry: Duration,
    /// the largest flow of each traffic class but the last, in packets, from class 1 on.
    /// class 0 is for control packets
    pub cutoffs: &'static [u32],
}

/// header of a dcPIM packet
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Header {
    /// the sender has this flow
    Rts(Rts),
    /// a receiver asks a sender for channels
    Request(Offer),
    /// a sender grants them
    Grant(Offer),
    /// a receiver takes that many of them
    Accept { matching: u32, channels: u32 },
    /// the sender may send `packet` of `flow` until `expiry`
    Token {
        flow: u32,
        /// counts those of the flow
        number: u32,
        packet: u32,
        /// a sender uses the token of the least order first
        order: u32,
        expiry: Time,
    },
    /// a packet for token `number`
    Data { flow: Rts, number: u32, packet: u32 },
    /// all of the flow has arrived
    Ack { flow: u32 },
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Rts {
    pub src: HostId,
    /// `Flow::id`, `Flow::size` and `Flow::tag`
    pub id: u32,
    pub size: u64,
    pub tag: u64,
    /// when it was started
    pub start: Time,
}

/// of channels, in a round of a matching
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Offer {
    /// who sends this packet
    pub from: HostId,
    /// counts all rounds from time zero
    pub round: u32,
    pub channels: u32,
    /// packets left of the flow it is for
    pub left: u32,
}

/// written by the sender of a flow when its ACK comes
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Completion {
    pub flow: u32,
    pub dst: HostId,
    pub size: u64,
    /// flow completion time: from `Transport::start` to the ACK
    pub fct: Duration,
}

/// dcPIM at one host
#[derive(Clone)]
pub struct Dcpim {
    config: Config,
    random: Random,
    /// flows without an ACK, by `Flow::id`
    sending: BTreeMap<u32, Sending>,
    /// order, packets of the flow, `Flow::id`, number, packet, and when it expires
    tokens: BTreeSet<(u32, u32, u32, u32, u32, Time)>,
    /// flows that have not arrived in full, by sender and `Flow::id`
    receiving: BTreeMap<(HostId, u32), Receiving>,
    /// the same: sender, packets left, start, `Flow::id`
    waiting: BTreeSet<(HostId, u32, Time, u32)>,
    /// complete flows of which more can come: an RTS on a longer path, or a copy
    complete: BTreeSet<(HostId, u32)>,
    /// senders it is matched with, while they send
    matched: Vec<Matched>,
    /// and those it will be
    next_matched: Vec<Matched>,
    /// in this round
    grants: Vec<(Address, Offer)>,
    /// as a sender: the matching that goes on, and the channels that receivers have accepted
    matching: u32,
    accepted: u32,
    /// in this round
    requests: Vec<(Address, Offer)>,
    /// packet times left to the packets of a short flow, which need no token
    hold: u32,
    /// `Timer::Round` and `Timer::Grant` are to come
    in_rounds: bool,
    to_grant: bool,
    /// packets sent
    sent: u32,
    /// `port_idle` is to come
    busy: bool,
}

#[derive(Clone)]
struct Sending {
    flow: Flow,
    dst: Address,
    packets: u32,
    start: Time,
}

#[derive(Clone)]
struct Receiving {
    from: Address,
    packets: u32,
    arrived: PsnSet,
    /// packets that have not
    left: u32,
    /// tokens sent, with those it began with
    tokens: u32,
    /// of them, up to the latest that a packet came for
    used: u32,
    /// the packet after that of the last token
    next: u32,
    /// the last token was sent
    asked: Time,
    /// no token before
    resume: Time,
    /// its RTS has come
    announced: bool,
    /// a packet had two tokens
    again: bool,
}

/// a sender that sends, or will, on some channels
#[derive(Clone, Copy)]
struct Matched {
    src: HostId,
    channels: u32,
    /// of the flow the channels were for: packets left
    left: u32,
    order: u32,
    /// the next token is due, or it waits for packets
    due: Option<Time>,
    waits: bool,
}

/// what a timer of a host is for
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Timer {
    /// a round ends and the next one begins
    Round,
    /// half of a round is over, and its requests are here
    Grant,
    /// a token for this sender is due
    Token(HostId),
}

impl Dcpim {
    /// `random` is this host's own
    #[track_caller]
    pub fn new(config: Config, random: Random) -> Dcpim {
        check_sizes(config.mss, config.header_size);
        check_control("control_size", config.control_size);
        check_range("channels", config.channels, 1..);
        check_range("rounds", config.rounds, 1..);
        check_wait("packet_time", config.packet_time);
        check_wait("round_time", config.round_time);
        let (packet, round) = (config.packet_time, config.round_time);
        check_less(("packet_time", packet), ("round_time", round));
        check_span("window_timeout", config.window_timeout);
        check_span("resend_timeout", config.resend_timeout);
        check_span("token_expiry", config.token_expiry);
        check_thresholds("cutoffs", config.cutoffs, 1);
        Dcpim {
            config,
            random,
            sending: BTreeMap::new(),
            tokens: BTreeSet::new(),
            receiving: BTreeMap::new(),
            waiting: BTreeSet::new(),
            complete: BTreeSet::new(),
            matched: Vec::new(),
            next_matched: Vec::new(),
            grants: Vec::new(),
            matching: 0,
            accepted: 0,
            requests: Vec::new(),
            hold: 0,
            in_rounds: false,
            to_grant: false,
            sent: 0,
            busy: false,
        }
    }

    /// that has begun at `now`, from 0 on
    fn round_at(&self, now: Time) -> u32 {
        let round = (now - Time::ZERO).as_ps() / self.config.round_time.as_ps();
        u32::try_from(round).expect("a run has 2^32 rounds at most")
    }

    fn begins(&self, round: u32) -> Time {
        Time::ZERO + self.config.round_time * u64::from(round)
    }

    /// each packet takes a path of its own
    fn packet<N: Nic<Dcpim>>(
        &mut self,
        dst: Address,
        (bytes, class): (u32, u8),
        header: Header,
        nic: &mut N,
    ) {
        self.sent = self.sent.wrapping_add(1);
        let packet = Packet {
            entropy: self.sent,
            class,
            ..Packet::new(dst, nic.address(0), bytes, header)
        };
        nic.send(0, packet);
    }

    fn control<N: Nic<Dcpim>>(&mut self, dst: Address, header: Header, nic: &mut N) {
        self.packet(dst, (self.config.control_size, 0), header, nic);
    }

    /// while the port is free: a packet for the first token
    fn send<N: Nic<Dcpim>>(&mut self, nic: &mut N) {
        while !self.busy
            && let Some((_, _, id, number, packet, expiry)) = self.tokens.pop_first()
        {
            let Some(sending) = self.sending.get(&id).filter(|_| expiry >= nic.now()) else {
                continue;
            };
            let Sending {
                flow,
                dst,
                packets,
                start,
            } = *sending;
            let mss = u64::from(self.config.mss);
            let payload = (flow.size - u64::from(packet) * mss).min(mss) as u32;
            let flow = Rts {
                src: nic.host(),
                id,
                size: flow.size,
                tag: flow.tag,
                start,
            };
            let data = Header::Data {
                flow,
                number,
                packet,
            };
            let smaller = |most: &u32| *most < packets;
            let class = 1 + self.config.cutoffs.partition_point(smaller) as u8;
            self.packet(dst, (payload + self.config.header_size, class), data, nic);
            self.busy = true;
            nic.notify_idle(0);
        }
    }

    /// the receiver of a flow hears of it
    fn announce<N: Nic<Dcpim>>(&mut self, from: Address, flow: Rts, nic: &mut N) {
        let Config {
            short_flow_packets,
            packet_time,
            resend_timeout,
            ..
        } = self.config;
        let packets = Flow::new(nic.host(), flow.id, flow.size).packets(self.config.mss);
        let now = nic.now();
        let mut receiving = Receiving {
            from,
            packets,
            arrived: PsnSet::default(),
            left: packets,
            tokens: 0,
            used: 0,
            next: 0,
            asked: now,
            resume: now,
            announced: false,
            again: false,
        };
        let short = packets <= short_flow_packets;
        if short {
            (receiving.tokens, receiving.next) = (packets, packets);
            receiving.resume = now + packet_time * u64::from(packets) + resend_timeout;
            self.hold = packets;
        }
        self.receiving.insert((flow.src, flow.id), receiving);
        (self.waiting).insert((flow.src, packets, flow.start, flow.id));
        if !short {
            self.wake((flow.src, flow.id), nic);
        }
        if !self.in_rounds {
            self.in_rounds = true;
            let next = self.begins(self.round_at(now) + 1);
            nic.timer(next - now, Timer::Round);
        }
    }

    /// of a sender: the flow with the fewest packets left that may have a token
    fn best(&self, src: HostId, now: Time) -> Option<u32> {
        let from_here = self.waiting.range((src, 0, Time::ZERO, 0)..);
        from_here
            .take_while(|flow| flow.0 == src)
            .map(|flow| flow.3)
            .find(|id| self.receiving[&(src, *id)].resume <= now)
    }

    /// a round of a matching ends with what was granted in it, and the next one begins with
    /// requests
    fn round<N: Nic<Dcpim>>(&mut self, nic: &mut N) {
        let now = nic.now();
        let round = self.round_at(now);
        self.accept(round - 1, nic);
        if round.is_multiple_of(self.config.rounds) {
            self.begin_matched(nic);
        }
        if self.receiving.is_empty() && self.matched.is_empty() && self.next_matched.is_empty() {
            self.in_rounds = false;
            return;
        }
        self.request(round, nic);
        nic.timer(self.begins(round + 1) - now, Timer::Round);
    }

    /// takes offers one by one, in the first round of a matching that for the flow with the
    /// fewest packets left first and later any, until `free` channels are gone
    fn choose(
        &mut self,
        mut offers: Vec<(Address, Offer)>,
        round: u32,
        mut free: u32,
    ) -> Vec<(Address, Offer)> {
        let first = round.is_multiple_of(self.config.rounds);
        if first {
            offers.sort_by_key(|(_, offer)| offer.left);
        }
        let mut chosen = Vec::new();
        while free > 0 && !offers.is_empty() {
            let at = match first {
                true => 0,
                false => self.random.below(offers.len() as u64) as usize,
            };
            let (from, mut offer) = offers.remove(at);
            offer.channels = offer.channels.min(free);
            free -= offer.channels;
            chosen.push((from, offer));
        }
        chosen
    }

    fn accept<N: Nic<Dcpim>>(&mut self, round: u32, nic: &mut N) {
        let grants = std::mem::take(&mut self.grants);
        let taken: u32 = self.next_matched.iter().map(|sender| sender.channels).sum();
        for (to, offer) in self.choose(grants, round, self.config.channels - taken) {
            let accept = Header::Accept {
                matching: round / self.config.rounds,
                channels: offer.channels,
            };
            self.control(to, accept, nic);
            let mut matched = self.next_matched.iter_mut();
            if let Some(same) = matched.find(|same| same.src == offer.from) {
                same.channels += offer.channels;
                continue;
            }
            self.next_matched.push(Matched {
                src: offer.from,
                channels: offer.channels,
                left: offer.left,
                order: 0,
                due: None,
                waits: true,
            });
        }
    }

    /// the senders matched last begin, and those before them end
    fn begin_matched<N: Nic<Dcpim>>(&mut self, nic: &mut N) {
        self.matched = std::mem::take(&mut self.next_matched);
        self.matched.sort_by_key(|sender| sender.left);
        // the tokens of short flows have order 1
        let mut order = 2;
        for sender in &mut self.matched {
            sender.order = order;
            order += sender.channels;
        }
        for at in 0..self.matched.len() {
            self.token(at, nic);
        }
    }

    fn request<N: Nic<Dcpim>>(&mut self, round: u32, nic: &mut N) {
        let Config {
            channels,
            rounds,
            round_time: long,
            packet_time,
            ..
        } = self.config;
        let taken: u32 = self.next_matched.iter().map(|sender| sender.channels).sum();
        if taken == channels {
            return;
        }
        // packets of a channel in the time that a matching holds
        let each = (long * u64::from(rounds)).as_ps() / packet_time.as_ps() / u64::from(channels);
        let mut next = self.waiting.first().map(|flow| flow.0);
        while let Some(src) = next {
            let after = self.waiting.range((HostId(src.0 + 1), 0, Time::ZERO, 0)..);
            next = after.map(|flow| flow.0).next();
            let Some(id) = self.best(src, nic.now()) else {
                continue;
            };
            let matched = self.matched.iter().chain(&self.next_matched);
            let has = matched.filter(|sender| sender.src == src);
            let has: u32 = has.map(|sender| sender.channels).sum();
            let flow = &self.receiving[&(src, id)];
            let needs = u64::from(flow.left).div_ceil(each.max(1)) as u32;
            if needs > has {
                let request = Header::Request(Offer {
                    from: nic.host(),
                    round,
                    channels: (needs - has).min(channels - taken),
                    left: flow.left,
                });
                let to = flow.from;
                self.control(to, request, nic);
            }
        }
    }

    /// a sender grants channels to those who have asked in this round
    fn grant<N: Nic<Dcpim>>(&mut self, nic: &mut N) {
        self.to_grant = false;
        let round = self.round_at(nic.now());
        let requests = std::mem::take(&mut self.requests);
        let free = self.config.channels.saturating_sub(self.accepted);
        for (to, offer) in self.choose(requests, round, free) {
            let from = nic.host();
            self.control(to, Header::Grant(Offer { from, ..offer }), nic);
        }
    }

    /// a token for the sender `matched[at]` is due, or may be
    fn token<N: Nic<Dcpim>>(&mut self, at: usize, nic: &mut N) {
        let config = self.config;
        let now = nic.now();
        let sender = self.matched[at];
        let (channels, all) = (u64::from(sender.channels), u64::from(config.channels));
        let next = now + Duration::from_ps((config.packet_time * all).as_ps() / channels);
        if self.hold > 0 {
            self.hold -= 1;
            return self.due(at, next, false, nic);
        }
        let Some(id) = self.best(sender.src, now) else {
            (self.matched[at].due, self.matched[at].waits) = (None, true);
            return;
        };
        let round = self.round_at(now);
        let end = self.begins((round / config.rounds + 1) * config.rounds);
        let flow = (self.receiving.get_mut(&(sender.src, id))).expect("it waits");
        let window = (u64::from(config.token_window) * channels / all) as u32;
        if flow.tokens - flow.used > window {
            if now < flow.asked + config.window_timeout {
                let until = flow.asked + config.window_timeout;
                return self.due(at, until, true, nic);
            }
            flow.used = flow.tokens + 1 - window;
        }
        let packet = flow.arrived.missing(flow.next, flow.packets);
        let token = Header::Token {
            flow: id,
            number: flow.tokens,
            packet,
            order: sender.order,
            expiry: end + config.token_expiry,
        };
        flow.again |= flow.tokens >= flow.packets;
        flow.tokens += 1;
        (flow.next, flow.asked) = (packet + 1, now);
        if flow.arrived.missing(flow.next, flow.packets) <= packet {
            flow.resume = now + config.resend_timeout;
        }
        let to = flow.from;
        self.control(to, token, nic);
        self.due(at, next, false, nic);
    }

    fn due<N: Nic<Dcpim>>(&mut self, at: usize, time: Time, waits: bool, nic: &mut N) {
        let sender = &mut self.matched[at];
        (sender.due, sender.waits) = (Some(time), waits);
        nic.timer(time - nic.now(), Timer::Token(sender.src));
    }

    /// `flow` can have a token again. if it is the next to get one of a sender that waits, it
    /// does now
    fn wake<N: Nic<Dcpim>>(&mut self, (src, id): (HostId, u32), nic: &mut N) {
        let waits = |sender: &Matched| sender.src == src && sender.waits;
        if let Some(at) = self.matched.iter().position(waits)
            && self.best(src, nic.now()) == Some(id)
        {
            self.token(at, nic);
        }
    }

    fn arrive<N: Nic<Dcpim>>(
        &mut self,
        from: Address,
        flow: Rts,
        (number, packet): (u32, u32),
        nic: &mut N,
    ) {
        let key = (flow.src, flow.id);
        if self.complete.contains(&key) {
            return;
        }
        if !self.receiving.contains_key(&key) {
            self.announce(from, flow, nic);
        }
        let receiving = self.receiving.get_mut(&key).expect("it is there");
        receiving.used = receiving.used.max(number + 1);
        let left = receiving.left;
        if receiving.arrived.insert(packet) {
            receiving.left -= 1;
            let order = |left| (flow.src, left, flow.start, flow.id);
            self.waiting.remove(&order(left));
            if left == 1 {
                if N::HAS_DUPLICATES || receiving.again || !receiving.announced {
                    self.complete.insert(key);
                }
                self.receiving.remove(&key);
                self.control(from, Header::Ack { flow: flow.id }, nic);
                return nic.received(ReceivedFlow::new(flow.src, flow.id, flow.tag));
            }
            self.waiting.insert(order(left - 1));
        }
        if receiving.tokens - receiving.used <= self.config.token_window {
            self.wake(key, nic);
        }
    }
}

impl Transport for Dcpim {
    type Header = Header;
    type Timer = Timer;
    type Record = Completion;

    const HANDLES_INIT: bool = false;

    fn start<N: Nic<Dcpim>>(&mut self, flow: Flow, nic: &mut N) {
        let dst = resolve(nic, 0, flow.dst);
        let (start, packets) = (nic.now(), flow.packets(self.config.mss));
        let sending = Sending {
            flow,
            dst,
            packets,
            start,
        };
        self.sending.insert(flow.id, sending);
        if packets <= self.config.short_flow_packets {
            let token = |packet| (1, packets, flow.id, packet, packet, Time::MAX);
            self.tokens.extend((0..packets).map(token));
        }
        let rts = Header::Rts(Rts {
            src: nic.host(),
            id: flow.id,
            size: flow.size,
            tag: flow.tag,
            start,
        });
        self.control(dst, rts, nic);
        self.send(nic);
    }

    fn receive<N: Nic<Dcpim>>(&mut self, _: u32, packet: Packet<Header>, nic: &mut N) {
        let (from, now) = (packet.src, nic.now());
        match packet.header {
            Header::Rts(flow) => {
                let key = (flow.src, flow.id);
                if self.complete.contains(&key) {
                    return;
                }
                if !self.receiving.contains_key(&key) {
                    self.announce(from, flow, nic);
                }
                self.receiving.get_mut(&key).expect("it is there").announced = true;
            }
            Header::Request(offer) => {
                let matching = offer.round / self.config.rounds;
                if matching > self.matching {
                    (self.matching, self.accepted) = (matching, 0);
                }
                let half = Duration::from_ps(self.config.round_time.as_ps() / 2);
                let grant = self.begins(offer.round) + half;
                // one that comes later than that has expired
                if now < grant {
                    self.requests.push((from, offer));
                    if !self.to_grant {
                        self.to_grant = true;
                        nic.timer(grant - now, Timer::Grant);
                    }
                }
            }
            Header::Grant(offer) => {
                if offer.round == self.round_at(now) {
                    self.grants.push((from, offer));
                }
            }
            Header::Accept { matching, channels } => {
                if matching == self.matching {
                    self.accepted += channels;
                }
            }
            Header::Token {
                flow,
                number,
                packet,
                order,
                expiry,
            } => {
                if let Some(Sending { packets, .. }) = self.sending.get(&flow) {
                    (self.tokens).insert((order, *packets, flow, number, packet, expiry));
                    self.send(nic);
                }
            }
            Header::Data {
                flow,
                number,
                packet,
            } => self.arrive(from, flow, (number, packet), nic),
            Header::Ack { flow } => {
                if let Some(Sending { flow, start, .. }) = self.sending.remove(&flow) {
                    let done = Completion {
                        flow: flow.id,
                        dst: flow.dst,
                        size: flow.size,
                        fct: now - start,
                    };
                    nic.record(|| done);
                    nic.sent(flow);
                }
            }
        }
    }

    fn port_idle<N: Nic<Dcpim>>(&mut self, _: u32, nic: &mut N) {
        self.busy = false;
        self.send(nic);
    }

    fn timer<N: Nic<Dcpim>>(&mut self, timer: Timer, nic: &mut N) {
        match timer {
            Timer::Round => self.round(nic),
            Timer::Grant => self.grant(nic),
            Timer::Token(src) => {
                let now = nic.now();
                let due = |sender: &Matched| {
                    sender.src == src && sender.due.is_some_and(|due| due <= now)
                };
                if let Some(at) = self.matched.iter().position(due) {
                    self.token(at, nic);
                }
            }
        }
    }
}
