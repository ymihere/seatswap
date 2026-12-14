//! The Overview page (R13 Overview): the six figures for the range, each
//! calendar week's row with its cells and top projects, and the five findings.
//! Reads only from [`super::book::Book`].

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, TimeZone, Utc};
use serde::Serialize;

#[cfg(test)]
use crate::history::Range;
use crate::live_sessions::Values;
use crate::money::Company;
use crate::projects::ProjectId;

use super::book::{Book, Booked, Figures, Needs};
use super::ledger::{Cell, CellSpan, CellState, MonthWeek, Notes};
use super::{
    account_id, account_position, api_shares, date_text, hours_text, money_text, next_week_start,
    percent_text, week_start, Ctx, Query, StatsError,
};

/// Blocked hours threshold above which the Blocked finding appears (R13: 3 minutes).
const BLOCKED_FINDING_HOURS: f64 = 3.0 / 60.0;

/// The Overview page's answer for one range (R13 Overview, O-1).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    pub total: Figures,
    /// Number of subscriptions with at least one cell in the range.
    pub subscriptions: u32,
    pub weeks: Vec<WeekRow>,
    pub findings: Vec<String>,
    /// Up to two chip ids with the most expired money (descending, > 0).
    pub expired_most: Vec<String>,
    /// Calendar week with the most blocked hours and its hours, when > 0.
    pub blocked_most: Option<(DateTime<Utc>, f64)>,
    pub notes: Notes,
}

/// One calendar week on Overview (R13 Overview, O-1).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WeekRow {
    pub week: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub running: bool,
    pub figures: Figures,
    pub cells: Vec<Cell>,
    pub month_weeks: Vec<MonthWeek>,
    /// Up to three projects ranked by API value share (%) of the week, plus
    /// `("other", rest)` when more than three projects have priced API value.
    pub projects: Vec<(String, f64)>,
}

pub fn overview<Tz: TimeZone + Copy>(ctx: &Ctx<Tz>, q: &Query) -> Result<Overview, StatsError> {
    let book = Book::load(ctx, q, Needs::default())?;
    overview_from(&book)
}

#[cfg(test)]
pub(crate) fn overview_in<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    range: &Range,
    q: &Query,
) -> Result<Overview, StatsError> {
    let book = Book::load_in(ctx, range, q, Needs::default())?;
    overview_from(&book)
}

fn fmt_money(amount: f64, currency: &str) -> String {
    if currency.is_empty() {
        money_text(amount, "").trim().to_string()
    } else {
        money_text(amount, currency)
    }
}

fn sub_abbr<Tz: TimeZone + Copy>(ctx: &Ctx<Tz>, id: &str) -> String {
    if let Some(account) = ctx.accounts.iter().find(|account| account.id == id) {
        return account.abbr.clone();
    }
    if let Some(sub) = ctx
        .provider_subscriptions
        .iter()
        .find(|sub| sub.account.acc == id)
    {
        return sub.abbr.clone();
    }
    id.chars().take(8).collect()
}

fn is_claude_subscription<Tz: TimeZone + Copy>(
    book: &Book<Tz>,
    id: &str,
    removed_claude: &BTreeSet<String>,
) -> bool {
    if book.ctx.accounts.iter().any(|account| account.id == id) {
        return true;
    }
    if let Some(sub) = book
        .ctx
        .provider_subscriptions
        .iter()
        .find(|sub| sub.account.acc == id)
    {
        return Company::of_account(&sub.account) == Company::Anthropic;
    }
    removed_claude.contains(id)
}

