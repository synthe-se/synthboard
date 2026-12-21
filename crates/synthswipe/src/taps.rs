//! Correction of tapped words. Each tap counts for every key near it, weighted
//! by its real distance, so `yhan` finds `than` on any layout where `y` and `t`
//! are neighbours, with no table of neighbouring letters.

use crate::geometry::{Point, distance};
use crate::layout::Layout;
use crate::lexicon::{APOSTROPHE, Entry, Lexicon, WalkLimits, spelled_keys};
use crate::shark2::better;

/// How far from a key a tap can still count for it, in key pitches.
const REACH_KEYS: f32 = 1.6;
/// Spread of a tap around its key, in key pitches.
const SIGMA_KEYS: f32 = 0.6;
/// The total spatial cost beyond which a word is not considered.
const MAX_COST: f32 = 7.0;
/// Cost of each letter a word continues past the taps: a word finished by the taps
/// outranks a longer one of the same cost. Tuned by hand.
const COMPLETION_PENALTY: f32 = 0.35;
/// Trie nodes one correction may visit, which bounds a tap's cost on a short
/// prefix. Tuned by hand: well above what a word of a few letters needs.
const NODE_BUDGET: usize = 30_000;
/// The most a finished word may cost to be replaced: one slip and a loose hand, or
/// about three neighbouring keys. Past that the taps say little of any word.
const MAX_REPAIR_COST: f32 = 5.0;
/// Costs of slips, each the log of how often one is made, a nat being 0.32 here: the
/// engine's weight of 0.02 times the 16 points that a nat takes in a word list. The
/// rates are estimates, not counts: the traces hold gestures, and no tap.
/// A letter left out or two swapped: one letter in 200, so 5.3 nats.
const SLIP_COST: f32 = 1.7;
/// A letter added or tapped out of reach of its key: as rare, and it might have been any
/// of 26, so 3.3 nats more. This is what keeps an unlisted word from passing for a slip.
const STRAY_COST: f32 = 2.75;
/// A double letter tapped once, or a letter tapped twice: one in 40.
const DOUBLE_COST: f32 = 1.2;
/// An apostrophe left out, as in `cest`: people skip it one time in ten.
const APOSTROPHE_COST: f32 = 0.7;
/// Cost of turning plain letters into a name: a name is typed with care, and the
/// lists hold thousands that nobody means.
const NAME_COST: f32 = 1.5;
/// Letters past which nothing is corrected: no listed word people type is longer, and
/// a held key must not make every tap slower.
const LONGEST: usize = 32;

/// A word proposed for some taps.
#[derive(Debug, Clone, PartialEq)]
pub struct Correction<'lexicon> {
    /// The word as written.
    pub surface: &'lexicon str,
    /// Higher is better. Only comparable within one call.
    pub score: f32,
}

/// The cost of each letter of the alphabet for each tap.
struct TapCosts<'a> {
    layout: &'a Layout,
    taps: &'a [Point],
    by_letter: Vec<f32>,
    columns: usize,
}

impl<'a> TapCosts<'a> {
    fn new(layout: &'a Layout, lexicon: &Lexicon, taps: &'a [Point]) -> Self {
        let alphabet = lexicon.alphabet();
        let by_letter = taps
            .iter()
            .flat_map(|&tap| alphabet.iter().map(move |&letter| spatial_cost(layout, tap, letter).unwrap_or(f32::INFINITY)))
            .collect();
        Self { layout, taps, by_letter, columns: alphabet.len().max(1) }
    }

    fn of_id(&self, letter: u16, tap: usize) -> Option<f32> {
        self.by_letter.get(tap * self.columns + usize::from(letter)).copied().filter(|cost| cost.is_finite())
    }

    /// What this tap costs as that letter. Out of reach, it is a stray one.
    fn of(&self, letter: char, tap: usize) -> f32 {
        self.taps.get(tap).and_then(|&tap| spatial_cost(self.layout, tap, letter)).unwrap_or(STRAY_COST).min(STRAY_COST)
    }
}

fn spatial_cost(layout: &Layout, tap: Point, letter: char) -> Option<f32> {
    let gap = distance(tap, layout.center(letter)?) / layout.pitch();
    (gap <= REACH_KEYS).then(|| gap * gap / (2.0 * SIGMA_KEYS * SIGMA_KEYS))
}

