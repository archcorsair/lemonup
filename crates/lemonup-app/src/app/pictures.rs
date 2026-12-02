//! Addon pictures: the picture an addon's author gave it, in Details, beside
//! Install's preview, and small before each name in the addon list and
//! Install's rows. An addon without one, or whose picture is still on its way,
//! shows a box with its initials in the same place.
//!
//! Pictures are drawn with the kitty graphics protocol (Ghostty, kitty and
//! terminals built on them), found by asking the terminal once at start.
//! Anywhere else, and inside tmux or screen, there are no pictures and no
//! boxes: the screen is as it was before pictures.
//!
//! Kitty keeps a picture the first time its cells reach the screen, so a
//! picture is only placed once the frame is known: everything drawn queues
//! its pictures, and `finish_frame` places those nothing drew over or dimmed
//! since. A sheet's pictures are placed only when the whole picture shows.
//!
//! Pictures are downloaded only when shown, one request at a time per source,
//! never while a source asked LemonUp to slow down, and kept for a week.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use image::DynamicImage;
use lemonup_core::pictures::{
    Kept, PictureStore, WOWI_LIST_FILE, WOWI_LIST_KEEP, fresh, initials, picture_key, tukui_logo,
    wowi_pictures, write_whole,
};
use lemonup_core::{GameFlavor, SourceKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, Widget};
use tokio::sync::{OnceCell, mpsc};

use crate::kitty::{self, CellSize};
use crate::source_error::SourceError;
use crate::source_limits::SourceLimits;
use crate::theme::ColorRoles;

/// The Details picture's rows, when the sheet has room for them.
pub(super) const DETAILS_PICTURE_ROWS: u16 = 6;
/// The preview picture beside Install's preview text, in cells.
pub(super) const PREVIEW_PICTURE: (u16, u16) = (14, 6);
/// The columns a row's picture takes before the name, with its gap.
pub(super) const ROW_PICTURE_COLUMNS: u16 = 3;
/// Pictures are cut down to this many pixels across: more than the biggest place they are
/// drawn needs, even with a Retina screen's cells.
const KEPT_PIXELS: u32 = 320;
/// A download bigger than this is no picture.
const MAX_DOWNLOAD_BYTES: usize = 8 * 1024 * 1024;
/// WoWInterface's file list is far smaller than this; a bigger answer isn't it.
const MAX_LIST_BYTES: usize = 64 * 1024 * 1024;
/// Drawn pictures kept for the terminal at once; past this they are made again.
const MAX_PROTOCOLS: usize = 256;
/// Pictures kept in memory at once; past this the ones drawn longest ago go, and come back
/// from disk when shown again.
const MAX_READY: usize = 200;
/// How long a picture that couldn't be had (no connection, a paused source) waits before
/// it is asked for again.
const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);
/// What a picture's cells hold until the end of the frame. Anything drawn over them later in
/// the frame (a menu, a question) replaces it, and the picture then stays off. Never reaches
/// the terminal: each one becomes the picture or a blank.
const HOLD: &str = "\u{10EEEE}";

/// Where an addon's picture comes from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum PictureId {
    /// A Wago.io addon, by its id or the slug in its page link.
    Wago(String),
    WowInterface(String),
    Tukui(String),
    /// A GitHub repository's owner, whose own picture stands for the addon.
    GitHub(String),
    /// LemonUp's own picture, shipped with it: the preview in setup.
    Sample,
    /// A source without pictures (CurseForge), or an addon that isn't linked.
    None,
}

/// LemonUp's own picture, a lemon, for setup's preview.
const SAMPLE_PNG: &[u8] = include_bytes!("../../assets/lemon.png");

impl PictureId {
    fn key(&self) -> Option<String> {
        match self {
            Self::Wago(id) => picture_key("wago", id),
            Self::WowInterface(id) => picture_key("wowinterface", id),
            Self::Tukui(slug) => picture_key("tukui", slug),
            Self::GitHub(owner) => picture_key("github", owner),
            Self::Sample => picture_key("lemonup", "sample"),
            Self::None => None,
        }
    }

    fn source(&self) -> SourceKind {
        match self {
            Self::Wago(_) => SourceKind::Wago,
            Self::WowInterface(_) => SourceKind::WowInterface,
            Self::Tukui(_) => SourceKind::Tukui,
            Self::GitHub(_) => SourceKind::GitHub,
            Self::Sample | Self::None => SourceKind::Manual,
        }
    }

    /// The picture of a linked addon, from its source and page.
    pub(crate) fn for_linked(source: SourceKind, url: Option<&str>) -> Self {
        let Some(url) = url else {
            return Self::None;
        };
        let id = match source {
            SourceKind::Wago => crate::wago::parse_wago_target(url).ok().map(Self::Wago),
            SourceKind::WowInterface => crate::wowinterface::parse_wowinterface_id_from_url(url)
                .ok()
                .map(Self::WowInterface),
            SourceKind::Tukui => crate::tukui::parse_tukui_target(url).ok().map(Self::Tukui),
            SourceKind::GitHub => crate::github::github_owner(url).map(Self::GitHub),
            SourceKind::Manual => None,
        };
        id.unwrap_or(Self::None)
    }
}

/// How big a picture is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PictureSize {
    /// Two cells on one row, before a name.
    Row,
    /// A box of several rows: Details and Install's preview.
    Large,
}

/// What the terminal can draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Support {
    /// Not asked: the terminal wasn't started (tests, CLI).
    Unknown,
    /// Not asked because pictures were off at start: turning them on takes a new start.
    NotAsked,
    Kitty,
    /// Inside tmux or screen, which LemonUp doesn't ask to pass pictures on.
    Multiplexer,
    /// The terminal said it can't draw kitty pictures.
    NoGraphics,
}

