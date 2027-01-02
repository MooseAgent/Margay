//! builds a network: switches, hosts, links, and shortest-path routes.
//! simplified: routes follow the circuits connected before the run, unless `reroute` changes them

mod failures;
mod graph;

use super::app::Application;
use super::buffer::{Buffer, Shared};
use super::cbfc::{LinkTimes, SET, SwitchCredits};
use super::checks::{DAY, check_span};
use super::classes::Classes;
use super::directory::{DeviceId, Directory, HostId, OcsId, Wiring};
use super::host::{HostNode, MessageHandler, Transport};
use super::loss::LossModel;
use super::ocs::{CircuitSchedule, Fiber, Ocs, RotorSchedule, Uplink};
use super::packet::{Address, CONTROL, SwitchId};
use super::port::{
    Link, Outage, Port, Profile, Profiles, Queue, QueueDiscipline, Speed, WhileDown, are_fifo,
    check_link, check_queues,
};
use super::program::Program;
use super::program::scheduled::RoutingSchedule;
use super::random::Random;
use super::routes::{Multipath, Routes};
use super::switch::{Specification, Switch};
use super::uplinks::{Direction, uplinks};
use super::{Device, Input};
use crate::kernel::{Duration, InputError, Inputs, NodeId, OutEdge, Part, Time};
use crate::rapid::hash;
pub use failures::NodeInputs;
use failures::{Cables, Failures};
use graph::Graph;
pub use graph::LinkState;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// the sending end of one direction of a link
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[non_exhaustive]
pub enum PortId {
    Switch(SwitchId, u32),
    Host(HostId, u32),
}

impl From<(SwitchId, u32)> for PortId {
    fn from((switch, port): (SwitchId, u32)) -> PortId {
        PortId::Switch(switch, port)
    }
}

impl From<(HostId, u32)> for PortId {
    fn from((host, port): (HostId, u32)) -> PortId {
        PortId::Host(host, port)
    }
}

/// the one of the switch, toward the host
impl From<Address> for PortId {
    fn from(address: Address) -> PortId {
        PortId::Switch(address.switch(), address.port())
    }
}

/// `S`: the program every switch runs, none by default
pub struct Network<T: Transport, A: Application<S::Message> = (), S: Program<T::Header> = ()> {
    seed: u64,
    program: S,
    /// by switch, where that is not `program`
    programs: BTreeMap<u32, S>,
    multipath: Multipath,
    /// `Network::clock_error`
    clock_error: Duration,
    buffer: Option<Buffer>,
    /// cut-through: bytes of a packet a switch waits for
    cut_through: Option<u32>,
    /// of a packet on any link
    min_packet: u32,
    /// per switch: its latency, then the far end of each port
    switches: Vec<(Duration, Vec<CableEnd>)>,
    hosts: Vec<HostConfig<T, A>>,
    /// in the order made, which at each end is the order of its ports
    cables: Vec<Cable>,
    ocs: Vec<OcsConfig>,
    starts: Vec<(Time, usize, A::Input)>,
    /// time, switch, input of its program
    program_inputs: Vec<(Time, u32, S::Input)>,
    /// time, optical circuit switch, port, peer
    reconfigurations: Vec<(Time, u32, u32, Option<u32>)>,
    failures: Failures,
    /// `Network::detection_time`
    detection_time: Duration,
    /// `Network::dynamic_routing`
    dynamic_routing: bool,
    /// time, switch
    reroutes: Vec<(Time, u32, Routes)>,
}

