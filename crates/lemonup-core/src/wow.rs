use std::collections::{HashSet, VecDeque};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;

use crate::client::{
    GameDetection, client_dirs_in, client_folder_name, detect_game, game_files_in,
    is_client_folder_name, setup_group,
};
use crate::domain::GameFlavor;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanProgressUpdate {
    pub dirs_scanned: usize,
    pub current_path: PathBuf,
}

pub fn suggested_scan_roots() -> Vec<PathBuf> {
    let mut suggestions = Vec::new();

    if let Some(home) = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        suggestions.push(home);
    }

    if cfg!(windows) {
        let mut found_drive = false;
        for drive in b'C'..=b'Z' {
            let root = PathBuf::from(format!("{}:\\", drive as char));
            if root.exists() {
                found_drive = true;
                suggestions.push(root);
            }
        }

        if !found_drive {
            suggestions.extend(
                ["C:\\", "D:\\", "E:\\", "F:\\"]
                    .into_iter()
                    .map(PathBuf::from),
            );
        }
    } else if cfg!(target_os = "macos") {
        suggestions.extend(["/Applications", "/"].into_iter().map(PathBuf::from));
    } else {
        suggestions.extend(["/home", "/mnt", "/"].into_iter().map(PathBuf::from));
    }

    dedupe_paths(suggestions)
}

/// Why a path that isn't in a client folder is refused.
pub(crate) const NOT_A_GAME_FOLDER: &str =
    "path must point to the AddOns folder of a WoW game, such as _retail_/Interface/AddOns";

/// Whether `folder` is named as client folders are.
fn named_as_a_client(folder: &Path) -> bool {
    folder
        .file_name()
        .is_some_and(|name| is_client_folder_name(&name.to_string_lossy()))
}

/// The AddOns folders of the games right inside the install folder `install` that LemonUp
/// can set up, in Setup's order. One that was never started doesn't exist yet.
fn addons_dirs_in(install: &Path) -> Vec<PathBuf> {
    client_dirs_in(install)
        .iter()
        .map(|client_dir| client_addons_dir(client_dir))
        .filter(|addons| validate_addons_location(addons).is_ok())
        .collect()
}

pub fn detect_known_addons_path() -> Option<PathBuf> {
    detect_known_addons_paths().into_iter().next()
}

/// Every valid AddOns folder found at the well-known install locations, in Setup's order
/// (Retail first) for each install, test clients last.
pub fn detect_known_addons_paths() -> Vec<PathBuf> {
    let installs = if cfg!(windows) {
        suggested_scan_roots()
            .into_iter()
            .filter(|root| {
                let root = root.display().to_string();
                root.len() == 3 && root.ends_with(":\\")
            })
            .flat_map(|drive| known_installs_below(&drive))
            .collect()
    } else if cfg!(target_os = "macos") {
        known_installs_below(Path::new("/"))
    } else {
        let Some(home) = env::var_os("HOME").map(PathBuf::from) else {
            return Vec::new();
        };
        [
            "Games/world-of-warcraft/drive_c/Program Files (x86)/World of Warcraft",
            ".wine/drive_c/Program Files (x86)/World of Warcraft",
            ".var/app/com.usebottles.bottles/data/bottles/bottles/World-of-Warcraft/drive_c/Program Files (x86)/World of Warcraft",
            ".local/share/Steam/steamapps/common/World of Warcraft",
            ".var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/common/World of Warcraft",
        ]
        .map(|install| home.join(install))
        .to_vec()
    };

    addons_dirs_of(&installs)
}

/// The AddOns folders of `installs`, each install's in Setup's order: the games of every
/// install, then the folders LemonUp doesn't know by name, then the test clients. Setup's
/// first pick is the first one listed, so it is a game LemonUp knows while one was found,
/// and never a test client while anything else was.
fn addons_dirs_of(installs: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = dedupe_paths(
        installs
            .iter()
            .flat_map(|install| addons_dirs_in(install))
            .collect(),
    );
    found.sort_by_key(|addons| setup_group(addons));
    found
}

pub fn quick_check_common_paths(root: &Path) -> Option<PathBuf> {
    let mut found = known_installs_below(root)
        .iter()
        .flat_map(|install| client_dirs_in(install))
        .map(|client_dir| client_addons_dir(&client_dir))
        .collect::<Vec<_>>();
    found.sort_by_key(|addons| setup_group(addons));
    found
        .into_iter()
        .find(|addons| validate_addons_path(addons).is_ok())
}

pub fn validate_addons_path(path: &Path) -> std::result::Result<(), String> {
    if !path.exists() {
        return Err(format!("path does not exist: {}", path.display()));
    }
    if !path.is_dir() {
        return Err(format!("path is not a directory: {}", path.display()));
    }
    validate_install_layout(path)
}

/// What LemonUp says about a game version it has no rules for.
fn unknown_game_version_message(version: &str) -> String {
    format!("LemonUp doesn't support game version {version} yet. Update LemonUp, then try again.")
}

/// Refuses the AddOns folder of a client on a game version LemonUp has no rules for. Nothing
/// is checked, installed or updated for such a folder: LemonUp can't tell which files are
/// the right ones.
pub fn refuse_unknown_game_version(addons_dir: &Path) -> std::result::Result<(), String> {
    match unknown_game_version(addons_dir) {
        Some(version) => Err(unknown_game_version_message(&version)),
        None => Ok(()),
    }
}

/// The game version the install reports for the AddOns folder at `addons_dir`, when LemonUp
/// has no rules for it.
pub fn unknown_game_version(addons_dir: &Path) -> Option<String> {
    match detect_game(addons_dir) {
        GameDetection::Unsupported { version, .. } => Some(version),
        GameDetection::Supported(_) | GameDetection::NotAClient => None,
    }
}

/// The game version of the AddOns folder at `path` when that version is the only thing
/// [`validate_addons_path`] refuses about it: a client LemonUp manages, moved on to a version
/// it has no rules for yet. An addon list already set up for such a folder still opens; it
/// is only held (nothing is checked, installed or updated) until LemonUp knows the version.
pub fn held_game_version(path: &Path) -> Option<String> {
    if !path.is_dir() {
        return None;
    }
    let version = unknown_game_version(path)?;
    install_layout_checks(path, false)
        .is_ok()
        .then_some(version)
}

/// The game version of the client folder that `path` is or is inside, when LemonUp has no
/// rules for it. Setup says so for a folder typed there, instead of quietly offering the
/// install's other games.
pub fn unknown_game_version_at(path: &Path) -> Option<String> {
    // A folder with a client's name that doesn't hold the game is not one: a version folder
    // an uninstall left behind, or a folder of that name inside a real client.
    let client_dir = path
        .ancestors()
        .find(|folder| named_as_a_client(folder) && holds_the_game(folder))?;
    unknown_game_version(&client_addons_dir(client_dir))
}

/// The game version of a game right inside the install folder `install`, when LemonUp has
/// no rules for it. Setup says so for a typed install folder with no game it can set up,
/// instead of searching it and finding nothing.
pub fn unknown_game_version_below(install: &Path) -> Option<String> {
    client_dirs_in(install)
        .iter()
        .filter(|client_dir| holds_the_game(client_dir))
        .find_map(|client_dir| unknown_game_version(&client_addons_dir(client_dir)))
}

