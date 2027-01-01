//! what a switch forwards by: the ports on the shortest paths to every other switch, and
//! which of them a packet takes

use super::directory::Directory;
use super::packet::{Address, SwitchId};
use crate::rapid::{Seed, hash};
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// how a switch picks one of its equal-cost next hops
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
#[non_exhaustive]
pub enum Multipath {
    /// hash of both addresses and the entropy value, salted per switch. a flow that keeps
    /// its entropy keeps its path, and a new entropy for each packet sprays
    #[default]
    Ecmp,
    /// the entropy value is the number of the path: `0..Directory::paths` name each
    /// shortest path once, and higher ones start over. a switch takes the part that picks
    /// its next hop and passes on the rest: with `n` next hops that lead to equally many
    /// paths, `entropy % n` and `entropy / n`. it numbers next hops by the switch they lead
    /// to, so that in a Clos wired alike everywhere a number is one path in both directions
    SourceRouting,
    /// a packet takes the next hop after that of the packet before it, whatever its flow.
    /// counted per link into a switch
    RoundRobin,
}

/// the routes of one switch: its next hops to every switch that has hosts, and which of them a
/// packet takes. `Network::routes` makes them
#[derive(Clone)]
pub struct Routes {
    number: u32,
    /// of the network that they were made for
    wiring: u64,
    multipath: Multipath,
    seed: Seed,
    /// one for all switches it is the same for, as for all spines of a Clos: read for each
    /// packet, it stays in the cache
    table: Arc<Table>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Default)]
pub(super) struct Table {
    /// of `next_hops`, and compared first: tables are long, and those of a Clos differ late
    hash: u64,
    /// per switch a packet may be for, its next hops: `ports[first..first + count]`. or
    /// `(port, 1)`
    next_hops: Vec<(u32, u32)>,
    ports: Vec<u32>,
    /// beside each port, the shortest paths by way of it and of those before it in its set.
    /// 0 in a set whose ports all lead to as many, as in a Clos
    through: Vec<u32>,
}

impl Table {
    /// where the new set of next hops `ports` is
    fn add(&mut self, ports: &[u32]) -> (u32, u32) {
        if self.ports.len() + ports.len() > self.ports.capacity() {
            self.compact();
        }
        let first = self.ports.len() as u32;
        self.ports.extend(ports);
        self.through.resize(self.ports.len(), 0);
        (first, ports.len() as u32)
    }

    /// drops the sets that no switch has any more, and makes room for as many as are left
    fn compact(&mut self) {
        let ports = std::mem::take(&mut self.ports);
        let through = std::mem::take(&mut self.through);
        let mut moved = BTreeMap::new();
        for (first, count) in self.next_hops.iter_mut().filter(|(_, count)| *count > 1) {
            let set = *first as usize..(*first + *count) as usize;
            *first = *moved.entry(*first).or_insert_with(|| {
                let first = self.ports.len() as u32;
                self.ports.extend(&ports[set.clone()]);
                self.through.extend(&through[set]);
                first
            });
        }
        self.ports.reserve(self.ports.len().max(64));
    }
}

/// a table in the making
pub(super) struct TableBuilder {
    table: Table,
    /// where each set of next hops is, by the ports and the shortest paths from each
    sets: BTreeMap<Vec<(u32, u32)>, (u32, u32)>,
}

impl TableBuilder {
    /// in a network of this many switches
    pub(super) fn new(switches: usize) -> TableBuilder {
        let next_hops = vec![(0, 0); switches];
        TableBuilder {
            table: Table {
                next_hops,
                ..Table::default()
            },
            sets: BTreeMap::new(),
        }
    }

