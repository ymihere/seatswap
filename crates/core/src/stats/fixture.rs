//! The fixture every statistics test uses (step-c3.md, "The fixture every test
//! of this plan uses"), written as the app's own files: the history of host
//! `atlas`, `accounts.json` with the settings, `prices.json` and `fx.json`.
//! Every file goes through the module that owns it.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, FixedOffset, NaiveDate, Utc};

use crate::api::LimitKind;
use crate::history::{
    Event, EventKind, HistoryDir, LimitSample, Sample, SessionRecord, Source, TokenRecord,
    UpRecord, WindowRecord,
};
use crate::money::{price_key, Fx, ModelPrice, PricePoint, Prices};
use crate::project::ProjectKey;
use crate::projects::{self, Projects};
use crate::store::{
    Account, AccountsFile, FileSecrets, LoginState, ProviderSubscription, Settings, Store,
};
use crate::types::OAuthAccount;

use super::Ctx;

const LB_ID: &str = "7c1e4b2a9d3f4e6ab8c52f0a1d7e9b34";
const LB_ACC: &str = "6f1c2a9e-1d4b-4c7f-9a3e-8b5d2e6f1c04";
const LB_ORG: &str = "a92d7b31-5c8e-4f2a-9d6b-1e3c5a7f9b20";
const AC_ID: &str = "2b7d9c1e5a4f4c3b9e8d7f6a5b4c3d2e";
const AC_ACC: &str = "3b8d4c1f-7a2e-4d69-8f51-0c9a6e3b2d17";
const AC_ORG: &str = "d4f6a8c2-0e71-4b39-a5c8-7e2d1f6b3a90";

/// The fixture's history root. It has `path()` like the `TempDir` the tests
/// used to hold, so the tests that create a second host beside `atlas` read the
/// same folder as the fixture's own history. A test's `tiny()` keeps its
/// `TempDir` here, so the folder is removed when the `Tiny` is dropped;
/// `fixture::write` itself leaves the guard empty.
pub struct TinyDir {
    path: PathBuf,
    _guard: Option<Box<dyn std::any::Any + Send>>,
}

impl TinyDir {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Keep the test's temp folder alive for as long as this path is needed.
    #[cfg(test)]
    pub(crate) fn keep(&mut self, guard: Box<dyn std::any::Any + Send>) {
        self._guard = Some(guard);
    }
}

/// The fixture every test of this plan uses: host `atlas`, local time UTC,
/// "now" = Thu 19 Nov 2026 10:00.
pub struct Tiny {
    /// The history root: `<root>/history`, the folder the `atlas` host folder
    /// lives in.
    pub dir: TinyDir,
    pub history: HistoryDir,
    pub accounts: Vec<Account>,
    /// The provider subscriptions `accounts.json` stores; a test adds them
    /// when its records belong to one (decision P-2 1).
    pub provider_subscriptions: Vec<ProviderSubscription>,
    pub settings: Settings,
    pub prices: Prices,
    pub fx: Fx,
    pub projects: Projects,
    /// The stats page's history read warnings; a test starts it empty.
    pub warnings: RefCell<Vec<String>>,
    pub now: DateTime<Utc>,
    pub offset: FixedOffset,
    pub windows: Vec<WindowRecord>,
}

impl Tiny {
    pub fn ctx(&self) -> Ctx<'_> {
        Ctx {
            history: &self.history,
            accounts: &self.accounts,
            provider_subscriptions: &self.provider_subscriptions,
            settings: &self.settings,
            prices: &self.prices,
            fx: &self.fx,
            projects: &self.projects,
            warnings: &self.warnings,
            now: self.now,
            zone: self.offset,
        }
    }
}

#[cfg(test)]
impl Tiny {
    pub(crate) fn lb(&self) -> &Account {
        &self.accounts[0]
    }

    pub(crate) fn ac(&self) -> &Account {
        &self.accounts[1]
    }

    pub(crate) fn lb_ref(&self) -> crate::history::AccountRef {
        crate::history::AccountRef::of(self.lb())
    }

    pub(crate) fn ac_ref(&self) -> crate::history::AccountRef {
        crate::history::AccountRef::of(self.ac())
    }
}

