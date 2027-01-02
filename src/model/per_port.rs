//! a transport for each port of a host, as NICs side by side have one each. so one that knows port
//! 0 alone works at every port, and what it keeps for a link, as the pull queue of NDP, it keeps for
//! each

use super::app::ReceivedFlow;
use super::classes::Classes;
use super::directory::{Directory, HostId};
use super::host::{Flow, Nic, Transport, ports_to};
use super::packet::{Address, Packet};
use super::port::Admission;
use super::program::Signal;
use crate::kernel::{Duration, Time};

/// a flow leaves at `Flow::port`. one that names none takes a port that leads to its destination, by
/// its id if there are several. where two hosts have several ports in one network the first of one
/// sends to the first of the other, and so on, and what one has more sends nothing to the other
#[derive(Clone)]
pub struct PerPort<T> {
    transports: Vec<T>,
}

/// the host as the transport of one port sees it: that port is its port 0, and its only one
struct OnePort<'a, N> {
    nic: &'a mut N,
    port: u32,
}

impl<T> PerPort<T> {
    /// by number of the port
    pub fn new(transports: impl IntoIterator<Item = T>) -> PerPort<T> {
        PerPort {
            transports: transports.into_iter().collect(),
        }
    }

    /// that of one port, if there is one
    pub fn at(&self, port: u32) -> Option<&T> {
        self.transports.get(port as usize)
    }

    /// a transport tells hosts apart and not their ports, so each has one port to talk to at a host
    fn port_for<N: Nic<Self>>(flow: &Flow, nic: &N) -> u32
    where
        T: Transport,
    {
        let is_pair = |port: &u32| {
            let there = nic.remote_address(*port, flow.dst);
            let back = there.and_then(|there| nic.directory().remote_address(there, nic.host()));
            back == Some(nic.address(*port))
        };
        let port = match flow.port {
            Some(port) => Some(port).filter(is_pair),
            None => {
                let mut ports = ports_to(nic, flow.dst);
                ports.retain(is_pair);
                let place = (flow.id as usize).checked_rem(ports.len());
                place.map(|place| ports[place])
            }
        };
        port.unwrap_or_else(|| {
            panic!(
                "flow {} from host {} to host {}, which has no port for it",
                flow.id,
                nic.host().0,
                flow.dst.0
            )
        })
    }

    fn parts<'a, N>(&'a mut self, port: u32, nic: &'a mut N) -> (&'a mut T, OnePort<'a, N>) {
        let transport = self.transports.get_mut(port as usize);
        let transport = transport.unwrap_or_else(|| panic!("no transport for port {port}"));
        (transport, OnePort { nic, port })
    }
}

impl<T: Transport> Transport for PerPort<T> {
    type Header = T::Header;
    /// with the number of the port
    type Timer = (u32, T::Timer);
    type Record = T::Record;

    const NEEDS_SYMMETRIC_ROUTES: bool = T::NEEDS_SYMMETRIC_ROUTES;
    const USES_FLOW_CLASS: bool = T::USES_FLOW_CLASS;
    const USES_FLOW_PORT: bool = true;
    const HANDLES_INIT: bool = T::HANDLES_INIT;

    fn max_ports(&self) -> Option<u32> {
        Some(self.transports.len() as u32)
    }

    fn share(&mut self, other: &Self) {
        for (own, other) in self.transports.iter_mut().zip(&other.transports) {
            own.share(other);
        }
    }

    fn init<N: Nic<Self>>(&mut self, nic: &mut N) {
        for port in 0..self.transports.len() as u32 {
            let (transport, mut nic) = self.parts(port, nic);
            transport.init(&mut nic);
        }
    }

    fn start<N: Nic<Self>>(&mut self, flow: Flow, nic: &mut N) {
        let (transport, mut nic) = self.parts(Self::port_for(&flow, nic), nic);
        transport.start(flow, &mut nic);
    }

    #[inline(always)]
    fn receive<N: Nic<Self>>(&mut self, port: u32, packet: Packet<Self::Header>, nic: &mut N) {
        let (transport, mut nic) = self.parts(port, nic);
        transport.receive(0, packet, &mut nic);
    }

    fn timer<N: Nic<Self>>(&mut self, (port, timer): Self::Timer, nic: &mut N) {
        let (transport, mut nic) = self.parts(port, nic);
        transport.timer(timer, &mut nic);
    }

    fn port_idle<N: Nic<Self>>(&mut self, port: u32, nic: &mut N) {
        let (transport, mut nic) = self.parts(port, nic);
        transport.port_idle(0, &mut nic);
    }

    fn link_changed<N: Nic<Self>>(&mut self, port: u32, nic: &mut N) {
        let (transport, mut nic) = self.parts(port, nic);
        transport.link_changed(0, &mut nic);
    }
}

impl<T: Transport, N: Nic<PerPort<T>>> Nic<T> for OnePort<'_, N> {
    const HAS_DUPLICATES: bool = N::HAS_DUPLICATES;

    fn now(&self) -> Time {
        self.nic.now()
    }

    fn host(&self) -> HostId {
        self.nic.host()
    }

    fn ports(&self) -> u32 {
        1
    }

    fn address(&self, _: u32) -> Address {
        self.nic.address(self.port)
    }

    fn directory(&self) -> &Directory {
        self.nic.directory()
    }

    #[inline(always)]
    fn send(&mut self, _: u32, packet: Packet<T::Header>) -> Admission {
        self.nic.send(self.port, packet)
    }

    #[inline(always)]
    fn reply(&mut self, _: u32, packet: Packet<T::Header>) -> Admission {
        self.nic.reply(self.port, packet)
    }

    fn signal(&self) -> Option<Signal> {
        self.nic.signal()
    }

    fn queue_length(&self, _: u32) -> u64 {
        self.nic.queue_length(self.port)
    }

    fn class_queue_length(&self, _: u32, class: u8) -> u64 {
        self.nic.class_queue_length(self.port, class)
    }

    fn is_up(&self, _: u32) -> bool {
        self.nic.is_up(self.port)
    }

    fn notify_idle(&mut self, _: u32) {
        self.nic.notify_idle(self.port);
    }

    fn notify_empty(&mut self, _: u32, classes: Classes) {
        self.nic.notify_empty(self.port, classes);
    }

    fn timer(&mut self, delay: Duration, timer: T::Timer) {
        self.nic.timer(delay, (self.port, timer));
    }

    fn record(&mut self, record: impl Fn() -> T::Record) {
        self.nic.record(record);
    }

    fn sent(&mut self, flow: Flow) {
        self.nic.sent(flow);
    }

    fn received(&mut self, flow: ReceivedFlow) {
        self.nic.received(flow);
    }
}
