//! Palettes, glyph modes and motion preferences for the live terminal UI.
//!
//! ADR-004 keeps theme tokens as data: every colour and marker the full-screen
//! app paints is a constant here. The palettes are plain sRGB values rather
//! than terminal colour names so the contrast gate below can compute a real
//! WCAG ratio instead of trusting a magic number.

#![forbid(unsafe_code)]

use ratatui::style::{Color, Modifier, Style};

/// One sRGB colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    /// Red channel.
    pub r: u8,
    /// Green channel.
    pub g: u8,
    /// Blue channel.
    pub b: u8,
}

impl Rgb {
    /// Build a colour from its channels.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// The colour a ratatui widget understands.
    #[must_use]
    pub const fn color(self) -> Color {
        Color::Rgb(self.r, self.g, self.b)
    }

    /// A foreground style in this colour.
    #[must_use]
    pub fn foreground(self) -> Style {
        Style::new().fg(self.color())
    }

    /// WCAG 2.x relative luminance, from the sRGB channels.
    #[must_use]
    pub fn relative_luminance(self) -> f64 {
        fn linear(channel: u8) -> f64 {
            let value = f64::from(channel) / 255.0;
            if value <= 0.040_45 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linear(self.r) + 0.7152 * linear(self.g) + 0.0722 * linear(self.b)
    }
}

/// The WCAG contrast ratio between two colours: 1.0 identical, 21.0 black on
/// white.
#[must_use]
pub fn contrast_ratio(a: Rgb, b: Rgb) -> f64 {
    let (first, second) = (a.relative_luminance(), b.relative_luminance());
    let (lighter, darker) = if first >= second {
        (first, second)
    } else {
        (second, first)
    };
    (lighter + 0.05) / (darker + 0.05)
}

/// WCAG AA for body text.
pub const AA_BODY: f64 = 4.5;
/// WCAG AA for large text and for interface boundaries.
pub const AA_LARGE: f64 = 3.0;

/// One foreground/background pair the interface paints, with the threshold it
/// has to meet.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pair {
    /// Where the pair is used, so a failing run names it.
    pub role: &'static str,
    /// Text or line colour.
    pub fg: Rgb,
    /// Colour behind it.
    pub bg: Rgb,
    /// Large text and interface boundaries answer to the 3:1 threshold.
    pub large: bool,
}

impl Pair {
    /// The ratio this pair must reach.
    #[must_use]
    pub fn threshold(self) -> f64 {
        if self.large { AA_LARGE } else { AA_BODY }
    }

    /// The ratio the two colours actually have.
    #[must_use]
    pub fn ratio(self) -> f64 {
        contrast_ratio(self.fg, self.bg)
    }

    /// Whether the pair meets its threshold.
    #[must_use]
    pub fn passes(self) -> bool {
        self.ratio() >= self.threshold()
    }
}

/// Every colour one theme paints with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Stable identifier, the value `[ui].theme` and `/theme` use.
    pub name: &'static str,
    /// Human label for the theme picker.
    pub title: &'static str,
    /// The window behind everything.
    pub background: Rgb,
    /// Blocks drawn on top of the background: the status bar, the composer.
    pub panel: Rgb,
    /// Answer text.
    pub body: Rgb,
    /// Tool output, hints, and other secondary text.
    pub muted: Rgb,
    /// Prompts, the cursor, and the user's own turns.
    pub accent: Rgb,
    /// Failures and refused calls.
    pub error: Rgb,
    /// Completed work worth confirming.
    pub ok: Rgb,
    /// Panel and composer frames.
    pub border: Rgb,
}

impl Palette {
    /// The whole-window style.
    #[must_use]
    pub fn canvas(&self) -> Style {
        Style::new()
            .fg(self.body.color())
            .bg(self.background.color())
    }

    /// Answer text.
    #[must_use]
    pub fn body_style(&self) -> Style {
        self.body.foreground()
    }

    /// Secondary text.
    #[must_use]
    pub fn muted_style(&self) -> Style {
        self.muted.foreground()
    }

