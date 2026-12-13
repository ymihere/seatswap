//! The statistics book (R15): reads the history once per page, builds the
//! valuer and the ledger, and hands every page function the same valued
//! records, events, sessions and host-up records.

use std::collections::BTreeSet;

use chrono::{DateTime, Duration, FixedOffset, TimeZone, Utc};

use crate::history::{
    Event, Hosted, Hosts, Range, Sample, SessionRecord, TokenRecord, UpRecord, WindowRecord,
};
use crate::money::{MoneyError, Valued, Valuer, ValuerReads};

use super::ledger::Ledger;
use super::{
    keep_warnings, range_of, record_chosen, week_columns, week_start, Ctx, Query, RangeKey,
    StatsError,
};

/// Same 31-day widening as `Valuer::build`, so every overlapping weekly or
/// monthly window (and the 4-week blocked rhythm / 7-day host strip) is read
/// whole in a single pass.
const WIDEN_DAYS: i64 = 31;

/// Which optional kinds a page asks [`Book::load`] to read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(dead_code)] // consumed by K-2 and Wave 5 page functions
pub(crate) struct Needs {
    pub(crate) sessions: bool,
    pub(crate) ups: bool,
}

/// One chosen token record, valued once, with whether it belongs to the range
/// by its own time and by its paid period's calendar week (R5).
#[derive(Debug, Clone)]
#[allow(dead_code)] // consumed by K-2 and Wave 5 page functions
pub(crate) struct Booked {
    pub(crate) host: String,
    pub(crate) record: TokenRecord,
    pub(crate) valued: Valued,
    /// The record's own timestamp lies in `Book::range`.
    pub(crate) in_range: bool,
    /// The calendar week of the record's paid period lies in `Book::weeks`.
    pub(crate) cell_in_range: bool,
}

/// Everything a statistics page needs, read once from the history (R15).
#[allow(dead_code)] // consumed by K-2 and Wave 5 page functions
pub(crate) struct Book<'a, Tz: TimeZone + Copy = FixedOffset> {
    pub(crate) ctx: Ctx<'a, Tz>,
    pub(crate) query: Query,
    pub(crate) range: Range,
    pub(crate) weeks: Vec<DateTime<Utc>>,
    pub(crate) valuer: Valuer,
    pub(crate) ledger: Ledger,
    /// Token records chosen by chips and host whose own time or paid period's
    /// cell lies in the range.
    pub(crate) records: Vec<Booked>,
    pub(crate) events: Vec<Hosted<Event>>,
    pub(crate) sessions: Vec<Hosted<SessionRecord>>,
    pub(crate) ups: Vec<Hosted<UpRecord>>,
    /// All-time finished windows, widened samples and widened tokens read once
    /// by `load` so downstream consumers (Blocked, Subscriptions, Projects,
    /// Activity) never touch `HistoryDir` directly.
    pub(crate) windows: Vec<Hosted<WindowRecord>>,
    pub(crate) samples: Vec<Hosted<Sample>>,
    pub(crate) all_tokens: Vec<Hosted<TokenRecord>>,
}

