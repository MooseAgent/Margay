//! the switches of a network with what joins them, and the shortest paths between them

use super::{CableEnd, PortId, SALT};
use crate::kernel::Duration;
use crate::model::directory::OcsId;
use crate::model::packet::SwitchId;
use crate::model::random::Random;
use crate::model::routes::{Multipath, Routes, Table, TableBuilder};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// which cables and circuits there are at some time, for `Network::routes`. by default all cables
/// are up, and the circuits are those connected before the run
#[derive(Clone, Default, Debug)]
pub struct LinkState {
    pub(super) down: Vec<PortId>,
    pub(super) switches_down: Vec<SwitchId>,
    pub(super) circuits: Vec<(OcsId, u32, u32)>,
}

impl LinkState {
    /// the cable at `port` is down
    pub fn cable_down(mut self, port: impl Into<PortId>) -> LinkState {
        self.down.push(port.into());
        self
    }

    /// every cable at `switch` is
    pub fn switch_down(mut self, switch: SwitchId) -> LinkState {
        self.switches_down.push(switch);
        self
    }

    /// ports `a` and `b` of `ocs` are connected, and no longer to others
    pub fn connected(mut self, ocs: OcsId, a: u32, b: u32) -> LinkState {
        self.circuits.push((ocs, a, b));
        self
    }
}

/// per optical circuit switch and port: the port it is connected to
pub(super) type Circuits = Vec<Vec<Option<u32>>>;

pub(super) struct Graph<'a> {
    pub seed: u64,
    pub multipath: Multipath,
    /// `Network::switches`. the hosts on circuit switches have the numbers after theirs, as
    /// switches with one port: `endpoints` says which port of which circuit switch that is on
    pub switches: &'a [(Duration, Vec<CableEnd>)],
    pub endpoints: Vec<(u32, u32)>,
    /// by circuit switch and port, which of them is at the far end
    pub fibers: Vec<Vec<u32>>,
    pub circuits: Circuits,
    /// switch and port at both ends of the cables that are down
    pub down: BTreeSet<(u32, u32)>,
    /// says which network it is: a hash of what each port of each switch leads to, up or down
    pub wiring: u64,
}

/// by switch, of the shortest paths from there to one switch: how many hops, and how many paths
pub(super) struct Distances {
    hops: Vec<u32>,
    pub paths: Vec<u32>,
}

impl Distances {
    fn swap(&mut self, a: u32, b: u32) {
        self.hops.swap(a as usize, b as usize);
        self.paths.swap(a as usize, b as usize);
    }
}

