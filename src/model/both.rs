//! two transports at every host, such as TCP beside RoCEv2: each flow goes by one of them. a
//! port has the packets of both in its queues, and the scheduler of its classes shares it

use super::app::ReceivedFlow;
use super::classes::Classes;
use super::directory::{Directory, HostId};
use super::either::Either;
use super::host::{Flow, Nic, Transport};
use super::packet::{Address, Packet};
use super::port::Admission;
use super::program::Signal;
use crate::kernel::{Duration, Time};

#[derive(Clone)]
pub struct Both<A, B> {
    first: Member<A>,
    second: Member<B>,
    is_first: fn(&Flow) -> bool,
}

#[derive(Clone)]
struct Member<T> {
    transport: T,
    /// bit `c`: it has sent packets of class `c`
    classes: u32,
    /// ports it wants `port_idle` of: once one of these classes is empty. none: once all is sent
    waits: Vec<(u32, Option<u32>)>,
}

/// the host as one of the transports sees it. `W`: the whole
struct SharedNic<'a, T: Transport, W: Transport, N> {
    nic: &'a mut N,
    classes: &'a mut u32,
    waits: &'a mut Vec<(u32, Option<u32>)>,
    wrap: Wrap<T, W>,
}

struct Wrap<T: Transport, W: Transport> {
    header: fn(T::Header) -> W::Header,
    timer: fn(T::Timer) -> W::Timer,
    record: fn(T::Record) -> W::Record,
}

impl<T: Transport, W: Transport> Clone for Wrap<T, W> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: Transport, W: Transport> Copy for Wrap<T, W> {}

impl<A, B> Both<A, B> {
    /// `first` has the flows for which `is_first` says so, and `second` the others. each has
    /// traffic classes of its own, or one waits behind the packets of the other
    pub fn new(first: A, second: B, is_first: fn(&Flow) -> bool) -> Both<A, B> {
        Both {
            first: Member::new(first),
            second: Member::new(second),
            is_first,
        }
    }

    pub fn first(&self) -> &A {
        &self.first.transport
    }

    pub fn second(&self) -> &B {
        &self.second.transport
    }
}

impl<T> Member<T> {
    fn new(transport: T) -> Member<T> {
        Member {
            transport,
            classes: 0,
            waits: Vec::new(),
        }
    }

    fn parts<'a, W: Transport, N>(
        &'a mut self,
        wrap: Wrap<T, W>,
        nic: &'a mut N,
    ) -> (&'a mut T, SharedNic<'a, T, W, N>)
    where
        T: Transport,
    {
        let shared = SharedNic {
            nic,
            classes: &mut self.classes,
            waits: &mut self.waits,
            wrap,
        };
        (&mut self.transport, shared)
    }

    /// a packet has left `port`
    fn sent<W: Transport, N: Nic<W>>(&mut self, port: u32, wrap: Wrap<T, W>, nic: &mut N)
    where
        T: Transport,
    {
        let (transport, mut shared) = self.parts(wrap, nic);
        let Some(place) = shared.waits.iter().position(|(at, _)| *at == port) else {
            return;
        };
        let is_empty = |class: &u8| Nic::<T>::class_queue_length(&shared, port, *class) == 0;
        let comes = match shared.waits[place].1 {
            Some(classes) => each(classes).any(|class| is_empty(&class)),
            None => Nic::<T>::queue_length(&shared, port) == 0,
        };
        if comes {
            shared.waits.swap_remove(place);
            transport.port_idle(port, &mut shared);
        }
    }

    /// the classes of which one has to run empty for `sent` at `port` to matter. 0: none does, or
    /// the port has to be idle. with nothing of the other transport queued it waits for that, as if
    /// this one were alone
    fn wants<W: Transport, N: Nic<W>>(&mut self, port: u32, wrap: Wrap<T, W>, nic: &mut N) -> u32
    where
        T: Transport,
    {
        let all = nic.queue_length(port);
        let shared = self.parts(wrap, nic).1;
        match shared.waits.iter().find(|(at, _)| *at == port) {
            Some((_, Some(classes))) => *classes,
            Some((_, None)) if all > Nic::<T>::queue_length(&shared, port) => *shared.classes,
            _ => 0,
        }
    }
}

