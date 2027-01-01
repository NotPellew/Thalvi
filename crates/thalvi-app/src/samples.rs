//! Writes samples of messages Settings receives to `ui/src/contract.samples.ts`, where `npm run typecheck` compares
//! them with the handwritten `contract.ts`.

use std::path::Path;

use serde::Serialize;
use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::history::{Entry, Outcome};
use thalvi_desktop::host::{KeyGrant, PasteKeys};
use thalvi_desktop::metrics::Dictation;

/// Values that show every form a type can take in a message.
trait Sample: Sized {
    fn samples() -> Vec<Self>;
}

/// One round of [`rows`]: hands each field its next sample.
struct Row {
    at: usize,
    rows: usize,
}

impl Row {
    fn pick<T: Sample>(&mut self) -> T {
        let mut samples = T::samples();
        self.rows = self.rows.max(samples.len());
        samples.swap_remove(self.at % samples.len())
    }
}

/// Builds as many values as it takes to show every sample of every field.
fn rows<T>(build: impl Fn(&mut Row) -> T) -> Vec<T> {
    let mut row = Row { at: 0, rows: 1 };
    let mut values = Vec::new();
    while row.at < row.rows {
        values.push(build(&mut row));
        row.at += 1;
    }
    values
}

/// Samples a struct or enum from the samples of its fields. The forms are also an exhaustive match, so a new variant
/// or field does not compile until it is listed.
macro_rules! sample {
    ($type:ty { $(Self $(:: $variant:ident)? $({ $($field:ident),+ })?),+ $(,)? }) => {
        impl Sample for $type {
            fn samples() -> Vec<Self> {
                let _: fn(&Self) = |value| match value {
                    $(Self $(:: $variant)? { $($($field: _),+)? } => ()),+
                };
                [$(rows(|_row| Self $(:: $variant)? { $($($field: _row.pick()),+)? })),+].concat()
            }
        }
    };
}

impl Sample for u64 {
    fn samples() -> Vec<Self> {
        vec![0, 1]
    }
}

impl Sample for String {
    /// Also empty, which a field's `skip_serializing_if` may leave out.
    fn samples() -> Vec<Self> {
        vec![Self::new(), "text".to_owned()]
    }
}

impl Sample for bool {
    fn samples() -> Vec<Self> {
        vec![false, true]
    }
}

impl<T: Sample> Sample for Option<T> {
    fn samples() -> Vec<Self> {
        std::iter::once(None)
            .chain(T::samples().into_iter().map(Some))
            .collect()
    }
}

impl<T: Sample> Sample for Vec<T> {
    fn samples() -> Vec<Self> {
        vec![Self::new(), T::samples()]
    }
}

impl Sample for Dictation {
    fn samples() -> Vec<Self> {
        vec![Self::try_from("2026-12-27/04-21-00".to_owned()).unwrap()]
    }
}

sample!(CaptureRoute { Self::Paste, Self::Write, Self::Submit, Self::Task, Self::Control });
sample!(Outcome { Self::Accepted, Self::Cancelled, Self::Failed });
sample!(Entry { Self { id, timestamp_ms, text, target, route, outcome, cleanup, corrected, length_stop, dictation } });
sample!(PasteKeys { Self::NotOffered, Self::Offered { problem } });
sample!(KeyGrant { Self::NotSetUp, Self::Asking, Self::Granted { triggers }, Self::Failed { reason } });

/// The TypeScript that checks the samples of `T` against `name` in `contract.ts`.
fn typescript<T: Sample + Serialize>(name: &'static str) -> (&'static str, String) {
    let samples = serde_json::to_string_pretty(&T::samples()).unwrap();
    let check = format!("\nexport const {name} = {samples} satisfies Contract.{name}[];\n");
    (name, check)
}

const HEADER: &str = "// Written by crates/thalvi-app/src/samples.rs: UPDATE_SAMPLES=1 cargo test -p thalvi-app samples

import type * as Contract from \"./contract.ts\";
";

#[test]
fn the_samples_settings_is_checked_against_are_what_the_app_sends() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/src/contract.samples.ts");
    let messages = [
        typescript::<Entry>("HistoryEntry"),
        typescript::<PasteKeys>("PasteKeysState"),
        typescript::<KeyGrant>("KeyGrant"),
    ];
    let current = messages
        .iter()
        .fold(HEADER.to_owned(), |file, (_, check)| file + check);
    if std::env::var_os("UPDATE_SAMPLES").is_some() {
        std::fs::write(&path, &current).unwrap();
    }
    let committed = std::fs::read_to_string(&path).unwrap();
    let changed: Vec<&str> = messages
        .iter()
        .filter(|(_, check)| !committed.contains(check))
        .map(|(name, _)| *name)
        .collect();
    assert!(
        committed == current,
        "the app sends {changed:?} differently than contract.samples.ts shows. Run \
         `UPDATE_SAMPLES=1 cargo test -p thalvi-app samples`, then `npm run typecheck` in \
         crates/thalvi-app/ui, and change contract.ts to match"
    );
}
