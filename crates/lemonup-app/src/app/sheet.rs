//! The sheet: the one container every overlay draws in.
//!
//! A sheet has its title in the top border and a body that scrolls. Its keys
//! show in the frame's key line, not inside the sheet. It is as tall as its
//! content, up to the window minus the status line and the key line; past
//! that the body scrolls and says "↓ N more". Below 100 x 30 a sheet fills
//! the whole body. The list behind a sheet is dimmed.
//!
//! A sheet whose content changes while it is open reserves the tallest body
//! it can need (`SheetBody::reserve`), so it keeps its size and place: it
//! sits where a body that tall would, and shorter states are padded at the
//! bottom. A sheet with several layouts picks one with `SheetRoom::pick`.
//! The pick and the reserve hold while the sheet stays open at one window
//! size, so the layout never flips between states.
//!
//! A sheet with a cursor list marks each of its rows (`SheetBody::list_row`,
//! or `SheetBody::list_widget` for a list drawn as one widget). Drawing
//! records where each row landed on screen, so the mouse works the same in
//! every list: a click moves the cursor there and a double click does what
//! enter does (see `sheet_mouse.rs`). A sheet whose cursor sits on a part that
//! is not a list row fails a debug assertion, so a new list can't leave the
//! mouse out.

use std::cell::Cell;

use ratatui::buffer::Buffer;
use ratatui::widgets::{StatefulWidget, Widget};

use super::*;
use crate::theme::ColorRoles;

/// A window narrower than this shows sheets full screen.
pub(super) const SHEET_FULL_BELOW_WIDTH: u16 = 100;
/// A window shorter than this shows sheets full screen.
pub(super) const SHEET_FULL_BELOW_HEIGHT: u16 = 30;
/// How much of the list's color shows through behind a sheet.
const DIM_AMOUNT: f32 = 0.34;

/// Widths from the design, for windows wide enough to show a sheet over the
/// list. Narrower windows clamp them.
pub(super) fn sheet_width(kind: OverlayKind) -> u16 {
    match kind {
        OverlayKind::Inspect => 76,
        OverlayKind::Install | OverlayKind::Search => 104,
        // Room for the wide source rail beside results that keep the version column.
        OverlayKind::Find => 114,
        OverlayKind::Config => 100,
        OverlayKind::Backup | OverlayKind::TocEdit => 84,
        OverlayKind::Help => 108,
        OverlayKind::Update | OverlayKind::Confirm | OverlayKind::Games => 76,
    }
}

/// Draws one widget part of a sheet body into its rows, and says where it
/// drew anything a click can land on.
pub(super) type DrawPart<'a> = Box<dyn FnOnce(Rect, &mut Buffer) -> Vec<SheetHit> + 'a>;

/// What a click in a sheet can land on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SheetTarget {
    /// A row of the sheet's cursor list, by its place in the order the arrow
    /// keys go through the list.
    Row(usize),
    /// Install's search box.
    SearchBox,
}

/// Where a target was drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SheetHit {
    pub(super) area: Rect,
    pub(super) target: SheetTarget,
}

impl SheetHit {
    pub(super) fn new(area: Rect, target: SheetTarget) -> Self {
        Self { area, target }
    }
}

/// The targets of the sheet as last drawn, in window cells.
#[derive(Debug, Clone, Default)]
pub(crate) struct SheetTargets {
    pub(super) kind: Option<OverlayKind>,
    pub(super) hits: Vec<SheetHit>,
}

impl SheetTargets {
    /// The target at a cell of the window, if the sheet `kind` drew one there.
    pub(super) fn at(&self, kind: OverlayKind, column: u16, row: u16) -> Option<SheetTarget> {
        if self.kind != Some(kind) {
            return None;
        }
        self.hits
            .iter()
            .find(|hit| {
                hit.area
                    .contains(ratatui::layout::Position::new(column, row))
            })
            .map(|hit| hit.target)
    }
}

/// One piece of a sheet body, top to bottom.
pub(super) enum SheetPart<'a> {
    /// Text that wraps at the body width. With a target, a click anywhere
    /// on its rows lands on it.
    Text {
        lines: Vec<Line<'static>>,
        alignment: Alignment,
        target: Option<SheetTarget>,
    },
    /// Blank rows.
    Gap(u16),
    /// Anything else, with a fixed height. `list` is a cursor list that says
    /// where it drew its rows.
    Widget {
        height: u16,
        draw: DrawPart<'a>,
        list: bool,
    },
}

/// The content of a sheet, and the part that holds the cursor.
#[derive(Default)]
pub(super) struct SheetBody<'a> {
    parts: Vec<SheetPart<'a>>,
    focus: Option<usize>,
    /// Rows pinned under the body: they stay in place while it scrolls.
    footer: Vec<Line<'static>>,
    /// The footer sits on the body's last rows rather than right under the content.
    footer_at_bottom: bool,
    /// Lines in a column on the right of the body, and the columns it takes with its gap and
    /// left border: it holds still at the top while the body scrolls beside it.
    rail: Option<(u16, Vec<Line<'static>>)>,
    /// The tallest the body gets while the sheet is open, footer included.
    reserve: Option<u16>,
    /// Footer lines a click can land on, by their index in `footer`.
    footer_targets: Vec<(usize, SheetTarget)>,
}

