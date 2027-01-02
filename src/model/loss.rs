//! packets that do not get through: what a link loses, and what the trace says of each

use super::checks::{SHARE, check_range};
use super::classes::Classes;
use super::packet::{Address, Fields, SwitchId};
use super::random::Random;
use crate::rapid::Seed;
use std::num::NonZeroU64;

/// packets a link loses. simplified: by packet, whatever its length, where bit errors
/// lose long packets more often
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
#[non_exhaustive]
pub enum LossModel {
    #[default]
    None,
    /// every packet whose count on this link is a multiple of this
    Every(NonZeroU64),
    /// each packet by itself, with this chance in 2^32
    Bernoulli(u32),
}

impl LossModel {
    pub const ALL: LossModel = LossModel::Every(NonZeroU64::MIN);

    /// `Bernoulli` with this share of all packets, up to 1
    #[track_caller]
    pub fn random(rate: f64) -> LossModel {
        check_range("rate", rate, SHARE);
        if rate == 1.0 {
            return LossModel::ALL;
        }
        LossModel::Bernoulli((rate * 4_294_967_296.0) as u32)
    }

    /// whether packet number `count` is lost
    #[inline(always)]
    pub(super) fn corrupts(self, count: u64, random: &mut Random) -> bool {
        match self {
            LossModel::None => false,
            LossModel::Every(nth) => count.is_multiple_of(nth.get()),
            LossModel::Bernoulli(chance) => random.below(1 << 32) < u64::from(chance),
        }
    }
}

/// what a faulty link or switch loses: those of the packets that match which the model picks
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct PacketLoss {
    pub packets: Match,
    pub model: LossModel,
}

/// of all packets
impl From<LossModel> for PacketLoss {
    fn from(model: LossModel) -> PacketLoss {
        PacketLoss {
            packets: Match::ALL,
            model,
        }
    }
}

/// packets that a fault can hit, as an entry of a forwarding table that is wrong does. each field
/// narrows them down
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Match {
    /// from hosts of this switch, and to hosts of this one
    pub src: Option<SwitchId>,
    pub dst: Option<SwitchId>,
    pub classes: Classes,
    /// of all pairs of a source and a destination this share, in 2^32: always the same pairs
    pub pairs: u32,
    /// of all flows this share. a flow here is what has one entropy value, so of a flow that is
    /// sprayed it is this share of the packets
    pub flows: u32,
    /// another number, other pairs and flows
    pub salt: u64,
}

impl Match {
    pub const ALL: Match = Match {
        src: None,
        dst: None,
        classes: Classes::ALL,
        pairs: u32::MAX,
        flows: u32::MAX,
        salt: 0,
    };

    pub(super) fn matches<G>(&self, packet: &Fields<G>) -> bool {
        let (src, dst) = (packet.src(), packet.dst());
        let is_from = |switch: Option<SwitchId>, end: Address| {
            switch.is_none_or(|switch| switch == end.switch())
        };
        let ends = u64::from(src.bits()) << 32 | u64::from(dst.bits());
        let within = |share: u32, value: u64| {
            share == u32::MAX || Seed::new(self.salt).hash(&[ends, value]) as u32 <= share
        };
        self.classes.has(packet.class())
            && is_from(self.src, src)
            && is_from(self.dst, dst)
            && within(self.pairs, u64::MAX)
            && within(self.flows, packet.entropy().into())
    }
}

/// a packet that did not get through whole
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Loss {
    pub reason: LossReason,
    pub dst: Address,
    pub src: Address,
    /// as it came
    pub bytes: u32,
    /// of the node: where it was to leave, or had come in if its link was cut. none if it was
    /// to leave nowhere
    pub port: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[non_exhaustive]
pub enum LossReason {
    /// its queue had no room, or RED dropped it
    QueueFull,
    /// its queue had no room, and it goes on without its payload
    Trimmed,
    /// the program of the switch dropped it, such as a traffic manager without room
    Program,
    /// the link is down, and its port keeps nothing
    LinkDown,
    /// on its link as that was cut
    LinkCut,
    /// on its link, as `Link::loss` says
    Corrupted,
    /// by a fault of its link or of a switch, which no device sees: `Network::tx_loss` and
    /// `switch_loss`
    Silent,
    /// at an optical circuit switch, with no circuit or before it is lit
    NoCircuit,
    /// a switch had no route, or a host got a packet for another address
    Unroutable,
    /// at a switch, as `Packet::ttl` says
    TtlExceeded,
}

impl Loss {
    #[inline(always)]
    pub(super) fn of<G>(packet: &Fields<G>, reason: LossReason, port: Option<u32>) -> Loss {
        Loss {
            reason,
            dst: packet.dst(),
            src: packet.src(),
            bytes: packet.bytes(),
            port,
        }
    }
}
