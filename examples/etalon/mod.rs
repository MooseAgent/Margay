//! the testbed of two papers on TCP over circuits, by Mukerjee et al. (NSDI 2020) and Chen et
//! al. (SIGCOMM 2022). the hosts of a rack send without end to those of another, over a packet
//! network and, in the last slot of every week, over a circuit. their packets wait together
//! at the switch of the rack (ToR). ACKs come back over the packet network in that slot, and
//! over a circuit in the others

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::linux_6_18;
use margay::model::program::{Asic, Events, Program};
use margay::model::tcp::{
    Ack, Algorithm, Cause, Config, CongestionControl, Header, Tcp, Tdn, Window,
};
use margay::model::{Descriptor, Flow, HostId, Link, Network, Queue, RotorSchedule, Speed};
use std::collections::VecDeque;
use std::convert::Infallible;
use std::error::Error;
use std::fmt;

/// from a rack to the circuit switch. the rest of the way comes after it, so that a circuit
/// that goes loses nothing
const NEAR: Duration = Duration::from_ns(1);

// ports of a rack's switch, before those of its hosts
const UPLINK: u32 = 0;
const OUT: u32 = 1;
const BACK: u32 = 2;

#[derive(Clone, Copy, Debug)]
pub struct Testbed {
    /// of a week
    pub slots: u64,
    /// a slot begins with a night, without a circuit
    pub night: Duration,
    pub day: Duration,
    pub hosts_per_rack: u32,
    pub host: Speed,
    /// and across one link of the packet network, of which there are two
    pub packet: (Speed, Duration),
    /// and across a circuit
    pub circuit: (Speed, Duration),
}

/// what a ToR does besides sending packets on
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Tor {
    /// packets there is room for, and from how many they are marked: away from the circuit,
    /// and from `ahead` before it until it goes
    pub room: [(usize, usize); 2],
    pub ahead: Duration,
    /// ACKs have ECE while it has the room of the circuit
    pub echo: bool,
    /// at the start of a day it tells its hosts when the network is another one
    pub tells: bool,
}

#[derive(Clone, Debug)]
pub struct Outcome {
    /// of the time that the circuit was there
    circuit_in_use: f64,
    /// acknowledged of all flows, over the run
    gbps: f64,
    /// from ToR to ToR, in ns, sorted
    delays: Vec<u32>,
    /// segments sent again while the circuit was there, by week, sorted
    retransmits: Vec<u32>,
    /// packets that met no circuit
    no_circuit: u64,
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let at = |sorted: &[u32], percent| sorted[(sorted.len() - 1) * percent / 100];
        let us = |percent| f64::from(at(&self.delays, percent)) / 1e3;
        let again = |percent| at(&self.retransmits, percent);
        write!(
            f,
            "circuit utilization {:.1}%, goodput {:.2} Gb/s, latency {:.0} us and 99th percentile \
             {:.0} us, retransmissions per circuit {} (90th percentile {}, max {}), {} met no circuit",
            self.circuit_in_use * 100.0,
            self.gbps,
            us(50),
            us(99),
            again(50),
            again(90),
            again(100),
            self.no_circuit
        )
    }
}

/// Reno with twice the window while ACKs have ECE (reTCP, NSDI 2020)
#[derive(Clone, Copy)]
pub struct Retcp {
    reno: Algorithm,
    doubled: bool,
}

impl Default for Retcp {
    fn default() -> Retcp {
        Retcp {
            reno: linux_6_18::RENO,
            doubled: false,
        }
    }
}

impl CongestionControl for Retcp {
    fn on_ack(&mut self, window: &mut Window, ack: &Ack) {
        self.reno.on_ack(window, ack);
        if self.doubled != ack.ece {
            self.doubled = ack.ece;
            window.cwnd = match ack.ece {
                true => window.cwnd * 2,
                false => (window.cwnd / 2).max(ack.mss),
            };
        }
    }

    fn reduce(&mut self, cause: Cause, window: &Window, flight: u64, mss: u64) -> u64 {
        self.reno.reduce(cause, window, flight, mss)
    }
}

/// what one ToR of the two needs to know of the week
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Week {
    slots: u64,
    slot: u64,
    night: u64,
    /// first and last slot with a circuit to the other rack
    days: (u64, u64),
    tor: Tor,
}

impl Week {
    /// the port to the other rack, and until when. in the night before a circuit, none
    fn way(&self, now: Time) -> Option<(u32, Time)> {
        let (slot, within) = self.at(now);
        let end = Time::from_ps(now.as_ps() - within + self.slot);
        match (self.days.0..=self.days.1).contains(&slot) {
            true => (within >= self.night).then_some((OUT, end)),
            // the packet network stays
            false => Some((UPLINK, Time::MAX)),
        }
    }

