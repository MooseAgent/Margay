//! the buffer that lossless and lossy classes share, against arithmetic: what each class holds
//! under congestion, and which burst goes through, as SONiC has it and as Reverie does

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::program::mmu::{Config, Mmu, Sharing};
use margay::model::{
    Alpha, Classes, Device, Flow, HostId, Link, LossReason, Managed, Network, NodeMap, OpenLoop,
    Queue, QueueDiscipline, Record, Transport, open_loop,
};

/// 800 Gb/s, 2 m
const LINK: Link = ethernet(800, Duration::from_ns(10));
const PACKET: u64 = 1_000;
const PAYLOAD: u64 = 936;
const LOSSY: u8 = 1;
const LOSSLESS: u8 = 2;
/// what the queues share, and beside it the headroom of five ports
const POOL: u64 = 1_000_000;
const HEADROOM: u64 = 50_000;

const SONIC: Sharing = Sharing::Sonic {
    lossy: Alpha::new(4, 5),
};

fn reverie(gamma: f64) -> Sharing {
    let congested = 20_000;
    Sharing::Reverie { gamma, congested }
}

type Shared = Mmu<<OpenLoop as Transport>::Header>;

struct Ran {
    run: Both<Device<OpenLoop, (), Managed<(), Shared>>>,
    nodes: NodeMap,
    /// bytes in the pool, of the lossless class and of the lossy one: the mean of the second
    /// half of the run
    held: [f64; 2],
    dropped: u64,
}

impl Ran {
    fn mmu(&self) -> &Shared {
        let switch = self.run.node(self.nodes.switches[0]).switch();
        switch.unwrap().program().manager()
    }
}

/// host 4 and hosts 0 to 3, which send this many packets to that host, each in its class
fn run(sharing: Sharing, senders: [(u32, u8, u64); 4], until: Time) -> Ran {
    run_on([Queue::new(1 << 40); 3], sharing, senders, until)
}

