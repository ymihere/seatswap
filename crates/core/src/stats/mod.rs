//! The statistics pages (R1–R15): what the history, the prices and the
//! projects mean for a chosen range. Everything here only reads.

use std::cell::RefCell;
use std::collections::BTreeMap;

use chrono::{
    DateTime, Datelike, Duration, FixedOffset, MappedLocalTime, NaiveDate, NaiveDateTime, TimeZone,
    Timelike, Utc,
};
use serde::{Deserialize, Serialize};

#[cfg(test)]
use crate::api::LimitKind;
use crate::history::{
    AccountRef, Event, EventKind, HistoryDir, HistoryError, Hosts, Range, Record, Sample,
    SessionRecord, TokenRecord, UpRecord, WindowRecord,
};
#[cfg(test)]
use crate::history::{By, Hosted};
use crate::live_sessions::Values;
#[cfg(test)]
use crate::money::Valuer;
use crate::money::{Fx, MoneyError, Prices, Valued};
use crate::projects::{Projects, ProjectsLogRecord};
use crate::store::{Account, ProviderSubscription, Settings};

pub mod activity;
pub mod blocked;
pub mod book;
#[cfg(any(test, feature = "fixtures"))]
pub mod fixture;
pub mod forecast;
pub mod ledger;
pub mod overview;
pub mod plans;
pub mod projects;
pub mod subscriptions;

#[derive(Debug, thiserror::Error)]
pub enum StatsError {
    #[error(transparent)]
    History(#[from] HistoryError),
    #[error(transparent)]
    Money(#[from] MoneyError),
    /// A value the statistics cannot compute; the text says what is missing.
    #[error("{0}")]
    Message(String),
}

pub(crate) use crate::history::keep_warnings;

/// Add `next` to a value that may not exist yet, through [`Values::sum`].
#[cfg(test)]
pub(crate) fn add_opt_value(current: &mut Option<Values>, next: &Values) {
    let sum = match current {
        Some(current) => Values::sum(&[current, next]),
        None => next.clone(),
    };
    *current = Some(sum);
}

/// One half's value when it is full, else `None` with the half's reason. A
/// share, ratio or percent is computed only from halves that are not partial
/// (R3): a partial half is a known lower bound, and a quotient of a lower bound
/// is not a figure. An amount on its own may stay partial and is drawn "≥".
///
/// The one exception is a share of an API value: it divides the priced part of
/// a part by the priced part of the whole ([`priced_api`]), so priced work keeps
/// its share when other work has no price.
pub(crate) fn full_half(
    value: Option<f64>,
    partial: bool,
    missing: Option<&str>,
) -> (Option<f64>, Option<String>) {
    if partial || value.is_none() {
        (None, missing.map(str::to_string))
    } else {
        (value, None)
    }
}

/// The priced API part of a value: its known API value, whether or not some of
/// its records have no price (R3). A share of an API value divides this part of
/// a part by this part of the whole, so a missing price hides only the work it
/// belongs to, never the rest. `None` when the value has no priced API part at
/// all. A whole whose priced part is `None` or 0 gives no shares.
pub(crate) fn priced_api(values: &Values) -> Option<f64> {
    values.api
}

/// The range switch of the statistics area (R11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RangeKey {
    ThisWeek,
    LastWeek,
    Weeks5,
    Weeks13,
    Weeks52,
    All,
}

/// What the statistics pages ask for: a range, account ids and one host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Query {
    pub range: RangeKey,
    /// Account ids; empty = all.
    pub accounts: Vec<String>,
    /// One host, or every host when `None`.
    pub host: Option<String>,
}

/// Everything a page reads: the history, the store's accounts and settings, the
/// prices, the projects and the local zone the pages are shown in.
#[derive(Clone, Copy)]
pub struct Ctx<'a, Tz: TimeZone + Copy = FixedOffset> {
    pub history: &'a HistoryDir,
    pub accounts: &'a [Account],
    /// The provider subscriptions `accounts.json` stores beside the accounts
    /// (decision P-2 1): their prices and looks, and the OpenAI logins a record
    /// may belong to.
    pub provider_subscriptions: &'a [ProviderSubscription],
    pub settings: &'a Settings,
    pub prices: &'a Prices,
    pub fx: &'a Fx,
    pub projects: &'a Projects,
    /// The history read warnings of the page's reads (spec §1.2). The app
    /// prints the new ones once after the command; the page shows nothing new.
    pub warnings: &'a RefCell<Vec<String>>,
    pub now: DateTime<Utc>,
    /// The time zone of this computer; every local time is the zone's offset at
    /// that instant. The app passes `chrono::Local`, tests a [`FixedOffset`] or
    /// a zone with a daylight-saving change.
    pub zone: Tz,
}

/// ThisWeek: Monday 00:00 local of this week .. now. LastWeek: the week before.
/// Weeks5 / Weeks13 / Weeks52: from the Monday 00:00 local of the week N - 1 weeks before the
/// running week .. now (R11). All: from the Monday 00:00 local of the week that holds the first
/// record .. now, so every page's first calendar week holds all its windows; when the history
/// holds no record, from this week's Monday 00:00.
pub fn range_of<Tz: TimeZone + Copy>(key: RangeKey, ctx: &Ctx<Tz>) -> Result<Range, StatsError> {
    let this_week = week_start(ctx.now, &ctx.zone);
    let (from, to) = match key {
        RangeKey::ThisWeek => (this_week, ctx.now),
        RangeKey::LastWeek => (previous_week_start(this_week, &ctx.zone), this_week),
        RangeKey::Weeks5 => (weeks_before(this_week, 4, &ctx.zone), ctx.now),
        RangeKey::Weeks13 => (weeks_before(this_week, 12, &ctx.zone), ctx.now),
        RangeKey::Weeks52 => (weeks_before(this_week, 51, &ctx.zone), ctx.now),
        RangeKey::All => (
            first_record(ctx)?
                .map(|first| week_start(first, &ctx.zone))
                .unwrap_or(this_week),
            ctx.now,
        ),
    };
    Range::between(Some(from), Some(to)).map_err(StatsError::from)
}

/// Monday 00:00 local time `n` calendar weeks before the week holding `week`.
fn weeks_before<Tz: TimeZone + Copy>(week: DateTime<Utc>, n: i64, zone: &Tz) -> DateTime<Utc> {
    let monday = week.with_timezone(zone).date_naive() - Duration::weeks(n);
    local_date_start(monday, zone)
}

/// The instant a local wall-clock time starts at: one that does not exist (a
/// change at that time) starts at the first instant after the gap, and one that
/// exists twice starts at the earlier instant. The one rule for every local
/// day and week start; [`local_hour_start`] adds the occurrence an instant
/// falls in for an hour that exists twice.
fn local_start<Tz: TimeZone>(zone: &Tz, local: NaiveDateTime) -> DateTime<Utc> {
    match zone.from_local_datetime(&local) {
        MappedLocalTime::Single(at) => at.with_timezone(&Utc),
        MappedLocalTime::Ambiguous(a, b) => fold(a, b).0,
        MappedLocalTime::None => {
            // The gap holds no instant. The first local clock second that
            // exists again is the gap's end, which is the first instant after
            // it. A gap is finite, so this loop ends.
            let mut after = local;
            loop {
                after += Duration::seconds(1);
                match zone.from_local_datetime(&after) {
                    MappedLocalTime::Single(at) => return at.with_timezone(&Utc),
                    MappedLocalTime::Ambiguous(a, b) => return fold(a, b).0,
                    MappedLocalTime::None => {}
                }
            }
        }
    }
}

