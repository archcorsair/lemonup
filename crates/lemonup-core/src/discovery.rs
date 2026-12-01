//! What Install suggests before anything is typed: WoWInterface's most downloaded addons of
//! the last month, and how two lists are told to name the same addon. It needs no network.

use crate::find::WowiFile;

/// How many of WoWInterface's addons Install suggests.
pub const WOWI_POPULAR_COUNT: usize = 20;

/// The `count` files downloaded most in the last month, libraries left out. A file without a
/// monthly count comes last. Files with the same count keep the list's order.
pub fn popular_wowi(files: &[WowiFile], count: usize) -> Vec<WowiFile> {
    let mut addons: Vec<&WowiFile> = files.iter().filter(|file| !file.library).collect();
    addons.sort_by_key(|file| std::cmp::Reverse(file.downloads_monthly.unwrap_or(0)));
    addons.into_iter().take(count).cloned().collect()
}

/// An addon's name as two lists are compared by: its letters and digits, lowercase. "Deadly
/// Boss Mods" and "DeadlyBossMods" are the same; an empty key matches nothing.
pub fn name_key(name: &str) -> String {
    name.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether two names are the same addon's.
pub fn same_name(left: &str, right: &str) -> bool {
    let key = name_key(left);
    !key.is_empty() && key == name_key(right)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(id: &str, monthly: Option<u64>, library: bool) -> WowiFile {
        WowiFile {
            id: id.to_string(),
            title: id.to_string(),
            version: "1".to_string(),
            author: None,
            folders: Vec::new(),
            downloads: None,
            downloads_monthly: monthly,
            library,
        }
    }

    #[test]
    fn popular_wowinterface_addons_are_the_most_downloaded_this_month_without_libraries() {
        let files = vec![
            file("few", Some(3), false),
            file("lib", Some(900), true),
            file("most", Some(500), false),
            file("none", None, false),
            file("tie-a", Some(40), false),
            file("tie-b", Some(40), false),
        ];
        let ids = |count| -> Vec<String> {
            popular_wowi(&files, count)
                .into_iter()
                .map(|file| file.id)
                .collect()
        };
        assert_eq!(ids(10), ["most", "tie-a", "tie-b", "few", "none"]);
        assert_eq!(ids(2), ["most", "tie-a"]);
    }

    #[test]
    fn names_match_without_case_spaces_or_punctuation() {
        assert!(same_name("Deadly Boss Mods", "DeadlyBossMods"));
        assert!(same_name("What's Training?", "whats training"));
        assert!(!same_name("BigWigs", "LittleWigs"));
        assert!(!same_name("---", "!!!"));
    }
}
