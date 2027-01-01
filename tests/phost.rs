//! pHost and Fastpass against arithmetic, on one switch

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::presets::phost_2015;
use margay::model::{
    Fastpass, Flow, HostId, Link, LossModel, Network, Phost, Queue, Record, Speed, Transport,
    fastpass, phost,
};
use std::fmt::Debug;

const MSS: u64 = 1_460;
const SPEED: Speed = Speed::gbps(10);
const DELAY: Duration = Duration::from_ns(200);
/// the last is the arbiter of Fastpass
const HOSTS: u32 = 6;

/// of a full packet, and of an RTS, a token, an ACK, a request or an allocation
const FULL: Duration = SPEED.time(1_500);
const CONTROL: Duration = SPEED.time(40);

const fn us(us: u64) -> Time {
    Time::from_ps(us * 1_000_000)
}

/// from a host through the switch to another
fn crosses(packet: Duration) -> Duration {
    (packet + DELAY) * 2
}

/// flows as (start, from, to, packets)
type Flows<'a> = &'a [(Time, u32, u32, u64)];

/// the FCT of each flow, and how many packets the switch dropped. its queue to a host holds
/// `room` bytes of data, and its link to host 0 loses packets by `loss`
fn run<T>(
    (transport, fct): (impl Fn(u32) -> T, impl Fn(T::Record) -> (u32, Duration)),
    (room, loss): (u64, LossModel),
    flows: Flows,
) -> (Vec<Duration>, u64)
where
    T: Transport + Clone,
    T: Transport<Record: Copy + PartialEq + Debug>,
{
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let queues = [Queue::new(1 << 30), Queue::new(room), Queue::new(room)];
    let own = [Queue::new(1 << 30); 3];
    let link = Link::new(SPEED, DELAY);
    for number in 0..HOSTS {
        (network.host(switch, link, (&queues, &own), transport(number), ())).unwrap();
    }
    let first = network.address(HostId(0), 0).unwrap();
    network.link_from(first).unwrap().loss = loss;
    for (id, (at, from, to, packets)) in (0..).zip(flows) {
        let (dst, size) = (HostId(*to), packets * MSS);
        (network.start(*at, HostId(*from), Flow::new(dst, id, size))).unwrap();
    }
    let (inputs, _) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(us(1_000_000), &mut trace).unwrap();
    assert_eq!(run.next_event(), None);
    let mut fcts = vec![None; flows.len()];
    for (_, _, record) in trace {
        if let Record::Transport(done) = record {
            let (flow, fct) = fct(done);
            assert_eq!(fcts[flow as usize].replace(fct), None);
        }
    }
    let ports = run.nodes().flat_map(|node| node.ports());
    let dropped = ports.map(|port| port.counters().dropped).sum();
    (fcts.into_iter().flatten().collect(), dropped)
}

fn phost(room: u64, flows: Flows) -> (Vec<Duration>, u64) {
    let host = Phost::new(phost_2015::phost(SPEED));
    let fct = |done: phost::Completion| (done.flow, done.fct);
    run((|_| host.clone(), fct), (room, LossModel::None), flows)
}

fn fastpass(loss: LossModel, flows: Flows) -> Vec<Duration> {
    let config = phost_2015::fastpass(SPEED);
    let host = |number| match number {
        0..5 => Fastpass::endpoint(config, HostId(5)),
        _ => Fastpass::arbiter(config),
    };
    let fct = |done: fastpass::Completion| (done.flow, done.fct);
    run((host, fct), (1 << 30, loss), flows).0
}

/// a flow alone. up to 8 packets go at once, behind the RTS. each of a longer flow needs a
/// token, and the first token is sent when the RTS comes
fn alone(packets: u64) -> Duration {
    let (rts, token, ack) = (CONTROL, crosses(CONTROL), crosses(CONTROL));
    let data = FULL * (packets - 1) + crosses(FULL);
    if packets <= 8 {
        rts + data + ack
    } else {
        crosses(rts) + token + data + ack
    }
}

#[test]
fn a_flow_alone_goes_at_the_rate_of_its_link() {
    for packets in [1, 2, 8, 9, 10, 100, 5_000] {
        let (fcts, _) = phost(1 << 30, &[(us(3), 1, 0, packets)]);
        assert_eq!(fcts, [alone(packets)], "{packets} packets");
    }
}

/// tokens go to the flow with the fewest packets left, whoever came first, and the link of the
/// receiver never waits. the RTSs of the later two take a little of its time
#[test]
fn a_receiver_serves_the_flow_with_the_fewest_packets_left() {
    let flows = [(us(0), 1, 0, 400), (us(20), 2, 0, 100), (us(40), 3, 0, 30)];
    let (fcts, _) = phost(1 << 30, &flows);
    assert_eq!(fcts[0], alone(530) + CONTROL * 2);
    // the packet time of a token has begun when its RTS comes
    assert!(fcts[2] >= alone(30) && fcts[2] < alone(30) + FULL);
    assert!(fcts[1] > alone(130) && fcts[1] < alone(130) + FULL * 2);
}

