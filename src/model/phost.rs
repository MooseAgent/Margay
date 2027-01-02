//! pHost (Gao et al., CoNEXT 2015). a sender tells the receiver of a flow with an RTS, and
//! sends a packet for each token it gets, of the flow with the fewest packets left. a receiver
//! sends one token in the time a full packet takes on its link, for the flow with the fewest
//! packets left. a token expires soon after it has arrived, so a sender busy with other flows
//! loses it, and a receiver leaves a flow alone for a while whose tokens bring nothing. a short
//! flow begins with a token for each of its packets.
//! simplified: an RTS or an ACK that is lost is not sent again. the paper does not say what
//! happens then, and in its simulator nothing does

use super::app::ReceivedFlow;
use super::checks::{check_class, check_control, check_range, check_sizes, check_span, check_wait};
use super::directory::HostId;
use super::host::{Flow, Nic, Transport, resolve};
use super::packet::{Address, Packet};
use super::psn::PsnSet;
use crate::kernel::{Duration, Time};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// `presets` has those of the authors' simulator
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// payload bytes of a full packet
    pub mss: u32,
    /// header bytes of a data packet
    pub header_size: u32,
    /// bytes of an RTS, a token and an ACK
    pub control_size: u32,
    /// a receiver sends a token each: the time a full packet takes on its link
    pub packet_time: Duration,
    /// a token expires this long after it has arrived
    pub token_expiry: Duration,
    /// a flow of up to as many packets begins with a token for each
    pub free_tokens: u32,
    /// a flow gets no more tokens while a packet came for none of its last `token_window`, but one
    /// each `window_timeout`
    pub token_window: u32,
    pub window_timeout: Duration,
    /// from the token for the last packet of a flow to the first for what is still missing
    pub resend_timeout: Duration,
    /// a flow of up to as many packets is short
    pub short_flow_packets: u32,
    /// traffic class of control packets, whose rank is 0
    pub control_class: u8,
    /// of data of short flows, whose rank is 1
    pub short_flow_class: u8,
    /// and of data of others, whose rank is 2
    pub long_flow_class: u8,
}

