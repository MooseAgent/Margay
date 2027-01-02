//! forwards a packet toward the switch its destination attaches to.
//! simplified: switch latency is part of the delay of the links into it, so a packet
//! is enqueued the instant it arrives here

mod asic;
mod coupled;
mod credited;
mod data_plane;
mod due_ports;
mod hardware;
mod in_order;
mod independent;

use super::buffer::Coupling;
use super::cuts::Cuts;
use super::loss::{Loss, LossReason};
use super::packet::{Fields, Frame};
use super::port::Port;
use super::port_set::PortSet;
use super::program::{HeadersOf, Program};
use super::routes::Routes;
use super::{Input, NO_PORT, Record};
use crate::kernel::{Effects, Inbox, Outbox, Time, Timers};
use data_plane::DataPlane;
use due_ports::DuePorts;
use hardware::Hardware;
pub(super) use hardware::Specification;

/// a switch and the program it runs. what happens at one time comes in the order: inputs, what
/// comes in by link, ports that may send by number, and timers as they were set. a port can use
/// credits that are back at some time once all has come in at that time
#[derive(Clone)]
pub struct Switch<H, S: Program<H> = ()> {
    data_plane: DataPlane<H, S>,
    timers: TimersOf<H, S>,
    /// one for each part (`uplinks`)
    parts: [Part; 2],
}

/// what a part of a switch keeps
#[derive(Clone)]
struct Part {
    departures: DuePorts,
    /// the ports that are not of this part. none: all are
    others: Option<PortSet>,
    /// of the links whose packets it hears: those of the other's ports, if there is another part
    cuts: Cuts,
}

#[derive(Clone)]
enum Timer<T> {
    Program(T),
    /// the link of this port is up again, unless another outage has come since
    LinkUp(u32),
}

// of a node in a network whose hosts have the inputs `I` and the records `R` and `A`
type FrameOf<H, S> = Frame<<S as Program<H>>::Shim>;
type InboxOf<'a, H, S, I> = Inbox<'a, FrameOf<H, S>, Input<I, <S as Program<H>>::Input>>;
type OutboxOf<H, S, R, A> =
    Outbox<FrameOf<H, S>, HeadersOf<H, S>, Record<R, A, <S as Program<H>>::Record>>;
type TimersOf<H, S> = Timers<Timer<<S as Program<H>>::Timer>>;
type EffectsOf<'a, H, S, R, A> = Effects<
    'a,
    FrameOf<H, S>,
    HeadersOf<H, S>,
    Timer<<S as Program<H>>::Timer>,
    Record<R, A, <S as Program<H>>::Record>,
>;

/// there can be a value of this type
const fn is_possible<T>() -> bool {
    size_of::<Option<T>>() > 0
}

/// why a packet goes no further, which has its TTL as it came
#[cold]
fn undeliverable<G>(packet: &Fields<G>) -> Loss {
    let reason = match packet.ttl() {
        1 => LossReason::TtlExceeded,
        _ => LossReason::Unroutable,
    };
    Loss::of(packet, reason, None)
}

impl<H, S: Program<H>> Switch<H, S> {
    /// ports share nothing that the program changes
    pub(super) const IS_DIVISIBLE: bool = S::EVENTS.leaves_ports_apart()
        && !S::EVENTS.has_ingress()
        && !S::EVENTS.has_link_changed()
        && !is_possible::<S::Message>()
        && !is_possible::<S::Timer>()
        && !is_possible::<S::Input>();

    pub(super) fn new(program: S, specification: Specification<S::Shim>) -> Switch<H, S> {
        let up = specification.up.clone();
        let down = up.as_ref().map(PortSet::others);
        let part = |others| Part {
            departures: DuePorts::new(specification.ports.len()),
            others,
            cuts: Cuts::default(),
        };
        Switch {
            parts: [part(down), part(up)],
            timers: Timers::default(),
            data_plane: DataPlane {
                hardware: Hardware::new(&program, specification),
                program,
            },
        }
    }

    /// the part that has a port
    pub(super) fn part(&self, port: u32) -> u32 {
        let others = self.parts[0].others.as_ref();
        u32::from(others.is_some_and(|others| others.contains(port)))
    }

    /// the routes are its own. and it is no switch of two parts, where a packet that has come in
    /// from an uplink cannot leave by another
    pub(super) fn can_reroute(&self, routes: &Routes) -> bool {
        routes.can_replace(&self.data_plane.hardware.routes) && self.parts[0].others.is_none()
    }

    pub fn ports(&self) -> &[Port<S::Shim>] {
        &self.data_plane.hardware.ports
    }

    pub fn program(&self) -> &S {
        &self.data_plane.program
    }

    /// whether its shared buffer, if it has one, counts what its ports have queued
    pub(super) fn counts_right(&self) -> bool {
        let Hardware { buffer, ports, .. } = &self.data_plane.hardware;
        buffer.as_ref().is_none_or(|shared| shared.counts(ports))
    }

    /// whether it knows when each of its ports is due
    pub(super) fn knows_when_due(&self) -> bool {
        (0..).zip(self.ports()).all(|(number, port)| {
            let part = &self.parts[self.part(number) as usize];
            part.departures.due(number) == port.due()
        })
    }

    /// most bytes its shared buffer has held, if `Buffer::watermark` asks for that
    pub fn buffer_watermark(&self) -> Option<u64> {
        self.data_plane.hardware.buffer.as_ref()?.watermark()
    }

    #[inline(never)]
    pub(super) fn visit<I, R, A>(
        &mut self,
        inbox: &mut InboxOf<H, S, I>,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> Time {
        let hardware = &mut self.data_plane.hardware;
        hardware.begin(inbox.since());
        let cuts = &self.parts[inbox.part() as usize].cuts;
        if !S::EVENTS.leaves_ports_apart() || !inbox.can_group() || cuts.may_hit(inbox.since()) {
            return self.run_in_order(inbox, out);
        }
        let has_credits = hardware.credits.is_some();
        let coupling = match hardware.leaves_ports_apart(inbox) {
            true => Coupling::None,
            false if has_credits => Coupling::All,
            false => hardware.coupling(inbox),
        };
        let has_work = S::EVENTS.has_ingress()
            || (is_possible::<S::Timer>() || S::EVENTS.has_link_changed())
                && self.timers.next() <= inbox.until()
            || (is_possible::<S::Message>() || hardware.hears_of_circuits())
                && hardware.has_news(inbox);
        let shares = hardware.buffer.is_some();
        match coupling {
            Coupling::None => {}
            Coupling::Some if !has_work => return self.run_coupled(inbox, out),
            _ => return self.run_in_order(inbox, out),
        }
        if !has_work {
            hardware.group(inbox);
            return match shares {
                _ if has_credits => self.run_credited(inbox, out),
                true => self.run_ports::<true, I, R, A>(inbox, out),
                false => self.run_ports::<false, I, R, A>(inbox, out),
            };
        }
        let are_few = inbox.count() < independent::MANY * hardware.ports.len();
        match shares {
            _ if has_credits => self.run_in_order(inbox, out),
            true => self.run_program::<true, false, I, R, A>(inbox, out),
            false if are_few => self.run_program::<false, true, I, R, A>(inbox, out),
            false => self.run_program::<false, false, I, R, A>(inbox, out),
        }
    }
}