/// The two instants of a local time that exists twice, earlier first. chrono
/// does not keep one order: its `Local` on Linux names the later instant first
/// (seen with chrono 0.4.45 in Europe/Vienna on 25 Oct 2026), so every caller
/// orders them here instead of trusting the order of `Ambiguous`.
fn fold<Tz: TimeZone>(a: DateTime<Tz>, b: DateTime<Tz>) -> (DateTime<Utc>, DateTime<Utc>) {
    let (a, b) = (a.with_timezone(&Utc), b.with_timezone(&Utc));
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

/// The start of the local hour `t` falls in, as an instant. Every date has an
/// hour that holds `t`; when the wall-clock hour exists twice, this is the
/// occurrence that holds `t`, so consecutive hours never go backwards.
pub(crate) fn local_hour_start<Tz: TimeZone + Copy>(t: DateTime<Utc>, zone: &Tz) -> DateTime<Utc> {
    let local = t.with_timezone(zone);
    let into_hour = Duration::minutes(i64::from(local.minute()))
        + Duration::seconds(i64::from(local.second()))
        + Duration::nanoseconds(i64::from(local.nanosecond()));
    let wall = local.naive_local() - into_hour;
    match zone.from_local_datetime(&wall) {
        MappedLocalTime::Single(start) => start.with_timezone(&Utc),
        MappedLocalTime::Ambiguous(a, b) => {
            let (earlier, later) = fold(a, b);
            if t >= later {
                later
            } else {
                earlier
            }
        }
        MappedLocalTime::None => local_start(zone, wall),
    }
}

/// The instant local midnight of `date` starts at.
pub(crate) fn local_date_start<Tz: TimeZone>(date: NaiveDate, zone: &Tz) -> DateTime<Utc> {
    local_start(zone, date.and_time(chrono::NaiveTime::MIN))
}

/// The start of the local day `t` falls in, as an instant.
pub(crate) fn local_day_start<Tz: TimeZone + Copy>(t: DateTime<Utc>, zone: &Tz) -> DateTime<Utc> {
    let local = t.with_timezone(zone);
    local_date_start(local.date_naive(), zone)
}

/// The next local midnight after `t`: a local day lasts 23, 24 or 25 hours, so
/// this is not `t + 24 h`.
pub(crate) fn next_local_day_start<Tz: TimeZone + Copy>(
    t: DateTime<Utc>,
    zone: &Tz,
) -> DateTime<Utc> {
    let date = t.with_timezone(zone).date_naive() + Duration::days(1);
    local_date_start(date, zone)
}

/// Monday 00:00 local time of the week that holds `t`, as an instant.
pub fn week_start<Tz: TimeZone + Copy>(t: DateTime<Utc>, zone: &Tz) -> DateTime<Utc> {
    let local = t.with_timezone(zone);
    let monday =
        local.date_naive() - Duration::days(i64::from(local.weekday().num_days_from_monday()));
    local_date_start(monday, zone)
}

/// Monday 00:00 of the week after the one holding `week`; a local week lasts
/// 167, 168 or 169 hours, so this is not `week + 7 d`.
pub(crate) fn next_week_start<Tz: TimeZone + Copy>(
    week: DateTime<Utc>,
    zone: &Tz,
) -> DateTime<Utc> {
    let monday = week.with_timezone(zone).date_naive() + Duration::days(7);
    local_date_start(monday, zone)
}

/// Monday 00:00 of the week before the one holding `week`.
pub(crate) fn previous_week_start<Tz: TimeZone + Copy>(
    week: DateTime<Utc>,
    zone: &Tz,
) -> DateTime<Utc> {
    let monday = week.with_timezone(zone).date_naive() - Duration::days(7);
    local_date_start(monday, zone)
}

/// The statistics frame: the hosts, when the history's subscription values
/// begin and how large the whole history is.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsFrame {
    pub hosts: Vec<String>,
    /// The earliest usage reading or switch of any host; token and session
    /// records are older and do not set it. `None` for a history with neither.
    pub history_start: Option<DateTime<Utc>>,
    /// The size of every host folder of the history, as Settings → History
    /// counts it ([`HistoryDir::host_bytes`]).
    pub history_bytes: u64,
}

/// The frame's answer: the host list, the history's first reading or switch and
/// its size. Only the month files up to the first reading or switch are read.
pub fn frame(history: &HistoryDir) -> Result<StatsFrame, StatsError> {
    let hosts = history.hosts()?;
    let mut history_start: Option<DateTime<Utc>> = None;
    let mut history_bytes = 0u64;
    for host in &hosts {
        let firsts = [
            history.first_where::<Sample>(host, |_| true)?,
            history.first_where::<Event>(host, |event| {
                matches!(event.kind, EventKind::Switch { .. })
            })?,
        ];
        for first in firsts.into_iter().flatten() {
            history_start = Some(history_start.map_or(first, |at| at.min(first)));
        }
        history_bytes = history_bytes
            .checked_add(history.host_bytes(host)?)
            .ok_or_else(|| {
                StatsError::Message(format!(
                    "the history files add up to more than 2^64 bytes: {}",
                    history.root().display()
                ))
            })?;
    }
    Ok(StatsFrame {
        hosts,
        history_start,
        history_bytes,
    })
}

/// The use of one window: its `final` percent minus its `from` (absent = 0).
/// A reset window starts at 0, so its use is its final percent. `None` when the
/// window ends below its start: such a window adds nothing to the week's use,
/// and every caller counts no use for it (the page names it with the warning
/// [`warn_window_below_start`] adds).
pub(crate) fn window_used(window: &WindowRecord) -> Option<f64> {
    let from = window.from.unwrap_or(0.0);
    if window.final_percent < from {
        return None;
    }
    Some(window.final_percent - from)
}

/// The middle of a weekly window, which names the calendar week it belongs to;
/// `None` only when chrono cannot place it.
pub(crate) fn window_midpoint(window: &WindowRecord) -> Option<DateTime<Utc>> {
    let start = window.weekly_start();
    start.checked_add_signed((window.end - start) / 2)
}

/// Name a window that ends below its start in the page's warnings: the one text
/// both the weeks list and the valuer push, added once, so a page that runs both
/// shows it once.
pub(crate) fn warn_window_below_start(warnings: &RefCell<Vec<String>>, window: &WindowRecord) {
    let warning = format!(
        "the weekly window of {} ending {} ends at {} % below its start at {} %; \
         it adds nothing to the week's use",
        window.account.acc,
        window.end,
        window.final_percent,
        window.from.unwrap_or(0.0),
    );
    let mut shown = warnings.borrow_mut();
    if !shown.contains(&warning) {
        shown.push(warning);
    }
}

/// The switches of the range by who made them.
#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchCounts {
    pub user: u32,
    pub cli: u32,
    pub auto: u32,
    pub agent: u32,
    pub external: u32,
}

#[cfg(test)]
impl SwitchCounts {
    pub fn total(&self) -> u32 {
        self.user + self.cli + self.auto + self.agent + self.external
    }
}

/// The `Switch` events of `range`, only of `host` when it is set, by their `by`.
#[cfg(test)]
pub(crate) fn switch_counts(
    events: &[Hosted<Event>],
    range: &Range,
    host: Option<&str>,
) -> SwitchCounts {
    let mut counts = SwitchCounts::default();
    for hosted in events {
        let at = hosted.record.t;
        if at < range.from || at >= range.to {
            continue;
        }
        if host.is_some_and(|host| host != hosted.host) {
            continue;
        }
        let EventKind::Switch { by, .. } = &hosted.record.kind else {
            continue;
        };
        match by {
            By::User => counts.user += 1,
            By::Cli => counts.cli += 1,
            By::Auto => counts.auto += 1,
            By::Agent => counts.agent += 1,
            By::External => counts.external += 1,
        }
    }
    counts
}

/// The index of the local hour of the week that holds `t`: Monday 00:00 local
/// is 0. The one index for the heat map and for burn's rhythm.
pub(crate) fn local_hour_of_week<Tz: TimeZone + Copy>(t: DateTime<Utc>, zone: &Tz) -> usize {
    let local = t.with_timezone(zone);
    local.weekday().num_days_from_monday() as usize * 24 + local.hour() as usize
}

/// The calendar weeks of `range`: Monday 00:00 local of the week that holds
/// `range.from`, then the following Monday 00:00 local of each day that is
/// still before `range.to`.
pub(crate) fn week_columns<Tz: TimeZone + Copy>(range: &Range, zone: &Tz) -> Vec<DateTime<Utc>> {
    let mut columns = Vec::new();
    let mut week = week_start(range.from, zone);
    while week < range.to {
        columns.push(week);
        // The next Monday 00:00 local, not 168 h later: a week may hold 167 or
        // 169 real hours.
        week = next_week_start(week, zone);
    }
    columns
}

/// The id a page writes for `reference`: the stored account's id, or the
/// reference's account id when it is no longer stored.
pub(crate) fn account_id<Tz: TimeZone + Copy>(ctx: &Ctx<Tz>, reference: &AccountRef) -> String {
    stored_account(ctx, reference)
        .map(|account| account.id.clone())
        .unwrap_or_else(|| reference.acc.clone())
}

/// Whether the query chooses `account`: every account when `q.accounts` is
/// empty, else only the one whose [`account_id`] is named. A record without a
/// known account is never chosen by a filter.
pub(crate) fn account_chosen<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    q: &Query,
    account: Option<&AccountRef>,
) -> bool {
    if q.accounts.is_empty() {
        return true;
    }
    let Some(account) = account else {
        return false;
    };
    let id = account_id(ctx, account);
    q.accounts.iter().any(|chosen| chosen == &id)
}

/// Whether the query chooses a valued token record on a page of project work,
/// by its [`Valued::account`] ([`account_chosen`]): a Claude record's account,
/// or a provider record's subscription (decision P-2 8). A record without a
/// known account is chosen only while no chip is taken out; a provider record
/// whose subscription is not chosen is left out like an account's.
pub(crate) fn record_chosen<Tz: TimeZone + Copy>(ctx: &Ctx<Tz>, q: &Query, value: &Valued) -> bool {
    account_chosen(ctx, q, value.account.as_ref())
}

