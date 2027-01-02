//! PowerTCP and the algorithms it is compared with, in the settings of its authors'
//! simulator (Addanki et al., NSDI 2022, figure 4):
//!   cargo run --release --features mimalloc --example powertcp_2022 -- ALGORITHM [senders=10]
//!     [each=0] [phase=0] [seed=1]
//! one host sends to another on the same switch, at 25 Gb/s. 2 ms later so many others join
//! in at once, each with a long flow, or with `each` bytes. prints the throughput of the
//! receiver's port and its queue every 6.96 us, as that simulator does.
//! `phase`: ns by which the first flow starts later. a packet of it takes 349 ns
//! ALGORITHM is hpcc, powertcp, theta-powertcp, timely, dcqcn or dctcp

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::Rate;
use margay::model::presets::ns3_datacenter_4dd55d8 as preset;
use margay::model::program::telemetry::Telemetry;
use margay::model::roce::CongestionControl;
use margay::model::roce::{Config, dcqcn, dctcp, hpcc, powertcp, timely};
use margay::model::{Device, Flow, HostId, Link, Network, Queue, Roce, Speed, cable};
use options::Options;
use std::error::Error;

const GBPS: u64 = 25;
/// no preamble and no gap, as there
const LINK: Link = Link::new(Speed::gbps(GBPS), cable(200));
const SAMPLE: Duration = Duration::from_ns(6_960);
const BURST: Duration = Duration::from_ms(3);
/// three times 25 Gb/s for 1 us
const HEADROOM: u64 = 9_375;

fn run<C: CongestionControl + Send>(
    config: Config,
    control: C,
    (senders, each, phase, seed): (u32, u64, u64, u64),
) -> Result<(), Box<dyn Error>>
where
    C::Telemetry: Send,
{
    let mut network = Network::with_program(seed, Telemetry);
    network.buffer(preset::buffer(u64::from(senders + 2) * HEADROOM));
    let switch = network.switch(Duration::ZERO);
    let queue = Queue {
        marking: Some(preset::marking(GBPS)),
        ..Queue::new(u64::MAX)
    };
    let queues = [queue; 2];
    for _ in 0..senders + 2 {
        let host = Roce::new(config, control.clone());
        network.host(switch, LINK, (&queues, &queues), host, ())?;
    }
    let receiver = HostId(0);
    let long = 1_000_000_000_000;
    let flow = |id, size| Flow::new(receiver, id, size);
    let burst = Time::ZERO + BURST;
    let first = Time::ZERO + Duration::from_ms(1) + Duration::from_ns(phase);
    network.start(first, HostId(1), flow(0, long))?;
    for sender in 0..senders {
        let size = if each == 0 { long } else { each };
        network.start(burst, HostId(2 + sender), flow(0, size))?;
    }
    let (inputs, nodes) = network.build()?;
    let node = nodes.switches[switch.0 as usize];
    let mut run = Parallel::new(inputs, 1);
    let (mut before, mut sample) = (0, 0u64);
    println!("us,gbps,queue");
    loop {
        sample += 1;
        let now = Time::ZERO + SAMPLE.times(sample);
        run.run(now, &mut ())?;
        let device: &Device<Roce<C>, (), Telemetry> = run.node(node);
        let port = device.port(0);
        let sent = port.counters().bytes;
        let us = (now.as_ps() as f64 - BURST.as_ps() as f64) / 1e6;
        if us > 2_000.0 {
            return Ok(());
        }
        if us > -20.0 {
            let gbps = (sent - before) as f64 * 8.0 / (SAMPLE.as_ps() as f64 / 1e3);
            println!("{us:.2},{gbps:.2},{}", port.queue_length());
        }
        before = sent;
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().collect();
    let [_, algorithm, rest @ ..] = &args[..] else {
        return Err(
            "usage: powertcp_2022 <algorithm> [senders=10] [each=0] [phase=0] [seed=1]".into(),
        );
    };
    let options = Options::new(rest, "senders each phase seed")?;
    let burst = (
        options.number("senders", 10)? as u32,
        options.number("each", 0)?,
        options.number("phase", 0)?,
        options.number("seed", 1)?,
    );
    let line = Rate::gbps(GBPS);
    let telemetry = preset::roce(
        preset::HEADER_SIZE + preset::TELEMETRY_SIZE,
        preset::TELEMETRY_ACK_SIZE,
        true,
    );
    let plain = |extra| preset::roce(preset::HEADER_SIZE + extra, preset::ACK_SIZE, false);
    match algorithm.as_str() {
        "hpcc" => run(telemetry, hpcc::Hpcc::new(preset::hpcc(line)), burst),
        "powertcp" => run(
            telemetry,
            powertcp::PowerTcp::new(preset::powertcp(line)),
            burst,
        ),
        "theta-powertcp" => run(
            telemetry,
            powertcp::PowerTcp::new(preset::theta_powertcp(line)),
            burst,
        ),
        "timely" => run(
            plain(preset::TIMESTAMP_SIZE),
            timely::Timely::new(preset::timely(line)),
            burst,
        ),
        "dcqcn" => run(plain(0), dcqcn::Dcqcn::new(preset::dcqcn(line)), burst),
        "dctcp" => run(plain(0), dctcp::Dctcp::new(preset::dctcp(line)), burst),
        other => Err(format!("no algorithm {other}").into()),
    }
}
