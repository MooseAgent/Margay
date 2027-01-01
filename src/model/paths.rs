//! which path each packet takes, where its host decides. a switch hashes the entropy value of a
//! packet (`Multipath::Ecmp`), or takes it as the number of a shortest path
//! (`Multipath::SourceRouting`). a transport asks its `PathSelection` for the value of each
//! packet, and tells it what has become of those before

pub mod hermes;
mod repath;
mod spray;

pub use repath::{Moving, Repathing};
pub use spray::{EvSet, Spray, Spraying};

use super::directory::{Directory, HostId};
use super::packet::{Address, Ecn};
use crate::kernel::{Duration, Time};
use std::convert::Infallible;
use std::fmt::Debug;
use std::hash::Hash;

/// picks the paths of a host's packets. there is one at each host, for all its connections, so what
/// one of them finds out can serve the others. a copy of the one that the transport was made with
pub trait PathSelection: Clone + Send {
    /// what it keeps of a connection at one port of its sender: of a PDC on one plane with UET, of a
    /// flow with TCP
    type Connection: Clone + Send;
    /// what it tells the one at another host
    type Message: Copy + Eq + Hash + Debug + Send;
    type Timer: Copy + Eq + Hash + Debug + Send;

    /// `false`: there is no `init`, as with `Transport::HANDLES_INIT`
    const HANDLES_INIT: bool = true;
    /// false: a connection keeps its first path whatever becomes of its packets, so a transport
    /// need not ask or tell
    const CHANGES_PATHS: bool = true;

    /// a run begins, before the first flow
    fn init<E: Endpoint<Self>>(&mut self, _endpoint: &mut E) {}

    /// a connection begins
    fn connect<E: Endpoint<Self>>(&mut self, route: Route, endpoint: &mut E) -> Self::Connection;

    /// the path of the next packet. none: no path will do. with Ultra Ethernet the packet then waits
    /// until there is feedback, an answer to a probe, a message or a timer, and with TCP it takes
    /// the path of the one before
    fn next<E: Endpoint<Self>>(
        &mut self,
        connection: &mut Self::Connection,
        packet: Outgoing,
        endpoint: &mut E,
    ) -> Option<Path>;

    /// what has become of a packet
    fn feedback<E: Endpoint<Self>>(
        &mut self,
        _connection: &mut Self::Connection,
        _feedback: Feedback,
        _endpoint: &mut E,
    ) {
    }

    /// a window of data is acknowledged, about an RTT after it left: `acked` bytes, `marked` of
    /// them with ECN-CE. of TCP with DCTCP
    fn round<E: Endpoint<Self>>(
        &mut self,
        _connection: &mut Self::Connection,
        (_marked, _acked): (u64, u64),
        _endpoint: &mut E,
    ) {
    }

    /// an RTO has expired
    fn timeout<E: Endpoint<Self>>(
        &mut self,
        _connection: &mut Self::Connection,
        _endpoint: &mut E,
    ) {
    }

    /// a connection has ended
    fn close<E: Endpoint<Self>>(&mut self, _connection: Self::Connection, _endpoint: &mut E) {}

    /// the entropy value of an ACK that is about to leave this host. of TCP: with Ultra Ethernet
    /// what answers a packet takes that of the packet
    fn reply<E: Endpoint<Self>>(&mut self, reply: Reply, _endpoint: &mut E) -> u32 {
        reply.entropy
    }

    /// the answer to a probe has come. with the connection for which `Endpoint::probe` was called,
    /// if it was for one that still sends
    fn probed<E: Endpoint<Self>>(
        &mut self,
        _connection: Option<&mut Self::Connection>,
        _probed: Probed,
        _endpoint: &mut E,
    ) {
    }

    /// from the one at host `from`
    fn message<E: Endpoint<Self>>(
        &mut self,
        _from: HostId,
        _message: Self::Message,
        _endpoint: &mut E,
    ) {
    }

    /// with the connection for which `Endpoint::timer` was called, if it was for one that still
    /// sends
    fn timer<E: Endpoint<Self>>(
        &mut self,
        _connection: Option<&mut Self::Connection>,
        _timer: Self::Timer,
        _endpoint: &mut E,
    ) {
    }
}

