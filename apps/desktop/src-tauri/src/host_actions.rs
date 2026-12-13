//! macOS-only host actions exposed through `dispatch`.
//!
//! `POST /api/localnet/open-settings` may only open the one hard-coded Local
//! Network privacy pane. There is no parameter, no shell and no arbitrary deep
//! link: the URL is a constant compiled into core, and the action is only
//! reachable after the session token check plus `desktop_actions = true`.

#[cfg(target_os = "macos")]
use std::path::Path;
#[cfg(target_os = "macos")]
use std::time::Duration;

use async_trait::async_trait;
use revision_api::dispatch::HostActions;
use revision_core::CoreError;
#[cfg(target_os = "macos")]
use revision_core::LOCAL_NETWORK_SETTINGS_URL;

/// Upper bound on the platform `open` helper; it normally exits immediately.
#[cfg(target_os = "macos")]
const OPEN_BUDGET: Duration = Duration::from_secs(5);

/// Desktop implementation of the API host actions.
#[derive(Debug, Default)]
pub struct DesktopHostActions;

#[async_trait]
impl HostActions for DesktopHostActions {
    async fn open_local_network_settings(&self) -> Result<(), CoreError> {
        #[cfg(target_os = "macos")]
        {
            let mut command = tokio::process::Command::new("open");
            command.arg(LOCAL_NETWORK_SETTINGS_URL).kill_on_drop(true);
            match tokio::time::timeout(OPEN_BUDGET, command.status()).await {
                Ok(Ok(status)) if status.success() => Ok(()),
                Ok(Ok(status)) => Err(CoreError::bad_request(format!(
                    "open settings failed with {status}"
                ))),
                Ok(Err(error)) => Err(CoreError::io(
                    "spawn",
                    Path::new(LOCAL_NETWORK_SETTINGS_URL),
                    error,
                )),
                Err(_) => Err(CoreError::bad_request("open settings timed out")),
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            // No other platform has this privacy pane; do not pretend it does.
            Err(CoreError::bad_request(
                "local network settings are only available on macOS",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn the_settings_url_is_the_fixed_privacy_pane() {
        assert_eq!(
            LOCAL_NETWORK_SETTINGS_URL,
            "x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork"
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn other_platforms_refuse_the_action() {
        assert!(DesktopHostActions
            .open_local_network_settings()
            .await
            .is_err());
    }
}
