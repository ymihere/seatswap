//! The Subscriptions page (R13 Subscriptions, S-1): each subscription's money,
//! API value, week-by-week grid, running status, plan history (`planNote`), and
//! "One full week gives" estimate. Reads only from [`super::book::Book`].

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, TimeZone, Utc};
use serde::Serialize;

use crate::history::{AccountRef, Event, EventKind, Hosted, Range, Sample, WindowRecord};
use crate::live_sessions::Values;
use crate::money::{is_month_kind, valued_kind, Company, PaidPeriod, Split, Valuer};

use super::book::{Book, Booked, Needs};
use super::ledger::{Cell, Notes};
pub use super::plans::FullWeek;
use super::{
    account_chosen, account_id, account_position, date_text, stored_account, stored_subscription,
    week_start, Ctx, Query, StatsError,
};

/// A price typed at most this many minutes before a plan change belongs to the
/// new plan's period (R7 of 1.3, documented rule): the owner enters the new
/// plan's price just before or together with the plan change, and a period of a
/// few minutes with the old plan at the new price would be noise.
pub(crate) const PRICE_BEFORE_PLAN_MIN: i64 = 15;

/// The Subscriptions page's answer for one range (R13 Subscriptions, S-1).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionsPage {
    pub weeks: Vec<DateTime<Utc>>,
    pub running_week: Option<DateTime<Utc>>,
    pub rows: Vec<SubscriptionRow>,
    /// Work with no known account (R6).
    pub unknown: Values,
    pub total: SubscriptionTotal,
    pub notes: Notes,
}

/// One subscription row on Subscriptions (R13 Subscriptions, S-1).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionRow {
    pub id: String,
    pub company: Company,
    pub plan: Option<String>,
    pub price_month: Option<f64>,
    /// e.g. `"Max 5x until 2 Dec"` when a plan changed inside the range.
    pub plan_note: Option<String>,
    pub money: Option<Split>,
    /// `None` when the company's work is not recorded (Google).
    pub api: Option<Values>,
    pub times_paid: Option<f64>,
    /// One entry per week in [`SubscriptionsPage::weeks`].
    pub grid: Vec<GridCell>,
    pub now: Option<RunningNow>,
    pub not_read_since: Option<DateTime<Utc>>,
    pub full_week: Option<FullWeek>,
    pub full_week_missing: Option<String>,
}

/// Live status of a subscription's currently running window.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningNow {
    pub used_percent: f64,
    pub resets_at: DateTime<Utc>,
}

/// One cell of the week-by-week grid (R13 Subscriptions, S-1).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GridCell {
    None,
    Month { ends: DateTime<Utc> },
    Cell(Cell),
}

/// The totals row of the Subscriptions page (S-1).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionTotal {
    pub price_month: f64,
    pub money: Split,
    pub api: Values,
    pub times_paid: Option<f64>,
}

/// The Subscriptions page's entry point, for the window command.
pub fn subscriptions_page<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    q: &Query,
) -> Result<SubscriptionsPage, StatsError> {
    let book = Book::load(ctx, q, Needs::default())?;
    subscriptions_from(&book)
}

struct SubSubject {
    account: AccountRef,
    id: String,
    company: Company,
    stored: bool,
}

fn compute_times_paid(api: &Values, money: Option<Split>, currency: Option<&str>) -> Option<f64> {
    let paid = money?.paid;
    if paid <= 0.0 || api.api_partial {
        return None;
    }
    if api.api_currency.as_deref() != currency {
        return None;
    }
    let api_amount = api.api?;
    Some(api_amount / paid)
}

fn plan_note_for<Tz: TimeZone + Copy>(
    periods: &[Period],
    range: &Range,
    zone: &Tz,
) -> Option<String> {
    let mut parts = Vec::new();
    for pair in periods.windows(2) {
        let (prev, next) = (&pair[0], &pair[1]);
        let Some(end) = prev.to else {
            continue;
        };
        if end < range.from || end >= range.to {
            continue;
        }
        if prev.plan == next.plan {
            continue;
        }
        if let Some(old_plan) = &prev.plan {
            parts.push(format!("{old_plan} until {}", date_text(end, zone)));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(", "))
    }
}

