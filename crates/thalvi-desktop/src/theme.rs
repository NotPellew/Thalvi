//! The fixed palettes the four looks draw with.

use crate::config::{ColorScheme, Look};

pub mod overlay;

/// `#rrggbb` or `#rrggbbaa`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color([u8; 4]);

impl Color {
    /// Red, green, blue and alpha, each 0–255.
    #[must_use]
    pub const fn channels(self) -> [u8; 4] {
        self.0
    }
}

/// The shared colour roles, resolved for one look and scheme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub background: Color,
    pub surface: Color,
    pub raised: Color,
    pub text: Color,
    pub muted: Color,
    pub border: Color,
    pub accent: Color,
    pub on_accent: Color,
    pub secondary: Color,
    pub pending: Color,
    pub done: Color,
    pub failed: Color,
    pub live: Color,
    pub working: Color,
    pub quiet: Color,
}

include!(concat!(env!("OUT_DIR"), "/palette.rs"));

/// One scheme of a look.
#[derive(Clone, Debug, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per fixed decoration or effect"
)]
pub struct Scheme {
    pub palette: Palette,
    pub font_scale: f32,
    pub font_weight: u16,
    pub tracking: f32,
    pub spacing: f32,
    pub radius: u8,
    pub chamfer: u8,
    pub border_width: u8,
    pub opacity: f32,
    pub glow: f32,
    pub mesh: f32,
    pub scanlines: bool,
    pub corners: bool,
    pub shine: bool,
    pub pulse: bool,
}

/// A look's fixed palette, with a light scheme for Neon and Plain.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    look: Look,
    color_scheme: ColorScheme,
    pub dark: Scheme,
    pub light: Option<Scheme>,
}

impl Style {
    /// The look this palette draws.
    #[must_use]
    pub const fn look(&self) -> Look {
        self.look
    }

    /// The active scheme, falling back to the look's only scheme.
    #[must_use]
    pub fn scheme(&self, system_dark: bool) -> &Scheme {
        if self.is_dark(system_dark) {
            &self.dark
        } else {
            self.light.as_ref().unwrap_or(&self.dark)
        }
    }

    /// Whether the active scheme is the dark one.
    #[must_use]
    pub fn is_dark(&self, system_dark: bool) -> bool {
        let dark = match self.color_scheme {
            ColorScheme::System => system_dark,
            ColorScheme::Light => false,
            ColorScheme::Dark => true,
        };
        dark || self.light.is_none()
    }

    /// Applies a manual scheme to looks that offer both palettes.
    #[must_use]
    pub const fn with_color_scheme(mut self, color_scheme: ColorScheme) -> Self {
        self.color_scheme = color_scheme;
        self
    }

    /// The palette of `look`.
    #[must_use]
    pub fn of(look: Look) -> Self {
        let (dark, light) = match look {
            Look::Plain => (plain_dark(), Some(plain_light())),
            Look::Neon => (neon_dark(), Some(neon_light())),
            Look::Holo => (holo(), None),
            Look::Gunmetal => (gunmetal(), None),
        };
        Self {
            look,
            color_scheme: ColorScheme::System,
            dark,
            light,
        }
    }
}

fn plain_dark() -> Scheme {
    Scheme {
        palette: PLAIN_DARK_PALETTE,
        chamfer: 0,
        border_width: 1,
        opacity: 1.0,
        glow: 0.0,
        mesh: 0.0,
        scanlines: false,
        corners: false,
        shine: false,
        font_scale: 1.0,
        font_weight: 400,
        tracking: 0.0,
        spacing: 1.0,
        radius: 6,
        pulse: false,
    }
}

fn plain_light() -> Scheme {
    Scheme {
        palette: PLAIN_LIGHT_PALETTE,
        ..plain_dark()
    }
}

fn neon_dark() -> Scheme {
    Scheme {
        palette: NEON_DARK_PALETTE,
        chamfer: 0,
        border_width: 1,
        opacity: 0.92,
        glow: 0.25,
        mesh: 0.0,
        scanlines: false,
        corners: false,
        shine: false,
        font_scale: 1.0,
        font_weight: 700,
        tracking: 0.12,
        spacing: 1.0,
        radius: 6,
        pulse: true,
    }
}

fn neon_light() -> Scheme {
    Scheme {
        palette: NEON_LIGHT_PALETTE,
        opacity: 0.94,
        ..neon_dark()
    }
}

fn holo() -> Scheme {
    Scheme {
        palette: HOLO_DARK_PALETTE,
        chamfer: 7,
        border_width: 1,
        opacity: 0.45,
        glow: 0.6,
        mesh: 0.05,
        scanlines: true,
        corners: true,
        shine: true,
        font_scale: 1.0,
        font_weight: 700,
        tracking: 0.18,
        spacing: 1.0,
        radius: 0,
        pulse: true,
    }
}