    /// slot of the week, and ps since it began
    fn at(&self, now: Time) -> (u64, u64) {
        let now = now.as_ps();
        (now / self.slot % self.slots, now % self.slot)
    }

    /// whether there is a circuit, or will be within `ahead`
    fn ready(&self, now: Time) -> bool {
        let week = self.slots * self.slot;
        let within = now.as_ps() % week;
        let (from, end) = (
            self.days.0 * self.slot + self.night,
            (self.days.1 + 1) * self.slot,
        );
        let soon = within + self.tor.ahead.as_ps();
        // the circuit of this week, or that of the next
        (within < end && soon >= from) || soon >= week + from
    }

    /// the network that comes at `now`, if another was there before
    fn changes_to(&self, now: Time) -> Option<Tdn> {
        match self.at(now) {
            (0, within) if within == self.night => Some(Tdn(0)),
            (slot, within) if (slot, within) == (self.slots - 1, self.night) => Some(Tdn(1)),
            _ => None,
        }
    }
}

/// the program of a ToR, once it is told its week. other switches forward
#[derive(Clone)]
struct Rack {
    week: Option<Week>,
    queue: VecDeque<Descriptor<Time>>,
    /// a call of `port_idle` is to come: for `UPLINK`, and for `OUT`
    busy: [bool; 2],
    delays: Vec<u32>,
    /// by flow, the first byte it has not seen
    seen: Vec<u64>,
    /// in the last slot of each week
    retransmits: Vec<u32>,
}

impl Rack {
    fn serve<X: Asic<Header, Rack>>(&mut self, asic: &mut X) {
        let now = asic.now();
        let Some((port, end)) = self.week.and_then(|week| week.way(now)) else {
            return;
        };
        let speed = asic.port(port).speed();
        // what would not be across in time waits
        let in_time =
            |packet: &Descriptor<Time>| now + speed.time(packet.bytes().into()) + NEAR <= end;
        if !self.busy[port as usize]
            && self.queue.front().is_some_and(in_time)
            && let Some(packet) = self.queue.pop_front()
        {
            self.busy[port as usize] = true;
            asic.send(port, packet);
            asic.notify_idle(port);
        }
    }

    /// until the next circuit comes or goes
    fn wait<X: Asic<Header, Rack>>(week: Week, asic: &mut X) {
        let (_, within) = week.at(asic.now());
        let next = if within < week.night {
            week.night
        } else {
            week.slot
        };
        asic.timer(Duration::from_ps(next - within), ());
    }

    fn count(&mut self, week: Week, now: Time, header: &Header, from: u32) {
        let Header::Data { seq, len, .. } = *header else {
            return;
        };
        let (at, flow) = (
            (now.as_ps() / (week.slot * week.slots)) as usize,
            from as usize,
        );
        self.retransmits
            .resize(self.retransmits.len().max(at + 1), 0);
        self.seen.resize(self.seen.len().max(flow + 1), 0);
        let again = week.at(now).0 == week.slots - 1 && seq < self.seen[flow];
        self.retransmits[at] += u32::from(again);
        self.seen[flow] = self.seen[flow].max(seq + u64::from(len));
    }
}

impl Program<Header> for Rack {
    /// when the packet came to the ToR of its rack
    type Shim = Time;
    type Message = Tdn;
    type Timer = ();
    type Input = Week;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress().port_idle();
    const DUPLICATES_PACKETS: bool = false;

    fn input<X: Asic<Header, Self>>(&mut self, week: Week, asic: &mut X) {
        self.week = Some(week);
        Rack::wait(week, asic);
    }

    fn ingress<X: Asic<Header, Self>>(
        &mut self,
        from: u32,
        mut packet: Descriptor<Time>,
        asic: &mut X,
    ) {
        let now = asic.now();
        let (Some(week), Some(header)) = (self.week, asic.header(&packet)) else {
            return asic.forward(packet);
        };
        if from <= BACK {
            match header {
                Header::Data { .. } => {
                    let delay = (now - packet.shim).as_ps() / 1_000;
                    self.delays.push(delay as u32);
                }
                Header::Ack { ece, .. } if week.tor.echo => *ece = week.ready(now),
                _ => {}
            }
            return asic.forward(packet);
        }
        packet.shim = now;
        self.count(week, now, header, from);
        let (room, mark) = week.tor.room[usize::from(week.ready(now))];
        if self.queue.len() >= room {
            return asic.drop(packet);
        }
        if self.queue.len() >= mark {
            packet.mark();
        }
        self.queue.push_back(packet);
        self.serve(asic);
    }

