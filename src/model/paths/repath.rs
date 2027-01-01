//! a connection that moves to another path when many of its packets come marked: FlowBender
//! (Kabbani et al., CoNEXT 2014) and PLB (Qureshi et al., SIGCOMM 2022)

use super::{Endpoint, Outgoing, Path, PathSelection, Route};
use crate::kernel::{Duration, Time};
use std::convert::Infallible;

/// an RTT with `threshold` of its bytes marked, in parts per million, or more is congested. by
/// `PathSelection::round`, so with DCTCP alone
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Repathing {
    pub congestion_threshold: u32,
    /// congested RTTs in a row, after which a connection moves
    pub rounds: u32,
    /// the same for one with nothing in flight, as before each flow of
    /// `tcp::Config::persistent_connections`
    pub idle_rounds: u32,
    /// it stays this long after an RTO, which may have moved it away from a failure
    pub suspend_after_rto: Duration,
}

/// one that moves: it takes another entropy value, and switches that hash it for ECMP send its
/// packets another way
#[derive(Clone, Copy, Debug)]
pub struct Moving {
    entropy: u32,
    /// times it has moved
    moves: u16,
    /// congested RTTs in a row
    congested: u32,
    stays_until: Time,
}

impl Moving {
    pub(in crate::model) fn new(entropy: u32) -> Moving {
        Moving {
            entropy,
            moves: 0,
            congested: 0,
            stays_until: Time::ZERO,
        }
    }

    fn move_after(&mut self, rounds: u32, now: Time) {
        if self.congested >= rounds && now >= self.stays_until {
            self.congested = 0;
            self.entropy = self.entropy.wrapping_add(1);
            self.moves = self.moves.wrapping_add(1);
        }
    }
}

/// none: a connection keeps the path that the id of its first flow gives
impl PathSelection for Option<Repathing> {
    type Connection = Moving;
    type Message = Infallible;
    type Timer = Infallible;

    const HANDLES_INIT: bool = false;

    fn connect<E: Endpoint<Self>>(&mut self, route: Route, _: &mut E) -> Moving {
        Moving::new(route.flow)
    }

    #[inline(always)]
    fn next<E: Endpoint<Self>>(
        &mut self,
        connection: &mut Moving,
        packet: Outgoing,
        endpoint: &mut E,
    ) -> Option<Path> {
        if let Some(repathing) = self
            && packet.alone
        {
            connection.move_after(repathing.idle_rounds, endpoint.now());
        }
        Some(Path {
            index: connection.moves,
            entropy: connection.entropy,
        })
    }

    fn round<E: Endpoint<Self>>(
        &mut self,
        connection: &mut Moving,
        (marked, acked): (u64, u64),
        endpoint: &mut E,
    ) {
        let Some(Repathing {
            congestion_threshold,
            rounds,
            ..
        }) = *self
        else {
            return;
        };
        let congested =
            u128::from(marked) * 1_000_000 >= u128::from(acked) * u128::from(congestion_threshold);
        connection.congested = if congested {
            connection.congested + 1
        } else {
            0
        };
        connection.move_after(rounds, endpoint.now());
    }

    fn timeout<E: Endpoint<Self>>(&mut self, connection: &mut Moving, endpoint: &mut E) {
        connection.congested = 0;
        if let Some(repathing) = self {
            let stays_until = endpoint.now().saturating_add(repathing.suspend_after_rto);
            connection.stays_until = stays_until;
        }
    }
}
