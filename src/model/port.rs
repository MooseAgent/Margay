//! the sending end of a link: one queue per traffic class, strict priority or deficit round
//! robin between them, one packet on the wire at a time.
//! simplified: every packet has the same preamble and IFG, where real ports align packets to
//! 8 bytes and let the IFG vary around 12

use super::Wire;
use super::cbfc::{Cbfc, CreditUpdate, LinkCredits, LinkTimes};
use super::checks::DAY;
use super::classes::{CLASSES, Classes};
use super::loss::{Loss, LossModel, LossReason, PacketLoss};
use super::packet::{Control, Ecn, Fields, Frame, PackedTime, Queued, Trim};
use super::program::EgressMetadata;
use super::random::Random;
use super::rate::Rate;
use super::scheduler::{Scheduler, Shaper};
use crate::bits::ones;
use crate::kernel::{Duration, OutEdge, Slot, Time};
use std::collections::VecDeque;
use std::sync::Arc;

mod batch;
mod uncongested;

pub(super) use batch::{Scratch, Serialization};
pub(super) use uncongested::{ClassFlowControl, EgressHandler, FlowControl, Was};

/// propagation delay of `metres` of fiber or copper: 5 ns a metre
pub const fn cable(metres: u64) -> Duration {
    Duration::from_ns(5).times(metres)
}

/// link speed. kept as the time of 8 bytes, which is a whole number of picoseconds at 3.2 Tb/s
/// too, where one byte takes 2.5
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct Speed(Duration);

impl Speed {
    /// panics unless 8 bytes take whole picoseconds: `gbps` must divide 64,000
    #[track_caller]
    pub const fn gbps(gbps: u64) -> Speed {
        Speed::of(64_000, gbps)
    }

    /// panics unless 8 bytes take whole picoseconds: `mbps` must divide 64,000,000
    #[track_caller]
    pub const fn mbps(mbps: u64) -> Speed {
        Speed::of(64_000_000, mbps)
    }

    #[track_caller]
    const fn of(slowest: u64, times: u64) -> Speed {
        assert!(
            times > 0 && slowest.is_multiple_of(times),
            "8 bytes have to take whole picoseconds"
        );
        Speed(Duration::from_ps(slowest / times))
    }

    /// for a speed that is no whole number of Mb/s, or at which 8 bytes take no whole number of
    /// picoseconds: the caller rounds
    #[track_caller]
    pub const fn per_byte(time: Duration) -> Speed {
        Speed::per_8_bytes(Duration::from_ps(time.as_ps().saturating_mul(8)))
    }

    /// the same, and 8 times as fine
    #[track_caller]
    pub const fn per_8_bytes(time: Duration) -> Speed {
        assert!(
            time.as_ps() > 0 && time.as_ps() <= Duration::from_ms(1).as_ps(),
            "8 bytes have to take from 1 ps to 1 ms"
        );
        Speed(time)
    }

    /// of `links` like this together. panics as `gbps` does
    #[track_caller]
    pub const fn times(self, links: u64) -> Speed {
        Speed::of(self.0.as_ps(), links)
    }

    /// serialization delay of `bytes`, down to a whole picosecond
    #[inline(always)]
    pub const fn time(self, bytes: u64) -> Duration {
        let ps = self.0.as_ps() as u128 * bytes as u128 / 8;
        assert!(
            ps <= u64::MAX as u128,
            "so many bytes take 2^64 ps or longer"
        );
        Duration::from_ps(ps as u64)
    }

    /// whole bytes sent in `time`. of a round-trip time, the bandwidth-delay product
    pub const fn bytes(self, time: Duration) -> u64 {
        let bytes = time.as_ps() as u128 * 8 / self.0.as_ps() as u128;
        if bytes > u64::MAX as u128 {
            return u64::MAX;
        }
        bytes as u64
    }
}

/// one direction of a link
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Link {
    pub speed: Speed,
    /// bytes before each packet: 8 in Ethernet
    pub preamble: u32,
    /// inter-frame gap in bytes: 12 in Ethernet
    pub ifg: u32,
    /// propagation delay, 1 day at most. `Network` adds the latency of a switch at the far end
    pub delay: Duration,
    /// packets that it corrupts
    pub loss: LossModel,
    /// link layer retry (UE 1.1, 5.1): a packet that is corrupted goes again so long after its last
    /// bit, as often as it takes, and all after it wait. that is propagation both ways and what
    /// the two ends take.
    /// simplified: what waits has not left its queue, where a switch has sent it in vain and
    /// keeps a copy. a control ordered set takes no time, and none is lost
    pub retry: Option<Duration>,
}

impl Link {
    /// loses nothing, and has nothing between two packets. `presets::ieee_802_3dj_2026` has
    /// Ethernet
    pub const fn new(speed: Speed, delay: Duration) -> Link {
        Link {
            speed,
            preamble: 0,
            ifg: 0,
            delay,
            loss: LossModel::None,
            retry: None,
        }
    }

    /// what a packet of `bytes` takes from its first bit to its last, with the preamble
    pub const fn serialization(&self, bytes: u32) -> Duration {
        self.speed.time(self.preamble as u64 + bytes as u64)
    }

    /// and to the first bit of the next one
    pub const fn interval(&self, bytes: u32) -> Duration {
        self.speed
            .time(self.preamble as u64 + bytes as u64 + self.ifg as u64)
    }
}

impl From<Link> for [Link; 2] {
    fn from(link: Link) -> [Link; 2] {
        [link, link]
    }
}

/// queue of one traffic class at a port
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Queue {
    /// buffer size in bytes. the packet on the wire counts, and one that comes as its last bit
    /// leaves still finds it
    pub size: u64,
    pub marking: Option<Marking>,
    /// without it a packet that does not fit is dropped
    pub trimming: Option<Trimming>,
    pub discipline: QueueDiscipline,
    /// without it the class goes by strict priority: after those before it, and before those
    /// after it. classes next to each other that have one share their place, and take turns
    pub round_robin: Option<RoundRobin>,
    /// a class that has to wait for its shaper lets those after it go
    pub shaper: Option<Shaper>,
}

impl Queue {
    /// drops at its tail, and does nothing else
    pub const fn new(size: u64) -> Queue {
        Queue {
            size,
            marking: None,
            trimming: None,
            discipline: QueueDiscipline::Fifo,
            round_robin: None,
            shaper: None,
        }
    }
}

/// what a class sends in its turn
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum RoundRobin {
    /// a packet
    Packet,
    /// this many bytes on average: deficit round robin (Shreedhar and Varghese, SIGCOMM 1995)
    Deficit(u32),
}

/// which packet of a queue is sent next, and which is dropped when it is full
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum QueueDiscipline {
    /// first in, first out, and the arrival is dropped
    Fifo,
    /// by `Packet::rank` (Alizadeh et al., SIGCOMM 2013): the packet of least rank names a
    /// flow, and the first packet here of that flow is sent. the packet of greatest rank is
    /// dropped. packets are of one flow if they have the same addresses and entropy value
    Pfabric,
}

/// ECN marking by queue length in bytes: no packet at `kmin` or below, every packet above
/// `kmax`, and between them with a probability that rises from 0 to `pmax`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Marking {
    pub kmin: u64,
    pub kmax: u64,
    /// in parts per million
    pub pmax: u32,
    pub at: MarkAt,
    /// a port that faces a host marks too. without it a mark says that another path would
    /// have been better, as MRC has it
    pub last_hop: bool,
}

impl Marking {
    /// `pmax` of 1: with `kmin == kmax`, the step of DCTCP
    pub const ALWAYS: u32 = 1_000_000;
}

/// which queue length decides a mark
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum MarkAt {
    /// what the packet finds, as DCTCP
    Enqueue,
    /// what the packet leaves behind, as Ultra Ethernet
    Dequeue,
    /// what the packet finds in all classes together: ECN per port, not per queue
    Port,
}

/// packet trimming: a packet that does not fit is cut to its header
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Trimming {
    /// bytes left
    pub size: u32,
    /// traffic class of the trimmed packet
    pub class: u8,
    /// half the time, cut the newest packet queued and queue the arrival in its place.
    /// without it the first flows to fill a queue keep it
    pub newest: bool,
    /// a port that faces a host says so in what it trims: `Trim::TrimmedLastHop`
    pub last_hop: bool,
}

