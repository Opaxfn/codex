//! The `/theme`, `/color` and `/background` menus. Moving through a menu previews each choice,
//! Enter keeps it, and Esc puts back what was there before.

use super::Appearance;
use super::COLORS;
use super::ImageStrength;
use super::THEMES;
use super::current;
use super::parse_hex;
use super::parse_path;
use super::preview;
use super::save;
use super::supports_images;
use super::to_hex;
use crate::app_event::AppEvent;
use crate::app_event_sender::AppEventSender;
use crate::bottom_pane::SelectionItem;
use crate::bottom_pane::SelectionViewParams;
use crate::bottom_pane::custom_prompt_view::CustomPromptView;
use crate::bottom_pane::popup_consts::standard_popup_hint_line;
use crate::bottom_pane::slash_commands::ServiceTierCommand;
use crate::terminal_palette::best_color;
use ratatui::style::Stylize;
use ratatui::text::Span;

/// Marks our commands apart from projects, whose IDs are folders.
const COLOR_COMMAND_ID: &str = "appearance:color";
const BACKGROUND_COMMAND_ID: &str = "appearance:background";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Menu {
    Theme,
    Color,
    CustomColor {
        problem: Option<String>,
    },
    Background,
    ImagePath {
        text: String,
        problem: Option<String>,
    },
    CodeColors,
}

/// Commands that join `/theme` when a launcher runs the UI.
pub(crate) fn commands() -> Vec<ServiceTierCommand> {
    if crate::projects::launcher_command().is_none() {
        return Vec::new();
    }
    let command = |id: &str, name: &str, description: &str| ServiceTierCommand {
        id: id.to_string(),
        name: name.to_string(),
        description: description.to_string(),
    };
    vec![
        command(COLOR_COMMAND_ID, "color", "choose the accent colour"),
        command(
            BACKGROUND_COMMAND_ID,
            "background",
            "choose a background image",
        ),
    ]
}

pub(crate) fn menu_for(command: &ServiceTierCommand) -> Option<Menu> {
    match command.id.as_str() {
        COLOR_COMMAND_ID => Some(Menu::Color),
        BACKGROUND_COMMAND_ID => Some(Menu::Background),
        _ => None,
    }
}

/// A row that previews and saves `appearance`.
fn choice(
    name: &str,
    appearance: Appearance,
    original: &Appearance,
) -> (SelectionItem, Appearance) {
    let saved = appearance.clone();
    let item = SelectionItem {
        name: name.to_string(),
        is_current: appearance == *original,
        dismiss_on_select: true,
        search_value: Some(name.to_string()),
        actions: vec![Box::new(move |tx| keep(saved.clone(), tx))],
        ..Default::default()
    };
    (item, appearance)
}

/// A row that opens another menu.
fn link(
    name: &str,
    description: &str,
    menu: Menu,
    original: &Appearance,
) -> (SelectionItem, Appearance) {
    let item = SelectionItem {
        name: name.to_string(),
        description: Some(description.to_string()),
        dismiss_on_select: true,
        search_value: Some(name.to_string()),
        actions: vec![Box::new(move |tx| {
            tx.send(AppEvent::OpenAppearance(menu.clone()));
        })],
        ..Default::default()
    };
    (item, original.clone())
}

fn keep(appearance: Appearance, tx: &AppEventSender) {
    if let Err(err) = save(appearance) {
        tx.send(AppEvent::InsertHistoryCell(Box::new(
            crate::history_cell::new_error_event(format!("Could not save the appearance: {err}")),
        )));
    }
    tx.send(AppEvent::SyntaxThemePreviewed);
}

fn swatch(color: (u8, u8, u8)) -> Vec<Span<'static>> {
    vec!["● ".fg(best_color(color))]
}

fn menu(
    title: &str,
    subtitle: Option<String>,
    rows: Vec<(SelectionItem, Appearance)>,
    original: Appearance,
) -> SelectionViewParams {
    let initial_selected_idx = rows.iter().position(|(item, _)| item.is_current);
    let (items, previews): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
    SelectionViewParams {
        allow_input_when_disconnected: true,
        title: Some(title.to_string()),
        subtitle,
        footer_hint: Some(standard_popup_hint_line()),
        is_searchable: items.len() > 8,
        search_placeholder: Some("Type to filter...".to_string()),
        items,
        initial_selected_idx,
        on_selection_changed: Some(Box::new(move |index: usize, tx: &AppEventSender| {
            if let Some(appearance) = previews.get(index) {
                preview(appearance.clone());
                tx.send(AppEvent::SyntaxThemePreviewed);
            }
        })),
        on_cancel: Some(Box::new(move |tx: &AppEventSender| {
            preview(original.clone());
            tx.send(AppEvent::SyntaxThemePreviewed);
        })),
        ..SelectionViewParams::picker()
    }
}

