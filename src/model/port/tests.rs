use super::super::packet::{Address, SwitchId};
use super::*;
use crate::kernel::Store;
use crate::model::presets::ieee_802_3dj_2026::ethernet;
use crate::model::{Packet, Rate};
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// what a port sent, by the numbers of the packets, and how many it dropped
#[derive(Default)]
struct Log {
    numbers: Store<u32>,
    sent: Vec<u32>,
    dropped: u64,
    dues: Vec<Time>,
}

impl Wire for Log {
    type Shim = ();

    fn send(&mut self, _: (Time, Duration), _: OutEdge, _: &Frame, number: Option<Slot>) {
        if let Some(number) = number {
            self.sent.push(self.numbers.take(number));
        }
    }

    fn due(&mut self, at: Time, _: u32) {
        self.dues.push(at);
    }

    fn lost(&mut self, _: Time, _: impl Fn() -> Loss) {
        self.dropped += 1;
    }

    fn free(&mut self, number: Slot) {
        self.numbers.take(number);
    }
}

fn enqueue(port: &mut Port, now: Time, packet: Packet<u32>, log: &mut Log) -> Admission {
    let (mut packet, number) = packet.split();
    let headers = log.numbers.put(number);
    port.admit(
        now,
        packet.class(),
        (&mut packet, headers),
        |_, _| u64::MAX,
        log,
    )
}

/// packet `number` of the flow `entropy`
fn packet(entropy: u32, rank: u32, number: u32) -> Packet<u32> {
    let here = Address::new(SwitchId(0), 0);
    Packet {
        entropy,
        rank,
        ..Packet::new(here, here, 1_000, number)
    }
}

fn made(link: Link, queues: &[Queue]) -> Port {
    Port::new(
        0,
        Arc::new(Profile::new(link, queues)),
        Random::new(0, 0, 0),
    )
}

/// 1 ns a byte, no preamble, no gap
fn port(size: u64) -> Port {
    let link = Link::new(Speed::gbps(8), Duration::from_ns(1));
    let queue = Queue {
        discipline: QueueDiscipline::Pfabric,
        ..Queue::new(size)
    };
    made(link, &[queue])
}

/// flow 1 has 5 packets left and flow 2 has 3: the queue serves flow 2 first. a flow whose
/// later packet has the least rank sends its earlier one first
#[test]
fn a_queue_by_rank_serves_the_flow_of_least_rank_in_order() {
    let (mut port, mut log) = (port(1 << 20), Log::default());
    for (entropy, rank, number) in [(9, 9, 0), (1, 5, 1), (1, 4, 2), (2, 3, 3), (2, 2, 4)] {
        enqueue(
            &mut port,
            Time::ZERO,
            packet(entropy, rank, number),
            &mut log,
        );
    }
    for step in 1..=5 {
        port.tx_done(Time::ZERO + Duration::from_us(step), &mut log);
    }
    assert_eq!(log.sent, [0, 3, 4, 1, 2]);
}

/// two packets fit. a third drops the greater rank, itself if that is its own
#[test]
fn a_full_queue_by_rank_drops_the_greatest_rank() {
    let (mut port, mut log) = (port(3_000), Log::default());
    enqueue(&mut port, Time::ZERO, packet(0, 0, 0), &mut log);
    for (rank, number, admission) in [
        (7, 1, Admission::Accepted),
        (5, 2, Admission::Accepted),
        (6, 3, Admission::Accepted),
        (6, 4, Admission::Dropped),
        (1, 5, Admission::Accepted),
    ] {
        let packet = packet(number, rank, number);
        assert_eq!(enqueue(&mut port, Time::ZERO, packet, &mut log), admission);
    }
    for step in 1..=3 {
        port.tx_done(Time::ZERO + Duration::from_us(step), &mut log);
    }
    assert_eq!((log.sent, log.dropped), (vec![0, 5, 2], 3));
}