/// One picture queued for the end of the frame.
#[derive(Debug, Clone)]
pub(super) struct Placement {
    pub(super) area: Rect,
    key: String,
    name: String,
    size: PictureSize,
    /// How many covers the frame had when it was queued: only later ones are over it.
    covers_before: usize,
}

#[derive(Default)]
struct State {
    loading: HashSet<String>,
    /// No picture: the source has none, or what it gave isn't a picture.
    missing: HashSet<String>,
    /// Couldn't be had, and when: asked for again after `RETRY_AFTER`.
    failed: HashMap<String, Instant>,
    ready: HashMap<String, Arc<DynamicImage>>,
    /// The frame each ready picture was last drawn in, to know which go first.
    drawn: HashMap<String, u64>,
    frames: u64,
    /// Pictures made for an area's size, each sent to the terminal once.
    protocols: HashMap<(String, u16, u16), kitty::Picture>,
}

#[derive(Default)]
struct FrameQueue {
    placed: Vec<Placement>,
    sheet: Vec<Placement>,
    covers: Vec<Rect>,
}

/// What loading a picture came to.
enum Outcome {
    Picture(DynamicImage),
    /// The source says it has none, or what it gave isn't a picture.
    None,
    /// It couldn't be had now: try again later.
    Failed,
}

type Loaded = (String, Outcome);

/// Sends a load's outcome, or `Failed` when the load ended without one (it panicked), so its
/// picture never stays on its way.
struct Report {
    tx: mpsc::UnboundedSender<Loaded>,
    key: Option<String>,
}

impl Report {
    fn send(mut self, outcome: Outcome) {
        if let Some(key) = self.key.take() {
            let _ = self.tx.send((key, outcome));
        }
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            let _ = self.tx.send((key, Outcome::Failed));
        }
    }
}

pub(crate) struct Pictures {
    support: Support,
    /// The terminal's cell size, while it draws kitty pictures.
    cell: Option<CellSize>,
    store: PictureStore,
    /// One request at a time to each source, two in all.
    limits: SourceLimits,
    wago_key: Option<String>,
    flavor: GameFlavor,
    state: RefCell<State>,
    frame: RefCell<FrameQueue>,
    frame_size: Cell<Option<(u16, u16)>>,
    tx: mpsc::UnboundedSender<Loaded>,
    rx: RefCell<mpsc::UnboundedReceiver<Loaded>>,
}