/// Write the whole fixture as seatswap's own files under `root`: the history
/// in the folder `AppPaths::at(root)` uses, `accounts.json`, `prices.json` and
/// `fx.json`. A file that cannot be written is an error with its reason.
pub fn write(root: &Path) -> Result<Tiny, String> {
    match std::fs::read_dir(root) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                return Err(format!("{} is not empty", root.display()));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("cannot read {}: {error}", root.display())),
    }

    let now = utc("2026-11-19T10:00:00Z")?;
    let offset =
        FixedOffset::east_opt(0).ok_or_else(|| "the UTC offset cannot be built".to_string())?;

    let accounts = vec![
        account(LB_ID, LB_ACC, LB_ORG, "LB", "Max", 180.0, "#3b82f6")?,
        account(
            AC_ID,
            AC_ACC,
            AC_ORG,
            "AC",
            "Team Premium",
            140.0,
            "#f59e0b",
        )?,
    ];
    let lb = crate::history::AccountRef::of(&accounts[0]);
    let ac = crate::history::AccountRef::of(&accounts[1]);

    let atlas = ProjectKey::Repo("github.com/sam/atlas".to_string());
    let acme_kb = ProjectKey::Repo("github.com/acme/acme-kb".to_string());
    let engine = "/home/sam/projects/atlas/engine";
    let frontend = "/home/sam/projects/atlas/frontend";
    let acme_folder = "/home/sam/projects/acme-kb";

    let windows = vec![
        weekly_window(
            &ac,
            utc("2026-11-02T02:00:00Z")?,
            utc("2026-11-09T02:00:00Z")?,
            50.0,
            "Team Premium",
        ),
        weekly_window(
            &lb,
            utc("2026-11-02T17:00:00Z")?,
            utc("2026-11-09T17:00:00Z")?,
            100.0,
            "Max",
        ),
        weekly_window(
            &ac,
            utc("2026-11-09T02:00:00Z")?,
            utc("2026-11-16T02:00:00Z")?,
            90.0,
            "Team Premium",
        ),
        weekly_window(
            &lb,
            utc("2026-11-09T17:00:00Z")?,
            utc("2026-11-16T17:00:00Z")?,
            80.0,
            "Max",
        ),
    ];

    let events = vec![
        Event {
            t: utc("2026-11-02T08:00:00Z")?,
            kind: EventKind::Live {
                account: Some(lb.clone()),
            },
        },
        Event {
            t: utc("2026-11-07T10:00:00Z")?,
            kind: EventKind::Blocked {
                account: lb.clone(),
                k: LimitKind::WeeklyAll,
                m: None,
            },
        },
        Event {
            t: utc("2026-11-07T12:00:00Z")?,
            kind: EventKind::Switch {
                from: Some(lb.clone()),
                to: ac.clone(),
                by: crate::history::By::User,
                reason: None,
                cwd: None,
                sessions: None,
                waited_secs: None,
            },
        },
        Event {
            t: utc("2026-11-09T17:00:00Z")?,
            kind: EventKind::Unblocked {
                account: lb.clone(),
                k: LimitKind::WeeklyAll,
                m: None,
            },
        },
        Event {
            t: utc("2026-11-10T09:00:00Z")?,
            kind: EventKind::Switch {
                from: Some(ac.clone()),
                to: lb.clone(),
                by: crate::history::By::Auto,
                reason: None,
                cwd: None,
                sessions: None,
                waited_secs: Some(120),
            },
        },
        Event {
            t: utc("2026-11-12T15:00:00Z")?,
            kind: EventKind::Switch {
                from: Some(lb.clone()),
                to: ac.clone(),
                by: crate::history::By::Agent,
                reason: None,
                cwd: None,
                sessions: None,
                waited_secs: None,
            },
        },
        Event {
            t: utc("2026-11-13T02:00:00Z")?,
            kind: EventKind::Blocked {
                account: ac.clone(),
                k: LimitKind::Session,
                m: None,
            },
        },
        Event {
            t: utc("2026-11-13T03:00:00Z")?,
            kind: EventKind::Unblocked {
                account: ac.clone(),
                k: LimitKind::Session,
                m: None,
            },
        },
        Event {
            t: utc("2026-11-14T10:30:00Z")?,
            kind: EventKind::Waited {
                session: "s3".to_string(),
                project: atlas.clone(),
                secs: 600,
            },
        },
    ];

    let tokens = vec![
        token("2026-11-03T09:00:00Z", "s1", engine, &atlas, 1_000_000)?,
        token("2026-11-03T10:00:00Z", "s1", engine, &atlas, 1_000_000)?,
        token(
            "2026-11-08T09:00:00Z",
            "s2",
            acme_folder,
            &acme_kb,
            1_000_000,
        )?,
        token("2026-11-11T09:00:00Z", "s4", engine, &atlas, 1_000_000)?,
        token("2026-11-14T10:00:00Z", "s3", frontend, &atlas, 2_000_000)?,
        token("2026-11-14T11:00:00Z", "s3", frontend, &atlas, 1_000_000)?,
    ];

    let sessions = vec![
        session(
            "s1",
            engine,
            &atlas,
            "2026-11-03T09:00:00Z",
            "2026-11-03T11:00:00Z",
            "2026-11-03T11:05:00Z",
        )?,
        session(
            "s2",
            acme_folder,
            &acme_kb,
            "2026-11-08T09:00:00Z",
            "2026-11-08T10:00:00Z",
            "2026-11-08T10:05:00Z",
        )?,
        session(
            "s4",
            engine,
            &atlas,
            "2026-11-11T09:00:00Z",
            "2026-11-11T10:00:00Z",
            "2026-11-11T10:05:00Z",
        )?,
        session(
            "s3",
            frontend,
            &atlas,
            "2026-11-14T10:00:00Z",
            "2026-11-14T12:00:00Z",
            "2026-11-14T12:05:00Z",
        )?,
    ];

    let samples = vec![
        Sample {
            t: now - Duration::minutes(1),
            account: lb.clone(),
            src: Source::Poll,
            l: vec![LimitSample {
                k: LimitKind::WeeklyAll,
                m: None,
                p: 30.0,
                r: Some(utc("2026-11-23T17:00:00Z")?),
                b: true,
            }],
        },
        Sample {
            t: now - Duration::minutes(1),
            account: ac.clone(),
            src: Source::Poll,
            l: vec![LimitSample {
                k: LimitKind::WeeklyAll,
                m: None,
                p: 40.0,
                r: Some(utc("2026-11-23T02:00:00Z")?),
                b: true,
            }],
        },
    ];

    let mut ups = Vec::new();
    let mut at = utc("2026-11-03T08:00:00Z")?;
    while at <= utc("2026-11-03T12:00:00Z")? {
        ups.push(UpRecord { t: at });
        at += Duration::minutes(5);
    }

    let mut prices = Prices::default();
    prices.models.insert(
        price_key("anthropic", "claude-opus-5-5"),
        vec![PricePoint {
            from: utc("2026-01-01T00:00:00Z")?,
            price: ModelPrice {
                input: 4.0,
                output: 20.0,
                cache_write: 5.0,
                cache_read: 0.2,
                tiered: false,
            },
        }],
    );
    let mut fx = Fx {
        currency: "EUR".to_string(),
        ..Fx::default()
    };
    let rate_day = NaiveDate::from_ymd_opt(2026, 1, 1)
        .ok_or_else(|| "the fixture's rate day cannot be built".to_string())?;
    fx.take(rate_day, 1.0);
    let settings = Settings {
        currency: Some("EUR".to_string()),
        host_name: Some("atlas".to_string()),
        ..Settings::default()
    };

    let app = crate::paths::AppPaths::at(root);
    let history = HistoryDir::open(&app, &settings).map_err(|error| error.to_string())?;
    history
        .append_many(&windows)
        .map_err(|error| error.to_string())?;
    history
        .append_many(&events)
        .map_err(|error| error.to_string())?;
    history
        .append_many(&tokens)
        .map_err(|error| error.to_string())?;
    history
        .append_many(&sessions)
        .map_err(|error| error.to_string())?;
    history
        .append_many(&samples)
        .map_err(|error| error.to_string())?;
    history
        .append_many(&ups)
        .map_err(|error| error.to_string())?;

    let file = AccountsFile {
        accounts: accounts.clone(),
        settings: settings.clone(),
        ..AccountsFile::default()
    };
    Store::new(app.clone(), Box::new(FileSecrets::new(app.secrets_dir())))
        .save(&file)
        .map_err(|error| error.to_string())?;
    prices.save(&app).map_err(|error| error.to_string())?;
    fx.save(&app).map_err(|error| error.to_string())?;

    let (projects, _warnings) =
        projects::load(&history, &accounts).map_err(|error| error.to_string())?;

    Ok(Tiny {
        dir: TinyDir {
            path: history.root().to_path_buf(),
            _guard: None,
        },
        history,
        accounts,
        provider_subscriptions: Vec::new(),
        settings,
        prices,
        fx,
        projects,
        warnings: RefCell::new(Vec::new()),
        now,
        offset,
        windows,
    })
}