struct HostConfig<T, A> {
    /// what is at the far end of each port, and the port there
    ports: Vec<(CableEnd, u32)>,
    transport: T,
    app: A,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CableEnd {
    Switch(u32),
    Host(usize),
    /// switch, port
    Ocs(u32, u32),
}

struct OcsConfig {
    reconfiguration: Duration,
    ports: Vec<Lightpath>,
    rotation: Option<RotorSchedule>,
    /// whether the far ends detect loss of signal, and what their ports do then
    loss_of_signal: Option<WhileDown>,
}

struct Lightpath {
    /// at its far end
    end: CableEnd,
    lock: Duration,
    /// connected to before the run
    peer: Option<u32>,
    /// no light: a link for commands
    management: bool,
}

/// per direction, from the first end and then from the second: its link and its queues
struct Cable {
    ends: [CableEnd; 2],
    links: [Link; 2],
    queues: [Vec<Queue>; 2],
}

impl Cable {
    fn directions(&self) -> impl Iterator<Item = (CableEnd, CableEnd, &Link, &[Queue])> {
        let [a, b] = self.ends;
        let sides = [(a, b), (b, a)].into_iter().zip(&self.links);
        sides
            .zip(&self.queues)
            .map(|(((near, far), link), queues)| (near, far, link, &queues[..]))
    }
}

pub type NetworkInputs<T, A = (), S = ()> = Inputs<Device<T, A, S>>;

/// which node is which device
#[non_exhaustive]
pub struct NodeMap {
    /// by its number
    pub switches: Vec<NodeId>,
    /// by `HostId`
    pub hosts: Vec<NodeId>,
    /// by its number
    pub ocs: Vec<NodeId>,
    pub directory: Arc<Directory>,
    cables: Cables,
}

#[derive(Clone, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum NetworkError {
    /// so many switches, or so many ports of one: an address in a packet has room for 65,535
    TooMany(usize),
    NoSuchSwitch(SwitchId),
    NoSuchHost(HostId),
    NoSuchOcs(OcsId),
    /// no such port, or a port connected to itself
    NoSuchPort(u32),
    /// a fat tree of switches of this many ports: half go up and half down
    FatTree(u32),
    /// a torus with so many switches along one dimension: a ring takes 2
    Torus(u32),
    /// a cable of a `Topology` between two nodes that are both hosts
    Cable(u32, u32),
    /// a schedule that an optical circuit switch cannot have, or that `routing_schedule` makes
    /// nothing of, and why
    RotorSchedule(&'static str),
    /// of `routing_schedule`: rotations that start over together only after so many slots
    Cycle {
        slots: u64,
    },
    /// this switch cannot keep a class lossless, and why
    Lossless(SwitchId, &'static str),
    /// a circuit that a run begins with, or one of a schedule, between these ports, whose fibers
    /// differ in speed: routes are made from it, and it never comes up
    Circuit(OcsId, u32, u32),
    /// queues that a port cannot have, and why
    Queues(PortId, &'static str),
    /// a link that a port cannot have, and why
    Link(PortId, &'static str),
    /// packets of a transport with `Transport::NEEDS_SYMMETRIC_ROUTES` would not go back on the
    /// links they came on, between these two
    Asymmetric(SwitchId, SwitchId),
    /// a flow from port 0 of the first would come to another port of the second, and the transport
    /// knows port 0 alone (`Transport::max_ports`). `PerPort` gives each port a transport
    Ports(HostId, HostId),
    /// a host with more ports than its transport can use: `Transport::max_ports`
    TooManyPorts(HostId),
    /// a host without a port
    Unattached(HostId),
    /// a fiber from this optical circuit switch to another
    Fiber(OcsId),
    /// credits for a host that is on this optical circuit switch
    Credits(OcsId),
    /// `QueueDiscipline::Pfabric` with `Multipath::SourceRouting`
    Pfabric,
    /// the program of the switches does not go with the transport, the multipath or the wiring:
    /// `Program::check`
    Program(String),
    /// `reroute` of this switch by the routes of another one or of another network, or by some that
    /// were made before all switches, hosts and links were there, or before `Network::multipath`
    Routes(SwitchId),
    /// `link_speed` at this port asks for more than the link was made with, or is for a fiber to an
    /// optical circuit switch
    LinkSpeed(PortId),
    /// link layer retry on a link that corrupts every packet: none would get through
    Retry,
    Input(InputError),
}

impl From<InputError> for NetworkError {
    fn from(error: InputError) -> NetworkError {
        NetworkError::Input(error)
    }
}

impl std::fmt::Display for NetworkError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            NetworkError::TooMany(count) => {
                write!(
                    f,
                    "{count} switches or ports of a switch, and an address has room for 65,535"
                )
            }
            NetworkError::NoSuchSwitch(switch) => write!(f, "no switch {}", switch.0),
            NetworkError::NoSuchHost(host) => write!(f, "no host {}", host.0),
            NetworkError::NoSuchOcs(ocs) => write!(f, "no optical circuit switch {}", ocs.0),
            NetworkError::NoSuchPort(port) => {
                write!(f, "no port {port}, or port {port} joined to itself")
            }
            NetworkError::FatTree(ports) => {
                write!(
                    f,
                    "a fat tree of switches of {ports} ports, not an even number"
                )
            }
            NetworkError::Torus(size) => write!(f, "a torus with a ring of {size}, less than 2"),
            NetworkError::Cable(a, b) => write!(f, "a cable from host {a} to host {b}"),
            NetworkError::Lossless(switch, why) => {
                write!(f, "switch {} cannot be lossless: {why}", switch.0)
            }
            NetworkError::RotorSchedule(why) => write!(f, "a rotor schedule: {why}"),
            NetworkError::Cycle { slots } => {
                write!(
                    f,
                    "rotor switches that start over together after {slots} slots, more than {MAX_SLOTS}"
                )
            }
            NetworkError::Circuit(ocs, a, b) => {
                write!(
                    f,
                    "a circuit of optical circuit switch {} between ports {a} and {b}, whose fibers differ in speed",
                    ocs.0
                )
            }
            NetworkError::Queues(port, why) => write!(f, "queues of {port:?}: {why}"),
            NetworkError::Link(port, why) => write!(f, "link of {port:?}: {why}"),
            NetworkError::Asymmetric(a, b) => {
                write!(
                    f,
                    "asymmetric routes between switches {} and {}: source routing in a Clos wired alike everywhere has none",
                    a.0, b.0
                )
            }
            NetworkError::Ports(a, b) => {
                write!(
                    f,
                    "a flow from port 0 of host {} comes to another port of host {}, where its transport does not listen",
                    a.0, b.0
                )
            }
            NetworkError::TooManyPorts(host) => write!(
                f,
                "host {} has more ports than its transport can use",
                host.0
            ),
            NetworkError::Unattached(host) => write!(f, "host {} has no port", host.0),
            NetworkError::Fiber(ocs) => {
                write!(
                    f,
                    "a fiber from optical circuit switch {} to another",
                    ocs.0
                )
            }
            NetworkError::Credits(ocs) => {
                write!(
                    f,
                    "credits for a host on optical circuit switch {}, whose far end changes",
                    ocs.0
                )
            }
            NetworkError::Pfabric => write!(
                f,
                "the queues of pFabric tell flows apart by what source routing uses up"
            ),
            NetworkError::Program(why) => write!(f, "the program of the switches {why}"),
            NetworkError::Routes(switch) => {
                write!(f, "routes that are not those of switch {} here", switch.0)
            }
            NetworkError::LinkSpeed(port) => write!(
                f,
                "{port:?}: a link cannot get faster than it was made, and a fiber keeps its speed"
            ),
            NetworkError::Retry => {
                write!(f, "link layer retry on a link that corrupts every packet")
            }
            NetworkError::Input(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for NetworkError {}

/// so many switches, or ports of one, have an `Address`
fn fits(count: usize) -> Result<(), NetworkError> {
    match count < 1 << u16::BITS {
        true => Ok(()),
        false => Err(NetworkError::TooMany(count)),
    }
}

/// purposes of the streams of a switch: the salt of its hash, and its program. ports use
/// their numbers
const SALT: u32 = u32::MAX;
const PROGRAM: u32 = u32::MAX - 1;
/// what fibers lose, by the number of the optical circuit switch
const FIBER: u32 = u32::MAX - 2;
/// the order of packets that reach a node at one time
const TIES: u32 = u32::MAX - 3;
/// with the number of a port
const TURN: u32 = 1 << 31;

/// of all rotor switches together, in the cycle of a `routing_schedule`. each has two slices,
/// with routes for every switch
const MAX_SLOTS: u64 = 1 << 20;

impl<T: Transport, A: Application> Network<T, A> {
    /// `seed` is the one source of its randomness
    pub fn new(seed: u64) -> Network<T, A> {
        Network::with_program(seed, ())
    }
}

impl<T: Transport, A: Application<S::Message>, S: Program<T::Header>> Network<T, A, S> {
    /// every switch runs a clone of `program`
    pub fn with_program(seed: u64, program: S) -> Network<T, A, S> {
        Network {
            seed,
            program,
            programs: BTreeMap::new(),
            multipath: Multipath::Ecmp,
            clock_error: Duration::ZERO,
            buffer: None,
            cut_through: None,
            min_packet: 0,
            switches: Vec::new(),
            hosts: Vec::new(),
            cables: Vec::new(),
            ocs: Vec::new(),
            starts: Vec::new(),
            program_inputs: Vec::new(),
            reconfigurations: Vec::new(),
            failures: Failures::default(),
            detection_time: Duration::ZERO,
            dynamic_routing: false,
            reroutes: Vec::new(),
        }
    }

    /// for a program that is made from the network it runs in
    pub fn program(&mut self, program: S) {
        self.program = program;
    }

    /// `switch` runs `program`, whatever the others do
    pub fn switch_program(&mut self, switch: SwitchId, program: S) -> Result<(), NetworkError> {
        self.ports(switch)?;
        self.programs.insert(switch.0, program);
        Ok(())
    }

    /// ECMP unless told
    pub fn multipath(&mut self, multipath: Multipath) {
        self.multipath = multipath;
    }

    /// the queues of every switch share a buffer like this. without it each queue has its
    /// own size to itself
    #[track_caller]
    pub fn buffer(&mut self, buffer: Buffer) {
        buffer.check();
        self.buffer = Some(buffer);
    }

    /// switches cut through: each acts on a packet once its first `bytes` have arrived, and
    /// its latency counts from there. with 0 that is first bit in to first bit out, as chip
    /// makers give it. from a link slower than the fastest port of the switch it takes the
    /// whole packet first: a faster port would send bits that have not come.
    /// simplified: also where the packet leaves at a port no faster than that link
    pub fn cut_through(&mut self, bytes: u32) {
        self.cut_through = Some(bytes);
    }

    /// no packet will be shorter than `bytes`. the time these take on a link is then part of
    /// its lookahead, which matters where links are slow and short. more than the 64 of a pause
    /// frame count as 64. a run that sends a shorter packet ends with `Rule::ShortDelay`
    pub fn min_packet(&mut self, bytes: u32) {
        self.min_packet = bytes.min(CONTROL);
    }

    /// `latency`: from the last bit in to the egress queue
    #[track_caller]
    pub fn switch(&mut self, latency: Duration) -> SwitchId {
        check_span("latency", latency);
        self.switches.push((latency, Vec::new()));
        SwitchId(self.switches.len() as u32 - 1)
    }

    /// `queues` at both ends. two links where the directions differ: from `a` to `b`,
    /// then back
    pub fn link(
        &mut self,
        a: SwitchId,
        b: SwitchId,
        link: impl Into<[Link; 2]>,
        queues: &[Queue],
    ) -> Result<(), NetworkError> {
        self.ports(a)?;
        self.ports(b)?;
        let (a, b) = (CableEnd::Switch(a.0), CableEnd::Switch(b.0));
        self.cable(a, b, link.into(), [queues.to_vec(), queues.to_vec()]);
        Ok(())
    }

    /// a host with its first port at the next port of `switch`. queues: of the switch's
    /// port, then of the host's, whose last queue is for all classes from there on, so one
    /// queue is a FIFO for all. two links where the directions differ: to the host, then from
    /// it
    pub fn host(
        &mut self,
        switch: SwitchId,
        link: impl Into<[Link; 2]>,
        queues: (&[Queue], &[Queue]),
        transport: T,
        app: A,
    ) -> Result<HostId, NetworkError> {
        self.ports(switch)?;
        let host = self.unattached_host(transport, app);
        self.attach(host, switch, link, queues)?;
        Ok(host)
    }

    /// a host without a port: `attach` gives it one at a switch, and `fiber` one at an optical
    /// circuit switch
    pub fn unattached_host(&mut self, transport: T, app: A) -> HostId {
        let ports = Vec::new();
        self.hosts.push(HostConfig {
            ports,
            transport,
            app,
        });
        HostId(self.hosts.len() as u32 - 1)
    }

    /// one more port of `host`, at the next port of `switch`. returns where it attaches. link and
    /// queues as for `host`
    pub fn attach(
        &mut self,
        host: HostId,
        switch: SwitchId,
        link: impl Into<[Link; 2]>,
        (down, up): (&[Queue], &[Queue]),
    ) -> Result<Address, NetworkError> {
        let (port, index) = (self.ports(switch)?, self.index(host)?);
        fits(switch.0.max(port) as usize + 1)?;
        let ends = (CableEnd::Switch(switch.0), CableEnd::Host(index));
        self.cable(ends.0, ends.1, link.into(), [down.to_vec(), up.to_vec()]);
        self.hosts[index].ports.push((ends.0, port));
        Ok(Address::new(switch, port))
    }

    /// where port `port` of `host` attaches, if that is a switch
    pub fn address(&self, host: HostId, port: u32) -> Option<Address> {
        let ports = &self.hosts.get(host.0 as usize)?.ports;
        match ports.get(port as usize)? {
            (CableEnd::Switch(switch), port) => Some(Address::new(SwitchId(*switch), *port)),
            _ => None,
        }
    }

    /// a circuit it makes is dark for `reconfiguration`
    #[track_caller]
    pub fn ocs(&mut self, reconfiguration: Duration) -> OcsId {
        check_span("reconfiguration", reconfiguration);
        self.ocs.push(OcsConfig {
            reconfiguration,
            ports: Vec::new(),
            rotation: None,
            loss_of_signal: None,
        });
        OcsId(self.ocs.len() as u32 - 1)
    }

    /// switches and hosts detect loss of signal at `ocs`: a port there is down until a new circuit
    /// is lit and both receivers have locked, and does with its packets meanwhile what `packets`
    /// says. detection takes the latency of the switch, like all that comes in. without this
    /// a port sends on without a circuit
    pub fn detect_loss_of_signal(
        &mut self,
        ocs: OcsId,
        packets: WhileDown,
    ) -> Result<(), NetworkError> {
        self.ocs_mut(ocs)?.loss_of_signal = Some(packets);
        Ok(())
    }

    /// connects the next port of `device`, a switch or a host, to the next port of `ocs` and
    /// returns that port's number. `link` and `queues` are the direction from the device. its
    /// receiver needs `lock` once light returns
    #[track_caller]
    pub fn fiber(
        &mut self,
        device: impl Into<DeviceId>,
        ocs: OcsId,
        link: Link,
        queues: &[Queue],
        lock: Duration,
    ) -> Result<u32, NetworkError> {
        check_span("lock", lock);
        let end = match device.into() {
            DeviceId::Switch(switch) => CableEnd::Switch(switch.0),
            DeviceId::Host(host) => CableEnd::Host(self.index(host)?),
            DeviceId::Ocs(ocs) => return Err(NetworkError::Fiber(ocs)),
        };
        let path = Lightpath {
            end,
            lock,
            peer: None,
            management: false,
        };
        self.attach_to(ocs, path, link, queues)
    }

    /// a link from the next port of `switch` to `ocs`, for commands: `Asic::connect` and
    /// `Host::connect`
    pub fn management_link(
        &mut self,
        switch: SwitchId,
        ocs: OcsId,
        link: Link,
    ) -> Result<(), NetworkError> {
        let path = Lightpath {
            end: CableEnd::Switch(switch.0),
            lock: Duration::ZERO,
            peer: None,
            management: true,
        };
        // for commands from further away. those of `switch` itself take no queue
        let queue = Queue::new(1 << 16);
        self.attach_to(ocs, path, link, &[queue]).map(|_| ())
    }

    fn attach_to(
        &mut self,
        ocs: OcsId,
        path: Lightpath,
        link: Link,
        queues: &[Queue],
    ) -> Result<u32, NetworkError> {
        let near = path.end;
        if let CableEnd::Switch(switch) = near {
            self.ports(SwitchId(switch))?;
        }
        let ports = &mut self.ocs_mut(ocs)?.ports;
        let port = ports.len() as u32;
        ports.push(path);
        let far = CableEnd::Ocs(ocs.0, port);
        if let CableEnd::Host(host) = near {
            self.hosts[host].ports.push((far, port));
        }
        self.cable(near, far, [link; 2], [queues.to_vec(), Vec::new()]);
        Ok(port)
    }

    /// before the run. each port leaves the peer it had
    pub fn connect(&mut self, ocs: OcsId, a: u32, b: u32) -> Result<(), NetworkError> {
        self.check_circuit((ocs, a, b))?;
        let ports = &mut self.ocs_mut(ocs)?.ports;
        for port in [a, b] {
            if let Some(left) = ports[port as usize].peer.take() {
                ports[left as usize].peer = None;
            }
        }
        (ports[a as usize].peer, ports[b as usize].peer) = (Some(b), Some(a));
        Ok(())
    }

    /// `a` and `b` are ports of `ocs` that a circuit can join
    fn check_circuit(&self, (ocs, a, b): (OcsId, u32, u32)) -> Result<(), NetworkError> {
        let optical = self.ocs.get(ocs.0 as usize);
        let ports = &optical.ok_or(NetworkError::NoSuchOcs(ocs))?.ports;
        let is_lit = |port: u32| {
            ports
                .get(port as usize)
                .is_some_and(|path| !path.management)
        };
        match a != b && is_lit(a) && is_lit(b) {
            true => Ok(()),
            false => Err(NetworkError::NoSuchPort(a.max(b))),
        }
    }

    /// at `time`, `ocs` connects `port` to `peer`, or to nothing. connected to `peer`
    /// already, the circuit stays lit
    pub fn reconfigure(
        &mut self,
        time: Time,
        ocs: OcsId,
        port: u32,
        peer: Option<u32>,
    ) -> Result<(), NetworkError> {
        let ports = &self.ocs_mut(ocs)?.ports;
        let most = port.max(peer.unwrap_or(port));
        let light = |port: u32| {
            ports
                .get(port as usize)
                .is_some_and(|path| !path.management)
        };
        if peer == Some(port) || !light(port) || !light(peer.unwrap_or(port)) {
            return Err(NetworkError::NoSuchPort(most));
        }
        self.reconfigurations.push((time, ocs.0, port, peer));
        Ok(())
    }

    /// the link `port` sends on, for one that is not like the others
    pub fn link_from(&mut self, port: impl Into<PortId>) -> Result<&mut Link, NetworkError> {
        Ok(self.link_and_queues(port.into())?.0)
    }

    /// the queues of `port`
    pub fn queues_from(
        &mut self,
        port: impl Into<PortId>,
    ) -> Result<&mut Vec<Queue>, NetworkError> {
        Ok(self.link_and_queues(port.into())?.1)
    }

    fn link_and_queues(
        &mut self,
        port: PortId,
    ) -> Result<(&mut Link, &mut Vec<Queue>), NetworkError> {
        let (end, port) = self.locate(port)?;
        let sides = (self.cables.iter_mut()).flat_map(|cable| {
            let sides = cable.links.iter_mut().zip(&mut cable.queues);
            cable.ends.iter().zip(sides)
        });
        let mut from_here = sides.filter(|(near, _)| **near == end);
        let (_, side) = from_here.nth(port as usize).expect("each port has a cable");
        Ok(side)
    }

    /// the other end of the cable at `port`, which there is, and its port there
    fn far_end(&self, port: PortId) -> (CableEnd, u32) {
        let (near, port) = match port {
            PortId::Host(host, port) => return self.hosts[host.0 as usize].ports[port as usize],
            PortId::Switch(switch, port) => (switch.0, port),
        };
        let ports = &self.switches[near as usize].1;
        let far = ports[port as usize];
        let at = match far {
            CableEnd::Host(host) => {
                let mut ports = self.hosts[host].ports.iter();
                ports.position(|far| *far == (CableEnd::Switch(near), port))
            }
            CableEnd::Switch(far) => {
                // cables between the same two switches are in one order at both
                let earlier = ports[..port as usize].iter();
                let earlier = earlier.filter(|end| **end == CableEnd::Switch(far)).count();
                let back = self.switches[far as usize].1.iter().enumerate();
                let mut back = back.filter(|(_, end)| **end == CableEnd::Switch(near));
                back.nth(earlier).map(|(port, _)| port)
            }
            CableEnd::Ocs(_, port) => Some(port as usize),
        };
        (far, at.expect("a cable has two ends") as u32)
    }

    fn locate(&self, port: PortId) -> Result<(CableEnd, u32), NetworkError> {
        let (end, port, ports) = match port {
            PortId::Switch(switch, port) => (CableEnd::Switch(switch.0), port, self.ports(switch)?),
            PortId::Host(host, port) => {
                let host = self.index(host)?;
                let ports = self.hosts[host].ports.len();
                (CableEnd::Host(host), port, ports as u32)
            }
        };
        match port < ports {
            true => Ok((end, port)),
            false => Err(NetworkError::NoSuchPort(port)),
        }
    }

    /// input event for the application of `host`
    pub fn start(&mut self, time: Time, host: HostId, input: A::Input) -> Result<(), NetworkError> {
        let host = self.index(host)?;
        self.starts.push((time, host, input));
        Ok(())
    }

    /// input event for the program of `switch`
    pub fn program_input(
        &mut self,
        time: Time,
        switch: SwitchId,
        input: S::Input,
    ) -> Result<(), NetworkError> {
        self.ports(switch)?;
        self.program_inputs.push((time, switch.0, input));
        Ok(())
    }

    fn index(&self, host: HostId) -> Result<usize, NetworkError> {
        match (host.0 as usize) < self.hosts.len() {
            true => Ok(host.0 as usize),
            false => Err(NetworkError::NoSuchHost(host)),
        }
    }

    fn ports(&self, switch: SwitchId) -> Result<u32, NetworkError> {
        let (_, ports) = self
            .switches
            .get(switch.0 as usize)
            .ok_or(NetworkError::NoSuchSwitch(switch))?;
        Ok(ports.len() as u32)
    }

    fn ocs_mut(&mut self, ocs: OcsId) -> Result<&mut OcsConfig, NetworkError> {
        self.ocs
            .get_mut(ocs.0 as usize)
            .ok_or(NetworkError::NoSuchOcs(ocs))
    }

    fn cable(&mut self, a: CableEnd, b: CableEnd, links: [Link; 2], queues: [Vec<Queue>; 2]) {
        for (near, far) in [(a, b), (b, a)] {
            if let CableEnd::Switch(switch) = near {
                self.switches[switch as usize].1.push(far);
            }
        }
        let ends = [a, b];
        self.cables.push(Cable {
            ends,
            links,
            queues,
        });
    }

    /// switch latency at `end`
    fn latency(&self, end: CableEnd) -> Duration {
        match end {
            CableEnd::Switch(switch) => self.switches[switch as usize].0,
            CableEnd::Host(_) | CableEnd::Ocs(..) => Duration::ZERO,
        }
    }

    /// the ports of hosts that are on optical circuit switches, by host and then by port: which
    /// port they are on there
    fn endpoints(&self) -> impl Iterator<Item = (u32, u32)> {
        let ports = self.hosts.iter().flat_map(|host| &host.ports);
        ports.filter_map(|(end, _)| match end {
            CableEnd::Ocs(ocs, port) => Some((*ocs, *port)),
            _ => None,
        })
    }

    /// by host and port, where it attaches. one of `endpoints` has a number of its own after those
    /// of the switches, as a switch with one port: packets find their way to it like that
    fn addresses(&self) -> Vec<Vec<Address>> {
        let mut endpoints = (self.switches.len() as u32..).map(SwitchId);
        let mut address = |(end, port): &(CableEnd, u32)| match end {
            CableEnd::Switch(switch) => Address::new(SwitchId(*switch), *port),
            _ => Address::new(endpoints.next().expect("one for each"), 0),
        };
        let hosts = self.hosts.iter();
        (hosts.map(|host| host.ports.iter().map(&mut address).collect())).collect()
    }

    /// what is at the far end of the link or circuit of each port of a switch, if that is a
    /// switch: its number, and the port there
    fn switch_peers(&self) -> Vec<Vec<Option<(u32, u32)>>> {
        let ports = |(_, ports): &(_, Vec<CableEnd>)| vec![None; ports.len()];
        let mut far: Vec<Vec<_>> = self.switches.iter().map(ports).collect();
        let mut fibers = vec![Vec::new(); self.ocs.len()];
        let mut next = vec![0; self.switches.len()];
        let mut join = |a: (u32, u32), b: (u32, u32)| {
            far[a.0 as usize][a.1 as usize] = Some(b);
            far[b.0 as usize][b.1 as usize] = Some(a);
        };
        for cable in &self.cables {
            let ends = cable.ends.map(|end| match end {
                CableEnd::Switch(switch) => {
                    let port = &mut next[switch as usize];
                    *port += 1;
                    Some((switch, *port - 1))
                }
                CableEnd::Host(_) | CableEnd::Ocs(..) => None,
            });
            match (ends, cable.ends[1]) {
                ([Some(a), Some(b)], _) => join(a, b),
                ([near, None], CableEnd::Ocs(ocs, _)) => fibers[ocs as usize].push(near),
                _ => {}
            }
        }
        for (optical, fibers) in self.ocs.iter().zip(fibers) {
            for (port, path) in optical.ports.iter().enumerate() {
                let peer = path.peer.and_then(|peer| fibers[peer as usize]);
                if let (Some(a), Some(b)) = (fibers[port], peer) {
                    join(a, b);
                }
            }
        }
        far
    }

    /// every path between two switches with hosts is the same in both directions
    fn check_symmetry(&self, routes: &[Routes], directory: &Directory) -> Result<(), NetworkError> {
        let far = self.switch_peers();
        let edges: Vec<u32> = self.edges().into_iter().collect();
        let hop = |at: u32, to: u32, path: u32| {
            let (port, path) = routes[at as usize].step(to, path)?;
            Some(((at, port), far[at as usize][port as usize]?, path))
        };
        // the hops of path `path` from `a` to `b`, and back
        let symmetric = |a: u32, b: u32, path: u32| {
            let (mut at, mut rest, mut hops) = (a, path, Vec::new());
            while at != b {
                let Some((near, far, path)) = hop(at, b, rest) else {
                    return false;
                };
                hops.push((near, far));
                (at, rest) = (far.0, path);
            }
            rest = path;
            hops.into_iter().rev().all(|(near, far)| {
                let back = hop(far.0, a, rest);
                back.is_some_and(|(from, to, path)| {
                    rest = path;
                    (from, to) == (far, near)
                })
            })
        };
        for (number, a) in edges.iter().enumerate() {
            for b in &edges[number + 1..] {
                let at = |switch| Address::new(SwitchId(switch), 0);
                let paths = directory.paths(at(*a), at(*b));
                let source_routed = self.multipath == Multipath::SourceRouting;
                if paths > 1 && !source_routed || !(0..paths).all(|path| symmetric(*a, *b, path)) {
                    return Err(NetworkError::Asymmetric(SwitchId(*a), SwitchId(*b)));
                }
            }
        }
        Ok(())
    }

    /// by optical circuit switch and port: the number of the switch at its far end, or the one that
    /// a host has there in `addresses`
    fn fibers(&self) -> Vec<Vec<u32>> {
        let number = |port: &Lightpath| match port.end {
            CableEnd::Switch(switch) => switch,
            _ => u32::MAX,
        };
        let ports = |optical: &OcsConfig| optical.ports.iter().map(number).collect();
        let mut fibers: Vec<Vec<u32>> = self.ocs.iter().map(ports).collect();
        for (number, (ocs, port)) in (self.switches.len() as u32..).zip(self.endpoints()) {
            fibers[ocs as usize][port as usize] = number;
        }
        fibers
    }

    /// by such a number: the network it is part of, named by the first in it. cables join two, and
    /// so do optical circuit switches
    fn planes(&self) -> Vec<u32> {
        // one before it that it is joined to, or itself. the end of the chain names the plane
        let count = self.switches.len() + self.endpoints().count();
        let mut before: Vec<u32> = (0..count as u32).collect();
        let first = |before: &mut [u32], mut switch: u32| {
            while before[switch as usize] != switch {
                let next = before[before[switch as usize] as usize];
                before[switch as usize] = next;
                switch = next;
            }
            switch
        };
        let cables = self.cables.iter().filter_map(|cable| match cable.ends {
            [CableEnd::Switch(a), CableEnd::Switch(b)] => Some([a, b]),
            _ => None,
        });
        let fibers = self.ocs.iter().zip(self.fibers());
        let fibers = fibers.flat_map(|(optical, fibers)| {
            let lit = optical.ports.iter().map(|port| !port.management);
            let mut lit = fibers.into_iter().zip(lit).filter(|(_, lit)| *lit);
            let first = lit.next();
            lit.zip(first.into_iter().cycle())
                .map(|((a, _), (b, _))| [a, b])
        });
        for pair in cables.chain(fibers) {
            let [a, b] = pair.map(|switch| first(&mut before, switch));
            before[a.max(b) as usize] = a.min(b);
        }
        let switches = 0..count as u32;
        switches.map(|switch| first(&mut before, switch)).collect()
    }

    /// a transport that knows port 0 alone does not hear what comes to another port of its host. so
    /// no host may have such a port in a network that port 0 of another is in
    fn check_ports(&self, plane_of: &[u32]) -> Result<(), NetworkError> {
        let plane = |address: &Address| plane_of[address.switch().0 as usize];
        let hosts = self.addresses();
        let mut first: BTreeMap<u32, HostId> = BTreeMap::new();
        for (host, addresses) in (0..).map(HostId).zip(&hosts) {
            if let Some(address) = addresses.first() {
                first.entry(plane(address)).or_insert(host);
            }
        }
        for (number, addresses) in hosts.iter().enumerate() {
            let host = HostId(number as u32);
            if let Some(most) = self.hosts[number].transport.max_ports() {
                if addresses.len() > most as usize {
                    return Err(NetworkError::TooManyPorts(host));
                }
                continue;
            }
            let own = addresses.first().map(plane);
            for address in addresses.iter().skip(1) {
                if own != Some(plane(address))
                    && let Some(other) = first.get(&plane(address))
                {
                    return Err(NetworkError::Ports(*other, host));
                }
            }
        }
        Ok(())
    }

    fn check_size(&self) -> Result<(), NetworkError> {
        let ports = self.switches.iter().map(|(_, ports)| ports.len());
        let switches = self.switches.len() + self.endpoints().count();
        fits(ports.fold(switches, usize::max))
    }

    /// the link and the queues of each port
    fn check_cables(&self) -> Result<(), NetworkError> {
        let none = Classes::default();
        let lossless = self
            .buffer
            .map(|buffer| (buffer.paused(), buffer.credited()));
        let (paused, credited) = lossless.unwrap_or_default();
        // of each node: ports so far, and the classes that one of them has a queue for
        let mut switches = vec![(0, none); self.switches.len()];
        let mut hosts = vec![(0, none); self.hosts.len()];
        for (near, _, link, queues) in self.cables.iter().flat_map(Cable::directions) {
            let (port, fifo, (ports, classes)) = match near {
                CableEnd::Switch(switch) => {
                    let node = &mut switches[switch as usize];
                    // pauses and credits are told which packet left by its place in the queue
                    ((SwitchId(switch), node.0).into(), paused | credited, node)
                }
                CableEnd::Host(host) => {
                    let node = &mut hosts[host];
                    ((HostId(host as u32), node.0).into(), none, node)
                }
                CableEnd::Ocs(..) => continue,
            };
            check_link(link).map_err(|why| NetworkError::Link(port, why))?;
            check_queues(queues).map_err(|why| NetworkError::Queues(port, why))?;
            if !are_fifo(queues, fifo) {
                let why = "a lossless class is first in, first out, and trimming leaves it alone";
                return Err(NetworkError::Queues(port, why));
            }
            *ports += 1;
            *classes = *classes | Classes::range(0..=queues.len() as u8 - 1);
        }
        // what it has none of, if it has a port
        let lacks = |ports: u32, classes: Classes| {
            let credits = credited & classes == credited;
            let pauses = paused == none || paused & classes != none;
            match (ports, credits, pauses) {
                (0, ..) | (_, true, true) => None,
                (_, false, _) => Some("no port has a queue for one of cbfc.classes"),
                _ => Some("no port has a queue for any of pfc.classes"),
            }
        };
        for (switch, (ports, classes)) in (0..).zip(switches) {
            if let Some(why) = lacks(ports, classes) {
                return Err(NetworkError::Lossless(SwitchId(switch), why));
            }
        }
        for (host, (ports, classes)) in (0..).zip(hosts) {
            if let Some(why) = lacks(ports, classes | paused) {
                return Err(NetworkError::Queues((HostId(host), 0).into(), why));
            }
        }
        Ok(())
    }

    /// pFabric's queue tells flows apart by entropy values, which source routing uses up
    fn check_pfabric(&self) -> Result<(), NetworkError> {
        let mut queues = self
            .cables
            .iter()
            .flat_map(|cable| cable.queues.iter().flatten());
        match self.multipath == Multipath::SourceRouting
            && queues.any(|queue| queue.discipline == QueueDiscipline::Pfabric)
        {
            true => Err(NetworkError::Pfabric),
            false => Ok(()),
        }
    }

    fn check_retries(&self) -> Result<(), NetworkError> {
        let mut links = self.cables.iter().flat_map(|cable| &cable.links);
        match links.any(|link| link.retry.is_some() && link.loss == LossModel::ALL) {
            true => Err(NetworkError::Retry),
            false => Ok(()),
        }
    }

    fn graph(&self) -> Graph<'_> {
        let peers = |optical: &OcsConfig| optical.ports.iter().map(|port| port.peer).collect();
        Graph {
            seed: self.seed,
            multipath: self.multipath,
            switches: &self.switches,
            fibers: self.fibers(),
            endpoints: self.endpoints().collect(),
            circuits: self.ocs.iter().map(peers).collect(),
            down: BTreeSet::new(),
            network: self.fingerprint(),
        }
    }

    /// of all that routes follow from but the state of links. another network has another one, and
    /// so has this one before all its links are there
    fn fingerprint(&self) -> u64 {
        let word = |end: &CableEnd| match *end {
            CableEnd::Switch(switch) => switch.into(),
            CableEnd::Host(host) => 1 << 62 | host as u64,
            CableEnd::Ocs(ocs, port) => 1 << 63 | u64::from(ocs) << 32 | u64::from(port),
        };
        let mut words = vec![self.multipath as u64, self.switches.len() as u64];
        for (_, ports) in &self.switches {
            words.push(ports.len() as u64);
            words.extend(ports.iter().map(word));
        }
        for optical in &self.ocs {
            words.push(optical.ports.len() as u64);
            words.extend(optical.ports.iter().map(|port| word(&port.end)));
        }
        hash(&words, self.seed)
    }

    /// the switches that have hosts
    fn edges(&self) -> BTreeSet<u32> {
        let ports = self.hosts.iter().flat_map(|host| &host.ports);
        let switches = ports.filter_map(|(end, _)| match end {
            CableEnd::Switch(switch) => Some(*switch),
            _ => None,
        });
        switches.collect()
    }

    /// what switches need routes to: those with hosts, and hosts that are on an optical circuit
    /// switch together with a switch
    fn destinations(&self) -> BTreeSet<u32> {
        let plane_of = self.planes();
        let (switches, endpoints) = plane_of.split_at(self.switches.len());
        let planes: BTreeSet<u32> = switches.iter().copied().collect();
        let endpoints = (switches.len() as u32..).zip(endpoints);
        let near = endpoints.filter(|(_, plane)| planes.contains(plane));
        let mut destinations = self.edges();
        destinations.extend(near.map(|(number, _)| number));
        destinations
    }

    /// the routes of every switch by number, as a routing protocol has them once it knows of
    /// `links`. to be called when all switches, hosts and links are there. a program can hold
    /// several (`Asic::set_routes`), and `reroute` lets some take effect at a time
    pub fn routes(&self, links: &LinkState) -> Result<Vec<Routes>, NetworkError> {
        let mut graph = self.graph();
        for (ocs, a, b) in &links.circuits {
            self.check_circuit((*ocs, *a, *b))?;
            graph.connect(ocs.0, *a, Some(*b));
        }
        let mut down = links.down.clone();
        for switch in &links.switches_down {
            let ports = 0..self.ports(*switch)?;
            down.extend(ports.map(|port| PortId::Switch(*switch, port)));
        }
        for port in down {
            for end in [self.locate(port)?, self.far_end(port)] {
                match end {
                    (CableEnd::Switch(switch), port) => {
                        graph.down.insert((switch, port));
                    }
                    (CableEnd::Ocs(ocs, port), _) => graph.connect(ocs, port, None),
                    (CableEnd::Host(_), _) => {}
                }
            }
        }
        let builders = graph.builders(self.destinations(), |_, _| ());
        Ok(graph.finish(builders, &mut BTreeSet::new()))
    }

    /// routes will change in the run by an `Input::Reroute` that it is given as it goes on. a
    /// switch refuses that otherwise, as it may be run in two parts
    pub fn dynamic_routing(&mut self) {
        self.dynamic_routing = true;
    }

    /// `switch` forwards by `routes` from `time` on, which are its own of `Network::routes`. what
    /// hosts know of paths stays as it was
    pub fn reroute(
        &mut self,
        time: Time,
        switch: SwitchId,
        routes: Routes,
    ) -> Result<(), NetworkError> {
        self.ports(switch)?;
        if routes.switch() != switch {
            return Err(NetworkError::Routes(switch));
        }
        self.reroutes.push((time, switch.0, routes));
        Ok(())
    }

    /// the routes of every switch before the run, and what hosts know of them
    fn initial_routes(&self) -> (Vec<Routes>, Directory) {
        let ports: Vec<u32> = (self.switches.iter())
            .map(|(_, ports)| ports.len() as u32)
            .collect();
        let mut directory = Directory::new(&self.addresses(), &ports, self.multipath);
        let graph = self.graph();
        let found = |to, paths: &[u32]| directory.set_paths(to, paths);
        let builders = graph.builders(self.destinations(), found);
        let routes = graph.finish(builders, &mut BTreeSet::new());
        (routes, directory)
    }

    fn wiring(&self, planes: Vec<u32>) -> Wiring {
        let graph = self.graph();
        let switches = 0..planes.len() as u32;
        let neighbors = switches.map(|switch| graph.by_port(switch).collect());
        Wiring::new(neighbors.collect(), planes)
    }

    /// per optical circuit switch, where its management ports attach
    fn management(&self) -> Vec<Vec<Address>> {
        let mut ocs = vec![Vec::new(); self.ocs.len()];
        for (switch, (_, ports)) in (0..).map(SwitchId).zip(&self.switches) {
            for (port, far) in (0..).zip(ports) {
                if let CableEnd::Ocs(number, at) = *far
                    && self.ocs[number as usize].ports[at as usize].management
                {
                    ocs[number as usize].push(Address::new(switch, port));
                }
            }
        }
        ocs
    }

    /// `ocs` goes through matchings in turn, in 1 day at most. before `RotorSchedule::first` it has
    /// the first of them
    pub fn rotate(&mut self, ocs: OcsId, rotation: RotorSchedule) -> Result<(), NetworkError> {
        let optical = self.ocs_mut(ocs)?;
        let ports = optical.ports.len();
        let RotorSchedule {
            first,
            slot,
            matchings,
        } = &rotation;
        let data: Vec<bool> = optical.ports.iter().map(|port| !port.management).collect();
        let well_made = |peers: &Vec<Option<u32>>| {
            let mutual = |((port, data), peer): ((u32, &bool), &Option<u32>)| {
                peer.is_none_or(|peer| {
                    let back = peers.get(peer as usize).copied().flatten();
                    *data && peer != port && back == Some(port)
                })
            };
            peers.len() == ports && (0..).zip(&data).zip(peers).all(mutual)
        };
        let cycle = u128::from(slot.as_ps()) * matchings.len() as u128;
        let rules = [
            (!matchings.is_empty(), "it has no matching"),
            (*slot > Duration::ZERO, "slot is 0"),
            (
                cycle <= DAY.as_ps().into(),
                "its slots take more than 1 day",
            ),
            (first.as_ps() <= slot.as_ps(), "first is later than a slot"),
            (
                matchings.iter().all(well_made),
                "a matching has a peer or none for each port, mutually, and none for a management port",
            ),
        ];
        if let Some((_, why)) = rules.iter().find(|(holds, _)| !holds) {
            return Err(NetworkError::RotorSchedule(why));
        }
        for (port, peer) in optical.ports.iter_mut().zip(&matchings[0]) {
            port.peer = *peer;
        }
        optical.rotation = Some(rotation);
        Ok(())
    }

    /// the clocks of switches and hosts are off by `error` at most, as in `Clocked`. what
    /// `circuit_schedule` and `routing_schedule` compute leaves so much of every circuit unused at
    /// its start and at its end
    #[track_caller]
    pub fn clock_error(&mut self, error: Duration) {
        check_span("error", error);
        self.clock_error = error;
    }

    /// the circuits of every switch over the schedules given by `rotate`, for `RotorLb`
    pub fn circuit_schedule(&self) -> CircuitSchedule {
        let fibers = self.fibers();
        let uplink = |(port, end): (u32, &CableEnd)| {
            let CableEnd::Ocs(ocs, at) = *end else {
                return None;
            };
            let optical = &self.ocs[ocs as usize];
            let rotation = optical.rotation.as_ref()?;
            let far = |port: u32| SwitchId(fibers[ocs as usize][port as usize]);
            let lock = optical.ports[at as usize].lock;
            Some(Uplink {
                port,
                first: rotation.first,
                slot: rotation.slot,
                dark: optical.reconfiguration + lock + self.clock_error,
                early: self.clock_error,
                peers: (rotation.matchings.iter())
                    .map(|peers| peers[at as usize].map(far))
                    .collect(),
            })
        };
        let uplinks = |(_, ends): &(_, Vec<CableEnd>)| (0..).zip(ends).filter_map(uplink).collect();
        let switches = self.switches.iter().map(uplinks);
        let hosts = (self.endpoints())
            .map(|(ocs, port)| uplink((0, &CableEnd::Ocs(ocs, port))).into_iter().collect());
        CircuitSchedule {
            uplinks: switches.chain(hosts).collect(),
        }
    }

    /// the routes of every switch over the schedule given by `rotate`, for the program
    /// `ScheduledRouting`. a packet that comes into the network is sent over circuits that
    /// are lit and will last for `guard` at least
    #[track_caller]
    pub fn routing_schedule(&self, guard: Duration) -> Result<RoutingSchedule, NetworkError> {
        check_span("guard", guard);
        let guard = guard + self.clock_error;
        let dark = |optical: &OcsConfig| {
            let lock = optical.ports.iter().map(|port| port.lock).max();
            optical.reconfiguration + lock.unwrap_or(Duration::ZERO) + self.clock_error
        };
        let turning = self.ocs.iter().filter(|optical| !optical.ports.is_empty());
        let rotations =
            turning.filter_map(|optical| Some((optical.rotation.as_ref()?, dark(optical))));
        let rotations: Vec<(&RotorSchedule, Duration)> = rotations.collect();
        // all start over together after this
        let cycle = rotations.iter().try_fold(1u64, |cycle, (rotation, _)| {
            let own = (rotation.slot.as_ps()).checked_mul(rotation.matchings.len() as u64)?;
            (cycle / gcd(cycle, own)).checked_mul(own)
        });
        let cycle = match (rotations.is_empty(), cycle) {
            (true, _) => Err("no optical circuit switch has one"),
            (_, Some(cycle)) if cycle <= DAY.as_ps() => Ok(cycle),
            _ => Err("all of them together take more than 1 day to start over"),
        };
        let cycle = cycle.map_err(NetworkError::RotorSchedule)?;
        let slots = rotations.iter().map(|(all, _)| cycle / all.slot.as_ps());
        let slots = slots.fold(0, u64::saturating_add);
        if slots > MAX_SLOTS {
            return Err(NetworkError::Cycle { slots });
        }
        let mut starts = BTreeSet::new();
        for (rotation, dark) in &rotations {
            for slot in 0..cycle / rotation.slot.as_ps() {
                let ends = rotation.first.as_ps() + slot * rotation.slot.as_ps();
                starts.insert((ends + dark.as_ps()) % cycle);
                starts.insert((ends + cycle - guard.as_ps() % cycle) % cycle);
            }
        }
        // where the last rotor is lit that is dark there in later cycles
        let opening = rotations.iter().map(|(rotation, dark)| {
            (rotation.first + *dark)
                .as_ps()
                .saturating_sub(rotation.slot.as_ps())
        });
        let opening = opening.max().unwrap_or(0);
        let mut openings = BTreeSet::from([0]);
        openings.extend(starts.range(..opening));
        openings.retain(|start| *start < opening);
        let edges = self.destinations();
        let mut tables = BTreeSet::new();
        let mut graph = self.graph();
        let mut routes = Vec::new();
        let first = openings.iter().map(|start| (*start, true));
        for (start, first) in first.chain(starts.iter().map(|start| (*start, false))) {
            for (optical, circuits) in self.ocs.iter().zip(&mut graph.circuits) {
                let Some(rotation) = &optical.rotation else {
                    continue;
                };
                let (at, held) = match first {
                    true => rotation.at(Time::from_ps(start)),
                    false => rotation.at(Time::from_ps(start + cycle)),
                };
                let lit = held >= dark(optical) || first && start < rotation.first.as_ps();
                let lasts = lit && held + guard < rotation.slot;
                circuits.clone_from(&rotation.matchings[at]);
                if !lasts {
                    circuits.fill(None);
                }
            }
            let builders = graph.builders(edges.iter().copied(), |_, _| ());
            routes.push(graph.finish(builders, &mut tables));
        }
        Ok(RoutingSchedule {
            opening: (
                Time::from_ps(opening),
                openings.into_iter().map(Time::from_ps).collect(),
            ),
            cycle: Duration::from_ps(cycle),
            starts: starts.into_iter().map(Duration::from_ps).collect(),
            routes,
        })
    }

    /// whether each switch can keep its lossless classes
    fn check_lossless(&self) -> Result<(), NetworkError> {
        let lossless = |buffer: &Buffer| buffer.pfc.is_some() || buffer.cbfc.is_some();
        let Some(buffer) = self.buffer.filter(lossless) else {
            return Ok(());
        };
        for (switch, (_, ports)) in (0..).zip(&self.switches) {
            let refused = |why| Err(NetworkError::Lossless(SwitchId(switch), why));
            if ports.iter().any(|far| matches!(far, CableEnd::Ocs(..))) {
                let why = "a fiber leads from it to one switch now and to another later, which \
                    knows nothing of the first one's pauses and credits";
                return refused(why);
            }
            if buffer.reserved(ports.len()) > buffer.size {
                return refused("its buffer has less room than the cbfc.limit of its ports");
            }
        }
        // who hands out the credits changes with the circuit
        match self.endpoints().next().filter(|_| buffer.cbfc.is_some()) {
            Some((ocs, _)) => Err(NetworkError::Credits(OcsId(ocs))),
            None => Ok(()),
        }
    }

    fn check_reroutes(&self) -> Result<(), NetworkError> {
        let network = self.fingerprint();
        let other = |(_, _, routes): &&(_, _, Routes)| !routes.is_for(network);
        match self.reroutes.iter().find(other) {
            Some((_, switch, _)) => Err(NetworkError::Routes(SwitchId(*switch))),
            None => Ok(()),
        }
    }

    /// the circuits that routes are made from. a command is carried out whatever it asks for, and
    /// means the same before the run and in it
    fn check_circuits(&self) -> Result<(), NetworkError> {
        let mut speeds: Vec<Vec<Speed>> = vec![Vec::new(); self.ocs.len()];
        for cable in &self.cables {
            if let CableEnd::Ocs(ocs, _) = cable.ends[1] {
                speeds[ocs as usize].push(cable.links[0].speed);
            }
        }
        for (ocs, (optical, speeds)) in (0..).zip(self.ocs.iter().zip(speeds)) {
            let peers = optical.ports.iter().map(|port| port.peer);
            let matchings = optical.rotation.iter().flat_map(|all| &all.matchings);
            let pairs = ((0..).zip(peers))
                .chain(matchings.flat_map(|peers| (0..).zip(peers.iter().copied())));
            for (port, peer) in pairs {
                if let Some(peer) = peer
                    && speeds[port as usize] != speeds[peer as usize]
                {
                    return Err(NetworkError::Circuit(OcsId(ocs), port, peer));
                }
            }
        }
        Ok(())
    }

    /// nodes: switches by number, then hosts by `HostId`, then optical circuit switches
    /// by number
    pub fn build(mut self) -> Result<(NetworkInputs<T, A, S>, NodeMap), NetworkError>
    where
        T: MessageHandler<<S as Program<<T as Transport>::Header>>::Message>,
    {
        let cbfc = self.buffer.and_then(|buffer| buffer.cbfc);
        self.check_size()?;
        self.check_cables()?;
        self.check_lossless()?;
        self.check_circuits()?;
        self.check_pfabric()?;
        self.check_retries()?;
        let planes = self.planes();
        self.check_ports(&planes)?;
        if let Some(host) = self.hosts.iter().position(|host| host.ports.is_empty()) {
            return Err(NetworkError::Unattached(HostId(host as u32)));
        }
        let (routes, directory) = self.initial_routes();
        self.check_reroutes()?;
        let directory = directory.wired(self.wiring(planes), self.management());
        if T::NEEDS_SYMMETRIC_ROUTES {
            self.check_symmetry(&routes, &directory)?;
        }
        if T::NEEDS_SYMMETRIC_ROUTES && S::SELECTS_NEXT_HOPS {
            let why = "picks next hops itself, and the transport needs symmetric routes";
            return Err(NetworkError::Program(why.into()));
        }
        if S::READS_ENTROPY && self.multipath == Multipath::SourceRouting {
            let why = "tells flows apart by entropy values, which source routing uses up";
            return Err(NetworkError::Program(why.into()));
        }
        let all = (self.programs.len() < self.switches.len()).then_some(&self.program);
        for program in all.into_iter().chain(self.programs.values()) {
            program.check(&directory).map_err(NetworkError::Program)?;
        }
        let directory = Arc::new(directory);
        let (hosts, circuits) = (self.switches.len(), self.switches.len() + self.hosts.len());
        let node = |end: CableEnd| match end {
            CableEnd::Switch(switch) => NodeId(switch),
            CableEnd::Host(host) => NodeId((hosts + host) as u32),
            CableEnd::Ocs(ocs, _) => NodeId(circuits as u32 + ocs),
        };

        // by switch: what 8 bytes take at its fastest port
        let mut fastest = vec![Duration::MAX; self.switches.len()];
        for (near, _, link, _) in self.cables.iter().flat_map(Cable::directions) {
            if let CableEnd::Switch(switch) = near {
                let least = &mut fastest[switch as usize];
                *least = link.speed.time(8).min(*least);
            }
        }

        // by switch: what `Multipath::RoundRobin` begins with for the packets of each link
        let mut turns: Vec<Vec<u16>> = vec![Vec::new(); self.switches.len()];
        let mut profiles = Profiles::default();
        // per switch and then per host
        let mut ports: Vec<Vec<Port<S::Shim>>> = Vec::new();
        ports.resize_with(self.switches.len() + self.hosts.len(), Vec::new);
        let mut fibers: Vec<Vec<Fiber>> = vec![Vec::new(); self.ocs.len()];
        // both ways of a cable next to each other
        let mut edges: Vec<(CableEnd, Direction)> = Vec::new();
        // both ways of a cable next to each other, with credits: how long it is from when a packet
        // leaves a buffer until its credits can be used, and CF_min_timer
        let mut updates: Vec<(Duration, Duration)> = Vec::new();
        let mut dark = Vec::new();
        for cable in &self.cables {
            // what one way has on top is time its end takes
            let propagation = cable.links[0].delay.min(cable.links[1].delay);
            for (near, far, link, queues) in cable.directions() {
                let link = Link {
                    delay: link.delay + self.latency(far),
                    ..*link
                };
                let unit = match near {
                    CableEnd::Switch(switch) => switch as usize,
                    CableEnd::Host(host) => self.switches.len() + host,
                    CableEnd::Ocs(ocs, port) => {
                        if let CableEnd::Switch(far) = far {
                            turns[far as usize].push(0);
                        }
                        // the light that comes in is that of the switch
                        let sent = cable.links[0];
                        let path = &self.ocs[ocs as usize].ports[port as usize];
                        fibers[ocs as usize].push(Fiber {
                            speed: sent.speed,
                            preamble: sent.preamble,
                            delay: link.delay,
                            latency: self.latency(far),
                            lock: path.lock,
                            loss: link.loss,
                            management: path.management,
                        });
                        let (from, minimum) = ((None, 0), link.delay);
                        edges.push((near, Direction { from, minimum }));
                        continue;
                    }
                };
                let number = ports[unit].len() as u32;
                if let Some(cbfc) = cbfc {
                    let takes = |bytes: u32| link.speed.time(bytes.into());
                    let gap = takes(SET.max(cbfc.cf_min_timer));
                    updates.push((takes(SET) + propagation + cbfc.latency * 2, gap));
                }
                if let CableEnd::Ocs(ocs, port) = far
                    && let optical = &self.ocs[ocs as usize]
                    && let path = &optical.ports[port as usize]
                    && let (Some(packets), None, false) =
                        (optical.loss_of_signal, path.peer, path.management)
                {
                    dark.push((node(near), number, packets));
                }
                if let CableEnd::Switch(far) = far {
                    let turn = Random::new(self.seed, unit as u32, number ^ TURN).next();
                    turns[far as usize].push(turn as u16);
                }
                let head = match far {
                    CableEnd::Switch(far) if link.speed.time(8) <= fastest[far as usize] => {
                        self.cut_through
                    }
                    _ => None,
                };
                let least = match self.min_packet.min(head.unwrap_or(u32::MAX)) {
                    0 => Duration::ZERO,
                    bytes => link.speed.time((link.preamble + bytes).into()),
                };
                let switch = match near {
                    CableEnd::Switch(switch) => Some(switch),
                    _ => None,
                };
                let (from, minimum) = ((switch, number), link.delay + least);
                edges.push((near, Direction { from, minimum }));
                let random = Random::new(self.seed, unit as u32, number);
                let profile = Profile::new(link, queues).taking(least);
                let profile = match (far, head) {
                    (_, Some(bytes)) => profile.cut_through(bytes),
                    (CableEnd::Host(_), _) => profile.facing_host(),
                    _ => profile,
                };
                ports[unit].push(Port::new(number, profiles.of(profile), random));
            }
        }

        // what comes in at one end of a cable is what the other sends
        let unit = |end: CableEnd| match end {
            CableEnd::Switch(switch) => Some(switch as usize),
            CableEnd::Host(host) => Some(hosts + host),
            CableEnd::Ocs(..) => None,
        };
        for [(a, there), (b, back)] in edges.as_chunks::<2>().0 {
            if let (Some(a), Some(b)) = (unit(*a), unit(*b)) {
                let (a, b) = ((a, there.from.1 as usize), (b, back.from.1 as usize));
                let sent = [a, b].map(|(unit, port)| ports[unit][port].profile().clone());
                for ((unit, port), sent) in [b, a].into_iter().zip(sent) {
                    ports[unit][port].set_inbound(sent);
                }
            }
        }
        // with credits, as `ports`. and the edges for CF_Updates, which come last: a port knows by
        // itself what a host would tell it
        let mut times: Vec<Vec<LinkTimes>> = vec![Vec::new(); ports.len()];
        let mut update_edges: Vec<(NodeId, NodeId, Duration)> = Vec::new();
        for (ways, updates) in edges
            .as_chunks::<2>()
            .0
            .iter()
            .zip(updates.as_chunks::<2>().0)
        {
            let is_host = |end| matches!(end, CableEnd::Host(_));
            // a visit is no longer than it takes to hear back from any neighbor
            let least = [0, 1].map(|way| match is_host(ways[way].0) {
                true => ways[way].1.minimum,
                false => updates[way].0,
            });
            for (way, other) in [(0, 1), (1, 0)] {
                let ((near, _), (far, _)) = (ways[way], ways[other]);
                let Some(unit) = unit(near) else {
                    continue;
                };
                times[unit].push(LinkTimes {
                    there: updates[way].0,
                    back: is_host(far).then_some(updates[other].0),
                    gap: updates[other].1,
                    visit: least[0] + least[1],
                });
                if !is_host(near) {
                    update_edges.push((node(near), node(far), updates[way].0));
                }
            }
        }

        let counts: Vec<usize> = ports[..hosts].iter().map(Vec::len).collect();
        // ports that share nothing, and links that nothing but packets cross
        let is_plain =
            Switch::<T::Header, S>::IS_DIVISIBLE && self.buffer.is_none() && self.ocs.is_empty();
        // nor do packets go back up from a switch that has other routes
        let is_plain = is_plain && self.reroutes.is_empty() && !self.dynamic_routing;
        let up = match is_plain {
            true => {
                let ways = edges.as_chunks::<2>().0.iter();
                let ways = ways.map(|[there, back]| [there.1, back.1]);
                uplinks(&ways.collect::<Vec<_>>(), &routes, &counts)
            }
            false => vec![None; hosts],
        };
        // a switch in two parts sends by its uplinks from the first, and what comes in over
        // those is for the second
        let part = |end: CableEnd, port: u32, sends: bool| {
            let up = match end {
                CableEnd::Switch(switch) => up[switch as usize].as_ref(),
                _ => None,
            };
            let number = up.map_or(0, |up| u32::from(up.contains(port) != sends));
            let node = node(end);
            Part { node, number }
        };
        let mut ends: Vec<(Part, Part, Duration)> = Vec::new();
        for [a, b] in edges.as_chunks::<2>().0 {
            for [(near, there), (far, back)] in [[*a, *b], [*b, *a]] {
                let from = part(near, there.from.1, true);
                ends.push((from, part(far, back.from.1, false), there.minimum));
            }
        }

        let cables = self.wired(node);
        let mut inputs = Inputs::new();
        inputs.seed(Random::new(self.seed, 0, TIES).next());
        let mut switches = Vec::new();
        if let Some(cbfc) = cbfc {
            for (unit, (ports, times)) in ports.iter_mut().zip(&times).enumerate() {
                // the edges for CF_Updates, after those for packets. a host needs none
                let edges = (ports.len() as u32..).map(OutEdge).map(Some);
                let edges = edges.map(|edge| edge.filter(|_| unit < self.switches.len()));
                for ((port, times), edge) in ports.iter_mut().zip(times).zip(edges) {
                    port.set_credits(cbfc, edge, *times);
                }
            }
        }
        let mut times = times.into_iter();
        let mut ports = ports.into_iter();
        for (number, ((routes, turns), up)) in (0..).zip(routes.into_iter().zip(turns).zip(up)) {
            let (ports, times) = (ports.next().unwrap_or_default(), times.next());
            let specification = Specification {
                number,
                routes,
                buffer: self
                    .buffer
                    .map(|buffer| Box::new(Shared::new(buffer, &ports))),
                credits: (cbfc.zip(times))
                    .map(|(cbfc, times)| Box::new(SwitchCredits::new(cbfc, &times))),
                random: Random::new(self.seed, number, PROGRAM),
                turns: turns.into_iter().chain([0]).collect(),
                ports,
                up,
                directory: directory.clone(),
            };
            let parts = specification.up.as_ref().map_or(1, |_| 2);
            let own = self.programs.remove(&number);
            let program = own.unwrap_or_else(|| self.program.clone());
            let switch = Switch::new(program, specification);
            let node = inputs.node(Device::Switch(Box::new(switch)))?;
            inputs.divide(node, parts)?;
            switches.push(node);
        }
        for host in 1..self.hosts.len() {
            if let [before, host] = &mut self.hosts[host - 1..=host] {
                host.transport.share(&before.transport);
            }
        }
        let mut hosts = Vec::new();
        for (id, (host, ports)) in (0..).zip(self.hosts.into_iter().zip(ports)) {
            let addresses = directory.addresses(HostId(id)).iter().copied();
            let ports = addresses.zip(ports).collect();
            let (layers, directory) = ((host.transport, host.app), directory.clone());
            let host = HostNode::new(HostId(id), ports, layers, directory);
            hosts.push(inputs.node(Device::Host(Box::new(host)))?);
        }
        let mut ocs = Vec::new();
        for (number, (optical, fibers)) in (0..).zip(self.ocs.iter().zip(fibers)) {
            let joined = (0..)
                .zip(&optical.ports)
                .filter_map(|(a, port)| Some((a, port.peer?)));
            let random = Random::new(self.seed, number, FIBER);
            let made = joined.filter(|(a, b)| a < b).fold(
                Ocs::new(optical.reconfiguration, fibers, random),
                |ocs, (a, b)| ocs.connected(a, b),
            );
            let made = made
                .rotating(optical.rotation.clone())
                .detected(optical.loss_of_signal);
            ocs.push(inputs.node(Device::Ocs(Box::new(made)))?);
        }
        // an edge each way per link, in the order the ports were numbered
        for (from, to, delay) in ends {
            inputs.edge(from, to, delay)?;
        }
        for (from, to, delay) in update_edges {
            inputs.edge(from, to, delay)?;
        }
        for (at, port, packets) in dark {
            let until = Time::MAX;
            let outage = Outage::Disabled { until, packets };
            inputs.event(Time::ZERO, at, Input::LinkDown { port, outage })?;
        }
        for (optical, ocs) in self.ocs.iter().zip(&ocs) {
            if let Some(rotation) = &optical.rotation {
                inputs.event(rotation.first, *ocs, Input::Rotate)?;
            }
        }
        for (time, at, port, to) in self.reconfigurations {
            inputs.event(
                time,
                ocs[at as usize],
                Input::Reconfigure { port, peer: to },
            )?;
        }
        let nodes = NodeMap {
            switches,
            hosts,
            ocs,
            directory,
            cables,
        };
        self.failures.begin(&nodes, &mut inputs)?;
        for (time, switch, routes) in self.reroutes {
            inputs.event(time, NodeId(switch), Input::Reroute(routes))?;
        }
        for (time, switch, input) in self.program_inputs {
            inputs.event(time, NodeId(switch), Input::Program(input))?;
        }
        // after the links: a host that starts as its link goes down finds it down
        for host in nodes.hosts.iter().filter(|_| T::HANDLES_INIT) {
            inputs.event(Time::ZERO, *host, Input::Init)?;
        }
        for (time, host, start) in self.starts {
            inputs.event(time, nodes.hosts[host], Input::App(start))?;
        }
        Ok((inputs, nodes))
    }
}

fn gcd(a: u64, b: u64) -> u64 {
    match b {
        0 => a,
        b => gcd(b, a % b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{OpenLoop, cable};

    /// `builders` searches once for all switches with the same neighbors. as a search for each
    #[test]
    fn switches_that_could_change_places_have_the_routes_of_a_search_for_each() {
        let mut random = Random::new(1, 0, 0);
        let link = Link::new(Speed::gbps(100), cable(1));
        let mut shared = 0;
        for case in 0..400 {
            let mut network: Network<OpenLoop> = Network::new(case);
            if case % 2 == 0 {
                network.multipath(Multipath::SourceRouting);
            }
            let count = 2 + random.below(8) as u32;
            let switches = |network: &mut Network<OpenLoop>| network.switch(Duration::ZERO);
            let all: Vec<_> = (0..count).map(|_| switches(&mut network)).collect();
            // some are joined twice, or to themselves, and some to none
            for _ in 0..random.below(16) {
                let [a, b] = [0; 2].map(|_| all[random.below(count.into()) as usize]);
                network.link(a, b, link, &[Queue::new(1)]).unwrap();
            }
            let graph = network.graph();
            let mut found = 0;
            let builders = graph.builders(0..count, |to, paths| {
                assert_eq!(paths, graph.distances_to(to).paths, "case {case}");
                found += 1;
            });
            assert_eq!(found, count);
            let neighbors: BTreeSet<_> = (0..count).map(|to| graph.neighbors(to)).collect();
            shared += count as usize - neighbors.len();
            for routes in graph.finish(builders, &mut BTreeSet::new()) {
                let switch = routes.switch().0;
                for to in (0..count).filter(|to| *to != switch) {
                    let own = graph.next_hops(switch, &graph.distances_to(to));
                    let ports: Vec<_> = own.iter().map(|(port, _)| *port).collect();
                    let known = routes.next_hops(SwitchId(to));
                    assert_eq!(known, ports, "case {case}: {switch} to {to}");
                }
            }
        }
        assert!(shared > 100, "{shared} searches saved");
    }
}
