//! The desktop session state machine.
//!
//! One worker drains root-switch requests serially. Every request carries a
//! generation; only the newest generation may commit. A candidate session is
//! fully built (root check, `git --version`, core registry) before it replaces
//! the active one, so a failed or superseded candidate never disturbs the
//! repository the window is showing.
//!
//! The manager owns no UI: dialogs, events, navigation and settings persistence
//! go through [`SessionHost`] and [`SettingsStore`], which makes the state
//! machine testable without a webview.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use tokio::sync::{watch, Notify};

use revision_api::SecretToken;
use revision_core::{
    Cancellation, Core, CoreError, GitCli, GitSpec, StreamControl, StreamOutcome, SystemGit,
};

use crate::platform::Platform;
use crate::settings::SettingsStore;

/// `git --version` budget before a root is accepted.
const GIT_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(5);
/// Upper bound on waiting for the worker to stop during shutdown.
const WORKER_STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// One live repository session.
pub struct Session {
    generation: u64,
    root: PathBuf,
    token: SecretToken,
    core: Arc<Core>,
    cancel: Cancellation,
}

impl Session {
    fn new(generation: u64, root: PathBuf, core: Arc<Core>, cancel: Cancellation) -> Self {
        Self {
            generation,
            root,
            token: SecretToken::generate(),
            core,
            cancel,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn root_string(&self) -> String {
        self.root.to_string_lossy().into_owned()
    }

    /// Per-session bearer token, injected by the protocol adapter. Never sent
    /// to the renderer.
    pub fn token(&self) -> &SecretToken {
        &self.token
    }

    pub fn core(&self) -> &Core {
        &self.core
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Any git child process still running for this root is killed here, so
        // a superseded or closed session cannot keep a process alive.
        self.cancel.cancel();
    }
}

impl std::fmt::Debug for Session {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Session")
            .field("generation", &self.generation)
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

/// A [`GitCli`] that stamps the session cancellation token onto every call.
///
/// `revision-core` takes an optional [`Cancellation`] per [`GitSpec`] but its
/// facade does not accept one yet; injecting it at the process boundary gives
/// the desktop shell real "stop git when the session goes away" behaviour
/// without touching core's API.
#[derive(Debug)]
pub struct SessionGit {
    inner: SystemGit,
    cancel: Cancellation,
}

impl SessionGit {
    pub fn new(cancel: Cancellation) -> Self {
        Self {
            inner: SystemGit::new(),
            cancel,
        }
    }

    fn stamped(&self, spec: &GitSpec) -> GitSpec {
        let mut spec = spec.clone();
        if spec.cancellation.is_none() {
            spec.cancellation = Some(self.cancel.clone());
        }
        spec
    }
}

#[async_trait]
impl GitCli for SessionGit {
    async fn run(&self, repo: &Path, spec: &GitSpec) -> Result<String, CoreError> {
        self.inner.run(repo, &self.stamped(spec)).await
    }

    async fn stream(
        &self,
        repo: &Path,
        spec: &GitSpec,
        on_line: &mut (dyn for<'a> FnMut(&'a str) -> StreamControl + Send),
    ) -> Result<StreamOutcome, CoreError> {
        self.inner.stream(repo, &self.stamped(spec), on_line).await
    }
}

/// Why a candidate root could not become a session.
#[derive(Debug)]
pub enum PrepareError {
    /// The path is missing, is not a directory, or is not readable.
    Root { message: String },
    /// `git --version` did not succeed.
    GitUnavailable { message: String },
    /// The core refused the root.
    Open { error: CoreError },
    /// The job was cancelled (superseded, or the app is closing).
    ///
    /// This is a normal close, not a failure: no dialog is shown, no error is
    /// reported to the user and nothing is logged as a problem.
    Cancelled,
}

impl std::fmt::Display for PrepareError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Root { message } => write!(formatter, "root: {message}"),
            Self::GitUnavailable { message } => write!(formatter, "git: {message}"),
            Self::Open { error } => write!(formatter, "{error}"),
            Self::Cancelled => write!(formatter, "cancelled"),
        }
    }
}

/// Builds candidate sessions. Injectable so the state machine can be tested
/// with scripted delays and failures.
#[async_trait]
pub trait SessionFactory: Send + Sync {
    async fn prepare(&self, root: &Path, cancel: &Cancellation) -> Result<Arc<Core>, PrepareError>;
}

/// Production factory: validate the directory, prove git runs, open the core
/// with a cancellation-aware git backend.
#[derive(Debug, Default)]
pub struct SystemSessionFactory;

