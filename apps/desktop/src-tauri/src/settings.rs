//! The desktop settings file, byte-compatible with the Electron build.
//!
//! The file is the same `version: 1` JSON the Electron shell writes, in the
//! same Electron `userData` directory, so last root, recent folders and window
//! placement survive the desktop migration without a copy step.
//!
//! # Rules carried over from `src/desktop/settings.ts`
//!
//! - Unknown or older/newer `version` → defaults (do not guess).
//! - `recentRoots`: non-empty strings only, de-duplicated in file order, at
//!   most ten entries. `Clear Recent` empties the list but keeps `lastRoot`.
//! - `window`: only restored when width/height are positive integers and
//!   `maximized` is a boolean; `x`/`y` are optional integers.
//! - Corrupt JSON falls back to defaults instead of blocking startup.
//! - Writes go to a temporary file in the same directory and are then renamed
//!   over the target, so a crash never leaves a half-written settings file.
//!   On Unix the file is created 0600. A failed write keeps the previous file
//!   and removes the temporary one.
//! - One serial write queue: concurrent updates cannot interleave a rename with
//!   another update's snapshot.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::platform::Platform;

/// On-disk format version. Only exactly `1` is understood.
pub const SETTINGS_VERSION: u64 = 1;
/// Upper bound on remembered folders, matching the Electron shell.
pub const RECENT_LIMIT: usize = 10;
/// Directory name Electron derives from `package.json` (`name`).
pub const APP_DIRECTORY_NAME: &str = "@maphicalyng/revision";
/// Settings file name inside that directory.
pub const SETTINGS_FILE_NAME: &str = "settings.json";

/// Persisted window placement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowSettings {
    pub width: i64,
    pub height: i64,
    pub maximized: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<i64>,
}

/// The whole settings document. Field order is the Electron insertion order so
/// a save does not churn the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopSettings {
    pub version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_root: Option<String>,
    pub recent_roots: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub onboarded: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowSettings>,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            last_root: None,
            recent_roots: Vec::new(),
            onboarded: None,
            window: None,
        }
    }
}

/// How the on-disk settings file was interpreted.
///
/// The four cases are kept apart instead of collapsing into "defaults": a
/// missing file is normal, an unreadable file and a corrupt file are not, and a
/// file written by a *newer* build must be reported rather than silently
/// replaced on the next save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsState {
    /// No file yet: first launch, defaults are correct and nothing is wrong.
    Missing,
    /// Read, parsed and understood: the file was used.
    Loaded,
    /// Present but not valid JSON (or not a JSON object): defaults, reported.
    Invalid,
    /// Present and valid JSON, but a version this build does not understand.
    UnsupportedVersion,
    /// Present but unreadable (permissions, a directory, IO): defaults, reported.
    Unreadable,
}

impl SettingsState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Loaded => "loaded",
            Self::Invalid => "invalid",
            Self::UnsupportedVersion => "unsupported-version",
            Self::Unreadable => "unreadable",
        }
    }

    /// Whether the file existed but could not be used, so the caller must report it.
    pub fn is_lossy(self) -> bool {
        matches!(
            self,
            Self::Invalid | Self::UnsupportedVersion | Self::Unreadable
        )
    }
}

/// Outcome of reading the settings file.
#[derive(Debug, Clone)]
pub struct SettingsLoad {
    pub settings: DesktopSettings,
    /// Which of the four cases produced `settings`.
    pub state: SettingsState,
    /// Set when the file existed but could not be used. Corrupt JSON is a
    /// normal, documented fallback; other IO errors are reported to the caller
    /// so it can log them without refusing to start.
    pub warning: Option<String>,
}

