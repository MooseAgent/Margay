//! forwards a packet toward the switch its destination attaches to.
//! simplified: switch latency is part of the delay of the links into it, so a packet
//! is enqueued the instant it arrives here

mod asic;
mod data_plane;
mod due_ports;
mod hardware;
mod in_order;
mod independent;
mod windows;

use super::cuts::Cuts;
use super::packet::{Fields, Frame};
use super::port::Port;
use super::port_set::PortSet;
use super::program::{HeadersOf, Program};
use super::{Input, Loss, NO_PORT, Record};
use crate::kernel::{Effects, Inbox, Outbox, Time, Timers};
use data_plane::DataPlane;
use due_ports::DuePorts;
use hardware::Hardware;
pub(super) use hardware::Specification;

/// a switch and the program it runs. what happens at one time comes in the order: inputs, what
/// comes in by link, ports that may send by number, timers as they were set, and credits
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
    /// of the cables whose packets it hears: those of the other's ports, if there is another part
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
    let (dst, src) = (packet.dst(), packet.src());
    match packet.ttl() {
        1 => Loss::TtlExceeded { dst, src },
        _ => Loss::Unroutable { dst },
    }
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

    pub fn ports(&self) -> &[Port<S::Shim>] {
        &self.data_plane.hardware.ports
    }

    pub fn program(&self) -> &S {
        &self.data_plane.program
    }

    /// credits that `port` has used at the far end of its link, for packets of `class`. none
    /// if that class has no credits
    pub fn credits_used(&self, port: u32, class: u8) -> Option<u32> {
        let credits = self.data_plane.hardware.credits.as_ref()?;
        credits.used(port, class)
    }

    /// whether its shared buffer, if it has one, counts what its ports have queued
    pub(super) fn counts_right(&self) -> bool {
        let Hardware { buffer, ports, .. } = &self.data_plane.hardware;
        buffer.as_ref().is_none_or(|shared| shared.counts(ports))
    }

    /// most bytes its shared buffer has held, if `Buffer::watermark` asks for that
    pub fn buffer_watermark(&self) -> Option<u64> {
        self.data_plane.hardware.buffer.as_ref()?.watermark()
    }

    #[inline(always)]
    pub(super) fn visit<I, R, A>(
        &mut self,
        inbox: &mut InboxOf<H, S, I>,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> Time {
        let hardware = &mut self.data_plane.hardware;
        let cuts = &self.parts[inbox.part() as usize].cuts;
        if !S::EVENTS.leaves_ports_apart()
            || !inbox.can_group()
            || cuts.may_hit(inbox.since())
            || !hardware.leaves_ports_apart(inbox)
        {
            return self.run_in_order(inbox, out);
        }
        let has_work = S::EVENTS.has_ingress()
            || (is_possible::<S::Timer>() || S::EVENTS.has_link_changed())
                && self.timers.next() <= inbox.until()
            || (is_possible::<S::Message>() || hardware.hears_of_circuits())
                && hardware.has_news(inbox);
        let latency = hardware.credit_latency();
        let shares = hardware.buffer.is_some();
        if !has_work {
            hardware.group(inbox);
            return match latency {
                Some(latency) => self.run_windows(latency, inbox, out),
                None if shares => self.run_ports::<true, I, R, A>(inbox, out),
                None => self.run_ports::<false, I, R, A>(inbox, out),
            };
        }
        let are_few = inbox.count() < independent::MANY * hardware.ports.len();
        match (latency, shares) {
            (Some(_), _) => self.run_in_order(inbox, out),
            (None, true) => self.run_program::<true, false, I, R, A>(inbox, out),
            (None, false) if are_few => self.run_program::<false, true, I, R, A>(inbox, out),
            (None, false) => self.run_program::<false, false, I, R, A>(inbox, out),
        }
    }
}
