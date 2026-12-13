//! Blocked time (R8): the 1.7.3 rule moved here so every page reads from
//! [`super::book::Book`] instead of the history. Nothing here reads the history.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Datelike, Duration, TimeZone, Utc};

use crate::burn::{rates, Rhythm, RHYTHM_WEEKS};
use crate::history::{AccountRef, Event, EventKind, Hosted, Range, TokenRecord};
use crate::money::{Company, Prices};

use super::book::Book;
use super::{
    account_chosen, local_hour_of_week, local_hour_start, next_local_day_start, next_week_start,
    week_start, BlockedSpan, Ctx, Query, StatsError,
};

pub(crate) type BlockedInterval = (String, AccountRef, DateTime<Utc>, DateTime<Utc>);
/// A block belongs to one host and one account.
type BlockKey = (String, AccountRef);
/// The limits a block holds open, by API name and model.
type OpenLimits = BTreeSet<(String, Option<String>)>;

/// The four-week working rhythm of `company` ending at `range_to`, learned from
/// `tokens` in `[range_to - RHYTHM_WEEKS, range_to)` across all hosts (R8).
pub(crate) fn rhythm_for_company<Tz: TimeZone + Copy>(
    tokens: &[Hosted<TokenRecord>],
    range_to: DateTime<Utc>,
    zone: &Tz,
    prices: &Prices,
    company: Company,
) -> Rhythm {
    let from = range_to - Duration::weeks(RHYTHM_WEEKS);
    let recent: Vec<Hosted<TokenRecord>> = tokens
        .iter()
        .filter(|hosted| hosted.record.t >= from && hosted.record.t < range_to)
        .cloned()
        .collect();
    rates::rhythm_of_company(&recent, range_to, zone, prices, company)
}

