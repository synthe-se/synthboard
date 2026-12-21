//! How much a string of letters looks like a word, listed or not. `daronne` does and
//! `congrdgtion` does not, which is what tells slang and names from typing slips.

/// The base letters, and one symbol for a word's edges and any other letter.
const SYMBOLS: usize = 27;
const EDGE: usize = 0;

/// The likelihood of each letter after the two before it, learned from a word list.
#[derive(Debug, Clone)]
pub(crate) struct Spelling {
    /// Natural logs, by the last two symbols then the next one.
    logs: Vec<f32>,
}

fn symbol(letter: char) -> usize {
    if letter.is_ascii_lowercase() { letter as usize - 'a' as usize + 1 } else { EDGE }
}

/// Each letter of a word as its row, the two symbols before it, and its symbol. The
/// end of the word counts as a last letter.
fn steps(keys: impl IntoIterator<Item = char>) -> impl Iterator<Item = (usize, usize)> {
    keys.into_iter().map(symbol).chain([EDGE]).scan((EDGE, EDGE), |(first, second), next| {
        let row = *first * SYMBOLS + *second;
        (*first, *second) = (*second, next);
        Some((row, next))
    })
}

/// Mixes counts with what a shorter context expects, by Witten and Bell's rule: a
/// context counts for less the more kinds of letters followed it.
fn smoothed(counts: &[f32], expected: impl Fn(usize) -> f32) -> impl Iterator<Item = f32> {
    let total: f32 = counts.iter().sum();
    let kinds = counts.iter().filter(|count| **count > 0.0).count().max(1) as f32;
    counts.iter().enumerate().map(move |(next, count)| (count + kinds * expected(next)) / (total + kinds))
}

impl Spelling {
    /// Learns from the keys of listed words, each counting once: a new word is made
    /// like the many words there are, not like the few used most.
    pub(crate) fn learn(words: impl IntoIterator<Item = Vec<char>>) -> Self {
        let mut triples = vec![0.0_f32; SYMBOLS * SYMBOLS * SYMBOLS];
        for (row, next) in words.into_iter().flat_map(steps) {
            if let Some(count) = triples.get_mut(row * SYMBOLS + next) {
                *count += 1.0;
            }
        }
        let mut pairs = vec![0.0_f32; SYMBOLS * SYMBOLS];
        let mut singles = vec![0.0_f32; SYMBOLS];
        for (index, count) in triples.iter().enumerate() {
            if let Some(pair) = pairs.get_mut(index % (SYMBOLS * SYMBOLS)) {
                *pair += count;
            }
            if let Some(single) = singles.get_mut(index % SYMBOLS) {
                *single += count;
            }
        }
        let of = |table: &[f32], index: usize| table.get(index).copied().unwrap_or(0.0);
        let singles: Vec<f32> = smoothed(&singles, |_| 1.0 / SYMBOLS as f32).collect();
        let pairs: Vec<f32> = pairs.chunks(SYMBOLS).flat_map(|counts| smoothed(counts, |next| of(&singles, next))).collect();
        let logs = triples
            .chunks(SYMBOLS)
            .enumerate()
            .flat_map(|(row, counts)| smoothed(counts, |next| of(&pairs, row % SYMBOLS * SYMBOLS + next)).collect::<Vec<_>>())
            .map(f32::ln)
            .collect();
        Self { logs }
    }

    /// The natural log of how likely these keys are, among all the words one could write.
    pub(crate) fn likelihood(&self, keys: impl IntoIterator<Item = char>) -> f32 {
        steps(keys).filter_map(|(row, next)| self.logs.get(row * SYMBOLS + next)).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn learned() -> Spelling {
        Spelling::learn(["marron", "baronne", "colonne", "canard", "donner", "daron"].map(|word| word.chars().collect()))
    }

    #[test]
    fn a_new_word_made_like_the_others_is_likelier_than_a_slip() {
        let spelling = learned();
        assert!(spelling.likelihood("daronne".chars()) > spelling.likelihood("darnone".chars()));
        assert!(spelling.likelihood("daronne".chars()) > spelling.likelihood("dqronne".chars()));
    }

    #[test]
    fn what_follows_two_letters_adds_up_to_one() {
        for counts in learned().logs.chunks(SYMBOLS) {
            let total: f32 = counts.iter().map(|log| log.exp()).sum();
            assert!((total - 1.0).abs() < 1e-3, "{total}");
        }
    }

    #[test]
    fn nothing_learned_leaves_every_letter_as_likely() {
        let spelling = Spelling::learn([]);
        let each = -(SYMBOLS as f32).ln();
        assert!((spelling.likelihood("ab".chars()) - 3.0 * each).abs() < 1e-3);
        assert!((spelling.likelihood("é日".chars()) - 3.0 * each).abs() < 1e-3);
    }

    /// Worked by hand: a seen letter keeps half its count's share at each length.
    #[test]
    fn a_seen_and_an_unseen_word_have_the_likelihood_the_rule_gives() {
        let spelling = Spelling::learn([vec!['a', 'b']]);
        assert!((spelling.likelihood("ab".chars()) - 3.0 * 0.796_296_f32.ln()).abs() < 1e-3);
        let unseen = 0.046_296_3_f32.ln() + 2.0 * 0.092_592_6_f32.ln();
        assert!((spelling.likelihood("ba".chars()) - unseen).abs() < 1e-3);
    }
}
