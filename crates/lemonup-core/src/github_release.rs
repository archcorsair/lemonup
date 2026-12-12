//! Which zip of a GitHub release to install for a game.
//!
//! Addon authors attach packaged zips to their GitHub releases. A packaged zip has the folder
//! names the game needs (BigWigs' `Core` becomes `BigWigs_Core`) and only the TOC files for its
//! game (OpenMap ships one zip with `OpenMap.toc` for WoW Forever and one with
//! `OpenMap_Mainline.toc` for Retail). The repo's source zipball has neither, so LemonUp
//! installs a release zip whenever one fits the game, in this order:
//!
//! 1. For each flavor tier the game accepts (for WoW Forever, `forever`/`camelot` before
//!    `mainline`/`retail`):
//!    - First, a zip listed in `release.json` (the BigWigs packager format) for that tier,
//!      preferring a zip with its libraries (`nolib: false`).
//!    - Otherwise, the single zip with its libraries whose name ends in that tier's flavor
//!      (`-forever`, `-retail`, `-mainline`, ...), skipping zips `release.json` already
//!      describes for another game. This handles releases whose `release.json` omits an
//!      attached `-forever` zip (for example Decursive).
//! 2. When no `release.json` applies, the only zip left once `-nolib` zips and zips whose name
//!    says another game are set aside. A zip without a game in its name is Retail's when a zip
//!    beside it names another game than Retail, so a Classic game sets it aside then too.
//!
//! Otherwise, or with several zips and none of them for this game, the caller installs the
//! source zipball as before.
//!
//! WoW Forever is in the Mainline family: its client loads `_Forever.toc` or `_Camelot.toc`,
//! then `_Mainline.toc`, then the base `.toc`. So when a release has nothing for Forever,
//! LemonUp takes the Mainline zip, which is what the game would load from a source copy too.

use serde::Deserialize;

use crate::GameFlavor;

/// The file name of the BigWigs packager's release metadata.
pub const RELEASE_JSON_NAME: &str = "release.json";

/// Stored in `AddonRecord::release_asset` when the user explicitly chose the repository source
/// archive (default branch) instead of a release zip. Release asset names always end in `.zip`,
/// so this value can never collide with a real asset name or pattern.
pub const GITHUB_SOURCE_ASSET: &str = "source";

/// Placeholder substituted for the release version in a saved `release_asset` pattern
/// (for example `Polestar-{version}.zip`).
pub const VERSION_PLACEHOLDER: &str = "{version}";

/// A file attached to a GitHub release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: Option<u64>,
}

/// Result of automatically choosing a GitHub release zip for a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseAssetChoice<'a> {
    /// One unambiguous zip fits this game.
    Selected(&'a ReleaseAsset),
    /// Several packaged zips fit this game; the caller must ask which one to install.
    Multiple(Vec<&'a ReleaseAsset>),
    /// No release zip fits this game (fall back to the source zipball).
    None,
}

/// Result of matching a user-chosen or saved asset name/pattern against a release's assets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetMatch<'a> {
    Matched(&'a ReleaseAsset),
    None,
    Ambiguous(Vec<&'a ReleaseAsset>),
}

/// Whether `value` selects the repository source archive instead of a release zip.
pub fn is_github_source_asset(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case(GITHUB_SOURCE_ASSET)
}

/// Formats an asset size in bytes as a compact human-readable string (`512 B`, `120 KB`, `94.4 MB`).
pub fn format_asset_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let value = bytes as f64;
    if value >= GB {
        format!("{:.1} GB", value / GB)
    } else if value >= MB {
        format!("{:.1} MB", value / MB)
    } else if value >= KB {
        format!("{:.0} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

/// `release.json` as the BigWigs packager writes it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReleaseJson {
    #[serde(default)]
    pub releases: Vec<ReleaseJsonEntry>,
}

/// One packaged zip in `release.json`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReleaseJsonEntry {
    pub filename: String,
    #[serde(default)]
    pub nolib: bool,
    #[serde(default)]
    pub metadata: Vec<ReleaseJsonMetadata>,
}

/// A flavor (and interface number) a packaged zip supports.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReleaseJsonMetadata {
    pub flavor: String,
}

impl ReleaseJson {
    /// Parses `release.json`; `None` when it is not in the packager's format.
    pub fn parse(text: &str) -> Option<Self> {
        serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
    }
}

/// The `release.json` asset of a release, if it has one.
pub fn release_json_asset(assets: &[ReleaseAsset]) -> Option<&ReleaseAsset> {
    assets
        .iter()
        .find(|asset| asset.name.eq_ignore_ascii_case(RELEASE_JSON_NAME))
}

/// The release zip to install for `flavor`, or `None` when none or several fit.
pub fn choose_release_asset<'a>(
    flavor: GameFlavor,
    assets: &'a [ReleaseAsset],
    release_json: Option<&ReleaseJson>,
) -> Option<&'a ReleaseAsset> {
    match select_release_asset(flavor, assets, release_json, None) {
        ReleaseAssetChoice::Selected(asset) => Some(asset),
        ReleaseAssetChoice::Multiple(_) | ReleaseAssetChoice::None => None,
    }
}

