//! what has come to a node and is due in a visit

use super::bounds::END;
use super::checksum::Checksums;
use super::node::InEdge;
use super::sort::sort;
use super::store::{Slot, Store};
use super::ties::{Codes, rank};
use super::time::Time;
use crate::bits::ones;
use std::collections::VecDeque;
use std::hash::Hash;

/// inputs and messages. at one time inputs come first, and then messages in an order of their
/// edges that is drawn for each time and node. those over one edge come as they were sent
pub struct Inbox<'a, M, I> {
    /// that the visit is for
    part: u32,
    /// the first time of the visit, and the last
    from: u64,
    until: u64,
    inputs: &'a mut VecDeque<(u64, I)>,
    /// time of the next that is due, and of the last that was taken, and how many were
    input: u64,
    came: (u64, u64),
    /// those over one edge as they were sent. none comes before `base`
    items: &'a mut [Item<M>],
    base: u64,
    codes: Codes,
    order: &'a mut Order,
    /// `items` are in order
    plain: bool,
    /// messages that are in order or to be put in it, how many of them were taken, and the time of
    /// the next
    sorted: usize,
    taken: usize,
    next: u64,
}

/// a message that waits for a visit
#[derive(Clone, Copy)]
pub(super) struct Item<M> {
    /// the lower 32 bits of when it comes, in ps. a visit takes less than that
    pub(super) time: u32,
    /// of the edge that brings it (`Codes`)
    pub(super) code: u32,
    pub(super) body: Option<Slot>,
    pub(super) message: M,
}

/// a message to a node
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Delivery<M> {
    pub time: Time,
    /// the edge that brings it
    pub from: InEdge,
    /// in `Outbox::bodies`. the node takes it, or sends it on
    pub body: Option<Slot>,
    pub message: M,
    pub(super) code: u32,
}

impl<M: Copy> Item<M> {
    /// when it comes. `base`: no later, and by less than 2^32 ps
    #[inline(always)]
    pub(super) fn time(&self, base: u64) -> u64 {
        base + u64::from(self.time.wrapping_sub(base as u32))
    }

    #[inline(always)]
    pub(super) fn at(&self, base: u64, codes: Codes) -> Delivery<M> {
        Delivery {
            time: Time::from_ps(self.time(base)),
            from: codes.edge(self.code),
            body: self.body,
            message: self.message,
            code: self.code,
        }
    }
}

/// messages that a visit can have for `Inbox::group_by`: a key has 16 bits for the place of one
const PLACES: usize = 1 << 16;

/// the order in which a node gets its messages. kept from visit to visit for its memory
#[derive(Default)]
pub(super) struct Order {
    keys: Vec<u64>,
    /// the bits that are the place
    places: u64,
    /// the last key, or that of the groups given
    last: u64,
    /// for `Inbox::group_by`, by group
    groups: Vec<Kinds>,
    /// for `Inbox::empty_group`. elsewhere, as few visits need it
    no_messages: Box<Kinds>,
    /// a bit for each group that has a message or a note and was not given yet, and the word to go
    /// on at
    nonempty: Vec<u64>,
    word: usize,
    /// the group given last, whose messages are still there. `usize::MAX`: none
    given: usize,
    /// messages and notes in groups that are still to be given
    grouped: usize,
}

/// kinds of messages in a group
const KINDS: usize = 64;

struct Kinds {
    /// a bit for each kind that has a message
    kinds: u64,
    notes: Vec<Note>,
    by_kind: [KeyList; KINDS],
}

impl Default for Kinds {
    fn default() -> Kinds {
        Kinds {
            kinds: 0,
            notes: Vec::new(),
            by_kind: std::array::from_fn(|_| KeyList::default()),
        }
    }
}

/// the messages of one kind in a group
#[derive(Default)]
struct KeyList {
    keys: Vec<Key>,
    /// the sum of `Bucket::size`
    size: u64,
}

