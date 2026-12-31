//! cost of the kernel alone: tokens passed around a random graph.
//! every node forwards each token on a random edge, so the count
//! of pending events stays what it was at the start

// the one place that may read the wall clock
#![allow(clippy::disallowed_methods)]

use margay::kernel::{
    Delivery, Duration, EffectsOf, Handler, HandlerNode, Inputs, NodeId, OutEdge, Parallel,
    Sequential, Time,
};
use std::convert::Infallible;
use std::time::Instant;

struct Relay {
    random: u64,
    /// delay of each outgoing edge
    out: Vec<Duration>,
}

/// the size of a packet's description, not its bytes
#[derive(Clone, Copy, Hash)]
struct Token([u64; 4]);

fn random(state: &mut u64, below: u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut x = *state;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (x ^ (x >> 31)) % below
}

impl Handler for Relay {
    type Message = Token;
    type Body = Infallible;
    type Timer = Infallible;
    type Input = Token;
    type Record = ();

    fn message(&mut self, delivery: &Delivery<Token>, out: &mut EffectsOf<Relay>) {
        self.input(delivery.time, delivery.message, out)
    }

    fn timer(&mut self, _: Time, timer: Infallible, _: &mut EffectsOf<Relay>) {
        match timer {}
    }

    fn input(&mut self, _: Time, token: Token, out: &mut EffectsOf<Relay>) {
        let edge = random(&mut self.random, self.out.len() as u64) as usize;
        out.send(OutEdge(edge as u32), self.out[edge], token, None);
    }
}

const DEGREE: u32 = 8;

/// delays from 5 ns to 500 ns: 1 m to 100 m of cable
fn relays(nodes: u32, tokens_each: u64) -> Inputs<HandlerNode<Relay>> {
    let mut dice = 1;
    let mut inputs = Inputs::new();
    let delays: Vec<Vec<Duration>> = (0..nodes)
        .map(|_| {
            (0..DEGREE)
                .map(|_| Duration::from_ps(5_000 + random(&mut dice, 495_000)))
                .collect()
        })
        .collect();
    for out in &delays {
        let random = random(&mut dice, u64::MAX);
        let relay = Relay {
            random,
            out: out.clone(),
        };
        inputs.node(HandlerNode::new(relay)).unwrap();
    }
    for (from, out) in (0..).zip(&delays) {
        for delay in out {
            let to = random(&mut dice, nodes.into()) as u32;
            inputs.edge(NodeId(from), NodeId(to), *delay).unwrap();
        }
        for token in 0..tokens_each {
            let start = Time::from_ps(random(&mut dice, 500_000));
            inputs
                .event(start, NodeId(from), Token([token; 4]))
                .unwrap();
        }
    }
    inputs
}

/// a token is passed on every 252.5 ns on average
const PASSES_PER_US: u64 = 4;

/// partitions, events and nanoseconds of one run. `threads` of none: the sequential executor
fn once(nodes: u32, tokens_each: u64, threads: Option<usize>) -> (u64, f64) {
    let inputs = relays(nodes, tokens_each);
    let pending = u64::from(nodes) * tokens_each;
    // about twenty million events, or twenty for each pending one
    let events = (20 * pending).max(20_000_000);
    let warm = Time::ZERO + Duration::from_us(1);
    let end = warm + Duration::from_us(events / (PASSES_PER_US * pending));
    match threads {
        None => {
            let mut run = Sequential::new(inputs);
            run.run(warm, &mut ()).unwrap();
            let (start, before) = (Instant::now(), run.events());
            run.run(end, &mut ()).unwrap();
            (run.events() - before, start.elapsed().as_nanos() as f64)
        }
        Some(threads) => {
            let mut run = Parallel::new(inputs, threads);
            run.run(warm, &mut ()).unwrap();
            let (start, before) = (Instant::now(), run.events());
            run.run(end, &mut ()).unwrap();
            (run.events() - before, start.elapsed().as_nanos() as f64)
        }
    }
}

/// the fastest of three runs: the machine is shared
fn measure(nodes: u32, tokens_each: u64, threads: Option<usize>) {
    let runs = [(); 3].map(|()| once(nodes, tokens_each, threads));
    let (events, took) = runs
        .into_iter()
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .expect("three runs");
    let (pending, ns) = (u64::from(nodes) * tokens_each, took / events as f64);
    let threads = threads.map_or("-".to_string(), |threads| threads.to_string());
    println!("{nodes:>9} {pending:>10} {threads:>7} {events:>11} {ns:>9.1}");
}

fn main() {
    println!(
        "{:>9} {:>10} {:>7} {:>11} {:>9}",
        "nodes", "pending", "threads", "events", "ns/event"
    );
    for (nodes, tokens_each) in [(1_000, 100), (100_000, 10)] {
        // `Sequential` has no threads
        for threads in [None, Some(1), Some(2)] {
            measure(nodes, tokens_each, threads);
        }
    }
}
