//! a ring all-reduce driven through the interface, against margay's own application

use margay::kernel::{Duration, Parallel, Time};
use margay::model::app::Completion;
use margay::model::presets::hpcc_2019 as preset;
use margay::model::presets::ns3_datacenter_4dd55d8::{ACK_SIZE, HEADER_SIZE};
use margay::model::program::telemetry::Telemetry;
use margay::model::roce::FixedRate;
use margay::model::{
    HostId, Link, Network, Queue, Rate, Record, RingAllReduce, Roce, Speed, Topology,
};
use margay_c::*;
use std::ffi::{CStr, CString, c_void};

const MEMBERS: u32 = 8;
const STEPS: u32 = 2 * (MEMBERS - 1);
const CHUNK: u64 = 125_000;

/// eight hosts at one switch, not in the order of their numbers
fn star() -> String {
    let cable = |host| format!("{} 8 400Gbps 500ns 0\n", (host * 3 + 5) % MEMBERS);
    let cables: String = (0..MEMBERS).map(cable).collect();
    format!("9 1 8\n8\n{cables}")
}

/// a member of the ring on the side of the caller
struct Member {
    margay: *mut Margay,
    host: u32,
    compute: u64,
    /// a step waits for the ACK of its own chunk too, if another follows
    waits: bool,
    computing: bool,
    step: u32,
    sent: u32,
    arrived: u32,
    /// when its last step ended
    ended: u64,
}

impl Member {
    fn send(&mut self) {
        let next = (self.host + 1) % MEMBERS;
        let flow = unsafe {
            let context = (&raw mut *self).cast();
            margay_send(self.margay, self.host, next, CHUNK, sent, context)
        };
        assert_eq!(flow, i64::from(self.step));
    }

    fn advance(&mut self) {
        let is_over = self.computing || self.step == STEPS;
        let waits = self.waits && self.step + 1 < STEPS && self.sent <= self.step;
        if is_over || self.arrived <= self.step || waits {
            return;
        }
        self.step += 1;
        if self.step == STEPS {
            self.ended = unsafe { margay_now(self.margay) };
            return;
        }
        self.computing = true;
        let context = (&raw mut *self).cast();
        let done = unsafe { margay_schedule(self.margay, self.host, self.compute, go_on, context) };
        assert_eq!(done, 0);
    }
}

extern "C" fn sent(member: *mut c_void) {
    let member = unsafe { &mut *member.cast::<Member>() };
    member.sent += 1;
    member.advance();
}

extern "C" fn go_on(member: *mut c_void) {
    let member = unsafe { &mut *member.cast::<Member>() };
    member.computing = false;
    member.send();
    member.advance();
}

extern "C" fn received(members: *mut c_void, host: u32, from: u32, flow: u32) {
    let member = unsafe { &mut *members.cast::<Member>().add(host as usize) };
    assert_eq!((from + 1) % MEMBERS, host);
    assert_eq!(flow, member.arrived);
    member.arrived += 1;
    member.advance();
}

fn driven(transport: &str, compute: u64, waits: bool) -> Vec<u64> {
    let (topology, transport) = (CString::new(star()), CString::new(transport));
    let (topology, transport) = (topology.unwrap(), transport.unwrap());
    let margay = unsafe { margay_new(topology.as_ptr(), transport.as_ptr(), 1) };
    assert!(unsafe { margay_error(margay) }.is_null());
    assert_eq!(unsafe { margay_hosts(margay) }, MEMBERS);
    let member = |host| Member {
        margay,
        host,
        compute,
        waits,
        computing: false,
        step: 0,
        sent: 0,
        arrived: 0,
        ended: 0,
    };
    let mut members: Vec<Member> = (0..MEMBERS).map(member).collect();
    unsafe { margay_on_receive(margay, received, members.as_mut_ptr().cast()) };
    members.iter_mut().for_each(Member::send);
    assert_eq!(unsafe { margay_run(margay) }, 0);
    unsafe { margay_free(margay) };
    members.iter().map(|member| member.ended).collect()
}

