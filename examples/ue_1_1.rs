//! the Ultra Ethernet transport on a fat tree, with uet-htsim's numbers and its
//! connection matrices:
//!   cargo run --release --features mimalloc --example ue_1_1 -- 4 one.cm [seed=1] [gbps=100] [cc=nscc] [spraying=recycle] [evs=64] [ack=16128] [slow=0] [trim=1] [reordering=0] [threads=1]
//!   cargo run --release --features mimalloc --example ue_1_1 -- 4 all-to-all [peers=1] [bytes=1000000] [write=FILE] ...
//! prints when each flow was acknowledged in full, as uet-htsim's htsim_uec does. `cc` is
//! nscc, rccc or both, there -sender_cc_only, -receiver_cc_only and neither, or dctcp, there
//! -sender_cc_only -sender_cc_algo dctcp. `spraying` is
//! oblivious, bitmap or recycle, which is that simulator's `mixed`, or reps. `evs`: how many
//! entropy values a flow has. `ack`: bytes of payload after which a receiver ACKs. `slow`: that
//! many core switches send to the first pod at a quarter of the speed. `trim=0`: switches drop,
//! and queues hold 5 BDP. `reordering`: the reordering window in microseconds, and 0 for none.
//! in an all-to-all each host sends `bytes` to every other, the hosts after it first, and to
//! `peers` of them at a time. `write` puts it into FILE as a connection matrix with triggers,
//! which uet-htsim reads.
//! any number of threads gives the same lines

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::paths::{Spray, Spraying};
use margay::model::presets::uet_htsim_65ea315::{self, DELAY, HEADER_SIZE, MSS};
use margay::model::uet::{
    self, CongestionControl, EarlyLoss, Feedback, NackCause, Nscc, Start, nscc,
};
use margay::model::workload::{Arrival, connection_matrix};
use margay::model::{
    Application, Device, FatTree, Flow, Host, HostId, Link, MarkAt, Marking, Network, Queue,
    Random, Record, Speed, Trimming, Uet,
};
use options::Options;
use std::collections::VecDeque;
use std::convert::Infallible;
use std::error::Error;
use std::fmt::Write;

/// a full packet
const PACKET: u64 = (MSS + HEADER_SIZE) as u64;
/// links of a longest path in a fat tree
const DIAMETER: u64 = 6;

const HOST: [Queue; 2] = [Queue::new(u64::MAX); 2];

/// what uet-htsim calls DCTCP, with cwnd in bytes. it grows by a packet per RTT, and by a third of
/// the bytes of an ACK with ECN-CE it shrinks
#[derive(Clone)]
struct Dctcp(u64);

impl Dctcp {
    fn shrink(&mut self, bytes: u64) {
        self.0 = self.0.saturating_sub(bytes).max(PACKET);
    }
}

impl CongestionControl for Dctcp {
    type Telemetry = ();

    fn window(&self) -> Option<u64> {
        Some(self.0)
    }

    fn start(&mut self, _: &Start) {}

    fn on_ack(&mut self, feedback: &Feedback<()>) {
        match feedback.marked {
            true => self.shrink(feedback.bytes / 3),
            false => self.0 += feedback.bytes * PACKET / self.0,
        }
    }

    fn on_nack(&mut self, feedback: &Feedback<()>, _: NackCause) {
        self.shrink(feedback.bytes);
    }

    fn on_loss(&mut self, _: Time, bytes: u64) {
        self.shrink(bytes);
    }
}

/// starts the flows it is given, and one that waits whenever another has ended
struct Starts {
    waiting: VecDeque<Flow>,
}

impl Application for Starts {
    type Timer = Infallible;
    type Input = Flow;
    type Record = Infallible;

    fn input<H: Host<Starts>>(&mut self, flow: Flow, host: &mut H) {
        host.start(flow);
    }
    fn timer<H: Host<Starts>>(&mut self, timer: Infallible, _: &mut H) {
        match timer {}
    }
    fn sent<H: Host<Starts>>(&mut self, _: Flow, host: &mut H) {
        if let Some(flow) = self.waiting.pop_front() {
            host.start(flow);
        }
    }
}

/// `hosts` hosts send `size` bytes to every other. the flows of each, one after the other
fn all_to_all(hosts: u32, size: u64) -> Vec<Arrival> {
    let to = |src| (1..hosts).map(move |by| (src, (src + by) % hosts));
    let flow = |(src, dst)| Arrival {
        start: Time::ZERO,
        src,
        dst,
        size,
    };
    (0..hosts).flat_map(to).map(flow).collect()
}

