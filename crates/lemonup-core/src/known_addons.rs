//! Addons LemonUp knows by name, from the hand-vetted `known_addons.toml`.
//!
//! A GitHub entry names the repository LemonUp installs it from and GitHub's
//! numeric id for it, so a repository that changed hands can be told apart
//! from the one that was vetted. A CurseForge-only entry is listed so Install
//! search can show it, but it has nothing to install.
//!
//! An entry with a `pick` line is one of the Picks: an addon suggested for
//! its games before anything is typed in Install. Wago.io, WoWInterface and
//! TukUI entries are only Picks, so each needs one; Install search finds
//! those addons through their own source. It needs no network.

use std::sync::OnceLock;

use serde::Deserialize;

use crate::domain::GameFlavor;
use crate::search_rank::{GAME_WORDS, any_name_has_every_word, parse_query};

const KNOWN_ADDONS_TOML: &str = include_str!("../known_addons.toml");

/// An addon on the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownAddon {
    pub name: String,
    pub source: KnownSource,
    /// The games the addon is listed for.
    pub games: Vec<GameFlavor>,
    /// Why it is one of the Picks for its games, in one line. `None` when it
    /// is not a Pick.
    pub pick: Option<String>,
}

/// Where a known addon comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KnownSource {
    /// A GitHub repository, with GitHub's numeric id for it.
    GitHub {
        owner: String,
        repo: String,
        id: u64,
    },
    /// Only on CurseForge: shown in Install search, not installable.
    CurseForgeOnly,
    /// A Wago.io addon: the slug in its page link and Wago.io's id for it.
    Wago { slug: String, id: String },
    /// A WoWInterface addon, by its numeric id.
    WowInterface { id: u64 },
    /// A TukUI addon, by its slug: `elvui` or `tukui`.
    Tukui { slug: String },
}

