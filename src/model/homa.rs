//! Homa (Montazeri et al., SIGCOMM 2018), with a flow as one message. a sender sends the
//! first bytes of a message without asking, in a traffic class by its size. for the rest it
//! waits for GRANTs. a receiver grants to the few messages with the fewest bytes left, one to
//! a sender and each in a class of its own, and keeps an RTT of bytes granted ahead of what
//! has arrived. a sender, too, serves the message with the fewest bytes left.
//! simplified: the sizes that divide the classes are given, where a receiver takes them from
//! the traffic it sees. and a message of which nothing arrives is not asked for again, which
//! in Homa the client of an RPC does

use super::app::ReceivedFlow;
use super::checks::{check_control, check_range, check_sizes, check_thresholds, check_wait};
use super::classes::CLASSES;
use super::directory::HostId;
use super::host::{Flow, Nic, Transport, resolve};
use super::packet::{Address, Packet};
use super::pieces::Pieces;
use crate::kernel::{Duration, Time};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// `presets` has those of the paper's simulations
#[derive(Clone, Debug)]
pub struct Config {
    /// payload bytes of a full packet
    pub mss: u32,
    /// header bytes of a data packet
    pub header_size: u32,
    /// bytes of a GRANT and of a RESEND, and of the shortest data packet
    pub control_size: u32,
    /// bytes of payload that a message sends without a grant: RTTbytes
    pub unscheduled_bytes: u64,
    /// those that a receiver grants ahead of what has arrived. in the paper RTTbytes as well
    pub rtt_bytes: u64,
    /// the largest message of each unscheduled class but the last, from class 0 on.
    /// `balance` sets them
    pub cutoffs: Arc<[u64]>,
    /// an unscheduled packet goes in the class of the bytes left of its message, not of the
    /// size of it. so do the last `rtt_bytes` of a granted message, where that class is the
    /// better one. HomaSimulation has it so
    pub by_bytes_left: bool,
    /// scheduled classes, which follow. as many messages are granted at a time
    pub scheduled_classes: u8,
    /// a receiver asks again for what it misses of a message after this long without a
    /// packet of it, though it may only wait in a queue. `None` where nothing is lost
    pub resend_timeout: Option<Duration>,
}

impl Config {
    /// sets `cutoffs` so that each of `classes` unscheduled classes gets an equal share of what
    /// is sent in them, GRANTs included, for messages like `sizes`: a sample, or a trace
    pub fn balance(&mut self, sizes: &[u64], classes: u8) {
        let (mss, unscheduled) = (u64::from(self.mss), self.unscheduled_bytes);
        // bytes by the size, or the bytes left, that gives them their class
        let mut sent = BTreeMap::from([(0, 0)]);
        for size in sizes.iter().copied() {
            let grants = size.saturating_sub(unscheduled).div_ceil(mss);
            *sent.entry(0).or_default() += grants * u64::from(self.control_size);
            let first = (0..size.min(unscheduled)).step_by(self.mss as usize);
            let last = size.saturating_sub(self.rtt_bytes).max(unscheduled)..size;
            let last = last
                .step_by(self.mss as usize)
                .filter(|_| self.by_bytes_left);
            for offset in first.chain(last) {
                let left = size - offset;
                let bytes = left.min(mss) + u64::from(self.header_size);
                let by = if self.by_bytes_left { left } else { size };
                *sent.entry(by).or_default() += bytes.max(self.control_size.into());
            }
        }
        let (whole, mut sum) = (sent.values().sum::<u64>(), 0);
        let mut cutoffs = Vec::new();
        for (by, bytes) in sent {
            sum += bytes;
            let next = cutoffs.len() as u64 + 1;
            if next < classes.into() && sum * u64::from(classes) >= whole * next {
                cutoffs.push(by);
            }
        }
        self.cutoffs = cutoffs.into();
    }
}

