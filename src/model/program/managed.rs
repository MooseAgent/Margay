//! the traffic manager of a switch: what becomes of a packet between its port, which any program
//! may pick, and the wire. `Managed` is a program with a traffic manager behind it, as a switch
//! chip has one behind its ingress pipeline

use super::{Asic, Descriptor, Events, HeadersOf, Hop, Program, Signal};
use crate::kernel::{Duration, Time};
use crate::model::directory::{Destination, Directory, Source};
use crate::model::either::Either;
use crate::model::packet::{Address, Connections, Packet, SwitchId};
use crate::model::port::{Admission, PortView};
use crate::model::random::Random;
use crate::model::routes::Routes;
use std::hash::Hash;
use std::marker::PhantomData;

/// all packets go by it on their way into the queues of a switch, those that the switch makes too.
/// what `EVENTS` does not name is not called
pub trait TrafficManager<H>: Clone + Send {
    type Timer: Hash + Clone + Send;
    /// what `egress` keeps of each port, as `Program::Registers`
    type Registers: Clone + Default + Send + 'static;

    /// `Events::ingress` if it handles `enqueue`, `Events::egress` and `Events::dequeued`
    const EVENTS: Events;

    /// `packet` is for the queues of `port`: `Queues::enqueue` with the bytes that its queue may
    /// hold
    #[inline(always)]
    fn enqueue<Q: Queues<H, Self>>(
        &mut self,
        port: u32,
        packet: Descriptor<Q::Shim>,
        queues: &mut Q,
    ) -> Admission {
        queues.enqueue(port, packet, u64::MAX)
    }
    /// `Program::dequeued`
    fn dequeued<Q: Queues<H, Self>>(&mut self, _port: u32, _class: u8, _queues: &mut Q) {}
    /// `Program::egress`
    #[inline(always)]
    fn egress<G, P: Hop<H, G>>(_registers: &mut Self::Registers, _hop: &mut P) {}
    /// `Program::registers`
    fn registers(&self, _switch: SwitchId, _port: u32) -> Self::Registers {
        Self::Registers::default()
    }
    fn timer<Q: Queues<H, Self>>(&mut self, _timer: Self::Timer, _queues: &mut Q) {}
}

/// the queues of a switch as its traffic manager sees them, during one call. all as in `Asic`
pub trait Queues<H, M: TrafficManager<H>> {
    /// that of the program
    type Shim: Copy;

    fn now(&self) -> Time;
    fn ports(&self) -> u32;
    fn port(&mut self, port: u32) -> PortView<'_, Self::Shim>;
    fn registers(&mut self, port: u32) -> &M::Registers;
    fn header(&mut self, packet: &Descriptor<Self::Shim>) -> Option<&mut H>;
    /// the program may have set a lower `threshold`
    fn enqueue(&mut self, port: u32, packet: Descriptor<Self::Shim>, threshold: u64) -> Admission;
    fn drop(&mut self, packet: Descriptor<Self::Shim>);
    fn pause_upstream(&mut self, port: u32, class: u8);
    fn resume_upstream(&mut self, port: u32, class: u8);
    fn free_buffer(&mut self) -> Option<u64>;
    fn timer(&mut self, delay: Duration, timer: M::Timer);
    fn random(&mut self) -> &mut Random;
}

/// program `P` picks the ports, and `M` says what their queues may hold. `Managed::new((),
/// manager)` is a switch that only forwards, with that traffic manager
#[derive(Clone, Debug)]
pub struct Managed<P, M> {
    program: P,
    manager: M,
    paused: Paused,
}

impl<P, M> Managed<P, M> {
    pub const fn new(program: P, manager: M) -> Managed<P, M> {
        Managed {
            program,
            manager,
            paused: Paused(Vec::new()),
        }
    }

    pub fn program(&self) -> &P {
        &self.program
    }

    pub fn manager(&self) -> &M {
        &self.manager
    }

