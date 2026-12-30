//! The provider thread (step-d.md Task 4): Codex's, Ollama's and Google's cards,
//! polled every five minutes while their switch is on, and Codex's saved logins
//! (R8). Google's poll runs `agy login --status` and `agy usage --json` when
//! `agy` is on `PATH`, and otherwise reads the file `seatswap statusline` left
//! (spec §7.9).
//!
//! The thread opens the store once at spawn ([`store::open_store`]) and keeps
//! it. A Codex round reads the live login and its usage, saves the live copy
//! separately, asks every other saved login with its own token, and keeps the
//! logins that expired on a failed renewal out of the requests until their
//! stored copy changes. Only Codex's stored copies and its live `auth.json` are
//! touched; no Claude login is read or written.
//!
//! The thread reads `accounts.json` at every round, so a switch, a Codex folder
//! or an Ollama URL counts without a restart. A provider is polled while its
//! card is on or while it is found by itself (R6): Codex when its `auth.json`
//! exists, Ollama when the `ollama` program is on `PATH` or a stored Ollama
//! subscription exists. A provider that is neither on nor found is never read
//! and never asked. Every change of the lists is one [`UiEvent::Providers`] for
//! the main thread, Codex first; the card list holds only the cards that are on,
//! and the Codex login list is empty while the Codex card is off.

use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Serialize;

use seatswap_core::api::{Api, Usage};
use seatswap_core::history::{AccountRef, Event, HistoryDir, Hosts, Range, Recorder, Source};
use seatswap_core::paths::{self, AgyPaths, AppPaths, CodexPaths, PathsError};
use seatswap_core::providers::google::{Agy, AgyCliPoll, AgyLink};
use seatswap_core::providers::readings::Readings;
use seatswap_core::providers::{self, Credits, ProviderReading, CODEX_ORG, GOOGLE_ORG, OLLAMA_ORG};
use seatswap_core::store::{self, ProviderSubscription, Settings, Store, TrayProvider};
use seatswap_core::types::CodexLogin;

use crate::ops;

use super::worker::{PrintedWarnings, UiEvent};
use super::ReportedErrors;

/// The provider cards are polled every five minutes (step-d.md Task 4).
pub(crate) const PROVIDER_POLL_SECS: u64 = 300;

/// An open pop-up polls a provider only when its last attempt is older than
/// this.
const PROVIDER_OPEN_SECS: i64 = 60;

/// An expired answer always carries its message and the copy it failed from
/// (the only constructor is [`CodexAnswer::failed`]); an answer without them is
/// a stated error, never a default. Such a login is asked again next round
/// rather than remembered wrongly as expired.
const EXPIRED_WITHOUT_MESSAGE: &str =
    "a saved Codex login was marked expired without a message; it is asked again at the next round";
const EXPIRED_WITHOUT_COPY: &str =
    "a saved Codex login was marked expired without the copy it failed from; it is asked again at the next round";

/// One provider card as the panel shows it. Only a card that is switched on is
/// in the snapshot; a missing value stays `None`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProviderView {
    pub provider: String,
    pub title: String,
    pub account: Option<AccountRef>,
    pub abbr: String,
    pub label: String,
    pub color: String,
    pub plan: Option<String>,
    pub usage: Option<Usage>,
    pub credits: Option<Credits>,
    pub spend_24h: Option<f64>,
    pub spend_24h_error: Option<String>,
    pub fetched_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
    /// The last poll of this provider found it not running (Ollama's
    /// connection was refused): the card keeps its numbers and says so in a
    /// quiet line, with no error banner (R6).
    pub not_running: bool,
    /// The signed-in account, when the reading names it (Google's email).
    pub email: Option<String>,
    /// What the reading says besides its rows, one quiet line each.
    pub notes: Vec<String>,
    /// The card offers Connect: `agy` is installed and its status line is not
    /// set yet (spec §7.9).
    pub can_connect: bool,
}

/// One saved Codex login as the pop-up lists it (R8): the subscription's look
/// and plan, the last reading's usage, and whether the login is the live one.
/// `state` is `"ok"`, `"expired"` after a failed renewal, or `"error"` for any
/// other failed reading; `message` says why and is `None` when ok.
/// `removeNote` is the sentence Settings shows in place of Remove on the live
/// row; it comes from [`providers::codex::LIVE_LOGIN_REMOVE`] so the page does
/// not keep a second copy of it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CodexLoginView {
    pub account: AccountRef,
    pub abbr: String,
    pub label: String,
    pub color: String,
    pub plan: Option<String>,
    pub live: bool,
    pub usage: Option<Usage>,
    pub fetched_at: Option<DateTime<Utc>>,
    pub state: CodexLoginState,
    pub message: Option<String>,
    pub remove_note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum CodexLoginState {
    Ok,
    Expired,
    Error,
}

/// One non-Claude provider's latest tray gauge state (Google, Codex, or
/// Ollama), published even while its pop-up card switch is off.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrayProviderView {
    pub provider: TrayProvider,
    pub found: bool,
    pub abbr: String,
    pub label: String,
    pub account_color: Option<String>,
    pub usage: Option<Usage>,
    pub credits: Option<Credits>,
    pub not_running: bool,
    pub can_connect: bool,
    pub error: Option<String>,
}

/// The three lists the provider thread hands to the UI in one event: the cards
/// that are on, the saved Codex logins (R8), and the non-Claude tray provider
/// views (Google, Codex, Ollama).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProviderLists {
    pub cards: Vec<ProviderView>,
    pub codex_logins: Vec<CodexLoginView>,
    pub tray_providers: Vec<TrayProviderView>,
}

/// The provider one card reads, in the list's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Provider {
    Codex,
    Ollama,
    Google,
}

impl Provider {
    const ALL: [Provider; 3] = [Provider::Codex, Provider::Ollama, Provider::Google];

    fn name(self) -> &'static str {
        match self {
            Provider::Codex => CODEX_ORG,
            Provider::Ollama => OLLAMA_ORG,
            Provider::Google => GOOGLE_ORG,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Provider::Codex => "OpenAI (Codex)",
            Provider::Ollama => "Ollama",
            Provider::Google => "Google (Antigravity)",
        }
    }

    fn default_identity(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Provider::Google => ("GO", "Google", "#0d9488"),
            Provider::Codex => ("OA", "OpenAI", "#db2777"),
            Provider::Ollama => ("OL", "Ollama", "#ea580c"),
        }
    }

    fn is_on(self, settings: &Settings) -> bool {
        match self {
            Provider::Codex => settings.codex_card,
            Provider::Ollama => settings.ollama_card,
            Provider::Google => settings.google_card,
        }
    }

    fn tray_provider(self) -> TrayProvider {
        match self {
            Provider::Codex => TrayProvider::Codex,
            Provider::Ollama => TrayProvider::Ollama,
            Provider::Google => TrayProvider::Google,
        }
    }

    fn tray_enabled(self, settings: &Settings) -> bool {
        let target = self.tray_provider();
        settings
            .tray_gauges
            .iter()
            .any(|gauge| gauge.provider == target && gauge.enabled)
    }

    /// Whether this provider's own setting changed between two saves.
    fn setting_changed(self, before: &Settings, after: &Settings) -> bool {
        match self {
            Provider::Codex => before.codex_home != after.codex_home,
            Provider::Ollama => before.ollama_url != after.ollama_url,
            Provider::Google => false,
        }
    }
}

/// The commands the window, the settings save and a Codex action send to the
/// provider thread.
enum ProvidersCommand {
    /// The pop-up opened.
    Opened,
    /// A settings save wrote `accounts.json`.
    SettingsSaved,
    /// A provider's own files changed (a Codex login was switched or
    /// forgotten, `agy` was connected): poll that provider now.
    Changed(Provider),
    Stop,
}

/// What the commands share with the thread.
#[derive(Clone)]
pub(crate) struct ProvidersClient {
    commands: Sender<ProvidersCommand>,
}

impl ProvidersClient {
    /// The pop-up opened: poll a card whose last attempt is older than a
    /// minute.
    pub(crate) fn opened(&self) -> Result<(), String> {
        super::send_to_worker(self.commands.send(ProvidersCommand::Opened))
    }

    /// A settings save: poll a card that was just switched on or whose folder
    /// or URL changed, and drop the view of one that was switched off.
    pub(crate) fn settings_saved(&self) -> Result<(), String> {
        super::send_to_worker(self.commands.send(ProvidersCommand::SettingsSaved))
    }

    /// A provider's own files changed: ask the thread to poll it at once, as a
    /// settings save pokes it.
    pub(crate) fn changed(&self, provider: Provider) -> Result<(), String> {
        super::send_to_worker(self.commands.send(ProvidersCommand::Changed(provider)))
    }
}

