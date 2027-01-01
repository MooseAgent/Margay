//! Bolt (Arslan et al., NSDI 2023):
//!   cargo run --release --features mimalloc --example bolt_2023 -- incast [cc=bolt]
//!   cargo run --release --features mimalloc --example bolt_2023 -- completions [runs=100]
//!   cargo run --release --features mimalloc --example bolt_2023 -- join [cc=bolt] [runs=100]
//!   cargo run --release --features mimalloc --example bolt_2023 -- leave [cc=bolt] [runs=100]
//!   cargo run --release --features mimalloc --example bolt_2023 -- reroute [cc=bolt] [runs=100]
//!
//! links have 100 Gb/s. cc is bolt, hpcc or swift, and packet=1500 the bytes of a packet.
//! incast: 100 flows of 500 kB from each of 50 hosts to one. prints the 99th percentiles of
//! the queueing delay at the receiver's port, sampled every 100 ns, and of the FCT slowdown.
//! completions: 5 hosts send 500 kB each to another, up to an RTT more than 15 us apart.
//! prints how busy the receiver's link is from the first flow that ends to the last, with
//! proactive ramp-up and supply matching on and off, on average over runs.
//! join, leave, reroute: 2 flows share the link between 2 switches. the second joins at
//! 100 us, ends near 200 us, or is on another path from 200 us on. each run moves it by up to
//! an RTT. pru=0 and sm=0 turn a part of Bolt off, and links of hosts take host_ns=1000

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::bolt_2023::{
    ACK_SIZE, DUMBBELL_RTT, HEADER_SIZE, PACKET_SIZE, SPEED, STAR_RTT, bolt, switch,
};
use margay::model::presets::{csg_htsim_841d9e7, hpcc_2019};
use margay::model::program::{self, Program, telemetry::Telemetry};
use margay::model::roce::{self, Config, CongestionControl, hpcc, swift};
use margay::model::{Device, Flow, HostId, Link, Network, Queue, Random, Rate, Record, Roce};
use options::Options;
use std::convert::Infallible;
use std::error::Error;

type Fail = Box<dyn Error>;

/// between two looks at the bottleneck
const STEP: Duration = Duration::from_ns(100);

fn us(span: Duration) -> f64 {
    span.as_ps() as f64 / 1e6
}

/// hosts that send to one, or two that send to one each behind a second switch
struct Scenario {
    packet: u32,
    base_rtt: Duration,
    senders: u32,
    /// of the links of hosts, in a dumbbell
    host_delay: Option<Duration>,
    /// sender, start and size
    flows: Vec<(u32, Time, u64)>,
    /// the cable of this sender is cut
    cut: Option<(u32, Time)>,
    until: Time,
}

struct Seen {
    /// the bottleneck every `STEP`: bytes sent, and bytes queued
    port: Vec<(u64, u64)>,
    /// when the last ACK of a flow came, and its FCT
    done: Vec<(Time, Duration)>,
    /// from the last bit of a packet at the bottleneck to its ACK at the sender
    answer: Duration,
}

impl Scenario {
    /// the delay of each link on the way. a full packet and its ACK take the base RTT
    fn delays(&self) -> Vec<Duration> {
        let there = |links: u64| {
            let bytes = links * u64::from(self.packet + ACK_SIZE);
            (self.base_rtt.as_ps() - SPEED.time(bytes).as_ps()) / 2
        };
        match self.host_delay {
            None => vec![Duration::from_ps(there(2) / 2); 2],
            Some(host) => {
                let middle = Duration::from_ps(there(3) - 2 * host.as_ps());
                vec![host, middle, host]
            }
        }
    }

    /// `bytes` over these links, with nothing queued
    fn time(bytes: u32, over: &[Duration]) -> Duration {
        let over = over.iter().map(|delay| *delay + SPEED.time(bytes.into()));
        over.fold(Duration::ZERO, |sum, link| sum + link)
    }

