//! LinkGuardian sends again what a link corrupts, and hosts see each packet once and in order

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::presets::linkguardian_2023::{LINKGUARDIAN, REORDERING_100G};
use margay::model::program::linkguardian::{Config, Counters, LinkGuardian, Reordering};
use margay::model::{
    Device, Flow, Link, LossModel, Network, Nic, NodeMap, Packet, Queue, Random, Record, Speed,
    Transport,
};
use std::num::NonZeroU64;

/// 100 Gb/s and 1 us
const BYTE: Duration = Duration::from_ps(80);
const LINK: Link = Link::new(Speed::gbps(100), Duration::from_us(1));
const BYTES: u32 = 1_000;
/// of a packet of `BYTES` on a protected link
const SLOT: Duration = Duration::from_ps(80 * 1_003);
/// a round takes 1 us and what 1,000 bytes take
const CONFIG: Config = Config {
    loopback: LINK,
    ..LINKGUARDIAN
};
const NB: Config = Config {
    reordering: None,
    ..CONFIG
};
const ROUND: Duration = Duration::from_ns(1_080);

/// `Flow::size` packets, numbered from 0, one every `period`
#[derive(Clone)]
struct Numbers {
    period: Duration,
}

impl Transport for Numbers {
    /// class and number
    type Header = (u8, u64);
    type Timer = (Flow, u64);
    /// of what has come
    type Record = (u8, u64);

    const USES_FLOW_CLASS: bool = true;

    fn start<N: Nic<Numbers>>(&mut self, flow: Flow, nic: &mut N) {
        self.timer((flow, 0), nic);
    }

    fn timer<N: Nic<Numbers>>(&mut self, (flow, number): (Flow, u64), nic: &mut N) {
        let class = flow.class.unwrap();
        let dst = nic.directory().address(flow.dst, 0).unwrap();
        let packet = Packet::new(dst, nic.address(0), BYTES, (class, number));
        nic.send(0, Packet { class, ..packet });
        if number + 1 < flow.size {
            nic.timer(self.period, (flow, number + 1));
        }
    }

    fn receive<N: Nic<Numbers>>(&mut self, _: u32, packet: Packet<(u8, u64)>, nic: &mut N) {
        assert_eq!((packet.bytes, packet.class), (BYTES, packet.header.0));
        nic.record(|| packet.header);
    }
}

type Heard = Vec<(Time, u8, u64)>;

type Node = Device<Numbers, (), LinkGuardian>;

struct Row {
    run: Both<Node>,
    nodes: NodeMap,
}