impl Kinds {
    #[inline(always)]
    fn clear(&mut self) {
        for kind in ones(std::mem::take(&mut self.kinds)) {
            self.by_kind[kind].keys.clear();
        }
        self.notes.clear();
    }
}

impl Order {
    #[inline(always)]
    fn clear(&mut self) {
        let given = std::mem::replace(&mut self.given, usize::MAX);
        if let Some(group) = self.groups.get_mut(given) {
            group.clear();
        }
    }

    #[inline(always)]
    fn assign(&mut self, key: Key, Bucket { group, kind, size }: Bucket) {
        let Kinds { kinds, by_kind, .. } = &mut self.groups[group as usize];
        let list = &mut by_kind[kind as usize];
        if list.keys.is_empty() {
            *kinds |= 1 << kind;
            self.nonempty[group as usize / 64] |= 1 << (group % 64);
        }
        list.size += u64::from(size);
        list.keys.push(key);
    }
}

/// a number that a node keeps in a group in place of a message, behind the time of that: in ps
/// after `Group::base`
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Note(u64);

impl Note {
    #[inline(always)]
    pub fn number(self) -> u32 {
        self.0 as u32
    }

    /// ps after `Group::base`
    #[inline(always)]
    pub(crate) fn after(self) -> u64 {
        self.0 >> 32
    }
}

/// where a node puts what it keeps of the messages that it takes in `Inbox::group_by`
pub struct Notes<'a>(&'a mut Order);

impl Notes<'_> {
    /// a number for `Group::notes` of a group, with the time of the message from `origin`
    #[inline(always)]
    pub fn add(&mut self, group: u32, origin: Origin, number: u32) {
        let Order {
            groups,
            nonempty,
            grouped,
            ..
        } = &mut *self.0;
        let notes = &mut groups[group as usize].notes;
        if notes.is_empty() {
            nonempty[group as usize / 64] |= 1 << (group % 64);
        }
        notes.push(Note(origin.key.after() << 32 | u64::from(number)));
        *grouped += 1;
    }
}

/// what a node says of a message in `Inbox::group_by`
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Bucket {
    pub group: u32,
    /// below 64
    pub kind: u32,
    /// `Group::size` is the sum
    pub size: u32,
}

/// where a message comes from, and when. says so when asked, as few need it
#[derive(Clone, Copy)]
pub struct Origin {
    code: u32,
    codes: Codes,
    key: Key,
    base: u64,
}

impl Origin {
    /// the edge that brings it
    #[inline(always)]
    pub fn edge(self) -> InEdge {
        self.codes.edge(self.code)
    }

    #[inline(always)]
    pub fn time(self) -> Time {
        Time::from_ps(self.base + self.key.after())
    }
}

/// when a message is due: its time in ps after the base, and in the lower 32 bits its rank and
/// its place among `Inbox::items`. of two in a visit the lesser comes first
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Key(u64);

/// where a message of a group is
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Place(u32);

impl Key {
    /// later than any message
    pub const NEVER: Key = Key(u64::MAX);

    /// messages with lesser keys come less than so many ps after `Group::base`
    #[inline(always)]
    pub(crate) fn at(after: u64) -> Key {
        match after >> 32 {
            0 => Key(after << 32),
            _ => Key::NEVER,
        }
    }

    /// no message has a key between the two
    #[inline(always)]
    pub(crate) fn next(self) -> Key {
        Key(self.0.saturating_add(1))
    }

    /// later than the messages that come so many ps after `Group::base`, and than no others
    #[inline(always)]
    pub(crate) fn behind(after: u64) -> Key {
        match after >> 32 {
            0 => Key(after << 32 | u64::from(u32::MAX)),
            _ => Key::NEVER,
        }
    }

    #[inline(always)]
    pub fn place(self) -> Place {
        Place(u32::from(self.0 as u16))
    }

    /// among all that the node gets at that time
    #[inline(always)]
    pub(crate) fn rank(self) -> u32 {
        self.0 as u32
    }

