//! Addon pictures, the parts that need no network: where each source's answer
//! keeps an addon's picture, the initials of the box drawn where there is none,
//! and the files that keep pictures between runs.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// A picture is downloaded again once it is this old.
pub const PICTURE_KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// A source that had no picture for an addon is asked again after this.
pub const MISSING_KEEP: Duration = Duration::from_secs(24 * 60 * 60);
/// WoWInterface's file list with its pictures is downloaded again after this.
pub const WOWI_LIST_KEEP: Duration = Duration::from_secs(24 * 60 * 60);
/// The name of the kept WoWInterface file list in the pictures folder.
pub const WOWI_LIST_FILE: &str = "wowinterface-v3-filelist.json";
/// A file of the pictures folder written this long ago goes at the next start: the picture
/// of an addon not shown for a month. Shown pictures are written again every week.
pub const PRUNE_AFTER: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// A half-written file this old was left by a LemonUp that stopped while writing it.
const PARTIAL_KEEP: Duration = Duration::from_secs(60 * 60);

/// The letters in the box drawn where an addon has no picture: the first
/// letters of its first two words ("DB" for Deadly Boss Mods, "EW" for
/// ElvUI_WindTools), the first two capitals of a single CamelCase word ("WA"
/// for WeakAuras), else its first two letters ("De" for Details). "?" when the
/// name has no letter or digit.
pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|letter: char| letter.is_whitespace() || letter == '_' || letter == '-')
        .filter(|word| word.chars().next().is_some_and(char::is_alphanumeric))
        .collect();
    let mut out = String::new();
    match words.as_slice() {
        [] => {}
        [word] => {
            let capitals: Vec<char> = word.chars().filter(char::is_ascii_uppercase).collect();
            let second_is_capital = word.chars().nth(1).is_some_and(|c| c.is_ascii_uppercase());
            if capitals.len() >= 2 && !second_is_capital {
                out.extend(capitals.iter().take(2));
            } else {
                let mut letters = word.chars();
                out.extend(letters.next().map(|letter| letter.to_ascii_uppercase()));
                out.extend(
                    letters
                        .next()
                        .filter(|letter| letter.is_alphanumeric())
                        .map(|letter| letter.to_ascii_lowercase()),
                );
            }
        }
        [first, second, ..] => {
            for word in [first, second] {
                out.extend(
                    word.chars()
                        .next()
                        .map(|letter| letter.to_ascii_uppercase()),
                );
            }
        }
    }
    if out.is_empty() {
        out.push('?');
    }
    out
}

/// The first picture of every addon in WoWInterface's v3 file list, by addon
/// id: its first full-size picture, else its first small one. Addons without
/// any are left out. An error when the list isn't a list of addons, or has none:
/// that says nothing about any addon's picture.
pub fn wowi_pictures(json: &[u8]) -> Result<HashMap<String, String>, String> {
    let unreadable = || "WoWInterface sent a file list LemonUp can't read".to_string();
    let Ok(serde_json::Value::Array(items)) = serde_json::from_slice(json) else {
        return Err(unreadable());
    };
    if items.is_empty() {
        return Err(unreadable());
    };
    let mut pictures = HashMap::new();
    let mut addons = 0;
    for item in &items {
        let id = match item.get("UID") {
            Some(serde_json::Value::String(id)) => id.trim().to_string(),
            Some(serde_json::Value::Number(id)) => id.to_string(),
            _ => continue,
        };
        addons += 1;
        let first = |field: &str| {
            item.get(field)
                .and_then(serde_json::Value::as_array)
                .and_then(|list| list.iter().find_map(web_address))
        };
        if let Some(url) = first("UIIMGs").or_else(|| first("UIIMG_Thumbs")) {
            pictures.insert(id, url);
        }
    }
    if addons == 0 {
        return Err(unreadable());
    }
    Ok(pictures)
}

/// The square logo of the TukUI addon `slug` in TukUI's addon list, `None` when it has
/// none. An error when the list isn't a list of addons, or has none: that says nothing
/// about any addon's logo.
pub fn tukui_logo(json: &[u8], slug: &str) -> Result<Option<String>, String> {
    let unreadable = || "TukUI sent an addon list LemonUp can't read".to_string();
    let Ok(serde_json::Value::Array(addons)) = serde_json::from_slice(json) else {
        return Err(unreadable());
    };
    let slug_of = |addon: &serde_json::Value| {
        addon
            .get("slug")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    if !addons.iter().any(|addon| slug_of(addon).is_some()) {
        return Err(unreadable());
    }
    Ok(addons
        .iter()
        .find(|addon| slug_of(addon).is_some_and(|value| value.eq_ignore_ascii_case(slug)))
        .and_then(|addon| addon.get("logo_square_url").and_then(web_address)))
}

/// `value` when it is an https address.
fn web_address(value: &serde_json::Value) -> Option<String> {
    let text = value.as_str()?.trim();
    text.starts_with("https://").then(|| text.to_string())
}

/// What the pictures folder holds for one addon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    /// The picture's file, and whether it is old enough to download again.
    Picture { bytes: Vec<u8>, stale: bool },
    /// The source had no picture when it was last asked, recently.
    Missing,
    /// Nothing, or a note of a missing picture that is too old to trust.
    Nothing,
}

