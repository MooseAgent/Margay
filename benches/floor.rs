//! the network of `clos` by hand, for what it must cost: arrays, no kernel, no timers,
//! one step for a packet at each node. checked against margay on every run

#![allow(clippy::disallowed_methods)]

mod fabric;

use fabric::{
    HEADER, HOST, LATENCY, PAYLOAD, SEED, TRUNK, network, numbers, refuse, report, timed,
};
use margay::kernel::{Sequential, Time};
use margay::model::{Random, Record};
use std::collections::VecDeque;

const USAGE: &str = "floor [LEAVES EACH PACKETS]";

// picoseconds. a packet's first bit to its last, then to where the next may start
const SENT: u64 = HOST
    .speed
    .time((HOST.preamble + PAYLOAD + HEADER) as u64)
    .as_ps();
const SLOT: u64 = SENT + HOST.speed.time(HOST.ifg as u64).as_ps();
// last bit sent to queued at the far end
const TO_HOST: u64 = fabric::TO_HOST.delay.as_ps();
const FROM_HOST: u64 = HOST.delay.as_ps() + LATENCY.as_ps();
const BETWEEN: u64 = TRUNK.delay.as_ps() + LATENCY.as_ps();

#[derive(Clone, Copy)]
struct Packet {
    /// hosts by index
    src: u32,
    dst: u32,
    /// at its sender
    number: u32,
}

/// one direction of a link
#[derive(Clone, Default)]
struct Way {
    /// of the edge, for ties at its far end
    code: u32,
    free_at: u64,
    /// with the time each is queued at the far end
    flying: VecDeque<(u64, Packet)>,
}

impl Way {
    fn put(&mut self, now: u64, packet: Packet, delay: u64) {
        let leaves = now.max(self.free_at);
        self.free_at = leaves + SLOT;
        self.flying.push_back((leaves + SENT + delay, packet));
    }

    /// keys of what comes from `from` to `bound`. they sort as margay orders arrivals at a
    /// node: by time, and then as `src/kernel/ties.rs`
    fn due(&self, (from, bound): (u64, u64), edge: usize, order: &mut Vec<u64>) {
        let due = self.flying.iter().take_while(|(at, _)| *at < bound);
        order.extend(due.map(|(at, _)| {
            let time = (*at as u32).wrapping_mul(0x9E37_79B1) & !0xffff;
            let rank = (time ^ self.code).wrapping_mul(0xD36D);
            (at - from) << 32 | u64::from(rank) | edge as u64
        }));
    }
}

#[derive(Clone, Default)]
struct Host {
    /// first moment it has not run
    next: u64,
    sent: u32,
    arrived: u32,
    /// when the last packet it waits for arrived
    done: Option<u64>,
}

struct Fabric {
    leaves: usize,
    each: usize,
    packets: u32,
    hosts: Vec<Host>,
    leaf_next: Vec<u64>,
    spine_next: Vec<u64>,
    /// host to leaf, and back
    up: Vec<Way>,
    down: Vec<Way>,
    /// leaf `l` to spine `s` at `l * each + s`
    rise: Vec<Way>,
    /// spine `s` to leaf `l` at `s * leaves + l`
    fall: Vec<Way>,
    /// per leaf, as `Network` derives it
    salt: Vec<u64>,
    order: Vec<u64>,
    hops: u64,
    steps: u64,
    delivered: u64,
    end: u64,
}

fn product(a: u64, b: u64) -> (u64, u64) {
    let product = u128::from(a) * u128::from(b);
    (product as u64, (product >> 64) as u64)
}

fn fold(a: u64, b: u64) -> u64 {
    let (low, high) = product(a, b);
    low ^ high
}

/// `src/rapid.rs` for two or three words
fn hash<const N: usize>(words: [u64; N], seed: u64) -> u64 {
    const SECRET: [u64; 3] = [
        0x8bb8_4b93_962e_acc9,
        0x4b33_a62e_d433_d4a3,
        0xaaaa_aaaa_aaaa_aaaa,
    ];
    let (seed, bytes) = (seed ^ fold(seed ^ SECRET[1], SECRET[0]), 8 * N as u64);
    let (a, seed) = match N {
        2 => (words[0], seed ^ bytes),
        _ => (
            words[1] ^ bytes,
            fold(words[0] ^ SECRET[1], words[1] ^ seed),
        ),
    };
    let (low, high) = product(a ^ SECRET[0], words[N - 1] ^ seed);
    fold(low ^ SECRET[2], high ^ SECRET[0] ^ bytes)
}