/// Like [`validate_addons_path`], but the AddOns folder may not exist yet: a game
/// version that was never started has no `Interface/AddOns`. Its own folder
/// (`_retail_`, `_classic_era_`, ...) must exist and hold the game itself. Setup creates
/// the AddOns folder with [`create_missing_addons_dir`] when the user picks it.
pub fn validate_addons_location(path: &Path) -> std::result::Result<(), String> {
    // Something there that isn't a folder (a file, a broken link) is not missing.
    if path.exists() || fs::symlink_metadata(path).is_ok() {
        return validate_addons_path(path);
    }
    let (Some(interface), Some(client_dir)) = (path.parent(), path.parent().and_then(Path::parent))
    else {
        return Err(format!("path does not exist: {}", path.display()));
    };
    if !client_dir.is_dir() {
        return Err(format!("path does not exist: {}", path.display()));
    }
    if fs::symlink_metadata(interface).is_ok() && !interface.is_dir() {
        return Err(format!("path is not a directory: {}", interface.display()));
    }
    // A version folder left behind by an uninstall (only Logs or Cache) is not a game.
    if !holds_the_game(client_dir) {
        return Err("path is missing expected WoW install artifacts".to_string());
    }
    // Never a second `Interface` or `AddOns` beside one spelled differently.
    for folder in [interface, path] {
        if let Some(other) = spelled_differently(folder) {
            return Err(format!(
                "path is spelled differently on disk: {}",
                other.display()
            ));
        }
    }
    validate_install_layout(path)
}

/// Whether a client folder holds the game itself, in any case: `Wow.exe`,
/// `WowClassic.exe` or one of their other builds (Windows and Wine), or a
/// `World of Warcraft` app (macOS). Launchers and other tools don't count.
fn holds_the_game(client_dir: &Path) -> bool {
    game_files_in(client_dir) > 0
}

/// Another entry (folder, file or link) beside `path` with the same name in
/// another case, when nothing is at `path` itself. Only a case-sensitive
/// file system can hold one. A folder that can't be read counts as holding one.
fn spelled_differently(path: &Path) -> Option<PathBuf> {
    if fs::symlink_metadata(path).is_ok() {
        return None;
    }
    let (Some(name), Some(parent)) = (path.file_name(), path.parent()) else {
        return None;
    };
    let name = name.to_string_lossy().to_string();
    match fs::read_dir(parent) {
        Ok(entries) => entries
            .flatten()
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&name)
            })
            .map(|entry| entry.path()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some(parent.to_path_buf()),
    }
}

/// Creates the AddOns folder of a game version that was never started, when
/// `path` is missing and [`validate_addons_location`] accepts it. Returns
/// whether it created the folder; any other path is left alone.
pub fn create_missing_addons_dir(path: &Path) -> std::result::Result<bool, String> {
    if path.exists() || validate_addons_location(path).is_err() {
        return Ok(false);
    }
    // One level at a time, so a game folder that went away meanwhile is never made.
    let interface = path.parent().unwrap_or(path);
    let mut made_interface = false;
    for folder in [interface, path] {
        if folder.is_dir() {
            continue;
        }
        match fs::create_dir(folder) {
            Ok(()) => made_interface |= folder == interface,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && folder.is_dir() => {}
            Err(error) => {
                if made_interface && folder == path {
                    let _ = fs::remove_dir(interface);
                }
                return Err(error.to_string());
            }
        }
    }
    Ok(true)
}

/// The checks on where an AddOns folder sits in a WoW install, without the
/// folder itself having to exist.
fn validate_install_layout(path: &Path) -> std::result::Result<(), String> {
    install_layout_checks(path, true)
}

/// [`validate_install_layout`], with or without the refusal of a game version LemonUp has
/// no rules for.
fn install_layout_checks(
    path: &Path,
    refuse_unknown_version: bool,
) -> std::result::Result<(), String> {
    let parts = path
        .components()
        .map(|component| component.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>();

    // Same rule as flavor detection: the client folder is the AddOns dir's grandparent.
    if client_folder_name(path).is_none() {
        return Err(NOT_A_GAME_FOLDER.to_string());
    }
    // Below the client folder come `Interface` and `AddOns`, in that order and nothing else.
    // Those names anywhere else in the path don't count.
    if !matches!(
        parts.as_slice(),
        [.., interface, addons]
            if interface.eq_ignore_ascii_case("Interface") && addons.eq_ignore_ascii_case("AddOns")
    ) {
        return Err("path must end in Interface/AddOns".to_string());
    }

    // The install is asked for its version only once the path has an AddOns folder's shape.
    match detect_game(path) {
        GameDetection::Supported(_) => {}
        GameDetection::Unsupported { version, .. } => {
            if refuse_unknown_version {
                return Err(unknown_game_version_message(&version));
            }
        }
        GameDetection::NotAClient => return Err(NOT_A_GAME_FOLDER.to_string()),
    }

    let wow_root =
        parts
            .iter()
            .take(parts.len().saturating_sub(3))
            .fold(PathBuf::new(), |mut acc, part| {
                acc.push(part);
                acc
            });
    let flavor_dir =
        parts
            .iter()
            .take(parts.len().saturating_sub(2))
            .fold(PathBuf::new(), |mut acc, part| {
                acc.push(part);
                acc
            });

    let root_artifacts = ["Data", ".build.info"];
    let found_root = root_artifacts
        .iter()
        .filter(|artifact| wow_root.join(artifact).exists())
        .count();
    let found_flavor = game_files_in(&flavor_dir);

    if found_root + found_flavor < 2 {
        return Err("path is missing expected WoW install artifacts".to_string());
    }

    Ok(())
}

pub fn search_for_wow<F, C>(
    root: &Path,
    should_cancel: C,
    on_progress: F,
) -> std::result::Result<Option<PathBuf>, String>
where
    F: FnMut(ScanProgressUpdate),
    C: FnMut() -> bool,
{
    search_for_wow_installs(root, should_cancel, on_progress).map(|found| found.into_iter().next())
}

/// Deep scan that returns every AddOns folder of the first WoW install it reaches, one for
/// each game version it has, in Setup's order. Empty when nothing was found
/// or the scan was cancelled.
pub fn search_for_wow_installs<F, C>(
    root: &Path,
    mut should_cancel: C,
    mut on_progress: F,
) -> std::result::Result<Vec<PathBuf>, String>
where
    F: FnMut(ScanProgressUpdate),
    C: FnMut() -> bool,
{
    if validate_addons_path(root).is_ok() {
        return Ok(vec![root.to_path_buf()]);
    }

    if !root.exists() {
        return Err(format!("cannot read directory: {}", root.display()));
    }
    if !root.is_dir() {
        return Err(format!("scan root is not a directory: {}", root.display()));
    }

    let ignored_dirs = ignored_dirs();
    let mut queue = VecDeque::from([root.to_path_buf()]);
    let max_depth = 10usize;
    let root_depth = root.components().count();
    let mut dirs_scanned = 0usize;

    while let Some(current_dir) = queue.pop_front() {
        if should_cancel() {
            return Ok(Vec::new());
        }

        dirs_scanned += 1;
        on_progress(ScanProgressUpdate {
            dirs_scanned,
            current_path: current_dir.clone(),
        });

        if dirs_scanned.is_multiple_of(50) {
            thread::yield_now();
            if should_cancel() {
                return Ok(Vec::new());
            }
        }

        let current_depth = current_dir.components().count().saturating_sub(root_depth);
        if current_depth > max_depth {
            continue;
        }

        let entries = match fs::read_dir(&current_dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };

        let mut child_dirs = Vec::new();
        for entry in entries.flatten() {
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => continue,
            };

            if !file_type.is_dir() {
                continue;
            }

            let file_name = entry.file_name().to_string_lossy().to_string();
            if ignored_dirs.contains(file_name.as_str()) {
                continue;
            }

            let full_path = entry.path();
            if let Ok(metadata) = fs::symlink_metadata(&full_path)
                && metadata.file_type().is_symlink()
            {
                continue;
            }

            child_dirs.push((file_name, full_path));
        }

        let found = if child_dirs
            .iter()
            .any(|(name, _)| is_client_folder_name(name))
        {
            addons_dirs_in(&current_dir)
        } else {
            Vec::new()
        };
        if !found.is_empty() {
            return Ok(found);
        }

        for (_, child_dir) in child_dirs {
            queue.push_back(child_dir);
        }
    }

    Ok(Vec::new())
}