/// header of a pHost packet
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Header {
    /// the sender has this flow
    Rts(Rts),
    /// the sender may send `packet` of `flow`
    Token {
        flow: u32,
        /// counts those of the flow, the ones it began with too
        number: u32,
        packet: u32,
        /// packets that have not arrived
        left: u32,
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

/// pHost at one host
#[derive(Clone)]
pub struct Phost {
    config: Config,
    /// flows without an ACK, by `Flow::id`
    sending: BTreeMap<u32, Sending>,
    /// those that have tokens, expired ones too: packets left, start, `Flow::id`
    ready: BTreeSet<(u32, Time, u32)>,
    /// flows that have not arrived in full, by sender and `Flow::id`
    receiving: BTreeMap<(HostId, u32), Receiving>,
    /// the same: packets left, start, sender, `Flow::id`
    waiting: BTreeSet<(u32, Time, HostId, u32)>,
    /// complete flows of which more can come: an RTS on a longer path, or a copy
    complete: BTreeSet<(HostId, u32)>,
    /// packet times left to the packets of a short flow, which need no token
    hold: u32,
    /// until then the link is taken by the packets of the tokens so far
    booked_until: Time,
    /// `timer` is to come
    due: Option<Time>,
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
    /// packets that have not arrived, as the last token had it
    left: u32,
    /// when each expires, its number and its packet
    tokens: VecDeque<(Time, u32, u32)>,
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
    /// it waits for `resend_timeout` once it has had as many
    goal: u32,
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

impl Phost {
    #[track_caller]
    pub fn new(config: Config) -> Phost {
        check_sizes(config.mss, config.header_size);
        check_control("control_size", config.control_size);
        check_wait("packet_time", config.packet_time);
        check_span("token_expiry", config.token_expiry);
        check_range("token_window", config.token_window, 1..);
        check_span("window_timeout", config.window_timeout);
        check_span("resend_timeout", config.resend_timeout);
        check_class("control_class", config.control_class);
        check_class("short_flow_class", config.short_flow_class);
        check_class("long_flow_class", config.long_flow_class);
        Phost {
            config,
            sending: BTreeMap::new(),
            ready: BTreeSet::new(),
            receiving: BTreeMap::new(),
            waiting: BTreeSet::new(),
            complete: BTreeSet::new(),
            hold: 0,
            booked_until: Time::ZERO,
            due: None,
            sent: 0,
            busy: false,
        }
    }

    /// tokens that a flow of `packets` begins with
    fn free(&self, packets: u32) -> u32 {
        if packets <= self.config.free_tokens {
            packets
        } else {
            0
        }
    }

    /// each packet takes a path of its own
    fn packet<N: Nic<Phost>>(
        &mut self,
        dst: Address,
        bytes: u32,
        rank: u32,
        header: Header,
        nic: &mut N,
    ) {
        self.sent = self.sent.wrapping_add(1);
        let packet = Packet {
            entropy: self.sent,
            class: match rank {
                0 => self.config.control_class,
                1 => self.config.short_flow_class,
                _ => self.config.long_flow_class,
            },
            rank,
            ..Packet::new(dst, nic.address(0), bytes, header)
        };
        nic.send(0, packet);
    }

    /// while the port is free: a packet for the oldest token of the flow with the fewest left
    fn send<N: Nic<Phost>>(&mut self, nic: &mut N) {
        if self.busy {
            return;
        }
        while let Some(key) = self.ready.first().copied() {
            let sending = self.sending.get_mut(&key.2).expect("it has no ACK");
            let Some((expiry, number, packet)) = sending.tokens.pop_front() else {
                self.ready.remove(&key);
                continue;
            };
            if expiry < nic.now() {
                continue;
            }
            let Sending {
                flow, dst, start, ..
            } = *sending;
            let short = sending.packets <= self.config.short_flow_packets;
            let mss = u64::from(self.config.mss);
            let payload = (flow.size - u64::from(packet) * mss).min(mss) as u32;
            let header = Header::Data {
                flow: Rts {
                    src: nic.host(),
                    id: flow.id,
                    size: flow.size,
                    tag: flow.tag,
                    start,
                },
                number,
                packet,
            };
            let rank = if short { 1 } else { 2 };
            self.packet(dst, payload + self.config.header_size, rank, header, nic);
            self.busy = true;
            return nic.notify_idle(0);
        }
    }

    /// the receiver of a flow hears of it
    fn announce<N: Nic<Phost>>(&mut self, from: Address, flow: Rts, nic: &mut N) {
        let packets = Flow::new(nic.host(), flow.id, flow.size).packets(self.config.mss);
        let (now, free) = (nic.now(), self.free(packets));
        let all = free == packets;
        let receiving = Receiving {
            from,
            packets,
            arrived: PsnSet::default(),
            left: packets,
            tokens: free,
            used: 0,
            goal: packets,
            next: free,
            asked: flow.start,
            resume: if all {
                now + self.config.packet_time * (2 * u64::from(free))
            } else {
                now
            },
            announced: false,
            again: false,
        };
        self.receiving.insert((flow.src, flow.id), receiving);
        (self.waiting).insert((packets, flow.start, flow.src, flow.id));
        self.hold = free;
        if now >= self.booked_until {
            self.token(nic);
        }
    }

    /// the link has time for a packet more: a token for the flow with the fewest left
    fn token<N: Nic<Phost>>(&mut self, nic: &mut N) {
        let Config {
            packet_time,
            token_window,
            window_timeout,
            resend_timeout,
            control_size,
            ..
        } = self.config;
        let now = nic.now();
        if self.hold > 0 {
            self.hold -= 1;
            return self.book(packet_time, nic);
        }
        let mut next = Time::MAX;
        for (left, _, src, id) in &self.waiting {
            let flow = self.receiving.get_mut(&(*src, *id)).expect("it waits");
            if flow.resume > now {
                next = next.min(flow.resume);
                continue;
            }
            if flow.tokens >= flow.goal {
                flow.goal += left;
                flow.again = true;
            }
            if flow.tokens - flow.used >= token_window {
                if now < flow.asked + window_timeout {
                    next = next.min(flow.asked + window_timeout);
                    continue;
                }
                flow.used = flow.tokens + 1 - token_window;
            }
            let packet = flow.arrived.missing(flow.next, flow.packets);
            let token = Header::Token {
                flow: *id,
                number: flow.tokens,
                packet,
                left: *left,
            };
            (flow.next, flow.asked) = (packet + 1, now);
            flow.tokens += 1;
            if flow.tokens == flow.goal {
                flow.resume = now + resend_timeout;
            }
            let to = flow.from;
            self.packet(to, control_size, 0, token, nic);
            return self.book(packet_time, nic);
        }
        self.due = (next < Time::MAX).then_some(next);
        if next < Time::MAX {
            nic.timer(next - now, ());
        }
    }

    fn book<N: Nic<Phost>>(&mut self, time: Duration, nic: &mut N) {
        self.booked_until = nic.now() + time;
        self.due = Some(self.booked_until);
        nic.timer(time, ());
    }

    fn arrive<N: Nic<Phost>>(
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
        let order = |left| (left, flow.start, flow.src, flow.id);
        let left = receiving.left;
        if !receiving.arrived.insert(packet) {
            return;
        }
        receiving.left -= 1;
        self.waiting.remove(&order(left));
        if left > 1 {
            self.waiting.insert(order(left - 1));
            return;
        }
        if N::HAS_DUPLICATES || receiving.again || !receiving.announced {
            self.complete.insert(key);
        }
        self.receiving.remove(&key);
        let ack = Header::Ack { flow: flow.id };
        self.packet(from, self.config.control_size, 0, ack, nic);
        nic.received(ReceivedFlow::new(flow.src, flow.id, flow.tag));
    }
}

impl Transport for Phost {
    type Header = Header;
    /// the time of a token
    type Timer = ();
    type Record = Completion;

    const HANDLES_INIT: bool = false;

    fn start<N: Nic<Phost>>(&mut self, flow: Flow, nic: &mut N) {
        let dst = resolve(nic, 0, flow.dst);
        let (start, packets) = (nic.now(), flow.packets(self.config.mss));
        let free = self.free(packets);
        let expiry = start + self.config.packet_time * u64::from(free) + self.config.token_expiry;
        let sending = Sending {
            flow,
            dst,
            packets,
            start,
            left: packets,
            tokens: (0..free).map(|packet| (expiry, packet, packet)).collect(),
        };
        self.sending.insert(flow.id, sending);
        if free > 0 {
            self.ready.insert((packets, start, flow.id));
        }
        let rts = Header::Rts(Rts {
            src: nic.host(),
            id: flow.id,
            size: flow.size,
            tag: flow.tag,
            start,
        });
        self.packet(dst, self.config.control_size, 0, rts, nic);
        self.send(nic);
    }

    fn receive<N: Nic<Phost>>(&mut self, _: u32, packet: Packet<Header>, nic: &mut N) {
        match packet.header {
            Header::Rts(flow) => {
                let key = (flow.src, flow.id);
                if self.complete.contains(&key) {
                    return;
                }
                if !self.receiving.contains_key(&key) {
                    self.announce(packet.src, flow, nic);
                }
                self.receiving.get_mut(&key).expect("it is there").announced = true;
            }
            Header::Token {
                flow,
                number,
                packet,
                left,
            } => {
                let Some(sending) = self.sending.get_mut(&flow) else {
                    return;
                };
                let expiry = nic.now() + self.config.token_expiry;
                self.ready.remove(&(sending.left, sending.start, flow));
                sending.left = left;
                sending.tokens.push_back((expiry, number, packet));
                self.ready.insert((left, sending.start, flow));
                self.send(nic);
            }
            Header::Data {
                flow,
                number,
                packet: which,
            } => self.arrive(packet.src, flow, (number, which), nic),
            Header::Ack { flow } => {
                if let Some(sending) = self.sending.remove(&flow) {
                    (self.ready).remove(&(sending.left, sending.start, flow));
                    let done = Completion {
                        flow,
                        dst: sending.flow.dst,
                        size: sending.flow.size,
                        fct: nic.now() - sending.start,
                    };
                    nic.record(|| done);
                    nic.sent(sending.flow);
                }
            }
        }
    }

    fn port_idle<N: Nic<Phost>>(&mut self, _: u32, nic: &mut N) {
        self.busy = false;
        self.send(nic);
    }

    fn timer<N: Nic<Phost>>(&mut self, _: (), nic: &mut N) {
        // one that an RTS has made too late has expired
        if self.due.is_some_and(|due| due <= nic.now()) {
            self.token(nic);
        }
    }
}
