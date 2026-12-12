//! The application menu.
//!
//! Menu contents are described by a small, testable plan ([`plan`]); the Tauri
//! objects are built from it in [`install`]. Recent folders are read from the
//! persisted settings, never from the renderer, and a menu click only queues a
//! switch — it cannot name an arbitrary path or URL.

use serde::Serialize;
use tauri::menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem, SubmenuBuilder};
use tauri::{AppHandle, Emitter, Manager, Runtime};

use crate::app_url::is_platform_app_url;
use crate::bridge::COMMANDS;
use crate::platform::Platform;

/// Opening the folder picker from the menu.
pub const ID_OPEN_FOLDER: &str = "open-folder";
/// Clearing the recent-folder list.
pub const ID_CLEAR_RECENT: &str = "clear-recent";
/// Prefix of a recent-folder entry (`recent-0` … `recent-9`).
pub const RECENT_PREFIX: &str = "recent-";
/// View-menu command ids map one-to-one onto [`COMMANDS`].
pub const VIEW_IDS: [&str; 4] = [
    "refresh",
    "toggle-sidebar",
    "filter-commits",
    "filter-files",
];
/// Platform-neutral labels, kept here so tests can assert the exact set.
pub const VIEW_LABELS: [&str; 4] = [
    "Refresh",
    "Toggle Commit List",
    "Filter Commits",
    "Filter Changed Files",
];
/// Keyboard shortcuts carried over from the Electron menu.
pub const VIEW_ACCELERATORS: [&str; 4] = [
    "CmdOrCtrl+R",
    "CmdOrCtrl+B",
    "CmdOrCtrl+F",
    "CmdOrCtrl+Shift+F",
];

/// One recent-folder entry in the plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentEntry {
    pub id: String,
    pub label: String,
    pub root: String,
}