/// How many addons an AddOns folder holds, counted the way the addon list
/// counts them (folders that belong together count once). Zero when the
/// folder cannot be read.
pub fn addon_count(addons_dir: &Path) -> usize {
    crate::scan::scan_addons_dir(addons_dir, GameFlavor::for_addons_dir(addons_dir))
        .map_or(0, |addons| addons.len())
}

/// The AddOns folders of the WoW install that `path` is part of. Any folder
/// of the install works: the game folder, a client folder such as `_retail_`,
/// `Interface`, `AddOns`, or a folder inside one of them. A folder inside one
/// game version gives that version's AddOns folder; the game folder (or a
/// folder beside the versions, such as `Data`) gives every version it has,
/// retail first. Each folder returned passes [`validate_addons_location`], so
/// the flavor is detected from it as usual; it doesn't exist yet when that game
/// version was never started. Empty when `path` is in no install.
pub fn resolve_install_addons_paths(path: &Path) -> Vec<PathBuf> {
    for folder in path.ancestors() {
        if named_as_a_client(folder) {
            let addons = client_addons_dir(folder);
            if validate_addons_location(&addons).is_ok() {
                return vec![addons];
            }
            // Not a client after all: the install's own folder may be named this way
            // (`D:\_wow_`), so it is looked into like any other.
        }
        let found = addons_dirs_in(folder);
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

/// `<client>/Interface/AddOns`, using the folders' own spelling on disk.
fn client_addons_dir(client_dir: &Path) -> PathBuf {
    let interface = child_dir_ignore_case(client_dir, "Interface")
        .unwrap_or_else(|| client_dir.join("Interface"));
    child_dir_ignore_case(&interface, "AddOns").unwrap_or_else(|| interface.join("AddOns"))
}

/// The folder in `parent` named `name`, ignoring case. Links are not followed.
fn child_dir_ignore_case(parent: &Path, name: &str) -> Option<PathBuf> {
    let exact = parent.join(name);
    if fs::symlink_metadata(&exact).is_ok_and(|metadata| metadata.is_dir()) {
        return Some(exact);
    }
    fs::read_dir(parent)
        .ok()?
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(name)
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
        })
        .map(|entry| entry.path())
}

/// The install folders at the usual places below `root` (a drive, the home folder or `/`).
fn known_installs_below(root: &Path) -> Vec<PathBuf> {
    let installs: &[&str] = if cfg!(windows) {
        &[
            r"Program Files (x86)\World of Warcraft",
            r"Program Files\World of Warcraft",
            r"Games\World of Warcraft",
            r"World of Warcraft",
        ]
    } else if cfg!(target_os = "macos") {
        &["Applications/World of Warcraft"]
    } else {
        &[
            "Games/world-of-warcraft/drive_c/Program Files (x86)/World of Warcraft",
            ".wine/drive_c/Program Files (x86)/World of Warcraft",
            ".local/share/Steam/steamapps/common/World of Warcraft",
        ]
    };
    installs.iter().map(|install| root.join(install)).collect()
}

fn ignored_dirs() -> HashSet<&'static str> {
    HashSet::from([
        "node_modules",
        ".git",
        "Library",
        "System",
        "Applications",
        "private",
        "proc",
        "sys",
        "dev",
        "boot",
        "snap",
        "flatpak",
        "lost+found",
        "run",
        "tmp",
        "Windows",
        "$Recycle.Bin",
        "System Volume Information",
        "ProgramData",
        "AppData",
    ])
}

