//! Homa against arithmetic

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::homa::{self, Config, Homa};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::{Flow, Link, LossModel, Network, Queue, Record};
use std::sync::Arc;

const MSS: u32 = 1_442;
const HEADER: u32 = 76;
/// 10 Gb/s and 1 us each way. RTTbytes are ten packets, more than fit a round trip
const LINK: Link = ethernet(10, Duration::from_us(1));

fn config(cutoffs: &[u64], scheduled: u8) -> Config {
    Config {
        mss: MSS,
        header_size: HEADER,
        control_size: 64,
        unscheduled_bytes: 10 * u64::from(MSS),
        rtt_bytes: 10 * u64::from(MSS),
        cutoffs: Arc::from(cutoffs),
        by_bytes_left: false,
        scheduled_classes: scheduled,
        resend_timeout: Some(Duration::from_us(200)),
    }
}

/// messages on one switch, as (at, from, to, bytes), and when each arrived in full
fn run(
    (config, link, hosts): (&Config, Link, usize),
    messages: &[(Time, usize, usize, u64)],
) -> Vec<Option<Time>> {
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let homa = Homa::new(config.clone());
    let queues = vec![Queue::new(u64::MAX); homa.classes()];
    let hosts: Vec<_> = (0..hosts)
        .map(|_| {
            let host = network.host(switch, link, (&queues, &queues), homa.clone(), ());
            host.unwrap()
        })
        .collect();
    for ((at, from, to, size), id) in messages.iter().zip(0..) {
        let dst = hosts[*to];
        let flow = Flow::new(dst, id, *size);
        network.start(*at, hosts[*from], flow).unwrap();
    }
    let (inputs, _) = network.build().unwrap();
    let mut trace = Vec::new();
    let mut run = Both::with_checksum(inputs);
    run.run(Time::from_ps(1_000_000_000_000), &mut trace)
        .unwrap();
    let mut done = vec![None; messages.len()];
    for (time, _, record) in trace {
        if let Record::Transport(homa::Completion { flow, size, .. }) = record {
            assert_eq!(size, messages[flow as usize].3);
            let once = done[flow as usize].replace(time);
            assert_eq!(once, None, "message {flow} arrives once");
        }
    }
    done
}

/// a frame on the wire, and until the next may begin
fn wire(payload: u64) -> Duration {
    LINK.speed.time((payload + u64::from(HEADER)).max(64) + 8)
}

fn slot(payload: u64) -> Duration {
    wire(payload) + LINK.speed.time(12)
}

/// packets of `bytes` in a row over two links. the last may be short, and waits at the switch
/// for the one before it
fn in_a_row(bytes: u64) -> Duration {
    let packets = bytes.div_ceil(MSS.into());
    let last = bytes - (packets - 1) * u64::from(MSS);
    let first = if packets == 1 { last } else { MSS.into() };
    wire(first) + LINK.delay + slot(MSS.into()) * (packets - 1) + wire(last) + LINK.delay
}

#[test]
fn a_message_alone_goes_at_the_rate_of_its_link() {
    // one byte, the padding of a short frame, a part of a packet over, and grants for most
    for size in [1, 200, 1_442, 1_443, 14_420, 14_421, 100_000, 5_000_000] {
        let done = run((&config(&[], 1), LINK, 2), &[(Time::ZERO, 0, 1, size)]);
        assert_eq!(done, [Some(Time::ZERO + in_a_row(size))], "{size} bytes");
    }
}

/// a sender stops after what goes without a grant, and goes on at the rate of its link once the
/// first one is there
#[test]
fn the_first_grant_comes_after_a_round_trip() {
    let packet = u64::from(MSS);
    let config = Config {
        unscheduled_bytes: packet,
        ..config(&[], 1)
    };
    let done = run((&config, LINK, 2), &[(Time::ZERO, 0, 1, 200 * packet)]);
    let grant = (LINK.speed.time(u64::from(config.control_size) + 8) + LINK.delay) * 2;
    let end = in_a_row(packet) + grant + in_a_row(199 * packet);
    assert_eq!(done, [Some(Time::ZERO + end)]);
}

/// RTTbytes end within a packet, which is short then. of all that follow none is
#[test]
fn grants_are_for_whole_packets() {
    let config = Config {
        unscheduled_bytes: 10 * u64::from(MSS) + 700,
        rtt_bytes: 10 * u64::from(MSS) + 700,
        ..config(&[], 1)
    };
    let size = config.rtt_bytes + 500 * u64::from(MSS);
    let done = run((&config, LINK, 2), &[(Time::ZERO, 0, 1, size)]);
    let alone = in_a_row(510 * u64::from(MSS)) + slot(700);
    assert_eq!(done, [Some(Time::ZERO + alone)]);
}

