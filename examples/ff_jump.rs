//! prototype, not for margay: skips the time in which the rates of all flows of a fabric keep their means, and
//! compares FCTs with a full run.
//!   ff_jump [flows per receiver=1] [least MB=200] [most MB=400] [history=10] [RTTs=10] [settle=10] [seed=1]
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
const HOSTS: u32 = 128;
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
        hosts_per_edge: 4,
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
    let (clock, mut offset, mut jumps) = (Instant::now(), 0u64, 0);
    let window = (base_rtt * rtts).as_ps();
    let mut got = vec![0.0; flows.len()];
    // packets received by each flow, cut by cut since the last change
    let mut rows: Vec<Vec<u64>> = Vec::new();
    let (mut at, mut skip_until) = (0u64, settle);
    while run.next_event().is_some() {
        at += window;
        let mut trace = Vec::new();
        run.run(Time::from_ps(at), &mut trace)?;
        let before = got.iter().filter(|fct| **fct > 0.0).count();
        fct(&trace, &mut got, offset);
        if got.iter().filter(|fct| **fct > 0.0).count() != before {
            rows.clear();
            skip_until = at / window + settle;
            continue;
        }
        if at / window < skip_until {
            continue;
        }
        rows.push({
            let of = |(from, to, _): &(u32, u32, u64)| {
                let host = run.node(nodes.hosts[*to as usize]).host().unwrap();
                host.transport().rcvd_bytes(tree.hosts[*from as usize])
            };
            flows.iter().map(of).collect()
        });
        if rows.len() as u64 <= history {
            continue;
        }
        let first = &rows[rows.len() - 1 - history as usize];
        let last = &rows[rows.len() - 1];
        // packets a window
        let rate: Vec<f64> = (first.iter().zip(last))
            .map(|(a, b)| (b - a) as f64 / PACKET as f64 / history as f64)
            .collect();
        let mut windows = f64::MAX;
        let mut open = Vec::new();
        for (id, (from, to, _)) in flows.iter().enumerate() {
            if got[id] > 0.0 {
                continue;
            }
            let host = run.node(nodes.hosts[*from as usize]).host().unwrap();
            let Some((unsent, _)) = host
                .transport()
                .to_send(tree.hosts[*to as usize], id as u32)
            else {
                continue;
            };
            let tail = 2 * bdp / PACKET;
            open.push((id, unsent));
            windows = windows.min((f64::from(unsent) - tail as f64) / rate[id]);
        }
        if open.is_empty() || windows < 5.0 {
            continue;
        }
        let windows = windows.floor();
        for (id, _) in &open {
            let (from, to, _) = flows[*id];
            let packets = (rate[*id] * windows).round() as u32;
            let host = run.node_mut(nodes.hosts[from as usize]).host_mut().unwrap();
            host.transport_mut()
                .skip(tree.hosts[to as usize], *id as u32, packets);
        }
        offset += windows as u64 * window;
        jumps += 1;
        rows.clear();
        skip_until = at / window + settle;
    }
    let jump_time = clock.elapsed().as_secs_f64();
    let errors: Vec<f64> = exact.iter().zip(&got).map(|(a, b)| b / a - 1.0).collect();
    let mean = |x: &[f64]| x.iter().sum::<f64>() / x.len() as f64;
    let most_off = errors.iter().fold(0.0f64, |most, e| most.max(e.abs()));
    println!(
        "{per_receiver} per receiver, {least} to {most} MB, history {history} x {rtts} RTT: full {:.2} s, {} events, mean FCT {:.3} ms, last {:.3}. {jumps} jumps: {:.2} s, {} events, mean FCT {:.3} ms, last {:.3}. speedup {:.1}x in time, {:.1}x in events. error of mean {:+.2}%, mean |error| {:.2}%, most {:.2}%, last {:+.2}%",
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