impl KnownSource {
    /// Whether Install search lists the entry by name. Wago.io, WoWInterface
    /// and TukUI addons are found through their own source instead.
    fn shown_in_search(&self) -> bool {
        matches!(self, Self::GitHub { .. } | Self::CurseForgeOnly)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KnownAddonsFile {
    #[serde(default)]
    addon: Vec<RawAddon>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAddon {
    name: String,
    github: Option<String>,
    github_id: Option<u64>,
    #[serde(default)]
    curseforge_only: bool,
    wago: Option<String>,
    wago_id: Option<String>,
    wowinterface: Option<u64>,
    tukui: Option<String>,
    pick: Option<String>,
    #[serde(default)]
    games: Vec<GameFlavor>,
}

/// Parses and checks a list. Any entry that is not valid is an error that
/// names it.
pub fn parse_known_addons(text: &str) -> Result<Vec<KnownAddon>, String> {
    let file: KnownAddonsFile =
        toml::from_str(text).map_err(|error| format!("known addons list: {error}"))?;
    let mut list: Vec<KnownAddon> = Vec::with_capacity(file.addon.len());
    for raw in file.addon {
        let entry = check_entry(raw)?;
        if let Some(other) = list
            .iter()
            .find(|other| other.name.eq_ignore_ascii_case(&entry.name))
        {
            return Err(format!(
                "known addons list: '{}' and '{}' have the same name",
                other.name, entry.name
            ));
        }
        if let KnownSource::GitHub { owner, repo, .. } = &entry.source
            && let Some(other) = list.iter().find(|other| {
                matches!(
                    &other.source,
                    KnownSource::GitHub { owner: other_owner, repo: other_repo, .. }
                        if other_owner.eq_ignore_ascii_case(owner)
                            && other_repo.eq_ignore_ascii_case(repo)
                )
            })
        {
            return Err(format!(
                "known addons list: '{}' and '{}' have the same repository {owner}/{repo}",
                other.name, entry.name
            ));
        }
        // One id is one repository, so a second entry with it names that
        // repository under an old or new path.
        if let KnownSource::GitHub { id, .. } = &entry.source
            && let Some(other) = list.iter().find(|other| {
                matches!(&other.source, KnownSource::GitHub { id: other_id, .. } if other_id == id)
            })
        {
            return Err(format!(
                "known addons list: '{}' and '{}' have the same github_id {id}",
                other.name, entry.name
            ));
        }
        if let Some(other) = list
            .iter()
            .find(|other| same_addon(&other.source, &entry.source))
        {
            return Err(format!(
                "known addons list: '{}' and '{}' are the same addon",
                other.name, entry.name
            ));
        }
        list.push(entry);
    }
    Ok(list)
}

/// Whether two Wago.io, WoWInterface or TukUI sources name the same addon.
/// GitHub entries are compared by repository and id above.
fn same_addon(left: &KnownSource, right: &KnownSource) -> bool {
    match (left, right) {
        (
            KnownSource::Wago { slug, id },
            KnownSource::Wago {
                slug: other_slug,
                id: other_id,
            },
        ) => slug == other_slug || id == other_id,
        (KnownSource::WowInterface { id }, KnownSource::WowInterface { id: other_id }) => {
            id == other_id
        }
        (KnownSource::Tukui { slug }, KnownSource::Tukui { slug: other_slug }) => {
            slug == other_slug
        }
        _ => false,
    }
}

fn check_entry(raw: RawAddon) -> Result<KnownAddon, String> {
    let name = raw.name.trim().to_string();
    if name.is_empty() {
        return Err("known addons list: an entry has no name".to_string());
    }
    if raw.games.is_empty() {
        return Err(format!("known addons list: '{name}' has no games"));
    }
    if let Some(game) = raw
        .games
        .iter()
        .enumerate()
        .find_map(|(index, game)| raw.games[..index].contains(game).then_some(game))
    {
        return Err(format!(
            "known addons list: '{name}' lists the game {game:?} twice"
        ));
    }
    let pick = match raw.pick {
        None => None,
        Some(line) => {
            // Checked before trimming, so a line break at either end is refused too.
            let breaks = line.chars().any(|character| {
                character.is_control() || matches!(character, '\u{2028}' | '\u{2029}')
            });
            let line = line.trim().to_string();
            if line.is_empty() || breaks {
                return Err(format!(
                    "known addons list: '{name}' needs its pick on one line, not empty"
                ));
            }
            Some(line)
        }
    };
    let sources = [
        raw.github.is_some(),
        raw.curseforge_only,
        raw.wago.is_some(),
        raw.wowinterface.is_some(),
        raw.tukui.is_some(),
    ]
    .into_iter()
    .filter(|named| *named)
    .count();
    if sources == 0 {
        return Err(format!(
            "known addons list: '{name}' names none of github, curseforge_only, wago, \
             wowinterface and tukui"
        ));
    }
    if sources > 1 {
        return Err(format!(
            "known addons list: '{name}' names more than one of github, curseforge_only, wago, \
             wowinterface and tukui"
        ));
    }
    if raw.github_id.is_some() && raw.github.is_none() && !raw.curseforge_only {
        return Err(format!(
            "known addons list: '{name}' has a github_id but no github"
        ));
    }
    if raw.wago_id.is_some() && raw.wago.is_none() {
        return Err(format!(
            "known addons list: '{name}' has a wago_id but no wago"
        ));
    }
    if let Some(slug) = raw.wago {
        if !is_slug(&slug) {
            return Err(format!(
                "known addons list: '{name}' wago '{slug}' is not a Wago.io slug"
            ));
        }
        let id = match raw.wago_id {
            // The slug pasted as the id is the easy mistake: both are letters.
            Some(id) if is_wago_id(&id) && !id.eq_ignore_ascii_case(&slug) => id,
            _ => {
                return Err(format!(
                    "known addons list: '{name}' needs the wago_id Wago.io gives the addon"
                ));
            }
        };
        return only_pick(name, KnownSource::Wago { slug, id }, raw.games, pick);
    }
    if let Some(id) = raw.wowinterface {
        if id == 0 {
            return Err(format!(
                "known addons list: '{name}' needs a wowinterface id above 0"
            ));
        }
        return only_pick(name, KnownSource::WowInterface { id }, raw.games, pick);
    }
    if let Some(slug) = raw.tukui {
        // The two packages LemonUp installs from TukUI.
        if !TUKUI_SLUGS.contains(&slug.as_str()) {
            return Err(format!(
                "known addons list: '{name}' tukui '{slug}' is not elvui or tukui"
            ));
        }
        return only_pick(name, KnownSource::Tukui { slug }, raw.games, pick);
    }
    // Exactly one source is named, and it is github or curseforge_only.
    let source = match raw.github {
        None => {
            if raw.github_id.is_some() {
                return Err(format!(
                    "known addons list: '{name}' is CurseForge-only and has a github_id"
                ));
            }
            // A Pick is something to install, and this has nothing to install.
            if pick.is_some() {
                return Err(format!(
                    "known addons list: '{name}' is CurseForge-only and can't be a pick"
                ));
            }
            KnownSource::CurseForgeOnly
        }
        Some(github) => {
            let (owner, repo) = split_repository(&github).ok_or_else(|| {
                format!("known addons list: '{name}' github '{github}' is not owner/repo")
            })?;
            let id = match raw.github_id {
                Some(id) if id > 0 => id,
                _ => {
                    return Err(format!(
                        "known addons list: '{name}' needs a github_id above 0"
                    ));
                }
            };
            KnownSource::GitHub { owner, repo, id }
        }
    };
    Ok(KnownAddon {
        name,
        source,
        games: raw.games,
        pick,
    })
}

/// A Wago.io, WoWInterface or TukUI entry: it is on the list only as a Pick.
fn only_pick(
    name: String,
    source: KnownSource,
    games: Vec<GameFlavor>,
    pick: Option<String>,
) -> Result<KnownAddon, String> {
    if pick.is_none() {
        return Err(format!(
            "known addons list: '{name}' is only on the list as a pick and needs a pick line"
        ));
    }
    Ok(KnownAddon {
        name,
        source,
        games,
        pick,
    })
}

/// The TukUI slugs LemonUp can install.
const TUKUI_SLUGS: [&str; 2] = ["elvui", "tukui"];

/// The longest Wago.io slug or id the list takes, the same limit
/// `parse_wago_target` puts on a slug typed on its own.
const MAX_WAGO_TEXT: usize = 200;

/// Lowercase ASCII letters, digits and single dashes inside, as in
/// `addons.wago.io/addons/dungeon-journal`.
fn is_slug(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_WAGO_TEXT
        && text.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
        })
        && !text.starts_with('-')
        && !text.ends_with('-')
        && !text.contains("--")
}

/// Wago.io's addon id: ASCII letters and digits, such as `BKpEqZGE`.
fn is_wago_id(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_WAGO_TEXT
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
}

/// `owner/repo` with two parts of ASCII letters, digits, `-`, `_` and `.`,
/// neither only dots, and a repo that does not end in `.git`: the names a
/// GitHub link can carry as they are.
fn split_repository(text: &str) -> Option<(String, String)> {
    let (owner, repo) = text.split_once('/')?;
    let valid = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "-_.".contains(character))
            && !part.chars().all(|character| character == '.')
    };
    let git_suffix = repo.to_ascii_lowercase().ends_with(".git");
    (valid(owner) && valid(repo) && !git_suffix).then(|| (owner.to_string(), repo.to_string()))
}

