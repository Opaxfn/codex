//! Projects the launcher offers inside the UI, opened with `/0` (no project), `/1`, `/2`, ...
//!
//! They reuse the runtime-defined slash commands that model speeds use, so only the lookup, the
//! menu and the dispatch need to know about them.

use std::path::PathBuf;
use std::sync::OnceLock;

use crate::bottom_pane::slash_commands::ServiceTierCommand;

/// Opens the folder for work that belongs to no project.
const NO_PROJECT_COMMAND: &str = "0";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub title: String,
    /// Folder on the server.
    pub root: String,
    /// Whether this is the folder for work that belongs to no project.
    pub is_no_project: bool,
}

/// What a launcher tells the UI about itself.
pub struct Launcher {
    /// What users type to open the UI again, without a prompt.
    pub command: Vec<String>,
    /// The machine that the projects are on.
    pub environment: String,
    pub projects: Vec<Project>,
    /// Folder for the launcher's own settings.
    pub settings: PathBuf,
}

struct Active {
    command: Vec<String>,
    environment: String,
    projects: Vec<ServiceTierCommand>,
}

static LAUNCHER: OnceLock<Active> = OnceLock::new();

/// Runs the UI for a launcher that supplies its own projects. Call once, before the UI starts.
pub fn set_launcher(launcher: Launcher) {
    crate::appearance::load(launcher.settings);
    let _ = LAUNCHER.set(Active {
        command: launcher.command,
        environment: launcher.environment,
        projects: to_commands(launcher.projects),
    });
}

pub(crate) fn environment() -> &'static str {
    LAUNCHER
        .get()
        .map(|launcher| launcher.environment.as_str())
        .unwrap_or_default()
}

/// The command that reopens this UI, when a launcher started it.
pub(crate) fn launcher_command() -> Option<&'static [String]> {
    LAUNCHER.get().map(|launcher| launcher.command.as_slice())
}

/// The command to name in messages such as "run `... resume`".
pub(crate) fn command_name() -> String {
    launcher_command().map_or_else(|| "codex".to_string(), |command| command.join(" "))
}

/// "No project", then numbered projects in the order given. The ID is the project's folder.
fn to_commands(projects: Vec<Project>) -> Vec<ServiceTierCommand> {
    let (no_project, numbered): (Vec<_>, Vec<_>) =
        projects.into_iter().partition(|p| p.is_no_project);
    let command = |name: String, project: Project| ServiceTierCommand {
        id: project.root,
        name,
        description: project.title,
    };
    no_project
        .into_iter()
        .take(1)
        .map(|project| command(NO_PROJECT_COMMAND.to_string(), project))
        .chain(
            numbered
                .into_iter()
                .enumerate()
                .map(|(index, project)| command((index + 1).to_string(), project)),
        )
        .collect()
}

pub(crate) fn is_no_project(command: &ServiceTierCommand) -> bool {
    command.name == NO_PROJECT_COMMAND
}

pub(crate) fn commands() -> &'static [ServiceTierCommand] {
    LAUNCHER
        .get()
        .map(|launcher| launcher.projects.as_slice())
        .unwrap_or_default()
}

pub(crate) fn find(name: &str) -> Option<&'static ServiceTierCommand> {
    commands()
        .iter()
        .find(|command| command.name.eq_ignore_ascii_case(name))
}

#[cfg(test)]
#[path = "projects_tests.rs"]
mod tests;
