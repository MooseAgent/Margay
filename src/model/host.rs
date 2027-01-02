//! a host: an application, a transport, and one port on each plane it attaches to

use super::app::{Application, Host, ReceivedFlow};
use super::cbfc::{CreditCounts, CreditUpdate, Credits, PortsOf};
use super::classes::{CLASSES, Classes};
use super::cuts::Cuts;
use super::directory::{Destination, DeviceId, Directory, HostId, OcsId, Source};
use super::loss::{Loss, LossReason};
use super::packet::{Address, CONTROL, Connections, Control, Fields, Frame, Headers, Packet};
use super::port::{Admission, HeldBy, Outage, Port};
use super::program::{HeadersOf, Program, Signal};
use super::{Device, Input, InputOf, Record, RecordOf, Wire};
use crate::kernel::{Delivery, Duration, Effects, InboxOf, Outbox, OutboxOf, Time, Timers};
use std::convert::Infallible;
use std::hash::Hash;
use std::sync::Arc;

/// bytes for the application at another host. it may get a field: make one with `Flow::new`
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Flow {
    pub dst: HostId,
    /// names it at its sender for the whole run, long after it has ended: late packets
    /// still carry the name. each flow a host starts has a higher id than the one before,
    /// or the host panics
    pub id: u32,
    /// payload bytes, 1 at least
    pub size: u64,
    /// traffic class of its data, at a transport with `Transport::USES_FLOW_CLASS`. none: the
    /// transport's own
    pub class: Option<u8>,
    /// port of the host that it leaves at, for a transport with `Transport::USES_FLOW_PORT`. none:
    /// the transport picks
    pub port: Option<u32>,
    /// what it means to the applications, which get it with the flow
    pub tag: u64,
}

impl Flow {
    pub const fn new(dst: HostId, id: u32, size: u64) -> Flow {
        Flow {
            dst,
            id,
            size,
            class: None,
            port: None,
            tag: 0,
        }
    }

    /// `T` can give it what it asks for
    pub(super) fn check<T: Transport>(&self) {
        let class = self.class.unwrap_or(0);
        assert!(
            usize::from(class) < CLASSES,
            "flow {} asks for class {class}, and the classes of a port are 0 to 31",
            self.id
        );
        assert!(
            self.class.is_none() || T::USES_FLOW_CLASS,
            "flow {} asks for a traffic class, and its transport picks them itself",
            self.id
        );
        assert!(
            self.port.is_none() || T::USES_FLOW_PORT,
            "flow {} asks for a port, and its transport picks that itself",
            self.id
        );
    }

    /// packets it takes at `mss` payload bytes each. panics if they are too many to count
    pub(super) fn packets(&self, mss: u32) -> u32 {
        let packets = self.size.div_ceil(mss.into());
        u32::try_from(packets).unwrap_or_else(|_| {
            let Flow { id, size, .. } = self;
            panic!("flow {id} of {size} bytes takes {packets} packets, and 2^32 - 1 can be counted")
        })
    }
}

/// the protocol at a host. a port is named by its number at the host
pub trait Transport: Sized + Send {
    type Header: Hash + Clone + Send;
    type Timer: Hash + Clone + Send;
    type Record: Send;

    /// packets between two hosts have to take the same links in both directions, if they have
    /// the same entropy value. a network where they do not is not built
    const NEEDS_SYMMETRIC_ROUTES: bool = false;
    /// data goes in the class that `Flow::class` names. without it a flow that names one panics
    const USES_FLOW_CLASS: bool = false;
    /// a flow leaves at the port that `Flow::port` names. without it a flow that names one panics
    const USES_FLOW_PORT: bool = false;
    /// `false`: there is no `init`, and a host has an event less
    const HANDLES_INIT: bool = true;

    /// most ports that its host can have, as it sends and receives at all of them. none: it knows
    /// port 0 alone, and `PerPort` gives each port a transport
    fn max_ports(&self) -> Option<u32> {
        None
    }
    /// `other` is that of the host before. parameters that are the same can be one copy for both,
    /// which stays in the cache
    fn share(&mut self, _other: &Self) {}
    /// a run begins, before the first flow
    fn init<N: Nic<Self>>(&mut self, _nic: &mut N) {}
    /// the application has `flow` to send
    fn start<N: Nic<Self>>(&mut self, flow: Flow, nic: &mut N);
    /// `packet` came in at `port`
    fn receive<N: Nic<Self>>(&mut self, port: u32, packet: Packet<Self::Header>, nic: &mut N);
    fn timer<N: Nic<Self>>(&mut self, timer: Self::Timer, nic: &mut N);
    /// what `Nic::notify_idle` or `Nic::notify_empty` asked for has come true at `port`
    fn port_idle<N: Nic<Self>>(&mut self, _port: u32, _nic: &mut N) {}
    /// the link of `port` has gone down, or up before its time. one that comes up at the
    /// end of its time says so to a transport that asked for `port_idle`
    fn link_changed<N: Nic<Self>>(&mut self, _port: u32, _nic: &mut N) {}
}

