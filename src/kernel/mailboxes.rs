//! the messages to come. `Sequential` has them in one queue. `Parallel` has them by part and
//! pass: a visit takes all that a part has for its pass, and sorts keys for them

use super::bounds::{self, Bounds, END, NEAR, Now};
use super::calendar::Calendar;
use super::edges::Edges;
use super::inbox::Item;
use super::store::Store;
use super::ties::rank;
use super::wheel::Wheel;
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::ops::Range;

/// the time of what is not to come: `Time::MAX`
pub(super) const NEVER: u64 = END;

/// the pass of a part that has nothing to do unless something comes
const NONE: u64 = u64::MAX;

/// passes whose messages are with their part, the one in progress first: from the least to the
/// most, a power of 2. what is for later ones waits in a wheel. the end of a long link has
/// thousands under way
const LEAST: u64 = 8;
const MOST: u64 = NEAR;

/// bits of size of the least memory for messages
const SMALL: u32 = 2;

/// what is to come to one part of a node
#[derive(Clone)]
struct Mailbox {
    /// `Visit::lag`
    lag: u64,
    /// when it has something to do though no message comes: an input, or what it has set
    next: u64,
    /// the pass that the calendar has the part for on that account
    scheduled: u64,
    /// it has so many lists in `Mailboxes::lists`, from this place on: one for each pass kept, by its
    /// number modulo how many they are
    passes: u32,
    first: u32,
    /// as many bits of size as its last messages took
    size: u32,
    /// the first of those in `Mailboxes::received` that are for it. `NOTHING`: none
    received: u32,
}

const NOTHING: u32 = u32::MAX;

impl Mailbox {
    /// the place of the list for a pass
    #[inline(always)]
    fn list(&self, pass: u64) -> usize {
        self.first as usize + (pass as usize & (self.passes as usize - 1))
    }

    fn lists(&self) -> Range<usize> {
        self.first as usize..self.first as usize + self.passes as usize
    }
}

/// messages in the order sent
#[derive(Clone)]
pub(super) struct List<M> {
    /// these, and after them memory for more, with old ones in it: a message is written where it
    /// stays, and takes no copy to grow a `Vec` first
    memory: Vec<Item<M>>,
    count: usize,
}

impl<M> Default for List<M> {
    fn default() -> List<M> {
        List {
            memory: Vec::new(),
            count: 0,
        }
    }
}

impl<M> List<M> {
    #[inline(always)]
    pub(super) fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline(always)]
    pub(super) fn items(&self) -> &[Item<M>] {
        &self.memory[..self.count]
    }

    #[inline(always)]
    pub(super) fn items_mut(&mut self) -> &mut [Item<M>] {
        &mut self.memory[..self.count]
    }
}

/// memory for messages, or for their bodies, by bits of size. what a visit has just read is in
/// the cache, and is where the next ones are written
struct Pool<T> {
    sizes: [Vec<Vec<T>>; 32],
    /// keeps no more than this of a size. threads hand each other memory with messages in it,
    /// and one may get more than it gives
    most: usize,
}

impl<T> Pool<T> {
    fn new(most: usize) -> Pool<T> {
        Pool {
            sizes: std::array::from_fn(|_| Vec::new()),
            most,
        }
    }

    #[inline(always)]
    fn take(&mut self, size: u32) -> Option<Vec<T>> {
        self.sizes[size as usize].pop()
    }

    #[inline(always)]
    fn give(&mut self, memory: Vec<T>) {
        let size = memory.capacity().checked_ilog2();
        // none for a type without a size, whose capacity has no end
        if let Some(pool) = size.and_then(|size| self.sizes.get_mut(size as usize))
            && pool.len() < self.most
        {
            pool.push(memory);
        }
    }
}

impl<M: Copy> Pool<Item<M>> {
    /// gives a list memory for 2 to the power of `size` messages. `item`: any, to fill what is
    /// new
    #[inline(never)]
    fn grow(&mut self, list: &mut List<M>, size: u32, item: &Item<M>) {
        let memory = self.take(size);
        let mut memory = memory.unwrap_or_else(|| vec![*item; 1 << size]);
        if !list.is_empty() {
            memory[..list.count].copy_from_slice(list.items());
            self.give(std::mem::take(&mut list.memory));
        }
        list.memory = memory;
    }