impl Graph<'_> {
    /// `a` and `b` of an optical circuit switch are connected, or `a` to nothing
    pub fn connect(&mut self, ocs: u32, a: u32, b: Option<u32>) {
        let peers = &mut self.circuits[ocs as usize];
        for port in [Some(a), b].into_iter().flatten() {
            if let Some(before) = peers[port as usize].take() {
                peers[before as usize] = None;
            }
        }
        if let Some(b) = b {
            (peers[a as usize], peers[b as usize]) = (Some(b), Some(a));
        }
    }

    /// the switch that queues a packet sent at `port` of `switch`, if that leads to one
    pub fn neighbor(&self, switch: u32, port: u32) -> Option<u32> {
        if !self.down.is_empty() && self.down.contains(&(switch, port)) {
            return None;
        }
        let (ocs, port) = match self.switches.get(switch as usize) {
            Some((_, ports)) => match ports[port as usize] {
                CableEnd::Switch(switch) => return Some(switch),
                CableEnd::Host(_) => return None,
                CableEnd::Ocs(ocs, port) => (ocs, port),
            },
            None => self.endpoints[switch as usize - self.switches.len()],
        };
        let peer = self.circuits[ocs as usize][port as usize]?;
        Some(self.fibers[ocs as usize][peer as usize])
    }

    /// by port of `switch`
    pub fn by_port(&self, switch: u32) -> impl Iterator<Item = Option<u32>> {
        let ports = self.switches.get(switch as usize);
        let ports = ports.map_or(1, |(_, ports)| ports.len() as u32);
        (0..ports).map(move |port| self.neighbor(switch, port))
    }

    /// the switches next to `switch`, in order, one as often as it is joined to it
    pub fn neighbors(&self, switch: u32) -> Vec<u32> {
        let mut neighbors: Vec<_> = self.by_port(switch).flatten().collect();
        neighbors.sort_unstable();
        neighbors
    }

    /// how far every switch is from switch `to`
    pub fn distances_to(&self, to: u32) -> Distances {
        let count = self.switches.len() + self.endpoints.len();
        let (mut hops, mut paths) = (vec![u32::MAX; count], vec![0u32; count]);
        (hops[to as usize], paths[to as usize]) = (0, 1);
        let mut reached = vec![to];
        let mut next = 0;
        // nearest first, so the paths from one are all known when its turn comes
        while let Some(switch) = reached.get(next).copied() {
            next += 1;
            let here = switch as usize;
            for neighbor in self.by_port(switch).flatten() {
                let there = neighbor as usize;
                if hops[there] == u32::MAX {
                    hops[there] = hops[here] + 1;
                    reached.push(neighbor);
                }
                if hops[there] == hops[here] + 1 {
                    paths[there] = paths[there].saturating_add(paths[here]);
                }
            }
        }
        Distances { hops, paths }
    }

    /// the ports of `switch` on shortest paths, in order, each with what a table says of the
    /// paths behind it: only source routing looks there
    pub fn next_hops(&self, switch: u32, to: &Distances) -> Vec<(u32, u32)> {
        let own = to.hops[switch as usize];
        let next = (0..).zip(self.by_port(switch));
        let next = next.filter_map(|(port, neighbor)| {
            let neighbor = neighbor?;
            let is_nearer = to.hops[neighbor as usize].checked_add(1) == Some(own);
            is_nearer.then_some((port, neighbor))
        });
        if self.multipath != Multipath::SourceRouting {
            return next.map(|(port, _)| (port, 1)).collect();
        }
        let mut next: Vec<_> = next.collect();
        next.sort_by_key(|(port, neighbor)| (*neighbor, *port));
        let behind = |(port, neighbor): (u32, u32)| (port, to.paths[neighbor as usize]);
        next.into_iter().map(behind).collect()
    }

    /// the tables of every switch for the way to each of `to`. `found` gets the numbers of
    /// shortest paths to each
    pub fn builders(
        &self,
        to: impl IntoIterator<Item = u32>,
        mut found: impl FnMut(u32, &[u32]),
    ) -> Vec<TableBuilder> {
        let count = self.switches.len() + self.endpoints.len();
        let builder = |_: &_| TableBuilder::new(count);
        let mut builders: Vec<_> = self.switches.iter().map(builder).collect();
        // two that have the same neighbors, as the leaves of a Clos do, could change places:
        // the way to one is that to the other but for the last hop
        let mut alike: BTreeMap<Vec<u32>, Vec<u32>> = BTreeMap::new();
        for to in to {
            alike.entry(self.neighbors(to)).or_default().push(to);
        }
        for (neighbors, alike) in &alike {
            let (first, others) = alike.split_first().expect("one at least");
            let mut distances = self.distances_to(*first);
            for (switch, builder) in (0..).zip(&mut builders) {
                builder.set(*first, self.next_hops(switch, &distances));
                builder.same(*first, others);
            }
            found(*first, &distances.paths);
            for to in others {
                distances.swap(*first, *to);
                for switch in neighbors.iter().chain([first]) {
                    if let Some(builder) = builders.get_mut(*switch as usize) {
                        builder.set(*to, self.next_hops(*switch, &distances));
                    }
                }
                found(*to, &distances.paths);
                distances.swap(*first, *to);
            }
        }
        builders
    }

    /// `tables`: those made before. one for all switches it is the same for
    pub fn finish(
        &self,
        builders: Vec<TableBuilder>,
        tables: &mut BTreeSet<Arc<Table>>,
    ) -> Vec<Routes> {
        let routes = (0..).zip(builders).map(|(switch, builder)| {
            let made = Arc::new(builder.done(switch));
            let table = tables.get(&made).cloned().unwrap_or(made);
            tables.insert(table.clone());
            let salt = Random::new(self.seed, switch, SALT).next();
            Routes::new((switch, self.wiring), self.multipath, salt, table)
        });
        routes.collect()
    }
}
