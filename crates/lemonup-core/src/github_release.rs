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
//! Where names leave several zips, the one named after the repo is the addon if the release has
//! only extra addons beside it: polestar ships `Polestar-0.5.1.zip` beside
//! `Polestar_Recorder-0.5.1.zip`.
//!
//! Otherwise, or with several zips and none of them for this game, the caller installs the
//! source zipball as before.
//!
//! WoW Forever is in the Mainline family: its client loads `_Forever.toc` or `_Camelot.toc`,
//! then `_Mainline.toc`, then the base `.toc`. So when a release has nothing for Forever,
//! LemonUp takes the Mainline zip, which is what the game would load from a source copy too.

use serde::Deserialize;

use crate::{AddonRecord, GameFlavor};

/// The file name of the BigWigs packager's release metadata.
pub const RELEASE_JSON_NAME: &str = "release.json";

/// A file attached to a GitHub release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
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

/// The repository name to give [`choose_release_asset`]: `linked_name`, the name in the link, for
/// a new install (`tracked` is `None`) and for an installed copy that came from a release.
///
/// A copy from the source gets none, so where zip names leave several it stays on the source: the
/// source may hold folders the main zip lacks, and the update would remove them. What
/// `release.json` lists for the game still comes first.
///
/// A copy of an extra addon (`Foo_Config` of `Foo`) that has a zip of its own gets its folder's
/// name. That name settles nothing beside the repo's main zip, so the copy is not moved to it.
pub fn main_zip_name<'a>(
    linked_name: &'a str,
    tracked: Option<&'a AddonRecord>,
    assets: &[ReleaseAsset],
) -> Option<&'a str> {
    let Some(addon) = tracked else {
        return Some(linked_name);
    };
    addon.installed_release_tag()?;
    let is_an_extra = after_name(&addon.folder, linked_name)
        .is_some_and(|rest| rest.starts_with('_'))
        && assets
            .iter()
            .any(|asset| is_zip_named_after(&asset.name, &addon.folder));
    Some(if is_an_extra {
        &addon.folder
    } else {
        linked_name
    })
}

/// The folders in `owned` that `package_folders` lacks and that may be in `other_assets`, the
/// release's files beside the package: in a zip named after the folder, or in any extra addon of
/// a repo or of an owned folder, because a zip's name doesn't tell every folder it holds
/// (`Foo_Modules-2.0.zip`). `repos` are the repository's names: in the link and on GitHub, which
/// differ after a rename.
pub fn folders_maybe_in_other_zips(
    repos: &[&str],
    owned: &[String],
    package_folders: &[String],
    other_assets: &[ReleaseAsset],
) -> Vec<String> {
    let has_extra_addons = other_assets.iter().any(|asset| {
        repos.iter().any(|repo| is_extra_addon(&asset.name, repo))
            || owned
                .iter()
                .any(|folder| is_extra_addon(&asset.name, folder))
    });
    owned
        .iter()
        .filter(|folder| {
            !package_folders
                .iter()
                .any(|package| package.to_lowercase() == folder.to_lowercase())
                && (has_extra_addons
                    || other_assets
                        .iter()
                        .any(|asset| is_zip_named_after(&asset.name, folder)))
        })
        .cloned()
        .collect()
}

