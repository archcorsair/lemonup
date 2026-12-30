//! `lemonup completions`: the script that lets a shell complete LemonUp's commands and flags.

use std::io::Write;

use clap::{CommandFactory, ValueEnum};
use clap_complete::{Generator, Shell, generate};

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
        CompletionShell::Carapace => written(carapace_spec_clap::Spec),
    }
}

fn written(shell: impl Generator) -> Vec<u8> {
    let mut script = Vec::new();
    generate(shell, &mut Cli::command(), "lemonup", &mut script);
    script
}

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

    use super::{CompletionShell, script};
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