/// a control frame goes ahead of what is queued and moves it back by its own length. a
/// paused class waits, and the other goes on
#[test]
fn a_control_frame_overtakes_and_a_paused_class_waits() {
    let (mut port, mut log) = (port(1 << 20), Log::default());
    let us = |us| Time::ZERO + Duration::from_us(us);
    enqueue(&mut port, us(0), packet(0, 0, 0), &mut log);
    enqueue(&mut port, us(0), packet(0, 0, 1), &mut log);
    let pause = Control::Pause {
        class: 0,
        paused: true,
    };
    port.control(us(0), pause, None, &mut log);
    assert_eq!(log.dues, [us(1), us(1) + Duration::from_ns(64)]);
    assert!(!port.tx_done(us(1), &mut log));
    port.pause(us(1), HeldBy::FarEnd, (0, true), &mut log);
    // nothing may go, so the port is not due any more
    assert!(!port.tx_done(us(1) + Duration::from_ns(64), &mut log));
    assert_eq!(log.sent, [0]);
    enqueue(&mut port, us(2), packet(0, 0, 2), &mut log);
    assert_eq!((log.sent.len(), port.queue_length()), (1, 2_000));
    port.pause(us(3), HeldBy::FarEnd, (0, false), &mut log);
    assert!(port.tx_done(us(4), &mut log));
    assert_eq!(log.sent, [0, 1, 2]);
    assert_eq!(port.counters().pauses, 1);
}

/// the queue of a paused class has room for one packet, and what is cut goes to another class
/// a class that several hold goes on once the last lets it go
#[test]
fn a_class_goes_on_once_nobody_holds_it() {
    let (mut port, mut log) = (port(1 << 20), Log::default());
    let us = |us| Time::ZERO + Duration::from_us(us);
    let by = [HeldBy::FarEnd, HeldBy::Program, HeldBy::Credits];
    for by in by {
        port.pause(us(1), by, (0, true), &mut log);
    }
    enqueue(&mut port, us(2), packet(0, 0, 7), &mut log);
    for (at, by) in (3..).zip(by) {
        assert!(port.is_paused(0) && log.sent.is_empty());
        port.pause(us(at), by, (0, false), &mut log);
    }
    assert!(!port.is_paused(0));
    assert_eq!(log.sent, [7]);
    // the counter is for PFC
    assert_eq!(port.counters().pauses, 1);
}

#[test]
fn a_trimmed_packet_does_not_wait_for_the_class_it_came_in() {
    let trimming = Some(Trimming {
        bytes: 64,
        class: 0,
        newest: false,
        last_hop: false,
    });
    let data = Queue {
        trimming,
        ..Queue::new(1_000)
    };
    let link = Link::new(Speed::gbps(8), Duration::from_ns(1));
    let (mut port, mut log) = (made(link, &[Queue::new(1_000), data]), Log::default());
    port.pause(Time::ZERO, HeldBy::FarEnd, (1, true), &mut log);
    let admissions = [0, 1].map(|number| {
        let packet = numbered(number, 1, 1_000);
        enqueue(&mut port, Time::ZERO, packet, &mut log)
    });
    assert_eq!(admissions, [Admission::Accepted, Admission::Trimmed]);
    assert_eq!((log.sent, port.queue_length()), (vec![1], 1_000));
}

/// a pause ends while a packet of another class is on the wire: what waited goes next, and
/// not whatever comes in once the port is free
#[test]
fn a_class_goes_on_after_the_packet_of_another() {
    let link = Link::new(Speed::gbps(8), Duration::from_ns(1));
    let mut port = made(link, &[Queue::new(1 << 20); 2]);
    let mut log = Log::default();
    let ns = |ns| Time::ZERO + Duration::from_ns(ns);
    let data = Packet {
        class: 1,
        ..packet(0, 0, 0)
    };
    port.pause(ns(0), HeldBy::FarEnd, (1, true), &mut log);
    enqueue(&mut port, ns(0), data, &mut log);
    enqueue(&mut port, ns(0), packet(0, 0, 1), &mut log);
    assert_eq!((log.sent.len(), log.dues.len()), (1, 0));
    port.pause(ns(400), HeldBy::FarEnd, (1, false), &mut log);
    assert_eq!(log.dues, [ns(1_000)]);
    assert!(port.tx_done(ns(1_000), &mut log));
    assert_eq!(log.sent, [1, 0]);
}

