//! routes that change during a run: those of a network without some links, weights, and a program
//! that repairs its own

mod common;

use common::Both;
use margay::kernel::{Duration, InputError, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::{
    Asic, Descriptor, Events, Flow, HostId, Input, Link, LinkState, Loss, LossReason, Multipath,
    Network, NetworkError, OcsId, OpenLoop, Program, Queue, Random, Record, Routes, SwitchId,
    WhileDown, open_loop,
};
use std::convert::Infallible;

/// 800 Gb/s, 2 m
const LINK: Link = ethernet(800, Duration::from_ns(10));
const LATENCY: Duration = Duration::from_ns(250);
const ROOMY: [Queue; 1] = [Queue::new(1 << 40)];
/// 1,000 bytes on the wire with preamble and gap: one packet every 10 ns
const SPRAY: open_loop::Config = open_loop::Config {
    mss: 916,
    header_size: 64,
    class: 0,
    spray: true,
};

fn us(us: u64) -> Time {
    Time::ZERO + Duration::from_us(us)
}

/// next hops lead to a switch that is one hop nearer, over the cables that are up
#[test]
fn routes_go_around_what_is_down() {
    for seed in 0..200 {
        let mut random = Random::new(seed, 0, 0);
        let count = 3 + random.below(6) as u32;
        let mut network = Network::<OpenLoop>::new(seed);
        let switches: Vec<_> = (0..count).map(|_| network.switch(LATENCY)).collect();
        // by switch and port, the far end
        let mut far = vec![Vec::new(); count as usize];
        for a in 0..count as usize {
            for _ in 0..1 + random.below(3) {
                let b = random.below(count.into()) as usize;
                if a != b {
                    let (at_a, at_b) = (far[a].len(), far[b].len());
                    (network.link(switches[a], switches[b], LINK, &ROOMY)).unwrap();
                    far[a].push(Some((b, at_b)));
                    far[b].push(Some((a, at_a)));
                }
            }
        }
        for switch in &switches {
            let host = OpenLoop::new(SPRAY);
            (network.host(*switch, LINK, (&ROOMY, &ROOMY), host, ())).unwrap();
        }
        let mut links = LinkState::default();
        for _ in 0..random.below(4) {
            let switch = random.below(count.into()) as usize;
            let port = random.below(far[switch].len().max(1) as u64) as usize;
            if let Some(Some((peer, back))) = far[switch].get(port).copied() {
                links = links.link_down((switches[switch], port as u32));
                (far[switch][port], far[peer][back]) = (None, None);
            }
        }
        if random.below(4) == 0 {
            let switch = random.below(count.into()) as usize;
            links = links.switch_down(switches[switch]);
            for port in 0..far[switch].len() {
                if let Some((peer, back)) = far[switch][port].take() {
                    far[peer][back] = None;
                }
            }
        }
        let hops = |from: usize| {
            let mut hops = vec![usize::MAX; far.len()];
            let mut reached = vec![from];
            hops[from] = 0;
            for next in 0.. {
                let Some(at) = reached.get(next).copied() else {
                    return hops;
                };
                for (peer, _) in far[at].iter().flatten() {
                    if hops[*peer] == usize::MAX {
                        hops[*peer] = hops[at] + 1;
                        reached.push(*peer);
                    }
                }
            }
            unreachable!()
        };
        for routes in network.routes(&links).unwrap() {
            let own = routes.switch().0 as usize;
            for to in (0..far.len()).filter(|to| *to != own) {
                let hops = hops(to);
                let nearer = |(port, far): (usize, &Option<(usize, usize)>)| {
                    let (peer, _) = (*far)?;
                    (hops[peer].checked_add(1) == Some(hops[own])).then_some(port as u32)
                };
                let expected: Vec<u32> = far[own].iter().enumerate().filter_map(nearer).collect();
                assert_eq!(routes.next_hops(SwitchId(to as u32)), expected, "{seed}");
            }
        }
    }
}

/// two leaves with a host each, joined by two spines
fn clos<S: Program<open_loop::Header>>(program: S) -> (Network<OpenLoop, (), S>, [HostId; 2]) {
    let mut network = Network::with_program(1, program);
    let [near, far] = [(); 2].map(|()| network.switch(LATENCY));
    for _ in 0..2 {
        let spine = network.switch(LATENCY);
        network.link(near, spine, LINK, &ROOMY).unwrap();
        network.link(far, spine, LINK, &ROOMY).unwrap();
    }
    let hosts = [near, far].map(|leaf| {
        let host = OpenLoop::new(SPRAY);
        (network.host(leaf, LINK, (&ROOMY, &ROOMY), host, ())).unwrap()
    });
    (network, hosts)
}

/// runs it, and gives the times of all losses, and by uplink of the first leaf the packets sent
fn ran<S>(network: Network<OpenLoop, (), S>) -> (Vec<Time>, [u64; 2])
where
    S: Program<open_loop::Header, Message = Infallible>,
    S::Record: Clone + PartialEq + std::fmt::Debug,
{
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace).unwrap();
    let lost = trace.iter().filter_map(|(time, _, record)| match record {
        Record::Loss(Loss {
            reason: LossReason::LinkDown | LossReason::LinkCut,
            ..
        }) => Some(*time),
        _ => None,
    });
    let leaf = run.node(nodes.switches[0]).switch().unwrap();
    let sent = [0, 1].map(|port| leaf.ports()[port].counters().packets);
    (lost.collect(), sent)
}

