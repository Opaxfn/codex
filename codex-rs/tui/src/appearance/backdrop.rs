//! Paints the chosen colours and image behind the text, and hands the terminal back unchanged.
//!
//! The image uses the Kitty graphics protocol. It goes directly under the text, above any cell
//! background, because cmux does not draw images that are placed lower. It is translucent, so
//! menus and highlights stay visible through it.

use std::io;
use std::io::Cursor;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;

use base64::Engine;
use crossterm::cursor::MoveTo;
use crossterm::cursor::RestorePosition;
use crossterm::cursor::SavePosition;
use crossterm::queue;
use image::DynamicImage;
use image::ImageFormat;
use image::ImageReader;
use image::imageops::FilterType;
use ratatui::layout::Size;

use super::Rgb;
use super::to_hex;
use crate::terminal_capabilities::images::ImageProtocol;
use crate::terminal_capabilities::images::detect_pet_image_support;

/// Outside the ranges that transcript images (0xC100) and pets (0xC0DE) use.
const IMAGE_ID: u32 = 0x7433;
/// Large enough to look sharp behind text, small enough to send quickly.
const MAX_EDGE: u32 = 1600;
const MAX_DECODED_BYTES: u64 = 512 * 1024 * 1024;
const CHUNK_SIZE: usize = 4096;

#[derive(Clone, PartialEq)]
struct Request {
    path: PathBuf,
    opacity: f32,
    cells: Size,
}

#[derive(Default)]
struct Painted {
    /// Default text, background and accent last sent to the terminal.
    colors: Option<(Option<Rgb>, Option<Rgb>, Option<Rgb>)>,
    /// What the terminal is showing, and the clear count when it was placed.
    image: Option<(Request, usize)>,
    /// What the worker last prepared; no bytes means that the image could not be read.
    ready: Option<(Request, Option<Vec<u8>>)>,
    working: bool,
    /// The last picture read, so a resize or a new strength does not decode it again.
    decoded: Option<(PathBuf, Arc<DynamicImage>)>,
}

static PAINTED: Mutex<Option<Painted>> = Mutex::new(None);

pub(crate) fn supports_images() -> bool {
    detect_pet_image_support().protocol() == Some(ImageProtocol::Kitty)
}

/// Bring the terminal up to date with the chosen appearance. Call after each full-screen frame.
/// `clears` changes whenever the screen was erased, which also erases images.
pub(crate) fn paint(
    writer: &mut impl Write,
    cells: Size,
    clears: usize,
    redraw: impl FnOnce() + Send + 'static,
) -> io::Result<()> {
    let Some((colors, wanted)) = super::with_current(|current| {
        let theme = current.theme();
        let background = theme.map(|theme| theme.background);
        let wanted = current.background_image.as_ref().map(|path| Request {
            path: path.clone(),
            opacity: current.image_strength.opacity(),
            cells,
        });
        (
            (theme.map(|theme| theme.text), background, current.accent()),
            wanted,
        )
    }) else {
        return Ok(());
    };
    let mut painted = PAINTED.lock().unwrap_or_else(PoisonError::into_inner);
    let painted = painted.get_or_insert_default();
    if painted.colors != Some(colors) {
        writer.write_all(color_commands(colors).as_bytes())?;
        painted.colors = Some(colors);
    }
    let Some(wanted) = wanted.filter(|_| supports_images()) else {
        if painted.image.take().is_some() {
            writer.write_all(delete_image().as_bytes())?;
        }
        return writer.flush();
    };
    match &painted.image {
        Some((shown, at)) if *shown == wanted => {
            if *at != clears {
                queue!(writer, SavePosition, MoveTo(0, 0))?;
                writer.write_all(place_image(cells).as_bytes())?;
                queue!(writer, RestorePosition)?;
                painted.image = Some((wanted, clears));
            }
            return writer.flush();
        }
        _ => {}
    }
    match &painted.ready {
        Some((ready, png)) if *ready == wanted => {
            if let Some(png) = png {
                queue!(writer, SavePosition, MoveTo(0, 0))?;
                writer.write_all(send_image(png).as_bytes())?;
                writer.write_all(place_image(cells).as_bytes())?;
                queue!(writer, RestorePosition)?;
                painted.image = Some((wanted, clears));
            } else if painted.image.take().is_some() {
                writer.write_all(delete_image().as_bytes())?;
            }
        }
        _ if !painted.working => {
            painted.working = true;
            let decoded = painted
                .decoded
                .clone()
                .filter(|(path, _)| *path == wanted.path);
            let pixels = crossterm::terminal::window_size()
                .ok()
                .map(|size| (u32::from(size.width), u32::from(size.height)))
                .filter(|&(width, height)| width > 0 && height > 0);
            std::thread::spawn(move || {
                let decoded = match decoded {
                    Some((_, image)) => Ok(image),
                    None => read_image(&wanted.path).map(Arc::new),
                };
                let png = decoded
                    .as_ref()
                    .map_err(ToString::to_string)
                    .and_then(|image| fit(image, &wanted, pixels).map_err(|err| err.to_string()));
                if let Err(err) = &png {
                    tracing::warn!(%err, "failed to prepare the background image");
                }
                {
                    let mut painted = PAINTED.lock().unwrap_or_else(PoisonError::into_inner);
                    let painted = painted.get_or_insert_default();
                    painted.working = false;
                    painted.decoded = decoded.ok().map(|image| (wanted.path.clone(), image));
                    painted.ready = Some((wanted, png.ok()));
                }
                redraw();
            });
        }
        // The worker asks for another frame when it finishes, which starts any newer request.
        _ => {}
    }
    writer.flush()
}