fn gunmetal() -> Scheme {
    Scheme {
        palette: GUNMETAL_DARK_PALETTE,
        chamfer: 9,
        border_width: 5,
        opacity: 1.0,
        glow: 0.6,
        mesh: 0.06,
        scanlines: false,
        corners: false,
        shine: false,
        font_scale: 1.0,
        font_weight: 700,
        tracking: 0.18,
        spacing: 1.0,
        radius: 2,
        pulse: true,
    }
}

impl Look {
    /// The name the file uses.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Neon => "neon",
            Self::Holo => "holo",
            Self::Gunmetal => "gunmetal",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_overlay_draws_each_look_and_scheme_in_its_palettes_text_colours() {
        for (look, dark) in [
            (Look::Plain, true),
            (Look::Plain, false),
            (Look::Neon, true),
            (Look::Neon, false),
            (Look::Holo, true),
            (Look::Gunmetal, true),
        ] {
            let style = Style::of(look);
            let palette = style.scheme(dark).palette;
            let (accent, text, muted) = match look {
                Look::Plain | Look::Neon => {
                    let theme = overlay::Neon::resolve(&style, dark);
                    (theme.accent, theme.fg, theme.muted)
                }
                Look::Holo | Look::Gunmetal => {
                    let theme = overlay::Module::resolve(&style);
                    (theme.accent, theme.text, theme.muted)
                }
            };
            assert_eq!(accent, palette.accent.into(), "{look:?} dark {dark}");
            assert_eq!(text, palette.text.into(), "{look:?} dark {dark}");
            assert_eq!(muted, palette.muted.into(), "{look:?} dark {dark}");
            assert_eq!(
                style.light.is_some(),
                matches!(look, Look::Neon | Look::Plain),
                "{look:?}"
            );
        }
    }

    #[test]
    fn manual_schemes_override_the_system_on_looks_with_two_palettes() {
        for look in [Look::Plain, Look::Neon, Look::Holo, Look::Gunmetal] {
            let system = Style::of(look);
            let light = system.clone().with_color_scheme(ColorScheme::Light);
            let dark = system.clone().with_color_scheme(ColorScheme::Dark);
            assert_eq!(light.scheme(true), system.scheme(false), "{look:?}");
            assert_eq!(dark.scheme(false), system.scheme(true), "{look:?}");
        }
    }

    #[test]
    fn a_manual_scheme_colours_the_whole_overlay_like_the_same_scheme_under_auto() {
        for look in [Look::Plain, Look::Neon] {
            let auto = Style::of(look);
            for (manual, auto_dark) in [(ColorScheme::Dark, true), (ColorScheme::Light, false)] {
                let chosen = auto.clone().with_color_scheme(manual);
                let want = overlay::Neon::resolve(&auto, auto_dark);
                for system_dark in [true, false] {
                    let got = overlay::Neon::resolve(&chosen, system_dark);
                    assert_eq!(
                        got, want,
                        "{look:?} {manual:?} on system dark={system_dark}"
                    );
                }
            }
        }
    }

    #[test]
    fn plain_text_and_accent_meet_the_contrast_minimums_in_both_schemes() {
        let style = Style::of(Look::try_from("plain".to_owned()).unwrap());
        assert!(style.light.is_some(), "plain follows the system scheme");
        let channel = |value: u8| {
            let share = f64::from(value) / 255.0;
            if share <= 0.04045 {
                share / 12.92
            } else {
                ((share + 0.055) / 1.055).powf(2.4)
            }
        };
        let luminance = |color: Color| {
            let [r, g, b, _] = color.channels();
            0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
        };
        let ratio = |foreground: Color, background: Color| {
            let (light, dark) = (
                luminance(foreground).max(luminance(background)),
                luminance(foreground).min(luminance(background)),
            );
            (light + 0.05) / (dark + 0.05)
        };
        for (dark, scheme) in [(true, style.scheme(true)), (false, style.scheme(false))] {
            for (what, foreground, background, minimum) in [
                (
                    "body on background",
                    scheme.palette.text,
                    scheme.palette.background,
                    4.5,
                ),
                (
                    "body on surface",
                    scheme.palette.text,
                    scheme.palette.surface,
                    4.5,
                ),
                (
                    "muted on background",
                    scheme.palette.muted,
                    scheme.palette.background,
                    3.0,
                ),
                (
                    "muted on surface",
                    scheme.palette.muted,
                    scheme.palette.surface,
                    3.0,
                ),
                (
                    "secondary on background",
                    scheme.palette.secondary,
                    scheme.palette.background,
                    3.0,
                ),
                (
                    "accent on background",
                    scheme.palette.accent,
                    scheme.palette.background,
                    3.0,
                ),
                (
                    "accent on surface",
                    scheme.palette.accent,
                    scheme.palette.surface,
                    3.0,
                ),
                (
                    "text on accent",
                    scheme.palette.on_accent,
                    scheme.palette.accent,
                    4.5,
                ),
            ] {
                let got = ratio(foreground, background);
                assert!(got >= minimum, "{what} dark {dark}: {got}");
            }
        }
    }
}