/// the classes with a bit in `classes`
fn each(classes: u32) -> impl Iterator<Item = u8> {
    (0..u32::BITS as u8).filter(move |class| classes >> class & 1 != 0)
}

impl<A: Transport, B: Transport> Both<A, B> {
    const FIRST: Wrap<A, Both<A, B>> = Wrap {
        header: Either::First,
        timer: Either::First,
        record: Either::First,
    };
    const SECOND: Wrap<B, Both<A, B>> = Wrap {
        header: Either::Second,
        timer: Either::Second,
        record: Either::Second,
    };

    /// after each call
    fn ask<N: Nic<Self>>(&mut self, nic: &mut N) {
        for place in 0..self.first.waits.len() + self.second.waits.len() {
            let mut waits = self.first.waits.iter().chain(&self.second.waits);
            let (port, _) = *waits.nth(place).expect("counted");
            let first = self.first.wants(port, Self::FIRST, nic);
            match first | self.second.wants(port, Self::SECOND, nic) {
                0 => nic.notify_idle(port),
                classes => nic.notify_empty(port, Classes::from_bits(classes)),
            }
        }
    }
}

impl<A: Transport, B: Transport> Transport for Both<A, B> {
    type Header = Either<A::Header, B::Header>;
    type Timer = Either<A::Timer, B::Timer>;
    type Record = Either<A::Record, B::Record>;

    const NEEDS_SYMMETRIC_ROUTES: bool = A::NEEDS_SYMMETRIC_ROUTES || B::NEEDS_SYMMETRIC_ROUTES;
    const USES_FLOW_CLASS: bool = A::USES_FLOW_CLASS || B::USES_FLOW_CLASS;
    const USES_FLOW_PORT: bool = A::USES_FLOW_PORT || B::USES_FLOW_PORT;
    const HANDLES_INIT: bool = A::HANDLES_INIT || B::HANDLES_INIT;

    fn max_ports(&self) -> Option<u32> {
        let first = self.first.transport.max_ports()?;
        Some(first.min(self.second.transport.max_ports()?))
    }

    fn share(&mut self, other: &Self) {
        self.first.transport.share(&other.first.transport);
        self.second.transport.share(&other.second.transport);
    }

    fn init<N: Nic<Self>>(&mut self, nic: &mut N) {
        if A::HANDLES_INIT {
            let (transport, mut shared) = self.first.parts(Self::FIRST, nic);
            transport.init(&mut shared);
        }
        if B::HANDLES_INIT {
            let (transport, mut shared) = self.second.parts(Self::SECOND, nic);
            transport.init(&mut shared);
        }
        self.ask(nic);
    }

    fn start<N: Nic<Self>>(&mut self, flow: Flow, nic: &mut N) {
        if (self.is_first)(&flow) {
            flow.check::<A>();
            let (transport, mut shared) = self.first.parts(Self::FIRST, nic);
            transport.start(flow, &mut shared);
        } else {
            flow.check::<B>();
            let (transport, mut shared) = self.second.parts(Self::SECOND, nic);
            transport.start(flow, &mut shared);
        }
        self.ask(nic);
    }

    fn receive<N: Nic<Self>>(&mut self, port: u32, packet: Packet<Self::Header>, nic: &mut N) {
        let bare = packet.with(());
        match packet.header {
            Either::First(header) => {
                let (transport, mut shared) = self.first.parts(Self::FIRST, nic);
                transport.receive(port, bare.with(header), &mut shared);
            }
            Either::Second(header) => {
                let (transport, mut shared) = self.second.parts(Self::SECOND, nic);
                transport.receive(port, bare.with(header), &mut shared);
            }
        }
        self.ask(nic);
    }