/// packets for a spine whose cable to the other leaf is cut are lost until the first leaf has
/// other routes, and none after that
#[test]
fn a_spine_that_leads_nowhere_loses_packets_until_the_routes_change() {
    let (mut network, [src, dst]) = clos(());
    let (cut, heard) = (us(20), us(50));
    let cable = (SwitchId(2), 1);
    network.link_down(cut, cable, Time::MAX).unwrap();
    let routes = (network.routes(&LinkState::default().link_down(cable))).unwrap();
    for routes in routes {
        network.reroute(heard, routes.switch(), routes).unwrap();
    }
    (network.start(Time::ZERO, src, Flow::new(dst, 0, 10_000 * 916))).unwrap();
    let (lost, sent) = ran(network);
    // half of what the host sends in 30 us
    assert!((1_400..1_600).contains(&lost.len()), "{}", lost.len());
    assert!(*lost.first().unwrap() >= cut);
    // a packet sent just before that is at the spine a hop later
    assert!(*lost.last().unwrap() <= heard + LATENCY + Duration::from_ns(20));
    // 5,000 come after the change, and half of 5,000 before
    assert!((7_300..7_700).contains(&sent[1]), "{sent:?}");
}

/// a port that is there twice gets two thirds
#[test]
fn next_hops_have_weights() {
    for multipath in [Multipath::Ecmp, Multipath::SourceRouting] {
        let (mut network, [src, dst]) = clos(());
        network.multipath(multipath);
        let mut routes = network.routes(&LinkState::default()).unwrap().remove(0);
        let to = SwitchId(1);
        assert_eq!(routes.next_hops(to), [0, 1]);
        routes.set_next_hops(to, &[0, 1, 1]);
        network.reroute(Time::ZERO, SwitchId(0), routes).unwrap();
        (network.start(Time::ZERO, src, Flow::new(dst, 0, 30_000 * 916))).unwrap();
        let (lost, sent) = ran(network);
        assert!(lost.is_empty());
        // 3 standard deviations are 245
        assert!((9_700..10_300).contains(&sent[0]), "{sent:?}");
        assert_eq!(sent[0] + sent[1], 30_000);
    }
}

/// how many next hops each of 4 ToRs has to each
fn next_hops_of(network: &Network<OpenLoop>, links: &LinkState) -> [[usize; 4]; 4] {
    let routes = network.routes(links).unwrap();
    [0, 1, 2, 3].map(|from| {
        [0, 1, 2, 3].map(|to| match from == to {
            true => 0,
            false => routes[from].next_hops(SwitchId(to as u32)).len(),
        })
    })
}

