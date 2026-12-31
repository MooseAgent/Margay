//! two tiers: every leaf switch has a link to every spine switch, and hosts attach to the
//! leaves. several planes are that many such fabrics side by side, each host with a port on
//! every one, as the multi-plane networks of the MRC paper (arXiv 2605.04333)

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
pub struct LeafSpine<'a> {
    pub leaves: u32,
    pub spines: u32,
    pub hosts_per_leaf: u32,
    /// each has the leaves and spines above
    pub planes: u32,
    /// of every switch
    pub latency: Duration,
    pub host_link: Link,
    /// between a leaf and a spine
    pub fabric_link: Link,
    /// of every port of a switch
    pub switch_queues: &'a [Queue],
    /// of every port of a host
    pub host_queues: &'a [Queue],
}

/// what `LeafSpine::build` has added. ports of a leaf: to each spine in order, then to its
/// hosts. ports of a spine: to each leaf in order. port `p` of a host is on plane `p`, at the
/// leaf of its number there
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct LeafSpineIds {
    /// leaf by leaf
    pub hosts: Vec<HostId>,
    /// plane by plane, as are the spines
    pub leaves: Vec<SwitchId>,
    pub spines: Vec<SwitchId>,
}

impl LeafSpine<'_> {
    /// `host` makes the transport and the application of each host from its number
    pub fn build<T: Transport, A: Application<S::Message>, S: Program<T::Header>>(
        &self,
        network: &mut Network<T, A, S>,
        mut host: impl FnMut(u32) -> (T, A),
    ) -> Result<LeafSpineIds, NetworkError> {
        let queues = (self.switch_queues, self.host_queues);
        let mut hosts = Vec::new();
        let (mut leaves, mut spines) = (Vec::new(), Vec::new());
        for plane in 0..self.planes {
            let above = spines.len();
            spines.extend((0..self.spines).map(|_| network.switch(self.latency)));
            for at in 0..self.leaves {
                let leaf = network.switch(self.latency);
                leaves.push(leaf);
                for spine in &spines[above..] {
                    network.link(leaf, *spine, self.fabric_link, self.switch_queues)?;
                }
                for number in at * self.hosts_per_leaf..(at + 1) * self.hosts_per_leaf {
                    if plane > 0 {
                        network.attach(hosts[number as usize], leaf, self.host_link, queues)?;
                        continue;
                    }
                    let (transport, app) = host(number);
                    hosts.push(network.host(leaf, self.host_link, queues, transport, app)?);
                }
            }
        }
        Ok(LeafSpineIds {
            hosts,
            leaves,
            spines,
        })
    }
}
