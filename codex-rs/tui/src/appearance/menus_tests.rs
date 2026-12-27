use super::*;
use pretty_assertions::assert_eq;

#[test]
fn image_problems_are_explained() {
    let folder = tempfile::tempdir().expect("folder");
    let text = folder.path().join("notes.png");
    std::fs::write(&text, "not an image").expect("write");
    let image = folder.path().join("ok.png");
    image::RgbImage::new(2, 2).save(&image).expect("save");

    assert_eq!(check_image(&image), Ok(()));
    assert_eq!(
        check_image(&text),
        Err("Not a PNG, JPEG, WebP or GIF image".to_string())
    );
    assert!(check_image(std::path::Path::new("ok.png")).is_err());
    assert!(check_image(&folder.path().join("missing.png")).is_err());
}

#[test]
fn theme_menu_starts_on_the_current_theme() {
    let params = theme_menu();
    let selected = params.initial_selected_idx.expect("current theme");
    assert_eq!(params.items[selected].name, "Grove dark");
}
