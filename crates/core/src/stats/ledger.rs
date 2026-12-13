//! The statistics ledger (R2, R3, R4): turns the valuer's paid periods into
//! calendar-week cells for a range, fills the weeks and months without a
//! reading, and records which subscriptions lack a price or were never read.
//! Nothing here reads the history.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Months, TimeZone, Utc};
use serde::Serialize;

use crate::history::AccountRef;
use crate::money::{
    is_month_kind, split, week_price, Company, PaidPeriod, PeriodWindow, Split, Use, Valuer,
};

use super::{
    account_chosen, account_id, account_position, next_week_start, week_start, Ctx, Query,
    StatsError,
};

/// Hours from Monday 00:00 local to the middle of a calendar week (R4).
const WEEK_MIDDLE_HOURS: i64 = 84;

/// Whether a cell covers one calendar week or one calendar month (Ollama).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CellSpan {
    Week,
    Month,
}

/// The state of one cell (R2, R3, R4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CellState {
    Finished,
    Running,
    NotRead,
}

/// One limit window inside a cell (R2).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CellWindow {
    pub end: DateTime<Utc>,
    pub used: f64,
    pub running: bool,
    pub reset: bool,
    pub plan: Option<String>,
}

/// One subscription in one calendar week of the range (R2, R3, R4).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Cell {
    pub subscription: String,
    pub week: DateTime<Utc>,
    pub span: CellSpan,
    pub state: CellState,
    /// Percent of the limit used, at most 100; `None` for `NotRead`.
    pub used_percent: Option<f64>,
    /// Percent used above 100 (outside Paid).
    pub extra_percent: f64,
    pub money: Option<Split>,
    pub money_missing: Option<String>,
    pub price_month: Option<f64>,
    pub windows: Vec<CellWindow>,
    pub uncertain: bool,
}

/// A week that a monthly limit covers without ending in it (R2, R13).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonthWeek {
    pub subscription: String,
    pub week: DateTime<Utc>,
    pub ends: DateTime<Utc>,
}

/// A model with records in the range that has no API price (R6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnpricedModel {
    pub model: String,
    pub tokens: u64,
}

/// Shared notes block shown under the tabs on every statistics page (R4, R6, R12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Notes {
    pub currency: String,
    pub without_price: Vec<String>,
    pub never_read: Vec<String>,
    pub unpriced_models: Vec<UnpricedModel>,
}

/// Every cell of the range, by calendar week then the chips' order (R2–R4).
#[derive(Debug, Clone, PartialEq)]
pub struct Ledger {
    pub cells: Vec<Cell>,
    pub month_weeks: Vec<MonthWeek>,
    pub without_price: Vec<String>,
    pub never_read: Vec<String>,
    subscriptions: Vec<String>,
}

struct Subject {
    account: AccountRef,
    id: String,
    stored: bool,
}

