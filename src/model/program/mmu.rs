//! the buffer of a switch that lossless and lossy traffic classes share (memory management
//! unit, MMU): split between ingress and egress as in SONiC, or one pool behind a low-pass
//! filter as in Reverie (Addanki et al., NSDI 2024).
//! a lossless queue is what one ingress port has of a class, and a packet for which it has no
//! room pauses the far end of that port, by priority flow control. that one and those which
//! still come go to the headroom of the queue. a lossy queue is what one egress port has of a
//! class, and a packet for which it has no room is dropped

use super::{Descriptor, Events, Queues, TrafficManager};
use crate::model::buffer::{Alpha, MOST};
use crate::model::checks::{SHARE, check_range};
use crate::model::classes::{CLASSES, Classes};
use crate::model::port::Admission;
use std::collections::VecDeque;
use std::convert::Infallible;

/// it takes the place of `Network::buffer`: the queues of a port may hold any size
#[derive(Clone, Debug)]
pub struct Config<H> {
    /// bytes, with all headroom, up to 2^40
    pub size: u64,
    /// what is in neither, such as CNPs, does not count
    pub lossless: Classes,
    pub lossy: Classes,
    /// of each lossless queue
    pub headroom: u64,
    /// a queue may hold this many times the bytes that are free
    pub alpha: Alpha,
    /// lossy packets that have an alpha of their own, as ABM has it for the first RTT of a flow
    pub is_unscheduled: fn(&H) -> bool,
    pub unscheduled_alpha: Alpha,
    pub sharing: Sharing,
    /// a pause is lifted once the queue has nothing in headroom, and is this many bytes under
    /// its threshold
    pub xon_offset: u64,
    /// or holds less than this
    pub xon: u64,
}

#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum Sharing {
    /// all that is not headroom is one pool at ingress, where only lossless queues have
    /// thresholds. at egress lossy queues share this part of it
    Sonic { lossy: Alpha },
    /// all queues share all that is not headroom, and the threshold is divided by the number
    /// of congested queues of the class. what is held against it is not the bytes of a queue
    /// but their moving average, taken when a packet leaves
    Reverie {
        /// of the average, the part that stays with each packet
        gamma: f64,
        /// an average of so many bytes counts as a congested queue, and less in proportion
        congested: u64,
    },
}

#[derive(Clone, Debug)]
pub struct Mmu<H> {
    config: Config<H>,
    /// bytes: in the buffer, in headroom, and of lossy classes
    used: u64,
    headroom: u64,
    lossy: u64,
    /// by `slot`. empty until the first packet
    queues: Vec<Queue>,
    /// by `slot` at egress, in order: the queue it counts in, if any, and its bytes
    packets: Vec<VecDeque<(Option<u32>, u32)>>,
    /// by class, congested queues
    congested: [f64; CLASSES],
    /// headroom of all queues
    reserved: u64,
    /// sent so far
    pauses: u64,
}

#[derive(Clone, Copy, Default, Debug)]
struct Queue {
    bytes: u64,
    /// of them in headroom
    headroom: u64,
    paused: bool,
    /// moving average, and how far that counts as congested
    average: f64,
    congested: f64,
}

fn slot(port: u32, class: u8) -> usize {
    port as usize * CLASSES + usize::from(class)
}

/// that of a `slot`
fn class_of(at: usize) -> u8 {
    (at % CLASSES) as u8
}

