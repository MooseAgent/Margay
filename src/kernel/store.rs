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

    /// moves the bodies of messages for another thread to `memory`, in their order, and returns
    /// how many there are. each message still says that it has one
    pub(super) fn pack<M>(&mut self, items: &[Item<M>], memory: &mut [Option<B>]) -> usize {
        let first = self.free.len();
        // room for all, so that the loop has nothing to look at
        self.free.resize(first + items.len(), Slot(NonZeroU32::MAX));
        let bodies = &mut self.bodies[..];
        let to = self.free[first..].iter_mut().zip(memory);
        let slots = items.iter().filter_map(|item| item.body);
        let mut count = 0;
        for (slot, (free, to)) in slots.zip(to) {
            *free = slot;
            // none is there
            std::mem::swap(&mut bodies[Store::<B>::at(slot)].0, to);
            count += 1;
        }
        self.free.truncate(first + count);
        count
    }

    /// puts those of messages from another thread here, and leaves none in `packed`
    pub(super) fn unpack<M>(&mut self, items: &mut [Item<M>], packed: &mut [Option<B>]) {
        while self.free.len() < packed.len() {
            let slot = self.grow(None);
            self.free.push(slot);
        }
        let Store { bodies, free } = self;
        let left = free.len() - packed.len();
        let mut put = |item: &mut Item<M>, slot: Slot, body: &mut Option<B>| {
            item.body = Some(slot);
            std::mem::swap(&mut bodies[Store::<B>::at(slot)].0, body);
        };
        let packed = packed.iter_mut().zip(&free[left..]);
        if items.len() == packed.len() {
            let items = items.iter_mut().zip(packed);
            items.for_each(|(item, (body, slot))| put(item, *slot, body));
        } else {
            let items = items.iter_mut().filter(|item| item.body.is_some());
            (items.zip(packed)).for_each(|(item, (body, slot))| put(item, *slot, body));
        }
        free.truncate(left);
    }

    /// bodies here
    pub fn len(&self) -> usize {
        self.bodies.len() - self.free.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