impl Ledger {
    /// Build the ledger for `weeks` from `valuer`'s all-time paid periods.
    pub(crate) fn build<Tz: TimeZone + Copy>(
        ctx: &Ctx<Tz>,
        q: &Query,
        weeks: &[DateTime<Utc>],
        valuer: &Valuer,
    ) -> Result<Ledger, StatsError> {
        let all_periods = valuer.periods();

        let mut periods_by_account: BTreeMap<AccountRef, Vec<&PaidPeriod>> = BTreeMap::new();
        for period in &all_periods {
            periods_by_account
                .entry(period.account.clone())
                .or_default()
                .push(period);
        }

        // Gather every stored subscription (Claude accounts then provider
        // subscriptions) plus any removed subscription that has a paid period.
        let mut seen_accounts: BTreeSet<AccountRef> = BTreeSet::new();
        let mut subjects: Vec<Subject> = Vec::new();
        for account in ctx.accounts {
            let reference = AccountRef::of(account);
            if seen_accounts.insert(reference.clone()) {
                subjects.push(Subject {
                    account: reference,
                    id: account.id.clone(),
                    stored: true,
                });
            }
        }
        for subscription in ctx.provider_subscriptions {
            if seen_accounts.insert(subscription.account.clone()) {
                subjects.push(Subject {
                    account: subscription.account.clone(),
                    id: subscription.account.acc.clone(),
                    stored: true,
                });
            }
        }
        for account in periods_by_account.keys() {
            if seen_accounts.insert(account.clone()) {
                subjects.push(Subject {
                    account: account.clone(),
                    id: account_id(ctx, account),
                    stored: false,
                });
            }
        }
        subjects.sort_by(|a, b| {
            account_position(ctx, &a.id)
                .cmp(&account_position(ctx, &b.id))
                .then_with(|| a.id.cmp(&b.id))
        });

        let week_set: BTreeSet<DateTime<Utc>> = weeks.iter().copied().collect();
        let current_week = week_start(ctx.now, &ctx.zone);

        let mut cells: Vec<Cell> = Vec::new();
        let mut month_weeks: Vec<MonthWeek> = Vec::new();
        let mut without_price_ids: BTreeSet<String> = BTreeSet::new();
        let mut never_read: Vec<String> = Vec::new();

        for subject in subjects {
            if !account_chosen(ctx, q, Some(&subject.account)) {
                continue;
            }
            let is_month = Company::of_account(&subject.account) == Company::Ollama;
            let own_periods: Vec<&PaidPeriod> = periods_by_account
                .get(&subject.account)
                .into_iter()
                .flatten()
                .copied()
                .filter(|period| is_month_kind(&period.kind) == is_month)
                .collect();

            if own_periods.is_empty() {
                if subject.stored && valuer.price_at(&subject.account, ctx.now).is_ok() {
                    never_read.push(subject.id);
                }
                continue;
            }

            if is_month {
                build_month_subject(
                    ctx,
                    &subject,
                    &own_periods,
                    weeks,
                    &week_set,
                    valuer,
                    &mut cells,
                    &mut month_weeks,
                    &mut without_price_ids,
                )?;
            } else {
                build_week_subject(
                    ctx,
                    &subject,
                    &own_periods,
                    weeks,
                    current_week,
                    valuer,
                    &mut cells,
                    &mut without_price_ids,
                )?;
            }
        }

        cells.sort_by(|a, b| {
            a.week
                .cmp(&b.week)
                .then_with(|| {
                    account_position(ctx, &a.subscription)
                        .cmp(&account_position(ctx, &b.subscription))
                })
                .then_with(|| a.subscription.cmp(&b.subscription))
        });
        month_weeks.sort_by(|a, b| {
            a.week
                .cmp(&b.week)
                .then_with(|| {
                    account_position(ctx, &a.subscription)
                        .cmp(&account_position(ctx, &b.subscription))
                })
                .then_with(|| a.subscription.cmp(&b.subscription))
        });

        let mut sub_set: BTreeSet<&str> = BTreeSet::new();
        for cell in &cells {
            sub_set.insert(cell.subscription.as_str());
        }
        let mut subscriptions: Vec<String> = sub_set.into_iter().map(str::to_string).collect();
        subscriptions.sort_by(|a, b| {
            account_position(ctx, a)
                .cmp(&account_position(ctx, b))
                .then_with(|| a.cmp(b))
        });

        let mut without_price: Vec<String> = without_price_ids.into_iter().collect();
        without_price.sort_by(|a, b| {
            account_position(ctx, a)
                .cmp(&account_position(ctx, b))
                .then_with(|| a.cmp(b))
        });

        Ok(Ledger {
            cells,
            month_weeks,
            without_price,
            never_read,
            subscriptions,
        })
    }

    pub fn total(&self) -> Split {
        let mut sum = Split::default();
        for cell in &self.cells {
            if let Some(money) = cell.money {
                sum += money;
            }
        }
        sum
    }

    pub fn of_week(&self, week: DateTime<Utc>) -> Split {
        let mut sum = Split::default();
        for cell in &self.cells {
            if cell.week == week {
                if let Some(money) = cell.money {
                    sum += money;
                }
            }
        }
        sum
    }

    pub fn of_subscription(&self, id: &str) -> Split {
        let mut sum = Split::default();
        for cell in &self.cells {
            if cell.subscription == id {
                if let Some(money) = cell.money {
                    sum += money;
                }
            }
        }
        sum
    }

    pub fn cell(&self, id: &str, week: DateTime<Utc>) -> Option<&Cell> {
        self.cells
            .iter()
            .find(|cell| cell.subscription == id && cell.week == week)
    }

    /// Subscriptions with at least one cell in the ledger, in the chips' order.
    pub fn subscriptions(&self) -> Vec<String> {
        self.subscriptions.clone()
    }
}

