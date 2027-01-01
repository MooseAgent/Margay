//! what every host knows of the network: where each host attaches, and how many
//! shortest paths lead from one switch with hosts to another

use super::packet::{Address, SwitchId};
use super::routes::Multipath;
use std::sync::OnceLock;

/// a host, in the order hosts were added
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct HostId(pub u32);

/// an optical circuit switch, in the order they were added
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct OcsId(pub u32);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[non_exhaustive]
pub enum DeviceId {
    Host(HostId),
    Switch(SwitchId),
    Ocs(OcsId),
}

/// of a message
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Destination {
    /// whatever is at the far end of a port of the sender
    Port(u32),
    Device(DeviceId),
}

/// of a message, as its receiver sees it
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Source {
    /// it came in at this port
    pub port: u32,
    pub device: DeviceId,
}

impl From<HostId> for DeviceId {
    fn from(host: HostId) -> DeviceId {
        DeviceId::Host(host)
    }
}

impl From<SwitchId> for DeviceId {
    fn from(switch: SwitchId) -> DeviceId {
        DeviceId::Switch(switch)
    }
}

impl From<OcsId> for DeviceId {
    fn from(ocs: OcsId) -> DeviceId {
        DeviceId::Ocs(ocs)
    }
}

impl<D: Into<DeviceId>> From<D> for Destination {
    fn from(device: D) -> Destination {
        Destination::Device(device.into())
    }
}

/// a port of the sender
impl From<u32> for Destination {
    fn from(port: u32) -> Destination {
        Destination::Port(port)
    }
}

/// made by `Network::build`, the same for every host
#[derive(Clone, Debug, Default)]
pub struct Directory {
    /// addresses of host `h`, by port: `addresses[first[h]..first[h + 1]]`
    first: Vec<u32>,
    addresses: Vec<Address>,
    /// host at port `p` of switch `s`, `u32::MAX` for none: `hosts[ports[s] + p]`. a host on an
    /// optical circuit switch is at the one port of a number after those of the switches
    ports: Vec<u32>,
    hosts: Vec<u32>,
    /// beside `hosts`, the place of the port among those that its host has on the same network
    places: Vec<u32>,
    /// by host, the network that all its ports are on, `u32::MAX` for several
    networks: Vec<u32>,
    /// per switch: its number among the switches hosts attach to, `u32::MAX` for none
    edge: Vec<u32>,
    edges: u32,
    /// shortest paths from edge switch `a` to edge switch `b`: `paths[a * edges + b]`.
    /// 16 MiB at 2,048 such switches
    paths: Vec<u32>,
    multipath: Multipath,
    /// per optical circuit switch, the addresses of its management ports
    ocs: Vec<Vec<Address>>,
    wiring: Wiring,
}

/// what is wired to what, for messages: few have need of it
#[derive(Clone, Debug, Default)]
pub(super) struct Wiring {
    /// by switch and port: the switch at the far end, over a circuit too
    pub neighbors: Vec<Vec<Option<u32>>>,
    /// by switch, or such a number: the network it is part of
    pub planes: Vec<u32>,
    /// by switch, once asked for: how many hops each switch is from there
    hops: Vec<OnceLock<Vec<u32>>>,
}

impl Wiring {
    pub(super) fn new(neighbors: Vec<Vec<Option<u32>>>, planes: Vec<u32>) -> Wiring {
        Wiring {
            hops: vec![OnceLock::new(); neighbors.len()],
            neighbors,
            planes,
        }
    }

    /// how far each switch is from `to`
    fn hops(&self, to: u32) -> &[u32] {
        self.hops[to as usize].get_or_init(|| {
            let mut hops = vec![u32::MAX; self.neighbors.len()];
            hops[to as usize] = 0;
            let mut reached = vec![to];
            let mut next = 0;
            while let Some(switch) = reached.get(next).map(|switch| *switch as usize) {
                next += 1;
                for neighbor in self.neighbors[switch].iter().flatten() {
                    if hops[*neighbor as usize] == u32::MAX {
                        hops[*neighbor as usize] = hops[switch] + 1;
                        reached.push(*neighbor);
                    }
                }
            }
            hops
        })
    }
}

