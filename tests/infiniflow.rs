//! InfiniFlow against arithmetic: what a port sends with the credits it has, and what a channel
//! that is held up takes from the others

mod common;

use common::Both;
use margay::kernel::{Duration, NodeId, Time};
use margay::model::program::infiniflow::{Config, InfiniFlow};
use margay::model::{
    Device, Flow, HostId, Link, Network, OpenLoop, Queue, Random, Record, Speed, SwitchId,
    open_loop,
};

/// 1,000 bytes and headers, which take 83.84 ns at 100 Gb/s. no preamble and no gap
const PACKET: u32 = 1_048;
const LINK: Link = Link::new(Speed::gbps(100), Duration::from_us(1));
/// from a host to its NIC
const INSIDE: Link = Link::new(Speed::per_byte(Duration::from_ps(1)), Duration::from_us(1));
/// for credit updates, for a class that goes first, and for data
const QUEUES: [Queue; 3] = [Queue::new(1 << 40); 3];

const fn config(channels: u32, packets: u32) -> Config {
    Config {
        channels,
        buffer: packets * PACKET,
        qmin: 3 * PACKET,
        qmax: 6 * PACKET,
        priority_class: 1,
        update_size: 30,
    }
}

type Net = Network<OpenLoop, (), InfiniFlow<open_loop::Segment>>;

/// a host behind a NIC of its own at `switch`
fn host(network: &mut Net, switch: SwitchId, link: Link) -> HostId {
    let nic = network.switch(Duration::ZERO);
    network.link(switch, nic, link, &QUEUES).unwrap();
    let transport = OpenLoop::new(open_loop::Config {
        mss: 1_000,
        header: 48,
        class: 2,
        spray: false,
    });
    (network.host(nic, INSIDE, (&QUEUES, &QUEUES), transport, ())).unwrap()
}

struct Ran {
    run: Both<Device<OpenLoop, (), InfiniFlow<open_loop::Segment>>>,
    switches: Vec<NodeId>,
    /// when the last byte of each flow came
    done: Vec<Time>,
}

fn finish(network: Net, until: Time) -> Ran {
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(until, &mut trace).unwrap();
    let done = trace.iter().map(|(time, _, record)| match record {
        Record::Transport(_) => *time,
        _ => panic!("{record:?}"),
    });
    Ran {
        done: done.collect(),
        switches: nodes.switches,
        run,
    }
}

impl Ran {
    fn program(&self, switch: SwitchId) -> &InfiniFlow<open_loop::Segment> {
        let node = self.run.node(self.switches[switch.0 as usize]);
        node.switch().unwrap().program()
    }
}

/// with a buffer of 10 packets one channel has 9 in flight, as it stays below its limit, and two
/// have 10. the credits of a packet are back after a round trip of the link
#[test]
fn a_port_sends_what_its_credits_last_for() {
    for (flows, window) in [(1, 9), (2, 10)] {
        let mut network = Network::with_program(1, InfiniFlow::new(config(8, 10)));
        let switch = network.switch(Duration::ZERO);
        let [from, to] = [(); 2].map(|()| host(&mut network, switch, LINK));
        let packets = 1_000;
        for id in 0..flows {
            let flow = Flow::new(to, id, 1_000 * packets / u64::from(flows));
            network.start(Time::ZERO, from, flow).unwrap();
        }
        let ran = finish(network, Time::MAX);
        let (packet, update) = (LINK.speed.time(PACKET.into()), LINK.speed.time(30));
        let round = packet + LINK.delay + update + LINK.delay;
        let last = round * ((packets - 1) / window) + packet * ((packets - 1) % window);
        let inside = INSIDE.speed.time(PACKET.into()) + INSIDE.delay;
        let there = inside + (packet + LINK.delay) * 2 + inside;
        assert_eq!(ran.done.last(), Some(&(Time::ZERO + last + there)));
        assert_eq!(ran.done.len(), flows as usize);
    }
}

/// host 0 sends to a host with a tenth of its link and to one with all of it. the second flow
/// gets what the first leaves if it has a channel of its own, and if the limit of the first can
/// fall. if not, they send a packet each in turn
#[test]
fn a_channel_that_is_held_up_holds_up_no_other() {
    let slow = Link::new(Speed::gbps(10), LINK.delay);
    let falls = config(8, 100);
    let stays = Config {
        qmax: falls.buffer,
        ..falls
    };
    for (config, second, share) in [(falls, 1, 86..=90), (stays, 1, 9..=12), (falls, 8, 9..=12)] {
        let mut network = Network::with_program(1, InfiniFlow::new(config));
        let switch = network.switch(Duration::ZERO);
        let hosts = [LINK, slow, LINK].map(|link| host(&mut network, switch, link));
        for (id, to) in [(0, hosts[1]), (second, hosts[2])] {
            let flow = Flow::new(to, id, 1 << 24);
            network.start(Time::ZERO, hosts[0], flow).unwrap();
        }
        let ran = finish(network, Time::ZERO + Duration::from_ms(1));
        let port = |port| ran.run.node(ran.switches[0]).port(port).counters().bytes;
        let gbps = port(2) * 8 / 1_000_000;
        assert!(share.contains(&gbps), "{gbps} {share:?}");
        let queued = ran.program(switch).queued(0);
        assert_eq!(
            queued < 20 * PACKET,
            config.qmax < config.buffer,
            "{queued}"
        );
    }
}

/// flows between 8 hosts on 2 leaves and 2 spines, on few channels, with a buffer of 2 to 9
/// packets and limits that fall early and far. all end, and then every port has all its credits
/// back
#[test]
fn every_flow_ends_and_every_credit_comes_back() {
    for seed in 0..20 {
        let mut dice = Random::new(seed, 0, 0);
        let [qmin, more] = [(); 2].map(|()| dice.below(3) as u32 * PACKET);
        let config = Config {
            qmin,
            qmax: qmin + more,
            ..config(1 + dice.below(4) as u32, 2 + dice.below(8) as u32)
        };
        let mut network = Network::with_program(seed, InfiniFlow::new(config));
        let spines = [(); 2].map(|()| network.switch(Duration::ZERO));
        let mut hosts = Vec::new();
        let mut leaves = Vec::new();
        for _ in 0..2 {
            let leaf = network.switch(Duration::ZERO);
            for spine in spines {
                network.link(leaf, spine, LINK, &QUEUES).unwrap();
            }
            hosts.extend((0..4).map(|_| host(&mut network, leaf, LINK)));
            leaves.push(leaf);
        }
        let flows = 100;
        for id in 0..flows {
            let from = dice.below(8) as usize;
            let to = (from + 1 + dice.below(7) as usize) % 8;
            let flow = Flow::new(hosts[to], id, 1 + dice.below(50_000));
            network.start(Time::ZERO, hosts[from], flow).unwrap();
        }
        let ran = finish(network, Time::MAX);
        assert_eq!(ran.done.len(), flows as usize, "seed {seed}");
        for leaf in leaves {
            for spine in 0..2 {
                assert_eq!(ran.program(leaf).credits(spine), config.buffer);
                assert_eq!(ran.program(leaf).queued(spine), 0);
            }
        }
    }
}