    /// the same for so many more than a list has
    #[inline(never)]
    fn grow_for(&mut self, list: &mut List<M>, more: usize) {
        let item = list.memory[0];
        self.grow(list, bits(list.count + more), &item);
    }

    fn append(&mut self, list: &mut List<M>, items: &[Item<M>]) {
        let (Some(item), count) = (items.first(), list.count + items.len()) else {
            return;
        };
        if count > list.memory.len() {
            self.grow(list, bits(count), item);
        }
        list.memory[list.count..count].copy_from_slice(items);
        list.count = count;
    }
}

/// a copy of a run has memory of its own
impl<T> Clone for Pool<T> {
    fn clone(&self) -> Pool<T> {
        Pool::new(self.most)
    }
}

/// for so many messages
#[inline(always)]
fn bits(items: usize) -> u32 {
    (items as u32).next_power_of_two().ilog2().max(SMALL)
}

/// a message to a part, by place, with all of its time
type Pending<M> = (u32, u64, Item<M>);

/// what a part gets
pub(super) struct Visit<M> {
    /// the first time that it is for, and the last
    pub(super) times: (u64, u64),
    /// no message comes before
    pub(super) base: u64,
    /// all messages of these times
    pub(super) list: List<M>,
}

/// where a message goes: a pass and its slot, which is a place in `Mailboxes::lists`, with the time from
/// which on others go elsewhere
pub(super) struct PassSlot {
    pub(super) pass: u64,
    pub(super) slot: u32,
    pub(super) until: u64,
}

/// messages, and the bodies of those that have one
type Packed<M, B> = (List<M>, Bodies<B>);

/// the bodies of messages for another domain, in the order of these
#[derive(Clone)]
struct Bodies<B> {
    /// how many messages of the list have been looked at
    messages: usize,
    /// so many are there, and after them memory for more, without any
    count: usize,
    memory: Vec<Option<B>>,
}

impl<B> Default for Bodies<B> {
    fn default() -> Bodies<B> {
        Bodies {
            messages: 0,
            count: 0,
            memory: Vec::new(),
        }
    }
}

impl<B> Bodies<B> {
    fn packed(&mut self) -> &mut [Option<B>] {
        &mut self.memory[..self.count]
    }
}

/// what a thread has for the parts of another in a phase, by their places there
pub(super) struct Mail<M, B> {
    lists: Vec<(u32, Packed<M, B>)>,
    /// from lists with fewer than `MANY`, and their bodies. a list as it is would be one more
    /// piece of memory that the thread there has to wait for
    single: Vec<(u32, Item<M>)>,
    bodies: Vec<Option<B>>,
}

const MANY: usize = 8;

impl<M, B> Mail<M, B> {
    pub(super) fn is_empty(&self) -> bool {
        self.lists.is_empty() && self.single.is_empty()
    }
}

impl<M, B> Default for Mail<M, B> {
    fn default() -> Mail<M, B> {
        Mail {
            lists: Vec::new(),
            single: Vec::new(),
            bodies: Vec::new(),
        }
    }
}

/// what the parts on one thread have to come, by place, and after them what it has sent to
/// those of other threads: that stays here until the pass it is for
#[derive(Clone)]
pub(super) struct Mailboxes<M, B> {
    mailboxes: Vec<Mailbox>,
    /// one that is empty has no memory
    lists: Vec<List<M>>,
    /// for each of `lists` from this one on, which are for other domains
    packed: Vec<Bodies<B>>,
    first_remote: u32,
    /// how many are of this thread
    pub(super) local: u32,
    /// from other threads, for the pass in progress: messages for one part, and the next that
    /// are for it
    received: Vec<(Packed<M, B>, u32)>,
    pub(super) calendar: Calendar,
    /// the pass in progress
    now: Now,
    /// the run has done all that was due before this time
    done_before: u64,
    pool: Pool<Item<M>>,
    body_pool: Pool<Option<B>>,
    /// each for the first pass in which its own is among those kept
    far: Wheel<Pending<M>>,
    /// what a run left in passes that the next cannot go back to
    leftover: Vec<Pending<M>>,
}

impl<M, B> Mailboxes<M, B> {
    /// for `Sequential`
    pub(super) fn none() -> Mailboxes<M, B> {
        Mailboxes::new(0, Calendar::new((1, 0), 1, Vec::new()), &[])
    }