/// The release zip to install for `flavor`, or `None` to install the source zipball. `repo` is
/// the repository's name, which tells its addon from extra ones; without it, several zips mean
/// the source.
pub fn choose_release_asset<'a>(
    repo: Option<&str>,
    flavor: GameFlavor,
    assets: &'a [ReleaseAsset],
    release_json: Option<&ReleaseJson>,
) -> Option<&'a ReleaseAsset> {
    let zips = assets
        .iter()
        .filter(|asset| zip_stem(&asset.name).is_some())
        .collect::<Vec<_>>();
    if zips.is_empty() {
        return None;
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

    let stays_on_source = repo.is_none();
    let mut repo = repo.filter(|repo| only_the_repo_s_addons(&zips, repo));
    for tier in flavor_family(flavor) {
        if let Some(asset) = choose_tier_by_release_json(tier, &listed) {
            return Some(asset);
        }
        // Check unlisted zips by filename suffix before falling back to a lower tier (such as
        // mainline for Forever): some packager setups attach a `-forever.zip` without listing
        // it in `release.json`. Zips listed in `release.json` keep their metadata flavor.
        let matching = packaged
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
        if let Some(asset) = only_or_main_zip(repo, &matching) {
            return Some(asset);
        }
        // This tier has zips, but not one clear one: the repo's name must not settle on a lower
        // tier's zip instead, and a copy from the source stays there.
        if !matching.is_empty() {
            if stays_on_source {
                return None;
            }
            repo = None;
        }
    }

    if has_listed {
        return None;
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
    let left = packaged
        .iter()
        .copied()
        .filter(|asset| match name_flavor_suffix(&asset.name) {
            Some(suffix) => family_names(flavor).any(|name| name == suffix),
            None => loads_mainline || !a_zip_names_another_game,
        })
        .collect::<Vec<_>>();
    only_or_main_zip(repo, &left)
}

/// The only zip in `zips`, or with several the only one named after `repo`.
fn only_or_main_zip<'a>(repo: Option<&str>, zips: &[&'a ReleaseAsset]) -> Option<&'a ReleaseAsset> {
    if let [only] = zips {
        return Some(only);
    }
    let repo = repo?;
    let mut named = zips
        .iter()
        .copied()
        .filter(|asset| is_zip_named_after(&asset.name, repo));
    match (named.next(), named.next()) {
        (Some(main), None) => Some(main),
        _ => None,
    }
}

/// Whether every zip of the release is clearly the repo's own addon or an extra one beside it.
/// Any other zip (`Foo-Anniversary-1.0.zip`, `Foo-1.0-debug.zip`, `Foo_335.zip`) may be the same
/// addon for another game or another build, so then the repo's name must not pick a zip.
fn only_the_repo_s_addons(zips: &[&ReleaseAsset], repo: &str) -> bool {
    zips.iter().all(|asset| {
        let Some(version) = version_of_zip_named_after(&asset.name, repo) else {
            return is_extra_addon(&asset.name, repo);
        };
        let is_the_release_s = zips.iter().all(|other| {
            version_of_zip_named_after(&other.name, repo)
                .or_else(|| extra_addon(&other.name, repo).map(|(_, version)| version))
                == Some(version)
        });
        !version_may_say_a_game(version, is_the_release_s)
    })
}

/// Whether a zip's version says which game it is for, or may: `1.0+classic`, a client that private
/// servers run (`335`, `3.3.5a`), an interface number (`1.0-11508`), or a second version
/// (`2.4.3-1.0`, `1.0-1.15.8`). When every zip of the release has the version
/// (`is_the_release_s`), other numbers in it are the addon's own (`3.3.5`, `1.0-2`). Otherwise only
/// a plain version is (`1.0`, `v1.0-RC1`).
fn version_may_say_a_game(version: &str, is_the_release_s: bool) -> bool {
    const CLIENTS: &[&str] = &["1.12", "1.12.1", "2.4.3", "3.3.5", "4.3.4", "5.4.8"];
    const CLIENT_LABELS: &[&str] = &[
        "1121", "243", "335", "335a", "3.3.5a", "434", "548", "v335a", "v3.3.5a",
    ];
    let is_whole = |part: &str| part.chars().all(|digit| digit.is_ascii_digit());
    let is_interface = |part: &str| matches!(part.len(), 5 | 6) && is_whole(part);
    let version = version.to_ascii_lowercase();
    let says_a_game = version
        .split(|part: char| !part.is_alphabetic())
        .any(ends_in_a_game)
        || version
            .split(['-', '_', '+'])
            .any(|part| CLIENT_LABELS.contains(&part) || is_interface(part));
    if says_a_game {
        return true;
    }
    let numbers = version
        .split(['-', '_', '+'])
        .filter(|part| !is_pre_release(part))
        .collect::<Vec<_>>();
    let is_client = |part: &&str| CLIENTS.contains(part);
    match numbers[..] {
        [_] if is_the_release_s => false,
        [number] => (number.len() > 2 && is_whole(number)) || is_client(&number),
        _ if is_the_release_s => {
            numbers.iter().any(is_client)
                || numbers.iter().filter(|part| part.contains('.')).count() > 1
        }
        _ => true,
    }
}