    /// ps after `Group::base`
    #[inline(always)]
    pub(crate) fn after(self) -> u64 {
        self.0 >> 32
    }
}

impl Place {
    #[inline(always)]
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// the messages of one group that a node has made with `Inbox::group_by`
pub struct Group<'a, M> {
    notes: &'a [Note],
    by_kind: &'a mut [KeyList; KINDS],
    kinds: u64,
    count: usize,
    size: u64,
    items: &'a mut [Item<M>],
    base: u64,
    codes: Codes,
}

impl<M: Copy> Group<'_, M> {
    /// a bit for each kind that has a message
    #[inline(always)]
    pub fn kinds(&self) -> u64 {
        self.kinds
    }

    /// what `Bucket::size` adds up to
    #[inline(always)]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// the messages of one kind in order
    #[inline(always)]
    pub fn keys(&self, kind: usize) -> &[Key] {
        &self.by_kind[kind].keys
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.count
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// what the node has kept of messages that it took, in order of time and then of the numbers
    #[inline(always)]
    pub fn notes(&self) -> &[Note] {
        self.notes
    }

    /// no message comes before
    #[inline(always)]
    pub(crate) fn base(&self) -> Time {
        Time::from_ps(self.base)
    }

    /// when a message comes
    #[inline(always)]
    pub fn time(&self, key: Key) -> Time {
        Time::from_ps(self.base + key.after())
    }

    /// a message where it is, and its body
    #[inline(always)]
    pub fn message(&self, place: Place) -> (&M, Option<Slot>) {
        let item = self.item(place);
        (&item.message, item.body)
    }

    /// the edge that brought a message
    #[inline(always)]
    pub fn from(&self, place: Place) -> InEdge {
        self.codes.edge(self.items[place.index()].code)
    }

    #[inline(always)]
    pub(super) fn item(&self, place: Place) -> &Item<M> {
        &self.items[place.index()]
    }

    /// all kinds together
    #[inline(always)]
    pub fn in_order(&mut self) -> SortedGroup<'_, M> {
        let first = self.kinds.trailing_zeros() as usize;
        let others = self.kinds & self.kinds.wrapping_sub(1);
        if others != 0 {
            self.merge_kinds();
        }
        SortedGroup {
            keys: &self.by_kind[first % KINDS].keys,
            items: self.items,
            base: self.base,
            codes: self.codes,
        }
    }

    #[inline(never)]
    fn merge_kinds(&mut self) {
        let first = self.kinds.trailing_zeros() as usize;
        let (before, others) = self.by_kind.split_at_mut(first + 1);
        let all = &mut before[first].keys;
        let mut left = self.kinds >> first >> 1;
        while left != 0 {
            all.append(&mut others[left.trailing_zeros() as usize].keys);
            left &= left - 1;
        }
        sort(all);
        self.kinds = 1 << first;
    }
}

/// the messages of a group in order
pub struct SortedGroup<'a, M> {
    keys: &'a [Key],
    items: &'a mut [Item<M>],
    base: u64,
    codes: Codes,
}

