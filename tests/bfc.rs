//! BFC against arithmetic: when a queue is paused and when it goes on, and which flows a pause
//! does not touch

mod common;

use common::Both;
use margay::kernel::{Duration, NodeId, Time};
use margay::model::presets::bfc_2022::{BFC, ROCE, queues};
use margay::model::program::bfc::{Bfc, Config};
use margay::model::roce::FixedRate;
use margay::model::roce::Record;
use margay::model::{
    self, Buffer, Classes, Device, Flow, HostId, Link, Multipath, Network, NetworkError, Pfc,
    Queue, QueueDiscipline, Rate, Roce, Speed, Xoff,
};

/// 1,048 bytes take 83.84 ns at 100 Gb/s and 209.6 ns at 40. no preamble and no gap
const FAST: Link = Link::new(Speed::gbps(100), Duration::from_us(1));
const SLOW: Link = Link::new(Speed::gbps(40), Duration::from_us(1));
const PACKET: u32 = 1_048;

type Transport = Roce<FixedRate>;

struct Ran {
    run: Both<Device<Transport, (), Bfc>>,
    switch: NodeId,
    hosts: Vec<NodeId>,
    trace: Vec<(
        Time,
        NodeId,
        model::Record<Record, std::convert::Infallible, std::convert::Infallible>,
    )>,
}

/// hosts on one switch, by their links, and flows by source, destination and size, all at the
/// same time
fn build(config: Config, links: &[Link], flows: &[(u32, u32, u64)]) -> Ran {
    let network = Network::with_program(1, Bfc::new(config));
    build_on(network, &queues(PACKET), links, flows)
}

