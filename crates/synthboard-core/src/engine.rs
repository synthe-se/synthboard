//! The keyboard state machine. `step` is its only entry point, every timestamp
//! arrives with an event, and the one deadline is returned rather than armed.

use std::sync::Arc;

use synthboard_seal::KEY_BYTES;
use synthswipe::{
    Affinities, Candidate, Correction, Grammar, Layout, Lexicon, Mix, Neural, POOL, Params, Reading, SENTENCE_START, Sample, best_first, correct,
    decode_in_context, fits_gesture, fold, lean, plain_letters, repair, signature, signature_distance, tokens,
};
use unicode_segmentation::UnicodeSegmentation;
use zeroize::Zeroize;

use crate::emoji::{Catalog, SKIN_TONES};
use crate::memory::{Memory, contexts};
use crate::predict::{NextWords, mail_domains};
use crate::board::{Action, Alphabet, BAR_DP, Board, Layer, POPUP_HEIGHT_DP, Purpose, Screen, popup_of};
use crate::wire::{Arrow, Command, DrawnKey, Haptic, Icon, ShiftLook};

mod remote;

use remote::Focus;

/// Android `InputType` and `EditorInfo` constants used for field rules.
mod android {
    pub const CLASS_MASK: u32 = 0xf;
    pub const ACTION_MASK: u32 = 0xff;
    pub const ACTION_UNSPECIFIED: u32 = 0;
    pub const ACTION_NONE: u32 = 1;
    pub const NO_ENTER_ACTION: u32 = 0x4000_0000;
    pub const CLASS_TEXT: u32 = 1;
    pub const CLASS_NUMBER: u32 = 2;
    pub const CLASS_PHONE: u32 = 3;
    pub const CLASS_DATETIME: u32 = 4;
    pub const VARIATION_MASK: u32 = 0xff0;
    pub const PASSWORD: u32 = 0x80;
    pub const NUMBER_PASSWORD: u32 = 0x10;
    pub const VISIBLE_PASSWORD: u32 = 0x90;
    pub const WEB_PASSWORD: u32 = 0xe0;
    pub const URI: u32 = 0x10;
    pub const EMAIL: u32 = 0x20;
    pub const WEB_EMAIL: u32 = 0xd0;
    pub const CAP_CHARACTERS: u32 = 0x1000;
    pub const CAP_WORDS: u32 = 0x2000;
    pub const CAP_SENTENCES: u32 = 0x4000;
    pub const NO_SUGGESTIONS: u32 = 0x80000;
    pub const NO_PERSONALIZED_LEARNING: u32 = 0x100_0000;
}

/// How far a finger may drift and still be a tap, in key pitches. Low, so that
/// a swipe starts on its first letter.
const SLOP_KEYS: f32 = 0.5;
/// After a key, a tap within this time gets a wider slop: fast typing is loose.
const FAST_TAP_MS: u64 = 500;
const FAST_TAP_SPAN_MS: f32 = 450.0;
const FAST_TAP_SLOP_KEYS: f32 = 2.0;
/// The default long press of `HeliBoard`.
const LONG_PRESS_MS: u64 = 300;
/// Space and shift wait 1.5 times longer, as in `HeliBoard`: they get held while typing.
const MENU_PRESS_MS: u64 = 450;
/// AOSP's key repeat: first delay, then interval.
const DELETE_DELAY_MS: u64 = 400;
const DELETE_REPEAT_MS: u64 = 50;
/// Letters a held backspace removes before it goes word by word.
const DELETE_LETTERS: u32 = 2;
/// Slower than letters: a word is too much to lose to one extra repeat.
const DELETE_WORD_REPEAT_MS: u64 = 120;
/// The two taps of a caps lock.
const DOUBLE_TAP_MS: u64 = 300;
/// The double space that writes a period, as in AOSP.
const DOUBLE_SPACE_MS: u64 = 1100;
/// Distance per cursor step when dragging on the space bar, then when going fast.
const CURSOR_STEP_DP: f32 = 10.0;
const FAST_CURSOR_DP: f32 = 24.0;
/// Distance before a drag from backspace starts selecting, then per word.
const DELETE_SWIPE_DP: f32 = 16.0;
const DELETE_WORD_DP: f32 = 20.0;
/// Size of a popup item, and how far above the key the popup opens.
const POPUP_ITEM_DP: f32 = 44.0;
const POPUP_LIFT_DP: f32 = 58.0;
/// How far around the popup a finger still counts as being in it.
const POPUP_BAND_DP: f32 = POPUP_HEIGHT_DP * 1.2;
/// Candidates kept from a decode: one more than the bar, for the word that gets filtered.
const SUGGESTIONS: usize = BAR_SLOTS + 1;
/// Recent emoji kept for the panel.
const MAX_RECENTS: usize = 32;
/// Emoji results in the search row. The shell draws from this same number.
pub const SEARCH_CELLS: usize = 8;
/// How far a deleted gesture may end from a word's keys and still mean it, in key pitches.
const TEACH_REACH_KEYS: f32 = 2.0;
/// More edits than a field can leave unconfirmed: a fast typist in a slow `WebView`.
const MAX_UNCONFIRMED_EDITS: usize = 32;
const CONTEXT_CHARS: usize = 48;
const HISTORY_TOKENS: usize = 6;
/// A word the user keeps choosing outranks a more common one after two uses:
/// with `context_weight`, each use counts for about a nat at first.
const FAMILIAR_WEIGHT: f32 = 6.0;
/// How close to a personal trace, from 0 to 1, a gesture must be to lead.
const TRACE_LEADS: f32 = 0.35;
/// Matching traces that make a word lead however loose they are: the user has
/// chosen it twice for this gesture, and that decides.
const TRACE_VOTES: u32 = 2;
/// Where the bar's three slots sit, left to right, as shares of its width. The
/// shell draws them from this same list.
pub const SLOT_CENTERS: [f32; BAR_SLOTS] = [0.16, 0.5, 0.84];
/// How many suggestions the bar shows.
pub const BAR_SLOTS: usize = 3;
/// What a screen reader says for a key of a field that must stay secret.
const SECRET_KEY: &str = "•";
/// Stands for text that takes a space before it, whatever it really starts with.
const WORD_LIKE: &str = "a";
/// The slots of the bar in the order `Command::Suggestions` and `offered` list them.
const CENTER_SLOT: usize = 0;
const LEFT_SLOT: usize = 1;
const RIGHT_SLOT: usize = 2;
/// What ends a sentence.
const SENTENCE_ENDERS: [char; 4] = ['.', '!', '?', '…'];
/// What a wiped gesture holds.
const BLANK_SAMPLE: Sample = Sample { x: 0.0, y: 0.0, t_ms: 0 };
/// The mirrors' room, so that writing into them does not leave old copies behind.
const MIRROR_BYTES: usize = 4096;
/// How close a new gesture must be to a deleted one to be a second try, in key pitches.
const RETRY_REACH: f32 = 0.6;
/// Deleted tries of one gesture before it reads as it always does: past two, each
/// new word would be worse than the ones already refused.
const RETRY_TRIES: usize = 2;
/// How much better an alternative must suit the next word than the word written, for
/// that word to be revised, in nats of the gesture score: context points times
/// `context_weight`. One agreement is worth 1.5, so it takes more than that alone. Tuned
/// with `synthswipe-bench --personal` on the owner's 256 pairs of gestures, 2026-11-01:
/// 3 helped and none hurt at 1.0 and 1.5, against 4 and 4 at 0.5, and 1 and 0 at 1.75.
pub const NEXT_WORD_MARGIN: f32 = 1.5;
/// Corrections kept for the session. A correction stands for the same gesture at
/// once, even drawn too loosely to match its trace: the owner corrected one word
/// three times in a row without it coming first.
const FRESH_CHOICES: usize = 8;
/// Swiped words kept with their gesture for a correction made with the cursor: the
/// end of a sentence, as `UNLEARNABLE_WORDS` is for a rephrasing.
const RECENT_SWIPES: usize = 8;
/// Words kept ready to be taken back from memory if they are erased: a sentence
/// rephrased rarely goes further back than this.
const UNLEARNABLE_WORDS: usize = 6;
/// The two languages of the lexicon's third column, as bits. Which languages
/// they are is the data's business: `tools/pack-lexicon.sh` decides.
pub const FIRST_LANGUAGE: u8 = 1;
pub const SECOND_LANGUAGE: u8 = 2;
/// Evidence kept from one word to the next.
const LANGUAGE_MEMORY: f32 = 0.8;
const LANGUAGE_LIMIT: f32 = 3.0;
/// Where a session starts: French by a little, the user's main language.
pub const LANGUAGE_START: f32 = 0.7;
/// Context points per unit of language evidence. With `context_weight`, the
/// full limit tilts a word by about 0.7 nat: enough to separate `il` from
/// `i'll`, never enough to exclude `merge` from a French sentence.
const LANGUAGE_TILT: f32 = 1.55;
/// Weight of subject and verb agreement. With `context_weight`, a verb that
/// agrees gains 1.5 nats and a word that cannot follow loses as much, enough to
/// beat a wrong frequency but not a clearly different gesture.
const GRAMMAR_WEIGHT: f32 = 10.0;
/// How far below the bar a release still confirms forgetting, in bar heights.
const FORGET_REACH: f32 = 1.5;
/// A habit counts this many times more than corpus evidence: it is the user's
/// own, and `context_weight` scales both.
const HABIT_WEIGHT: f32 = 6.0;

crate::wire_struct! {
    /// Rules derived from the text field.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct Field {
        pub input_type: u32,
        pub ime_options: u32,
    }
}

impl Field {
    fn base_layer(self) -> Layer {
        match self.input_type & android::CLASS_MASK {
            android::CLASS_NUMBER => Layer::Numbers,
            android::CLASS_DATETIME => Layer::Date,
            android::CLASS_PHONE => Layer::Phone,
            _ => Layer::Alpha,
        }
    }

    fn purpose(self) -> Purpose {
        if self.is_password() {
            return Purpose::Password;
        }
        if !self.is_text() {
            return Purpose::Text;
        }
        match self.variation() {
            android::URI => Purpose::Url,
            android::EMAIL | android::WEB_EMAIL => Purpose::Email,
            _ => Purpose::Text,
        }
    }

    /// What Enter does here: the field's action, or a plain new line.
    fn enter(self) -> Command {
        let action = self.ime_options & android::ACTION_MASK;
        if self.ime_options & android::NO_ENTER_ACTION != 0
            || matches!(action, android::ACTION_UNSPECIFIED | android::ACTION_NONE)
        {
            Command::NewLine
        } else {
            Command::EditorAction { action }
        }
    }

    fn is_text(self) -> bool {
        self.input_type & android::CLASS_MASK == android::CLASS_TEXT
    }

    fn variation(self) -> u32 {
        self.input_type & android::VARIATION_MASK
    }

    fn is_password(self) -> bool {
        let text_secret = self.is_text()
            && matches!(
                self.variation(),
                android::PASSWORD | android::VISIBLE_PASSWORD | android::WEB_PASSWORD
            );
        let number_secret = self.input_type & android::CLASS_MASK == android::CLASS_NUMBER
            && self.variation() == android::NUMBER_PASSWORD;
        text_secret || number_secret
    }

    fn is_address(self) -> bool {
        self.is_text()
            && matches!(self.variation(), android::URI | android::EMAIL | android::WEB_EMAIL)
    }

    fn allows_gestures(self) -> bool {
        self.is_text() && !self.is_password()
    }

    fn allows_auto_spacing(self) -> bool {
        self.allows_gestures() && !self.is_address()
    }

    fn allows_suggestions(self) -> bool {
        self.allows_gestures() && self.input_type & android::NO_SUGGESTIONS == 0
    }

    /// Whether anything typed here may be remembered, in the learned words as
    /// in the traces. Addresses hold no language worth learning.
    #[must_use]
    pub fn allows_learning(self) -> bool {
        self.allows_suggestions()
            && !self.is_address()
            && self.ime_options & android::NO_PERSONALIZED_LEARNING == 0
    }

    /// Whether the keyboard may read this field's text at all.
    #[must_use]
    pub fn allows_reading(self) -> bool {
        !self.is_password()
    }
}

crate::wire_enum! {
    /// Something that happened. Every time is in milliseconds on one clock.
    #[derive(Debug, Clone, PartialEq)]
    pub enum Event {
        /// The keyboard window has a new size.
        Resize { width: f32, screen_height: f32, density: f32 },
        /// The keyboard height setting changed, 1.0 being the usual height.
        HeightScale { scale: f32 },
        /// Erases everything learned, from the settings screen.
        ForgetAll,
        /// The keyboard opened on a field.
        Shown { field: Field, before: String, after: String, start: u32, end: u32 },
        /// The keyboard closed.
        Hidden,
        Down { pointer: i32, x: f32, y: f32, t: u64 },
        Move { pointer: i32, x: f32, y: f32, t: u64 },
        Up { pointer: i32, x: f32, y: f32, t: u64 },
        /// The system took the touch away.
        Cancel,
        /// The deadline returned by the last step has passed.
        Deadline { t: u64 },
        /// The field's selection changed.
        Selection { start: u32, end: u32 },
        /// A screen reader's finger moved over the keyboard.
        Hover { x: f32, y: f32 },
        /// Answer to `Command::RequestContext`.
        Context { before: String, after: String },
        /// Text chosen outside the keys, such as an emoji.
        Text { text: String },
        /// Removes one grapheme, from the emoji panel.
        DeleteOne,
        /// Provides the recent emoji saved earlier.
        Recents { items: Vec<String> },
        /// The language data finished loading, so the bar can fill.
        LanguageReady,
        /// A keyboard session began, at this Unix time in seconds.
        Session { unix: u64 },
        /// The emoji panel's search row was tapped.
        OpenEmojiSearch,
        /// The emoji panel was closed from inside.
        CloseEmojiPanel,
        /// The user's choice of letter layout.
        Alphabet { qwerty: bool },
        /// Whether the user allows screenshots of the keyboard.
        Screenshots { allowed: bool },
        /// Whether the network takes part in choosing words, or only in the traces.
        Neural { deciding: bool },
        /// Whether typed words are corrected as they end.
        AutoCorrect { on: bool },
        /// Whether the user records traces.
        Traces { on: bool },
        /// A screen reader's finger lifted, which types the key under it.
        HoverEnd { x: f32, y: f32, t: u64 },
        /// A skin tone popup closed on this item, of this many.
        ToneChosen { variant: u32, variants: u32 },
        /// Whether the keys are reached with a remote control's arrows, as on a television, and not with fingers.
        Remote { on: bool },
        /// An arrow of the remote was pressed, or repeats while held.
        ArrowKey { arrow: Arrow },
        /// The remote's centre key went down or came up.
        CentreKey { down: bool, t: u64 },
        /// The remote's Back key was pressed.
        BackKey,
    }
}

crate::wire_struct! {
    /// The result of one event.
    #[derive(Debug, Default, PartialEq)]
    pub struct Step {
        pub commands: Vec<Command>,
        /// When to send `Event::Deadline`. `None` whenever no finger is down.
        pub deadline: Option<u64>,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Shift {
    #[default]
    Off,
    Auto,
    OneShot,
    Locked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Spacing {
    #[default]
    None,
    /// A space owed before the next word, not yet written (P-1).
    Phantom,
    /// A real space written by the space bar or a double-space candidate.
    Weak,
}

/// The word being tapped, with where each letter was touched.
#[derive(Debug, Clone, Default)]
struct Typing {
    text: String,
    taps: Vec<[f32; 2]>,
    /// What the bar offers, in slot order: centre, left, right.
    offered: Vec<String>,
    /// What is left of a swiped word after backspace, with no letter added yet.
    /// A new gesture then means another try, and replaces it.
    remnant: bool,
}

/// The pointer of a screen reader's finger, which is never a real touch.
const HOVER_POINTER: i32 = 0;

/// A word just learned, with all that learning it changed, so that erasing it
/// leaves memory as it was. A trace it pushed out stays gone: traces age out anyway.
#[derive(Debug, Clone)]
struct Learned {
    previous: String,
    history: Vec<String>,
    word: String,
    /// The word was blocked until this use adopted it.
    lifted_block: bool,
    /// This use wrote a new form over `earlier_form`.
    wrote_form: bool,
    earlier_form: Option<String>,
    /// The gestures filed for it by this use.
    taught: Vec<Vec<[f32; 2]>>,
    imposed: bool,
    leaning_before: f32,
}

impl Learned {
    fn wipe(&mut self) {
        self.previous.zeroize();
        self.history.zeroize();
        self.word.zeroize();
        self.earlier_form.zeroize();
        self.taught.iter_mut().for_each(|shape| shape.fill([0.0; 2]));
    }
}

/// A word written by a gesture and what stands around it, to recognise it being
/// replaced with the cursor. Neighbours rather than offsets, which an edit moves.
#[derive(Debug, Clone)]
struct RecentSwipe {
    word: String,
    previous: String,
    history: Vec<String>,
    next: Option<String>,
    gesture: Vec<Sample>,
}

impl RecentSwipe {
    fn wipe(&mut self) {
        self.word.zeroize();
        self.previous.zeroize();
        self.history.zeroize();
        self.next.zeroize();
        self.gesture.fill(BLANK_SAMPLE);
    }
}

/// How much of the saved memory is in RAM, which it leaves whenever the keyboard
/// hides. Only a full copy is ever saved, or the file would lose the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    Nothing,
    Waiting,
    Everything,
}

/// The words deleted after a gesture, and that gesture.
#[derive(Debug, Clone)]
struct Retry {
    words: Vec<String>,
    gesture: Vec<[f32; 2]>,
}

impl Retry {
    fn covers(&self, shape: &[[f32; 2]]) -> bool {
        signature_distance(&self.gesture, shape) <= RETRY_REACH
    }
}

/// A word waiting to be kept: it counts once the next one begins.
#[derive(Debug, Clone)]
struct Pending {
    previous: String,
    history: Vec<String>,
    written: String,
    /// The keyboard chose the capitals, not the user.
    imposed: bool,
    /// The gesture that failed before this word was written.
    failed_gesture: Option<Vec<Sample>>,
    /// What the bar's corrections filed while this word waited.
    taught: Vec<(String, Vec<[f32; 2]>)>,
    /// The session's language before this word moved it.
    leaning_before: f32,
}

/// A correction that one backspace can still undo (B-9).
#[derive(Debug, Clone)]
struct Corrected {
    typed: String,
    written: String,
}

/// The word just committed, which stays replaceable (B-5).
#[derive(Debug, Clone)]
struct LastWord {
    text: String,
    alternatives: Vec<String>,
    spacing_after: Spacing,
    /// The gesture that wrote this word, if a swipe did.
    gesture: Vec<Sample>,
    /// The next word may still replace this one: a gesture wrote it, and nothing
    /// the user did says they looked at it.
    revisable: bool,
    /// What writing this word did to the word before it, until backspace undoes it.
    revision: Option<Revision>,
}

/// A word replaced because of the word written after it, as both were written.
#[derive(Debug, Clone)]
struct Revision {
    old: String,
    new: String,
}

#[derive(Debug)]
enum Touch {
    Idle,
    Bar { x: f32 },
    SearchRow { x: f32 },
    /// The "forget this word" bubble is open over the bar.
    Forget { word: String },
    Key { key: usize, down: (f32, f32), slop: f32, path: Vec<Sample>, start: u64 },
    Gesture { path: Vec<Sample>, start: u64 },
    Popup { items: Vec<String>, selected: Option<usize>, x: f32, y: f32, path: Vec<Sample>, start: u64, down_y: f32 },
    Cursor { anchor: f32 },
    Repeat { count: u32 },
    DeleteSwipe { anchor: f32, words: u32, base_cursor: u32 },
    ShiftDrag { prior: Shift },
    /// A cursor key is held and steps on its own.
    Step { forward: bool },
}

/// The whole keyboard.
#[derive(Debug)]
// Each flag is an independent switch of the shell or a fact about the session.
#[allow(clippy::struct_excessive_bools)]
pub struct Engine {
    lexicon: Option<Arc<Lexicon>>,
    affinities: Option<Arc<Affinities>>,
    grammar: Option<Arc<Grammar>>,
    /// The owner's public key. Without one, no trace can exist.
    trace_key: Option<[u8; KEY_BYTES]>,
    /// The public half of the memory key: saving needs no secret, so it works
    /// on a locked phone, and plain memory never leaves Rust.
    memory_key: Option<[u8; KEY_BYTES]>,
    layout_traced: bool,
    next_words: Option<Arc<NextWords>>,
    predictions: Vec<String>,
    /// The gesture of a word just deleted: the next word is what it meant.
    failed_gesture: Option<Vec<Sample>>,
    memory: Arc<Memory>,
    /// The session's language: above 0 French, below 0 English. Reset each
    /// time the keyboard opens or the field empties, and never stored.
    leaning: f32,
    /// The last word and the word before it, learned once the next one starts.
    pending: Option<Pending>,
    retry: Option<Retry>,
    held: Held,
    screenshots: bool,
    /// The user's switch for traces. Off until the shell says, so that nothing
    /// is sealed, or read a second time, for a file that will not take it.
    tracing: bool,
    neural: Option<Arc<Neural>>,
    neural_decides: bool,
    autocorrect: bool,
    fresh: Vec<(String, Vec<[f32; 2]>)>,
    recent_swipes: Vec<RecentSwipe>,
    /// The cursor moved since the last gesture, so a word may be replaced in mid-text.
    cursor_moved: bool,
    learned: Vec<Learned>,
    /// The text changed behind the keyboard, and `learned` waits to be checked against it.
    unsettled: bool,
    /// Memory waiting to be sealed, with the key to seal it to.
    unsaved: Option<(Arc<Memory>, [u8; KEY_BYTES])>,
    /// The shift state when the current word began.
    word_shift: Shift,
    undo: Option<String>,
    memory_changed: bool,
    typing: Option<Typing>,
    corrected: Option<Corrected>,
    /// Words the user restored after a correction: left alone this session.
    protected: Vec<String>,
    tap_point: [f32; 2],
    catalog: Option<Arc<Catalog>>,
    recents: Vec<String>,
    search: Option<String>,
    params: Params,
    alphabet: Alphabet,
    layer: Layer,
    height_scale: f32,
    board: Option<Board>,
    width: f32,
    screen_height: f32,
    density: f32,
    field: Field,
    shift: Shift,
    spacing: Spacing,
    before: String,
    /// The text after the cursor, to step over it by whole characters.
    after: String,
    hovered: Option<usize>,
    cursor: u32,
    /// Cursor positions of our own edits that the field has yet to confirm.
    expected_selections: Vec<u32>,
    selection: (u32, u32),
    last_word: Option<LastWord>,
    touch: Touch,
    pointer: Option<i32>,
    deadline: Option<u64>,
    pressed: i32,
    last_up: Option<u64>,
    last_shift_tap: Option<u64>,
    last_space_tap: Option<u64>,
    /// A remote's arrows reach the keys, not fingers.
    remote: bool,
    /// What the remote's ring is on.
    focus: Option<Focus>,
    /// Where the user last went sideways, which up and down keep to.
    column: f32,
    /// A hold of the remote opened the popup or the bubble, which then waits for the arrows.
    sticky: bool,
    /// Which slots of the bar show something, from the left.
    bar_filled: [bool; BAR_SLOTS],
    out: Vec<Command>,
}

/// Whether nothing separates this letter from the word written next.
fn joins_next_word(letter: char) -> bool {
    letter.is_whitespace() || matches!(letter, '\'' | '’' | '-' | '(' | '[' | '{' | '«' | '"' | '/' | '@' | '#')
}

fn utf16_len(text: &str) -> u32 {
    u32::try_from(text.encode_utf16().count()).unwrap_or(u32::MAX)
}

/// How far a finger must travel to start a gesture, in key widths. Right after
/// a tap the finger is still typing, so a swipe needs more room (G-3). `since`
/// is the time since the last tap, if there was one.
fn gesture_slop(since: Option<u64>) -> f32 {
    match since {
        Some(elapsed) if elapsed < FAST_TAP_MS => {
            let ratio = (elapsed as f32 / FAST_TAP_SPAN_MS).min(1.0);
            FAST_TAP_SLOP_KEYS + (SLOP_KEYS - FAST_TAP_SLOP_KEYS) * ratio
        }
        _ => SLOP_KEYS,
    }
}

/// Writes `word` in the same case as `model`.
fn case_like(word: &str, model: &str) -> String {
    let capitalised = model.chars().next().is_some_and(char::is_uppercase);
    let all_upper = model.chars().count() > 1 && model.chars().all(|c| !c.is_lowercase());
    if all_upper {
        word.to_uppercase()
    } else if capitalised {
        title_case(word)
    } else {
        word.to_owned()
    }
}

fn sample_at(x: f32, y: f32, t: u64, start: u64) -> Sample {
    let t_ms = u32::try_from(t.saturating_sub(start)).unwrap_or(u32::MAX);
    Sample { x, y, t_ms }
}

fn title_case(word: &str) -> String {
    let mut letters = word.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// `owed_space` says that a phantom space stands after `before`.
fn opens_sentence(before: &str, owed_space: bool, grammar: Option<&Grammar>) -> bool {
    let trimmed = before.trim_end_matches([' ', '\u{a0}', '(', '[', '«', '"', '“']);
    if trimmed.is_empty() || trimmed.ends_with('\n') {
        return true;
    }
    if !trimmed.ends_with(SENTENCE_ENDERS) || (trimmed.len() == before.len() && !owed_space) {
        return false;
    }
    let last_word = trimmed.rsplit(char::is_whitespace).next().unwrap_or("");
    let lower = last_word.to_lowercase();
    !grammar.is_some_and(|grammar| grammar.is_abbreviation(&lower))
        && !last_word.chars().rev().nth(1).is_some_and(|c| c.is_ascii_digit())
}

/// How a word is written here: in the user's form, with these capitals.
fn written(shift: Shift, memory: &Memory, grammar: Option<&Grammar>, word: &str) -> String {
    cased(shift, &memory.form(word), grammar)
}

fn cased(shift: Shift, word: &str, grammar: Option<&Grammar>) -> String {
    if shift == Shift::Off && grammar.is_some_and(|grammar| grammar.keeps_capital(word)) {
        return title_case(word);
    }
    match shift {
        Shift::Locked => word.to_uppercase(),
        Shift::Auto | Shift::OneShot => title_case(word),
        Shift::Off => word.to_owned(),
    }
}

/// Writes `text` over `target`, leaving no copy of either behind.
fn replace_wiped(target: &mut String, mut text: String) {
    target.zeroize();
    target.push_str(&text);
    text.zeroize();
}

/// A gesture decoder detached from the engine. The final word and the live
/// preview both go through `rank`, so they can never disagree.
#[derive(Debug, Clone)]
pub struct Decoding {
    lexicon: Arc<Lexicon>,
    fresh: Vec<(String, Vec<[f32; 2]>)>,
    affinities: Option<Arc<Affinities>>,
    grammar: Option<Arc<Grammar>>,
    neural: Option<Arc<Neural>>,
    memory: Arc<Memory>,
    layout: Arc<Layout>,
    params: Params,
    previous: String,
    history: Vec<String>,
    /// `history` as the contexts memory looks up, joined once per decode:
    /// every finalist of a gesture asks for them.
    contexts: Vec<String>,
    leaning: f32,
    shift: Shift,
    retry: Option<Retry>,
}

/// What a decode reads beside the gesture, for a tool that replays traces.
#[derive(Debug, Clone)]
pub struct Language {
    pub lexicon: Arc<Lexicon>,
    pub affinities: Option<Arc<Affinities>>,
    pub grammar: Option<Arc<Grammar>>,
    /// The network, if it decides.
    pub neural: Option<Arc<Neural>>,
}

impl Decoding {
    /// Reads gestures as the keyboard would after this sentence, at the start of
    /// a session with an empty memory: the owner's learned words stay on the phone.
    #[must_use]
    pub fn replaying(language: &Language, layout: Arc<Layout>, params: Params, history: &[String]) -> Self {
        let leaning = history.iter().fold(LANGUAGE_START, |leaning, word| next_leaning(leaning, language.lexicon.languages(word)));
        Self {
            lexicon: Arc::clone(&language.lexicon),
            fresh: Vec::new(),
            affinities: language.affinities.clone(),
            grammar: language.grammar.clone(),
            neural: language.neural.clone(),
            memory: Arc::new(Memory::default()),
            layout,
            params,
            previous: history.last().map_or_else(|| SENTENCE_START.to_owned(), String::clone),
            history: history.to_vec(),
            contexts: contexts(history),
            leaning,
            shift: Shift::Off,
            retry: None,
        }
    }

    /// Everything the sentence says about a word: corpus affinity, agreement,
    /// the user's habit and the session's language. Swipes and taps share it.
    fn score(&self, previous: &str, history: &[String], contexts: &[String], word: &str) -> f32 {
        let languages = self.lexicon.languages(word);
        let habit = HABIT_WEIGHT * self.memory.habit_after(contexts, previous, word)
            + FAMILIAR_WEIGHT * self.memory.familiarity(word);
        self.language_fit(previous, history, word) + habit + language_tilt(languages, self.leaning)
    }

    /// What the language itself says of a word after this sentence: the corpus
    /// and the grammar, with nothing of this user.
    fn language_fit(&self, previous: &str, history: &[String], word: &str) -> f32 {
        let table = self.affinities.as_ref().map_or(0.0, |table| table.score(previous, word));
        table + self.agreement(history, word, self.lexicon.languages(word))
    }

    /// How well `next` follows `word` after the sentence `before`, in nats.
    fn fit_before(&self, before: &[String], word: &str, next: &str) -> f32 {
        let mut history = before.to_vec();
        history.extend(tokens(word));
        let previous = history.last().map_or(SENTENCE_START, String::as_str);
        self.params.context_weight * self.language_fit(previous, &history, next)
    }

    /// The alternative that `next` follows best, of the word that ends this
    /// sentence, and how many nats better than it follows that word. The first
    /// of equals wins, so that the same gestures always give the same words.
    /// `None` if the sentence does not end on `word`, which means it ended before
    /// it, or if changing the word would change the spacing.
    #[must_use]
    pub fn next_word_gain(&self, word: &str, alternatives: &[String], next: &str) -> Option<(usize, f32)> {
        let spaced = |text: &str| text.chars().next_back().is_some_and(|letter| !joins_next_word(letter));
        let said = tokens(word);
        if said.is_empty() || !spaced(word) {
            return None;
        }
        let before = self.history.strip_suffix(said.as_slice())?;
        let written = self.fit_before(before, word, next);
        let mut best: Option<(usize, f32)> = None;
        for (index, alternative) in alternatives.iter().enumerate().filter(|(_, alternative)| spaced(alternative)) {
            let gain = self.fit_before(before, alternative, next) - written;
            if best.is_none_or(|(_, top)| gain > top) {
                best = Some((index, gain));
            }
        }
        best
    }

    /// Agreement is French, and an English sentence is not bad French. So it
    /// counts in full from where a session starts down to none at a neutral
    /// leaning: a ramp rather than a switch, as one word moves the leaning a
    /// lot. It can also never cost a word that is only of the second language.
    fn agreement(&self, history: &[String], word: &str, languages: u8) -> f32 {
        let Some(grammar) = &self.grammar else {
            return 0.0;
        };
        let fit = grammar.score(history, word);
        let fit = if languages == SECOND_LANGUAGE { fit.max(0.0) } else { fit };
        GRAMMAR_WEIGHT * (self.leaning / LANGUAGE_START).clamp(0.0, 1.0) * fit
    }

    fn context(&self, word: &str) -> f32 {
        self.score(&self.previous, &self.history, &self.contexts, word)
    }

    /// Takes a word, stored lowercase, out of `words`, and gives back how it is
    /// written: `paris` is the lexicon's `Paris`.
    fn surface_of(&self, words: &mut Vec<String>, lower: &str) -> String {
        let found = words.iter().position(|known| known.to_lowercase() == lower).map(|index| words.remove(index));
        found.unwrap_or_else(|| self.lexicon.surface(lower).unwrap_or(lower).to_owned())
    }

    fn allowed(&self, candidate: &Candidate<'_>) -> bool {
        !self.memory.is_blocked(candidate.surface)
    }

    /// What the geometry finds. A blocked word costs no slot: it goes before the cut.
    fn geometry<'lexicon>(&self, lexicon: &'lexicon Lexicon, path: &[Sample], params: &Params, pool: usize) -> Vec<Candidate<'lexicon>> {
        let asked = pool + self.memory.blocked_count();
        let mut found = decode_in_context(&self.layout, lexicon, path, params, asked, |word| self.context(word)).unwrap_or_default();
        found.retain(|candidate| self.allowed(candidate));
        found.truncate(pool);
        found
    }

    /// Adds the network's reading to what the geometry found, if there is one.
    fn blended<'lexicon>(
        &self,
        lexicon: &'lexicon Lexicon,
        found: Vec<Candidate<'lexicon>>,
        reading: Option<&Reading>,
        params: &Params,
        mix: Mix,
    ) -> Vec<Candidate<'lexicon>> {
        let Some(reading) = reading else {
            return found;
        };
        let mut blended = reading.blend(lexicon, &found, params, mix, |word| self.context(word));
        blended.retain(|candidate| self.allowed(candidate));
        blended
    }

    /// The words this gesture may mean, best first.
    #[must_use]
    pub fn rank(&self, path: &[Sample]) -> Vec<String> {
        let extra = self.memory.extra_words();
        let reading = self.neural.as_ref().and_then(|neural| neural.read(&self.layout, path));
        let pool = if reading.is_some() { SUGGESTIONS.max(POOL) } else { SUGGESTIONS };
        let params = if reading.is_some() { lean(&self.params) } else { self.params };
        let found = self.geometry(&self.lexicon, path, &params, pool);
        let mix = Mix::shipped(&found);
        let mut ranked = self.blended(&self.lexicon, found, reading.as_ref(), &params, mix);
        ranked.truncate(SUGGESTIONS);
        if let Some(extra) = &extra {
            let found = self.geometry(extra, path, &params, pool);
            ranked.extend(self.blended(extra, found, reading.as_ref(), &params, mix));
            ranked.sort_by(best_first);
            ranked.truncate(SUGGESTIONS);
        }
        let mut words: Vec<String> = ranked.iter().map(|candidate| candidate.surface.to_owned()).collect();
        // A personal trace is a light vote: a close one takes the lead, and
        // a loose one only secures a place among the alternatives.
        let gesture = signature(path, self.layout.pitch());
        for (word, strength, count) in self.memory.trace_matches(&gesture).into_iter().rev() {
            let surface = self.surface_of(&mut words, &word);
            let leads = strength >= TRACE_LEADS || count >= TRACE_VOTES;
            words.insert(usize::from(!leads).min(words.len()), surface);
        }
        let fresh = self.fresh.iter().rev().find(|(word, shape)| !self.memory.is_blocked(word) && signature_distance(shape, &gesture) <= RETRY_REACH);
        if let Some((word, _)) = fresh {
            let surface = self.surface_of(&mut words, word);
            words.insert(0, surface);
        }
        if let Some(retry) = self.retry.as_ref().filter(|retry| retry.covers(&gesture)) {
            self.retried(&mut words, &retry.words);
        }
        words.truncate(SUGGESTIONS);
        words
    }

    /// A second try at a deleted gesture writes another word and keeps the deleted
    /// one first among the alternatives: the user may only have changed their mind.
    /// Once the tries or the other words run out, the ranking stands.
    fn retried(&self, words: &mut Vec<String>, deleted: &[String]) {
        let other = words.iter().position(|word| !deleted.contains(&word.to_lowercase()));
        let Some(other) = other.filter(|_| deleted.len() < RETRY_TRIES) else {
            return;
        };
        let other = words.remove(other);
        for word in deleted.iter().filter(|word| !self.memory.is_blocked(word)) {
            let surface = self.surface_of(words, word);
            words.insert(0, surface);
        }
        words.insert(0, other);
    }

    /// The word this gesture would give so far, in the case it would be written.
    #[must_use]
    pub fn preview(&self, path: &[Sample]) -> String {
        self.rank(path)
            .first()
            .map_or_else(String::new, |word| written(self.shift, &self.memory, self.grammar.as_deref(), word))
    }
}

/// The session's language after a word of these languages.
#[must_use]
pub fn next_leaning(leaning: f32, languages: u8) -> f32 {
    let evidence = match languages {
        FIRST_LANGUAGE => 1.0,
        SECOND_LANGUAGE => -1.0,
        _ => return leaning,
    };
    (leaning * LANGUAGE_MEMORY + evidence).clamp(-LANGUAGE_LIMIT, LANGUAGE_LIMIT)
}

/// How the session's language tilts a word: only a word of one language moves.
#[must_use]
pub fn language_tilt(languages: u8, leaning: f32) -> f32 {
    match languages {
        FIRST_LANGUAGE => LANGUAGE_TILT * leaning,
        SECOND_LANGUAGE => -LANGUAGE_TILT * leaning,
        _ => 0.0,
    }
}

fn icon_of(action: &Action) -> Icon {
    match action {
        Action::Shift => Icon::Shift,
        Action::Delete => Icon::Delete,
        Action::Enter => Icon::Enter,
        Action::Emoji => Icon::Emoji,
        Action::Cursor { forward: false } => Icon::CursorLeft,
        Action::Cursor { forward: true } => Icon::CursorRight,
        _ => Icon::None,
    }
}