    /// The person's own words and the prompt marker.
    #[must_use]
    pub fn accent_style(&self) -> Style {
        self.accent.foreground().add_modifier(Modifier::BOLD)
    }

    /// Failures.
    #[must_use]
    pub fn error_style(&self) -> Style {
        self.error.foreground()
    }

    /// Completed work.
    #[must_use]
    pub fn ok_style(&self) -> Style {
        self.ok.foreground()
    }

    /// A block sitting on the background.
    #[must_use]
    pub fn panel_style(&self) -> Style {
        Style::new().fg(self.body.color()).bg(self.panel.color())
    }

    /// A frame around a panel.
    #[must_use]
    pub fn border_style(&self) -> Style {
        self.border.foreground()
    }

    /// Every pair this palette paints, for the contrast gate.
    #[must_use]
    pub fn pairs(&self) -> Vec<Pair> {
        let mut pairs = Vec::new();
        for (role, fg) in [
            ("body", self.body),
            ("muted", self.muted),
            ("accent", self.accent),
            ("error", self.error),
            ("ok", self.ok),
        ] {
            pairs.push(Pair {
                role,
                fg,
                bg: self.background,
                large: false,
            });
            pairs.push(Pair {
                role,
                fg,
                bg: self.panel,
                large: false,
            });
        }
        for bg in [self.background, self.panel] {
            pairs.push(Pair {
                role: "border",
                fg: self.border,
                bg,
                large: true,
            });
        }
        pairs
    }
}

/// The default dark palette.
pub const NIKI: Palette = Palette {
    name: "niki",
    title: "Niki",
    background: Rgb::new(0x10, 0x10, 0x14),
    panel: Rgb::new(0x1b, 0x1c, 0x22),
    body: Rgb::new(0xe6, 0xe7, 0xec),
    muted: Rgb::new(0xaa, 0xb0, 0xbd),
    accent: Rgb::new(0x8e, 0xc7, 0xff),
    error: Rgb::new(0xff, 0x9d, 0x9d),
    ok: Rgb::new(0xa8, 0xe6, 0xa1),
    border: Rgb::new(0x6b, 0x72, 0x80),
};

/// Light and high contrast, for a bright room or a dim laptop panel.
pub const HIGH_CONTRAST: Palette = Palette {
    name: "high-contrast",
    title: "High contrast",
    background: Rgb::new(0xff, 0xff, 0xff),
    panel: Rgb::new(0xee, 0xee, 0xee),
    body: Rgb::new(0x10, 0x10, 0x10),
    muted: Rgb::new(0x3d, 0x3d, 0x3d),
    accent: Rgb::new(0x00, 0x3a, 0x8c),
    error: Rgb::new(0xa1, 0x12, 0x12),
    ok: Rgb::new(0x0a, 0x5c, 0x1e),
    border: Rgb::new(0x5f, 0x5f, 0x5f),
};

/// Okabe–Ito hues on a dark ground, for a viewer who cannot separate red from
/// green.
pub const COLORBLIND: Palette = Palette {
    name: "colorblind",
    title: "Colour-blind safe",
    background: Rgb::new(0x16, 0x17, 0x1d),
    panel: Rgb::new(0x21, 0x23, 0x2b),
    body: Rgb::new(0xec, 0xef, 0xf4),
    muted: Rgb::new(0xb6, 0xba, 0xc6),
    accent: Rgb::new(0x56, 0xb4, 0xe9),
    error: Rgb::new(0xf0, 0x82, 0x4a),
    ok: Rgb::new(0x4f, 0xc7, 0x9b),
    border: Rgb::new(0x6f, 0x7a, 0x86),
};

/// Greys only, for a terminal with no colour at all. Meaning is carried by
/// weight and markers rather than hue.
pub const MONO: Palette = Palette {
    name: "mono",
    title: "Monochrome",
    background: Rgb::new(0x0b, 0x0b, 0x0b),
    panel: Rgb::new(0x1a, 0x1a, 0x1a),
    body: Rgb::new(0xf2, 0xf2, 0xf2),
    muted: Rgb::new(0xb3, 0xb3, 0xb3),
    accent: Rgb::new(0xff, 0xff, 0xff),
    error: Rgb::new(0xff, 0xff, 0xff),
    ok: Rgb::new(0xe0, 0xe0, 0xe0),
    border: Rgb::new(0x70, 0x70, 0x70),
};

