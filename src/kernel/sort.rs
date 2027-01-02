//! puts keys in order. a sorting network does it for up to 32: what that compares depends on how
//! many keys there are and not on what they are, so there is no branch to predict

/// for so many keys, which two are put in order, one pair after the other, and then (0, 0): merge
/// exchange (Batcher, AFIPS 1968) as Knuth has it, The Art of Computer Programming, vol. 3, 5.2.2,
/// algorithm M
const fn pairs(keys: usize) -> [(usize, usize); 192] {
    let (mut pairs, mut count) = ([(0, 0); 192], 0);
    let top = keys.next_power_of_two() / 2;
    let mut p = top;
    while p > 0 {
        let (mut q, mut r, mut d) = (top, 0, p);
        loop {
            let mut i = 0;
            while i + d < keys {
                if i & p == r {
                    pairs[count] = (i, i + d);
                    count += 1;
                }
                i += 1;
            }
            if q == p {
                break;
            }
            (d, q, r) = (q - p, q / 2, p);
        }
        p /= 2;
    }
    pairs
}

/// 8 of the pairs: the compiler does not unroll a loop over many more
#[inline(always)]
fn exchange<K: Copy + Ord, const N: usize, const FROM: usize>(keys: &mut [K; N]) {
    for nth in FROM..FROM + 8 {
        let (a, b) = const { &pairs(N) }[nth];
        if a < b {
            let (x, y) = (keys[a], keys[b]);
            (keys[a], keys[b]) = (x.min(y), x.max(y));
        }
    }
}

#[inline(always)]
fn network<K: Copy + Ord, const N: usize>(keys: &mut [K]) {
    let Ok(keys) = <&mut [K; N]>::try_from(keys) else {
        return;
    };
    // a copy is in registers
    let mut sorted = *keys;
    macro_rules! exchange_from {
        ($($from:literal)*) => { $(exchange::<K, N, $from>(&mut sorted);)* };
    }
    exchange_from!(0 8 16 24 32 40 48 56 64 72 80 88 96 104 112 120 128 136 144 152 160 168 176 184);
    *keys = sorted;
}

/// as `sort_unstable`
#[inline(never)]
pub(super) fn sort<K: Copy + Ord>(keys: &mut [K]) {
    macro_rules! by_length {
        ($($length:literal)*) => {
            match keys.len() {
                0 | 1 => {}
                $($length => network::<K, $length>(keys),)*
                _ => keys.sort_unstable(),
            }
        };
    }
    by_length!(2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Random;

    /// a network that puts every list of zeros and ones in order does so for any keys (Knuth,
    /// 5.3.4, theorem Z)
    #[test]
    fn zeros_come_before_ones() {
        for length in 0..=16 {
            for bits in 0..1_u32 << length {
                let mut keys: Vec<u32> = (0..length).map(|key| bits >> key & 1).collect();
                sort(&mut keys);
                let zeros = (length - bits.count_ones()) as usize;
                assert_eq!(keys.iter().take_while(|key| **key == 0).count(), zeros);
                assert!(keys[zeros..].iter().all(|key| *key == 1));
            }
        }
    }

    /// with few values, so that some are equal, and with many
    #[test]
    fn keys_are_in_the_order_of_the_standard_library() {
        let mut random = Random::new(1, 0, 0);
        for length in (0..100).flat_map(|length| [length; 50]) {
            let values = 1 << random.below(40);
            let mut keys: Vec<u64> = (0..length).map(|_| random.below(values)).collect();
            let mut sorted = keys.clone();
            sorted.sort_unstable();
            sort(&mut keys);
            assert_eq!(keys, sorted);
        }
    }
}
