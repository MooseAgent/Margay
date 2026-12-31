//! all events of a switch in the order of their time. for ports that have an effect on each other,
//! and for programs that ask when packets leave

use super::asic::Execution;
use super::due_ports::DuePorts;
use super::hardware::Hardware;
use super::{EffectsOf, InboxOf, OutboxOf, Part, Switch, Timer};
use crate::kernel::{Duration, Effects, OutEdge, Slot, Store, Time};
use crate::model::packet::Frame;
use crate::model::port::Outage;
use crate::model::program::{HeadersOf, Program};
use crate::model::{Input, Loss, Record, Wire};

struct InOrder<'a, H, S: Program<H>, R, A> {
    effects: EffectsOf<'a, H, S, R, A>,
    departures: &'a mut DuePorts,
}

impl<H, S: Program<H>> Switch<H, S> {
    /// some of the messages may have been taken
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
            if now > until {
                break;
            }
            let ports = &data_plane.hardware.ports;
            if now == input {
                let run = &mut InOrder {
                    effects: Effects::new(now, timers, out),
                    departures,
                };
                match inbox.input() {
                    Some((_, Input::Program(input))) => data_plane.input(now, input, run),
                    Some((_, Input::Reroute(routes))) => data_plane.hardware.routes = routes,
                    Some((_, Input::LinkDown { port, outage })) => {
                        let Some(at) = ports.get(port as usize) else {
                            continue;
                        };
                        let sends = others.as_ref().is_none_or(|others| !others.contains(port));
                        // in a switch of two parts the other hears what comes in there
                        let hears = others.is_none() || !sends;
                        if let (Outage::CableCut { until }, true) = (outage, hears) {
                            cuts.begin(now, at, port, until);
                        }
                        if sends {
                            data_plane.link_down(now, port, outage, run);
                        }
                    }
                    _ => {}
                }
            } else if now == message {
                let Some(delivery) = inbox.message() else {
                    continue;
                };
                let port = delivery.from.0;
                if cuts.may_hit(now)
                    && let (Frame::Packet(packet), Some(headers)) =
                        (&delivery.message, delivery.body)
                    && let Some(at) = ports.get(port as usize)
                    && cuts.hit(now, at, port, packet.bytes())
                {
                    out.bodies.take(headers);
                    out.record(now, 0, || Record::Loss(Loss::corrupted(packet)));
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
        let run = &mut InOrder {
            effects: Effects::new(until, timers, out),
            departures,
        };
        let credits = data_plane.hardware.finish_credits(until, run);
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

    #[inline(always)]
    fn catch_up(&mut self, hardware: &mut Hardware<H, S>, port: u32) {
        hardware.catch_up(self.effects.now(), port, self);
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