fn subscriptions_from<Tz: TimeZone + Copy>(
    book: &Book<Tz>,
) -> Result<SubscriptionsPage, StatsError> {
    let ctx = &book.ctx;
    let q = &book.query;
    let weeks = book.weeks.clone();
    let current_week = week_start(ctx.now, &ctx.zone);
    let running_week = weeks.contains(&current_week).then_some(current_week);
    let notes = book.notes();

    let all_periods = book.valuer.periods();
    let mut periods_by_account: BTreeMap<AccountRef, Vec<&PaidPeriod>> = BTreeMap::new();
    for period in &all_periods {
        periods_by_account
            .entry(period.account.clone())
            .or_default()
            .push(period);
    }

    // Bucket in-range token records by account (or `None` for unknown account)
    // before building subjects so an unstored/removed account with in-range
    // work is still represented in `rows` and `sum(rows.api) + unknown.api == total.api`.
    let mut records_by_account: BTreeMap<AccountRef, Vec<&Booked>> = BTreeMap::new();
    let mut unknown_records: Vec<&Booked> = Vec::new();
    for booked in &book.records {
        if !booked.in_range {
            continue;
        }
        match &booked.valued.account {
            Some(account) => records_by_account
                .entry(account.clone())
                .or_default()
                .push(booked),
            None => unknown_records.push(booked),
        }
    }

    // Build subjects: chosen stored accounts, chosen stored provider
    // subscriptions, plus any removed/unstored subscription that has a cell in
    // the ledger or in-range token records — ordered in chips' order.
    let ledger_sub_ids: BTreeSet<String> = book.ledger.subscriptions().into_iter().collect();
    let mut seen: BTreeSet<AccountRef> = BTreeSet::new();
    let mut subjects: Vec<SubSubject> = Vec::new();
    for account in ctx.accounts {
        let reference = AccountRef::of(account);
        if !account_chosen(ctx, q, Some(&reference)) {
            continue;
        }
        if seen.insert(reference.clone()) {
            subjects.push(SubSubject {
                account: reference,
                id: account.id.clone(),
                company: Company::Anthropic,
                stored: true,
            });
        }
    }
    for sub in ctx.provider_subscriptions {
        if !account_chosen(ctx, q, Some(&sub.account)) {
            continue;
        }
        if seen.insert(sub.account.clone()) {
            subjects.push(SubSubject {
                account: sub.account.clone(),
                id: sub.account.acc.clone(),
                company: Company::of_account(&sub.account),
                stored: true,
            });
        }
    }
    for account in periods_by_account.keys() {
        let id = account_id(ctx, account);
        if !ledger_sub_ids.contains(&id) {
            continue;
        }
        if seen.insert(account.clone()) {
            subjects.push(SubSubject {
                account: account.clone(),
                id,
                company: Company::of_account(account),
                stored: false,
            });
        }
    }
    for account in records_by_account.keys() {
        if seen.insert(account.clone()) {
            subjects.push(SubSubject {
                account: account.clone(),
                id: account_id(ctx, account),
                company: Company::of_account(account),
                stored: false,
            });
        }
    }
    subjects.sort_by(|a, b| {
        account_position(ctx, &a.id)
            .cmp(&account_position(ctx, &b.id))
            .then_with(|| a.id.cmp(&b.id))
    });

    // Stretches & periods for all subjects (`planNote` and current plan),
    // scanning history once.
    let histories = account_histories_from(HistoryReads {
        events: &book.events,
        samples: &book.samples,
        windows: &book.windows,
    });
    let mut sub_periods: BTreeMap<AccountRef, Vec<Period>> = BTreeMap::new();
    for subject in &subjects {
        if let Some(history) = histories.get(&subject.account) {
            sub_periods.insert(
                subject.account.clone(),
                periods_of(ctx, &subject.account, history, &book.valuer)?,
            );
        }
    }

    // Full-week estimates from `plans::full_weeks`.
    let full_weeks = super::plans::full_weeks(book);

    // Latest valued reading time per account, for `not_read_since`, restricted
    // to each company's own valued period kind (Ollama: monthly_credits;
    // others: WeeklyAll) to match the ledger and running_window.
    let mut last_read_by_account: BTreeMap<AccountRef, DateTime<Utc>> = BTreeMap::new();
    for hosted in &book.windows {
        let w = &hosted.record;
        let want_month = Company::of_account(&w.account) == Company::Ollama;
        if valued_kind(&w.account, &w.k, w.m.as_deref())
            .is_some_and(|k| is_month_kind(&k) == want_month)
        {
            last_read_by_account
                .entry(w.account.clone())
                .and_modify(|at| *at = (*at).max(w.last_sample))
                .or_insert(w.last_sample);
        }
    }
    for hosted in &book.samples {
        let s = &hosted.record;
        let want_month = Company::of_account(&s.account) == Company::Ollama;
        if s.l.iter().any(|l| {
            valued_kind(&s.account, &l.k, l.m.as_deref())
                .is_some_and(|k| is_month_kind(&k) == want_month)
        }) {
            last_read_by_account
                .entry(s.account.clone())
                .and_modify(|at| *at = (*at).max(s.t))
                .or_insert(s.t);
        }
    }

    let currency = ctx.settings.currency.as_deref();
    let mut rows = Vec::with_capacity(subjects.len());
    for subject in subjects {
        let own_claude_periods: &[Period] =
            sub_periods.get(&subject.account).map_or(&[], Vec::as_slice);
        let plan = own_claude_periods
            .iter()
            .rev()
            .find(|period| period.from <= book.range.to)
            .and_then(|period| period.plan.clone())
            .or_else(|| {
                stored_account(ctx, &subject.account)
                    .and_then(|a| a.plan.clone())
                    .or_else(|| {
                        stored_subscription(ctx, &subject.account).and_then(|s| s.plan.clone())
                    })
            })
            .or_else(|| {
                book.ledger
                    .cells
                    .iter()
                    .rev()
                    .find(|c| c.subscription == subject.id)
                    .and_then(|c| c.windows.last().and_then(|w| w.plan.clone()))
            });
        let price_month = book.valuer.price_at(&subject.account, book.range.to).ok();
        let plan_note = plan_note_for(own_claude_periods, &book.range, &ctx.zone);

        let has_priced_cell = book
            .ledger
            .cells
            .iter()
            .any(|c| c.subscription == subject.id && c.money.is_some());
        let money = has_priced_cell.then(|| book.ledger.of_subscription(&subject.id));

        let (api, times_paid) = if subject.company.work_recorded() {
            let recs = records_by_account
                .get(&subject.account)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let api_val = book.api_values(recs.iter().copied());
            let tp = compute_times_paid(&api_val, money, currency);
            (Some(api_val), tp)
        } else {
            (None, None)
        };

        let grid: Vec<GridCell> = weeks
            .iter()
            .map(|&week| {
                if let Some(cell) = book.ledger.cell(&subject.id, week) {
                    GridCell::Cell(cell.clone())
                } else if let Some(mw) = book
                    .ledger
                    .month_weeks
                    .iter()
                    .find(|mw| mw.subscription == subject.id && mw.week == week)
                {
                    GridCell::Month { ends: mw.ends }
                } else {
                    GridCell::None
                }
            })
            .collect();

        // Running window right now vs `not_read_since`.
        let is_month = subject.company == Company::Ollama;
        let running_window = periods_by_account
            .get(&subject.account)
            .into_iter()
            .flatten()
            .filter(|period| is_month_kind(&period.kind) == is_month)
            .flat_map(|period| period.windows.iter())
            .filter(|w| w.running && w.end > ctx.now)
            .max_by_key(|w| w.end);
        let (now, not_read_since) = match running_window {
            Some(w) => (
                Some(RunningNow {
                    used_percent: w.used,
                    resets_at: w.end,
                }),
                None,
            ),
            None => {
                let since = if subject.stored {
                    last_read_by_account.get(&subject.account).copied()
                } else {
                    None
                };
                (None, since)
            }
        };

        let (full_week, full_week_missing) = match full_weeks.get(&subject.account) {
            Some(Ok(fw)) => (Some(fw.clone()), None),
            Some(Err(reason)) => (None, Some(reason.clone())),
            None => (None, Some("subscription is no longer stored".to_string())),
        };

        rows.push(SubscriptionRow {
            id: subject.id,
            company: subject.company,
            plan,
            price_month,
            plan_note,
            money,
            api,
            times_paid,
            grid,
            now,
            not_read_since,
            full_week,
            full_week_missing,
        });
    }

    let unknown = book.api_values(unknown_records);
    let total_price_month = rows
        .iter()
        .filter_map(|row| row.price_month)
        .fold(0.0, |sum, p| sum + p);
    let total_money = book.ledger.total();
    let total_api = book.figures(None).api;
    let total_times_paid = compute_times_paid(&total_api, Some(total_money), currency);
    let total = SubscriptionTotal {
        price_month: total_price_month,
        money: total_money,
        api: total_api,
        times_paid: total_times_paid,
    };

    Ok(SubscriptionsPage {
        weeks,
        running_week,
        rows,
        unknown,
        total,
        notes,
    })
}