/// The handle the tray keeps. Dropping it stops and joins the thread.
pub(crate) struct ProvidersHandle {
    client: ProvidersClient,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ProvidersHandle {
    pub(crate) fn client(&self) -> ProvidersClient {
        self.client.clone()
    }

    pub(crate) fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.client.commands.send(ProvidersCommand::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ProvidersHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The way to find Codex's folder. Only [`spawn`] passes
/// [`CodexPaths::resolve`]; a test passes a folder in its tempdir.
pub(crate) type CodexPathsLookup =
    Box<dyn Fn(Option<&Path>) -> Result<CodexPaths, PathsError> + Send>;

/// The Google card's line while `agy` is installed but sends seatswap nothing.
const AGY_NOT_CONNECTED: &str = "agy is installed but does not send its usage to seatswap yet.";

/// The Google card's line once `agy` is connected and before its first reading.
const AGY_CONNECTED: &str =
    "agy is connected. Its usage arrives while agy runs; restart agy sessions that were open before.";

/// Where `agy` is on this machine and the console program its status line runs.
/// The provider thread and the Connect action both use it; tests build an
/// [`Agy`] in their tempdir.
pub(crate) fn real_agy() -> Result<Agy, String> {
    let paths = AgyPaths::resolve().map_err(|error| error.to_string())?;
    let running = super::autostart::running_program()?;
    let program = super::autostart::console_program(&running).map_err(|error| error.to_string())?;
    Ok(Agy { paths, program })
}

/// The way the thread opens the store (R8): [`store::open_store`] in the app;
/// a test answers with its own `Store` and can fail an open to show the retry.
pub(crate) type StoreOpener = Box<dyn Fn() -> Result<Store, String> + Send>;

/// The way to read the settings now. The app loads `accounts.json`; a test
/// answers with its own. The settings the request used are passed in, so the
/// app can ignore them and a test can answer "the same".
pub(crate) type SettingsLookup = Box<dyn Fn(&Settings) -> Result<Settings, String> + Send>;

/// The way the runtime reports a history write failure: in the app this is
/// [`ReportedErrors::report`] (a notification and one line on stderr, once per
/// text); a test counts the calls instead.
pub(crate) type ReportError = Box<dyn Fn(&str) + Send>;

/// Start the provider thread. It is always started, whatever the two switches
/// say; the thread reads the settings again at every round.
pub(crate) fn spawn(
    app: AppPaths,
    history: Result<HistoryDir, String>,
    api: Api,
    ui: Sender<UiEvent>,
    reported_errors: Arc<ReportedErrors>,
    printed_warnings: Arc<Mutex<PrintedWarnings>>,
) -> Result<ProvidersHandle, String> {
    let (commands, received) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    // The one read of `PATH` for this run: a found Ollama program is decided
    // from this value at every round (R6).
    let path_var = std::env::var_os("PATH");
    let thread = thread::Builder::new()
        .name("seatswap-providers".to_string())
        .spawn(move || {
            run(
                app,
                history,
                api,
                ui,
                thread_stop,
                received,
                reported_errors,
                printed_warnings,
                path_var,
            )
        })
        .map_err(|error| format!("cannot start the provider thread: {error}"))?;
    Ok(ProvidersHandle {
        client: ProvidersClient { commands },
        stop,
        thread: Some(thread),
    })
}

#[allow(clippy::too_many_arguments)]
fn run(
    app: AppPaths,
    history: Result<HistoryDir, String>,
    api: Api,
    ui: Sender<UiEvent>,
    stop: Arc<AtomicBool>,
    commands: Receiver<ProvidersCommand>,
    reported_errors: Arc<ReportedErrors>,
    printed_warnings: Arc<Mutex<PrintedWarnings>>,
    path_var: Option<OsString>,
) {
    let app_for_lookup = app.clone();
    // The one store this thread keeps (R8). It opens on the first Codex round;
    // an open that failed is tried again at every round, and its error is the
    // OpenAI card's error until an open succeeds, never a silent "no logins".
    let store_app = app.clone();
    let store_reporter = Arc::clone(&reported_errors);
    let store_opener: StoreOpener = Box::new(move || match store::open_store(store_app.clone()) {
        Ok((store, warning)) => {
            if let Some(warning) = warning {
                store_reporter.report(&warning);
            }
            Ok(store)
        }
        Err(error) => Err(error.to_string()),
    });
    let mut runtime = ProvidersRuntime::new(
        history,
        api,
        Some(ui),
        app.clone(),
        path_var,
        store_opener,
        Box::new(CodexPaths::resolve),
        real_agy(),
        Box::new(move |_| {
            store::load_accounts(&app_for_lookup)
                .map(|file| file.settings)
                .map_err(|error| error.to_string())
        }),
        Box::new(move |text: &str| reported_errors.report(text)),
        printed_warnings,
    );
    // The first round is at the start, before the first five minutes passed.
    let mut next = Instant::now();
    loop {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let wait = next.saturating_duration_since(Instant::now());
        match commands.recv_timeout(wait) {
            Ok(ProvidersCommand::Opened) => {
                if let Some(settings) = settings_of(&app, &mut runtime) {
                    runtime.opened(&settings, Utc::now());
                }
            }
            Ok(ProvidersCommand::SettingsSaved) => {
                if let Some(settings) = settings_of(&app, &mut runtime) {
                    runtime.settings_saved(&settings, Utc::now());
                }
            }
            Ok(ProvidersCommand::Changed(provider)) => {
                if let Some(settings) = settings_of(&app, &mut runtime) {
                    runtime.changed(provider, &settings, Utc::now());
                }
            }
            Ok(ProvidersCommand::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                if let Some(settings) = settings_of(&app, &mut runtime) {
                    runtime.poll_round(&settings, Utc::now());
                }
                next = Instant::now() + Duration::from_secs(PROVIDER_POLL_SECS);
            }
        }
    }
}

/// The settings, or `None` after reporting why they could not be read: a
/// failed load is reported once per distinct text, like a history error.
fn settings_of(app: &AppPaths, runtime: &mut ProvidersRuntime) -> Option<Settings> {
    match store::load_accounts(app) {
        Ok(file) => Some(file.settings),
        Err(error) => {
            runtime.report_error(&error.to_string());
            None
        }
    }
}

/// One run over the two cards. Tests drive it directly with settings and a
/// fixed time, so no test waits for the thread's timer.
pub(crate) struct ProvidersRuntime {
    api: Api,
    ui: Option<Sender<UiEvent>>,
    /// The app paths; the subscription list and its prices live in
    /// `accounts.json` there.
    app: AppPaths,
    /// The `PATH` value `spawn` read once, or `None` when there is none: a
    /// found Ollama program is decided from it (R6). A test passes its own
    /// fake value.
    path_var: Option<OsString>,
    /// The store the Codex round reads and saves in; none until an open
    /// succeeds. An open that failed is tried again at every round, and its
    /// error is the OpenAI card's error until then.
    store: Option<Store>,
    /// The one way the thread opens its store.
    store_opener: StoreOpener,
    codex_paths: CodexPathsLookup,
    /// Where `agy` is and the program its status line runs, or why that is
    /// unknown: the Google card before its first reading (spec §7.9).
    agy: Result<Agy, String>,
    /// The way the current settings are read once a request has ended.
    settings_lookup: SettingsLookup,
    /// The recorder, or the sentence that says why there is none.
    recorder: Result<Recorder, String>,
    /// The way a history write failure is reported. The app passes the one
    /// reporter, which prints and notifies once per text for the whole run.
    report: ReportError,
    /// The app's one list of printed history warnings, shared with the engine:
    /// the recorder's warnings (a torn line, an Ollama hour that came back
    /// smaller) are printed through it once per text.
    printed_warnings: Arc<Mutex<PrintedWarnings>>,
    /// The settings of the last round or save; the save compares against it.
    settings: Option<Settings>,
    codex: Option<ProviderView>,
    ollama: Option<ProviderView>,
    google: Option<ProviderView>,
    /// The saved Codex logins the pop-up or Codex tray gauge lists.
    codex_logins: Vec<CodexLoginView>,
    /// The last live Codex account seen in `auth.json`, used to match its
    /// subscription for the tray gauge even when `codex_logins` is empty.
    codex_live_account: Option<AccountRef>,
    /// A saved login whose renewal failed, with the stored copy it failed from:
    /// that copy is not asked again until it changes ([`CodexLogin::same_tokens`]).
    codex_failed: Vec<FailedCodex>,
    codex_tried: Option<DateTime<Utc>>,
    ollama_tried: Option<DateTime<Utc>>,
    google_tried: Option<DateTime<Utc>>,
    /// The time of the Google reading this run recorded last: a file is read
    /// many times and recorded once.
    google_recorded: Option<DateTime<Utc>>,
    /// Whether the last Ollama poll of this run was `NotRunning`: the change
    /// from running to not running is reported once (R6).
    ollama_not_running: bool,
    /// Whether a round has already established the live login it compares
    /// against; at the app's first round it comes from the history (R8).
    live_seen: bool,
    /// The live Codex login the last round saw, for the `providerSwitch` a
    /// change outside seatswap writes (spec §5).
    last_live: Option<AccountRef>,
    /// The lists the UI received last; a send happens only when they change.
    published: (
        Vec<ProviderView>,
        Vec<CodexLoginView>,
        Vec<TrayProviderView>,
    ),
    /// The last reading of every Codex and Ollama login this run read, card on
    /// or off: what `provider-readings.json` holds for `status --limits`.
    readings: Readings,
    /// What the file was last written with; it is written only on a change.
    readings_written: Readings,
}

/// One saved login whose renewal failed: the account, the stored copy that
/// failed, and the error's text. A new stored copy is asked again.
#[derive(Debug, Clone, PartialEq)]
struct FailedCodex {
    account: AccountRef,
    copy: CodexLogin,
    message: String,
}

/// One Codex round's work before the settings are read again: the live login's
/// answer for the card, every other saved login's answer, and whether the list
/// of saved logins could be read at all.
struct CodexRound {
    card: CodexCard,
    /// The account `live_account` read from `auth.json`, when there is one: the
    /// card and the saved logins no longer depend on the copy being saved.
    live: Option<AccountRef>,
    answers: Vec<CodexAnswer>,
    /// The saved logins could not be read: the pop-up keeps the ones it had.
    keep_logins: bool,
    /// Why `sync_live` could not save this round's live login, shown on the live
    /// row and reported once.
    save_error: Option<String>,
    /// The live login whose stored copy the save created or replaced, for the
    /// subscription it must get at once.
    saved_live: Option<AccountRef>,
}

impl CodexRound {
    /// A round that read nothing: `text` is the card's error and the pop-up
    /// keeps the list it had, never a silent "no logins".
    fn unreadable(text: String) -> CodexRound {
        CodexRound {
            card: CodexCard::Failed(text),
            live: None,
            answers: Vec::new(),
            keep_logins: true,
            save_error: None,
            saved_live: None,
        }
    }
}

/// The live Codex login's answer, as the card shows it.
enum CodexCard {
    Reading(Box<ProviderReading>),
    Failed(String),
}

/// One saved Codex login's answer in a round, before it is recorded or shown.
struct CodexAnswer {
    account: AccountRef,
    state: CodexLoginState,
    message: Option<String>,
    /// The reading's usage; a failed answer keeps its last one from the rows.
    usage: Option<Usage>,
    /// When this login's usage was read; `None` on a failed answer so the row
    /// keeps its previous timestamp.
    fetched_at: Option<DateTime<Utc>>,
    /// The reading to record and to make a subscription for, when the answer
    /// is a successful one.
    reading: Option<ProviderReading>,
    /// The stored copy a failed renewal is remembered from.
    copy: Option<CodexLogin>,
    /// Whether this is the login `sync_live` saw in `auth.json`.
    live: bool,
}

impl CodexAnswer {
    fn failed(
        account: AccountRef,
        state: CodexLoginState,
        message: String,
        copy: Option<CodexLogin>,
    ) -> CodexAnswer {
        CodexAnswer {
            account,
            state,
            message: Some(message),
            usage: None,
            fetched_at: None,
            reading: None,
            copy,
            live: false,
        }
    }
}

impl ProvidersRuntime {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        history: Result<HistoryDir, String>,
        api: Api,
        ui: Option<Sender<UiEvent>>,
        app: AppPaths,
        path_var: Option<OsString>,
        store_opener: StoreOpener,
        codex_paths: CodexPathsLookup,
        agy: Result<Agy, String>,
        settings_lookup: SettingsLookup,
        report: ReportError,
        printed_warnings: Arc<Mutex<PrintedWarnings>>,
    ) -> ProvidersRuntime {
        ProvidersRuntime {
            agy,
            api,
            ui,
            app,
            path_var,
            store: None,
            store_opener,
            codex_paths,
            settings_lookup,
            recorder: history.map(Recorder::new),
            report,
            printed_warnings,
            settings: None,
            codex: None,
            ollama: None,
            google: None,
            codex_logins: Vec::new(),
            codex_live_account: None,
            codex_failed: Vec::new(),
            codex_tried: None,
            ollama_tried: None,
            google_tried: None,
            google_recorded: None,
            ollama_not_running: false,
            live_seen: false,
            last_live: None,
            published: (Vec::new(), Vec::new(), Vec::new()),
            readings: Readings::default(),
            readings_written: Readings::default(),
        }
    }

    /// The cards that are switched on, Codex first; Google's only once there is
    /// an account or `agy` is installed. Strictly filtered by each provider's
    /// `*Card` setting so pop-up cards stay unchanged when a provider is only
    /// active in the toolbar tray.
    pub(crate) fn views(&self) -> Vec<ProviderView> {
        let Some(settings) = self.settings.as_ref() else {
            return Vec::new();
        };
        [
            (Provider::Codex, &self.codex),
            (Provider::Ollama, &self.ollama),
            (Provider::Google, &self.google),
        ]
        .into_iter()
        .filter(|(provider, _)| provider.is_on(settings))
        .filter_map(|(_, view)| view.clone())
        .collect()
    }

    fn wants_codex_logins(&mut self, settings: &Settings) -> bool {
        settings.codex_card
            || (Provider::Codex.tray_enabled(settings) && self.found(Provider::Codex, settings))
    }

    fn active_for_ui(&mut self, provider: Provider, settings: &Settings) -> bool {
        provider.is_on(settings)
            || (provider.tray_enabled(settings) && self.found(provider, settings))
    }

    fn view_mut(&mut self, provider: Provider) -> &mut Option<ProviderView> {
        match provider {
            Provider::Codex => &mut self.codex,
            Provider::Ollama => &mut self.ollama,
            Provider::Google => &mut self.google,
        }
    }

    fn tried_mut(&mut self, provider: Provider) -> &mut Option<DateTime<Utc>> {
        match provider {
            Provider::Codex => &mut self.codex_tried,
            Provider::Ollama => &mut self.ollama_tried,
            Provider::Google => &mut self.google_tried,
        }
    }

    /// The saved Codex logins the snapshot carries; empty while the card is off.
    #[cfg(test)]
    pub(crate) fn codex_logins(&self) -> Vec<CodexLoginView> {
        self.codex_logins.clone()
    }

    /// The start and every five minutes: every card that is switched on, and
    /// every provider found by itself even while its card is off (spec R6).
    pub(crate) fn poll_round(
        &mut self,
        settings: &Settings,
        now: DateTime<Utc>,
    ) -> Vec<ProviderView> {
        let previous = self.settings.replace(settings.clone());
        self.settle(settings, previous.as_ref());
        let mut due = Vec::new();
        for provider in Provider::ALL {
            if provider.is_on(settings) || self.found(provider, settings) {
                due.push(provider);
            }
        }
        self.poll(&due, settings, now);
        self.publish();
        self.views()
    }

    /// The pop-up opened: a card or enabled+found tray provider whose last
    /// attempt is older than a minute.
    pub(crate) fn opened(&mut self, settings: &Settings, now: DateTime<Utc>) -> Vec<ProviderView> {
        let previous = self.settings.replace(settings.clone());
        let changed = self.settle(settings, previous.as_ref());
        let mut due = Vec::new();
        for provider in Provider::ALL {
            if !self.active_for_ui(provider, settings) {
                continue;
            }
            if changed.contains(&provider) {
                due.push(provider);
                continue;
            }
            let tried = *self.tried_mut(provider);
            let older = tried.is_none_or(|tried| {
                now.signed_duration_since(tried) > chrono::Duration::seconds(PROVIDER_OPEN_SECS)
            });
            if older {
                due.push(provider);
            }
        }
        self.poll(&due, settings, now);
        self.publish();
        self.views()
    }

    /// A settings save: poll a card or enabled+found tray gauge that was just
    /// switched on or whose folder or URL changed; a card that was switched off
    /// leaves `views()` at once while keeping its internal tray state while
    /// still found.
    pub(crate) fn settings_saved(
        &mut self,
        settings: &Settings,
        now: DateTime<Utc>,
    ) -> Vec<ProviderView> {
        let previous = self.settings.replace(settings.clone());
        let changed = self.settle(settings, previous.as_ref());
        let mut due = Vec::new();
        for provider in Provider::ALL {
            if !self.active_for_ui(provider, settings) {
                continue;
            }
            let was_on = previous
                .as_ref()
                .is_some_and(|previous| provider.is_on(previous));
            let was_tray_on = previous
                .as_ref()
                .is_some_and(|previous| provider.tray_enabled(previous));
            let turned_on = (provider.is_on(settings) && !was_on)
                || (provider.tray_enabled(settings) && !was_tray_on);
            if turned_on || changed.contains(&provider) || self.tried_mut(provider).is_none() {
                due.push(provider);
            }
        }
        self.poll(&due, settings, now);
        self.publish();
        self.views()
    }

    /// A provider's own files changed (a Codex login was switched or forgotten,
    /// `agy` was connected): poll it at once, the way a settings save pokes the
    /// thread, so the card follows before the next five-minute round.
    pub(crate) fn changed(
        &mut self,
        provider: Provider,
        settings: &Settings,
        now: DateTime<Utc>,
    ) -> Vec<ProviderView> {
        let previous = self.settings.replace(settings.clone());
        self.settle(settings, previous.as_ref());
        let mut due = Vec::new();
        if provider.is_on(settings) || self.found(provider, settings) {
            due.push(provider);
        }
        self.poll(&due, settings, now);
        self.publish();
        self.views()
    }

    /// Drop internal state of a provider whose folder or URL changed since
    /// `previous`, or that is neither switched on nor found. A provider whose
    /// card is off keeps its internal reading while it remains found so its
    /// toolbar gauge stays current. Returns the providers whose folder or URL
    /// changed.
    fn settle(&mut self, settings: &Settings, previous: Option<&Settings>) -> Vec<Provider> {
        let mut changed = Vec::new();
        for provider in Provider::ALL {
            let moved =
                previous.is_some_and(|previous| provider.setting_changed(previous, settings));
            let still_found = self.found(provider, settings);
            if moved {
                *self.view_mut(provider) = None;
                *self.tried_mut(provider) = None;
                if provider == Provider::Codex {
                    self.codex_logins.clear();
                    self.codex_live_account = None;
                }
                // The new server has its own running state: a not-running one
                // at the new URL is a new change and is reported (R6).
                if provider == Provider::Ollama {
                    self.ollama_not_running = false;
                }
                changed.push(provider);
            } else if !provider.is_on(settings) && !still_found {
                *self.view_mut(provider) = None;
                *self.tried_mut(provider) = None;
                if provider == Provider::Ollama {
                    self.ollama_not_running = false;
                }
                if provider == Provider::Codex {
                    self.codex_logins.clear();
                    self.codex_live_account = None;
                }
            } else if provider == Provider::Codex && !self.wants_codex_logins(settings) {
                self.codex_logins.clear();
            }
        }
        changed
    }

    fn poll(&mut self, due: &[Provider], settings: &Settings, now: DateTime<Utc>) {
        for provider in due {
            match provider {
                Provider::Codex => self.poll_codex(settings, now),
                Provider::Ollama => self.poll_ollama(settings, now),
                Provider::Google => self.poll_google(settings, now),
            }
        }
    }

    /// One Google round (spec §7.9): when `agy` is on `PATH`, polls
    /// `agy login --status` and `agy usage --json` directly, persisting the
    /// fresh buckets to `<data>/google.json` and recording a `Source::Poll`
    /// sample; otherwise reads the passive file `seatswap statusline` left.
    fn poll_google(&mut self, settings: &Settings, now: DateTime<Utc>) {
        if let Some(agy_bin) = self.agy_on_path() {
            let subs = self.subscriptions(Provider::Google);
            let fallback =
                (subs.len() == 1).then(|| (subs[0].account.acc.clone(), subs[0].plan.clone()));
            let cli_result = providers::google::poll_cli(
                &agy_bin,
                &self.app,
                fallback
                    .as_ref()
                    .map(|(acc, plan)| (acc.as_str(), plan.as_deref())),
                now,
            );
            self.google_tried = Some(now);
            let Some(current) = self.settings_after_request(settings) else {
                return;
            };
            if !self.keeps(Provider::Google, settings, &current) {
                return;
            }
            let on = current.google_card;
            match cli_result {
                Ok(AgyCliPoll::Updated(found)) => {
                    let found = *found;
                    self.google_recorded = Some(found.at);
                    self.record(&found.recorded, found.at, Source::Poll, on);
                    self.ensure_subscription(
                        &found.recorded.account,
                        found.recorded.plan.as_deref(),
                        found.at,
                        on,
                    );
                    let email = found.reading.email.clone();
                    let mut view = success(Provider::Google, found.reading, found.at);
                    view.email = email;
                    view.notes = found.notes;
                    self.google = Some(view);
                }
                Ok(AgyCliPoll::SignedOut) => {
                    self.google = match providers::google::read(&self.app, now) {
                        Ok(Some(found)) => {
                            let email = found.reading.email.clone();
                            let mut view = success(Provider::Google, found.reading, found.at);
                            view.email = email;
                            view.notes = found.notes;
                            view.notes.push("agy is not signed in.".to_string());
                            Some(view)
                        }
                        _ => {
                            let mut view = last_numbers(Provider::Google, None);
                            view.notes = vec!["agy is not signed in.".to_string()];
                            Some(view)
                        }
                    };
                }
                Ok(AgyCliPoll::NoQuotaBuckets) => {
                    self.google = match providers::google::read(&self.app, now) {
                        Ok(Some(found)) => {
                            let email = found.reading.email.clone();
                            let mut view = success(Provider::Google, found.reading, found.at);
                            view.email = email;
                            view.notes = found.notes;
                            view.notes.push(
                                "agy reported no 5h or weekly quota buckets for this account."
                                    .to_string(),
                            );
                            Some(view)
                        }
                        _ => {
                            let mut view = last_numbers(Provider::Google, None);
                            view.notes = vec![
                                "agy reported no 5h or weekly quota buckets for this account."
                                    .to_string(),
                            ];
                            Some(view)
                        }
                    };
                }
                Err(error) => {
                    let text = error.to_string();
                    if !on {
                        self.report_provider_error(false, &text);
                    }
                    let stored = providers::google::read(&self.app, now).ok().flatten();
                    let prev = self.google.take().or_else(|| {
                        stored.map(|found| {
                            let email = found.reading.email.clone();
                            let mut view = success(Provider::Google, found.reading, found.at);
                            view.email = email;
                            view.notes = found.notes;
                            view
                        })
                    });
                    self.google = Some(failure(Provider::Google, prev.as_ref(), text));
                }
            }
            return;
        }

        self.google_tried = Some(now);
        let on = settings.google_card;
        self.google = match providers::google::read(&self.app, now) {
            Ok(Some(found)) => {
                let recorded = &found.recorded;
                if self.google_recorded != Some(found.at) {
                    self.google_recorded = Some(found.at);
                    self.record(recorded, found.at, Source::Statusline, on);
                    let plan = recorded.plan.as_deref();
                    self.ensure_subscription(&recorded.account, plan, found.at, on);
                }
                let email = found.reading.email.clone();
                let mut view = success(Provider::Google, found.reading, found.at);
                view.email = email;
                view.notes = found.notes;
                Some(view)
            }
            Ok(None) => self.agy_view(),
            Err(error) => {
                let text = error.to_string();
                if !on {
                    self.report_provider_error(false, &text);
                }
                Some(failure(Provider::Google, self.google.as_ref(), text))
            }
        };
    }

    /// The Google card before its first reading: none while `agy` is not
    /// installed; otherwise a card that says how `agy` stands and offers
    /// Connect while its status line is not set.
    fn agy_view(&self) -> Option<ProviderView> {
        let link = match &self.agy {
            Ok(agy) => providers::google::agy_link(agy).map_err(|error| error.to_string()),
            Err(text) => Err(text.clone()),
        };
        let (note, can_connect) = match link {
            Ok(AgyLink::NotInstalled) => return None,
            Ok(AgyLink::NotConnected) => (AGY_NOT_CONNECTED.to_string(), true),
            Ok(AgyLink::Connected) => (AGY_CONNECTED.to_string(), false),
            Ok(AgyLink::Other(command)) => (
                format!(
                    "agy's status line runs {command}, and no reading has come from it yet. \
                     seatswap gets agy's usage only when that command is seatswap statusline."
                ),
                false,
            ),
            Err(error) => return Some(failure(Provider::Google, None, error)),
        };
        let mut view = last_numbers(Provider::Google, None);
        view.notes = vec![note];
        view.can_connect = can_connect;
        Some(view)
    }

    /// The settings as they are after a request ended, or `None` after
    /// reporting a setting read that failed: a save that switches a card off or
    /// moves it is a queued command, so the request has ended before that save
    /// ran.
    fn settings_after_request(&mut self, used: &Settings) -> Option<Settings> {
        match (self.settings_lookup)(used) {
            Ok(current) => Some(current),
            Err(text) => {
                self.report_error(&text);
                None
            }
        }
    }

    /// Whether a provider is still read after the request: it is on, or it is
    /// found by itself, and it has not moved. A card that is on is still shown.
    /// A card that is off but whose provider is found is still recorded; it has
    /// no view (spec R6).
    fn keeps(&mut self, provider: Provider, used: &Settings, current: &Settings) -> bool {
        if provider.setting_changed(used, current) {
            return false;
        }
        provider.is_on(current) || self.found(provider, current)
    }

    /// One Ollama round: the balance and the 24 h usage, then the same checks
    /// every provider answer gets before it is recorded or shown.
    fn poll_ollama(&mut self, settings: &Settings, now: DateTime<Utc>) {
        let result = providers::ollama::read(&settings.ollama_url, &self.api);
        self.ollama_tried = Some(now);
        let Some(current) = self.settings_after_request(settings) else {
            return;
        };
        let on = current.ollama_card;
        let keep = self.keeps(Provider::Ollama, settings, &current);
        if !keep {
            return;
        }
        let view = match result {
            Ok(reading) => {
                self.ollama_not_running = false;
                self.readings.read(&reading, now);
                self.record(&reading, now, Source::Poll, on);
                self.ensure_subscription(&reading.account, reading.plan.as_deref(), now, on);
                Some(success(Provider::Ollama, reading, now))
            }
            Err(error) => {
                let text = error.to_string();
                if matches!(&error, providers::ProviderError::NotRunning { .. }) {
                    // A provider that is not running is reported once per
                    // change from running to not running; no reading is
                    // recorded, and the next answering poll resumes (R6).
                    let changed = !self.ollama_not_running;
                    self.ollama_not_running = true;
                    if changed {
                        self.report_provider_error(on, &text);
                    }
                    Some(not_running(Provider::Ollama, self.ollama.as_ref()))
                } else {
                    self.ollama_not_running = false;
                    if !on {
                        // The card is off, so there is no view to show the error
                        // and the user never switched it on: it is printed on
                        // stderr once, not sent as a notification (R6 review).
                        self.report_provider_error(false, &text);
                    }
                    Some(failure(Provider::Ollama, self.ollama.as_ref(), text))
                }
            }
        };
        self.ollama = view;
    }

    /// One Codex round (R8): save the live login, read it, then read every other
    /// saved login with its own stored token, all before the settings are read
    /// again. A login whose renewal failed is not asked again until its stored
    /// copy changes.
    fn poll_codex(&mut self, settings: &Settings, now: DateTime<Utc>) {
        let round = self.read_codex_round(settings, now);
        self.codex_tried = Some(now);
        // A failed save is shown on the live row and reported once; it never
        // blanks the card or hides the reading. With the card off it is only
        // printed, like every error of a provider the user never switched on.
        if let Some(error) = &round.save_error {
            self.report_provider_error(settings.codex_card, error);
        }
        let Some(current) = self.settings_after_request(settings) else {
            return;
        };
        let on = current.codex_card;
        let keep = self.keeps(Provider::Codex, settings, &current);
        if !keep {
            return;
        }
        // A copy the save created or replaced gets its subscription at once
        // (R8), with the plan of this round's reading of it when there is one,
        // so a new login writes one `accountAdded` with its plan and no
        // `planChanged`; without a reading the plan waits for one.
        if let Some(account) = &round.saved_live {
            let plan = match &round.card {
                CodexCard::Reading(reading) if &reading.account == account => reading.plan.clone(),
                _ => None,
            };
            self.ensure_subscription(account, plan.as_deref(), now, on);
        }
        // A live login that changed outside seatswap writes its one
        // `providerSwitch` event (spec §5).
        self.note_live_login(round.live.as_ref(), now);

        if round.live.is_some() || !round.keep_logins {
            self.codex_live_account = round.live.clone();
        }
        let mut live_answer = None;
        let card = match round.card {
            CodexCard::Reading(reading) => {
                let reading = *reading;
                live_answer = Some(CodexAnswer {
                    account: round
                        .live
                        .clone()
                        .unwrap_or_else(|| reading.account.clone()),
                    state: CodexLoginState::Ok,
                    message: round
                        .save_error
                        .as_ref()
                        .map(|error| format!("This login is not saved: {error}")),
                    usage: reading.usage.clone(),
                    fetched_at: Some(now),
                    // The reading is recorded here; the saved logins' below.
                    reading: None,
                    copy: None,
                    live: true,
                });
                self.readings.read(&reading, now);
                self.record(&reading, now, Source::Poll, on);
                self.ensure_subscription(&reading.account, reading.plan.as_deref(), now, on);
                Some(success(Provider::Codex, reading, now))
            }
            CodexCard::Failed(text) => {
                if let Some(live) = &round.live {
                    // The row keeps its state and message from the reading; a
                    // failed save adds why the login is not stored.
                    live_answer = Some(CodexAnswer {
                        account: live.clone(),
                        state: CodexLoginState::Error,
                        message: Some(match &round.save_error {
                            Some(error) => format!("{text} This login is not saved: {error}"),
                            None => text.clone(),
                        }),
                        usage: None,
                        fetched_at: None,
                        reading: None,
                        copy: None,
                        live: true,
                    });
                }
                if !on {
                    // The card is off, so there is no view to show the error
                    // and the user never switched it on: it is printed on
                    // stderr once, not sent as a notification (R6 review).
                    self.report_provider_error(false, &text);
                }
                Some(failure(Provider::Codex, self.codex.as_ref(), text))
            }
        };
        self.codex = card;

        let mut answers = round.answers;
        if let Some(answer) = live_answer {
            answers.push(answer);
        }
        for answer in &answers {
            if let Some(reading) = &answer.reading {
                self.readings.read(reading, now);
                self.record(reading, now, Source::Poll, on);
                self.ensure_subscription(&reading.account, reading.plan.as_deref(), now, on);
            }
            // An ended login keeps its last numbers, marked; any other failed
            // answer keeps them as they were, dated by their own reading.
            if answer.state == CodexLoginState::Expired {
                self.readings.ended(&answer.account);
            }
        }
        // The live login is known whenever `auth.json` was read; with the
        // whole list read, no live login means none is live, and a saved copy
        // that is gone leaves the file.
        if round.live.is_some() || !round.keep_logins {
            self.readings.mark_live(CODEX_ORG, round.live.as_ref());
        }
        if !round.keep_logins {
            let accounts: Vec<AccountRef> = answers
                .iter()
                .map(|answer| answer.account.clone())
                .collect();
            self.readings.keep_only(CODEX_ORG, &accounts);
            // A login whose renewal failed is kept out of the requests until
            // its stored copy changes (R8): a new copy means the user signed
            // in again. An expired answer without its message or copy cannot
            // come from `CodexAnswer::failed`; it is reported, not defaulted.
            let mut failed = Vec::new();
            for answer in &answers {
                if answer.state != CodexLoginState::Expired {
                    continue;
                }
                match (answer.copy.clone(), answer.message.clone()) {
                    (Some(copy), Some(message)) => failed.push(FailedCodex {
                        account: answer.account.clone(),
                        copy,
                        message,
                    }),
                    (Some(_), None) => self.report_provider_error(on, EXPIRED_WITHOUT_MESSAGE),
                    (None, _) => self.report_provider_error(on, EXPIRED_WITHOUT_COPY),
                }
            }
            self.codex_failed = failed;
            if self.wants_codex_logins(&current) {
                self.publish_codex_logins(&answers);
            } else {
                // Neither the pop-up card nor the Codex tray gauge wants rows.
                self.codex_logins.clear();
            }
        }
    }

    /// The Codex round's network and store work, before the settings are read
    /// again: nothing in here is recorded or shown.
    fn read_codex_round(&mut self, settings: &Settings, now: DateTime<Utc>) -> CodexRound {
        let paths = match (self.codex_paths)(settings.codex_home.as_deref()) {
            Ok(paths) => paths,
            Err(error) => {
                return CodexRound::unreadable(
                    providers::ProviderError::Setting(error.to_string()).to_string(),
                )
            }
        };
        // The store opens on the first Codex round; an earlier failed open is
        // tried again here, and its error is the card's until an open succeeds.
        if self.store.is_none() {
            match (self.store_opener)() {
                Ok(store) => self.store = Some(store),
                Err(text) => return CodexRound::unreadable(text),
            }
        }
        let store = match self.store.as_ref() {
            Some(store) => store,
            None => return CodexRound::unreadable("the store is not open".to_string()),
        };
        let secrets = store.secrets();
        // Which login is live and its usage are read-only: neither depends on
        // the copy being saved. A live login that cannot be read (no file, a
        // keyring login, an API key) fails the card as before (B2).
        let live = match providers::codex::live_account(&paths) {
            Ok(Some(live)) => live,
            Ok(None) => {
                return CodexRound::unreadable(
                    providers::ProviderError::NoLogin {
                        path: paths.auth_file.clone(),
                    }
                    .to_string(),
                )
            }
            Err(error) => return CodexRound::unreadable(error.to_string()),
        };
        let card = match providers::codex::read(&paths, &self.api) {
            Ok(reading) => CodexCard::Reading(Box::new(reading)),
            Err(error) => CodexCard::Failed(error.to_string()),
        };
        // The save is a separate step: a login the keyring refuses, or one
        // without a refresh token, still shows its usage.
        let (save_error, saved_live) = match providers::codex::sync_live(&self.app, &paths, secrets)
        {
            Ok(saved) => (None, saved.saved.then_some(saved.account)),
            Err(error) => (Some(error.to_string()), None),
        };
        let live = Some(live);
        let subscriptions = match store::load_accounts(&self.app) {
            Ok(file) => file.provider_subscriptions,
            Err(error) => {
                // The list of saved logins cannot be known; the pop-up keeps
                // the one it had. With the card off only stderr hears of it.
                self.report_provider_error(settings.codex_card, &error.to_string());
                return CodexRound {
                    card,
                    live,
                    answers: Vec::new(),
                    keep_logins: true,
                    save_error,
                    saved_live,
                };
            }
        };

        let mut answers = Vec::new();
        for subscription in subscriptions
            .iter()
            .filter(|subscription| subscription.account.org == CODEX_ORG)
        {
            if live.as_ref() == Some(&subscription.account) {
                continue;
            }
            let account = subscription.account.clone();
            let copy = match secrets.get_codex(&providers::codex::secret_id(&account)) {
                Ok(Some(copy)) => copy,
                // No stored copy: this subscription's login is not saved.
                Ok(None) => continue,
                Err(error) => {
                    answers.push(CodexAnswer::failed(
                        account,
                        CodexLoginState::Error,
                        error.to_string(),
                        None,
                    ));
                    continue;
                }
            };
            if let Some(failed) = self
                .codex_failed
                .iter()
                .find(|failed| failed.account == account && failed.copy.same_tokens(&copy))
            {
                answers.push(CodexAnswer::failed(
                    account,
                    CodexLoginState::Expired,
                    failed.message.clone(),
                    Some(copy),
                ));
                continue;
            }
            match providers::codex::read_saved(&self.app, &paths, secrets, &account, &self.api) {
                Ok(reading) => answers.push(CodexAnswer {
                    account,
                    state: CodexLoginState::Ok,
                    message: None,
                    usage: reading.usage.clone(),
                    fetched_at: Some(now),
                    reading: Some(reading),
                    copy: Some(copy),
                    live: false,
                }),
                Err(providers::ProviderError::RenewFailed(message)) => answers.push(
                    CodexAnswer::failed(account, CodexLoginState::Expired, message, Some(copy)),
                ),
                Err(error) => answers.push(CodexAnswer::failed(
                    account,
                    CodexLoginState::Error,
                    error.to_string(),
                    Some(copy),
                )),
            }
        }
        CodexRound {
            card,
            live,
            answers,
            keep_logins: false,
            save_error,
            saved_live,
        }
    }

    /// The pop-up's Codex rows (R8): the live login first, then the rest by
    /// abbreviation, from the round's answers and the subscriptions in
    /// `accounts.json`. A failed reading keeps the usage of its last one, like
    /// the card. A list that cannot be built keeps the rows it had.
    fn publish_codex_logins(&mut self, answers: &[CodexAnswer]) {
        let subscriptions = match store::load_accounts(&self.app) {
            Ok(file) => file.provider_subscriptions,
            Err(error) => {
                self.report_error(&error.to_string());
                return;
            }
        };
        let previous = std::mem::take(&mut self.codex_logins);
        let mut views = Vec::new();
        for answer in answers {
            let Some(subscription) = subscriptions
                .iter()
                .find(|subscription| subscription.account == answer.account)
            else {
                self.report_error(&format!(
                    "the saved Codex login {} has no subscription in accounts.json",
                    answer.account.acc
                ));
                continue;
            };
            let usage = answer.usage.clone().or_else(|| {
                previous
                    .iter()
                    .find(|view| view.account == answer.account)
                    .and_then(|view| view.usage.clone())
            });
            let fetched_at = answer.fetched_at.or_else(|| {
                previous
                    .iter()
                    .find(|view| view.account == answer.account)
                    .and_then(|view| view.fetched_at)
            });
            views.push(CodexLoginView {
                account: answer.account.clone(),
                abbr: subscription.abbr.clone(),
                label: subscription.label.clone(),
                color: subscription.color.clone(),
                plan: subscription.plan.clone(),
                live: answer.live,
                usage,
                fetched_at,
                state: answer.state,
                message: answer.message.clone(),
                remove_note: answer
                    .live
                    .then(|| providers::codex::LIVE_LOGIN_REMOVE.to_string()),
            });
        }
        views
            .sort_by(|first, second| (!first.live, &first.abbr).cmp(&(!second.live, &second.abbr)));
        self.codex_logins = views;
    }

    /// The subscriptions of `provider`'s org, or none after reporting a file
    /// that cannot be read. A read failure is never a silent "no price".
    /// One org can have several (one per Codex login, R8), so nothing here may
    /// assume a single subscription.
    fn subscriptions(&mut self, provider: Provider) -> Vec<ProviderSubscription> {
        match store::load_accounts(&self.app) {
            Ok(file) => file
                .provider_subscriptions
                .into_iter()
                .filter(|subscription| subscription.account.org == provider.name())
                .collect(),
            Err(error) => {
                self.report_error(&error.to_string());
                Vec::new()
            }
        }
    }

    /// Whether Codex's `auth.json` exists in the resolved Codex folder.
    fn codex_auth_exists(&mut self, settings: &Settings) -> bool {
        match (self.codex_paths)(settings.codex_home.as_deref()) {
            Ok(paths) => paths.auth_file.is_file(),
            Err(error) => {
                // A folder that cannot be resolved is not found. With the
                // card on, the same error is the card's own text; with it
                // off there is no card, so the error is printed once through
                // the one warning printer (R6 review).
                if !settings.codex_card {
                    self.report_provider_error(false, &error.to_string());
                }
                false
            }
        }
    }

    fn ollama_on_path(&self) -> bool {
        self.path_var
            .as_deref()
            .is_some_and(|path_var| paths::program_on_path("ollama", path_var).is_some())
    }

    fn agy_on_path(&self) -> Option<std::path::PathBuf> {
        self.path_var
            .as_deref()
            .and_then(|path_var| paths::program_on_path("agy", path_var))
    }

    fn google_found(&self) -> bool {
        if self.app.google_file().is_file() || self.agy_on_path().is_some() {
            return true;
        }
        match &self.agy {
            Ok(agy) => !matches!(providers::google::agy_link(agy), Ok(AgyLink::NotInstalled)),
            Err(_) => false,
        }
    }

    /// Whether `provider` is found by itself, whatever its card switch (R6):
    /// Codex when its `auth.json` exists or a stored Codex subscription exists,
    /// Ollama when `ollama` is on `PATH` or a stored Ollama subscription exists,
    /// Google when `google.json` exists, `agy` is on `PATH`, or `agy`'s config
    /// folder exists.
    fn found(&mut self, provider: Provider, settings: &Settings) -> bool {
        match provider {
            Provider::Codex => {
                self.codex_auth_exists(settings) || !self.subscriptions(provider).is_empty()
            }
            Provider::Ollama => self.ollama_on_path() || !self.subscriptions(provider).is_empty(),
            Provider::Google => self.google_found(),
        }
    }

    /// Make sure an account has a subscription through the one
    /// [`ops::ensure_provider_subscription`], which writes `accountAdded` and
    /// `planChanged`: a successful reading's account, or a saved login's copy
    /// before any reading names its plan (`None`). Its warnings are reported
    /// here like any provider error and never stop the poll; `on` says whether
    /// the card was on (R6 review).
    fn ensure_subscription(
        &mut self,
        account: &AccountRef,
        plan: Option<&str>,
        now: DateTime<Utc>,
        on: bool,
    ) {
        let warnings = {
            let recorder = self.recorder.as_ref().ok();
            ops::ensure_provider_subscription(&self.app, recorder, account, plan, now)
        };
        for text in &warnings {
            self.report_provider_error(on, text);
        }
        self.print_history_warnings();
    }

    /// Write the one `providerSwitch` for a live login that changed outside
    /// seatswap (spec §5): `codex login` with another account, or a switch by
    /// another seatswap process. The last round's account is remembered in
    /// memory; at the app's first round it is the `to` of this host's last
    /// `providerSwitch`, and with no such event the first login seen writes
    /// nothing. A switch seatswap already wrote is recognised by that same `to`
    /// and is not written twice.
    fn note_live_login(&mut self, live: Option<&AccountRef>, now: DateTime<Utc>) {
        let Some(live) = live else { return };
        if !self.live_seen {
            self.live_seen = true;
            match self.last_provider_switch() {
                Ok(Some(to)) if &to != live => {
                    self.write_provider_switch(Some(to), live.clone(), now);
                }
                _ => {}
            }
            self.last_live = Some(live.clone());
            return;
        }
        if self.last_live.as_ref() == Some(live) {
            return;
        }
        match self.last_provider_switch() {
            // A seatswap switch (this app or the CLI) already wrote the event.
            Ok(Some(to)) if &to == live => {}
            Ok(_) => self.write_provider_switch(self.last_live.clone(), live.clone(), now),
            Err(()) => {}
        }
        self.last_live = Some(live.clone());
    }

    /// This host's last `providerSwitch` `to`, or `None` when there is none.
    /// A history that cannot be read is reported and never guessed.
    fn last_provider_switch(&mut self) -> Result<Option<AccountRef>, ()> {
        let Ok(recorder) = self.recorder.as_ref() else {
            return Ok(None);
        };
        let read = recorder
            .dir()
            .read::<Event>(&Range::ALL, &Hosts::One(recorder.dir().host().to_string()));
        match read {
            Ok(read) => {
                super::lock(&self.printed_warnings).print(Some("history"), &read.warnings);
                Ok(read
                    .records
                    .iter()
                    .filter_map(|hosted| match &hosted.record.kind {
                        seatswap_core::history::EventKind::ProviderSwitch { to, .. } => {
                            Some((hosted.record.t, to.clone()))
                        }
                        _ => None,
                    })
                    .max_by_key(|(at, _)| *at)
                    .map(|(_, to)| to))
            }
            Err(error) => {
                let text = ops::history_unwritable(&error);
                self.report_error(&text);
                Err(())
            }
        }
    }

    /// The one write of a `providerSwitch` event, through [`ops`]'s writer.
    fn write_provider_switch(
        &mut self,
        from: Option<AccountRef>,
        to: AccountRef,
        now: DateTime<Utc>,
    ) {
        let result = match self.recorder.as_ref() {
            Ok(recorder) => ops::record_provider_switch(recorder, from, to, now),
            // No history was opened at start; the snapshot already says why.
            Err(_) => return,
        };
        if let Err(error) = result {
            let text = ops::history_unwritable(&error);
            self.report_error(&text);
        }
        self.print_history_warnings();
    }

    /// Record a reading that carries a usage and Ollama's hourly buckets; one
    /// without a usage records no sample. A recording error is reported the one
    /// way the app reports a history write, and never changes the card; with
    /// the card off it only reaches stderr (`on`, R6 review). An answer
    /// whose buckets cannot be read is reported too, without failing the card; a
    /// usage call that itself failed has no buckets (`hours` is `None`) and is
    /// only the card's spend error, as before O-1. A history that could not be
    /// opened at start is already in the snapshot's error and was notified there,
    /// so this thread records nothing and reports nothing for it.
    ///
    /// `at` is when the numbers were read. `src` is `Source::Poll` for active
    /// polls (including `agy` CLI polls) and `Source::Statusline` for passive
    /// `google.json` reads, where the recorder takes no reset from a drop.
    fn record(&mut self, reading: &ProviderReading, at: DateTime<Utc>, src: Source, on: bool) {
        let mut failures = Vec::new();
        if let Some(usage) = &reading.usage {
            if let Ok(recorder) = &mut self.recorder {
                if let Err(error) =
                    recorder.reading(&reading.account, reading.plan.as_deref(), usage, at, src)
                {
                    failures.push(ops::history_unwritable(&error));
                }
            }
        }
        if let Some(hours) = &reading.hours {
            match hours {
                Ok(hours) => {
                    if let Ok(recorder) = &mut self.recorder {
                        if let Err(error) = recorder.ollama_hours(hours) {
                            failures.push(ops::history_unwritable(&error));
                        }
                    }
                }
                Err(reason) => failures.push(reason.clone()),
            }
        }
        for text in &failures {
            self.report_provider_error(on, text);
        }
        self.print_history_warnings();
    }

    /// The recorder's warnings (spec §1.2), printed the one way the engine
    /// prints its own: once per text for the whole run. Core never prints.
    fn print_history_warnings(&mut self) {
        if let Ok(recorder) = &mut self.recorder {
            let warnings = recorder.take_warnings();
            if !warnings.is_empty() {
                super::lock(&self.printed_warnings).print(Some("history"), &warnings);
            }
        }
    }

    /// Report an error text through the injected reporter: in the app that is
    /// the one function that prints and notifies once per text for the whole
    /// run. A test's reporter counts the calls.
    pub(crate) fn report_error(&mut self, text: &str) {
        (self.report)(text);
    }

    /// Report an error of a provider's poll. With the card on it goes through
    /// [`Self::report_error`]; with the card off the user never switched that
    /// provider on, so it is only printed on stderr, once per text, through the
    /// runtime's one warning path ([`PrintedWarnings`]) and never notified
    /// (R6 review).
    fn report_provider_error(&mut self, on: bool, text: &str) {
        if on {
            self.report_error(text);
        } else {
            super::lock(&self.printed_warnings).print(None, &[text.to_string()]);
        }
    }

    fn refresh_codex_login_metadata(&mut self, subscriptions: &[ProviderSubscription]) {
        for login in &mut self.codex_logins {
            if let Some(sub) = subscriptions
                .iter()
                .find(|sub| sub.account == login.account)
            {
                login.abbr = sub.abbr.clone();
                login.label = sub.label.clone();
                login.color = sub.color.clone();
                login.plan = sub.plan.clone();
            }
        }
    }

    fn apply_subscription_identity(
        view: &mut ProviderView,
        provider: Provider,
        sub: Option<&ProviderSubscription>,
    ) {
        match sub {
            Some(sub) => {
                view.account = Some(sub.account.clone());
                view.abbr = sub.abbr.clone();
                view.label = sub.label.clone();
                view.color = sub.color.clone();
            }
            None => {
                let (abbr, label, color) = provider.default_identity();
                view.abbr = abbr.to_string();
                view.label = label.to_string();
                view.color = color.to_string();
            }
        }
    }

    fn refresh_provider_card_metadata(&mut self, subscriptions: &[ProviderSubscription]) {
        if let Some(view) = self.google.as_mut() {
            let sub = view
                .account
                .as_ref()
                .and_then(|acc| subscriptions.iter().find(|sub| &sub.account == acc))
                .or_else(|| {
                    view.email.as_deref().and_then(|email| {
                        subscriptions
                            .iter()
                            .find(|sub| sub.account.org == GOOGLE_ORG && sub.account.acc == email)
                    })
                })
                .or_else(|| {
                    subscriptions
                        .iter()
                        .find(|sub| sub.account.org == GOOGLE_ORG)
                });
            Self::apply_subscription_identity(view, Provider::Google, sub);
        }
        if let Some(view) = self.codex.as_mut() {
            let sub = self
                .codex_live_account
                .as_ref()
                .and_then(|acc| subscriptions.iter().find(|sub| &sub.account == acc))
                .or_else(|| {
                    view.account
                        .as_ref()
                        .and_then(|acc| subscriptions.iter().find(|sub| &sub.account == acc))
                })
                .or_else(|| {
                    subscriptions
                        .iter()
                        .find(|sub| sub.account.org == CODEX_ORG)
                });
            Self::apply_subscription_identity(view, Provider::Codex, sub);
        }
        if let Some(view) = self.ollama.as_mut() {
            let sub = view
                .account
                .as_ref()
                .and_then(|acc| subscriptions.iter().find(|sub| &sub.account == acc))
                .or_else(|| {
                    subscriptions
                        .iter()
                        .find(|sub| sub.account.org == OLLAMA_ORG)
                });
            Self::apply_subscription_identity(view, Provider::Ollama, sub);
        }
    }

    fn build_tray_providers(
        &mut self,
        subscriptions: &[ProviderSubscription],
    ) -> Vec<TrayProviderView> {
        let Some(settings) = self.settings.clone() else {
            return Vec::new();
        };

        let google_found = self.google_found();
        let google_sub = self
            .google
            .as_ref()
            .and_then(|view| view.email.as_deref())
            .and_then(|email| {
                subscriptions
                    .iter()
                    .find(|sub| sub.account.org == GOOGLE_ORG && sub.account.acc == email)
            })
            .or_else(|| {
                subscriptions
                    .iter()
                    .find(|sub| sub.account.org == GOOGLE_ORG)
            });
        let (google_abbr, google_label, google_color) = match google_sub {
            Some(sub) => (sub.abbr.clone(), sub.label.clone(), Some(sub.color.clone())),
            None => ("GO".to_string(), "Google".to_string(), None),
        };
        let google = TrayProviderView {
            provider: TrayProvider::Google,
            found: google_found,
            abbr: google_abbr,
            label: google_label,
            account_color: google_color,
            usage: self.google.as_ref().and_then(|v| v.usage.clone()),
            credits: self.google.as_ref().and_then(|v| v.credits.clone()),
            not_running: self.google.as_ref().is_some_and(|v| v.not_running),
            can_connect: self.google.as_ref().is_some_and(|v| v.can_connect),
            error: self.google.as_ref().and_then(|v| v.error.clone()),
        };

        let codex_has_sub = subscriptions.iter().any(|sub| sub.account.org == CODEX_ORG);
        let codex_found = self.codex_auth_exists(&settings) || codex_has_sub;
        let (codex_abbr, codex_label, codex_color) =
            if let Some(live) = self.codex_logins.iter().find(|login| login.live) {
                (
                    live.abbr.clone(),
                    live.label.clone(),
                    Some(live.color.clone()),
                )
            } else {
                let codex_sub = self
                    .codex_live_account
                    .as_ref()
                    .and_then(|acc| subscriptions.iter().find(|sub| &sub.account == acc))
                    .or_else(|| {
                        subscriptions
                            .iter()
                            .find(|sub| sub.account.org == CODEX_ORG)
                    });
                match codex_sub {
                    Some(sub) => (sub.abbr.clone(), sub.label.clone(), Some(sub.color.clone())),
                    None => ("OA".to_string(), "OpenAI".to_string(), None),
                }
            };
        let codex = TrayProviderView {
            provider: TrayProvider::Codex,
            found: codex_found,
            abbr: codex_abbr,
            label: codex_label,
            account_color: codex_color,
            usage: self.codex.as_ref().and_then(|v| v.usage.clone()),
            credits: self.codex.as_ref().and_then(|v| v.credits.clone()),
            not_running: self.codex.as_ref().is_some_and(|v| v.not_running),
            can_connect: false,
            error: self.codex.as_ref().and_then(|v| v.error.clone()),
        };

        let ollama_sub = subscriptions
            .iter()
            .find(|sub| sub.account.org == OLLAMA_ORG);
        let ollama_found = self.ollama_on_path() || ollama_sub.is_some();
        let (ollama_abbr, ollama_label, ollama_color) = match ollama_sub {
            Some(sub) => (sub.abbr.clone(), sub.label.clone(), Some(sub.color.clone())),
            None => ("OL".to_string(), "Ollama".to_string(), None),
        };
        let ollama = TrayProviderView {
            provider: TrayProvider::Ollama,
            found: ollama_found,
            abbr: ollama_abbr,
            label: ollama_label,
            account_color: ollama_color,
            usage: self.ollama.as_ref().and_then(|v| v.usage.clone()),
            credits: self.ollama.as_ref().and_then(|v| v.credits.clone()),
            not_running: self.ollama.as_ref().is_some_and(|v| v.not_running),
            can_connect: false,
            error: self.ollama.as_ref().and_then(|v| v.error.clone()),
        };

        vec![google, codex, ollama]
    }

    fn publish(&mut self) {
        self.write_readings();
        let subscriptions = match store::load_accounts(&self.app) {
            Ok(file) => file.provider_subscriptions,
            Err(error) => {
                self.report_error(&error.to_string());
                Vec::new()
            }
        };
        self.refresh_codex_login_metadata(&subscriptions);
        self.refresh_provider_card_metadata(&subscriptions);
        let tray_providers = self.build_tray_providers(&subscriptions);
        let list = (self.views(), self.codex_logins.clone(), tray_providers);
        if list == self.published {
            return;
        }
        self.published = list.clone();
        if let Some(ui) = &self.ui {
            let _ = ui.send(UiEvent::Providers(ProviderLists {
                cards: list.0,
                codex_logins: list.1,
                tray_providers: list.2,
            }));
        }
    }
}

impl ProvidersRuntime {
    /// Write `provider-readings.json` when this run's readings changed. A file
    /// that cannot be written is reported, and tried again after the next poll.
    fn write_readings(&mut self) {
        if self.readings == self.readings_written {
            return;
        }
        match self.readings.save(&self.app) {
            Ok(()) => self.readings_written = self.readings.clone(),
            Err(error) => self.report_error(&error.to_string()),
        }
    }
}

/// A reading's card: its numbers, the moment it was read, and no error.
fn success(provider: Provider, reading: ProviderReading, now: DateTime<Utc>) -> ProviderView {
    let (abbr, label, color) = provider.default_identity();
    let (spend_24h, spend_24h_error) = match reading.spend_24h {
        Some(Ok(spend)) => (Some(spend), None),
        Some(Err(error)) => (None, Some(error)),
        None => (None, None),
    };
    ProviderView {
        provider: provider.name().to_string(),
        title: provider.title().to_string(),
        account: Some(reading.account),
        abbr: abbr.to_string(),
        label: label.to_string(),
        color: color.to_string(),
        plan: reading.plan,
        usage: reading.usage,
        credits: reading.credits,
        spend_24h,
        spend_24h_error,
        fetched_at: Some(now),
        error: None,
        not_running: false,
        email: None,
        notes: Vec::new(),
        can_connect: false,
    }
}

/// The last numbers of a provider's view, with no error and not marked as not
/// running: the base of [`failure`] and [`not_running`].
fn last_numbers(provider: Provider, last: Option<&ProviderView>) -> ProviderView {
    let (abbr, label, color) = provider.default_identity();
    ProviderView {
        provider: provider.name().to_string(),
        title: provider.title().to_string(),
        account: last.and_then(|view| view.account.clone()),
        abbr: last
            .map(|view| view.abbr.clone())
            .unwrap_or_else(|| abbr.to_string()),
        label: last
            .map(|view| view.label.clone())
            .unwrap_or_else(|| label.to_string()),
        color: last
            .map(|view| view.color.clone())
            .unwrap_or_else(|| color.to_string()),
        plan: last.and_then(|view| view.plan.clone()),
        usage: last.and_then(|view| view.usage.clone()),
        credits: last.and_then(|view| view.credits.clone()),
        spend_24h: last.and_then(|view| view.spend_24h),
        spend_24h_error: last.and_then(|view| view.spend_24h_error.clone()),
        fetched_at: last.and_then(|view| view.fetched_at),
        error: None,
        not_running: false,
        email: last.and_then(|view| view.email.clone()),
        notes: last.map(|view| view.notes.clone()).unwrap_or_default(),
        can_connect: false,
    }
}

/// A failed reading: every number of the last one and its `fetched_at` stay,
/// and `error` is the provider error's own text.
fn failure(provider: Provider, last: Option<&ProviderView>, error: String) -> ProviderView {
    let mut view = last_numbers(provider, last);
    view.error = Some(error);
    view.not_running = false;
    view
}

/// A provider that is not running: every number of the last one and its
/// `fetched_at` stay, there is no error banner, and the card says the quiet
/// line of R6.
fn not_running(provider: Provider, last: Option<&ProviderView>) -> ProviderView {
    let mut view = last_numbers(provider, last);
    view.not_running = true;
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{self, Receiver};
    use std::thread;

    use tempfile::tempdir;

    use seatswap_core::api::LimitKind;
    use seatswap_core::history::{
        AccountRef, By, Event, EventKind, Hosts, OllamaHourRecord, Range, Sample,
    };
    use seatswap_core::store::{FileSecrets, Store};

    use crate::gui::ReportedErrors;

    const AUTH: &str = r#"{"OPENAI_API_KEY":null,"auth_mode":"chatgpt","last_refresh":"2026-11-14T16:53:03.750022420Z","tokens":{"id_token":"eyJhbGciOi.id.sig","access_token":"eyJhbGciOi.access.sig","refresh_token":"rt_9f2c","account_id":"0f3a6c2e-7b1d-4e9a-8c5f-2d4b6a8e0c13","login_owner_id":"user-sam","oauth_provenance":{"issuer":"https://auth.openai.com","client_id":"app_4c1d2e3f4a5b6c7d8e9f0a1b2c3d4e5f"}}}"#;

    /// The fixture's live Codex account id.
    const LIVE_ACCOUNT_ID: &str = "0f3a6c2e-7b1d-4e9a-8c5f-2d4b6a8e0c13";
    /// A second Codex login's account id and its own access token (R8: every
    /// saved login is asked with its own, never with the live one's).
    const SAVED_ACCOUNT_ID: &str = "7d2b9e4c-1a3f-4c5e-8b6d-9f0a1c2e3d4b";
    const SAVED_AUTH: &str = r#"{"OPENAI_API_KEY":null,"auth_mode":"chatgpt","last_refresh":"2026-11-15T09:10:00.000000000Z","tokens":{"id_token":"eyJhbGciOi.saved.id","access_token":"eyJhbGciOi.saved.sig","refresh_token":"rt_51ab","account_id":"7d2b9e4c-1a3f-4c5e-8b6d-9f0a1c2e3d4b","login_owner_id":"user-sam","oauth_provenance":{"issuer":"https://auth.openai.com","client_id":"app_4c1d2e3f4a5b6c7d8e9f0a1b2c3d4e5f"}}}"#;

    /// The second login's usage answer: the `pro` plan of its own account.
    const PRO_ANSWER: &str = r#"{"user_id":"user-sam","account_id":"7d2b9e4c-1a3f-4c5e-8b6d-9f0a1c2e3d4b","email":"sam@mail.example","plan_type":"pro",
  "rate_limit":{"allowed":true,"limit_reached":false,
   "primary_window":{"used_percent":3,"limit_window_seconds":18000,"reset_after_seconds":17100,"reset_at":1794693195},
   "secondary_window":{"used_percent":20,"limit_window_seconds":604800,"reset_after_seconds":316800,"reset_at":1795279995}},
  "code_review_rate_limit":null,"additional_rate_limits":null,
  "credits":{"has_credits":false,"unlimited":false,"overage_limit_reached":false,"balance":"0"},
  "spend_control":{"reached":false,"individual_limit":null},"rate_limit_reached_type":null}"#;

    /// The fixture's live login with another access token, as Codex renews it in
    /// place, and a second `auth.json` for another account (a new account id).
    const AUTH_RENEWED: &str = r#"{"OPENAI_API_KEY":null,"auth_mode":"chatgpt","last_refresh":"2026-11-15T09:10:00.000000000Z","tokens":{"id_token":"eyJhbGciOi.id.sig","access_token":"eyJhbGciOi.renewed.sig","refresh_token":"rt_9f2c","account_id":"0f3a6c2e-7b1d-4e9a-8c5f-2d4b6a8e0c13","login_owner_id":"user-sam","oauth_provenance":{"issuer":"https://auth.openai.com","client_id":"app_4c1d2e3f4a5b6c7d8e9f0a1b2c3d4e5f"}}}"#;
    const AUTH_OTHER_ACCOUNT: &str = r#"{"OPENAI_API_KEY":null,"auth_mode":"chatgpt","last_refresh":"2026-11-15T10:00:00.000000000Z","tokens":{"id_token":"eyJhbGciOi.other.id","access_token":"eyJhbGciOi.other.sig","refresh_token":"rt_77cd","account_id":"7d2b9e4c-1a3f-4c5e-8b6d-9f0a1c2e3d4b","login_owner_id":"user-sam","oauth_provenance":{"issuer":"https://auth.openai.com","client_id":"app_4c1d2e3f4a5b6c7d8e9f0a1b2c3d4e5f"}}}"#;

    const PLUS_ANSWER: &str = r#"{"user_id":"user-sam","account_id":"0f3a6c2e-7b1d-4e9a-8c5f-2d4b6a8e0c13","email":"sam@mail.example","plan_type":"plus",
  "rate_limit":{"allowed":true,"limit_reached":false,
   "primary_window":{"used_percent":12,"limit_window_seconds":18000,"reset_after_seconds":17100,"reset_at":1794693195},
   "secondary_window":{"used_percent":48,"limit_window_seconds":604800,"reset_after_seconds":316800,"reset_at":1795279995}},
  "code_review_rate_limit":null,"additional_rate_limits":null,
  "credits":{"has_credits":false,"unlimited":false,"overage_limit_reached":false,"balance":"0"},
  "spend_control":{"reached":false,"individual_limit":null},"rate_limit_reached_type":null}"#;