fn overview_from<Tz: TimeZone + Copy>(book: &Book<Tz>) -> Result<Overview, StatsError> {
    let ctx = &book.ctx;
    let total = book.figures(None);
    let notes = book.notes();
    let subscriptions_list = book.ledger.subscriptions();
    let subscriptions = subscriptions_list.len() as u32;
    let current_week = week_start(ctx.now, &ctx.zone);

    // Bucket in-range token records by calendar week and resolved project name.
    let mut records_by_week: BTreeMap<DateTime<Utc>, BTreeMap<String, Vec<&Booked>>> =
        BTreeMap::new();
    for booked in &book.records {
        if !booked.in_range {
            continue;
        }
        let Some(week) = book.week_of(booked.record.t) else {
            continue;
        };
        let project = ctx
            .projects
            .of(&ProjectId::of(&booked.record.project, &booked.host));
        records_by_week
            .entry(week)
            .or_default()
            .entry(project.name)
            .or_default()
            .push(booked);
    }

    let mut weeks = Vec::with_capacity(book.weeks.len());
    for &week in &book.weeks {
        let end = next_week_start(week, &ctx.zone);
        let running = week == current_week;
        let figures = book.figures(Some(week));
        let cells: Vec<Cell> = book
            .ledger
            .cells
            .iter()
            .filter(|cell| cell.week == week)
            .cloned()
            .collect();
        let month_weeks: Vec<MonthWeek> = book
            .ledger
            .month_weeks
            .iter()
            .filter(|mw| mw.week == week)
            .cloned()
            .collect();
        let projects = match records_by_week.get(&week) {
            Some(by_project) => {
                // Only projects with priced API value > 0 take a share (R6);
                // a project with only unpriced or zero-token records is left
                // out rather than appearing as `0 %` or `("other", 0.0)`.
                let values: BTreeMap<String, Values> = by_project
                    .iter()
                    .filter_map(|(name, recs)| {
                        let v = book.api_values(recs.iter().copied());
                        v.api.is_some_and(|a| a > 0.0).then(|| (name.clone(), v))
                    })
                    .collect();
                api_shares(values, &figures.api)
            }
            None => Vec::new(),
        };
        weeks.push(WeekRow {
            week,
            end,
            running,
            figures,
            cells,
            month_weeks,
            projects,
        });
    }

    // Expired money per subscription, descending; ties broken by chips' order.
    let mut expired_by_sub: Vec<(String, f64)> = subscriptions_list
        .iter()
        .filter_map(|id| {
            let expired = book.ledger.of_subscription(id).expired;
            (expired > 0.0).then(|| (id.clone(), expired))
        })
        .collect();
    expired_by_sub.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then_with(|| account_position(ctx, &a.0).cmp(&account_position(ctx, &b.0)))
            .then_with(|| a.0.cmp(&b.0))
    });
    let expired_most: Vec<String> = expired_by_sub
        .iter()
        .take(2)
        .map(|(id, _)| id.clone())
        .collect();

    // Calendar week with the most blocked hours (> 0).
    let blocked_most = weeks
        .iter()
        .filter(|row| row.figures.blocked_hours > 0.0)
        .max_by(|a, b| {
            a.figures
                .blocked_hours
                .total_cmp(&b.figures.blocked_hours)
                .then_with(|| b.week.cmp(&a.week))
        })
        .map(|row| (row.week, row.figures.blocked_hours));

    let findings = build_findings(book, &total, &notes.currency, &expired_by_sub, blocked_most);

    Ok(Overview {
        total,
        subscriptions,
        weeks,
        findings,
        expired_most,
        blocked_most,
        notes,
    })
}