/// class 0 behind a bucket, class 1 without, and pauses of both. against a port and a bucket
/// kept here, nanosecond by nanosecond
#[test]
fn a_shaper_holds_a_class_back_and_nothing_else() {
    let mut dice = Random::new(1, 0, 0);
    let ns = |ns| Time::ZERO + Duration::from_ns(ns);
    for burst in [92, 168, 1_000] {
        let link = Link::new(Speed::gbps(8), Duration::from_ns(1));
        // a byte takes 1 ns on the link and 20 ns in the bucket
        let shaped = Queue {
            shaper: Some(Shaper {
                rate: Rate::mbps(400),
                burst,
            }),
            ..Queue::new(1 << 20)
        };
        let queues = [shaped, Queue::new(1 << 20)];
        let mut port = made(link, &queues);
        let mut log = Log::default();
        let mut timers: Vec<u64> = Vec::new();
        // what has come and not left, by class: bytes. and tokens, in twentieths
        let mut waiting = [VecDeque::new(), VecDeque::new()];
        let (mut tokens, mut free_at) = (20 * u64::from(burst), 0);
        let mut paused = [false; 2];
        for now in 0..200_000 {
            assert_eq!([0, 1].map(|class| port.is_paused(class)), paused);
            let mut due = timers.iter().filter(|timer| **timer == now).count();
            timers.retain(|timer| *timer > now);
            let comes = dice.below(if now % 50_000 < 25_000 { 900 } else { 2_500 }) == 0;
            if comes {
                let class = dice.below(2) as u8;
                let bytes = if class == 0 {
                    76 + dice.below(17) as u32
                } else {
                    1_000
                };
                waiting[usize::from(class)].push_back(bytes);
                let packet = Packet {
                    class,
                    bytes,
                    ..packet(0, 0, u32::from(class) << 16 | bytes)
                };
                enqueue(&mut port, ns(now), packet, &mut log);
            }
            if dice.below(10_000) == 0 {
                let class = dice.below(2) as usize;
                paused[class] = !paused[class];
                port.pause(
                    ns(now),
                    HeldBy::FarEnd,
                    (class as u8, paused[class]),
                    &mut log,
                );
            }
            while due > 0 {
                due -= 1;
                port.tx_done(ns(now), &mut log);
            }
            timers.extend(log.dues.drain(..).map(|at| at.as_ps() / 1_000));
            tokens = (tokens + 1).min(20 * u64::from(burst));
            let may = |class: usize| {
                let bytes = waiting[class].front().copied().filter(|_| !paused[class])?;
                (class == 1 || 20 * u64::from(bytes) <= tokens).then_some(bytes)
            };
            let next = (0..2).find_map(|class| Some((class, may(class)?)));
            let next = next.filter(|_| now >= free_at);
            let sent = log.sent.pop();
            assert!(log.sent.is_empty());
            assert_eq!(
                sent,
                next.map(|(class, bytes)| (class as u32) << 16 | bytes)
            );
            if let Some((class, bytes)) = next {
                waiting[class].pop_front();
                free_at = now + u64::from(bytes);
                tokens -= if class == 0 { 20 * u64::from(bytes) } else { 0 };
            }
        }
        assert!(port.counters().packets > 100);
    }
}

/// 800 Gb/s
const LINK: Link = ethernet(800, Duration::from_ns(10));
const ROOM: Queue = Queue::new(1 << 40);

/// added to the number of a packet that arrives trimmed, or with CE
const TRIMMED: u32 = 1_000;
const TRIMMED_LAST_HOP: u32 = 2_000;
const MARKED: u32 = 4_000;
/// and to that of one that a cut cable or a fault loses
const LOST: u32 = 8_000;

/// the far end of a link, which writes down each packet as its last bit comes, and when the port
/// is due
#[derive(Default)]
struct Far {
    numbers: Store<u32>,
    arrived: Vec<(u64, u32)>,
    dropped: Vec<(u64, u32)>,
    dues: BinaryHeap<Reverse<Time>>,
}