/// Every palette, in the order `/theme` cycles them.
pub const PALETTES: [Palette; 4] = [NIKI, HIGH_CONTRAST, COLORBLIND, MONO];

/// The palette `name` selects, accepting the documented aliases.
#[must_use]
pub fn palette(name: &str) -> Option<&'static Palette> {
    let wanted = name.trim().to_ascii_lowercase();
    let wanted = match wanted.as_str() {
        "dark" | "default" | "niki-dark" => "niki",
        "light" | "high_contrast" | "highcontrast" => "high-contrast",
        "colour-blind" | "color-blind" | "colourblind" | "cb" => "colorblind",
        "monochrome" | "grey" | "gray" => "mono",
        other => other,
    };
    PALETTES.iter().find(|palette| palette.name == wanted)
}

/// `[ui].theme` when it names a palette, and the default elsewhere.
#[must_use]
pub fn palette_or_default(name: Option<&str>) -> &'static Palette {
    name.and_then(palette).unwrap_or(&NIKI)
}

/// The palette after `current` in [`PALETTES`], wrapping at the end.
#[must_use]
pub fn next_palette(current: &str) -> &'static Palette {
    let index = PALETTES
        .iter()
        .position(|palette| palette.name == current)
        .unwrap_or(0);
    &PALETTES[(index + 1) % PALETTES.len()]
}

/// How many colours the terminal shows.
///
/// Every palette is written in 24-bit colour; a terminal that cannot show it
/// gets the nearest colour of the 256-colour cube, and one that should show
/// none (`NO_COLOR`, a `dumb` terminal) gets the terminal's own colours, with
/// selections drawn in reverse video so they stay visible.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ColorDepth {
    /// 24-bit colour.
    #[default]
    TrueColor,
    /// The xterm 256-colour palette.
    Ansi256,
    /// No colour at all.
    None,
}

impl ColorDepth {
    /// Read the depth from the process environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self::detect(|name| std::env::var(name).ok())
    }

    /// Decide the depth from environment lookups.
    ///
    /// `NIKI_COLOR` (`truecolor`, `256`, `none`) wins. Then `NO_COLOR` with any
    /// value and `TERM=dumb` mean no colour; `COLORTERM=truecolor`, a terminal
    /// known to support 24-bit colour, or a `TERM` that says so mean 24-bit.
    /// Anything else, including Apple Terminal and an unknown terminal over
    /// SSH, gets 256 colours, which every current terminal supports.
    #[must_use]
    pub fn detect(env: impl Fn(&str) -> Option<String>) -> Self {
        let value = |name: &str| env(name).map(|value| value.trim().to_ascii_lowercase());
        match value("NIKI_COLOR").as_deref() {
            Some("truecolor" | "24bit" | "24-bit" | "rgb") => return Self::TrueColor,
            Some("256" | "ansi256" | "256color") => return Self::Ansi256,
            Some("none" | "off" | "0" | "no" | "mono") => return Self::None,
            _ => {}
        }
        if env("NO_COLOR").is_some_and(|value| !value.is_empty()) {
            return Self::None;
        }
        let term = value("TERM").unwrap_or_default();
        if term == "dumb" {
            return Self::None;
        }
        if matches!(value("COLORTERM").as_deref(), Some("truecolor" | "24bit")) {
            return Self::TrueColor;
        }
        let program = value("TERM_PROGRAM").unwrap_or_default();
        if program == "apple_terminal" {
            return Self::Ansi256;
        }
        let known_program = matches!(
            program.as_str(),
            "iterm.app" | "wezterm" | "vscode" | "ghostty" | "hyper" | "tabby" | "rio" | "zed"
        );
        let known_term = [
            "direct",
            "truecolor",
            "kitty",
            "alacritty",
            "foot",
            "wezterm",
            "ghostty",
        ]
        .iter()
        .any(|name| term.contains(name));
        if known_program
            || known_term
            || env("WT_SESSION").is_some()
            || env("KITTY_WINDOW_ID").is_some()
        {
            return Self::TrueColor;
        }
        Self::Ansi256
    }

    /// The colour to paint instead of `color` at this depth.
    #[must_use]
    pub fn adapt(self, color: Color) -> Color {
        match (self, color) {
            (Self::TrueColor, color) => color,
            (Self::Ansi256, Color::Rgb(r, g, b)) => Color::Indexed(ansi256(r, g, b)),
            (Self::Ansi256, color) => color,
            (Self::None, _) => Color::Reset,
        }
    }

    /// The word `/status` and `niki doctor` print.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::TrueColor => "24-bit",
            Self::Ansi256 => "256 colours",
            Self::None => "no colour",
        }
    }
}

