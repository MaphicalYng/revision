//! revision desktop shell (Tauri v2).
//!
//! Architecture: one process, one webview window, one session manager.
//!
//! ```text
//! menu / picker / window events
//!   -> DesktopSessionManager (serial, generation-ordered)
//!   -> revision_core::Core (system git, no Node)
//!   -> revision_api::dispatch (the single route table)
//!
//! page at revision://app  (http://revision.app on Windows)
//!   -> fetch /api/*
//!   -> revision protocol handler -> dispatch (session token injected in Rust)
//! ```
//!
//! There is no loopback listener, no Node sidecar and no renderer-accessible
//! filesystem/shell/dialog surface.

pub mod app_url;
pub mod bridge;
pub mod commands;
pub mod dialogs;
pub mod host_actions;
pub mod menu;
pub mod platform;
pub mod protocol;
pub mod session;
pub mod settings;
pub mod window;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::{
    AppHandle, Manager, RunEvent, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    WindowEvent,
};

use revision_api::dispatch::ApiDeps;
use revision_core::localnet::SystemProbe;

use crate::platform::Platform;
use crate::protocol::MAIN_WEBVIEW_LABEL;
use crate::session::{DesktopSessionManager, SessionFactory, SessionHost, SystemSessionFactory};
use crate::settings::{SettingsStore, WindowSettings};

/// Debounce for window placement writes, matching the Electron 250 ms timer.
const WINDOW_SAVE_DEBOUNCE: Duration = Duration::from_millis(250);

/// Last known normal (un-maximised) window bounds.
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowMemo {
    pub bounds: Option<(i64, i64, i64, i64)>,
    pub maximized: bool,
}

/// Application-wide state shared by commands, the protocol and the menu.
pub struct AppState {
    pub settings: Arc<SettingsStore>,
    pub deps: ApiDeps,
    pub menu_recents: Mutex<Vec<String>>,
    pub picker: tokio::sync::Mutex<()>,
    pub window_memo: Mutex<WindowMemo>,
    window_save_seq: AtomicU64,
    manager: Mutex<Option<Arc<DesktopSessionManager>>>,
    shutting_down: AtomicBool,
    exit_started: AtomicBool,
}

impl AppState {
    pub fn new(settings: Arc<SettingsStore>, deps: ApiDeps) -> Self {
        Self {
            settings,
            deps,
            menu_recents: Mutex::new(Vec::new()),
            picker: tokio::sync::Mutex::new(()),
            window_memo: Mutex::new(WindowMemo::default()),
            window_save_seq: AtomicU64::new(0),
            manager: Mutex::new(None),
            shutting_down: AtomicBool::new(false),
            exit_started: AtomicBool::new(false),
        }
    }

    pub fn current_manager(&self) -> Option<Arc<DesktopSessionManager>> {
        self.manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn install_manager(&self, manager: Arc<DesktopSessionManager>) {
        *self
            .manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(manager);
    }

    fn take_manager(&self) -> Option<Arc<DesktopSessionManager>> {
        self.manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

/// Managed-state lookup.
pub fn state<R: Runtime>(app: &AppHandle<R>) -> tauri::State<'_, Arc<AppState>> {
    app.state::<Arc<AppState>>()
}

/// Finder-launched macOS apps do not inherit a login shell's `PATH`; without
/// this, `git --version` fails even though Git is installed.
pub fn augmented_path(platform: Platform, current: &str) -> String {
    let delimiter = if platform == Platform::Windows {
        ';'
    } else {
        ':'
    };
    let mut entries: Vec<String> = current
        .split(delimiter)
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect();
    let known: &[&str] = match platform {
        Platform::Macos => &[
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
            "/opt/local/bin",
        ],
        Platform::Linux => &[
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
            "/snap/bin",
        ],
        Platform::Windows => &[],
    };
    for entry in known {
        if !entries.iter().any(|existing| existing == entry) {
            entries.push((*entry).to_string());
        }
    }
    entries.join(&delimiter.to_string())
}

/// Apply [`augmented_path`] to the process environment before any git call.
pub fn ensure_executable_path() {
    let platform = Platform::current();
    let current = std::env::var("PATH").unwrap_or_default();
    let augmented = augmented_path(platform, &current);
    if !augmented.is_empty() {
        std::env::set_var("PATH", augmented);
    }
}

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("revision=warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

/// Build and run the app. Called from `main`.
pub fn run() {
    init_tracing();
    ensure_executable_path();

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            focus_or_recreate(app);
        }))
        .plugin(tauri_plugin_dialog::init())
        .register_asynchronous_uri_scheme_protocol(
            app_url::APP_SCHEME,
            |context, request, responder| {
                let app = context.app_handle().clone();
                let label = context.webview_label().to_string();
                tauri::async_runtime::spawn(async move {
                    let (response, head) = match protocol::prepare_request(&label, request) {
                        Err(rejection) => (rejection.response(), false),
                        Ok(prepared) => {
                            let head = prepared.head;
                            (serve_prepared(&app, prepared).await, head)
                        }
                    };
                    responder.respond(protocol::into_http(response, head));
                });
            },
        )
        .on_menu_event(|app, event| handle_menu_event(app, event.id().as_ref()))
        .invoke_handler(tauri::generate_handler![
            commands::desktop_open_folder,
            commands::desktop_get_session_state
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            setup(&handle)?;
            Ok(())
        });