impl Pictures {
    pub(crate) fn new(cache_dir: &std::path::Path) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            support: Support::Unknown,
            cell: None,
            store: PictureStore::new(cache_dir),
            limits: SourceLimits::new(2, 1, 1, 1, 1),
            wago_key: None,
            flavor: GameFlavor::Retail,
            state: RefCell::new(State::default()),
            frame: RefCell::new(FrameQueue::default()),
            frame_size: Cell::new(None),
            tx,
            rx: RefCell::new(rx),
        }
    }

    /// Asks the terminal whether it draws kitty pictures and how big its cells are. Call once
    /// the terminal is in the alternate screen, before anything reads its keys.
    pub(crate) fn detect(&mut self, env: impl Fn(&str) -> Option<String>) {
        if in_multiplexer(&env) {
            self.support = Support::Multiplexer;
            return;
        }
        match kitty::query(&env) {
            Some(cell) => {
                self.cell = Some(cell);
                self.support = Support::Kitty;
            }
            None => self.support = Support::NoGraphics,
        }
    }

    /// Leaves the terminal unasked: pictures are off, so nothing is sent to it or read back.
    /// What its environment alone tells still counts, so Settings never says pictures come
    /// on next start where they can't.
    pub(crate) fn skip_detect(&mut self, env: impl Fn(&str) -> Option<String>) {
        self.support = if in_multiplexer(&env) {
            Support::Multiplexer
        } else if !kitty::may_draw(&env) {
            Support::NoGraphics
        } else {
            Support::NotAsked
        };
    }

    #[cfg(test)]
    pub(crate) fn assume_kitty(&mut self) {
        self.cell = Some(CellSize::GUESS);
        self.support = Support::Kitty;
    }

    /// As if `key`'s picture were on its way.
    #[cfg(test)]
    pub(crate) fn assume_loading(&self, key: &str) {
        self.state.borrow_mut().loading.insert(key.to_string());
    }

    /// As if `id`'s picture had arrived: a small gray square.
    #[cfg(test)]
    pub(crate) fn assume_ready(&self, id: &PictureId) {
        let key = id.key().expect("a picture's key");
        let image = DynamicImage::new_rgba8(16, 16);
        self.state.borrow_mut().ready.insert(key, Arc::new(image));
    }

    /// The Wago.io key and game the pictures are asked for.
    #[cfg(test)]
    pub(crate) fn source(&self) -> (Option<&str>, GameFlavor) {
        (self.wago_key.as_deref(), self.flavor)
    }

    pub(crate) fn store(&self) -> &PictureStore {
        &self.store
    }

    pub(crate) fn support(&self) -> Support {
        self.support
    }

    /// The Wago.io key and game the pictures are asked for.
    /// Wago.io pictures that couldn't be had are asked again at once when either changes: a
    /// key typed in just now is used right away.
    pub(crate) fn set_source(&mut self, wago_key: Option<String>, flavor: GameFlavor) {
        if self.wago_key != wago_key || self.flavor != flavor {
            // Wago.io keys start "wago-" (`picture_key`).
            self.state
                .borrow_mut()
                .failed
                .retain(|key, _| !key.starts_with("wago-"));
        }
        self.wago_key = wago_key;
        self.flavor = flavor;
    }

    /// Takes the pictures that arrived and starts a new frame of `size`.
    pub(crate) fn begin_frame(&self, size: (u16, u16)) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        state.frames += 1;
        while let Ok((key, outcome)) = self.rx.borrow_mut().try_recv() {
            state.loading.remove(&key);
            match outcome {
                Outcome::Picture(image) => {
                    state.drawn.insert(key.clone(), state.frames);
                    state.ready.insert(key, Arc::new(image));
                }
                Outcome::None => {
                    state.missing.insert(key);
                }
                Outcome::Failed => {
                    state.failed.insert(key, Instant::now());
                }
            }
        }
        if state.ready.len() > MAX_READY {
            let mut by_age: Vec<(u64, String)> = state
                .drawn
                .iter()
                .map(|(key, frame)| (*frame, key.clone()))
                .collect();
            by_age.sort();
            for (_, key) in by_age.into_iter().take(state.ready.len() - MAX_READY / 2) {
                state.ready.remove(&key);
                state.drawn.remove(&key);
                state.protocols.retain(|(drawn, _, _), _| *drawn != key);
            }
        }
        // After a resize the terminal may have let go of what it kept, so pictures go again.
        if self.frame_size.replace(Some(size)) != Some(size)
            || state.protocols.len() > MAX_PROTOCOLS
        {
            state.protocols.clear();
        }
        *self.frame.borrow_mut() = FrameQueue::default();
    }

    /// Whether a picture is on its way, so the screen keeps drawing until it lands.
    pub(crate) fn loading(&self) -> bool {
        !self.state.borrow().loading.is_empty()
    }

    /// Draws `id`'s picture in `area` of the screen at the end of the frame, or its box now.
    pub(crate) fn place(
        &self,
        id: &PictureId,
        name: &str,
        area: Rect,
        buffer: &mut Buffer,
        roles: &ColorRoles,
        size: PictureSize,
    ) {
        if let Some(placement) = self.prepare(id, name, area, buffer, roles, size) {
            self.frame.borrow_mut().placed.push(placement);
        }
    }

    /// The same as `place`, for a sheet drawn off screen first: `area` is on the sheet's
    /// canvas, and the sheet places what shows (`take_sheet` and `place_from_sheet`).
    pub(crate) fn place_in_sheet(
        &self,
        id: &PictureId,
        name: &str,
        area: Rect,
        canvas: &mut Buffer,
        roles: &ColorRoles,
        size: PictureSize,
    ) {
        if let Some(placement) = self.prepare(id, name, area, canvas, roles, size) {
            self.frame.borrow_mut().sheet.push(placement);
        }
    }

    pub(super) fn take_sheet(&self) -> Vec<Placement> {
        std::mem::take(&mut self.frame.borrow_mut().sheet)
    }

    /// Places a sheet picture whose canvas area showed at `screen`. Only a whole picture is
    /// placed; part of one shows its box.
    pub(super) fn place_from_sheet(
        &self,
        placement: Placement,
        screen: Rect,
        whole: bool,
        buffer: &mut Buffer,
        roles: &ColorRoles,
    ) {
        if whole {
            let covers_before = self.frame.borrow().covers.len();
            self.frame.borrow_mut().placed.push(Placement {
                area: screen,
                covers_before,
                ..placement
            });
        } else {
            blank(screen, buffer);
            draw_box(
                &placement.name,
                screen,
                buffer,
                roles,
                placement.size,
                false,
            );
        }
    }

    /// Notes that a sheet or question covers `area`: pictures queued before it don't show.
    pub(crate) fn cover(&self, area: Rect) {
        self.frame.borrow_mut().covers.push(area);
    }

    /// Places the frame's pictures that nothing covers; covered ones show their box.
    pub(crate) fn finish_frame(&self, buffer: &mut Buffer, roles: &ColorRoles) {
        let frame = std::mem::take(&mut *self.frame.borrow_mut());
        let Some(cell) = self.cell else {
            return;
        };
        self.place_frame(frame, cell, buffer, roles);
        // Held cells nothing placed (a sheet's picture cut by its edge) are blanks.
        blank(buffer.area, buffer);
    }

    fn place_frame(
        &self,
        frame: FrameQueue,
        cell: CellSize,
        buffer: &mut Buffer,
        roles: &ColorRoles,
    ) {
        let mut state = self.state.borrow_mut();
        // Last queued first: what was drawn last is on top and takes its held cells, so a
        // picture drawn over another's place (full-screen Details over the list's pictures)
        // isn't taken by the one under it.
        for placement in frame.placed.into_iter().rev() {
            let area = placement.area.intersection(buffer.area);
            let covered = frame.covers[placement.covers_before..]
                .iter()
                .any(|cover| cover.intersects(area));
            let mut whole = true;
            for y in area.top()..area.bottom() {
                for x in area.left()..area.right() {
                    let cell = &mut buffer[(x, y)];
                    if cell.symbol() == HOLD {
                        cell.set_symbol(" ");
                    } else {
                        whole = false;
                    }
                }
            }
            if !whole || area != placement.area {
                continue;
            }
            // Under a sheet or a question: its box, dimmed with the rest.
            if covered {
                draw_box(&placement.name, area, buffer, roles, placement.size, false);
                super::sheet::dim_area(buffer, area, *roles);
                continue;
            }
            let Some(image) = state.ready.get(&placement.key).cloned() else {
                continue;
            };
            let protocol_key = (placement.key.clone(), area.width, area.height);
            let picture = state
                .protocols
                .entry(protocol_key)
                .or_insert_with(|| kitty::Picture::new(&image, (area.width, area.height), cell));
            let (width, height) = picture.cells();
            let (width, height) = (width.min(area.width), height.min(area.height));
            let at = Rect::new(
                area.x + (area.width - width) / 2,
                area.y + (area.height - height) / 2,
                width,
                height,
            );
            picture.render(at, buffer);
        }
    }

    /// Holds `area` and queues the picture when it is here, else draws the box and starts
    /// loading it.
    fn prepare(
        &self,
        id: &PictureId,
        name: &str,
        area: Rect,
        buffer: &mut Buffer,
        roles: &ColorRoles,
        size: PictureSize,
    ) -> Option<Placement> {
        // Only what is on the buffer: a window narrower than the list's gutter has no room.
        let area = area.intersection(buffer.area);
        if area.width == 0 || area.height == 0 || self.support != Support::Kitty {
            return None;
        }
        let Some(key) = id.key() else {
            draw_box(name, area, buffer, roles, size, false);
            return None;
        };
        let mut state = self.state.borrow_mut();
        if state.ready.contains_key(&key) {
            let frame = state.frames;
            state.drawn.insert(key.clone(), frame);
            for y in area.top()..area.bottom() {
                for x in area.left()..area.right() {
                    if let Some(cell) = buffer.cell_mut((x, y)) {
                        cell.set_symbol(HOLD);
                    }
                }
            }
            return Some(Placement {
                area,
                key,
                name: name.to_string(),
                size,
                covers_before: self.frame.borrow().covers.len(),
            });
        }
        if state
            .failed
            .get(&key)
            .is_some_and(|at| at.elapsed() >= RETRY_AFTER)
        {
            state.failed.remove(&key);
        }
        let missing = state.missing.contains(&key) || state.failed.contains_key(&key);
        if !missing && state.loading.insert(key.clone()) {
            self.start(key, id.clone());
        }
        draw_box(name, area, buffer, roles, size, !missing);
        None
    }

    fn start(&self, key: String, id: PictureId) {
        let tx = self.tx.clone();
        let store = self.store.clone();
        let limits = self.limits.clone();
        let wago_key = self.wago_key.clone();
        let flavor = self.flavor;
        // Outside a runtime (some tests) nothing loads, and the box stays.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let report = Report {
            tx,
            key: Some(key.clone()),
        };
        runtime.spawn(async move {
            let outcome = load(&key, &id, &store, &limits, wago_key.as_deref(), flavor).await;
            report.send(outcome);
        });
    }
}