/// Whether nothing glued to the start of a word makes it part of something longer: a
/// handle, a path, a number with its unit.
fn starts_word(before: Option<char>) -> bool {
    before.is_none_or(|letter| joins_next_word(letter) && !matches!(letter, '/' | '@' | '#'))
}

/// A word without its last character, as a person sees characters.
fn without_last_character(word: &str) -> String {
    let mut left: Vec<&str> = word.graphemes(true).collect();
    left.pop();
    left.concat()
}

/// Where `word` last stands in `text` before `end`, as whole tokens.
fn token_position(text: &[String], end: usize, word: &str) -> Option<usize> {
    let wanted = tokens(word);
    let before = text.get(..end)?;
    if wanted.is_empty() {
        return Some(end);
    }
    before.windows(wanted.len()).rposition(|tokens| tokens == wanted)
}

/// Whether these words still stand in `text`, in order. Other tokens may lie
/// between them, such as a tapped `l'`: only a missing word was erased.
fn holds_words(text: &[String], words: &[Learned]) -> bool {
    let mut end = text.len();
    for learned in words.iter().rev() {
        match token_position(text, end, &learned.word) {
            Some(at) => end = at,
            None => return false,
        }
    }
    true
}

/// Whether a capital stands after the first letter, which is the one a keyboard imposes.
fn has_inner_capital(word: &str) -> bool {
    word.chars().skip(1).any(char::is_uppercase)
}

fn attaches_to_word(text: &str) -> bool {
    matches!(text, "," | "." | ")" | "]" | "}")
}

impl Engine {
    #[must_use]
    pub fn new() -> Self {
        Self {
            lexicon: None,
            affinities: None,
            grammar: None,
            trace_key: None,
            memory_key: None,
            layout_traced: false,
            next_words: None,
            predictions: Vec::new(),
            failed_gesture: None,
            memory: Arc::new(Memory::default()),
            leaning: LANGUAGE_START,
            pending: None,
            retry: None,
            held: Held::Nothing,
            screenshots: false,
            tracing: false,
            neural: None,
            neural_decides: false,
            autocorrect: true,
            fresh: Vec::new(),
            learned: Vec::new(),
            recent_swipes: Vec::new(),
            cursor_moved: false,
            unsettled: false,
            unsaved: None,
            word_shift: Shift::default(),
            undo: None,
            memory_changed: false,
            typing: None,
            corrected: None,
            protected: Vec::new(),
            tap_point: [0.0, 0.0],
            catalog: None,
            recents: Vec::new(),
            search: None,
            params: Params::default(),
            alphabet: Alphabet::default(),
            layer: Layer::default(),
            height_scale: 1.0,
            board: None,
            width: 0.0,
            screen_height: 0.0,
            density: 1.0,
            field: Field::default(),
            shift: Shift::default(),
            spacing: Spacing::default(),
            before: String::with_capacity(MIRROR_BYTES),
            after: String::with_capacity(MIRROR_BYTES),
            hovered: None,
            cursor: 0,
            expected_selections: Vec::new(),
            selection: (0, 0),
            last_word: None,
            touch: Touch::Idle,
            pointer: None,
            deadline: None,
            pressed: -1,
            last_up: None,
            last_shift_tap: None,
            last_space_tap: None,
            remote: false,
            focus: None,
            column: 0.0,
            sticky: false,
            bar_filled: [false; BAR_SLOTS],
            out: Vec::new(),
        }
    }

    /// Taps work before the lexicon arrives (X-9).
    pub fn set_lexicon(&mut self, lexicon: Arc<Lexicon>) {
        self.lexicon = Some(lexicon);
    }

    pub fn set_language(&mut self, affinities: Arc<Affinities>, grammar: Arc<Grammar>, next_words: Arc<NextWords>) {
        self.affinities = Some(affinities);
        self.grammar = Some(grammar);
        self.next_words = Some(next_words);
    }

    /// Gestures work without it: the geometry then answers alone.
    pub fn set_neural(&mut self, neural: Arc<Neural>) {
        self.neural = Some(neural);
    }

    pub fn set_trace_key(&mut self, key: [u8; KEY_BYTES]) {
        self.trace_key = Some(key);
    }

    pub fn set_memory_key(&mut self, key: [u8; KEY_BYTES]) {
        self.memory_key = Some(key);
    }

    pub fn set_catalog(&mut self, catalog: Arc<Catalog>) {
        self.catalog = Some(catalog);
    }

    /// The lexicon, once it has loaded.
    #[must_use]
    pub fn lexicon(&self) -> Option<Arc<Lexicon>> {
        self.lexicon.clone()
    }

    /// A new engine after a panic: everything it was configured with, and no
    /// state. The keyboard keeps working, and memory returns at the next opening.
    #[must_use]
    pub fn recovered(&self) -> Self {
        let mut engine = Self {
            lexicon: self.lexicon.clone(),
            affinities: self.affinities.clone(),
            grammar: self.grammar.clone(),
            next_words: self.next_words.clone(),
            catalog: self.catalog.clone(),
            trace_key: self.trace_key,
            memory_key: self.memory_key,
            recents: self.recents.clone(),
            alphabet: self.alphabet,
            height_scale: self.height_scale,
            neural: self.neural.clone(),
            neural_decides: self.neural_decides,
            autocorrect: self.autocorrect,
            tracing: self.tracing,
            screenshots: self.screenshots,
            remote: self.remote,
            // A panic must not open a secret field: its rules outlive the crash.
            field: self.field,
            layer: self.field.base_layer(),
            ..Self::new()
        };
        engine.step(Event::Resize { width: self.width, screen_height: self.screen_height, density: self.density });
        engine.out.clear();
        engine
    }

    pub fn step(&mut self, event: Event) -> Step {
        match event {
            Event::Resize { width, screen_height, density } => {
                self.layout_traced = false;
                self.width = width;
                self.screen_height = screen_height;
                self.density = density;
                self.rebuild();
            }
            Event::Hover { x, y } => self.hover(x, y),
            Event::HeightScale { scale } => {
                if (scale - self.height_scale).abs() > f32::EPSILON {
                    self.height_scale = scale;
                    self.layout_traced = false;
                    self.rebuild();
                }
            }
            Event::ForgetAll => {
                self.memory = Arc::new(Memory::default());
                if self.held == Held::Everything {
                    self.held = Held::Waiting;
                }
                self.memory_key = None;
                self.memory_changed = false;
                self.unsaved = None;
                self.pending = None;
                self.retry = None;
                self.last_word = None;
                self.wipe_learned();
                self.wipe_fresh();
                self.wipe_failed_gesture();
                self.drop_undo();
                self.recents.clear();
                self.protected.clear();
                self.clear_suggestions();
            }
            Event::Shown { field, before, after, start, end } => {
                replace_wiped(&mut self.after, if field.allows_reading() { after } else { String::new() });
                self.shown(field, before, (start, end));
            }
            Event::Hidden => self.hidden(),
            Event::Screenshots { allowed } => self.screenshots = allowed,
            Event::Neural { deciding } => self.neural_decides = deciding,
            Event::AutoCorrect { on } => self.autocorrect = on,
            Event::Traces { on } => self.tracing = on,
            Event::Alphabet { qwerty } => {
                let alphabet = if qwerty { Alphabet::Qwerty } else { Alphabet::Azerty };
                if alphabet != self.alphabet {
                    self.alphabet = alphabet;
                    self.layout_traced = false;
                    self.rebuild();
                }
            }
            Event::Down { pointer, x, y, t } => self.down(pointer, x, y, t),
            Event::Move { pointer, x, y, t } => {
                if self.pointer == Some(pointer) {
                    self.moved(x, y, t);
                }
            }
            Event::Up { pointer, x, y, t } => {
                if self.pointer == Some(pointer) {
                    self.lifted(x, y, t);
                }
            }
            Event::Cancel => self.cancel(),
            Event::Deadline { t } => self.deadline_passed(t),
            Event::Selection { start, end } => self.selection_changed(start, end),
            Event::Context { before, after } => {
                if self.held != Held::Nothing && self.field.allows_reading() {
                    replace_wiped(&mut self.before, before);
                    replace_wiped(&mut self.after, after);
                    self.settle_learned();
                }
                self.refresh_shift();
            }
            Event::Text { text } => self.pick(&text),
            Event::DeleteOne => self.delete_one(),
            Event::Recents { items } => self.recents = items,
            Event::Session { unix } => self.trace(format!("S\t{unix}")),
            Event::LanguageReady => {
                if self.typing.is_none() && self.last_word.is_none() {
                    self.clear_suggestions();
                }
            }
            Event::OpenEmojiSearch => self.open_search(),
            Event::CloseEmojiPanel => {
                self.close_search();
                self.out.push(Command::EmojiPanel { on: false, recents: Vec::new() });
            }
            Event::HoverEnd { x, y, t } => self.hover_ended(x, y, t),
            Event::ToneChosen { variant, variants } => self.tone_chosen(variant, variants),
            Event::Remote { on } => self.set_remote(on),
            Event::ArrowKey { arrow } => self.arrow(arrow),
            Event::CentreKey { down, t } => self.ok(down, t),
            Event::BackKey => self.back(),
        }
        self.after_step()
    }

    fn after_step(&mut self) -> Step {
        self.settle_focus();
        if matches!(self.touch, Touch::Idle) {
            self.deadline = None;
        }
        Step {
            commands: std::mem::take(&mut self.out),
            deadline: self.deadline,
        }
    }

    fn rebuild(&mut self) {
        if self.width <= 0.0 {
            return;
        }
        let screen = Screen { width: self.width, height: self.screen_height, density: self.density };
        let stood = self.focused_key_point();
        let board = Board::laid_out(self.alphabet, self.layer, self.field.purpose(), screen, self.height_scale, self.remote);
        let shifted = self.shift != Shift::Off;
        let keys = board
            .keys
            .iter()
            .map(|key| DrawnKey {
                x: key.x,
                y: key.y,
                width: key.width,
                height: key.height,
                label: match icon_of(&key.action) {
                    Icon::None if shifted => key.label.to_uppercase(),
                    Icon::None => key.label.clone(),
                    _ => String::new(),
                },
                hint: key.hint.clone(),
                icon: icon_of(&key.action),
                is_pill: matches!(key.action, Action::Enter | Action::Layer(_)),
                is_function: !matches!(key.action, Action::Text(_) | Action::Space),
            })
            .collect();
        self.out.push(Command::Keys {
            height: board.height,
            bar_height: self.bar_height(),
            keys,
        });
        self.board = Some(board);
        self.send_look();
        self.refocus(stood);
    }

    fn send_look(&mut self) {
        let shift = match self.shift {
            Shift::Off => ShiftLook::Off,
            Shift::Auto | Shift::OneShot => ShiftLook::On,
            Shift::Locked => ShiftLook::Locked,
        };
        self.out.push(Command::Look { pressed: self.pressed, shift });
    }

    fn shown(&mut self, field: Field, before: String, selection: (u32, u32)) {
        // A restarted field gets no `Hidden`, and nothing may cross to the next one.
        self.confirm_pending();
        self.drop_undo();
        self.retry = None;
        self.failed_gesture = None;
        self.field = field;
        self.wipe_recent_swipes();
        self.wipe_learned();
        self.unsettled = false;
        self.out.push(Command::ProtectScreen { on: !self.screenshots || !field.allows_reading() });
        self.leaning = LANGUAGE_START;
        replace_wiped(&mut self.before, if field.allows_reading() { before } else { String::new() });
        if self.held == Held::Nothing {
            self.held = Held::Waiting;
        }
        self.cursor = selection.1;
        self.selection = selection;
        self.expected_selections.clear();
        self.end_word();
        self.layer = field.base_layer();
        self.touch = Touch::Idle;
        self.pointer = None;
        self.sticky = false;
        self.focus = None;
        self.shift = Shift::Off;
        self.refresh_shift();
        self.rebuild();
        self.clear_suggestions();
    }

    fn hidden(&mut self) {
        self.cancel();
        // What backspace left of a word was never chosen, so closing keeps nothing of it.
        if !self.typing.as_ref().is_some_and(|typing| typing.remnant) {
            self.finish_typing_literal();
        }
        self.confirm_pending();
        self.save_memory();
        self.release_memory();
        // Before the wipe, which takes the query: the shell must hear the row closing.
        self.close_search();
        self.forget_text();
        self.out.push(Command::EmojiPanel { on: false, recents: Vec::new() });
    }

    /// Lets go of what was learned: it stays in RAM only while the keyboard shows.
    fn release_memory(&mut self) {
        self.held = Held::Nothing;
        self.memory = Arc::new(Memory::default());
    }

    /// Reads saved memory for this engine, with the lexicon as it is now. It
    /// needs no lock on the engine, so a long memory never delays a tap.
    pub fn memory_reader(&self) -> impl Fn(&str) -> Memory + use<> {
        let known = self.known();
        move |text| Memory::parse(text, &known)
    }

    /// Takes memory read for this opening. Until it arrives nothing is saved,
    /// or an empty memory would replace the real one.
    pub fn adopt_memory(&mut self, memory: Memory) {
        if self.held == Held::Waiting {
            self.memory = Arc::new(memory);
            self.held = Held::Everything;
            // Those uses went into the memory just replaced: taking them back
            // from this one would remove counts they never added.
            self.wipe_learned();
        }
    }

    #[cfg(test)]
    fn import_for_test(&mut self, text: &str) {
        self.memory = Arc::new(self.memory_reader()(text));
    }

    /// Reads and takes saved memory.
    pub fn load_memory(&mut self, text: &str) {
        let memory = self.memory_reader()(text);
        self.adopt_memory(memory);
    }

    /// Forgets the word in progress and any space owed after it.
    fn end_word(&mut self) {
        self.spacing = Spacing::None;
        self.last_word = None;
        self.typing = None;
        self.corrected = None;
    }

    /// Wipes everything this session read or typed, once the keyboard is closed.
    fn forget_text(&mut self) {
        self.before.zeroize();
        self.after.zeroize();
        self.protected.zeroize();
        if let Some(query) = self.search.as_mut() {
            query.zeroize();
        }
        self.search = None;
        self.predictions.clear();
        self.predictions.zeroize();
        if let Some(mut corrected) = self.corrected.take() {
            corrected.typed.zeroize();
            corrected.written.zeroize();
        }
        self.wipe_failed_gesture();
        if let Some(mut retry) = self.retry.take() {
            retry.words.zeroize();
            retry.gesture.fill([0.0; 2]);
        }
        self.wipe_fresh();
        self.wipe_learned();
        self.unsettled = false;
        self.tap_point = [0.0; 2];
        self.drop_undo();
        if let Some(mut typing) = self.typing.take() {
            typing.text.zeroize();
            typing.taps.fill([0.0; 2]);
            typing.offered.zeroize();
        }
        if let Some(mut word) = self.last_word.take() {
            word.text.zeroize();
            word.alternatives.zeroize();
            word.gesture.fill(BLANK_SAMPLE);
            if let Some(mut revision) = word.revision.take() {
                revision.old.zeroize();
                revision.new.zeroize();
            }
        }
        if let Some(mut pending) = self.pending.take() {
            pending.written.zeroize();
            pending.previous.zeroize();
            pending.history.zeroize();
            if let Some(gesture) = pending.failed_gesture.as_mut() {
                gesture.fill(BLANK_SAMPLE);
            }
        }
    }

    fn wipe_fresh(&mut self) {
        self.wipe_recent_swipes();
        for (word, shape) in &mut self.fresh {
            word.zeroize();
            shape.fill([0.0; 2]);
        }
        self.fresh.clear();
    }

    fn wipe_learned(&mut self) {
        self.learned.iter_mut().for_each(Learned::wipe);
        self.learned.clear();
    }

    fn wipe_failed_gesture(&mut self) {
        if let Some(mut gesture) = self.failed_gesture.take() {
            gesture.fill(BLANK_SAMPLE);
        }
    }

    fn cancel(&mut self) {
        if matches!(self.touch, Touch::Gesture { .. }) {
            self.out.push(Command::Trail { on: false });
        }
        if matches!(self.touch, Touch::Popup { .. }) {
            self.hide_popup();
        }
        self.touch = Touch::Idle;
        self.pointer = None;
        self.sticky = false;
        self.press(-1);
    }

    fn press(&mut self, key: i32) {
        if self.pressed != key {
            self.pressed = key;
            self.send_look();
        }
    }

    fn hide_popup(&mut self) {
        self.out.push(Command::Popup {
            x: 0.0,
            y: 0.0,
            item_width: 0.0,
            selected: -1,
            items: Vec::new(),
        });
    }

    /// The word at the end of `text`, or the sentence start. The tail is enough,
    /// and a long field must not cost a walk over all of it.
    fn last_token(&self, text: &str) -> String {
        if opens_sentence(text, self.owes_space(text), self.grammar.as_deref()) {
            return SENTENCE_START.to_owned();
        }
        let start = text.char_indices().rev().nth(CONTEXT_CHARS - 1).map_or(0, |(index, _)| index);
        tokens(text.get(start..).unwrap_or(text)).pop().unwrap_or_else(|| SENTENCE_START.to_owned())
    }

    /// Whether a phantom space stands after `text`, which only the full mirror can have.
    fn owes_space(&self, text: &str) -> bool {
        self.spacing == Spacing::Phantom && text.len() == self.before.len()
    }

    /// The text a gesture follows: what backspace left of a word is about to go.
    fn settled(&self) -> &str {
        let remnant = self.typing.as_ref().filter(|typing| typing.remnant).map_or(0, |typing| typing.text.len());
        self.before.get(..self.before.len().saturating_sub(remnant)).unwrap_or(&self.before)
    }

    /// The word before the cursor, or the sentence start.
    fn previous_token(&self) -> String {
        self.last_token(&self.before)
    }

    /// Asks the shell for the text around the cursor. A secret field is never read.
    fn request_context(&mut self) {
        if self.field.allows_reading() {
            self.out.push(Command::RequestContext);
        }
    }

    /// Asks whether the lexicon has a word, independently of the engine.
    fn known(&self) -> impl Fn(&str) -> bool + use<> {
        let lexicon = self.lexicon.clone();
        move |word| lexicon.as_ref().is_some_and(|words| words.contains(word))
    }

    /// Learns the waiting word, now that it was kept.
    fn confirm_pending(&mut self) {
        let Some(kept) = self.pending.take() else {
            return;
        };
        self.retry = None;
        let word = kept.written.to_lowercase();
        let known = self.known();
        let was_blocked = self.memory.is_blocked(&word);
        let memory = Arc::make_mut(&mut self.memory);
        memory.learn_after(&kept.history, &kept.previous, &word, known);
        let lifted_block = was_blocked && !memory.is_blocked(&word);
        // A sentence start capitalises anything, so only inner capitals count there.
        let starts_sentence = kept.previous == SENTENCE_START;
        let wrote_form = !kept.imposed && (!starts_sentence || has_inner_capital(&kept.written));
        let earlier_form = memory.saved_form(&word);
        if wrote_form {
            memory.set_form(&kept.written);
        }
        self.memory_changed = true;
        let mut taught: Vec<Vec<[f32; 2]>> =
            kept.taught.into_iter().filter(|(chosen, _)| *chosen == word).map(|(_, shape)| shape).collect();
        if let Some(last) = self.recent_swipes.last_mut().filter(|swipe| swipe.word == kept.previous && swipe.next.is_none()) {
            last.next = Some(word.clone());
        }
        if self.cursor_moved
            && kept.failed_gesture.is_none()
            && let Some(replaced) = self.take_replaced_swipe(&kept.previous, &word)
        {
            taught.extend(self.apply_replacement(replaced, &kept.written));
        }
        if let Some(failed) = kept.failed_gesture {
            if self.gesture_fits(&kept.written, &failed) {
                self.trace(format!("F\t{}", kept.written));
                taught.extend(self.teach(&kept.written, &failed));
            } else {
                self.trace("M".to_owned());
            }
        }
        if self.field.allows_learning() {
            if self.learned.len() >= UNLEARNABLE_WORDS {
                self.learned.remove(0).wipe();
            }
            let (imposed, leaning_before) = (kept.imposed, kept.leaning_before);
            self.learned.push(Learned { previous: kept.previous, history: kept.history, word, lifted_block, wrote_form, earlier_form, taught, imposed, leaning_before });
        }
    }

    /// Puts `written` in memory in place of the word kept last, in the same place
    /// of the same sentence, leaving memory as if that word had never been there.
    fn relearn(&mut self, written: &str) {
        let Some(last) = self.learned.pop() else {
            return;
        };
        let (previous, history, imposed) = (last.previous.clone(), last.history.clone(), last.imposed);
        let leaning_before = last.leaning_before;
        self.take_back(vec![last]);
        let following = self.pending.take();
        self.pending = Some(Pending { previous, history, written: written.to_owned(), imposed, failed_gesture: None, taught: Vec::new(), leaning_before });
        self.confirm_pending();
        self.pending = following;
        self.leaning = leaning_before;
        self.update_leaning(written);
    }

    /// Replaces the word just written, if the word about to follow it fits one of
    /// its alternatives far better. This comes before the next word is written, so
    /// that the field never shows the pair to fix, and memory and traces see only
    /// the final word.
    fn revise_last(&mut self, decoding: &Decoding, next: &str) -> Option<Revision> {
        let word = self.last_word.as_ref().filter(|word| {
            word.revisable
                && word.revision.is_none()
                && self.field.allows_learning()
                && self.spacing == Spacing::Phantom
                && self.before.ends_with(&word.text)
                && self.learned.last().is_some_and(|learned| learned.word == word.text.to_lowercase())
        })?;
        let (index, gain) = decoding.next_word_gain(&word.text, &word.alternatives, next)?;
        let new = word.alternatives.get(index).filter(|_| gain > NEXT_WORD_MARGIN)?.clone();
        let old = word.text.clone();
        self.trace(format!("R\t{old}\t{new}"));
        self.delete_units(utf16_len(&old));
        self.insert_text(&new);
        if let Some(swipe) = self.recent_swipes.last_mut() {
            swipe.word = new.to_lowercase();
        }
        self.relearn(&new);
        Some(Revision { old, new })
    }

    /// Puts back the word a revision replaced. The bar offers it: backspace always takes
    /// a letter, of the last word.
    fn revert_revision(&mut self) -> bool {
        let Some(word) = self.last_word.as_mut() else {
            return false;
        };
        let Some(revision) = word.revision.take() else {
            return false;
        };
        word.revisable = false;
        let next = word.text.clone();
        let revised = format!("{} {next}", revision.new);
        let consistent = self.before.ends_with(&revised)
            && self.pending.as_ref().is_some_and(|pending| pending.written == next)
            && self.learned.last().is_some_and(|learned| learned.word == revision.new.to_lowercase());
        if !consistent {
            return false;
        }
        self.trace(format!("R\t{}\t{}", revision.new, revision.old));
        self.delete_units(utf16_len(&revised));
        self.insert_text(&format!("{} {next}", revision.old));
        self.relearn(&revision.old);
        let (previous, history, leaning_before) = (self.token_before(&next), self.history(&next), self.leaning);
        self.update_leaning(&next);
        if let Some(pending) = self.pending.as_mut() {
            pending.previous = previous;
            pending.history = history;
            pending.leaning_before = leaning_before;
        }
        true
    }

    /// The swiped word that `word`, just confirmed after `previous`, took the place of.
    /// Its neighbours must both match, and only one word may: in doubt, nothing is taught.
    fn take_replaced_swipe(&mut self, previous: &str, word: &str) -> Option<RecentSwipe> {
        let next = tokens(&self.after).into_iter().next();
        let fits = |swipe: &RecentSwipe| swipe.previous == previous && swipe.word != word && swipe.next == next;
        let mut found = self.recent_swipes.iter().enumerate().filter(|(_, swipe)| fits(swipe)).map(|(index, _)| index);
        let index = found.next().filter(|_| found.next().is_none())?;
        Some(self.recent_swipes.remove(index))
    }

    /// Treats a word replaced with the cursor as the correction of its gesture, or as a
    /// change of mind if the gesture cannot mean the new word. Memory forgets the old word.
    fn apply_replacement(&mut self, mut replaced: RecentSwipe, written: &str) -> Option<Vec<[f32; 2]>> {
        self.cursor_moved = false;
        let known = self.known();
        let new = written.to_lowercase();
        let memory = Arc::make_mut(&mut self.memory);
        memory.unlearn(&replaced.history, &replaced.previous, &replaced.word, &known);
        if let Some(next) = &replaced.next {
            memory.move_pair(&replaced.word, &new, next);
        }
        self.memory_changed = true;
        let taught = if self.gesture_fits(written, &replaced.gesture) {
            self.trace(format!("F\t{written}\t{}", replaced.word));
            self.teach(written, &replaced.gesture)
        } else {
            self.trace(format!("M\t{}", replaced.word));
            None
        };
        replaced.wipe();
        taught
    }

    fn wipe_recent_swipes(&mut self) {
        for swipe in &mut self.recent_swipes {
            swipe.wipe();
        }
        self.recent_swipes.clear();
    }

    /// Remembers a word just written by a gesture.
    fn note_swipe(&mut self, gesture: &[Sample]) {
        self.cursor_moved = false;
        let Some(pending) = self.pending.as_ref().filter(|_| self.field.allows_learning()) else {
            return;
        };
        let (written, previous) = (pending.written.to_lowercase(), pending.previous.clone());
        let swipe = RecentSwipe {
            word: pending.written.to_lowercase(),
            previous: pending.previous.clone(),
            history: pending.history.clone(),
            next: None,
            gesture: gesture.to_vec(),
        };
        if let Some(last) = self.recent_swipes.last_mut().filter(|swipe| swipe.word == previous) {
            last.next = Some(written);
        }
        if self.recent_swipes.len() >= RECENT_SWIPES {
            self.recent_swipes.remove(0).wipe();
        }
        self.recent_swipes.push(swipe);
    }

    /// Files a gesture as the user's own trace for the word it really meant, and
    /// gives back what was filed, to take it back if the word is erased.
    fn teach(&mut self, word: &str, gesture: &[Sample]) -> Option<Vec<[f32; 2]>> {
        let pitch = self.layout()?.pitch();
        if !self.field.allows_learning() || gesture.len() < 2 {
            return None;
        }
        let shape = signature(gesture, pitch);
        if self.fresh.len() >= FRESH_CHOICES {
            self.fresh.remove(0).0.zeroize();
        }
        self.fresh.push((word.to_lowercase(), shape.clone()));
        Arc::make_mut(&mut self.memory).add_trace(word, shape.clone());
        self.memory_changed = true;
        // A chat app keeps the keyboard open for hours, so waiting for it
        // to close would lose what the user just taught.
        self.save_memory();
        Some(shape)
    }

