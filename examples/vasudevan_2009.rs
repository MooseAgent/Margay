//! TCP incast, and what a short RTO does for it (Vasudevan et al., SIGCOMM 2009):
//!   cargo run --release --features mimalloc --example vasudevan_2009 [-- servers rto_us blocks buffer seed]
//! a client asks its servers for equal parts of a block of 1 MB, and for the next block once
//! all have arrived. all have 1 Gb/s at one switch with 32 kB of buffer a port and an RTT of
//! 100 us, and a server answers after up to 20 us. prints the goodput in Mb/s over 200 blocks
//! for each number of servers and each minimum RTO, as Figure 2 of the paper does. with
//! arguments it prints one of them

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::vasudevan_2009::{
    BASE_RTT, BLOCK_SIZE, BUFFER_SIZE, JITTER, SPEED, tcp,
};
use margay::model::tcp::{Algorithm, Tcp};
use margay::model::{
    Application, Flow, Host, HostId, Link, Network, Queue, Random, ReceivedFlow, Record,
};
use std::error::Error;

/// at the client and at each server
#[derive(Clone)]
enum Storage {
    Client {
        servers: Vec<HostId>,
        blocks: u32,
        /// blocks that have arrived, and parts of the next one that have
        done: u32,
        parts: u32,
    },
    /// how many bytes it sends for a block
    Server { part: u64, random: Random },
}

/// the client begins
#[derive(Clone, Copy, Hash)]
struct Begin;

/// a server answers for the block of this number
#[derive(Clone, Copy, Hash)]
struct Answer(HostId, u32);

impl Storage {
    /// a request to every server
    fn ask<H: Host<Storage>>(&mut self, host: &mut H) {
        let Storage::Client { servers, done, .. } = self else {
            return;
        };
        let first = *done * servers.len() as u32;
        for (id, dst) in (first..).zip(servers.iter()) {
            let (dst, size) = (*dst, 64);
            host.start(Flow::new(dst, id, size));
        }
    }
}

impl Application for Storage {
    type Timer = Answer;
    type Input = Begin;
    /// the last block has arrived
    type Record = ();

    fn input<H: Host<Storage>>(&mut self, _: Begin, host: &mut H) {
        self.ask(host);
    }

    fn timer<H: Host<Storage>>(&mut self, Answer(dst, id): Answer, host: &mut H) {
        if let Storage::Server { part, .. } = self {
            let size = *part;
            host.start(Flow::new(dst, id, size));
        }
    }

    fn received<H: Host<Storage>>(&mut self, flow: ReceivedFlow, host: &mut H) {
        let ReceivedFlow { src, id, .. } = flow;
        match self {
            Storage::Server { random, .. } => {
                let wait = 1 + random.below(JITTER.as_ps());
                host.timer(Duration::from_ps(wait), Answer(src, id));
            }
            Storage::Client {
                servers,
                blocks,
                done,
                parts,
            } => {
                *parts += 1;
                if *parts < servers.len() as u32 {
                    return;
                }
                (*parts, *done) = (0, *done + 1);
                match done < blocks {
                    true => self.ask(host),
                    false => host.record(|| ()),
                }
            }
        }
    }
}

/// goodput in Mb/s
fn run(
    servers: u32,
    min_rto: Duration,
    blocks: u32,
    buffer: u64,
    seed: u64,
) -> Result<f64, Box<dyn Error>> {
    let config = tcp(min_rto);
    let packet = u64::from(config.mss + config.header_size);
    let ack = u64::from(config.header_size);
    // what is left of the RTT after a segment and its ACK have crossed two links each
    let delays = BASE_RTT - SPEED.time(2 * packet + 2 * ack);
    let link = Link::new(SPEED, Duration::from_ps(delays.as_ps() / 4));
    let (small, roomy) = ([Queue::new(buffer)], [Queue::new(u64::MAX)]);
    let mut network = Network::new(seed);
    let switch = network.switch(Duration::ZERO);
    let mut host = |app| {
        let tcp = Tcp::new(config, Algorithm::RENO);
        network.host(switch, link, (&small, &roomy), tcp, app)
    };
    // in whole segments, as ns-2 counts
    let mss = u64::from(config.mss);
    let part = (BLOCK_SIZE / u64::from(servers)).div_ceil(mss) * mss;
    let answers = (0..servers).map(|server| {
        let random = Random::new(seed, server, u32::MAX);
        host(Storage::Server { part, random })
    });
    let answers: Vec<HostId> = answers.collect::<Result<_, _>>()?;
    let client = host(Storage::Client {
        servers: answers,
        blocks,
        done: 0,
        parts: 0,
    })?;
    network.start(Time::ZERO, client, Begin)?;
    let (inputs, _) = network.build()?;
    let mut run = Parallel::new(inputs, 1);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace)?;
    let end = trace.iter().find_map(|(at, _, record)| match record {
        Record::App(()) => Some(at.as_ps()),
        _ => None,
    });
    let bits = part * u64::from(servers) * u64::from(blocks) * 8;
    Ok(bits as f64 * 1e6 / end.ok_or("the last block did not arrive")? as f64)
}

fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<u64> = (std::env::args().skip(1))
        .map(|argument| argument.parse())
        .collect::<Result<_, _>>()?;
    if let [servers, rto, blocks, buffer, seed] = arguments[..] {
        let rto = Duration::from_us(rto);
        println!(
            "{:.0}",
            run(servers as u32, rto, blocks as u32, buffer, seed)?
        );
        return Ok(());
    }
    if !arguments.is_empty() {
        return Err("all of servers, rto_us, blocks, buffer and seed, or none".into());
    }
    println!("servers  goodput in Mb/s with a minimum RTO of 200 ms, 10 ms, 1 ms and 200 us");
    for servers in [1, 2, 4, 6, 8, 12, 16, 24, 32, 48, 64, 96, 128] {
        print!("{servers:>7}");
        for rto in [200_000, 10_000, 1_000, 200] {
            print!(
                " {:>8.0}",
                run(servers, Duration::from_us(rto), 200, BUFFER_SIZE, 1)?
            );
        }
        println!();
    }
    Ok(())
}