/// of three long messages to one host the shortest goes first, whoever came first, and the
/// link of the receiver never waits
#[test]
fn the_message_with_the_fewest_bytes_left_goes_first() {
    let packets = |count: u64| count * u64::from(MSS);
    let us = |us| Time::ZERO + Duration::from_us(us);
    let messages = [
        (us(0), 1, 0, packets(400)),
        (us(20), 2, 0, packets(100)),
        (us(40), 3, 0, packets(30)),
    ];
    for scheduled in [1, 3] {
        let done = run((&config(&[], scheduled), LINK, 4), &messages);
        let done: Vec<Time> = done.into_iter().flatten().collect();
        assert_eq!(done[0], us(0) + in_a_row(packets(530)), "{scheduled}");
        // the last two wait at most for what was on its way when they came: an RTT of bytes
        // of each message before them, and a packet
        let late = |id: usize, size, before: u64| {
            let alone = messages[id].0 + in_a_row(size);
            assert!(done[id] >= alone);
            assert!(
                done[id] <= alone + slot(MSS.into()) * (10 * before + 1),
                "{id}"
            );
        };
        late(1, packets(130), 1);
        late(2, packets(30), 2);
    }
}

/// one long message to each of two hosts from one sender: with one grant at a time both
/// receivers grant to it, and it serves the shorter first
#[test]
fn a_sender_too_serves_the_fewest_bytes_left() {
    let packets = |count: u64| count * u64::from(MSS);
    let messages = [
        (Time::ZERO, 0, 1, packets(300)),
        (Time::ZERO, 0, 2, packets(200)),
    ];
    let done = run((&config(&[], 1), LINK, 3), &messages);
    // the first packet was on the wire before the second message came
    let second = in_a_row(packets(201));
    assert_eq!(done[1], Some(Time::ZERO + second));
    assert_eq!(done[0], Some(Time::ZERO + in_a_row(packets(500))));
}

/// host 3 grants to the shorter of two messages, whose sender turns to a shorter one still, to
/// host 2. the link to host 3 is idle meanwhile, unless it grants to both
#[test]
fn a_second_grant_keeps_the_link_of_a_receiver_busy() {
    let packets = |count: u64| count * u64::from(MSS);
    let messages = [
        (Time::ZERO, 1, 3, packets(200)),
        (Time::ZERO, 0, 3, packets(100)),
        (Time::ZERO + slot(MSS.into()) * 5, 0, 2, packets(80)),
    ];
    let last = |scheduled| run((&config(&[], scheduled), LINK, 4), &messages)[0].unwrap();
    let busy = Time::ZERO + in_a_row(packets(300));
    assert_eq!(last(2), busy);
    // of the 80 packets elsewhere, 15 of those sent without a grant fill the gap
    assert!(last(1) >= busy + slot(MSS.into()) * (80 - 15));
}

/// a message of one packet goes past seven long ones on their way to the same host
#[test]
fn a_short_message_waits_for_one_packet_at_most() {
    let packets = |count: u64| count * u64::from(MSS);
    let us = |us| Time::ZERO + Duration::from_us(us);
    let mut messages: Vec<_> = (1..8).map(|from| (us(0), from, 0, packets(300))).collect();
    messages.extend((0..50).map(|n| (us(100) + Duration::from_ns(20_123) * n, 8, 0, 100)));
    let done = run((&config(&[1_000], 7), LINK, 9), &messages);
    for (sent, done) in messages.iter().zip(done).skip(7) {
        let took = done.unwrap() - sent.0;
        assert!(took >= in_a_row(100) && took <= in_a_row(100) + slot(MSS.into()));
    }
}

/// one packet in fifty is lost on every link, grants and requests to send again among them
#[test]
fn what_is_lost_is_sent_again() {
    let link = Link {
        loss: LossModel::Bernoulli(u32::MAX / 50),
        ..LINK
    };
    let us = |us| Time::ZERO + Duration::from_us(us);
    let messages: Vec<_> = (0..200)
        .map(|id| (us(7 * id), id as usize % 7, 7, 20_000 + 1_111 * id))
        .collect();
    let done = run((&config(&[30_000, 60_000], 2), link, 8), &messages);
    assert!(done.iter().all(Option::is_some), "{done:?}");
}
