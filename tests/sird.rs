//! SIRD against arithmetic, on one switch

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::presets::sird_2025::SIRD;
use margay::model::sird::Config;
use margay::model::{Flow, HostId, Link, LossModel, Network, PortId, Queue, Record, Sird, Speed};

const MSS: u64 = 1_000;
const SPEED: Speed = Speed::gbps(100);
const DELAY: Duration = Duration::from_ns(1_000);
const HOSTS: u32 = 6;
/// of a full packet, and of a REQUEST, a CREDIT or a RESEND
const FULL: Duration = SPEED.time(1_060);
const CONTROL: Duration = SPEED.time(64);

/// a BDP of 53 packets, which an RTT of 4.2 us takes
const CONFIG: Config = Config {
    mss: MSS as u32,
    wire_overhead: 0,
    bdp: 53 * 1_060,
    max_credit: 80 * 1_060,
    unscheduled_threshold: 53 * 1_060,
    sender_threshold: 26 * 1_060,
    min_limits: [5 * 1_060, 2 * 1_060],
    resend_timeout: None,
    ..SIRD
};

const fn us(us: u64) -> Time {
    Time::from_ps(us * 1_000_000)
}

/// from a host through the switch to another
fn crosses(packet: Duration) -> Duration {
    (packet + DELAY) * 2
}

/// a run up to some time
struct Outcome {
    /// of each flow that is complete
    fcts: Vec<Option<Duration>>,
    /// most bytes in the queues from the switch to host 0, looked at every 500 ns
    queued: u64,
    /// share of the link to host 0 that the second half of the run took
    busy: f64,
}