impl<'a> SheetBody<'a> {
    pub(super) fn new() -> Self {
        Self {
            parts: Vec::new(),
            focus: None,
            footer: Vec::new(),
            footer_at_bottom: false,
            rail: None,
            reserve: None,
            footer_targets: Vec::new(),
        }
    }

    /// The most rows, footer included, this body takes in any state while
    /// the sheet is open. The sheet is placed for a body this tall, and a
    /// shorter one is padded at the bottom, so it keeps its size and place
    /// while its content changes.
    pub(super) fn reserve(&mut self, rows: u16) -> &mut Self {
        self.reserve = Some(rows);
        self
    }

    /// Text pinned to the bottom of the sheet, wrapped at the body width,
    /// such as a description of the row under the cursor.
    pub(super) fn footer(&mut self, lines: Vec<Line<'static>>) -> &mut Self {
        self.footer = lines;
        self
    }

    /// Puts the footer on the body's last rows, however short the content is.
    pub(super) fn footer_at_bottom(&mut self) -> &mut Self {
        self.footer_at_bottom = true;
        self
    }

    /// A column `width` columns wide on the right of the body: a gap, a left border line, a
    /// space, then `lines`, which are not wrapped. It is only as tall as its lines and holds
    /// still while the rest of the body, drawn to its left, scrolls.
    pub(super) fn rail(&mut self, width: u16, lines: Vec<Line<'static>>) -> &mut Self {
        self.rail = Some((width, lines));
        self
    }

    pub(super) fn text(&mut self, lines: Vec<Line<'static>>) -> &mut Self {
        self.parts.push(SheetPart::Text {
            lines,
            alignment: Alignment::Left,
            target: None,
        });
        self
    }

    /// The text part added last is row `position` of the sheet's cursor
    /// list, and holds the cursor when `cursor` is true. A click on it moves
    /// the cursor there.
    pub(super) fn list_row(&mut self, position: usize, cursor: bool) -> &mut Self {
        self.target_last(SheetTarget::Row(position));
        if cursor {
            self.focus_last();
        }
        self
    }

    /// A click anywhere on the part added last lands on `target`.
    pub(super) fn target_last(&mut self, target: SheetTarget) -> &mut Self {
        match self.parts.last_mut() {
            Some(SheetPart::Text { target: slot, .. }) => *slot = Some(target),
            Some(SheetPart::Widget { draw, list, .. }) => {
                // A row of the cursor list makes the widget part of it.
                *list |= matches!(target, SheetTarget::Row(_));
                let inner = std::mem::replace(draw, Box::new(|_, _| Vec::new()));
                *draw = Box::new(move |area, buffer| {
                    let mut hits = inner(area, buffer);
                    hits.push(SheetHit::new(area, target));
                    hits
                });
            }
            Some(SheetPart::Gap(_)) | None => {
                debug_assert!(false, "a gap takes no target");
            }
        }
        self
    }

    /// Footer line `line` (before wrapping) is row `position` of the cursor
    /// list.
    pub(super) fn footer_row(&mut self, line: usize, position: usize) -> &mut Self {
        self.footer_targets.push((line, SheetTarget::Row(position)));
        self
    }

    pub(super) fn gap(&mut self, rows: u16) -> &mut Self {
        self.parts.push(SheetPart::Gap(rows));
        self
    }

    /// Drops a gap the body ends with, so the footer alone sets the space above it.
    pub(super) fn trim_trailing_gap(&mut self) -> &mut Self {
        if matches!(self.parts.last(), Some(SheetPart::Gap(_))) {
            self.parts.pop();
        }
        self
    }

    pub(super) fn widget(
        &mut self,
        height: u16,
        draw: impl FnOnce(Rect, &mut Buffer) + 'a,
    ) -> &mut Self {
        self.parts.push(SheetPart::Widget {
            height,
            draw: Box::new(move |area, buffer| {
                draw(area, buffer);
                Vec::new()
            }),
            list: false,
        });
        self
    }

    /// A widget that draws a cursor list, and returns where it drew each of
    /// its rows and anything else a click can land on.
    pub(super) fn list_widget(
        &mut self,
        height: u16,
        draw: impl FnOnce(Rect, &mut Buffer) -> Vec<SheetHit> + 'a,
    ) -> &mut Self {
        self.parts.push(SheetPart::Widget {
            height,
            draw: Box::new(draw),
            list: true,
        });
        self
    }

    /// Whether the part `index` is a row of a cursor list, or a list.
    fn is_list(&self, index: usize) -> bool {
        matches!(
            self.parts.get(index),
            Some(
                SheetPart::Text {
                    target: Some(SheetTarget::Row(_)),
                    ..
                } | SheetPart::Widget { list: true, .. }
            )
        )
    }

