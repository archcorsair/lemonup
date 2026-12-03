use crate::update::PreparedUpdate;
use crate::update_targets::ReplaceNotLinked;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use clap::ValueEnum;
use lemonup_core::{
    AddonRecord, ConfigLoad, ConfigStore, GameFlavor, OwnedFolder, ScannedAddon, SourceKind,
    StateDatabase, scan_addons_dir,
};
use reqwest::{Client, Url};
use serde::Deserialize;
use tempfile::{Builder as TempDirBuilder, TempDir};
use time::OffsetDateTime;
use zip::ZipArchive;

use crate::archive::safe_entry_relative_path;
use crate::install_run::{Applied, InstalledPackage, PreparedInstall, ReplaceQuestion};
use crate::source_error::{SourceError, SourceErrorKind};

const API_BASE: &str = "https://addons.wago.io";
const EXTERNAL_PATH: &str = "/api/external";

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WagoStability {
    Stable,
    Beta,
    Alpha,
}

impl WagoStability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
            Self::Alpha => "alpha",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WagoInstallSummary {
    pub addon_id: String,
    pub addon_name: String,
    pub parent_folder: String,
    pub installed_folders: Vec<String>,
    pub stability: WagoStability,
    pub version: Option<String>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WagoSearchResult {
    pub(crate) id: String,
    pub(crate) display_name: String,
    pub(crate) summary: Option<String>,
    pub(crate) owner: Option<String>,
    pub(crate) authors: Vec<String>,
    pub(crate) website_url: Option<String>,
    pub(crate) download_count: Option<u64>,
    pub(crate) version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WagoInstallInspection {
    pub(crate) addon_id: String,
    pub(crate) addon_name: String,
    pub(crate) parent_folder: String,
    pub(crate) installed_folders: Vec<String>,
    pub(crate) stability: WagoStability,
    pub(crate) version: Option<String>,
    pub(crate) existing_folders: Vec<String>,
    pub(crate) tracked_parent: Option<String>,
}

impl WagoInstallInspection {
    pub(crate) fn requires_confirmation(&self) -> bool {
        self.tracked_parent.is_some() || !self.existing_folders.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WagoUpdateSummary {
    pub(crate) addon_id: String,
    pub(crate) addon_name: String,
    pub(crate) parent_folder: String,
    pub(crate) installed_folders: Vec<String>,
    pub(crate) stability: WagoStability,
    pub(crate) previous_version: Option<String>,
    pub(crate) remote_version: Option<String>,
    pub(crate) updated: bool,
    /// Not updated because the remote version is older than the installed one.
    pub(crate) remote_older: bool,
    pub(crate) dry_run: bool,
    /// "Not linked" folders the new package would replace that nobody agreed to. While this is
    /// not empty nothing was updated.
    pub(crate) not_linked: Vec<String>,
}

impl WagoUpdateSummary {
    fn finished(self) -> crate::update::FinishedUpdate {
        crate::update::FinishedUpdate {
            previous_version: self.previous_version,
            remote_version: self.remote_version,
            not_linked: self.not_linked,
            warning: None,
        }
    }

    pub(crate) fn outcome(self) -> crate::update::ProviderOutcome {
        crate::update::ProviderOutcome {
            updated: self.updated,
            remote_older: self.remote_older,
            finished: self.finished(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WagoRemoteVersion {
    pub(crate) source_url: Option<String>,
    pub(crate) version: Option<String>,
    /// The addon's name on Wago.io, as Wago gives it.
    pub(crate) name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct WagoRelease {
    label: Option<String>,
    download_link: Option<String>,
    link: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct WagoReleases {
    stable: Option<WagoRelease>,
    beta: Option<WagoRelease>,
    alpha: Option<WagoRelease>,
}

#[derive(Debug, Clone, Deserialize)]
struct WagoAddonSummaryRaw {
    id: String,
    display_name: String,
    #[serde(default)]
    summary: Option<String>,
    owner: Option<String>,
    authors: Option<Vec<String>>,
    website_url: Option<String>,
    download_count: Option<u64>,
    releases: Option<WagoReleases>,
    recent_release: Option<WagoReleases>,
    /// The addon's picture, when its author gave one: `None` when the answer left the field
    /// out, `Some(None)` when it said there is none.
    #[serde(default, deserialize_with = "present")]
    thumbnail_image: Option<Option<String>>,
}

/// A field that was in the answer, even as `null`.
fn present<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

/// What Wago.io said about addons' pictures this run, by addon id and by the slug in its
/// page link, lowercased: the picture's address, or `None` when it has none. Every answer
/// about an addon (search, popular list, details at a check) adds to it, so a picture needs
/// no request of its own once Wago.io has answered about the addon.
static PICTURES: Mutex<Option<HashMap<String, Option<String>>>> = Mutex::new(None);

/// The picture Wago.io gave addon `id_or_slug` this run: `Some(None)` when it said there is
/// none, `None` when it hasn't answered about the addon yet.
pub(crate) fn known_picture(id_or_slug: &str) -> Option<Option<String>> {
    PICTURES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()?
        .get(&id_or_slug.to_ascii_lowercase())
        .cloned()
}

fn note_picture(raw: &WagoAddonSummaryRaw) {
    // An answer without the field says nothing about the picture.
    let Some(picture) = &raw.thumbnail_image else {
        return;
    };
    let picture = picture
        .as_deref()
        .map(str::trim)
        .filter(|url| url.starts_with("https://"))
        .map(str::to_string);
    let slug = raw
        .website_url
        .as_deref()
        .and_then(|url| parse_wago_target(url).ok());
    let mut pictures = PICTURES.lock().unwrap_or_else(PoisonError::into_inner);
    let pictures = pictures.get_or_insert_with(HashMap::new);
    for name in std::iter::once(raw.id.as_str()).chain(slug.as_deref()) {
        pictures.insert(name.to_ascii_lowercase(), picture.clone());
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum WagoAddonDetailsResponse {
    Wrapped { data: WagoAddonSummaryRaw },
    Direct(WagoAddonSummaryRaw),
}

#[derive(Debug, Clone)]
struct WagoAddonSummary {
    id: String,
    display_name: String,
    summary: Option<String>,
    owner: Option<String>,
    authors: Vec<String>,
    website_url: Option<String>,
    download_count: Option<u64>,
    releases: WagoReleases,
}

#[derive(Debug, Clone, Deserialize)]
struct WagoSearchResponse {
    data: Vec<WagoAddonSummaryRaw>,
}

#[derive(Debug, Clone)]
struct ExtractedFolders {
    source_root: PathBuf,
    folders: Vec<String>,
}

#[derive(Debug, Clone)]
struct WagoResolvedRelease {
    addon: WagoAddonSummary,
    stability: WagoStability,
    download_url: Url,
    version: Option<String>,
}

impl WagoAddonSummary {
    fn from_response(response: WagoAddonDetailsResponse) -> Self {
        let raw = match response {
            WagoAddonDetailsResponse::Wrapped { data } => data,
            WagoAddonDetailsResponse::Direct(data) => data,
        };
        note_picture(&raw);

        Self {
            id: raw.id,
            // Kept as Wago.io sends it: the parent folder is chosen by it. Where it is shown,
            // it goes through `shown_source_name`.
            display_name: raw.display_name,
            // Wago.io sends summaries with HTML entities (`&amp;`); they are only shown.
            summary: raw
                .summary
                .map(|summary| lemonup_core::domain::decode_html_entities(&summary)),
            owner: raw.owner,
            authors: raw.authors.unwrap_or_default(),
            website_url: raw.website_url,
            download_count: raw.download_count,
            releases: raw.releases.or(raw.recent_release).unwrap_or_default(),
        }
    }

    fn release(&self, stability: WagoStability) -> Option<&WagoRelease> {
        match stability {
            WagoStability::Stable => self.releases.stable.as_ref(),
            WagoStability::Beta => self.releases.beta.as_ref(),
            WagoStability::Alpha => self.releases.alpha.as_ref(),
        }
    }

    fn best_available_stability(&self) -> Option<WagoStability> {
        if self.releases.stable.is_some() {
            Some(WagoStability::Stable)
        } else if self.releases.beta.is_some() {
            Some(WagoStability::Beta)
        } else if self.releases.alpha.is_some() {
            Some(WagoStability::Alpha)
        } else {
            None
        }
    }
}

impl From<WagoAddonSummary> for WagoSearchResult {
    fn from(value: WagoAddonSummary) -> Self {
        let version = value
            .release(WagoStability::Stable)
            .and_then(|release| release.label.clone());
        Self {
            id: value.id,
            display_name: lemonup_core::domain::shown_source_name(&value.display_name),
            summary: value.summary,
            owner: value.owner,
            authors: value.authors,
            website_url: value.website_url,
            download_count: value.download_count,
            version,
        }
    }
}

pub fn parse_wago_target(value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("Wago addon target cannot be empty".to_string());
    }

    if trimmed.len() > 200 {
        return Err("Wago addon target is too long".to_string());
    }

    if trimmed.contains("..") || trimmed.chars().any(|character| character.is_control()) {
        return Err("Wago addon target contains forbidden characters".to_string());
    }

    if let Ok(url) = Url::parse(&crate::http::with_https(trimmed, "wago.io")) {
        let Some(host) = url.host_str() else {
            return Err("Wago URL is missing a host".to_string());
        };
        if !crate::http::host_is(host, "wago.io") {
            return Err("Wago URL must point to wago.io".to_string());
        }

        let segments = url
            .path_segments()
            .map(|values| values.collect::<Vec<_>>())
            .unwrap_or_default();
        if segments.len() < 2 || segments[0] != "addons" {
            return Err("Wago URL must look like https://addons.wago.io/addons/<slug>".to_string());
        }

        let slug = segments[1].trim();
        if !is_valid_wago_slug(slug) {
            return Err("Wago URL contains an invalid addon slug".to_string());
        }
        return Ok(slug.to_string());
    }

    if !is_valid_wago_slug(trimmed) {
        return Err("Wago addon slug contains unsupported characters".to_string());
    }

    Ok(trimmed.to_string())
}

pub async fn install_wago_addon(
    state_database: &mut StateDatabase,
    addon_dir: &Path,
    target: &str,
    api_key: &str,
    preferred_stability: WagoStability,
    dry_run: bool,
) -> Result<WagoInstallSummary, String> {
    install_wago_addon_with_replace(
        state_database,
        addon_dir,
        target,
        api_key,
        preferred_stability,
        dry_run,
        &[],
    )
    .await
    .map_err(String::from)
}

pub(crate) async fn install_wago_addon_with_replace(
    state_database: &mut StateDatabase,
    addon_dir: &Path,
    target: &str,
    api_key: &str,
    preferred_stability: WagoStability,
    dry_run: bool,
    replace: &[String],
) -> Result<WagoInstallSummary, SourceError> {
    let addon_id = parse_wago_target(target)?;
    let client = build_wago_client()?;
    let flavor = GameFlavor::for_addons_dir(addon_dir);
    let resolved = resolve_wago_release(
        &client,
        &addon_id,
        api_key,
        flavor,
        Some(preferred_stability),
    )
    .await?;
    let bytes = download_wago_release_bytes(&client, &resolved.download_url, api_key).await?;

    install_downloaded_wago_addon(
        state_database,
        addon_dir,
        &resolved.addon,
        &bytes,
        resolved.stability,
        dry_run,
        replace,
    )
}

pub(crate) async fn search_wago_addons(
    query: &str,
    api_key: &str,
    flavor: GameFlavor,
) -> Result<Vec<WagoSearchResult>, SourceError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err("Wago search query cannot be empty".into());
    }

    let client = build_wago_client()?;
    let queries =
        lemonup_core::search_rank::source_queries(trimmed, &lemonup_core::search_rank::GAME_WORDS);
    let results = match queries.as_slice() {
        [only] => fetch_addon_search_results(&client, only, api_key, flavor).await?,
        [without, as_typed, ..] => {
            let (first, second) = tokio::join!(
                fetch_addon_search_results(&client, without, api_key, flavor),
                fetch_addon_search_results(&client, as_typed, api_key, flavor),
            );
            merge_search_results(first?, second?)
        }
        [] => Vec::new(),
    };
    Ok(results.into_iter().map(Into::into).collect())
}

/// `first` followed by the items of `second` whose id is not in `first`.
/// A repeated id keeps its first place. Ids are compared as written.
fn merge_search_results(
    first: Vec<WagoAddonSummary>,
    second: Vec<WagoAddonSummary>,
) -> Vec<WagoAddonSummary> {
    let mut seen = std::collections::HashSet::new();
    first
        .into_iter()
        .chain(second)
        .filter(|addon| seen.insert(addon.id.clone()))
        .collect()
}

/// How long Wago.io's popular list for a game is kept on disk before it is asked again.
pub(crate) const POPULAR_MAX_AGE: std::time::Duration =
    std::time::Duration::from_secs(24 * 60 * 60);

/// Where Wago.io's popular list for `flavor` is kept.
fn popular_cache_file(cache_dir: &Path, flavor: GameFlavor) -> PathBuf {
    cache_dir.join(format!("wago-popular-{}.json", wago_game_version(flavor)))
}

/// Wago.io's popular addons for `flavor`, in Wago's order, for Install's suggestions. A list
/// kept on disk less than [`POPULAR_MAX_AGE`] ago is used without asking Wago.io.
pub(crate) async fn popular_wago_addons(
    api_key: &str,
    flavor: GameFlavor,
    cache_dir: &Path,
) -> Result<Vec<WagoSearchResult>, SourceError> {
    load_popular(
        &popular_cache_file(cache_dir, flavor),
        std::time::SystemTime::now(),
        || download_popular(api_key, flavor),
    )
    .await
}

/// The popular list: the copy at `cache_file` when it is fresh and readable, else `download`'s,
/// kept on disk once it reads.
pub(crate) async fn load_popular<F, Fut>(
    cache_file: &Path,
    now: std::time::SystemTime,
    download: F,
) -> Result<Vec<WagoSearchResult>, SourceError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Vec<u8>, SourceError>>,
{
    if let Some(bytes) = crate::find::fresh_cache(cache_file, now, POPULAR_MAX_AGE)
        && let Ok(results) = parse_popular(&bytes)
        && !results.is_empty()
    {
        return Ok(results);
    }
    let bytes = download().await?;
    let results = parse_popular(&bytes)
        .map_err(|detail| SourceError::new(crate::source_error::SourceErrorKind::Other, detail))?;
    // An empty list is a bad answer, not a day of no suggestions.
    if results.is_empty() {
        return Err(SourceError::new(
            crate::source_error::SourceErrorKind::Other,
            "Wago.io sent an empty popular list",
        ));
    }
    if let Err(error) = crate::find::write_cache(cache_file, &bytes) {
        tracing::warn!(%error, "could not keep Wago.io's popular list");
    }
    Ok(results)
}

/// Reads Wago.io's popular list: the shape of a search answer, with or without `data`.
fn parse_popular(bytes: &[u8]) -> Result<Vec<WagoSearchResult>, String> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum PopularResponse {
        Wrapped { data: Vec<WagoAddonSummaryRaw> },
        Bare(Vec<WagoAddonSummaryRaw>),
    }
    let raw = match serde_json::from_slice::<PopularResponse>(bytes)
        .map_err(|error| format!("Wago.io sent a popular list LemonUp can't read: {error}"))?
    {
        PopularResponse::Wrapped { data } | PopularResponse::Bare(data) => data,
    };
    Ok(raw
        .into_iter()
        .map(|raw| WagoAddonSummary::from_response(WagoAddonDetailsResponse::Direct(raw)).into())
        .collect())
}

async fn download_popular(api_key: &str, flavor: GameFlavor) -> Result<Vec<u8>, SourceError> {
    crate::source_pause::guard(SourceKind::Wago)?;
    let client = build_wago_client()?;
    let url = format!(
        "{API_BASE}{EXTERNAL_PATH}/addons/popular?game_version={}",
        wago_game_version(flavor)
    );
    let response = client
        .get(url)
        .bearer_auth(api_key)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(SourceError::from_reqwest)?;
    crate::http::ensure_success(response, SourceKind::Wago, SourceError::from_reqwest)?
        .bytes()
        .await
        .map(|bytes| bytes.to_vec())
        .map_err(SourceError::from_reqwest)
}

pub(crate) async fn inspect_wago_install_target(
    state_database: &StateDatabase,
    addon_dir: &Path,
    target: &str,
    api_key: &str,
    preferred_stability: WagoStability,
) -> Result<WagoInstallInspection, SourceError> {
    let addon_id = parse_wago_target(target)?;
    let client = build_wago_client()?;
    let flavor = GameFlavor::for_addons_dir(addon_dir);
    let resolved = resolve_wago_release(
        &client,
        &addon_id,
        api_key,
        flavor,
        Some(preferred_stability),
    )
    .await?;
    let bytes = download_wago_release_bytes(&client, &resolved.download_url, api_key).await?;

    inspect_downloaded_wago_addon(
        state_database,
        addon_dir,
        &resolved.addon,
        &bytes,
        resolved.stability,
    )
}

pub(crate) async fn fetch_wago_remote_version(
    client: &Client,
    addon: &AddonRecord,
    api_key: &str,
) -> Result<WagoRemoteVersion, SourceError> {
    let target = addon
        .source_url
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("linked Wago addon '{}' has no source URL", addon.folder))?;
    let addon_id = parse_wago_target(target)?;
    let resolved = resolve_wago_release(client, &addon_id, api_key, addon.flavor, None).await?;

    Ok(WagoRemoteVersion {
        source_url: Some(
            resolved
                .addon
                .website_url
                .clone()
                .unwrap_or_else(|| format!("https://addons.wago.io/addons/{}", resolved.addon.id)),
        ),
        version: resolved.version,
        name: Some(resolved.addon.display_name),
    })
}

/// The network part of a Wago.io update: what Wago.io lists for the AddOns folder's
/// `flavor`, then the package unless nothing needs installing. Touches neither the database
/// nor the AddOns folder.
pub(crate) async fn prepare_wago_update(
    client: Client,
    tracked: AddonRecord,
    api_key: String,
    flavor: GameFlavor,
    force: bool,
    dry_run: bool,
) -> Result<PreparedUpdate, crate::source_error::SourceError> {
    if tracked.source != SourceKind::Wago {
        return Err(format!("addon '{}' is not linked to Wago", tracked.folder).into());
    }
    // No ownership gate: an addon without authoritative ownership (for example migrated from
    // v1) is updated like a fresh install, taking its folder set from the package; see
    // `crate::update_targets::plan_update_replacements`.

    let target = tracked
        .source_url
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("linked Wago addon '{}' has no source URL", tracked.folder))?;
    let addon_id = parse_wago_target(target)?;
    let resolved = resolve_wago_release(&client, &addon_id, &api_key, flavor, None).await?;
    let remote_version = resolved.version.clone();

    let remote_older = !force
        && crate::update::remote_is_older(tracked.version.as_deref(), remote_version.as_deref());
    if remote_older
        || (!force && versions_match(tracked.version.as_deref(), remote_version.as_deref()))
    {
        let source_url =
            Some(
                resolved.addon.website_url.clone().unwrap_or_else(|| {
                    format!("https://addons.wago.io/addons/{}", resolved.addon.id)
                }),
            );
        let summary = WagoUpdateSummary {
            addon_id: resolved.addon.id.clone(),
            addon_name: lemonup_core::domain::shown_source_name(&resolved.addon.display_name),
            parent_folder: tracked.folder.clone(),
            installed_folders: tracked
                .owned_folders
                .iter()
                .map(|owned| owned.name.clone())
                .chain(std::iter::once(tracked.folder.clone()))
                .collect(),
            stability: resolved.stability,
            previous_version: tracked.version.clone(),
            remote_version,
            updated: false,
            remote_older,
            dry_run,
            not_linked: Vec::new(),
        };
        return Ok(PreparedUpdate::Skipped {
            outcome: summary.outcome(),
            source_url,
            source_name: Some(resolved.addon.display_name),
        });
    }

    let bytes = download_wago_release_bytes(&client, &resolved.download_url, &api_key).await?;
    let (addon, stability) = (resolved.addon, resolved.stability);
    Ok(PreparedUpdate::downloaded(
        bytes,
        move |database, addon_dir, tracked, bytes, agree, dry_run| {
            update_downloaded_wago_addon(
                database, addon_dir, tracked, &addon, bytes, stability, agree, dry_run,
            )
            .map(WagoUpdateSummary::outcome)
        },
    ))
}

/// The network part of a Wago.io install: what Wago.io lists for the AddOns folder's `flavor`,
/// then the package. Touches neither the database nor the AddOns folder.
///
/// Applying it asks first when folders are in the way or the addon is installed already (a
/// reinstall), exactly as `inspect_wago_install_target` decides, and replaces only the
/// folders the person said yes to. Folders in the way that the yes did not name ask again.
pub(crate) async fn prepare_wago_install(
    client: Client,
    target: String,
    api_key: String,
    flavor: GameFlavor,
) -> Result<PreparedInstall, SourceError> {
    let addon_id = parse_wago_target(&target)?;
    let resolved = resolve_wago_release(
        &client,
        &addon_id,
        &api_key,
        flavor,
        Some(WagoStability::Stable),
    )
    .await?;
    let bytes = download_wago_release_bytes(&client, &resolved.download_url, &api_key).await?;
    Ok(PreparedInstall::new(
        bytes,
        wago_package_apply(resolved.addon, resolved.stability),
    ))
}

/// Applies a downloaded Wago.io package of `addon`, for [`prepare_wago_install`]. Its last
/// argument is the folders the person said yes to replacing, `None` when nobody was asked.
fn wago_package_apply(
    addon: WagoAddonSummary,
    stability: WagoStability,
) -> impl Fn(&mut StateDatabase, &Path, &[u8], Option<&[String]>) -> Result<Applied, SourceError>
+ Send
+ 'static {
    move |database, addon_dir, bytes, agreed| {
        let inspect = |database: &StateDatabase| {
            inspect_downloaded_wago_addon(database, addon_dir, &addon, bytes, stability)
        };
        let asks = |inspection: WagoInstallInspection| {
            Applied::Asks(ReplaceQuestion {
                name: inspection.addon_name,
                folders: inspection.existing_folders,
            })
        };
        if agreed.is_none() {
            let inspection = inspect(database)?;
            if inspection.requires_confirmation() {
                return Ok(asks(inspection));
            }
        }
        match install_downloaded_wago_addon(
            database,
            addon_dir,
            &addon,
            bytes,
            stability,
            false,
            agreed.unwrap_or_default(),
        ) {
            Ok(summary) => Ok(Applied::Installed(InstalledPackage {
                name: summary.addon_name,
                parent_folder: summary.parent_folder,
                folders: summary.installed_folders,
                warning: None,
            })),
            // The folders in the way are not the ones the yes named: asked again.
            Err(error) if error.kind == SourceErrorKind::FoldersInTheWay => {
                inspect(database).map(asks)
            }
            Err(error) => Err(error),
        }
    }
}

fn install_downloaded_wago_addon(
    state_database: &mut StateDatabase,
    addon_dir: &Path,
    addon: &WagoAddonSummary,
    archive_bytes: &[u8],
    stability: WagoStability,
    dry_run: bool,
    replace: &[String],
) -> Result<WagoInstallSummary, SourceError> {
    let temp_root = create_temp_work_dir("wago-install")?;
    let zip_path = temp_root.path().join("package.zip");
    let extract_root = temp_root.path().join("extract");
    (|| -> Result<WagoInstallSummary, SourceError> {
        fs::write(&zip_path, archive_bytes).map_err(|error| error.to_string())?;
        extract_zip_archive(&zip_path, &extract_root)?;

        let extracted = discover_extracted_folders(&extract_root)?;
        let parent_folder = determine_parent_folder(&extracted.folders, &addon.display_name)?;
        let scanned = scan_addons_dir(
            &extracted.source_root,
            GameFlavor::for_addons_dir(addon_dir),
        )
        .map_err(|error| error.to_string())?;
        let parent_metadata = scanned
            .iter()
            .find(|candidate| candidate.folder == parent_folder)
            .ok_or_else(|| {
                format!(
                    "installed Wago package for '{}' did not yield a scannable parent folder '{}'",
                    addon.display_name, parent_folder
                )
            })?;

        // Planned before a dry run returns as well, so it never says an install would work
        // that is then refused. This only reads the list and the AddOns folder.
        // Only folders on `replace` are taken over: moved aside and restored if anything
        // fails, exactly like an update. A linked addon's folders are never taken, except the
        // folders of this same Wago.io addon when it is installed again.
        let reinstalling = tracked_wago_parent(state_database, &addon.id)?;
        let replaced = crate::update_targets::plan_install_replacements(
            state_database,
            addon_dir,
            &extracted.folders,
            &parent_folder,
            replace,
            reinstalling.as_deref(),
        )?;
        if dry_run {
            return Ok(WagoInstallSummary {
                addon_id: addon.id.clone(),
                addon_name: lemonup_core::domain::shown_source_name(&addon.display_name),
                parent_folder,
                installed_folders: extracted.folders,
                stability,
                version: release_version(addon, stability),
                dry_run: true,
            });
        }
        let record =
            build_managed_wago_record(addon, parent_metadata, &extracted.folders, stability);
        // The user's TOC overrides go into the staged copies before anything live moves.
        let toc_overrides = crate::update_targets::stored_toc_overrides(state_database, &record)?;
        let swap = crate::update_targets::swap_with_toc_overrides(
            addon_dir,
            &extracted.source_root,
            &extracted.folders,
            &replaced,
            &toc_overrides,
        )?;

        if let Err(error) = state_database.record_managed_addon(&record) {
            return Err(swap.abort(error.to_string()).into());
        }
        swap.commit();

        Ok(WagoInstallSummary {
            addon_id: addon.id.clone(),
            addon_name: lemonup_core::domain::shown_source_name(&addon.display_name),
            parent_folder,
            installed_folders: extracted.folders,
            stability,
            version: release_version(addon, stability),
            dry_run: false,
        })
    })()
}

fn inspect_downloaded_wago_addon(
    state_database: &StateDatabase,
    addon_dir: &Path,
    addon: &WagoAddonSummary,
    archive_bytes: &[u8],
    stability: WagoStability,
) -> Result<WagoInstallInspection, SourceError> {
    let temp_root = create_temp_work_dir("wago-inspect")?;
    let zip_path = temp_root.path().join("package.zip");
    let extract_root = temp_root.path().join("extract");
    (|| -> Result<WagoInstallInspection, SourceError> {
        fs::write(&zip_path, archive_bytes).map_err(|error| error.to_string())?;
        extract_zip_archive(&zip_path, &extract_root)?;

        let extracted = discover_extracted_folders(&extract_root)?;
        let parent_folder = determine_parent_folder(&extracted.folders, &addon.display_name)?;
        let tracked_parent = tracked_wago_parent(state_database, &addon.id)?;
        let rows = state_database
            .list_addons()
            .map_err(|error| error.to_string())?;
        let clash = crate::update_targets::classify_install_folders(
            &rows,
            addon_dir,
            &extracted.folders,
            &parent_folder,
            tracked_parent.as_deref(),
        );
        if !clash.linked.is_empty() {
            // Never asked: a linked addon's folders are not LemonUp's to replace.
            return Err(crate::update_targets::linked_folders_error(clash));
        }
        let existing_folders = clash.replaceable;

        Ok(WagoInstallInspection {
            addon_id: addon.id.clone(),
            addon_name: lemonup_core::domain::shown_source_name(&addon.display_name),
            parent_folder,
            installed_folders: extracted.folders,
            stability,
            version: release_version(addon, stability),
            existing_folders,
            tracked_parent,
        })
    })()
}

#[allow(clippy::too_many_arguments)]
fn update_downloaded_wago_addon(
    state_database: &mut StateDatabase,
    addon_dir: &Path,
    tracked: &AddonRecord,
    addon: &WagoAddonSummary,
    archive_bytes: &[u8],
    stability: WagoStability,
    agree: ReplaceNotLinked<'_>,
    dry_run: bool,
) -> Result<WagoUpdateSummary, String> {
    let temp_root = create_temp_work_dir("wago-update")?;
    let zip_path = temp_root.path().join("package.zip");
    let extract_root = temp_root.path().join("extract");
    let previous_version = tracked.version.clone();
    (|| {
        fs::write(&zip_path, archive_bytes).map_err(|error| error.to_string())?;
        extract_zip_archive(&zip_path, &extract_root)?;

        let extracted = discover_extracted_folders(&extract_root)?;
        if !extracted
            .folders
            .iter()
            .any(|folder| folder == &tracked.folder)
        {
            return Err(format!(
                "Wago update for '{}' does not contain the linked parent folder '{}'",
                addon.display_name, tracked.folder
            ));
        }

        let scanned = scan_addons_dir(
            &extracted.source_root,
            GameFlavor::for_addons_dir(addon_dir),
        )
        .map_err(|error| error.to_string())?;
        let parent_metadata = scanned
            .iter()
            .find(|candidate| candidate.folder == tracked.folder)
            .ok_or_else(|| {
                format!(
                    "updated Wago package for '{}' did not yield a scannable linked parent folder '{}'",
                    addon.display_name, tracked.folder
                )
            })?;

        // Parent plus owned folders (authoritative ownership only) and any package folders
        // agreed to take over from manual rows; refuses folders of other tracked addons.
        let plan = crate::update_targets::plan_update_replacements(
            state_database,
            addon_dir,
            tracked,
            &extracted.folders,
            agree,
        )?;
        let managed_folders = plan.replaced;
        // A package that would replace "Not linked" folders nobody agreed to changes nothing.
        let held = !plan.not_linked.is_empty();

        if dry_run || held {
            return Ok(WagoUpdateSummary {
                addon_id: addon.id.clone(),
                addon_name: lemonup_core::domain::shown_source_name(&addon.display_name),
                parent_folder: tracked.folder.clone(),
                installed_folders: extracted.folders,
                stability,
                previous_version,
                remote_version: release_version(addon, stability),
                updated: !held,
                remote_older: false,
                dry_run,
                not_linked: plan.not_linked,
            });
        }

        let record =
            build_managed_wago_record(addon, parent_metadata, &extracted.folders, stability);
        // Stage, move aside and place by same-volume rename; any failure restores the old
        // folders before the error is returned.
        // The user's TOC overrides go into the staged copies before anything live moves.
        let toc_overrides = crate::update_targets::stored_toc_overrides(state_database, &record)?;
        let swap = crate::update_targets::swap_with_toc_overrides(
            addon_dir,
            &extracted.source_root,
            &extracted.folders,
            &managed_folders,
            &toc_overrides,
        )?;

        if let Err(error) = state_database.record_managed_addon(&record) {
            return Err(swap.abort(error.to_string()));
        }
        swap.commit();

        Ok(WagoUpdateSummary {
            addon_id: addon.id.clone(),
            addon_name: lemonup_core::domain::shown_source_name(&addon.display_name),
            parent_folder: tracked.folder.clone(),
            installed_folders: extracted.folders,
            stability,
            previous_version,
            remote_version: release_version(addon, stability),
            updated: true,
            remote_older: false,
            dry_run: false,
            not_linked: Vec::new(),
        })
    })()
}

fn build_managed_wago_record(
    addon: &WagoAddonSummary,
    parent_metadata: &ScannedAddon,
    installed_folders: &[String],
    stability: WagoStability,
) -> AddonRecord {
    let mut record = AddonRecord::new(
        parent_metadata.name.clone(),
        parent_metadata.folder.clone(),
        SourceKind::Wago,
    );
    record.kind = parent_metadata.kind;
    record.flavor = parent_metadata.flavor;
    record.version = release_version(addon, stability).or_else(|| parent_metadata.version.clone());
    record.author = addon
        .owner
        .clone()
        .or_else(|| addon.authors.first().cloned())
        .or_else(|| parent_metadata.author.clone());
    record.interface = parent_metadata.interface.clone();
    record.source_url = Some(
        addon
            .website_url
            .clone()
            .unwrap_or_else(|| format!("https://addons.wago.io/addons/{}", addon.id)),
    );
    record.required_deps = parent_metadata.required_deps.clone();
    record.optional_deps = parent_metadata.optional_deps.clone();
    record.embedded_libs = parent_metadata.embedded_libs.clone();
    record.remote_version = release_version(addon, stability);
    record.source_name = lemonup_core::domain::source_name(&addon.display_name);
    record.last_checked_at = Some(OffsetDateTime::now_utc());
    record.set_managed_owned_folders(
        installed_folders
            .iter()
            .filter(|folder| **folder != parent_metadata.folder)
            .cloned()
            .map(|name| OwnedFolder { name })
            .collect(),
    );
    record
}

fn release_version(addon: &WagoAddonSummary, stability: WagoStability) -> Option<String> {
    addon
        .release(stability)
        .and_then(|release| release.label.clone())
}

fn versions_match(installed: Option<&str>, remote: Option<&str>) -> bool {
    match (installed, remote) {
        (Some(left), Some(right)) => normalize_version(left) == normalize_version(right),
        _ => false,
    }
}

fn normalize_version(value: &str) -> String {
    let trimmed = value.trim();
    let trimmed = trimmed.trim_start_matches(|character: char| !character.is_ascii_alphanumeric());
    let normalized = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .filter(|rest| rest.chars().next().is_some_and(|ch| ch.is_ascii_digit()))
        .unwrap_or(trimmed);
    normalized.to_ascii_lowercase()
}

fn build_wago_client() -> Result<Client, String> {
    crate::http::client_builder()
        .build()
        .map_err(|error| error.to_string())
}

async fn resolve_wago_release(
    client: &Client,
    addon_id: &str,
    api_key: &str,
    flavor: GameFlavor,
    preferred_stability: Option<WagoStability>,
) -> Result<WagoResolvedRelease, SourceError> {
    let addon = fetch_addon_details(client, addon_id, api_key, flavor).await?;
    let effective_stability = addon.best_available_stability().ok_or_else(|| {
        format!(
            "no stable, beta, or alpha release is available for Wago addon '{}'",
            addon.display_name
        )
    })?;
    let selected_stability = match preferred_stability {
        Some(preferred) if addon.release(preferred).is_some() => preferred,
        _ => effective_stability,
    };
    let release = addon.release(selected_stability).ok_or_else(|| {
        format!(
            "requested Wago release '{}' is not available for '{}'",
            selected_stability.as_str(),
            addon.display_name
        )
    })?;
    let download_url = release
        .download_link
        .as_deref()
        .or(release.link.as_deref())
        .ok_or_else(|| format!("Wago addon '{}' has no download URL", addon.display_name))?;

    Ok(WagoResolvedRelease {
        version: release.label.clone(),
        download_url: validate_download_url(download_url)?,
        stability: selected_stability,
        addon,
    })
}

async fn download_wago_release_bytes(
    client: &Client,
    download_url: &Url,
    api_key: &str,
) -> Result<Vec<u8>, SourceError> {
    crate::source_pause::guard(SourceKind::Wago)?;
    let response = client
        .get(download_url.clone())
        .bearer_auth(api_key)
        .header(reqwest::header::ACCEPT, "application/octet-stream")
        .send()
        .await
        .map_err(SourceError::from_reqwest)?;
    let response =
        crate::http::follow_download_redirects(response, SourceError::from_reqwest).await?;
    crate::http::ensure_success(response, SourceKind::Wago, SourceError::from_reqwest)?
        .bytes()
        .await
        .map(|bytes| bytes.to_vec())
        .map_err(SourceError::from_reqwest)
}

/// Wago `game_version` key for a client flavor, as `api/data/game` lists them (`forever` for
/// WoW Forever installs, `bc` for The Burning Crusade, `mop` for Mists of Pandaria).
pub(crate) fn wago_game_version(flavor: GameFlavor) -> &'static str {
    match flavor {
        GameFlavor::Retail => "retail",
        GameFlavor::Forever => "forever",
        GameFlavor::ClassicEra => "classic",
        GameFlavor::Tbc => "bc",
        GameFlavor::Wrath => "wotlk",
        GameFlavor::Cata => "cata",
        GameFlavor::Mists => "mop",
    }
}

pub(crate) fn addon_details_url(addon_id: &str, flavor: GameFlavor) -> String {
    format!(
        "{API_BASE}{EXTERNAL_PATH}/addons/{addon_id}?game_version={}",
        wago_game_version(flavor)
    )
}

/// The URL of one search request for `query`, sent as given apart from
/// trimming. A search with a game word and other words sends two requests,
/// one without the game word and one as typed (see
/// `search_rank::source_queries`): Wago.io returns a fixed number of results,
/// so the game word alone fills them, while a glued name such as
/// "ForeverAuras" is found only when the game word is sent.
fn addon_search_url(query: &str, flavor: GameFlavor) -> Result<Url, String> {
    let query = query.trim();
    Url::parse_with_params(
        &format!("{API_BASE}{EXTERNAL_PATH}/addons/_search"),
        [
            ("query", query),
            ("game_version", wago_game_version(flavor)),
            ("stability", "stable"),
        ],
    )
    .map_err(|error| error.to_string())
}

async fn fetch_addon_details(
    client: &Client,
    addon_id: &str,
    api_key: &str,
    flavor: GameFlavor,
) -> Result<WagoAddonSummary, SourceError> {
    crate::source_pause::guard(SourceKind::Wago)?;
    let url = addon_details_url(addon_id, flavor);
    let response = client
        .get(url)
        .bearer_auth(api_key)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(SourceError::from_reqwest)?;
    let response =
        crate::http::ensure_success(response, SourceKind::Wago, SourceError::from_reqwest)?;

    let parsed = response
        .json::<WagoAddonDetailsResponse>()
        .await
        .map_err(SourceError::from_reqwest)?;
    Ok(WagoAddonSummary::from_response(parsed))
}

/// The picture of Wago.io addon `addon_id`, asked of its details when no other answer
/// named it: `None` when it has none.
pub(crate) async fn fetch_picture(
    addon_id: &str,
    api_key: &str,
    flavor: GameFlavor,
) -> Result<Option<String>, SourceError> {
    let client = crate::http::client_builder()
        .build()
        .map_err(SourceError::from_reqwest)?;
    let details = fetch_addon_details(&client, addon_id, api_key, flavor).await?;
    answered_picture(addon_id, &details.id)
}

/// What Wago.io's answer about `addon_id` (whose id is `details_id`) said about its picture.
/// An answer without the picture field is an error, not "no picture": it says nothing, and the
/// picture kept from before stays.
fn answered_picture(addon_id: &str, details_id: &str) -> Result<Option<String>, SourceError> {
    known_picture(addon_id)
        .or_else(|| known_picture(details_id))
        .ok_or_else(|| SourceError::from("Wago.io's answer had no picture field".to_string()))
}

async fn fetch_addon_search_results(
    client: &Client,
    query: &str,
    api_key: &str,
    flavor: GameFlavor,
) -> Result<Vec<WagoAddonSummary>, SourceError> {
    crate::source_pause::guard(SourceKind::Wago)?;
    let url = addon_search_url(query, flavor)?;
    let response = client
        .get(url)
        .bearer_auth(api_key)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(SourceError::from_reqwest)?;
    let response =
        crate::http::ensure_success(response, SourceKind::Wago, SourceError::from_reqwest)?;

    let parsed = response
        .json::<WagoSearchResponse>()
        .await
        .map_err(SourceError::from_reqwest)?;
    Ok(parsed
        .data
        .into_iter()
        .map(|raw| WagoAddonSummary::from_response(WagoAddonDetailsResponse::Direct(raw)))
        .collect())
}

fn validate_download_url(value: &str) -> Result<Url, String> {
    let parsed = Url::parse(value).map_err(|error| error.to_string())?;
    let Some(host) = parsed.host_str() else {
        return Err("Wago download URL is missing a host".to_string());
    };
    if !crate::http::host_is(host, "wago.io") {
        return Err("Wago download URL must stay on a wago.io host".to_string());
    }
    if parsed.scheme() != "https" {
        return Err("Wago download URL must use https".to_string());
    }
    Ok(parsed)
}

fn discover_extracted_folders(root: &Path) -> Result<ExtractedFolders, String> {
    let direct = discover_first_level_addon_folders(root)?;
    if !direct.is_empty() {
        return Ok(ExtractedFolders {
            source_root: root.to_path_buf(),
            folders: direct,
        });
    }

    let first_level_dirs = fs::read_dir(root)
        .map_err(|error| error.to_string())?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            entry
                .file_type()
                .ok()
                .filter(|file_type| file_type.is_dir())
                .map(|_| entry)
        })
        .collect::<Vec<_>>();

    if first_level_dirs.len() == 1 {
        let nested_root = first_level_dirs[0].path();
        let nested = discover_first_level_addon_folders(&nested_root)?;
        if !nested.is_empty() {
            return Ok(ExtractedFolders {
                source_root: nested_root,
                folders: nested,
            });
        }
    }

    Err(
        "no top-level addon folders with root .toc files were found in the Wago archive"
            .to_string(),
    )
}

fn discover_first_level_addon_folders(root: &Path) -> Result<Vec<String>, String> {
    let mut folders = Vec::new();
    for entry in fs::read_dir(root).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        if !entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_dir()
        {
            continue;
        }
        if has_root_toc_files(&entry.path())? {
            folders.push(entry.file_name().to_string_lossy().to_string());
        }
    }
    folders.sort_by_key(|folder| folder.to_ascii_lowercase());
    Ok(folders)
}

fn has_root_toc_files(path: &Path) -> Result<bool, String> {
    for entry in fs::read_dir(path).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        if !entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_file()
        {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().to_string();
        if file_name.to_ascii_lowercase().ends_with(".toc") {
            return Ok(true);
        }
    }
    Ok(false)
}

fn determine_parent_folder(folders: &[String], display_name: &str) -> Result<String, String> {
    if folders.is_empty() {
        return Err("no addon folders were discovered in the Wago archive".to_string());
    }
    if folders.len() == 1 {
        return Ok(folders[0].clone());
    }

    let normalized_display_name = normalize_folder_like(display_name);
    if let Some(exact) = folders.iter().find(|folder| {
        let normalized_folder = normalize_folder_like(folder);
        normalized_folder == normalized_display_name
    }) {
        return Ok(exact.clone());
    }

    let mut sorted = folders.to_vec();
    sorted.sort_by_key(|folder| folder.len());
    let shortest = sorted[0].clone();
    let prefix_matches = sorted
        .iter()
        .filter(|folder| folder.starts_with(&shortest))
        .count();
    if prefix_matches * 2 >= sorted.len() {
        return Ok(shortest);
    }

    Ok(shortest)
}

fn normalize_folder_like(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_whitespace() && *character != '-' && *character != '_')
        .collect::<String>()
        .to_ascii_lowercase()
}

