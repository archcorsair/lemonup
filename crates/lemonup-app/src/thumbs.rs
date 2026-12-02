//! PROTOTYPE, throwaway: addon thumbnails drawn with the terminal's graphics
//! protocol (kitty in Ghostty and Rex), to try where they sit and how the
//! placeholder looks. Not hardened and not tested on purpose; the chosen
//! design gets rebuilt properly.
//!
//! Switches (env vars, read once at start):
//! - `LEMONUP_THUMBS`: `off`, or a comma list of `details`, `preview`, `rows`
//!   (default: all three).
//! - `LEMONUP_THUMB_PLACEHOLDER`: `box` (an outlined box with the initials, default)
//!   or `tile` (initials on a color).
//! - `LEMONUP_THUMB_GITHUB`: `avatar` (owner's avatar, default) or `none`.
//! - `LEMONUP_THUMB_PROTOCOL`: force `kitty`, `sixel`, `iterm2` or `halfblocks`.
//! - `LEMONUP_THUMB_DETAILS_ROWS`: rows the Details image takes (default 6).
//! - `LEMONUP_THUMB_ICON_PAD`: clear pixels around a row's picture (default 2).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use image::DynamicImage;
use lemonup_core::{GameFlavor, SourceKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::Widget;
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::protocol::Protocol;
use ratatui_image::{FilterType, Image, Resize};
use tokio::sync::{OnceCell, mpsc};

use crate::source_error::SourceError;
use crate::theme::ColorRoles;

/// Where an addon's picture comes from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum ThumbId {
    /// Wago.io, with the address when a search or popular list gave it.
    Wago {
        id: String,
        url: Option<String>,
    },
    WowInterface {
        id: String,
    },
    Tukui {
        slug: String,
    },
    GitHub {
        owner: String,
    },
    /// No source with pictures (CurseForge, Not linked).
    None,
}

impl ThumbId {
    fn key(&self) -> Option<String> {
        match self {
            Self::Wago { id, .. } => Some(format!("wago-{id}")),
            Self::WowInterface { id } => Some(format!("wowi-{id}")),
            Self::Tukui { slug } => Some(format!("tukui-{slug}")),
            Self::GitHub { owner } => Some(format!("github-{owner}")),
            Self::None => None,
        }
    }