// ---------------------------------------------------------------------------
// Stretches and periods (for planNote and plan history)
// ---------------------------------------------------------------------------

/// One period of one account's subscription: from its `AccountAdded` (or its
/// first record) to its `AccountRemoved`, split at every plan change and at
/// every price change that changes the price (see [`split_at_changes`]).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Period {
    pub id: String,
    pub plan: Option<String>,
    /// The monthly price of the period, in the display currency: the price at
    /// [`Period::from`], or the first price set in it when the period starts
    /// with a price not known yet; `None` when the account has no price there.
    pub price: Option<f64>,
    pub from: DateTime<Utc>,
    /// `None` while the subscription runs.
    pub to: Option<DateTime<Utc>>,
}

/// The history reads the periods are built from, shared from [`Book`].
pub(crate) struct HistoryReads<'a> {
    pub events: &'a [Hosted<Event>],
    pub samples: &'a [Hosted<Sample>],
    pub windows: &'a [Hosted<WindowRecord>],
}

/// The periods of every chosen Claude account, from reads a caller already has.
#[cfg(test)]
pub(crate) fn periods_for_chosen_from<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    q: &Query,
    valuer: &Valuer,
    reads: HistoryReads<'_>,
) -> Result<BTreeMap<AccountRef, Vec<Period>>, StatsError> {
    let histories = account_histories_from(reads);
    let mut periods = BTreeMap::new();
    for account in ctx.accounts {
        let reference = AccountRef::of(account);
        if !account_chosen(ctx, q, Some(&reference)) {
            continue;
        }
        if let Some(history) = histories.get(&reference) {
            periods.insert(
                reference.clone(),
                periods_of(ctx, &reference, history, valuer)?,
            );
        }
    }
    Ok(periods)
}