fn build_on(
    mut network: Network<Transport, (), Bfc>,
    queues: &[Queue],
    links: &[Link],
    flows: &[(u32, u32, u64)],
) -> Ran {
    let switch = network.switch(Duration::ZERO);
    for link in links {
        let control = FixedRate(Rate::of(link.speed));
        let transport = Roce::new(ROCE, control);
        (network.host(switch, *link, (queues, queues), transport, ())).unwrap();
    }
    for (id, (src, dst, size)) in (0..).zip(flows) {
        let flow = Flow::new(HostId(*dst), id, *size);
        network.start(Time::ZERO, HostId(*src), flow).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    Ran {
        run: Both::with_checksum(inputs),
        switch: nodes.switches[0],
        hosts: nodes.hosts,
        trace: Vec::new(),
    }
}

impl Ran {
    fn until(&mut self, at: Time) {
        self.run.run(at, &mut self.trace).unwrap();
    }

    /// what `host` has sent, and how often it was paused
    fn sent(&self, host: usize) -> (u64, u64) {
        let counters = self.run.node(self.hosts[host]).port(0).counters();
        (counters.packets, counters.pauses)
    }

    /// bytes on the way to `host`
    fn queued(&self, host: u32) -> u64 {
        self.run.node(self.switch).port(host).queue_length()
    }

    fn done(&self) -> Vec<(u32, u32, Duration)> {
        let done = |(_, _, record): &(_, _, model::Record<Record, _, _>)| match record {
            model::Record::Transport(Record::Completion {
                flow,
                retransmits,
                fct,
                ..
            }) => Some((*flow, *retransmits, *fct)),
            _ => None,
        };
        self.trace.iter().filter_map(done).collect()
    }
}

fn at(ps: u64) -> Time {
    Time::ZERO + Duration::from_ps(ps)
}

/// a queue of 9 packets drains within the 2 us of a hop's RTT, and one of 10 does not. the
/// 16th packet is the first that finds one so long, for the 6th leaves at that moment, and the
/// pause gets to the sender as it sends the 40th. it goes on once all from the 16th on have left
/// the queue
#[test]
fn a_flow_is_paused_until_its_excess_is_gone() {
    let (packet, slow, frame) = (83_840, 209_600, 5_120);
    let delay = 1_000_000;
    let mut ran = build(BFC, &[FAST, SLOW], &[(0, 1, 1_000_000)]);
    let paused = delay + 16 * packet + frame + delay;
    ran.until(at(paused - 1));
    assert_eq!(ran.sent(0), (40, 0));
    ran.until(at(paused));
    assert_eq!(ran.sent(0), (40, 1));
    // the 40th comes as the switch sends the 16th
    ran.until(at(delay + 40 * packet));
    assert_eq!(ran.queued(1), 24 * u64::from(PACKET));
    let resumed = delay + packet + 39 * slow + frame + delay;
    ran.until(at(resumed - 1));
    assert_eq!(ran.sent(0), (40, 1));
    assert_eq!(ran.queued(1), 0);
    ran.until(at(resumed));
    assert_eq!(ran.sent(0), (41, 1));
    ran.until(Time::MAX);
    assert_eq!(ran.done().len(), 1);
}

/// host 0 sends to a host with a tenth of its link and to one with all of it. the second flow
/// takes what the first leaves
#[test]
fn a_pause_spares_the_other_flows_of_a_host() {
    let tenth = Link {
        speed: Speed::gbps(10),
        ..FAST
    };
    let flows = [(0, 1, 1 << 40), (0, 2, 1 << 40)];
    let mut ran = build(BFC, &[FAST, tenth, FAST], &flows);
    ran.until(at(1_000_000_000));
    let bytes = |ran: &Ran, port| ran.run.node(ran.switch).port(port).counters().bytes;
    let before = [1, 2].map(|port| bytes(&ran, port));
    ran.until(at(2_000_000_000));
    let gbps = [1, 2].map(|port| (bytes(&ran, port) - before[port as usize - 1]) / 125_000);
    assert!((8..=10).contains(&gbps[0]), "{gbps:?}");
    assert!((88..=92).contains(&gbps[1]), "{gbps:?}");
}

/// 31 flows of host 0 take all queues to host 2. then host 1 sends one packet there, which
/// joins one of them
#[test]
fn a_single_packet_pauses_nothing_unless_told_to() {
    let mut flows = vec![(0, 2, 100_000); 31];
    flows.push((1, 2, 1_000));
    for pause_single in [true, false] {
        let config = Config {
            pause_single,
            ..BFC
        };
        let far = Link {
            delay: Duration::from_us(20),
            ..FAST
        };
        let mut ran = build(config, &[FAST, far, SLOW], &flows);
        ran.until(at(100_000_000));
        assert!(ran.sent(0).1 > 0);
        assert_eq!(ran.sent(1), (1, u64::from(pause_single)));
        ran.until(Time::MAX);
        assert_eq!(ran.done().len(), flows.len());
    }
}

/// 4 hosts with 16 flows each to one, which is more than the switch has queues
#[test]
fn flows_that_share_a_queue_lose_nothing() {
    let flows: Vec<_> = (0..64).map(|flow| (1 + flow % 4, 0, 200_000)).collect();
    let mut ran = build(BFC, &[FAST; 5], &flows);
    ran.until(Time::MAX);
    let done = ran.done();
    assert_eq!(done.len(), flows.len());
    assert!(done.iter().all(|(_, retransmits, _)| *retransmits == 0));
    // all bytes over one link, and nothing idle for long
    let least = FAST.speed.time(64 * 200 * u64::from(PACKET));
    let last = done.iter().map(|(.., fct)| *fct).max().unwrap();
    assert!(last * 20 < least * 21, "{last:?} {least:?}");
}

/// PFC and BFC pause the same class of a sender. with a threshold above BFC's, and one at which
/// it lets go earlier, PFC changes nothing, though its pauses begin and end within BFC's
#[test]
fn a_sender_goes_on_once_neither_pauses_it() {
    let run = |pfc: Option<Pfc>| {
        let mut network = Network::with_program(1, Bfc::new(BFC));
        network.buffer(Buffer {
            pfc,
            ..Buffer::new(1 << 30)
        });
        let flows = [(0, 1, 1_000_000)];
        let mut ran = build_on(network, &queues(PACKET), &[FAST, SLOW], &flows);
        let sent: Vec<_> = (1..200)
            .map(|us| {
                ran.until(at(us * 1_000_000));
                ran.sent(0)
            })
            .collect();
        (sent, ran.done())
    };
    let pfc = |packets: u64, offset: u64| Pfc {
        classes: Classes::range(1..=31),
        xoff: Xoff::Bytes(packets * u64::from(PACKET)),
        xon_offset: offset * u64::from(PACKET),
    };
    let alone = run(None);
    assert_eq!(run(Some(pfc(12, 4))), alone);
}

/// BFC keeps account of its queues by the order in which packets came
#[test]
#[should_panic(expected = "first in, first out")]
fn a_queue_by_rank_is_refused() {
    let mut queues = queues(PACKET);
    queues[7].discipline = QueueDiscipline::Pfabric;
    let network = Network::with_program(1, Bfc::new(BFC));
    build_on(network, &queues, &[FAST, SLOW], &[(0, 1, 1)]).until(Time::MAX);
}

/// source routing uses up the entropy values by which BFC knows flows
#[test]
fn source_routing_is_refused() {
    let mut network = Network::<Transport, (), _>::with_program(1, Bfc::new(BFC));
    network.multipath(Multipath::SourceRouting);
    let refused = network.build().map(|_| ()).err();
    assert!(
        matches!(refused, Some(NetworkError::Program(_))),
        "{refused:?}"
    );
}
