//! where the bodies of messages are while the messages move

use super::inbox::{Inbox, Item};
use std::num::NonZeroU32;

/// a body in the store of the thread that has its message
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Slot(NonZeroU32);

/// the slot given back last is the next to be taken: it is still in the cache
#[derive(Clone)]
pub struct Store<B> {
    bodies: Vec<Place<B>>,
    free: Vec<Slot>,
}

/// a body, or none any more. one of up to 32 bytes is in one line of the cache
#[derive(Clone)]
#[repr(align(32))]
struct Place<B>(Option<B>);

impl<B> Default for Store<B> {
    fn default() -> Store<B> {
        Store {
            bodies: Vec::new(),
            free: Vec::new(),
        }
    }
}

impl<B> Store<B> {
    #[inline(always)]
    fn at(slot: Slot) -> usize {
        slot.0.get() as usize - 1
    }

    #[inline(always)]
    pub fn put(&mut self, body: B) -> Slot {
        match self.free.pop() {
            Some(slot) => {
                let before = self.bodies[Store::<B>::at(slot)].0.replace(body);
                // none was there, and to drop it would be to wait for it
                std::mem::forget(before);
                slot
            }
            None => self.grow(Some(body)),
        }
    }

    #[cold]
    fn grow(&mut self, body: Option<B>) -> Slot {
        self.bodies.push(Place(body));
        let count = u32::try_from(self.bodies.len())
            .ok()
            .and_then(NonZeroU32::new);
        Slot(count.expect("fewer than 2^32 messages have a body"))
    }

    /// each body once
    #[inline(always)]
    pub fn take(&mut self, slot: Slot) -> B {
        let place = &mut self.bodies[Store::<B>::at(slot)].0;
        assert!(place.is_some(), "a body is taken once");
        self.free.push(slot);
        match place.take() {
            Some(body) => body,
            None => unreachable!("it is there"),
        }
    }

    #[inline(always)]
    pub fn get(&self, slot: Slot) -> &B {
        let body = self.bodies[Store::<B>::at(slot)].0.as_ref();
        body.expect("a body is there until it is taken")
    }

    #[inline(always)]
    pub fn get_mut(&mut self, slot: Slot) -> &mut B {
        let body = self.bodies[Store::<B>::at(slot)].0.as_mut();
        body.expect("a body is there until it is taken")
    }

    /// looks at the bodies of all messages of a visit, which a node is to take one by one. in a
    /// large network they are out of the cache by then, and come from memory all at once so
    #[inline(always)]
    pub fn fetch<M: Copy, I>(&self, inbox: &Inbox<M, I>) {
        let is_there = |slot: &Slot| self.bodies[Store::<B>::at(*slot)].0.is_some();
        std::hint::black_box(inbox.bodies().filter(is_there).count());
    }

    /// takes out the bodies of messages for another domain, in their order. each message still
    /// says that it has one
    pub(super) fn pack<M>(&mut self, items: &[Item<M>], packed: &mut Vec<B>) {
        let Store { bodies, free } = self;
        let mut take = |slot| {
            let body = bodies[Store::<B>::at(slot)].0.take();
            body.expect("a body is taken once")
        };
        if items.iter().all(|item| item.body.is_some()) {
            // the usual case, without a look at the memory that is left for each
            let slot = |item: &Item<M>| item.body.expect("each has one");
            free.extend(items.iter().map(slot));
            packed.extend(items.iter().map(|item| take(slot(item))));
        } else {
            let slots = items.iter().filter_map(|item| item.body);
            slots.for_each(|slot| {
                free.push(slot);
                packed.push(take(slot));
            });
        }
    }

    /// puts those of messages from another domain here
    pub(super) fn unpack<'a, M: 'a>(
        &mut self,
        items: impl Iterator<Item = &'a mut Item<M>>,
        packed: &mut Vec<B>,
    ) {
        while self.free.len() < packed.len() {
            let slot = self.grow(None);
            self.free.push(slot);
        }
        let left = self.free.len() - packed.len();
        let slots = items.filter_map(|item| item.body.as_mut());
        let bodies = packed.drain(..).zip(&self.free[left..]);
        for (slot, (body, free)) in slots.zip(bodies) {
            *slot = *free;
            // none was there
            std::mem::forget(self.bodies[Store::<B>::at(*free)].0.replace(body));
        }
        self.free.truncate(left);
    }

    /// bodies here
    pub fn len(&self) -> usize {
        self.bodies.len() - self.free.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
