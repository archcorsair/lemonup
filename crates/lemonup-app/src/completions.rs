//! `lemonup completions`: the script that lets a shell complete LemonUp's commands and flags.

use std::io::Write;

use clap::builder::PossibleValuesParser;
use clap::{Command, CommandFactory, ValueEnum};
use clap_complete::{Generator, Shell, generate};
use lemonup_core::find::FindSource;

use crate::cli::Cli;

/// What `lemonup completions` writes a script for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CompletionShell {
    Bash,
    Elvish,
    Fish,
    Nushell,
    Powershell,
    Zsh,
    /// A spec for carapace, which completes in many shells
    Carapace,
}

/// The completion script for `shell`.
pub fn script(shell: CompletionShell) -> Vec<u8> {
    match shell {
        CompletionShell::Bash => written(Shell::Bash),
        CompletionShell::Elvish => written(Shell::Elvish),
        CompletionShell::Fish => written(Shell::Fish),
        CompletionShell::Nushell => written(clap_complete_nushell::Nushell),
        CompletionShell::Powershell => written(Shell::PowerShell),
        CompletionShell::Zsh => written(Shell::Zsh),
        // Its spec leaves out an argument with no values to offer, so the fields of `toc` would
        // be offered for the addon.
        CompletionShell::Carapace => written_from(command(), carapace_spec_clap::Spec),
    }
}

fn written(shell: impl Generator) -> Vec<u8> {
    written_from(command().mut_subcommand("toc", offer_fields), shell)
}

fn written_from(mut command: Command, shell: impl Generator) -> Vec<u8> {
    let mut script = Vec::new();
    generate(shell, &mut command, "lemonup", &mut script);
    script
}

/// The command line a script is made from. The parser of `--source` takes any case, so clap can't
/// list what it accepts, and a script would offer nothing there.
fn command() -> Command {
    // `mut_arg` would move the argument behind the others, and with it its place on the line.
    Cli::command().mut_subcommand("find", |find| {
        find.mut_args(|argument| match argument.get_id().as_str() {
            "source" => argument.value_parser(PossibleValuesParser::new(
                FindSource::ALL.map(FindSource::config_name),
            )),
            _ => argument,
        })
    })
}

/// Lists the fields of `toc`, whose parser takes any case too.
fn offer_fields(toc: Command) -> Command {
    toc.mut_args(|argument| match argument.get_id().as_str() {
        "field" => argument.value_parser(PossibleValuesParser::new(FIELDS)),
        _ => argument,
    })
}

/// The names of `TocField::ALL` as `lemonup toc` writes them.
const FIELDS: [&str; 3] = ["title", "notes", "category"];

/// Prints the script for `shell`. It is a file for a shell and not a report, so it doesn't go
/// through `crate::output`: nothing in it is colored, wrapped or turned into JSON.
pub fn print(shell: CompletionShell, stdout: &mut impl Write) -> std::io::Result<()> {
    crate::output::ignore_closed(
        stdout
            .write_all(&script(shell))
            .and_then(|()| stdout.flush()),
    )
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, ValueEnum};

    use lemonup_core::TocField;

    use super::{CompletionShell, FIELDS, script};
    use crate::cli::Cli;

    fn text(shell: CompletionShell) -> String {
        String::from_utf8(script(shell)).expect("utf-8")
    }

    #[test]
    fn every_script_has_every_command() {
        for shell in CompletionShell::value_variants() {
            let script = text(*shell);
            for command in Cli::command().get_subcommands() {
                let name = command.get_name();
                assert!(script.contains(name), "{shell:?}: {name}");
            }
            assert!(script.contains("dry-run"), "{shell:?}");
        }
    }

    #[test]
    fn an_addon_argument_says_an_addon_name_goes_there() {
        let hint = "Addon name or folder name; leave out for every linked addon";
        assert!(text(CompletionShell::Zsh).contains(&format!("'*::addons -- {hint}:'")));
        let nushell = text(CompletionShell::Nushell);
        let addons = nushell
            .lines()
            .find(|line| line.trim_start().starts_with("...addons: string"))
            .expect("the addons of `check`");
        assert!(addons.ends_with(&format!("# {hint}")), "{addons}");
    }

    #[test]
    fn the_sources_of_find_and_the_fields_of_toc_are_offered() {
        for (shell, sources, fields) in [
            (
                CompletionShell::Bash,
                r#"compgen -W "wago wowinterface tukui""#,
                "--help title notes category\"",
            ),
            (
                CompletionShell::Zsh,
                ":LIST:(wago wowinterface tukui)'",
                ":(title notes category)'",
            ),
            (
                CompletionShell::Nushell,
                r#"[ "wago" "wowinterface" "tukui" ]"#,
                r#"[ "title" "notes" "category" ]"#,
            ),
        ] {
            let script = text(shell);
            assert!(script.contains(sources), "{shell:?}: {script}");
            assert!(script.contains(fields), "{shell:?}: {script}");
        }
        let carapace = text(CompletionShell::Carapace);
        assert!(carapace.contains("source:\n      - wago\n"), "{carapace}");
        assert!(!carapace.contains("- title"), "{carapace}");
        assert_eq!(
            FIELDS.map(str::to_string),
            TocField::ALL.map(|field| field.name().to_lowercase())
        );
    }

    #[test]
    fn a_script_keeps_the_arguments_in_their_order() {
        let nushell = text(CompletionShell::Nushell);
        let toc = nushell
            .split_once(r#"export extern "lemonup toc" ["#)
            .expect("the arguments of `toc`")
            .1;
        let place = |argument: &str| toc.find(argument).expect(argument);
        assert!(place(" addon: ") < place(" field?: "), "{toc}");
        assert!(place(" field?: ") < place(" value?: "), "{toc}");
    }

    #[test]
    fn every_argument_has_a_description_to_show() {
        let lemonup = Cli::command();
        for command in lemonup.get_subcommands().chain([&lemonup]) {
            for argument in command.get_arguments() {
                assert!(
                    argument.get_help().is_some(),
                    "{} {}",
                    command.get_name(),
                    argument.get_id()
                );
            }
        }
    }
}
