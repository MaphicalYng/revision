//! Generation of the controlled `window.revisionDesktop` bridge.
//!
//! The injected script is a checked-in template; the command whitelist and the
//! platform string are substituted from Rust constants so the renderer can
//! never be handed a longer list than [`COMMANDS`].

use crate::platform::Platform;

/// Menu commands the native shell may forward to the page.
///
/// This is the complete list. It mirrors `DesktopCommand` in
/// `src/desktop/ipc.ts` and `bindDesktop` in `src/page.ts`.
pub const COMMANDS: [&str; 4] = [
    "refresh",
    "toggle-sidebar",
    "filter-commits",
    "filter-files",
];

/// The bridge template, embedded at compile time (no runtime file reads).
pub const TEMPLATE: &str = include_str!("../assets/bridge.js");

const COMMANDS_PLACEHOLDER: &str = "__REVISION_COMMANDS__";
const PLATFORM_PLACEHOLDER: &str = "__REVISION_PLATFORM__";

/// Render the initialization script for `platform`.
pub fn script(platform: Platform) -> String {
    let commands = serde_json::to_string(&COMMANDS).expect("command list serialises");
    let platform = serde_json::to_string(platform.js_name()).expect("platform serialises");
    TEMPLATE
        .replace(COMMANDS_PLACEHOLDER, &commands)
        .replace(PLATFORM_PLACEHOLDER, &platform)
}

/// Whether a value is one of the whitelisted commands.
pub fn is_command(value: &str) -> bool {
    COMMANDS.contains(&value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_whitelist_is_exactly_the_documented_four() {
        assert_eq!(
            COMMANDS,
            [
                "refresh",
                "toggle-sidebar",
                "filter-commits",
                "filter-files"
            ]
        );
        assert!(is_command("refresh"));
        assert!(!is_command("open-folder"));
        assert!(!is_command(""));
        assert!(!is_command("REFRESH"));
    }

    #[test]
    fn the_script_substitutes_the_whitelist_and_platform() {
        for platform in [Platform::Macos, Platform::Windows, Platform::Linux] {
            let script = script(platform);
            assert!(!script.contains(COMMANDS_PLACEHOLDER));
            assert!(!script.contains(PLATFORM_PLACEHOLDER));
            assert!(script.contains(&format!("\"{}\"", platform.js_name())));
            for command in COMMANDS {
                assert!(script.contains(&format!("\"{command}\"")), "{command}");
            }
            assert!(script.contains("plugin:event|listen"));
            assert!(script.contains("plugin:event|unlisten"));
            assert!(script.contains("desktop_open_folder"));
            assert!(script.contains("pagehide"));
        }
    }

    #[test]
    fn the_bridge_exposes_only_the_four_documented_members() {
        let script = script(Platform::Macos);
        for member in ["runtime:", "platform:", "openFolder:", "onCommand:"] {
            assert!(script.contains(member), "{member}");
        }
        // No renderer-facing escape hatches: no plugin namespaces, no globals.
        for forbidden in [
            "plugin:fs",
            "plugin:shell",
            "plugin:dialog",
            "plugin:http",
            "plugin:notification",
            "plugin:global-shortcut",
            "require(",
            "fetch(",
            "XMLHttpRequest",
            "__TAURI__",
            "revision:session",
        ] {
            assert!(!script.contains(forbidden), "{forbidden} must not appear");
        }
        // Only three invoke targets exist, and all of them are fixed strings.
        let invokes: Vec<&str> = script
            .match_indices("internals.invoke(")
            .map(|(index, _)| &script[index..])
            .collect();
        assert_eq!(
            invokes.len(),
            3,
            "expected openFolder + event listen + event unlisten"
        );
        assert!(!script.contains("invoke(command"));
        assert!(!script.contains("invoke(path"));
    }

    #[test]
    fn unknown_commands_are_filtered_before_the_listener_runs() {
        let script = script(Platform::Linux);
        assert!(script.contains("allowed[value] === true"));
        assert!(script.contains("typeof value === \"string\""));
    }
}