    /// The part added last holds the cursor: the sheet scrolls to keep it in
    /// view whenever it moves.
    pub(super) fn focus_last(&mut self) -> &mut Self {
        self.focus = self.parts.len().checked_sub(1);
        self
    }

    /// Rows each part takes at `width`.
    fn part_heights(&self, width: u16) -> Vec<u16> {
        self.parts
            .iter()
            .map(|part| match part {
                SheetPart::Text { lines, .. } => text_height(lines, width),
                SheetPart::Gap(rows) => *rows,
                SheetPart::Widget { height, .. } => *height,
            })
            .collect()
    }
}

/// Rows `lines` take once wrapped at `width`.
pub(super) fn text_height(lines: &[Line<'static>], width: u16) -> u16 {
    u16::try_from(wrap_lines(lines, width).len()).unwrap_or(u16::MAX)
}

/// Word wraps `lines` at `width` columns. The sheet measures and draws the
/// same wrapped rows, so its height is always exact. A word longer than the
/// width is broken mid-word; the space a row breaks at is dropped.
pub(super) fn wrap_lines(lines: &[Line<'static>], width: u16) -> Vec<Line<'static>> {
    wrap_lines_hanging(lines, width, 0)
}

/// `wrap_lines`, with every row after a line's first indented by `indent`
/// columns, so a long value lines up under the text after its label.
pub(super) fn wrap_lines_hanging(
    lines: &[Line<'static>],
    width: u16,
    indent: u16,
) -> Vec<Line<'static>> {
    let width = usize::from(width);
    if width == 0 {
        return Vec::new();
    }
    // A hanging indent only when continuation rows keep some room.
    let indent = if usize::from(indent) < width / 2 {
        usize::from(indent)
    } else {
        0
    };
    let mut out = Vec::new();
    for line in lines {
        let cells: Vec<(String, Style, usize)> = line
            .spans
            .iter()
            .flat_map(|span| {
                span.styled_graphemes(line.style).map(|grapheme| {
                    let symbol = grapheme.symbol.to_string();
                    let cells = Span::raw(symbol.as_str()).width();
                    (symbol, grapheme.style, cells)
                })
            })
            .collect();
        let mut rows: Vec<Vec<(String, Style, usize)>> = vec![Vec::new()];
        let mut used = 0usize;
        for cell in cells {
            let room = if rows.len() == 1 {
                width
            } else {
                width - indent
            };
            if used + cell.2 > room && !rows.last().expect("a row").is_empty() {
                let row = rows.last_mut().expect("a row");
                // Break after the last space, if the row has one.
                let carry = match row.iter().rposition(|(symbol, _, _)| symbol == " ") {
                    Some(space) if cell.0 != " " => {
                        let tail = row.split_off(space + 1);
                        row.pop();
                        tail
                    }
                    _ => Vec::new(),
                };
                used = carry.iter().map(|cell| cell.2).sum();
                rows.push(carry);
                if cell.0 == " " && rows.last().expect("a row").is_empty() {
                    continue;
                }
            }
            used += cell.2;
            rows.last_mut().expect("a row").push(cell);
        }
        for (index, row) in rows.into_iter().enumerate() {
            let mut spans: Vec<Span<'static>> = Vec::new();
            if index > 0 && indent > 0 {
                spans.push(Span::raw(" ".repeat(indent)));
            }
            for (symbol, style, _) in row {
                match spans.last_mut() {
                    Some(last) if last.style == style => last.content.to_mut().push_str(&symbol),
                    _ => spans.push(Span::styled(symbol, style)),
                }
            }
            let mut wrapped = Line::from(spans);
            wrapped.alignment = line.alignment;
            out.push(wrapped);
        }
    }
    out
}

/// The room a sheet body has, for the code that builds it.
pub(super) struct SheetRoom {
    /// Width of the text inside.
    pub(super) width: u16,
    /// The most body rows the sheet can show at once.
    pub(super) height: u16,
    /// Of those, the rows a floating sheet has under the header rows.
    pub(super) below_header: u16,
    /// Fills the body instead of floating over the list.
    full: bool,
    /// What the sheet decided when it opened at this window size.
    kept: Option<SheetKept>,
    /// The layout `pick` chose in this draw.
    picked: Cell<Option<usize>>,
}

impl SheetRoom {
    /// Picks one of a sheet's layouts, given the body rows each one
    /// reserves, roomiest first: the first that fits under the header, so
    /// the sheet only grows over the header when it has to, then the first
    /// that fits at all, else the last. The pick holds while the sheet stays
    /// open at this window size.
    pub(super) fn pick(&self, layouts: &[u16]) -> usize {
        let index = self
            .kept
            .and_then(|kept| kept.layout)
            .filter(|index| *index < layouts.len())
            .unwrap_or_else(|| {
                layouts
                    .iter()
                    .position(|rows| *rows <= self.below_header)
                    .or_else(|| layouts.iter().position(|rows| *rows <= self.height))
                    .unwrap_or(layouts.len().saturating_sub(1))
            });
        self.picked.set(Some(index));
        index
    }

    /// The rows the sheet reserved when it opened at this window size, so a
    /// reserve that takes work to measure is only measured once.
    pub(super) fn reserved(&self) -> Option<u16> {
        self.kept.and_then(|kept| kept.reserve)
    }

    /// The most body rows that keep the header in view, for a sheet that
    /// would rather scroll than cover it: all of them on a full screen
    /// sheet, which covers the header anyway.
    pub(super) fn clear_of_header(&self) -> u16 {
        if self.full {
            self.height
        } else {
            self.below_header.max(1)
        }
    }
}

/// What an open sheet decided at its first draw at one window size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SheetKept {
    /// The window, width and height.
    window: (u16, u16),
    /// The layout `SheetRoom::pick` chose.
    layout: Option<usize>,
    /// The body rows reserved.
    reserve: Option<u16>,
}

/// What the last drawn sheet looked like, so keys can scroll it and the next
/// draw can keep the cursor in view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct SheetScroll {
    /// The overlay this belongs to; another overlay starts at the top.
    pub(super) kind: Option<OverlayKind>,
    /// First body row on screen.
    pub(super) offset: u16,
    /// Body rows holding the cursor at the last draw.
    pub(super) focus: Option<(u16, u16)>,
    /// The largest useful offset; zero when everything fits.
    pub(super) max_offset: u16,
    /// Body rows on screen.
    pub(super) viewport: u16,
    /// The layout and reserve the sheet keeps while it is open.
    pub(super) kept: Option<SheetKept>,
}

impl SheetScroll {
    /// True once a sheet of this kind has been drawn and its body is taller
    /// than the window.
    pub(super) fn overflows(self, kind: Option<OverlayKind>) -> bool {
        self.kind.is_some() && self.kind == kind && self.max_offset > 0
    }

    /// The offset after a scroll key. Before the first draw only the top is
    /// enforced; the draw clamps the rest.
    pub(super) fn moved(self, movement: SheetMove, kind: Option<OverlayKind>) -> u16 {
        let drawn = self.kind.is_some() && self.kind == kind;
        let current = if drawn {
            self.offset.min(self.max_offset)
        } else {
            0
        };
        let max = if drawn { self.max_offset } else { u16::MAX };
        // A page keeps the arrow lines in mind, so no row is ever skipped.
        let page = if drawn {
            self.viewport.saturating_sub(2).max(1)
        } else {
            10
        };
        let target = match movement {
            SheetMove::LineUp => i32::from(current) - 1,
            SheetMove::LineDown => i32::from(current) + 1,
            SheetMove::PageUp => i32::from(current) - i32::from(page),
            SheetMove::PageDown => i32::from(current) + i32::from(page),
            SheetMove::Top => 0,
            SheetMove::Bottom => i32::from(max),
        };
        target.clamp(0, i32::from(max)) as u16
    }
}

/// A key that scrolls a sheet body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SheetMove {
    LineUp,
    LineDown,
    PageUp,
    PageDown,
    Top,
    Bottom,
}