#[async_trait]
impl SessionFactory for SystemSessionFactory {
    async fn prepare(&self, root: &Path, cancel: &Cancellation) -> Result<Arc<Core>, PrepareError> {
        let root = absolute_root(root);
        let metadata = std::fs::metadata(&root).map_err(|error| PrepareError::Root {
            message: format!("{}: {error}", root.display()),
        })?;
        if !metadata.is_dir() {
            return Err(PrepareError::Root {
                message: format!("{}: not a directory", root.display()),
            });
        }
        // Opening the directory is the real readability check; permission bits
        // alone are not enough on every platform.
        std::fs::read_dir(&root).map_err(|error| PrepareError::Root {
            message: format!("{}: {error}", root.display()),
        })?;

        let spec = GitSpec::new(["--version"])
            .timeout(GIT_PREFLIGHT_TIMEOUT)
            .cancellation(cancel.clone());
        match SystemGit::new().run(&root, &spec).await {
            Ok(_) => {}
            // A cancelled preflight is a normal close, not "git is missing".
            Err(error) if error.is_cancelled() => return Err(PrepareError::Cancelled),
            Err(error) => {
                return Err(PrepareError::GitUnavailable {
                    message: error.api_message(),
                })
            }
        }

        let git: Arc<dyn GitCli> = Arc::new(SessionGit::new(cancel.clone()));
        match Core::with_git(root, git).await {
            Ok(core) => Ok(Arc::new(core)),
            Err(error) if error.is_cancelled() => Err(PrepareError::Cancelled),
            Err(error) => Err(PrepareError::Open { error }),
        }
    }
}

/// Make a relative path absolute without resolving symlinks (`path.resolve`).
pub fn absolute_root(root: &Path) -> PathBuf {
    if root.is_absolute() {
        return root.to_path_buf();
    }
    match std::env::current_dir() {
        Ok(cwd) => cwd.join(root),
        Err(_) => root.to_path_buf(),
    }
}

/// Which dialog copy to use for a missing git binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitDialogMode {
    /// First root of a launch: Retry / Quit.
    Startup,
    /// A later root switch: Retry / Cancel.
    Switch,
}

/// Result of the native "git is required" dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryChoice {
    Retry,
    Abort,
}

/// Result of the native "unable to open folder" dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureAction {
    Retry,
    OpenFolder,
    Cancel,
}

/// `revision:session` payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEvent {
    pub session_id: Option<u64>,
    /// `"ready"` or `"closed"`.
    pub state: &'static str,
    pub root: Option<String>,
}

impl SessionEvent {
    pub fn ready(session: &Session) -> Self {
        Self {
            session_id: Some(session.generation),
            state: "ready",
            root: Some(session.root_string()),
        }
    }

    pub fn closed(generation: u64, root: &Path) -> Self {
        Self {
            session_id: Some(generation),
            state: "closed",
            root: Some(root.to_string_lossy().into_owned()),
        }
    }
}

/// What a committed session exposes to the shell (title, navigation, menu).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub generation: u64,
    pub root: String,
}

/// Payload of `desktop_get_session_state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStatePayload {
    pub session_id: Option<u64>,
    pub root: Option<String>,
    pub platform: &'static str,
}

/// Native side effects the state machine needs. No dialog is ever opened from
/// this crate directly, so tests can script every answer.
#[async_trait]
pub trait SessionHost: Send + Sync {
    async fn git_missing(&self, mode: GitDialogMode) -> RetryChoice;
    async fn open_failed(&self) -> FailureAction;
    async fn session_event(&self, event: SessionEvent);
    async fn activated(&self, summary: SessionSummary);
    async fn quit_app(&self);
    /// The failure dialog asked for another folder; the shell opens the same
    /// single picker `desktop_open_folder` uses.
    async fn request_open_folder(&self);
}

/// Observable phase of the session state machine.
///
/// `NoSession` → `Switching` → `Ready` → `Closing`, exactly the states the
/// design names. `Switching` covers both a queued and a running job; only one
/// job is ever processed at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionPhase {
    NoSession,
    Switching,
    Ready,
    Closing,
}

/// One queued switch.
#[derive(Debug, Clone)]
struct Job {
    generation: u64,
    root: PathBuf,
    cancel: Cancellation,
}

#[derive(Debug)]
struct ManagerState {
    active: Option<Arc<Session>>,
    latest: u64,
    queued: Option<Job>,
    running: Option<Job>,
    initial: bool,
    closing: bool,
}