impl Wire for Far {
    type Shim = ();

    fn send(
        &mut self,
        (now, delay): (Time, Duration),
        _: OutEdge,
        frame: &Frame,
        number: Option<Slot>,
    ) {
        let (Frame::Packet(packet), Some(number)) = (frame, number) else {
            return;
        };
        let trimmed = match packet.trim() {
            Trim::Never | Trim::Trimmable => 0,
            Trim::Trimmed => TRIMMED,
            Trim::TrimmedLastHop => TRIMMED_LAST_HOP,
        };
        let marked = if packet.ecn() == Ecn::Ce { MARKED } else { 0 };
        let number = self.numbers.take(number) + trimmed + marked;
        self.arrived.push(((now + delay).as_ps(), number));
    }

    fn due(&mut self, at: Time, _: u32) {
        self.dues.push(Reverse(at));
    }

    fn lost(&mut self, now: Time, loss: impl Fn() -> Loss) {
        let Loss { reason, src, .. } = loss();
        let lost = match reason {
            LossReason::QueueFull | LossReason::LinkDown => 0,
            LossReason::CableCut | LossReason::Silent => LOST,
            _ => return,
        };
        self.dropped.push((now.as_ps(), src.port() + lost));
    }

    fn free(&mut self, number: Slot) {
        self.numbers.take(number);
    }
}

/// given to a port
#[derive(Clone, Copy)]
enum Told {
    Send(Packet<u32>),
    Down(Outage),
    Cut(Time),
    LinkLoses(Time, PacketLoss),
    SwitchLoses(Time, PacketLoss),
}

impl Port {
    fn is_told(&mut self, now: Time, told: Told, far: &mut Far) {
        match told {
            Told::Send(packet) => {
                let (mut packet, number) = packet.split();
                let headers = far.numbers.put(number);
                if self.is_lost_on_its_way(now, &packet, headers, far) {
                    return;
                }
                self.admit(
                    now,
                    packet.class(),
                    (&mut packet, headers),
                    |_, _| u64::MAX,
                    far,
                );
            }
            Told::Down(outage) => {
                self.link_down(now, outage, far);
            }
            Told::Cut(until) => self.begin_cut(now, until),
            Told::LinkLoses(until, loss) => self.begin_link_loss(until, loss),
            Told::SwitchLoses(until, loss) => self.begin_switch_loss(until, loss),
        }
    }
}

/// runs a port alone: at the times of `Wire::due`, and by `Port::due` once something comes for
/// it. at any time what it is given comes before what it does
fn alone(port: Port, given: &[(Time, Told)]) -> Far {
    let (mut timed, mut far) = (port.clone(), Far::default());
    let mut left = given.iter().peekable();
    loop {
        let due = far.dues.peek().map(|due| due.0);
        let first = |given: &&(Time, Told)| due.is_none_or(|due| given.0 <= due);
        if let Some((at, told)) = left.next_if(first) {
            timed.is_told(*at, *told, &mut far);
        } else if let Some(at) = due {
            far.dues.pop();
            timed.tx_done(at, &mut far);
        } else {
            break;
        }
    }
    let was_plain = port.is_plain();
    let (mut served, mut same) = (port, Far::default());
    for (at, told) in given {
        served.catch_up(*at, &mut same);
        served.is_told(*at, *told, &mut same);
    }
    served.catch_up(Time::MAX, &mut same);
    assert!((&far.arrived, &far.dropped) == (&same.arrived, &same.dropped));
    assert!(far.numbers.is_empty() && same.numbers.is_empty());
    // with the first packet after all that it was told
    let sent = Told::Send(numbered(0, 0, 100));
    served.is_told(Time::from_ps(1 << 50), sent, &mut same);
    assert_eq!(served.is_plain(), was_plain);
    far
}

impl Port {
    /// sends all that is due before `time`
    fn catch_up(&mut self, time: Time, far: &mut Far) {
        while self.due() < time {
            self.tx_done(self.due(), far);
        }
    }
}