    const BALANCE_ZERO: &str = r#"{"included":{"balance_usd":0,"allowance_usd":0}}"#;
    const BALANCE: &str = r#"{"included":{"balance_usd":212.4,"allowance_usd":300,"period":{"until":"2026-12-03T00:00:00Z"}},"purchased":{"balance_usd":0}}"#;
    const USAGE_ANSWER: &str = r#"{"totals":{"request_count":412,"usage_usd":3.18,"input_tokens":5120000,"cached_input_tokens":3900000,"output_tokens":640000}}"#;
    const USAGE_WITH_HOURS: &str = r#"{"totals":{"request_count":17,"usage_usd":0.12,"input_tokens":210000,"cached_input_tokens":160000,"output_tokens":26000},"buckets":[{"from":"2026-11-14T08:00:00Z","until":"2026-11-14T09:00:00Z","request_count":17,"usage_usd":0.12,"input_tokens":210000,"cached_input_tokens":160000,"output_tokens":26000}]}"#;

    fn utc(text: &str) -> DateTime<Utc> {
        text.parse().expect("a test date")
    }

    fn settings() -> Settings {
        Settings::default()
    }

    fn codex_on() -> Settings {
        Settings {
            codex_card: true,
            ..Settings::default()
        }
    }

    fn ollama_on(url: &str) -> Settings {
        Settings {
            ollama_card: true,
            ollama_url: url.to_string(),
            ..Settings::default()
        }
    }

