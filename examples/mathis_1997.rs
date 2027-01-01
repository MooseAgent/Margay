//! the constant of TCP's square root law (Mathis, Semke, Mahdavi and Ott, CCR 1997):
//!   cargo run --release --features mimalloc --example mathis_1997
//! one long flow crosses a link that loses its packets and is never short of room. the
//! paper says its rate is MSS/RTT times C over the square root of the loss rate, and
//! derives C for a loss every so many packets and for losses by chance, with every packet
//! acknowledged and with every second (its Table 1). this prints the C margay measures.
//! with arguments it prints one run:
//!   cargo run --release --features mimalloc --example mathis_1997 -- chance 1000 2 1460 30 1
//! is one packet in 1,000 lost by chance, where `period` is every 1,000th, every second packet
//! acknowledged, segments of 1,460 bytes, 30 ms each way and seed 1

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::mathis_1997::{DELAYS, MSS, PERIODIC, RANDOM};
use margay::model::tcp::{Algorithm, Config, Increase, Reno, Tcp};
use margay::model::{Flow, Link, LossModel, Network, Queue, Speed};
use std::error::Error;
use std::num::NonZeroU64;

/// 100 Gb/s: the link is never the limit
const BYTE: Duration = Duration::from_ps(80);
const HEADER: u32 = 40;
const ROOMY: [Queue; 1] = [Queue::new(u64::MAX)];
/// RFC 6298's minimum RTO. above every round trip here
const MIN_RTO: Duration = Duration::from_s(1);
/// a lone segment is acknowledged after this long
const WAIT: Duration = Duration::from_ms(40);

#[derive(Clone, Copy)]
struct Case {
    /// by chance, or every so many
    chance: bool,
    /// one packet in this many is lost
    one_in: u64,
    /// segments a receiver takes before it acknowledges: 1 or 2
    answers: u32,
    /// segments an acknowledgement counts for as the window grows
    abc: u32,
    segment: u32,
    /// from sender to receiver
    one_way: Duration,
    seed: u64,
}

/// what a run measured
struct Seen {
    /// the paper's C: segments a round trip, times the root of the loss rate
    c: f64,
    /// one packet in this many was lost
    one_in: f64,
    waits: u32,
}

fn run(case: Case, cycles: u64) -> Result<Seen, Box<dyn Error>> {
    let lost = match case.chance {
        true => LossModel::Bernoulli(((1u64 << 32) / case.one_in) as u32),
        false => LossModel::Every(NonZeroU64::new(case.one_in).ok_or("one in none")?),
    };
    let link = Link::new(
        Speed::per_byte(BYTE),
        Duration::from_ps(case.one_way.as_ps() / 2),
    );
    let config = Config {
        mss: case.segment,
        header_size: HEADER,
        delayed_ack: (case.answers == 2).then_some(WAIT),
        ..Config::new(MIN_RTO)
    };
    let growth = Algorithm::Reno(Reno::new(Increase::PerAck, case.abc));
    let mut network = Network::new(case.seed);
    let switch = network.switch(Duration::ZERO);
    let receiver = network.host(switch, link, (&ROOMY, &ROOMY), Tcp::new(config, growth), ())?;
    // the way from the sender to the switch loses
    let links = [link, Link { loss: lost, ..link }];
    let sender = network.host(
        switch,
        links,
        (&ROOMY, &ROOMY),
        Tcp::new(config, growth),
        (),
    )?;
    let flow = Flow::new(receiver, 0, 1 << 50);
    network.start(Time::ZERO, sender, flow)?;
    let (inputs, nodes) = network.build()?;
    let mut run = Parallel::new(inputs, 1);
    let packet = u64::from(case.segment + HEADER);
    let trip = case.one_way * 2 + BYTE * (2 * packet + 2 * u64::from(HEADER));
    let segment = u64::from(case.segment);
    // the first loss finds a window far above where it settles: let it come down
    let warm = 50 * case.one_in * segment;
    let enough = warm + cycles * case.one_in * segment;
    let mut step = |until: u64, trace: &mut Vec<_>| -> Result<_, Box<dyn Error>> {
        loop {
            let host = run.node(nodes.hosts[1]).host().ok_or("a host")?;
            let done = host.transport().snd_una(0).unwrap_or(0);
            if done >= until {
                return Ok((run.now(), done, host.port(0).counters()));
            }
            run.run(run.now() + trip * 100, trace)?;
        }
    };
    let (from, before, counters) = step(warm, &mut Vec::new())?;
    let mut trace = Vec::new();
    let (to, after, counted) = step(enough, &mut trace)?;
    let waits = trace
        .iter()
        .filter(|(.., record)| {
            use margay::model::Record::Transport;
            use margay::model::tcp::{self, Cause};
            let cause = Cause::Timeout;
            matches!(record, Transport(tcp::Record::CwndReduced { cause: c, .. }) if *c == cause)
        })
        .count() as u32;
    let trips = (to - from).as_ps() as f64 / trip.as_ps() as f64;
    let share = (counted.corrupted - counters.corrupted) as f64
        / (counted.packets - counters.packets) as f64;
    Ok(Seen {
        c: (after - before) as f64 / segment as f64 / trips * share.sqrt(),
        one_in: 1.0 / share,
        waits,
    })
}

fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if let [kind, one_in, answers, segment, one_way, seed] = &arguments[..] {
        let answers: u32 = answers.parse()?;
        let case = Case {
            chance: match kind.as_str() {
                "chance" => true,
                "period" => false,
                _ => return Err(format!("{kind}: chance or period").into()),
            },
            one_in: one_in.parse()?,
            answers,
            abc: 1,
            segment: segment.parse()?,
            one_way: Duration::from_ms(one_way.parse()?),
            seed: seed.parse()?,
        };
        let seen = run(case, 2_000)?;
        println!(
            "C {:.3}, loss rate 1 in {:.0}, {} timeouts",
            seen.c, seen.one_in, seen.waits
        );
        return Ok(());
    }
    if !arguments.is_empty() {
        return Err(
            "all of chance or period, one in, ACKs, segment, one way and seed, or none".into(),
        );
    }
    // acknowledgements: every packet, every second, and every second counted for two
    let ways = [(1, 1), (2, 1), (2, 2)];
    for (chance, cycles, derived) in [(false, 400, PERIODIC), (true, 4_000, RANDOM)] {
        let kind = if chance { "random" } else { "periodic" };
        println!("{kind} loss: C and timeouts, by when ACKs are sent");
        println!("  loss 1 in   | every packet |  delayed ACK | delayed ACK, byte counting");
        println!("  the paper   | {:>12} | {:>12} |", derived.0, derived.1);
        for one_in in [100, 300, 1_000, 3_000, 10_000] {
            let mut row = format!("  {one_in:>11} |");
            for (answers, abc) in ways {
                let case = Case {
                    chance,
                    one_in,
                    answers,
                    abc,
                    segment: 1_460,
                    one_way: Duration::from_ms(30),
                    seed: 1,
                };
                let seen = run(case, cycles)?;
                row += &format!(" {:>7.3} {:>4} |", seen.c, seen.waits);
            }
            println!("{row}");
        }
    }
    // the law says C does not depend on the segment or on the round trip
    let (mut least, mut most) = (f64::MAX, 0f64);
    for segment in MSS {
        for one_way in [DELAYS.0, Duration::from_ms(30), DELAYS.1] {
            let case = Case {
                chance: false,
                one_in: 1_000,
                answers: 1,
                abc: 1,
                segment,
                one_way,
                seed: 1,
            };
            let c = run(case, 400)?.c;
            (least, most) = (least.min(c), most.max(c));
        }
    }
    println!("segments of 536, 1,460 and 4,312 bytes, one-way delays of 3, 30 and 300 ms,");
    println!(
        "periodic loss of 1 in 1,000, an ACK for every packet: C from {least:.4} to {most:.4}"
    );
    Ok(())
}
