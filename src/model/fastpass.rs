//! Fastpass (Perry et al., SIGCOMM 2014), as the authors of pHost simulate it. a host of its
//! own, the arbiter, decides when each packet is sent. a sender asks it for as many timeslots
//! as a flow has packets. once an epoch the arbiter matches senders with receivers in each of
//! the timeslots to come, the flow with the fewest packets left first, and tells each sender
//! what to send when. a receiver ACKs every packet, and a sender asks again for the packets
//! without an ACK.
//! simplified: the arbiter takes no time, and it does not choose paths, so switches spray
//! packets. a request or an allocation that is lost is not sent again

use super::app::ReceivedFlow;
use super::checks::{check_class, check_control, check_range, check_sizes, check_wait};
use super::directory::HostId;
use super::host::{Flow, Nic, Transport, resolve};
use super::packet::{Address, Packet};
use super::psn::PsnSet;
use crate::kernel::{Duration, Time};
use std::collections::{BTreeMap, BTreeSet};

/// timeslots that one allocation can have
pub const TIMESLOTS: usize = 8;

/// by timeslot, the flow to send a packet of
type Allocation = [Option<u32>; TIMESLOTS];

/// `presets` has that of the pHost authors
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// payload bytes of a full packet
    pub mss: u32,
    /// header bytes of a data packet, and all of an ACK, a request and an allocation
    pub header_size: u32,
    /// for a full packet
    pub timeslot: Duration,
    /// an epoch: as many timeslots are allocated at a time, `TIMESLOTS` at most
    pub batch: u32,
    /// traffic class of data. control goes in class 0
    pub class: u8,
}

/// header of a Fastpass packet. `flow` is `Flow::id`
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Header {
    /// to the arbiter: the flow needs so many timeslots, 0 once it has ended
    Request {
        src: HostId,
        dst: HostId,
        flow: u32,
        timeslots: u32,
    },
    /// from the arbiter: the flow to send a packet of, in each timeslot from now on
    Allocation([Option<u32>; TIMESLOTS]),
    Data {
        src: HostId,
        flow: u32,
        /// packets of the flow, and `Flow::tag`
        packets: u32,
        tag: u64,
        packet: u32,
    },
    Ack {
        flow: u32,
        packet: u32,
    },
}

/// written by the sender of a flow when the last ACK comes
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Completion {
    pub flow: u32,
    pub dst: HostId,
    pub size: u64,
    /// flow completion time: from `Transport::start` to the last ACK
    pub fct: Duration,
}

/// Fastpass at one host
#[derive(Clone)]
pub struct Fastpass {
    config: Config,
    role: Role,
    /// packets sent
    sent: u32,
}

#[derive(Clone)]
enum Role {
    Endpoint {
        arbiter: HostId,
        /// by `Flow::id`
        sending: BTreeMap<u32, Sending>,
        /// by sender and `Flow::id`
        receiving: BTreeMap<(HostId, u32), Receiving>,
    },
    Arbiter(Arbiter),
}

#[derive(Clone)]
struct Sending {
    flow: Flow,
    dst: Address,
    packets: u32,
    start: Time,
    acked: PsnSet,
    /// packets with an ACK
    count: u32,
    /// packets to send before it asks again
    left: u32,
    /// after the packet sent last
    next: u32,
}

#[derive(Clone, Default)]
struct Receiving {
    arrived: PsnSet,
    count: u32,
}

#[derive(Clone, Default)]
struct Arbiter {
    /// by sender and `Flow::id`: the receiver, and timeslots it needs
    flows: BTreeMap<(HostId, u32), (HostId, u32)>,
    /// those that need any: how many, sender, `Flow::id`
    waiting: BTreeSet<(u32, HostId, u32)>,
    /// an epoch is to begin: `Timer::Epoch` is pending
    waits: bool,
}

impl Arbiter {
    fn request(&mut self, src: HostId, dst: HostId, flow: u32, timeslots: u32) {
        if let Some((_, before)) = self.flows.insert((src, flow), (dst, timeslots)) {
            self.waiting.remove(&(before, src, flow));
        }
        if timeslots > 0 {
            self.waiting.insert((timeslots, src, flow));
        } else {
            self.flows.remove(&(src, flow));
        }
    }

