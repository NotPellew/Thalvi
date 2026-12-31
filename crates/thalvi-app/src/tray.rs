//! The tray icon: one drawn shape per state, a title without dictated text, and the menu texts.

use std::sync::{Mutex, PoisonError};

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Wry};
use thalvi_desktop::capture::CaptureRoute;

use crate::build::{self, BuildKind};
use crate::status::{LighterModel, Status};
use crate::update::Snapshot;

const SIZE: u8 = 32;

/// Samples per axis and pixel; more samples give smoother edges.
const SAMPLES: u8 = 4;

pub const TOGGLE: &str = "toggle";
pub const CANCEL: &str = "cancel";
pub const COPY_ERROR: &str = "copy-error";
/// Shown only while a failure offers a lighter on-device model.
pub const LIGHTER_MODEL: &str = "lighter-model";
pub const UPDATE: &str = "update";
pub const LAST_DICTATION: &str = "last-dictation";
pub const SETTINGS: &str = "settings";
pub const QUIT: &str = "quit";

/// The seven looks of the tray icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Paused,
    Listening,
    /// Listening with the wake word off: only the hold keys start a capture.
    Keyboard,
    /// The wake word was heard or words are being taken.
    Capturing,
    Pending,
    Working,
    Error,
}

impl Icon {
    #[must_use]
    pub fn of(status: &Status) -> Self {
        match status {
            Status::Paused => Self::Paused,
            Status::Listening
            | Status::Done {
                wake_words: true, ..
            } => Self::Listening,
            Status::KeyboardOnly
            | Status::Done {
                wake_words: false, ..
            } => Self::Keyboard,
            Status::Starting { .. } | Status::Capturing { .. } | Status::RecordingAudio { .. } => {
                Self::Capturing
            }
            Status::Pending { .. } => Self::Pending,
            Status::Picking { .. }
            | Status::Working { .. }
            | Status::Transcribing { .. }
            | Status::Finishing { .. }
            | Status::CleaningUp { .. }
            | Status::Writing { .. }
            | Status::Thinking { .. }
            | Status::StartingChat { .. }
            | Status::Loading { .. } => Self::Working,
            Status::Failed { .. } => Self::Error,
        }
    }

    fn image(self) -> Image<'static> {
        Image::new_owned(self.pixels(), u32::from(SIZE), u32::from(SIZE))
    }

    /// 32x32 RGBA pixels.
    fn pixels(self) -> Vec<u8> {
        let (shape, color): (fn(f32, f32) -> bool, [u8; 3]) = match self {
            Self::Paused => (paused, [160, 160, 172]),
            Self::Listening => (listening, [34, 197, 94]),
            Self::Keyboard => (keyboard, [20, 184, 166]),
            Self::Capturing => (capturing, [239, 68, 68]),
            Self::Pending => (pending, [245, 158, 11]),
            Self::Working => (working, [59, 130, 246]),
            Self::Error => (error, [249, 115, 22]),
        };
        let mut rgba = Vec::with_capacity(usize::from(SIZE) * usize::from(SIZE) * 4);
        for y in 0..SIZE {
            for x in 0..SIZE {
                let mut covered = 0_u32;
                for sy in 0..SAMPLES {
                    for sx in 0..SAMPLES {
                        let px = f32::from(x) + (f32::from(sx) + 0.5) / f32::from(SAMPLES);
                        let py = f32::from(y) + (f32::from(sy) + 0.5) / f32::from(SAMPLES);
                        covered += u32::from(shape(px, py));
                    }
                }
                let alpha = covered * 255 / u32::from(SAMPLES * SAMPLES);
                rgba.extend_from_slice(&[
                    color[0],
                    color[1],
                    color[2],
                    u8::try_from(alpha).unwrap_or(u8::MAX),
                ]);
            }
        }
        rgba
    }
}

fn distance(x: f32, y: f32, cx: f32, cy: f32) -> f32 {
    (x - cx).hypot(y - cy)
}

