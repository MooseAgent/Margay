//! cost per event of the kernel alone: tokens passed around a random graph. every node forwards
//! each token on a random edge, so the number of pending events stays what it was at the start

// the one place that may read the wall clock
#![allow(clippy::disallowed_methods)]

mod fabric;

use fabric::{numbers, refuse, timed};
use margay::kernel::{
    Delivery, Duration, EffectsOf, Handler, HandlerNode, Inputs, NodeId, OutEdge, Parallel,
    Sequential, Time,
};
use std::convert::Infallible;

const USAGE: &str = "relay [NODES TOKENS_EACH [THREADS]]: without THREADS on `Sequential`";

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

fn main() {
    let numbers = numbers(USAGE, &[1_000, 100, 1]);
    let (nodes, tokens_each, threads) = match numbers[..] {
        [nodes, tokens_each] => (nodes as u32, tokens_each, None),
        [nodes, tokens_each, threads] => (nodes as u32, tokens_each, Some(threads)),
        _ => refuse(USAGE),
    };
    let inputs = relays(nodes, tokens_each);
    let pending = u64::from(nodes) * tokens_each;
    // about twenty million events, or twenty for each pending one
    let events = (20 * pending).max(20_000_000);
    let warm = Time::ZERO + Duration::from_us(1);
    let end = warm + Duration::from_us(events / (PASSES_PER_US * pending));
    let (took, events) = match threads {
        None => {
            let mut run = Sequential::new(inputs);
            run.run(warm, &mut ()).unwrap();
            let before = run.events();
            let took = timed(|| run.run(end, &mut ()).unwrap());
            (took, run.events() - before)
        }
        Some(threads) => {
            let mut run = Parallel::new(inputs, threads as usize);
            run.run(warm, &mut ()).unwrap();
            let before = run.events();
            let took = timed(|| run.run(end, &mut ()).unwrap());
            (took, run.events() - before)
        }
    };
    println!("{events} events, {:.1} ns per event", took / events as f64);
}