/// a connection keeps the path that the id of its first flow gives
impl PathSelection for () {
    /// that id
    type Connection = u32;
    type Message = Infallible;
    type Timer = Infallible;

    const CHANGES_PATHS: bool = false;
    const HANDLES_INIT: bool = false;

    fn connect<E: Endpoint<()>>(&mut self, route: Route, _: &mut E) -> u32 {
        route.flow
    }

    fn next<E: Endpoint<()>>(&mut self, flow: &mut u32, _: Outgoing, _: &mut E) -> Option<Path> {
        Some(Path {
            index: 0,
            entropy: *flow,
        })
    }
}

/// the end of the paths, as a path selection sees it: its host. a port number the host does
/// not have panics
pub trait Endpoint<P: PathSelection> {
    fn now(&self) -> Time;
    fn host(&self) -> HostId;
    fn directory(&self) -> &Directory;
    /// the connection that this call is about has something that is not acknowledged, or still
    /// to send
    fn has_data(&self) -> bool;
    /// sends a probe to `to` from `port`, as large as an ACK and in the class of data. the
    /// transport there answers at once, in the class of ACKs. returns `Probed::sent` of that answer
    fn probe(&mut self, port: u32, to: HostId, path: Path) -> Time;
    /// sends `message` to `to` from `port` in a packet of `bytes`, in the class of ACKs. it can
    /// get lost
    fn send_message(&mut self, port: u32, to: HostId, path: Path, bytes: u32, message: P::Message);
    fn timer(&mut self, delay: Duration, timer: P::Timer);
}

/// of a connection: both ends, on the network of one port of its sender
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Route {
    pub host: HostId,
    pub port: u32,
    /// where that port attaches, and where `host` does
    pub from: Address,
    pub to: Address,
    /// `Flow::id` of its first flow
    pub flow: u32,
}

/// a packet about to leave
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Outgoing {
    /// `Flow::id`
    pub flow: u32,
    pub bytes: u32,
    pub kind: Kind,
    /// nothing else of the connection is on its way
    pub alone: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Kind {
    Data,
    /// data that was sent before
    Retransmission,
    /// no data, such as a question for an ACK
    Control,
}

/// an ACK for data of a flow
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Reply {
    pub from: Address,
    pub to: Address,
    /// `Flow::id`
    pub flow: u32,
    /// that it has otherwise: the id, and with `tcp::Config::protective_reroute` more
    pub entropy: u32,
}

/// a path, as the selection that picked it names it
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Path {
    /// what it hears of the packet has this number
    pub index: u16,
    /// of the packet
    pub entropy: u32,
}

/// what has become of a packet, as its sender knows
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Feedback {
    /// `Path::index`
    pub path: u16,
    pub fate: Fate,
    /// that this is the first to tell of, of the packet or also of others on other paths
    pub bytes: u64,
    /// none if an answer can be for another transmission of the packet
    pub rtt: Option<Duration>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Fate {
    /// arrived without ECN-CE
    Good,
    Marked,
    Trimmed,
    /// taken for lost
    Lost,
}

/// the answer to a probe
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Probed {
    /// the host that answered, and the port at which the probe left
    pub host: HostId,
    pub port: u32,
    /// `Path::index`
    pub path: u16,
    /// when the probe left, to the nanosecond: the same as `Endpoint::probe` returned
    pub sent: Time,
    /// it arrived with ECN-CE
    pub marked: bool,
}

/// packets of path selections, in the header of their transport
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Header<M> {
    Probe(Probe),
    Message(M),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Probe {
    pub path: u16,
    pub port: u8,
    pub sent: Time,
    /// how its sender finds the connection that it is for
    pub connection: Option<u32>,
    /// on its way back: whether it came marked
    pub marked: Option<bool>,
}

impl<M> Header<M> {
    /// of a packet with this. a probe is to see what data would
    pub(super) fn ecn(&self) -> Ecn {
        match self {
            Header::Probe(Probe { marked: None, .. }) => Ecn::Ect,
            _ => Ecn::NotEct,
        }
    }
}
