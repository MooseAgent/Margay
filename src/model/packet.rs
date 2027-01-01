//! what crosses a link: a packet's description, not its bytes

use super::NO_PORT;
use super::cbfc::{CreditCounts, CreditUpdate};
use super::port::WhileDown;
use crate::kernel::{Slot, Time};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU16;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

/// a packet switch, in the order they were added
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct SwitchId(pub u32);

/// a host, or the management port of an optical circuit switch, by the switch port it attaches
/// to. or a switch itself. the switch in the upper half
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Address(u32);

/// in place of the port, for the switch itself
const OWN: u32 = 0xffff;

impl Address {
    /// what is at the far end of a link, as the link-local addresses of IEEE 802.1 name it
    pub(super) const LINK: Address = Address::link_local(OWN);

    /// that of the link at `port` of the sender
    pub(super) const fn link_local(port: u32) -> Address {
        Address(OWN << 16 | port)
    }

    pub(super) const fn is_link_local(self) -> bool {
        self.switch().0 == OWN
    }

    /// panics for a switch or a port above 65,534. a `Network` has none
    pub const fn new(switch: SwitchId, port: u32) -> Address {
        let SwitchId(switch) = switch;
        assert!(switch < OWN && port < OWN, "65,535 of them at most");
        Address(switch << 16 | port)
    }

    /// `switch` itself: its program gets what is sent there
    pub const fn of(switch: SwitchId) -> Address {
        let SwitchId(switch) = switch;
        assert!(switch < OWN, "65,535 of them at most");
        Address(switch << 16 | OWN)
    }

    /// of a switch itself
    #[inline(always)]
    pub(super) const fn is_own(self) -> bool {
        self.port() == OWN
    }

    #[inline(always)]
    pub(super) const fn bits(self) -> u32 {
        self.0
    }

    #[inline(always)]
    pub const fn switch(self) -> SwitchId {
        SwitchId(self.0 >> 16)
    }

    #[inline(always)]
    pub const fn port(self) -> u32 {
        self.0 & 0xffff
    }
}

impl Hash for Address {
    fn hash<S: Hasher>(&self, state: &mut S) {
        (self.switch(), self.port()).hash(state);
    }
}