/// Everything the history says about one account's existence and changes.
#[derive(Debug, Default)]
struct AccountHistory {
    first_record: Option<DateTime<Utc>>,
    added: Vec<DateTime<Utc>>,
    removed: Vec<DateTime<Utc>>,
    price_changes: Vec<DateTime<Utc>>,
    plan_changes: Vec<(DateTime<Utc>, Option<String>, Option<String>)>,
    latest_window: Option<(DateTime<Utc>, Option<String>)>,
}

impl AccountHistory {
    fn see(&mut self, at: DateTime<Utc>) {
        self.first_record = Some(self.first_record.map_or(at, |first| first.min(at)));
    }

    fn latest_window_plan(&self) -> Option<String> {
        self.latest_window
            .as_ref()
            .and_then(|(_, plan)| plan.clone())
    }
}

fn account_histories_from(reads: HistoryReads<'_>) -> BTreeMap<AccountRef, AccountHistory> {
    let mut histories: BTreeMap<AccountRef, AccountHistory> = BTreeMap::new();
    for hosted in reads.windows {
        let record = &hosted.record;
        let entry = histories.entry(record.account.clone()).or_default();
        entry.see(record.weekly_start());
        if entry
            .latest_window
            .as_ref()
            .is_none_or(|(end, _)| record.end > *end)
        {
            entry.latest_window = Some((record.end, record.plan.clone()));
        }
    }
    for hosted in reads.samples {
        histories
            .entry(hosted.record.account.clone())
            .or_default()
            .see(hosted.record.t);
    }
    for hosted in reads.events {
        let at = hosted.record.t;
        for account in hosted.record.kind.accounts() {
            let entry = histories.entry(account.clone()).or_default();
            entry.see(at);
            match &hosted.record.kind {
                EventKind::AccountAdded { .. } => entry.added.push(at),
                EventKind::AccountRemoved { .. } => entry.removed.push(at),
                EventKind::PlanChanged { from, to, .. } => {
                    entry.plan_changes.push((at, from.clone(), to.clone()));
                }
                EventKind::PriceChanged { .. } => entry.price_changes.push(at),
                _ => {}
            }
        }
    }
    for history in histories.values_mut() {
        history.added.sort_unstable();
        history.added.dedup();
        history.removed.sort_unstable();
        history.removed.dedup();
        history.price_changes.sort_unstable();
        history.price_changes.dedup();
        history.plan_changes.sort_by_key(|(at, _, _)| *at);
    }
    histories
}

fn periods_of<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    reference: &AccountRef,
    history: &AccountHistory,
    valuer: &Valuer,
) -> Result<Vec<Period>, StatsError> {
    let id = account_id(ctx, reference);
    let mut periods = Vec::new();
    for (start, end) in segments(history) {
        if start >= end.unwrap_or(DateTime::<Utc>::MAX_UTC) {
            continue;
        }
        let mut stretch: Vec<Period> = Vec::new();
        for part in split_at_changes(history, start, end) {
            let period = Period {
                id: id.clone(),
                plan: plan_at(ctx, reference, part.from, history),
                price: valuer.price_at(reference, part.price_at).ok(),
                from: part.from,
                to: part.to,
            };
            match stretch.last_mut() {
                Some(last)
                    if last.to == Some(period.from)
                        && last.plan == period.plan
                        && last.price == period.price =>
                {
                    last.to = period.to;
                }
                _ => stretch.push(period),
            }
        }
        periods.extend(stretch);
    }
    periods.sort_by_key(|period| period.from);
    Ok(periods)
}