/// The abbreviation a page writes for `reference`: the stored account's, a
/// stored provider subscription's, or the first 8 characters of the id
/// `account_id` gives it when neither is stored (the rule
/// `crates/app/ui/common.js` uses for an unknown account).
pub(crate) fn account_abbr<Tz: TimeZone + Copy>(ctx: &Ctx<Tz>, reference: &AccountRef) -> String {
    if let Some(account) = stored_account(ctx, reference) {
        return account.abbr.clone();
    }
    if let Some(subscription) = stored_subscription(ctx, reference) {
        return subscription.abbr.clone();
    }
    reference.acc.chars().take(8).collect()
}

/// Where an account id stands in the stored accounts' order, then the provider
/// subscriptions' order; an id that is no longer stored sorts after all of
/// them.
pub(crate) fn account_position<Tz: TimeZone + Copy>(ctx: &Ctx<Tz>, id: &str) -> usize {
    if let Some(position) = ctx.accounts.iter().position(|account| account.id == id) {
        return position;
    }
    ctx.provider_subscriptions
        .iter()
        .position(|subscription| subscription.account.acc == id)
        .map(|position| ctx.accounts.len() + position)
        .unwrap_or(usize::MAX)
}

/// The three largest of `items`, then `("other", rest)` only when a rest is
/// left; ties by name.
pub(crate) fn top_three(mut items: Vec<(String, f64)>) -> Vec<(String, f64)> {
    items.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    if items.len() <= 3 {
        return items;
    }
    let rest = items.split_off(3);
    let other = rest.into_iter().fold(0.0, |sum, (_, value)| sum + value);
    items.push(("other".to_string(), other));
    items
}

/// Each project's share of the API value of `total`, in percent, the three
/// largest then `other` ([`top_three`]). A share of an API value counts the
/// priced work only ([`priced_api`]): it divides a project's known API part by
/// the total's known API part, so a missing price in one project leaves the
/// others' shares. A project without a priced API part is left out, as is a
/// total whose API value is unknown or 0: a share of nothing is no share.
/// `by_project` and `total` are sums of [`Values::of`].
pub(crate) fn api_shares(
    by_project: BTreeMap<String, Values>,
    total: &Values,
) -> Vec<(String, f64)> {
    match priced_api(total) {
        Some(total) if total > 0.0 => top_three(
            by_project
                .into_iter()
                .filter_map(|(name, values)| {
                    priced_api(&values).map(|value| (name, value / total * 100.0))
                })
                .collect(),
        ),
        _ => Vec::new(),
    }
}

/// Each subscription's share of the API value of `total`, in percent, largest
/// first; ties in the chips' order ([`account_position`]), an id no longer
/// stored after the stored ones. `parts` holds each chip id's API sum: a stored
/// Claude account's id ([`account_id`]), a provider subscription's
/// `account.acc`, or `None` for work without a known account (Claude) or
/// without a named subscription (provider). This is the one rule both pages
/// use: the This-week card's project rows split their bars by it and
/// Statistics → Projects' `Node::by_subscription` splits a project's API value
/// by it, so both pages draw the same split. A share of an API value counts the
/// priced work only ([`priced_api`]): it divides each part's known API value by
/// the total's known API value, so a part without a price is left out and the
/// others keep their shares. A total whose API value is unknown or 0 gives an
/// empty list.
pub(crate) fn subscription_shares<'a, Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    total: &Values,
    parts: impl IntoIterator<Item = (Option<String>, &'a Values)>,
) -> Vec<(Option<String>, f64)> {
    let Some(api) = priced_api(total) else {
        return Vec::new();
    };
    if api <= 0.0 {
        return Vec::new();
    }
    let mut shares: Vec<(Option<String>, f64)> = parts
        .into_iter()
        .filter_map(|(id, values)| priced_api(values).map(|value| (id, value / api * 100.0)))
        .collect();
    shares.sort_by(|a, b| {
        b.1.total_cmp(&a.1).then_with(|| match (&a.0, &b.0) {
            (Some(a), Some(b)) => account_position(ctx, a)
                .cmp(&account_position(ctx, b))
                .then_with(|| a.cmp(b)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        })
    });
    shares
}

/// Money as the page writes it (`crates/app/ui/common.js`'s `money`): two
/// decimals below 10 (`8.31 EUR`), else whole units with thousands commas
/// (`19 EUR`, `1,204 EUR`).
pub(crate) fn money_text(amount: f64, currency: &str) -> String {
    let value = (amount * 100.0).round() / 100.0;
    if value < 10.0 {
        format!("{value:.2} {currency}")
    } else {
        format!("{} {currency}", thousands(value.round() as i64))
    }
}

/// Names joined with ", " and a last " and ": `a`, `a and b`, `a, b and c`.
pub(crate) fn join_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// A whole number with a comma every three digits: `1204` → `1,204`.
pub(crate) fn thousands(whole: i64) -> String {
    let digits = whole.unsigned_abs().to_string();
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    if whole < 0 {
        format!("-{text}")
    } else {
        text
    }
}

/// An hour count as a duration, rounded to the whole minute: `2h`, `30min`,
/// `0.5 h` becomes `30min` (review item 42); none at all is `0h`, not `0s`, as
/// the window's `hoursText` writes it. A negative or non-finite count is the
/// callers' error, as before: it keeps the old one-decimal `h` text instead of
/// being silently turned into a duration.
pub(crate) fn hours_text(hours: f64) -> String {
    if hours.is_finite() && hours >= 0.0 {
        let minutes = (hours * 60.0).round() as u64;
        if minutes == 0 {
            return "0h".to_string();
        }
        return crate::duration::duration_text(minutes * 60);
    }
    if (hours * 10.0).round() % 10.0 == 0.0 {
        format!("{} h", hours.round() as i64)
    } else {
        format!("{hours:.1} h")
    }
}

/// A percent, whole: `27 %`.
pub(crate) fn percent_text(percent: f64) -> String {
    format!("{} %", percent.round() as i64)
}

/// A date in local time: `12 Nov`.
pub(crate) fn date_text<Tz: TimeZone + Copy>(t: DateTime<Utc>, zone: &Tz) -> String {
    let local = t.with_timezone(zone).naive_local();
    format!("{} {}", local.day(), local.format("%b"))
}

/// A stretch in which the account in use on a host was blocked, cut at every
/// change of the account in use, at the range's ends and at its `Unblocked`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedSpan {
    pub host: String,
    pub account: AccountRef,
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    /// The working hours of the span (the rhythm's hours count).
    pub hours: f64,
}

/// `None` when the range holds a reading; else what to show instead of a page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Empty {
    pub recording_since: Option<DateTime<Utc>>,
}

/// Whether the history holds no record in the range; then the page says since
/// when seatswap has been recording.
pub fn empty<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    range: &Range,
) -> Result<Option<Empty>, StatsError> {
    if has_record(ctx, range)? {
        return Ok(None);
    }
    Ok(Some(Empty {
        recording_since: first_record(ctx)?,
    }))
}

fn earliest_claude<R: Record>(
    history: &HistoryDir,
    hosts: &[String],
) -> Result<Option<DateTime<Utc>>, HistoryError> {
    let mut earliest: Option<DateTime<Utc>> = None;
    for host in hosts {
        if let Some(at) = history.first_where::<R>(host, Record::is_claude)? {
            earliest = Some(earliest.map_or(at, |first| first.min(at)));
        }
    }
    Ok(earliest)
}

pub(crate) fn first_record<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
) -> Result<Option<DateTime<Utc>>, StatsError> {
    let mut hosts = ctx.history.hosts()?;
    if !hosts.iter().any(|host| host == ctx.history.host()) {
        hosts.push(ctx.history.host().to_string());
    }
    let found = [
        earliest_claude::<Sample>(ctx.history, &hosts)?,
        earliest_claude::<WindowRecord>(ctx.history, &hosts)?,
        earliest_claude::<Event>(ctx.history, &hosts)?,
        earliest_claude::<TokenRecord>(ctx.history, &hosts)?,
        earliest_claude::<SessionRecord>(ctx.history, &hosts)?,
        earliest_claude::<UpRecord>(ctx.history, &hosts)?,
        earliest_claude::<ProjectsLogRecord>(ctx.history, &hosts)?,
    ];
    Ok(found.into_iter().flatten().min())
}

fn any_record<R: Record>(
    warnings: &RefCell<Vec<String>>,
    history: &HistoryDir,
    range: &Range,
) -> Result<bool, HistoryError> {
    Ok(
        !keep_warnings(warnings, || history.read_claude::<R>(range, &Hosts::All))?
            .records
            .is_empty(),
    )
}

/// The kinds with the fewest lines are asked first: a range with records
/// mostly has a window or an event, and then the many samples are not read.
fn has_record<Tz: TimeZone + Copy>(ctx: &Ctx<Tz>, range: &Range) -> Result<bool, StatsError> {
    Ok(
        any_record::<WindowRecord>(ctx.warnings, ctx.history, range)?
            || any_record::<Event>(ctx.warnings, ctx.history, range)?
            || any_record::<ProjectsLogRecord>(ctx.warnings, ctx.history, range)?
            || any_record::<TokenRecord>(ctx.warnings, ctx.history, range)?
            || any_record::<SessionRecord>(ctx.warnings, ctx.history, range)?
            || any_record::<UpRecord>(ctx.warnings, ctx.history, range)?
            || any_record::<Sample>(ctx.warnings, ctx.history, range)?,
    )
}

