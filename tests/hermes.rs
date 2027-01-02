//! Hermes: what the hosts of a rack know of its paths, and how flows keep off those that fail or
//! are congested

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::paths::hermes::{Config, Hermes};
use margay::model::presets::dctcp_2010::{DCTCP, MARKING_10G};
use margay::model::presets::hermes_2017::hermes;
use margay::model::tcp::{self, Algorithm, EcnMode, Record as Told, Tcp};
use margay::model::{
    Device, Flow, HostId, Link, LossModel, Match, Multipath, Network, PacketLoss, PortId, Queue,
    Random, Record, Speed, SwitchId,
};

const LINK: Link = Link::new(Speed::gbps(10), Duration::from_us(1));
const HOSTS: usize = 3;
const PATHS: u16 = 4;
const RTO: Duration = Duration::from_ms(1);
const MSS: u64 = 1_460;

type Host = Tcp<Algorithm, Hermes>;

struct Fabric {
    network: Network<Host>,
    leaves: Vec<SwitchId>,
    /// path `p` leads over spine `p`. its port to rack `r` is `r`
    spines: Vec<SwitchId>,
    /// by rack
    hosts: Vec<Vec<HostId>>,
}

/// a probe takes 32 ns on each of 4 links, and so does its answer
const PROBE: Duration = Duration::from_ns(32);

fn rtt() -> Duration {
    (LINK.delay + PROBE) * 8
}

fn config() -> Config {
    hermes(rtt(), LINK.speed)
}

fn fabric(racks: usize, seed: u64, config: Config) -> Fabric {
    let mut network = Network::new(seed);
    network.multipath(Multipath::SourceRouting);
    let queue = [Queue {
        marking: Some(MARKING_10G),
        ..Queue::new(1 << 30)
    }];
    let mut switches = |count| -> Vec<SwitchId> {
        let switches = (0..count).map(|_| network.switch(Duration::ZERO));
        switches.collect()
    };
    let (leaves, spines) = (switches(racks), switches(PATHS.into()));
    let mut hosts: Vec<Vec<HostId>> = Vec::new();
    for leaf in &leaves {
        for spine in &spines {
            network.link(*leaf, *spine, LINK, &queue).unwrap();
        }
        let mut rack = Vec::new();
        for _ in 0..HOSTS {
            let random = Random::new(seed, (hosts.len() * HOSTS + rack.len()) as u32, 0);
            let tcp = tcp::Config {
                ecn: EcnMode::Dctcp(DCTCP),
                ..tcp::Config::new(RTO)
            };
            let tcp = Tcp::with_paths(tcp, Algorithm::RENO, Hermes::new(config, random));
            let queues = (&queue[..], &queue[..]);
            rack.push(network.host(*leaf, LINK, queues, tcp, ()).unwrap());
        }
        hosts.push(rack);
    }
    Fabric {
        network,
        leaves,
        spines,
        hosts,
    }
}

type Run = Both<Device<Host>>;

/// of a flow
#[derive(Clone, Copy, Debug)]
struct Done {
    id: u32,
    fct: Duration,
    timeouts: u32,
}

fn run(network: Network<Host>, until: Duration) -> (Run, Vec<Done>) {
    let (inputs, _) = network.build().unwrap();
    let (mut run, mut trace) = (Both::with_checksum(inputs), Vec::new());
    run.run(Time::ZERO + until, &mut trace).unwrap();
    let done = trace.into_iter().filter_map(|(.., record)| match record {
        Record::Transport(Told::Completion {
            flow: id,
            fct,
            timeouts,
            ..
        }) => Some(Done { id, fct, timeouts }),
        _ => None,
    });
    let done = done.collect();
    (run, done)
}

/// what `host` knows of a path to `rack`
fn sensed(run: &Run, host: HostId, rack: SwitchId, path: u16) -> Option<(u32, Duration, bool)> {
    let mut hosts = run.nodes().filter_map(Device::host);
    let host = hosts.nth(host.0 as usize).unwrap();
    host.transport().paths().sensed(rack, path)
}