    fn run<C, S>(&self, control: C, program: S, reschedule: bool) -> Result<Seen, Fail>
    where
        C: CongestionControl<Telemetry: Send> + Send,
        S: Program<roce::Header<C::Telemetry>, Shim = ()>,
        S: Program<roce::Header<C::Telemetry>, Message = Infallible, Timer = Infallible>,
        S: Program<roce::Header<C::Telemetry>, Input = Infallible, Record = Infallible>,
    {
        let config = Config {
            mss: self.packet - HEADER_SIZE,
            header_size: HEADER_SIZE,
            ack_size: ACK_SIZE,
            class: 1,
            classes: 1,
            ack_class: 0,
            ack_every: 1,
            nack_interval: self.base_rtt,
            cnp_with_nack: false,
            // queues have no end, so nothing is lost
            rto: None,
            irn: None,
            reschedule,
        };
        let queues = [Queue::new(u64::MAX); 2];
        let mut network: Network<Roce<C>, (), S> = Network::with_program(1, program);
        let delays = self.delays();
        let near = network.switch(Duration::ZERO);
        let far = match delays[..] {
            [_, middle, _] => {
                let far = network.switch(Duration::ZERO);
                network.link(near, far, Link::new(SPEED, middle), &queues)?;
                far
            }
            _ => near,
        };
        let receivers = if far == near { 1 } else { self.senders };
        for number in 0..receivers + self.senders {
            let at = if number < receivers { far } else { near };
            let link = Link::new(SPEED, delays[0]);
            let transport = Roce::new(config, control.clone());
            network.host(at, link, (&queues, &queues), transport, ())?;
        }
        for (id, (sender, start, size)) in (0..).zip(self.flows.iter().copied()) {
            let dst = HostId(sender % receivers);
            network.start(start, HostId(receivers + sender), Flow::new(dst, id, size))?;
        }
        if let Some((sender, at)) = self.cut {
            network.link_down(at, (HostId(receivers + sender), 0), Time::MAX)?;
        }
        let (inputs, nodes) = network.build()?;
        let mut run = Parallel::new(inputs, 1);
        let (mut trace, mut port, mut now) = (Vec::new(), vec![(0, 0)], Time::ZERO);
        while now < self.until && run.next_event().is_some() {
            now = now + STEP;
            run.run(now, &mut trace)?;
            // the first port of the first switch is the bottleneck
            let node: &Device<Roce<C>, (), S> = run.node(nodes.switches[0]);
            port.push((node.port(0).counters().bytes, node.port(0).queue_length()));
        }
        let done = trace.iter().filter_map(|(at, _, record)| match record {
            Record::Transport(roce::Record::Completion { fct, .. }) => Some((*at, *fct)),
            _ => None,
        });
        Ok(Seen {
            port,
            done: done.collect(),
            answer: delays[1]
                + Scenario::time(self.packet, &delays[2..])
                + Scenario::time(ACK_SIZE, &delays),
        })
    }

    fn bolt(&self, proactive_ramp_up: bool, supply_matching: bool) -> Result<Seen, Fail> {
        let control = roce::bolt::Bolt::new(bolt(SPEED, self.base_rtt, self.packet));
        let program = program::bolt::Bolt::new(program::bolt::Config {
            proactive_ramp_up,
            supply_matching,
            ..switch(self.packet)
        });
        self.run(control, program, false)
    }

    fn with(&self, options: &Options) -> Result<Seen, Fail> {
        let line_rate = Rate::of(SPEED);
        match options.word("cc") {
            None | Some("bolt") => {
                self.bolt(options.number("pru", 1)? > 0, options.number("sm", 1)? > 0)
            }
            Some("hpcc") => {
                let control = hpcc::Hpcc::new(hpcc_2019::hpcc(line_rate, self.base_rtt));
                self.run(control, Telemetry, true)
            }
            // of the paper's testbed
            Some("swift") => {
                let control = swift::Swift::new(swift::Config {
                    mtu: self.packet,
                    mss: self.packet - HEADER_SIZE,
                    initial_window: line_rate.bytes(self.base_rtt) as f64 / f64::from(self.packet),
                    base_target: Duration::from_us(50),
                    hop_target: Duration::ZERO,
                    flow_scaling: Some(swift::FlowScaling {
                        range: Duration::from_us(200),
                        min_cwnd: 0.1,
                        max_cwnd: 100.0,
                    }),
                    ..csg_htsim_841d9e7::swift(line_rate)
                });
                self.run(control, Telemetry, false)
            }
            Some(other) => Err(format!("no cc={other}").into()),
        }
    }
}

