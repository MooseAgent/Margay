//! what a switch does beyond forwarding along shortest paths: load balancing, buffer
//! management, telemetry, messages from switch to switch. a program is to a switch what a
//! transport is to a host

pub mod abm;
pub mod bfc;
pub mod bolt;
pub mod conga;
pub mod conweave;
pub mod csig;
pub mod demand;
pub mod dimension_order;
pub mod drill;
pub mod flowlet;
pub mod infiniflow;
pub mod linkguardian;
pub mod managed;
pub mod mmu;
pub mod scheduled;
pub mod telemetry;
pub mod ucmp;

pub use managed::{Managed, Queues, TrafficManager};

use super::directory::{Destination, Directory, Source};
use super::packet::{Address, CONTROL, Connections, Descriptor, Fields, Headers, Packet, SwitchId};
use super::port::{Admission, PortView, Speed};
use super::random::Random;
use super::routes::Routes;
use crate::kernel::{Duration, Slot, Store, Time};
use std::convert::Infallible;
use std::hash::Hash;
use std::marker::PhantomData;

/// the bottleneck on the path of a packet, as the switches' program measures it: its value,
/// and the port. any transport can read it, by `Nic::signal`
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Signal {
    pub value: u64,
    pub switch: SwitchId,
    pub port: u32,
}

/// the events of a packet and a port that a program handles, named as in "Event-Driven Packet
/// Processing" (Ibanez et al., HotNets 2019). what is not named is not called. `timer`, `message`
/// and `input` always are
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Events(u8);

impl Events {
    pub const NONE: Events = Events(0);
    pub const ALL: Events = Events(31);

    /// `Program::ingress`
    pub const fn ingress(self) -> Events {
        Events(self.0 | 1)
    }

    /// `Program::egress`
    pub const fn egress(self) -> Events {
        Events(self.0 | 2)
    }

    /// `Program::dequeued`. slower: a switch then does all that happens at its ports in one order
    pub const fn dequeued(self) -> Events {
        Events(self.0 | 4)
    }

    /// `Program::port_idle`. slower as well
    pub const fn port_idle(self) -> Events {
        Events(self.0 | 8)
    }

    /// `Program::link_changed`
    pub const fn link_changed(self) -> Events {
        Events(self.0 | 16)
    }

    /// those of both
    pub const fn or(self, other: Events) -> Events {
        Events(self.0 | other.0)
    }

    pub(super) const fn has_ingress(self) -> bool {
        self.0 & 1 != 0
    }

    pub(super) const fn has_egress(self) -> bool {
        self.0 & 2 != 0
    }

    pub(super) const fn has_dequeued(self) -> bool {
        self.0 & 4 != 0
    }

    pub(super) const fn has_port_idle(self) -> bool {
        self.0 & 8 != 0
    }

    pub(super) const fn has_link_changed(self) -> bool {
        self.0 & 16 != 0
    }

    /// nothing asks when packets leave, but of a port that the program looks at
    pub(super) const fn leaves_ports_apart(self) -> bool {
        !self.has_dequeued() && !self.has_port_idle()
    }
}

/// every switch of a network runs a clone. what a switch knows goes to others in four ways:
/// in the `Shim` of each packet of a transport, to the switches after it. in `signal`, which
/// any transport can read. in a `Message` of its own, to the far end of a port. and where the
/// program is for one kind of header, such as `Program<hpcc::Header>`, in that header
pub trait Program<H>: Clone + Send {
    /// it moves with each packet from switch to switch, and is copied each time: a few bytes
    type Shim: Hash + Copy + Default + Send;
    type Message: Hash + Clone + Send;
    type Timer: Hash + Clone + Send;
    /// what it is given from outside the run
    type Input: Hash + Clone + Send;
    type Record: Send;
    /// what `egress` keeps of each port from packet to packet, as the registers of P4
    type Registers: Clone + Default + Send + 'static;