/// Serial, generation-ordered root switching.
pub struct DesktopSessionManager {
    host: Arc<dyn SessionHost>,
    factory: Arc<dyn SessionFactory>,
    settings: Arc<SettingsStore>,
    state: Mutex<ManagerState>,
    wake: Notify,
    busy: watch::Sender<bool>,
    worker_alive: AtomicBool,
}

impl DesktopSessionManager {
    pub fn new(
        host: Arc<dyn SessionHost>,
        factory: Arc<dyn SessionFactory>,
        settings: Arc<SettingsStore>,
    ) -> Arc<Self> {
        let (busy, _receiver) = watch::channel(false);
        Arc::new(Self {
            host,
            factory,
            settings,
            state: Mutex::new(ManagerState {
                active: None,
                latest: 0,
                queued: None,
                running: None,
                initial: true,
                closing: false,
            }),
            wake: Notify::new(),
            busy,
            worker_alive: AtomicBool::new(false),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ManagerState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Queue a root switch and return its generation.
    ///
    /// A newer request replaces a queued one and cancels a running one; only the
    /// last generation can ever commit.
    pub fn request_switch(&self, root: impl Into<PathBuf>) -> u64 {
        let root = absolute_root(&root.into());
        let mut state = self.lock();
        if state.closing {
            return state.latest;
        }
        state.latest += 1;
        let generation = state.latest;
        if let Some(superseded) = state.queued.take() {
            superseded.cancel.cancel();
        }
        if let Some(running) = state.running.as_ref() {
            if running.generation < generation {
                running.cancel.cancel();
            }
        }
        state.queued = Some(Job {
            generation,
            root,
            cancel: Cancellation::new(),
        });
        drop(state);
        self.wake.notify_one();
        generation
    }

    /// Active session, or `None` while no root is ready or the shell is closing.
    pub fn active_session(&self) -> Option<Arc<Session>> {
        let state = self.lock();
        if state.closing {
            return None;
        }
        state.active.clone()
    }

    /// Current state for `desktop_get_session_state`.
    pub fn state(&self) -> SessionStatePayload {
        let state = self.lock();
        let active = if state.closing {
            None
        } else {
            state.active.as_ref()
        };
        SessionStatePayload {
            session_id: active.map(|session| session.generation),
            root: active.map(|session| session.root_string()),
            platform: Platform::current().js_name(),
        }
    }

    /// Current phase of the state machine.
    pub fn phase(&self) -> SessionPhase {
        let state = self.lock();
        if state.closing {
            SessionPhase::Closing
        } else if state.running.is_some() || state.queued.is_some() {
            SessionPhase::Switching
        } else if state.active.is_some() {
            SessionPhase::Ready
        } else {
            SessionPhase::NoSession
        }
    }

    pub fn latest_generation(&self) -> u64 {
        self.lock().latest
    }

    pub fn is_closing(&self) -> bool {
        self.lock().closing
    }

    fn is_busy(&self) -> bool {
        let state = self.lock();
        state.queued.is_some() || state.running.is_some()
    }

    fn is_current(&self, job: &Job) -> bool {
        let state = self.lock();
        !state.closing && job.generation == state.latest
    }

    /// Wait until the queue is empty, then report the active session.
    pub async fn settled_session(&self) -> Option<Arc<Session>> {
        let mut busy = self.busy.subscribe();
        loop {
            if !*busy.borrow_and_update() && !self.is_busy() {
                return self.active_session();
            }
            if busy.changed().await.is_err() {
                return self.active_session();
            }
        }
    }

    /// The single worker. Spawn once per app window.
    pub async fn run_worker(self: Arc<Self>) {
        self.worker_alive.store(true, Ordering::SeqCst);
        struct Alive(Arc<DesktopSessionManager>);
        impl Drop for Alive {
            fn drop(&mut self) {
                self.0.worker_alive.store(false, Ordering::SeqCst);
                let _ = self.0.busy.send_replace(false);
            }
        }
        let _alive = Alive(self.clone());

        loop {
            let job = {
                let mut state = self.lock();
                if state.closing {
                    return;
                }
                let job = state.queued.take();
                if let Some(job) = job.as_ref() {
                    state.running = Some(job.clone());
                }
                job
            };
            let Some(job) = job else {
                self.wake.notified().await;
                continue;
            };
            self.busy.send_replace(true);
            self.run_job(job).await;
            {
                let mut state = self.lock();
                state.running = None;
                state.initial = false;
            }
            if !self.is_busy() {
                self.busy.send_replace(false);
            }
            if self.is_closing() {
                return;
            }
        }
    }

    async fn run_job(&self, job: Job) {
        loop {
            if !self.is_current(&job) {
                job.cancel.cancel();
                return;
            }
            let mode = if self.lock().initial {
                GitDialogMode::Startup
            } else {
                GitDialogMode::Switch
            };

            match self.factory.prepare(&job.root, &job.cancel).await {
                Ok(core) => {
                    if !self.is_current(&job) {
                        job.cancel.cancel();
                        return;
                    }
                    let session = Arc::new(Session::new(
                        job.generation,
                        job.root.clone(),
                        core,
                        job.cancel.clone(),
                    ));
                    self.commit(session).await;
                    return;
                }
                // Superseded or closing: finish the job without a dialog, a
                // user-visible error or a failure log.
                Err(PrepareError::Cancelled) => {
                    tracing::debug!(target: "revision::session", "root switch cancelled");
                    return;
                }
                Err(PrepareError::GitUnavailable { message }) => {
                    // The native dialog never shows subprocess output; the
                    // diagnostic only reaches the local log.
                    tracing::warn!(target: "revision::session", "git preflight failed: {message}");
                    if !self.is_current(&job) {
                        return;
                    }
                    match self.host.git_missing(mode).await {
                        RetryChoice::Retry => continue,
                        RetryChoice::Abort => {
                            if mode == GitDialogMode::Startup {
                                self.host.quit_app().await;
                            }
                            job.cancel.cancel();
                            return;
                        }
                    }
                }
                Err(error @ (PrepareError::Root { .. } | PrepareError::Open { .. })) => {
                    tracing::warn!(target: "revision::session", "cannot open root: {error}");
                    if !self.is_current(&job) {
                        return;
                    }
                    match self.host.open_failed().await {
                        FailureAction::Retry => continue,
                        FailureAction::OpenFolder => {
                            self.host.request_open_folder().await;
                            job.cancel.cancel();
                            return;
                        }
                        FailureAction::Cancel => {
                            job.cancel.cancel();
                            return;
                        }
                    }
                }
            }
        }
    }

    async fn commit(&self, session: Arc<Session>) {
        let previous = {
            let mut state = self.lock();
            if state.closing || session.generation != state.latest {
                drop(state);
                session.cancel.cancel();
                return;
            }
            state.active.replace(session.clone())
        };

        // The replacement is already visible to new requests. Cancel and
        // announce the old session outside the lock so no dialog or event can
        // stall request routing.
        if let Some(previous) = previous {
            previous.cancel.cancel();
            self.host
                .session_event(SessionEvent::closed(previous.generation, previous.root()))
                .await;
            drop(previous);
        }

        if let Err(error) = self.settings.commit_root(&session.root_string()).await {
            tracing::warn!(target: "revision::settings", "{error}");
        }
        self.host.session_event(SessionEvent::ready(&session)).await;
        self.host
            .activated(SessionSummary {
                generation: session.generation,
                root: session.root_string(),
            })
            .await;
    }

    /// Stop accepting switches, cancel in-flight work, close the active
    /// session and wait (bounded) for the worker to observe it.
    pub async fn shutdown(&self) {
        let (already_closing, active, queued) = {
            let mut state = self.lock();
            let already = state.closing;
            state.closing = true;
            state.latest += 1;
            let queued = state.queued.take();
            if let Some(job) = state.running.as_ref() {
                job.cancel.cancel();
            }
            if let Some(job) = queued.as_ref() {
                job.cancel.cancel();
            }
            (already, state.active.take(), queued)
        };
        self.wake.notify_one();
        drop(queued);

        if let Some(active) = active {
            active.cancel.cancel();
            self.host
                .session_event(SessionEvent::closed(active.generation, active.root()))
                .await;
            drop(active);
        }

        if already_closing {
            return;
        }
        if !self.worker_alive.load(Ordering::SeqCst) {
            return;
        }
        let mut busy = self.busy.subscribe();
        loop {
            if !self.worker_alive.load(Ordering::SeqCst) {
                return;
            }
            if tokio::time::timeout(WORKER_STOP_TIMEOUT, busy.changed())
                .await
                .is_err()
            {
                tracing::warn!(target: "revision::session", "worker did not stop within 5s");
                return;
            }
        }
    }
}

/// Test-only host: scripted dialog answers and recorded effects.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::collections::VecDeque;

    #[derive(Debug, Default)]
    pub struct ScriptedHost {
        pub git_choices: Mutex<VecDeque<RetryChoice>>,
        pub git_modes: Mutex<Vec<GitDialogMode>>,
        pub failure_actions: Mutex<VecDeque<FailureAction>>,
        pub failures: Mutex<usize>,
        pub events: Mutex<Vec<SessionEvent>>,
        pub activated: Mutex<Vec<SessionSummary>>,
        pub quits: Mutex<usize>,
        pub open_folder_requests: Mutex<usize>,
    }

    impl ScriptedHost {
        pub fn push_git(&self, choice: RetryChoice) {
            self.git_choices.lock().unwrap().push_back(choice);
        }

        pub fn push_failure(&self, action: FailureAction) {
            self.failure_actions.lock().unwrap().push_back(action);
        }

        pub fn activated_roots(&self) -> Vec<String> {
            self.activated
                .lock()
                .unwrap()
                .iter()
                .map(|summary| summary.root.clone())
                .collect()
        }

        pub fn events_snapshot(&self) -> Vec<SessionEvent> {
            self.events.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl SessionHost for ScriptedHost {
        async fn git_missing(&self, mode: GitDialogMode) -> RetryChoice {
            self.git_modes.lock().unwrap().push(mode);
            self.git_choices
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(RetryChoice::Abort)
        }

        async fn open_failed(&self) -> FailureAction {
            *self.failures.lock().unwrap() += 1;
            self.failure_actions
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(FailureAction::Cancel)
        }

        async fn session_event(&self, event: SessionEvent) {
            self.events.lock().unwrap().push(event);
        }

        async fn activated(&self, summary: SessionSummary) {
            self.activated.lock().unwrap().push(summary);
        }

        async fn quit_app(&self) {
            *self.quits.lock().unwrap() += 1;
        }

        async fn request_open_folder(&self) {
            *self.open_folder_requests.lock().unwrap() += 1;
        }
    }

    /// Factory with programmable gates and failures.
    #[derive(Debug, Default)]
    pub struct ScriptedFactory {
        pub gates: Mutex<std::collections::HashMap<PathBuf, Arc<Notify>>>,
        pub started: Mutex<Vec<PathBuf>>,
        pub cancelled: Mutex<Vec<PathBuf>>,
        pub failing: Mutex<Vec<PathBuf>>,
        pub git_missing: Mutex<Vec<PathBuf>>,
    }

    impl ScriptedFactory {
        pub fn gate(&self, root: &Path) -> Arc<Notify> {
            let gate = Arc::new(Notify::new());
            self.gates
                .lock()
                .unwrap()
                .insert(root.to_path_buf(), gate.clone());
            gate
        }

        pub fn fail(&self, root: &Path) {
            self.failing.lock().unwrap().push(root.to_path_buf());
        }

        pub fn missing_git(&self, root: &Path) {
            self.git_missing.lock().unwrap().push(root.to_path_buf());
        }

        pub fn started(&self) -> Vec<PathBuf> {
            self.started.lock().unwrap().clone()
        }

        pub fn cancelled(&self) -> Vec<PathBuf> {
            self.cancelled.lock().unwrap().clone()
        }

        fn take_missing_git(&self, root: &Path) -> bool {
            let mut missing = self.git_missing.lock().unwrap();
            if let Some(position) = missing.iter().position(|item| item == root) {
                missing.remove(position);
                return true;
            }
            false
        }
    }

    #[async_trait]
    impl SessionFactory for ScriptedFactory {
        async fn prepare(
            &self,
            root: &Path,
            cancel: &Cancellation,
        ) -> Result<Arc<Core>, PrepareError> {
            self.started.lock().unwrap().push(root.to_path_buf());
            let gate = self.gates.lock().unwrap().get(root).map(Arc::clone);
            if let Some(gate) = gate {
                gate.notified().await;
            }
            if cancel.is_cancelled() {
                self.cancelled.lock().unwrap().push(root.to_path_buf());
                return Err(PrepareError::Cancelled);
            }
            if self.take_missing_git(root) {
                return Err(PrepareError::GitUnavailable {
                    message: "git not found".into(),
                });
            }
            if self.failing.lock().unwrap().iter().any(|item| item == root) {
                return Err(PrepareError::Root {
                    message: "scripted failure".into(),
                });
            }
            Core::open(root)
                .await
                .map(Arc::new)
                .map_err(|error| PrepareError::Open { error })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{ScriptedFactory, ScriptedHost};
    use super::*;
    use crate::settings::DesktopSettings;

    fn store() -> (tempfile::TempDir, Arc<SettingsStore>) {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(SettingsStore::new(
            directory.path().join("settings.json"),
            DesktopSettings::default(),
        ));
        (directory, store)
    }

    fn repos() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("first");
        let second = directory.path().join("second");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        (directory, first, second)
    }

    fn new_manager(
        host: Arc<ScriptedHost>,
        factory: Arc<ScriptedFactory>,
    ) -> (Arc<DesktopSessionManager>, tempfile::TempDir) {
        let (directory, settings) = store();
        let manager = DesktopSessionManager::new(host, factory, settings);
        (manager, directory)
    }

    async fn wait_for_started(factory: &ScriptedFactory, count: usize) {
        for _ in 0..200 {
            if factory.started().len() >= count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("factory never started {count} job(s)");
    }

    #[tokio::test]
    async fn phases_follow_no_session_switching_ready_closing() {
        let (_repos, first, _second) = repos();
        let host = Arc::new(ScriptedHost::default());
        let factory = Arc::new(ScriptedFactory::default());
        let gate = factory.gate(&first);
        let (manager, _settings) = new_manager(host, factory.clone());
        assert_eq!(manager.phase(), SessionPhase::NoSession);

        let worker = tokio::spawn(manager.clone().run_worker());
        manager.request_switch(&first);
        assert_eq!(manager.phase(), SessionPhase::Switching);
        wait_for_started(&factory, 1).await;
        assert_eq!(manager.phase(), SessionPhase::Switching);

        gate.notify_one();
        manager.settled_session().await.unwrap();
        assert_eq!(manager.phase(), SessionPhase::Ready);

        manager.shutdown().await;
        assert_eq!(manager.phase(), SessionPhase::Closing);
        worker.await.unwrap();
    }

    #[tokio::test]
    async fn a_successful_switch_commits_and_reports_ready() {
        let (_repos, first, _second) = repos();
        let host = Arc::new(ScriptedHost::default());
        let factory = Arc::new(ScriptedFactory::default());
        let (manager, _settings) = new_manager(host.clone(), factory);
        let worker = tokio::spawn(manager.clone().run_worker());

        manager.request_switch(&first);
        let session = manager.settled_session().await.unwrap();
        assert_eq!(session.root(), first);
        assert_eq!(session.generation(), 1);
        assert_eq!(
            host.activated_roots(),
            vec![first.to_string_lossy().into_owned()]
        );
        assert_eq!(
            host.events_snapshot(),
            vec![SessionEvent {
                session_id: Some(1),
                state: "ready",
                root: Some(first.to_string_lossy().into_owned()),
            }]
        );

        let payload = manager.state();
        assert_eq!(payload.session_id, Some(1));
        assert_eq!(
            payload.root.as_deref(),
            Some(first.to_string_lossy().as_ref())
        );
        assert_eq!(payload.platform, Platform::current().js_name());

        manager.shutdown().await;
        worker.await.unwrap();
    }

    #[tokio::test]
    async fn rapid_requests_commit_only_the_last_root() {
        let (_repos, first, second) = repos();
        let host = Arc::new(ScriptedHost::default());
        let factory = Arc::new(ScriptedFactory::default());
        let gate = factory.gate(&first);
        let (manager, _settings) = new_manager(host.clone(), factory.clone());
        let worker = tokio::spawn(manager.clone().run_worker());

        manager.request_switch(&first);
        wait_for_started(&factory, 1).await;
        manager.request_switch(&second);
        gate.notify_one();

        let session = manager.settled_session().await.unwrap();
        assert_eq!(session.root(), second);
        assert_eq!(session.generation(), 2);
        assert_eq!(
            host.activated_roots(),
            vec![second.to_string_lossy().into_owned()],
            "the superseded first root must never commit"
        );
        assert!(factory.cancelled().contains(&first));

        manager.shutdown().await;
        worker.await.unwrap();
    }

    #[tokio::test]
    async fn a_failed_switch_keeps_the_previous_active_session() {
        let (_repos, first, second) = repos();
        let host = Arc::new(ScriptedHost::default());
        let factory = Arc::new(ScriptedFactory::default());
        let (manager, _settings) = new_manager(host.clone(), factory.clone());
        let worker = tokio::spawn(manager.clone().run_worker());

        manager.request_switch(&first);
        let active = manager.settled_session().await.unwrap();
        assert_eq!(active.generation(), 1);

        factory.fail(&second);
        host.push_failure(FailureAction::Cancel);
        manager.request_switch(&second);
        let still = manager.settled_session().await.unwrap();
        assert_eq!(still.generation(), 1);
        assert_eq!(still.root(), first);
        assert_eq!(*host.failures.lock().unwrap(), 1);
        assert_eq!(host.activated_roots().len(), 1);

        manager.shutdown().await;
        worker.await.unwrap();
    }

    #[tokio::test]
    async fn a_switch_cancels_and_announces_the_previous_session() {
        let (_repos, first, second) = repos();
        let host = Arc::new(ScriptedHost::default());
        let factory = Arc::new(ScriptedFactory::default());
        let (manager, _settings) = new_manager(host.clone(), factory);
        let worker = tokio::spawn(manager.clone().run_worker());

        manager.request_switch(&first);
        let first_session = manager.settled_session().await.unwrap();
        assert!(!first_session.is_cancelled());

        manager.request_switch(&second);
        manager.settled_session().await.unwrap();
        assert!(
            first_session.is_cancelled(),
            "the old session's git calls must be cancelled"
        );

        let events = host.events_snapshot();
        assert_eq!(events.len(), 3, "{events:?}");
        assert_eq!(events[0].state, "ready");
        assert_eq!(events[1].state, "closed");
        assert_eq!(events[1].session_id, Some(1));
        assert_eq!(events[2].state, "ready");
        assert_eq!(events[2].session_id, Some(2));

        manager.shutdown().await;
        worker.await.unwrap();
    }

    #[tokio::test]
    async fn opening_the_failure_dialog_can_request_another_folder() {
        let (_repos, first, _second) = repos();
        let host = Arc::new(ScriptedHost::default());
        let factory = Arc::new(ScriptedFactory::default());
        factory.fail(&first);
        let (manager, _settings) = new_manager(host.clone(), factory);
        let worker = tokio::spawn(manager.clone().run_worker());

        host.push_failure(FailureAction::OpenFolder);
        manager.request_switch(&first);
        assert!(manager.settled_session().await.is_none());
        assert_eq!(*host.open_folder_requests.lock().unwrap(), 1);

        manager.shutdown().await;
        worker.await.unwrap();
    }

    #[tokio::test]
    async fn startup_git_missing_offers_retry_then_quit() {
        let (_repos, first, _second) = repos();
        let host = Arc::new(ScriptedHost::default());
        let factory = Arc::new(ScriptedFactory::default());
        factory.missing_git(&first);
        let (manager, _settings) = new_manager(host.clone(), factory);

        host.push_git(RetryChoice::Retry);
        let worker = tokio::spawn(manager.clone().run_worker());
        manager.request_switch(&first);
        let session = manager.settled_session().await.unwrap();
        assert_eq!(session.root(), first);
        assert_eq!(
            *host.git_modes.lock().unwrap(),
            vec![GitDialogMode::Startup]
        );
        manager.shutdown().await;
        worker.await.unwrap();

        // Second manager: aborting the startup dialog quits the app.
        let host = Arc::new(ScriptedHost::default());
        let factory = Arc::new(ScriptedFactory::default());
        factory.missing_git(&first);
        let (manager, _settings) = new_manager(host.clone(), factory);
        host.push_git(RetryChoice::Abort);
        let worker = tokio::spawn(manager.clone().run_worker());
        manager.request_switch(&first);
        assert!(manager.settled_session().await.is_none());
        assert_eq!(*host.quits.lock().unwrap(), 1);
        manager.shutdown().await;
        worker.await.unwrap();
    }

    #[tokio::test]
    async fn a_switch_git_dialog_aborts_without_leaving_the_old_root() {
        let (_repos, first, second) = repos();
        let host = Arc::new(ScriptedHost::default());
        let factory = Arc::new(ScriptedFactory::default());
        let (manager, _settings) = new_manager(host.clone(), factory.clone());
        let worker = tokio::spawn(manager.clone().run_worker());

        manager.request_switch(&first);
        manager.settled_session().await.unwrap();

        factory.missing_git(&second);
        host.push_git(RetryChoice::Abort);
        manager.request_switch(&second);
        let session = manager.settled_session().await.unwrap();
        assert_eq!(session.generation(), 1);
        assert_eq!(*host.git_modes.lock().unwrap(), vec![GitDialogMode::Switch]);
        assert_eq!(*host.quits.lock().unwrap(), 0, "switch abort must not quit");

        manager.shutdown().await;
        worker.await.unwrap();
    }

    #[tokio::test]
    async fn shutdown_blocks_later_switches_and_closes_the_session() {
        let (_repos, first, second) = repos();
        let host = Arc::new(ScriptedHost::default());
        let factory = Arc::new(ScriptedFactory::default());
        let (manager, _settings) = new_manager(host.clone(), factory);
        let worker = tokio::spawn(manager.clone().run_worker());

        manager.request_switch(&first);
        let session = manager.settled_session().await.unwrap();
        manager.shutdown().await;

        assert!(session.is_cancelled());
        assert!(manager.state().session_id.is_none());
        let generation = manager.latest_generation();
        assert_eq!(manager.request_switch(&second), generation);
        assert!(manager.settled_session().await.is_none());
        let events = host.events_snapshot();
        assert_eq!(events.last().unwrap().state, "closed");
        assert_eq!(events.last().unwrap().session_id, Some(1));

        worker.await.unwrap();
    }

    #[tokio::test]
    async fn the_worker_never_commits_after_shutdown_started() {
        let (_repos, first, _second) = repos();
        let host = Arc::new(ScriptedHost::default());
        let factory = Arc::new(ScriptedFactory::default());
        let gate = factory.gate(&first);
        let (manager, _settings) = new_manager(host.clone(), factory);
        let worker = tokio::spawn(manager.clone().run_worker());

        manager.request_switch(&first);
        gate.notify_one();
        let session = manager.settled_session().await.unwrap();
        manager.shutdown().await;
        assert!(session.is_cancelled());
        assert!(host.activated_roots().len() == 1);
        worker.await.unwrap();
    }

    #[tokio::test]
    async fn shutdown_joins_a_job_cancelled_mid_prepare() {
        let (_repos, first, _second) = repos();
        let host = Arc::new(ScriptedHost::default());
        let factory = Arc::new(ScriptedFactory::default());
        let gate = factory.gate(&first);
        let (manager, _settings) = new_manager(host.clone(), factory.clone());
        let worker = tokio::spawn(manager.clone().run_worker());

        manager.request_switch(&first);
        wait_for_started(&factory, 1).await;

        // Quit while the prepare is still in flight. The cancelled job must end
        // quietly and the join must finish inside the 5 s shutdown budget.
        let closing = tokio::spawn({
            let manager = manager.clone();
            async move { manager.shutdown().await }
        });
        for _ in 0..200 {
            if manager.is_closing() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(manager.is_closing());
        gate.notify_one();
        tokio::time::timeout(Duration::from_secs(2), closing)
            .await
            .expect("shutdown must join the cancelled worker")
            .unwrap();
        worker.await.unwrap();

        assert_eq!(factory.cancelled(), vec![first.clone()]);
        assert_eq!(
            *host.failures.lock().unwrap(),
            0,
            "a cancelled job must not open a dialog"
        );
        assert!(
            host.git_modes.lock().unwrap().is_empty(),
            "a cancelled job is not a missing-git dialog"
        );
        assert_eq!(*host.quits.lock().unwrap(), 0);
        assert!(host.activated_roots().is_empty());
        assert_eq!(manager.phase(), SessionPhase::Closing);
        assert!(manager.state().session_id.is_none());
    }

    #[tokio::test]
    async fn a_cancelled_prepare_is_a_quiet_close_not_a_failure() {
        let (_repos, first, second) = repos();
        let host = Arc::new(ScriptedHost::default());
        let factory = Arc::new(ScriptedFactory::default());
        let gate = factory.gate(&first);
        let (manager, _settings) = new_manager(host.clone(), factory.clone());
        let worker = tokio::spawn(manager.clone().run_worker());

        manager.request_switch(&first);
        wait_for_started(&factory, 1).await;
        // A newer switch supersedes the running one; the gated job is released
        // only afterwards, so it observes the cancellation.
        assert_eq!(manager.request_switch(&second), 2);
        gate.notify_one();

        let session = manager.settled_session().await.unwrap();
        assert_eq!(session.generation(), 2);
        assert_eq!(session.root(), second);
        assert!(factory.cancelled().contains(&first));
        assert_eq!(
            *host.failures.lock().unwrap(),
            0,
            "superseding a job is not an error the user must dismiss"
        );
        assert!(host.git_modes.lock().unwrap().is_empty());
        assert_eq!(*host.quits.lock().unwrap(), 0);

        manager.shutdown().await;
        worker.await.unwrap();
    }

    #[test]
    fn relative_roots_are_resolved_against_the_working_directory() {
        let absolute = Path::new("/tmp/repo");
        assert_eq!(absolute_root(absolute), PathBuf::from("/tmp/repo"));
        let relative = absolute_root(Path::new("repo"));
        assert!(relative.is_absolute());
        assert!(relative.ends_with("repo"));
    }

    #[test]
    fn session_events_serialise_with_camel_case_fields() {
        let event = SessionEvent {
            session_id: Some(7),
            state: "ready",
            root: Some("/repo".into()),
        };
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            serde_json::json!({ "sessionId": 7, "state": "ready", "root": "/repo" })
        );
    }
}