    /// `local`: how many parts are of this thread. `ahead`: by place, how many passes after the
    /// one in progress most messages are for
    pub(super) fn new(local: u32, calendar: Calendar, ahead: &[u64]) -> Mailboxes<M, B> {
        let mut lists = 0;
        let mailbox = |(visit, ahead): (&bounds::Visit, &u64)| {
            // one that takes long to send is for a later pass than others
            let kept = (*ahead).min(MOST) + calendar.back + 2;
            let kept = kept.next_power_of_two().clamp(LEAST, MOST) as u32;
            let first = lists;
            lists += kept;
            Mailbox {
                lag: visit.lag,
                next: NEVER,
                scheduled: NONE,
                passes: kept,
                first,
                size: SMALL,
                received: NOTHING,
            }
        };
        let mailboxes: Vec<_> = calendar.visits().iter().zip(ahead).map(mailbox).collect();
        let first_remote = mailboxes.get(local as usize);
        let first_remote = first_remote.map_or(lists, |mailbox| mailbox.first);
        Mailboxes {
            packed: (first_remote..lists).map(|_| Bodies::default()).collect(),
            first_remote,
            local,
            received: Vec::new(),
            mailboxes,
            lists: (0..lists).map(|_| List::default()).collect(),
            now: calendar.bounds.now(0),
            done_before: 0,
            pool: Pool::new(ahead.len().max(64)),
            body_pool: Pool::new(ahead.len().max(64)),
            calendar,
            far: Wheel::default(),
            leftover: Vec::new(),
        }
    }
}

impl<M: Copy, B> Mailboxes<M, B> {
    /// where a message to a part goes that arrives at `time`. none if it has to be `push_far`
    #[inline(always)]
    pub(super) fn slot_for(&self, place: u32, time: u64) -> Option<PassSlot> {
        let (calendar, mailbox) = (&self.calendar, &self.mailboxes[place as usize]);
        let (pass, until) = calendar.bounds.pass_until(mailbox.lag, time);
        if pass + calendar.back >= calendar.front + u64::from(mailbox.passes) {
            return None;
        }
        Some(PassSlot {
            pass,
            slot: mailbox.list(pass) as u32,
            until: until.min(END),
        })
    }

    /// the memory for more messages of a slot that has any, `most` at most, and their number
    #[inline(always)]
    pub(super) fn room(&mut self, slot: u32, most: usize) -> Option<(&mut [Item<M>], &mut usize)> {
        let list = self.lists.get_mut(slot as usize)?;
        if list.memory.len() - list.count < most {
            if list.is_empty() {
                return None;
            }
            self.pool.grow_for(list, most);
        }
        let List { memory, count } = list;
        Some((memory.get_mut(*count..)?, count))
    }

    /// where the next message of a slot goes, if there is memory for one more
    #[inline(always)]
    pub(super) fn next(&mut self, slot: u32) -> Option<&mut Item<M>> {
        let List { memory, count } = self.lists.get_mut(slot as usize)?;
        let next = memory.get_mut(*count)?;
        *count += 1;
        Some(next)
    }

    /// a message for this pass and slot of a part
    #[inline(always)]
    pub(super) fn add(&mut self, (place, pass, slot): (u32, u64, u32), item: &Item<M>) {
        if let Some(next) = self.next(slot) {
            *next = *item;
        } else {
            self.add_first((place, pass, slot), item);
        }
    }

    /// there is no memory for it. as a list that is empty has none, the calendar hears of the
    /// first message for each slot
    #[inline(never)]
    pub(super) fn add_first(&mut self, (place, pass, slot): (u32, u64, u32), item: &Item<M>) {
        let list = &mut self.lists[slot as usize];
        let size = match list.count {
            0 => self.mailboxes[place as usize].size,
            count => bits(count + 1),
        };
        if list.is_empty() {
            self.calendar.add(place, pass);
        }
        self.pool.grow(list, size, item);
        list.memory[list.count] = *item;
        list.count += 1;
    }

    pub(super) fn push(&mut self, (place, time, item): Pending<M>) {
        match self.slot_for(place, time) {
            Some(PassSlot { pass, slot, .. }) => self.add((place, pass, slot), &item),
            None => self.push_far((place, time, item)),
        }
    }

