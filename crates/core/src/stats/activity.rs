//! The Activity page (R8, R9, R10, R13 Activity): the six tiles, the 168-hour
//! weekday × hour heat map with blocked hours per weekday, the hosts table with
//! each host's last-7-days strip, the models breakdown, and the ten largest
//! sessions. Reads only from [`super::book::Book`] (R15).

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Datelike, Duration, TimeZone, Utc};
use serde::Serialize;

use crate::live_sessions::Values;
use crate::transcripts::Tokens;

use super::blocked;
use super::book::{Book, Booked, Figures, Needs};
use super::ledger::Notes;
use super::projects::{bucket_values, largest_sessions};
use super::{
    local_day_start, local_hour_of_week, local_hour_start, next_local_day_start, range_of,
    record_chosen, Ctx, Query, Range, StatsError,
};

/// One session of the range, largest by output tokens (shared by Activity and
/// Projects detail, with `workedHours` counted by R9).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BigSession {
    /// `<project>-<first two characters of the session id>`.
    pub label: String,
    /// Claude Code's own title of the session from its newest
    /// [`crate::history::SessionRecord`]; `None` without one or without a title.
    pub title: Option<String>,
    pub project: String,
    pub host: String,
    /// The model with the most output tokens; `None` without tokens.
    pub model: Option<String>,
    /// The session's distinct local clock hours with output tokens > 0 (R9).
    pub worked_hours: u32,
    pub tokens: Tokens,
    pub values: Values,
    /// `agents_started` of the session's newest `SessionRecord`, any time;
    /// `None` without one.
    pub agents: Option<u32>,
}

/// The busiest host in the range and the whole hours of the range up to now (R9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostHours {
    pub host: String,
    pub hours: u32,
    pub of: u32,
}

/// The six tiles at the top of the Activity page (R13 Activity).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityTiles {
    pub figures: Figures,
    pub sessions: u32,
    pub busiest_host: Option<HostHours>,
    pub busiest_hour: Option<(DateTime<Utc>, u64)>,
    /// Up to two weekdays with the most blocked time (Monday = 0), largest
    /// first, ties Monday first; empty when blocked time is 0.
    pub blocked_most: Vec<u32>,
}

/// One host's last 7 days (168 local hours), split across the four host states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostHours7 {
    pub work: u32,
    pub on: u32,
    pub off: u32,
    pub unknown: u32,
}

/// One row of the Hosts tab (R13 Activity).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostRow {
    pub host: String,
    /// Distinct local clock hours in the range on this host holding a chosen
    /// token record with output tokens > 0 (R9).
    pub hours: u32,
    pub tokens_out: u64,
    pub api: Values,
    pub last7: HostHours7,
}

/// One row of the Models tab (R13 Activity); the core lists every model with
/// output tokens in the range and the page shortens the list.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRow {
    pub model: String,
    pub tokens_out: u64,
    /// Percent of total output tokens (`0.0..=100.0`).
    pub share: f64,
}

/// The Activity page of one range (R13 Activity, A-1).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityPage {
    pub tiles: ActivityTiles,
    pub weeks: u32,
    /// 168 values, Monday 00:00 local first: output tokens of that hour of the
    /// week divided by how often that hour has begun inside the range (R13).
    pub heat: Vec<f64>,
    /// Number of the 168 hours of the week whose heat value is 0.
    pub empty_hours: u32,
    /// 7 entries, Monday first: blocked hours on that weekday divided by how
    /// often that weekday has begun inside the range; `None` when the weekday
    /// has not begun inside the range (R13).
    pub blocked_by_weekday: Vec<Option<f64>>,
    pub hosts: Vec<HostRow>,
    pub models: Vec<ModelRow>,
    /// Up to ten largest sessions by output tokens, with `workedHours` counted
    /// by R9.
    pub largest: Vec<BigSession>,
    pub notes: Notes,
}

/// The Activity page of the range the query names.
pub fn activity<Tz: TimeZone + Copy>(ctx: &Ctx<Tz>, q: &Query) -> Result<ActivityPage, StatsError> {
    let range = range_of(q.range, ctx)?;
    activity_in(ctx, &range, q)
}