/// The pictures kept between runs, one file per addon, in the cache folder all
/// games share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PictureStore {
    dir: PathBuf,
}

impl PictureStore {
    pub fn new(cache_dir: &Path) -> Self {
        Self {
            dir: cache_dir.join("pictures"),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// What is kept for `key` at `now`. A key that isn't a safe file name
    /// never names a file.
    pub fn read(&self, key: &str, now: SystemTime) -> Kept {
        if !safe_key(key) {
            return Kept::Nothing;
        }
        let picture = self.dir.join(format!("{key}.img"));
        if let Ok(bytes) = fs::read(&picture) {
            return Kept::Picture {
                bytes,
                stale: !fresh(&picture, PICTURE_KEEP, now),
            };
        }
        if fresh(&self.dir.join(format!("{key}.none")), MISSING_KEEP, now) {
            return Kept::Missing;
        }
        Kept::Nothing
    }

    /// Keeps `bytes` as `key`'s picture, in place of a note that it had none.
    pub fn write_picture(&self, key: &str, bytes: &[u8]) -> io::Result<()> {
        let path = self.path(key, "img")?;
        fs::create_dir_all(&self.dir)?;
        write_whole(&path, bytes)?;
        remove_if_there(&self.dir.join(format!("{key}.none")))
    }

    /// Notes that the source has no picture for `key`. A picture kept from
    /// before goes: the author took it away.
    pub fn write_missing(&self, key: &str) -> io::Result<()> {
        let path = self.path(key, "none")?;
        fs::create_dir_all(&self.dir)?;
        fs::write(&path, b"")?;
        remove_if_there(&self.dir.join(format!("{key}.img")))
    }

    /// Removes LemonUp's own files nobody wrote for `PRUNE_AFTER` before `now`, notes of
    /// missing pictures too old to trust, and half-written files left behind, so the folder
    /// doesn't grow forever. A file whose age can't be read, or that reads as written after
    /// `now` (a clock set back), stays. How many went.
    pub fn prune(&self, now: SystemTime) -> usize {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return 0;
        };
        let mut removed = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let extension = path.extension().and_then(|extension| extension.to_str());
            let keep = match extension {
                Some("partial") => PARTIAL_KEEP,
                Some("none") => MISSING_KEEP,
                Some("img") => PRUNE_AFTER,
                _ if path.file_name().is_some_and(|name| name == WOWI_LIST_FILE) => PRUNE_AFTER,
                _ => continue,
            };
            let old = fs::metadata(&path)
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age >= keep);
            if old && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        removed
    }

    /// A file of the store that isn't an addon's picture, such as a kept list.
    pub fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn path(&self, key: &str, extension: &str) -> io::Result<PathBuf> {
        if !safe_key(key) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a picture name",
            ));
        }
        Ok(self.dir.join(format!("{key}.{extension}")))
    }
}

/// Whether the file at `path` was written less than `keep` before `now`.
pub fn fresh(path: &Path, keep: Duration, now: SystemTime) -> bool {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .is_some_and(|modified| match now.duration_since(modified) {
            Ok(age) => age < keep,
            // Written a moment after `now`, or by a clock a little ahead: just written. Far in
            // the future is a wrong clock, and the file would never be asked for again.
            Err(ahead) => ahead.duration() <= FUTURE_SLACK,
        })
}

/// How far ahead of now a file's time may be and still read as just written.
const FUTURE_SLACK: Duration = Duration::from_secs(60);

/// Writes the whole file or leaves the old one: a run that stops halfway never
/// leaves half a picture.
pub fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let partial = partial_path(path);
    let written = fs::write(&partial, bytes).and_then(|()| fs::rename(&partial, path));
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written
}

/// A file of its own to write `path` into first: two LemonUps writing the same file never
/// write into one half-written file.
fn partial_path(path: &Path) -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    path.with_extension(format!("{}-{next}.partial", std::process::id()))
}