/// Chooses the release zip to install for `flavor`, distinguishing "no zip fits this game" from
/// "several packaged zips fit and the user needs to pick one". When several zips fit, any zip
/// whose base name matches `repo_name` is sorted first.
pub fn select_release_asset<'a>(
    flavor: GameFlavor,
    assets: &'a [ReleaseAsset],
    release_json: Option<&ReleaseJson>,
    repo_name: Option<&str>,
) -> ReleaseAssetChoice<'a> {
    let zips = assets
        .iter()
        .filter(|asset| zip_stem(&asset.name).is_some())
        .collect::<Vec<_>>();
    if zips.is_empty() {
        return ReleaseAssetChoice::None;
    }

    let listed = release_json
        .map(|json| {
            json.releases
                .iter()
                .filter_map(|entry| {
                    zips.iter()
                        .copied()
                        .find(|asset| asset.name == entry.filename)
                        .map(|asset| (entry, asset))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let has_listed = !listed.is_empty();

    let packaged = zips
        .iter()
        .copied()
        .filter(|asset| !is_nolib(&asset.name))
        .collect::<Vec<_>>();

    for tier in flavor_family(flavor) {
        let by_json = choose_tier_by_release_json(tier, &listed);
        match by_json.len() {
            1 => return ReleaseAssetChoice::Selected(by_json[0]),
            n if n > 1 => {
                let mut candidates = by_json;
                sort_candidates(&mut candidates, repo_name);
                return ReleaseAssetChoice::Multiple(candidates);
            }
            _ => {}
        }
        // Check unlisted zips by filename suffix before falling back to a lower tier (such as
        // mainline for Forever): some packager setups attach a `-forever.zip` without listing
        // it in `release.json`. Zips listed in `release.json` keep their metadata flavor.
        let mut matching = packaged
            .iter()
            .copied()
            .filter(|asset| {
                !listed
                    .iter()
                    .any(|(_, described)| described.name == asset.name)
                    && tier
                        .names
                        .contains(&name_flavor_suffix(&asset.name).unwrap_or(""))
            })
            .collect::<Vec<_>>();
        match matching.len() {
            1 => return ReleaseAssetChoice::Selected(matching[0]),
            n if n > 1 => {
                sort_candidates(&mut matching, repo_name);
                return ReleaseAssetChoice::Multiple(matching);
            }
            _ => {}
        }
    }

    if has_listed {
        return ReleaseAssetChoice::None;
    }

    // Zips whose name says another game are set aside too, so the unsuffixed Mainline zip
    // next to `-classic` and `-cata` zips is the one left. That zip is Retail's, which only
    // Retail and WoW Forever load: a Classic game takes a zip without a game in its name
    // only when no zip beside it, `-nolib` ones too, names another game than Retail. Beside
    // only Retail's own zip it is the zip for the other games.
    let loads_mainline = family_names(flavor).any(|name| name == "mainline");
    let a_zip_names_another_game = zips.iter().any(|asset| {
        named_game(&asset.name).is_some_and(|suffix| !MAINLINE.names.contains(&suffix))
    });
    let mut left = packaged
        .iter()
        .copied()
        .filter(|asset| match name_flavor_suffix(&asset.name) {
            Some(suffix) => family_names(flavor).any(|name| name == suffix),
            None => loads_mainline || !a_zip_names_another_game,
        })
        .collect::<Vec<_>>();
    match left.len() {
        0 => ReleaseAssetChoice::None,
        1 => ReleaseAssetChoice::Selected(left[0]),
        _ => {
            sort_candidates(&mut left, repo_name);
            ReleaseAssetChoice::Multiple(left)
        }
    }
}

/// The best zip(s) in `listed` matching `tier`, preferring zips with libraries (`nolib: false`).
fn choose_tier_by_release_json<'a>(
    tier: &FlavorTier,
    listed: &[(&ReleaseJsonEntry, &'a ReleaseAsset)],
) -> Vec<&'a ReleaseAsset> {
    let supported = listed
        .iter()
        .filter(|(entry, _)| {
            entry.metadata.iter().any(|metadata| {
                tier.release_json
                    .iter()
                    .any(|name| metadata.flavor.eq_ignore_ascii_case(name))
            })
        })
        .collect::<Vec<_>>();
    let has_with_libs = supported.iter().any(|(entry, _)| !entry.nolib);
    let mut best = Vec::new();
    for (entry, asset) in supported {
        if has_with_libs && entry.nolib {
            continue;
        }
        if !best
            .iter()
            .any(|existing: &&ReleaseAsset| existing.name == asset.name)
        {
            best.push(*asset);
        }
    }
    best
}

/// Sorts multiple candidate zips so one whose base name matches `repo_name` comes first,
/// followed by the remaining candidates in case-insensitive name order.
fn sort_candidates(candidates: &mut [&ReleaseAsset], repo_name: Option<&str>) {
    candidates.sort_by(|left, right| {
        let left_match = repo_name.is_some_and(|repo| asset_matches_repo_base(&left.name, repo));
        let right_match = repo_name.is_some_and(|repo| asset_matches_repo_base(&right.name, repo));
        right_match
            .cmp(&left_match)
            .then_with(|| {
                left.name
                    .to_ascii_lowercase()
                    .cmp(&right.name.to_ascii_lowercase())
            })
            .then_with(|| left.name.cmp(&right.name))
    });
}

/// Whether `asset_name` looks like the repository's main zip (`Polestar-0.4.5.2.zip`,
/// `Polestar.zip`, `Polestar-forever.zip`) rather than a companion (`Polestar_Recorder-0.4.5.2.zip`).
fn asset_matches_repo_base(asset_name: &str, repo_name: &str) -> bool {
    let Some(stem) = zip_stem(asset_name) else {
        return false;
    };
    let repo = repo_name.trim();
    if repo.is_empty() {
        return false;
    }
    if stem.eq_ignore_ascii_case(repo) {
        return true;
    }
    let Some(rest) = stem
        .len()
        .checked_sub(repo.len())
        .filter(|_| {
            stem.get(..repo.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(repo))
        })
        .and_then(|_| stem.get(repo.len()..))
    else {
        return false;
    };
    let Some(after_sep) = rest.strip_prefix('-').or_else(|| rest.strip_prefix('_')) else {
        return false;
    };
    starts_with_version(after_sep)
        || KNOWN_FLAVOR_SUFFIXES
            .iter()
            .any(|suffix| after_sep.eq_ignore_ascii_case(suffix))
}

fn starts_with_version(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(ch) if ch.is_ascii_digit() => true,
        Some('v' | 'V') => chars.next().is_some_and(|next| next.is_ascii_digit()),
        _ => false,
    }
}

/// Derives a version-independent pattern from a chosen release asset filename and release tag.
///
/// For example `Polestar-0.4.5.2.zip` with tag `v0.4.5.2` becomes `Polestar-{version}.zip`,
/// while `Polestar.zip` stays `Polestar.zip`.
pub fn derive_asset_pattern(asset_name: &str, tag_name: &str) -> String {
    let Some(stem) = zip_stem(asset_name) else {
        return asset_name.to_string();
    };
    let ext = &asset_name[stem.len()..];
    let tag = tag_name.trim();
    if !tag.is_empty() {
        let stripped = tag.trim_start_matches(['v', 'V']);
        let mut variants = Vec::new();
        variants.push(tag.to_string());
        if !stripped.is_empty() && stripped != tag {
            variants.push(stripped.to_string());
        } else if !stripped.is_empty() {
            variants.push(format!("v{stripped}"));
        }
        variants.sort_by_key(|variant| std::cmp::Reverse(variant.len()));
        for variant in variants {
            if let Some(replaced) =
                replace_unique_bounded_token(stem, &variant, VERSION_PLACEHOLDER)
            {
                return format!("{replaced}{ext}");
            }
        }
    }

    if let Some(replaced) = replace_unique_dotted_version(stem, VERSION_PLACEHOLDER) {
        return format!("{replaced}{ext}");
    }

    asset_name.to_string()
}

/// Replaces `needle` in `haystack` (ASCII case-insensitive) with `replacement` when it appears
/// exactly once on non-alphanumeric boundaries.
fn replace_unique_bounded_token(haystack: &str, needle: &str, replacement: &str) -> Option<String> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    let hay_lower = haystack.to_ascii_lowercase();
    let needle_lower = needle.to_ascii_lowercase();
    let mut found: Option<usize> = None;
    let mut offset = 0;
    while let Some(pos) = hay_lower[offset..].find(&needle_lower) {
        let start = offset + pos;
        let end = start + needle.len();
        let before_ok = haystack[..start]
            .chars()
            .next_back()
            .is_none_or(|ch| !ch.is_ascii_alphanumeric());
        let after_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|ch| !ch.is_ascii_alphanumeric());
        if before_ok && after_ok {
            if found.is_some() {
                return None;
            }
            found = Some(start);
        }
        offset = start + 1;
    }
    let start = found?;
    let end = start + needle.len();
    Some(format!(
        "{}{replacement}{}",
        &haystack[..start],
        &haystack[end..]
    ))
}

