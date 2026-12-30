//! `lemonup backup`: the backup of your game settings that was made.

use std::path::PathBuf;

use serde::Serialize;

use super::{INDENT, Paint, Report};

/// What `lemonup backup` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BackupReport {
    #[serde(serialize_with = "super::lossy_path_buf")]
    archive: PathBuf,
    /// How many backups of this game are kept. Making one removes the oldest past it.
    retention: u16,
}

impl BackupReport {
    pub(crate) fn new(archive: PathBuf, retention: u16) -> Self {
        Self { archive, retention }
    }
}

impl Report for BackupReport {
    fn command(&self) -> &'static str {
        "backup"
    }

    fn human(&self, paint: Paint) -> Vec<String> {
        vec![
            format!(
                "{} {} {}",
                paint.done(),
                paint.text("Made a backup of your game settings:"),
                paint.path(&self.archive)
            ),
            format!(
                "{INDENT}{}",
                paint.text(&format!("Keeping the newest {}", self.retention))
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::BackupReport;
    use crate::output::tests::json_document;
    use crate::output::{Paint, Report};
    use crate::theme::Symbols;

    fn report() -> BackupReport {
        BackupReport::new(
            PathBuf::from("/data/backups/retail/WTF-2026-12-30-0600.zip"),
            5,
        )
    }

    #[test]
    fn the_lines_name_the_backup_and_how_many_are_kept() {
        assert_eq!(
            report().human(Paint::PLAIN),
            [
                "✓ Made a backup of your game settings: /data/backups/retail/WTF-2026-12-30-0600.zip",
                "  Keeping the newest 5",
            ]
        );
        assert!(
            report().human(Paint::PLAIN.with_symbols(Symbols::SIMPLE))[0].starts_with("ok Made")
        );
    }

    #[test]
    fn the_json_document_has_the_archive_and_the_retention() {
        assert_eq!(
            json_document(
                &report(),
                Some(Path::new("/games/wow/_retail_/Interface/AddOns")),
                &[]
            ),
            concat!(
                r#"{"schema":1,"command":"backup","profile":"default","#,
                r#""addon_dir":"/games/wow/_retail_/Interface/AddOns","#,
                r#""archive":"/data/backups/retail/WTF-2026-12-30-0600.zip","#,
                r#""retention":5,"warnings":[]}"#,
                "\n"
            )
        );
    }
}
