//! The native [`SessionHost`] implementation.
//!
//! This is the only place that opens dialogs, sets the window title, navigates
//! and rebuilds the menu. Dialog copy is deliberately terse: subprocess output,
//! repository paths and debug details stay in the local log and are never shown
//! here.

use std::path::Path;

use async_trait::async_trait;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_dialog::{
    DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult,
};

use crate::app_url::app_root_url;
use crate::commands;
use crate::menu;
use crate::protocol::MAIN_WEBVIEW_LABEL;
use crate::session::{
    FailureAction, GitDialogMode, RetryChoice, SessionEvent, SessionHost, SessionSummary,
};

/// Fixed copy for the missing-git dialog; never interpolates a path or output.
pub const GIT_REQUIRED: &str =
    "Install Git, then retry. revision also searches common install locations when PATH is incomplete.";
/// Fixed copy for the failed-switch dialog.
pub const OPEN_FAILED: &str =
    "The folder could not be opened. Retry, choose another folder, or cancel.";

/// Native host backed by the Tauri app handle.
pub struct TauriSessionHost<R: Runtime> {
    app: AppHandle<R>,
}

impl<R: Runtime> TauriSessionHost<R> {
    pub fn new(app: AppHandle<R>) -> Self {
        Self { app }
    }

    async fn choose(
        &self,
        title: &'static str,
        detail: &'static str,
        buttons: MessageDialogButtons,
    ) -> Option<String> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let mut dialog = self
            .app
            .dialog()
            .message(detail)
            .title(title)
            .kind(MessageDialogKind::Error)
            .buttons(buttons);
        if let Some(window) = self.app.get_webview_window(MAIN_WEBVIEW_LABEL) {
            dialog = dialog.parent(&window);
        }
        dialog.show_with_result(move |result| {
            let _ = sender.send(result);
        });
        let result = receiver.await.ok()?;
        Some(match result {
            MessageDialogResult::Ok => "ok".to_string(),
            MessageDialogResult::Yes => "yes".to_string(),
            MessageDialogResult::No => "no".to_string(),
            MessageDialogResult::Custom(label) => label,
            MessageDialogResult::Cancel => "cancel".to_string(),
        })
    }
}

#[async_trait]
impl<R: Runtime> SessionHost for TauriSessionHost<R> {
    async fn git_missing(&self, mode: GitDialogMode) -> RetryChoice {
        let (retry, other) = match mode {
            GitDialogMode::Startup => ("Retry", "Quit"),
            GitDialogMode::Switch => ("Retry", "Cancel"),
        };
        let answer = self
            .choose(
                "Git is required",
                GIT_REQUIRED,
                MessageDialogButtons::OkCancelCustom(retry.to_string(), other.to_string()),
            )
            .await;
        match answer.as_deref() {
            Some(label) if label == retry => RetryChoice::Retry,
            _ => RetryChoice::Abort,
        }
    }

    async fn open_failed(&self) -> FailureAction {
        let retry = "Retry";
        let open = "Open Folder…";
        let answer = self
            .choose(
                "Unable to open folder",
                OPEN_FAILED,
                MessageDialogButtons::OkCancelCustom(retry.to_string(), open.to_string()),
            )
            .await;
        match answer.as_deref() {
            Some(label) if label == retry => FailureAction::Retry,
            Some(label) if label == open => FailureAction::OpenFolder,
            _ => FailureAction::Cancel,
        }
    }

    async fn session_event(&self, event: SessionEvent) {
        let _ = self.app.emit("revision:session", event);
    }

    async fn activated(&self, summary: SessionSummary) {
        if let Some(window) = self.app.get_webview_window(MAIN_WEBVIEW_LABEL) {
            let _ = window.set_title(&window_title(&summary.root));
            if let Ok(url) = tauri::Url::parse(&app_root_url()) {
                // Fixed navigation target: never the event payload, never a
                // repository path, never a query string.
                let _ = window.navigate(url);
            }
        }
        if let Err(error) = menu::install(&self.app) {
            tracing::warn!(target: "revision::menu", "menu rebuild failed: {error}");
        }
    }

    async fn quit_app(&self) {
        self.app.exit(0);
    }

    async fn request_open_folder(&self) {
        let app = self.app.clone();
        tauri::async_runtime::spawn(async move {
            let _ = commands::open_folder(&app).await;
        });
    }
}

/// `revision — <folder name>` with the same fallbacks as the Electron shell.
pub fn window_title(root: &str) -> String {
    let name = Path::new(root)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty());
    match name {
        Some(name) => format!("revision — {name}"),
        None => {
            let fallback = Path::new(root)
                .components()
                .next()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .unwrap_or_else(|| root.to_string());
            if fallback.is_empty() {
                "revision".to_string()
            } else {
                format!("revision — {fallback}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_uses_the_folder_name() {
        assert_eq!(
            window_title("/Users/example/src/revision"),
            "revision — revision"
        );
        assert_eq!(window_title("/Users/example/my repo"), "revision — my repo");
    }

    #[test]
    fn the_title_tolerates_a_filesystem_root() {
        assert_eq!(window_title("/"), "revision — /");
    }

    #[test]
    fn the_dialog_copy_is_fixed_text() {
        for copy in [GIT_REQUIRED, OPEN_FAILED] {
            assert!(!copy.contains('/'));
            assert!(!copy.contains('{'));
            assert!(!copy.contains("token"));
        }
    }
}