/// The stretches in which an account was blocked on one host, any limit kind. A
/// block that is still open at the last event counts up to `open_to` (the
/// range's end).
pub(crate) fn block_intervals(
    events: &[Hosted<Event>],
    open_to: DateTime<Utc>,
) -> Vec<BlockedInterval> {
    let mut active: BTreeMap<BlockKey, OpenLimits> = BTreeMap::new();
    let mut opened: BTreeMap<BlockKey, DateTime<Utc>> = BTreeMap::new();
    let mut intervals = Vec::new();
    for hosted in events {
        match &hosted.record.kind {
            EventKind::Blocked { account, k, m } => {
                let key = (hosted.host.clone(), account.clone());
                let blocked = active.entry(key.clone()).or_default();
                let was_empty = blocked.is_empty();
                blocked.insert((k.as_api().to_string(), m.clone()));
                if was_empty {
                    opened.insert(key, hosted.record.t);
                }
            }
            EventKind::Unblocked { account, k, m } => {
                let key = (hosted.host.clone(), account.clone());
                let Some(blocked) = active.get_mut(&key) else {
                    continue;
                };
                blocked.remove(&(k.as_api().to_string(), m.clone()));
                if blocked.is_empty() {
                    active.remove(&key);
                    if let Some(start) = opened.remove(&key) {
                        if start < hosted.record.t {
                            intervals.push((key.0, key.1, start, hosted.record.t));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    for (key, blocked) in active {
        if blocked.is_empty() {
            continue;
        }
        if let Some(start) = opened.remove(&key) {
            if start < open_to {
                intervals.push((key.0, key.1, start, open_to));
            }
        }
    }
    intervals.sort_by(|a, b| {
        a.2.cmp(&b.2)
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.1.cmp(&b.1))
    });
    intervals
}

/// The hours of `[from, to)` that fall in a working hour of `rhythm`.
pub(crate) fn working_hours<Tz: TimeZone + Copy>(
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    rhythm: &Rhythm,
    zone: &Tz,
) -> f64 {
    let mut hours = 0.0;
    let mut cursor = from;
    while cursor < to {
        let next = (local_hour_start(cursor, zone) + Duration::hours(1)).min(to);
        if rhythm.usd[local_hour_of_week(cursor, zone)] > 0.0 {
            hours += seconds_between(cursor, next) / 3600.0;
        }
        cursor = next;
    }
    hours
}

fn seconds_between(from: DateTime<Utc>, to: DateTime<Utc>) -> f64 {
    let span = to.signed_duration_since(from);
    span.num_seconds() as f64 + span.subsec_nanos() as f64 / 1e9
}

pub(crate) fn hosts_of(q: &Query, events: &[Hosted<Event>]) -> Vec<String> {
    match &q.host {
        Some(host) => vec![host.clone()],
        None => {
            let mut hosts: Vec<String> = events.iter().map(|hosted| hosted.host.clone()).collect();
            hosts.sort();
            hosts.dedup();
            hosts
        }
    }
}

/// Claude accounts' blocked spans in `range`, computed purely from already-read
/// events and rhythm (R8). Every span has `avoidable_hours: 0.0`.
pub(crate) fn claude_spans_from<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    range: &Range,
    q: &Query,
    events: &[Hosted<Event>],
    rhythm: &Rhythm,
) -> Vec<BlockedSpan> {
    let block_events: Vec<Hosted<Event>> = events
        .iter()
        .filter(|hosted| match &hosted.record.kind {
            EventKind::Blocked { account, .. } | EventKind::Unblocked { account, .. } => {
                Company::of_account(account) == Company::Anthropic
            }
            _ => false,
        })
        .cloned()
        .collect();
    let intervals = block_intervals(&block_events, range.to);
    let claude_timelines = rates::timelines(events);

    let mut spans = Vec::new();
    for host in hosts_of(q, &block_events) {
        let Some(timeline) = claude_timelines.get(&host) else {
            continue;
        };
        for (interval_host, account, blocked_from, blocked_to) in &intervals {
            if interval_host != &host {
                continue;
            }
            if !account_chosen(ctx, q, Some(account)) {
                continue;
            }
            let start = (*blocked_from).max(range.from);
            let end = (*blocked_to).min(range.to);
            if start >= end {
                continue;
            }
            let mut points = vec![start];
            points.extend(timeline.changes_between(start, end));
            points.push(end);
            points.sort_unstable();
            points.dedup();
            for pair in points.windows(2) {
                let (from, to) = (pair[0], pair[1]);
                if from >= to {
                    continue;
                }
                if timeline.at(from) != Some(account) {
                    continue;
                }
                spans.push(BlockedSpan {
                    host: host.clone(),
                    account: account.clone(),
                    from,
                    to,
                    hours: working_hours(from, to, rhythm, &ctx.zone),
                    avoidable_hours: 0.0,
                });
            }
        }
    }
    spans.sort_by(|a, b| {
        a.from
            .cmp(&b.from)
            .then_with(|| a.host.cmp(&b.host))
            .then_with(|| a.account.cmp(&b.account))
    });
    spans
}

/// The Claude accounts' blocked spans of the book's range, with their hours (R8).
#[allow(dead_code)]
pub(crate) fn blocked_spans<Tz: TimeZone + Copy>(
    book: &Book<Tz>,
) -> Result<Vec<BlockedSpan>, StatsError> {
    Ok(claude_spans_from(
        &book.ctx,
        &book.range,
        &book.query,
        &book.events,
        book.rhythm(),
    ))
}

/// The blocked hours of `spans` per calendar week: a span is split at every
/// week start it crosses and each part counts the working hours it has (R8).
pub(crate) fn blocked_by_week<Tz: TimeZone + Copy>(
    spans: &[BlockedSpan],
    rhythm: &Rhythm,
    zone: &Tz,
) -> BTreeMap<DateTime<Utc>, f64> {
    let mut by_week = BTreeMap::new();
    for span in spans {
        let mut cursor = span.from;
        while cursor < span.to {
            let week = week_start(cursor, zone);
            let end = next_week_start(week, zone).min(span.to);
            *by_week.entry(week).or_insert(0.0) += working_hours(cursor, end, rhythm, zone);
            cursor = end;
        }
    }
    by_week
}

/// The blocked hours of `spans` per local weekday, Monday first: a span is
/// split at every local midnight it crosses and each part counts the working
/// hours it has (R8).
pub(crate) fn blocked_by_weekday<Tz: TimeZone + Copy>(
    spans: &[BlockedSpan],
    rhythm: &Rhythm,
    zone: &Tz,
) -> [f64; 7] {
    let mut by_day = [0.0; 7];
    for span in spans {
        let mut cursor = span.from;
        while cursor < span.to {
            let local = cursor.with_timezone(zone);
            let day = local.weekday().num_days_from_monday() as usize;
            let next = next_local_day_start(cursor, zone).min(span.to);
            by_day[day] += working_hours(cursor, next, rhythm, zone);
            cursor = next;
        }
    }
    by_day
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;

    use crate::api::LimitKind;
    use crate::history::{EventKind, HistoryDir};
    use crate::stats::book::Needs;
    use crate::stats::tests::{all, provider_subscription, tiny, utc};
    use crate::stats::{Query, RangeKey};

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.001
    }

    fn two_weeks() -> Range {
        Range {
            from: utc("2026-11-02T00:00:00Z"),
            to: utc("2026-11-16T00:00:00Z"),
        }
    }

    #[test]
    fn blocked_hours_are_what_they_were_before_the_move() {
        let tiny = tiny();
        let range = two_weeks();
        let q = all();

        let legacy = crate::stats::blocked_spans(&tiny.ctx(), &range, &q, Company::Anthropic)
            .expect("legacy blocked_spans");
        let book = Book::load_in(&tiny.ctx(), &range, &q, Needs::default()).expect("book");
        let spans = blocked_spans(&book).expect("moved blocked_spans");

        assert_eq!(spans.len(), legacy.len());
        assert_eq!(spans.len(), 2);
        let total: f64 = spans.iter().map(|s| s.hours).sum();
        let legacy_total: f64 = legacy.iter().map(|s| s.hours).sum();
        assert!(close(total, 2.0), "total {total}");
        assert!(close(total, legacy_total));

        let by_week = blocked_by_week(&spans, book.rhythm(), &tiny.offset);
        assert!(close(
            by_week
                .get(&utc("2026-11-02T00:00:00Z"))
                .copied()
                .unwrap_or(0.0),
            2.0
        ));
        assert!(close(
            by_week
                .get(&utc("2026-11-09T00:00:00Z"))
                .copied()
                .unwrap_or(0.0),
            0.0
        ));

        let by_day = blocked_by_weekday(&spans, book.rhythm(), &tiny.offset);
        // Sat 7 Nov 10:00..12:00 UTC -> weekday index 5 (Saturday) has 2.0 h.
        assert!(close(by_day[5], 2.0), "Sat {}", by_day[5]);
        for (idx, hours) in by_day.iter().enumerate() {
            if idx != 5 {
                assert!(close(*hours, 0.0), "day {idx} has {hours}");
            }
        }

        // Minute precision check: range starting at 11:30 gives 0.5 h.
        let half_hour = Range {
            from: utc("2026-11-07T11:30:00Z"),
            to: utc("2026-11-16T00:00:00Z"),
        };
        let half_book = Book::load_in(&tiny.ctx(), &half_hour, &q, Needs::default()).unwrap();
        let half_hours: f64 = half_book.blocked().iter().map(|s| s.hours).sum();
        assert!(close(half_hours, 0.5), "half hour {half_hours}");
    }

    #[test]
    fn a_chosen_host_shows_its_own_blocked_time() {
        let tiny = tiny();
        let lb = tiny.lb_ref();
        let vega = HistoryDir::at(tiny.dir.path(), "vega");
        vega.append_many(&[
            Event {
                t: utc("2026-11-02T08:00:00Z"),
                kind: EventKind::Live {
                    account: Some(lb.clone()),
                },
            },
            Event {
                t: utc("2026-11-07T11:00:00Z"),
                kind: EventKind::Blocked {
                    account: lb.clone(),
                    k: LimitKind::WeeklyAll,
                    m: None,
                },
            },
            Event {
                t: utc("2026-11-07T13:00:00Z"),
                kind: EventKind::Unblocked {
                    account: lb.clone(),
                    k: LimitKind::WeeklyAll,
                    m: None,
                },
            },
        ])
        .unwrap();
        fs::write(
            tiny.dir.path().join("vega/host.json"),
            "{\"machineId\":\"0b4e7c22-6a1d-4e3f-8c59-2d7a9e1b4f60\"}",
        )
        .unwrap();

        let range = two_weeks();
        // Both hosts: atlas 2.0h + vega 1.0h (11:00..12:00 working hour) = 3.0h.
        let both = Book::load_in(&tiny.ctx(), &range, &all(), Needs::default()).unwrap();
        assert!(close(both.figures(None).blocked_hours, 3.0));

        // Only atlas: 2.0h.
        let q_atlas = Query {
            range: RangeKey::All,
            accounts: Vec::new(),
            host: Some("atlas".to_string()),
        };
        let only_atlas = Book::load_in(&tiny.ctx(), &range, &q_atlas, Needs::default()).unwrap();
        assert!(close(only_atlas.figures(None).blocked_hours, 2.0));

        // Only vega: 1.0h.
        let q_vega = Query {
            range: RangeKey::All,
            accounts: Vec::new(),
            host: Some("vega".to_string()),
        };
        let only_vega = Book::load_in(&tiny.ctx(), &range, &q_vega, Needs::default()).unwrap();
        assert!(close(only_vega.figures(None).blocked_hours, 1.0));
    }

    #[test]
    fn a_block_counts_only_while_its_account_was_in_use_on_that_host() {
        let tiny = tiny();
        // In tiny(), LB is blocked 7 Nov 10:00..9 Nov 17:00, but atlas switched
        // from LB to AC at 7 Nov 12:00. Only 10:00..12:00 counts.
        let book = Book::load_in(&tiny.ctx(), &two_weeks(), &all(), Needs::default()).unwrap();
        let lb_spans: Vec<&BlockedSpan> = book
            .blocked()
            .iter()
            .filter(|s| s.account == tiny.lb_ref())
            .collect();
        assert_eq!(lb_spans.len(), 1);
        assert_eq!(lb_spans[0].from, utc("2026-11-07T10:00:00Z"));
        assert_eq!(lb_spans[0].to, utc("2026-11-07T12:00:00Z"));
        assert!(close(lb_spans[0].hours, 2.0));
    }

    #[test]
    fn a_block_open_at_the_end_counts_up_to_the_end() {
        let tiny = tiny();
        // Add an open block on AC (active on atlas from 7 Nov 12:00 on) with
        // no Unblocked event at all on Sat 14 Nov 10:00..
        tiny.history
            .append(&Event {
                t: utc("2026-11-14T10:00:00Z"),
                kind: EventKind::Blocked {
                    account: tiny.ac_ref(),
                    k: LimitKind::WeeklyAll,
                    m: None,
                },
            })
            .unwrap();
        let range = Range {
            from: utc("2026-11-02T00:00:00Z"),
            to: utc("2026-11-14T11:30:00Z"),
        };
        let book = Book::load_in(&tiny.ctx(), &range, &all(), Needs::default()).unwrap();
        let ac_open = book
            .blocked()
            .iter()
            .find(|s| s.account == tiny.ac_ref() && s.from == utc("2026-11-14T10:00:00Z"))
            .expect("open block counted up to range.to");
        assert_eq!(ac_open.to, utc("2026-11-14T11:30:00Z"));
        assert!(close(ac_open.hours, 1.5), "hours {}", ac_open.hours);
    }

    #[test]
    fn blocked_counts_only_the_hours_of_the_week_with_work_in_the_rhythm() {
        let tiny = tiny();
        let book = Book::load_in(&tiny.ctx(), &two_weeks(), &all(), Needs::default()).unwrap();
        // AC's block is Fri 13 Nov 02:00..03:00 (outside the rhythm's work hours -> 0.0 h).
        let ac = book
            .blocked()
            .iter()
            .find(|s| s.account == tiny.ac_ref())
            .expect("AC's night block span");
        assert_eq!(ac.from, utc("2026-11-13T02:00:00Z"));
        assert_eq!(ac.to, utc("2026-11-13T03:00:00Z"));
        assert!(close(ac.hours, 0.0), "night hour has no work in rhythm");
    }

    #[test]
    fn a_provider_subscriptions_block_is_not_in_blocked() {
        let mut tiny = tiny();
        let oa = AccountRef {
            acc: "oa-sub".to_string(),
            org: crate::providers::CODEX_ORG.to_string(),
        };
        tiny.provider_subscriptions
            .push(provider_subscription(&oa, "OA", Some(20.0)));
        // Add an OpenAI block during a working hour (Sat 7 Nov 10:00..12:00).
        tiny.history
            .append_many(&[
                Event {
                    t: utc("2026-11-07T10:00:00Z"),
                    kind: EventKind::Blocked {
                        account: oa.clone(),
                        k: LimitKind::WeeklyAll,
                        m: None,
                    },
                },
                Event {
                    t: utc("2026-11-07T12:00:00Z"),
                    kind: EventKind::Unblocked {
                        account: oa.clone(),
                        k: LimitKind::WeeklyAll,
                        m: None,
                    },
                },
            ])
            .unwrap();

        let book = Book::load_in(&tiny.ctx(), &two_weeks(), &all(), Needs::default()).unwrap();
        assert!(
            book.blocked().iter().all(|s| s.account != oa),
            "provider block must not be in Claude blocked spans"
        );
        // Still only LB's 2.0 h.
        assert!(close(book.figures(None).blocked_hours, 2.0));
    }
}