impl<M: Copy> SortedGroup<'_, M> {
    #[inline(always)]
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// when message `nth` comes, and where it is
    #[inline(always)]
    pub fn get(&self, nth: usize) -> Option<(Time, Place)> {
        let key = self.keys.get(nth)?;
        Some((Time::from_ps(self.base + key.after()), key.place()))
    }

    /// `Key::rank` of message `nth`
    #[inline(always)]
    pub(crate) fn rank(&self, nth: usize) -> u32 {
        self.keys[nth].rank()
    }

    #[inline(always)]
    pub(crate) fn keys(&self) -> &[Key] {
        self.keys
    }

    /// a place that no message has, and none after it
    #[inline(always)]
    pub(crate) fn end(&self) -> usize {
        self.items.len()
    }

    /// `Group::message`
    #[inline(always)]
    pub fn message(&self, place: Place) -> (&M, Option<Slot>) {
        let item = &self.items[place.index()];
        (&item.message, item.body)
    }

    /// the same, for a node that changes it before it sends it on
    #[inline(always)]
    pub fn message_mut(&mut self, place: Place) -> (&mut M, Option<Slot>) {
        let item = &mut self.items[place.index()];
        (&mut item.message, item.body)
    }

    /// the edge that brought a message
    #[inline(always)]
    pub fn from(&self, place: Place) -> InEdge {
        self.codes.edge(self.items[place.index()].code)
    }

    #[inline(always)]
    pub fn delivery(&self, nth: usize) -> Option<Delivery<M>> {
        self.keys.get(nth).map(|key| self.delivers(*key))
    }

    #[inline(always)]
    pub fn iter(&self) -> impl Iterator<Item = Delivery<M>> {
        self.keys.iter().map(|key| self.delivers(*key))
    }

    #[inline(always)]
    fn delivers(&self, key: Key) -> Delivery<M> {
        self.items[key.place().index()].at(self.base, self.codes)
    }
}