    const EVENTS: Events = Events::ALL;
    /// `false`: every packet takes the port of `Asic::forward`. a transport that has
    /// `Transport::NEEDS_SYMMETRIC_ROUTES` goes with no other program
    const SELECTS_NEXT_HOPS: bool = true;
    /// `false`: entropy values are nothing to it. `Multipath::SourceRouting`, which uses them
    /// up, goes with no other program
    const READS_ENTROPY: bool = true;
    /// `false`: no host gets a packet twice, because it copies none or takes the copies out again.
    /// a transport then has less to remember
    const DUPLICATES_PACKETS: bool = true;

    /// a packet to forward, from port `from`
    #[inline(always)]
    fn ingress<X: Asic<H, Self>>(
        &mut self,
        _from: u32,
        packet: Descriptor<Self::Shim>,
        asic: &mut X,
    ) {
        asic.forward(packet);
    }
    /// a message for this switch
    fn message<X: Asic<H, Self>>(&mut self, _from: Source, _message: Self::Message, _asic: &mut X) {
    }
    fn timer<X: Asic<H, Self>>(&mut self, _timer: Self::Timer, _asic: &mut X) {}
    fn input<X: Asic<H, Self>>(&mut self, _input: Self::Input, _asic: &mut X) {}
    /// a packet of `class` has left the queues of `port`, for the wire or lost with its link.
    /// those of a class come in the order in which they were sent to the port. a queue by rank
    /// has no such order, and does not tell what it drops for another packet
    fn dequeued<X: Asic<H, Self>>(&mut self, _port: u32, _class: u8, _asic: &mut X) {}
    /// `port` is idle, after `Asic::notify_idle`
    fn port_idle<X: Asic<H, Self>>(&mut self, _port: u32, _asic: &mut X) {}
    /// an outage of the link of `port` has begun, during another perhaps, or the link is up again:
    /// `Port::is_up` says which
    fn link_changed<X: Asic<H, Self>>(&mut self, _port: u32, _asic: &mut X) {}
    /// before the run, once for all switches that run it: why it cannot run in a network that is
    /// wired like this
    fn check(&self, _directory: &Directory) -> Result<(), String> {
        Ok(())
    }
    /// what `egress` starts with at `port` of `switch`
    fn registers(&self, _switch: SwitchId, _port: u32) -> Self::Registers {
        Self::Registers::default()
    }
    /// a packet goes on the wire
    #[inline(always)]
    fn egress<P: Hop<H, Self::Shim>>(_: &mut Self::Registers, _hop: &mut P) {}
    /// `Nic::signal` at a host, for a packet that came with `shim`
    #[inline(always)]
    fn signal(_shim: &Self::Shim) -> Option<Signal> {
        None
    }
    /// the shim of a host's answer to a packet that came with `shim`
    #[inline(always)]
    fn reflect(_shim: &Self::Shim) -> Self::Shim {
        Self::Shim::default()
    }
}

/// in a network whose switches run `S`
pub type HeadersOf<H, S> = Headers<H, <S as Program<H>>::Message>;

/// a packet at the egress of a port, with what INT calls the metadata of a hop. what a program does
/// not ask for costs nothing
pub trait Hop<H, Shim> {
    fn now(&self) -> Time;
    fn port(&self) -> u32;
    fn speed(&self) -> Speed;
    /// bytes queued behind the packet
    fn queue_length(&mut self) -> u64;
    /// bytes the port sent before the packet, as in `PortCounters`
    fn tx_bytes(&self) -> u64;
    /// with the shim
    fn packet(&mut self) -> &mut Fields<Shim>;
    /// none for a message
    fn header(&mut self) -> Option<&mut H>;
}

/// what the port knows of a hop
pub(super) struct EgressMetadata {
    pub now: Time,
    pub port: u32,
    pub speed: Speed,
    pub tx_bytes: u64,
}