/// of the flows of a host the first `peers` start at once, and each that ends starts another
fn matrix_of(hosts: u32, flows: &[Arrival], peers: usize) -> Result<String, std::fmt::Error> {
    let mut text = String::new();
    writeln!(
        text,
        "Nodes {hosts}\nConnections {}\nTriggers {hosts}",
        flows.len()
    )?;
    for (at, flow) in flows.iter().enumerate() {
        let Arrival { src, dst, size, .. } = flow;
        let (id, trigger) = (at + 1, src + 1);
        let start = if at % (hosts as usize - 1) < peers {
            "start 0".into()
        } else {
            format!("trigger {trigger}")
        };
        writeln!(
            text,
            "{src}->{dst} id {id} {start} size {size} send_done_trigger {trigger}"
        )?;
    }
    for trigger in 1..=hosts {
        writeln!(text, "trigger id {trigger} multishot")?;
    }
    Ok(text)
}

/// trimmed, dropped and marked by the switches
fn counted<'a, C: CongestionControl + 'a>(
    nodes: impl Iterator<Item = &'a Device<Uet<C>, Starts>>,
) -> (u64, u64, u64) {
    let ports = nodes
        .filter(|node| node.host().is_none())
        .flat_map(|node| node.ports());
    ports.fold((0, 0, 0), |(trimmed, dropped, marked), port| {
        let counters = port.counters();
        (
            trimmed + counters.trimmed,
            dropped + counters.dropped,
            marked + counters.marked,
        )
    })
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().collect();
    let [_, k, matrix, rest @ ..] = &args[..] else {
        return Err(
            "usage: ue_1_1 <k> <connection matrix or all-to-all> [seed=1] [gbps=100] [cc=nscc] \
                    [spraying=recycle] [evs=64] [ack=16128] [slow=0] [trim=1] \
                    [reordering=0] [threads=1]"
                .into(),
        );
    };
    let names = "seed gbps cc spraying evs ack slow trim reordering threads peers bytes write";
    let options = Options::new(rest, names)?;
    match options.word("cc") {
        None | Some("nscc" | "both") => run(k, matrix, &options, Nscc::new),
        Some("dctcp") => run(k, matrix, &options, |limits| Dctcp(limits.max_wnd)),
        Some("rccc") => run(k, matrix, &options, |_| ()),
        Some(other) => Err(format!("cc={other}: nscc, dctcp, rccc or both").into()),
    }
}