fn utc(text: &str) -> Result<DateTime<Utc>, String> {
    text.parse::<DateTime<Utc>>()
        .map_err(|error| format!("the fixture date {text:?}: {error}"))
}

fn account(
    id: &str,
    acc: &str,
    org: &str,
    abbr: &str,
    plan: &str,
    price: f64,
    color: &str,
) -> Result<Account, String> {
    Ok(Account {
        id: id.to_string(),
        account_uuid: acc.to_string(),
        organization_uuid: org.to_string(),
        label: abbr.to_string(),
        abbr: abbr.to_string(),
        color: color.to_string(),
        email: Some(format!("{}@mail.example", abbr.to_ascii_lowercase())),
        org_name: None,
        plan: Some(plan.to_string()),
        price: Some(price),
        price_currency: Some("EUR".to_string()),
        oauth_account: OAuthAccount(serde_json::Map::new()),
        added_at: utc("2026-11-01T00:00:00Z")?,
        last_used_at: None,
        login_state: LoginState::Ok,
        login_ends_at_ms: None,
        auto_burn: true,
    })
}

fn weekly_window(
    account: &crate::history::AccountRef,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    final_percent: f64,
    plan: &str,
) -> WindowRecord {
    WindowRecord {
        account: account.clone(),
        k: LimitKind::WeeklyAll,
        m: None,
        start: Some(start),
        end,
        final_percent,
        lost: Some(100.0 - final_percent),
        last_sample: end - Duration::minutes(2),
        plan: Some(plan.to_string()),
        uncertain: false,
        reset: false,
        from: None,
    }
}

fn token(
    t: &str,
    session: &str,
    cwd: &str,
    project: &ProjectKey,
    out: u64,
) -> Result<TokenRecord, String> {
    Ok(TokenRecord {
        t: utc(t)?,
        minutes: 60,
        session: session.to_string(),
        cwd: cwd.to_string(),
        project: project.clone(),
        model: "claude-opus-5-5".to_string(),
        input: 0,
        out,
        cw: 0,
        cr: 0,
        answers: 1,
        agent_answers: 0,
        company: None,
    })
}

fn session(
    session: &str,
    cwd: &str,
    project: &ProjectKey,
    first: &str,
    last: &str,
    closed_at: &str,
) -> Result<SessionRecord, String> {
    Ok(SessionRecord {
        t: utc(closed_at)?,
        session: session.to_string(),
        cwd: cwd.to_string(),
        project: project.clone(),
        entrypoint: Some("cli".to_string()),
        title: None,
        first: utc(first)?,
        last: utc(last)?,
        agents_started: 0,
        agents_finished: 0,
        closed: true,
    })
}

const PR_ID: &str = "c0a1b2d3-e4f5-4a6b-8c7d-9e0f1a2b3c4d";
const PR_ACC: &str = "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d";
const PR_ORG: &str = "1f2e3d4c-5b6a-4c7d-8e9f-0a1b2c3d4e5f";
const OA_ACC: &str = "0f3a6c2e-7b1d-4e9a-8c5f-2d4b6a8e0c13";
const GO_ACC: &str = "sam@mail.example";

