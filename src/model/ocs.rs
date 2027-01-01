//! an optical circuit switch: light in at a port leaves at its peer, or is lost.
//! simplified: a packet is acted on at its last bit, so nothing behind the switch cuts through

use super::loss::{Loss, LossModel, LossReason};
use super::packet::{Control, Frame, Headers, SwitchId};
use super::port::{Speed, WhileDown};
use super::random::Random;
use super::{Input, Wire};
use crate::kernel::{
    Delivery, Duration, Effects, Handler, Inbox, OutEdge, Outbox, Slot, Time, Timers, handle,
};
use std::collections::BTreeSet;
use std::hash::Hash;
use std::marker::PhantomData;

#[derive(Clone, Copy, Debug)]
pub(super) struct Fiber {
    pub speed: Speed,
    pub preamble: u32,
    /// from this port to the queue at its far end: propagation, and `latency` of the
    /// switch there
    pub delay: Duration,
    pub latency: Duration,
    /// lock time of the receiver at its far end, once light returns
    pub lock: Duration,
    /// of what leaves here. the port at the far end sees to the other way.
    /// simplified: link layer retry goes by the loss of the sender's fiber alone
    pub loss: LossModel,
    /// it brings commands, and has no circuit
    pub management: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Lightpath {
    peer: u32,
    lit: Time,
    /// the receiver has locked: packets that begin earlier are lost
    since: Time,
}

#[derive(Clone, Debug)]
struct Port {
    fiber: Fiber,
    /// packets that left here
    sent: u64,
    /// the fiber is cut until then
    cut: Time,
    circuit: Option<Lightpath>,
    /// the last circuit that ended after light had returned on it, and when it ended.
    /// one is enough: a packet passes on an ended circuit only at the moment it ended, and
    /// of the circuits that end at one moment only the one made before it was lit
    was: Option<(Lightpath, Time)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
#[non_exhaustive]
pub struct OcsCounters {
    pub packets: u64,
    /// packets that met no circuit, or one not yet lit
    pub no_circuit: u64,
    /// packets the fiber they left on corrupted
    pub corrupted: u64,
}

#[derive(Clone)]
pub struct Ocs {
    circuits: Circuits,
    timers: Timers<Rotate>,
}

/// it goes on to the next matching
#[derive(Clone)]
pub(super) struct Rotate;

/// all of the switch but its timers
#[derive(Clone, Debug)]
struct Circuits {
    reconfiguration: Duration,
    ports: Vec<Port>,
    rotation: Option<RotorSchedule>,
    /// whether the far ends detect loss of signal, and what their ports do then
    loss_of_signal: Option<WhileDown>,
    random: Random,
    counters: OcsCounters,
}

/// matchings that a circuit switch goes through in turn, whatever the traffic, as the rotor
/// switches of RotorNet and Opera
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RotorSchedule {
    /// when the first matching gives way to the second
    pub first: Time,
    /// from one matching to the next, the reconfiguration within it
    pub slot: Duration,
    /// each the peer of every port. the last gives way to the first
    pub matchings: Vec<Vec<Option<u32>>>,
}

impl RotorSchedule {
    /// matchings of `ports` ports that join each pair of them once, in random order. there are as
    /// many as ports, and in one of them a port has no peer. for `RotorSchedule::matchings`, a part
    /// for each rotor switch
    pub fn disjoint_matchings(ports: u32, random: &mut Random) -> Vec<Vec<Option<u32>>> {
        // a port that would be its own peer has none
        let mut matchings: Vec<Vec<u32>> = (0..ports)
            .map(|sum| {
                (0..ports)
                    .map(|port| (sum + ports - port) % ports)
                    .collect()
            })
            .collect();
        // the pairs of two matchings form cycles. each cycle can change its pairs over
        let mut below = |n: u32| random.below(n.into()) as u32;
        for _ in 0..u64::from(ports) * u64::from(ports) {
            let (a, b) = (below(ports) as usize, below(ports) as usize);
            let start = below(ports);
            if a == b {
                continue;
            }
            let mut cycle = BTreeSet::from([start]);
            let mut ends = vec![start];
            while let Some(port) = ends.pop() {
                for matching in [a, b] {
                    let peer = matchings[matching][port as usize];
                    if cycle.insert(peer) {
                        ends.push(peer);
                    }
                }
            }
            for port in cycle {
                let port = port as usize;
                let (one, other) = (matchings[a][port], matchings[b][port]);
                (matchings[a][port], matchings[b][port]) = (other, one);
            }
        }
        for left in (1..ports).rev() {
            matchings.swap(left as usize, below(left + 1) as usize);
        }
        let peers = |matching: Vec<u32>| {
            let peers = (0..).zip(matching);
            peers
                .map(|(port, peer)| (peer != port).then_some(peer))
                .collect()
        };
        matchings.into_iter().map(peers).collect()
    }

