//! Models the user starred. They are listed first in the model picker.

use std::path::Path;

const FILE_NAME: &str = "favorite_models.json";

pub(super) fn load(codex_home: &Path) -> Vec<String> {
    std::fs::read(codex_home.join(FILE_NAME))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub(super) fn toggle(codex_home: &Path, model: &str) -> std::io::Result<()> {
    let mut favorites = load(codex_home);
    match favorites.iter().position(|favorite| favorite == model) {
        Some(index) => {
            favorites.remove(index);
        }
        None => favorites.push(model.to_string()),
    }
    std::fs::write(codex_home.join(FILE_NAME), serde_json::to_vec_pretty(&favorites)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggling_twice_adds_then_removes_a_favorite() {
        let home = tempfile::tempdir().expect("temp dir");
        toggle(home.path(), "claude/opus").expect("add");
        assert_eq!(load(home.path()), vec!["claude/opus".to_string()]);
        toggle(home.path(), "claude/opus").expect("remove");
        assert_eq!(load(home.path()), Vec::<String>::new());
    }
}
