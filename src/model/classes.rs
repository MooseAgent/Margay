//! the traffic classes of a port, and sets of them

use crate::bits::ones;
use std::fmt;
use std::ops::{BitAnd, BitOr, RangeInclusive};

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

    /// the least first
    pub fn iter(self) -> impl Iterator<Item = u8> {
        ones(self.0.into()).map(|class| class as u8)
    }

    pub(super) const fn from_bits(bits: u32) -> Classes {
        Classes(bits)
    }

    #[inline(always)]
    pub(super) const fn bits(self) -> u32 {
        self.0
    }
}

/// those in one of both or in both
impl BitOr for Classes {
    type Output = Classes;

    fn bitor(self, other: Classes) -> Classes {
        Classes(self.0 | other.0)
    }
}

/// those in both
impl BitAnd for Classes {
    type Output = Classes;

    fn bitand(self, other: Classes) -> Classes {
        Classes(self.0 & other.0)
    }
}

impl fmt::Debug for Classes {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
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
        assert_eq!(SOME.iter().collect::<Vec<_>>(), has);
        assert_eq!(format!("{SOME:?}"), "{0, 3, 31}");
        let other = Classes::of(&[3, 4]);
        assert_eq!(SOME | other, Classes::of(&[0, 3, 4, 31]));
        assert_eq!(SOME & other, Classes::of(&[3]));
        assert_eq!(Classes::range(1..=3), Classes::of(&[1, 2, 3]));
        assert_eq!(Classes::range(0..=31), Classes::ALL);
        assert_eq!(
            Classes::range(RangeInclusive::new(4, 3)),
            Classes::default()
        );
    }
}