fn segments(history: &AccountHistory) -> Vec<(DateTime<Utc>, Option<DateTime<Utc>>)> {
    if history.added.is_empty() {
        let Some(start) = history.first_record else {
            return Vec::new();
        };
        let end = history
            .removed
            .iter()
            .copied()
            .find(|removed| *removed > start);
        return vec![(start, end)];
    }

    let mut segments = Vec::new();
    for (index, start) in history.added.iter().enumerate() {
        let next_added = history.added.get(index + 1).copied();
        let next_removed = history
            .removed
            .iter()
            .copied()
            .find(|removed| removed > start);
        let end = match (next_added, next_removed) {
            (Some(added), Some(removed)) => Some(added.min(removed)),
            (Some(added), None) => Some(added),
            (None, Some(removed)) => Some(removed),
            (None, None) => None,
        };
        segments.push((*start, end));
    }
    segments
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Part {
    from: DateTime<Utc>,
    to: Option<DateTime<Utc>>,
    price_at: DateTime<Utc>,
}

fn split_at_changes(
    history: &AccountHistory,
    start: DateTime<Utc>,
    end: Option<DateTime<Utc>>,
) -> Vec<Part> {
    let inside = |at: DateTime<Utc>, from: DateTime<Utc>, to: Option<DateTime<Utc>>| {
        at > from && to.is_none_or(|to| at < to)
    };
    let mut plan_starts: Vec<(DateTime<Utc>, bool)> = vec![(start, false)];
    plan_starts.extend(
        history
            .plan_changes
            .iter()
            .map(|(at, _, _)| (*at, true))
            .filter(|(at, _)| inside(*at, start, end)),
    );
    plan_starts.sort_by_key(|(at, _)| *at);
    plan_starts.dedup_by_key(|(at, _)| *at);

    let carried: Vec<Option<DateTime<Utc>>> = plan_starts
        .iter()
        .enumerate()
        .map(|(index, (plan_from, is_plan_change))| {
            if index == 0 || !is_plan_change {
                return None;
            }
            let previous = plan_starts[index - 1].0;
            history
                .price_changes
                .iter()
                .copied()
                .filter(|at| {
                    *at > previous
                        && *at < *plan_from
                        && *plan_from - *at <= Duration::minutes(PRICE_BEFORE_PLAN_MIN)
                })
                .max()
        })
        .collect();

    let mut parts = Vec::new();
    for (index, plan_from) in plan_starts.iter().copied().enumerate() {
        let plan_from = plan_from.0;
        let plan_to = plan_starts.get(index + 1).map(|(at, _)| *at).or(end);
        let next_carried = carried.get(index + 1).copied().flatten();
        let prices: Vec<DateTime<Utc>> = history
            .price_changes
            .iter()
            .copied()
            .filter(|at| inside(*at, plan_from, plan_to))
            .filter(|at| Some(*at) != next_carried)
            .collect();
        let mut from = plan_from;
        let mut price_at = carried[index].unwrap_or(plan_from);
        if carried[index].is_none() && !history.price_changes.contains(&plan_from) {
            if let Some(first) = prices.first() {
                price_at = *first;
            }
        }
        for cut in &prices {
            parts.push(Part {
                from,
                to: Some(*cut),
                price_at,
            });
            from = *cut;
            price_at = *cut;
        }
        let price_at = match next_carried {
            Some(carried_at) if prices.last().is_none_or(|last| *last < carried_at) => {
                carried_at - Duration::nanoseconds(1)
            }
            _ => price_at,
        };
        parts.push(Part {
            from,
            to: plan_to,
            price_at,
        });
    }
    parts
}

fn plan_at<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    reference: &AccountRef,
    at: DateTime<Utc>,
    history: &AccountHistory,
) -> Option<String> {
    if let Some(first) = history.plan_changes.first() {
        let after = history
            .plan_changes
            .partition_point(|(changed, _, _)| *changed <= at);
        return if after == 0 {
            first.1.clone()
        } else {
            history.plan_changes[after - 1].2.clone()
        };
    }
    match super::stored_account(ctx, reference) {
        Some(account) => account.plan.clone(),
        None => super::stored_subscription(ctx, reference)
            .and_then(|sub| sub.plan.clone())
            .or_else(|| history.latest_window_plan()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::api::LimitKind;
    use crate::history::{EventKind, LimitSample, Sample, Source, TokenRecord, WindowRecord};
    use crate::project::ProjectKey;
    use crate::stats::overview::overview;
    use crate::stats::tests::{all, google_ref, provider_subscription, tiny, utc};
    use crate::stats::RangeKey;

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
        plan: &str,
    ) -> WindowRecord {
        WindowRecord {
            account: account.clone(),
            k: LimitKind::WeeklyAll,
            m: None,
            start: Some(utc(start)),
            end: utc(end),
            final_percent,
            lost: Some((100.0 - final_percent).max(0.0)),
            last_sample: utc(end) - Duration::minutes(5),
            plan: Some(plan.to_string()),
            uncertain: false,
            reset: false,
            from: None,
        }
    }

    #[test]
    fn a_price_typed_just_before_a_plan_change_belongs_to_the_new_plan() {
        let tiny = tiny();
        tiny.history
            .append_many(&[
                Event {
                    t: utc("2026-11-02T06:33:00Z"),
                    kind: EventKind::AccountAdded {
                        account: tiny.lb_ref(),
                        plan: None,
                    },
                },
                Event {
                    t: utc("2026-11-02T06:36:00Z"),
                    kind: EventKind::PriceChanged {
                        account: tiny.lb_ref(),
                        amount: Some(20.0),
                        currency: Some("EUR".to_string()),
                    },
                },
                Event {
                    t: utc("2026-11-09T05:34:00Z"),
                    kind: EventKind::PriceChanged {
                        account: tiny.lb_ref(),
                        amount: Some(100.0),
                        currency: Some("EUR".to_string()),
                    },
                },
                Event {
                    t: utc("2026-11-09T05:39:00Z"),
                    kind: EventKind::PlanChanged {
                        account: tiny.lb_ref(),
                        from: Some("Pro".to_string()),
                        to: Some("Max".to_string()),
                    },
                },
            ])
            .unwrap();
        let ctx_tiny = tiny.ctx();
        let book = Book::load(&ctx_tiny, &all(), Needs::default()).unwrap();
        let periods = periods_for_chosen_from(
            &ctx_tiny,
            &all(),
            &book.valuer,
            HistoryReads {
                events: &book.events,
                samples: &book.samples,
                windows: &book.windows,
            },
        )
        .unwrap();
        let lb = periods.get(&tiny.lb_ref()).expect("LB's periods");
        assert_eq!(lb.len(), 2, "{lb:?}");
        assert_eq!(lb[0].plan.as_deref(), Some("Pro"));
        assert_eq!(lb[0].from, utc("2026-11-02T06:33:00Z"));
        assert_eq!(lb[0].to, Some(utc("2026-11-09T05:39:00Z")));
        assert_eq!(lb[0].price, Some(20.0));
        assert_eq!(lb[1].plan.as_deref(), Some("Max"));
        assert_eq!(lb[1].from, utc("2026-11-09T05:39:00Z"));
        assert_eq!(lb[1].price, Some(100.0));
    }

    #[test]
    fn the_subscription_rows_add_up_to_the_overview_total() {
        let mut tiny = tiny();
        let oa = oa_ref();
        let ol = ol_ref();
        let go = google_ref();
        tiny.provider_subscriptions
            .push(provider_subscription(&oa, "OA", Some(20.0)));
        tiny.provider_subscriptions
            .push(provider_subscription(&ol, "OL", Some(20.0)));
        // Unpriced subscription in the same history (must not break sums).
        tiny.provider_subscriptions
            .push(provider_subscription(&go, "GO", None));
        tiny.history
            .append(&Event {
                t: utc("2026-11-10T09:00:00Z"),
                kind: EventKind::PlanChanged {
                    account: tiny.ac_ref(),
                    from: Some("Team Premium".to_string()),
                    to: Some("Max 5x".to_string()),
                },
            })
            .unwrap();
        tiny.history
            .append_many(&[
                weekly(
                    &oa,
                    "2026-11-02T06:00:00Z",
                    "2026-11-09T06:00:00Z",
                    45.0,
                    "Plus",
                ),
                weekly(
                    &go,
                    "2026-11-02T06:00:00Z",
                    "2026-11-09T06:00:00Z",
                    30.0,
                    "AI Pro",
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
            ])
            .unwrap();
        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let ov = overview(&tiny.ctx(), &q).unwrap();
        let sub = subscriptions_page(&tiny.ctx(), &q).unwrap();

        let mut sum = Split::default();
        for row in &sub.rows {
            if let Some(m) = row.money {
                assert!(
                    close(m.paid, m.used + m.expired + m.open + m.not_read),
                    "row {} paid != used + expired + open + not_read: {m:?}",
                    row.id
                );
                sum += m;
            }
        }
        let go_row = sub.rows.iter().find(|r| r.id == go.acc).unwrap();
        assert_eq!(go_row.money, None);
        assert_eq!(go_row.price_month, None);

        assert!(close(sum.paid, ov.total.money.paid));
        assert!(close(sum.used, ov.total.money.used));
        assert!(close(sum.expired, ov.total.money.expired));
        assert!(close(sum.open, ov.total.money.open));
        assert!(close(sum.not_read, ov.total.money.not_read));
        assert!(close(sum.extra, ov.total.money.extra));
        assert!(close(sub.total.money.paid, ov.total.money.paid));
        assert!(close(sub.total.money.used, ov.total.money.used));
        assert!(close(sub.total.money.expired, ov.total.money.expired));
        assert!(close(sub.total.money.open, ov.total.money.open));
        assert!(close(sub.total.money.not_read, ov.total.money.not_read));
        assert!(close(sub.total.money.extra, ov.total.money.extra));
        assert_eq!(sub.total.api, ov.total.api);
    }

    #[test]
    fn a_rows_grid_has_one_entry_per_week() {
        let mut tiny = tiny();
        let ol = ol_ref();
        tiny.provider_subscriptions
            .push(provider_subscription(&ol, "OL", Some(20.0)));
        tiny.history
            .append(&WindowRecord {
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
            })
            .unwrap();
        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let page = subscriptions_page(&tiny.ctx(), &q).unwrap();
        assert_eq!(page.weeks.len(), 5);
        for row in &page.rows {
            assert_eq!(row.grid.len(), page.weeks.len());
        }
        let lb = page.rows.iter().find(|r| r.id == tiny.lb().id).unwrap();
        assert_eq!(lb.grid[0], GridCell::None);
        assert_eq!(lb.grid[1], GridCell::None);
        assert!(matches!(lb.grid[2], GridCell::Cell(_)));

        let ol_row = page.rows.iter().find(|r| r.id == ol.acc).unwrap();
        assert!(matches!(ol_row.grid[0], GridCell::Month { .. }));
        assert!(matches!(ol_row.grid[1], GridCell::Month { .. }));
        assert!(matches!(ol_row.grid[2], GridCell::Month { .. }));
        assert!(matches!(ol_row.grid[3], GridCell::Cell(_)));
        assert_eq!(ol_row.grid[4], GridCell::None);
    }

    #[test]
    fn times_paid_is_api_value_over_paid() {
        let mut tiny = tiny();
        let go = google_ref();
        tiny.provider_subscriptions
            .push(provider_subscription(&go, "GO", Some(20.0)));
        tiny.history
            .append(&WindowRecord {
                account: go.clone(),
                k: LimitKind::WeeklyScoped,
                m: Some(crate::providers::google::GEMINI.to_string()),
                start: Some(utc("2026-11-02T06:00:00Z")),
                end: utc("2026-11-09T06:00:00Z"),
                final_percent: 50.0,
                lost: Some(50.0),
                last_sample: utc("2026-11-09T05:55:00Z"),
                plan: Some("AI Pro".to_string()),
                uncertain: false,
                reset: false,
                from: None,
            })
            .unwrap();
        tiny.accounts[1].price = None;
        tiny.accounts[1].price_currency = None;

        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let page = subscriptions_page(&tiny.ctx(), &q).unwrap();

        let lb = page.rows.iter().find(|r| r.id == tiny.lb().id).unwrap();
        let lb_paid = lb.money.expect("LB paid").paid;
        let lb_api = lb.api.as_ref().expect("LB api").api.expect("LB api num");
        let lb_times = lb.times_paid.expect("LB times_paid");
        assert!(close(lb_times, lb_api / lb_paid));

        let ac = page.rows.iter().find(|r| r.id == tiny.ac().id).unwrap();
        assert_eq!(ac.money, None);
        assert_eq!(ac.times_paid, None);

        let go_row = page.rows.iter().find(|r| r.id == go.acc).unwrap();
        assert_eq!(go_row.api.as_ref().and_then(|v| v.api), Some(0.0));
        assert_eq!(go_row.times_paid, Some(0.0));
    }

    #[test]
    fn work_without_a_known_account_is_its_own_figure() {
        let tiny = tiny();
        tiny.history
            .append(&TokenRecord {
                t: utc("2026-10-28T10:00:00Z"),
                minutes: 5,
                session: "orphan-session".to_string(),
                project: ProjectKey::Repo("github.com/sam/atlas".to_string()),
                cwd: "/home/sam/projects/atlas".to_string(),
                model: "claude-opus-5-5".to_string(),
                input: 0,
                out: 100_000,
                cw: 0,
                cr: 0,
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
        let page = subscriptions_page(&tiny.ctx(), &q).unwrap();
        let unknown_api = page.unknown.api.expect("unknown work has API value");
        assert!(unknown_api > 0.0, "unknown_api = {unknown_api}");
        let rows_api: f64 = page
            .rows
            .iter()
            .filter_map(|r| r.api.as_ref().and_then(|v| v.api))
            .sum();
        assert!(close(
            rows_api + unknown_api,
            page.total.api.api.expect("total api")
        ));
    }

    #[test]
    fn a_subscription_not_read_now_says_since_when() {
        let mut tiny = tiny();
        let oa = oa_ref();
        tiny.provider_subscriptions
            .push(provider_subscription(&oa, "OA", Some(20.0)));
        tiny.history
            .append(&weekly(
                &oa,
                "2026-11-02T06:00:00Z",
                "2026-11-09T06:00:00Z",
                45.0,
                "Plus",
            ))
            .unwrap();
        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let page = subscriptions_page(&tiny.ctx(), &q).unwrap();
        let oa_row = page.rows.iter().find(|r| r.id == oa.acc).unwrap();
        assert_eq!(oa_row.now, None);
        assert_eq!(oa_row.not_read_since, Some(utc("2026-11-09T05:55:00Z")));

        let lb_row = page.rows.iter().find(|r| r.id == tiny.lb().id).unwrap();
        assert!(lb_row.now.is_some());
        assert_eq!(lb_row.not_read_since, None);
    }

    #[test]
    fn the_full_week_line_names_tokens_of_all_kinds_and_its_hours() {
        let mut tiny = tiny();
        // Give AC a plan with a capacity prior ("Pro") but no measured pairs:
        // it must report `full_week_missing`, never a prior-only estimate with 0 h.
        tiny.accounts[1].plan = Some("Pro".to_string());
        let oa = oa_ref();
        tiny.provider_subscriptions
            .push(provider_subscription(&oa, "OA", Some(20.0)));
        tiny.history
            .append(&crate::history::TokenRecord {
                t: utc("2026-11-03T11:00:00Z"),
                minutes: 60,
                session: "s1".to_string(),
                cwd: "/home/sam/projects/atlas/engine".to_string(),
                project: crate::project::ProjectKey::Repo("github.com/sam/atlas".to_string()),
                model: "claude-opus-5-5".to_string(),
                input: 0,
                out: 4_000_000,
                cw: 0,
                cr: 10_000_000,
                answers: 1,
                agent_answers: 0,
                company: None,
            })
            .unwrap();
        tiny.history
            .append_many(&[
                Sample {
                    t: utc("2026-11-03T08:50:00Z"),
                    account: tiny.lb_ref(),
                    src: Source::Poll,
                    l: vec![LimitSample {
                        k: LimitKind::WeeklyAll,
                        m: None,
                        p: 10.0,
                        r: Some(utc("2026-11-09T17:00:00Z")),
                        b: false,
                    }],
                },
                Sample {
                    t: utc("2026-11-03T12:10:00Z"),
                    account: tiny.lb_ref(),
                    src: Source::Poll,
                    l: vec![LimitSample {
                        k: LimitKind::WeeklyAll,
                        m: None,
                        p: 20.0,
                        r: Some(utc("2026-11-09T17:00:00Z")),
                        b: false,
                    }],
                },
            ])
            .unwrap();
        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let page = subscriptions_page(&tiny.ctx(), &q).unwrap();

        let lb = page.rows.iter().find(|r| r.id == tiny.lb().id).unwrap();
        let fw = lb
            .full_week
            .as_ref()
            .expect("LB has a measured full-week estimate");
        // Cache reads (10M) are included alongside output tokens, so full-week
        // tokens exceed an output-only extrapolation (100% / 10% * 6M = 60M).
        assert!(
            fw.tokens > 100_000_000,
            "expected cache reads in full_week.tokens, got {}",
            fw.tokens
        );
        assert!(fw.basis_hours > 0.0, "basis_hours > 0");
        assert_eq!(lb.full_week_missing, None);

        let ac = page.rows.iter().find(|r| r.id == tiny.ac().id).unwrap();
        assert_eq!(ac.full_week, None);
        assert!(
            ac.full_week_missing.is_some(),
            "unmeasured Claude account with plan prior must report full_week_missing"
        );

        let oa_row = page.rows.iter().find(|r| r.id == oa.acc).unwrap();
        assert_eq!(oa_row.full_week, None);
        assert!(oa_row.full_week_missing.is_some());
    }

    #[test]
    fn a_plan_change_in_the_range_is_named_in_the_plan_note() {
        let tiny = tiny();
        tiny.history
            .append(&Event {
                t: utc("2026-11-10T09:00:00Z"),
                kind: EventKind::PlanChanged {
                    account: tiny.ac_ref(),
                    from: Some("Max 5x".to_string()),
                    to: Some("Max 20x".to_string()),
                },
            })
            .unwrap();
        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let page = subscriptions_page(&tiny.ctx(), &q).unwrap();
        let ac = page.rows.iter().find(|r| r.id == tiny.ac().id).unwrap();
        assert_eq!(ac.plan.as_deref(), Some("Max 20x"));
        assert_eq!(ac.plan_note.as_deref(), Some("Max 5x until 10 Nov"));
    }

    #[test]
    fn a_partial_or_other_currency_api_value_gives_no_times_paid() {
        let mut tiny = tiny();
        // Drop FX rates so API values stay in USD while Paid is in EUR:
        // currency mismatch must return times_paid = None on both row and total.
        tiny.fx.points.clear();
        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let page = subscriptions_page(&tiny.ctx(), &q).unwrap();
        let lb = page.rows.iter().find(|r| r.id == tiny.lb().id).unwrap();
        assert_eq!(
            lb.api.as_ref().and_then(|v| v.api_currency.as_deref()),
            Some("USD")
        );
        assert_eq!(lb.times_paid, None);
        assert_eq!(page.total.times_paid, None);

        // Partial API value in the same currency must also return times_paid = None.
        let partial_api = Values {
            api: Some(120.0),
            api_currency: Some("EUR".to_string()),
            api_missing: Some("dollar rate missing for a day".to_string()),
            api_partial: true,
            subscription: None,
            currency: Some("EUR".to_string()),
            subscription_missing: None,
            subscription_partial: false,
        };
        let split = Split {
            paid: 40.0,
            used: 40.0,
            ..Split::default()
        };
        assert_eq!(
            compute_times_paid(&partial_api, Some(split), Some("EUR")),
            None
        );
    }
}
