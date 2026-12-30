//! packet networks on the kernel: packets, ports, switches, hosts, transports, applications

pub mod app;
mod both;
mod buffer;
mod cbfc;
mod cuts;
pub mod dcpim;
mod directory;
pub mod expresspass;
pub mod fastpass;
mod fat_tree;
mod format;
pub mod homa;
mod host;
mod leaf_spine;
pub mod ndp;
pub mod negotiator;
mod network;
mod ocs;
pub mod open_loop;
mod packet;
mod peers;
pub mod phost;
mod port;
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
mod turns;
pub mod uet;
mod uplinks;
pub mod workload;

pub use app::{Application, Host, RingAllReduce};
pub use both::{Both, Either};
pub use buffer::{Alpha, Buffer, Pfc, Xoff};
pub use cbfc::{Cbfc, CreditLimit};
pub use dcpim::Dcpim;
pub use directory::{Directory, HostId};
pub use expresspass::ExpressPass;
pub use fastpass::Fastpass;
pub use fat_tree::{FatTree, FatTreeIds};
pub use format::FormatError;
pub use homa::Homa;
pub use host::{Flow, HostNode, MessageHandler, Nic, Transport};
pub use leaf_spine::{LeafSpine, LeafSpineIds};
pub use ndp::Ndp;
pub use negotiator::Negotiator;
pub use network::{Network, NetworkError, NetworkInputs, NodeMap, OcsId, PortId};
pub use ocs::{Ocs, OcsCounters, RotorSchedule};
pub use open_loop::OpenLoop;
pub use packet::{Address, Ecn, Headers, Packet, SwitchId, Trim};
pub use phost::Phost;
pub use port::{
    Admission, Link, LossModel, MarkAt, Marking, Outage, Port, PortCounters, Queue,
    QueueDiscipline, RoundRobin, Speed, Trimming, WhileDown, cable,
};
pub use program::{Asic, Hop, Program, Signal, Stages};
pub use random::Random;
pub use rate::Rate;
pub use roce::Roce;
pub use rotor_lb::RotorLb;
pub use routes::Multipath;
pub use scheduler::Shaper;
pub use switch::Switch;
pub use tcp::{Mptcp, Tcp};
pub use topology::{Cable, Path, Topology};
pub use uet::Uet;

use crate::kernel::{Duration, Effects, InEdge, InboxOf, Node, OutEdge, OutboxOf, Slot, Time};
use cbfc::CreditUpdate;
use packet::{Descriptor, Frame};
use program::HeadersOf;
use std::convert::Infallible;

/// where a packet came in that a program made or held back
const NO_PORT: u32 = u32::MAX;

/// input event
#[derive(Clone, Hash)]
#[non_exhaustive]
pub enum Input<A, S = Infallible> {
    /// to a host: for its application
    App(A),
    /// to a switch: for its program
    Program(S),
    /// to an optical circuit switch: connect `port` to `peer`, or to nothing
    Reconfigure { port: u32, peer: Option<u32> },
    /// to an optical circuit switch: go on to the next matching now, and after every slot
    Rotate,
    /// the link at `port`. an optical circuit switch sees `Outage::CableCut` alone
    LinkDown { port: u32, outage: Outage },
}

/// a packet that did not get through whole
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Loss {
    /// queue full
    #[non_exhaustive]
    Dropped {
        dst: Address,
        src: Address,
        bytes: u32,
    },
    /// queue full: forwarded without its payload
    #[non_exhaustive]
    Trimmed { dst: Address, src: Address },
    /// on a link, as its `LossModel` says, or because its cable was cut meanwhile
    #[non_exhaustive]
    Corrupted {
        dst: Address,
        src: Address,
        bytes: u32,
    },
    /// at an optical circuit switch, with no circuit or before it is lit
    #[non_exhaustive]
    NoCircuit {
        dst: Address,
        src: Address,
        bytes: u32,
    },
    /// a switch had no route, or a host got a packet for another address
    #[non_exhaustive]
    Unroutable { dst: Address },
    /// at a switch, as `Packet::ttl` says
    TtlExceeded { dst: Address, src: Address },
}