/// Undo everything [`paint`] did. Call before leaving the full screen.
pub(crate) fn release(writer: &mut impl Write) -> io::Result<()> {
    // A panic while painting must not block the terminal's recovery.
    let mut painted = match PAINTED.try_lock() {
        Ok(painted) => painted,
        Err(std::sync::TryLockError::Poisoned(painted)) => painted.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            writer.write_all((delete_image() + RESET_COLORS).as_bytes())?;
            return Ok(());
        }
    };
    let Some(painted) = painted.as_mut() else {
        return Ok(());
    };
    if painted.image.take().is_some() {
        writer.write_all(delete_image().as_bytes())?;
    }
    if painted.colors.take().is_some() {
        writer.write_all(RESET_COLORS.as_bytes())?;
    }
    Ok(())
}

/// Text, background, cursor, then ANSI cyan, which much of the UI uses for emphasis.
const RESET_COLORS: &str = "\x1b]110\x1b\\\x1b]111\x1b\\\x1b]112\x1b\\\x1b]104;6;14\x1b\\";

fn color_commands((text, background, accent): (Option<Rgb>, Option<Rgb>, Option<Rgb>)) -> String {
    let set = |slot: &str, color: Option<Rgb>| {
        color.map_or_else(String::new, |color| {
            format!("\x1b]{slot};{}\x1b\\", to_hex(color))
        })
    };
    [
        RESET_COLORS.to_string(),
        set("10", text),
        set("11", background),
        set("12", accent),
        set("4;6", accent),
        set("4;14", accent),
    ]
    .concat()
}

fn delete_image() -> String {
    format!("\x1b_Ga=d,d=I,i={IMAGE_ID},q=2;\x1b\\")
}

/// Upload the pixels, replacing any earlier image.
fn send_image(png: &[u8]) -> String {
    let payload = base64::engine::general_purpose::STANDARD.encode(png);
    let mut command = delete_image();
    let mut start = 0;
    while start < payload.len() {
        let end = (start + CHUNK_SIZE).min(payload.len());
        let more = u8::from(end < payload.len());
        let header = if start == 0 {
            format!("a=t,t=d,f=100,i={IMAGE_ID},q=2,m={more}")
        } else {
            format!("m={more},q=2")
        };
        command.push_str(&format!("\x1b_G{header};{}\x1b\\", &payload[start..end]));
        start = end;
    }
    command
}

/// Show the uploaded image across the whole screen. The placement ID makes repeats replace it.
fn place_image(cells: Size) -> String {
    let (columns, rows) = (cells.width, cells.height);
    format!("\x1b_Ga=p,i={IMAGE_ID},p=1,c={columns},r={rows},z=-1,C=1,q=2;\x1b\\")
}

fn read_image(path: &Path) -> image::ImageResult<DynamicImage> {
    let reader = ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODED_BYTES);
    let image = crate::image_decode::decode_oriented(reader, limits)?;
    Ok(if image.width().max(image.height()) > MAX_EDGE {
        image.thumbnail(MAX_EDGE, MAX_EDGE)
    } else {
        image
    })
}

/// Crop to the window's shape and make translucent, so text stays readable.
fn fit(
    image: &DynamicImage,
    wanted: &Request,
    pixels: Option<(u32, u32)>,
) -> image::ImageResult<Vec<u8>> {
    // Cells are about twice as tall as they are wide.
    let (width, height) = pixels.unwrap_or((
        u32::from(wanted.cells.width.max(1)),
        u32::from(wanted.cells.height.max(1)) * 2,
    ));
    let scale =
        f64::from(MAX_EDGE.min(image.width().max(image.height()))) / f64::from(width.max(height));
    let side = |length: u32| ((f64::from(length) * scale).round() as u32).max(1);
    let mut canvas = image
        .resize_to_fill(side(width), side(height), FilterType::Triangle)
        .to_rgba8();
    for pixel in canvas.pixels_mut() {
        pixel.0[3] = (f32::from(pixel.0[3]) * wanted.opacity).round() as u8;
    }
    let mut png = Vec::new();
    canvas.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)?;
    Ok(png)
}

#[cfg(test)]
#[path = "backdrop_tests.rs"]
mod tests;
