//! clocks that do not agree. every node reads the time of the run, and what is in `Clocked` reads a
//! clock of its own

use super::app::{Application, Host, ReceivedFlow};
use super::checks::{DAY, check_span};
use super::classes::Classes;
use super::directory::{Destination, Directory, HostId, OcsId, Source};
use super::host::{Flow, Nic, Transport};
use super::packet::{Address, Connections, Descriptor, Fields, Packet, SwitchId};
use super::port::{Admission, PortView, Speed};
use super::program::{Asic, Events, HeadersOf, Hop, Program, Signal};
use super::random::Random;
use super::routes::Routes;
use crate::kernel::{Duration, Time};

const BILLION: i128 = 1_000_000_000;

/// it shows the time of the run, but for what it is ahead and what it has gained since the start
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Clock {
    /// in ps. behind, if negative
    ahead: i64,
    /// parts in 10^9
    drift: i32,
}

impl Clock {
    #[track_caller]
    pub const fn ahead(offset: Duration) -> Clock {
        assert!(
            offset.as_ps() <= DAY.as_ps(),
            "offset has to be from 0 to 1 day"
        );
        Clock {
            ahead: offset.as_ps() as i64,
            drift: 0,
        }
    }

    #[track_caller]
    pub const fn behind(offset: Duration) -> Clock {
        let clock = Clock::ahead(offset);
        Clock {
            ahead: -clock.ahead,
            ..clock
        }
    }

    /// ahead or behind by up to `error`, by chance: one of many that are kept in step
    #[track_caller]
    pub fn within(error: Duration, random: &mut Random) -> Clock {
        check_span("error", error);
        let from_behind = random.below(error.as_ps() * 2 + 1);
        match from_behind.checked_sub(error.as_ps()) {
            Some(ahead) => Clock::ahead(Duration::from_ps(ahead)),
            None => Clock::behind(error - Duration::from_ps(from_behind)),
        }
    }

    /// it gains `ppb` ns in each second, or loses them if negative. a quartz oscillator is off by up
    /// to 100,000
    #[track_caller]
    pub const fn drift(self, ppb: i32) -> Clock {
        assert!(
            ppb > -1_000_000_000,
            "ppb has to be above -1,000,000,000, at which a clock stands still"
        );
        Clock { drift: ppb, ..self }
    }

    fn rate(&self) -> i128 {
        BILLION + i128::from(self.drift)
    }

    /// what it shows at `time` of the run. it starts at 0, so one that is behind goes at half its
    /// speed until it is
    pub fn read(&self, time: Time) -> Time {
        let gone = i128::from(time.as_ps()) * self.rate();
        let shows = (gone / BILLION + i128::from(self.ahead)).max(gone / (2 * BILLION));
        Time::from_ps(u64::try_from(shows).unwrap_or(u64::MAX))
    }

    /// the first time of the run, from `now` on, at which it shows `reading` or more
    fn when(&self, reading: Time, now: Time) -> Time {
        let reading = i128::from(reading.as_ps());
        let since = (reading - i128::from(self.ahead)).min(2 * reading);
        let time = (since.max(0) * BILLION).unsigned_abs();
        let time = time.div_ceil(self.rate().unsigned_abs());
        Time::from_ps(u64::try_from(time).unwrap_or(u64::MAX)).max(now)
    }

    /// how long a timer that is set at `now` for `delay` on this clock takes
    fn wait(&self, now: Time, delay: Duration) -> Duration {
        match self.read(now).checked_add(delay) {
            Some(reading) => self.when(reading, now) - now,
            None => Duration::MAX,
        }
    }
}

/// a transport, an application or a switch program at a node with a clock of its own: `now` is what
/// that shows, and timers go by it. a fast clock leaves out some ps, so a timer can find it past
/// the time that it was set for. inputs and records come at the time of the run. an FCT that a
/// receiver writes down is by 2 clocks, and as wrong as they are
#[derive(Clone, Debug)]
pub struct Clocked<T> {
    clock: Clock,
    runs: T,
}