    /// `ports` are the next hops to switch `to`, in order, each with the number of shortest
    /// paths from the switch it leads to
    pub(super) fn set(&mut self, to: u32, ports: Vec<(u32, u32)>) {
        let table = &mut self.table;
        table.next_hops[to as usize] = match (&ports[..], self.sets.get(&ports)) {
            ([(port, _)], _) => (*port, 1),
            (_, Some(set)) => *set,
            (_, None) => {
                let set = (table.ports.len() as u32, ports.len() as u32);
                table.ports.extend(ports.iter().map(|(port, _)| port));
                let alike = ports.windows(2).all(|pair| pair[0].1 == pair[1].1);
                let sums = ports.iter().scan(0u32, |sum, (_, paths)| {
                    *sum = sum.saturating_add(*paths);
                    Some(if alike { 0 } else { *sum })
                });
                table.through.extend(sums);
                self.sets.insert(ports, set);
                set
            }
        };
    }

    /// the next hops to each of `others` are those to `to`
    pub(super) fn same(&mut self, to: u32, others: &[u32]) {
        let next_hops = &mut self.table.next_hops;
        let set = next_hops[to as usize];
        (others.iter()).for_each(|other| next_hops[*other as usize] = set);
    }

    /// of switch `number`. what it says of the way to `number` itself, which nothing reads,
    /// is made the same as for a neighbour, so that switches alike get tables alike
    pub(super) fn done(mut self, number: u32) -> Table {
        let next_hops = &mut self.table.next_hops;
        let beside = if number == 0 { 1 } else { number - 1 };
        if let Some(beside) = next_hops.get(beside as usize).copied() {
            next_hops[number as usize] = beside;
        }
        let word = |(first, count): &(u32, u32)| u64::from(*first) << 32 | u64::from(*count);
        let words: Vec<u64> = self.table.next_hops.iter().map(word).collect();
        self.table.hash = hash(&words, 0);
        self.table
    }
}

/// what `next_hops` says
impl Hash for Routes {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.number.hash(state);
        for to in 0..self.switches() as u32 {
            self.next_hops(SwitchId(to)).hash(state);
        }
    }
}

impl Routes {
    /// `wiring`: `Graph::wiring`
    pub(super) fn new(
        (number, wiring): (u32, u64),
        multipath: Multipath,
        salt: u64,
        table: Arc<Table>,
    ) -> Routes {
        Routes {
            number,
            wiring,
            multipath,
            seed: Seed::new(salt),
            table,
        }
    }

    /// the switch whose they are
    pub fn switch(&self) -> SwitchId {
        SwitchId(self.number)
    }

    /// both are of one switch of one network
    pub(super) fn can_replace(&self, other: &Routes) -> bool {
        (self.number, self.wiring) == (other.number, other.wiring)
    }

    /// they were made for a network with this wiring
    pub(super) fn is_for(&self, wiring: u64) -> bool {
        self.wiring == wiring
    }

    /// how many the network has
    fn switches(&self) -> usize {
        self.table.next_hops.len()
    }

    /// the ports at which packets for the hosts of `to`, another switch, may leave. none: there is
    /// no route
    #[inline(always)]
    pub fn next_hops(&self, to: SwitchId) -> &[u32] {
        let Table {
            next_hops, ports, ..
        } = &*self.table;
        match next_hops.get(to.0 as usize) {
            Some((port, 1)) => std::slice::from_ref(port),
            Some((first, count)) => &ports[*first as usize..][..*count as usize],
            None => &[],
        }
    }

    /// other next hops to `to`, a switch of the network. a port that is there twice gets two
    /// shares of the packets (WCMP: Zhou et al., EuroSys 2014)
    pub fn set_next_hops(&mut self, to: SwitchId, ports: &[u32]) {
        let table = Arc::make_mut(&mut self.table);
        table.next_hops[to.0 as usize] = match ports {
            [] => (0, 0),
            [port] => (*port, 1),
            _ => table.add(ports),
        };
    }

    /// asked twice for a packet, it says the same
    pub(super) fn is_by_hash(&self) -> bool {
        self.multipath == Multipath::Ecmp
    }