/// Whether a zip's name is `addon` (a repo or an addon folder), ignoring case, with nothing after
/// it but a version, a game and `-nolib`: `Polestar-0.5.1.zip` and `Polestar-forever.zip` for
/// `polestar`, but not `Polestar_Recorder-0.5.1.zip` or `Polestar-0.5.1-Recorder.zip`.
fn is_zip_named_after(name: &str, addon: &str) -> bool {
    version_of_zip_named_after(name, addon).is_some()
}

/// The version in the name of a zip [named after](is_zip_named_after) `addon`, empty without one.
fn version_of_zip_named_after<'a>(name: &'a str, addon: &str) -> Option<&'a str> {
    let version = |stem: &'a str| match split_version(after_name(stem, addon)?)? {
        ("", version) => Some(version),
        _ => None,
    };
    // The whole name first: the addon's own name can end in a game (`Foo-classic`).
    zip_stem(name)
        .and_then(version)
        .or_else(|| stem_without_labels(name).and_then(version))
}

/// Whether a zip is an extra addon of the repo, named the way addon folders are: the repo's
/// name, `_` and a word (`Polestar_Recorder-0.5.1.zip`). A word with a digit or ending in a game
/// (`Foo_Classic-1.0.zip`, `Foo_335.zip`) may be the repo's own addon for another game.
fn is_extra_addon(name: &str, repo: &str) -> bool {
    let Some((extra, _)) = extra_addon(name, repo) else {
        return false;
    };
    extra.to_ascii_lowercase().split('_').all(|word| {
        !word.is_empty() && word.chars().all(char::is_alphabetic) && !ends_in_a_game(word)
    })
}

/// What follows the repo's name and `_` in a zip's name, as a name and a version.
fn extra_addon<'a>(name: &'a str, repo: &str) -> Option<(&'a str, &'a str)> {
    split_version(after_name(stem_without_labels(name)?, repo)?.strip_prefix('_')?)
}

/// Whether a lowercase word ends in the name of a game, also in ones no zip label uses. `era` only
/// counts on its own or after `classic`, because `camera` ends in it too.
fn ends_in_a_game(word: &str) -> bool {
    if word.ends_with("era") {
        return word == "era" || word.ends_with("classicera");
    }
    KNOWN_FLAVOR_SUFFIXES
        .iter()
        .chain(&[
            "anniversary",
            "bc",
            "crusade",
            "legion",
            "lich",
            "pandaria",
            "sod",
        ])
        .any(|game| word.ends_with(game))
}

/// What follows `name` at the start of `stem`, ignoring case.
fn after_name<'a>(stem: &'a str, name: &str) -> Option<&'a str> {
    let (start, rest) = stem.split_at_checked(name.len())?;
    start.eq_ignore_ascii_case(name).then_some(rest)
}

/// The zip's name without `.zip`, the one game it ends in and `-nolib`. A second game stays: with
/// `Foo-1.0-wrath-classic.zip` it is unclear which game the zip is for.
fn stem_without_labels(name: &str) -> Option<&str> {
    let without = |stem: &'_ str, labels: &[&str]| {
        labels
            .iter()
            .find(|label| ends_with_token(stem, label))
            .map_or(stem.len(), |label| stem.len() - label.len() - 1)
    };
    let mut stem = zip_stem(name)?;
    for labels in [&["nolib"][..], KNOWN_FLAVOR_SUFFIXES, &["nolib"]] {
        stem = &stem[..without(stem, labels)];
    }
    Some(stem)
}

