//! the average window of CUBIC under a loss every so many packets (RFC 9438, section 5):
//!   cargo run --release --features mimalloc --example rfc_9438
//! one long flow crosses a link that loses every n-th packet and is never short of room.
//! the RFC derives the average window, 1.054 (RTT / p)^0.75 segments, and where Reno's
//! window is larger CUBIC has Reno's. this prints what margay measures beside both and
//! beside the RFC's Tables 1 and 2.
//! the derivation is for a flow whose every loss comes as its window is back where the
//! loss before found it. a flow that starts above that window comes down to it slowly,
//! so the last column follows the RFC's window function from the first window measured,
//! loss by loss, over the losses measured. with arguments it prints one run:
//!   cargo run --release --features mimalloc --example rfc_9438 -- 100 1000000
//! is a round trip of 100 ms and one packet in 1,000,000 lost

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::rfc_9438::{CUBIC, CUBIC_ALONE, TABLE_1, TABLE_2};
use margay::model::tcp::{Algorithm, Config, Tcp};
use margay::model::{Flow, Link, LossModel, Network, Queue, Speed};
use std::error::Error;
use std::num::NonZeroU64;

/// 100 Gb/s: the link is never the limit
const BYTE: Duration = Duration::from_ps(80);
const SEGMENT: u32 = 1_460;
const HEADER: u32 = 40;
const ROOMY: [Queue; 1] = [Queue::new(u64::MAX)];

/// what a run measured
struct Seen {
    /// segments a round trip
    window: f64,
    /// one packet in this many was lost
    one_in: f64,
    timeouts: usize,
    /// ssthresh in bytes at the first loss measured, and the losses after it
    first: (u64, usize),
}

/// one flow over a round trip of `rtt` that loses one packet in `one_in`, measured over
/// `cycles` losses after its first 50
fn run(growth: Algorithm, rtt: Duration, one_in: u64, cycles: u64) -> Result<Seen, Box<dyn Error>> {
    // a segment out and its ACK back cross four links: what is left of the round trip
    // after their bytes is the delay of the cables
    let bytes = BYTE * (2 * u64::from(SEGMENT + HEADER) + 2 * u64::from(HEADER));
    let link = Link::new(
        Speed::per_byte(BYTE),
        Duration::from_ps((rtt - bytes).as_ps() / 4),
    );
    let lost = LossModel::Every(NonZeroU64::new(one_in).ok_or("one in none")?);
    let config = Config {
        mss: SEGMENT,
        header_size: HEADER,
        initial_window: 10,
        ..Config::new(Duration::from_s(1))
    };
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let tcp = || Tcp::new(config, growth);
    let receiver = network.host(switch, link, (&ROOMY, &ROOMY), tcp(), ())?;
    // the way from the sender to the switch loses
    let links = [link, Link { loss: lost, ..link }];
    let sender = network.host(switch, links, (&ROOMY, &ROOMY), tcp(), ())?;
    let flow = Flow::new(receiver, 0, 1 << 50);
    network.start(Time::ZERO, sender, flow)?;
    let (inputs, nodes) = network.build()?;
    let mut run = Parallel::new(inputs, 1);
    let segment = u64::from(SEGMENT);
    // the first loss finds a window far above where it settles: let it come down
    let warm = 50 * one_in * segment;
    let enough = warm + cycles * one_in * segment;
    let mut step = |until: u64, trace: &mut Vec<_>| -> Result<_, Box<dyn Error>> {
        loop {
            let host = run.node(nodes.hosts[1]).host().ok_or("a host")?;
            let done = host.transport().snd_una(0).unwrap_or(0);
            if done >= until {
                return Ok((run.now(), done, host.port(0).counters()));
            }
            run.run(run.now() + rtt * 100, trace)?;
        }
    };
    let (from, before, counters) = step(warm, &mut Vec::new())?;
    let mut trace = Vec::new();
    let (to, after, counted) = step(enough, &mut trace)?;
    let timeout = |(.., record): &&(Time, _, _)| {
        use margay::model::Record::Transport;
        use margay::model::tcp::{self, Cause};
        let cause = Cause::Timeout;
        matches!(record, Transport(tcp::Record::CwndReduced { cause: c, .. }) if *c == cause)
    };
    let cuts: Vec<u64> = (trace.iter())
        .filter_map(|(.., record)| match record {
            margay::model::Record::Transport(margay::model::tcp::Record::CwndReduced {
                cwnd,
                ..
            }) => Some(*cwnd),
            _ => None,
        })
        .collect();
    let trips = (to - from).as_ps() as f64 / rtt.as_ps() as f64;
    let share = (counted.corrupted - counters.corrupted) as f64
        / (counted.packets - counters.packets) as f64;
    Ok(Seen {
        window: (after - before) as f64 / segment as f64 / trips,
        one_in: 1.0 / share,
        timeouts: trace.iter().filter(timeout).count(),
        first: (
            cuts.first().copied().unwrap_or(0),
            cuts.len().saturating_sub(1),
        ),
    })
}

