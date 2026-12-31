//! a torus: a grid of switches whose rows close to rings, with hosts at every switch. so chips with a
//! switch inside are wired to each other, as in a pod of Google's TPUs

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
pub struct Torus<'a> {
    /// switches along each dimension, 2 at least
    pub shape: &'a [u32],
    pub hosts_per_switch: u32,
    /// from a host to its switch. `Flow::port` picks one
    pub links_per_host: u32,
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

/// what `Torus::build` has added. ports of a switch: dimension by dimension to the switch before and
/// to the switch after, the other way round for the first of a ring, then to its hosts
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct TorusIds {
    /// switch by switch
    pub hosts: Vec<HostId>,
    /// the coordinate along the last dimension changes fastest
    pub switches: Vec<SwitchId>,
}

impl Torus<'_> {
    /// `host` makes the transport and the application of each host from its number
    pub fn build<T: Transport, A: Application<S::Message>, S: Program<T::Header>>(
        &self,
        network: &mut Network<T, A, S>,
        mut host: impl FnMut(u32) -> (T, A),
    ) -> Result<TorusIds, NetworkError> {
        if let Some(size) = self.shape.iter().find(|size| **size < 2) {
            return Err(NetworkError::Torus(*size));
        }
        let mut sizes = self.shape.iter();
        let count = sizes.try_fold(1u32, |count, size| count.checked_mul(*size));
        let count = count.ok_or(NetworkError::TooMany(usize::MAX))?;
        let switches: Vec<_> = (0..count).map(|_| network.switch(self.latency)).collect();
        let mut stride = count;
        for size in self.shape {
            let above = stride;
            stride /= size;
            for at in 0..count {
                let next = at - at % above + (at + stride) % above;
                let ends = [at, next].map(|end| switches[end as usize]);
                network.link(ends[0], ends[1], self.fabric_link, self.switch_queues)?;
            }
        }
        let queues = (self.switch_queues, self.host_queues);
        let mut hosts = Vec::new();
        for switch in &switches {
            for _ in 0..self.hosts_per_switch {
                let (transport, app) = host(hosts.len() as u32);
                let id = network.unattached_host(transport, app);
                for _ in 0..self.links_per_host {
                    network.attach(id, *switch, self.host_link, queues)?;
                }
                hosts.push(id);
            }
        }
        Ok(TorusIds { hosts, switches })
    }
}
