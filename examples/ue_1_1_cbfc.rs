//! PFC and credit-based flow control on cables longer than the buffers were made for (UE 1.1,
//! section 5.2.2):
//!   cargo run --release --features mimalloc --example ue_1_1_cbfc [-- kilobytes headroom]
//! eight hosts on one switch at 800 Gb/s, whose buffer has `kilobytes` for each port. with PFC
//! `headroom` of them are for what comes after a pause. prints, for each length: the share of
//! the link that one sender gets, and the packets dropped of seven senders to one receiver

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::presets::{tomahawk_ultra_bcm78920, ue_1_1};
use margay::model::{
    Buffer, Classes, CreditLimit, Device, Flow, HostId, Loss, LossReason, Network, OpenLoop, Pfc,
    Queue, Record, Xoff, cable, open_loop,
};
use options::numbers;
use std::error::Error;

const PACKET: u32 = 4_160;
const HEADER: u32 = 64;
/// preamble and inter-frame gap
const GAP: u32 = 20;
/// class of the packets
const CLASS: u8 = 1;
const OPEN_LOOP: open_loop::Config = open_loop::Config {
    mss: PACKET - HEADER,
    header_size: HEADER,
    class: CLASS,
    spray: false,
};
const TIME: Duration = Duration::from_ms(5);

/// share of the receiver's link in use from the first half of `TIME` on, and packets dropped
fn run(buffer: Buffer, metres: u64, senders: u32) -> Result<(f64, usize), Box<dyn Error>> {
    let mut network = Network::new(1);
    network.buffer(buffer);
    let switch = network.switch(tomahawk_ultra_bcm78920::LATENCY);
    let queues = [Queue::new(1 << 40); 2];
    let link = ethernet(800, cable(metres));
    for _ in 0..8 {
        let host = OpenLoop::new(OPEN_LOOP);
        network.host(switch, link, (&queues, &queues), host, ())?;
    }
    for from in 1..=senders {
        let (dst, id, size) = (HostId(0), 0, 1 << 40);
        network.start(Time::ZERO, HostId(from), Flow::new(dst, id, size))?;
    }
    let (inputs, nodes) = network.build()?;
    let mut run = Parallel::new(inputs, 1);
    let mut trace = Vec::new();
    let mut sent = |until, run: &mut Parallel<Device<OpenLoop>>| -> Result<u64, Box<dyn Error>> {
        run.run(Time::ZERO + until, &mut trace)?;
        Ok(run.node(nodes.switches[0]).port(0).counters().packets)
    };
    let half = Duration::from_ps(TIME.as_ps() / 2);
    let (before, after) = (sent(half, &mut run)?, sent(TIME, &mut run)?);
    let slot = link.speed.time((PACKET + GAP).into());
    let share = (after - before) as f64 * slot.as_ps() as f64 / half.as_ps() as f64;
    let dropped = |(_, _, record): &(_, _, _)| {
        matches!(
            record,
            Record::Loss(Loss {
                reason: LossReason::QueueFull,
                ..
            })
        )
    };
    Ok((share, trace.iter().filter(|entry| dropped(entry)).count()))
}

fn main() -> Result<(), Box<dyn Error>> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [each, headroom] = numbers(&words, [256, 144])?.map(|kilobytes| kilobytes * 1_000);
    let pfc = Buffer {
        pfc: Some(Pfc {
            classes: Classes::of(&[CLASS]),
            xoff: Xoff::Bytes(
                each.checked_sub(headroom)
                    .ok_or("no room but the headroom")?,
            ),
            xon_offset: 2 * u64::from(PACKET),
        }),
        ..Buffer::new(8 * each)
    };
    let mut credits = ue_1_1::cbfc(Classes::of(&[CLASS]), 256, CreditLimit::PerClass(0));
    credits.limit = CreditLimit::PerClass((each / u64::from(credits.credit_size)) as u32);
    let cbfc = Buffer {
        cbfc: Some(credits),
        ..Buffer::new(8 * each)
    };
    println!("meters  PFC, 1 sender  drops at 7:1  CBFC, 1 sender  drops at 7:1");
    for metres in [2, 50, 100, 150, 200, 300, 500] {
        let [one, other] = [pfc, cbfc].map(|buffer| {
            let alone = run(buffer, metres, 1).map(|(share, _)| 100.0 * share);
            alone.and_then(|share| Ok((share, run(buffer, metres, 7)?.1)))
        });
        let ((pfc, pfc_dropped), (cbfc, cbfc_dropped)) = (one?, other?);
        println!("{metres:>6}  {pfc:>12.1}%  {pfc_dropped:>12}  {cbfc:>13.1}%  {cbfc_dropped:>12}");
    }
    Ok(())
}
