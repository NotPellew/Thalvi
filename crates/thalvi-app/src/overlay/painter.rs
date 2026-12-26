//! Draws a view in the chosen look and theme into frames for the overlay's surface.

use std::sync::Arc;
use std::time::Duration;

use thalvi_desktop::config::Look;
use thalvi_desktop::host::OverlayFrame;
use thalvi_desktop::theme::{Style, overlay};

use super::module::{Finish, Module};
use super::neon::Neon;
use super::paint::{Canvas, Text};
use super::view::{CANCEL, HEIGHT, View, WIDTH};

enum Skin {
    Module(Module),
    Neon(Neon),
}

impl Skin {
    fn new(style: &Style, dark: bool, scale: f32) -> Option<Self> {
        Some(match style.look() {
            Look::Gunmetal => Self::Module(Module::new(
                Finish::Gunmetal,
                overlay::Module::resolve(style),
                scale,
            )?),
            Look::Holo => Self::Module(Module::new(
                Finish::Holo,
                overlay::Module::resolve(style),
                scale,
            )?),
            Look::Plain | Look::Neon => Self::Neon(Neon::new(overlay::Neon::resolve(style, dark))),
        })
    }
}

pub(super) struct Painter {
    text: Text,
    canvas: Canvas,
    frame: OverlayFrame,
    scale: f32,
    style: Arc<Style>,
    dark: bool,
    skin: Skin,
    #[cfg(test)]
    restyles: usize,
}

impl Painter {
    /// Reads the system's fonts and draws the look's still parts at `scale` pixels per point.
    pub(super) fn new(scale: f32, style: Arc<Style>, dark: bool) -> Option<Self> {
        Self::with_text(Text::new(), scale, style, dark)
    }

    pub(super) fn with_text(
        mut text: Text,
        scale: f32,
        style: Arc<Style>,
        dark: bool,
    ) -> Option<Self> {
        let scheme = style.scheme(dark);
        text.set_families(&scheme.font_family, &scheme.mono_family);
        Some(Self {
            text,
            canvas: Canvas::new(WIDTH, HEIGHT, scale)?,
            frame: OverlayFrame::default(),
            scale,
            skin: Skin::new(&style, dark, scale)?,
            style,
            dark,
            #[cfg(test)]
            restyles: 0,
        })
    }

    /// Draws at `scale` pixels per point from the next frame; `false` when nothing can be drawn
    /// at it, leaving the old scale.
    pub(super) fn rescale(&mut self, scale: f32) -> bool {
        if scale.to_bits() == self.scale.to_bits() {
            return true;
        }
        let (Some(canvas), Some(skin)) = (
            Canvas::new(WIDTH, HEIGHT, scale),
            Skin::new(&self.style, self.dark, scale),
        ) else {
            return false;
        };
        self.canvas = canvas;
        self.skin = skin;
        self.scale = scale;
        true
    }

    /// Applies a new active palette on the next frame. An inactive palette can change in place.
    pub(super) fn restyle(&mut self, style: &Arc<Style>, dark: bool) -> bool {
        let scheme = style.scheme(dark);
        if self.style.look() != style.look() || self.style.scheme(self.dark) != scheme {
            let Some(skin) = Skin::new(style, dark, self.scale) else {
                return false;
            };
            self.text
                .set_families(&scheme.font_family, &scheme.mono_family);
            self.skin = skin;
            #[cfg(test)]
            {
                self.restyles += 1;
            }
        }
        self.style = Arc::clone(style);
        self.dark = dark;
        true
    }

    /// Returns the frame and whether the draft fits in the active theme's text area.
    pub(super) fn render(&mut self, view: &View, clock: f64) -> (&OverlayFrame, bool) {
        let complete = self.paint(view, clock);
        self.canvas.frame_into(&mut self.frame);
        (&self.frame, complete)
    }

    #[cfg(test)]
    pub(super) fn draw(&mut self, view: &View, clock: f64) -> &OverlayFrame {
        self.render(view, clock).0
    }

    pub(super) fn rgba(&mut self, view: &View) -> (u32, u32, Vec<u8>) {
        self.paint(view, view.clock);
        self.canvas.rgba()
    }

    fn paint(&mut self, view: &View, clock: f64) -> bool {
        match &mut self.skin {
            Skin::Module(module) => module.draw(&mut self.canvas, &mut self.text, view, clock),
            Skin::Neon(neon) => neon.draw(&mut self.canvas, &mut self.text, view),
        }
    }

    /// How long until the look moves on its own while the view is still.
    pub(super) fn motion(&self, clock: f64) -> Option<Duration> {
        match &self.skin {
            Skin::Module(module) => module.motion(clock),
            Skin::Neon(_) => None,
        }
    }

    /// Whether a press at `(x, y)` points from the overlay's corner hits its cancel button.
    pub(super) fn cancels(&self, view: &View, x: f32, y: f32) -> bool {
        view.cancellable()
            && match &self.skin {
                Skin::Module(_) => {
                    let (left, top, width, height) = CANCEL;
                    (left..left + width).contains(&x) && (top..top + height).contains(&y)
                }
                Skin::Neon(neon) => neon.cancels(x, y),
            }
    }
}

#[cfg(test)]
mod tests;