    fn timer<N: Nic<Self>>(&mut self, timer: Self::Timer, nic: &mut N) {
        match timer {
            Either::First(timer) => {
                let (transport, mut shared) = self.first.parts(Self::FIRST, nic);
                transport.timer(timer, &mut shared);
            }
            Either::Second(timer) => {
                let (transport, mut shared) = self.second.parts(Self::SECOND, nic);
                transport.timer(timer, &mut shared);
            }
        }
        self.ask(nic);
    }

    fn port_idle<N: Nic<Self>>(&mut self, port: u32, nic: &mut N) {
        self.first.sent(port, Self::FIRST, nic);
        self.second.sent(port, Self::SECOND, nic);
        self.ask(nic);
    }

    fn link_changed<N: Nic<Self>>(&mut self, port: u32, nic: &mut N) {
        let (transport, mut shared) = self.first.parts(Self::FIRST, nic);
        transport.link_changed(port, &mut shared);
        let (transport, mut shared) = self.second.parts(Self::SECOND, nic);
        transport.link_changed(port, &mut shared);
        self.ask(nic);
    }
}

impl<T: Transport, W: Transport, N: Nic<W>> SharedNic<'_, T, W, N> {
    fn notify(&mut self, port: u32, classes: Option<u32>) {
        self.waits.retain(|(at, _)| *at != port);
        self.waits.push((port, classes));
    }
}

impl<T: Transport, W: Transport, N: Nic<W>> Nic<T> for SharedNic<'_, T, W, N> {
    const HAS_DUPLICATES: bool = N::HAS_DUPLICATES;

    fn now(&self) -> Time {
        self.nic.now()
    }

    fn host(&self) -> HostId {
        self.nic.host()
    }

    fn ports(&self) -> u32 {
        self.nic.ports()
    }

    fn address(&self, port: u32) -> Address {
        self.nic.address(port)
    }

    fn directory(&self) -> &Directory {
        self.nic.directory()
    }

    fn send(&mut self, port: u32, packet: Packet<T::Header>) -> Admission {
        *self.classes |= 1 << packet.class;
        self.nic.send(port, packet.map(self.wrap.header))
    }

    fn reply(&mut self, port: u32, packet: Packet<T::Header>) -> Admission {
        *self.classes |= 1 << packet.class;
        self.nic.reply(port, packet.map(self.wrap.header))
    }

    fn signal(&self) -> Option<Signal> {
        self.nic.signal()
    }

    /// of its own packets
    fn queue_length(&self, port: u32) -> u64 {
        let (mut classes, mut bytes) = (*self.classes, 0);
        while classes > 0 {
            bytes += (self.nic).class_queue_length(port, classes.trailing_zeros() as u8);
            classes &= classes - 1;
        }
        bytes
    }

    fn class_queue_length(&self, port: u32, class: u8) -> u64 {
        self.nic.class_queue_length(port, class)
    }

    fn is_up(&self, port: u32) -> bool {
        self.nic.is_up(port)
    }

    /// idle but for what the other has queued
    fn notify_idle(&mut self, port: u32) {
        self.notify(port, None);
    }

    fn notify_empty(&mut self, port: u32, classes: Classes) {
        self.notify(port, Some(classes.bits()));
    }

    fn timer(&mut self, delay: Duration, timer: T::Timer) {
        self.nic.timer(delay, (self.wrap.timer)(timer));
    }

    fn record(&mut self, record: impl Fn() -> T::Record) {
        let wrap = self.wrap.record;
        self.nic.record(|| wrap(record()));
    }

    fn sent(&mut self, flow: Flow) {
        self.nic.sent(flow);
    }

    fn received(&mut self, flow: ReceivedFlow) {
        self.nic.received(flow);
    }
}