/// a transport in a network whose programs send messages `M`. one that has nothing to do with
/// them writes `impl MessageHandler<M> for T {}`
#[diagnostic::on_unimplemented(
    message = "`{Self}` is no transport for a network with messages `{M}`",
    note = "one that has nothing to do with them needs `impl MessageHandler<{M}> for {Self} {{}}`"
)]
pub trait MessageHandler<M>: Transport {
    /// a message for this host. gives it back if it is for the application
    fn message<N: Nic<Self>>(&mut self, _from: Source, message: M, _nic: &mut N) -> Option<M> {
        Some(message)
    }
}

/// programs without messages
impl<T: Transport> MessageHandler<Infallible> for T {}

/// what a transport may do during one call. a port number the host does not have panics
pub trait Nic<T: Transport> {
    /// a packet can come twice: `Program::DUPLICATES_PACKETS` of the switches
    const HAS_DUPLICATES: bool = true;

    fn now(&self) -> Time;
    fn host(&self) -> HostId;
    fn ports(&self) -> u32;
    /// where `port` attaches: the source address of what it sends
    fn address(&self, port: u32) -> Address;
    /// where `host` attaches on the network of `port`: the destination address of what is sent to
    /// it from there. none if it does not
    fn remote_address(&self, port: u32, host: HostId) -> Option<Address> {
        self.directory().remote_address(self.address(port), host)
    }
    fn directory(&self) -> &Directory;
    fn send(&mut self, port: u32, packet: Packet<T::Header>) -> Admission;
    /// sends the answer to the packet being received, which reflects that packet's signal. in
    /// any other call it is `send`
    fn reply(&mut self, port: u32, packet: Packet<T::Header>) -> Admission;
    /// of the packet being received: from its own path, or reflected in an answer, from the
    /// path of the packet it answers. none if the switches' program has none
    fn signal(&self) -> Option<Signal>;
    /// queue length of `port`, in bytes
    fn queue_length(&self, port: u32) -> u64;
    /// of one traffic class
    fn class_queue_length(&self, port: u32, class: u8) -> u64;
    /// the link of `port` is up, for what the host sends
    fn is_up(&self, port: u32) -> bool;
    /// asks for `Transport::port_idle` once `port` has sent everything. nothing comes of it if
    /// it has already
    fn notify_idle(&mut self, port: u32);
    /// asks for `Transport::port_idle` once a packet has left `port` and it has none queued of one
    /// of `classes`. the port picks the next packet after that call. a transport that has one packet
    /// of each class there leaves the choice of the class to the port, and no class holds up another
    fn notify_empty(&mut self, port: u32, classes: Classes);
    fn timer(&mut self, delay: Duration, timer: T::Timer);
    fn record(&mut self, record: impl Fn() -> T::Record);
    /// tells the application that the transport is done with `flow`, which it started
    fn sent(&mut self, flow: Flow);
    /// tells the application that a flow has arrived in full
    fn received(&mut self, flow: ReceivedFlow);
}

/// `Nic::remote_address`, where a flow needs one
pub(super) fn resolve<T: Transport>(nic: &impl Nic<T>, port: u32, host: HostId) -> Address {
    nic.remote_address(port, host).unwrap_or_else(|| {
        let own = nic.host().0;
        panic!(
            "a flow from host {own} to host {}, which is not on the network of port {port}",
            host.0
        )
    })
}

/// the port that `flow` leaves at: the one that it names, or one that leads to its destination, by its
/// id if there are several
pub(super) fn port_of<T: Transport>(flow: &Flow, nic: &impl Nic<T>) -> u32 {
    match flow.port {
        // under `PerPort` a transport has one port, and the flow the number that the host knows
        Some(port) if nic.ports() > 1 => port,
        _ => {
            let ports = ports_to(nic, flow.dst);
            let place = (flow.id as usize).checked_rem(ports.len());
            place.map_or(0, |place| ports[place])
        }
    }
}

/// the ports that lead to `host`, by the numbers that the transport knows (`Directory::ports`)
pub(super) fn ports_to<T: Transport>(nic: &impl Nic<T>, host: HostId) -> Vec<u32> {
    match nic.ports() {
        1 => nic.remote_address(0, host).map(|_| 0).into_iter().collect(),
        _ => nic.directory().ports(nic.host(), host).collect(),
    }
}

