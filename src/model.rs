//! packet networks on the kernel: packets, ports, switches, hosts, transports, applications

pub mod app;
mod both;
mod buffer;
mod cbfc;
mod clock;
mod cuts;
pub mod dcpim;
mod directory;
mod dre;
mod drr;
mod either;
pub mod expresspass;
pub mod fastpass;
mod fat_tree;
mod format;
pub mod homa;
mod host;
mod leaf_spine;
mod loss;
pub mod ndp;
pub mod negotiator;
mod network;
mod ocs;
pub mod open_loop;
pub mod operations;
mod packet;
pub mod paths;
mod peers;
mod per_port;
pub mod phost;
mod port;
mod port_set;
pub mod presets;
pub mod program;
mod psn;
mod random;
mod rate;
pub mod roce;
pub mod rotor_lb;
mod routes;
mod scheduler;
mod switch;
pub mod tcp;
mod topology;
mod torus;
pub mod uet;
mod uplinks;
pub mod workload;

pub use app::{Application, Host, ReceivedFlow, RingAllReduce};
pub use both::Both;
pub use buffer::{Alpha, Buffer, Pfc, Xoff};
pub use cbfc::{Cbfc, CreditLimit};
pub use clock::{Clock, Clocked};
pub use dcpim::Dcpim;
pub use directory::{Destination, DeviceId, Directory, HostId, OcsId, Source};
pub use either::Either;
pub use expresspass::ExpressPass;
pub use fastpass::Fastpass;
pub use fat_tree::{FatTree, FatTreeIds};
pub use format::FormatError;
pub use homa::Homa;
pub use host::{Flow, HostNode, MessageHandler, Nic, Transport};
pub use leaf_spine::{LeafSpine, LeafSpineIds};
pub use loss::{Loss, LossModel, LossReason, Match, PacketLoss};
pub use ndp::Ndp;
pub use negotiator::Negotiator;
pub use network::{LinkState, Network, NetworkError, NetworkInputs, NodeInputs, NodeMap, PortId};
pub use ocs::{Ocs, OcsCounters, RotorSchedule};
pub use open_loop::OpenLoop;
pub use operations::{OperationGraph, OperationId};
pub use packet::{Address, Connections, Descriptor, Ecn, Fields, Headers, Packet, SwitchId, Trim};
pub use per_port::PerPort;
pub use phost::Phost;
pub use port::{
    Admission, Link, MarkAt, Marking, Outage, Port, PortCounters, PortView, Queue, QueueDiscipline,
    RoundRobin, Speed, Trimming, WhileDown, cable,
};
pub use program::{
    Asic, Events, Forwarding, Hop, Managed, Program, Queues, Signal, TrafficManager,
};
pub use random::Random;
pub use rate::Rate;
pub use roce::Roce;
pub use rotor_lb::RotorLb;
pub use routes::{Multipath, Routes};
pub use scheduler::Shaper;
pub use switch::Switch;
pub use tcp::{Mptcp, Tcp};
pub use topology::{Cable, Path, Topology};
pub use torus::{Torus, TorusIds};
pub use uet::Uet;

use crate::kernel::{Duration, Effects, InEdge, InboxOf, Node, OutEdge, OutboxOf, Slot, Time};
use packet::Frame;
use program::{EgressMetadata, HeadersOf};
use std::convert::Infallible;

/// where a packet came in that a program made or held back
const NO_PORT: u32 = u32::MAX;

