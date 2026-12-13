//! The Overview page (spec §3.1): what the chosen range used, paid and let
//! expire, the hours blocked, the switches and what they cost, each week by
//! account and by project, the marks of the range, and the findings. Everything
//! here only reads.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, TimeZone, Utc};
use serde::Serialize;

use crate::burn::cost::switch_cost;
use crate::burn::rates;
use crate::burn::{Rates, RATES_DAYS};
use crate::history::{
    AccountRef, Event, EventKind, Hosted, Hosts, Range, Read, Sample, TokenRecord,
};
use crate::money::{Company, Valuer, WindowMoney};
use crate::projects::ProjectId;

use super::{
    account_abbr, account_id, account_position, account_weeks_so_far, accounts_without_price,
    blocked_by_week, blocked_spans, date_text, finished_windows, hours_text, keep_warnings,
    money_of, money_text, offered_finished_money, offered_money, percent_of_offered, percent_text,
    range_of, switch_counts, top_three, week_columns, week_lost_percent, week_of_record, week_span,
    week_start, working_rhythm, AccountWeek, Ctx, Query, StatsError, SwitchCounts,
};

/// The Overview page's numbers for one range (spec §3.1).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    /// The accounts with at least one week left out of the money sums, in the
    /// order of [`Ctx::accounts`]: a week without a price is left out, while
    /// the account's priced weeks still count. An account no longer stored is
    /// named by its id after the stored ones.
    pub without_price: Vec<String>,
    pub kpis: Kpis,
    pub weeks: Vec<OverviewWeek>,
    pub marks: Vec<Mark>,
    pub findings: Vec<String>,
}

/// The five numbers of the page.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Kpis {
    /// Money used of the priced account weeks: `Σ week.used × pv`.
    pub used: f64,
    /// Money paid for the priced account weeks: `100 × pv` each.
    pub paid: f64,
    /// `lost × pv` of the priced account weeks.
    pub expired: f64,
    /// The used part of the offered weeks, in percent: every weekly window of
    /// the range — the running ones included — offers one week of its account's
    /// price, so a week that a reset split offers each of its windows.
    /// `used + expired + still open` make 100 % of them, except that a window
    /// whose use passed 100 % counts its whole use, so the two shares can then
    /// pass 100 % together (nothing is cut). `None` when no account week has a
    /// price.
    pub used_percent: Option<f64>,
    /// The expired part of the finished weeks, in percent: every finished
    /// window's `lost`, over the money those finished windows offered (a running
    /// window has expired nothing yet, so it is not in the denominator).
    /// `None` when no finished account week has a price.
    pub expired_percent: Option<f64>,
    /// The expired money per account id, largest first.
    pub expired_by_account: Vec<(String, f64)>,
    /// The working hours blocked in the range, one entry per company that has
    /// working hours in it, Anthropic first (decision P-2 5, 6): no sum across
    /// companies, because a provider's block is not an Anthropic one.
    pub blocked_by_company: Vec<BlockedByCompany>,
    /// The hours blocked in the calendar weeks before the last account added
    /// in the range was added; `None` when the range holds no such account.
    pub blocked_before_added: Option<BlockedBefore>,
    /// The part of Claude's blocked hours in which other quota expired.
    pub avoidable_hours: f64,
    pub switches: SwitchCounts,
    /// The five switch counts added up.
    pub switches_total: u32,
    /// What one switch costs the account in use at the range's end, as a
    /// percent of its 5 h window; `None` when the rates or the cost are missing.
    pub switch_cost_percent_of_window: Option<f64>,
    /// The calendar weeks the page shows: the weeks of the range.
    pub weeks: u32,
}

/// One company's working hours blocked in the range (decision P-2 6).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedByCompany {
    /// [`Company`]'s lowercase JSON name: `anthropic`, `openai`, `ollama`.
    pub company: Company,
    /// The company's blocked hours inside its own working hours.
    pub hours: f64,
}

/// The blocked hours of the weeks before an account was added, and the account.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedBefore {
    /// The added account's short name ([`account_abbr`]), as the chart's
    /// marks name it; the account may be one the page's filter leaves out.
    pub name: String,
    /// The blocked hours of the calendar weeks before the week it was added.
    pub hours: f64,
}

/// One calendar week of the range, with the account weeks that fall in it, the
/// running ones included.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverviewWeek {
    pub week: DateTime<Utc>,
    pub accounts: Vec<WeekAccount>,
    /// The projects' subscription value, the three largest then `other`.
    pub projects: Vec<(String, f64)>,
    /// The working hours blocked in this week.
    pub blocked_hours: f64,
    /// The expired money of the priced account weeks of this week over the money
    /// their finished windows offered, in percent: the same rule as
    /// [`Kpis::expired_percent`]. `None` when no account week of the week has a
    /// price, or when the week's only windows still run (they have expired
    /// nothing, and a running window's offer is not in the denominator).
    pub expired_share: Option<f64>,
    /// The calendar week that holds `ctx.now`, which the page marks "so far":
    /// its running windows count their use so far and expire nothing.
    pub running: bool,
}

/// One account's week as the Overview shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WeekAccount {
    pub id: String,
    pub used_percent: f64,
    /// Money used; `None` without a price for the week.
    pub used: Option<f64>,
    pub expired_percent: f64,
    /// Money expired; `None` without a price for the week.
    pub expired: Option<f64>,
    pub uncertain: bool,
}

/// What the page marks on its chart in one calendar week: the accounts added
/// and the auto-burn switches of that week, in one label, at the first of them
/// ([`week_marks`]).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Mark {
    pub at: DateTime<Utc>,
    pub label: String,
}

pub fn overview<Tz: TimeZone + Copy>(ctx: &Ctx<Tz>, q: &Query) -> Result<Overview, StatsError> {
    let range = range_of(q.range, ctx)?;
    overview_in(ctx, &range, q)
}