    /// the program, and the switch as it sees it
    #[inline(always)]
    fn parts<'a, X>(&'a mut self, asic: &'a mut X) -> (&'a mut P, Behind<'a, P, M, X>) {
        let Managed {
            program,
            manager,
            paused,
        } = self;
        let behind = Behind {
            manager,
            paused,
            asic,
            program: PhantomData,
        };
        (program, behind)
    }

    /// the traffic manager, and the switch as it sees it
    #[inline(always)]
    fn queues<'a, X>(&'a mut self, asic: &'a mut X) -> (&'a mut M, View<'a, P, M, X>) {
        let view = View {
            paused: &mut self.paused,
            asic,
            threshold: u64::MAX,
            managed: PhantomData,
        };
        (&mut self.manager, view)
    }
}

/// by port, the classes that the program has paused at its far end, and those that the traffic
/// manager has: a class goes on once neither does
#[derive(Clone, Debug)]
struct Paused(Vec<[u32; 2]>);

const BY_PROGRAM: usize = 0;
const BY_MANAGER: usize = 1;

impl Paused {
    /// whether the far end is to hear of it
    fn set(&mut self, (port, class): (u32, u8), by: usize, paused: bool) -> bool {
        let port = port as usize;
        if self.0.len() <= port {
            self.0.resize(port + 1, [0; 2]);
        }
        let classes = &mut self.0[port];
        classes[by] = classes[by] & !(1 << class) | u32::from(paused) << class;
        classes[1 - by] >> class & 1 == 0
    }
}

impl<H, P: Program<H>, M: TrafficManager<H>> Program<H> for Managed<P, M> {
    type Shim = P::Shim;
    type Message = P::Message;
    type Timer = Either<P::Timer, M::Timer>;
    type Input = P::Input;
    type Record = P::Record;
    type Registers = (P::Registers, M::Registers);

    const EVENTS: Events = P::EVENTS.or(M::EVENTS);
    const SELECTS_NEXT_HOPS: bool = P::SELECTS_NEXT_HOPS;
    const READS_ENTROPY: bool = P::READS_ENTROPY;
    const DUPLICATES_PACKETS: bool = P::DUPLICATES_PACKETS;

    #[inline(always)]
    fn ingress<X: Asic<H, Self>>(&mut self, from: u32, packet: Descriptor<P::Shim>, asic: &mut X) {
        let (program, mut asic) = self.parts(asic);
        match P::EVENTS.has_ingress() {
            true => program.ingress(from, packet, &mut asic),
            false => asic.forward(packet),
        }
    }

    #[inline(always)]
    fn egress<Q: Hop<H, P::Shim>>(registers: &mut Self::Registers, hop: &mut Q) {
        if P::EVENTS.has_egress() {
            P::egress(&mut registers.0, hop);
        }
        if M::EVENTS.has_egress() {
            M::egress(&mut registers.1, hop);
        }
    }

    fn message<X: Asic<H, Self>>(&mut self, from: Source, message: P::Message, asic: &mut X) {
        let (program, mut asic) = self.parts(asic);
        program.message(from, message, &mut asic);
    }

    fn timer<X: Asic<H, Self>>(&mut self, timer: Self::Timer, asic: &mut X) {
        match timer {
            Either::First(timer) => {
                let (program, mut asic) = self.parts(asic);
                program.timer(timer, &mut asic);
            }
            Either::Second(timer) => {
                let (manager, mut queues) = self.queues(asic);
                manager.timer(timer, &mut queues);
            }
        }
    }

    fn input<X: Asic<H, Self>>(&mut self, input: P::Input, asic: &mut X) {
        let (program, mut asic) = self.parts(asic);
        program.input(input, &mut asic);
    }

