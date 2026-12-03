//! Binds a profile's tracked state to the AddOns folder it was built from.
//!
//! The state database (and the backup store next to it) belongs to one profile, and a
//! profile manages one AddOns folder. Pointing it at another folder (for example
//! `--addon-dir` at the WoW Forever client while the profile tracks retail) would
//! reconcile retail's rows against Forever and drop their tracking. The bound folder is
//! stored in the database itself, so the binding travels with the state it protects.

use std::fmt;
use std::path::{Path, PathBuf};

use time::OffsetDateTime;
use time::macros::format_description;

use crate::DEFAULT_PROFILE;
use crate::error::Result;
use crate::paths::same_addons_folder;
use crate::storage::StateDatabase;
use crate::transfer::export_addons;

/// Outcome of comparing a requested AddOns folder with the profile's bound folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingCheck {
    /// The requested folder is the bound one.
    Bound,
    /// The requested folder is a different one; the caller must not touch state for it.
    Mismatch(AddonDirMismatch),
}

/// A command asked for a folder other than the one the profile's state belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddonDirMismatch {
    pub profile: String,
    pub bound: PathBuf,
    pub requested: PathBuf,
}

impl AddonDirMismatch {
    /// What is wrong: the folder the profile is bound to, the one this run targets, and that
    /// LemonUp won't act on it.
    pub fn reason(&self) -> String {
        format!(
            "profile '{}' is bound to the AddOns folder {} but this run targets {} | refusing to touch tracked addons or backups for a different folder",
            self.profile,
            self.bound.display(),
            self.requested.display(),
        )
    }

    /// What to run instead: a profile of its own for that folder, or setup again to move
    /// this profile there.
    pub fn hint(&self) -> String {
        let profile_flag = if self.profile == DEFAULT_PROFILE {
            String::new()
        } else {
            format!("--profile {} ", self.profile)
        };
        // The folder goes into the command only when every character of it is one no shell
        // reads as more than text between single quotes: ASCII letters and digits, spaces,
        // the path separators, and `. _ - ( )`. Anything else (a quote of any kind, a backtick,
        // `%`, `&`, a line break, another alphabet) is left for the reader to pass; the reason
        // has named the folder already.
        let requested = self.requested.display().to_string();
        let quotable = requested.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(
                    character,
                    ' ' | '/' | '\\' | ':' | '.' | '_' | '-' | '(' | ')'
                )
        });
        let own_profile = if quotable {
            format!(
                "`lemonup --profile {} --addon-dir '{requested}' sync`",
                suggested_profile_name(&self.requested)
            )
        } else {
            format!(
                "`lemonup --profile {} sync` with the same `--addon-dir`",
                suggested_profile_name(&self.requested)
            )
        };
        format!(
            "to manage that install, give it its own profile: {own_profile} | to move this profile to that folder on purpose, open `lemonup {profile_flag}tui`, press r in Config to rerun setup and pick it",
        )
    }
}

impl fmt::Display for AddonDirMismatch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} | {}", self.reason(), self.hint())
    }
}

impl std::error::Error for AddonDirMismatch {}