/// Locate Electron's `app.getPath("userData")` directory without Electron.
///
/// macOS:   `~/Library/Application Support/@maphicalyng/revision`
/// Windows: `%APPDATA%\@maphicalyng\revision`
/// Linux:   `$XDG_CONFIG_HOME/@maphicalyng/revision` (or `~/.config/...`)
///
/// The slash inside the npm package name is a real path separator, exactly as
/// Electron joins `appData` with `app.name`.
pub fn user_data_dir(platform: Platform, env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let base = match platform {
        Platform::Macos => PathBuf::from(env("HOME")?).join("Library/Application Support"),
        Platform::Windows => PathBuf::from(env("APPDATA")?),
        Platform::Linux => match env("XDG_CONFIG_HOME") {
            Some(config) if !config.is_empty() => PathBuf::from(config),
            _ => PathBuf::from(env("HOME")?).join(".config"),
        },
    };
    Some(base.join(APP_DIRECTORY_NAME))
}

/// `user_data_dir(..)/settings.json`.
pub fn settings_path(platform: Platform, env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    Some(user_data_dir(platform, env)?.join(SETTINGS_FILE_NAME))
}

/// Production settings path for the running OS.
pub fn default_settings_path() -> Option<PathBuf> {
    settings_path(Platform::current(), |name| std::env::var(name).ok())
}

/// Validate and normalise one parsed document.
pub fn normalize(value: &Value) -> DesktopSettings {
    let Value::Object(object) = value else {
        return DesktopSettings::default();
    };
    if !is_version_one(object.get("version")) {
        return DesktopSettings::default();
    }

    let mut settings = DesktopSettings::default();

    if let Some(Value::String(root)) = object.get("lastRoot") {
        if !root.is_empty() {
            settings.last_root = Some(root.clone());
        }
    }
    if matches!(object.get("onboarded"), Some(Value::Bool(true))) {
        settings.onboarded = Some(true);
    }
    if let Some(Value::Array(roots)) = object.get("recentRoots") {
        let mut seen: Vec<String> = Vec::new();
        for root in roots {
            let Value::String(root) = root else {
                continue;
            };
            if root.is_empty() || seen.iter().any(|item| item == root) {
                continue;
            }
            seen.push(root.clone());
            if seen.len() == RECENT_LIMIT {
                break;
            }
        }
        settings.recent_roots = seen;
    }
    if let Some(Value::Object(window)) = object.get("window") {
        if let Some(window) = normalize_window(window) {
            settings.window = Some(window);
        }
    }
    settings
}

/// Whether a JSON number is the integer `1`.
fn is_version_one(value: Option<&Value>) -> bool {
    match value.and_then(Value::as_f64) {
        Some(number) => number == SETTINGS_VERSION as f64,
        None => false,
    }
}

fn normalize_window(object: &Map<String, Value>) -> Option<WindowSettings> {
    let width = positive_integer(object.get("width"))?;
    let height = positive_integer(object.get("height"))?;
    let maximized = match object.get("maximized") {
        Some(Value::Bool(value)) => *value,
        _ => return None,
    };
    Some(WindowSettings {
        width,
        height,
        maximized,
        x: integer(object.get("x")),
        y: integer(object.get("y")),
    })
}

fn positive_integer(value: Option<&Value>) -> Option<i64> {
    integer(value).filter(|number| *number > 0)
}

fn integer(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if let Some(number) = value.as_i64() {
        return Some(number);
    }
    // JSON `1440.0` parses as f64 but `Number.isInteger` accepts it.
    value
        .as_f64()
        .filter(|number| number.is_finite() && number.fract() == 0.0)
        .and_then(|number| {
            let rounded = number as i64;
            (rounded as f64 == number).then_some(rounded)
        })
}

/// Return `settings` with `root` recorded as last root and most recent folder.
pub fn record_recent_root(settings: &DesktopSettings, root: &str) -> DesktopSettings {
    let mut next = normalize(&serde_json::to_value(settings).unwrap_or(Value::Null));
    if !root.is_empty() {
        next.last_root = Some(root.to_string());
        let mut roots = vec![root.to_string()];
        roots.extend(
            next.recent_roots
                .iter()
                .filter(|item| item.as_str() != root)
                .cloned(),
        );
        roots.truncate(RECENT_LIMIT);
        next.recent_roots = roots;
    }
    next
}

/// `Clear Recent`: empty the list, keep `lastRoot` and the window placement.
pub fn clear_recent_roots(settings: &DesktopSettings) -> DesktopSettings {
    let mut next = normalize(&serde_json::to_value(settings).unwrap_or(Value::Null));
    next.recent_roots = Vec::new();
    next
}