/// Finds the words the taps may mean or begin, best first and each once. `weight`
/// turns a word's lexicon weight and `context` its sentence affinity into log scores.
#[must_use]
pub fn correct<'lexicon>(
    layout: &Layout,
    lexicon: &'lexicon Lexicon,
    taps: &[Point],
    weight: f32,
    top_k: usize,
    context: impl Fn(&str) -> f32,
) -> Vec<Correction<'lexicon>> {
    if taps.len() > LONGEST {
        return Vec::new();
    }
    let costs = TapCosts::new(layout, lexicon, taps);
    let limits = WalkLimits { max_cost: MAX_COST, budget: NODE_BUDGET, slip: None };
    let mut found: Vec<Correction<'lexicon>> = Vec::new();
    lexicon.along_taps(|letter, tap| costs.of_id(letter, tap), taps.len(), &limits, |entry, spent, extra| {
        let penalty = COMPLETION_PENALTY * f32::from(extra);
        found.push(Correction { surface: entry.surface, score: weight * entry.weight + context(entry.surface) - spent - penalty });
    });
    found.sort_unstable_by(|a, b| better((a.score, a.surface), (b.score, b.surface)));
    // Several paths can reach a word, and only its best one counts.
    let mut best: Vec<Correction<'lexicon>> = Vec::new();
    for next in found {
        if best.len() >= top_k {
            break;
        }
        if best.iter().all(|kept| kept.surface != next.surface) {
            best.push(next);
        }
    }
    best
}

/// Finds the words that finished taps may have been meant to spell, best first and
/// each once, with one letter missing, added, swapped or far off at most. The score
/// is how much likelier each is than `typed`, the letters under the taps, being the
/// word meant: above 0 it is the better reading. A `typed` the list lacks is judged by
/// how much it looks like a word. Only words listed in a language count: the rest of a
/// word list is too rare to be written in place of what someone typed.
#[must_use]
pub fn repair<'lexicon>(
    layout: &Layout,
    lexicon: &'lexicon Lexicon,
    typed: &str,
    taps: &[Point],
    weight: f32,
    context: impl Fn(&str) -> f32,
) -> Vec<Correction<'lexicon>> {
    if taps.len() > LONGEST {
        return Vec::new();
    }
    let costs = TapCosts::new(layout, lexicon, taps);
    let limits = WalkLimits { max_cost: MAX_REPAIR_COST, budget: NODE_BUDGET, slip: Some(SLIP_COST) };
    let mut reached: Vec<Entry<'lexicon>> = Vec::new();
    lexicon.along_taps(|letter, tap| costs.of_id(letter, tap), taps.len(), &limits, |entry, _, _| {
        if entry.languages != 0 {
            reached.push(entry);
        }
    });
    reached.sort_unstable_by(|a, b| a.surface.cmp(b.surface));
    reached.dedup_by(|a, b| a.surface == b.surface);
    let listed = lexicon.weight(typed);
    let Some(typed_weight) = lexicon.unlisted_weight(typed).map(|unlisted| if listed > 0.0 { listed } else { unlisted }) else {
        return Vec::new();
    };
    let as_typed = weight * typed_weight - spelling_cost(&spelled_keys(typed), taps.len(), &costs);
    let plain = !typed.chars().any(char::is_uppercase);
    // An accent takes a long press, so it is meant.
    let accents: Vec<char> = typed.to_lowercase().chars().filter(|letter| !letter.is_ascii()).collect();
    let mut found: Vec<Correction<'lexicon>> = reached
        .into_iter()
        .filter(|entry| accents.iter().all(|&accent| entry.surface.to_lowercase().contains(accent)))
        .filter_map(|entry| {
            let name = plain && entry.surface.chars().next().is_some_and(char::is_uppercase);
            let spent = spelling_cost(&spelled_keys(entry.surface), taps.len(), &costs) + if name { NAME_COST } else { 0.0 };
            (spent <= MAX_REPAIR_COST)
                .then(|| Correction { surface: entry.surface, score: weight * entry.weight + context(entry.surface) - spent - as_typed })
        })
        .collect();
    found.sort_unstable_by(|a, b| better((a.score, a.surface), (b.score, b.surface)));
    found
}