impl fmt::Debug for Address {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let (switch, port) = (self.switch(), self.port());
        f.debug_struct("Address")
            .field("switch", &switch.0)
            .field("port", &port)
            .finish()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Ecn {
    NotEct,
    Ect,
    Ce,
}

/// whether a full queue may cut the packet to its header, and whether one has: the
/// DSCP_TRIMMABLE, DSCP_TRIMMED and DSCP_TRIMMED_LASTHOP of UE 1.1, 3.6.4.4
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Trim {
    Never,
    Trimmable,
    Trimmed,
    /// by the port that faces the destination host: no other path would have fared better
    TrimmedLastHop,
}

impl Trim {
    pub fn is_trimmed(self) -> bool {
        matches!(self, Trim::Trimmed | Trim::TrimmedLastHop)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Packet<H> {
    pub dst: Address,
    pub src: Address,
    /// Ethernet frame size: destination address to FCS
    pub bytes: u32,
    /// entropy value: what switches hash for ECMP
    pub entropy: u32,
    /// place among the packets of a queue in `QueueDiscipline::Pfabric`, least first
    pub rank: u32,
    /// traffic class. class 0 is served first
    pub class: u8,
    pub ecn: Ecn,
    pub trim: Trim,
    /// 127 at most. each switch takes 1 off, and drops the packet if that leaves 0
    pub ttl: u8,
    pub header: H,
}

/// what links carry of a packet and switches read of it: 20 bytes, and the shim of the switches'
/// program. its headers stay where they are. as a message with its time that is half a line of the
/// cache
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Fields<Shim = ()> {
    dst: Address,
    src: Address,
    entropy: u32,
    rank: u32,
    bytes: u16,
    state: State,
    /// what one switch tells the next. a transport sees what `Program::signal` makes of it
    pub shim: Shim,
}

/// a packet at the program of a switch: its `Fields`, where its headers are, and where it came in. a
/// program sends, drops or consumes each once. a clone is for the copy of a run, and
/// `Asic::replicate` makes another packet
#[must_use]
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Descriptor<Shim = ()> {
    pub(super) fields: Fields<Shim>,
    pub(super) headers: Slot,
    /// a port, and the class it had there. `NOWHERE` for a packet of the switch's own
    pub(super) from: (u32, u8),
}

pub(super) const NOWHERE: (u32, u8) = (NO_PORT, 0);

impl<G> Descriptor<G> {
    /// the port that it came in at. none for a packet that the switch made
    #[inline(always)]
    pub fn ingress_port(&self) -> Option<u32> {
        self.ingress().map(|(port, _)| port)
    }

    #[inline(always)]
    pub(super) fn ingress(&self) -> Option<(u32, u8)> {
        Some(self.from).filter(|from| *from != NOWHERE)
    }
}

/// a packet in a queue
#[derive(Clone, Debug)]
pub(super) struct Queued<Shim> {
    pub fields: Fields<Shim>,
    pub headers: Slot,
}

impl<G> Deref for Queued<G> {
    type Target = Fields<G>;

    #[inline(always)]
    fn deref(&self) -> &Fields<G> {
        &self.fields
    }
}

impl<G> Deref for Descriptor<G> {
    type Target = Fields<G>;

    #[inline(always)]
    fn deref(&self) -> &Fields<G> {
        &self.fields
    }
}

impl<G> DerefMut for Descriptor<G> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Fields<G> {
        &mut self.fields
    }
}

/// from the lowest bit on: 5 for the class, 2 for ECN, 2 for trimming, and 7 for the TTL,
/// which is not 0
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct State(NonZeroU16);

/// in place of ECN, of what is not of a transport
const MESSAGE: u16 = 3;

const ECN: u32 = 5;
const TRIM: u32 = 7;
const TTL: u32 = 9;

impl State {
    /// none if something does not fit
    fn new(class: u8, ecn: Ecn, trim: Trim, ttl: u8) -> Option<State> {
        let state =
            u16::from(class) | (ecn as u16) << ECN | (trim as u16) << TRIM | u16::from(ttl) << TTL;
        let fits = class < 1 << ECN && ttl > 0 && ttl < 1 << (u16::BITS - TTL);
        NonZeroU16::new(state).filter(|_| fits).map(State)
    }

    /// the bits that `mask` leaves out, and those of `bits`
    fn with(self, mask: u16, bits: u16) -> State {
        State(NonZeroU16::new(self.0.get() & !mask | bits).expect("a TTL"))
    }

    #[inline(always)]
    fn with_ttl(self, more: i16) -> State {
        let state = self.0.get().wrapping_add_signed(more << TTL);
        State(NonZeroU16::new(state).expect("a TTL"))
    }
}

/// `bytes` of a packet, as its fields have them
#[inline(always)]
fn on_the_wire(bytes: u32) -> u16 {
    // in one comparison. a packet of no bytes would leave in no time, and a port counts on an end of
    // each transmission
    assert!(
        bytes.wrapping_sub(1) < u16::MAX.into(),
        "a packet has 1 to 65,535 bytes, and not {bytes}"
    );
    bytes as u16
}

#[cold]
fn no_state(class: u8, ttl: u8) -> State {
    panic!("a packet of class {class} with a TTL of {ttl}: they are 0 to 31 and 1 to 127")
}

impl<G> Fields<G> {
    #[inline(always)]
    pub fn dst(&self) -> Address {
        self.dst
    }

    #[inline(always)]
    pub fn src(&self) -> Address {
        self.src
    }

    #[inline(always)]
    pub fn bytes(&self) -> u32 {
        self.bytes.into()
    }

    #[inline(always)]
    pub fn set_bytes(&mut self, bytes: u32) {
        self.bytes = on_the_wire(bytes);
    }

    #[inline(always)]
    pub fn class(&self) -> u8 {
        (self.state.0.get() & 0x1f) as u8
    }

    #[inline(always)]
    pub fn set_class(&mut self, class: u8) {
        assert!(class < 1 << ECN, "a class below 32");
        self.state = self.state.with(0x1f, class.into());
    }

