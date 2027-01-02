//! Congestion Signaling (CSIG) of UE 1.1, section 4.2: the tag of a packet has the signal of
//! the bottleneck on its path, and which port that is. the receiver's answer reflects both
//! to the sender. the load of a port is that of its packets, each counted once: what the MAC
//! sends is left out (4.2.9.1.2), pause frames as well as retries of the link layer.
//! simplified: every packet has a tag, a tag takes no bytes on the wire, and values are not
//! quantized. not written: max(Delay), and queue depth, which the standard leaves optional

use super::{Events, Hop, Program, Signal};
use crate::kernel::{Duration, Time};
use crate::model::checks::check_wait;
use crate::model::packet::SwitchId;
use crate::model::port::Speed;
use std::convert::Infallible;

/// every switch of a network is to have the same
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Csig {
    pub signal: SignalType,
    /// over which a port takes its rate: `presets::ue_1_1::CSIG_INTERVAL`
    pub interval: Duration,
}

/// what a port writes into a tag that has a higher value
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
#[non_exhaustive]
pub enum SignalType {
    /// min(ABW), available bandwidth: bytes a second that the link could have carried on top
    #[default]
    MinAbw,
    /// min(ABW/C): the same in percent of the link
    MinRelativeAbw,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub struct Tag {
    worst: Option<Signal>,
    /// in an answer: switches leave it as it is
    back: bool,
}

/// the traffic of a port, by intervals counted from the start of the run
#[derive(Clone, Copy, Default, Debug)]
pub struct Meter {
    signal: SignalType,
    interval: Duration,
    at: (u32, u32),
    /// the interval of the last packet, when it ends, and what the port had sent before its first
    /// one
    number: u64,
    end: Time,
    sent: u64,
    /// what the port could have carried on top in the last whole interval before it
    value: u64,
}

impl Meter {
    /// a packet leaves in another interval than the last one
    #[cold]
    fn begin(&mut self, now: Time, tx_bytes: u64, speed: Speed) {
        let interval = self.interval.as_ps();
        let number = now.as_ps() / interval;
        let last = match number == self.number + 1 {
            true => tx_bytes - self.sent,
            false => 0,
        };
        (self.number, self.sent) = (number, tx_bytes);
        self.end = Time::from_ps((number + 1).saturating_mul(interval));
        let capacity = speed.bytes(self.interval);
        let left = capacity.saturating_sub(last);
        self.value = match self.signal {
            SignalType::MinAbw => {
                (u128::from(left) * 1_000_000_000_000 / u128::from(interval)) as u64
            }
            SignalType::MinRelativeAbw => {
                (u128::from(left) * 100 / u128::from(capacity.max(1))) as u64
            }
        };
    }
}

impl<H> Program<H> for Csig {
    type Shim = Tag;
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = Meter;

    const EVENTS: Events = Events::NONE.egress();
    const SELECTS_NEXT_HOPS: bool = false;
    const READS_ENTROPY: bool = false;
    const DUPLICATES_PACKETS: bool = false;

    fn registers(&self, switch: SwitchId, port: u32) -> Meter {
        check_wait("Csig::interval", self.interval);
        Meter {
            signal: self.signal,
            interval: self.interval,
            at: (switch.0, port),
            ..Meter::default()
        }
    }

    #[inline(always)]
    fn egress<P: Hop<H, Tag>>(meter: &mut Meter, hop: &mut P) {
        // an answer and a trimmed packet count as traffic, and their tags stay
        if hop.now() >= meter.end {
            meter.begin(hop.now(), hop.tx_bytes(), hop.speed());
        }
        let value = meter.value;
        let packet = hop.packet();
        let is_trimmed = packet.trim().is_trimmed();
        let Tag { worst, back } = &mut packet.shim;
        if !*back && !is_trimmed && worst.is_none_or(|worst| value < worst.value) {
            let (switch, port) = meter.at;
            *worst = Some(Signal {
                value,
                switch: SwitchId(switch),
                port,
            });
        }
    }

    #[inline(always)]
    fn signal(tag: &Tag) -> Option<Signal> {
        tag.worst
    }

    #[inline(always)]
    fn reflect(tag: &Tag) -> Tag {
        match tag.back {
            true => Tag::default(),
            false => Tag { back: true, ..*tag },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::Store;
    use crate::model::packet::{Address, Headers, Packet, Trim};
    use crate::model::program::{EgressHop, EgressMetadata};

    /// a port of 8 Gb/s, 1,000 bytes a microsecond, over intervals of 1 us. it sends 300 bytes
    /// in the first, 600 in the second, none in the third
    #[test]
    fn a_port_says_what_its_last_whole_interval_left() {
        let csig = Csig {
            signal: SignalType::MinRelativeAbw,
            interval: Duration::from_us(1),
        };
        let mut meter = Program::<()>::registers(&csig, SwitchId(3), 4);
        let mut store = Store::<Headers<(), ()>>::default();
        let headers = store.put(Headers::Transport(()));
        let host = Address::new(SwitchId(0), 0);
        let mut said = |ns, tx_bytes, trimmed, shim| {
            let trim = if trimmed { Trim::Trimmed } else { Trim::Never };
            let packet = Packet {
                trim,
                ..Packet::new(host, host, 300, ())
            };
            let mut packet = packet.split().0.with_shim(shim);
            let metadata = EgressMetadata {
                now: Time::ZERO + Duration::from_ns(ns),
                port: 4,
                speed: Speed::gbps(8),
                tx_bytes,
            };
            let hop = &mut EgressHop {
                metadata,
                queue_length: || 0,
                packet: &mut packet,
                headers,
                store: &mut store,
            };
            Csig::egress(&mut meter, hop);
            packet.shim
        };
        let tag = |value| {
            let (switch, port) = (SwitchId(3), 4);
            Tag {
                worst: Some(Signal {
                    value,
                    switch,
                    port,
                }),
                back: false,
            }
        };
        assert_eq!(said(500, 0, false, Tag::default()), tag(100));
        assert_eq!(said(1_000, 300, false, Tag::default()), tag(70));
        // the worst of a way stays, and so does what a trimmed packet or an answer has
        assert_eq!(said(1_300, 600, false, tag(60)), tag(60));
        assert_eq!(said(2_100, 900, true, tag(60)), tag(60));
        let answer = <Csig as Program<()>>::reflect(&tag(60));
        assert_eq!(said(2_200, 900, false, answer), answer);
        assert_eq!(<Csig as Program<()>>::signal(&answer), tag(60).worst);
        assert_eq!(said(2_300, 900, false, tag(60)), tag(40));
        // an interval without a packet, and then the next
        assert_eq!(said(4_100, 900, false, Tag::default()), tag(100));
    }
}