    /// which matching holds at `time`, and since when, or `first` less one slot
    pub(super) fn at(&self, time: Time) -> (usize, Duration) {
        let (time, first, slot) = (time.as_ps(), self.first.as_ps(), self.slot.as_ps());
        // the first matching has held for a slot when it gives way
        let since = u128::from(time) + u128::from(slot) - u128::from(first);
        let slots = (since / u128::from(slot)) as usize;
        let within = (since % u128::from(slot)) as u64;
        (slots % self.matchings.len(), Duration::from_ps(within))
    }
}

/// to which switch each switch has a circuit, by the schedules of rotor switches. made by
/// `Network::circuit_schedule`. the default has none
#[derive(Clone, Default, Debug)]
pub struct CircuitSchedule {
    /// by switch
    pub(super) uplinks: Vec<Vec<Uplink>>,
}

/// from a switch to a rotor switch
#[derive(Clone, Debug)]
pub(super) struct Uplink {
    pub port: u32,
    /// as in `RotorSchedule`
    pub first: Time,
    pub slot: Duration,
    /// how long after the start of a slot its circuit is there, and how long before the end of it
    /// it is not used any more
    pub dark: Duration,
    pub early: Duration,
    /// by matching: the switch at the far end
    pub peers: Vec<Option<SwitchId>>,
}

/// what one uplink of a switch has in one slot
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Circuit {
    /// of the switch
    pub port: u32,
    /// the switch at the far end, if there is one
    pub peer: Option<SwitchId>,
    /// when it is lit and locked, and when it ends
    pub from: Time,
    pub until: Time,
}

impl CircuitSchedule {
    /// how many ports of `switch` lead to rotor switches. they go by number, from 0 on
    pub fn uplinks(&self, switch: SwitchId) -> u32 {
        self.uplinks.get(switch.0 as usize).map_or(0, Vec::len) as u32
    }

    /// that of the slot which `now` is in
    pub fn circuit(&self, switch: SwitchId, uplink: u32, now: Time) -> Circuit {
        let uplink = &self.uplinks[switch.0 as usize][uplink as usize];
        let since = now.as_ps() + uplink.slot.as_ps() - uplink.first.as_ps();
        let slot = since / uplink.slot.as_ps();
        let matching = (slot % uplink.peers.len() as u64) as usize;
        Circuit {
            port: uplink.port,
            peer: uplink.peers[matching],
            // the first matching is there from the start
            from: match slot {
                0 => Time::ZERO,
                _ => uplink.first + uplink.slot * (slot - 1) + uplink.dark,
            },
            until: Time::from_ps(
                (uplink.first + uplink.slot * slot)
                    .as_ps()
                    .saturating_sub(uplink.early.as_ps()),
            ),
        }
    }

    /// the one after it
    pub fn next(&self, switch: SwitchId, uplink: u32, now: Time) -> Circuit {
        let slot = self.uplinks[switch.0 as usize][uplink as usize].slot;
        self.circuit(switch, uplink, now + slot)
    }
}

impl Ocs {
    /// no port connected
    pub(super) fn new(reconfiguration: Duration, fibers: Vec<Fiber>, random: Random) -> Ocs {
        let port = |fiber| Port {
            fiber,
            sent: 0,
            cut: Time::ZERO,
            circuit: None,
            was: None,
        };
        let circuits = Circuits {
            reconfiguration,
            ports: fibers.into_iter().map(port).collect(),
            rotation: None,
            loss_of_signal: None,
            random,
            counters: OcsCounters::default(),
        };
        Ocs {
            circuits,
            timers: Timers::default(),
        }
    }

    pub fn peer(&self, port: u32) -> Option<u32> {
        self.circuits.peer(port)
    }

