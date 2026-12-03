//! The client folders of a WoW install and the game each one runs.
//!
//! An install holds one folder per client (`_retail_`, `_classic_era_`, ...), each with its own
//! `Interface/AddOns`. The game in a folder is not fixed by its name: `_classic_` went from
//! Cataclysm to Mists of Pandaria, and `_anniversary_` moves on from The Burning Crusade. So
//! LemonUp asks the install which version a folder runs:
//!
//! - `<client>/.flavor.info` names the client's product (`wow_classic`), and
//! - `.build.info` in the install folder lists each product's version (`5.5.4.70631`).
//!
//! When those can't be read, the folder counts as the game it last ran (see
//! [`remember_last_known_game`]), or as its usual game when LemonUp never saw it run one.
//! `_retail_` and `_forever_` always run their own game, so nothing is read for them.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::domain::GameFlavor;
use crate::paths::same_addons_folder;

/// A client folder LemonUp manages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Client {
    /// The folder's name in the install (`_classic_era_`).
    pub folder: &'static str,
    /// The product the folder holds unless its `.flavor.info` says otherwise.
    product: &'static str,
    /// The game the folder runs when the install doesn't say.
    usual: GameFlavor,
}

/// The client folders LemonUp manages, in the order Setup lists and picks them.
pub const CLIENTS: [Client; 5] = [
    Client {
        folder: "_retail_",
        product: "wow",
        usual: GameFlavor::Retail,
    },
    Client {
        folder: "_forever_",
        product: "wowf",
        usual: GameFlavor::Forever,
    },
    Client {
        folder: "_classic_",
        product: "wow_classic",
        usual: GameFlavor::Mists,
    },
    Client {
        folder: "_anniversary_",
        product: "wow_anniversary",
        usual: GameFlavor::Tbc,
    },
    Client {
        folder: "_classic_era_",
        product: "wow_classic_era",
        usual: GameFlavor::ClassicEra,
    },
];

impl Client {
    /// The client whose folder is named `name`, in any case.
    pub fn named(name: &str) -> Option<&'static Self> {
        CLIENTS
            .iter()
            .find(|client| client.folder.eq_ignore_ascii_case(name))
    }

    /// The client an AddOns path belongs to. The client folder is the AddOns directory's
    /// grandparent (`<client>/Interface/AddOns`); only that component is considered, never
    /// other parts of the path.
    pub fn of_addons_dir(addons_dir: &Path) -> Option<&'static Self> {
        let rendered = addons_dir.to_string_lossy();
        let folder = rendered
            .split(['/', '\\'])
            .filter(|part| !part.is_empty())
            .rev()
            .nth(2)?;
        Self::named(folder)
    }

    /// Whether the folder's game can change with a patch. Such a folder's version is read
    /// from the install.
    fn changes_game(&self) -> bool {
        changes_with_patches(self.usual)
    }
}

/// Whether `game` is one a client folder moves on from with patches: the Classic games. A
/// Retail or WoW Forever folder always runs that game, so nothing needs to remember it.
pub(crate) fn changes_with_patches(game: GameFlavor) -> bool {
    !matches!(game, GameFlavor::Retail | GameFlavor::Forever)
}

/// What an AddOns path's install says about the game it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameDetection {
    /// A game LemonUp manages.
    Supported(GameFlavor),
    /// A client folder LemonUp manages, on a game version it has no rules for yet.
    Unsupported {
        /// The version the install reports (`6.0.1`), without the build number.
        version: String,
        /// The game the folder counts as until LemonUp knows the version: the one it last
        /// ran, or the one it usually runs.
        counts_as: GameFlavor,
    },
    /// Not the AddOns folder of a client LemonUp manages.
    NotAClient,
}