/// flows as (start, from, to, bytes). the link of host 0 loses packets by `loss`, in both
/// directions and from 10 us to 5 ms
fn run(config: Config, loss: LossModel, flows: &[(Time, u32, u32, u64)], until: Time) -> Outcome {
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let queues = [Queue::new(1 << 30); 2];
    let link = Link::new(SPEED, DELAY);
    for _ in 0..HOSTS {
        (network.host(switch, link, (&queues, &queues), Sird::new(config), ())).unwrap();
    }
    let down = PortId::from(network.address(HostId(0), 0).unwrap());
    for port in [down, PortId::from((HostId(0), 0))] {
        network.tx_loss(us(10), port, us(5_000), loss).unwrap();
    }
    for (id, (at, from, to, bytes)) in (0..).zip(flows) {
        let flow = Flow::new(HostId(*to), id, *bytes);
        network.start(*at, HostId(*from), flow).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::new(inputs);
    let half = (until - Time::ZERO).as_ps() / 2;
    let (mut trace, mut queued, mut now) = (Vec::new(), 0, Time::ZERO);
    let mut before = 0;
    while now < until && run.next_event().is_some() {
        now = now + Duration::from_ns(500);
        run.run(now, &mut trace).unwrap();
        let port = run.node(nodes.switches[0]).ports().next().unwrap();
        queued = queued.max(port.queue_length());
        if now.as_ps() <= half {
            before = port.counters().bytes;
        }
    }
    let port = run.node(nodes.switches[0]).ports().next().unwrap();
    let carried = SPEED.time(port.counters().bytes - before);
    let mut fcts = vec![None; flows.len()];
    for (_, _, record) in trace {
        if let Record::Transport(done) = record {
            assert_eq!(fcts[done.flow as usize].replace(done.fct), None);
        }
    }
    Outcome {
        fcts,
        queued,
        busy: carried.as_ps() as f64 / half as f64,
    }
}

/// a message alone. a short one goes at once. one that takes more than a BDP waits for credit,
/// which its receiver gives at the speed of the link
fn alone(packets: u64) -> Duration {
    let data = FULL * (packets - 1) + crosses(FULL);
    match packets {
        ..=53 => data,
        _ => crosses(CONTROL) * 2 + data,
    }
}

#[test]
fn a_message_alone_goes_at_the_speed_of_its_link() {
    for packets in [1, 2, 53, 54, 100, 2_000] {
        let flows = [(us(3), 1, 0, packets * MSS)];
        let done = run(CONFIG, LossModel::None, &flows, us(1_000));
        assert_eq!(done.fcts, [Some(alone(packets))], "{packets} packets");
    }
}

/// whoever came first. a credit that is out goes to the message it was given for
#[test]
fn a_receiver_serves_the_message_with_the_fewest_bytes_missing() {
    let flows = [
        (us(0), 1, 0, 4_000 * MSS),
        (us(20), 2, 0, 1_000 * MSS),
        (us(40), 3, 0, 300 * MSS),
    ];
    let done = run(CONFIG, LossModel::None, &flows, us(1_000));
    let fcts: Vec<Duration> = done.fcts.into_iter().flatten().collect();
    // the 80 packets that had credit by then come first
    let most = |packets| alone(packets) + FULL * 80;
    assert!(fcts[2] >= alone(300) && fcts[2] < most(300));
    assert!(fcts[1] >= alone(1_300) && fcts[1] < most(1_300));
    // the REQUESTs of the others share the link with its data
    assert!(fcts[0] >= alone(5_300) && fcts[0] < alone(5_300) + FULL);
}

/// 5 senders with long messages, all at once: the credit that is out, less what is on its way in an
/// RTT, waits in the queue to the receiver
#[test]
fn what_is_out_bounds_the_queue() {
    let flows: Vec<_> = (1..6).map(|from| (us(0), from, 0, 500 * MSS)).collect();
    for credit in [60, 80, 160] {
        let config = Config {
            max_credit: credit * 1_060,
            ..CONFIG
        };
        let done = run(config, LossModel::None, &flows, us(500));
        let rtt = crosses(CONTROL) + crosses(FULL);
        let room = credit * 1_060 - SPEED.bytes(rtt);
        assert!(done.queued <= room, "{credit} {} of {room}", done.queued);
        let last = done.fcts.into_iter().flatten().max().unwrap();
        // the link of the receiver never waits
        assert!(last < alone(2_500) + FULL * 2, "{credit} {last:?}");
    }
}

/// host 1 has messages for hosts 0, 2 and 3. the longest, for host 0, gets a third of half of its
/// link. without its bit it holds a BDP of credit for that, and host 0 has half a BDP left for
/// its other sender, which gets half of the link of host 0
#[test]
fn a_sender_says_that_it_has_more_credit_than_it_can_use() {
    let size = |packets: u64| packets * MSS;
    let flows = [
        (us(0), 1, 0, size(15_000)),
        (us(0), 1, 2, size(10_000)),
        (us(0), 1, 3, size(10_000)),
        (us(0), 4, 0, size(20_000)),
    ];
    let busy = |sender_threshold| {
        let config = Config {
            sender_threshold,
            ..CONFIG
        };
        run(config, LossModel::None, &flows, us(1_000)).busy
    };
    let (told, untold) = (busy(CONFIG.sender_threshold), busy(u64::MAX));
    assert!(told > 0.99, "{told}");
    // 27 of 53 packets in an RTT, and a sixth of the link
    assert!(untold > 0.67 && untold < 0.72, "{untold}");
}

/// of data, of credit and of what asks for them again. later a message finds all credit there, of
/// which an RTT takes nearly everything
#[test]
fn what_is_lost_is_asked_for_again() {
    let config = Config {
        max_credit: 54 * 1_060,
        resend_timeout: Some(Duration::from_us(50)),
        ..CONFIG
    };
    let mut flows: Vec<_> = (1..6).map(|from| (us(0), from, 0, 500 * MSS)).collect();
    flows.push((us(6_000), 1, 0, 2_000 * MSS));
    let loss = LossModel::Bernoulli(u32::MAX / 50);
    let done = run(config, loss, &flows, us(7_000));
    let fcts: Vec<Duration> = done.fcts.into_iter().flatten().collect();
    assert_eq!(fcts.len(), 6);
    assert!(fcts[..5].iter().max() > Some(&alone(2_600)), "{fcts:?}");
    assert_eq!(fcts[5], alone(2_000));
}

#[test]
#[should_panic(expected = "gain is NaN, and has to be from 0e0 to 1e0")]
fn the_gain_is_a_share() {
    let gain = f64::NAN;
    Sird::new(Config { gain, ..CONFIG });
}