/// `Codes::code` of `src/kernel/ties.rs` for each of the edges to a switch
fn codes(switch: usize, edges: usize) -> impl Iterator<Item = (usize, u32)> {
    let seed = Random::new(SEED, 0, u32::MAX - 3).next();
    let numbers = edges.next_power_of_two() as u32 - 1;
    (0..edges).map(move |edge| {
        let random = hash([switch as u64, edge as u64], seed) as u32;
        (edge, (random & !numbers | edge as u32) << 16)
    })
}

impl Fabric {
    fn new(leaves: usize, each: usize, packets: u32) -> Fabric {
        assert!(
            leaves.max(2 * each) <= 1 << 16,
            "a key has 16 bits for the edge"
        );
        let salt = |leaf| Random::new(SEED, (each + leaf) as u32, u32::MAX).next();
        let ways = || vec![Way::default(); leaves * each];
        let (mut up, mut rise, mut fall) = (ways(), ways(), ways());
        for leaf in 0..leaves {
            for (edge, code) in codes(each + leaf, 2 * each) {
                let way = match edge < each {
                    true => &mut fall[edge * leaves + leaf],
                    false => &mut up[leaf * each + edge - each],
                };
                way.code = code;
            }
        }
        for spine in 0..each {
            for (leaf, code) in codes(spine, leaves) {
                rise[leaf * each + spine].code = code;
            }
        }
        Fabric {
            leaves,
            each,
            packets,
            hosts: vec![Host::default(); leaves * each],
            leaf_next: vec![0; leaves],
            spine_next: vec![0; each],
            up,
            down: ways(),
            rise,
            fall,
            salt: (0..leaves).map(salt).collect(),
            order: Vec::new(),
            hops: 0,
            steps: 0,
            delivered: 0,
            end: 0,
        }
    }

    fn run(&mut self) {
        let packets = self.hosts.len() as u64 * u64::from(self.packets);
        while self.delivered < packets {
            (0..self.hosts.len()).for_each(|host| self.host(host));
            (0..self.leaves).for_each(|leaf| self.leaf(leaf));
            (0..self.each).for_each(|spine| self.spine(spine));
        }
    }

    /// packet `k` leaves at `k` slots: a host's port never waits
    fn host(&mut self, at: usize) {
        let bound = self.leaf_next[at / self.each] + TO_HOST;
        let dst = ((at + self.hosts.len() / 2) % self.hosts.len()) as u32;
        let host = &mut self.hosts[at];
        while host.sent < self.packets && u64::from(host.sent) * SLOT < bound {
            let packet = Packet {
                src: at as u32,
                dst,
                number: host.sent,
            };
            self.up[at].put(u64::from(host.sent) * SLOT, packet, FROM_HOST);
            host.sent += 1;
            self.hops += 1;
            self.steps += 1;
        }
        let arrivals = &mut self.down[at].flying;
        while let Some((now, _)) = arrivals.front().copied().filter(|(now, _)| *now < bound) {
            arrivals.pop_front();
            host.arrived += 1;
            if host.arrived == self.packets {
                host.done = Some(now);
            }
            self.delivered += 1;
            self.steps += 1;
            self.end = self.end.max(now);
        }
        host.next = bound;
    }