/// a host, two switches and a host in a row, whose links between the switches have `loss` and are
/// protected. `flows`: from which host, class, packets
fn row(
    (seed, config): (u64, Config),
    period: Duration,
    loss: [LossModel; 2],
    flows: &[(usize, u8, u64)],
) -> Row {
    let mut network = Network::with_program(seed, LinkGuardian::new(config, &[]));
    let switches = [(); 2].map(|()| network.switch(Duration::ZERO));
    let queues = &[Queue::new(1 << 30); 8][..];
    let hosts = switches.map(|switch| {
        let host = Numbers { period };
        network
            .host(switch, LINK, (queues, queues), host, ())
            .unwrap()
    });
    let links = loss.map(|loss| Link { loss, ..LINK });
    network
        .link(switches[0], switches[1], links, queues)
        .unwrap();
    let both = switches.map(|switch| (switch, 1));
    network.program(LinkGuardian::new(config, &both));
    for (id, &(from, class, packets)) in (0..).zip(flows) {
        let flow = Flow {
            class: Some(class),
            ..Flow::new(hosts[1 - from], id, packets)
        };
        network.start(Time::ZERO, hosts[from], flow).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let run = Both::with_checksum(inputs);
    Row { run, nodes }
}

impl Row {
    /// what each host hears until nothing happens any more
    fn heard(&mut self) -> [Heard; 2] {
        let mut trace = Vec::new();
        self.run.run(Time::MAX, &mut trace).unwrap();
        [0, 1].map(|host| {
            let node = self.nodes.hosts[host];
            let here = trace.iter().filter(|(_, at, _)| *at == node);
            let heard = here.filter_map(|(time, _, record)| match record {
                Record::Transport((class, number)) => Some((*time, *class, *number)),
                _ => None,
            });
            heard.collect()
        })
    }

    fn counters(&self) -> [Counters; 2] {
        [0, 1].map(|at| {
            let switch = self.run.node(self.nodes.switches[at]).switch();
            switch.unwrap().program().counters()
        })
    }
}

fn every(nth: u64) -> LossModel {
    LossModel::Every(NonZeroU64::new(nth).unwrap())
}

fn numbers(heard: &Heard) -> Vec<u64> {
    heard.iter().map(|(.., number)| *number).collect()
}

/// host 0 sends `packets` in class 1 back to back, and of all that crosses the link the packets
/// `nth`, 2 `nth` and so on are lost
fn lossy(config: Config, nth: u64, packets: u64) -> (Heard, Counters) {
    let loss = [every(nth), LossModel::None];
    let mut row = row((1, config), BYTE * 1_000, loss, &[(0, 1, packets)]);
    let [_, heard] = row.heard();
    (heard, row.counters()[1])
}

/// packet 4 of 0 to 7 is lost, and is asked for when 5 comes. the notification takes a cable and
/// its 64 bytes, the search up to a round, and the copy may find another packet on the wire. the
/// others wait for it, or go on without order
#[test]
fn a_lost_packet_goes_again() {
    let (heard, counters) = lossy(CONFIG, 5, 8);
    assert_eq!(numbers(&heard), [0, 1, 2, 3, 4, 5, 6, 7]);
    let want = Counters {
        lost: 1,
        recovered: 1,
        max_queued: counters.max_queued,
        ..Counters::default()
    };
    assert_eq!(counters, want);
    let (late, _) = lossy(NB, 5, 8);
    assert_eq!(numbers(&late), [0, 1, 2, 3, 5, 6, 7, 4]);
    // packet 5 comes to a host that has order as soon as without
    let least = LINK.delay * 2 + BYTE * 64 + SLOT;
    let took = late[7].0 - late[4].0;
    assert!(took >= least && took <= least + ROUND + SLOT, "{took:?}");
    assert_eq!(heard[4].0, late[7].0);
    // it waits for packet 5 to come round, and has been there for so long
    let round = heard[5].0 - heard[4].0;
    assert!(
        round >= BYTE * 1_000 && round <= ROUND + SLOT * 3,
        "{round:?}"
    );
}

/// the last packet of 5 is lost. a dummy shows it, and without dummies nothing does
#[test]
fn a_dummy_shows_a_loss_at_the_tail() {
    for config in [CONFIG, NB] {
        let (heard, counters) = lossy(config, 5, 5);
        assert_eq!(numbers(&heard), [0, 1, 2, 3, 4]);
        assert_eq!((counters.lost, counters.recovered), (1, 1));
        let silent = Config {
            dummies: 0,
            ..config
        };
        let (heard, counters) = lossy(silent, 5, 5);
        assert_eq!(numbers(&heard), [0, 1, 2, 3]);
        assert_eq!(counters.lost, 0);
    }
}

/// a link that loses nothing: a packet has 3 bytes more, and nothing waits
#[test]
fn a_whole_link_costs_the_number() {
    let (heard, counters) = lossy(CONFIG, 1 << 40, 100);
    assert_eq!(numbers(&heard), Vec::from_iter(0..100));
    assert_eq!(counters, Counters::default());
    // three cables. the second link is the slowest, and the first and last packet wait for one
    // slot on each of the others
    let last = LINK.delay * 3 + SLOT * 100 + BYTE * 2_000;
    assert_eq!(heard[99].0, Time::ZERO + last);
}

/// number 2 of 5 is lost, and its copy, the sixth packet on the link. the others wait for
/// `timeout` after number 3 has shown the gap, and go on without it as they come round
#[test]
fn a_packet_is_given_up() {
    let config = Config {
        dummies: 0,
        ..CONFIG
    };
    let (heard, counters) = lossy(config, 3, 5);
    assert_eq!(numbers(&heard), [0, 1, 3, 4]);
    assert_eq!(
        (counters.lost, counters.recovered, counters.timeouts),
        (1, 0, 1)
    );
    let waited = heard[2].0 - heard[1].0;
    let least = REORDERING_100G.timeout + SLOT * 2;
    assert!(waited >= least && waited <= least + ROUND, "{waited:?}");
}

/// packets that wait at a slow port pile up there until the far end is paused. what leaves it
/// before it hears of that takes two cables, and two packets may have begun
#[test]
fn a_full_buffer_pauses_the_link() {
    let threshold = 10_000;
    let reordering = Reordering {
        // longer than a round of all that wait
        timeout: Duration::from_ms(1),
        pause_threshold: threshold,
        resume_threshold: threshold / 2,
    };
    let config = Config {
        loopback: Link::new(Speed::gbps(10), Duration::from_us(1)),
        reordering: Some(reordering),
        ..CONFIG
    };
    let (heard, counters) = lossy(config, 50, 99);
    assert_eq!(numbers(&heard), Vec::from_iter(0..99));
    assert_eq!((counters.recovered, counters.timeouts), (1, 0));
    let under_way = LINK.delay.as_ps() * 2 / BYTE.as_ps();
    let queued = counters.max_queued - threshold;
    assert!(queued <= under_way + 2_000, "{queued}");
    // the port has sent a tenth of it meanwhile
    assert!(queued >= under_way * 9 / 10 - 2_000, "{queued}");
}

/// links of random loss rates that carry two classes both ways, and one that is not protected:
/// every packet comes once, in order, unless a loss was counted that no copy made good
#[test]
fn random_links_lose_nothing_unseen() {
    let mut random = Random::new(7, 0, 0);
    let (mut lost, mut timeouts) = (0, 0);
    for seed in 0..60 {
        let chance = |random: &mut Random| {
            let most = 1 << [22, 26, 30][random.below(3) as usize];
            LossModel::Bernoulli(random.below(most) as u32)
        };
        let loss = [chance(&mut random), chance(&mut random)];
        let kilobytes = random.below(40);
        let reordering = Reordering {
            timeout: Duration::from_us(3 + random.below(8)),
            pause_threshold: kilobytes * 1_000 + 3_000,
            resume_threshold: kilobytes * 1_000,
        };
        let config = Config {
            copies: 1 + random.below(3) as u32,
            loopback: Link {
                delay: Duration::from_ns(random.below(2_000)),
                ..LINK
            },
            reordering: (random.below(3) > 0).then_some(reordering),
            first_class: 1,
            last_class: 5,
            ..LINKGUARDIAN
        };
        let period = BYTE * (1_000 + random.below(4_000));
        let packets = 1 + random.below(400);
        let flows = [
            (0, 2, packets),
            (0, 4, packets),
            (1, 2, packets),
            (1, 3, packets),
            (0, 0, packets),
        ];
        let mut row = row((seed, config), period, loss, &flows);
        let heard = row.heard();
        let counters = row.counters();
        for (host, heard) in heard.iter().enumerate() {
            let mut missing = 0;
            for class in [2, 3, 4] {
                let sent = flows
                    .iter()
                    .any(|(from, of, _)| *from != host && *of == class);
                let mut came: Vec<u64> = (heard.iter())
                    .filter(|(_, of, _)| *of == class)
                    .map(|(.., number)| *number)
                    .collect();
                if config.reordering.is_none() {
                    came.sort_unstable();
                }
                assert!(came.is_sorted_by(|a, b| a < b), "{seed}: {came:?}");
                missing += if sent { packets - came.len() as u64 } else { 0 };
            }
            let Counters {
                lost, recovered, ..
            } = counters[host];
            assert!(missing >= lost - recovered, "{seed}: {missing}");
            // the end of a flow may be lost with its dummies, and a packet that waits as the
            // time is over
            let unseen = missing - (lost - recovered);
            assert!(unseen <= 4 + counters[host].timeouts, "{seed}: {unseen}");
        }
        lost += counters[0].lost + counters[1].lost;
        timeouts += counters[0].timeouts + counters[1].timeouts;
    }
    assert!(lost > 1_000 && timeouts > 10, "{lost} {timeouts}");
}