/// Replaces a single standalone dotted version token (like `0.4.5.2` or `v1.2.3`) in `stem`.
fn replace_unique_dotted_version(stem: &str, replacement: &str) -> Option<String> {
    let mut matches: Vec<(usize, usize)> = Vec::new();
    let mut start = 0;
    for (index, ch) in stem.char_indices() {
        if matches!(ch, '-' | '_') {
            if is_dotted_version_segment(&stem[start..index]) {
                matches.push((start, index));
            }
            start = index + ch.len_utf8();
        }
    }
    if is_dotted_version_segment(&stem[start..]) {
        matches.push((start, stem.len()));
    }
    if matches.len() != 1 {
        return None;
    }
    let (seg_start, seg_end) = matches[0];
    Some(format!(
        "{}{replacement}{}",
        &stem[..seg_start],
        &stem[seg_end..]
    ))
}

fn is_dotted_version_segment(segment: &str) -> bool {
    let body = segment.strip_prefix(['v', 'V']).unwrap_or(segment);
    if !body.contains('.') {
        return false;
    }
    let mut parts = body.split('.');
    let first_ok = parts
        .next()
        .is_some_and(|part| !part.is_empty() && part.chars().all(|ch| ch.is_ascii_digit()));
    let rest_ok = parts.all(|part| {
        !part.is_empty()
            && part.chars().next().is_some_and(|ch| ch.is_ascii_digit())
            && part
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '+')
    });
    first_ok && rest_ok
}

/// Matches a user-supplied or saved asset `pattern` against the `.zip` files in `assets`.
///
/// Supports exact filenames, `{version}` templates (matching the release tag first, then a
/// version-like token), and `*` wildcards. Matching is ASCII case-insensitive.
pub fn match_release_asset<'a>(
    pattern: &str,
    tag_name: &str,
    assets: &'a [ReleaseAsset],
) -> AssetMatch<'a> {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return AssetMatch::None;
    }
    let zips = assets
        .iter()
        .filter(|asset| zip_stem(&asset.name).is_some())
        .collect::<Vec<_>>();
    if zips.is_empty() {
        return AssetMatch::None;
    }

    // 1. Exact case-insensitive filename match.
    let exact = zips
        .iter()
        .copied()
        .filter(|asset| asset.name.eq_ignore_ascii_case(pattern))
        .collect::<Vec<_>>();
    if !exact.is_empty() {
        return into_asset_match(exact);
    }

    // 2. `{version}` template match.
    if let Some((prefix, suffix)) = split_single_placeholder(pattern, VERSION_PLACEHOLDER) {
        let tag = tag_name.trim();
        if !tag.is_empty() {
            let stripped = tag.trim_start_matches(['v', 'V']);
            let mut variants = vec![tag.to_string()];
            if !stripped.is_empty() && stripped != tag {
                variants.push(stripped.to_string());
            } else if !stripped.is_empty() {
                variants.push(format!("v{stripped}"));
            }
            let by_tag = zips
                .iter()
                .copied()
                .filter(|asset| {
                    variants.iter().any(|variant| {
                        let candidate = format!("{prefix}{variant}{suffix}");
                        asset.name.eq_ignore_ascii_case(&candidate)
                    })
                })
                .collect::<Vec<_>>();
            if !by_tag.is_empty() {
                return into_asset_match(by_tag);
            }
        }

        let by_token = zips
            .iter()
            .copied()
            .filter(|asset| {
                extract_template_middle(&asset.name, prefix, suffix)
                    .is_some_and(looks_like_version_token)
            })
            .collect::<Vec<_>>();
        return into_asset_match(by_token);
    }

    // 3. Simple `*` wildcard match (ASCII case-insensitive).
    if pattern.contains('*') {
        let lower_pattern = pattern.to_ascii_lowercase();
        let by_glob = zips
            .iter()
            .copied()
            .filter(|asset| wildcard_match(&lower_pattern, &asset.name.to_ascii_lowercase()))
            .collect::<Vec<_>>();
        return into_asset_match(by_glob);
    }

    AssetMatch::None
}

fn into_asset_match(mut matches: Vec<&ReleaseAsset>) -> AssetMatch<'_> {
    match matches.len() {
        0 => AssetMatch::None,
        1 => AssetMatch::Matched(matches.remove(0)),
        _ => AssetMatch::Ambiguous(matches),
    }
}

fn split_single_placeholder<'a>(value: &'a str, placeholder: &str) -> Option<(&'a str, &'a str)> {
    let (prefix, suffix) = value.split_once(placeholder)?;
    (!suffix.contains(placeholder)).then_some((prefix, suffix))
}

