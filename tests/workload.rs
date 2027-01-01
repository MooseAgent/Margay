//! workloads and the network of leaves and spines, against numbers worked out by hand

mod common;

use common::Both;
use margay::kernel::{Duration, NodeId, Time};
use margay::model::presets::hpcc_2019::{HADOOP, WEB_SEARCH};
use margay::model::presets::{dctcp_2010, pfabric_2013};
use margay::model::tcp::{self, Algorithm, Config, EcnMode, Tcp};
use margay::model::workload::{self, Arrival};
use margay::model::{
    Directory, Flow, HostId, LeafSpine, Link, MarkAt, Marking, Network, Queue, Rate, Record, Speed,
};
use std::sync::Arc;

/// the network of pFabric: 144 hosts on links of 10 Gb/s
const HOSTS: u32 = 144;
/// half load on a link of 10 Gb/s
const HALF: Rate = Rate::gbps(5);

fn second() -> Time {
    Time::ZERO + Duration::from_s(1)
}

/// a host at half load asks for 5 Gb/s. a web search flow is 1,711,250 bytes on average,
/// so a host starts 365.2 flows a second and 144 hosts start 52,593
#[test]
fn poisson_flows_ask_for_their_load() {
    let flows = workload::poisson(1, HOSTS, WEB_SEARCH, HALF, second());
    assert!(flows.len().abs_diff(52_593) < 1_052, "{}", flows.len());
    // 5 Gb/s from each of 144 hosts for a second, in bytes
    let (asked, bytes) = (90_000_000_000u64, flows.iter().map(|flow| flow.size).sum());
    assert!(asked.abs_diff(bytes) < asked / 20, "{bytes}");
    // a tenth of the load is a tenth of the flows
    let light = workload::poisson(1, HOSTS, WEB_SEARCH, Rate::mbps(500), second());
    assert!(light.len().abs_diff(5_259) < 263, "{}", light.len());
}

#[test]
fn flows_come_in_order_from_every_host_to_another() {
    let flows = workload::poisson(1, HOSTS, WEB_SEARCH, HALF, second());
    assert!(flows.windows(2).all(|pair| pair[0].start <= pair[1].start));
    assert!(flows.iter().all(|flow| flow.start < second()));
    assert!(flows.iter().all(|flow| flow.src != flow.dst));
    assert!(
        flows
            .iter()
            .all(|flow| flow.src < HOSTS && flow.dst < HOSTS)
    );
    assert!(
        flows
            .iter()
            .all(|flow| (1..30_000_000).contains(&flow.size))
    );
    for host in 0..HOSTS {
        // 365 on average each way. 250 is six deviations below
        let sent = flows.iter().filter(|flow| flow.src == host).count();
        let received = flows.iter().filter(|flow| flow.dst == host).count();
        assert!(sent > 250 && received > 250, "{host} {sent} {received}");
    }
}

/// every number of a flow, folded into one
fn fold(flows: &[Arrival]) -> u64 {
    flows.iter().fold(0, |sum: u64, flow| {
        let numbers = [
            flow.start.as_ps(),
            flow.src.into(),
            flow.dst.into(),
            flow.size,
        ];
        numbers.iter().fold(sum, |sum, number| {
            (sum ^ number).wrapping_mul(0x0000_0100_0000_01b3)
        })
    })
}

/// the same on every machine: no floating point is used
#[test]
fn a_workload_is_a_function_of_its_seed() {
    let flows = |seed| workload::poisson(seed, HOSTS, WEB_SEARCH, HALF, second());
    assert_eq!(flows(1), flows(1));
    assert_ne!(fold(&flows(1)), fold(&flows(2)));
    assert_eq!(format!("{:016x}", fold(&flows(1))), "daa00c6ce120d05b");
}

#[test]
fn nothing_arrives_without_load_or_a_second_host() {
    let flows = |hosts, offered| workload::poisson(1, hosts, WEB_SEARCH, offered, second());
    assert_eq!(flows(1, HALF), []);
    assert_eq!(flows(HOSTS, Rate(0)), []);
    let two = flows(2, HALF);
    assert!(two.len() > 600 && two.iter().all(|flow| flow.dst == 1 - flow.src));
}

