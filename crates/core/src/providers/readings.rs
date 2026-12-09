//! `provider-readings.json`: the last reading of every login of the other
//! providers that the tray app reads (Codex's live and saved logins, Ollama),
//! whether its card is on or off. The tray app writes it after a poll changed
//! it; `seatswap status --limits` reads it, so a reader gets the providers'
//! figures without asking any of them. Google is not in it: its numbers are in
//! `google.json` already (spec §7.9).

use std::fs;
use std::io;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::Usage;
use crate::atomic::{self, write_atomic, Access};
use crate::history::AccountRef;
use crate::paths::AppPaths;
use crate::providers::{Credits, ProviderReading};

/// The file's version; a file of another version is not read.
pub const READINGS_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum ReadingsError {
    #[error("cannot read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path} cannot be read: {reason}")]
    Unreadable { path: PathBuf, reason: String },
}

/// Every login's last reading, in the order the logins were first read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Readings {
    pub version: u32,
    pub logins: Vec<LoginReading>,
}

/// One login's last reading. `at` is when its numbers were read, `None` for a
/// login that ended before this run read it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginReading {
    pub account: AccountRef,
    pub email: Option<String>,
    pub plan: Option<String>,
    pub at: Option<DateTime<Utc>>,
    pub usage: Option<Usage>,
    pub credits: Option<Credits>,
    /// The spend of the last 24 hours in US dollars, when the provider has one.
    pub spend_24h: Option<f64>,
    /// The login the provider's program uses now (Codex's `auth.json`).
    pub live: bool,
    /// The login has ended and cannot be read until the user signs in again;
    /// its numbers are kept but are no current figures.
    pub ended: bool,
}

impl Default for Readings {
    fn default() -> Self {
        Readings {
            version: READINGS_VERSION,
            logins: Vec::new(),
        }
    }
}

