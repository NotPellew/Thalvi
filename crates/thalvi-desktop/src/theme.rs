//! The fixed palettes the four looks draw with.

use crate::config::{ColorScheme, Look};

pub mod overlay;

/// `#rrggbb` or `#rrggbbaa`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color([u8; 4]);

impl Color {
    /// The colour as `#rrggbb` or `#rrggbbaa`.
    #[must_use]
    pub fn to_hex(self) -> String {
        let [r, g, b, a] = self.0;
        if a == 0xff {
            format!("#{r:02x}{g:02x}{b:02x}")
        } else {
            format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
        }
    }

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
    pub font_family: String,
    pub mono_family: String,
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

const SANS: &str = "system-ui, -apple-system, \"Segoe UI\", sans-serif";
const MONO: &str = "ui-monospace, \"SF Mono\", SFMono-Regular, Menlo, Consolas, monospace";

fn with_fonts(mut scheme: Scheme) -> Scheme {
    SANS.clone_into(&mut scheme.font_family);
    MONO.clone_into(&mut scheme.mono_family);
    scheme
}

fn plain_dark() -> Scheme {
    with_fonts(Scheme {
        palette: PLAIN_DARK_PALETTE,
        chamfer: 0,
        border_width: 1,
        opacity: 1.0,
        glow: 0.0,
        mesh: 0.0,
        scanlines: false,
        corners: false,
        shine: false,
        font_family: String::new(),
        mono_family: String::new(),
        font_scale: 1.0,
        font_weight: 400,
        tracking: 0.0,
        spacing: 1.0,
        radius: 6,
        pulse: false,
    })
}

fn plain_light() -> Scheme {
    Scheme {
        palette: PLAIN_LIGHT_PALETTE,
        ..plain_dark()
    }
}

fn neon_dark() -> Scheme {
    with_fonts(Scheme {
        palette: NEON_DARK_PALETTE,
        chamfer: 0,
        border_width: 1,
        opacity: 0.92,
        glow: 0.25,
        mesh: 0.0,
        scanlines: false,
        corners: false,
        shine: false,
        font_family: String::new(),
        mono_family: String::new(),
        font_scale: 1.0,
        font_weight: 700,
        tracking: 0.12,
        spacing: 1.0,
        radius: 6,
        pulse: true,
    })
}

fn neon_light() -> Scheme {
    Scheme {
        palette: NEON_LIGHT_PALETTE,
        opacity: 0.94,
        ..neon_dark()
    }
}

fn holo() -> Scheme {
    with_fonts(Scheme {
        palette: HOLO_DARK_PALETTE,
        chamfer: 7,
        border_width: 1,
        opacity: 0.45,
        glow: 0.6,
        mesh: 0.05,
        scanlines: true,
        corners: true,
        shine: true,
        font_family: String::new(),
        mono_family: String::new(),
        font_scale: 1.0,
        font_weight: 700,
        tracking: 0.18,
        spacing: 1.0,
        radius: 0,
        pulse: true,
    })
}

fn gunmetal() -> Scheme {
    with_fonts(Scheme {
        palette: GUNMETAL_DARK_PALETTE,
        chamfer: 9,
        border_width: 5,
        opacity: 1.0,
        glow: 0.6,
        mesh: 0.06,
        scanlines: false,
        corners: false,
        shine: false,
        font_family: String::new(),
        mono_family: String::new(),
        font_scale: 1.0,
        font_weight: 700,
        tracking: 0.18,
        spacing: 1.0,
        radius: 2,
        pulse: true,
    })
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
    fn each_look_and_scheme_draws_the_captured_built_in_palette() {
        let cases: &[(&str, bool, &str, &str)] = &[
            (
                "neon",
                true,
                "dark",
                r#"Scheme { palette: Palette { background: Color([2, 6, 23, 255]), surface: Color([4, 18, 46, 255]), raised: Color([6, 26, 61, 255]), text: Color([234, 255, 243, 255]), muted: Color([156, 199, 180, 255]), border: Color([18, 49, 94, 255]), accent: Color([43, 255, 136, 255]), on_accent: Color([2, 18, 10, 255]), secondary: Color([59, 130, 246, 255]), pending: Color([255, 194, 75, 255]), done: Color([43, 255, 136, 255]), failed: Color([255, 107, 94, 255]), live: Color([18, 49, 94, 255]), working: Color([156, 199, 180, 153]), quiet: Color([156, 199, 180, 255]) }, font_family: "system-ui, -apple-system, \"Segoe UI\", sans-serif", mono_family: "ui-monospace, \"SF Mono\", SFMono-Regular, Menlo, Consolas, monospace", font_scale: 1.0, font_weight: 700, tracking: 0.12, spacing: 1.0, radius: 6, chamfer: 0, border_width: 1, opacity: 0.92, glow: 0.25, mesh: 0.0, scanlines: false, corners: false, shine: false, pulse: true }"#,
            ),
            (
                "neon",
                false,
                "light",
                r#"Scheme { palette: Palette { background: Color([232, 239, 247, 255]), surface: Color([247, 251, 255, 255]), raised: Color([211, 227, 243, 255]), text: Color([7, 24, 46, 255]), muted: Color([61, 90, 115, 255]), border: Color([185, 203, 221, 255]), accent: Color([0, 115, 67, 255]), on_accent: Color([255, 255, 255, 255]), secondary: Color([11, 61, 145, 255]), pending: Color([138, 90, 0, 255]), done: Color([0, 122, 67, 255]), failed: Color([180, 35, 24, 255]), live: Color([185, 203, 221, 255]), working: Color([61, 90, 115, 153]), quiet: Color([61, 90, 115, 255]) }, font_family: "system-ui, -apple-system, \"Segoe UI\", sans-serif", mono_family: "ui-monospace, \"SF Mono\", SFMono-Regular, Menlo, Consolas, monospace", font_scale: 1.0, font_weight: 700, tracking: 0.12, spacing: 1.0, radius: 6, chamfer: 0, border_width: 1, opacity: 0.94, glow: 0.25, mesh: 0.0, scanlines: false, corners: false, shine: false, pulse: true }"#,
            ),
            (
                "holo",
                true,
                "dark",
                r#"Scheme { palette: Palette { background: Color([12, 24, 32, 255]), surface: Color([10, 28, 36, 115]), raised: Color([15, 26, 34, 255]), text: Color([223, 233, 239, 255]), muted: Color([142, 167, 181, 255]), border: Color([93, 146, 180, 255]), accent: Color([107, 248, 255, 255]), on_accent: Color([4, 20, 26, 255]), secondary: Color([107, 248, 255, 255]), pending: Color([255, 194, 75, 255]), done: Color([43, 255, 136, 255]), failed: Color([255, 107, 94, 255]), live: Color([107, 248, 255, 255]), working: Color([107, 248, 255, 255]), quiet: Color([143, 179, 196, 255]) }, font_family: "system-ui, -apple-system, \"Segoe UI\", sans-serif", mono_family: "ui-monospace, \"SF Mono\", SFMono-Regular, Menlo, Consolas, monospace", font_scale: 1.0, font_weight: 700, tracking: 0.18, spacing: 1.0, radius: 0, chamfer: 7, border_width: 1, opacity: 0.45, glow: 0.6, mesh: 0.05, scanlines: true, corners: true, shine: true, pulse: true }"#,
            ),
            (
                "gunmetal",
                true,
                "dark",
                r#"Scheme { palette: Palette { background: Color([15, 16, 18, 255]), surface: Color([20, 21, 23, 255]), raised: Color([88, 86, 93, 255]), text: Color([223, 233, 239, 255]), muted: Color([142, 167, 181, 255]), border: Color([58, 58, 61, 255]), accent: Color([107, 248, 255, 255]), on_accent: Color([107, 248, 255, 255]), secondary: Color([107, 248, 255, 255]), pending: Color([255, 194, 75, 255]), done: Color([43, 255, 136, 255]), failed: Color([255, 107, 94, 255]), live: Color([107, 248, 255, 255]), working: Color([107, 248, 255, 255]), quiet: Color([143, 179, 196, 255]) }, font_family: "system-ui, -apple-system, \"Segoe UI\", sans-serif", mono_family: "ui-monospace, \"SF Mono\", SFMono-Regular, Menlo, Consolas, monospace", font_scale: 1.0, font_weight: 700, tracking: 0.18, spacing: 1.0, radius: 2, chamfer: 9, border_width: 5, opacity: 1.0, glow: 0.6, mesh: 0.06, scanlines: false, corners: false, shine: false, pulse: true }"#,
            ),
            (
                "plain",
                true,
                "dark",
                r#"Scheme { palette: Palette { background: Color([20, 21, 22, 255]), surface: Color([39, 41, 43, 255]), raised: Color([52, 55, 57, 255]), text: Color([242, 244, 246, 255]), muted: Color([190, 195, 200, 255]), border: Color([86, 92, 98, 255]), accent: Color([106, 186, 255, 255]), on_accent: Color([20, 21, 22, 255]), secondary: Color([161, 204, 246, 255]), pending: Color([242, 188, 87, 255]), done: Color([131, 199, 151, 255]), failed: Color([240, 156, 145, 255]), live: Color([86, 92, 98, 255]), working: Color([190, 195, 200, 153]), quiet: Color([190, 195, 200, 255]) }, font_family: "system-ui, -apple-system, \"Segoe UI\", sans-serif", mono_family: "ui-monospace, \"SF Mono\", SFMono-Regular, Menlo, Consolas, monospace", font_scale: 1.0, font_weight: 400, tracking: 0.0, spacing: 1.0, radius: 6, chamfer: 0, border_width: 1, opacity: 1.0, glow: 0.0, mesh: 0.0, scanlines: false, corners: false, shine: false, pulse: false }"#,
            ),
            (
                "plain",
                false,
                "light",
                r#"Scheme { palette: Palette { background: Color([231, 232, 233, 255]), surface: Color([255, 255, 255, 255]), raised: Color([223, 225, 227, 255]), text: Color([23, 25, 27, 255]), muted: Color([72, 77, 82, 255]), border: Color([164, 171, 178, 255]), accent: Color([19, 100, 171, 255]), on_accent: Color([255, 255, 255, 255]), secondary: Color([58, 110, 165, 255]), pending: Color([135, 84, 0, 255]), done: Color([39, 104, 65, 255]), failed: Color([163, 53, 43, 255]), live: Color([164, 171, 178, 255]), working: Color([72, 77, 82, 153]), quiet: Color([72, 77, 82, 255]) }, font_family: "system-ui, -apple-system, \"Segoe UI\", sans-serif", mono_family: "ui-monospace, \"SF Mono\", SFMono-Regular, Menlo, Consolas, monospace", font_scale: 1.0, font_weight: 400, tracking: 0.0, spacing: 1.0, radius: 6, chamfer: 0, border_width: 1, opacity: 1.0, glow: 0.0, mesh: 0.0, scanlines: false, corners: false, shine: false, pulse: false }"#,
            ),
        ];
        for (name, dark, scheme_name, expected) in cases {
            let look = Look::try_from((*name).to_owned()).unwrap();
            let style = Style::of(look);
            let scheme = style.scheme(*dark);
            assert_eq!(format!("{scheme:?}"), *expected, "{name} {scheme_name}");
            let (accent, text, muted) = match look {
                Look::Plain | Look::Neon => {
                    let theme = overlay::Neon::resolve(&style, *dark);
                    (theme.accent, theme.fg, theme.muted)
                }
                Look::Holo | Look::Gunmetal => {
                    let theme = overlay::Module::resolve(&style);
                    (theme.accent, theme.text, theme.muted)
                }
            };
            assert_eq!(accent, scheme.palette.accent.into(), "{name} {scheme_name}");
            assert_eq!(text, scheme.palette.text.into(), "{name} {scheme_name}");
            assert_eq!(muted, scheme.palette.muted.into(), "{name} {scheme_name}");
            assert_eq!(
                style.light.is_some(),
                matches!(*name, "neon" | "plain"),
                "{name}"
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
            for (manual, system_dark, auto_dark) in [
                (ColorScheme::Dark, false, true),
                (ColorScheme::Light, true, false),
            ] {
                let chosen = auto.clone().with_color_scheme(manual);
                let got = overlay::Neon::resolve(&chosen, system_dark);
                let want = overlay::Neon::resolve(&auto, auto_dark);
                assert_eq!(
                    got.recording, want.recording,
                    "{look:?} {manual:?} recording"
                );
                assert_eq!(
                    got.dictation, want.dictation,
                    "{look:?} {manual:?} dictation"
                );
                assert_eq!(got.glass, want.glass, "{look:?} {manual:?} glass");
                assert_eq!(got.card, want.card, "{look:?} {manual:?} card");
                assert_eq!(got.line, want.line, "{look:?} {manual:?} line");
                assert_eq!(got.fg, want.fg, "{look:?} {manual:?} fg");
                assert_eq!(got.muted, want.muted, "{look:?} {manual:?} muted");
                assert_eq!(got.accent, want.accent, "{look:?} {manual:?} accent");
                assert_eq!(got.blue, want.blue, "{look:?} {manual:?} blue");
                assert_eq!(got.shadow, want.shadow, "{look:?} {manual:?} shadow");
                assert_eq!(got.effects, want.effects, "{look:?} {manual:?} effects");
                assert_eq!(
                    got.state.live, want.state.live,
                    "{look:?} {manual:?} state.live"
                );
                assert_eq!(
                    got.state.quiet, want.state.quiet,
                    "{look:?} {manual:?} state.quiet"
                );
                assert_eq!(
                    got.state.working, want.state.working,
                    "{look:?} {manual:?} state.working"
                );
                assert_eq!(
                    got.state.pending, want.state.pending,
                    "{look:?} {manual:?} state.pending"
                );
                assert_eq!(
                    got.state.done, want.state.done,
                    "{look:?} {manual:?} state.done"
                );
                assert_eq!(
                    got.state.failed, want.state.failed,
                    "{look:?} {manual:?} state.failed"
                );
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