    /// the traffic manager first: the program finds the room that the packet has left
    fn dequeued<X: Asic<H, Self>>(&mut self, port: u32, class: u8, asic: &mut X) {
        if M::EVENTS.has_dequeued() {
            let (manager, mut queues) = self.queues(asic);
            manager.dequeued(port, class, &mut queues);
        }
        if P::EVENTS.has_dequeued() {
            let (program, mut asic) = self.parts(asic);
            program.dequeued(port, class, &mut asic);
        }
    }

    fn port_idle<X: Asic<H, Self>>(&mut self, port: u32, asic: &mut X) {
        let (program, mut asic) = self.parts(asic);
        program.port_idle(port, &mut asic);
    }

    fn link_changed<X: Asic<H, Self>>(&mut self, port: u32, asic: &mut X) {
        let (program, mut asic) = self.parts(asic);
        program.link_changed(port, &mut asic);
    }

    fn check(&self, directory: &Directory) -> Result<(), String> {
        self.program.check(directory)
    }

    fn registers(&self, switch: SwitchId, port: u32) -> Self::Registers {
        (
            self.program.registers(switch, port),
            self.manager.registers(switch, port),
        )
    }

    fn signal(shim: &P::Shim) -> Option<Signal> {
        P::signal(shim)
    }

    fn reflect(shim: &P::Shim) -> P::Shim {
        P::reflect(shim)
    }
}

/// the switch as the traffic manager `M` of a `Managed` sees it
struct View<'a, P, M, X> {
    paused: &'a mut Paused,
    asic: &'a mut X,
    /// that of the program, for the packet at hand
    threshold: u64,
    managed: PhantomData<fn() -> (P, M)>,
}

impl<H, P, M, X> Queues<H, M> for View<'_, P, M, X>
where
    P: Program<H>,
    M: TrafficManager<H>,
    X: Asic<H, Managed<P, M>>,
{
    type Shim = P::Shim;

    fn now(&self) -> Time {
        self.asic.now()
    }

    #[inline(always)]
    fn ports(&self) -> u32 {
        self.asic.ports()
    }

    #[inline(always)]
    fn port(&mut self, port: u32) -> PortView<'_, P::Shim> {
        self.asic.port(port)
    }

    #[inline(always)]
    fn registers(&mut self, port: u32) -> &M::Registers {
        &self.asic.registers(port).1
    }

    #[inline(always)]
    fn header(&mut self, packet: &Descriptor<P::Shim>) -> Option<&mut H> {
        self.asic.header(packet)
    }

    #[inline(always)]
    fn enqueue(&mut self, port: u32, packet: Descriptor<P::Shim>, threshold: u64) -> Admission {
        let threshold = threshold.min(self.threshold);
        self.asic.enqueue(port, packet, threshold)
    }

    fn drop(&mut self, packet: Descriptor<P::Shim>) {
        self.asic.drop(packet);
    }

    fn pause_upstream(&mut self, port: u32, class: u8) {
        if self.paused.set((port, class), BY_MANAGER, true) {
            self.asic.pause_upstream(port, class);
        }
    }

    fn resume_upstream(&mut self, port: u32, class: u8) {
        if self.paused.set((port, class), BY_MANAGER, false) {
            self.asic.resume_upstream(port, class);
        }
    }

    #[inline(always)]
    fn free_buffer(&mut self) -> Option<u64> {
        self.asic.free_buffer()
    }

    fn timer(&mut self, delay: Duration, timer: M::Timer) {
        self.asic.timer(delay, Either::Second(timer));
    }

    fn random(&mut self) -> &mut Random {
        self.asic.random()
    }
}

/// the switch as the program `P` of a `Managed` sees it: what it sends goes by the traffic manager
struct Behind<'a, P, M, X> {
    manager: &'a mut M,
    paused: &'a mut Paused,
    asic: &'a mut X,
    program: PhantomData<fn() -> P>,
}