    /// what each sender sends in the next `batch` timeslots
    fn allocate(&mut self, batch: u32) -> BTreeMap<HostId, Allocation> {
        let mut allocations: BTreeMap<HostId, Allocation> = BTreeMap::new();
        for timeslot in 0..batch as usize {
            let (mut senders, mut receivers) = (BTreeSet::new(), BTreeSet::new());
            let mut matched = Vec::new();
            for (left, src, flow) in &self.waiting {
                let (dst, _) = self.flows[&(*src, *flow)];
                if !senders.contains(src) && receivers.insert(dst) {
                    senders.insert(*src);
                    matched.push((*left, *src, *flow));
                }
            }
            for (left, src, flow) in matched {
                allocations.entry(src).or_default()[timeslot] = Some(flow);
                self.waiting.remove(&(left, src, flow));
                self.flows.get_mut(&(src, flow)).expect("it waits").1 = left - 1;
                if left > 1 {
                    self.waiting.insert((left - 1, src, flow));
                }
            }
        }
        allocations
    }
}

impl Fastpass {
    /// at a host that sends and receives
    #[track_caller]
    pub fn endpoint(config: Config, arbiter: HostId) -> Fastpass {
        let role = Role::Endpoint {
            arbiter,
            sending: BTreeMap::new(),
            receiving: BTreeMap::new(),
        };
        Fastpass::new(config, role)
    }

    /// at the host that is the arbiter, which has no flows of its own
    #[track_caller]
    pub fn arbiter(config: Config) -> Fastpass {
        Fastpass::new(config, Role::Arbiter(Arbiter::default()))
    }

    #[track_caller]
    fn new(config: Config, role: Role) -> Fastpass {
        check_sizes(config.mss, config.header_size);
        check_control("header_size", config.header_size);
        check_wait("timeslot", config.timeslot);
        check_range("batch", config.batch, 1..=TIMESLOTS as u32);
        check_class("class", config.class);
        Fastpass {
            config,
            role,
            sent: 0,
        }
    }

    fn epoch(&self) -> Duration {
        self.config.timeslot * u64::from(self.config.batch)
    }

    /// each packet takes a path of its own
    fn packet<N: Nic<Fastpass>>(
        &mut self,
        dst: Address,
        payload: u32,
        header: Header,
        nic: &mut N,
    ) {
        self.sent = self.sent.wrapping_add(1);
        let packet = Packet {
            entropy: self.sent,
            class: if payload > 0 { self.config.class } else { 0 },
            ..Packet::new(
                dst,
                nic.address(0),
                payload + self.config.header_size,
                header,
            )
        };
        nic.send(0, packet);
    }

    fn request<N: Nic<Fastpass>>(&mut self, flow: Flow, timeslots: u32, nic: &mut N) {
        let Role::Endpoint { arbiter, .. } = self.role else {
            unreachable!("the arbiter has no flows");
        };
        let request = Header::Request {
            src: nic.host(),
            dst: flow.dst,
            flow: flow.id,
            timeslots,
        };
        let to = resolve(nic, 0, arbiter);
        self.packet(to, 0, request, nic);
    }

    /// a timeslot for a packet of a flow has come
    fn data<N: Nic<Fastpass>>(&mut self, id: u32, nic: &mut N) {
        let (mss, epoch) = (self.config.mss, self.epoch());
        let Role::Endpoint { sending, .. } = &mut self.role else {
            unreachable!("the arbiter has no flows");
        };
        let Some(state) = sending.get_mut(&id) else {
            return;
        };
        let packet = state.acked.missing(state.next, state.packets);
        state.next = packet + 1;
        state.left = state.left.saturating_sub(1);
        if state.left == 0 {
            nic.timer(epoch, Timer::Acks(id));
        }
        let sent = u64::from(packet) * u64::from(mss);
        let payload = (state.flow.size - sent).min(mss.into()) as u32;
        let data = Header::Data {
            src: nic.host(),
            flow: id,
            packets: state.packets,
            tag: state.flow.tag,
            packet,
        };
        let dst = state.dst;
        self.packet(dst, payload, data, nic);
    }
}

/// what a timer of a host is for
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Timer {
    /// the timeslot of a packet of this flow has come
    Timeslot(u32),
    /// all packets of this flow have been sent, and the ACKs should be here
    Acks(u32),
    /// at the arbiter: a new epoch begins
    Epoch,
}

