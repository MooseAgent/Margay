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
        let until = inbox.until();
        inbox.sort();
        let hardware = &self.data_plane.hardware;
        let departures = &mut self.parts[inbox.part() as usize].departures;
        departures.begin((inbox.since(), until), |port| {
            hardware.ports[port as usize].due()
        });
        while self.run_to_input(inbox, out) {
            self.take_input(inbox, out);
        }
        let credits = self.data_plane.hardware.tell(until, out);
        let hardware = &self.data_plane.hardware;
        let departures = &mut self.parts[inbox.part() as usize].departures;
        let next = departures.end(|port| hardware.ports[port as usize].due());
        next.min(credits).min(self.timers.next())
    }

    /// all before the next input, and whether there is one. inputs are rare, and the loop is faster
    /// without what they do
    #[inline(never)]
    fn run_to_input<I, R, A>(
        &mut self,
        inbox: &mut InboxOf<H, S, I>,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> bool {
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
            if now == input {
                return true;
            }
            if now == message {
                let Some(delivery) = inbox.message() else {
                    continue;
                };
                let port = delivery.from.0;
                if let Frame::Control(Control::LinkSpeed { per_8_bytes }) = delivery.message
                    && let Some(at) = data_plane.hardware.ports.get_mut(port as usize)
                {
                    at.set_inbound_speed(per_8_bytes);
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
                    // a copy for it, so that no other packet has to be in memory
                    let packet = *packet;
                    let loss = move || Loss::of(&packet, LossReason::LinkCut, Some(port));
                    out.record(now, 0, move || Record::Loss(loss()));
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
        false
    }

    /// in a switch of two parts one sends at a port, and the other hears what comes in there
    #[inline(never)]
    fn take_input<I, R, A>(
        &mut self,
        inbox: &mut InboxOf<H, S, I>,
        out: &mut OutboxOf<H, S, R, A>,
    ) {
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
        let Some((now, input)) = inbox.input() else {
            return;
        };
        let run = &mut InOrder {
            effects: Effects::new(now, timers, out),
            departures,
        };
        let sends = |port| others.as_ref().is_none_or(|others| !others.contains(port));
        match input {
            Input::Program(input) => data_plane.input(now, input, run),
            Input::Reroute(routes) => data_plane.hardware.routes = routes,
            Input::LinkCut { port, until } => {
                if others.is_none() || !sends(port) {
                    let at = &data_plane.hardware.ports[port as usize];
                    cuts.begin(now, at, port, until);
                }
                if sends(port) {
                    data_plane.hardware.begin_cut(now, port, until);
                }
            }
            Input::TxLoss { port, until, loss } => {
                data_plane.hardware.begin_link_loss(port, until, loss);
            }
            Input::SwitchLoss { port, until, loss } => {
                data_plane.hardware.ports[port as usize].begin_switch_loss(until, loss);
            }
            Input::LinkDown { port, outage } => data_plane.link_down(now, port, outage, run),
            Input::LinkSpeed { port, speed } if sends(port) => {
                data_plane.hardware.ports[port as usize].set_speed(now, speed, run);
            }
            _ => {}
        }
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