impl<H: Clone> Mmu<H> {
    #[track_caller]
    pub fn new(config: Config<H>) -> Mmu<H> {
        check_range("size", config.size, 1..=MOST);
        check_range("headroom", config.headroom, 0..=MOST);
        check_range("xon_offset", config.xon_offset, 0..=MOST);
        let both = Classes::from_bits(config.lossless.bits() & config.lossy.bits());
        assert!(
            both == Classes::default(),
            "lossless and lossy both have {both:?}, and a class is one of them"
        );
        match config.sharing {
            Sharing::Sonic { lossy } => assert!(
                lossy.is_share(),
                "sharing.lossy is {lossy:?}, and has to be a part of the buffer"
            ),
            Sharing::Reverie { gamma, congested } => {
                check_range("sharing.gamma", gamma, SHARE);
                check_range("sharing.congested", congested, 1..=u64::MAX);
            }
        }
        Mmu {
            config,
            used: 0,
            headroom: 0,
            lossy: 0,
            queues: Vec::new(),
            packets: Vec::new(),
            congested: [0.0; CLASSES],
            reserved: 0,
            pauses: 0,
        }
    }

    /// lossless or lossy
    fn counted(&self) -> Classes {
        Classes::from_bits(self.config.lossless.bits() | self.config.lossy.bits())
    }

    fn start(&mut self, ports: u32) {
        let slots = ports as usize * CLASSES;
        self.queues = vec![Queue::default(); slots];
        self.packets = vec![VecDeque::new(); slots];
        let lossless = u64::from(self.config.lossless.bits().count_ones() * ports);
        self.reserved = lossless * self.config.headroom;
        let Config { headroom, size, .. } = self.config;
        assert!(
            self.reserved < size,
            "headroom is {headroom} for each of {lossless} queues, and size is {size}"
        );
    }

    /// bytes in the buffer, and of them in headroom
    pub fn used(&self) -> (u64, u64) {
        (self.used, self.headroom)
    }

    /// bytes of lossy classes in the buffer
    pub fn lossy(&self) -> u64 {
        self.lossy
    }

    /// how often a queue has been paused
    pub fn pauses(&self) -> u64 {
        self.pauses
    }

    /// all that is not headroom
    fn pool(&self) -> u64 {
        self.config.size - self.reserved
    }

    /// bytes that the queue may hold now
    fn threshold(&self, at: usize, alpha: Alpha) -> u64 {
        let class = class_of(at);
        let used = self.used - self.headroom;
        let free = self.pool().saturating_sub(used);
        match self.config.sharing {
            Sharing::Sonic { lossy } if self.config.lossy.has(class) => {
                let pool = lossy.of(self.pool());
                alpha.of(pool.saturating_sub(self.lossy))
            }
            Sharing::Sonic { .. } => alpha.of(free),
            Sharing::Reverie { .. } => {
                (alpha.of(free) as f64 / self.congested[usize::from(class)].max(1.0)) as u64
            }
        }
    }

    /// what is held against the threshold
    fn level(&self, at: usize) -> u64 {
        match self.config.sharing {
            Sharing::Sonic { .. } => self.queues[at].bytes,
            Sharing::Reverie { .. } => self.queues[at].average as u64,
        }
    }

    /// the queue that a packet counts in: at ingress if it came in lossless, and at egress if it is
    /// lossy. another, such as a lossless one of the switch's own, counts in the pool alone
    fn queue(&self, from: Option<(u32, u8)>, (port, class): (u32, u8)) -> Option<usize> {
        match from {
            Some((port, class)) if self.config.lossless.has(class) => Some(slot(port, class)),
            _ => (self.config.lossy.has(class)).then(|| slot(port, class)),
        }
    }

    /// whether a packet of `bytes` may come into the buffer, in the queue at `at`
    fn admits(&self, at: usize, bytes: u64, header: Option<&mut H>) -> bool {
        let fits = self.used + bytes <= self.config.size;
        if self.config.lossless.has(class_of(at)) {
            let headroom = self.queues[at].headroom;
            return fits && (headroom == 0 || headroom + bytes <= self.config.headroom);
        }
        let alpha = match header.is_some_and(|header| (self.config.is_unscheduled)(header)) {
            true => self.config.unscheduled_alpha,
            false => self.config.alpha,
        };
        let threshold = self.threshold(at, alpha);
        fits && self.level(at) + bytes <= threshold
            && self.used - self.headroom + bytes <= self.pool()
    }