    #[inline(never)]
    pub(super) fn push_far(&mut self, (place, time, item): Pending<M>) {
        let (calendar, mailbox) = (&self.calendar, &self.mailboxes[place as usize]);
        let pass = calendar.bounds.pass_of(mailbox.lag, time);
        let first = pass + calendar.back + 1 - u64::from(mailbox.passes);
        self.far.put(first, (place, time, item));
    }

    /// the first part from `from` on that is of another thread and gets something in `phase` of
    /// the pass in progress. `hand_over` follows
    pub(super) fn next_remote(&mut self, phase: u32, from: u32) -> Option<u32> {
        self.calendar.next_place(phase, from.max(self.local))
    }

    /// puts what the part at `place` gets in this pass into `mail`, for its place `there`
    pub(super) fn hand_over(
        &mut self,
        (place, there): (u32, u32),
        mail: &mut Mail<M, B>,
        store: &mut Store<B>,
    ) {
        let slot = self.mailboxes[place as usize].list(self.now.pass);
        self.pack(slot as u32, store);
        let list = std::mem::take(&mut self.lists[slot]);
        let mut bodies = std::mem::take(&mut self.packed[slot - self.first_remote as usize]);
        self.mailboxes[place as usize].size = bits(list.count);
        if list.count < MANY {
            mail.bodies
                .extend(bodies.packed().iter_mut().map(Option::take));
            (mail.single).extend(list.items().iter().map(|item| (there, *item)));
            self.pool.give(list.memory);
            self.body_pool.give(bodies.memory);
        } else {
            mail.lists.push((there, (list, bodies)));
        }
    }

    /// takes the bodies of the messages for another domain that have come to a slot since. a
    /// visit does that at its end, with the messages in the cache
    #[inline(always)]
    pub(super) fn pack(&mut self, slot: u32, store: &mut Store<B>) {
        if let Some(at) = slot.checked_sub(self.first_remote)
            && self.packed[at as usize].messages < self.lists[slot as usize].count
        {
            self.pack_more(slot, store);
        }
    }

    #[inline(never)]
    fn pack_more(&mut self, slot: u32, store: &mut Store<B>) {
        let list = &self.lists[slot as usize];
        let packed = &mut self.packed[(slot - self.first_remote) as usize];
        if packed.memory.len() < list.memory.len() {
            let size = bits(list.memory.len());
            let mut memory = self.body_pool.take(size).unwrap_or_default();
            memory.resize_with(1 << size, || None);
            for (to, body) in memory.iter_mut().zip(packed.packed()) {
                *to = body.take();
            }
            self.body_pool
                .give(std::mem::replace(&mut packed.memory, memory));
        }
        let more = &list.items()[packed.messages..];
        packed.count += store.pack(more, &mut packed.memory[packed.count..]);
        packed.messages = list.count;
    }

    /// takes in what another thread has for parts that this phase visits
    pub(super) fn take_over(&mut self, mail: &mut Mail<M, B>, store: &mut Store<B>) {
        for (place, packed) in mail.lists.drain(..) {
            self.calendar.add(place, self.now.pass);
            let mailbox = &mut self.mailboxes[place as usize];
            let next = std::mem::replace(&mut mailbox.received, self.received.len() as u32);
            self.received.push((packed, next));
        }
        let mut bodies = mail.bodies.iter_mut();
        for (place, mut item) in mail.single.drain(..) {
            if item.body.is_some()
                && let Some(body) = bodies.next()
            {
                store.unpack(std::slice::from_mut(&mut item), std::slice::from_mut(body));
            }
            let pass = self.now.pass;
            let slot = self.mailboxes[place as usize].list(pass) as u32;
            self.add((place, pass, slot), &item);
        }
        mail.bodies.clear();
    }

    /// puts what other threads have for a part with what the thread itself has, after that: if
    /// some came over the same edge, that was in a run before
    #[inline(never)]
    fn merge_received(&mut self, place: u32, store: &mut Store<B>) {
        let mailbox = &mut self.mailboxes[place as usize];
        let own = &mut self.lists[mailbox.list(self.now.pass)];
        let mut next = std::mem::replace(&mut mailbox.received, NOTHING);
        while next != NOTHING {
            let (mut list, mut bodies);
            ((list, bodies), next) = std::mem::take(&mut self.received[next as usize]);
            store.unpack(list.items_mut(), bodies.packed());
            self.body_pool.give(bodies.memory);
            if own.is_empty() {
                *own = list;
            } else {
                self.pool.append(own, list.items());
                self.pool.give(list.memory);
            }
        }
    }

