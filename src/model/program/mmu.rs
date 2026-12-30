//! the buffer of a switch that lossless and lossy traffic classes share (memory management
//! unit, MMU): split between ingress and egress as in SONiC, or one pool behind a low-pass
//! filter as in Reverie (Addanki et al., NSDI 2024).
//! a lossless queue is what one ingress port has of a class, and a packet for which it has no
//! room pauses the far end of that port, by priority flow control. that one and those which
//! still come go to the headroom of the queue. a lossy queue is what one egress port has of a
//! class, and a packet for which it has no room is dropped

use super::{Asic, PacketOf, Program};
use crate::model::buffer::Alpha;
use crate::model::port::{Admission, CLASSES};
use std::collections::VecDeque;
use std::convert::Infallible;

/// it takes the place of `Network::buffer`: the queues of a port may hold any size
#[derive(Clone, Debug)]
pub struct Config<H> {
    /// bytes, with all headroom
    pub size: u64,
    /// bit `c`: of class `c`. what is in neither, such as CNPs, does not count
    pub lossless: u32,
    pub lossy: u32,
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
    pub resume: u64,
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
    /// by `slot` at egress, in order: the queue it counts in, and its bytes
    packets: Vec<VecDeque<(u32, u32)>>,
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

fn has(classes: u32, class: u8) -> bool {
    classes >> class & 1 != 0
}

impl<H: Clone> Mmu<H> {
    pub fn new(config: Config<H>) -> Mmu<H> {
        assert!(
            config.lossless & config.lossy == 0,
            "a class is lossless or lossy"
        );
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
        let class = at % CLASSES;
        let used = self.used - self.headroom;
        let free = self.pool().saturating_sub(used);
        match self.config.sharing {
            Sharing::Sonic { lossy } if has(self.config.lossy, class as u8) => {
                let pool = lossy.of(self.pool());
                alpha.of(pool.saturating_sub(self.lossy))
            }
            Sharing::Sonic { .. } => alpha.of(free),
            Sharing::Reverie { .. } => {
                (alpha.of(free) as f64 / self.congested[class].max(1.0)) as u64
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

    /// whether a packet of `bytes` may come into the buffer, in the queue at `at`
    fn admits(&mut self, at: usize, class: u8, bytes: u64, header: Option<&H>) -> bool {
        let fits = self.used + bytes <= self.config.size;
        if has(self.config.lossless, class) {
            let headroom = self.queues[at].headroom;
            return fits && (headroom == 0 || headroom + bytes <= self.config.headroom);
        }
        let alpha = match header.is_some_and(self.config.is_unscheduled) {
            true => self.config.unscheduled_alpha,
            false => self.config.alpha,
        };
        let threshold = self.threshold(at, alpha);
        fits && self.level(at) + bytes <= threshold
            && self.used - self.headroom + bytes <= self.pool()
    }

    /// a packet of `bytes` has come into the queue at `at`. whether that pauses it
    fn stored(&mut self, at: usize, class: u8, bytes: u64) -> bool {
        self.used += bytes;
        self.queues[at].bytes += bytes;
        if has(self.config.lossy, class) {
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
    fn released(&mut self, at: usize, class: u8, bytes: u64) -> bool {
        self.used -= bytes;
        let queue = &mut self.queues[at];
        queue.bytes -= bytes;
        if let Sharing::Reverie { gamma, congested } = self.config.sharing {
            let now = queue.bytes as f64;
            queue.average = (gamma * queue.average + (1.0 - gamma) * now).min(now);
            let now = (queue.average / congested as f64).min(1.0);
            self.congested[usize::from(class)] += now - queue.congested;
            queue.congested = now;
        }
        if has(self.config.lossy, class) {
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
            || level + self.config.resume <= self.threshold(at, self.config.alpha);
        self.queues[at].paused = !lifted;
        lifted
    }
}

impl<H: Clone> Program<H> for Mmu<H> {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type PortState = ();

    const PICKS_NEXT_HOPS: bool = false;
    const FLOWS_BY_ENTROPY: bool = false;

    fn ingress<X: Asic<H, Self>>(
        &mut self,
        from: u32,
        mut packet: PacketOf<H, Self>,
        asic: &mut X,
    ) {
        let Some(port) = asic.route(&mut packet) else {
            return asic.unroutable(packet);
        };
        let (class, bytes) = (packet.class, packet.bytes);
        if !has(self.config.lossless | self.config.lossy, class) {
            asic.send(port, packet);
            return;
        }
        if self.queues.is_empty() {
            let shared = self.config.lossless | self.config.lossy;
            // it is told which packet left by its place in the queue
            assert!(
                asic.ports().iter().all(|port| port.is_fifo(shared)),
                "a queue in the pools of the buffer is first in, first out, and does not trim"
            );
            let ports = asic.ports().len();
            self.queues = vec![Queue::default(); ports * CLASSES];
            self.packets = vec![VecDeque::new(); ports * CLASSES];
            let lossless = u64::from(self.config.lossless.count_ones()) * ports as u64;
            self.reserved = lossless * self.config.headroom;
            assert!(
                self.reserved < self.config.size,
                "headroom takes the whole buffer"
            );
        }
        let ingress = has(self.config.lossless, class);
        let at = slot(if ingress { from } else { port }, class);
        let header = packet.header.transport().map(|(header, _)| &*header);
        if !self.admits(at, class, bytes.into(), header) {
            return asic.drop(packet);
        }
        match asic.send(port, packet) {
            Admission::Accepted => {}
            // with its link, or by the size of the queue itself
            Admission::Dropped => return,
            Admission::Trimmed => panic!("a queue in the pools of the buffer does not trim"),
        }
        self.packets[slot(port, class)].push_back((at as u32, bytes));
        if self.stored(at, class, bytes.into()) {
            self.pauses += 1;
            asic.pause(from, class);
        }
    }

    fn dequeued<X: Asic<H, Self>>(&mut self, port: u32, class: u8, asic: &mut X) {
        if !has(self.config.lossless | self.config.lossy, class) {
            return;
        }
        let queue = &mut self.packets[slot(port, class)];
        let (at, bytes) = queue.pop_front().expect("sent before it left");
        if self.released(at as usize, class, bytes.into()) {
            asic.resume(at / CLASSES as u32, class);
        }
    }
}
