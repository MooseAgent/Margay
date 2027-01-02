//! BFC, backpressure flow control (Goyal et al., NSDI 2022). a switch gives each flow a queue
//! of its own while there are enough of them. a packet that finds its queue longer than what
//! drains in the RTT of a hop pauses the queue it came from, at the switch or host before this
//! one, until it has left and all others that did so too.
//! a queue is a traffic class, so the class of a packet that arrives is the queue it came from.
//! a flow is what has the same addresses and entropy value.
//! simplified: pause frames are not lost, so none is repeated

use super::{Asic, Descriptor, Events, Program};
use crate::kernel::{Duration, Time};
use crate::model::checks::{check_class, check_range};
use crate::model::classes::{CLASSES, Classes};
use crate::model::packet::Address;
use crate::model::port::{Admission, Port};
use crate::rapid;
use std::collections::VecDeque;
use std::convert::Infallible;

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// flows go in this class and those after it. packets of the classes before it, such as
    /// ACKs, are forwarded and no more
    pub first_class: u8,
    /// Th as time: what a queue takes to drain at its share of the link
    pub pause_threshold: Duration,
    /// a packet can cause a pause though it is the only one of its flow queued here. without
    /// it short flows do not use up the queues before a port that is congested
    pub pause_single: bool,
    /// a flow with nothing queued here keeps its queue for this long
    pub sticky_time: Duration,
    /// of the flow table, for each port, up to 2^20. flows with the same place in it share a queue
    pub flow_table_entries: usize,
}

#[derive(Clone, Debug)]
pub struct Bfc {
    config: Config,
    /// empty until the first packet
    table: Vec<Entry>,
    /// by `slot`: the packets queued, in order
    queued: Vec<VecDeque<Queued>>,
    /// pauseCounter, by `slot` of the queue before: it is paused while this is not 0
    pauses: Vec<u32>,
}

/// place of the flow table
#[derive(Clone, Copy, Default, Debug)]
struct Entry {
    /// qAssignment. none before the first packet
    class: Option<u8>,
    /// how many are queued, and when one last left
    packets: u32,
    left: Time,
}

#[derive(Clone, Copy, Debug)]
struct Queued {
    entry: usize,
    /// `slot` of the queue it came from, if it pauses that
    pauses: Option<usize>,
}

fn slot(port: u32, class: u8) -> usize {
    port as usize * CLASSES + usize::from(class)
}

impl Bfc {
    #[track_caller]
    pub fn new(config: Config) -> Bfc {
        check_class("first_class", config.first_class);
        check_range("flow_table_entries", config.flow_table_entries, 1..=1 << 20);
        Bfc {
            config,
            table: Vec::new(),
            queued: Vec::new(),
            pauses: Vec::new(),
        }
    }

    /// place of the flow of `packet`, which leaves by `port`
    fn entry(&self, port: u32, packet: &Descriptor) -> usize {
        let address = |host: Address| u64::from(host.switch().0) << 32 | u64::from(host.port());
        let (src, dst) = (address(packet.src()), address(packet.dst()));
        let hash = rapid::hash(&[src, dst, packet.entropy().into()], 0);
        let entries = self.config.flow_table_entries;
        port as usize * entries + ((u128::from(hash) * entries as u128) >> 64) as usize
    }

    /// a queue of `port` that is empty and not paused, or any if there is none
    fn assign<H, X: Asic<H, Bfc>>(&self, port: u32, asic: &mut X) -> u8 {
        let first = self.config.first_class;
        let at = asic.port(port);
        let count = at.classes() as u8 - first;
        let empty = |at: &Port, class: &u8| at.packets(*class) == 0 && !at.is_paused(*class);
        let classes = first..first + count;
        let spare = classes.clone().filter(|class| empty(&at, class)).count();
        if spare == 0 {
            return first + asic.random().below(count.into()) as u8;
        }
        let pick = asic.random().below(spare as u64) as usize;
        let at = asic.port(port);
        let mut classes = classes.filter(|class| empty(&at, class));
        classes.nth(pick).expect("counted")
    }

    /// queues that have packets and are not paused share the link
    fn is_long(&self, port: &Port, class: u8) -> bool {
        let queued = port.class_queue_length(class);
        let drains = |queues| port.speed().time(queued * queues) <= self.config.pause_threshold;
        let classes = self.config.first_class..port.classes() as u8;
        if drains(classes.len() as u64) {
            return false;
        }
        let active = |class: &u8| port.packets(*class) > 0 && !port.is_paused(*class);
        !drains(classes.filter(active).count().max(1) as u64)
    }
}

impl<H> Program<H> for Bfc {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress().dequeued();
    const SELECTS_NEXT_HOPS: bool = false;
    const DUPLICATES_PACKETS: bool = false;

    fn ingress<X: Asic<H, Self>>(&mut self, from: u32, mut packet: Descriptor, asic: &mut X) {
        let Some(port) = asic.route(&mut packet) else {
            return asic.unroutable(packet);
        };
        if packet.class() < self.config.first_class {
            return asic.send(port, packet);
        }
        if self.table.is_empty() {
            let first = self.config.first_class;
            let flows = Classes::range(first..=31);
            for number in 0..asic.ports() {
                let port = asic.port(number);
                assert!(
                    usize::from(first) < port.classes(),
                    "first_class is {first}, and port {number} has {} queues",
                    port.classes()
                );
                assert!(
                    port.is_fifo(flows),
                    "a queue of a flow is first in, first out, and does not trim"
                );
            }
            let ports = asic.ports() as usize;
            self.table = vec![Entry::default(); ports * self.config.flow_table_entries];
            let slots = ports * CLASSES;
            self.queued = vec![VecDeque::new(); slots];
            self.pauses = vec![0; slots];
        }
        let entry = self.entry(port, &packet);
        let Entry {
            class,
            packets,
            left,
        } = self.table[entry];
        let keeps = packets > 0 || asic.now() - left < self.config.sticky_time;
        let class = class.filter(|_| keeps);
        let class = class.unwrap_or_else(|| self.assign(port, asic));
        let before = packet.class();
        packet.set_class(class);
        match asic.enqueue(port, packet, u64::MAX) {
            Admission::Accepted => {}
            Admission::Dropped => return,
            Admission::Trimmed => panic!("a queue of a flow does not trim"),
        }
        let may_pause = self.config.pause_single || self.table[entry].packets > 0;
        let pauses = may_pause && self.is_long(&asic.port(port), class);
        let pauses = pauses.then_some(slot(from, before));
        self.table[entry].class = Some(class);
        self.table[entry].packets += 1;
        self.queued[slot(port, class)].push_back(Queued { entry, pauses });
        if let Some(slot) = pauses {
            self.pauses[slot] += 1;
            if self.pauses[slot] == 1 {
                asic.pause_upstream(from, before);
            }
        }
    }

    fn dequeued<X: Asic<H, Self>>(&mut self, port: u32, class: u8, asic: &mut X) {
        if class < self.config.first_class {
            return;
        }
        let queue = &mut self.queued[slot(port, class)];
        let Queued { entry, pauses } = queue.pop_front().expect("sent before it left");
        self.table[entry].packets -= 1;
        self.table[entry].left = asic.now();
        if let Some(slot) = pauses {
            self.pauses[slot] -= 1;
            if self.pauses[slot] == 0 {
                let (from, class) = (slot / CLASSES, slot % CLASSES);
                asic.resume_upstream(from as u32, class as u8);
            }
        }
    }
}
