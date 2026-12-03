use crate::update::PreparedUpdate;
use crate::update_targets::ReplaceNotLinked;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use lemonup_core::{
    AddonRecord, GameFlavor, OwnedFolder, ScannedAddon, SourceKind, StateDatabase, scan_addons_dir,
};
use reqwest::{Client, Url};
use serde::Deserialize;
use time::OffsetDateTime;
use zip::ZipArchive;

use crate::archive::safe_entry_relative_path;
use crate::install_run::{Applied, InstalledPackage, PreparedInstall};
use crate::source_error::{SourceError, SourceErrorKind};

pub(crate) const API_URL: &str = "https://api.tukui.org/v1/addons";
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TukuiInstallSummary {
    pub(crate) addon_slug: String,
    pub(crate) addon_name: String,
    pub(crate) parent_folder: String,
    pub(crate) installed_folders: Vec<String>,
    pub(crate) version: Option<String>,
    pub(crate) dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TukuiUpdateSummary {
    pub(crate) addon_slug: String,
    pub(crate) addon_name: String,
    pub(crate) parent_folder: String,
    pub(crate) installed_folders: Vec<String>,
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

impl TukuiUpdateSummary {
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
pub(crate) struct TukuiRemoteVersion {
    pub(crate) source_url: Option<String>,
    pub(crate) version: Option<String>,
    /// The addon's name on TukUI, as TukUI gives it.
    pub(crate) name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct TukuiAddon {
    slug: String,
    author: String,
    name: String,
    url: String,
    version: String,
    web_url: String,
    directories: Vec<String>,
    /// Game patches the package lists as supported (for example `12.0.5`, `1.60.1`).
    #[serde(default, deserialize_with = "deserialize_patch_list")]
    patch: Vec<String>,
}

/// Lenient view of the feed's `patch` field. Anything that is not a string or a list of
/// strings is ignored so a malformed value can never break parsing of the whole feed.
#[derive(Deserialize)]
#[serde(untagged)]
enum TukuiPatchField {
    One(String),
    Many(Vec<TukuiPatchEntry>),
    Other(serde::de::IgnoredAny),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum TukuiPatchEntry {
    Text(String),
    Other(serde::de::IgnoredAny),
}

fn deserialize_patch_list<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(
        match Option::<TukuiPatchField>::deserialize(deserializer)? {
            Some(TukuiPatchField::One(value)) => vec![value],
            Some(TukuiPatchField::Many(entries)) => entries
                .into_iter()
                .filter_map(|entry| match entry {
                    TukuiPatchEntry::Text(value) => Some(value),
                    TukuiPatchEntry::Other(_) => None,
                })
                .collect(),
            Some(TukuiPatchField::Other(_)) | None => Vec::new(),
        },
    )
}

/// Parses the `major.minor` prefix of a patch string such as `1.60.1`; the patch component and
/// anything unparsable is ignored.
fn parse_patch_major_minor(patch: &str) -> Option<(u32, u32)> {
    let mut parts = patch.trim().split('.');
    let major = parts.next()?.trim().parse().ok()?;
    let minor = parts.next()?.trim().parse().ok()?;
    Some((major, minor))
}

/// Refuses a TukUI package that does not list a patch of `flavor`'s client. A package has one
/// download for every game, so its patch list is all that says which games it works in. WoW
/// Forever runs patch 1.60 or newer within major 1, and Classic Era the 1.x patches before it;
/// the other Classic clients each have a major version of their own. Retail is never refused.
fn ensure_tukui_supports_flavor(
    addon: &TukuiAddon,
    flavor: GameFlavor,
    operation: &str,
) -> Result<(), String> {
    type Runs = fn(u32, u32) -> bool;
    let (runs, patches): (Runs, &str) = match flavor {
        GameFlavor::Retail => return Ok(()),
        GameFlavor::Forever => (
            |major, minor| major == 1 && minor >= 60,
            "1.60 or newer 1.x",
        ),
        GameFlavor::ClassicEra => (|major, minor| major == 1 && minor < 60, "1.x before 1.60"),
        GameFlavor::Tbc => (|major, _| major == 2, "2.x"),
        GameFlavor::Wrath => (|major, minor| major == 3 && minor < 80, "3.x before 3.80"),
        GameFlavor::Cata => (|major, _| major == 4, "4.x"),
        GameFlavor::Mists => (|major, _| major == 5, "5.x"),
    };
    if addon
        .patch
        .iter()
        .filter_map(|patch| parse_patch_major_minor(patch))
        .any(|(major, minor)| runs(major, minor))
    {
        return Ok(());
    }
    let game = lemonup_core::profiles::game_name(flavor);
    Err(format!(
        "TukUI addon '{}' does not list {game} support (no {patches} patch); refusing to {operation} it into a {game} AddOns folder",
        addon.name
    ))
}

#[derive(Debug, Clone)]
struct TukuiFeedCache {
    fetched_at: Instant,
    addons: Vec<TukuiAddon>,
}

static TUKUI_CACHE: OnceLock<tokio::sync::Mutex<Option<TukuiFeedCache>>> = OnceLock::new();

pub(crate) fn parse_tukui_target(value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("TukUI addon target cannot be empty".to_string());
    }

    if trimmed.len() > 200 {
        return Err("TukUI addon target is too long".to_string());
    }

    if trimmed.contains("..") || trimmed.chars().any(|character| character.is_control()) {
        return Err("TukUI addon target contains forbidden characters".to_string());
    }

    if let Ok(url) = Url::parse(&crate::http::with_https(trimmed, "tukui.org")) {
        let Some(host) = url.host_str() else {
            return Err("TukUI URL is missing a host".to_string());
        };
        if !crate::http::host_is(host, "tukui.org") {
            return Err("TukUI URL must point to tukui.org".to_string());
        }
        let segments = url
            .path_segments()
            .map(|values| values.collect::<Vec<_>>())
            .unwrap_or_default();
        if let Some(slug) = segments
            .iter()
            .find_map(|segment| canonical_tukui_slug(segment))
        {
            return Ok(slug.to_string());
        }
        return Err("TukUI URL must point to the canonical ElvUI or Tukui package".to_string());
    }

    canonical_tukui_slug(trimmed)
        .map(str::to_string)
        .ok_or_else(|| {
            "Only the canonical ElvUI and Tukui targets are supported right now".to_string()
        })
}

pub(crate) async fn install_tukui_addon(
    state_database: &mut StateDatabase,
    addon_dir: &Path,
    target: &str,
    dry_run: bool,
) -> Result<TukuiInstallSummary, String> {
    install_tukui_addon_checked(state_database, addon_dir, target, dry_run, &[])
        .await
        .map_err(String::from)
}

/// `install_tukui_addon` with the error kind kept. `replace` is the list of
/// folders the person agreed to replace (see `plan_install_replacements`).
pub(crate) async fn install_tukui_addon_checked(
    state_database: &mut StateDatabase,
    addon_dir: &Path,
    target: &str,
    dry_run: bool,
    replace: &[String],
) -> Result<TukuiInstallSummary, SourceError> {
    let slug = parse_tukui_target(target)?;
    let client = build_tukui_client()?;
    let addon = resolve_tukui_addon(&client, &slug, false).await?;
    ensure_tukui_supports_flavor(&addon, GameFlavor::for_addons_dir(addon_dir), "install")?;
    let bytes = download_tukui_release_bytes(&client, &addon).await?;
    install_downloaded_tukui_addon(state_database, addon_dir, &addon, &bytes, dry_run, replace)
}

/// The network part of a TukUI install: what the feed lists, then the package, unless the
/// addon does not support the AddOns folder's `flavor`. Touches neither the database nor the
/// AddOns folder.
///
/// Applying it replaces only the folders the person said yes to. Folders in the way that
/// nobody agreed to ask first, naming them.
pub(crate) async fn prepare_tukui_install(
    client: Client,
    target: String,
    flavor: GameFlavor,
) -> Result<PreparedInstall, SourceError> {
    let slug = parse_tukui_target(&target)?;
    let addon = resolve_tukui_addon(&client, &slug, false).await?;
    ensure_tukui_supports_flavor(&addon, flavor, "install")?;
    let bytes = download_tukui_release_bytes(&client, &addon).await?;
    Ok(PreparedInstall::new(bytes, tukui_package_apply(addon)))
}

/// Applies a downloaded TukUI package of `addon`, for [`prepare_tukui_install`]. Its last
/// argument is the folders the person said yes to replacing, `None` when nobody was asked.
fn tukui_package_apply(
    addon: TukuiAddon,
) -> impl Fn(&mut StateDatabase, &Path, &[u8], Option<&[String]>) -> Result<Applied, SourceError>
+ Send
+ 'static {
    move |database, addon_dir, bytes, agreed| {
        let installed = install_downloaded_tukui_addon(
            database,
            addon_dir,
            &addon,
            bytes,
            false,
            agreed.unwrap_or_default(),
        )
        .map(|summary| InstalledPackage {
            name: summary.addon_name,
            parent_folder: summary.parent_folder,
            folders: summary.installed_folders,
            warning: None,
        });
        Applied::from_install(installed, &addon.name)
    }
}

pub(crate) async fn fetch_tukui_remote_version(
    client: &Client,
    addon: &AddonRecord,
) -> Result<TukuiRemoteVersion, SourceError> {
    let slug = resolve_tracked_tukui_target(addon)?;
    let entry = resolve_tukui_addon(client, &slug, false).await?;
    Ok(TukuiRemoteVersion {
        source_url: Some(entry.web_url.clone()),
        version: Some(entry.version.clone()),
        name: Some(entry.name.clone()),
    })
}

/// The network part of a TukUI update: what the feed lists, then the package unless nothing
/// needs installing or the addon does not support the AddOns folder's `flavor`. Touches
/// neither the database nor the AddOns folder.
pub(crate) async fn prepare_tukui_update(
    client: Client,
    tracked: AddonRecord,
    flavor: GameFlavor,
    force: bool,
    dry_run: bool,
) -> Result<PreparedUpdate, crate::source_error::SourceError> {
    if tracked.source != SourceKind::Tukui {
        return Err(format!("addon '{}' is not linked to TukUI", tracked.folder).into());
    }

    let slug = resolve_tracked_tukui_target(&tracked)?;
    let addon = resolve_tukui_addon(&client, &slug, false).await?;
    let plan = plan_tukui_update(&tracked, &addon, flavor, force, dry_run)?;
    if let TukuiUpdatePlan::UpToDate(summary) = plan {
        return Ok(PreparedUpdate::Skipped {
            outcome: summary.outcome(),
            source_url: Some(addon.web_url),
            source_name: Some(addon.name),
        });
    }

    let bytes = download_tukui_release_bytes(&client, &addon).await?;
    Ok(PreparedUpdate::downloaded(
        bytes,
        move |database, addon_dir, tracked, bytes, agree, dry_run| {
            update_downloaded_tukui_addon(
                database, addon_dir, tracked, &addon, bytes, agree, dry_run,
            )
            .map(TukuiUpdateSummary::outcome)
        },
    ))
}

enum TukuiUpdatePlan {
    UpToDate(TukuiUpdateSummary),
    Download,
}

/// Decides whether an update needs a download. The up-to-date comparison runs first so an
/// already current addon reports up to date; the flavor support check then gates any download.
fn plan_tukui_update(
    tracked: &AddonRecord,
    addon: &TukuiAddon,
    flavor: GameFlavor,
    force: bool,
    dry_run: bool,
) -> Result<TukuiUpdatePlan, String> {
    let remote_version = Some(addon.version.clone());

    let remote_older = !force
        && crate::update::remote_is_older(tracked.version.as_deref(), remote_version.as_deref());
    if remote_older
        || (!force && versions_match(tracked.version.as_deref(), remote_version.as_deref()))
    {
        return Ok(TukuiUpdatePlan::UpToDate(TukuiUpdateSummary {
            addon_slug: addon.slug.clone(),
            addon_name: addon.name.clone(),
            parent_folder: canonical_parent_folder(&addon.slug).to_string(),
            installed_folders: canonical_install_folders(&addon.slug),
            previous_version: tracked.version.clone(),
            remote_version,
            updated: false,
            remote_older,
            dry_run,
            not_linked: Vec::new(),
        }));
    }

    ensure_tukui_supports_flavor(addon, flavor, "update")?;
    Ok(TukuiUpdatePlan::Download)
}

/// The canonical TukUI packages (ElvUI, Tukui) that support `flavor`, fresh from the feed, for
/// "find your addons online".
pub(crate) async fn fetch_tukui_packages(
    flavor: GameFlavor,
) -> Result<Vec<lemonup_core::find::TukuiPackage>, SourceError> {
    let client = build_tukui_client()?;
    let addons = fetch_tukui_addons(&client, true).await?;
    Ok(tukui_packages_for(addons, flavor))
}

/// The canonical TukUI packages that support `flavor`, from the feed LemonUp keeps, for
/// Install's suggestions.
pub(crate) async fn tukui_suggestions(
    flavor: GameFlavor,
) -> Result<Vec<lemonup_core::find::TukuiPackage>, SourceError> {
    let client = build_tukui_client()?;
    let addons = fetch_tukui_addons(&client, false).await?;
    Ok(tukui_packages_for(addons, flavor))
}

fn tukui_packages_for(
    addons: Vec<TukuiAddon>,
    flavor: GameFlavor,
) -> Vec<lemonup_core::find::TukuiPackage> {
    addons
        .into_iter()
        .filter(|addon| canonical_tukui_slug(&addon.slug).is_some())
        .filter(|addon| ensure_tukui_supports_flavor(addon, flavor, "link").is_ok())
        .map(|addon| lemonup_core::find::TukuiPackage {
            id: addon.slug,
            name: addon.name,
            version: addon.version,
            web_url: addon.web_url,
            author: Some(addon.author).filter(|author| !author.trim().is_empty()),
            directories: addon.directories,
        })
        .collect()
}

fn build_tukui_client() -> Result<Client, String> {
    crate::http::client_builder()
        .build()
        .map_err(|error| error.to_string())
}

async fn resolve_tukui_addon(
    client: &Client,
    slug: &str,
    force_refresh: bool,
) -> Result<TukuiAddon, SourceError> {
    let addons = fetch_tukui_addons(client, force_refresh).await?;
    addons
        .into_iter()
        .find(|addon| {
            addon.slug.eq_ignore_ascii_case(slug) || addon.name.eq_ignore_ascii_case(slug)
        })
        .ok_or_else(|| {
            SourceError::new(
                SourceErrorKind::NotFound,
                format!("could not find canonical TukUI package '{slug}' in the TukUI API feed"),
            )
        })
}

async fn fetch_tukui_addons(
    client: &Client,
    force_refresh: bool,
) -> Result<Vec<TukuiAddon>, SourceError> {
    let cache = TUKUI_CACHE.get_or_init(|| tokio::sync::Mutex::new(None));
    cached_feed(cache, force_refresh, || async {
        crate::source_pause::guard(SourceKind::Tukui)?;
        let response = client
            .get(API_URL)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(SourceError::from_keyless_reqwest)?;
        let response = crate::http::ensure_success(
            response,
            SourceKind::Tukui,
            SourceError::from_keyless_reqwest,
        )?;

        response
            .json::<Vec<TukuiAddon>>()
            .await
            .map_err(SourceError::from_keyless_reqwest)
    })
    .await
}

/// The feed from `cache` while it is fresh, otherwise from `fetch`, which is then stored.
/// The lock is held while `fetch` runs, so checks that start together on a cold cache wait
/// for one download instead of each sending their own. `force_refresh` always fetches.
async fn cached_feed<Fut>(
    cache: &tokio::sync::Mutex<Option<TukuiFeedCache>>,
    force_refresh: bool,
    fetch: impl FnOnce() -> Fut,
) -> Result<Vec<TukuiAddon>, SourceError>
where
    Fut: Future<Output = Result<Vec<TukuiAddon>, SourceError>>,
{
    let mut guard = cache.lock().await;
    if !force_refresh
        && let Some(existing) = guard.as_ref()
        && existing.fetched_at.elapsed() < CACHE_TTL
    {
        return Ok(existing.addons.clone());
    }

    let addons = fetch().await?;
    *guard = Some(TukuiFeedCache {
        fetched_at: Instant::now(),
        addons: addons.clone(),
    });
    Ok(addons)
}

async fn download_tukui_release_bytes(
    client: &Client,
    addon: &TukuiAddon,
) -> Result<Vec<u8>, SourceError> {
    let download_url = validate_tukui_download_url(&addon.url)?;
    crate::source_pause::guard(SourceKind::Tukui)?;
    let response = client
        .get(download_url)
        .header(reqwest::header::ACCEPT, "application/octet-stream")
        .send()
        .await
        .map_err(SourceError::from_keyless_reqwest)?;
    let response =
        crate::http::follow_download_redirects(response, SourceError::from_keyless_reqwest).await?;
    crate::http::ensure_success(
        response,
        SourceKind::Tukui,
        SourceError::from_keyless_reqwest,
    )?
    .bytes()
    .await
    .map(|bytes| bytes.to_vec())
    .map_err(SourceError::from_keyless_reqwest)
}

fn install_downloaded_tukui_addon(
    state_database: &mut StateDatabase,
    addon_dir: &Path,
    addon: &TukuiAddon,
    archive_bytes: &[u8],
    dry_run: bool,
    replace: &[String],
) -> Result<TukuiInstallSummary, SourceError> {
    let temp_root = create_temp_work_dir("tukui-install")?;
    let zip_path = temp_root.join("package.zip");
    let extract_root = temp_root.join("extract");
    let outcome = (|| -> Result<TukuiInstallSummary, SourceError> {
        fs::write(&zip_path, archive_bytes).map_err(|error| error.to_string())?;
        extract_zip_archive(&zip_path, &extract_root)?;

        let layout = inspect_tukui_package_layout(&extract_root, addon)?;
        let scanned = scan_addons_dir(&layout.source_root, GameFlavor::for_addons_dir(addon_dir))
            .map_err(|error| error.to_string())?;
        let parent_metadata = scanned
            .iter()
            .find(|candidate| candidate.folder == layout.parent_folder)
            .ok_or_else(|| {
                format!(
                    "TukUI package for '{}' did not yield a scannable parent folder '{}'",
                    addon.name, layout.parent_folder
                )
            })?;

        // Planned before a dry run returns as well, so it never says an install would work
        // that is then refused. This only reads the list and the AddOns folder.
        // Only folders on `replace` that are not linked are taken over.
        let replaced = crate::update_targets::plan_install_replacements(
            state_database,
            addon_dir,
            &layout.folders,
            &layout.parent_folder,
            replace,
            None,
        )?;
        if dry_run {
            return Ok(TukuiInstallSummary {
                addon_slug: addon.slug.clone(),
                addon_name: addon.name.clone(),
                parent_folder: layout.parent_folder,
                installed_folders: layout.folders,
                version: Some(addon.version.clone()),
                dry_run: true,
            });
        }
        let record = build_managed_tukui_record(addon, parent_metadata, &layout.folders);
        // The user's TOC overrides go into the staged copies before anything live moves.
        let toc_overrides = crate::update_targets::stored_toc_overrides(state_database, &record)?;
        let swap = crate::update_targets::swap_with_toc_overrides(
            addon_dir,
            &layout.source_root,
            &layout.folders,
            &replaced,
            &toc_overrides,
        )?;

        if let Err(error) = state_database.record_managed_addon(&record) {
            return Err(swap.abort(error.to_string()).into());
        }
        swap.commit();

        Ok(TukuiInstallSummary {
            addon_slug: addon.slug.clone(),
            addon_name: addon.name.clone(),
            parent_folder: layout.parent_folder,
            installed_folders: layout.folders,
            version: Some(addon.version.clone()),
            dry_run: false,
        })
    })();

    let _ = fs::remove_dir_all(&temp_root);
    outcome
}

fn update_downloaded_tukui_addon(
    state_database: &mut StateDatabase,
    addon_dir: &Path,
    tracked: &AddonRecord,
    addon: &TukuiAddon,
    archive_bytes: &[u8],
    agree: ReplaceNotLinked<'_>,
    dry_run: bool,
) -> Result<TukuiUpdateSummary, String> {
    let temp_root = create_temp_work_dir("tukui-update")?;
    let zip_path = temp_root.join("package.zip");
    let extract_root = temp_root.join("extract");
    let previous_version = tracked.version.clone();

    let outcome = (|| {
        fs::write(&zip_path, archive_bytes).map_err(|error| error.to_string())?;
        extract_zip_archive(&zip_path, &extract_root)?;

        let layout = inspect_tukui_package_layout(&extract_root, addon)?;
        if layout.parent_folder != tracked.folder {
            return Err(format!(
                "TukUI update for '{}' resolved parent '{}' but linked addon folder is '{}'",
                addon.name, layout.parent_folder, tracked.folder
            ));
        }

        let scanned = scan_addons_dir(&layout.source_root, GameFlavor::for_addons_dir(addon_dir))
            .map_err(|error| error.to_string())?;
        let parent_metadata = scanned
            .iter()
            .find(|candidate| candidate.folder == layout.parent_folder)
            .ok_or_else(|| {
                format!(
                    "updated TukUI package for '{}' did not yield a scannable parent folder '{}'",
                    addon.name, layout.parent_folder
                )
            })?;

        // Parent plus owned folders (authoritative ownership only) and any package folders
        // agreed to take over from manual rows; refuses folders of other tracked addons.
        let plan = crate::update_targets::plan_update_replacements(
            state_database,
            addon_dir,
            tracked,
            &layout.folders,
            agree,
        )?;
        let managed_folders = plan.replaced;
        // A package that would replace "Not linked" folders nobody agreed to changes nothing.
        let held = !plan.not_linked.is_empty();

        if dry_run || held {
            return Ok(TukuiUpdateSummary {
                addon_slug: addon.slug.clone(),
                addon_name: addon.name.clone(),
                parent_folder: layout.parent_folder,
                installed_folders: layout.folders,
                previous_version,
                remote_version: Some(addon.version.clone()),
                updated: !held,
                remote_older: false,
                dry_run,
                not_linked: plan.not_linked,
            });
        }

        let record = build_managed_tukui_record(addon, parent_metadata, &layout.folders);
        // Stage, move aside and place by same-volume rename; any failure restores the old
        // folders before the error is returned.
        // The user's TOC overrides go into the staged copies before anything live moves.
        let toc_overrides = crate::update_targets::stored_toc_overrides(state_database, &record)?;
        let swap = crate::update_targets::swap_with_toc_overrides(
            addon_dir,
            &layout.source_root,
            &layout.folders,
            &managed_folders,
            &toc_overrides,
        )?;

        if let Err(error) = state_database.record_managed_addon(&record) {
            return Err(swap.abort(error.to_string()));
        }
        swap.commit();

        Ok(TukuiUpdateSummary {
            addon_slug: addon.slug.clone(),
            addon_name: addon.name.clone(),
            parent_folder: layout.parent_folder,
            installed_folders: layout.folders,
            previous_version,
            remote_version: Some(addon.version.clone()),
            updated: true,
            remote_older: false,
            dry_run: false,
            not_linked: Vec::new(),
        })
    })();

    let _ = fs::remove_dir_all(&temp_root);
    outcome
}

#[derive(Debug, Clone)]
struct TukuiPackageLayout {
    source_root: PathBuf,
    parent_folder: String,
    folders: Vec<String>,
}

fn inspect_tukui_package_layout(
    root: &Path,
    addon: &TukuiAddon,
) -> Result<TukuiPackageLayout, String> {
    let expected_folders = canonical_install_folders(&addon.slug);
    let source_root = resolve_expected_source_root(root, &expected_folders)?;
    let parent_folder = canonical_parent_folder(&addon.slug).to_string();
    for folder in &expected_folders {
        if !source_root.join(folder).exists() {
            return Err(format!(
                "TukUI package for '{}' is missing expected folder '{}'",
                addon.name, folder
            ));
        }
    }
    Ok(TukuiPackageLayout {
        source_root,
        parent_folder,
        folders: expected_folders,
    })
}

fn resolve_expected_source_root(
    root: &Path,
    expected_folders: &[String],
) -> Result<PathBuf, String> {
    if expected_folders
        .iter()
        .all(|folder| root.join(folder).exists())
    {
        return Ok(root.to_path_buf());
    }

    let first_level_dirs = fs::read_dir(root)
        .map_err(|error| error.to_string())?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            entry
                .file_type()
                .ok()
                .filter(|file_type| file_type.is_dir())
                .map(|_| entry.path())
        })
        .collect::<Vec<_>>();

    if first_level_dirs.len() == 1 {
        let nested_root = first_level_dirs[0].clone();
        if expected_folders
            .iter()
            .all(|folder| nested_root.join(folder).exists())
        {
            return Ok(nested_root);
        }
    }

    Err(
        "no top-level TukUI addon folders matching the canonical package layout were found"
            .to_string(),
    )
}