impl<T> Clocked<T> {
    pub const fn new(clock: Clock, runs: T) -> Clocked<T> {
        Clocked { clock, runs }
    }

    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    /// what has the clock
    pub fn get(&self) -> &T {
        &self.runs
    }

    #[inline(always)]
    fn parts<'a, N>(&'a mut self, node: &'a mut N) -> (&'a mut T, ByClock<'a, N>) {
        let clock = &self.clock;
        (&mut self.runs, ByClock { clock, node })
    }
}

/// the host or the switch, as what goes by `clock` sees it
struct ByClock<'a, N> {
    clock: &'a Clock,
    node: &'a mut N,
}

impl<T: Transport> Transport for Clocked<T> {
    type Header = T::Header;
    type Timer = T::Timer;
    type Record = T::Record;

    const NEEDS_SYMMETRIC_ROUTES: bool = T::NEEDS_SYMMETRIC_ROUTES;
    const USES_FLOW_CLASS: bool = T::USES_FLOW_CLASS;
    const USES_FLOW_PORT: bool = T::USES_FLOW_PORT;
    const HANDLES_INIT: bool = T::HANDLES_INIT;

    fn max_ports(&self) -> Option<u32> {
        self.runs.max_ports()
    }

    fn share(&mut self, other: &Self) {
        self.runs.share(&other.runs);
    }

    fn init<N: Nic<Self>>(&mut self, nic: &mut N) {
        let (transport, mut nic) = self.parts(nic);
        transport.init(&mut nic);
    }

    fn start<N: Nic<Self>>(&mut self, flow: Flow, nic: &mut N) {
        let (transport, mut nic) = self.parts(nic);
        transport.start(flow, &mut nic);
    }

    #[inline(always)]
    fn receive<N: Nic<Self>>(&mut self, port: u32, packet: Packet<T::Header>, nic: &mut N) {
        let (transport, mut nic) = self.parts(nic);
        transport.receive(port, packet, &mut nic);
    }

    fn timer<N: Nic<Self>>(&mut self, timer: T::Timer, nic: &mut N) {
        let (transport, mut nic) = self.parts(nic);
        transport.timer(timer, &mut nic);
    }

    fn port_idle<N: Nic<Self>>(&mut self, port: u32, nic: &mut N) {
        let (transport, mut nic) = self.parts(nic);
        transport.port_idle(port, &mut nic);
    }

    fn link_changed<N: Nic<Self>>(&mut self, port: u32, nic: &mut N) {
        let (transport, mut nic) = self.parts(nic);
        transport.link_changed(port, &mut nic);
    }
}

impl<T: Transport, N: Nic<Clocked<T>>> Nic<T> for ByClock<'_, N> {
    const HAS_DUPLICATES: bool = N::HAS_DUPLICATES;

    fn now(&self) -> Time {
        self.clock.read(self.node.now())
    }

    fn timer(&mut self, delay: Duration, timer: T::Timer) {
        let delay = self.clock.wait(self.node.now(), delay);
        self.node.timer(delay, timer);
    }

    fn host(&self) -> HostId {
        self.node.host()
    }

    fn ports(&self) -> u32 {
        self.node.ports()
    }

    fn address(&self, port: u32) -> Address {
        self.node.address(port)
    }

    fn directory(&self) -> &Directory {
        self.node.directory()
    }

    #[inline(always)]
    fn send(&mut self, port: u32, packet: Packet<T::Header>) -> Admission {
        self.node.send(port, packet)
    }

    #[inline(always)]
    fn reply(&mut self, port: u32, packet: Packet<T::Header>) -> Admission {
        self.node.reply(port, packet)
    }

    fn signal(&self) -> Option<Signal> {
        self.node.signal()
    }

    fn queue_length(&self, port: u32) -> u64 {
        self.node.queue_length(port)
    }

    fn class_queue_length(&self, port: u32, class: u8) -> u64 {
        self.node.class_queue_length(port, class)
    }

    fn is_up(&self, port: u32) -> bool {
        self.node.is_up(port)
    }

    fn notify_idle(&mut self, port: u32) {
        self.node.notify_idle(port);
    }

    fn notify_empty(&mut self, port: u32, classes: Classes) {
        self.node.notify_empty(port, classes);
    }

    fn record(&mut self, record: impl Fn() -> T::Record) {
        self.node.record(record);
    }

    fn sent(&mut self, flow: Flow) {
        self.node.sent(flow);
    }

    fn received(&mut self, flow: ReceivedFlow) {
        self.node.received(flow);
    }
}