pub(super) struct EgressHop<'a, H, G, M, Q> {
    pub metadata: EgressMetadata,
    pub queue_length: Q,
    pub packet: &'a mut Fields<G>,
    pub headers: Slot,
    pub store: &'a mut Store<Headers<H, M>>,
}

impl<H, G: Copy, M, Q: FnMut() -> u64> EgressHop<'_, H, G, M, Q> {
    /// `Program::egress`. a packet of a class with credits, a bit each in `credited`, has those of
    /// its class
    #[inline(always)]
    pub fn run<S: Program<H, Shim = G, Message = M>>(
        &mut self,
        registers: &mut S::Registers,
        credited: u32,
    ) {
        let class = self.packet.class();
        S::egress(registers, self);
        let classes = 1 << class | 1 << self.packet.class();
        assert!(
            class == self.packet.class() || credited & classes == 0,
            "with credits, a packet gets another class at ingress, not at egress"
        );
    }
}

impl<H, G, M, Q: FnMut() -> u64> Hop<H, G> for EgressHop<'_, H, G, M, Q> {
    #[inline(always)]
    fn now(&self) -> Time {
        self.metadata.now
    }

    #[inline(always)]
    fn port(&self) -> u32 {
        self.metadata.port
    }

    #[inline(always)]
    fn speed(&self) -> Speed {
        self.metadata.speed
    }

    #[inline(always)]
    fn queue_length(&mut self) -> u64 {
        (self.queue_length)()
    }

    #[inline(always)]
    fn tx_bytes(&self) -> u64 {
        self.metadata.tx_bytes
    }

    #[inline(always)]
    fn packet(&mut self) -> &mut Fields<G> {
        self.packet
    }

    #[inline(always)]
    fn header(&mut self) -> Option<&mut H> {
        self.store.get_mut(self.headers).transport()
    }
}

