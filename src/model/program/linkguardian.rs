//! LinkGuardian (Joshi et al., SIGCOMM 2023): a link sends corrupted packets again by itself,
//! and hosts do not notice. the switch before it numbers packets and keeps a copy of each. the
//! switch behind it sees a gap in the numbers and asks for them. what comes after the gap waits
//! in a reordering buffer: it goes round a port that leads back into the switch until it is its
//! turn. dummies follow the last packet of a queue, or nothing would show that it was lost.
//! simplified: numbers have 64 bits, where a header has 16 and an era bit. copies go round such
//! a port as well, for which one that is asked for takes a time drawn up to a round. it lacks
//! the mark that its packet got in the queue. neither buffer takes room from the queues

use super::{Asic, Descriptor, Events, Program};
use crate::kernel::{Duration, Time};
use crate::model::checks::{check_class, check_control, check_order, check_range, check_wait};
use crate::model::directory::{Directory, Source};
use crate::model::host::{MessageHandler, Transport};
use crate::model::packet::{Address, SwitchId};
use crate::model::port::{Admission, Link, check_link};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::convert::Infallible;
use std::ops::Range;
use std::sync::Arc;

/// `presets::linkguardian_2023` has those of the paper
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// N: how many times a packet that was lost is sent again, up to 1,000. so are `dummies`
    pub copies: u32,
    /// the port that leads back into the switch, one for each class and buffer. its loss model
    /// does nothing
    pub loopback: Link,
    /// none: LinkGuardianNB, where nothing waits for a packet that was lost
    pub reordering: Option<Reordering>,
    /// behind the last packet of a queue
    pub dummies: u32,
    /// bytes that a packet is longer by for its number, and again for an ACK
    pub header_size: u32,
    /// of a dummy, of an ACK by itself and of a loss notification
    pub control_size: u32,
    /// for copies and loss notifications. what is protected has a class after it ...
    pub first_class: u8,
    /// ... and before this one, for dummies and ACKs
    pub last_class: u8,
}

/// the reordering buffer of a class
#[derive(Clone, Copy, Debug)]
pub struct Reordering {
    /// ackNoTimeout: a packet that keeps the others waiting for longer is given up
    pub timeout: Duration,
    /// bytes queued at the loopback port at which the far end of the link is paused, and at
    /// which it may go on
    pub pause_threshold: u64,
    pub resume_threshold: u64,
}