impl<'a, M: Copy, I> Inbox<'a, M, I> {
    /// of part `part`. `input`: time of the first of `inputs`. `items`: all of times from `from`
    /// to `until`, those over one edge as they were sent, over `edges` edges at most
    #[inline(always)]
    pub(super) fn new(
        part: u32,
        (from, until): (u64, u64),
        (inputs, input): (&'a mut VecDeque<(u64, I)>, u64),
        (base, items, edges): (u64, &'a mut [Item<M>], u32),
        (codes, order): (Codes, &'a mut Order),
    ) -> Inbox<'a, M, I> {
        Inbox {
            part,
            from,
            until,
            input: if input <= until { input } else { END },
            came: (0, 0),
            inputs,
            plain: items.len() < 2 || edges < 2,
            next: if items.is_empty() { END } else { from },
            sorted: items.len(),
            items,
            base,
            codes,
            order,
            taken: 0,
        }
    }

    /// the number of the part that is visited. 0 for a node that has one
    #[inline(always)]
    pub fn part(&self) -> u32 {
        self.part
    }

    /// the first time of the visit
    #[inline(always)]
    pub fn since(&self) -> Time {
        Time::from_ps(self.from)
    }

    /// the last time of the visit
    #[inline(always)]
    pub fn until(&self) -> Time {
        Time::from_ps(self.until)
    }

    /// time of the next input. `Time::MAX`: none is due
    #[inline(always)]
    pub fn next_input(&self) -> Time {
        Time::from_ps(self.input)
    }

    pub fn input(&mut self) -> Option<(Time, I)> {
        if self.input == END {
            return None;
        }
        let (time, input) = self.inputs.pop_front()?;
        self.came = (self.came.0 + 1, time);
        let next = self.inputs.front().filter(|(time, _)| *time <= self.until);
        self.input = next.map_or(END, |(time, _)| *time);
        Some((Time::from_ps(time), input))
    }

    /// puts the messages in order, for `next_message` and `message`
    #[inline(always)]
    pub fn sort(&mut self) {
        if !self.plain {
            self.make_keys();
            self.order.last = self.order.keys[self.items.len() - 1];
        }
        self.next = self.time(self.taken);
    }

    /// the same without those that `takes` takes. it gets those over one edge as they were sent
    #[inline(always)]
    pub fn sort_others(&mut self, mut takes: impl FnMut(Origin, &M) -> bool) {
        let (first, codes, base) = (self.first_key(), self.codes, self.base);
        let has_ranks = self.items.len() <= PLACES;
        let Order { keys, last, .. } = &mut *self.order;
        keys.clear();
        *last = 0;
        for (place, item) in (0..).zip(self.items.iter()) {
            let time = (u64::from(item.time) << 32).wrapping_add(first);
            let from = Origin {
                code: item.code,
                codes,
                key: Key(time),
                base,
            };
            match takes(from, &item.message) {
                true => *last = time.max(*last),
                false if has_ranks => keys.push(key(first + place, item)),
                false => keys.push(time | place),
            }
        }
        (self.plain, self.sorted) = (false, keys.len());
        self.sort_keys();
        let order = &mut *self.order;
        order.last = order.keys.last().map_or(0, |key| *key).max(order.last);
        self.next = self.time(0);
    }

    /// what `key` adds to the time of a message
    #[inline(always)]
    fn first_key(&self) -> u64 {
        (self.base << 32).wrapping_neg()
    }

    fn make_keys(&mut self) {
        let first = self.first_key();
        let Order { keys, .. } = &mut *self.order;
        keys.clear();
        let items = (0..).zip(self.items.iter());
        if self.items.len() <= PLACES {
            keys.extend(items.map(|(place, item)| key(first + place, item)));
        } else {
            let after = |item: &Item<M>| (u64::from(item.time) << 32).wrapping_add(first);
            keys.extend(items.map(|(place, item)| after(item) | place));
        }
        self.sort_keys();
    }

    /// they have ranks if there are few
    #[inline(always)]
    fn sort_keys(&mut self) {
        let Order { keys, places, .. } = &mut *self.order;
        if self.items.len() <= PLACES {
            *places = PLACES as u64 - 1;
            sort(keys);
        } else {
            *places = u32::MAX.into();
            keys.sort_unstable_by_key(|key| {
                let Item { time, code, .. } = self.items[*key as u32 as usize];
                (key >> 32, rank(time, code), *key)
            });
        }
    }

    /// time of the message that is number `nth` in order. `END`: there is none
    #[inline(always)]
    fn time(&self, nth: usize) -> u64 {
        match self.plain {
            true => (self.items.get(nth)).map_or(END, |item| item.time(self.base)),
            false if nth < self.sorted => self.base + (self.order.keys[nth] >> 32),
            false => END,
        }
    }

    /// time of the next message. `Time::MAX`: none is due
    #[inline(always)]
    pub fn next_message(&self) -> Time {
        Time::from_ps(self.next)
    }

    #[inline(always)]
    pub fn message(&mut self) -> Option<Delivery<M>> {
        let place = self.place(self.taken)?;
        self.taken += 1;
        self.next = self.time(self.taken);
        Some(self.items[place].at(self.base, self.codes))
    }

    #[inline(always)]
    fn place(&self, nth: usize) -> Option<usize> {
        (nth < self.sorted).then(|| match self.plain {
            true => nth,
            false => (self.order.keys[nth] & self.order.places) as usize,
        })
    }

    /// all of the visit, in no order
    pub fn messages(&self) -> impl Iterator<Item = Delivery<M>> {
        (self.items.iter()).map(|item| item.at(self.base, self.codes))
    }

    /// the bodies of these
    pub(super) fn bodies(&self) -> impl Iterator<Item = Slot> {
        self.items.iter().filter_map(|item| item.body)
    }

    /// whether it can `group_by`: messages alone are due. never if the visit is for one time, as
    /// all of `Sequential` are: so a node does everything in order there, and tests compare that
    /// with what it does here
    #[inline(always)]
    pub fn can_group(&self) -> bool {
        self.from < self.until && self.input == END && self.items.len() <= PLACES
    }

    /// how many messages the visit has
    #[inline(always)]
    pub fn count(&self) -> usize {
        self.items.len()
    }

    /// for a node whose parts share nothing: puts the messages in so many groups, and by kind in
    /// each, and `next_group` gives one group after the other. that takes less than to put them
    /// all in order. `which` may change a message, or take it and give no group, and leave notes in
    /// groups. it gets those over one edge as they were sent
    #[inline(always)]
    pub fn group_by(
        &mut self,
        groups: usize,
        mut which: impl FnMut(Origin, &mut M, &mut Notes) -> Option<Bucket>,
    ) {
        let (first, codes) = (self.first_key(), self.codes);
        self.set_groups(groups);
        self.taken = self.sorted;
        let order = &mut *self.order;
        order.last = 0;
        order.grouped = self.items.len();
        for (place, item) in (0..).zip(self.items.iter_mut()) {
            let key = Key(key(first + place, item));
            let from = Origin {
                code: item.code,
                codes,
                key,
                base: self.base,
            };
            match which(from, &mut item.message, &mut Notes(order)) {
                Some(bucket) => order.assign(key, bucket),
                None => {
                    order.last = order.last.max(key.0);
                    order.grouped -= 1;
                }
            }
        }
    }

    /// makes room for so many groups, all without a message
    #[inline(always)]
    pub fn set_groups(&mut self, groups: usize) {
        let order = &mut *self.order;
        order.clear();
        (order.word, order.grouped) = (0, 0);
        if order.groups.len() < groups {
            order.groups.resize_with(groups, Kinds::default);
            order.nonempty.resize(groups.div_ceil(64), 0);
        }
    }

    /// the next message in order, after `sort`. it stays where it is, for `message_at` and
    /// `assign`
    #[inline(always)]
    pub fn next_key(&mut self) -> Option<Key> {
        let key = match self.plain {
            true => {
                let item = self.items.get(self.taken)?;
                key(self.first_key() + self.taken as u64, item)
            }
            false if self.taken < self.sorted => self.order.keys[self.taken],
            false => return None,
        };
        self.taken += 1;
        self.next = self.time(self.taken);
        Some(Key(key))
    }

    /// a message that was taken: the edge that brought it, its body, and itself, to be changed
    #[inline(always)]
    pub fn message_at(&mut self, place: Place) -> (InEdge, Option<Slot>, &mut M) {
        let item = &mut self.items[place.index()];
        (self.codes.edge(item.code), item.body, &mut item.message)
    }

    /// when a message that was taken comes
    #[inline(always)]
    pub(crate) fn time_of(&self, key: Key) -> Time {
        Time::from_ps(self.base + key.after())
    }

    #[inline(always)]
    pub fn delivery(&self, key: Key) -> Delivery<M> {
        self.items[key.place().index()].at(self.base, self.codes)
    }

    /// whether a group has messages now
    #[inline(always)]
    pub fn has_messages(&self, group: u32) -> bool {
        self.order.nonempty[group as usize / 64] >> (group % 64) & 1 != 0
    }

    /// the same of 64 groups, a bit each
    #[inline(always)]
    pub(crate) fn with_messages(&self, word: usize) -> u64 {
        self.order.nonempty[word]
    }

    /// puts a message that was taken in a group (`set_groups`), for `next_group` or `group`
    #[inline(always)]
    pub fn assign(&mut self, key: Key, bucket: Bucket) {
        self.order.assign(key, bucket);
        self.order.grouped += 1;
    }

    /// what is in a group by now, and is no longer after that
    #[inline(always)]
    pub fn group(&mut self, group: u32) -> Group<'_, M> {
        self.order.clear();
        let (word, bit) = (group as usize / 64, 1 << (group % 64));
        self.order.nonempty[word] &= !bit;
        self.open_group(group as usize)
    }

    /// the group that was given is dealt with
    #[inline(always)]
    pub fn clear_group(&mut self) {
        self.order.clear();
    }

    /// the next group that has messages, by number. none is to be left at the end of the visit
    #[inline(always)]
    pub fn next_group(&mut self) -> Option<(u32, Group<'_, M>)> {
        self.order.clear();
        if self.order.grouped == 0 {
            return None;
        }
        let Order { nonempty, word, .. } = &mut *self.order;
        while nonempty[*word] == 0 {
            *word += 1;
        }
        let group = *word * 64 + nonempty[*word].trailing_zeros() as usize;
        nonempty[*word] &= nonempty[*word] - 1;
        Some((group as u32, self.open_group(group)))
    }

    #[inline(always)]
    fn open_group(&mut self, group: usize) -> Group<'_, M> {
        let Order {
            groups,
            given,
            last,
            grouped,
            ..
        } = &mut *self.order;
        *given = group;
        let Kinds {
            kinds,
            notes,
            by_kind,
        } = &mut groups[group];
        let (mut left, mut count, mut size) = (*kinds, 0, 0);
        while left != 0 {
            let KeyList { keys, size: add } = &mut by_kind[left.trailing_zeros() as usize];
            if keys.len() > 1 {
                sort(keys);
            }
            count += keys.len();
            size += std::mem::take(add);
            *last = keys.last().map_or(0, |key| key.0).max(*last);
            left &= left - 1;
        }
        *grouped -= count + notes.len();
        if notes.len() > 1 {
            sort(notes);
        }
        Group {
            notes,
            by_kind,
            kinds: *kinds,
            count,
            size,
            items: self.items,
            base: self.base,
            codes: self.codes,
        }
    }

