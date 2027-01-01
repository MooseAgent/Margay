//! SIRD (Prasopoulos et al., NSDI 2025), with a flow as one message. a receiver gives credit for
//! its own link, and never has more than B of it out, so B less a BDP is all that can queue there.
//! uplinks of senders and the core are not its own: there it goes by marks, those of the switches
//! and a bit that a sender sets while it has more credit than it can use. DCTCP's rule makes a limit
//! for each sender out of each of the two, and the lower one counts. a short message goes without
//! credit, and counts as if it had some.
//! credit counts what a packet takes of a link. it is for a sender, which uses it for any of its
//! messages to that receiver

use super::app::ReceivedFlow;
use super::checks::{
    SHARE, check_class, check_control, check_order, check_range, check_sizes, check_wait,
};
use super::directory::HostId;
use super::host::{Flow, Nic, Transport, resolve};
use super::packet::{Address, Ecn, Packet};
use super::pieces::Pieces;
use super::port::Speed;
use crate::kernel::{Duration, Time};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Bound;

/// `presets` has those of the paper's simulations
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// payload bytes of a full packet
    pub mss: u32,
    /// header bytes of a data packet
    pub header_size: u32,
    /// bytes of a CREDIT, a REQUEST and a RESEND, and of the shortest data packet
    pub control_size: u32,
    /// preamble and inter-frame gap, which credit counts too
    pub wire_overhead: u32,
    /// a receiver gives no credit faster
    pub line_rate: Speed,
    /// most credit that one sender may have
    pub bdp: u64,
    /// B: most credit that a receiver has out, which every sender of its shares
    pub max_credit: u64,
    /// `UnschT`: a message that takes no more goes without credit
    pub unscheduled_threshold: u64,
    /// `SThr`: a sender with more credit, and more than one message, sets the bit
    pub sender_threshold: u64,
    /// DCTCP's g
    pub gain: f64,
    /// the limit of a sender goes no lower than this by its own bit
    pub min_sender_limit: u64,
    /// and by the marks of switches
    pub min_network_limit: u64,
    /// the limits change with each packet of a sender. the paper has DATA alone
    pub every_packet: bool,
    /// traffic class of data without credit, and of control packets
    pub unscheduled_class: u8,
    /// of data with credit
    pub scheduled_class: u8,
    /// a receiver asks again for what it misses of a message after this long without a packet of
    /// it. `None` where nothing is lost
    pub resend_timeout: Option<Duration>,
}

impl Config {
    /// what a packet with so many bytes of payload takes of a link
    fn cost(&self, payload: u64) -> u64 {
        let bytes = payload + u64::from(self.header_size);
        bytes.max(self.control_size.into()) + u64::from(self.wire_overhead)
    }

    /// that of a message, or of a part in full packets
    fn cost_of_message(&self, bytes: u64) -> u64 {
        let mss = u64::from(self.mss);
        let last = bytes % mss;
        let full = bytes / mss * self.cost(mss);
        full + if last > 0 { self.cost(last) } else { 0 }
    }
}