fn paused(x: f32, y: f32) -> bool {
    (7.0..=25.0).contains(&y) && ((9.0..=14.0).contains(&x) || (18.0..=23.0).contains(&x))
}

fn listening(x: f32, y: f32) -> bool {
    (8.0..=12.0).contains(&distance(x, y, 16.0, 16.0))
}

/// A keyboard: an outline with a space bar.
fn keyboard(x: f32, y: f32) -> bool {
    let frame = (4.0..=28.0).contains(&x) && (9.0..=23.0).contains(&y);
    let inside = (6.0..=26.0).contains(&x) && (11.0..=21.0).contains(&y);
    let space = (10.0..=22.0).contains(&x) && (16.0..=18.0).contains(&y);
    (frame && !inside) || space
}

fn capturing(x: f32, y: f32) -> bool {
    distance(x, y, 16.0, 16.0) <= 11.0
}

fn pending(x: f32, y: f32) -> bool {
    (7.0..=25.0).contains(&x) && (7.0..=25.0).contains(&y)
}

fn working(x: f32, y: f32) -> bool {
    [6.5, 16.0, 25.5]
        .iter()
        .any(|cx| distance(x, y, *cx, 16.0) <= 3.4)
}

/// A triangle with an exclamation mark cut out of it.
fn error(x: f32, y: f32) -> bool {
    let inside = (4.0..=27.0).contains(&y) && (x - 16.0).abs() <= (y - 4.0) * 0.55;
    let mark = ((15.0..=17.0).contains(&x) && (12.0..=20.0).contains(&y))
        || distance(x, y, 16.0, 23.2) <= 1.5;
    inside && !mark
}

fn seconds(milliseconds: u64) -> String {
    if milliseconds.is_multiple_of(1000) {
        (milliseconds / 1000).to_string()
    } else {
        format!("{}.{}", milliseconds / 1000, milliseconds % 1000 / 100)
    }
}

/// The state in words, with the pending pause but never what was dictated or any notice.
#[must_use]
pub fn title(status: &Status) -> String {
    let state = match status {
        Status::Paused => "paused".to_owned(),
        Status::Listening
        | Status::Done {
            wake_words: true, ..
        } => "listening".to_owned(),
        Status::KeyboardOnly
        | Status::Done {
            wake_words: false, ..
        } => "listening (hold keys only)".to_owned(),
        Status::Starting { .. } | Status::Capturing { .. } | Status::RecordingAudio { .. } => {
            "capturing".to_owned()
        }
        Status::Pending {
            route, pause_ms, ..
        } => format!(
            "{} pending, {} s",
            match route {
                CaptureRoute::Paste => "paste",
                CaptureRoute::Write => "write",
                CaptureRoute::Submit => "submit",
                CaptureRoute::Task => "task",
                CaptureRoute::Control => "control",
            },
            seconds(*pause_ms)
        ),
        Status::Picking { .. } => "choosing a dictation to paste".to_owned(),
        Status::Working { .. } => "working".to_owned(),
        Status::Transcribing { .. } => "transcribing".to_owned(),
        Status::Finishing { .. } => "finishing".to_owned(),
        Status::CleaningUp { .. } => "cleaning up".to_owned(),
        Status::Writing { .. } => "writing".to_owned(),
        Status::Thinking { .. } => "thinking".to_owned(),
        Status::StartingChat { .. } => "starting the chat model".to_owned(),
        Status::Loading { .. } => "starting".to_owned(),
        Status::Failed { .. } => "something went wrong".to_owned(),
    };
    format!("Thalvi: {state}")
}

/// The next action follows listening intent, independently of a failure notice.
#[must_use]
pub fn toggle_text(paused: bool) -> &'static str {
    if paused {
        "Resume listening"
    } else {
        "Pause listening"
    }
}

