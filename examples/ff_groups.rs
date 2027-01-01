//! prototype, not for margay: takes the flows to one receiver out of a run while their rates keep their
//! means, and compares FCTs with a full run.
//!   ff_groups [flows per receiver=1] [least MB=200] [most MB=400] [history=10] [RTTs=10] [settle=10] [seed=1]
//! every window of `RTTs` base RTTs it reads what each flow has delivered. after `settle` windows and `history`
//! more, the mean rates of the flows to a receiver stand for what comes. their senders stop, each flow has so many
//! packets less to send as it would have delivered until the first of them is about to end, and then they go on
//! with the windows they had. MOST in the environment: windows that a group is out at most. EDGE: hosts under an
//! edge switch with 4 uplinks. 8: the core is the bottleneck, and groups depend on each other
mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::paths::Spray;
use margay::model::presets::ue_1_1;
use margay::model::presets::uet_htsim_65ea315::{self, DELAY, EVS, HEADER, MSS, SPRAYING};
use margay::model::{
    Application, FatTree, Flow, Host, Link, Marking, Network, Queue, Random, ReceivedFlow, Record,
    Speed, Trimming, Uet,
};
use options::numbers;
use std::convert::Infallible;
use std::error::Error;
use std::time::Instant;

const SPEED: Speed = Speed::gbps(800);
const PACKET: u64 = (MSS + HEADER) as u64;

