//! NDP (Handley et al., SIGCOMM 2017), as htsim models it under its strategy `perm`. a
//! sender sends an initial window and then one packet per PULL. a receiver ACKs every
//! packet, NACKs one that arrives trimmed, and paces its PULLs at link speed, one flow at
//! a time in turn. each packet takes the next path of a permutation.
//! as there: no RTO, so a packet whose trimmed header is lost too is lost for good

use super::app::ReceivedFlow;
use super::checks::{check_class, check_control, check_range, check_sizes, check_span};
use super::directory::HostId;
use super::host::{Flow, Nic, Transport, resolve};
use super::packet::{Address, Packet, Trim};
use super::random::Random;
use crate::kernel::{Duration, Time};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Bound;

/// `presets` has htsim's and the paper's
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// payload bytes of a full packet
    pub mss: u32,
    /// header bytes of a packet, and all of an ACK, a NACK or a PULL
    pub header_size: u32,
    /// in packets
    pub initial_window: u32,
    /// time between two PULLs of a receiver
    pub pull_interval: Duration,
    /// traffic class of data. control goes in class 0
    pub class: u8,
}

/// header of an NDP packet. `flow` is `Flow::id`, `seq` counts packets from 0
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Header {
    Data {
        flow: u32,
        seq: u32,
        /// no packet follows it
        last: bool,
        /// `Flow::tag`
        tag: u64,
    },
    Ack {
        flow: u32,
        seq: u32,
        /// every packet before this one has arrived
        cum_ack: u32,
        /// pull counter: packets the receiver has asked for beyond the initial window
        pullno: u32,
        /// the sender may act on `pullno` now
        pull: bool,
    },
    /// the packet arrived trimmed
    Nack {
        flow: u32,
        seq: u32,
        pullno: u32,
        pull: bool,
    },
    Pull {
        flow: u32,
        pullno: u32,
    },
}

/// written by a sender when the last packet of its flow is acknowledged
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Completion {
    pub flow: u32,
    pub dst: HostId,
    pub size: u64,
    /// flow completion time: from `Transport::start` to the last ACK at the sender
    pub fct: Duration,
    /// packets sent again
    pub retransmits: u32,
}

/// NDP at one host
#[derive(Clone)]
pub struct Ndp {
    config: Config,
    random: Random,
    /// by `Flow::id`
    senders: BTreeMap<u32, Sender>,
    /// flows that have not arrived in full, by sender and `Flow::id`
    receivers: BTreeMap<(Address, u32), Receiver>,
    /// flows that have, of which copies can come
    complete: BTreeSet<(Address, u32)>,
    pacer: Pacer,
}

#[derive(Clone)]
struct Sender {
    flow: Flow,
    dst: Address,
    packets: u32,
    sent: u32,
    /// NACKed, not yet sent again
    rtx: BTreeSet<u32>,
    retransmits: u32,
    /// highest pull counter heard, and how many of its pulls are used
    pullno: u32,
    pulled: u32,
    paths: Permutation,
    start: Time,
}

#[derive(Clone)]
struct Receiver {
    cum_ack: u32,
    /// out-of-order packets
    ooo: BTreeSet<u32>,
    pullno: u32,
    last: Option<u32>,
    paths: Permutation,
}

/// the paths to one host, each used once before any is used again
#[derive(Clone)]
struct Permutation {
    order: Vec<u32>,
    at: usize,
}

/// spaces the PULLs of all flows in, one flow at a time in turn
#[derive(Clone)]
struct Pacer {
    last: Time,
    armed: bool,
    /// per flow in: pull counters not yet sent
    waiting: BTreeMap<(Address, u32), VecDeque<u32>>,
    /// flow whose PULL went last
    turn: Option<(Address, u32)>,
}

impl Permutation {
    fn new(paths: u32, random: &mut Random) -> Permutation {
        let mut paths = Permutation {
            order: (0..paths.max(1)).collect(),
            at: 0,
        };
        paths.shuffle(random);
        paths
    }

    fn shuffle(&mut self, random: &mut Random) {
        for left in (1..self.order.len()).rev() {
            self.order
                .swap(left, random.below(left as u64 + 1) as usize);
        }
    }

    fn next(&mut self, random: &mut Random) -> u32 {
        self.at += 1;
        if self.at >= self.order.len() {
            self.shuffle(random);
            self.at = 0;
        }
        self.order[self.at]
    }
}