/// Blanks the held cells in `area`.
fn blank(area: Rect, buffer: &mut Buffer) {
    let area = area.intersection(buffer.area);
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &mut buffer[(x, y)];
            if cell.symbol() == HOLD {
                cell.set_symbol(" ");
            }
        }
    }
}

/// Whether LemonUp runs inside tmux or screen.
fn in_multiplexer(env: &impl Fn(&str) -> Option<String>) -> bool {
    env("TMUX").is_some_and(|value| !value.is_empty())
        || env("STY").is_some_and(|value| !value.is_empty())
        || env("TERM").is_some_and(|term| term.starts_with("tmux") || term.starts_with("screen"))
        || env("TERM_PROGRAM").is_some_and(|program| program == "tmux")
}

/// The box drawn where an addon has no picture: its initials in a rounded box, or for a row
/// just the initials, in a color that stays the same for the addon. Dim while the picture is
/// on its way.
fn draw_box(
    name: &str,
    area: Rect,
    buffer: &mut Buffer,
    roles: &ColorRoles,
    size: PictureSize,
    loading: bool,
) {
    let letters = initials(name);
    match size {
        PictureSize::Row => {
            let palette = [roles.lemon, roles.amber, roles.green, roles.blue];
            // The same color for a name in every run and every build.
            let hash = name.bytes().fold(0u32, |hash, byte| {
                hash.wrapping_mul(31).wrapping_add(byte.into())
            });
            let color = if loading {
                roles.dim
            } else {
                palette[hash as usize % palette.len()]
            };
            buffer.set_stringn(
                area.x,
                area.y,
                &letters,
                usize::from(area.width),
                Style::default().fg(color),
            );
        }
        PictureSize::Large => {
            // Square-ish in the middle of the area, not a wall of lines.
            let width = area.width.min(area.height.saturating_mul(2) + 2);
            let boxed = Rect::new(
                area.x + (area.width - width) / 2,
                area.y,
                width,
                area.height,
            );
            if boxed.width >= 4 && boxed.height >= 3 {
                Block::bordered()
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(roles.border))
                    .render(boxed, buffer);
            }
            let width = u16::try_from(Line::from(letters.as_str()).width()).unwrap_or(u16::MAX);
            let width = width.min(boxed.width);
            let x = boxed.x + (boxed.width - width) / 2;
            let y = boxed.y + boxed.height.saturating_sub(1) / 2;
            let style = if loading {
                Style::default().fg(roles.dim)
            } else {
                roles.muted
            };
            buffer.set_stringn(x, y, &letters, usize::from(width), style);
        }
    }
}