/// a sender has tokens for both flows, and uses those for the shorter. the tokens for the
/// longer expire before its turn, so its receiver sends one, and no more, every 25 packet times.
/// the first of them after the shorter flow has ended is used, and 25 packet times later the
/// receiver sends more
#[test]
fn a_token_not_used_in_time_expires() {
    let flows = [(us(0), 0, 1, 100), (us(0), 0, 2, 300)];
    let (fcts, _) = phost(1 << 30, &flows);
    // the first two tokens come together
    assert_eq!(fcts[0], alone(100));
    let least = alone(100) + FULL * 299;
    assert!(fcts[1] > least + FULL * 25 && fcts[1] < least + FULL * 50);
}

/// 4 senders of 8 packets each begin at once, and the queue to the receiver holds 4
#[test]
fn packets_that_were_dropped_get_a_second_token() {
    let flows: Vec<_> = (1..5).map(|from| (us(0), from, 0, 8)).collect();
    let (fcts, dropped) = phost(6_000, &flows);
    assert!(dropped > 8, "{dropped}");
    // 16 packet times without one, and one for each packet that is missing
    let most = FULL * (16 + 32) + crosses(CONTROL) * 3 + crosses(FULL);
    assert!(fcts.iter().all(|fct| *fct < most));
    assert_eq!(fcts.len(), 4);
}

/// of a packet in Fastpass, half of a sixteenth longer than the packet
const TIMESLOT: Duration = Duration::from_ns(1_275);

/// the first epoch that begins after the request has come
fn allocated(start: Time) -> Time {
    let request = start + crosses(CONTROL) - Time::ZERO;
    let epoch = TIMESLOT * 8;
    Time::ZERO + epoch * (request.as_ps() / epoch.as_ps() + 1)
}

/// the last of `packets` in a row, when the first is in the first timeslot of an epoch
fn after_allocation(packets: u64) -> Duration {
    crosses(CONTROL) + TIMESLOT * (packets - 1) + crosses(FULL) + crosses(CONTROL)
}

#[test]
fn a_flow_waits_for_its_first_epoch() {
    for (start, packets) in [(us(0), 1), (us(3), 8), (us(10), 9), (us(100), 1_000)] {
        let fcts = fastpass(LossModel::None, &[(start, 1, 0, packets)]);
        let done = allocated(start) + after_allocation(packets);
        assert_eq!(fcts, [done - start], "{packets} packets");
    }
}

/// a request that comes as an epoch begins is one of that epoch, and begins no other beside it
#[test]
fn a_request_at_the_begin_of_an_epoch_is_in_time() {
    let epoch = TIMESLOT * 8;
    let start = Time::ZERO + (epoch * 5 - crosses(CONTROL));
    let fcts = fastpass(LossModel::None, &[(us(0), 1, 0, 100), (start, 2, 3, 1)]);
    let long = allocated(us(0)) + after_allocation(100) - Time::ZERO;
    // its allocation leaves the arbiter behind that of the first flow
    let short = crosses(CONTROL) + CONTROL + after_allocation(1);
    assert_eq!(fcts, [long, short]);
}

/// senders with one receiver share its timeslots, and no queue forms
#[test]
fn a_timeslot_is_for_one_sender_and_one_receiver() {
    let start = us(0);
    let flows: Vec<_> = (1..5).map(|from| (start, from, 0, 100)).collect();
    let mut fcts = fastpass(LossModel::None, &flows);
    fcts.sort();
    // four take turns, since each packet makes a flow the one with the fewest left
    let last = allocated(start) + after_allocation(400);
    assert_eq!(fcts[3], last - start);
    // a sender with flows to two receivers, and one of them has another sender
    let flows = [(start, 1, 0, 50), (start, 1, 2, 50), (start, 3, 2, 50)];
    let fcts = fastpass(LossModel::None, &flows);
    let both = allocated(start) + after_allocation(100);
    assert!(fcts.iter().all(|fct| *fct <= both - start));
}

#[test]
fn a_sender_asks_again_for_packets_without_an_ack() {
    let tenth = LossModel::Bernoulli(u32::MAX / 10);
    let start = us(0);
    let fcts = fastpass(tenth, &[(start, 1, 0, 1_000)]);
    let least = allocated(start) + after_allocation(1_100) - start;
    // each round finds a tenth of the last one missing, and takes three epochs more
    assert!(fcts[0] > least && fcts[0] < least + TIMESLOT * (8 * 3 * 8));
}