/// Profile name to suggest for another install: its client folder without underscores
/// (`_forever_` becomes `forever`).
fn suggested_profile_name(addon_dir: &Path) -> String {
    let client = addon_dir
        .parent()
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .map(|name| {
            name.to_string_lossy()
                .trim_matches('_')
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    let cleaned = client
        .chars()
        .map(|value| {
            if value.is_ascii_alphanumeric() || value == '-' || value == '_' {
                value
            } else {
                '-'
            }
        })
        .collect::<String>();
    if cleaned.is_empty() || cleaned == DEFAULT_PROFILE {
        "other".to_string()
    } else {
        cleaned
    }
}

/// Compares `requested` with the folder `database` is bound to.
///
/// A database without a binding (created before binding existed, or brand new) belongs to
/// the profile's `configured` folder, or to `requested` when the profile has none
/// configured. With `adopt` set that folder is written as the binding; read-only callers
/// pass `false` and nothing is written.
pub fn check_addon_dir_binding(
    database: &StateDatabase,
    profile: &str,
    configured: Option<&Path>,
    requested: &Path,
    adopt: bool,
) -> Result<BindingCheck> {
    let bound = match database.bound_addon_dir()? {
        Some(bound) => bound,
        None => {
            let adopted = absolute(configured.unwrap_or(requested));
            if adopt {
                database.bind_addon_dir(&adopted)?;
            }
            adopted
        }
    };

    if same_addons_folder(&bound, requested) {
        keep_last_known_game(database, requested, adopt)?;
        Ok(BindingCheck::Bound)
    } else {
        Ok(BindingCheck::Mismatch(AddonDirMismatch {
            profile: profile.to_string(),
            bound,
            requested: requested.to_path_buf(),
        }))
    }
}

/// Keeps track of the game a Classic folder runs across the times its install can't say.
///
/// When the install reports the game, the addon list notes it (with `adopt`; read-only
/// callers write nothing). When it doesn't (its files are missing or unreadable, or give a
/// version LemonUp has no rules for), the game noted before stands in for the rest of this
/// run, unless the run already knows the folder's game. So a folder the install says
/// nothing about counts as the game its addons were installed for, not as the folder's
/// usual game.
fn keep_last_known_game(database: &StateDatabase, addon_dir: &Path, adopt: bool) -> Result<()> {
    match crate::client::game_the_install_reports(addon_dir) {
        Some(game) => {
            if adopt && database.last_known_game()? != Some(game) {
                database.set_last_known_game(game)?;
            }
            crate::client::remember_last_known_game(addon_dir, game);
        }
        None => {
            if let Some(game) = database.last_known_game()? {
                crate::client::assume_last_known_game(addon_dir, game);
            }
        }
    }
    Ok(())
}

/// Notes the game the install reports for `addon_dir`, the folder `database` is bound to,
/// for a caller that binds nothing but does save what it finds for that game (a check).
/// Nothing is noted for any other folder: the note is about the bound one.
pub fn note_game_in_use(database: &StateDatabase, addon_dir: &Path) -> Result<()> {
    if database
        .bound_addon_dir()?
        .is_some_and(|bound| same_addons_folder(&bound, addon_dir))
    {
        keep_last_known_game(database, addon_dir, true)?;
    }
    Ok(())
}

/// Result of a deliberate rebind to a new AddOns folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebindOutcome {
    /// The folder the profile was bound to before, when it was a different one.
    pub previous: Option<PathBuf>,
    /// Export of the tracked addons as they were before the rebind, written when the
    /// folder changed and something was tracked. `lemonup import-addons <file>` reads it.
    pub snapshot: Option<PathBuf>,
}

/// Binds the profile to `addon_dir` on purpose (onboarding / Location Finder).
///
/// Tracked rows are kept: moving an install keeps every addon's tracking, and the next
/// scan of the new folder drops only the rows whose folders are not there. Because that
/// drop is easy to miss, the old rows are first exported to `snapshot_dir`.
pub fn rebind_addon_dir(
    database: &StateDatabase,
    addon_dir: &Path,
    snapshot_dir: &Path,
    now: OffsetDateTime,
) -> Result<RebindOutcome> {
    let new_dir = absolute(addon_dir);
    let previous = database
        .bound_addon_dir()?
        .filter(|bound| !same_addons_folder(bound, &new_dir));

    let mut snapshot = None;
    if previous.is_some() {
        let addons = database.list_addons()?;
        if !addons.is_empty() {
            let stamp = now
                .format(format_description!(
                    "[year][month][day]T[hour][minute][second]Z"
                ))
                .unwrap_or_else(|_| now.unix_timestamp().to_string());
            let path = snapshot_dir.join(format!("tracked-before-rebind-{stamp}.json"));
            export_addons(&addons, &path)?;
            snapshot = Some(path);
        }
    }

    // The game noted for the old folder names that folder, so it says nothing about this
    // one, and counts again if the move is undone.
    database.bind_addon_dir(&new_dir)?;
    Ok(RebindOutcome { previous, snapshot })
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use tempfile::tempdir;
    use time::OffsetDateTime;

    use super::{BindingCheck, check_addon_dir_binding, rebind_addon_dir};
    use crate::domain::{AddonRecord, GameFlavor, SourceKind};
    use crate::storage::StateDatabase;
    use crate::transfer::parse_import_file;

    fn addons_dir(root: &Path, client: &str) -> PathBuf {
        let dir = root.join(client).join("Interface").join("AddOns");
        fs::create_dir_all(&dir).expect("create addons dir");
        dir
    }

    fn tracked(folder: &str) -> AddonRecord {
        let mut addon = AddonRecord::new(folder, folder, SourceKind::GitHub);
        addon.source_url = Some("https://github.com/example/addon".to_string());
        addon.git_commit = Some("abc123".to_string());
        addon
    }

    #[test]
    fn legacy_database_adopts_the_configured_folder() {
        let temp = tempdir().expect("tempdir");
        let retail = addons_dir(temp.path(), "_retail_");
        let forever = addons_dir(temp.path(), "_forever_");
        let database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open");
        assert_eq!(database.bound_addon_dir().expect("read"), None);

        let check = check_addon_dir_binding(&database, "default", Some(&retail), &forever, true)
            .expect("check");
        let BindingCheck::Mismatch(mismatch) = check else {
            panic!("forever must not match a retail-configured profile");
        };
        assert_eq!(mismatch.bound, retail);
        assert!(mismatch.to_string().contains("--profile forever"));
        assert_eq!(
            database.bound_addon_dir().expect("read"),
            Some(retail.clone())
        );

        assert_eq!(
            check_addon_dir_binding(&database, "default", Some(&retail), &retail, true)
                .expect("check"),
            BindingCheck::Bound
        );
    }

    /// The install's `.build.info` with `_anniversary_` on `version`.
    fn write_anniversary_version(install: &Path, version: &str) {
        fs::write(
            install.join(".build.info"),
            format!(
                "Branch!STRING:0|Active!DEC:1|Version!STRING:0|Product!STRING:0\nus|1|{version}|wow_anniversary\n"
            ),
        )
        .expect("build info");
    }

    #[test]
    fn a_bound_folder_counts_as_the_game_it_last_ran_when_the_install_cant_say() {
        let temp = tempdir().expect("tempdir");
        let anniversary = addons_dir(temp.path(), "_anniversary_");
        let database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open");
        let check = |adopt| {
            check_addon_dir_binding(&database, "anniversary", None, &anniversary, adopt)
                .expect("check")
        };

        // The folder moved on to Wrath. A read-only run notes nothing.
        write_anniversary_version(temp.path(), "3.4.5.65000");
        database.bind_addon_dir(&anniversary).expect("bind");
        assert_eq!(check(false), BindingCheck::Bound);
        assert_eq!(database.last_known_game().expect("read"), None);
        assert_eq!(check(true), BindingCheck::Bound);
        assert_eq!(
            database.last_known_game().expect("read"),
            Some(GameFlavor::Wrath)
        );

        // The install stops saying while LemonUp runs: the folder is still Wrath.
        fs::remove_file(temp.path().join(".build.info")).expect("remove");
        assert_eq!(GameFlavor::for_addons_dir(&anniversary), GameFlavor::Wrath);
        // And on the next run, where only the addon list knows.
        assert_eq!(check(false), BindingCheck::Bound);
        assert_eq!(GameFlavor::for_addons_dir(&anniversary), GameFlavor::Wrath);
        // Nothing the install didn't say is written.
        assert_eq!(
            database.last_known_game().expect("read"),
            Some(GameFlavor::Wrath)
        );

        // A version without rules: still Wrath, and the note is kept.
        write_anniversary_version(temp.path(), "6.0.1.80000");
        assert_eq!(check(true), BindingCheck::Bound);
        assert_eq!(GameFlavor::for_addons_dir(&anniversary), GameFlavor::Wrath);
        assert_eq!(GameFlavor::detect_from_path(&anniversary), None);
        assert_eq!(
            database.last_known_game().expect("read"),
            Some(GameFlavor::Wrath)
        );

        // Moving the profile to another folder: the old folder's game is not this one's.
        let classic = addons_dir(temp.path(), "_classic_");
        rebind_addon_dir(&database, &classic, temp.path(), OffsetDateTime::UNIX_EPOCH)
            .expect("rebind");
        assert_eq!(database.last_known_game().expect("read"), None);

        // A move that is undone (Setup couldn't save) has the old folder's game again.
        database.bind_addon_dir(&anniversary).expect("put back");
        assert_eq!(
            database.last_known_game().expect("read"),
            Some(GameFlavor::Wrath)
        );
    }

    /// A check binds nothing, but what it saves is for the game the install reports.
    #[test]
    fn a_check_notes_the_game_the_install_reports() {
        let temp = tempdir().expect("tempdir");
        let anniversary = addons_dir(temp.path(), "_anniversary_");
        let database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open");
        database.bind_addon_dir(&anniversary).expect("bind");
        write_anniversary_version(temp.path(), "3.4.5.65000");

        super::note_game_in_use(&database, &anniversary).expect("note");
        assert_eq!(
            database.last_known_game().expect("read"),
            Some(GameFlavor::Wrath)
        );
    }

    /// Only the bound folder's game is noted: another folder's install says nothing about
    /// the folder this list belongs to.
    #[test]
    fn the_game_of_another_folder_is_never_noted() {
        let temp = tempdir().expect("tempdir");
        let anniversary = addons_dir(temp.path(), "_anniversary_");
        let classic = addons_dir(temp.path(), "_classic_");
        let database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open");
        database.bind_addon_dir(&classic).expect("bind");
        database
            .set_last_known_game(GameFlavor::Mists)
            .expect("an earlier run");
        write_anniversary_version(temp.path(), "3.4.5.65000");

        super::note_game_in_use(&database, &anniversary).expect("note");
        assert_eq!(
            database.last_known_game().expect("read"),
            Some(GameFlavor::Mists)
        );
    }

    /// The first run on a folder ties the list to it and notes the game its install reports.
    #[test]
    fn tying_a_list_to_a_folder_notes_the_game_the_install_reports() {
        let temp = tempdir().expect("tempdir");
        let anniversary = addons_dir(temp.path(), "_anniversary_");
        let database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open");
        write_anniversary_version(temp.path(), "3.4.5.65000");

        assert_eq!(
            check_addon_dir_binding(&database, "anniversary", None, &anniversary, true)
                .expect("check"),
            BindingCheck::Bound
        );
        assert_eq!(
            database.bound_addon_dir().expect("bound"),
            Some(anniversary.clone())
        );
        assert_eq!(
            database.last_known_game().expect("read"),
            Some(GameFlavor::Wrath)
        );
    }

    /// The game changed while this run was open, and the install then stops saying: the
    /// older note in the addon list doesn't bring the old game back.
    #[test]
    fn an_older_note_never_replaces_the_game_this_run_read_from_the_install() {
        let temp = tempdir().expect("tempdir");
        let anniversary = addons_dir(temp.path(), "_anniversary_");
        let database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open");
        database.bind_addon_dir(&anniversary).expect("bind");
        database
            .set_last_known_game(GameFlavor::Tbc)
            .expect("an earlier run");
        write_anniversary_version(temp.path(), "3.4.5.65000");
        assert_eq!(GameFlavor::for_addons_dir(&anniversary), GameFlavor::Wrath);

        fs::remove_file(temp.path().join(".build.info")).expect("remove");
        assert_eq!(
            check_addon_dir_binding(&database, "anniversary", None, &anniversary, false)
                .expect("check"),
            BindingCheck::Bound
        );
        assert_eq!(GameFlavor::for_addons_dir(&anniversary), GameFlavor::Wrath);
    }

    #[test]
    fn the_next_run_reads_the_game_from_the_addon_list() {
        let temp = tempdir().expect("tempdir");
        let anniversary = addons_dir(temp.path(), "_anniversary_");
        let database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open");
        database.bind_addon_dir(&anniversary).expect("bind");
        // An earlier run noted Wrath. This run has seen nothing of the folder yet, and the
        // install says nothing.
        database
            .set_last_known_game(GameFlavor::Wrath)
            .expect("note");
        assert_eq!(GameFlavor::for_addons_dir(&anniversary), GameFlavor::Tbc);

        assert_eq!(
            check_addon_dir_binding(&database, "anniversary", None, &anniversary, false)
                .expect("check"),
            BindingCheck::Bound
        );
        assert_eq!(GameFlavor::for_addons_dir(&anniversary), GameFlavor::Wrath);
    }

    #[test]
    fn binding_the_same_folder_again_keeps_the_game_it_last_ran() {
        let temp = tempdir().expect("tempdir");
        let anniversary = addons_dir(temp.path(), "_anniversary_");
        let database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open");
        database.bind_addon_dir(&anniversary).expect("bind");
        database
            .set_last_known_game(GameFlavor::Wrath)
            .expect("note");

        rebind_addon_dir(
            &database,
            &anniversary,
            temp.path(),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("rebind");
        assert_eq!(
            database.last_known_game().expect("read"),
            Some(GameFlavor::Wrath)
        );
    }

    #[test]
    fn a_mismatch_says_what_is_wrong_and_what_to_run_as_two_parts_of_one_line() {
        let mismatch = super::AddonDirMismatch {
            profile: "forever".to_string(),
            bound: PathBuf::from("/games/wow/_forever_/Interface/AddOns"),
            requested: PathBuf::from("/games/wow/_retail_/Interface/AddOns"),
        };
        assert_eq!(
            mismatch.reason(),
            "profile 'forever' is bound to the AddOns folder /games/wow/_forever_/Interface/AddOns but this run targets /games/wow/_retail_/Interface/AddOns | refusing to touch tracked addons or backups for a different folder"
        );
        assert_eq!(
            mismatch.hint(),
            "to manage that install, give it its own profile: `lemonup --profile retail --addon-dir '/games/wow/_retail_/Interface/AddOns' sync` | to move this profile to that folder on purpose, open `lemonup --profile forever tui`, press r in Config to rerun setup and pick it"
        );
        assert_eq!(
            mismatch.to_string(),
            format!("{} | {}", mismatch.reason(), mismatch.hint())
        );
        // The same line when it is carried as a usage error with its advice apart.
        let usage = crate::LemonupError::Usage {
            reason: mismatch.reason(),
            hint: mismatch.hint(),
        };
        assert_eq!(usage.to_string(), format!("invalid argument: {mismatch}"));
    }

    #[test]
    fn a_folder_that_cannot_sit_in_quotes_is_left_out_of_the_command() {
        for folder in [
            "/games/O'Brien/_retail_/Interface/AddOns",
            "/games/O\u{2019}Brien;calc/_retail_/Interface/AddOns",
            "/games/x` and `lemonup update-all --force`/_retail_/Interface/AddOns",
            "/games/two\nlines/_retail_/Interface/AddOns",
            r"C:\WoW\A&calc\_retail_\Interface\AddOns",
            r"C:\WoW\%TEMP%\_retail_\Interface\AddOns",
            "/games/say \"hi\"/_retail_/Interface/AddOns",
            "/games/$HOME/_retail_/Interface/AddOns",
            "/games/j\u{fc}rgen/_retail_/Interface/AddOns",
        ] {
            let mismatch = super::AddonDirMismatch {
                profile: crate::DEFAULT_PROFILE.to_string(),
                bound: PathBuf::from("/games/wow/_forever_/Interface/AddOns"),
                requested: PathBuf::from(folder),
            };
            let hint = mismatch.hint();
            // The profile it suggests is named after the game the folder belongs to, which a
            // Windows path doesn't say on another system.
            assert!(
                hint.starts_with(
                    "to manage that install, give it its own profile: `lemonup --profile "
                ) && hint.contains(" sync` with the same `--addon-dir` | to move this profile"),
                "{hint}"
            );
            assert!(!hint.contains(folder), "{hint}");
            // What is wrong still names the folder.
            assert!(mismatch.reason().contains(folder));
        }
        // An ordinary folder, also one of Windows, goes into the command.
        for folder in [
            "/home/me/Games/World of Warcraft/_retail_/Interface/AddOns",
            r"C:\Program Files (x86)\World of Warcraft\_retail_\Interface\AddOns",
        ] {
            let mismatch = super::AddonDirMismatch {
                profile: crate::DEFAULT_PROFILE.to_string(),
                bound: PathBuf::from("/games/wow/_forever_/Interface/AddOns"),
                requested: PathBuf::from(folder),
            };
            assert!(
                mismatch
                    .hint()
                    .contains(&format!("--addon-dir '{folder}' sync`")),
                "{folder}"
            );
        }
    }

    #[test]
    fn unconfigured_profile_binds_to_the_first_requested_folder() {
        let temp = tempdir().expect("tempdir");
        let retail = addons_dir(temp.path(), "_retail_");
        let forever = addons_dir(temp.path(), "_forever_");
        let database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open");

        assert_eq!(
            check_addon_dir_binding(&database, "default", None, &retail, true).expect("check"),
            BindingCheck::Bound
        );
        assert!(matches!(
            check_addon_dir_binding(&database, "default", None, &forever, true).expect("check"),
            BindingCheck::Mismatch(_)
        ));
    }

    #[test]
    fn read_only_check_does_not_write_a_binding() {
        let temp = tempdir().expect("tempdir");
        let retail = addons_dir(temp.path(), "_retail_");
        let forever = addons_dir(temp.path(), "_forever_");
        let database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open");

        assert!(matches!(
            check_addon_dir_binding(&database, "default", Some(&retail), &forever, false)
                .expect("check"),
            BindingCheck::Mismatch(_)
        ));
        assert_eq!(database.bound_addon_dir().expect("read"), None);
    }

    #[test]
    fn binding_survives_reopen() {
        let temp = tempdir().expect("tempdir");
        let retail = addons_dir(temp.path(), "_retail_");
        let db_path = temp.path().join("state.sqlite");
        StateDatabase::open(&db_path)
            .expect("open")
            .bind_addon_dir(&retail)
            .expect("bind");
        let reopened = StateDatabase::open(&db_path).expect("reopen");
        assert_eq!(reopened.bound_addon_dir().expect("read"), Some(retail));
    }

    #[test]
    fn rebind_keeps_rows_and_snapshots_the_old_folder() {
        let temp = tempdir().expect("tempdir");
        let retail = addons_dir(temp.path(), "_retail_");
        let forever = addons_dir(temp.path(), "_forever_");
        let snapshots = temp.path().join("rebind");
        let database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open");
        database.bind_addon_dir(&retail).expect("bind");
        database.upsert_addon(&tracked("GitAddon")).expect("upsert");

        let outcome = rebind_addon_dir(&database, &forever, &snapshots, OffsetDateTime::UNIX_EPOCH)
            .expect("rebind");
        assert_eq!(outcome.previous, Some(retail));
        let snapshot = outcome.snapshot.expect("snapshot written");
        let exported = parse_import_file(&snapshot).expect("parse snapshot");
        assert_eq!(exported.addons.len(), 1);
        assert_eq!(database.list_addons().expect("list").len(), 1);
        assert_eq!(
            database.bound_addon_dir().expect("read"),
            Some(forever.clone())
        );

        let same = rebind_addon_dir(&database, &forever, &snapshots, OffsetDateTime::UNIX_EPOCH)
            .expect("rebind same");
        assert_eq!(same.previous, None);
        assert_eq!(same.snapshot, None);
    }
}