fn remove_if_there(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Keys are made of lowercase letters, digits, `-` and `_`, so one can never
/// name a file outside the store.
fn safe_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 120
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The key of a source's addon id: the id lowercased, with anything but
/// letters, digits, `-` and `_` left out. `None` when nothing is left.
pub fn picture_key(source: &str, id: &str) -> Option<String> {
    let id: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let key = format!("{source}-{id}");
    (!id.is_empty() && safe_key(&key)).then_some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_write_goes_through_a_file_of_its_own() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("wowi-list.json");
        let first = partial_path(&path);
        let second = partial_path(&path);
        assert_ne!(first, second);
        assert_eq!(first.parent(), Some(dir.path()));
        write_whole(&path, b"[]").expect("write");
        assert_eq!(fs::read(&path).expect("read"), b"[]");
        let left: Vec<_> = fs::read_dir(dir.path()).expect("list").collect();
        assert_eq!(left.len(), 1);
    }

    #[test]
    fn initials_take_two_words_camel_case_or_two_letters() {
        assert_eq!(initials("Deadly Boss Mods"), "DB");
        assert_eq!(initials("ElvUI_WindTools"), "EW");
        assert_eq!(initials("WeakAuras"), "WA");
        assert_eq!(initials("Details"), "De");
        assert_eq!(initials("ElvUI"), "EU");
        assert_eq!(initials("Details! Damage Meter"), "DD");
        assert_eq!(initials("HandyNotes: Midnight Treasures"), "HM");
        assert_eq!(initials("x"), "X");
        assert_eq!(initials("!!"), "?");
        assert_eq!(initials(""), "?");
    }

    #[test]
    fn wowi_pictures_take_the_first_full_picture_then_the_small_one() {
        let json = br#"[
            {"UID":"29","UIIMG_Thumbs":["https://cdn-wow.mmoui.com/preview/tiny/pvw29.jpg"],
             "UIIMGs":["https://cdn-wow.mmoui.com/preview/pvw29.jpg"]},
            {"UID":8814,"UIIMG_Thumbs":["https://cdn-wow.mmoui.com/preview/tiny/pvw20498.png"],
             "UIIMGs":[]},
            {"UID":"5","UIIMG_Thumbs":[],"UIIMGs":null},
            {"UID":"6","UIIMGs":["http://example.com/a.png"]},
            {"UIName":"no id"}
        ]"#;
        let pictures = wowi_pictures(json).expect("a list");
        assert_eq!(
            pictures.get("29").map(String::as_str),
            Some("https://cdn-wow.mmoui.com/preview/pvw29.jpg")
        );
        assert_eq!(
            pictures.get("8814").map(String::as_str),
            Some("https://cdn-wow.mmoui.com/preview/tiny/pvw20498.png")
        );
        assert!(!pictures.contains_key("5"));
        // Only https addresses are taken.
        assert!(!pictures.contains_key("6"));
        assert_eq!(pictures.len(), 2);
        // An error page, a broken download or an empty list says nothing about pictures.
        assert!(wowi_pictures(b"{\"ERROR\":\"x\"}").is_err());
        assert!(wowi_pictures(b"not json").is_err());
        assert!(wowi_pictures(b"[]").is_err());
        // So does a list of something other than addons.
        assert!(wowi_pictures(br#"[{"ERROR":"x"}]"#).is_err());
    }

    #[test]
    fn tukui_logo_is_the_square_logo_of_the_slug() {
        let json = br#"[
            {"slug":"elvui","logo_url":"https://storage.tukui.org/ElvUI-Logo.png",
             "logo_square_url":"https://storage.tukui.org/ElvUI-Logo-Square.png"},
            {"slug":"tukui","logo_square_url":""}
        ]"#;
        assert_eq!(
            tukui_logo(json, "ElvUI"),
            Ok(Some(
                "https://storage.tukui.org/ElvUI-Logo-Square.png".to_string()
            ))
        );
        assert_eq!(tukui_logo(json, "tukui"), Ok(None));
        assert_eq!(tukui_logo(json, "other"), Ok(None));
        assert!(tukui_logo(b"{}", "elvui").is_err());
        // An empty list, or one of something other than addons, says nothing about logos.
        assert!(tukui_logo(b"[]", "elvui").is_err());
        assert!(tukui_logo(br#"[{"error":"busy"}]"#, "elvui").is_err());
    }

    #[test]
    fn files_not_written_for_a_month_go_and_so_do_half_written_ones() {
        let temp = tempfile::tempdir().expect("temp");
        let store = PictureStore::new(temp.path());
        store.write_picture("wago-new", b"png").expect("write");
        store.write_picture("wago-old", b"png").expect("write");
        store.write_missing("tukui-gone").expect("write");
        let left = store.dir().join("wago-new.123-0.partial");
        fs::write(&left, b"half").expect("write");
        let now = SystemTime::now();
        let set_age = |name: &str, age: Duration| {
            let file = fs::File::options()
                .write(true)
                .open(store.dir().join(name))
                .expect("open");
            file.set_modified(now - age).expect("set time");
        };
        set_age("wago-old.img", PRUNE_AFTER + Duration::from_secs(60));
        set_age("tukui-gone.none", MISSING_KEEP + Duration::from_secs(60));

        // A partial being written right now stays.
        assert_eq!(store.prune(now), 2);
        assert!(left.exists());
        assert!(store.dir().join("wago-new.img").exists());
        assert!(!store.dir().join("wago-old.img").exists());
        assert!(!store.dir().join("tukui-gone.none").exists());

        set_age(
            "wago-new.123-0.partial",
            PARTIAL_KEEP + Duration::from_secs(60),
        );
        assert_eq!(store.prune(now), 1);
        assert!(!left.exists());
        // A folder that isn't there has nothing to remove.
        assert_eq!(PictureStore::new(&temp.path().join("none")).prune(now), 0);

        // A clock set back makes every file look written in the future: they all stay. So do
        // files that aren't LemonUp's.
        let other = store.dir().join("notes.txt");
        fs::write(&other, b"mine").expect("write");
        set_age("notes.txt", PRUNE_AFTER + Duration::from_secs(60));
        let set_back = now - PRUNE_AFTER - PRUNE_AFTER;
        assert_eq!(store.prune(set_back), 0);
        assert!(store.dir().join("wago-new.img").exists());
        assert_eq!(store.prune(now), 0);
        assert!(other.exists());
    }

    #[test]
    fn a_write_that_fails_leaves_no_half_written_file() {
        let temp = tempfile::tempdir().expect("temp");
        // A folder where the file goes: the write succeeds, putting it in place fails.
        let target = temp.path().join("taken");
        fs::create_dir(&target).expect("dir");
        fs::write(target.join("inside"), b"x").expect("write");
        assert!(write_whole(&target, b"bytes").is_err());
        let names: Vec<_> = fs::read_dir(temp.path())
            .expect("list")
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(names, ["taken"], "{names:?}");
    }

    #[test]
    fn keys_are_safe_file_names() {
        assert_eq!(
            picture_key("wago", "VBNBxKx5").as_deref(),
            Some("wago-vbnbxkx5")
        );
        assert_eq!(
            picture_key("github", "../../etc").as_deref(),
            Some("github-etc")
        );
        assert_eq!(picture_key("wago", "/.."), None);
    }

    #[test]
    fn the_store_keeps_pictures_and_notes_of_missing_ones() {
        let temp = tempfile::tempdir().expect("temp");
        let store = PictureStore::new(temp.path());
        let now = SystemTime::now();
        assert_eq!(store.read("wago-a", now), Kept::Nothing);

        store.write_picture("wago-a", b"png").expect("write");
        assert_eq!(
            store.read("wago-a", now),
            Kept::Picture {
                bytes: b"png".to_vec(),
                stale: false
            }
        );
        // A week on it is downloaded again, and shown meanwhile.
        assert_eq!(
            store.read("wago-a", now + PICTURE_KEEP + Duration::from_secs(1)),
            Kept::Picture {
                bytes: b"png".to_vec(),
                stale: true
            }
        );

        // Read with a time from just before it was written: still fresh.
        assert!(fresh(
            &store.dir().join("wago-a.img"),
            PICTURE_KEEP,
            now - Duration::from_secs(5)
        ));
        // From a clock far ahead: stale, so it is asked for again.
        assert!(!fresh(
            &store.dir().join("wago-a.img"),
            PICTURE_KEEP,
            now - Duration::from_secs(24 * 60 * 60)
        ));

        // The author took the picture away.
        store.write_missing("wago-a").expect("missing");
        assert_eq!(store.read("wago-a", now), Kept::Missing);
        // A day on the source is asked again.
        assert_eq!(
            store.read("wago-a", now + MISSING_KEEP + Duration::from_secs(1)),
            Kept::Nothing
        );

        // A picture again replaces the note.
        store.write_picture("wago-a", b"new").expect("write");
        assert!(matches!(store.read("wago-a", now), Kept::Picture { .. }));

        // A key that isn't a safe name never touches a file.
        assert!(store.write_picture("../x", b"png").is_err());
        assert_eq!(store.read("../x", now), Kept::Nothing);
    }
}