/// packet `number`, which says so in its source too
fn numbered(number: u32, class: u8, bytes: u32) -> Packet<u32> {
    let from = Address::new(SwitchId(0), number);
    Packet {
        src: from,
        bytes,
        class,
        ecn: Ecn::Ect,
        trim: Trim::Trimmable,
        ..packet(0, 0, number)
    }
}

/// what a port did: the packets whose last bit reached the far end and the packets it
/// dropped, each with its time and its number
#[derive(PartialEq, Debug)]
struct Seen {
    arrived: Vec<(u64, u32)>,
    dropped: Vec<(u64, u32)>,
}

/// a packet given to the port
struct Given {
    at: u64,
    bytes: u32,
}

/// a word about the link: down until then, or up
struct Word {
    at: u64,
    until: u64,
    /// none: the cable is cut
    packets: Option<WhileDown>,
}

impl Word {
    fn outage(&self) -> Outage {
        let until = Time::from_ps(self.until);
        match self.packets {
            Some(packets) => Outage::Disabled { until, packets },
            None => Outage::CableCut { until },
        }
    }
}

/// packets at even times, a few thousand bytes of them waiting at the busiest, and words at
/// odd times: up at once, down for about a packet, or down for a hundred. one in five is a cut
fn schedule(seed: u64) -> (Vec<Given>, Vec<Word>) {
    let (mut dice, mut at) = (Random::new(seed, 0, 1), 0);
    let given = (0..400).map(|_| {
        at += 2 * dice.below(10_000);
        let bytes = 64 + dice.below(1_437) as u32;
        Given { at, bytes }
    });
    let given: Vec<Given> = given.collect();
    let mut at = 1;
    let words = (0..80).map(|_| {
        at += 2 + 2 * dice.below(50_000);
        let until = at + [0, dice.below(20_000), dice.below(1_000_000)][dice.below(3) as usize];
        let packets = match dice.below(5) {
            0 | 1 => Some(WhileDown::Hold),
            2 | 3 => Some(WhileDown::Drop),
            _ => None,
        };
        Word { at, until, packets }
    });
    (given, words.collect())
}

/// what becomes of a packet that comes at `time`: it is lost while any cut lasts, or else as
/// the last word before that is no cut has it. none: the link is up
fn state(words: &[Word], time: u64) -> Option<WhileDown> {
    let said = || words.iter().take_while(|word| word.at <= time);
    if said().any(|word| word.packets.is_none() && time < word.until) {
        return Some(WhileDown::Drop);
    }
    let last = said().filter(|word| word.packets.is_some()).last()?;
    last.packets.filter(|_| time < last.until)
}

/// the first moment from `time` on at which the link is up. a word counts from its own
/// moment, where it comes before the port's timer
fn up_from(words: &[Word], time: u64) -> u64 {
    let changes = words.iter().flat_map(|word| [word.at, word.until]);
    let mut changes: Vec<u64> = changes.filter(|at| *at > time).chain([time]).collect();
    changes.sort_unstable();
    let is_up = |at: &u64| state(words, *at).is_none();
    changes
        .into_iter()
        .find(is_up)
        .expect("no outage is for good")
}

/// an outage that drops takes the packets that wait as it begins, and those given while it
/// lasts. the others leave in the order given, each at the first moment the link is up once it
/// is given and the packet before it has left
fn expected(given: &[Given], words: &[Word]) -> Seen {
    let (mut arrived, mut dropped, mut free) = (Vec::new(), Vec::new(), 0);
    for (number, packet) in (0..).zip(given) {
        let sent = up_from(words, packet.at.max(free));
        let takes = |word: &&Word| word.packets != Some(WhileDown::Hold) && word.at < word.until;
        let while_it_waits = |word: &&Word| packet.at < word.at && word.at <= sent;
        let taken = match state(words, packet.at) {
            Some(WhileDown::Drop) => Some(packet.at),
            _ => (words.iter().filter(takes).find(while_it_waits)).map(|word| word.at),
        };
        if let Some(at) = taken {
            dropped.push((at, number));
            continue;
        }
        let last_bit = sent + 10 * u64::from(8 + packet.bytes);
        free = last_bit + 10 * 12;
        arrived.push((last_bit + 10_000, number));
    }
    dropped.sort_unstable();
    Seen { arrived, dropped }
}