/// `T` and `A`: of the transport and of the application
#[derive(Clone)]
enum Timer<T, A> {
    Transport(T),
    App(A),
    /// the link of this port is up again, unless another outage has come since
    LinkUp(u32),
}

type TimerOf<T, A, M> = Timer<<T as Transport>::Timer, <A as Application<M>>::Timer>;

#[derive(Clone)]
pub struct HostNode<T: Transport, A: Application<S::Message> = (), S: Program<T::Header> = ()> {
    stack: Stack<T, A, S>,
    timers: Timers<TimerOf<T, A, S::Message>>,
}

/// all of a host but its timers
#[derive(Clone)]
struct Stack<T: Transport, A, S: Program<T::Header>> {
    link: LinkLayer<S::Shim>,
    transport: T,
    app: A,
    flows: Flows,
}

/// what is below the transport
#[derive(Clone)]
struct LinkLayer<G> {
    id: HostId,
    ports: Ports<G>,
    credits: Option<Box<Credits>>,
    /// nothing comes after this before a CC_Update has left, or the visit has ended
    limit: Time,
    directory: Arc<Directory>,
    /// what the transport told the application in the call being handled
    notices: Vec<Notice>,
    /// none until a link is cut
    cuts: Option<Box<Cuts>>,
}

/// the flows the application has started
#[derive(Clone, Default)]
struct Flows {
    /// the id of the latest
    last: Option<u32>,
    started: usize,
    /// how many of them the transport is done with
    sent: usize,
}

/// a port of the host, and the address it has at the switch
#[derive(Clone)]
struct Attached<G> {
    address: Address,
    port: Port<G>,
    /// when the transport wants `port_idle`
    notify: Notify,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Notify {
    Never,
    /// once a packet has left and nothing is queued of one of these classes
    Empty(u32),
    /// once everything has
    Idle,
}

/// one port is held in the host itself: most hosts have one, and a pointer to follow is
/// a cache miss
#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
enum Ports<G> {
    One(Attached<G>),
    Many(Box<[Attached<G>]>),
}

impl<G: Copy> Ports<G> {
    #[inline(always)]
    fn all(&self) -> &[Attached<G>] {
        match self {
            Ports::One(port) => std::slice::from_ref(port),
            Ports::Many(ports) => ports,
        }
    }

    /// the port that is due first (`Port::due`), and when
    #[inline(always)]
    fn due(&self) -> (u32, Time) {
        match self {
            Ports::One(port) => (0, port.port.due()),
            Ports::Many(ports) => {
                let dues = ports.iter().map(|port| port.port.due());
                let due = (0..).zip(dues).min_by_key(|(_, time)| *time);
                due.unwrap_or((0, Time::MAX))
            }
        }
    }
}

impl<G: Copy> PortsOf<G> for Ports<G> {
    fn port(&mut self, number: u32) -> &mut Port<G> {
        &mut self[number].port
    }
}

impl<G: Copy> std::ops::Index<u32> for Ports<G> {
    type Output = Attached<G>;

    #[inline(always)]
    fn index(&self, port: u32) -> &Attached<G> {
        &self.all()[port as usize]
    }
}

impl<G: Copy> std::ops::IndexMut<u32> for Ports<G> {
    #[inline(always)]
    fn index_mut(&mut self, port: u32) -> &mut Attached<G> {
        let ports = match self {
            Ports::One(port) => std::slice::from_mut(port),
            Ports::Many(ports) => ports,
        };
        &mut ports[port as usize]
    }
}

#[derive(Clone, Copy)]
enum Notice {
    Sent(Flow),
    Received(ReceivedFlow),
}

type EffectsOf<'a, T, A, S> = Effects<
    'a,
    Frame<<S as Program<<T as Transport>::Header>>::Shim>,
    HeadersOf<<T as Transport>::Header, S>,
    TimerOf<T, A, <S as Program<<T as Transport>::Header>>::Message>,
    RecordOf<T, A, S>,
>;

/// the host as its transport sees it, for one call
struct NicContext<'a, 'b, T: Transport, A: Application<S::Message>, S: Program<T::Header>> {
    now: Time,
    link: &'a mut LinkLayer<S::Shim>,
    /// of the packet being received
    shim: S::Shim,
    out: &'a mut EffectsOf<'b, T, A, S>,
}

/// the host as its application sees it, for one call
struct HostContext<'a, 'b, T: Transport, A: Application<S::Message>, S: Program<T::Header>> {
    transport: &'a mut T,
    flows: &'a mut Flows,
    nic: NicContext<'a, 'b, T, A, S>,
}

impl<T: Transport, A: Application<S::Message>, S: Program<T::Header>> HostNode<T, A, S> {
    /// each port with the address it attaches at. port `n` sends on outgoing edge `n` and
    /// hears incoming edge `n`
    pub(super) fn new(
        id: HostId,
        ports: Vec<(Address, Port<S::Shim>)>,
        credits: Option<Box<Credits>>,
        (transport, app): (T, A),
        directory: Arc<Directory>,
    ) -> HostNode<T, A, S> {
        let numbered = Port::are_numbered(ports.iter().map(|(_, port)| port));
        assert!(numbered, "port n of a host has number n");
        let attached = |(address, port)| Attached {
            address,
            port,
            notify: Notify::Never,
        };
        let mut ports: Vec<_> = ports.into_iter().map(attached).collect();
        let ports = match ports.len() {
            1 => Ports::One(ports.remove(0)),
            _ => Ports::Many(ports.into()),
        };
        HostNode {
            stack: Stack {
                link: LinkLayer {
                    id,
                    ports,
                    credits,
                    limit: Time::ZERO,
                    directory,
                    notices: Vec::new(),
                    cuts: None,
                },
                transport,
                app,
                flows: Flows::default(),
            },
            timers: Timers::default(),
        }
    }