    let app = match builder.build(tauri::generate_context!()) {
        Ok(app) => app,
        Err(error) => {
            // No app handle exists yet, so this one cannot be a native sheet.
            eprintln!("revision: unable to initialize the desktop application: {error}");
            std::process::exit(1);
        }
    };

    app.run(|app, event| match event {
        RunEvent::ExitRequested { api, .. } => handle_exit_request(app, api),
        RunEvent::WindowEvent { label, event, .. } => {
            if label == MAIN_WEBVIEW_LABEL {
                handle_window_event(app, event);
            }
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen {
            has_visible_windows: false,
            ..
        } => focus_or_recreate(app),
        _ => {}
    });
}

fn setup<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let settings_path = settings::default_settings_path()
        .unwrap_or_else(|| PathBuf::from(settings::SETTINGS_FILE_NAME));
    let loaded = settings::load(&settings_path);
    if let Some(warning) = loaded.warning.as_deref() {
        // A missing file is normal and never reaches here; anything else is a
        // real condition the user should be able to see in the log, tagged with
        // which case it was (invalid / unsupported-version / unreadable) so it
        // is not confused with "first launch".
        tracing::warn!(target: "revision::settings", state = loaded.state.as_str(), "{warning}");
    }
    let settings = Arc::new(SettingsStore::new(settings_path, loaded.settings));
    let deps = ApiDeps {
        probe: Arc::new(SystemProbe),
        host_actions: Some(Arc::new(host_actions::DesktopHostActions)),
    };
    app.manage(Arc::new(AppState::new(settings, deps)));

    if let Err(error) = menu::install(app) {
        tracing::warn!(target: "revision::menu", "menu install failed: {error}");
    }
    if let Err(error) = create_main_window(app) {
        tracing::error!(target: "revision::window", "cannot create window: {error}");
        fatal_dialog(app, "The desktop application could not be initialized.", 1);
        return Ok(());
    }
    start_session_manager(app);
    Ok(())
}

/// Report a startup failure with a native sheet and exit.
///
/// The detail (which may contain a path from the OS) only reaches the local
/// log; the dialog keeps the fixed user-facing copy.
fn fatal_dialog<R: Runtime>(app: &AppHandle<R>, message: &'static str, exit_code: i32) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
    let app = app.clone();
    app.dialog()
        .message(message)
        .title("Unable to start revision")
        .kind(MessageDialogKind::Error)
        .show(move |_| {
            app.exit(exit_code);
        });
}

/// Create the single main window if it does not exist.
fn create_main_window<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(MAIN_WEBVIEW_LABEL) {
        let _ = window.show();
        let _ = window.set_focus();
        return Ok(());
    }

    let state = state(app);
    let saved = state
        .settings
        .snapshot()
        .window
        .map(|window| window::SavedPlacement {
            width: window.width,
            height: window.height,
            maximized: window.maximized,
            x: window.x,
            y: window.y,
        });
    let (work_areas, primary) = monitor_work_areas(app);
    let placement = window::resolve(saved, &work_areas, primary);

    let url = tauri::Url::parse(&app_url::welcome_url())
        .map_err(|error| format!("invalid app URL: {error}"))?;
    let mut builder =
        WebviewWindowBuilder::new(app, MAIN_WEBVIEW_LABEL, WebviewUrl::CustomProtocol(url))
            .title("revision")
            .inner_size(placement.width as f64, placement.height as f64)
            .min_inner_size(placement.min_width as f64, placement.min_height as f64)
            .initialization_script(bridge::script(Platform::current()))
            // Any navigation away from the app origin is refused before it happens.
            .on_navigation(|url| app_url::is_platform_app_url(url.as_str()));
    if let (Some(x), Some(y)) = (placement.x, placement.y) {
        builder = builder.position(x as f64, y as f64);
    }
    let window = builder.build().map_err(|error| error.to_string())?;
    if placement.center {
        let _ = window.center();
    }
    if placement.maximized {
        let _ = window.maximize();
    }
    Ok(())
}