    /// the port `packet` leaves at. none if there is no route. `turn`: the last pick under
    /// `Multipath::RoundRobin`
    #[inline(always)]
    pub(super) fn after<'a>(
        &self,
        (src, dst): (Address, Address),
        entropy: &mut u32,
        turn: impl FnOnce() -> &'a mut u16,
    ) -> Option<u32> {
        if dst.switch().0 == self.number {
            return Some(dst.port());
        }
        let (first, count) = *self.table.next_hops.get(dst.switch().0 as usize)?;
        if count < 2 {
            return (count == 1).then_some(first);
        }
        let pick = match self.multipath {
            Multipath::Ecmp => self.draw((src, dst), *entropy, count),
            Multipath::SourceRouting => {
                let (pick, path) = self.follow(dst.switch().0, *entropy);
                *entropy = path;
                pick as u32
            }
            Multipath::RoundRobin => {
                let turn = turn();
                *turn = (u32::from(*turn) + 1).checked_rem(count).unwrap_or(0) as u16;
                (*turn).into()
            }
        };
        self.table.ports.get((first + pick) as usize).copied()
    }

    /// the port that a message leaves at of which `after` knows none: one for what is at the far end
    /// of a port, or for a switch without hosts
    #[cold]
    pub(super) fn to_other(
        &self,
        (src, dst): (Address, Address),
        entropy: u32,
        directory: &Directory,
    ) -> Option<u32> {
        if dst.is_link_local() {
            return Some(dst.port());
        }
        if !dst.is_own() {
            return None;
        }
        let ports = directory.next_hops_to(self.switch(), dst.switch());
        let pick = self.draw((src, dst), entropy, ports.len() as u32);
        ports.get(pick as usize).copied()
    }

    /// one of `count`, by the hash of a flow
    #[inline(always)]
    pub(super) fn draw(&self, (src, dst): (Address, Address), entropy: u32, count: u32) -> u32 {
        let address = |host: Address| u64::from(host.switch().0) << 32 | u64::from(host.port());
        let hash = (self.seed).hash(&[address(src), address(dst), entropy.into()]);
        ((u128::from(hash) * u128::from(count)) >> 64) as u32
    }

    /// the port that path `path` to switch `to` leaves at under source routing, and its
    /// number from there on
    pub(super) fn step(&self, to: u32, path: u32) -> Option<(u32, u32)> {
        let ports = self.next_hops(SwitchId(to));
        let (pick, path) = match ports.len() {
            0 | 1 => (0, path),
            _ => self.follow(to, path),
        };
        Some((*ports.get(pick)?, path))
    }

    /// which next hop toward `to` path `path` takes, and its number from there on
    fn follow(&self, to: u32, path: u32) -> (usize, u32) {
        let (first, count) = self.table.next_hops[to as usize];
        let through = &self.table.through[first as usize..][..count as usize];
        let all = through[through.len() - 1];
        if all == 0 {
            return ((path % count) as usize, path / count);
        }
        let path = path % all;
        let pick = through.partition_point(|through| *through <= path);
        let before = pick.checked_sub(1).map_or(0, |before| through[before]);
        (pick, path - before)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a program that changes them all the time takes no more memory for it
    #[test]
    fn next_hops_that_change_leave_nothing_behind() {
        let mut builder = TableBuilder::new(4);
        for to in 1..4 {
            builder.set(to, vec![(0, 1), (1, 2)]);
        }
        let mut routes = Routes::new((0, 0), Multipath::Ecmp, 0, Arc::new(builder.done(0)));
        let sets: [&[u32]; 5] = [&[5, 6], &[7], &[], &[8, 8, 9], &[6]];
        for change in 0..10_000 {
            let set = sets[change % 5];
            routes.set_next_hops(SwitchId(1), set);
            routes.set_next_hops(SwitchId(2), &[1, 0]);
            assert_eq!(routes.next_hops(SwitchId(1)), set);
            assert_eq!(routes.next_hops(SwitchId(2)), [1, 0]);
            assert_eq!(routes.next_hops(SwitchId(3)), [0, 1]);
            // the paths by way of the ports of a set that is as it was
            assert_eq!(routes.follow(3, 2), (1, 1));
        }
        assert!(routes.table.ports.capacity() < 200);
    }
}
