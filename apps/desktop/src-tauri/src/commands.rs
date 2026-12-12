//! The two native commands the renderer may invoke.
//!
//! Both verify the caller is the `main` webview showing a revision app URL.
//! Neither accepts a path, a URL or any other argument from the renderer: the
//! folder picker is a Rust-side singleton and recent-folder switches come from
//! the persisted settings through the menu.

use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use tauri::{AppHandle, Manager, Runtime, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use crate::app_url::is_app_url;
use crate::protocol::MAIN_WEBVIEW_LABEL;
use crate::session::SessionStatePayload;
use crate::AppState;

/// Result of `desktop_open_folder`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenFolderResult {
    pub cancelled: bool,
    pub session_id: Option<u64>,
}

/// Whether the invoking webview is the app's main window on an app URL.
fn caller_is_main(window: &WebviewWindow) -> bool {
    if window.label() != MAIN_WEBVIEW_LABEL {
        return false;
    }
    window
        .url()
        .map(|url| is_app_url(url.as_str()))
        .unwrap_or(false)
}

/// `desktop_open_folder` — show the native directory picker.
#[tauri::command]
pub async fn desktop_open_folder(
    window: WebviewWindow,
    state: State<'_, Arc<AppState>>,
) -> Result<OpenFolderResult, String> {
    if !caller_is_main(&window) {
        return Err("unauthorized desktop caller".to_string());
    }
    Ok(open_folder_with_state(window.app_handle(), state.inner()).await)
}

/// `desktop_get_session_state` — wake-up value for welcome/page initialisation.
#[tauri::command]
pub fn desktop_get_session_state(
    window: WebviewWindow,
    state: State<'_, Arc<AppState>>,
) -> Result<SessionStatePayload, String> {
    if !caller_is_main(&window) {
        return Err("unauthorized desktop caller".to_string());
    }
    Ok(match state.current_manager() {
        Some(manager) => manager.state(),
        None => SessionStatePayload {
            session_id: None,
            root: None,
            platform: crate::platform::Platform::current().js_name(),
        },
    })
}

/// Shared implementation used by the command, the menu and the failure dialog.
pub async fn open_folder<R: Runtime>(app: &AppHandle<R>) -> OpenFolderResult {
    let state = crate::state(app);
    open_folder_with_state(app, state.inner()).await
}

async fn open_folder_with_state<R: Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
) -> OpenFolderResult {
    let active_session_id = || {
        state
            .current_manager()
            .and_then(|manager| manager.state().session_id)
    };

    // One picker at a time. A second request while the sheet is open is a
    // no-op that reports "cancelled" and leaves the session untouched.
    let Ok(guard) = state.picker.try_lock() else {
        return OpenFolderResult {
            cancelled: true,
            session_id: active_session_id(),
        };
    };

    let picked = pick_folder(app).await;
    // Release the picker slot as soon as the sheet closes: the wait for the
    // switch to settle below can take seconds, and the failure dialog's
    // "Open Folder…" used to be swallowed because this guard was still held.
    drop(guard);

    let Some(root) = picked else {
        return OpenFolderResult {
            cancelled: true,
            session_id: active_session_id(),
        };
    };

    let Some(manager) = state.current_manager() else {
        return OpenFolderResult {
            cancelled: false,
            session_id: None,
        };
    };
    manager.request_switch(&root);
    // Wait for the switch to settle so the command's promise resolves with the
    // committed generation (or `None` when the user cancelled a retry dialog).
    let session = manager.settled_session().await;
    OpenFolderResult {
        cancelled: false,
        session_id: session
            .map(|session| session.generation())
            .or_else(active_session_id),
    }
}

/// Present the native folder picker exactly once.
async fn pick_folder<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let mut builder = app.dialog().file().set_title("Open Folder");
    if let Some(window) = app.get_webview_window(MAIN_WEBVIEW_LABEL) {
        builder = builder.set_parent(&window);
    }
    builder.pick_folder(move |picked| {
        let _ = sender.send(picked);
    });
    let picked = receiver.await.ok().flatten()?;
    picked.into_path().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_result_shape_matches_the_documented_contract() {
        let open = OpenFolderResult {
            cancelled: false,
            session_id: Some(3),
        };
        assert_eq!(
            serde_json::to_value(&open).unwrap(),
            serde_json::json!({ "cancelled": false, "sessionId": 3 })
        );
        let cancelled = OpenFolderResult {
            cancelled: true,
            session_id: None,
        };
        assert_eq!(
            serde_json::to_value(&cancelled).unwrap(),
            serde_json::json!({ "cancelled": true, "sessionId": null })
        );
    }
}
