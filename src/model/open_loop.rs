//! an open-loop sender: each flow goes out as full packets at link speed, one flow after
//! another. no ACK, no retransmission, no congestion control. for tests of ports and
//! switches, and as the least example of a `Transport`. a flow that loses a packet never
//! completes: `OpenLoop::received` has what came of it.
//! on a host with several ports, the entropy value of a packet picks one that leads to the
//! receiver

use super::app::ReceivedFlow;
use super::directory::HostId;
use super::host::{Flow, Nic, Transport, port_of, ports_to, resolve};
use super::packet::{Address, Ecn, Packet, Trim};
use crate::kernel::{Duration, Time};
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// payload of a full packet
    pub mss: u32,
    /// what a packet has besides
    pub header: u32,
    pub class: u8,
    /// a new entropy value for every packet, else the flow's id for all of them
    pub spray: bool,
}

#[derive(Clone)]
pub struct OpenLoop {
    config: Config,
    waiting: VecDeque<Waiting>,
    sent: u32,
    /// bit `p`: port `p` has packets of ours and calls `port_idle` once they have left.
    /// while a flow waits, the port of its next packet is one of these
    busy: u64,
    /// by sender and `Flow::id`, the place of a flow in `arrived`
    places: BTreeMap<(HostId, u32), u32>,
    /// what has arrived of each flow, and how many packets it has once its last one says so
    arrived: Vec<(Received, Option<u32>)>,
    /// flow and place of the packet before: the next is often of the same
    latest: Option<((HostId, u32), u32)>,
}

/// a flow not yet sent in full
#[derive(Clone, Copy)]
struct Waiting {
    flow: Flow,
    packets: u32,
    /// payload bytes not yet sent
    left: u64,
    began: Time,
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
    /// the last packet of its flow
    last: bool,
    /// of the flow
    packets: u32,
    /// `Transport::start` of its flow
    began: Time,
    /// `Flow::tag`
    tag: u64,
}

/// what has arrived of one flow
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
#[non_exhaustive]
pub struct Received {
    /// payload bytes
    pub bytes: u64,
    /// packets that came whole, and trimmed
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

impl OpenLoop {
    pub fn new(config: Config) -> OpenLoop {
        assert!(config.mss > 0, "a full packet has payload");
        assert!(
            config.mss <= u16::MAX.into(),
            "a packet has 65,535 bytes at most"
        );
        OpenLoop {
            config,
            waiting: VecDeque::new(),
            sent: 0,
            busy: 0,
            places: BTreeMap::new(),
            arrived: Vec::new(),
            latest: None,
        }
    }

    /// of flow `flow` from `src`, complete or not
    pub fn received(&self, src: HostId, flow: u32) -> Received {
        let place = self.places.get(&(src, flow));
        place.map_or_else(Received::default, |place| self.arrived[*place as usize].0)
    }

    #[inline(always)]
    fn place(&mut self, flow: (HostId, u32)) -> usize {
        if let Some((latest, place)) = self.latest
            && latest == flow
        {
            return place as usize;
        }
        let next = self.arrived.len() as u32;
        let place = *self.places.entry(flow).or_insert(next);
        if place == next {
            self.arrived.push(Default::default());
        }
        self.latest = Some((flow, place));
        place as usize
    }

    /// entropy value of the next packet of `flow`, and the port it picks
    fn pick(&self, flow: &Flow, mut ports: u64) -> (u32, u32) {
        let entropy = match self.config.spray {
            true => self.sent,
            false => flow.id,
        };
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

    /// gives each port that is free its next packet
    fn fill<N: Nic<OpenLoop>>(&mut self, nic: &mut N) {
        while let Some(Waiting {
            flow,
            packets,
            began,
            ports,
            first,
            ..
        }) = self.waiting.front().copied()
        {
            let (entropy, port) = self.pick(&flow, ports);
            if self.busy & (1 << port) != 0 {
                return;
            }
            let dst = match port {
                0 => first,
                port => resolve(nic, port, flow.dst),
            };
            let Config {
                mss, header, class, ..
            } = self.config;
            let left = &mut self.waiting[0].left;
            let payload = (*left).min(u64::from(mss)) as u32;
            *left -= u64::from(payload);
            let last = *left == 0;
            let segment = Header {
                src: nic.host(),
                flow: flow.id,
                payload: payload as u16,
                last,
                packets,
                began,
                tag: flow.tag,
            };
            let packet = Packet {
                entropy,
                class: flow.class.unwrap_or(class),
                ecn: Ecn::Ect,
                trim: Trim::Trimmable,
                ..Packet::new(dst, nic.address(port), header + payload, segment)
            };
            if last {
                self.waiting.pop_front();
            }
            self.sent = self.sent.wrapping_add(1);
            nic.send(port, packet);
            if last {
                nic.sent(flow);
            }
            if self.waiting.is_empty() {
                return;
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

    const FLOW_CLASSES: bool = true;
    const FLOW_PORTS: bool = true;
    const USES_ALL_PORTS: bool = true;

    fn start<N: Nic<OpenLoop>>(&mut self, flow: Flow, nic: &mut N) {
        assert!(nic.ports() <= 64, "at most 64 ports");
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
        self.waiting.push_back(Waiting {
            flow,
            packets: flow.packets(self.config.mss),
            left: flow.size,
            began: nic.now(),
            ports,
            first,
        });
        if self.waiting.len() > 1 {
            return;
        }
        // the last packet of an earlier flow may be queued there still, and `busy` unset
        let (_, port) = self.pick(&flow, ports);
        match nic.queue_length(port) {
            0 => self.fill(nic),
            _ => self.wait_for(port, nic),
        }
    }

    fn receive<N: Nic<OpenLoop>>(&mut self, _: u32, packet: Packet<Header>, nic: &mut N) {
        let Header {
            src,
            flow,
            payload,
            last,
            packets,
            began,
            tag,
        } = packet.header;
        let place = self.place((src, flow));
        let (arrived, total) = &mut self.arrived[place];
        arrived.latest = nic.now();
        if last {
            *total = Some(packets);
        }
        if packet.trim.is_trimmed() {
            arrived.trimmed += 1;
            return;
        }
        arrived.bytes += u64::from(payload);
        arrived.packets += 1;
        if total.is_some_and(|total| arrived.packets == u64::from(total)) {
            let fct = nic.now() - began;
            let size = arrived.bytes;
            nic.record(|| Completion {
                flow,
                src,
                size,
                fct,
            });
            nic.received(ReceivedFlow::new(src, flow, tag));
        }
    }

    fn timer<N: Nic<OpenLoop>>(&mut self, _: (), _: &mut N) {}

    fn port_idle<N: Nic<OpenLoop>>(&mut self, port: u32, nic: &mut N) {
        self.busy &= !(1 << port);
        self.fill(nic);
    }
}
