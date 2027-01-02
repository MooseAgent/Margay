//! every transport that sends again what is lost, between hosts whose links lose packets both
//! ways and whose cables are cut for a time: each flow ends, its receiver hears of it once, and
//! then nothing is left to happen

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::paths::Spray;
use margay::model::presets::{
    bbr_2016, bfc_2022, bolt_2023, conweave_ns3_236a801 as conweave, dcpim_2022,
    draft_ietf_ccwg_bbr_07, homa_2018, hpcc_2019, linux_6_18, low_2000, ndp_2017,
    ns2_xpass_f4e38bc as ns2_xpass, ns3_datacenter_4dd55d8 as ns3, pfabric_2013, phost_2015,
    rfc_9438, sird_2025, ue_1_1, uet_htsim_65ea315 as htsim,
};
use margay::model::program;
use margay::model::program::telemetry::{Telemetry, TelemetryHeader};
use margay::model::roce::{self, dcqcn, dctcp, hpcc, powertcp, timely};
use margay::model::tcp::mptcp::{self, Mptcp};
use margay::model::tcp::{self, Algorithm, CongestionControl, IdleRestart, Recovery, Tcp};
use margay::model::uet::{self, Nscc, Uet};
use margay::model::{
    Application, Asic, Classes, Clock, Clocked, Dcpim, Descriptor, Events, ExpressPass, Flow, Homa,
    Hop, Host, HostId, Link, LossModel, Managed, MessageHandler, Ndp, Network, Phost, Program,
    Queue, Random, Rate, ReceivedFlow, Record, Roce, Sird, Speed, SwitchId, Transport, Trimming,
};
use margay::model::{dcpim, expresspass, homa, sird};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fmt::Debug;

const HOSTS: u32 = 4;
const FLOWS: u32 = 24;

/// writes down what its host is told of a flow
#[derive(Clone, Copy)]
struct Listener;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Heard {
    Sent(u32),
    Received(u32),
}

impl<M> Application<M> for Listener {
    type Timer = Infallible;
    type Input = Flow;
    type Record = Heard;

    fn input<H: Host<Listener, M>>(&mut self, flow: Flow, host: &mut H) {
        host.start(flow);
    }

    fn timer<H: Host<Listener, M>>(&mut self, timer: Infallible, _: &mut H) {
        match timer {}
    }

    fn sent<H: Host<Listener, M>>(&mut self, flow: Flow, host: &mut H) {
        host.record(|| Heard::Sent(flow.id));
    }

    fn received<H: Host<Listener, M>>(
        &mut self,
        ReceivedFlow { id, .. }: ReceivedFlow,
        host: &mut H,
    ) {
        host.record(|| Heard::Received(id));
    }
}

/// adds telemetry, and sends some packets twice, the second time up to 20 us later
#[derive(Clone, Default)]
struct Copies {
    /// of 100 packets
    share: u64,
    held: BTreeMap<u32, Descriptor>,
    count: u32,
}

impl<H: TelemetryHeader + Clone + Send> Program<H> for Copies {
    type Shim = ();
    type Message = Infallible;
    type Timer = u32;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = u64;

    const EVENTS: Events = Events::NONE.ingress().egress();
    const SELECTS_NEXT_HOPS: bool = false;
    const READS_ENTROPY: bool = false;

    fn ingress<X: Asic<H, Copies>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        if asic.random().below(100) < self.share {
            self.count += 1;
            self.held.insert(self.count, asic.replicate(&packet));
            let ns = 1 + asic.random().below(20_000);
            asic.timer(Duration::from_ns(ns), self.count);
        }
        asic.forward(packet);
    }

    fn timer<X: Asic<H, Copies>>(&mut self, number: u32, asic: &mut X) {
        asic.forward(self.held.remove(&number).unwrap());
    }

    fn registers(&self, switch: SwitchId, port: u32) -> u64 {
        Program::<H>::registers(&Telemetry, switch, port)
    }

    fn egress<P: Hop<H, ()>>(port: &mut u64, hop: &mut P) {
        <Telemetry as Program<H>>::egress(port, hop);
    }
}