/// Render the exact bytes the Electron shell writes.
pub fn render(settings: &DesktopSettings) -> String {
    // The value round-trips through `normalize` so a corrupted in-memory value
    // can never be persisted.
    let normalized = normalize(&serde_json::to_value(settings).unwrap_or(Value::Null));
    let mut text = serde_json::to_string_pretty(&normalized).unwrap_or_else(|_| "{}".to_string());
    text.push('\n');
    text
}

/// Read and normalise the settings file at `path`.
pub fn load(path: &Path) -> SettingsLoad {
    let source = match std::fs::read_to_string(path) {
        Ok(source) => source,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return SettingsLoad {
                settings: DesktopSettings::default(),
                state: SettingsState::Missing,
                warning: None,
            }
        }
        Err(error) => return unreadable(path, &error.to_string()),
    };
    let value = match serde_json::from_str::<Value>(&source) {
        Ok(value) => value,
        Err(error) => return invalid(path, &format!("is not valid JSON ({error})")),
    };
    let Value::Object(object) = &value else {
        return invalid(path, "is not a JSON object");
    };
    if !is_version_one(object.get("version")) {
        return match object.get("version").and_then(Value::as_f64) {
            Some(version) => unsupported_version(path, version),
            None => invalid(path, "has no version field"),
        };
    }
    SettingsLoad {
        settings: normalize(&value),
        state: SettingsState::Loaded,
        warning: None,
    }
}

/// A present-but-unusable file: defaults, with the reason recorded.
fn invalid(path: &Path, detail: &str) -> SettingsLoad {
    SettingsLoad {
        settings: DesktopSettings::default(),
        state: SettingsState::Invalid,
        warning: Some(format!(
            "settings: {} {detail}; using defaults",
            path.display()
        )),
    }
}

/// A file from a newer build: never silently treated as "just defaults", and
/// never silently overwritten with an older schema.
fn unsupported_version(path: &Path, version: f64) -> SettingsLoad {
    SettingsLoad {
        settings: DesktopSettings::default(),
        state: SettingsState::UnsupportedVersion,
        warning: Some(format!(
            "settings: {} is version {version}, this build understands only {SETTINGS_VERSION}; using defaults and keeping the file untouched",
            path.display()
        )),
    }
}

fn unreadable(path: &Path, detail: &str) -> SettingsLoad {
    SettingsLoad {
        settings: DesktopSettings::default(),
        state: SettingsState::Unreadable,
        warning: Some(format!(
            "settings: cannot read {}: {detail}; using defaults",
            path.display()
        )),
    }
}

/// Settings plus its serial write queue.
#[derive(Debug)]
pub struct SettingsStore {
    path: PathBuf,
    state: RwLock<DesktopSettings>,
    write_lock: tokio::sync::Mutex<()>,
    counter: AtomicU64,
}

/// Why a settings write failed. The previous file is still on disk.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("settings: cannot create {}: {source}", path.display())]
    Directory { path: PathBuf, source: io::Error },
    #[error("settings: cannot write {}: {source}", path.display())]
    Write { path: PathBuf, source: io::Error },
    #[error("settings: cannot replace {}: {source}", path.display())]
    Rename { path: PathBuf, source: io::Error },
}