    /// goes on to `pass`. there is nothing to do in the passes before it
    pub(super) fn begin_pass(&mut self, pass: u64) {
        self.received.clear();
        self.calendar.begin_pass(pass);
        self.now = self.calendar.bounds.now(pass);
        // before this pass sends anything: of two messages that arrive over one edge at one
        // time, the one sent first is in the mailbox first
        let front = self.calendar.front;
        if !self.far.skips(front) {
            let mut far = std::mem::take(&mut self.far);
            far.take(front, |_, item| self.push(item));
            self.far = far;
        }
    }

    /// the first pass from `pass` on that has something to do
    pub(super) fn next_pass(&self, pass: u64) -> Option<u64> {
        // what is far waits until it is among those kept
        let far = self.far.next_pass().map(|first| first.max(pass));
        self.calendar.next_pass(pass).into_iter().chain(far).min()
    }

    /// begins the visit of a part: the first and the last time that it is for, and the messages
    /// of these. none if it has nothing to do. `until`: when the run ends, which may be within
    /// the pass, or before it for this part
    #[inline(always)]
    pub(super) fn begin_visit(
        &mut self,
        place: u32,
        until: u64,
        store: &mut Store<B>,
    ) -> Option<Visit<M>> {
        if self.mailboxes[place as usize].received != NOTHING {
            self.merge_received(place, store);
        }
        let (pass, mailbox) = (self.now.pass, &mut self.mailboxes[place as usize]);
        let (from, last) = self.now.window(mailbox.lag);
        if mailbox.scheduled <= pass {
            mailbox.scheduled = NONE;
        }
        let kept = &mut self.lists[mailbox.list(pass)];
        let is_due = |item: &Item<M>| item.time(from) <= until;
        let gets_any = match until < last {
            true => kept.items().iter().any(is_due),
            false => !kept.is_empty(),
        };
        if mailbox.next > last.min(until) && !gets_any {
            if !kept.is_empty() {
                self.keep_for_next_run(place, from);
            }
            // what it had to do here may have moved to a later time
            self.schedule(place);
            return None;
        }
        let mut list = std::mem::take(kept);
        if until < last && !list.items().iter().all(is_due) {
            let (due, later): (Vec<_>, Vec<_>) = list.items().iter().partition(|item| is_due(item));
            self.pool.append(kept, &later);
            list.count = 0;
            self.pool.append(&mut list, &due);
            self.keep_for_next_run(place, from);
        }
        Some(Visit {
            times: (from.max(self.done_before), last.min(until)),
            base: from,
            list,
        })
    }

    /// what a part has left of the pass in progress is for the next run
    fn keep_for_next_run(&mut self, place: u32, base: u64) {
        if self.calendar.back > 0 {
            // which comes back to it
            return self.calendar.add(place, self.now.pass);
        }
        let list = self.mailboxes[place as usize].list(self.now.pass);
        let list = std::mem::take(&mut self.lists[list]);
        let items = list.items().iter();
        (self.leftover).extend(items.map(|item| (place, item.time(base), *item)));
        self.pool.give(list.memory);
    }

    /// ends it. `next`: when the part has something to do if no message comes. `list`: from
    /// `begin_visit`, for its memory
    #[inline(always)]
    pub(super) fn end_visit(&mut self, place: u32, next: u64, list: List<M>) {
        let mailbox = &mut self.mailboxes[place as usize];
        if !list.is_empty() {
            mailbox.size = bits(list.count);
            self.pool.give(list.memory);
        }
        mailbox.next = next;
        self.schedule(place);
    }

    /// the calendar has the part at `Mailbox::next`, unless it has it sooner
    #[inline(always)]
    fn schedule(&mut self, place: u32) {
        let mailbox = &mut self.mailboxes[place as usize];
        if mailbox.next < NEVER {
            let pass = self.calendar.bounds.pass_of(mailbox.lag, mailbox.next);
            if pass < mailbox.scheduled {
                mailbox.scheduled = pass;
                self.calendar.add(place, pass);
            }
        }
    }