/// what one case is made of
#[derive(Clone, Copy, Debug)]
struct Case {
    seed: u64,
    link: Link,
    /// of a full packet of 4 KB and its answer, with nothing queued
    base_rtt: Duration,
    /// bytes a queue holds
    queue_size: u64,
    /// between two leaves that share the hosts. without spines all are at one switch
    spines: u32,
    /// a flow names one of so many from 1 on, or none
    classes: u8,
}

impl Case {
    fn draw(seed: u64) -> Case {
        let mut dice = Random::new(seed, 0, 0);
        let mut pick = |from: [u64; 3]| from[dice.below(3) as usize];
        // cables of 4 m to 2 km, and from one lost packet in a thousand to one in ten
        let delay = Duration::from_ns(pick([20, 500, 10_000]));
        let speed = Speed::gbps(pick([10, 100, 400]));
        let loss = LossModel::Bernoulli((pick([1, 20, 100]) << 32).div_euclid(1_000) as u32);
        Case {
            seed,
            link: Link {
                loss,
                ..Link::new(speed, delay)
            },
            base_rtt: delay * 4 + speed.time(2 * (4_150 + 64)),
            queue_size: pick([12_000, 60_000, 1 << 30]),
            spines: 0,
            classes: 0,
        }
    }

    /// for data. it marks from a fifth of its size on, or of 60 kB
    fn queue(self) -> Queue {
        Queue {
            marking: Some(ue_1_1::marking(self.queue_size.min(60_000))),
            ..Queue::new(self.queue_size)
        }
    }

    /// in every third case some packets come twice
    fn copies(self) -> Copies {
        Copies {
            share: 10 * (self.seed % 3 / 2),
            ..Copies::default()
        }
    }

    /// at node `number`. in 2 of 3 cases the clocks do not agree. one that is 25% fast never shows
    /// every fifth ps, so a timer for it comes late. each has a drift of its own, and each link
    /// some loss: without both, senders can stay in step at a full queue, which drops what each
    /// of them needs every time
    fn clocked<T>(self, number: u32, runs: T) -> Clocked<T> {
        let random = &mut Random::new(self.seed, number, 3);
        let mut off = |ppb| Clock::within(Duration::from_us(50), random).drift(ppb);
        let own = 1_000 * number as i32;
        let clock = match self.seed / 2 % 3 {
            0 => Clock::default().drift(own),
            1 => off(250_000_000 - own),
            _ => off(own - 250_000_000),
        };
        Clocked::new(clock, runs)
    }

