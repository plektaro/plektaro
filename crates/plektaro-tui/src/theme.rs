// SPDX-License-Identifier: AGPL-3.0-or-later
//! The design tokens (`plektaro_sdk::brand`, generated from `brand/tokens.toml`) as terminal styles: truecolor where
//! the terminal says it has it (`COLORTERM=truecolor|24bit`), else the nearest of the 256 xterm colours; none at all
//! with `NO_COLOR` (no-color.org) – then only bold, dim and reverse tell things apart. The terminal's own background
//! and text colour stay; the tokens' colours on dark are used, as most terminals are dark.

use plektaro_sdk::brand::{Color as BrandColor, Pair, color};
use ratatui::style::{Color, Modifier, Style};

/// How many colours the terminal shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    /// 24-bit colour.
    TrueColor,
    /// The 256 xterm colours.
    Ansi256,
    /// No colour (`NO_COLOR`).
    None,
}

impl ColorMode {
    /// From the environment: `NO_COLOR` (any non-empty value) wins, then `COLORTERM`.
    pub fn detect() -> ColorMode {
        Self::from_env(std::env::var("NO_COLOR").ok().as_deref(), std::env::var("COLORTERM").ok().as_deref())
    }

    /// From the values of `NO_COLOR` and `COLORTERM`.
    pub fn from_env(no_color: Option<&str>, colorterm: Option<&str>) -> ColorMode {
        if no_color.is_some_and(|v| !v.is_empty()) {
            ColorMode::None
        } else if colorterm.is_some_and(|c| matches!(c.to_ascii_lowercase().as_str(), "truecolor" | "24bit")) {
            ColorMode::TrueColor
        } else {
            ColorMode::Ansi256
        }
    }
}

/// The nearest of the 256 xterm colours: the 6×6×6 cube (16–231) or the grey ramp (232–255).
pub fn nearest_256(rgb: [u8; 3]) -> u8 {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let level = |v: u8| LEVELS.iter().enumerate().min_by_key(|(_, l)| l.abs_diff(v)).map_or(0, |(i, _)| i);
    let distance = |a: [u8; 3]| a.iter().zip(rgb).map(|(x, y)| u32::from(x.abs_diff(y)).pow(2)).sum::<u32>();
    let [r, g, b] = rgb.map(level);
    let cube = [LEVELS[r], LEVELS[g], LEVELS[b]];
    let mean = (rgb.iter().map(|&v| u32::from(v)).sum::<u32>() / 3) as u8;
    let step = (mean.saturating_sub(8) / 10).min(23);
    let grey = 8 + 10 * step;
    if distance([grey; 3]) < distance(cube) { 232 + step } else { 16 + 36 * r as u8 + 6 * g as u8 + b as u8 }
}

/// The styles of the terminal interface.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    /// How many colours the terminal shows.
    pub mode: ColorMode,
}

impl Theme {
    /// A theme for a terminal with these colours.
    pub fn new(mode: ColorMode) -> Theme {
        Theme { mode }
    }

    /// A theme for this terminal.
    pub fn detect() -> Theme {
        Theme::new(ColorMode::detect())
    }

    fn color(&self, c: BrandColor) -> Option<Color> {
        let [r, g, b] = c.rgb;
        match self.mode {
            ColorMode::TrueColor => Some(Color::Rgb(r, g, b)),
            ColorMode::Ansi256 => Some(Color::Indexed(nearest_256(c.rgb))),
            ColorMode::None => None,
        }
    }

    fn fg(&self, pair: Pair) -> Style {
        self.color(pair.dark).map_or_else(Style::default, |c| Style::default().fg(c))
    }

    /// Hints and other secondary text.
    pub fn muted(&self) -> Style {
        match self.mode {
            ColorMode::None => Style::default().add_modifier(Modifier::DIM),
            _ => self.fg(color::TEXT_MUTED),
        }
    }

    /// Titles: the accent, bold.
    pub fn title(&self) -> Style {
        self.fg(color::ACCENT).add_modifier(Modifier::BOLD)
    }

    /// Frames around parts of the screen.
    pub fn border(&self) -> Style {
        self.fg(color::TEXT_MUTED)
    }

    /// The selected row: text on the accent.
    pub fn selected(&self) -> Style {
        match (self.color(color::ACCENT.dark), self.color(color::ON_ACCENT.dark)) {
            (Some(bg), Some(fg)) => Style::default().bg(bg).fg(fg),
            _ => Style::default().add_modifier(Modifier::REVERSED),
        }
    }

    /// A key and its action at the bottom.
    pub fn key(&self) -> Style {
        self.fg(color::ACCENT).add_modifier(Modifier::BOLD)
    }

    /// Something refused or failed.
    pub fn danger(&self) -> Style {
        match self.mode {
            ColorMode::None => Style::default().add_modifier(Modifier::BOLD),
            _ => self.fg(color::DANGER),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_mode_follows_the_environment() {
        assert_eq!(ColorMode::from_env(Some("1"), Some("truecolor")), ColorMode::None);
        assert_eq!(ColorMode::from_env(Some(""), Some("24bit")), ColorMode::TrueColor);
        assert_eq!(ColorMode::from_env(None, Some("TrueColor")), ColorMode::TrueColor);
        assert_eq!(ColorMode::from_env(None, None), ColorMode::Ansi256);
    }

    #[test]
    fn colours_map_to_the_nearest_of_256() {
        assert_eq!(nearest_256([0, 0, 0]), 16);
        assert_eq!(nearest_256([255, 255, 255]), 231);
        assert_eq!(nearest_256([255, 0, 0]), 196);
        assert_eq!(nearest_256([128, 128, 128]), 244);
        // The accent on dark, #4C9BFF: a blue of the cube.
        assert_eq!(nearest_256(color::ACCENT.dark.rgb), 69);
    }

    #[test]
    fn without_colour_only_modifiers_remain() {
        let theme = Theme::new(ColorMode::None);
        assert_eq!(theme.selected(), Style::default().add_modifier(Modifier::REVERSED));
        assert_eq!(theme.border(), Style::default());
    }
}