impl SettingsStore {
    pub fn new(path: PathBuf, settings: DesktopSettings) -> Self {
        Self {
            path,
            state: RwLock::new(settings),
            write_lock: tokio::sync::Mutex::new(()),
            counter: AtomicU64::new(0),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn snapshot(&self) -> DesktopSettings {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Replace the cached window placement (called from window events, which
    /// are synchronous). The caller schedules [`SettingsStore::persist`].
    pub fn set_window(&self, window: WindowSettings) {
        let mut state = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.window = Some(window);
    }

    /// Record a successfully committed root: `lastRoot`, recent list, onboarded.
    pub async fn commit_root(&self, root: &str) -> Result<(), SettingsError> {
        self.update(|settings| {
            *settings = record_recent_root(settings, root);
            settings.onboarded = Some(true);
        })
        .await
    }

    /// Clear the recent list without touching `lastRoot`.
    pub async fn clear_recent(&self) -> Result<(), SettingsError> {
        self.update(|settings| {
            *settings = clear_recent_roots(settings);
        })
        .await
    }

    /// Apply one mutation and persist it under the serial write queue.
    pub async fn update<F>(&self, mutate: F) -> Result<(), SettingsError>
    where
        F: FnOnce(&mut DesktopSettings) + Send,
    {
        let _guard = self.write_lock.lock().await;
        {
            let mut state = self
                .state
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            mutate(&mut state);
        }
        self.write_locked().await
    }

    /// Persist the current cached state, waiting for any earlier write.
    pub async fn persist(&self) -> Result<(), SettingsError> {
        let _guard = self.write_lock.lock().await;
        self.write_locked().await
    }

    /// Wait for the queue to drain and write the latest snapshot once.
    pub async fn flush(&self) -> Result<(), SettingsError> {
        self.persist().await
    }

    async fn write_locked(&self) -> Result<(), SettingsError> {
        let snapshot = self.snapshot();
        let payload = render(&snapshot);
        let directory = self
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(|source| SettingsError::Directory {
                path: directory.clone(),
                source,
            })?;

        let temporary = self.temporary_path(&directory);
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            options.mode(0o600);
        }
        let mut file = match options.open(&temporary).await {
            Ok(file) => file,
            Err(source) => {
                // `create_new` failed, so this process did not create the file:
                // do not remove a name somebody else owns.
                return Err(SettingsError::Write {
                    path: temporary,
                    source,
                });
            }
        };
        let written = async {
            use tokio::io::AsyncWriteExt as _;
            file.write_all(payload.as_bytes()).await?;
            file.flush().await?;
            file.sync_all().await
        }
        .await;
        drop(file);
        if let Err(source) = written {
            // Never leave a stray temporary file behind: a later launch must
            // not mistake it for settings.
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(SettingsError::Write {
                path: temporary,
                source,
            });
        }
        if let Err(source) = tokio::fs::rename(&temporary, &self.path).await {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(SettingsError::Rename {
                path: self.path.clone(),
                source,
            });
        }
        Ok(())
    }

    fn temporary_path(&self, directory: &Path) -> PathBuf {
        let sequence = self.counter.fetch_add(1, Ordering::Relaxed);
        let name = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| SETTINGS_FILE_NAME.to_string());
        // The random component means a same-user process cannot pre-create the
        // name and make `create_new` fail forever (Electron uses `randomUUID`
        // here for the same reason).
        directory.join(format!(
            ".{name}.{}.{sequence}.{:016x}.tmp",
            std::process::id(),
            random_nonce()
        ))
    }
}

/// A process-local random value, without adding a dependency.
///
/// `RandomState` is seeded from the OS and advances its key per instance, so
/// two calls never return the same value in one process.
fn random_nonce() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(std::process::id() as u64);
    hasher.finish()
}

/// Serialise one settings document without touching the filesystem. Used by
/// tests and by the settings-file migration check.
pub fn to_json(settings: &DesktopSettings) -> Value {
    json!(settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_for(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_string())
        }
    }

    #[test]
    fn macos_uses_the_electron_user_data_directory() {
        let env = env_for(&[("HOME", "/Users/example")]);
        assert_eq!(
            user_data_dir(Platform::Macos, env).unwrap(),
            PathBuf::from("/Users/example/Library/Application Support/@maphicalyng/revision")
        );
    }

    #[test]
    fn linux_prefers_xdg_config_home() {
        let with_xdg = env_for(&[("HOME", "/home/example"), ("XDG_CONFIG_HOME", "/cfg")]);
        assert_eq!(
            user_data_dir(Platform::Linux, with_xdg).unwrap(),
            PathBuf::from("/cfg/@maphicalyng/revision")
        );
        let without_xdg = env_for(&[("HOME", "/home/example")]);
        assert_eq!(
            user_data_dir(Platform::Linux, without_xdg).unwrap(),
            PathBuf::from("/home/example/.config/@maphicalyng/revision")
        );
    }