impl<M, A: Application<M>> Application<M> for Clocked<A> {
    type Timer = A::Timer;
    type Input = A::Input;
    type Record = A::Record;

    const HANDLES_LINK_CHANGED: bool = A::HANDLES_LINK_CHANGED;

    fn input<H: Host<Self, M>>(&mut self, input: A::Input, host: &mut H) {
        let (app, mut host) = self.parts(host);
        app.input(input, &mut host);
    }

    fn timer<H: Host<Self, M>>(&mut self, timer: A::Timer, host: &mut H) {
        let (app, mut host) = self.parts(host);
        app.timer(timer, &mut host);
    }

    fn sent<H: Host<Self, M>>(&mut self, flow: Flow, host: &mut H) {
        let (app, mut host) = self.parts(host);
        app.sent(flow, &mut host);
    }

    fn received<H: Host<Self, M>>(&mut self, arrival: ReceivedFlow, host: &mut H) {
        let (app, mut host) = self.parts(host);
        app.received(arrival, &mut host);
    }

    fn message<H: Host<Self, M>>(&mut self, from: Source, message: M, host: &mut H) {
        let (app, mut host) = self.parts(host);
        app.message(from, message, &mut host);
    }

    fn link_changed<H: Host<Self, M>>(&mut self, port: u32, host: &mut H) {
        let (app, mut host) = self.parts(host);
        app.link_changed(port, &mut host);
    }
}

impl<M, A: Application<M>, H: Host<Clocked<A>, M>> Host<A, M> for ByClock<'_, H> {
    fn now(&self) -> Time {
        self.clock.read(self.node.now())
    }

    fn timer(&mut self, delay: Duration, timer: A::Timer) {
        let delay = self.clock.wait(self.node.now(), delay);
        self.node.timer(delay, timer);
    }

    fn id(&self) -> HostId {
        self.node.id()
    }

    fn is_up(&self, port: u32) -> bool {
        self.node.is_up(port)
    }

    fn start(&mut self, flow: Flow) {
        self.node.start(flow);
    }

    fn send_message(&mut self, to: impl Into<Destination>, class: u8, bytes: u32, message: M) {
        self.node.send_message(to, class, bytes, message);
    }

    fn connect(&mut self, ocs: OcsId, connections: Connections) {
        self.node.connect(ocs, connections);
    }

    fn record(&mut self, record: impl Fn() -> A::Record) {
        self.node.record(record);
    }
}

impl<H, P: Program<H>> Program<H> for Clocked<P> {
    type Shim = P::Shim;
    type Message = P::Message;
    type Timer = P::Timer;
    type Input = P::Input;
    type Record = P::Record;
    /// a port reads the clock of its switch
    type Registers = (Clock, P::Registers);

    const EVENTS: Events = P::EVENTS;
    const SELECTS_NEXT_HOPS: bool = P::SELECTS_NEXT_HOPS;
    const READS_ENTROPY: bool = P::READS_ENTROPY;
    const DUPLICATES_PACKETS: bool = P::DUPLICATES_PACKETS;

    #[inline(always)]
    fn ingress<X: Asic<H, Self>>(&mut self, from: u32, packet: Descriptor<P::Shim>, asic: &mut X) {
        let (program, mut asic) = self.parts(asic);
        program.ingress(from, packet, &mut asic);
    }

