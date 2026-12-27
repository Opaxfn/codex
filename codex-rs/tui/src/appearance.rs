//! Colours and the background image that users pick when a launcher runs the UI.
//!
//! The themes are T3 Code's own. A theme recolours the whole terminal window through its default
//! colours, so everything that adapts to the terminal follows it. The choice is saved in the
//! launcher's folder. Nothing here applies unless a launcher called [`load`].

mod backdrop;
pub(crate) mod menus;

use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::sync::PoisonError;
use std::sync::RwLock;

use serde::Deserialize;
use serde::Serialize;

use crate::terminal_palette::DefaultColors;
pub(crate) use backdrop::paint;
pub(crate) use backdrop::release;
pub(crate) use backdrop::supports_images;

const FILE_NAME: &str = "appearance.json";
const DEFAULT_THEME: &str = "grove-dark";

type Rgb = (u8, u8, u8);

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Theme {
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
    background: Rgb,
    text: Rgb,
    accent: Rgb,
}

const fn theme(
    id: &'static str,
    label: &'static str,
    background: u32,
    text: u32,
    accent: u32,
) -> Theme {
    Theme {
        id,
        label,
        background: rgb(background),
        text: rgb(text),
        accent: rgb(accent),
    }
}

const fn rgb(value: u32) -> Rgb {
    let [_, r, g, b] = value.to_be_bytes();
    (r, g, b)
}

/// T3 Code's palettes: canvas, text and accent, converted from `themePalettes.ts` to sRGB.
/// T3 Chat dark uses its focus colour because its accent is too dark for text.
pub(crate) const THEMES: [Theme; 12] = [
    theme("t3-code-dark", "T3 Code dark", 0x0a0a0a, 0xf5f5f5, 0x346bf1),
    theme("t3-chat-dark", "T3 Chat dark", 0x1f1a24, 0xf9f8fb, 0xdb2777),
    theme("grove-dark", "Grove dark", 0x1b2821, 0xfffaff, 0x69d69a),
    theme("ocean-dark", "Ocean dark", 0x17212b, 0xfffaff, 0x70b9ee),
    theme("ember-dark", "Ember dark", 0x291e1a, 0xfffaff, 0xf09a64),
    theme("iris-dark", "Iris dark", 0x1d1929, 0xfffaff, 0x9d7df2),
    theme(
        "t3-code-light",
        "T3 Code light",
        0xfcfcfc,
        0x27272a,
        0x1b4ed8,
    ),
    theme(
        "t3-chat-light",
        "T3 Chat light",
        0xfdf7fd,
        0x501854,
        0xdb2777,
    ),
    theme("grove-light", "Grove light", 0xf3f7f4, 0x241523, 0x1b7d50),
    theme("ocean-light", "Ocean light", 0xf5f7f8, 0x241523, 0x2672af),
    theme("ember-light", "Ember light", 0xf9f7f5, 0x241523, 0xae552a),
    theme("iris-light", "Iris light", 0xf8f7f9, 0x241523, 0x7253b9),
];

/// The colours T3 offers for projects.
pub(crate) const COLORS: [(&str, Rgb); 18] = [
    ("Gray", rgb(0x6b7280)),
    ("Red", rgb(0xef4444)),
    ("Orange", rgb(0xf97316)),
    ("Amber", rgb(0xf59e0b)),
    ("Yellow", rgb(0xeab308)),
    ("Lime", rgb(0x84cc16)),
    ("Green", rgb(0x22c55e)),
    ("Emerald", rgb(0x10b981)),
    ("Teal", rgb(0x14b8a6)),
    ("Cyan", rgb(0x06b6d4)),
    ("Sky", rgb(0x0ea5e9)),
    ("Blue", rgb(0x3b82f6)),
    ("Indigo", rgb(0x6366f1)),
    ("Violet", rgb(0x8b5cf6)),
    ("Purple", rgb(0xa855f7)),
    ("Fuchsia", rgb(0xd946ef)),
    ("Pink", rgb(0xec4899)),
    ("Rose", rgb(0xf43f5e)),
];

/// How much of the background image covers the theme's background.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ImageStrength {
    Subtle,
    #[default]
    Medium,
    Strong,
}

