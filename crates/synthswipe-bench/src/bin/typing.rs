//! Types words through the whole keyboard with imperfect taps, and counts what the
//! automatic correction does to them.
//!
//! Usage: `typing [ASSETS]`, the assets being those of the app by default. There is
//! no record of real taps to replay, so the fingers here are a model: this catches
//! regressions, and only the owner's typing says whether the correction is good.

#![allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)]

use std::error::Error;
use std::path::Path;
use std::sync::Arc;

use rayon::prelude::*;
use synthboard_core::{Command, DrawnKey, Engine, Event, FIRST_LANGUAGE, Field, Icon, NextWords, SECOND_LANGUAGE};
use synthswipe::{Affinities, Grammar, Lexicon, fold};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Android's `TYPE_CLASS_TEXT`: a plain field, where nothing imposes a capital.
const PLAIN_TEXT: u32 = 1;
/// The Pixel 9a, which the owner types on.
const WIDTH: f32 = 1080.0;
const SCREEN_HEIGHT: f32 = 2424.0;
const DENSITY: f32 = 2.625;
/// Spread of a thumb around the key it aims at, in key widths: a loose typist, so
/// that about one letter in ten lands on a neighbour.
const SPREAD: f32 = 0.3;
/// Words typed for each kind of slip, and their lowest weight: words people do type.
const WORDS: usize = 600;
const COMMON_WEIGHT: f32 = 115.0;
const SHORTEST: usize = 3;
/// Milliseconds between two taps.
const PACE_MS: u64 = 700;
/// The `SplitMix64` generator, with the constants of its reference code.
const GOLDEN_GAMMA: u64 = 0x9e37_79b9_7f4a_7c15;
const FIRST_MIX: u64 = 0xbf58_476d_1ce4_e5b9;
const SECOND_MIX: u64 = 0x94d0_49bb_1331_11eb;
/// Uniform draws whose sum, less half of them, is close to a normal law of spread 1.
const DRAWS: u8 = 12;

/// Words people type that no dictionary lists. Each must come out as typed.
const UNLISTED: &str = "jsuis chuis jsp tkt ptdr wsh jpp pcq bcp dsl oklm askip cimer chelou relou teuf keuf \
    meuf daron daronne seum miskine wallah starfoullah inchallah quoicoubeh frérot gadjo gadji bolos \
    github gitlab kubectl nginx postgres rustup clippy gradle kotlin tokio async webhook backend frontend \
    voxelio synthe synthboard zorbinel graphene grapheneos roborazzi onnx rebase devops sysadmin \
    lmao lmfao tbh imho yolo gonna gotta kinda dunno wanna omg btw idk irl nvm brb";

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(GOLDEN_GAMMA);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(FIRST_MIX);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(SECOND_MIX);
        mixed ^ (mixed >> 31)
    }

    fn unit(&mut self) -> f32 {
        (self.next() as f64 / u64::MAX as f64) as f32
    }

    fn normal(&mut self) -> f32 {
        (0..DRAWS).map(|_| self.unit()).sum::<f32>() - f32::from(DRAWS) / 2.0
    }

    fn below(&mut self, count: usize) -> usize {
        ((self.unit() * count as f32) as usize).min(count.saturating_sub(1))
    }
}

#[derive(Clone)]
struct Language {
    lexicon: Arc<Lexicon>,
    affinities: Arc<Affinities>,
    grammar: Arc<Grammar>,
    next: Arc<NextWords>,
}

struct Hand {
    engine: Engine,
    keys: Vec<DrawnKey>,
    text: String,
    t: u64,
}

impl Hand {
    fn new(language: &Language) -> Self {
        let mut engine = Engine::new();
        engine.set_lexicon(Arc::clone(&language.lexicon));
        engine.set_language(Arc::clone(&language.affinities), Arc::clone(&language.grammar), Arc::clone(&language.next));
        let mut hand = Self { engine, keys: Vec::new(), text: String::new(), t: 0 };
        hand.send(Event::Resize { width: WIDTH, screen_height: SCREEN_HEIGHT, density: DENSITY });
        hand.open("");
        hand
    }