/// The picture of `id`: kept on disk, else asked of its source and downloaded. A picture
/// kept from before stays when its source can't be read now: only an answer that says there
/// is none takes it away.
async fn load(
    key: &str,
    id: &PictureId,
    store: &PictureStore,
    limits: &SourceLimits,
    wago_key: Option<&str>,
    flavor: GameFlavor,
) -> Outcome {
    if *id == PictureId::Sample {
        return decode(SAMPLE_PNG).map_or(Outcome::None, Outcome::Picture);
    }
    let kept = store.read(key, SystemTime::now());
    let old = match kept {
        Kept::Picture { bytes, stale } => {
            let image = decode(&bytes).map(smaller);
            match image {
                Some(image) if !stale => return Outcome::Picture(image),
                image => image,
            }
        }
        Kept::Missing => return Outcome::None,
        Kept::Nothing => None,
    };
    let source = id.source();
    let address = match find_address(id, store, limits, wago_key, flavor).await {
        Ok(address) => address,
        Err(error) => {
            // A source that asked LemonUp to slow down is left alone for the rest of the run.
            limits.note(source, &error);
            tracing::debug!(%key, %error, "couldn't look up an addon picture");
            return old.map_or(Outcome::Failed, Outcome::Picture);
        }
    };
    let Some(address) = address else {
        if let Err(error) = store.write_missing(key) {
            tracing::debug!(%key, %error, "couldn't note a missing addon picture");
        }
        return Outcome::None;
    };
    match download(&address, source, limits).await {
        Ok(Some((image, png))) => {
            if let Err(error) = store.write_picture(key, &png) {
                tracing::debug!(%key, %error, "couldn't keep an addon picture");
            }
            Outcome::Picture(image)
        }
        Ok(None) => old.map_or(Outcome::None, Outcome::Picture),
        Err(error) => {
            limits.note(source, &error);
            tracing::debug!(%key, %error, "couldn't download an addon picture");
            old.map_or(Outcome::Failed, Outcome::Picture)
        }
    }
}

/// `image`, no bigger than LemonUp keeps pictures.
fn smaller(image: DynamicImage) -> DynamicImage {
    if image.width() > KEPT_PIXELS || image.height() > KEPT_PIXELS {
        image.thumbnail(KEPT_PIXELS, KEPT_PIXELS)
    } else {
        image
    }
}

/// A turn to ask `source`, once no other picture request to it runs. Refused when the
/// source asked LemonUp to slow down, also while this one waited for its turn.
async fn turn(
    limits: &SourceLimits,
    source: SourceKind,
) -> Result<crate::source_limits::SourcePermit, SourceError> {
    if let Some(error) = limits.skip(source) {
        return Err(error);
    }
    let permit = limits.acquire(source).await;
    match limits.skip(source) {
        Some(error) => Err(error),
        None => Ok(permit),
    }
}

/// The address of `id`'s picture, `None` when its source says it has none.
async fn find_address(
    id: &PictureId,
    store: &PictureStore,
    limits: &SourceLimits,
    wago_key: Option<&str>,
    flavor: GameFlavor,
) -> Result<Option<String>, SourceError> {
    let source = id.source();
    if let Some(error) = limits.skip(source) {
        return Err(error);
    }
    match id {
        PictureId::Sample | PictureId::None => Ok(None),
        PictureId::GitHub(owner) => Ok(Some(format!("https://github.com/{owner}.png?size=256"))),
        PictureId::Wago(id) => {
            if let Some(known) = crate::wago::known_picture(id) {
                return Ok(known);
            }
            let Some(api_key) = wago_key else {
                return Err(SourceError::from("no Wago.io key".to_string()));
            };
            let _turn = turn(limits, source).await?;
            crate::wago::fetch_picture(id, api_key, flavor).await
        }
        PictureId::Tukui(slug) => {
            let feed = TUKUI_FEED
                .get_or_try_init(|| async {
                    let _turn = turn(limits, source).await?;
                    let feed = get_bytes(crate::tukui::API_URL, source, MAX_LIST_BYTES).await?;
                    // Read now, so a feed that can't be read is asked again next time.
                    tukui_logo(&feed, "").map_err(SourceError::from)?;
                    Ok::<_, SourceError>(Arc::new(feed))
                })
                .await?;
            tukui_logo(feed, slug).map_err(SourceError::from)
        }
        PictureId::WowInterface(id) => {
            let pictures = wowi_list(store, limits).await?;
            Ok(pictures.get(id).cloned())
        }
    }
}

/// TukUI's addon list, asked once a run at most.
static TUKUI_FEED: OnceCell<Arc<Vec<u8>>> = OnceCell::const_new();

static WOWI_PICTURES: OnceCell<Arc<HashMap<String, String>>> = OnceCell::const_new();
/// When asking for WoWInterface's list last failed, so each of its addons doesn't download it
/// again.
static WOWI_FAILED: Mutex<Option<Instant>> = Mutex::new(None);

/// WoWInterface's pictures of every addon, from its v3 file list (the only list with
/// pictures), kept on disk for a day. Asked once a run at most. A list that can't be read is
/// neither kept nor used: it would say every addon lost its picture.
async fn wowi_list(
    store: &PictureStore,
    limits: &SourceLimits,
) -> Result<Arc<HashMap<String, String>>, SourceError> {
    WOWI_PICTURES
        .get_or_try_init(|| async {
            let file = store.file(WOWI_LIST_FILE);
            if fresh(&file, WOWI_LIST_KEEP, SystemTime::now()) {
                // A big list: read it off the screen's thread, as when it is downloaded.
                let kept = file.clone();
                let read = tokio::task::spawn_blocking(move || {
                    std::fs::read(&kept)
                        .ok()
                        .and_then(|bytes| wowi_pictures(&bytes).ok())
                })
                .await;
                if let Ok(Some(pictures)) = read {
                    return Ok(Arc::new(pictures));
                }
            }
            if WOWI_FAILED
                .lock()
                .ok()
                .and_then(|failed| *failed)
                .is_some_and(|at| at.elapsed() < RETRY_AFTER)
            {
                return Err(SourceError::from(
                    "WoWInterface's file list couldn't be had a moment ago".to_string(),
                ));
            }
            let source = SourceKind::WowInterface;
            let asked = async {
                let _turn = turn(limits, source).await?;
                let bytes = get_bytes(
                    crate::wowinterface::V3_FILE_LIST_URL,
                    source,
                    MAX_LIST_BYTES,
                )
                .await?;
                // A big list: read it off the screen's thread.
                tokio::task::spawn_blocking(move || {
                    wowi_pictures(&bytes).map(|pictures| (pictures, bytes))
                })
                .await
                .map_err(|error| SourceError::from(error.to_string()))?
                .map_err(SourceError::from)
            };
            match asked.await {
                Ok((pictures, bytes)) => {
                    if std::fs::create_dir_all(store.dir()).is_ok()
                        && let Err(error) = write_whole(&file, &bytes)
                    {
                        tracing::debug!(%error, "couldn't keep WoWInterface's file list");
                    }
                    Ok(Arc::new(pictures))
                }
                Err(error) => {
                    if let Ok(mut failed) = WOWI_FAILED.lock() {
                        *failed = Some(Instant::now());
                    }
                    Err(error)
                }
            }
        })
        .await
        .cloned()
}