    /// a run begins, or goes on. returns the first pass that has something to do. `done_before`:
    /// nothing is to come before
    pub(super) fn resume(&mut self, done_before: u64) -> Option<u64> {
        self.done_before = done_before;
        self.next_pass(self.calendar.pass())
    }

    /// a run ends in the middle of some passes, and the next goes back to the first of them.
    /// returns the time of all that is to come, if these are too many: all threads are to
    /// `rebuild` then
    pub(super) fn suspend(&mut self, store: &mut Store<B>) -> Option<u64> {
        // what was packed for a pass that is not begun
        for (list, packed) in (self.first_remote as usize..).zip(&mut self.packed) {
            let items = &mut self.lists[list].items_mut()[..packed.messages];
            store.unpack(items, packed.packed());
            (packed.messages, packed.count) = (0, 0);
        }
        // what was taken over for a pass that is not done
        if !self.received.is_empty() {
            (0..self.local).for_each(|place| self.merge_received(place, store));
        }
        debug_assert!(
            self.is_consistent(),
            "a part is in the calendar when it is due"
        );
        if self.calendar.back > 0 {
            self.calendar.reopen();
            return None;
        }
        let near = self
            .all_lists()
            .filter(|(_, list, _)| !self.lists[*list].is_empty());
        let near = near.flat_map(|(_, list, base)| {
            let items = self.lists[list].items().iter();
            let base = base();
            items.map(move |item| item.time(base))
        });
        let far = self.far.iter().chain(&self.leftover);
        let far = far.map(|(_, time, _)| *time);
        let next = self.mailboxes.iter().map(|mailbox| mailbox.next);
        near.chain(far).chain(next).min()
    }

    /// every list, by part and pass, with its place in `lists` and its base
    fn all_lists(&self) -> impl Iterator<Item = (u32, usize, impl Fn() -> u64)> {
        let bounds = self.calendar.bounds;
        let first = self.calendar.front.saturating_sub(self.calendar.back);
        (0..)
            .zip(&self.mailboxes)
            .flat_map(move |(place, mailbox)| {
                (first..first + u64::from(mailbox.passes)).map(move |pass| {
                    let base = move || bounds.now(pass).window(mailbox.lag).0;
                    (place, mailbox.list(pass), base)
                })
            })
    }

    /// whether the calendar has every part no later than at `Mailbox::next`
    fn is_consistent(&self) -> bool {
        (0..).zip(&self.mailboxes).all(|(place, mailbox)| {
            let due = |next| self.calendar.bounds.pass_of(mailbox.lag, next);
            mailbox.next == NEVER
                || mailbox.scheduled <= due(mailbox.next)
                    && self.calendar.has(place, mailbox.scheduled)
        })
    }

    /// whether an input at `time` is for a pass too long over to go back to
    pub(super) fn is_early(&self, place: u32, time: u64) -> bool {
        let (calendar, lag) = (&self.calendar, self.mailboxes[place as usize].lag);
        calendar.bounds.pass_of(lag, time) + calendar.back < calendar.front
    }

    /// begins with the pass of `first` again, before which nothing is to come
    #[inline(never)]
    pub(super) fn rebuild(&mut self, first: u64, edges: &mut Edges) {
        let mut items = Vec::new();
        for (place, list, base) in self.all_lists() {
            if !self.lists[list].is_empty() {
                let (base, list) = (base(), self.lists[list].items().iter());
                items.extend(list.map(|item| (place, item.time(base), *item)));
            }
        }
        self.lists.fill_with(List::default);
        self.calendar.clear(self.calendar.bounds.pass_of(0, first));
        edges.forget();
        items.append(&mut self.leftover);
        items.extend(std::mem::take(&mut self.far).into_entries());
        // stable: over one edge as they were sent
        items.sort_by_key(|(_, time, _)| *time);
        items.into_iter().for_each(|item| self.push(item));
        for place in 0..self.mailboxes.len() as u32 {
            self.mailboxes[place as usize].scheduled = NONE;
            self.schedule(place);
        }
        // an input may be given for a pass before
        self.calendar.reopen();
    }

    /// the part has an input at `time`, which is not early. between runs
    pub(super) fn expect_input(&mut self, place: u32, time: u64) {
        let mailbox = &mut self.mailboxes[place as usize];
        mailbox.next = time.min(mailbox.next);
        self.schedule(place);
    }