impl Directory {
    /// `hosts`: the addresses of each, by port. `ports`: per switch, how many it has
    pub(super) fn new(hosts: &[Vec<Address>], ports: &[u32], multipath: Multipath) -> Directory {
        let mut directory = Directory {
            first: vec![0],
            edge: vec![u32::MAX; ports.len()],
            multipath,
            ..Directory::default()
        };
        for count in ports {
            directory.ports.push(directory.hosts.len() as u32);
            directory.hosts.extend((0..*count).map(|_| u32::MAX));
        }
        for (host, addresses) in (0..).zip(hosts) {
            for address in addresses {
                let Some(edge) = directory.edge.get_mut(address.switch().0 as usize) else {
                    // these come in order
                    directory.ports.push(directory.hosts.len() as u32);
                    directory.hosts.push(host);
                    continue;
                };
                let at = directory.ports[address.switch().0 as usize] + address.port();
                directory.hosts[at as usize] = host;
                if *edge == u32::MAX {
                    *edge = directory.edges;
                    directory.edges += 1;
                }
            }
            directory.addresses.extend(addresses);
            directory.first.push(directory.addresses.len() as u32);
        }
        directory.paths = vec![0; (directory.edges as usize).pow(2)];
        directory
    }

    pub(super) fn wired(self, wiring: Wiring, ocs: Vec<Vec<Address>>) -> Directory {
        let mut directory = Directory {
            places: vec![0; self.hosts.len()],
            wiring,
            ocs,
            ..self
        };
        for host in (0..directory.first.len() as u32 - 1).map(HostId) {
            let plane = |address: &Address| directory.plane(address.switch());
            let planes: Vec<_> = directory.addresses(host).iter().map(plane).collect();
            let is_one = planes.iter().all(|plane| *plane == planes[0]);
            let network = planes.first().copied().flatten().filter(|_| is_one);
            for (port, plane) in planes.iter().enumerate() {
                let place = planes[..port].iter().filter(|before| *before == plane);
                let place = place.count() as u32;
                let at = directory.at(directory.addresses(host)[port]);
                directory.places[at.expect("a port of the network")] = place;
            }
            directory.networks.push(network.unwrap_or(u32::MAX));
        }
        directory
    }

    /// the place of a port of a switch in `hosts`
    #[inline(always)]
    fn at(&self, address: Address) -> Option<usize> {
        let first = self.ports.get(address.switch().0 as usize)?;
        let end = (self.ports.get(address.switch().0 as usize + 1))
            .map_or(self.hosts.len(), |end| *end as usize);
        let at = (*first as usize).checked_add(address.port() as usize)?;
        (at < end).then_some(at)
    }

    /// the port of `from` that leads to `to`, and where that attaches. one at a switch if there is
    /// such a port, as a circuit may lead elsewhere
    pub(super) fn port_to(&self, from: HostId, to: DeviceId) -> Option<(u32, Address)> {
        let ways = || {
            let ports = (0..).zip(self.addresses(from));
            ports.filter_map(|(port, here)| {
                let there = self.attachment(here.switch(), to)?;
                Some((here.switch(), (port, there)))
            })
        };
        let is_switch = |switch: SwitchId| (switch.0 as usize) < self.edge.len();
        let way = ways().find(|(switch, _)| is_switch(*switch));
        way.or_else(|| ways().next()).map(|(_, way)| way)
    }

    /// the network that a switch is part of
    fn plane(&self, switch: SwitchId) -> Option<u32> {
        self.wiring.planes.get(switch.0 as usize).copied()
    }

    /// where `to` attaches on the network that switch `here` is part of
    pub(super) fn attachment(&self, here: SwitchId, to: DeviceId) -> Option<Address> {
        let plane = |switch| self.plane(switch);
        let there = match to {
            DeviceId::Host(host) => self.addresses(host),
            DeviceId::Switch(switch) => {
                return (plane(switch)? == plane(here)?).then_some(Address::of(switch));
            }
            DeviceId::Ocs(ocs) => self.ocs.get(ocs.0 as usize)?,
        };
        let mut there = there.iter().copied();
        there.find(|there| plane(there.switch()) == plane(here))
    }

    /// what is at `address`: the sender of a message
    pub(super) fn device(&self, address: Address) -> DeviceId {
        match self.host(address) {
            Some(host) => host.into(),
            None => address.switch().into(),
        }
    }