/// Write the rich 5-week demo history on top of [`write`] (G-1): hosts `atlas`
/// and `vega`, LB early-reset 100 % + 48 %, AC plan and price change inside the
/// range, OA with a not-read week between two read weeks and a not-read running
/// week, OL with a month ending inside the range, GO with two read weeks and no
/// recorded work, PR stored with a price and never read, two `qwen-local`
/// records, Claude work with no known account, and 50 minutes blocked on `atlas`.
pub fn write_demo(root: &Path) -> Result<Tiny, String> {
    let mut tiny = write(root)?;
    let lb = crate::history::AccountRef::of(&tiny.accounts[0]);
    let ac = crate::history::AccountRef::of(&tiny.accounts[1]);
    let pr_account = account(PR_ID, PR_ACC, PR_ORG, "PR", "Ultra", 180.0, "#8b5cf6")?;
    tiny.accounts.push(pr_account);

    let oa = crate::history::AccountRef {
        acc: OA_ACC.to_string(),
        org: crate::providers::CODEX_ORG.to_string(),
    };
    let ol = crate::history::AccountRef {
        acc: crate::providers::OLLAMA_ORG.to_string(),
        org: crate::providers::OLLAMA_ORG.to_string(),
    };
    let go = crate::history::AccountRef {
        acc: GO_ACC.to_string(),
        org: crate::providers::GOOGLE_ORG.to_string(),
    };
    tiny.provider_subscriptions = vec![
        ProviderSubscription {
            account: oa.clone(),
            label: "OpenAI".to_string(),
            abbr: "OA".to_string(),
            color: "#db2777".to_string(),
            plan: Some("Plus".to_string()),
            price: Some(23.0),
            price_currency: Some("EUR".to_string()),
        },
        ProviderSubscription {
            account: ol.clone(),
            label: "Ollama".to_string(),
            abbr: "OL".to_string(),
            color: "#ea580c".to_string(),
            plan: Some("Pro".to_string()),
            price: Some(20.0),
            price_currency: Some("EUR".to_string()),
        },
        ProviderSubscription {
            account: go.clone(),
            label: "Google".to_string(),
            abbr: "GO".to_string(),
            color: "#0d9488".to_string(),
            plan: Some("Google AI Pro".to_string()),
            price: Some(21.99),
            price_currency: Some("EUR".to_string()),
        },
    ];

    // Extra model prices (leaving `qwen-local` unpriced for R6).
    let jan1 = utc("2026-01-01T00:00:00Z")?;
    tiny.prices.models.insert(
        price_key("anthropic", "claude-sonnet-5-5"),
        vec![PricePoint {
            from: jan1,
            price: ModelPrice {
                input: 3.0,
                output: 15.0,
                cache_write: 3.75,
                cache_read: 0.3,
                tiered: false,
            },
        }],
    );
    tiny.prices.models.insert(
        price_key("openai", "gpt-5-codex"),
        vec![PricePoint {
            from: jan1,
            price: ModelPrice {
                input: 1.5,
                output: 10.0,
                cache_write: 0.0,
                cache_read: 0.25,
                tiered: false,
            },
        }],
    );
    tiny.prices.models.insert(
        price_key("ollama-cloud", "deepseek-v4.1-flash"),
        vec![PricePoint {
            from: jan1,
            price: ModelPrice {
                input: 1.0,
                output: 10.0,
                cache_write: 0.0,
                cache_read: 0.0,
                tiered: false,
            },
        }],
    );
    tiny.prices.models.insert(
        price_key("google", "gemini-3.5-pro"),
        vec![PricePoint {
            from: jan1,
            price: ModelPrice {
                input: 2.0,
                output: 12.0,
                cache_write: 0.0,
                cache_read: 0.2,
                tiered: false,
            },
        }],
    );

    let atlas = ProjectKey::Repo("github.com/sam/atlas".to_string());
    let acme_kb = ProjectKey::Repo("github.com/acme/acme-kb".to_string());
    let ledger = ProjectKey::Repo("github.com/ledger-co/ledger".to_string());
    let notes = ProjectKey::Folder("/home/sam/notes".to_string());
    let engine = "/home/sam/projects/atlas/engine";
    let frontend = "/home/sam/projects/atlas/frontend";
    let api_dir = "/home/sam/projects/atlas/api";
    let acme_folder = "/home/sam/projects/acme-kb";
    let ledger_dir = "/home/sam/projects/ledger";
    let notes_dir = "/home/sam/notes";

    // Project org link so AC is acme's subscription (for the matrix sentences).
    tiny.history
        .append(&crate::projects::ProjectsLogRecord {
            t: utc("2026-10-18T00:00:00Z")?,
            edit: crate::projects::ProjectEdit::AccountOrg {
                account: ac.clone(),
                org: Some("acme".to_string()),
            },
        })
        .map_err(|e| e.to_string())?;

    // Windows spanning all 5 calendar weeks (19 Oct, 26 Oct, 2 Nov, 9 Nov, 16 Nov).
    let extra_windows = vec![
        // Week 0 (19 Oct) & Week 1 (26 Oct) for LB and AC.
        weekly_window(
            &ac,
            utc("2026-10-19T02:00:00Z")?,
            utc("2026-10-26T02:00:00Z")?,
            72.0,
            "Max 5x",
        ),
        weekly_window(
            &lb,
            utc("2026-10-19T17:00:00Z")?,
            utc("2026-10-26T17:00:00Z")?,
            92.0,
            "Max",
        ),
        weekly_window(
            &ac,
            utc("2026-10-26T02:00:00Z")?,
            utc("2026-11-02T02:00:00Z")?,
            84.0,
            "Max 5x",
        ),
        // LB Week 1 (26 Oct): 100 % with early reset, then 48 % after reset -> 148 %.
        WindowRecord {
            account: lb.clone(),
            k: LimitKind::WeeklyAll,
            m: None,
            start: Some(utc("2026-10-26T17:00:00Z")?),
            end: utc("2026-10-29T17:00:00Z")?,
            final_percent: 100.0,
            lost: Some(0.0),
            last_sample: utc("2026-10-29T16:55:00Z")?,
            plan: Some("Max".to_string()),
            uncertain: false,
            reset: true,
            from: None,
        },
        WindowRecord {
            account: lb.clone(),
            k: LimitKind::WeeklyAll,
            m: None,
            start: Some(utc("2026-10-29T17:00:00Z")?),
            end: utc("2026-11-02T17:00:00Z")?,
            final_percent: 48.0,
            lost: Some(52.0),
            last_sample: utc("2026-11-02T16:55:00Z")?,
            plan: Some("Max".to_string()),
            uncertain: false,
            reset: false,
            from: Some(0.0),
        },
        // OA: read Week 1 (26 Oct), NOT read Week 2 (2 Nov), read Week 3 (9 Nov),
        // NOT read Week 4 (16 Nov running).
        weekly_window(
            &oa,
            utc("2026-10-26T06:00:00Z")?,
            utc("2026-11-02T06:00:00Z")?,
            55.0,
            "Plus",
        ),
        weekly_window(
            &oa,
            utc("2026-11-09T06:00:00Z")?,
            utc("2026-11-16T06:00:00Z")?,
            40.0,
            "Plus",
        ),
        // OL: finished month ending inside Week 3 (9 Nov) -> Weeks 0..2 are monthWeeks.
        WindowRecord {
            account: ol.clone(),
            k: LimitKind::Other("monthly_credits".to_string()),
            m: None,
            start: None,
            end: utc("2026-11-10T22:00:00Z")?,
            final_percent: 85.0,
            lost: None,
            last_sample: utc("2026-11-10T21:55:00Z")?,
            plan: Some("Pro".to_string()),
            uncertain: false,
            reset: false,
            from: None,
        },
        // GO: two finished read weeks (2 Nov with Antigravity records on atlas,
        // 9 Nov without records so Projects still shows noRecord).
        weekly_window(
            &go,
            utc("2026-11-02T06:00:00Z")?,
            utc("2026-11-09T06:00:00Z")?,
            65.0,
            "Google AI Pro",
        ),
        weekly_window(
            &go,
            utc("2026-11-09T06:00:00Z")?,
            utc("2026-11-16T06:00:00Z")?,
            50.0,
            "Google AI Pro",
        ),
    ];
    tiny.history
        .append_many(&extra_windows)
        .map_err(|e| e.to_string())?;
    tiny.windows.extend(extra_windows);

    let extra_events = vec![
        // AC baseline price 100 EUR before the range, then plan & price change on 2 Nov.
        Event {
            t: utc("2026-10-01T00:00:00Z")?,
            kind: EventKind::PriceChanged {
                account: ac.clone(),
                amount: Some(100.0),
                currency: Some("EUR".to_string()),
            },
        },
        Event {
            t: utc("2026-11-02T00:00:00Z")?,
            kind: EventKind::PriceChanged {
                account: ac.clone(),
                amount: Some(140.0),
                currency: Some("EUR".to_string()),
            },
        },
        Event {
            t: utc("2026-11-02T00:00:00Z")?,
            kind: EventKind::PlanChanged {
                account: ac.clone(),
                from: Some("Max 5x".to_string()),
                to: Some("Team Premium".to_string()),
            },
        },
        // Earlier live timeline on atlas across Weeks 0 and 1.
        Event {
            t: utc("2026-10-19T08:00:00Z")?,
            kind: EventKind::Live {
                account: Some(lb.clone()),
            },
        },
        Event {
            t: utc("2026-10-22T09:00:00Z")?,
            kind: EventKind::Switch {
                from: Some(lb.clone()),
                to: ac.clone(),
                by: crate::history::By::Auto,
                reason: None,
                cwd: None,
                sessions: None,
                waited_secs: None,
            },
        },
        Event {
            t: utc("2026-10-27T08:00:00Z")?,
            kind: EventKind::Switch {
                from: Some(ac.clone()),
                to: lb.clone(),
                by: crate::history::By::User,
                reason: None,
                cwd: None,
                sessions: None,
                waited_secs: None,
            },
        },
        Event {
            t: utc("2026-10-30T10:00:00Z")?,
            kind: EventKind::Switch {
                from: Some(lb.clone()),
                to: ac.clone(),
                by: crate::history::By::Auto,
                reason: None,
                cwd: None,
                sessions: None,
                waited_secs: None,
            },
        },
        // Close write(root)'s 7 Nov 10:00 LB block at 10:50 -> exact 50 minutes blocked.
        Event {
            t: utc("2026-11-07T10:50:00Z")?,
            kind: EventKind::Unblocked {
                account: lb.clone(),
                k: LimitKind::WeeklyAll,
                m: None,
            },
        },
        // Running week (16..19 Nov): switch to LB on Monday, brief unknown-account
        // hour on Tuesday 06:00..07:00, then AC from Tuesday 07:00 on.
        Event {
            t: utc("2026-11-16T08:00:00Z")?,
            kind: EventKind::Switch {
                from: Some(ac.clone()),
                to: lb.clone(),
                by: crate::history::By::Auto,
                reason: None,
                cwd: None,
                sessions: None,
                waited_secs: None,
            },
        },
        Event {
            t: utc("2026-11-17T06:00:00Z")?,
            kind: EventKind::Live { account: None },
        },
        Event {
            t: utc("2026-11-17T07:00:00Z")?,
            kind: EventKind::Live {
                account: Some(ac.clone()),
            },
        },
    ];
    tiny.history
        .append_many(&extra_events)
        .map_err(|e| e.to_string())?;

    // Extra samples:
    // - LB pair on 3 Nov bracketing > $100 of work (with cache reads) for `fullWeek`.
    // - OL running next-month sample (ends 10 Dec -> Week 4 is a monthWeek too).
    // - GO running week sample (Week 4).
    let extra_samples = vec![
        Sample {
            t: utc("2026-11-03T08:50:00Z")?,
            account: lb.clone(),
            src: Source::Poll,
            l: vec![LimitSample {
                k: LimitKind::WeeklyAll,
                m: None,
                p: 10.0,
                r: Some(utc("2026-11-09T17:00:00Z")?),
                b: false,
            }],
        },
        Sample {
            t: utc("2026-11-03T12:10:00Z")?,
            account: lb.clone(),
            src: Source::Poll,
            l: vec![LimitSample {
                k: LimitKind::WeeklyAll,
                m: None,
                p: 20.0,
                r: Some(utc("2026-11-09T17:00:00Z")?),
                b: false,
            }],
        },
        Sample {
            t: tiny.now - Duration::minutes(5),
            account: ol.clone(),
            src: Source::Poll,
            l: vec![LimitSample {
                k: LimitKind::Other("monthly_credits".to_string()),
                m: None,
                p: 30.0,
                r: Some(utc("2026-12-10T22:00:00Z")?),
                b: false,
            }],
        },
        Sample {
            t: tiny.now - Duration::minutes(4),
            account: go.clone(),
            src: Source::Poll,
            l: vec![LimitSample {
                k: LimitKind::WeeklyAll,
                m: None,
                p: 20.0,
                r: Some(utc("2026-11-23T06:00:00Z")?),
                b: false,
            }],
        },
    ];
    tiny.history
        .append_many(&extra_samples)
        .map_err(|e| e.to_string())?;

    let tok = |t: &str,
               sess: &str,
               cwd: &str,
               project: &ProjectKey,
               model: &str,
               out: u64,
               cr: u64,
               answers: u32,
               agent_answers: u32|
     -> Result<TokenRecord, String> {
        Ok(TokenRecord {
            t: utc(t)?,
            minutes: 60,
            session: sess.to_string(),
            cwd: cwd.to_string(),
            project: project.clone(),
            model: model.to_string(),
            input: out / 4,
            out,
            cw: out / 5,
            cr,
            answers,
            agent_answers,
            company: None,
        })
    };

    let extra_tokens = vec![
        // Week 0 (19 Oct): LB & AC across atlas, acme-kb, ledger.
        tok(
            "2026-10-20T09:00:00Z",
            "d01",
            engine,
            &atlas,
            "claude-opus-5-5",
            1_400_000,
            4_000_000,
            18,
            6,
        )?,
        tok(
            "2026-10-20T10:00:00Z",
            "d01",
            engine,
            &atlas,
            "claude-sonnet-5-5",
            900_000,
            2_500_000,
            12,
            4,
        )?,
        tok(
            "2026-10-23T14:00:00Z",
            "d02",
            acme_folder,
            &acme_kb,
            "claude-opus-5-5",
            1_100_000,
            3_000_000,
            14,
            2,
        )?,
        // Week 1 (26 Oct): LB & AC across atlas/api, ledger, acme-kb.
        tok(
            "2026-10-28T10:00:00Z",
            "d03",
            api_dir,
            &atlas,
            "claude-opus-5-5",
            1_800_000,
            5_000_000,
            22,
            8,
        )?,
        tok(
            "2026-10-28T11:00:00Z",
            "d03",
            api_dir,
            &atlas,
            "claude-sonnet-5-5",
            1_200_000,
            3_000_000,
            15,
            5,
        )?,
        tok(
            "2026-10-30T15:00:00Z",
            "d04",
            acme_folder,
            &acme_kb,
            "claude-opus-5-5",
            1_300_000,
            3_500_000,
            16,
            4,
        )?,
        // Week 2 (2 Nov): inside LB's 3 Nov measured sample pair (4M out + 10M cache read -> >$100).
        tok(
            "2026-11-03T11:00:00Z",
            "s1",
            engine,
            &atlas,
            "claude-opus-5-5",
            4_000_000,
            10_000_000,
            24,
            10,
        )?,
        // Week 2 (4 Nov): Antigravity (`agy`) on atlas under GO's first read week
        // (GO's second read week 9 Nov intentionally has no records -> noRecord).
        TokenRecord {
            t: utc("2026-11-04T14:00:00Z")?,
            minutes: 5,
            session: "d12".to_string(),
            cwd: engine.to_string(),
            project: atlas.clone(),
            model: "gemini-3.5-pro-high".to_string(),
            input: 250_000,
            out: 900_000,
            cw: 0,
            cr: 1_200_000,
            answers: 8,
            agent_answers: 0,
            company: Some(crate::money::Company::Google),
        },
        TokenRecord {
            t: utc("2026-11-04T14:05:00Z")?,
            minutes: 5,
            session: "d12".to_string(),
            cwd: engine.to_string(),
            project: atlas.clone(),
            model: "gemini-3.5-pro-high".to_string(),
            input: 100_000,
            out: 300_000,
            cw: 0,
            cr: 400_000,
            answers: 4,
            agent_answers: 4,
            company: Some(crate::money::Company::Google),
        },
        // Week 3 (9 Nov): Codex (OA) on ledger, Ollama (OL) on notes, first `qwen-local` on notes.
        tok(
            "2026-11-11T15:00:00Z",
            "d05",
            ledger_dir,
            &ledger,
            "gpt-5-codex",
            1_600_000,
            2_000_000,
            20,
            6,
        )?,
        tok(
            "2026-11-10T16:00:00Z",
            "d06",
            notes_dir,
            &notes,
            "deepseek-v4.1-flash:cloud",
            1_200_000,
            0,
            15,
            0,
        )?,
        // Two tokens of `qwen-local` (1 in Week 3, 1 in Week 4 -> 2 total in weeks5).
        TokenRecord {
            t: utc("2026-11-12T17:00:00Z")?,
            minutes: 5,
            session: "d07".to_string(),
            cwd: notes_dir.to_string(),
            project: notes.clone(),
            model: "qwen-local".to_string(),
            input: 0,
            out: 1,
            cw: 0,
            cr: 0,
            answers: 1,
            agent_answers: 0,
            company: None,
        },
        // Week 4 (16 Nov, ThisWeek): LB on atlas (after 17:00 when LB's Week 4
        // running window starts), unknown-account Claude on atlas, AC on acme-kb,
        // second token of `qwen-local` on notes.
        tok(
            "2026-11-16T18:00:00Z",
            "d08",
            frontend,
            &atlas,
            "claude-opus-5-5",
            1_900_000,
            5_000_000,
            20,
            8,
        )?,
        tok(
            "2026-11-16T19:00:00Z",
            "d08",
            frontend,
            &atlas,
            "claude-sonnet-5-5",
            1_100_000,
            3_000_000,
            14,
            6,
        )?,
        // Claude work with no known account (Live { None } at 17 Nov 06:00..07:00).
        tok(
            "2026-11-17T06:15:00Z",
            "d09",
            engine,
            &atlas,
            "claude-opus-5-5",
            600_000,
            1_200_000,
            8,
            0,
        )?,
        tok(
            "2026-11-18T11:00:00Z",
            "d10",
            acme_folder,
            &acme_kb,
            "claude-opus-5-5",
            1_500_000,
            4_000_000,
            16,
            4,
        )?,
        TokenRecord {
            t: utc("2026-11-18T16:00:00Z")?,
            minutes: 5,
            session: "d11".to_string(),
            cwd: notes_dir.to_string(),
            project: notes.clone(),
            model: "qwen-local".to_string(),
            input: 0,
            out: 1,
            cw: 0,
            cr: 0,
            answers: 1,
            agent_answers: 0,
            company: None,
        },
    ];
    tiny.history
        .append_many(&extra_tokens)
        .map_err(|e| e.to_string())?;

    let demo_session = |id: &str,
                        cwd: &str,
                        project: &ProjectKey,
                        title: &str,
                        first: &str,
                        last: &str,
                        closed_at: &str,
                        agents: u32|
     -> Result<SessionRecord, String> {
        Ok(SessionRecord {
            t: utc(closed_at)?,
            session: id.to_string(),
            cwd: cwd.to_string(),
            project: project.clone(),
            entrypoint: Some("cli".to_string()),
            title: Some(title.to_string()),
            first: utc(first)?,
            last: utc(last)?,
            agents_started: agents,
            agents_finished: agents,
            closed: true,
        })
    };
    let extra_sessions = vec![
        demo_session(
            "s1",
            engine,
            &atlas,
            "Rewrite weekly ledger",
            "2026-11-03T09:00:00Z",
            "2026-11-03T12:00:00Z",
            "2026-11-03T12:05:00Z",
            3,
        )?,
        demo_session(
            "d01",
            engine,
            &atlas,
            "Split money rules",
            "2026-10-20T09:00:00Z",
            "2026-10-20T11:00:00Z",
            "2026-10-20T11:05:00Z",
            2,
        )?,
        demo_session(
            "d03",
            api_dir,
            &atlas,
            "Add export fixtures",
            "2026-10-28T10:00:00Z",
            "2026-10-28T12:00:00Z",
            "2026-10-28T12:05:00Z",
            4,
        )?,
        demo_session(
            "d05",
            ledger_dir,
            &ledger,
            "Audit ledger totals",
            "2026-11-11T15:00:00Z",
            "2026-11-11T16:00:00Z",
            "2026-11-11T16:05:00Z",
            1,
        )?,
        demo_session(
            "d08",
            frontend,
            &atlas,
            "Update overview bars",
            "2026-11-16T18:00:00Z",
            "2026-11-16T20:00:00Z",
            "2026-11-16T20:05:00Z",
            2,
        )?,
        demo_session(
            "d10",
            acme_folder,
            &acme_kb,
            "Index knowledge base",
            "2026-11-18T11:00:00Z",
            "2026-11-18T12:00:00Z",
            "2026-11-18T12:05:00Z",
            1,
        )?,
    ];
    tiny.history
        .append_many(&extra_sessions)
        .map_err(|e| e.to_string())?;

    // Up records on atlas across the last 7 days so last7 shows work + on + off.
    let mut atlas_ups = Vec::new();
    for day in 13..=19 {
        let end_hour = if day == 19 { 9 } else { 18 };
        for hour in 8..=end_hour {
            atlas_ups.push(UpRecord {
                t: utc(&format!("2026-11-{day:02}T{hour:02}:10:00Z"))?,
            });
        }
    }
    tiny.history
        .append_many(&atlas_ups)
        .map_err(|e| e.to_string())?;

    // Second host: `vega`.
    let vega = HistoryDir::at(tiny.dir.path(), "vega");
    vega.append_many(&[
        Event {
            t: utc("2026-10-19T08:00:00Z")?,
            kind: EventKind::Live {
                account: Some(lb.clone()),
            },
        },
        Event {
            t: utc("2026-11-10T08:00:00Z")?,
            kind: EventKind::Switch {
                from: Some(lb.clone()),
                to: ac.clone(),
                by: crate::history::By::User,
                reason: None,
                cwd: None,
                sessions: None,
                waited_secs: None,
            },
        },
    ])
    .map_err(|e| e.to_string())?;
    crate::atomic::write_atomic(
        &tiny.dir.path().join("vega/host.json"),
        b"{\"machineId\":\"0b4e7c22-6a1d-4e3f-8c59-2d7a9e1b4f60\"}",
        crate::atomic::Access::Private,
    )
    .map_err(|e| e.to_string())?;

    let vega_tokens = vec![
        tok(
            "2026-10-29T19:00:00Z",
            "v01",
            ledger_dir,
            &ledger,
            "claude-opus-5-5",
            1_300_000,
            3_200_000,
            16,
            3,
        )?,
        tok(
            "2026-11-05T20:00:00Z",
            "v02",
            ledger_dir,
            &ledger,
            "claude-sonnet-5-5",
            1_700_000,
            4_100_000,
            20,
            5,
        )?,
        tok(
            "2026-11-13T19:00:00Z",
            "v03",
            engine,
            &atlas,
            "claude-opus-5-5",
            1_400_000,
            3_600_000,
            18,
            4,
        )?,
        tok(
            "2026-11-17T20:00:00Z",
            "v04",
            ledger_dir,
            &ledger,
            "claude-sonnet-5-5",
            1_200_000,
            2_800_000,
            14,
            3,
        )?,
    ];
    vega.append_many(&vega_tokens).map_err(|e| e.to_string())?;
    vega.append_many(&[
        demo_session(
            "v02",
            ledger_dir,
            &ledger,
            "Check nightly builds",
            "2026-11-05T20:00:00Z",
            "2026-11-05T21:00:00Z",
            "2026-11-05T21:05:00Z",
            2,
        )?,
        demo_session(
            "v03",
            engine,
            &atlas,
            "Verify host metrics",
            "2026-11-13T19:00:00Z",
            "2026-11-13T20:00:00Z",
            "2026-11-13T20:05:00Z",
            2,
        )?,
        demo_session(
            "v04",
            ledger_dir,
            &ledger,
            "Refactor export pipeline",
            "2026-11-17T20:00:00Z",
            "2026-11-17T21:00:00Z",
            "2026-11-17T21:05:00Z",
            1,
        )?,
    ])
    .map_err(|e| e.to_string())?;
    let mut vega_ups = Vec::new();
    for day in 15..=18 {
        for hour in 18..=22 {
            vega_ups.push(UpRecord {
                t: utc(&format!("2026-11-{day:02}T{hour:02}:10:00Z"))?,
            });
        }
    }
    vega.append_many(&vega_ups).map_err(|e| e.to_string())?;

    // Persist updated accounts, provider subscriptions and prices, and reload projects.
    let app = crate::paths::AppPaths::at(root);
    let file = AccountsFile {
        accounts: tiny.accounts.clone(),
        provider_subscriptions: tiny.provider_subscriptions.clone(),
        settings: tiny.settings.clone(),
        ..AccountsFile::default()
    };
    Store::new(app.clone(), Box::new(FileSecrets::new(app.secrets_dir())))
        .save(&file)
        .map_err(|e| e.to_string())?;
    tiny.prices.save(&app).map_err(|e| e.to_string())?;
    let (projects, _warnings) =
        projects::load(&tiny.history, &tiny.accounts).map_err(|e| e.to_string())?;
    tiny.projects = projects;

    Ok(tiny)
}