fn build_managed_tukui_record(
    addon: &TukuiAddon,
    parent_metadata: &ScannedAddon,
    installed_folders: &[String],
) -> AddonRecord {
    let mut record = AddonRecord::new(
        parent_metadata.name.clone(),
        parent_metadata.folder.clone(),
        SourceKind::Tukui,
    );
    record.kind = parent_metadata.kind;
    record.flavor = parent_metadata.flavor;
    record.version = Some(addon.version.clone()).or_else(|| parent_metadata.version.clone());
    record.author = Some(addon.author.clone()).or_else(|| parent_metadata.author.clone());
    record.interface = parent_metadata.interface.clone();
    record.source_url = Some(addon.web_url.clone());
    record.required_deps = parent_metadata.required_deps.clone();
    record.optional_deps = parent_metadata.optional_deps.clone();
    record.embedded_libs = parent_metadata.embedded_libs.clone();
    record.remote_version = Some(addon.version.clone());
    record.source_name = lemonup_core::domain::source_name(&addon.name);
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

fn resolve_tracked_tukui_target(addon: &AddonRecord) -> Result<String, String> {
    addon
        .source_url
        .as_deref()
        .and_then(|value| parse_tukui_target(value).ok())
        .or_else(|| parse_tukui_target(&addon.folder).ok())
        .or_else(|| parse_tukui_target(&addon.name).ok())
        .ok_or_else(|| {
            format!(
                "linked TukUI addon '{}' does not resolve to the canonical ElvUI or Tukui package",
                addon.folder
            )
        })
}

fn canonical_tukui_slug(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "elvui" => Some("elvui"),
        "tukui" => Some("tukui"),
        _ => None,
    }
}