    pub fn transport(&self) -> &T {
        &self.stack.transport
    }

    pub fn app(&self) -> &A {
        &self.stack.app
    }

    /// as `Switch::credits_used`
    pub fn credits_used(&self, port: u32, class: u8) -> Option<u32> {
        self.stack.link.credits.as_ref()?.used(port, class)
    }

    /// flows the application has started and the transport is not done with. what is left
    /// when a run has no more events never ends: its packets were lost and nothing sends
    /// them again
    pub fn unfinished_flows(&self) -> usize {
        self.stack.flows.started - self.stack.flows.sent
    }

    /// panics if the host has no such port
    pub fn port(&self, port: u32) -> &Port<S::Shim> {
        &self.stack.link.ports[port].port
    }

    pub fn ports(&self) -> impl Iterator<Item = &Port<S::Shim>> {
        self.stack.link.ports.all().iter().map(|at| &at.port)
    }

    #[inline(always)]
    pub(super) fn visit(
        &mut self,
        inbox: &mut InboxOf<Device<T, A, S>>,
        out: &mut OutboxOf<Device<T, A, S>>,
    ) -> Time
    where
        T: MessageHandler<<S as Program<<T as Transport>::Header>>::Message>,
    {
        out.bodies.fetch(inbox);
        inbox.sort();
        self.stack.link.limit = inbox.until().min(self.stack.link.cc_update());
        loop {
            if let Some(next) = self.run_to_input(inbox, out) {
                return next;
            }
            self.take_input(inbox, out);
        }
    }

    /// all before the next input, and when the host has more to do if there is none. inputs are
    /// few, and the loop is faster without what they do
    #[inline(always)]
    fn run_to_input(
        &mut self,
        inbox: &mut InboxOf<Device<T, A, S>>,
        out: &mut OutboxOf<Device<T, A, S>>,
    ) -> Option<Time>
    where
        T: MessageHandler<<S as Program<<T as Transport>::Header>>::Message>,
    {
        let HostNode { stack, timers } = self;
        // as `kernel::handle`, with the ports ahead of the timers
        loop {
            let (port, due) = stack.link.ports.due();
            let (input, timer, message) = (inbox.next_input(), timers.next(), inbox.next_message());
            let now = input.min(message).min(due).min(timer);
            if now > stack.link.limit || out.has_violation() {
                let until = inbox.until();
                let cc_update = stack.link.cc_update();
                if cc_update < now && cc_update <= until {
                    let effects = &mut Effects::new(cc_update, timers, out);
                    stack.link.synchronize(cc_update, until, effects);
                    // what was due may be so later
                    continue;
                }
                return Some(due.min(timer).min(stack.link.tell(until, out)));
            }
            if now == input {
                return None;
            }
            if now == message {
                if let Some(delivery) = inbox.message() {
                    stack.receive(&delivery, &mut Effects::new(now, timers, out));
                }
            } else {
                out.count_event(now);
                if now == due {
                    stack.tx_done(now, port, &mut Effects::new(now, timers, out));
                } else if let Some(timer) = timers.pop() {
                    stack.timer(now, timer, &mut Effects::new(now, timers, out));
                }
            }
        }
    }

    #[inline(never)]
    fn take_input(
        &mut self,
        inbox: &mut InboxOf<Device<T, A, S>>,
        out: &mut OutboxOf<Device<T, A, S>>,
    ) where
        T: MessageHandler<<S as Program<<T as Transport>::Header>>::Message>,
    {
        if let Some((now, input)) = inbox.input() {
            (self.stack).input(now, input, &mut Effects::new(now, &mut self.timers, out));
        }
    }
}

impl<G: Copy> LinkLayer<G> {
    /// when a CC_Update leaves
    #[inline(always)]
    fn cc_update(&self) -> Time {
        let credits = self.credits.as_ref();
        credits.map_or(Time::MAX, |credits| credits.cc_update())
    }