    /// Opens the keyboard on a field that holds `text`, with nothing remembered.
    fn open(&mut self, text: &str) {
        self.send(Event::Hidden);
        text.clone_into(&mut self.text);
        let field = Field { input_type: PLAIN_TEXT, ime_options: 0 };
        let cursor = u32::try_from(text.encode_utf16().count()).unwrap_or(u32::MAX);
        self.send(Event::Shown { field, before: text.to_owned(), after: String::new(), start: cursor, end: cursor });
        self.engine.load_memory("");
    }

    fn send(&mut self, event: Event) {
        for command in self.engine.step(event).commands {
            match command {
                Command::Commit { text } => self.text.push_str(&text),
                Command::DeleteBefore { units } => (0..units).for_each(|_| {
                    self.text.pop();
                }),
                Command::Keys { keys, .. } => self.keys = keys,
                _ => {}
            }
        }
    }

    fn tap(&mut self, x: f32, y: f32) {
        self.t += PACE_MS;
        self.send(Event::Down { pointer: 0, x, y, t: self.t });
        self.send(Event::Up { pointer: 0, x, y, t: self.t + 1 });
    }

    fn press(&mut self, found: impl Fn(&DrawnKey) -> bool, slip: (f32, f32)) {
        if let Some((x, y)) = self.keys.iter().find(|key| found(key)).map(|key| (key.x + key.width / 2.0, key.y + key.height / 2.0)) {
            self.tap(x + slip.0, y + slip.1);
        }
    }

    /// Taps each letter of `letters` on its key, or near it.
    fn write(&mut self, letters: &str, mut spread: Option<&mut Random>) {
        let width = self.keys.first().map_or(0.0, |key| key.width);
        for letter in letters.chars().flat_map(|letter| if letter.is_alphabetic() { fold(&letter.to_string()) } else { vec![letter] }) {
            let label = letter.to_string();
            let slip = spread.as_mut().map_or((0.0, 0.0), |random| (random.normal() * SPREAD * width, random.normal() * SPREAD * width));
            self.press(|key| key.label == label, slip);
        }
    }

    fn space(&mut self) {
        // The space bar is the one wide key with no label and no icon.
        self.press(|key| key.label.is_empty() && key.icon == Icon::None, (0.0, 0.0));
    }

    fn backspace(&mut self, times: usize) {
        (0..times).for_each(|_| self.press(|key| key.icon == Icon::Delete, (0.0, 0.0)));
    }
}

/// How a word gets mistyped.
#[derive(Debug, Clone, Copy)]
enum Slip {
    Loose,
    Missing,
    Swapped,
    Doubled,
    Distant,
}

const SLIPS: [Slip; 5] = [Slip::Loose, Slip::Missing, Slip::Swapped, Slip::Doubled, Slip::Distant];

/// The letters typed for a word with this slip, one letter inside it being wrong.
fn mistyped(slip: Slip, word: &str, random: &mut Random) -> String {
    let mut letters: Vec<char> = word.chars().collect();
    let at = 1 + random.below(letters.len().saturating_sub(2));
    match slip {
        Slip::Loose => {}
        Slip::Missing => {
            letters.remove(at);
        }
        Slip::Swapped => letters.swap(at - 1, at),
        Slip::Doubled => letters.insert(at, letters.get(at).copied().unwrap_or('e')),
        Slip::Distant => {
            if let Some(letter) = letters.get_mut(at) {
                *letter = char::from(b'a' + u8::try_from(random.below(26)).unwrap_or(0));
            }
        }
    }
    letters.into_iter().collect()
}

#[derive(Default, Clone, Copy)]
struct Tally {
    right: usize,
    /// Left as typed, and not the word meant.
    untouched: usize,
    /// Turned into another word than the one meant.
    replaced: usize,
}

impl Tally {
    fn plus(self, other: Self) -> Self {
        Self { right: self.right + other.right, untouched: self.untouched + other.untouched, replaced: self.replaced + other.replaced }
    }
}

