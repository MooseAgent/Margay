//! a visit in which ports have an effect on each other, as their buffer comes near a threshold.
//! they are few: those at which a PFC frame may have to be sent, and those with a queue that may
//! reach its limit. the others come first, each by itself, and note what they change in the buffer.
//! then these follow, in order of time

use super::in_order::InOrder;
use super::{InboxOf, OutboxOf, Switch};
use crate::kernel::{Effects, Time};
use crate::model::buffer::SENT;
use crate::model::packet::{Descriptor, Frame};
use crate::model::program::Program;

impl<H, S: Program<H>> Switch<H, S> {
    /// after `Hardware::coupling`. the program has nothing to do but at egress
    #[inline(never)]
    pub(super) fn run_coupled<I, R, A>(
        &mut self,
        inbox: &mut InboxOf<H, S, I>,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> Time {
        let Switch {
            data_plane,
            timers,
            parts,
        } = self;
        let part = &mut parts[inbox.part() as usize];
        let hardware = &mut data_plane.hardware;
        hardware.group(inbox);
        let Some(shared) = &mut hardware.buffer else {
            unreachable!("ports are coupled by their buffer");
        };
        let mut arrivals = std::mem::take(&mut shared.arrivals);
        for port in shared.coupled.iter() {
            part.departures.take(port);
            let mut group = inbox.group(port);
            let keys = group.in_order();
            arrivals.extend(keys.keys().iter().map(|key| (*key, port)));
        }
        // those of one port are
        arrivals.sort();
        part.run_all::<true, H, S, I, R, A>(hardware, inbox, out);
        let departures = &mut part.departures;
        if let Some(shared) = &mut hardware.buffer {
            shared.sort_changes();
            for port in shared.coupled.iter() {
                departures.put_back(port);
            }
        }

        departures.begin((inbox.since(), inbox.until()), |port| {
            hardware.ports[port as usize].due()
        });
        let mut left = arrivals.iter();
        let mut arrival = left.next();
        while !out.has_violation() {
            // what comes is before what leaves at that time
            let (due, port) = departures.first();
            let departure = (due, SENT | u64::from(port));
            let next = arrival.map_or(departure, |(key, _)| {
                departure.min((inbox.time_of(*key), key.rank().into()))
            });
            let hardware = &mut data_plane.hardware;
            let shared = hardware.buffer.as_mut();
            if let Some((now, from, paused)) = shared.and_then(|shared| shared.apply(next)) {
                let run = &mut InOrder {
                    effects: Effects::new(now, timers, out),
                    departures,
                };
                hardware.pause_by_pfc(now, from, paused, run);
                continue;
            }
            let now = next.0;
            if now > inbox.until() {
                break;
            }
            let run = &mut InOrder {
                effects: Effects::new(now, timers, out),
                departures,
            };
            if next == departure {
                run.departures.pop();
                data_plane.tx_done(now, port, run);
            } else if let Some((key, port)) = arrival {
                arrival = left.next();
                let delivery = inbox.delivery(*key);
                match (&delivery.message, delivery.body) {
                    (Frame::Packet(fields), Some(headers)) => {
                        let packet = Descriptor {
                            fields: *fields,
                            headers,
                            from: (delivery.from.0, fields.class()),
                        };
                        hardware.enqueue(now, (*port, u64::MAX), packet, run);
                    }
                    _ => data_plane.receive_control(&delivery, run),
                }
            }
        }
        arrivals.clear();
        let hardware = &mut data_plane.hardware;
        if let Some(shared) = &mut hardware.buffer {
            shared.arrivals = arrivals;
            shared.end_changes();
        }
        let next = departures.end(|port| hardware.ports[port as usize].due());
        next.min(timers.next())
    }
}