    #[test]
    fn windows_uses_appdata_and_keeps_the_nested_package_name() {
        let env = env_for(&[("APPDATA", "C:\\Users\\example\\AppData\\Roaming")]);
        let path = user_data_dir(Platform::Windows, env).unwrap();
        assert!(path.ends_with("@maphicalyng/revision"));
    }

    #[test]
    fn missing_home_means_no_path() {
        assert!(settings_path(Platform::Macos, env_for(&[])).is_none());
    }

    #[test]
    fn defaults_are_a_versioned_empty_document() {
        let settings = DesktopSettings::default();
        assert_eq!(
            render(&settings),
            "{\n  \"version\": 1,\n  \"recentRoots\": []\n}\n"
        );
    }

    #[test]
    fn unknown_versions_fall_back_to_defaults() {
        for version in [json!(2), json!(0), json!("1"), json!(null), json!(1.5)] {
            let value =
                json!({ "version": version, "lastRoot": "/repo", "recentRoots": ["/repo"] });
            assert_eq!(normalize(&value), DesktopSettings::default());
        }
        // `1.0` is the integer one in JavaScript.
        let value = json!({ "version": 1.0, "lastRoot": "/repo" });
        assert_eq!(normalize(&value).last_root.as_deref(), Some("/repo"));
    }

    #[test]
    fn recent_roots_are_cleaned_deduped_and_capped() {
        let mut roots: Vec<Value> = (0..15).map(|index| json!(format!("/r{index}"))).collect();
        roots.insert(3, json!("/r1"));
        roots.insert(5, json!(""));
        roots.insert(6, json!(7));
        let value = json!({ "version": 1, "recentRoots": roots });
        let settings = normalize(&value);
        assert_eq!(settings.recent_roots.len(), RECENT_LIMIT);
        assert_eq!(settings.recent_roots[0], "/r0");
        assert_eq!(settings.recent_roots[1], "/r1");
        assert_eq!(settings.recent_roots[2], "/r2");
        assert_eq!(settings.recent_roots[9], "/r9");
    }

    #[test]
    fn window_requires_integer_size_and_boolean_maximized() {
        let valid = json!({
            "version": 1,
            "window": { "x": -40, "y": 12, "width": 1440, "height": 900, "maximized": true }
        });
        let window = normalize(&valid).window.unwrap();
        assert_eq!(window.width, 1440);
        assert_eq!(window.height, 900);
        assert_eq!(window.x, Some(-40));
        assert!(window.maximized);

        for window in [
            json!({ "width": 0, "height": 900, "maximized": true }),
            json!({ "width": 1440.5, "height": 900, "maximized": true }),
            json!({ "width": 1440, "height": 900, "maximized": "yes" }),
            json!({ "width": 1440, "height": 900 }),
            json!({ "width": "1440", "height": 900, "maximized": false }),
        ] {
            let value = json!({ "version": 1, "window": window });
            assert!(normalize(&value).window.is_none());
        }

        // `1440.0` is an integer for Number.isInteger.
        let integral_float = json!({
            "version": 1,
            "window": { "width": 1440.0, "height": 900.0, "maximized": false }
        });
        assert_eq!(normalize(&integral_float).window.unwrap().width, 1440);
    }

    #[test]
    fn recording_a_root_moves_it_to_the_front_and_caps_the_list() {
        let mut settings = DesktopSettings::default();
        for index in 0..12 {
            settings = record_recent_root(&settings, &format!("/repo{index}"));
        }
        assert_eq!(settings.recent_roots.len(), RECENT_LIMIT);
        assert_eq!(settings.recent_roots[0], "/repo11");
        assert_eq!(settings.last_root.as_deref(), Some("/repo11"));

        let again = record_recent_root(&settings, "/repo5");
        assert_eq!(again.recent_roots[0], "/repo5");
        assert_eq!(
            again
                .recent_roots
                .iter()
                .filter(|root| *root == "/repo5")
                .count(),
            1
        );
        assert_eq!(again.recent_roots.len(), RECENT_LIMIT);
    }