/// The parent folder of the Wago.io addon `addon_id` when it is already
/// linked, so installing it again replaces its own folders.
fn tracked_wago_parent(
    state_database: &StateDatabase,
    addon_id: &str,
) -> Result<Option<String>, String> {
    Ok(state_database
        .list_addons()
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|tracked| {
            tracked.source == SourceKind::Wago
                && tracked
                    .source_url
                    .as_deref()
                    .and_then(|url| parse_wago_target(url).ok())
                    .is_some_and(|tracked_id| tracked_id == addon_id)
        })
        .map(|tracked| tracked.folder))
}

fn extract_zip_archive(zip_path: &Path, destination: &Path) -> Result<(), String> {
    fs::create_dir_all(destination).map_err(|error| error.to_string())?;
    let file = File::open(zip_path).map_err(|error| error.to_string())?;
    let mut archive = ZipArchive::new(file).map_err(|error| error.to_string())?;

    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|error| error.to_string())?;
        let Some(relative_path) = safe_entry_relative_path(entry.name()) else {
            continue;
        };
        let output_path = destination.join(relative_path);

        if entry.is_dir() {
            fs::create_dir_all(&output_path).map_err(|error| error.to_string())?;
            continue;
        }

        if let Some(parent) = output_path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let mut output = File::create(&output_path).map_err(|error| error.to_string())?;
        io::copy(&mut entry, &mut output).map_err(|error| error.to_string())?;
    }

    Ok(())
}