/// everything from rack 0 to rack 1, and some of the pairs of their hosts
fn hole(leaves: &[SwitchId], pairs: u32, salt: u64) -> PacketLoss {
    PacketLoss {
        packets: Match {
            src: Some(leaves[0]),
            dst: Some(leaves[1]),
            pairs,
            salt,
            ..Match::ALL
        },
        model: LossModel::ALL,
    }
}

/// nobody sends. at time 0 one host of each rack probes 2 paths to the other rack, and the second
/// probe waits for the first. it tells its rack. 9 rounds find all 4 paths
#[test]
fn a_rack_shares_what_probes_find() {
    for (until, paths) in [(400, 2), (4_400, 4)] {
        let fabric = fabric(2, 1, config());
        let (run, _) = run(fabric.network, Duration::from_us(until));
        for (here, there) in [(0, 1), (1, 0)] {
            let known = |host: HostId| -> Vec<_> {
                let paths = 0..PATHS;
                let known = paths.map(|path| sensed(&run, host, fabric.leaves[there], path));
                known.collect()
            };
            let rack = &fabric.hosts[here];
            let first = known(rack[0]);
            assert!(rack.iter().all(|host| known(*host) == first));
            let mut found: Vec<_> = first.into_iter().flatten().collect();
            found.sort_unstable();
            assert_eq!(found.len(), paths);
            if paths == 2 {
                assert_eq!(found, [(0, rtt(), false), (0, rtt() + PROBE, false)]);
            }
            // from the second round on there are 3 probes
            let most = rtt() + PROBE * 2;
            assert!(
                found
                    .iter()
                    .all(|(_, rtt, _)| (self::rtt()..=most).contains(rtt))
            );
        }
    }
}

/// a spine loses what one half of the pairs of hosts send. if the probes get through, its path
/// looks as good as any, and each such pair needs 4 RTOs to keep off it. if they do not, no host
/// takes it
#[test]
fn a_pair_keeps_off_the_path_that_loses_its_packets() {
    let mut runs = [0, 0];
    for seed in 0..6 {
        let mut fabric = fabric(2, seed, config());
        let hole = hole(&fabric.leaves, u32::MAX / 2, seed);
        let spine = fabric.spines[2];
        (fabric
            .network
            .switch_loss(Time::ZERO, spine, Time::MAX, hole))
        .unwrap();
        // 1 ms apart, and 9 ms for a pair
        let pairs: Vec<(HostId, HostId)> = (fabric.hosts[0].iter())
            .flat_map(|src| fabric.hosts[1].iter().map(|dst| (*src, *dst)))
            .collect();
        for id in 0..540 {
            let (src, dst) = pairs[id as usize % pairs.len()];
            let at = Time::ZERO + Duration::from_ms(1) * u64::from(id);
            let flow = Flow::new(dst, id, MSS);
            fabric.network.start(at, src, flow).unwrap();
        }
        let (run, done) = run(fabric.network, Duration::from_ms(1_000));
        assert_eq!(done.len(), 540);
        let mut timeouts = vec![0; pairs.len()];
        for done in done {
            timeouts[done.id as usize % pairs.len()] += done.timeouts;
        }
        let probed = sensed(&run, pairs[0].0, fabric.leaves[1], 2).is_some();
        runs[usize::from(probed)] += 1;
        let hit = timeouts.iter().filter(|count| **count == 4).count();
        let spared = timeouts.iter().filter(|count| **count == 0).count();
        assert_eq!(hit + spared, pairs.len(), "{timeouts:?}");
        let expected = if probed { 2..8 } else { 0..1 };
        assert!(expected.contains(&hit), "{timeouts:?}");
    }
    assert!(!runs.contains(&0), "{runs:?}");
}