    /// a packet of `bytes` has come into the queue at `at`. whether that pauses it
    fn stored(&mut self, at: usize, bytes: u64) -> bool {
        self.queues[at].bytes += bytes;
        if self.config.lossy.has(class_of(at)) {
            self.lossy += bytes;
            return false;
        }
        let threshold = self.threshold(at, self.config.alpha);
        if self.queues[at].headroom == 0 && self.level(at) <= threshold {
            return false;
        }
        self.queues[at].headroom += bytes;
        self.headroom += bytes;
        !std::mem::replace(&mut self.queues[at].paused, true)
    }

    /// it has left. whether that lifts the pause
    fn released(&mut self, at: usize, bytes: u64) -> bool {
        let class = class_of(at);
        let queue = &mut self.queues[at];
        queue.bytes -= bytes;
        if let Sharing::Reverie { gamma, congested } = self.config.sharing {
            let now = queue.bytes as f64;
            queue.average = (gamma * queue.average + (1.0 - gamma) * now).min(now);
            let now = (queue.average / congested as f64).min(1.0);
            self.congested[usize::from(class)] += now - queue.congested;
            queue.congested = now;
        }
        if self.config.lossy.has(class) {
            self.lossy -= bytes;
            return false;
        }
        let freed = bytes.min(queue.headroom);
        queue.headroom -= freed;
        self.headroom -= freed;
        if !queue.paused || queue.headroom > 0 {
            return false;
        }
        let level = self.level(at);
        let lifted = level < self.config.xon
            || level + self.config.xon_offset <= self.threshold(at, self.config.alpha);
        self.queues[at].paused = !lifted;
        lifted
    }
}

impl<H: Clone> TrafficManager<H> for Mmu<H> {
    type Timer = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress().dequeued();

    fn enqueue<Q: Queues<H, Self>>(
        &mut self,
        port: u32,
        packet: Descriptor<Q::Shim>,
        queues: &mut Q,
    ) -> Admission {
        let (class, bytes) = (packet.class(), u64::from(packet.bytes()));
        let counted = self.counted();
        if !counted.has(class) {
            return queues.enqueue(port, packet, u64::MAX);
        }
        if self.queues.is_empty() {
            self.start(queues.ports());
            // it is told which packet left by its place in the queue
            assert!(
                (0..queues.ports()).all(|port| queues.port(port).is_fifo(counted)),
                "a queue in the pools of the buffer is first in, first out, and does not trim"
            );
        }
        let at = self.queue(packet.ingress(), (port, class));
        let admits = match at {
            Some(at) => self.admits(at, bytes, queues.header(&packet)),
            None => self.used + bytes <= self.config.size,
        };
        // also where its port is idle: a packet that leaves at once was in the buffer
        if !admits {
            queues.drop(packet);
            return Admission::Dropped;
        }
        let admission = queues.enqueue(port, packet, u64::MAX);
        match admission {
            Admission::Accepted => {}
            // with its link, or by the size of the queue itself
            Admission::Dropped => return admission,
            Admission::Trimmed => panic!("a queue in the pools of the buffer does not trim"),
        }
        self.used += bytes;
        self.packets[slot(port, class)].push_back((at.map(|at| at as u32), bytes as u32));
        if let Some(at) = at
            && self.stored(at, bytes)
        {
            self.pauses += 1;
            queues.pause_upstream((at / CLASSES) as u32, class_of(at));
        }
        admission
    }

    fn dequeued<Q: Queues<H, Self>>(&mut self, port: u32, class: u8, queues: &mut Q) {
        if !self.counted().has(class) {
            return;
        }
        let queue = &mut self.packets[slot(port, class)];
        let (at, bytes) = queue.pop_front().expect("queued before it left");
        self.used -= u64::from(bytes);
        if let Some(at) = at.map(|at| at as usize)
            && self.released(at, bytes.into())
        {
            queues.resume_upstream((at / CLASSES) as u32, class_of(at));
        }
    }
}
