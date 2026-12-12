//! The mouse in a sheet's cursor list. Every list marks its rows as it is
//! drawn (`SheetBody::list_row` and `SheetBody::list_widget`), and this turns
//! the mouse into the messages the list's own keys send, so every list works
//! the same:
//!
//! - a click on a row moves the cursor there, one arrow key at a time;
//! - a second click on the same row soon after does what enter does on it,
//!   and in Install what space does: it selects the addon;
//! - the wheel moves the cursor as the arrow keys do
//!   (`sheet_cursor_messages_for_wheel`).
//!
//! A click on Install's search box puts the cursor back in the box. Where the
//! keys move nothing, such as while a value is typed, the mouse doesn't
//! either.

use super::sheet::SheetTarget;
use super::*;

impl App {
    /// What a left click at a cell of the window does in the open sheet.
    pub(super) fn sheet_click_messages(&self, column: u16, row: u16) -> Vec<AppMessage> {
        let Some(kind) = self.shell_ui.overlay.active else {
            return vec![];
        };
        let target = self.sheet_targets.borrow().at(kind, column, row);
        match target {
            None => {
                self.last_sheet_click.set(None);
                vec![]
            }
            Some(SheetTarget::SearchBox) => {
                self.last_sheet_click.set(None);
                self.search_box_click_messages()
            }
            Some(SheetTarget::Row(position)) => self.sheet_row_click_messages(kind, position, row),
        }
    }

    /// From the results, a click on the box goes back to it, as backspace
    /// does; anywhere else the box already has the cursor, or can't take it.
    fn search_box_click_messages(&self) -> Vec<AppMessage> {
        let back_to_box = self
            .search_messages_for_key(KeyEvent::from(KeyCode::Backspace))
            .is_some_and(|messages| messages.first() == Some(&AppMessage::SearchFocusBox));
        if back_to_box {
            vec![AppMessage::SearchFocusBox]
        } else {
            vec![]
        }
    }

    fn sheet_row_click_messages(
        &self,
        kind: OverlayKind,
        position: usize,
        row: u16,
    ) -> Vec<AppMessage> {
        // Where the arrow keys move nothing, such as while a value is typed,
        // neither click does anything: a second one would send enter.
        if self.sheet_list_still() {
            self.last_sheet_click.set(None);
            return vec![];
        }
        let now = Instant::now();
        // A second click soon after on the same screen row acts on the row
        // the first one moved the cursor to. The list may have scrolled to
        // keep that row in sight, so another row can be under the pointer
        // now: what counts is the row that was clicked.
        let again =
            self.last_sheet_click
                .get()
                .is_some_and(|(at, last_kind, last_position, last_row)| {
                    last_kind == kind
                        && last_row == row
                        && now.saturating_duration_since(at) <= DOUBLE_CLICK
                        && self.sheet_cursor_position(kind) == Some(last_position)
                        && (kind != OverlayKind::Search
                            || self.search_pane.results_focused()
                            || self.search_pane.pending_github_asset_choice().is_some())
                });
        if again {
            self.last_sheet_click.set(None);
            let key = if kind == OverlayKind::Search
                && self.search_pane.pending_github_asset_choice().is_none()
            {
                KeyCode::Char(' ')
            } else {
                KeyCode::Enter
            };
            return self.messages_for_key(KeyEvent::from(key));
        }
        let Some(moves) = self.sheet_moves_to(kind, position) else {
            self.last_sheet_click.set(None);
            return vec![];
        };
        self.last_sheet_click.set(Some((now, kind, position, row)));
        moves
    }

    /// What one arrow key sends in the open sheet's list, if it moves
    /// anything there now.
    fn sheet_list_step(&self, code: KeyCode) -> Option<Vec<AppMessage>> {
        self.sheet_cursor_messages_for_wheel(KeyEvent::from(code))
            .filter(|messages| !messages.is_empty())
    }

    /// Whether neither arrow key moves anything in the open sheet's list.
    fn sheet_list_still(&self) -> bool {
        self.sheet_list_step(KeyCode::Down).is_none() && self.sheet_list_step(KeyCode::Up).is_none()
    }

    /// The messages that take the cursor of the open sheet's list to row
    /// `position`: what the arrow keys send, once for each row on the way.
    /// `None` where the arrow keys don't move the cursor now.
    fn sheet_moves_to(&self, kind: OverlayKind, position: usize) -> Option<Vec<AppMessage>> {
        let mut moves = Vec::new();
        let from_box = kind == OverlayKind::Search
            && !self.search_pane.results_focused()
            && self.search_pane.pending_github_asset_choice().is_none();
        let current = if from_box {
            // From the box, down takes the cursor to the results, back on
            // the row it was on.
            moves.extend(self.sheet_list_step(KeyCode::Down)?);
            self.search_pane.selected_result.unwrap_or(0)
        } else {
            self.sheet_cursor_position(kind)?
        };
        if current != position {
            let down = position > current;
            let step = if from_box {
                // What the arrows send once the cursor is in the results.
                vec![if down {
                    AppMessage::SearchResultNext
                } else {
                    AppMessage::SearchResultPrevious
                }]
            } else {
                self.sheet_list_step(if down { KeyCode::Down } else { KeyCode::Up })?
            };
            for _ in 0..current.abs_diff(position) {
                moves.extend(step.iter().cloned());
            }
        }
        Some(moves)
    }

    /// The row of the open sheet's list the cursor is on, counted as the
    /// arrow keys go through it.
    fn sheet_cursor_position(&self, kind: OverlayKind) -> Option<usize> {
        match kind {
            OverlayKind::Config => Some(self.config_pane.selected_field),
            OverlayKind::Backup => self
                .backup_pane
                .backups
                .len()
                .checked_sub(1)
                .map(|last| self.backup_pane.selected_backup.min(last)),
            OverlayKind::Games => Some(self.games.selected.min(self.games.games.len())),
            OverlayKind::TocEdit => Some(
                self.toc_pane
                    .selected
                    .min(lemonup_core::toc_edit::TocField::ALL.len() - 1),
            ),
            OverlayKind::Find => {
                let results = self.find.results()?;
                let focus = results.focusables(self.find_offers_search());
                Some(
                    focus
                        .iter()
                        .position(|focus| *focus == results.cursor)
                        .unwrap_or(0),
                )
            }
            OverlayKind::Search => self
                .search_pane
                .pending_github_asset_choice()
                .map(|(_, _, _, selected)| selected)
                .or(self.search_pane.selected_result),
            _ => None,
        }
    }
}
