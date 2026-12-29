//! Saved T3 environments and their bearer credentials.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::Context;
use serde::Deserialize;

/// One paired T3 server.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Environment {
    pub environment_id: String,
    pub url: String,
    pub token: String,
    #[serde(skip)]
    pub(crate) cloud: bool,
}

#[derive(Clone, Deserialize)]
pub struct Environments {
    pub default: Option<String>,
    pub environments: BTreeMap<String, Environment>,
}

impl Environments {
    pub fn path() -> anyhow::Result<PathBuf> {
        let home = std::env::var_os("HOME").context("HOME is not set")?;
        Ok(PathBuf::from(home).join(".config/t3-tui/environments.json"))
    }

    pub fn load() -> anyhow::Result<Self> {
        let path = Self::path()?;
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("no paired T3 environments at {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("invalid {}", path.display()))
    }

    /// Resolves an explicit name, the saved default, or the only entry.
    pub fn select(&self, name: Option<&str>) -> anyhow::Result<(String, Environment)> {
        let known = || {
            self.environments
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        };
        let name = match name.or(self.default.as_deref()) {
            Some(name) => name.to_string(),
            None if self.environments.len() == 1 => known(),
            None => anyhow::bail!("choose an environment with --env: {}", known()),
        };
        let environment = self
            .environments
            .get(&name)
            .with_context(|| format!("unknown environment `{name}`; paired: {}", known()))?;
        Ok((name, environment.clone()))
    }
}
