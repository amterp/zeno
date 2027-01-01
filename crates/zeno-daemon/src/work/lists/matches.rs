//! Which items of a list hold its filter, one bit each, so that ten million lines take 3 MB.

const BITS: usize = u64::BITS as usize;

#[derive(Debug, Clone, Default)]
pub(super) struct Matches {
    words: Vec<u64>,
    /// How many items before each word hold it.
    before: Vec<usize>,
    /// How many items were looked at.
    known: usize,
}

impl Matches {
    pub(super) fn known(&self) -> usize {
        self.known
    }

    pub(super) fn push(&mut self, holds: bool) {
        if self.known.is_multiple_of(BITS) {
            self.before.push(self.count());
            self.words.push(0);
        }
        if holds && let Some(word) = self.words.last_mut() {
            *word |= 1 << (self.known % BITS);
        }
        self.known += 1;
    }

    /// Adds items that do not hold it until `known` were looked at.
    pub(super) fn skip_to(&mut self, known: usize) {
        while self.known < known && !self.known.is_multiple_of(BITS) {
            self.push(false);
        }
        if self.known < known {
            let count = self.count();
            let words = known.div_ceil(BITS);
            self.before.resize(words, count);
            self.words.resize(words, 0);
            self.known = known;
        }
    }

    /// The items that hold what `other` looks for as well.
    pub(super) fn and(&self, other: &Matches) -> Matches {
        let mut both = Matches { known: self.known.min(other.known), ..Matches::default() };
        for (word, other) in self.words.iter().zip(&other.words) {
            both.before.push(both.count());
            both.words.push(word & other);
        }
        both
    }

    /// Forgets the items from `known` on.
    pub(super) fn truncate(&mut self, known: usize) {
        if known >= self.known {
            return;
        }
        self.known = known;
        self.words.truncate(known.div_ceil(BITS));
        self.before.truncate(known.div_ceil(BITS));
        if let Some(word) = self.words.last_mut().filter(|_| !known.is_multiple_of(BITS)) {
            *word &= (1 << (known % BITS)) - 1;
        }
    }

    /// How many items hold it.
    pub(super) fn count(&self) -> usize {
        self.before.last().map_or(0, |before| before + ones(self.words[self.words.len() - 1]))
    }

    pub(super) fn holds(&self, item: usize) -> bool {
        item < self.known && self.words[item / BITS] >> (item % BITS) & 1 == 1
    }

    /// How many items before this one hold it.
    pub(super) fn before(&self, item: usize) -> usize {
        if item >= self.known {
            return self.count();
        }
        let earlier = (1 << (item % BITS)) - 1;
        self.before[item / BITS] + ones(self.words[item / BITS] & earlier)
    }

    /// The items that hold it, from the one that `skipped` of them come before.
    pub(super) fn from(&self, skipped: usize) -> impl Iterator<Item = usize> {
        let word = self.before.partition_point(|before| *before <= skipped).saturating_sub(1);
        let within = skipped - self.before.get(word).copied().unwrap_or(0);
        let words = self.words.iter().enumerate().skip(word);
        words.flat_map(|(at, word)| bits(*word).map(move |bit| at * BITS + bit)).skip(within)
    }

    pub(super) fn size_bytes(&self) -> usize {
        self.words.len() * 2 * size_of::<u64>()
    }
}

fn ones(word: u64) -> usize {
    word.count_ones() as usize
}

fn bits(mut word: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        let bit = (word != 0).then(|| word.trailing_zeros() as usize)?;
        word &= word - 1;
        Some(bit)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_are_the_items_that_hold_both() {
        let made = |items: &[usize], known| {
            let mut matches = Matches::default();
            for item in items {
                matches.skip_to(*item);
                matches.push(true);
            }
            matches.skip_to(known);
            matches
        };
        let both = made(&[1, 64, 70, 200], 300).and(&made(&[1, 2, 70, 130], 140));
        assert_eq!((both.known(), both.count()), (140, 2));
        assert_eq!(both.from(0).collect::<Vec<_>>(), [1, 70]);
        assert_eq!((both.before(70), both.holds(200)), (1, false));
    }

    #[test]
    fn it_counts_and_finds_what_a_plain_list_of_positions_does() {
        let mut matches = Matches::default();
        let mut plain = Vec::new();
        for item in [0, 1, 63, 64, 130, 131, 500, 1000] {
            matches.skip_to(item);
            matches.push(true);
            plain.push(item);
        }
        matches.skip_to(1500);
        for cut in [1500, 1001, 1000, 192, 131, 128, 64, 1, 0] {
            matches.truncate(cut);
            plain.retain(|item| *item < cut);
            assert_eq!((matches.known(), matches.count()), (cut, plain.len()));
            for skipped in 0..=plain.len() {
                assert_eq!(matches.from(skipped).collect::<Vec<_>>(), plain[skipped..]);
            }
            for item in 0..1600 {
                assert_eq!(matches.holds(item), plain.contains(&item), "{item} of {cut}");
                let before = plain.iter().filter(|held| **held < item).count();
                assert_eq!(matches.before(item), before, "{item} of {cut}");
            }
        }
        matches.push(true);
        assert_eq!(matches.from(0).collect::<Vec<_>>(), [0], "it can be filled again");
    }
}