    fn leaf(&mut self, at: usize) {
        let (each, leaves) = (self.each, self.leaves);
        let hosts = at * each..(at + 1) * each;
        let from_hosts = self.hosts[hosts.clone()].iter().map(|host| host.next);
        let from_spines = self.spine_next.iter().copied();
        let bound = (from_hosts.map(|next| next + FROM_HOST))
            .chain(from_spines.map(|next| next + BETWEEN))
            .min()
            .expect("a leaf has neighbours");
        let from = self.leaf_next[at];
        self.order.clear();
        for spine in 0..each {
            self.fall[spine * leaves + at].due((from, bound), spine, &mut self.order);
        }
        for host in 0..each {
            self.up[at * each + host].due((from, bound), each + host, &mut self.order);
        }
        self.order.sort_unstable();
        // as margay hashes an address: switch number, then port
        let address = |host: u32| {
            let (leaf, port) = (host as usize / each, host as usize % each);
            ((each + leaf) as u64) << 32 | (each + port) as u64
        };
        for key in &self.order {
            let (now, edge) = (from + (key >> 32), (key & 0xffff) as usize);
            let arrivals = match edge < each {
                true => &mut self.fall[edge * leaves + at],
                false => &mut self.up[at * each + edge - each],
            };
            let (_, packet) = arrivals.flying.pop_front().expect("counted");
            if packet.dst as usize / each == at {
                self.down[packet.dst as usize].put(now, packet, TO_HOST);
            } else {
                let flow = [
                    address(packet.src),
                    address(packet.dst),
                    packet.number.into(),
                ];
                let spine = (u128::from(hash(flow, self.salt[at])) * each as u128) >> 64;
                self.rise[at * each + spine as usize].put(now, packet, BETWEEN);
            }
        }
        self.hops += self.order.len() as u64;
        self.steps += self.order.len() as u64;
        self.leaf_next[at] = bound;
    }

    fn spine(&mut self, at: usize) {
        let (each, leaves) = (self.each, self.leaves);
        let least = self.leaf_next.iter().min().expect("a spine has neighbours");
        let (from, bound) = (self.spine_next[at], least + BETWEEN);
        self.order.clear();
        for leaf in 0..leaves {
            self.rise[leaf * each + at].due((from, bound), leaf, &mut self.order);
        }
        self.order.sort_unstable();
        for key in &self.order {
            let (now, edge) = (from + (key >> 32), (key & 0xffff) as usize);
            let (_, packet) = (self.rise[edge * each + at].flying.pop_front()).expect("counted");
            self.fall[at * leaves + packet.dst as usize / each].put(now, packet, BETWEEN);
        }
        self.hops += self.order.len() as u64;
        self.steps += self.order.len() as u64;
        self.spine_next[at] = bound;
    }
}

struct Ran {
    /// nanoseconds
    took: f64,
    hops: u64,
    steps: u64,
    /// picoseconds
    end: u64,
    /// `Host::done` of each host
    done: Vec<u64>,
}

fn once(leaves: u32, each: u32, packets: u64) -> Ran {
    let mut fabric = Fabric::new(leaves as usize, each as usize, packets as u32);
    let took = timed(|| fabric.run());
    assert_eq!(
        fabric.hops,
        4 * packets * u64::from(leaves) * u64::from(each),
        "every packet over four links"
    );
    Ran {
        took,
        hops: fabric.hops,
        steps: fabric.steps,
        end: fabric.end,
        done: (fabric.hosts.iter())
            .map(|host| host.done.expect("its packets arrived"))
            .collect(),
    }
}

/// `Ran::done` and `Ran::end` of the same network on margay
fn on_margay(leaves: u32, each: u32, packets: u64) -> (Vec<u64>, u64) {
    let (inputs, nodes) = network(leaves, each, packets).build().unwrap();
    let first = nodes.hosts[0].0;
    let mut run = Sequential::new(inputs);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace).unwrap();
    let mut done = vec![None; nodes.hosts.len()];
    for (time, node, record) in trace {
        let Record::Transport(_) = record else {
            panic!("a packet went astray");
        };
        done[(node.0 - first) as usize] = Some(time.as_ps());
    }
    let done = done
        .into_iter()
        .map(|done| done.expect("one record a host"));
    (done.collect(), run.now().as_ps())
}

fn main() {
    for (leaves, each, packets) in [(4, 4, 50), (6, 3, 200), (16, 16, 100)] {
        let ran = once(leaves, each, packets);
        assert_eq!(
            (ran.done, ran.end),
            on_margay(leaves, each, packets),
            "the floor and margay differ"
        );
    }
    let [leaves, each, packets] = numbers(USAGE, &[16, 16, 20_000])[..] else {
        refuse(USAGE)
    };
    let ran = once(leaves as u32, each as u32, packets);
    report(ran.hops, ran.steps, ran.took);
}