/// The Activity page of `range`; the page's [`activity`] takes the range from
/// its [`Query`], the tests name one.
pub(crate) fn activity_in<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    range: &Range,
    q: &Query,
) -> Result<ActivityPage, StatsError> {
    let book = Book::load_in(
        ctx,
        range,
        q,
        Needs {
            sessions: true,
            ups: true,
        },
    )?;
    Ok(activity_from(&book))
}

fn activity_from<Tz: TimeZone + Copy>(book: &Book<Tz>) -> ActivityPage {
    let ctx = &book.ctx;
    let effective_end = book.range.to.min(ctx.now);

    // Count how often each hour-of-week (0..168) and weekday (0..7) has begun
    // inside `[range.from, effective_end)` (R13).
    let (hour_begun, total_hours) = count_hours_begun(book.range.from, effective_end, &ctx.zone);
    let weekday_begun = count_weekdays_begun(book.range.from, effective_end, &ctx.zone);

    let in_range: Vec<&Booked> = book.records.iter().filter(|b| b.in_range).collect();

    // Sessions (R10), heat sums, busiest hour, per-host buckets, and per-model sums.
    let mut sessions: BTreeSet<(&str, &str)> = BTreeSet::new();
    let mut heat_sum = [0u64; 168];
    let mut by_clock_hour: BTreeMap<DateTime<Utc>, u64> = BTreeMap::new();
    let mut by_model: BTreeMap<&str, u64> = BTreeMap::new();
    let mut by_host_records: BTreeMap<&str, Vec<&Booked>> = BTreeMap::new();
    let mut by_host_hours: BTreeMap<&str, BTreeSet<DateTime<Utc>>> = BTreeMap::new();
    let mut by_host_out: BTreeMap<&str, u64> = BTreeMap::new();

    for &booked in &in_range {
        sessions.insert((booked.host.as_str(), booked.record.session.as_str()));
        by_host_records
            .entry(booked.host.as_str())
            .or_default()
            .push(booked);

        let out = booked.record.out;
        if out > 0 {
            let hour = local_hour_start(booked.record.t, &ctx.zone);
            let slot = local_hour_of_week(hour, &ctx.zone);
            heat_sum[slot] += out;
            *by_clock_hour.entry(hour).or_insert(0) += out;
            *by_model.entry(booked.record.model.as_str()).or_insert(0) += out;
            // R9: an hour with agent work holds a chosen token record with output tokens.
            by_host_hours
                .entry(booked.host.as_str())
                .or_default()
                .insert(hour);
            *by_host_out.entry(booked.host.as_str()).or_insert(0) += out;
        }
    }

    let heat: Vec<f64> = (0..168)
        .map(|slot| {
            let count = hour_begun[slot];
            if count == 0 {
                0.0
            } else {
                heat_sum[slot] as f64 / count as f64
            }
        })
        .collect();
    let empty_hours = heat.iter().filter(|&&v| v == 0.0).count() as u32;

    let blocked_totals = blocked::blocked_by_weekday(book.blocked(), book.rhythm(), &ctx.zone);
    let blocked_by_weekday: Vec<Option<f64>> = (0..7)
        .map(|wd| {
            if weekday_begun[wd] == 0 {
                None
            } else {
                Some(blocked_totals[wd] / weekday_begun[wd] as f64)
            }
        })
        .collect();

    let mut blocked_rank: Vec<(u32, f64)> = blocked_totals
        .iter()
        .enumerate()
        .filter(|(_, &hours)| hours > 0.0)
        .map(|(wd, &hours)| (wd as u32, hours))
        .collect();
    blocked_rank.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let blocked_most: Vec<u32> = blocked_rank.into_iter().take(2).map(|(wd, _)| wd).collect();

    let busiest_hour = by_clock_hour
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)));

    // Chosen hosts: `q.host`, else every host with an `in_range` record or an
    // `UpRecord` in `[range.from, effective_end)`.
    let host_names = chosen_hosts(book, effective_end, &in_range);
    let last7_map = host_last7(book, effective_end, &host_names);

    let mut hosts: Vec<HostRow> = host_names
        .into_iter()
        .map(|host| {
            let hours = by_host_hours
                .get(host.as_str())
                .map_or(0, |set| set.len() as u32);
            let tokens_out = by_host_out.get(host.as_str()).copied().unwrap_or(0);
            let recs = by_host_records
                .get(host.as_str())
                .map_or(&[][..], Vec::as_slice);
            let api = bucket_values(book, recs);
            let last7 = last7_map.get(host.as_str()).copied().unwrap_or(HostHours7 {
                work: 0,
                on: 0,
                off: 0,
                unknown: 168,
            });
            HostRow {
                host,
                hours,
                tokens_out,
                api,
                last7,
            }
        })
        .collect();
    hosts.sort_by(|a, b| {
        b.hours
            .cmp(&a.hours)
            .then_with(|| b.tokens_out.cmp(&a.tokens_out))
            .then_with(|| a.host.cmp(&b.host))
    });

    let busiest_host = hosts
        .first()
        .filter(|row| row.hours > 0)
        .map(|row| HostHours {
            host: row.host.clone(),
            hours: row.hours,
            of: total_hours,
        });

    let total_out: u64 = by_model.values().copied().sum();
    let mut models: Vec<ModelRow> = by_model
        .into_iter()
        .map(|(model, tokens_out)| ModelRow {
            model: model.to_string(),
            tokens_out,
            share: if total_out > 0 {
                tokens_out as f64 / total_out as f64 * 100.0
            } else {
                0.0
            },
        })
        .collect();
    models.sort_by(|a, b| {
        b.tokens_out
            .cmp(&a.tokens_out)
            .then_with(|| a.model.cmp(&b.model))
    });

    let largest = largest_sessions(book, &in_range, 10);
    let figures = book.figures(None);

    ActivityPage {
        tiles: ActivityTiles {
            figures,
            sessions: sessions.len() as u32,
            busiest_host,
            busiest_hour,
            blocked_most,
        },
        weeks: book.weeks.len() as u32,
        heat,
        empty_hours,
        blocked_by_weekday,
        hosts,
        models,
        largest,
        notes: book.notes(),
    }
}

