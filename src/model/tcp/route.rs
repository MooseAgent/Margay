//! the way that the segments of a connection take, by its host's `PathSelection`

use super::{Config, CongestionControl, Header, Tcp, Timer};
use crate::kernel::{Duration, Time};
use crate::model::directory::{Directory, HostId};
use crate::model::host::{Flow, Nic, resolve};
use crate::model::packet::{Address, Packet};
use crate::model::paths::{self, Endpoint, Fate, Feedback, Outgoing, PathSelection, Route};
use std::marker::PhantomData;

/// what a sender has of its host
pub(super) struct Host<'a, N, P> {
    pub nic: &'a mut N,
    pub paths: &'a mut P,
}

#[derive(Clone)]
pub(super) struct Connection<P: PathSelection> {
    /// what the path selection keeps of it
    pub kept: P::Connection,
    /// of the last segment, without `rerouted`
    entropy: u32,
    /// by `paths::Path::index`, the path it uses and since when, and those before that
    path: (Time, u16),
    before: Vec<(Time, u16)>,
    /// `Config::protective_reroute`: times it has moved on
    rerouted: u32,
}

/// what the path selection may do, in a call about a flow or about none
pub(super) struct HostEndpoint<'a, N, C> {
    nic: &'a mut N,
    config: &'a Config,
    /// its id, and whether it has something to send
    flow: Option<(u32, bool)>,
    congestion: PhantomData<fn() -> C>,
}

/// paths that a connection remembers, for news of segments from before it moved
const REMEMBERED: usize = 16;

impl<C: CongestionControl, P: PathSelection, N: Nic<Tcp<C, P>>> Endpoint<P>
    for HostEndpoint<'_, N, C>
{
    fn now(&self) -> Time {
        self.nic.now()
    }

    fn host(&self) -> HostId {
        self.nic.host()
    }

    fn directory(&self) -> &Directory {
        self.nic.directory()
    }

    fn has_data(&self) -> bool {
        self.flow.is_some_and(|(_, has_data)| has_data)
    }

    fn probe(&mut self, port: u32, to: HostId, path: paths::Path) -> Time {
        let sent = self.nic.now();
        let probe = paths::Header::Probe(paths::Probe {
            path: path.index,
            port: port as u8,
            sent,
            connection: self.flow.map(|(flow, _)| flow),
            marked: None,
        });
        let (bytes, class) = (self.config.header_size, self.config.class);
        self.send((port, to), path, (bytes, class), probe);
        sent
    }

    fn send_message(
        &mut self,
        port: u32,
        to: HostId,
        path: paths::Path,
        bytes: u32,
        message: P::Message,
    ) {
        let message = paths::Header::Message(message);
        self.send((port, to), path, (bytes, self.config.ack_class), message);
    }

    fn timer(&mut self, delay: Duration, timer: P::Timer) {
        let timer = match self.flow {
            Some((flow, _)) => Timer::Flow { flow, timer },
            None => Timer::Paths(timer),
        };
        self.nic.timer(delay, timer);
    }
}

impl<'a, C: CongestionControl, N> HostEndpoint<'a, N, C> {
    pub fn new(
        nic: &'a mut N,
        config: &'a Config,
        flow: Option<(u32, bool)>,
    ) -> HostEndpoint<'a, N, C> {
        HostEndpoint {
            nic,
            config,
            flow,
            congestion: PhantomData,
        }
    }

    fn send<P: PathSelection>(
        &mut self,
        (port, to): (u32, HostId),
        path: paths::Path,
        (bytes, class): (u32, u8),
        header: paths::Header<P::Message>,
    ) where
        N: Nic<Tcp<C, P>>,
    {
        let dst = resolve(self.nic, port, to);
        let packet = Packet {
            entropy: path.entropy,
            class,
            ecn: header.ecn(),
            ..Packet::new(dst, self.nic.address(port), bytes, Header::Paths(header))
        };
        self.nic.send(port, packet);
    }
}

impl<P: PathSelection> Connection<P> {
    pub fn new<C: CongestionControl>(
        flow: &Flow,
        dst: Address,
        config: &Config,
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) -> Connection<P> {
        let route = Route {
            host: flow.dst,
            port: 0,
            from: host.nic.address(0),
            to: dst,
            flow: flow.id,
        };
        let mut endpoint = HostEndpoint::new(host.nic, config, Some((flow.id, true)));
        Connection::from(flow.id, host.paths.connect(route, &mut endpoint))
    }

    /// of the flow with this id
    pub fn from(id: u32, kept: P::Connection) -> Connection<P> {
        Connection {
            kept,
            entropy: id,
            path: (Time::ZERO, 0),
            before: Vec::new(),
            rerouted: 0,
        }
    }

    /// the entropy value of a packet of `flow` that leaves now
    #[inline(always)]
    pub fn next<C: CongestionControl>(
        &mut self,
        packet: Outgoing,
        config: &Config,
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) -> u32 {
        if !P::CHANGES_PATHS {
            return self.entropy.wrapping_add(self.rerouted);
        }
        let now = host.nic.now();
        let mut endpoint = HostEndpoint::new(host.nic, config, Some((packet.flow, true)));
        // without a path it goes as the packet before it
        if let Some(path) = host.paths.next(&mut self.kept, packet, &mut endpoint) {
            self.entropy = path.entropy;
            if path.index != self.path.1 {
                self.leave(now, path.index);
            }
        }
        self.entropy.wrapping_add(self.rerouted)
    }

    #[cold]
    fn leave(&mut self, now: Time, path: u16) {
        if self.before.len() == REMEMBERED {
            self.before.remove(0);
        }
        let left = std::mem::replace(&mut self.path, (now, path));
        self.before.push(left);
    }

    /// the path of a segment that left at `at`
    fn of(&self, at: Time) -> u16 {
        let before = || self.before.iter().rev().find(|(since, _)| *since <= at);
        match self.path {
            (since, path) if at >= since => path,
            (_, path) => before().map_or(path, |(_, path)| *path),
        }
    }

    /// `bytes` have had this `fate`, as a segment shows that left at `at`
    #[inline(always)]
    pub fn feedback<C: CongestionControl>(
        &mut self,
        (fate, bytes): (Fate, u64),
        (at, rtt): (Time, Option<Duration>),
        (config, flow): (&Config, u32),
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) {
        if !P::CHANGES_PATHS {
            return;
        }
        let path = self.of(at);
        let feedback = Feedback {
            path,
            fate,
            bytes,
            rtt,
        };
        let mut endpoint = HostEndpoint::new(host.nic, config, Some((flow, true)));
        host.paths.feedback(&mut self.kept, feedback, &mut endpoint);
    }

    /// DCTCP has counted the marks of a window of data
    pub fn round<C: CongestionControl>(
        &mut self,
        marks: (u64, u64),
        (config, flow): (&Config, u32),
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) {
        let mut endpoint = HostEndpoint::new(host.nic, config, Some((flow, true)));
        host.paths.round(&mut self.kept, marks, &mut endpoint);
    }

    /// an RTO has expired
    pub fn timeout<C: CongestionControl>(
        &mut self,
        (config, flow): (&Config, u32),
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) {
        self.rerouted += u32::from(config.protective_reroute);
        let mut endpoint = HostEndpoint::new(host.nic, config, Some((flow, true)));
        host.paths.timeout(&mut self.kept, &mut endpoint);
    }
}