    /// a circuit can lead to another fiber of this host than the one that a packet names, and no
    /// switch on the way has looked at the name
    #[cold]
    fn is_own_fiber(&self, port: u32, dst: Address) -> bool {
        let directory = &self.directory;
        directory.is_fiber(self.ports[port].address) && directory.host(dst) == Some(self.id)
    }

    #[cold]
    fn synchronize(&mut self, now: Time, until: Time, out: &mut impl Wire<Shim = G>) {
        if let Some(credits) = &mut self.credits {
            credits.synchronize(now, &mut self.ports, out);
            self.limit = until.min(credits.cc_update());
        }
    }

    /// `Credits::tell`
    #[inline(always)]
    fn tell<B, R>(&mut self, until: Time, out: &mut Outbox<Frame<G>, B, R>) -> Time {
        let credits = self.credits.as_mut();
        credits.map_or(Time::MAX, |credits| credits.tell(until, out))
    }
}

impl<T: Transport, A: Application<S::Message>, S: Program<T::Header>> Stack<T, A, S> {
    fn input(&mut self, now: Time, input: InputOf<T, A, S>, out: &mut EffectsOf<T, A, S>) {
        match input {
            Input::App(input) => self.start(now, input, out),
            Input::Init => self.begin(now, out),
            Input::LinkCut { port, until } => {
                let LinkLayer { cuts, ports, .. } = &mut self.link;
                let cuts = cuts.get_or_insert_default();
                cuts.begin(now, &ports[port].port, port, until);
                let (_, mut host) = self.parts(now, out);
                host.nic.serve(port, |at, _| at.begin_cut(now, until));
            }
            Input::TxLoss { port, until, loss } => {
                self.link.ports[port].port.begin_link_loss(until, loss);
            }
            Input::LinkDown { port, outage } => self.link_down(now, port, outage, out),
            Input::LinkSpeed { port, speed } => {
                self.link.ports[port].port.set_speed(now, speed, out);
            }
            _ => {}
        }
    }

    fn parts<'a, 'b>(
        &'a mut self,
        now: Time,
        out: &'a mut EffectsOf<'b, T, A, S>,
    ) -> (&'a mut A, HostContext<'a, 'b, T, A, S>) {
        let nic = NicContext {
            now,
            link: &mut self.link,
            shim: S::Shim::default(),
            out,
        };
        let host = HostContext {
            transport: &mut self.transport,
            flows: &mut self.flows,
            nic,
        };
        (&mut self.app, host)
    }

    /// tells the application what the transport reported, and what that led to in turn
    #[inline(always)]
    fn settle(&mut self, now: Time, out: &mut EffectsOf<T, A, S>) {
        if !self.link.notices.is_empty() {
            self.report(now, out);
        }
    }

    #[inline(never)]
    fn report(&mut self, now: Time, out: &mut EffectsOf<T, A, S>) {
        let mut next = 0;
        while let Some(notice) = self.link.notices.get(next).copied() {
            next += 1;
            let (app, mut host) = self.parts(now, out);
            match notice {
                Notice::Sent(flow) => {
                    host.flows.sent += 1;
                    app.sent(flow, &mut host);
                }
                Notice::Received(flow) => app.received(flow, &mut host),
            }
        }
        self.link.notices.clear();
    }

    #[inline(always)]
    fn receive(&mut self, delivery: &Delivery<Frame<S::Shim>>, out: &mut EffectsOf<T, A, S>)
    where
        T: MessageHandler<<S as Program<<T as Transport>::Header>>::Message>,
    {
        let (now, port) = (delivery.time, delivery.from.0);
        let (Frame::Packet(packet), Some(headers)) = (&delivery.message, delivery.body) else {
            return self.receive_control(delivery, out);
        };
        let headers = out.bodies().take(headers);
        let LinkLayer { cuts, ports, .. } = &self.link;
        if let Some(cuts) = cuts
            && cuts.may_hit(now)
            && cuts.hit(now, &ports[port].port, port, packet.bytes())
        {
            return out.lost(now, || Loss::of(packet, LossReason::LinkCut, Some(port)));
        }
        let (_, mut host) = self.parts(now, out);
        host.nic.arrives(port, packet.class(), packet.bytes());
        let dst = packet.dst();
        match headers {
            _ if host.nic.link.ports[port].address != dst
                && !dst.is_link_local()
                && !host.nic.link.is_own_fiber(port, dst) =>
            {
                let loss = || Loss::of(packet, LossReason::Unroutable, None);
                return host.nic.out.lost(now, loss);
            }
            Headers::Message(message) => {
                let device = host.nic.link.directory.device(packet.src());
                let from = Source { port, device };
                if let Some(message) = host.transport.message(from, message, &mut host.nic) {
                    let (app, mut host) = self.parts(now, out);
                    app.message(from, message, &mut host);
                }
            }
            Headers::Transport(header) => {
                host.nic.shim = packet.shim;
                let packet = packet.with(header);
                host.transport.receive(port, packet, &mut host.nic);
            }
            Headers::Connect(_) => {}
        }
        self.settle(now, out);
    }