/// 3 of 4 paths lose everything, and there are no probes. 4 RTOs on each at most, and every flow
/// takes the one that is left
#[test]
fn flows_find_the_path_that_is_left() {
    let mut all = 0;
    for seed in 0..5 {
        let probe_interval = None;
        let mut fabric = fabric(
            2,
            seed,
            Config {
                probe_interval,
                ..config()
            },
        );
        let hole = hole(&fabric.leaves, u32::MAX, 0);
        for spine in &fabric.spines[1..] {
            (fabric
                .network
                .switch_loss(Time::ZERO, *spine, Time::MAX, hole))
            .unwrap();
        }
        for id in 0..20 {
            let at = Time::ZERO + Duration::from_ms(500) * u64::from(id);
            let (src, dst) = (fabric.hosts[0][0], fabric.hosts[1][0]);
            let flow = Flow::new(dst, id, MSS);
            fabric.network.start(at, src, flow).unwrap();
        }
        let (_, done) = run(fabric.network, Duration::from_ms(20_000));
        assert_eq!(done.len(), 20);
        let timeouts: u32 = done.iter().map(|done| done.timeouts).sum();
        assert!(timeouts <= 12, "{done:?}");
        assert!(done[15..].iter().all(|done| done.timeouts == 0));
        all += timeouts;
    }
    // the first path is the one that is left for 1 in 4
    assert!(all > 0);
}

/// one path loses all ACKs of a rack. that of the segment that comes again takes another
#[test]
fn an_ack_leaves_the_path_of_one_that_got_lost() {
    let probe_interval = None;
    let mut fabric = fabric(
        2,
        1,
        Config {
            probe_interval,
            ..config()
        },
    );
    let acks = PacketLoss {
        packets: Match {
            src: Some(fabric.leaves[1]),
            ..Match::ALL
        },
        model: LossModel::ALL,
    };
    (fabric
        .network
        .switch_loss(Time::ZERO, fabric.spines[2], Time::MAX, acks))
    .unwrap();
    for id in 0..200 {
        let at = Time::ZERO + Duration::from_ms(2) * u64::from(id);
        let (src, dst) = (fabric.hosts[0][0], fabric.hosts[1][0]);
        fabric
            .network
            .start(at, src, Flow::new(dst, id, MSS))
            .unwrap();
    }
    let (_, done) = run(fabric.network, Duration::from_ms(1_000));
    assert_eq!(done.len(), 200);
    let timeouts: u32 = done.iter().map(|done| done.timeouts).sum();
    assert!(done.iter().all(|done| done.timeouts <= 1));
    // it hears nothing of the paths of ACKs, and picks among them at random
    assert!((30..70).contains(&timeouts), "{timeouts}");
}

/// a spine loses 5% of all packets. a host that sends gives up the path over it, and no other
#[test]
fn a_path_that_loses_packets_at_random_is_given_up() {
    let mut fabric = fabric(3, 1, config());
    let loss = LossModel::random(0.05);
    (fabric
        .network
        .switch_loss(Time::ZERO, fabric.spines[3], Time::MAX, loss))
    .unwrap();
    let (src, dst) = (fabric.hosts[0][1], fabric.hosts[2][1]);
    for id in 0..200 {
        let at = Time::ZERO + Duration::from_us(500) * u64::from(id);
        fabric
            .network
            .start(at, src, Flow::new(dst, id, 100_000))
            .unwrap();
    }
    let (run, done) = run(fabric.network, Duration::from_ms(300));
    assert_eq!(done.len(), 200);
    for path in 0..PATHS {
        let (.., failed) = sensed(&run, src, fabric.leaves[2], path).unwrap();
        assert_eq!(failed, path == 3, "{path}");
    }
}

/// a flow of 20 MB needs 16.5 ms. after 1 ms all cables to its rack but one go on at 1 Gb/s. it has
/// sent enough to leave the path it is on, and finds the one that is left
#[test]
fn a_flow_leaves_a_congested_path() {
    for seed in 0..4 {
        let mut fabric = fabric(2, seed, config());
        for spine in &fabric.spines[1..] {
            let (at, port) = (Time::ZERO + Duration::from_ms(1), PortId::Switch(*spine, 1));
            (fabric.network.link_speed(at, port, Speed::gbps(1))).unwrap();
        }
        let (src, dst) = (fabric.hosts[0][0], fabric.hosts[1][0]);
        let flow = Flow::new(dst, 0, 20_000_000);
        fabric.network.start(Time::ZERO, src, flow).unwrap();
        let (_, done) = run(fabric.network, Duration::from_ms(300));
        assert!(done[0].fct < Duration::from_ms(25), "{done:?}");
    }
}
