//! what a path selection is told, with one that writes it down

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::paths::{
    Endpoint, Fate, Feedback, Outgoing, Path, PathSelection, Probed, Route,
};
use margay::model::presets::uet_htsim_65ea315::uet;
use margay::model::tcp::{self, Algorithm, Tcp};
use margay::model::{Device, Flow, Link, MessageHandler, Network, Queue, Speed, Uet};
use std::convert::Infallible;
use std::fmt::Debug;

const LINK: Link = Link::new(Speed::gbps(100), Duration::from_us(1));

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Told {
    Begins,
    Connects,
    /// a packet leaves
    Next,
    Feedback(Fate),
    Closes,
    /// whether the connection still sends
    Probed(bool),
    Timer(bool),
}

/// has a timer and a probe for the first packet of a connection, and a probe as it hears of it
#[derive(Clone, Default, Debug)]
struct Diary(Vec<(Time, Told)>);

const LATER: Duration = Duration::from_us(50);
const PATH: Path = Path {
    index: 0,
    entropy: 7,
};

impl PathSelection for Diary {
    /// and whether a packet of it has left
    type Connection = (Route, bool);
    type Message = Infallible;
    type Timer = ();

    const HANDLES_INIT: bool = true;

    fn init<E: Endpoint<Diary>>(&mut self, endpoint: &mut E) {
        self.0.push((endpoint.now(), Told::Begins));
    }

    fn connect<E: Endpoint<Diary>>(&mut self, route: Route, endpoint: &mut E) -> (Route, bool) {
        self.0.push((endpoint.now(), Told::Connects));
        (route, false)
    }

    fn next<E: Endpoint<Diary>>(
        &mut self,
        (route, has_sent): &mut (Route, bool),
        _: Outgoing,
        endpoint: &mut E,
    ) -> Option<Path> {
        self.0.push((endpoint.now(), Told::Next));
        if !std::mem::replace(has_sent, true) {
            endpoint.probe(route.port, route.host, PATH);
            endpoint.timer(LATER, ());
        }
        Some(PATH)
    }

    fn feedback<E: Endpoint<Diary>>(
        &mut self,
        (route, _): &mut (Route, bool),
        feedback: Feedback,
        endpoint: &mut E,
    ) {
        self.0.push((endpoint.now(), Told::Feedback(feedback.fate)));
        endpoint.probe(route.port, route.host, PATH);
    }

    fn close<E: Endpoint<Diary>>(&mut self, _: (Route, bool), endpoint: &mut E) {
        self.0.push((endpoint.now(), Told::Closes));
    }

    fn probed<E: Endpoint<Diary>>(
        &mut self,
        connection: Option<&mut (Route, bool)>,
        _: Probed,
        endpoint: &mut E,
    ) {
        let told = Told::Probed(connection.is_some());
        self.0.push((endpoint.now(), told));
    }

    fn timer<E: Endpoint<Diary>>(
        &mut self,
        connection: Option<&mut (Route, bool)>,
        (): (),
        endpoint: &mut E,
    ) {
        let told = Told::Timer(connection.is_some());
        self.0.push((endpoint.now(), told));
    }
}

/// what the host of a flow of one packet is told, and the other host
fn told<T>(transport: &T, diary: impl Fn(&T) -> &Diary) -> [Vec<(Time, Told)>; 2]
where
    T: MessageHandler<Infallible> + Clone + Send,
    T::Header: Clone + Send,
    T::Timer: Clone + Send,
    T::Record: Clone + Send + PartialEq + Debug,
{
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let queues = [Queue::new(1 << 20); 3];
    let hosts = [(); 2].map(|()| {
        let transport = transport.clone();
        let host = network.host(switch, LINK, (&queues, &queues), transport, ());
        host.unwrap()
    });
    let flow = Flow::new(hosts[1], 0, 1_000);
    network.start(Time::ZERO, hosts[0], flow).unwrap();
    let (inputs, _) = network.build().unwrap();
    let (mut run, mut trace) = (Both::with_checksum(inputs), Vec::new());
    (run.run(Time::ZERO + Duration::from_ms(1), &mut trace)).unwrap();
    let hosts = run.nodes().filter_map(Device::host);
    let told: Vec<_> = (hosts.map(|host| diary(host.transport()).0.clone())).collect();
    told.try_into().unwrap()
}

/// a timer and a probe outlive the connection that they were for
#[test]
fn a_selection_hears_of_all_that_it_asked_for() {
    use Told::{Begins, Closes, Connects, Next, Probed, Timer};
    let arrived = Told::Feedback(Fate::Good);
    let tcp = tcp::Config::new(Duration::from_ms(1));
    let tcp = Tcp::with_paths(tcp, Algorithm::RENO, Diary::default());
    let uet = Uet::new(uet(LINK.speed, 1 << 20), (), Diary::default());
    let first = [Begins, Connects, Next, Probed(true), arrived];
    for ([here, there], last) in [
        (
            told(&tcp, Tcp::paths),
            &[Closes, Probed(false), Timer(false)][..],
        ),
        (told(&uet, Uet::paths), &[Probed(true), Timer(true)]),
    ] {
        let heard: Vec<Told> = here.iter().map(|(_, told)| *told).collect();
        assert_eq!(heard, [&first[..], last].concat());
        assert_eq!(here.last().unwrap().0, Time::ZERO + LATER);
        assert_eq!(there, [(Time::ZERO, Begins)]);
    }
}