/// The game the AddOns folder at `addons_dir` belongs to. Reads the install's `.flavor.info`
/// and `.build.info` for a client whose game changes with patches. When they are missing or
/// can't be read, the folder counts as the game it last ran, or as its usual game, and a
/// version without rules reported earlier in this run still holds. Never fails.
pub fn detect_game(addons_dir: &Path) -> GameDetection {
    let Some(client) = Client::of_addons_dir(addons_dir) else {
        return GameDetection::NotAClient;
    };
    if !client.changes_game() {
        return GameDetection::Supported(client.usual);
    }
    let stand_in = || last_known_game(addons_dir).unwrap_or(client.usual);
    let Some(version) = installed_version(addons_dir, client) else {
        // The install can't say right now, as while a patch is being written. A version
        // without rules that it reported earlier in this run still holds: a failed read
        // never makes the folder a game LemonUp may work on.
        return match last_unknown_version(addons_dir) {
            Some(version) => GameDetection::Unsupported {
                version,
                counts_as: stand_in(),
            },
            None => GameDetection::Supported(stand_in()),
        };
    };
    match classic_flavor_for_version(version.major, version.minor) {
        Some(flavor) => {
            // What the install said now stands in for the rest of this run, should it stop
            // saying.
            remember_last_known_game(addons_dir, flavor);
            note_unknown_version(addons_dir, None);
            GameDetection::Supported(flavor)
        }
        None => {
            note_unknown_version(addons_dir, Some(&version.text));
            GameDetection::Unsupported {
                version: version.text,
                counts_as: stand_in(),
            }
        }
    }
}

/// The game the install itself says the AddOns folder at `addons_dir` runs. `None` when
/// nothing was read: a folder whose game never changes, install files that are missing or
/// can't be read, or a version LemonUp has no rules for.
pub fn game_the_install_reports(addons_dir: &Path) -> Option<GameFlavor> {
    let client = Client::of_addons_dir(addons_dir).filter(|client| client.changes_game())?;
    let version = installed_version(addons_dir, client)?;
    classic_flavor_for_version(version.major, version.minor)
}

/// The game each AddOns folder last ran, as its addon list recorded it. Kept for this run
/// only: the addon list is where it is stored.
static LAST_KNOWN_GAMES: Mutex<Vec<(PathBuf, GameFlavor)>> = Mutex::new(Vec::new());

/// Notes the game the AddOns folder at `addons_dir` ran when LemonUp last read its install.
/// [`detect_game`] counts the folder as that game while the install can't be read or reports
/// a version without rules, so a folder that moved on from its usual game is not taken for
/// it again.
pub fn remember_last_known_game(addons_dir: &Path, game: GameFlavor) {
    let mut games = LAST_KNOWN_GAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match games
        .iter_mut()
        .find(|(known, _)| same_addons_folder(known, addons_dir))
    {
        Some(entry) => entry.1 = game,
        None => games.push((addons_dir.to_path_buf(), game)),
    }
}

/// The same, for a game read from the addon list rather than from the install: it is only
/// taken when this run knows nothing of the folder yet, so a note from an earlier run never
/// replaces a game the install reported in this one.
pub fn assume_last_known_game(addons_dir: &Path, game: GameFlavor) {
    // Looked up and added under one lock, so a game the install reports on another thread
    // in between is never replaced.
    let mut games = LAST_KNOWN_GAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !games
        .iter()
        .any(|(known, _)| same_addons_folder(known, addons_dir))
    {
        games.push((addons_dir.to_path_buf(), game));
    }
}

fn last_known_game(addons_dir: &Path) -> Option<GameFlavor> {
    LAST_KNOWN_GAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|(known, _)| same_addons_folder(known, addons_dir))
        .map(|(_, game)| *game)
}

/// The version without rules each AddOns folder's install last reported in this run. A
/// version with rules reported since takes the folder off the list.
static LAST_UNKNOWN_VERSIONS: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());

/// Notes what the install of the AddOns folder at `addons_dir` just reported: a version
/// LemonUp has no rules for, or (`None`) one it knows.
fn note_unknown_version(addons_dir: &Path, version: Option<&str>) {
    let mut versions = LAST_UNKNOWN_VERSIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    versions.retain(|(known, _)| !same_addons_folder(known, addons_dir));
    if let Some(version) = version {
        versions.push((addons_dir.to_path_buf(), version.to_string()));
    }
}

fn last_unknown_version(addons_dir: &Path) -> Option<String> {
    LAST_UNKNOWN_VERSIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|(known, _)| same_addons_folder(known, addons_dir))
        .map(|(_, version)| version.clone())
}

/// A product's version as `.build.info` gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct InstalledVersion {
    major: u32,
    minor: u32,
    /// `major.minor.patch` as written, without the build number.
    text: String,
}

/// The Classic game that runs client version `major.minor`. `None` for a version LemonUp has
/// no rules for: a future expansion, or Titan Reforged (3.80 and later).
fn classic_flavor_for_version(major: u32, minor: u32) -> Option<GameFlavor> {
    match major {
        1 if minor < 60 => Some(GameFlavor::ClassicEra),
        2 => Some(GameFlavor::Tbc),
        3 if minor < 80 => Some(GameFlavor::Wrath),
        4 => Some(GameFlavor::Cata),
        5 => Some(GameFlavor::Mists),
        _ => None,
    }
}