fn slip_tally(language: &Language, words: &[String], slip: Slip) -> (Tally, Vec<String>) {
    words
        .par_iter()
        .enumerate()
        .map_init(
            || Hand::new(language),
            |hand, (seed, word)| {
                let mut random = Random(seed as u64);
                let letters = mistyped(slip, word, &mut random);
                hand.open("");
                hand.write(&letters, matches!(slip, Slip::Loose).then_some(&mut random));
                let typed = hand.text.clone();
                hand.space();
                let written = hand.text.trim_end().to_owned();
                let mut tally = Tally::default();
                let mut wrong = Vec::new();
                if written.to_lowercase() == word.to_lowercase() {
                    tally.right = 1;
                } else if written == typed {
                    tally.untouched = 1;
                } else {
                    tally.replaced = 1;
                    wrong.push(format!("{word}:{typed}>{written}"));
                }
                (tally, wrong)
            },
        )
        .reduce(Default::default, |(tally, mut wrong), (other, more)| {
            wrong.extend(more);
            (tally.plus(other), wrong)
        })
}

/// Fixed scenes: what the field held, what is typed with `<` for a backspace, and what must stand in it.
const SCENES: &[(&str, &str, &str)] = &[
    ("", "aujourd'hui ", "aujourd'hui "),
    ("", "we'll ", "we'll "),
    ("", "you've ", "you've "),
    ("", "recevior <<<<oir ", "recevoir "),
    ("", "bonjout <<r ", "bonjour "),
    ("bonj", "our ", "bonjour "),
    ("3", "eme ", "3eme "),
    ("@", "camlle ", "@camlle "),
    ("synthe.se/", "docz ", "synthe.se/docz "),
    ("", "github.com ", "github.com "),
    ("", "deja ", "déjà "),
    ("", "l'ecole ", "l'école "),
];

fn main() -> Result<()> {
    let assets = std::env::args().nth(1).unwrap_or_else(|| "android/app/src/main/assets".to_owned());
    let read = |name: &str| std::fs::read_to_string(Path::new(&assets).join(name));
    let listed = read("lexicon.csv")?;
    let language = Language {
        lexicon: Arc::new(Lexicon::from_csv(&listed)),
        affinities: Arc::new(Affinities::from_bytes(&std::fs::read(Path::new(&assets).join("affinity.bin"))?)),
        grammar: Arc::new(Grammar::parse(&format!("{}{}", read("grammar.tsv")?, read("forms.tsv")?))),
        next: Arc::new(NextWords::parse(&read("next.tsv")?)),
    };
    let mut words: Vec<String> = listed
        .lines()
        .filter_map(|line| line.split(',').next())
        .filter(|word| word.chars().count() >= SHORTEST && word.chars().all(|letter| letter.is_alphabetic() && letter.is_lowercase()))
        .filter(|word| language.lexicon.weight(word) >= COMMON_WEIGHT)
        .filter(|word| matches!(language.lexicon.languages(word), FIRST_LANGUAGE | SECOND_LANGUAGE))
        .map(str::to_owned)
        .collect();
    words.sort_unstable();
    words.dedup();
    let step = (words.len() / WORDS).max(1);
    let words: Vec<String> = words.into_iter().step_by(step).take(WORDS).collect();

    println!("{} words\n{:<10}{:>8}{:>11}{:>10}", words.len(), "slip", "right", "untouched", "replaced");
    for slip in SLIPS {
        let (tally, wrong) = slip_tally(&language, &words, slip);
        println!("{:<10}{:>8}{:>11}{:>10}", format!("{slip:?}"), tally.right, tally.untouched, tally.replaced);
        println!("    {}", wrong.iter().step_by((wrong.len() / 8).max(1)).take(8).map(String::as_str).collect::<Vec<_>>().join("  "));
    }

    let mut hand = Hand::new(&language);
    let mut changed = Vec::new();
    let unlisted: Vec<&str> = UNLISTED.split_whitespace().collect();
    for &word in &unlisted {
        hand.open("");
        hand.write(word, None);
        let typed = hand.text.clone();
        hand.space();
        if hand.text.trim_end() != typed {
            changed.push(format!("{word}>{}", hand.text.trim_end()));
        }
    }
    println!("unlisted words changed: {} of {}\n    {}", changed.len(), unlisted.len(), changed.join("  "));

    for &(field, typed, wanted) in SCENES {
        hand.open(field);
        for part in typed.chars() {
            match part {
                ' ' => hand.space(),
                '<' => hand.backspace(1),
                letter => hand.write(&letter.to_string(), None),
            }
        }
        let verdict = if hand.text == wanted { "ok" } else { "WRONG" };
        println!("{verdict:<6}{field:?} + {typed:?} = {:?}", hand.text);
    }
    Ok(())
}