/// The least it costs for these taps to spell these keys, doubles and apostrophes
/// included, which the trie does not hold: an edit distance whose substitutions are
/// distances on the keyboard.
fn spelling_cost(keys: &[char], taps: usize, costs: &TapCosts<'_>) -> f32 {
    let key = |index: usize| keys.get(index).copied().unwrap_or_default();
    let columns = taps + 1;
    let mut table = vec![f32::INFINITY; (keys.len() + 1) * columns];
    let at = |table: &[f32], used: usize, tapped: usize| table.get(used * columns + tapped).copied().unwrap_or(f32::INFINITY);
    for used in 0..=keys.len() {
        for tapped in 0..=taps {
            let mut best = if used == 0 && tapped == 0 { 0.0 } else { f32::INFINITY };
            if let Some(before) = used.checked_sub(1) {
                let missing = match key(before) {
                    APOSTROPHE => APOSTROPHE_COST,
                    letter if before > 0 && key(before - 1) == letter => DOUBLE_COST,
                    _ => SLIP_COST,
                };
                best = best.min(at(&table, before, tapped) + missing);
            }
            if let (Some(before), Some(tap)) = (used.checked_sub(1), tapped.checked_sub(1)) {
                best = best.min(at(&table, before, tap) + costs.of(key(before), tap));
                // The same key again: its tap costs what it would for that letter.
                let again = (DOUBLE_COST + costs.of(key(before), tap)).min(STRAY_COST);
                best = best.min(at(&table, used, tap) + again);
            }
            if let (Some(before), Some(tap)) = (used.checked_sub(2), tapped.checked_sub(2)) {
                let crossed = costs.of(key(before), tap + 1) + costs.of(key(before + 1), tap);
                best = best.min(at(&table, before, tap) + SLIP_COST + crossed);
            }
            if let Some(slot) = table.get_mut(used * columns + tapped) {
                *slot = best;
            }
        }
    }
    at(&table, keys.len(), taps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::grid;

    fn taps(layout: &Layout, word: &str) -> Vec<Point> {
        word.chars().filter_map(|letter| layout.center(letter)).collect()
    }

    fn best(found: &[Correction<'_>]) -> Option<String> {
        found.first().map(|c| c.surface.to_owned())
    }

    #[test]
    fn yhan_means_than_because_y_touches_t() {
        let Some(layout) = grid() else {
            return;
        };
        let lexicon = Lexicon::new([("than", 150.0), ("gran", 100.0), ("yeah", 100.0)]);
        let found = correct(&layout, &lexicon, &taps(&layout, "yhan"), 0.02, 3, |_| 0.0);
        assert_eq!(best(&found).as_deref(), Some("than"));
    }

    #[test]
    fn a_far_away_letter_is_not_a_typo() {
        let Some(layout) = grid() else {
            return;
        };
        let lexicon = Lexicon::new([("than", 150.0)]);
        assert_eq!(correct(&layout, &lexicon, &taps(&layout, "phan"), 0.02, 3, |_| 0.0), Vec::new());
    }

    #[test]
    fn doubled_letters_need_two_taps_on_one_key() {
        let Some(layout) = grid() else {
            return;
        };
        let lexicon = Lexicon::new([("aller", 150.0)]);
        let found = correct(&layout, &lexicon, &taps(&layout, "aller"), 0.02, 3, |_| 0.0);
        assert_eq!(best(&found).as_deref(), Some("aller"));
    }

    #[test]
    fn a_prefix_offers_completions() {
        let Some(layout) = grid() else {
            return;
        };
        let lexicon = Lexicon::new([("bonjour", 150.0)]);
        let found = correct(&layout, &lexicon, &taps(&layout, "bon"), 0.02, 3, |_| 0.0);
        assert_eq!(best(&found).as_deref(), Some("bonjour"));
    }

    #[test]
    fn context_ranks_equal_taps() {
        let Some(layout) = grid() else {
            return;
        };
        let lexicon = Lexicon::new([("ou", 100.0), ("où", 100.0)]);
        let prefer = |word: &str| if word == "où" { 1.0 } else { 0.0 };
        let found = correct(&layout, &lexicon, &taps(&layout, "ou"), 0.02, 2, prefer);
        assert_eq!(best(&found).as_deref(), Some("où"));
    }

    fn repaired(words: &[(&str, f32)], typed: &str) -> Vec<(String, f32)> {
        let Some(layout) = grid() else {
            return Vec::new();
        };
        let lexicon = Lexicon::with_languages(words.iter().map(|&(word, weight)| (word, weight, 1)));
        repair(&layout, &lexicon, typed, &taps(&layout, typed), 0.02, |_| 0.0)
            .into_iter()
            .map(|found| (found.surface.to_owned(), found.score))
            .collect()
    }

    /// What it costs for the taps of `typed` to spell `word`.
    fn spelled(word: &str, typed: &str) -> f32 {
        let Some(layout) = grid() else {
            return f32::NAN;
        };
        let taps = taps(&layout, typed);
        spelling_cost(&spelled_keys(word), taps.len(), &TapCosts::new(&layout, &Lexicon::new([]), &taps))
    }

    #[test]
    fn a_missing_letter_leads_to_its_word_and_not_to_a_rare_name() {
        let found = repaired(&[("duquel", 120.0), ("d'Ussel", 55.0)], "duqel");
        assert_eq!(found.first().map(|found| found.0.as_str()), Some("duquel"));
    }

    #[test]
    fn each_slip_costs_what_it_should() {
        for (word, typed, cost) in [
            ("abandon", "abandon", 0.0),
            ("abandon", "abadon", SLIP_COST),
            ("abandon", "abadnon", SLIP_COST),
            ("abandon", "abamndon", STRAY_COST),
            ("abandon", "bandon", SLIP_COST),
            ("abandon", "abanpon", STRAY_COST),
            ("aller", "aler", DOUBLE_COST),
            ("bonjour", "bonnjour", DOUBLE_COST),
            ("c'est", "cest", APOSTROPHE_COST),
        ] {
            assert!((spelled(word, typed) - cost).abs() < 0.01, "{word} {typed} {}", spelled(word, typed));
        }
    }

    #[test]
    fn a_word_like_the_others_stays_and_a_slip_does_not() {
        let words = [("marronne", 100.0), ("baronne", 100.0), ("colonne", 100.0), ("farine", 100.0), ("daronner", 100.0), ("abandon", 160.0)];
        assert!(repaired(&words, "daronne").iter().all(|found| found.0 != "farine" || found.1 < 0.0));
        assert!(repaired(&words, "abadnon").first().is_some_and(|found| found.0 == "abandon" && found.1 > 0.0));
    }

    #[test]
    fn an_accent_that_was_typed_is_kept() {
        assert_eq!(repaired(&[("prete", 150.0)], "prété"), Vec::new());
        assert_eq!(repaired(&[("prêté", 150.0)], "prete").len(), 1);
    }

    #[test]
    fn a_word_of_no_language_replaces_nothing_but_is_offered() {
        let Some(layout) = grid() else {
            return;
        };
        let lexicon = Lexicon::new([("than", 40.0)]);
        let typed = taps(&layout, "yhan");
        assert_eq!(repair(&layout, &lexicon, "yhan", &typed, 0.02, |_| 0.0), Vec::new());
        assert_eq!(correct(&layout, &lexicon, &typed, 0.02, 3, |_| 0.0).len(), 1);
    }

    #[test]
    fn a_word_is_offered_once_whatever_the_ways_to_reach_it() {
        let Some(layout) = grid() else {
            return;
        };
        let lexicon = Lexicon::new([("aller", 150.0), ("c'est", 150.0)]);
        for word in ["aller", "cest"] {
            assert_eq!(correct(&layout, &lexicon, &taps(&layout, word), 0.02, 9, |_| 0.0).len(), 1, "{word}");
        }
    }

    #[test]
    fn a_held_key_is_not_searched() {
        let Some(layout) = grid() else {
            return;
        };
        let lexicon = Lexicon::new([("a", 150.0)]);
        let held = taps(&layout, &"a".repeat(LONGEST + 1));
        assert_eq!(correct(&layout, &lexicon, &held, 0.02, 3, |_| 0.0), Vec::new());
        assert_eq!(repair(&layout, &lexicon, "a", &held, 0.02, |_| 0.0), Vec::new());
    }

    /// An AZERTY row whose keys are 100 apart, where a distance and a pitch cannot be mixed up.
    fn wide() -> Option<Layout> {
        let keys = "azertyuiop".chars().zip((0_u8..).map(|x| f32::from(x) * 100.0));
        Layout::new(keys.map(|(label, x)| crate::layout::Key { label, x, y: 0.0 })).ok()
    }

    /// The cost of a tap half a key away: 0.5² over twice 0.6².
    const HALF_KEY: f32 = 0.347_2;

    #[test]
    fn a_tap_costs_its_distance_in_keys_squared() {
        let Some(layout) = wide() else {
            return;
        };
        let cost = |x: f32| spatial_cost(&layout, [x, 0.0], 'z');
        assert!(cost(150.0).is_some_and(|cost| (cost - HALF_KEY).abs() < 1e-3));
        assert!(cost(255.0).is_some());
        assert_eq!(cost(265.0), None);
        assert_eq!(spatial_cost(&layout, [0.0, 0.0], '?'), None);
    }

    #[test]
    fn a_score_adds_the_word_and_the_sentence_and_takes_off_the_taps() {
        let Some(layout) = wide() else {
            return;
        };
        let mut typed = taps(&layout, "tri");
        if let Some(first) = typed.first_mut() {
            first[0] += 50.0;
        }
        let lexicon = Lexicon::new([("tri", 100.0), ("tripot", 150.0)]);
        let found = correct(&layout, &lexicon, &typed, 0.02, 2, |word| if word == "tri" { 0.5 } else { 0.0 });
        let scores: Vec<f32> = found.iter().map(|found| found.score).collect();
        let expected = [2.0 + 0.5 - HALF_KEY, 3.0 - HALF_KEY - 3.0 * COMPLETION_PENALTY];
        assert!(scores.len() == 2 && scores.iter().zip(expected).all(|(a, b)| (a - b).abs() < 1e-3), "{scores:?}");
    }

    #[test]
    fn a_repair_is_weighed_against_the_typed_word_with_the_same_taps() {
        let Some(layout) = grid() else {
            return;
        };
        let score = |word: &str, typed: &str| {
            let lexicon = Lexicon::with_languages([("abadon", 50.0, 0), (word, 150.0, 1)]);
            let mut typed_at = taps(&layout, &typed.to_lowercase());
            if let Some(first) = typed_at.first_mut() {
                first[0] -= 0.5;
            }
            let found = repair(&layout, &lexicon, typed, &typed_at, 0.02, |_| 0.25);
            found.first().map_or(f32::NAN, |found| found.score)
        };
        let expected = 3.0 + 0.25 - SLIP_COST - 1.0;
        assert!((score("abandon", "abadon") - expected).abs() < 1e-3, "{}", score("abandon", "abadon"));
        assert!((score("Abandon", "Abadon") - expected).abs() < 1e-3);
        assert!((score("Abandon", "abadon") - expected + NAME_COST).abs() < 1e-3);
    }

    #[test]
    fn a_letter_too_many_is_found_wherever_it_falls_after_the_first() {
        for typed in ["azbandon", "abapndon", "abandonz"] {
            assert_eq!(repaired(&[("abandon", 200.0)], typed).first().map(|found| found.0.as_str()), Some("abandon"), "{typed}");
        }
        assert_eq!(repaired(&[("abandon", 200.0)], "pabandon"), Vec::new());
    }

    #[test]
    fn a_word_costing_too_much_is_no_repair() {
        assert_eq!(repaired(&[("aeaeae", 250.0)], "aeae"), Vec::new());
        assert_eq!(repaired(&[("c'e'e'e'e", 250.0)], "cee").len(), 0);
    }

    #[test]
    fn the_longest_word_is_still_read() {
        let Some(layout) = grid() else {
            return;
        };
        let word: String = "azertyuiop".chars().cycle().take(LONGEST).collect();
        let lexicon = Lexicon::with_languages([(word.as_str(), 150.0, 1)]);
        let typed = taps(&layout, &word);
        assert_eq!(correct(&layout, &lexicon, &typed, 0.02, 3, |_| 0.0).len(), 1);
        assert_eq!(repair(&layout, &lexicon, &word, &typed, 0.02, |_| 0.0).len(), 1);
        let longer = taps(&layout, &format!("{word}p"));
        assert_eq!(correct(&layout, &lexicon, &longer, 0.02, 3, |_| 0.0), Vec::new());
        assert_eq!(repair(&layout, &lexicon, &word, &longer, 0.02, |_| 0.0), Vec::new());
    }
}
