//! an open-loop sender: each flow goes out as full packets at link speed, one flow after
//! another. no ACK, no retransmission, no congestion control. for tests of ports and
//! switches, for networks that lose nothing, and as the least example of a `Transport`. a flow is
//! complete once each of its packets has arrived, and one that loses a packet never is:
//! `OpenLoop::received` has what came of it.
//! on a host with several ports, the entropy value of a packet picks one that leads to the
//! receiver

use super::app::ReceivedFlow;
use super::checks::{check_class, check_sizes};
use super::directory::HostId;
use super::host::{Flow, Nic, Transport, port_of, ports_to, resolve};
use super::packet::{Address, Ecn, Packet, Trim};
use super::psn::PsnSet;
use crate::kernel::{Duration, Time};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// payload of a full packet
    pub mss: u32,
    /// what a packet has besides
    pub header_size: u32,
    pub class: u8,
    /// a new entropy value for every packet, else the flow's id for all of them
    pub spray: bool,
}

#[derive(Clone)]
pub struct OpenLoop {
    config: Config,
    /// the flow that is being sent, and those after it
    current: Option<Waiting>,
    waiting: VecDeque<Waiting>,
    sent: u32,
    /// bit `p`: port `p` has packets of ours and calls `port_idle` once they have left.
    /// while a flow waits, the port of its next packet is one of these
    busy: u64,
    /// by sender and `Flow::id`, the place in `arrived` of a flow that is not complete
    places: BTreeMap<(HostId, u32), u32>,
    /// what has arrived of each
    arrived: Vec<Arrived>,
    /// places there that no flow has
    free: Vec<u32>,
    /// flow and place of the packet before: the next is often of the same
    latest: (u64, u32),
    /// flows of which copies can come
    complete: BTreeSet<(HostId, u32)>,
    completed: u64,
}

/// a flow not yet sent in full
#[derive(Clone, Copy)]
struct Waiting {
    flow: Flow,
    /// packets sent
    sent: u32,
    /// payload bytes not yet sent
    left: u64,
    start: Time,
    /// that lead to its receiver, by bit
    ports: u64,
    /// where its receiver attaches for port 0, if that is one of them: read once, since most hosts
    /// have one port
    first: Address,
}

/// header of a packet. `flow` is `Flow::id`
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Header {
    src: HostId,
    flow: u32,
    /// a packet has 65,535 bytes at most
    payload: u16,
    is_last: bool,
    /// of the packets of the flow, from 0
    number: u32,
    /// `Transport::start` of its flow
    start: Time,
    /// `Flow::tag`
    tag: u64,
}

#[derive(Clone, Default)]
struct Arrived {
    /// `Received::packets` is that of `packets`
    received: Received,
    packets: PsnSet,
    /// how many the flow has. 0: the last has not come
    all: u64,
}

/// what has arrived of one flow
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
#[non_exhaustive]
pub struct Received {
    /// payload bytes, copies not counted
    pub bytes: u64,
    /// packets that came whole, copies not counted, and trimmed
    pub packets: u64,
    pub trimmed: u64,
    /// when the latest of them came
    pub latest: Time,
}

/// written by a receiver when every packet of a flow has arrived whole
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Completion {
    pub flow: u32,
    pub src: HostId,
    pub size: u64,
    /// flow completion time: from `Transport::start` at the sender to the last arrival
    pub fct: Duration,
}

/// a flow in one number. no host has the number of `NO_FLOW`
#[inline(always)]
fn key((src, flow): (HostId, u32)) -> u64 {
    u64::from(src.0) << 32 | u64::from(flow)
}

const NO_FLOW: u64 = u64::MAX;

impl OpenLoop {
    #[track_caller]
    pub fn new(config: Config) -> OpenLoop {
        check_sizes(config.mss, config.header_size);
        check_class("class", config.class);
        OpenLoop {
            config,
            current: None,
            waiting: VecDeque::new(),
            sent: 0,
            busy: 0,
            places: BTreeMap::new(),
            arrived: Vec::new(),
            free: Vec::new(),
            latest: (NO_FLOW, 0),
            complete: BTreeSet::new(),
            completed: 0,
        }
    }

    /// what has arrived of flow `flow` from `src`. none once it is complete, or if nothing has
    pub fn received(&self, src: HostId, flow: u32) -> Option<Received> {
        let place = self.places.get(&(src, flow))?;
        let arrived = &self.arrived[*place as usize];
        Some(Received {
            packets: arrived.packets.len(),
            ..arrived.received
        })
    }

    /// flows to this host that are complete
    pub fn completed(&self) -> u64 {
        self.completed
    }

    #[inline(always)]
    fn place(&mut self, flow: (HostId, u32)) -> usize {
        if self.latest.0 == key(flow) {
            return self.latest.1 as usize;
        }
        let place = *self.places.entry(flow).or_insert_with(|| {
            self.free.pop().unwrap_or_else(|| {
                self.arrived.push(Arrived::default());
                self.arrived.len() as u32 - 1
            })
        });
        self.latest = (key(flow), place);
        place as usize
    }

    fn forget(&mut self, flow: (HostId, u32)) {
        if let Some(place) = self.places.remove(&flow) {
            self.arrived[place as usize] = Arrived::default();
            self.free.push(place);
            self.latest = (NO_FLOW, 0);
        }
    }