/// input event
#[derive(Clone, Hash)]
#[non_exhaustive]
pub enum Input<A, S = Infallible> {
    /// to a host: for its application
    App(A),
    /// to a host: the run begins. `Network::build` has one for each, if `Transport::BEGINS`
    Begin,
    /// to a switch: for its program
    Program(S),
    /// to a switch: these are its routes now
    Reroute(Routes),
    /// to an optical circuit switch: connect `port` to `peer`, or to nothing
    Reconfigure { port: u32, peer: Option<u32> },
    /// to an optical circuit switch: go on to the next matching now, and after every slot
    Rotate,
    /// the cable at `port` is cut until `until`, and what is on it or goes on it is lost. each of
    /// its ends gets this, and `LinkDown` once it notices
    CableCut { port: u32, until: Time },
    /// until `until` the link loses packets that `port` sends, and nobody is told
    LinkLoss {
        port: u32,
        until: Time,
        loss: PacketLoss,
    },
    /// until `until` a switch loses packets on their way to the queues of `port`, and nobody is
    /// told
    SwitchLoss {
        port: u32,
        until: Time,
        loss: PacketLoss,
    },
    /// the link is down for `port` of a switch or a host
    LinkDown { port: u32, outage: Outage },
    /// the cable at `port` goes on at `speed`, both ways
    LinkSpeed { port: u32, speed: Speed },
}

/// `R` and `A`: the records of the transport and of the application at a host. `S`: of the
/// program at a switch
#[derive(Clone, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Record<R, A = Infallible, S = Infallible> {
    Loss(Loss),
    Transport(R),
    App(A),
    Program(S),
}

/// what a port may do during one call
trait Wire {
    /// `Program::Shim`
    type Shim: Copy;
    /// `Outbox::send`
    fn send(
        &mut self,
        times: (Time, Duration),
        edge: OutEdge,
        frame: &Frame<Self::Shim>,
        headers: Option<Slot>,
    );
    /// `Port::due` of `port` is `at` now, for a node that does not ask each port before it goes on
    #[inline(always)]
    fn due(&mut self, _at: Time, _port: u32) {}
    /// for the records of the run
    fn lost(&mut self, now: Time, loss: impl Fn() -> Loss);
    /// the headers of a packet that ends here
    fn free(&mut self, headers: Slot);
    /// `egress`, or `waits` and `leaves`, do something
    const EGRESS: bool = false;
    const SHARES: bool = false;
    /// `packet` goes on the wire, as soon as this returns. `queue_length`: `Hop::queue_length`
    #[inline(always)]
    fn egress(
        &mut self,
        _: EgressMetadata,
        _queue_length: impl FnMut() -> u64,
        _packet: &mut Fields<Self::Shim>,
        _headers: Slot,
    ) {
    }
    /// in `Port::run_batch`, a packet that came in over an edge, with its class and `Group::rank`,
    /// waits now, and one leaves a queue: bytes in all queues of the port before and after
    #[inline(always)]
    fn waits(&mut self, _: (Time, u32), _: (InEdge, u8), _queued: (u64, u64)) {}
    #[inline(always)]
    fn leaves(&mut self, _: Time, _class: u8, _queued: (u64, u64)) {}
}

impl<G: Copy, H, T, R, A, S> Wire for Effects<'_, Frame<G>, H, T, Record<R, A, S>> {
    type Shim = G;

    #[inline(always)]
    fn send(
        &mut self,
        times: (Time, Duration),
        edge: OutEdge,
        frame: &Frame<G>,
        headers: Option<Slot>,
    ) {
        self.outbox().send(times, edge, frame, headers);
    }

    #[inline]
    fn lost(&mut self, now: Time, loss: impl Fn() -> Loss) {
        self.outbox().record(now, 0, || Record::Loss(loss()));
    }

    #[inline]
    fn free(&mut self, headers: Slot) {
        self.bodies().take(headers);
    }
}

/// a node of a network whose hosts have the transport `T` and the application `A`, and whose
/// switches run `S`
#[derive(Clone)]
#[non_exhaustive]
pub enum Device<T: Transport, A: Application<S::Message> = (), S: Program<T::Header> = ()> {
    Host(Box<HostNode<T, A, S>>),
    Switch(Box<Switch<T::Header, S>>),
    Ocs(Box<Ocs>),
}

impl<T: Transport, A: Application<S::Message>, S: Program<T::Header>> Device<T, A, S> {
    pub fn host(&self) -> Option<&HostNode<T, A, S>> {
        match self {
            Device::Host(host) => Some(host),
            _ => None,
        }
    }