/// The xterm 256-colour index nearest to an sRGB colour.
///
/// Both the 6×6×6 cube (16–231) and the 24-step grey ramp (232–255) are
/// tried, and the closer one by squared distance wins.
#[must_use]
pub fn ansi256(r: u8, g: u8, b: u8) -> u8 {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let nearest_level = |channel: u8| -> usize {
        LEVELS
            .iter()
            .enumerate()
            .min_by_key(|(_, level)| (i32::from(**level) - i32::from(channel)).abs())
            .map_or(0, |(index, _)| index)
    };
    let distance = |a: (u8, u8, u8)| -> i32 {
        let d = |x: u8, y: u8| (i32::from(x) - i32::from(y)).pow(2);
        d(a.0, r) + d(a.1, g) + d(a.2, b)
    };
    let (ri, gi, bi) = (nearest_level(r), nearest_level(g), nearest_level(b));
    let cube = (LEVELS[ri], LEVELS[gi], LEVELS[bi]);
    let cube_index = 16 + 36 * ri + 6 * gi + bi;

    let average = (u16::from(r) + u16::from(g) + u16::from(b)) / 3;
    let step = ((i32::from(average) - 8 + 5) / 10).clamp(0, 23);
    let grey_level = u8::try_from(8 + step * 10).unwrap_or(238);
    let grey_index = 232 + usize::try_from(step).unwrap_or(0);

    let index = if distance((grey_level, grey_level, grey_level)) < distance(cube) {
        grey_index
    } else {
        cube_index
    };
    u8::try_from(index).unwrap_or(231)
}

/// Whether the terminal can paint the markers the UI prefers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GlyphMode {
    /// Braille and box-drawing markers.
    #[default]
    Unicode,
    /// Only characters in the ASCII range.
    Ascii,
}

impl GlyphMode {
    /// Read a flag such as `NIKI_ASCII=1`. The value turns ASCII mode on.
    #[must_use]
    pub fn from_value(value: Option<&str>) -> Self {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("1" | "true" | "yes" | "on" | "ascii") => Self::Ascii,
            _ => Self::Unicode,
        }
    }

    /// Resolve the setting from configuration and the environment.
    ///
    /// `NIKI_ASCII` wins when it names a mode, so a recording or a CI run is
    /// deterministic even when the file asks for the other one. An
    /// unrecognised value in either place falls through to the other, then to
    /// [`Self::Unicode`].
    #[must_use]
    pub fn resolve(config: Option<&str>, environment: Option<&str>) -> Self {
        let mode = |value: &str| match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" | "ascii" => Some(Self::Ascii),
            "0" | "false" | "no" | "off" | "unicode" | "braille" => Some(Self::Unicode),
            _ => None,
        };
        environment
            .and_then(mode)
            .or_else(|| config.and_then(mode))
            .unwrap_or(Self::Unicode)
    }

    /// Whether the ASCII registry is selected.
    #[must_use]
    pub fn is_ascii(self) -> bool {
        self == Self::Ascii
    }

    /// The characters to frame a panel with.
    #[must_use]
    pub fn border(self) -> BorderSet {
        if self.is_ascii() {
            ASCII_BORDER
        } else {
            ratatui::symbols::border::ROUNDED
        }
    }
}

