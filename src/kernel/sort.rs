//! puts keys in order. what a sorting network compares depends on how many there are and not on
//! what they are, so for few keys there is no branch for a processor to predict

/// that a network is kept for
const MOST: usize = 32;

/// for so many keys, which two are put in order, one pair after the other, and how many pairs:
/// merge exchange of Batcher (AFIPS 1968), as in Knuth, The Art of Computer Programming, vol. 3,
/// 5.2.2, algorithm M
const fn pairs(keys: usize) -> ([(usize, usize); 192], usize) {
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
    (pairs, count)
}

/// of these, 8 from `from` on. the others: none
const fn eight(keys: usize, from: usize) -> [(usize, usize); 8] {
    let (pairs, count) = pairs(keys);
    let (mut eight, mut nth) = ([(0, 0); 8], 0);
    while nth < 8 && from + nth < count {
        eight[nth] = pairs[from + nth];
        nth += 1;
    }
    eight
}

#[inline(always)]
fn exchange<K: Copy + Ord, const N: usize, const FROM: usize>(keys: &mut [K; N]) {
    for (a, b) in const { eight(N, FROM) } {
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
    // in registers
    let mut sorted = *keys;
    macro_rules! from {
        ($($pair:literal)*) => { $(exchange::<K, N, $pair>(&mut sorted);)* };
    }
    from!(0 8 16 24 32 40 48 56 64 72 80 88 96 104 112 120 128 136 144 152 160 168 176 184);
    *keys = sorted;
}

/// the same with `last` in place of the keys that are not there
#[inline(always)]
fn padded<K: Copy + Ord, const N: usize>(keys: &mut [K], last: K) {
    let mut all = [last; N];
    all[..keys.len()].copy_from_slice(keys);
    network::<K, N>(&mut all);
    keys.copy_from_slice(&all[..keys.len()]);
}

/// as `sort_unstable`. no key is more than `last`
#[inline(never)]
pub(super) fn sort<K: Copy + Ord>(keys: &mut [K], last: K) {
    match keys.len() {
        0 | 1 => {}
        2 => network::<K, 2>(keys),
        3 => network::<K, 3>(keys),
        4 => network::<K, 4>(keys),
        5 => network::<K, 5>(keys),
        6 => network::<K, 6>(keys),
        7 => network::<K, 7>(keys),
        8 => network::<K, 8>(keys),
        9 => network::<K, 9>(keys),
        10 => network::<K, 10>(keys),
        11 => network::<K, 11>(keys),
        12 => network::<K, 12>(keys),
        13 => network::<K, 13>(keys),
        14 => network::<K, 14>(keys),
        15 => network::<K, 15>(keys),
        16 => network::<K, 16>(keys),
        17..=18 => padded::<K, 18>(keys, last),
        19..=20 => padded::<K, 20>(keys, last),
        21..=22 => padded::<K, 22>(keys, last),
        23..=24 => padded::<K, 24>(keys, last),
        25..=26 => padded::<K, 26>(keys, last),
        27..=28 => padded::<K, 28>(keys, last),
        29..=30 => padded::<K, 30>(keys, last),
        31..=32 => padded::<K, 32>(keys, last),
        _ => keys.sort_unstable(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a network that puts every list of zeros and ones in order does so for any keys (Knuth,
    /// 5.3.4, theorem Z)
    #[test]
    fn zeros_and_ones_come_in_order() {
        for length in 0..=20 {
            for bits in 0..1_u32 << length {
                let mut keys: Vec<u32> = (0..length).map(|key| bits >> key & 1).collect();
                sort(&mut keys, !0);
                assert!(keys.is_sorted(), "{length} keys, {bits:b}");
                assert_eq!(keys.iter().sum::<u32>(), bits.count_ones());
            }
        }
    }

    #[test]
    fn more_keys_come_in_order() {
        for length in MOST as u64..100 {
            let mut keys: Vec<u64> = (0..length).map(|key| key * 7_919 % 101).collect();
            sort(&mut keys, !0);
            assert!(keys.is_sorted(), "{length} keys");
        }
    }
}