pub(crate) fn theme_menu() -> SelectionViewParams {
    let original = current();
    let mut rows = THEMES
        .iter()
        .map(|theme| {
            let mut row = choice(
                theme.label,
                Appearance {
                    theme: Some(theme.id.to_string()),
                    ..original.clone()
                },
                &original,
            );
            row.0.name_prefix_spans = swatch(theme.accent);
            row
        })
        .collect::<Vec<_>>();
    rows.push(choice(
        "Terminal colours",
        Appearance {
            theme: None,
            ..original.clone()
        },
        &original,
    ));
    rows.push(link(
        "Accent colour…",
        "same as /color",
        Menu::Color,
        &original,
    ));
    rows.push(link(
        "Background image…",
        "same as /background",
        Menu::Background,
        &original,
    ));
    rows.push(link(
        "Code colours…",
        "syntax highlighting",
        Menu::CodeColors,
        &original,
    ));
    menu("Theme", /*subtitle*/ None, rows, original)
}

pub(crate) fn color_menu() -> SelectionViewParams {
    let original = current();
    let with_accent = |accent: Option<String>| Appearance {
        accent,
        ..original.clone()
    };
    let mut rows = vec![choice("Theme's own", with_accent(None), &original)];
    if let Some(accent) = original.accent.as_deref()
        && let Some(color) = parse_hex(accent)
        && !COLORS.iter().any(|(_, known)| *known == color)
    {
        let mut row = choice(accent, original.clone(), &original);
        row.0.name_prefix_spans = swatch(color);
        rows.push(row);
    }
    rows.extend(COLORS.iter().map(|(name, color)| {
        let mut row = choice(name, with_accent(Some(to_hex(*color))), &original);
        row.0.name_prefix_spans = swatch(*color);
        row
    }));
    rows.push(link(
        "Custom…",
        "type a hex colour",
        Menu::CustomColor { problem: None },
        &original,
    ));
    menu("Accent colour", /*subtitle*/ None, rows, original)
}

pub(crate) fn background_menu() -> SelectionViewParams {
    let original = current();
    let subtitle = if !supports_images() {
        Some("This terminal can't show images. Ghostty, Kitty and WezTerm can.".to_string())
    } else {
        original
            .background_image
            .as_ref()
            .map(|path| path.display().to_string())
    };
    let mut rows = vec![choice(
        "No image",
        Appearance {
            background_image: None,
            ..original.clone()
        },
        &original,
    )];
    if original.background_image.is_some() {
        rows.extend(ImageStrength::ALL.map(|image_strength| {
            choice(
                image_strength.label(),
                Appearance {
                    image_strength,
                    ..original.clone()
                },
                &original,
            )
        }));
    }
    rows.push(link(
        "Choose an image…",
        "drop a file here or paste its path",
        Menu::ImagePath {
            text: String::new(),
            problem: None,
        },
        &original,
    ));
    menu("Background image", subtitle, rows, original)
}

pub(crate) fn custom_color_prompt(problem: Option<String>, tx: AppEventSender) -> CustomPromptView {
    CustomPromptView::new(
        "Accent colour".to_string(),
        "#ff8800".to_string(),
        /*initial_text*/ String::new(),
        problem,
        Box::new(move |text: String| match parse_hex(&text) {
            Some(color) => keep(
                Appearance {
                    accent: Some(to_hex(color)),
                    ..current()
                },
                &tx,
            ),
            None => tx.send(AppEvent::OpenAppearance(Menu::CustomColor {
                problem: Some(format!("“{}” isn't a colour like #ff8800", text.trim())),
            })),
        }),
    )
}

pub(crate) fn image_path_prompt(
    text: String,
    problem: Option<String>,
    tx: AppEventSender,
) -> CustomPromptView {
    CustomPromptView::new(
        "Background image".to_string(),
        "Drop an image here or paste its path, then press Enter".to_string(),
        text,
        problem,
        Box::new(move |text: String| {
            let path = parse_path(&text, dirs::home_dir().as_deref());
            match check_image(&path) {
                Ok(()) => keep(
                    Appearance {
                        background_image: Some(path),
                        ..current()
                    },
                    &tx,
                ),
                Err(problem) => tx.send(AppEvent::OpenAppearance(Menu::ImagePath {
                    text,
                    problem: Some(problem),
                })),
            }
        }),
    )
}

/// Read only the header, so a wrong path is reported straight away.
fn check_image(path: &std::path::Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("Use the full path, or one that starts with ~/".to_string());
    }
    let reader = image::ImageReader::open(path)
        .and_then(image::ImageReader::with_guessed_format)
        .map_err(|err| format!("Can't open it: {err}"))?;
    reader
        .into_dimensions()
        .map(|_| ())
        .map_err(|_| "Not a PNG, JPEG, WebP or GIF image".to_string())
}

#[cfg(test)]
#[path = "menus_tests.rs"]
mod tests;