/// Whether there is a capture to cancel: until the delivery starts.
#[must_use]
pub fn can_cancel(status: &Status) -> bool {
    matches!(
        status,
        Status::Starting { .. }
            | Status::Capturing { .. }
            | Status::RecordingAudio { .. }
            | Status::Pending { .. }
            | Status::Writing { .. }
            | Status::Thinking { .. }
            | Status::StartingChat { .. }
            | Status::Transcribing { .. }
            | Status::Finishing { .. }
            | Status::CleaningUp { .. }
    )
}

/// What the "Copy details" menu item offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyItem {
    /// Nothing has failed yet.
    NoDetails,
    Ready,
    /// The last copy failed, for this reason; clicking tries again.
    Failed(String),
}

impl CopyItem {
    fn text(&self) -> String {
        match self {
            Self::NoDetails => "No details to copy".to_owned(),
            Self::Ready => "Copy details".to_owned(),
            Self::Failed(reason) => format!("Could not copy: {reason}"),
        }
    }

    fn enabled(&self) -> bool {
        !matches!(self, Self::NoDetails)
    }
}

/// The tray icon and the menu items that follow the status.
pub struct Tray {
    icon: tauri::tray::TrayIcon,
    /// The menu the offer item is added to and taken from.
    menu: Menu<Wry>,
    /// The state in words; Linux trays show no tooltip, but they show menus.
    header: MenuItem<Wry>,
    toggle: MenuItem<Wry>,
    cancel: MenuItem<Wry>,
    copy_error: MenuItem<Wry>,
    /// Switches to the lighter model a failure offers; in the menu only while it is offered.
    lighter: MenuItem<Wry>,
    /// Whether `lighter` is in the menu.
    offering: Mutex<bool>,
    /// The update's state in words; clicking it checks for an update or opens the App page.
    update: MenuItem<Wry>,
    /// The state in words and the update's news, which the header and the tooltip put together.
    said: Mutex<(String, Option<String>)>,
    /// A test build's badge, which the header and the tooltip name first; Linux trays show no
    /// tooltip, but they show the menu the header is in.
    badge: Option<String>,
}

/// The state in words, with the test build's badge first and the update's news after it.
fn headline(title: &str, remark: Option<&str>, badge: Option<&str>) -> String {
    let mut text = badge.map_or_else(|| title.to_owned(), |badge| format!("{badge} — {title}"));
    if let Some(remark) = remark {
        text = format!("{text} — {remark}");
    }
    text
}

/// The tray item that switches to the offered lighter model.
fn lighter_text(lighter: LighterModel) -> String {
    format!("Use {} (lighter)", lighter.title)
}

impl Tray {
    /// # Errors
    /// Fails when the tray icon or its menu cannot be created.
    pub fn new(
        app: &AppHandle,
        status: &Status,
        paused: bool,
        updates: &Snapshot,
        has_details: bool,
    ) -> tauri::Result<Self> {
        let remark = updates.remark();
        let badge = match build::kind(&app.package_info().version) {
            BuildKind::Test(test) => Some(test.badge()),
            BuildKind::Release | BuildKind::Development => None,
        };
        let said = headline(&title(status), remark.as_deref(), badge.as_deref());
        let header = MenuItem::with_id(app, "state", &said, false, None::<&str>)?;
        let update = MenuItem::with_id(app, UPDATE, updates.tray().0, true, None::<&str>)?;
        let toggle = MenuItem::with_id(app, TOGGLE, toggle_text(paused), true, None::<&str>)?;
        let cancel = MenuItem::with_id(
            app,
            CANCEL,
            "Cancel capture",
            can_cancel(status),
            None::<&str>,
        )?;
        let copy_details = if has_details {
            CopyItem::Ready
        } else {
            CopyItem::NoDetails
        };
        let copy_error = MenuItem::with_id(
            app,
            COPY_ERROR,
            copy_details.text(),
            copy_details.enabled(),
            None::<&str>,
        )?;
        let lighter = MenuItem::with_id(
            app,
            LIGHTER_MODEL,
            "Use a lighter model",
            true,
            None::<&str>,
        )?;
        let last = MenuItem::with_id(app, LAST_DICTATION, "Last dictation…", true, None::<&str>)?;
        let settings = MenuItem::with_id(app, SETTINGS, "Settings…", true, None::<&str>)?;
        let quit = MenuItem::with_id(app, QUIT, "Quit", true, None::<&str>)?;
        let menu = Menu::with_items(
            app,
            &[
                &header,
                &toggle,
                &cancel,
                &copy_error,
                &last,
                &update,
                &settings,
                &quit,
            ],
        )?;
        let icon = TrayIconBuilder::with_id("thalvi")
            .icon(Image::new_owned(
                Icon::of(status).pixels(),
                u32::from(SIZE),
                u32::from(SIZE),
            ))
            .tooltip(&said)
            .menu(&menu)
            .on_menu_event(|app, event| crate::app::on_menu(app, event.id().as_ref()))
            .build(app)?;
        Ok(Self {
            icon,
            menu,
            header,
            toggle,
            cancel,
            copy_error,
            lighter,
            offering: Mutex::new(false),
            update,
            said: Mutex::new((title(status), remark)),
            badge,
        })
    }

