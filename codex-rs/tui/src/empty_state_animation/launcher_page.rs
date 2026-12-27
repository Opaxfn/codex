//! The first page when a launcher runs the UI: the T3 logo turns once, then the projects appear
//! below it and stay until the conversation starts.

use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use ratatui::style::Modifier;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Widget;
use unicode_width::UnicodeWidthStr;

use super::*;
use crate::bottom_pane::slash_commands::ServiceTierCommand;
use crate::line_truncation::truncate_line_with_ellipsis_if_overflow;
use crate::style::accent_style;
use crate::style::secondary_text_style;
use crate::style::user_message_style;

const LOGO: Size = Size {
    width: 60,
    height: 21,
};
/// The logo leaves this share of its area empty above and below.
const LOGO_MARGIN: f32 = 0.14;
const MIN_LOGO_ROWS: u16 = 9;
const LIST_WIDTH: u16 = 56;
const INDENT: &str = "  ";

/// The logo turns once per run, so opening another project shows the projects straight away.
static TURNED: AtomicBool = AtomicBool::new(false);

impl EmptyStateAnimation {
    /// The folder of the open project, which the list highlights.
    pub(crate) fn set_folder(&mut self, folder: String) {
        self.folder = Some(folder);
    }

    /// Returns when to draw again, while the logo is moving.
    pub(crate) fn render_launcher_page(
        &mut self,
        available: Rect,
        buffer: &mut Buffer,
        motion: MotionMode,
    ) -> Option<Duration> {
        if crate::projects::launcher_command().is_none() || !self.eligible {
            return None;
        }
        self.render_page(
            crate::projects::commands(),
            crate::projects::environment(),
            available,
            buffer,
            motion,
        )
    }

    fn render_page(
        &mut self,
        projects: &[ServiceTierCommand],
        environment: &str,
        available: Rect,
        buffer: &mut Buffer,
        motion: MotionMode,
    ) -> Option<Duration> {
        let width = LIST_WIDTH.min(available.width.saturating_sub(/*rhs*/ 4));
        let mut list = project_lines(projects, environment, width);
        // Drop the gaps, then the second lines, then the last projects, when the page is short.
        let rows = |lines: &[Vec<Line>]| lines.iter().map(Vec::len).sum::<usize>() + 2;
        let gaps = projects.len().saturating_sub(1);
        let mut gap = 1;
        if rows(&list) + gaps > usize::from(available.height) {
            gap = 0;
        }
        if rows(&list) > usize::from(available.height) {
            for project in &mut list {
                project.truncate(1);
            }
        }
        let list_rows = ((rows(&list) + gaps * gap) as u16).min(available.height);
        let logo = logo_size(available, list_rows);
        let margin = (f32::from(logo.height) * LOGO_MARGIN) as u16;
        let page_rows = (logo.height + list_rows).saturating_sub(margin);
        let top = available.y + available.height.saturating_sub(page_rows) / 2;
        let centered = |y: u16, size: Size| Rect {
            x: available.x + available.width.saturating_sub(size.width) / 2,
            y,
            width: size.width,
            height: size.height,
        };

        if logo.height > 0 {
            let area = centered(top, logo);
            let still = motion == MotionMode::Reduced || TURNED.load(Ordering::Relaxed);
            if !still {
                if let Some(delay) = self.render_in(area, buffer, Presentation::Animated) {
                    return Some(delay);
                }
                TURNED.store(true, Ordering::Relaxed);
            } else {
                // One full turn, which faces forward.
                self.paint_frame(area, buffer, SETTLED_BLOSSOM, /*opacity*/ 1.0);
            }
        }

        let mut area = centered(
            top + logo.height.saturating_sub(margin),
            Size::new(width, list_rows),
        )
        .intersection(available);
        let bottom = area.bottom();
        area.height = 1;
        let mut put = |line: Line<'static>, style: Style| {
            if area.y < bottom {
                buffer.set_style(area, style);
                line.render(area, buffer);
                area.y += 1;
            }
        };
        put(
            Line::styled(format!("{INDENT}Projects"), secondary_text_style()),
            Style::default(),
        );
        put(Line::default(), Style::default());
        for (index, (project, lines)) in projects.iter().zip(list).enumerate() {
            if index > 0 && gap > 0 {
                put(Line::default(), Style::default());
            }
            let style = if self.folder.as_deref() == Some(project.id.as_str()) {
                user_message_style()
            } else {
                Style::default()
            };
            for line in lines {
                put(line, style);
            }
        }
        None
    }
}

/// The largest logo that leaves room for the list, or nothing when it would be too small to read.
fn logo_size(available: Rect, list_rows: u16) -> Size {
    let height = available.height.saturating_sub(list_rows).min(LOGO.height);
    let width = (height * LOGO.width / LOGO.height).min(available.width);
    let height = width * LOGO.height / LOGO.width;
    if height < MIN_LOGO_ROWS {
        Size::default()
    } else {
        Size::new(width, height)
    }
}

/// One entry per project, all the same size: its title and command, then where it is.
fn project_lines(
    projects: &[ServiceTierCommand],
    environment: &str,
    width: u16,
) -> Vec<Vec<Line<'static>>> {
    projects
        .iter()
        .map(|project| {
            let command = format!("/{} ", project.name);
            let title_width =
                usize::from(width).saturating_sub(INDENT.width() + command.width() + 1);
            let title = truncate_line_with_ellipsis_if_overflow(
                Line::from(project.description.clone()),
                title_width,
            )
            .to_string();
            let gap = title_width.saturating_sub(title.width()) + 1;
            let place = if crate::projects::is_no_project(project) {
                format!("{environment} · chat without a project")
            } else {
                format!("{environment} · {}", project.id)
            };
            vec![
                Line::from(vec![
                    INDENT.into(),
                    Span::styled(title, Style::default().add_modifier(Modifier::BOLD)),
                    " ".repeat(gap).into(),
                    Span::styled(command, accent_style()),
                ]),
                truncate_line_with_ellipsis_if_overflow(
                    Line::from(vec![
                        INDENT.into(),
                        Span::styled(place, secondary_text_style()),
                    ]),
                    usize::from(width),
                ),
            ]
        })
        .collect()
}

#[cfg(test)]
#[path = "launcher_page_tests.rs"]
mod tests;