/// a circuit takes the place of those that its ports had
#[test]
fn routes_follow_the_circuits() {
    let mut network = Network::<OpenLoop>::new(1);
    let tors = [(); 4].map(|()| network.switch(LATENCY));
    let [ocs, _] = [(); 2].map(|()| {
        let ocs = network.ocs(Duration::ZERO);
        for tor in tors {
            (network.fiber(tor, ocs, LINK, &ROOMY, Duration::ZERO)).unwrap();
        }
        network.connect(ocs, 0, 1).unwrap();
        network.connect(ocs, 2, 3).unwrap();
        ocs
    });
    for tor in tors {
        let host = OpenLoop::new(SPRAY);
        (network.host(tor, LINK, (&ROOMY, &ROOMY), host, ())).unwrap();
    }
    let now = LinkState::default();
    let pairs = [[0, 2, 0, 0], [2, 0, 0, 0], [0, 0, 0, 2], [0, 0, 2, 0]];
    assert_eq!(next_hops_of(&network, &now), pairs);
    // a fiber is dark, and with it the port at the other end of its circuit
    let dark = now.clone().link_down((SwitchId(1), 0));
    let left = [[0, 1, 0, 0], [1, 0, 0, 0], pairs[2], pairs[3]];
    assert_eq!(next_hops_of(&network, &dark), left);
    // 0 and 2 leave 1 and 3 in the dark there: a line from 1 to 0, 2 and 3
    let one = now.connected(ocs, 0, 2);
    let line = [[0, 1, 1, 1], [1, 0, 1, 1], [1, 1, 0, 1], [1, 1, 1, 0]];
    assert_eq!(next_hops_of(&network, &one), line);
    let both = one.connected(ocs, 1, 3);
    let ring = [[0, 1, 1, 2], [1, 0, 2, 1], [1, 2, 0, 1], [2, 1, 1, 0]];
    assert_eq!(next_hops_of(&network, &both), ring);

    let refused = |a, b| {
        let links = LinkState::default().connected(ocs, a, b);
        network.routes(&links).map(|_| ())
    };
    assert_eq!(refused(1, 1), Err(NetworkError::NoSuchPort(1)));
    assert_eq!(refused(0, 4), Err(NetworkError::NoSuchPort(4)));
}

/// without its own link that is down, from the moment that it is
#[derive(Clone)]
struct Repair {
    healthy: Option<Routes>,
}

impl<H> Program<H> for Repair {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();
    const EVENTS: Events = Events::NONE.link_changed();

    fn link_changed<X: Asic<H, Self>>(&mut self, _: u32, asic: &mut X) {
        let healthy = self.healthy.get_or_insert_with(|| asic.routes().clone());
        let mut routes = healthy.clone();
        let to = SwitchId(1);
        let ports = routes.next_hops(to).iter().copied();
        let ports: Vec<u32> = ports.filter(|port| asic.port(*port).is_up()).collect();
        routes.set_next_hops(to, &ports);
        asic.set_routes(routes);
    }

    fn ingress<X: Asic<H, Self>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        asic.forward(packet);
    }
}

/// a leaf that sees its own link go down loses what waits there, and uses the link again once it
/// is up
#[test]
fn a_program_goes_around_a_link_that_is_down() {
    let (mut network, [src, dst]) = clos(());
    let (down, up) = (us(20), us(50));
    let port = (SwitchId(0), 0);
    (network.tx_down(down, port, up, WhileDown::Drop)).unwrap();
    (network.start(Time::ZERO, src, Flow::new(dst, 0, 10_000 * 916))).unwrap();
    let (lost, sent) = ran(network);
    assert!((1_400..1_600).contains(&lost.len()), "{}", lost.len());
    assert!((4_800..5_200).contains(&sent[1]), "{sent:?}");

    let (mut network, [src, dst]) = clos(Repair { healthy: None });
    (network.tx_down(down, port, up, WhileDown::Drop)).unwrap();
    (network.start(Time::ZERO, src, Flow::new(dst, 0, 10_000 * 916))).unwrap();
    let (lost, sent) = ran(network);
    assert!(lost.len() < 3, "{lost:?}");
    // all of 3,000 in between, and half of the others
    assert!((6_300..6_700).contains(&sent[1]), "{sent:?}");
}

/// says when it hears of its links, and whether they are up
#[derive(Clone)]
struct Listener;

impl<H> Program<H> for Listener {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = (u32, bool);
    type Registers = ();
    const EVENTS: Events = Events::NONE.link_changed();

    fn link_changed<X: Asic<H, Self>>(&mut self, port: u32, asic: &mut X) {
        let is_up = asic.port(port).is_up();
        asic.record(|| (port, is_up));
    }
}

