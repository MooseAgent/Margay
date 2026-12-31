//! what has come to a node and is due in a visit

use super::bounds::END;
use super::checksum::Checksums;
use super::node::InEdge;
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
    /// messages taken, and the time of the next in order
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
    /// a bit for each group that has a message and was not given yet, and the word to go on at
    nonempty: Vec<u64>,
    word: usize,
    /// the group given last, whose messages are still there. `usize::MAX`: none
    given: usize,
    /// messages in groups that are still to be given
    grouped: usize,
}

/// kinds of messages in a group
const KINDS: usize = 64;

struct Kinds {
    /// a bit for each kind that has a message
    kinds: u64,
    by_kind: [KeyList; KINDS],
}

impl Default for Kinds {
    fn default() -> Kinds {
        Kinds {
            kinds: 0,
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
    }

    /// puts each kind in order. returns the last key
    #[inline(always)]
    fn sort(&mut self) -> u64 {
        let last = ones(self.kinds).map(|kind| {
            let keys = &mut self.by_kind[kind].keys;
            if keys.len() > 1 {
                keys.sort_unstable();
            }
            keys.last().map_or(0, |key| key.0)
        });
        last.max().unwrap_or(0)
    }

    /// puts all kinds together in order, as the first of them
    #[inline(never)]
    fn merge(&mut self) {
        let first = self.kinds.trailing_zeros() as usize % KINDS;
        let (before, others) = self.by_kind.split_at_mut(first + 1);
        let KeyList { keys, size } = &mut before[first];
        for kind in ones(self.kinds & self.kinds.wrapping_sub(1)) {
            let other = &mut others[kind - first - 1];
            keys.append(&mut other.keys);
            *size += std::mem::take(&mut other.size);
        }
        keys.sort_unstable();
        self.kinds = 1 << first;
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
        let Kinds { kinds, by_kind } = &mut self.groups[group as usize];
        let list = &mut by_kind[kind as usize];
        if list.keys.is_empty() {
            *kinds |= 1 << kind;
            self.nonempty[group as usize / 64] |= 1 << (group % 64);
        }
        list.size += u64::from(size);
        list.keys.push(key);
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

/// the edge that brings a message. says which when asked, as few need it
#[derive(Clone, Copy)]
pub struct Origin {
    code: u32,
    codes: Codes,
}

impl Origin {
    #[inline(always)]
    pub fn edge(self) -> InEdge {
        self.codes.edge(self.code)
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

    #[inline(always)]
    pub fn place(self) -> Place {
        Place(u32::from(self.0 as u16))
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
        all.sort_unstable();
        self.kinds = 1 << first;
    }
}

/// the messages of all groups that a node has made with `Inbox::group_by`
pub struct Groups<'a, M> {
    groups: &'a mut [Kinds],
    nonempty: &'a mut [u64],
    items: &'a mut [Item<M>],
    base: u64,
    codes: Codes,
}

impl<M: Copy> Groups<'_, M> {
    /// the groups that have messages, by number
    pub fn nonempty(&self) -> impl Iterator<Item = u32> {
        let words = (0..).zip(self.nonempty.iter());
        words.flat_map(|(word, bits)| ones(*bits).map(move |bit| (word * 64 + bit) as u32))
    }

    /// `Group::kinds`
    #[inline(always)]
    pub fn kinds(&self, group: u32) -> u64 {
        self.groups[group as usize].kinds
    }

    /// what `Bucket::size` adds up to for one kind
    #[inline(always)]
    pub fn size(&self, group: u32, kind: usize) -> u64 {
        self.groups[group as usize].by_kind[kind].size
    }

    /// `Group::keys`
    #[inline(always)]
    pub fn keys(&self, group: u32, kind: usize) -> &[Key] {
        &self.groups[group as usize].by_kind[kind].keys
    }

    /// `Group::time`
    #[inline(always)]
    pub fn time(&self, key: Key) -> Time {
        Time::from_ps(self.base + key.after())
    }

    /// `Group::message`
    #[inline(always)]
    pub fn message(&self, place: Place) -> (&M, Option<Slot>) {
        let item = &self.items[place.index()];
        (&item.message, item.body)
    }

    /// `Group::from`
    #[inline(always)]
    pub fn from(&self, place: Place) -> InEdge {
        self.codes.edge(self.items[place.index()].code)
    }

    /// puts all kinds of a group together, for `rest`
    pub fn merge(&mut self, group: u32) {
        self.groups[group as usize].merge();
    }

    /// the messages of such a group from number `first` on
    #[inline(always)]
    pub fn rest(&mut self, group: u32, first: usize) -> SortedGroup<'_, M> {
        let Kinds { kinds, by_kind } = &self.groups[group as usize];
        let keys = &by_kind[kinds.trailing_zeros() as usize % KINDS].keys;
        SortedGroup {
            keys: keys.get(first..).unwrap_or_default(),
            items: self.items,
            base: self.base,
            codes: self.codes,
        }
    }

    /// all are dealt with
    pub fn clear(self) {
        for (word, bits) in (0..).zip(self.nonempty.iter_mut()) {
            for group in ones(std::mem::take(bits)).map(|bit| word * 64 + bit) {
                let group = &mut self.groups[group];
                for kind in ones(std::mem::take(&mut group.kinds)) {
                    let KeyList { keys, size } = &mut group.by_kind[kind];
                    keys.clear();
                    *size = 0;
                }
            }
        }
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

    /// the place of message `nth` among all that the node gets at that time, in any group
    #[inline(always)]
    pub(crate) fn rank(&self, nth: usize) -> u32 {
        self.keys[nth].0 as u32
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

    /// what `key` adds to the time of a message
    #[inline(always)]
    fn first_key(&self) -> u64 {
        (self.base << 32).wrapping_neg()
    }

    fn make_keys(&mut self) {
        let first = self.first_key();
        let Order { keys, places, .. } = &mut *self.order;
        keys.clear();
        let items = (0..).zip(self.items.iter());
        if self.items.len() <= PLACES {
            *places = PLACES as u64 - 1;
            keys.extend(items.map(|(place, item)| key(first + place, item)));
            keys.sort_unstable();
        } else {
            *places = u32::MAX.into();
            let after = |item: &Item<M>| (u64::from(item.time) << 32).wrapping_add(first);
            keys.extend(items.map(|(place, item)| after(item) | place));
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
            false if nth < self.items.len() => self.base + (self.order.keys[nth] >> 32),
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
        (nth < self.items.len()).then(|| match self.plain {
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
    /// all in order. `which` may change a message. it gets those over one edge as they were sent
    #[inline(always)]
    pub fn group_by(&mut self, groups: usize, mut which: impl FnMut(Origin, &mut M) -> Bucket) {
        let (first, codes) = (self.first_key(), self.codes);
        self.set_groups(groups);
        self.taken = self.items.len();
        let order = &mut *self.order;
        order.last = 0;
        for (place, item) in (0..).zip(self.items.iter_mut()) {
            let from = Origin {
                code: item.code,
                codes,
            };
            let bucket = which(from, &mut item.message);
            order.assign(Key(key(first + place, item)), bucket);
        }
        order.grouped = self.items.len();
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
            false if self.taken < self.items.len() => self.order.keys[self.taken],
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

    #[inline(always)]
    pub fn delivery(&self, key: Key) -> Delivery<M> {
        self.items[key.place().index()].at(self.base, self.codes)
    }

    /// whether a group has messages now
    #[inline(always)]
    pub fn has_messages(&self, group: u32) -> bool {
        self.order.nonempty[group as usize / 64] >> (group % 64) & 1 != 0
    }

    /// puts a message that was taken in a group (`set_groups`), for `next_group` or `group`
    #[inline(always)]
    pub fn assign(&mut self, key: Key, bucket: Bucket) {
        self.order.assign(key, bucket);
        self.order.grouped += 1;
    }

    /// all groups at once, each kind in order, after `group_by`. for a node that goes through them
    /// several times in a visit
    #[inline(always)]
    pub fn groups(&mut self) -> Groups<'_, M> {
        self.order.clear();
        let Order {
            groups,
            nonempty,
            last,
            grouped,
            ..
        } = &mut *self.order;
        *grouped = 0;
        for (word, bits) in (0..).zip(nonempty.iter()) {
            for group in ones(*bits).map(|bit| word * 64 + bit) {
                *last = groups[group].sort().max(*last);
            }
        }
        Groups {
            groups,
            nonempty,
            items: self.items,
            base: self.base,
            codes: self.codes,
        }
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
        let Kinds { kinds, by_kind } = &mut groups[group];
        let (mut left, mut count, mut size) = (*kinds, 0, 0);
        while left != 0 {
            let KeyList { keys, size: add } = &mut by_kind[left.trailing_zeros() as usize];
            if keys.len() > 1 {
                keys.sort_unstable();
            }
            count += keys.len();
            size += std::mem::take(add);
            *last = keys.last().map_or(0, |key| key.0).max(*last);
            left &= left - 1;
        }
        *grouped -= count;
        Group {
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
        self.order.clear();
        if self.order.groups.is_empty() {
            self.order.groups.push(Kinds::default());
        }
        Group {
            by_kind: &mut self.order.groups[0].by_kind,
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
        let is_taken = self.taken == self.items.len() && self.order.grouped == 0;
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
