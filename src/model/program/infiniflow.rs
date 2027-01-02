//! InfiniFlow (Tian et al., SIGCOMM 2026): credits for a buffer that all virtual channels of a port
//! share. the port at the head of a link hands them to the channels that have packets, in turn, so
//! that a channel without any takes no buffer (UABD). it limits what a channel has in flight and
//! queued at the far end: a queue that grows there lowers the limit, and a short one raises it
//! (BUCP).
//! hosts take no part: the NIC of a host is a switch with two ports that runs the program too. it
//! holds what the host has to send, a queue for each flow, takes what comes at once, and never
//! lacks credits to give.
//! simplified: the credits of a packet that a link loses do not come back

use super::{Asic, Descriptor, Events, Program};
use crate::model::checks::{check_class, check_control, check_order, check_range};
use crate::model::directory::Source;
use crate::model::host::{MessageHandler, Transport};
use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::ops::Bound::{Excluded, Unbounded};

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// virtual channels of a port. a packet is in that of its entropy value modulo this
    pub channels: u32,
    /// bytes for what comes in at a port, up to 2^30, and the highest limit of a channel
    pub buffer_size: u32,
    /// in bytes. with more than `qmax` queued at the far end the limit of a channel falls, and with
    /// `qmin` or less it rises
    pub qmin: u32,
    pub qmax: u32,
    /// packets of this class, such as ACKs, have a channel of their own, which goes first
    pub priority_class: u8,
    /// bytes of a credit update, which goes in class 0
    pub update_size: u32,
}

/// none: that which goes first
type Channel = Option<u32>;

/// a packet has left. counts are of bytes since the start, and wrap
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Update {
    channel: Channel,
    /// that may come in at the port
    limit: u32,
    /// of the channel: have left, and are queued
    left: u32,
    queued: u32,
    /// a packet has come in that was sent after the limit of the channel moved
    unlock: bool,
}

/// hosts get none
impl<T: Transport> MessageHandler<Update> for T {}

/// packets, each with the port it came in at. none: from the host of this NIC
type Queue = VecDeque<(Option<u32>, Descriptor<bool>)>;

/// a queue: its channel, and at a NIC the entropy value of its flow
type Place = (Channel, u32);

#[derive(Clone)]
pub struct InfiniFlow {
    config: Config,
    /// empty until the first packet
    ports: Vec<Port>,
}

#[derive(Clone)]
struct Port {
    /// what it has sent, and may
    sent: u32,
    limit: u32,
    sending: BTreeMap<Channel, Sending>,
    /// none is empty
    queues: BTreeMap<Place, Queue>,
    /// that which sent last
    turn: Place,
    /// `port_idle` is to come
    busy: bool,
    /// what has come in, and what of it is still here
    received: u32,
    queued: u32,
    receiving: BTreeMap<Channel, Receiving>,
}

#[derive(Clone, Copy)]
struct Sending {
    /// and what of it has left the far end
    sent: u32,
    left: u32,
    /// on the difference
    limit: u32,
    /// the limit has moved, and the far end has no packet yet that was sent after
    locked: bool,
    /// the next packet tells it
    tell: bool,
}

#[derive(Clone, Copy, Default)]
struct Receiving {
    queued: u32,
    left: u32,
    unlock: bool,
}

impl InfiniFlow {
    #[track_caller]
    pub fn new(config: Config) -> InfiniFlow {
        check_range("channels", config.channels, 1..);
        // counts wrap, and two are compared by a difference below 2^31
        check_range("buffer_size", config.buffer_size, 1..=1 << 30);
        check_range("qmax", config.qmax, ..=1 << 30);
        check_order(("qmin", config.qmin), ("qmax", config.qmax));
        check_class("priority_class", config.priority_class);
        check_control("update_size", config.update_size);
        InfiniFlow {
            config,
            ports: Vec::new(),
        }
    }

    /// bytes that have come in at `port` and wait here
    pub fn queued(&self, port: u32) -> u32 {
        self.ports.get(port as usize).map_or(0, |port| port.queued)
    }

    /// most bytes that `channel` may have in flight from `port` and queued at the far end, and what
    /// it has
    pub fn in_flight(&self, port: u32, channel: u32) -> (u32, u32) {
        let port = self.ports.get(port as usize);
        let sending = port.and_then(|port| port.sending.get(&Some(channel)));
        sending.map_or((self.config.buffer_size, 0), |sending| {
            (sending.limit, sending.sent.wrapping_sub(sending.left))
        })
    }

    /// bytes that may leave at `port` before the next credit update
    pub fn credits(&self, port: u32) -> u32 {
        let port = self.ports.get(port as usize);
        port.map_or(self.config.buffer_size, |port| {
            port.limit.wrapping_sub(port.sent)
        })
    }
}

impl Port {
    fn new(buffer: u32) -> Port {
        Port {
            sent: 0,
            limit: buffer,
            sending: BTreeMap::new(),
            queues: BTreeMap::new(),
            turn: (None, 0),
            busy: false,
            received: 0,
            queued: 0,
            receiving: BTreeMap::new(),
        }
    }

    fn may_send(&self, channel: Channel, bytes: u32) -> bool {
        let sending = &self.sending[&channel];
        let there = sending.sent.wrapping_sub(sending.left);
        // in the authors' code data stays below its limit, and ACKs may reach theirs. a limit is
        // for more than 1 packet at least, as in the paper: with less a channel stops for good
        let within = there == 0 || there + bytes < sending.limit + u32::from(channel.is_none());
        within && self.limit.wrapping_sub(self.sent) >= bytes
    }