    /// What `agy` said at `at`: the week's and the 5h window's use and resets.
    fn google_says(
        app: &AppPaths,
        at: &str,
        (email, plan): (&str, &str),
        week: (f64, &str),
        session: (f64, &str),
    ) {
        let raw = serde_json::json!({
            "product": "antigravity", "email": email, "plan_tier": plan,
            "quota": {"gemini-weekly": {"remaining_fraction": week.0, "reset_time": week.1},
                      "gemini-5h": {"remaining_fraction": session.0, "reset_time": session.1},
                      "3p-weekly": {"remaining_fraction": week.0, "reset_time": week.1},
                      "3p-5h": {"remaining_fraction": session.0, "reset_time": session.1}}
        });
        let feed = providers::google::feed_from_payload(&raw, utc(at)).expect("a feed");
        providers::google::write_if_due(app, &feed).expect("the Google file");
    }

    const SAM: (&str, &str) = ("sam@mail.example", "Google AI Pro");

    fn google_samples(dir: &Path) -> Vec<Sample> {
        history(dir)
            .read::<Sample>(&Range::ALL, &Hosts::All)
            .expect("the samples")
            .records
            .into_iter()
            .map(|hosted| hosted.record)
            .collect()
    }

    fn google_events(dir: &Path) -> Vec<Event> {
        history(dir)
            .read::<Event>(&Range::ALL, &Hosts::All)
            .expect("the events")
            .records
            .into_iter()
            .map(|hosted| hosted.record)
            .collect()
    }

    fn google_subscriptions(app: &AppPaths) -> Vec<store::ProviderSubscription> {
        store::load_accounts(app)
            .expect("accounts.json")
            .provider_subscriptions
    }

    /// A Google file appears and goes with its card, and its account is a
    /// subscription whose four limits are recorded at the time `agy` said them,
    /// once, whatever the tray's own time is.
    #[test]
    fn the_google_card_shows_once_an_account_is_found() {
        let dir = tempdir().expect("tempdir");
        let app = test_app(dir.path());
        let now = utc("2026-11-25T12:00:00Z");
        let mut runtime = test_runtime(dir.path(), Api::default(), &dir.path().join("codex"));
        assert!(runtime.poll_round(&settings(), now).is_empty());
        assert!(!dir.path().join("history").exists());

        let read_at = utc("2026-11-25T10:00:00Z");
        google_says(
            &app,
            "2026-11-25T10:00:00Z",
            SAM,
            (0.75, "2026-11-30T07:50:00Z"),
            (0.5, "2026-11-25T11:00:00Z"),
        );

        let view = only_view(runtime.poll_round(&settings(), now));
        assert_eq!(view.provider, "google");
        assert_eq!(view.plan.as_deref(), Some("Google AI Pro"));
        assert_eq!(view.email.as_deref(), Some("sam@mail.example"));
        assert_eq!(view.fetched_at, Some(read_at));
        assert_eq!(
            view.notes,
            vec!["Gemini 5h and Claude/GPT 5h were reset since the last reading"]
        );
        assert_eq!(view.usage.expect("usage").limits.len(), 2);

        // A second round, and the next start, read the same file again.
        runtime.poll_round(&settings(), utc("2026-11-25T12:05:00Z"));
        let mut again = test_runtime(dir.path(), Api::default(), &dir.path().join("codex"));
        again.poll_round(&settings(), utc("2026-11-25T14:00:00Z"));
        let samples = google_samples(dir.path());
        assert_eq!(samples.len(), 1, "{samples:?}");
        assert_eq!(samples[0].t, read_at);
        assert_eq!(samples[0].src, Source::Statusline);
        assert_eq!(samples[0].account.acc, "sam@mail.example");
        assert_eq!(samples[0].account.org, GOOGLE_ORG);
        let limits: Vec<(LimitKind, Option<&str>, f64)> = samples[0]
            .l
            .iter()
            .map(|limit| (limit.k.clone(), limit.m.as_deref(), limit.p))
            .collect();
        assert_eq!(
            limits,
            vec![
                (LimitKind::WeeklyScoped, Some("Gemini"), 25.0),
                (LimitKind::Session, Some("Gemini"), 50.0),
                (LimitKind::WeeklyScoped, Some("Claude/GPT"), 25.0),
                (LimitKind::Session, Some("Claude/GPT"), 50.0),
            ]
        );
        let added = |event: &Event| matches!(&event.kind, EventKind::AccountAdded { .. });
        let events = google_events(dir.path());
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(added(&events[0]) && events[0].t == read_at, "{events:?}");
        let subscriptions = google_subscriptions(&app);
        assert_eq!(subscriptions.len(), 1);
        assert_eq!(subscriptions[0].abbr, "GO");
        assert_eq!(subscriptions[0].plan.as_deref(), Some("Google AI Pro"));

        let off = Settings {
            google_card: false,
            ..settings()
        };
        assert!(runtime.settings_saved(&off, now).is_empty());
        assert_eq!(runtime.settings_saved(&settings(), now).len(), 1);

        std::fs::write(app.google_file(), b"{").expect("a broken file");
        let view = only_view(runtime.poll_round(&settings(), now));
        assert!(view.error.expect("an error").contains("google.json"));
        assert_eq!(view.fetched_at, Some(read_at));
        assert!(runtime.poll_round(&off, now).is_empty());
    }