/// The Overview of `range`; the page's [`overview`] takes the range from its
/// [`Query`], the tests name one.
pub(crate) fn overview_in<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    range: &Range,
    q: &Query,
) -> Result<Overview, StatsError> {
    let valuer = Valuer::build(
        ctx.history,
        range,
        ctx.prices,
        ctx.fx,
        ctx.settings,
        ctx.accounts,
        ctx.provider_subscriptions,
        ctx.warnings,
        &ctx.zone,
    )?;
    let weeks_so_far = account_weeks_so_far(ctx, range, q, &valuer)?;
    let spans = blocked_spans(ctx, range, q, Company::Anthropic)?;
    let rhythm = working_rhythm(ctx, range, Company::Anthropic)?;
    let currency = ctx.settings.currency.clone();

    let events = keep_warnings(ctx.warnings, || {
        ctx.history.read_claude::<Event>(&Range::ALL, &Hosts::All)
    })?;
    let reading = reading_range(range, &weeks_so_far);
    let samples = keep_warnings(ctx.warnings, || {
        ctx.history.read_claude::<Sample>(&reading, &Hosts::All)
    })?;
    let tokens = keep_warnings(ctx.warnings, || {
        ctx.history.read::<TokenRecord>(&reading, &Hosts::All)
    })?;

    let without_price = accounts_without_price(ctx, &weeks_so_far);

    // The page shows every calendar week of the range, with or without an
    // account week; the blocked hours of all of them add up to the KPI.
    let this_week = week_start(ctx.now, &ctx.zone);
    let mut weeks_by_start: BTreeMap<DateTime<Utc>, OverviewWeek> = week_columns(range, &ctx.zone)
        .into_iter()
        .map(|week| (week, empty_week(week, this_week)))
        .collect();

    // The money of every priced account week; a week without a price is left
    // out of the sums and its account is named in `without_price`.
    let mut used = 0.0;
    let mut paid = 0.0;
    let mut expired = 0.0;
    // The shares of the offer: the Used share divides the use by the price of
    // every window (a week a reset split offers each of its windows, item 33,
    // R-1); the Expired share divides by the finished windows' price only,
    // because a running window has expired nothing yet.
    let mut offered = 0.0;
    let mut offered_finished = 0.0;
    let mut used_part = 0.0;
    let mut expired_part = 0.0;
    let mut priced_weeks: BTreeMap<AccountRef, u32> = BTreeMap::new();
    let mut expired_by_account: BTreeMap<AccountRef, f64> = BTreeMap::new();
    let mut money: BTreeMap<DateTime<Utc>, WindowMoney> = BTreeMap::new();
    let mut offered_finished_by_week: BTreeMap<DateTime<Utc>, f64> = BTreeMap::new();
    for week in &weeks_so_far {
        let week_money = money_of(week)?;
        if let Some(week_money) = week_money {
            used += week_money.used;
            paid += week_money.paid;
            expired += week_money.expired;
            offered += offered_money(week, &week_money);
            let week_offered_finished = offered_finished_money(week, &week_money);
            offered_finished += week_offered_finished;
            *offered_finished_by_week.entry(week.week).or_insert(0.0) += week_offered_finished;
            used_part += week_money.used;
            expired_part += week_money.expired;
            if finished_windows(week) > 0 {
                *priced_weeks.entry(week.account.clone()).or_insert(0) += 1;
            }
            *expired_by_account
                .entry(week.account.clone())
                .or_insert(0.0) += week_money.expired;
            let week_sum = money.entry(week.week).or_insert(WindowMoney {
                used: 0.0,
                paid: 0.0,
                expired: 0.0,
            });
            week_sum.used += week_money.used;
            week_sum.paid += week_money.paid;
            week_sum.expired += week_money.expired;
        }
        weeks_by_start
            .entry(week.week)
            .or_insert_with(|| empty_week(week.week, this_week))
            .accounts
            .push(WeekAccount {
                id: account_id(ctx, &week.account),
                used_percent: week.used,
                used: week_money.map(|money| money.used),
                expired_percent: week_lost_percent(week)?,
                expired: week_money.map(|money| money.expired),
                uncertain: week.window.uncertain,
            });
    }

    let blocked_weeks = blocked_by_week(&spans, &rhythm, &ctx.zone);
    // One entry per company that has working hours in the range, Anthropic
    // first: a company's blocked hours count in its own working hours only,
    // never summed with another's (decision P-2 5, 6).
    let mut blocked_by_company = Vec::new();
    for company in Company::ALL {
        let company_rhythm = working_rhythm(ctx, range, company)?;
        if !company_rhythm.usd.iter().any(|usd| *usd > 0.0) {
            continue;
        }
        let hours = if company == Company::Anthropic {
            // The page's own spans, which its weeks and findings count too.
            spans.iter().fold(0.0, |sum, span| sum + span.hours)
        } else {
            blocked_spans(ctx, range, q, company)?
                .iter()
                .fold(0.0, |sum, span| sum + span.hours)
        };
        blocked_by_company.push(BlockedByCompany { company, hours });
    }
    let switches = switch_counts(&events.records, range, q.host.as_deref());
    let switches_total = switches.total();
    let mut kpis = Kpis {
        used,
        paid,
        expired,
        used_percent: percent_of_offered(used_part, offered),
        expired_percent: percent_of_offered(expired_part, offered_finished),
        expired_by_account: expired_by_account
            .into_iter()
            .map(|(reference, expired)| (account_id(ctx, &reference), expired))
            .collect(),
        blocked_by_company,
        blocked_before_added: blocked_before_added(ctx, range, &events.records, &blocked_weeks),
        avoidable_hours: spans
            .iter()
            .fold(0.0, |sum, span| sum + span.avoidable_hours),
        switches,
        switches_total,
        switch_cost_percent_of_window: switch_cost_percent(ctx, range, &events, &samples, &tokens),
        weeks: weeks_by_start.len() as u32,
    };
    kpis.expired_by_account
        .sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    // The week's account rows follow the stored accounts' order; an account
    // that is no longer stored comes after them.
    for week in weeks_by_start.values_mut() {
        week.accounts.sort_by(|a, b| {
            account_position(ctx, &a.id)
                .cmp(&account_position(ctx, &b.id))
                .then_with(|| a.id.cmp(&b.id))
        });
    }

    for (week, hours) in &blocked_weeks {
        weeks_by_start
            .entry(*week)
            .or_insert_with(|| empty_week(*week, this_week))
            .blocked_hours += *hours;
    }

    for (start, week) in weeks_by_start.iter_mut() {
        if let (Some(week_money), Some(offered)) =
            (money.get(start), offered_finished_by_week.get(start))
        {
            week.expired_share = percent_of_offered(week_money.expired, *offered);
        }
    }

    let mut project_sums: BTreeMap<DateTime<Utc>, BTreeMap<String, f64>> = BTreeMap::new();
    for hosted in &tokens.records {
        if q.host.as_ref().is_some_and(|host| host != &hosted.host) {
            continue;
        }
        let value = valuer.value(&hosted.host, &hosted.record);
        let (Some(account), Some(subscription)) = (value.account, value.subscription) else {
            continue;
        };
        let Some(week) = week_of_record(&weeks_so_far, &account, hosted.record.t) else {
            continue;
        };
        let name = ctx
            .projects
            .of(&ProjectId::of(&hosted.record.project, &hosted.host))
            .name;
        *project_sums
            .entry(week.week)
            .or_default()
            .entry(name)
            .or_insert(0.0) += subscription;
    }
    for (start, sums) in project_sums {
        weeks_by_start
            .entry(start)
            .or_insert_with(|| empty_week(start, this_week))
            .projects = top_three(sums.into_iter().collect());
    }

    let marks = week_marks(ctx, range, &events.records);

    let weeks: Vec<OverviewWeek> = weeks_by_start.into_values().collect();
    let mut findings = Vec::new();
    if let Some(text) = finding_expired(ctx, &kpis, &priced_weeks, currency.as_deref()) {
        findings.push(text);
    }
    if let Some(text) = finding_blocked(&kpis, &weeks) {
        findings.push(text);
    }
    if let Some(text) = finding_auto_burn(
        ctx,
        range,
        &events.records,
        &weeks,
        &money,
        &offered_finished_by_week,
    ) {
        findings.push(text);
    }
    if let Some(text) = finding_full(ctx, &weeks_so_far) {
        findings.push(text);
    }

    Ok(Overview {
        without_price,
        kpis,
        weeks,
        marks,
        findings,
    })
}

/// The range the token and sample reads cover: the range itself, the 14 days
/// the rates are learned over before its end, and every account week's windows.
fn reading_range(range: &Range, weeks_so_far: &[AccountWeek]) -> Range {
    let mut span = Range {
        from: range.from.min(range.to - Duration::days(RATES_DAYS)),
        to: range.to,
    };
    for week in weeks_so_far {
        let week = week_span(week);
        span.from = span.from.min(week.from);
        span.to = span.to.max(week.to);
    }
    span
}