/// How often each hour-of-week (`0..168`, Monday 00:00 local first) has begun
/// in `[from, end)`, plus the total number of hours that have begun.
fn count_hours_begun<Tz: TimeZone + Copy>(
    from: DateTime<Utc>,
    end: DateTime<Utc>,
    zone: &Tz,
) -> ([u32; 168], u32) {
    let mut counts = [0u32; 168];
    let mut total = 0u32;
    if from >= end {
        return (counts, total);
    }
    let mut cursor = local_hour_start(from, zone);
    while cursor < end {
        let slot = local_hour_of_week(cursor, zone);
        counts[slot] += 1;
        total += 1;
        cursor += Duration::hours(1);
    }
    (counts, total)
}

/// How often each weekday (`0..7`, Monday = 0) has begun in `[from, end)`.
fn count_weekdays_begun<Tz: TimeZone + Copy>(
    from: DateTime<Utc>,
    end: DateTime<Utc>,
    zone: &Tz,
) -> [u32; 7] {
    let mut counts = [0u32; 7];
    if from >= end {
        return counts;
    }
    let mut day = local_day_start(from, zone);
    while day < end {
        let wd = day.with_timezone(zone).weekday().num_days_from_monday() as usize;
        counts[wd] += 1;
        let next = next_local_day_start(day, zone);
        if next <= day {
            break;
        }
        day = next;
    }
    counts
}

fn chosen_hosts<Tz: TimeZone + Copy>(
    book: &Book<Tz>,
    effective_end: DateTime<Utc>,
    in_range: &[&Booked],
) -> Vec<String> {
    if let Some(host) = &book.query.host {
        return vec![host.clone()];
    }
    let mut hosts: BTreeSet<String> = in_range.iter().map(|b| b.host.clone()).collect();
    for hosted in &book.ups {
        if hosted.record.t >= book.range.from && hosted.record.t < effective_end {
            hosts.insert(hosted.host.clone());
        }
    }
    hosts.into_iter().collect()
}