#[derive(Clone, Copy)]
struct Receive;
impl Application for Receive {
    type Timer = Infallible;
    type Input = Flow;
    type Record = u32;
    fn input<H: Host<Receive>>(&mut self, flow: Flow, host: &mut H) {
        host.start(flow);
    }
    fn timer<H: Host<Receive>>(&mut self, timer: Infallible, _: &mut H) {
        match timer {}
    }
    fn received<H: Host<Receive>>(&mut self, ReceivedFlow { id, .. }: ReceivedFlow, host: &mut H) {
        host.record(|| id);
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [per_receiver, least, most, history, rtts, settle, seed] =
        numbers(&words, [1, 200, 400, 10, 10, 10, 1])?;
    let per_receiver = per_receiver as u32;
    let per_edge: u32 = std::env::var("EDGE").map_or(4, |edge| edge.parse().unwrap());
    #[allow(non_snake_case)]
    let HOSTS = 32 * per_edge;
    let link = Link::new(SPEED, DELAY);
    let base_rtt = (DELAY * 2 + SPEED.time(PACKET) + SPEED.time(HEADER.into())) * 6;
    let bdp = ue_1_1::bdp(SPEED, base_rtt).next_multiple_of(PACKET);
    let trimming = Trimming {
        bytes: HEADER,
        class: 0,
        newest: true,
        last_hop: true,
    };
    let data = Queue {
        marking: Some(Marking {
            kmin: bdp / 5,
            kmax: bdp * 4 / 5,
            ..ue_1_1::marking(bdp)
        }),
        trimming: Some(trimming),
        ..Queue::new(bdp)
    };
    let queues = [Queue::new(2 * bdp), data];
    let config = uet_htsim_65ea315::uet(SPEED, base_rtt, bdp, true);
    let mut network = Network::new(seed);
    let tree = FatTree {
        k: 8,
        hosts_per_edge: per_edge,
        latency: Duration::ZERO,
        host_link: link,
        fabric_link: link,
        switch_queues: &queues,
        host_queues: &[Queue::new(u64::MAX); 2],
    };
    let tree = tree.build(&mut network, |host| {
        let spray = Spray::new(SPRAYING, EVS, Random::new(seed, host, 0));
        (Uet::new(config, spray), Receive)
    })?;
    let senders = if per_receiver == 1 { HOSTS } else { HOSTS / 2 };
    let mut random = Random::new(seed, u32::MAX, 7);
    let flows: Vec<(u32, u32, u64)> = (0..senders)
        .map(|from| {
            let size = (least + random.below((most - least).max(1))) * 1_000_000;
            (
                from,
                (HOSTS / 2 + from / per_receiver) % HOSTS,
                size.next_multiple_of(MSS.into()),
            )
        })
        .collect();
    for (id, (from, to, size)) in (0..).zip(&flows) {
        network.start(
            Time::ZERO,
            tree.hosts[*from as usize],
            Flow::new(tree.hosts[*to as usize], id, *size),
        )?;
    }
    let (inputs, nodes) = network.build()?;
    let start = Parallel::new(inputs, 1);

    let mut full = start.clone();
    let (clock, mut trace) = (Instant::now(), Vec::new());
    full.run(Time::MAX, &mut trace)?;
    let full_time = clock.elapsed().as_secs_f64();
    let fct = |trace: &[(Time, _, Record<_, _, _>)], out: &mut Vec<f64>, offset: u64| {
        for (time, _, record) in trace {
            if let Record::App(id) = record {
                out[*id as usize] = (time.as_ps() + offset) as f64 / 1e9;
            }
        }
    };
    let mut exact = vec![0.0; flows.len()];
    fct(&trace, &mut exact, 0);

    let mut run = start;
    let (clock, mut jumps, mut skipped) = (Instant::now(), 0, 0.0);
    let window = (base_rtt * rtts).as_ps();
    let mut got = vec![0.0; flows.len()];
    /// the flows to one receiver
    #[derive(Clone, Default)]
    struct Group {
        flows: Vec<usize>,
        /// received by each, cut by cut
        rows: Vec<Vec<u64>>,
        /// no history before this window
        from: u64,
        /// it is skipped until this window
        until: Option<u64>,
    }
    let mut groups = vec![Group::default(); HOSTS as usize];
    for (id, (_, to, _)) in flows.iter().enumerate() {
        groups[*to as usize].flows.push(id);
        groups[*to as usize].from = settle;
    }
    let mut at = 0u64;
    let mut dummy = flows.len() as u32;
    while got.iter().any(|fct| *fct == 0.0) {
        at += 1;
        let now = Time::from_ps(at * window);
        let mut trace = Vec::new();
        run.run(now, &mut trace)?;
        for (time, _, record) in &trace {
            if let Record::App(id) = record
                && (*id as usize) < got.len()
            {
                got[*id as usize] = time.as_ps() as f64 / 1e9;
                let group = &mut groups[flows[*id as usize].1 as usize];
                group.rows.clear();
                group.from = at + settle;
            }
        }
        for group in &mut groups {
            if group.until.is_some_and(|until| until > at) {
                continue;
            }
            group.flows.retain(|id| got[*id] == 0.0);
            if group.until.take().is_some() {
                for id in &group.flows {
                    let (from, to, _) = flows[*id];
                    let (host, dst) = (nodes.hosts[from as usize], tree.hosts[to as usize]);
                    run.node_mut(host)
                        .host_mut()
                        .unwrap()
                        .transport_mut()
                        .go_on(dst, now);
                    run.event(
                        now + Duration::from_ps(1),
                        host,
                        margay::model::Input::App(Flow::new(dst, dummy, 1)),
                    )?;
                    dummy += 1;
                }
                group.rows.clear();
                group.from = at + settle;
                continue;
            }
            if at < group.from || group.flows.is_empty() {
                continue;
            }
            group.rows.push({
                let of = |id: &usize| {
                    let (from, to, _) = flows[*id];
                    let host = run.node(nodes.hosts[to as usize]).host().unwrap();
                    host.transport().rcvd_bytes(tree.hosts[from as usize])
                };
                group.flows.iter().map(of).collect()
            });
            if group.rows.len() as u64 <= history {
                continue;
            }
            let last = group.rows.len() - 1;
            let (first, last) = (&group.rows[last - history as usize], &group.rows[last]);
            let rate: Vec<f64> = (first.iter().zip(last))
                .map(|(a, b)| (b - a) as f64 / PACKET as f64 / history as f64)
                .collect();
            let mut windows = f64::MAX;
            for (id, rate) in group.flows.iter().zip(&rate) {
                let (from, to, _) = flows[*id];
                let host = run.node(nodes.hosts[from as usize]).host().unwrap();
                let unsent = host
                    .transport()
                    .to_send(tree.hosts[to as usize], *id as u32)
                    .map_or(0, |flow| flow.0);
                windows =
                    windows.min((f64::from(unsent) - 2.0 * bdp as f64 / PACKET as f64) / rate);
            }
            if windows < 5.0 {
                continue;
            }
            let windows = windows
                .floor()
                .min(std::env::var("MOST").map_or(f64::MAX, |most| most.parse().unwrap()));
            for (id, rate) in group.flows.iter().zip(&rate) {
                let (from, to, _) = flows[*id];
                let host = run.node_mut(nodes.hosts[from as usize]).host_mut().unwrap();
                host.transport_mut().skip(
                    tree.hosts[to as usize],
                    *id as u32,
                    (rate * windows).round() as u32,
                );
                host.transport_mut().stop(tree.hosts[to as usize], now);
            }
            group.until = Some(at + windows as u64);
            jumps += 1;
            skipped += windows;
        }
    }
    let jump_time = clock.elapsed().as_secs_f64();
    let errors: Vec<f64> = exact.iter().zip(&got).map(|(a, b)| b / a - 1.0).collect();
    let mean = |x: &[f64]| x.iter().sum::<f64>() / x.len() as f64;
    let most_off = errors.iter().fold(0.0f64, |most, e| most.max(e.abs()));
    println!(
        "{per_receiver} per receiver, {least} to {most} MB, history {history} x {rtts} RTT: full {:.2} s, {} events, mean FCT {:.3} ms, last {:.3}. {jumps} jumps over {skipped:.0} windows in all: {:.2} s, {} events, mean FCT {:.3} ms, last {:.3}. speedup {:.1}x in time, {:.1}x in events. error of mean {:+.2}%, mean |error| {:.2}%, most {:.2}%, last {:+.2}%",
        full_time,
        full.events(),
        mean(&exact),
        exact.iter().cloned().fold(0.0, f64::max),
        jump_time,
        run.events(),
        mean(&got),
        got.iter().cloned().fold(0.0, f64::max),
        full_time / jump_time,
        full.events() as f64 / run.events() as f64,
        100.0 * (mean(&got) / mean(&exact) - 1.0),
        100.0 * errors.iter().map(|e| e.abs()).sum::<f64>() / errors.len() as f64,
        100.0 * most_off,
        100.0
            * (got.iter().cloned().fold(0.0, f64::max) / exact.iter().cloned().fold(0.0, f64::max)
                - 1.0)
    );
    Ok(())
}