    #[inline(always)]
    pub fn ecn(&self) -> Ecn {
        match self.state.0.get() >> ECN & 3 {
            1 => Ecn::Ect,
            2 => Ecn::Ce,
            _ => Ecn::NotEct,
        }
    }

    /// it has a `Program::Message` or a command to a circuit switch, and no transport header
    #[inline(always)]
    pub fn is_message(&self) -> bool {
        self.state.0.get() >> ECN & 3 == MESSAGE
    }

    #[inline(always)]
    pub fn trim(&self) -> Trim {
        match self.state.0.get() >> TRIM & 3 {
            0 => Trim::Never,
            1 => Trim::Trimmable,
            2 => Trim::Trimmed,
            _ => Trim::TrimmedLastHop,
        }
    }

    #[inline(always)]
    pub fn ttl(&self) -> u8 {
        (self.state.0.get() >> TTL) as u8
    }

    #[inline(always)]
    pub fn rank(&self) -> u32 {
        self.rank
    }

    /// entropy value: what switches hash for ECMP
    #[inline(always)]
    pub fn entropy(&self) -> u32 {
        self.entropy
    }

    #[inline(always)]
    pub fn entropy_mut(&mut self) -> &mut u32 {
        &mut self.entropy
    }

    /// what a queue by rank tells flows apart by
    pub(super) fn flow(&self) -> (Address, Address, u32) {
        (self.src, self.dst, self.entropy)
    }

    /// ECN CE. what is not ECN-capable stays as it is
    pub fn mark(&mut self) {
        if self.ecn() == Ecn::Ect {
            self.state = self.state.with(3 << ECN, (Ecn::Ce as u16) << ECN);
        }
    }

    /// to `bytes` at most, in `class` from here on
    pub(super) fn cut(&mut self, bytes: u32, class: u8, trim: Trim) {
        self.bytes = self.bytes.min(u16::try_from(bytes).unwrap_or(u16::MAX));
        let bits = u16::from(class) | (trim as u16) << TRIM;
        self.state = self.state.with(0x1f | 3 << TRIM, bits);
    }

    /// a switch gets it, and takes 1 off its TTL, unless that is the last
    #[inline(always)]
    pub(super) fn goes_on(&mut self) -> bool {
        let goes_on = self.state.0.get() >= 2 << TTL;
        if goes_on {
            self.state = self.state.with_ttl(-1);
        }
        goes_on
    }

    /// puts back what `goes_on` took off
    pub(super) fn stays(&mut self) {
        self.state = self.state.with_ttl(1);
    }

    /// the packet with its headers
    #[inline(always)]
    pub(super) fn with<H>(&self, header: H) -> Packet<H> {
        Packet {
            dst: self.dst(),
            src: self.src(),
            bytes: self.bytes(),
            entropy: self.entropy,
            rank: self.rank,
            class: self.class(),
            ecn: self.ecn(),
            trim: self.trim(),
            ttl: self.ttl(),
            header,
        }
    }
}

impl Fields {
    #[inline(always)]
    pub(super) fn with_shim<G>(self, shim: G) -> Fields<G> {
        let Fields {
            dst,
            src,
            entropy,
            rank,
            bytes,
            state,
            shim: (),
        } = self;
        Fields {
            dst,
            src,
            entropy,
            rank,
            bytes,
            state,
            shim,
        }
    }
}

/// that of the packet, and the shim
impl<G: Hash> Hash for Fields<G> {
    fn hash<S: Hasher>(&self, state: &mut S) {
        self.with(()).hash(state);
        self.shim.hash(state);
    }
}

/// what a packet has beside its `Fields`
#[derive(Clone, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Headers<H, M> {
    Transport(H),
    /// `Program::Message`
    Message(M),
    /// a command to an optical circuit switch
    Connect(Connections),
}

impl<H> Packet<H> {
    /// in class 0, not ECN-capable, never trimmed, with an entropy value and a rank of 0 and a
    /// TTL of 64. others change that: `Packet { class: 1, ..Packet::new(dst, src, bytes, header) }`
    #[inline(always)]
    pub const fn new(dst: Address, src: Address, bytes: u32, header: H) -> Packet<H> {
        Packet {
            dst,
            src,
            bytes,
            entropy: 0,
            rank: 0,
            class: 0,
            ecn: Ecn::NotEct,
            trim: Trim::Never,
            ttl: 64,
            header,
        }
    }