    /// the ports of `here` on the shortest paths to switch `to`, to which no hosts attach. none if
    /// some do
    pub(super) fn next_hops_to(&self, here: SwitchId, to: SwitchId) -> Vec<u32> {
        let (here, to) = (here.0 as usize, to.0);
        if self.edge.get(to as usize) != Some(&u32::MAX) {
            return Vec::new();
        }
        let hops = self.wiring.hops(to);
        let ports = (0..).zip(&self.wiring.neighbors[here]);
        let nearer = |neighbor: u32| hops[neighbor as usize].checked_add(1) == Some(hops[here]);
        let ports = ports.filter(|(_, neighbor)| neighbor.is_some_and(nearer));
        ports.map(|(port, _)| port).collect()
    }

    /// `from[s]`: shortest paths from switch `s` to switch `to`, where hosts attach
    pub(super) fn set_paths(&mut self, to: u32, from: &[u32]) {
        // none are counted to a host on a circuit switch
        let Some(b) = self.edge.get(to as usize) else {
            return;
        };
        for (a, count) in self.edge.iter().zip(from) {
            if *a != u32::MAX {
                self.paths[*a as usize * self.edges as usize + *b as usize] = *count;
            }
        }
    }

    /// how every switch picks a next hop: what an entropy value means
    pub fn multipath(&self) -> Multipath {
        self.multipath
    }

    /// where each port of `host` attaches, by port. empty for a host that is not there
    pub fn addresses(&self, host: HostId) -> &[Address] {
        let ends = (self.first.get(host.0 as usize)).zip(self.first.get(host.0 as usize + 1));
        ends.map_or(&[], |(first, end)| {
            &self.addresses[*first as usize..*end as usize]
        })
    }

    /// where port `port` of `host` attaches
    pub fn address(&self, host: HostId, port: u32) -> Option<Address> {
        self.addresses(host).get(port as usize).copied()
    }

    /// where `to` attaches on the network that `here` is on, if it does. if both hosts have several
    /// ports there, the first leads to the first, and so on
    pub fn remote_address(&self, here: Address, to: HostId) -> Option<Address> {
        let plane = self.plane(here.switch())?;
        let place = self.at(here).map_or(0, |at| self.places[at]) as usize;
        let addresses = self.addresses(to);
        if self.networks.get(to.0 as usize) == Some(&plane) {
            return Some(addresses[place % addresses.len()]);
        }
        let is_here = |address: &&Address| self.plane(address.switch()) == Some(plane);
        let count = addresses.iter().filter(is_here).count();
        let mut there = addresses.iter().filter(is_here);
        there.nth(place.checked_rem(count)?).copied()
    }

    /// the ports of `from` that lead to `to`: those with a path between switches if there are
    /// any, and else those on the same network, as over circuits
    pub fn ports(&self, from: HostId, to: HostId) -> impl Iterator<Item = u32> {
        let leads = move || {
            let here = (0..).zip(self.addresses(from));
            here.filter_map(move |(port, here)| {
                let there = self.remote_address(*here, to)?;
                Some((port, self.paths(*here, there) > 0))
            })
        };
        let known = leads().any(|(_, leads)| leads);
        let ports = leads().filter(move |(_, leads)| *leads || !known);
        ports.map(|(port, _)| port)
    }

    /// a switch has the port that `address` names
    pub fn has_port(&self, address: Address) -> bool {
        !self.is_fiber(address) && self.at(address).is_some()
    }

    /// the switch at the far end of a port of `switch`, over a circuit too
    pub fn neighbor(&self, switch: SwitchId, port: u32) -> Option<SwitchId> {
        let ports = self.wiring.neighbors.get(switch.0 as usize)?;
        (*ports.get(port as usize)?).map(SwitchId)
    }

    /// the host that attaches at `address`
    pub fn host(&self, address: Address) -> Option<HostId> {
        let host = self.hosts[self.at(address)?];
        (host != u32::MAX).then_some(HostId(host))
    }

    /// a host's place on an optical circuit switch, and not at a switch
    pub(super) fn is_fiber(&self, address: Address) -> bool {
        address.switch().0 as usize >= self.edge.len()
    }

    /// the switches that hosts attach to
    pub fn racks(&self) -> impl Iterator<Item = SwitchId> {
        let racks = (0..).zip(&self.edge);
        racks
            .filter(|(_, edge)| **edge != u32::MAX)
            .map(|(switch, _)| SwitchId(switch))
    }