    #[inline(always)]
    fn egress<Q: Hop<H, P::Shim>>(registers: &mut Self::Registers, hop: &mut Q) {
        let (clock, registers) = registers;
        P::egress(registers, &mut ByClock { clock, node: hop });
    }

    fn message<X: Asic<H, Self>>(&mut self, from: Source, message: P::Message, asic: &mut X) {
        let (program, mut asic) = self.parts(asic);
        program.message(from, message, &mut asic);
    }

    fn timer<X: Asic<H, Self>>(&mut self, timer: P::Timer, asic: &mut X) {
        let (program, mut asic) = self.parts(asic);
        program.timer(timer, &mut asic);
    }

    fn input<X: Asic<H, Self>>(&mut self, input: P::Input, asic: &mut X) {
        let (program, mut asic) = self.parts(asic);
        program.input(input, &mut asic);
    }

    fn dequeued<X: Asic<H, Self>>(&mut self, port: u32, class: u8, asic: &mut X) {
        let (program, mut asic) = self.parts(asic);
        program.dequeued(port, class, &mut asic);
    }

    fn port_idle<X: Asic<H, Self>>(&mut self, port: u32, asic: &mut X) {
        let (program, mut asic) = self.parts(asic);
        program.port_idle(port, &mut asic);
    }

    fn link_changed<X: Asic<H, Self>>(&mut self, port: u32, asic: &mut X) {
        let (program, mut asic) = self.parts(asic);
        program.link_changed(port, &mut asic);
    }

    fn registers(&self, switch: SwitchId, port: u32) -> Self::Registers {
        (self.clock, self.runs.registers(switch, port))
    }

    fn check(&self, directory: &Directory) -> Result<(), String> {
        self.runs.check(directory)
    }

    fn signal(shim: &P::Shim) -> Option<Signal> {
        P::signal(shim)
    }

    fn reflect(shim: &P::Shim) -> P::Shim {
        P::reflect(shim)
    }
}

impl<H, Shim, P: Hop<H, Shim>> Hop<H, Shim> for ByClock<'_, P> {
    fn now(&self) -> Time {
        self.clock.read(self.node.now())
    }

    fn port(&self) -> u32 {
        self.node.port()
    }

    fn speed(&self) -> Speed {
        self.node.speed()
    }

    fn queue_length(&mut self) -> u64 {
        self.node.queue_length()
    }

    fn tx_bytes(&self) -> u64 {
        self.node.tx_bytes()
    }

    fn packet(&mut self) -> &mut Fields<Shim> {
        self.node.packet()
    }

    fn header(&mut self) -> Option<&mut H> {
        self.node.header()
    }
}