#[allow(clippy::too_many_arguments)]
fn build_week_subject<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    subject: &Subject,
    periods: &[&PaidPeriod],
    weeks: &[DateTime<Utc>],
    current_week: DateTime<Utc>,
    valuer: &Valuer,
    cells: &mut Vec<Cell>,
    without_price: &mut BTreeSet<String>,
) -> Result<(), StatsError> {
    let Some(first_week) = periods.iter().map(|p| p.week).min() else {
        return Ok(());
    };
    let Some(last_period_week) = periods.iter().map(|p| p.week).max() else {
        return Ok(());
    };
    let upper_week = if subject.stored {
        current_week
    } else {
        last_period_week
    };

    let by_week: BTreeMap<DateTime<Utc>, &PaidPeriod> =
        periods.iter().map(|p| (p.week, *p)).collect();

    for &week in weeks {
        if let Some(period) = by_week.get(&week) {
            let cell = period_cell(ctx, &subject.id, period, CellSpan::Week, valuer)?;
            if cell.money.is_none() {
                without_price.insert(subject.id.clone());
            }
            cells.push(cell);
        } else if week >= first_week && week <= upper_week {
            let middle = week + Duration::hours(WEEK_MIDDLE_HOURS);
            let cell = not_read_cell(
                &subject.id,
                &subject.account,
                week,
                middle,
                CellSpan::Week,
                valuer,
            )?;
            if cell.money.is_none() {
                without_price.insert(subject.id.clone());
            }
            cells.push(cell);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_month_subject<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    subject: &Subject,
    periods: &[&PaidPeriod],
    weeks: &[DateTime<Utc>],
    week_set: &BTreeSet<DateTime<Utc>>,
    valuer: &Valuer,
    cells: &mut Vec<Cell>,
    month_weeks: &mut Vec<MonthWeek>,
    without_price: &mut BTreeSet<String>,
) -> Result<(), StatsError> {
    let by_week: BTreeMap<DateTime<Utc>, &PaidPeriod> =
        periods.iter().map(|p| (p.week, *p)).collect();

    let mut cell_weeks: BTreeSet<DateTime<Utc>> = BTreeSet::new();
    for &week in weeks {
        if let Some(period) = by_week.get(&week) {
            let cell = period_cell(ctx, &subject.id, period, CellSpan::Month, valuer)?;
            if cell.money.is_none() {
                without_price.insert(subject.id.clone());
            }
            cells.push(cell);
            cell_weeks.insert(week);
        }
    }

    // Collect every month window across all time, oldest end first, to find
    // unread months between two windows and after the last finished one (R4).
    let mut windows: Vec<&PeriodWindow> = periods
        .iter()
        .flat_map(|period| period.windows.iter())
        .collect();
    windows.sort_by(|a, b| a.end.cmp(&b.end).then_with(|| a.start.cmp(&b.start)));

    let mut not_read_months: Vec<(DateTime<Utc>, DateTime<Utc>)> = Vec::new();
    for pair in windows.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let mut k: u32 = 1;
        while let Some(check) = a.end.checked_add_months(Months::new(k + 1)) {
            if check > b.end {
                break;
            }
            let Some(start_k) = a.end.checked_add_months(Months::new(k - 1)) else {
                break;
            };
            let Some(end_k) = a.end.checked_add_months(Months::new(k)) else {
                break;
            };
            not_read_months.push((start_k, end_k));
            k += 1;
        }
    }
    if let Some(last) = windows.last() {
        let last_running = last.running && last.end > ctx.now;
        if subject.stored && !last_running {
            let mut k: u32 = 1;
            while let Some(end_k) = last.end.checked_add_months(Months::new(k)) {
                if end_k > ctx.now {
                    break;
                }
                let Some(start_k) = last.end.checked_add_months(Months::new(k - 1)) else {
                    break;
                };
                not_read_months.push((start_k, end_k));
                k += 1;
            }
        }
    }

    for &(start_k, end_k) in &not_read_months {
        let week = week_start(end_k, &ctx.zone);
        if week_set.contains(&week) && !cell_weeks.contains(&week) {
            let middle = start_k + (end_k - start_k) / 2;
            let cell = not_read_cell(
                &subject.id,
                &subject.account,
                week,
                middle,
                CellSpan::Month,
                valuer,
            )?;
            if cell.money.is_none() {
                without_price.insert(subject.id.clone());
            }
            cells.push(cell);
            cell_weeks.insert(week);
        }
    }

    // Weeks covered by a monthly limit without ending in them (`MonthWeek`).
    let mut month_spans: Vec<(DateTime<Utc>, DateTime<Utc>)> =
        windows.iter().map(|w| (w.start, w.end)).collect();
    month_spans.extend(not_read_months);
    month_spans.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

    for &week in weeks {
        if cell_weeks.contains(&week) {
            continue;
        }
        let next = next_week_start(week, &ctx.zone);
        if let Some(&(_, ends)) = month_spans
            .iter()
            .find(|&&(start, end)| start < next && end > week && week_start(end, &ctx.zone) != week)
        {
            month_weeks.push(MonthWeek {
                subscription: subject.id.clone(),
                week,
                ends,
            });
        }
    }

    Ok(())
}

fn period_cell<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    id: &str,
    period: &PaidPeriod,
    span: CellSpan,
    valuer: &Valuer,
) -> Result<Cell, StatsError> {
    let running = period.running && period.windows.last().is_some_and(|w| w.end > ctx.now);
    let state = if running {
        CellState::Running
    } else {
        CellState::Finished
    };
    let last_midpoint = period
        .windows
        .last()
        .map(|last| last.start + (last.end - last.start) / 2)
        .unwrap_or(period.week);
    let (money, money_missing, price_month) = match valuer.price_at(&period.account, last_midpoint)
    {
        Ok(monthly) => {
            let period_price = match span {
                CellSpan::Week => week_price(monthly),
                CellSpan::Month => monthly,
            };
            let use_kind = if running {
                Use::Running(period.used)
            } else {
                Use::Finished(period.used)
            };
            (Some(split(period_price, use_kind)?), None, Some(monthly))
        }
        Err(missing) => (None, Some(missing.to_string()), None),
    };
    let windows = period
        .windows
        .iter()
        .map(|w| CellWindow {
            end: w.end,
            used: w.used,
            running: w.running && w.end > ctx.now,
            reset: w.reset,
            plan: w.plan.clone(),
        })
        .collect();
    Ok(Cell {
        subscription: id.to_string(),
        week: period.week,
        span,
        state,
        used_percent: Some(period.used.min(100.0)),
        extra_percent: (period.used - 100.0).max(0.0),
        money,
        money_missing,
        price_month,
        windows,
        uncertain: period.uncertain,
    })
}

