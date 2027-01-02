//! flowlets, and LetFlow (Vanini et al., NSDI 2017). a flow that pauses for longer than the
//! delays of its paths differ can go on over another path in order. LetFlow then picks one
//! at random: a flow on a crowded path pauses more often, and so leaves it more often

use super::{Asic, Descriptor, Events, Program};
use crate::kernel::{Duration, Time};
use crate::model::checks::check_range;
use crate::model::packet::Address;
use crate::rapid;
use std::convert::Infallible;

/// the port that each flow left a switch by. as in hardware the table has a fixed size, and
/// flows whose hash is the same share an entry
#[derive(Clone, Debug)]
pub struct FlowletTable {
    /// a pause longer than this ends a flowlet
    gap: Duration,
    size: usize,
    /// empty until the first packet: most switches never pick
    table: Vec<Option<(Time, u32)>>,
}

impl FlowletTable {
    /// `size` entries, rounded up to a power of two and 2^24 at most
    #[track_caller]
    pub fn new(gap: Duration, size: usize) -> FlowletTable {
        check_range("size", size, 1..=1 << 24);
        FlowletTable {
            gap,
            size: size.next_power_of_two(),
            table: Vec::new(),
        }
    }

    /// the port for `packet`: that of its flowlet, or what `pick` says at the start of one,
    /// given the port of the one before. a port that does not lead to where the packet goes
    /// is of another flow that shares the entry, and begins a flowlet too
    pub fn port<H, S: Program<H>, X: Asic<H, S>>(
        &mut self,
        packet: &Descriptor<S::Shim>,
        asic: &mut X,
        pick: impl FnOnce(&mut X, Option<u32>) -> u32,
    ) -> u32 {
        if self.table.is_empty() {
            self.table = vec![None; self.size];
        }
        let address = |host: Address| u64::from(host.switch().0) << 32 | u64::from(host.port());
        let (src, dst) = (address(packet.src()), address(packet.dst()));
        let hash = rapid::hash(&[src, dst, packet.entropy().into()], 0);
        let entry = &mut self.table[hash as usize & (self.size - 1)];
        let now = asic.now();
        let port = match *entry {
            Some((last, port))
                if now - last <= self.gap && asic.next_hops(packet.dst()).contains(&port) =>
            {
                port
            }
            before => pick(asic, before.map(|(_, port)| port)),
        };
        *entry = Some((now, port));
        port
    }
}

#[derive(Clone, Debug)]
pub struct LetFlow(pub FlowletTable);

impl<H> Program<H> for LetFlow {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress();
    const DUPLICATES_PACKETS: bool = false;

    fn ingress<X: Asic<H, Self>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        let count = asic.next_hops(packet.dst()).len() as u64;
        if count < 2 {
            return asic.forward(packet);
        }
        let port = self.0.port(&packet, asic, |asic, _| {
            let pick = asic.random().below(count) as usize;
            asic.next_hops(packet.dst())[pick]
        });
        asic.send(port, packet);
    }
}