    /// Takes back gestures filed for a word that did not stay.
    fn take_back_traces<'a>(&mut self, word: &str, shapes: impl IntoIterator<Item = &'a [[f32; 2]]>) {
        for shape in shapes {
            self.fresh.retain(|(fresh_word, fresh_shape)| fresh_word != word || fresh_shape != shape);
            Arc::make_mut(&mut self.memory).remove_trace(word, shape);
            self.memory_changed = true;
        }
    }

    /// Takes back what earlier picks taught for this gesture: a new pick rejects them.
    fn take_back_other_picks(&mut self, chosen: &str) {
        let lower = chosen.to_lowercase();
        let Some(pending) = self.pending.as_mut() else {
            return;
        };
        let (kept, rejected) = std::mem::take(&mut pending.taught).into_iter().partition(|(word, _)| *word == lower);
        pending.taught = kept;
        for (word, shape) in &rejected as &Vec<(String, Vec<[f32; 2]>)> {
            self.take_back_traces(word, [shape.as_slice()]);
        }
    }

    /// Drops the word waiting to be kept: it was rejected, and whatever the bar
    /// taught for it goes too.
    fn drop_pending(&mut self) {
        if let Some(pending) = self.pending.take() {
            for (word, shape) in &pending.taught {
                self.take_back_traces(word, [shape.as_slice()]);
            }
        }
    }

    /// Remembers a deleted word, so the same gesture does not give it again.
    fn note_retry(&mut self, word: &str, gesture: &[Sample]) {
        let Some(pitch) = self.layout().map(|layout| layout.pitch()) else {
            return;
        };
        if gesture.len() < 2 {
            return;
        }
        let shape = signature(gesture, pitch);
        match self.retry.as_mut().filter(|known| known.covers(&shape)) {
            Some(known) if known.words.len() < RETRY_TRIES => known.words.push(word.to_lowercase()),
            Some(_) => {}
            None => self.retry = Some(Retry { words: vec![word.to_lowercase()], gesture: shape }),
        }
    }

    /// The retry this gesture carries on, which writing its word must not end.
    fn take_retry_of(&mut self, path: &[Sample]) -> Option<Retry> {
        let shape = signature(path, self.layout()?.pitch());
        self.retry.take().filter(|retry| retry.covers(&shape))
    }

    fn update_leaning(&mut self, word: &str) {
        let languages = self.lexicon.as_ref().map_or(0, |lexicon| lexicon.languages(word));
        self.leaning = next_leaning(self.leaning, languages);
    }

    /// Queues a finished word for learning, and learns the one before it.
    fn remember(&mut self, previous: String, history: Vec<String>, written: &str) {
        self.confirm_pending();
        // Any word but another try at the gesture moves on from it, even where
        // nothing is kept: a word deleted on a change of mind must not stay punished.
        self.retry = None;
        let failed_gesture = self.failed_gesture.take();
        let imposed = self.capitals_are_imposed(written);
        self.word_shift = Shift::Off;
        if self.field.allows_learning() {
            let leaning_before = self.leaning;
            self.update_leaning(written);
            self.pending = Some(Pending { previous, history, written: written.to_owned(), imposed, failed_gesture, taught: Vec::new(), leaning_before });
        }
    }

    /// Whether the keyboard chose these capitals, so that they say nothing about
    /// the word. Only a real mix of cases survives automatic capitals.
    fn capitals_are_imposed(&self, written: &str) -> bool {
        let mixed = has_inner_capital(written) && written.chars().any(char::is_lowercase);
        self.shift == Shift::Locked || self.word_shift == Shift::Locked || (self.word_shift == Shift::Auto && !mixed)
    }

    /// Whether a deleted gesture can have meant this word: it must start and
    /// end near the word's first and last keys, and pass its letters in order.
    /// Otherwise the user changed their mind, and teaching the word would spoil
    /// the gesture.
    fn gesture_fits(&self, word: &str, gesture: &[Sample]) -> bool {
        let Some(layout) = self.layout() else {
            return false;
        };
        let keys = fold(word);
        let near = |letter: Option<&char>, sample: Option<&Sample>| match (letter.and_then(|&l| layout.center(l)), sample) {
            (Some([x, y]), Some(point)) => (x - point.x).hypot(y - point.y) <= TEACH_REACH_KEYS * layout.pitch(),
            _ => false,
        };
        near(keys.first(), gesture.first()) && near(keys.last(), gesture.last())
            && fits_gesture(layout, word, gesture, &self.params)
    }

    /// Queues a word that already ends the mirror.
    fn remember_written(&mut self, written: &str) {
        self.remember(self.token_before(written), self.history(written), written);
    }

    fn save_memory(&mut self) {
        if let Some(key) = self.memory_key.filter(|_| self.memory_changed && self.held == Held::Everything) {
            self.memory_changed = false;
            self.unsaved = Some((Arc::clone(&self.memory), key));
            self.out.push(Command::SaveMemory);
        }
    }

    /// Hands over memory to seal. Sealing it all takes time, so the shell does
    /// this away from the typing thread, and only the latest copy counts.
    pub fn take_unsaved(&mut self) -> Option<(Arc<Memory>, [u8; KEY_BYTES])> {
        self.unsaved.take()
    }

    /// Fills the bar with what comes next, or empties it inside a word.
    fn clear_suggestions(&mut self) {
        self.refresh_shift();
        let between_words = self.spacing == Spacing::Phantom
            || self.before.is_empty()
            || self.before.ends_with(|c: char| c.is_whitespace() || matches!(c, '\'' | '’'));
        self.predictions = match (&self.next_words, between_words && self.field.allows_suggestions()) {
            (Some(next_words), true) => {
                let previous = self.previous_token();
                let mut words = self.memory.phrases(&self.history(""), &previous);
                for word in next_words.after(&previous) {
                    if !words.iter().any(|known| known.split(' ').next() == Some(word.as_str())) {
                        words.push(word);
                    }
                }
                words.retain(|word| !self.memory.is_blocked(word));
                words.truncate(BAR_SLOTS);
                words
            }
            _ => Vec::new(),
        };
        let cased: Vec<String> = self.predictions.iter().map(|word| self.apply_case(word)).collect();
        self.predictions = cased;
        let shown = self.predictions.clone();
        self.show_alternatives(&shown);
    }

    fn refresh_shift(&mut self) {
        if self.shift == Shift::Locked {
            return;
        }
        let next = self.automatic_shift(&self.before);
        if self.shift != next && self.shift != Shift::OneShot {
            self.set_shift(next);
        }
    }

    /// The capitals the field asks for after `text`.
    fn automatic_shift(&self, text: &str) -> Shift {
        let flags = self.field.input_type;
        let auto = self.field.is_text()
            && !self.field.is_password()
            && !self.field.is_address()
            && (flags & android::CAP_CHARACTERS != 0
                || (flags & android::CAP_SENTENCES != 0 && opens_sentence(text, self.owes_space(text), self.grammar.as_deref()))
                || (flags & android::CAP_WORDS != 0 && text.chars().next_back().is_none_or(char::is_whitespace)));
        if auto { Shift::Auto } else { Shift::Off }
    }

    fn set_shift(&mut self, shift: Shift) {
        let relabel = (self.shift == Shift::Off) != (shift == Shift::Off);
        self.shift = shift;
        if relabel {
            self.rebuild();
        } else {
            self.send_look();
        }
    }

    fn consume_shift(&mut self) {
        if matches!(self.shift, Shift::Auto | Shift::OneShot) {
            self.set_shift(Shift::Off);
        }
    }

    fn key(&self, index: usize) -> Option<&crate::board::Key> {
        self.board.as_ref().and_then(|board| board.keys.get(index))
    }

    fn layout(&self) -> Option<&Arc<Layout>> {
        self.board.as_ref()?.layout.as_ref()
    }

    fn bar_height(&self) -> f32 {
        BAR_DP * self.density
    }

    fn down(&mut self, pointer: i32, x: f32, y: f32, t: u64) {
        if self.sticky {
            // A finger on the screen ends what the remote left open.
            self.cancel();
        }
        if self.pointer.is_some() {
            if !matches!(self.touch, Touch::Key { .. }) {
                return;
            }
            // Rollover: a second finger completes the first tap (G-4).
            if let Touch::Key { key, down, .. } = self.touch {
                self.tap(key, down, t);
            }
            self.touch = Touch::Idle;
        }
        self.pointer = Some(pointer);
        if y < 0.0 {
            self.touch = Touch::SearchRow { x };
            return;
        }
        if y < self.bar_height() {
            self.touch = Touch::Bar { x };
            if self.slot_word(x).is_some() {
                self.deadline = Some(t.saturating_add(LONG_PRESS_MS));
            }
            return;
        }
        let Some(key) = self.board.as_ref().and_then(|board| board.key_at(x, y)) else {
            return;
        };
        self.drop_undo();
        self.out.push(Command::Vibrate { kind: Haptic::Tap });
        self.press(i32::try_from(key).unwrap_or(-1));
        let action = self.key(key).map(|k| k.action.clone());
        self.deadline = match action {
            Some(Action::Delete | Action::Cursor { .. }) => Some(t.saturating_add(DELETE_DELAY_MS)),
            Some(Action::Space | Action::Shift) => Some(t.saturating_add(MENU_PRESS_MS)),
            Some(Action::Text(_)) => Some(t.saturating_add(LONG_PRESS_MS)),
            _ => None,
        };
        let width = self.board.as_ref().map_or(1.0, |board| board.key_width);
        let slop = gesture_slop(self.last_up.map(|last| t.saturating_sub(last))) * width;
        self.touch = Touch::Key {
            key,
            down: (x, y),
            slop,
            path: vec![Sample { x, y, t_ms: 0 }],
            start: t,
        };
        if action == Some(Action::Shift) {
            let prior = self.shift;
            if self.last_shift_tap.is_some_and(|last| t.saturating_sub(last) < DOUBLE_TAP_MS) {
                self.set_shift(Shift::Locked);
                self.last_shift_tap = None;
                self.touch = Touch::ShiftDrag { prior: Shift::Locked };
                self.deadline = None;
            } else {
                self.touch = Touch::ShiftDrag { prior };
            }
        }
    }

    fn moved(&mut self, x: f32, y: f32, t: u64) {
        let density = self.density;
        match &mut self.touch {
            Touch::Key { path, start, .. } | Touch::Popup { path, start, .. } | Touch::Gesture { path, start } => {
                path.push(sample_at(x, y, t, *start));
            }
            Touch::Cursor { anchor } => {
                let step = CURSOR_STEP_DP * density;
                let steps = ((x - *anchor) / step).trunc() as i32;
                if steps != 0 {
                    *anchor += steps as f32 * step;
                    self.move_cursor(steps);
                }
            }
            Touch::DeleteSwipe { anchor, words, base_cursor } => {
                let travel = ((*anchor - x) - DELETE_SWIPE_DP * density).max(0.0);
                let wanted = ((travel / (DELETE_WORD_DP * density)) as u32).saturating_add(1);
                if wanted != *words {
                    *words = wanted;
                    let base = *base_cursor;
                    self.select_words(wanted, base);
                }
            }
            Touch::ShiftDrag { .. }
            | Touch::Idle
            | Touch::Bar { .. }
            | Touch::SearchRow { .. }
            | Touch::Forget { .. }
            | Touch::Step { .. }
            | Touch::Repeat { .. } => {}
        }
        match self.touch {
            Touch::Key { .. } => self.moved_on_key(x, y, t),
            Touch::Popup { .. } => self.moved_in_popup(x, y),
            _ => {}
        }
    }

    fn can_gesture(&self) -> bool {
        self.layer == Layer::Alpha && self.field.allows_gestures()
    }

    /// Decides what a finger still on its first key has become.
    fn moved_on_key(&mut self, x: f32, y: f32, t: u64) {
        let Touch::Key { key, down, slop, start, .. } = self.touch else {
            return;
        };
        let (dx, dy) = (x - down.0, y - down.1);
        let fast = self.last_up.is_some_and(|last| t.saturating_sub(last) < FAST_TAP_MS);
        match self.key(key).map(|k| k.action.clone()) {
            Some(Action::Space) => {
                let threshold = if fast { FAST_CURSOR_DP } else { CURSOR_STEP_DP } * self.density;
                if dx.abs() >= threshold {
                    self.touch = Touch::Cursor { anchor: down.0 };
                    self.deadline = None;
                    self.press(-1);
                    self.end_word();
                }
            }
            Some(Action::Delete) => {
                if -dx >= DELETE_SWIPE_DP * self.density {
                    self.touch = Touch::DeleteSwipe { anchor: down.0, words: 0, base_cursor: self.cursor };
                    self.deadline = None;
                }
            }
            Some(Action::Text(text))
                if self.can_gesture() && text.chars().all(char::is_alphabetic) && dx.hypot(dy) >= slop =>
            {
                if let Touch::Key { path, .. } = std::mem::replace(&mut self.touch, Touch::Idle) {
                    self.begin_gesture(path, start);
                }
            }
            _ => {}
        }
    }

    /// Follows the finger along an open popup, or rescues a slow start (A-9).
    fn moved_in_popup(&mut self, x: f32, y: f32) {
        let can_gesture = self.can_gesture();
        let slop = SLOP_KEYS * self.board.as_ref().map_or(1.0, |board| board.key_width);
        let item = POPUP_ITEM_DP * self.density;
        let band = POPUP_BAND_DP * self.density;
        let Touch::Popup { items, selected, x: popup_x, y: popup_y, path, down_y, .. } = &mut self.touch else {
            return;
        };
        let count = items.len() as f32;
        let inside = x >= *popup_x - band && x <= *popup_x + item * count + band && y <= *down_y + band;
        // A digit-only bubble has nothing to slide to, so any real travel means
        // the finger was starting a gesture.
        let travel = path.first().map_or(0.0, |first| (x - first.x).hypot(y - first.y));
        let left_lone_item = items.len() == 1 && travel >= slop;
        let hovered = (inside && !left_lone_item)
            .then(|| (((x - *popup_x) / item).floor().max(0.0) as usize).min(items.len().saturating_sub(1)));
        if hovered.is_none() && !selected.is_some_and(|index| index != 0) && can_gesture {
            if let Touch::Popup { path, start, .. } = std::mem::replace(&mut self.touch, Touch::Idle) {
                self.hide_popup();
                self.begin_gesture(path, start);
            }
            return;
        }
        if *selected != hovered {
            *selected = hovered;
            let command = Command::Popup {
                x: *popup_x,
                y: *popup_y,
                item_width: item,
                selected: hovered.map_or(-1, |index| i32::try_from(index).unwrap_or(-1)),
                items: items.clone(),
            };
            self.out.push(command);
        }
    }

    /// The word before a gesture is over once the gesture starts, so that the
    /// preview reads the same sentence as the final word. Only a remnant waits:
    /// a gesture that comes to nothing must leave it where it is.
    fn begin_gesture(&mut self, path: Vec<Sample>, start: u64) {
        if self.search.is_none() {
            if !self.typing.as_ref().is_some_and(|typing| typing.remnant) {
                self.finish_typing();
            }
            self.confirm_pending();
            // A field that keeps nothing has no waiting word to end the retry.
            if self.last_word.is_some() {
                self.retry = None;
            }
        }
        self.deadline = None;
        self.press(-1);
        self.out.push(Command::Vibrate { kind: Haptic::GestureStart });
        self.out.push(Command::Trail { on: true });
        self.touch = Touch::Gesture { path, start };
    }

    fn lifted(&mut self, x: f32, y: f32, t: u64) {
        self.pointer = None;
        self.press(-1);
        match std::mem::replace(&mut self.touch, Touch::Idle) {
            Touch::Key { key, down, .. } => {
                self.tap(key, down, t);
                self.last_up = Some(t);
            }
            Touch::Gesture { path, .. } => {
                self.out.push(Command::Trail { on: false });
                self.finish_gesture(&path);
            }
            Touch::Popup { items, selected, path, .. } => {
                self.hide_popup();
                if let Some(first) = path.first() {
                    self.tap_point = [first.x, first.y];
                }
                if let Some(text) = selected.and_then(|index| items.into_iter().nth(index)) {
                    self.type_text(&text);
                }
            }
            Touch::Bar { x } => self.tap_suggestion(x),
            Touch::SearchRow { x } => self.tap_search_row(x),
            Touch::Forget { word } => {
                self.hide_popup();
                if y < self.bar_height() * FORGET_REACH {
                    self.forget(&word);
                }
            }
            Touch::DeleteSwipe { words, base_cursor, .. } => {
                if words > 0 {
                    self.delete_swiped(words, base_cursor);
                }
            }
            Touch::ShiftDrag { prior } => self.release_shift(prior, x, y, t),
            Touch::Cursor { .. } | Touch::Repeat { .. } | Touch::Step { .. } | Touch::Idle => {
                self.refresh_shift();
            }
        }
    }

    /// Deletes what a drag selected, which the mirror still holds, and what the
    /// words in it had taught.
    fn delete_swiped(&mut self, words: u32, base_cursor: u32) {
        self.offer_undo(words);
        let units = self.word_boundaries(words);
        self.out.push(Command::DeleteSelection);
        self.remove_from_mirror(units);
        self.cursor = base_cursor.saturating_sub(units);
        self.expect_selection();
        self.end_word();
        self.drop_pending();
        self.unlearn_erased();
        self.request_context();
    }

    fn release_shift(&mut self, prior: Shift, x: f32, y: f32, t: u64) {
        let target = self
            .board
            .as_ref()
            .and_then(|board| board.key_at(x, y))
            .filter(|&index| self.key(index).is_some_and(|key| matches!(key.action, Action::Text(_))));
        if let Some(index) = target {
            // Slide from shift: one capital, then the prior state (C-3).
            if let Some(Action::Text(text)) = self.key(index).map(|key| key.action.clone()) {
                self.tap_point = self.key(index).map_or(self.tap_point, |key| key.center().into());
                self.shift = Shift::OneShot;
                self.type_text(&text);
                self.set_shift(prior);
            }
            return;
        }
        if prior == Shift::Locked && self.shift == Shift::Locked && self.last_shift_tap.is_none() {
            // The double tap that locked it has just lifted.
            self.last_shift_tap = Some(0);
            return;
        }
        self.last_shift_tap = Some(t);
        self.set_shift(match self.shift {
            Shift::Off => Shift::OneShot,
            Shift::OneShot | Shift::Auto | Shift::Locked => Shift::Off,
        });
    }

    fn deadline_passed(&mut self, t: u64) {
        if self.deadline.is_none_or(|due| t < due) {
            return;
        }
        self.deadline = None;
        match &self.touch {
            Touch::Key { key, .. } => {
                let key = *key;
                match self.key(key).map(|k| k.action.clone()) {
                    Some(Action::Delete) => {
                        self.drop_pending();
                        self.delete_one();
                        self.out.push(Command::Vibrate { kind: Haptic::Step });
                        self.touch = Touch::Repeat { count: 1 };
                        self.deadline = Some(t.saturating_add(DELETE_REPEAT_MS));
                    }
                    Some(Action::Space) => {
                        self.out.push(Command::Vibrate { kind: Haptic::LongPress });
                        self.out.push(Command::Picker);
                        self.cancel();
                    }
                    Some(Action::Text(text)) => self.open_popup(key, &text),
                    Some(Action::Cursor { forward }) => {
                        self.move_cursor(if forward { 1 } else { -1 });
                        self.touch = Touch::Step { forward };
                        self.deadline = Some(t.saturating_add(DELETE_REPEAT_MS));
                    }
                    _ => {}
                }
            }
            Touch::Step { forward } => {
                let forward = *forward;
                self.move_cursor(if forward { 1 } else { -1 });
                self.deadline = Some(t.saturating_add(DELETE_REPEAT_MS));
            }
            Touch::Bar { x } => {
                let x = *x;
                if let Some(word) = self.slot_word(x) {
                    let width = self.width / 2.0;
                    self.out.push(Command::Vibrate { kind: Haptic::LongPress });
                    self.out.push(Command::ForgetBubble {
                        x: (x - width / 2.0).clamp(0.0, self.width - width),
                        width,
                        word: word.clone(),
                    });
                    self.touch = Touch::Forget { word };
                }
            }
            Touch::Repeat { count } => {
                let count = *count;
                if count < DELETE_LETTERS {
                    self.delete_one();
                    self.deadline = Some(t.saturating_add(DELETE_REPEAT_MS));
                } else {
                    self.delete_word();
                    self.deadline = Some(t.saturating_add(DELETE_WORD_REPEAT_MS));
                }
                self.out.push(Command::Vibrate { kind: Haptic::Step });
                self.touch = Touch::Repeat { count: count.saturating_add(1) };
            }
            Touch::ShiftDrag { .. } => {
                self.out.push(Command::Vibrate { kind: Haptic::LongPress });
                self.set_shift(Shift::Locked);
                self.last_shift_tap = None;
                self.touch = Touch::ShiftDrag { prior: Shift::Locked };
            }
            _ => {}
        }
    }

    fn open_popup(&mut self, key: usize, text: &str) {
        let upper = self.shift != Shift::Off;
        let hint = self.key(key).map(|k| k.hint.clone()).filter(|hint| !hint.is_empty());
        let items: Vec<String> = popup_of(text, self.field.purpose())
            .into_iter()
            .map(|item| if upper { item.to_uppercase() } else { item })
            .chain(hint)
            .collect();
        if items.is_empty() {
            return;
        }
        let Touch::Key { path, start, down, .. } = std::mem::replace(&mut self.touch, Touch::Idle) else {
            return;
        };
        let item = POPUP_ITEM_DP * self.density;
        let (center_x, top) = self.key(key).map_or((down.0, down.1), |k| (k.center().0, k.y));
        let span = item * items.len() as f32;
        let x = (center_x - item / 2.0).min(self.width - span).max(0.0);
        let y = (top - POPUP_LIFT_DP * self.density).max(0.0);
        self.out.push(Command::Vibrate { kind: Haptic::LongPress });
        self.out.push(Command::Popup { x, y, item_width: item, selected: 0, items: items.clone() });
        self.touch = Touch::Popup { items, selected: Some(0), x, y, path, start, down_y: down.1 };
    }

    fn tap(&mut self, key: usize, down: (f32, f32), t: u64) {
        self.tap_point = [down.0, down.1];
        let Some(action) = self.key(key).map(|k| k.action.clone()) else {
            return;
        };
        match action {
            Action::Text(text) => self.type_text(&text),
            Action::Space => self.tap_space(t),
            Action::Delete => self.delete_tap(),
            Action::Enter if self.search.is_some() => self.close_search(),
            Action::Enter => {
                self.end_word();
                self.clear_suggestions();
                self.out.push(self.field.enter());
            }
            Action::Layer(layer) => {
                self.layer = layer;
                self.rebuild();
            }
            Action::Emoji => self.open_panel(),
            Action::Cursor { forward } => self.move_cursor(if forward { 1 } else { -1 }),
            Action::Shift => {}
        }
    }

    fn open_panel(&mut self) {
        self.close_search();
        self.out.push(Command::EmojiPanel { on: true, recents: self.recents.clone() });
    }

    fn open_search(&mut self) {
        self.search = Some(String::new());
        self.out.push(Command::EmojiPanel { on: false, recents: Vec::new() });
        self.layer = Layer::Alpha;
        self.rebuild();
        self.send_search();
    }

    /// The right end of the row clears the query, then leaves the search.
    fn tap_search_row(&mut self, x: f32) {
        if x < self.width - self.bar_height() {
            return;
        }
        match self.search.as_mut() {
            Some(query) if !query.is_empty() => {
                query.clear();
                self.send_search();
            }
            _ => self.open_panel(),
        }
    }

    fn close_search(&mut self) {
        if self.search.take().is_some() {
            self.out.push(Command::EmojiSearch { on: false, query: String::new(), results: Vec::new() });
        }
    }

    fn search_results(&self) -> Vec<String> {
        let query = self.search.as_deref().unwrap_or("");
        if query.trim().is_empty() {
            return self.recents.clone();
        }
        self.catalog.as_ref().map_or_default(|catalog| catalog.search(query))
    }

    fn send_search(&mut self) {
        let results = self.search_results();
        let query = self.search.clone().unwrap_or_default();
        self.out.push(Command::EmojiSearch { on: true, query, results });
    }

    /// Adds to the search query when searching, and returns whether it did.
    fn search_input(&mut self, text: &str) -> bool {
        let Some(query) = self.search.as_mut() else {
            return false;
        };
        query.push_str(&text.to_lowercase());
        self.send_search();
        true
    }

    /// Inserts a picked emoji and remembers it.
    fn pick(&mut self, emoji: &str) {
        self.insert_raw(emoji);
        if self.field.allows_learning() {
            self.recents.retain(|item| item != emoji);
            self.recents.insert(0, emoji.to_owned());
            self.recents.truncate(MAX_RECENTS);
            self.out.push(Command::SaveRecents { items: self.recents.clone() });
        }
    }

    fn type_text(&mut self, text: &str) {
        if self.search_input(text) {
            return;
        }
        let cased = match self.shift {
            Shift::Off => text.to_owned(),
            _ => text.to_uppercase(),
        };
        self.last_space_tap = None;
        if attaches_to_word(text) {
            self.finish_typing();
            match self.spacing {
                Spacing::Weak if self.field.allows_auto_spacing() && self.before.ends_with(' ') => {
                    // Punctuation after a typed space takes its place (P-5).
                    self.delete_units(1);
                    self.insert_text(&cased);
                    self.spacing = Spacing::Phantom;
                }
                Spacing::Phantom => self.insert_text(&cased),
                _ => {
                    self.insert_text(&cased);
                    self.spacing = Spacing::None;
                }
            }
            self.refresh_shift();
            if self.field.purpose() == Purpose::Email {
                self.clear_suggestions();
            }
            return;
        }
        self.settle_phantom(text);
        let is_letter = self.field.allows_reading() && text.chars().all(char::is_alphabetic);
        if is_letter && self.typing.is_none() {
            self.word_shift = self.shift;
            self.typing = self.resumed_word();
        }
        self.insert_text(&cased);
        self.spacing = Spacing::None;
        self.last_word = None;
        self.corrected = None;
        if is_letter {
            let tap = self.tap_point;
            let typing = self.typing.get_or_insert_with(Typing::default);
            typing.remnant = false;
            typing.text.push_str(&cased);
            typing.taps.push(tap);
        } else {
            self.typing = None;
        }
        self.clear_suggestions();
        self.offer_corrections();
        self.consume_shift();
        self.refresh_shift();
    }

    /// The letters before the cursor, when typing goes on from them: after a few
    /// backspaces, or from a word the field already held. Correcting only the letters
    /// that follow would glue another word to them.
    fn resumed_word(&mut self) -> Option<Typing> {
        let start = self.before.char_indices().rev().take_while(|(_, letter)| letter.is_alphabetic()).last()?.0;
        let word = self.before.get(start..)?.to_owned();
        // It was queued as a word of its own, and it is not one.
        if self.pending.as_ref().is_some_and(|pending| pending.written == word) {
            self.drop_pending();
        }
        self.typing_from(&word)
    }

    /// Whether the word that ends the mirror is a whole one, that may be corrected and
    /// learned: not the front of a longer word, nor the end of a handle or a path.
    fn is_whole(&self, word: &str) -> bool {
        let before = self.before.strip_suffix(word).and_then(|text| text.chars().next_back());
        starts_word(before) && !self.after.chars().next().is_some_and(char::is_alphanumeric)
    }

    /// Whether what stands before the cursor since the last space is a listed word:
    /// `hui` is not one, and `aujourd'hui` is.
    fn ends_listed_word(&self) -> bool {
        let start = self.before.rfind(char::is_whitespace).map_or(0, |index| index + 1);
        self.before.get(start..).or_else(|| self.before.split_whitespace().next_back()).is_some_and(|text| self.is_valid_word(text))
    }

    fn is_valid_word(&self, word: &str) -> bool {
        let extra = self.memory.extra_words();
        self.lexicon.as_ref().is_some_and(|lexicon| lexicon.contains(word))
            || extra.is_some_and(|words| words.contains(word))
    }

    /// The token before the word that ends the mirror.
    fn token_before(&self, word: &str) -> String {
        let cut = self.before.len().saturating_sub(word.len());
        self.last_token(self.before.get(..cut).unwrap_or(""))
    }

    /// The last tokens of the sentence, before `word` if it ends the mirror.
    fn history(&self, word: &str) -> Vec<String> {
        let cut = self.before.len().saturating_sub(word.len());
        let earlier = self.before.get(..cut).unwrap_or("");
        let sentence = earlier.rsplit(|letter| letter == '\n' || SENTENCE_ENDERS.contains(&letter)).next().unwrap_or("");
        let mut words = tokens(sentence);
        let extra = words.len().saturating_sub(HISTORY_TOKENS);
        words.drain(..extra);
        words
    }

    /// Records a line, sealed before it leaves the engine, so that plain text
    /// never reaches the Android side. A field that forbids learning records nothing.
    fn trace(&mut self, mut line: String) {
        if self.tracing
            && self.field.allows_learning()
            && let Some(record) = self.sealed(&line)
        {
            self.out.push(Command::Trace { record });
        }
        line.zeroize();
    }

    /// Seals a line for the owner, if this build has an owner's key.
    #[must_use]
    pub fn sealed(&self, line: &str) -> Option<String> {
        let record = synthboard_seal::seal(&self.trace_key?, line.as_bytes()).ok()?;
        Some(synthboard_seal::to_hex(&record))
    }

    fn trace_layout(&mut self) {
        let keys: Vec<String> = self.board.iter().flat_map(|board| &board.keys).map(|key| {
            let (x, y) = key.center();
            format!("{}:{x:.0}:{y:.0}:{:.0}:{:.0}", key.label, key.width, key.height)
        }).collect();
        self.layout_traced = true;
        self.trace(format!("K\t{}", keys.join(" ")));
    }

    /// Reads the taps of a word with `read`, which gets the search's inputs and the
    /// score of a word in this sentence. Blocked words are left out.
    fn read_taps<'a>(
        &self,
        typing: &Typing,
        read: impl Fn(&Layout, &dyn Fn(&str) -> f32) -> Vec<Correction<'a>>,
    ) -> Vec<Correction<'a>> {
        let (Some(layout), Some(decoding)) = (self.layout(), self.snapshot()) else {
            return Vec::new();
        };
        let previous = self.token_before(&typing.text);
        let history = self.history(&typing.text);
        let joined = contexts(&history);
        let context = |word: &str| self.params.context_weight * decoding.score(&previous, &history, &joined, word);
        let mut found = read(layout, &context);
        found.retain(|found| !self.memory.is_blocked(found.surface));
        found
    }

    /// The words the taps may mean or begin, best first.
    fn corrections(&self, typing: &Typing) -> Vec<String> {
        let Some(lexicon) = self.lexicon.as_ref() else {
            return Vec::new();
        };
        // A blocked word costs no slot: it goes before the cut.
        let asked = SUGGESTIONS + self.memory.blocked_count();
        let found = self.read_taps(typing, |layout, context| correct(layout, lexicon, &typing.taps, self.params.lambda, asked, context));
        found.into_iter().take(SUGGESTIONS).map(|found| found.surface.to_owned()).collect()
    }

    /// The word to write in place of the typed one, if it is the likelier reading of the
    /// taps: no margin is asked, as `repair` weighs both. Under the no-fight rules a word
    /// listed in a language, one the user restored or one with inner capitals stays. Only
    /// accents may come back to a word listed in none.
    fn replacement(&self, typing: &Typing) -> Option<String> {
        if !self.autocorrect
            || !self.field.allows_suggestions()
            || !self.field.allows_auto_spacing()
            || has_inner_capital(&typing.text)
            || typing.taps.len() < 2
            || !self.is_whole(&typing.text)
            || self.protected.iter().any(|word| word.to_lowercase() == typing.text.to_lowercase())
        {
            return None;
        }
        let lexicon = self.lexicon.as_ref()?;
        let listed = self.is_valid_word(&typing.text);
        let learned = self.memory.extra_words().is_some_and(|words| words.contains(&typing.text));
        if learned || (listed && lexicon.languages(&typing.text) != 0) || (!listed && self.ends_listed_word()) {
            return None;
        }
        let found = self.read_taps(typing, |layout, context| repair(layout, lexicon, &typing.text, &typing.taps, self.params.lambda, context));
        let best = found.into_iter().find(|found| !listed || plain_letters(found.surface).eq(plain_letters(&typing.text)))?;
        (best.score > 0.0).then(|| case_like(&self.memory.form(best.surface), &typing.text))
    }

    /// Shows the likely words while tapping, with the typed text kept reachable, and
    /// always the word that ending this one would write.
    fn offer_corrections(&mut self) {
        if !self.field.allows_suggestions() {
            return;
        }
        let Some(typing) = self.typing.as_ref() else {
            return;
        };
        let mut offered: Vec<String> = Vec::new();
        if self.is_whole(&typing.text) {
            offered = self.corrections(typing).into_iter().map(|word| case_like(&self.memory.form(&word), &typing.text)).collect();
            let replacement = self.replacement(typing);
            if replacement.is_some() || !self.is_valid_word(&typing.text) {
                offered.retain(|word| *word != typing.text);
                offered.insert(LEFT_SLOT.min(offered.len()), typing.text.clone());
            }
            offered.truncate(BAR_SLOTS);
            if let Some(word) = replacement.filter(|word| !offered.contains(word)) {
                offered.truncate(RIGHT_SLOT);
                offered.push(word);
            }
        }
        self.show_alternatives(&offered);
        if let Some(current) = self.typing.as_mut() {
            current.offered = offered;
        }
    }

    /// Learns a tapped word that stays as written. A piece of something longer is no word.
    fn finish_typing_literal(&mut self) {
        let Some(typing) = self.typing.take() else {
            return;
        };
        if self.is_whole(&typing.text) {
            self.remember_written(&typing.text);
        } else {
            self.confirm_pending();
            self.retry = None;
            self.failed_gesture = None;
        }
    }

    /// Ends the tapped word, and writes its replacement if it has one.
    fn finish_typing(&mut self) {
        let Some(written) = self.typing.as_ref().and_then(|typing| self.replacement(typing)) else {
            self.finish_typing_literal();
            return;
        };
        let Some(typing) = self.typing.take() else {
            return;
        };
        self.delete_units(utf16_len(&typing.text));
        self.insert_text(&written);
        self.remember_written(&written);
        self.corrected = Some(Corrected { typed: typing.text, written });
    }

    /// Undoes the last correction, if the text still ends with it (B-9).
    fn revert_correction(&mut self) -> bool {
        let Some(fix) = self.corrected.take() else {
            return false;
        };
        let spaced = format!("{} ", fix.written);
        let trailing = if self.before.ends_with(&spaced) {
            " "
        } else if self.before.ends_with(&fix.written) {
            ""
        } else {
            return false;
        };
        self.delete_units(utf16_len(&fix.written).saturating_add(utf16_len(trailing)));
        self.insert_text(&fix.typed);
        self.insert_text(trailing);
        self.drop_pending();
        if self.field.allows_learning() {
            let known = self.known();
            Arc::make_mut(&mut self.memory).keep(&fix.typed, known);
            self.memory_changed = true;
            self.save_memory();
        }
        self.protected.push(fix.typed);
        self.refresh_shift();
        true
    }

    /// Writes the owed space before a new word, unless a connector forbids it.
    fn settle_phantom(&mut self, next: &str) {
        let wants = self.spacing == Spacing::Phantom
            && next.chars().next().is_some_and(char::is_alphanumeric);
        if wants && self.field.allows_auto_spacing() {
            self.insert_text(" ");
        }
    }

    fn insert_raw(&mut self, text: &str) {
        self.settle_phantom(WORD_LIKE);
        self.insert_text(text);
        self.spacing = Spacing::None;
        self.last_word = None;
        self.clear_suggestions();
    }

    fn insert_text(&mut self, text: &str) {
        self.drop_undo();
        self.out.push(Command::Commit { text: text.to_owned() });
        if self.field.allows_reading() {
            self.before.push_str(text);
        }
        self.cursor = self.cursor.saturating_add(utf16_len(text));
        self.expect_selection();
    }

    fn delete_units(&mut self, units: u32) {
        self.out.push(Command::DeleteBefore { units });
        self.cursor = self.cursor.saturating_sub(units);
        self.expect_selection();
        self.remove_from_mirror(units);
    }

    fn remove_from_mirror(&mut self, units: u32) {
        let mut remaining = units;
        while remaining > 0 {
            let Some(letter) = self.before.pop() else {
                break;
            };
            remaining = remaining.saturating_sub(letter.len_utf16() as u32);
        }
    }

    fn tap_space(&mut self, t: u64) {
        if self.search_input(" ") {
            return;
        }
        self.finish_typing();
        let double = self.last_space_tap.is_some_and(|last| t.saturating_sub(last) < DOUBLE_SPACE_MS);
        let eligible = self.before.ends_with(' ')
            && self.before.trim_end().chars().next_back().is_some_and(char::is_alphanumeric);
        if double && eligible && self.field.allows_auto_spacing() {
            self.delete_units(1);
            self.insert_text(". ");
            self.last_space_tap = None;
        } else {
            self.insert_text(" ");
            self.last_space_tap = Some(t);
        }
        self.spacing = Spacing::Weak;
        self.last_word = None;
        self.clear_suggestions();
        self.refresh_shift();
    }

    fn delete_tap(&mut self) {
        if let Some(query) = self.search.as_mut() {
            query.pop();
            self.send_search();
            return;
        }
        if self.selection.0 != self.selection.1 {
            self.out.push(Command::DeleteSelection);
            self.request_context();
            return;
        }
        if self.revert_correction() {
            return;
        }
        if self.spacing == Spacing::Phantom && self.last_word.is_none() {
            self.spacing = Spacing::None;
            return;
        }
        self.drop_pending();
        if let Some(word) = self.last_word.take()
            && self.before.ends_with(&word.text) {
                self.trace("D".to_owned());
                self.failed_gesture = Some(word.gesture.clone()).filter(|gesture| !gesture.is_empty());
                self.note_retry(&word.text, &word.gesture);
                // One character at a time, since one is often all that is wrong. A
                // drag on the key still takes whole words. What is left reads as
                // typing, so that letters added to it and corrections see all of it.
                self.delete_one();
                self.typing = self.typing_from(&without_last_character(&word.text));
                self.offer_corrections();
                return;
            }
        let typing = self.typing.take().map(|mut typing| {
            if typing.text.pop().is_some_and(|letter| self.key_of(letter).is_some()) {
                typing.taps.pop();
            }
            typing
        });
        self.delete_one();
        self.typing = typing.filter(|typing| !typing.text.is_empty());
        self.offer_corrections();
    }


    /// Where a letter would be tapped, if it has a key: an apostrophe or a hyphen
    /// inside a word has none on most layouts.
    fn key_of(&self, letter: char) -> Option<[f32; 2]> {
        self.layout()?.center(fold(&letter.to_string()).first().copied()?)
    }

    /// Typing that holds a word already on screen, each letter tapped on its key.
    fn typing_from(&self, word: &str) -> Option<Typing> {
        let taps = word.chars().filter_map(|letter| self.key_of(letter)).collect();
        (!word.is_empty()).then(|| Typing { text: word.to_owned(), taps, offered: Vec::new(), remnant: true })
    }

    /// Removes the word before the cursor, with the spaces after it.
    fn delete_word(&mut self) {
        self.end_word();
        let units = self.word_boundaries(1);
        if units > 0 {
            self.delete_units(units);
        }
        self.unlearn_erased();
        self.clear_suggestions();
        self.refresh_shift();
    }

    fn delete_one(&mut self) {
        self.spacing = Spacing::None;
        self.last_word = None;
        self.clear_suggestions();
        let units = self.before.graphemes(true).next_back().map_or(1, utf16_len);
        self.delete_units(units);
        self.unlearn_erased();
        self.refresh_shift();
    }

    /// Takes back the words the user erased: a rephrased sentence teaches nothing.
    fn unlearn_erased(&mut self) {
        if self.learned.is_empty() {
            return;
        }
        let text = tokens(&self.before);
        self.take_back_missing(&text);
    }

    /// Keeps the longest run of learned words that still stands in `text`.
    fn take_back_missing(&mut self, text: &[String]) {
        let kept = (0..=self.learned.len()).rev().find(|&count| holds_words(text, self.learned.get(..count).unwrap_or_default())).unwrap_or(0);
        let erased = self.learned.split_off(kept);
        if !erased.is_empty() {
            self.take_back(erased);
        }
    }

    /// Reads the text after a change the keyboard did not make, which may have
    /// removed words. A selection hides its own text from the mirror, so this
    /// waits for it to collapse. What stayed is then left alone for good: the
    /// cursor moved, and later edits say nothing about those words.
    fn settle_learned(&mut self) {
        if !self.unsettled || self.selection.0 != self.selection.1 {
            return;
        }
        self.unsettled = false;
        let mut text = tokens(&self.before);
        text.extend(tokens(&self.after));
        self.take_back_missing(&text);
        let pending_left = self.pending.as_ref().is_some_and(|pending| token_position(&text, text.len(), &pending.written).is_none());
        if pending_left {
            self.drop_pending();
        } else {
            // It stayed: backspace elsewhere must not cost it its learning.
            self.confirm_pending();
        }
        self.wipe_learned();
    }

    /// Leaves memory as it was before these words.
    fn take_back(&mut self, erased: Vec<Learned>) {
        let known = self.known();
        for mut learned in erased {
            let memory = Arc::make_mut(&mut self.memory);
            memory.unlearn(&learned.history, &learned.previous, &learned.word, &known);
            if learned.lifted_block {
                memory.restore_block(&learned.word, &known);
            }
            if learned.wrote_form {
                memory.restore_form(&learned.word, learned.earlier_form.take());
            }
            let taught = std::mem::take(&mut learned.taught);
            self.take_back_traces(&learned.word, taught.iter().map(Vec::as_slice));
            learned.wipe();
        }
        self.memory_changed = true;
    }

    fn word_boundaries(&self, words: u32) -> u32 {
        let mut remaining = words;
        let mut units = 0;
        let mut text = self.before.as_str();
        while remaining > 0 && !text.is_empty() {
            let trimmed = text.trim_end();
            let start = trimmed
                .rfind(|c: char| c.is_whitespace() || c == '\'' || c == '’')
                .map_or(0, |index| index + trimmed.get(index..).and_then(|rest| rest.chars().next()).map_or(1, char::len_utf8));
            let start = if start == trimmed.len() { trimmed.char_indices().next_back().map_or(0, |(index, _)| index) } else { start };
            units = utf16_len(text.get(start..).unwrap_or("")).saturating_add(units);
            text = text.get(..start).unwrap_or("");
            remaining -= 1;
        }
        units
    }

    fn select_words(&mut self, words: u32, base: u32) {
        let units = self.word_boundaries(words);
        self.out.push(Command::Vibrate { kind: Haptic::Step });
        self.out.push(Command::Select { start: base.saturating_sub(units), end: base });
    }

    /// Moves the cursor by whole characters, so an emoji or a combined accent
    /// is never split. At either end of the text it does nothing.
    fn move_cursor(&mut self, steps: i32) {
        let count = steps.unsigned_abs() as usize;
        let units: u32 = if steps < 0 {
            self.before.graphemes(true).rev().take(count).map(utf16_len).sum()
        } else {
            self.after.graphemes(true).take(count).map(utf16_len).sum()
        };
        if units == 0 {
            return;
        }
        let target = if steps < 0 { self.cursor.saturating_sub(units) } else { self.cursor.saturating_add(units) };
        self.out.push(Command::Vibrate { kind: Haptic::Step });
        self.out.push(Command::Select { start: target, end: target });
    }

    /// Names the key under a screen reader's finger, once per key.
    fn hover(&mut self, x: f32, y: f32) {
        let key = self.board.as_ref().and_then(|board| board.key_at(x, y));
        if key != self.hovered {
            self.hovered = key;
            if let Some(found) = key.and_then(|index| self.key(index)) {
                let text = if self.field.allows_reading() { found.label.clone() } else { SECRET_KEY.to_owned() };
                let command = Command::Announce { text, icon: icon_of(&found.action) };
                self.out.push(command);
            }
        }
    }

    /// Lifting a finger that was exploring types the key under it.
    fn hover_ended(&mut self, x: f32, y: f32, t: u64) {
        self.down(HOVER_POINTER, x, y, t);
        if self.pointer == Some(HOVER_POINTER) {
            self.lifted(x, y, t);
        }
    }

    /// Only a skin tone stays: other variants, such as gender, are for one emoji.
    fn tone_chosen(&mut self, variant: u32, variants: u32) {
        if variant as usize <= SKIN_TONES && variants as usize > SKIN_TONES {
            self.out.push(Command::SaveTone { tone: variant });
        }
    }

    /// Fields confirm edits late, so several can be outstanding at once.
    fn expect_selection(&mut self) {
        if self.expected_selections.len() >= MAX_UNCONFIRMED_EDITS {
            self.expected_selections.remove(0);
        }
        self.expected_selections.push(self.cursor);
    }

    fn selection_changed(&mut self, start: u32, end: u32) {
        // Android reports selections while hidden, in whatever field has focus.
        if self.held == Held::Nothing {
            return;
        }
        self.selection = (start, end);
        // The delete drag's own selection: it only counts at the lift.
        if matches!(self.touch, Touch::DeleteSwipe { .. }) {
            return;
        }
        let own_edit = self.expected_selections.iter().position(|&known| known == end && start == end);
        // Replacing a sentence's first word passes through 0 on its way elsewhere.
        let passing_through = own_edit.is_some_and(|position| position + 1 < self.expected_selections.len());
        if end == 0 && !passing_through {
            // A chat app keeps the keyboard open after Send (M-3).
            self.leaning = LANGUAGE_START;
            self.confirm_pending();
            self.wipe_recent_swipes();
            self.wipe_learned();
            self.save_memory();
        }
        if let Some(position) = own_edit {
            self.expected_selections.drain(..=position);
            return;
        }
        self.end_word();
        self.cursor_moved = true;
        self.unsettled = !self.learned.is_empty() || self.pending.is_some();
        self.drop_undo();
        self.failed_gesture = None;
        self.retry = None;
        self.cursor = end;
        self.expected_selections.clear();
        self.clear_suggestions();
        self.request_context();
    }

    /// What ranking a gesture needs, cheap to copy and free of the engine, so
    /// that the live preview can run while the finger keeps moving.
    fn snapshot(&self) -> Option<Decoding> {
        let settled = self.settled();
        let replaces_remnant = settled.len() != self.before.len() && matches!(self.shift, Shift::Off | Shift::Auto);
        let history = self.history(self.before.get(settled.len()..).unwrap_or(""));
        Some(Decoding {
            fresh: self.fresh.clone(),
            lexicon: self.lexicon.clone()?,
            affinities: self.affinities.clone(),
            grammar: self.grammar.clone(),
            neural: self.neural.clone().filter(|_| self.neural_decides),
            memory: Arc::clone(&self.memory),
            layout: Arc::clone(self.layout()?),
            params: self.params,
            previous: self.last_token(settled),
            contexts: contexts(&history),
            history,
            leaning: self.leaning,
            shift: if replaces_remnant { self.automatic_shift(settled) } else { self.shift },
            retry: self.retry.clone(),
        })
    }

    /// The gesture so far and how to read it, if a gesture is under way.
    #[must_use]
    pub fn preview_job(&self) -> Option<(Decoding, Vec<Sample>)> {
        let Touch::Gesture { path, .. } = &self.touch else {
            return None;
        };
        Some((self.snapshot()?, path.clone()))
    }

    fn finish_gesture(&mut self, path: &[Sample]) {
        let Some(decoding) = self.snapshot() else {
            return;
        };
        let words = decoding.rank(path);
        let Some(first) = words.first().cloned() else {
            return;
        };
        if self.search_input(&first) {
            return;
        }
        if let Some(typing) = self.typing.take_if(|typing| typing.remnant) {
            self.delete_units(utf16_len(&typing.text));
            self.refresh_shift();
        }
        self.word_shift = self.shift;
        let revision = self.revise_last(&decoding, &first);
        if !self.layout_traced {
            self.trace_layout();
        }
        let points: Vec<String> = path.iter().map(|p| format!("{:.0},{:.0},{}", p.x, p.y, p.t_ms)).collect();
        let other = self.other_reading(&decoding, path);
        let reader = if self.neural.is_some() && self.neural_decides { "n" } else { "g" };
        self.trace(format!("G\t{first}\t{}\t{}\t{}\t{other}\t{reader}", words.join(","), points.join(" "), self.history("").join(" ")));
        let cased = self.apply_case(&first);
        let alternatives: Vec<String> = words.iter().skip(1).map(|word| case_like(&self.memory.form(word), &cased)).collect();
        let revisable = self.failed_gesture.is_none();
        let another_try = self.take_retry_of(path);
        self.commit_word(cased, alternatives);
        self.retry = another_try;
        self.note_swipe(path);
        if let Some(word) = self.last_word.as_mut() {
            word.gesture = path.to_vec();
            word.revisable = revisable;
            word.revision = revision;
        }
        self.offer_old_word();
    }

    /// What the reader that did not decide would have written, for the traces: the
    /// owner compares the two on real typing before trusting either. Empty when
    /// nothing would record it, which also saves running it.
    fn other_reading(&self, decoding: &Decoding, path: &[Sample]) -> String {
        if self.neural.is_none() || !self.tracing || self.trace_key.is_none() || !self.field.allows_learning() {
            return String::new();
        }
        let neural = if self.neural_decides { None } else { self.neural.clone() };
        Decoding { neural, ..decoding.clone() }.rank(path).into_iter().next().unwrap_or_default()
    }

    /// Writes a chosen word with the right spacing and keeps it replaceable.
    fn commit_word(&mut self, cased: String, alternatives: Vec<String>) {
        self.remember(self.previous_token(), self.history(""), &cased);
        let needs_space = self.field.allows_auto_spacing() && self.before.chars().next_back().is_some_and(|c| !joins_next_word(c));
        if needs_space {
            self.insert_text(" ");
        }
        self.insert_text(&cased);
        self.consume_shift();
        let elided = cased.ends_with(['\'', '’']);
        self.spacing = if elided { Spacing::None } else { Spacing::Phantom };
        self.show_alternatives(&alternatives);
        self.last_word = Some(LastWord {
            text: cased,
            alternatives,
            spacing_after: self.spacing,
            gesture: Vec::new(),
            revisable: false,
            revision: None,
        });
    }

    fn apply_case(&self, word: &str) -> String {
        written(self.shift, &self.memory, self.grammar.as_deref(), word)
    }

    /// Offers the word a revision replaced, in the left slot of the bar.
    fn offer_old_word(&mut self) {
        let Some(word) = self.last_word.as_ref() else {
            return;
        };
        let Some(revision) = word.revision.as_ref() else {
            return;
        };
        let slot = |index: usize| word.alternatives.get(index).cloned().unwrap_or_default();
        let command = Command::Suggestions { center: slot(CENTER_SLOT), left: revision.old.clone(), right: slot(RIGHT_SLOT) };
        self.out.push(command);
    }

    fn show_alternatives(&mut self, alternatives: &[String]) {
        let domains = self.offered_domains();
        let shown = if domains.is_empty() { alternatives } else { &domains };
        let slot = |index: usize| shown.get(index).cloned().unwrap_or_default();
        self.out.push(Command::Suggestions { center: slot(CENTER_SLOT), left: slot(LEFT_SLOT), right: slot(RIGHT_SLOT) });
    }

    fn slot_at(&self, x: f32) -> usize {
        let [left, center, right] = SLOT_CENTERS;
        if x < self.width * (left + center) / 2.0 {
            LEFT_SLOT
        } else if x < self.width * (center + right) / 2.0 {
            CENTER_SLOT
        } else {
            RIGHT_SLOT
        }
    }

    /// The word shown at a position of the bar, if any.
    fn slot_word(&self, x: f32) -> Option<String> {
        if self.search.is_some() || !self.offered_domains().is_empty() {
            return None;
        }
        let slot = self.slot_at(x);
        if slot == LEFT_SLOT
            && let Some(revision) = self.last_word.as_ref().and_then(|word| word.revision.as_ref())
        {
            return Some(revision.old.clone());
        }
        let list = match (&self.typing, &self.last_word) {
            (Some(typing), _) => &typing.offered,
            (None, Some(word)) if !word.alternatives.is_empty() => &word.alternatives,
            _ => &self.predictions,
        };
        // A phrasing is made of words: the first one is what can be forgotten.
        list.get(slot).and_then(|word| word.split(' ').next()).map(str::to_owned)
    }

    fn forget(&mut self, word: &str) {
        let known = self.known();
        Arc::make_mut(&mut self.memory).forget(word, known);
        let lower = word.to_lowercase();
        self.fresh.retain_mut(|(fresh_word, shape)| {
            let keeps = *fresh_word != lower;
            if !keeps {
                fresh_word.zeroize();
                shape.fill([0.0; 2]);
            }
            keeps
        });
        // Erasing it later must not bring back what forgetting removed.
        self.learned.retain_mut(|learned| {
            let keeps = learned.word != lower;
            if !keeps {
                learned.wipe();
            }
            keeps
        });
        self.memory_changed = true;
        self.save_memory();
        if let Some(last) = self.last_word.as_mut() {
            last.alternatives.retain(|candidate| candidate != word);
            let remaining = last.alternatives.clone();
            self.show_alternatives(&remaining);
        } else if self.typing.is_some() {
            self.offer_corrections();
        } else {
            self.clear_suggestions();
        }
    }

    /// Puts deleted text back, the one thing the system's selection menu cannot do.
    fn restore_deleted(&mut self) {
        if let Some(mut text) = self.undo.take() {
            self.out.push(Command::UndoBar { offered: false });
            self.insert_raw(&text);
            text.zeroize();
        }
    }

    /// Withdraws the undo offer: the text it would restore no longer fits.
    fn drop_undo(&mut self) {
        if self.undo.is_some() {
            self.undo.zeroize();
            self.out.push(Command::UndoBar { offered: false });
        }
    }

    /// Remembers the text a delete drag is about to remove. A field that may
    /// not be read has an empty mirror, so a password is never kept.
    fn offer_undo(&mut self, words: u32) {
        let units = self.word_boundaries(words);
        let mut taken = 0;
        let start = self
            .before
            .char_indices()
            .rev()
            .take_while(|(_, letter)| {
                taken += letter.len_utf16() as u32;
                taken <= units
            })
            .last()
            .map_or(self.before.len(), |(index, _)| index);
        let text = self.before.get(start..).unwrap_or("").to_owned();
        if !text.is_empty() {
            self.undo = Some(text);
            self.out.push(Command::UndoBar { offered: true });
        }
    }

    /// The mail domains the bar offers, in slot order.
    fn offered_domains(&self) -> Vec<String> {
        if self.field.purpose() == Purpose::Email { mail_domains(&self.before) } else { Vec::new() }
    }

    /// Finishes the address with a domain, in place of what was typed of it.
    fn complete_domain(&mut self, domain: &str) {
        let typed = self.before.rsplit_once('@').map_or(0, |(_, typed)| utf16_len(typed));
        self.typing = None;
        self.delete_units(typed);
        self.insert_raw(domain);
    }

    fn tap_suggestion(&mut self, x: f32) {
        if self.undo.is_some() {
            self.restore_deleted();
            return;
        }
        if self.search.is_some() {
            let cell = self.width / SEARCH_CELLS as f32;
            let index = (x / cell) as usize;
            if let Some(emoji) = self.search_results().into_iter().nth(index) {
                self.pick(&emoji);
                self.close_search();
            }
            return;
        }
        let slot = self.slot_at(x);
        if let Some(domain) = self.offered_domains().get(slot) {
            self.complete_domain(domain);
            return;
        }
        if slot == LEFT_SLOT && self.revert_revision() {
            let alternatives = self.last_word.as_ref().map_or_default(|word| word.alternatives.clone());
            self.show_alternatives(&alternatives);
            return;
        }
        if let Some(typing) = self.typing.take() {
            if let Some(word) = typing.offered.get(slot).cloned() {
                self.delete_units(utf16_len(&typing.text));
                self.commit_word(word, Vec::new());
                self.refresh_shift();
            } else {
                self.typing = Some(typing);
            }
            return;
        }
        let has_alternatives = self.last_word.as_ref().is_some_and(|word| !word.alternatives.is_empty());
        if !has_alternatives {
            if let Some(next) = self.predictions.get(slot).cloned() {
                for word in next.split(' ') {
                    self.commit_word(word.to_owned(), Vec::new());
                }
                self.refresh_shift();
                self.clear_suggestions();
            }
            return;
        }
        let Some(mut word) = self.last_word.take() else {
            return;
        };
        if !self.before.ends_with(&word.text) || slot >= word.alternatives.len() {
            self.last_word = Some(word);
            return;
        }
        let chosen = word.alternatives.remove(slot);
        word.revisable = false;
        self.trace(format!("C\t{chosen}"));
        let gesture = std::mem::take(&mut word.gesture);
        self.take_back_other_picks(&chosen);
        let taught = self.teach(&chosen, &gesture);
        if let Some(swipe) = self.recent_swipes.last_mut() {
            swipe.word = chosen.to_lowercase();
        }
        word.gesture = gesture;
        if let Some(pending) = self.pending.as_mut() {
            pending.written.clone_from(&chosen);
            pending.taught.extend(taught.map(|shape| (chosen.to_lowercase(), shape)));
        }
        self.delete_units(utf16_len(&word.text));
        self.insert_text(&chosen);
        word.alternatives.insert(slot, std::mem::replace(&mut word.text, chosen));
        self.spacing = word.spacing_after;
        self.show_alternatives(&word.alternatives);
        self.last_word = Some(word);
        self.offer_old_word();
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use synthswipe::{Bigrams, Encoder, MODEL_HEAD_BYTES, MODEL_MAGIC, split_model};

    use super::*;

    const TEXT_FIELD: Field = Field {
        input_type: android::CLASS_TEXT | android::CAP_SENTENCES,
        ime_options: 0,
    };
    const DENSITY: f32 = 2.625;
    const RULES: &str = include_str!("../../../android/app/src/main/assets/grammar.tsv");

    struct Rig {
        engine: Engine,
        text: String,
        t: u64,
    }

    impl Rig {
        /// What a step saved.
        fn saved(&mut self, step: &Step) -> Option<String> {
            step.commands.contains(&Command::SaveMemory).then(|| self.engine.take_unsaved().unwrap().0.to_text())
        }

        fn new(field: Field) -> Self {
            let mut engine = Engine::new();
            engine.step(Event::Resize { width: 1080.0, screen_height: 2424.0, density: DENSITY });
            engine.set_lexicon(Arc::new(Lexicon::with_languages([
                ("bonjour", 150.0),
                ("bonsoir", 100.0),
                ("ou", 180.0),
                ("où", 170.0),
                ("l'", 200.0),
                ("été", 150.0),
                ("than", 150.0),
                ("merge", 120.0),
                ("merde", 160.0),
            ].map(|(word, weight)| (word, weight, FIRST_LANGUAGE | SECOND_LANGUAGE)))));
            engine.set_memory_key([1; KEY_BYTES]);
            let mut rig = Self { engine, text: String::new(), t: 10_000 };
            let step = rig.engine.step(Event::Shown { field, before: String::new(), after: String::new(), start: 0, end: 0 });
            rig.apply(step);
            rig.engine.load_memory("");
            rig
        }

        fn apply(&mut self, step: Step) -> Step {
            for command in &step.commands {
                match command {
                    Command::Commit { text } => self.text.push_str(text),
                    Command::DeleteBefore { units } => {
                        for _ in 0..*units {
                            self.text.pop();
                        }
                    }
                    _ => {}
                }
            }
            step
        }

        fn center(&self, label: &str) -> (f32, f32) {
            let board = self.engine.board.as_ref().unwrap();
            board
                .keys
                .iter()
                .find(|key| key.action == Action::Text(label.to_owned()) || key.label == label)
                .unwrap()
                .center()
        }

        fn space(&self) -> (f32, f32) {
            let board = self.engine.board.as_ref().unwrap();
            board.keys.iter().find(|key| key.action == Action::Space).unwrap().center()
        }

        fn send(&mut self, event: Event) -> Step {
            let step = self.engine.step(event);
            self.apply(step)
        }

        fn tap_at(&mut self, (x, y): (f32, f32)) -> Step {
            self.t += 700;
            let t = self.t;
            self.send(Event::Down { pointer: 0, x, y, t });
            self.send(Event::Up { pointer: 0, x, y, t: t + 40 })
        }

        fn tap(&mut self, label: &str) {
            self.tap_step(label);
        }

        fn tap_step(&mut self, label: &str) -> Step {
            let point = self.center(label);
            self.tap_at(point)
        }

        fn swipe(&mut self, word: &str) {
            self.swipe_step(word);
        }

        fn swipe_step(&mut self, word: &str) -> Step {
            self.t += 700;
            let mut t = self.t;
            let points: Vec<(f32, f32)> = synthswipe::fold(word)
                .iter()
                .map(|letter| self.center(&letter.to_string()))
                .collect();
            let (x, y) = points[0];
            self.send(Event::Down { pointer: 0, x, y, t });
            for pair in points.windows(2) {
                for step in 1..=8 {
                    let ratio = step as f32 / 8.0;
                    t += 12;
                    self.send(Event::Move {
                        pointer: 0,
                        x: pair[0].0 + (pair[1].0 - pair[0].0) * ratio,
                        y: pair[0].1 + (pair[1].1 - pair[0].1) * ratio,
                        t,
                    });
                }
            }
            let (x, y) = *points.last().unwrap();
            self.send(Event::Up { pointer: 0, x, y, t: t + 10 })
        }
    }

    #[test]
    fn taps_type_letters_with_automatic_capitals() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.tap("a");
        rig.tap("z");
        assert_eq!(rig.text, "Az");
    }

    #[test]
    fn a_swipe_writes_a_title_cased_word_and_owes_a_space() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.swipe("bonjour");
        assert_eq!(rig.text, "Bonjour");
        rig.swipe("bonsoir");
        assert_eq!(rig.text, "Bonjour bonsoir");
    }

    #[test]
    fn punctuation_attaches_and_the_space_stays_owed() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.swipe("bonjour");
        rig.tap(",");
        rig.swipe("bonsoir");
        assert_eq!(rig.text, "Bonjour, bonsoir");
    }

    #[test]
    fn elision_takes_no_space() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.swipe("été");
        rig.tap("'");
        rig.swipe("ou");
        assert_eq!(rig.text, "Été'ou");
    }

    #[test]
    fn backspace_after_a_swipe_removes_one_character() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        rig.tap("⌫");
        assert_eq!(rig.text, "Bonjour bonsoi");
        rig.tap("⌫");
        assert_eq!(rig.text, "Bonjour bonso");
    }

    fn clear_word(rig: &mut Rig) {
        while !rig.text.is_empty() {
            rig.tap("⌫");
        }
    }

    #[test]
    fn a_correction_leads_for_the_same_gesture_at_once() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        let gesture = rig.engine.last_word.as_ref().unwrap().gesture.clone();
        rig.tap_at((540.0, 10.0));
        let chosen = rig.text.clone();
        assert_ne!(chosen, "ou");
        let words = rig.engine.snapshot().unwrap().rank(&gesture);
        assert_eq!(words.iter().filter(|word| **word == chosen).count(), 1, "{words:?}");
        rig.engine.memory = Arc::new(Memory::default());
        rig.tap_at(rig.space());
        rig.text.clear();
        rig.engine.before.clear();
        rig.swipe("ou");
        assert_eq!(rig.text, chosen);
    }

    #[test]
    fn corrections_are_kept_within_a_bound_and_leave_with_the_keyboard() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        let gesture = vec![Sample { x: 0.0, y: 0.0, t_ms: 0 }, Sample { x: 90.0, y: 0.0, t_ms: 10 }];
        for index in 0..=FRESH_CHOICES {
            rig.engine.teach(&format!("word{index}"), &gesture);
        }
        assert_eq!(rig.engine.fresh.len(), FRESH_CHOICES);
        assert_eq!(rig.engine.fresh.first().map(|entry| entry.0.as_str()), Some("word1"));
        rig.send(Event::Hidden);
        assert_eq!(rig.engine.fresh.len(), 0);
    }

    #[test]
    fn each_language_pulls_the_session_its_own_way() {
        assert!(next_leaning(0.0, FIRST_LANGUAGE) > 0.0);
        assert!(next_leaning(0.0, SECOND_LANGUAGE) < 0.0);
        assert!((next_leaning(0.5, 0) - 0.5).abs() < f32::EPSILON);
    }

    #[test]
    fn the_trace_says_who_decided() {
        let (mut rig, secret) = traced_rig(TEXT_FIELD);
        with_network(&mut rig, false);
        rig.send(Event::Neural { deciding: true });
        let step = rig.swipe_step("bonjour");
        let lines: Vec<String> = traces(&step).iter().map(|record| opened(&secret, record)).collect();
        assert_eq!(lines.iter().find(|line| line.starts_with("G\t")).unwrap().rsplit('\t').next(), Some("n"));
        rig.send(Event::Neural { deciding: false });
        let step = rig.swipe_step("bonjour");
        let lines: Vec<String> = traces(&step).iter().map(|record| opened(&secret, record)).collect();
        assert_eq!(lines.iter().find(|line| line.starts_with("G\t")).unwrap().rsplit('\t').next(), Some("g"));
    }

    #[test]
    fn a_sentence_rephrased_is_taken_back_from_memory() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        rig.swipe("été");
        rig.tap_at(rig.space());
        assert_eq!(rig.engine.memory.next_after("bonjour"), ["bonsoir"]);
        while !rig.text.trim_end().ends_with("bonjour") {
            rig.tap("⌫");
        }
        assert_eq!(rig.engine.memory.next_after("bonjour"), Vec::<String>::new());
        assert!(!rig.engine.memory.next_after("<s>").is_empty(), "the kept word stays learned");
    }

    #[test]
    fn fixing_a_letter_keeps_the_words_before_it() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        rig.swipe("été");
        rig.tap("⌫");
        assert_eq!(rig.engine.memory.next_after("bonjour"), ["bonsoir"]);
    }

    #[test]
    fn moving_the_cursor_makes_deleting_teach_nothing_back() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        rig.swipe("été");
        rig.send(Event::Selection { start: 3, end: 3 });
        rig.tap("⌫");
        assert_eq!(rig.engine.memory.next_after("bonjour"), ["bonsoir"]);
    }

    fn learned(word: &str) -> Learned {
        Learned {
            previous: String::new(),
            history: Vec::new(),
            word: word.to_owned(),
            lifted_block: false,
            wrote_form: false,
            earlier_form: None,
            taught: Vec::new(),
            imposed: false,
            leaning_before: LANGUAGE_START,
        }
    }

    #[test]
    fn words_end_a_text_whatever_the_marks_around_them() {
        assert!(holds_words(&tokens("dit bonjour, "), &[learned("bonjour")]));
        assert!(holds_words(&tokens("c'est l'été"), &[learned("c'est"), learned("l'"), learned("été")]));
        assert!(!holds_words(&tokens("dit bonjou"), &[learned("bonjour")]));
        assert!(holds_words(&tokens(""), &[]));
    }

    #[test]
    fn a_pick_undone_on_the_bar_keeps_no_trace_of_it() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        rig.tap_at((540.0, 10.0));
        assert_eq!(rig.text, "où");
        rig.tap_at((540.0, 10.0));
        assert_eq!(rig.text, "ou");
        rig.engine.confirm_pending();
        assert!(!rig.engine.fresh.iter().any(|(word, _)| word == "où"));
        assert!(rig.engine.memory.to_text().lines().all(|line| !line.contains("~où")));
        assert!(rig.engine.fresh.iter().any(|(word, _)| word == "ou"));
    }

    #[test]
    fn the_last_pick_stands_after_changing_twice() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        for _ in 0..3 {
            rig.tap_at((540.0, 10.0));
        }
        assert_eq!(rig.text, "où");
        rig.engine.confirm_pending();
        assert!(rig.engine.fresh.iter().any(|(word, _)| word == "où"));
        assert!(!rig.engine.fresh.iter().any(|(word, _)| word == "ou"));
    }

    #[test]
    fn lifting_a_finger_releases_the_key() {
        let mut rig = plain_rig();
        let (x, y) = rig.center("a");
        rig.send(Event::Down { pointer: 0, x, y, t: 1 });
        assert_ne!(rig.engine.pressed, -1);
        rig.send(Event::Up { pointer: 0, x, y, t: 2 });
        assert_eq!(rig.engine.pressed, -1);
    }

    #[test]
    fn forgetting_a_word_takes_only_it_out_of_the_bar() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        let before = rig.engine.last_word.as_ref().unwrap().alternatives.clone();
        let gone = before.first().unwrap().clone();
        rig.engine.forget(&gone);
        let after = rig.engine.last_word.as_ref().unwrap().alternatives.clone();
        assert!(!after.contains(&gone));
        assert_eq!(after.len(), before.len() - 1);
    }

    fn release_on_forget(y: f32) -> bool {
        let mut rig = plain_rig();
        rig.engine.touch = Touch::Forget { word: "bonjour".to_owned() };
        rig.engine.lifted(0.0, y, 1);
        rig.engine.memory.is_blocked("bonjour")
    }

    #[test]
    fn forgetting_takes_a_release_close_to_the_bar() {
        let reach = plain_rig().engine.bar_height() * FORGET_REACH;
        assert!(release_on_forget(reach * 0.9));
        assert!(!release_on_forget(reach));
        assert!(!release_on_forget(reach * 1.1));
    }

    #[test]
    fn a_second_try_still_offers_a_full_bar() {
        let mut rig = plain_rig();
        let words = ["ou", "où", "oû", "oú", "oü", "oũ", "où"].map(|word| (word, 120.0));
        rig.engine.set_lexicon(Arc::new(Lexicon::new(words)));
        rig.swipe("ou");
        let gesture = rig.engine.last_word.as_ref().unwrap().gesture.clone();
        clear_word(&mut rig);
        let words = rig.engine.snapshot().unwrap().rank(&gesture);
        assert_eq!(words.len(), SUGGESTIONS, "{words:?}");
    }

    /// Swipes three words, moves the cursor to the end of the middle one, and replaces
    /// it with `new`, tapped. Returns what the confirmation traced.
    fn replace_middle_word(rig: &mut Rig, words: [&str; 3], new: &str, secret: Option<&[u8; 32]>) -> Vec<String> {
        for word in words {
            rig.swipe(word);
        }
        let [first, middle, last] = words;
        let (before, after) = (format!("{first} {middle}"), format!(" {last}"));
        let end = utf16_len(&before);
        rig.engine.expected_selections.clear();
        rig.send(Event::Selection { start: end, end });
        rig.send(Event::Context { before: before.clone(), after: after.clone() });
        for _ in middle.chars() {
            rig.tap("⌫");
        }
        type_word(rig, new);
        rig.engine.finish_typing_literal();
        rig.engine.confirm_pending();
        let step = rig.send(Event::Session { unix: 1 });
        secret.map_or_else(Vec::new, |secret| opened_lines(&step, secret))
    }

    #[test]
    fn a_word_after_the_cursor_is_not_taken_for_erased() {
        let mut rig = plain_rig();
        replace_middle_word(&mut rig, ["bonjour", "ou", "bonsoir"], "ouu", None);
        assert!(rig.engine.memory.familiarity("bonsoir") > 0.0);
    }

    #[test]
    fn a_word_replaced_with_the_cursor_leaves_memory() {
        let mut rig = plain_rig();
        replace_middle_word(&mut rig, ["bonjour", "ou", "bonsoir"], "ouu", None);
        assert_eq!(rig.engine.memory.familiarity("ou"), 0.0);
        assert_eq!(rig.engine.memory.next_after("ou"), Vec::<String>::new());
    }

    #[test]
    fn the_pair_on_the_right_follows_a_replaced_word() {
        let mut rig = plain_rig();
        replace_middle_word(&mut rig, ["bonjour", "ou", "bonsoir"], "ouu", None);
        assert_eq!(rig.engine.memory.next_after("ouu"), ["bonsoir"]);
    }

    #[test]
    fn a_correction_with_the_cursor_finds_its_gesture() {
        let (mut rig, secret) = traced_rig(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        let lines = replace_middle_word(&mut rig, ["bonjour", "ou", "bonsoir"], "ouu", Some(&secret));
        assert!(lines.iter().any(|line| line == "F\touu\tou"), "{lines:?}");
    }

    #[test]
    fn a_word_that_does_not_fit_the_gesture_is_a_change_of_mind() {
        let (mut rig, secret) = traced_rig(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        let lines = replace_middle_word(&mut rig, ["bonjour", "ou", "bonsoir"], "zzz", Some(&secret));
        assert!(lines.iter().any(|line| line == "M\tou"), "{lines:?}");
        assert!(!rig.engine.memory.to_text().contains("~zzz"));
    }

    #[test]
    fn a_pick_is_the_word_a_later_correction_replaces() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        rig.tap_at((540.0, 10.0));
        assert_eq!(rig.engine.recent_swipes.first().map(|swipe| swipe.word.as_str()), Some("où"));
    }

    #[test]
    fn a_replacement_needs_the_cursor_to_have_moved() {
        let (mut rig, secret) = traced_rig(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.swipe("ou");
        rig.tap("⌫");
        rig.tap("⌫");
        type_word(&mut rig, "ouu");
        rig.engine.finish_typing_literal();
        rig.engine.confirm_pending();
        let lines = opened_lines(&rig.send(Event::Session { unix: 1 }), &secret);
        assert!(lines.iter().any(|line| line == "F\touu"), "the ordinary correction: {lines:?}");
    }

    #[test]
    fn two_words_with_the_same_neighbours_teach_nothing() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        let shape = rig.engine.recent_swipes.first().cloned().unwrap();
        rig.engine.recent_swipes.push(shape);
        let previous = rig.engine.recent_swipes.first().unwrap().previous.clone();
        assert!(rig.engine.take_replaced_swipe(&previous, "où").is_none());
        assert_eq!(rig.engine.recent_swipes.len(), 2);
    }

    #[test]
    fn a_wiped_swipe_holds_nothing() {
        let mut swipe = RecentSwipe {
            word: "ou".to_owned(),
            previous: "bonjour".to_owned(),
            history: vec!["bonjour".to_owned()],
            next: Some("bonsoir".to_owned()),
            gesture: vec![Sample { x: 1.0, y: 2.0, t_ms: 3 }],
        };
        swipe.wipe();
        assert_eq!((swipe.word.len(), swipe.previous.len(), swipe.history.len()), (0, 0, 0));
        assert!(swipe.next.is_none());
        assert_eq!(swipe.gesture.first().map(|sample| sample.t_ms), Some(0));
    }

    #[test]
    fn recent_swipes_stay_bounded_and_leave_with_the_keyboard() {
        let mut rig = plain_rig();
        for _ in 0..=RECENT_SWIPES {
            rig.swipe("ou");
        }
        assert_eq!(rig.engine.recent_swipes.len(), RECENT_SWIPES);
        rig.send(Event::Hidden);
        assert_eq!(rig.engine.recent_swipes.len(), 0);
    }

    #[test]
    fn a_field_without_learning_keeps_no_gesture() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: android::NO_PERSONALIZED_LEARNING });
        rig.swipe("ou");
        assert_eq!(rig.engine.recent_swipes.len(), 0);
    }

    #[test]
    fn a_new_gesture_replaces_what_backspace_left() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.swipe("ou");
        rig.swipe("bonjour");
        rig.tap("⌫");
        rig.swipe("bonsoir");
        assert_eq!(rig.text, "Ou bonsoir");
    }

    #[test]
    fn a_letter_keeps_the_word_when_a_gesture_follows() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.swipe("bonjour");
        rig.tap("⌫");
        rig.tap("r");
        rig.swipe("bonsoir");
        assert_eq!(rig.text, "Bonjour bonsoir");
    }

    #[test]
    fn a_letter_after_backspace_continues_the_swiped_word() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.swipe("bonjour");
        rig.tap("⌫");
        rig.tap("r");
        assert_eq!(rig.text, "Bonjour");
        rig.tap_at(rig.space());
        assert_eq!(rig.text, "Bonjour ");
    }

    #[test]
    fn backspace_on_a_swiped_word_still_counts_as_a_failed_gesture() {
        let (mut rig, secret) = traced_rig(TEXT_FIELD);
        rig.swipe("bonjour");
        let step = rig.tap_step("⌫");
        let lines: Vec<String> = traces(&step).iter().map(|record| opened(&secret, record)).collect();
        assert!(lines.iter().any(|line| line == "D"));
    }

    #[test]
    fn a_letter_off_the_board_stays_in_the_word_without_a_tap() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.swipe("bonjour");
        let typing = rig.engine.typing_from("c-e1").unwrap();
        assert_eq!((typing.text.as_str(), typing.taps.len()), ("c-e1", 2));
        assert_eq!(rig.engine.typing_from("bon").unwrap().taps.len(), 3);
        assert!(rig.engine.typing_from("").is_none());
    }

    fn wide_rig(words: &[(&'static str, f32)]) -> Rig {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.engine.set_lexicon(Arc::new(Lexicon::new(words.iter().copied())));
        rig
    }

    fn lower_gesture(rig: &mut Rig, word: &str) -> u64 {
        rig.t += 700;
        let t = rig.t;
        let points: Vec<(f32, f32)> = synthswipe::fold(word).iter().map(|letter| rig.center(&letter.to_string())).collect();
        rig.send(Event::Down { pointer: 0, x: points[0].0, y: points[0].1, t });
        for (index, point) in points.iter().enumerate().skip(1) {
            rig.send(Event::Move { pointer: 0, x: point.0, y: point.1, t: t + 40 * index as u64 });
        }
        t + 40 * points.len() as u64
    }

    #[test]
    fn a_retry_at_a_sentence_start_keeps_its_capital() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.swipe("bonjour");
        rig.tap("⌫");
        rig.swipe("bonsoir");
        assert_eq!(rig.text, "Bonsoir");
    }

    #[test]
    fn a_cancelled_gesture_leaves_what_backspace_left() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.swipe("bonjour");
        rig.tap("⌫");
        lower_gesture(&mut rig, "bonsoir");
        assert!(rig.engine.preview_job().is_some());
        rig.send(Event::Cancel);
        assert_eq!(rig.text, "Bonjou");
        assert!(rig.engine.typing.as_ref().is_some_and(|typing| typing.remnant));
    }

    #[test]
    fn a_gesture_that_finds_nothing_leaves_what_backspace_left() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.swipe("bonjour");
        rig.tap("⌫");
        rig.engine.set_lexicon(Arc::new(Lexicon::new([("zzz", 1.0)])));
        let end = lower_gesture(&mut rig, "bonsoir");
        let (x, y) = rig.center("r");
        rig.send(Event::Up { pointer: 0, x, y, t: end });
        assert_eq!(rig.text, "Bonjou");
    }

    #[test]
    fn the_preview_ignores_what_backspace_left() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.swipe("bonjour");
        rig.tap("⌫");
        let end = lower_gesture(&mut rig, "bonsoir");
        let (decoding, path) = rig.engine.preview_job().unwrap();
        assert_eq!(decoding.previous, SENTENCE_START);
        assert_eq!(decoding.history, Vec::<String>::new());
        assert_eq!(decoding.preview(&path), "Bonsoir");
        let (x, y) = rig.center("r");
        rig.send(Event::Up { pointer: 0, x, y, t: end });
        assert_eq!(rig.text, "Bonsoir");
    }

    #[test]
    fn the_preview_reads_the_word_finished_before_it() {
        let mut rig = plain_rig();
        type_word(&mut rig, "yhan");
        let end = lower_gesture(&mut rig, "bonsoir");
        assert_eq!(rig.text, "than");
        assert!(rig.engine.typing.is_none());
        let (decoding, path) = rig.engine.preview_job().unwrap();
        assert_eq!(decoding.previous, "than");
        assert_eq!(decoding.preview(&path), "bonsoir");
        let (x, y) = rig.center("r");
        rig.send(Event::Up { pointer: 0, x, y, t: end });
        assert_eq!(rig.text, "than bonsoir");
    }

    #[test]
    fn an_elided_word_cut_short_is_replaced_whole() {
        let mut rig = wide_rig(&[("c'est", 180.0), ("bonjour", 150.0)]);
        rig.swipe("cest");
        assert_eq!(rig.text, "C'est");
        rig.tap("⌫");
        assert_eq!(rig.text, "C'es");
        rig.swipe("bonjour");
        assert_eq!(rig.text, "Bonjour");
    }

    #[test]
    fn deleting_past_a_letter_without_a_key_keeps_the_taps_in_step() {
        let mut rig = wide_rig(&[("sous-chef", 180.0)]);
        rig.swipe("souschef");
        rig.tap("⌫");
        rig.tap("⌫");
        rig.tap("⌫");
        rig.tap("⌫");
        rig.tap("⌫");
        rig.tap("⌫");
        let typing = rig.engine.typing.as_ref().unwrap();
        assert_eq!((typing.text.as_str(), typing.taps.len()), ("Sou", 3));
    }

    #[test]
    fn an_unrelated_backspace_takes_back_no_word() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        rig.tap_at(rig.space());
        rig.send(Event::Text { text: "l'".to_owned() });
        rig.swipe("été");
        rig.swipe("ou");
        rig.tap("⌫");
        assert_eq!(rig.engine.memory.next_after("bonjour"), ["bonsoir"]);
        assert_eq!(rig.engine.learned.len(), 3);
    }

    #[test]
    fn a_word_is_compared_whole() {
        let learned = learned("été");
        assert!(!holds_words(&tokens("un étéphone"), std::slice::from_ref(&learned)));
        assert!(holds_words(&tokens("un été, encore"), std::slice::from_ref(&learned)));
    }

    #[test]
    fn a_delete_drag_takes_back_the_words_it_removed() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        rig.swipe("été");
        rig.swipe("ou");
        let (x, y) = rig.center("⌫");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Move { pointer: 0, x: x - 44.0, y, t: t + 10 });
        let select = rig.send(Event::Move { pointer: 0, x: x - 50.0, y, t: t + 20 });
        let selected = select.commands.iter().find_map(|command| match command {
            Command::Select { start, end } => Some((*start, *end)),
            _ => None,
        });
        let (start, end) = selected.unwrap();
        rig.send(Event::Selection { start, end });
        assert_eq!(rig.engine.learned.len(), 3, "a drag under way decides nothing");
        rig.send(Event::Move { pointer: 0, x: x - 110.0, y, t: t + 30 });
        let lift = rig.send(Event::Up { pointer: 0, x: x - 110.0, y, t: t + 40 });
        assert!(lift.commands.contains(&Command::DeleteSelection));
        assert!(rig.engine.pending.is_none());
        assert_eq!(rig.engine.before, "bonjour bonsoir ");
        assert_eq!(rig.engine.learned.len(), 2);
        assert!(rig.engine.memory.familiarity("été") < f32::EPSILON);
        let after = rig.engine.cursor;
        let confirmed = rig.send(Event::Selection { start: after, end: after });
        assert!(!confirmed.commands.contains(&Command::RequestContext));
    }

    #[test]
    fn a_word_cut_elsewhere_is_taken_back_once_the_text_is_read() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        rig.swipe("été");
        rig.swipe("ou");
        rig.send(Event::Selection { start: 8, end: 11 });
        rig.send(Event::Context { before: "bonjour ".to_owned(), after: " été ou".to_owned() });
        assert_eq!(rig.engine.learned.len(), 3, "a selection hides its own text");
        rig.send(Event::Selection { start: 8, end: 8 });
        rig.send(Event::Context { before: "bonjour ".to_owned(), after: " été ou".to_owned() });
        assert_eq!(rig.engine.memory.next_after("bonjour"), Vec::<String>::new());
        assert_eq!(rig.engine.learned.len(), 0);
    }

    #[test]
    fn a_moved_cursor_leaves_the_words_learned() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        rig.swipe("été");
        rig.send(Event::Selection { start: 3, end: 3 });
        rig.send(Event::Context { before: "bon".to_owned(), after: "jour bonsoir été".to_owned() });
        assert_eq!(rig.engine.learned.len(), 0);
        assert!(rig.engine.pending.is_none());
        assert!(rig.engine.memory.familiarity("été") > 0.0, "it stayed, so it counts");
    }

    #[test]
    fn a_pending_word_cut_elsewhere_is_not_learned() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.send(Event::Selection { start: 0, end: 0 });
        rig.swipe("bonsoir");
        rig.send(Event::Selection { start: 2, end: 2 });
        rig.send(Event::Context { before: "bo".to_owned(), after: "njour".to_owned() });
        assert!(rig.engine.pending.is_none());
    }

    #[test]
    fn a_moved_cursor_ends_the_second_try() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        rig.tap("⌫");
        assert!(rig.engine.retry.is_some());
        rig.send(Event::Selection { start: 9, end: 9 });
        assert!(rig.engine.retry.is_none());
    }

    #[test]
    fn a_phantom_space_after_a_sentence_opens_the_next_one() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.swipe("bonjour");
        rig.tap(".");
        assert_eq!(rig.engine.shift, Shift::Auto);
        assert_eq!(rig.engine.previous_token(), SENTENCE_START);
        rig.swipe("bonsoir");
        assert_eq!(rig.text, "Bonjour. Bonsoir");
    }

    #[test]
    fn a_phantom_space_after_a_word_opens_nothing() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        assert_eq!(rig.text, "Bonjour bonsoir");
    }

    #[test]
    fn an_ellipsis_ends_the_history_as_it_ends_a_sentence() {
        let rig = rig_with_text("fin… la suite");
        assert_eq!(rig.engine.history(""), ["la", "suite"]);
    }

    #[test]
    fn a_trace_keeps_the_written_form_of_its_word() {
        let mut rig = wide_rig(&[("Paris", 150.0), ("paris", 100.0), ("pairs", 120.0)]);
        let path: Vec<Sample> = synthswipe::fold("paris").iter().zip(0..).map(|(letter, index)| {
            let (x, y) = rig.center(&letter.to_string());
            Sample { x, y, t_ms: index * 40 }
        }).collect();
        let pitch = rig.engine.board.as_ref().and_then(|board| board.layout.as_ref()).unwrap().pitch();
        Arc::make_mut(&mut rig.engine.memory).add_trace("Paris", signature(&path, pitch));
        let words = rig.engine.snapshot().unwrap().rank(&path);
        assert_eq!(words.iter().filter(|word| word.to_lowercase() == "paris").count(), 1, "{words:?}");
        assert_eq!(words.first().map(String::as_str), Some("Paris"));
    }

    #[test]
    fn a_fresh_correction_compares_every_case() {
        let mut rig = wide_rig(&[("Été", 150.0), ("ete", 100.0)]);
        let path: Vec<Sample> = synthswipe::fold("ete").iter().zip(0..).map(|(letter, index)| {
            let (x, y) = rig.center(&letter.to_string());
            Sample { x, y, t_ms: index * 40 }
        }).collect();
        rig.engine.teach("Été", &path);
        let words = rig.engine.snapshot().unwrap().rank(&path);
        assert_eq!(words.iter().filter(|word| word.to_lowercase() == "été").count(), 1, "{words:?}");
    }

    #[test]
    fn a_blocked_word_costs_no_slot() {
        let mut rig = wide_rig(&[("ou", 200.0), ("où", 190.0), ("oû", 180.0), ("oü", 170.0), ("òu", 160.0), ("óu", 150.0)]);
        let memory = Arc::make_mut(&mut rig.engine.memory);
        for word in ["ou", "où", "oû", "oü"] {
            memory.forget(word, |_| true);
        }
        let path: Vec<Sample> = synthswipe::fold("ou").iter().zip(0..).map(|(letter, index)| {
            let (x, y) = rig.center(&letter.to_string());
            Sample { x, y, t_ms: index * 40 }
        }).collect();
        assert_eq!(rig.engine.snapshot().unwrap().rank(&path), ["òu", "óu"]);
    }

    #[test]
    fn the_last_millisecond_of_the_clock_crashes_nothing() {
        let mut rig = plain_rig();
        let (x, y) = rig.center("⌫");
        let late = u64::MAX - 1;
        let step = rig.send(Event::Down { pointer: 0, x, y, t: late });
        assert_eq!(step.deadline, Some(u64::MAX));
        let held = rig.send(Event::Deadline { t: u64::MAX });
        assert_eq!(held.deadline, Some(u64::MAX));
        rig.send(Event::Up { pointer: 0, x, y, t: u64::MAX });
        rig.send(Event::Down { pointer: 0, x: 540.0, y: 10.0, t: u64::MAX });
    }

    #[test]
    fn a_delete_drag_to_the_end_of_the_float_range_crashes_nothing() {
        let mut rig = rig_with_text("une deux");
        let (x, y) = rig.center("⌫");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Move { pointer: 0, x: x - 100.0, y, t: t + 1 });
        rig.send(Event::Move { pointer: 0, x: f32::MIN, y, t: t + 2 });
    }

    #[test]
    fn the_end_of_a_word_may_be_any_letter() {
        let rig = rig_with_text("l’été’");
        assert_eq!(rig.engine.word_boundaries(1), 1);
        assert_eq!(rig.engine.word_boundaries(2), 4);
    }

    #[test]
    fn closing_the_panel_from_inside_closes_it_for_the_shell() {
        let mut rig = plain_rig();
        let step = rig.send(Event::CloseEmojiPanel);
        assert!(step.commands.contains(&Command::EmojiPanel { on: false, recents: Vec::new() }));
    }

    #[test]
    fn a_screen_readers_lift_types_the_key() {
        let mut rig = plain_rig();
        let (x, y) = rig.center("a");
        let t = rig.t + 700;
        rig.send(Event::HoverEnd { x, y, t });
        assert_eq!(rig.text, "a");
        assert_eq!(rig.engine.pointer, None);
        rig.send(Event::Down { pointer: 7, x: 540.0, y: 10.0, t: t + 900 });
        rig.send(Event::HoverEnd { x: 0.0, y: 0.0, t: t + 910 });
        assert_eq!(rig.engine.pointer, Some(7), "a real finger is left alone");
    }

    #[test]
    fn only_a_skin_tone_is_remembered() {
        let mut rig = plain_rig();
        let saved = |rig: &mut Rig, variant, variants| {
            rig.send(Event::ToneChosen { variant, variants }).commands.contains(&Command::SaveTone { tone: variant })
        };
        let all = SKIN_TONES as u32 + 1;
        assert!(saved(&mut rig, 3, all));
        assert!(saved(&mut rig, 0, all));
        assert!(saved(&mut rig, SKIN_TONES as u32, all));
        assert!(!saved(&mut rig, SKIN_TONES as u32 + 1, all + 1));
        assert!(!saved(&mut rig, 1, SKIN_TONES as u32));
    }

    #[test]
    fn the_shift_key_shows_its_three_states() {
        let mut rig = plain_rig();
        let shown = |step: Step| step.commands.iter().rev().find_map(|command| match command {
            Command::Look { shift, .. } => Some(*shift),
            _ => None,
        });
        rig.send(Event::Resize { width: 1080.0, screen_height: 2424.0, density: DENSITY });
        let (x, y) = rig.center("⇧");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        let on = rig.send(Event::Up { pointer: 0, x, y, t: t + 30 });
        assert_eq!(shown(on), Some(ShiftLook::On));
        rig.send(Event::Down { pointer: 0, x, y, t: t + 120 });
        let locked = rig.send(Event::Up { pointer: 0, x, y, t: t + 150 });
        assert_ne!(rig.engine.shift, Shift::OneShot);
        let last = shown(locked).unwrap_or(ShiftLook::Locked);
        assert_eq!(last, ShiftLook::Locked);
        rig.tap("⇧");
        assert_eq!(shown(rig.send(Event::Resize { width: 1080.0, screen_height: 2424.0, density: DENSITY })), Some(ShiftLook::Off));
    }

    #[test]
    fn a_new_height_traces_the_layout_again() {
        let (mut rig, _) = traced_rig(TEXT_FIELD);
        rig.swipe("bonjour");
        assert!(rig.engine.layout_traced);
        rig.send(Event::HeightScale { scale: 1.1 });
        assert!(!rig.engine.layout_traced);
    }

    #[test]
    fn a_gesture_in_the_emoji_search_is_no_kept_word() {
        let (mut rig, _) = traced_rig(TEXT_FIELD);
        rig.send(Event::OpenEmojiSearch);
        let step = rig.swipe_step("bonjour");
        assert_eq!(rig.engine.search.as_deref(), Some("bonjour"));
        assert_eq!(traces(&step), Vec::<&str>::new());
        assert!(rig.engine.pending.is_none());
    }

    #[test]
    fn a_suggestion_replaces_the_word_and_can_be_tapped_back() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.tap("x");
        rig.tap_at(rig.space());
        rig.swipe("ou");
        assert_eq!(rig.text, "X ou");
        let bar_y = 10.0;
        rig.tap_at((540.0, bar_y));
        assert_eq!(rig.text, "X où");
        rig.tap_at((540.0, bar_y));
        assert_eq!(rig.text, "X ou");
    }

    #[test]
    fn double_space_makes_a_full_stop() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.swipe("bonjour");
        let space = rig.space();
        rig.t += 100;
        let t = rig.t;
        rig.send(Event::Down { pointer: 0, x: space.0, y: space.1, t });
        rig.send(Event::Up { pointer: 0, x: space.0, y: space.1, t: t + 30 });
        rig.send(Event::Down { pointer: 0, x: space.0, y: space.1, t: t + 200 });
        rig.send(Event::Up { pointer: 0, x: space.0, y: space.1, t: t + 230 });
        assert_eq!(rig.text, "Bonjour. ");
    }

    #[test]
    fn a_held_key_opens_its_accents_and_release_types_the_first() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        let (x, y) = rig.center("e");
        let t = rig.t + 700;
        let step = rig.send(Event::Down { pointer: 0, x, y, t });
        assert_eq!(step.deadline, Some(t + LONG_PRESS_MS));
        let step = rig.send(Event::Deadline { t: t + LONG_PRESS_MS });
        assert!(step.commands.iter().any(|c| matches!(c, Command::Popup { items, .. } if items[0] == "é")));
        rig.send(Event::Up { pointer: 0, x, y, t: t + LONG_PRESS_MS + 50 });
        assert_eq!(rig.text, "é");
    }

    #[test]
    fn a_top_row_letter_without_accents_offers_its_digit() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        let (x, y) = rig.center("z");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Deadline { t: t + LONG_PRESS_MS });
        rig.send(Event::Up { pointer: 0, x, y, t: t + LONG_PRESS_MS + 50 });
        assert_eq!(rig.text, "2");
    }

    #[test]
    fn sliding_along_the_popup_picks_another_accent() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        let (x, y) = rig.center("e");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Deadline { t: t + LONG_PRESS_MS });
        let item = POPUP_ITEM_DP * DENSITY;
        rig.send(Event::Move { pointer: 0, x: x + item * 1.1, y, t: t + 400 });
        rig.send(Event::Up { pointer: 0, x: x + item * 1.1, y, t: t + 450 });
        assert_eq!(rig.text, "è");
    }

    #[test]
    fn a_slow_start_turns_the_popup_back_into_a_gesture() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        let (x, y) = rig.center("b");
        let (ox, oy) = rig.center("o");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        assert_eq!(popup_of("b", Purpose::Text), [] as [std::string::String; 0]);
        let (ax, ay) = rig.center("e");
        rig.send(Event::Up { pointer: 0, x, y, t: t + 10 });
        rig.text.clear();
        let t = t + 2000;
        rig.send(Event::Down { pointer: 0, x: ax, y: ay, t });
        rig.send(Event::Deadline { t: t + LONG_PRESS_MS });
        let far = POPUP_BAND_DP * DENSITY + 1.0;
        let step = rig.send(Event::Move { pointer: 0, x: ox, y: oy + far * 2.0, t: t + 500 });
        assert!(step.commands.contains(&Command::Trail { on: true }));
    }

    #[test]
    fn a_slow_start_on_a_digit_key_still_swipes() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        let (x, y) = rig.center("z");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Deadline { t: t + LONG_PRESS_MS });
        let travel = rig.engine.board.as_ref().unwrap().key_width;
        let step = rig.send(Event::Move { pointer: 0, x: x + travel, y, t: t + 400 });
        assert!(step.commands.contains(&Command::Trail { on: true }));
    }

    #[test]
    fn a_swipe_starts_soon_after_a_tap() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.tap("a");
        let (x, y) = rig.center("s");
        let t = rig.t + 140;
        rig.send(Event::Down { pointer: 0, x, y, t });
        let travel = rig.engine.board.as_ref().unwrap().key_width * 2.0;
        let step = rig.send(Event::Move { pointer: 0, x: x + travel, y, t: t + 60 });
        assert!(step.commands.contains(&Command::Trail { on: true }));
    }

    #[test]
    fn holding_delete_repeats_and_lifting_stops_it() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        for letter in ["a", "z", "e"] {
            rig.tap(letter);
        }
        let (x, y) = rig.center("⌫");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        let step = rig.send(Event::Deadline { t: t + DELETE_DELAY_MS });
        assert_eq!(rig.text, "az");
        assert_eq!(step.deadline, Some(t + DELETE_DELAY_MS + DELETE_REPEAT_MS));
        rig.send(Event::Deadline { t: t + DELETE_DELAY_MS + DELETE_REPEAT_MS });
        assert_eq!(rig.text, "a");
        let step = rig.send(Event::Up { pointer: 0, x, y, t: t + 500 });
        assert_eq!(step.deadline, None);
    }

    #[test]
    fn password_fields_never_gesture() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT | android::PASSWORD, ime_options: 0 });
        let (ax, ay) = rig.center("a");
        let (px, py) = rig.center("p");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x: ax, y: ay, t });
        let step = rig.send(Event::Move { pointer: 0, x: px, y: py, t: t + 50 });
        assert!(!step.commands.contains(&Command::Trail { on: true }));
    }

    #[test]
    fn two_quick_shift_taps_lock_capitals() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        let (x, y) = rig.center("⇧");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Up { pointer: 0, x, y, t: t + 30 });
        rig.send(Event::Down { pointer: 0, x, y, t: t + 120 });
        rig.send(Event::Up { pointer: 0, x, y, t: t + 150 });
        rig.tap("a");
        rig.tap("b");
        assert_eq!(rig.text, "AB");
    }

    #[test]
    fn a_sliding_shift_types_one_capital() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        let (x, y) = rig.center("⇧");
        let (ax, ay) = rig.center("a");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Move { pointer: 0, x: ax, y: ay, t: t + 50 });
        rig.send(Event::Up { pointer: 0, x: ax, y: ay, t: t + 80 });
        rig.tap("b");
        assert_eq!(rig.text, "Ab");
    }

    #[test]
    fn no_finger_means_no_deadline() {
        let mut rig = Rig::new(TEXT_FIELD);
        let (x, y) = rig.center("a");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        let step = rig.send(Event::Cancel);
        assert_eq!(step.deadline, None);
    }

    #[test]
    fn a_second_finger_completes_the_first_tap_in_order() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        let (ax, ay) = rig.center("a");
        let (zx, zy) = rig.center("z");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x: ax, y: ay, t });
        rig.send(Event::Down { pointer: 1, x: zx, y: zy, t: t + 30 });
        rig.send(Event::Up { pointer: 0, x: ax, y: ay, t: t + 40 });
        rig.send(Event::Up { pointer: 1, x: zx, y: zy, t: t + 60 });
        assert_eq!(rig.text, "az");
    }

    #[test]
    fn emoji_search_takes_the_keys_and_leaves_the_field_alone() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.engine.set_catalog(Arc::new(Catalog::parse("Food\t🍕\t\tpizza|pizza|fromage|cheese\n")));
        rig.send(Event::OpenEmojiSearch);
        rig.tap("f");
        rig.tap("r");
        assert_eq!(rig.text, "");
        assert_eq!(rig.engine.search_results(), ["🍕"]);
        rig.tap_at((10.0, 10.0));
        assert_eq!(rig.text, "🍕");
        assert!(rig.engine.search.is_none());
        assert_eq!(rig.engine.recents, ["🍕"]);
    }

    #[test]
    fn the_search_row_clears_then_leaves() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.send(Event::OpenEmojiSearch);
        rig.tap("f");
        assert_eq!(rig.engine.search.as_deref(), Some("f"));
        rig.tap_at((1070.0, -10.0));
        assert_eq!(rig.engine.search.as_deref(), Some(""));
        rig.tap_at((1070.0, -10.0));
        assert!(rig.engine.search.is_none());
    }

    #[test]
    fn the_bar_offers_sentence_starts_and_next_words() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.engine.set_language(
            Arc::new(Affinities::default()),
            Arc::new(Grammar::default()),
            Arc::new(NextWords::parse("<s>\tje the\nje\tsuis\n")),
        );
        rig.engine.clear_suggestions();
        assert_eq!(rig.engine.predictions, ["Je", "The"]);
        rig.tap_at((540.0, 10.0));
        assert_eq!(rig.text, "Je");
        rig.engine.clear_suggestions();
        assert_eq!(rig.engine.predictions, ["suis"]);
        rig.tap_at((540.0, 10.0));
        assert_eq!(rig.text, "Je suis");
    }

    #[test]
    fn predictions_after_a_sentence_are_capitalised() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.engine.set_language(
            Arc::new(Affinities::default()),
            Arc::new(Grammar::default()),
            Arc::new(NextWords::parse("<s>\tje the\n")),
        );
        rig.send(Event::LanguageReady);
        assert_eq!(rig.engine.predictions, ["Je", "The"]);
        rig.tap("a");
        rig.tap(".");
        rig.tap_at(rig.space());
        assert_eq!(rig.engine.predictions, ["Je", "The"]);
    }

    #[test]
    fn the_preview_follows_the_finger_and_matches_the_final_word() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        assert!(rig.engine.preview_job().is_none());
        let word = "bonjour";
        let points: Vec<(f32, f32)> = synthswipe::fold(word).iter().map(|l| rig.center(&l.to_string())).collect();
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x: points[0].0, y: points[0].1, t });
        for (index, point) in points.iter().enumerate().skip(1) {
            rig.send(Event::Move { pointer: 0, x: point.0, y: point.1, t: t + 40 * index as u64 });
        }
        let (decoding, path) = rig.engine.preview_job().unwrap();
        assert_eq!(decoding.preview(&path), "bonjour");
        let (x, y) = *points.last().unwrap();
        rig.send(Event::Up { pointer: 0, x, y, t: t + 400 });
        assert_eq!(rig.text, "bonjour");
        assert!(rig.engine.preview_job().is_none());
    }

    #[derive(Debug)]
    struct CountingEncoder(Arc<AtomicUsize>, bool);

    impl Encoder for CountingEncoder {
        fn encode(&self, _: &[f32], output: &mut [f32]) -> bool {
            self.0.fetch_add(1, Ordering::Relaxed);
            output.fill(0.0);
            self.1
        }
    }

    fn with_network(rig: &mut Rig, works: bool) -> Arc<AtomicUsize> {
        let mut file = MODEL_MAGIC.to_vec();
        file.resize(file.len() + MODEL_HEAD_BYTES, 0);
        file.push(1);
        let runs = Arc::new(AtomicUsize::new(0));
        let (head, _) = split_model(&file).unwrap();
        rig.engine.set_neural(Arc::new(Neural::new(head, Box::new(CountingEncoder(Arc::clone(&runs), works)))));
        runs
    }

    #[test]
    fn the_network_stays_out_until_it_is_turned_on() {
        let mut rig = Rig::new(TEXT_FIELD);
        let runs = with_network(&mut rig, true);
        rig.swipe("bonjour");
        assert_eq!(runs.load(Ordering::Relaxed), 0);
        assert_eq!(rig.text.to_lowercase(), "bonjour");
    }

    #[test]
    fn a_network_that_is_on_takes_part() {
        let mut rig = Rig::new(TEXT_FIELD);
        let runs = with_network(&mut rig, true);
        rig.send(Event::Neural { deciding: true });
        rig.swipe("bonjour");
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        assert_ne!(rig.text, "");
    }

    #[test]
    fn a_learned_word_never_outranks_the_lexicon_for_lack_of_geometry() {
        let mut rig = Rig::new(TEXT_FIELD);
        with_network(&mut rig, true);
        rig.send(Event::Neural { deciding: true });
        let memory = Arc::make_mut(&mut rig.engine.memory);
        for _ in 0..2 {
            memory.learn("<s>", "qqqq", |_| false);
        }
        rig.swipe("bonjour");
        assert_eq!(rig.text.to_lowercase(), "bonjour");
    }

    #[test]
    fn a_replay_reads_as_the_keyboard_does() {
        let mut rig = Rig::new(TEXT_FIELD);
        let lexicon = Lexicon::with_languages([
            ("suis", 124.0, FIRST_LANGUAGE),
            ("sous", 172.0, FIRST_LANGUAGE),
            ("je", 200.0, FIRST_LANGUAGE),
            ("the", 180.0, SECOND_LANGUAGE),
        ]);
        let grammar = Arc::new(Grammar::parse(&format!("{RULES}suis\t1\nsous\t0\n")));
        rig.engine.set_lexicon(Arc::new(lexicon));
        rig.engine.set_language(Arc::new(Affinities::default()), Arc::clone(&grammar), Arc::new(NextWords::default()));
        rig.send(Event::Text { text: "je ".to_owned() });
        rig.engine.leaning = next_leaning(LANGUAGE_START, FIRST_LANGUAGE);
        let path: Vec<Sample> = synthswipe::fold("sous").iter().zip(0..).map(|(letter, index)| {
            let (x, y) = rig.center(&letter.to_string());
            Sample { x, y, t_ms: index * 40 }
        }).collect();
        let live = rig.engine.snapshot().unwrap();
        let language = Language { lexicon: Arc::clone(&live.lexicon), affinities: None, grammar: Some(grammar), neural: None };
        let replay = Decoding::replaying(&language, Arc::clone(&live.layout), Params::default(), &["je".to_owned()]);
        assert_eq!(replay.previous, "je");
        assert!((replay.leaning - live.leaning).abs() < f32::EPSILON);
        assert_eq!(replay.rank(&path), live.rank(&path));
    }

    #[test]
    fn a_replay_with_no_history_starts_a_sentence() {
        let rig = Rig::new(TEXT_FIELD);
        let live = rig.engine.snapshot().unwrap();
        let language = Language { lexicon: Arc::clone(&live.lexicon), affinities: None, grammar: None, neural: None };
        let replay = Decoding::replaying(&language, Arc::clone(&live.layout), Params::default(), &[]);
        assert_eq!(replay.previous, SENTENCE_START);
        assert!((replay.leaning - LANGUAGE_START).abs() < f32::EPSILON);
    }

    #[test]
    fn a_snapshot_shares_the_layout() {
        let rig = plain_rig();
        let snapshot = rig.engine.snapshot().unwrap();
        assert!(Arc::ptr_eq(&snapshot.layout, rig.engine.layout().unwrap()));
    }

    #[test]
    fn a_failing_network_leaves_the_geometry_in_charge() {
        let mut rig = Rig::new(TEXT_FIELD);
        let runs = with_network(&mut rig, false);
        rig.send(Event::Neural { deciding: true });
        rig.swipe("bonjour");
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        assert_eq!(rig.text.to_lowercase(), "bonjour");
    }

    #[test]
    fn the_trace_records_what_the_other_reader_would_write() {
        let (mut rig, secret) = traced_rig(TEXT_FIELD);
        let runs = with_network(&mut rig, false);
        let step = rig.swipe_step("bonjour");
        let lines: Vec<String> = traces(&step).iter().map(|record| opened(&secret, record)).collect();
        let gesture = lines.iter().find(|line| line.starts_with("G\t")).unwrap();
        assert_eq!(gesture.rsplit('\t').nth(1), Some("bonjour"));
        assert_eq!(runs.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_field_that_forbids_learning_never_runs_the_other_reader() {
        let (mut rig, _) = traced_rig(Field { ime_options: android::NO_PERSONALIZED_LEARNING, ..TEXT_FIELD });
        let runs = with_network(&mut rig, true);
        rig.swipe("bonjour");
        assert_eq!(runs.load(Ordering::Relaxed), 0);
    }

    fn traces(step: &Step) -> Vec<&str> {
        step.commands
            .iter()
            .filter_map(|c| match c {
                Command::Trace { record } => Some(record.as_str()),
                _ => None,
            })
            .collect()
    }

    fn opened(secret: &[u8; 32], record: &str) -> String {
        let bytes = synthboard_seal::from_hex(record).unwrap();
        String::from_utf8(synthboard_seal::open(secret, &bytes).unwrap()).unwrap()
    }

    fn traced_rig(field: Field) -> (Rig, [u8; 32]) {
        let (secret, public) = synthboard_seal::generate_keys().unwrap();
        let mut rig = Rig::new(field);
        rig.engine.set_trace_key(public);
        rig.send(Event::Traces { on: true });
        (rig, secret)
    }

    #[test]
    fn without_a_key_no_trace_can_exist() {
        let mut rig = Rig::new(TEXT_FIELD);
        let step = rig.send(Event::Session { unix: 1 });
        assert_eq!(traces(&step), Vec::<&str>::new());
    }

    #[test]
    fn traces_are_sealed_before_they_leave_the_engine() {
        let (mut rig, secret) = traced_rig(TEXT_FIELD);
        let step = rig.send(Event::Session { unix: 42 });
        let record = traces(&step)[0];
        assert!(!record.contains("S\t42"));
        assert_eq!(opened(&secret, record), "S\t42");
    }

    #[test]
    fn a_field_that_forbids_learning_records_nothing() {
        let private = Field { input_type: android::CLASS_TEXT, ime_options: android::NO_PERSONALIZED_LEARNING };
        let (mut rig, _) = traced_rig(private);
        let step = rig.send(Event::Session { unix: 1 });
        assert_eq!(traces(&step), Vec::<&str>::new());
    }

    #[test]
    fn addresses_are_neither_learned_nor_traced() {
        let field = Field { input_type: android::CLASS_TEXT | android::URI, ime_options: 0 };
        assert!(!field.allows_learning());
    }

    #[test]
    fn a_password_never_enters_the_mirror() {
        let password = Field { input_type: android::CLASS_TEXT | android::PASSWORD, ime_options: 0 };
        let mut rig = Rig::new(password);
        rig.send(Event::Shown { field: password, before: "secret".to_owned(), after: "deux".to_owned(), start: 6, end: 6 });
        rig.tap("a");
        rig.send(Event::Context { before: "secret".to_owned(), after: "deux".to_owned() });
        assert_eq!(rig.engine.before, "");
        assert_eq!(rig.engine.after, "");
        assert!(!password.allows_reading());
    }

    #[test]
    fn closing_the_keyboard_wipes_what_it_read() {
        let mut rig = rig_with_text("mon message prive");
        rig.send(Event::OpenEmojiSearch);
        rig.tap("a");
        rig.send(Event::Hidden);
        assert_eq!(rig.engine.before, "");
        assert_eq!(rig.engine.after, "");
        assert!(rig.engine.search.is_none());
        assert_eq!(rig.engine.protected, Vec::<String>::new());
    }

    #[test]
    fn grammar_turns_sous_into_suis_after_je() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        let lexicon = Lexicon::new([("sous", 172.0), ("suis", 124.0), ("je", 200.0)]);
        rig.engine.set_lexicon(Arc::new(lexicon));
        rig.engine.set_language(
            Arc::new(Affinities::default()),
            Arc::new(Grammar::parse(&format!("{RULES}suis\t1\nsous\t0\n"))),
            Arc::new(NextWords::default()),
        );
        rig.send(Event::Text { text: "je ".to_owned() });
        rig.swipe("sous");
        assert!(rig.text.ends_with("suis"), "{}", rig.text);
    }

    /// A rig that reads this sentence, with these forms and words.
    fn sentence_rig(words: &[(&'static str, f32, u8)], forms: &str, sentence: &str) -> Rig {
        let mut rig = plain_rig();
        rig.engine.set_lexicon(Arc::new(Lexicon::with_languages(words.iter().copied())));
        let grammar = Grammar::parse(&format!("{RULES}{forms}"));
        rig.engine.set_language(Arc::new(Affinities::default()), Arc::new(grammar), Arc::new(NextWords::default()));
        rig.send(Event::Text { text: sentence.to_owned() });
        rig
    }

    fn ranked(rig: &Rig, word: &str) -> Vec<String> {
        let keys: Vec<(f32, f32)> = synthswipe::fold(word).iter().map(|letter| rig.center(&letter.to_string())).collect();
        let path: Vec<Sample> = keys.into_iter().zip(0..).map(|((x, y), index)| Sample { x, y, t_ms: index * 40 }).collect();
        rig.engine.snapshot().unwrap().rank(&path)
    }

    #[test]
    fn a_noun_after_a_modal_and_an_article_stays_the_noun() {
        let words = [("porte", 151.0, FIRST_LANGUAGE), ("porter", 132.0, FIRST_LANGUAGE), ("je", 200.0, FIRST_LANGUAGE)];
        let rig = sentence_rig(&words, "porte\t5\nporter\t64\n", "je veux la ");
        assert_eq!(ranked(&rig, "porte").first().map(String::as_str), Some("porte"));
    }

    #[test]
    fn french_grammar_never_rewrites_an_english_sentence() {
        let words = [
            ("user", 140.0, SECOND_LANGUAGE),
            ("usé", 150.0, FIRST_LANGUAGE),
            ("have", 180.0, SECOND_LANGUAGE),
            ("the", 200.0, SECOND_LANGUAGE),
        ];
        let mut rig = sentence_rig(&words, "user\t64\nusé\t128\n", "I have a ");
        rig.engine.leaning = next_leaning(next_leaning(LANGUAGE_START, SECOND_LANGUAGE), SECOND_LANGUAGE);
        assert!(rig.engine.leaning < 0.0);
        assert_eq!(ranked(&rig, "user").first().map(String::as_str), Some("user"));
    }

    #[test]
    fn agreement_counts_in_full_when_french_and_not_at_all_when_english() {
        let words = [("suis", 150.0, FIRST_LANGUAGE), ("sous", 150.0, FIRST_LANGUAGE), ("site", 150.0, SECOND_LANGUAGE)];
        let mut rig = sentence_rig(&words, "suis\t1\nsous\t2\nsite\t2\n", "je ");
        let agreement = |rig: &Rig, word: &str| {
            let decoding = rig.engine.snapshot().unwrap();
            let languages = decoding.lexicon.languages(word);
            decoding.agreement(&decoding.history, word, languages)
        };
        assert!((agreement(&rig, "suis") - GRAMMAR_WEIGHT).abs() < 0.001);
        assert!((agreement(&rig, "sous") + GRAMMAR_WEIGHT).abs() < 0.001);
        assert!(agreement(&rig, "site").abs() < 0.001, "only the second language");
        rig.engine.leaning = LANGUAGE_START / 2.0;
        assert!((agreement(&rig, "suis") - GRAMMAR_WEIGHT / 2.0).abs() < 0.001);
        rig.engine.leaning = -LANGUAGE_START;
        assert!(agreement(&rig, "sous").abs() < 0.001);
        assert!(agreement(&rig, "suis").abs() < 0.001);
    }

    #[test]
    fn each_field_type_opens_its_own_keys() {
        let keys = |input_type| {
            let rig = Rig::new(Field { input_type, ime_options: 0 });
            rig.engine.board.as_ref().unwrap().keys.iter().map(|key| key.label.clone()).collect::<Vec<_>>()
        };
        assert!(keys(android::CLASS_NUMBER).len() <= 16);
        assert!(keys(android::CLASS_PHONE).contains(&"*".to_owned()));
        assert!(keys(android::CLASS_TEXT | android::URI).contains(&"/".to_owned()));
        assert!(keys(android::CLASS_TEXT | android::EMAIL).contains(&"@".to_owned()));
    }

    #[test]
    fn forgetting_everything_empties_the_memory_and_recents() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        rig.send(Event::Text { text: "🍕".to_owned() });
        rig.send(Event::ForgetAll);
        assert_eq!(rig.engine.memory.to_text(), "");
        assert_eq!(rig.engine.recents, [] as [std::string::String; 0]);
    }

    #[test]
    fn the_same_gesture_follows_the_sessions_language() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.engine.set_lexicon(Arc::new(Lexicon::with_languages([
            ("il", 120.0, FIRST_LANGUAGE),
            ("i'll", 125.0, SECOND_LANGUAGE),
            ("the", 180.0, SECOND_LANGUAGE),
            ("what", 170.0, SECOND_LANGUAGE),
        ])));
        rig.engine.set_language(Arc::new(Affinities::default()), Arc::new(Grammar::parse(RULES)), Arc::new(NextWords::default()));
        rig.swipe("il");
        assert_eq!(rig.text, "il");
        rig.send(Event::Hidden);
        rig.text.clear();
        rig.send(Event::Shown { field: Field { input_type: android::CLASS_TEXT, ime_options: 0 }, before: String::new(), after: String::new(), start: 0, end: 0 });
        rig.swipe("the");
        rig.swipe("what");
        rig.swipe("il");
        assert!(rig.text.ends_with("I'll"), "{}", rig.text);
    }

    #[test]
    fn english_i_is_always_capital() {
        let grammar = Grammar::parse(RULES);
        assert_eq!(cased(Shift::Off, "i'll", Some(&grammar)), "I'll");
        assert_eq!(cased(Shift::Off, "il", Some(&grammar)), "il");
        assert_eq!(cased(Shift::Off, "i'll", None), "i'll");
    }

    #[test]
    fn the_word_typed_after_deleting_a_swipe_owns_that_gesture() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.swipe("bonjour");
        clear_word(&mut rig);
        assert_eq!(rig.text, "");
        type_word(&mut rig, "bjour");
        rig.tap_at(rig.space());
        rig.text.clear();
        rig.engine.before.clear();
        rig.swipe("bonjour");
        assert!(rig.text.ends_with("bjour"), "{}", rig.text);
    }

    #[test]
    fn the_trace_names_the_word_a_deleted_gesture_meant() {
        let (mut rig, secret) = traced_rig(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.swipe("bonjour");
        clear_word(&mut rig);
        type_word(&mut rig, "bjour");
        let (x, y) = rig.space();
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Up { pointer: 0, x, y, t: t + 30 });
        let step = rig.send(Event::Hidden);
        assert!(traces(&step).iter().any(|record| opened(&secret, record) == "F\tbjour"));
    }

    #[test]
    fn a_word_picked_from_the_bar_owns_that_gesture() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.swipe("ou");
        rig.tap_at((540.0, 10.0));
        assert_eq!(rig.text, "où");
        rig.swipe("ou");
        assert!(rig.text.ends_with("où"), "{}", rig.text);
    }

    #[test]
    fn choosing_a_word_twice_for_a_loose_gesture_makes_it_lead() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        let pitch = rig.engine.board.as_ref().and_then(|b| b.layout.as_ref()).unwrap().pitch();
        let close = |shift: f32| vec![[1.0 + shift, 1.0], [2.0 + shift, 1.0]];
        Arc::make_mut(&mut rig.engine.memory).add_trace("pue", close(0.3));
        assert_eq!(rig.engine.memory.trace_matches(&close(0.0)).first().map(|m| m.2), Some(1));
        Arc::make_mut(&mut rig.engine.memory).add_trace("pue", close(-0.3));
        assert_eq!(rig.engine.memory.trace_matches(&close(0.0)).first().map(|m| m.2), Some(2));
        assert!(pitch > 0.0);
    }

    #[test]
    fn teaching_saves_at_once_while_the_keyboard_stays_open() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.swipe("ou");
        let (x, y) = (540.0, 10.0);
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        let step = rig.send(Event::Up { pointer: 0, x, y, t: t + 40 });
        assert!(rig.saved(&step).unwrap().contains('~'));
    }

    fn plain_rig() -> Rig {
        Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 })
    }

    fn rig_with_text(before: &str) -> Rig {
        let mut rig = plain_rig();
        let cursor = utf16_len(before);
        rig.send(Event::Shown {
            field: Field { input_type: android::CLASS_TEXT, ime_options: 0 },
            before: before.to_owned(),
            after: String::new(),
            start: cursor,
            end: cursor,
        });
        rig.text = before.to_owned();
        rig
    }

    fn selects(step: &Step, start: u32, end: u32) -> bool {
        step.commands.contains(&Command::Select { start, end })
    }

    #[test]
    fn dragging_space_left_moves_by_grapheme_and_ignores_small_moves() {
        let mut rig = rig_with_text("abc");
        let (x, y) = rig.space();
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        let step = rig.send(Event::Move { pointer: 0, x: x - 10.0, y, t: t + 10 });
        assert!(!step.commands.iter().any(|c| matches!(c, Command::Select { .. })));
        rig.send(Event::Move { pointer: 0, x: x - 30.0, y, t: t + 20 });
        let step = rig.send(Event::Move { pointer: 0, x: x - 60.0, y, t: t + 30 });
        assert!(selects(&step, 1, 1), "{:?}", step.commands);
        rig.send(Event::Up { pointer: 0, x: x - 60.0, y, t: t + 40 });
        assert_eq!(rig.text, "abc");
    }

    #[test]
    fn a_cursor_drag_steps_over_a_whole_emoji() {
        let mut rig = rig_with_text("a👍🏽");
        let (x, y) = rig.space();
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Move { pointer: 0, x: x - 30.0, y, t: t + 20 });
        let step = rig.send(Event::Move { pointer: 0, x: x - 40.0, y, t: t + 30 });
        assert!(selects(&step, 1, 1), "{:?}", step.commands);
    }

    #[test]
    fn the_gesture_threshold_relaxes_after_a_tap() {
        let close = |a: f32, b: f32| (a - b).abs() < 0.001;
        assert!(close(gesture_slop(None), SLOP_KEYS));
        assert!(close(gesture_slop(Some(0)), FAST_TAP_SLOP_KEYS));
        assert!(close(gesture_slop(Some(225)), FAST_TAP_SLOP_KEYS.midpoint(SLOP_KEYS)));
        assert!(close(gesture_slop(Some(450)), SLOP_KEYS));
        assert!(close(gesture_slop(Some(FAST_TAP_MS - 1)), SLOP_KEYS));
        assert!(close(gesture_slop(Some(FAST_TAP_MS)), SLOP_KEYS));
        assert!(close(gesture_slop(Some(10_000)), SLOP_KEYS));
    }

    #[test]
    fn a_long_cursor_drag_keeps_counting_from_where_it_stood() {
        let mut rig = rig_with_text("abcdef");
        let (x, y) = rig.space();
        let step_px = CURSOR_STEP_DP * DENSITY;
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Move { pointer: 0, x: x - step_px - 1.0, y, t: t + 10 });
        let first = rig.send(Event::Move { pointer: 0, x: x - step_px * 2.0 - 1.0, y, t: t + 20 });
        assert!(selects(&first, 4, 4), "{:?}", first.commands);
        rig.send(Event::Selection { start: 4, end: 4 });
        let none = rig.send(Event::Move { pointer: 0, x: x - step_px * 2.0 - 2.0, y, t: t + 30 });
        assert!(!none.commands.iter().any(|c| matches!(c, Command::Select { .. })));
        let next = rig.send(Event::Move { pointer: 0, x: x - step_px * 3.0 - 1.0, y, t: t + 40 });
        assert!(selects(&next, 3, 3), "{:?}", next.commands);
    }

    #[test]
    fn delete_drag_counts_whole_word_steps_and_shrinks_back() {
        let mut rig = rig_with_text("une deux trois");
        let (x, y) = rig.center("⌫");
        let (start, word) = (DELETE_SWIPE_DP * DENSITY, DELETE_WORD_DP * DENSITY);
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Move { pointer: 0, x: x - start - 1.0, y, t: t + 10 });
        let one = rig.send(Event::Move { pointer: 0, x: x - start - 2.0, y, t: t + 20 });
        assert!(selects(&one, 9, 14), "{:?}", one.commands);
        let same = rig.send(Event::Move { pointer: 0, x: x - start - word + 4.0, y, t: t + 30 });
        assert!(!same.commands.iter().any(|c| matches!(c, Command::Select { .. })));
        let two = rig.send(Event::Move { pointer: 0, x: x - start - word - 1.0, y, t: t + 40 });
        assert!(selects(&two, 4, 14), "{:?}", two.commands);
        let back = rig.send(Event::Move { pointer: 0, x: x - start - 2.0, y, t: t + 50 });
        assert!(selects(&back, 9, 14), "{:?}", back.commands);
    }

    #[test]
    fn a_gesture_needs_the_full_slop_and_not_a_pixel_less() {
        let mut rig = plain_rig();
        let (x, y) = rig.center("s");
        let width = rig.engine.board.as_ref().unwrap().key_width;
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        let short = rig.send(Event::Move { pointer: 0, x: x + width * SLOP_KEYS - 1.0, y, t: t + 20 });
        assert!(!short.commands.contains(&Command::Trail { on: true }));
        let far = rig.send(Event::Move { pointer: 0, x: x + width * SLOP_KEYS + 1.0, y, t: t + 40 });
        assert!(far.commands.contains(&Command::Trail { on: true }));
    }

    fn drag_right(before: &str, after: &str, cursor: u32, distance: f32) -> Step {
        let mut rig = plain_rig();
        rig.send(Event::Shown {
            field: Field { input_type: android::CLASS_TEXT, ime_options: 0 },
            before: before.to_owned(),
            after: after.to_owned(),
            start: cursor,
            end: cursor,
        });
        let (x, y) = rig.space();
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Move { pointer: 0, x: x + 30.0, y, t: t + 20 });
        rig.send(Event::Move { pointer: 0, x: x + distance, y, t: t + 30 })
    }

    #[test]
    fn dragging_space_right_moves_forward_by_whole_characters() {
        assert!(selects(&drag_right("ab", "cdef", 2, 60.0), 4, 4));
        let step = drag_right("a", "👍🏽b", 1, 40.0);
        assert!(selects(&step, 5, 5), "{:?}", step.commands);
    }

    #[test]
    fn dragging_past_the_end_of_the_text_does_nothing() {
        let step = drag_right("abc", "", 3, 60.0);
        assert!(!step.commands.iter().any(|c| matches!(c, Command::Select { .. })));
    }

    #[test]
    fn a_screen_reader_hears_each_key_once() {
        let mut rig = plain_rig();
        let (x, y) = rig.center("a");
        let first = rig.send(Event::Hover { x, y });
        assert!(first.commands.contains(&Command::Announce { text: "a".to_owned(), icon: Icon::None }));
        let same = rig.send(Event::Hover { x: x + 1.0, y });
        assert!(!same.commands.iter().any(|c| matches!(c, Command::Announce { .. })));
        let (dx, dy) = rig.center("⌫");
        let delete = rig.send(Event::Hover { x: dx, y: dy });
        assert!(delete.commands.iter().any(|c| matches!(c, Command::Announce { icon: Icon::Delete, .. })));
    }

    #[test]
    fn right_after_a_tap_the_space_bar_needs_a_longer_drag() {
        let mut rig = plain_rig();
        rig.tap("a");
        let (x, y) = rig.space();
        let t = rig.t + 140;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Move { pointer: 0, x: x - 40.0, y, t: t + 10 });
        assert!(matches!(rig.engine.touch, Touch::Key { .. }));
        rig.send(Event::Move { pointer: 0, x: x - 70.0, y, t: t + 20 });
        assert!(matches!(rig.engine.touch, Touch::Cursor { .. }));
    }

    #[test]
    fn dragging_delete_selects_words_and_lifting_deletes_them() {
        let mut rig = rig_with_text("une deux trois");
        let (x, y) = rig.center("⌫");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Move { pointer: 0, x: x - 44.0, y, t: t + 10 });
        let step = rig.send(Event::Move { pointer: 0, x: x - 50.0, y, t: t + 20 });
        assert!(selects(&step, 9, 14), "{:?}", step.commands);
        let step = rig.send(Event::Move { pointer: 0, x: x - 110.0, y, t: t + 30 });
        assert!(selects(&step, 4, 14), "{:?}", step.commands);
        let step = rig.send(Event::Up { pointer: 0, x: x - 110.0, y, t: t + 40 });
        assert!(step.commands.contains(&Command::DeleteSelection));
        assert!(step.commands.contains(&Command::RequestContext));
    }

    #[test]
    fn a_small_drag_on_delete_stays_a_tap() {
        let mut rig = rig_with_text("ab");
        let (x, y) = rig.center("⌫");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Move { pointer: 0, x: x - 40.0, y, t: t + 10 });
        rig.send(Event::Up { pointer: 0, x: x - 40.0, y, t: t + 20 });
        assert_eq!(rig.text, "a");
    }

    #[test]
    fn each_key_arms_its_own_deadline() {
        let mut rig = plain_rig();
        let t = rig.t + 700;
        let due = |rig: &mut Rig, point: (f32, f32)| {
            let step = rig.send(Event::Down { pointer: 0, x: point.0, y: point.1, t });
            rig.send(Event::Cancel);
            step.deadline
        };
        let (space, delete, shift, letter) =
            (rig.space(), rig.center("⌫"), rig.center("⇧"), rig.center("a"));
        assert_eq!(due(&mut rig, space), Some(t + MENU_PRESS_MS));
        assert_eq!(due(&mut rig, delete), Some(t + DELETE_DELAY_MS));
        assert_eq!(due(&mut rig, shift), Some(t + MENU_PRESS_MS));
        assert_eq!(due(&mut rig, letter), Some(t + LONG_PRESS_MS));
        let enter = rig.engine.board.as_ref().unwrap().keys.iter().find(|k| k.action == Action::Enter).unwrap().center();
        assert_eq!(due(&mut rig, enter), None);
    }

    #[test]
    fn an_early_deadline_does_nothing_and_a_late_one_fires() {
        let mut rig = plain_rig();
        let (x, y) = rig.center("e");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        let early = rig.send(Event::Deadline { t: t + LONG_PRESS_MS - 1 });
        assert!(!early.commands.iter().any(|c| matches!(c, Command::Popup { .. })));
        assert_eq!(early.deadline, Some(t + LONG_PRESS_MS));
        let late = rig.send(Event::Deadline { t: t + LONG_PRESS_MS + 5 });
        assert!(late.commands.iter().any(|c| matches!(c, Command::Popup { .. })));
    }

    #[test]
    fn holding_space_opens_the_picker_and_types_nothing() {
        let mut rig = plain_rig();
        let (x, y) = rig.space();
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        let step = rig.send(Event::Deadline { t: t + MENU_PRESS_MS });
        assert!(step.commands.contains(&Command::Picker));
        assert_eq!(step.deadline, None);
        rig.send(Event::Up { pointer: 0, x, y, t: t + 600 });
        assert_eq!(rig.text, "");
    }

    #[test]
    fn holding_shift_locks_capitals() {
        let mut rig = plain_rig();
        let (x, y) = rig.center("⇧");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Deadline { t: t + MENU_PRESS_MS });
        rig.send(Event::Up { pointer: 0, x, y, t: t + 600 });
        assert_eq!(rig.engine.shift, Shift::Locked);
        rig.tap("a");
        rig.tap("z");
        assert_eq!(rig.text, "AZ");
        rig.tap("⇧");
        rig.tap("a");
        assert_eq!(rig.text, "AZa");
    }

    #[test]
    fn one_shift_tap_lasts_one_letter() {
        let mut rig = plain_rig();
        rig.tap("⇧");
        assert_eq!(rig.engine.shift, Shift::OneShot);
        rig.tap("a");
        rig.tap("z");
        assert_eq!(rig.text, "Az");
    }

    #[test]
    fn a_shifted_popup_offers_capitals() {
        let mut rig = plain_rig();
        rig.tap("⇧");
        let (x, y) = rig.center("e");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        let step = rig.send(Event::Deadline { t: t + LONG_PRESS_MS });
        assert!(step.commands.iter().any(|c| matches!(c, Command::Popup { items, .. } if items[0] == "É")));
    }

    #[test]
    fn the_popup_stays_on_screen_and_above_its_key() {
        let mut rig = plain_rig();
        let (x, y) = rig.center("p");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        let step = rig.send(Event::Deadline { t: t + LONG_PRESS_MS });
        let popup = step.commands.iter().find_map(|c| match c {
            Command::Popup { x, y, item_width, items, .. } => Some((*x, *y, *item_width, items.len())),
            _ => None,
        });
        let (left, top, width, count) = popup.unwrap();
        assert!(left + width * count as f32 <= 1080.0 + 0.5);
        assert!(top < y);
        assert!(left >= 0.0);
        let item = POPUP_ITEM_DP * DENSITY;
        assert!((width - item).abs() < 0.01);
    }

    #[test]
    fn leaving_a_popup_below_cancels_when_another_item_was_reached() {
        let mut rig = plain_rig();
        let (x, y) = rig.center("e");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Deadline { t: t + LONG_PRESS_MS });
        let item = POPUP_ITEM_DP * DENSITY;
        let step = rig.send(Event::Move { pointer: 0, x: x + item * 1.1, y, t: t + 400 });
        assert!(step.commands.iter().any(|c| matches!(c, Command::Popup { selected: 1, .. })));
        let below = y + POPUP_BAND_DP * DENSITY + 10.0;
        let step = rig.send(Event::Move { pointer: 0, x: x + item * 1.1, y: below, t: t + 450 });
        assert!(step.commands.iter().any(|c| matches!(c, Command::Popup { selected: -1, .. })));
        rig.send(Event::Up { pointer: 0, x, y: below, t: t + 500 });
        assert_eq!(rig.text, "");
    }

    #[test]
    fn the_bar_has_three_slots_at_fixed_places() {
        let rig = plain_rig();
        assert_eq!(rig.engine.slot_at(0.0), 1);
        assert_eq!(rig.engine.slot_at(1080.0 * 0.33 - 1.0), 1);
        assert_eq!(rig.engine.slot_at(1080.0 * 0.33 + 1.0), 0);
        assert_eq!(rig.engine.slot_at(1080.0 * 0.67 - 1.0), 0);
        assert_eq!(rig.engine.slot_at(1080.0 * 0.67 + 1.0), 2);
        assert!((rig.engine.bar_height() - BAR_DP * DENSITY).abs() < 0.01);
    }

    #[test]
    fn a_tap_in_the_bar_is_not_a_key() {
        let mut rig = plain_rig();
        rig.tap_at((100.0, BAR_DP * DENSITY - 1.0));
        assert_eq!(rig.text, "");
        rig.tap_at((100.0, BAR_DP * DENSITY + 1.0));
        assert_eq!(rig.text.chars().count(), 1);
    }

    #[test]
    fn moving_the_cursor_away_ends_the_word_in_progress() {
        let mut rig = plain_rig();
        type_word(&mut rig, "yha");
        assert!(rig.engine.typing.is_some());
        let step = rig.send(Event::Selection { start: 0, end: 0 });
        assert!(rig.engine.typing.is_none());
        assert!(step.commands.contains(&Command::RequestContext));
    }

    #[test]
    fn the_keyboards_own_edits_are_not_taken_for_a_cursor_move() {
        let mut rig = plain_rig();
        type_word(&mut rig, "yha");
        let step = rig.send(Event::Selection { start: 3, end: 3 });
        assert!(rig.engine.typing.is_some());
        assert!(!step.commands.contains(&Command::RequestContext));
    }

    #[test]
    fn an_emptied_field_restarts_the_language_and_learns_the_last_word() {
        let mut rig = plain_rig();
        rig.engine.leaning = -2.0;
        rig.swipe("bonjour");
        rig.send(Event::Selection { start: 0, end: 0 });
        assert!((rig.engine.leaning - LANGUAGE_START).abs() < f32::EPSILON);
        assert!(rig.engine.memory.familiarity("bonjour") > 0.0);
    }

    #[test]
    fn language_evidence_decays_and_stays_bounded() {
        let mut rig = plain_rig();
        rig.engine.set_lexicon(Arc::new(Lexicon::with_languages([("the", 180.0, SECOND_LANGUAGE), ("le", 180.0, FIRST_LANGUAGE), ("x", 1.0, 3)])));
        rig.engine.leaning = 1.0;
        rig.engine.update_leaning("the");
        assert!((rig.engine.leaning - (1.0 * LANGUAGE_MEMORY - 1.0)).abs() < 0.001);
        rig.engine.leaning = 1.0;
        rig.engine.update_leaning("x");
        assert!((rig.engine.leaning - 1.0).abs() < f32::EPSILON);
        for _ in 0..50 {
            rig.engine.update_leaning("le");
        }
        assert!(rig.engine.leaning <= LANGUAGE_LIMIT);
        for _ in 0..50 {
            rig.engine.update_leaning("the");
        }
        assert!(rig.engine.leaning >= -LANGUAGE_LIMIT);
    }

    #[test]
    fn the_language_tilt_only_moves_words_of_one_language() {
        assert!(language_tilt(FIRST_LANGUAGE, 2.0) > 0.0);
        assert!(language_tilt(SECOND_LANGUAGE, 2.0) < 0.0);
        assert!(language_tilt(FIRST_LANGUAGE | SECOND_LANGUAGE, 2.0).abs() < f32::EPSILON);
        assert!(language_tilt(0, 2.0).abs() < f32::EPSILON);
    }

    #[test]
    fn case_follows_the_model_word() {
        assert_eq!(case_like("été", "été"), "été");
        assert_eq!(case_like("été", "Bon"), "Été");
        assert_eq!(case_like("été", "BON"), "ÉTÉ");
        assert_eq!(case_like("été", "A"), "Été");
    }

    #[test]
    fn every_function_key_has_its_icon() {
        assert_eq!(icon_of(&Action::Shift), Icon::Shift);
        assert_eq!(icon_of(&Action::Delete), Icon::Delete);
        assert_eq!(icon_of(&Action::Enter), Icon::Enter);
        assert_eq!(icon_of(&Action::Cursor { forward: false }), Icon::CursorLeft);
        assert_eq!(icon_of(&Action::Cursor { forward: true }), Icon::CursorRight);
        assert_eq!(icon_of(&Action::Emoji), Icon::Emoji);
        assert_eq!(icon_of(&Action::Space), Icon::None);
    }

    #[test]
    fn the_search_cross_acts_only_at_the_right_end() {
        let mut rig = plain_rig();
        rig.send(Event::OpenEmojiSearch);
        rig.tap("f");
        rig.tap_at((100.0, -10.0));
        assert_eq!(rig.engine.search.as_deref(), Some("f"));
        rig.tap_at((1080.0 - BAR_DP * DENSITY + 1.0, -10.0));
        assert_eq!(rig.engine.search.as_deref(), Some(""));
    }

    #[test]
    fn addresses_get_no_automatic_space() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT | android::URI, ime_options: 0 });
        assert!(!rig.engine.field.allows_auto_spacing());
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        assert_eq!(rig.text, "bonjourbonsoir");
    }

    #[test]
    fn only_a_real_change_of_shift_relabels_the_keys() {
        let mut rig = plain_rig();
        let step = rig.engine.step(Event::Hidden);
        assert!(!step.commands.iter().any(|c| matches!(c, Command::Keys { .. })));
        rig.tap("⇧");
        let labels = rig.engine.step(Event::Resize { width: 1080.0, screen_height: 2424.0, density: DENSITY });
        let upper = labels.commands.iter().any(|c| matches!(c, Command::Keys { keys, .. } if keys.iter().any(|k| k.label == "A")));
        assert!(upper);
    }

    #[test]
    fn a_second_try_at_a_deleted_gesture_gives_another_word() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        let first = rig.text.clone();
        rig.tap("⌫");
        rig.swipe("ou");
        assert_ne!(rig.text, first);
        assert_ne!(rig.text, "");
    }

    #[test]
    fn a_kept_word_ends_the_second_try() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        rig.tap("⌫");
        rig.swipe("ou");
        assert!(rig.engine.retry.is_some());
        rig.swipe("bonjour");
        assert!(rig.engine.retry.is_none());
    }

    #[test]
    fn a_word_keeps_the_capitals_the_user_gave_it() {
        let mut rig = plain_rig();
        rig.engine.remember("voir".to_owned(), Vec::new(), "GitHub");
        rig.engine.confirm_pending();
        assert_eq!(rig.engine.memory.form("github"), "GitHub");
    }

    #[test]
    fn caps_lock_teaches_no_capitals() {
        let mut rig = plain_rig();
        rig.engine.shift = Shift::Locked;
        rig.engine.remember("voir".to_owned(), Vec::new(), "GITHUB");
        rig.engine.shift = Shift::Off;
        rig.engine.confirm_pending();
        assert_eq!(rig.engine.memory.form("github"), "github");
    }

    #[test]
    fn inner_capitals_count_even_at_a_sentence_start() {
        let mut rig = plain_rig();
        rig.engine.remember(SENTENCE_START.to_owned(), Vec::new(), "GitHub");
        rig.engine.confirm_pending();
        assert_eq!(rig.engine.memory.form("github"), "GitHub");
    }

    #[test]
    fn a_phrasing_from_the_bar_is_written_word_by_word() {
        let mut rig = plain_rig();
        rig.send(Event::Text { text: "je ".to_owned() });
        rig.engine.predictions = vec!["te tiens au courant".to_owned()];
        rig.tap_at((540.0, 10.0));
        rig.tap_at((100.0, 10.0));
        assert!(rig.text.ends_with("je te tiens au courant"), "{}", rig.text);
    }

    #[test]
    fn a_gesture_dismisses_the_undo_offer() {
        let mut rig = plain_rig();
        rig.engine.undo = Some("deux".to_owned());
        rig.swipe("bonjour");
        assert_eq!(rig.engine.undo, None);
    }

    #[test]
    fn closing_wipes_the_undo_offer() {
        let mut rig = rig_with_text("une deux");
        rig.engine.undo = Some("deux".to_owned());
        rig.send(Event::Hidden);
        assert_eq!(rig.engine.undo, None);
    }

    #[test]
    fn closing_lets_go_of_memory_and_opening_takes_it_back() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        let step = rig.send(Event::Hidden);
        let text = rig.saved(&step).unwrap();
        assert_eq!(rig.engine.memory.to_text(), "");
        rig.send(Event::Shown { field: rig.engine.field, before: String::new(), after: String::new(), start: 0, end: 0 });
        rig.engine.load_memory(&text);
        assert!(rig.engine.memory.familiarity("bonjour") > 0.0);
    }

    #[test]
    fn nothing_is_saved_before_memory_arrives() {
        let mut rig = plain_rig();
        rig.send(Event::Hidden);
        rig.send(Event::Shown { field: rig.engine.field, before: String::new(), after: String::new(), start: 0, end: 0 });
        rig.swipe("bonjour");
        let step = rig.send(Event::Hidden);
        assert!(!step.commands.iter().any(|c| matches!(c, Command::SaveMemory)));
    }

    #[test]
    fn enter_runs_the_fields_action_or_starts_a_line() {
        let of = |ime_options| Field { input_type: android::CLASS_TEXT, ime_options }.enter();
        assert_eq!(of(0), Command::NewLine);
        assert_eq!(of(android::ACTION_NONE), Command::NewLine);
        assert_eq!(of(3), Command::EditorAction { action: 3 });
        assert_eq!(of(3 | android::NO_ENTER_ACTION), Command::NewLine);
    }

    #[test]
    fn the_screen_is_protected_unless_allowed_and_always_for_a_secret() {
        let mut rig = plain_rig();
        let text = rig.engine.field;
        let secret = Field { input_type: android::CLASS_TEXT | android::PASSWORD, ime_options: 0 };
        let shown = |rig: &mut Rig, field| {
            rig.send(Event::Shown { field, before: String::new(), after: String::new(), start: 0, end: 0 })
        };
        assert!(shown(&mut rig, text).commands.contains(&Command::ProtectScreen { on: true }));
        rig.send(Event::Screenshots { allowed: true });
        assert!(shown(&mut rig, text).commands.contains(&Command::ProtectScreen { on: false }));
        assert!(shown(&mut rig, secret).commands.contains(&Command::ProtectScreen { on: true }));
    }

    #[test]
    fn a_later_save_replaces_one_not_yet_sealed() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        let step = rig.send(Event::Hidden);
        assert!(rig.saved(&step).unwrap().contains("bonsoir"));
        assert!(rig.engine.take_unsaved().is_none());
    }

    #[test]
    fn memory_read_too_late_stays_out_of_ram() {
        let mut rig = plain_rig();
        rig.send(Event::Hidden);
        rig.engine.load_memory("bonjour\t3\n");
        assert_eq!(rig.engine.memory.to_text(), "");
    }

    #[test]
    fn closing_wipes_every_word_held() {
        let mut rig = rig_with_text("une deux");
        rig.engine.predictions = vec!["trois".to_owned()];
        rig.engine.corrected = Some(Corrected { typed: "a".to_owned(), written: "b".to_owned() });
        rig.send(Event::Hidden);
        assert_eq!(rig.engine.predictions, Vec::<String>::new());
        assert!(rig.engine.corrected.is_none());
        assert_eq!(rig.engine.before, "");
    }

    #[test]
    fn a_new_mirror_replaces_the_old_one_whole() {
        let mut target = "ancien texte".to_owned();
        replace_wiped(&mut target, "neuf".to_owned());
        assert_eq!(target, "neuf");
    }

    #[test]
    fn a_screen_reader_never_names_a_secret_key() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT | android::PASSWORD, ime_options: 0 });
        let (x, y) = rig.center("a");
        let step = rig.send(Event::Hover { x, y });
        assert!(step.commands.contains(&Command::Announce { text: SECRET_KEY.to_owned(), icon: Icon::None }));
    }

    fn mail_rig() -> Rig {
        Rig::new(Field { input_type: android::CLASS_TEXT | android::EMAIL, ime_options: 0 })
    }

    #[test]
    fn an_email_field_has_its_at_key_beside_the_space_bar() {
        let rig = mail_rig();
        let (_, at) = rig.center("@");
        assert!(at > rig.center("w").1);
    }

    #[test]
    fn after_the_at_sign_the_bar_offers_mail_domains() {
        let mut rig = mail_rig();
        rig.tap("@");
        let offered = rig.engine.offered_domains();
        assert_eq!(offered.first().map(String::as_str), Some("gmail.com"));
        assert_eq!(offered.len(), 3);
    }

    #[test]
    fn a_domain_replaces_what_was_typed_of_it() {
        let mut rig = mail_rig();
        rig.send(Event::Text { text: "john@gm".to_owned() });
        rig.tap_at((540.0, 10.0));
        assert_eq!(rig.text, "john@gmail.com");
    }

    #[test]
    fn domains_never_appear_outside_email_fields() {
        let mut rig = plain_rig();
        rig.send(Event::Text { text: "john@".to_owned() });
        assert_eq!(rig.engine.offered_domains(), Vec::<String>::new());
    }

    #[test]
    fn each_field_opens_on_its_own_keys() {
        let of = |input_type| Field { input_type, ime_options: 0 }.base_layer();
        assert_eq!(of(android::CLASS_TEXT), Layer::Alpha);
        assert_eq!(of(android::CLASS_NUMBER), Layer::Numbers);
        assert_eq!(of(android::CLASS_PHONE), Layer::Phone);
        assert_eq!(of(android::CLASS_DATETIME), Layer::Date);
    }

    #[test]
    fn a_long_press_on_the_dot_of_an_address_offers_endings() {
        assert_eq!(popup_of(".", Purpose::Url).first().map(String::as_str), Some(".com"));
        assert_eq!(popup_of(".", Purpose::Email).len(), 4);
        assert_eq!(popup_of(".", Purpose::Text), Vec::<String>::new());
    }

    #[test]
    fn a_hidden_keyboard_ignores_the_field_that_has_focus() {
        let mut rig = rig_with_text("bonjour");
        rig.send(Event::Hidden);
        let step = rig.send(Event::Selection { start: 3, end: 3 });
        assert!(!step.commands.contains(&Command::RequestContext));
        rig.send(Event::Context { before: "secret".to_owned(), after: String::new() });
        assert_eq!(rig.engine.before, "");
    }

    #[test]
    fn a_password_never_gathers_in_memory() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT | android::PASSWORD, ime_options: 0 });
        rig.tap("a");
        rig.tap("z");
        assert!(rig.engine.typing.is_none());
    }

    #[test]
    fn a_restarted_field_keeps_what_was_learned_and_carries_nothing_over() {
        let mut rig = rig_with_text("une deux");
        rig.engine.undo = Some("deux".to_owned());
        rig.engine.import_for_test("bonjour\t3\n");
        let field = Field { input_type: android::CLASS_TEXT | android::PASSWORD, ime_options: 0 };
        rig.send(Event::Shown { field, before: String::new(), after: String::new(), start: 0, end: 0 });
        assert_eq!(rig.engine.undo, None);
        rig.engine.load_memory("");
        assert!(rig.engine.memory.familiarity("bonjour") > 0.0);
    }

    #[test]
    fn erasing_while_open_leaves_nothing_to_save_with_an_old_key() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.send(Event::ForgetAll);
        let step = rig.send(Event::Hidden);
        assert!(rig.saved(&step).is_none());
    }

    #[test]
    fn a_change_of_mind_after_a_delete_teaches_nothing() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.tap("⌫");
        type_word(&mut rig, "ou");
        rig.send(Event::Hidden);
        assert!(!rig.engine.memory.to_text().contains('~'));
    }

    #[test]
    fn capitals_from_a_field_are_not_a_spelling() {
        let mut rig = plain_rig();
        rig.engine.word_shift = Shift::Auto;
        rig.engine.remember("le".to_owned(), Vec::new(), "Chat");
        rig.engine.confirm_pending();
        assert_eq!(rig.engine.memory.form("chat"), "chat");
        rig.engine.word_shift = Shift::Auto;
        rig.engine.remember("le".to_owned(), Vec::new(), "GitHub");
        rig.engine.confirm_pending();
        assert_eq!(rig.engine.memory.form("github"), "GitHub");
    }

    #[test]
    fn a_late_confirmation_is_still_ours() {
        let mut rig = plain_rig();
        rig.send(Event::Text { text: "abc".to_owned() });
        rig.tap("a");
        rig.tap("z");
        rig.engine.expected_selections = vec![4, 5];
        rig.engine.cursor = 5;
        let early = rig.send(Event::Selection { start: 4, end: 4 });
        assert!(!early.commands.contains(&Command::RequestContext));
        assert_eq!(rig.engine.expected_selections, [5]);
    }

    #[test]
    fn a_moved_cursor_withdraws_the_undo_offer() {
        let mut rig = rig_with_text("une deux");
        rig.engine.undo = Some("deux".to_owned());
        rig.send(Event::Selection { start: 1, end: 1 });
        assert_eq!(rig.engine.undo, None);
    }

    #[test]
    fn a_recovered_engine_keeps_all_it_was_configured_with() {
        let mut rig = plain_rig();
        rig.engine.set_trace_key([2; KEY_BYTES]);
        rig.engine.affinities = Some(Arc::new(Affinities::from_bytes(&[])));
        rig.engine.grammar = Some(Arc::new(Grammar::parse("")));
        rig.engine.next_words = Some(Arc::new(NextWords::parse("")));
        rig.engine.catalog = Some(Arc::new(Catalog::parse("")));
        rig.engine.height_scale = 1.1;
        rig.send(Event::Alphabet { qwerty: true });
        let engine = rig.engine.recovered();
        assert_eq!(engine.trace_key, Some([2; KEY_BYTES]));
        assert_eq!(engine.memory_key, Some([1; KEY_BYTES]));
        assert_eq!(engine.alphabet, Alphabet::Qwerty);
        assert!((engine.height_scale - 1.1).abs() < f32::EPSILON);
        assert!(engine.affinities.is_some() && engine.grammar.is_some());
        assert!(engine.next_words.is_some() && engine.catalog.is_some());
    }

    #[test]
    fn a_recovered_engine_keeps_the_network_and_the_switches() {
        let mut rig = plain_rig();
        with_network(&mut rig, true);
        rig.send(Event::Neural { deciding: true });
        rig.send(Event::Traces { on: true });
        rig.send(Event::Screenshots { allowed: true });
        let engine = rig.engine.recovered();
        assert!(engine.neural.is_some());
        assert!(engine.neural_decides);
        assert!(engine.tracing);
        assert!(engine.screenshots);
    }

    #[test]
    fn a_panic_in_a_password_field_does_not_open_it() {
        let password = Field { input_type: android::CLASS_TEXT | android::PASSWORD, ime_options: 0 };
        let mut rig = Rig::new(password);
        rig.engine = rig.engine.recovered();
        assert_eq!(rig.engine.field, password);
        rig.tap("a");
        assert!(rig.engine.typing.is_none());
        assert_eq!(rig.engine.before, "");
        let (x, y) = rig.center("a");
        assert!(rig.send(Event::Hover { x, y }).commands.contains(&Command::Announce { text: SECRET_KEY.to_owned(), icon: Icon::None }));
        assert!(!rig.engine.can_gesture());
    }

    #[test]
    fn a_recovered_engine_stays_on_the_keys_of_its_field() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_NUMBER, ime_options: 0 });
        rig.engine = rig.engine.recovered();
        assert_eq!(rig.engine.layer, Layer::Numbers);
    }

    #[test]
    fn nothing_typed_stays_after_closing() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        rig.tap_at((540.0, 10.0));
        rig.swipe("été");
        type_word(&mut rig, "ou");
        assert!(rig.engine.tap_point.iter().any(|value| value.abs() > 0.0));
        rig.send(Event::Hidden);
        assert_eq!(rig.engine.learned.len(), 0);
        assert_eq!(rig.engine.fresh.len(), 0);
        assert!(rig.engine.pending.is_none());
        assert!(rig.engine.typing.is_none());
        assert!(rig.engine.last_word.is_none());
        assert!(rig.engine.retry.is_none());
        assert!(rig.engine.failed_gesture.is_none());
        assert_eq!(rig.engine.tap_point, [0.0; 2]);
    }

    #[test]
    fn erasing_everything_leaves_no_session_word() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.swipe("ou");
        rig.tap_at((540.0, 10.0));
        rig.swipe("bonsoir");
        rig.swipe("bonjour");
        rig.tap("⌫");
        assert_ne!(rig.engine.learned.len(), 0);
        assert_ne!(rig.engine.fresh.len(), 0);
        assert!(rig.engine.failed_gesture.is_some());
        rig.send(Event::ForgetAll);
        assert_eq!(rig.engine.learned.len(), 0);
        assert_eq!(rig.engine.fresh.len(), 0);
        assert!(rig.engine.failed_gesture.is_none());
    }

    #[test]
    fn a_forgotten_word_no_longer_leads_for_a_fresh_correction() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        let gesture = rig.engine.last_word.as_ref().unwrap().gesture.clone();
        rig.tap_at((540.0, 10.0));
        let chosen = rig.text.clone();
        rig.engine.forget(&chosen);
        assert_eq!(rig.engine.fresh.len(), 0);
        assert!(!rig.engine.snapshot().unwrap().rank(&gesture).contains(&chosen));
    }

    #[test]
    fn rank_skips_a_blocked_fresh_word_even_if_it_is_still_held() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        let gesture = rig.engine.last_word.as_ref().unwrap().gesture.clone();
        rig.tap_at((540.0, 10.0));
        let chosen = rig.text.clone();
        Arc::make_mut(&mut rig.engine.memory).forget(&chosen, |_| true);
        assert_ne!(rig.engine.fresh.len(), 0);
        assert!(!rig.engine.snapshot().unwrap().rank(&gesture).contains(&chosen));
    }

    #[test]
    fn taking_a_word_back_restores_its_form() {
        let mut rig = plain_rig();
        Arc::make_mut(&mut rig.engine.memory).set_form("GitHub");
        rig.send(Event::Text { text: "voir ".to_owned() });
        rig.engine.remember("voir".to_owned(), Vec::new(), "GITHUB");
        rig.engine.confirm_pending();
        assert_eq!(rig.engine.memory.form("github"), "GITHUB");
        let erased = rig.engine.learned.split_off(0);
        rig.engine.take_back(erased);
        assert_eq!(rig.engine.memory.form("github"), "GitHub");
    }

    #[test]
    fn taking_a_word_back_removes_a_form_it_brought() {
        let mut rig = plain_rig();
        rig.engine.remember("voir".to_owned(), Vec::new(), "GitHub");
        rig.engine.confirm_pending();
        let erased = rig.engine.learned.split_off(0);
        rig.engine.take_back(erased);
        assert_eq!(rig.engine.memory.form("github"), "github");
    }

    #[test]
    fn taking_a_word_back_blocks_it_again() {
        let mut rig = plain_rig();
        Arc::make_mut(&mut rig.engine.memory).forget("zxcv", |_| false);
        for _ in 0..2 {
            rig.engine.remember("voir".to_owned(), Vec::new(), "zxcv");
            rig.engine.confirm_pending();
        }
        assert!(!rig.engine.memory.is_blocked("zxcv"));
        let erased = rig.engine.learned.split_off(1);
        rig.engine.take_back(erased);
        assert!(rig.engine.memory.is_blocked("zxcv"));
        assert!(rig.engine.memory.extra_words().is_none());
    }

    #[test]
    fn taking_a_word_back_takes_back_the_gesture_it_taught() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        clear_word(&mut rig);
        type_word(&mut rig, "bjour");
        rig.tap_at(rig.space());
        rig.engine.confirm_pending();
        assert!(rig.engine.memory.to_text().contains('~'));
        assert_eq!(rig.engine.fresh.len(), 1);
        while !rig.text.is_empty() {
            rig.tap("⌫");
        }
        assert!(!rig.engine.memory.to_text().contains('~'));
        assert_eq!(rig.engine.fresh.len(), 0);
    }

    #[test]
    fn a_rejected_pick_from_the_bar_teaches_nothing() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        rig.tap_at((540.0, 10.0));
        assert!(rig.engine.memory.to_text().contains('~'));
        rig.tap("⌫");
        assert!(!rig.engine.memory.to_text().contains('~'));
        assert_eq!(rig.engine.fresh.len(), 0);
    }

    #[test]
    fn memory_arriving_late_is_not_charged_for_words_learned_before_it() {
        let mut rig = plain_rig();
        rig.send(Event::Hidden);
        rig.send(Event::Shown { field: rig.engine.field, before: String::new(), after: String::new(), start: 0, end: 0 });
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        assert_eq!(rig.engine.learned.len(), 1);
        rig.engine.load_memory("bonjour\t5\n<s>\tbonjour\t5\n");
        assert_eq!(rig.engine.learned.len(), 0);
        rig.send(Event::Selection { start: 7, end: 7 });
        let before = rig.engine.memory.familiarity("bonjour");
        rig.engine.unlearn_erased();
        assert!((rig.engine.memory.familiarity("bonjour") - before).abs() < f32::EPSILON);
    }

    #[test]
    fn what_backspace_left_is_not_learned_on_closing() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.tap("⌫");
        assert!(rig.engine.typing.as_ref().is_some_and(|typing| typing.remnant));
        let step = rig.send(Event::Hidden);
        assert!(rig.saved(&step).is_none_or(|text| !text.contains("bonjou")));
    }

    #[test]
    fn a_tapped_word_is_still_learned_on_closing() {
        let mut rig = plain_rig();
        type_word(&mut rig, "ou");
        let step = rig.send(Event::Hidden);
        assert!(rig.saved(&step).unwrap().contains("ou"));
    }

    #[test]
    fn closing_during_a_search_closes_its_row() {
        let mut rig = plain_rig();
        rig.send(Event::OpenEmojiSearch);
        let step = rig.send(Event::Hidden);
        assert!(step.commands.contains(&Command::EmojiSearch { on: false, query: String::new(), results: Vec::new() }));
    }

    #[test]
    fn traces_off_seals_nothing_and_skips_the_second_reading() {
        let (mut rig, _) = traced_rig(TEXT_FIELD);
        let runs = with_network(&mut rig, false);
        rig.send(Event::Traces { on: false });
        let step = rig.swipe_step("bonjour");
        assert_eq!(traces(&step), Vec::<&str>::new());
        assert_eq!(runs.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn traces_stay_off_until_the_shell_turns_them_on() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.engine.set_trace_key([3; KEY_BYTES]);
        assert_eq!(traces(&rig.send(Event::Session { unix: 1 })), Vec::<&str>::new());
    }

    #[test]
    fn a_gesture_must_fit_a_word_all_along() {
        let rig = plain_rig();
        let at = |label: &str| {
            let (x, y) = rig.center(label);
            Sample { x, y, t_ms: 0 }
        };
        let path = [at("b"), at("o"), at("n")];
        assert!(rig.engine.gesture_fits("bon", &path));
        assert!(!rig.engine.gesture_fits("sel", &path));
        assert!(!rig.engine.gesture_fits("bon", &[at("b"), at("o"), at("a")]));
        assert!(!rig.engine.gesture_fits("non", &[at("a"), at("o"), at("n")]));
        assert!(!rig.engine.gesture_fits("bzn", &path), "same ends, another middle");
    }

    #[test]
    fn a_tapped_word_in_a_capitalising_field_learns_no_capital() {
        let field = Field { input_type: android::CLASS_TEXT | android::CAP_WORDS, ime_options: 0 };
        let mut rig = Rig::new(field);
        rig.send(Event::Text { text: "voir ".to_owned() });
        type_word(&mut rig, "chat");
        rig.tap_at(rig.space());
        rig.send(Event::Hidden);
        assert_eq!(rig.engine.memory.form("chat"), "chat");
    }

    #[test]
    fn erasing_while_hidden_leaves_nothing_held() {
        let mut rig = plain_rig();
        rig.send(Event::Hidden);
        rig.send(Event::ForgetAll);
        assert_eq!(rig.engine.held, Held::Nothing);
    }

    #[test]
    fn a_recovered_engine_can_type() {
        let mut rig = plain_rig();
        let mut engine = rig.engine.recovered();
        engine.step(Event::Shown { field: rig.engine.field, before: String::new(), after: String::new(), start: 0, end: 0 });
        assert!(engine.board.is_some());
        assert!(engine.lexicon().is_some());
        rig.engine = engine;
        rig.tap("a");
        assert_eq!(rig.text, "a");
    }

    #[test]
    fn a_phrase_in_the_bar_is_forgotten_by_its_first_word() {
        let mut rig = plain_rig();
        rig.engine.predictions = vec!["tiens au courant".to_owned()];
        assert_eq!(rig.engine.slot_word(540.0).as_deref(), Some("tiens"));
    }

    #[test]
    fn the_layout_follows_the_choice_of_letters() {
        let mut rig = plain_rig();
        let azerty = rig.center("a").0;
        rig.send(Event::Alphabet { qwerty: true });
        assert!(rig.center("a").1 > rig.center("q").1);
        assert!((rig.center("q").0 - azerty).abs() < 1.0);
    }

    #[test]
    fn a_password_field_is_never_asked_for_its_text() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT | android::PASSWORD, ime_options: 0 });
        let step = rig.send(Event::Selection { start: 4, end: 4 });
        assert!(!step.commands.contains(&Command::RequestContext));
    }

    #[test]
    fn a_numeric_pin_is_a_password_and_a_number_is_not() {
        let pin = Field { input_type: android::CLASS_NUMBER | android::NUMBER_PASSWORD, ime_options: 0 };
        let number = Field { input_type: android::CLASS_NUMBER, ime_options: 0 };
        assert!(!pin.allows_reading());
        assert!(number.allows_reading());
    }

    #[test]
    fn a_retry_needs_a_real_gesture_close_to_the_first() {
        let mut rig = plain_rig();
        let near = [Sample { x: 100.0, y: 300.0, t_ms: 0 }, Sample { x: 900.0, y: 300.0, t_ms: 100 }];
        let far = [Sample { x: 900.0, y: 900.0, t_ms: 0 }, Sample { x: 100.0, y: 300.0, t_ms: 100 }];
        rig.engine.note_retry("ou", &near[..1]);
        assert!(rig.engine.retry.is_none());
        rig.engine.note_retry("ou", &near);
        rig.engine.note_retry("où", &near);
        assert_eq!(rig.engine.retry.as_ref().map(|retry| retry.words.len()), Some(2));
        rig.engine.note_retry("eu", &far);
        assert_eq!(rig.engine.retry.as_ref().map(|retry| retry.words.len()), Some(1));
    }

    #[test]
    fn a_password_gives_nothing_to_undo() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT | android::PASSWORD, ime_options: 0 });
        rig.engine.offer_undo(1);
        assert_eq!(rig.engine.undo, None);
    }

    #[test]
    fn a_capital_at_a_sentence_start_teaches_nothing() {
        let mut rig = plain_rig();
        rig.engine.remember(SENTENCE_START.to_owned(), Vec::new(), "Bonjour");
        rig.engine.confirm_pending();
        assert_eq!(rig.engine.memory.form("bonjour"), "bonjour");
    }

    #[test]
    fn a_failed_gesture_teaches_only_the_word_finally_kept() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.tap("⌫");
        rig.swipe("bonsoir");
        rig.tap("⌫");
        assert_eq!(rig.engine.memory.familiarity("bonsoir"), 0.0);
    }

    #[test]
    fn a_delete_drag_can_be_undone_once() {
        let mut rig = rig_with_text("une deux");
        let (x, y) = rig.center("⌫");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Move { pointer: 0, x: x - 44.0, y, t: t + 10 });
        rig.send(Event::Move { pointer: 0, x: x - 50.0, y, t: t + 20 });
        let lift = rig.send(Event::Up { pointer: 0, x: x - 50.0, y, t: t + 30 });
        assert!(lift.commands.contains(&Command::UndoBar { offered: true }));
        assert_eq!(rig.engine.undo.as_deref(), Some("deux"));
        rig.engine.before = "une ".to_owned();
        rig.tap_at((540.0, 10.0));
        assert!(rig.text.ends_with("deux"), "{}", rig.text);
        assert_eq!(rig.engine.undo, None);
    }

    #[test]
    fn typing_dismisses_the_undo_offer() {
        let mut rig = rig_with_text("une deux");
        rig.engine.undo = Some("deux".to_owned());
        rig.tap("a");
        assert_eq!(rig.engine.undo, None);
    }

    #[test]
    fn a_password_field_never_predicts() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT | android::PASSWORD, ime_options: 0 });
        rig.engine.set_language(Arc::new(Affinities::default()), Arc::new(Grammar::default()), Arc::new(NextWords::parse("<s>\tje\n")));
        rig.engine.clear_suggestions();
        assert_eq!(rig.engine.predictions, [] as [std::string::String; 0]);
    }

    fn type_word(rig: &mut Rig, word: &str) {
        for letter in word.chars() {
            rig.tap(&letter.to_string());
        }
    }

    #[test]
    fn yhan_is_offered_as_than_and_corrected_at_the_space() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        type_word(&mut rig, "yhan");
        let offered = rig.engine.typing.as_ref().map_or_default(|t| t.offered.clone());
        assert_eq!(offered.first().map(String::as_str), Some("than"));
        assert!(offered.contains(&"yhan".to_owned()));
        rig.tap_at(rig.space());
        assert_eq!(rig.text, "than ");
    }

    fn listed_rig(words: &[(&str, f32)]) -> Rig {
        let mut rig = plain_rig();
        rig.engine.set_lexicon(Arc::new(Lexicon::with_languages(words.iter().map(|&(word, weight)| (word, weight, FIRST_LANGUAGE)))));
        rig
    }

    #[test]
    fn a_word_finished_after_backspaces_is_corrected_whole() {
        let mut rig = listed_rig(&[("recevoir", 130.0), ("voir", 160.0), ("soir", 150.0)]);
        type_word(&mut rig, "recevior");
        rig.engine.autocorrect = false;
        rig.tap_at(rig.space());
        rig.engine.autocorrect = true;
        for _ in 0..4 {
            rig.tap("⌫");
        }
        type_word(&mut rig, "oit");
        rig.tap_at(rig.space());
        assert_eq!(rig.text, "recevoir ");
        rig.engine.confirm_pending();
        assert_eq!(rig.engine.memory.familiarity("oit"), 0.0);
        assert_eq!(rig.engine.memory.familiarity("recevior"), 0.0);
        assert!(rig.engine.memory.familiarity("recevoir") > 0.0);
    }

    #[test]
    fn letters_typed_inside_a_word_are_no_word() {
        let mut rig = listed_rig(&[("soir", 150.0)]);
        rig.send(Event::Shown { field: rig.engine.field, before: "bon".to_owned(), after: "r".to_owned(), start: 3, end: 3 });
        type_word(&mut rig, "soi");
        assert_eq!(rig.engine.typing.as_ref().unwrap().offered, Vec::<String>::new());
        rig.tap_at(rig.space());
        rig.engine.confirm_pending();
        assert_eq!(rig.engine.before, "bonsoi ");
        assert_eq!(rig.engine.memory.familiarity("bonsoi"), 0.0);
    }

    #[test]
    fn what_is_glued_to_a_handle_a_path_or_a_number_stays() {
        for start in ["@", "synthe.se/", "#", "3"] {
            let mut rig = rig_with_text(start);
            type_word(&mut rig, "yhan");
            rig.tap_at(rig.space());
            assert!(rig.text.ends_with("yhan "), "{}", rig.text);
        }
    }

    #[test]
    fn the_end_of_a_listed_word_with_an_apostrophe_stays() {
        let mut rig = listed_rig(&[("aujourd'hui", 150.0), ("huit", 250.0)]);
        type_word(&mut rig, "hui");
        rig.tap_at(rig.space());
        assert_eq!(rig.text, "huit ");
        rig.text.clear();
        type_word(&mut rig, "aujourd'hui");
        rig.tap_at(rig.space());
        assert_eq!(rig.text, "aujourd'hui ");
    }

    #[test]
    fn a_letter_from_a_long_press_counts_where_it_was_pressed() {
        let mut rig = plain_rig();
        rig.tap("p");
        let (x, y) = rig.center("e");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Deadline { t: t + LONG_PRESS_MS });
        rig.send(Event::Up { pointer: 0, x, y, t: t + LONG_PRESS_MS + 50 });
        let typing = rig.engine.typing.as_ref().unwrap();
        assert_eq!((typing.text.as_str(), typing.taps.last()), ("pé", Some(&[x, y])));
    }

    #[test]
    fn a_capital_slid_from_shift_belongs_to_its_word() {
        let mut rig = plain_rig();
        let (from, to) = (rig.center("⇧"), rig.center("t"));
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x: from.0, y: from.1, t });
        rig.send(Event::Up { pointer: 0, x: to.0, y: to.1, t: t + 50 });
        type_word(&mut rig, "han");
        assert_eq!(rig.text, "Than");
        assert_eq!(rig.engine.typing.as_ref().unwrap().text, "Than");
        rig.tap_at(rig.space());
        assert_eq!(rig.text, "Than ");
    }

    #[test]
    fn a_stale_cursor_does_not_cut_the_word_being_typed() {
        for start in [0, 3] {
            let mut rig = rig_with_text("salut ");
            rig.send(Event::Shown { field: rig.engine.field, before: "salut ".to_owned(), after: String::new(), start, end: start });
            rig.tap("y");
            rig.send(Event::Selection { start: 7, end: 7 });
            type_word(&mut rig, "han");
            assert_eq!(rig.engine.typing.as_ref().unwrap().text, "yhan");
            assert_eq!(rig.engine.cursor, 10);
        }
    }

    #[test]
    fn a_field_that_opens_with_a_selection_deletes_it() {
        let mut rig = plain_rig();
        rig.send(Event::Shown { field: rig.engine.field, before: String::new(), after: String::new(), start: 0, end: 9 });
        let step = rig.tap_step("⌫");
        assert!(step.commands.contains(&Command::DeleteSelection), "{:?}", step.commands);
    }

    #[test]
    fn only_accents_come_back_to_a_rarely_listed_word() {
        let mut rig = plain_rig();
        let words = [("deja", 48.0, 0), ("déjà", 152.0, FIRST_LANGUAGE), ("cote", 110.0, FIRST_LANGUAGE), ("côté", 180.0, FIRST_LANGUAGE), ("moniste", 46.0, 0), ("moniste's", 40.0, 0), ("modiste", 190.0, FIRST_LANGUAGE)];
        rig.engine.set_lexicon(Arc::new(Lexicon::with_languages(words)));
        for word in ["deja", "cote", "moniste"] {
            type_word(&mut rig, word);
            rig.tap_at(rig.space());
        }
        assert_eq!(rig.text, "déjà cote moniste ");
    }

    #[test]
    fn the_bar_always_shows_what_ending_the_word_writes() {
        let mut rig = listed_rig(&[("abandon", 220.0), ("abadonner", 130.0), ("abadonnes", 130.0), ("abadonnez", 130.0), ("abadonnent", 130.0)]);
        type_word(&mut rig, "abadon");
        let typing = rig.engine.typing.clone().unwrap();
        assert_eq!(rig.engine.replacement(&typing).as_deref(), Some("abandon"));
        assert!(typing.offered.contains(&"abandon".to_owned()) && typing.offered.contains(&"abadon".to_owned()), "{:?}", typing.offered);
        rig.tap_at(rig.space());
        assert_eq!(rig.text, "abandon ");
    }

    #[test]
    fn the_typed_letters_stay_in_the_bar_unless_they_are_a_word_that_stays() {
        let offered = |words: &[(&str, f32, u8)], typed: &str| {
            let mut rig = plain_rig();
            rig.engine.set_lexicon(Arc::new(Lexicon::with_languages(words.iter().copied())));
            type_word(&mut rig, typed);
            rig.engine.typing.as_ref().map_or_default(|typing| typing.offered.clone())
        };
        let accents = [("deja", 48.0, 0), ("déjà", 152.0, FIRST_LANGUAGE)];
        assert!(offered(&accents, "deja").contains(&"deja".to_owned()));
        assert_eq!(offered(&accents, "xw"), ["xw"]);
        let words = [("bon", 100.0, FIRST_LANGUAGE), ("bonjour", 150.0, FIRST_LANGUAGE)];
        assert_eq!(offered(&words, "bon").iter().filter(|word| *word == "bon").count(), 1);
    }

    #[test]
    fn a_field_that_takes_no_suggestion_keeps_what_was_typed() {
        for input_type in [android::CLASS_TEXT | android::NO_SUGGESTIONS, android::CLASS_TEXT | android::URI, android::CLASS_TEXT | android::EMAIL] {
            let mut rig = Rig::new(Field { input_type, ime_options: 0 });
            type_word(&mut rig, "yhan");
            let typing = rig.engine.typing.clone().unwrap_or_default();
            assert_eq!(rig.engine.replacement(&typing), None);
        }
    }

    #[test]
    fn a_single_letter_is_never_replaced() {
        let mut rig = listed_rig(&[("a", 250.0), ("bonjour", 100.0)]);
        rig.tap("z");
        rig.tap_at(rig.space());
        assert_eq!(rig.text, "z ");
    }

    #[test]
    fn a_word_continued_after_its_space_is_not_learned_by_halves() {
        let mut rig = listed_rig(&[("bonjour", 100.0)]);
        rig.engine.autocorrect = false;
        type_word(&mut rig, "daro");
        rig.tap_at(rig.space());
        rig.tap("⌫");
        type_word(&mut rig, "nne");
        rig.tap_at(rig.space());
        rig.engine.confirm_pending();
        assert_eq!(rig.text, "daronne ");
        assert_eq!(rig.engine.memory.familiarity("daro"), 0.0);
        assert!(rig.engine.memory.familiarity("daronne") > 0.0);
    }

    #[test]
    fn a_blocked_word_costs_no_place_in_the_bar() {
        let mut rig = listed_rig(&[("bon", 150.0), ("bonne", 140.0), ("bonjour", 130.0), ("bonsoir", 120.0), ("bonus", 110.0)]);
        rig.engine.forget("bon");
        type_word(&mut rig, "bon");
        let typing = rig.engine.typing.clone().unwrap();
        assert_eq!(rig.engine.corrections(&typing), ["bonne", "bonus", "bonjour", "bonsoir"]);
    }

    #[test]
    fn a_panic_keeps_the_recent_emoji() {
        let mut rig = plain_rig();
        rig.send(Event::Recents { items: vec!["🍕".to_owned()] });
        assert_eq!(rig.engine.recovered().recents, ["🍕"]);
    }

    fn refuse_once(rig: &mut Rig) {
        type_word(rig, "yhan");
        rig.tap_at(rig.space());
        assert!(rig.text.contains("than"), "{}", rig.text);
        rig.tap("⌫");
        assert!(rig.text.contains("yhan"), "{}", rig.text);
    }

    fn reopen(rig: &mut Rig) {
        let saved = rig.engine.memory.to_text();
        rig.send(Event::Hidden);
        rig.text.clear();
        rig.send(Event::Shown { field: rig.engine.field, before: String::new(), after: String::new(), start: 0, end: 0 });
        rig.engine.load_memory(&saved);
    }

    #[test]
    fn a_word_refused_twice_stays_for_good() {
        let mut rig = plain_rig();
        refuse_once(&mut rig);
        reopen(&mut rig);
        refuse_once(&mut rig);
        reopen(&mut rig);
        type_word(&mut rig, "yhan");
        rig.tap_at(rig.space());
        assert!(rig.text.contains("yhan"), "{}", rig.text);
    }

    #[test]
    fn a_field_that_forbids_learning_keeps_a_refusal_only_for_the_session() {
        let field = Field { input_type: android::CLASS_TEXT, ime_options: android::NO_PERSONALIZED_LEARNING };
        let mut rig = Rig::new(field);
        type_word(&mut rig, "yhan");
        rig.tap_at(rig.space());
        rig.tap("⌫");
        assert_eq!(rig.engine.memory.familiarity("yhan"), 0.0);
    }

    #[test]
    fn one_backspace_restores_the_typed_word_and_it_stays_protected() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        type_word(&mut rig, "yhan");
        rig.tap_at(rig.space());
        rig.tap("⌫");
        assert_eq!(rig.text, "yhan ");
        type_word(&mut rig, "yhan");
        rig.tap_at(rig.space());
        assert_eq!(rig.text, "yhan yhan ");
    }

    #[test]
    fn a_valid_word_is_never_corrected() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        type_word(&mut rig, "merge");
        rig.tap_at(rig.space());
        assert_eq!(rig.text, "merge ");
    }

    #[test]
    fn a_tap_on_the_bar_replaces_the_typed_word() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        type_word(&mut rig, "yha");
        rig.tap_at((540.0, 10.0));
        assert_eq!(rig.text, "than");
    }

    #[test]
    fn a_held_suggestion_can_be_forgotten() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.engine.set_language(
            Arc::new(Affinities::default()),
            Arc::new(Grammar::default()),
            Arc::new(NextWords::parse("<s>\tje the\n")),
        );
        rig.engine.clear_suggestions();
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x: 540.0, y: 10.0, t });
        let step = rig.send(Event::Deadline { t: t + LONG_PRESS_MS });
        assert!(step.commands.iter().any(|c| matches!(c, Command::ForgetBubble { word, .. } if word == "je")));
        rig.send(Event::Up { pointer: 0, x: 540.0, y: 10.0, t: t + LONG_PRESS_MS + 50 });
        assert_eq!(rig.engine.predictions, ["the"]);
        assert_eq!(rig.text, "");
    }

    #[test]
    fn dragging_away_keeps_the_suggestion() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.engine.set_language(Arc::new(Affinities::default()), Arc::new(Grammar::default()), Arc::new(NextWords::parse("<s>\tje\n")));
        rig.engine.clear_suggestions();
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x: 540.0, y: 10.0, t });
        rig.send(Event::Deadline { t: t + LONG_PRESS_MS });
        rig.send(Event::Up { pointer: 0, x: 540.0, y: 500.0, t: t + LONG_PRESS_MS + 50 });
        assert_eq!(rig.engine.predictions, ["je"]);
    }

    #[test]
    fn a_held_delete_takes_two_letters_then_whole_words() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.send(Event::Text { text: "une deux trois".to_owned() });
        let (x, y) = rig.center("⌫");
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Deadline { t: t + DELETE_DELAY_MS });
        assert_eq!(rig.text, "une deux troi");
        rig.send(Event::Deadline { t: t + DELETE_DELAY_MS + 50 });
        assert_eq!(rig.text, "une deux tro");
        rig.send(Event::Deadline { t: t + DELETE_DELAY_MS + 100 });
        assert_eq!(rig.text, "une deux ");
        rig.send(Event::Deadline { t: t + DELETE_DELAY_MS + 220 });
        assert_eq!(rig.text, "une ");
    }

    #[test]
    fn repeated_phrasing_is_predicted() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        rig.swipe("été");
        rig.tap_at(rig.space());
        assert_eq!(rig.engine.memory.next_after("bonjour"), ["bonsoir"]);
        rig.send(Event::Hidden);
        let step = rig.engine.step(Event::Hidden);
        assert!(step.commands.iter().all(|c| !matches!(c, Command::SaveMemory)));
    }

    #[test]
    fn a_word_deleted_at_once_is_not_learned() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.swipe("bonjour");
        rig.tap("⌫");
        rig.swipe("bonsoir");
        rig.swipe("été");
        assert_eq!(rig.engine.memory.next_after("<s>"), ["bonsoir"]);
    }

    #[test]
    fn a_no_learning_field_learns_nothing() {
        let flags = android::CLASS_TEXT;
        let mut rig = Rig::new(Field { input_type: flags, ime_options: android::NO_PERSONALIZED_LEARNING });
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        rig.send(Event::Hidden);
        assert_eq!(rig.engine.memory.to_text(), "");
    }

    #[test]
    fn a_word_typed_twice_is_learned_and_not_corrected() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        type_word(&mut rig, "zxcv");
        rig.tap_at(rig.space());
        type_word(&mut rig, "zxcv");
        rig.tap_at(rig.space());
        rig.swipe("ou");
        assert!(rig.engine.is_valid_word("zxcv"));
    }

    #[test]
    fn a_password_field_is_never_corrected() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT | android::PASSWORD, ime_options: 0 });
        type_word(&mut rig, "yhan");
        rig.tap_at(rig.space());
        assert_eq!(rig.text, "yhan ");
    }

    #[test]
    fn a_password_field_does_not_remember_emoji() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT | android::PASSWORD, ime_options: 0 });
        rig.send(Event::Text { text: "🍕".to_owned() });
        assert_eq!(rig.engine.recents, [] as [std::string::String; 0]);
    }

    #[test]
    fn sentence_rules_skip_abbreviations() {
        let grammar = Grammar::parse(RULES);
        let opens = |text: &str| opens_sentence(text, false, Some(&grammar));
        assert!(opens(""));
        assert!(opens("Fin. "));
        assert!(opens("Ligne\n"));
        assert!(!opens("Bonjour M. "));
        assert!(!opens("le 3. "));
        assert!(!opens("mot "));
        assert!(opens_sentence("Bonjour M. ", false, None));
        assert!(opens_sentence("Fin.", true, Some(&grammar)));
        assert!(!opens_sentence("Fin.", false, Some(&grammar)));
    }

    #[test]
    fn delete_removes_a_whole_emoji() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.send(Event::Text { text: "👍🏽".to_owned() });
        assert_eq!(rig.engine.recents, ["👍🏽"]);
        let (x, y) = rig.center("⌫");
        let t = rig.t + 700;
        let before = rig.engine.before.clone();
        rig.send(Event::Down { pointer: 0, x, y, t });
        let step = rig.send(Event::Up { pointer: 0, x, y, t: t + 30 });
        assert_eq!(before, "👍🏽");
        assert!(step.commands.contains(&Command::DeleteBefore { units: 4 }));
        assert_eq!(rig.engine.before, "");
    }

    #[test]
    fn a_wiped_word_keeps_nothing() {
        let mut entry = Learned {
            previous: "avant".to_owned(),
            history: vec!["avant".to_owned()],
            earlier_form: Some("Mot".to_owned()),
            taught: vec![vec![[1.0, 2.0]]],
            ..learned("mot")
        };
        entry.wipe();
        assert_eq!((entry.previous.as_str(), entry.word.as_str()), ("", ""));
        assert_eq!(entry.history, Vec::<String>::new());
        assert_eq!(entry.earlier_form, None);
        assert_eq!(entry.taught, [[[0.0; 2]]]);
    }

    #[test]
    fn forgetting_a_word_leaves_the_others_whole() {
        let mut rig = plain_rig();
        let (gone, kept) = (vec![[1.0, 1.0]], vec![[2.0, 2.0]]);
        rig.engine.fresh = vec![("mot".to_owned(), gone), ("autre".to_owned(), kept.clone())];
        rig.engine.learned = vec![learned("mot"), Learned { taught: vec![kept.clone()], ..learned("autre") }];
        rig.engine.forget("Mot");
        assert_eq!(rig.engine.fresh, [("autre".to_owned(), kept.clone())]);
        assert_eq!(rig.engine.learned.len(), 1);
        assert_eq!(rig.engine.learned[0].word, "autre");
        assert_eq!(rig.engine.learned[0].taught, [kept]);
    }

    #[test]
    fn a_word_never_blocked_is_not_blocked_by_taking_it_back() {
        let mut rig = plain_rig();
        rig.engine.remember("voir".to_owned(), Vec::new(), "zxcv");
        rig.engine.confirm_pending();
        let erased = rig.engine.learned.split_off(0);
        rig.engine.take_back(erased);
        assert!(!rig.engine.memory.is_blocked("zxcv"));
    }

    #[test]
    fn a_pick_from_the_bar_can_be_taken_back_with_its_word() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        rig.tap_at((540.0, 10.0));
        rig.engine.confirm_pending();
        assert_eq!(rig.engine.learned.last().map(|learned| learned.taught.len()), Some(1));
    }

    #[test]
    fn a_tap_or_a_field_that_forbids_learning_teaches_no_gesture() {
        let tap = [Sample { x: 0.0, y: 0.0, t_ms: 0 }];
        let stroke = [Sample { x: 0.0, y: 0.0, t_ms: 0 }, Sample { x: 90.0, y: 0.0, t_ms: 10 }];
        let mut rig = plain_rig();
        assert_eq!(rig.engine.teach("mot", &tap), None);
        assert!(rig.engine.teach("mot", &stroke).is_some());
        let mut private = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: android::NO_PERSONALIZED_LEARNING });
        assert_eq!(private.engine.teach("mot", &stroke), None);
    }

    #[test]
    fn taking_a_trace_back_keeps_other_words_and_other_shapes() {
        let mut rig = plain_rig();
        let (first, second) = (vec![[1.0, 1.0]], vec![[2.0, 2.0]]);
        let word = |word: &str, shape: &Vec<[f32; 2]>| (word.to_owned(), shape.clone());
        rig.engine.fresh = vec![word("mot", &first), word("mot", &second), word("autre", &first)];
        rig.engine.take_back_traces("mot", [first.as_slice()]);
        assert_eq!(rig.engine.fresh, [word("mot", &second), word("autre", &first)]);
    }

    #[test]
    fn the_words_habit_and_familiarity_both_raise_it() {
        let mut rig = plain_rig();
        let memory = Arc::make_mut(&mut rig.engine.memory);
        memory.learn("voir", "bonjour", |_| true);
        memory.learn("autre", "bonjour", |_| true);
        let decoding = rig.engine.snapshot().unwrap();
        let score = |previous: &str| decoding.score(previous, &[], &[], "bonjour");
        let (familiarity, habit) = (FAMILIAR_WEIGHT * 3.0_f32.ln(), HABIT_WEIGHT * 2.0_f32.ln());
        assert!((score("voir") - familiarity - habit).abs() < 1e-5);
        assert!((score("rien") - familiarity).abs() < 1e-5);
    }

    #[test]
    fn one_loose_trace_takes_second_place_and_a_second_one_leads() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        let gesture = rig.engine.last_word.as_ref().unwrap().gesture.clone();
        let pitch = rig.engine.layout().unwrap().pitch();
        let loose: Vec<[f32; 2]> = signature(&gesture, pitch).iter().map(|&[x, y]| [x + 0.3, y]).collect();
        Arc::make_mut(&mut rig.engine.memory).add_trace("merge", loose.clone());
        let words = rig.engine.snapshot().unwrap().rank(&gesture);
        assert_eq!(words.iter().position(|word| word == "merge"), Some(1), "{words:?}");
        Arc::make_mut(&mut rig.engine.memory).add_trace("merge", loose);
        let words = rig.engine.snapshot().unwrap().rank(&gesture);
        assert_eq!(words.first().map(String::as_str), Some("merge"), "{words:?}");
    }

    #[test]
    fn a_gesture_keeps_one_word_more_than_the_bar_shows() {
        let mut rig = wide_rig(&[("ou", 180.0), ("où", 170.0), ("oi", 160.0), ("oy", 150.0), ("oui", 140.0), ("ouy", 130.0)]);
        rig.swipe("ou");
        let gesture = rig.engine.last_word.as_ref().unwrap().gesture.clone();
        assert_eq!(rig.engine.snapshot().unwrap().rank(&gesture).len(), BAR_SLOTS + 1);
    }

    #[test]
    fn the_last_word_of_a_long_text_is_read_from_its_tail() {
        let rig = plain_rig();
        assert_eq!(rig.engine.last_token(&"a".repeat(2 * CONTEXT_CHARS)).len(), CONTEXT_CHARS);
    }

    #[test]
    fn only_a_phantom_space_after_the_whole_mirror_is_owed() {
        let mut rig = rig_with_text("Fin.");
        assert!(!rig.engine.owes_space("Fin."));
        assert_eq!(rig.engine.previous_token(), "fin");
        rig.engine.spacing = Spacing::Phantom;
        assert!(rig.engine.owes_space("Fin."));
        assert!(!rig.engine.owes_space("Fi."));
        assert_eq!(rig.engine.previous_token(), SENTENCE_START);
    }

    #[test]
    fn the_token_before_a_word_is_the_one_ahead_of_it() {
        let rig = rig_with_text("je suis");
        assert_eq!(rig.engine.token_before("suis"), "je");
    }

    #[test]
    fn a_one_shot_capital_outlives_a_refresh() {
        let mut rig = rig_with_text("mot ");
        rig.engine.shift = Shift::OneShot;
        rig.engine.refresh_shift();
        assert_eq!(rig.engine.shift, Shift::OneShot);
    }

    #[test]
    fn a_shift_turned_off_stays_off_for_the_next_gesture() {
        let mut rig = Rig::new(TEXT_FIELD);
        rig.engine.shift = Shift::Off;
        assert_eq!(rig.engine.snapshot().unwrap().shift, Shift::Off);
    }

    #[test]
    fn context_moves_a_correction_by_its_weight_and_no_more() {
        let first_offered = |weight: f32| {
            let mut rig = plain_rig();
            rig.engine.set_lexicon(Arc::new(Lexicon::new([("ou", 200.0), ("où", weight)])));
            Arc::make_mut(&mut rig.engine.memory).learn("voir", "où", |_| true);
            type_word(&mut rig, "ou");
            let typing = rig.engine.typing.clone().unwrap();
            rig.engine.corrections(&typing).first().cloned().unwrap()
        };
        assert_eq!(first_offered(100.0), "ou");
        assert_eq!(first_offered(190.0), "où");
    }

    #[test]
    fn a_delete_drag_lifted_before_it_selected_deletes_nothing() {
        let mut rig = rig_with_text("une deux");
        let (x, y) = rig.center("⌫");
        let far = x - DELETE_SWIPE_DP * DENSITY - 1.0;
        let t = rig.t + 700;
        rig.send(Event::Down { pointer: 0, x, y, t });
        rig.send(Event::Move { pointer: 0, x: far, y, t: t + 10 });
        let step = rig.send(Event::Up { pointer: 0, x: far, y, t: t + 20 });
        assert!(!step.commands.contains(&Command::DeleteSelection), "{:?}", step.commands);
    }

    #[test]
    fn a_cursor_moved_away_settles_words_already_learned() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.swipe("bonsoir");
        rig.engine.confirm_pending();
        assert!(rig.engine.pending.is_none());
        rig.send(Event::Selection { start: 3, end: 3 });
        assert!(rig.engine.unsettled);
        rig.send(Event::Context { before: "bon".to_owned(), after: "jour bonsoir".to_owned() });
        assert_eq!(rig.engine.learned.len(), 0);
    }

    #[test]
    fn a_swipe_shows_its_alternatives_in_slot_order() {
        let mut rig = wide_rig(&[("ou", 180.0), ("où", 170.0), ("oi", 160.0), ("oy", 150.0)]);
        let step = rig.swipe_step("ou");
        let shown = rig.engine.last_word.as_ref().unwrap().alternatives.clone();
        let slot = |index: usize| shown.get(index).cloned().unwrap_or_default();
        let bar = Command::Suggestions { center: slot(CENTER_SLOT), left: slot(LEFT_SLOT), right: slot(RIGHT_SLOT) };
        assert_ne!(shown, Vec::<String>::new());
        assert!(step.commands.contains(&bar), "{:?}", step.commands);
    }

    #[test]
    fn a_tap_on_the_line_between_two_slots_goes_to_the_right_one() {
        let rig = plain_rig();
        let [left, center, right] = SLOT_CENTERS;
        assert_eq!(rig.engine.slot_at(rig.engine.width * (left + center) / 2.0), CENTER_SLOT);
        assert_eq!(rig.engine.slot_at(rig.engine.width * (center + right) / 2.0), RIGHT_SLOT);
    }

    const CENTER_OF_BAR: (f32, f32) = (540.0, 10.0);
    const NO_LEARNING: Field = Field { input_type: android::CLASS_TEXT, ime_options: android::NO_PERSONALIZED_LEARNING };

    fn the_alternatives(rig: &Rig) -> Vec<String> {
        rig.engine.last_word.as_ref().unwrap().alternatives.clone()
    }

    fn its_gesture(rig: &Rig) -> Vec<Sample> {
        rig.engine.last_word.as_ref().unwrap().gesture.clone()
    }

    fn opened_lines(step: &Step, secret: &[u8; 32]) -> Vec<String> {
        traces(step).iter().map(|record| opened(secret, record)).collect()
    }

    #[test]
    fn a_second_try_keeps_the_deleted_word_one_tap_away() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        rig.tap("⌫");
        rig.swipe("ou");
        assert_eq!(rig.text, "où");
        assert_eq!(the_alternatives(&rig).first().map(String::as_str), Some("ou"));
        rig.tap_at(CENTER_OF_BAR);
        assert_eq!(rig.text, "ou");
    }

    #[test]
    fn a_deleted_word_the_second_reading_lost_is_still_offered() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        let gesture = its_gesture(&rig);
        let shape = signature(&gesture, rig.engine.layout().unwrap().pitch());
        rig.engine.retry = Some(Retry { words: vec!["bonsoir".to_owned()], gesture: shape });
        let words = rig.engine.snapshot().unwrap().rank(&gesture);
        assert_eq!(words.get(1).map(String::as_str), Some("bonsoir"), "{words:?}");
        assert_eq!(words.first().map(String::as_str), Some("ou"));
    }

    #[test]
    fn a_deleted_word_since_forgotten_is_not_offered_again() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        let gesture = its_gesture(&rig);
        rig.tap("⌫");
        rig.engine.forget("ou");
        let words = rig.engine.snapshot().unwrap().rank(&gesture);
        assert!(!words.iter().any(|word| word == "ou"), "{words:?}");
    }

    #[test]
    fn two_deleted_tries_bring_the_first_reading_back_for_good() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        let gesture = its_gesture(&rig);
        let natural = rig.engine.snapshot().unwrap().rank(&gesture);
        clear_word(&mut rig);
        rig.swipe("ou");
        assert_eq!(rig.text, "où");
        clear_word(&mut rig);
        assert_eq!(rig.engine.snapshot().unwrap().rank(&gesture), natural);
        for _ in 0..3 {
            rig.swipe("ou");
            assert_eq!(rig.text, "ou");
            clear_word(&mut rig);
        }
        assert_eq!(rig.engine.retry.as_ref().map(|retry| retry.words.len()), Some(RETRY_TRIES));
    }

    #[test]
    fn a_third_candidate_is_not_reached_once_the_tries_run_out() {
        let mut rig = plain_rig();
        rig.engine.set_lexicon(Arc::new(Lexicon::new([("ou", 180.0), ("où", 170.0), ("oû", 160.0)])));
        rig.swipe("ou");
        let gesture = its_gesture(&rig);
        let natural = rig.engine.snapshot().unwrap().rank(&gesture);
        assert_eq!(natural.len(), 3);
        clear_word(&mut rig);
        rig.swipe("ou");
        clear_word(&mut rig);
        assert_eq!(rig.engine.snapshot().unwrap().rank(&gesture), natural);
    }

    #[test]
    fn a_gesture_with_one_candidate_comes_back_to_it() {
        let mut rig = plain_rig();
        rig.engine.set_lexicon(Arc::new(Lexicon::new([("bonjour", 150.0)])));
        rig.swipe("bonjour");
        clear_word(&mut rig);
        rig.swipe("bonjour");
        assert_eq!(rig.text, "bonjour");
    }

    #[test]
    fn a_second_try_changes_the_order_of_the_ranking_and_nothing_else() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        let gesture = its_gesture(&rig);
        let mut natural = rig.engine.snapshot().unwrap().rank(&gesture);
        clear_word(&mut rig);
        let mut retried = rig.engine.snapshot().unwrap().rank(&gesture);
        natural.sort();
        retried.sort();
        assert_eq!(natural, retried);
    }

    #[test]
    fn once_a_retry_ends_the_same_gesture_reads_the_same() {
        let mut rig = plain_rig();
        rig.swipe("ou");
        let gesture = its_gesture(&rig);
        let natural = rig.engine.snapshot().unwrap().rank(&gesture);
        clear_word(&mut rig);
        rig.send(Event::Selection { start: 9, end: 9 });
        assert_eq!(rig.engine.snapshot().unwrap().rank(&gesture), natural);
    }

    #[test]
    fn a_word_that_does_not_fit_the_deleted_gesture_says_the_user_changed_their_mind() {
        let (mut rig, secret) = traced_rig(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.swipe("bonjour");
        clear_word(&mut rig);
        rig.swipe("été");
        let lines = opened_lines(&rig.send(Event::Hidden), &secret);
        assert_eq!(lines, ["M"]);
    }

    #[test]
    fn a_word_that_fits_the_deleted_gesture_is_no_change_of_mind() {
        let (mut rig, secret) = traced_rig(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.swipe("bonjour");
        clear_word(&mut rig);
        type_word(&mut rig, "bonjour");
        rig.tap_at(rig.space());
        let lines = opened_lines(&rig.send(Event::Hidden), &secret);
        assert_eq!(lines, ["F\tbonjour"]);
    }

    #[test]
    fn a_change_of_mind_teaches_nothing() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        clear_word(&mut rig);
        rig.swipe("été");
        rig.engine.confirm_pending();
        assert_eq!(rig.engine.fresh.len(), 0);
        assert_eq!(rig.engine.learned.last().unwrap().taught.len(), 0);
    }

    #[test]
    fn a_word_written_after_a_change_of_mind_ends_the_retry_at_once() {
        for field in [TEXT_FIELD, NO_LEARNING] {
            let mut rig = Rig::new(field);
            rig.swipe("ou");
            clear_word(&mut rig);
            assert!(rig.engine.retry.is_some());
            rig.swipe("bonjour");
            assert!(rig.engine.retry.is_none());
            rig.tap_at(rig.space());
            rig.swipe("ou");
            assert!(rig.text.ends_with(" ou"), "{}", rig.text);
        }
    }

    #[test]
    fn a_tapped_word_ends_the_retry_even_where_nothing_is_kept() {
        let mut rig = Rig::new(NO_LEARNING);
        rig.swipe("ou");
        clear_word(&mut rig);
        type_word(&mut rig, "bonjour");
        rig.tap_at(rig.space());
        assert!(rig.engine.retry.is_none());
        rig.swipe("ou");
        assert_eq!(rig.text, "bonjour ou");
    }

    #[test]
    fn a_word_kept_where_nothing_is_kept_ends_the_retry() {
        let mut rig = Rig::new(NO_LEARNING);
        rig.swipe("ou");
        rig.tap("⌫");
        rig.swipe("ou");
        assert_eq!(rig.text, "où");
        assert!(rig.engine.retry.is_some(), "another try keeps it going");
        rig.swipe("ou");
        assert_eq!(rig.text, "où ou");
    }

    /// `peur` and `peut` read alike, and only the verb after them tells which.
    fn speak(rig: &mut Rig) {
        rig.engine.set_lexicon(Arc::new(Lexicon::new([("peur", 170.0), ("peut", 165.0), ("aller", 150.0), ("allé", 140.0), ("merde", 150.0)])));
        let mut pairs = Vec::new();
        Bigrams::parse("peur 1000\npeut 1000\naller 1000\nrien 100000\npeut aller 900\n").compile_into(1, 0.0, &mut pairs);
        rig.engine.set_language(
            Arc::new(Affinities::from_bytes(&Affinities::to_bytes(pairs))),
            Arc::new(Grammar::parse(&format!("{RULES}aller\t64\n"))),
            Arc::new(NextWords::default()),
        );
    }

    fn subject_rig(field: Field) -> Rig {
        let mut rig = Rig::new(field);
        speak(&mut rig);
        rig
    }

    fn plain_subject_rig() -> Rig {
        subject_rig(Field { input_type: android::CLASS_TEXT, ime_options: 0 })
    }

    fn echo_each_edit(rig: &mut Rig) {
        for position in rig.engine.expected_selections.clone() {
            rig.send(Event::Selection { start: position, end: position });
        }
    }

    #[test]
    fn an_edit_passing_through_the_start_of_the_field_is_not_a_sent_message() {
        let mut rig = plain_rig();
        rig.swipe("bonjour");
        rig.engine.expected_selections = vec![0, 7];
        rig.engine.leaning = 1.0;
        rig.send(Event::Selection { start: 0, end: 0 });
        assert!(rig.engine.pending.is_some());
        assert_eq!(rig.engine.leaning, 1.0);
        assert_eq!(rig.engine.expected_selections, [7]);
        rig.engine.expected_selections = vec![0];
        rig.send(Event::Selection { start: 0, end: 0 });
        assert!(rig.engine.pending.is_none(), "an edit that ends there empties the field");
    }

    #[test]
    fn a_word_after_it_revises_a_word_that_cannot_stand_before_it() {
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        assert_eq!(rig.text, "peur");
        assert_eq!(the_alternatives(&rig).first().map(String::as_str), Some("peut"));
        let step = rig.swipe_step("aller");
        assert_eq!(rig.text, "peut aller");
        let edits: Vec<&Command> = step.commands.iter().filter(|command| matches!(command, Command::Commit { .. } | Command::DeleteBefore { .. })).collect();
        assert_eq!(edits.first(), Some(&&Command::DeleteBefore { units: 4 }));
    }

    #[test]
    fn a_revised_word_keeps_the_capital_of_its_sentence() {
        let mut rig = subject_rig(TEXT_FIELD);
        rig.swipe("peur");
        rig.swipe("aller");
        assert_eq!(rig.text, "Peut aller");
        undo_revision(&mut rig);
        assert_eq!(rig.text, "Peur aller");
        rig.engine.confirm_pending();
        assert_eq!(rig.engine.memory.next_after("<s>"), ["peur"]);
    }

    #[test]
    fn a_word_that_fits_stays() {
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        rig.swipe("merde");
        assert_eq!(rig.text, "peur merde");
    }

    #[test]
    fn memory_learns_only_the_revised_word() {
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        rig.swipe("aller");
        rig.engine.confirm_pending();
        assert_eq!(rig.engine.memory.next_after("<s>"), ["peut"]);
        assert_eq!(rig.engine.memory.next_after("peut"), ["aller"]);
        assert_eq!(rig.engine.memory.next_after("peur"), Vec::<String>::new());
        assert_eq!(rig.engine.memory.familiarity("peur"), 0.0);
        let words: Vec<&str> = rig.engine.learned.iter().map(|learned| learned.word.as_str()).collect();
        assert_eq!(words, ["peut", "aller"]);
    }

    #[test]
    fn a_revised_word_can_be_taken_back_from_memory_by_erasing_it() {
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        rig.swipe("aller");
        rig.engine.confirm_pending();
        rig.engine.last_word = None;
        rig.engine.spacing = Spacing::None;
        clear_word(&mut rig);
        assert_eq!(rig.engine.memory.next_after("<s>"), Vec::<String>::new());
        assert!(rig.engine.learned.is_empty());
    }

    #[test]
    fn the_language_of_the_session_follows_the_revised_word() {
        let mut rig = plain_subject_rig();
        rig.engine.set_lexicon(Arc::new(Lexicon::with_languages([("peur", 170.0, 0), ("peut", 165.0, FIRST_LANGUAGE), ("aller", 150.0, 0)])));
        rig.swipe("peur");
        assert_eq!(rig.engine.leaning, LANGUAGE_START);
        rig.swipe("aller");
        assert_eq!(rig.text, "peut aller");
        assert_eq!(rig.engine.leaning, next_leaning(LANGUAGE_START, FIRST_LANGUAGE));
        undo_revision(&mut rig);
        assert_eq!(rig.engine.leaning, LANGUAGE_START);
        assert_eq!(rig.engine.pending.as_ref().unwrap().leaning_before, LANGUAGE_START);
    }

    #[test]
    fn the_trace_says_what_was_revised_before_the_word_that_revised_it() {
        let (mut rig, secret) = traced_rig(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        speak(&mut rig);
        rig.swipe("peur");
        let lines = opened_lines(&rig.swipe_step("aller"), &secret);
        assert_eq!(lines.first().map(String::as_str), Some("R\tpeur\tpeut"));
        let gesture = lines.get(1).unwrap();
        assert_eq!(gesture.split('\t').nth(4), Some("peut"), "the history holds the final word");
        let lines = opened_lines(&undo_revision(&mut rig), &secret);
        assert_eq!(lines, ["R\tpeut\tpeur"]);
        let lines = opened_lines(&rig.tap_step("⌫"), &secret);
        assert_eq!(lines, ["D"]);
    }

    fn undo_revision(rig: &mut Rig) -> Step {
        let [left, ..] = SLOT_CENTERS;
        rig.tap_at((left * rig.engine.width, 10.0))
    }

    #[test]
    fn backspace_only_ever_takes_a_letter_of_the_last_word() {
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        rig.swipe("aller");
        rig.tap("⌫");
        assert_eq!(rig.text, "peut alle");
        assert_eq!(rig.engine.memory.next_after("<s>"), ["peut"]);
    }

    #[test]
    fn the_bar_offers_the_word_a_revision_replaced() {
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        let step = rig.swipe_step("aller");
        assert!(step.commands.iter().any(|c| matches!(c, Command::Suggestions { left, .. } if left == "peur")));
    }

    #[test]
    fn a_panic_keeps_the_correction_setting() {
        let mut rig = plain_rig();
        rig.send(Event::AutoCorrect { on: false });
        assert!(!rig.engine.recovered().autocorrect);
    }

    #[test]
    fn a_long_press_on_the_bar_reaches_what_the_slot_shows() {
        let [left, center, _] = SLOT_CENTERS;
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        rig.swipe("aller");
        let width = rig.engine.width;
        assert_eq!(rig.engine.slot_word(left * width).as_deref(), Some("peur"));
        let shown = rig.engine.last_word.as_ref().and_then(|word| word.alternatives.first().cloned());
        assert_eq!(rig.engine.slot_word(center * width), shown);
        rig.engine.last_word = None;
        rig.engine.predictions = vec!["merci".to_owned()];
        assert_eq!(rig.engine.slot_word(center * width).as_deref(), Some("merci"));
        rig.engine.typing = Some(Typing { offered: vec!["bon".to_owned()], ..Typing::default() });
        assert_eq!(rig.engine.slot_word(center * width).as_deref(), Some("bon"));
    }

    #[test]
    fn typed_words_stay_as_they_are_with_the_correction_off() {
        let mut rig = Rig::new(Field { input_type: android::CLASS_TEXT, ime_options: 0 });
        rig.send(Event::AutoCorrect { on: false });
        type_word(&mut rig, "yhan");
        rig.tap_at(rig.space());
        assert_eq!(rig.text, "yhan ");
    }

    #[test]
    fn backspace_takes_the_revision_back_first() {
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        rig.swipe("aller");
        undo_revision(&mut rig);
        assert_eq!(rig.text, "peur aller");
        rig.engine.confirm_pending();
        assert_eq!(rig.engine.memory.next_after("<s>"), ["peur"]);
        assert_eq!(rig.engine.memory.next_after("peur"), ["aller"]);
        assert_eq!(rig.engine.memory.next_after("peut"), Vec::<String>::new());
    }

    #[test]
    fn a_second_backspace_deletes_as_usual() {
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        rig.swipe("aller");
        undo_revision(&mut rig);
        rig.tap("⌫");
        assert_eq!(rig.text, "peur alle");
    }

    #[test]
    fn a_word_taken_back_is_not_revised_again() {
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        rig.swipe("aller");
        undo_revision(&mut rig);
        assert!(!rig.engine.last_word.as_ref().unwrap().revisable);
    }

    #[test]
    fn a_revision_survives_the_echoes_of_its_edits() {
        for each_edit in [true, false] {
            let mut rig = plain_subject_rig();
            rig.swipe("peur");
            echo_each_edit(&mut rig);
            rig.swipe("aller");
            if each_edit {
                echo_each_edit(&mut rig);
            } else {
                // A batched edit reports only where the cursor ended.
                let end = rig.engine.cursor;
                rig.send(Event::Selection { start: end, end });
            }
            assert_eq!(rig.engine.expected_selections.len(), 0);
            assert!(rig.engine.last_word.is_some());
            undo_revision(&mut rig);
            assert_eq!(rig.text, "peur aller");
            assert_eq!(rig.engine.cursor, utf16_len("peur aller"));
            echo_each_edit(&mut rig);
            rig.tap("⌫");
            assert_eq!(rig.text, "peur alle");
        }
    }

    #[test]
    fn an_alternative_of_the_next_word_can_still_be_tapped() {
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        rig.swipe("aller");
        let offered = the_alternatives(&rig);
        let chosen = offered.first().unwrap().clone();
        rig.tap_at(CENTER_OF_BAR);
        assert_eq!(rig.text, format!("peut {chosen}"));
        rig.engine.confirm_pending();
        assert_eq!(rig.engine.memory.next_after("peut"), [chosen]);
    }

    #[test]
    fn taking_a_revision_back_keeps_an_alternative_tapped_after_it() {
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        rig.swipe("aller");
        let chosen = the_alternatives(&rig).first().unwrap().clone();
        rig.tap_at(CENTER_OF_BAR);
        undo_revision(&mut rig);
        assert_eq!(rig.text, format!("peur {chosen}"));
    }

    #[test]
    fn a_word_after_a_revision_cannot_revise_the_word_that_justified_it() {
        let write = |keeps_revision: bool| {
            let mut rig = plain_subject_rig();
            rig.swipe("peur");
            rig.swipe("aller");
            let last = rig.engine.last_word.as_mut().unwrap();
            last.alternatives = vec!["peut".to_owned()];
            if !keeps_revision {
                last.revision = None;
            }
            rig.swipe("aller");
            rig.text
        };
        assert_eq!(write(true), "peut aller aller");
        assert_eq!(write(false), "peut peut aller", "the same word without a revision behind it");
    }

    #[test]
    fn the_same_two_gestures_always_give_the_same_two_words() {
        let write = || {
            let mut rig = plain_subject_rig();
            rig.swipe("peur");
            rig.swipe("aller");
            rig.text
        };
        assert_eq!(write(), write());
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        rig.swipe("aller");
        rig.tap_at(rig.space());
        rig.send(Event::Text { text: ". ".to_owned() });
        rig.swipe("peur");
        rig.swipe("aller");
        assert!(rig.text.ends_with(". peut aller"), "{}", rig.text);
    }

    #[test]
    fn nothing_is_revised_where_nothing_may_be_learned() {
        let mut rig = subject_rig(NO_LEARNING);
        rig.swipe("peur");
        rig.swipe("aller");
        assert_eq!(rig.text, "peur aller");
        let mut rig = subject_rig(Field { input_type: android::CLASS_TEXT | android::NO_SUGGESTIONS, ime_options: 0 });
        rig.swipe("peur");
        rig.swipe("aller");
        assert_eq!(rig.text, "peur aller");
    }

    #[test]
    fn nothing_is_revised_across_a_sentence_or_a_comma_or_a_space() {
        for mark in [".", ","] {
            let mut rig = plain_subject_rig();
            rig.swipe("peur");
            rig.tap(mark);
            rig.swipe("aller");
            assert_eq!(rig.text, format!("peur{mark} aller"));
        }
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        rig.tap_at(rig.space());
        rig.swipe("aller");
        assert_eq!(rig.text, "peur aller");
    }

    #[test]
    fn nothing_is_revised_after_the_cursor_moved() {
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        rig.send(Event::Selection { start: 2, end: 2 });
        rig.send(Event::Selection { start: 4, end: 4 });
        rig.swipe("aller");
        assert_eq!(rig.text, "peur aller");
    }

    #[test]
    fn a_word_the_user_chose_is_not_revised() {
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        rig.tap_at(CENTER_OF_BAR);
        rig.tap_at(CENTER_OF_BAR);
        assert_eq!(rig.text, "peur");
        rig.swipe("aller");
        assert_eq!(rig.text, "peur aller");
    }

    #[test]
    fn a_word_written_after_a_deletion_is_not_revised() {
        let mut rig = plain_subject_rig();
        rig.swipe("peut");
        assert_eq!(rig.text, "peut");
        rig.tap("⌫");
        rig.swipe("peut");
        assert_eq!(rig.text, "peur");
        assert_eq!(the_alternatives(&rig).first().map(String::as_str), Some("peut"));
        rig.swipe("aller");
        assert_eq!(rig.text, "peur aller");
    }

    #[test]
    fn a_tapped_word_is_not_revised() {
        let mut rig = plain_subject_rig();
        type_word(&mut rig, "peur");
        rig.swipe("aller");
        assert_eq!(rig.text, "peur aller");
    }

    #[test]
    fn a_word_memory_no_longer_holds_is_not_revised() {
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        let t = lower_gesture(&mut rig, "aller");
        rig.engine.wipe_learned();
        let (x, y) = rig.center("r");
        rig.send(Event::Up { pointer: 0, x, y, t });
        assert_eq!(rig.text, "peur aller");
    }

    #[test]
    fn a_revision_is_wiped_with_the_rest_when_the_keyboard_hides() {
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        rig.swipe("aller");
        assert!(rig.engine.last_word.as_ref().unwrap().revision.is_some());
        rig.send(Event::Hidden);
        assert!(rig.engine.last_word.is_none());
    }

    #[test]
    fn a_backspace_after_more_text_leaves_the_revision() {
        let mut rig = plain_subject_rig();
        rig.swipe("peur");
        rig.swipe("aller");
        rig.tap(",");
        rig.tap("⌫");
        assert_eq!(rig.text, "peut aller");
    }

    fn sentence(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    fn subject_decoding(rig: &Rig, history: &[&str]) -> Decoding {
        Decoding { history: sentence(history), ..rig.engine.snapshot().unwrap() }
    }

    #[test]
    fn the_gain_is_the_fit_of_the_alternative_above_the_fit_of_the_word() {
        let rig = plain_subject_rig();
        let decoding = subject_decoding(&rig, &["peur"]);
        let alternatives = sentence(&["merde", "peut"]);
        let (index, gain) = decoding.next_word_gain("peur", &alternatives, "aller").unwrap();
        assert_eq!(index, 1);
        let table = rig.engine.affinities.as_ref().unwrap().score("peut", "aller");
        assert!(table > 0.0);
        let expected = rig.engine.params.context_weight * (GRAMMAR_WEIGHT + table);
        assert!((gain - expected).abs() < 1e-5, "{gain} {expected}");
    }

    #[test]
    fn the_first_of_equal_alternatives_wins() {
        let rig = plain_subject_rig();
        let decoding = subject_decoding(&rig, &["peur"]);
        let alternatives = sentence(&["merde", "bon"]);
        assert_eq!(decoding.next_word_gain("peur", &alternatives, "aller").map(|found| found.0), Some(0));
    }

    #[test]
    fn a_sentence_that_does_not_end_on_the_word_has_no_gain() {
        let rig = plain_subject_rig();
        let alternatives = sentence(&["peut"]);
        assert!(subject_decoding(&rig, &[]).next_word_gain("peur", &alternatives, "aller").is_none());
        assert!(subject_decoding(&rig, &["autre"]).next_word_gain("peur", &alternatives, "aller").is_none());
    }

    #[test]
    fn a_word_or_an_alternative_that_joins_the_next_word_has_no_gain() {
        let rig = plain_subject_rig();
        let decoding = subject_decoding(&rig, &["l'"]);
        assert!(decoding.next_word_gain("l'", &sentence(&["peut"]), "aller").is_none());
        let decoding = subject_decoding(&rig, &["peur"]);
        assert!(decoding.next_word_gain("peur", &sentence(&["n'"]), "aller").is_none());
        assert_eq!(decoding.next_word_gain("peur", &sentence(&["n'", "peut"]), "aller").map(|found| found.0), Some(1));
        assert!(decoding.next_word_gain("👍", &sentence(&["peut"]), "aller").is_none());
    }

    #[test]
    fn a_gain_equal_to_the_margin_revises_nothing() {
        let mut rig = plain_subject_rig();
        rig.engine.set_language(Arc::new(Affinities::default()), Arc::clone(rig.engine.grammar.as_ref().unwrap()), Arc::new(NextWords::default()));
        rig.engine.params.context_weight = NEXT_WORD_MARGIN / GRAMMAR_WEIGHT;
        let (_, gain) = subject_decoding(&rig, &["peur"]).next_word_gain("peur", &sentence(&["peut"]), "aller").unwrap();
        assert_eq!(gain, NEXT_WORD_MARGIN);
        rig.swipe("peur");
        rig.swipe("aller");
        assert_eq!(rig.text, "peur aller");
    }

    #[test]
    fn only_a_gain_past_the_margin_revises() {
        let rig = plain_subject_rig();
        let (_, gain) = subject_decoding(&rig, &["peur"]).next_word_gain("peur", &sentence(&["peut"]), "aller").unwrap();
        assert!(gain > NEXT_WORD_MARGIN);
        let mut rig = plain_subject_rig();
        rig.engine.params.context_weight *= 0.95 * NEXT_WORD_MARGIN / gain;
        rig.swipe("peur");
        rig.swipe("aller");
        assert_eq!(rig.text, "peur aller");
    }

    const PLAIN_FIELD: Field = Field { input_type: android::CLASS_TEXT, ime_options: 0 };

    fn remote_rig(field: Field) -> Rig {
        let mut rig = Rig::new(field);
        rig.send(Event::Remote { on: true });
        rig
    }

    /// The label under the ring, or the slot it is on.
    fn ring(rig: &Rig) -> String {
        match rig.engine.focus {
            Some(Focus::Key(key)) => rig.engine.key(key).map(|key| if key.action == Action::Space { "space".to_owned() } else { key.label.clone() }).unwrap(),
            Some(Focus::Slot(slot)) => format!("slot {slot}"),
            None => "nothing".to_owned(),
        }
    }

    fn arrows(rig: &mut Rig, arrows: &[Arrow]) -> Step {
        let mut last = Step::default();
        for arrow in arrows {
            last = rig.send(Event::ArrowKey { arrow: *arrow });
        }
        last
    }

    /// A short press of the centre key.
    fn press_ok(rig: &mut Rig) -> Step {
        rig.t += 700;
        let t = rig.t;
        rig.send(Event::CentreKey { down: true, t });
        rig.send(Event::CentreKey { down: false, t: t + 40 })
    }

    /// Holds the centre key past the long press, and lets go.
    fn hold_ok(rig: &mut Rig) -> Step {
        rig.t += 700;
        let t = rig.t;
        let step = rig.send(Event::CentreKey { down: true, t });
        let due = step.deadline.unwrap();
        rig.send(Event::Deadline { t: due });
        rig.send(Event::CentreKey { down: false, t: due + 50 })
    }

    fn with_predictions(rig: &mut Rig, table: &str) {
        rig.engine.set_language(Arc::new(Affinities::default()), Arc::new(Grammar::default()), Arc::new(NextWords::parse(table)));
        rig.send(Event::LanguageReady);
    }

    #[test]
    fn a_remote_gets_its_ring_in_the_middle_when_the_keyboard_opens() {
        let mut rig = Rig::new(PLAIN_FIELD);
        let step = rig.send(Event::Remote { on: true });
        assert_eq!(ring(&rig), "g");
        let key = i32::try_from(rig.engine.board.as_ref().unwrap().keys.iter().position(|key| key.label == "g").unwrap()).unwrap();
        assert!(step.commands.contains(&Command::Focus { key, slot: -1 }));
        arrows(&mut rig, &[Arrow::Left, Arrow::Up]);
        assert_eq!(ring(&rig), "r");
        let shown = rig.send(Event::Shown { field: PLAIN_FIELD, before: String::new(), after: String::new(), start: 0, end: 0 });
        assert_eq!(ring(&rig), "g", "a new field starts in the middle again");
        assert!(shown.commands.contains(&Command::Focus { key, slot: -1 }));
    }

    #[test]
    fn fingers_never_get_a_ring() {
        let mut rig = Rig::new(PLAIN_FIELD);
        let shown = rig.send(Event::Shown { field: PLAIN_FIELD, before: String::new(), after: String::new(), start: 0, end: 0 });
        assert!(!shown.commands.iter().any(|c| matches!(c, Command::Focus { .. })));
        for event in [Event::ArrowKey { arrow: Arrow::Left }, Event::CentreKey { down: true, t: 20_000 }, Event::CentreKey { down: false, t: 20_040 }, Event::BackKey] {
            let step = rig.send(event);
            assert_eq!(step, Step::default());
        }
        assert_eq!(rig.text, "");
    }

    #[test]
    fn the_centre_key_types_what_the_ring_is_on() {
        let mut rig = remote_rig(PLAIN_FIELD);
        press_ok(&mut rig);
        arrows(&mut rig, &[Arrow::Up, Arrow::Right]);
        press_ok(&mut rig);
        arrows(&mut rig, &[Arrow::Down, Arrow::Down, Arrow::Down]);
        assert_eq!(ring(&rig), "space");
        press_ok(&mut rig);
        assert_eq!(rig.text, "gy ");
    }

    #[test]
    fn up_and_down_come_back_to_the_column_the_user_chose() {
        let mut rig = remote_rig(PLAIN_FIELD);
        arrows(&mut rig, &[Arrow::Right, Arrow::Down, Arrow::Down]);
        assert_eq!(ring(&rig), "space");
        arrows(&mut rig, &[Arrow::Up, Arrow::Up]);
        assert_eq!(ring(&rig), "h");
    }

    #[test]
    fn the_ring_stops_at_the_bottom_and_under_an_empty_bar() {
        let mut rig = remote_rig(PLAIN_FIELD);
        let step = arrows(&mut rig, &[Arrow::Down; 6]);
        assert_eq!(ring(&rig), "space");
        assert!(!step.commands.iter().any(|c| matches!(c, Command::Focus { .. })), "a move that goes nowhere says nothing");
        arrows(&mut rig, &[Arrow::Up; 6]);
        assert_eq!(ring(&rig), "t", "an empty bar is not a place to go");
    }

    #[test]
    fn left_and_right_go_round_the_ends_of_a_row() {
        let mut rig = remote_rig(PLAIN_FIELD);
        arrows(&mut rig, &[Arrow::Left; 5]);
        assert_eq!(ring(&rig), "m");
        arrows(&mut rig, &[Arrow::Right]);
        assert_eq!(ring(&rig), "q");
        arrows(&mut rig, &[Arrow::Left, Arrow::Up]);
        assert_eq!(ring(&rig), "p", "the column is where the ring arrived");
    }

    #[test]
    fn a_held_centre_key_opens_the_accents_which_wait_for_the_arrows() {
        let mut rig = remote_rig(PLAIN_FIELD);
        arrows(&mut rig, &[Arrow::Up, Arrow::Left, Arrow::Left]);
        assert_eq!(ring(&rig), "e");
        let released = hold_ok(&mut rig);
        assert_eq!(rig.text, "", "letting go types nothing: a remote cannot slide to choose");
        assert_eq!(released.deadline, None);
        let step = arrows(&mut rig, &[Arrow::Right]);
        assert!(step.commands.iter().any(|c| matches!(c, Command::Popup { selected: 1, items, .. } if items[1] == "è")));
        arrows(&mut rig, &[Arrow::Up, Arrow::Down]);
        assert_eq!(ring(&rig), "e", "the ring waits under the popup");
        let chosen = press_ok(&mut rig);
        assert_eq!(rig.text, "è");
        assert!(chosen.commands.iter().any(|c| matches!(c, Command::Popup { items, .. } if items.is_empty())));
        press_ok(&mut rig);
        assert_eq!(rig.text, "èe");
    }

    #[test]
    fn the_arrows_go_round_the_ends_of_a_popup() {
        let mut rig = remote_rig(PLAIN_FIELD);
        arrows(&mut rig, &[Arrow::Up, Arrow::Left, Arrow::Left]);
        hold_ok(&mut rig);
        arrows(&mut rig, &[Arrow::Left]);
        press_ok(&mut rig);
        assert_eq!(rig.text, "3", "the last item of the top row's `e` is its digit");
        hold_ok(&mut rig);
        arrows(&mut rig, &[Arrow::Left, Arrow::Right]);
        press_ok(&mut rig);
        assert_eq!(rig.text, "3é");
        hold_ok(&mut rig);
        let step = arrows(&mut rig, &[Arrow::Up, Arrow::Down]);
        assert!(!step.commands.iter().any(|c| matches!(c, Command::Popup { .. })), "a popup has one row");
    }

    #[test]
    fn back_closes_a_popup_first_and_the_keyboard_next() {
        let mut rig = remote_rig(PLAIN_FIELD);
        arrows(&mut rig, &[Arrow::Up, Arrow::Left, Arrow::Left]);
        hold_ok(&mut rig);
        let closed = rig.send(Event::BackKey);
        assert!(closed.commands.iter().any(|c| matches!(c, Command::Popup { items, .. } if items.is_empty())));
        assert!(!closed.commands.contains(&Command::Close));
        assert_eq!(rig.text, "");
        arrows(&mut rig, &[Arrow::Right]);
        assert_eq!(ring(&rig), "r", "the arrows are the ring's again");
        assert!(rig.send(Event::BackKey).commands.contains(&Command::Close));
    }

    #[test]
    fn a_finger_closes_what_the_remote_left_open() {
        let mut rig = remote_rig(PLAIN_FIELD);
        arrows(&mut rig, &[Arrow::Up, Arrow::Left, Arrow::Left]);
        hold_ok(&mut rig);
        let (x, y) = rig.center("a");
        let t = rig.t + 700;
        let touched = rig.send(Event::Down { pointer: 0, x, y, t });
        assert!(touched.commands.iter().any(|c| matches!(c, Command::Popup { items, .. } if items.is_empty())));
        rig.send(Event::Up { pointer: 0, x, y, t: t + 40 });
        assert_eq!(rig.text, "a");
    }

    #[test]
    fn a_held_centre_key_on_delete_repeats_until_it_is_released() {
        let mut rig = remote_rig(PLAIN_FIELD);
        for _ in 0..3 {
            press_ok(&mut rig);
        }
        arrows(&mut rig, &[Arrow::Down, Arrow::Right, Arrow::Right, Arrow::Right, Arrow::Right, Arrow::Right]);
        assert_eq!(ring(&rig), "⌫");
        let t = rig.t + 700;
        rig.send(Event::CentreKey { down: true, t });
        let step = rig.send(Event::Deadline { t: t + DELETE_DELAY_MS });
        assert_eq!(rig.text, "gg");
        assert_eq!(step.deadline, Some(t + DELETE_DELAY_MS + DELETE_REPEAT_MS));
        let moved = arrows(&mut rig, &[Arrow::Left]);
        assert_eq!(ring(&rig), "⌫", "the ring stays under a held key");
        assert!(!moved.commands.iter().any(|c| matches!(c, Command::Focus { .. })));
        let step = rig.send(Event::CentreKey { down: false, t: t + 500 });
        assert_eq!(step.deadline, None);
        assert_eq!(rig.text, "gg");
    }

    #[test]
    fn the_bar_is_above_the_top_row_and_the_centre_key_takes_its_word() {
        let mut rig = remote_rig(TEXT_FIELD);
        with_predictions(&mut rig, "<s>\tje the\nje\tsuis\n");
        assert_eq!(rig.engine.predictions, ["Je", "The"]);
        let step = arrows(&mut rig, &[Arrow::Up, Arrow::Up]);
        assert_eq!(ring(&rig), "slot 1", "the word in the middle is the nearest");
        assert!(step.commands.contains(&Command::Focus { key: -1, slot: 1 }));
        arrows(&mut rig, &[Arrow::Left]);
        assert_eq!(ring(&rig), "slot 0");
        arrows(&mut rig, &[Arrow::Left, Arrow::Up]);
        assert_eq!(ring(&rig), "slot 1", "round the left end, past the empty right slot");
        arrows(&mut rig, &[Arrow::Right]);
        assert_eq!(ring(&rig), "slot 0", "and round the right end");
        arrows(&mut rig, &[Arrow::Right]);
        assert_eq!(ring(&rig), "slot 1");
        arrows(&mut rig, &[Arrow::Down]);
        assert_eq!(ring(&rig), "t", "the key under the slot");
        arrows(&mut rig, &[Arrow::Up]);
        press_ok(&mut rig);
        assert_eq!(rig.text, "Je");
        assert_eq!(rig.engine.predictions, ["suis"]);
        assert_eq!(ring(&rig), "slot 1", "the next word came under the ring");
        press_ok(&mut rig);
        assert_eq!(rig.text, "Je suis");
    }

    #[test]
    fn the_ring_leaves_a_slot_that_emptied_and_goes_down_to_the_column() {
        let mut rig = remote_rig(TEXT_FIELD);
        with_predictions(&mut rig, "<s>\tje the\n");
        arrows(&mut rig, &[Arrow::Up, Arrow::Up, Arrow::Left]);
        assert_eq!(ring(&rig), "slot 0");
        let step = press_ok(&mut rig);
        assert_eq!(rig.text, "The");
        assert_eq!(ring(&rig), "z", "nothing follows this word: back to the key under the slot");
        assert!(step.commands.iter().any(|c| matches!(c, Command::Focus { slot: -1, .. })));
    }

    #[test]
    fn a_held_centre_key_on_a_word_offers_to_forget_it_and_waits() {
        let mut rig = remote_rig(PLAIN_FIELD);
        with_predictions(&mut rig, "<s>\tje the\n");
        arrows(&mut rig, &[Arrow::Up, Arrow::Up]);
        rig.t += 700;
        let t = rig.t;
        rig.send(Event::CentreKey { down: true, t });
        let step = rig.send(Event::Deadline { t: t + LONG_PRESS_MS });
        assert!(step.commands.iter().any(|c| matches!(c, Command::ForgetBubble { word, .. } if word == "je")));
        rig.send(Event::CentreKey { down: false, t: t + LONG_PRESS_MS + 50 });
        assert_eq!(rig.engine.predictions, ["je", "the"], "letting go forgets nothing");
        let kept = rig.send(Event::BackKey);
        assert!(kept.commands.iter().any(|c| matches!(c, Command::Popup { items, .. } if items.is_empty())));
        assert_eq!(rig.engine.predictions, ["je", "the"]);
        hold_ok(&mut rig);
        press_ok(&mut rig);
        assert_eq!(rig.engine.predictions, ["the"]);
        assert_eq!(rig.text, "");
    }

    #[test]
    fn the_cursor_keys_step_over_whole_characters_and_repeat_while_held() {
        let mut rig = remote_rig(PLAIN_FIELD);
        rig.send(Event::Shown { field: PLAIN_FIELD, before: "né 👍🏽".to_owned(), after: "ab".to_owned(), start: 7, end: 7 });
        arrows(&mut rig, &[Arrow::Down, Arrow::Down, Arrow::Left]);
        assert_eq!(ring(&rig), "←");
        assert!(selects(&press_ok(&mut rig), 3, 3), "an emoji with its skin tone is one step");
        let t = rig.t + 700;
        rig.send(Event::CentreKey { down: true, t });
        assert!(selects(&rig.send(Event::Deadline { t: t + DELETE_DELAY_MS }), 3, 3), "a hold goes the way of its key");
        assert!(selects(&rig.send(Event::Deadline { t: t + DELETE_DELAY_MS + DELETE_REPEAT_MS }), 3, 3));
        rig.send(Event::CentreKey { down: false, t: t + 600 });
        rig.t = t + 600;
        arrows(&mut rig, &[Arrow::Right, Arrow::Right]);
        assert_eq!(ring(&rig), "→");
        let t = rig.t + 700;
        rig.send(Event::CentreKey { down: true, t });
        let first = rig.send(Event::Deadline { t: t + DELETE_DELAY_MS });
        assert!(selects(&first, 8, 8));
        assert_eq!(first.deadline, Some(t + DELETE_DELAY_MS + DELETE_REPEAT_MS));
        let again = rig.send(Event::Deadline { t: t + DELETE_DELAY_MS + DELETE_REPEAT_MS });
        assert!(selects(&again, 8, 8), "the field has not answered yet: the same place is asked for");
        let released = rig.send(Event::CentreKey { down: false, t: t + 600 });
        assert!(!released.commands.iter().any(|c| matches!(c, Command::Select { .. })), "a hold that repeated is no tap");
        assert_eq!(released.deadline, None);
    }

    #[test]
    fn the_ring_follows_its_place_to_another_page_of_keys() {
        let mut rig = remote_rig(PLAIN_FIELD);
        arrows(&mut rig, &[Arrow::Down, Arrow::Down, Arrow::Left, Arrow::Left, Arrow::Left]);
        assert_eq!(ring(&rig), "?123");
        let step = press_ok(&mut rig);
        assert_eq!(ring(&rig), crate::LETTERS_LABEL, "the key that leads back is where the one that led here was");
        assert!(step.commands.iter().any(|c| matches!(c, Command::Focus { .. })));
        arrows(&mut rig, &[Arrow::Up, Arrow::Up, Arrow::Up]);
        press_ok(&mut rig);
        assert_eq!(rig.text, "1");
    }

    #[test]
    fn a_password_is_typed_with_the_ring_like_anything_else() {
        let mut rig = remote_rig(Field { input_type: android::CLASS_TEXT | android::PASSWORD, ime_options: 0 });
        with_predictions(&mut rig, "<s>\tje the\n");
        press_ok(&mut rig);
        arrows(&mut rig, &[Arrow::Up, Arrow::Up]);
        assert_eq!(ring(&rig), "t", "a password field offers no word to go up to");
        press_ok(&mut rig);
        assert_eq!(rig.text, "gt");
    }

    #[test]
    fn a_crash_keeps_the_remote() {
        let rig = remote_rig(PLAIN_FIELD);
        let recovered = rig.engine.recovered();
        assert!(recovered.remote);
        assert!(recovered.board.as_ref().unwrap().keys.iter().any(|key| key.action == Action::Cursor { forward: true }));
    }
}