fn create_temp_work_dir(prefix: &str) -> Result<TempDir, String> {
    TempDirBuilder::new()
        .prefix(&format!("lemonup-{prefix}-"))
        .tempdir()
        .map_err(|error| error.to_string())
}

fn is_valid_wago_slug(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
}

/// The key a command uses: the saved one (shared by all games), else `WAGO_API_KEY`. A profile
/// that isn't set up yet still gets the shared key.
pub(crate) fn resolve_wago_api_key(
    config_store: &ConfigStore,
    config_state: &ConfigLoad,
) -> lemonup_core::Result<Option<String>> {
    resolve_wago_api_key_with(
        config_store,
        config_state,
        environment_wago_api_key(process_env),
    )
}

fn resolve_wago_api_key_with(
    config_store: &ConfigStore,
    config_state: &ConfigLoad,
    environment: Option<String>,
) -> lemonup_core::Result<Option<String>> {
    let saved = config_store.effective(config_state)?.wago_api_key;
    Ok(wago_api_key_in_use(saved, environment))
}

/// The key to use: the saved one (shared by all games), else the one from the environment.
/// Every place that turns a config into the running key goes through here, so a key that comes
/// from `WAGO_API_KEY` is not lost when the config is saved.
pub(crate) fn wago_api_key_in_use(
    saved: Option<String>,
    environment: Option<String>,
) -> Option<String> {
    saved.or(environment)
}

