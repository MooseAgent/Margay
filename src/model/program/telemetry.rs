//! in-band network telemetry (INT): every switch adds metadata to a packet, what its port
//! looks like as the packet leaves. the receiver sends it back

use super::{Events, Hop, Program, TrafficManager};
use crate::kernel::{Duration, Time};
use crate::model::packet::SwitchId;
use crate::model::port::Speed;
use crate::model::tcp::{self, mptcp};
use crate::model::{
    dcpim, expresspass, fastpass, homa, ndp, negotiator, open_loop, phost, rotor_lb, shoal, sird,
};
use crate::rapid;
use std::convert::Infallible;
use std::num::NonZeroU32;

/// a header with room for telemetry
pub trait TelemetryHeader {
    /// `port` is a number of its own for each port of the network
    #[inline(always)]
    fn add_hop(&mut self, _port: u64, _hop: HopMetadata) {}
}

/// those without: the packets of these transports pass as they are
macro_rules! no_room {
    ($($header:ty),+) => {
        $(impl TelemetryHeader for $header {})+
    };
}

no_room!((), open_loop::Header, tcp::Header, mptcp::Header);
no_room!(homa::Header, ndp::Header, phost::Header, dcpim::Header);
no_room!(expresspass::Header, fastpass::Header, sird::Header);
no_room!(negotiator::Header, rotor_lb::Header, shoal::Header);

/// a program for switches that only forward. behind any other it is a traffic manager:
/// `Managed::new(program, Telemetry)`
#[derive(Clone, Copy, Default, Debug)]
pub struct Telemetry;

impl Telemetry {
    /// the number of a port
    fn port(switch: SwitchId, port: u32) -> u64 {
        rapid::hash(&[switch.0.into(), port.into()], 0)
    }

    #[inline(always)]
    fn add_hop<G, H: TelemetryHeader>(port: u64, hop: &mut impl Hop<H, G>) {
        let (now, speed, sent) = (hop.now(), hop.speed(), hop.tx_bytes());
        let metadata = HopMetadata::new(now, speed, sent, hop.queue_length());
        if let Some(header) = hop.header() {
            header.add_hop(port, metadata);
        }
    }
}

impl<H: TelemetryHeader> Program<H> for Telemetry {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = u64;

    const EVENTS: Events = Events::NONE.egress();
    const SELECTS_NEXT_HOPS: bool = false;
    const READS_ENTROPY: bool = false;
    const DUPLICATES_PACKETS: bool = false;

    fn registers(&self, switch: SwitchId, port: u32) -> u64 {
        Telemetry::port(switch, port)
    }

    #[inline(always)]
    fn egress<P: Hop<H, ()>>(port: &mut u64, hop: &mut P) {
        Telemetry::add_hop(*port, hop);
    }
}

impl<H: TelemetryHeader> TrafficManager<H> for Telemetry {
    type Timer = Infallible;
    type Registers = u64;

    const EVENTS: Events = Events::NONE.egress();

    fn registers(&self, switch: SwitchId, port: u32) -> u64 {
        Telemetry::port(switch, port)
    }

    #[inline(always)]
    fn egress<G, P: Hop<H, G>>(port: &mut u64, hop: &mut P) {
        Telemetry::add_hop(*port, hop);
    }
}

/// what one switch adds. simplified: in full, where HPCC's header rounds the time to 1 ns
/// in 24 bits, the queue length to 80 bytes and the bytes sent to 128
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct HopMetadata {
    pub time: Time,
    pub tx_bytes: u64,
    pub queue_length: u32,
    /// picoseconds of 8 bytes
    speed: NonZeroU32,
}

impl HopMetadata {
    /// of a packet that leaves at `time` on a link of `speed`. the port had sent `tx_bytes` before,
    /// and has `queue_length` left
    #[inline(always)]
    pub fn new(time: Time, speed: Speed, tx_bytes: u64, queue_length: u64) -> HopMetadata {
        let speed = NonZeroU32::new(speed.time(8).as_ps() as u32);
        HopMetadata {
            time,
            tx_bytes,
            queue_length: u32::try_from(queue_length).unwrap_or(u32::MAX),
            speed: speed.expect("8 bytes take 1 ps at least"),
        }
    }

    pub fn speed(&self) -> Speed {
        Speed::per_8_bytes(Duration::from_ps(self.speed.get().into()))
    }
}

/// most switches on a path: the five of a fat tree
const HOPS: usize = 5;

/// what the switches of a path add, in order
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub struct PathMetadata {
    /// pathID: the exclusive or of the numbers of its ports
    path: u64,
    hops: [Option<HopMetadata>; HOPS],
}

impl PathMetadata {
    pub fn hops(&self) -> impl Iterator<Item = &HopMetadata> {
        self.hops.iter().flatten()
    }

    /// each hop as this packet found it, and as `before` did. none if that took another path,
    /// or was not before
    pub fn since<'a>(
        &'a self,
        before: &'a PathMetadata,
    ) -> Option<impl Iterator<Item = (&'a HopMetadata, &'a HopMetadata)>> {
        let pairs = || self.hops().zip(before.hops());
        let later = || pairs().all(|(now, before)| now.time > before.time);
        (self.path == before.path && later()).then(pairs)
    }
}

impl TelemetryHeader for PathMetadata {
    /// panics on a path of more than five switches
    fn add_hop(&mut self, port: u64, hop: HopMetadata) {
        self.path ^= port;
        let free = self.hops.iter_mut().find(|hop| hop.is_none());
        *free.expect("a path of more than five switches") = Some(hop);
    }
}
