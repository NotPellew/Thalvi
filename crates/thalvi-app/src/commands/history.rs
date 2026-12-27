//! The commands behind Settings → History & privacy: the kept dictations and the last draft.

use std::sync::Arc;

use tauri::State;
use thalvi_desktop::draft::DraftView;
use thalvi_desktop::history::forget::{ForgetError, Traces};
use thalvi_desktop::history::{Entry, HistoryError, Store as History};
use thalvi_desktop::metrics::Recorder;

use crate::app::AppState;

/// Runs one history operation off the UI thread; errors reach the UI as plain strings.
async fn with_history<T: Send + 'static>(
    state: &AppState,
    operation: impl FnOnce(&History) -> Result<T, HistoryError> + Send + 'static,
) -> Result<T, String> {
    let history = Arc::clone(&state.history);
    tauri::async_runtime::spawn_blocking(move || {
        operation(&history).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("The history could not be reached: {error}"))?
}

/// The kept dictations, newest first.
#[tauri::command]
pub async fn get_history(state: State<'_, AppState>) -> Result<Vec<Entry>, String> {
    with_history(&state, History::list).await
}

/// Runs one deletion over everything that keeps dictations, off the UI thread.
async fn forget(
    state: &AppState,
    operation: impl FnOnce(&Traces) -> Result<(), ForgetError> + Send + 'static,
) -> Result<(), String> {
    let traces = Traces {
        history: Arc::clone(&state.history),
        drafts: Arc::clone(&state.drafts),
        recordings: Recorder::dir().map_err(|error| error.to_string())?,
    };
    tauri::async_runtime::spawn_blocking(move || {
        operation(&traces).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("The dictation could not be deleted: {error}"))?
}

/// Deletes one entry with its recordings and draft.
#[tauri::command]
pub async fn delete_history_entry(id: u64, state: State<'_, AppState>) -> Result<(), String> {
    forget(&state, move |traces| traces.forget_entry(id)).await
}

/// Deletes every entry with its recordings and draft, and a damaged history file.
#[tauri::command]
pub async fn clear_history(state: State<'_, AppState>) -> Result<(), String> {
    forget(&state, Traces::forget_history).await
}

/// The last dictation, if there is one.
#[tauri::command]
pub fn get_draft(state: State<'_, AppState>) -> Option<DraftView> {
    state.drafts.view()
}

/// Keeps the edited text. Nothing is recognized, copied or pasted.
#[tauri::command]
pub fn edit_draft(text: String, state: State<'_, AppState>) -> Result<(), String> {
    state.drafts.edit(text).map_err(|error| error.to_string())
}

/// Deletes the draft with its history entry and recordings.
#[tauri::command]
pub async fn delete_draft(id: u64, state: State<'_, AppState>) -> Result<(), String> {
    forget(&state, move |traces| traces.forget_draft(id)).await
}
