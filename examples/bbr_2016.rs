//! BBR (Cardwell et al., ACM Queue 2016) and its version 3 (draft-ietf-ccwg-bbr) over one
//! bottleneck, alone, beside their own kind and beside Linux's CUBIC or Reno:
//!   cargo run --release --features mimalloc --example bbr_2016 -- [cc=bbr] [mbps=100] [rtt=100] [queue=2000] [loss=0] [flows=1] [apart=0] [others=0] [other=cubic] [seconds=60] [from=0] [every=0] [seed=1]
//! `rtt` is the propagation delay both ways in milliseconds and `queue` the room at the
//! bottleneck in packets. `loss` packets in a million are lost on it at random. there are
//! `flows` flows under `cc` and then `others` under `other`, and flow `n` starts after
//! `n * apart` milliseconds. with `every=200` it prints a line every 200 ms: seconds, then
//! for each flow its goodput since the last line in Mb/s and cwnd in segments, and then the
//! queue in packets. at the end come, all from second `from` on, the goodput of each flow,
//! Jain's index of them, what the bottleneck dropped, and its queue over the lines printed.
//! the hosts have 1 Gb/s and a quarter of the delay each, as in tcp-bbr-example.cc of ns-3

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::bbr_2016::{TCP, bbr};
use margay::model::presets::draft_ietf_ccwg_bbr_07::bbr3;
use margay::model::presets::linux_6_18::CUBIC;
use margay::model::presets::ns_3_49::VEGAS;
use margay::model::tcp::{Algorithm, Tcp};
use margay::model::{Device, Flow, HostId, Link, LossModel, Network, Queue, Speed};
use options::Options;
use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let options = Options::new(
        &words,
        "cc mbps rtt queue loss flows apart others other seconds from every seed",
    )?;
    let seed = options.number("seed", 1)?;
    let congestion = |name: &str, default: &str| match options.word(name).unwrap_or(default) {
        "bbr" => Ok(bbr(seed)),
        "bbr3" => Ok(bbr3(seed)),
        "cubic" => Ok(CUBIC),
        "reno" => Ok(Algorithm::RENO),
        "vegas" => Ok(VEGAS),
        other => Err(format!("{name}={other}: bbr, bbr3, cubic, reno or vegas")),
    };
    let (own, other) = (congestion("cc", "bbr")?, congestion("other", "cubic")?);
    let rtt = Duration::from_ms(options.number("rtt", 100)?);
    let quarter = Duration::from_ps(rtt.as_ps() / 8);
    let seconds = Duration::from_s(options.number("seconds", 60)?);
    let link = |speed, delay, loss| Link {
        loss,
        ..Link::new(speed, delay)
    };
    let lost = match options.number("loss", 0)? {
        0 => LossModel::None,
        ppm => LossModel::Bernoulli(((ppm << 32) / 1_000_000) as u32),
    };
    let slow = Speed::per_byte(Duration::from_ps(8_000_000 / options.number("mbps", 100)?));
    let config = TCP;
    let packet = u64::from(config.mss + config.header_size);
    let room = |packets: u64| [Queue::new(packets * packet)];
    let mut network = Network::new(seed);
    let [near, far] = [(); 2].map(|_| network.switch(Duration::ZERO));
    let bottleneck = [
        link(slow, quarter * 2, lost),
        link(slow, quarter * 2, LossModel::None),
    ];
    network.link(
        near,
        far,
        bottleneck,
        &room(options.number("queue", 2_000)?),
    )?;
    let edge = link(Speed::gbps(1), quarter, LossModel::None);
    let flows = options.number("flows", 1)? as u32;
    let all = flows + options.number("others", 0)? as u32;
    let mut senders = Vec::new();
    for id in 0..all {
        let mut host = |switch| {
            let tcp = Tcp::new(config, if id < flows { own } else { other });
            network.host(switch, edge, (&room(1 << 20), &room(1 << 20)), tcp, ())
        };
        let (from, dst) = (host(near)?, host(far)?);
        let flow = Flow::new(dst, id, 1 << 50);
        let at = Time::ZERO + Duration::from_ms(options.number("apart", 0)?) * u64::from(id);
        network.start(at, from, flow)?;
        senders.push(from);
    }
    let (inputs, nodes) = network.build()?;
    let mut run = Parallel::new(inputs, 1);
    // bytes of each flow acknowledged, and its cwnd in segments
    let flows = |run: &Parallel<Device<Tcp>>| -> Vec<(u64, f64)> {
        let of = |(id, sender): (usize, &HostId)| {
            let host = run.node(nodes.hosts[sender.0 as usize]).host()?;
            let tcp = host.transport();
            let cwnd = tcp.cwnd(id as u32)? as f64 / f64::from(config.mss);
            Some((tcp.snd_una(id as u32)?, cwnd))
        };
        let flows = senders.iter().enumerate();
        flows.map(|flow| of(flow).unwrap_or_default()).collect()
    };
    let mbps = |bytes: u64, time: Duration| bytes as f64 * 8e6 / time.as_ps() as f64;
    let every = Duration::from_ms(options.number("every", 0)?);
    let (from, end) = (
        Time::ZERO + Duration::from_s(options.number("from", 0)?),
        Time::ZERO + seconds,
    );
    // the first port of the first switch
    let bottleneck = |run: &Parallel<Device<Tcp>>| {
        let node = run.node(nodes.switches[0]);
        (node.port(0).queue_length(), node.port(0).counters())
    };
    let (mut now, mut before, mut start) = (Time::ZERO, flows(&run), flows(&run));
    let (mut queues, mut counted) = (Vec::new(), bottleneck(&run).1);
    while now < end {
        let next = if now < from { from } else { end };
        now = if every > Duration::ZERO {
            next.min(now + every)
        } else {
            next
        };
        run.run(now, &mut ())?;
        let seen = flows(&run);
        let (queue, counters) = bottleneck(&run);
        if now == from {
            start.clone_from(&seen);
            counted = counters;
        }
        if every > Duration::ZERO {
            print!("{:.3}", now.as_ps() as f64 / 1e12);
            for ((done, cwnd), (before, _)) in seen.iter().zip(&before) {
                print!(" {:.3} {cwnd:.2}", mbps(done - before, every));
            }
            println!(" {}", queue / packet);
            queues.extend((now > from).then_some(queue));
        }
        before = seen;
    }
    let since = before.iter().zip(&start);
    let goodputs: Vec<f64> = since
        .map(|((done, _), (start, _))| mbps(done - start, end - from))
        .collect();
    for (id, goodput) in goodputs.iter().enumerate() {
        println!("flow {id}: {goodput:.3} Mb/s");
    }
    let (sum, squares) = goodputs
        .iter()
        .fold((0.0, 0.0), |(sum, squares), x| (sum + x, squares + x * x));
    println!(
        "Jain's index: {:.3}",
        sum * sum / (squares * goodputs.len() as f64)
    );
    let (_, counters) = bottleneck(&run);
    let dropped = counters.dropped - counted.dropped;
    let arrived = counters.packets - counted.packets + dropped;
    println!("dropped: {:.3}%", dropped as f64 * 100.0 / arrived as f64);
    queues.sort_unstable();
    if let Some(last) = queues.len().checked_sub(1) {
        // 125 bytes in a millisecond are 1 Mb/s
        let bdp = (options.number("mbps", 100)? * options.number("rtt", 100)? * 125) as f64;
        let [median, late, most] = [last / 2, last * 99 / 100, last].map(|at| queues[at]);
        println!(
            "queue: median {:.2}, 99th percentile {:.2}, max {:.2} RTTs",
            median as f64 / bdp,
            late as f64 / bdp,
            most as f64 / bdp
        );
    }
    Ok(())
}