fn monitor_work_areas<R: Runtime>(app: &AppHandle<R>) -> (Vec<window::Rect>, window::Rect) {
    let mut areas = Vec::new();
    if let Ok(monitors) = app.available_monitors() {
        for monitor in monitors {
            areas.push(monitor_rect(&monitor));
        }
    }
    let primary = app
        .primary_monitor()
        .ok()
        .flatten()
        .map(|monitor| monitor_rect(&monitor))
        .or_else(|| areas.first().copied())
        .unwrap_or(window::FALLBACK_WORK_AREA);
    if areas.is_empty() {
        areas.push(primary);
    }
    (areas, primary)
}

fn monitor_rect(monitor: &tauri::window::Monitor) -> window::Rect {
    let area = monitor.work_area();
    let physical = window::Rect::new(
        area.position.x as i64,
        area.position.y as i64,
        area.size.width as i64,
        area.size.height as i64,
    );
    window::to_logical(physical, monitor.scale_factor())
}

/// Start a fresh manager and restore the last root when the window is rebuilt.
fn start_session_manager<R: Runtime>(app: &AppHandle<R>) {
    let state = state(app);
    if state.current_manager().is_some() {
        return;
    }
    let host: Arc<dyn SessionHost> = Arc::new(dialogs::TauriSessionHost::new(app.clone()));
    let factory: Arc<dyn SessionFactory> = Arc::new(SystemSessionFactory);
    let manager = DesktopSessionManager::new(host, factory, state.settings.clone());
    state.install_manager(manager.clone());
    tauri::async_runtime::spawn(manager.clone().run_worker());

    let snapshot = state.settings.snapshot();
    if snapshot.onboarded == Some(true) {
        if let Some(root) = snapshot.last_root {
            manager.request_switch(root);
        }
    }
}

fn focus_or_recreate<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window(MAIN_WEBVIEW_LABEL) {
        if window.is_minimized().unwrap_or(false) {
            let _ = window.unminimize();
        }
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }
    if let Err(error) = create_main_window(app) {
        tracing::error!(target: "revision::window", "cannot recreate window: {error}");
        return;
    }
    start_session_manager(app);
}

fn handle_menu_event<R: Runtime>(app: &AppHandle<R>, id: &str) {
    match id {
        menu::ID_OPEN_FOLDER => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let _ = commands::open_folder(&app).await;
            });
        }
        menu::ID_CLEAR_RECENT => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let state = state(&app).inner().clone();
                if let Err(error) = state.settings.clear_recent().await {
                    tracing::warn!(target: "revision::settings", "{error}");
                }
                if let Err(error) = menu::install(&app) {
                    tracing::warn!(target: "revision::menu", "menu rebuild failed: {error}");
                }
            });
        }
        other if other.starts_with(menu::RECENT_PREFIX) => {
            let index: usize = match other[menu::RECENT_PREFIX.len()..].parse() {
                Ok(index) => index,
                Err(_) => return,
            };
            let state = state(app).inner().clone();
            let root = state
                .menu_recents
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(index)
                .cloned();
            let Some(root) = root else {
                return;
            };
            if let Some(manager) = state.current_manager() {
                manager.request_switch(root);
            }
        }
        command if bridge::is_command(command) => menu::forward_command(app, command),
        _ => {}
    }
}

fn handle_window_event<R: Runtime>(app: &AppHandle<R>, event: WindowEvent) {
    match event {
        WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
            record_window_state(app);
            schedule_window_save(app);
        }
        WindowEvent::CloseRequested { .. } => {
            record_window_state(app);
            let state = state(app).inner().clone();
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(error) = state.settings.persist().await {
                    tracing::warn!(target: "revision::settings", "{error}");
                }
                let _ = app;
            });
        }
        WindowEvent::Destroyed => {
            let state = state(app).inner().clone();
            if let Some(manager) = state.take_manager() {
                tauri::async_runtime::spawn(async move {
                    manager.shutdown().await;
                });
            }
            let persist_state = state.clone();
            tauri::async_runtime::spawn(async move {
                let _ = persist_state.settings.flush().await;
            });
            #[cfg(not(target_os = "macos"))]
            app.exit(0);
        }
        _ => {}
    }
}