    fn say(&self) {
        let said = self.said.lock().unwrap_or_else(PoisonError::into_inner);
        let text = headline(&said.0, said.1.as_deref(), self.badge.as_deref());
        let _ = self.icon.set_tooltip(Some(&text));
        let _ = self.header.set_text(text);
    }

    pub fn update(&self, updates: &Snapshot) {
        let _ = self.update.set_text(updates.tray().0);
        self.said.lock().unwrap_or_else(PoisonError::into_inner).1 = updates.remark();
        self.say();
    }

    pub fn listening(&self, paused: bool) {
        let _ = self.toggle.set_text(toggle_text(paused));
    }

    pub fn show(&self, status: &Status) {
        let _ = self.icon.set_icon(Some(Icon::of(status).image()));
        self.said.lock().unwrap_or_else(PoisonError::into_inner).0 = title(status);
        self.say();
        let _ = self.cancel.set_enabled(can_cancel(status));
        if matches!(status, Status::Failed { .. }) {
            self.copy_item(&CopyItem::Ready);
        }
        self.offer(status.offer());
    }

    /// Puts the lighter model's item in the menu while a failure offers one, and takes it out after.
    fn offer(&self, lighter: Option<LighterModel>) {
        let mut offering = self.offering.lock().unwrap_or_else(PoisonError::into_inner);
        match (lighter, *offering) {
            (Some(lighter), false) => {
                let _ = self.lighter.set_text(lighter_text(lighter));
                let _ = self.menu.insert(&self.lighter, 4);
                *offering = true;
            }
            (Some(lighter), true) => {
                let _ = self.lighter.set_text(lighter_text(lighter));
            }
            (None, true) => {
                let _ = self.menu.remove(&self.lighter);
                *offering = false;
            }
            (None, false) => {}
        }
    }