fn extract_template_middle<'a>(name: &'a str, prefix: &str, suffix: &str) -> Option<&'a str> {
    if name.len() < prefix.len() + suffix.len() {
        return None;
    }
    let head = name.get(..prefix.len())?;
    let tail_start = name.len() - suffix.len();
    let tail = name.get(tail_start..)?;
    if head.eq_ignore_ascii_case(prefix) && tail.eq_ignore_ascii_case(suffix) {
        name.get(prefix.len()..tail_start)
    } else {
        None
    }
}

/// Whether `token` looks like a release version (`0.4.6.0`, `v1.2.3`, `1.0-rc1`) rather than
/// another addon's name (`Recorder-0.4.6.0`).
fn looks_like_version_token(token: &str) -> bool {
    if token.is_empty() || !starts_with_version(token) {
        return false;
    }
    if token.contains('_') {
        return false;
    }
    token
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '+'))
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;
    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// The flavor names one game accepts, best first.
struct FlavorTier {
    /// Flavor names in `release.json` metadata.
    release_json: &'static [&'static str],
    /// Lowercase asset name suffixes (`Foo-v1.0-retail.zip`).
    names: &'static [&'static str],
}

const MAINLINE: FlavorTier = FlavorTier {
    release_json: &["mainline"],
    names: &["mainline", "retail"],
};

fn flavor_family(flavor: GameFlavor) -> &'static [FlavorTier] {
    match flavor {
        GameFlavor::Retail => &[MAINLINE],
        GameFlavor::Forever => &[
            FlavorTier {
                release_json: &["forever", "camelot"],
                names: &["forever", "camelot"],
            },
            MAINLINE,
        ],
        GameFlavor::ClassicEra => &[FlavorTier {
            release_json: &["classic", "vanilla"],
            names: &["classic", "vanilla", "era"],
        }],
        GameFlavor::Tbc => &[FlavorTier {
            release_json: &["bcc", "tbc"],
            names: &["bcc", "tbc"],
        }],
        GameFlavor::Wrath => &[FlavorTier {
            release_json: &["wrath", "wotlk", "wotlkc"],
            names: &["wrath", "wotlk", "wotlkc"],
        }],
        GameFlavor::Cata => &[FlavorTier {
            release_json: &["cata"],
            names: &["cata", "cataclysm"],
        }],
        GameFlavor::Mists => &[FlavorTier {
            release_json: &["mists"],
            names: &["mists", "mop"],
        }],
    }
}

fn family_names(flavor: GameFlavor) -> impl Iterator<Item = &'static str> {
    flavor_family(flavor)
        .iter()
        .flat_map(|tier| tier.names.iter().copied())
}

/// Every name suffix that says which game a zip is for.
const KNOWN_FLAVOR_SUFFIXES: &[&str] = &[
    "mainline",
    "retail",
    "forever",
    "camelot",
    "classic",
    "vanilla",
    "era",
    "tbc",
    "bcc",
    "wrath",
    "wotlk",
    "wotlkc",
    "cata",
    "cataclysm",
    "mists",
    "mop",
    "titan",
];

/// The asset name without `.zip`, for zip assets only.
fn zip_stem(name: &str) -> Option<&str> {
    let end = name.len().checked_sub(".zip".len())?;
    name.get(end..)
        .filter(|extension| extension.eq_ignore_ascii_case(".zip"))
        .and_then(|_| name.get(..end))
}

/// Whether the zip is a `-nolib` package (`Foo-1.0-nolib.zip`, `Foo-1.0-nolib-forever.zip`,
/// or `Foo-1.0-forever-nolib.zip`).
fn is_nolib(name: &str) -> bool {
    let Some(stem) = zip_stem(name) else {
        return false;
    };
    if ends_with_token(stem, "nolib") {
        return true;
    }
    let Some(suffix) = name_flavor_suffix(name) else {
        return false;
    };
    let without_suffix = &stem[..stem.len() - suffix.len() - 1];
    ends_with_token(without_suffix, "nolib")
}

/// The flavor a zip's name ends in (`OpenMap-v0.8.10-forever.zip` is `forever`), lowercase.
fn name_flavor_suffix(name: &str) -> Option<&'static str> {
    let stem = zip_stem(name)?;
    KNOWN_FLAVOR_SUFFIXES
        .iter()
        .copied()
        .find(|suffix| ends_with_token(stem, suffix))
}

/// The game a zip's name says, also with `-nolib` after it (`Foo-1.0-classic-nolib.zip`).
fn named_game(name: &str) -> Option<&'static str> {
    name_flavor_suffix(name).or_else(|| {
        let stem = zip_stem(name).filter(|stem| ends_with_token(stem, "nolib"))?;
        let before_nolib = stem.get(..stem.len() - "-nolib".len())?;
        KNOWN_FLAVOR_SUFFIXES
            .iter()
            .copied()
            .find(|suffix| ends_with_token(before_nolib, suffix))
    })
}

/// Whether `stem` ends in `-token` or `_token`, ignoring case.
fn ends_with_token(stem: &str, token: &str) -> bool {
    let lower = stem.to_ascii_lowercase();
    lower
        .strip_suffix(token)
        .is_some_and(|rest| rest.ends_with('-') || rest.ends_with('_'))
}

#[cfg(test)]
mod tests {
    use super::{
        AssetMatch, ReleaseAsset, ReleaseAssetChoice, ReleaseJson, choose_release_asset,
        derive_asset_pattern, format_asset_size, is_github_source_asset, match_release_asset,
        release_json_asset, select_release_asset,
    };
    use crate::GameFlavor;

    fn assets(names: &[&str]) -> Vec<ReleaseAsset> {
        names
            .iter()
            .map(|name| ReleaseAsset {
                name: (*name).to_string(),
                download_url: format!("https://example.invalid/{name}"),
                size: None,
            })
            .collect()
    }

    fn chosen(
        flavor: GameFlavor,
        names: &[&str],
        release_json: Option<&ReleaseJson>,
    ) -> Option<String> {
        let assets = assets(names);
        choose_release_asset(flavor, &assets, release_json).map(|asset| asset.name.clone())
    }