pub(crate) fn stored_account<'a, Tz: TimeZone + Copy>(
    ctx: &Ctx<'a, Tz>,
    reference: &AccountRef,
) -> Option<&'a Account> {
    ctx.accounts.iter().find(|account| {
        account.account_uuid == reference.acc && account.organization_uuid == reference.org
    })
}

/// The stored provider subscription `reference` names, if any (decision P-2 1):
/// its look is the one a page writes for the subscription's own work.
pub(crate) fn stored_subscription<'a, Tz: TimeZone + Copy>(
    ctx: &Ctx<'a, Tz>,
    reference: &AccountRef,
) -> Option<&'a ProviderSubscription> {
    ctx.provider_subscriptions
        .iter()
        .find(|subscription| &subscription.account == reference)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    use std::fs;

    use chrono::{NaiveDate, NaiveTime};
    use tempfile::tempdir;

    use crate::project::ProjectKey;

    pub(crate) use crate::stats::fixture::Tiny;

    pub(crate) fn utc(text: &str) -> DateTime<Utc> {
        text.parse::<DateTime<Utc>>().expect("test date")
    }

    /// A stored provider subscription with `abbr` and an optional monthly price,
    /// as `accounts.json` holds it (decision P-2 1).
    pub(crate) fn provider_subscription(
        account: &AccountRef,
        abbr: &str,
        price: Option<f64>,
    ) -> crate::store::ProviderSubscription {
        crate::store::ProviderSubscription {
            account: account.clone(),
            label: abbr.to_string(),
            abbr: abbr.to_string(),
            color: "#4a6f8c".to_string(),
            plan: Some("Plus".to_string()),
            price,
            price_currency: price.map(|_| "EUR".to_string()),
        }
    }

    /// A Codex sample, window and event beside the Claude records. A reader
    /// that serves every company now sees them (P-2); a Claude-only reader must
    /// give the same answer with and without them (step-d.md Task 4).
    pub(crate) fn append_codex_records(history: &HistoryDir, at: DateTime<Utc>) {
        let account = codex_ref();
        history
            .append(&Sample {
                t: at,
                account: account.clone(),
                src: crate::history::Source::Poll,
                l: vec![crate::history::LimitSample {
                    k: LimitKind::WeeklyAll,
                    m: None,
                    p: 12.0,
                    r: Some(at + Duration::days(7)),
                    b: false,
                }],
            })
            .expect("the Codex sample");
        history
            .append(&WindowRecord {
                account: account.clone(),
                k: LimitKind::WeeklyAll,
                m: None,
                start: Some(at - Duration::days(7)),
                end: at,
                final_percent: 12.0,
                // A Codex week record carries the unused share, as `window_of`
                // writes it; a month has none.
                lost: Some(88.0),
                last_sample: at,
                plan: Some("Plus".to_string()),
                uncertain: false,
                reset: false,
                from: None,
            })
            .expect("the Codex window");
        history
            .append(&Event {
                t: at,
                kind: EventKind::Blocked {
                    account,
                    k: LimitKind::WeeklyAll,
                    m: None,
                },
            })
            .expect("the Codex event");
    }

    fn winter() -> FixedOffset {
        FixedOffset::east_opt(3600).expect("+01:00")
    }

    fn summer() -> FixedOffset {
        FixedOffset::east_opt(2 * 3600).expect("+02:00")
    }

    /// The offset either side of one change, and the local times that the
    /// change makes nonexistent or ambiguous.
    fn changing_offset(
        local: &NaiveDateTime,
        change: NaiveDateTime,
        before: FixedOffset,
        after: FixedOffset,
    ) -> MappedLocalTime<FixedOffset> {
        let offset_at = |utc: &NaiveDateTime| if *utc < change { before } else { after };
        let mut found: Vec<(NaiveDateTime, FixedOffset)> = [before, after]
            .into_iter()
            .filter_map(|offset| {
                let utc = *local - Duration::seconds(i64::from(offset.local_minus_utc()));
                (offset_at(&utc) == offset).then_some((utc, offset))
            })
            .collect();
        found.sort_by_key(|(utc, _)| *utc);
        match found.as_slice() {
            [] => MappedLocalTime::None,
            [(_, offset)] => MappedLocalTime::Single(*offset),
            // The later instant first, as chrono's `Local` answers on Linux
            // (see `fold`): the order the code must not depend on.
            [(_, earlier), (_, later)] => MappedLocalTime::Ambiguous(*later, *earlier),
            _ => MappedLocalTime::None,
        }
    }

    /// Central Europe's change on the last Sunday of March: +01:00 before
    /// 2026-03-29T01:00:00Z and +02:00 from then on. A local time in the gap
    /// has no offset and one in the fold has two, through
    /// [`TimeZone::offset_from_local_datetime`].
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct SummerZone;

    fn summer_change() -> NaiveDateTime {
        utc("2026-03-29T01:00:00Z").naive_utc()
    }

    impl TimeZone for SummerZone {
        type Offset = FixedOffset;

        fn from_offset(_offset: &FixedOffset) -> Self {
            SummerZone
        }

        fn offset_from_local_date(&self, local: &NaiveDate) -> MappedLocalTime<FixedOffset> {
            self.offset_from_local_datetime(&local.and_time(NaiveTime::MIN))
        }

        fn offset_from_local_datetime(
            &self,
            local: &NaiveDateTime,
        ) -> MappedLocalTime<FixedOffset> {
            changing_offset(local, summer_change(), winter(), summer())
        }

        fn offset_from_utc_date(&self, utc: &NaiveDate) -> FixedOffset {
            self.offset_from_utc_datetime(&utc.and_time(NaiveTime::MIN))
        }

        fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> FixedOffset {
            if *utc < summer_change() {
                winter()
            } else {
                summer()
            }
        }
    }

    /// Central Europe's change on the last Sunday of October: +02:00 before
    /// 2026-10-25T01:00:00Z and +01:00 from then on. The week and the day that
    /// hold it are 169 and 25 hours long.
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct FallZone;

    fn fall_change() -> NaiveDateTime {
        utc("2026-10-25T01:00:00Z").naive_utc()
    }

    impl TimeZone for FallZone {
        type Offset = FixedOffset;

        fn from_offset(_offset: &FixedOffset) -> Self {
            FallZone
        }

        fn offset_from_local_date(&self, local: &NaiveDate) -> MappedLocalTime<FixedOffset> {
            self.offset_from_local_datetime(&local.and_time(NaiveTime::MIN))
        }

        fn offset_from_local_datetime(
            &self,
            local: &NaiveDateTime,
        ) -> MappedLocalTime<FixedOffset> {
            changing_offset(local, fall_change(), summer(), winter())
        }

        fn offset_from_utc_date(&self, utc: &NaiveDate) -> FixedOffset {
            self.offset_from_utc_datetime(&utc.and_time(NaiveTime::MIN))
        }

        fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> FixedOffset {
            if *utc < fall_change() {
                summer()
            } else {
                winter()
            }
        }
    }

    pub(crate) fn all() -> Query {
        Query {
            range: RangeKey::All,
            accounts: Vec::new(),
            host: None,
        }
    }

    fn two_weeks() -> Range {
        Range {
            from: utc("2026-11-02T00:00:00Z"),
            to: utc("2026-11-16T00:00:00Z"),
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.001
    }

    /// The fixture every test of this plan uses: host `atlas`, local time UTC,
    /// "now" = Thu 19 Nov 2026 10:00 (step-c3.md, "The fixture every test of
    /// this plan uses").
    pub(crate) fn tiny() -> Tiny {
        let dir = tempdir().expect("a temp history");
        let mut tiny = crate::stats::fixture::write(dir.path()).expect("the tiny fixture");
        tiny.dir.keep(Box::new(dir));
        tiny
    }

    /// The fixture's context with another zone; the tests use it to put a
    /// daylight-saving change under a page.
    pub(crate) fn ctx_with<Tz: TimeZone + Copy>(tiny: &Tiny, zone: Tz) -> Ctx<'_, Tz> {
        Ctx {
            history: &tiny.history,
            accounts: &tiny.accounts,
            provider_subscriptions: &tiny.provider_subscriptions,
            settings: &tiny.settings,
            prices: &tiny.prices,
            fx: &tiny.fx,
            projects: &tiny.projects,
            warnings: &tiny.warnings,
            now: tiny.now,
            zone,
        }
    }

    /// A statistics page keeps a torn line's warning in the context's warnings
    /// instead of dropping it (spec §1.2).
    #[test]
    fn a_statistics_page_keeps_a_torn_line_warning() {
        use std::io::Write;

        let tiny = tiny();
        let events = tiny
            .history
            .root()
            .join("atlas")
            .join("events-2026-11.jsonl");
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&events)
            .expect("the events file");
        file.write_all(b"{\"t\":").expect("the torn last line");
        drop(file);

        let ctx = tiny.ctx();
        overview::overview(&ctx, &all()).expect("the overview");

        let warnings = tiny.warnings.borrow();
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("events-2026-11.jsonl line")),
            "the torn line's warning is in Ctx: {warnings:?}"
        );
    }

    #[test]
    fn range_keys() {
        let tiny = tiny();
        let ctx = tiny.ctx();

        let this_week = range_of(RangeKey::ThisWeek, &ctx).unwrap();
        assert_eq!(this_week.from, utc("2026-11-16T00:00:00Z"));
        assert_eq!(this_week.to, tiny.now);

        let last_week = range_of(RangeKey::LastWeek, &ctx).unwrap();
        assert_eq!(last_week.from, utc("2026-11-09T00:00:00Z"));
        assert_eq!(last_week.to, utc("2026-11-16T00:00:00Z"));

        let weeks5 = range_of(RangeKey::Weeks5, &ctx).unwrap();
        assert_eq!(weeks5.from, utc("2026-10-19T00:00:00Z"));
        assert_eq!(weeks5.to, tiny.now);
    }

    #[test]
    fn a_price_change_inside_a_week_values_the_projects_as_the_week() {
        let tiny = tiny();
        tiny.history
            .append(&Event {
                t: utc("2026-11-12T00:00:00Z"),
                kind: EventKind::PriceChanged {
                    account: tiny.lb_ref(),
                    amount: Some(200.0),
                    currency: Some("EUR".to_string()),
                },
            })
            .expect("LB's price change");

        let page = overview::overview_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        let week = page
            .weeks
            .iter()
            .find(|week| week.week == utc("2026-11-09T00:00:00Z"))
            .expect("the week of 9 Nov");
        let used = week
            .cells
            .iter()
            .find(|cell| cell.subscription == tiny.lb().id)
            .expect("LB's week")
            .money
            .expect("LB's week has a price")
            .used;

        let window = tiny
            .windows
            .iter()
            .find(|window| {
                window.account == tiny.lb_ref() && window.end == utc("2026-11-16T17:00:00Z")
            })
            .expect("LB's window ending 16 Nov");
        let valuer = Valuer::build(
            &tiny.history,
            &two_weeks(),
            &tiny.prices,
            &tiny.fx,
            &tiny.settings,
            &tiny.accounts,
            &[],
            &tiny.warnings,
            &tiny.offset,
        )
        .expect("a valuer");
        let tokens = tiny
            .history
            .read::<TokenRecord>(&two_weeks(), &Hosts::All)
            .unwrap();
        let mut sum = 0.0;
        let mut count = 0;
        for hosted in &tokens.records {
            if hosted.record.t < window.weekly_start() || hosted.record.t >= window.end {
                continue;
            }
            let value = valuer.value(&hosted.host, &hosted.record);
            if value.account.as_ref() != Some(&tiny.lb_ref()) {
                continue;
            }
            sum += value
                .subscription
                .expect("LB's priced records of the week have a value");
            count += 1;
        }
        assert_eq!(count, 1, "the fixture has one LB record in this window");
        assert!(
            (sum - used).abs() < 1e-9,
            "LB's records are worth {sum}, its week's used money is {used}"
        );
    }

    #[test]
    fn a_price_in_another_currency_is_missing() {
        let mut tiny = tiny();
        tiny.accounts[0].price_currency = Some("USD".to_string());

        let book = book::Book::load_in(&tiny.ctx(), &two_weeks(), &all(), book::Needs::default())
            .expect("book");
        let lb = book
            .ledger
            .cells
            .iter()
            .find(|cell| {
                cell.subscription == tiny.lb().id && cell.week == utc("2026-11-02T00:00:00Z")
            })
            .expect("LB's cell in the week of 2 Nov");
        assert_eq!(lb.money, None);
        assert_eq!(
            lb.money_missing.as_deref(),
            Some("the account's price is in USD; enter it again in the current currency")
        );
    }

    #[test]
    fn history_start_is_the_first_reading_or_switch() {
        let tiny = tiny();
        assert_eq!(
            frame(&tiny.history).expect("the frame").history_start,
            Some(utc("2026-11-07T12:00:00Z")),
            "the fixture's first switch is earlier than its first sample"
        );

        tiny.history
            .append(&TokenRecord {
                t: utc("2026-10-01T09:00:00Z"),
                minutes: 60,
                session: "s0".to_string(),
                cwd: "/home/sam/ledger".to_string(),
                project: ProjectKey::Folder("/home/sam/ledger".to_string()),
                model: "claude-opus-5-5".to_string(),
                input: 0,
                out: 1_000_000,
                cw: 0,
                cr: 0,
                answers: 1,
                agent_answers: 0,
                company: None,
            })
            .expect("an old token record");
        tiny.history
            .append(&SessionRecord {
                t: utc("2026-10-02T09:00:00Z"),
                session: "s0".to_string(),
                cwd: "/home/sam/ledger".to_string(),
                project: ProjectKey::Folder("/home/sam/ledger".to_string()),
                entrypoint: Some("cli".to_string()),
                title: None,
                first: utc("2026-10-02T08:00:00Z"),
                last: utc("2026-10-02T09:00:00Z"),
                agents_started: 0,
                agents_finished: 0,
                closed: true,
            })
            .expect("an old session record");
        let frame_with_old_records = frame(&tiny.history).expect("the frame");
        assert_eq!(
            frame_with_old_records.history_start,
            Some(utc("2026-11-07T12:00:00Z")),
            "token and session records do not set the history start"
        );

        tiny.history
            .append(&Sample {
                t: utc("2026-11-04T09:00:00Z"),
                account: tiny.lb_ref(),
                src: crate::history::Source::Poll,
                l: Vec::new(),
            })
            .expect("an earlier usage reading");
        let frame_with_reading = frame(&tiny.history).expect("the frame");
        assert_eq!(
            frame_with_reading.history_start,
            Some(utc("2026-11-04T09:00:00Z")),
            "an earlier sample sets the start"
        );

        let expected_bytes: u64 = fs::read_dir(tiny.dir.path().join("atlas"))
            .expect("LB's host folder")
            .map(|entry| {
                entry
                    .expect("a history file")
                    .metadata()
                    .expect("the file's size")
                    .len()
            })
            .sum();
        assert_eq!(frame_with_reading.history_bytes, expected_bytes);
        assert_eq!(frame_with_reading.hosts, vec!["atlas".to_string()]);
    }

    #[test]
    fn a_window_recorded_by_two_hosts_counts_once() {
        let tiny = tiny();
        let mut older = tiny
            .windows
            .iter()
            .find(|window| {
                window.account == tiny.lb_ref() && window.end == utc("2026-11-09T17:00:00Z")
            })
            .expect("LB's window ending 9 Nov")
            .clone();
        older.last_sample = utc("2026-11-09T16:00:00Z");
        older.final_percent = 77.0;
        let vega = HistoryDir::at(tiny.dir.path(), "vega");
        vega.append(&older).expect("the vega copy");
        fs::write(
            tiny.dir.path().join("vega/host.json"),
            r#"{"machineId":"0b4e7c22-6a1d-4e3f-8c59-2d7a9e1b4f60"}"#,
        )
        .expect("the vega marker");

        let book = book::Book::load_in(&tiny.ctx(), &two_weeks(), &all(), book::Needs::default())
            .expect("book");
        assert_eq!(book.ledger.cells.len(), 4);
        let first = book
            .ledger
            .cells
            .iter()
            .find(|cell| {
                cell.subscription == tiny.lb().id && cell.week == utc("2026-11-02T00:00:00Z")
            })
            .expect("LB's cell for the week of 2 Nov");
        assert_eq!(first.used_percent, Some(100.0));
        assert_eq!(first.windows.len(), 1);
    }

    #[test]
    fn an_empty_range_says_since_when() {
        let tiny = tiny();
        let ctx = tiny.ctx();
        let october = Range {
            from: utc("2026-10-01T00:00:00Z"),
            to: utc("2026-11-01T00:00:00Z"),
        };
        assert_eq!(
            empty(&ctx, &october).unwrap(),
            Some(Empty {
                recording_since: Some(utc("2026-11-02T08:00:00Z")),
            })
        );

        let dir = tempdir().expect("an empty history");
        let history = HistoryDir::at(dir.path(), "atlas");
        let empty_ctx = Ctx {
            history: &history,
            ..ctx
        };
        assert_eq!(
            empty(&empty_ctx, &october).unwrap(),
            Some(Empty {
                recording_since: None,
            })
        );
    }

    #[test]
    fn all_on_a_new_history_is_this_week() {
        let tiny = tiny();
        let dir = tempdir().expect("an empty history");
        let history = HistoryDir::at(dir.path(), "atlas");
        let ctx = Ctx {
            history: &history,
            ..tiny.ctx()
        };

        let range = range_of(RangeKey::All, &ctx).unwrap();
        assert_eq!(range.from, utc("2026-11-16T00:00:00Z"));
        assert_eq!(range.to, tiny.now);
        assert_eq!(
            empty(&ctx, &range).unwrap(),
            Some(Empty {
                recording_since: None,
            })
        );
    }

    #[test]
    fn the_account_filter_applies() {
        let tiny = tiny();
        let query = Query {
            range: RangeKey::All,
            accounts: vec![tiny.lb().id.clone()],
            host: None,
        };
        let book = book::Book::load_in(&tiny.ctx(), &two_weeks(), &query, book::Needs::default())
            .expect("book");
        assert_eq!(book.ledger.cells.len(), 2);
        assert!(book
            .ledger
            .cells
            .iter()
            .all(|cell| cell.subscription == tiny.lb().id));
    }

    /// An account no longer in the store is chosen by the id `account_id`
    /// gives it: its account uuid, on every page.
    #[test]
    fn a_removed_account_is_chosen_by_its_id() {
        let tiny = tiny();
        let accounts = vec![tiny.accounts[0].clone()];
        let ctx = Ctx {
            accounts: &accounts,
            ..tiny.ctx()
        };
        let query = Query {
            range: RangeKey::All,
            accounts: vec![tiny.ac().account_uuid.clone()],
            host: None,
        };

        let book =
            book::Book::load_in(&ctx, &two_weeks(), &query, book::Needs::default()).expect("book");
        assert_eq!(book.ledger.cells.len(), 2, "AC's two finished weeks");
        assert!(book
            .ledger
            .cells
            .iter()
            .all(|cell| cell.subscription == tiny.ac().account_uuid));
    }

    /// The week starts at Monday 00:00 in the local time of the host, also
    /// when that is not midnight in UTC.
    #[test]
    fn the_range_starts_at_the_local_monday() {
        let tiny = tiny();
        let ctx = Ctx {
            zone: FixedOffset::east_opt(3600).expect("+01:00"),
            ..tiny.ctx()
        };
        let this_week = range_of(RangeKey::ThisWeek, &ctx).unwrap();
        assert_eq!(this_week.from, utc("2026-11-15T23:00:00Z"));
        assert_eq!(this_week.to, tiny.now);

        let last_week = range_of(RangeKey::LastWeek, &ctx).unwrap();
        assert_eq!(last_week.from, utc("2026-11-08T23:00:00Z"));
        assert_eq!(last_week.to, utc("2026-11-15T23:00:00Z"));

        let weeks5 = range_of(RangeKey::Weeks5, &ctx).unwrap();
        assert_eq!(weeks5.from, utc("2026-10-18T23:00:00Z"));
    }

    /// A record at 09:00 in +02:00 stays in the heat map's hour 9 even when the
    /// range starts in +01:00: every local hour uses its own instant's offset.
    /// Monday 30 March ends at 22:00 UTC (00:00 Tuesday in +02:00), so a range
    /// that stops at 12:00 UTC leaves the day unfinished.
    #[test]
    fn a_summer_record_is_in_its_own_local_hour() {
        let tiny = tiny();
        tiny.history
            .append(&TokenRecord {
                t: utc("2026-03-30T07:00:00Z"),
                minutes: 60,
                session: "7c1e4b2a-9d3f-4e6a-b8c5-2f0a1d7e9b34".to_string(),
                cwd: "/home/sam/projects/atlas/engine".to_string(),
                project: crate::project::ProjectKey::Repo("github.com/sam/atlas".to_string()),
                model: "claude-opus-5-5".to_string(),
                input: 0,
                out: 1_000_000,
                cw: 0,
                cr: 0,
                answers: 1,
                agent_answers: 0,
                company: None,
            })
            .expect("the summer record");
        // The range starts in +01:00 and ends after the change; it touches two
        // calendar weeks, and Monday 30 March has fully ended at its end.
        let range = Range {
            from: utc("2026-03-23T00:00:00Z"),
            to: utc("2026-03-30T22:00:00Z"),
        };
        let ctx = ctx_with(&tiny, SummerZone);
        let page = activity::activity_in(&ctx, &range, &all()).expect("the Activity page");

        assert!(close(page.heat[9], 500_000.0), "heat 9: {}", page.heat[9]);
        assert!(close(page.heat[8], 0.0), "heat 8: {}", page.heat[8]);
        assert!(
            page.blocked_by_weekday[0].is_some(),
            "Monday has begun in the range: {:?}",
            page.blocked_by_weekday[0]
        );
        // A range inside a single day (Monday 30 March 00:00..14:00 local +02:00):
        // Monday has begun, Tuesday has not.
        let one_day = Range {
            from: utc("2026-03-29T22:00:00Z"),
            to: utc("2026-03-30T12:00:00Z"),
        };
        let one_day_page =
            activity::activity_in(&ctx, &one_day, &all()).expect("the Activity page");
        assert!(one_day_page.blocked_by_weekday[0].is_some());
        assert_eq!(one_day_page.blocked_by_weekday[1], None);
    }

    /// Every column of a range across the change starts at Monday 00:00 local:
    /// 23:00 UTC in +01:00 and 22:00 UTC in +02:00.
    #[test]
    fn a_week_starts_on_monday_in_both_offsets() {
        let range = Range {
            from: utc("2026-03-01T00:00:00Z"),
            to: utc("2026-04-10T00:00:00Z"),
        };
        let columns = week_columns(&range, &SummerZone);
        assert!(columns.len() >= 5, "columns: {columns:?}");
        let mut saw_winter = false;
        let mut saw_summer = false;
        for column in &columns {
            let local = column.with_timezone(&SummerZone);
            assert_eq!(local.weekday().num_days_from_monday(), 0, "{column}");
            assert_eq!(local.hour(), 0, "{column}");
            assert_eq!(local.minute(), 0, "{column}");
            match local.offset().local_minus_utc() {
                3600 => saw_winter = true,
                7200 => saw_summer = true,
                other => panic!("unexpected offset {other} at {column}"),
            }
        }
        assert!(saw_winter, "no week started in +01:00");
        assert!(saw_summer, "no week started in +02:00");
    }

    /// A fall-back week lasts 169 hours: adding 168 h to its Monday would land
    /// on Sunday 23:00 local and find the same week again. The columns must
    /// advance a local Monday at a time.
    #[test]
    fn a_fall_back_week_still_starts_on_monday() {
        let range = Range {
            from: utc("2026-10-19T00:00:00Z"),
            to: utc("2026-11-08T23:00:00Z"),
        };
        let columns = week_columns(&range, &FallZone);
        assert_eq!(
            columns,
            vec![
                utc("2026-10-18T22:00:00Z"),
                utc("2026-10-25T23:00:00Z"),
                utc("2026-11-01T23:00:00Z"),
            ]
        );
        for column in &columns {
            let local = column.with_timezone(&FallZone);
            assert_eq!(local.weekday().num_days_from_monday(), 0, "{column}");
            assert_eq!(local.time(), NaiveTime::MIN, "{column}");
        }
        assert_eq!(previous_week_start(columns[1], &FallZone), columns[0]);
        assert_eq!(next_week_start(columns[0], &FallZone), columns[1]);
    }

    /// The fall-back day lasts 25 hours; its end is the next local midnight,
    /// not the instant 24 h later.
    #[test]
    fn a_fall_back_day_ends_at_the_next_local_midnight() {
        let start = utc("2026-10-24T22:00:00Z"); // Sunday 00:00 +02:00
        let end = next_local_day_start(start, &FallZone);
        assert_eq!(end, utc("2026-10-25T23:00:00Z")); // Monday 00:00 +01:00
        assert_eq!(end - start, Duration::hours(25));
    }

    /// The repeated hour of the fall-back night: an instant in the second
    /// 02:00-03:00 starts its own hour (01:00Z), never the first one (00:00Z),
    /// whatever order the zone names the two instants in. With the first one,
    /// the hour loops of the working hours and the rates never got past
    /// 01:00Z and Statistics hung (bench world `year`, 2026-11-17).
    #[test]
    fn the_repeated_hour_of_a_fall_back_night_moves_on() {
        assert_eq!(
            local_hour_start(utc("2026-10-25T01:30:00Z"), &FallZone),
            utc("2026-10-25T01:00:00Z")
        );
        assert_eq!(
            local_hour_start(utc("2026-10-25T00:30:00Z"), &FallZone),
            utc("2026-10-25T00:00:00Z")
        );
        let start = utc("2026-10-24T22:00:00Z");
        let rhythm = crate::burn::Rhythm { usd: [1.0; 168] };
        let hours = blocked::working_hours(
            start,
            next_local_day_start(start, &FallZone),
            &rhythm,
            &FallZone,
        );
        assert!((hours - 25.0).abs() < 1e-9, "{hours}");
    }

    /// The fixture's Codex account: the one OpenAI subscription of the P-2
    /// tests.
    pub(crate) fn codex_ref() -> AccountRef {
        AccountRef {
            acc: "0f3a6c2e-7b1d-4e9a-8c5f-2d4b6a8e0c13".to_string(),
            org: crate::providers::CODEX_ORG.to_string(),
        }
    }

    /// The Google account agy is signed in to.
    pub(crate) fn google_ref() -> AccountRef {
        AccountRef {
            acc: "sam@mail.example".to_string(),
            org: crate::providers::GOOGLE_ORG.to_string(),
        }
    }

    /// A Codex token record of `in` input tokens and no output.
    pub(crate) fn codex_token(t: &str, model: &str, input: u64) -> TokenRecord {
        TokenRecord {
            t: utc(t),
            minutes: 60,
            session: "3f7b2c1e-9a4d-4e8f-8b6a-2c5d9e1f7a30".to_string(),
            cwd: "/home/sam/projects/atlas".to_string(),
            project: ProjectKey::Repo("github.com/acme/atlas".to_string()),
            model: model.to_string(),
            input,
            out: 0,
            cw: 0,
            cr: 0,
            answers: 1,
            agent_answers: 0,
            company: None,
        }
    }

    /// Price the Codex model `gpt-6.2-codex` at 10 USD a million input tokens.
    pub(crate) fn codex_prices(prices: &mut Prices) {
        prices.take(
            BTreeMap::from([(
                "openai/gpt-6.2-codex".to_string(),
                crate::money::ModelPrice {
                    input: 10.0,
                    output: 0.0,
                    cache_write: 0.0,
                    cache_read: 0.0,
                    tiered: false,
                },
            )]),
            utc("2026-01-01T00:00:00Z"),
        );
    }

    #[test]
    fn claude_blocked_hours_ignore_codex_work() {
        let mut tiny = tiny();
        codex_prices(&mut tiny.prices);
        // Codex works at 14:00; no Claude record is there, LB is live.
        tiny.history
            .append(&codex_token(
                "2026-11-11T14:00:00Z",
                "gpt-6.2-codex",
                1_000_000,
            ))
            .expect("the Codex record");
        let live = tiny.lb_ref();
        tiny.history
            .append(&Event {
                t: utc("2026-11-11T14:00:00Z"),
                kind: EventKind::Blocked {
                    account: live.clone(),
                    k: crate::api::LimitKind::Session,
                    m: None,
                },
            })
            .expect("the Claude block");
        tiny.history
            .append(&Event {
                t: utc("2026-11-11T15:00:00Z"),
                kind: EventKind::Unblocked {
                    account: live,
                    k: crate::api::LimitKind::Session,
                    m: None,
                },
            })
            .expect("the Claude unblock");

        let book = book::Book::load_in(&tiny.ctx(), &two_weeks(), &all(), book::Needs::default())
            .expect("book");
        let block = book
            .blocked()
            .iter()
            .find(|span| span.from == utc("2026-11-11T14:00:00Z"))
            .expect("the Claude block is a span");
        assert_eq!(
            block.hours, 0.0,
            "14:00 is Codex working time, not Claude's"
        );
    }

    #[test]
    fn ollama_month_value_does_not_depend_on_the_range() {
        let mut tiny = tiny();
        let ollama = crate::money::ollama_subscription();
        tiny.provider_subscriptions = vec![provider_subscription(&ollama, "OL", Some(20.0))];
        tiny.prices.take(
            BTreeMap::from([(
                "ollama-cloud/deepseek-v4.1-flash".to_string(),
                crate::money::ModelPrice {
                    input: 1.0,
                    output: 0.0,
                    cache_write: 0.0,
                    cache_read: 0.0,
                    tiered: false,
                },
            )]),
            utc("2026-01-01T00:00:00Z"),
        );
        let month = |t: &str, percent: f64| Sample {
            t: utc(t),
            account: ollama.clone(),
            src: crate::history::Source::Poll,
            l: vec![crate::history::LimitSample {
                k: LimitKind::Other("monthly_credits".to_string()),
                m: None,
                p: percent,
                r: Some(utc("2026-12-01T00:00:00Z")),
                b: false,
            }],
        };
        tiny.history
            .append(&month("2026-11-02T00:00:00Z", 10.0))
            .expect("the first reading");
        tiny.history
            .append(&month("2026-11-28T00:00:00Z", 60.0))
            .expect("the newest reading");
        let first = codex_token(
            "2026-11-02T10:00:00Z",
            "deepseek-v4.1-flash:cloud",
            1_000_000,
        );
        let second = codex_token(
            "2026-11-28T10:00:00Z",
            "deepseek-v4.1-flash:cloud",
            1_000_000,
        );
        tiny.history.append(&first).expect("a record on 2 Nov");
        tiny.history.append(&second).expect("a record on 28 Nov");

        for range in [
            Range {
                from: utc("2026-11-01T00:00:00Z"),
                to: utc("2026-12-01T00:00:00Z"),
            },
            Range {
                from: utc("2026-11-25T00:00:00Z"),
                to: utc("2026-12-01T00:00:00Z"),
            },
        ] {
            let valuer = Valuer::build(
                &tiny.history,
                &range,
                &tiny.prices,
                &tiny.fx,
                &tiny.settings,
                &tiny.accounts,
                &tiny.provider_subscriptions,
                &RefCell::new(Vec::new()),
                &tiny.offset,
            )
            .expect("a valuer");
            for record in [&first, &second] {
                let value = valuer.value("atlas", record);
                assert_eq!(value.account, Some(ollama.clone()));
                assert!(
                    (value.subscription.expect("a value") - 6.0).abs() < 1e-9,
                    "each equal record is half of 60 % of 20 EUR: {:?}",
                    value.subscription
                );
            }
        }
    }

    // ---- proof tests of the review ----

    /// The statistics serve Claude's accounts, but they read the same files
    /// the provider readings are written to. A history that holds only a
    /// provider's sample, window and event holds no Claude record at all: the
    /// page must say so, and the "All" range must start at this week, not at
    /// the provider's reading.
    #[test]
    fn a_provider_record_is_not_the_statistics_first_record() {
        let dir = tempdir().expect("tempdir");
        let history = HistoryDir::at(dir.path(), "atlas");
        append_codex_records(&history, utc("2026-11-14T09:00:00Z"));

        let tiny = tiny();
        let ctx = Ctx {
            history: &history,
            accounts: &tiny.accounts,
            provider_subscriptions: &tiny.provider_subscriptions,
            settings: &tiny.settings,
            prices: &tiny.prices,
            fx: &tiny.fx,
            projects: &tiny.projects,
            warnings: &tiny.warnings,
            now: tiny.now,
            zone: tiny.offset,
        };

        assert_eq!(
            empty(&ctx, &two_weeks()).expect("the empty page"),
            Some(Empty {
                recording_since: None
            }),
            "a Codex record made the statistics page think it holds records"
        );
    }

    /// The "All" range starts at the week of the first Claude record. A
    /// provider's reading is not one, so it must not move the range's start.
    #[test]
    fn a_provider_record_does_not_move_the_all_range() {
        let dir = tempdir().expect("tempdir");
        let history = HistoryDir::at(dir.path(), "atlas");
        append_codex_records(&history, utc("2026-11-14T09:00:00Z"));

        let tiny = tiny();
        let ctx = Ctx {
            history: &history,
            accounts: &tiny.accounts,
            provider_subscriptions: &tiny.provider_subscriptions,
            settings: &tiny.settings,
            prices: &tiny.prices,
            fx: &tiny.fx,
            projects: &tiny.projects,
            warnings: &tiny.warnings,
            now: tiny.now,
            zone: tiny.offset,
        };

        assert_eq!(
            range_of(RangeKey::All, &ctx).expect("the range"),
            Range {
                from: utc("2026-11-16T00:00:00Z"),
                to: tiny.now
            },
            "a Codex record moved the start of the All range"
        );
    }

    /// An hour count is a duration of the one spelling, rounded to the minute;
    /// a negative or non-finite count keeps the old one-decimal text, as before
    /// review item 42 (callers never pass one).
    #[test]
    fn an_hour_count_is_the_one_duration_spelling() {
        assert_eq!(hours_text(2.0), "2h");
        assert_eq!(hours_text(0.5), "30min");
        assert_eq!(hours_text(0.0), "0h");
        assert_eq!(hours_text(0.004), "0h");
        assert_eq!(hours_text(2.5), "2h 30min");
        assert_eq!(hours_text(141.0), "5d 21h");
        assert_eq!(hours_text(-2.0), "-2 h");
        assert_eq!(hours_text(f64::INFINITY), "inf h");
        assert_eq!(hours_text(f64::NAN), "NaN h");
    }

    /// Every kind of switch counts once in the total.
    #[test]
    fn switch_counts_total_adds_every_kind() {
        let counts = SwitchCounts {
            user: 1,
            cli: 2,
            auto: 3,
            agent: 4,
            external: 5,
        };
        assert_eq!(counts.total(), 15);
    }

    /// A value whose halves are in `currency`, both known.
    fn values_in(currency: &str, api: f64, subscription: f64) -> Values {
        Values {
            api: Some(api),
            api_currency: Some(currency.to_string()),
            api_missing: None,
            api_partial: false,
            subscription: Some(subscription),
            currency: Some(currency.to_string()),
            subscription_missing: None,
            subscription_partial: false,
        }
    }

    /// Folding values one by one goes through `Values::sum`, so a half that two
    /// currencies made unknown stays unknown with that reason when a third
    /// value of one of the currencies is added (R3, one way per job).
    #[test]
    fn folding_values_one_by_one_is_one_sum_when_two_currencies_meet() {
        let eur1 = values_in("EUR", 1.0, 0.5);
        let usd = values_in("USD", 2.0, 0.75);
        let eur2 = values_in("EUR", 3.0, 1.5);
        let flat = Values::sum(&[&eur1, &usd, &eur2]);

        let mut folded: Option<Values> = None;
        add_opt_value(&mut folded, &eur1);
        add_opt_value(&mut folded, &usd);
        add_opt_value(&mut folded, &eur2);
        let folded = folded.expect("the three folded values");

        assert_eq!(flat.api, None, "two API currencies are never added");
        assert_eq!(
            flat.api_missing.as_deref(),
            Some(
                "the dollar rate is missing for some of these days, so the values are in two currencies"
            )
        );
        assert_eq!(folded.api, flat.api, "folding changed the API half");
        assert_eq!(folded.api_missing, flat.api_missing);
        assert_eq!(folded.api_partial, flat.api_partial);
        assert_eq!(flat.subscription, None);
        assert_eq!(
            flat.subscription_missing.as_deref(),
            Some("these sessions are valued in two currencies")
        );
        assert_eq!(
            folded.subscription, flat.subscription,
            "folding changed the subscription half"
        );
        assert_eq!(folded.subscription_missing, flat.subscription_missing);
        assert_eq!(folded.subscription_partial, flat.subscription_partial);
    }

    /// A share of an API value counts the priced work only (the one named
    /// exception of [`full_half`]): it divides a part's known API value by the
    /// whole's known API value, so a partial whole still gives shares and a
    /// partial part keeps its share. A part with no priced API value at all is
    /// left out, and a whole without one, or a known 0, gives no shares.
    #[test]
    fn an_api_share_counts_the_priced_work_only() {
        let full = |api: f64| values_in("EUR", api, 0.0);
        let partial = Values {
            api: Some(40.0),
            api_currency: Some("EUR".to_string()),
            api_missing: Some("no price for claude-x".to_string()),
            api_partial: true,
            subscription: None,
            currency: Some("EUR".to_string()),
            subscription_missing: Some("no price for claude-x".to_string()),
            subscription_partial: false,
        };
        let unknown = Values {
            api: None,
            api_currency: None,
            api_missing: Some("no price for claude-y".to_string()),
            api_partial: false,
            subscription: None,
            currency: None,
            subscription_missing: Some("no price for claude-y".to_string()),
            subscription_partial: false,
        };
        let by_project = BTreeMap::from([
            ("atlas".to_string(), full(60.0)),
            ("ledger".to_string(), partial.clone()),
            ("notes".to_string(), unknown.clone()),
        ]);

        let partial_total = Values::sum(&[&full(60.0), &partial]);
        assert!(partial_total.api_partial, "{partial_total:?}");
        assert_eq!(
            api_shares(by_project.clone(), &partial_total),
            vec![("atlas".to_string(), 60.0), ("ledger".to_string(), 40.0)],
            "the priced parts share the priced total; the unpriced project is left out"
        );

        let full_total = Values::sum(&[&full(60.0), &full(60.0)]);
        assert_eq!(
            api_shares(by_project.clone(), &full_total),
            vec![
                ("atlas".to_string(), 50.0),
                ("ledger".to_string(), 40.0 / 120.0 * 100.0)
            ],
            "the unpriced project is left out, the priced parts share the full total"
        );

        let unknown_total = Values::sum(&[&unknown]);
        assert_eq!(unknown_total.api, None);
        assert!(
            api_shares(by_project.clone(), &unknown_total).is_empty(),
            "a whole without a priced part gives no shares"
        );

        let zero_total = Values::sum(&[]);
        assert_eq!(zero_total.api, Some(0.0));
        assert!(
            api_shares(by_project, &zero_total).is_empty(),
            "a share of a known 0 is no share"
        );
    }

    /// `weeks5` is five calendar weeks on every weekday (Monday morning to
    /// Sunday night), `weeks13` thirteen, `weeks52` fifty-two (R11, Review Focus 6).
    #[test]
    fn five_weeks_are_five_calendar_weeks_on_every_weekday() {
        let tiny = tiny();
        // Mon 16 Nov 2026 .. Sun 22 Nov 2026, each weekday at 08:00 UTC.
        for day in 0..7 {
            let now = utc("2026-11-16T08:00:00Z") + Duration::days(day);
            let ctx = Ctx { now, ..tiny.ctx() };
            for (key, expected) in [
                (RangeKey::Weeks5, 5),
                (RangeKey::Weeks13, 13),
                (RangeKey::Weeks52, 52),
            ] {
                let range = range_of(key, &ctx).expect("week range");
                let columns = week_columns(&range, &ctx.zone);
                assert_eq!(
                    columns.len(),
                    expected,
                    "day +{day} ({now}) with {key:?}: got {} columns",
                    columns.len()
                );
                assert_eq!(range.to, now);
            }
        }
    }

    /// Across a daylight-saving change, `weeks5` / `weeks13` / `weeks52` still
    /// start at Monday 00:00 local time on both sides of the change.
    #[test]
    fn week_ranges_keep_monday_midnight_across_a_clock_change() {
        let tiny = tiny();
        // After the spring-forward change (last Sunday of March 2026 = 29 Mar, +02:00):
        // Mon 30 Mar 2026 09:00 local (+02:00) = 07:00 UTC.
        // 4 weeks back lands on Mon 2 Mar 2026 00:00 +01:00 = 2026-03-01T23:00:00Z.
        let spring_ctx = Ctx {
            now: utc("2026-03-30T07:00:00Z"),
            ..ctx_with(&tiny, SummerZone)
        };
        for (key, expected) in [
            (RangeKey::Weeks5, 5),
            (RangeKey::Weeks13, 13),
            (RangeKey::Weeks52, 52),
        ] {
            let range = range_of(key, &spring_ctx).expect("spring week range");
            let local_start = range.from.with_timezone(&SummerZone);
            assert_eq!(local_start.weekday().num_days_from_monday(), 0, "{key:?}");
            assert_eq!(local_start.time(), NaiveTime::MIN, "{key:?}");
            assert_eq!(week_columns(&range, &SummerZone).len(), expected, "{key:?}");
        }
        let w5 = range_of(RangeKey::Weeks5, &spring_ctx).expect("weeks5 across spring");
        assert_eq!(w5.from, utc("2026-03-01T23:00:00Z"));
        assert_eq!(
            w5.from
                .with_timezone(&SummerZone)
                .offset()
                .local_minus_utc(),
            3600
        );
        assert_eq!(
            w5.to.with_timezone(&SummerZone).offset().local_minus_utc(),
            7200
        );

        // Across the fall-back change (last Sunday of October 2026 = 25 Oct, +01:00):
        // Mon 26 Oct 2026 09:00 local (+01:00) = 08:00 UTC.
        // 4 weeks back lands on Mon 28 Sep 2026 00:00 +02:00 = 2026-09-27T22:00:00Z.
        let fall_ctx = Ctx {
            now: utc("2026-10-26T08:00:00Z"),
            ..ctx_with(&tiny, FallZone)
        };
        for (key, expected) in [
            (RangeKey::Weeks5, 5),
            (RangeKey::Weeks13, 13),
            (RangeKey::Weeks52, 52),
        ] {
            let range = range_of(key, &fall_ctx).expect("fall week range");
            let local_start = range.from.with_timezone(&FallZone);
            assert_eq!(local_start.weekday().num_days_from_monday(), 0, "{key:?}");
            assert_eq!(local_start.time(), NaiveTime::MIN, "{key:?}");
            assert_eq!(week_columns(&range, &FallZone).len(), expected, "{key:?}");
        }
        let fall_w5 = range_of(RangeKey::Weeks5, &fall_ctx).expect("weeks5 across fall");
        assert_eq!(fall_w5.from, utc("2026-09-27T22:00:00Z"));
        assert_eq!(
            fall_w5
                .from
                .with_timezone(&FallZone)
                .offset()
                .local_minus_utc(),
            7200
        );
        assert_eq!(
            fall_w5
                .to
                .with_timezone(&FallZone)
                .offset()
                .local_minus_utc(),
            3600
        );
    }

    #[test]
    fn money_text_formats_amounts_as_the_pages_do() {
        assert_eq!(money_text(0.0, "EUR"), "0.00 EUR");
        assert_eq!(money_text(8.31, "EUR"), "8.31 EUR");
        assert_eq!(money_text(9.99, "EUR"), "9.99 EUR");
        assert_eq!(money_text(19.4, "EUR"), "19 EUR");
        assert_eq!(money_text(1204.2, "EUR"), "1,204 EUR");
        assert_eq!(money_text(42.0, "USD"), "42 USD");
    }
}