/// `percent` of the values are no higher
fn percentile(of: &mut [f64], percent: usize) -> f64 {
    of.sort_by(f64::total_cmp);
    of[(of.len() - 1) * percent / 100]
}

fn incast(options: &Options) -> Result<(), Fail> {
    let (senders, size) = (50, 500_000);
    let scenario = Scenario {
        packet: options.number("packet", PACKET_SIZE.into())? as u32,
        base_rtt: STAR_RTT,
        senders,
        host_delay: None,
        flows: (0..100 * senders)
            .map(|flow| (flow % senders, Time::ZERO, size))
            .collect(),
        cut: None,
        until: Time::MAX,
    };
    let seen = scenario.with(options)?;
    let packets = size.div_ceil(u64::from(scenario.packet - HEADER_SIZE));
    let alone = Scenario::time(scenario.packet, &scenario.delays())
        + SPEED.time(size + packets * u64::from(HEADER_SIZE));
    let slowdown = |(_, fct): &(Time, Duration)| us(*fct) / us(alone);
    let mut slowdowns: Vec<f64> = seen.done.iter().map(slowdown).collect();
    let delay = |(_, queue): &(u64, u64)| us(SPEED.time(*queue)) / 1e3;
    let mut delays: Vec<f64> = seen.port.iter().map(delay).collect();
    println!(
        "{} flows: 99th percentile of the queueing delay {:.2} ms, of the slowdown {:.0}",
        seen.done.len(),
        percentile(&mut delays, 99),
        percentile(&mut slowdowns, 99)
    );
    Ok(())
}

fn completions(options: &Options) -> Result<(), Fail> {
    let runs = options.number("runs", 100)?;
    for (ramp_up, supply) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut busy = Vec::new();
        for seed in 0..runs {
            let mut random = Random::new(seed, 0, 0);
            let mut start = |flow: u32| {
                let late = Duration::from_ps(random.below(STAR_RTT.as_ps()));
                (
                    flow,
                    Time::ZERO + Duration::from_us(15) * flow.into() + late,
                    500_000,
                )
            };
            let scenario = Scenario {
                packet: options.number("packet", PACKET_SIZE.into())? as u32,
                base_rtt: STAR_RTT,
                senders: 5,
                host_delay: None,
                flows: (0..5).map(&mut start).collect(),
                cut: None,
                until: Time::MAX,
            };
            let seen = scenario.bolt(ramp_up, supply)?;
            // when the last packet of a flow left the switch
            let step = |at: Time| ((at - Time::ZERO - seen.answer).as_ps() / STEP.as_ps()) as usize;
            let (first, last) = (step(seen.done[0].0), step(seen.done[4].0));
            let bytes = seen.port[last].0 - seen.port[first].0;
            busy.push(100.0 * us(SPEED.time(bytes)) / us(STEP * (last - first) as u64));
        }
        let mean = busy.iter().sum::<f64>() / runs as f64;
        println!(
            "proactive ramp-up {ramp_up:5}, supply matching {supply:5}: {mean:.1}% ({:.1}% to {:.1}%)",
            percentile(&mut busy, 0),
            percentile(&mut busy, 100)
        );
    }
    Ok(())
}