impl ImageStrength {
    pub(crate) const ALL: [Self; 3] = [Self::Subtle, Self::Medium, Self::Strong];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Subtle => "Subtle",
            Self::Medium => "Medium",
            Self::Strong => "Strong",
        }
    }

    fn opacity(self) -> f32 {
        match self {
            Self::Subtle => 0.15,
            Self::Medium => 0.30,
            Self::Strong => 0.50,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Appearance {
    /// A [`Theme`] ID, or none for the terminal's own colours.
    pub(crate) theme: Option<String>,
    /// `#rrggbb`, or none for the theme's accent.
    pub(crate) accent: Option<String>,
    pub(crate) background_image: Option<PathBuf>,
    pub(crate) image_strength: ImageStrength,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: Some(DEFAULT_THEME.to_string()),
            accent: None,
            background_image: None,
            image_strength: ImageStrength::default(),
        }
    }
}

impl Appearance {
    fn theme(&self) -> Option<&'static Theme> {
        let id = self.theme.as_deref()?;
        THEMES.iter().find(|theme| theme.id == id)
    }

    fn accent(&self) -> Option<Rgb> {
        self.accent
            .as_deref()
            .and_then(parse_hex)
            .or_else(|| self.theme().map(|theme| theme.accent))
    }
}

struct State {
    folder: PathBuf,
    current: Appearance,
}

static STATE: RwLock<Option<State>> = RwLock::new(None);

fn with_current<T>(read: impl FnOnce(&Appearance) -> T) -> Option<T> {
    STATE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .map(|state| read(&state.current))
}

/// Turns on appearance settings, kept in `folder`. A missing or damaged file means the defaults.
pub(crate) fn load(folder: PathBuf) {
    let current = std::fs::read(folder.join(FILE_NAME))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    *STATE.write().unwrap_or_else(PoisonError::into_inner) = Some(State { folder, current });
}

pub(crate) fn current() -> Appearance {
    with_current(Clone::clone).unwrap_or_default()
}

/// Shows an appearance without saving it.
pub(crate) fn preview(appearance: Appearance) {
    if let Some(state) = STATE
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        state.current = appearance;
    }
}

/// Shows an appearance and keeps it for later sessions.
pub(crate) fn save(appearance: Appearance) -> io::Result<()> {
    preview(appearance.clone());
    let folder = STATE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .map(|state| state.folder.clone());
    match folder {
        Some(folder) => write(&folder, &appearance),
        None => Ok(()),
    }
}

fn write(folder: &Path, appearance: &Appearance) -> io::Result<()> {
    std::fs::create_dir_all(folder)?;
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    serde_json::to_writer_pretty(&mut file, appearance)?;
    file.persist(folder.join(FILE_NAME))?;
    Ok(())
}

/// The theme's colours, which replace the ones the terminal reports.
pub(crate) fn colors() -> Option<DefaultColors> {
    with_current(|current| {
        current.theme().map(|theme| DefaultColors {
            fg: Some(theme.text),
            bg: theme.background,
        })
    })
    .flatten()
}

/// The chosen accent, or the theme's.
pub(crate) fn accent() -> Option<Rgb> {
    with_current(Appearance::accent).flatten()
}

fn parse_hex(value: &str) -> Option<Rgb> {
    let digits = value.trim().trim_start_matches('#');
    let digits = match digits.len() {
        3 => digits.chars().flat_map(|c| [c, c]).collect(),
        6 => digits.to_string(),
        _ => return None,
    };
    if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(&digits, 16).ok().map(rgb)
}

fn to_hex((r, g, b): Rgb) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Accept what terminals insert when a file is dropped on them: quotes, escapes and file URLs.
fn parse_path(text: &str, home: Option<&Path>) -> PathBuf {
    let text = text.trim();
    let quoted = ['\'', '"']
        .into_iter()
        .find_map(|quote| text.strip_prefix(quote)?.strip_suffix(quote));
    let text = match quoted {
        Some(text) => text.to_string(),
        None => match url::Url::parse(text)
            .ok()
            .filter(|url| url.scheme() == "file")
            .and_then(|url| url.to_file_path().ok())
        {
            Some(path) => return path,
            None => unescape(text),
        },
    };
    match (text.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(text),
    }
}

fn unescape(text: &str) -> String {
    let mut chars = text.chars();
    let mut plain = String::with_capacity(text.len());
    while let Some(c) = chars.next() {
        plain.push(if c == '\\' {
            chars.next().unwrap_or(c)
        } else {
            c
        });
    }
    plain
}

#[cfg(test)]
#[path = "appearance_tests.rs"]
mod tests;