/// The title row of a sheet.
pub(super) struct SheetChrome {
    pub(super) title: String,
    /// Muted text after the title, such as Settings' "LemonUp 2.9.0". It
    /// goes when the title row has no room for it.
    pub(super) subtitle: Option<&'static str>,
    /// A muted note before "esc close", such as "changes save right away".
    pub(super) note: Option<&'static str>,
    /// A delete or another step that cannot be undone: the outline is red.
    pub(super) danger: bool,
}

/// Where a sheet goes, before its content is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SheetFrame {
    /// Fills the body instead of floating over the list.
    pub(super) full: bool,
    /// The space a sheet may use.
    region: Rect,
    /// Header rows at the top of `region`.
    header: u16,
    /// Outer width.
    width: u16,
    /// Width of the text inside.
    pub(super) body_width: u16,
    /// The most body rows the sheet can show at once.
    pub(super) max_body_height: u16,
}

/// Rows a floating sheet uses around its body: the two borders and a blank
/// row above and below.
const FLOAT_CHROME_ROWS: u16 = 4;
/// Columns a floating sheet uses around its body: the borders and two
/// columns of padding on each side.
const FLOAT_CHROME_COLUMNS: u16 = 6;
/// Rows a full screen sheet uses above its body: the title, a rule and a
/// blank row. The frame's own rule sits below it.
const FULL_CHROME_ROWS: u16 = 3;
/// Columns of padding on each side of a full screen sheet.
const FULL_PADDING: u16 = 1;