fn logical_bounds<R: Runtime>(window: &WebviewWindow<R>) -> Option<(i64, i64, i64, i64)> {
    let scale = window.scale_factor().ok().filter(|scale| *scale > 0.0)?;
    let position = window.outer_position().ok()?;
    let size = window.outer_size().ok()?;
    Some((
        (position.x as f64 / scale).round() as i64,
        (position.y as f64 / scale).round() as i64,
        (size.width as f64 / scale).round() as i64,
        (size.height as f64 / scale).round() as i64,
    ))
}

/// Copy the window's current normal bounds into the settings cache.
fn record_window_state<R: Runtime>(app: &AppHandle<R>) {
    let Some(window) = app.get_webview_window(MAIN_WEBVIEW_LABEL) else {
        return;
    };
    let state = state(app);
    let maximized = window.is_maximized().unwrap_or(false);
    let mut memo = state
        .window_memo
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(bounds) = logical_bounds(&window) {
        if !maximized && bounds.2 > 0 && bounds.3 > 0 {
            memo.bounds = Some(bounds);
        }
    }
    memo.maximized = maximized;
    if let Some((x, y, width, height)) = memo.bounds {
        drop(memo);
        state.settings.set_window(WindowSettings {
            width,
            height,
            maximized,
            x: Some(x),
            y: Some(y),
        });
    }
}

fn schedule_window_save<R: Runtime>(app: &AppHandle<R>) {
    let current = state(app).inner().clone();
    let sequence = current.window_save_seq.fetch_add(1, Ordering::SeqCst) + 1;
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(WINDOW_SAVE_DEBOUNCE).await;
        if current.window_save_seq.load(Ordering::SeqCst) != sequence {
            return;
        }
        if let Err(error) = current.settings.persist().await {
            tracing::warn!(target: "revision::settings", "{error}");
        }
    });
}

async fn serve_prepared<R: Runtime>(
    app: &AppHandle<R>,
    prepared: protocol::PreparedRequest,
) -> revision_api::ApiResponse {
    let state = state(app);
    match state.current_manager() {
        Some(manager) => {
            let protocol_state = protocol::ProtocolState {
                manager: &manager,
                deps: &state.deps,
            };
            protocol::serve(&protocol_state, prepared).await
        }
        None => revision_api::ApiResponse::error(
            "desktop",
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "no active session",
        ),
    }
}

/// Quit sequence: stop new switches, cancel git, close the session, flush
/// settings — then let the process exit.
fn handle_exit_request<R: Runtime>(app: &AppHandle<R>, api: tauri::ExitRequestApi) {
    let state = state(app).inner().clone();
    if state.shutting_down.load(Ordering::SeqCst) {
        return;
    }
    api.prevent_exit();
    if state.exit_started.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        record_window_state(&app);
        if let Some(manager) = state.take_manager() {
            manager.shutdown().await;
        }
        if let Err(error) = state.settings.flush().await {
            tracing::warn!(target: "revision::settings", "{error}");
        }
        state.shutting_down.store(true, Ordering::SeqCst);
        app.exit(0);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_gains_the_homebrew_and_local_prefixes() {
        let path = augmented_path(Platform::Macos, "/usr/bin:/bin");
        assert_eq!(
            path,
            "/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin:/usr/sbin:/sbin:/opt/local/bin"
        );
    }

    #[test]
    fn existing_entries_are_not_duplicated() {
        let path = augmented_path(Platform::Macos, "/opt/homebrew/bin:/usr/bin");
        assert_eq!(path.matches("/opt/homebrew/bin").count(), 1);
        assert_eq!(path.matches("/usr/bin").count(), 1);
    }

    #[test]
    fn linux_and_windows_use_their_own_separator_and_prefixes() {
        let linux = augmented_path(Platform::Linux, "/usr/bin");
        assert!(linux.starts_with("/usr/bin:/usr/local/bin"));
        assert!(linux.contains("/snap/bin"));
        let windows = augmented_path(Platform::Windows, r"C:\Windows");
        assert_eq!(windows, r"C:\Windows");
    }

    #[test]
    fn an_empty_path_is_filled_in() {
        let path = augmented_path(Platform::Linux, "");
        assert!(path.starts_with("/usr/local/bin:/usr/bin"));
        assert!(!path.starts_with(':'));
    }
}
