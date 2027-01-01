//! ExpressPass against arithmetic

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::expresspass::{Completion, Config};
use margay::model::presets::ns2_xpass_f4e38bc::{expresspass, queues};
use margay::model::program::flowlet::{FlowletTable, LetFlow};
use margay::model::{
    ExpressPass, Flow, HostId, Link, Loss, LossReason, Multipath, Network, NetworkError, Queue,
    Random, Record, Speed, SwitchId,
};

const LINK: Link = Link::new(Speed::gbps(10), Duration::from_us(1));
const EXPRESSPASS: Config = expresspass(LINK.speed);
const QUEUES: [Queue; 2] = queues(LINK.speed);

/// flows from hosts of their own to one host over one switch, as (at, bytes): when each has
/// arrived, and the packets lost of 1,000 bytes and more
fn run(config: Config, queues: &[Queue], flows: &[(Time, u64)]) -> (Vec<Option<Time>>, usize) {
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    // of a host: it paces the credits of all its flows
    let own = [QUEUES[0], Queue::new(u64::MAX)];
    let mut host = |number| {
        let transport = ExpressPass::new(config, Random::new(1, number, 0));
        network.host(switch, LINK, (queues, &own), transport, ())
    };
    let dst = host(0).unwrap();
    let senders: Vec<_> = (1..).zip(flows).map(|(number, _)| host(number)).collect();
    for ((id, from), (at, size)) in (0..).zip(senders).zip(flows.iter().copied()) {
        let flow = Flow::new(dst, id, size);
        network.start(at, from.unwrap(), flow).unwrap();
    }
    let (inputs, _) = network.build().unwrap();
    let mut trace = Vec::new();
    let mut run = Both::with_checksum(inputs);
    run.run(Time::ZERO + Duration::from_s(1), &mut trace)
        .unwrap();
    assert_eq!(run.next_event(), None);
    let (mut done, mut lost) = (vec![None; flows.len()], 0);
    for (time, _, record) in trace {
        match record {
            Record::Transport(Completion { flow, size, .. }) => {
                assert_eq!(size, flows[flow as usize].1);
                assert_eq!(done[flow as usize].replace(time), None);
            }
            Record::Loss(Loss {
                reason: LossReason::QueueFull,
                bytes,
                ..
            }) if bytes >= 1_000 => lost += 1,
            _ => {}
        }
    }
    (done, lost)
}

/// shares that are no part of a whole, and a factor beyond its limits
#[test]
fn shares_are_from_0_to_1() {
    let (least, most) = (EXPRESSPASS.w_min, EXPRESSPASS.w_max);
    let wrong: [fn(f64) -> Config; 6] = [
        |alpha| Config {
            alpha,
            ..EXPRESSPASS
        },
        |w_min| Config {
            w_min,
            ..EXPRESSPASS
        },
        |w_init| Config {
            w_init,
            ..EXPRESSPASS
        },
        |w_max| Config {
            w_max,
            ..EXPRESSPASS
        },
        |w_step| Config {
            w_step,
            ..EXPRESSPASS
        },
        |target_loss| Config {
            target_loss,
            ..EXPRESSPASS
        },
    ];
    let is_refused = |config| {
        let make = || drop(ExpressPass::new(config, Random::new(1, 0, 0)));
        std::panic::catch_unwind(make).is_err()
    };
    for value in [-0.1, 1.1, f64::NAN] {
        for config in wrong.map(|with| with(value)) {
            assert!(is_refused(config), "{config:?}");
        }
        assert!(is_refused(Config {
            jitter: value,
            ..EXPRESSPASS
        }));
    }
    assert!(is_refused(Config {
        w_init: least / 2.0,
        ..EXPRESSPASS
    }));
    assert!(is_refused(Config {
        w_init: most * 2.0,
        ..EXPRESSPASS
    }));
    assert!(is_refused(Config {
        alpha: 0.0,
        ..EXPRESSPASS
    }));
    assert!(!is_refused(EXPRESSPASS));
}

/// credits at the rate of the link from the first on, all of one size and evenly spaced: a
/// request, a credit, and then a packet every 84 + 1,538 bytes
#[test]
fn a_flow_alone_goes_at_the_rate_of_its_credits() {
    let config = Config {
        credit_spread: 0,
        alpha: 1.0,
        alpha_packets: 1,
        jitter: 0.0,
        ..EXPRESSPASS
    };
    let time = |bytes| LINK.speed.time(bytes);
    // over two links
    let way = |bytes| (time(bytes) + LINK.delay) * 2;
    for size in [1, 6, 7, 1_460, 1_461, 14_600, 100_000, 5_000_000] {
        let packets = u64::div_ceil(size, 1_460);
        let last = (size - (packets - 1) * 1_460 + 78).max(84);
        let credits = time(84 + 1_538) * (packets - 1);
        // a short packet at the end waits at the switch for the one before it
        let waits = if packets > 1 { 1_538 - last } else { 0 };
        let waits = time(waits.saturating_sub(84));
        let arrives = Time::ZERO + way(84) * 2 + credits + way(last) + waits;
        let (done, lost) = run(config, &QUEUES, &[(Time::ZERO, size)]);
        assert_eq!((done, lost), (vec![Some(arrives)], 0), "{size} bytes");
    }
}