fn run_on(queues: [Queue; 3], sharing: Sharing, senders: [(u32, u8, u64); 4], until: Time) -> Ran {
    let mmu = Mmu::new(Config {
        size: POOL + 5 * HEADROOM,
        lossless: Classes::of(&[LOSSLESS]),
        lossy: Classes::of(&[LOSSY]),
        headroom: HEADROOM,
        alpha: Alpha::new(1, 1),
        is_unscheduled: |_| false,
        unscheduled_alpha: Alpha::new(1, 1),
        sharing,
        xon_offset: 2 * PACKET,
        xon: PACKET,
    });
    let mut network = Network::with_program(1, Managed::new((), mmu));
    let switch = network.switch(Duration::from_ns(250));
    let classes = senders.map(|(_, class, _)| class);
    for class in classes.into_iter().chain([LOSSY]) {
        let host = OpenLoop::new(open_loop::Config {
            mss: PAYLOAD as u32,
            header_size: 64,
            class,
            spray: false,
        });
        (network.host(switch, LINK, (&queues, &queues), host, ())).unwrap();
    }
    for (id, (to, _, packets)) in (0..).zip(senders) {
        let (dst, size) = (HostId(to), packets * PAYLOAD);
        if packets > 0 {
            let flow = Flow::new(dst, id, size);
            network.start(Time::ZERO, HostId(id), flow).unwrap();
        }
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    let mut held = [0.0; 2];
    let samples = 200;
    for sample in 1..=samples {
        let step = (until - Time::ZERO).as_ps() / samples;
        run.run(Time::from_ps(step * sample), &mut trace).unwrap();
        if sample > samples / 2 {
            let switch = run.node(nodes.switches[0]).switch();
            let mmu = switch.unwrap().program().manager();
            let (used, headroom) = mmu.used();
            held[0] += (used - headroom - mmu.lossy()) as f64 / 100.0;
            held[1] += mmu.lossy() as f64 / 100.0;
        }
    }
    run.run(until, &mut trace).unwrap();
    let lost = |record: &Record<_, _, _>| {
        let Record::Loss(loss) = record else {
            return false;
        };
        loss.reason == LossReason::Program
    };
    let dropped = trace.iter().filter(|(_, _, record)| lost(record)).count() as u64;
    Ran {
        run,
        nodes,
        held,
        dropped,
    }
}

/// a class that has no part of the buffer gets nothing through, though the port it goes to is idle
#[test]
fn a_packet_without_room_is_dropped_at_an_idle_port() {
    let none = Sharing::Sonic {
        lossy: Alpha::new(0, 1),
    };
    let senders = [(4, LOSSY, 10), (0, LOSSY, 0), (0, LOSSY, 0), (0, LOSSY, 0)];
    let ran = run(none, senders, Time::ZERO + Duration::from_us(2));
    assert_eq!((ran.dropped, ran.mmu().used()), (10, (0, 0)));
}

/// hosts 0 and 1 send to host 4 in the lossless class, and hosts 2 and 3 to host 0 in the
/// lossy one, all without end. in SONiC a lossy queue may hold `0.8 - q` of the pool, so 0.4,
/// and two lossless ones `2 (1 - 0.4 - q)`, which is 0.4 too. alone they would hold 2/3. in
/// Reverie each class holds what is free: a third for both, a half alone
#[test]
fn classes_divide_the_pool() {
    let until = Time::ZERO + Duration::from_us(300);
    let lossy = [(0, LOSSY, 99_999); 2];
    let lossless = [(4, LOSSLESS, 99_999); 2];
    let both = [lossless[0], lossless[1], lossy[0], lossy[1]];
    let none = (0, LOSSY, 0);
    let alone = [lossless[0], lossless[1], none, none];
    for (sharing, senders, want, off) in [
        (SONIC, both, [0.4, 0.4], 0.03),
        (SONIC, alone, [2.0 / 3.0, 0.0], 0.03),
        (reverie(0.9), both, [1.0 / 3.0, 1.0 / 3.0], 0.03),
        (reverie(0.9), alone, [0.5, 0.0], 0.05),
    ] {
        let ran = run(sharing, senders, until);
        let held = ran.held.map(|bytes| bytes / POOL as f64);
        for (held, want) in held.iter().zip(want) {
            assert!(
                (held - want).abs() < off,
                "{sharing:?}: {held}, want {want}"
            );
        }
        assert!(ran.mmu().pauses() > 1);
        assert_eq!(ran.dropped > 0, want[1] > 0.0);
    }
}

/// hosts 2 and 3 send a burst to host 0, and hosts 0 and 1 go on sending to host 4. once the
/// queue of the burst has drained it is not congested, and the other holds what is free: half
#[test]
fn a_queue_that_has_drained_is_not_congested() {
    let until = Time::ZERO + Duration::from_us(300);
    let [long, burst] = [(4, LOSSY, 99_999), (0, LOSSY, 500)];
    let ran = run(reverie(0.9), [long, long, burst, burst], until);
    let held = ran.held[1] / POOL as f64;
    assert!((held - 0.5).abs() < 0.03, "{held}");
}

/// two hosts send to one at once, so half of what they send is queued when they end. SONiC
/// stops a lossy queue at 0.4 of the pool, and two lossless ones at 1/3 each. the average of
/// Reverie is far below that when the burst is over
#[test]
fn reverie_lets_a_burst_in() {
    let none = (4, LOSSY, 0);
    let burst = |class, packets| [(4, class, packets), (4, class, packets), none, none];
    for (sharing, stops) in [(SONIC, true), (reverie(0.999), false)] {
        let ran = run(sharing, burst(LOSSY, 600), Time::MAX);
        assert_eq!(ran.dropped > 0, stops, "{sharing:?}");
        let ran = run(sharing, burst(LOSSLESS, 750), Time::MAX);
        assert_eq!(ran.mmu().pauses() > 0, stops, "{sharing:?}");
        assert_eq!(ran.dropped, 0);
        assert_eq!(ran.mmu().used(), (0, 0));
    }
}

/// it keeps account of a queue by the order in which packets came
#[test]
#[should_panic(expected = "first in, first out")]
fn a_queue_by_rank_is_refused() {
    let mut queues = [Queue::new(1 << 40); 3];
    queues[LOSSLESS as usize].discipline = QueueDiscipline::Pfabric;
    let none = (0, LOSSY, 0);
    let until = Time::ZERO + Duration::from_us(10);
    run_on(queues, SONIC, [(4, LOSSLESS, 9), none, none, none], until);
}