    pub fn counters(&self) -> OcsCounters {
        self.circuits.counters
    }

    pub(super) fn has(&self, port: u32) -> bool {
        (port as usize) < self.circuits.ports.len()
    }

    /// a command can connect these, or `port` to nothing
    pub(super) fn can_connect(&self, port: u32, peer: Option<u32>) -> bool {
        let is_data = |port| self.circuits.is_data(port);
        is_data(port) && peer.is_none_or(|peer| peer != port && is_data(peer))
    }

    /// the same switch with `a` and `b` connected before the run: lit, and locked
    pub(super) fn connected(mut self, a: u32, b: u32) -> Ocs {
        self.circuits.connect(Time::ZERO, (a, b), None);
        self
    }

    /// the same switch, whose far ends detect loss of signal
    pub(super) fn detected(mut self, packets: Option<WhileDown>) -> Ocs {
        self.circuits.loss_of_signal = packets;
        self
    }

    /// the same switch, to be told once to `rotate`
    pub(super) fn rotating(mut self, rotation: Option<RotorSchedule>) -> Ocs {
        self.circuits.rotation = rotation;
        self
    }

    pub(super) fn visit<G, H, M, I, J, R>(
        &mut self,
        inbox: &mut Inbox<Frame<G>, Input<I, J>>,
        out: &mut Outbox<Frame<G>, Headers<H, M>, R>,
    ) -> Time
    where
        G: Copy + Hash,
        Headers<H, M>: Hash,
        Input<I, J>: Hash + Clone,
        for<'a> EffectsOf<'a, G, Headers<H, M>, R>: Wire<Shim = G>,
    {
        let mut circuits = Attached(&mut self.circuits, PhantomData);
        handle(&mut circuits, &mut self.timers, inbox, out)
    }
}

/// the circuits in a network of these shims, headers, inputs and records
struct Attached<'a, G, B, I, R>(&'a mut Circuits, PhantomData<(G, B, I, R)>);

type EffectsOf<'a, G, B, R> = Effects<'a, Frame<G>, B, Rotate, R>;

impl<G, H, M, I, J, R> Handler for Attached<'_, G, Headers<H, M>, Input<I, J>, R>
where
    G: Copy + Hash,
    Headers<H, M>: Hash,
    Input<I, J>: Hash + Clone,
    for<'a> EffectsOf<'a, G, Headers<H, M>, R>: Wire<Shim = G>,
{
    type Message = Frame<G>;
    type Body = Headers<H, M>;
    type Timer = Rotate;
    type Input = Input<I, J>;
    type Record = R;

    fn message(&mut self, delivery: &Delivery<Frame<G>>, out: &mut EffectsOf<G, Headers<H, M>, R>) {
        let (now, port) = (delivery.time, delivery.from.0);
        let is_command = match &delivery.message {
            Frame::Control(control) => matches!(control, Control::Connect(_)),
            // from further away than the switch it is managed from
            Frame::Packet(packet) => packet.is_message() && self.0.is_managed(port),
        };
        match delivery.body {
            Some(body) if is_command => {
                if let Headers::Connect(connections) = out.bodies().take(body) {
                    self.0.reconfigure(now, connections.iter().copied(), out);
                }
            }
            headers => (self.0).pass(now, port, (&delivery.message, headers), out),
        }
    }

    fn timer(&mut self, now: Time, _: Rotate, out: &mut EffectsOf<G, Headers<H, M>, R>) {
        if let Some(slot) = self.0.rotate(now, out) {
            out.timer(slot, Rotate);
        }
    }

    fn input(&mut self, now: Time, input: Input<I, J>, out: &mut EffectsOf<G, Headers<H, M>, R>) {
        match input {
            Input::Reconfigure { port, peer } => self.0.reconfigure(now, [(port, peer)], out),
            Input::Rotate => self.timer(now, Rotate, out),
            Input::CableCut { port, until } => self.0.fiber_cut(now, port, until, out),
            _ => {}
        }
    }
}

impl Circuits {
    fn peer(&self, port: u32) -> Option<u32> {
        Some(self.ports.get(port as usize)?.circuit?.peer)
    }

    /// commands come in at `port`
    fn is_managed(&self, port: u32) -> bool {
        let port = self.ports.get(port as usize);
        port.is_some_and(|port| port.fiber.management)
    }