/// what the second flow does to the link. `late`: how much later than the rest it acts
fn pair(event: &str, late: Duration, options: &Options) -> Result<(Seen, Time), Fail> {
    let after = |us| Time::ZERO + Duration::from_us(us) + late;
    let endless = 1 << 40;
    let host_delay = Duration::from_ns(options.number("host_ns", 1_000)?);
    let mut scenario = Scenario {
        packet: options.number("packet", PACKET_SIZE.into())? as u32,
        base_rtt: DUMBBELL_RTT,
        senders: 2,
        host_delay: Some(host_delay),
        flows: vec![(0, Time::ZERO, endless), (1, after(0), endless)],
        cut: None,
        until: after(700),
    };
    let mut at = after(200);
    match event {
        "join" => {
            at = after(100);
            scenario.flows[1].1 = at;
        }
        // half of the link for 200 us
        "leave" => scenario.flows[1].2 = 1_160_000,
        _ => scenario.cut = Some((1, at)),
    }
    let seen = scenario.with(options)?;
    if let Some((end, _)) = seen.done.first() {
        // the last packet of the flow leaves the first switch
        at = Time::ZERO + (*end - (Time::ZERO + seen.answer));
    }
    Ok((seen, at))
}

fn pairs(event: &str, options: &Options) -> Result<(), Fail> {
    let steps = |span: Duration| (span.as_ps() / STEP.as_ps()) as usize;
    let (rtt, horizon) = (steps(DUMBBELL_RTT), steps(Duration::from_us(400)));
    // the median, and the range of 80% of the runs
    let show = |of: &mut Vec<f64>| {
        let [low, median, high] = [10, 50, 90].map(|percent| percentile(of, percent));
        format!("{median:.1} ({low:.1} to {high:.1})")
    };
    let (mut full, mut idle, mut longest) = (vec![], vec![], vec![]);
    // since the event, and since the queue was longest
    let (mut drained, mut from_peak) = (vec![], vec![]);
    for seed in 0..options.number("runs", 100)? {
        let late = Random::new(seed, 0, 0).below(DUMBBELL_RTT.as_ps());
        let (seen, at) = pair(event, Duration::from_ps(late), options)?;
        let after = &seen.port[steps(at - Time::ZERO)..];
        let sent = |from: usize, steps: usize| SPEED.time(after[from + steps].0 - after[from].0);
        let is_full = |from: &usize| us(sent(*from, rtt)) >= 0.95 * us(DUMBBELL_RTT);
        let first = (0..after.len() - rtt).find(is_full);
        full.push(first.map_or(f64::INFINITY, |first| us(STEP * first as u64)));
        idle.push(us(STEP * horizon as u64) - us(sent(0, horizon)));
        let (peak, most) = (0..horizon).fold((0, 0), |(peak, most), step| {
            let queue = after[step].1;
            if queue > most {
                (step, queue)
            } else {
                (peak, most)
            }
        });
        longest.push(most as f64 / 1e3);
        // no packet waits
        let empty = after[peak..].iter().position(|(_, queue)| *queue == 0);
        let took =
            |from: usize| empty.map_or(f64::INFINITY, |empty| us(STEP * (from + empty) as u64));
        drained.push(took(peak));
        from_peak.push(took(0));
    }
    let idle = format!("{} us of the next 400 idle", show(&mut idle));
    match event {
        "join" => println!(
            "queue {} KB at most, gone {} us after the flow joins and {} us after that, {idle}",
            show(&mut longest),
            show(&mut drained),
            show(&mut from_peak)
        ),
        _ => println!("95% busy after {} us, {idle}", show(&mut full)),
    }
    Ok(())
}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match &words[..] {
        ["incast", rest @ ..] => incast(&Options::new(rest, "cc pru sm packet")?),
        ["completions", rest @ ..] => completions(&Options::new(rest, "runs packet")?),
        [event @ ("join" | "leave" | "reroute"), rest @ ..] => {
            let names = "cc pru sm packet runs host_ns";
            pairs(event, &Options::new(rest, names)?)
        }
        _ => Err("bolt_2023 incast, completions, join, leave or reroute".into()),
    }
}