/// `stem` as a name and a version: `Config` and `v1.0-RC1` for `Config-v1.0-RC1`. The version is
/// empty when there is none. `None` when anything but the version's own parts follows it.
fn split_version(stem: &str) -> Option<(&str, &str)> {
    let is_version = |part: &str| {
        part.strip_prefix(['v', 'V'])
            .unwrap_or(part)
            .starts_with(|first: char| first.is_ascii_digit())
    };
    let separators = stem.match_indices(['-', '_']).map(|(at, _)| at);
    let version_at = separators
        .map(|at| (at, &stem[at + 1..]))
        .find(|(_, rest)| is_version(rest));
    let Some((at, version)) = version_at else {
        return Some((stem, ""));
    };
    version
        .split(['-', '_'])
        .all(|part| is_version(part) || is_pre_release(part))
        .then(|| (&stem[..at], version))
}

/// Whether a part of a version is a pre-release label: `RC1`, `beta.2`.
fn is_pre_release(part: &str) -> bool {
    let label = part.trim_end_matches(|last: char| last.is_ascii_digit() || last == '.');
    ["alpha", "beta", "rc"]
        .iter()
        .any(|known| label.eq_ignore_ascii_case(known))
}

/// The best zip in `listed` matching `tier`, preferring a zip with its libraries (`nolib: false`).
fn choose_tier_by_release_json<'a>(
    tier: &FlavorTier,
    listed: &[(&ReleaseJsonEntry, &'a ReleaseAsset)],
) -> Option<&'a ReleaseAsset> {
    let mut supported = listed
        .iter()
        .filter(|(entry, _)| {
            entry.metadata.iter().any(|metadata| {
                tier.release_json
                    .iter()
                    .any(|name| metadata.flavor.eq_ignore_ascii_case(name))
            })
        })
        .collect::<Vec<_>>();
    supported.sort_by_key(|(entry, _)| entry.nolib);
    supported.first().map(|(_, asset)| *asset)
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
        ReleaseAsset, ReleaseJson, choose_release_asset, folders_maybe_in_other_zips,
        main_zip_name, release_json_asset,
    };
    use crate::{AddonRecord, GameFlavor, SourceKind};

    fn assets(names: &[&str]) -> Vec<ReleaseAsset> {
        names
            .iter()
            .map(|name| ReleaseAsset {
                name: (*name).to_string(),
                download_url: format!("https://example.invalid/{name}"),
            })
            .collect()
    }

    fn chosen(
        flavor: GameFlavor,
        names: &[&str],
        release_json: Option<&ReleaseJson>,
    ) -> Option<String> {
        let assets = assets(names);
        choose_release_asset(None, flavor, &assets, release_json).map(|asset| asset.name.clone())
    }

    fn chosen_in(
        repo: &str,
        flavor: GameFlavor,
        names: &[&str],
        release_json: Option<&ReleaseJson>,
    ) -> Option<String> {
        let assets = assets(names);
        choose_release_asset(Some(repo), flavor, &assets, release_json)
            .map(|asset| asset.name.clone())
    }

    #[test]
    fn with_several_zips_left_the_one_named_after_the_repo_is_the_addon() {
        // Polestar's release files.
        let names = [
            "Polestar-0.5.1.zip",
            "Polestar_Recorder-0.5.1.zip",
            "SHA256SUMS",
        ];
        for flavor in GameFlavor::ALL {
            assert_eq!(
                chosen_in("polestar", flavor, &names, None).as_deref(),
                Some("Polestar-0.5.1.zip"),
                "{flavor:?}"
            );
        }
        for main in [
            "Foo.zip",
            "foo-v1.0.zip",
            "Foo_1.0.zip",
            "Foo-v1.0-2.zip",
            "Foo-2026-12-01.zip",
            "Foo-1.0-RC1.zip",
            "Foo-1.0-beta.2.zip",
        ] {
            let extra = format!("Foo_Config{}", &main[3..]);
            assert_eq!(
                chosen_in("Foo", GameFlavor::Retail, &[&extra, main], None).as_deref(),
                Some(main)
            );
        }
    }

    #[test]
    fn the_game_s_zip_named_after_the_repo_wins_over_its_extras_and_other_games() {
        let names = [
            "Foo-1.0-forever.zip",
            "Foo_Config-1.0-forever.zip",
            "Foo-1.0-retail.zip",
            "Foo_Config-1.0-retail.zip",
        ];
        assert_eq!(
            chosen_in("foo", GameFlavor::Forever, &names, None).as_deref(),
            Some("Foo-1.0-forever.zip")
        );
        assert_eq!(
            chosen_in("foo", GameFlavor::Retail, &names, None).as_deref(),
            Some("Foo-1.0-retail.zip")
        );
        assert_eq!(chosen_in("foo", GameFlavor::Mists, &names, None), None);
    }

    #[test]
    fn a_repo_whose_own_name_ends_in_a_game_or_a_number_matches_its_zip() {
        for (repo, names) in [
            ("Foo-2", ["Foo-2-1.0.zip", "Foo-2_Config-1.0.zip"]),
            ("Foo-3D", ["Foo-3D.zip", "Foo-3D_Config.zip"]),
        ] {
            assert_eq!(
                chosen_in(repo, GameFlavor::Retail, &names, None).as_deref(),
                Some(names[0])
            );
        }
        for main in ["Foo-classic.zip", "Foo-Classic-1.0.zip"] {
            assert_eq!(
                chosen_in(
                    "Foo-classic",
                    GameFlavor::ClassicEra,
                    &[main, "Foo-Classic_Config-1.0.zip"],
                    None
                )
                .as_deref(),
                Some(main)
            );
        }
    }

    #[test]
    fn a_zip_for_another_game_or_build_beside_the_main_zip_means_the_source() {
        for other in [
            "Foo-Classic-1.0.zip",
            "Foo_Classic-v1.0.zip",
            "FooClassic-1.0.zip",
            "Foo-BCC-1.0.zip",
            "Foo-1.0-classic-beta.zip",
            "Foo-1.0-sod.zip",
            "Foo-SoD-1.0.zip",
            "Foo-1.0-debug.zip",
            "Foo-Anniversary-1.0.zip",
            "Foo_Anniversary-1.0.zip",
            "Foo_Burning_Crusade-1.0.zip",
            "Foo_Lich_King-1.0.zip",
            "Foo-Classic1.15-1.0.zip",
            "Foo-WotLK335-1.0.zip",
            "Foo.3.3.5.zip",
            "Foo3.3.5.zip",
            "Foo-r335.zip",
        ] {
            for flavor in GameFlavor::ALL {
                assert_eq!(
                    chosen_in("Foo", flavor, &["Foo-1.0.zip", other], None),
                    None,
                    "{other} for {flavor:?}"
                );
            }
        }
        // The repo's own name can say a game, and a zip can be the other game's.
        for (repo, names) in [
            ("Foo-Classic", ["Foo-Classic-1.0.zip", "Foo-1.0.zip"]),
            ("FooClassic", ["FooClassic-1.0.zip", "Foo-1.0.zip"]),
            ("Foo", ["Foo-3.3.5a.zip", "Foo-retail-1.0.zip"]),
        ] {
            for flavor in GameFlavor::ALL {
                assert_eq!(
                    chosen_in(repo, flavor, &names, None),
                    None,
                    "{names:?} for {flavor:?}"
                );
            }
        }
    }

    #[test]
    fn only_new_installs_and_copies_from_a_release_get_the_repo_s_name() {
        let zips = assets(&["Foo-1.0.zip", "Foo_Config-1.0.zip"]);
        assert_eq!(main_zip_name("Foo", None, &zips), Some("Foo"));
        let mut addon = AddonRecord::new("Foo", "Foo", SourceKind::GitHub);
        // Neither a tag nor a commit: an old copy from the source.
        assert_eq!(main_zip_name("Foo", Some(&addon), &zips), None);
        addon.release_tag = Some("v1.0".to_string());
        assert_eq!(main_zip_name("Foo", Some(&addon), &zips), Some("Foo"));
        addon.git_commit = Some("0f4d2e4b6123456789".to_string());
        assert_eq!(main_zip_name("Foo", Some(&addon), &zips), None);
    }

    #[test]
    fn a_copy_of_an_extra_addon_with_its_own_zip_is_not_moved_to_the_main_addon() {
        let mut addon = AddonRecord::new("Foo_Sounds", "Foo_Sounds", SourceKind::GitHub);
        addon.release_tag = Some("1".to_string());
        let pick = |addon: &AddonRecord, names: &[&str]| {
            let assets = assets(names);
            let name = main_zip_name("Foo", Some(addon), &assets);
            choose_release_asset(name, GameFlavor::Forever, &assets, None)
                .map(|asset| asset.name.clone())
        };
        let names = [
            "Foo-2-forever.zip",
            "Foo_Sounds-2-forever.zip",
            "Foo_Sounds-2-retail.zip",
        ];
        assert_eq!(
            pick(&addon, &names).as_deref(),
            Some("Foo_Sounds-2-retail.zip")
        );
        // The main addon's folder can have such a name too: then it has no zip of its own.
        addon.folder = "Foo_Core".to_string();
        assert_eq!(pick(&addon, &names).as_deref(), Some("Foo-2-forever.zip"));
    }

    #[test]
    fn a_main_zip_whose_version_says_a_game_means_the_source() {
        for names in [
            ["Foo_335.zip", "Foo_Config-1.0.zip"],
            ["Foo-335a.zip", "Foo_Config-335a.zip"],
            ["Foo_335.zip", "Foo_Config_335.zip"],
            ["Foo-3.3.5.zip", "Foo_Config-1.0.zip"],
            ["Foo-3.3.5a.zip", "Foo_Config-3.3.5a.zip"],
            ["Foo-1.0-335.zip", "Foo_Config-1.0.zip"],
            ["Foo-1.0+335.zip", "Foo_Config-1.0.zip"],
            ["Foo-1.0+335.zip", "Foo_Config-1.0+335.zip"],
            ["Foo-1.0+3.3.5a.zip", "Foo_Config-1.0.zip"],
            ["Foo-v3.3.5a.zip", "Foo_Config-1.0.zip"],
            ["Foo-1.0-1121.zip", "Foo_Config-1.0-1121.zip"],
            ["Foo-1.0-1.15.8.zip", "Foo_Config-1.0.zip"],
            ["Foo-11508.zip", "Foo_Config-1.0.zip"],
            ["Foo-2.0-11508.zip", "Foo_Config-2.0-11508.zip"],
            ["Foo-2.0_120105.zip", "Foo_Config-2.0_120105.zip"],
            ["Foo-2.4.3-1.0.zip", "Foo_Config-1.0.zip"],
            ["Foo-2.4.3-1.0.zip", "Foo_Config-2.4.3-1.0.zip"],
            ["Foo-1.0-2.4.3.zip", "Foo_Config-1.0-2.4.3.zip"],
            ["Foo-3-2.4.3.zip", "Foo_Config-3-2.4.3.zip"],
            ["Foo-2.0+1.15.8.zip", "Foo_Config-2.0+1.15.8.zip"],
            ["Foo-1.0+classic.zip", "Foo_Config-1.0.zip"],
            ["Foo-1.0classic.zip", "Foo_Config-1.0classic.zip"],
            ["Foo-1.0+sod.zip", "Foo_Config-1.0.zip"],
        ] {
            for flavor in GameFlavor::ALL {
                assert_eq!(
                    chosen_in("Foo", flavor, &names, None),
                    None,
                    "{names:?} for {flavor:?}"
                );
            }
        }
        // The addon's own version, on every zip of the release or marked as one.
        for names in [
            ["Foo-3.3.5.zip", "Foo_Config-3.3.5.zip"],
            ["Foo-v3.3.5.zip", "Foo_Config-1.0.zip"],
            ["Foo-1.0.zip", "Foo_Camera-1.0.zip"],
            ["Foo-1.0+2.zip", "Foo_Config-1.0+2.zip"],
            ["Foo-1.0-beta.2.zip", "Foo_Config-1.0-beta.2.zip"],
            ["Foo-12.zip", "Foo_Config-3.zip"],
            ["Foo-1.2-beta.zip", "Foo_Config-1.0.zip"],
        ] {
            assert_eq!(
                chosen_in("Foo", GameFlavor::Retail, &names, None).as_deref(),
                Some(names[0])
            );
        }
    }

    #[test]
    fn a_folder_the_package_lacks_may_be_in_another_zip_only_when_there_is_one() {
        let owned = ["Foo", "Foo_Config", "Foo_Media", "Foo_Old"].map(str::to_string);
        let package = ["Foo", "foo_media"].map(str::to_string);
        let missing = |repo: &str, names: &[&str]| {
            folders_maybe_in_other_zips(&[repo], &owned, &package, &assets(names))
        };
        for names in [
            ["Foo-2.0.zip", "Foo_Config-2.0.zip"],
            ["Foo-2.0.zip", "Foo_Modules-2.0.zip"],
        ] {
            for repo in ["foo", "renamed"] {
                assert_eq!(missing(repo, &names), ["Foo_Config", "Foo_Old"]);
            }
        }
        // Zips of the same addon: what the package lacks is gone.
        let names = ["Foo-2.0.zip", "Foo-2.0-nolib.zip", "Foo-2.0-classic.zip"];
        assert!(missing("Foo", &names).is_empty());
        assert!(missing("Foo", &[]).is_empty());
        // Named after the folder, though not an extra addon by its name.
        let owned = ["Foo", "FooClassic", "FooOld"].map(str::to_string);
        assert_eq!(
            folders_maybe_in_other_zips(
                &["Foo"],
                &owned,
                &package,
                &assets(&["FooClassic-2.0.zip"])
            ),
            ["FooClassic"]
        );
    }

    #[test]
    fn a_zip_ending_in_two_games_means_the_source() {
        let names = [
            "Foo-1.0-wrath-classic.zip",
            "Foo_Config-1.0-wrath-classic.zip",
        ];
        assert_eq!(chosen_in("Foo", GameFlavor::ClassicEra, &names, None), None);
    }

    #[test]
    fn forever_s_zip_named_after_the_repo_wins_over_the_only_retail_zip() {
        let names = [
            "Foo-1.0-forever.zip",
            "Foo_Config-1.0-forever.zip",
            "Foo-1.0-retail.zip",
        ];
        assert_eq!(
            chosen_in("Foo", GameFlavor::Forever, &names, None).as_deref(),
            Some("Foo-1.0-forever.zip")
        );
        // A copy from the source stays there instead of taking the Retail zip.
        assert_eq!(chosen(GameFlavor::Forever, &names, None), None);
    }

    #[test]
    fn the_repo_s_name_never_picks_a_retail_zip_when_forever_s_own_is_unclear() {
        for forever in [
            &["Foo-Forever-1.0.zip"][..],
            &["Foo-1.0-forever.zip", "Foo-1.1-forever.zip"],
        ] {
            let mut names = vec!["Foo-1.0-retail.zip", "Foo_Config-1.0-retail.zip"];
            names.extend(forever);
            assert_eq!(chosen_in("Foo", GameFlavor::Forever, &names, None), None);
        }
    }

    #[test]
    fn several_zips_without_one_clear_main_zip_mean_the_source() {
        for names in [
            // None is named after the repo.
            ["Foo_Core-1.0.zip", "Foo_Config-1.0.zip"],
            ["Foobar-1.0.zip", "Foo-1.0-Config.zip"],
            // Both are.
            ["Foo-1.0.zip", "Foo-1.1.zip"],
        ] {
            assert_eq!(
                chosen_in("Foo", GameFlavor::Retail, &names, None),
                None,
                "{names:?}"
            );
        }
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
}