    /// goes on to the next matching. how long until the one after
    fn rotate(&mut self, now: Time, out: &mut impl Wire) -> Option<Duration> {
        let rotation = self.rotation.take()?;
        let (at, _) = rotation.at(now);
        let matching = (0..).zip(&rotation.matchings[at]);
        // one of the two ends says it
        let once = matching.filter(|(port, peer)| peer.is_none_or(|peer| *port < peer));
        self.reconfigure(now, once.map(|(port, peer)| (port, *peer)), out);
        let slot = rotation.slot;
        self.rotation = Some(rotation);
        Some(slot)
    }

    /// connects each port to its peer, or to nothing
    fn reconfigure(
        &mut self,
        now: Time,
        connections: impl IntoIterator<Item = (u32, Option<u32>)>,
        out: &mut impl Wire,
    ) {
        let before = self.before();
        let lit = now + self.reconfiguration;
        for (port, peer) in connections {
            match peer {
                Some(peer) => self.connect(now, (port, peer), Some(lit)),
                None => self.disconnect(now, port),
            }
        }
        self.show(now, &before, out);
    }

    /// the fiber at `port` is cut until `until`, or for longer if this said so before. what
    /// `port` is connected to meanwhile gets no light from it
    fn fiber_cut(&mut self, now: Time, port: u32, until: Time, out: &mut impl Wire) {
        let before = self.before();
        let Some(end) = self.ports.get_mut(port as usize) else {
            return;
        };
        end.cut = end.cut.max(until);
        if let Some(Lightpath { peer, lit, .. }) = end.circuit
            && now < end.cut
        {
            self.disconnect(now, port);
            self.light((port, peer), Some(lit));
        }
        self.show(now, &before, out);
    }

    /// the circuits, for `show`
    fn before(&self) -> Vec<Option<Lightpath>> {
        let told = self.loss_of_signal.map(|_| &self.ports);
        let ports = told.into_iter().flatten();
        ports.map(|port| port.circuit).collect()
    }

    /// tells the far end of each port whose circuit is not that of `before`, if they detect
    /// loss of signal
    fn show(&self, now: Time, before: &[Option<Lightpath>], out: &mut impl Wire) {
        let Some(packets) = self.loss_of_signal else {
            return;
        };
        for (number, (port, before)) in (0..).zip(self.ports.iter().zip(before)) {
            if port.circuit == *before {
                continue;
            }
            let Fiber { delay, latency, .. } = port.fiber;
            // the link is up again once both receivers have locked
            let up = |Lightpath { peer, lit, .. }| {
                let lock = self.lock(number, peer)?.max(self.lock(peer, number)?);
                lit.checked_add(delay - latency + lock)
            };
            let until = port.circuit.and_then(up).unwrap_or(Time::MAX);
            let until = until.into();
            let gone = Frame::Control(Control::LossOfSignal { until, packets });
            out.send((now, delay), OutEdge(number), &gone, None);
        }
    }

    fn is_data(&self, port: u32) -> bool {
        (self.ports.get(port as usize)).is_some_and(|at| !at.fiber.management)
    }

    /// each of `a` and `b` leaves the peer it had. light returns at `lit`. connected
    /// already, they stay as they are
    fn connect(&mut self, now: Time, (a, b): (u32, u32), lit: Option<Time>) {
        // the commands of a program are not checked before
        assert!(
            a != b && self.is_data(a) && self.is_data(b),
            "a circuit between ports {a} and {b}, which are not two data ports"
        );
        if self.peer(a) == Some(b) {
            return;
        }
        for port in [a, b] {
            self.disconnect(now, port);
        }
        self.light((a, b), lit);
    }

    /// a circuit between `a` and `b`, neither of which has one. light returns at `lit`, or
    /// once both fibers are whole
    fn light(&mut self, (a, b): (u32, u32), lit: Option<Time>) {
        let whole = |port: u32| self.ports[port as usize].cut;
        let lit = lit.map(|lit| lit.max(whole(a)).max(whole(b)));
        for (port, peer) in [(a, b), (b, a)] {
            let since = self.lock(port, peer).and_then(|lock| match lit {
                Some(lit) => lit.checked_add(lock),
                None => Some(Time::ZERO),
            });
            self.ports[port as usize].circuit = Some(Lightpath {
                peer,
                lit: lit.unwrap_or(Time::ZERO),
                since: since.unwrap_or(Time::MAX),
            });
        }
    }