impl<H, P: Program<H>, X: Asic<H, Clocked<P>>> Asic<H, P> for ByClock<'_, X> {
    fn now(&self) -> Time {
        self.clock.read(self.node.now())
    }

    fn timer(&mut self, delay: Duration, timer: P::Timer) {
        let delay = self.clock.wait(self.node.now(), delay);
        self.node.timer(delay, timer);
    }

    fn registers(&mut self, port: u32) -> &P::Registers {
        &self.node.registers(port).1
    }

    #[inline(always)]
    fn enqueue(&mut self, port: u32, packet: Descriptor<P::Shim>, threshold: u64) -> Admission {
        self.node.enqueue(port, packet, threshold)
    }

    #[inline(always)]
    fn send(&mut self, port: u32, packet: Descriptor<P::Shim>) {
        self.node.send(port, packet);
    }

    fn switch(&self) -> SwitchId {
        self.node.switch()
    }

    fn next_hops(&self, dst: Address) -> &[u32] {
        self.node.next_hops(dst)
    }

    fn routes(&self) -> &Routes {
        self.node.routes()
    }

    fn set_routes(&mut self, routes: Routes) {
        self.node.set_routes(routes);
    }

    fn ports(&self) -> u32 {
        self.node.ports()
    }

    fn port(&mut self, port: u32) -> PortView<'_, P::Shim> {
        self.node.port(port)
    }

    fn header(&mut self, packet: &Descriptor<P::Shim>) -> Option<&mut H> {
        self.node.header(packet)
    }

    fn route(&mut self, packet: &mut Descriptor<P::Shim>) -> Option<u32> {
        self.node.route(packet)
    }

    fn replicate(&mut self, packet: &Descriptor<P::Shim>) -> Descriptor<P::Shim>
    where
        H: Clone,
    {
        self.node.replicate(packet)
    }

    fn create(&mut self, packet: Packet<HeadersOf<H, P>>) -> Descriptor<P::Shim> {
        self.node.create(packet)
    }

    fn address(&self, to: impl Into<Destination>) -> Address {
        self.node.address(to)
    }

    fn pause_upstream(&mut self, port: u32, class: u8) {
        self.node.pause_upstream(port, class);
    }

    fn resume_upstream(&mut self, port: u32, class: u8) {
        self.node.resume_upstream(port, class);
    }

    fn pause_queue(&mut self, port: u32, class: u8) {
        self.node.pause_queue(port, class);
    }

    fn resume_queue(&mut self, port: u32, class: u8) {
        self.node.resume_queue(port, class);
    }

    fn free_buffer(&mut self) -> Option<u64> {
        self.node.free_buffer()
    }

    fn consume(&mut self, packet: Descriptor<P::Shim>) {
        self.node.consume(packet);
    }

    fn drop(&mut self, packet: Descriptor<P::Shim>) {
        self.node.drop(packet);
    }

    fn unroutable(&mut self, packet: Descriptor<P::Shim>) {
        self.node.unroutable(packet);
    }

    fn connect_at(&mut self, port: u32, connections: Connections) {
        self.node.connect_at(port, connections);
    }

    fn notify_idle(&mut self, port: u32) {
        self.node.notify_idle(port);
    }

    fn random(&mut self) -> &mut Random {
        self.node.random()
    }

    fn record(&mut self, record: impl Fn() -> P::Record) {
        self.node.record(record);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a timer fires as the clock first shows what it was set for, on clocks that are ahead or
    /// behind and fast or slow
    #[test]
    fn a_timer_goes_by_the_clock() {
        let mut dice = Random::new(1, 0, 0);
        for _ in 0..100_000 {
            let span = 1 << dice.below(50);
            let clock = Clock::within(Duration::from_ps(1 << dice.below(40)), &mut dice)
                .drift(dice.below(2_000_001) as i32 - 1_000_000);
            let now = Time::from_ps(dice.below(span));
            let delay = Duration::from_ps(dice.below(span));
            let wait = clock.wait(now, delay);
            assert!(clock.read(now + wait) >= clock.read(now) + delay);
            if wait > Duration::ZERO {
                let before = now + (wait - Duration::from_ps(1));
                assert!(clock.read(before) < clock.read(now) + delay, "{clock:?}");
            }
        }
    }

    #[test]
    fn a_clock_is_ahead_or_behind_and_drifts() {
        let ns = |ns| Time::ZERO + Duration::from_ns(ns);
        let second = 1_000_000_000;
        assert_eq!(Clock::default().read(ns(7)), ns(7));
        assert_eq!(Clock::ahead(Duration::from_ns(5)).read(ns(7)), ns(12));
        let behind = Clock::behind(Duration::from_ns(5));
        assert_eq!([4, 10, 12].map(|at| behind.read(ns(at))), [2, 5, 7].map(ns));
        assert_eq!(behind.drift(20).read(ns(second)), ns(second + 15));
        assert_eq!(behind.drift(-20).read(ns(second)), ns(second - 25));
        let mut dice = Random::new(3, 0, 0);
        let error = Duration::from_ns(10);
        let offsets = (0..10_000).map(|_| Clock::within(error, &mut dice).ahead);
        let (least, most) = offsets.fold((0, 0), |(least, most), ps| (least.min(ps), most.max(ps)));
        assert!((-10_000..-9_900).contains(&least) && (9_901..=10_000).contains(&most));
    }
}