/// The list LemonUp ships with, parsed once. Empty if the embedded file does
/// not parse; a test keeps that from happening in a release.
pub fn known_addons() -> &'static [KnownAddon] {
    static LIST: OnceLock<Vec<KnownAddon>> = OnceLock::new();
    LIST.get_or_init(|| parse_known_addons(KNOWN_ADDONS_TOML).unwrap_or_default())
}

/// The entries listed for `flavor` whose name has every word of `query`,
/// matched the way Install search matches names. An empty query matches
/// nothing. Keeps the list's order.
pub fn matching_known_addons<'a>(
    list: &'a [KnownAddon],
    query: &str,
    flavor: GameFlavor,
) -> Vec<&'a KnownAddon> {
    if parse_query(query, &GAME_WORDS).words.is_empty() {
        return Vec::new();
    }
    list.iter()
        .filter(|addon| addon.source.shown_in_search())
        .filter(|addon| addon.games.contains(&flavor))
        .filter(|addon| any_name_has_every_word(query, &GAME_WORDS, &[addon.name.as_str()]))
        .collect()
}

/// The Picks for `flavor`, in the list's order.
pub fn picks(list: &[KnownAddon], flavor: GameFlavor) -> Vec<&KnownAddon> {
    list.iter()
        .filter(|addon| addon.pick.is_some() && addon.games.contains(&flavor))
        .collect()
}