/// 100 hosts begin at once, each at half the rate of the link. the queue holds 6 packets, and
/// none is lost: the switch has dropped the credits. the link is busy until the last flows end
#[test]
fn an_incast_loses_credits_and_no_data() {
    let queues = [QUEUES[0], Queue::new(6 * 1_538)];
    let flows = [(Time::ZERO, 146_000); 100];
    let (done, lost) = run(EXPRESSPASS, &queues, &flows);
    assert_eq!(lost, 0);
    let last = done.into_iter().map(Option::unwrap).max().unwrap();
    let least = LINK.speed.time((84 + 1_538) * 100 * 100);
    let took = (last - Time::ZERO).as_ps() as f64 / least.as_ps() as f64;
    assert!((1.0..1.1).contains(&took), "{took}");
}

/// hosts at the first and the last of `switches`, and `links` between these, with their speeds
fn between(
    multipath: Multipath,
    switches: u32,
    links: &[(usize, usize, u64)],
) -> (Network<ExpressPass>, [HostId; 2]) {
    let mut network = Network::new(1);
    network.multipath(multipath);
    let made: Vec<_> = (0..switches)
        .map(|_| network.switch(Duration::ZERO))
        .collect();
    let link = |gbps| {
        let link = Link::new(Speed::gbps(gbps), Duration::from_us(1));
        (link, queues(link.speed))
    };
    for (a, b, gbps) in links {
        let (link, queues) = link(*gbps);
        network.link(made[*a], made[*b], link, &queues).unwrap();
    }
    let hosts = [0, switches - 1].map(|at| {
        let (link, queues) = link(100);
        let own = [queues[0], Queue::new(u64::MAX)];
        let transport = ExpressPass::new(expresspass(link.speed), Random::new(1, at, 0));
        let host = network.host(made[at as usize], link, (&queues, &own), transport, ());
        host.unwrap()
    });
    (network, hosts)
}

/// a flow on a path of 10 Gb/s, beside one of 100 Gb/s. its credits come back over the first,
/// in whatever order the links were made, so nothing is lost
#[test]
fn credits_take_the_path_of_the_data() {
    let mut fcts = Vec::new();
    for last in [[(1, 3, 10), (2, 3, 100)], [(2, 3, 100), (1, 3, 10)]] {
        let links = [[(0, 1, 10), (0, 2, 100)], last].concat();
        let (mut network, [src, dst]) = between(Multipath::SourceRouting, 4, &links);
        let (id, size) = (0, 1_000_000);
        network
            .start(Time::ZERO, src, Flow::new(dst, id, size))
            .unwrap();
        let mut trace = Vec::new();
        let mut run = Both::with_checksum(network.build().unwrap().0);
        run.run(Time::MAX, &mut trace).unwrap();
        let lost = |(.., record): &&(_, _, Record<Completion>)| matches!(record, Record::Loss(Loss { reason: LossReason::QueueFull, bytes, .. }) if *bytes >= 1_000);
        assert_eq!(trace.iter().filter(lost).count(), 0);
        fcts.extend(trace.iter().filter_map(|(.., record)| match record {
            Record::Transport(Completion { fct, .. }) => Some(*fct),
            _ => None,
        }));
    }
    assert_eq!(fcts.len(), 2);
    assert_eq!(fcts[0], fcts[1]);
}

/// ECMP hashes the two directions of a flow on their own. source routing numbers the paths of
/// the last network, where two next hops lead to unlike numbers of paths, in another order from
/// each end
#[test]
fn a_network_whose_routes_are_not_symmetric_is_not_built() {
    let line = [(0, 1, 10), (1, 2, 10)];
    let diamond = [(0, 1, 10), (0, 2, 10), (1, 3, 10), (2, 3, 10)];
    let odd = [
        (0, 1, 10),
        (0, 2, 10),
        (1, 3, 10),
        (1, 4, 10),
        (2, 4, 10),
        (2, 5, 10),
        (3, 6, 10),
        (4, 6, 10),
        (5, 6, 10),
    ];
    let build = |multipath, switches, links: &[_]| {
        let (network, _) = between(multipath, switches, links);
        network.build().map(|_| ()).err()
    };
    let asymmetric = |last| Some(NetworkError::Asymmetric(SwitchId(0), SwitchId(last)));
    for multipath in [Multipath::Ecmp, Multipath::RoundRobin] {
        assert_eq!(build(multipath, 3, &line), None);
        assert_eq!(build(multipath, 4, &diamond), asymmetric(3));
    }
    assert_eq!(build(Multipath::SourceRouting, 4, &diamond), None);
    assert_eq!(build(Multipath::SourceRouting, 7, &odd), asymmetric(6));
}

/// credits and data would part where a program picks a next hop for each
#[test]
fn a_program_that_picks_next_hops_is_refused() {
    let table = FlowletTable::new(Duration::from_us(100), 1_000);
    let mut network = Network::with_program(1, LetFlow(table));
    let switch = network.switch(Duration::ZERO);
    let transport = ExpressPass::new(EXPRESSPASS, Random::new(1, 0, 0));
    (network.host(switch, LINK, (&QUEUES, &QUEUES), transport, ())).unwrap();
    let refused = network.build().map(|_| ()).err();
    assert!(
        matches!(refused, Some(NetworkError::Program(_))),
        "{refused:?}"
    );
}
