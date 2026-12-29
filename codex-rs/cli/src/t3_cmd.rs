//! `codex t3`: opens the TUI on agents that run on a T3 Code server.

use std::io::IsTerminal;
use std::io::Write;
use std::path::PathBuf;

use anyhow::Context;
use codex_t3_backend::Backend;
use codex_t3_backend::Environments;
use codex_t3_backend::Project;

/// Work with coding agents running on a T3 Code server.
#[derive(Debug, clap::Args)]
#[command(
    override_usage = "t3cli [OPTIONS] [PROMPT]\n       t3cli [OPTIONS] resume [THREAD_ID]",
    subcommand_negates_reqs = true
)]
pub(crate) struct T3Command {
    #[command(subcommand)]
    action: Option<T3Action>,

    /// Use a previously paired direct connection without T3 Connect.
    #[arg(long)]
    direct: bool,

    /// Paired environment to open. Asks when several are paired.
    #[arg(long, value_name = "NAME")]
    env: Option<String>,

    /// Project to start in, by title or path on the environment. Otherwise pick one in the UI.
    #[arg(long, value_name = "PROJECT")]
    pub(crate) project: Option<String>,

    /// Pick an existing thread to continue.
    #[arg(long)]
    resume: bool,

    /// List paired environments and exit.
    #[arg(long)]
    pub(crate) list_envs: bool,

    /// First message for a new thread.
    #[arg(value_name = "PROMPT")]
    pub(crate) prompt: Option<String>,
}

#[derive(Debug, clap::Subcommand)]
enum T3Action {
    /// Sign in to T3 Connect and discover linked machines.
    Login,
    /// Continue a thread, or pick one when no ID is given.
    Resume { thread_id: Option<String> },
}

impl T3Command {
    pub(crate) fn login(&self) -> bool {
        matches!(self.action, Some(T3Action::Login))
    }
    pub(crate) fn resume_picker(&self) -> bool {
        self.resume || matches!(self.action, Some(T3Action::Resume { thread_id: None }))
    }

    pub(crate) fn resume_thread_id(&self) -> Option<String> {
        match &self.action {
            Some(T3Action::Resume { thread_id }) => thread_id.clone(),
            Some(T3Action::Login) | None => None,
        }
    }
}

/// Where the TUI should connect. Dropping it removes the socket and stops the backend.
pub(crate) struct T3Launch {
    pub(crate) remote: String,
    pub(crate) cwd: PathBuf,
    backend: tokio::task::JoinHandle<()>,
    _directory: tempfile::TempDir,
}

impl Drop for T3Launch {
    fn drop(&mut self) {
        self.backend.abort();
    }
}

pub(crate) async fn print_environments(login: bool) -> anyhow::Result<()> {
    for (name, environment) in Environments::discover(login).await?.environments {
        println!("{name}\t{}", environment.url);
    }
    Ok(())
}

pub(crate) async fn prepare(command: &T3Command) -> anyhow::Result<T3Launch> {
    let environments = if command.direct {
        Environments::load()?
    } else {
        Environments::discover(false).await?
    };
    let names = environments
        .environments
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    let name = match &command.env {
        None if names.len() > 1 && std::io::stdin().is_terminal() => {
            Some(names[choose("Environment", &names)?].clone())
        }
        name => name.clone(),
    };
    let (name, environment) = environments.select(name.as_deref())?;
    let connect = async {
        let backend = Backend::connect(environment).await?;
        let projects = backend.projects().await?;
        anyhow::Ok((backend, projects))
    };
    let (backend, projects) = connect
        .await
        .with_context(|| format!("could not connect to {name}"))?;
    let cwd = PathBuf::from(&starting_project(&projects, command.project.as_deref())?.root);
    let mut launcher = vec!["t3cli".to_string()];
    if command.direct {
        launcher.push("--direct".to_string());
    }
    if names.len() > 1 {
        launcher.extend(["--env".to_string(), name.clone()]);
    }
    codex_tui::set_launcher(codex_tui::Launcher {
        command: launcher,
        environment: name.clone(),
        settings: Environments::path()?
            .parent()
            .context("no settings folder")?
            .to_path_buf(),
        projects: projects
            .into_iter()
            .map(|project| codex_tui::Project {
                title: project.title,
                root: project.root,
                is_no_project: project.is_no_project,
            })
            .collect(),
    });

    let directory = tempfile::Builder::new().prefix("t3").tempdir()?;
    codex_uds::prepare_private_socket_directory(directory.path()).await?;
    let socket = directory.path().join("s");
    let remote = format!("unix://{}", socket.display());
    let listening = socket.clone();
    let backend = tokio::spawn(async move {
        let _ = backend.serve(&listening, /*verbose*/ false).await;
    });
    while !socket.exists() {
        anyhow::ensure!(!backend.is_finished(), "could not open the local T3 socket");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    Ok(T3Launch {
        remote,
        cwd,
        backend,
        _directory: directory,
    })
}

/// The folder to start in. Without a choice that is T3's "no project" folder, and the UI offers
/// the rest.
fn starting_project<'a>(
    projects: &'a [Project],
    wanted: Option<&str>,
) -> anyhow::Result<&'a Project> {
    let Some(wanted) = wanted else {
        return projects
            .iter()
            .find(|project| project.is_no_project)
            .or(projects.first())
            .ok_or_else(|| anyhow::anyhow!("this T3 environment has no projects"));
    };
    projects
        .iter()
        .find(|p| p.root == wanted || p.title.eq_ignore_ascii_case(wanted))
        .ok_or_else(|| {
            let titles = projects.iter().map(|p| p.title.as_str());
            let titles = titles.collect::<Vec<_>>().join(", ");
            anyhow::anyhow!("no project `{wanted}`; projects: {titles}")
        })
}

fn choose(title: &str, labels: &[String]) -> anyhow::Result<usize> {
    let mut stderr = std::io::stderr();
    for (index, label) in labels.iter().enumerate() {
        writeln!(stderr, "  {}. {label}", index + 1)?;
    }
    loop {
        write!(stderr, "{title} [1]: ")?;
        stderr.flush()?;
        let mut line = String::new();
        anyhow::ensure!(std::io::stdin().read_line(&mut line)? > 0, "cancelled");
        let choice = match line.trim() {
            "" => Some(1),
            text => text.parse::<usize>().ok(),
        };
        if let Some(choice) = choice.filter(|choice| (1..=labels.len()).contains(choice)) {
            return Ok(choice - 1);
        }
    }
}
