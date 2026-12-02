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
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;
use std::sync::Arc;
use std::time::SystemTime;

use image::DynamicImage;
use lemonup_core::pictures::{
    Kept, PictureStore, WOWI_LIST_FILE, WOWI_LIST_KEEP, fresh, initials, picture_key, tukui_logo,
    wowi_pictures, write_whole,
};
use lemonup_core::{GameFlavor, SourceKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Rect, Size};
use ratatui::style::Style;
use ratatui::widgets::{Block, BorderType, Widget};
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::protocol::Protocol;
use ratatui_image::{FilterType, Image, Resize};
use tokio::sync::{OnceCell, mpsc};

use crate::source_error::SourceError;
use crate::source_limits::SourceLimits;
use crate::theme::ColorRoles;

/// The Details picture's rows, when the sheet has room for them.
pub(super) const DETAILS_PICTURE_ROWS: u16 = 6;
/// The preview picture beside Install's preview text, in cells.
pub(super) const PREVIEW_PICTURE: (u16, u16) = (14, 6);
/// The columns a row's picture takes before the name, with its gap.
pub(super) const ROW_PICTURE_COLUMNS: u16 = 3;
/// Pictures are cut down to this many pixels across once, when downloaded.
const KEPT_PIXELS: u32 = 640;
/// A download bigger than this is no picture.
const MAX_DOWNLOAD_BYTES: usize = 8 * 1024 * 1024;
/// Drawn pictures kept for the terminal at once; past this they are made again.
const MAX_PROTOCOLS: usize = 256;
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
    /// A source without pictures (CurseForge), or an addon that isn't linked.
    None,
}

impl PictureId {
    fn key(&self) -> Option<String> {
        match self {
            Self::Wago(id) => picture_key("wago", id),
            Self::WowInterface(id) => picture_key("wowinterface", id),
            Self::Tukui(slug) => picture_key("tukui", slug),
            Self::GitHub(owner) => picture_key("github", owner),
            Self::None => None,
        }
    }

    fn source(&self) -> SourceKind {
        match self {
            Self::Wago(_) => SourceKind::Wago,
            Self::WowInterface(_) => SourceKind::WowInterface,
            Self::Tukui(_) => SourceKind::Tukui,
            Self::GitHub(_) => SourceKind::GitHub,
            Self::None => SourceKind::Manual,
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
    /// No picture: the source has none, or it couldn't be had this run.
    missing: HashSet<String>,
    ready: HashMap<String, Arc<DynamicImage>>,
    protocols: HashMap<(String, u16, u16), Protocol>,
}

#[derive(Default)]
struct FrameQueue {
    placed: Vec<Placement>,
    sheet: Vec<Placement>,
    covers: Vec<Rect>,
}

/// A picture that finished loading, or `None` when there is none.
type Loaded = (String, Option<DynamicImage>);

pub(crate) struct Pictures {
    support: Support,
    picker: Option<Picker>,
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
            picker: None,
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
        match Picker::from_query_stdio() {
            Ok(picker) if picker.protocol_type() == ProtocolType::Kitty => {
                self.picker = Some(picker);
                self.support = Support::Kitty;
            }
            _ => self.support = Support::NoGraphics,
        }
    }

    #[cfg(test)]
    pub(crate) fn assume_kitty(&mut self) {
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ProtocolType::Kitty);
        self.picker = Some(picker);
        self.support = Support::Kitty;
    }

    /// As if `id`'s picture had arrived: a small gray square.
    #[cfg(test)]
    pub(crate) fn assume_ready(&self, id: &PictureId) {
        let key = id.key().expect("a picture's key");
        let image = DynamicImage::new_rgba8(16, 16);
        self.state.borrow_mut().ready.insert(key, Arc::new(image));
    }

    pub(crate) fn support(&self) -> Support {
        self.support
    }

    /// The Wago.io key and game the pictures are asked for.
    pub(crate) fn set_source(&mut self, wago_key: Option<String>, flavor: GameFlavor) {
        self.wago_key = wago_key;
        self.flavor = flavor;
    }