    /// `release.json` of BigWigs v427.9, as published.
    const BIGWIGS_RELEASE_JSON: &str = r#"{"releases":[{"name":"BigWigs","version":"v427.9","filename":"BigWigs-v427.9.zip","nolib":false,"metadata":[{"flavor":"mists","interface":50503},{"flavor":"mists","interface":50504},{"flavor":"titan","interface":38002},{"flavor":"mainline","interface":120100},{"flavor":"mainline","interface":120105},{"flavor":"mainline","interface":120107},{"flavor":"wrath","interface":30405},{"flavor":"cata","interface":40402},{"flavor":"classic","interface":11508},{"flavor":"classic","interface":11509},{"flavor":"bcc","interface":20505},{"flavor":"bcc","interface":20506},{"flavor":"forever","interface":16001}]}]}"#;

    fn release_json(text: &str) -> ReleaseJson {
        ReleaseJson::parse(text).expect("release.json parses")
    }

    #[test]
    fn release_json_picks_the_zip_listing_the_game() {
        let json = release_json(BIGWIGS_RELEASE_JSON);
        let names = ["BigWigs-v427.9.zip", "release.json"];
        // The one zip lists every game, each under its packager name (`bcc`, `classic`, ...).
        for flavor in GameFlavor::ALL {
            assert_eq!(
                chosen(flavor, &names, Some(&json)).as_deref(),
                Some("BigWigs-v427.9.zip"),
                "{flavor:?}"
            );
        }
        assert_eq!(
            release_json_asset(&assets(&names)).map(|asset| asset.name.as_str()),
            Some("release.json")
        );
    }