/// The body of a GET to a source, through its pause, refused past `max` bytes.
async fn get_bytes(url: &str, source: SourceKind, max: usize) -> Result<Vec<u8>, SourceError> {
    crate::source_pause::guard(source)?;
    let client = picture_client()?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(SourceError::from_reqwest)?;
    let mut response = crate::http::ensure_success(response, source, SourceError::from_reqwest)?;
    let too_big = || SourceError::from(format!("{url} answered with more than {max} bytes"));
    if response
        .content_length()
        .is_some_and(|length| length > max as u64)
    {
        return Err(too_big());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(SourceError::from_reqwest)? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() > max {
            return Err(too_big());
        }
    }
    Ok(bytes)
}

/// Downloads the picture at `address` and makes it small enough to keep: the picture, and
/// the PNG to keep. `Ok(None)` when it isn't a picture LemonUp can read.
async fn download(
    address: &str,
    source: SourceKind,
    limits: &SourceLimits,
) -> Result<Option<(DynamicImage, Vec<u8>)>, SourceError> {
    if !address.starts_with("https://") {
        return Ok(None);
    }
    let _turn = turn(limits, source).await?;
    crate::source_pause::guard(source)?;
    let client = picture_client()?;
    let response = client
        .get(address)
        .send()
        .await
        .map_err(SourceError::from_reqwest)?;
    let mut response = crate::http::ensure_success(response, source, SourceError::from_reqwest)?;
    if response
        .content_length()
        .is_some_and(|length| length > MAX_DOWNLOAD_BYTES as u64)
    {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(SourceError::from_reqwest)? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() > MAX_DOWNLOAD_BYTES {
            return Ok(None);
        }
    }
    // Decoding and shrinking a big picture takes a while: off the screen's thread.
    let address = address.to_string();
    tokio::task::spawn_blocking(move || picture_from(&bytes, &address))
        .await
        .map_err(|error| SourceError::from(error.to_string()))?
        .map(Some)
}

/// A client for pictures and their lists: https only, redirects included, so a redirect to
/// plain http is an error and never followed.
fn picture_client() -> Result<reqwest::Client, SourceError> {
    crate::http::client_builder()
        .https_only(true)
        .build()
        .map_err(SourceError::from_reqwest)
}

/// The downloaded picture, made smaller, and the PNG LemonUp keeps of it. Bytes that aren't a
/// picture are an error, not "no picture": a captive portal's or a proxy's page says nothing
/// about the addon, so the picture is asked again later.
fn picture_from(bytes: &[u8], address: &str) -> Result<(DynamicImage, Vec<u8>), SourceError> {
    let unreadable = || SourceError::from(format!("{address} answered with no picture"));
    let image = smaller(decode(bytes).ok_or_else(unreadable)?);
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|_| unreadable())?;
    Ok((image, png))
}