/// Each host's last 7 days (168 local hours ending with the hour holding
/// `effective_end - 1 ns`): `work` (R9: chosen token record with positive
/// output tokens), `on` (`UpRecord`), `off` (after the host's first
/// `UpRecord`), or `unknown` (before the host's first `UpRecord`). Always sums
/// to 168.
fn host_last7<Tz: TimeZone + Copy>(
    book: &Book<Tz>,
    effective_end: DateTime<Utc>,
    hosts: &[String],
) -> BTreeMap<String, HostHours7> {
    let ctx = &book.ctx;
    let q = &book.query;
    let last = effective_end - Duration::nanoseconds(1);
    let lane_end = local_hour_start(last, &ctx.zone) + Duration::hours(1);
    let lane_from = lane_end - Duration::hours(168);

    let mut first_up: BTreeMap<&str, DateTime<Utc>> = BTreeMap::new();
    let mut up_hours: BTreeSet<(&str, DateTime<Utc>)> = BTreeSet::new();
    for hosted in &book.ups {
        first_up
            .entry(hosted.host.as_str())
            .and_modify(|first| {
                if hosted.record.t < *first {
                    *first = hosted.record.t;
                }
            })
            .or_insert(hosted.record.t);
        if hosted.record.t >= lane_from && hosted.record.t < effective_end {
            up_hours.insert((
                hosted.host.as_str(),
                local_hour_start(hosted.record.t, &ctx.zone),
            ));
        }
    }

    let mut work_hours: BTreeSet<(&str, DateTime<Utc>)> = BTreeSet::new();
    for hosted in &book.all_tokens {
        if hosted.record.t < lane_from || hosted.record.t >= effective_end || hosted.record.out == 0
        {
            continue;
        }
        if q.host.as_ref().is_some_and(|host| host != &hosted.host) {
            continue;
        }
        let valued = book.valuer.value(&hosted.host, &hosted.record);
        if !record_chosen(ctx, q, &valued) {
            continue;
        }
        work_hours.insert((
            hosted.host.as_str(),
            local_hour_start(hosted.record.t, &ctx.zone),
        ));
    }

    let mut result = BTreeMap::new();
    for host in hosts {
        let (mut work, mut on, mut off, mut unknown) = (0u32, 0u32, 0u32, 0u32);
        for step in 0..168 {
            let t = local_hour_start(lane_from + Duration::hours(step), &ctx.zone);
            let key = (host.as_str(), t);
            if work_hours.contains(&key) {
                work += 1;
            } else if up_hours.contains(&key) {
                on += 1;
            } else if first_up.get(host.as_str()).is_some_and(|first| t >= *first) {
                off += 1;
            } else {
                unknown += 1;
            }
        }
        result.insert(
            host.clone(),
            HostHours7 {
                work,
                on,
                off,
                unknown,
            },
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;

    use crate::api::LimitKind;
    use crate::history::{Event, EventKind, HistoryDir, TokenRecord, UpRecord};
    use crate::project::ProjectKey;
    use crate::stats::overview::overview;
    use crate::stats::tests::{all, tiny, utc};
    use crate::stats::RangeKey;

    fn two_weeks() -> Range {
        Range {
            from: utc("2026-11-02T00:00:00Z"),
            to: utc("2026-11-16T00:00:00Z"),
        }
    }

    #[test]
    fn an_hour_with_agent_work_has_output_tokens() {
        let tiny = tiny();
        // Add a cache-read-only record in a brand new hour (Thu 12 Nov 05:00):
        // out == 0 -> must NOT count as an hour with agent work (R9).
        tiny.history
            .append(&TokenRecord {
                t: utc("2026-11-12T05:00:00Z"),
                minutes: 60,
                session: "s-cr".to_string(),
                cwd: "/home/sam/projects/atlas/engine".to_string(),
                project: ProjectKey::Repo("github.com/sam/atlas".to_string()),
                model: "claude-opus-5-5".to_string(),
                input: 0,
                out: 0,
                cw: 0,
                cr: 5_000_000,
                answers: 1,
                agent_answers: 0,
                company: None,
            })
            .unwrap();
        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let page = activity(&tiny.ctx(), &q).unwrap();
        let atlas = page
            .hosts
            .iter()
            .find(|h| h.host == "atlas")
            .expect("atlas host row");
        // tiny() has 6 token records with out > 0 across 6 distinct hours:
        // 3 Nov 09:00, 3 Nov 10:00, 8 Nov 09:00, 11 Nov 09:00, 14 Nov 10:00, 14 Nov 11:00.
        assert_eq!(atlas.hours, 6, "cache-read-only hour must not count");
        assert_eq!(page.tiles.busiest_host.as_ref().unwrap().hours, 6);
        // The cache-read-only hour must not count in last7.work either.
        assert_eq!(
            atlas.last7.work, 2,
            "only 14 Nov 10:00 and 11:00 in last 7d"
        );
    }

    #[test]
    fn the_heat_divides_by_how_often_the_hour_began_in_the_range() {
        let mut tiny = tiny();
        // Two whole weeks (2 Nov..16 Nov) + running Wednesday (18 Nov 10:00):
        // Mon & Tue hours have begun 3 times; Wed 00..09 3 times, Wed 10..23 2 times; Thu..Sun 2 times.
        tiny.now = utc("2026-11-18T10:00:00Z");
        // Add 3M on Monday 09:00 (slot 9) and 2M on Thursday 09:00 (slot 3*24 + 9 = 81).
        tiny.history
            .append_many(&[
                TokenRecord {
                    t: utc("2026-11-02T09:00:00Z"),
                    minutes: 60,
                    session: "sm".to_string(),
                    cwd: "/home/sam/projects/atlas/engine".to_string(),
                    project: ProjectKey::Repo("github.com/sam/atlas".to_string()),
                    model: "claude-opus-5-5".to_string(),
                    input: 0,
                    out: 3_000_000,
                    cw: 0,
                    cr: 0,
                    answers: 1,
                    agent_answers: 0,
                    company: None,
                },
                TokenRecord {
                    t: utc("2026-11-05T09:00:00Z"),
                    minutes: 60,
                    session: "st".to_string(),
                    cwd: "/home/sam/projects/atlas/engine".to_string(),
                    project: ProjectKey::Repo("github.com/sam/atlas".to_string()),
                    model: "claude-opus-5-5".to_string(),
                    input: 0,
                    out: 2_000_000,
                    cw: 0,
                    cr: 0,
                    answers: 1,
                    agent_answers: 0,
                    company: None,
                },
            ])
            .unwrap();
        let range = Range {
            from: utc("2026-11-02T00:00:00Z"),
            to: tiny.now,
        };
        let page = activity_in(&tiny.ctx(), &range, &all()).unwrap();
        assert_eq!(page.heat.len(), 168);
        // Monday 09:00 began 3 times: 3_000_000 / 3 = 1_000_000.
        assert!(
            (page.heat[9] - 1_000_000.0).abs() < 1e-6,
            "Monday 09:00 heat: {}",
            page.heat[9]
        );
        // Thursday 09:00 began 2 times: 2_000_000 / 2 = 1_000_000.
        assert!(
            (page.heat[3 * 24 + 9] - 1_000_000.0).abs() < 1e-6,
            "Thursday 09:00 heat: {}",
            page.heat[3 * 24 + 9]
        );
    }

    #[test]
    fn a_weekday_that_has_not_begun_has_no_blocked_figure() {
        let mut tiny = tiny();
        // Running week on Wednesday 18 Nov 10:00: Mon, Tue, Wed have begun; Thu..Sun have NOT.
        tiny.now = utc("2026-11-18T10:00:00Z");
        let q = Query {
            range: RangeKey::ThisWeek,
            accounts: Vec::new(),
            host: None,
        };
        let page = activity(&tiny.ctx(), &q).unwrap();
        assert_eq!(page.blocked_by_weekday.len(), 7);
        assert!(page.blocked_by_weekday[0].is_some(), "Monday began");
        assert!(page.blocked_by_weekday[1].is_some(), "Tuesday began");
        assert!(page.blocked_by_weekday[2].is_some(), "Wednesday began");
        assert_eq!(page.blocked_by_weekday[3], None, "Thursday has not begun");
        assert_eq!(page.blocked_by_weekday[4], None, "Friday has not begun");
        assert_eq!(page.blocked_by_weekday[5], None, "Saturday has not begun");
        assert_eq!(page.blocked_by_weekday[6], None, "Sunday has not begun");
    }

    #[test]
    fn the_busiest_host_is_named_with_the_hours_of_the_range() {
        let tiny = tiny();
        let vega = HistoryDir::at(tiny.dir.path(), "vega");
        vega.append(&Event {
            t: utc("2026-11-02T08:00:00Z"),
            kind: EventKind::Live {
                account: Some(tiny.lb_ref()),
            },
        })
        .unwrap();
        vega.append(&TokenRecord {
            t: utc("2026-11-04T10:00:00Z"),
            minutes: 60,
            session: "sv1".to_string(),
            cwd: "/home/sam/projects/atlas/engine".to_string(),
            project: ProjectKey::Repo("github.com/sam/atlas".to_string()),
            model: "claude-opus-5-5".to_string(),
            input: 0,
            out: 500_000,
            cw: 0,
            cr: 0,
            answers: 1,
            agent_answers: 0,
            company: None,
        })
        .unwrap();
        fs::write(
            tiny.dir.path().join("vega/host.json"),
            "{\"machineId\":\"0b4e7c22-6a1d-4e3f-8c59-2d7a9e1b4f60\"}",
        )
        .unwrap();

        let range = two_weeks(); // 2 Nov 00:00 .. 16 Nov 00:00 = 336 hours
        let page = activity_in(&tiny.ctx(), &range, &all()).unwrap();
        let busiest = page
            .tiles
            .busiest_host
            .as_ref()
            .expect("busiest host present");
        assert_eq!(busiest.host, "atlas");
        assert_eq!(busiest.hours, 6);
        assert_eq!(busiest.of, 336);
        assert_eq!(page.hosts.len(), 2);
        assert_eq!(page.hosts[0].host, "atlas");
        assert_eq!(page.hosts[1].host, "vega");
        assert_eq!(page.hosts[1].hours, 1);
    }

    #[test]
    fn the_models_share_adds_up_to_one_hundred() {
        let tiny = tiny();
        // Add 6 more models so there are 7 total (core lists every model; page shortens).
        for (idx, name) in [
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "gpt-5-codex",
            "gpt-5-mini",
            "qwen-local",
            "deepseek-local",
        ]
        .iter()
        .enumerate()
        {
            tiny.history
                .append(&TokenRecord {
                    t: utc(&format!("2026-11-12T{:02}:00:00Z", 10 + idx)),
                    minutes: 60,
                    session: format!("sm-{idx}"),
                    cwd: "/home/sam/projects/atlas/engine".to_string(),
                    project: ProjectKey::Repo("github.com/sam/atlas".to_string()),
                    model: (*name).to_string(),
                    input: 0,
                    out: 500_000 * (idx as u64 + 1),
                    cw: 0,
                    cr: 0,
                    answers: 1,
                    agent_answers: 0,
                    company: None,
                })
                .unwrap();
        }
        let page = activity_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        assert_eq!(page.models.len(), 7, "core lists every model");
        let sum: f64 = page.models.iter().map(|m| m.share).fold(0.0, |s, x| s + x);
        assert!(
            (sum - 100.0).abs() < 1e-6,
            "model shares must sum to 100, got {sum}"
        );
        for pair in page.models.windows(2) {
            assert!(pair[0].tokens_out >= pair[1].tokens_out);
        }
    }

    #[test]
    fn the_tiles_figures_are_the_overviews() {
        let tiny = tiny();
        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let act = activity(&tiny.ctx(), &q).unwrap();
        let ov = overview(&tiny.ctx(), &q).unwrap();
        assert_eq!(act.tiles.figures, ov.total);
        assert_eq!(act.weeks, ov.weeks.len() as u32);
        // Verify blocked_most names Saturday (weekday 5) when LB is blocked on Saturday 7 Nov 10..12.
        assert_eq!(act.tiles.blocked_most, vec![5]);
        // Verify busiest_hour is Sat 14 Nov 10:00 (2M output tokens).
        assert_eq!(
            act.tiles.busiest_hour,
            Some((utc("2026-11-14T10:00:00Z"), 2_000_000))
        );
        // Verify camelCase wire format.
        let json = serde_json::to_value(&act).unwrap();
        assert!(json["tiles"]["busiestHost"].is_object());
        assert!(json["tiles"]["busiestHour"].is_array());
        assert!(json["blockedByWeekday"].is_array());
        assert!(json["emptyHours"].is_number());
    }

    #[test]
    fn the_last_seven_days_of_a_host_add_up_to_one_hundred_sixty_eight() {
        let tiny = tiny();
        let vega = HistoryDir::at(tiny.dir.path(), "vega");
        vega.append(&UpRecord {
            t: utc("2026-11-16T08:00:00Z"),
        })
        .unwrap();
        fs::write(
            tiny.dir.path().join("vega/host.json"),
            "{\"machineId\":\"0b4e7c22-6a1d-4e3f-8c59-2d7a9e1b4f60\"}",
        )
        .unwrap();
        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let page = activity(&tiny.ctx(), &q).unwrap();
        assert_eq!(page.hosts.len(), 2);
        for row in &page.hosts {
            let sum = row.last7.work + row.last7.on + row.last7.off + row.last7.unknown;
            assert_eq!(
                sum, 168,
                "host {} last7 must add up to 168: {:?}",
                row.host, row.last7
            );
        }
        // Check vega's states: 1 hour on (16 Nov 08:00), off after, unknown before.
        let vega_row = page.hosts.iter().find(|h| h.host == "vega").unwrap();
        assert_eq!(vega_row.last7.work, 0);
        assert_eq!(vega_row.last7.on, 1);
        assert!(vega_row.last7.off > 0);
        assert!(vega_row.last7.unknown > 0);
    }

    #[test]
    fn blocked_most_lists_up_to_two_weekdays_and_empty_range_is_clean() {
        let tiny = tiny();
        // Add a second blocked span on Sunday 8 Nov 09:00..10:00 while AC is live.
        tiny.history
            .append_many(&[
                Event {
                    t: utc("2026-11-08T09:00:00Z"),
                    kind: EventKind::Blocked {
                        account: tiny.ac_ref(),
                        k: LimitKind::Session,
                        m: None,
                    },
                },
                Event {
                    t: utc("2026-11-08T09:30:00Z"),
                    kind: EventKind::Unblocked {
                        account: tiny.ac_ref(),
                        k: LimitKind::Session,
                        m: None,
                    },
                },
            ])
            .unwrap();
        let page = activity_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        // Saturday (5) has 2h blocked (working rhythm includes Sat 10:00 & 11:00 from 14 Nov),
        // Sunday (6) has 0.5h blocked (working rhythm includes Sun 09:00 from 8 Nov).
        assert_eq!(page.tiles.blocked_most, vec![5, 6]);
        assert!(page.blocked_by_weekday[5].unwrap() > 0.0);
        assert!(page.blocked_by_weekday[6].unwrap() > 0.0);

        let empty = Range {
            from: utc("2026-11-02T00:00:00Z"),
            to: utc("2026-11-02T00:00:00Z"),
        };
        let empty_page = activity_in(&tiny.ctx(), &empty, &all()).unwrap();
        assert_eq!(empty_page.empty_hours, 168);
        assert_eq!(empty_page.blocked_by_weekday, vec![None; 7]);
        assert_eq!(empty_page.tiles.busiest_host, None);
        assert_eq!(empty_page.tiles.busiest_hour, None);
        assert!(empty_page.tiles.blocked_most.is_empty());
    }

    #[test]
    fn largest_sessions_lists_up_to_ten_with_per_host_agents_and_none_without_record() {
        let tiny = tiny();
        // Add 11 sessions on atlas (one without a SessionRecord -> agents: None),
        // plus the SAME session id on host `vega` with a different agent count.
        let shared_id = "ab12cd34-0000-4000-8000-000000000001";
        let mut records = Vec::new();
        for idx in 1..=11u64 {
            let sid = if idx == 11 {
                shared_id.to_string()
            } else {
                format!("f{idx:01x}000000-0000-4000-8000-0000000000{idx:02}")
            };
            records.push(TokenRecord {
                t: utc("2026-11-10T10:00:00Z"),
                minutes: 5,
                session: sid,
                cwd: "/home/sam/projects/atlas".to_string(),
                project: ProjectKey::Repo("github.com/sam/atlas".to_string()),
                model: "claude-opus-5-5".to_string(),
                input: 0,
                out: idx * 1_000_000,
                cw: 0,
                cr: 0,
                answers: 1,
                agent_answers: 0,
                company: None,
            });
        }
        tiny.history.append_many(&records).unwrap();
        // SessionRecord for shared_id on atlas (3 agents), and NO SessionRecord for idx==10.
        tiny.history
            .append(&crate::history::SessionRecord {
                t: utc("2026-11-10T10:30:00Z"),
                session: shared_id.to_string(),
                cwd: "/home/sam/projects/atlas".to_string(),
                project: ProjectKey::Repo("github.com/sam/atlas".to_string()),
                entrypoint: None,
                title: Some("Atlas big session".to_string()),
                first: utc("2026-11-10T10:00:00Z"),
                last: utc("2026-11-10T10:30:00Z"),
                agents_started: 3,
                agents_finished: 3,
                closed: true,
            })
            .unwrap();

        // Same session id on vega with 7 agents and 9.5M output tokens.
        let vega_dir = tiny.history.root().join("vega");
        std::fs::create_dir_all(&vega_dir).unwrap();
        std::fs::write(
            vega_dir.join("host.json"),
            r#"{"machineId":"vega-machine-id","host":"vega"}"#,
        )
        .unwrap();
        let vega_tok = TokenRecord {
            t: utc("2026-11-10T11:00:00Z"),
            minutes: 5,
            session: shared_id.to_string(),
            cwd: "/home/sam/projects/atlas".to_string(),
            project: ProjectKey::Repo("github.com/sam/atlas".to_string()),
            model: "claude-opus-5-5".to_string(),
            input: 0,
            out: 9_500_000,
            cw: 0,
            cr: 0,
            answers: 1,
            agent_answers: 0,
            company: None,
        };
        std::fs::write(
            vega_dir.join("tokens-2026-11.jsonl"),
            format!("{}\n", serde_json::to_string(&vega_tok).unwrap()),
        )
        .unwrap();
        let vega_sess = crate::history::SessionRecord {
            t: utc("2026-11-10T11:20:00Z"),
            session: shared_id.to_string(),
            cwd: "/home/sam/projects/atlas".to_string(),
            project: ProjectKey::Repo("github.com/sam/atlas".to_string()),
            entrypoint: None,
            title: Some("Vega big session".to_string()),
            first: utc("2026-11-10T11:00:00Z"),
            last: utc("2026-11-10T11:20:00Z"),
            agents_started: 7,
            agents_finished: 7,
            closed: true,
        };
        std::fs::write(
            vega_dir.join("sessions-2026-11.jsonl"),
            format!("{}\n", serde_json::to_string(&vega_sess).unwrap()),
        )
        .unwrap();

        let page = activity_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        assert_eq!(page.largest.len(), 10, "Activity lists at most 10 sessions");
        assert!(page
            .largest
            .windows(2)
            .all(|w| w[0].tokens.out >= w[1].tokens.out));

        // Top 3: atlas 11M (agents=3), atlas 10M (no SessionRecord -> agents=None), vega 9.5M (agents=7).
        assert_eq!(page.largest[0].host, "atlas");
        assert_eq!(page.largest[0].label, "atlas-ab");
        assert_eq!(page.largest[0].title.as_deref(), Some("Atlas big session"));
        assert_eq!(page.largest[0].agents, Some(3));
        assert_eq!(page.largest[0].worked_hours, 1);

        assert_eq!(page.largest[1].host, "atlas");
        assert_eq!(page.largest[1].tokens.out, 10_000_000);
        assert_eq!(page.largest[1].agents, None);

        assert_eq!(page.largest[2].host, "vega");
        assert_eq!(page.largest[2].label, "atlas-ab");
        assert_eq!(page.largest[2].title.as_deref(), Some("Vega big session"));
        assert_eq!(page.largest[2].agents, Some(7));
    }
}