impl SheetFrame {
    /// `window` is the whole terminal; `region` is everything above the
    /// status line and the key line.
    /// `header` is how many rows at the top of `region` the header uses: a
    /// floating sheet centers below them and only grows over them when its
    /// content needs the room.
    pub(super) fn new(window: Rect, region: Rect, header: u16, preferred_width: u16) -> Self {
        let full = window.width < SHEET_FULL_BELOW_WIDTH || window.height < SHEET_FULL_BELOW_HEIGHT;
        if full {
            // The frame's bottom rule stays in place under a full sheet.
            let region = Rect {
                height: region.height.saturating_sub(1),
                ..region
            };
            Self {
                full,
                region,
                header,
                width: region.width,
                body_width: region.width.saturating_sub(FULL_PADDING * 2),
                max_body_height: region.height.saturating_sub(FULL_CHROME_ROWS).max(1),
            }
        } else {
            let width = preferred_width.min(region.width);
            Self {
                full,
                region,
                header,
                width,
                body_width: width.saturating_sub(FLOAT_CHROME_COLUMNS),
                max_body_height: region.height.saturating_sub(FLOAT_CHROME_ROWS).max(1),
            }
        }
    }

    /// Body rows that fit under the header rows.
    pub(super) fn below_header(self) -> u16 {
        self.max_body_height.saturating_sub(self.header)
    }

    /// The sheet's outline and body for a body `content` rows tall.
    pub(super) fn place(self, content: u16) -> SheetGeometry {
        self.place_reserved(content, content)
    }

