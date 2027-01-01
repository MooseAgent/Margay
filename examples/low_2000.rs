//! five Vegas flows with different RTTs share a link, and each keeps two packets queued (Low,
//! Peterson and Wang, Understanding TCP Vegas, 2000, Section 6.1.1):
//!   cargo run --release --features mimalloc --example low_2000 [-- seconds]
//! prints for each flow its lowest RTT and its mean RTT in ms, its rate in KB/s and its mean
//! window in packets, and the mean queue in packets, from 20 s on

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::low_2000::{BASE_RTTS, BOTTLENECK_SPEED, HOST_SPEED, TCP, VEGAS};
use margay::model::tcp::{Algorithm, Tcp};
use margay::model::{Flow, HostId, Link, Network, Queue, Speed};
use options::numbers;
use std::error::Error;

const PACKET: u64 = (TCP.mss + TCP.header_size) as u64;
/// from router to router
const BETWEEN: Duration = Duration::from_ms(5);
/// seconds
const WARM_UP: u64 = 20;
/// in a second
const SAMPLES: u64 = 1_000;

fn main() -> Result<(), Box<dyn Error>> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [seconds] = numbers(&words, [60])?;
    let link = |speed: Speed, delay| Link::new(speed, delay);
    let queue = [Queue::new(1 << 40)];
    let mut network = Network::new(1);
    let routers = [(); 2].map(|()| network.switch(Duration::ZERO));
    network.link(
        routers[0],
        routers[1],
        link(BOTTLENECK_SPEED, BETWEEN),
        &queue,
    )?;
    for router in routers {
        for delay in BASE_RTTS {
            let own = (delay - BETWEEN * 2).as_ps() / 4;
            let link = link(HOST_SPEED, Duration::from_ps(own));
            let tcp = Tcp::new(TCP, VEGAS);
            network.host(router, link, (&queue, &queue), tcp, ())?;
        }
    }
    let flows = BASE_RTTS.len() as u32;
    for host in 0..flows {
        let flow = Flow::new(HostId(flows + host), 0, 1 << 40);
        network.start(Time::ZERO, HostId(host), flow)?;
    }
    let (inputs, nodes) = network.build()?;
    let mut run = Parallel::new(inputs, 1);
    let (from, until) = (WARM_UP * SAMPLES, seconds.max(WARM_UP + 1) * SAMPLES);
    let (mut queued, mut windows) = (0, [0; BASE_RTTS.len()]);
    let mut began = [0; BASE_RTTS.len()];
    let mut done = began;
    for sample in from..=until {
        run.run(Time::ZERO + Duration::from_ms(sample), &mut ())?;
        for (flow, host) in nodes.hosts[..BASE_RTTS.len()].iter().enumerate() {
            let tcp = run.node(*host).host().ok_or("a host")?.transport();
            done[flow] = tcp.snd_una(0).ok_or("a flow")?;
            windows[flow] += tcp.cwnd(0).ok_or("a flow")?;
        }
        if sample == from {
            began = done;
        }
        // the first port of the first router, without the packet on the wire
        let port = &run.node(nodes.switches[0]).ports().next().ok_or("a port")?;
        queued += port.queue_length();
    }
    let samples = (until - from + 1) as f64;
    for (flow, host) in nodes.hosts[..BASE_RTTS.len()].iter().enumerate() {
        let tcp = run.node(*host).host().ok_or("a host")?.transport();
        let Some(Algorithm::Vegas(vegas)) = tcp.congestion(0) else {
            return Err("not Vegas".into());
        };
        let base = vegas.base_rtt().ok_or("an RTT")?.as_ps() as f64 / 1e9;
        // headers count, as in the paper
        let sent = (done[flow] - began[flow]) as f64 * PACKET as f64 / f64::from(TCP.mss);
        let rate = sent / 1e3 * SAMPLES as f64 / (until - from) as f64;
        let window = windows[flow] as f64 / samples / f64::from(TCP.mss);
        let rtt = window * PACKET as f64 / rate;
        println!(
            "propagation delay {base:.2} ms, RTT {rtt:.1} ms, {rate:.0} KB/s, window {window:.1} packets"
        );
    }
    println!(
        "mean queue {:.1} packets",
        queued as f64 / samples / PACKET as f64
    );
    Ok(())
}
