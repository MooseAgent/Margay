//! circuits that follow demand, as in Helios (Farrington et al.) and c-Through (Wang et al.),
//! both SIGCOMM 2010. the switch of a rack (ToR) has a virtual output queue (VOQ) for each
//! other rack and reports their lengths. a controller gives the circuits of an optical circuit
//! switch to pairs of racks: it tells the ToRs to stop, then the circuit switch to
//! reconfigure, and a ToR sends again once its link is up. what has no circuit goes over
//! the packet switches, if there are any. a ToR reports its circuit too, and the controller
//! says again what a ToR or the circuit switch has missed.
//! simplified: one circuit switch, with one fiber to each rack

use super::{Asic, Descriptor, Events, Program};
use crate::kernel::Duration;
use crate::model::checks::{check_class, check_range, check_span, check_wait};
use crate::model::directory::{Directory, Source};
use crate::model::host::MessageHandler;
use crate::model::packet::{Address, Connections, SwitchId};
use crate::model::{roce, tcp, uet};
use std::collections::VecDeque;
use std::hash::Hash;
use std::sync::Arc;

/// where the switch of a rack attaches. ports are its own unless it says otherwise
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rack {
    pub switch: SwitchId,
    /// to the controller, and the controller's port to it
    pub control: (u32, u32),
    /// to the circuit switch, and the port there
    pub fiber: (u32, u32),
    /// to the packet switches
    pub uplink: Option<u32>,
}

/// from the demand, bytes by source and then by destination rack, and the circuits there
/// are: the circuits to have, by rack. each leads back: what `a` has for `b`, `b` has for `a`
pub type MatchingAlgorithm = fn(&[Arc<[u64]>], &[Option<u32>]) -> Vec<Option<u32>>;

#[derive(Clone, Debug)]
pub struct Config {
    /// the controller: a switch without hosts, and its port to the circuit switch
    pub controller: (SwitchId, u32),
    /// up to 8,183: as many lengths are in a report
    pub racks: Vec<Rack>,
    /// between two reports of a rack, and between two decisions
    pub period: Duration,
    /// from a decision to the command: long enough for the ToRs to have stopped, and for
    /// what they sent before to be across
    pub drain: Duration,
    /// in bytes, for each other rack. what does not fit is dropped
    pub voq_size: u64,
    /// traffic class of reports and of what the controller says
    pub control_class: u8,
    pub matching: MatchingAlgorithm,
}