fn dedupe_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut deduped = Vec::new();

    for path in paths {
        let normalized = path.display().to_string();
        if seen.insert(normalized) {
            deduped.push(path);
        }
    }

    deduped
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use tempfile::tempdir;

    use super::{
        addon_count, addons_dirs_in, addons_dirs_of, create_missing_addons_dir, held_game_version,
        known_installs_below, quick_check_common_paths, refuse_unknown_game_version,
        resolve_install_addons_paths, search_for_wow, search_for_wow_installs,
        suggested_scan_roots, unknown_game_version_at, unknown_game_version_below,
        validate_addons_location, validate_addons_path,
    };
    use crate::domain::GameFlavor;

    /// A Mac install whose `client` folder was never started: the game made no
    /// `Interface` or `WTF` folder yet. Returns where its AddOns folder goes.
    fn create_never_started_client(root: &Path, client: &str) -> PathBuf {
        let wow_root = root.join("World of Warcraft");
        let client_dir = wow_root.join(client);
        fs::create_dir_all(wow_root.join("Data")).expect("create Data");
        fs::write(wow_root.join(".build.info"), "build").expect("write .build.info");
        fs::create_dir_all(client_dir.join("World of Warcraft.app/Contents")).expect("app");
        fs::write(client_dir.join(".flavor.info"), "flavor").expect("write .flavor.info");
        client_dir.join("Interface").join("AddOns")
    }

    fn create_wow_install(root: &Path) -> PathBuf {
        create_wow_client(root, "_retail_")
    }

    fn create_wow_client(root: &Path, client: &str) -> PathBuf {
        let wow_root = root.join("World of Warcraft");
        let client_dir = wow_root.join(client);
        let addons = client_dir.join("Interface").join("AddOns");

        fs::create_dir_all(wow_root.join("Data")).expect("create Data");
        fs::write(wow_root.join(".build.info"), "build").expect("write .build.info");
        fs::create_dir_all(&addons).expect("create addons dir");
        fs::write(client_dir.join("Wow.exe"), "wow").expect("write Wow.exe");

        addons
    }

    #[test]
    fn validates_a_realistic_addons_path() {
        let temp = tempdir().expect("tempdir");
        let addons = create_wow_install(temp.path());

        assert!(validate_addons_path(&addons).is_ok());
    }

    #[test]
    fn validates_a_forever_addons_path() {
        let temp = tempdir().expect("tempdir");
        let addons = create_wow_client(temp.path(), "_forever_");

        assert!(validate_addons_path(&addons).is_ok());
    }

    #[test]
    fn rejects_paths_whose_grandparent_is_not_a_client_folder() {
        let temp = tempdir().expect("tempdir");
        let addons = create_wow_install(temp.path());

        // A client folder elsewhere in the path is not enough.
        let nested = addons.join("Sub");
        fs::create_dir_all(&nested).expect("create nested dir");
        let error = validate_addons_path(&nested).expect_err("grandparent is Interface");
        assert_eq!(error, super::NOT_A_GAME_FOLDER);

        let stuffed = temp
            .path()
            .join("World of Warcraft")
            .join("_retail_")
            .join("stuff")
            .join("Interface")
            .join("AddOns");
        fs::create_dir_all(&stuffed).expect("create stuffed dir");
        let error = validate_addons_path(&stuffed).expect_err("grandparent is stuff");
        assert_eq!(error, super::NOT_A_GAME_FOLDER);
    }

    /// A folder named as client folders are is not a game by its name alone: its install
    /// has to say which product it holds, on a version LemonUp has rules for.
    #[test]
    fn rejects_a_client_folder_nothing_is_known_about() {
        let temp = tempdir().expect("tempdir");
        let addons = create_wow_client(temp.path(), "_classic_titan_");

        let error = validate_addons_path(&addons).expect_err("titan is not supported");
        assert_eq!(error, super::NOT_A_GAME_FOLDER);
    }

    /// A client folder with the game `executable` in it, its `.flavor.info` naming `product`
    /// and that product's `version` in the install's `.build.info`. Returns its AddOns
    /// folder.
    fn create_client(
        root: &Path,
        client: &str,
        executable: &str,
        product: &str,
        version: &str,
    ) -> PathBuf {
        let addons = create_classic_client(root, client, product, version);
        let client_dir = addons.ancestors().nth(2).expect("client");
        fs::remove_file(client_dir.join("WowClassic.exe")).expect("remove");
        fs::write(client_dir.join(executable), "wow").expect("write the game");
        addons
    }

    /// With the game installed in two places, a test client and a folder LemonUp doesn't
    /// know by name in the first are still listed after the game in the second: Setup's
    /// first pick is the game.
    #[test]
    fn the_games_of_every_install_are_listed_before_other_folders_and_test_clients() {
        let temp = tempdir().expect("tempdir");
        let (first, second) = (temp.path().join("first"), temp.path().join("second"));
        let ptr = create_client(&first, "_ptr_", "WowT.exe", "wowt", "12.1.7.71240");
        let next = create_client(&first, "_next_", "Wow.exe", "wow_next", "12.1.7.71240");
        let beta = create_client(&second, "_beta_", "WowB.exe", "wow_beta", "12.2.0.71300");
        let retail = create_client(&second, "_retail_", "Wow.exe", "wow", "12.1.7.71240");
        let installs = [first, second].map(|root| root.join("World of Warcraft"));

        assert_eq!(
            addons_dirs_of(&installs),
            [retail, next.clone(), ptr.clone(), beta]
        );
        // No game LemonUp knows by name: the folder it doesn't know, then the test client.
        assert_eq!(addons_dirs_of(&installs[..1]), [next, ptr]);
    }

    /// The same for the first game found at the usual places, where a system has more than
    /// one of them.
    #[test]
    fn the_first_game_at_the_usual_places_is_a_game_lemonup_knows_while_there_is_one() {
        let temp = tempdir().expect("tempdir");
        let installs = known_installs_below(temp.path());
        let [first, .., last] = installs.as_slice() else {
            return;
        };
        let parent = |install: &Path| install.parent().expect("parent").to_path_buf();
        let ptr = create_client(&parent(first), "_ptr_", "WowT.exe", "wowt", "12.1.7.71240");
        assert_eq!(quick_check_common_paths(temp.path()), Some(ptr));
        let next = create_client(
            &parent(last),
            "_next_",
            "Wow.exe",
            "wow_next",
            "12.1.7.71240",
        );
        assert_eq!(quick_check_common_paths(temp.path()), Some(next));
        let first_next = create_client(
            &parent(first),
            "_next_",
            "Wow.exe",
            "wow_next",
            "12.1.7.71240",
        );
        assert_eq!(quick_check_common_paths(temp.path()), Some(first_next));
        let retail = create_client(&parent(last), "_retail_", "Wow.exe", "wow", "12.1.7.71240");
        assert_eq!(quick_check_common_paths(temp.path()), Some(retail));
    }

    /// Test clients are games of their own, and so is a folder Blizzard adds later. Setup
    /// lists the games first, then folders it doesn't know by name, then test clients.
    #[test]
    fn test_clients_and_folders_added_later_are_found_after_the_games() {
        let temp = tempdir().expect("tempdir");
        let root = temp.path().join("search-root");
        // Made in another order than Setup lists them.
        let classic_beta = create_client(
            &root,
            "_classic_beta_",
            "WowClassicB.exe",
            "wow_classic_beta",
            "1.60.1.71139",
        );
        let ptr = create_client(&root, "_ptr_", "WowT.exe", "wowt", "12.1.7.71240");
        let era = create_classic_client(&root, "_classic_era_", "wow_classic_era", "1.15.9.1");
        let era_ptr = create_client(
            &root,
            "_classic_era_ptr_",
            "WowClassicT.exe",
            "wow_classic_era_ptr",
            "2.5.6.70577",
        );
        let next = create_client(&root, "_next_", "Wow.exe", "wow_next", "5.5.4.70631");
        let xptr = create_client(&root, "_xptr_", "WowT.exe", "wowxptr", "12.1.5.70000");
        let retail = create_client(&root, "_retail_", "Wow.exe", "wow", "12.1.7.71240");
        // Left out: Titan Reforged is on a version without rules, one folder doesn't say
        // which product it holds, and one says a product the install doesn't list.
        let titan = create_client(
            &root,
            "_classic_titan_",
            "WowClassic.exe",
            "wow_classic_titan",
            "3.80.2.70522",
        );
        let silent = create_client(&root, "_silent_", "Wow.exe", "wow", "12.1.7.71240");
        fs::remove_file(
            silent
                .ancestors()
                .nth(2)
                .expect("client")
                .join(".flavor.info"),
        )
        .expect("remove");
        let unlisted = create_client(&root, "_unlisted_", "Wow.exe", "wow_other", "1.0.0.1");
        let game = root.join("World of Warcraft");
        let table = fs::read_to_string(game.join(".build.info")).expect("read");
        fs::write(
            game.join(".build.info"),
            table.replace("|wow_other\n", "|wow_gone\n"),
        )
        .expect("write");

        let expected = vec![
            retail.clone(),
            era.clone(),
            next.clone(),
            ptr.clone(),
            xptr.clone(),
            classic_beta.clone(),
            era_ptr.clone(),
        ];
        for addons in &expected {
            assert_eq!(validate_addons_path(addons), Ok(()), "{}", addons.display());
        }
        assert_eq!(resolve_install_addons_paths(&game), expected);
        assert_eq!(
            resolve_install_addons_paths(&ptr.join("Details")),
            vec![ptr]
        );
        let found = search_for_wow_installs(&root, || false, |_| {}).expect("search");
        assert_eq!(found, expected);
        for (addons, game) in [
            (&classic_beta, GameFlavor::Forever),
            (&era_ptr, GameFlavor::Tbc),
            (&xptr, GameFlavor::Retail),
            (&next, GameFlavor::Mists),
        ] {
            assert_eq!(GameFlavor::detect_from_path(addons), Some(game));
        }

        assert_eq!(
            validate_addons_path(&titan),
            Err(
                "LemonUp doesn't support game version 3.80.2 yet. Update LemonUp, then try again."
                    .to_string()
            )
        );
        assert_eq!(unknown_game_version_at(&titan).as_deref(), Some("3.80.2"));
        for addons in [&silent, &unlisted] {
            assert_eq!(
                validate_addons_path(addons),
                Err(super::NOT_A_GAME_FOLDER.to_string()),
                "{}",
                addons.display()
            );
            assert_eq!(unknown_game_version_at(addons), None);
        }
    }

    /// A test client that was never started is found by its test build of the game.
    #[test]
    fn a_test_client_never_started_is_found() {
        let temp = tempdir().expect("tempdir");
        let wow_root = temp.path().join("World of Warcraft");
        fs::create_dir_all(wow_root.join("Data")).expect("create Data");
        fs::write(wow_root.join(".build.info"), "build").expect("write .build.info");
        let mut expected = Vec::new();
        for (client, game) in [
            ("_ptr_", "World of Warcraft Test.app"),
            ("_classic_ptr_", "WowClassicT.exe"),
        ] {
            let client_dir = wow_root.join(client);
            if game.ends_with(".app") {
                fs::create_dir_all(client_dir.join(game).join("Contents")).expect("app");
            } else {
                fs::create_dir_all(&client_dir).expect("client");
                fs::write(client_dir.join(game), "wow").expect("exe");
            }
            let addons = client_dir.join("Interface").join("AddOns");
            assert_eq!(validate_addons_location(&addons), Ok(()), "{client}");
            expected.push(addons);
        }
        assert_eq!(resolve_install_addons_paths(&wow_root), expected);

        // A game's own folder holds no test build: one found there is not that game.
        let retail = wow_root.join("_retail_");
        fs::create_dir_all(&retail).expect("client");
        fs::write(retail.join("WowT.exe"), "wow").expect("exe");
        assert!(validate_addons_location(&retail.join("Interface").join("AddOns")).is_err());
    }

    #[test]
    fn deep_scan_lists_retail_and_forever_installs() {
        let temp = tempdir().expect("tempdir");
        let root = temp.path().join("search-root");
        let retail = create_wow_client(&root, "_retail_");
        let forever = create_wow_client(&root, "_forever_");

        let result = search_for_wow_installs(&root, || false, |_| {}).expect("search");

        assert_eq!(result, vec![retail, forever]);
    }

    /// A Classic client as Battle.net installs it on Windows: `WowClassic.exe`, its
    /// `.flavor.info`, and its row in the install's `.build.info`.
    fn create_classic_client(root: &Path, client: &str, product: &str, version: &str) -> PathBuf {
        let wow_root = root.join("World of Warcraft");
        let client_dir = wow_root.join(client);
        let addons = client_dir.join("Interface").join("AddOns");
        fs::create_dir_all(wow_root.join("Data")).expect("create Data");
        fs::create_dir_all(&addons).expect("create addons dir");
        fs::write(client_dir.join("WowClassic.exe"), "wow").expect("write WowClassic.exe");
        fs::write(
            client_dir.join(".flavor.info"),
            format!("Product Flavor!STRING:0\n{product}\n"),
        )
        .expect("write .flavor.info");
        let build_info = wow_root.join(".build.info");
        let mut table = fs::read_to_string(&build_info)
            .ok()
            .filter(|table| table.starts_with("Branch!"))
            .unwrap_or_else(|| {
                "Branch!STRING:0|Active!DEC:1|Version!STRING:0|Product!STRING:0\n".to_string()
            });
        table.push_str(&format!("us|1|{version}|{product}\n"));
        fs::write(build_info, table).expect("write .build.info");
        addons
    }

    #[test]
    fn validates_the_classic_clients() {
        let temp = tempdir().expect("tempdir");
        for (client, product, version) in [
            ("_classic_", "wow_classic", "5.5.4.70631"),
            ("_anniversary_", "wow_anniversary", "2.5.6.70577"),
            ("_classic_era_", "wow_classic_era", "1.15.9.70576"),
        ] {
            let addons = create_classic_client(temp.path(), client, product, version);
            assert_eq!(validate_addons_path(&addons), Ok(()), "{client}");
        }
    }

    #[test]
    fn a_classic_client_never_started_on_a_mac_is_found() {
        let temp = tempdir().expect("tempdir");
        let wow_root = temp.path().join("World of Warcraft");
        let client_dir = wow_root.join("_classic_era_");
        fs::create_dir_all(wow_root.join("Data")).expect("create Data");
        fs::write(wow_root.join(".build.info"), "build").expect("write .build.info");
        fs::create_dir_all(client_dir.join("World of Warcraft Classic.app/Contents")).expect("app");
        let addons = client_dir.join("Interface").join("AddOns");

        assert_eq!(validate_addons_location(&addons), Ok(()));
        assert_eq!(resolve_install_addons_paths(&wow_root), vec![addons]);
    }

    #[test]
    fn refuses_a_game_version_it_has_no_rules_for() {
        let temp = tempdir().expect("tempdir");
        // The Classic folder after it moved to an expansion this LemonUp doesn't know.
        let addons = create_classic_client(temp.path(), "_classic_", "wow_classic", "6.0.1.80000");

        let error = validate_addons_path(&addons).expect_err("no rules for 6.0.1");
        assert_eq!(
            error,
            "LemonUp doesn't support game version 6.0.1 yet. Update LemonUp, then try again."
        );
        assert_eq!(validate_addons_location(&addons), Err(error));
        assert!(resolve_install_addons_paths(&addons).is_empty());

        // A folder there that is no AddOns folder is refused for that, not for the version.
        let account = addons
            .parent()
            .and_then(Path::parent)
            .expect("client folder")
            .join("WTF")
            .join("Account");
        fs::create_dir_all(&account).expect("create WTF");
        assert_eq!(
            validate_addons_path(&account),
            Err("path must end in Interface/AddOns".to_string())
        );
    }

    #[test]
    fn a_folder_is_held_only_when_the_game_version_is_all_that_is_wrong() {
        let temp = tempdir().expect("tempdir");
        let addons = create_classic_client(temp.path(), "_classic_", "wow_classic", "6.0.1.80000");
        assert_eq!(held_game_version(&addons), Some("6.0.1".to_string()));

        // A version LemonUp knows is not held, and neither is a game that never changes.
        let known = create_classic_client(
            &temp.path().join("known"),
            "_classic_",
            "wow_classic",
            "5.5.4.1",
        );
        assert_eq!(validate_addons_path(&known), Ok(()));
        assert_eq!(held_game_version(&known), None);
        let retail = create_wow_client(&temp.path().join("retail"), "_retail_");
        assert_eq!(held_game_version(&retail), None);

        // Something else is wrong too: a folder that is no AddOns folder, one that is not
        // there, and one whose client folder doesn't hold the game.
        let account = addons
            .parent()
            .and_then(Path::parent)
            .expect("client folder")
            .join("WTF")
            .join("Account");
        fs::create_dir_all(&account).expect("create WTF");
        assert_eq!(held_game_version(&account), None);
        assert_eq!(held_game_version(&addons.join("Missing")), None);
        let bare_install = temp.path().join("bare").join("World of Warcraft");
        let bare = bare_install
            .join("_classic_")
            .join("Interface")
            .join("AddOns");
        fs::create_dir_all(&bare).expect("create bare");
        fs::write(
            bare_install.join(".build.info"),
            "Branch!STRING:0|Active!DEC:1|Version!STRING:0|Product!STRING:0\nus|1|6.0.1.80000|wow_classic\n",
        )
        .expect("write build info");
        assert!(validate_addons_path(&bare).is_err());
        assert_eq!(held_game_version(&bare), None);
    }

    #[test]
    fn work_is_refused_only_for_a_game_version_without_rules() {
        let temp = tempdir().expect("tempdir");
        let unknown = create_classic_client(temp.path(), "_classic_", "wow_classic", "6.0.1.80000");
        assert_eq!(
            refuse_unknown_game_version(&unknown),
            Err(
                "LemonUp doesn't support game version 6.0.1 yet. Update LemonUp, then try again."
                    .to_string()
            )
        );

        let known = create_classic_client(
            &temp.path().join("known"),
            "_classic_",
            "wow_classic",
            "5.5.4.1",
        );
        assert_eq!(refuse_unknown_game_version(&known), Ok(()));
        let retail = create_wow_client(&temp.path().join("retail"), "_retail_");
        assert_eq!(refuse_unknown_game_version(&retail), Ok(()));
        // A folder of no client (a test fixture) is not this check's to refuse.
        assert_eq!(
            refuse_unknown_game_version(&temp.path().join("Interface").join("AddOns")),
            Ok(())
        );
    }

    #[test]
    fn a_folder_inside_a_client_on_an_unknown_version_gives_that_version() {
        let temp = tempdir().expect("tempdir");
        let unknown = create_classic_client(temp.path(), "_classic_", "wow_classic", "6.0.1.80000");
        let known =
            create_classic_client(temp.path(), "_classic_era_", "wow_classic_era", "1.15.9.1");
        let client = unknown
            .parent()
            .and_then(Path::parent)
            .expect("client folder");
        let install = client.parent().expect("install folder");

        // The AddOns folder, the client folder, and any folder inside it.
        let wtf = client.join("WTF");
        fs::create_dir_all(&wtf).expect("create WTF");
        // A folder named like a client inside the real one doesn't hide it.
        let nested = unknown.join("_classic_era_");
        fs::create_dir_all(&nested).expect("create nested");
        for inside in [unknown.as_path(), client, wtf.as_path(), nested.as_path()] {
            assert_eq!(
                unknown_game_version_at(inside),
                Some("6.0.1".to_string()),
                "{}",
                inside.display()
            );
        }

        // The install folder names no one game, and a client on a known version has nothing
        // to say.
        assert_eq!(unknown_game_version_at(install), None);
        assert_eq!(unknown_game_version_at(&known), None);
        // Asked for the games right inside it, the install folder gives the version, and
        // a client folder has no games inside it.
        assert_eq!(
            unknown_game_version_below(install),
            Some("6.0.1".to_string())
        );
        assert_eq!(unknown_game_version_below(client), None);

        // A client folder an uninstall left behind is not a game.
        fs::remove_file(client.join("WowClassic.exe")).expect("remove the game");
        assert_eq!(unknown_game_version_at(&unknown), None);
        assert_eq!(unknown_game_version_below(install), None);
    }

    /// `Interface` and `AddOns` further up the path, or the wrong way around, don't make a
    /// folder two below a client folder an AddOns folder.
    #[test]
    fn only_interface_then_addons_below_the_client_folder_is_an_addons_folder() {
        let temp = tempdir().expect("tempdir");
        // The whole install sits below folders with those names.
        let root = temp.path().join("Interface").join("AddOns");
        let addons = create_wow_install(&root);
        assert!(validate_addons_path(&addons).is_ok());
        let client = addons
            .parent()
            .and_then(Path::parent)
            .expect("client folder");

        for inside in [
            client.join("WTF").join("Account"),
            client.join("AddOns").join("Interface"),
            client.join("Interface").join("Cache"),
            client.join("Cache").join("AddOns"),
        ] {
            fs::create_dir_all(&inside).expect("create folder");
            assert_eq!(
                validate_addons_path(&inside),
                Err("path must end in Interface/AddOns".to_string()),
                "{}",
                inside.display()
            );
            assert!(validate_addons_location(&inside).is_err());
        }
    }

    #[test]
    fn deep_scan_lists_every_game_in_setups_order() {
        let temp = tempdir().expect("tempdir");
        let root = temp.path().join("search-root");
        // Made in another order than Setup lists them.
        let era = create_classic_client(&root, "_classic_era_", "wow_classic_era", "1.15.9.1");
        let forever = create_wow_client(&root, "_forever_");
        let anniversary =
            create_classic_client(&root, "_anniversary_", "wow_anniversary", "2.5.6.1");
        let classic = create_classic_client(&root, "_classic_", "wow_classic", "5.5.4.1");
        let retail = create_wow_client(&root, "_retail_");
        // A folder nothing is known about is left out.
        create_wow_client(&root, "_classic_titan_");

        let result = search_for_wow_installs(&root, || false, |_| {}).expect("search");

        assert_eq!(result, vec![retail, forever, classic, anniversary, era]);
    }

    #[test]
    fn quick_check_finds_current_platform_candidate() {
        let temp = tempdir().expect("tempdir");
        let root = temp.path();

        if cfg!(windows) {
            let addons = root
                .join("Program Files (x86)")
                .join("World of Warcraft")
                .join("_retail_")
                .join("Interface")
                .join("AddOns");
            fs::create_dir_all(root.join("Program Files (x86)/World of Warcraft/Data"))
                .expect("create Data");
            fs::write(
                root.join("Program Files (x86)/World of Warcraft/.build.info"),
                "build",
            )
            .expect("write .build.info");
            fs::create_dir_all(&addons).expect("create addons dir");
            fs::write(
                root.join("Program Files (x86)/World of Warcraft/_retail_/Wow.exe"),
                "wow",
            )
            .expect("write Wow.exe");
            assert_eq!(quick_check_common_paths(root), Some(addons));
        } else if cfg!(target_os = "macos") {
            let addons = root
                .join("Applications")
                .join("World of Warcraft")
                .join("_retail_")
                .join("Interface")
                .join("AddOns");
            fs::create_dir_all(root.join("Applications/World of Warcraft/Data"))
                .expect("create Data");
            fs::write(
                root.join("Applications/World of Warcraft/.build.info"),
                "build",
            )
            .expect("write .build.info");
            fs::create_dir_all(&addons).expect("create addons dir");
            fs::create_dir_all(root.join("Applications/World of Warcraft/_retail_"))
                .expect("create retail");
            fs::write(
                root.join("Applications/World of Warcraft/_retail_/World of Warcraft.app"),
                "wow",
            )
            .expect("write app");
            assert_eq!(quick_check_common_paths(root), Some(addons));
        } else {
            let addons = root
                .join(".wine")
                .join("drive_c")
                .join("Program Files (x86)")
                .join("World of Warcraft")
                .join("_retail_")
                .join("Interface")
                .join("AddOns");
            fs::create_dir_all(
                root.join(".wine/drive_c/Program Files (x86)/World of Warcraft/Data"),
            )
            .expect("create Data");
            fs::write(
                root.join(".wine/drive_c/Program Files (x86)/World of Warcraft/.build.info"),
                "build",
            )
            .expect("write .build.info");
            fs::create_dir_all(&addons).expect("create addons dir");
            fs::write(
                root.join(".wine/drive_c/Program Files (x86)/World of Warcraft/_retail_/Wow.exe"),
                "wow",
            )
            .expect("write Wow.exe");
            assert_eq!(quick_check_common_paths(root), Some(addons));
        }
    }

    #[test]
    fn deep_scan_reports_progress_and_finds_path() {
        let temp = tempdir().expect("tempdir");
        let root = temp.path().join("search-root");
        let addons = create_wow_install(&root);
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut progress_calls = 0usize;

        let result = search_for_wow(
            &root,
            || cancelled.load(Ordering::SeqCst),
            |_| progress_calls += 1,
        )
        .expect("search should succeed");

        assert_eq!(result, Some(addons));
        assert!(progress_calls > 0);
    }

    #[test]
    fn any_folder_of_an_install_resolves_to_its_addons_folder() {
        let temp = tempdir().expect("tempdir");
        let retail = create_wow_client(temp.path(), "_retail_");
        let forever = create_wow_client(temp.path(), "_forever_");
        let game = temp.path().join("World of Warcraft");
        fs::create_dir_all(retail.join("Details")).expect("addon folder");
        fs::create_dir_all(game.join("_retail_").join("WTF")).expect("WTF");

        // The game folder, or a folder beside the versions, gives both.
        assert_eq!(
            resolve_install_addons_paths(&game),
            vec![retail.clone(), forever.clone()]
        );
        assert_eq!(
            resolve_install_addons_paths(&game.join("Data")),
            vec![retail.clone(), forever.clone()]
        );
        // A folder inside one version gives that version.
        for inside in [
            game.join("_retail_"),
            game.join("_retail_").join("Interface"),
            retail.clone(),
            retail.join("Details"),
            game.join("_retail_").join("WTF"),
        ] {
            assert_eq!(
                resolve_install_addons_paths(&inside),
                vec![retail.clone()],
                "{}",
                inside.display()
            );
        }
        assert_eq!(
            resolve_install_addons_paths(&game.join("_forever_").join("Interface")),
            vec![forever.clone()]
        );
        // A trailing separator changes nothing.
        let with_slash = PathBuf::from(format!("{}/", game.join("_retail_").display()));
        assert_eq!(resolve_install_addons_paths(&with_slash), vec![retail]);
    }

    /// An install whose own folder is named as client folders are is looked into like any
    /// other: its name alone doesn't make it a client.
    #[test]
    fn an_install_in_a_folder_named_like_a_client_resolves_to_its_games() {
        let temp = tempdir().expect("tempdir");
        create_wow_client(temp.path(), "_retail_");
        create_wow_client(temp.path(), "_forever_");
        let game = temp.path().join("_wow_");
        fs::rename(temp.path().join("World of Warcraft"), &game).expect("rename the install");
        let addons = |client: &str| game.join(client).join("Interface").join("AddOns");
        let both = vec![addons("_retail_"), addons("_forever_")];

        assert_eq!(resolve_install_addons_paths(&game), both);
        assert_eq!(resolve_install_addons_paths(&game.join("Data")), both);
        assert_eq!(
            resolve_install_addons_paths(&addons("_forever_")),
            vec![addons("_forever_")]
        );
        let found = search_for_wow_installs(temp.path(), || false, |_| {}).expect("search");
        assert_eq!(found, both);
    }

    #[test]
    fn folders_outside_an_install_resolve_to_nothing() {
        let temp = tempdir().expect("tempdir");
        create_wow_client(&temp.path().join("Games"), "_retail_");
        let elsewhere = temp.path().join("Documents");
        fs::create_dir_all(&elsewhere).expect("dir");

        assert!(resolve_install_addons_paths(&elsewhere).is_empty());
        // A folder above the game is not part of it.
        assert!(resolve_install_addons_paths(&temp.path().join("Games")).is_empty());
        assert!(resolve_install_addons_paths(&temp.path().join("missing")).is_empty());
        // A client LemonUp does not look after is not an install it can use.
        let titan = create_wow_client(&temp.path().join("Old"), "_classic_titan_");
        assert!(resolve_install_addons_paths(&titan).is_empty());
    }

    #[test]
    fn addon_count_counts_addons_the_way_the_list_does() {
        let temp = tempdir().expect("tempdir");
        let addons = create_wow_install(temp.path());
        assert_eq!(addon_count(&addons), 0);

        for name in ["Details", "WeakAuras", "Bagnon"] {
            fs::create_dir_all(addons.join(name)).expect("addon dir");
            fs::write(
                addons.join(name).join(format!("{name}.toc")),
                format!("## Title: {name}\n"),
            )
            .expect("toc");
        }
        assert_eq!(addon_count(&addons), 3);
        assert_eq!(addon_count(&temp.path().join("missing")), 0);
    }

    #[test]
    fn suggestions_are_never_empty() {
        assert!(!suggested_scan_roots().is_empty());
    }

    #[test]
    fn a_never_started_game_version_is_a_valid_addons_location() {
        let temp = tempdir().expect("tempdir");
        let addons = create_never_started_client(temp.path(), "_forever_");

        assert!(validate_addons_path(&addons).is_err());
        assert_eq!(validate_addons_location(&addons), Ok(()));
    }

    #[test]
    fn addons_location_still_needs_the_game_version_and_install_files() {
        let temp = tempdir().expect("tempdir");
        let addons = create_never_started_client(temp.path(), "_forever_");
        let game = temp.path().join("World of Warcraft");

        let no_client = game.join("_retail_").join("Interface").join("AddOns");
        assert!(validate_addons_location(&no_client).is_err());

        let unknown = game
            .join("_classic_titan_")
            .join("Interface")
            .join("AddOns");
        fs::create_dir_all(game.join("_classic_titan_")).expect("titan");
        fs::write(game.join("_classic_titan_").join("Wow.exe"), "wow").expect("Wow.exe");
        assert_eq!(
            validate_addons_location(&unknown),
            Err(super::NOT_A_GAME_FOLDER.to_string())
        );

        // A version folder an uninstall left behind holds no game.
        let leftover = game.join("_retail_");
        fs::create_dir_all(leftover.join("Logs")).expect("Logs");
        assert!(validate_addons_location(&no_client).is_err());

        // An `Interface` that is a file.
        let windows = game.join("_retail_");
        fs::write(windows.join("Wow.exe"), "wow").expect("Wow.exe");
        assert_eq!(validate_addons_location(&no_client), Ok(()));
        fs::write(windows.join("Interface"), "file").expect("Interface file");
        assert!(validate_addons_location(&no_client).is_err());
        assert_eq!(create_missing_addons_dir(&no_client), Ok(false));

        fs::remove_dir_all(game.join("Data")).expect("remove Data");
        fs::remove_file(game.join(".build.info")).expect("remove .build.info");
        assert!(validate_addons_location(&addons).is_err());
    }

    #[test]
    fn a_never_started_game_version_is_found_from_the_game_folder_and_by_search() {
        let temp = tempdir().expect("tempdir");
        let addons = create_never_started_client(temp.path(), "_forever_");
        let game = temp.path().join("World of Warcraft");

        assert_eq!(resolve_install_addons_paths(&game), vec![addons.clone()]);
        assert_eq!(
            resolve_install_addons_paths(&game.join("_forever_")),
            vec![addons.clone()]
        );
        let found = search_for_wow_installs(temp.path(), || false, |_| {}).expect("search");
        assert_eq!(found, vec![addons]);
    }

    #[test]
    fn an_existing_interface_folder_keeps_its_own_spelling() {
        let temp = tempdir().expect("tempdir");
        let addons = create_never_started_client(temp.path(), "_forever_");
        let client_dir = addons.parent().and_then(Path::parent).expect("client");
        let interface = client_dir.join("interface");
        fs::create_dir_all(&interface).expect("interface");
        let game = temp.path().join("World of Warcraft");

        let expected = if client_dir.join("Interface").exists() {
            // The file system ignores case: both spellings are the same folder.
            vec![addons.clone()]
        } else {
            vec![interface.join("AddOns")]
        };
        assert_eq!(resolve_install_addons_paths(&game), expected);
        let found = search_for_wow_installs(temp.path(), || false, |_| {}).expect("search");
        assert_eq!(found, expected);
        assert_eq!(addons_dirs_in(&game), expected);
    }

    #[test]
    fn a_never_started_windows_game_version_is_found_too() {
        let temp = tempdir().expect("tempdir");
        let game = temp.path().join("World of Warcraft");
        fs::create_dir_all(game.join("Data")).expect("Data");
        fs::write(game.join(".build.info"), "build").expect(".build.info");
        fs::create_dir_all(game.join("_retail_")).expect("_retail_");
        fs::write(game.join("_retail_").join("Wow.exe"), "wow").expect("Wow.exe");
        let addons = game.join("_retail_").join("Interface").join("AddOns");

        assert_eq!(resolve_install_addons_paths(&game), vec![addons.clone()]);
        assert_eq!(create_missing_addons_dir(&addons), Ok(true));
        assert_eq!(validate_addons_path(&addons), Ok(()));
    }

    #[test]
    fn any_build_of_the_game_in_any_case_counts() {
        let temp = tempdir().expect("tempdir");
        let game = temp.path().join("World of Warcraft");
        fs::create_dir_all(game.join("Data")).expect("Data");
        fs::write(game.join(".build.info"), "build").expect(".build.info");
        let client = game.join("_forever_");
        fs::create_dir_all(&client).expect("_forever_");
        let addons = client.join("Interface").join("AddOns");
        for exe in ["WOW.EXE", "Wow-ARM64.exe"] {
            fs::write(client.join(exe), "wow").expect("exe");
            assert_eq!(validate_addons_location(&addons), Ok(()), "{exe}");
            fs::remove_file(client.join(exe)).expect("remove exe");
        }
        for other in ["WowCrashReporter.txt", "WowLauncher.exe", "WowClassic.exe"] {
            fs::write(client.join(other), "other").expect("other");
        }
        fs::create_dir_all(client.join("wow.exe")).expect("folder named like the game");
        fs::write(client.join("World of Warcraft.app"), "file").expect("file named like the app");
        assert!(validate_addons_location(&addons).is_err());
    }

    #[test]
    fn a_classic_client_never_started_counts_its_own_executable() {
        let temp = tempdir().expect("tempdir");
        let game = temp.path().join("World of Warcraft");
        fs::create_dir_all(game.join("Data")).expect("Data");
        fs::write(game.join(".build.info"), "build").expect(".build.info");
        let client = game.join("_classic_era_");
        fs::create_dir_all(&client).expect("_classic_era_");
        let addons = client.join("Interface").join("AddOns");

        // Tools and test builds are not the game.
        for other in [
            "WowClassicLauncher.exe",
            "WowClassicT.exe",
            "Battle.net.exe",
        ] {
            fs::write(client.join(other), "other").expect("other");
        }
        assert!(validate_addons_location(&addons).is_err());
        for exe in ["WowClassic.exe", "WOWCLASSIC-ARM64.EXE", "Wow.exe"] {
            fs::write(client.join(exe), "wow").expect("exe");
            assert_eq!(validate_addons_location(&addons), Ok(()), "{exe}");
            assert_eq!(resolve_install_addons_paths(&game), vec![addons.clone()]);
            fs::remove_file(client.join(exe)).expect("remove exe");
        }
    }

    #[test]
    fn another_spelling_of_a_folder_that_does_not_exist_yet_is_fine() {
        let temp = tempdir().expect("tempdir");
        let addons = create_never_started_client(temp.path(), "_forever_");
        let client_dir = addons.parent().and_then(Path::parent).expect("client");
        let lower = client_dir.join("interface").join("addons");

        assert_eq!(validate_addons_location(&lower), Ok(()));
        assert_eq!(create_missing_addons_dir(&lower), Ok(true));
        assert!(lower.is_dir());
    }

    #[test]
    fn never_creates_a_second_interface_spelled_another_way() {
        let temp = tempdir().expect("tempdir");
        let addons = create_never_started_client(temp.path(), "_forever_");
        let client_dir = addons.parent().and_then(Path::parent).expect("client");
        fs::create_dir_all(client_dir.join("interface")).expect("interface");
        if client_dir.join("Interface").exists() {
            // The file system ignores case: there is only one folder.
            return;
        }

        assert!(validate_addons_location(&addons).is_err());
        assert_eq!(create_missing_addons_dir(&addons), Ok(false));
        assert!(!client_dir.join("Interface").exists());

        // A file spelled another way blocks it the same.
        fs::remove_dir(client_dir.join("interface")).expect("remove interface");
        fs::write(client_dir.join("INTERFACE"), "file").expect("file");
        assert!(validate_addons_location(&addons).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_broken_link_where_addons_goes_is_not_a_missing_folder() {
        let temp = tempdir().expect("tempdir");
        let addons = create_never_started_client(temp.path(), "_forever_");
        fs::create_dir_all(addons.parent().expect("Interface")).expect("Interface");
        std::os::unix::fs::symlink(temp.path().join("gone"), &addons).expect("link");

        assert!(validate_addons_location(&addons).is_err());
        assert_eq!(create_missing_addons_dir(&addons), Ok(false));
    }

    #[test]
    fn creates_the_addons_folder_only_for_a_never_started_game_version() {
        let temp = tempdir().expect("tempdir");
        let addons = create_never_started_client(temp.path(), "_forever_");

        assert_eq!(create_missing_addons_dir(&addons), Ok(true));
        assert!(addons.is_dir());
        assert_eq!(validate_addons_path(&addons), Ok(()));
        assert_eq!(create_missing_addons_dir(&addons), Ok(false));

        let elsewhere = temp.path().join("Games/_retail_/Interface/AddOns");
        assert_eq!(create_missing_addons_dir(&elsewhere), Ok(false));
        assert!(!temp.path().join("Games").exists());
    }
}