/// on a protected link, and on the way back
#[derive(Clone, Copy, PartialEq, Eq, Default, Hash, Debug)]
pub struct Shim {
    tag: Option<Tag>,
    /// the far end has seen this number of this class, or a later one
    ack: Option<(u8, u64)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Tag {
    /// each class has numbers of its own
    class: u8,
    number: u64,
    is_copy: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Message {
    class: u8,
    kind: Kind,
}

/// each names the number after the last that was sent or seen
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Kind {
    Ack { next: u64 },
    Lost { first: u64, next: u64 },
    Dummy { next: u64 },
}

/// none goes to a host
impl<T: Transport> MessageHandler<Message> for T {}

/// of a class at a port
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Timer {
    port: u32,
    class: u8,
    event: Event,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Event {
    /// the copy of this number is found
    Found(u64),
    /// a packet has gone round
    Round,
    /// is the packet that the others wait for late?
    Timeout,
}

/// since the start of the run, at one switch
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Counters {
    /// packets it asked for, and those of them that a copy has replaced
    pub lost: u64,
    pub recovered: u64,
    /// times that others did not wait for a packet any longer
    pub timeouts: u64,
    /// the most bytes kept for one class of a port: of copies, and queued for reordering
    pub max_copied: u64,
    pub max_queued: u64,
}

#[derive(Clone)]
pub struct LinkGuardian {
    config: Config,
    links: Arc<BTreeSet<(SwitchId, u32)>>,
    /// by port and class
    sending: BTreeMap<(u32, u8), Sending>,
    receiving: BTreeMap<(u32, u8), Receiving>,
    /// by port, what is queued in the last class: an ACK for this class, or a dummy
    idle: BTreeMap<u32, VecDeque<Option<u8>>>,
    counters: Counters,
}

type Protected = Descriptor<Shim>;

#[derive(Clone)]
struct Sending {
    /// the numbers of the first copy, of the first packet that is still queued, and of the next
    first: u64,
    queued: u64,
    next: u64,
    /// none: it was asked for
    copies: VecDeque<Option<Protected>>,
    /// of copies whose packets have left the queue
    bytes: u64,
    asked: BTreeMap<u64, Protected>,
}

#[derive(Clone)]
struct Receiving {
    /// after the latest number seen, and what the far end was told of it
    next: u64,
    told: u64,
    /// an ACK is queued
    is_telling: bool,
    /// asked for and not here yet
    missing: BTreeSet<u64>,
    /// ackNo: the number whose turn it is, and since when
    turn: u64,
    since: Time,
    is_timed: bool,
    is_paused: bool,
    waiting: Loopback,
}

/// packets at the port that leads back into the switch
#[derive(Clone)]
struct Loopback {
    free_at: Time,
    /// when each has left the queue, and its number
    packets: VecDeque<(Time, u64, Protected)>,
    /// how many of them have left it, and the bytes of the others
    left: usize,
    bytes: u64,
}

impl Loopback {
    /// the time until it is back
    fn send(&mut self, now: Time, port: &Link, number: u64, packet: Protected) -> Duration {
        let leaves = self.free_at.max(now);
        self.free_at = leaves + port.interval(packet.bytes());
        self.bytes += u64::from(packet.bytes());
        let round = leaves - now + round(port, packet.bytes());
        self.packets.push_back((leaves, number, packet));
        round
    }

    fn queue_length(&mut self, now: Time) -> u64 {
        while let Some((leaves, _, packet)) = self.packets.get(self.left)
            && *leaves <= now
        {
            self.bytes -= u64::from(packet.bytes());
            self.left += 1;
        }
        self.bytes
    }

    fn receive(&mut self, now: Time) -> Option<(u64, Protected)> {
        self.queue_length(now);
        self.left -= 1;
        let (_, number, packet) = self.packets.pop_front()?;
        Some((number, packet))
    }
}

/// a packet of `bytes` through an empty `port`
fn round(port: &Link, bytes: u32) -> Duration {
    port.serialization(bytes) + port.delay
}

impl LinkGuardian {
    /// `links`: the switch and the port that send over each link to protect
    #[track_caller]
    pub fn new(config: Config, links: &[(SwitchId, u32)]) -> LinkGuardian {
        check_range("copies", config.copies, 1..=1_000);
        if let Err(why) = check_link(&config.loopback) {
            panic!("loopback: {why}");
        }
        if let Some(reordering) = config.reordering {
            check_wait("reordering.timeout", reordering.timeout);
            check_order(
                ("reordering.resume_threshold", reordering.resume_threshold),
                ("reordering.pause_threshold", reordering.pause_threshold),
            );
        }
        check_range("dummies", config.dummies, ..=1_000);
        check_range("header_size", config.header_size, ..=65_535);
        check_control("control_size", config.control_size);
        check_class("last_class", config.last_class);
        assert!(
            config.first_class < config.last_class.saturating_sub(1),
            "first_class is {} and last_class {}, and what is protected has a class between them",
            config.first_class,
            config.last_class
        );
        LinkGuardian {
            config,
            links: Arc::new(links.iter().copied().collect()),
            sending: BTreeMap::new(),
            receiving: BTreeMap::new(),
            idle: BTreeMap::new(),
            counters: Counters::default(),
        }
    }

    pub fn counters(&self) -> Counters {
        self.counters
    }

    /// to the port that leads on
    fn depart<H: Clone, X: Asic<H, Self>>(&mut self, mut packet: Protected, asic: &mut X) {
        let Some(port) = asic.route(&mut packet) else {
            return asic.unroutable(packet);
        };
        let class = packet.class();
        let at = (port, class);
        let ack = self.receiving.get_mut(&at).map(|receiving| {
            receiving.told = receiving.next;
            (class, receiving.next)
        });
        let classes = self.config.first_class + 1..self.config.last_class;
        if !asic.registers(port) || !classes.contains(&class) {
            if ack.is_some() {
                write(&mut packet, Shim { tag: None, ack }, &self.config);
            }
            return asic.send(port, packet);
        }
        let sending = self.sending.entry(at).or_insert_with(|| Sending {
            first: 0,
            queued: 0,
            next: 0,
            copies: VecDeque::new(),
            bytes: 0,
            asked: BTreeMap::new(),
        });
        let copy = asic.replicate(&packet);
        let tag = Some(Tag {
            class,
            number: sending.next,
            is_copy: false,
        });
        write(&mut packet, Shim { tag, ack }, &self.config);
        match asic.enqueue(port, packet, u64::MAX) {
            Admission::Accepted => {
                sending.next += 1;
                sending.copies.push_back(Some(copy));
            }
            // numbers are given behind the queue
            Admission::Dropped => asic.consume(copy),
            _ => panic!("a trimmed packet would overtake those before it, which seem lost then"),
        }
    }

    /// `seen` has come, or if it is empty, nothing is under way before it
    fn see<H: Clone, X: Asic<H, Self>>(&mut self, at: (u32, u8), seen: Range<u64>, asic: &mut X) {
        let (port, class) = at;
        let receiving = self.receiving.entry(at).or_insert_with(|| Receiving {
            next: 0,
            told: 0,
            is_telling: false,
            missing: BTreeSet::new(),
            turn: 0,
            since: Time::ZERO,
            is_timed: false,
            is_paused: false,
            waiting: Loopback {
                free_at: Time::ZERO,
                packets: VecDeque::new(),
                left: 0,
                bytes: 0,
            },
        });
        let lost = receiving.next..seen.start;
        receiving.next = receiving.next.max(seen.end);
        if !lost.is_empty() {
            self.counters.lost += lost.end - lost.start;
            let kind = Kind::Lost {
                first: lost.start,
                next: lost.end,
            };
            receiving.missing.extend(lost);
            let Config {
                first_class,
                control_size,
                ..
            } = self.config;
            asic.send_message(port, first_class, control_size, Message { class, kind });
        }
        self.tell(at, asic);
    }

    /// packet `number` goes on, or waits
    fn judge<H: Clone, X: Asic<H, Self>>(
        &mut self,
        at: (u32, u8),
        (number, packet): (u64, Protected),
        asic: &mut X,
    ) {
        let (Some(receiving), now) = (self.receiving.get_mut(&at), asic.now()) else {
            return;
        };
        let (port, class) = at;
        if self.config.reordering.is_some() {
            if number < receiving.turn {
                // came twice, or too late
                return asic.consume(packet);
            }
            if number > receiving.turn {
                let event = Event::Round;
                let loopback = &self.config.loopback;
                let round = receiving.waiting.send(now, loopback, number, packet);
                return asic.timer(round, Timer { port, class, event });
            }
            (receiving.turn, receiving.since) = (number + 1, now);
        }
        self.counters.recovered += u64::from(receiving.missing.remove(&number));
        self.depart(packet, asic);
    }

    /// after every event at the reordering buffer: is there something to wait for, and is the
    /// far end to pause or to go on?
    fn control<H: Clone, X: Asic<H, Self>>(&mut self, at: (u32, u8), asic: &mut X) {
        let (Some(reordering), Some(receiving), now) = (
            self.config.reordering,
            self.receiving.get_mut(&at),
            asic.now(),
        ) else {
            return;
        };
        if !receiving.is_timed && receiving.turn < receiving.next {
            (receiving.is_timed, receiving.since) = (true, now);
            let (port, class) = at;
            let event = Event::Timeout;
            asic.timer(reordering.timeout, Timer { port, class, event });
        }
        let queued = receiving.waiting.queue_length(now);
        self.counters.max_queued = self.counters.max_queued.max(queued);
        if !receiving.is_paused && queued >= reordering.pause_threshold {
            receiving.is_paused = true;
            asic.pause_upstream(at.0, at.1);
        } else if receiving.is_paused && queued <= reordering.resume_threshold {
            receiving.is_paused = false;
            asic.resume_upstream(at.0, at.1);
        }
    }

    /// an ACK, if there is news and none is queued. it leaves when nothing else has to
    fn tell<H: Clone, X: Asic<H, Self>>(&mut self, at: (u32, u8), asic: &mut X) {
        let Some(receiving) = self.receiving.get_mut(&at) else {
            return;
        };
        if receiving.is_telling || receiving.told == receiving.next {
            return;
        }
        (receiving.is_telling, receiving.told) = (true, receiving.next);
        let next = receiving.next;
        self.send_idle(at, Kind::Ack { next }, asic);
    }

    /// in the last class
    fn send_idle<H: Clone, X: Asic<H, Self>>(&mut self, at: (u32, u8), kind: Kind, asic: &mut X) {
        let (port, class) = at;
        let ack = matches!(kind, Kind::Ack { .. }).then_some(class);
        self.idle.entry(port).or_default().push_back(ack);
        let Config {
            last_class,
            control_size,
            ..
        } = self.config;
        asic.send_message(port, last_class, control_size, Message { class, kind });
    }

    /// nobody asks for copies before `next` any more
    fn acknowledged<H: Clone, X: Asic<H, Self>>(&mut self, at: (u32, u8), next: u64, asic: &mut X) {
        let Some(sending) = self.sending.get_mut(&at) else {
            return;
        };
        while sending.first < next.min(sending.queued) {
            sending.first += 1;
            if let Some(copy) = sending.copies.pop_front().flatten() {
                sending.bytes -= u64::from(copy.bytes());
                asic.consume(copy);
            }
        }
    }

    /// the far end asks for `lost`
    fn asked<H: Clone, X: Asic<H, Self>>(&mut self, at: (u32, u8), lost: Range<u64>, asic: &mut X) {
        let Some(sending) = self.sending.get_mut(&at) else {
            return;
        };
        for number in lost {
            let place = number
                .checked_sub(sending.first)
                .map(|place| place as usize);
            let copy = place.and_then(|place| sending.copies.get_mut(place)?.take());
            let Some(copy) = copy else {
                continue;
            };
            sending.bytes -= u64::from(copy.bytes());
            let round = round(&self.config.loopback, copy.bytes());
            sending.asked.insert(number, copy);
            let found = Duration::from_ps(1 + asic.random().below(round.as_ps()));
            let timer = Timer {
                port: at.0,
                class: at.1,
                event: Event::Found(number),
            };
            asic.timer(found, timer);
        }
    }
}

/// puts `shim` on a packet, which is longer by it
fn write(packet: &mut Protected, shim: Shim, config: &Config) {
    let bytes = packet.bytes() + config.header_size * headers(shim);
    packet.set_bytes(bytes);
    packet.shim = shim;
}

fn headers(shim: Shim) -> u32 {
    u32::from(shim.tag.is_some()) + u32::from(shim.ack.is_some())
}

impl<H: Clone> Program<H> for LinkGuardian {
    type Shim = Shim;
    type Message = Message;
    type Timer = Timer;
    type Input = Infallible;
    type Record = Infallible;
    /// whether the link is protected
    type Registers = bool;

    const EVENTS: Events = Events::NONE.ingress().dequeued();
    const SELECTS_NEXT_HOPS: bool = false;
    const READS_ENTROPY: bool = false;
    const DUPLICATES_PACKETS: bool = false;

    fn check(&self, directory: &Directory) -> Result<(), String> {
        let is_there = |(switch, port): &&(SwitchId, u32)| {
            let most = u32::from(u16::MAX);
            let fits = switch.0 < most && *port < most;
            fits && directory.has_port(Address::new(*switch, *port))
        };
        match self.links.iter().find(|link| !is_there(link)) {
            Some((switch, port)) => Err(format!(
                "protects the link at port {port} of switch {}, which is not there",
                switch.0
            )),
            None => Ok(()),
        }
    }

    fn registers(&self, switch: SwitchId, port: u32) -> bool {
        self.links.contains(&(switch, port))
    }

    fn ingress<X: Asic<H, Self>>(&mut self, from: u32, mut packet: Protected, asic: &mut X) {
        let shim = std::mem::take(&mut packet.shim);
        let bytes = packet.bytes() - self.config.header_size * headers(shim);
        packet.set_bytes(bytes);
        if let Some((class, next)) = shim.ack {
            self.acknowledged((from, class), next, asic);
        }
        let Some(tag) = shim.tag else {
            return self.depart(packet, asic);
        };
        let (at, number) = ((from, tag.class), tag.number);
        packet.set_class(tag.class);
        if !tag.is_copy {
            self.see(at, number..number + 1, asic);
        } else if self.config.reordering.is_none() {
            let receiving = self.receiving.get(&at);
            if !receiving.is_some_and(|receiving| receiving.missing.contains(&number)) {
                return asic.consume(packet);
            }
        }
        self.judge(at, (number, packet), asic);
        self.control(at, asic);
    }

    fn message<X: Asic<H, Self>>(&mut self, from: Source, message: Message, asic: &mut X) {
        let at = (from.port, message.class);
        match message.kind {
            Kind::Ack { next } => self.acknowledged(at, next, asic),
            Kind::Lost { first, next } => self.asked(at, first..next, asic),
            Kind::Dummy { next } => {
                self.see(at, next..next, asic);
                self.control(at, asic);
            }
        }
    }

    fn timer<X: Asic<H, Self>>(&mut self, timer: Timer, asic: &mut X) {
        let Timer { port, class, event } = timer;
        let (at, now) = ((port, class), asic.now());
        match event {
            Event::Found(number) => {
                let copy = self.sending.get_mut(&at);
                let Some(mut copy) = copy.and_then(|sending| sending.asked.remove(&number)) else {
                    return;
                };
                copy.set_class(self.config.first_class);
                let tag = Some(Tag {
                    class,
                    number,
                    is_copy: true,
                });
                write(&mut copy, Shim { tag, ack: None }, &self.config);
                for _ in 1..self.config.copies {
                    let another = asic.replicate(&copy);
                    asic.send(port, another);
                }
                asic.send(port, copy);
            }
            Event::Round => {
                let receiving = self.receiving.get_mut(&at);
                if let Some(back) = receiving.and_then(|receiving| receiving.waiting.receive(now)) {
                    self.judge(at, back, asic);
                    self.control(at, asic);
                }
            }
            Event::Timeout => {
                let (Some(reordering), Some(receiving)) =
                    (self.config.reordering, self.receiving.get_mut(&at))
                else {
                    return;
                };
                if now >= receiving.since + reordering.timeout && receiving.turn < receiving.next {
                    self.counters.timeouts += 1;
                    receiving.missing.remove(&receiving.turn);
                    (receiving.turn, receiving.since) = (receiving.turn + 1, now);
                }
                receiving.is_timed = receiving.turn < receiving.next;
                if receiving.is_timed {
                    let left = receiving.since + reordering.timeout - now;
                    asic.timer(left, timer);
                }
            }
        }
    }

    fn dequeued<X: Asic<H, Self>>(&mut self, port: u32, class: u8, asic: &mut X) {
        if class == self.config.last_class {
            let left = self.idle.get_mut(&port).and_then(VecDeque::pop_front);
            if let Some(Some(class)) = left {
                if let Some(receiving) = self.receiving.get_mut(&(port, class)) {
                    receiving.is_telling = false;
                }
                self.tell((port, class), asic);
            }
            return;
        }
        let at = (port, class);
        let Some(sending) = self.sending.get_mut(&at) else {
            return;
        };
        let place = (sending.queued - sending.first) as usize;
        if let Some(Some(copy)) = sending.copies.get(place) {
            sending.bytes += u64::from(copy.bytes());
            self.counters.max_copied = self.counters.max_copied.max(sending.bytes);
        }
        sending.queued += 1;
        if sending.queued == sending.next {
            let next = sending.next;
            for _ in 0..self.config.dummies {
                self.send_idle(at, Kind::Dummy { next }, asic);
            }
        }
    }
}