/// header of a SIRD packet. bytes count from 0
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Header {
    /// the sender has this message, and waits for credit
    Request(Message),
    Data(Data),
    /// for any message to this receiver
    Credit {
        receiver: HostId,
        bytes: u32,
    },
    /// the sender is to send this once more, and may send it if it has not. whole, since a sender
    /// keeps nothing of a message it has sent
    Resend(Data),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Message {
    pub src: HostId,
    /// `Flow::id`, `Flow::size` and `Flow::tag`
    pub flow: u32,
    pub size: u64,
    pub tag: u64,
    /// the first bytes, which go without credit
    pub unscheduled_bytes: u64,
    /// when it was started
    pub start: Time,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Data {
    pub message: Message,
    pub offset: u64,
    pub payload: u32,
    /// `sird.csn`: the sender has more credit than it can use
    pub congested: bool,
    /// asked for by a RESEND
    pub is_retransmission: bool,
}

/// written by a receiver when every byte of a message has arrived
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Completion {
    pub flow: u32,
    pub src: HostId,
    pub size: u64,
    /// flow completion time: from `Transport::start` at the sender to the last arrival
    pub fct: Duration,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Timer {
    /// the link has room for the next credit
    Credit,
    /// looks after a message of this host
    Resend(HostId, u32),
}

/// SIRD at one host
#[derive(Clone)]
pub struct Sird {
    config: Config,
    /// messages with bytes left to send, by `Flow::id`
    sending: BTreeMap<u32, Sending>,
    receivers: BTreeMap<HostId, Receiver>,
    /// those with credit for a packet, and the bytes left of the message that it is for
    ready: BTreeMap<HostId, u64>,
    /// the last one that had its turn
    turn: Option<HostId>,
    /// the next packet goes to the shortest message, and the one after to the next in turn
    by_size: bool,
    /// credit of all receivers that has no packet yet
    unused: u64,
    /// `port_idle` is to come
    busy: bool,
    senders: BTreeMap<HostId, Sender>,
    /// messages that have not arrived in full, by sender and `Flow::id`
    receiving: BTreeMap<(HostId, u32), Receiving>,
    /// those that need credit: bytes that have not arrived, sender, `Flow::id`
    waiting: BTreeSet<(u64, HostId, u32)>,
    /// messages complete after a RESEND: what comes of them later is a copy
    repeated: BTreeSet<(HostId, u32)>,
    /// credit that is out
    out: u64,
    /// the next credit not before
    next: Time,
    /// `Timer::Credit` is to come
    timed: bool,
    /// packets sent
    sent: u32,
}

#[derive(Clone)]
struct Sending {
    flow: Flow,
    message: Message,
    next: u64,
}

/// whom this host sends to
#[derive(Clone)]
struct Receiver {
    address: Address,
    credit: u64,
    /// bytes left, `Flow::id`
    messages: BTreeSet<(u64, u32)>,
    /// those among them that it has not heard of. what they have without credit, it counts when it
    /// hears of them, so they go first
    unheard: VecDeque<u32>,
}

/// who sends to this host
#[derive(Clone)]
struct Sender {
    /// credit that it has, or that is on its way back with data
    credit: u64,
    /// messages of which bytes are missing
    open: u32,
    /// by its own bit, and by the marks of switches
    limits: [Limit; 2],
    /// packets since DCTCP's alpha last changed, and after how many it does next
    seen: u64,
    window: u64,
}

impl Sender {
    fn new(config: &Config) -> Sender {
        let limit = Limit {
            bytes: config.bdp,
            alpha: 0.0,
            marked: 0,
            since: 0,
            pause: config.bdp / config.cost(config.mss.into()),
        };
        Sender {
            credit: 0,
            open: 0,
            limits: [limit.clone(), limit],
            seen: 0,
            window: 1,
        }
    }

    /// the lower limit counts
    fn limit(&self) -> u64 {
        self.limits[0].bytes.min(self.limits[1].bytes)
    }

    /// for a packet with these marks: both limits grow by a packet in an RTT, and one that has
    /// marks falls by DCTCP's rule, once in 1.5 RTTs
    fn adjust(&mut self, config: &Config, marks: [bool; 2]) {
        let packet = config.cost(config.mss.into());
        let limit = self.limit();
        self.seen += 1;
        let ends = self.seen >= self.window;
        let least = [config.min_sender_limit, config.min_network_limit];
        for ((limit_of, marked), least) in self.limits.iter_mut().zip(marks).zip(least) {
            limit_of.marked += u64::from(marked);
            limit_of.since += 1;
            if ends {
                let share = limit_of.marked as f64 / self.seen as f64;
                limit_of.alpha += config.gain * (share - limit_of.alpha);
                limit_of.marked = 0;
            }
            let mut bytes = limit_of.bytes.saturating_add(packet * packet / limit);
            if marked && limit_of.since >= limit_of.pause {
                bytes -= (limit_of.bytes as f64 * limit_of.alpha / 2.0) as u64;
                limit_of.since = 0;
                limit_of.pause = limit.saturating_mul(3) / 2 / packet;
            }
            limit_of.bytes = bytes.clamp(least, config.bdp);
        }
        if ends {
            self.seen = 0;
            self.window = self.limit() / packet;
        }
    }
}

/// DCTCP's window, for credit
#[derive(Clone)]
struct Limit {
    bytes: u64,
    alpha: f64,
    marked: u64,
    /// packets since it was last cut, and after how many it may be again
    since: u64,
    pause: u64,
}

#[derive(Clone)]
struct Receiving {
    from: Address,
    message: Message,
    /// bytes that may be sent
    allowed: u64,
    pieces: Pieces,
    heard: Time,
    asked: bool,
}

impl Sird {
    #[track_caller]
    pub fn new(config: Config) -> Sird {
        check_sizes(config.mss, config.header_size);
        check_control("control_size", config.control_size);
        check_range("wire_overhead", config.wire_overhead, 0..=u16::MAX.into());
        let packet = config.cost(config.mss.into());
        check_range("bdp", config.bdp, packet..=u64::MAX);
        check_range("max_credit", config.max_credit, packet..=u64::MAX);
        check_range("gain", config.gain, SHARE);
        check_order(
            ("min_sender_limit", config.min_sender_limit),
            ("bdp", config.bdp),
        );
        check_order(
            ("min_network_limit", config.min_network_limit),
            ("bdp", config.bdp),
        );
        check_class("unscheduled_class", config.unscheduled_class);
        check_class("scheduled_class", config.scheduled_class);
        if let Some(timeout) = config.resend_timeout {
            check_wait("resend_timeout", timeout);
        }
        Sird {
            config,
            sending: BTreeMap::new(),
            receivers: BTreeMap::new(),
            ready: BTreeMap::new(),
            turn: None,
            by_size: false,
            unused: 0,
            busy: false,
            senders: BTreeMap::new(),
            receiving: BTreeMap::new(),
            waiting: BTreeSet::new(),
            repeated: BTreeSet::new(),
            out: 0,
            next: Time::ZERO,
            timed: false,
            sent: 0,
        }
    }

    /// each packet takes a path of its own
    fn packet<N: Nic<Sird>>(
        &mut self,
        dst: Address,
        bytes: u32,
        class: u8,
        header: Header,
        nic: &mut N,
    ) {
        self.sent = self.sent.wrapping_add(1);
        let packet = Packet {
            entropy: self.sent,
            class,
            ecn: Ecn::Ect,
            ..Packet::new(dst, nic.address(0), bytes, header)
        };
        nic.send(0, packet);
    }

    fn control<N: Nic<Sird>>(&mut self, dst: Address, header: Header, nic: &mut N) {
        let (bytes, class) = (self.config.control_size, self.config.unscheduled_class);
        self.packet(dst, bytes, class, header, nic);
    }

    fn data<N: Nic<Sird>>(&mut self, dst: Address, data: Data, nic: &mut N) {
        let bytes = (data.payload + self.config.header_size).max(self.config.control_size);
        let class = match data.offset < data.message.unscheduled_bytes {
            true => self.config.unscheduled_class,
            false => self.config.scheduled_class,
        };
        self.packet(dst, bytes, class, Header::Data(data), nic);
    }

    /// the message to this receiver whose packet is next, if there is credit for it
    fn candidate(&self, receiver: &Receiver) -> Option<(u64, u32)> {
        let unheard = receiver.unheard.front().map(|id| {
            let sending = &self.sending[id];
            (sending.flow.size - sending.next, *id)
        });
        let (left, id) = unheard.or_else(|| receiver.messages.first().copied())?;
        let cost = self.config.cost(left.min(self.config.mss.into()));
        (receiver.credit >= cost).then_some((left, id))
    }

    /// its credit or its messages have changed
    fn refresh(&mut self, host: HostId) {
        match self.candidate(&self.receivers[&host]) {
            Some((left, _)) => self.ready.insert(host, left),
            None => self.ready.remove(&host),
        };
    }

    /// half of the packets go to the shortest message, and half to the receivers in turn, so that
    /// each keeps hearing from this sender
    fn pick(&mut self) -> Option<HostId> {
        self.by_size = !self.by_size;
        let host = if self.by_size {
            let shortest = self.ready.iter().min_by_key(|(_, left)| **left)?;
            *shortest.0
        } else {
            let after = self.turn.map_or(Bound::Unbounded, Bound::Excluded);
            let next = self.ready.range((after, Bound::Unbounded)).next();
            let host = *next.or_else(|| self.ready.first_key_value())?.0;
            self.turn = Some(host);
            host
        };
        Some(host)
    }

    /// while the port is free: one packet
    fn send<N: Nic<Sird>>(&mut self, nic: &mut N) {
        if self.busy {
            return;
        }
        let Some(host) = self.pick() else {
            return;
        };
        let (left, id) = self.candidate(&self.receivers[&host]).expect("ready");
        let payload = left.min(self.config.mss.into());
        let cost = self.config.cost(payload);
        self.unused -= cost;
        // with one message there is nothing else that it could send
        let congested = self.unused > self.config.sender_threshold && self.sending.len() > 1;
        let sending = self.sending.get_mut(&id).expect("listed");
        let data = Data {
            message: sending.message,
            offset: sending.next,
            payload: payload as u32,
            congested,
            is_retransmission: false,
        };
        sending.next += payload;
        let receiver = self.receivers.get_mut(&host).expect("ready");
        receiver.credit -= cost;
        if receiver.unheard.front() == Some(&id) {
            receiver.unheard.pop_front();
        }
        receiver.messages.remove(&(left, id));
        if left > payload {
            receiver.messages.insert((left - payload, id));
        } else {
            nic.sent(sending.flow);
            self.sending.remove(&id);
        }
        let dst = receiver.address;
        self.refresh(host);
        self.data(dst, data, nic);
        self.busy = true;
        nic.notify_idle(0);
    }

    fn allow<N: Nic<Sird>>(&mut self, host: HostId, bytes: u64, nic: &mut N) {
        if let Some(receiver) = self.receivers.get_mut(&host) {
            receiver.credit += bytes;
            self.unused += bytes;
            self.refresh(host);
            self.send(nic);
        }
    }

    /// credit for a packet of the message with the fewest bytes missing whose sender may have
    /// more, at the speed of the link
    fn grant<N: Nic<Sird>>(&mut self, nic: &mut N) {
        let Config { mss, bdp, .. } = self.config;
        while !self.timed {
            let may = self.waiting.iter().find_map(|(left, src, id)| {
                let (message, sender) = (&self.receiving[&(*src, *id)], &self.senders[src]);
                let payload = (message.message.size - message.allowed).min(mss.into());
                let cost = self.config.cost(payload);
                let may = sender.credit <= sender.limit() && sender.credit + cost <= bdp;
                may.then_some((*left, (*src, *id), payload, cost))
            });
            let Some((left, key, payload, cost)) = may else {
                return;
            };
            if self.out + cost > self.config.max_credit {
                return;
            }
            if nic.now() < self.next {
                self.timed = true;
                return nic.timer(self.next - nic.now(), Timer::Credit);
            }
            self.next = nic.now() + self.config.line_rate.time(cost);
            self.out += cost;
            self.senders.get_mut(&key.0).expect("found").credit += cost;
            let message = self.receiving.get_mut(&key).expect("found");
            message.allowed += payload;
            let to = message.from;
            if message.allowed == message.message.size {
                self.waiting.remove(&(left, key.0, key.1));
                if left == 0 {
                    self.receiving.remove(&key);
                }
            }
            let credit = Header::Credit {
                receiver: nic.host(),
                bytes: cost as u32,
            };
            self.control(to, credit, nic);
        }
    }

    /// a packet names a message. false if it is over
    fn hear<N: Nic<Sird>>(&mut self, from: Address, message: Message, nic: &mut N) -> bool {
        let key = (message.src, message.flow);
        if let Some(known) = self.receiving.get_mut(&key) {
            known.heard = nic.now();
            return true;
        }
        if self.repeated.contains(&key) {
            return false;
        }
        let config = &self.config;
        let sender = (self.senders.entry(message.src)).or_insert_with(|| Sender::new(config));
        let unscheduled = config.cost_of_message(message.unscheduled_bytes);
        sender.credit += unscheduled;
        sender.open += 1;
        self.out += unscheduled;
        if message.unscheduled_bytes < message.size {
            self.waiting
                .insert((message.size, message.src, message.flow));
        }
        let receiving = Receiving {
            from,
            message,
            allowed: message.unscheduled_bytes,
            pieces: Pieces::default(),
            heard: nic.now(),
            asked: false,
        };
        self.receiving.insert(key, receiving);
        if let Some(resend) = self.config.resend_timeout {
            nic.timer(resend, Timer::Resend(message.src, message.flow));
        }
        true
    }

    /// a message of this sender has arrived in full. if it was the last one, credit that is still
    /// out or to be given has no use: a RESEND brought more
    fn ended(&mut self, src: HostId) {
        let sender = self.senders.get_mut(&src).expect("heard of");
        sender.open -= 1;
        if sender.open == 0 {
            self.out -= std::mem::take(&mut sender.credit);
            let of_it = self.waiting.range((0, src, 0)..=(0, src, u32::MAX));
            for (left, src, id) in of_it.copied().collect::<Vec<_>>() {
                self.waiting.remove(&(left, src, id));
                self.receiving.remove(&(src, id));
            }
        }
    }

    fn arrive<N: Nic<Sird>>(&mut self, from: Address, data: Data, nic: &mut N) {
        let Message {
            src, flow, size, ..
        } = data.message;
        let key = (src, flow);
        if data.is_retransmission && !self.receiving.contains_key(&key)
            || !self.hear(from, data.message, nic)
        {
            return;
        }
        let message = self.receiving.get_mut(&key).expect("heard of");
        let before = size - message.pieces.arrived();
        let end = data.offset + u64::from(data.payload);
        let new = message.pieces.add(data.offset, end);
        let left = before - new;
        let waits = message.allowed < size;
        if waits && self.waiting.remove(&(before, src, flow)) {
            self.waiting.insert((left, src, flow));
        }
        if new > 0 {
            let sender = self.senders.get_mut(&src).expect("heard of");
            let back = self.config.cost(new).min(sender.credit);
            sender.credit -= back;
            self.out -= back;
        }
        if new > 0 && left == 0 {
            if message.asked {
                self.repeated.insert(key);
            }
            let fct = nic.now().since(message.message.start);
            // one that got here on the credit of another waits, for the other needs the credit
            if !waits {
                self.receiving.remove(&key);
            }
            self.ended(src);
            nic.record(|| Completion {
                flow,
                src,
                size,
                fct,
            });
            nic.received(ReceivedFlow::new(src, flow, data.message.tag));
        }
        self.grant(nic);
    }
}

impl Transport for Sird {
    type Header = Header;
    type Timer = Timer;
    type Record = Completion;

    const HANDLES_INIT: bool = false;

    fn start<N: Nic<Sird>>(&mut self, flow: Flow, nic: &mut N) {
        let address = resolve(nic, 0, flow.dst);
        let config = self.config;
        let receiver = self.receivers.entry(flow.dst).or_insert_with(|| Receiver {
            address,
            credit: 0,
            messages: BTreeSet::new(),
            unheard: VecDeque::new(),
        });
        // a short message goes without credit, as far as a BDP is not exceeded by what there is
        let cost = config.cost_of_message(flow.size);
        let unscheduled_bytes = match cost <= config.unscheduled_threshold {
            true if receiver.credit + cost <= config.bdp => flow.size,
            true => {
                let packet = config.cost(config.mss.into());
                let room = config.bdp.saturating_sub(receiver.credit);
                flow.size
                    .min((room / packet).max(1) * u64::from(config.mss))
            }
            false => 0,
        };
        let message = Message {
            src: nic.host(),
            flow: flow.id,
            size: flow.size,
            tag: flow.tag,
            unscheduled_bytes,
            start: nic.now(),
        };
        receiver.messages.insert((flow.size, flow.id));
        if unscheduled_bytes > 0 {
            receiver.unheard.push_back(flow.id);
        }
        let sending = Sending {
            flow,
            message,
            next: 0,
        };
        self.sending.insert(flow.id, sending);
        if unscheduled_bytes > 0 {
            self.allow(flow.dst, config.cost_of_message(unscheduled_bytes), nic);
        } else {
            self.control(address, Header::Request(message), nic);
        }
    }

    fn receive<N: Nic<Sird>>(&mut self, _: u32, packet: Packet<Header>, nic: &mut N) {
        let config = &self.config;
        let heard = match packet.header {
            Header::Data(data) => Some((data.message.src, data.congested)),
            Header::Request(message) if config.every_packet => Some((message.src, false)),
            Header::Credit { receiver, .. } if config.every_packet => Some((receiver, false)),
            _ => None,
        };
        if let Some((host, congested)) = heard {
            let sender = (self.senders.entry(host)).or_insert_with(|| Sender::new(config));
            sender.adjust(config, [congested, packet.ecn == Ecn::Ce]);
        }
        match packet.header {
            Header::Data(data) => self.arrive(packet.src, data, nic),
            Header::Request(message) => {
                self.hear(packet.src, message, nic);
                self.grant(nic);
            }
            Header::Credit { receiver, bytes } => self.allow(receiver, bytes.into(), nic),
            Header::Resend(data) => match self.sending.get(&data.message.flow) {
                // it waits for others, or the credit was lost
                Some(sending) if data.offset >= sending.next => {
                    let cost = self.config.cost_of_message(data.payload.into());
                    self.allow(sending.flow.dst, cost, nic);
                }
                _ => self.data(packet.src, data, nic),
            },
        }
    }

    fn port_idle<N: Nic<Sird>>(&mut self, _: u32, nic: &mut N) {
        self.busy = false;
        self.send(nic);
    }

    fn timer<N: Nic<Sird>>(&mut self, timer: Timer, nic: &mut N) {
        let Timer::Resend(src, flow) = timer else {
            self.timed = false;
            return self.grant(nic);
        };
        let (Some(message), Some(mut next)) = (
            self.receiving.get_mut(&(src, flow)),
            self.config.resend_timeout,
        ) else {
            return;
        };
        let silent = nic.now() - message.heard;
        if silent < next {
            next = next - silent;
        } else if let Some((offset, end)) = message.pieces.missing(message.allowed) {
            message.asked = true;
            let data = Data {
                message: message.message,
                offset,
                payload: (end - offset).min(self.config.mss.into()) as u32,
                congested: false,
                is_retransmission: true,
            };
            let to = message.from;
            self.control(to, Header::Resend(data), nic);
        }
        nic.timer(next, timer);
    }
}