    pub fn copy_item(&self, item: &CopyItem) {
        let _ = self.copy_error.set_text(item.text());
        let _ = self.copy_error.set_enabled(item.enabled());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::FailureKind;

    fn kitty() -> String {
        "kitty".to_owned()
    }

    fn pending_status(route: CaptureRoute, pause_ms: u64) -> Status {
        Status::Pending {
            target: Some(kitty()),
            route,
            text: "secret words".to_owned(),
            waiting_for_quiet: false,
            pause_ms,
            copies: false,
            final_confirmation: None,
        }
    }

    #[expect(clippy::too_many_lines, reason = "one row per status")]
    fn all() -> Vec<(Status, Icon, &'static str)> {
        vec![
            (Status::Paused, Icon::Paused, "Thalvi: paused"),
            (Status::Listening, Icon::Listening, "Thalvi: listening"),
            (
                Status::KeyboardOnly,
                Icon::Keyboard,
                "Thalvi: listening (hold keys only)",
            ),
            (
                Status::Picking {
                    rows: vec![crate::status::PickRow {
                        text: "secret words".to_owned(),
                        age: "2m".to_owned(),
                    }],
                    selected: 0,
                },
                Icon::Working,
                "Thalvi: choosing a dictation to paste",
            ),
            (
                Status::Starting {
                    target: Some(kitty()),
                    loading: false,
                },
                Icon::Capturing,
                "Thalvi: capturing",
            ),
            (
                Status::Capturing {
                    target: Some(kitty()),
                    committed: "secret words".to_owned(),
                    partial: Some("more".to_owned()),
                    notice: None,
                },
                Icon::Capturing,
                "Thalvi: capturing",
            ),
            (
                pending_status(CaptureRoute::Submit, 2500),
                Icon::Pending,
                "Thalvi: submit pending, 2.5 s",
            ),
            (
                pending_status(CaptureRoute::Paste, 700),
                Icon::Pending,
                "Thalvi: paste pending, 0.7 s",
            ),
            (
                pending_status(CaptureRoute::Task, 3000),
                Icon::Pending,
                "Thalvi: task pending, 3 s",
            ),
            (
                pending_status(CaptureRoute::Write, 700),
                Icon::Pending,
                "Thalvi: write pending, 0.7 s",
            ),
            (
                Status::Writing {
                    target: Some(kitty()),
                    text: "secret words".to_owned(),
                },
                Icon::Working,
                "Thalvi: writing",
            ),
            (
                Status::Thinking { target: None },
                Icon::Working,
                "Thalvi: thinking",
            ),
            (
                Status::Working {
                    target: Some(kitty()),
                    route: CaptureRoute::Task,
                },
                Icon::Working,
                "Thalvi: working",
            ),
            (
                Status::Working {
                    target: Some(kitty()),
                    route: CaptureRoute::Task,
                },
                Icon::Working,
                "Thalvi: working",
            ),
            (
                Status::Done {
                    target: Some(kitty()),
                    route: CaptureRoute::Paste,
                    notice: "Delivered secret words.".to_owned(),
                    wake_words: true,
                },
                Icon::Listening,
                "Thalvi: listening",
            ),
            (
                Status::Done {
                    target: Some(kitty()),
                    route: CaptureRoute::Paste,
                    notice: "Delivered secret words.".to_owned(),
                    wake_words: false,
                },
                Icon::Keyboard,
                "Thalvi: listening (hold keys only)",
            ),
            (
                Status::Failed {
                    kind: FailureKind::Other,
                    offer: None,
                    notice: "Your text follows: secret words".to_owned(),
                    headline: "Failed".to_owned(),
                    causes: Vec::new(),
                },
                Icon::Error,
                "Thalvi: something went wrong",
            ),
            (
                Status::Loading {
                    notice: "Loading the speech model.".to_owned(),
                    downloading: false,
                },
                Icon::Working,
                "Thalvi: starting",
            ),
        ]
    }

    #[test]
    fn each_state_has_an_icon_and_a_title_without_dictated_text() {
        for (status, icon, title_text) in all() {
            assert_eq!(Icon::of(&status), icon, "{status:?}");
            assert_eq!(title(&status), title_text, "{status:?}");
            assert!(!title(&status).contains("secret"), "{status:?}");
        }
    }

    #[test]
    fn the_keyboard_icon_is_an_outline_with_a_space_bar() {
        // (x, y, drawn)
        for (x, y, drawn) in [
            (5.0, 15.0, true),
            (27.0, 15.0, true),
            (15.0, 10.0, true),
            (15.0, 22.0, true),
            (15.0, 17.0, true),
            (15.0, 13.0, false),
            (15.0, 19.5, false),
            (2.0, 15.0, false),
            (30.0, 15.0, false),
            (15.0, 5.0, false),
            (15.0, 30.0, false),
            (2.0, 17.0, false),
            (5.0, 30.0, false),
            (2.0, 2.0, false),
        ] {
            assert_eq!(keyboard(x, y), drawn, "({x}, {y})");
        }
    }

    #[test]
    fn the_seven_icons_are_distinct_shapes_of_the_right_size() {
        let icons = [
            Icon::Paused,
            Icon::Listening,
            Icon::Keyboard,
            Icon::Capturing,
            Icon::Pending,
            Icon::Working,
            Icon::Error,
        ];
        let shapes: Vec<Vec<bool>> = icons
            .iter()
            .map(|icon| {
                let pixels = icon.pixels();
                assert_eq!(
                    pixels.len(),
                    usize::from(SIZE) * usize::from(SIZE) * 4,
                    "{icon:?}"
                );
                pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|pixel| pixel[3] > 0)
                    .collect()
            })
            .collect();
        for (at, shape) in shapes.iter().enumerate() {
            assert!(shape.iter().any(|&on| on), "{:?} is blank", icons[at]);
            for (other_at, other) in shapes.iter().enumerate().skip(at + 1) {
                assert_ne!(shape, other, "{:?} and {:?}", icons[at], icons[other_at]);
            }
        }
    }