/// the same network and transport, with the application of margay
fn native(compute: u64, waits: bool) -> Vec<u64> {
    let mut network = Network::with_program(1, Telemetry);
    network.buffer(preset::buffer(400));
    let line = Rate::gbps(400);
    let topology = Topology::read(&star()).unwrap();
    let place = |number| (0..MEMBERS).position(|host| (host * 3 + 5) % MEMBERS == number);
    let hosts = topology.build(
        &mut network,
        |cable| {
            let link = Link::new(Speed::gbps(cable.gbps), cable.delay);
            let data = Queue {
                marking: Some(preset::marking(400)),
                ..Queue::new(u64::MAX)
            };
            let queues = vec![Queue::new(u64::MAX), data];
            (link, queues.clone(), queues)
        },
        |node| {
            let beside = [node + MEMBERS - 1, node + 1];
            let beside = beside.map(|node| HostId(place(node % MEMBERS).unwrap() as u32));
            let ring = RingAllReduce::new(beside, CHUNK, STEPS, Duration::from_ps(compute));
            let ring = ring.window(if waits { 1 } else { u32::MAX });
            let config = preset::roce(HEADER_SIZE, ACK_SIZE, false, true);
            (Roce::new(config, FixedRate(line)), ring)
        },
    );
    let hosts: Vec<HostId> = hosts.unwrap().into_iter().flatten().collect();
    for host in &hosts {
        network.start(Time::ZERO, *host, ()).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut trace = Vec::new();
    Parallel::new(inputs, 1).run(Time::MAX, &mut trace).unwrap();
    let ended = |host: &HostId| {
        let of = |entry: &&(Time, _, Record<_, Completion, _>)| {
            entry.1 == nodes.hosts[host.0 as usize] && matches!(entry.2, Record::App(_))
        };
        trace.iter().find(of).unwrap().0.as_ps()
    };
    hosts.iter().map(ended).collect()
}

#[test]
fn a_ring_driven_from_outside_is_the_ring_of_margay() {
    for waits in [false, true] {
        for compute in [0, 1, 40_000_000] {
            let took = driven("rocev2", compute, waits);
            assert_eq!(took, native(compute, waits), "{compute}");
        }
    }
}

/// each step takes a chunk's time on the wire at least, and no more than half again as long
#[test]
fn every_transport_finishes_the_ring() {
    let least = u64::from(STEPS) * CHUNK * 20;
    for transport in ["ue-1.1", "rocev2", "dcqcn", "hpcc", "timely", "dctcp"] {
        for ended in driven(transport, 0, true) {
            assert!(
                (least..least * 5 / 2).contains(&ended),
                "{transport} {ended}"
            );
        }
    }
}

extern "C" fn nothing(_: *mut c_void) {}

fn error(margay: *const Margay) -> String {
    let error = unsafe { CStr::from_ptr(margay_error(margay)) };
    error.to_str().unwrap().to_owned()
}

/// five switches in a ring with a host each, which sends to the second host clockwise. each
/// link of the ring is asked for twice what it carries, and every switch waits for the next
/// to take packets
#[test]
fn a_deadlock_of_pfc_is_a_failure() {
    let cables = |at| {
        let (switch, next) = (at + 5, (at + 1) % 5 + 5);
        format!("{at} {switch} 400Gbps 500ns 0\n{switch} {next} 400Gbps 500ns 0\n")
    };
    let cables: String = (0..5).map(cables).collect();
    let topology = format!("10 5 10\n5 6 7 8 9\n{cables}");
    let run = |bytes| {
        let (topology, transport) = (CString::new(&topology[..]), CString::new("rocev2"));
        let (topology, transport) = (topology.unwrap(), transport.unwrap());
        let margay = unsafe { margay_new(topology.as_ptr(), transport.as_ptr(), 1) };
        let null = std::ptr::null_mut();
        for host in 0..5 {
            let to = (host + 2) % 5;
            assert_eq!(
                unsafe { margay_send(margay, host, to, bytes, nothing, null) },
                0
            );
        }
        let ran = unsafe { margay_run(margay) };
        let why = unsafe { margay_error(margay) };
        let why = (!why.is_null()).then(|| error(margay));
        unsafe { margay_free(margay) };
        (ran, why)
    };
    assert_eq!(run(100_000), (0, None));
    let why = "nothing is left to happen, and 5 flows have not ended";
    assert_eq!(run(100_000_000), (-1, Some(why.to_owned())));
}

/// flows of host 0: their context, which numbers have arrived at host 1, and which are sent
struct Pair {
    margay: *mut Margay,
    arrived: Vec<u32>,
    sent: u32,
}

extern "C" fn pair_sent(pair: *mut c_void) {
    unsafe { &mut *pair.cast::<Pair>() }.sent += 1;
}

extern "C" fn pair_received(pair: *mut c_void, host: u32, from: u32, flow: u32) {
    assert_eq!((host, from), (1, 0));
    unsafe { &mut *pair.cast::<Pair>() }.arrived.push(flow);
}

/// the second flow, whoever asks for it first
extern "C" fn send_second(pair: *mut c_void) {
    let margay = unsafe { &*pair.cast::<Pair>() }.margay;
    let flow = unsafe { margay_send(margay, 0, 1, 100, pair_sent, pair) };
    assert_eq!(flow, 1);
}

/// a call at once, which starts a flow, asked for before another flow and after it. both
/// flows start, in the order of their numbers
#[test]
fn flows_start_in_the_order_they_were_asked_for() {
    for call_first in [true, false] {
        let (topology, transport) = (CString::new(star()), CString::new("rocev2"));
        let (topology, transport) = (topology.unwrap(), transport.unwrap());
        let mut pair = Pair {
            margay: unsafe { margay_new(topology.as_ptr(), transport.as_ptr(), 1) },
            arrived: Vec::new(),
            sent: 0,
        };
        let (margay, context) = (pair.margay, (&raw mut pair).cast::<c_void>());
        let first = || unsafe { margay_send(margay, 0, 1, 100, pair_sent, context) };
        let call = || unsafe { margay_schedule(margay, 0, 0, send_second, context) };
        unsafe { margay_on_receive(margay, pair_received, context) };
        let asked = if call_first {
            [call().into(), first()]
        } else {
            [first(), call().into()]
        };
        assert_eq!(asked, [0, 0]);
        assert_eq!(unsafe { margay_run(margay) }, 0);
        assert_eq!((pair.arrived, pair.sent), (vec![0, 1], 2), "{call_first}");
        unsafe { margay_free(margay) };
    }
}

/// asks for a flow of another host
extern "C" fn reach_over(margay: *mut c_void) {
    let null = std::ptr::null_mut();
    assert_eq!(
        unsafe { margay_send(margay.cast(), 1, 2, 1, nothing, null) },
        -1
    );
    assert_eq!(error(margay.cast()), "host 1 asked for in a call at 0");
    assert_eq!(unsafe { margay_run(margay.cast()) }, -1);
}

#[test]
fn what_cannot_be_is_refused() {
    let new = |topology: &str, transport: &str| {
        let (topology, transport) = (CString::new(topology), CString::new(transport));
        let (topology, transport) = (topology.unwrap(), transport.unwrap());
        unsafe { margay_new(topology.as_ptr(), transport.as_ptr(), 1) }
    };
    let failed = |margay: *mut Margay, why: &str| unsafe {
        assert_eq!(error(margay), why);
        assert_eq!((margay_hosts(margay), margay_run(margay)), (0, -1));
        assert_eq!(error(margay), why);
        margay_free(margay);
    };
    let short = "topology, fewer lines than the first one says";
    failed(new("9 1 8\n8", "ue-1.1"), short);
    failed(new(&star(), "tcp"), "no transport tcp");
    // two hosts at a switch each
    let apart = "4 2 2\n2 3\n0 2 400Gbps 1us 0\n1 3 400Gbps 1us 0\n";
    for transport in ["ue-1.1", "rocev2", "hpcc"] {
        failed(new(apart, transport), "no path from node 0 to node 1");
    }
    let margay = new(&star(), "ue-1.1");
    let null = std::ptr::null_mut();
    unsafe {
        assert_eq!(margay_send(margay, 0, 8, 1, nothing, null), -1);
        assert_eq!(error(margay), "a flow of 1 bytes to host 8");
        assert_eq!(margay_send(margay, 0, 1, 0, nothing, null), -1);
        assert_eq!(margay_send(margay, 8, 1, 1, nothing, null), -1);
        assert_eq!(error(margay), "no host 8");
        assert_eq!(margay_schedule(margay, 8, 1, nothing, null), -1);
        assert_eq!(margay_schedule(margay, 0, 5, reach_over, margay.cast()), 0);
        assert_eq!(margay_run(margay), 0);
        assert_eq!(margay_now(margay), 5);
        // once more, after a run
        assert_eq!(margay_schedule(margay, 0, 5, nothing, null), 0);
        assert_eq!(margay_run(margay), 0);
        assert_eq!(margay_now(margay), 11);
        margay_free(margay);
        margay_free(null.cast());
    }
}