/// The hours blocked in the calendar weeks before the week the last account
/// added in the range was added, and that account's short name. The week it was added
/// is not counted: the page's hours are counted per calendar week, not split at
/// the moment of the addition. `None` when the range holds no `AccountAdded`
/// of a stored account.
fn blocked_before_added<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    range: &Range,
    events: &[Hosted<Event>],
    blocked_weeks: &BTreeMap<DateTime<Utc>, f64>,
) -> Option<BlockedBefore> {
    let (at, reference) = last_account_added(ctx, range, events)?;
    let added_week = week_start(at, &ctx.zone);
    let hours = blocked_weeks
        .iter()
        .filter(|(week, _)| **week < added_week)
        .map(|(_, hours)| *hours)
        .sum();
    Some(BlockedBefore {
        name: account_abbr(ctx, &reference),
        hours,
    })
}

/// The latest `AccountAdded` event in the range of an account the settings
/// still store; ties go to the larger [`AccountRef`], so the choice does not
/// depend on the order of the history's files.
fn last_account_added<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    range: &Range,
    events: &[Hosted<Event>],
) -> Option<(DateTime<Utc>, AccountRef)> {
    let mut latest: Option<(DateTime<Utc>, AccountRef)> = None;
    for hosted in events {
        let at = hosted.record.t;
        if at < range.from || at >= range.to {
            continue;
        }
        let EventKind::AccountAdded { account, .. } = &hosted.record.kind else {
            continue;
        };
        if !ctx
            .accounts
            .iter()
            .any(|stored| AccountRef::of(stored) == *account)
        {
            continue;
        }
        let candidate = (at, account.clone());
        if latest.as_ref().is_none_or(|current| candidate > *current) {
            latest = Some(candidate);
        }
    }
    latest
}

/// The chart's marks: one per calendar week that holds an `AccountAdded` or
/// `AutoBurnSet` event of the range, at the week's first such event. The chart
/// puts a mark at its week's column, so two marks of one week would print on
/// top of each other; one mark names them all instead: the accounts added, in
/// time order, as `PR, AC added`, then each auto-burn switch, joined by ` · `.
fn week_marks<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    range: &Range,
    events: &[Hosted<Event>],
) -> Vec<Mark> {
    let mut chosen: Vec<&Event> = events
        .iter()
        .map(|hosted| &hosted.record)
        .filter(|event| range.from <= event.t && event.t < range.to)
        .filter(|event| {
            matches!(
                event.kind,
                EventKind::AccountAdded { .. } | EventKind::AutoBurnSet { .. }
            )
        })
        .collect();
    chosen.sort_by_key(|event| event.t);
    /// One week's marked events: its first event's time, the accounts added
    /// and the auto-burn switches, each in time order.
    struct WeekEvents {
        at: DateTime<Utc>,
        added: Vec<String>,
        auto_burn: Vec<&'static str>,
    }
    let mut weeks: BTreeMap<DateTime<Utc>, WeekEvents> = BTreeMap::new();
    for event in chosen {
        let week = weeks
            .entry(week_start(event.t, &ctx.zone))
            .or_insert_with(|| WeekEvents {
                at: event.t,
                added: Vec::new(),
                auto_burn: Vec::new(),
            });
        match &event.kind {
            EventKind::AccountAdded { account, .. } => {
                let name = account_abbr(ctx, account);
                if !week.added.contains(&name) {
                    week.added.push(name);
                }
            }
            EventKind::AutoBurnSet { on } => {
                week.auto_burn
                    .push(if *on { "auto-burn on" } else { "auto-burn off" });
            }
            _ => {}
        }
    }
    weeks
        .into_values()
        .map(|week| {
            let mut parts: Vec<String> = Vec::new();
            if !week.added.is_empty() {
                parts.push(format!("{} added", week.added.join(", ")));
            }
            parts.extend(week.auto_burn.into_iter().map(str::to_string));
            Mark {
                at: week.at,
                label: parts.join(" · "),
            }
        })
        .collect()
}

/// A week with no accounts yet; `running` is true for the calendar week that
/// holds now.
fn empty_week(week: DateTime<Utc>, this_week: DateTime<Utc>) -> OverviewWeek {
    OverviewWeek {
        week,
        accounts: Vec::new(),
        projects: Vec::new(),
        blocked_hours: 0.0,
        expired_share: None,
        running: week == this_week,
    }
}

/// The measured cost of one switch at the range's end (spec §2.13): the mean
/// over the switches of the range, times `s` of the account in use at the end
/// on this host. The rule is the Settings page's (`cost.usd × s`, the 5 h
/// factor's value).
fn switch_cost_percent<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    range: &Range,
    events: &Read<Event>,
    samples: &Read<Sample>,
    tokens: &Read<TokenRecord>,
) -> Option<f64> {
    let rate_accounts: Vec<rates::RateAccount> =
        ctx.accounts.iter().map(rates::RateAccount::of).collect();
    let learned: BTreeMap<AccountRef, Rates> = rates::rates(
        &rate_accounts,
        &samples.records,
        &tokens.records,
        &events.records,
        ctx.prices,
        range.to,
    )
    .rates;
    let cost = switch_cost(
        &events.records,
        &samples.records,
        &tokens.records,
        &learned,
        ctx.prices,
        range,
    )?;
    let timelines = rates::timelines(&events.records);
    let active = timelines.get(ctx.history.host())?.at(range.to)?;
    let window = learned.get(active)?.s?.value;
    Some(cost.usd * window)
}

/// The first finding: the account with the most expired money, if above zero;
/// no money text without a currency.
fn finding_expired<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    kpis: &Kpis,
    priced_weeks: &BTreeMap<AccountRef, u32>,
    currency: Option<&str>,
) -> Option<String> {
    let currency = currency?;
    let (id, expired) = kpis.expired_by_account.first()?;
    if *expired <= 0.0 {
        return None;
    }
    let account = ctx.accounts.iter().find(|account| &account.id == id)?;
    let weeks = priced_weeks
        .get(&AccountRef::of(account))
        .copied()
        .unwrap_or(0);
    let noun = if weeks == 1 { "week" } else { "weeks" };
    Some(format!(
        "{} is where most money expired: {} in {weeks} {noun}.",
        account.abbr,
        money_text(*expired, currency)
    ))
}

/// The second finding: the blocked time, over the weeks the page shows. It
/// speaks of Claude's accounts alone: auto-burn and the finding are
/// Anthropic's, and no company's hours are added to another's (decision P-2 5).
fn finding_blocked(kpis: &Kpis, weeks: &[OverviewWeek]) -> Option<String> {
    // No Anthropic entry means no Anthropic blocked hours in the range: there
    // is no finding, not a finding of 0 h.
    let blocked = kpis
        .blocked_by_company
        .iter()
        .find(|entry| entry.company == Company::Anthropic)
        .map(|entry| entry.hours)?;
    if blocked <= 0.0 || weeks.is_empty() {
        return None;
    }
    let noun = if weeks.len() == 1 { "week" } else { "weeks" };
    Some(format!(
        "You were blocked {} in {} {noun}; {} of them while other quota expired.",
        hours_text(blocked),
        weeks.len(),
        hours_text(kpis.avoidable_hours)
    ))
}

/// The third finding: since auto-burn was switched on and stayed on, with a
/// full week on each side. Its expired share needs priced weeks, not a
/// currency of its own.
fn finding_auto_burn<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    range: &Range,
    events: &[Hosted<Event>],
    weeks: &[OverviewWeek],
    money: &BTreeMap<DateTime<Utc>, WindowMoney>,
    offered_finished_by_week: &BTreeMap<DateTime<Utc>, f64>,
) -> Option<String> {
    let at = auto_burn_start(range, events)?;
    let before: Vec<&OverviewWeek> = weeks
        .iter()
        .filter(|week| {
            week.week
                .checked_add_signed(Duration::weeks(1))
                .is_some_and(|end| end <= at)
        })
        .collect();
    let after: Vec<&OverviewWeek> = weeks.iter().filter(|week| week.week >= at).collect();
    let (blocked_before, expired_before) = week_averages(&before, money, offered_finished_by_week)?;
    let (blocked_after, expired_after) = week_averages(&after, money, offered_finished_by_week)?;
    Some(format!(
        "Since auto-burn ({}): {} blocked a week, {} expired. Before: {}, {}.",
        date_text(at, &ctx.zone),
        hours_text(blocked_after),
        percent_text(expired_after),
        hours_text(blocked_before),
        percent_text(expired_before)
    ))
}