fn run(given: &[Given], words: &[Word]) -> Seen {
    let packets = (0..).zip(given).map(|(number, packet)| {
        let told = Told::Send(numbered(number, 0, packet.bytes));
        (Time::from_ps(packet.at), told)
    });
    let words = words.iter().map(|word| {
        let told = Told::Down(word.outage());
        (Time::from_ps(word.at), told)
    });
    // packets come at even times and words at odd ones
    let mut told: Vec<_> = packets.chain(words).collect();
    told.sort_by_key(|(at, _)| *at);
    let port = made(LINK, &[ROOM]);
    let Far {
        arrived, dropped, ..
    } = alone(port, &told);
    Seen { arrived, dropped }
}

/// words that lengthen a down time, cut it short, end it at once and change what happens
/// to packets, and cuts of the cable, in any order, while packets wait and while none does
#[test]
fn a_port_sends_when_its_link_is_up_and_its_wire_free() {
    for seed in 0..200 {
        let (given, words) = schedule(seed);
        let expected = expected(&given, &words);
        let enough = expected.dropped.len() > 100 && expected.arrived.len() > 10;
        assert!(enough, "seed {seed}");
        assert!(run(&given, &words) == expected, "seed {seed}");
    }
}

/// with no word about its link, a port is the queue it was
#[test]
fn a_port_whose_link_stays_up_sends_when_its_wire_is_free() {
    let (given, _) = schedule(0);
    let expected = expected(&given, &[]);
    assert_eq!((expected.arrived.len(), expected.dropped.len()), (400, 0));
    assert!(run(&given, &[]) == expected);
}

/// two packets of 1,000 bytes at once into a queue of class 1. what the far end reads in
/// each
fn two_at_once(profile: impl Fn(Profile) -> Profile, data: Queue) -> Vec<u32> {
    let profile = Arc::new(profile(Profile::new(LINK, &[ROOM, data])));
    let port = Port::new(0, profile, Random::new(0, 0, 0));
    all_at_once(port, &[(1, 1_000); 2])
}

/// what the far end reads in packets of these classes and sizes, given at once
fn all_at_once(port: Port, packets: &[(u8, u32)]) -> Vec<u32> {
    let packets = (0..).zip(packets).map(|(number, (class, bytes))| {
        let told = Told::Send(numbered(number, *class, *bytes));
        (Time::ZERO, told)
    });
    let arrived = alone(port, &packets.collect::<Vec<_>>()).arrived;
    arrived.into_iter().map(|(_, number)| number).collect()
}

/// classes 1 and 2 take turns, with three packets a turn and with one. class 0 goes before
/// them and class 3 after. the port is idle when the first packet comes, and sends it
#[test]
fn classes_with_a_quantum_take_turns() {
    let quantum = |bytes| Queue {
        round_robin: Some(RoundRobin::Deficit(bytes)),
        ..ROOM
    };
    let queues = [ROOM, quantum(3_000), quantum(1_000), ROOM];
    let port = made(LINK, &queues);
    let given: Vec<_> = (0..40).flat_map(|_| [3, 2, 1, 0]).collect();
    let packets: Vec<_> = given.iter().map(|class| (*class, 1_000)).collect();
    let sent = all_at_once(port, &packets);
    let classes: Vec<u8> = (sent.iter().map(|number| given[*number as usize])).collect();
    let turns = [[1, 1, 1, 2]; 13].concat();
    let expected = [&[3][..], &[0; 40], &turns, &[1], &[2; 27], &[3; 39]];
    assert_eq!(classes, expected.concat());
}