/// The key that comes from outside the config: `WAGO_API_KEY` as `lookup` sees it, else (debug
/// builds only) the repo-root `.env`.
pub(crate) fn environment_wago_api_key(lookup: impl Fn(&str) -> Option<String>) -> Option<String> {
    let key = lookup("WAGO_API_KEY")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    // Developer convenience only: release binaries never read a `.env` baked in at build time.
    #[cfg(debug_assertions)]
    let key = key.or_else(load_repo_root_wago_api_key);
    key
}

/// The process environment, for [`environment_wago_api_key`].
pub(crate) fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// User-facing list of where a missing Wago API key can come from. Release builds do not read
/// the repo-root `.env`, so they must not advertise it.
pub(crate) fn wago_api_key_sources_hint() -> &'static str {
    if cfg!(debug_assertions) {
        "Use the key you saved in Settings, or set WAGO_API_KEY (or the repo-root .env)."
    } else {
        "Use the key you saved in Settings, or set WAGO_API_KEY."
    }
}

#[cfg(debug_assertions)]
fn load_repo_root_wago_api_key() -> Option<String> {
    let dotenv_path = repo_root_dotenv_path();
    if !dotenv_path.exists() {
        return None;
    }

    let iter = dotenvy::from_path_iter(&dotenv_path).ok()?;
    for entry in iter {
        let (key, value) = entry.ok()?;
        if key == "WAGO_API_KEY" {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
            return None;
        }
    }

    None
}

/// `<workspace root>/.env`: the manifest dir is `<root>/crates/lemonup-app`.
#[cfg(debug_assertions)]
fn repo_root_dotenv_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join(".env")
}

#[cfg(test)]
mod tests {
    use std::fs;

    #[cfg(debug_assertions)]
    use super::repo_root_dotenv_path;
    use super::{
        POPULAR_MAX_AGE, SourceError, WagoAddonDetailsResponse, WagoAddonSummary,
        WagoAddonSummaryRaw, WagoRelease, WagoReleases, WagoSearchResult, WagoStability,
        addon_details_url, addon_search_url, determine_parent_folder, discover_extracted_folders,
        extract_zip_archive, inspect_downloaded_wago_addon, install_downloaded_wago_addon,
        load_popular, merge_search_results, parse_popular, parse_wago_target, release_version,
        update_downloaded_wago_addon, validate_download_url, versions_match,
    };
    use crate::source_error::SourceErrorKind;
    use lemonup_core::{AddonRecord, GameFlavor, OwnedFolder, SourceKind, StateDatabase};
    use tempfile::tempdir;
    use zip::CompressionMethod;
    use zip::write::SimpleFileOptions;

    #[tokio::test]
    async fn a_download_redirected_to_an_address_with_a_space_gets_the_zip() {
        // Wago.io sends OmniCD's download on to `cdn.wago.io/.../omnicd-v2.8.35 (1).zip`.
        let server = crate::http::test_server::serve(vec![
            crate::http::test_server::redirect("/files/omnicd-v2.8.35 (1).zip"),
            crate::http::test_server::ok(b"PK\x03\x04 the zip"),
        ]);
        let client = crate::http::client_builder().build().expect("client");
        let url = reqwest::Url::parse(&server.url("/external/download/omnicd")).expect("url");

        let bytes = super::download_wago_release_bytes(&client, &url, "wago-key")
            .await
            .expect("the zip");
        assert_eq!(bytes, b"PK\x03\x04 the zip");
    }

    #[tokio::test]
    async fn a_download_that_ends_at_a_redirect_page_fails() {
        let server = crate::http::test_server::serve(vec![crate::http::test_server::response(
            "302 Found",
            &["Content-Type: text/html"],
            b"Redirecting to...",
        )]);
        let client = crate::http::client_builder().build().expect("client");
        let url = reqwest::Url::parse(&server.url("/external/download/omnicd")).expect("url");

        let error = super::download_wago_release_bytes(&client, &url, "wago-key")
            .await
            .expect_err("a redirect page is not the zip");
        assert_eq!(error.kind, SourceErrorKind::Other);
        assert!(error.detail.contains("redirect"), "{}", error.detail);
    }

    fn sample_addon() -> WagoAddonSummary {
        WagoAddonSummary {
            id: "details".to_string(),
            display_name: "Details! Damage Meter".to_string(),
            summary: Some("Top meters".to_string()),
            owner: Some("Tercioo".to_string()),
            authors: vec!["Tercioo".to_string()],
            website_url: Some("https://addons.wago.io/addons/details".to_string()),
            download_count: Some(1_000_000),
            releases: WagoReleases {
                stable: Some(WagoRelease {
                    label: Some("v1.2.3".to_string()),
                    download_link: Some("https://addons.wago.io/download/example.zip".to_string()),
                    link: None,
                }),
                beta: None,
                alpha: None,
            },
        }
    }