fn run<C: CongestionControl<Telemetry = ()>>(
    k: &str,
    matrix: &str,
    options: &Options,
    congestion: impl FnOnce(nscc::Config) -> C,
) -> Result<(), Box<dyn Error>> {
    let (seed, trim) = (options.number("seed", 1)?, options.number("trim", 1)? != 0);
    let speed = Speed::gbps(options.number("gbps", 100)?);
    let rccc = matches!(options.word("cc"), Some("rccc" | "both"));
    // no preamble or IFG and no switch latency, as there
    let link = Link::new(speed, DELAY);
    // what main_uec.cpp calls network_max_unloaded_rtt: a packet and its ACK over the
    // longest path, serialized at every hop
    let base_rtt = (DELAY * 2 + speed.time(PACKET) + speed.time(HEADER_SIZE.into())) * DIAMETER;
    // in whole packets: the BDP, a queue of 1 BDP with trimming and 5 without, and
    // marking from 0.2 to 0.8 BDP
    let bdp = speed.bytes(base_rtt).div_ceil(PACKET);
    let queue = bdp * if trim { 1 } else { 5 } * PACKET;
    let marking = Marking {
        kmin: (bdp * 2).div_ceil(10) * PACKET,
        kmax: (bdp * 8).div_ceil(10) * PACKET,
        pmax: Marking::ALWAYS,
        at: MarkAt::Dequeue,
        last_hop: !rccc,
    };
    let trimming = trim.then_some(Trimming {
        size: HEADER_SIZE,
        class: 0,
        newest: true,
        last_hop: true,
    });
    let queues = [
        Queue::new(2 * queue),
        Queue {
            marking: Some(marking),
            trimming,
            ..Queue::new(queue)
        },
    ];
    let spraying = match options.word("spraying") {
        None | Some("recycle") => uet_htsim_65ea315::SPRAYING,
        Some("bitmap") => Spraying::Bitmap,
        Some("oblivious") => Spraying::Oblivious,
        Some("reps") => uet_htsim_65ea315::REPS,
        Some(other) => {
            return Err(format!("spraying={other}: oblivious, bitmap, recycle or reps").into());
        }
    };
    let reordering = Duration::from_us(options.number("reordering", 0)?);
    let congestion = congestion(uet_htsim_65ea315::nscc(speed, base_rtt, trim));
    let base = uet_htsim_65ea315::uet(speed, queue);
    let config = uet::Config {
        rccc: rccc.then_some(uet_htsim_65ea315::rccc(speed, base_rtt)),
        ack_gen_trigger: options.number("ack", base.ack_gen_trigger.into())? as u32,
        early_loss: (reordering > Duration::ZERO).then_some(EarlyLoss {
            reordering_window: reordering,
            tail_loss_time: reordering,
        }),
        ..base
    };
    let evs = options.number("evs", uet_htsim_65ea315::EVS.into())? as u16;
    let mut network = Network::new(seed);
    let k: u32 = k.parse()?;
    let hosts = k * k * k / 4;
    // flows of a host that begin at once
    let (flows, peers) = match matrix {
        "all-to-all" => {
            let flows = all_to_all(hosts, options.number("bytes", 1_000_000)?);
            (flows, options.number("peers", 1)? as usize)
        }
        file => (
            connection_matrix(&std::fs::read_to_string(file)?)?,
            usize::MAX,
        ),
    };
    if let Some(file) = options.word("write") {
        std::fs::write(file, matrix_of(hosts, &flows, peers)?)?;
    }
    let (mut first, mut waiting) = (Vec::new(), vec![VecDeque::new(); hosts as usize]);
    let mut begun = vec![0; hosts as usize];
    for (
        id,
        Arrival {
            start,
            src,
            dst,
            size,
        },
    ) in (0..).zip(&flows)
    {
        let dst = HostId(*dst);
        let flow = Flow::new(dst, id, *size);
        begun[*src as usize] += 1;
        if begun[*src as usize] <= peers {
            first.push((*start, HostId(*src), flow));
        } else {
            waiting[*src as usize].push_back(flow);
        }
    }
    let host = |number| {
        let waiting = std::mem::take(&mut waiting[number as usize]);
        let spray = Spray::new(spraying, evs, Random::new(seed, number, 0));
        let transport = Uet::new(config, congestion.clone(), spray);
        (transport, Starts { waiting })
    };
    let tree = FatTree {
        k,
        hosts_per_edge: k / 2,
        latency: Duration::ZERO,
        host_link: link,
        fabric_link: link,
        switch_queues: &queues,
        host_queues: &HOST,
    };
    let tree = tree.build(&mut network, host)?;
    // from the first core switches down to the first pod
    for core in tree.cores.iter().take(options.number("slow", 0)? as usize) {
        network.link_from((*core, 0))?.speed = Speed::per_byte(speed.time(4));
        for queue in network.queues_from((*core, 0))? {
            queue.size /= 4;
            if let Some(marking) = &mut queue.marking {
                (marking.kmin, marking.kmax) = (marking.kmin / 4, marking.kmax / 4);
            }
        }
    }

    for (at, src, flow) in first {
        network.start(at, src, flow)?;
    }

    let (inputs, _) = network.build()?;
    let mut trace = Vec::new();
    let mut run = Parallel::new(inputs, options.number("threads", 1)? as usize);
    run.run(Time::MAX, &mut trace)?;
    let (trimmed, dropped, marked) = counted(run.nodes());
    let mut ended = 0;
    for (time, _, record) in &trace {
        if let Record::Transport(done) = record {
            let Arrival { src, dst, .. } = flows[done.flow as usize];
            let micros = time.as_ps() as f64 / 1e6;
            println!(
                "uet::Flow uet_{src}_{dst} finished at {micros:.3} retransmissions {} trimmed {} \
                 missed {} timeouts {}",
                done.retransmits, done.trimmed, done.missed, done.timeouts
            );
            ended += 1;
        }
    }
    if ended < flows.len() {
        return Err(format!("{ended} of {} flows completed", flows.len()).into());
    }
    println!(
        "flows {} trimmed {trimmed} dropped {dropped} marked {marked} events {}",
        flows.len(),
        run.events()
    );
    Ok(())
}