    /// With its card off a Google account is still recorded, as Codex's is; the
    /// plan `agy` names is kept current, and a second email is a second
    /// subscription that leaves the first one's price alone.
    #[test]
    fn google_is_recorded_while_its_card_is_off() {
        let dir = tempdir().expect("tempdir");
        let app = test_app(dir.path());
        let off = Settings {
            google_card: false,
            ..settings()
        };
        let mut runtime = test_runtime(dir.path(), Api::default(), &dir.path().join("codex"));
        let week = (0.75, "2026-11-30T07:50:00Z");
        let session = (0.5, "2026-11-25T14:00:00Z");

        google_says(&app, "2026-11-25T10:00:00Z", SAM, week, session);
        assert!(runtime
            .poll_round(&off, utc("2026-11-25T10:01:00Z"))
            .is_empty());
        assert_eq!(google_samples(dir.path()).len(), 1);

        let ultra = ("sam@mail.example", "Google AI Ultra");
        google_says(&app, "2026-11-25T10:10:00Z", ultra, week, session);
        runtime.poll_round(&off, utc("2026-11-25T10:11:00Z"));
        let changed = google_events(dir.path())
            .into_iter()
            .filter(|event| matches!(&event.kind, EventKind::PlanChanged { .. }))
            .count();
        assert_eq!(changed, 1);
        assert_eq!(
            google_subscriptions(&app)[0].plan.as_deref(),
            Some("Google AI Ultra")
        );

        let mut file = store::load_accounts(&app).expect("accounts.json");
        file.settings.currency = Some("EUR".to_string());
        file.provider_subscriptions[0].price = Some(22.0);
        file.provider_subscriptions[0].price_currency = Some("EUR".to_string());
        test_store(dir.path()).save(&file).expect("the price");
        let kim = ("kim@mail.example", "Google AI Pro");
        google_says(&app, "2026-11-25T10:20:00Z", kim, week, session);
        runtime.poll_round(&off, utc("2026-11-25T10:21:00Z"));
        let subscriptions = google_subscriptions(&app);
        let rows: Vec<(&str, &str, Option<f64>)> = subscriptions
            .iter()
            .map(|one| (one.account.acc.as_str(), one.abbr.as_str(), one.price))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("sam@mail.example", "GO", Some(22.0)),
                ("kim@mail.example", "G2", None)
            ]
        );
    }

    /// An unused limit's reset moves with the clock: no window ends by it.
    #[test]
    fn an_unused_google_limit_ends_no_window() {
        let dir = tempdir().expect("tempdir");
        let app = test_app(dir.path());
        let mut runtime = test_runtime(dir.path(), Api::default(), &dir.path().join("codex"));
        let first = utc("2026-11-25T10:00:00Z");
        // Every five minutes, and once more after `agy` was closed for longer
        // than a week: the limit nobody used had no window that could end.
        let rounds = (0..12).map(|step| first + chrono::Duration::minutes(5 * step));
        for at in rounds.chain([first + chrono::Duration::days(15)]) {
            let text = |time: DateTime<Utc>| time.to_rfc3339();
            google_says(
                &app,
                &text(at),
                SAM,
                (1.0, &text(at + chrono::Duration::days(7))),
                (1.0, &text(at + chrono::Duration::hours(5))),
            );
            runtime.poll_round(&settings(), at);
        }
        let windows = history(dir.path())
            .finished_windows(&Range::ALL, &Hosts::All)
            .expect("the windows");
        assert!(windows.records.is_empty(), "{:?}", windows.records);
        assert!(!google_samples(dir.path()).is_empty());
    }

    /// Before its first reading the Google card follows `agy`: none while it is
    /// not installed, Connect while its status line is not set, a quiet line
    /// once connected, and the reading as soon as one arrives.
    #[test]
    fn the_google_card_offers_connect_while_agy_is_not_connected() {
        let dir = tempdir().expect("tempdir");
        let app = test_app(dir.path());
        let now = utc("2026-11-25T12:00:00Z");
        let mut runtime = test_runtime(dir.path(), Api::default(), &dir.path().join("codex"));
        assert!(runtime.poll_round(&settings(), now).is_empty());

        let agy = test_agy(dir.path()).expect("agy");
        std::fs::create_dir_all(&agy.paths.dir).expect("agy's folder");
        std::fs::write(
            agy.paths.settings_file(),
            br#"{"model":"Gemini 4 Neon (High)"}"#,
        )
        .expect("agy's settings");
        let view = only_view(runtime.poll_round(&settings(), now));
        assert_eq!(view.provider, "google");
        assert!(view.can_connect);
        assert_eq!(view.notes, vec![AGY_NOT_CONNECTED]);
        assert!(view.usage.is_none() && view.error.is_none());

        providers::google::connect_agy(&agy).expect("connected");
        let view = only_view(runtime.changed(Provider::Google, &settings(), now));
        assert!(!view.can_connect);
        assert_eq!(view.notes, vec![AGY_CONNECTED]);

        let raw = serde_json::json!({
            "product": "antigravity", "email": "sam@mail.example", "plan_tier": "Pro",
            "quota": {"gemini-weekly": {"remaining_fraction": 0.75,
                                        "reset_time": "2026-11-30T07:50:32Z"}}
        });
        let feed = providers::google::feed_from_payload(&raw, now).expect("a feed");
        providers::google::write_if_due(&app, &feed).expect("the Google file");
        let view = only_view(runtime.changed(Provider::Google, &settings(), now));
        assert!(!view.can_connect);
        assert!(view.notes.is_empty());
        assert_eq!(view.email.as_deref(), Some("sam@mail.example"));

        let off = Settings {
            google_card: false,
            ..settings()
        };
        assert!(runtime.changed(Provider::Google, &off, now).is_empty());
    }

    /// A status line that runs something else is named, with no Connect.
    #[test]
    fn the_google_card_names_another_status_line() {
        let dir = tempdir().expect("tempdir");
        let now = utc("2026-11-25T12:00:00Z");
        let mut runtime = test_runtime(dir.path(), Api::default(), &dir.path().join("codex"));
        let agy = test_agy(dir.path()).expect("agy");
        std::fs::create_dir_all(&agy.paths.dir).expect("agy's folder");
        std::fs::write(
            agy.paths.settings_file(),
            br#"{"statusLine":{"type":"command","command":"bash ~/bin/agy-line.sh"}}"#,
        )
        .expect("agy's settings");
        let view = only_view(runtime.poll_round(&settings(), now));
        assert!(!view.can_connect);
        assert!(
            view.notes[0].contains("bash ~/bin/agy-line.sh"),
            "{:?}",
            view.notes
        );

        std::fs::write(agy.paths.settings_file(), b"{").expect("broken settings");
        let view = only_view(runtime.poll_round(&settings(), utc("2026-11-25T12:10:00Z")));
        assert!(view.error.expect("an error").contains("settings.json"));
    }

    fn write_auth(folder: &Path) {
        std::fs::create_dir_all(folder).expect("the Codex folder");
        std::fs::write(folder.join("auth.json"), AUTH).expect("auth.json");
    }

    /// A fake `ollama` program in `folder`, executable on Unix, named
    /// `ollama.exe` on Windows as [`paths::program_on_path`] looks for it.
    fn fake_program(folder: &Path) -> std::path::PathBuf {
        std::fs::create_dir_all(folder).expect("the program folder");
        let name = if cfg!(windows) {
            "ollama.exe"
        } else {
            "ollama"
        };
        let program = folder.join(name);
        std::fs::write(&program, b"#!/bin/sh\nexit 0\n").expect("the program");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
                .expect("the execute bit");
        }
        program
    }

    fn history(dir: &Path) -> HistoryDir {
        HistoryDir::at(&dir.join("history"), "atlas")
    }

    fn test_app(dir: &Path) -> AppPaths {
        AppPaths::at(&dir.join("data"))
    }

    /// `agy` at `<dir>/agy`: not installed until a test makes that folder.
    fn test_agy(dir: &Path) -> Result<Agy, String> {
        Ok(Agy {
            paths: AgyPaths::at(&dir.join("agy")),
            program: dir.join("bin").join("seatswap"),
        })
    }

    fn test_store(dir: &Path) -> Store {
        let app = test_app(dir);
        Store::new(app.clone(), Box::new(FileSecrets::new(app.secrets_dir())))
    }

    /// The opener a runtime gets in a test: a store with `FileSecrets` in the
    /// tempdir's secrets folder.
    fn test_store_opener(app: AppPaths) -> StoreOpener {
        Box::new(move || {
            Ok(Store::new(
                app.clone(),
                Box::new(FileSecrets::new(app.secrets_dir())),
            ))
        })
    }

    fn test_runtime(dir: &Path, api: Api, codex_home: &Path) -> ProvidersRuntime {
        let codex_home = codex_home.to_path_buf();
        test_runtime_with(
            dir,
            api,
            Box::new(move |_| Ok(CodexPaths::at(&codex_home))),
            same_settings(),
            Box::new(|_| {}),
        )
    }

    /// A settings lookup that answers the settings the request used: the tests
    /// that do not change anything during the request.
    fn same_settings() -> SettingsLookup {
        Box::new(|used| Ok(used.clone()))
    }

    fn test_runtime_with(
        dir: &Path,
        api: Api,
        codex_paths: CodexPathsLookup,
        settings_lookup: SettingsLookup,
        report: ReportError,
    ) -> ProvidersRuntime {
        test_runtime_with_path(
            dir,
            api,
            codex_paths,
            settings_lookup,
            report,
            OsString::new(),
        )
    }

    /// A runtime with the `PATH` value the test gives it: an empty one means
    /// no program is found there.
    fn test_runtime_with_path(
        dir: &Path,
        api: Api,
        codex_paths: CodexPathsLookup,
        settings_lookup: SettingsLookup,
        report: ReportError,
        path_var: OsString,
    ) -> ProvidersRuntime {
        test_runtime_with_app_path(
            dir,
            api,
            codex_paths,
            settings_lookup,
            report,
            test_app(dir),
            path_var,
        )
    }

    fn test_runtime_with_app(
        dir: &Path,
        api: Api,
        codex_paths: CodexPathsLookup,
        settings_lookup: SettingsLookup,
        report: ReportError,
        app: AppPaths,
    ) -> ProvidersRuntime {
        test_runtime_with_app_path(
            dir,
            api,
            codex_paths,
            settings_lookup,
            report,
            app,
            OsString::new(),
        )
    }

    fn test_runtime_with_app_path(
        dir: &Path,
        api: Api,
        codex_paths: CodexPathsLookup,
        settings_lookup: SettingsLookup,
        report: ReportError,
        app: AppPaths,
        path_var: OsString,
    ) -> ProvidersRuntime {
        let store_opener = test_store_opener(app.clone());
        ProvidersRuntime::new(
            Ok(history(dir)),
            api,
            None,
            app,
            Some(path_var),
            store_opener,
            codex_paths,
            test_agy(dir),
            settings_lookup,
            report,
            Arc::new(Mutex::new(PrintedWarnings::new())),
        )
    }

    /// A Codex lookup that honours the `codexHome` setting, as
    /// `CodexPaths::resolve` does.
    fn explicit_codex_paths() -> CodexPathsLookup {
        Box::new(|explicit| match explicit {
            Some(path) => Ok(CodexPaths::at(path)),
            None => Ok(CodexPaths::at(Path::new("no-explicit-codex-home"))),
        })
    }

    fn codex_api(base: &str) -> Api {
        Api::new().with_codex_url(&format!("{base}/backend-api/wham/usage"))
    }

    /// A Codex URL on a local port that has just closed: a test that expects no
    /// request can never reach chatgpt.com if it is wrong.
    fn offline_api() -> Api {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
        let url = format!("http://{}", listener.local_addr().expect("a local address"));
        drop(listener);
        Api::new().with_codex_url(&format!("{url}/backend-api/wham/usage"))
    }

    /// A local server that answers with `replies` in order (the last one again
    /// after that) and reports each request's path. It stops when `finish` sets
    /// the flag, or after a moment without a request.
    struct Fake {
        base: String,
        paths: Receiver<String>,
        /// Each request's `Authorization` header, in the same order as `paths`.
        authorizations: Receiver<Option<String>>,
        stop: Arc<AtomicBool>,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl Fake {
        fn start(replies: Vec<(u16, String)>) -> Fake {
            Fake::start_on(0, replies)
        }

        /// A server on `port`, so a test can leave that port closed for a few
        /// polls and then let the fourth one answer there.
        fn start_on(port: u16, replies: Vec<(u16, String)>) -> Fake {
            let listener = TcpListener::bind(("127.0.0.1", port)).expect("a local server");
            listener
                .set_nonblocking(true)
                .expect("a non-blocking listener");
            let base = format!("http://{}", listener.local_addr().expect("a local address"));
            let stop = Arc::new(AtomicBool::new(false));
            let thread_stop = Arc::clone(&stop);
            let (sender, receiver) = mpsc::channel();
            let (auth_sender, auth_receiver) = mpsc::channel();
            let thread = thread::spawn(move || {
                let mut served = 0usize;
                let mut deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    if thread_stop.load(Ordering::SeqCst) {
                        return;
                    }
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            stream.set_nonblocking(false).expect("a blocking stream");
                            let (path, authorization) = read_request(&stream);
                            let _ = sender.send(path);
                            let _ = auth_sender.send(authorization);
                            let (status, body) = replies
                                .get(served)
                                .cloned()
                                .or_else(|| replies.last().cloned())
                                .unwrap_or((200, String::new()));
                            served += 1;
                            write_reply(&mut stream, status, &body);
                            // `finish` stops the server; the deadline only ends
                            // a server no test finishes. It must outlast the
                            // work between two polls on a loaded machine.
                            deadline = Instant::now() + Duration::from_secs(10);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            if Instant::now() >= deadline {
                                return;
                            }
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => return,
                    }
                }
            });
            Fake {
                base,
                paths: receiver,
                authorizations: auth_receiver,
                stop,
                thread: Some(thread),
            }
        }

        fn finish(mut self) -> Vec<String> {
            self.stop_and_join();
            self.paths.try_iter().collect()
        }

        /// Every request's path and `Authorization` header, in order.
        fn finish_requests(mut self) -> (Vec<String>, Vec<Option<String>>) {
            self.stop_and_join();
            (
                self.paths.try_iter().collect(),
                self.authorizations.try_iter().collect(),
            )
        }

        fn stop_and_join(&mut self) {
            thread::sleep(Duration::from_millis(50));
            self.stop.store(true, Ordering::SeqCst);
            if let Some(thread) = self.thread.take() {
                thread.join().expect("the server thread");
            }
        }
    }

    /// One request's path and its `Authorization` header, when it has one.
    fn read_request(stream: &std::net::TcpStream) -> (String, Option<String>) {
        let mut reader = BufReader::new(stream.try_clone().expect("a stream clone"));
        let mut line = String::new();
        reader.read_line(&mut line).expect("the request line");
        let path = line
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_string();
        let mut authorization = None;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).expect("a header") == 0 {
                break;
            }
            if header == "\r\n" || header == "\n" {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                if name.eq_ignore_ascii_case("authorization") {
                    authorization = Some(value.trim().to_string());
                }
            }
        }
        (path, authorization)
    }

    fn write_reply(stream: &mut std::net::TcpStream, status: u16, body: &str) {
        let text = format!(
            "HTTP/1.1 {status} seatswap-test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(text.as_bytes()).expect("a reply");
    }

    fn codex_login(text: &str) -> CodexLogin {
        serde_json::from_str(text).expect("a Codex login")
    }

    fn account(acc: &str) -> AccountRef {
        AccountRef {
            acc: acc.to_string(),
            org: CODEX_ORG.to_string(),
        }
    }

    fn only_view(views: Vec<ProviderView>) -> ProviderView {
        assert_eq!(views.len(), 1, "one switched-on card is one view");
        views.into_iter().next().expect("one view")
    }

    /// R8: every poll saves the live Codex login, so a login Codex renewed — or
    /// the user just signed in with — is the one seatswap stores, and a new
    /// account id gets its subscription.
    #[test]
    fn the_live_codex_login_is_saved_at_each_poll() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![
            (200, PLUS_ANSWER.to_string()),
            (200, PLUS_ANSWER.to_string()),
            (200, PRO_ANSWER.to_string()),
            (200, PLUS_ANSWER.to_string()),
        ]);
        let api = codex_api(&server.base);
        let mut runtime = test_runtime(dir.path(), api, &codex_home);
        let store = test_store(dir.path());
        let live = account(LIVE_ACCOUNT_ID);

        only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z")));
        let saved = store
            .secrets()
            .get_codex(&providers::codex::secret_id(&live))
            .expect("the stored copy")
            .expect("the live login is saved");
        assert_eq!(saved, codex_login(AUTH));
        let file = store.load().expect("accounts.json");
        let subscription = file
            .provider_subscription(&live)
            .expect("the live login's subscription");
        assert_eq!(subscription.abbr, "OA");
        assert_eq!(subscription.plan.as_deref(), Some("Plus"));

        // Codex renewed the login in place: the next poll saves the new copy.
        std::fs::write(codex_home.join("auth.json"), AUTH_RENEWED).expect("the renewed auth.json");
        only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:05:00Z")));
        let saved = store
            .secrets()
            .get_codex(&providers::codex::secret_id(&live))
            .expect("the stored copy")
            .expect("the renewed login is saved");
        assert_eq!(saved, codex_login(AUTH_RENEWED));

        // The user signed in with another account: it is saved and gets its own
        // subscription, beside the one the first login has.
        std::fs::write(codex_home.join("auth.json"), AUTH_OTHER_ACCOUNT)
            .expect("the other account's auth.json");
        only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:10:00Z")));
        let other = account(SAVED_ACCOUNT_ID);
        let saved = store
            .secrets()
            .get_codex(&providers::codex::secret_id(&other))
            .expect("the stored copy")
            .expect("the other login is saved");
        assert_eq!(saved, codex_login(AUTH_OTHER_ACCOUNT));
        let file = store.load().expect("accounts.json");
        let subscription = file
            .provider_subscription(&other)
            .expect("the new account id's subscription");
        assert_eq!(subscription.abbr, "O2", "OA is taken by the first login");
        assert_eq!(subscription.plan.as_deref(), Some("Pro"));

        let logins = runtime.codex_logins();
        assert_eq!(logins.len(), 2, "one row per saved login");
        assert_eq!(logins[0].account, other);
        assert!(logins[0].live, "the live login comes first");
        assert_eq!(logins[0].abbr, "O2");
        assert_eq!(logins[0].plan.as_deref(), Some("Pro"));
        assert_eq!(logins[1].account, live);
        assert!(!logins[1].live);
        assert_eq!(logins[1].abbr, "OA");
        assert_eq!(logins[1].state, CodexLoginState::Ok);
        let _ = server.finish();
    }

    /// A save that fails (a login without `refresh_token`, a locked keyring)
    /// must not blank the card: the live login's usage is read anyway, the live
    /// row says the login is not saved, and the error is reported once. Saved
    /// logins are still asked.
    #[test]
    fn a_login_that_cannot_be_saved_still_shows_its_usage_and_says_so() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        std::fs::create_dir_all(&codex_home).expect("the Codex folder");
        let mut auth: serde_json::Value = serde_json::from_str(AUTH).expect("auth.json");
        auth["tokens"]
            .as_object_mut()
            .expect("tokens")
            .remove("refresh_token");
        std::fs::write(codex_home.join("auth.json"), auth.to_string()).expect("auth.json");

        let store = test_store(dir.path());
        let other = account(SAVED_ACCOUNT_ID);
        store
            .secrets()
            .set_codex(
                &providers::codex::secret_id(&other),
                &codex_login(SAVED_AUTH),
            )
            .expect("the saved copy");
        let mut file = store.load().expect("accounts.json");
        file.provider_subscriptions.push(ProviderSubscription {
            account: other.clone(),
            label: "OpenAI".to_string(),
            abbr: "OA2".to_string(),
            color: "#db2777".to_string(),
            plan: Some("Pro".to_string()),
            price: None,
            price_currency: None,
        });
        store.save(&file).expect("accounts.json");

        let server = Fake::start(vec![
            (200, PLUS_ANSWER.to_string()),
            (200, PRO_ANSWER.to_string()),
        ]);
        let (reported, received) = mpsc::channel();
        let report: ReportError = Box::new(move |text| {
            let _ = reported.send(text.to_string());
        });
        let lookup_home = codex_home.clone();
        let codex_paths: CodexPathsLookup = Box::new(move |_| Ok(CodexPaths::at(&lookup_home)));
        let mut runtime = test_runtime_with(
            dir.path(),
            codex_api(&server.base),
            codex_paths,
            same_settings(),
            report,
        );
        let view = only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z")));
        let paths = server.finish();
        assert_eq!(paths.len(), 2, "the live and the saved login are asked");
        assert_eq!(view.error, None, "the failed save is not the card's error");
        assert!(
            view.usage.is_some(),
            "the card keeps the live login's usage"
        );
        assert_eq!(view.plan.as_deref(), Some("Plus"));

        let logins = runtime.codex_logins();
        assert_eq!(logins.len(), 2, "the saved login is still listed");
        let live = logins
            .iter()
            .find(|login| login.live)
            .expect("the live row");
        assert_eq!(live.state, CodexLoginState::Ok);
        assert!(live.usage.is_some(), "the live row keeps its usage");
        assert_eq!(
            live.message.as_deref(),
            Some("This login is not saved: Unexpected answer: the Codex login lacks refresh_token")
        );
        assert!(
            logins
                .iter()
                .any(|login| !login.live && login.state == CodexLoginState::Ok),
            "the saved login was polled as before"
        );
        assert_eq!(
            received.try_iter().collect::<Vec<String>>(),
            vec!["Unexpected answer: the Codex login lacks refresh_token".to_string()],
            "the save error is reported once"
        );
    }

    /// R8: a copy the save created gets its subscription at once, with no plan
    /// until a reading names one, even when the usage read that round failed.
    #[test]
    fn a_saved_copy_without_a_reading_gets_its_subscription() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![(500, "the usage service is unavailable".to_string())]);
        let mut runtime = test_runtime(dir.path(), codex_api(&server.base), &codex_home);

        let view = only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z")));
        let _ = server.finish();
        assert!(view.error.is_some(), "the reading itself failed");

        let store = test_store(dir.path());
        let live = account(LIVE_ACCOUNT_ID);
        let saved = store
            .secrets()
            .get_codex(&providers::codex::secret_id(&live))
            .expect("the stored copy")
            .expect("the login was saved");
        assert_eq!(saved, codex_login(AUTH));
        let file = store.load().expect("accounts.json");
        let subscription = file
            .provider_subscription(&live)
            .expect("a saved copy has its subscription");
        assert_eq!(subscription.abbr, "OA");
        assert_eq!(
            subscription.plan, None,
            "no reading named a plan this round"
        );
    }

    /// Spec §5: `codex login` with another account while the app runs changes
    /// the live login outside seatswap and writes the one `providerSwitch`. The
    /// first live login the app ever sees writes nothing.
    #[test]
    fn a_live_login_change_outside_seatswap_writes_a_provider_switch() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![
            (200, PLUS_ANSWER.to_string()),
            (200, PRO_ANSWER.to_string()),
        ]);
        let mut runtime = test_runtime(dir.path(), codex_api(&server.base), &codex_home);

        runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z"));
        assert!(
            provider_switches(dir.path()).is_empty(),
            "the first live login seen writes nothing"
        );

        std::fs::write(codex_home.join("auth.json"), AUTH_OTHER_ACCOUNT)
            .expect("the other account's auth.json");
        runtime.poll_round(&codex_on(), utc("2026-11-14T09:05:00Z"));
        let _ = server.finish();

        assert_eq!(
            provider_switches(dir.path()),
            vec![EventKind::ProviderSwitch {
                from: Some(account(LIVE_ACCOUNT_ID)),
                to: account(SAVED_ACCOUNT_ID),
                by: By::User,
            }]
        );
    }

    /// Spec §5: at the app's first round the previous live login is this host's
    /// last `providerSwitch` `to`, so a `codex login` while the app was off still
    /// writes the switch from the login the app last knew.
    #[test]
    fn a_first_round_takes_the_last_provider_switch_as_its_previous_login() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let recorder = Recorder::new(history(dir.path()));
        ops::record_provider_switch(
            &recorder,
            Some(account(LIVE_ACCOUNT_ID)),
            account(SAVED_ACCOUNT_ID),
            utc("2026-11-14T08:00:00Z"),
        )
        .expect("the last switch");

        let server = Fake::start(vec![(200, PLUS_ANSWER.to_string())]);
        let mut runtime = test_runtime(dir.path(), codex_api(&server.base), &codex_home);
        runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z"));
        let _ = server.finish();

        let switches = provider_switches(dir.path());
        assert_eq!(switches.len(), 2, "{switches:?}");
        assert_eq!(
            switches[1],
            EventKind::ProviderSwitch {
                from: Some(account(SAVED_ACCOUNT_ID)),
                to: account(LIVE_ACCOUNT_ID),
                by: By::User,
            }
        );
    }

    /// A switch seatswap made itself (the CLI or the window) already wrote its
    /// `providerSwitch`; the poll that then sees the new live login writes no
    /// second one.
    #[test]
    fn seatswaps_own_switch_is_not_written_again_by_the_poll() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![
            (200, PLUS_ANSWER.to_string()),
            (200, PRO_ANSWER.to_string()),
        ]);
        let mut runtime = test_runtime(dir.path(), codex_api(&server.base), &codex_home);
        runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z"));

        // Another seatswap process switched: it wrote auth.json and its event.
        std::fs::write(codex_home.join("auth.json"), AUTH_OTHER_ACCOUNT)
            .expect("the other account's auth.json");
        let recorder = Recorder::new(history(dir.path()));
        ops::record_provider_switch(
            &recorder,
            Some(account(LIVE_ACCOUNT_ID)),
            account(SAVED_ACCOUNT_ID),
            utc("2026-11-14T09:02:00Z"),
        )
        .expect("the switch's own event");
        runtime.poll_round(&codex_on(), utc("2026-11-14T09:05:00Z"));
        let _ = server.finish();

        assert_eq!(
            provider_switches(dir.path()).len(),
            1,
            "only the switch's own event: {:?}",
            provider_switches(dir.path())
        );
    }

    /// A login seen for the first time with a reading gets one `accountAdded`
    /// carrying the reading's plan, and no `planChanged` from no plan to it.
    #[test]
    fn a_new_login_with_a_reading_writes_its_plan_once() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![(200, PLUS_ANSWER.to_string())]);
        let mut runtime = test_runtime(dir.path(), codex_api(&server.base), &codex_home);
        runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z"));
        let _ = server.finish();

        let history = history(dir.path());
        let read = history
            .read::<Event>(&Range::ALL, &Hosts::One(history.host().to_string()))
            .expect("the events are read");
        let kinds: Vec<EventKind> = read
            .records
            .into_iter()
            .map(|hosted| hosted.record.kind)
            .collect();
        assert!(
            kinds.iter().any(|kind| matches!(kind,
                EventKind::AccountAdded { account: added, plan } if added == &account(LIVE_ACCOUNT_ID)
                    && plan.as_deref() == Some("Plus"))),
            "{kinds:?}"
        );
        assert!(
            !kinds
                .iter()
                .any(|kind| matches!(kind, EventKind::PlanChanged { .. })),
            "{kinds:?}"
        );
    }

    /// The `providerSwitch` events this host wrote, oldest first.
    fn provider_switches(dir: &Path) -> Vec<EventKind> {
        let history = history(dir);
        let read = history
            .read::<Event>(&Range::ALL, &Hosts::One(history.host().to_string()))
            .expect("the events are read");
        read.records
            .into_iter()
            .filter_map(|hosted| match hosted.record.kind {
                kind @ EventKind::ProviderSwitch { .. } => Some(kind),
                _ => None,
            })
            .collect()
    }

    /// R8: every saved Codex login is asked with its own stored token, never
    /// with the live one's, and the pop-up lists each with its own plan.
    #[test]
    fn every_saved_codex_login_is_polled_with_its_own_token() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let store = test_store(dir.path());
        let live = account(LIVE_ACCOUNT_ID);
        let other = account(SAVED_ACCOUNT_ID);
        store
            .secrets()
            .set_codex(
                &providers::codex::secret_id(&other),
                &codex_login(SAVED_AUTH),
            )
            .expect("the saved copy");
        let mut file = store.load().expect("accounts.json");
        file.provider_subscriptions.push(ProviderSubscription {
            account: other.clone(),
            label: "OpenAI".to_string(),
            abbr: "OA2".to_string(),
            color: "#db2777".to_string(),
            plan: Some("Pro".to_string()),
            price: None,
            price_currency: None,
        });
        store.save(&file).expect("accounts.json");

        let server = Fake::start(vec![
            (200, PLUS_ANSWER.to_string()),
            (200, PRO_ANSWER.to_string()),
        ]);
        let mut runtime = test_runtime(dir.path(), codex_api(&server.base), &codex_home);
        let view = only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z")));
        let (paths, authorizations) = server.finish_requests();

        assert_eq!(view.error, None);
        assert_eq!(
            view.plan.as_deref(),
            Some("Plus"),
            "the card is the live login"
        );
        assert_eq!(
            paths,
            vec![
                "/backend-api/wham/usage".to_string(),
                "/backend-api/wham/usage".to_string()
            ],
            "the live login and the saved one are each asked once"
        );
        assert_eq!(
            authorizations,
            vec![
                Some("Bearer eyJhbGciOi.access.sig".to_string()),
                Some("Bearer eyJhbGciOi.saved.sig".to_string())
            ],
            "the saved login is asked with its own token"
        );

        let logins = runtime.codex_logins();
        assert_eq!(logins.len(), 2, "one row per saved login");
        assert_eq!(logins[0].account, live);
        assert!(logins[0].live);
        assert_eq!(logins[0].abbr, "OA");
        assert_eq!(logins[0].plan.as_deref(), Some("Plus"));
        assert_eq!(logins[0].state, CodexLoginState::Ok);
        assert!(logins[0].usage.is_some());
        assert_eq!(logins[1].account, other);
        assert!(!logins[1].live);
        assert_eq!(logins[1].abbr, "OA2");
        assert_eq!(logins[1].plan.as_deref(), Some("Pro"));
        assert_eq!(logins[1].state, CodexLoginState::Ok);
        assert!(logins[1].usage.is_some());
        assert_eq!(logins[1].message, None);

        // When both the card and the Codex tray gauge are switched off, no
        // rows are kept, but a login that is still found is polled whatever the
        // card switch (R6): this round asks the live and the saved login once
        // more.
        let mut off = codex_on();
        off.codex_card = false;
        for gauge in &mut off.tray_gauges {
            if gauge.provider == TrayProvider::Codex {
                gauge.enabled = false;
            }
        }
        let server = Fake::start(vec![
            (200, PLUS_ANSWER.to_string()),
            (200, PRO_ANSWER.to_string()),
        ]);
        runtime.api = codex_api(&server.base);
        assert!(runtime
            .poll_round(&off, utc("2026-11-14T09:05:00Z"))
            .is_empty());
        let paths = server.finish();
        assert_eq!(
            paths,
            vec![
                "/backend-api/wham/usage".to_string(),
                "/backend-api/wham/usage".to_string()
            ],
            "the found logins are still polled with the card off"
        );
        assert!(
            runtime.codex_logins().is_empty(),
            "the rows are gone while the card is off"
        );
    }

    /// A Codex login and its saved copy, with the copy's subscription: the
    /// world of the readings-file tests.
    fn a_saved_codex_login(dir: &Path) -> (Store, AccountRef) {
        let store = test_store(dir);
        let other = account(SAVED_ACCOUNT_ID);
        store
            .secrets()
            .set_codex(
                &providers::codex::secret_id(&other),
                &codex_login(SAVED_AUTH),
            )
            .expect("the saved copy");
        let mut file = store.load().expect("accounts.json");
        file.provider_subscriptions.push(ProviderSubscription {
            account: other.clone(),
            label: "OpenAI".to_string(),
            abbr: "OA2".to_string(),
            color: "#db2777".to_string(),
            plan: Some("Pro".to_string()),
            price: None,
            price_currency: None,
        });
        store.save(&file).expect("accounts.json");
        (store, other)
    }

    /// Every login the thread reads goes into `provider-readings.json`, card
    /// on or off: here the Codex card is off but its login is found, and the
    /// Ollama card is on.
    #[test]
    fn the_readings_file_holds_every_login_read_whatever_the_cards() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        a_saved_codex_login(dir.path());
        let server = Fake::start(vec![
            (200, PLUS_ANSWER.to_string()),
            (200, PRO_ANSWER.to_string()),
            (200, BALANCE.to_string()),
            (200, USAGE_ANSWER.to_string()),
        ]);
        let mut runtime = test_runtime(dir.path(), codex_api(&server.base), &codex_home);
        let settings = Settings {
            ollama_card: true,
            ollama_url: server.base.clone(),
            ..settings()
        };
        let at = utc("2026-11-14T09:00:00Z");
        runtime.poll_round(&settings, at);
        server.finish();

        let readings = Readings::load(&test_app(dir.path())).expect("the readings file");
        let rows: Vec<_> = readings
            .logins
            .iter()
            .map(|login| {
                let week = login
                    .usage
                    .as_ref()
                    .and_then(|usage| usage.weekly_all())
                    .map(|limit| limit.percent);
                (
                    login.account.acc.as_str(),
                    login.email.as_deref(),
                    login.plan.as_deref(),
                    login.live,
                    login.at,
                    week,
                )
            })
            .collect();
        assert_eq!(
            rows,
            vec![
                (
                    LIVE_ACCOUNT_ID,
                    Some("sam@mail.example"),
                    Some("Plus"),
                    true,
                    Some(at),
                    Some(48.0)
                ),
                (
                    SAVED_ACCOUNT_ID,
                    Some("sam@mail.example"),
                    Some("Pro"),
                    false,
                    Some(at),
                    Some(20.0)
                ),
                (providers::OLLAMA_ORG, None, None, false, Some(at), None),
            ]
        );
        let ollama = &readings.logins[2];
        assert_eq!(
            ollama.credits.as_ref().map(|credits| credits.left),
            Some(212.4)
        );
        assert_eq!(ollama.spend_24h, Some(3.18));
    }

    /// A saved login that has ended stays in the file, marked and without
    /// numbers; once its copy is forgotten it leaves the file.
    #[test]
    fn an_ended_login_is_marked_and_a_forgotten_one_leaves_the_readings_file() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let (store, other) = a_saved_codex_login(dir.path());
        let server = Fake::start(vec![
            (200, PLUS_ANSWER.to_string()),
            (401, String::new()),
            (400, String::new()),
            (200, PLUS_ANSWER.to_string()),
        ]);
        let api =
            codex_api(&server.base).with_codex_token_url(&format!("{}/oauth/token", server.base));
        let mut runtime = test_runtime(dir.path(), api, &codex_home);
        let app = test_app(dir.path());
        runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z"));
        let readings = Readings::load(&app).expect("the readings file");
        let ended = readings
            .logins
            .iter()
            .find(|login| login.account == other)
            .expect("the ended login");
        assert!(ended.ended);
        assert_eq!((ended.at, ended.usage.as_ref()), (None, None));

        providers::codex::forget(&app, store.secrets(), &other).expect("forgotten");
        runtime.poll_round(&codex_on(), utc("2026-11-14T09:05:00Z"));
        server.finish();
        let left: Vec<String> = Readings::load(&app)
            .expect("the readings file")
            .logins
            .into_iter()
            .map(|login| login.account.acc)
            .collect();
        assert_eq!(left, vec![LIVE_ACCOUNT_ID.to_string()]);
    }

    /// The file is written only when a reading changed it, and a file that
    /// cannot be written is reported, not dropped in silence.
    #[test]
    fn the_readings_file_is_written_on_a_change_and_a_failed_write_is_reported() {
        let dir = tempdir().expect("tempdir");
        let server = Fake::start(vec![
            (200, BALANCE.to_string()),
            (200, USAGE_ANSWER.to_string()),
            (200, BALANCE.to_string()),
            (200, USAGE_ANSWER.to_string()),
        ]);
        let (sender, reports) = mpsc::channel();
        let mut runtime = test_runtime_with(
            dir.path(),
            codex_api(&server.base),
            explicit_codex_paths(),
            same_settings(),
            Box::new(move |text: &str| {
                let _ = sender.send(text.to_string());
            }),
        );
        let settings = Settings {
            ollama_card: true,
            ollama_url: server.base.clone(),
            ..settings()
        };
        let app = test_app(dir.path());
        let file = app.provider_readings_file();
        runtime.poll_round(&settings, utc("2026-11-14T09:00:00Z"));
        assert!(file.is_file(), "the first reading writes the file");

        // The pop-up opens within the minute: nothing is polled, nothing
        // changed, so the file is not written again.
        std::fs::remove_file(&file).expect("removed");
        runtime.opened(&settings, utc("2026-11-14T09:00:30Z"));
        assert!(!file.exists(), "an unchanged reading wrote the file");

        // A folder where the file belongs: the next reading cannot be written.
        std::fs::create_dir(&file).expect("a folder in the file's place");
        runtime.poll_round(&settings, utc("2026-11-14T09:05:00Z"));
        server.finish();
        let reported: Vec<String> = reports.try_iter().collect();
        assert!(
            reported
                .iter()
                .any(|text| text.contains("provider-readings.json")),
            "{reported:?}"
        );
    }

    /// The live row carries the worker's removal sentence in the snapshot, so
    /// Settings shows it without a second copy; a saved row carries none.
    #[test]
    fn only_the_live_codex_row_carries_the_remove_sentence() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let store = test_store(dir.path());
        let other = account(SAVED_ACCOUNT_ID);
        store
            .secrets()
            .set_codex(
                &providers::codex::secret_id(&other),
                &codex_login(SAVED_AUTH),
            )
            .expect("the saved copy");
        let mut file = store.load().expect("accounts.json");
        file.provider_subscriptions.push(ProviderSubscription {
            account: other.clone(),
            label: "OpenAI".to_string(),
            abbr: "OA2".to_string(),
            color: "#db2777".to_string(),
            plan: Some("Pro".to_string()),
            price: None,
            price_currency: None,
        });
        store.save(&file).expect("accounts.json");

        let server = Fake::start(vec![
            (200, PLUS_ANSWER.to_string()),
            (200, PRO_ANSWER.to_string()),
        ]);
        let mut runtime = test_runtime(dir.path(), codex_api(&server.base), &codex_home);
        runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z"));
        let _ = server.finish();

        let logins = runtime.codex_logins();
        assert_eq!(logins.len(), 2, "{logins:?}");
        let live = logins
            .iter()
            .find(|login| login.live)
            .expect("the live row");
        assert_eq!(
            live.remove_note.as_deref(),
            Some(providers::codex::LIVE_LOGIN_REMOVE)
        );
        let saved = logins
            .iter()
            .find(|login| !login.live)
            .expect("the saved row");
        assert_eq!(saved.remove_note, None);
    }

    /// R8: a login whose renewal failed is `expired` with the error's text and
    /// is not asked again at every poll; a new stored copy — the user signed in
    /// again — is asked at the next round.
    #[test]
    fn a_login_whose_renewal_failed_is_not_asked_again_until_its_copy_changes() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let store = test_store(dir.path());
        let other = account(SAVED_ACCOUNT_ID);
        store
            .secrets()
            .set_codex(
                &providers::codex::secret_id(&other),
                &codex_login(SAVED_AUTH),
            )
            .expect("the saved copy");
        let mut file = store.load().expect("accounts.json");
        file.provider_subscriptions.push(ProviderSubscription {
            account: other.clone(),
            label: "OpenAI".to_string(),
            abbr: "OA2".to_string(),
            color: "#db2777".to_string(),
            plan: Some("Pro".to_string()),
            price: None,
            price_currency: None,
        });
        store.save(&file).expect("accounts.json");

        // Round one: the live login; then the saved one, whose access token is
        // dead (401) and whose refresh token is dead too (400). Round two: the
        // live login only.
        let server = Fake::start(vec![
            (200, PLUS_ANSWER.to_string()),
            (401, String::new()),
            (400, String::new()),
            (200, PLUS_ANSWER.to_string()),
        ]);
        let api =
            codex_api(&server.base).with_codex_token_url(&format!("{}/oauth/token", server.base));
        let mut runtime = test_runtime(dir.path(), api, &codex_home);
        only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z")));
        let expired_row = |runtime: &ProvidersRuntime| {
            runtime
                .codex_logins()
                .into_iter()
                .find(|login| login.account == other)
                .expect("the saved login's row")
        };
        let expired = expired_row(&runtime);
        assert_eq!(expired.state, CodexLoginState::Expired);
        assert_eq!(
            expired.message.as_deref(),
            Some("Sign in again with codex login.")
        );
        assert!(expired.usage.is_none());

        runtime.poll_round(&codex_on(), utc("2026-11-14T09:05:00Z"));
        let (paths, _) = server.finish_requests();
        assert_eq!(
            paths.len(),
            4,
            "the dead login was asked once, not at the second poll: {paths:?}"
        );
        assert_eq!(expired_row(&runtime).state, CodexLoginState::Expired);

        // The user signed in again and the new copy is saved: the next round
        // asks it again and it is OK.
        let signed_in_again = SAVED_AUTH.replace("eyJhbGciOi.saved.sig", "eyJhbGciOi.signedin.sig");
        store
            .secrets()
            .set_codex(
                &providers::codex::secret_id(&other),
                &codex_login(&signed_in_again),
            )
            .expect("the new copy");
        let server = Fake::start(vec![
            (200, PLUS_ANSWER.to_string()),
            (200, PRO_ANSWER.to_string()),
        ]);
        runtime.api = codex_api(&server.base);
        runtime.poll_round(&codex_on(), utc("2026-11-14T09:10:00Z"));
        let (paths, authorizations) = server.finish_requests();
        assert_eq!(paths.len(), 2, "the new copy is asked again: {paths:?}");
        assert_eq!(
            authorizations[1],
            Some("Bearer eyJhbGciOi.signedin.sig".to_string()),
            "the new copy's own token"
        );
        let row = expired_row(&runtime);
        assert_eq!(row.state, CodexLoginState::Ok);
        assert_eq!(row.message, None);
        assert!(row.usage.is_some());
    }

    /// B1: a store that could not be opened is not written off for the whole
    /// run. The first round shows its error; the next round opens it again and
    /// reads Codex.
    #[test]
    fn a_store_that_failed_to_open_is_opened_again_at_the_next_round() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![(200, PLUS_ANSWER.to_string())]);
        let api = codex_api(&server.base);
        let app = test_app(dir.path());
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let opener_app = app.clone();
        let opener_attempts = Arc::clone(&attempts);
        let opener: StoreOpener = Box::new(move || {
            let attempt = opener_attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if attempt == 0 {
                Err("the store could not be opened: accounts.json is corrupt".to_string())
            } else {
                Ok(Store::new(
                    opener_app.clone(),
                    Box::new(FileSecrets::new(opener_app.secrets_dir())),
                ))
            }
        });
        let folder = codex_home.clone();
        let mut runtime = ProvidersRuntime::new(
            Ok(history(dir.path())),
            api,
            None,
            app,
            Some(OsString::new()),
            opener,
            Box::new(move |_| Ok(CodexPaths::at(&folder))),
            test_agy(dir.path()),
            same_settings(),
            Box::new(|_| {}),
            Arc::new(Mutex::new(PrintedWarnings::new())),
        );

        let first = only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z")));
        assert_eq!(
            first.error.as_deref(),
            Some("the store could not be opened: accounts.json is corrupt")
        );
        assert_eq!(
            attempts.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the first round tried the open once"
        );

        let second = only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:05:00Z")));
        let paths = server.finish();
        assert_eq!(
            attempts.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "the next round opened the store again"
        );
        assert_eq!(second.error, None, "the card reads Codex after the open");
        assert!(second.usage.is_some());
        assert_eq!(
            paths,
            vec!["/backend-api/wham/usage".to_string()],
            "only the round after the open asked Codex"
        );
    }

    /// B2: while the live login cannot be read, the round does not know which
    /// saved login is live, so it asks none of them; their rows keep the last
    /// values and state.
    #[test]
    fn no_saved_login_is_asked_while_the_live_login_is_unknown() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let store = test_store(dir.path());
        let other = account(SAVED_ACCOUNT_ID);
        store
            .secrets()
            .set_codex(
                &providers::codex::secret_id(&other),
                &codex_login(SAVED_AUTH),
            )
            .expect("the saved copy");
        let mut file = store.load().expect("accounts.json");
        file.provider_subscriptions.push(ProviderSubscription {
            account: other.clone(),
            label: "OpenAI".to_string(),
            abbr: "OA2".to_string(),
            color: "#db2777".to_string(),
            plan: Some("Pro".to_string()),
            price: None,
            price_currency: None,
        });
        store.save(&file).expect("accounts.json");

        let server = Fake::start(vec![
            (200, PLUS_ANSWER.to_string()),
            (200, PRO_ANSWER.to_string()),
        ]);
        let mut runtime = test_runtime(dir.path(), codex_api(&server.base), &codex_home);
        only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z")));
        let (paths, _) = server.finish_requests();
        assert_eq!(paths.len(), 2, "the live and the saved login were asked");
        let before = runtime.codex_logins();
        assert_eq!(before.len(), 2, "both rows were read");

        // Codex's login is now kept in the keyring: sync_live cannot tell which
        // account is live, so no saved login is asked and none is renewed.
        std::fs::write(
            codex_home.join("auth.json"),
            r#"{"auth_mode":"chatgpt","tokens":null}"#,
        )
        .expect("the keyring-shaped auth.json");
        let server = Fake::start(vec![]);
        runtime.api = codex_api(&server.base);
        let view = only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:05:00Z")));
        let paths = server.finish();

        assert!(paths.is_empty(), "a saved login was asked: {paths:?}");
        assert!(
            view.error
                .as_deref()
                .is_some_and(|text| text.contains("system keyring")),
            "the card does not say why the live login is unknown: {:?}",
            view.error
        );
        assert_eq!(
            runtime.codex_logins(),
            before,
            "the rows keep their last values and state"
        );
    }

    #[test]
    fn a_card_that_is_off_makes_no_request_and_reads_no_file() {
        let dir = tempdir().expect("tempdir");
        // A folder where auth.json is a directory: reading it would fail and
        // still make a card, so an empty list proves the file was not read.
        let codex_home = dir.path().join("codex");
        std::fs::create_dir_all(codex_home.join("auth.json")).expect("the folder");
        let server = Fake::start(vec![(200, PLUS_ANSWER.to_string())]);
        let api = codex_api(&server.base);
        let mut runtime = test_runtime(dir.path(), api, &codex_home);
        // The default Ollama URL is this machine's real server; point it at the
        // test server so a broken off-rule is a request the test sees.
        let both_off = Settings {
            ollama_url: server.base.clone(),
            ..settings()
        };

        let views = runtime.poll_round(&both_off, utc("2026-11-14T09:00:00Z"));

        assert!(views.is_empty(), "both cards are off");
        let paths = server.finish();
        assert!(
            paths.is_empty(),
            "a card that is off sent a request: {paths:?}"
        );
    }

    /// R6: Codex is found when its `auth.json` exists, whatever the card
    /// switch. It is polled, its reading is recorded and its subscription is
    /// created; the card stays off, so the snapshot shows no card.
    #[test]
    fn codex_is_polled_when_its_login_file_exists_with_the_card_off() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![(200, PLUS_ANSWER.to_string())]);
        let mut runtime = test_runtime(dir.path(), codex_api(&server.base), &codex_home);
        let settings = Settings {
            ollama_url: server.base.clone(),
            ..settings()
        };

        let views = runtime.poll_round(&settings, utc("2026-11-14T09:00:00Z"));
        let paths = server.finish();

        assert!(
            views.is_empty(),
            "the card is off, so there is no card to show: {views:?}"
        );
        assert_eq!(
            paths,
            vec!["/backend-api/wham/usage".to_string()],
            "the found Codex login was not polled with the card off"
        );
        let samples = history(dir.path())
            .read::<Sample>(&Range::ALL, &Hosts::All)
            .expect("the samples");
        assert_eq!(
            samples.records.len(),
            1,
            "the found login's reading was not recorded"
        );
        let file = test_store(dir.path()).load().expect("accounts.json");
        assert!(
            file.provider_subscription(&account(LIVE_ACCOUNT_ID))
                .is_some(),
            "the first reading did not create the subscription"
        );
    }

    /// R6: Ollama is found when the `ollama` program is in a folder of `PATH`,
    /// whatever the card switch. It is polled, its reading is recorded and its
    /// subscription is created; the card stays off.
    #[test]
    fn ollama_is_polled_when_its_program_is_on_the_path_with_the_card_off() {
        let dir = tempdir().expect("tempdir");
        let bin = dir.path().join("bin");
        fake_program(&bin);
        let path_var = std::env::join_paths([bin.as_path()]).expect("a PATH value");
        let server = Fake::start(vec![
            (200, BALANCE.to_string()),
            (200, USAGE_ANSWER.to_string()),
        ]);
        let mut runtime = test_runtime_with_path(
            dir.path(),
            codex_api(&server.base),
            explicit_codex_paths(),
            same_settings(),
            Box::new(|_| {}),
            path_var,
        );
        let settings = Settings {
            ollama_url: server.base.clone(),
            ..settings()
        };

        let views = runtime.poll_round(&settings, utc("2026-11-14T09:00:00Z"));
        let paths = server.finish();

        assert!(
            views.is_empty(),
            "the card is off, so there is no card to show: {views:?}"
        );
        assert_eq!(
            paths,
            vec![
                "/api/balance".to_string(),
                "/api/usage?range=24h".to_string()
            ],
            "the Ollama program on PATH was not polled with the card off"
        );
        let samples = history(dir.path())
            .read::<Sample>(&Range::ALL, &Hosts::All)
            .expect("the samples");
        assert_eq!(samples.records.len(), 1, "the reading was not recorded");
        assert_eq!(samples.records[0].record.account.org, "ollama");
        let file = test_store(dir.path()).load().expect("accounts.json");
        let ollama = AccountRef {
            acc: providers::OLLAMA_ORG.to_string(),
            org: providers::OLLAMA_ORG.to_string(),
        };
        assert!(
            file.provider_subscription(&ollama).is_some(),
            "the first reading did not create the subscription"
        );
    }

    /// R6: neither provider is found, so nothing is read and no request is
    /// sent, exactly as today with both cards off.
    #[test]
    fn nothing_is_read_when_neither_is_found() {
        let dir = tempdir().expect("tempdir");
        // A folder where auth.json is a directory: `is_file` is false, so
        // Codex is not found.
        let codex_home = dir.path().join("codex");
        std::fs::create_dir_all(codex_home.join("auth.json")).expect("the folder");
        let server = Fake::start(vec![(200, PLUS_ANSWER.to_string())]);
        let mut runtime = test_runtime(dir.path(), codex_api(&server.base), &codex_home);
        let settings = Settings {
            ollama_url: server.base.clone(),
            ..settings()
        };

        let views = runtime.poll_round(&settings, utc("2026-11-14T09:00:00Z"));
        let paths = server.finish();

        assert!(views.is_empty(), "nothing found, so there is no card");
        assert!(
            paths.is_empty(),
            "nothing found, but a request was sent: {paths:?}"
        );
        let samples = history(dir.path())
            .read::<Sample>(&Range::ALL, &Hosts::All)
            .expect("the samples");
        assert!(
            samples.records.is_empty(),
            "nothing found, but a reading was recorded"
        );
    }

    /// Review Focus 5 (R6): a closed port for three polls is one report and a
    /// quiet card line; an answer on the fourth poll records and shows as
    /// usual.
    #[test]
    fn ollama_not_running_is_reported_once_and_recovers() {
        let dir = tempdir().expect("tempdir");
        let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
        let port = listener.local_addr().expect("a local address").port();
        let url = format!("http://127.0.0.1:{port}");
        drop(listener);
        let (sender, reports) = mpsc::channel();
        let report: ReportError = Box::new(move |text| {
            let _ = sender.send(text.to_string());
        });
        let mut runtime = test_runtime_with_path(
            dir.path(),
            offline_api(),
            explicit_codex_paths(),
            same_settings(),
            report,
            OsString::new(),
        );
        let settings = ollama_on(&url);

        let first = only_view(runtime.poll_round(&settings, utc("2026-11-14T09:00:00Z")));
        assert!(
            first.not_running,
            "the card line must say Ollama is not running"
        );
        assert_eq!(
            first.error, None,
            "a not-running Ollama has no error banner"
        );
        assert_eq!(
            first.fetched_at, None,
            "nothing was read, so there is no time"
        );
        runtime.poll_round(&settings, utc("2026-11-14T09:05:00Z"));
        runtime.poll_round(&settings, utc("2026-11-14T09:10:00Z"));
        let reported: Vec<String> = reports.try_iter().collect();
        assert_eq!(
            reported,
            vec![format!("Ollama is not running on {url}.")],
            "the change to not running must be reported once"
        );

        let server = Fake::start_on(
            port,
            vec![(200, BALANCE.to_string()), (200, USAGE_ANSWER.to_string())],
        );
        let fourth = only_view(runtime.poll_round(&settings, utc("2026-11-14T09:15:00Z")));
        let paths = server.finish();

        assert_eq!(
            paths,
            vec![
                "/api/balance".to_string(),
                "/api/usage?range=24h".to_string()
            ],
            "the answering server was not asked"
        );
        assert!(!fourth.not_running, "the quiet line stayed after an answer");
        assert_eq!(fourth.error, None);
        assert!(fourth.credits.is_some(), "the answer's numbers are shown");
        let samples = history(dir.path())
            .read::<Sample>(&Range::ALL, &Hosts::All)
            .expect("the samples");
        assert_eq!(
            samples.records.len(),
            1,
            "the answering poll's reading was not recorded"
        );
    }

    /// R6 review: a found Ollama that is not running and whose card is off is
    /// not reported as a notification; it is printed on stderr once, and the
    /// next poll does not print the same text again.
    #[test]
    fn a_found_ollama_that_is_not_running_is_printed_not_notified_with_the_card_off() {
        let dir = tempdir().expect("tempdir");
        let bin = dir.path().join("bin");
        fake_program(&bin);
        let path_var = std::env::join_paths([bin.as_path()]).expect("a PATH value");
        let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
        let url = format!("http://{}", listener.local_addr().expect("a local address"));
        drop(listener);
        let (sender, reports) = mpsc::channel();
        let report: ReportError = Box::new(move |text| {
            let _ = sender.send(text.to_string());
        });
        let mut runtime = test_runtime_with_path(
            dir.path(),
            offline_api(),
            explicit_codex_paths(),
            same_settings(),
            report,
            path_var,
        );
        let settings = Settings {
            ollama_url: url.clone(),
            ..Settings::default()
        };

        let first = runtime.poll_round(&settings, utc("2026-11-14T09:00:00Z"));
        let second = runtime.poll_round(&settings, utc("2026-11-14T09:05:00Z"));

        assert!(
            first.is_empty() && second.is_empty(),
            "a card that is off showed a view: {first:?} {second:?}"
        );
        let texts: Vec<String> = reports.try_iter().collect();
        assert!(
            texts.is_empty(),
            "a found provider's not-running error with the card off was notified: {texts:?}"
        );
        let printed = super::super::lock(&runtime.printed_warnings);
        assert_eq!(
            printed.len(),
            1,
            "the not-running error was not printed once on stderr"
        );
        assert_eq!(
            printed.lines(),
            vec![format!("seatswap: Ollama is not running on {url}.")],
            "the card-off error must print without the history label"
        );
    }

    /// R6 review: a Codex login found in `auth.json` that cannot be read, with
    /// the card off, is printed on stderr once and never notified.
    #[test]
    fn a_found_codex_login_that_cannot_be_read_is_printed_not_notified_with_the_card_off() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        std::fs::create_dir_all(&codex_home).expect("the Codex folder");
        std::fs::write(
            codex_home.join("auth.json"),
            r#"{"OPENAI_API_KEY":"sk-proj-made-up-not-a-real-key","auth_mode":"apikey"}"#,
        )
        .expect("auth.json");
        let (sender, reports) = mpsc::channel();
        let report: ReportError = Box::new(move |text| {
            let _ = sender.send(text.to_string());
        });
        let mut runtime = test_runtime_with(
            dir.path(),
            offline_api(),
            Box::new(move |_| Ok(CodexPaths::at(&codex_home))),
            same_settings(),
            report,
        );

        let views = runtime.poll_round(&Settings::default(), utc("2026-11-14T09:00:00Z"));

        assert!(
            views.is_empty(),
            "the card is off, so there is no view: {views:?}"
        );
        let texts: Vec<String> = reports.try_iter().collect();
        assert!(
            texts.is_empty(),
            "a found login's error with the card off was notified: {texts:?}"
        );
        assert_eq!(
            super::super::lock(&runtime.printed_warnings).len(),
            1,
            "the unreadable login was not printed once on stderr"
        );
    }

    /// R6 review: a Codex folder that cannot be resolved is not found, and with
    /// the card off its error is printed once without the history label.
    #[test]
    fn an_unresolvable_codex_folder_is_printed_once_with_the_card_off() {
        let dir = tempdir().expect("tempdir");
        let error = PathsError::RelativeCodexHome(std::path::PathBuf::from("codex"));
        let expected = format!("seatswap: {error}");
        let mut runtime = test_runtime_with(
            dir.path(),
            offline_api(),
            Box::new(|_| {
                Err(PathsError::RelativeCodexHome(std::path::PathBuf::from(
                    "codex",
                )))
            }),
            same_settings(),
            Box::new(|_| {}),
        );

        let views = runtime.poll_round(&Settings::default(), utc("2026-11-14T09:00:00Z"));

        assert!(
            views.is_empty(),
            "a folder that cannot be resolved is not found: {views:?}"
        );
        let printed = super::super::lock(&runtime.printed_warnings);
        assert_eq!(
            printed.lines(),
            vec![expected],
            "the resolution error was not printed once without the history label"
        );
    }

    /// R6 review: the not-running flag is reset when the Ollama URL changes, so
    /// a not-running server at the new URL is reported again.
    #[test]
    fn a_not_running_ollama_at_a_changed_url_is_reported_again() {
        let dir = tempdir().expect("tempdir");
        let first_listener = TcpListener::bind("127.0.0.1:0").expect("a first local port");
        let first_url = format!(
            "http://{}",
            first_listener.local_addr().expect("a local address")
        );
        drop(first_listener);
        let second_listener = TcpListener::bind("127.0.0.1:0").expect("a second local port");
        let second_url = format!(
            "http://{}",
            second_listener.local_addr().expect("a local address")
        );
        drop(second_listener);
        let (sender, reports) = mpsc::channel();
        let report: ReportError = Box::new(move |text| {
            let _ = sender.send(text.to_string());
        });
        let mut runtime = test_runtime_with_path(
            dir.path(),
            offline_api(),
            explicit_codex_paths(),
            same_settings(),
            report,
            OsString::new(),
        );

        let first =
            only_view(runtime.poll_round(&ollama_on(&first_url), utc("2026-11-14T09:00:00Z")));
        assert!(first.not_running, "the first URL is not running");
        let second =
            only_view(runtime.poll_round(&ollama_on(&second_url), utc("2026-11-14T09:05:00Z")));
        assert!(second.not_running, "the second URL is not running");

        let texts: Vec<String> = reports.try_iter().collect();
        assert_eq!(
            texts,
            vec![
                format!("Ollama is not running on {first_url}."),
                format!("Ollama is not running on {second_url}.")
            ],
            "the not-running state at the new URL was not reported again"
        );
    }

    /// R6 review: the not-running flag is also reset when the card is off and
    /// the provider is not found, because the polling stops; switching the
    /// card on again reports the still not-running server again.
    #[test]
    fn a_not_running_ollama_is_reported_again_after_the_polling_stopped() {
        let dir = tempdir().expect("tempdir");
        let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
        let url = format!("http://{}", listener.local_addr().expect("a local address"));
        drop(listener);
        let (sender, reports) = mpsc::channel();
        let report: ReportError = Box::new(move |text| {
            let _ = sender.send(text.to_string());
        });
        let mut runtime = test_runtime_with_path(
            dir.path(),
            offline_api(),
            explicit_codex_paths(),
            same_settings(),
            report,
            OsString::new(),
        );
        let on = ollama_on(&url);
        // The card off and no stored subscription: Ollama is not found, so the
        // polling stops between the two on rounds.
        let off = Settings {
            ollama_url: url.clone(),
            ..Settings::default()
        };

        let first = only_view(runtime.poll_round(&on, utc("2026-11-14T09:00:00Z")));
        assert!(first.not_running, "the server is not running");
        assert!(
            runtime
                .poll_round(&off, utc("2026-11-14T09:05:00Z"))
                .is_empty(),
            "the card is off, so there is no view"
        );
        let second = only_view(runtime.poll_round(&on, utc("2026-11-14T09:10:00Z")));
        assert!(second.not_running, "the server is still not running");

        let expected = format!("Ollama is not running on {url}.");
        assert_eq!(
            reports.try_iter().collect::<Vec<String>>(),
            vec![expected.clone(), expected],
            "the not-running state was not reported again after the polling stopped"
        );
    }

    #[test]
    fn a_reading_goes_into_the_snapshot_and_the_history() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![(200, PLUS_ANSWER.to_string())]);
        let api = codex_api(&server.base);
        let mut runtime = test_runtime(dir.path(), api, &codex_home);

        let view = only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z")));
        let paths = server.finish();

        assert_eq!(view.provider, "codex");
        assert_eq!(view.title, "OpenAI (Codex)");
        assert_eq!(view.plan.as_deref(), Some("Plus"));
        assert!(view.usage.is_some());
        assert_eq!(view.error, None);
        assert_eq!(view.fetched_at, Some(utc("2026-11-14T09:00:00Z")));
        assert_eq!(paths, vec!["/backend-api/wham/usage".to_string()]);

        let read = history(dir.path())
            .read::<Sample>(&Range::ALL, &Hosts::All)
            .expect("the samples");
        assert_eq!(read.records.len(), 1, "one sample line");
        assert_eq!(read.records[0].record.account.org, "codex");
        assert!(
            !read.records[0].record.account.is_claude(),
            "a Codex account is not a Claude account"
        );

        let folder = history(dir.path()).root().join("atlas");
        let line = std::fs::read_dir(folder)
            .expect("the host folder")
            .filter_map(Result::ok)
            .find(|entry| entry.file_name().to_string_lossy().starts_with("samples-"))
            .map(|entry| std::fs::read_to_string(entry.path()).expect("the samples file"))
            .expect("a samples file");
        assert!(
            line.contains(r#""org":"codex""#),
            "the line names codex: {line}"
        );
    }

    #[test]
    fn an_error_keeps_the_last_reading() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![(200, PLUS_ANSWER.to_string()), (500, String::new())]);
        let api = codex_api(&server.base);
        let mut runtime = test_runtime(dir.path(), api, &codex_home);

        let first = only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z")));
        let second = only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:10:00Z")));
        let _ = server.finish();

        assert_eq!(second.usage, first.usage, "the numbers stay");
        assert_eq!(second.plan, first.plan);
        assert_eq!(
            second.fetched_at,
            Some(utc("2026-11-14T09:00:00Z")),
            "the reading keeps its time"
        );
        assert_eq!(second.error.as_deref(), Some("server error 500"));
    }

    #[test]
    fn the_error_texts_are_exact() {
        // No Codex login: auth.json does not exist.
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        let mut runtime = test_runtime(dir.path(), offline_api(), &codex_home);
        let view = only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z")));
        let expected = format!(
            "No Codex login found in {}. If Codex keeps its login in the system keyring, seatswap cannot read it.",
            codex_home.join("auth.json").display()
        );
        assert_eq!(view.error.as_deref(), Some(expected.as_str()));

        // A login in the system keyring.
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        std::fs::create_dir_all(&codex_home).expect("the Codex folder");
        std::fs::write(
            codex_home.join("auth.json"),
            r#"{"auth_mode":"chatgpt","tokens":null}"#,
        )
        .expect("auth.json");
        let mut runtime = test_runtime(dir.path(), offline_api(), &codex_home);
        let view = only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z")));
        assert_eq!(
            view.error.as_deref(),
            Some(
                "Codex keeps its login in the system keyring. To switch Codex logins, set \
                 cli_auth_credentials_store = \"file\" in Codex's config.toml and sign in again."
            )
        );

        // A 401.
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![(401, String::new())]);
        let mut runtime = test_runtime(dir.path(), codex_api(&server.base), &codex_home);
        let view = only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z")));
        let _ = server.finish();
        assert_eq!(
            view.error.as_deref(),
            Some("Codex's login has expired. Run codex once to renew it.")
        );

        // A closed port for Ollama: a quiet line, not an error (R6).
        let dir = tempdir().expect("tempdir");
        let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
        let url = format!("http://{}", listener.local_addr().expect("a local address"));
        drop(listener);
        let mut runtime = test_runtime(dir.path(), offline_api(), &dir.path().join("codex"));
        let view = only_view(runtime.poll_round(&ollama_on(&url), utc("2026-11-14T09:00:00Z")));
        assert_eq!(view.error, None, "a not-running Ollama has no error banner");
        assert!(
            view.not_running,
            "the quiet line names Ollama as not running"
        );

        // A 500: the error's own text.
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![(500, String::new())]);
        let mut runtime = test_runtime(dir.path(), codex_api(&server.base), &codex_home);
        let view = only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z")));
        let _ = server.finish();
        assert_eq!(view.error.as_deref(), Some("server error 500"));
    }

    #[test]
    fn a_card_switched_off_loses_its_view_at_once() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![(200, PLUS_ANSWER.to_string())]);
        let api = codex_api(&server.base);
        let mut runtime = test_runtime(dir.path(), api, &codex_home);

        let on = only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z")));
        assert_eq!(on.provider, "codex");
        let views = runtime.settings_saved(&settings(), utc("2026-11-14T09:01:00Z"));

        assert!(views.is_empty(), "the switched-off card lost its view");
        let paths = server.finish();
        assert_eq!(paths.len(), 1, "the switched-off card sent a request");
    }

    /// A save that changes Codex's folder drops the old reading before the new
    /// folder is polled: a failure there shows its error without the old
    /// account's numbers.
    #[test]
    fn a_changed_codex_folder_drops_the_old_numbers() {
        let dir = tempdir().expect("tempdir");
        let folder_a = dir.path().join("codex-a");
        write_auth(&folder_a);
        let folder_b = dir.path().join("codex-b");
        std::fs::create_dir_all(&folder_b).expect("the new Codex folder");
        let server = Fake::start(vec![(200, PLUS_ANSWER.to_string())]);
        let mut runtime = test_runtime_with(
            dir.path(),
            codex_api(&server.base),
            explicit_codex_paths(),
            same_settings(),
            Box::new(|_| {}),
        );
        let on_a = Settings {
            codex_card: true,
            codex_home: Some(folder_a),
            ..Settings::default()
        };
        let on_b = Settings {
            codex_card: true,
            codex_home: Some(folder_b.clone()),
            ..Settings::default()
        };

        let first = only_view(runtime.poll_round(&on_a, utc("2026-11-14T09:00:00Z")));
        assert!(first.usage.is_some(), "folder A gave a reading");
        let second = only_view(runtime.settings_saved(&on_b, utc("2026-11-14T09:01:00Z")));
        let _ = server.finish();

        let expected = format!(
            "No Codex login found in {}. If Codex keeps its login in the system keyring, seatswap cannot read it.",
            folder_b.join("auth.json").display()
        );
        assert_eq!(second.error.as_deref(), Some(expected.as_str()));
        assert_eq!(second.usage, None, "the old account's usage stays");
        assert_eq!(second.plan, None, "the old account's plan stays");
        assert_eq!(second.fetched_at, None, "the old reading's time stays");
    }

    #[test]
    fn opening_the_popup_polls_only_after_a_minute() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![(200, PLUS_ANSWER.to_string())]);
        let api = codex_api(&server.base);
        let mut runtime = test_runtime(dir.path(), api, &codex_home);
        let start = utc("2026-11-14T09:00:00Z");

        runtime.poll_round(&codex_on(), start);
        runtime.opened(&codex_on(), start + chrono::Duration::seconds(30));
        runtime.opened(&codex_on(), start + chrono::Duration::seconds(61));
        let paths = server.finish();

        assert_eq!(
            paths.len(),
            2,
            "the start and the +61 s opening asked; the +30 s one did not: {paths:?}"
        );
    }

    /// A stored Ollama subscription makes Ollama found, so it is polled with its
    /// card off; the subscription's price does not decide the poll. The reading
    /// is recorded, the subscription kept, and no card is shown.
    #[test]
    fn a_stored_ollama_subscription_is_polled_with_its_card_off() {
        let dir = tempdir().expect("tempdir");
        let app = test_app(dir.path());
        let store = test_store(dir.path());
        let account = AccountRef {
            acc: providers::OLLAMA_ORG.to_string(),
            org: providers::OLLAMA_ORG.to_string(),
        };
        let mut file = store.load().expect("accounts.json");
        file.ensure_provider_subscription(&account, None)
            .expect("the Ollama subscription");
        let subscription = file
            .provider_subscriptions
            .iter_mut()
            .find(|subscription| subscription.account == account)
            .expect("the Ollama subscription");
        subscription.price = Some(23.0);
        subscription.price_currency = Some("EUR".to_string());
        store.save(&file).expect("accounts.json");

        let server = Fake::start(vec![
            (200, BALANCE.to_string()),
            (200, USAGE_ANSWER.to_string()),
        ]);
        let mut runtime = test_runtime_with_app(
            dir.path(),
            codex_api(&server.base),
            Box::new(|_| Ok(CodexPaths::at(Path::new("unused-codex-home")))),
            same_settings(),
            Box::new(|_| {}),
            app,
        );
        // `ollama_on` is not used: the card stays off.
        let settings = Settings {
            ollama_url: server.base.clone(),
            ..Settings::default()
        };

        let views = runtime.poll_round(&settings, utc("2026-11-14T09:00:00Z"));
        let paths = server.finish();

        assert_eq!(
            paths,
            vec![
                "/api/balance".to_string(),
                "/api/usage?range=24h".to_string()
            ],
            "the priced subscription was not polled with the card off"
        );
        assert!(
            views.is_empty(),
            "a card that is off showed a view: {views:?}"
        );
        let file = test_store(dir.path()).load().expect("accounts.json");
        let subscription = file
            .provider_subscription(&account)
            .expect("the reading kept the subscription");
        assert_eq!(subscription.price, Some(23.0));
        assert_eq!(subscription.price_currency.as_deref(), Some("EUR"));
        let read = history(dir.path())
            .read::<Sample>(&Range::ALL, &Hosts::All)
            .expect("the samples");
        assert_eq!(read.records.len(), 1, "the reading was recorded");
        assert_eq!(read.records[0].record.account.org, "ollama");
    }

    /// R6 review: a stored Ollama subscription alone, with no price and an
    /// empty `PATH`, makes Ollama found and polled with the card off.
    #[test]
    fn ollama_with_a_stored_subscription_is_polled_with_the_card_off() {
        let dir = tempdir().expect("tempdir");
        let app = test_app(dir.path());
        let store = test_store(dir.path());
        let account = AccountRef {
            acc: providers::OLLAMA_ORG.to_string(),
            org: providers::OLLAMA_ORG.to_string(),
        };
        let mut file = store.load().expect("accounts.json");
        file.ensure_provider_subscription(&account, None)
            .expect("the Ollama subscription");
        let subscription = file
            .provider_subscription(&account)
            .expect("the Ollama subscription");
        assert_eq!(subscription.price, None, "the subscription has no price");
        store.save(&file).expect("accounts.json");

        let server = Fake::start(vec![
            (200, BALANCE.to_string()),
            (200, USAGE_ANSWER.to_string()),
        ]);
        // `test_runtime_with_app` gives the runtime an empty `PATH`: only the
        // stored subscription can make Ollama found.
        let mut runtime = test_runtime_with_app(
            dir.path(),
            codex_api(&server.base),
            Box::new(|_| Ok(CodexPaths::at(Path::new("unused-codex-home")))),
            same_settings(),
            Box::new(|_| {}),
            app,
        );
        let settings = Settings {
            ollama_url: server.base.clone(),
            ..Settings::default()
        };

        let views = runtime.poll_round(&settings, utc("2026-11-14T09:00:00Z"));
        let paths = server.finish();

        assert_eq!(
            paths,
            vec![
                "/api/balance".to_string(),
                "/api/usage?range=24h".to_string()
            ],
            "the subscription alone did not make Ollama polled with the card off"
        );
        assert!(
            views.is_empty(),
            "a card that is off showed a view: {views:?}"
        );
        let read = history(dir.path())
            .read::<Sample>(&Range::ALL, &Hosts::All)
            .expect("the samples");
        assert_eq!(read.records.len(), 1, "the reading was recorded");
        assert_eq!(read.records[0].record.account.org, "ollama");
    }

    /// A failed poll of a found subscription whose card is off has no card to
    /// show the error on; it is printed once on stderr and never notified (R6
    /// review).
    #[test]
    fn a_failed_poll_of_a_priced_card_that_is_off_shows_no_card() {
        let dir = tempdir().expect("tempdir");
        let app = test_app(dir.path());
        let store = test_store(dir.path());
        let account = AccountRef {
            acc: providers::OLLAMA_ORG.to_string(),
            org: providers::OLLAMA_ORG.to_string(),
        };
        let mut file = store.load().expect("accounts.json");
        file.ensure_provider_subscription(&account, None)
            .expect("the Ollama subscription");
        let subscription = file
            .provider_subscriptions
            .iter_mut()
            .find(|subscription| subscription.account == account)
            .expect("the Ollama subscription");
        subscription.price = Some(23.0);
        subscription.price_currency = Some("EUR".to_string());
        store.save(&file).expect("accounts.json");

        let server = Fake::start(vec![(500, String::new())]);
        let (sender, reports) = mpsc::channel();
        let errors = ReportedErrors::new(Box::new(move |text: &str| {
            let _ = sender.send(text.to_string());
        }));
        let report: ReportError = Box::new(move |text: &str| errors.report(text));
        let mut runtime = test_runtime_with_app(
            dir.path(),
            codex_api(&server.base),
            Box::new(|_| Ok(CodexPaths::at(Path::new("unused-codex-home")))),
            same_settings(),
            report,
            app,
        );
        // The card stays off; the stored subscription makes the provider
        // polled.
        let settings = Settings {
            ollama_url: server.base.clone(),
            ..Settings::default()
        };

        let views = runtime.poll_round(&settings, utc("2026-11-14T09:00:00Z"));
        let _ = server.finish();

        assert!(
            views.is_empty(),
            "a card that is off showed an error view: {views:?}"
        );
        let texts: Vec<String> = reports.try_iter().collect();
        assert!(
            texts.is_empty(),
            "a found provider's error with the card off was notified: {texts:?}"
        );
        assert_eq!(
            super::super::lock(&runtime.printed_warnings).len(),
            1,
            "the failure was not printed once on stderr"
        );
    }

    #[test]
    fn a_reading_without_usage_records_nothing() {
        let dir = tempdir().expect("tempdir");
        let server = Fake::start(vec![
            (200, BALANCE_ZERO.to_string()),
            (200, USAGE_ANSWER.to_string()),
        ]);
        let mut runtime = test_runtime(
            dir.path(),
            codex_api(&server.base),
            &dir.path().join("codex"),
        );

        let view =
            only_view(runtime.poll_round(&ollama_on(&server.base), utc("2026-11-14T09:00:00Z")));
        let paths = server.finish();

        assert_eq!(view.provider, "ollama");
        assert_eq!(view.usage, None);
        assert_eq!(view.spend_24h, Some(3.18));
        assert_eq!(view.spend_24h_error, None);
        assert_eq!(
            view.credits,
            Some(Credits {
                left: 0.0,
                allowance: Some(0.0),
                until: None,
                purchased: None,
            })
        );
        assert_eq!(
            paths,
            vec![
                "/api/balance".to_string(),
                "/api/usage?range=24h".to_string()
            ]
        );
        let read = history(dir.path())
            .read::<Sample>(&Range::ALL, &Hosts::All)
            .expect("the samples");
        assert!(
            read.records.is_empty(),
            "a reading without a usage wrote a sample line"
        );
    }

    /// A 24 h spend that could not be read is its own view field; the balance
    /// reading itself stays and the card's error stays empty.
    #[test]
    fn a_spend_that_could_not_be_read_has_its_own_view_field() {
        let dir = tempdir().expect("tempdir");
        let server = Fake::start(vec![(200, BALANCE.to_string()), (500, String::new())]);
        let mut runtime = test_runtime(
            dir.path(),
            codex_api(&server.base),
            &dir.path().join("codex"),
        );

        let view =
            only_view(runtime.poll_round(&ollama_on(&server.base), utc("2026-11-14T09:00:00Z")));
        let paths = server.finish();

        assert_eq!(view.error, None, "the reading itself is Ok");
        assert_eq!(view.spend_24h, None);
        assert_eq!(view.spend_24h_error.as_deref(), Some("server error 500"));
        assert!(view.credits.is_some(), "the balance is still the card's");
        assert_eq!(
            paths,
            vec![
                "/api/balance".to_string(),
                "/api/usage?range=24h".to_string()
            ]
        );
    }

    /// A reading's hourly buckets go into the history once; the same 24 h
    /// answer polled again appends nothing.
    #[test]
    fn a_reading_writes_the_ollama_hours_once() {
        let dir = tempdir().expect("tempdir");
        let server = Fake::start(vec![
            (200, BALANCE.to_string()),
            (200, USAGE_WITH_HOURS.to_string()),
            (200, BALANCE.to_string()),
            (200, USAGE_WITH_HOURS.to_string()),
        ]);
        let mut runtime = test_runtime(
            dir.path(),
            codex_api(&server.base),
            &dir.path().join("codex"),
        );

        let view =
            only_view(runtime.poll_round(&ollama_on(&server.base), utc("2026-11-14T09:00:00Z")));
        assert_eq!(view.spend_24h, Some(0.12));
        runtime.poll_round(&ollama_on(&server.base), utc("2026-11-14T09:05:00Z"));
        let _ = server.finish();

        let read = history(dir.path())
            .read::<OllamaHourRecord>(&Range::ALL, &Hosts::All)
            .expect("the Ollama hours");
        assert_eq!(
            read.records.len(),
            1,
            "the same bucket was written a second time"
        );
        assert_eq!(
            read.records[0].record,
            OllamaHourRecord {
                hour: utc("2026-11-14T08:00:00Z"),
                requests: 17,
                input: 210000,
                cached_input: 160000,
                output: 26000,
                usd: 0.12,
            }
        );
    }

    /// A bucket that cannot be read is reported, not dropped, and the card
    /// itself stays a successful reading with its balance.
    #[test]
    fn a_bucket_error_is_reported_without_failing_the_card() {
        let dir = tempdir().expect("tempdir");
        let broken = r#"{"totals":{"usage_usd":0.12},"buckets":[{"from":"2026-11-14T08:00:00Z","until":"2026-11-14T10:00:00Z","request_count":17,"usage_usd":0.12,"input_tokens":210000,"cached_input_tokens":160000,"output_tokens":26000}]}"#;
        let server = Fake::start(vec![(200, BALANCE.to_string()), (200, broken.to_string())]);
        let (sender, reports) = mpsc::channel();
        let errors = ReportedErrors::new(Box::new(move |text: &str| {
            let _ = sender.send(text.to_string());
        }));
        let report: ReportError = Box::new(move |text: &str| errors.report(text));
        let mut runtime = test_runtime_with(
            dir.path(),
            codex_api(&server.base),
            Box::new(|_| Ok(CodexPaths::at(Path::new("unused-codex-home")))),
            same_settings(),
            report,
        );

        let view =
            only_view(runtime.poll_round(&ollama_on(&server.base), utc("2026-11-14T09:00:00Z")));
        let _ = server.finish();

        assert_eq!(view.error, None, "the reading itself is Ok");
        assert!(view.credits.is_some(), "the balance is still the card's");
        let texts: Vec<String> = reports.try_iter().collect();
        assert!(
            texts.iter().any(|text| text.contains("buckets[0]")),
            "the bucket error was not reported: {texts:?}"
        );
    }

    /// PROOF (review O-1, fix 1): the recorder's warnings (an older Ollama answer
    /// named once per hour) are never taken by this runtime, so they never reach
    /// the app's printed warnings and the list stays in the recorder.
    #[test]
    fn proof_an_older_hour_warning_is_not_left_in_the_recorder() {
        let dir = tempdir().expect("tempdir");
        let smaller = USAGE_WITH_HOURS.replace("\"request_count\":17,\"usage_usd\":0.12,\"input_tokens\":210000,\"cached_input_tokens\":160000,\"output_tokens\":26000}]", "\"request_count\":3,\"usage_usd\":0.02,\"input_tokens\":1000,\"cached_input_tokens\":100,\"output_tokens\":200}]");
        assert_ne!(smaller, USAGE_WITH_HOURS);
        let server = Fake::start(vec![
            (200, BALANCE.to_string()),
            (200, USAGE_WITH_HOURS.to_string()),
            (200, BALANCE.to_string()),
            (200, smaller),
        ]);
        let mut runtime = test_runtime(
            dir.path(),
            codex_api(&server.base),
            &dir.path().join("codex"),
        );
        runtime.poll_round(&ollama_on(&server.base), utc("2026-11-14T09:00:00Z"));
        runtime.poll_round(&ollama_on(&server.base), utc("2026-11-14T09:05:00Z"));
        let _ = server.finish();
        let left = runtime
            .recorder
            .as_mut()
            .expect("a recorder")
            .take_warnings();
        assert!(left.is_empty(), "warnings nobody printed: {left:?}");
        assert_eq!(
            super::super::lock(&runtime.printed_warnings).len(),
            1,
            "the older hour's warning was not printed once"
        );
    }

    /// PROOF (review O-1): a failed 24 h usage call raised no notification
    /// before O-1 (the card showed `spend_24h_error`); it must not now.
    #[test]
    fn proof_a_failed_usage_call_raises_no_notification() {
        let dir = tempdir().expect("tempdir");
        let server = Fake::start(vec![(200, BALANCE.to_string()), (500, String::new())]);
        let (sender, reports) = mpsc::channel();
        let errors = ReportedErrors::new(Box::new(move |text: &str| {
            let _ = sender.send(text.to_string());
        }));
        let report: ReportError = Box::new(move |text: &str| errors.report(text));
        let mut runtime = test_runtime_with(
            dir.path(),
            codex_api(&server.base),
            Box::new(|_| Ok(CodexPaths::at(Path::new("unused-codex-home")))),
            same_settings(),
            report,
        );
        let _ =
            only_view(runtime.poll_round(&ollama_on(&server.base), utc("2026-11-14T09:00:00Z")));
        let _ = server.finish();
        let texts: Vec<String> = reports.try_iter().collect();
        assert!(texts.is_empty(), "a notification was raised: {texts:?}");
    }

    /// A history folder that cannot be written is reported once for the same
    /// text, however many readings fail the same way.
    #[test]
    fn a_history_error_is_reported_once_for_the_same_text() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        // The history root is a file, so no line can be written.
        let root = dir.path().join("history");
        std::fs::write(&root, b"not a history folder").expect("the root file");
        let server = Fake::start(vec![(200, PLUS_ANSWER.to_string())]);
        let (sender, reports) = mpsc::channel();
        let errors = ReportedErrors::new(Box::new(move |text: &str| {
            let _ = sender.send(text.to_string());
        }));
        let report: ReportError = Box::new(move |text: &str| errors.report(text));
        let app = test_app(dir.path());
        let mut runtime = ProvidersRuntime::new(
            Ok(HistoryDir::at(&root, "atlas")),
            codex_api(&server.base),
            None,
            app.clone(),
            Some(OsString::new()),
            test_store_opener(app),
            Box::new(move |_| Ok(CodexPaths::at(&codex_home))),
            test_agy(dir.path()),
            same_settings(),
            report,
            Arc::new(Mutex::new(PrintedWarnings::new())),
        );

        runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z"));
        runtime.poll_round(&codex_on(), utc("2026-11-14T09:05:00Z"));
        let _ = server.finish();

        let texts: Vec<String> = reports.try_iter().collect();
        assert_eq!(
            texts.len(),
            1,
            "the same history error was reported again: {texts:?}"
        );
    }

    // ---- the second review round ----

    /// A save is queued behind the running request: the settings read after the
    /// request says the card is off and the provider is not found, so that
    /// request leaves nothing behind.
    #[test]
    fn a_card_switched_off_during_its_request_leaves_no_trace() {
        let dir = tempdir().expect("tempdir");
        let server = Fake::start(vec![
            (200, BALANCE.to_string()),
            (200, USAGE_ANSWER.to_string()),
        ]);
        let off = Settings {
            ollama_url: server.base.clone(),
            ..settings()
        };
        let lookup: SettingsLookup = Box::new(move |_| Ok(off.clone()));
        let mut runtime = test_runtime_with(
            dir.path(),
            codex_api(&server.base),
            explicit_codex_paths(),
            lookup,
            Box::new(|_| {}),
        );

        let views = runtime.poll_round(&ollama_on(&server.base), utc("2026-11-14T09:00:00Z"));
        let paths = server.finish();

        assert!(
            views.is_empty(),
            "the dropped reading made a card: {views:?}"
        );
        assert_eq!(
            paths,
            vec![
                "/api/balance".to_string(),
                "/api/usage?range=24h".to_string()
            ],
            "the request ran before the switch"
        );
        let read = history(dir.path())
            .read::<Sample>(&Range::ALL, &Hosts::All)
            .expect("the samples");
        assert!(
            read.records.is_empty(),
            "the dropped reading wrote a sample line"
        );
    }

    /// R6 review: the Codex counterpart of the test above. `auth.json` is
    /// removed while its request runs and the card is off, so the found login
    /// is gone and the request leaves nothing behind.
    #[test]
    fn a_codex_login_removed_during_its_request_leaves_no_trace() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![(200, PLUS_ANSWER.to_string())]);
        let off = settings();
        let removed = codex_home.clone();
        let lookup: SettingsLookup = Box::new(move |_| {
            std::fs::remove_file(removed.join("auth.json")).expect("remove auth.json");
            Ok(off.clone())
        });
        let folder = codex_home.clone();
        let mut runtime = test_runtime_with(
            dir.path(),
            codex_api(&server.base),
            Box::new(move |_| Ok(CodexPaths::at(&folder))),
            lookup,
            Box::new(|_| {}),
        );

        let views = runtime.poll_round(&settings(), utc("2026-11-14T09:00:00Z"));
        let paths = server.finish();

        assert!(
            views.is_empty(),
            "the dropped reading made a card: {views:?}"
        );
        assert_eq!(
            paths,
            vec!["/backend-api/wham/usage".to_string()],
            "the request ran before the login was removed"
        );
        let read = history(dir.path())
            .read::<Sample>(&Range::ALL, &Hosts::All)
            .expect("the samples");
        assert!(
            read.records.is_empty(),
            "the dropped reading wrote a sample line"
        );
    }

    /// A URL changed while its request runs drops the answer the same way.
    #[test]
    fn a_url_changed_during_its_request_leaves_no_trace() {
        let dir = tempdir().expect("tempdir");
        let server = Fake::start(vec![
            (200, BALANCE.to_string()),
            (200, USAGE_ANSWER.to_string()),
        ]);
        let elsewhere = ollama_on("http://127.0.0.1:1");
        let lookup: SettingsLookup = Box::new(move |_| Ok(elsewhere.clone()));
        let mut runtime = test_runtime_with(
            dir.path(),
            codex_api(&server.base),
            Box::new(|_| Ok(CodexPaths::at(Path::new("unused-codex-home")))),
            lookup,
            Box::new(|_| {}),
        );

        let views = runtime.poll_round(&ollama_on(&server.base), utc("2026-11-14T09:00:00Z"));
        let paths = server.finish();

        assert!(
            views.is_empty(),
            "the dropped reading made a card: {views:?}"
        );
        assert_eq!(
            paths,
            vec![
                "/api/balance".to_string(),
                "/api/usage?range=24h".to_string()
            ],
            "the request ran before the URL changed"
        );
        let read = history(dir.path())
            .read::<Sample>(&Range::ALL, &Hosts::All)
            .expect("the samples");
        assert!(
            read.records.is_empty(),
            "the dropped reading wrote a sample line"
        );
    }

    /// A settings read that fails after the request reports once and records
    /// nothing on a guess.
    #[test]
    fn a_settings_read_that_fails_drops_the_reading_and_reports_it() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![(200, PLUS_ANSWER.to_string())]);
        let (sender, reports) = mpsc::channel();
        let errors = ReportedErrors::new(Box::new(move |text: &str| {
            let _ = sender.send(text.to_string());
        }));
        let report: ReportError = Box::new(move |text: &str| errors.report(text));
        let lookup: SettingsLookup = Box::new(|_| Err("accounts.json is unreadable".to_string()));
        let folder = codex_home.clone();
        let mut runtime = test_runtime_with(
            dir.path(),
            codex_api(&server.base),
            Box::new(move |_| Ok(CodexPaths::at(&folder))),
            lookup,
            report,
        );

        let first = runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z"));
        let second = runtime.poll_round(&codex_on(), utc("2026-11-14T09:05:00Z"));
        let _ = server.finish();

        assert!(
            first.is_empty(),
            "the dropped reading made a card: {first:?}"
        );
        assert!(
            second.is_empty(),
            "the dropped reading made a card: {second:?}"
        );
        let texts: Vec<String> = reports.try_iter().collect();
        assert_eq!(
            texts,
            vec!["accounts.json is unreadable".to_string()],
            "the same settings error was not reported once: {texts:?}"
        );
        let read = history(dir.path())
            .read::<Sample>(&Range::ALL, &Hosts::All)
            .expect("the samples");
        assert!(
            read.records.is_empty(),
            "the dropped reading wrote a sample line"
        );
    }

    /// A URL changed by hand in `accounts.json` drops the numbers before the
    /// next round polls: the failing new server's error comes with no credits.
    #[test]
    fn a_url_changed_by_hand_drops_the_old_numbers_before_polling() {
        let dir = tempdir().expect("tempdir");
        let server = Fake::start(vec![
            (200, BALANCE.to_string()),
            (200, USAGE_ANSWER.to_string()),
        ]);
        let mut runtime = test_runtime(
            dir.path(),
            codex_api(&server.base),
            &dir.path().join("codex"),
        );

        let first =
            only_view(runtime.poll_round(&ollama_on(&server.base), utc("2026-11-14T09:00:00Z")));
        assert!(first.credits.is_some(), "the first server gave credits");

        let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
        let url = format!("http://{}", listener.local_addr().expect("a local address"));
        drop(listener);
        let second = only_view(runtime.poll_round(&ollama_on(&url), utc("2026-11-14T09:10:00Z")));
        let _ = server.finish();

        assert_eq!(
            second.error, None,
            "a not-running Ollama has no error banner"
        );
        assert!(
            second.not_running,
            "the changed URL's server is not running"
        );
        assert_eq!(second.credits, None, "the old server's credits stay");
        assert_eq!(second.usage, None, "the old server's usage stays");
        assert_eq!(second.fetched_at, None, "the old reading's time stays");
    }

    /// The history error at startup is already in the snapshot and was notified
    /// there; the provider thread must stay silent for it.
    #[test]
    fn a_startup_history_error_is_not_reported_again() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![(200, PLUS_ANSWER.to_string())]);
        let (sender, reports) = mpsc::channel();
        let report: ReportError = Box::new(move |text: &str| {
            let _ = sender.send(text.to_string());
        });
        let folder = codex_home.clone();
        let app = test_app(dir.path());
        let mut runtime = ProvidersRuntime::new(
            Err("the history folder could not be opened".to_string()),
            codex_api(&server.base),
            None,
            app.clone(),
            Some(OsString::new()),
            test_store_opener(app),
            Box::new(move |_| Ok(CodexPaths::at(&folder))),
            test_agy(dir.path()),
            same_settings(),
            report,
            Arc::new(Mutex::new(PrintedWarnings::new())),
        );

        let first = only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:00:00Z")));
        let second = only_view(runtime.poll_round(&codex_on(), utc("2026-11-14T09:05:00Z")));
        let _ = server.finish();

        let texts: Vec<String> = reports.try_iter().collect();
        assert!(
            texts.is_empty(),
            "the startup history error was reported again: {texts:?}"
        );
        assert!(first.usage.is_some(), "the first view lost its numbers");
        assert!(second.usage.is_some(), "the view lost its numbers");
    }

    // ---- proof tests of the review ----

    /// The plan: the pop-up polls a card "if the last reading is older than
    /// 60 s". A reading that is exactly 60 s old is not older than 60 s, so
    /// the pop-up must not ask again.
    #[test]
    fn opening_the_popup_at_exactly_a_minute_does_not_poll() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let server = Fake::start(vec![(200, PLUS_ANSWER.to_string())]);
        let api = codex_api(&server.base);
        let mut runtime = test_runtime(dir.path(), api, &codex_home);
        let start = utc("2026-11-14T09:00:00Z");

        runtime.poll_round(&codex_on(), start);
        runtime.opened(&codex_on(), start + chrono::Duration::seconds(60));
        let paths = server.finish();

        assert_eq!(
            paths.len(),
            1,
            "the pop-up asked again after exactly a minute: {paths:?}"
        );
    }

    #[test]
    fn providers_runtime_publishes_found_tray_providers_even_when_popup_cards_are_off() {
        use seatswap_core::store::TrayProvider;

        let dir = tempdir().expect("tempdir");
        let app = test_app(dir.path());
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);
        let (_, saved_other) = a_saved_codex_login(dir.path());
        let _ = saved_other;

        let server = Fake::start(vec![
            (200, PLUS_ANSWER.to_string()),
            (200, PRO_ANSWER.to_string()),
            (200, BALANCE.to_string()),
            (200, USAGE_ANSWER.to_string()),
        ]);
        let api = codex_api(&server.base);
        let (ui_tx, ui_rx) = mpsc::channel();
        let fake_bin = dir.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("fake bin");
        let ollama_exe = fake_bin.join(if cfg!(windows) {
            "ollama.exe"
        } else {
            "ollama"
        });
        std::fs::write(&ollama_exe, b"").expect("fake ollama binary");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&ollama_exe, std::fs::Permissions::from_mode(0o755))
                .expect("chmod ollama");
        }

        let folder = codex_home.clone();
        let mut runtime = ProvidersRuntime::new(
            Ok(history(dir.path())),
            api,
            Some(ui_tx),
            app.clone(),
            Some(OsString::from(fake_bin.as_os_str())),
            test_store_opener(app.clone()),
            Box::new(move |_| Ok(CodexPaths::at(&folder))),
            test_agy(dir.path()),
            same_settings(),
            Box::new(|_| {}),
            Arc::new(Mutex::new(PrintedWarnings::new())),
        );

        let now = utc("2026-11-25T12:00:00Z");
        google_says(
            &app,
            "2026-11-25T10:00:00Z",
            SAM,
            (0.60, "2026-11-30T07:50:00Z"),
            (0.18, "2026-11-25T15:00:00Z"),
        );

        let all_cards_off = Settings {
            codex_card: false,
            ollama_card: false,
            google_card: false,
            ollama_url: server.base.clone(),
            ..Settings::default()
        };

        let cards = runtime.poll_round(&all_cards_off, now);
        let _ = server.finish();
        assert!(
            cards.is_empty(),
            "pop-up cards must stay empty when all *Card switches are off"
        );

        let mut last_lists = None;
        while let Ok(event) = ui_rx.try_recv() {
            if let UiEvent::Providers(lists) = event {
                last_lists = Some(lists);
            }
        }
        let lists = last_lists.expect("UiEvent::Providers was sent");
        assert!(lists.cards.is_empty());
        assert_eq!(
            lists.codex_logins.len(),
            2,
            "Codex logins stay populated when Codex tray gauge is enabled and found"
        );
        assert!(lists.codex_logins[0].live);

        assert_eq!(lists.tray_providers.len(), 3);
        assert_eq!(lists.tray_providers[0].provider, TrayProvider::Google);
        assert!(lists.tray_providers[0].found);
        assert_eq!(lists.tray_providers[0].abbr, "GO");
        assert!(lists.tray_providers[0].usage.is_some());

        assert_eq!(lists.tray_providers[1].provider, TrayProvider::Codex);
        assert!(lists.tray_providers[1].found);
        assert!(lists.tray_providers[1].usage.is_some());
        assert!(lists.tray_providers[1].account_color.is_some());

        assert_eq!(lists.tray_providers[2].provider, TrayProvider::Ollama);
        assert!(lists.tray_providers[2].found);
        assert_eq!(lists.tray_providers[2].abbr, "OL");
        assert!(lists.tray_providers[2].credits.is_some());
        assert!(!lists.tray_providers[2].not_running);

        // `settings_saved` with all cards still off must keep internal tray state
        // intact while providers remain found (no re-poll, no clearing).
        assert!(runtime
            .settings_saved(&all_cards_off, now + chrono::Duration::seconds(10))
            .is_empty());
        assert_eq!(runtime.codex_logins().len(), 2);

        // `opened` after > 60s polls enabled+found tray providers even while
        // their pop-up cards are off.
        let server_open = Fake::start(vec![
            (200, PLUS_ANSWER.to_string()),
            (200, PRO_ANSWER.to_string()),
            (200, BALANCE.to_string()),
            (200, USAGE_ANSWER.to_string()),
        ]);
        runtime.api = codex_api(&server_open.base);
        let opened_settings = Settings {
            ollama_url: server_open.base.clone(),
            ..all_cards_off.clone()
        };
        // First keep ollama_url equal so only `opened` age triggers the poll.
        runtime.settings = Some(opened_settings.clone());
        let cards_after_open =
            runtime.opened(&opened_settings, now + chrono::Duration::seconds(61));
        let open_paths = server_open.finish();
        assert!(cards_after_open.is_empty());
        assert_eq!(
            open_paths.len(),
            4,
            "opened > 60s polled found+enabled Codex (2 logins) and Ollama (balance+usage): {open_paths:?}"
        );

        // Google found via installed, unconnected `agy` without `google.json`
        // while `google_card` is off.
        let dir2 = tempdir().expect("tempdir 2");
        let app2 = test_app(dir2.path());
        let agy2 = test_agy(dir2.path()).expect("agy 2");
        std::fs::create_dir_all(&agy2.paths.dir).expect("agy dir");
        std::fs::write(agy2.paths.settings_file(), br#"{"model":"Gemini"}"#).expect("agy settings");
        let (ui_tx2, ui_rx2) = mpsc::channel();
        let codex2 = dir2.path().join("codex");
        let mut rt2 = ProvidersRuntime::new(
            Ok(history(dir2.path())),
            Api::default(),
            Some(ui_tx2),
            app2,
            Some(OsString::new()),
            test_store_opener(test_app(dir2.path())),
            Box::new(move |_| Ok(CodexPaths::at(&codex2))),
            Ok(agy2),
            same_settings(),
            Box::new(|_| {}),
            Arc::new(Mutex::new(PrintedWarnings::new())),
        );
        let off_google = Settings {
            google_card: false,
            ..Settings::default()
        };
        assert!(rt2.poll_round(&off_google, now).is_empty());
        let mut google_only = None;
        while let Ok(UiEvent::Providers(lists)) = ui_rx2.try_recv() {
            google_only = Some(lists);
        }
        let google_only = google_only.expect("UiEvent::Providers for agy");
        assert!(google_only.cards.is_empty());
        assert_eq!(google_only.tray_providers[0].provider, TrayProvider::Google);
        assert!(google_only.tray_providers[0].found);
        assert!(google_only.tray_providers[0].can_connect);
        assert!(!google_only.tray_providers[1].found);
        assert!(!google_only.tray_providers[2].found);
    }

    #[cfg(unix)]
    #[test]
    fn poll_google_runs_fake_agy_on_path_when_card_off_and_populates_tray_provider_usage() {
        use std::os::unix::fs::PermissionsExt;

        use seatswap_core::store::{
            IconLimit, IconText, TrayColorMode, TrayGaugeConfig, TrayProvider,
        };

        use crate::gui::tray;
        use crate::gui::worker::{LiveView, Snapshot};

        let dir = tempdir().expect("tempdir");
        let app = test_app(dir.path());
        let fake_bin = dir.path().join("bin");
        std::fs::create_dir_all(&fake_bin).expect("fake bin");
        let agy_bin = fake_bin.join("agy");
        let script = r#"#!/bin/sh
if [ "$1" = "login" ] && [ "$2" = "--status" ]; then
    exit 0
fi
if [ "$1" = "usage" ] && [ "$2" = "--json" ]; then
    cat <<'JSON'
{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","window":"weekly","remaining_fraction":0.75,"reset_time":"2026-12-31T00:00:00Z"},{"id":"gemini-5h","window":"5h","remaining_fraction":0.43,"reset_time":"2026-12-28T21:00:00Z"}]},{"name":"Claude and GPT Models","buckets":[{"id":"3p-weekly","window":"weekly","remaining_fraction":1},{"id":"3p-5h","window":"5h","remaining_fraction":1}]}]}}}
JSON
    exit 0
fi
exit 2
"#;
        std::fs::write(&agy_bin, script).expect("fake agy script");
        std::fs::set_permissions(&agy_bin, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake agy");

        let (ui_tx, ui_rx) = mpsc::channel();
        let codex_dir = dir.path().join("codex");
        let mut runtime = ProvidersRuntime::new(
            Ok(history(dir.path())),
            Api::default(),
            Some(ui_tx),
            app.clone(),
            Some(OsString::from(fake_bin.as_os_str())),
            test_store_opener(app.clone()),
            Box::new(move |_| Ok(CodexPaths::at(&codex_dir))),
            test_agy(dir.path()),
            same_settings(),
            Box::new(|_| {}),
            Arc::new(Mutex::new(PrintedWarnings::new())),
        );

        let now = utc("2026-12-28T18:00:00Z");
        let off = Settings {
            google_card: false,
            icon_text: IconText::Percent,
            icon_limit: IconLimit::Binding,
            ..Settings::default()
        };
        let cards = runtime.poll_round(&off, now);
        assert!(cards.is_empty(), "google_card is off");

        let mut last_lists = None;
        while let Ok(event) = ui_rx.try_recv() {
            if let UiEvent::Providers(lists) = event {
                last_lists = Some(lists);
            }
        }
        let lists = last_lists.expect("UiEvent::Providers was sent");
        assert!(lists.cards.is_empty());
        assert_eq!(lists.tray_providers[0].provider, TrayProvider::Google);
        assert!(lists.tray_providers[0].found);
        assert_eq!(lists.tray_providers[0].abbr, "GO");
        let usage = lists.tray_providers[0]
            .usage
            .as_ref()
            .expect("Google tray provider has live usage");
        let gemini_5h = usage
            .limits
            .iter()
            .find(|l| l.kind == LimitKind::Session && l.model.as_deref() == Some("Gemini"))
            .expect("Gemini 5h limit");
        let gemini_week = usage
            .limits
            .iter()
            .find(|l| l.kind == LimitKind::WeeklyScoped && l.model.as_deref() == Some("Gemini"))
            .expect("Gemini week limit");
        assert!((gemini_5h.percent - 57.0).abs() < 1e-9);
        assert!((gemini_week.percent - 25.0).abs() < 1e-9);

        let snapshot = Snapshot {
            views: Vec::new(),
            accounts: Vec::new(),
            provider_subscriptions: Vec::new(),
            active_id: None,
            live: LiveView::NoLogin,
            burn: None,
            warnings: Vec::new(),
            pending: None,
            secrets_warning: None,
            last_poll_at: None,
            error: None,
            sessions: None,
            providers: lists.cards,
            codex_logins: lists.codex_logins,
            tray_providers: lists.tray_providers,
            settings: Some(off.clone()),
            claude_config_dir: String::new(),
            claude_not_set_up: true,
        };
        let gauge = TrayGaugeConfig {
            provider: TrayProvider::Google,
            enabled: true,
            color: TrayColorMode::Provider,
        };
        let spec = tray::provider_icon_spec(&gauge, &snapshot);
        assert_eq!(
            spec.text, "57",
            "Google tray gauge renders live percentage instead of GO"
        );
        assert!(spec.ring.is_some());
        assert!(spec.ring_extension.is_some());

        let subs = google_subscriptions(&app);
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].abbr, "GO");
        assert_eq!(
            subs[0].account,
            AccountRef {
                acc: GOOGLE_ORG.to_string(),
                org: GOOGLE_ORG.to_string(),
            }
        );

        let samples = google_samples(dir.path());
        assert_eq!(samples.len(), 1, "{samples:?}");
        assert_eq!(samples[0].src, Source::Poll);
        assert_eq!(
            samples[0].account,
            AccountRef {
                acc: GOOGLE_ORG.to_string(),
                org: GOOGLE_ORG.to_string(),
            }
        );
    }

    #[test]
    fn provider_views_carry_subscription_identity_and_fallback_defaults() {
        let dir = tempdir().expect("tempdir");
        let app = test_app(dir.path());
        let codex_home = dir.path().join("codex");
        let now = utc("2026-12-30T10:00:00Z");

        // Pre-reading Google (`agy_view`) before any subscription exists carries default identity.
        let agy = test_agy(dir.path()).expect("agy");
        std::fs::create_dir_all(&agy.paths.dir).expect("agy dir");
        std::fs::write(
            agy.paths.settings_file(),
            br#"{"model":"Gemini 4 Neon (High)"}"#,
        )
        .expect("agy settings");

        // Start a fake HTTP server serving Codex and Ollama readings.
        let server = Fake::start(vec![
            (200, PLUS_ANSWER.to_string()),
            (200, BALANCE.to_string()),
            (200, USAGE_ANSWER.to_string()),
            (500, "temporary outage".to_string()),
            (500, "temporary outage".to_string()),
        ]);
        let api = codex_api(&server.base);
        let mut runtime = test_runtime(dir.path(), api, &codex_home);

        // Before Codex/Ollama are enabled, Google's pre-reading view has default fallback identity.
        let google_only = only_view(runtime.poll_round(&settings(), now));
        assert_eq!(google_only.provider, "google");
        assert_eq!(google_only.account, None);
        assert_eq!(google_only.abbr, "GO");
        assert_eq!(google_only.label, "Google");
        assert_eq!(google_only.color, "#0d9488");

        // Now provide a Google reading, a Codex login, and Ollama URL, with all 3 cards on.
        google_says(
            &app,
            "2026-12-30T09:50:00Z",
            SAM,
            (0.75, "2027-01-04T07:50:00Z"),
            (0.5, "2026-12-30T14:00:00Z"),
        );
        write_auth(&codex_home);
        let all_on = Settings {
            codex_card: true,
            ollama_card: true,
            google_card: true,
            ollama_url: server.base.clone(),
            ..Settings::default()
        };
        let views = runtime.poll_round(&all_on, now);
        assert_eq!(views.len(), 3);
        let by = |name: &str| {
            views
                .iter()
                .find(|v| v.provider == name)
                .expect("provider view")
                .clone()
        };
        assert_eq!(by("codex").account, Some(account(LIVE_ACCOUNT_ID)));
        assert_eq!(by("codex").abbr, "OA");
        assert_eq!(by("codex").label, "OpenAI");
        assert_eq!(by("codex").color, "#db2777");
        assert_eq!(
            by("ollama").account,
            Some(AccountRef {
                acc: OLLAMA_ORG.to_string(),
                org: OLLAMA_ORG.to_string(),
            })
        );
        assert_eq!(by("ollama").abbr, "OL");
        assert_eq!(by("ollama").label, "Ollama");
        assert_eq!(by("ollama").color, "#ea580c");
        assert_eq!(
            by("google").account,
            Some(AccountRef {
                acc: "sam@mail.example".to_string(),
                org: GOOGLE_ORG.to_string(),
            })
        );
        assert_eq!(by("google").abbr, "GO");
        assert_eq!(by("google").label, "Google");
        assert_eq!(by("google").color, "#0d9488");

        // Edit all three subscriptions in accounts.json; `settings_saved` refreshes view metadata
        // immediately without requiring a new HTTP poll.
        let store = test_store(dir.path());
        let mut file = store.load().expect("accounts.json");
        for sub in &mut file.provider_subscriptions {
            match sub.account.org.as_str() {
                "google" => {
                    sub.abbr = "GM".to_string();
                    sub.label = "Gemini Work".to_string();
                    sub.color = "#2563eb".to_string();
                }
                "codex" => {
                    sub.abbr = "CX".to_string();
                    sub.label = "Codex Team".to_string();
                    sub.color = "#7c3aed".to_string();
                }
                "ollama" => {
                    sub.abbr = "OC".to_string();
                    sub.label = "Ollama Cloud".to_string();
                    sub.color = "#f97316".to_string();
                }
                _ => {}
            }
        }
        store.save(&file).expect("save edited subscriptions");

        let refreshed = runtime.settings_saved(&all_on, now + chrono::Duration::seconds(10));
        fn find<'a>(list: &'a [ProviderView], name: &str) -> &'a ProviderView {
            list.iter()
                .find(|v| v.provider == name)
                .expect("provider view")
        }
        assert_eq!(find(&refreshed, "google").abbr, "GM");
        assert_eq!(find(&refreshed, "google").label, "Gemini Work");
        assert_eq!(find(&refreshed, "google").color, "#2563eb");
        assert_eq!(find(&refreshed, "codex").abbr, "CX");
        assert_eq!(find(&refreshed, "codex").label, "Codex Team");
        assert_eq!(find(&refreshed, "codex").color, "#7c3aed");
        assert_eq!(find(&refreshed, "ollama").abbr, "OC");
        assert_eq!(find(&refreshed, "ollama").label, "Ollama Cloud");
        assert_eq!(find(&refreshed, "ollama").color, "#f97316");

        // A failed poll preserves account and subscription identity via `last_numbers`.
        let after_fail = runtime.poll_round(&all_on, now + chrono::Duration::minutes(5));
        assert!(find(&after_fail, "codex").error.is_some());
        assert_eq!(find(&after_fail, "codex").abbr, "CX");
        assert_eq!(find(&after_fail, "codex").label, "Codex Team");
        assert_eq!(find(&after_fail, "codex").color, "#7c3aed");
        assert!(find(&after_fail, "ollama").error.is_some());
        assert_eq!(find(&after_fail, "ollama").abbr, "OC");

        // Removing subscriptions from accounts.json resets card metadata to each provider's defaults.
        let mut empty = store.load().expect("accounts.json");
        empty.provider_subscriptions.clear();
        store.save(&empty).expect("clear subscriptions");
        let fallback = runtime.settings_saved(&all_on, now + chrono::Duration::minutes(5));
        assert_eq!(find(&fallback, "google").abbr, "GO");
        assert_eq!(find(&fallback, "google").label, "Google");
        assert_eq!(find(&fallback, "google").color, "#0d9488");
        assert_eq!(find(&fallback, "codex").abbr, "OA");
        assert_eq!(find(&fallback, "codex").label, "OpenAI");
        assert_eq!(find(&fallback, "codex").color, "#db2777");
        assert_eq!(find(&fallback, "ollama").abbr, "OL");
        assert_eq!(find(&fallback, "ollama").label, "Ollama");
        assert_eq!(find(&fallback, "ollama").color, "#ea580c");

        let _ = server.finish();
    }

    #[test]
    fn codex_login_views_carry_fetched_at_and_preserve_it_across_failed_polls() {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex");
        write_auth(&codex_home);

        let store = test_store(dir.path());
        let saved_acc = account(SAVED_ACCOUNT_ID);
        store
            .secrets()
            .set_codex(
                &providers::codex::secret_id(&saved_acc),
                &codex_login(SAVED_AUTH),
            )
            .expect("store second codex login");
        let mut file = store.load().expect("accounts.json");
        file.provider_subscriptions.push(ProviderSubscription {
            account: saved_acc.clone(),
            label: "OpenAI Lab".to_string(),
            abbr: "O2".to_string(),
            color: "#f59e0b".to_string(),
            plan: Some("Pro".to_string()),
            price: None,
            price_currency: None,
        });
        store.save(&file).expect("save accounts.json");

        // Round 1: both live (OA) and saved (O2) succeed.
        // Round 2: both fail (HTTP 500).
        // Round 3: live (OA) succeeds, saved (O2) fails (HTTP 500).
        let server = Fake::start(vec![
            (200, PLUS_ANSWER.to_string()),
            (200, PRO_ANSWER.to_string()),
            (500, "round 2 live fail".to_string()),
            (500, "round 2 saved fail".to_string()),
            (200, PLUS_ANSWER.to_string()),
            (500, "round 3 saved fail".to_string()),
        ]);
        let api = codex_api(&server.base);
        let mut runtime = test_runtime(dir.path(), api, &codex_home);

        let t1 = utc("2026-12-30T10:00:00Z");
        let t2 = utc("2026-12-30T10:05:00Z");
        let t3 = utc("2026-12-30T10:10:00Z");

        runtime.poll_round(&codex_on(), t1);
        let logins1 = runtime.codex_logins();
        assert_eq!(logins1.len(), 2);
        assert!(logins1[0].live);
        assert_eq!(logins1[0].abbr, "OA");
        assert_eq!(logins1[0].fetched_at, Some(t1));
        assert!(logins1[0].usage.is_some());
        assert!(!logins1[1].live);
        assert_eq!(logins1[1].abbr, "O2");
        assert_eq!(logins1[1].fetched_at, Some(t1));
        assert!(logins1[1].usage.is_some());

        // Round 2: both fail -> both keep their previous `fetched_at == Some(t1)` and `usage`.
        runtime.poll_round(&codex_on(), t2);
        let logins2 = runtime.codex_logins();
        assert_eq!(logins2.len(), 2);
        assert_eq!(logins2[0].state, CodexLoginState::Error);
        assert_eq!(logins2[0].fetched_at, Some(t1));
        assert!(logins2[0].usage.is_some());
        assert_eq!(logins2[1].state, CodexLoginState::Error);
        assert_eq!(logins2[1].fetched_at, Some(t1));
        assert!(logins2[1].usage.is_some());

        // Round 3: live succeeds (`Some(t3)`), saved still fails (`Some(t1)`).
        runtime.poll_round(&codex_on(), t3);
        let logins3 = runtime.codex_logins();
        assert_eq!(logins3.len(), 2);
        assert_eq!(logins3[0].state, CodexLoginState::Ok);
        assert_eq!(logins3[0].fetched_at, Some(t3));
        assert_eq!(logins3[1].state, CodexLoginState::Error);
        assert_eq!(logins3[1].fetched_at, Some(t1));

        let _ = server.finish();
    }
}