/// The GitHub entry for `owner/repo`, ignoring case.
pub fn find_known_github_repo<'a>(
    list: &'a [KnownAddon],
    owner: &str,
    repo: &str,
) -> Option<&'a KnownAddon> {
    list.iter().find(|addon| match &addon.source {
        KnownSource::GitHub {
            owner: known_owner,
            repo: known_repo,
            ..
        } => known_owner.eq_ignore_ascii_case(owner) && known_repo.eq_ignore_ascii_case(repo),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(text: &str) -> Vec<KnownAddon> {
        parse_known_addons(text).expect("test list parses")
    }

    fn sample() -> Vec<KnownAddon> {
        list(
            r#"
[[addon]]
name = "OpenMap"
github = "openmap-world/openmap"
github_id = 10
games = ["forever", "retail"]

[[addon]]
name = "Forever Loot Sparkles"
github = "svengabr/ForeverLootSparkles"
github_id = 20
games = ["forever"]

[[addon]]
name = "Leatrix Plus"
curseforge_only = true
games = ["forever", "retail"]
"#,
        )
    }

    #[test]
    fn the_embedded_file_parses_and_is_not_empty() {
        let parsed = parse_known_addons(include_str!("../known_addons.toml"))
            .expect("known_addons.toml is valid");
        assert!(!parsed.is_empty());
        assert_eq!(known_addons().len(), parsed.len());
    }

    #[test]
    fn a_valid_entry_is_read() {
        let parsed = sample();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].name, "OpenMap");
        assert_eq!(
            parsed[0].source,
            KnownSource::GitHub {
                owner: "openmap-world".to_string(),
                repo: "openmap".to_string(),
                id: 10,
            }
        );
        assert_eq!(
            parsed[0].games,
            vec![GameFlavor::Forever, GameFlavor::Retail]
        );
        assert_eq!(parsed[2].source, KnownSource::CurseForgeOnly);
    }

    fn error_of(text: &str) -> String {
        parse_known_addons(text).expect_err("the list is not valid")
    }

    #[test]
    fn an_entry_with_github_and_curseforge_only_is_refused() {
        let error = error_of(
            "[[addon]]\nname = \"A\"\ngithub = \"o/r\"\ngithub_id = 1\ncurseforge_only = true\n\
             games = [\"forever\"]\n",
        );
        assert!(error.contains("'A'"), "{error}");
    }

    #[test]
    fn an_entry_with_neither_source_is_refused() {
        let error = error_of("[[addon]]\nname = \"A\"\ngames = [\"forever\"]\n");
        assert!(error.contains("'A' names none of"), "{error}");
    }

    #[test]
    fn a_github_value_must_be_owner_slash_repo() {
        for bad in ["owner", "owner/", "/repo", "a/b/c", "", "/", " /repo"] {
            let text = format!(
                "[[addon]]\nname = \"A\"\ngithub = \"{bad}\"\ngithub_id = 1\ngames = [\"forever\"]\n"
            );
            assert!(parse_known_addons(&text).is_err(), "'{bad}' was accepted");
        }
    }

    #[test]
    fn a_github_entry_needs_an_id_above_zero() {
        let missing = "[[addon]]\nname = \"A\"\ngithub = \"o/r\"\ngames = [\"forever\"]\n";
        let zero =
            "[[addon]]\nname = \"A\"\ngithub = \"o/r\"\ngithub_id = 0\ngames = [\"forever\"]\n";
        assert!(parse_known_addons(missing).is_err());
        assert!(parse_known_addons(zero).is_err());
    }

    #[test]
    fn an_entry_needs_a_game() {
        let none = "[[addon]]\nname = \"A\"\ncurseforge_only = true\n";
        let empty = "[[addon]]\nname = \"A\"\ncurseforge_only = true\ngames = []\n";
        assert!(parse_known_addons(none).is_err());
        assert!(parse_known_addons(empty).is_err());
    }

    #[test]
    fn a_game_must_be_a_known_flavor() {
        // `classic` names no game: it could mean Classic Era, the `_classic_` folder (MoP
        // Classic) or every Classic game.
        for game in ["titan", "classic"] {
            let text =
                format!("[[addon]]\nname = \"A\"\ncurseforge_only = true\ngames = [\"{game}\"]\n");
            assert!(parse_known_addons(&text).is_err(), "{game}");
        }
    }

    #[test]
    fn an_entry_can_list_the_classic_games() {
        let text = "[[addon]]\nname = \"Bags\"\ncurseforge_only = true\n\
                    games = [\"classic_era\", \"tbc\", \"wrath\", \"cata\", \"mists\"]\n";
        let list = parse_known_addons(text).expect("parse");
        for flavor in [
            GameFlavor::ClassicEra,
            GameFlavor::Tbc,
            GameFlavor::Wrath,
            GameFlavor::Cata,
            GameFlavor::Mists,
        ] {
            assert_eq!(matching_known_addons(&list, "bags", flavor).len(), 1);
        }
        assert!(matching_known_addons(&list, "bags", GameFlavor::Retail).is_empty());
        assert!(matching_known_addons(&list, "bags", GameFlavor::Forever).is_empty());
    }

    fn github_entry(github: &str) -> String {
        format!(
            "[[addon]]\nname = \"A\"\ngithub = \"{github}\"\ngithub_id = 1\ngames = [\"forever\"]\n"
        )
    }

    #[test]
    fn a_repository_may_have_letters_digits_dashes_underscores_and_dots() {
        let list = list(&github_entry("Some-Owner_2/repo.name-3_x"));
        assert!(matches!(
            &list[0].source,
            KnownSource::GitHub { owner, repo, .. }
                if owner == "Some-Owner_2" && repo == "repo.name-3_x"
        ));
    }

    #[test]
    fn a_repository_with_another_character_is_refused() {
        for github in [
            "own er/repo",
            "owner/re po",
            "owner/repo!",
            "ow+ner/repo",
            "owner/rep\u{e9}",
        ] {
            assert!(
                parse_known_addons(&github_entry(github)).is_err(),
                "'{github}' was accepted"
            );
        }
    }

    #[test]
    fn a_repository_ending_in_git_is_refused() {
        for github in ["owner/repo.git", "owner/repo.GIT", "owner/.git"] {
            assert!(
                parse_known_addons(&github_entry(github)).is_err(),
                "'{github}' was accepted"
            );
        }
    }

    #[test]
    fn a_repository_part_of_only_dots_is_refused() {
        for github in ["./repo", "../repo", "owner/.", "owner/.."] {
            assert!(
                parse_known_addons(&github_entry(github)).is_err(),
                "'{github}' was accepted"
            );
        }
    }

    #[test]
    fn an_entry_needs_a_name() {
        for name in ["", "   "] {
            let text = format!(
                "[[addon]]\nname = \"{name}\"\ncurseforge_only = true\ngames = [\"forever\"]\n"
            );
            assert!(parse_known_addons(&text).is_err(), "'{name}' was accepted");
        }
    }

    #[test]
    fn two_entries_cannot_share_a_name_ignoring_case() {
        let error = error_of(
            "[[addon]]\nname = \"Leatrix Plus\"\ncurseforge_only = true\ngames = [\"forever\"]\n\n\
             [[addon]]\nname = \"LEATRIX plus\"\ncurseforge_only = true\ngames = [\"retail\"]\n",
        );
        assert!(error.contains("same name"), "{error}");
    }

    #[test]
    fn two_entries_cannot_share_a_repository_ignoring_case() {
        let error = error_of(
            "[[addon]]\nname = \"A\"\ngithub = \"Owner/Repo\"\ngithub_id = 1\ngames = [\"forever\"]\n\n\
             [[addon]]\nname = \"B\"\ngithub = \"owner/repo\"\ngithub_id = 1\ngames = [\"forever\"]\n",
        );
        assert!(error.contains("same repository"), "{error}");
    }

    #[test]
    fn two_entries_cannot_share_a_github_id() {
        let error = error_of(
            "[[addon]]\nname = \"A\"\ngithub = \"owner/old-name\"\ngithub_id = 7\ngames = [\"forever\"]\n\n\
             [[addon]]\nname = \"B\"\ngithub = \"owner/new-name\"\ngithub_id = 7\ngames = [\"forever\"]\n",
        );
        assert!(error.contains("same github_id 7"), "{error}");
    }

    #[test]
    fn unknown_keys_are_refused() {
        let in_entry =
            "[[addon]]\nname = \"A\"\ncurseforge_only = true\ngames = [\"forever\"]\nurl = \"x\"\n";
        let top_level = "extra = 1\n";
        assert!(parse_known_addons(in_entry).is_err());
        assert!(parse_known_addons(top_level).is_err());
    }

    #[test]
    fn matching_filters_by_game() {
        let list = sample();
        let names = |flavor| -> Vec<&str> {
            matching_known_addons(&list, "loot", flavor)
                .into_iter()
                .map(|addon| addon.name.as_str())
                .collect()
        };
        assert_eq!(names(GameFlavor::Forever), vec!["Forever Loot Sparkles"]);
        assert!(names(GameFlavor::Retail).is_empty());
        assert_eq!(
            matching_known_addons(&list, "leatrix", GameFlavor::Retail).len(),
            1
        );
    }

    #[test]
    fn matching_needs_every_typed_word() {
        let list = sample();
        let found = matching_known_addons(&list, "loot sparkles", GameFlavor::Forever);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Forever Loot Sparkles");
        assert!(matching_known_addons(&list, "loot bags", GameFlavor::Forever).is_empty());
    }

    #[test]
    fn matching_follows_install_search_for_prefixes_and_case() {
        let list = sample();
        let found = matching_known_addons(&list, "openm", GameFlavor::Forever);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "OpenMap");
        assert_eq!(
            matching_known_addons(&list, "OPENMAP", GameFlavor::Retail).len(),
            1
        );
        assert!(matching_known_addons(&list, "map open", GameFlavor::Retail).len() == 1);
        assert!(matching_known_addons(&list, "penmap", GameFlavor::Retail).is_empty());
    }

    #[test]
    fn an_empty_query_matches_nothing() {
        let list = sample();
        for query in ["", "   ", "\t"] {
            assert!(matching_known_addons(&list, query, GameFlavor::Forever).is_empty());
        }
    }

    #[test]
    fn a_game_word_matches_as_install_search_says() {
        let list = sample();
        for query in ["forever", "forever openmap", "retail loot"] {
            for flavor in [GameFlavor::Forever, GameFlavor::Retail] {
                let expected: Vec<&str> = list
                    .iter()
                    .filter(|addon| addon.games.contains(&flavor))
                    .filter(|addon| {
                        any_name_has_every_word(query, &GAME_WORDS, &[addon.name.as_str()])
                    })
                    .map(|addon| addon.name.as_str())
                    .collect();
                let found: Vec<&str> = matching_known_addons(&list, query, flavor)
                    .into_iter()
                    .map(|addon| addon.name.as_str())
                    .collect();
                assert_eq!(found, expected, "query '{query}'");
            }
        }
        // Only "Forever Loot Sparkles" has the word "forever" in its name.
        let found = matching_known_addons(&list, "forever", GameFlavor::Forever);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Forever Loot Sparkles");
        // "retail" is in no name, so nothing has every word.
        assert!(matching_known_addons(&list, "retail", GameFlavor::Retail).is_empty());
    }

    #[test]
    fn matching_keeps_list_order() {
        let list = list(
            "[[addon]]\nname = \"Zed Map\"\ncurseforge_only = true\ngames = [\"forever\"]\n\n\
             [[addon]]\nname = \"Alpha Map\"\ncurseforge_only = true\ngames = [\"forever\"]\n",
        );
        let names: Vec<&str> = matching_known_addons(&list, "map", GameFlavor::Forever)
            .into_iter()
            .map(|addon| addon.name.as_str())
            .collect();
        assert_eq!(names, vec!["Zed Map", "Alpha Map"]);
    }

    #[test]
    fn a_repository_is_found_ignoring_case() {
        let list = sample();
        let found = find_known_github_repo(&list, "SvenGabr", "foreverlootsparkles")
            .expect("the repository is listed");
        assert_eq!(found.name, "Forever Loot Sparkles");
        assert!(find_known_github_repo(&list, "svengabr", "other").is_none());
    }

    fn picks_sample() -> Vec<KnownAddon> {
        list(
            r#"
[[addon]]
name = "OpenMap"
github = "openmap-world/openmap"
github_id = 10
games = ["forever", "retail"]
pick = "  One seamless map.  "

[[addon]]
name = "Dungeon Journal"
wago = "dungeon-journal"
wago_id = "BKpE3yGE"
games = ["forever"]
pick = "Dungeon quests and loot."

[[addon]]
name = "Leatrix Plus"
curseforge_only = true
games = ["forever", "retail"]

[[addon]]
name = "What's Training?"
wowinterface = 25031
games = ["forever"]
pick = "Spells at your trainer."

[[addon]]
name = "ElvUI"
tukui = "elvui"
games = ["forever", "retail"]
pick = "A whole new interface."
"#,
        )
    }

    #[test]
    fn wago_wowinterface_and_tukui_entries_are_read_with_their_pick() {
        let parsed = picks_sample();
        assert_eq!(
            parsed[1].source,
            KnownSource::Wago {
                slug: "dungeon-journal".to_string(),
                id: "BKpE3yGE".to_string(),
            }
        );
        assert_eq!(parsed[1].pick.as_deref(), Some("Dungeon quests and loot."));
        assert_eq!(parsed[3].source, KnownSource::WowInterface { id: 25031 });
        assert_eq!(
            parsed[4].source,
            KnownSource::Tukui {
                slug: "elvui".to_string()
            }
        );
        // The pick line is trimmed; an entry without one is not a Pick.
        assert_eq!(parsed[0].pick.as_deref(), Some("One seamless map."));
        assert_eq!(parsed[2].pick, None);
    }

    #[test]
    fn picks_are_the_entries_with_a_pick_for_the_game_in_list_order() {
        let list = picks_sample();
        let names = |flavor| -> Vec<&str> {
            picks(&list, flavor)
                .into_iter()
                .map(|addon| addon.name.as_str())
                .collect()
        };
        assert_eq!(
            names(GameFlavor::Forever),
            vec!["OpenMap", "Dungeon Journal", "What's Training?", "ElvUI"]
        );
        assert_eq!(names(GameFlavor::Retail), vec!["OpenMap", "ElvUI"]);
        // A GitHub entry without a pick stays a known addon, not a Pick.
        assert!(picks(&sample(), GameFlavor::Forever).is_empty());
    }

    #[test]
    fn install_search_does_not_list_wago_wowinterface_or_tukui_picks_by_name() {
        let list = picks_sample();
        for query in ["dungeon journal", "training", "elvui"] {
            // The names have the words; only their kind keeps them out.
            assert!(list.iter().any(|addon| any_name_has_every_word(
                query,
                &GAME_WORDS,
                &[addon.name.as_str()]
            )));
            assert!(
                matching_known_addons(&list, query, GameFlavor::Forever).is_empty(),
                "'{query}' matched"
            );
        }
        assert_eq!(
            matching_known_addons(&list, "openmap", GameFlavor::Forever).len(),
            1
        );
    }

    #[test]
    fn a_wago_wowinterface_or_tukui_entry_needs_a_pick() {
        for source in [
            "wago = \"layerswap\"\nwago_id = \"BKpEqZGE\"",
            "wowinterface = 25031",
            "tukui = \"elvui\"",
        ] {
            let text = format!("[[addon]]\nname = \"A\"\n{source}\ngames = [\"forever\"]\n");
            let error = error_of(&text);
            assert!(error.contains("needs a pick line"), "{source}: {error}");
        }
    }

    #[test]
    fn a_curseforge_only_entry_cannot_be_a_pick() {
        let error = error_of(
            "[[addon]]\nname = \"A\"\ncurseforge_only = true\ngames = [\"forever\"]\npick = \"Good.\"\n",
        );
        assert!(error.contains("can't be a pick"), "{error}");
    }

    #[test]
    fn a_pick_must_be_one_line_and_not_empty() {
        for pick in [
            "\"\"",
            "\"   \"",
            "\"one\\ntwo\"",
            "\"one\\ttwo\"",
            "\"\\nGood.\\n\"",
            "\"\\tGood.\\t\"",
            "\"one\\u2028two\"",
            "\"one\\u2029two\"",
        ] {
            let text = format!(
                "[[addon]]\nname = \"A\"\ntukui = \"elvui\"\ngames = [\"forever\"]\npick = {pick}\n"
            );
            assert!(parse_known_addons(&text).is_err(), "{pick} was accepted");
        }
    }

    #[test]
    fn an_entry_names_only_one_source() {
        for sources in [
            "github = \"o/r\"\ngithub_id = 1\nwago = \"a\"\nwago_id = \"X1\"",
            "wago = \"a\"\nwago_id = \"X1\"\nwowinterface = 2",
            "wowinterface = 2\ntukui = \"elvui\"",
            "curseforge_only = true\ntukui = \"elvui\"",
        ] {
            let text = format!(
                "[[addon]]\nname = \"A\"\n{sources}\ngames = [\"forever\"]\npick = \"P.\"\n"
            );
            let error = error_of(&text);
            assert!(error.contains("more than one"), "{sources}: {error}");
        }
    }

    #[test]
    fn a_wago_entry_needs_a_slug_and_wago_id() {
        let entry = |source: &str| {
            format!("[[addon]]\nname = \"A\"\n{source}\ngames = [\"forever\"]\npick = \"P.\"\n")
        };
        for bad in [
            "wago = \"layerswap\"",
            "wago = \"layerswap\"\nwago_id = \"\"",
            "wago = \"layerswap\"\nwago_id = \"BK-pE\"",
            "wago = \"layerswap\"\nwago_id = \"layerswap\"",
            "wago = \"layerswap\"\nwago_id = \"LayerSwap\"",
            "wago = \"LayerSwap\"\nwago_id = \"BKpEqZGE\"",
            "wago = \"layer swap\"\nwago_id = \"BKpEqZGE\"",
            "wago = \"-layerswap\"\nwago_id = \"BKpEqZGE\"",
            "wago = \"layerswap-\"\nwago_id = \"BKpEqZGE\"",
            "wago = \"layer--swap\"\nwago_id = \"BKpEqZGE\"",
            "wago = \"addons/layerswap\"\nwago_id = \"BKpEqZGE\"",
            "wago = \"\"\nwago_id = \"BKpEqZGE\"",
            "wago_id = \"BKpEqZGE\"\ntukui = \"elvui\"",
        ] {
            assert!(
                parse_known_addons(&entry(bad)).is_err(),
                "{bad} was accepted"
            );
        }
    }

    #[test]
    fn a_wago_slug_or_id_over_200_characters_is_refused() {
        let long = "a".repeat(201);
        for source in [
            format!("wago = \"{long}\"\nwago_id = \"BKpEqZGE\""),
            format!("wago = \"layerswap\"\nwago_id = \"{long}\""),
        ] {
            let text = format!(
                "[[addon]]\nname = \"A\"\n{source}\ngames = [\"forever\"]\npick = \"P.\"\n"
            );
            assert!(parse_known_addons(&text).is_err(), "{source} was accepted");
        }
        let longest = "a".repeat(200);
        let text = format!(
            "[[addon]]\nname = \"A\"\nwago = \"{longest}\"\nwago_id = \"BKpEqZGE\"\n\
             games = [\"forever\"]\npick = \"P.\"\n"
        );
        assert!(parse_known_addons(&text).is_ok());
    }

    #[test]
    fn an_entry_cannot_list_a_game_twice() {
        let error = error_of(
            "[[addon]]\nname = \"A\"\ntukui = \"elvui\"\ngames = [\"retail\", \"forever\", \"retail\"]\n\
             pick = \"P.\"\n",
        );
        assert!(error.contains("twice"), "{error}");
    }

    #[test]
    fn a_tukui_entry_can_be_elvui_or_tukui() {
        for slug in TUKUI_SLUGS {
            let text = format!(
                "[[addon]]\nname = \"A\"\ntukui = \"{slug}\"\ngames = [\"forever\"]\npick = \"P.\"\n"
            );
            assert!(parse_known_addons(&text).is_ok(), "{slug} was refused");
        }
    }

    #[test]
    fn a_wowinterface_id_must_be_above_zero_and_a_tukui_slug_valid() {
        let entry = |source: &str| {
            format!("[[addon]]\nname = \"A\"\n{source}\ngames = [\"forever\"]\npick = \"P.\"\n")
        };
        for bad in [
            "wowinterface = 0",
            "tukui = \"\"",
            "tukui = \"ElvUI\"",
            "tukui = \"addonskins\"",
        ] {
            assert!(
                parse_known_addons(&entry(bad)).is_err(),
                "{bad} was accepted"
            );
        }
    }

    #[test]
    fn a_github_id_needs_a_github_repository() {
        let error = error_of(
            "[[addon]]\nname = \"A\"\ntukui = \"elvui\"\ngithub_id = 3\ngames = [\"forever\"]\npick = \"P.\"\n",
        );
        assert!(error.contains("github_id but no github"), "{error}");
    }

    #[test]
    fn two_entries_cannot_be_the_same_wago_wowinterface_or_tukui_addon() {
        for (first, second) in [
            (
                "wago = \"a\"\nwago_id = \"X1\"",
                "wago = \"a\"\nwago_id = \"X2\"",
            ),
            (
                "wago = \"a\"\nwago_id = \"X1\"",
                "wago = \"b\"\nwago_id = \"X1\"",
            ),
            ("wowinterface = 5", "wowinterface = 5"),
            ("tukui = \"elvui\"", "tukui = \"elvui\""),
        ] {
            let text = format!(
                "[[addon]]\nname = \"A\"\n{first}\ngames = [\"forever\"]\npick = \"P.\"\n\n\
                 [[addon]]\nname = \"B\"\n{second}\ngames = [\"retail\"]\npick = \"P.\"\n"
            );
            let error = error_of(&text);
            assert!(error.contains("same addon"), "{first} / {second}: {error}");
        }
    }

    #[test]
    fn the_embedded_file_has_the_picks_of_each_game_in_order() {
        let names = |flavor| -> Vec<&str> {
            let found = picks(known_addons(), flavor);
            assert!(
                found
                    .iter()
                    .all(|addon| addon.source != KnownSource::CurseForgeOnly)
            );
            found.into_iter().map(|addon| addon.name.as_str()).collect()
        };
        assert_eq!(
            names(GameFlavor::Forever),
            [
                "OpenMap",
                "Forever Loot Sparkles",
                "Dungeon Journal",
                "LayerSwap",
                "What's Training?",
                "EllesmereUI: Standalone AuraBuff Reminders",
                "ElvUI",
            ]
        );
        assert_eq!(
            names(GameFlavor::Retail),
            [
                "OpenMap",
                "Baganator",
                "Auctionator",
                "Premade Groups Filter",
                "HandyNotes: Midnight Treasures and Rares",
                "Clique",
                "Dialogue UI",
                "SavedInstances",
                "ElvUI",
            ]
        );
        assert_eq!(
            names(GameFlavor::ClassicEra),
            [
                "Questie",
                "LayerSwap",
                "Baganator",
                "Auctionator",
                "ThreatClassic2",
                "Nova Instance Tracker",
                "LFG Bulletin Board",
                "Clique",
                "Dialogue UI",
                "ElvUI",
            ]
        );
        assert_eq!(
            names(GameFlavor::Tbc),
            [
                "Questie",
                "LayerSwap",
                "Baganator",
                "Auctionator",
                "ThreatClassic2",
                "Nova Instance Tracker",
                "LFG Bulletin Board",
                "RatingBuster",
                "sArena Reloaded",
                "Clique",
                "Dialogue UI",
                "ElvUI",
            ]
        );
        assert_eq!(
            names(GameFlavor::Mists),
            [
                "Questie",
                "Baganator",
                "Auctionator",
                "RatingBuster",
                "sArena Reloaded",
                "HandyNotes: Mists of Pandaria Treasures and Rares",
                "Clique",
                "Dialogue UI",
                "ElvUI",
            ]
        );
        // No live game runs Wrath or Cataclysm, so nothing was checked for them.
        for flavor in [GameFlavor::Wrath, GameFlavor::Cata] {
            assert!(names(flavor).is_empty(), "{flavor:?}");
        }
    }

    #[test]
    fn questie_is_known_by_name_for_the_classic_games_only() {
        for flavor in [GameFlavor::ClassicEra, GameFlavor::Tbc, GameFlavor::Mists] {
            let found = matching_known_addons(known_addons(), "questie", flavor);
            assert_eq!(found.len(), 1, "{flavor:?}");
            assert_eq!(
                found[0].source,
                KnownSource::GitHub {
                    owner: "Questie".to_string(),
                    repo: "Questie".to_string(),
                    id: 31859273,
                }
            );
        }
        for flavor in [GameFlavor::Retail, GameFlavor::Forever] {
            assert!(matching_known_addons(known_addons(), "questie", flavor).is_empty());
        }
    }

    #[test]
    fn a_curseforge_only_entry_is_never_a_repository() {
        let list = sample();
        assert!(find_known_github_repo(&list, "Leatrix", "Leatrix Plus").is_none());
        assert!(find_known_github_repo(&list, "leatrix", "leatrix-plus").is_none());
    }
}