    #[test]
    fn merged_search_results_keep_the_first_list_then_the_new_items_of_the_second() {
        let addon = |id: &str| WagoAddonSummary {
            id: id.to_string(),
            display_name: id.to_string(),
            ..sample_addon()
        };
        let ids = |list: &[WagoAddonSummary]| -> Vec<String> {
            list.iter().map(|addon| addon.id.clone()).collect()
        };
        let merged = merge_search_results(
            vec![addon("auras"), addon("arc"), addon("auras")],
            vec![addon("forever"), addon("arc"), addon("ARC"), addon("core")],
        );
        assert_eq!(ids(&merged), ["auras", "arc", "forever", "ARC", "core"]);
        assert_eq!(
            ids(&merge_search_results(Vec::new(), vec![addon("a")])),
            ["a"]
        );
        assert!(merge_search_results(Vec::new(), Vec::new()).is_empty());
    }

    fn build_zip(entries: &[(&str, &str)]) -> Vec<u8> {
        let cursor = std::io::Cursor::new(Vec::<u8>::new());
        let mut writer = zip::ZipWriter::new(cursor);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        for (name, body) in entries {
            writer
                .start_file(name, options)
                .expect("start zip file entry");
            std::io::Write::write_all(&mut writer, body.as_bytes()).expect("write zip entry");
        }

        writer.finish().expect("finish zip").into_inner()
    }

    #[test]
    fn wago_urls_carry_game_version_for_flavor() {
        assert!(
            addon_details_url("details", GameFlavor::Forever).ends_with("?game_version=forever")
        );
        assert!(addon_details_url("details", GameFlavor::Retail).ends_with("?game_version=retail"));

        let forever = addon_search_url("details", GameFlavor::Forever).expect("search url");
        assert!(
            forever
                .query_pairs()
                .any(|(key, value)| key == "game_version" && value == "forever")
        );
        let retail = addon_search_url("details", GameFlavor::Retail).expect("search url");
        assert!(
            retail
                .query_pairs()
                .any(|(key, value)| key == "game_version" && value == "retail")
        );
    }

    #[test]
    fn each_game_asks_wago_for_its_own_game_version() {
        let keys = GameFlavor::ALL.map(|flavor| (flavor, super::wago_game_version(flavor)));
        assert_eq!(
            keys,
            [
                (GameFlavor::Retail, "retail"),
                (GameFlavor::ClassicEra, "classic"),
                (GameFlavor::Tbc, "bc"),
                (GameFlavor::Wrath, "wotlk"),
                (GameFlavor::Cata, "cata"),
                (GameFlavor::Mists, "mop"),
                (GameFlavor::Forever, "forever"),
            ]
        );
        assert!(addon_details_url("details", GameFlavor::Tbc).ends_with("?game_version=bc"));
        let mists = addon_search_url("details", GameFlavor::Mists).expect("search url");
        assert!(
            mists
                .query_pairs()
                .any(|(key, value)| key == "game_version" && value == "mop")
        );
    }

    #[test]
    fn one_search_request_carries_the_query_it_is_given_game_words_included() {
        let query_of = |typed: &str, flavor| {
            addon_search_url(typed, flavor)
                .expect("search url")
                .query_pairs()
                .find(|(key, _)| key == "query")
                .map(|(_, value)| value.into_owned())
        };
        assert_eq!(
            query_of("Forever Loot Sparkles", GameFlavor::Forever).as_deref(),
            Some("Forever Loot Sparkles")
        );
        assert_eq!(
            query_of("  forever auras ", GameFlavor::Forever).as_deref(),
            Some("forever auras")
        );
        assert_eq!(
            query_of("forever", GameFlavor::Forever).as_deref(),
            Some("forever")
        );
        assert_eq!(
            query_of("WeakAuras", GameFlavor::Retail).as_deref(),
            Some("WeakAuras")
        );
    }