/// header of a Homa packet. bytes count from 0
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Header {
    Data(Data),
    /// the sender may send the bytes before `offset`, in `class`
    Grant {
        flow: u32,
        offset: u64,
        class: u8,
    },
    /// the sender is to send this once more, in the class given, and may send it if it has
    /// not. whole, since a sender keeps nothing of a message it has sent
    Resend(Data, u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Data {
    pub src: HostId,
    /// `Flow::id`, `Flow::size` and `Flow::tag`
    pub flow: u32,
    pub size: u64,
    pub tag: u64,
    pub offset: u64,
    pub payload: u32,
    /// asked for by a RESEND
    pub is_retransmission: bool,
    /// when the message was started
    pub start: Time,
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

/// Homa at one host
#[derive(Clone)]
pub struct Homa {
    config: Config,
    /// messages with bytes left to send, by `Flow::id`
    sending: BTreeMap<u32, Sending>,
    /// those that may send now: bytes left, `Flow::id`
    ready: BTreeSet<(u64, u32)>,
    /// messages that have not arrived in full, by sender and `Flow::id`
    receiving: BTreeMap<(HostId, u32), Receiving>,
    /// those that need a grant: bytes not granted, sender, `Flow::id`
    waiting: BTreeSet<(u64, HostId, u32)>,
    /// messages complete after a RESEND: what comes of them later is a copy
    repeated: BTreeSet<(HostId, u32)>,
    /// packets sent
    sent: u32,
    /// `port_idle` is to come
    busy: bool,
}

#[derive(Clone)]
struct Sending {
    flow: Flow,
    dst: Address,
    next: u64,
    /// bytes that may be sent, and the class of those a grant allows
    offset: u64,
    class: u8,
    start: Time,
}

#[derive(Clone)]
struct Receiving {
    from: Address,
    size: u64,
    tag: u64,
    pieces: Pieces,
    /// may be sent
    offset: u64,
    start: Time,
    heard: Time,
    asked: bool,
}

impl Homa {
    #[track_caller]
    pub fn new(config: Config) -> Homa {
        check_sizes(config.mss, config.header_size);
        check_control("control_size", config.control_size);
        check_range("unscheduled_bytes", config.unscheduled_bytes, 1..);
        check_range("rtt_bytes", config.rtt_bytes, 1..);
        check_thresholds("cutoffs", &config.cutoffs, 0);
        check_range("scheduled_classes", config.scheduled_classes, 1..);
        let classes = config.cutoffs.len() + 1 + usize::from(config.scheduled_classes);
        assert!(
            classes <= CLASSES,
            "cutoffs and scheduled_classes ask for {classes} classes, and a port has 32 at most"
        );
        if let Some(timeout) = config.resend_timeout {
            check_wait("resend_timeout", timeout);
        }
        Homa {
            config,
            sending: BTreeMap::new(),
            ready: BTreeSet::new(),
            receiving: BTreeMap::new(),
            waiting: BTreeSet::new(),
            repeated: BTreeSet::new(),
            sent: 0,
            busy: false,
        }
    }

    /// traffic classes that a port needs
    pub fn classes(&self) -> usize {
        self.config.cutoffs.len() + 1 + usize::from(self.config.scheduled_classes)
    }

    fn unscheduled_class(&self, size: u64) -> u8 {
        self.config.cutoffs.partition_point(|cutoff| *cutoff < size) as u8
    }

    /// of the packet at `offset` of a message
    fn class(&self, size: u64, offset: u64, granted: u8) -> u8 {
        let Config {
            unscheduled_bytes,
            rtt_bytes,
            by_bytes_left,
            ..
        } = self.config;
        let left = size - offset;
        match offset < unscheduled_bytes {
            true if by_bytes_left => self.unscheduled_class(left),
            true => self.unscheduled_class(size),
            false if by_bytes_left && left <= rtt_bytes => {
                granted.min(self.unscheduled_class(left))
            }
            false => granted,
        }
    }

    /// while the port is free: one packet of the message with the fewest bytes left
    fn send<N: Nic<Homa>>(&mut self, nic: &mut N) {
        if self.busy {
            return;
        }
        let Some((left, id)) = self.ready.pop_first() else {
            return;
        };
        let sending = self.sending.get_mut(&id).expect("it is ready");
        let Sending {
            flow,
            dst,
            next,
            offset,
            class,
            start,
        } = *sending;
        let payload = (offset - next).min(self.config.mss.into()) as u32;
        let data = Data {
            src: nic.host(),
            flow: id,
            size: flow.size,
            tag: flow.tag,
            offset: next,
            payload,
            is_retransmission: false,
            start,
        };
        sending.next += u64::from(payload);
        if sending.next == flow.size {
            self.sending.remove(&id);
            nic.sent(flow);
        } else if sending.next < offset {
            self.ready.insert((left - u64::from(payload), id));
        }
        let class = self.class(flow.size, next, class);
        self.data(dst, data, class, nic);
        self.busy = true;
        nic.notify_idle(0);
    }

    fn data<N: Nic<Homa>>(&mut self, dst: Address, data: Data, class: u8, nic: &mut N) {
        let bytes = (data.payload + self.config.header_size).max(self.config.control_size);
        self.packet(dst, bytes, class, Header::Data(data), nic);
    }

    /// each packet takes a path of its own
    fn packet<N: Nic<Homa>>(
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
            ..Packet::new(dst, nic.address(0), bytes, header)
        };
        nic.send(0, packet);
    }

    /// a message may go on to `offset`
    fn allow<N: Nic<Homa>>(&mut self, id: u32, offset: u64, class: u8, nic: &mut N) {
        // GRANTs take paths of their own, and an older one may come later
        if let Some(sending) = self.sending.get_mut(&id)
            && offset > sending.offset
        {
            (sending.offset, sending.class) = (offset, class);
            self.ready.insert((sending.flow.size - sending.next, id));
            self.send(nic);
        }
    }

    /// grants to as many messages as there are scheduled classes. the last of them has the
    /// last class, so that one with fewer bytes left can go ahead of all later
    fn grant<N: Nic<Homa>>(&mut self, nic: &mut N) {
        let most = usize::from(self.config.scheduled_classes);
        let mut active: Vec<(u64, HostId, u32)> = Vec::with_capacity(most);
        for next in &self.waiting {
            if active.iter().all(|(_, src, _)| *src != next.1) {
                active.push(*next);
            }
            if active.len() == most {
                break;
            }
        }
        let first = self.classes() - active.len();
        for (class, (left, src, id)) in (first as u8..).zip(active) {
            let message = self.receiving.get_mut(&(src, id)).expect("it waits");
            // in whole packets: with the bytes of the last unscheduled packet, a short one, one
            // of every RTT would be short
            let mss = u64::from(self.config.mss);
            let arrived = message.pieces.arrived();
            let ahead = (arrived.next_multiple_of(mss)).saturating_add(self.config.rtt_bytes);
            let offset = message.size.min(ahead);
            if offset <= message.offset {
                continue;
            }
            message.offset = offset;
            let to = message.from;
            self.waiting.remove(&(left, src, id));
            if offset < message.size {
                self.waiting.insert((message.size - offset, src, id));
            }
            let grant = Header::Grant {
                flow: id,
                offset,
                class,
            };
            self.packet(to, self.config.control_size, 0, grant, nic);
        }
    }

    fn arrive<N: Nic<Homa>>(&mut self, from: Address, data: Data, nic: &mut N) {
        let key = (data.src, data.flow);
        if !self.receiving.contains_key(&key) {
            if data.is_retransmission || self.repeated.contains(&key) {
                return;
            }
            let offset = data.size.min(self.config.unscheduled_bytes);
            let message = Receiving {
                from,
                size: data.size,
                tag: data.tag,
                pieces: Pieces::default(),
                offset,
                start: data.start,
                heard: nic.now(),
                asked: false,
            };
            self.receiving.insert(key, message);
            if offset < data.size {
                self.waiting
                    .insert((data.size - offset, data.src, data.flow));
            }
            if let Some(resend) = self.config.resend_timeout
                && u64::from(data.payload) < data.size
            {
                nic.timer(resend, key);
            }
        }
        let message = self.receiving.get_mut(&key).expect("it is there");
        message.heard = nic.now();
        let to = data.offset + u64::from(data.payload);
        message.pieces.add(data.offset, to);
        if message.pieces.arrived() == message.size {
            if message.asked {
                self.repeated.insert(key);
            }
            let done = Completion {
                src: data.src,
                flow: data.flow,
                size: message.size,
                fct: nic.now().since(message.start),
            };
            self.receiving.remove(&key);
            nic.record(|| done);
            nic.received(ReceivedFlow::new(data.src, data.flow, data.tag));
        }
        self.grant(nic);
    }
}

impl Transport for Homa {
    type Header = Header;
    /// looks after the message of a sender
    type Timer = (HostId, u32);
    type Record = Completion;

    const HANDLES_INIT: bool = false;

    fn start<N: Nic<Homa>>(&mut self, flow: Flow, nic: &mut N) {
        let dst = resolve(nic, 0, flow.dst);
        let sending = Sending {
            flow,
            dst,
            next: 0,
            offset: flow.size.min(self.config.unscheduled_bytes),
            class: 0,
            start: nic.now(),
        };
        self.sending.insert(flow.id, sending);
        self.ready.insert((flow.size, flow.id));
        self.send(nic);
    }

    fn receive<N: Nic<Homa>>(&mut self, _: u32, packet: Packet<Header>, nic: &mut N) {
        match packet.header {
            Header::Data(data) => self.arrive(packet.src, data, nic),
            Header::Grant {
                flow,
                offset,
                class,
            } => self.allow(flow, offset, class, nic),
            Header::Resend(data, class) => match self.sending.get(&data.flow) {
                // it waits for others with fewer bytes left, or a GRANT was lost
                Some(sending) if data.offset >= sending.next => {
                    self.allow(data.flow, data.offset + u64::from(data.payload), class, nic);
                }
                _ => self.data(packet.src, data, class, nic),
            },
        }
    }

    fn port_idle<N: Nic<Homa>>(&mut self, _: u32, nic: &mut N) {
        self.busy = false;
        self.send(nic);
    }

    fn timer<N: Nic<Homa>>(&mut self, key: (HostId, u32), nic: &mut N) {
        let (Some(message), Some(mut next)) =
            (self.receiving.get_mut(&key), self.config.resend_timeout)
        else {
            return;
        };
        let silent = nic.now() - message.heard;
        if silent < next {
            next = next - silent;
        } else if let Some((offset, end)) = message.pieces.missing(message.offset) {
            message.asked = true;
            let data = Data {
                src: key.0,
                flow: key.1,
                size: message.size,
                tag: message.tag,
                offset,
                payload: (end - offset).min(self.config.mss.into()) as u32,
                is_retransmission: true,
                start: message.start,
            };
            let to = message.from;
            let class = self.unscheduled_class(data.size);
            self.packet(
                to,
                self.config.control_size,
                0,
                Header::Resend(data, class),
                nic,
            );
        }
        nic.timer(next, key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(cutoffs: &[u64], by_bytes_left: bool) -> Config {
        Config {
            mss: 1_000,
            header_size: 60,
            control_size: 64,
            unscheduled_bytes: 5_000,
            rtt_bytes: 5_000,
            cutoffs: Arc::from(cutoffs),
            by_bytes_left,
            scheduled_classes: 5,
            resend_timeout: None,
        }
    }

    #[test]
    fn balanced_classes_get_as_many_bytes() {
        let cutoffs = |by_bytes_left, sizes: &[u64], classes| {
            let mut config = config(&[], by_bytes_left);
            config.balance(sizes, classes);
            config.cutoffs
        };
        // three packets of 400 bytes on the wire, and one of 1,060
        assert_eq!(cutoffs(false, &[340, 340, 340, 1_000], 2)[..], [340]);
        assert_eq!(cutoffs(false, &[340, 340, 340, 1_000], 1)[..], [0; 0]);
        // of a long message five packets count. its 995 GRANTs go in the first class
        assert_eq!(cutoffs(false, &[500, 1_000_000], 2)[..], [0]);
        // by the bytes left, a message of three packets has one in each of three classes
        assert_eq!(cutoffs(true, &[3_000], 3)[..], [1_000, 2_000]);
        assert_eq!(cutoffs(false, &[3_000], 2)[..], [3_000]);
        // and of a long one the last five count too
        assert_eq!(cutoffs(true, &[20_000], 2)[..], [5_000]);
    }

    #[test]
    fn a_class_is_that_of_the_size_or_of_the_bytes_left() {
        let classes = |by_bytes_left, size: u64| -> Vec<u8> {
            let homa = Homa::new(config(&[800, 2_500], by_bytes_left));
            let packets = (0..size).step_by(1_000);
            packets.map(|offset| homa.class(size, offset, 6)).collect()
        };
        assert_eq!(classes(false, 700), [0]);
        assert_eq!(classes(false, 2_700), [2, 2, 2]);
        assert_eq!(classes(true, 2_700), [2, 1, 0]);
        // five packets without a grant, and then grants for class 6
        assert_eq!(classes(false, 9_000), [2, 2, 2, 2, 2, 6, 6, 6, 6]);
        assert_eq!(classes(true, 9_000), [2, 2, 2, 2, 2, 2, 2, 1, 1]);
        assert_eq!(classes(true, 13_000)[5..8], [6, 6, 6]);
    }
}