    /// flows of a byte to 300 kB, many of them small, all within 200 us. some hosts start
    /// several at once
    fn check<T, S>(self, name: &str, program: S, queues: &[Queue], transport: impl Fn(u32) -> T)
    where
        T: Transport + Clone,
        T: Transport<Record: Copy + PartialEq + Debug>,
        S: Program<T::Header>,
        S: Program<T::Header, Input = Infallible, Record = Infallible>,
        T: MessageHandler<<S as Program<<T as Transport>::Header>>::Message>,
    {
        let mut network = Network::with_program(self.seed, program);
        let leaves: Vec<_> = (0..1 + self.spines.min(1))
            .map(|_| network.switch(Duration::ZERO))
            .collect();
        for _ in 0..self.spines {
            let spine = network.switch(Duration::ZERO);
            for leaf in &leaves {
                network.link(*leaf, spine, self.link, queues).unwrap();
            }
        }
        let own = vec![Queue::new(1 << 30); queues.len()];
        for number in 0..HOSTS {
            let leaf = leaves[number as usize % leaves.len()];
            let queues = (queues, &own[..]);
            (network.host(leaf, self.link, queues, transport(number), Listener)).unwrap();
        }
        let mut dice = Random::new(self.seed, 0, 1);
        // of every second case, each for up to 100 us
        for _ in 0..6 * (self.seed % 2) {
            let mut us = |most| Duration::from_us(dice.below(most));
            let from = Time::ZERO + us(300);
            let until = from + us(100);
            match dice.below(u64::from(HOSTS + self.spines)) as u32 {
                host @ 0..HOSTS => network.link_down(from, (HostId(host), 0), until),
                spine => network.link_down(from, (leaves[0], spine - HOSTS), until),
            }
            .unwrap();
        }
        let mut want = BTreeMap::new();
        let mut starts: Vec<u64> = (0..FLOWS).map(|_| 20 * dice.below(10)).collect();
        starts.sort_unstable();
        for (id, us) in (0..).zip(starts) {
            let from = dice.below(HOSTS.into()) as u32;
            let to = (from + 1 + dice.below(u64::from(HOSTS) - 1) as u32) % HOSTS;
            let size = match dice.below(4) {
                0 => 1 + dice.below(100),
                1 => 1 + dice.below(5_000),
                2 => 1 + dice.below(40_000),
                _ => 1 + dice.below(300_000),
            };
            let at = Time::ZERO + Duration::from_us(us);
            let class = match self.classes {
                0 => 0,
                classes => dice.below(u64::from(classes) + 1) as u8,
            };
            let flow = Flow {
                class: Some(class).filter(|class| *class > 0),
                ..Flow::new(HostId(to), id, size)
            };
            network.start(at, HostId(from), flow).unwrap();
            want.insert(Heard::Sent(id), 1);
            want.insert(Heard::Received(id), 1);
        }
        let (inputs, _) = network.build().unwrap();
        let mut run = Both::with_checksum(inputs);
        let mut trace = Vec::new();
        // a flow that never ends has a timer that goes on
        let mut until = Time::ZERO + Duration::from_ms(1);
        while run.next_event().is_some() && run.events() < 2_000_000 {
            run.run(until, &mut trace).unwrap();
            until = until + (until - Time::ZERO);
        }
        let mut heard = BTreeMap::new();
        for (_, _, record) in &trace {
            if let Record::App(what) = record {
                *heard.entry(*what).or_insert(0) += 1;
            }
        }
        assert_eq!(heard, want, "{name}, {self:?}");
        assert_eq!(run.next_event(), None, "{name} goes on, {self:?}");
    }
}

fn tcp<C: CongestionControl + Send>(name: &str, config: tcp::Config, control: &C) {
    for case in (0..12).map(Case::draw) {
        let config = tcp::Config {
            min_rto: Duration::from_ms(1),
            delayed_ack: config.delayed_ack.map(|_| Duration::from_us(100)),
            ..config
        };
        let queues = [case.queue()];
        case.check(name, case.copies(), &queues, |number| {
            case.clocked(number, Tcp::new(config, control.clone()))
        });
    }
}

#[test]
fn tcp_ends_every_flow() {
    let recoveries = [
        Recovery::NewReno,
        Recovery::Sack,
        Recovery::Rack,
        Recovery::Timeout,
    ];
    for recovery in recoveries {
        let config = tcp::Config {
            recovery,
            ..linux_6_18::TCP
        };
        tcp("Reno", config, &linux_6_18::RENO);
        let bare = tcp::Config::new(Duration::from_ms(1));
        let small = tcp::Config {
            recovery,
            receive_window: Some(3),
            limited_transmit: true,
            max_burst: Some(2),
            ..bare
        };
        tcp("a small window", small, &Algorithm::RENO);
        let kept = tcp::Config {
            recovery,
            persistent_connections: Some(IdleRestart::Rfc5681),
            ..linux_6_18::TCP_DCTCP
        };
        tcp("CUBIC with DCTCP", kept, &rfc_9438::CUBIC);
        tcp("Linux's CUBIC with DCTCP", kept, &linux_6_18::CUBIC);
    }
    let probes = tcp::Config {
        max_rto: Duration::from_ms(1),
        probe_mode_after: Some(2),
        ..pfabric_2013::PFABRIC
    };
    tcp("pFabric", probes, &Algorithm::RENO);
    tcp("Vegas", low_2000::TCP, &low_2000::VEGAS);
    for case in (0..12).map(Case::draw) {
        let config = tcp::Config {
            min_rto: Duration::from_ms(1),
            ..tcp::Config::new(Duration::from_ms(1))
        };
        let config = mptcp::Config::new(config, 3);
        let case = Case { spines: 3, ..case };
        case.check("MPTCP", case.copies(), &[case.queue()], |number| {
            case.clocked(number, Mptcp::new(config, Algorithm::RENO))
        });
    }
    tcp("BBR", bbr_2016::TCP, &bbr_2016::bbr(1));
    tcp("BBRv3", bbr_2016::TCP, &draft_ietf_ccwg_bbr_07::bbr3(1));
}