    /// how long the receiver behind `to` takes to lock onto light from `from`. it never does
    /// where the two fibers differ in speed
    fn lock(&self, from: u32, to: u32) -> Option<Duration> {
        let [from, to] = [from, to].map(|port| self.ports[port as usize].fiber);
        (from.speed == to.speed).then_some(to.lock)
    }

    fn disconnect(&mut self, now: Time, port: u32) {
        for end in [self.peer(port), Some(port)].into_iter().flatten() {
            if let Some(end) = self.ports.get_mut(end as usize)
                && let Some(circuit) = end.circuit.take()
                && circuit.since < now
            {
                end.was = Some((circuit, now));
            }
        }
    }

    /// where a packet of `bytes` goes whose last bit comes in at `port` now
    fn through(&self, now: Time, port: u32, bytes: u32) -> Option<u32> {
        let port = self.ports.get(port as usize)?;
        let took = (port.fiber.speed).time((port.fiber.preamble + bytes).into());
        let began = Time::from_ps(now.as_ps().checked_sub(took.as_ps())?);
        match (port.circuit, port.was) {
            (Some(circuit), _) if began >= circuit.since => Some(circuit.peer),
            (_, Some((circuit, until))) if began >= circuit.since && now <= until => {
                Some(circuit.peer)
            }
            _ => None,
        }
    }