    /// The picture of a linked addon, from its source and page.
    pub(crate) fn for_linked(source: SourceKind, url: Option<&str>) -> Self {
        let Some(url) = url else {
            return Self::None;
        };
        match source {
            SourceKind::Wago => crate::wago::parse_wago_target(url)
                .map(|id| Self::Wago { id, url: None })
                .unwrap_or(Self::None),
            SourceKind::WowInterface => crate::wowinterface::parse_wowinterface_id_from_url(url)
                .map(|id| Self::WowInterface { id })
                .unwrap_or(Self::None),
            SourceKind::Tukui => crate::tukui::parse_tukui_target(url)
                .map(|slug| Self::Tukui { slug })
                .unwrap_or(Self::None),
            SourceKind::GitHub => url
                .trim_start_matches("https://github.com/")
                .split('/')
                .next()
                .filter(|owner| !owner.is_empty() && !owner.contains(':'))
                .map(|owner| Self::GitHub {
                    owner: owner.to_string(),
                })
                .unwrap_or(Self::None),
            SourceKind::Manual => Self::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlaceholderStyle {
    Tile,
    Box,
}

pub(crate) struct Thumbs {
    pub(crate) details: bool,
    pub(crate) preview: bool,
    pub(crate) rows: bool,
    pub(crate) details_rows: u16,
    /// Clear pixels kept around a row's picture, so pictures on rows next to
    /// each other don't touch (`LEMONUP_THUMB_ICON_PAD`, default 2).
    icon_pad: u32,
    placeholder: PlaceholderStyle,
    github_avatars: bool,
    forced_protocol: Option<ProtocolType>,
    picker: Option<Picker>,
    cache_dir: PathBuf,
    pub(crate) wago_key: Option<String>,
    pub(crate) flavor: GameFlavor,
    state: RefCell<State>,
    tx: mpsc::UnboundedSender<(String, Option<DynamicImage>)>,
    rx: RefCell<mpsc::UnboundedReceiver<(String, Option<DynamicImage>)>>,
}

#[derive(Default)]
struct State {
    loading: HashSet<String>,
    missing: HashSet<String>,
    ready: HashMap<String, Arc<DynamicImage>>,
    protocols: HashMap<(String, u16, u16), Protocol>,
}

impl Thumbs {
    pub(crate) fn from_env(cache_dir: PathBuf) -> Self {
        let places = std::env::var("LEMONUP_THUMBS")
            .unwrap_or_else(|_| "details,preview,rows".to_string())
            .to_ascii_lowercase();
        let off = places.trim() == "off";
        let has = |name: &str| !off && places.split(',').any(|part| part.trim() == name);
        let placeholder = match std::env::var("LEMONUP_THUMB_PLACEHOLDER").as_deref() {
            Ok("tile") => PlaceholderStyle::Tile,
            _ => PlaceholderStyle::Box,
        };
        let forced_protocol = match std::env::var("LEMONUP_THUMB_PROTOCOL").as_deref() {
            Ok("kitty") => Some(ProtocolType::Kitty),
            Ok("sixel") => Some(ProtocolType::Sixel),
            Ok("iterm2") => Some(ProtocolType::Iterm2),
            Ok("halfblocks") => Some(ProtocolType::Halfblocks),
            _ => None,
        };
        let details_rows = std::env::var("LEMONUP_THUMB_DETAILS_ROWS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(6);
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            details: has("details"),
            preview: has("preview"),
            rows: has("rows"),
            details_rows,
            icon_pad: std::env::var("LEMONUP_THUMB_ICON_PAD")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(2),
            placeholder,
            github_avatars: std::env::var("LEMONUP_THUMB_GITHUB").as_deref() != Ok("none"),
            forced_protocol,
            picker: None,
            cache_dir,
            wago_key: None,
            flavor: GameFlavor::Retail,
            state: RefCell::new(State::default()),
            tx,
            rx: RefCell::new(rx),
        }
    }

    pub(crate) fn any_place(&self) -> bool {
        self.details || self.preview || self.rows
    }

    /// Asks the terminal what it can draw. Call after entering the alternate
    /// screen and before reading events.
    pub(crate) fn detect(&mut self) {
        if !self.any_place() {
            return;
        }
        let mut picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
        if let Some(protocol) = self.forced_protocol {
            picker.set_protocol_type(protocol);
        }
        tracing::info!(protocol = ?picker.protocol_type(), font = ?picker.font_size(), "thumbnails");
        self.picker = Some(picker);
    }

    /// Takes the pictures that finished loading.
    pub(crate) fn drain(&self) {
        let mut rx = self.rx.borrow_mut();
        let mut state = self.state.borrow_mut();
        while let Ok((key, image)) = rx.try_recv() {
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
    }

    pub(crate) fn loading(&self) -> bool {
        !self.state.borrow().loading.is_empty()
    }

    fn graphics(&self) -> bool {
        self.picker
            .as_ref()
            .is_some_and(|picker| picker.protocol_type() != ProtocolType::Halfblocks)
    }

    /// Draws `id`'s picture fitted and centered in `area`, or the placeholder.
    /// `icon` is a list row's small picture: halfblocks can't draw one, so it
    /// is always the placeholder there.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render(
        &self,
        id: &ThumbId,
        name: &str,
        area: Rect,
        buffer: &mut Buffer,
        roles: &ColorRoles,
        icon: bool,
    ) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let id = match id {
            ThumbId::GitHub { .. } if !self.github_avatars => &ThumbId::None,
            other => other,
        };
        let key = id.key();
        let mut loading = false;
        if let (Some(key), Some(picker)) = (key.as_ref(), self.picker.as_ref())
            && (!icon || self.graphics())
        {
            let mut state = self.state.borrow_mut();
            if let Some(image) = state.ready.get(key).cloned() {
                let protocol_key = (key.clone(), area.width, area.height);
                if !state.protocols.contains_key(&protocol_key)
                    && let Ok(protocol) = picker.new_protocol(
                        if icon {
                            padded(&image, picker, area, self.icon_pad)
                        } else {
                            (*image).clone()
                        },
                        Size::new(area.width, area.height),
                        Resize::Scale(Some(FilterType::Triangle)),
                    )
                {
                    state.protocols.insert(protocol_key.clone(), protocol);
                }
                if let Some(protocol) = state.protocols.get(&protocol_key) {
                    let size = protocol.size();
                    let x = area.x + area.width.saturating_sub(size.width) / 2;
                    let y = area.y + area.height.saturating_sub(size.height) / 2;
                    let placed = Rect::new(
                        x,
                        y,
                        size.width.min(area.width),
                        size.height.min(area.height),
                    );
                    Image::new(protocol).render(placed, buffer);
                    return;
                }
            } else if state.loading.contains(key) {
                loading = true;
            } else if !state.missing.contains(key) {
                state.loading.insert(key.clone());
                loading = true;
                self.start(key.clone(), id.clone());
            }
        }
        self.placeholder(key.as_deref(), name, area, buffer, roles, loading);
    }

    fn start(&self, key: String, id: ThumbId) {
        let tx = self.tx.clone();
        let dir = self.cache_dir.join("thumbnails");
        let wago_key = self.wago_key.clone();
        let flavor = self.flavor;
        tokio::spawn(async move {
            let image = load(&key, &id, &dir, wago_key.as_deref(), flavor).await;
            let _ = tx.send((key, image));
        });
    }

    fn placeholder(
        &self,
        key: Option<&str>,
        name: &str,
        area: Rect,
        buffer: &mut Buffer,
        roles: &ColorRoles,
        loading: bool,
    ) {
        // A big box shows a square-ish tile in its middle, not a wall of color.
        let area = if area.height > 2 {
            let width = area.width.min(area.height * 2 + 2);
            Rect::new(
                area.x + (area.width - width) / 2,
                area.y,
                width,
                area.height,
            )
        } else {
            area
        };
        let initials = initials(name, area.width);
        let palette = [roles.lemon, roles.amber, roles.green, roles.blue];
        let mut hasher = DefaultHasher::new();
        key.unwrap_or(name).hash(&mut hasher);
        let color = if loading {
            roles.dim
        } else {
            palette[(hasher.finish() % palette.len() as u64) as usize]
        };
        let middle = area.y + area.height.saturating_sub(1) / 2;
        let text_x = area.x + area.width.saturating_sub(initials.chars().count() as u16) / 2;
        match self.placeholder {
            PlaceholderStyle::Tile => {
                let mut style = Style::default().bg(color).fg(roles.background);
                if color == Color::Reset {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                buffer.set_style(area, style);
                for y in area.top()..area.bottom() {
                    for x in area.left()..area.right() {
                        buffer[(x, y)].set_symbol(" ");
                    }
                }
                buffer.set_string(
                    text_x,
                    middle,
                    &initials,
                    style.add_modifier(Modifier::BOLD),
                );
            }
            PlaceholderStyle::Box => {
                let line = Style::default().fg(roles.border);
                if area.height >= 3 && area.width >= 4 {
                    ratatui::widgets::Block::bordered()
                        .border_type(ratatui::widgets::BorderType::Rounded)
                        .border_style(line)
                        .render(area, buffer);
                    buffer.set_string(text_x, middle, &initials, roles.muted);
                } else {
                    buffer.set_string(area.x, area.y, " ".repeat(area.width.into()), line);
                    buffer.set_string(text_x, middle, &initials, Style::default().fg(color));
                }
            }
        }
    }
}

/// `image` fitted inside `area`'s pixels less `pad` on every side, on a clear
/// canvas the size of `area`.
fn padded(image: &DynamicImage, picker: &Picker, area: Rect, pad: u32) -> DynamicImage {
    let font = picker.font_size();
    let width = u32::from(area.width) * u32::from(font.width);
    let height = u32::from(area.height) * u32::from(font.height);
    let inner_width = width.saturating_sub(pad * 2).max(1);
    let inner_height = height.saturating_sub(pad * 2).max(1);
    let fitted = image.resize(inner_width, inner_height, FilterType::Triangle);
    let mut canvas = DynamicImage::new_rgba8(width, height);
    image::imageops::overlay(
        &mut canvas,
        &fitted,
        i64::from((width - fitted.width()) / 2),
        i64::from((height - fitted.height()) / 2),
    );
    canvas
}

/// "DB" for Deadly Boss Mods, "EW" for ElvUI_WindTools, "WA" for WeakAuras,
/// "De" for Details. One letter in a one-cell box.
fn initials(name: &str, width: u16) -> String {
    let words: Vec<&str> = name
        .split(|letter: char| letter.is_whitespace() || letter == '_' || letter == '-')
        .filter(|word| word.chars().next().is_some_and(char::is_alphanumeric))
        .collect();
    let mut out = String::new();
    if words.len() >= 2 {
        for word in words.iter().take(2) {
            out.extend(
                word.chars()
                    .next()
                    .map(|letter| letter.to_ascii_uppercase()),
            );
        }
    } else if let Some(word) = words.first() {
        // CamelCase: WeakAuras gives WA.
        let capitals: Vec<char> = word.chars().filter(char::is_ascii_uppercase).collect();
        if capitals.len() >= 2 && !word.chars().nth(1).is_some_and(|c| c.is_ascii_uppercase()) {
            out.extend(capitals.iter().take(2));
        } else {
            let mut letters = word.chars();
            out.extend(letters.next().map(|letter| letter.to_ascii_uppercase()));
            out.extend(letters.next().map(|letter| letter.to_ascii_lowercase()));
        }
    }
    if out.is_empty() {
        out.push('?');
    }
    out.chars().take(usize::from(width.max(1))).collect()
}

const MISSING_FOR: Duration = Duration::from_secs(24 * 60 * 60);

fn fresh(path: &Path, within: Duration) -> bool {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age < within)
}

async fn load(
    key: &str,
    id: &ThumbId,
    dir: &Path,
    wago_key: Option<&str>,
    flavor: GameFlavor,
) -> Option<DynamicImage> {
    let _ = std::fs::create_dir_all(dir);
    let file = dir.join(format!("{key}.png"));
    let missing = dir.join(format!("{key}.none"));
    if let Ok(image) = image::open(&file) {
        return Some(image);
    }
    if fresh(&missing, MISSING_FOR) {
        return None;
    }
    let url = match resolve(id, dir, wago_key, flavor).await {
        Ok(url) => url,
        Err(error) => {
            // Couldn't ask: try again next launch, don't mark it missing.
            tracing::warn!(%key, %error, "thumbnail lookup failed");
            return None;
        }
    };
    let image = match url {
        Some(url) => download(&url).await,
        None => None,
    };
    match &image {
        Some(image) => {
            let _ = image.save(&file);
        }
        None => {
            let _ = std::fs::write(&missing, b"");
        }
    }
    image
}

async fn download(url: &str) -> Option<DynamicImage> {
    let client = crate::http::client_builder().build().ok()?;
    let response = client.get(url).send().await.ok()?.error_for_status().ok()?;
    let bytes = response.bytes().await.ok()?;
    let image = image::load_from_memory(&bytes).ok()?;
    // Big screenshots are cut down once; the terminal never needs more.
    Some(if image.width() > 640 || image.height() > 640 {
        image.thumbnail(640, 640)
    } else {
        image
    })
}

/// The picture's address, `None` when the source has none for the addon.
async fn resolve(
    id: &ThumbId,
    dir: &Path,
    wago_key: Option<&str>,
    flavor: GameFlavor,
) -> Result<Option<String>, SourceError> {
    match id {
        ThumbId::None => Ok(None),
        ThumbId::GitHub { owner } => Ok(Some(format!("https://github.com/{owner}.png?size=256"))),
        ThumbId::Wago { url: Some(url), .. } => Ok(Some(url.clone())),
        ThumbId::Wago { id, url: None } => {
            let Some(api_key) = wago_key else {
                return Ok(None);
            };
            crate::source_pause::guard(SourceKind::Wago)?;
            let client = crate::http::client_builder()
                .build()
                .map_err(SourceError::from_reqwest)?;
            let response = client
                .get(crate::wago::addon_details_url(id, flavor))
                .bearer_auth(api_key)
                .header(reqwest::header::ACCEPT, "application/json")
                .send()
                .await
                .map_err(SourceError::from_reqwest)?;
            let response =
                crate::http::ensure_success(response, SourceKind::Wago, SourceError::from_reqwest)?;
            let value: serde_json::Value =
                response.json().await.map_err(SourceError::from_reqwest)?;
            let data = value.get("data").unwrap_or(&value);
            Ok(non_empty(data.get("thumbnail_image")))
        }
        ThumbId::Tukui { slug } => {
            crate::source_pause::guard(SourceKind::Tukui)?;
            let client = crate::http::client_builder()
                .build()
                .map_err(SourceError::from_reqwest)?;
            let response = client
                .get("https://api.tukui.org/v1/addons")
                .send()
                .await
                .map_err(SourceError::from_reqwest)?;
            let response = crate::http::ensure_success(
                response,
                SourceKind::Tukui,
                SourceError::from_reqwest,
            )?;
            let value: serde_json::Value =
                response.json().await.map_err(SourceError::from_reqwest)?;
            Ok(value.as_array().and_then(|addons| {
                addons
                    .iter()
                    .find(|addon| {
                        addon
                            .get("slug")
                            .and_then(|value| value.as_str())
                            .is_some_and(|value| value.eq_ignore_ascii_case(slug))
                    })
                    .and_then(|addon| non_empty(addon.get("logo_square_url")))
            }))
        }
        ThumbId::WowInterface { id } => {
            let images = wowi_images(dir).await?;
            Ok(images.get(id).cloned())
        }
    }
}

fn non_empty(value: Option<&serde_json::Value>) -> Option<String> {
    value
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

static WOWI_IMAGES: OnceCell<Arc<HashMap<String, String>>> = OnceCell::const_new();

/// WoWInterface's first screenshot of every addon, from its v3 file list (the
/// only list with pictures), kept on disk for a day.
async fn wowi_images(dir: &Path) -> Result<Arc<HashMap<String, String>>, SourceError> {
    WOWI_IMAGES
        .get_or_try_init(|| async {
            let file = dir.join("wowi-v3-filelist.json");
            let bytes = if fresh(&file, MISSING_FOR) {
                std::fs::read(&file).unwrap_or_default()
            } else {
                crate::source_pause::guard(SourceKind::WowInterface)?;
                let client = crate::http::client_builder()
                    .build()
                    .map_err(SourceError::from_reqwest)?;
                let response = client
                    .get("https://api.mmoui.com/v3/game/WOW/filelist.json")
                    .send()
                    .await
                    .map_err(SourceError::from_reqwest)?;
                let response = crate::http::ensure_success(
                    response,
                    SourceKind::WowInterface,
                    SourceError::from_reqwest,
                )?;
                let bytes = response.bytes().await.map_err(SourceError::from_reqwest)?;
                let _ = std::fs::write(&file, &bytes);
                bytes.to_vec()
            };
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
            let mut images = HashMap::new();
            for item in value.as_array().into_iter().flatten() {
                let id = match item.get("UID") {
                    Some(serde_json::Value::String(id)) => id.clone(),
                    Some(serde_json::Value::Number(id)) => id.to_string(),
                    _ => continue,
                };
                let first = |field: &str| {
                    item.get(field)
                        .and_then(|value| value.as_array())
                        .and_then(|list| list.first())
                        .and_then(|value| value.as_str())
                        .map(str::to_string)
                };
                if let Some(url) = first("UIIMGs").or_else(|| first("UIIMG_Thumbs")) {
                    images.insert(id, url);
                }
            }
            Ok(Arc::new(images))
        })
        .await
        .cloned()
}