#[allow(dead_code)] // consumed by K-2 and Wave 5 page functions
impl<'a, Tz: TimeZone + Copy> Book<'a, Tz> {
    pub(crate) fn load(
        ctx: &Ctx<'a, Tz>,
        q: &Query,
        needs: Needs,
    ) -> Result<Book<'a, Tz>, StatsError> {
        let range = range_of(q.range, ctx)?;
        Self::load_in(ctx, &range, q, needs)
    }

    pub(crate) fn load_in(
        ctx: &Ctx<'a, Tz>,
        range: &Range,
        q: &Query,
        needs: Needs,
    ) -> Result<Book<'a, Tz>, StatsError> {
        let widened = Range {
            from: range
                .from
                .checked_sub_signed(Duration::days(WIDEN_DAYS))
                .ok_or(MoneyError::RangeTooWide {
                    from: range.from,
                    to: range.to,
                })?,
            to: range
                .to
                .checked_add_signed(Duration::days(WIDEN_DAYS))
                .ok_or(MoneyError::RangeTooWide {
                    from: range.from,
                    to: range.to,
                })?,
        };

        // Read each needed record kind once (R15). Windows are read for all
        // time so the ledger knows every subscription's first booked window.
        let windows = keep_warnings(ctx.warnings, || {
            ctx.history.finished_windows(&Range::ALL, &Hosts::All)
        })?;
        let samples = keep_warnings(ctx.warnings, || {
            ctx.history.read::<Sample>(&widened, &Hosts::All)
        })?;
        let events = keep_warnings(ctx.warnings, || {
            ctx.history.read::<Event>(&Range::ALL, &Hosts::All)
        })?;
        let tokens = keep_warnings(ctx.warnings, || {
            ctx.history.read::<TokenRecord>(&widened, &Hosts::All)
        })?;
        let sessions = if needs.sessions {
            keep_warnings(ctx.warnings, || {
                ctx.history.read::<SessionRecord>(&Range::ALL, &Hosts::All)
            })?
            .records
        } else {
            Vec::new()
        };
        let ups = if needs.ups {
            keep_warnings(ctx.warnings, || {
                ctx.history.read::<UpRecord>(&Range::ALL, &Hosts::All)
            })?
            .records
        } else {
            Vec::new()
        };

        let reads = ValuerReads {
            windows: windows.records,
            samples: samples.records,
            events: events.records,
            tokens: tokens.records,
        };
        let valuer = Valuer::from_reads(
            &reads,
            range,
            ctx.prices,
            ctx.fx,
            ctx.settings,
            ctx.accounts,
            ctx.provider_subscriptions,
            ctx.warnings,
            &ctx.zone,
        )?;
        let weeks = week_columns(range, &ctx.zone);
        let ledger = Ledger::build(ctx, q, &weeks, &valuer)?;
        let week_set: BTreeSet<DateTime<Utc>> = weeks.iter().copied().collect();

        let mut records = Vec::new();
        for hosted in &reads.tokens {
            if let Some(host) = &q.host {
                if host != &hosted.host {
                    continue;
                }
            }
            let valued = valuer.value(&hosted.host, &hosted.record);
            if !record_chosen(ctx, q, &valued) {
                continue;
            }
            let in_range = hosted.record.t >= range.from && hosted.record.t < range.to;
            let cell_in_range = valued.week.is_some_and(|w| week_set.contains(&w));
            if in_range || cell_in_range {
                records.push(Booked {
                    host: hosted.host.clone(),
                    record: hosted.record.clone(),
                    valued,
                    in_range,
                    cell_in_range,
                });
            }
        }

        Ok(Book {
            ctx: *ctx,
            query: q.clone(),
            range: *range,
            weeks,
            valuer,
            ledger,
            records,
            events: reads.events,
            sessions,
            ups,
            windows: reads.windows,
            samples: reads.samples,
            all_tokens: reads.tokens,
        })
    }

    /// The range in words, for page texts (R11): `"this week"`, `"last week"`,
    /// `"the 5 weeks"`, `"the 13 weeks"`, `"the 52 weeks"`, or `"the N weeks"`
    /// for `All`.
    pub(crate) fn range_words(&self) -> String {
        match self.query.range {
            RangeKey::ThisWeek => "this week".to_string(),
            RangeKey::LastWeek => "last week".to_string(),
            RangeKey::Weeks5 => "the 5 weeks".to_string(),
            RangeKey::Weeks13 => "the 13 weeks".to_string(),
            RangeKey::Weeks52 => "the 52 weeks".to_string(),
            RangeKey::All => {
                if self.weeks.len() <= 1 {
                    "this week".to_string()
                } else {
                    format!("the {} weeks", self.weeks.len())
                }
            }
        }
    }

    /// The calendar week in `self.weeks` that holds `t`, or `None` if `t` lies
    /// outside the range's weeks.
    pub(crate) fn week_of(&self, t: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let week = week_start(t, &self.ctx.zone);
        self.weeks
            .binary_search(&week)
            .ok()
            .map(|index| self.weeks[index])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;

    use chrono::Duration;
    use tempfile::tempdir;

    use crate::api::LimitKind;
    use crate::history::{
        HistoryDir, Hosts, LimitSample, Sample, Source, TokenRecord, WindowRecord,
    };
    use crate::project::ProjectKey;
    use crate::stats::tests::{tiny, utc};
    use crate::stats::{first_record, Ctx, Query, RangeKey};

    #[test]
    fn a_record_is_in_range_by_its_time_and_by_its_cell() {
        let tiny = tiny();
        let dir = tempdir().expect("temp history");
        let history = HistoryDir::at(dir.path(), "atlas");

        // Range is LastWeek: Mon 9 Nov 00:00 .. Mon 16 Nov 00:00.
        history
            .append(&Event {
                t: utc("2026-11-01T00:00:00Z"),
                kind: crate::history::EventKind::Live {
                    account: Some(tiny.lb_ref()),
                },
            })
            .unwrap();
        // Window runs Fri 6 Nov 12:00 .. Fri 13 Nov 12:00 -> midpoint Tue 10 Nov 00:00 -> week Mon 9 Nov.
        history
            .append(&WindowRecord {
                account: tiny.lb_ref(),
                k: LimitKind::WeeklyAll,
                m: None,
                start: Some(utc("2026-11-06T12:00:00Z")),
                end: utc("2026-11-13T12:00:00Z"),
                final_percent: 50.0,
                lost: Some(50.0),
                last_sample: utc("2026-11-13T11:55:00Z"),
                plan: Some("Max".to_string()),
                uncertain: false,
                reset: false,
                from: None,
            })
            .unwrap();
        // Token record on Saturday 7 Nov 15:00 (BEFORE Mon 9 Nov range start,
        // but inside the window booked to week Mon 9 Nov).
        history
            .append(&TokenRecord {
                t: utc("2026-11-07T15:00:00Z"),
                minutes: 1,
                session: "sat-session".to_string(),
                project: ProjectKey::Repo("github.com/sam/atlas".to_string()),
                cwd: "/home/sam/projects/atlas".to_string(),
                model: "claude-sonnet-4-6".to_string(),
                input: 1000,
                out: 500,
                cw: 0,
                cr: 0,
                answers: 1,
                agent_answers: 0,
            })
            .unwrap();

        let ctx = Ctx {
            history: &history,
            ..tiny.ctx()
        };
        let q = Query {
            range: RangeKey::LastWeek,
            accounts: Vec::new(),
            host: None,
        };
        let book = Book::load(&ctx, &q, Needs::default()).unwrap();
        let rec = book
            .records
            .iter()
            .find(|r| r.record.session == "sat-session")
            .expect("Saturday record kept because its cell is in the range");
        assert_eq!(rec.host, "atlas");
        assert!(!rec.in_range, "Saturday is before LastWeek");
        assert!(
            rec.cell_in_range,
            "its paid period is booked to week of Mon 9 Nov"
        );
        assert_eq!(rec.valued.week, Some(utc("2026-11-09T00:00:00Z")));
        assert_eq!(book.range_words(), "last week");
        assert_eq!(
            book.week_of(utc("2026-11-11T12:00:00Z")),
            Some(utc("2026-11-09T00:00:00Z"))
        );
        assert_eq!(book.week_of(utc("2026-11-07T15:00:00Z")), None);
    }

    #[test]
    fn only_the_book_reads_the_history() {
        let sources: &[(&str, &str)] = &[("ledger.rs", include_str!("ledger.rs"))];
        let forbidden = [".read::<", "read_claude", "finished_windows"];
        for (name, source) in sources {
            let code = source.split("\n#[cfg(test)]").next().unwrap_or(source);
            for needle in forbidden {
                assert!(
                    !code.contains(needle),
                    "{name} must not read the history directly (found `{needle}`)"
                );
            }
        }
    }

    #[test]
    fn the_first_record_is_found_without_reading_every_file() {
        let tiny = tiny();
        let dir = tempdir().expect("temp history");
        let history = HistoryDir::at(dir.path(), "atlas");

        // Write three months of Claude samples: Sep, Oct, Nov 2026.
        let sep = utc("2026-09-12T08:00:00Z");
        let oct = utc("2026-10-14T08:00:00Z");
        let nov = utc("2026-11-15T08:00:00Z");
        for at in [sep, oct, nov] {
            history
                .append(&Sample {
                    t: at,
                    account: tiny.lb_ref(),
                    src: Source::Poll,
                    l: vec![LimitSample {
                        k: LimitKind::WeeklyAll,
                        m: None,
                        p: 10.0,
                        r: Some(at + Duration::days(7)),
                        b: false,
                    }],
                })
                .unwrap();
        }

        let ctx = Ctx {
            history: &history,
            ..tiny.ctx()
        };
        let baseline = history
            .read_claude::<Sample>(&Range::ALL, &Hosts::All)
            .unwrap()
            .records
            .first()
            .map(|h| h.record.t);
        assert_eq!(first_record(&ctx).unwrap(), baseline);
        assert_eq!(baseline, Some(sep));

        // Corrupt the third month file so any full read fails, while first_where
        // stops on the oldest month (2026-09) without opening 2026-11.
        let nov_file = dir.path().join("atlas").join("samples-2026-11.jsonl");
        fs::write(&nov_file, "not-json\nnot-json\nnot-json\n").unwrap();
        assert!(
            history
                .read_claude::<Sample>(&Range::ALL, &Hosts::All)
                .is_err(),
            "a full read opens 2026-11 and fails"
        );
        assert_eq!(
            first_record(&ctx).unwrap(),
            Some(sep),
            "first_record stops at 2026-09 without reading 2026-11"
        );
    }
}