    /// the part gets nothing more
    pub(super) fn clear_part(&mut self, place: u32) {
        let mailbox = &mut self.mailboxes[place as usize];
        mailbox.next = NEVER;
        self.lists[mailbox.lists()].fill_with(List::default);
    }

    /// the least time of anything to come. between runs
    pub(super) fn next_time(&self) -> Option<u64> {
        let Bounds { step, last, .. } = self.calendar.bounds;
        // what a pass has comes no sooner than this
        let begins = |pass: u64| pass.saturating_mul(step).saturating_sub(last);
        let mut least = NEVER;
        let mut next = self.calendar.next_pass(self.calendar.pass());
        while let Some(pass) = next.filter(|pass| begins(*pass) < least)
            && self.calendar.is_near(pass)
        {
            let now = self.calendar.bounds.now(pass);
            for place in self.calendar.places(pass) {
                let mailbox = &self.mailboxes[place as usize];
                let (base, _) = now.window(mailbox.lag);
                let items = self.lists[mailbox.list(pass)].items().iter();
                let times = items.map(|item| item.time(base));
                least = times.chain([mailbox.next, least]).min().unwrap_or(least);
            }
            next = self.calendar.next_pass(pass + 1);
        }
        if next.is_some_and(|pass| begins(pass) < least) {
            let next = self.mailboxes.iter().map(|mailbox| mailbox.next);
            least = next.chain([least]).min()?;
        }
        if self
            .far
            .next_pass()
            .is_some_and(|pass| begins(pass) < least)
        {
            let far = self.far.iter().map(|(_, time, _)| *time);
            least = far.chain([least]).min()?;
        }
        Some(least).filter(|time| *time < NEVER)
    }
}

/// all that is to come, least first: messages, and parts that have something to do
#[derive(Clone)]
pub(super) struct EventQueue<M> {
    pending: BinaryHeap<Event<M>>,
    pushed: u64,
}

#[derive(Clone)]
struct Event<M> {
    time: u64,
    part: u32,
    /// in the order pushed, which for one edge is the order sent
    order: u64,
    item: Option<Item<M>>,
}

impl<M: Copy> EventQueue<M> {
    pub(super) fn new() -> EventQueue<M> {
        EventQueue {
            pending: BinaryHeap::new(),
            pushed: 0,
        }
    }

    fn add(&mut self, time: u64, part: u32, item: Option<Item<M>>) {
        self.pushed += 1;
        self.pending.push(Event {
            time,
            part,
            order: self.pushed,
            item,
        });
    }

    pub(super) fn push(&mut self, part: u32, time: u64, item: Item<M>) {
        self.add(time, part, Some(item));
    }

    /// the part has something to do at `time`
    pub(super) fn schedule(&mut self, part: u32, time: u64) {
        self.add(time, part, None);
    }

    /// time and part of the least
    pub(super) fn peek(&self) -> Option<(u64, u32)> {
        self.pending.peek().map(|least| (least.time, least.part))
    }

    /// drops what is no longer so from the front. `next`: by part, when it has something to do
    pub(super) fn drop_stale(&mut self, next: &[u64]) {
        while let Some(least) = self.pending.peek()
            && least.item.is_none()
            && next[least.part as usize] != least.time
        {
            self.pending.pop();
        }
    }

    /// puts the messages to `part` at `time` in `items`, in the order it gets them
    pub(super) fn pop_messages(&mut self, (time, part): (u64, u32), items: &mut Vec<Item<M>>) {
        items.clear();
        while self.peek() == Some((time, part)) {
            items.extend(self.pending.pop().and_then(|least| least.item));
        }
        if items.len() > 1 {
            // stable: over one edge as they were sent
            items.sort_by_key(|item| rank(item.time, item.code));
        }
    }
}

impl<M> Event<M> {
    fn key(&self) -> (u64, u32, u64) {
        (self.time, self.part, self.order)
    }
}

// the greatest leaves a `BinaryHeap` first
impl<M> Ord for Event<M> {
    fn cmp(&self, other: &Event<M>) -> Ordering {
        other.key().cmp(&self.key())
    }
}

impl<M> PartialOrd for Event<M> {
    fn partial_cmp(&self, other: &Event<M>) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<M> PartialEq for Event<M> {
    fn eq(&self, other: &Event<M>) -> bool {
        self.key() == other.key()
    }
}

impl<M> Eq for Event<M> {}