fn not_read_cell(
    id: &str,
    account: &AccountRef,
    week: DateTime<Utc>,
    price_at: DateTime<Utc>,
    span: CellSpan,
    valuer: &Valuer,
) -> Result<Cell, StatsError> {
    let (money, money_missing, price_month) = match valuer.price_at(account, price_at) {
        Ok(monthly) => {
            let period_price = match span {
                CellSpan::Week => week_price(monthly),
                CellSpan::Month => monthly,
            };
            (
                Some(split(period_price, Use::NotRead)?),
                None,
                Some(monthly),
            )
        }
        Err(missing) => (None, Some(missing.to_string()), None),
    };
    Ok(Cell {
        subscription: id.to_string(),
        week,
        span,
        state: CellState::NotRead,
        used_percent: None,
        extra_percent: 0.0,
        money,
        money_missing,
        price_month,
        windows: Vec::new(),
        uncertain: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use chrono::Duration;

    use crate::api::LimitKind;
    use crate::history::{AccountRef, Event, EventKind, WindowRecord};
    use crate::money::week_price;
    use crate::stats::book::{Book, Needs};
    use crate::stats::tests::{all, provider_subscription, tiny, utc};
    use crate::stats::{Query, RangeKey};
    use crate::store::Account;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.005
    }

    fn assert_split_identity(split: Split, label: &str) {
        let parts = split.used + split.expired + split.open + split.not_read;
        assert!(
            close(split.paid, parts),
            "{label}: paid ({}) != used ({}) + expired ({}) + open ({}) + not_read ({}) = {parts}",
            split.paid,
            split.used,
            split.expired,
            split.open,
            split.not_read,
        );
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

    fn pr_account(template: &Account, price: Option<f64>) -> Account {
        let mut acc = template.clone();
        acc.id = "pr-account-id".to_string();
        acc.label = "PR".to_string();
        acc.abbr = "PR".to_string();
        acc.color = "#8b5cf6".to_string();
        acc.plan = Some("Pro".to_string());
        acc.price = price;
        acc.price_currency = price.map(|_| "EUR".to_string());
        acc.auto_burn = false;
        acc.email = Some("pr@example.com".to_string());
        acc.account_uuid = "11111111-1111-4111-8111-111111111111".to_string();
        acc.organization_uuid = "22222222-2222-4222-8222-222222222222".to_string();
        acc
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

    fn monthly(account: &AccountRef, end: &str, final_percent: f64) -> WindowRecord {
        WindowRecord {
            account: account.clone(),
            k: LimitKind::Other("monthly_credits".to_string()),
            m: None,
            start: None,
            end: utc(end),
            final_percent,
            lost: None,
            last_sample: utc(end) - Duration::minutes(5),
            plan: Some("Pro".to_string()),
            uncertain: false,
            reset: false,
            from: None,
        }
    }

    #[test]
    fn paid_is_used_plus_expired_plus_open_plus_not_read_in_every_cell() {
        let mut tiny = tiny();
        let oa = oa_ref();
        let ol = ol_ref();
        let pr = pr_account(tiny.lb(), None);
        let pr_ref = AccountRef::of(&pr);
        tiny.accounts.push(pr);
        tiny.provider_subscriptions
            .push(provider_subscription(&oa, "OA", Some(20.0)));
        tiny.provider_subscriptions
            .push(provider_subscription(&ol, "OL", Some(20.0)));

        // Plan & price change for LB inside the range: 180 EUR before, 200 EUR
        // from 11 Nov on (so week of 2 Nov is 180 EUR, week of 9 Nov is 200 EUR).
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
        // OA read in week of 2 Nov, NOT in week of 9 Nov, NOT in running week 16 Nov.
        tiny.history
            .append(&weekly(
                &oa,
                "2026-11-02T06:00:00Z",
                "2026-11-09T06:00:00Z",
                45.0,
                "Plus",
            ))
            .unwrap();
        // OL month ending Tue 10 Nov 22:07 UTC (week of 9 Nov), 60 % used.
        tiny.history
            .append(&monthly(&ol, "2026-11-10T22:07:00Z", 60.0))
            .unwrap();
        // PR (no price) has a window in week of 9 Nov.
        tiny.history
            .append(&weekly(
                &pr_ref,
                "2026-11-09T06:00:00Z",
                "2026-11-16T06:00:00Z",
                25.0,
                "Pro",
            ))
            .unwrap();

        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let book = Book::load(&tiny.ctx(), &q, Needs::default()).unwrap();
        let ledger = &book.ledger;

        assert!(!ledger.cells.is_empty());
        for cell in &ledger.cells {
            if let Some(money) = cell.money {
                assert_split_identity(
                    money,
                    &format!("cell {} @ {}", cell.subscription, cell.week),
                );
            }
        }
        let mut by_week_sum = Split::default();
        for &week in &book.weeks {
            let s = ledger.of_week(week);
            assert_split_identity(s, &format!("of_week {week}"));
            by_week_sum += s;
        }
        let mut by_sub_sum = Split::default();
        for id in ledger.subscriptions() {
            let s = ledger.of_subscription(&id);
            assert_split_identity(s, &format!("of_subscription {id}"));
            by_sub_sum += s;
        }
        let total = ledger.total();
        assert_split_identity(total, "total");
        assert!(close(total.paid, by_week_sum.paid));
        assert!(close(total.used, by_week_sum.used));
        assert!(close(total.expired, by_week_sum.expired));
        assert!(close(total.open, by_week_sum.open));
        assert!(close(total.not_read, by_week_sum.not_read));
        assert!(close(total.paid, by_sub_sum.paid));
        assert!(close(total.used, by_sub_sum.used));
        assert!(close(total.expired, by_sub_sum.expired));
        assert!(close(total.open, by_sub_sum.open));
        assert!(close(total.not_read, by_sub_sum.not_read));
        assert!(ledger.without_price.contains(&"pr-account-id".to_string()));
        // Verify all five conditions actually manifested in the ledger.
        let lb_id = tiny.lb().id.clone();
        assert_eq!(
            ledger
                .cell(&lb_id, utc("2026-11-02T00:00:00Z"))
                .expect("LB 2 Nov")
                .price_month,
            Some(180.0)
        );
        assert_eq!(
            ledger
                .cell(&lb_id, utc("2026-11-09T00:00:00Z"))
                .expect("LB 9 Nov")
                .price_month,
            Some(200.0)
        );
        assert!(total.used > 0.0);
        assert!(total.expired > 0.0);
        assert!(total.open > 0.0);
        assert!(total.not_read > 0.0);
        assert!(ledger.cells.iter().any(|c| c.span == CellSpan::Month));
    }

    #[test]
    fn a_week_without_a_window_is_not_read_and_still_paid() {
        let mut tiny = tiny();
        let oa = oa_ref();
        tiny.provider_subscriptions
            .push(provider_subscription(&oa, "OA", Some(20.0)));
        // OA read in week of 26 Oct and week of 9 Nov, NOT in week of 2 Nov, NOT in running week 16 Nov.
        tiny.history
            .append_many(&[
                weekly(
                    &oa,
                    "2026-10-26T06:00:00Z",
                    "2026-11-02T06:00:00Z",
                    50.0,
                    "Plus",
                ),
                weekly(
                    &oa,
                    "2026-11-09T06:00:00Z",
                    "2026-11-16T06:00:00Z",
                    70.0,
                    "Plus",
                ),
            ])
            .unwrap();

        let q = Query {
            range: RangeKey::Weeks5,
            accounts: vec![oa.acc.clone()],
            host: None,
        };
        let book = Book::load(&tiny.ctx(), &q, Needs::default()).unwrap();
        let ledger = &book.ledger;

        // Before first window (19 Oct): no cell.
        assert!(ledger.cell(&oa.acc, utc("2026-10-19T00:00:00Z")).is_none());

        // Week of 2 Nov (between the two read weeks): NotRead, paid = week_price(20).
        let mid = ledger
            .cell(&oa.acc, utc("2026-11-02T00:00:00Z"))
            .expect("not-read cell between two read weeks");
        assert_eq!(mid.state, CellState::NotRead);
        assert_eq!(mid.used_percent, None);
        let mid_money = mid.money.expect("OA has a price");
        assert!(close(mid_money.paid, week_price(20.0)));
        assert!(close(mid_money.not_read, week_price(20.0)));
        assert_eq!(mid_money.used, 0.0);
        assert_eq!(mid_money.expired, 0.0);

        // Running week 16 Nov (no window): NotRead, paid = week_price(20).
        let cur = ledger
            .cell(&oa.acc, utc("2026-11-16T00:00:00Z"))
            .expect("not-read cell in running week");
        assert_eq!(cur.state, CellState::NotRead);
        assert_eq!(cur.used_percent, None);
        let cur_money = cur.money.expect("OA has a price");
        assert!(close(cur_money.paid, week_price(20.0)));
        assert!(close(cur_money.not_read, week_price(20.0)));
    }

    #[test]
    fn a_stored_subscription_never_read_is_named_and_not_paid() {
        let mut tiny = tiny();
        let pr = pr_account(tiny.lb(), Some(100.0));
        let pr_id = pr.id.clone();
        tiny.accounts.push(pr);

        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let book = Book::load(&tiny.ctx(), &q, Needs::default()).unwrap();
        let ledger = &book.ledger;

        assert!(
            ledger.cells.iter().all(|c| c.subscription != pr_id),
            "PR has no cells"
        );
        assert_eq!(ledger.never_read, vec![pr_id.clone()]);
        assert_eq!(ledger.of_subscription(&pr_id), Split::default());
    }

    #[test]
    fn a_removed_subscription_ends_with_its_last_window() {
        let tiny = tiny();
        let removed_ref = AccountRef {
            acc: "99999999-9999-4999-8999-999999999999".to_string(),
            org: "88888888-8888-4888-8888-888888888888".to_string(),
        };
        tiny.history
            .append(&Event {
                t: utc("2026-10-20T00:00:00Z"),
                kind: EventKind::PriceChanged {
                    account: removed_ref.clone(),
                    amount: Some(100.0),
                    currency: Some("EUR".to_string()),
                },
            })
            .unwrap();
        // Last window in week of 2 Nov; nothing in 9 Nov or 16 Nov.
        tiny.history
            .append_many(&[
                weekly(
                    &removed_ref,
                    "2026-10-19T06:00:00Z",
                    "2026-10-26T06:00:00Z",
                    60.0,
                    "Pro",
                ),
                weekly(
                    &removed_ref,
                    "2026-11-02T06:00:00Z",
                    "2026-11-09T06:00:00Z",
                    80.0,
                    "Pro",
                ),
            ])
            .unwrap();

        let q = Query {
            range: RangeKey::Weeks5,
            accounts: vec![removed_ref.acc.clone()],
            host: None,
        };
        let book = Book::load(&tiny.ctx(), &q, Needs::default()).unwrap();
        let ledger = &book.ledger;

        // Gap week 26 Oct IS not-read (between first and last window).
        assert_eq!(
            ledger
                .cell(&removed_ref.acc, utc("2026-10-26T00:00:00Z"))
                .expect("gap week")
                .state,
            CellState::NotRead
        );
        // Last window week 2 Nov is Finished.
        assert_eq!(
            ledger
                .cell(&removed_ref.acc, utc("2026-11-02T00:00:00Z"))
                .expect("last window week")
                .state,
            CellState::Finished
        );
        // Weeks after last window (9 Nov, 16 Nov): NO cells!
        assert!(ledger
            .cell(&removed_ref.acc, utc("2026-11-09T00:00:00Z"))
            .is_none());
        assert!(ledger
            .cell(&removed_ref.acc, utc("2026-11-16T00:00:00Z"))
            .is_none());
    }

    #[test]
    fn a_month_between_two_read_months_is_not_read() {
        let mut tiny = tiny();
        let ol = ol_ref();
        tiny.provider_subscriptions
            .push(provider_subscription(&ol, "OL", Some(20.0)));
        // Month A ends Sep 10, Month B ends Nov 10 (Oct 10 month was not read).
        tiny.history
            .append_many(&[
                monthly(&ol, "2026-09-10T22:07:00Z", 55.0),
                monthly(&ol, "2026-11-10T22:07:00Z", 65.0),
            ])
            .unwrap();

        let q = Query {
            range: RangeKey::Weeks13,
            accounts: vec![ol.acc.clone()],
            host: None,
        };
        let book = Book::load(&tiny.ctx(), &q, Needs::default()).unwrap();
        let ledger = &book.ledger;

        // Oct 10 2026 is a Saturday -> week of Mon 5 Oct 2026.
        let missed = ledger
            .cell(&ol.acc, utc("2026-10-05T00:00:00Z"))
            .expect("missed month booked to week of Oct 5");
        assert_eq!(missed.span, CellSpan::Month);
        assert_eq!(missed.state, CellState::NotRead);
        assert_eq!(missed.used_percent, None);
        let money = missed.money.expect("OL has a price");
        assert!(close(money.paid, 20.0));
        assert!(close(money.not_read, 20.0));

        // Weeks covered by a month without ending in it appear in `month_weeks`,
        // while ending weeks (Sep 7, Oct 5, Nov 9) do not.
        assert!(ledger.month_weeks.iter().any(|mw| mw.subscription == ol.acc
            && mw.week == utc("2026-10-19T00:00:00Z")
            && mw.ends == utc("2026-11-10T22:07:00Z")));
        assert!(ledger
            .month_weeks
            .iter()
            .all(|mw| mw.week != utc("2026-10-05T00:00:00Z")
                && mw.week != utc("2026-11-09T00:00:00Z")));
    }

    #[test]
    fn a_month_that_ended_without_a_reading_is_not_read() {
        let mut tiny = tiny();
        let ol = ol_ref();
        tiny.provider_subscriptions
            .push(provider_subscription(&ol, "OL", Some(20.0)));
        // Last finished month ended Oct 10; now is Nov 19 with no running month ->
        // the month ending Nov 10 (<= now) is NotRead in week of Mon 9 Nov.
        tiny.history
            .append(&monthly(&ol, "2026-10-10T22:07:00Z", 75.0))
            .unwrap();

        let q = Query {
            range: RangeKey::Weeks13,
            accounts: vec![ol.acc.clone()],
            host: None,
        };
        let book = Book::load(&tiny.ctx(), &q, Needs::default()).unwrap();
        let ledger = &book.ledger;

        let missed = ledger
            .cell(&ol.acc, utc("2026-11-09T00:00:00Z"))
            .expect("ended unread month booked to week of Nov 9");
        assert_eq!(missed.span, CellSpan::Month);
        assert_eq!(missed.state, CellState::NotRead);
        assert_eq!(missed.used_percent, None);
        let money = missed.money.expect("OL has a price");
        assert!(close(money.paid, 20.0));
        assert!(close(money.not_read, 20.0));
        // Dec 10 > now (Nov 19), so week of Nov 16 has no cell and no MonthWeek.
        assert!(ledger.cell(&ol.acc, utc("2026-11-16T00:00:00Z")).is_none());
        assert!(ledger
            .month_weeks
            .iter()
            .all(|mw| mw.week != utc("2026-11-16T00:00:00Z")));
        // Week of Nov 2 is covered by the unread month ending Nov 10.
        assert!(ledger.month_weeks.iter().any(|mw| mw.subscription == ol.acc
            && mw.week == utc("2026-11-02T00:00:00Z")
            && mw.ends == utc("2026-11-10T22:07:00Z")));
    }

    #[test]
    fn a_not_read_week_takes_the_price_of_its_middle() {
        let mut tiny = tiny();
        let oa = oa_ref();
        tiny.provider_subscriptions
            .push(provider_subscription(&oa, "OA", Some(20.0)));
        // OA read in week of 26 Oct; NOT read in week of 2 Nov; read in week of 9 Nov.
        tiny.history
            .append_many(&[
                weekly(
                    &oa,
                    "2026-10-26T06:00:00Z",
                    "2026-11-02T06:00:00Z",
                    50.0,
                    "Plus",
                ),
                weekly(
                    &oa,
                    "2026-11-09T06:00:00Z",
                    "2026-11-16T06:00:00Z",
                    60.0,
                    "Plus",
                ),
            ])
            .unwrap();
        // Price starts at 20 EUR, changes to 40 EUR on Wednesday 4 Nov 12:00 UTC
        // (before Monday 2 Nov 00:00 + 84h = Thursday 5 Nov 12:00 UTC), then
        // changes again to 60 EUR on Thursday 5 Nov 13:00 UTC (after +84h).
        tiny.history
            .append_many(&[
                Event {
                    t: utc("2026-10-20T00:00:00Z"),
                    kind: EventKind::PriceChanged {
                        account: oa.clone(),
                        amount: Some(20.0),
                        currency: Some("EUR".to_string()),
                    },
                },
                Event {
                    t: utc("2026-11-04T12:00:00Z"),
                    kind: EventKind::PriceChanged {
                        account: oa.clone(),
                        amount: Some(40.0),
                        currency: Some("EUR".to_string()),
                    },
                },
                Event {
                    t: utc("2026-11-05T13:00:00Z"),
                    kind: EventKind::PriceChanged {
                        account: oa.clone(),
                        amount: Some(60.0),
                        currency: Some("EUR".to_string()),
                    },
                },
            ])
            .unwrap();

        let q = Query {
            range: RangeKey::Weeks5,
            accounts: vec![oa.acc.clone()],
            host: None,
        };
        let book = Book::load(&tiny.ctx(), &q, Needs::default()).unwrap();
        let cell = book
            .ledger
            .cell(&oa.acc, utc("2026-11-02T00:00:00Z"))
            .expect("not-read week of 2 Nov");
        assert_eq!(cell.state, CellState::NotRead);
        assert_eq!(cell.price_month, Some(40.0));
        assert!(close(cell.money.expect("priced").paid, week_price(40.0)));
    }

    #[test]
    fn a_subscription_without_a_price_has_cells_without_money() {
        let mut tiny = tiny();
        tiny.accounts[1].price = None;
        tiny.accounts[1].price_currency = None;
        let ac_id = tiny.ac().id.clone();
        let lb_id = tiny.lb().id.clone();

        let book = Book::load(&tiny.ctx(), &all(), Needs::default()).unwrap();
        let ledger = &book.ledger;

        let ac_cells: Vec<&Cell> = ledger
            .cells
            .iter()
            .filter(|c| c.subscription == ac_id)
            .collect();
        assert!(!ac_cells.is_empty(), "AC still has cells");
        for cell in ac_cells {
            assert_eq!(cell.money, None);
            assert!(cell.money_missing.is_some());
        }
        assert_eq!(ledger.without_price, vec![ac_id]);
        assert!(close(
            ledger.total().paid,
            ledger.of_subscription(&lb_id).paid
        ));
    }

    #[test]
    fn the_chips_choose_the_cells() {
        let tiny = tiny();
        let lb_id = tiny.lb().id.clone();
        let ac_id = tiny.ac().id.clone();

        let q = Query {
            range: RangeKey::Weeks5,
            accounts: vec![lb_id.clone()],
            host: None,
        };
        let book = Book::load(&tiny.ctx(), &q, Needs::default()).unwrap();
        let ledger = &book.ledger;

        assert_eq!(ledger.subscriptions(), vec![lb_id.clone()]);
        assert!(ledger.cells.iter().all(|c| c.subscription == lb_id));
        assert!(ledger.cells.iter().all(|c| c.subscription != ac_id));
    }

    #[test]
    fn the_host_does_not_change_the_money() {
        let tiny = tiny();
        let q_all = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let q_one = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: Some("vega".to_string()),
        };
        let book_all = Book::load(&tiny.ctx(), &q_all, Needs::default()).unwrap();
        let book_one = Book::load(&tiny.ctx(), &q_one, Needs::default()).unwrap();

        assert_eq!(book_all.ledger, book_one.ledger);
        assert_eq!(book_all.ledger.total(), book_one.ledger.total());
        // Host filter does filter token records, leaving money intact.
        assert!(!book_all.records.is_empty());
        assert!(book_one.records.is_empty());
    }

    #[test]
    fn an_uncertain_window_marks_its_ledger_cell() {
        let tiny = tiny();
        tiny.history
            .append(&WindowRecord {
                account: tiny.lb_ref(),
                k: LimitKind::WeeklyAll,
                m: None,
                start: Some(utc("2026-10-19T17:00:00Z")),
                end: utc("2026-10-26T17:00:00Z"),
                final_percent: 60.0,
                lost: Some(40.0),
                last_sample: utc("2026-10-26T10:00:00Z"),
                plan: Some("Max".to_string()),
                uncertain: true,
                reset: false,
                from: None,
            })
            .unwrap();
        let q = Query {
            range: RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let book = Book::load(&tiny.ctx(), &q, Needs::default()).unwrap();
        let cell = book
            .ledger
            .cell(&tiny.lb().id, utc("2026-10-19T00:00:00Z"))
            .expect("cell for 19 Oct");
        assert!(
            cell.uncertain,
            "uncertain window propagates to Cell.uncertain"
        );
        let certain = book
            .ledger
            .cell(&tiny.lb().id, utc("2026-11-02T00:00:00Z"))
            .expect("certain cell for 2 Nov");
        assert!(!certain.uncertain);
    }
}