/// a program for the ToRs, the controller and the packet switches between racks. a ToR and
/// the controller begin their first period with the input `Start`
#[derive(Clone)]
pub struct DemandAware {
    config: Arc<Config>,
    /// which rack a switch is of, by its number
    racks: Arc<[Option<u32>]>,
    role: Role,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Start;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Message {
    /// from a ToR
    Demand {
        /// the lengths of its VOQs, by destination rack
        voqs: Arc<[u64]>,
        /// where its circuit leads, if it knows
        circuit: Option<u32>,
    },
    /// to a ToR, unless its circuit leads there: stop. once the link is up again it does
    Circuit(Option<u32>),
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Timer {
    Period,
    Connect(Connections),
}

/// written by the controller when it changes the circuits: by rack, where each leads now
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct NewMatching(pub Vec<Option<u32>>);

#[derive(Clone)]
enum Role {
    /// a packet switch, or one that has not started
    Forward,
    Tor(Tor),
    Controller {
        demand: Vec<Arc<[u64]>>,
        circuits: Vec<Option<u32>>,
        /// those that the ToRs report
        known: Vec<Option<u32>>,
    },
}

#[derive(Clone)]
struct Tor {
    rack: Rack,
    /// packets and bytes, by destination rack
    voqs: Vec<(VecDeque<Descriptor>, u64)>,
    /// where the circuit leads, unless it is about to change
    circuit: Option<u32>,
    /// where it will lead once the link is up, if the controller has said so
    next: Option<Option<u32>>,
    /// the link went down before the controller said so
    ahead: bool,
    /// it is down
    is_dark: bool,
    /// a call of `port_idle` is to come: for the fiber, and for the uplink
    busy: [bool; 2],
    /// whose packets the uplink takes next
    turn: usize,
}

impl DemandAware {
    #[track_caller]
    pub fn new(config: Config) -> DemandAware {
        check_range("racks.len()", config.racks.len(), ..=8_183);
        check_wait("period", config.period);
        check_span("drain", config.drain);
        check_class("control_class", config.control_class);
        let switches = config.racks.iter().map(|rack| rack.switch.0 + 1).max();
        let mut racks = vec![None; switches.unwrap_or(0) as usize];
        for (at, rack) in (0..).zip(&config.racks) {
            racks[rack.switch.0 as usize] = Some(at);
        }
        DemandAware {
            config: Arc::new(config),
            racks: racks.into(),
            role: Role::Forward,
        }
    }

    /// of a ToR, in bytes, by destination rack
    pub fn voq_lengths(&self) -> Option<Vec<u64>> {
        match &self.role {
            Role::Tor(tor) => Some(tor.voqs.iter().map(|(_, bytes)| *bytes).collect()),
            _ => None,
        }
    }
}

/// pairs of racks in order of their demand, both ways together. a circuit nobody else asks
/// for stays, and between equals the one there is does
pub fn greedy(demand: &[Arc<[u64]>], circuits: &[Option<u32>]) -> Vec<Option<u32>> {
    let racks = demand.len();
    let mut pairs = Vec::new();
    for (a, theirs) in demand.iter().enumerate() {
        for b in a + 1..racks {
            let there = circuits[a] == Some(b as u32);
            let bytes = theirs[b] + demand[b][a];
            if bytes > 0 || there {
                pairs.push((std::cmp::Reverse((bytes, there)), a, b));
            }
        }
    }
    pairs.sort_unstable();
    let mut chosen = vec![None; racks];
    for (_, a, b) in pairs {
        if chosen[a].is_none() && chosen[b].is_none() {
            (chosen[a], chosen[b]) = (Some(b as u32), Some(a as u32));
        }
    }
    chosen
}

/// by rack, where each leads
fn is_matching(circuits: &[Option<u32>], racks: usize) -> bool {
    let leads_back = |(from, to): (u32, &Option<u32>)| {
        to.is_none_or(|to| to != from && circuits.get(to as usize) == Some(&Some(from)))
    };
    circuits.len() == racks && (0..).zip(circuits).all(leads_back)
}

impl Tor {
    fn new(rack: Rack, racks: usize) -> Tor {
        Tor {
            rack,
            voqs: vec![(VecDeque::new(), 0); racks],
            circuit: None,
            next: None,
            ahead: false,
            is_dark: false,
            busy: [false; 2],
            turn: 0,
        }
    }

    /// gives back what does not fit
    fn enqueue(&mut self, to: usize, packet: Descriptor, size: u64) -> Option<Descriptor> {
        let (queue, bytes) = &mut self.voqs[to];
        let after = *bytes + u64::from(packet.bytes());
        if after > size {
            return Some(packet);
        }
        *bytes = after;
        queue.push_back(packet);
        None
    }

    /// the next packet for the fiber, or for the uplink: that of the next rack in turn
    /// without a circuit that is `lit`
    fn next(&mut self, uplink: bool, lit: bool) -> Option<Descriptor> {
        let racks = self.voqs.len();
        let circuit = self.circuit.filter(|_| lit).map(|to| to as usize);
        let to = if uplink {
            let turn = (0..racks).map(|n| (self.turn + n) % racks);
            let mut ready = turn.filter(|to| Some(*to) != circuit);
            let to = ready.find(|to| !self.voqs[*to].0.is_empty())?;
            self.turn = to + 1;
            to
        } else {
            circuit?
        };
        let (queue, bytes) = &mut self.voqs[to];
        let packet = queue.pop_front()?;
        *bytes -= u64::from(packet.bytes());
        Some(packet)
    }

    /// one packet at a time for each port, so that what waits can still go another way
    fn serve<H, X: Asic<H, DemandAware>>(&mut self, asic: &mut X) {
        let fiber = self.rack.fiber.0;
        let lit = asic.port(fiber).is_up();
        for (lane, port) in [Some(fiber), self.rack.uplink].iter().enumerate() {
            if let (Some(port), false) = (*port, self.busy[lane])
                && let Some(packet) = self.next(lane == 1, lit)
            {
                self.busy[lane] = true;
                asic.send(port, packet);
                asic.notify_idle(port);
            }
        }
    }

    /// the circuit leads somewhere else. it may be dark until later
    fn connected<H, X: Asic<H, DemandAware>>(&mut self, to: Option<u32>, asic: &mut X) {
        self.circuit = to;
        let port = self.rack.fiber.0;
        if !self.busy[0] && !asic.port(port).is_up() {
            self.busy[0] = true;
            asic.notify_idle(port);
        }
        self.serve(asic);
    }
}

impl<H> Program<H> for DemandAware {
    type Shim = ();
    type Message = Message;
    type Timer = Timer;
    type Input = Start;
    type Record = NewMatching;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress().port_idle().link_changed();
    const READS_ENTROPY: bool = false;
    const DUPLICATES_PACKETS: bool = false;

    fn check(&self, directory: &Directory) -> Result<(), String> {
        let (controller, ocs) = self.config.controller;
        let racks = self.config.racks.iter().flat_map(|rack| {
            let own = [Some(rack.control.0), Some(rack.fiber.0), rack.uplink];
            let own = own.into_iter().flatten().map(|port| (rack.switch, port));
            own.chain([(controller, rack.control.1)])
        });
        let mut ports = racks.chain([(controller, ocs)]);
        let is_missing = |(switch, port): &(SwitchId, u32)| {
            let most = u32::from(u16::MAX);
            let fits = switch.0 < most && *port < most;
            !fits || !directory.has_port(Address::new(*switch, *port))
        };
        // without a rack it only forwards
        match ports.find(is_missing).filter(|_| !self.racks.is_empty()) {
            Some((switch, port)) => Err(format!(
                "is told of port {port} of switch {}, which is not there",
                switch.0
            )),
            None => Ok(()),
        }
    }

    fn input<X: Asic<H, Self>>(&mut self, _: Start, asic: &mut X) {
        let (config, racks) = (&self.config, self.config.racks.len());
        let own = self.racks.get(asic.switch().0 as usize).copied().flatten();
        self.role = match own {
            Some(at) => Role::Tor(Tor::new(config.racks[at as usize], racks)),
            None => Role::Controller {
                demand: vec![vec![0; racks].into(); racks],
                circuits: vec![None; racks],
                known: vec![None; racks],
            },
        };
        asic.timer(config.period, Timer::Period);
    }

    fn ingress<X: Asic<H, Self>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        let to = packet.dst().switch();
        match &mut self.role {
            Role::Tor(tor) if to != asic.switch() => match self.racks.get(to.0 as usize) {
                Some(Some(to)) => {
                    if let Some(packet) = tor.enqueue(*to as usize, packet, self.config.voq_size) {
                        return asic.drop(packet);
                    }
                    tor.serve(asic);
                }
                _ => asic.unroutable(packet),
            },
            _ => asic.forward(packet),
        }
    }

    fn message<X: Asic<H, Self>>(&mut self, from: Source, message: Message, asic: &mut X) {
        match (&mut self.role, message) {
            (Role::Controller { demand, known, .. }, Message::Demand { voqs, circuit }) => {
                let mut racks = self.config.racks.iter();
                if let Some(at) = racks.position(|rack| rack.control.1 == from.port) {
                    (demand[at], known[at]) = (voqs, circuit);
                }
            }
            (Role::Tor(tor), Message::Circuit(to)) if to.is_some() && tor.circuit == to => {}
            (Role::Tor(tor), Message::Circuit(to)) if tor.ahead => {
                tor.ahead = false;
                tor.connected(to, asic);
            }
            (Role::Tor(tor), Message::Circuit(to)) => {
                (tor.circuit, tor.next) = (None, Some(to));
            }
            _ => {}
        }
    }

    fn timer<X: Asic<H, Self>>(&mut self, timer: Timer, asic: &mut X) {
        let config = &self.config;
        match (&mut self.role, timer) {
            (Role::Tor(tor), Timer::Period) => {
                let voqs: Arc<[u64]> = tor.voqs.iter().map(|(_, bytes)| *bytes).collect();
                let bytes = 64 + 8 * voqs.len() as u32;
                let circuit = tor.circuit;
                let demand = Message::Demand { voqs, circuit };
                asic.send_message(tor.rack.control.0, config.control_class, bytes, demand);
                asic.timer(config.period, Timer::Period);
            }
            (
                Role::Controller {
                    demand,
                    circuits,
                    known,
                },
                Timer::Period,
            ) => {
                asic.timer(config.period, Timer::Period);
                let chosen = (config.matching)(demand, circuits);
                assert!(
                    is_matching(&chosen, config.racks.len()),
                    "matching gives {chosen:?}, where not each circuit leads back"
                );
                let mut connect = Vec::new();
                for (at, rack) in config.racks.iter().enumerate() {
                    if chosen[at] == circuits[at] && chosen[at] == known[at] {
                        continue;
                    }
                    let circuit = Message::Circuit(chosen[at]);
                    asic.send_message(rack.control.1, config.control_class, 64, circuit);
                    // one of the two ends says it
                    if chosen[at].is_none_or(|peer| at < peer as usize) {
                        let peer = chosen[at].map(|peer| config.racks[peer as usize].fiber.1);
                        connect.push((rack.fiber.1, peer));
                    }
                }
                if connect.is_empty() {
                    return;
                }
                if chosen != *circuits {
                    circuits.clone_from(&chosen);
                    asic.record(|| NewMatching(chosen.clone()));
                }
                // a timer is 1 ps ahead at least
                let drain = config.drain.max(Duration::from_ps(1));
                asic.timer(drain, Timer::Connect(connect.into()));
            }
            (Role::Controller { .. }, Timer::Connect(connections)) => {
                asic.connect(config.controller.1, connections);
            }
            _ => {}
        }
    }

    fn port_idle<X: Asic<H, Self>>(&mut self, port: u32, asic: &mut X) {
        if let Role::Tor(tor) = &mut self.role {
            tor.busy[usize::from(port != tor.rack.fiber.0)] = false;
            tor.serve(asic);
        }
    }

    fn link_changed<X: Asic<H, Self>>(&mut self, port: u32, asic: &mut X) {
        if let Role::Tor(tor) = &mut self.role
            && port == tor.rack.fiber.0
        {
            let is_dark = !asic.port(port).is_up();
            // the circuit that began as it went dark is up
            if std::mem::replace(&mut tor.is_dark, is_dark) && !is_dark {
                return;
            }
            let next = tor.next.take();
            tor.ahead = next.is_none();
            tor.connected(next.flatten(), asic);
        }
    }
}

// no host gets a message
impl MessageHandler<Message> for crate::model::Ndp {}
impl MessageHandler<Message> for crate::model::OpenLoop {}
impl<C: roce::CongestionControl> MessageHandler<Message> for crate::model::Roce<C> {}
impl<C: tcp::CongestionControl> MessageHandler<Message> for crate::model::Tcp<C> {}
impl<C: uet::CongestionControl> MessageHandler<Message> for crate::model::Uet<C> {}