/// The latest `AutoBurnSet { on: true }` in the range that has a full week
/// before and after it and no `AutoBurnSet { on: false }` after it.
fn auto_burn_start(range: &Range, events: &[Hosted<Event>]) -> Option<DateTime<Utc>> {
    events.iter().rev().find_map(|hosted| {
        let at = hosted.record.t;
        if at < range.from || at >= range.to {
            return None;
        }
        let EventKind::AutoBurnSet { on: true } = &hosted.record.kind else {
            return None;
        };
        let stays_on = !events.iter().any(|later| {
            later.record.t > at
                && later.record.t < range.to
                && matches!(later.record.kind, EventKind::AutoBurnSet { on: false })
        });
        let week_before = at
            .checked_sub_signed(Duration::weeks(1))
            .is_some_and(|start| start >= range.from);
        let week_after = at
            .checked_add_signed(Duration::weeks(1))
            .is_some_and(|end| end <= range.to);
        (stays_on && week_before && week_after).then_some(at)
    })
}

/// The blocked hours a week and the expired share of some weeks; `None` when a
/// week list is empty or none of its weeks has a finished, priced window. The
/// share divides by the finished windows' offer, as the page's Expired KPI and
/// the Weeks page do; a running window has expired nothing yet, so its offer is
/// not in the denominator either.
fn week_averages(
    weeks: &[&OverviewWeek],
    money: &BTreeMap<DateTime<Utc>, WindowMoney>,
    offered_finished_by_week: &BTreeMap<DateTime<Utc>, f64>,
) -> Option<(f64, f64)> {
    if weeks.is_empty() {
        return None;
    }
    let mut blocked = 0.0;
    let mut offered = 0.0;
    let mut expired = 0.0;
    for week in weeks {
        blocked += week.blocked_hours;
        if let Some(week_money) = money.get(&week.week) {
            expired += week_money.expired;
        }
        if let Some(value) = offered_finished_by_week.get(&week.week) {
            offered += value;
        }
    }
    if offered <= 0.0 {
        return None;
    }
    Some((blocked / weeks.len() as f64, expired / offered * 100.0))
}