    /// a frame whose last bit comes in at `port` now, with the headers of a packet
    #[inline(always)]
    fn pass<W: Wire>(
        &mut self,
        now: Time,
        port: u32,
        (frame, headers): (&Frame<W::Shim>, Option<Slot>),
        out: &mut W,
    ) {
        let to = self.through(now, port, frame.bytes());
        let corrupted = to.is_some_and(|to| {
            self.counters.packets += 1;
            let port = &mut self.ports[to as usize];
            port.sent += 1;
            let is_packet = matches!(frame, Frame::Packet(_));
            port.fiber.loss.corrupts(port.sent, &mut self.random) && is_packet
        });
        self.counters.corrupted += u64::from(corrupted);
        match to.filter(|_| !corrupted) {
            Some(to) => {
                let delay = self.ports[to as usize].fiber.delay;
                out.send((now, delay), OutEdge(to), frame, headers);
            }
            None => {
                if let Some(headers) = headers {
                    out.free(headers);
                }
                let Frame::Packet(packet) = frame else {
                    return;
                };
                self.counters.no_circuit += u64::from(!corrupted);
                let (reason, port) = match corrupted {
                    true => (LossReason::Corrupted, to),
                    false => (LossReason::NoCircuit, None),
                };
                out.lost(now, || Loss::of(packet, reason, port));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 800 Gb/s: a packet of 1,000 bytes after 8 of preamble is 10,080 ps on the link
    const FIBER: Fiber = Fiber {
        speed: Speed::gbps(800),
        preamble: 8,
        delay: Duration::from_ns(10),
        latency: Duration::ZERO,
        lock: Duration::ZERO,
        loss: LossModel::None,
        management: false,
    };
    const PACKET: u64 = 10_080;

    fn at(ps: u64) -> Time {
        Time::from_ps(ps)
    }

    /// port, delay in ns and `until` in ns of every `LossOfSignal`
    #[derive(Default)]
    struct Log(Vec<(u32, u64, u64)>);

    impl Wire for Log {
        type Shim = ();

        fn send(
            &mut self,
            (_, delay): (Time, Duration),
            edge: OutEdge,
            frame: &Frame,
            _: Option<Slot>,
        ) {
            let Frame::Control(Control::LossOfSignal { until, .. }) = *frame else {
                panic!("{frame:?}");
            };
            let until = Time::from(until);
            let [delay, until] = [delay.as_ps(), until.as_ps()].map(|ps| ps / 1_000);
            self.0.push((edge.0, delay, until));
        }

        fn lost(&mut self, _: Time, _: impl Fn() -> Loss) {}
        fn free(&mut self, _: Slot) {}
    }

    /// `pairs` connected before the run
    fn ocs(reconfiguration: Duration, fibers: Vec<Fiber>, pairs: &[(u32, u32)]) -> Circuits {
        let ocs = Ocs::new(reconfiguration, fibers, Random::new(0, 0, 0));
        let connected = |ocs: Ocs, (a, b): &(u32, u32)| ocs.connected(*a, *b);
        pairs.iter().fold(ocs, connected).circuits
    }

    /// a circuit made at 1 us with 1 us of dark and 1 us of lock is lit from 3 us. a packet
    /// passes if its first bit is at the switch from then on
    #[test]
    fn a_frame_passes_if_it_begins_once_the_circuit_is_lit() {
        let locks = Fiber {
            lock: Duration::from_us(1),
            ..FIBER
        };
        let mut ocs = ocs(Duration::from_us(1), vec![locks; 2], &[]);
        ocs.reconfigure(at(1_000_000), [(0, Some(1))], &mut Log::default());
        assert_eq!(ocs.through(at(3_000_000 + PACKET - 1), 0, 1_000), None);
        assert_eq!(ocs.through(at(3_000_000 + PACKET), 0, 1_000), Some(1));
        assert_eq!(ocs.through(at(3_000_000 + PACKET), 1, 1_000), Some(0));
    }

    /// a circuit ends at 5 us. a packet whose last bit is at the switch by then has crossed
    #[test]
    fn a_frame_passes_if_it_ends_before_its_circuit_does() {
        let mut ocs = ocs(Duration::ZERO, vec![FIBER; 3], &[(0, 1)]);
        ocs.reconfigure(at(5_000_000), [(0, Some(2))], &mut Log::default());
        assert_eq!(ocs.through(at(5_000_000), 0, 1_000), Some(1));
        assert_eq!(ocs.through(at(5_000_000), 1, 1_000), Some(0));
        assert_eq!(ocs.through(at(5_000_001), 0, 1_000), None);
        assert_eq!(ocs.through(at(5_000_000 + PACKET), 0, 1_000), Some(2));
        // the port that was left has no circuit, and one that never had one loses all
        assert_eq!(ocs.through(at(6_000_000), 1, 1_000), None);
        assert_eq!((ocs.peer(1), ocs.peer(2)), (None, Some(0)));
    }

    /// circuits made and ended in one moment, or ended while still dark, carried nothing:
    /// a packet that ends as its own circuit does still passes on it
    #[test]
    fn a_circuit_that_was_never_lit_hides_none_before_it() {
        let mut ocs = ocs(Duration::from_us(1), vec![FIBER; 4], &[(0, 1)]);
        ocs.reconfigure(at(5_000_000), [(0, Some(2))], &mut Log::default());
        ocs.reconfigure(at(5_000_000), [(0, Some(3))], &mut Log::default());
        ocs.reconfigure(at(5_000_000), [(3, None)], &mut Log::default());
        assert_eq!(ocs.through(at(5_000_000), 0, 1_000), Some(1));
        ocs.reconfigure(at(5_000_000), [(0, Some(2))], &mut Log::default());
        ocs.reconfigure(at(5_500_000), [(0, Some(3))], &mut Log::default());
        assert_eq!(ocs.through(at(5_500_000), 0, 1_000), None);
        assert_eq!(ocs.through(at(6_500_000 + PACKET), 0, 1_000), Some(3));
    }

    /// a circuit told to be what it is stays lit, said from either port
    #[test]
    fn joining_what_is_joined_changes_nothing() {
        let mut ocs = ocs(Duration::from_us(1), vec![FIBER; 2], &[(0, 1)]);
        ocs.reconfigure(at(5_000_000), [(0, Some(1))], &mut Log::default());
        ocs.reconfigure(at(5_000_000), [(1, Some(0))], &mut Log::default());
        assert_eq!(ocs.through(at(5_000_000 + PACKET), 0, 1_000), Some(1));
        assert_eq!(ocs.through(at(5_000_000 + PACKET), 1, 1_000), Some(0));
    }

    /// 0 and 1 are connected. the fiber of 0 is cut at 5 us, that of 1 a moment later, and
    /// the circuit is dark until both are whole and the receivers have locked. so is one that
    /// 0 is given meanwhile
    #[test]
    fn a_circuit_is_dark_while_a_fiber_of_it_is_cut() {
        let fiber = Fiber {
            lock: Duration::from_ns(500),
            ..FIBER
        };
        let mut ocs = ocs(Duration::from_us(1), vec![fiber; 3], &[(0, 1)]);
        ocs.loss_of_signal = Some(WhileDown::Hold);
        let mut log = Log::default();
        ocs.fiber_cut(at(5_000_000), 0, at(8_000_000), &mut log);
        assert_eq!(log.0, [(0, 10, 8_510), (1, 10, 8_510)]);
        // a packet whose last bit is at the switch by then has crossed
        assert_eq!(ocs.through(at(5_000_000), 1, 1_000), Some(0));
        assert_eq!(ocs.through(at(5_000_001), 1, 1_000), None);
        ocs.fiber_cut(at(6_000_000), 0, at(7_000_000), &mut log);
        ocs.fiber_cut(at(6_000_000), 2, at(7_000_000), &mut log);
        assert_eq!(log.0.len(), 2, "nothing new");
        ocs.fiber_cut(at(6_000_000), 1, at(9_000_000), &mut log);
        assert_eq!(log.0[2..], [(0, 10, 9_510), (1, 10, 9_510)]);
        let mut same = ocs.clone();
        assert_eq!(same.through(at(9_500_000 + PACKET - 1), 0, 1_000), None);
        assert_eq!(same.through(at(9_500_000 + PACKET), 0, 1_000), Some(1));
        same.fiber_cut(at(9_800_000), 0, Time::MAX, &mut Log::default());
        assert_eq!(same.through(at(1 << 60), 0, 1_000), None);
        // 0 goes to 2, whose fiber is whole again as light could return
        ocs.reconfigure(at(6_000_000), [(0, Some(2))], &mut log);
        let gone = Time::MAX.as_ps() / 1_000;
        let told = [(0, 10, 8_510), (1, 10, gone), (2, 10, 8_510)];
        assert_eq!(log.0[4..], told);
        assert_eq!(ocs.through(at(8_500_000 + PACKET - 1), 2, 1_000), None);
        assert_eq!(ocs.through(at(8_500_000 + PACKET), 2, 1_000), Some(0));
    }

    /// 0 and 1 were connected, as were 2 and 3. at 5 us 0 goes to 2, dark for 1 us. the
    /// receiver of 2 locks in 500 ns, that of 0 in none, and both ends wait for it. 1 and 3
    /// are left without. what stays as it is says nothing
    #[test]
    fn the_far_ends_see_their_light_go() {
        let slow = Fiber {
            lock: Duration::from_ns(500),
            delay: Duration::from_ns(270),
            latency: Duration::from_ns(250),
            ..FIBER
        };
        let fibers = vec![FIBER, FIBER, slow, FIBER, FIBER];
        let mut ocs = ocs(Duration::from_us(1), fibers, &[(0, 1), (2, 3)]);
        let mut log = Log::default();
        ocs.reconfigure(at(4_000_000), [(4, None)], &mut log);
        ocs.loss_of_signal = Some(WhileDown::Hold);
        ocs.reconfigure(at(4_000_000), [(1, Some(0))], &mut log);
        assert_eq!(log.0, []);
        ocs.reconfigure(at(5_000_000), [(0, Some(2))], &mut log);
        let gone = Time::MAX.as_ps() / 1_000;
        let lost = [(1, 10, gone), (3, 10, gone)];
        let lit = [(0, 10, 6_510), (2, 270, 6_520)];
        assert_eq!(log.0, [lit[0], lost[0], lit[1], lost[1]]);
    }

    /// 0 is given the light of 1, which has half its speed, by a program that does not know
    #[test]
    fn a_receiver_does_not_lock_onto_another_speed() {
        let slow = Fiber {
            speed: Speed::gbps(400),
            ..FIBER
        };
        let mut ocs = ocs(Duration::from_us(1), vec![FIBER, slow], &[]);
        ocs.loss_of_signal = Some(WhileDown::Drop);
        let mut log = Log::default();
        ocs.reconfigure(at(0), [(0, Some(1))], &mut log);
        assert_eq!(ocs.peer(0), Some(1));
        let gone = Time::MAX.as_ps() / 1_000;
        assert_eq!(log.0, [(0, 10, gone), (1, 10, gone)]);
        for port in [0, 1] {
            assert_eq!(ocs.through(at(1 << 60), port, 1_000), None);
        }
    }
}