/// The characters a frame around a panel is drawn with.
pub type BorderSet = ratatui::symbols::border::Set;

/// A frame drawn with `+`, `-` and `|`, for a terminal without box drawing.
pub const ASCII_BORDER: BorderSet = BorderSet {
    top_left: "+",
    top_right: "+",
    bottom_left: "+",
    bottom_right: "+",
    vertical_left: "|",
    vertical_right: "|",
    horizontal_top: "-",
    horizontal_bottom: "-",
};

/// Whether the interface may animate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Motion {
    /// Spinners and other timed decoration.
    #[default]
    Full,
    /// Nothing that moves on its own.
    Reduced,
}

impl Motion {
    /// Read a flag such as `NIKI_REDUCED_MOTION=1`.
    #[must_use]
    pub fn from_value(value: Option<&str>) -> Self {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("1" | "true" | "yes" | "on" | "reduce" | "reduced") => Self::Reduced,
            _ => Self::Full,
        }
    }

    /// Resolve the setting from configuration and the environment.
    ///
    /// The environment wins so a recording or a CI run is deterministic even
    /// when the checked-in config asks for full motion. An unrecognised value
    /// in either place falls through to the other, and then to [`Self::Full`].
    #[must_use]
    pub fn resolve(config: Option<&str>, environment: Option<&str>) -> Self {
        let reduced = |value: &str| match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" | "reduce" | "reduced" => Some(true),
            "0" | "false" | "no" | "off" | "full" => Some(false),
            _ => None,
        };
        match environment
            .and_then(reduced)
            .or_else(|| config.and_then(reduced))
        {
            Some(true) => Self::Reduced,
            Some(false) | None => Self::Full,
        }
    }

    /// Whether a spinner may advance.
    #[must_use]
    pub fn allows_spinner(self) -> bool {
        self == Self::Full
    }
}

/// The named effects that may be switched off one at a time.
///
/// One master [`Motion`] flag decides whether anything moves; these decide
/// whether a feature is drawn at all. Turning one off removes the animation,
/// never the information behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Effects {
    /// The welcome block on the first screen.
    pub welcome: bool,
    /// The spinner beside the turn state.
    pub progress: bool,
    /// The activity marker on a tool call that is still running.
    pub shimmer: bool,
    /// The terminal window title.
    pub title: bool,
}

impl Effects {
    /// Every effect on, the default.
    pub const ALL: Self = Self {
        welcome: true,
        progress: true,
        shimmer: true,
        title: true,
    };

    /// Resolve each effect from its setting, absent meaning on.
    #[must_use]
    pub fn from_values(
        welcome: Option<bool>,
        progress: Option<bool>,
        shimmer: Option<bool>,
        title: Option<bool>,
    ) -> Self {
        Self {
            welcome: welcome.unwrap_or(true),
            progress: progress.unwrap_or(true),
            shimmer: shimmer.unwrap_or(true),
            title: title.unwrap_or(true),
        }
    }
}