/// of outages that overlap the last says when the link is up
#[test]
fn a_program_hears_of_outages() {
    let (mut network, _) = clos(Listener);
    let port = (SwitchId(0), 1);
    for (from, until) in [(20, 50), (30, 60), (70, 90), (80, 80)] {
        (network.tx_down(us(from), port, us(until), WhileDown::Hold)).unwrap();
    }
    let (inputs, _) = network.build().unwrap();
    let mut trace = Vec::new();
    (Both::with_checksum(inputs).run(Time::MAX, &mut trace)).unwrap();
    let heard = trace.iter().map(|(time, _, record)| match record {
        Record::Program((1, is_up)) => (*time, *is_up),
        _ => panic!("{record:?}"),
    });
    let expected = [
        (20, false),
        (30, false),
        (60, true),
        (70, false),
        (80, true),
    ];
    let expected = expected.map(|(at, is_up)| (us(at), is_up));
    assert_eq!(heard.collect::<Vec<_>>(), expected);
}

/// all that routes follow from is as it was when they were made, but for the state of links
#[test]
fn routes_that_came_too_early_are_refused() {
    type Unfinished = Network<OpenLoop, ()>;
    let pair = |seed| {
        let mut network = Unfinished::new(seed);
        let [near, far] = [(); 2].map(|()| network.switch(LATENCY));
        network.link(near, far, LINK, &ROOMY).unwrap();
        network.ocs(Duration::ZERO);
        network
    };
    let host = OpenLoop::new(SPRAY);
    let after = |change: &dyn Fn(&mut Unfinished)| {
        let routes = pair(1).routes(&LinkState::default()).unwrap();
        let mut network = pair(1);
        change(&mut network);
        (network.reroute(Time::ZERO, SwitchId(0), routes[0].clone())).unwrap();
        network.build().map(|_| ())
    };
    assert_eq!(after(&|_| ()), Ok(()));
    let refused = Err(NetworkError::Routes(SwitchId(0)));
    let at_a_switch = after(&|network| {
        let queues = (&ROOMY[..], &ROOMY[..]);
        (network.host(SwitchId(0), LINK, queues, host.clone(), ())).unwrap();
    });
    assert_eq!(at_a_switch, refused);
    let at_a_circuit_switch = after(&|network| {
        let host = network.unattached_host(host.clone(), ());
        (network.fiber(host, OcsId(0), LINK, &ROOMY, Duration::ZERO)).unwrap();
    });
    assert_eq!(at_a_circuit_switch, refused);
    let paths = after(&|network| network.multipath(Multipath::SourceRouting));
    assert_eq!(paths, refused);
    let seed = after(&|network| *network = pair(2));
    assert_eq!(seed, refused);
}

#[test]
fn routes_of_another_switch_or_network_are_refused() {
    let (mut network, _) = clos(());
    let routes = network.routes(&LinkState::default()).unwrap();
    let refused = network.reroute(Time::ZERO, SwitchId(1), routes[0].clone());
    assert_eq!(refused, Err(NetworkError::Routes(SwitchId(1))));
    // with one more host it is another network, in the run too
    let (mut network, _) = clos(());
    let (mut wider, _) = clos(());
    (wider.host(
        SwitchId(0),
        LINK,
        (&ROOMY, &ROOMY),
        OpenLoop::new(SPRAY),
        (),
    ))
    .unwrap();
    let own = network.routes(&LinkState::default()).unwrap();
    let other = wider.routes(&LinkState::default()).unwrap();
    network.dynamic_routing();
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::new(inputs);
    let node = nodes.switches[0];
    let mut give = |routes: &Routes| run.event(us(1), node, Input::Reroute(routes.clone()));
    assert_eq!(give(&other[0]), Err(InputError::Refused(node)));
    assert_eq!(give(&own[1]), Err(InputError::Refused(node)));
    assert_eq!(give(&own[0]), Ok(()));
    let (network, _) = clos(());
    let nowhere = LinkState::default().link_down((SwitchId(0), 9));
    assert_eq!(
        network.routes(&nowhere).map(|_| ()),
        Err(NetworkError::NoSuchPort(9))
    );
}
