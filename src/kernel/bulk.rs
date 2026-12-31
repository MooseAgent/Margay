//! messages that a node sends over one edge, many at a time

use super::bounds::is_from;
use super::edges::{EdgeState, Edges};
use super::error::Rule;
use super::inbox::{Group, Item, Key, Place};
use super::mailboxes::Mailboxes;
use super::node::{At, OutEdge, Outbox};
use super::store::Slot;
use super::time::{Duration, Time};
use std::borrow::Borrow;

/// so many at once. a list gets memory for that many more
const MANY: usize = 64;

/// an edge, the memory that is left where its last message went, and how many are there
type OpenList<'a, M> = (&'a mut EdgeState, &'a mut [Item<M>], &'a mut usize);

#[inline(always)]
fn open_list<'a, M: Copy, B>(
    edges: &'a mut Edges,
    mailboxes: &'a mut Mailboxes<M, B>,
    (at, edge): (&At, OutEdge),
    most: usize,
) -> Option<OpenList<'a, M>> {
    let edge = edges.open(at, edge)?;
    let (room, count) = mailboxes.room(edge.slot, most)?;
    Some((edge, room, count))
}

impl<M: Copy, B, R> Outbox<M, B, R> {
    /// `send` for each: when it leaves, how long it takes, the message and its body. returns how
    /// many there were
    #[inline(always)]
    pub fn send_all(
        &mut self,
        edge: OutEdge,
        messages: impl Iterator<Item = (Time, Duration, M, Option<Slot>)>,
    ) -> usize {
        let item = |(now, delay, message, body)| {
            let (time, code) = (0, 0);
            let item = Item {
                code,
                time,
                body,
                message,
            };
            ((now, delay), item)
        };
        self.send_items(edge, messages.map(item))
    }

    /// the same for messages of a group, each as it is there now
    #[inline(always)]
    pub fn send_on(
        &mut self,
        edge: OutEdge,
        group: &Group<M>,
        messages: impl Iterator<Item = (Time, Duration, Place)>,
    ) -> usize {
        let item = |(now, delay, place)| ((now, delay), group.item(place));
        self.send_items(edge, messages.map(item))
    }

    /// messages of a group in this order. `when` gets the time at which one comes and its place, and
    /// says when it leaves and how long it takes then. if it says nothing that one stays, and all after it.
    /// returns how many have left
    #[inline(always)]
    pub fn send_line(
        &mut self,
        edge: OutEdge,
        group: &Group<M>,
        keys: &[Key],
        when: impl FnMut((Time, Place), &M) -> Option<(Time, Duration)>,
    ) -> usize {
        let as_it_is = |_, _: &mut M, _| Duration::ZERO;
        self.send_each::<false>(edge, group, keys, (when, as_it_is))
    }

    /// the same, but `change` gets each that leaves, and says how long it takes
    #[inline(always)]
    pub fn send_line_changed(
        &mut self,
        edge: OutEdge,
        group: &Group<M>,
        keys: &[Key],
        mut when: impl FnMut((Time, Place), &M) -> Option<Time>,
        change: impl FnMut(Time, &mut M, Option<Slot>) -> Duration,
    ) -> usize {
        let when = |came, message: &M| Some((when(came, message)?, Duration::ZERO));
        self.send_each::<true>(edge, group, keys, (when, change))
    }

    #[inline(always)]
    fn send_each<const CHANGES: bool>(
        &mut self,
        number: OutEdge,
        group: &Group<M>,
        keys: &[Key],
        (mut when, mut change): (
            impl FnMut((Time, Place), &M) -> Option<(Time, Duration)>,
            impl FnMut(Time, &mut M, Option<Slot>) -> Duration,
        ),
    ) -> usize {
        let mut sent = 0;
        while let Some(next) = keys.get(sent) {
            let line = &keys[sent..keys.len().min(sent + MANY)];
            let nowhere = &mut [*group.item(next.place())];
            let mut changed = None;
            // once a rule is broken nothing goes the short way
            let to = match self.has_violation() {
                true => None,
                false => open_list(
                    &mut self.edges,
                    &mut self.mailboxes,
                    (&self.at, number),
                    line.len(),
                ),
            };
            // all that the loop needs, where it is at hand
            let (edge, room, count) = match to {
                Some((edge, room, count)) => (Some(edge), room, count),
                None => (None, &mut nowhere[..], &mut 0),
            };
            let (least, mut last, until, code) = match &edge {
                Some(edge) => (edge.minimum, edge.last, edge.until, edge.code),
                None => (0, 0, 0, 0),
            };
            let (mut here, mut elsewhere) = (0, None);
            for (next, key) in room.iter_mut().zip(line) {
                let (came, item) = (group.time(*key), group.item(key.place()));
                let Some((leaves, mut delay)) = when((came, key.place()), &item.message) else {
                    break;
                };
                if CHANGES {
                    *next = *item;
                    delay = change(leaves, &mut next.message, next.body);
                }
                // `Outbox::allows` and `Edges::send_near`
                let time = leaves.as_ps().wrapping_add(delay.as_ps());
                let is_right =
                    is_from(came.as_ps(), leaves.as_ps()) && is_from(least, delay.as_ps());
                if !is_right || time < last || time >= until {
                    if CHANGES {
                        changed = Some(*next);
                    }
                    elsewhere = Some((came, (leaves, delay), item));
                    break;
                }
                if !CHANGES {
                    // a copy of all of it takes less than one of what stays
                    *next = *item;
                }
                (next.time, next.code) = (time as u32, code);
                last = time;
                here += 1;
            }
            if let Some(edge) = edge
                && here > 0
            {
                edge.last = last;
                *count += here;
            }
            sent += here;
            if let Some((came, times, item)) = elsewhere {
                let item = changed.as_ref().unwrap_or(item);
                match times.0 < came {
                    true => self.breaks(came.as_ps(), Rule::Past(times.0)),
                    false => self.send_first(times, number, &item.message, item.body),
                }
                sent += 1;
            } else if here < line.len() {
                break;
            }
        }
        sent
    }

    #[inline(always)]
    fn send_items(
        &mut self,
        number: OutEdge,
        mut items: impl Iterator<Item = ((Time, Duration), impl Borrow<Item<M>>)>,
    ) -> usize {
        let mut sent = 0;
        loop {
            let mut to = open_list(&mut self.edges, &mut self.mailboxes, (&self.at, number), 1);
            let (least, mut last, until, code, room) = match &mut to {
                Some((edge, room, _)) => {
                    let (least, last, until) = (edge.minimum, edge.last, edge.until);
                    (least, last, until, edge.code, &mut **room)
                }
                None => (0, 0, 0, 0, &mut [][..]),
            };
            let all = room.len();
            let mut room = room.iter_mut();
            let elsewhere = loop {
                let Some((times, item)) = items.next() else {
                    break None;
                };
                let (now, delay) = (times.0.as_ps(), times.1.as_ps());
                let time = now.wrapping_add(delay);
                if is_from(self.from, now)
                    && is_from(least, delay)
                    && time >= last
                    && time < until
                    && let Some(next) = room.next()
                {
                    *next = *item.borrow();
                    (next.time, next.code) = (time as u32, code);
                    last = time;
                } else {
                    break Some((times, item));
                }
            };
            let here = all - room.len();
            if let Some((edge, _, count)) = to
                && here > 0
            {
                edge.last = last;
                *count += here;
            }
            sent += here;
            let Some((times, item)) = elsewhere else {
                return sent;
            };
            let Item {
                body, ref message, ..
            } = *item.borrow();
            self.send_first(times, number, message, body);
            sent += 1;
        }
    }
}