#[derive(serde::Serialize)]
struct ProjectDetailEntry {
    key: ProjectKey,
    detail: super::projects::ProjectDetail,
}

/// Render all eleven demo fixture JSON files (`frame.json` and the two ranges
/// `weeks5` / `thisWeek` of all four pages plus `projectDetails`) from a fresh
/// [`write_demo`] history in `root`. Shared by `examples/export_stats.rs` and
/// the fixture parity test (G-1).
pub fn demo_pages(root: &Path) -> Result<Vec<(String, String)>, String> {
    let tiny = write_demo(root)?;
    let ctx = tiny.ctx();
    fn pretty<T: serde::Serialize>(value: &T) -> Result<String, String> {
        let mut text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
        text.push('\n');
        Ok(text)
    }

    let mut files = Vec::with_capacity(11);
    let frame = super::frame(&tiny.history).map_err(|e| e.to_string())?;
    files.push(("frame.json".to_string(), pretty(&frame)?));

    for (range, suffix) in [
        (super::RangeKey::Weeks5, "weeks5"),
        (super::RangeKey::ThisWeek, "thisWeek"),
    ] {
        let q = super::Query {
            range,
            accounts: Vec::new(),
            host: None,
        };
        let ov = super::overview::overview(&ctx, &q).map_err(|e| e.to_string())?;
        files.push((format!("overview-{suffix}.json"), pretty(&ov)?));

        let subs = super::subscriptions::subscriptions_page(&ctx, &q).map_err(|e| e.to_string())?;
        files.push((format!("subscriptions-{suffix}.json"), pretty(&subs)?));

        let proj = super::projects::projects_page(&ctx, &q).map_err(|e| e.to_string())?;
        let mut details = Vec::new();
        for node in &proj.nodes {
            if let Some(key) = &node.key {
                let detail =
                    super::projects::project_detail(&ctx, &q, key).map_err(|e| e.to_string())?;
                details.push(ProjectDetailEntry {
                    key: key.clone(),
                    detail,
                });
            }
        }
        files.push((format!("projects-{suffix}.json"), pretty(&proj)?));
        files.push((format!("projectDetails-{suffix}.json"), pretty(&details)?));

        let act = super::activity::activity(&ctx, &q).map_err(|e| e.to_string())?;
        files.push((format!("activity-{suffix}.json"), pretty(&act)?));
    }

    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::Path;

    use tempfile::tempdir;

    use crate::stats::book::{Book, Needs};
    use crate::stats::ledger::{CellSpan, CellState};
    use crate::stats::{Query, RangeKey};

    #[test]
    fn the_demo_history_shows_every_state_a_page_draws() {
        let dir = tempdir().unwrap();
        let tiny = write_demo(dir.path()).unwrap();
        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let book = Book::load(&tiny.ctx(), &q, Needs::default()).unwrap();

        assert_eq!(book.weeks.len(), 5, "five calendar weeks");
        assert!(
            book.ledger
                .cells
                .iter()
                .any(|c| c.state == CellState::Finished),
            "ledger has a finished cell"
        );
        assert!(
            book.ledger
                .cells
                .iter()
                .any(|c| c.state == CellState::Running),
            "ledger has a running cell"
        );
        assert!(
            book.ledger
                .cells
                .iter()
                .any(|c| c.state == CellState::NotRead),
            "ledger has a not-read cell"
        );
        assert!(
            book.ledger.cells.iter().any(|c| c.extra_percent > 0.0),
            "ledger has a cell with extra"
        );
        assert!(
            book.ledger.cells.iter().any(|c| c.span == CellSpan::Month),
            "ledger has a month cell"
        );
        assert!(
            !book.ledger.month_weeks.is_empty(),
            "ledger has at least one monthWeek"
        );

        let notes = book.notes();
        assert!(!notes.never_read.is_empty(), "never_read is not empty");
        assert!(
            !notes.unpriced_models.is_empty(),
            "unpriced_models is not empty"
        );

        let figures = book.figures(None);
        let expected_hours = 50.0 / 60.0;
        assert!(
            (figures.blocked_hours - expected_hours).abs() < 1e-6,
            "blocked is 50 minutes ({expected_hours} h), got {}",
            figures.blocked_hours
        );
    }

    #[test]
    fn the_page_fixtures_match_the_core() {
        let dir = tempdir().unwrap();
        let expected = demo_pages(dir.path()).unwrap();
        let fixture_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../app/ui/fixture/stats");
        let cmd = "cargo run --offline -p seatswap-core --features fixtures --example export_stats -- <empty folder> crates/app/ui/fixture/stats";

        for (name, content) in &expected {
            let path = fixture_dir.join(name);
            let actual = std::fs::read_to_string(&path).unwrap_or_else(|err| {
                panic!(
                    "missing fixture file {} ({err}); regenerate with:\n  {cmd}",
                    path.display()
                )
            });
            assert_eq!(
                actual.trim_end(),
                content.trim_end(),
                "fixture file {} differs from core output; regenerate with:\n  {cmd}",
                path.display()
            );
        }
    }
}