fn roce<C, S>(name: &str, program: impl Fn(Case) -> S, control: impl Fn(Rate, Duration) -> C)
where
    C: roce::CongestionControl<Telemetry: Send> + Send,
    S: Program<roce::Header<C::Telemetry>, Message = Infallible>,
    S: Program<roce::Header<C::Telemetry>, Input = Infallible, Record = Infallible>,
{
    for case in (0..12).map(Case::draw) {
        let line = Rate::of(case.link.speed);
        for ack_every in [1, 4_000] {
            let config = roce::Config {
                rto: Some(case.base_rtt * 4 + Duration::from_us(20)),
                nack_interval: case.base_rtt,
                cnp_with_nack: false,
                ack_every,
                ..ns3::roce(48, 60, true)
            };
            let queues = [Queue::new(1 << 30), case.queue()];
            let control = control(line, case.base_rtt);
            case.check(name, program(case), &queues, |number| {
                case.clocked(number, Roce::new(config, control.clone()))
            });
        }
    }
}

#[test]
fn rocev2_ends_every_flow() {
    roce("fixed rate", Case::copies, |line, _| roce::FixedRate(line));
    roce("DCQCN", Case::copies, |line, _| {
        dcqcn::Dcqcn::new(hpcc_2019::dcqcn(line))
    });
    roce("TIMELY", Case::copies, |line, _| {
        timely::Timely::new(hpcc_2019::timely(line))
    });
    roce("DCTCP", Case::copies, |line, rtt| {
        dctcp::Dctcp::new(hpcc_2019::dctcp(line, rtt))
    });
    roce("HPCC", Case::copies, |line, rtt| {
        hpcc::Hpcc::new(hpcc_2019::hpcc(line, rtt))
    });
    let switch = |_| program::bolt::Bolt::new(bolt_2023::switch(1_048));
    roce("Bolt", switch, |line_rate, base_rtt| {
        let config = roce::bolt::Config {
            line_rate,
            ..bolt_2023::bolt(bolt_2023::SPEED, base_rtt, 1_048)
        };
        roce::bolt::Bolt::new(config)
    });
    roce("PowerTCP", Case::copies, |line, base_rtt| {
        let config = powertcp::Config {
            base_rtt,
            ..ns3::powertcp(line)
        };
        powertcp::PowerTcp::new(config)
    });
}

/// 3 queues for the flows, which often share one
#[test]
fn bfc_ends_every_flow() {
    for case in (0..24).map(Case::draw) {
        let config = roce::Config {
            rto: Some(case.base_rtt * 4 + Duration::from_us(20)),
            nack_interval: case.base_rtt,
            cnp_with_nack: false,
            class: 1,
            classes: 3,
            ..ns3::roce(48, 60, true)
        };
        let switch = program::bfc::Config {
            pause_threshold: case.base_rtt,
            pause_single: case.seed % 3 == 0,
            ..bfc_2022::BFC
        };
        let mut queues = [case.queue(); 4];
        queues[0].size = 1 << 30;
        let line = Rate::of(case.link.speed);
        case.check("BFC", program::bfc::Bfc::new(switch), &queues, |number| {
            case.clocked(number, Roce::new(config, roce::FixedRate(line)))
        });
    }
}

