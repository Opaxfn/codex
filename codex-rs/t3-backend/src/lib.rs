//! Lets the Codex UI drive agents that run on a T3 Code server.
//!
//! T3 owns the agents, files and history. This crate speaks T3's WebSocket protocol on one side
//! and the app-server protocol on the other, over a private Unix socket.

mod connect;
mod environments;
mod session;
mod t3_client;
mod thread_view;
mod translate;

use std::path::Path;

use serde_json::json;

pub use environments::Environment;
pub use environments::Environments;
use t3_client::T3Client;

/// A T3 project the UI can open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub title: String,
    pub root: String,
    /// Whether this is T3's folder for work that belongs to no project.
    pub is_no_project: bool,
}

/// A connected T3 environment.
#[derive(Clone)]
pub struct Backend {
    t3: T3Client,
}

impl Backend {
    pub async fn connect(environment: Environment) -> anyhow::Result<Self> {
        let t3 = T3Client::connect(environment).await?;
        Ok(Self { t3 })
    }

    pub async fn projects(&self) -> anyhow::Result<Vec<Project>> {
        let (shell, config) = tokio::try_join!(
            self.t3
                .first("orchestration.subscribeShell", json!({}), "snapshot"),
            self.t3.call("server.getConfig", json!({})),
        )?;
        let no_project = &config["scratchWorkspaceRoot"];
        let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_string();
        Ok(translate::array(&shell["snapshot"]["projects"])
            .iter()
            .filter(|project| project["archivedAt"].is_null())
            .map(|project| Project {
                title: text(&project["title"]),
                root: text(&project["workspaceRoot"]),
                is_no_project: project["workspaceRoot"] == *no_project,
            })
            .collect())
    }

    /// Accepts UI connections on `socket_path` until the task is dropped.
    ///
    /// The socket's directory must be private: anyone who can open it controls the environment.
    pub async fn serve(self, socket_path: &Path, verbose: bool) -> anyhow::Result<()> {
        let mut listener = codex_uds::UnixListener::bind(socket_path).await?;
        loop {
            let stream = listener.accept().await?;
            let t3 = self.t3.clone();
            tokio::spawn(async move {
                if let Err(error) = session::serve(stream, t3, verbose).await
                    && verbose
                {
                    eprintln!("connection: {error:#}");
                }
            });
        }
    }
}