    const POPULAR: &str = r#"{"data":[
      {"id":"GTFOid01","display_name":"GTFO","summary":"Warns you","authors":["Zensunim"],
       "website_url":"https://addons.wago.io/addons/gtfo","download_count":1600000,
       "releases":{"stable":{"label":"5.21.1"}}},
      {"id":"Detail01","display_name":"Details!","download_count":7800000}
    ]}"#;

    #[test]
    fn the_popular_list_reads_with_or_without_data() {
        let wrapped = parse_popular(POPULAR.as_bytes()).expect("wrapped");
        assert_eq!(wrapped.len(), 2);
        assert_eq!(wrapped[0].id, "GTFOid01");
        assert_eq!(wrapped[0].version.as_deref(), Some("5.21.1"));
        assert_eq!(wrapped[1].download_count, Some(7_800_000));
        let bare = parse_popular(br#"[{"id":"A1","display_name":"A"}]"#).expect("bare");
        assert_eq!(bare[0].display_name, "A");
        assert!(parse_popular(b"{\"error\":\"no\"}").is_err());
    }

    #[test]
    fn wago_names_and_summaries_show_without_html_codes() {
        let popular = parse_popular(
            br#"[{"id":"BW1","display_name":"BigWigs (Boss Timers &amp; Tools)",
                  "summary":"Bars for Health|Rage &amp; more"}]"#,
        )
        .expect("popular");
        assert_eq!(popular[0].display_name, "BigWigs (Boss Timers & Tools)");
        // A summary is only decoded: text that looks like a color code stays.
        assert_eq!(
            popular[0].summary.as_deref(),
            Some("Bars for Health|Rage & more")
        );
    }

    #[tokio::test]
    async fn the_popular_list_is_kept_a_day() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache").join("wago-popular-forever.json");
        let now = std::time::SystemTime::now();
        let first = load_popular(&path, now, || async { Ok(POPULAR.as_bytes().to_vec()) })
            .await
            .expect("downloaded");
        assert_eq!(first.len(), 2);

        let kept = load_popular(&path, now + POPULAR_MAX_AGE / 2, || async {
            panic!("a list under a day old must not be asked for again")
        })
        .await
        .expect("kept");
        assert_eq!(kept, first);

        let again = load_popular(&path, now + POPULAR_MAX_AGE * 2, || async {
            Ok(br#"[{"id":"New1","display_name":"New"}]"#.to_vec())
        })
        .await
        .expect("asked again");
        assert_eq!(again[0].id, "New1");
    }

    #[tokio::test]
    async fn an_unreadable_popular_list_fails_and_is_not_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("wago-popular-retail.json");
        let error = load_popular(&path, std::time::SystemTime::now(), || async {
            Ok(b"<html>".to_vec())
        })
        .await
        .expect_err("unreadable");
        assert_eq!(error.kind, crate::source_error::SourceErrorKind::Other);
        assert!(!path.exists());
        // An empty list is a bad answer too, not a day of no suggestions.
        for empty in [&b"[]"[..], &b"{\"data\":[]}"[..]] {
            let error = load_popular(&path, std::time::SystemTime::now(), || async {
                Ok(empty.to_vec())
            })
            .await
            .expect_err("empty");
            assert_eq!(error.kind, crate::source_error::SourceErrorKind::Other);
            assert!(!path.exists());
        }
        let offline = load_popular(&path, std::time::SystemTime::now(), || async {
            Err(SourceError::new(
                crate::source_error::SourceErrorKind::NoConnection,
                "offline",
            ))
        })
        .await
        .expect_err("offline");
        assert_eq!(
            offline.kind,
            crate::source_error::SourceErrorKind::NoConnection
        );
    }

    #[test]
    fn every_wago_pick_on_the_real_known_addons_list_parses_back_to_its_slug() {
        let mut entries = 0;
        for addon in lemonup_core::known_addons::known_addons() {
            let lemonup_core::known_addons::KnownSource::Wago { slug, .. } = &addon.source else {
                continue;
            };
            entries += 1;
            let link = format!("https://addons.wago.io/addons/{slug}");
            assert_eq!(
                parse_wago_target(&link).as_deref(),
                Ok(slug.as_str()),
                "{link}"
            );
            assert_eq!(
                parse_wago_target(slug).as_deref(),
                Ok(slug.as_str()),
                "{slug}"
            );
        }
        assert!(entries > 0);
    }

    #[test]
    fn parse_wago_target_accepts_slug_or_wago_url() {
        assert_eq!(parse_wago_target("details").expect("slug"), "details");
        assert_eq!(
            parse_wago_target("https://addons.wago.io/addons/details").expect("url"),
            "details"
        );
        assert_eq!(
            parse_wago_target("https://wago.io/addons/details").expect("root url"),
            "details"
        );
        // Without `https://`.
        for link in ["addons.wago.io/addons/details", "wago.io/addons/details"] {
            assert_eq!(parse_wago_target(link).expect("url"), "details", "{link}");
        }
    }

    #[test]
    fn parse_wago_target_rejects_non_wago_url() {
        assert!(parse_wago_target("https://example.com/addons/details").is_err());
        assert!(parse_wago_target("example.com/addons/details").is_err());
        // A site whose name only ends like Wago.io's is another site.
        assert!(parse_wago_target("https://notwago.io/addons/details").is_err());
        assert!(parse_wago_target("notwago.io/addons/details").is_err());
        assert!(parse_wago_target("../details").is_err());
    }

    #[test]
    fn a_download_link_is_https_on_wago_io_or_a_part_of_it() {
        for link in [
            "https://addons.wago.io/download/example.zip",
            "https://wago.io/download/example.zip",
            "https://ADDONS.WAGO.IO/download/example.zip",
        ] {
            assert!(validate_download_url(link).is_ok(), "{link}");
        }
        for link in [
            "http://addons.wago.io/download/example.zip",
            "https://notwago.io/download/example.zip",
            "https://addons.wago.io.example.com/download/example.zip",
            "https://example.com/wago.io/example.zip",
            "https://addons.wago.io@example.com/example.zip",
            "ftp://addons.wago.io/download/example.zip",
        ] {
            assert!(validate_download_url(link).is_err(), "{link}");
        }
    }

    #[test]
    fn determine_parent_folder_prefers_display_name_match() {
        let folders = vec![
            "Details".to_string(),
            "Details_Compare2".to_string(),
            "Details_DataStorage".to_string(),
        ];
        assert_eq!(
            determine_parent_folder(&folders, "Details! Damage Meter").expect("parent"),
            "Details"
        );
    }

    #[test]
    fn addon_summary_falls_back_to_recent_release() {
        let addon = WagoAddonSummary::from_response(WagoAddonDetailsResponse::Direct(
            WagoAddonSummaryRaw {
                id: "details".to_string(),
                display_name: "Details! Damage Meter".to_string(),
                summary: Some("Top meters".to_string()),
                owner: Some("Tercioo".to_string()),
                authors: Some(vec!["Tercioo".to_string()]),
                website_url: None,
                download_count: Some(1_000_000),
                releases: None,
                thumbnail_image: None,
                recent_release: Some(WagoReleases {
                    stable: Some(WagoRelease {
                        label: Some("v1.2.3".to_string()),
                        download_link: Some(
                            "https://addons.wago.io/download/example.zip".to_string(),
                        ),
                        link: None,
                    }),
                    beta: None,
                    alpha: None,
                }),
            },
        ));

        assert_eq!(
            addon.best_available_stability(),
            Some(WagoStability::Stable)
        );
        assert_eq!(
            release_version(&addon, WagoStability::Stable).as_deref(),
            Some("v1.2.3")
        );
    }

    #[test]
    fn discover_extracted_folders_supports_single_wrapper_directory() {
        let temp = tempdir().expect("tempdir");
        let zip_path = temp.path().join("package.zip");
        let extract_path = temp.path().join("extract");
        let bytes = build_zip(&[
            ("wrapper/Details/Details.toc", "## Title: Details\n"),
            (
                "wrapper/Details_DataStorage/Details_DataStorage.toc",
                "## Title: Details Data Storage\n",
            ),
        ]);
        fs::write(&zip_path, bytes).expect("write zip");

        extract_zip_archive(&zip_path, &extract_path).expect("extract zip");
        let discovered = discover_extracted_folders(&extract_path).expect("discover folders");

        assert!(discovered.source_root.ends_with("wrapper"));
        assert_eq!(discovered.folders, vec!["Details", "Details_DataStorage"]);
    }

    #[test]
    fn answers_about_addons_note_their_pictures_by_id_and_slug() {
        let popular = br#"{"data":[
            {"id":"pictureid1","display_name":"Pictured","website_url":"https://addons.wago.io/addons/pictured-slug","thumbnail_image":"https://media.wago.io/pictured.png"},
            {"id":"plainid2","display_name":"Plain","thumbnail_image":null},
            {"id":"unsafeid3","display_name":"Unsafe","thumbnail_image":"http://media.wago.io/unsafe.png"},
            {"id":"silentid5","display_name":"Silent"}
        ]}"#;
        super::parse_popular(popular).expect("popular list");
        let picture = Some(Some("https://media.wago.io/pictured.png".to_string()));
        assert_eq!(super::known_picture("pictureid1"), picture);
        assert_eq!(super::known_picture("Pictured-Slug"), picture);
        // Wago.io said there is none, or gave an address that isn't https: no picture.
        assert_eq!(super::known_picture("plainid2"), Some(None));
        assert_eq!(super::known_picture("unsafeid3"), Some(None));
        // Not answered about yet, or the answer left the picture out.
        assert_eq!(super::known_picture("neveraskedid4"), None);
        assert_eq!(super::known_picture("silentid5"), None);
        // A details answer without the field is no answer about the picture.
        assert!(super::answered_picture("silentid5", "silentid5").is_err());
        assert_eq!(
            super::answered_picture("plainid2", "plainid2").ok(),
            Some(None)
        );
    }

    #[test]
    fn search_result_conversion_keeps_summary_downloads_and_stable_version() {
        let result = WagoSearchResult::from(sample_addon());

        assert_eq!(result.id, "details");
        assert_eq!(result.summary.as_deref(), Some("Top meters"));
        assert_eq!(result.download_count, Some(1_000_000));
        assert_eq!(result.version.as_deref(), Some("v1.2.3"));
    }

    #[test]
    fn inspect_downloaded_wago_addon_flags_existing_install_for_confirmation() {
        let temp = tempdir().expect("tempdir");
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        fs::create_dir_all(addon_dir.join("Details")).expect("create addon dir");

        let database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");
        let bytes = build_zip(&[(
            "Details/Details.toc",
            "## Title: Details! Damage Meter\n## Version: 11.2.0\n## Author: Tercioo\n## Interface: 110205\n",
        )]);

        let inspection = inspect_downloaded_wago_addon(
            &database,
            &addon_dir,
            &sample_addon(),
            &bytes,
            WagoStability::Stable,
        )
        .expect("inspect addon");

        assert!(inspection.requires_confirmation());
        assert_eq!(inspection.parent_folder, "Details");
        assert_eq!(inspection.existing_folders, vec!["Details"]);
    }

    #[test]
    fn install_downloaded_wago_addon_records_managed_ownership() {
        let temp = tempdir().expect("tempdir");
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        fs::create_dir_all(&addon_dir).expect("create addon dir");
        let mut database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");

        let bytes = build_zip(&[
            (
                "Details/Details.toc",
                "## Title: Details! Damage Meter\n## Version: 11.2.0\n## Author: Tercioo\n## Interface: 110205\n",
            ),
            (
                "Details_DataStorage/Details_DataStorage.toc",
                "## Title: Details Data Storage\n## Version: 11.2.0\n## Author: Tercioo\n## Interface: 110205\n",
            ),
        ]);

        let summary = install_downloaded_wago_addon(
            &mut database,
            &addon_dir,
            &sample_addon(),
            &bytes,
            WagoStability::Stable,
            false,
            &[],
        )
        .expect("install addon");

        assert_eq!(summary.parent_folder, "Details");
        assert_eq!(summary.installed_folders.len(), 2);
        assert!(addon_dir.join("Details").exists());
        assert!(addon_dir.join("Details_DataStorage").exists());

        let installed = database.list_addons().expect("list addons");
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].source, SourceKind::Wago);
        assert_eq!(installed[0].flavor, GameFlavor::Retail);
        assert_eq!(installed[0].remote_version.as_deref(), Some("v1.2.3"));
        assert_eq!(
            installed[0].owned_folders,
            vec![OwnedFolder {
                name: "Details_DataStorage".to_string(),
            }]
        );
        assert!(installed[0].has_authoritative_owned_folders());
    }

    #[test]
    fn install_downloaded_wago_addon_stores_the_wago_name_cleaned() {
        let temp = tempdir().expect("tempdir");
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        fs::create_dir_all(&addon_dir).expect("create addon dir");
        let mut database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");
        let bytes = build_zip(&[(
            "Details/Details.toc",
            "## Title: Details Core\n## Version: 11.2.0\n## Interface: 110205\n",
        )]);
        let mut addon = sample_addon();
        addon.display_name = " |cffffd100Details!|r Damage Meter &amp; More ".to_string();

        let summary = install_downloaded_wago_addon(
            &mut database,
            &addon_dir,
            &addon,
            &bytes,
            WagoStability::Stable,
            false,
            &[],
        )
        .expect("install addon");
        // The result names the addon without HTML or color codes.
        assert_eq!(summary.addon_name, "Details! Damage Meter & More");

        let installed = database
            .get_addon_by_folder("Details")
            .expect("get")
            .expect("row");
        assert_eq!(installed.name, "Details Core");
        assert_eq!(
            installed.source_name.as_deref(),
            Some("Details! Damage Meter & More")
        );
        assert_eq!(installed.display_name(), "Details! Damage Meter & More");
    }

    #[test]
    fn replacing_install_takes_over_a_not_linked_folder_and_links_it() {
        let temp = tempdir().expect("tempdir");
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        fs::create_dir_all(addon_dir.join("Details")).expect("not linked copy");
        fs::write(addon_dir.join("Details").join("old.lua"), "-- old").expect("old file");
        let mut database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");
        let bytes = build_zip(&[(
            "Details/Details.toc",
            "## Title: Details! Damage Meter\n## Version: 11.2.0\n## Interface: 110205\n",
        )]);

        install_downloaded_wago_addon(
            &mut database,
            &addon_dir,
            &sample_addon(),
            &bytes,
            WagoStability::Stable,
            false,
            &["Details".to_string()],
        )
        .expect("replace not linked copy");

        assert!(!addon_dir.join("Details").join("old.lua").exists());
        assert!(addon_dir.join("Details").join("Details.toc").exists());
        let installed = database.list_addons().expect("list addons");
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].source, SourceKind::Wago);
    }

    #[test]
    fn wago_install_asks_again_for_a_folder_nobody_agreed_to_replace() {
        let temp = tempdir().expect("tempdir");
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        fs::create_dir_all(addon_dir.join("Details")).expect("not linked copy");
        fs::create_dir_all(addon_dir.join("Details_DataStorage")).expect("second copy");
        fs::write(addon_dir.join("Details").join("old.lua"), "-- old").expect("old file");
        let mut database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");
        let bytes = build_zip(&[
            (
                "Details/Details.toc",
                "## Title: Details! Damage Meter\n## Version: 11.2.0\n## Interface: 110205\n",
            ),
            (
                "Details_DataStorage/Details_DataStorage.toc",
                "## Title: Details Data Storage\n## Interface: 110205\n",
            ),
        ]);

        // The question named only `Details`.
        let error = install_downloaded_wago_addon(
            &mut database,
            &addon_dir,
            &sample_addon(),
            &bytes,
            WagoStability::Stable,
            false,
            &["Details".to_string()],
        )
        .expect_err("a folder nobody agreed to");
        assert_eq!(error.kind, SourceErrorKind::FoldersInTheWay);
        assert!(addon_dir.join("Details").join("old.lua").exists());
        assert!(database.list_addons().expect("list").is_empty());
    }

    #[test]
    fn wago_inspection_refuses_a_folder_of_another_linked_addon() {
        let temp = tempdir().expect("tempdir");
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        fs::create_dir_all(addon_dir.join("Details")).expect("linked copy");
        let database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");
        let mut linked = AddonRecord::new("Details!", "Details", SourceKind::GitHub);
        linked.source_url = Some("https://github.com/Tercioo/Details-Damage-Meter".to_string());
        database.upsert_addon(&linked).expect("linked row");
        let bytes = build_zip(&[(
            "Details/Details.toc",
            "## Title: Details! Damage Meter\n## Interface: 110205\n",
        )]);

        let error = inspect_downloaded_wago_addon(
            &database,
            &addon_dir,
            &sample_addon(),
            &bytes,
            WagoStability::Stable,
        )
        .expect_err("belongs to a linked addon");
        assert_eq!(error.kind, SourceErrorKind::FoldersOfLinkedAddon);
        assert_eq!(
            error.clash.expect("clash").linked,
            vec![("Details".to_string(), "Details!".to_string())]
        );
    }

    #[test]
    fn install_downloaded_wago_addon_dry_run_does_not_write_disk_or_state() {
        let temp = tempdir().expect("tempdir");
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        fs::create_dir_all(&addon_dir).expect("create addon dir");
        let mut database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");

        let bytes = build_zip(&[(
            "Details/Details.toc",
            "## Title: Details! Damage Meter\n## Version: 11.2.0\n## Author: Tercioo\n## Interface: 110205\n",
        )]);

        let summary = install_downloaded_wago_addon(
            &mut database,
            &addon_dir,
            &sample_addon(),
            &bytes,
            WagoStability::Stable,
            true,
            &[],
        )
        .expect("dry run install");

        assert!(summary.dry_run);
        assert!(!addon_dir.join("Details").exists());
        assert!(database.list_addons().expect("list addons").is_empty());
    }

    #[test]
    fn a_dry_run_is_refused_when_the_install_it_stands_for_would_be() {
        use crate::source_error::SourceErrorKind;
        let temp = tempdir().expect("tempdir");
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        fs::create_dir_all(addon_dir.join("Details")).expect("not linked copy");
        fs::write(addon_dir.join("Details").join("old.lua"), "-- old").expect("old file");
        let mut database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");
        let bytes = build_zip(&[(
            "Details/Details.toc",
            "## Title: Details! Damage Meter\n## Version: 11.2.0\n## Interface: 110205\n",
        )]);
        let dry_run = |database: &mut StateDatabase| {
            install_downloaded_wago_addon(
                database,
                &addon_dir,
                &sample_addon(),
                &bytes,
                WagoStability::Stable,
                true,
                &[],
            )
        };

        // A Not linked folder in the way: the real install would ask first.
        let refused = dry_run(&mut database).expect_err("folder in the way");
        assert_eq!(refused.kind, SourceErrorKind::FoldersInTheWay);

        // A folder of an addon linked to another source: the real install refuses.
        let linked = lemonup_core::AddonRecord::new("Details", "Details", SourceKind::GitHub);
        database.upsert_addon(&linked).expect("linked addon");
        let refused = dry_run(&mut database).expect_err("folder of a linked addon");
        assert_eq!(refused.kind, SourceErrorKind::FoldersOfLinkedAddon);

        // And nothing was touched.
        assert!(addon_dir.join("Details").join("old.lua").exists());
        assert!(!addon_dir.join("Details").join("Details.toc").exists());
        let rows = database.list_addons().expect("list addons");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source, SourceKind::GitHub);

        // The same addon linked to Wago.io already: its own folders are in the way, and the
        // refusal says it is that addon, already installed.
        let mut own = lemonup_core::AddonRecord::new("Details", "Details", SourceKind::Wago);
        own.source_url = Some(format!(
            "https://addons.wago.io/addons/{}",
            sample_addon().id
        ));
        database.upsert_addon(&own).expect("the same addon, linked");
        let refused = dry_run(&mut database).expect_err("already installed");
        assert_eq!(refused.kind, SourceErrorKind::FoldersInTheWay);
        assert_eq!(
            refused
                .clash
                .expect("clash")
                .installed
                .map(|installed| installed.folder),
            Some("Details".to_string())
        );
        assert!(addon_dir.join("Details").join("old.lua").exists());
        let rows = database.list_addons().expect("list addons");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].version, own.version);
    }

    /// The folder runs Retail. A Wago.io update that replaced another game's files says so
    /// in the row, or the same update would be offered again forever.
    #[test]
    fn an_update_notes_that_the_files_are_now_for_the_folders_game() {
        use lemonup_core::GameFlavor;
        let temp = tempdir().expect("tempdir");
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        fs::create_dir_all(addon_dir.join("Foo")).expect("create addon folder");
        let mut database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");
        let mut tracked = lemonup_core::AddonRecord::new("Foo", "Foo", SourceKind::Wago);
        tracked.version = Some("1.0".to_string());
        tracked.source_url = Some("https://addons.wago.io/addons/abc123".to_string());
        database.record_managed_addon(&tracked).expect("seed");
        let mut tracked = database
            .get_addon_by_folder("Foo")
            .expect("get")
            .expect("row");
        tracked.installed_for = Some(GameFlavor::Mists);
        database.upsert_addon(&tracked).expect("files for Mists");
        assert_eq!(
            tracked.files_for_another_game_than(GameFlavor::Retail),
            Some(GameFlavor::Mists)
        );
        let addon = WagoAddonSummary {
            id: "abc123".to_string(),
            display_name: "Foo".to_string(),
            summary: None,
            owner: None,
            authors: Vec::new(),
            website_url: Some("https://addons.wago.io/addons/abc123".to_string()),
            download_count: None,
            releases: WagoReleases {
                stable: Some(WagoRelease {
                    label: Some("1.0".to_string()),
                    download_link: Some("https://addons.wago.io/download/foo.zip".to_string()),
                    link: None,
                }),
                beta: None,
                alpha: None,
            },
        };
        let bytes = build_zip(&[(
            "Foo/Foo.toc",
            "## Title: Foo\n## Version: 1.0\n## Interface: 110205\n",
        )]);

        update_downloaded_wago_addon(
            &mut database,
            &addon_dir,
            &tracked,
            &addon,
            &bytes,
            WagoStability::Stable,
            crate::update_targets::ReplaceNotLinked::NONE,
            false,
        )
        .expect("update");

        let stored = database
            .get_addon_by_folder("Foo")
            .expect("get")
            .expect("row");
        assert_eq!(stored.installed_for, Some(GameFlavor::Retail));
        assert_eq!(stored.files_for_another_game_than(GameFlavor::Retail), None);
    }

    #[test]
    fn update_downloaded_wago_addon_replaces_owned_folders_and_preserves_install_time() {
        let temp = tempdir().expect("tempdir");
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        fs::create_dir_all(&addon_dir).expect("create addon dir");
        let mut database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");

        fs::create_dir_all(addon_dir.join("WeakAuras")).expect("create parent folder");
        fs::create_dir_all(addon_dir.join("WeakAurasOptions")).expect("create child folder");
        fs::create_dir_all(addon_dir.join("WeakAurasArchive")).expect("create old child folder");

        let mut tracked =
            lemonup_core::AddonRecord::new("WeakAuras", "WeakAuras", SourceKind::Wago);
        tracked.version = Some("5.20.0".to_string());
        tracked.source_url = Some("https://addons.wago.io/addons/VBNBxKx5".to_string());
        tracked.set_managed_owned_folders(vec![
            OwnedFolder {
                name: "WeakAurasArchive".to_string(),
            },
            OwnedFolder {
                name: "WeakAurasOptions".to_string(),
            },
        ]);
        let installed_at = tracked.installed_at;
        database
            .record_managed_addon(&tracked)
            .expect("seed tracked addon");

        let addon = WagoAddonSummary {
            id: "VBNBxKx5".to_string(),
            display_name: "WeakAuras".to_string(),
            summary: Some("Aura framework".to_string()),
            owner: Some("WeakAuras Team".to_string()),
            authors: vec!["WeakAuras Team".to_string()],
            website_url: Some("https://addons.wago.io/addons/VBNBxKx5".to_string()),
            download_count: Some(500_000),
            releases: WagoReleases {
                stable: Some(WagoRelease {
                    label: Some("5.21.1".to_string()),
                    download_link: Some("https://addons.wago.io/download/example.zip".to_string()),
                    link: None,
                }),
                beta: None,
                alpha: None,
            },
        };

        let bytes = build_zip(&[
            (
                "WeakAuras/WeakAuras.toc",
                "## Title: WeakAuras\n## Version: 5.21.1\n## Author: WeakAuras Team\n## Interface: 110205\n",
            ),
            (
                "WeakAurasOptions/WeakAurasOptions.toc",
                "## Title: WeakAuras Options\n## Version: 5.21.1\n## Author: WeakAuras Team\n## Interface: 110205\n",
            ),
            (
                "WeakAurasTemplates/WeakAurasTemplates.toc",
                "## Title: WeakAuras Templates\n## Version: 5.21.1\n## Author: WeakAuras Team\n## Interface: 110205\n",
            ),
        ]);

        let summary = update_downloaded_wago_addon(
            &mut database,
            &addon_dir,
            &tracked,
            &addon,
            &bytes,
            WagoStability::Stable,
            crate::update_targets::ReplaceNotLinked::NONE,
            false,
        )
        .expect("update addon");

        assert!(summary.updated);
        assert_eq!(summary.previous_version.as_deref(), Some("5.20.0"));
        assert_eq!(summary.remote_version.as_deref(), Some("5.21.1"));
        assert!(addon_dir.join("WeakAuras").exists());
        assert!(addon_dir.join("WeakAurasOptions").exists());
        assert!(addon_dir.join("WeakAurasTemplates").exists());
        assert!(!addon_dir.join("WeakAurasArchive").exists());

        let stored = database
            .get_addon_by_folder("WeakAuras")
            .expect("get addon")
            .expect("addon exists");
        assert_eq!(
            stored.installed_at.unix_timestamp(),
            installed_at.unix_timestamp()
        );
        assert_eq!(stored.version.as_deref(), Some("5.21.1"));
        assert_eq!(stored.remote_version.as_deref(), Some("5.21.1"));
        assert_eq!(
            stored
                .owned_folders
                .iter()
                .map(|owned| owned.name.as_str())
                .collect::<Vec<_>>(),
            vec!["WeakAurasOptions", "WeakAurasTemplates"]
        );
        assert!(stored.has_authoritative_owned_folders());
    }

    #[test]
    fn update_downloaded_wago_addon_adopts_unowned_tracked_addon_and_manual_package_folders() {
        // A tracked row migrated from v1 has no ownership; its package folder set decides what
        // it owns after the update, and a package folder that was a manual row is taken over.
        let temp = tempdir().expect("tempdir");
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        fs::create_dir_all(addon_dir.join("AstralKeys")).expect("create parent folder");
        fs::write(addon_dir.join("AstralKeys").join("stale.lua"), "old").expect("stale file");
        fs::create_dir_all(addon_dir.join("AstralKeys_Extra")).expect("create extra folder");
        fs::write(addon_dir.join("AstralKeys_Extra").join("stale.lua"), "old").expect("stale");
        let mut database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");

        let mut tracked =
            lemonup_core::AddonRecord::new("AstralKeys", "AstralKeys", SourceKind::Wago);
        tracked.version = Some("4.10".to_string());
        tracked.source_url = Some("https://addons.wago.io/addons/astralkeys".to_string());
        assert!(!tracked.has_authoritative_owned_folders());
        database.upsert_addon(&tracked).expect("seed tracked addon");
        database
            .upsert_addon(&lemonup_core::AddonRecord::new(
                "AstralKeys_Extra",
                "AstralKeys_Extra",
                SourceKind::Manual,
            ))
            .expect("seed manual row");

        let mut addon = sample_addon();
        addon.id = "astralkeys".to_string();
        addon.display_name = "AstralKeys".to_string();
        addon.website_url = Some("https://addons.wago.io/addons/astralkeys".to_string());
        addon.releases.stable.as_mut().expect("stable").label = Some("4.11".to_string());
        let bytes = build_zip(&[
            (
                "AstralKeys/AstralKeys.toc",
                "## Title: AstralKeys\n## Version: 4.11\n## Interface: 110205\n",
            ),
            (
                "AstralKeys_Extra/AstralKeys_Extra.toc",
                "## Title: AstralKeys Extra\n## Version: 4.11\n## Interface: 110205\n",
            ),
        ]);

        let summary = update_downloaded_wago_addon(
            &mut database,
            &addon_dir,
            &tracked,
            &addon,
            &bytes,
            WagoStability::Stable,
            // The person said yes to replacing the Not linked folders.
            crate::update_targets::ReplaceNotLinked::Any,
            false,
        )
        .expect("update addon");

        assert!(summary.updated);
        assert!(!addon_dir.join("AstralKeys").join("stale.lua").exists());
        assert!(
            !addon_dir
                .join("AstralKeys_Extra")
                .join("stale.lua")
                .exists()
        );
        assert!(
            addon_dir
                .join("AstralKeys_Extra")
                .join("AstralKeys_Extra.toc")
                .exists()
        );
        let stored = database
            .get_addon_by_folder("AstralKeys")
            .expect("get addon")
            .expect("addon exists");
        assert!(stored.has_authoritative_owned_folders());
        assert_eq!(stored.version.as_deref(), Some("4.11"));
        assert_eq!(stored.owned_folders.len(), 1);
        assert_eq!(stored.owned_folders[0].name, "AstralKeys_Extra");
        assert!(
            database
                .get_addon_by_folder("AstralKeys_Extra")
                .expect("get row")
                .is_none(),
            "the taken-over manual row is folded into the updated addon"
        );
    }

    #[test]
    fn update_over_a_not_linked_folder_is_held_then_applied_after_a_yes() {
        let temp = tempdir().expect("tempdir");
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        for folder in ["AstralKeys", "AstralKeys_Extra"] {
            fs::create_dir_all(addon_dir.join(folder)).expect("create folder");
            fs::write(addon_dir.join(folder).join("stale.lua"), "old").expect("stale file");
        }
        let mut database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");
        let mut tracked =
            lemonup_core::AddonRecord::new("AstralKeys", "AstralKeys", SourceKind::Wago);
        tracked.version = Some("4.10".to_string());
        tracked.source_url = Some("https://addons.wago.io/addons/astralkeys".to_string());
        database.upsert_addon(&tracked).expect("seed tracked addon");
        let manual = lemonup_core::AddonRecord::new(
            "AstralKeys_Extra",
            "AstralKeys_Extra",
            SourceKind::Manual,
        );
        database.upsert_addon(&manual).expect("seed manual row");
        let rows_before = database.list_addons().expect("rows");

        let mut addon = sample_addon();
        addon.id = "astralkeys".to_string();
        addon.display_name = "AstralKeys".to_string();
        addon.releases.stable.as_mut().expect("stable").label = Some("4.11".to_string());
        let bytes = build_zip(&[
            (
                "AstralKeys/AstralKeys.toc",
                "## Title: AstralKeys\n## Version: 4.11\n## Interface: 110205\n",
            ),
            (
                "AstralKeys_Extra/AstralKeys_Extra.toc",
                "## Title: AstralKeys Extra\n## Version: 4.11\n## Interface: 110205\n",
            ),
        ]);

        // Nobody agreed yet: held, and nothing on disk or in the database changes.
        let summary = update_downloaded_wago_addon(
            &mut database,
            &addon_dir,
            &tracked,
            &addon,
            &bytes,
            WagoStability::Stable,
            crate::update_targets::ReplaceNotLinked::NONE,
            false,
        )
        .expect("held update");
        assert!(!summary.updated);
        assert_eq!(summary.not_linked, vec!["AstralKeys_Extra".to_string()]);
        for folder in ["AstralKeys", "AstralKeys_Extra"] {
            assert!(
                addon_dir.join(folder).join("stale.lua").exists(),
                "{folder}"
            );
        }
        assert_eq!(database.list_addons().expect("rows"), rows_before);

        // A yes applies it from the kept package, without a download.
        let package = crate::update::HeldPackage::keep(&bytes, {
            let addon = addon.clone();
            move |database, addon_dir, tracked, bytes, agree| {
                update_downloaded_wago_addon(
                    database,
                    addon_dir,
                    tracked,
                    &addon,
                    bytes,
                    WagoStability::Stable,
                    agree,
                    false,
                )
                .map(super::WagoUpdateSummary::finished)
            }
        })
        .expect("keep package");
        let held =
            crate::update::HeldUpdate::new(&tracked, &addon_dir, &summary.finished(), package);
        let kept = held.package_path().to_path_buf();
        assert!(kept.exists());
        let result = held.apply(&mut database, &addon_dir);
        assert_eq!(result.status, crate::update::LiveUpdateStatus::Updated);
        assert!(
            !kept.exists(),
            "the kept package is removed after the update"
        );
        for folder in ["AstralKeys", "AstralKeys_Extra"] {
            assert!(
                !addon_dir.join(folder).join("stale.lua").exists(),
                "{folder}"
            );
        }
        let stored = database
            .get_addon_by_folder("AstralKeys")
            .expect("get addon")
            .expect("addon exists");
        assert!(
            stored
                .owned_folders
                .iter()
                .any(|owned| owned.name == "AstralKeys_Extra")
        );
        assert!(
            database
                .get_addon_by_folder("AstralKeys_Extra")
                .expect("get manual")
                .is_none()
        );

        // The folder is the addon's own now: the next update does not ask again.
        let again = update_downloaded_wago_addon(
            &mut database,
            &addon_dir,
            &stored,
            &addon,
            &bytes,
            WagoStability::Stable,
            crate::update_targets::ReplaceNotLinked::NONE,
            false,
        )
        .expect("second update");
        assert!(again.updated);
        assert!(again.not_linked.is_empty());
    }

    #[test]
    fn a_skipped_held_update_removes_its_kept_package() {
        let package = crate::update::HeldPackage::keep(b"zip", |_, _, _, _, _| {
            Err("never applied".to_string())
        })
        .expect("keep package");
        let tracked = lemonup_core::AddonRecord::new("BigWigs", "BigWigs", SourceKind::GitHub);
        let finished = crate::update::FinishedUpdate {
            previous_version: None,
            remote_version: None,
            not_linked: vec!["BigWigs_Core".to_string()],
            warning: None,
        };
        let temp = tempdir().expect("tempdir");
        let held = crate::update::HeldUpdate::new(&tracked, temp.path(), &finished, package);
        let kept = held.package_path().to_path_buf();
        assert!(kept.join("package.zip").exists());
        held.discard();
        assert!(!kept.exists());

        // Dropping it (LemonUp quitting with the question open) removes it too.
        let package = crate::update::HeldPackage::keep(b"zip", |_, _, _, _, _| {
            Err("never applied".to_string())
        })
        .expect("keep package");
        let kept = package.path().to_path_buf();
        drop(crate::update::HeldUpdate::new(
            &tracked,
            temp.path(),
            &finished,
            package,
        ));
        assert!(!kept.exists());
    }

    #[test]
    fn update_downloaded_wago_addon_dry_run_does_not_mutate_disk_or_state() {
        let temp = tempdir().expect("tempdir");
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        fs::create_dir_all(&addon_dir).expect("create addon dir");
        let mut database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");

        fs::create_dir_all(addon_dir.join("WeakAuras")).expect("create parent folder");

        let mut tracked =
            lemonup_core::AddonRecord::new("WeakAuras", "WeakAuras", SourceKind::Wago);
        tracked.version = Some("5.20.0".to_string());
        tracked.source_url = Some("https://addons.wago.io/addons/VBNBxKx5".to_string());
        database
            .record_managed_addon(&tracked)
            .expect("seed tracked addon");

        let addon = WagoAddonSummary {
            id: "VBNBxKx5".to_string(),
            display_name: "WeakAuras".to_string(),
            summary: Some("Aura framework".to_string()),
            owner: Some("WeakAuras Team".to_string()),
            authors: vec!["WeakAuras Team".to_string()],
            website_url: Some("https://addons.wago.io/addons/VBNBxKx5".to_string()),
            download_count: Some(500_000),
            releases: WagoReleases {
                stable: Some(WagoRelease {
                    label: Some("5.21.1".to_string()),
                    download_link: Some("https://addons.wago.io/download/example.zip".to_string()),
                    link: None,
                }),
                beta: None,
                alpha: None,
            },
        };

        let bytes = build_zip(&[(
            "WeakAuras/WeakAuras.toc",
            "## Title: WeakAuras\n## Version: 5.21.1\n## Author: WeakAuras Team\n## Interface: 110205\n",
        )]);

        let summary = update_downloaded_wago_addon(
            &mut database,
            &addon_dir,
            &tracked,
            &addon,
            &bytes,
            WagoStability::Stable,
            crate::update_targets::ReplaceNotLinked::NONE,
            true,
        )
        .expect("dry-run update");

        assert!(summary.dry_run);
        let stored = database
            .get_addon_by_folder("WeakAuras")
            .expect("get addon")
            .expect("addon exists");
        assert_eq!(stored.version.as_deref(), Some("5.20.0"));
        assert!(!addon_dir.join("WeakAurasTemplates").exists());
    }

    #[test]
    fn versions_match_ignores_case_and_whitespace() {
        assert!(versions_match(Some(" 5.21.1 "), Some("5.21.1")));
        assert!(versions_match(Some("V5.21.1"), Some("v5.21.1")));
        assert!(versions_match(Some("v5.21.1"), Some("5.21.1")));
        assert!(!versions_match(Some("5.21.0"), Some("5.21.1")));
    }

    #[test]
    fn versions_match_ignores_leading_hash_prefix() {
        assert!(versions_match(
            Some("#Details.20260327.14812.171"),
            Some("Details.20260327.14812.171")
        ));
    }

    #[cfg(debug_assertions)]
    #[test]
    fn repo_root_dotenv_path_points_at_workspace_root() {
        let dotenv = repo_root_dotenv_path();
        assert_eq!(
            dotenv.file_name().and_then(|name| name.to_str()),
            Some(".env")
        );

        let root = dotenv
            .parent()
            .expect("parent")
            .canonicalize()
            .expect("root exists");
        let manifest = fs::read_to_string(root.join("Cargo.toml")).expect("workspace manifest");
        assert!(
            manifest.contains("[workspace]"),
            "{} is not the workspace root",
            root.display()
        );
        assert!(root.join("crates").join("lemonup-app").is_dir());
    }

    #[test]
    fn api_key_sources_hint_matches_build_profile() {
        let hint = super::wago_api_key_sources_hint();
        assert!(hint.contains("the key you saved in Settings"), "{hint}");
        assert!(!hint.contains("profile config"), "{hint}");
        assert!(hint.contains("WAGO_API_KEY"));
        assert_eq!(hint.contains(".env"), cfg!(debug_assertions));
    }

    #[test]
    fn environment_key_is_trimmed_and_read_from_the_lookup() {
        let key = super::environment_wago_api_key(|name| {
            (name == "WAGO_API_KEY").then(|| "  env-key \n".to_string())
        });
        assert_eq!(key.as_deref(), Some("env-key"));
    }

    #[test]
    fn saved_key_wins_over_the_environment_key() {
        let in_use = |saved: Option<&str>, environment: Option<&str>| {
            super::wago_api_key_in_use(saved.map(str::to_string), environment.map(str::to_string))
        };
        assert_eq!(in_use(Some("saved"), Some("env")).as_deref(), Some("saved"));
        assert_eq!(in_use(None, Some("env")).as_deref(), Some("env"));
        assert_eq!(in_use(None, None), None);
    }

    #[test]
    fn commands_use_the_shared_key_else_the_environment_key() {
        let temp = tempdir().expect("tempdir");
        let roots = lemonup_core::ProfileRoots::new(
            temp.path().join("config"),
            temp.path().join("data"),
            temp.path().join("cache"),
        );
        // A game that isn't set up yet, with no key saved anywhere: WAGO_API_KEY is used.
        let paths = roots.paths("forever").expect("paths");
        let store = lemonup_core::ConfigStore::for_profile(&paths);
        let state = store.load().expect("load");
        assert!(matches!(state, lemonup_core::ConfigLoad::Missing(_)));
        let key = super::resolve_wago_api_key_with(&store, &state, Some("env".to_string()))
            .expect("resolve");
        assert_eq!(key.as_deref(), Some("env"));

        // A key saved while in another game is that game's key too, and wins.
        let default = roots.paths(lemonup_core::DEFAULT_PROFILE).expect("paths");
        let mut config = lemonup_core::AppConfig::new_unconfigured();
        config.wago_api_key = Some("shared-test-key".to_string());
        lemonup_core::ConfigStore::for_profile(&default)
            .write_config(&config)
            .expect("save");
        let key = super::resolve_wago_api_key_with(&store, &state, Some("env".to_string()))
            .expect("resolve");
        assert!(key.as_deref() == Some("shared-test-key"));
    }

    /// A retail AddOns folder in `temp`, with `not_linked` folders already in it.
    fn game_with(
        temp: &tempfile::TempDir,
        not_linked: &[&str],
    ) -> (std::path::PathBuf, StateDatabase) {
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        fs::create_dir_all(&addon_dir).expect("create addon dir");
        for folder in not_linked {
            fs::create_dir_all(addon_dir.join(folder)).expect("not linked copy");
            fs::write(addon_dir.join(folder).join("old.lua"), "-- old").expect("old file");
        }
        let database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");
        (addon_dir, database)
    }

    fn details_zip() -> Vec<u8> {
        build_zip(&[
            (
                "Details/Details.toc",
                "## Title: Details! Damage Meter\n## Version: 11.2.0\n## Interface: 110205\n",
            ),
            (
                "Details_DataStorage/Details_DataStorage.toc",
                "## Title: Details Data Storage\n## Version: 11.2.0\n## Interface: 110205\n",
            ),
        ])
    }

    fn asked_folders(applied: crate::install_run::Applied) -> Vec<String> {
        match applied {
            crate::install_run::Applied::Asks(question) => question.folders,
            other => panic!("expected a question, got {other:?}"),
        }
    }

    #[test]
    fn a_package_of_a_run_installs_without_asking_when_nothing_is_in_the_way() {
        let temp = tempdir().expect("tempdir");
        let (addon_dir, mut database) = game_with(&temp, &[]);
        let apply = super::wago_package_apply(sample_addon(), WagoStability::Stable);

        let applied = apply(&mut database, &addon_dir, &details_zip(), None).expect("apply");
        let crate::install_run::Applied::Installed(installed) = applied else {
            panic!("expected an install, got {applied:?}");
        };
        assert_eq!(installed.parent_folder, "Details");
        assert_eq!(installed.folders, ["Details", "Details_DataStorage"]);
        assert!(addon_dir.join("Details").join("Details.toc").exists());
        let linked = database.list_addons().expect("list addons");
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].source, SourceKind::Wago);
    }

    #[test]
    fn a_package_of_a_run_changes_nothing_for_a_copy_already_there_until_a_yes() {
        let temp = tempdir().expect("tempdir");
        let (addon_dir, mut database) = game_with(&temp, &["Details"]);
        let apply = super::wago_package_apply(sample_addon(), WagoStability::Stable);
        let bytes = details_zip();

        // Nobody was asked: the question names the folder, and nothing changed.
        let asked = asked_folders(apply(&mut database, &addon_dir, &bytes, None).expect("apply"));
        assert_eq!(asked, ["Details"]);
        assert!(addon_dir.join("Details").join("old.lua").exists());
        assert!(!addon_dir.join("Details").join("Details.toc").exists());
        assert!(!addon_dir.join("Details_DataStorage").exists());
        assert!(database.list_addons().expect("list addons").is_empty());

        // A yes to those folders replaces them, from the same package.
        let applied = apply(&mut database, &addon_dir, &bytes, Some(&asked)).expect("apply");
        assert!(matches!(applied, crate::install_run::Applied::Installed(_)));
        assert!(!addon_dir.join("Details").join("old.lua").exists());
        assert!(addon_dir.join("Details").join("Details.toc").exists());
        assert_eq!(database.list_addons().expect("list addons").len(), 1);
    }

    #[test]
    fn a_yes_that_did_not_name_every_folder_in_the_way_asks_again_and_replaces_nothing() {
        let temp = tempdir().expect("tempdir");
        let (addon_dir, mut database) = game_with(&temp, &["Details", "Details_DataStorage"]);
        let apply = super::wago_package_apply(sample_addon(), WagoStability::Stable);

        // The yes was to Details only: the other folder turned up since.
        let asked = asked_folders(
            apply(
                &mut database,
                &addon_dir,
                &details_zip(),
                Some(&["Details".to_string()]),
            )
            .expect("apply"),
        );
        assert_eq!(asked, ["Details", "Details_DataStorage"]);
        for folder in ["Details", "Details_DataStorage"] {
            assert!(addon_dir.join(folder).join("old.lua").exists(), "{folder}");
        }
        assert!(database.list_addons().expect("list addons").is_empty());
    }

    #[test]
    fn a_package_of_a_run_asks_before_it_reinstalls_an_addon_lemonup_installed() {
        let temp = tempdir().expect("tempdir");
        let (addon_dir, mut database) = game_with(&temp, &[]);
        let apply = super::wago_package_apply(sample_addon(), WagoStability::Stable);
        let bytes = details_zip();
        apply(&mut database, &addon_dir, &bytes, None).expect("first install");
        fs::write(addon_dir.join("Details").join("mine.lua"), "-- edited").expect("edit");

        let asked = asked_folders(apply(&mut database, &addon_dir, &bytes, None).expect("apply"));
        assert_eq!(asked, ["Details", "Details_DataStorage"]);
        assert!(addon_dir.join("Details").join("mine.lua").exists());

        let applied = apply(&mut database, &addon_dir, &bytes, Some(&asked)).expect("apply");
        assert!(matches!(applied, crate::install_run::Applied::Installed(_)));
        assert!(!addon_dir.join("Details").join("mine.lua").exists());
        assert_eq!(database.list_addons().expect("list addons").len(), 1);
    }

    #[test]
    fn a_package_of_a_run_never_takes_a_linked_addons_folder() {
        let temp = tempdir().expect("tempdir");
        // The linked addon's folder differs from the package's only in case.
        let (addon_dir, mut database) = game_with(&temp, &["details"]);
        let linked =
            lemonup_core::AddonRecord::new("Some Other Meter", "details", SourceKind::GitHub);
        database.upsert_addon(&linked).expect("linked addon");
        let apply = super::wago_package_apply(sample_addon(), WagoStability::Stable);

        // It fails without a question, and a yes that named the folder changes nothing.
        for agreed in [None, Some(vec!["Details".to_string()])] {
            let error = apply(&mut database, &addon_dir, &details_zip(), agreed.as_deref())
                .expect_err("a linked addon's folder");
            assert_eq!(error.kind, SourceErrorKind::FoldersOfLinkedAddon);
        }
        assert!(addon_dir.join("details").join("old.lua").exists());
        assert!(!addon_dir.join("Details_DataStorage").exists());
        let rows = database.list_addons().expect("list addons");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source, SourceKind::GitHub);
    }
}