fn build_findings<Tz: TimeZone + Copy>(
    book: &Book<Tz>,
    total: &Figures,
    currency: &str,
    expired_by_sub: &[(String, f64)],
    blocked_most: Option<(DateTime<Utc>, f64)>,
) -> Vec<String> {
    let ctx = &book.ctx;
    let mut findings = Vec::new();

    // (1) Expired above 0.
    if total.money.expired > 0.0 && !expired_by_sub.is_empty() {
        let total_text = fmt_money(total.money.expired, currency);
        match expired_by_sub {
            [(id1, a)] => {
                findings.push(format!(
                    "Of {total_text} expired, {} was {}'s.",
                    fmt_money(*a, currency),
                    sub_abbr(ctx, id1),
                ));
            }
            [(id1, a), (id2, b), ..] => {
                findings.push(format!(
                    "Of {total_text} expired, {} was {}'s and {} {}'s.",
                    fmt_money(*a, currency),
                    sub_abbr(ctx, id1),
                    fmt_money(*b, currency),
                    sub_abbr(ctx, id2),
                ));
            }
            [] => {}
        }
    }

    // (2) A Claude subscription with money.
    let removed_claude: BTreeSet<String> = book
        .valuer
        .periods()
        .into_iter()
        .filter(|period| Company::of_account(&period.account) == Company::Anthropic)
        .map(|period| account_id(ctx, &period.account))
        .collect();
    let mut claude_subs: BTreeSet<&str> = BTreeSet::new();
    let mut claude_paid = 0.0;
    let mut claude_used = 0.0;
    let mut claude_expired = 0.0;
    for cell in &book.ledger.cells {
        let Some(money) = cell.money else {
            continue;
        };
        if !is_claude_subscription(book, &cell.subscription, &removed_claude) {
            continue;
        }
        claude_subs.insert(cell.subscription.as_str());
        claude_paid += money.paid;
        claude_used += money.used;
        claude_expired += money.expired;
    }
    if claude_paid > 0.0 && !claude_subs.is_empty() {
        let pct = percent_text(claude_used / claude_paid * 100.0);
        let exp = fmt_money(claude_expired, currency);
        let n = claude_subs.len();
        if n == 1 {
            findings.push(format!(
                "The Claude subscription was used to {pct}: {exp} expired."
            ));
        } else {
            findings.push(format!(
                "The {n} Claude subscriptions were used to {pct}: {exp} expired."
            ));
        }
    }

    // (3) Blocked above 3 minutes.
    if total.blocked_hours > BLOCKED_FINDING_HOURS {
        if let Some((week, hours)) = blocked_most {
            findings.push(format!(
                "Blocked {}. {} of it in the week of {}.",
                hours_text(total.blocked_hours),
                hours_text(hours),
                date_text(week, &ctx.zone),
            ));
        }
    }

    // (4) Extra above 0.
    if total.money.extra > 0.0 {
        let extra_cells: Vec<&Cell> = book
            .ledger
            .cells
            .iter()
            .filter(|cell| cell.money.is_some_and(|money| money.extra > 0.0))
            .collect();
        if !extra_cells.is_empty() {
            let n = extra_cells.len();
            let unit = if n == 1 { "week" } else { "weeks" };
            let details: Vec<String> = extra_cells
                .iter()
                .map(|cell| {
                    format!(
                        "{} in the week of {}",
                        sub_abbr(ctx, &cell.subscription),
                        date_text(cell.week, &ctx.zone),
                    )
                })
                .collect();
            findings.push(format!(
                "{n} {unit} above 100 % gave {} of extra use: {}.",
                fmt_money(total.money.extra, currency),
                details.join(", "),
            ));
        }
    }

    // (5) Not read above 0.
    if total.money.not_read > 0.0 {
        let mut not_read_by_sub: BTreeMap<String, (usize, f64, CellSpan)> = BTreeMap::new();
        for cell in &book.ledger.cells {
            if cell.state != CellState::NotRead {
                continue;
            }
            let Some(money) = cell.money else {
                continue;
            };
            if money.not_read <= 0.0 {
                continue;
            }
            let entry = not_read_by_sub
                .entry(cell.subscription.clone())
                .or_insert((0, 0.0, cell.span));
            entry.0 += 1;
            entry.1 += money.not_read;
        }
        let mut ordered: Vec<(String, usize, f64, CellSpan)> = not_read_by_sub
            .into_iter()
            .map(|(id, (count, amount, span))| (id, count, amount, span))
            .collect();
        ordered.sort_by(|a, b| {
            account_position(ctx, &a.0)
                .cmp(&account_position(ctx, &b.0))
                .then_with(|| a.0.cmp(&b.0))
        });
        for (id, count, amount, span) in ordered {
            let unit = match (span, count) {
                (CellSpan::Month, 1) => "month",
                (CellSpan::Month, _) => "months",
                (CellSpan::Week, 1) => "week",
                (CellSpan::Week, _) => "weeks",
            };
            findings.push(format!(
                "{}'s usage was not read in {count} {unit}: {} is neither used nor expired.",
                sub_abbr(ctx, &id),
                fmt_money(amount, currency),
            ));
        }
    }

    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    use chrono::Duration;
    use tempfile::tempdir;

    use crate::api::LimitKind;
    use crate::history::{
        AccountRef, Event, EventKind, HistoryDir, LimitSample, Sample, Source, TokenRecord,
        WindowRecord,
    };
    use crate::money::Split;
    use crate::project::ProjectKey;
    use crate::stats::ledger::CellState;
    use crate::stats::tests::{provider_subscription, tiny, utc};
    use crate::stats::{Ctx, Query, RangeKey};

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.005
    }

    fn oa_ref() -> AccountRef {
        AccountRef {
            acc: "oa-sub".to_string(),
            org: crate::providers::CODEX_ORG.to_string(),
        }
    }

    fn ol_ref() -> AccountRef {
        AccountRef {
            acc: crate::providers::OLLAMA_ORG.to_string(),
            org: crate::providers::OLLAMA_ORG.to_string(),
        }
    }

    fn weekly(
        account: &AccountRef,
        start: &str,
        end: &str,
        final_percent: f64,
        reset: bool,
    ) -> WindowRecord {
        WindowRecord {
            account: account.clone(),
            k: LimitKind::WeeklyAll,
            m: None,
            start: Some(utc(start)),
            end: utc(end),
            final_percent,
            lost: if reset {
                None
            } else {
                Some((100.0 - final_percent).max(0.0))
            },
            last_sample: utc(end) - Duration::minutes(5),
            plan: Some("Max".to_string()),
            uncertain: false,
            reset,
            from: None,
        }
    }

    #[test]
    fn the_week_rows_add_up_to_the_total() {
        let mut tiny = tiny();
        // Mix a price change, an unread OA week, an Ollama month, and an
        // early-reset week above 100 % (Review Focus 3).
        let oa = oa_ref();
        let ol = ol_ref();
        tiny.provider_subscriptions
            .push(provider_subscription(&oa, "OA", Some(20.0)));
        tiny.provider_subscriptions
            .push(provider_subscription(&ol, "OL", Some(20.0)));
        tiny.history
            .append_many(&[
                Event {
                    t: utc("2026-10-20T00:00:00Z"),
                    kind: EventKind::PriceChanged {
                        account: tiny.lb_ref(),
                        amount: Some(180.0),
                        currency: Some("EUR".to_string()),
                    },
                },
                Event {
                    t: utc("2026-11-11T00:00:00Z"),
                    kind: EventKind::PriceChanged {
                        account: tiny.lb_ref(),
                        amount: Some(200.0),
                        currency: Some("EUR".to_string()),
                    },
                },
            ])
            .unwrap();
        tiny.history
            .append_many(&[
                weekly(
                    &oa,
                    "2026-11-02T06:00:00Z",
                    "2026-11-09T06:00:00Z",
                    50.0,
                    false,
                ),
                WindowRecord {
                    account: ol.clone(),
                    k: LimitKind::Other("monthly_credits".to_string()),
                    m: None,
                    start: None,
                    end: utc("2026-11-10T22:07:00Z"),
                    final_percent: 60.0,
                    lost: None,
                    last_sample: utc("2026-11-10T22:02:00Z"),
                    plan: Some("Pro".to_string()),
                    uncertain: false,
                    reset: false,
                    from: None,
                },
                weekly(
                    &tiny.ac_ref(),
                    "2026-11-02T02:00:00Z",
                    "2026-11-05T12:00:00Z",
                    100.0,
                    true,
                ),
                weekly(
                    &tiny.ac_ref(),
                    "2026-11-05T12:00:00Z",
                    "2026-11-08T12:00:00Z",
                    48.0,
                    false,
                ),
            ])
            .unwrap();

        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let page = overview(&tiny.ctx(), &q).unwrap();
        assert_eq!(page.weeks.len(), 5);

        let mut money = Split::default();
        let mut tokens_out = 0u64;
        let mut api = 0.0f64;
        let mut blocked = 0.0f64;
        for row in &page.weeks {
            let m = row.figures.money;
            assert!(close(m.paid, m.used + m.expired + m.open + m.not_read));
            money += m;
            tokens_out += row.figures.tokens_out;
            api += row.figures.api.api.unwrap_or(0.0);
            blocked += row.figures.blocked_hours;
        }
        assert!(close(
            page.total.money.paid,
            page.total.money.used
                + page.total.money.expired
                + page.total.money.open
                + page.total.money.not_read
        ));
        assert!(close(money.paid, page.total.money.paid));
        assert!(close(money.used, page.total.money.used));
        assert!(close(money.expired, page.total.money.expired));
        assert!(close(money.open, page.total.money.open));
        assert!(close(money.not_read, page.total.money.not_read));
        assert!(close(money.extra, page.total.money.extra));
        assert!(page.total.money.extra > 0.0);
        assert!(page.total.money.not_read > 0.0);
        assert_eq!(tokens_out, page.total.tokens_out);
        assert!(close(api, page.total.api.api.unwrap_or(0.0)));
        assert!((blocked - page.total.blocked_hours).abs() < 1.0 / 3600.0);
    }

    #[test]
    fn a_week_row_holds_every_subscriptions_cell_of_that_week() {
        let mut tiny = tiny();
        let oa = oa_ref();
        let ol = ol_ref();
        tiny.provider_subscriptions
            .push(provider_subscription(&oa, "OA", Some(20.0)));
        tiny.provider_subscriptions
            .push(provider_subscription(&ol, "OL", Some(20.0)));

        // OA read in week of 2 Nov, NOT read in running week 16 Nov.
        tiny.history
            .append(&weekly(
                &oa,
                "2026-11-02T06:00:00Z",
                "2026-11-09T06:00:00Z",
                40.0,
                false,
            ))
            .unwrap();
        // OL running month Nov 10 .. Dec 10 covers week of 16 Nov as a MonthWeek.
        tiny.history
            .append(&Sample {
                t: utc("2026-11-18T10:00:00Z"),
                account: ol.clone(),
                src: Source::Poll,
                l: vec![LimitSample {
                    k: LimitKind::Other("monthly_credits".to_string()),
                    m: None,
                    p: 35.0,
                    r: Some(utc("2026-12-10T22:07:00Z")),
                    b: false,
                }],
            })
            .unwrap();

        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let page = overview(&tiny.ctx(), &q).unwrap();
        let cur = page
            .weeks
            .iter()
            .find(|w| w.week == utc("2026-11-16T00:00:00Z"))
            .expect("running week of 16 Nov");
        assert!(cur.running);
        assert!(cur
            .cells
            .iter()
            .any(|c| c.subscription == tiny.lb().id && c.state == CellState::Running));
        assert!(cur
            .cells
            .iter()
            .any(|c| c.subscription == oa.acc && c.state == CellState::NotRead));
        assert!(cur
            .month_weeks
            .iter()
            .any(|mw| mw.subscription == ol.acc && mw.ends == utc("2026-12-10T22:07:00Z")));
    }

    #[test]
    fn this_week_is_the_same_page_with_one_row() {
        let tiny = tiny();
        let q = Query {
            range: RangeKey::ThisWeek,
            accounts: Vec::new(),
            host: None,
        };
        let page = overview(&tiny.ctx(), &q).unwrap();
        assert_eq!(page.weeks.len(), 1);
        assert!(page.weeks[0].running);
        assert_eq!(page.weeks[0].week, utc("2026-11-16T00:00:00Z"));
        assert_eq!(page.weeks[0].figures, page.total);
    }

    #[test]
    fn the_findings_appear_only_while_their_condition_holds() {
        let tiny = tiny();
        let dir = tempdir().expect("temp history");
        let history = HistoryDir::at(dir.path(), "atlas");
        let accounts = vec![tiny.lb().clone()];
        history
            .append(&weekly(
                &tiny.lb_ref(),
                "2026-11-09T10:00:00Z",
                "2026-11-16T10:00:00Z",
                100.0,
                false,
            ))
            .unwrap();
        let ctx = Ctx {
            history: &history,
            accounts: &accounts,
            provider_subscriptions: &[],
            now: utc("2026-11-16T12:00:00Z"),
            ..tiny.ctx()
        };
        let last_week = Query {
            range: RangeKey::LastWeek,
            accounts: Vec::new(),
            host: None,
        };
        let clean = overview(&ctx, &last_week).unwrap();
        assert_eq!(
            clean.findings.len(),
            1,
            "only Claude sentence: {:?}",
            clean.findings
        );
        assert!(clean.findings[0].contains("Claude"), "{:?}", clean.findings);

        // Now add expired, blocked (> 3 min), extra (> 100 % on LB), and not read (OA).
        let mut full_tiny = tiny;
        let oa = oa_ref();
        full_tiny
            .provider_subscriptions
            .push(provider_subscription(&oa, "OA", Some(20.0)));
        full_tiny
            .history
            .append(&weekly(
                &oa,
                "2026-11-02T06:00:00Z",
                "2026-11-09T06:00:00Z",
                50.0,
                false,
            ))
            .unwrap();
        // Add an early reset + second window on AC in week of 2 Nov (100% + 48% = 148% -> extra > 0).
        full_tiny
            .history
            .append_many(&[
                weekly(
                    &full_tiny.ac_ref(),
                    "2026-11-02T02:00:00Z",
                    "2026-11-05T12:00:00Z",
                    100.0,
                    true,
                ),
                weekly(
                    &full_tiny.ac_ref(),
                    "2026-11-05T12:00:00Z",
                    "2026-11-08T12:00:00Z",
                    48.0,
                    false,
                ),
            ])
            .unwrap();
        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let full = overview(&full_tiny.ctx(), &q).unwrap();
        assert_eq!(
            full.findings.len(),
            5,
            "all 5 findings: {:?}",
            full.findings
        );
        assert!(
            full.findings[0].starts_with("Of ")
                && full.findings[0].contains("EUR expired")
                && full.findings[0].contains("LB's"),
            "expired finding: {:?}",
            full.findings[0]
        );
        assert!(
            full.findings[1].contains("2 Claude subscriptions")
                && full.findings[1].contains("EUR expired"),
            "Claude finding: {:?}",
            full.findings[1]
        );
        assert!(
            full.findings[2].starts_with("Blocked 2h.")
                && full.findings[2].contains("week of 2 Nov"),
            "blocked finding: {:?}",
            full.findings[2]
        );
        assert!(
            full.findings[3].contains("1 week above 100 % gave")
                && full.findings[3].contains("EUR of extra use: AC in the week of 2 Nov"),
            "extra finding: {:?}",
            full.findings[3]
        );
        assert!(
            full.findings[4].contains("OA's usage was not read in 2 weeks:")
                && full.findings[4].contains("EUR is neither used nor expired."),
            "not-read finding: {:?}",
            full.findings[4]
        );
        assert_eq!(full.expired_most.len(), 2);
        assert_eq!(full.expired_most[0], full_tiny.lb().id);
        assert_eq!(full.blocked_most, Some((utc("2026-11-02T00:00:00Z"), 2.0)));
    }

    #[test]
    fn the_three_projects_of_a_week_are_ranked_by_api_value() {
        let tiny = tiny();
        let dir = tempdir().expect("temp history");
        let history = HistoryDir::at(dir.path(), "atlas");
        history
            .append(&Event {
                t: utc("2026-11-01T00:00:00Z"),
                kind: EventKind::Live {
                    account: Some(tiny.lb_ref()),
                },
            })
            .unwrap();
        let specs = [
            ("github.com/sam/atlas", "/home/sam/projects/atlas", 400_000),
            (
                "github.com/sam/ledger",
                "/home/sam/projects/ledger",
                300_000,
            ),
            (
                "github.com/acme/acme-kb",
                "/home/sam/projects/acme-kb",
                200_000,
            ),
            ("github.com/sam/notes", "/home/sam/projects/notes", 100_000),
        ];
        for (repo, cwd, out) in specs {
            history
                .append(&TokenRecord {
                    t: utc("2026-11-11T10:00:00Z"),
                    minutes: 5,
                    session: format!("s-{out}"),
                    project: ProjectKey::Repo(repo.to_string()),
                    cwd: cwd.to_string(),
                    model: "claude-opus-5-5".to_string(),
                    input: 0,
                    out,
                    cw: 0,
                    cr: 0,
                    answers: 1,
                    agent_answers: 0,
                    company: None,
                })
                .unwrap();
        }
        // Also add a fifth project with only an unpriced local model (R6):
        // must not leak as 0 % or change the four priced projects' shares.
        history
            .append(&TokenRecord {
                t: utc("2026-11-11T11:00:00Z"),
                minutes: 1,
                session: "s-unpriced".to_string(),
                project: ProjectKey::Folder("local-scratch".to_string()),
                cwd: "/home/sam/local-scratch".to_string(),
                model: "qwen-local".to_string(),
                input: 10,
                out: 2,
                cw: 0,
                cr: 0,
                answers: 1,
                agent_answers: 0,
                company: None,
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
        let page = overview(&ctx, &q).unwrap();
        assert_eq!(page.weeks.len(), 1);
        let projects = &page.weeks[0].projects;
        assert_eq!(projects.len(), 4, "top 3 + other: {projects:?}");
        assert_eq!(projects[0].0, "atlas");
        assert!(close(projects[0].1, 40.0));
        assert_eq!(projects[1].0, "ledger");
        assert!(close(projects[1].1, 30.0));
        assert_eq!(projects[2].0, "acme-kb");
        assert!(close(projects[2].1, 20.0));
        assert_eq!(projects[3].0, "other");
        assert!(close(projects[3].1, 10.0));
        assert!(
            !page.total.blocked_hours.is_sign_negative(),
            "zero blocked hours must be +0.0, not -0.0"
        );
    }
}