    #[test]
    fn the_menu_texts_carry_the_news_the_opposite_intent_the_lighter_model_and_the_copy_state() {
        for (remark, expected) in [
            (None, "Thalvi: listening"),
            (
                Some("updated to 0.2.0"),
                "Thalvi: listening — updated to 0.2.0",
            ),
        ] {
            assert_eq!(headline("Thalvi: listening", remark, None), expected);
        }
        let badge = "Test build · PR #1020 · a4c7246";
        assert_eq!(
            headline("Thalvi: listening", None, Some(badge)),
            "Test build · PR #1020 · a4c7246 — Thalvi: listening"
        );
        assert_eq!(
            headline("Thalvi: listening", Some("updated to 0.2.0"), Some(badge)),
            "Test build · PR #1020 · a4c7246 — Thalvi: listening — updated to 0.2.0"
        );
        for (paused, expected) in [(true, "Resume listening"), (false, "Pause listening")] {
            assert_eq!(toggle_text(paused), expected);
        }
        assert_eq!(
            lighter_text(LighterModel {
                name: "parakeet_tdt_v3",
                title: "Parakeet TDT v3",
            }),
            "Use Parakeet TDT v3 (lighter)"
        );
        for (item, text, enabled) in [
            (CopyItem::NoDetails, "No details to copy", false),
            (CopyItem::Ready, "Copy details", true),
            (
                CopyItem::Failed("wl-copy is not installed.".to_owned()),
                "Could not copy: wl-copy is not installed.",
                true,
            ),
        ] {
            assert_eq!(
                (item.text().as_str(), item.enabled()),
                (text, enabled),
                "{item:?}"
            );
        }
    }

    #[test]
    fn a_capture_can_be_cancelled_until_the_delivery_starts() {
        let working = Status::Working {
            target: Some(kitty()),
            route: CaptureRoute::Task,
        };
        for (status, cancellable) in [
            (Status::Paused, false),
            (Status::Listening, false),
            (
                Status::Starting {
                    target: Some(kitty()),
                    loading: false,
                },
                true,
            ),
            (pending_status(CaptureRoute::Paste, 700), true),
            (
                Status::Writing {
                    target: Some(kitty()),
                    text: String::new(),
                },
                true,
            ),
            (
                Status::Thinking {
                    target: Some(kitty()),
                },
                true,
            ),
            (working, false),
            (
                Status::Transcribing {
                    target: Some(kitty()),
                    route: CaptureRoute::Paste,
                },
                true,
            ),
            (
                Status::Finishing {
                    target: Some(kitty()),
                    route: CaptureRoute::Paste,
                },
                true,
            ),
            (
                Status::Failed {
                    kind: FailureKind::Other,
                    offer: None,
                    notice: String::new(),
                    headline: "Failed".to_owned(),
                    causes: Vec::new(),
                },
                false,
            ),
        ] {
            assert_eq!(can_cancel(&status), cancellable, "{status:?}");
        }
    }
}
