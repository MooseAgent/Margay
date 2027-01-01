//! a switch program that sends packets on in another class than they came in with. flow control
//! toward the sender goes by the class it knows: with the program and without, the run is the
//! same

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::{
    Asic, Buffer, Cbfc, Classes, CreditLimit, Descriptor, Device, Flow, Link, Network, OpenLoop,
    Pfc, Program, Queue, Record, Speed, Xoff, open_loop,
};
use std::convert::Infallible;

/// 1,000 bytes take 80 ns, and 800
const FAST: Link = Link::new(Speed::gbps(100), Duration::from_us(1));
const SLOW: Link = Link::new(Speed::gbps(10), Duration::from_us(1));
const PACKET: u32 = 1_000;
const PACKETS: u64 = 500;

/// what comes in class `.0` leaves in class `.1`
#[derive(Clone)]
struct Reclassify(u8, u8);

impl<H> Program<H> for Reclassify {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    fn ingress<X: Asic<H, Self>>(&mut self, _: u32, mut packet: Descriptor, asic: &mut X) {
        if packet.class() == self.0 {
            packet.set_class(self.1);
        }
        asic.forward(packet);
    }
}

struct Ran {
    /// when all had arrived
    done: Time,
    /// that stopped the sender
    pauses: u64,
    /// most the switch held
    peak: u64,
}

/// a host sends in class 1 to one with a tenth of its link
fn run(buffer: Buffer, classes: usize, class: u8, leaves: u8) -> Ran {
    let mut network = Network::with_program(1, Reclassify(class, leaves));
    network.buffer(buffer);
    let switch = network.switch(Duration::ZERO);
    let queues = vec![Queue::new(u64::MAX); classes];
    let [from, to] = [FAST, SLOW].map(|link| {
        let host = OpenLoop::new(open_loop::Config {
            mss: PACKET - 64,
            header_size: 64,
            class,
            spray: true,
        });
        (network.host(switch, link, (&queues, &queues), host, ())).unwrap()
    });
    let flow = Flow::new(to, 0, PACKETS * 936);
    network.start(Time::ZERO, from, flow).unwrap();
    let (inputs, nodes) = network.build().unwrap();
    let mut run: Both<Device<OpenLoop, (), Reclassify>> = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace).unwrap();
    let [(done, _, Record::Transport(_))] = trace[..] else {
        panic!("{trace:?}");
    };
    let host = run.node(nodes.hosts[0]).host().unwrap();
    let switch = run.node(nodes.switches[0]).switch().unwrap();
    Ran {
        done,
        pauses: host.port(0).counters().pauses,
        peak: switch.buffer_watermark().unwrap(),
    }
}

/// `limit` packets each, and room for all packets in classes without credits
fn cbfc(classes: &[u8], limit: u32) -> Buffer {
    let cbfc = Cbfc {
        classes: Classes::of(classes),
        credit_size: PACKET,
        overhead: 0,
        limit: CreditLimit::PerClass(limit),
        cf_min_timer: 0,
        cc_msg_timer: Duration::from_us(10),
        latency: Duration::ZERO,
    };
    let all = 2 * u64::from(limit) * classes.len() as u64;
    Buffer {
        cbfc: Some(cbfc),
        watermark: true,
        ..Buffer::new((all + PACKETS) * u64::from(PACKET))
    }
}

/// the credits of class 1 are what the sender waits for
#[test]
fn a_packet_frees_the_credits_that_it_came_with() {
    let same = run(cbfc(&[1, 2], 4), 3, 1, 1);
    let other = run(cbfc(&[1, 2], 4), 3, 1, 2);
    assert_eq!((same.done, same.peak), (other.done, other.peak));
    // into a class without credits they are free at once, and from one there are none to free
    let done = [cbfc(&[1], 4), cbfc(&[2], 4)].map(|buffer| run(buffer, 3, 1, 2).done);
    assert_eq!(done, [same.done; 2]);
}

#[test]
fn every_class_can_have_credits() {
    let last = run(cbfc(&[0, 31], 4), 32, 31, 31);
    assert_eq!(last.done, run(cbfc(&[1, 2], 4), 3, 1, 1).done);
}

/// it is class 1 that the sender has to stop
#[test]
fn a_pause_names_the_class_that_a_packet_came_in_with() {
    let pfc = |classes| Buffer {
        pfc: Some(Pfc {
            classes,
            xoff: Xoff::Bytes(20_000),
            xon_offset: 10_000,
        }),
        watermark: true,
        ..Buffer::new(100_000)
    };
    let same = run(pfc(Classes::of(&[1, 2])), 3, 1, 1);
    let other = run(pfc(Classes::of(&[1, 2])), 3, 1, 2);
    assert!(same.pauses > 1);
    let all = |ran: Ran| (ran.done, ran.pauses, ran.peak);
    assert_eq!(all(same), all(other));
}