fn canonical_parent_folder(slug: &str) -> &'static str {
    match slug {
        "elvui" => "ElvUI",
        "tukui" => "Tukui",
        _ => unreachable!("canonical targets only"),
    }
}

fn canonical_install_folders(slug: &str) -> Vec<String> {
    match slug {
        "elvui" => vec![
            "ElvUI".to_string(),
            "ElvUI_Libraries".to_string(),
            "ElvUI_Options".to_string(),
        ],
        "tukui" => vec!["Tukui".to_string()],
        _ => unreachable!("canonical targets only"),
    }
}

fn validate_tukui_download_url(value: &str) -> Result<Url, String> {
    let parsed = Url::parse(value).map_err(|error| error.to_string())?;
    let Some(host) = parsed.host_str() else {
        return Err("TukUI download URL is missing a host".to_string());
    };
    if !crate::http::host_is(host, "tukui.org") {
        return Err("TukUI download URL must stay on a tukui.org host".to_string());
    }
    if parsed.scheme() != "https" {
        return Err("TukUI download URL must use https".to_string());
    }
    Ok(parsed)
}

fn versions_match(installed: Option<&str>, remote: Option<&str>) -> bool {
    match (installed, remote) {
        (Some(left), Some(right)) => normalize_version(left) == normalize_version(right),
        _ => false,
    }
}