    /// what is no packet
    #[inline(never)]
    fn receive_control(
        &mut self,
        delivery: &Delivery<Frame<S::Shim>>,
        out: &mut EffectsOf<T, A, S>,
    ) {
        let (now, port) = (delivery.time, delivery.from.0);
        if let Frame::Control(Control::LossOfSignal { until, packets }) = delivery.message {
            let until = until.into();
            return self.link_down(now, port, Outage::Disabled { until, packets }, out);
        }
        if let Frame::Control(Control::LinkSpeed { per_8_bytes }) = delivery.message {
            let LinkLayer { cuts, ports, .. } = &mut self.link;
            let at = &mut ports[port].port;
            at.set_inbound_speed(per_8_bytes);
            if let Some(cuts) = cuts {
                cuts.at_speed(now, at, port);
            }
            return;
        }
        let (_, mut host) = self.parts(now, out);
        match delivery.message {
            Frame::Control(Control::Pause { class, paused }) => {
                let pause = (host.nic.link.ports[port].port.queue_of(class), paused);
                host.nic.serve(port, |port, wire| {
                    port.pause(now, HeldBy::FarEnd, pause, wire);
                });
                let at = &mut host.nic.link.ports[port];
                if at.notify != Notify::Never {
                    at.port.call_back(now, host.nic.out);
                }
            }
            Frame::Control(Control::Credits(update, counts)) => {
                host.nic.credits(port, update, counts, host.transport);
            }
            Frame::Control(
                Control::Connect(_) | Control::LossOfSignal { .. } | Control::LinkSpeed { .. },
            )
            | Frame::Packet(_) => {}
        }
        if let Some(headers) = delivery.body {
            out.free(headers);
        }
        self.settle(now, out);
    }

    fn timer(&mut self, now: Time, timer: TimerOf<T, A, S::Message>, out: &mut EffectsOf<T, A, S>) {
        let (app, mut host) = self.parts(now, out);
        match timer {
            Timer::Transport(timer) => host.transport.timer(timer, &mut host.nic),
            Timer::App(timer) => app.timer(timer, &mut host),
            Timer::LinkUp(port) => {
                if host.nic.link.ports[port].port.up_at() == now {
                    app.link_changed(port, &mut host);
                }
            }
        }
        self.settle(now, out);
    }

    #[inline(always)]
    fn tx_done(&mut self, now: Time, port: u32, out: &mut EffectsOf<T, A, S>) {
        let (_, mut host) = self.parts(now, out);
        host.nic.sent(port, host.transport);
        let freed = host.nic.serve(port, |port, wire| port.tx_done(now, wire));
        host.nic.freed(port, freed, host.transport);
        self.settle(now, out);
    }

    fn begin(&mut self, now: Time, out: &mut EffectsOf<T, A, S>) {
        let (_, mut host) = self.parts(now, out);
        host.transport.init(&mut host.nic);
        self.settle(now, out);
    }

    fn start(&mut self, now: Time, input: A::Input, out: &mut EffectsOf<T, A, S>) {
        let (app, mut host) = self.parts(now, out);
        app.input(input, &mut host);
        self.settle(now, out);
    }