/// Testable description of the menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MenuPlan {
    pub recents: Vec<RecentEntry>,
    pub recents_placeholder: bool,
    pub clear_recent_enabled: bool,
    pub open_folder_accelerator: &'static str,
    pub view_ids: [&'static str; 4],
    pub view_labels: [&'static str; 4],
    pub view_accelerators: [&'static str; 4],
    pub has_quit_item_after_close: bool,
}

/// Build the plan for `platform` from the persisted recent roots.
pub fn plan(platform: Platform, recent_roots: &[String]) -> MenuPlan {
    let recents: Vec<RecentEntry> = recent_roots
        .iter()
        .take(10)
        .enumerate()
        .filter(|(_, root)| !root.is_empty())
        .map(|(index, root)| RecentEntry {
            id: format!("{RECENT_PREFIX}{index}"),
            label: root.clone(),
            root: root.clone(),
        })
        .collect();
    MenuPlan {
        recents_placeholder: recents.is_empty(),
        clear_recent_enabled: !recents.is_empty(),
        recents,
        open_folder_accelerator: "CmdOrCtrl+O",
        view_ids: VIEW_IDS,
        view_labels: VIEW_LABELS,
        view_accelerators: VIEW_ACCELERATORS,
        has_quit_item_after_close: !platform.is_macos(),
    }
}

/// Install (or replace) the application menu and remember the recents that the
/// menu ids refer to.
pub fn install<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let state = crate::state(app);
    let settings = state.settings.snapshot();
    let platform = Platform::current();
    let plan = plan(platform, &settings.recent_roots);
    *state
        .menu_recents
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = plan
        .recents
        .iter()
        .map(|entry| entry.root.clone())
        .collect();

    let open_folder = MenuItemBuilder::new("Open Folder…")
        .id(ID_OPEN_FOLDER)
        .accelerator(plan.open_folder_accelerator)
        .build(app)?;

    let mut recent_menu = SubmenuBuilder::new(app, "Open Recent");
    if plan.recents_placeholder {
        let placeholder = MenuItemBuilder::new("No Recent Folders")
            .id("no-recent")
            .enabled(false)
            .build(app)?;
        recent_menu = recent_menu.item(&placeholder);
    } else {
        for entry in &plan.recents {
            let item = MenuItemBuilder::new(&entry.label)
                .id(&entry.id)
                .build(app)?;
            recent_menu = recent_menu.item(&item);
        }
    }
    let clear_recent = MenuItemBuilder::new("Clear Recent")
        .id(ID_CLEAR_RECENT)
        .enabled(plan.clear_recent_enabled)
        .build(app)?;
    recent_menu = recent_menu.separator().item(&clear_recent);
    let recent_menu = recent_menu.build()?;

    let close = PredefinedMenuItem::close_window(app, None)?;
    let mut file_menu = SubmenuBuilder::new(app, "File")
        .item(&open_folder)
        .item(&recent_menu)
        .separator()
        .item(&close);
    if plan.has_quit_item_after_close {
        let quit = PredefinedMenuItem::quit(app, None)?;
        file_menu = file_menu.separator().item(&quit);
    }
    let file_menu = file_menu.build()?;

    let edit_menu = SubmenuBuilder::new(app, "Edit")
        .item(&PredefinedMenuItem::undo(app, None)?)
        .item(&PredefinedMenuItem::redo(app, None)?)
        .separator()
        .item(&PredefinedMenuItem::cut(app, None)?)
        .item(&PredefinedMenuItem::copy(app, None)?)
        .item(&PredefinedMenuItem::paste(app, None)?)
        .item(&PredefinedMenuItem::select_all(app, None)?)
        .build()?;

    let mut view_menu = SubmenuBuilder::new(app, "View");
    for (index, id) in plan.view_ids.iter().enumerate() {
        let item = MenuItemBuilder::new(plan.view_labels[index])
            .id(*id)
            .accelerator(plan.view_accelerators[index])
            .build(app)?;
        view_menu = view_menu.item(&item);
        if index == 1 {
            view_menu = view_menu.separator();
        }
    }
    let view_menu = view_menu.build()?;

    let mut menu = MenuBuilder::new(app);
    if platform.is_macos() {
        let app_menu = SubmenuBuilder::new(app, app.package_info().name.clone())
            .item(&PredefinedMenuItem::about(app, None, None)?)
            .separator()
            .item(&PredefinedMenuItem::services(app, None)?)
            .separator()
            .item(&PredefinedMenuItem::hide(app, None)?)
            .item(&PredefinedMenuItem::hide_others(app, None)?)
            .item(&PredefinedMenuItem::show_all(app, None)?)
            .separator()
            .item(&PredefinedMenuItem::quit(app, None)?)
            .build()?;
        menu = menu.item(&app_menu);
    }
    let menu = menu
        .item(&file_menu)
        .item(&edit_menu)
        .item(&view_menu)
        .build()?;
    app.set_menu(menu)?;
    Ok(())
}

/// Forward one whitelisted View command to the page, but only while a session
/// is ready and the window is showing the app origin.
pub fn forward_command<R: Runtime>(app: &AppHandle<R>, command: &str) {
    if !COMMANDS.contains(&command) {
        return;
    }
    let Some(state) = app.try_state::<std::sync::Arc<crate::AppState>>() else {
        return;
    };
    let Some(manager) = state.current_manager() else {
        return;
    };
    if manager.active_session().is_none() {
        return;
    }
    let Some(window) = app.get_webview_window(crate::protocol::MAIN_WEBVIEW_LABEL) else {
        return;
    };
    let showing_app = window
        .url()
        .map(|url| is_platform_app_url(url.as_str()))
        .unwrap_or(false);
    if !showing_app {
        return;
    }
    let _ = app.emit("revision:command", command);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recents_are_ordered_capped_and_identified() {
        let roots: Vec<String> = (0..12).map(|index| format!("/repo{index}")).collect();
        let plan = plan(Platform::Macos, &roots);
        assert_eq!(plan.recents.len(), 10);
        assert_eq!(plan.recents[0].id, "recent-0");
        assert_eq!(plan.recents[0].label, "/repo0");
        assert_eq!(plan.recents[9].root, "/repo9");
        assert!(!plan.recents_placeholder);
        assert!(plan.clear_recent_enabled);
    }

    #[test]
    fn an_empty_recent_list_shows_a_disabled_placeholder() {
        let plan = plan(Platform::Macos, &[]);
        assert!(plan.recents.is_empty());
        assert!(plan.recents_placeholder);
        assert!(!plan.clear_recent_enabled);
    }

    #[test]
    fn empty_roots_never_become_menu_items() {
        let plan = plan(Platform::Macos, &["".to_string(), "/repo".to_string()]);
        assert_eq!(plan.recents.len(), 1);
        assert_eq!(plan.recents[0].root, "/repo");
    }

    #[test]
    fn the_view_menu_is_exactly_the_four_bridge_commands() {
        let plan = plan(Platform::Linux, &[]);
        assert_eq!(plan.view_ids, COMMANDS);
        assert_eq!(plan.view_labels.len(), 4);
        assert_eq!(plan.view_accelerators.len(), 4);
        for (index, label) in plan.view_labels.iter().enumerate() {
            assert!(!label.is_empty());
            assert!(plan.view_accelerators[index].starts_with("CmdOrCtrl+"));
        }
    }

    #[test]
    fn close_and_quit_differ_by_platform() {
        assert!(!plan(Platform::Macos, &[]).has_quit_item_after_close);
        assert!(plan(Platform::Windows, &[]).has_quit_item_after_close);
        assert!(plan(Platform::Linux, &[]).has_quit_item_after_close);
    }
}