/// what becomes of the packets at a port whose link is down: those queued as it goes down,
/// and those that come meanwhile
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum WhileDown {
    Hold,
    Drop,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Admission {
    /// on the wire or queued
    Accepted,
    /// queued without its payload
    Trimmed,
    Dropped,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
#[non_exhaustive]
pub struct PortCounters {
    /// packets put on the wire, and their bytes: once each, also with link layer retry
    pub packets: u64,
    pub bytes: u64,
    /// packets marked CE
    pub marked: u64,
    pub trimmed: u64,
    /// packets that found no room, or the link down
    pub dropped: u64,
    /// packets the link corrupted, which link layer retry sends again
    pub corrupted: u64,
    /// packets that got lost without being dropped: the link corrupted them for good, or was
    /// cut, or it or the switch has a fault
    pub lost: u64,
    /// pause frames that stopped a class of this port
    pub pauses: u64,
}

/// takes a link down for what a port sends
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Outage {
    /// a fault: the packet on the link is lost, and all that waits or comes. where several
    /// overlap, the link is down until all have ended
    LinkCut { until: Time },
    /// a command, or loss of signal. each takes the place of the one before, and one that
    /// ends no later than now ends that. a link that is cut stays so
    Disabled { until: Time, packets: WhileDown },
}

impl Outage {
    /// what is queued as this begins is lost
    pub(super) fn drops(self, now: Time) -> bool {
        match self {
            Outage::LinkCut { until } => until > now,
            Outage::Disabled { until, packets } => until > now && packets == WhileDown::Drop,
        }
    }
}

/// what keeps the link of a port down
#[derive(Clone, Copy)]
struct Down {
    /// `free_at` of the port, but for the outage
    wire: Time,
    cut: Time,
    disabled: (Time, WhileDown),
}

impl Down {
    fn until(&self) -> Time {
        self.disabled.0.max(self.cut)
    }

    fn drops(&self, now: Time) -> bool {
        let (until, packets) = self.disabled;
        now < self.cut || now < until && packets == WhileDown::Drop
    }
}

/// what few ports have
#[derive(Clone, Default)]
struct SlowPath {
    /// where a class takes turns or has a shaper
    scheduler: Option<Scheduler>,
    /// none if the link was never down
    down: Option<Down>,
}

/// what the ports have in common that are set up alike. read for every packet, it stays in the
/// cache
#[derive(PartialEq, Eq, Debug)]
pub(super) struct Profile {
    link: Link,
    /// bytes of a packet the far end waits for before it acts on the packet
    head: u32,
    /// the speed that the link was made with, and `head` at that
    made: (Speed, u32),
    /// what the ifg takes
    gap: Duration,
    /// what comes over the link takes this at least, besides `Link::delay`
    least: Duration,
    /// the far end is a host
    faces_host: bool,
    classes: Box<[Limits]>,
    /// the least of `Limits::mark_free` and of `Limits::loss_free`
    mark_free: u64,
    loss_free: u64,
    /// each class has one order, and no packet needs a random number to be sent
    is_plain: bool,
    wire: Serialization,
}

/// what a queue does with a packet that finds or leaves so much in it
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Limits {
    /// no packet is marked that finds fewer bytes than this as it is queued, and none that
    /// leaves fewer behind
    unmarked: (u64, u64),
    /// with no more bytes than this at the port none is marked, cut or dropped
    mark_free: u64,
    /// and none is cut or dropped, nor marked as it comes
    loss_free: u64,
    config: Queue,
}

impl Limits {
    fn new(config: &Queue) -> Limits {
        let never = u64::MAX;
        let mark_free =
            (config.marking).map_or(config.size, |marking| marking.kmin.min(config.size));
        let unmarked = config.marking.map_or((never, never), |marking| {
            let above = marking.kmin.saturating_add(1);
            match marking.at {
                MarkAt::Enqueue => (above, never),
                MarkAt::Dequeue => (never, above),
                // what the class has does not say it
                MarkAt::Port => (0, never),
            }
        });
        let marks = config.marking.map(|marking| marking.at);
        Limits {
            unmarked,
            mark_free,
            loss_free: match marks {
                None | Some(MarkAt::Dequeue) => config.size,
                Some(_) => mark_free,
            },
            config: *config,
        }
    }
}

/// why a link cannot be like this. what has no meaning is refused before the run
pub(super) fn check_link(link: &Link) -> Result<(), &'static str> {
    let most = u32::from(u16::MAX);
    first_broken(&[
        (
            link.preamble <= most && link.ifg <= most,
            "preamble and ifg are 65,535 bytes at most",
        ),
        (link.delay <= DAY, "delay is 1 day at most"),
        (
            link.retry.is_none_or(|delay| delay <= DAY),
            "retry is 1 day at most",
        ),
    ])
}

fn first_broken(rules: &[(bool, &'static str)]) -> Result<(), &'static str> {
    let broken = rules.iter().find(|(holds, _)| !holds);
    broken.map_or(Ok(()), |(_, rule)| Err(rule))
}

/// packets of `classes` leave their queues at the head alone and enter as they came
pub(super) fn are_fifo<'a>(queues: impl IntoIterator<Item = &'a Queue>, classes: Classes) -> bool {
    (0..).zip(queues).all(|(class, queue)| {
        let among = |class: u8| classes.has(class);
        let trims = (queue.trimming).is_some_and(|to| among(class) || among(to.class));
        !trims && (!among(class) || queue.discipline == QueueDiscipline::Fifo)
    })
}

/// why a port cannot have these queues
pub(super) fn check_queues(queues: &[Queue]) -> Result<(), &'static str> {
    let runs = queues.chunk_by(|a, b| a.round_robin.is_some() == b.round_robin.is_some());
    let in_turn = runs.filter(|run| run[0].round_robin.is_some()).count();
    let all = |rule: &dyn Fn(&Queue) -> bool| queues.iter().all(rule);
    let marks = |rule: fn(Marking) -> bool| all(&|queue| queue.marking.is_none_or(rule));
    let trims = |rule: &dyn Fn(Trimming) -> bool| all(&|queue| queue.trimming.is_none_or(rule));
    let shapes = |rule: fn(Shaper) -> bool| all(&|queue| queue.shaper.is_none_or(rule));
    let is_fifo = |queue: &Queue| queue.discipline == QueueDiscipline::Fifo;
    first_broken(&[
        (!queues.is_empty(), "a port has a queue at least"),
        (queues.len() <= CLASSES, "a port has 32 classes at most"),
        (
            marks(|marking| marking.kmin <= marking.kmax),
            "marking.kmin is marking.kmax at most",
        ),
        (
            marks(|marking| marking.pmax <= Marking::ALWAYS),
            "marking.pmax is Marking::ALWAYS at most",
        ),
        (
            trims(&|trimming| usize::from(trimming.class) < queues.len()),
            "trimming.class is that of a queue",
        ),
        (
            trims(&|trimming| trimming.size > 0),
            "trimming.size is 1 at least",
        ),
        (
            in_turn <= 1,
            "classes with round_robin are next to each other",
        ),
        (
            all(&|queue| queue.round_robin != Some(RoundRobin::Deficit(0))),
            "round_robin has a quantum of 1 at least",
        ),
        (
            shapes(|shaper| shaper.rate > Rate::default()),
            "shaper.rate is above 0",
        ),
        (shapes(|shaper| shaper.burst > 0), "shaper.burst is above 0"),
        (
            all(&|queue| queue.round_robin.is_none() || is_fifo(queue)),
            "a class with round_robin is first in, first out",
        ),
        (
            all(&|queue| queue.shaper.is_none() || is_fifo(queue) && queue.trimming.is_none()),
            "a class with a shaper is first in, first out, and does not trim",
        ),
    ])
}

impl Profile {
    pub(super) fn new(link: Link, queues: &[Queue]) -> Profile {
        let limits: Box<[_]> = queues.iter().map(Limits::new).collect();
        Profile {
            link,
            head: u32::MAX,
            made: (link.speed, u32::MAX),
            gap: link.speed.time(link.ifg.into()),
            least: Duration::ZERO,
            faces_host: false,
            mark_free: limits
                .iter()
                .map(|limits| limits.mark_free)
                .min()
                .unwrap_or(0),
            loss_free: limits
                .iter()
                .map(|limits| limits.loss_free)
                .min()
                .unwrap_or(0),
            classes: limits,
            is_plain: batch::is_plain(queues, link.loss),
            wire: Serialization::new(&link, u32::MAX),
        }
    }

    /// to an end that acts on a packet once `bytes` of it have arrived, as a switch that cuts
    /// through does. the end must send no faster than it receives
    pub(super) fn cut_through(self, bytes: u32) -> Profile {
        Profile {
            head: bytes,
            made: (self.link.speed, bytes),
            wire: Serialization::new(&self.link, bytes),
            ..self
        }
    }

    /// the same on a link that goes on at `speed`. a switch at the far end of a slower one waits
    /// for all of a packet, since it may send faster than that
    fn at_speed(&self, speed: Speed) -> Profile {
        let link = Link { speed, ..self.link };
        let head = match self.made {
            (made, head) if made == speed => head,
            _ => u32::MAX,
        };
        Profile {
            link,
            head,
            made: self.made,
            gap: speed.time(link.ifg.into()),
            least: self.least,
            faces_host: self.faces_host,
            classes: self.classes.clone(),
            mark_free: self.mark_free,
            loss_free: self.loss_free,
            is_plain: self.is_plain,
            wire: Serialization::new(&link, head),
        }
    }

    /// nothing comes over the link in less time, `Link::delay` aside
    pub(super) fn taking(self, least: Duration) -> Profile {
        Profile { least, ..self }
    }

    /// with a host at the far end
    pub(super) fn facing_host(self) -> Profile {
        Profile {
            faces_host: true,
            ..self
        }
    }
}

/// those of the ports made last, so that ports alike have one
#[derive(Default)]
pub(super) struct Profiles(VecDeque<Arc<Profile>>);

impl Profiles {
    /// a network has few, unless each link is made up by itself
    const MOST: usize = 16;

    pub(super) fn of(&mut self, profile: Profile) -> Arc<Profile> {
        if let Some(same) = self.0.iter().find(|known| ***known == profile) {
            return same.clone();
        }
        let profile = Arc::new(profile);
        self.0.truncate(Self::MOST - 1);
        self.0.push_front(profile.clone());
        profile
    }
}

/// the packets of one traffic class that wait
#[derive(Clone)]
struct ClassQueue<Shim> {
    packets: VecDeque<Queued<Shim>>,
    bytes: u64,
}

impl<G> Default for ClassQueue<G> {
    fn default() -> ClassQueue<G> {
        ClassQueue {
            packets: VecDeque::new(),
            bytes: 0,
        }
    }
}

/// puts packets on the wire, one at a time
#[repr(C)]
#[derive(Clone)]
struct Transmitter {
    /// when it may next send: the packet on the wire has left, ifg included, and the
    /// link is up
    free_at: Time,
    /// when the last bit of the packet on the wire leaves. it holds its place in the queue of its
    /// class until then, with the bytes that it came with
    until: Time,
    on_wire: u16,
    class: u8,
    /// `Port::tx_done` is to be called when it may next send: a packet waits that may go then, or
    /// `call_back` was asked for
    armed: bool,
    /// of the port
    number: u16,
    /// why it has more to do than others, a bit each, from `SCHEDULES` to `LOST_CREDITS`. what
    /// follows `profile` says more, but for the counters
    slow: u8,
    /// packets put on the wire, and their bytes
    packets: u64,
    bytes: u64,
    profile: Arc<Profile>,
    credits: Option<Box<LinkCredits>>,
    /// on a link that sends packets again, when the last one begins to get through
    begins: Time,
    random: Random,
    marked: u64,
    trimmed: u64,
    dropped: u64,
    corrupted: u64,
    lost: u64,
    pauses: u64,
    /// when the last bit leaves of the last packet that the link has lost
    last_lost: Time,
    /// there once one has hit the link
    faults: Option<Box<Faults>>,
}

/// what the link loses besides, of which neither end is told
#[derive(Clone)]
struct Faults {
    /// the link is cut until then
    cut: Time,
    /// of the link, and of the switch on the way to the port
    link: Vec<Fault>,
    switch: Vec<Fault>,
    /// packets that the switch has lost
    lost: u64,
    /// their own numbers: a fault changes nothing else that is drawn at the port
    random: Random,
}

#[derive(Clone)]
struct Fault {
    until: Time,
    loss: PacketLoss,
    /// packets that it could have hit
    matched: u64,
}

impl Faults {
    /// why a packet is lost that goes on the wire at `now`, if it is
    fn on_link<G>(&mut self, now: Time, packet: &Fields<G>) -> Option<LossReason> {
        let is_lost = lose(&mut self.link, now, packet, &mut self.random);
        match now < self.cut {
            true => Some(LossReason::LinkCut),
            false => is_lost.then_some(LossReason::Silent),
        }
    }
}

/// whether one of `faults` loses a packet at `now`. each counts it
fn lose<G>(faults: &mut [Fault], now: Time, packet: &Fields<G>, random: &mut Random) -> bool {
    let mut is_lost = false;
    for Fault {
        until,
        loss,
        matched,
    } in faults
    {
        if now < *until && loss.packets.matches(packet) {
            *matched += 1;
            is_lost |= loss.model.corrupts(*matched, random);
        }
    }
    is_lost
}

// those asked for at once are next to each other: for Arm that is 1 instruction

/// `Port::slow_path` has a scheduler
const SCHEDULES: u8 = 1;
/// `Transmitter::credits` are there
const CREDITS: u8 = 1 << 1;
/// the link has a `LossModel`
const CORRUPTS: u8 = 1 << 2;
/// an outage or a fault has begun. goes with the first packet that leaves after all are over
const IMPAIRED: u8 = 1 << 3;
/// `Port::call_back` was asked for
const CALLS_BACK: u8 = 1 << 4;
/// the link has lost packets with credits, and a CC_Update is to say so
const LOST_CREDITS: u8 = 1 << 5;

/// who keeps a class of a port from sending
#[derive(Clone, Copy)]
pub(super) enum HeldBy {
    /// the far end, by PFC
    FarEnd,
    /// the program of the switch
    Program,
}

/// what every visit needs of a port is in one line of the cache: up to `Transmitter::profile`.
/// `Shim`: of the switches' program
#[repr(C, align(64))]
#[derive(Clone)]
pub struct Port<Shim = ()> {
    /// bit `c`: class `c` has packets queued
    waiting: u32,
    /// bit `c`: class `c` may not send, since someone holds it. always set for a class that has a
    /// shaper or credits, which know more
    held: u32,
    /// bytes queued in all classes
    queued: u64,
    tx: Transmitter,
    queues: Box<[ClassQueue<Shim>]>,
    /// by `HeldBy`, as `held`
    holders: [u32; 2],
    slow_path: Option<Box<SlowPath>>,
    /// of the port at the far end. none for an optical circuit switch, which sees to its fibers
    /// itself
    inbound: Option<Arc<Profile>>,
}

impl Transmitter {
    /// a packet from the queue of `class`. `behind`: bytes that stay queued. returns whether the
    /// port has no credits and its link loses nothing
    #[inline(always)]
    fn transmit<G: Copy>(
        &mut self,
        now: Time,
        class: u8,
        (packet, headers): (&mut Fields<G>, Slot),
        behind: u64,
        out: &mut impl Wire<Shim = G>,
    ) -> bool {
        let is_plain = self.slow & (CREDITS | CORRUPTS | IMPAIRED) == 0;
        let profile = &*self.profile;
        let metadata = EgressMetadata {
            now,
            port: self.number.into(),
            speed: profile.link.speed,
            tx_bytes: self.bytes,
        };
        (self.on_wire, self.class) = (packet.bytes() as u16, class);
        out.egress(metadata, || behind, packet, headers);
        self.packets += 1;
        self.bytes += u64::from(packet.bytes());
        if !is_plain {
            self.transmit_slow(now, class, (packet, headers), out);
            return false;
        }
        let (takes, delay) = profile.wire.of(packet.bytes());
        (self.free_at, self.until) = profile.wire.ends(now.as_ps() + takes);
        let (edge, headers) = (OutEdge(self.number.into()), Some(headers));
        out.send((now, delay), edge, &Frame::Packet(*packet), headers);
        true
    }

    /// with credits, or on a link that loses packets
    #[inline(never)]
    fn transmit_slow<G: Copy>(
        &mut self,
        now: Time,
        class: u8,
        (packet, headers): (&Fields<G>, Slot),
        out: &mut impl Wire<Shim = G>,
    ) {
        let idle = now - self.free_at.min(now);
        let credits = self.credits.as_mut();
        let sets = credits.map_or(0, |credits| {
            credits.spends((now, idle.as_ps()), class, packet.bytes())
        });
        if self.slow & (CORRUPTS | IMPAIRED) == 0 {
            let wire = &self.profile.wire;
            let (takes, delay) = wire.of(packet.bytes());
            let sets = wire.time(sets.into());
            (self.free_at, self.until) = wire.ends(now.as_ps() + takes + sets);
            self.arrives_there(class);
            let (edge, headers) = (OutEdge(self.number.into()), Some(headers));
            let times = (now, delay + Duration::from_ps(sets));
            return out.send(times, edge, &Frame::Packet(*packet), headers);
        }
        self.recover(now);
        let Profile {
            link, head, gap, ..
        } = *self.profile;
        let preamble = u64::from(link.preamble + sets);
        let sent = link.speed.time(preamble + u64::from(packet.bytes()));
        let (begins, whole) = match link.loss {
            LossModel::None => (now, true),
            _ => self.corrupt_or_retry(now, sent),
        };
        self.begins = begins;
        self.until = begins + sent;
        self.free_at = self.until + gap;
        let reason = match whole {
            true => (self.faults.as_mut()).and_then(|faults| faults.on_link(begins, packet)),
            false => Some(LossReason::Corrupted),
        };
        // a packet that is lost takes its time on the wire all the same
        if let Some(reason) = reason {
            self.loses(now, None, out);
            out.free(headers);
            return out.lost(now, || Loss::of(packet, reason, Some(self.number.into())));
        }
        self.arrives_there(class);
        let heard = match packet.bytes() > head {
            true => link.speed.time(preamble + u64::from(head)),
            false => sent,
        };
        let times = (now, begins - now + heard + link.delay);
        let (edge, headers) = (OutEdge(self.number.into()), Some(headers));
        out.send(times, edge, &Frame::Packet(*packet), headers);
    }

    /// the packet on the wire gets through
    #[inline(always)]
    fn arrives_there(&mut self, class: u8) {
        if let Some(credits) = &mut self.credits {
            credits.arrives_there(self.until + self.profile.link.delay, class);
        }
    }

    /// it does not. `there`: when it was to come to the far end, if it was
    #[cold]
    fn loses(&mut self, now: Time, there: Option<Time>, out: &mut impl Wire) {
        self.lost += 1;
        self.last_lost = self.until;
        let (credits, class) = (self.credits.as_mut(), self.class);
        if let Some(at) = credits.and_then(|credits| credits.loses(now, class, there)) {
            self.slow |= LOST_CREDITS;
            out.due(at, self.number.into());
        }
    }

    /// a packet goes, so no outage is on. what is over of the faults no longer matters
    fn recover(&mut self, now: Time) {
        let is_over = self.faults.as_mut().is_none_or(|faults| {
            let active = [&mut faults.link, &mut faults.switch];
            let over = active.map(|active| {
                active.retain(|fault| now < fault.until);
                active.is_empty()
            });
            over == [true, true] && now >= faults.cut
        });
        if is_over {
            self.slow &= !IMPAIRED;
        }
    }

    /// on a link that corrupts packets: when this one begins, which takes `sent`, after those
    /// that a retry repeats. and whether it gets through
    #[inline(never)]
    fn corrupt_or_retry(&mut self, now: Time, sent: Duration) -> (Time, bool) {
        let Link { loss, retry, .. } = self.profile.link;
        let mut begins = now;
        let mut count = self.packets + retry.map_or(0, |_| self.corrupted);
        while loss.corrupts(count, &mut self.random) {
            self.corrupted += 1;
            let Some(turnaround) = retry else {
                return (begins, false);
            };
            begins = begins + sent + turnaround;
            count += 1;
        }
        (begins, true)
    }
}

impl Marking {
    /// `packet` finds or leaves so many bytes, and is marked if they are enough. whether it is
    #[inline(never)]
    fn mark<G>(
        &self,
        bytes: u64,
        packet: &mut Fields<G>,
        profile: &Profile,
        random: &mut Random,
    ) -> bool {
        let here = self.last_hop || !profile.faces_host;
        let is_marked = here && packet.ecn() == Ecn::Ect && self.marks(bytes, random);
        if is_marked {
            packet.mark();
        }
        is_marked
    }

    fn marks(&self, bytes: u64, random: &mut Random) -> bool {
        let Marking {
            kmin, kmax, pmax, ..
        } = *self;
        // the second number is drawn only below `ALWAYS`: a profile without `pmax` draws
        // what it drew before there was one
        let mut ramp = || {
            random.below(kmax - kmin) < bytes - kmin
                && (pmax >= Marking::ALWAYS
                    || random.below(Marking::ALWAYS.into()) < u64::from(pmax))
        };
        bytes > kmin && (bytes > kmax || ramp())
    }
}

/// bytes of the first packet of a class
fn first<G>(queues: &[ClassQueue<G>]) -> impl Fn(usize) -> Option<u32> {
    |class| (queues[class].packets.front()).map(|queued| queued.bytes())
}

impl<G: Copy> Port<G> {
    /// port `number` of its node, sending on the outgoing edge of that number
    pub(super) fn new(number: u32, profile: Arc<Profile>, random: Random) -> Port<G> {
        let queues: Vec<_> = profile.classes.iter().map(|class| class.config).collect();
        let scheduler = Scheduler::new(&queues);
        let held = scheduler.as_ref().map_or(0, Scheduler::shaped);
        let slow_path = scheduler.map(|scheduler| {
            Box::new(SlowPath {
                scheduler: Some(scheduler),
                down: None,
            })
        });
        let mut slow = if slow_path.is_some() { SCHEDULES } else { 0 };
        if profile.link.loss != LossModel::None {
            slow |= CORRUPTS;
        }
        Port {
            waiting: 0,
            held,
            queued: 0,
            tx: Transmitter {
                free_at: Time::ZERO,
                until: Time::ZERO,
                on_wire: 0,
                class: 0,
                armed: false,
                number: u16::try_from(number).expect("65,536 ports of a node at most"),
                slow,
                packets: 0,
                bytes: 0,
                profile,
                credits: None,
                begins: Time::ZERO,
                random,
                marked: 0,
                trimmed: 0,
                dropped: 0,
                corrupted: 0,
                lost: 0,
                pauses: 0,
                last_lost: Time::ZERO,
                faults: None,
            },
            queues: queues.iter().map(|_| ClassQueue::default()).collect(),
            holders: [0; 2],
            slow_path,
            inbound: None,
        }
    }

    pub(super) fn profile(&self) -> &Arc<Profile> {
        &self.tx.profile
    }

    /// the port at the far end sends as this says
    pub(super) fn set_inbound(&mut self, inbound: Arc<Profile>) {
        self.inbound = Some(inbound);
    }

    /// the link goes on at `speed`, for what the port sends. a packet on the wire goes on as it
    /// began. the far end hears of it behind that one, and ahead of the next
    pub(super) fn set_speed(&mut self, now: Time, speed: Speed, out: &mut impl Wire<Shim = G>) {
        let profile = self.tx.profile.at_speed(speed);
        let down = self.down().filter(|down| now < down.until());
        let wire = down.map_or(self.tx.free_at, |down| down.wire);
        let sent = wire.max(now + profile.least);
        let times = (now, sent - now + profile.link.delay);
        self.tx.profile = Arc::new(profile);
        let per_8_bytes = Time::from_ps(speed.0.as_ps()).into();
        let change = Frame::Control(Control::LinkSpeed { per_8_bytes });
        out.send(times, OutEdge(self.tx.number.into()), &change, None);
    }

    /// that comes in
    pub(super) fn set_inbound_speed(&mut self, per_8_bytes: PackedTime) {
        let speed = Speed(Time::from(per_8_bytes) - Time::ZERO);
        let inbound = self.inbound.take();
        self.inbound = inbound.map(|inbound| Arc::new(inbound.at_speed(speed)));
    }

    /// no faster than its link was made. and a fiber to an optical circuit switch keeps its speed
    pub(super) fn can_slow_to(&self, speed: Speed) -> bool {
        let (made, _) = self.tx.profile.made;
        speed.time(8) >= made.time(8) && !self.is_on_circuits()
    }

    /// it sends with credits, and its CF_Updates leave by `edge`. no packet has left it
    pub(super) fn set_credits(&mut self, cbfc: Cbfc, edge: Option<OutEdge>, times: LinkTimes) {
        let credits = LinkCredits::new(cbfc, (self.classes(), self.speed()), edge, times);
        self.tx.slow |= CREDITS;
        self.held |= credits.classes();
        self.tx.credits = Some(Box::new(credits));
    }

    #[inline(always)]
    pub(super) fn has_credits(&self) -> bool {
        self.tx.slow & CREDITS != 0
    }

    #[inline(always)]
    pub(super) fn credits_mut(&mut self) -> Option<&mut LinkCredits> {
        self.tx.credits.as_deref_mut()
    }

    /// while loops have them. `put_credits` follows
    #[inline(always)]
    pub(super) fn take_credits(&mut self) -> Option<Box<LinkCredits>> {
        self.tx.credits.take()
    }

    #[inline(always)]
    pub(super) fn put_credits(&mut self, credits: Option<Box<LinkCredits>>) {
        self.tx.credits = credits;
    }

    /// credits that it has used at the far end of its link for packets of `class`, and that are not
    /// back at `now`, the time that the run is at. with `CreditLimit::PerPort` those of all
    /// classes. none if that class has no credits
    pub fn credits_used(&self, now: Time, class: u8) -> Option<u32> {
        self.tx.credits.as_ref()?.used(now, class)
    }

    /// it leads to an optical circuit switch
    pub(super) fn is_on_circuits(&self) -> bool {
        self.inbound.is_none()
    }

    /// a packet of `bytes` comes in at `arrival`. when the far end sent its first bit, and its last
    pub(super) fn sent_by_peer(&self, arrival: Time, bytes: u32) -> Option<(Time, Time)> {
        let Profile { link, head, .. } = self.inbound.as_deref()?;
        let whole = link.serialization(bytes);
        let last = arrival + (whole - link.serialization(bytes.min(*head)));
        let before = |time: Time, span: Duration| time.as_ps().saturating_sub(span.as_ps());
        let last = Time::from_ps(before(last, link.delay));
        Some((Time::from_ps(before(last, whole)), last))
    }

    /// the link is cut from `now` to `until`. when a packet that was on it comes in at the latest
    pub(super) fn last_arrival_after_cut(&self, now: Time, until: Time) -> Option<Time> {
        let Profile { link, head, .. } = self.inbound.as_deref()?;
        // one that is sent again on the link may begin at any time before `until`
        let begins = link.retry.map_or(now, |_| until);
        let takes = link.serialization(u32::from(u16::MAX).min(*head)) + link.delay;
        Some(begins.checked_add(takes).unwrap_or(Time::MAX))
    }

    /// whether `ports`, all of one node, have the numbers of their places
    pub(super) fn are_numbered<'a>(mut ports: impl Iterator<Item = &'a Port<G>>) -> bool
    where
        G: 'a,
    {
        (0..)
            .zip(&mut ports)
            .all(|(place, port)| u32::from(port.tx.number) == place)
    }

    #[inline(always)]
    fn scheduler(&self) -> Option<&Scheduler> {
        match self.tx.slow & SCHEDULES {
            0 => None,
            _ => self.slow_path.as_ref()?.scheduler.as_ref(),
        }
    }

    #[inline(always)]
    fn down(&self) -> Option<&Down> {
        match self.tx.slow & IMPAIRED {
            0 => None,
            _ => self.slow_path.as_ref()?.down.as_ref(),
        }
    }

    #[inline(always)]
    fn limits(&self, class: u8) -> &Limits {
        &self.tx.profile.classes[usize::from(class)]
    }

    /// where a host has the packets of `class`: its last queue is for all classes from there on,
    /// unless it has credits, which are for one
    #[inline(always)]
    pub(super) fn queue_of(&self, class: u8) -> u8 {
        match self.has_credits() {
            true => class,
            false => class.min(self.queues.len().saturating_sub(1) as u8),
        }
    }

    /// whether the switch loses a packet on its way here, by a fault of its own
    #[inline(always)]
    pub(super) fn is_lost_on_its_way(
        &mut self,
        now: Time,
        packet: &Fields<G>,
        headers: Slot,
        out: &mut impl Wire<Shim = G>,
    ) -> bool {
        self.tx.slow & IMPAIRED != 0 && self.lose_on_its_way(now, (packet, headers), out)
    }

    #[cold]
    #[inline(never)]
    fn lose_on_its_way(
        &mut self,
        now: Time,
        packet: (&Fields<G>, Slot),
        out: &mut impl Wire<Shim = G>,
    ) -> bool {
        let faults = self.tx.faults.as_mut();
        let is_lost = faults
            .is_some_and(|faults| lose(&mut faults.switch, now, packet.0, &mut faults.random));
        if is_lost {
            self.lose(now, LossReason::Silent, packet, out);
        }
        is_lost
    }

    /// transmits a packet now if the port is idle, else queues it in the queue of `class`, trims
    /// or drops it. `limit`: bytes that a queue of this class, which holds this many, may hold
    /// now
    #[inline(always)]
    pub(super) fn admit(
        &mut self,
        now: Time,
        class: u8,
        (packet, headers): (&mut Fields<G>, Slot),
        limit: impl Fn(u8, u64) -> u64,
        out: &mut impl Wire<Shim = G>,
    ) -> Admission {
        let bytes = packet.bytes();
        // checked while the port is idle too: a class it lacks is a mistake in the set-up,
        // and would otherwise show as drops under load
        if usize::from(class) >= self.tx.profile.classes.len() {
            self.lacks_queue(class);
        }
        if self.may_transmit(now, class, bytes) {
            self.pass(now, class, (packet, headers), out);
            return Admission::Accepted;
        }
        if self.down().is_some_and(|down| down.drops(now)) {
            return self.lose(now, LossReason::LinkDown, (packet, headers), out);
        }
        let limits = self.limits(class);
        let size = (limits.config.size).min(limit(class, self.queues[usize::from(class)].bytes));
        let found = self.found(now, class);
        if found < limits.unmarked.0 && found + u64::from(bytes) <= size {
            self.push(now, class, (packet, headers), out);
            return Admission::Accepted;
        }
        let fields = *packet;
        self.admit_slow(now, class, Queued { fields, headers }, &limit, out)
    }

    /// the port is idle, and nothing holds a packet of `class` back
    #[inline(always)]
    fn may_transmit(&mut self, now: Time, class: u8, bytes: u32) -> bool {
        now >= self.tx.free_at
            && !self.tx.armed
            && (!self.is_held(class) || self.passes(now, class, bytes))
    }

    /// a packet goes at once. another may wait for credits, and those of this one may be back first
    #[inline(always)]
    fn pass(
        &mut self,
        now: Time,
        class: u8,
        sent: (&mut Fields<G>, Slot),
        out: &mut impl Wire<Shim = G>,
    ) {
        if !self.tx.transmit(now, class, sent, self.queued, out) {
            self.arm_for_next(now, out);
        }
    }

    #[inline(never)]
    fn arm_for_next(&mut self, now: Time, out: &mut impl Wire<Shim = G>) {
        if self.has_next() {
            self.arm(now, out);
        }
    }

    /// where a queue may mark, or has no room
    fn admit_slow(
        &mut self,
        now: Time,
        mut class: u8,
        mut arrival: Queued<G>,
        limit: &impl Fn(u8, u64) -> u64,
        out: &mut impl Wire<Shim = G>,
    ) -> Admission {
        let mut admission = Admission::Accepted;
        if !self.fits(now, (class, arrival.bytes()), limit) {
            admission = self.make_room(now, &mut class, &mut arrival, limit, out);
            if admission == Admission::Dropped {
                let lost = (&arrival.fields, arrival.headers);
                return self.lose(now, LossReason::QueueFull, lost, out);
            }
            // cut, and so of another class than the one that is paused
            if self.may_transmit(now, class, arrival.bytes()) {
                let sent = (&mut arrival.fields, arrival.headers);
                self.pass(now, class, sent, out);
                return admission;
            }
        }
        let found = self.found(now, class);
        self.mark(now, class, (MarkAt::Enqueue, found), &mut arrival.fields);
        self.push(now, class, (&arrival.fields, arrival.headers), out);
        admission
    }

    #[inline(always)]
    fn push(
        &mut self,
        now: Time,
        class: u8,
        (packet, headers): (&Fields<G>, Slot),
        out: &mut impl Wire<Shim = G>,
    ) {
        let bytes = u64::from(packet.bytes());
        let queue = &mut self.queues[usize::from(class)];
        let fields = *packet;
        queue.packets.push_back(Queued { fields, headers });
        queue.bytes += bytes;
        self.queued += bytes;
        self.waiting |= 1 << class;
        if self.has_next() && !self.arm(now, out) {
            self.wait(now, out);
        }
    }

    /// a packet waits that may go when the wire is free, if its shaper and its credits let it
    #[inline(always)]
    fn has_next(&self) -> bool {
        match self.tx.slow & (SCHEDULES | CREDITS) {
            0 => self.waiting & !self.held != 0,
            _ => self.open() != 0,
        }
    }

    /// the classes that wait, a bit each, without those that someone holds
    #[inline(always)]
    fn open(&self) -> u32 {
        self.waiting & !self.holders()
    }

    /// the queue of `arrival` has no room for it. drops others for it if the queue is by rank,
    /// or cuts it, or the newest packet queued in its place. what is cut goes to another class
    #[inline(never)]
    fn make_room(
        &mut self,
        now: Time,
        of: &mut u8,
        arrival: &mut Queued<G>,
        limit: &impl Fn(u8, u64) -> u64,
        out: &mut impl Wire<Shim = G>,
    ) -> Admission {
        let (class, bytes) = (*of, arrival.bytes());
        let rank = arrival.rank();
        let config = self.limits(class).config;
        if config.discipline == QueueDiscipline::Pfabric {
            loop {
                let queue = &self.queues[usize::from(class)].packets;
                let ranks = queue.iter().map(|queued| queued.rank()).enumerate();
                match ranks.max_by_key(|(_, rank)| *rank) {
                    Some((last, greatest)) if greatest > rank => {
                        let evicted = self.remove(class, last);
                        let lost = (&evicted.fields, evicted.headers);
                        self.lose(now, LossReason::QueueFull, lost, out);
                    }
                    _ => return Admission::Dropped,
                }
                if self.fits(now, (class, bytes), limit) {
                    return Admission::Accepted;
                }
            }
        }
        let Some(trimming) = config.trimming else {
            return Admission::Dropped;
        };
        if arrival.trim() != Trim::Trimmable {
            return Admission::Dropped;
        }
        let mut admission = Admission::Trimmed;
        let fits_in_place =
            |newest: &Queued<G>| newest.trim() == Trim::Trimmable && newest.bytes() >= bytes;
        if trimming.newest
            && self.tx.random.below(2) == 0
            && let queue = &mut self.queues[usize::from(class)]
            && let Some(newest) = queue.packets.back_mut()
            && fits_in_place(newest)
        {
            let shorter = u64::from(newest.bytes() - bytes);
            queue.bytes -= shorter;
            self.queued -= shorter;
            std::mem::swap(arrival, newest);
            admission = Admission::Accepted;
        }
        let trim = match trimming.last_hop && self.tx.profile.faces_host {
            true => Trim::TrimmedLastHop,
            false => Trim::Trimmed,
        };
        let packet = &mut arrival.fields;
        let lost = Loss::of(packet, LossReason::Trimmed, Some(self.tx.number.into()));
        packet.cut(trimming.size, trimming.class, trim);
        let bytes = packet.bytes();
        *of = trimming.class;
        if !self.fits(now, (trimming.class, bytes), limit) {
            return Admission::Dropped;
        }
        self.tx.trimmed += 1;
        out.lost(now, || lost);
        admission
    }

    /// takes packet number `at` out of the queue of a class
    #[inline(always)]
    fn remove(&mut self, class: u8, at: usize) -> Queued<G> {
        let queue = &mut self.queues[usize::from(class)];
        let queued = match at {
            0 => queue.packets.pop_front(),
            at => queue.packets.remove(at),
        };
        let queued = queued.expect("a packet that was found");
        let bytes = u64::from(queued.bytes());
        queue.bytes -= bytes;
        self.queued -= bytes;
        self.waiting &= !(u32::from(queue.packets.is_empty()) << class);
        queued
    }

    /// at the time that `due` said: a port with nothing queued, and nothing else to see to, is
    /// idle. false if it is for `tx_done` to say
    #[inline(always)]
    pub(super) fn falls_idle(&mut self) -> bool {
        let is_idle = self.waiting == 0 && self.tx.slow & !CALLS_BACK == 0;
        if is_idle {
            (self.tx.armed, self.tx.slow) = (false, 0);
        }
        is_idle
    }

    /// at a time that `due` or `Wire::due` said: transmits the next packet. false if the port may
    /// not send yet, as after an outage that has moved the time since
    #[inline(always)]
    pub(super) fn tx_done(&mut self, now: Time, out: &mut impl Wire<Shim = G>) -> bool {
        if self.tx.slow & LOST_CREDITS != 0 {
            self.synchronize(now, out);
        }
        if now < self.tx.free_at {
            // a packet may have its shaper or its credits, unless its class has been paused since.
            // an idle port finds out by itself that nothing may go
            if self.due() <= now {
                self.arm(now, out);
            } else if !self.tx.armed {
                self.wait(now, out);
            }
            return false;
        }
        self.tx.armed = false;
        self.tx.slow &= !CALLS_BACK;
        // all that has come in at this time has done so
        self.serve(now, now, out);
        true
    }

    /// the CC_Updates leave, if they are due. `Wire::due` may know of no time of the port but this
    #[cold]
    #[inline(never)]
    fn synchronize(&mut self, now: Time, out: &mut impl Wire<Shim = G>) {
        let is_up = self.is_up(now);
        let Some(mut credits) = self.take_credits() else {
            return;
        };
        if credits.cc_update() <= now {
            for lost in credits.synchronizes(now, is_up) {
                let update = Control::Credits(CreditUpdate::Lost, lost);
                let there = self.control(now, update, None, out);
                credits.synchronizes_there(there, lost);
            }
        }
        let next = credits.cc_update();
        if next == Time::MAX {
            self.tx.slow &= !LOST_CREDITS;
        }
        self.put_credits(Some(credits));
        for at in [next, self.sends_at()] {
            if now < at && at < Time::MAX {
                out.due(at, self.tx.number.into());
            }
        }
    }

    /// transmits the next packet of the first class that has one and is not paused, or of
    /// one that takes turns with it. `known`: credits that are back by then can be used
    #[inline(always)]
    fn serve(&mut self, now: Time, known: Time, out: &mut impl Wire<Shim = G>) {
        let class = match self.tx.slow & (SCHEDULES | CREDITS) {
            0 => match self.waiting & !self.held {
                0 => return,
                ready => ready.trailing_zeros() as u8,
            },
            _ => match self.pick(now, known) {
                Some(class) => class,
                None => return self.wait(now, out),
            },
        };
        let limits = &self.tx.profile.classes[usize::from(class)];
        let queue = &mut self.queues[usize::from(class)];
        if limits.config.discipline == QueueDiscipline::Fifo
            && let Some(first) = queue.packets.front_mut()
            && let bytes = u64::from(first.bytes())
            && queue.bytes - bytes < limits.unmarked.1
        {
            // where it is: a copy that is looked at is made field by field
            queue.bytes -= bytes;
            self.queued -= bytes;
            let sent = (&mut first.fields, first.headers);
            (self.tx).transmit(now, class, sent, self.queued, out);
            queue.packets.pop_front();
            if queue.packets.is_empty() {
                queue.packets.clear();
                self.waiting &= !(1 << class);
            }
        } else {
            self.serve_slow(now, class, out);
        }
        if self.has_next() && !self.arm(now, out) {
            self.took_no_time();
        }
    }

    /// what waits would wait for the end of a transmission that has no end of its own. a byte takes
    /// less than 1 ps above 8 Tb/s, if the link has neither preamble nor gap
    #[cold]
    fn took_no_time(&self) -> ! {
        panic!(
            "port {} sends a packet of {} bytes in less than 1 ps",
            self.tx.number, self.tx.on_wire
        );
    }

    /// where a queue may mark, or is by rank
    fn serve_slow(&mut self, now: Time, class: u8, out: &mut impl Wire<Shim = G>) {
        let queue = &self.queues[usize::from(class)];
        let next = match self.limits(class).config.discipline {
            QueueDiscipline::Fifo => 0,
            QueueDiscipline::Pfabric => first_of_least_rank(&queue.packets),
        };
        let mut queued = self.remove(class, next);
        let left = self.queues[usize::from(class)].bytes;
        self.mark(now, class, (MarkAt::Dequeue, left), &mut queued.fields);
        let sent = (&mut queued.fields, queued.headers);
        (self.tx).transmit(now, class, sent, self.queued, out);
    }

    /// the class that sends next, where strict priority alone may not say
    #[inline(never)]
    fn pick(&mut self, now: Time, known: Time) -> Option<u8> {
        let mut ready = self.open();
        let first = first(&self.queues);
        let first = |class| first(class).expect("it waits");
        if let Some(credits) = &mut self.tx.credits {
            for class in ones((ready & credits.classes()).into()) {
                let suffice = credits.suffice(known, class as u8, first(class));
                ready &= !(u32::from(!suffice) << class);
            }
        }
        let slow_path = self.slow_path.as_mut();
        match slow_path.and_then(|slow_path| slow_path.scheduler.as_mut()) {
            Some(scheduler) => scheduler.pick(now, ready, first).map(|class| class as u8),
            None => (ready > 0).then_some(ready.trailing_zeros() as u8),
        }
    }

    /// whether a packet of a class that is held goes at once on an idle port: its shaper and its
    /// credits let it. those that are back now are there after it
    #[inline(never)]
    fn passes(&mut self, now: Time, class: u8, bytes: u32) -> bool {
        let at = usize::from(class);
        if self.holders() >> class & 1 != 0 || !self.queues[at].packets.is_empty() {
            return false;
        }
        let credits = self.tx.credits.as_mut();
        credits.is_none_or(|credits| credits.suffice(just_before(now), class, bytes)) && {
            let slow_path = self.slow_path.as_mut();
            let scheduler = slow_path.and_then(|slow_path| slow_path.scheduler.as_mut());
            scheduler.is_none_or(|scheduler| scheduler.passes(now, at, bytes))
        }
    }

    /// nothing is to be sent once the wire is free, and a packet may have to wait for its shaper or
    /// its credits
    #[inline(always)]
    fn wait(&self, now: Time, out: &mut impl Wire<Shim = G>) {
        if self.tx.slow & (SCHEDULES | CREDITS) != 0 {
            let at = self.next_chance();
            if at < Time::MAX {
                out.due(at.max(now), self.tx.number.into());
            }
        }
    }

    /// when an idle port has a packet that may go
    fn next_chance(&self) -> Time {
        let mut open = self.open();
        if open == 0 {
            return Time::MAX;
        }
        let (first, mut next) = (first(&self.queues), Time::MAX);
        if let Some(credits) = &self.tx.credits {
            let lacking = credits.lacking(open, &first);
            open &= !lacking;
            if lacking != 0 {
                next = credits.next();
            }
        }
        let shaped = self
            .scheduler()
            .and_then(|scheduler| scheduler.next(open, first));
        next.min(shaped.unwrap_or(Time::MAX))
    }

    /// when `tx_done` is next to be called. `Time::MAX`: nothing is queued that may go, or the
    /// link is down for good
    #[inline(always)]
    pub(super) fn due(&self) -> Time {
        match self.tx.slow & (SCHEDULES | CREDITS) {
            0 if self.tx.armed => self.tx.free_at,
            0 => Time::MAX,
            _ if self.tx.armed && self.tx.slow & LOST_CREDITS == 0 => self.tx.free_at,
            _ => self.due_besides(),
        }
    }

    #[inline(never)]
    fn due_besides(&self) -> Time {
        let credits = self.tx.credits.as_ref();
        let cc_update = credits.map_or(Time::MAX, |credits| credits.cc_update());
        cc_update.min(self.sends_at())
    }

    /// when the wire is free for the next packet
    #[inline(always)]
    pub(super) fn free_at(&self) -> Time {
        self.tx.free_at
    }

    /// how long a packet keeps the next waiting at least, in ps
    #[inline(always)]
    pub(super) fn takes(&self, bytes: u32) -> u64 {
        self.tx.profile.wire.takes(bytes)
    }

    /// when it may send what waits
    fn sends_at(&self) -> Time {
        match self.tx.armed {
            true => self.tx.free_at,
            false => self.next_chance(),
        }
    }

    /// the far end or the program pauses `class`, or lets it go on. the packet on the wire goes on
    pub(super) fn pause(
        &mut self,
        now: Time,
        by: HeldBy,
        (class, paused): (u8, bool),
        out: &mut impl Wire<Shim = G>,
    ) {
        self.hold(by, class, paused);
        if paused {
            self.tx.pauses += u64::from(matches!(by, HeldBy::FarEnd));
            self.disarm();
        } else {
            self.resume(now, out);
        }
    }

    /// `due` is not to say that there is something to do where nothing is left that may go
    #[inline(always)]
    fn disarm(&mut self) {
        self.tx.armed &= self.tx.slow & CALLS_BACK != 0 || self.has_next();
    }

    /// bytes that `classes`, a bit each, have queued
    #[inline(always)]
    pub(super) fn queued_in(&self, classes: u32) -> u64 {
        let waiting = ones((self.waiting & classes).into());
        waiting.map(|class| self.queues[class].bytes).sum()
    }

    /// keeps `class` from sending, or no longer. `resume` follows
    fn hold(&mut self, by: HeldBy, class: u8, held: bool) {
        let holder = &mut self.holders[by as usize];
        if *holder >> class & 1 != u32::from(held) {
            *holder ^= 1 << class;
            let credits = self.tx.credits.as_ref();
            let credited = credits.map_or(0, |credits| credits.classes());
            let shaped = self.scheduler().map_or(0, Scheduler::shaped);
            self.held = self.holders() | credited | shaped;
        }
    }

    /// bit `c`: someone holds class `c`
    #[inline(always)]
    fn holders(&self) -> u32 {
        self.holders[0] | self.holders[1]
    }

    /// an idle port sends its next packet, if one may leave
    fn resume(&mut self, now: Time, out: &mut impl Wire<Shim = G>) {
        if now >= self.tx.free_at && !self.tx.armed {
            self.serve(now, just_before(now), out);
        } else if self.has_next() {
            self.arm(now, out);
        }
    }

    fn is_held(&self, class: u8) -> bool {
        self.held >> class & 1 != 0
    }

    /// sends `control` ahead of every packet queued, once the packet on the wire has left. returns
    /// when it is at the far end.
    /// simplified: gets through a link that is down. in hardware a pause expires and is sent
    /// again, so none that ends meanwhile holds the far end for good
    pub(super) fn control(
        &mut self,
        now: Time,
        control: Control,
        headers: Option<Slot>,
        out: &mut impl Wire<Shim = G>,
    ) -> Time {
        let frame = Frame::Control(control);
        let Link {
            speed, ifg, delay, ..
        } = self.tx.profile.link;
        let preamble = self.tx.profile.link.preamble;
        let down = self
            .slow_path
            .as_mut()
            .and_then(|slow_path| slow_path.down.as_mut());
        let down = down.filter(|down| now < down.until());
        let wire = down.as_ref().map_or(self.tx.free_at, |down| down.wire);
        let sent = wire.max(now) + speed.time(u64::from(preamble + frame.bytes()));
        let wire = sent + speed.time(ifg.into());
        if let Some(down) = down {
            down.wire = wire;
        }
        if wire > self.tx.free_at {
            self.tx.free_at = wire;
            if self.tx.armed {
                self.is_due(out);
            }
        }
        out.send(
            (now, sent - now + delay),
            OutEdge(self.tx.number.into()),
            &frame,
            headers,
        );
        sent + delay
    }

    /// `tx_done` is to be called when the port may next send. false if it may now
    #[inline(always)]
    fn arm(&mut self, now: Time, out: &mut impl Wire<Shim = G>) -> bool {
        if !self.tx.armed && self.tx.free_at > now {
            self.tx.armed = true;
            self.is_due(out);
        }
        self.tx.armed
    }

    /// the same though nothing waits
    pub(super) fn call_back(&mut self, now: Time, out: &mut impl Wire<Shim = G>) -> bool {
        let calls_back = self.arm(now, out);
        self.tx.slow = self.tx.slow & !CALLS_BACK | if calls_back { CALLS_BACK } else { 0 };
        calls_back
    }

    fn is_due(&self, out: &mut impl Wire<Shim = G>) {
        // a link that is down for good says when it comes up again, if it does
        if self.tx.free_at < Time::MAX {
            out.due(self.tx.free_at, self.tx.number.into());
        }
    }

    /// the packet on the wire goes on, but for a link that is cut (`Cuts`). true if the port
    /// sends from now, as in `tx_done`
    pub(super) fn link_down(
        &mut self,
        now: Time,
        outage: Outage,
        out: &mut impl Wire<Shim = G>,
    ) -> bool {
        let wire = self.tx.free_at;
        self.tx.slow |= IMPAIRED;
        let slow_path = self.slow_path.get_or_insert_default();
        let down = slow_path.down.get_or_insert(Down {
            wire,
            cut: Time::ZERO,
            disabled: (Time::ZERO, WhileDown::Hold),
        });
        if now >= down.until() {
            down.wire = wire;
        }
        match outage {
            Outage::LinkCut { until } => down.cut = down.cut.max(until),
            Outage::Disabled { until, packets } => down.disabled = (until, packets),
        }
        let until = down.wire.max(down.until());
        let was = std::mem::replace(&mut self.tx.free_at, until);
        if down.drops(now) {
            (self.waiting, self.queued) = (0, 0);
            for class in 0..self.queues.len() {
                self.queues[class].bytes = 0;
                for queued in std::mem::take(&mut self.queues[class].packets) {
                    let lost = (&queued.fields, queued.headers);
                    self.lose(now, LossReason::LinkDown, lost, out);
                }
            }
            self.disarm();
        }
        if !self.tx.armed || self.tx.free_at == was {
            return false;
        }
        if self.tx.free_at > now {
            self.is_due(out);
            return false;
        }
        self.tx_done(now, out)
    }

    /// until `until` the link loses packets, and neither end is told
    pub(super) fn begin_link_loss(&mut self, until: Time, loss: PacketLoss) {
        let matched = 0;
        (self.fault().link).push(Fault {
            until,
            loss,
            matched,
        });
    }

    /// until `until` the switch loses packets on their way here
    pub(super) fn begin_switch_loss(&mut self, until: Time, loss: PacketLoss) {
        let matched = 0;
        (self.fault().switch).push(Fault {
            until,
            loss,
            matched,
        });
    }

    /// until `until` the link is cut: what is on it is lost at the far end (`Cuts`), and what
    /// goes on it at this one
    pub(super) fn begin_cut(&mut self, now: Time, until: Time, out: &mut impl Wire<Shim = G>) {
        let last = self.tx.until;
        let begins = (self.tx.profile.link.retry).map_or(now, |_| self.tx.begins);
        // an optical circuit switch counts what it loses
        let is_hit = now < last.min(until) && begins < until && !self.is_on_circuits();
        let faults = self.fault();
        faults.cut = faults.cut.max(until);
        // it is lost once
        if is_hit && self.tx.last_lost < last {
            let there = last + self.tx.profile.link.delay;
            self.tx.loses(now, Some(there), out);
        }
    }

    /// one begins
    fn fault(&mut self) -> &mut Faults {
        self.tx.slow |= IMPAIRED;
        let Transmitter { faults, random, .. } = &mut self.tx;
        faults.get_or_insert_with(|| {
            Box::new(Faults {
                cut: Time::ZERO,
                link: Vec::new(),
                switch: Vec::new(),
                lost: 0,
                random: random.fork(),
            })
        })
    }

    pub(super) fn is_up(&self, now: Time) -> bool {
        self.down().is_none_or(|down| now >= down.until())
    }

    /// when its link is up again, or was. `Time::MAX`: it stays down for now
    pub(super) fn up_at(&self) -> Time {
        let slow_path = self.slow_path.as_ref();
        let down = slow_path.and_then(|slow_path| slow_path.down.as_ref());
        down.map_or(Time::ZERO, Down::until)
    }

    pub fn speed(&self) -> Speed {
        self.tx.profile.link.speed
    }

    /// what the port sends over
    pub fn link(&self) -> &Link {
        &self.tx.profile.link
    }

    /// how the queue of `class` is set up. a class that the port does not have panics
    pub fn queue(&self, class: u8) -> &Queue {
        &self.limits(class).config
    }

    /// whether a host is at the far end
    pub fn faces_host(&self) -> bool {
        self.tx.profile.faces_host
    }

    pub(super) fn classes(&self) -> usize {
        self.queues.len()
    }

    /// a packet of these classes leaves its queue at the head alone and enters as it came
    pub fn is_fifo(&self, classes: Classes) -> bool {
        are_fifo(
            self.tx.profile.classes.iter().map(|class| &class.config),
            classes,
        )
    }

    #[cold]
    fn lacks_queue(&self, class: u8) -> ! {
        let (port, queues) = (self.tx.number, self.classes());
        panic!("a packet of class {class} at port {port}, which has {queues} queues");
    }

    /// class of the packet sent last
    #[inline(always)]
    pub(super) fn last_class(&self) -> u8 {
        self.tx.class
    }

    /// reads something of all that `run_batch` needs of the packets that wait
    pub(super) fn prefetch(&self) -> u64 {
        let first = |class: &ClassQueue<G>| class.packets.front().map_or(0, |first| first.bytes());
        self.queues
            .iter()
            .map(|class| u64::from(first(class)))
            .sum()
    }

    /// bytes queued, the packet on the wire not counted
    pub fn queue_length(&self) -> u64 {
        self.queued
    }

    /// the same of one traffic class
    pub fn class_queue_length(&self, class: u8) -> u64 {
        self.queues
            .get(usize::from(class))
            .map_or(0, |queue| queue.bytes)
    }

    /// packets of one class that are queued. a queue that is empty may be out of the cache
    pub(super) fn packets(&self, class: u8) -> usize {
        match self.waiting >> class & 1 {
            0 => 0,
            _ => self.queues[usize::from(class)].packets.len(),
        }
    }

    /// nothing of it is on the wire any more
    pub(super) fn has_sent(&self, now: Time) -> bool {
        now >= self.tx.free_at
    }

    /// one of `queues`, a bit each, is empty
    pub(super) fn lacks(&self, queues: u32) -> bool {
        queues & !self.waiting != 0
    }

    /// `queue_of` for classes, a bit each
    pub(super) fn queues_of(&self, classes: u32) -> u32 {
        let last = self.queues.len() as u32 - 1;
        let beyond = classes >> last != 0;
        classes & ((1 << last) - 1) | u32::from(beyond) << last
    }

    pub(super) fn is_idle(&self, now: Time) -> bool {
        now >= self.tx.free_at && !self.tx.armed
    }

    /// the far end or the program of the switch has paused `class`
    pub fn is_paused(&self, class: u8) -> bool {
        self.holders() >> class & 1 != 0
    }

    pub fn counters(&self) -> PortCounters {
        let Transmitter {
            packets,
            bytes,
            marked,
            trimmed,
            dropped,
            corrupted,
            lost,
            pauses,
            ref faults,
            ..
        } = self.tx;
        PortCounters {
            packets,
            bytes,
            marked,
            trimmed,
            dropped,
            corrupted,
            lost: lost + faults.as_ref().map_or(0, |faults| faults.lost),
            pauses,
        }
    }

    /// not given the packet: one whose address goes to a call stays in memory, and is
    /// copied there once more on its way
    #[inline(always)]
    fn fits(&self, now: Time, (class, bytes): (u8, u32), limit: &impl Fn(u8, u64) -> u64) -> bool {
        (self.queues.get(usize::from(class))).is_some_and(|queue| {
            let size = (self.limits(class).config.size).min(limit(class, queue.bytes));
            self.found(now, class) + u64::from(bytes) <= size
        })
    }

    /// bytes of `class` here now: queued, and on the wire until the last bit has left
    #[inline(always)]
    fn found(&self, now: Time, class: u8) -> u64 {
        let on_wire = now <= self.tx.until && self.tx.class == class;
        let queue = self.queues.get(usize::from(class));
        let queued = queue.map_or(0, |queue| queue.bytes);
        queued
            + if on_wire {
                u64::from(self.tx.on_wire)
            } else {
                0
            }
    }

    /// marks `packet` if its class marks at this moment and `bytes`, those of its class, or
    /// those of the port are enough
    #[inline(always)]
    fn mark(&mut self, now: Time, class: u8, (at, bytes): (MarkAt, u64), packet: &mut Fields<G>) {
        let Some(marking) = self.limits(class).config.marking else {
            return;
        };
        let bytes = if marking.at == at {
            bytes
        } else if marking.at == MarkAt::Port && at == MarkAt::Enqueue {
            self.queued
                + if now <= self.tx.until {
                    self.tx.on_wire.into()
                } else {
                    0
                }
        } else {
            return;
        };
        let Transmitter {
            profile,
            random,
            marked,
            ..
        } = &mut self.tx;
        *marked += u64::from(marking.mark(bytes, packet, profile, random));
    }

    fn lose(
        &mut self,
        now: Time,
        reason: LossReason,
        (packet, headers): (&Fields<G>, Slot),
        out: &mut impl Wire<Shim = G>,
    ) -> Admission {
        match (reason, &mut self.tx.faults) {
            (LossReason::Silent, Some(faults)) => faults.lost += 1,
            _ => self.tx.dropped += 1,
        }
        out.free(headers);
        out.lost(now, || {
            Loss::of(packet, reason, Some(self.tx.number.into()))
        });
        Admission::Dropped
    }
}

/// a port as it is now. what it says of time is in durations, which are the same by every clock
#[derive(Clone, Copy)]
pub struct PortView<'a, Shim = ()> {
    port: &'a Port<Shim>,
    now: Time,
}