/// A picture from PNG, JPEG, WebP or GIF bytes, within sane limits.
fn decode(bytes: &[u8]) -> Option<DynamicImage> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roles() -> ColorRoles {
        crate::theme::UiTheme::default().roles
    }

    #[test]
    fn linked_addons_find_their_picture_by_source() {
        assert_eq!(
            PictureId::for_linked(
                SourceKind::Wago,
                Some("https://addons.wago.io/addons/astralkeys")
            ),
            PictureId::Wago("astralkeys".to_string())
        );
        assert_eq!(
            PictureId::for_linked(
                SourceKind::WowInterface,
                Some("https://www.wowinterface.com/downloads/info8814-DeadlyBossMods.html")
            ),
            PictureId::WowInterface("8814".to_string())
        );
        assert_eq!(
            PictureId::for_linked(SourceKind::Tukui, Some("https://tukui.org/elvui")),
            PictureId::Tukui("elvui".to_string())
        );
        assert_eq!(
            PictureId::for_linked(
                SourceKind::GitHub,
                Some("https://github.com/WeakAuras/WeakAuras2")
            ),
            PictureId::GitHub("WeakAuras".to_string())
        );
        assert_eq!(
            PictureId::for_linked(SourceKind::Manual, Some("https://example.com")),
            PictureId::None
        );
        assert_eq!(
            PictureId::for_linked(SourceKind::Wago, None),
            PictureId::None
        );
    }

    #[tokio::test]
    async fn a_source_that_asked_to_slow_down_gets_no_more_picture_requests() {
        let limits = SourceLimits::new(2, 1, 1, 1, 1);
        // One request waits for its turn while another is running.
        let running = limits.acquire(SourceKind::Wago).await;
        let waiting = turn(&limits, SourceKind::Wago);
        // The running one is told to slow down, with no time to wait for.
        limits.note(
            SourceKind::Wago,
            &SourceError::slow_down("429 Too Many Requests", None),
        );
        drop(running);
        assert!(waiting.await.is_err());
        assert!(turn(&limits, SourceKind::Wago).await.is_err());
        // Other sources go on.
        assert!(turn(&limits, SourceKind::Tukui).await.is_ok());
    }

    #[tokio::test]
    async fn the_sample_picture_comes_with_lemonup() {
        let store = PictureStore::new(std::path::Path::new("/nonexistent"));
        let limits = SourceLimits::new(2, 1, 1, 1, 1);
        let id = PictureId::Sample;
        let key = id.key().expect("key");
        let outcome = load(&key, &id, &store, &limits, None, GameFlavor::Retail).await;
        assert!(matches!(outcome, Outcome::Picture(image) if image.width() > 0));
    }

    #[test]
    fn tmux_and_screen_have_no_pictures() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_string())
            }
        };
        assert!(in_multiplexer(&env(&[("TMUX", "/tmp/tmux-1/default,1,0")])));
        assert!(in_multiplexer(&env(&[("TERM", "screen-256color")])));
        assert!(in_multiplexer(&env(&[("TERM", "tmux-256color")])));
        assert!(in_multiplexer(&env(&[("STY", "1234.pts-0")])));
        assert!(!in_multiplexer(&env(&[("TERM", "xterm-ghostty")])));
        assert!(!in_multiplexer(&env(&[])));

        let mut pictures = Pictures::new(std::path::Path::new("/nonexistent"));
        pictures.detect(env(&[("TMUX", "/tmp/tmux-1/default,1,0")]));
        assert_eq!(pictures.support(), Support::Multiplexer);
        // Not asked because pictures are off: still known from the environment.
        pictures.skip_detect(env(&[("TMUX", "/tmp/tmux-1/default,1,0")]));
        assert_eq!(pictures.support(), Support::Multiplexer);
        pictures.skip_detect(env(&[("WEZTERM_EXECUTABLE", "/usr/bin/wezterm")]));
        assert_eq!(pictures.support(), Support::NoGraphics);
    }

    #[test]
    fn nothing_is_drawn_without_kitty() {
        let pictures = Pictures::new(std::path::Path::new("/nonexistent"));
        let mut buffer = Buffer::empty(Rect::new(0, 0, 10, 3));
        pictures.place(
            &PictureId::Wago("a".to_string()),
            "Deadly Boss Mods",
            Rect::new(0, 0, 2, 1),
            &mut buffer,
            &roles(),
            PictureSize::Row,
        );
        assert_eq!(buffer, Buffer::empty(Rect::new(0, 0, 10, 3)));
    }

    #[test]
    fn a_new_wago_key_asks_again_for_wago_pictures_that_couldnt_be_had() {
        let mut pictures = Pictures::new(std::path::Path::new("/nonexistent"));
        {
            let mut state = pictures.state.borrow_mut();
            state.failed.insert("wago-abc".to_string(), Instant::now());
            state
                .failed
                .insert("tukui-elvui".to_string(), Instant::now());
        }
        // The same key and game: nothing changes.
        pictures.set_source(None, GameFlavor::Retail);
        assert_eq!(pictures.state.borrow().failed.len(), 2);
        pictures.set_source(Some("typed".to_string()), GameFlavor::Retail);
        let failed = pictures.state.borrow().failed.clone();
        assert!(!failed.contains_key("wago-abc"));
        assert!(failed.contains_key("tukui-elvui"));
    }

    #[test]
    fn a_picture_past_the_screens_edge_draws_only_what_fits() {
        let mut pictures = Pictures::new(std::path::Path::new("/nonexistent"));
        pictures.assume_kitty();
        pictures.begin_frame((4, 1));
        let mut buffer = Buffer::empty(Rect::new(0, 0, 4, 1));
        // A window narrower than the list's gutter.
        let id = PictureId::None;
        pictures.place(
            &id,
            "ElvUI",
            Rect::new(5, 0, 2, 1),
            &mut buffer,
            &roles(),
            PictureSize::Row,
        );
        pictures.place(
            &id,
            "ElvUI",
            Rect::new(3, 0, 2, 1),
            &mut buffer,
            &roles(),
            PictureSize::Row,
        );
        assert_eq!(buffer[(3, 0)].symbol(), "E");
        // A large box partly or wholly off the screen, as Details in a tiny window.
        for area in [
            Rect::new(3, 0, 8, 6),
            Rect::new(9, 3, 8, 6),
            Rect::new(2, 0, 3, 3),
        ] {
            pictures.place(
                &id,
                "ElvUI",
                area,
                &mut buffer,
                &roles(),
                PictureSize::Large,
            );
        }
    }

    #[test]
    fn a_download_that_isnt_a_picture_is_an_error_not_no_picture() {
        let page = b"<html>Sign in to the hotel Wi-Fi</html>";
        assert!(picture_from(page, "https://example.com/a.png").is_err());
        let mut png = Vec::new();
        DynamicImage::new_rgba8(4, 4)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("png");
        let (image, kept) = picture_from(&png, "https://example.com/a.png").expect("a picture");
        assert_eq!((image.width(), image.height()), (4, 4));
        assert!(!kept.is_empty());
    }

    #[tokio::test]
    async fn pictures_are_never_asked_for_over_plain_http() {
        let client = picture_client().expect("client");
        // Refused before any connection, as a redirect to http is.
        let error = client
            .get("http://127.0.0.1:9/a.png")
            .send()
            .await
            .expect_err("refused");
        assert!(error.is_builder(), "{error:?}");
    }

    #[test]
    fn an_addon_without_a_picture_shows_its_initials() {
        let mut pictures = Pictures::new(std::path::Path::new("/nonexistent"));
        pictures.assume_kitty();
        pictures.begin_frame((20, 10));
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 10));
        pictures.place(
            &PictureId::None,
            "Deadly Boss Mods",
            Rect::new(0, 0, 2, 1),
            &mut buffer,
            &roles(),
            PictureSize::Row,
        );
        pictures.place(
            &PictureId::None,
            "Details",
            Rect::new(0, 2, 20, 6),
            &mut buffer,
            &roles(),
            PictureSize::Large,
        );
        pictures.finish_frame(&mut buffer, &roles());
        let row = |y: u16| -> String {
            (0..20)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect()
        };
        assert!(row(0).starts_with("DB"), "{}", row(0));
        // A rounded box, 14 wide in the middle, with the initials in its middle row.
        assert_eq!(row(2), "   ╭────────────╮   ");
        assert_eq!(row(4), "   │     De     │   ");
        assert_eq!(row(7), "   ╰────────────╯   ");
    }

    #[test]
    fn a_picture_that_couldnt_be_had_is_asked_for_again_later() {
        let mut pictures = Pictures::new(std::path::Path::new("/nonexistent"));
        pictures.assume_kitty();
        let id = PictureId::Tukui("elvui".to_string());
        let key = id.key().expect("key");
        let place = |pictures: &Pictures| {
            pictures.begin_frame((10, 2));
            let mut buffer = Buffer::empty(Rect::new(0, 0, 10, 2));
            let area = Rect::new(0, 0, 2, 1);
            pictures.place(&id, "ElvUI", area, &mut buffer, &roles(), PictureSize::Row);
        };
        place(&pictures);
        assert!(pictures.loading());
        // The load failed (no connection): its initials show, and it isn't asked again yet.
        pictures
            .tx
            .send((key.clone(), Outcome::Failed))
            .expect("send");
        place(&pictures);
        assert!(!pictures.loading());
        place(&pictures);
        assert!(!pictures.loading());
        // Once the wait is over it is asked for again, unlike a picture that isn't there.
        let past = Instant::now()
            .checked_sub(RETRY_AFTER)
            .expect("an instant in the past");
        pictures.state.borrow_mut().failed.insert(key.clone(), past);
        place(&pictures);
        assert!(pictures.loading());
        pictures.tx.send((key, Outcome::None)).expect("send");
        place(&pictures);
        assert!(!pictures.loading());
        pictures.state.borrow_mut().failed.clear();
        place(&pictures);
        assert!(!pictures.loading());
    }

    #[test]
    fn a_load_that_ends_without_an_answer_still_ends() {
        let pictures = Pictures::new(std::path::Path::new("/nonexistent"));
        pictures
            .state
            .borrow_mut()
            .loading
            .insert("tukui-elvui".to_string());
        // As when the load panics: its report is dropped unsent.
        drop(Report {
            tx: pictures.tx.clone(),
            key: Some("tukui-elvui".to_string()),
        });
        pictures.begin_frame((10, 2));
        assert!(!pictures.loading());
        assert!(pictures.state.borrow().failed.contains_key("tukui-elvui"));
    }

    #[test]
    fn pictures_drawn_longest_ago_leave_memory_first() {
        let pictures = Pictures::new(std::path::Path::new("/nonexistent"));
        {
            let mut state = pictures.state.borrow_mut();
            for index in 0..=MAX_READY {
                let key = format!("wago-{index}");
                state.drawn.insert(key.clone(), index as u64);
                state
                    .ready
                    .insert(key, Arc::new(DynamicImage::new_rgba8(1, 1)));
            }
        }
        pictures.begin_frame((10, 2));
        let state = pictures.state.borrow();
        assert_eq!(state.ready.len(), MAX_READY / 2);
        assert!(state.ready.contains_key(&format!("wago-{MAX_READY}")));
        assert!(!state.ready.contains_key("wago-0"));
    }

    #[test]
    fn wide_initials_stay_in_their_place() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 10, 1));
        buffer.set_string(3, 0, "Name", Style::default());
        draw_box(
            "漢字 アドオン",
            Rect::new(0, 0, 2, 1),
            &mut buffer,
            &roles(),
            PictureSize::Row,
            false,
        );
        assert_eq!(buffer[(0, 0)].symbol(), "漢");
        assert_eq!(buffer[(2, 0)].symbol(), " ");
        assert_eq!(buffer[(3, 0)].symbol(), "N");
    }

    #[test]
    fn a_ready_picture_is_sent_once_where_nothing_covers_it() {
        let mut pictures = Pictures::new(std::path::Path::new("/nonexistent"));
        pictures.assume_kitty();
        let key = PictureId::Tukui("elvui".to_string()).key().expect("key");
        pictures
            .state
            .borrow_mut()
            .ready
            .insert(key, Arc::new(DynamicImage::new_rgba8(16, 16)));
        let id = PictureId::Tukui("elvui".to_string());
        let draw = |covered: bool| {
            pictures.begin_frame((20, 4));
            let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 4));
            pictures.place(
                &id,
                "ElvUI",
                Rect::new(1, 1, 2, 1),
                &mut buffer,
                &roles(),
                PictureSize::Row,
            );
            if covered {
                pictures.cover(Rect::new(0, 0, 20, 4));
            }
            pictures.finish_frame(&mut buffer, &roles());
            buffer[(1, 1)].symbol().to_string()
        };
        // First the picture itself goes to the terminal, then only its place.
        let first = draw(false);
        assert!(first.contains("\u{1b}_G"), "{first:?}");
        let second = draw(false);
        assert!(second.contains('\u{10EEEE}') && !second.contains("\u{1b}_G"));
        // Under a sheet or a question the picture isn't placed: its initials show, dimmed.
        assert_eq!(draw(true), "E");
    }
}