impl<H, P, M, X> Asic<H, P> for Behind<'_, P, M, X>
where
    P: Program<H>,
    M: TrafficManager<H>,
    X: Asic<H, Managed<P, M>>,
{
    #[inline(always)]
    fn enqueue(&mut self, port: u32, packet: Descriptor<P::Shim>, threshold: u64) -> Admission {
        let queues = &mut View::<P, M, X> {
            paused: self.paused,
            asic: self.asic,
            threshold,
            managed: PhantomData,
        };
        match M::EVENTS.has_ingress() {
            true => self.manager.enqueue(port, packet, queues),
            false => queues.enqueue(port, packet, u64::MAX),
        }
    }

    #[inline(always)]
    fn send(&mut self, port: u32, packet: Descriptor<P::Shim>) {
        if M::EVENTS.has_ingress() {
            self.enqueue(port, packet, u64::MAX);
        } else {
            self.asic.send(port, packet);
        }
    }

    #[inline(always)]
    fn now(&self) -> Time {
        self.asic.now()
    }

    fn switch(&self) -> SwitchId {
        self.asic.switch()
    }

    #[inline(always)]
    fn next_hops(&self, dst: Address) -> &[u32] {
        self.asic.next_hops(dst)
    }

    fn routes(&self) -> &Routes {
        self.asic.routes()
    }

    fn set_routes(&mut self, routes: Routes) {
        self.asic.set_routes(routes);
    }

    #[inline(always)]
    fn ports(&self) -> u32 {
        self.asic.ports()
    }

    #[inline(always)]
    fn port(&mut self, port: u32) -> PortView<'_, P::Shim> {
        self.asic.port(port)
    }

    #[inline(always)]
    fn registers(&mut self, port: u32) -> &P::Registers {
        &self.asic.registers(port).0
    }

    #[inline(always)]
    fn header(&mut self, packet: &Descriptor<P::Shim>) -> Option<&mut H> {
        self.asic.header(packet)
    }

    #[inline(always)]
    fn route(&mut self, packet: &mut Descriptor<P::Shim>) -> Option<u32> {
        self.asic.route(packet)
    }

    fn replicate(&mut self, packet: &Descriptor<P::Shim>) -> Descriptor<P::Shim>
    where
        H: Clone,
    {
        self.asic.replicate(packet)
    }

    fn create(&mut self, packet: Packet<HeadersOf<H, P>>) -> Descriptor<P::Shim> {
        self.asic.create(packet)
    }

    fn address(&self, to: impl Into<Destination>) -> Address {
        self.asic.address(to)
    }

    fn pause_upstream(&mut self, port: u32, class: u8) {
        if self.paused.set((port, class), BY_PROGRAM, true) {
            self.asic.pause_upstream(port, class);
        }
    }

    fn resume_upstream(&mut self, port: u32, class: u8) {
        if self.paused.set((port, class), BY_PROGRAM, false) {
            self.asic.resume_upstream(port, class);
        }
    }

    fn pause_queue(&mut self, port: u32, class: u8) {
        self.asic.pause_queue(port, class);
    }

    fn resume_queue(&mut self, port: u32, class: u8) {
        self.asic.resume_queue(port, class);
    }

    fn free_buffer(&mut self) -> Option<u64> {
        self.asic.free_buffer()
    }

    fn consume(&mut self, packet: Descriptor<P::Shim>) {
        self.asic.consume(packet);
    }

    fn drop(&mut self, packet: Descriptor<P::Shim>) {
        self.asic.drop(packet);
    }

    fn unroutable(&mut self, packet: Descriptor<P::Shim>) {
        self.asic.unroutable(packet);
    }

    fn connect_at(&mut self, port: u32, connections: Connections) {
        self.asic.connect_at(port, connections);
    }

    fn notify_idle(&mut self, port: u32) {
        self.asic.notify_idle(port);
    }

    fn timer(&mut self, delay: Duration, timer: P::Timer) {
        self.asic.timer(delay, Either::First(timer));
    }

    fn random(&mut self) -> &mut Random {
        self.asic.random()
    }

    fn record(&mut self, record: impl Fn() -> P::Record) {
        self.asic.record(record);
    }
}