/// 4. The account with the most full weeks.
fn finding_full<Tz: TimeZone + Copy>(ctx: &Ctx<Tz>, finished: &[AccountWeek]) -> Option<String> {
    let mut fullest: Option<(&crate::store::Account, u32, u32)> = None;
    for account in ctx.accounts {
        let reference = AccountRef::of(account);
        let total = finished
            .iter()
            .filter(|week| week.account == reference)
            .count() as u32;
        let full = finished
            .iter()
            .filter(|week| week.account == reference && week.used >= 100.0)
            .count() as u32;
        if full == 0 {
            continue;
        }
        if fullest.is_none_or(|(_, best, _)| full > best) {
            fullest = Some((account, full, total));
        }
    }
    let (account, full, total) = fullest?;
    let noun = if total == 1 { "week" } else { "weeks" };
    Some(format!(
        "{} was full in {full} of {total} {noun}.",
        account.abbr
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    use tempfile::tempdir;

    use crate::history::HistoryDir;
    use crate::stats::tests::{all, append_codex_records, tiny, utc};
    use crate::stats::RangeKey;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.001
    }

    /// The plan's range: 2 Nov .. 16 Nov.
    fn two_weeks() -> Range {
        Range {
            from: utc("2026-11-02T00:00:00Z"),
            to: utc("2026-11-16T00:00:00Z"),
        }
    }

    fn week<'a>(page: &'a Overview, start: &str) -> &'a OverviewWeek {
        page.weeks
            .iter()
            .find(|week| week.week == utc(start))
            .unwrap_or_else(|| panic!("the week of {start}"))
    }

    /// One company's blocked hours as the page's KPI shows them.
    fn blocked(page: &Overview, company: Company) -> f64 {
        page.kpis
            .blocked_by_company
            .iter()
            .find(|entry| entry.company == company)
            .map(|entry| entry.hours)
            .unwrap_or(0.0)
    }

    #[test]
    fn the_totals() {
        let tiny = tiny();
        let page = overview_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();

        assert!(close(page.kpis.used, 120.000), "used {}", page.kpis.used);
        assert!(close(page.kpis.paid, 147.692), "paid {}", page.kpis.paid);
        assert!(
            close(page.kpis.expired, 27.692),
            "expired {}",
            page.kpis.expired
        );
        assert_eq!(
            page.kpis.blocked_by_company,
            vec![BlockedByCompany {
                company: Company::Anthropic,
                hours: 2.0,
            }],
            "one entry per company with working hours, Anthropic first"
        );
        assert_eq!(page.kpis.avoidable_hours, 2.0);
        assert_eq!(page.kpis.switches.user, 1);
        assert_eq!(page.kpis.switches.cli, 0);
        assert_eq!(page.kpis.switches.auto, 1);
        assert_eq!(page.kpis.switches.agent, 1);
        assert_eq!(page.kpis.switches.external, 0);
        assert!(page.without_price.is_empty());
    }

    #[test]
    fn expired_by_account() {
        let tiny = tiny();
        let page = overview_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();

        let split = &page.kpis.expired_by_account;
        assert_eq!(split.len(), 2);
        assert_eq!(split[0].0, tiny.ac().id);
        assert!(close(split[0].1, 19.385), "AC {}", split[0].1);
        assert_eq!(split[1].0, tiny.lb().id);
        assert!(close(split[1].1, 8.308), "LB {}", split[1].1);
    }

    #[test]
    fn per_week() {
        let tiny = tiny();
        let page = overview_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();

        let first = week(&page, "2026-11-02T00:00:00Z");
        assert!(
            close(first.expired_share.unwrap(), 21.875),
            "W1 share {:?}",
            first.expired_share
        );
        let lb = first
            .accounts
            .iter()
            .find(|account| account.id == tiny.lb().id)
            .expect("LB's W1");
        assert_eq!(lb.used_percent, 100.0);
        let ac = first
            .accounts
            .iter()
            .find(|account| account.id == tiny.ac().id)
            .expect("AC's W1");
        assert_eq!(ac.used_percent, 50.0);

        let second = week(&page, "2026-11-09T00:00:00Z");
        assert!(
            close(second.expired_share.unwrap(), 15.625),
            "W2 share {:?}",
            second.expired_share
        );
        assert_eq!(first.blocked_hours, 2.0);
        assert_eq!(second.blocked_hours, 0.0);
    }

    #[test]
    fn projects_per_week() {
        let tiny = tiny();
        let page = overview_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();

        let first = &week(&page, "2026-11-02T00:00:00Z").projects;
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].0, "atlas");
        assert!(close(first[0].1, 41.538), "atlas W1 {}", first[0].1);
        assert_eq!(first[1].0, "acme-kb");
        assert!(close(first[1].1, 16.154), "acme-kb W1 {}", first[1].1);

        let second = &week(&page, "2026-11-09T00:00:00Z").projects;
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].0, "atlas");
        assert!(close(second[0].1, 62.308), "atlas W2 {}", second[0].1);
    }

    /// A token in the first window of a week that a reset split in two is
    /// attributed to that week: the token of 3 Nov lies in the 2 Nov .. 5 Nov
    /// 12:00 window, and its subscription value is the week's Atlas bar.
    #[test]
    fn a_token_in_the_first_window_of_a_reset_week_is_counted() {
        let tiny = tiny();
        let dir = tempdir().expect("a temp history");
        let history = HistoryDir::at(dir.path(), "atlas");
        history
            .append(&Event {
                t: utc("2026-11-02T08:00:00Z"),
                kind: EventKind::Live {
                    account: Some(tiny.lb_ref()),
                },
            })
            .expect("LB live");
        history
            .append_many(&[
                WindowRecord {
                    account: tiny.lb_ref(),
                    k: crate::api::LimitKind::WeeklyAll,
                    m: None,
                    start: Some(utc("2026-11-02T00:00:00Z")),
                    end: utc("2026-11-05T12:00:00Z"),
                    final_percent: 62.0,
                    lost: None,
                    last_sample: utc("2026-11-05T11:58:00Z"),
                    plan: Some("Max".to_string()),
                    uncertain: false,
                    reset: true,
                    from: None,
                },
                WindowRecord {
                    account: tiny.lb_ref(),
                    k: crate::api::LimitKind::WeeklyAll,
                    m: None,
                    start: Some(utc("2026-11-05T12:00:00Z")),
                    end: utc("2026-11-09T12:00:00Z"),
                    final_percent: 30.0,
                    lost: Some(70.0),
                    last_sample: utc("2026-11-09T11:58:00Z"),
                    plan: Some("Max".to_string()),
                    uncertain: false,
                    reset: false,
                    from: Some(0.0),
                },
            ])
            .expect("the two windows of the reset week");
        history
            .append(&TokenRecord {
                t: utc("2026-11-03T10:00:00Z"),
                minutes: 60,
                session: "s0".to_string(),
                cwd: "/home/sam/projects/atlas/engine".to_string(),
                project: crate::project::ProjectKey::Repo("github.com/sam/atlas".to_string()),
                model: "claude-opus-5-5".to_string(),
                input: 0,
                out: 1_000_000,
                cw: 0,
                cr: 0,
                answers: 1,
                agent_answers: 0,
            })
            .expect("the token in the first window");
        let ctx = Ctx {
            history: &history,
            ..tiny.ctx()
        };

        // The range starts after the token and before the first window's
        // midpoint; the whole week counts, so the token counts too.
        let page = overview_in(
            &ctx,
            &Range {
                from: utc("2026-11-03T12:00:00Z"),
                to: utc("2026-11-21T00:00:00Z"),
            },
            &all(),
        )
        .unwrap();
        let first = week(&page, "2026-11-02T00:00:00Z");
        assert_eq!(
            first.projects.len(),
            1,
            "the token of 3 Nov is attributed to the week: {:?}",
            first.projects
        );
        assert_eq!(first.projects[0].0, "atlas");
        // Under R5 both windows (62 % reset + 30 % ordinary = 92 %) form one
        // paid period, and this sole priced record carries its whole Used money.
        assert!(
            close(first.projects[0].1, 41.538_461_5 * 0.92),
            "the token's share of the period's 92 %: {}",
            first.projects[0].1
        );
    }

    /// The week's project bars follow the host filter: vega has none of atlas's
    /// records, so its week has no project bar.
    #[test]
    fn projects_per_week_follow_the_host_filter() {
        let tiny = tiny();
        let query = Query {
            range: RangeKey::All,
            accounts: Vec::new(),
            host: Some("vega".to_string()),
        };

        let page = overview_in(&tiny.ctx(), &two_weeks(), &query).unwrap();

        for week in &page.weeks {
            assert!(
                week.projects.is_empty(),
                "vega has no project bar: {:#?}",
                week.projects
            );
        }
    }

    #[test]
    fn findings_are_worded_exactly() {
        let tiny = tiny();
        let page = overview_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();

        assert!(
            page.findings
                .iter()
                .any(|text| text == "AC is where most money expired: 19 EUR in 2 weeks."),
            "findings: {:#?}",
            page.findings
        );
        assert!(
            page.findings
                .iter()
                .any(|text| text == "LB was full in 1 of 2 weeks."),
            "findings: {:#?}",
            page.findings
        );
        assert!(
            page.findings.iter().any(|text| text
                == "You were blocked 2h in 2 weeks; 2h of them while other quota expired."),
            "findings: {:#?}",
            page.findings
        );
        assert_eq!(page.findings.len(), 3, "findings: {:#?}", page.findings);
    }

    /// A sentence that counts one week says "week", not "weeks".
    #[test]
    fn a_sentence_counting_one_week_is_singular() {
        let tiny = tiny();
        let one_week = Range {
            from: utc("2026-11-02T00:00:00Z"),
            to: utc("2026-11-09T00:00:00Z"),
        };
        let page = overview_in(&tiny.ctx(), &one_week, &all()).unwrap();

        assert!(
            page.findings
                .iter()
                .any(|text| text == "AC is where most money expired: 16 EUR in 1 week."),
            "findings: {:#?}",
            page.findings
        );
        assert!(
            page.findings
                .iter()
                .any(|text| text == "LB was full in 1 of 1 week."),
            "findings: {:#?}",
            page.findings
        );
    }

    #[test]
    fn an_account_without_a_price_is_left_out_and_named() {
        let mut tiny = tiny();
        let ac_id = tiny.ac().id.clone();
        tiny.accounts[1].price = None;

        let page = overview_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        assert!(close(page.kpis.used, 74.769), "used {}", page.kpis.used);
        assert_eq!(page.without_price, vec![ac_id]);
        let first = week(&page, "2026-11-02T00:00:00Z");
        let ac = first
            .accounts
            .iter()
            .find(|account| account.id == tiny.ac().id)
            .expect("AC's W1");
        assert_eq!(ac.used, None);
        assert_eq!(ac.expired, None);
    }

    #[test]
    fn marks_name_added_accounts() {
        let tiny = tiny();
        tiny.history
            .append(&Event {
                t: utc("2026-11-05T00:00:00Z"),
                kind: EventKind::AccountAdded {
                    account: tiny.ac_ref(),
                    plan: Some("Team Premium".to_string()),
                },
            })
            .expect("AC added");

        let page = overview_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        let mark = page
            .marks
            .iter()
            .find(|mark| mark.label == "AC added")
            .expect("AC's mark");
        assert_eq!(mark.at, utc("2026-11-05T00:00:00Z"));
    }

    /// The history counts the running weeks: the calendar week that holds now
    /// has LB's and AC's running windows as account weeks, with the use so far
    /// and nothing expired (R5). This is the 1.3 test
    /// `the_history_does_not_count_a_running_window` under the new rule.
    #[test]
    fn the_history_counts_a_running_window() {
        let tiny = tiny();
        let this_week = Range {
            from: utc("2026-11-16T00:00:00Z"),
            to: tiny.now,
        };
        let page = overview_in(&tiny.ctx(), &this_week, &all()).unwrap();

        let lb_week = 180.0 * 12.0 / 52.0;
        let ac_week = 140.0 * 12.0 / 52.0;
        assert!(
            close(page.kpis.used, 0.30 * lb_week + 0.40 * ac_week),
            "the use so far of both windows: {}",
            page.kpis.used
        );
        assert!(
            close(page.kpis.paid, lb_week + ac_week),
            "each running window offers its week: {}",
            page.kpis.paid
        );
        assert_eq!(page.kpis.expired, 0.0, "a running window expires nothing");
        assert!(
            close(page.kpis.used_percent.expect("priced weeks"), 34.375),
            "used share {:?}",
            page.kpis.used_percent
        );
        // Both windows run and neither has expired anything, so no finished
        // window has offered money: the Expired share is `None`, not 0 (the
        // Weeks page's rule). The Used share still divides by both running
        // windows' week price, as `34.375` above shows.
        assert_eq!(
            page.kpis.expired_percent, None,
            "no finished window offers anything: {:?}",
            page.kpis.expired_percent
        );
        assert_eq!(page.weeks.len(), 1);
        let holding = week(&page, "2026-11-16T00:00:00Z");
        assert!(holding.running, "the week that holds now is 'so far'");
        assert_eq!(
            holding.expired_share, None,
            "the week's only windows run, so it has no expired share: {:?}",
            holding.expired_share
        );
        assert_eq!(holding.accounts.len(), 2, "{:?}", holding.accounts);
        assert!(page.without_price.is_empty());
        assert!(
            page.findings
                .iter()
                .all(|text| !text.contains("full in") && !text.contains("money expired")),
            "no finding calls the running use expired: {:#?}",
            page.findings
        );
    }

    /// The figures row counts the running windows (R5): LB's and AC's weekly
    /// windows still running at `ctx.now` are the holding week's account weeks
    /// with their use so far; Expired is the same as it was without them,
    /// because a running window expires nothing. This test names the fixture's
    /// two accounts, LB and AC.
    #[test]
    fn the_figures_row_counts_running_windows() {
        let tiny = tiny();
        let this_week = Range {
            from: utc("2026-11-16T00:00:00Z"),
            to: tiny.now,
        };
        // The same finished windows without today's readings: no window runs.
        let dir = tempdir().expect("a temp history");
        let history = HistoryDir::at(dir.path(), "atlas");
        history
            .append_many(&tiny.windows)
            .expect("the finished windows");
        let without_running = Ctx {
            history: &history,
            ..tiny.ctx()
        };

        let before = overview_in(&without_running, &this_week, &all()).unwrap();
        let page = overview_in(&tiny.ctx(), &this_week, &all()).unwrap();

        let lb_week = 180.0 * 12.0 / 52.0;
        let ac_week = 140.0 * 12.0 / 52.0;
        assert_eq!(before.kpis.used, 0.0, "no window runs in that history");
        assert!(
            close(page.kpis.used, 0.30 * lb_week + 0.40 * ac_week),
            "the running windows' use so far: {}",
            page.kpis.used
        );
        assert!(
            close(page.kpis.paid, lb_week + ac_week),
            "each running window offers its week: {}",
            page.kpis.paid
        );
        assert!(
            close(page.kpis.expired, before.kpis.expired),
            "Expired does not change because of a running window: {} vs {}",
            page.kpis.expired,
            before.kpis.expired
        );
        let holding = week(&page, "2026-11-16T00:00:00Z");
        assert!(holding.running, "the week that holds now is 'so far'");
        assert_eq!(holding.accounts.len(), 2, "{:?}", holding.accounts);
    }

    /// Two accounts added and auto-burn switched on in one calendar week are
    /// one mark at the first of them, so their labels never print on top of
    /// each other; a mark of another week stays its own.
    #[test]
    fn marks_of_one_week_are_one_label() {
        let tiny = tiny();
        tiny.history
            .append_many(&[
                Event {
                    t: utc("2026-11-04T09:00:00Z"),
                    kind: EventKind::AccountAdded {
                        account: tiny.lb_ref(),
                        plan: Some("Max".to_string()),
                    },
                },
                Event {
                    t: utc("2026-11-04T09:03:00Z"),
                    kind: EventKind::AccountAdded {
                        account: tiny.ac_ref(),
                        plan: Some("Team Premium".to_string()),
                    },
                },
                Event {
                    t: utc("2026-11-06T17:00:00Z"),
                    kind: EventKind::AutoBurnSet { on: true },
                },
                Event {
                    t: utc("2026-11-10T08:00:00Z"),
                    kind: EventKind::AutoBurnSet { on: false },
                },
            ])
            .expect("the marked events");

        let page = overview_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        assert_eq!(
            page.marks,
            vec![
                Mark {
                    at: utc("2026-11-04T09:00:00Z"),
                    label: "LB, AC added · auto-burn on".to_string(),
                },
                Mark {
                    at: utc("2026-11-10T08:00:00Z"),
                    label: "auto-burn off".to_string(),
                },
            ]
        );
    }

    /// An October range has history in none of its calendar weeks: every week
    /// is shown with no account and no blocked hour.
    #[test]
    fn a_range_without_history_has_weeks_without_accounts() {
        let tiny = tiny();
        let october = Range {
            from: utc("2026-10-01T00:00:00Z"),
            to: utc("2026-11-01T00:00:00Z"),
        };
        let page = overview_in(&tiny.ctx(), &october, &all()).unwrap();

        assert_eq!(page.weeks.len(), 5, "the calendar weeks of October");
        for week in &page.weeks {
            assert!(week.accounts.is_empty(), "{} has accounts", week.week);
            assert_eq!(week.blocked_hours, 0.0);
            assert_eq!(week.expired_share, None);
        }
        assert_eq!(page.kpis.used, 0.0);
        assert_eq!(page.kpis.paid, 0.0);
        assert_eq!(page.kpis.expired, 0.0);
        assert!(page.kpis.expired_by_account.is_empty());
        assert!(
            page.kpis.blocked_by_company.is_empty(),
            "a range with no work has no working hours and no company entry"
        );
        assert_eq!(page.kpis.avoidable_hours, 0.0);
        assert_eq!(page.kpis.switches, SwitchCounts::default());
        assert_eq!(page.kpis.switch_cost_percent_of_window, None);
        assert!(page.without_price.is_empty());
        assert!(page.marks.is_empty());
        assert!(page.findings.is_empty());
    }

    #[test]
    fn switches_of_one_host() {
        let tiny = tiny();
        let query = Query {
            range: RangeKey::All,
            accounts: Vec::new(),
            host: Some("vega".to_string()),
        };
        let page = overview_in(&tiny.ctx(), &two_weeks(), &query).unwrap();

        assert_eq!(page.kpis.switches, SwitchCounts::default());
    }

    /// Money is written as `crates/app/ui/common.js`'s `money` writes it.
    #[test]
    fn money_text_follows_the_page() {
        assert_eq!(money_text(8.308, "EUR"), "8.31 EUR");
        assert_eq!(money_text(19.385, "EUR"), "19 EUR");
        assert_eq!(money_text(1204.4, "EUR"), "1,204 EUR");
    }

    /// Auto-burn that was switched off again inside the range has no sentence:
    /// only a switch that stayed on for a full week on each side does.
    #[test]
    fn auto_burn_off_inside_the_range_removes_the_sentence() {
        let tiny = tiny();
        tiny.history
            .append_many(&[
                Event {
                    t: utc("2026-11-09T12:00:00Z"),
                    kind: EventKind::AutoBurnSet { on: true },
                },
                Event {
                    t: utc("2026-11-11T12:00:00Z"),
                    kind: EventKind::AutoBurnSet { on: false },
                },
            ])
            .expect("auto-burn on and off");
        let three_weeks = Range {
            from: utc("2026-11-02T00:00:00Z"),
            to: utc("2026-11-23T00:00:00Z"),
        };
        let page = overview_in(&tiny.ctx(), &three_weeks, &all()).unwrap();

        assert!(
            page.findings
                .iter()
                .all(|text| !text.starts_with("Since auto-burn")),
            "findings: {:#?}",
            page.findings
        );
    }

    // ---- proof tests of the review ----

    use crate::api::LimitKind;
    use crate::history::WindowRecord;

    /// One finished weekly window of an account.
    fn window(
        account: &crate::history::AccountRef,
        start: &str,
        end: &str,
        final_percent: f64,
    ) -> WindowRecord {
        WindowRecord {
            account: account.clone(),
            k: LimitKind::WeeklyAll,
            m: None,
            start: Some(utc(start)),
            end: utc(end),
            final_percent,
            lost: Some((100.0 - final_percent).max(0.0)),
            last_sample: utc(end) - Duration::minutes(1),
            plan: None,
            uncertain: false,
            reset: false,
            from: None,
        }
    }

    /// A window that ended above 100 %: nothing expired in it, so the page
    /// must not show a negative expired money, percent or share.
    #[test]
    fn a_window_above_100_percent_expired_nothing() {
        let tiny = tiny();
        tiny.history
            .append(&window(
                &tiny.lb_ref(),
                "2026-11-02T17:00:00Z",
                "2026-11-09T17:00:00Z",
                105.0,
            ))
            .expect("LB's window at 105 %");
        let page = overview_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();

        for week in &page.weeks {
            assert!(
                week.expired_share.is_none_or(|share| share >= 0.0),
                "the share {:?} of the week",
                week.expired_share
            );
            for account in &week.accounts {
                assert!(
                    account.expired_percent >= 0.0,
                    "{} expired {} %",
                    account.id,
                    account.expired_percent
                );
                if let Some(expired) = account.expired {
                    assert!(expired >= 0.0, "{} expired {expired}", account.id);
                }
            }
        }
    }

    /// A week that a reset split into two windows counts both windows' use:
    /// 62 % from 0, a reset, then 30 % from 0 → the week used 92 %. Its expired
    /// part is the last window's `lost` (70 %), never the reset window's unused
    /// part (the reset gave that quota back). The page's percentages count each
    /// offered window (see `the_overview_percentages_are_shares_of_the_offered_weeks`),
    /// so this week is 46 % used and 35 % expired of the two weeks it offered.
    /// Every window's `lost` counts; the reset window has none.
    #[test]
    fn used_counts_every_window_of_a_week_with_a_reset() {
        let tiny = tiny();
        let dir = tempdir().expect("a temp history");
        let history = HistoryDir::at(dir.path(), "atlas");
        history
            .append_many(&[
                WindowRecord {
                    account: tiny.lb_ref(),
                    k: LimitKind::WeeklyAll,
                    m: None,
                    start: Some(utc("2026-11-02T00:00:00Z")),
                    end: utc("2026-11-05T12:00:00Z"),
                    final_percent: 62.0,
                    lost: None,
                    last_sample: utc("2026-11-05T11:58:00Z"),
                    plan: Some("Max".to_string()),
                    uncertain: false,
                    reset: true,
                    from: None,
                },
                WindowRecord {
                    account: tiny.lb_ref(),
                    k: LimitKind::WeeklyAll,
                    m: None,
                    start: Some(utc("2026-11-05T12:00:00Z")),
                    end: utc("2026-11-09T12:00:00Z"),
                    final_percent: 30.0,
                    lost: Some(70.0),
                    last_sample: utc("2026-11-09T11:58:00Z"),
                    plan: Some("Max".to_string()),
                    uncertain: false,
                    reset: false,
                    from: Some(0.0),
                },
            ])
            .expect("the two windows of the reset week");
        let ctx = Ctx {
            history: &history,
            ..tiny.ctx()
        };

        let page = overview_in(&ctx, &two_weeks(), &all()).unwrap();
        let first = week(&page, "2026-11-02T00:00:00Z");
        let lb = first
            .accounts
            .iter()
            .find(|account| account.id == tiny.lb().id)
            .expect("LB's week");
        assert_eq!(lb.used_percent, 92.0, "62 % then 30 % from 0");
        assert_eq!(
            lb.expired_percent, 70.0,
            "every window's lost; the reset window has none"
        );
        let weekly = tiny.lb().price.expect("LB's price") * 12.0 / 52.0;
        assert!(
            close(lb.used.expect("LB's price"), 0.92 * weekly),
            "used money {}",
            lb.used.unwrap()
        );
        assert!(
            close(lb.expired.expect("LB's price"), 0.70 * weekly),
            "expired money {}",
            lb.expired.unwrap()
        );
        assert!(
            close(page.kpis.used, 0.92 * weekly),
            "used {}",
            page.kpis.used
        );
        assert!(
            close(page.kpis.paid, weekly),
            "paid {}: one week's price, not two",
            page.kpis.paid
        );
        assert!(
            close(page.kpis.used_percent.expect("a priced week"), 46.0),
            "the two offered windows: {:?}",
            page.kpis.used_percent
        );
        assert!(
            close(page.kpis.expired_percent.expect("a priced week"), 35.0),
            "the two offered windows: {:?}",
            page.kpis.expired_percent
        );
    }

    /// Used and Expired are shares of the offered weeks. Every finished weekly
    /// window offers one week of its account's price; a week that a reset split
    /// offers each of its windows. Used is the weeks' use (Σ final − from),
    /// expired is every window's lost, and the rest is still open, so
    /// used + expired + still open make 100 % of the windows counted. With one
    /// window per week this is the mock-up's `used / paid` and `expired / paid`.
    #[test]
    fn the_overview_percentages_are_shares_of_the_offered_weeks() {
        let tiny = tiny();
        let page = overview_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();

        let used = page.kpis.used_percent.expect("the weeks have prices");
        let expired = page.kpis.expired_percent.expect("the weeks have prices");
        assert!(close(used, 81.25), "used {used}");
        assert!(close(expired, 18.75), "expired {expired}");
        assert!(
            close(used + expired, 100.0),
            "used + expired = {}",
            used + expired
        );
        assert_eq!(page.kpis.weeks, 2, "the range's two calendar weeks");
        assert_eq!(
            page.kpis.switches_total, 3,
            "you 1 · cli 0 · auto-burn 1 · agents 1 · external 0"
        );
    }

    /// The Blocked sub-line's number: the hours of the calendar weeks before the
    /// week the last account added in the range was added. AC was added on
    /// 12 Nov; the 2 h block of 7 Nov lies in the week before it.
    #[test]
    fn the_blocked_hours_before_the_last_added_account() {
        let tiny = tiny();
        tiny.history
            .append(&Event {
                t: utc("2026-11-12T00:00:00Z"),
                kind: EventKind::AccountAdded {
                    account: tiny.ac_ref(),
                    plan: Some("Team Premium".to_string()),
                },
            })
            .expect("AC added");

        let page = overview_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        let before = page
            .kpis
            .blocked_before_added
            .expect("AC was added in the range");
        assert_eq!(before.name, tiny.ac().abbr);
        assert!(
            close(before.hours, 2.0),
            "the hours before AC: {}",
            before.hours
        );
    }

    /// The hours the page shows are the hours its weeks show: every calendar
    /// week of the range is on the page, so the blocked hours of all of them
    /// add up to the KPI.
    #[test]
    fn the_blocked_hours_of_the_page_add_up() {
        let tiny = tiny();
        // A range that starts inside the week of the block: that week holds
        // no finished window of the range, but it is on the page.
        let range = Range {
            from: utc("2026-11-07T00:00:00Z"),
            to: utc("2026-11-16T00:00:00Z"),
        };
        let page = overview_in(&tiny.ctx(), &range, &all()).unwrap();

        let shown: f64 = page.weeks.iter().map(|week| week.blocked_hours).sum();
        assert!(
            close(shown, blocked(&page, Company::Anthropic)),
            "the weeks show {shown} hours, the page says {} hours",
            blocked(&page, Company::Anthropic)
        );
    }

    /// A range without a block has no hours; the page must not show a
    /// negative zero.
    #[test]
    fn the_hours_of_a_range_without_a_block_are_not_negative() {
        let tiny = tiny();
        let october = Range {
            from: utc("2026-10-01T00:00:00Z"),
            to: utc("2026-11-01T00:00:00Z"),
        };
        let page = overview_in(&tiny.ctx(), &october, &all()).unwrap();

        assert!(
            page.kpis
                .blocked_by_company
                .iter()
                .all(|entry| entry.hours.is_sign_positive()),
            "blocked hours {:?}",
            page.kpis.blocked_by_company
        );
        assert!(
            page.kpis.avoidable_hours.is_sign_positive(),
            "avoidable hours {}",
            page.kpis.avoidable_hours
        );
    }

    /// No Anthropic entry in `blocked_by_company` means there is no blocked
    /// finding to show, not a finding of 0 h (review, 1.3.0).
    #[test]
    fn a_missing_anthropic_blocked_entry_has_no_finding() {
        let tiny = tiny();
        let october = Range {
            from: utc("2026-10-01T00:00:00Z"),
            to: utc("2026-11-01T00:00:00Z"),
        };
        let page = overview_in(&tiny.ctx(), &october, &all()).unwrap();
        assert!(
            page.kpis
                .blocked_by_company
                .iter()
                .all(|entry| entry.company != Company::Anthropic),
            "the range has no Anthropic blocked hours: {:?}",
            page.kpis.blocked_by_company
        );
        assert_eq!(finding_blocked(&page.kpis, &page.weeks), None);
    }

    /// P-2 counts an OpenAI subscription's finished week as an account week, so
    /// the Codex week joins the page as a row without a price; every Claude
    /// figure stays what it was.
    #[test]
    fn provider_records_add_a_provider_week_but_change_no_claude_figure() {
        let without = tiny();
        let with = tiny();
        append_codex_records(&with.history, utc("2026-11-14T09:00:00Z"));

        let before = overview_in(&without.ctx(), &two_weeks(), &all()).expect("the overview");
        let mut after = overview_in(&with.ctx(), &two_weeks(), &all()).expect("the overview");
        let provider_row = after
            .weeks
            .iter_mut()
            .find_map(|week| {
                let index = week
                    .accounts
                    .iter()
                    .position(|row| row.id == "0f3a6c2e-7b1d-4e9a-8c5f-2d4b6a8e0c13")?;
                Some(week.accounts.remove(index))
            })
            .expect("the Codex week is an account week on the page");
        assert_eq!(provider_row.used_percent, 12.0);
        assert_eq!(provider_row.used, None, "the subscription has no price");
        assert_eq!(provider_row.expired, None);

        assert_eq!(
            after, before,
            "a Codex record changed a Claude figure of the overview"
        );
    }

    /// A window that ended above 100 % used more than it was offered. Its whole
    /// use counts in the used share, so the two shares the page shows pass
    /// 100 % together (here 82.7 % + 18.8 %): nothing is cut, and the rule on
    /// `Kpis::used_percent` says so.
    #[test]
    fn a_window_above_100_percent_counts_its_whole_use_in_the_used_share() {
        let tiny = tiny();
        tiny.history
            .append(&window(
                &tiny.lb_ref(),
                "2026-11-02T17:00:00Z",
                "2026-11-09T17:00:00Z",
                105.0,
            ))
            .expect("LB's window at 105 %");
        let page = overview_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();

        let used = page.kpis.used_percent.expect("the weeks have prices");
        let expired = page.kpis.expired_percent.expect("the weeks have prices");
        assert!(close(used, 82.65625), "the used share: {used} %");
        assert!(close(expired, 18.75), "the expired share: {expired} %");
        assert!(
            used + expired > 100.0,
            "the whole use counts, nothing is cut"
        );
    }

    /// The KPI's expired share and the "Share that expired, per week" chart's
    /// share of the same week follow one rule: the expired money over the money
    /// the week's windows offered. A week a reset split offers two windows, so
    /// both say 35 % (70 % of one window over two).
    #[test]
    fn the_overview_share_and_the_weeks_own_share_are_the_same_number() {
        let tiny = tiny();
        let dir = tempdir().expect("a temp history");
        let history = HistoryDir::at(dir.path(), "atlas");
        history
            .append_many(&[
                WindowRecord {
                    account: tiny.lb_ref(),
                    k: LimitKind::WeeklyAll,
                    m: None,
                    start: Some(utc("2026-11-02T00:00:00Z")),
                    end: utc("2026-11-05T12:00:00Z"),
                    final_percent: 62.0,
                    lost: None,
                    last_sample: utc("2026-11-05T11:58:00Z"),
                    plan: Some("Max".to_string()),
                    uncertain: false,
                    reset: true,
                    from: None,
                },
                WindowRecord {
                    account: tiny.lb_ref(),
                    k: LimitKind::WeeklyAll,
                    m: None,
                    start: Some(utc("2026-11-05T12:00:00Z")),
                    end: utc("2026-11-09T12:00:00Z"),
                    final_percent: 30.0,
                    lost: Some(70.0),
                    last_sample: utc("2026-11-09T11:58:00Z"),
                    plan: Some("Max".to_string()),
                    uncertain: false,
                    reset: false,
                    from: Some(0.0),
                },
            ])
            .expect("the two windows of the reset week");
        let ctx = Ctx {
            history: &history,
            ..tiny.ctx()
        };
        let one_week = Range {
            from: utc("2026-11-02T00:00:00Z"),
            to: utc("2026-11-09T00:00:00Z"),
        };

        let page = overview_in(&ctx, &one_week, &all()).unwrap();
        let first = week(&page, "2026-11-02T00:00:00Z");
        let kpi = page.kpis.expired_percent.expect("the week has a price");
        let own = first.expired_share.expect("the week has a price");
        assert!(close(kpi, 35.0), "the KPI's expired share: {kpi} %");
        assert!(
            close(kpi, own),
            "the KPI says {kpi} %, the week's own share says {own} %"
        );
    }

    /// The Expired share divides by the finished windows' offer, as the Weeks
    /// page's own summary does, also when the week holds a running window: LB's
    /// finished window of 16..18 Nov offers one week, LB's running window and
    /// AC's running one offer none of the Expired denominator. So the Overview's
    /// KPI, the week's own share and `weeks.rs`'s summary all say 30 %; before
    /// this fix the Overview divided by all three windows and said 10 %.
    #[test]
    fn the_overview_and_the_weeks_page_agree_on_the_expired_share_of_a_running_week() {
        let tiny = tiny();
        tiny.history
            .append(&window(
                &tiny.lb_ref(),
                "2026-11-16T12:00:00Z",
                "2026-11-18T12:00:00Z",
                70.0,
            ))
            .expect("LB's finished window in the running week");
        let this_week = Range {
            from: utc("2026-11-16T00:00:00Z"),
            to: tiny.now,
        };

        let page = overview_in(&tiny.ctx(), &this_week, &all()).unwrap();
        let holding = week(&page, "2026-11-16T00:00:00Z");
        assert!(holding.running, "the week holds now");
        let expired = page
            .kpis
            .expired_percent
            .expect("a finished window has a price");
        let own = holding
            .expired_share
            .expect("a finished window has a price");
        assert!(close(expired, 30.0), "the Overview's share: {expired} %");
        assert!(
            close(expired, own),
            "the KPI says {expired} %, the week's own share says {own} %"
        );
    }
}