    /// a group without messages, for what a node has kept
    pub fn empty_group(&mut self) -> Group<'_, M> {
        Group {
            notes: &[],
            by_kind: &mut self.order.no_messages.by_kind,
            kinds: 0,
            count: 0,
            size: 0,
            items: self.items,
            base: self.base,
            codes: self.codes,
        }
    }

    /// nothing is left that is due
    pub(super) fn is_empty(&self) -> bool {
        let is_taken = self.taken == self.sorted && self.order.grouped == 0;
        is_taken && self.next_input() == Time::MAX
    }

    /// of the inputs and messages of the visit, once it is over: how many there are, and the time
    /// of the last
    #[inline(always)]
    pub(super) fn came(&self) -> (u64, u64) {
        if !self.is_empty() {
            return self.all();
        }
        let (inputs, input) = self.came;
        let count = self.items.len();
        let message = match count {
            0 => 0,
            _ if self.plain => self.items[count - 1].time(self.base),
            _ => self.base + (self.order.last >> 32),
        };
        (inputs + count as u64, input.max(message))
    }

    /// the same, if the node has broken a rule and left some
    #[cold]
    fn all(&self) -> (u64, u64) {
        let (taken, input) = self.came;
        let is_due = |input: &&(u64, I)| self.input < END && input.0 <= self.until;
        let left = self.inputs.iter().take_while(is_due).map(|(time, _)| *time);
        let messages = self.items.iter().map(|item| item.time(self.base));
        let last = messages.chain(left.clone()).fold(input, u64::max);
        (taken + (left.count() + self.items.len()) as u64, last)
    }

    /// adds all that is due to the checksum of the node at `place`, in order, before the node has
    /// got any
    #[inline(never)]
    pub(super) fn hash<B: Hash>(
        &mut self,
        checksums: &mut Checksums,
        place: usize,
        bodies: &Store<B>,
    ) where
        M: Hash,
        I: Hash,
    {
        self.sort();
        let places = (0..self.items.len()).filter_map(|nth| self.place(nth));
        let messages = places.map(|place| self.items[place].at(self.base, self.codes));
        let mut messages = messages.peekable();
        let is_due = |input: &&(u64, I)| self.input < END && input.0 <= self.until;
        for (time, input) in self.inputs.iter().take_while(is_due) {
            while let Some(item) = messages.next_if(|item| item.time.as_ps() < *time) {
                checksums.message(place, &item, bodies);
            }
            checksums.input(place, *time, input);
        }
        messages.for_each(|item| checksums.message(place, &item, bodies));
    }
}

/// of a message. `place`: its own, with `Inbox::first_key`
#[inline(always)]
fn key<M>(place: u64, item: &Item<M>) -> u64 {
    let rank = rank(item.time, item.code);
    (u64::from(item.time) << 32 | u64::from(rank)).wrapping_add(place)
}