impl Ndp {
    /// `random`: the stream this host shuffles its paths with
    #[track_caller]
    pub fn new(config: Config, random: Random) -> Ndp {
        check_sizes(config.mss, config.header_size);
        check_control("header_size", config.header_size);
        check_range("initial_window", config.initial_window, 1..);
        check_span("pull_interval", config.pull_interval);
        check_class("class", config.class);
        let pacer = Pacer {
            last: Time::ZERO,
            armed: false,
            waiting: BTreeMap::new(),
            turn: None,
        };
        Ndp {
            config,
            random,
            senders: BTreeMap::new(),
            receivers: BTreeMap::new(),
            complete: BTreeSet::new(),
            pacer,
        }
    }

    fn control(&mut self, to: Address, entropy: u32, header: Header, nic: &mut impl Nic<Ndp>) {
        let packet = Packet::new(to, nic.address(0), self.config.header_size, header);
        nic.reply(0, Packet { entropy, ..packet });
    }

    /// sends an ACK, with the PULL if the pacer lets one go now
    fn answer(
        &mut self,
        flow: (Address, u32),
        entropy: u32,
        mut header: Header,
        nic: &mut impl Nic<Ndp>,
    ) {
        let (Header::Ack { pullno, pull, .. } | Header::Nack { pullno, pull, .. }) = &mut header
        else {
            return;
        };
        let since = nic.now() - self.pacer.last;
        let idle = self.pacer.waiting.values().all(VecDeque::is_empty);
        if idle && !self.pacer.armed && since >= self.config.pull_interval {
            self.pacer.last = nic.now();
        } else {
            if idle && !self.pacer.armed {
                self.pacer.armed = true;
                nic.timer(self.config.pull_interval - since, ());
            }
            self.pacer
                .waiting
                .entry(flow)
                .or_default()
                .push_back(*pullno);
            // the PULL carries the pull counter. this ACK must not: its sender would run ahead
            (*pullno, *pull) = (0, false);
        }
        self.control(flow.0, entropy, header, nic);
    }

    /// acts on the pull counter a sender has heard: a NACKed packet first, else a new one
    fn pull(&mut self, flow: u32, heard: u32, nic: &mut impl Nic<Ndp>) {
        let Ndp {
            config,
            random,
            senders,
            ..
        } = self;
        let Some(sender) = senders.get_mut(&flow) else {
            return;
        };
        sender.pullno = sender.pullno.max(heard);
        while sender.pulled < sender.pullno && sender.send(flow, config, random, nic) {
            sender.pulled += 1;
        }
    }
}

impl Sender {
    fn send(
        &mut self,
        flow: u32,
        config: &Config,
        random: &mut Random,
        nic: &mut impl Nic<Ndp>,
    ) -> bool {
        let seq = match self.rtx.pop_first() {
            Some(seq) => {
                self.retransmits += 1;
                seq
            }
            None if self.sent < self.packets => {
                self.sent += 1;
                self.sent - 1
            }
            None => return false,
        };
        let header = Header::Data {
            flow,
            seq,
            last: seq + 1 == self.packets,
            tag: self.flow.tag,
        };
        let bytes = config.mss + config.header_size;
        let packet = Packet {
            entropy: self.paths.next(random),
            class: config.class,
            trim: Trim::Trimmable,
            ..Packet::new(self.dst, nic.address(0), bytes, header)
        };
        nic.send(0, packet);
        true
    }
}

impl Transport for Ndp {
    type Header = Header;
    type Timer = ();
    type Record = Completion;

    const HANDLES_INIT: bool = false;

    /// its packets take every shortest path to `flow.dst` in turn
    fn start<N: Nic<Ndp>>(&mut self, flow: Flow, nic: &mut N) {
        let dst = resolve(nic, 0, flow.dst);
        let paths = nic.directory().paths(nic.address(0), dst);
        let packets = flow.packets(self.config.mss);
        let mut sender = Sender {
            flow,
            dst,
            packets,
            sent: 0,
            rtx: BTreeSet::new(),
            retransmits: 0,
            pullno: 0,
            pulled: 0,
            paths: Permutation::new(paths, &mut self.random),
            start: nic.now(),
        };
        for _ in 0..self.config.initial_window.min(packets) {
            sender.send(flow.id, &self.config, &mut self.random, nic);
        }
        self.senders.insert(flow.id, sender);
    }