/// RoCEv2 and TCP at every host, whose packets share the buffer of a switch
#[test]
fn both_end_every_flow_in_one_buffer() {
    use margay::model::presets::reverie_2024::{reverie, sonic};
    use margay::model::{Both as Transports, RoundRobin};
    for case in (0..16).map(Case::draw) {
        let ps = case.link.speed.bytes(case.link.delay);
        let headroom = 2 * ps + 5_000;
        for sharing in [reverie::<()>().sharing, sonic::<()>().sharing] {
            let switch = program::mmu::Config {
                size: 4 * headroom + 100_000,
                lossless: Classes::of(&[2]),
                lossy: Classes::of(&[1]),
                headroom,
                sharing,
                ..reverie()
            };
            let turns = Queue {
                round_robin: Some(RoundRobin::Packet),
                ..Queue::new(u64::MAX)
            };
            let config = roce::Config {
                rto: Some(Duration::from_ms(1)),
                nack_interval: Duration::from_us(100),
                class: 2,
                ack_class: 0,
                ..ns3::roce(48, 60, true)
            };
            let line = Rate::of(case.link.speed);
            let program = Managed::new((), program::mmu::Mmu::new(switch));
            case.check("both", program, &[turns, turns, turns], |number| {
                let roce = Roce::new(config, roce::FixedRate(line));
                let tcp = tcp::Config {
                    class: 1,
                    ..tcp::Config::new(Duration::from_ms(1))
                };
                let tcp = Tcp::new(tcp, Algorithm::RENO);
                let both = Transports::new(roce, tcp, |flow| flow.id.is_multiple_of(3));
                case.clocked(number, both)
            });
        }
    }
}

/// a leaf holds packets that a lost TAIL never lets go
#[test]
fn conweave_ends_every_flow() {
    for case in (0..24).map(Case::draw) {
        let case = Case { spines: 3, ..case };
        for irn in [None, Some(conweave::IRN.irn.unwrap())] {
            let config = roce::Config {
                rto: Some(case.base_rtt * 8 + Duration::from_us(50)),
                nack_interval: case.base_rtt * 2,
                irn,
                ..conweave::ROCE
            };
            let switch = program::conweave::Config {
                paths: 3,
                reply: case.base_rtt * 2,
                inactive: case.base_rtt * 8,
                ..conweave::CONWEAVE
            };
            let queues = [Queue::new(1 << 30), case.queue()];
            let line = Rate::of(case.link.speed);
            let program = case.clocked(HOSTS, program::conweave::ConWeave::new(switch));
            case.check("ConWeave", program, &queues, |number| {
                let dcqcn = dcqcn::Dcqcn::new(hpcc_2019::dcqcn(line));
                case.clocked(number, Roce::new(config, dcqcn))
            });
        }
    }
}

fn uet(name: &str, has_window: bool, change: impl Fn(uet::Config, &Case) -> uet::Config) {
    let draw = |seed| Case {
        classes: 3 * (seed % 3 / 2) as u8,
        ..Case::draw(seed)
    };
    for case in (0..12).map(draw) {
        for trimming in [true, false] {
            let speed = case.link.speed;
            let config = change(htsim::uet(speed, 12_000), &case);
            let nscc = Nscc::new(htsim::nscc(speed, case.base_rtt, trimming));
            let control = has_window.then_some(nscc);
            let trims = Trimming {
                size: htsim::HEADER_SIZE,
                class: 0,
                newest: true,
                last_hop: true,
            };
            let data = Queue {
                trimming: trimming.then_some(trims),
                ..case.queue()
            };
            let queues = [Queue::new(20_000), data, data, data];
            let queues = &queues[..1 + usize::from(case.classes).max(1)];
            case.check(name, case.copies(), queues, |number| {
                let random = Random::new(case.seed, number, 2);
                let spray = Spray::new(htsim::SPRAYING, htsim::EVS, random);
                case.clocked(number, Uet::new(config, control.clone(), spray))
            });
        }
    }
}

#[test]
fn ultra_ethernet_ends_every_flow() {
    uet("NSCC", true, |config, _| config);
    uet("RCCC", false, |config, case| uet::Config {
        rccc: Some(htsim::rccc(case.link.speed, case.base_rtt)),
        ..config
    });
    uet("NSCC and RCCC", true, |config, case| uet::Config {
        rccc: Some(ue_1_1::rccc(case.link.speed, case.base_rtt, 4_150)),
        ..config
    });
    uet("NSCC, losses found early", true, |config, case| {
        uet::Config {
            early_loss: Some(uet::EarlyLoss {
                reordering_window: case.base_rtt,
                tail_loss_time: case.base_rtt * 2,
            }),
            ..config
        }
    });
}