    /// that which goes first, or the next in turn
    fn next(&self) -> Option<Place> {
        let first = self.queues.range(..(Some(0), 0));
        let after = self.queues.range((Excluded(self.turn), Unbounded));
        let mut turns = first.chain(after).chain(&self.queues);
        let next = turns.find(|((channel, _), packets)| {
            let (_, packet) = packets.front().expect("no queue is empty");
            self.may_send(*channel, packet.bytes())
        });
        next.map(|(place, _)| *place)
    }

    /// the next packet of a queue, for the wire
    fn take(&mut self, place: Place) -> (Option<u32>, Descriptor<bool>) {
        let packets = self.queues.get_mut(&place).expect("picked");
        let (from, mut packet) = packets.pop_front().expect("no queue is empty");
        if packets.is_empty() {
            self.queues.remove(&place);
        }
        let (channel, _) = place;
        let sending = self.sending.get_mut(&channel).expect("it has packets");
        sending.sent = sending.sent.wrapping_add(packet.bytes());
        self.sent = self.sent.wrapping_add(packet.bytes());
        if channel.is_some() {
            self.turn = place;
        }
        packet.shim = std::mem::take(&mut sending.tell);
        (from, packet)
    }
}

impl InfiniFlow {
    /// gives `port` a packet, if its wire is free
    fn serve<H, X: Asic<H, Self>>(&mut self, port: u32, asic: &mut X) {
        let at = &mut self.ports[port as usize];
        if at.busy {
            return;
        }
        if !asic.port(port).is_idle() {
            at.busy = true;
            return asic.notify_idle(port);
        }
        let Some(place) = at.next() else {
            return;
        };
        at.busy = true;
        let (from, packet) = at.take(place);
        let (channel, bytes) = (place.0, packet.bytes());
        asic.send(port, packet);
        asic.notify_idle(port);
        if let Some(from) = from {
            self.release((from, channel, bytes), self.config.buffer_size, asic);
        }
    }

    /// `bytes` that came in at port `from` have left, which has room for `buffer`
    fn release<H, X: Asic<H, Self>>(
        &mut self,
        (from, channel, bytes): (u32, Channel, u32),
        buffer: u32,
        asic: &mut X,
    ) {
        let port = &mut self.ports[from as usize];
        port.queued -= bytes;
        let receiving = port.receiving.get_mut(&channel).expect("it came in");
        receiving.queued -= bytes;
        receiving.left = receiving.left.wrapping_add(bytes);
        let update = Update {
            channel,
            limit: port.received.wrapping_add(buffer - port.queued),
            left: receiving.left,
            queued: receiving.queued,
            unlock: std::mem::take(&mut receiving.unlock),
        };
        asic.send_message(from, 0, self.config.update_size, update);
    }
}

impl<H> Program<H> for InfiniFlow {
    /// the packet is the first since the limit of its channel moved
    type Shim = bool;
    type Message = Update;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress().port_idle();
    const SELECTS_NEXT_HOPS: bool = false;
    const DUPLICATES_PACKETS: bool = false;

    fn ingress<X: Asic<H, Self>>(&mut self, from: u32, mut packet: Descriptor<bool>, asic: &mut X) {
        let Config {
            channels,
            buffer_size: buffer,
            priority_class,
            ..
        } = self.config;
        if self.ports.is_empty() {
            self.ports = vec![Port::new(buffer); asic.ports() as usize];
        }
        let channel = (packet.class() != priority_class).then_some(packet.entropy() % channels);
        let bytes = packet.bytes();
        let from = (packet.src().switch() != asic.switch()).then_some(from);
        if let Some(from) = from {
            let port = &mut self.ports[from as usize];
            port.received = port.received.wrapping_add(bytes);
            port.queued += bytes;
            assert!(
                port.queued <= buffer,
                "more has come in than there were credits for"
            );
            let receiving = port.receiving.entry(channel).or_default();
            receiving.queued += bytes;
            receiving.unlock |= packet.shim;
        }
        if packet.dst().switch() == asic.switch() {
            asic.forward(packet);
            if let Some(from) = from {
                self.release((from, channel, bytes), u32::MAX / 2, asic);
            }
            return;
        }
        let Some(port) = asic.route(&mut packet) else {
            return asic.unroutable(packet);
        };
        let at = &mut self.ports[port as usize];
        at.sending.entry(channel).or_insert(Sending {
            sent: 0,
            left: 0,
            limit: buffer,
            locked: false,
            tell: false,
        });
        let flow = if from.is_none() { packet.entropy() } else { 0 };
        let packets = at.queues.entry((channel, flow)).or_default();
        packets.push_back((from, packet));
        self.serve(port, asic);
    }

    fn message<X: Asic<H, Self>>(&mut self, from: Source, update: Update, asic: &mut X) {
        let Config {
            buffer_size: buffer,
            qmin,
            qmax,
            ..
        } = self.config;
        let port = &mut self.ports[from.port as usize];
        port.limit = update.limit;
        let sending = port.sending.get_mut(&update.channel).expect("it has sent");
        sending.left = update.left;
        sending.locked &= !update.unlock;
        let there = sending.sent.wrapping_sub(sending.left);
        let limit = if update.queued > qmax {
            Some((there + qmin).saturating_sub(update.queued))
        } else if update.queued <= qmin && sending.limit < buffer {
            Some((sending.limit + qmin - update.queued).min(buffer))
        } else {
            None
        };
        if let Some(limit) = limit.filter(|_| !sending.locked) {
            (sending.limit, sending.locked, sending.tell) = (limit, true, true);
        }
        self.serve(from.port, asic);
    }

    fn port_idle<X: Asic<H, Self>>(&mut self, port: u32, asic: &mut X) {
        self.ports[port as usize].busy = false;
        self.serve(port, asic);
    }
}