/// what a program may do during one call. a port number the switch does not have panics
pub trait Asic<H, S: Program<H>> {
    fn now(&self) -> Time;
    /// the one that runs the program
    fn switch(&self) -> SwitchId;
    /// the ports by which the routes of the switch lead to `dst`. where it attaches here, that
    /// port
    fn next_hops(&self, dst: Address) -> &[u32];
    /// what the switch forwards by
    fn routes(&self) -> &Routes;
    /// it forwards by these from here on: its own of before with other next hops, or those of
    /// `Network::routes`
    fn set_routes(&mut self, routes: Routes);
    /// how many ports the switch has
    fn ports(&self) -> u32;
    fn port(&mut self, port: u32) -> PortView<'_, S::Shim>;
    /// of a port, as they are now
    fn registers(&mut self, port: u32) -> &S::Registers;
    /// of the transport. none for a message
    fn header(&mut self, packet: &Descriptor<S::Shim>) -> Option<&mut H>;
    /// sends `packet` on as a switch without a program does
    #[inline(always)]
    fn forward(&mut self, mut packet: Descriptor<S::Shim>) {
        match self.route(&mut packet) {
            Some(port) => self.send(port, packet),
            None => self.unroutable(packet),
        }
    }
    /// the port that `forward` picks for `packet`. a source route loses a step by it
    fn route(&mut self, packet: &mut Descriptor<S::Shim>) -> Option<u32>;
    #[inline(always)]
    fn send(&mut self, port: u32, packet: Descriptor<S::Shim>) {
        self.enqueue(port, packet, u64::MAX);
    }
    /// `send`, and says what has become of the packet. `threshold`: bytes that the queue of its
    /// class may hold with it. beyond that it is trimmed or dropped, as where the queue is full. at
    /// an idle port it does not wait in a queue, and leaves. all that a program sends goes this way
    fn enqueue(&mut self, port: u32, packet: Descriptor<S::Shim>, threshold: u64) -> Admission;
    /// another packet like this one, as for a multicast group
    fn replicate(&mut self, packet: &Descriptor<S::Shim>) -> Descriptor<S::Shim>
    where
        H: Clone;
    /// a packet of the switch's own, to send as any other
    fn create(&mut self, packet: Packet<HeadersOf<H, S>>) -> Descriptor<S::Shim>;
    /// where packets for `to` go: `create` with this `dst`, and `forward`
    fn address(&self, to: impl Into<Destination>) -> Address;
    /// pauses `class` at the far end of `port` until `resume_upstream`
    fn pause_upstream(&mut self, port: u32, class: u8);
    fn resume_upstream(&mut self, port: u32, class: u8);
    /// `class` of `port` sends nothing until `resume_queue`, and may be paused by the far end
    /// besides. a packet on the wire goes on
    fn pause_queue(&mut self, port: u32, class: u8);
    fn resume_queue(&mut self, port: u32, class: u8);
    /// bytes left of the buffer that the queues share, if they share one
    fn free_buffer(&mut self) -> Option<u64>;
    /// the packet ends here and is not lost, as one that has come twice, or whose contents the
    /// program has added up
    fn consume(&mut self, packet: Descriptor<S::Shim>);
    /// the packet ends here: there is no room for it, or no route
    fn drop(&mut self, packet: Descriptor<S::Shim>);
    fn unroutable(&mut self, packet: Descriptor<S::Shim>);
    /// a packet of the switch's own, to the transport of host `packet.dst`
    fn originate(&mut self, packet: Packet<H>) {
        let packet = self.create(packet.map(Headers::Transport));
        self.forward(packet);
    }
    /// a packet of `bytes` with `message`. it can be lost, and nothing sends it again
    fn send_message(
        &mut self,
        to: impl Into<Destination>,
        class: u8,
        bytes: u32,
        message: S::Message,
    ) {
        let (dst, src) = (self.address(to), Address::of(self.switch()));
        let packet = Packet::new(dst, src, bytes, Headers::Message(message));
        let packet = self.create(Packet { class, ..packet });
        self.forward(packet);
    }
    /// a command to an optical circuit switch: `connect_at` for one at the far end of a port, and a
    /// packet of class 0 to another
    fn connect(&mut self, ocs: impl Into<Destination>, connections: Connections) {
        let (dst, here) = (self.address(ocs), self.switch());
        if dst.is_link_local() || dst.switch() == here {
            return self.connect_at(dst.port(), connections);
        }
        let bytes = CONTROL + 8 * connections.len() as u32;
        let headers = Headers::Connect(connections);
        let packet = self.create(Packet::new(dst, Address::of(here), bytes, headers));
        self.forward(packet);
    }
    /// a command to the optical circuit switch at the far end of `port`. it goes ahead of what is
    /// queued, and is no packet
    fn connect_at(&mut self, port: u32, connections: Connections);
    /// asks for `Program::port_idle` once `port` has sent everything. nothing comes of it if
    /// it has already
    fn notify_idle(&mut self, port: u32);
    fn timer(&mut self, delay: Duration, timer: S::Timer);
    fn random(&mut self) -> &mut Random;
    fn record(&mut self, record: impl Fn() -> S::Record);
}

/// no program: a switch that only forwards
impl<H> Program<H> for () {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE;
    const SELECTS_NEXT_HOPS: bool = false;
    const READS_ENTROPY: bool = false;
    const DUPLICATES_PACKETS: bool = false;
}

/// a switch that only forwards, where hosts send messages `M` to each other
#[derive(Clone, Copy, Default, Debug)]
pub struct Forwarding<M>(PhantomData<fn() -> M>);

impl<M> Forwarding<M> {
    pub const fn new() -> Forwarding<M> {
        Forwarding(PhantomData)
    }
}

impl<H, M: Clone + Hash + Send> Program<H> for Forwarding<M> {
    type Shim = ();
    type Message = M;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE;
    const SELECTS_NEXT_HOPS: bool = false;
    const READS_ENTROPY: bool = false;
    const DUPLICATES_PACKETS: bool = false;
}
