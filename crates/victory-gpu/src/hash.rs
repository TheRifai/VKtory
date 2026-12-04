//! A fast hash for tables asked at every draw. Their keys are addresses and the words of descriptions, nothing anybody
//! chooses to make them collide.

/// One wide multiplication for each 8 bytes.
#[derive(Default)]
pub(crate) struct Fast(u64);

pub(crate) type Map<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<Fast>>;

impl std::hash::Hasher for Fast {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write_u64(&mut self, n: u64) {
        let p = u128::from(self.0 ^ n ^ 0x2d35_8dcc_aa6c_78a5) * 0x8bb8_4b93_962e_acc9;
        self.0 = p as u64 ^ (p >> 64) as u64;
    }
    fn write_u32(&mut self, n: u32) {
        self.write_u64(u64::from(n));
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        words.iter().for_each(|w| self.write_u64(u64::from_le_bytes(*w)));
        if !rest.is_empty() {
            let mut last = [0; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.write_u64(u64::from_le_bytes(last));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::hash::{BuildHasher, BuildHasherDefault};

    /// Neighbouring slots and descriptions that differ in one word fall apart in the bits a table uses: the low ones choose
    /// the place, the top seven are compared there.
    #[test]
    fn keys_close_to_each_other_spread() {
        let of = BuildHasherDefault::<super::Fast>::new();
        let spread = |hashes: Vec<u64>| {
            let places: std::collections::HashSet<u64> = hashes.iter().map(|h| h & 0xFFFF).collect();
            let tops: std::collections::HashSet<u64> = hashes.iter().map(|h| h >> 57).collect();
            // (4,096 thrown at random into 65,536 places hit some 3,970 of them.)
            assert!(places.len() > 3800 && tops.len() == 128, "{} places, {} tops", places.len(), tops.len());
        };
        spread((0..4096u64).map(|i| of.hash_one(0x7_de00_0000 + i * 32)).collect());
        spread((0..4096u32).map(|i| of.hash_one((false, [i / 14; 14], std::array::from_fn::<u32, 14, _>(|k| u32::from(k == i as usize % 14))))).collect());
    }
}
