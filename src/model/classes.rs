//! the traffic classes of a port, and sets of them

use crate::bits::ones;
use std::fmt;
use std::ops::RangeInclusive;

/// of a port at most, so that a word has a bit for each
pub(super) const CLASSES: usize = u32::BITS as usize;

/// a set of traffic classes
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Classes(u32);

impl Classes {
    pub const ALL: Classes = Classes(u32::MAX);

    /// panics if one is above 31, which no port has
    #[track_caller]
    pub const fn of(classes: &[u8]) -> Classes {
        let (mut bits, mut at) = (0, 0);
        while at < classes.len() {
            bits |= Classes::bit(classes[at]);
            at += 1;
        }
        Classes(bits)
    }

    /// as `of`
    #[track_caller]
    pub const fn range(classes: RangeInclusive<u8>) -> Classes {
        let (mut class, last) = (*classes.start(), *classes.end());
        let mut bits = 0;
        while class <= last {
            bits |= Classes::bit(class);
            class += 1;
        }
        Classes(bits)
    }

    #[track_caller]
    const fn bit(class: u8) -> u32 {
        assert!(
            (class as usize) < CLASSES,
            "the classes of a port are 0 to 31"
        );
        1 << class
    }

    #[inline(always)]
    pub const fn has(self, class: u8) -> bool {
        (class as usize) < CLASSES && self.0 >> class & 1 != 0
    }

    pub(super) const fn is_within(self, others: Classes) -> bool {
        self.0 & !others.0 == 0
    }

    /// one is in both
    pub(super) const fn meets(self, others: Classes) -> bool {
        self.0 & others.0 != 0
    }

    pub(super) const fn from_bits(bits: u32) -> Classes {
        Classes(bits)
    }

    #[inline(always)]
    pub(super) const fn bits(self) -> u32 {
        self.0
    }
}

impl fmt::Debug for Classes {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_set().entries(ones(self.0.into())).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_has_what_it_is_made_of() {
        const SOME: Classes = Classes::of(&[3, 31, 0, 3]);
        let has: Vec<u8> = (0..=u8::MAX).filter(|class| SOME.has(*class)).collect();
        assert_eq!(has, [0, 3, 31]);
        assert_eq!(format!("{SOME:?}"), "{0, 3, 31}");
        assert_eq!(Classes::range(1..=3), Classes::of(&[1, 2, 3]));
        assert_eq!(Classes::range(0..=31), Classes::ALL);
        assert_eq!(Classes::range(4..=3), Classes::default());
    }
}
