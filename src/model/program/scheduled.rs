//! routes that follow the schedule of optical circuits, as in Opera: a packet takes a
//! shortest path over the circuits that will last until it has crossed them. the first
//! switch writes down in which time slice the packet came, and the others keep to the
//! routes of that slice

use super::{Asic, Descriptor, Events, Program};
use crate::kernel::{Duration, Time};
use crate::model::directory::Directory;
use crate::model::packet::{Fields, SwitchId};
use crate::model::routes::Routes;
use std::convert::Infallible;
use std::sync::Arc;

/// the routes of every switch in every time slice, in which the circuits stay as they are.
/// made by `Network::routing_schedule`. the default has none
#[derive(Default)]
pub struct RoutingSchedule {
    /// until then the first matchings are lit where later cycles have a reconfiguration, and
    /// there are slices of their own: where each begins
    pub(in crate::model) opening: (Time, Vec<Time>),
    /// the slices start over after this
    pub(in crate::model) cycle: Duration,
    /// where each slice begins, within the cycle. what comes before the first is in the last
    pub(in crate::model) starts: Vec<Duration>,
    /// per slice, by switch number. those of the opening come first
    pub(in crate::model) routes: Vec<Vec<Routes>>,
}

impl RoutingSchedule {
    /// how many a cycle has
    pub fn slices(&self) -> usize {
        self.starts.len()
    }

    /// the one that `now` is in
    pub fn slice(&self, now: Time) -> u32 {
        let (until, opening) = &self.opening;
        if now < *until {
            return opening.partition_point(|start| *start <= now) as u32 - 1;
        }
        let within = Duration::from_ps(now.as_ps() % self.cycle.as_ps());
        let after = self.starts.partition_point(|start| *start <= within);
        (opening.len() + after.checked_sub(1).unwrap_or(self.slices() - 1)) as u32
    }

    /// the port at which `packet` leaves `switch` by the routes of `slice`. in place of a
    /// turn under `Multipath::RoundRobin` its entropy value counts
    pub fn port<Shim>(
        &self,
        slice: u32,
        switch: SwitchId,
        packet: &mut Fields<Shim>,
    ) -> Option<u32> {
        let mut turn = packet.entropy() as u16;
        self.routes[slice as usize][switch.0 as usize].after(
            (packet.src(), packet.dst()),
            packet.entropy_mut(),
            || &mut turn,
        )
    }
}

#[derive(Clone, Default)]
pub struct ScheduledRouting(pub Arc<RoutingSchedule>);

impl<H> Program<H> for ScheduledRouting {
    /// the slice in which the packet came. none at the first switch
    type Shim = Option<u32>;
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress();
    const READS_ENTROPY: bool = false;
    const DUPLICATES_PACKETS: bool = false;

    fn check(&self, _: &Directory) -> Result<(), String> {
        match self.0.slices() {
            0 => Err("has no routes, which Network::routing_schedule makes".into()),
            _ => Ok(()),
        }
    }

    fn ingress<X: Asic<H, Self>>(
        &mut self,
        _: u32,
        mut packet: Descriptor<Self::Shim>,
        asic: &mut X,
    ) {
        let ScheduledRouting(schedule) = self;
        let slice = *(packet.shim).get_or_insert_with(|| schedule.slice(asic.now()));
        match schedule.port(slice, asic.switch(), &mut packet) {
            Some(port) => asic.send(port, packet),
            None => asic.unroutable(packet),
        }
    }
}