/// UE 1.1, 3.6.4.4: a packet trimmed by the port that faces its host says so, if the
/// queue is set to say it. a port that faces a switch never does
#[test]
fn a_trim_at_the_last_hop_is_told_apart() {
    // room for one: the second is cut to 64 bytes and follows in class 0
    let trimming = |last_hop| Queue {
        trimming: Some(Trimming {
            bytes: 64,
            class: 0,
            newest: false,
            last_hop,
        }),
        ..Queue::new(1_000)
    };
    let to_host = two_at_once(Profile::facing_host, trimming(true));
    assert_eq!(to_host, [0, 1 + TRIMMED_LAST_HOP]);
    let untold = two_at_once(Profile::facing_host, trimming(false));
    assert_eq!(untold, [0, 1 + TRIMMED]);
    assert_eq!(two_at_once(|port| port, trimming(true)), [0, 1 + TRIMMED]);
}

/// the second finds the first and is marked. the port that faces a host leaves it as it
/// is, if the queue is set so
#[test]
fn marks_can_stop_before_the_last_hop() {
    let marking = |last_hop| Queue {
        marking: Some(Marking {
            kmin: 0,
            kmax: 0,
            pmax: Marking::ALWAYS,
            at: MarkAt::Enqueue,
            last_hop,
        }),
        ..ROOM
    };
    assert_eq!(two_at_once(|port| port, marking(false)), [0, 1 + MARKED]);
    let to_host = |last_hop| two_at_once(Profile::facing_host, marking(last_hop));
    assert_eq!(to_host(true), [0, 1 + MARKED]);
    assert_eq!(to_host(false), [0, 1]);
}

/// one packet of class 1 on the wire and two in the queue, and then one of class 0. it finds
/// nothing in its class, and 3,000 bytes at the port
#[test]
fn marks_can_count_all_classes_of_a_port() {
    let sent = |at| {
        let queue = Queue {
            marking: Some(Marking {
                kmin: 2_999,
                kmax: 2_999,
                pmax: Marking::ALWAYS,
                at,
                last_hop: true,
            }),
            ..ROOM
        };
        let port = made(LINK, &[queue; 2]);
        all_at_once(port, &[(1, 1_000), (1, 1_000), (1, 1_000), (0, 1_000)])
    };
    assert_eq!(sent(MarkAt::Enqueue), [0, 3, 1, 2]);
    assert_eq!(sent(MarkAt::Port), [0, 3 + MARKED, 1, 2]);
}

/// outages, cuts that the port is late to notice, and faults, in any order. each packet arrives, is
/// dropped or gets lost, and the port is back on its fast path in the end
#[test]
fn a_port_recovers_from_faults() {
    let mut fates = [0; 3];
    for seed in 0..200 {
        let (given, words) = schedule(seed);
        let mut dice = Random::new(seed, 0, 2);
        let packets = (0..).zip(&given).map(|(number, packet)| {
            let told = Told::Send(numbered(number, 0, packet.bytes));
            (Time::from_ps(packet.at), told)
        });
        let words = words.iter().flat_map(|word| {
            let [at, until] = [word.at, word.until].map(Time::from_ps);
            let later = Time::from_ps(word.at + 2 * dice.below(30_000));
            let outage = Told::Down(word.outage());
            let loss = LossModel::random(0.5).into();
            match dice.below(4) {
                0 => vec![(at, outage)],
                1 if later < until => vec![(at, Told::Cut(until)), (later, outage)],
                1 => vec![(at, Told::Cut(until))],
                2 => vec![(at, Told::SwitchLoses(until, loss))],
                _ => vec![(at, Told::LinkLoses(until, loss))],
            }
        });
        let mut told: Vec<_> = packets.chain(words).collect();
        told.sort_by_key(|(at, _)| *at);
        let far = alone(made(LINK, &[ROOM]), &told);
        let lost = far.dropped.iter().filter(|(_, number)| *number >= LOST);
        let lost = lost.count();
        let all = [far.arrived.len(), far.dropped.len() - lost, lost];
        assert_eq!(all.iter().sum::<usize>(), given.len());
        for (fate, count) in fates.iter_mut().zip(all) {
            *fate += count;
        }
    }
    assert!(fates.iter().all(|count| *count > 5_000), "{fates:?}");
}