#[test]
fn expresspass_ends_every_flow() {
    for case in (0..30).map(Case::draw) {
        let config = expresspass::Config {
            rto: case.base_rtt * 3,
            ..ns2_xpass::expresspass(case.link.speed)
        };
        let [credits, _] = ns2_xpass::queues(case.link.speed);
        let queues = [credits, case.queue()];
        case.check("ExpressPass", case.copies(), &queues, |number| {
            let random = Random::new(case.seed, number, 2);
            case.clocked(number, ExpressPass::new(config, random))
        });
    }
}

/// nothing is lost but what a queue for data has no room for: they send nothing else again
#[test]
fn phost_and_dcpim_end_every_flow() {
    // cases with an odd seed cut links
    for case in (0..48).step_by(2).map(Case::draw) {
        let mut case = case;
        case.link.loss = LossModel::None;
        let mut queues = [case.queue(); 7];
        queues[0].size = 1 << 30;
        let config = phost_2015::phost(case.link.speed);
        case.check("pHost", case.copies(), &queues, |number| {
            case.clocked(number, Phost::new(config))
        });
        let packet_time = case.link.speed.time(1_500);
        let bdp = (case.base_rtt.as_ps() / packet_time.as_ps()) as u32 + 2;
        let config = dcpim::Config {
            packet_time,
            round_time: case.base_rtt * 2,
            short_flow_packets: bdp,
            token_window: bdp * 2,
            window_timeout: packet_time * u64::from(bdp),
            resend_timeout: packet_time * u64::from(bdp),
            token_expiry: case.base_rtt,
            ..dcpim_2022::DCPIM
        };
        case.check("dcPIM", case.copies(), &queues, |number| {
            let random = Random::new(case.seed, number, 2);
            // a grant has half a round for its way, from one clock to another: all are as fast
            let error = Duration::from_ps(case.base_rtt.as_ps() / 8);
            let clock = Clock::within(error, &mut Random::new(case.seed, number, 3));
            Clocked::new(clock.drift(250_000_000), Dcpim::new(config, random))
        });
    }
}

/// nothing is lost but what a queue for data has no room for. of a message of which nothing arrives
/// a receiver does not know
#[test]
fn homa_and_sird_end_every_flow() {
    // cases with an odd seed cut links
    for case in (0..48).step_by(2).map(Case::draw) {
        let mut case = case;
        case.link.loss = LossModel::None;
        let mut queues = [case.queue(); 8];
        queues[0].size = 1 << 30;
        let bdp = case.link.speed.bytes(case.base_rtt);
        let resend_timeout = Some(case.base_rtt * 3);
        let config = homa::Config {
            unscheduled_bytes: bdp,
            rtt_bytes: bdp,
            resend_timeout,
            ..homa_2018::homa(7)
        };
        case.check("Homa", case.copies(), &queues, |number| {
            case.clocked(number, Homa::new(config.clone()))
        });
        let config = sird::Config {
            line_rate: case.link.speed,
            bdp,
            max_credit: bdp * 3 / 2,
            unscheduled_threshold: bdp,
            sender_threshold: bdp / 2,
            min_sender_limit: bdp / 10,
            min_network_limit: bdp / 10,
            resend_timeout,
            ..sird_2025::SIRD
        };
        case.check("SIRD", case.copies(), &queues[..2], |number| {
            case.clocked(number, Sird::new(config))
        });
    }
}

/// nothing is lost: what a queue has no room for loses its payload and is asked for again
#[test]
fn ndp_ends_every_flow() {
    // cases with an odd seed cut links
    for case in (0..48).step_by(2).map(Case::draw) {
        let mut case = Case { spines: 3, ..case };
        case.link.loss = LossModel::None;
        let trims = Trimming {
            size: 64,
            class: 0,
            newest: true,
            last_hop: true,
        };
        let data = Queue {
            trimming: Some(trims),
            ..case.queue()
        };
        let config = ndp_2017::ndp(case.link.speed);
        let queues = [Queue::new(1 << 30), data];
        case.check("NDP", case.copies(), &queues, |number| {
            let random = Random::new(case.seed, number, 2);
            case.clocked(number, Ndp::new(config, random))
        });
    }
}