    fn receive<N: Nic<Ndp>>(&mut self, _: u32, packet: Packet<Header>, nic: &mut N) {
        match packet.header {
            Header::Data {
                flow,
                seq,
                last,
                tag,
            } => {
                let key = (packet.src, flow);
                if N::HAS_DUPLICATES && self.complete.contains(&key) {
                    return;
                }
                let random = &mut self.random;
                let receiver = self.receivers.entry(key).or_insert_with(|| Receiver {
                    cum_ack: 0,
                    ooo: BTreeSet::new(),
                    pullno: 0,
                    last: None,
                    paths: Permutation::new(
                        nic.directory().paths(nic.address(0), packet.src),
                        random,
                    ),
                });
                receiver.pullno += 1;
                let (pullno, entropy) = (receiver.pullno, receiver.paths.next(&mut self.random));
                if packet.trim.is_trimmed() {
                    let nack = Header::Nack {
                        flow,
                        seq,
                        pullno,
                        pull: true,
                    };
                    return self.answer(key, entropy, nack, nic);
                }
                if last {
                    receiver.last = Some(seq);
                }
                if seq > receiver.cum_ack {
                    receiver.ooo.insert(seq);
                } else if seq == receiver.cum_ack {
                    receiver.cum_ack += 1;
                    while receiver.ooo.remove(&receiver.cum_ack) {
                        receiver.cum_ack += 1;
                    }
                }
                let cum_ack = receiver.cum_ack;
                let complete = receiver.last.is_some_and(|last| cum_ack > last);
                self.answer(
                    key,
                    entropy,
                    Header::Ack {
                        flow,
                        seq,
                        cum_ack,
                        pullno,
                        pull: true,
                    },
                    nic,
                );
                if complete {
                    // nothing more comes but copies: a packet is sent again only once its last
                    // transmission has come trimmed, so each comes whole once
                    self.receivers.remove(&key);
                    if N::HAS_DUPLICATES {
                        self.complete.insert(key);
                    }
                    self.pacer.waiting.remove(&key);
                    if let Some(src) = nic.directory().host(packet.src) {
                        nic.received(ReceivedFlow::new(src, flow, tag));
                    }
                }
            }
            Header::Ack {
                flow,
                cum_ack,
                pullno,
                pull,
                ..
            } => {
                let Some(sender) = self.senders.get(&flow) else {
                    return;
                };
                if cum_ack >= sender.packets {
                    let done = Completion {
                        flow,
                        dst: sender.flow.dst,
                        size: sender.flow.size,
                        fct: nic.now() - sender.start,
                        retransmits: sender.retransmits,
                    };
                    nic.record(|| done);
                    nic.sent(sender.flow);
                    self.senders.remove(&flow);
                } else if pull {
                    self.pull(flow, pullno, nic);
                }
            }
            Header::Nack {
                flow,
                seq,
                pullno,
                pull,
            } => {
                let Some(sender) = self.senders.get_mut(&flow) else {
                    return;
                };
                sender.rtx.insert(seq);
                if pull || sender.pulled < sender.pullno {
                    self.pull(flow, pullno, nic);
                }
            }
            Header::Pull { flow, pullno } => self.pull(flow, pullno, nic),
        }
    }

    /// the pacer's timer: the next flow in turn gets its PULL
    fn timer<N: Nic<Ndp>>(&mut self, _: (), nic: &mut N) {
        self.pacer.armed = false;
        let after = self.pacer.turn.map_or(Bound::Unbounded, Bound::Excluded);
        let waiting = |range| {
            self.pacer
                .waiting
                .range(range)
                .find(|(_, pullno)| !pullno.is_empty())
                .map(|(flow, _)| *flow)
        };
        let Some(flow) = waiting((after, Bound::Unbounded))
            .or_else(|| waiting((Bound::Unbounded, Bound::Unbounded)))
        else {
            return;
        };
        let (Some(pullno), Some(receiver)) = (
            self.pacer
                .waiting
                .get_mut(&flow)
                .and_then(VecDeque::pop_front),
            self.receivers.get_mut(&flow),
        ) else {
            return;
        };
        self.pacer.turn = Some(flow);
        self.pacer.last = nic.now();
        let entropy = receiver.paths.next(&mut self.random);
        self.control(
            flow.0,
            entropy,
            Header::Pull {
                flow: flow.1,
                pullno,
            },
            nic,
        );
        if self.pacer.waiting.values().any(|pullno| !pullno.is_empty()) {
            self.pacer.armed = true;
            nic.timer(self.config.pull_interval, ());
        }
    }
}
