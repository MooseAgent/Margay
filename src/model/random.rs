//! random numbers that repeat: a stream is a function of seed, node and purpose

/// splitmix64
#[derive(Clone, Debug)]
pub struct Random(u64);

impl Random {
    /// the stream of `purpose` at `node` in the run of `seed`
    pub fn new(seed: u64, node: u32, purpose: u32) -> Random {
        let mut stream = Random(seed);
        stream.0 = stream.next() ^ (u64::from(node) << 32 | u64::from(purpose));
        stream.0 = stream.next();
        stream
    }

    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        mix(self.0)
    }

    /// another stream, by where this one is. this one goes on as if nothing had asked
    pub(super) fn fork(&self) -> Random {
        Random(mix(!self.0))
    }

    /// uniform in `0..below`, short of it by at most `below` in 2^64
    pub fn below(&mut self, below: u64) -> u64 {
        ((u128::from(self.next()) * u128::from(below)) >> 64) as u64
    }
}

fn mix(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}