impl Default for Effects {
    fn default() -> Self {
        Self::ALL
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_bounds_are_the_wcag_ones() {
        let black = Rgb::new(0, 0, 0);
        let white = Rgb::new(255, 255, 255);
        assert!((contrast_ratio(black, white) - 21.0).abs() < 0.01);
        assert!((contrast_ratio(white, white) - 1.0).abs() < f64::EPSILON);
        assert!((contrast_ratio(black, black) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn every_palette_meets_wcag_aa_for_its_pairs() {
        for palette in PALETTES {
            for pair in palette.pairs() {
                assert!(
                    pair.passes(),
                    "{} {} on {:?} is {:.2}:1, needs {:.1}:1",
                    palette.name,
                    pair.role,
                    pair.bg,
                    pair.ratio(),
                    pair.threshold()
                );
            }
        }
    }

    #[test]
    fn the_monochrome_palette_has_no_hue() {
        for (role, colour) in [
            ("background", MONO.background),
            ("panel", MONO.panel),
            ("body", MONO.body),
            ("muted", MONO.muted),
            ("accent", MONO.accent),
            ("error", MONO.error),
            ("ok", MONO.ok),
            ("border", MONO.border),
        ] {
            assert!(
                colour.r == colour.g && colour.g == colour.b,
                "mono {role} is not grey: {colour:?}"
            );
        }
    }

    #[test]
    fn palettes_are_distinct_and_named() {
        for (index, palette) in PALETTES.iter().enumerate() {
            assert!(!palette.name.is_empty() && !palette.title.is_empty());
            assert!(
                PALETTES
                    .iter()
                    .skip(index + 1)
                    .all(|other| other.name != palette.name),
                "duplicate palette name {}",
                palette.name
            );
        }
        assert!(PALETTES.len() >= 4);
        let light = &HIGH_CONTRAST;
        assert!(light.background.relative_luminance() > light.body.relative_luminance());
        let dark = &NIKI;
        assert!(dark.background.relative_luminance() < dark.body.relative_luminance());
    }

    #[test]
    fn theme_names_and_aliases_resolve() {
        assert_eq!(palette("niki"), Some(&NIKI));
        assert_eq!(palette(" NIKI "), Some(&NIKI));
        assert_eq!(palette("dark"), Some(&NIKI));
        assert_eq!(palette("light"), Some(&HIGH_CONTRAST));
        assert_eq!(palette("high-contrast"), Some(&HIGH_CONTRAST));
        assert_eq!(palette("colour-blind"), Some(&COLORBLIND));
        assert_eq!(palette("monochrome"), Some(&MONO));
        assert_eq!(palette("no-such-theme"), None);
        assert_eq!(palette_or_default(None), &NIKI);
        assert_eq!(palette_or_default(Some("no-such-theme")), &NIKI);
        assert_eq!(palette_or_default(Some("mono")), &MONO);
    }

    #[test]
    fn cycling_visits_every_palette_once() {
        let mut seen = vec![NIKI.name];
        let mut current = next_palette(NIKI.name);
        while current.name != NIKI.name {
            assert!(!seen.contains(&current.name), "{} twice", current.name);
            seen.push(current.name);
            current = next_palette(current.name);
        }
        assert_eq!(seen.len(), PALETTES.len());
        assert_eq!(next_palette("unknown").name, HIGH_CONTRAST.name);
    }

    #[test]
    fn glyph_resolution_prefers_the_environment() {
        assert_eq!(
            GlyphMode::resolve(Some("ascii"), Some("0")),
            GlyphMode::Unicode
        );
        assert_eq!(
            GlyphMode::resolve(Some("unicode"), Some("1")),
            GlyphMode::Ascii
        );
        assert_eq!(GlyphMode::resolve(Some("ascii"), None), GlyphMode::Ascii);
        assert_eq!(
            GlyphMode::resolve(Some("unicode"), None),
            GlyphMode::Unicode
        );
        assert_eq!(GlyphMode::resolve(None, Some("0")), GlyphMode::Unicode);
        assert_eq!(
            GlyphMode::resolve(Some("nonsense"), Some("nonsense")),
            GlyphMode::Unicode
        );
        assert_eq!(
            GlyphMode::resolve(Some("nonsense"), Some("ascii")),
            GlyphMode::Ascii
        );
    }

    #[test]
    fn flags_read_the_environment_values() {
        for value in ["1", "true", "yes", "on", "ASCII"] {
            assert_eq!(GlyphMode::from_value(Some(value)), GlyphMode::Ascii);
        }
        for value in ["1", "true", "yes", "on", "reduced"] {
            assert_eq!(Motion::from_value(Some(value)), Motion::Reduced);
        }
        for value in ["0", "false", "no", "off", ""] {
            assert_eq!(GlyphMode::from_value(Some(value)), GlyphMode::Unicode);
            assert_eq!(Motion::from_value(Some(value)), Motion::Full);
        }
        assert_eq!(GlyphMode::from_value(None), GlyphMode::Unicode);
        assert_eq!(Motion::from_value(None), Motion::Full);
        assert!(Motion::Full.allows_spinner());
        assert!(!Motion::Reduced.allows_spinner());
    }

    #[test]
    fn motion_resolution_lets_the_environment_win() {
        assert_eq!(Motion::resolve(None, None), Motion::Full);
        assert_eq!(Motion::resolve(Some("reduced"), None), Motion::Reduced);
        assert_eq!(Motion::resolve(Some("full"), Some("1")), Motion::Reduced);
        assert_eq!(Motion::resolve(Some("reduced"), Some("0")), Motion::Full);
        assert_eq!(
            Motion::resolve(Some("nonsense"), None),
            Motion::Full,
            "an unreadable value falls through to the default"
        );
        assert_eq!(Motion::resolve(None, Some("nonsense")), Motion::Full);
    }

    #[test]
    fn a_missing_effect_setting_means_on() {
        assert_eq!(Effects::default(), Effects::ALL);
        assert_eq!(Effects::from_values(None, None, None, None), Effects::ALL);
        assert_eq!(
            Effects::from_values(Some(false), None, Some(false), None),
            Effects {
                welcome: false,
                progress: true,
                shimmer: false,
                title: true,
            }
        );
    }

    #[test]
    fn colour_depth_follows_the_environment() {
        let with = |pairs: &[(&str, &str)]| {
            let pairs: Vec<(String, String)> = pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            ColorDepth::detect(move |name| {
                pairs
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.clone())
            })
        };
        assert_eq!(with(&[("COLORTERM", "truecolor")]), ColorDepth::TrueColor);
        assert_eq!(with(&[("TERM", "xterm-256color")]), ColorDepth::Ansi256);
        assert_eq!(with(&[]), ColorDepth::Ansi256);
        assert_eq!(
            with(&[
                ("TERM_PROGRAM", "Apple_Terminal"),
                ("TERM", "xterm-256color")
            ]),
            ColorDepth::Ansi256
        );
        assert_eq!(
            with(&[("TERM_PROGRAM", "iTerm.app")]),
            ColorDepth::TrueColor
        );
        assert_eq!(with(&[("WT_SESSION", "x")]), ColorDepth::TrueColor);
        assert_eq!(with(&[("TERM", "xterm-kitty")]), ColorDepth::TrueColor);
        assert_eq!(
            with(&[("NO_COLOR", "1"), ("COLORTERM", "truecolor")]),
            ColorDepth::None
        );
        assert_eq!(with(&[("NO_COLOR", "")]), ColorDepth::Ansi256);
        assert_eq!(with(&[("TERM", "dumb")]), ColorDepth::None);
        assert_eq!(
            with(&[("NIKI_COLOR", "truecolor"), ("NO_COLOR", "1")]),
            ColorDepth::TrueColor
        );
        assert_eq!(with(&[("NIKI_COLOR", "none")]), ColorDepth::None);
    }

    #[test]
    fn rgb_maps_to_the_nearest_256_colour() {
        assert_eq!(ansi256(0, 0, 0), 16);
        assert_eq!(ansi256(255, 255, 255), 231);
        assert_eq!(ansi256(255, 0, 0), 196);
        assert_eq!(ansi256(0x80, 0x80, 0x80), 244);
        assert_eq!(ansi256(0x10, 0x10, 0x14), 233);
        assert_eq!(
            ColorDepth::Ansi256.adapt(Color::Rgb(255, 0, 0)),
            Color::Indexed(196)
        );
        assert_eq!(ColorDepth::Ansi256.adapt(Color::Reset), Color::Reset);
        assert_eq!(ColorDepth::None.adapt(Color::Rgb(1, 2, 3)), Color::Reset);
        assert_eq!(
            ColorDepth::TrueColor.adapt(Color::Rgb(1, 2, 3)),
            Color::Rgb(1, 2, 3)
        );
    }
}
