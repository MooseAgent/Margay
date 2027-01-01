//! all events of a switch in the order of their time. for ports that have an effect on each other,
//! and for programs that ask when packets leave

use super::asic::Execution;
use super::due_ports::DuePorts;
use super::{EffectsOf, InboxOf, OutboxOf, Part, Switch, Timer};
use crate::kernel::{Duration, Effects, OutEdge, Slot, Store, Time};
use crate::model::loss::{Loss, LossReason};
use crate::model::packet::{Control, Frame};
use crate::model::program::{HeadersOf, Program};
use crate::model::{Input, Record, Wire};

struct InOrder<'a, H, S: Program<H>, R, A> {
    effects: EffectsOf<'a, H, S, R, A>,
    departures: &'a mut DuePorts,
}

impl<H, S: Program<H>> Switch<H, S> {
    /// some of the messages may have been taken
    #[inline(never)]
    pub(super) fn run_in_order<I, R, A>(
        &mut self,
        inbox: &mut InboxOf<H, S, I>,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> Time {
        let Switch {
            data_plane,
            timers,
            parts,
        } = self;
        let Part {
            departures,
            others,
            cuts,
        } = &mut parts[inbox.part() as usize];
        let until = inbox.until();
        inbox.sort();
        let hardware = &data_plane.hardware;
        departures.begin(until, |port| hardware.ports[port as usize].due());
        while !out.has_violation() {
            let (input, message) = (inbox.next_input(), inbox.next_message());
            let (departure, timer) = (departures.next(), timers.next());
            let now = input.min(message).min(departure).min(timer);
            // what credits do at a time comes last
            let cc_update = data_plane.hardware.cc_update();
            if cc_update < now && cc_update <= until {
                let run = &mut InOrder::<H, S, R, A> {
                    effects: Effects::new(cc_update, timers, out),
                    departures,
                };
                data_plane.hardware.synchronize(cc_update, run);
                continue;
            }
            if now > until {
                break;
            }
            let ports = &data_plane.hardware.ports;
            // in a switch of two parts one sends at a port, and the other hears what comes in there
            let is_whole = others.is_none();
            let sends = |port| others.as_ref().is_none_or(|others| !others.contains(port));
            if now == input {
                let run = &mut InOrder {
                    effects: Effects::new(now, timers, out),
                    departures,
                };
                match inbox.input() {
                    Some((_, Input::Program(input))) => data_plane.input(now, input, run),
                    Some((_, Input::Reroute(routes))) => data_plane.hardware.routes = routes,
                    Some((_, Input::CableCut { port, until })) => {
                        if is_whole || !sends(port) {
                            cuts.begin(now, &ports[port as usize], port, until);
                        }
                        if sends(port) {
                            data_plane.hardware.begin_cut(now, port, until);
                        }
                    }
                    Some((_, Input::LinkLoss { port, until, loss })) => {
                        let at = data_plane.hardware.impaired(port);
                        at.begin_link_loss(until, loss);
                    }
                    Some((_, Input::SwitchLoss { port, until, loss })) => {
                        let at = data_plane.hardware.impaired(port);
                        at.begin_switch_loss(until, loss);
                    }
                    Some((_, Input::LinkDown { port, outage })) => {
                        data_plane.link_down(now, port, outage, run);
                    }
                    Some((_, Input::LinkSpeed { port, speed })) if sends(port) => {
                        data_plane.hardware.ports[port as usize].set_speed(now, speed, run);
                    }
                    _ => {}
                }
            } else if now == message {
                let Some(delivery) = inbox.message() else {
                    continue;
                };
                let port = delivery.from.0;
                if let Frame::Control(Control::LinkSpeed { eight_bytes }) = delivery.message
                    && let Some(at) = data_plane.hardware.ports.get_mut(port as usize)
                {
                    at.set_inbound_speed(eight_bytes);
                    cuts.at_speed(now, at, port);
                    continue;
                }
                if cuts.may_hit(now)
                    && let (Frame::Packet(packet), Some(headers)) =
                        (&delivery.message, delivery.body)
                    && let Some(at) = data_plane.hardware.ports.get(port as usize)
                    && cuts.hit(now, at, port, packet.bytes())
                {
                    out.bodies.take(headers);
                    let loss = || Loss::of(packet, LossReason::CableCut, Some(port));
                    out.record(now, 0, || Record::Loss(loss()));
                    continue;
                }
                if let Some(others) = others
                    && (data_plane.hardware).leaves_at(others, &delivery.message, port)
                {
                    out.pass_on(&delivery);
                    continue;
                }
                let run = &mut InOrder {
                    effects: Effects::new(now, timers, out),
                    departures,
                };
                data_plane.receive(&delivery, run);
            } else if now == departure {
                let port = departures.pop();
                let run = &mut InOrder {
                    effects: Effects::new(now, timers, out),
                    departures,
                };
                data_plane.tx_done(now, port, run);
            } else {
                out.count_event(now);
                let timer = timers.pop();
                let run = &mut InOrder {
                    effects: Effects::new(now, timers, out),
                    departures,
                };
                if let Some(timer) = timer {
                    data_plane.timer(now, timer, run);
                }
            }
        }
        let credits = data_plane.hardware.tell(until, out);
        let hardware = &data_plane.hardware;
        let next = departures.end(|port| hardware.ports[port as usize].due());
        next.min(credits).min(timers.next())
    }
}

impl<H, S: Program<H>, R, A> Execution<H, S> for InOrder<'_, H, S, R, A> {
    #[inline(always)]
    fn headers(&mut self) -> &mut Store<HeadersOf<H, S>> {
        self.effects.bodies()
    }

    #[inline(always)]
    fn lost_at(&mut self, (now, lane): (Time, u32), loss: impl Fn() -> Loss) {
        (self.effects.outbox()).record(now, lane, || Record::Loss(loss()));
    }

    fn timer(&mut self, delay: Duration, timer: Timer<S::Timer>) {
        self.effects.timer(delay, timer);
    }

    fn record(&mut self, record: impl Fn() -> S::Record) {
        self.effects.record(|| Record::Program(record()));
    }
}

impl<H, S: Program<H>, R, A> Wire for InOrder<'_, H, S, R, A> {
    type Shim = S::Shim;

    #[inline(always)]
    fn send(
        &mut self,
        times: (Time, Duration),
        edge: OutEdge,
        frame: &Frame<S::Shim>,
        headers: Option<Slot>,
    ) {
        self.effects.outbox().send(times, edge, frame, headers);
    }

    #[inline(always)]
    fn due(&mut self, at: Time, port: u32) {
        self.departures.push(at, port);
    }

    fn lost(&mut self, now: Time, loss: impl Fn() -> Loss) {
        self.lost_at((now, 0), loss);
    }

    #[inline(always)]
    fn free(&mut self, headers: Slot) {
        self.headers().take(headers);
    }
}