/// the RFC's average window for a loss rate of 1 in `one_in`: of the cubic function, and
/// of Reno with CUBIC's decrease and the increase that makes up for it
fn derived(rtt: Duration, one_in: f64) -> (f64, f64) {
    let seconds = rtt.as_ps() as f64 / 1e12;
    let cubic = (0.4f64 * 3.7 / 1.2).powf(0.25) * (seconds * one_in).powf(0.75);
    (cubic, (1.5 * one_in).sqrt())
}

/// the RFC's window function over one stage, in segments and seconds: from 0.7 of
/// `w_max` until `packets` are sent. returns how long that takes and the window then
fn stage(w_max: f64, packets: f64, rtt: f64) -> (f64, f64) {
    let k = (w_max * 0.3 / 0.4).cbrt();
    // the integral of 0.4 (t - k)^3 + w_max from 0 to t, in packets
    let sent = |t: f64| (w_max * t + 0.1 * ((t - k).powi(4) - k.powi(4))) / rtt;
    let (mut low, mut high) = (0.0, 100.0 * k);
    for _ in 0..200 {
        let middle = (low + high) / 2.0;
        match sent(middle) < packets {
            true => low = middle,
            false => high = middle,
        }
    }
    (low, w_max + 0.4 * (low - k).powi(3))
}

/// the average window over `stages` stages of that function, the first from `w_max`
fn followed(mut w_max: f64, stages: usize, packets: f64, rtt: f64) -> f64 {
    let mut seconds = 0.0;
    for _ in 0..stages {
        let (took, next) = stage(w_max, packets, rtt);
        (seconds, w_max) = (seconds + took, next);
    }
    stages as f64 * packets * rtt / seconds
}

fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if let [rtt, one_in] = &arguments[..] {
        let rtt = Duration::from_ms(rtt.parse()?);
        let seen = run(CUBIC_ALONE, rtt, one_in.parse()?, 200)?;
        let (cubic, reno) = derived(rtt, seen.one_in);
        println!(
            "average window {:.1} segments, {:.1} derived, loss rate 1 in {:.0}, {} timeouts",
            seen.window,
            cubic.max(reno),
            seen.one_in,
            seen.timeouts
        );
        return Ok(());
    }
    if !arguments.is_empty() {
        return Err("both of the RTT and one in how many packets is lost, or none".into());
    }
    for (ms, table) in [(100, TABLE_1), (10, TABLE_2)] {
        let rtt = Duration::from_ms(ms);
        println!("RTT of {ms} ms: average window in segments");
        println!(
            "    loss 1 in |  margay |    cubic function | derived: cubic |    Reno | RFC 9438 | fast convergence"
        );
        for (one_in, published) in table.into_iter().take(4) {
            let seen = run(CUBIC_ALONE, rtt, one_in, 200)?;
            let fast = run(CUBIC, rtt, one_in, 200)?;
            let (cubic, reno) = derived(rtt, seen.one_in);
            // where the cubic function is above Reno's window, follow it
            let followed = match cubic > reno {
                true => {
                    let first = seen.first.0 as f64 / 0.7 / f64::from(SEGMENT);
                    let seconds = rtt.as_ps() as f64 / 1e12;
                    format!("{:.1}", followed(first, seen.first.1, seen.one_in, seconds))
                }
                false => String::new(),
            };
            println!(
                "  {one_in:>11} | {:>7.1} | {followed:>17} | {cubic:>14.1} | {reno:>7.1} | {published:>8} | {:>16.1}",
                seen.window, fast.window
            );
            assert_eq!(
                seen.timeouts + fast.timeouts,
                0,
                "every loss is repaired without a timeout"
            );
        }
    }
    Ok(())
}