    /// the hosts that attach at `switch`, by port
    pub fn hosts_at(&self, switch: SwitchId) -> impl Iterator<Item = HostId> {
        let first = self.ports.get(switch.0 as usize).copied().unwrap_or(0) as usize;
        let end = self.ports.get(switch.0 as usize + 1);
        let end = end.map_or(self.hosts.len(), |end| *end as usize);
        let hosts = self.hosts[first.min(end)..end].iter();
        hosts
            .filter(|host| **host != u32::MAX)
            .map(|host| HostId(*host))
    }

    /// shortest paths from the switch of `from` to the switch of `to`, `u32::MAX` if more.
    /// 0 if there is none, or if no host attaches at one of the two
    pub fn paths(&self, from: Address, to: Address) -> u32 {
        let edge = |address: Address| {
            (self.edge.get(address.switch().0 as usize)).filter(|edge| **edge != u32::MAX)
        };
        let (Some(a), Some(b)) = (edge(from), edge(to)) else {
            return 0;
        };
        self.paths[*a as usize * self.edges as usize + *b as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(switch: u32, port: u32) -> Address {
        Address::new(SwitchId(switch), port)
    }

    /// three switches of 2, 3 and 1 ports. hosts at switch 0 and switch 1, one of them
    /// on both
    #[test]
    fn hosts_addresses_and_paths_are_found() {
        let hosts = [vec![at(0, 1)], vec![at(1, 0), at(0, 0)], vec![at(1, 2)]];
        let mut directory = Directory::new(&hosts, &[2, 3, 1], Multipath::Ecmp);
        directory.set_paths(0, &[1, 4, 9]);
        directory.set_paths(1, &[5, 1, 9]);
        assert_eq!(directory.addresses(HostId(1)), [at(1, 0), at(0, 0)]);
        assert_eq!(directory.address(HostId(2), 0), Some(at(1, 2)));
        assert_eq!(directory.address(HostId(2), 1), None);
        assert!(directory.addresses(HostId(3)).is_empty());
        assert_eq!(directory.host(at(0, 0)), Some(HostId(1)));
        assert_eq!(directory.host(at(1, 2)), Some(HostId(2)));
        for nobody in [at(1, 1), at(0, 2), at(2, 0), at(3, 0), at(1, 3)] {
            assert_eq!(directory.host(nobody), None);
        }
        let there = |switch| directory.hosts_at(SwitchId(switch)).collect::<Vec<_>>();
        assert_eq!(there(0), [HostId(1), HostId(0)]);
        assert_eq!(there(1), [HostId(1), HostId(2)]);
        assert_eq!(there(2), []);
        assert_eq!(directory.paths(at(1, 0), at(0, 1)), 4);
        assert_eq!(directory.paths(at(0, 0), at(1, 2)), 5);
        assert_eq!(directory.paths(at(0, 0), at(0, 1)), 1);
        assert_eq!(directory.paths(at(2, 0), at(0, 0)), 0);
    }

    /// hosts 0 and 1 share switch 0, hosts 2 and 3 switch 1, and all switch 2
    #[test]
    fn a_port_that_leads_nowhere_is_left_out() {
        let hosts =
            |shared| [0, 1, 2, 3].map(|host| vec![at(host / 2, host % 2), at(shared, host)]);
        let ports = |directory: &Directory, from, to| -> Vec<u32> {
            directory.ports(HostId(from), HostId(to)).collect()
        };
        let directory = Directory::new(&hosts(2), &[2, 2, 4], Multipath::Ecmp);
        let mut directory = directory.wired(Wiring::new(Vec::new(), vec![0, 1, 2]), Vec::new());
        // no path is known yet
        assert_eq!(ports(&directory, 0, 1), [0, 1]);
        assert_eq!(ports(&directory, 0, 2), [1]);
        directory.set_paths(0, &[1, 0, 0]);
        directory.set_paths(1, &[0, 1, 0]);
        directory.set_paths(2, &[0, 0, 1]);
        assert_eq!(ports(&directory, 0, 1), [0, 1]);
        assert_eq!(ports(&directory, 0, 2), [1]);
        assert_eq!(ports(&directory, 3, 1), [1]);
    }
}
