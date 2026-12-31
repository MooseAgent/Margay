//! the fat tree of Al-Fares, Loukissas and Vahdat (SIGCOMM 2008): switches of `k` ports in
//! three tiers

use super::app::Application;
use super::directory::HostId;
use super::host::Transport;
use super::network::{Network, NetworkError};
use super::packet::SwitchId;
use super::port::{Link, Queue};
use super::program::Program;
use crate::kernel::Duration;

/// what the fabric is made of. `build` adds it to a network
#[derive(Clone, Copy, Debug)]
pub struct FatTree<'a> {
    /// even. there are `k` pods of `k / 2` edge and `k / 2` aggregation switches
    pub k: u32,
    /// `k / 2` in the paper, which makes `k^3 / 4` hosts. more of them oversubscribe the
    /// `k / 2` links that an edge switch has upward
    pub hosts_per_edge: u32,
    /// of every switch
    pub latency: Duration,
    pub host_link: Link,
    /// between two switches
    pub fabric_link: Link,
    /// of every port of a switch
    pub switch_queues: &'a [Queue],
    /// of every port of a host
    pub host_queues: &'a [Queue],
}

/// what `FatTree::build` has added, pod by pod
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct FatTreeIds {
    /// edge switch by edge switch
    pub hosts: Vec<HostId>,
    pub edges: Vec<SwitchId>,
    pub aggregations: Vec<SwitchId>,
    /// port `p` of a core switch leads to pod `p`: to the first aggregation switch there
    /// from the first `k / 2` core switches, to the second from the next
    pub cores: Vec<SwitchId>,
}

impl FatTree<'_> {
    /// `host` makes the transport and the application of each host from its number
    pub fn build<T: Transport, A: Application<S::Message>, S: Program<T::Header>>(
        &self,
        network: &mut Network<T, A, S>,
        mut host: impl FnMut(u32) -> (T, A),
    ) -> Result<FatTreeIds, NetworkError> {
        let k = self.k;
        if k == 0 || !k.is_multiple_of(2) {
            return Err(NetworkError::FatTree(k));
        }
        let half = k / 2;
        let queues = (self.switch_queues, self.host_queues);
        let cores: Vec<_> = (0..half * half)
            .map(|_| network.switch(self.latency))
            .collect();
        let (mut hosts, mut edges, mut aggregations) = (Vec::new(), Vec::new(), Vec::new());
        for _pod in 0..k {
            let above = aggregations.len();
            aggregations.extend((0..half).map(|_| network.switch(self.latency)));
            let above = &aggregations[above..];
            for _edge in 0..half {
                let edge = network.switch(self.latency);
                edges.push(edge);
                for up in above {
                    network.link(edge, *up, self.fabric_link, self.switch_queues)?;
                }
                for _ in 0..self.hosts_per_edge {
                    let (transport, app) = host(hosts.len() as u32);
                    hosts.push(network.host(edge, self.host_link, queues, transport, app)?);
                }
            }
            for (up, cores) in above.iter().zip(cores.chunks(half as usize)) {
                for core in cores {
                    network.link(*up, *core, self.fabric_link, self.switch_queues)?;
                }
            }
        }
        Ok(FatTreeIds {
            hosts,
            edges,
            aggregations,
            cores,
        })
    }
}