    fn link_down(&mut self, now: Time, port: u32, outage: Outage, out: &mut EffectsOf<T, A, S>) {
        let (app, mut host) = self.parts(now, out);
        let freed = host
            .nic
            .serve(port, |port, wire| port.link_down(now, outage, wire));
        let emptied = freed || outage.drops(now);
        host.nic.freed(port, emptied, host.transport);
        host.transport.link_changed(port, &mut host.nic);
        if A::HANDLES_LINK_CHANGED {
            let up_at = host.nic.link.ports[port].port.up_at();
            if now < up_at && up_at < Time::MAX {
                host.nic.out.timer(up_at - now, Timer::LinkUp(port));
            }
            app.link_changed(port, &mut host);
        }
        self.settle(now, out);
    }
}

impl<'b, T: Transport, A: Application<S::Message>, S: Program<T::Header>>
    NicContext<'_, 'b, T, A, S>
{
    /// `next` may send one packet of `port`
    #[inline(always)]
    fn serve<R>(
        &mut self,
        port: u32,
        next: impl FnOnce(&mut Port<S::Shim>, &mut EffectsOf<'b, T, A, S>) -> R,
    ) -> R {
        let LinkLayer {
            ports,
            credits,
            limit,
            ..
        } = &mut *self.link;
        let (at, mut credits) = (&mut ports[port].port, credits.as_mut());
        let own = credits
            .as_mut()
            .map(|credits| credits.before(self.now, port, at));
        let done = next(at, self.out);
        if let Some((credits, own)) = credits.zip(own) {
            credits.after(self.now, port, at, own);
            *limit = credits.cc_update().min(*limit);
        }
        done
    }

    /// the port to `device`, and where it attaches
    fn way(&self, device: DeviceId) -> (u32, Address) {
        let LinkLayer { id, directory, .. } = &*self.link;
        let way = directory.port_to(*id, device);
        way.unwrap_or_else(|| panic!("host {} has no way to {device:?}", id.0))
    }

    /// a packet that is not of the transport
    fn send_control(
        &mut self,
        port: u32,
        (dst, class, bytes): (Address, u8, u32),
        headers: HeadersOf<T::Header, S>,
    ) {
        let src = self.link.ports[port].address;
        let packet = Packet {
            class,
            ..Packet::new(dst, src, bytes, headers)
        };
        let (fields, headers) = packet.describe();
        self.enqueue(port, fields.with_shim(S::Shim::default()), headers);
    }

    #[inline(always)]
    fn send_packet(&mut self, port: u32, packet: Packet<T::Header>, shim: S::Shim) -> Admission {
        let (fields, header) = packet.split();
        self.enqueue(port, fields.with_shim(shim), Headers::Transport(header))
    }

    #[inline(always)]
    fn enqueue(
        &mut self,
        port: u32,
        mut packet: Fields<S::Shim>,
        headers: HeadersOf<T::Header, S>,
    ) -> Admission {
        let headers = self.out.bodies().put(headers);
        let class = packet.class();
        let packet = (&mut packet, headers);
        let LinkLayer {
            ports,
            credits,
            limit,
            ..
        } = &mut *self.link;
        let (at, mut credits) = (&mut ports[port].port, credits.as_mut());
        let own = credits
            .as_mut()
            .map(|credits| credits.before_packet(self.now, port, at, packet.0));
        let queue = match own {
            None => at.queue_of(class),
            Some(_) => class,
        };
        let admission = at.admit(self.now, queue, packet, |_, _| u64::MAX, self.out);
        if let Some((credits, own)) = credits.zip(own) {
            credits.after(self.now, port, at, own);
            *limit = credits.cc_update().min(*limit);
        }
        admission
    }

    /// a packet has come in at `port`. a host has room for the next at once
    #[inline(always)]
    fn arrives(&mut self, port: u32, class: u8, bytes: u32) {
        if let Some(credits) = &mut self.link.credits {
            credits.takes(self.now, port, (class, bytes));
        }
    }

    /// a credit update has come to `port`: from the edge for control ordered sets, whose
    /// numbers come after those of the ports, or from that for packets
    fn credits(
        &mut self,
        from: u32,
        update: CreditUpdate,
        counts: CreditCounts,
        transport: &mut T,
    ) {
        let LinkLayer { ports, credits, .. } = &mut *self.link;
        let Some(credits) = credits else {
            return;
        };
        match update {
            CreditUpdate::Freed => {
                let port = from - ports.all().len() as u32;
                if credits.returned(port, &mut ports[port].port, counts) {
                    let now = self.now;
                    let freed = self.serve(port, |port, wire| port.resume(now, wire));
                    self.freed(port, freed, transport);
                }
            }
            CreditUpdate::Consumed => {
                credits.synchronized(self.now, from, counts);
            }
        }
    }

    fn notify(&mut self, port: u32, when: Notify) {
        let at = &mut self.link.ports[port];
        at.notify = when;
        at.port.call_back(self.now, self.out);
    }

    /// a packet may have left `port`, which is about to pick the next: what the transport sends
    /// takes part. if nothing is queued `freed` is soon enough
    #[inline(always)]
    fn sent(&mut self, port: u32, transport: &mut T) {
        let at = &mut self.link.ports[port];
        if let Notify::Empty(classes) = at.notify
            && at.port.queue_length() > 0
            && at.port.lacks(classes)
            && at.port.has_sent(self.now)
        {
            at.notify = Notify::Never;
            transport.port_idle(port, self);
        }
    }

    fn freed(&mut self, port: u32, freed: bool, transport: &mut T) {
        let at = &mut self.link.ports[port];
        if !freed || at.notify == Notify::Never {
            return;
        }
        let waits = at.port.queue_length() > 0;
        if at.notify == Notify::Idle && waits {
            return;
        }
        // a packet may have started just now
        if at.port.call_back(self.now, self.out) || waits {
            return;
        }
        at.notify = Notify::Never;
        transport.port_idle(port, self);
    }
}

impl<T: Transport, A: Application<S::Message>, S: Program<T::Header>> Nic<T>
    for NicContext<'_, '_, T, A, S>
{
    const HAS_DUPLICATES: bool = S::DUPLICATES_PACKETS;

    fn now(&self) -> Time {
        self.now
    }

    fn host(&self) -> HostId {
        self.link.id
    }

    fn ports(&self) -> u32 {
        self.link.ports.all().len() as u32
    }

    fn address(&self, port: u32) -> Address {
        self.link.ports[port].address
    }

    fn directory(&self) -> &Directory {
        &self.link.directory
    }

    #[inline(always)]
    fn send(&mut self, port: u32, packet: Packet<T::Header>) -> Admission {
        self.send_packet(port, packet, S::Shim::default())
    }

    #[inline(always)]
    fn reply(&mut self, port: u32, packet: Packet<T::Header>) -> Admission {
        self.send_packet(port, packet, S::reflect(&self.shim))
    }

    #[inline(always)]
    fn signal(&self) -> Option<Signal> {
        S::signal(&self.shim)
    }

    fn queue_length(&self, port: u32) -> u64 {
        self.link.ports[port].port.queue_length()
    }

    fn class_queue_length(&self, port: u32, class: u8) -> u64 {
        let port = &self.link.ports[port].port;
        port.class_queue_length(port.queue_of(class))
    }

    fn is_up(&self, port: u32) -> bool {
        self.link.ports[port].port.is_up(self.now)
    }

    fn notify_idle(&mut self, port: u32) {
        self.notify(port, Notify::Idle);
    }

    fn notify_empty(&mut self, port: u32, classes: Classes) {
        let queues = self.link.ports[port].port.queues_of(classes.bits());
        self.notify(port, Notify::Empty(queues));
    }

    fn timer(&mut self, delay: Duration, timer: T::Timer) {
        self.out.timer(delay, Timer::Transport(timer));
    }

    fn record(&mut self, record: impl Fn() -> T::Record) {
        self.out.record(|| Record::Transport(record()));
    }

    fn sent(&mut self, flow: Flow) {
        self.link.notices.push(Notice::Sent(flow));
    }

    fn received(&mut self, flow: ReceivedFlow) {
        self.link.notices.push(Notice::Received(flow));
    }
}

impl<T, A, S> Host<A, S::Message> for HostContext<'_, '_, T, A, S>
where
    T: Transport,
    A: Application<S::Message>,
    S: Program<T::Header>,
{
    fn now(&self) -> Time {
        self.nic.now
    }

    fn id(&self) -> HostId {
        self.nic.link.id
    }

    fn is_up(&self, port: u32) -> bool {
        Nic::is_up(&self.nic, port)
    }

    fn start(&mut self, flow: Flow) {
        let (host, id) = (self.nic.link.id.0, flow.id);
        assert!(
            flow.size > 0,
            "host {host} starts flow {id}, which has no bytes"
        );
        if let Some(last) = self.flows.last.replace(id).filter(|last| id <= *last) {
            panic!("host {host} starts flow {id} after flow {last}, and ids go up");
        }
        let ports = self.nic.ports();
        if let Some(port) = flow.port.filter(|port| *port >= ports) {
            panic!("host {host} starts flow {id} at port {port}, and has {ports} of them");
        }
        self.flows.started += 1;
        flow.check::<T>();
        self.transport.start(flow, &mut self.nic);
    }

    fn send_message(
        &mut self,
        to: impl Into<Destination>,
        class: u8,
        bytes: u32,
        message: S::Message,
    ) {
        let (port, dst) = match to.into() {
            Destination::Port(port) => (port, Address::LINK),
            Destination::Device(device) => self.nic.way(device),
        };
        (self.nic).send_control(port, (dst, class, bytes), Headers::Message(message));
    }

    fn connect(&mut self, ocs: OcsId, connections: Connections) {
        let (port, dst) = self.nic.way(ocs.into());
        let bytes = CONTROL + 8 * connections.len() as u32;
        (self.nic).send_control(port, (dst, 0, bytes), Headers::Connect(connections));
    }

    fn timer(&mut self, delay: Duration, timer: A::Timer) {
        self.nic.out.timer(delay, Timer::App(timer));
    }

    fn record(&mut self, record: impl Fn() -> A::Record) {
        self.nic.out.record(|| Record::App(record()));
    }
}