impl Transport for Fastpass {
    type Header = Header;
    type Timer = Timer;
    type Record = Completion;

    const HANDLES_INIT: bool = false;

    fn start<N: Nic<Fastpass>>(&mut self, flow: Flow, nic: &mut N) {
        let packets = flow.packets(self.config.mss);
        let Role::Endpoint { sending, .. } = &mut self.role else {
            panic!("a flow from the arbiter");
        };
        let state = Sending {
            flow,
            dst: resolve(nic, 0, flow.dst),
            packets,
            start: nic.now(),
            acked: PsnSet::default(),
            count: 0,
            left: packets,
            next: 0,
        };
        sending.insert(flow.id, state);
        self.request(flow, packets, nic);
    }

    fn receive<N: Nic<Fastpass>>(&mut self, _: u32, packet: Packet<Header>, nic: &mut N) {
        let (config, epoch) = (self.config, self.epoch());
        match (packet.header, &mut self.role) {
            (
                Header::Request {
                    src,
                    dst,
                    flow,
                    timeslots,
                },
                Role::Arbiter(arbiter),
            ) => {
                arbiter.request(src, dst, flow, timeslots);
                if !arbiter.waits && !arbiter.waiting.is_empty() {
                    arbiter.waits = true;
                    // epochs run from time zero on
                    let since = (nic.now() - Time::ZERO).as_ps() % epoch.as_ps();
                    nic.timer(epoch - Duration::from_ps(since), Timer::Epoch);
                }
            }
            (Header::Allocation(flows), Role::Endpoint { .. }) => {
                for (timeslot, flow) in (0..).zip(flows) {
                    match flow {
                        Some(flow) if timeslot == 0 => self.data(flow, nic),
                        Some(flow) => {
                            nic.timer(config.timeslot * timeslot, Timer::Timeslot(flow));
                        }
                        None => {}
                    }
                }
            }
            (
                Header::Data {
                    src,
                    flow,
                    packets,
                    tag,
                    packet: number,
                },
                Role::Endpoint { receiving, .. },
            ) => {
                let state = receiving.entry((src, flow)).or_default();
                if state.arrived.insert(number) {
                    state.count += 1;
                    if state.count == packets {
                        nic.received(ReceivedFlow::new(src, flow, tag));
                    }
                }
                let ack = Header::Ack {
                    flow,
                    packet: number,
                };
                self.packet(packet.src, 0, ack, nic);
            }
            (
                Header::Ack {
                    flow,
                    packet: number,
                },
                Role::Endpoint { sending, .. },
            ) => {
                let Some(state) = sending.get_mut(&flow) else {
                    return;
                };
                state.count += u32::from(state.acked.insert(number));
                if state.count < state.packets {
                    return;
                }
                let state = sending.remove(&flow).expect("it is there");
                self.request(state.flow, 0, nic);
                let done = Completion {
                    flow,
                    dst: state.flow.dst,
                    size: state.flow.size,
                    fct: nic.now() - state.start,
                };
                nic.record(|| done);
                nic.sent(state.flow);
            }
            (header, _) => unreachable!("{header:?} at the wrong kind of host"),
        }
    }

    fn timer<N: Nic<Fastpass>>(&mut self, timer: Timer, nic: &mut N) {
        let epoch = self.epoch();
        match (timer, &mut self.role) {
            (Timer::Timeslot(id), Role::Endpoint { .. }) => self.data(id, nic),
            (Timer::Acks(id), Role::Endpoint { sending, .. }) => {
                if let Some(state) = sending.get_mut(&id) {
                    state.left = state.packets - state.count;
                    let (flow, left) = (state.flow, state.left);
                    self.request(flow, left, nic);
                }
            }
            (Timer::Epoch, Role::Arbiter(arbiter)) => {
                let allocations = arbiter.allocate(self.config.batch);
                arbiter.waits = !allocations.is_empty();
                if arbiter.waits {
                    nic.timer(epoch, Timer::Epoch);
                }
                for (host, allocation) in allocations {
                    let to = resolve(nic, 0, host);
                    self.packet(to, 0, Header::Allocation(allocation), nic);
                }
            }
            (timer, _) => unreachable!("{timer:?} at the wrong kind of host"),
        }
    }
}
