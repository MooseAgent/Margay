//! what a host keeps for each connection with another

use crate::model::HostId;
use std::collections::BTreeMap;

/// a connection as each end knows it: the host at the other, and the traffic class
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Peer(u64);

impl Peer {
    #[inline(always)]
    pub fn new(host: HostId, class: u8) -> Peer {
        Peer(u64::from(host.0) << 8 | u64::from(class))
    }

    #[inline(always)]
    pub fn host(self) -> HostId {
        HostId((self.0 >> 8) as u32)
    }

    #[inline(always)]
    pub fn class(self) -> u8 {
        self.0 as u8
    }
}

#[derive(Clone)]
pub(super) struct Peers<P> {
    places: BTreeMap<Peer, u32>,
    all: Vec<Box<P>>,
    /// asked for last. packets of one peer often come one after the other
    last: (Peer, u32),
}

impl<P> Default for Peers<P> {
    fn default() -> Peers<P> {
        Peers {
            places: BTreeMap::new(),
            all: Vec::new(),
            // which is none
            last: (Peer(u64::MAX), 0),
        }
    }
}

impl<P> Peers<P> {
    #[inline(always)]
    fn place(&self, peer: Peer) -> Option<u32> {
        match self.last {
            (last, place) if last == peer => Some(place),
            _ => self.places.get(&peer).copied(),
        }
    }

    pub fn get(&self, peer: Peer) -> Option<&P> {
        Some(&self.all[self.place(peer)? as usize])
    }

    #[inline(always)]
    pub fn get_mut(&mut self, peer: Peer) -> Option<&mut P> {
        let place = self.place(peer)?;
        self.last = (peer, place);
        Some(&mut self.all[place as usize])
    }

    #[inline(always)]
    pub fn get_or_make(&mut self, peer: Peer, make: impl FnOnce() -> P) -> &mut P {
        let place = self.place(peer).unwrap_or_else(|| {
            let place = self.all.len() as u32;
            self.places.insert(peer, place);
            self.all.push(Box::new(make()));
            place
        });
        self.last = (peer, place);
        &mut self.all[place as usize]
    }
}
