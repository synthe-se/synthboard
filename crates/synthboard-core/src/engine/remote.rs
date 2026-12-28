//! A remote control in place of fingers. Its arrows move a ring over the keys and the bar, and its centre key
//! presses what the ring is on as a finger would at the middle of it: every rule of a tap, a hold or a repeat is
//! the finger's, read once. Only what a remote cannot do differs: it cannot slide while it holds, so a popup opened
//! by a hold stays open for the arrows until the centre key chooses or Back gives up.

use super::{Command, Engine, SLOT_CENTERS, Touch};
use crate::wire::Arrow;

/// The finger a remote's centre key stands for. Android numbers real fingers from 0.
const REMOTE_POINTER: i32 = -1;

/// What the ring is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Focus {
    Key(usize),
    /// A slot of the bar, counted from the left of the screen.
    Slot(usize),
}

impl Engine {
    pub(super) fn set_remote(&mut self, on: bool) {
        if self.remote != on {
            self.remote = on;
            self.layout_traced = false;
            self.focus = None;
            self.rebuild();
        }
    }

    /// Where a finger would press for the ring.
    fn focus_point(&self) -> Option<(f32, f32)> {
        match self.focus? {
            Focus::Key(index) => self.key(index).map(crate::board::Key::center),
            Focus::Slot(slot) => SLOT_CENTERS.get(slot).map(|center| (center * self.width, self.bar_height() / 2.0)),
        }
    }

    /// Puts the ring back on a key after the keys changed: the one nearest where it stood, or the middle one at first.
    pub(super) fn refocus(&mut self, stood: Option<(f32, f32)>) {
        if !self.remote {
            return;
        }
        if !matches!(self.focus, Some(Focus::Slot(_))) {
            let key = self.board.as_ref().and_then(|board| match stood {
                Some((x, y)) => board.key_at(x, y),
                None => board.middle_key(),
            });
            self.focus = key.map(Focus::Key);
            if stood.is_none() {
                self.column = self.focus_point().map_or(0.0, |point| point.0);
            }
        }
        self.send_focus();
    }

    /// Where the ring stands, for `refocus` once the keys are laid out again.
    pub(super) fn focused_key_point(&self) -> Option<(f32, f32)> {
        matches!(self.focus, Some(Focus::Key(_))).then(|| self.focus_point()).flatten()
    }

    fn send_focus(&mut self) {
        let index = |value: usize| i32::try_from(value).unwrap_or(-1);
        let (key, slot) = match self.focus {
            Some(Focus::Key(key)) => (index(key), -1),
            Some(Focus::Slot(slot)) => (-1, index(slot)),
            None => (-1, -1),
        };
        self.out.push(Command::Focus { key, slot });
    }

    /// Which slots of the bar hold something to press, from the left. A text that can be restored takes the whole
    /// bar: the middle stands for it.
    fn filled_slots(&self) -> [bool; SLOT_CENTERS.len()] {
        if self.undo.is_some() { [false, true, false] } else { self.bar_filled }
    }

    /// Reads what this step shows in the bar, and takes the ring off a slot that emptied.
    pub(super) fn settle_focus(&mut self) {
        for command in &self.out {
            if let Command::Suggestions { center, left, right } = command {
                self.bar_filled = [!left.is_empty(), !center.is_empty(), !right.is_empty()];
            }
        }
        if let Some(Focus::Slot(slot)) = self.focus
            && !self.filled_slots().get(slot).is_some_and(|filled| *filled)
        {
            self.focus_top_row();
        }
    }

    /// The key of the top row under the column the user chose.
    fn focus_top_row(&mut self) {
        let (column, top) = (self.column, self.bar_height());
        self.focus = self.board.as_ref().and_then(|board| board.key_at(column, top)).map(Focus::Key);
        self.send_focus();
    }

    /// The filled slot nearest a column, if the bar offers anything.
    fn slot_near(&self, column: f32) -> Option<usize> {
        let filled = self.filled_slots();
        let distance = |slot: &usize| SLOT_CENTERS.get(*slot).map_or(f32::MAX, |center| (center * self.width - column).abs());
        (0..SLOT_CENTERS.len())
            .filter(|slot| filled.get(*slot).is_some_and(|filled| *filled))
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
    }