    /// the same packet with another header
    pub(super) fn with<I>(&self, header: I) -> Packet<I> {
        Packet {
            dst: self.dst,
            src: self.src,
            bytes: self.bytes,
            entropy: self.entropy,
            rank: self.rank,
            class: self.class,
            ecn: self.ecn,
            trim: self.trim,
            ttl: self.ttl,
            header,
        }
    }

    /// what links and queues have of it, and its header
    #[inline(always)]
    pub(super) fn split(self) -> (Fields, H) {
        let state = State::new(self.class, self.ecn, self.trim, self.ttl);
        let fields = Fields {
            dst: self.dst,
            src: self.src,
            entropy: self.entropy,
            rank: self.rank,
            bytes: on_the_wire(self.bytes),
            state: state.unwrap_or_else(|| no_state(self.class, self.ttl)),
            shim: (),
        };
        (fields, self.header)
    }

    /// the same packet with what `change` makes of its header
    #[inline(always)]
    pub(super) fn map<I>(self, change: impl FnOnce(H) -> I) -> Packet<I> {
        let Packet {
            dst,
            src,
            bytes,
            entropy,
            rank,
            class,
            ecn,
            trim,
            ttl,
            header,
        } = self;
        Packet {
            dst,
            src,
            bytes,
            entropy,
            rank,
            class,
            ecn,
            trim,
            ttl,
            header: change(header),
        }
    }
}

impl<H, M> Packet<Headers<H, M>> {
    /// `split`, where what is not of a transport is a message
    pub(super) fn describe(self) -> (Fields, Headers<H, M>) {
        let (mut fields, headers) = self.split();
        if !matches!(headers, Headers::Transport(_)) {
            fields.state = fields.state.with(3 << ECN, MESSAGE << ECN);
        }
        (fields, headers)
    }
}

/// what a link carries
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Frame<Shim = ()> {
    /// its `Headers` are in the store of the run
    Packet(Fields<Shim>),
    Control(Control),
}

/// between two neighbors
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Control {
    /// priority flow control, IEEE 802.1Qbb: the far end stops sending `class`, or goes on.
    /// simplified: a pause lasts until it is lifted, where the standard gives it a time
    Pause { class: u8, paused: bool },
    /// a command to an optical circuit switch, at any port of it: how many connections.
    /// `Headers::Connect` is in the store of the run
    Connect(u32),
    /// credit-based flow control, between the two ends of a link
    Credits(CreditUpdate, CreditCounts),
    /// from an optical circuit switch: light is gone from this link, and is back at `until`.
    /// what a port does with its packets meanwhile goes with it
    LossOfSignal {
        until: PackedTime,
        packets: WhileDown,
    },
    /// packets that come over this link from here on take so long for each 8 bytes. this takes no
    /// time on the wire
    LinkSpeed { per_8_bytes: PackedTime },
}

/// a time in 2 words of 4 bytes, for a frame without gaps
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct PackedTime(u32, u32);

impl From<Time> for PackedTime {
    fn from(time: Time) -> PackedTime {
        PackedTime((time.as_ps() >> u32::BITS) as u32, time.as_ps() as u32)
    }
}

impl From<PackedTime> for Time {
    fn from(PackedTime(high, low): PackedTime) -> Time {
        Time::from_ps(u64::from(high) << u32::BITS | u64::from(low))
    }
}

// with its time, its slot and its edge half a line of the cache
const _: () = assert!(size_of::<Frame>() == 20);

impl<H, M> Headers<H, M> {
    /// none for a message
    #[inline(always)]
    pub(super) fn transport(&mut self) -> Option<&mut H> {
        match self {
            Headers::Transport(header) => Some(header),
            _ => None,
        }
    }
}

/// ports of an optical circuit switch, each with the one to connect it to, or nothing. all
/// at once
pub type Connections = Arc<[(u32, Option<u32>)]>;

/// bytes of a pause frame, of a CC_Update, and of a command without its connections
pub(super) const CONTROL: u32 = 64;

impl<G> Frame<G> {
    pub fn bytes(&self) -> u32 {
        match self {
            Frame::Packet(packet) => packet.bytes(),
            Frame::Control(Control::Pause { .. } | Control::Credits(..)) => CONTROL,
            Frame::Control(Control::Connect(connections)) => CONTROL + 8 * connections,
            Frame::Control(Control::LossOfSignal { .. } | Control::LinkSpeed { .. }) => 0,
        }
    }
}

impl<H: Hash, M: Hash> Hash for Headers<H, M> {
    fn hash<S: Hasher>(&self, state: &mut S) {
        match self {
            Headers::Transport(header) => header.hash(state),
            Headers::Message(message) => (u64::MAX, message).hash(state),
            Headers::Connect(connections) => (u64::MAX - 1, connections).hash(state),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packet_has_from_1_to_65_535_bytes() {
        for right in [1, 2, 65_534, 65_535] {
            assert_eq!(u32::from(on_the_wire(right)), right);
        }
        for wrong in [0, 65_536, u32::MAX] {
            assert!(std::panic::catch_unwind(|| on_the_wire(wrong)).is_err());
        }
    }

    #[test]
    fn fields_have_all_of_a_packet() {
        let (dst, src) = ((65_534, 65_534), (0, 1));
        let [dst, src] = [dst, src].map(|(switch, port)| Address::new(SwitchId(switch), port));
        for class in [0, 1, 31] {
            for ecn in [Ecn::NotEct, Ecn::Ect, Ecn::Ce] {
                for trim in [
                    Trim::Never,
                    Trim::Trimmable,
                    Trim::Trimmed,
                    Trim::TrimmedLastHop,
                ] {
                    for ttl in [1, 2, 127] {
                        let packet = Packet {
                            entropy: u32::MAX,
                            rank: 7,
                            class,
                            ecn,
                            trim,
                            ttl,
                            ..Packet::new(dst, src, 65_535, ())
                        };
                        let (mut fields, ()) = packet.split();
                        assert_eq!(fields.with(()), packet);
                        fields.mark();
                        fields.cut(64, 3, Trim::Trimmed);
                        let cut = Packet {
                            bytes: 64,
                            class: 3,
                            ecn: if ecn == Ecn::Ect { Ecn::Ce } else { ecn },
                            trim: Trim::Trimmed,
                            ..packet
                        };
                        assert_eq!(fields.with(()), cut);
                        assert_eq!(fields.goes_on(), ttl > 1);
                        if ttl > 1 {
                            assert_eq!(
                                fields.with(()),
                                Packet {
                                    ttl: ttl - 1,
                                    ..cut
                                }
                            );
                            fields.stays();
                        }
                        assert_eq!(fields.with(()), cut);
                    }
                }
            }
        }
    }

    /// a store has places of 32 bytes for headers, 2 to a line of the cache
    #[test]
    fn headers_take_as_few_places_as_they_can() {
        use crate::model::tcp::Algorithm;
        use crate::model::*;
        use std::convert::Infallible;
        fn places<T: Transport>() -> usize {
            size_of::<Option<Headers<T::Header, Infallible>>>().div_ceil(32)
        }
        assert_eq!(
            [places::<OpenLoop>(), places::<Ndp>(), places::<Tcp>()],
            [1; 3]
        );
        let two = [
            places::<Uet>(),
            places::<Roce<roce::dcqcn::Dcqcn>>(),
            places::<Mptcp<Algorithm>>(),
            places::<Homa>(),
            places::<Phost>(),
            places::<Dcpim>(),
            places::<Sird>(),
            places::<ExpressPass>(),
            places::<Fastpass>(),
            places::<RotorLb>(),
            places::<Negotiator>(),
            places::<Shoal>(),
        ];
        assert_eq!(two, [2; 12]);
    }

    #[test]
    fn what_has_no_room_is_refused() {
        let has_room = |class, ttl| State::new(class, Ecn::Ce, Trim::TrimmedLastHop, ttl).is_some();
        assert!(has_room(31, 127) && has_room(0, 1));
        assert!(!has_room(32, 64) && !has_room(0, 0) && !has_room(0, 128));
    }
}