impl Readings {
    /// Read the file. A missing file is no reading; a file that does not parse
    /// or has another version is [`ReadingsError::Unreadable`].
    pub fn load(app: &AppPaths) -> Result<Readings, ReadingsError> {
        let path = app.provider_readings_file();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Readings::default()),
            Err(source) => return Err(ReadingsError::Io { path, source }),
        };
        let unreadable = |reason: String| ReadingsError::Unreadable {
            path: path.clone(),
            reason,
        };
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|error| unreadable(error.to_string()))?;
        match value.get("version").and_then(Value::as_u64) {
            Some(version) if version == u64::from(READINGS_VERSION) => {}
            Some(version) => {
                return Err(unreadable(format!(
                    "it has version {version}, this seatswap reads version {READINGS_VERSION}"
                )))
            }
            None => return Err(unreadable("it has no version".to_string())),
        }
        serde_json::from_value(value).map_err(|error| unreadable(error.to_string()))
    }

    /// Write the file as pretty JSON, mode 0600, creating the data folder (0700)
    /// when needed.
    pub fn save(&self, app: &AppPaths) -> Result<(), ReadingsError> {
        atomic::ensure_private_dir(&app.data_dir).map_err(|source| ReadingsError::Io {
            path: app.data_dir.clone(),
            source,
        })?;
        let path = app.provider_readings_file();
        let bytes = serde_json::to_vec_pretty(self).map_err(|error| ReadingsError::Unreadable {
            path: path.clone(),
            reason: error.to_string(),
        })?;
        write_atomic(&path, &bytes, Access::Private)
            .map_err(|source| ReadingsError::Io { path, source })
    }

    /// A successful reading of a login at `at`; the login keeps whether it
    /// is live ([`Readings::mark_live`]), a new one is not.
    pub fn read(&mut self, reading: &ProviderReading, at: DateTime<Utc>) {
        let existing = self
            .logins
            .iter()
            .position(|login| login.account == reading.account);
        let fresh = LoginReading {
            account: reading.account.clone(),
            email: reading.email.clone(),
            plan: reading.plan.clone(),
            at: Some(at),
            usage: reading.usage.clone(),
            credits: reading.credits.clone(),
            spend_24h: reading
                .spend_24h
                .as_ref()
                .and_then(|spend| spend.as_ref().ok().copied()),
            live: existing.is_some_and(|index| self.logins[index].live),
            ended: false,
        };
        match existing {
            Some(index) => self.logins[index] = fresh,
            None => self.logins.push(fresh),
        }
    }

    /// Which of `org`'s logins its program uses now: `live`, or none.
    pub fn mark_live(&mut self, org: &str, live: Option<&AccountRef>) {
        for login in self
            .logins
            .iter_mut()
            .filter(|login| login.account.org == org)
        {
            login.live = Some(&login.account) == live;
        }
    }

    /// A login that has ended: its last numbers stay, marked as ended. A login
    /// this run never read is listed without numbers.
    pub fn ended(&mut self, account: &AccountRef) {
        match self
            .logins
            .iter_mut()
            .find(|login| &login.account == account)
        {
            Some(login) => login.ended = true,
            None => self.logins.push(LoginReading {
                account: account.clone(),
                email: None,
                plan: None,
                at: None,
                usage: None,
                credits: None,
                spend_24h: None,
                live: false,
                ended: true,
            }),
        }
    }

    /// Keep of `org`'s logins only those in `accounts`: a login that is no
    /// longer saved leaves the file.
    pub fn keep_only(&mut self, org: &str, accounts: &[AccountRef]) {
        self.logins
            .retain(|login| login.account.org != org || accounts.contains(&login.account));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use tempfile::tempdir;

    use crate::api::{Limit, LimitKind, Severity};
    use crate::providers::{CODEX_ORG, OLLAMA_ORG};

    const LIVE_ID: &str = "0f3a6c2e-7b1d-4e9a-8c5f-2d4b6a8e0c13";
    const SAVED_ID: &str = "7d2b9e4c-1a3f-4c5e-8b6d-9f0a1c2e3d4b";

    fn utc(text: &str) -> DateTime<Utc> {
        text.parse().expect("a time")
    }

    fn codex(acc: &str) -> AccountRef {
        AccountRef {
            acc: acc.to_string(),
            org: CODEX_ORG.to_string(),
        }
    }

    fn ollama() -> AccountRef {
        AccountRef {
            acc: OLLAMA_ORG.to_string(),
            org: OLLAMA_ORG.to_string(),
        }
    }

    fn codex_reading(acc: &str, email: &str, plan: &str, week: f64) -> ProviderReading {
        ProviderReading {
            account: codex(acc),
            email: Some(email.to_string()),
            plan: Some(plan.to_string()),
            usage: Some(Usage {
                limits: vec![Limit {
                    kind: LimitKind::WeeklyAll,
                    percent: week,
                    severity: Severity::Normal,
                    resets_at: Some(utc("2026-11-20T09:13:15Z")),
                    model: None,
                    is_active: false,
                }],
                extra_usage_enabled: false,
                warnings: Vec::new(),
            }),
            credits: None,
            spend_24h: None,
            hours: None,
        }
    }

    fn ollama_reading() -> ProviderReading {
        ProviderReading {
            account: ollama(),
            email: None,
            plan: None,
            usage: None,
            credits: Some(Credits {
                left: 212.4,
                allowance: Some(300.0),
                until: Some(utc("2026-12-03T00:00:00Z")),
                purchased: Some(0.0),
            }),
            spend_24h: Some(Ok(3.18)),
            hours: None,
        }
    }

    #[test]
    fn what_is_saved_is_read_back() {
        let dir = tempdir().expect("tempdir");
        let app = AppPaths::at(&dir.path().join("seatswap"));
        let mut readings = Readings::default();
        readings.read(
            &codex_reading(LIVE_ID, "sam@mail.example", "plus", 48.0),
            utc("2026-11-14T09:00:00Z"),
        );
        readings.read(&ollama_reading(), utc("2026-11-14T09:00:05Z"));
        readings.save(&app).expect("saved");
        assert_eq!(Readings::load(&app).expect("read back"), readings);
        let text = fs::read_to_string(app.provider_readings_file()).expect("the file");
        assert!(text.contains("\"spend24h\": 3.18"), "{text}");
    }

    #[test]
    fn no_file_is_no_reading() {
        let dir = tempdir().expect("tempdir");
        let app = AppPaths::at(dir.path());
        assert_eq!(Readings::load(&app).expect("no file"), Readings::default());
    }

    #[test]
    fn a_file_that_cannot_be_read_says_which_and_why() {
        let dir = tempdir().expect("tempdir");
        let app = AppPaths::at(dir.path());
        fs::write(app.provider_readings_file(), b"{ not json").expect("written");
        let text = Readings::load(&app).expect_err("not JSON").to_string();
        assert!(
            text.contains("provider-readings.json cannot be read"),
            "{text}"
        );

        fs::write(
            app.provider_readings_file(),
            br#"{"version":2,"logins":[]}"#,
        )
        .expect("written");
        let text = Readings::load(&app)
            .expect_err("another version")
            .to_string();
        assert!(
            text.ends_with("it has version 2, this seatswap reads version 1"),
            "{text}"
        );
    }

    /// A new reading replaces the login's old one and keeps whether it is
    /// live; one live login makes its provider's others not live, and no live
    /// login makes none live; a failed 24 h spend is no spend.
    #[test]
    fn a_reading_replaces_the_logins_last_one() {
        let mut readings = Readings::default();
        readings.read(
            &codex_reading(LIVE_ID, "sam@mail.example", "plus", 48.0),
            utc("2026-11-14T09:00:00Z"),
        );
        readings.read(
            &codex_reading(SAVED_ID, "kim@mail.example", "pro", 20.0),
            utc("2026-11-14T09:00:01Z"),
        );
        readings.mark_live(CODEX_ORG, Some(&codex(LIVE_ID)));
        assert!(readings.logins[0].live && !readings.logins[1].live);
        readings.mark_live(CODEX_ORG, None);
        assert!(!readings.logins[0].live && !readings.logins[1].live);
        readings.mark_live(CODEX_ORG, Some(&codex(SAVED_ID)));
        readings.read(
            &codex_reading(SAVED_ID, "kim@mail.example", "pro", 21.0),
            utc("2026-11-14T09:05:00Z"),
        );
        let mut failed = ollama_reading();
        failed.spend_24h = Some(Err("the usage answer has no totals".to_string()));
        readings.read(&failed, utc("2026-11-14T09:05:01Z"));

        let rows: Vec<(&str, bool, Option<f64>)> = readings
            .logins
            .iter()
            .map(|login| {
                let week = login.usage.as_ref().map(|usage| usage.limits[0].percent);
                (login.account.acc.as_str(), login.live, week)
            })
            .collect();
        assert_eq!(
            rows,
            vec![
                (LIVE_ID, false, Some(48.0)),
                (SAVED_ID, true, Some(21.0)),
                (OLLAMA_ORG, false, None)
            ]
        );
        assert_eq!(readings.logins[1].at, Some(utc("2026-11-14T09:05:00Z")));
        assert_eq!(readings.logins[2].spend_24h, None);
        assert!(readings.logins[2].credits.is_some());
    }

    /// An ended login keeps its numbers, marked; a login never read is listed
    /// without numbers; a new reading ends the mark.
    #[test]
    fn an_ended_login_is_marked_and_a_new_reading_clears_it() {
        let mut readings = Readings::default();
        readings.read(
            &codex_reading(SAVED_ID, "kim@mail.example", "pro", 20.0),
            utc("2026-11-14T09:00:00Z"),
        );
        readings.ended(&codex(SAVED_ID));
        readings.ended(&codex(LIVE_ID));
        assert!(readings.logins[0].ended);
        assert!(readings.logins[0].usage.is_some());
        assert_eq!(readings.logins[1].account, codex(LIVE_ID));
        assert!(readings.logins[1].ended);
        assert_eq!(readings.logins[1].at, None);

        readings.read(
            &codex_reading(SAVED_ID, "kim@mail.example", "pro", 22.0),
            utc("2026-11-14T09:10:00Z"),
        );
        assert!(!readings.logins[0].ended);
    }

    #[test]
    fn a_login_no_longer_saved_leaves_and_other_providers_stay() {
        let mut readings = Readings::default();
        readings.read(
            &codex_reading(LIVE_ID, "sam@mail.example", "plus", 48.0),
            utc("2026-11-14T09:00:00Z"),
        );
        readings.read(
            &codex_reading(SAVED_ID, "kim@mail.example", "pro", 20.0),
            utc("2026-11-14T09:00:01Z"),
        );
        readings.read(&ollama_reading(), utc("2026-11-14T09:00:02Z"));
        readings.keep_only(CODEX_ORG, &[codex(LIVE_ID)]);
        let left: Vec<&str> = readings
            .logins
            .iter()
            .map(|login| login.account.acc.as_str())
            .collect();
        assert_eq!(left, vec![LIVE_ID, OLLAMA_ORG]);
    }
}
