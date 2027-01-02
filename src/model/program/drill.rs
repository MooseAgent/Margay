//! DRILL (Ghorbani et al., SIGCOMM 2017): every switch sends every packet to the shortest of
//! a few of its queues, some picked at random and some it kept in mind

use super::{Asic, Descriptor, Events, Program};
use crate::model::packet::SwitchId;
use std::collections::BTreeMap;
use std::convert::Infallible;

#[derive(Clone, Debug)]
pub struct Drill {
    /// d: queues picked at random for each packet
    samples: u32,
    /// m: shortest queues kept in mind
    memory: usize,
    /// per switch a packet may be for, the ports kept in mind, shortest queue first
    kept: BTreeMap<SwitchId, Vec<u32>>,
    /// length and port of those that a packet can choose from, kept for the memory
    queues: Vec<(u64, u32)>,
}

impl Drill {
    #[track_caller]
    pub fn new(samples: u32, memory: u32) -> Drill {
        assert!(
            samples > 0 || memory > 0,
            "samples and memory are 0, and a packet needs a queue to choose"
        );
        Drill {
            samples,
            memory: memory as usize,
            kept: BTreeMap::new(),
            queues: Vec::new(),
        }
    }
}

impl<H> Program<H> for Drill {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress();
    const READS_ENTROPY: bool = false;
    const DUPLICATES_PACKETS: bool = false;

    fn ingress<X: Asic<H, Self>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        let count = asic.next_hops(packet.dst()).len();
        if count < 2 {
            return asic.forward(packet);
        }
        let ports = self.kept.entry(packet.dst().switch()).or_default();
        let known = ports.len();
        // with nothing kept in mind yet, one more
        let samples = self.samples.max(u32::from(known == 0)).min(count as u32);
        while ports.len() < known + samples as usize {
            let pick = asic.random().below(count as u64) as usize;
            let port = asic.next_hops(packet.dst())[pick];
            if !ports[known..].contains(&port) {
                ports.push(port);
            }
        }
        // each is looked at once. the sort is stable: one kept in mind goes before one as short
        self.queues.clear();
        let queue = |port: u32| (asic.port(port).queue_length(), port);
        self.queues.extend(ports.drain(..).map(queue));
        self.queues.sort_by_key(|(length, _)| *length);
        let port = self.queues[0].1;
        ports.extend(self.queues.iter().map(|(_, port)| port));
        ports.dedup();
        ports.truncate(self.memory);
        asic.send(port, packet);
    }
}
