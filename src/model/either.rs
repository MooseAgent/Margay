//! one of two

use super::app::{Application, Host, ReceivedFlow};
use super::directory::{Destination, HostId, OcsId, Source};
use super::host::Flow;
use super::packet::Connections;
use super::program::telemetry::{HopMetadata, TelemetryHeader};
use crate::kernel::{Duration, Time};

/// a header, a timer or a record of one of two. as an application, what a host runs is the one or
/// the other: hosts with a job beside hosts with other traffic, or workers and their controller
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Either<A, B> {
    First(A),
    Second(B),
}

/// a host as `T` sees it, one of the applications in `W`
struct Seen<'a, M, T: Application<M>, W: Application<M>, H> {
    host: &'a mut H,
    timer: fn(T::Timer) -> W::Timer,
    record: fn(T::Record) -> W::Record,
}

impl<A, B> Either<A, B> {
    fn first<M, H>(host: &mut H) -> Seen<'_, M, A, Self, H>
    where
        A: Application<M>,
        B: Application<M>,
    {
        Seen {
            host,
            timer: Either::First,
            record: Either::First,
        }
    }

    fn second<M, H>(host: &mut H) -> Seen<'_, M, B, Self, H>
    where
        A: Application<M>,
        B: Application<M>,
    {
        Seen {
            host,
            timer: Either::Second,
            record: Either::Second,
        }
    }
}

impl<M, A: Application<M>, B: Application<M>> Application<M> for Either<A, B> {
    type Timer = Either<A::Timer, B::Timer>;
    type Input = Either<A::Input, B::Input>;
    type Record = Either<A::Record, B::Record>;

    const HANDLES_LINK_CHANGED: bool = A::HANDLES_LINK_CHANGED || B::HANDLES_LINK_CHANGED;

    fn input<H: Host<Self, M>>(&mut self, input: Self::Input, host: &mut H) {
        match (self, input) {
            (Either::First(app), Either::First(input)) => app.input(input, &mut Self::first(host)),
            (Either::Second(app), Either::Second(input)) => {
                app.input(input, &mut Self::second(host));
            }
            _ => panic!("host {} runs the other application", host.id().0),
        }
    }

    fn timer<H: Host<Self, M>>(&mut self, timer: Self::Timer, host: &mut H) {
        match (self, timer) {
            (Either::First(app), Either::First(timer)) => app.timer(timer, &mut Self::first(host)),
            (Either::Second(app), Either::Second(timer)) => {
                app.timer(timer, &mut Self::second(host));
            }
            _ => unreachable!("a timer is for the host that set it"),
        }
    }

    fn sent<H: Host<Self, M>>(&mut self, flow: Flow, host: &mut H) {
        match self {
            Either::First(app) => app.sent(flow, &mut Self::first(host)),
            Either::Second(app) => app.sent(flow, &mut Self::second(host)),
        }
    }

    fn received<H: Host<Self, M>>(&mut self, arrival: ReceivedFlow, host: &mut H) {
        match self {
            Either::First(app) => app.received(arrival, &mut Self::first(host)),
            Either::Second(app) => app.received(arrival, &mut Self::second(host)),
        }
    }

    fn message<H: Host<Self, M>>(&mut self, from: Source, message: M, host: &mut H) {
        match self {
            Either::First(app) => app.message(from, message, &mut Self::first(host)),
            Either::Second(app) => app.message(from, message, &mut Self::second(host)),
        }
    }

    fn link_changed<H: Host<Self, M>>(&mut self, port: u32, host: &mut H) {
        match self {
            Either::First(app) => app.link_changed(port, &mut Self::first(host)),
            Either::Second(app) => app.link_changed(port, &mut Self::second(host)),
        }
    }
}

impl<M, T, W, H> Host<T, M> for Seen<'_, M, T, W, H>
where
    T: Application<M>,
    W: Application<M>,
    H: Host<W, M>,
{
    fn now(&self) -> Time {
        self.host.now()
    }

    fn id(&self) -> HostId {
        self.host.id()
    }

    fn is_up(&self, port: u32) -> bool {
        self.host.is_up(port)
    }

    fn start(&mut self, flow: Flow) {
        self.host.start(flow);
    }

    fn send_message(&mut self, to: impl Into<Destination>, class: u8, bytes: u32, message: M) {
        self.host.send_message(to, class, bytes, message);
    }

    fn connect(&mut self, ocs: OcsId, connections: Connections) {
        self.host.connect(ocs, connections);
    }

    fn timer(&mut self, delay: Duration, timer: T::Timer) {
        self.host.timer(delay, (self.timer)(timer));
    }

    fn record(&mut self, record: impl Fn() -> T::Record) {
        let of = self.record;
        self.host.record(|| of(record()));
    }
}

impl<A: TelemetryHeader, B: TelemetryHeader> TelemetryHeader for Either<A, B> {
    #[inline(always)]
    fn add_hop(&mut self, port: u64, hop: HopMetadata) {
        match self {
            Either::First(header) => header.add_hop(port, hop),
            Either::Second(header) => header.add_hop(port, hop),
        }
    }
}