    #[test]
    fn questie_s_one_zip_is_the_zip_of_the_classic_games_it_lists() {
        // Questie's release.json of 2026-12-02: one zip, and keys of its own beside `releases`.
        let json = release_json(
            r#"{"releases":[{"filename":"Questie-v12.18.0+v1.1.10.zip","nolib":false,"metadata":[
                {"flavor":"classic","interface":11508},{"flavor":"classic","interface":11509},
                {"flavor":"bcc","interface":20506},{"flavor":"wrath","interface":38002},
                {"flavor":"mists","interface":50503},{"flavor":"mists","interface":50504},
                {"flavor":"forever","interface":16001}]}],
                "questie":{"repository":"https://github.com/Questie/Questie","version":"12.18.0"}}"#,
        );
        let names = ["Questie-v12.18.0+v1.1.10.zip", "release.json"];
        for flavor in [GameFlavor::ClassicEra, GameFlavor::Tbc, GameFlavor::Mists] {
            assert_eq!(
                chosen(flavor, &names, Some(&json)).as_deref(),
                Some("Questie-v12.18.0+v1.1.10.zip"),
                "{flavor:?}"
            );
        }
        // It lists neither Retail nor Cataclysm, so those get the source, not this zip.
        for flavor in [GameFlavor::Retail, GameFlavor::Cata] {
            assert_eq!(chosen(flavor, &names, Some(&json)), None, "{flavor:?}");
        }
    }

    #[test]
    fn release_json_prefers_the_zip_with_its_libraries() {
        let json = release_json(
            r#"{"releases":[
                {"filename":"Foo-1.0-nolib.zip","nolib":true,"metadata":[{"flavor":"mainline"}]},
                {"filename":"Foo-1.0.zip","nolib":false,"metadata":[{"flavor":"mainline"}]}
            ]}"#,
        );
        assert_eq!(
            chosen(
                GameFlavor::Retail,
                &["Foo-1.0-nolib.zip", "Foo-1.0.zip", "release.json"],
                Some(&json)
            )
            .as_deref(),
            Some("Foo-1.0.zip")
        );
    }

    #[test]
    fn release_json_split_by_flavor_picks_the_game_s_zip() {
        let json = release_json(
            r#"{"releases":[
                {"filename":"Foo-1.0.zip","nolib":false,"metadata":[{"flavor":"mainline"}]},
                {"filename":"Foo-1.0-forever.zip","nolib":false,"metadata":[{"flavor":"forever"}]},
                {"filename":"Foo-1.0-classic.zip","nolib":false,"metadata":[{"flavor":"classic"}]}
            ]}"#,
        );
        let names = [
            "Foo-1.0.zip",
            "Foo-1.0-forever.zip",
            "Foo-1.0-classic.zip",
            "release.json",
        ];
        assert_eq!(
            chosen(GameFlavor::Forever, &names, Some(&json)).as_deref(),
            Some("Foo-1.0-forever.zip")
        );
        assert_eq!(
            chosen(GameFlavor::Retail, &names, Some(&json)).as_deref(),
            Some("Foo-1.0.zip")
        );
    }

    #[test]
    fn forever_takes_the_mainline_zip_when_release_json_has_no_forever_entry() {
        let json = release_json(
            r#"{"releases":[
                {"filename":"Foo-1.0.zip","nolib":false,"metadata":[{"flavor":"mainline"}]},
                {"filename":"Foo-1.0-classic.zip","nolib":false,"metadata":[{"flavor":"classic"}]}
            ]}"#,
        );
        assert_eq!(
            chosen(
                GameFlavor::Forever,
                &["Foo-1.0.zip", "Foo-1.0-classic.zip", "release.json"],
                Some(&json)
            )
            .as_deref(),
            Some("Foo-1.0.zip")
        );
    }

    #[test]
    fn release_json_without_the_game_means_the_source() {
        let json = release_json(
            r#"{"releases":[{"filename":"Foo-1.0.zip","nolib":false,"metadata":[{"flavor":"classic"}]}]}"#,
        );
        assert_eq!(
            chosen(
                GameFlavor::Retail,
                &["Foo-1.0.zip", "release.json"],
                Some(&json)
            ),
            None
        );
    }

    #[test]
    fn release_json_naming_no_asset_is_set_aside() {
        let json = release_json(
            r#"{"releases":[{"filename":"Other.zip","nolib":false,"metadata":[{"flavor":"classic"}]}]}"#,
        );
        assert_eq!(
            chosen(
                GameFlavor::Retail,
                &["Foo-1.0.zip", "release.json"],
                Some(&json)
            )
            .as_deref(),
            Some("Foo-1.0.zip")
        );
        assert!(ReleaseJson::parse("not json").is_none());
    }

    #[test]
    fn name_suffix_picks_the_game_s_zip() {
        // OpenMap v0.8.10.
        let names = ["OpenMap-v0.8.10-forever.zip", "OpenMap-v0.8.10-retail.zip"];
        assert_eq!(
            chosen(GameFlavor::Forever, &names, None).as_deref(),
            Some("OpenMap-v0.8.10-forever.zip")
        );
        assert_eq!(
            chosen(GameFlavor::Retail, &names, None).as_deref(),
            Some("OpenMap-v0.8.10-retail.zip")
        );
        assert_eq!(
            chosen(
                GameFlavor::Retail,
                &["Foo_Mainline.zip", "Foo_Classic.zip"],
                None
            )
            .as_deref(),
            Some("Foo_Mainline.zip")
        );
        assert_eq!(
            chosen(
                GameFlavor::Forever,
                &["Foo-camelot.zip", "Foo-cata.zip"],
                None
            )
            .as_deref(),
            Some("Foo-camelot.zip")
        );
    }

    #[test]
    fn forever_takes_the_retail_zip_when_no_name_says_forever() {
        assert_eq!(
            chosen(
                GameFlavor::Forever,
                &["Foo-1.0-retail.zip", "Foo-1.0-classic.zip"],
                None
            )
            .as_deref(),
            Some("Foo-1.0-retail.zip")
        );
    }

    #[test]
    fn the_only_zip_is_used_unless_it_names_another_game() {
        // ForeverAuras 1.4.3.
        assert_eq!(
            chosen(GameFlavor::Forever, &["ForeverAuras-1.4.3.zip"], None).as_deref(),
            Some("ForeverAuras-1.4.3.zip")
        );
        assert_eq!(
            chosen(GameFlavor::Retail, &["Foo-1.0-classic.zip"], None),
            None
        );
        assert_eq!(
            chosen(GameFlavor::Forever, &["Foo-1.0-retail.zip"], None).as_deref(),
            Some("Foo-1.0-retail.zip")
        );
    }

    #[test]
    fn nolib_zips_are_set_aside_before_counting() {
        assert_eq!(
            chosen(
                GameFlavor::Retail,
                &["Foo-1.0.zip", "Foo-1.0-nolib.zip"],
                None
            )
            .as_deref(),
            Some("Foo-1.0.zip")
        );
    }

    #[test]
    fn zips_named_for_other_games_are_set_aside_before_counting() {
        // AdvancedInterfaceOptions 2.1.14 without its release.json.
        let names = [
            "AdvancedInterfaceOptions-2.1.14-cata.zip",
            "AdvancedInterfaceOptions-2.1.14-classic.zip",
            "AdvancedInterfaceOptions-2.1.14.zip",
        ];
        assert_eq!(
            chosen(GameFlavor::Retail, &names, None).as_deref(),
            Some("AdvancedInterfaceOptions-2.1.14.zip")
        );
        assert_eq!(
            chosen(GameFlavor::Forever, &names, None).as_deref(),
            Some("AdvancedInterfaceOptions-2.1.14.zip")
        );
        assert_eq!(
            chosen(GameFlavor::ClassicEra, &names, None).as_deref(),
            Some("AdvancedInterfaceOptions-2.1.14-classic.zip")
        );
    }

    #[test]
    fn each_classic_game_takes_the_zip_named_or_listed_for_it() {
        let names = [
            "Foo-1.0.zip",
            "Foo-1.0-classic.zip",
            "Foo-1.0-bcc.zip",
            "Foo-1.0-wrath.zip",
            "Foo-1.0-cata.zip",
            "Foo-1.0-mists.zip",
        ];
        for (flavor, zip) in [
            (GameFlavor::Retail, "Foo-1.0.zip"),
            (GameFlavor::ClassicEra, "Foo-1.0-classic.zip"),
            (GameFlavor::Tbc, "Foo-1.0-bcc.zip"),
            (GameFlavor::Wrath, "Foo-1.0-wrath.zip"),
            (GameFlavor::Cata, "Foo-1.0-cata.zip"),
            (GameFlavor::Mists, "Foo-1.0-mists.zip"),
        ] {
            assert_eq!(
                chosen(flavor, &names, None).as_deref(),
                Some(zip),
                "{flavor:?}"
            );
        }
        // Other spellings of the same games.
        for (flavor, zip) in [
            (GameFlavor::Tbc, "Foo-1.0-tbc.zip"),
            (GameFlavor::Wrath, "Foo-1.0-wotlk.zip"),
            (GameFlavor::Mists, "Foo-1.0-mop.zip"),
        ] {
            assert_eq!(
                chosen(flavor, &["Foo-1.0-retail.zip", zip], None).as_deref(),
                Some(zip),
                "{flavor:?}"
            );
        }

        // `release.json` decides before names do: this one zip is for Mists and TBC only.
        let json = release_json(
            r#"{"releases":[
                {"filename":"Foo-1.0-classic.zip","nolib":false,"metadata":[{"flavor":"mists"},{"flavor":"bcc"}]},
                {"filename":"Foo-1.0.zip","nolib":false,"metadata":[{"flavor":"mainline"}]}
            ]}"#,
        );
        let listed = ["Foo-1.0.zip", "Foo-1.0-classic.zip", "release.json"];
        for flavor in [GameFlavor::Mists, GameFlavor::Tbc] {
            assert_eq!(
                chosen(flavor, &listed, Some(&json)).as_deref(),
                Some("Foo-1.0-classic.zip"),
                "{flavor:?}"
            );
        }
        for flavor in [GameFlavor::ClassicEra, GameFlavor::Wrath, GameFlavor::Cata] {
            assert_eq!(chosen(flavor, &listed, Some(&json)), None, "{flavor:?}");
        }
    }

    #[test]
    fn a_classic_game_never_takes_a_zip_named_for_another_game() {
        // No zip for Mists. The zip that names no game is Retail's when the zips beside it
        // name theirs, so Mists takes neither it nor Classic Era's: the source is left.
        let beside_named = ["Foo-1.0.zip", "Foo-1.0-classic.zip", "Foo-1.0-bcc.zip"];
        assert_eq!(chosen(GameFlavor::Mists, &beside_named, None), None);
        assert_eq!(
            chosen(GameFlavor::Wrath, &["Foo.zip", "Foo-classic.zip"], None),
            None
        );
        // Retail and WoW Forever load that zip, as before.
        for flavor in [GameFlavor::Retail, GameFlavor::Forever] {
            assert_eq!(
                chosen(flavor, &beside_named, None).as_deref(),
                Some("Foo-1.0.zip"),
                "{flavor:?}"
            );
        }
        // A `-nolib` zip that names a game says the same about the zip beside it.
        for nolib in ["Foo-1.0-classic-nolib.zip", "Foo-1.0-nolib-classic.zip"] {
            assert_eq!(
                chosen(GameFlavor::Mists, &["Foo-1.0.zip", nolib], None),
                None,
                "{nolib}"
            );
            assert_eq!(
                chosen(GameFlavor::Retail, &["Foo-1.0.zip", nolib], None).as_deref(),
                Some("Foo-1.0.zip"),
                "{nolib}"
            );
        }
        // Beside only Retail's own zip, the zip that names no game is the one for the others.
        for retail in ["Foo-1.0-retail.zip", "Foo-1.0-mainline.zip"] {
            for flavor in [GameFlavor::ClassicEra, GameFlavor::Tbc, GameFlavor::Mists] {
                assert_eq!(
                    chosen(flavor, &["Foo-1.0.zip", retail], None).as_deref(),
                    Some("Foo-1.0.zip"),
                    "{flavor:?} beside {retail}"
                );
            }
            assert_eq!(
                chosen(GameFlavor::Retail, &["Foo-1.0.zip", retail], None).as_deref(),
                Some(retail)
            );
        }
        // Beside WoW Forever's zip it is Retail's, so a Classic game leaves it.
        assert_eq!(
            chosen(
                GameFlavor::Tbc,
                &["OpenMap-1.0.zip", "OpenMap-1.0-forever.zip"],
                None
            ),
            None
        );
        // Alone, a zip that names no game is the one zip for every game.
        for flavor in GameFlavor::ALL {
            assert_eq!(
                chosen(flavor, &["Foo-1.0.zip", "Foo-1.0-nolib.zip"], None).as_deref(),
                Some("Foo-1.0.zip"),
                "{flavor:?}"
            );
        }
        // Only zips for other games: the source.
        for flavor in [GameFlavor::Tbc, GameFlavor::Mists, GameFlavor::ClassicEra] {
            assert_eq!(
                chosen(
                    flavor,
                    &[
                        "Foo-1.0-retail.zip",
                        "Foo-1.0-forever.zip",
                        "Foo-1.0-cata.zip"
                    ],
                    None
                ),
                None,
                "{flavor:?}"
            );
        }
        // Unlike WoW Forever, a Classic client doesn't load Retail's TOC, so it never falls
        // back to the Retail zip.
        assert_eq!(
            chosen(GameFlavor::ClassicEra, &["Foo-1.0-mainline.zip"], None),
            None
        );
    }

    #[test]
    fn several_zips_with_none_for_the_game_mean_the_source() {
        assert_eq!(
            chosen(GameFlavor::Retail, &["Foo-1.0.zip", "Bar-1.0.zip"], None),
            None
        );
        assert_eq!(
            chosen(
                GameFlavor::Retail,
                &["Foo-1.0-classic.zip", "Foo-1.0-forever.zip"],
                None
            ),
            None
        );
        assert_eq!(
            chosen(
                GameFlavor::Retail,
                &["Foo-1.0-retail.zip", "Foo-1.0-Retail.zip"],
                None
            ),
            None
        );
    }

    #[test]
    fn no_zip_means_the_source() {
        assert_eq!(chosen(GameFlavor::Retail, &[], None), None);
        assert_eq!(
            chosen(GameFlavor::Retail, &["Foo-1.0.tar.gz", "notes.txt"], None),
            None
        );
    }

    #[test]
    fn forever_picks_unlisted_forever_zip_over_mainline_release_json_entry() {
        // 2072/Decursive 2.9.0-RC4: attaches `-forever.zip` and `-nolib-forever.zip`,
        // but `release.json` only lists the `mainline` and `titan` zips.
        let json = release_json(
            r#"{"releases":[
                {"name":"Decursive  -Ace3-","version":"2.9.0-RC4","filename":"Decursive-2.9.0-RC4-nolib-titan.zip","nolib":true,"metadata":[{"flavor":"titan","interface":38002}]},
                {"name":"Decursive  -Ace3-","version":"2.9.0-RC4","filename":"Decursive-2.9.0-RC4-nolib.zip","nolib":true,"metadata":[{"flavor":"mainline","interface":120105}]},
                {"name":"Decursive  -Ace3-","version":"2.9.0-RC4","filename":"Decursive-2.9.0-RC4-titan.zip","nolib":false,"metadata":[{"flavor":"titan","interface":38002}]},
                {"name":"Decursive  -Ace3-","version":"2.9.0-RC4","filename":"Decursive-2.9.0-RC4.zip","nolib":false,"metadata":[{"flavor":"mainline","interface":120105}]}
            ]}"#,
        );
        let names = [
            "Decursive-2.9.0-RC4-forever.zip",
            "Decursive-2.9.0-RC4-nolib-forever.zip",
            "Decursive-2.9.0-RC4-nolib-titan.zip",
            "Decursive-2.9.0-RC4-nolib.zip",
            "Decursive-2.9.0-RC4-titan.zip",
            "Decursive-2.9.0-RC4.zip",
            "release.json",
        ];
        assert_eq!(
            chosen(GameFlavor::Forever, &names, Some(&json)).as_deref(),
            Some("Decursive-2.9.0-RC4-forever.zip")
        );
        assert_eq!(
            chosen(GameFlavor::Retail, &names, Some(&json)).as_deref(),
            Some("Decursive-2.9.0-RC4.zip")
        );
    }

    #[test]
    fn release_json_stays_authoritative_for_assets_it_describes() {
        // Even though the filename ends in `-forever`, `release.json` explicitly tags it
        // `classic`, so Forever falls back to the `mainline` entry rather than taking it.
        let json = release_json(
            r#"{"releases":[
                {"filename":"Foo-1.0-forever.zip","nolib":false,"metadata":[{"flavor":"classic"}]},
                {"filename":"Foo-1.0.zip","nolib":false,"metadata":[{"flavor":"mainline"}]}
            ]}"#,
        );
        assert_eq!(
            chosen(
                GameFlavor::Forever,
                &["Foo-1.0-forever.zip", "Foo-1.0.zip", "release.json"],
                Some(&json)
            )
            .as_deref(),
            Some("Foo-1.0.zip")
        );
    }

    #[test]
    fn nolib_before_flavor_suffix_is_set_aside() {
        assert_eq!(
            chosen(
                GameFlavor::Forever,
                &["Foo-1.0-forever.zip", "Foo-1.0-nolib-forever.zip"],
                None
            )
            .as_deref(),
            Some("Foo-1.0-forever.zip")
        );
        assert_eq!(
            chosen(
                GameFlavor::Forever,
                &["Foo-1.0_forever.zip", "Foo-1.0_nolib_forever.zip"],
                None
            )
            .as_deref(),
            Some("Foo-1.0_forever.zip")
        );
        // An addon whose own name starts with `NoLib` is not treated as a nolib zip.
        assert_eq!(
            chosen(GameFlavor::Forever, &["NoLib-1.0-forever.zip"], None).as_deref(),
            Some("NoLib-1.0-forever.zip")
        );
    }

    #[test]
    fn a_name_that_merely_contains_a_flavor_is_not_a_suffix() {
        // `ClassicCastbars` names no game; `-classic` does, so that zip is set aside.
        assert_eq!(
            chosen(
                GameFlavor::Retail,
                &["ClassicCastbars-1.0.zip", "ClassicCastbars-1.0-classic.zip"],
                None
            )
            .as_deref(),
            Some("ClassicCastbars-1.0.zip")
        );
        assert_eq!(
            chosen(
                GameFlavor::ClassicEra,
                &["ClassicCastbars-1.0.zip", "ClassicCastbars-1.0-classic.zip"],
                None
            )
            .as_deref(),
            Some("ClassicCastbars-1.0-classic.zip")
        );
    }

    #[test]
    fn select_release_asset_returns_multiple_with_repo_match_sorted_first() {
        let list = assets(&[
            "Polestar_Recorder-0.4.5.2.zip",
            "Polestar-0.4.5.2.zip",
            "SHA256SUMS",
        ]);
        let choice = select_release_asset(GameFlavor::Forever, &list, None, Some("polestar"));
        let ReleaseAssetChoice::Multiple(candidates) = choice else {
            panic!("expected Multiple, got {choice:?}");
        };
        let names: Vec<&str> = candidates.iter().map(|asset| asset.name.as_str()).collect();
        assert_eq!(
            names,
            ["Polestar-0.4.5.2.zip", "Polestar_Recorder-0.4.5.2.zip"]
        );
    }

    #[test]
    fn select_release_asset_keeps_none_distinct_from_multiple() {
        let classic_only = assets(&["Foo-1.0-classic.zip"]);
        assert_eq!(
            select_release_asset(GameFlavor::Retail, &classic_only, None, Some("Foo")),
            ReleaseAssetChoice::None
        );

        let two_forever = assets(&[
            "Bar-1.0-forever.zip",
            "Foo-1.0-forever.zip",
            "Foo-1.0-nolib-forever.zip",
        ]);
        let ReleaseAssetChoice::Multiple(candidates) =
            select_release_asset(GameFlavor::Forever, &two_forever, None, Some("Foo"))
        else {
            panic!("expected Multiple");
        };
        let names: Vec<&str> = candidates.iter().map(|asset| asset.name.as_str()).collect();
        assert_eq!(names, ["Foo-1.0-forever.zip", "Bar-1.0-forever.zip"]);
    }

    #[test]
    fn derive_asset_pattern_replaces_release_version_and_keeps_static_names() {
        assert_eq!(
            derive_asset_pattern("Polestar-0.4.5.2.zip", "v0.4.5.2"),
            "Polestar-{version}.zip"
        );
        assert_eq!(
            derive_asset_pattern("Polestar_Recorder-0.4.5.2.zip", "v0.4.5.2"),
            "Polestar_Recorder-{version}.zip"
        );
        assert_eq!(
            derive_asset_pattern("OpenMap-v0.8.10-forever.zip", "v0.8.10"),
            "OpenMap-{version}-forever.zip"
        );
        assert_eq!(
            derive_asset_pattern("Polestar-0.4.5.2.zip", "release-2026"),
            "Polestar-{version}.zip"
        );
        assert_eq!(
            derive_asset_pattern("Polestar.zip", "v0.4.5.2"),
            "Polestar.zip"
        );
    }

    #[test]
    fn match_release_asset_tracks_across_versions_without_matching_companion_zips() {
        let next_release = assets(&[
            "Polestar-0.4.6.0.zip",
            "Polestar-Recorder-0.4.6.0.zip",
            "Polestar_Recorder-0.4.6.0.zip",
        ]);
        assert_eq!(
            match_release_asset("Polestar-{version}.zip", "v0.4.6.0", &next_release),
            AssetMatch::Matched(&next_release[0])
        );
        assert_eq!(
            match_release_asset("Polestar_Recorder-{version}.zip", "v0.4.6.0", &next_release),
            AssetMatch::Matched(&next_release[2])
        );
        // Even when the tag does not match the filename's version string verbatim,
        // `{version}` matches only a version-like token, never `Recorder-0.4.6.0`.
        assert_eq!(
            match_release_asset("Polestar-{version}.zip", "2026-12-20", &next_release),
            AssetMatch::Matched(&next_release[0])
        );
        // Glob wildcard match works too.
        assert_eq!(
            match_release_asset("Polestar_*.zip", "v0.4.6.0", &next_release),
            AssetMatch::Matched(&next_release[2])
        );
        // Missing asset returns None instead of guessing.
        assert_eq!(
            match_release_asset("Missing-{version}.zip", "v0.4.6.0", &next_release),
            AssetMatch::None
        );
    }

    #[test]
    fn source_asset_helper_and_size_formatting() {
        assert!(is_github_source_asset("source"));
        assert!(is_github_source_asset(" SOURCE "));
        assert!(!is_github_source_asset("source.zip"));
        assert_eq!(format_asset_size(512), "512 B");
        assert_eq!(format_asset_size(122_880), "120 KB");
        assert_eq!(format_asset_size(98_939_128), "94.4 MB");
    }
}
