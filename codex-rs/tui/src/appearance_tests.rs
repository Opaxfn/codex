use super::*;
use pretty_assertions::assert_eq;

#[test]
fn colors_accept_short_and_long_hex() {
    assert_eq!(parse_hex(" #ff8800 "), Some((255, 136, 0)));
    assert_eq!(parse_hex("f80"), Some((255, 136, 0)));
    for invalid in ["", "#ff88", "orange", "+12345", "#ééé"] {
        assert_eq!(parse_hex(invalid), None, "{invalid}");
    }
    assert_eq!(to_hex((255, 136, 0)), "#ff8800");
}

#[test]
fn paths_accept_what_terminals_insert_for_dropped_files() {
    let home = Path::new("/Users/me");
    for (text, path) in [
        ("/a/b.png\n", "/a/b.png"),
        (r"/a/my\ photo\ \(1\).png", "/a/my photo (1).png"),
        ("'/a/my photo.png'", "/a/my photo.png"),
        ("\"/a/b.png\"", "/a/b.png"),
        ("file:///a/my%20photo.png", "/a/my photo.png"),
        ("~/b.png", "/Users/me/b.png"),
    ] {
        assert_eq!(parse_path(text, Some(home)), PathBuf::from(path), "{text}");
    }
    parse_path("'", Some(home));
}

#[test]
fn accent_overrides_the_theme_and_unknown_themes_use_the_terminal() {
    let mut appearance = Appearance::default();
    assert_eq!(appearance.accent(), Some((0x69, 0xd6, 0x9a)));
    appearance.accent = Some("#010203".to_string());
    assert_eq!(appearance.accent(), Some((1, 2, 3)));
    appearance.theme = Some("gone".to_string());
    appearance.accent = None;
    assert_eq!((appearance.theme(), appearance.accent()), (None, None));
}

#[test]
fn saved_choices_load_again() {
    let folder = tempfile::tempdir().expect("folder");
    let appearance = Appearance {
        theme: None,
        accent: Some("#010203".to_string()),
        background_image: Some(PathBuf::from("/a/b.png")),
        image_strength: ImageStrength::Strong,
    };
    write(folder.path(), &appearance).expect("save");
    let saved = std::fs::read(folder.path().join(FILE_NAME)).expect("read");
    assert_eq!(
        serde_json::from_slice::<Appearance>(&saved).expect("parse"),
        appearance
    );
}