    /// Takes the pictures that arrived and starts a new frame of `size`.
    pub(crate) fn begin_frame(&self, size: (u16, u16)) {
        let mut state = self.state.borrow_mut();
        while let Ok((key, image)) = self.rx.borrow_mut().try_recv() {
            state.loading.remove(&key);
            match image {
                Some(image) => {
                    state.ready.insert(key, Arc::new(image));
                }
                None => {
                    state.missing.insert(key);
                }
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
        let Some(picker) = self.picker.as_ref() else {
            return;
        };
        self.place_frame(frame, picker, buffer, roles);
        // Held cells nothing placed (a sheet's picture cut by its edge) are blanks.
        blank(buffer.area, buffer);
    }

    fn place_frame(
        &self,
        frame: FrameQueue,
        picker: &Picker,
        buffer: &mut Buffer,
        roles: &ColorRoles,
    ) {
        let mut state = self.state.borrow_mut();
        for placement in frame.placed {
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
            if !state.protocols.contains_key(&protocol_key) {
                match picker.new_protocol(
                    (*image).clone(),
                    Size::new(area.width, area.height),
                    Resize::Scale(Some(FilterType::Triangle)),
                ) {
                    Ok(protocol) => {
                        state.protocols.insert(protocol_key.clone(), protocol);
                    }
                    Err(error) => {
                        tracing::warn!(%error, "couldn't draw an addon picture");
                        draw_box(&placement.name, area, buffer, roles, placement.size, false);
                        continue;
                    }
                }
            }
            if let Some(protocol) = state.protocols.get(&protocol_key) {
                let drawn = protocol.size();
                let width = drawn.width.min(area.width);
                let height = drawn.height.min(area.height);
                let at = Rect::new(
                    area.x + (area.width - width) / 2,
                    area.y + (area.height - height) / 2,
                    width,
                    height,
                );
                Image::new(protocol).render(at, buffer);
            }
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
        if area.width == 0 || area.height == 0 || self.support != Support::Kitty {
            return None;
        }
        let Some(key) = id.key() else {
            draw_box(name, area, buffer, roles, size, false);
            return None;
        };
        let mut state = self.state.borrow_mut();
        if state.ready.contains_key(&key) {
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
        let missing = state.missing.contains(&key);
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
        runtime.spawn(async move {
            let image = load(&key, &id, &store, &limits, wago_key.as_deref(), flavor).await;
            let _ = tx.send((key, image));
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
            let mut hasher = DefaultHasher::new();
            name.hash(&mut hasher);
            let color = if loading {
                roles.dim
            } else {
                palette[(hasher.finish() % palette.len() as u64) as usize]
            };
            let letters: String = letters.chars().take(usize::from(area.width)).collect();
            buffer.set_string(area.x, area.y, &letters, Style::default().fg(color));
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
            let letters: String = letters.chars().take(usize::from(boxed.width)).collect();
            let x = boxed.x + boxed.width.saturating_sub(letters.chars().count() as u16) / 2;
            let y = boxed.y + boxed.height.saturating_sub(1) / 2;
            let style = if loading {
                Style::default().fg(roles.dim)
            } else {
                roles.muted
            };
            buffer.set_string(x, y, &letters, style);
        }
    }
}

/// The picture of `id`: kept on disk, else asked of its source and downloaded. `None` when
/// there is none, or it couldn't be had now.
async fn load(
    key: &str,
    id: &PictureId,
    store: &PictureStore,
    limits: &SourceLimits,
    wago_key: Option<&str>,
    flavor: GameFlavor,
) -> Option<DynamicImage> {
    let kept = store.read(key, SystemTime::now());
    let old = match kept {
        Kept::Picture { bytes, stale } => {
            let image = decode(&bytes);
            if !stale && image.is_some() {
                return image;
            }
            image
        }
        Kept::Missing => return None,
        Kept::Nothing => None,
    };
    let source = id.source();
    let address = match find_address(id, store, limits, wago_key, flavor).await {
        Ok(address) => address,
        Err(error) => {
            tracing::debug!(%key, %error, "couldn't look up an addon picture");
            return old;
        }
    };
    let Some(address) = address else {
        if let Err(error) = store.write_missing(key) {
            tracing::debug!(%key, %error, "couldn't note a missing addon picture");
        }
        return None;
    };
    match download(&address, source, limits).await {
        Some((image, png)) => {
            if let Err(error) = store.write_picture(key, &png) {
                tracing::debug!(%key, %error, "couldn't keep an addon picture");
            }
            Some(image)
        }
        None => old,
    }
}

/// The address of `id`'s picture, `None` when its source has none.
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
        PictureId::None => Ok(None),
        PictureId::GitHub(owner) => Ok(Some(format!("https://github.com/{owner}.png?size=256"))),
        PictureId::Wago(id) => {
            if let Some(known) = crate::wago::known_picture(id) {
                return Ok(known);
            }
            let Some(api_key) = wago_key else {
                return Err(SourceError::from("no Wago.io key".to_string()));
            };
            let _permit = limits.acquire(source).await;
            crate::wago::fetch_picture(id, api_key, flavor).await
        }
        PictureId::Tukui(slug) => {
            let _permit = limits.acquire(source).await;
            let feed = get_bytes(crate::tukui::API_URL, source).await?;
            Ok(tukui_logo(&feed, slug))
        }
        PictureId::WowInterface(id) => {
            let pictures = wowi_list(store, limits).await?;
            Ok(pictures.get(id).cloned())
        }
    }
}

static WOWI_PICTURES: OnceCell<Arc<HashMap<String, String>>> = OnceCell::const_new();

/// WoWInterface's pictures of every addon, from its v3 file list (the only list with
/// pictures), kept on disk for a day. Asked once a run at most.
async fn wowi_list(
    store: &PictureStore,
    limits: &SourceLimits,
) -> Result<Arc<HashMap<String, String>>, SourceError> {
    WOWI_PICTURES
        .get_or_try_init(|| async {
            let file = store.file(WOWI_LIST_FILE);
            let bytes = match std::fs::read(&file) {
                Ok(bytes) if fresh(&file, WOWI_LIST_KEEP, SystemTime::now()) => bytes,
                _ => {
                    let _permit = limits.acquire(SourceKind::WowInterface).await;
                    let bytes = get_bytes(
                        crate::wowinterface::V3_FILE_LIST_URL,
                        SourceKind::WowInterface,
                    )
                    .await?;
                    if std::fs::create_dir_all(store.dir()).is_ok()
                        && let Err(error) = write_whole(&file, &bytes)
                    {
                        tracing::debug!(%error, "couldn't keep WoWInterface's file list");
                    }
                    bytes
                }
            };
            Ok(Arc::new(wowi_pictures(&bytes)))
        })
        .await
        .cloned()
}

/// The body of a GET to a source, through its pause.
async fn get_bytes(url: &str, source: SourceKind) -> Result<Vec<u8>, SourceError> {
    crate::source_pause::guard(source)?;
    let client = crate::http::client_builder()
        .build()
        .map_err(SourceError::from_reqwest)?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(SourceError::from_reqwest)?;
    let response = crate::http::ensure_success(response, source, SourceError::from_reqwest)?;
    let bytes = response.bytes().await.map_err(SourceError::from_reqwest)?;
    Ok(bytes.to_vec())
}

/// Downloads the picture at `address` and makes it small enough to keep: the picture, and
/// the PNG to keep. `None` when it isn't a picture LemonUp can read.
async fn download(
    address: &str,
    source: SourceKind,
    limits: &SourceLimits,
) -> Option<(DynamicImage, Vec<u8>)> {
    if !address.starts_with("https://") {
        return None;
    }
    let _permit = limits.acquire(source).await;
    let client = crate::http::client_builder().build().ok()?;
    let mut response = client
        .get(address)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    if response
        .content_length()
        .is_some_and(|length| length > MAX_DOWNLOAD_BYTES as u64)
    {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() > MAX_DOWNLOAD_BYTES {
            return None;
        }
    }
    let image = decode(&bytes)?;
    let image = if image.width() > KEPT_PIXELS || image.height() > KEPT_PIXELS {
        image.thumbnail(KEPT_PIXELS, KEPT_PIXELS)
    } else {
        image
    };
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some((image, png))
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