const ROOMY: [Queue; 1] = [Queue::new(u64::MAX)];
const ACCESS: Link = Link::new(Speed::gbps(10), Duration::from_us(1));
/// 40 Gb/s
const TRUNK: Link = Link::new(Speed::gbps(40), Duration::from_us(2));

type Trace = Vec<(Time, NodeId, Record<tcp::Record>)>;

/// pFabric's leaves and spines with TCP at every host, and the flows of `arrivals`
fn leaves_and_spines(switch: &[Queue], arrivals: &[Arrival]) -> (Trace, Arc<Directory>) {
    let config = Config {
        ecn: EcnMode::Dctcp(dctcp_2010::DCTCP),
        ..Config::new(dctcp_2010::MIN_RTO)
    };
    let mut network = Network::new(1);
    let fabric = LeafSpine {
        host_link: ACCESS,
        fabric_link: TRUNK,
        switch_queues: switch,
        host_queues: &ROOMY,
        ..pfabric_2013::FABRIC
    };
    let host = |_| (Tcp::new(config, Algorithm::RENO), ());
    let fabric = fabric.build(&mut network, host).unwrap();
    for (id, arrival) in (0..).zip(arrivals) {
        let flow = Flow::new(fabric.hosts[arrival.dst as usize], id, arrival.size);
        let from = fabric.hosts[arrival.src as usize];
        network.start(arrival.start, from, flow).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::new(inputs);
    let mut trace = Trace::new();
    run.run(Time::MAX, &mut trace).unwrap();
    (trace, nodes.directory)
}

fn took(trace: &Trace) -> Vec<Duration> {
    let done = trace.iter().filter_map(|(_, _, record)| match record {
        Record::Transport(tcp::Record::Completion {
            fct: took,
            timeouts: 0,
            ..
        }) => Some(*took),
        _ => None,
    });
    done.collect()
}

/// one segment and its acknowledgement. under one leaf: two links of 10 Gb/s each way
/// and four cables of 1 us. over a spine: two links of 40 Gb/s and four cables of 2 us more
#[test]
fn a_segment_crosses_leaves_and_spines_at_the_rate_of_each_line() {
    let one = |to| Arrival {
        start: Time::ZERO,
        src: 0,
        dst: to,
        size: 1_460,
    };
    let (data, ack) = (1_500, 40);
    let (trace, directory) = leaves_and_spines(&ROOMY, &[one(1)]);
    let near = ACCESS.speed.time(2 * data + 2 * ack) + ACCESS.delay * 4;
    assert_eq!(took(&trace), [near]);
    let (trace, _) = leaves_and_spines(&ROOMY, &[one(16)]);
    let far = near + TRUNK.speed.time(2 * data + 2 * ack) + TRUNK.delay * 4;
    assert_eq!(took(&trace), [far]);
    // 144 hosts. one path within a leaf, one through each of the four spines to another
    let at = |host| directory.address(HostId(host), 0).unwrap();
    let paths = |from, to| directory.paths(at(from), at(to));
    assert_eq!(
        (
            directory.address(HostId(143), 1),
            directory.address(HostId(144), 0)
        ),
        (None, None)
    );
    assert_eq!(
        (paths(0, 1), paths(0, 16), paths(15, 16), paths(143, 0)),
        (1, 4, 4, 4)
    );
}

/// 2 ms of Hadoop flows at 30% load through queues that mark and do not drop: every flow
/// ends without a wait, on every executor alike
#[test]
fn a_workload_runs_to_its_end() {
    let marking = [Queue {
        marking: Some(Marking {
            kmin: 65 * 1_500,
            kmax: 65 * 1_500,
            pmax: Marking::ALWAYS,
            at: MarkAt::Enqueue,
            last_hop: true,
        }),
        ..Queue::new(1_000 * 1_500)
    }];
    let until = Time::ZERO + Duration::from_ms(2);
    let flows = workload::poisson(1, HOSTS, HADOOP, Rate::gbps(3), until);
    assert!(flows.len() > 800, "{}", flows.len());
    let (trace, _) = leaves_and_spines(&marking, &flows);
    assert_eq!(took(&trace).len(), flows.len());
}