    #[test]
    fn clearing_recent_keeps_the_last_root_and_window() {
        let window = WindowSettings {
            width: 1440,
            height: 900,
            maximized: false,
            x: Some(10),
            y: Some(20),
        };
        let settings = DesktopSettings {
            version: 1,
            last_root: Some("/repo".into()),
            recent_roots: vec!["/repo".into(), "/other".into()],
            onboarded: Some(true),
            window: Some(window.clone()),
        };
        let cleared = clear_recent_roots(&settings);
        assert!(cleared.recent_roots.is_empty());
        assert_eq!(cleared.last_root.as_deref(), Some("/repo"));
        assert_eq!(cleared.window, Some(window));
        assert_eq!(cleared.onboarded, Some(true));
    }

    #[test]
    fn corrupt_json_falls_back_to_defaults() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        std::fs::write(&path, b"{ not json").unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.settings, DesktopSettings::default());
        assert!(loaded.warning.is_some());
    }

    #[test]
    fn missing_file_is_a_silent_default() {
        let directory = tempfile::tempdir().unwrap();
        let loaded = load(&directory.path().join("settings.json"));
        assert_eq!(loaded.settings, DesktopSettings::default());
        assert!(loaded.warning.is_none());
        assert_eq!(loaded.state, SettingsState::Missing);
        assert!(!loaded.state.is_lossy());
    }

    #[test]
    fn the_four_load_cases_are_distinguished() {
        let directory = tempfile::tempdir().unwrap();

        // 1. exists, version 1: used as-is.
        let valid = directory.path().join("valid.json");
        std::fs::write(&valid, br#"{"version":1,"lastRoot":"/repo"}"#).unwrap();
        let loaded = load(&valid);
        assert_eq!(loaded.state, SettingsState::Loaded);
        assert_eq!(loaded.settings.last_root.as_deref(), Some("/repo"));
        assert!(loaded.warning.is_none());

        // 2. exists, not JSON: reported, defaults.
        let invalid = directory.path().join("invalid.json");
        std::fs::write(&invalid, b"{ not json").unwrap();
        let loaded = load(&invalid);
        assert_eq!(loaded.state, SettingsState::Invalid);
        assert!(loaded.state.is_lossy());
        assert!(loaded.warning.unwrap().contains("not valid JSON"));

        // 3. exists, valid JSON, but not an object: reported, defaults.
        let array = directory.path().join("array.json");
        std::fs::write(&array, b"[1, 2, 3]").unwrap();
        let loaded = load(&array);
        assert_eq!(loaded.state, SettingsState::Invalid);
        assert!(loaded.warning.unwrap().contains("not a JSON object"));

        // 4. exists, valid JSON, a version from the future: reported by name,
        //    with the file left alone.
        let future = directory.path().join("future.json");
        let original = br#"{"version":2,"lastRoot":"/repo"}"#;
        std::fs::write(&future, original).unwrap();
        let loaded = load(&future);
        assert_eq!(loaded.state, SettingsState::UnsupportedVersion);
        assert_eq!(loaded.settings, DesktopSettings::default());
        let warning = loaded.warning.unwrap();
        assert!(warning.contains("version 2"), "{warning}");
        assert!(warning.contains("untouched"), "{warning}");
        assert_eq!(std::fs::read(&future).unwrap(), original);

        // 5. exists but is unreadable (a directory): reported as such.
        let unreadable_path = directory.path().join("directory.json");
        std::fs::create_dir(&unreadable_path).unwrap();
        let loaded = load(&unreadable_path);
        assert_eq!(loaded.state, SettingsState::Unreadable);
        assert!(loaded.warning.unwrap().contains("cannot read"));
    }

    #[test]
    fn temporary_names_are_unpredictable_and_unique() {
        let directory = tempfile::tempdir().unwrap();
        let store = SettingsStore::new(
            directory.path().join("settings.json"),
            DesktopSettings::default(),
        );
        let first = store.temporary_path(directory.path());
        let second = store.temporary_path(directory.path());
        assert_ne!(first, second);
        let mut nonces: Vec<String> = Vec::new();
        for (index, name) in [&first, &second].into_iter().enumerate() {
            let name = name.file_name().unwrap().to_string_lossy().into_owned();
            assert!(name.starts_with(".settings.json."), "{name}");
            assert!(name.ends_with(".tmp"), "{name}");
            assert!(
                name.contains(&format!(".{}.{index}.", std::process::id())),
                "{name}"
            );
            // The component before `.tmp` is the random nonce, not the pid.
            let nonce = name.trim_end_matches(".tmp").rsplit('.').next().unwrap();
            assert_eq!(nonce.len(), 16, "{name}");
            assert!(
                nonce.chars().all(|character| character.is_ascii_hexdigit()),
                "{name}"
            );
            nonces.push(nonce.to_string());
        }
        assert_ne!(nonces[0], nonces[1], "two writes must not reuse a nonce");
    }

    #[tokio::test]
    async fn settings_round_trip_writes_pretty_json_with_0600() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested/settings.json");
        let store = SettingsStore::new(path.clone(), DesktopSettings::default());
        store.commit_root("/repo").await.unwrap();
        store
            .update(|settings| {
                settings.window = Some(WindowSettings {
                    width: 1200,
                    height: 800,
                    maximized: true,
                    x: None,
                    y: None,
                })
            })
            .await
            .unwrap();

        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.ends_with('\n'));
        assert!(saved.contains("\"version\": 1"));
        assert!(saved.contains("\"lastRoot\": \"/repo\""));
        assert!(saved.contains("\"maximized\": true"));
        let parsed = normalize(&serde_json::from_str(&saved).unwrap());
        assert_eq!(parsed, store.snapshot());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "settings file must be private");
        }
    }

    #[tokio::test]
    async fn concurrent_updates_serialise_into_one_valid_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        let store =
            std::sync::Arc::new(SettingsStore::new(path.clone(), DesktopSettings::default()));
        let mut tasks = Vec::new();
        for index in 0..12 {
            let store = store.clone();
            tasks.push(tokio::spawn(async move {
                store
                    .update(|settings| {
                        settings.last_root = Some(format!("/repo{index}"));
                        settings.recent_roots = vec![format!("/repo{index}")];
                    })
                    .await
                    .unwrap();
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        store.flush().await.unwrap();

        let parsed: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed, serde_json::to_value(store.snapshot()).unwrap());
        // No temporary files survive a successful queue drain.
        let leftovers: Vec<_> = std::fs::read_dir(directory.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temporary files left: {leftovers:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_write_keeps_the_old_file_and_removes_the_temporary() {
        use std::os::unix::fs::PermissionsExt as _;
        if libc_geteuid() == 0 {
            return; // root ignores directory permissions
        }

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        let store = SettingsStore::new(path.clone(), DesktopSettings::default());
        store.commit_root("/first").await.unwrap();
        let before = std::fs::read_to_string(&path).unwrap();

        let mut permissions = std::fs::metadata(directory.path()).unwrap().permissions();
        permissions.set_mode(0o500);
        std::fs::set_permissions(directory.path(), permissions).unwrap();

        let result = store.commit_root("/second").await;
        assert!(result.is_err(), "a read-only directory must fail the write");

        let mut permissions = std::fs::metadata(directory.path()).unwrap().permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(directory.path(), permissions).unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        let leftovers: Vec<_> = std::fs::read_dir(directory.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temporary files left: {leftovers:?}");
    }

    // `libc` is not a dependency; `id -u` is a cheap root check.
    #[cfg(unix)]
    fn libc_geteuid() -> u32 {
        std::process::Command::new("id")
            .arg("-u")
            .output()
            .ok()
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(1)
    }

    #[test]
    fn to_json_matches_the_writer() {
        let settings = DesktopSettings {
            version: 1,
            last_root: Some("/repo".into()),
            recent_roots: vec!["/repo".into()],
            onboarded: Some(true),
            window: None,
        };
        assert_eq!(to_json(&settings)["version"], 1);
        assert_eq!(to_json(&settings)["onboarded"], true);
        assert!(to_json(&settings).get("window").is_none());
    }
}