impl<Shim> std::ops::Deref for PortView<'_, Shim> {
    type Target = Port<Shim>;

    #[inline(always)]
    fn deref(&self) -> &Port<Shim> {
        self.port
    }
}

impl<'a, G: Copy> PortView<'a, G> {
    #[inline(always)]
    pub(super) fn new(port: &'a Port<G>, now: Time) -> PortView<'a, G> {
        PortView { port, now }
    }

    /// the link is up, for what the port sends
    pub fn is_up(&self) -> bool {
        self.port.is_up(self.now)
    }

    /// a packet would go on the wire at once
    pub fn is_idle(&self) -> bool {
        self.port.is_idle(self.now)
    }

    /// a packet of `bytes` would go on the wire at once or find room in the queue of `class`. a
    /// buffer that the queues share may have less
    pub fn has_room(&self, class: u8, bytes: u32) -> bool {
        self.is_idle() && !self.port.is_held(class)
            || self.port.fits(self.now, (class, bytes), &|_, _| u64::MAX)
    }

    /// how long a packet of `bytes` that came now would stay, until its last bit has left: if all
    /// that is queued goes ahead of it, nothing is paused and no more comes
    pub fn sojourn_time(&self, bytes: u32) -> Duration {
        let (port, link) = (self.port, self.port.link());
        let packets: usize = port.queues.iter().map(|class| class.packets.len()).sum();
        let between = u64::from(link.preamble + link.ifg) * packets as u64;
        let queued = link.speed.time(port.queued + between);
        port.tx.free_at.max(self.now) - self.now + queued + link.serialization(bytes)
    }
}

/// the last moment before `now`
fn just_before(now: Time) -> Time {
    Time::from_ps(now.as_ps().saturating_sub(1))
}

/// place of the first packet of the flow whose packet has the least rank
fn first_of_least_rank<G>(queue: &VecDeque<Queued<G>>) -> usize {
    let flow = |queued: &Queued<G>| queued.flow();
    let least = queue.iter().min_by_key(|queued| queued.rank()).map(flow);
    let first = queue.iter().position(|queued| Some(flow(queued)) == least);
    first.unwrap_or(0)
}

const _: () = assert!(std::mem::offset_of!(Port<()>, tx.profile) == 56, "one line");

#[cfg(test)]
mod tests;