    /// The sheet's outline and body for a body `content` rows tall that
    /// reserves `reserve` rows: it sits where a body `reserve` rows tall
    /// would, with the rows the content leaves blank at the bottom. Taller
    /// content grows the sheet down, never moving its top.
    pub(super) fn place_reserved(self, content: u16, reserve: u16) -> SheetGeometry {
        let reserved = reserve.clamp(1, self.max_body_height);
        let viewport = content.max(reserve).clamp(1, self.max_body_height);
        if self.full {
            let outer = self.region;
            let body = Rect::new(
                outer.x + FULL_PADDING,
                outer.y + FULL_CHROME_ROWS,
                self.body_width,
                viewport.min(outer.height.saturating_sub(FULL_CHROME_ROWS)),
            );
            return SheetGeometry {
                outer,
                body,
                full: true,
            };
        }
        let height = (reserved + FLOAT_CHROME_ROWS).min(self.region.height);
        let x = self.region.x + (self.region.width.saturating_sub(self.width)) / 2;
        // Centered between the header and the status line; taller content
        // grows upward over the header rows, never over the status line.
        let header = self.header.min(self.region.height);
        let below_header = self.region.height - header;
        let y = if height <= below_header {
            self.region.y + header + (below_header - height) / 2
        } else {
            self.region.bottom().saturating_sub(height)
        };
        let height = (viewport + FLOAT_CHROME_ROWS).min(self.region.bottom() - y);
        let outer = Rect::new(x, y, self.width, height);
        let body = Rect::new(
            outer.x + FLOAT_CHROME_COLUMNS / 2,
            outer.y + FLOAT_CHROME_ROWS / 2,
            self.body_width,
            height.saturating_sub(FLOAT_CHROME_ROWS),
        );
        SheetGeometry {
            outer,
            body,
            full: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SheetGeometry {
    pub(super) outer: Rect,
    pub(super) body: Rect,
    pub(super) full: bool,
}

/// The scroll offset that keeps rows `focus` on screen, moving as little as
/// possible from `offset`. Row `offset` is the first body row on screen; an
/// arrow line replaces the first or last row when more is hidden there.
pub(super) fn offset_for_focus(offset: u16, focus: (u16, u16), total: u16, viewport: u16) -> u16 {
    let max = total.saturating_sub(viewport);
    let (start, end) = focus;
    let mut offset = offset.min(max);
    // First and one past the last content row on screen at `offset`.
    let visible = |offset: u16| {
        let top = if offset > 0 { offset + 1 } else { offset };
        let bottom = if offset < max {
            offset + viewport - 1
        } else {
            offset + viewport
        };
        (top, bottom)
    };
    let (top, bottom) = visible(offset);
    if start < top {
        offset = start.saturating_sub(1);
        if start == 0 {
            offset = 0;
        }
    } else if end > bottom {
        offset = (end + 1).saturating_sub(viewport).min(max);
        if visible(offset).1 < end {
            offset = max;
        }
    }
    offset.min(max)
}

impl App {
    /// Draws `kind` as a sheet inside `region`, the space above the status
    /// line and the key line. `build` gets the room the body has and returns
    /// the content.
    pub(super) fn render_sheet<'a>(
        &self,
        frame: &mut Frame<'_>,
        region: Rect,
        header: u16,
        kind: OverlayKind,
        chrome: SheetChrome,
        build: impl FnOnce(&SheetRoom) -> SheetBody<'a>,
    ) {
        let roles = self.ui_theme.roles;
        let window = frame.area();
        let sheet_frame = SheetFrame::new(window, region, header, sheet_width(kind));
        let previous = self.sheet_scroll.get();
        let size = (window.width, window.height);
        // What the sheet decided when it opened at this size, if it did.
        let kept = previous
            .kept
            .filter(|kept| previous.kind == Some(kind) && kept.window == size);
        let room = SheetRoom {
            width: sheet_frame.body_width,
            height: sheet_frame.max_body_height,
            below_header: sheet_frame.below_header(),
            full: sheet_frame.full,
            kept,
            picked: Cell::new(None),
        };
        let body = build(&room);
        // A cursor on a part that isn't a list row would leave that list
        // without the mouse.
        debug_assert!(
            body.focus.is_none_or(|index| body.is_list(index)),
            "{kind:?}: the cursor is on a part that is not a list row"
        );
        let reserve = kept.and_then(|kept| kept.reserve).or(body.reserve);
        let kept = SheetKept {
            window: size,
            layout: kept.and_then(|kept| kept.layout).or(room.picked.get()),
            reserve,
        };
        // The rail takes its columns on the right; the parts get the rest.
        let rail_width = body
            .rail
            .as_ref()
            .map_or(0, |(width, _)| (*width).min(sheet_frame.body_width));
        let parts_width = sheet_frame.body_width - rail_width;
        let rail_rows = body.rail.as_ref().map_or(0, |(_, lines)| {
            u16::try_from(lines.len()).unwrap_or(u16::MAX)
        });
        let heights = body.part_heights(parts_width);
        let total = heights.iter().copied().fold(0u16, u16::saturating_add);
        let footer = wrap_lines(&body.footer, sheet_frame.body_width);
        let footer_rows = u16::try_from(footer.len()).unwrap_or(u16::MAX);
        let focus = body.focus.map(|index| {
            let start = heights[..index]
                .iter()
                .copied()
                .fold(0u16, u16::saturating_add);
            (start, start.saturating_add(heights[index].max(1)))
        });
        let content = total.max(rail_rows).saturating_add(footer_rows);
        let geometry = match reserve {
            Some(reserve) => sheet_frame.place_reserved(content, reserve),
            None => sheet_frame.place(content),
        };

        if !geometry.full {
            dim_area(frame.buffer_mut(), region, roles);
            self.pictures.cover(region);
        }
        self.pictures.cover(geometry.outer);
        // Pictures this sheet's parts queue on its canvas, and only those.
        self.pictures.take_sheet();
        frame.render_widget(Clear, geometry.outer);
        frame.render_widget(
            Block::default().style(Style::default().bg(roles.sheet).fg(roles.text)),
            geometry.outer,
        );
        self.render_sheet_chrome(frame, geometry, &chrome);

        // Scroll: a new overlay starts at the top, and a moved cursor is
        // brought back into view.
        // The footer keeps its rows; the body scrolls in what is left, and
        // always keeps at least one. The footer sits right under the body;
        // rows a reserve leaves stay blank below it.
        let footer_rows = footer_rows.min(geometry.body.height.saturating_sub(1));
        let viewport = (geometry.body.height - footer_rows).min(total.max(1));
        let mut offset = if previous.kind == Some(kind) {
            previous.offset
        } else {
            0
        };
        let max_offset = total.saturating_sub(viewport);
        offset = offset.min(max_offset);
        if let Some(focus) = focus
            && (previous.kind != Some(kind) || previous.focus != Some(focus))
        {
            offset = offset_for_focus(offset, focus, total, viewport);
        }
        self.sheet_scroll.set(SheetScroll {
            kind: Some(kind),
            offset,
            focus,
            max_offset,
            viewport,
            kept: Some(kept),
        });

        // Draw the whole body off screen, then copy the rows on screen.
        let canvas_area = Rect::new(0, 0, parts_width, total.max(1));
        let mut canvas = Buffer::empty(canvas_area);
        canvas.set_style(canvas_area, Style::default().bg(roles.sheet).fg(roles.text));
        // Where the parts put their targets, on the canvas.
        let mut canvas_hits = Vec::new();
        let mut y = 0u16;
        for (part, height) in body.parts.into_iter().zip(heights) {
            let area = Rect::new(0, y, parts_width, height);
            y = y.saturating_add(height);
            if height == 0 {
                continue;
            }
            match part {
                SheetPart::Text {
                    lines,
                    alignment,
                    target,
                } => {
                    Paragraph::new(wrap_lines(&lines, parts_width))
                        .alignment(alignment)
                        .render(area, &mut canvas);
                    canvas_hits.extend(target.map(|target| SheetHit::new(area, target)));
                }
                SheetPart::Gap(_) => {}
                SheetPart::Widget { draw, .. } => canvas_hits.extend(draw(area, &mut canvas)),
            }
        }

        let hidden_above = offset;
        let hidden_below = total.saturating_sub(offset.saturating_add(viewport));
        let show_up = hidden_above > 0 && viewport > 2;
        let show_down = hidden_below > 0 && viewport > 1;

        // The targets on screen: the canvas rows in view, less the rows the
        // "more" lines cover.
        let shown_top = offset + u16::from(show_up);
        let shown_bottom = offset + viewport - u16::from(show_down);
        let mut hits = canvas_hits
            .into_iter()
            .filter_map(|hit| {
                let top = hit.area.top().max(shown_top);
                let bottom = hit.area.bottom().min(shown_bottom);
                let right = hit.area.right().min(parts_width);
                (top < bottom && hit.area.left() < right).then(|| {
                    SheetHit::new(
                        Rect::new(
                            geometry.body.x + hit.area.left(),
                            geometry.body.y + (top - offset),
                            right - hit.area.left(),
                            bottom - top,
                        ),
                        hit.target,
                    )
                })
            })
            .collect::<Vec<_>>();
        let buffer = frame.buffer_mut();
        for row in 0..viewport {
            let source_y = offset + row;
            if source_y >= total {
                break;
            }
            let target_y = geometry.body.y + row;
            for column in 0..parts_width {
                let target = (geometry.body.x + column, target_y);
                if buffer.area.contains(target.into()) {
                    buffer[target] = canvas[(column, source_y)].clone();
                }
            }
        }
        if footer_rows > 0 {
            let top = if body.footer_at_bottom {
                geometry.body.height - footer_rows
            } else {
                viewport
            };
            let area = Rect::new(
                geometry.body.x,
                geometry.body.y + top,
                geometry.body.width,
                footer_rows,
            );
            Clear.render(area, buffer);
            buffer.set_style(area, Style::default().bg(roles.sheet).fg(roles.text));
            Paragraph::new(footer[..usize::from(footer_rows)].to_vec()).render(area, buffer);
            for (line, target) in &body.footer_targets {
                let Some(text) = body.footer.get(*line) else {
                    continue;
                };
                let start = text_height(&body.footer[..*line], sheet_frame.body_width);
                let rows = text_height(std::slice::from_ref(text), sheet_frame.body_width)
                    .min(footer_rows.saturating_sub(start));
                if rows > 0 {
                    hits.push(SheetHit::new(
                        Rect::new(area.x, area.y + start, area.width, rows),
                        *target,
                    ));
                }
            }
        }
        // The canvas pictures in view: a whole one is placed, a cut one shows its box.
        for placement in self.pictures.take_sheet() {
            let area = placement.area;
            let top = area.top().max(shown_top);
            let bottom = area.bottom().min(shown_bottom);
            let right = area.right().min(parts_width);
            if top >= bottom || area.left() >= right {
                continue;
            }
            let screen = Rect::new(
                geometry.body.x + area.left(),
                geometry.body.y + (top - offset),
                right - area.left(),
                bottom - top,
            );
            let whole = top == area.top() && bottom == area.bottom() && right == area.right();
            self.pictures
                .place_from_sheet(placement, screen, whole, buffer, &roles);
        }
        self.sheet_targets.replace(SheetTargets {
            kind: Some(kind),
            hits,
        });
        if let Some((_, lines)) = body.rail
            && rail_width > 1
        {
            let rows = rail_rows.min(geometry.body.height.saturating_sub(footer_rows));
            let area = Rect::new(
                geometry.body.x + parts_width + 1,
                geometry.body.y,
                rail_width - 1,
                rows,
            );
            Paragraph::new(lines)
                .block(
                    Block::default()
                        .borders(Borders::LEFT)
                        .border_style(Style::default().fg(roles.border))
                        .padding(ratatui::widgets::Padding::left(1)),
                )
                .render(area, buffer);
        }
        let arrow_style = roles.muted.bg(roles.sheet);
        if show_up {
            let line = Line::from(Span::styled(
                format!("↑ {} more", hidden_above + 1),
                arrow_style,
            ));
            let area = Rect::new(geometry.body.x, geometry.body.y, parts_width, 1);
            Clear.render(area, buffer);
            buffer.set_style(area, arrow_style);
            line.render(area, buffer);
        }
        if show_down {
            let line = Line::from(Span::styled(
                format!("↓ {} more", hidden_below + 1),
                arrow_style,
            ));
            let area = Rect::new(
                geometry.body.x,
                geometry.body.y + viewport - 1,
                parts_width,
                1,
            );
            Clear.render(area, buffer);
            buffer.set_style(area, arrow_style);
            line.render(area, buffer);
        }
    }

    /// " · LemonUp 2.9.0" after the title, when the title is whole and this
    /// fits in the `room` columns the rest of the row leaves.
    fn sheet_subtitle(chrome: &SheetChrome, title: &str, room: usize) -> Option<String> {
        let subtitle = format!(" · {}", chrome.subtitle?);
        (title == chrome.title && subtitle.chars().count() <= room).then_some(subtitle)
    }

    /// The title in the top border (floating) or on the first row (full).
    fn render_sheet_chrome(
        &self,
        frame: &mut Frame<'_>,
        geometry: SheetGeometry,
        chrome: &SheetChrome,
    ) {
        let roles = self.ui_theme.roles;
        let outline = if chrome.danger {
            roles.red
        } else {
            roles.border
        };
        let title_style = Style::default()
            .fg(if chrome.danger { roles.red } else { roles.text })
            .add_modifier(Modifier::BOLD);
        let key_style = Style::default().fg(roles.blue).add_modifier(Modifier::BOLD);
        let label_style = roles.muted;
        let outer = geometry.outer;
        let width = usize::from(outer.width);

        if geometry.full {
            let title = truncate_text(&chrome.title, width.saturating_sub(13));
            let mut used = 1 + title.chars().count() + "esc close".len() + 1;
            let note = chrome
                .note
                .filter(|note| used + note.chars().count() + 4 <= width);
            if let Some(note) = note {
                used += note.chars().count() + 3;
            }
            // The version gets what the note and "esc close" leave.
            let subtitle = Self::sheet_subtitle(chrome, &title, width.saturating_sub(used + 1));
            let mut spans = vec![Span::raw(" "), Span::styled(title, title_style)];
            if let Some(subtitle) = subtitle {
                used += subtitle.chars().count();
                spans.push(Span::styled(subtitle, label_style));
            }
            if used <= width {
                spans.push(Span::raw(" ".repeat(width - used)));
                if let Some(note) = note {
                    spans.push(Span::styled(format!("{note} · "), label_style));
                }
                spans.push(Span::styled("esc", key_style));
                spans.push(Span::styled(" close", label_style));
            }
            frame.render_widget(
                Paragraph::new(Line::from(spans)),
                Rect::new(outer.x, outer.y, outer.width, 1),
            );
            if outer.height > 1 {
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        "─".repeat(width),
                        Style::default().fg(roles.dim),
                    ))),
                    Rect::new(outer.x, outer.y + 1, outer.width, 1),
                );
            }
            return;
        }

        frame.render_widget(
            Block::default()
                .borders(Borders::ALL)
                .border_set(symbols::border::ROUNDED)
                .border_style(Style::default().fg(outline)),
            outer,
        );
        // "╭─ Title ───── esc close ─╮"
        let title = truncate_text(&chrome.title, width.saturating_sub(6));
        let mut left = 4 + title.chars().count();
        let note = chrome.note.filter(|note| {
            left + 1 + note.chars().count() + 3 + " esc close ─╮".chars().count() <= width
        });
        let right =
            " esc close ─╮".chars().count() + note.map_or(0, |note| note.chars().count() + 3);
        // The version gets what the note and "esc close" leave.
        let subtitle = Self::sheet_subtitle(chrome, &title, width.saturating_sub(left + 1 + right));
        left += subtitle.as_ref().map_or(0, |text| text.chars().count());
        let border = Style::default().fg(outline);
        let mut spans = vec![
            Span::styled("╭─ ", border),
            Span::styled(title, title_style),
        ];
        if let Some(subtitle) = subtitle {
            spans.push(Span::styled(subtitle, label_style));
        }
        spans.push(Span::styled(" ", border));
        if left + 1 + right <= width {
            spans.push(Span::styled("─".repeat(width - left - right), border));
            spans.push(Span::styled(" ", border));
            if let Some(note) = note {
                spans.push(Span::styled(format!("{note} · "), label_style));
            }
            spans.push(Span::styled("esc", key_style));
            spans.push(Span::styled(" close", label_style));
            spans.push(Span::styled(" ─╮", border));
        } else {
            spans.push(Span::styled(
                "─".repeat(width.saturating_sub(left + 1)),
                border,
            ));
            spans.push(Span::styled("╮", border));
        }
        frame.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(outer.x, outer.y, outer.width, 1),
        );
    }
}

/// Fades everything in `area` towards the background, for the list behind a
/// sheet.
pub(super) fn dim_area(buffer: &mut Buffer, area: Rect, roles: ColorRoles) {
    let area = area.intersection(buffer.area);
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &mut buffer[(x, y)];
            cell.fg = dim_color(cell.fg, roles.background, roles.dim);
            if cell.bg != Color::Reset {
                cell.bg = dim_color(cell.bg, roles.background, roles.background);
            }
        }
    }
}

fn dim_color(color: Color, toward: Color, fallback: Color) -> Color {
    match (color, toward) {
        (Color::Rgb(r, g, b), Color::Rgb(tr, tg, tb)) => {
            let mix = |value: u8, base: u8| {
                (f32::from(base) + (f32::from(value) - f32::from(base)) * DIM_AMOUNT).round() as u8
            };
            Color::Rgb(mix(r, tr), mix(g, tg), mix(b, tb))
        }
        _ => fallback,
    }
}

/// Lets an overlay draw a stateful widget into a sheet body.
pub(super) fn render_stateful<W: StatefulWidget>(
    widget: W,
    area: Rect,
    buffer: &mut Buffer,
    state: &mut W::State,
) {
    StatefulWidget::render(widget, area, buffer, state);
}