    pub fn host_mut(&mut self) -> Option<&mut HostNode<T, A, S>> {
        match self {
            Device::Host(host) => Some(host),
            _ => None,
        }
    }

    pub fn switch(&self) -> Option<&Switch<T::Header, S>> {
        match self {
            Device::Switch(switch) => Some(switch),
            _ => None,
        }
    }

    pub fn ocs(&self) -> Option<&Ocs> {
        match self {
            Device::Ocs(ocs) => Some(ocs),
            _ => None,
        }
    }

    /// port `number` of the host or the switch. panics if it has none
    pub fn port(&self, number: u32) -> &Port<S::Shim> {
        self.ports()
            .nth(number as usize)
            .expect("a port of this node")
    }

    /// those of a host or a switch
    pub fn ports(&self) -> impl Iterator<Item = &Port<S::Shim>> {
        let (host, switch) = (self.host(), self.switch());
        let host = host.into_iter().flat_map(HostNode::ports);
        host.chain(switch.into_iter().flat_map(Switch::ports))
    }
}

type RecordOf<T, A, S> = Record<
    <T as Transport>::Record,
    <A as Application<<S as Program<<T as Transport>::Header>>::Message>>::Record,
    <S as Program<<T as Transport>::Header>>::Record,
>;

type InputOf<T, A, S> = Input<
    <A as Application<<S as Program<<T as Transport>::Header>>::Message>>::Input,
    <S as Program<<T as Transport>::Header>>::Input,
>;

impl<T: Transport, A: Application<S::Message>, S: Program<T::Header>> Node for Device<T, A, S>
where
    T: MessageHandler<<S as Program<<T as Transport>::Header>>::Message>,
{
    type Message = Frame<S::Shim>;
    type Body = HeadersOf<T::Header, S>;
    type Input = InputOf<T, A, S>;
    type Record = RecordOf<T, A, S>;

    fn visit(&mut self, inbox: &mut InboxOf<Self>, out: &mut OutboxOf<Self>) -> Time {
        match self {
            Device::Host(host) => host.visit(inbox, out),
            Device::Switch(switch) => {
                let next = switch.visit(inbox, out);
                debug_assert!(switch.counts_right(), "a buffer holds what is queued in it");
                next
            }
            Device::Ocs(ocs) => ocs.visit(inbox, out),
        }
    }

    fn part(&self, input: &Self::Input) -> Option<u32> {
        match (self, input) {
            // one part sends over the cable, and another hears what comes in
            (Device::Switch(_), Input::CableCut { .. } | Input::LinkSpeed { .. }) => None,
            (
                Device::Switch(switch),
                Input::LinkDown { port, .. }
                | Input::LinkLoss { port, .. }
                | Input::SwitchLoss { port, .. },
            ) => Some(switch.part(*port)),
            _ => Some(0),
        }
    }

    fn accepts(&self, input: &Self::Input) -> bool {
        let at = |port: u32| match self {
            Device::Switch(switch) => switch.ports().get(port as usize),
            Device::Host(host) => host.ports().nth(port as usize),
            Device::Ocs(_) => None,
        };
        match (self, input) {
            (Device::Host(_), Input::App(_) | Input::Begin)
            | (Device::Switch(_), Input::Program(_))
            | (Device::Ocs(_), Input::Rotate) => true,
            (Device::Switch(switch), Input::Reroute(routes)) => switch.can_reroute(routes),
            (Device::Switch(_), Input::SwitchLoss { port, .. }) => at(*port).is_some(),
            (Device::Ocs(ocs), Input::Reconfigure { port, peer }) => {
                ocs.has(*port) && peer.is_none_or(|peer| ocs.has(peer))
            }
            (Device::Ocs(ocs), Input::CableCut { port, .. }) => ocs.has(*port),
            (
                _,
                Input::CableCut { port, .. }
                | Input::LinkLoss { port, .. }
                | Input::LinkDown { port, .. },
            ) => at(*port).is_some(),
            (_, Input::LinkSpeed { port, speed }) => {
                at(*port).is_some_and(|at| at.can_slow_to(*speed))
            }
            _ => false,
        }
    }
}