fn normalize_version(value: &str) -> String {
    let trimmed = value.trim();
    let normalized = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .filter(|rest| rest.chars().next().is_some_and(|ch| ch.is_ascii_digit()))
        .unwrap_or(trimmed);
    normalized.to_ascii_lowercase()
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

/// A fresh, uniquely named work directory under the system temp dir; the caller removes it.
///
/// `tempfile` creates it atomically with a random suffix, so parallel operations (and tests)
/// can never share one. A millisecond-timestamp name with an `exists()` check could hand the
/// same directory to two callers in the same millisecond, and one would delete the other's
/// extracted package.
fn create_temp_work_dir(prefix: &str) -> Result<PathBuf, String> {
    tempfile::Builder::new()
        .prefix(&format!("lemonup-{prefix}-"))
        .tempdir()
        .map(tempfile::TempDir::keep)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::{
        TukuiAddon, TukuiUpdatePlan, build_managed_tukui_record, canonical_install_folders,
        ensure_tukui_supports_flavor, inspect_tukui_package_layout, parse_tukui_target,
        plan_tukui_update, update_downloaded_tukui_addon, validate_tukui_download_url,
        versions_match,
    };
    use lemonup_core::{AddonRecord, OwnedFolder, SourceKind, StateDatabase};
    use tempfile::tempdir;

    /// Checks of ElvUI and Tukui that start together on a cold cache download the feed once;
    /// a forced refresh downloads it again.
    #[tokio::test]
    async fn checks_that_start_together_share_one_feed_download() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let cache = tokio::sync::Mutex::new(None);
        let fetches = AtomicUsize::new(0);
        let fetch = || async {
            fetches.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            Ok(Vec::<TukuiAddon>::new())
        };

        let (first, second) = tokio::join!(
            super::cached_feed(&cache, false, fetch),
            super::cached_feed(&cache, false, fetch),
        );
        first.expect("first");
        second.expect("second");
        assert_eq!(fetches.load(Ordering::SeqCst), 1);

        super::cached_feed(&cache, true, fetch)
            .await
            .expect("forced");
        assert_eq!(fetches.load(Ordering::SeqCst), 2);
        super::cached_feed(&cache, false, fetch)
            .await
            .expect("cached");
        assert_eq!(fetches.load(Ordering::SeqCst), 2);
    }

    /// A failed download is not kept: the next call downloads again, and a failed forced
    /// refresh leaves the last good feed in place.
    #[tokio::test]
    async fn a_failed_feed_download_is_not_cached() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let elvui = TukuiAddon {
            slug: "elvui".to_string(),
            author: "Elv".to_string(),
            name: "ElvUI".to_string(),
            url: "https://api.tukui.org/v1/download/elvui".to_string(),
            version: "13.80".to_string(),
            web_url: "https://tukui.org/elvui".to_string(),
            directories: vec!["ElvUI".to_string()],
            patch: Vec::new(),
        };
        let cache = tokio::sync::Mutex::new(None);
        let fetches = AtomicUsize::new(0);
        let failing = || async {
            fetches.fetch_add(1, Ordering::SeqCst);
            Err(crate::source_error::SourceError::new(
                crate::source_error::SourceErrorKind::NoConnection,
                "offline",
            ))
        };
        let working = || async {
            fetches.fetch_add(1, Ordering::SeqCst);
            Ok(vec![elvui.clone()])
        };
        let slugs =
            |feed: Vec<TukuiAddon>| feed.into_iter().map(|addon| addon.slug).collect::<Vec<_>>();

        super::cached_feed(&cache, false, failing)
            .await
            .expect_err("offline");
        assert!(cache.lock().await.is_none());
        let feed = super::cached_feed(&cache, false, working)
            .await
            .expect("online");
        assert_eq!(slugs(feed), ["elvui"]);
        assert_eq!(fetches.load(Ordering::SeqCst), 2);

        super::cached_feed(&cache, true, failing)
            .await
            .expect_err("forced and offline");
        assert_eq!(fetches.load(Ordering::SeqCst), 3);
        let feed = super::cached_feed(&cache, false, failing)
            .await
            .expect("the good feed is still cached");
        assert_eq!(slugs(feed), ["elvui"]);
        assert_eq!(fetches.load(Ordering::SeqCst), 3);
    }

    fn build_zip(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default();
            for (path, body) in entries {
                zip.start_file(path, options).expect("start file");
                use std::io::Write;
                zip.write_all(body.as_bytes()).expect("write body");
            }
            zip.finish().expect("finish zip");
        }
        cursor.into_inner()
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
        std::fs::create_dir_all(&addon_dir).expect("create addon dir");
        let mut database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");
        let mut addon = forever_addon_with_patch(&[]);
        addon.slug = "tukui".to_string();
        addon.name = "Tukui".to_string();
        addon.directories = vec!["Tukui".to_string()];
        let bytes = build_zip(&[(
            "Tukui/Tukui.toc",
            "## Title: Tukui\n## Version: 15.08\n## Interface: 120105\n",
        )]);
        let dry_run = |database: &mut StateDatabase| {
            super::install_downloaded_tukui_addon(database, &addon_dir, &addon, &bytes, true, &[])
        };

        // With nothing in the way it says what it would install, and installs nothing.
        let summary = dry_run(&mut database).expect("dry run");
        assert!(summary.dry_run);
        assert!(!addon_dir.join("Tukui").exists());
        assert!(database.list_addons().expect("list").is_empty());

        // A Not linked folder in the way: the real install would ask first.
        std::fs::create_dir_all(addon_dir.join("Tukui")).expect("not linked copy");
        std::fs::write(addon_dir.join("Tukui").join("old.lua"), "-- old").expect("old file");
        let refused = dry_run(&mut database).expect_err("folder in the way");
        assert_eq!(refused.kind, SourceErrorKind::FoldersInTheWay);
        assert!(addon_dir.join("Tukui").join("old.lua").exists());
        assert!(!addon_dir.join("Tukui").join("Tukui.toc").exists());
        assert!(database.list_addons().expect("list").is_empty());

        // A folder of a linked addon: the real install refuses, so the dry run does too.
        let linked = AddonRecord::new("Tukui", "Tukui", SourceKind::Tukui);
        database.upsert_addon(&linked).expect("linked addon");
        let refused = dry_run(&mut database).expect_err("folder of a linked addon");
        assert_eq!(refused.kind, SourceErrorKind::FoldersOfLinkedAddon);
        assert_eq!(
            refused
                .clash
                .expect("clash")
                .installed
                .map(|installed| installed.folder),
            Some("Tukui".to_string())
        );
        assert!(addon_dir.join("Tukui").join("old.lua").exists());
        assert!(!addon_dir.join("Tukui").join("Tukui.toc").exists());
        assert_eq!(database.list_addons().expect("list").len(), 1);
    }

    #[test]
    fn forever_requires_a_1_60_patch_entry() {
        let mut addon: TukuiAddon = serde_json::from_str(
            r#"{
                "slug": "elvui",
                "author": "Elv",
                "name": "ElvUI",
                "url": "https://api.tukui.org/v1/download/elvui/token",
                "version": "15.08",
                "web_url": "https://tukui.org/elvui",
                "directories": ["ElvUI", "ElvUI_Libraries", "ElvUI_Options"],
                "patch": ["12.0.5", "1.60.1", "5.5.4", "1.15.9"]
            }"#,
        )
        .expect("parse feed entry");
        assert!(
            ensure_tukui_supports_flavor(&addon, lemonup_core::GameFlavor::Forever, "install")
                .is_ok()
        );

        addon.patch = vec!["12.0.5".to_string(), "5.5.4".to_string()];
        let error =
            ensure_tukui_supports_flavor(&addon, lemonup_core::GameFlavor::Forever, "install")
                .expect_err("missing 1.60 patch");
        assert!(error.contains("ElvUI"));
        assert!(error.contains("does not list WoW Forever support"));
        assert!(
            ensure_tukui_supports_flavor(&addon, lemonup_core::GameFlavor::Retail, "install")
                .is_ok()
        );
    }

    #[test]
    fn each_classic_game_needs_a_patch_of_its_own() {
        use lemonup_core::GameFlavor;
        let listing = |patches: &[&str]| forever_addon_with_patch(patches);
        let allowed = |patches: &[&str], flavor| {
            ensure_tukui_supports_flavor(&listing(patches), flavor, "install").is_ok()
        };
        for (flavor, own, others) in [
            (
                GameFlavor::ClassicEra,
                "1.15.9",
                ["1.60.1", "2.5.6", "5.5.4"],
            ),
            (GameFlavor::Tbc, "2.5.6", ["1.15.9", "3.4.5", "12.0.5"]),
            (GameFlavor::Wrath, "3.4.5", ["3.80.2", "2.5.6", "4.4.2"]),
            (GameFlavor::Cata, "4.4.2", ["3.4.5", "5.5.4", "1.15.9"]),
            (GameFlavor::Mists, "5.5.4", ["4.4.2", "1.60.1", "12.0.5"]),
        ] {
            assert!(allowed(&[own], flavor), "{flavor:?} takes {own}");
            assert!(allowed(&["12.0.5", own], flavor), "{flavor:?} in a list");
            assert!(!allowed(&others, flavor), "{flavor:?} refuses {others:?}");
        }
        assert!(!allowed(&["1.15.9"], GameFlavor::Forever));

        let error = ensure_tukui_supports_flavor(&listing(&["12.0.5"]), GameFlavor::Tbc, "update")
            .expect_err("no 2.x patch");
        assert!(
            error.contains("does not list TBC Anniversary support (no 2.x patch)"),
            "{error}"
        );
        assert!(error.contains("refusing to update it into a TBC Anniversary AddOns folder"));
    }

    #[test]
    fn find_offers_only_canonical_packages_for_the_game_version() {
        let mut plugin = forever_addon_with_patch(&["1.60.1"]);
        plugin.slug = "elvui-windtools".to_string();
        let addons = vec![
            forever_addon_with_patch(&["1.60.1"]),
            forever_addon_with_patch(&["12.0.5"]),
            plugin,
        ];

        let forever = super::tukui_packages_for(addons.clone(), lemonup_core::GameFlavor::Forever);
        let retail = super::tukui_packages_for(addons, lemonup_core::GameFlavor::Retail);

        assert_eq!(forever.len(), 1);
        assert_eq!(forever[0].id, "elvui");
        assert_eq!(forever[0].directories, ["ElvUI"]);
        assert_eq!(retail.len(), 2);
    }

    fn forever_addon_with_patch(patch: &[&str]) -> TukuiAddon {
        let mut addon: TukuiAddon = serde_json::from_str(
            r#"{"slug": "elvui", "author": "Elv", "name": "ElvUI", "url": "u",
                "version": "15.08", "web_url": "w", "directories": ["ElvUI"]}"#,
        )
        .expect("parse feed entry");
        addon.patch = patch.iter().map(|value| value.to_string()).collect();
        addon
    }

    #[test]
    fn forever_accepts_1_60_or_newer_1x_patches() {
        let forever = lemonup_core::GameFlavor::Forever;
        for patch in [
            &["1.61.0"][..],
            &["1.60"][..],
            &["12.0.5", "1.75.2"][..],
            &["not-a-patch", " 1.60.1 "][..],
        ] {
            assert!(
                ensure_tukui_supports_flavor(&forever_addon_with_patch(patch), forever, "install")
                    .is_ok(),
                "{patch:?} should be accepted"
            );
        }

        for patch in [
            &["1.15.9"][..],
            &["2.60.0", "12.0.5"][..],
            &["1", "garbage", ""][..],
            &[][..],
        ] {
            assert!(
                ensure_tukui_supports_flavor(&forever_addon_with_patch(patch), forever, "install")
                    .is_err(),
                "{patch:?} should be rejected"
            );
        }
    }

    #[test]
    fn tukui_patch_ignores_non_string_entries_and_values() {
        let feed: Vec<TukuiAddon> = serde_json::from_str(
            r#"[
                {"slug": "tukui", "author": "Tukz", "name": "Tukui", "url": "u", "version": "1",
                 "web_url": "w", "directories": ["Tukui"],
                 "patch": ["12.0.5", 7, null, {"a": 1}, ["1.60.1"], "1.60.2", 1.5]},
                {"slug": "elvui", "author": "Elv", "name": "ElvUI", "url": "u", "version": "2",
                 "web_url": "w", "directories": ["ElvUI"], "patch": null},
                {"slug": "weird", "author": "W", "name": "Weird", "url": "u", "version": "3",
                 "web_url": "w", "directories": ["Weird"], "patch": {"unexpected": true}},
                {"slug": "number", "author": "N", "name": "Number", "url": "u", "version": "4",
                 "web_url": "w", "directories": ["Number"], "patch": 12}
            ]"#,
        )
        .expect("a weird patch field must not break the feed");

        assert_eq!(feed.len(), 4);
        assert_eq!(
            feed[0].patch,
            vec!["12.0.5".to_string(), "1.60.2".to_string()]
        );
        assert!(feed[1].patch.is_empty());
        assert!(feed[2].patch.is_empty());
        assert!(feed[3].patch.is_empty());

        let retail = lemonup_core::GameFlavor::Retail;
        for addon in &feed {
            assert!(ensure_tukui_supports_flavor(addon, retail, "install").is_ok());
        }
    }

    #[test]
    fn tukui_update_reports_up_to_date_before_forever_support_check() {
        let forever = lemonup_core::GameFlavor::Forever;
        let unsupported = forever_addon_with_patch(&["12.0.5"]);
        let mut tracked = AddonRecord::new("ElvUI", "ElvUI", SourceKind::Tukui);
        tracked.version = Some("v15.08".to_string());

        match plan_tukui_update(&tracked, &unsupported, forever, false, false)
            .expect("up to date must not error")
        {
            TukuiUpdatePlan::UpToDate(summary) => {
                assert!(!summary.updated);
                assert_eq!(summary.remote_version.as_deref(), Some("15.08"));
            }
            TukuiUpdatePlan::Download => panic!("expected up to date"),
        }

        // An outdated record still refuses before any download.
        tracked.version = Some("15.01".to_string());
        let error = plan_tukui_update(&tracked, &unsupported, forever, false, false)
            .err()
            .expect("unsupported addon must refuse");
        assert!(error.contains("does not list WoW Forever support"));

        // Force skips the up-to-date shortcut and must still be refused.
        tracked.version = Some("15.08".to_string());
        assert!(plan_tukui_update(&tracked, &unsupported, forever, true, false).is_err());

        let supported = forever_addon_with_patch(&["1.61.0"]);
        tracked.version = Some("15.01".to_string());
        assert!(matches!(
            plan_tukui_update(&tracked, &supported, forever, false, false),
            Ok(TukuiUpdatePlan::Download)
        ));
    }

    #[test]
    fn tukui_patch_accepts_string_or_missing_field() {
        let single: TukuiAddon = serde_json::from_str(
            r#"{"slug": "tukui", "author": "Tukz", "name": "Tukui", "url": "u", "version": "1",
                "web_url": "w", "directories": ["Tukui"], "patch": "1.60.1"}"#,
        )
        .expect("parse single patch");
        assert_eq!(single.patch, vec!["1.60.1".to_string()]);

        let missing: TukuiAddon = serde_json::from_str(
            r#"{"slug": "tukui", "author": "Tukz", "name": "Tukui", "url": "u", "version": "1",
                "web_url": "w", "directories": ["Tukui"]}"#,
        )
        .expect("parse missing patch");
        assert!(missing.patch.is_empty());
    }

    #[test]
    fn every_tukui_pick_on_the_real_known_addons_list_parses_back_to_its_slug() {
        let mut entries = 0;
        for addon in lemonup_core::known_addons::known_addons() {
            let lemonup_core::known_addons::KnownSource::Tukui { slug } = &addon.source else {
                continue;
            };
            entries += 1;
            assert_eq!(
                parse_tukui_target(slug).as_deref(),
                Ok(slug.as_str()),
                "{slug}"
            );
            let link = format!("https://tukui.org/{slug}");
            assert_eq!(
                parse_tukui_target(&link).as_deref(),
                Ok(slug.as_str()),
                "{link}"
            );
        }
        assert!(entries > 0);
    }

    #[test]
    fn parse_tukui_target_accepts_canonical_names_and_urls() {
        assert_eq!(parse_tukui_target("ElvUI").expect("elvui"), "elvui");
        assert_eq!(
            parse_tukui_target("https://tukui.org/tukui").expect("url"),
            "tukui"
        );
        assert_eq!(
            parse_tukui_target("https://api.tukui.org/v1/download/elvui/token")
                .expect("download url"),
            "elvui"
        );
        // Without `https://`.
        assert_eq!(parse_tukui_target("tukui.org/elvui").expect("url"), "elvui");
        assert!(parse_tukui_target("example.com/elvui").is_err());
        // A site whose name only ends like TukUI's is another site.
        assert!(parse_tukui_target("https://nottukui.org/elvui").is_err());
        assert!(parse_tukui_target("details").is_err());
    }

    #[test]
    fn a_download_link_is_https_on_tukui_org_or_a_part_of_it() {
        for link in [
            "https://api.tukui.org/v1/download/elvui/token",
            "https://tukui.org/download/elvui.zip",
            "https://API.TUKUI.ORG/v1/download/elvui/token",
        ] {
            assert!(validate_tukui_download_url(link).is_ok(), "{link}");
        }
        for link in [
            "http://api.tukui.org/v1/download/elvui/token",
            "https://nottukui.org/v1/download/elvui/token",
            "https://tukui.org.example.com/v1/download/elvui/token",
            "https://example.com/tukui.org/elvui.zip",
            "https://api.tukui.org@example.com/elvui.zip",
            "ftp://api.tukui.org/v1/download/elvui/token",
        ] {
            assert!(validate_tukui_download_url(link).is_err(), "{link}");
        }
    }

    #[test]
    fn inspect_tukui_layout_accepts_single_wrapper_directory() {
        let temp = tempdir().expect("tempdir");
        let root = temp.path().join("extract");
        std::fs::create_dir_all(root.join("wrapper").join("ElvUI")).expect("create parent");
        std::fs::create_dir_all(root.join("wrapper").join("ElvUI_Libraries")).expect("create lib");
        std::fs::create_dir_all(root.join("wrapper").join("ElvUI_Options")).expect("create opts");

        let addon = super::TukuiAddon {
            slug: "elvui".to_string(),
            author: "Elv".to_string(),
            name: "ElvUI".to_string(),
            url: "https://api.tukui.org/v1/download/elvui/token".to_string(),
            version: "1.0.0".to_string(),
            web_url: "https://tukui.org/elvui".to_string(),
            directories: canonical_install_folders("elvui"),
            patch: Vec::new(),
        };

        let layout = inspect_tukui_package_layout(&root, &addon).expect("layout");
        assert_eq!(layout.parent_folder, "ElvUI");
        assert_eq!(
            layout.folders,
            vec![
                "ElvUI".to_string(),
                "ElvUI_Libraries".to_string(),
                "ElvUI_Options".to_string()
            ]
        );
    }

    #[test]
    fn build_managed_tukui_record_sets_expected_owned_folders() {
        let scanned = lemonup_core::ScannedAddon {
            name: "ElvUI".to_string(),
            folder: "ElvUI".to_string(),
            owned_folders: Vec::new(),
            kind: lemonup_core::AddonKind::Addon,
            flavor: lemonup_core::GameFlavor::Retail,
            version: Some("15.08".to_string()),
            git_commit: None,
            author: Some("Elv".to_string()),
            interface: Some("110205".to_string()),
            source: SourceKind::Manual,
            required_deps: Vec::new(),
            optional_deps: Vec::new(),
            embedded_libs: Vec::new(),
            notes: None,
            category: None,
            toc_title: None,
        };
        let addon = super::TukuiAddon {
            slug: "elvui".to_string(),
            author: "Elv".to_string(),
            name: "|cff1784d1ElvUI|r &amp; Friends".to_string(),
            url: "https://api.tukui.org/v1/download/elvui/token".to_string(),
            version: "15.09".to_string(),
            web_url: "https://tukui.org/elvui".to_string(),
            directories: canonical_install_folders("elvui"),
            patch: Vec::new(),
        };

        let record =
            build_managed_tukui_record(&addon, &scanned, &canonical_install_folders("elvui"));
        assert_eq!(record.source, SourceKind::Tukui);
        assert_eq!(record.remote_version.as_deref(), Some("15.09"));
        assert_eq!(record.name, "ElvUI");
        assert_eq!(record.source_name.as_deref(), Some("ElvUI & Friends"));
        assert_eq!(
            record
                .owned_folders
                .iter()
                .map(|owned| owned.name.as_str())
                .collect::<Vec<_>>(),
            vec!["ElvUI_Libraries", "ElvUI_Options"]
        );
    }

    #[test]
    fn update_downloaded_tukui_addon_supports_single_folder_managed_package() {
        let temp = tempdir().expect("tempdir");
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        std::fs::create_dir_all(addon_dir.join("Tukui")).expect("create addon dir");
        std::fs::write(
            addon_dir.join("Tukui").join("Tukui.toc"),
            "## Title: Tukui\n## Version: 20.462\n## Author: Tukz\n## Interface: 110205\n",
        )
        .expect("write toc");

        let mut database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");
        let mut tracked = AddonRecord::new("Tukui", "Tukui", SourceKind::Tukui);
        tracked.version = Some("20.462".to_string());
        tracked.source_url = Some("https://tukui.org/tukui".to_string());
        tracked.set_managed_owned_folders(Vec::<OwnedFolder>::new());
        database.upsert_addon(&tracked).expect("seed tracked addon");

        let addon = super::TukuiAddon {
            slug: "tukui".to_string(),
            author: "Tukz".to_string(),
            name: "Tukui".to_string(),
            url: "https://api.tukui.org/v1/download/tukui/token".to_string(),
            version: "20.463".to_string(),
            web_url: "https://tukui.org/tukui".to_string(),
            directories: canonical_install_folders("tukui"),
            patch: Vec::new(),
        };

        let bytes = build_zip(&[(
            "wrapper/Tukui/Tukui.toc",
            "## Title: Tukui\n## Version: 20.463\n## Author: Tukz\n## Interface: 110205\n",
        )]);

        let summary = update_downloaded_tukui_addon(
            &mut database,
            &addon_dir,
            &tracked,
            &addon,
            &bytes,
            crate::update_targets::ReplaceNotLinked::NONE,
            false,
        )
        .expect("update addon");

        assert!(summary.updated);
        assert_eq!(summary.remote_version.as_deref(), Some("20.463"));
        let stored = database
            .get_addon_by_folder("Tukui")
            .expect("get addon")
            .expect("addon exists");
        assert_eq!(stored.version.as_deref(), Some("20.463"));
        assert_eq!(stored.source, SourceKind::Tukui);
    }

    #[test]
    fn update_downloaded_tukui_addon_writes_toc_overrides_and_skips_unusable_ones() {
        let temp = tempdir().expect("tempdir");
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        std::fs::create_dir_all(addon_dir.join("Tukui")).expect("create addon dir");
        std::fs::write(
            addon_dir.join("Tukui").join("Tukui.toc"),
            "## Title: Tukui\n## Version: 20.462\n## Interface: 110205\n",
        )
        .expect("write toc");

        let mut database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");
        let mut tracked = AddonRecord::new("Tukui", "Tukui", SourceKind::Tukui);
        tracked.version = Some("20.462".to_string());
        tracked.source_url = Some("https://tukui.org/tukui".to_string());
        tracked.set_managed_owned_folders(Vec::<OwnedFolder>::new());
        // An empty Category is a value this version refuses; it must not block the update.
        tracked.toc_overrides = [
            ("Title", "|cff00ff00My|r Tukui"),
            ("Notes", "Mine"),
            ("Category", ""),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
        database.upsert_addon(&tracked).expect("seed tracked addon");

        let addon = super::TukuiAddon {
            slug: "tukui".to_string(),
            author: "Tukz".to_string(),
            name: "Tukui".to_string(),
            url: "https://api.tukui.org/v1/download/tukui/token".to_string(),
            version: "20.463".to_string(),
            web_url: "https://tukui.org/tukui".to_string(),
            directories: canonical_install_folders("tukui"),
            patch: Vec::new(),
        };
        let bytes = build_zip(&[(
            "wrapper/Tukui/Tukui.toc",
            "## Title: Tukui\n## Version: 20.463\n## Category: UI\n## Interface: 110205\n",
        )]);

        update_downloaded_tukui_addon(
            &mut database,
            &addon_dir,
            &tracked,
            &addon,
            &bytes,
            crate::update_targets::ReplaceNotLinked::NONE,
            false,
        )
        .expect("update addon");

        assert_eq!(
            std::fs::read_to_string(addon_dir.join("Tukui").join("Tukui.toc")).expect("toc"),
            "# LemonUp: ## Title: Tukui\n## Version: 20.463\n## Category: UI\n## Interface: 110205\n# LemonUp-managed\n## Title: |cff00ff00My|r Tukui\n# LemonUp-managed\n## Notes: Mine\n"
        );
        let stored = database
            .get_addon_by_folder("Tukui")
            .expect("get addon")
            .expect("addon exists");
        assert_eq!(stored.version.as_deref(), Some("20.463"));
        assert_eq!(stored.name, "My Tukui");
        assert_eq!(stored.toc_overrides, tracked.toc_overrides);
    }

    #[test]
    fn update_downloaded_tukui_addon_adopts_unowned_parent_and_manual_package_folders() {
        let temp = tempdir().expect("tempdir");
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        let mut database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");
        for folder in ["ElvUI", "ElvUI_Libraries", "ElvUI_Options"] {
            std::fs::create_dir_all(addon_dir.join(folder)).expect("create folder");
            std::fs::write(addon_dir.join(folder).join("stale.lua"), "old").expect("stale");
        }
        let mut tracked = AddonRecord::new("ElvUI", "ElvUI", SourceKind::Tukui);
        tracked.version = Some("13.80".to_string());
        tracked.source_url = Some("https://tukui.org/elvui".to_string());
        database.upsert_addon(&tracked).expect("seed tracked addon");
        for folder in ["ElvUI_Libraries", "ElvUI_Options"] {
            database
                .upsert_addon(&AddonRecord::new(folder, folder, SourceKind::Manual))
                .expect("seed manual row");
        }

        let addon = super::TukuiAddon {
            slug: "elvui".to_string(),
            author: "Elv".to_string(),
            name: "ElvUI".to_string(),
            url: "https://api.tukui.org/v1/download/elvui/token".to_string(),
            version: "13.81".to_string(),
            web_url: "https://tukui.org/elvui".to_string(),
            directories: canonical_install_folders("elvui"),
            patch: Vec::new(),
        };
        let toc = "## Title: ElvUI\n## Version: 13.81\n## Interface: 110205\n";
        let bytes = build_zip(&[
            ("ElvUI/ElvUI.toc", toc),
            ("ElvUI_Libraries/ElvUI_Libraries.toc", toc),
            ("ElvUI_Options/ElvUI_Options.toc", toc),
        ]);

        let summary = update_downloaded_tukui_addon(
            &mut database,
            &addon_dir,
            &tracked,
            &addon,
            &bytes,
            // The person said yes to replacing the Not linked folders.
            crate::update_targets::ReplaceNotLinked::Any,
            false,
        )
        .expect("update addon");

        assert!(summary.updated);
        for folder in ["ElvUI", "ElvUI_Libraries", "ElvUI_Options"] {
            assert!(!addon_dir.join(folder).join("stale.lua").exists());
        }
        let rows = database.list_addons().expect("list");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].has_authoritative_owned_folders());
        assert_eq!(rows[0].owned_folders.len(), 2);
    }

    #[test]
    fn tukui_update_holds_back_an_older_remote_unless_forced() {
        let retail = lemonup_core::GameFlavor::Retail;
        let mut addon = forever_addon_with_patch(&["11.0.5"]);
        addon.version = "13.10".to_string();
        let mut tracked = AddonRecord::new("ElvUI", "ElvUI", SourceKind::Tukui);
        tracked.version = Some("v13.80".to_string());

        match plan_tukui_update(&tracked, &addon, retail, false, false).expect("plan") {
            TukuiUpdatePlan::UpToDate(summary) => {
                assert!(!summary.updated);
                assert!(summary.remote_older);
            }
            TukuiUpdatePlan::Download => panic!("an older remote must not be downloaded"),
        }
        assert!(matches!(
            plan_tukui_update(&tracked, &addon, retail, true, false),
            Ok(TukuiUpdatePlan::Download)
        ));
    }

    #[test]
    fn versions_match_ignores_leading_v_prefix() {
        assert!(versions_match(Some("v15.10"), Some("15.10")));
        assert!(versions_match(Some("15.10"), Some("V15.10")));
        assert!(!versions_match(Some("v15.09"), Some("15.10")));
    }

    /// A retail AddOns folder in `temp` with a Not linked copy of each of `not_linked`.
    fn game_with(
        temp: &tempfile::TempDir,
        not_linked: &[&str],
    ) -> (std::path::PathBuf, StateDatabase) {
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        std::fs::create_dir_all(&addon_dir).expect("create addon dir");
        for folder in not_linked {
            std::fs::create_dir_all(addon_dir.join(folder)).expect("not linked copy");
            std::fs::write(addon_dir.join(folder).join("old.lua"), "-- old").expect("old file");
        }
        let database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");
        (addon_dir, database)
    }

    fn tukui_package() -> (TukuiAddon, Vec<u8>) {
        let mut addon = forever_addon_with_patch(&[]);
        addon.slug = "tukui".to_string();
        addon.name = "Tukui".to_string();
        addon.directories = vec!["Tukui".to_string()];
        let bytes = build_zip(&[(
            "Tukui/Tukui.toc",
            "## Title: Tukui\n## Version: 15.08\n## Interface: 120105\n",
        )]);
        (addon, bytes)
    }

    #[test]
    fn a_package_of_a_run_installs_without_asking_when_nothing_is_in_the_way() {
        use crate::install_run::Applied;
        let temp = tempdir().expect("tempdir");
        let (addon_dir, mut database) = game_with(&temp, &[]);
        let (addon, bytes) = tukui_package();
        let apply = super::tukui_package_apply(addon);

        let applied = apply(&mut database, &addon_dir, &bytes, None).expect("apply");
        let Applied::Installed(installed) = applied else {
            panic!("expected an install, got {applied:?}");
        };
        assert_eq!(installed.name, "Tukui");
        assert_eq!(installed.parent_folder, "Tukui");
        assert_eq!(installed.folders, ["Tukui"]);
        assert_eq!(installed.warning, None);
        assert!(addon_dir.join("Tukui").join("Tukui.toc").exists());
        let linked = database.list_addons().expect("list addons");
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].source, SourceKind::Tukui);
    }

    #[test]
    fn a_package_of_a_run_changes_nothing_for_a_copy_already_there_until_a_yes() {
        use crate::install_run::Applied;
        let temp = tempdir().expect("tempdir");
        let (addon_dir, mut database) = game_with(&temp, &["Tukui"]);
        let (addon, bytes) = tukui_package();
        let apply = super::tukui_package_apply(addon);

        // Nobody was asked: the question names the folder, and nothing changed.
        let applied = apply(&mut database, &addon_dir, &bytes, None).expect("apply");
        let Applied::Asks(question) = applied else {
            panic!("expected a question, got {applied:?}");
        };
        assert_eq!(question.folders, ["Tukui"]);
        assert!(addon_dir.join("Tukui").join("old.lua").exists());
        assert!(!addon_dir.join("Tukui").join("Tukui.toc").exists());
        assert!(database.list_addons().expect("list addons").is_empty());

        // A yes to that folder replaces it, from the same package.
        let applied =
            apply(&mut database, &addon_dir, &bytes, Some(&question.folders)).expect("apply");
        assert!(matches!(applied, Applied::Installed(_)), "{applied:?}");
        assert!(!addon_dir.join("Tukui").join("old.lua").exists());
        assert!(addon_dir.join("Tukui").join("Tukui.toc").exists());
        assert_eq!(database.list_addons().expect("list addons").len(), 1);
    }

    #[test]
    fn a_package_of_a_run_never_takes_a_linked_addons_folder() {
        use crate::source_error::SourceErrorKind;
        let temp = tempdir().expect("tempdir");
        // The linked addon's folder differs from the package's only in case.
        let (addon_dir, mut database) = game_with(&temp, &["tukui"]);
        let linked = AddonRecord::new("Some Other UI", "tukui", SourceKind::GitHub);
        database.upsert_addon(&linked).expect("linked addon");
        let (addon, bytes) = tukui_package();
        let apply = super::tukui_package_apply(addon);

        // It fails without a question, and a yes that named the folder changes nothing.
        for agreed in [None, Some(vec!["Tukui".to_string()])] {
            let error = apply(&mut database, &addon_dir, &bytes, agreed.as_deref())
                .expect_err("a linked addon's folder");
            assert_eq!(error.kind, SourceErrorKind::FoldersOfLinkedAddon);
        }
        assert!(addon_dir.join("tukui").join("old.lua").exists());
        let rows = database.list_addons().expect("list addons");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source, SourceKind::GitHub);
    }
}