impl Loss {
    fn corrupted(packet: &packet::Descriptor) -> Loss {
        Loss::Corrupted {
            dst: packet.dst(),
            src: packet.src(),
            bytes: packet.bytes(),
        }
    }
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
    /// `Outbox::send`
    fn send(
        &mut self,
        times: (Time, Duration),
        edge: OutEdge,
        frame: &Frame,
        headers: Option<Slot>,
    );
    /// `Port::due` of `port` is `at` now, for a node that does not ask each port before it goes on
    #[inline(always)]
    fn due(&mut self, _at: Time, _port: u32) {}
    /// asks for `Credits::due` of `port` after `delay`
    fn credit_update(&mut self, delay: Duration, port: u32, update: CreditUpdate);
    /// for the records of the run
    fn lost(&mut self, now: Time, loss: impl Fn() -> Loss);
    /// the headers of a packet that ends here
    fn free(&mut self, headers: Slot);
    /// `egress`, or `waits` and `leaves`, do something
    const EGRESS: bool = false;
    const SHARES: bool = false;
    /// `packet` goes on the wire, as soon as this returns
    #[inline(always)]
    fn egress(&mut self, _hop: impl FnOnce(&Descriptor) -> Hop, _: &Descriptor, _headers: Slot) {}
    /// in `Port::sweep`, a packet that came in over an edge, with its class and `Group::rank`,
    /// waits now, and one leaves a queue: bytes in all queues of the port before and after
    #[inline(always)]
    fn waits(&mut self, _: (Time, u32), _: (InEdge, u8), _queued: (u64, u64)) {}
    #[inline(always)]
    fn leaves(&mut self, _: Time, _class: u8, _queued: (u64, u64)) {}
}

/// a timer of a node that has ports
trait PortTimer {
    fn credits(port: u32, update: CreditUpdate) -> Self;
}

impl<H, T: PortTimer, R, A, S> Wire for Effects<'_, Frame, H, T, Record<R, A, S>> {
    #[inline(always)]
    fn send(
        &mut self,
        times: (Time, Duration),
        edge: OutEdge,
        frame: &Frame,
        headers: Option<Slot>,
    ) {
        self.outbox().send(times, edge, frame, headers);
    }

    fn credit_update(&mut self, delay: Duration, port: u32, update: CreditUpdate) {
        self.timer(delay, T::credits(port, update));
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
pub enum Device<T: Transport, A: Application = (), S: Program<T::Header> = ()> {
    Host(Box<HostNode<T, A, S>>),
    Switch(Box<Switch<T::Header, S>>),
    Ocs(Box<Ocs>),
}

impl<T: Transport, A: Application, S: Program<T::Header>> Device<T, A, S> {
    pub fn host(&self) -> Option<&HostNode<T, A, S>> {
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
    pub fn port(&self, number: u32) -> &Port {
        self.ports()
            .nth(number as usize)
            .expect("a port of this node")
    }

    /// those of a host or a switch
    pub fn ports(&self) -> impl Iterator<Item = &Port> {
        let (host, switch) = (self.host(), self.switch());
        let host = host.into_iter().flat_map(HostNode::ports);
        host.chain(switch.into_iter().flat_map(Switch::ports))
    }
}

type RecordOf<T, A, S> = Record<
    <T as Transport>::Record,
    <A as Application>::Record,
    <S as Program<<T as Transport>::Header>>::Record,
>;

type InputOf<T, A, S> =
    Input<<A as Application>::Input, <S as Program<<T as Transport>::Header>>::Input>;

impl<T: Transport, A: Application, S: Program<T::Header>> Node for Device<T, A, S>
where
    T: MessageHandler<<S as Program<<T as Transport>::Header>>::Message>,
{
    type Message = Frame;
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
        let cut = |outage: &Outage| matches!(outage, Outage::CableCut { .. });
        match (self, input) {
            // one part sends over the cable and another hears what comes in
            (Device::Switch(_), Input::LinkDown { outage, .. }) if cut(outage) => None,
            (Device::Switch(switch), Input::LinkDown { port, .. }) => Some(switch.part(*port)),
            _ => Some(0),
        }
    }
}