    pub(super) fn arrow(&mut self, arrow: Arrow) {
        // While the centre key is held the ring stays under it, as a finger stays on its key.
        if !self.remote || self.pointer.is_some() {
            return;
        }
        if self.sticky {
            self.arrow_in_popup(arrow);
            return;
        }
        let sideways = matches!(arrow, Arrow::Left | Arrow::Right);
        let moved = match self.focus {
            Some(Focus::Key(from)) => {
                let to = self.board.as_ref().and_then(|board| board.toward(from, arrow, self.column));
                match (to, arrow) {
                    (Some(key), _) => Some(Focus::Key(key)),
                    // Above the top row is the bar, when it offers something.
                    (None, Arrow::Up) => self.slot_near(self.column).map(Focus::Slot),
                    (None, _) => None,
                }
            }
            Some(Focus::Slot(from)) => match arrow {
                Arrow::Left | Arrow::Right => {
                    let filled = self.filled_slots();
                    let is_filled = |slot: &usize| filled.get(*slot).is_some_and(|filled| *filled);
                    // Round the ends, as in a row of keys.
                    let mut others = (from.saturating_add(1)..filled.len()).chain(0..from);
                    if arrow == Arrow::Left { others.rev().find(is_filled) } else { others.find(is_filled) }.map(Focus::Slot)
                }
                Arrow::Down => {
                    self.focus_top_row();
                    None
                }
                Arrow::Up => None,
            },
            None => None,
        };
        if let Some(focus) = moved {
            self.focus = Some(focus);
            if sideways {
                self.column = self.focus_point().map_or(self.column, |point| point.0);
            }
            self.send_focus();
        }
    }

    /// Left and right choose in a popup that a hold opened, round its ends as in a row of keys. It has one row, so up
    /// and down do nothing.
    fn arrow_in_popup(&mut self, arrow: Arrow) {
        let item_width = super::POPUP_ITEM_DP * self.density;
        let Touch::Popup { items, selected, x, y, .. } = &mut self.touch else {
            return;
        };
        let last = items.len().saturating_sub(1);
        let now = selected.unwrap_or(0);
        let next = match arrow {
            Arrow::Left => now.checked_sub(1).unwrap_or(last),
            Arrow::Right if now < last => now.saturating_add(1),
            Arrow::Right => 0,
            Arrow::Up | Arrow::Down => now,
        };
        if *selected != Some(next) {
            *selected = Some(next);
            let command = Command::Popup { x: *x, y: *y, item_width, selected: i32::try_from(next).unwrap_or(-1), items: items.clone() };
            self.out.push(command);
        }
    }

    /// The centre key went down or came up.
    pub(super) fn ok(&mut self, down: bool, t: u64) {
        if !self.remote {
            return;
        }
        let Some((x, y)) = self.focus_point() else {
            return;
        };
        if down {
            if self.pointer.is_some() {
                return;
            }
            if self.sticky {
                // The press that chooses: it counts when it is released, as a finger's does.
                self.pointer = Some(REMOTE_POINTER);
            } else {
                self.down(REMOTE_POINTER, x, y, t);
            }
            return;
        }
        if self.pointer != Some(REMOTE_POINTER) {
            return;
        }
        if !self.sticky && matches!(self.touch, Touch::Popup { .. } | Touch::Forget { .. }) {
            // This hold opened it, and a remote cannot slide to choose: it stays for the arrows.
            self.sticky = true;
            self.pointer = None;
            self.deadline = None;
            self.press(-1);
            return;
        }
        self.sticky = false;
        self.lifted(x, y, t);
    }

    /// Back closes what is open over the keys, or else the keyboard.
    pub(super) fn back(&mut self) {
        if !self.remote {
            return;
        }
        if matches!(self.touch, Touch::Idle) {
            self.out.push(Command::Close);
            return;
        }
        if matches!(self.touch, Touch::Forget { .. }) {
            self.hide_popup();
        }
        self.cancel();
    }
}