    fn timer<X: Asic<Header, Self>>(&mut self, (): (), asic: &mut X) {
        let Some(week) = self.week else {
            return;
        };
        if week.tor.tells
            && let Some(tdn) = week.changes_to(asic.now())
        {
            (BACK + 1..asic.ports()).for_each(|host| asic.send_message(host, 0, 64, tdn));
        }
        self.serve(asic);
        Rack::wait(week, asic);
    }

    fn port_idle<X: Asic<Header, Self>>(&mut self, port: u32, asic: &mut X) {
        self.busy[port as usize] = false;
        self.serve(asic);
    }
}

pub fn run<C>(
    testbed: Testbed,
    (tcp, congestion): (Config, C),
    tor: Tor,
    weeks: u64,
) -> Result<Outcome, Box<dyn Error>>
where
    C: CongestionControl + Send + Sync,
{
    let link = |(speed, delay): (Speed, Duration)| Link::new(speed, delay);
    let queue = [Queue::new(1 << 30)];
    let program = Rack {
        week: None,
        queue: VecDeque::new(),
        busy: [false; 2],
        delays: Vec::new(),
        seen: Vec::new(),
        retransmits: Vec::new(),
    };
    let slot = testbed.night + testbed.day;
    let week = Week {
        slots: testbed.slots,
        slot: slot.as_ps(),
        night: testbed.night.as_ps(),
        days: (testbed.slots - 1, testbed.slots - 1),
        tor,
    };
    let mut network = Network::with_program(1, program);
    let core = network.switch(Duration::ZERO);
    let racks = [(); 2].map(|()| network.switch(Duration::ZERO));
    let ocs = network.ocs(testbed.night);
    let (speed, delay) = testbed.circuit;
    for rack in racks {
        network.link(rack, core, link(testbed.packet), &queue)?;
        let (near, far) = (link((speed, NEAR)), link((speed, delay - NEAR)));
        network.fiber(rack, ocs, near, &queue, Duration::ZERO)?;
        network.fiber(rack, ocs, far, &queue, Duration::ZERO)?;
    }
    for rack in racks {
        for _ in 0..testbed.hosts_per_rack {
            let tcp = Tcp::new(tcp, congestion.clone());
            let link = link((testbed.host, Duration::from_ns(1)));
            network.host(rack, link, (&queue, &queue), tcp, ())?;
        }
    }
    // a circuit from the first rack to the second in the last slot, and one back in the others,
    // as in the testbed
    let last = testbed.slots as usize - 1;
    let mut matchings = vec![vec![None, Some(2), Some(1), None]; last];
    matchings.push(vec![Some(3), None, None, Some(0)]);
    let rotation = RotorSchedule {
        first: Time::ZERO + slot,
        slot,
        matchings,
    };
    network.rotate(ocs, rotation)?;
    network.program_input(Time::ZERO, racks[0], week)?;
    let days = (0, testbed.slots - 2);
    network.program_input(Time::ZERO, racks[1], Week { days, ..week })?;
    for host in 0..testbed.hosts_per_rack {
        let flow = Flow::new(HostId(testbed.hosts_per_rack + host), 0, 1 << 50);
        // not all at one moment
        let at = Time::ZERO + Duration::from_ns(1_237).times(host.into());
        network.start(at, HostId(host), flow)?;
    }
    let (inputs, nodes) = network.build()?;
    let mut run = Parallel::new(inputs, 1);
    let end = Time::ZERO + slot.times(weeks * testbed.slots);
    run.run(end, &mut ())?;

    let [from, to] = [1, 2].map(|at| run.node(nodes.switches[at]).switch().ok_or("a switch"));
    let (from, to) = (from?, to?);
    let used = speed.time(from.ports()[OUT as usize].counters().bytes);
    let mut acknowledged = 0;
    for host in &nodes.hosts[..testbed.hosts_per_rack as usize] {
        let host = run.node(*host).host().ok_or("a host")?;
        acknowledged += host.transport().snd_una(0).ok_or("a flow")?;
    }
    let (mut delays, mut retransmits) = (
        to.program().delays.clone(),
        from.program().retransmits.clone(),
    );
    delays.sort_unstable();
    retransmits.sort_unstable();
    let ocs = run.node(nodes.ocs[0]).ocs().ok_or("a circuit switch")?;
    Ok(Outcome {
        circuit_in_use: used.as_ps() as f64 / testbed.day.times(weeks).as_ps() as f64,
        gbps: acknowledged as f64 * 8_000.0 / end.as_ps() as f64,
        delays,
        retransmits,
        no_circuit: ocs.counters().no_circuit,
    })
}