/// The version of the product in `addons_dir`'s client folder, when the install says.
fn installed_version(addons_dir: &Path, client: &Client) -> Option<InstalledVersion> {
    let client_dir = addons_dir.parent()?.parent()?;
    let install_dir = client_dir.parent()?;
    let product = read_small_file(&client_dir.join(".flavor.info"))
        .and_then(|text| parse_flavor_info(&text))
        .unwrap_or_else(|| client.product.to_string());
    let build_info = read_small_file(&install_dir.join(".build.info"))?;
    parse_build_info_version(&build_info, &product)
}

/// The most of an info file LemonUp reads. Real ones are a few kilobytes.
const INFO_FILE_LIMIT: u64 = 1024 * 1024;

/// A small text file's content. `None` when it is missing, can't be read, is not a
/// regular file or is larger than [`INFO_FILE_LIMIT`]: the start of a file that was cut
/// off could end in half a line and name another product or version. Bytes that are not
/// UTF-8 are replaced, never an error.
fn read_small_file(path: &Path) -> Option<String> {
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(INFO_FILE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > INFO_FILE_LIMIT {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The product a `.flavor.info` names. The file is a header line (`Product Flavor!STRING:0`)
/// and then the product (`wow_classic_era`).
fn parse_flavor_info(text: &str) -> Option<String> {
    let mut lines = text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let header = lines.next()?;
    if !column_name(header).eq_ignore_ascii_case("Product Flavor") {
        return None;
    }
    let product = lines.next()?;
    let plain = !product.is_empty()
        && product.len() <= 64
        && product
            .chars()
            .all(|value| value.is_ascii_alphanumeric() || value == '_');
    plain.then(|| product.to_ascii_lowercase())
}

/// The version `.build.info` lists for `product`. The file is a table with `|` between
/// columns: a header row of `Name!TYPE:size` columns, then one row per installed product. A
/// row marked active wins when a product has several.
fn parse_build_info_version(text: &str, product: &str) -> Option<InstalledVersion> {
    let mut lines = text
        .trim_start_matches('\u{feff}')
        .lines()
        .filter(|line| !line.trim().is_empty());
    let header = lines
        .next()?
        .split('|')
        .map(column_name)
        .collect::<Vec<_>>();
    let column = |name: &str| {
        header
            .iter()
            .position(|column| column.eq_ignore_ascii_case(name))
    };
    let product_column = column("Product")?;
    let version_column = column("Version")?;
    let active_column = column("Active");

    let mut found = None;
    for line in lines {
        let cells = line.split('|').map(str::trim).collect::<Vec<_>>();
        if !cells
            .get(product_column)
            .is_some_and(|cell| cell.eq_ignore_ascii_case(product))
        {
            continue;
        }
        let Some(version) = cells
            .get(version_column)
            .and_then(|cell| parse_version(cell))
        else {
            continue;
        };
        let active = active_column
            .and_then(|index| cells.get(index))
            .is_some_and(|cell| *cell == "1");
        if active {
            return Some(version);
        }
        found.get_or_insert(version);
    }
    found
}

/// A column's name in an info file header: the part before `!TYPE:size`.
fn column_name(column: &str) -> &str {
    column.split('!').next().unwrap_or(column).trim()
}

/// A version as `.build.info` writes it: `major.minor.patch.build` (`5.5.4.70631`). The patch
/// and build are optional, and the build is left out of the text.
fn parse_version(value: &str) -> Option<InstalledVersion> {
    let mut parts = value.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let text = match parts.next().map(str::parse::<u32>) {
        Some(Ok(patch)) => format!("{major}.{minor}.{patch}"),
        Some(Err(_)) => return None,
        None => format!("{major}.{minor}"),
    };
    Some(InstalledVersion { major, minor, text })
}

/// What a name in a client folder is, when it is the game itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GameFile {
    /// A Windows executable, which is a file.
    Executable,
    /// A Mac app, which is a folder.
    App,
}

/// Whether a file or folder name in a client folder is the game itself, in any case. For
/// Retail and WoW Forever that is `Wow.exe`, its 64-bit or Arm build (Windows and Wine), or
/// `World of Warcraft.app` (macOS). A Classic client (`classic`) may also hold
/// `WowClassic.exe`, its builds, or `World of Warcraft Classic.app`. Launchers and other
/// tools don't count.
fn game_file(name: &str, classic: bool) -> Option<GameFile> {
    let name = name.to_ascii_lowercase();
    if let Some(stem) = name.strip_suffix(".exe") {
        let stem = stem
            .strip_suffix("-arm64")
            .or_else(|| stem.strip_suffix("arm64"))
            .or_else(|| stem.strip_suffix("-64"))
            .unwrap_or(stem);
        return (stem == "wow" || (classic && stem == "wowclassic"))
            .then_some(GameFile::Executable);
    }
    let stem = name.strip_suffix(".app")?;
    (stem == "world of warcraft" || (classic && stem == "world of warcraft classic"))
        .then_some(GameFile::App)
}

/// How many entries of the client folder `client_dir` are the game itself, by the rules of
/// the client the folder is named for. Zero when the folder can't be read.
pub(crate) fn game_files_in(client_dir: &Path) -> usize {
    let classic = client_dir
        .file_name()
        .and_then(|name| Client::named(&name.to_string_lossy()))
        .is_some_and(Client::changes_game);
    let Ok(entries) = fs::read_dir(client_dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            let path = entry.path();
            match game_file(&entry.file_name().to_string_lossy(), classic) {
                Some(GameFile::Executable) => path.is_file(),
                Some(GameFile::App) => path.is_dir(),
                None => false,
            }
        })
        .count()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use tempfile::tempdir;

    use super::{
        Client, GameDetection, GameFile, detect_game, game_file, game_files_in,
        parse_build_info_version, parse_flavor_info,
    };
    use crate::domain::GameFlavor;

    /// `.build.info` as Battle.net writes it, with one row per `(product, version)`.
    fn build_info(rows: &[(&str, &str)]) -> String {
        let mut text = String::from(
            "Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|CDN Key!HEX:16|Install Key!HEX:16|IM Size!DEC:4|CDN Path!STRING:0|CDN Hosts!STRING:0|CDN Servers!STRING:0|Tags!STRING:0|Armadillo!STRING:0|Last Activated!STRING:0|Version!STRING:0|KeyRing!HEX:16|Product!STRING:0\n",
        );
        for (product, version) in rows {
            text.push_str(&format!(
                "us|1|aa|bb|cc||tpr/wow|host.example|http://host.example/?maxhosts=4|Windows x86_64 US? enUS speech?:Windows x86_64 US? enUS text?|||{version}||{product}\n"
            ));
        }
        text
    }

    /// An install with one client folder. Returns its AddOns folder.
    fn install(root: &Path, folder: &str, flavor_info: Option<&str>, info: &str) -> PathBuf {
        let client_dir = root.join("World of Warcraft").join(folder);
        let addons = client_dir.join("Interface").join("AddOns");
        fs::create_dir_all(&addons).expect("addons");
        fs::write(root.join("World of Warcraft/.build.info"), info).expect("build info");
        if let Some(product) = flavor_info {
            fs::write(
                client_dir.join(".flavor.info"),
                format!("Product Flavor!STRING:0\n{product}\n"),
            )
            .expect("flavor info");
        }
        addons
    }

    #[test]
    fn knows_each_client_folder_in_any_case() {
        for (path, folder) in [
            (
                "/Applications/World of Warcraft/_retail_/Interface/AddOns",
                "_retail_",
            ),
            (
                r"D:\World of Warcraft\_FOREVER_\Interface\AddOns",
                "_forever_",
            ),
            ("/g/_classic_/Interface/AddOns/", "_classic_"),
            ("/g/_Classic_Era_/Interface/AddOns", "_classic_era_"),
            ("/g/_anniversary_/Interface/AddOns", "_anniversary_"),
        ] {
            assert_eq!(
                Client::of_addons_dir(Path::new(path)).map(|client| client.folder),
                Some(folder),
                "{path}"
            );
        }
        // Only the AddOns folder's grandparent counts, and only a folder LemonUp manages.
        for path in [
            "/x/_forever_/stuff/Interface/AddOns",
            "/x/_retail_/Interface/AddOns/Sub",
            "/x/_classic_ptr_/Interface/AddOns",
            "/x/_classic_titan_/Interface/AddOns",
            "/tmp/sandbox/Interface/AddOns",
            "AddOns",
        ] {
            assert_eq!(Client::of_addons_dir(Path::new(path)), None, "{path}");
        }
    }

    #[test]
    fn a_folder_without_install_files_runs_its_usual_game() {
        for (folder, flavor) in [
            ("_retail_", GameFlavor::Retail),
            ("_forever_", GameFlavor::Forever),
            ("_classic_", GameFlavor::Mists),
            ("_anniversary_", GameFlavor::Tbc),
            ("_classic_era_", GameFlavor::ClassicEra),
        ] {
            let path = format!("/nowhere/World of Warcraft/{folder}/Interface/AddOns");
            assert_eq!(
                detect_game(Path::new(&path)),
                GameDetection::Supported(flavor),
                "{folder}"
            );
        }
        assert_eq!(
            detect_game(Path::new("/nowhere/_ptr_/Interface/AddOns")),
            GameDetection::NotAClient
        );
    }

    #[test]
    fn the_install_says_which_game_a_folder_runs() {
        for (folder, product, version, flavor) in [
            ("_classic_", "wow_classic", "5.5.4.70631", GameFlavor::Mists),
            ("_classic_", "wow_classic", "4.4.2.60000", GameFlavor::Cata),
            (
                "_anniversary_",
                "wow_anniversary",
                "2.5.6.70577",
                GameFlavor::Tbc,
            ),
            // Anniversary moves on to Wrath of the Lich King in the same folder.
            (
                "_anniversary_",
                "wow_anniversary",
                "3.4.5.71000",
                GameFlavor::Wrath,
            ),
            (
                "_classic_era_",
                "wow_classic_era",
                "1.15.9.70576",
                GameFlavor::ClassicEra,
            ),
        ] {
            let temp = tempdir().expect("tempdir");
            let info = build_info(&[("wow", "12.1.7.71240"), (product, version)]);
            let addons = install(temp.path(), folder, Some(product), &info);
            assert_eq!(
                detect_game(&addons),
                GameDetection::Supported(flavor),
                "{folder} {version}"
            );
        }
    }

    #[test]
    fn a_version_without_rules_is_unsupported() {
        for (folder, product, version, text, usual) in [
            // The next Classic expansion.
            (
                "_classic_",
                "wow_classic",
                "6.0.1.80000",
                "6.0.1",
                GameFlavor::Mists,
            ),
            // Titan Reforged's version of Wrath.
            (
                "_anniversary_",
                "wow_anniversary",
                "3.80.2.70522",
                "3.80.2",
                GameFlavor::Tbc,
            ),
            // A Classic folder never runs Retail or WoW Forever.
            (
                "_classic_era_",
                "wow_classic_era",
                "12.1.7.71240",
                "12.1.7",
                GameFlavor::ClassicEra,
            ),
            (
                "_classic_era_",
                "wow_classic_era",
                "1.60.1.71139",
                "1.60.1",
                GameFlavor::ClassicEra,
            ),
        ] {
            let temp = tempdir().expect("tempdir");
            let addons = install(
                temp.path(),
                folder,
                Some(product),
                &build_info(&[(product, version)]),
            );
            assert_eq!(
                detect_game(&addons),
                GameDetection::Unsupported {
                    version: text.to_string(),
                    counts_as: usual,
                },
                "{folder} {version}"
            );
        }
    }

    /// While a patch is written the install may not say its version for a moment. A version
    /// without rules it reported earlier in this run still holds then, until the install
    /// reports a version with rules.
    #[test]
    fn a_version_without_rules_holds_while_the_install_cant_be_read() {
        let temp = tempdir().expect("tempdir");
        let build_info_file = temp.path().join("World of Warcraft/.build.info");
        let unreadable = || fs::write(&build_info_file, "").expect("empty build info");
        let addons = install(
            temp.path(),
            "_classic_",
            Some("wow_classic"),
            &build_info(&[("wow_classic", "5.5.4.70631")]),
        );
        // Nothing was said about a version without rules yet: the folder is its last game.
        assert_eq!(
            detect_game(&addons),
            GameDetection::Supported(GameFlavor::Mists)
        );
        unreadable();
        assert_eq!(
            detect_game(&addons),
            GameDetection::Supported(GameFlavor::Mists)
        );

        let unknown = GameDetection::Unsupported {
            version: "6.0.1".to_string(),
            counts_as: GameFlavor::Mists,
        };
        let info = build_info(&[("wow_classic", "6.0.1.80000")]);
        fs::write(&build_info_file, info).expect("build info");
        assert_eq!(detect_game(&addons), unknown);
        unreadable();
        assert_eq!(detect_game(&addons), unknown);
        fs::remove_file(&build_info_file).expect("remove build info");
        assert_eq!(detect_game(&addons), unknown);

        // A version with rules ends it, also for the next time the install can't say.
        let info = build_info(&[("wow_classic", "5.5.4.70631")]);
        fs::write(&build_info_file, info).expect("build info");
        assert_eq!(
            detect_game(&addons),
            GameDetection::Supported(GameFlavor::Mists)
        );
        unreadable();
        assert_eq!(
            detect_game(&addons),
            GameDetection::Supported(GameFlavor::Mists)
        );
    }

    #[test]
    fn retail_and_forever_never_read_the_install() {
        let temp = tempdir().expect("tempdir");
        // Even an install that reports nonsense for them.
        let info = build_info(&[("wow", "5.5.4.1"), ("wowf", "6.0.1.1")]);
        let retail = install(temp.path(), "_retail_", Some("wow"), &info);
        let forever = install(temp.path(), "_forever_", Some("wowf"), &info);
        assert_eq!(
            detect_game(&retail),
            GameDetection::Supported(GameFlavor::Retail)
        );
        assert_eq!(
            detect_game(&forever),
            GameDetection::Supported(GameFlavor::Forever)
        );
    }

    #[test]
    fn flavor_info_names_the_product_and_the_folder_stands_in_without_it() {
        let temp = tempdir().expect("tempdir");
        // The folder's own product is at 5.5.4, but its `.flavor.info` names another one.
        let info = build_info(&[("wow_classic", "5.5.4.70631"), ("wow_other", "4.4.2.1")]);
        let named = install(temp.path(), "_classic_", Some("wow_other"), &info);
        assert_eq!(
            detect_game(&named),
            GameDetection::Supported(GameFlavor::Cata)
        );

        let temp = tempdir().expect("tempdir");
        let unnamed = install(temp.path(), "_classic_", None, &info);
        assert_eq!(
            detect_game(&unnamed),
            GameDetection::Supported(GameFlavor::Mists)
        );
    }

    #[test]
    fn install_files_that_say_nothing_useful_fall_back_to_the_usual_game() {
        let usual = GameDetection::Supported(GameFlavor::Tbc);
        for info in [
            "",
            "build",
            // No row for the product.
            &build_info(&[("wow", "12.1.7.71240")]),
            // A product that isn't fully installed has no version yet.
            &build_info(&[("wow_anniversary", "")]),
            &build_info(&[("wow_anniversary", "soon")]),
            // An old table without a Product column.
            "Branch!STRING:0|Version!STRING:0\nus|3.4.5.1\n",
        ] {
            let temp = tempdir().expect("tempdir");
            let addons = install(temp.path(), "_anniversary_", Some("wow_anniversary"), info);
            assert_eq!(detect_game(&addons), usual, "{info:?}");
        }

        // A `.build.info` that is a folder, and one that isn't text.
        let temp = tempdir().expect("tempdir");
        let addons = install(temp.path(), "_anniversary_", None, "");
        let build_info_path = temp.path().join("World of Warcraft/.build.info");
        fs::remove_file(&build_info_path).expect("remove");
        fs::create_dir(&build_info_path).expect("folder");
        assert_eq!(detect_game(&addons), usual);
        fs::remove_dir(&build_info_path).expect("remove folder");
        fs::write(&build_info_path, [0xff, 0xfe, 0x00, 0x7c, 0x0a, 0xff]).expect("bytes");
        assert_eq!(detect_game(&addons), usual);
    }

    /// A read that fails after one that worked in the same run: the folder keeps the game
    /// the install just said, with nothing noted by the addon list yet.
    #[test]
    fn a_folder_keeps_the_game_its_install_said_earlier_in_this_run() {
        let temp = tempdir().expect("tempdir");
        let addons = install(
            temp.path(),
            "_anniversary_",
            Some("wow_anniversary"),
            &build_info(&[("wow_anniversary", "3.4.5.65000")]),
        );
        assert_eq!(
            detect_game(&addons),
            GameDetection::Supported(GameFlavor::Wrath)
        );

        // The launcher is rewriting the file.
        fs::remove_file(temp.path().join("World of Warcraft/.build.info")).expect("remove");
        assert_eq!(
            detect_game(&addons),
            GameDetection::Supported(GameFlavor::Wrath)
        );
    }

    #[test]
    fn a_folder_the_install_says_nothing_about_counts_as_the_game_it_last_ran() {
        let temp = tempdir().expect("tempdir");
        let addons = install(temp.path(), "_anniversary_", Some("wow_anniversary"), "");
        let build_info_path = temp.path().join("World of Warcraft/.build.info");
        let write = |version: &str| {
            fs::write(
                &build_info_path,
                build_info(&[("wow_anniversary", version)]),
            )
            .expect("build info");
        };

        // Never seen running a game: the folder's usual one.
        fs::remove_file(&build_info_path).expect("remove");
        assert_eq!(
            detect_game(&addons),
            GameDetection::Supported(GameFlavor::Tbc)
        );
        assert_eq!(super::game_the_install_reports(&addons), None);

        // It ran Wrath when LemonUp last read the install.
        super::remember_last_known_game(&addons, GameFlavor::Wrath);
        assert_eq!(
            detect_game(&addons),
            GameDetection::Supported(GameFlavor::Wrath)
        );

        // A version without rules: still counted as the game it last ran.
        write("6.0.1.80000");
        assert_eq!(
            detect_game(&addons),
            GameDetection::Unsupported {
                version: "6.0.1".to_string(),
                counts_as: GameFlavor::Wrath,
            }
        );
        assert_eq!(super::game_the_install_reports(&addons), None);

        // A note from the addon list doesn't replace what this run already knows.
        super::assume_last_known_game(&addons, GameFlavor::Cata);
        assert_eq!(
            detect_game(&addons),
            GameDetection::Unsupported {
                version: "6.0.1".to_string(),
                counts_as: GameFlavor::Wrath,
            }
        );

        // What the install says always wins.
        write("2.5.6.70577");
        assert_eq!(
            detect_game(&addons),
            GameDetection::Supported(GameFlavor::Tbc)
        );
        assert_eq!(
            super::game_the_install_reports(&addons),
            Some(GameFlavor::Tbc)
        );

        // Another folder of the same install is not this one.
        let other = install(temp.path(), "_classic_", Some("wow_classic"), "");
        assert_eq!(
            detect_game(&other),
            GameDetection::Supported(GameFlavor::Mists)
        );
        // A folder whose game never changes reports nothing and remembers nothing.
        let retail = install(temp.path(), "_retail_", Some("wow"), "");
        super::remember_last_known_game(&retail, GameFlavor::Mists);
        assert_eq!(
            detect_game(&retail),
            GameDetection::Supported(GameFlavor::Retail)
        );
        assert_eq!(super::game_the_install_reports(&retail), None);
    }

    #[test]
    fn an_info_file_over_the_limit_is_not_read() {
        let limit = usize::try_from(super::INFO_FILE_LIMIT).expect("limit");
        let header = "Branch!STRING:0|Active!DEC:1|Version!STRING:0|Product!STRING:0\n";
        // Classic Era's row, placed so that the limit cuts its product to `wow_classic`.
        let cut = "us|1|1.15.9.1|wow_classic";
        let filler_row = "|1|12.1.7.1|wow\n";
        let filler = "u".repeat(limit - header.len() - filler_row.len() - cut.len());
        let table = format!("{header}{filler}{filler_row}{cut}_era\n");
        assert_eq!(
            &table[..limit],
            format!("{header}{filler}{filler_row}{cut}")
        );

        let temp = tempdir().expect("tempdir");
        let addons = install(temp.path(), "_classic_", Some("wow_classic"), &table);
        // The folder's usual game, not Classic Era from half a line.
        assert_eq!(
            detect_game(&addons),
            GameDetection::Supported(GameFlavor::Mists)
        );

        // A file of exactly the limit is read whole.
        let row = "us|1|4.4.2.1|wow_classic\n";
        let filler = "u".repeat(limit - header.len() - filler_row.len() - row.len());
        let table = format!("{header}{filler}{filler_row}{row}");
        assert_eq!(table.len(), limit);
        let temp = tempdir().expect("tempdir");
        let addons = install(temp.path(), "_classic_", Some("wow_classic"), &table);
        assert_eq!(
            detect_game(&addons),
            GameDetection::Supported(GameFlavor::Cata)
        );

        // One byte over the limit, with the folder's own row whole at the start: the file
        // is not read at all, so the row doesn't count either.
        let table = format!("{header}{row}{filler}u{filler_row}");
        assert_eq!(table.len(), limit + 1);
        let temp = tempdir().expect("tempdir");
        let addons = install(temp.path(), "_classic_", Some("wow_classic"), &table);
        assert_eq!(
            detect_game(&addons),
            GameDetection::Supported(GameFlavor::Mists)
        );
    }

    #[test]
    fn build_info_rows_are_matched_by_product_and_an_active_row_wins() {
        let text = "Branch!STRING:0|Active!DEC:1|Version!STRING:0|Product!STRING:0\r\n\
                    eu|0|4.4.2.1|wow_classic\r\n\
                    us|1|5.5.4.70631|WOW_CLASSIC\r\n\
                    us|1|12.1.7.71240|wow\r\n";
        let version = parse_build_info_version(text, "wow_classic").expect("version");
        assert_eq!((version.major, version.minor), (5, 5));
        assert_eq!(version.text, "5.5.4");
        assert_eq!(
            parse_build_info_version(text, "wow").expect("retail").text,
            "12.1.7"
        );
        assert_eq!(parse_build_info_version(text, "wowt"), None);
        // Without an active row, the first one with a version.
        let inactive =
            "Active!DEC:1|Version!STRING:0|Product!STRING:0\n0||p\n0|2.5.6|p\n0|3.4.5|p\n";
        assert_eq!(
            parse_build_info_version(inactive, "p").expect("p").text,
            "2.5.6"
        );
    }

    #[test]
    fn flavor_info_is_a_header_and_a_plain_product_name() {
        assert_eq!(
            parse_flavor_info("Product Flavor!STRING:0\nwowf\n").as_deref(),
            Some("wowf")
        );
        assert_eq!(
            parse_flavor_info("\u{feff}Product Flavor!STRING:0\r\n\r\n  WoW_Classic_Era \r\n")
                .as_deref(),
            Some("wow_classic_era")
        );
        for text in [
            "",
            "flavor",
            "wow",
            "Product Flavor!STRING:0\n",
            "Something Else!STRING:0\nwow\n",
            "Product Flavor!STRING:0\n../wow\n",
            "Product Flavor!STRING:0\nwow|1\n",
        ] {
            assert_eq!(parse_flavor_info(text), None, "{text:?}");
        }
    }

    #[test]
    fn game_files_are_the_clients_own_executables_and_apps() {
        for name in [
            "Wow.exe",
            "WOW.EXE",
            "Wow-64.exe",
            "Wow-ARM64.exe",
            "WowArm64.exe",
        ] {
            assert_eq!(game_file(name, false), Some(GameFile::Executable), "{name}");
            assert_eq!(game_file(name, true), Some(GameFile::Executable), "{name}");
        }
        for name in [
            "WowClassic.exe",
            "wowclassic-arm64.exe",
            "WowClassic-64.exe",
        ] {
            assert_eq!(game_file(name, true), Some(GameFile::Executable), "{name}");
            assert_eq!(game_file(name, false), None, "{name}");
        }
        assert_eq!(
            game_file("World of Warcraft.app", false),
            Some(GameFile::App)
        );
        assert_eq!(
            game_file("world of warcraft classic.app", true),
            Some(GameFile::App)
        );
        assert_eq!(game_file("World of Warcraft Classic.app", false), None);
        for name in [
            "World of Warcraft Launcher.exe",
            "World of Warcraft Launcher.app",
            "BlizzardError.exe",
            "WowVoiceProxy.exe",
            "WowClassicT.exe",
            "Wowser.exe",
            "Wow.exe.bak",
            "Battle.net.app",
            "exe",
            "",
        ] {
            assert_eq!(game_file(name, true), None, "{name}");
        }
    }

    #[test]
    fn game_files_count_files_for_executables_and_folders_for_apps() {
        let temp = tempdir().expect("tempdir");
        let classic = temp.path().join("_classic_era_");
        assert_eq!(game_files_in(&classic), 0);
        fs::create_dir(&classic).expect("client");
        fs::write(classic.join("WowClassic.exe"), "game").expect("exe");
        fs::create_dir(classic.join("World of Warcraft Classic.app")).expect("app");
        // The wrong kind of entry for its name.
        fs::create_dir(classic.join("Wow.exe")).expect("folder named like an exe");
        fs::write(classic.join("World of Warcraft.app"), "file").expect("file named app");
        fs::write(classic.join("World of Warcraft Launcher.exe"), "launcher").expect("tool");
        assert_eq!(game_files_in(&classic), 2);

        // Retail and WoW Forever only run their own executable.
        let retail = temp.path().join("_RETAIL_");
        fs::create_dir(&retail).expect("client");
        fs::write(retail.join("WowClassic.exe"), "other game").expect("exe");
        assert_eq!(game_files_in(&retail), 0);
        fs::write(retail.join("wow.exe"), "game").expect("exe");
        assert_eq!(game_files_in(&retail), 1);
    }
}