    /// entropy value of the next packet of a flow, and the port it picks of `ports`
    #[inline(always)]
    fn pick(entropy: u32, mut ports: u64) -> (u32, u32) {
        // spares two divisions a packet
        if ports == 1 {
            return (entropy, 0);
        }
        let count = ports.count_ones();
        for _ in 0..entropy % count {
            ports &= ports - 1;
        }
        (entropy / count, ports.trailing_zeros())
    }

    fn entropy(&self, flow: &Flow) -> u32 {
        if self.config.spray {
            self.sent
        } else {
            flow.id
        }
    }

    /// gives each port that is free its next packet
    fn fill<N: Nic<OpenLoop>>(&mut self, nic: &mut N) {
        let Config {
            mss,
            header_size,
            class,
            spray,
        } = self.config;
        while let Some(Waiting {
            flow,
            sent,
            left,
            start,
            ports,
            first,
        }) = &mut self.current
        {
            let (entropy, port) = Self::pick(if spray { self.sent } else { flow.id }, *ports);
            if self.busy & (1 << port) != 0 {
                return;
            }
            let dst = match port {
                0 => *first,
                port => resolve(nic, port, flow.dst),
            };
            let payload = (*left).min(u64::from(mss)) as u32;
            *left -= u64::from(payload);
            let number = *sent;
            *sent += 1;
            let segment = Header {
                src: nic.host(),
                flow: flow.id,
                payload: payload as u16,
                is_last: *left == 0,
                number,
                start: *start,
                tag: flow.tag,
            };
            let packet = Packet {
                entropy,
                class: flow.class.unwrap_or(class),
                ecn: Ecn::Ect,
                trim: Trim::Trimmable,
                ttl: 127,
                ..Packet::new(dst, nic.address(port), header_size + payload, segment)
            };
            let is_last = *left == 0;
            self.sent = self.sent.wrapping_add(1);
            nic.send(port, packet);
            if is_last {
                nic.sent(*flow);
                self.current = self.waiting.pop_front();
                if self.current.is_none() {
                    return;
                }
            }
            self.wait_for(port, nic);
        }
    }

    fn wait_for<N: Nic<OpenLoop>>(&mut self, port: u32, nic: &mut N) {
        self.busy |= 1 << port;
        nic.notify_idle(port);
    }
}

impl Transport for OpenLoop {
    type Header = Header;
    type Timer = ();
    type Record = Completion;

    const USES_FLOW_CLASS: bool = true;
    const USES_FLOW_PORT: bool = true;
    const USES_ALL_PORTS: bool = true;
    const HANDLES_INIT: bool = false;

    fn start<N: Nic<OpenLoop>>(&mut self, flow: Flow, nic: &mut N) {
        assert!(nic.ports() <= 64, "at most 64 ports");
        flow.packets(self.config.mss);
        let ports: u64 = match (nic.ports(), flow.port) {
            (1, _) => 1,
            (_, Some(_)) => 1 << port_of(&flow, nic),
            _ => (ports_to(nic, flow.dst).iter()).fold(0, |bits, port| bits | 1 << port),
        };
        let first = match ports.trailing_zeros() {
            // no port leads there, which `resolve` says
            0 | u64::BITS => resolve(nic, 0, flow.dst),
            _ => Address::LINK,
        };
        let waiting = Waiting {
            flow,
            sent: 0,
            left: flow.size,
            start: nic.now(),
            ports,
            first,
        };
        if self.current.is_some() {
            return self.waiting.push_back(waiting);
        }
        self.current = Some(waiting);
        // the last packet of an earlier flow may be queued there still, and `busy` unset
        let (_, port) = Self::pick(self.entropy(&flow), ports);
        match nic.queue_length(port) {
            0 => self.fill(nic),
            _ => self.wait_for(port, nic),
        }
    }

    #[inline(always)]
    fn receive<N: Nic<OpenLoop>>(&mut self, _: u32, packet: Packet<Header>, nic: &mut N) {
        let Header {
            src,
            flow,
            payload,
            is_last,
            number,
            start,
            tag,
        } = packet.header;
        if N::HAS_DUPLICATES && self.complete.contains(&(src, flow)) {
            return;
        }
        let is_whole = !packet.trim.is_trimmed();
        let mut size = u64::from(payload);
        // a flow of one packet is not worth a place
        if is_whole && is_last && number == 0 {
            if !self.places.is_empty() {
                self.forget((src, flow));
            }
        } else {
            let place = self.place((src, flow));
            let Arrived {
                received,
                packets,
                all,
            } = &mut self.arrived[place];
            received.latest = nic.now();
            if !is_whole {
                received.trimmed += 1;
                return;
            }
            if !packets.insert(number) {
                return;
            }
            received.bytes += size;
            if is_last {
                *all = u64::from(number) + 1;
            }
            if *all == 0 || packets.next() < *all {
                return;
            }
            size = received.bytes;
            self.forget((src, flow));
        }
        if N::HAS_DUPLICATES {
            self.complete.insert((src, flow));
        }
        self.completed += 1;
        let fct = nic.now().since(start);
        nic.record(|| Completion {
            flow,
            src,
            size,
            fct,
        });
        nic.received(ReceivedFlow::new(src, flow, tag));
    }

    fn timer<N: Nic<OpenLoop>>(&mut self, _: (), _: &mut N) {}

    fn port_idle<N: Nic<OpenLoop>>(&mut self, port: u32, nic: &mut N) {
        self.busy &= !(1 << port);
        self.fill(nic);
    }
}
