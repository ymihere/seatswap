//! The Projects page (R5, R10, R13 Projects): the tree of organizations,
//! projects and folders, the lines outside, the total row, the organization ×
//! subscription matrix with its sentences, and one project's detail. Reads
//! only from [`super::book::Book`] (R15).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use serde::Serialize;

use crate::history::{AccountRef, Range, SessionRecord};
use crate::live_sessions::{most_output, session_label, Values};
use crate::money::{usd_rate, Company, Fx, Missing, Valued};
use crate::project::ProjectKey;
use crate::projects::{Project, ProjectId};
use crate::store::Settings;
use crate::transcripts::Tokens;

use super::activity::BigSession;
use super::book::{Book, Booked, Needs};
use super::ledger::Notes;
use super::{
    account_abbr, account_chosen, account_id, account_position, full_half, join_names,
    local_hour_start, money_text, percent_text, priced_api, range_of, record_chosen,
    subscription_shares, Ctx, Query, StatsError,
};

/// The level of a row of the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum NodeKind {
    Org,
    Project,
    Folder,
}

/// One row of the tree table.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    pub kind: NodeKind,
    pub level: u8,
    pub name: String,
    /// The project's key on project rows; `None` on organization and folder
    /// rows.
    pub key: Option<ProjectKey>,
    /// The organization's account ids on organization rows; empty otherwise.
    pub org_accounts: Vec<String>,
    pub tokens: Tokens,
    /// This node's API value as a share of the page's API value, in %; `None`
    /// when the node has no priced API value or the page's total has none (an
    /// unknown share is not a measured zero), or when the page's total is zero.
    pub share: Option<f64>,
    /// The two values of the node's records: API value from `in_range` records
    /// (R6, excluding `Missing::NoPrice`) and subscription money from
    /// `cell_in_range` records (R5).
    pub values: Values,
    /// Each subscription's share of this node's API value, in %, largest first;
    /// ties in the chips' order ([`account_position`]). `None` is work without
    /// a known subscription. Counts priced work only ([`priced_api`]).
    pub by_subscription: Vec<(Option<String>, f64)>,
    /// Distinct `(host, session)` pairs of the node's `in_range` records (R10).
    pub sessions: u32,
}

/// The total row `All work` under the tree (R13 Projects, P-1).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectTotal {
    pub tokens_out: u64,
    pub used: f64,
    pub api: Values,
    pub sessions: u32,
}

/// Why a slice of Used money is carried by no shown project record (R5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum OutsideKind {
    NotRecorded,
    NoRecord,
    OtherHosts,
}

/// One line outside the projects tree, per subscription and reason (R5, P-1).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outside {
    pub kind: OutsideKind,
    pub subscription: String,
    pub money: f64,
}

/// The Projects page of one range.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectsPage {
    /// Tree order: an organization, its projects, their folders, then the next
    /// organization.
    pub nodes: Vec<Node>,
    pub matrix: Matrix,
    pub total: ProjectTotal,
    /// Used money not carried by any shown project record (R5).
    pub outside: Vec<Outside>,
    /// Shared notes block (R4, R6).
    pub notes: Notes,
    /// The dollar rate the page's API values are converted with; `null` when
    /// the API values are already in USD or no rate of the settings' currency
    /// exists.
    pub usd_rate: Option<UsdRate>,
}

/// The dollar rate of the page's API values: units of the rate's currency per
/// 1 USD, with the day the looked-up rate is from.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsdRate {
    /// Units of [`UsdRate::currency`] per 1 USD, rounded to four decimals.
    pub value: f64,
    /// The day the looked-up rate is from.
    pub date: Option<NaiveDate>,
    /// The currency the rate converts into: the settings' currency the rate is
    /// for.
    pub currency: String,
    /// Whether the rate of the range's days is not one value all along.
    pub varies: bool,
}

/// The organization × subscription matrix.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Matrix {
    /// The organizations' shown names, in the tree's order.
    pub orgs: Vec<String>,
    /// The chosen Claude accounts in [`Ctx::accounts`]' order, then the chosen
    /// provider subscriptions in the chips' order, plus any removed
    /// subscription with `cell_in_range` records in an organization.
    pub subscriptions: Vec<String>,
    /// The R5 subscription value per organization and subscription:
    /// `cells[org][subscription]`; `None` when a record of it has no
    /// subscription value (e.g. an unpriced subscription), and `Some(0.0)`
    /// when it has no `cell_in_range` record there.
    pub cells: Vec<Vec<Option<f64>>>,
    /// Each organization's cells added up over the subscriptions.
    pub row_totals: Vec<Values>,
    /// Each subscription's cells added up over the organizations.
    pub column_totals: Vec<Values>,
    /// Every cell added up.
    pub total: Values,
    pub sentences: Vec<String>,
}

/// One project, its records in the range (and its R5 money).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDetail {
    pub name: String,
    pub tokens: Tokens,
    /// The agent answers as a share of all answers, in %; 0 when the records
    /// have no answers.
    pub agent_share: f64,
    /// The two values of the project's records (API from `in_range` per R6,
    /// subscription money from `cell_in_range` per R5).
    pub values: Values,
    /// Each subscription's share of the project's API value, in %, by the same
    /// rule as [`Node::by_subscription`].
    pub by_subscription: Vec<(Option<String>, f64)>,
    /// Each subscription's R5 subscription money in this project, in the same
    /// order as [`ProjectDetail::by_subscription`]; `None` for account not
    /// known or an unpriced subscription.
    pub by_subscription_money: Vec<(Option<String>, Option<f64>)>,
    /// The project's API value as a share of the page's API value, in %; `None`
    /// when the project has no priced API value or the page's total has none,
    /// or when the page's total is zero.
    pub share: Option<f64>,
    /// Distinct `(host, session)` pairs of the project's `in_range` records (R10).
    pub sessions: u32,
    /// Up to four largest sessions by output tokens, with `workedHours` counted
    /// by R9 (hours with output tokens).
    pub largest: Vec<BigSession>,
    /// Up to three folders by output tokens (`(folder, out_tokens, values)`),
    /// empty when the project has only one folder.
    pub folders: Vec<(String, u64, Values)>,
}

/// The Projects page of the range the query names.
pub fn projects_page<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    q: &Query,
) -> Result<ProjectsPage, StatsError> {
    let range = range_of(q.range, ctx)?;
    projects_page_in(ctx, &range, q)
}

/// The Projects page of `range`; the page's [`projects_page`] takes the range
/// from its [`Query`], the tests name one.
pub(crate) fn projects_page_in<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    range: &Range,
    q: &Query,
) -> Result<ProjectsPage, StatsError> {
    let book = Book::load_in(
        ctx,
        range,
        q,
        Needs {
            sessions: false,
            ups: false,
        },
    )?;
    projects_page_from(&book)
}

fn projects_page_from<Tz: TimeZone + Copy>(book: &Book<Tz>) -> Result<ProjectsPage, StatsError> {
    let ctx = &book.ctx;
    let q = &book.query;

    // Group chosen records under their joined project root.
    let mut entries: Vec<Entry<'_>> = Vec::new();
    let mut projects: BTreeMap<ProjectId, Project> = BTreeMap::new();
    let mut buckets: BTreeMap<ProjectId, Bucket<'_>> = BTreeMap::new();
    let mut total_sessions: BTreeSet<(&str, &str)> = BTreeSet::new();
    for booked in &book.records {
        if booked.in_range {
            total_sessions.insert((booked.host.as_str(), booked.record.session.as_str()));
        }
        let project = ctx
            .projects
            .of(&ProjectId::of(&booked.record.project, &booked.host));
        let root = project.key.clone();
        projects.entry(root.clone()).or_insert(project);
        let entry = Entry {
            booked,
            root: root.clone(),
        };
        buckets.entry(root).or_default().add(booked);
        entries.push(entry);
    }

    let sums: BTreeMap<ProjectId, Sums> = buckets
        .iter()
        .map(|(root, bucket)| (root.clone(), bucket.finish(book)))
        .collect();

    let figures = book.figures(None);
    let page_values = figures.api.clone();

    // The organizations with records, by API value, the unassigned ones last.
    let mut org_members: BTreeMap<Option<String>, Vec<ProjectId>> = BTreeMap::new();
    for (key, project) in &projects {
        org_members
            .entry(project.org.clone())
            .or_default()
            .push(key.clone());
    }
    let mut orgs: Vec<OrgRow<'_>> = Vec::new();
    for (identity, members) in org_members {
        let mut org_bucket = Bucket::default();
        for member in &members {
            if let Some(bucket) = buckets.get(member) {
                org_bucket.extend(bucket);
            }
        }
        let org_sums = org_bucket.finish(book);
        orgs.push(OrgRow {
            name: org_name(ctx, &identity),
            identity,
            members,
            sums: org_sums,
            records: org_bucket.records,
        });
    }
    orgs.sort_by(|a, b| {
        a.identity
            .is_none()
            .cmp(&b.identity.is_none())
            .then_with(|| api_order(a.sums.api(), b.sums.api()))
            .then_with(|| a.name.cmp(&b.name))
    });

    // The matrix's columns: chosen Claude accounts in stored order, chosen
    // provider subscriptions in chips' order, plus any removed subscription
    // that carries `cell_in_range` records in an organization so the matrix
    // total always equals the level-0 nodes' money.
    let mut seen_subs: BTreeSet<AccountRef> = BTreeSet::new();
    let mut chosen_subscriptions: Vec<AccountRef> = Vec::new();
    for account in ctx.accounts {
        let reference = AccountRef::of(account);
        if account_chosen(ctx, q, Some(&reference)) && seen_subs.insert(reference.clone()) {
            chosen_subscriptions.push(reference);
        }
    }
    for subscription in ctx.provider_subscriptions {
        if account_chosen(ctx, q, Some(&subscription.account))
            && seen_subs.insert(subscription.account.clone())
        {
            chosen_subscriptions.push(subscription.account.clone());
        }
    }
    let mut extra_subs: Vec<AccountRef> = Vec::new();
    for org in &orgs {
        for (sub, values) in &org.sums.by_subscription {
            let Some(sub) = sub else { continue };
            let has_cell_money = values.subscription.is_none()
                || values.subscription_partial
                || values.subscription.is_some_and(|v| v > 0.0);
            if has_cell_money && seen_subs.insert(sub.clone()) {
                extra_subs.push(sub.clone());
            }
        }
    }
    extra_subs.sort_by_key(|a| account_id(ctx, a));
    chosen_subscriptions.extend(extra_subs);

    let currency = ctx.settings.currency.as_deref().map(str::to_string);

    let sub_index: BTreeMap<&AccountRef, usize> = chosen_subscriptions
        .iter()
        .enumerate()
        .map(|(i, sub)| (sub, i))
        .collect();

    let mut nodes = Vec::new();
    let mut matrix_orgs = Vec::new();
    let mut cells = Vec::new();
    let mut row_totals = Vec::new();
    let mut column_records: Vec<Vec<&Booked>> = vec![Vec::new(); chosen_subscriptions.len()];
    let mut all_matrix_records: Vec<&Booked> = Vec::new();
    let mut sentences = Vec::new();
    for org in &orgs {
        let org_accounts = match &org.identity {
            Some(identity) => ctx
                .projects
                .orgs
                .iter()
                .find(|known| &known.id == identity)
                .map(|known| {
                    known
                        .accounts
                        .iter()
                        .map(|account| account_id(ctx, account))
                        .collect()
                })
                .unwrap_or_default(),
            None => Vec::new(),
        };
        nodes.push(node_from(
            ctx,
            NodeLabel {
                kind: NodeKind::Org,
                name: org.name.clone(),
                key: None,
                org_accounts,
            },
            &org.sums,
            &page_values,
        ));
        matrix_orgs.push(org.name.clone());
        cells.push(org_cells(org, &chosen_subscriptions));
        // Compute matrix row, column and total values directly via `bucket_values`
        // so unpriced models (R6 / Review Focus 4) are excluded from API sums
        // without turning any sum into `apiPartial: true` ("≥").
        let mut row_records: Vec<&Booked> = Vec::new();
        for &booked in &org.records {
            if let Some(sub) = &booked.valued.account {
                if let Some(&column) = sub_index.get(sub) {
                    row_records.push(booked);
                    column_records[column].push(booked);
                    all_matrix_records.push(booked);
                }
            }
        }
        row_totals.push(bucket_values(book, &row_records));
        sentences.extend(org_sentences(ctx, org, &orgs, currency.as_deref()));

        let mut members = org.members.clone();
        members.sort_by(|a, b| {
            api_order(api_of(&sums, a), api_of(&sums, b))
                .then_with(|| projects[a].name.cmp(&projects[b].name))
                .then_with(|| a.cmp(b))
        });
        for key in members {
            let project = &projects[&key];
            nodes.push(node_from(
                ctx,
                NodeLabel {
                    kind: NodeKind::Project,
                    name: project.name.clone(),
                    key: Some(project.key.key.clone()),
                    org_accounts: Vec::new(),
                },
                &sums[&key],
                &page_values,
            ));
            let total_folders: usize = project.folders.values().map(Vec::len).sum();
            if total_folders > 1 {
                let mut folder_buckets: BTreeMap<String, Bucket<'_>> = BTreeMap::new();
                for entry in entries.iter().filter(|entry| entry.root == key) {
                    let name = folder_name(project, &entry.booked.host, &entry.booked.record.cwd);
                    folder_buckets.entry(name).or_default().add(entry.booked);
                }
                let folders: BTreeMap<String, Sums> = folder_buckets
                    .into_iter()
                    .map(|(name, bucket)| (name, bucket.finish(book)))
                    .collect();
                let mut names: Vec<String> = folders.keys().cloned().collect();
                names.sort_by(|a, b| {
                    api_order(folders[a].api(), folders[b].api()).then_with(|| a.cmp(b))
                });
                for name in names {
                    nodes.push(node_from(
                        ctx,
                        NodeLabel {
                            kind: NodeKind::Folder,
                            name: name.clone(),
                            key: None,
                            org_accounts: Vec::new(),
                        },
                        &folders[&name],
                        &page_values,
                    ));
                }
            }
        }
    }

    let column_totals: Vec<Values> = column_records
        .iter()
        .map(|records| bucket_values(book, records))
        .collect();
    let matrix_total = bucket_values(book, &all_matrix_records);

    let outside = outside_lines(book);
    let total = ProjectTotal {
        tokens_out: figures.tokens_out,
        used: figures.money.used,
        api: figures.api,
        sessions: total_sessions.len() as u32,
    };

    Ok(ProjectsPage {
        nodes,
        matrix: Matrix {
            orgs: matrix_orgs,
            subscriptions: chosen_subscriptions
                .iter()
                .map(|subscription| account_id(ctx, subscription))
                .collect(),
            row_totals,
            column_totals,
            total: matrix_total,
            cells,
            sentences,
        },
        total,
        outside,
        notes: book.notes(),
        usd_rate: page_usd_rate(ctx, &book.range),
    })
}

/// Used money from the ledger that no shown project record carries (R5).
/// One line per `(kind, subscription)` so `level-0 nodes' money + outside == ledger.total().used`.
fn outside_lines<Tz: TimeZone + Copy>(book: &Book<Tz>) -> Vec<Outside> {
    let ctx = &book.ctx;
    let q = &book.query;
    let week_set: BTreeSet<DateTime<Utc>> = book.weeks.iter().copied().collect();

    // Money already carried by shown records in `book.records`, per (subscription_id, week).
    let mut shown_by_cell: BTreeMap<(String, DateTime<Utc>), f64> = BTreeMap::new();
    for booked in &book.records {
        if !booked.cell_in_range {
            continue;
        }
        if let (Some(sub), Some(week), Some(money)) = (
            &booked.valued.account,
            booked.valued.week,
            booked.valued.subscription,
        ) {
            let id = account_id(ctx, sub);
            *shown_by_cell.entry((id, week)).or_insert(0.0) += money;
        }
    }

    // When a host is chosen, money carried by other hosts' records in the same
    // chosen cells comes straight from `book.all_tokens` (no extra history read).
    let mut other_hosts_by_cell: BTreeMap<(String, DateTime<Utc>), f64> = BTreeMap::new();
    if let Some(chosen_host) = q.host.as_deref() {
        for hosted in &book.all_tokens {
            if hosted.host == chosen_host {
                continue;
            }
            let valued = book.valuer.value(&hosted.host, &hosted.record);
            if !record_chosen(ctx, q, &valued) {
                continue;
            }
            if let (Some(sub), Some(week), Some(money)) =
                (&valued.account, valued.week, valued.subscription)
            {
                if week_set.contains(&week) {
                    let id = account_id(ctx, sub);
                    *other_hosts_by_cell.entry((id, week)).or_insert(0.0) += money;
                }
            }
        }
    }

    let mut company_by_id: BTreeMap<String, Company> = BTreeMap::new();
    for account in ctx.accounts {
        company_by_id.insert(account.id.clone(), Company::Anthropic);
    }
    for sub in ctx.provider_subscriptions {
        company_by_id.insert(sub.account.acc.clone(), Company::of_account(&sub.account));
    }
    for period in book.valuer.periods() {
        company_by_id
            .entry(account_id(ctx, &period.account))
            .or_insert_with(|| Company::of_account(&period.account));
    }

    let mut totals: BTreeMap<(OutsideKind, String), f64> = BTreeMap::new();
    for cell in &book.ledger.cells {
        let Some(money) = cell.money else {
            continue;
        };
        if money.used <= 0.0 {
            continue;
        }
        let company = company_by_id
            .get(&cell.subscription)
            .copied()
            .unwrap_or(Company::Anthropic);
        if !company.work_recorded() {
            *totals
                .entry((OutsideKind::NotRecorded, cell.subscription.clone()))
                .or_insert(0.0) += money.used;
            continue;
        }
        let key = (cell.subscription.clone(), cell.week);
        let shown = shown_by_cell.get(&key).copied().unwrap_or(0.0);
        let other = other_hosts_by_cell.get(&key).copied().unwrap_or(0.0);
        if other > 1e-6 {
            *totals
                .entry((OutsideKind::OtherHosts, cell.subscription.clone()))
                .or_insert(0.0) += other;
        }
        let no_record = (money.used - shown - other).max(0.0);
        if no_record > 1e-6 {
            *totals
                .entry((OutsideKind::NoRecord, cell.subscription.clone()))
                .or_insert(0.0) += no_record;
        }
    }

    let mut outside: Vec<Outside> = totals
        .into_iter()
        .filter(|(_, money)| *money > 1e-6)
        .map(|((kind, subscription), money)| Outside {
            kind,
            subscription,
            money,
        })
        .collect();
    outside.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| {
                account_position(ctx, &a.subscription).cmp(&account_position(ctx, &b.subscription))
            })
            .then_with(|| a.subscription.cmp(&b.subscription))
    });
    outside
}

/// The dollar rate the page's API values are in, at the range's end: from the
/// same `settings` and `fx` the page's [`Valuer`] is built from, through
/// [`crate::money::usd_rate`]. `None` when the API values are already in USD,
/// or when the settings name no currency or no rate of it.
fn page_usd_rate<Tz: TimeZone + Copy>(ctx: &Ctx<Tz>, range: &Range) -> Option<UsdRate> {
    let currency = ctx.settings.currency.as_deref()?;
    if currency == "USD" {
        return None;
    }
    let rate = usd_rate(ctx.settings, ctx.fx, last_day(range))?;
    Some(UsdRate {
        value: round_rate(rate.value),
        date: rate.date,
        currency: currency.to_string(),
        varies: rate_varies(ctx.settings, ctx.fx, range),
    })
}

/// A rate as the page writes it: four decimals, rounded in Rust so the page
/// never adds a rounding of its own.
fn round_rate(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

/// Whether the rate of the range's days is not one value all along.
fn rate_varies(settings: &Settings, fx: &Fx, range: &Range) -> bool {
    let from = range.from.date_naive();
    let to = last_day(range);
    let Some(first) = usd_rate(settings, fx, from) else {
        return false;
    };
    let mut day = from;
    loop {
        match usd_rate(settings, fx, day) {
            Some(rate) if rate.value != first.value => return true,
            Some(_) => {}
            None => return false,
        }
        if day >= to {
            return false;
        }
        let Some(next) = day.succ_opt() else {
            return false;
        };
        day = next;
    }
}

/// The last calendar day a record of `range` can have: `to` itself, or the day
/// before it when `to` is its midnight (the range's end is exclusive).
fn last_day(range: &Range) -> NaiveDate {
    let day = range.to.date_naive();
    if range.to.time() == chrono::NaiveTime::MIN {
        day.pred_opt().unwrap_or(day)
    } else {
        day
    }
}

/// The detail of the project `key`, over the chosen hosts and accounts.
pub fn project_detail<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    q: &Query,
    key: &ProjectKey,
) -> Result<ProjectDetail, StatsError> {
    let range = range_of(q.range, ctx)?;
    project_detail_in(ctx, &range, q, key)
}

/// The detail of `key` in `range`; the page's [`project_detail`] takes the
/// range from its [`Query`], the tests name one.
pub(crate) fn project_detail_in<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    range: &Range,
    q: &Query,
    key: &ProjectKey,
) -> Result<ProjectDetail, StatsError> {
    let book = Book::load_in(
        ctx,
        range,
        q,
        Needs {
            sessions: true,
            ups: false,
        },
    )?;
    project_detail_from(&book, key)
}

fn project_detail_from<Tz: TimeZone + Copy>(
    book: &Book<Tz>,
    key: &ProjectKey,
) -> Result<ProjectDetail, StatsError> {
    let ctx = &book.ctx;
    let in_project = |booked: &&Booked| {
        let detail = ctx.projects.of(&ProjectId::of(key, &booked.host));
        let record = ctx
            .projects
            .of(&ProjectId::of(&booked.record.project, &booked.host));
        record.key == detail.key
    };
    let matching: Vec<&Booked> = book.records.iter().filter(in_project).collect();
    let known = ctx.projects.projects.iter().any(|project| {
        &project.key.key == key || project.joined.iter().any(|joined| &joined.key.key == key)
    });
    if matching.is_empty() && !known {
        return Err(StatsError::Message(format!(
            "unknown project {}",
            key_text(key)
        )));
    }

    let project = match matching.first() {
        Some(booked) => ctx.projects.of(&ProjectId::of(key, &booked.host)),
        None => ctx
            .projects
            .projects
            .iter()
            .find(|project| {
                &project.key.key == key
                    || project.joined.iter().any(|joined| &joined.key.key == key)
            })
            .cloned()
            .unwrap_or_else(|| ctx.projects.of(&ProjectId::of(key, ctx.history.host()))),
    };
    let name = project.name.clone();

    let mut bucket = Bucket::default();
    let mut answers = 0u64;
    let mut agent_answers = 0u64;
    let mut folder_buckets: BTreeMap<String, Bucket<'_>> = BTreeMap::new();
    for booked in &matching {
        bucket.add(booked);
        if booked.in_range {
            answers += u64::from(booked.record.answers);
            agent_answers += u64::from(booked.record.agent_answers);
        }
        let folder = folder_name(&project, &booked.host, &booked.record.cwd);
        folder_buckets.entry(folder).or_default().add(booked);
    }

    let sums = bucket.finish(book);
    let page_values = book.figures(None).api;
    let values = sums.values();
    let by_subscription = subscription_shares(
        ctx,
        &values,
        sums.by_subscription
            .iter()
            .filter(|(_, values)| values.api.is_some_and(|a| a > 0.0))
            .map(|(subscription, values)| {
                (
                    subscription
                        .as_ref()
                        .map(|subscription| account_id(ctx, subscription)),
                    values,
                )
            }),
    );
    let mut money_by_id: BTreeMap<Option<String>, Option<f64>> = BTreeMap::new();
    for (sub, vals) in &sums.by_subscription {
        let id = sub.as_ref().map(|sub| account_id(ctx, sub));
        let money = if sub.is_none() {
            None
        } else {
            full_half(
                vals.subscription,
                vals.subscription_partial,
                vals.subscription_missing.as_deref(),
            )
            .0
        };
        money_by_id.insert(id, money);
    }
    let by_subscription_money: Vec<(Option<String>, Option<f64>)> = by_subscription
        .iter()
        .map(|(id, _)| (id.clone(), money_by_id.get(id).copied().flatten()))
        .collect();

    let largest = largest_sessions(book, &matching, 4);

    let total_folders: usize = project.folders.values().map(Vec::len).sum();
    let mut folders: Vec<(String, u64, Values)> = if total_folders > 1 {
        folder_buckets
            .into_iter()
            .filter_map(|(folder, fbucket)| {
                let fsums = fbucket.finish(book);
                if fsums.has_in_range {
                    Some((folder, fsums.tokens.out, fsums.values()))
                } else {
                    None
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    folders.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    folders.truncate(3);

    Ok(ProjectDetail {
        name,
        tokens: sums.tokens,
        agent_share: if answers > 0 {
            agent_answers as f64 / answers as f64 * 100.0
        } else {
            0.0
        },
        values,
        by_subscription,
        by_subscription_money,
        share: share_of(&sums.values(), Some(&page_values)),
        sessions: sums.sessions,
        largest,
        folders,
    })
}

/// The largest sessions in `records` by `in_range` output tokens (shared by
/// Projects detail and Activity, with `worked_hours` counted by R9).
pub(crate) fn largest_sessions<Tz: TimeZone + Copy>(
    book: &Book<Tz>,
    records: &[&Booked],
    limit: usize,
) -> Vec<BigSession> {
    let ctx = &book.ctx;

    #[derive(Default)]
    struct Sum<'a> {
        host: String,
        session: String,
        project: String,
        tokens: Tokens,
        hours: BTreeSet<DateTime<Utc>>,
        by_model: BTreeMap<String, u64>,
        records: Vec<&'a Booked>,
    }

    let mut sums: BTreeMap<(String, String), Sum<'_>> = BTreeMap::new();
    for &booked in records {
        if !booked.in_range {
            continue;
        }
        let key = (booked.host.clone(), booked.record.session.clone());
        let sum = sums.entry(key).or_insert_with(|| Sum {
            host: booked.host.clone(),
            session: booked.record.session.clone(),
            project: ctx
                .projects
                .of(&ProjectId::of(&booked.record.project, &booked.host))
                .name,
            ..Sum::default()
        });
        sum.tokens += Tokens::from(&booked.record);
        // R9: an hour with agent work holds a chosen token record with output tokens.
        if booked.record.out > 0 {
            sum.hours
                .insert(local_hour_start(booked.record.t, &ctx.zone));
        }
        *sum.by_model.entry(booked.record.model.clone()).or_insert(0) += booked.record.out;
        sum.records.push(booked);
    }

    let mut newest_records: BTreeMap<(&str, &str), &SessionRecord> = BTreeMap::new();
    for hosted in &book.sessions {
        let record = &hosted.record;
        newest_records
            .entry((hosted.host.as_str(), record.session.as_str()))
            .and_modify(|newest| {
                if record.t > newest.t {
                    *newest = record;
                }
            })
            .or_insert(record);
    }

    let mut largest: Vec<BigSession> = sums
        .into_values()
        .map(|sum| {
            let (title, agents) = newest_records
                .get(&(sum.host.as_str(), sum.session.as_str()))
                .map_or((None, None), |record| {
                    (record.title.clone(), Some(record.agents_started))
                });
            let values = bucket_values(book, &sum.records);
            BigSession {
                label: session_label(&sum.project, &sum.session),
                title,
                project: sum.project,
                host: sum.host,
                model: most_output(&sum.by_model),
                worked_hours: sum.hours.len() as u32,
                tokens: sum.tokens,
                values,
                agents,
            }
        })
        .collect();
    largest.sort_by(|a, b| {
        b.tokens
            .out
            .cmp(&a.tokens.out)
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| a.host.cmp(&b.host))
    });
    largest.truncate(limit);
    largest
}

/// Build the two halves of [`Values`] for a bucket of [`Booked`] records:
/// - API half from `in_range` records, excluding `Missing::NoPrice` (R6). When
///   the bucket has `in_range` records and every one of them lacks a model
///   price, the API half is `None` (never a made-up `0.0`).
/// - Subscription half from `cell_in_range` records, excluding `Missing::NoPrice`
///   (R5).
pub(crate) fn bucket_values<Tz: TimeZone + Copy>(book: &Book<Tz>, records: &[&Booked]) -> Values {
    let mut has_in_range = false;
    let mut first_no_price: Option<String> = None;
    let mut priced_api_records: Vec<&Booked> = Vec::new();
    for &booked in records {
        if !booked.in_range {
            continue;
        }
        has_in_range = true;
        if let Some(Missing::NoPrice { .. }) = &booked.valued.api_missing {
            if first_no_price.is_none() {
                first_no_price = booked.valued.api_missing.as_ref().map(ToString::to_string);
            }
        } else {
            priced_api_records.push(booked);
        }
    }
    let api_part = if has_in_range && priced_api_records.is_empty() {
        Values {
            api: None,
            api_currency: None,
            api_missing: first_no_price,
            api_partial: false,
            subscription: Some(0.0),
            currency: book.ctx.settings.currency.clone(),
            subscription_missing: None,
            subscription_partial: false,
        }
    } else {
        book.api_values(priced_api_records)
    };

    let sub_valued: Vec<Valued> = records
        .iter()
        .filter(|booked| {
            booked.cell_in_range
                && !matches!(
                    booked.valued.subscription_missing,
                    Some(Missing::NoPrice { .. })
                )
        })
        .map(|booked| booked.valued.clone())
        .collect();
    let sub_part = Values::of(&sub_valued, book.ctx.settings, book.ctx.fx, book.range.to);

    Values {
        api: api_part.api,
        api_currency: api_part.api_currency,
        api_missing: api_part.api_missing,
        api_partial: api_part.api_partial,
        subscription: sub_part.subscription,
        currency: sub_part.currency,
        subscription_missing: sub_part.subscription_missing,
        subscription_partial: sub_part.subscription_partial,
    }
}

/// One chosen token record of the page, attached to its joined project root.
struct Entry<'a> {
    booked: &'a Booked,
    root: ProjectId,
}

/// Records collected for one node, org, or folder before finishing into [`Sums`].
#[derive(Default)]
struct Bucket<'a> {
    records: Vec<&'a Booked>,
}

impl<'a> Bucket<'a> {
    fn add(&mut self, booked: &'a Booked) {
        self.records.push(booked);
    }

    fn extend(&mut self, other: &Bucket<'a>) {
        self.records.extend(other.records.iter().copied());
    }

    fn finish<Tz: TimeZone + Copy>(&self, book: &Book<Tz>) -> Sums {
        let mut tokens = Tokens::default();
        let mut sessions: BTreeSet<(&str, &str)> = BTreeSet::new();
        let mut has_in_range = false;
        let mut by_sub_records: BTreeMap<Option<AccountRef>, Vec<&Booked>> = BTreeMap::new();
        for &booked in &self.records {
            if booked.in_range {
                has_in_range = true;
                tokens += Tokens::from(&booked.record);
                sessions.insert((booked.host.as_str(), booked.record.session.as_str()));
            }
            by_sub_records
                .entry(booked.valued.account.clone())
                .or_default()
                .push(booked);
        }
        let values = bucket_values(book, &self.records);
        let by_subscription = by_sub_records
            .into_iter()
            .map(|(sub, recs)| (sub, bucket_values(book, &recs)))
            .collect();
        Sums {
            tokens,
            values,
            by_subscription,
            sessions: sessions.len() as u32,
            has_in_range,
        }
    }
}

/// Finished sums of a node, organization, or folder.
struct Sums {
    tokens: Tokens,
    values: Values,
    /// The records' two values by subscription: a Claude account, a provider
    /// subscription, or `None` for work without a known subscription.
    by_subscription: BTreeMap<Option<AccountRef>, Values>,
    sessions: u32,
    has_in_range: bool,
}

impl Sums {
    fn values(&self) -> Values {
        self.values.clone()
    }

    fn api(&self) -> Option<f64> {
        self.values.api
    }
}

/// One organization of the tree, with its projects and their sums.
struct OrgRow<'a> {
    identity: Option<String>,
    name: String,
    members: Vec<ProjectId>,
    sums: Sums,
    records: Vec<&'a Booked>,
}

/// What a node row is, before its numbers are added.
struct NodeLabel {
    kind: NodeKind,
    name: String,
    key: Option<ProjectKey>,
    org_accounts: Vec<String>,
}

fn node_from<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    label: NodeLabel,
    sums: &Sums,
    page: &Values,
) -> Node {
    let level = match label.kind {
        NodeKind::Org => 0,
        NodeKind::Project => 1,
        NodeKind::Folder => 2,
    };
    let values = sums.values();
    let by_subscription = subscription_shares(
        ctx,
        &values,
        sums.by_subscription
            .iter()
            .filter(|(_, values)| values.api.is_some_and(|a| a > 0.0))
            .map(|(subscription, values)| {
                (
                    subscription
                        .as_ref()
                        .map(|subscription| account_id(ctx, subscription)),
                    values,
                )
            }),
    );
    Node {
        kind: label.kind,
        level,
        name: label.name,
        key: label.key,
        org_accounts: label.org_accounts,
        tokens: sums.tokens,
        share: share_of(&values, Some(page)),
        values,
        by_subscription,
        sessions: sums.sessions,
    }
}

/// A value as a share of the page's total, in %: unknown when either value has
/// no priced API part or the total is zero, never a made-up 0 %.
fn share_of(values: &Values, page: Option<&Values>) -> Option<f64> {
    let api = priced_api(values);
    let total = page.and_then(priced_api);
    match (api, total) {
        (Some(api), Some(total)) if total > 0.0 => Some(api / total * 100.0),
        _ => None,
    }
}

/// The subscription value of the chosen subscriptions in one organization, in
/// the subscriptions' order; `None` when a record of it has no subscription
/// value, and a measured zero when it has no record there.
fn org_cells(org: &OrgRow, subscriptions: &[AccountRef]) -> Vec<Option<f64>> {
    subscriptions
        .iter()
        .map(
            |subscription| match org.sums.by_subscription.get(&Some(subscription.clone())) {
                Some(values) => {
                    full_half(
                        values.subscription,
                        values.subscription_partial,
                        values.subscription_missing.as_deref(),
                    )
                    .0
                }
                None => Some(0.0),
            },
        )
        .collect()
}

/// The sentences of one organization that has accounts of its own. A share,
/// ratio or percent is computed only from halves that are not partial (R3): a
/// sentence whose figure would come from a partial value is left out, as it was
/// before R3 when the value was missing.
fn org_sentences<Tz: TimeZone + Copy>(
    ctx: &Ctx<Tz>,
    org: &OrgRow,
    orgs: &[OrgRow],
    currency: Option<&str>,
) -> Vec<String> {
    let Some(identity) = &org.identity else {
        return Vec::new();
    };
    let Some(known) = ctx.projects.orgs.iter().find(|known| &known.id == identity) else {
        return Vec::new();
    };
    if known.accounts.is_empty() {
        return Vec::new();
    }
    let values = org.sums.values();
    let (total, _) = full_half(
        values.subscription,
        values.subscription_partial,
        values.subscription_missing.as_deref(),
    );
    let Some(total) = total else {
        return Vec::new();
    };
    let own: BTreeSet<AccountRef> = known.accounts.iter().cloned().collect();
    let own_parts: Vec<&Values> = own
        .iter()
        .filter_map(|account| org.sums.by_subscription.get(&Some(account.clone())))
        .collect();
    let own_sub = if own_parts.is_empty() {
        0.0
    } else {
        let sum = Values::sum(&own_parts);
        let (value, _) = full_half(
            sum.subscription,
            sum.subscription_partial,
            sum.subscription_missing.as_deref(),
        );
        match value {
            Some(value) => value,
            None => return Vec::new(),
        }
    };
    let share = if total > 0.0 {
        own_sub / total * 100.0
    } else {
        0.0
    };
    let abbrs: Vec<String> = known
        .accounts
        .iter()
        .map(|account| account_abbr(ctx, account))
        .collect();
    let names = join_names(&abbrs);
    let (verb, noun) = if known.accounts.len() == 1 {
        ("is", "subscription")
    } else {
        ("are", "subscriptions")
    };
    let mut sentences = vec![format!(
        "{names} {verb} {}'s {noun}. It covered {} of the work for {}.",
        org.name,
        percent_text(share),
        org.name
    )];

    if share < 100.0 {
        if let Some(currency) = currency {
            // The sentences speak of an organization's own Claude accounts only;
            // provider subscriptions have their own matrix columns.
            let others: Vec<(&AccountRef, &Values)> = org
                .sums
                .by_subscription
                .iter()
                .filter_map(|(account, values)| account.as_ref().map(|account| (account, values)))
                .filter(|(account, _)| account.is_claude() && !own.contains(*account))
                .collect();
            let other_parts: Vec<&Values> = others.iter().map(|(_, values)| *values).collect();
            let amount = if other_parts.is_empty() {
                Some(0.0)
            } else {
                let sum = Values::sum(&other_parts);
                full_half(
                    sum.subscription,
                    sum.subscription_partial,
                    sum.subscription_missing.as_deref(),
                )
                .0
            };
            if let Some(amount) = amount.filter(|amount| *amount > 0.0) {
                let mut others: Vec<(&AccountRef, f64)> = others
                    .iter()
                    .filter_map(|(account, values)| {
                        values
                            .subscription
                            .filter(|value| *value > 0.0)
                            .map(|value| (*account, value))
                    })
                    .collect();
                others.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
                let names: Vec<String> = others
                    .iter()
                    .map(|(account, _)| account_abbr(ctx, account))
                    .collect();
                sentences[0].push_str(&format!(
                    " The rest ran on {}: {} of their value.",
                    join_names(&names),
                    money_text(amount, currency)
                ));
            }
        }
    }

    if let Some(currency) = currency {
        let mut other_orgs: Vec<String> = Vec::new();
        let mut carried_parts: Vec<&Values> = Vec::new();
        let mut carried_partial = false;
        for other in orgs {
            if other.identity == org.identity {
                continue;
            }
            let parts: Vec<&Values> = own
                .iter()
                .filter_map(|account| other.sums.by_subscription.get(&Some(account.clone())))
                .collect();
            if parts.is_empty() {
                continue;
            }
            let sum = Values::sum(&parts);
            if sum.subscription_partial {
                carried_partial = true;
                continue;
            }
            let (value, _) = full_half(
                sum.subscription,
                sum.subscription_partial,
                sum.subscription_missing.as_deref(),
            );
            if value.is_some_and(|value| value > 0.0) {
                carried_parts.extend(parts);
                other_orgs.push(other.name.clone());
            }
        }
        let carried = if carried_partial || carried_parts.is_empty() {
            None
        } else {
            let sum = Values::sum(&carried_parts);
            full_half(
                sum.subscription,
                sum.subscription_partial,
                sum.subscription_missing.as_deref(),
            )
            .0
        };
        if let Some(carried) = carried.filter(|carried| *carried > 0.0) {
            if !other_orgs.is_empty() {
                sentences.push(format!(
                    "The other way round: {names} carried {} of work for {}.",
                    money_text(carried, currency),
                    join_names(&other_orgs)
                ));
            }
        }
    }
    sentences
}

/// The shown name of an organization identity; a project without one is under
/// `Unassigned`.
fn org_name<Tz: TimeZone + Copy>(ctx: &Ctx<Tz>, identity: &Option<String>) -> String {
    match identity {
        Some(identity) => ctx
            .projects
            .orgs
            .iter()
            .find(|org| &org.id == identity)
            .map(|org| org.name.clone())
            .unwrap_or_else(|| identity.clone()),
        None => "Unassigned".to_string(),
    }
}

fn api_of(sums: &BTreeMap<ProjectId, Sums>, key: &ProjectId) -> Option<f64> {
    sums.get(key).and_then(|sums| sums.api())
}

/// Largest API value first, a node without one last.
fn api_order(a: Option<f64>, b: Option<f64>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => b.total_cmp(&a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// What a record's folder is when it lies at its host's root.
const TOP_FOLDER: &str = "(top folder)";

/// The folder of `cwd` below the project's root on `host`: the first path part,
/// or [`TOP_FOLDER`].
pub(crate) fn folder_name(project: &Project, host: &str, cwd: &str) -> String {
    let folders = project.folders.get(host).map(Vec::as_slice).unwrap_or(&[]);
    let root = common_parent(folders);
    let parts = path_parts(cwd);
    if root.is_empty() || parts.len() <= root.len() || parts[..root.len()] != root[..] {
        return TOP_FOLDER.to_string();
    }
    parts[root.len()].to_string()
}

/// The common parent of some folders, as path parts.
fn common_parent(folders: &[String]) -> Vec<&str> {
    let mut folders = folders.iter().map(|folder| path_parts(folder));
    let Some(first) = folders.next() else {
        return Vec::new();
    };
    let mut common = first;
    for parts in folders {
        let shared = common
            .iter()
            .zip(&parts)
            .take_while(|(a, b)| a == b)
            .count();
        common.truncate(shared);
        if common.is_empty() {
            break;
        }
    }
    common
}

/// A path as its parts, for Unix and Windows folders.
fn path_parts(path: &str) -> Vec<&str> {
    path.split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect()
}

fn key_text(key: &ProjectKey) -> String {
    match key {
        ProjectKey::Repo(repo) => format!("repository {repo}"),
        ProjectKey::Folder(folder) => format!("folder {folder}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::history::{
        Event, EventKind, HistoryDir, LimitSample, Sample, Source, TokenRecord, WindowRecord,
    };
    use crate::projects::{ProjectEdit, ProjectsLogRecord};
    use crate::stats::tests::{
        all, append_codex_records, codex_ref, provider_subscription, tiny, utc,
    };
    use crate::stats::Range;

    /// The plan's range: 2 Nov .. 16 Nov.
    fn two_weeks() -> Range {
        Range {
            from: utc("2026-11-02T00:00:00Z"),
            to: utc("2026-11-16T00:00:00Z"),
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.001
    }

    fn atlas() -> ProjectKey {
        ProjectKey::Repo("github.com/sam/atlas".to_string())
    }

    /// The project log line that makes AC acme's subscription.
    fn with_acme_account(tiny: &crate::stats::tests::Tiny) -> crate::projects::Projects {
        tiny.history
            .append(&ProjectsLogRecord {
                t: utc("2026-11-01T00:00:00Z"),
                edit: ProjectEdit::AccountOrg {
                    account: tiny.ac_ref(),
                    org: Some("acme".to_string()),
                },
            })
            .expect("the acme account link");
        let (projects, warnings) =
            crate::projects::load(&tiny.history, &tiny.accounts).expect("the projects");
        assert!(warnings.is_empty(), "project read warnings: {warnings:?}");
        projects
    }

    /// A token record the test adds to the fixture's history.
    fn record(
        t: &str,
        session: &str,
        cwd: &str,
        project: ProjectKey,
        model: &str,
        out: u64,
    ) -> TokenRecord {
        TokenRecord {
            t: utc(t),
            minutes: 60,
            session: session.to_string(),
            cwd: cwd.to_string(),
            project,
            model: model.to_string(),
            input: 0,
            out,
            cw: 0,
            cr: 0,
            answers: 1,
            agent_answers: 0,
            company: None,
        }
    }

    fn node<'a>(page: &'a ProjectsPage, name: &str) -> &'a Node {
        page.nodes
            .iter()
            .find(|node| node.name == name)
            .unwrap_or_else(|| panic!("the node {name}"))
    }

    #[test]
    fn the_tree() {
        let tiny = tiny();
        let page = projects_page_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();

        let names: Vec<&str> = page.nodes.iter().map(|node| node.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["sam", "atlas", "engine", "frontend", "acme", "acme-kb"]
        );
        assert_eq!(page.nodes[0].kind, NodeKind::Org);
        assert_eq!(page.nodes[0].level, 0);
        let acme = node(&page, "acme");
        assert_eq!(acme.kind, NodeKind::Org);
        assert_eq!(acme.level, 0);

        let atlas = node(&page, "atlas");
        assert_eq!(atlas.kind, NodeKind::Project);
        assert_eq!(atlas.level, 1);
        assert_eq!(atlas.key, Some(self::atlas()));
        assert_eq!(atlas.values.api, Some(120.0));
        assert!(close(atlas.values.subscription.unwrap(), 103.846));
        assert!(close(atlas.share.unwrap(), 85.714));
        assert_eq!(atlas.sessions, 3);

        let engine = node(&page, "engine");
        assert_eq!(engine.kind, NodeKind::Folder);
        assert_eq!(engine.level, 2);
        assert_eq!(engine.key, None);
        assert_eq!(engine.values.api, Some(60.0));
        let frontend = node(&page, "frontend");
        assert_eq!(frontend.values.api, Some(60.0));

        let acme_kb = node(&page, "acme-kb");
        assert_eq!(acme_kb.kind, NodeKind::Project);
        assert_eq!(acme_kb.level, 1);
        assert!(close(acme_kb.values.subscription.unwrap(), 16.154));
        assert_eq!(acme_kb.sessions, 1);
    }

    #[test]
    fn by_subscription_of_atlas() {
        let tiny = tiny();
        let page = projects_page_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();

        let atlas = node(&page, "atlas");
        assert_eq!(atlas.by_subscription.len(), 2);
        let lb = atlas
            .by_subscription
            .iter()
            .find(|(account, _)| account.as_deref() == Some(&tiny.lb().id))
            .expect("LB's share");
        let ac = atlas
            .by_subscription
            .iter()
            .find(|(account, _)| account.as_deref() == Some(&tiny.ac().id))
            .expect("AC's share");
        assert!(close(lb.1, 50.0), "LB {}", lb.1);
        assert!(close(ac.1, 50.0), "AC {}", ac.1);
    }

    #[test]
    fn the_matrix_subscription_columns() {
        let tiny = tiny();
        let projects = with_acme_account(&tiny);
        let ctx = Ctx {
            projects: &projects,
            ..tiny.ctx()
        };
        let page = projects_page_in(&ctx, &two_weeks(), &all()).unwrap();

        let matrix = &page.matrix;
        assert_eq!(matrix.orgs, vec!["sam", "acme"]);
        assert_eq!(
            matrix.subscriptions,
            vec![tiny.lb().id.clone(), tiny.ac().id.clone()]
        );
        let cell = |org: &str, subscription: &str| -> Option<f64> {
            let org = matrix
                .orgs
                .iter()
                .position(|name| name == org)
                .expect("the organization");
            let subscription = matrix
                .subscriptions
                .iter()
                .position(|id| id == subscription)
                .expect("the subscription");
            matrix.cells[org][subscription]
        };
        assert!(close(
            cell("sam", &tiny.lb().id).expect("LB's cell"),
            74.769
        ));
        assert!(close(
            cell("sam", &tiny.ac().id).expect("AC's cell"),
            29.077
        ));
        assert!(close(
            cell("acme", &tiny.ac().id).expect("AC's acme cell"),
            16.154
        ));
        assert_eq!(cell("acme", &tiny.lb().id), Some(0.0));
    }

    #[test]
    fn the_matrix_totals_are_the_sums_of_its_cells() {
        let tiny = tiny();
        let projects = with_acme_account(&tiny);
        let ctx = Ctx {
            projects: &projects,
            ..tiny.ctx()
        };
        let page = projects_page_in(&ctx, &two_weeks(), &all()).unwrap();
        let matrix = &page.matrix;

        let sum_of = |cells: &[Option<f64>]| -> f64 {
            cells
                .iter()
                .map(|cell| cell.expect("the fixture's cells all have a value"))
                .sum()
        };
        let org = |name: &str| {
            matrix
                .orgs
                .iter()
                .position(|org| org == name)
                .expect("the organization")
        };
        let subscription = |id: &str| {
            matrix
                .subscriptions
                .iter()
                .position(|subscription| subscription == id)
                .expect("the subscription")
        };

        for (row, total) in matrix.cells.iter().zip(&matrix.row_totals) {
            assert!(close(total.subscription.unwrap(), sum_of(row)));
            assert!(
                !total.subscription_partial,
                "every cell of the row is known"
            );
        }
        for column in 0..matrix.subscriptions.len() {
            let cells: Vec<Option<f64>> = matrix.cells.iter().map(|row| row[column]).collect();
            assert!(close(
                matrix.column_totals[column].subscription.unwrap(),
                sum_of(&cells)
            ));
        }
        let all: Vec<Option<f64>> = matrix.cells.iter().flatten().copied().collect();
        assert!(close(matrix.total.subscription.unwrap(), sum_of(&all)));

        // The fixture's values: sam 74.769 + 29.077, acme 16.154; LB 74.769,
        // AC 29.077 + 16.154, and every cell 120 EUR together.
        assert!(close(
            matrix.row_totals[org("sam")].subscription.unwrap(),
            74.769 + 29.077
        ));
        assert!(close(
            matrix.row_totals[org("acme")].subscription.unwrap(),
            16.154
        ));
        assert!(close(
            matrix.column_totals[subscription(&tiny.lb().id)]
                .subscription
                .unwrap(),
            74.769
        ));
        assert!(close(
            matrix.column_totals[subscription(&tiny.ac().id)]
                .subscription
                .unwrap(),
            29.077 + 16.154
        ));
        assert!(close(matrix.total.subscription.unwrap(), 120.0));

        // The page reads these keys: `rowTotals`, `columnTotals` and `total`,
        // each a `Values` (J-4 draws them with `valueNode`).
        let json = serde_json::to_value(&page).expect("the page's JSON shape");
        assert!(json["matrix"]["rowTotals"].is_array());
        assert!(json["matrix"]["rowTotals"][0].is_object());
        assert!(json["matrix"]["columnTotals"].is_array());
        assert!(json["matrix"]["columnTotals"][0].is_object());
        assert!(json["matrix"]["total"].is_object());
    }

    #[test]
    fn the_matrix_sentences() {
        let tiny = tiny();
        let projects = with_acme_account(&tiny);
        let ctx = Ctx {
            projects: &projects,
            ..tiny.ctx()
        };
        let page = projects_page_in(&ctx, &two_weeks(), &all()).unwrap();

        assert_eq!(
            page.matrix.sentences,
            vec![
                "AC is acme's subscription. It covered 100 % of the work for acme.".to_string(),
                "The other way round: AC carried 29 EUR of work for sam.".to_string(),
            ]
        );
    }

    #[test]
    fn the_usd_rate_is_the_pages_rate_with_its_date() {
        let mut tiny = tiny();
        let date = NaiveDate::from_ymd_opt(2026, 11, 13).expect("the rate's date");
        tiny.fx.take(date, 0.9048);

        let page = projects_page_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        assert_eq!(
            page.usd_rate,
            Some(UsdRate {
                value: 0.9048,
                date: Some(date),
                currency: "EUR".to_string(),
                // The fixture's 1:1 point of 1 Jan is another rate in this range.
                varies: true,
            })
        );
        // The page reads `usdRate.value`, `usdRate.date`, `usdRate.currency` and
        // `usdRate.varies`.
        let json = serde_json::to_value(&page).expect("the page's JSON shape");
        assert_eq!(
            json["usdRate"],
            serde_json::json!({
                "value": 0.9048,
                "date": "2026-11-13",
                "currency": "EUR",
                // The fixture's 1:1 point of 1 Jan is another rate in this range.
                "varies": true,
            })
        );
    }

    #[test]
    fn tokens_without_an_account_count_for_the_project_only() {
        let tiny = tiny();
        let engine = "/home/sam/projects/atlas/engine";
        tiny.history
            .append(&record(
                "2026-11-01T09:00:00Z",
                "s0",
                engine,
                atlas(),
                "claude-opus-5-5",
                1_000_000,
            ))
            .expect("a record before the first live event");
        let range = Range {
            from: utc("2026-11-01T00:00:00Z"),
            to: utc("2026-11-16T00:00:00Z"),
        };

        let page = projects_page_in(&tiny.ctx(), &range, &all()).unwrap();
        let atlas = node(&page, "atlas");
        assert_eq!(atlas.tokens.out, 7_000_000);
        assert_eq!(atlas.values.api, Some(140.0));
        assert!(
            atlas.values.subscription.is_some(),
            "the known part of the subscription stays: {:?}",
            atlas.values
        );
        assert!(
            !atlas.values.subscription_partial,
            "an unknown-account record is outside paid periods (R5) and does not mark Used partial"
        );
        assert!(
            atlas
                .by_subscription
                .iter()
                .any(|(id, share)| id.is_none() && *share > 0.0),
            "unknown-account work appears as None in by_subscription: {:?}",
            atlas.by_subscription
        );
    }

    #[test]
    fn a_model_without_a_price_is_named() {
        let tiny = tiny();
        let engine = "/home/sam/projects/atlas/engine";
        tiny.history
            .append(&record(
                "2026-11-15T09:00:00Z",
                "s5",
                engine,
                atlas(),
                "claude-x",
                1_000_000,
            ))
            .expect("a record without a price");

        let page = projects_page_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        assert_eq!(
            page.notes.unpriced_models,
            vec![crate::stats::ledger::UnpricedModel {
                model: "claude-x".to_string(),
                tokens: 1_000_000,
            }]
        );
        let atlas = node(&page, "atlas");
        assert_eq!(atlas.tokens.out, 7_000_000);
        assert_eq!(
            atlas.values.api,
            Some(120.0),
            "the priced records' API value stays intact: {:?}",
            atlas.values
        );
        assert!(
            !atlas.values.api_partial,
            "an unpriced model is left out of API value and named in notes (R6)"
        );
        assert!(
            atlas.values.subscription.is_some(),
            "the priced records' subscription money stays intact"
        );
        assert!(
            !atlas.values.subscription_partial,
            "an unpriced model takes no share and does not block the week's priced records (R5)"
        );
    }

    #[test]
    fn the_detail_of_atlas() {
        let tiny = tiny();
        let detail = project_detail_in(&tiny.ctx(), &two_weeks(), &all(), &atlas()).unwrap();

        assert_eq!(detail.name, "atlas");
        assert_eq!(detail.tokens.out, 6_000_000);
        assert_eq!(detail.sessions, 3);
        assert!(close(detail.values.subscription.unwrap(), 103.846));
        assert_eq!(detail.values.api, Some(120.0));
        assert_eq!(detail.largest.len(), 3);
        assert_eq!(detail.folders.len(), 2);
        assert_eq!(detail.folders[0].0, "engine");
        assert_eq!(detail.folders[0].1, 3_000_000);
        assert_eq!(detail.folders[1].0, "frontend");
        assert_eq!(detail.folders[1].1, 3_000_000);
    }

    #[test]
    fn a_projects_share_is_its_part_of_all_use() {
        let tiny = tiny();
        let page = projects_page_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        let all_use: f64 = page
            .nodes
            .iter()
            .filter(|node| node.kind == NodeKind::Project)
            .filter_map(|node| node.values.api)
            .sum();

        let atlas_detail = project_detail_in(&tiny.ctx(), &two_weeks(), &all(), &atlas()).unwrap();
        let atlas_share = atlas_detail.values.api.unwrap() / all_use * 100.0;
        assert!(
            close(atlas_detail.share.unwrap(), atlas_share),
            "atlas {:?} is not {} of all use",
            atlas_detail.share,
            atlas_share
        );
        assert!(close(atlas_detail.share.unwrap(), 120.0 / 140.0 * 100.0));
        assert_eq!(
            atlas_detail.share,
            node(&page, "atlas").share,
            "the detail shows the tree's share of all use"
        );

        let acme_kb = ProjectKey::Repo("github.com/acme/acme-kb".to_string());
        let kb_detail = project_detail_in(&tiny.ctx(), &two_weeks(), &all(), &acme_kb).unwrap();
        let kb_share = kb_detail.values.api.unwrap() / all_use * 100.0;
        assert!(close(kb_detail.share.unwrap(), kb_share));
        assert!(close(kb_detail.share.unwrap(), 20.0 / 140.0 * 100.0));
    }

    #[test]
    fn an_unknown_project_is_an_error() {
        let tiny = tiny();
        let key = ProjectKey::Repo("github.com/sam/missing".to_string());

        let error = project_detail_in(&tiny.ctx(), &two_weeks(), &all(), &key).unwrap_err();
        assert!(
            error.to_string().contains("github.com/sam/missing"),
            "the error names the project: {error}"
        );
    }

    #[test]
    fn the_account_filter_applies() {
        let tiny = tiny();
        let query = Query {
            range: crate::stats::RangeKey::All,
            accounts: vec![tiny.lb().id.clone()],
            host: None,
        };
        let page = projects_page_in(&tiny.ctx(), &two_weeks(), &query).unwrap();

        assert!(
            page.nodes.iter().all(|node| node.name != "acme-kb"),
            "acme-kb is on the page: {:#?}",
            page.nodes.iter().map(|node| &node.name).collect::<Vec<_>>()
        );
        let atlas = node(&page, "atlas");
        assert_eq!(atlas.values.api, Some(60.0));
    }

    /// Codex's price: 10 USD per million output tokens, at the fixture's
    /// rate of 1.
    fn price_codex(tiny: &mut crate::stats::tests::Tiny) {
        tiny.prices.models.insert(
            crate::money::price_key("openai", "gpt-6.1-sol"),
            vec![crate::money::PricePoint {
                from: utc("2026-01-01T00:00:00Z"),
                price: crate::money::ModelPrice {
                    input: 1.25,
                    output: 10.0,
                    cache_write: 0.0,
                    cache_read: 0.125,
                    tiered: false,
                },
            }],
        );
    }

    /// A Codex record on atlas with no stored OpenAI subscription names no
    /// subscription: it is the `None` part of `by_subscription`, not a Claude
    /// account, and it is not in the unknown account's tokens or in a matrix
    /// cell. The account chips choose each provider by its subscription
    /// (decision P-2 8): choosing LB alone leaves only LB's own work.
    #[test]
    fn codex_work_without_a_named_subscription_is_unknown() {
        let mut tiny = tiny();
        price_codex(&mut tiny);
        let before = projects_page_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        tiny.history
            .append(&record(
                "2026-11-10T10:00:00Z",
                "019a7c3e-4b2a-7d3f-9e6a-b8c52f0a1d7e",
                "/home/sam/projects/atlas/engine",
                atlas(),
                "gpt-6.1-sol",
                3_000_000,
            ))
            .expect("a Codex record");

        let page = projects_page_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        let atlas_node = node(&page, "atlas");
        assert_eq!(
            atlas_node.values.api,
            Some(150.0),
            "120 EUR of Claude, 30 of Codex"
        );
        assert_eq!(
            atlas_node.by_subscription.len(),
            3,
            "{:?}",
            atlas_node.by_subscription
        );
        let unknown = atlas_node
            .by_subscription
            .iter()
            .find(|(subscription, _)| subscription.is_none())
            .expect("the Codex work's unknown subscription");
        assert!(close(unknown.1, 20.0), "the unknown part {}", unknown.1);
        assert!(atlas_node
            .by_subscription
            .iter()
            .filter(|(subscription, _)| subscription.is_some())
            .all(|(_, share)| close(*share, 40.0)));
        let json = serde_json::to_value(atlas_node).expect("the node's JSON shape");
        assert_eq!(
            json["bySubscription"],
            serde_json::json!([
                [tiny.lb().id.clone(), 40.0],
                [tiny.ac().id.clone(), 40.0],
                [serde_json::Value::Null, 20.0],
            ]),
            "the chip ids, and null for work without a known subscription"
        );
        assert_eq!(page.matrix, before.matrix, "Codex is in no matrix cell");

        let only_lb = Query {
            range: crate::stats::RangeKey::All,
            accounts: vec![tiny.lb().id.clone()],
            host: None,
        };
        let page = projects_page_in(&tiny.ctx(), &two_weeks(), &only_lb).unwrap();
        let atlas_node = node(&page, "atlas");
        assert_eq!(
            atlas_node.values.api,
            Some(60.0),
            "only LB's own work: the Codex work's subscription is none the query names"
        );
        assert_eq!(atlas_node.by_subscription.len(), 1);
        let detail = project_detail_in(&tiny.ctx(), &two_weeks(), &only_lb, &atlas()).unwrap();
        assert_eq!(detail.values.api, Some(60.0));
    }

    /// A Codex record on atlas with a stored OpenAI subscription is part of OA
    /// everywhere: a part of the node's `by_subscription`, the matrix's OA
    /// column and the row total over the subscriptions (R2).
    #[test]
    fn provider_work_is_a_part_of_its_subscription() {
        let mut tiny = tiny();
        price_codex(&mut tiny);
        let oa = codex_ref();
        tiny.provider_subscriptions = vec![provider_subscription(&oa, "OA", Some(23.0))];
        // The OpenAI subscription's week of 7 Nov .. 14 Nov, with 12 % used.
        append_codex_records(&tiny.history, utc("2026-11-14T09:00:00Z"));
        tiny.history
            .append(&record(
                "2026-11-10T10:00:00Z",
                "019a7c3e-4b2a-7d3f-9e6a-b8c52f0a1d7e",
                "/home/sam/projects/atlas/engine",
                atlas(),
                "gpt-6.1-sol",
                1_000_000,
            ))
            .expect("a Codex record");

        let page = projects_page_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        let atlas_node = node(&page, "atlas");
        assert_eq!(
            atlas_node.values.api,
            Some(130.0),
            "120 EUR of Claude, 10 of Codex"
        );
        let oa_share = atlas_node
            .by_subscription
            .iter()
            .find(|(subscription, _)| subscription.as_deref() == Some(&oa.acc))
            .expect("OA's share of atlas");
        assert!(close(oa_share.1, 10.0 / 130.0 * 100.0), "OA {}", oa_share.1);

        let matrix = &page.matrix;
        assert_eq!(
            matrix.subscriptions,
            vec![tiny.lb().id.clone(), tiny.ac().id.clone(), oa.acc.clone()],
            "the provider subscription follows the accounts, in the chips' order"
        );
        let sam = matrix
            .orgs
            .iter()
            .position(|org| org == "sam")
            .expect("sam's row");
        let oa_column = matrix
            .subscriptions
            .iter()
            .position(|subscription| subscription == &oa.acc)
            .expect("OA's column");
        // 12 % of one week's share of the 23 EUR monthly price.
        let oa_week = 23.0 * 12.0 / 52.0;
        let oa_used = oa_week * 12.0 / 100.0;
        assert!(
            close(matrix.cells[sam][oa_column].expect("OA's cell"), oa_used),
            "OA's cell: {:?}",
            matrix.cells[sam][oa_column]
        );
        assert!(
            close(
                matrix.row_totals[sam].subscription.expect("the row total"),
                74.769 + 29.077 + oa_used
            ),
            "the provider column counts in the row total: {:?}",
            matrix.row_totals[sam]
        );
        assert!(!matrix.row_totals[sam].subscription_partial);

        let detail = project_detail_in(&tiny.ctx(), &two_weeks(), &all(), &atlas()).unwrap();
        let detail_share = detail
            .by_subscription
            .iter()
            .find(|(subscription, _)| subscription.as_deref() == Some(&oa.acc))
            .expect("OA's share of the project");
        assert!(close(detail_share.1, oa_share.1));
    }

    /// An Ollama record whose subscription has no price makes its cell unknown,
    /// never a measured 0; the row and the grand total keep the known part and
    /// say why they are partial (R3).
    #[test]
    fn an_unpriced_provider_cell_is_none_and_the_row_total_is_partial() {
        let mut tiny = tiny();
        let ollama = crate::money::ollama_subscription();
        tiny.provider_subscriptions = vec![provider_subscription(&ollama, "OL", None)];
        tiny.prices.take(
            BTreeMap::from([(
                "ollama-cloud/deepseek-v4.1-flash".to_string(),
                crate::money::ModelPrice {
                    input: 1.0,
                    output: 10.0,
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
            src: Source::Poll,
            l: vec![LimitSample {
                k: crate::api::LimitKind::Other("monthly_credits".to_string()),
                m: None,
                p: percent,
                // Ends inside `two_weeks()` (2 Nov .. 16 Nov) so the month cell lies in range (R2, R5).
                r: Some(utc("2026-11-15T22:00:00Z")),
                b: false,
            }],
        };
        tiny.history
            .append(&month("2026-11-02T00:00:00Z", 10.0))
            .expect("Ollama's first reading");
        tiny.history
            .append(&month("2026-11-15T00:00:00Z", 60.0))
            .expect("Ollama's newest reading");
        tiny.history
            .append(&record(
                "2026-11-10T10:00:00Z",
                "5d3b8c2a-6e1f-4b7a-9c4d-2f8e1a3b5c70",
                "/home/sam/projects/atlas/engine",
                atlas(),
                "deepseek-v4.1-flash:cloud",
                1_000_000,
            ))
            .expect("an Ollama record");

        let page = projects_page_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        let matrix = &page.matrix;
        let sam = matrix
            .orgs
            .iter()
            .position(|org| org == "sam")
            .expect("sam's row");
        let ol_column = matrix
            .subscriptions
            .iter()
            .position(|subscription| subscription == &ollama.acc)
            .expect("OL's column");
        assert_eq!(
            matrix.cells[sam][ol_column], None,
            "a subscription without a price has no cell value, not 0"
        );
        assert!(
            close(
                matrix.row_totals[sam].subscription.expect("the known part"),
                74.769 + 29.077
            ),
            "the row keeps its known part: {:?}",
            matrix.row_totals[sam]
        );
        assert!(
            matrix.row_totals[sam].subscription_partial,
            "the unpriced cell makes the row total partial"
        );
        assert_eq!(
            matrix.row_totals[sam].subscription_missing.as_deref(),
            Some("the account has no monthly price")
        );
        assert!(
            close(matrix.total.subscription.expect("the known part"), 120.0),
            "the grand total keeps its known part: {:?}",
            matrix.total
        );
        assert!(
            matrix.total.subscription_partial,
            "the unpriced cell makes the grand total partial"
        );
        assert_eq!(
            matrix.total.subscription_missing.as_deref(),
            Some("the account has no monthly price")
        );
    }

    /// A Claude record written while no live event was recorded still gets its
    /// account from the surrounding usage readings (G-1), so no unknown-account
    /// slice appears on the project node.
    #[test]
    fn work_from_the_readings_is_named_in_the_notes() {
        let tiny = tiny();
        let weekly = |t: &str, account: &AccountRef, percent: f64| Sample {
            t: utc(t),
            account: account.clone(),
            src: Source::Poll,
            l: vec![LimitSample {
                k: crate::api::LimitKind::WeeklyAll,
                m: None,
                p: percent,
                r: Some(utc("2026-11-18T10:00:00Z")),
                b: false,
            }],
        };
        // AC's week rises around the record, before the first live event at
        // 08:00; LB's does not rise.
        tiny.history
            .append_many(&[
                weekly("2026-11-02T06:20:00Z", &tiny.ac_ref(), 41.0),
                weekly("2026-11-02T06:40:00Z", &tiny.ac_ref(), 43.0),
                weekly("2026-11-02T06:20:00Z", &tiny.lb_ref(), 10.0),
                weekly("2026-11-02T06:40:00Z", &tiny.lb_ref(), 10.0),
            ])
            .expect("the readings around the record");
        let mut work = record(
            "2026-11-02T06:25:00Z",
            "0c4d9e2a-8b1f-4a6c-9d3e-5f7a1b2c4d60",
            "/home/sam/projects/atlas/engine",
            atlas(),
            "claude-opus-5-5",
            1_000_000,
        );
        work.minutes = 5;
        tiny.history
            .append(&work)
            .expect("the work of the readings");

        let page = projects_page_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        let atlas_node = node(&page, "atlas");
        assert!(
            atlas_node
                .by_subscription
                .iter()
                .all(|(id, _)| id.is_some()),
            "the record got its account from the usage readings, so none is unknown: {:?}",
            atlas_node.by_subscription
        );
    }

    // ---- proof tests of the review ----

    /// The project log joins a second project into atlas: from then on the two
    /// keys are one project. The tree counts the joined key's records under
    /// atlas, so the detail of atlas must count them too.
    #[test]
    fn the_detail_of_a_joined_project_counts_the_joined_records() {
        let tiny = tiny();
        let web = ProjectKey::Repo("github.com/sam/atlas-web".to_string());
        tiny.history
            .append(&ProjectsLogRecord {
                t: utc("2026-11-01T00:00:00Z"),
                edit: ProjectEdit::Join {
                    key: crate::projects::ProjectId::of(&web, "atlas"),
                    into: crate::projects::ProjectId::of(&atlas(), "atlas"),
                },
            })
            .expect("the join");
        tiny.history
            .append(&record(
                "2026-11-11T10:00:00Z",
                "s9",
                "/home/sam/projects/atlas/engine",
                web.clone(),
                "claude-opus-5-5",
                1_000_000,
            ))
            .expect("a record of the joined key");
        let (projects, warnings) =
            crate::projects::load(&tiny.history, &tiny.accounts).expect("the projects");
        assert!(warnings.is_empty(), "project read warnings: {warnings:?}");
        let ctx = Ctx {
            projects: &projects,
            ..tiny.ctx()
        };

        let page = projects_page_in(&ctx, &two_weeks(), &all()).unwrap();
        let atlas_row = node(&page, "atlas");
        assert_eq!(
            atlas_row.tokens.out, 7_000_000,
            "the tree counts the joined record"
        );
        assert_eq!(
            atlas_row.values.api,
            Some(140.0),
            "the tree counts the joined record"
        );

        let detail = project_detail_in(&ctx, &two_weeks(), &all(), &atlas()).unwrap();
        assert_eq!(
            detail.tokens.out, 7_000_000,
            "the detail of the project counts the records of the key joined into it"
        );
        assert_eq!(
            detail.values.api,
            Some(140.0),
            "the detail counts the joined record"
        );
    }
    // ---- proof tests of the review of T-5 ----

    /// A total of parts where one part is missing (an unpriced subscription)
    /// keeps the known part and says why it is partial (R3).
    #[test]
    fn a_missing_cell_makes_the_totals_partial() {
        let mut tiny = tiny();
        // Remove AC's monthly price so AC's matrix cells are missing (`None`),
        // while LB stays priced.
        tiny.accounts[1].price = None;
        let projects = with_acme_account(&tiny);
        let ctx = Ctx {
            projects: &projects,
            ..tiny.ctx()
        };

        let page = projects_page_in(&ctx, &two_weeks(), &all()).unwrap();
        let matrix = &page.matrix;
        let org = |name: &str| {
            matrix
                .orgs
                .iter()
                .position(|org| org == name)
                .expect("the organization")
        };
        let subscription = |id: &str| {
            matrix
                .subscriptions
                .iter()
                .position(|subscription| subscription == id)
                .expect("the subscription")
        };
        let sam = org("sam");
        let acme = org("acme");
        let ac = subscription(&tiny.ac().id);
        let lb = subscription(&tiny.lb().id);
        let reason = "the account has no monthly price";

        assert_eq!(
            matrix.cells[sam][ac], None,
            "the cell of an unpriced account is unknown"
        );
        assert!(
            close(
                matrix.row_totals[sam].subscription.expect("the known part"),
                74.769
            ),
            "the row keeps its known part (LB): {:?}",
            matrix.row_totals[sam]
        );
        assert!(
            matrix.row_totals[sam].subscription_partial,
            "a row with an unknown cell is partial, not 0 and not unknown"
        );
        assert_eq!(
            matrix.row_totals[sam].subscription_missing.as_deref(),
            Some(reason)
        );
        assert_eq!(
            matrix.column_totals[ac].subscription, None,
            "an unpriced account's column has no known part"
        );
        assert_eq!(
            matrix.column_totals[ac].subscription_missing.as_deref(),
            Some(reason)
        );
        assert!(
            close(
                matrix
                    .total
                    .subscription
                    .expect("the grand total's known part"),
                74.769
            ),
            "the grand total keeps its known part (LB): {:?}",
            matrix.total
        );
        assert!(
            matrix.total.subscription_partial,
            "the grand total is partial when a cell is unknown"
        );
        assert_eq!(matrix.total.subscription_missing.as_deref(), Some(reason));
        assert_eq!(
            matrix.cells[acme][ac], None,
            "acme's AC cell is unknown too"
        );
        assert!(close(
            matrix.column_totals[lb].subscription.unwrap(),
            74.769
        ));
    }

    /// The matrix's row total is the organization's subscription value: the same
    /// number the tree shows on the organization's row.
    #[test]
    fn the_matrix_row_total_is_the_organizations_subscription_value() {
        let tiny = tiny();
        let projects = with_acme_account(&tiny);
        let ctx = Ctx {
            projects: &projects,
            ..tiny.ctx()
        };

        let page = projects_page_in(&ctx, &two_weeks(), &all()).unwrap();
        assert!(!page.matrix.orgs.is_empty(), "the matrix has organizations");
        for (index, org) in page.matrix.orgs.iter().enumerate() {
            let row = node(&page, org);
            assert_eq!(row.kind, NodeKind::Org, "{org} is an organization");
            // The two are added up in another order (by subscription and by
            // record), so they can differ in the last bit; the page writes the
            // same money.
            assert!(
                close(
                    page.matrix.row_totals[index]
                        .subscription
                        .expect("the fixture's row values"),
                    row.values.subscription.unwrap()
                ),
                "the matrix's row total of {org} is the value the tree shows for it"
            );
        }
    }

    /// A range with no record has no organization, no cell and no money: the
    /// matrix is empty and a project's share of all use is nothing.
    #[test]
    fn an_empty_range_has_no_organizations_and_no_share() {
        let tiny = tiny();
        let empty = Range {
            from: utc("2026-12-01T00:00:00Z"),
            to: utc("2026-12-15T00:00:00Z"),
        };

        let page = projects_page_in(&tiny.ctx(), &empty, &all()).unwrap();
        assert!(page.nodes.is_empty(), "no record, no node");
        assert!(page.matrix.orgs.is_empty(), "no record, no organization");
        assert!(page.matrix.row_totals.is_empty(), "no row, no row total");
        assert!(
            page.matrix
                .column_totals
                .iter()
                .all(|total| total.subscription == Some(0.0) && !total.subscription_partial),
            "no cell, no money: a measured zero"
        );
        assert_eq!(
            page.matrix.total.subscription,
            Some(0.0),
            "no cell, no money"
        );

        let detail = project_detail_in(&tiny.ctx(), &empty, &all(), &atlas()).unwrap();
        assert_eq!(
            detail.values.api,
            Some(0.0),
            "no record is a known 0, not an unknown value"
        );
        assert_eq!(detail.share, None, "no use in the range, no share");
        assert_eq!(detail.sessions, 0);
    }

    /// The only project of a range is all of its use: its share is 100 %.
    #[test]
    fn one_project_is_the_whole_use() {
        let tiny = tiny();
        // Only the record of 8 Nov is in this range; it is of acme-kb.
        let day = Range {
            from: utc("2026-11-08T00:00:00Z"),
            to: utc("2026-11-09T00:00:00Z"),
        };
        let acme_kb = ProjectKey::Repo("github.com/acme/acme-kb".to_string());

        let page = projects_page_in(&tiny.ctx(), &day, &all()).unwrap();
        let active_projects: Vec<&Node> = page
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Project && n.tokens.out > 0)
            .collect();
        assert_eq!(active_projects.len(), 1, "only acme-kb has tokens on 8 Nov");
        assert!(
            close(node(&page, "acme-kb").share.unwrap(), 100.0),
            "the only project is all the use: {:?}",
            node(&page, "acme-kb").share
        );

        let detail = project_detail_in(&tiny.ctx(), &day, &all(), &acme_kb).unwrap();
        assert!(
            close(detail.share.unwrap(), 100.0),
            "the only project is all the use: {:?}",
            detail.share
        );
        assert_eq!(detail.sessions, 1);
    }

    /// A project with no record in the range is worth a known 0 and has a 0
    /// share of the use that is there.
    #[test]
    fn a_project_without_use_in_the_range_has_a_zero_share() {
        let tiny = tiny();
        // Only the record of 8 Nov is in this range; it is of acme-kb.
        let day = Range {
            from: utc("2026-11-08T00:00:00Z"),
            to: utc("2026-11-09T00:00:00Z"),
        };

        let detail = project_detail_in(&tiny.ctx(), &day, &all(), &atlas()).unwrap();
        assert_eq!(
            detail.values.api,
            Some(0.0),
            "no record is a known 0, not an unknown value"
        );
        assert_eq!(
            detail.share,
            Some(0.0),
            "no use in the range is a known 0 share"
        );
        assert_eq!(detail.sessions, 0);
    }

    // ---- proof tests of the fix of T-5 ----

    /// A share of an API value counts the priced work only: a range with one
    /// priced project and one project whose model has no price puts the priced
    /// project's part over the priced total, leaves the wholly unpriced project
    /// without a share, and gives their organization the split of its priced
    /// work. The unpriced project still keeps its known tokens and sessions.
    #[test]
    fn an_unpriced_project_has_no_share_and_a_priced_one_keeps_the_priced_total() {
        let tiny = tiny();
        let ledger = ProjectKey::Repo("github.com/sam/ledger".to_string());
        tiny.history
            .append(&record(
                "2026-11-15T09:00:00Z",
                "s5",
                "/home/sam/projects/ledger",
                ledger.clone(),
                "claude-x",
                1_000_000,
            ))
            .expect("a record without a price");
        let week = Range {
            from: utc("2026-11-11T00:00:00Z"),
            to: utc("2026-11-16T00:00:00Z"),
        };

        let page = projects_page_in(&tiny.ctx(), &week, &all()).unwrap();
        let atlas_row = node(&page, "atlas");
        assert_eq!(
            atlas_row.values.api,
            Some(80.0),
            "the priced part of atlas stays known"
        );
        assert!(
            !atlas_row.values.api_partial,
            "every atlas record is priced"
        );
        assert!(
            close(atlas_row.share.unwrap(), 100.0),
            "the only priced project is the whole priced total: {:?}",
            atlas_row.share
        );

        let ledger_row = node(&page, "ledger");
        assert_eq!(
            ledger_row.values.api, None,
            "a wholly unpriced project has no priced API part"
        );
        assert_eq!(
            ledger_row.share, None,
            "no priced API value is no share, not 0 %"
        );
        assert_eq!(ledger_row.tokens.out, 1_000_000);

        let sam_row = node(&page, "sam");
        assert_eq!(
            sam_row.values.api,
            Some(80.0),
            "the organization's known part is its priced work"
        );
        assert!(close(sam_row.share.unwrap(), 100.0));
        let lb = sam_row
            .by_subscription
            .iter()
            .find(|(account, _)| account.as_deref() == Some(&tiny.lb().id))
            .expect("LB's share of sam");
        let ac = sam_row
            .by_subscription
            .iter()
            .find(|(account, _)| account.as_deref() == Some(&tiny.ac().id))
            .expect("AC's share of sam");
        assert!(close(lb.1, 25.0), "LB {}", lb.1);
        assert!(close(ac.1, 75.0), "AC {}", ac.1);
        assert_eq!(
            sam_row.by_subscription.len(),
            2,
            "the unpriced record adds no split part: {:?}",
            sam_row.by_subscription
        );

        let atlas_detail = project_detail_in(&tiny.ctx(), &week, &all(), &atlas()).unwrap();
        assert!(close(atlas_detail.share.unwrap(), 100.0));
        let ledger_detail = project_detail_in(&tiny.ctx(), &week, &all(), &ledger).unwrap();
        assert_eq!(
            ledger_detail.share, None,
            "an unknown share is unknown, not 0 %"
        );

        // The page reads the JSON `null` for the unpriced project's share.
        let json = serde_json::to_value(&page).expect("the page's JSON shape");
        let ledger_json = json["nodes"]
            .as_array()
            .expect("the nodes")
            .iter()
            .find(|node| node["name"] == "ledger")
            .expect("ledger's row");
        assert!(ledger_json["share"].is_null());
    }

    /// A host's share divides API values, so it counts the priced work too: a
    /// host whose value has an unpriced record keeps the share of its known
    /// part. The organizations' sentences divide subscription values, whose
    /// partial halves are still lower bounds, so they are left out (R3).
    #[test]
    fn a_partial_value_leaves_out_the_sentences() {
        let tiny = tiny();
        let projects = with_acme_account(&tiny);
        let ctx = Ctx {
            projects: &projects,
            ..tiny.ctx()
        };
        let full = |amount: f64| Values {
            api: Some(0.0),
            api_currency: Some("EUR".to_string()),
            api_missing: None,
            api_partial: false,
            subscription: Some(amount),
            currency: Some("EUR".to_string()),
            subscription_missing: None,
            subscription_partial: false,
        };
        let partial = |amount: f64| Values {
            api: Some(0.0),
            api_currency: Some("EUR".to_string()),
            api_missing: None,
            api_partial: false,
            subscription: Some(amount),
            currency: Some("EUR".to_string()),
            subscription_missing: Some("the account has no monthly price".to_string()),
            subscription_partial: true,
        };
        let mut sums = Sums {
            tokens: Tokens::default(),
            values: full(100.0),
            by_subscription: BTreeMap::new(),
            sessions: 0,
            has_in_range: false,
        };
        sums.by_subscription.insert(Some(tiny.ac_ref()), full(29.0));
        sums.by_subscription
            .insert(Some(tiny.lb_ref()), partial(71.0));
        let acme = OrgRow {
            identity: Some("acme".to_string()),
            name: "acme".to_string(),
            members: Vec::new(),
            sums,
            records: Vec::new(),
        };
        let mut sam_sums = Sums {
            tokens: Tokens::default(),
            values: Values::sum(&[]),
            by_subscription: BTreeMap::new(),
            sessions: 0,
            has_in_range: false,
        };
        sam_sums
            .by_subscription
            .insert(Some(tiny.ac_ref()), partial(71.0));
        let sam = OrgRow {
            identity: Some("sam".to_string()),
            name: "sam".to_string(),
            members: Vec::new(),
            sums: sam_sums,
            records: Vec::new(),
        };

        let orgs = vec![acme, sam];
        let sentences = org_sentences(&ctx, &orgs[0], &orgs, Some("EUR"));
        assert_eq!(
            sentences,
            vec!["AC is acme's subscription. It covered 29 % of the work for acme.".to_string()],
            "a sentence whose figure would come from a partial value is left out"
        );
    }

    /// The rate says which currency it converts into, so the page does not take
    /// it from another view's settings.
    #[test]
    fn the_usd_rate_carries_its_currency() {
        let mut tiny = tiny();
        tiny.fx.take(
            NaiveDate::from_ymd_opt(2026, 11, 13).expect("the rate's date"),
            0.9048,
        );

        let page = projects_page_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        let rate = page.usd_rate.as_ref().expect("the page's rate");
        assert_eq!(rate.currency, "EUR", "the settings' currency");

        let json = serde_json::to_value(&page).expect("the page's JSON shape");
        assert_eq!(json["usdRate"]["currency"], "EUR");
    }

    /// Rust rounds the rate to four decimals before sending it; the page writes
    /// that value and adds no rounding of its own.
    #[test]
    fn the_usd_rate_value_is_rounded_to_four_decimals() {
        let mut tiny = tiny();
        tiny.fx.take(
            NaiveDate::from_ymd_opt(2026, 11, 13).expect("the rate's date"),
            0.90486,
        );

        let page = projects_page_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        let rate = page.usd_rate.as_ref().expect("the page's rate");
        assert_eq!(rate.value, 0.9049, "the rate is rounded to four decimals");

        let json = serde_json::to_value(&page).expect("the page's JSON shape");
        assert_eq!(json["usdRate"]["value"], 0.9049);
    }

    /// A range that crosses a change of the looked-up rate says so: the valuer
    /// converted each record at its own day's rate.
    #[test]
    fn the_rate_varies_across_a_rate_change() {
        let mut tiny = tiny();
        tiny.fx.take(
            NaiveDate::from_ymd_opt(2026, 11, 5).expect("the first rate's date"),
            0.9000,
        );
        tiny.fx.take(
            NaiveDate::from_ymd_opt(2026, 11, 10).expect("the second rate's date"),
            0.9500,
        );

        let page = projects_page_in(&tiny.ctx(), &two_weeks(), &all()).unwrap();
        let rate = page.usd_rate.as_ref().expect("the page's rate");
        assert!(rate.varies, "the range has two rates: {:?}", rate);
        assert_eq!(rate.value, 0.95, "the latest rate of the range");

        let json = serde_json::to_value(&page).expect("the page's JSON shape");
        assert_eq!(json["usdRate"]["varies"], true);
    }

    /// With look-ups off the page has no rate at all, so `rate_varies` asks the
    /// one `usd_rate` source (which answers `None`) instead of reading the stored
    /// points itself.
    #[test]
    fn a_rate_is_not_read_when_look_ups_are_off() {
        let mut tiny = tiny();
        tiny.fx.take(
            NaiveDate::from_ymd_opt(2026, 11, 5).expect("the first rate's date"),
            0.9000,
        );
        tiny.fx.take(
            NaiveDate::from_ymd_opt(2026, 11, 10).expect("the second rate's date"),
            0.9500,
        );
        tiny.settings.look_up_prices = false;

        assert!(!rate_varies(&tiny.settings, &tiny.fx, &two_weeks()));
    }

    /// A range inside one stored rate uses that one rate all along.
    #[test]
    fn the_rate_does_not_vary_inside_one_rate() {
        let mut tiny = tiny();
        tiny.fx.take(
            NaiveDate::from_ymd_opt(2026, 11, 5).expect("the first rate's date"),
            0.9000,
        );
        tiny.fx.take(
            NaiveDate::from_ymd_opt(2026, 11, 10).expect("the second rate's date"),
            0.9500,
        );
        let week = Range {
            from: utc("2026-11-05T00:00:00Z"),
            to: utc("2026-11-10T00:00:00Z"),
        };

        let page = projects_page_in(&tiny.ctx(), &week, &all()).unwrap();
        let rate = page.usd_rate.as_ref().expect("the page's rate");
        assert!(!rate.varies, "one rate for every day: {:?}", rate);
        assert_eq!(rate.value, 0.9, "that one rate");

        let json = serde_json::to_value(&page).expect("the page's JSON shape");
        assert_eq!(json["usdRate"]["varies"], false);
    }

    #[test]
    fn project_money_and_the_lines_outside_add_up_to_used() {
        let mut tiny = tiny();
        let oa = codex_ref();
        let go = crate::stats::tests::google_ref();
        tiny.provider_subscriptions
            .push(provider_subscription(&oa, "OA", Some(26.0)));
        tiny.provider_subscriptions
            .push(provider_subscription(&go, "GO", Some(26.0)));
        tiny.history
            .append_many(&[
                WindowRecord {
                    account: oa.clone(),
                    k: crate::api::LimitKind::WeeklyAll,
                    m: None,
                    start: Some(utc("2026-11-02T06:00:00Z")),
                    end: utc("2026-11-09T06:00:00Z"),
                    final_percent: 50.0,
                    lost: Some(50.0),
                    last_sample: utc("2026-11-09T05:55:00Z"),
                    plan: Some("Plus".to_string()),
                    uncertain: false,
                    reset: false,
                    from: None,
                },
                WindowRecord {
                    account: go.clone(),
                    k: crate::api::LimitKind::WeeklyAll,
                    m: None,
                    start: Some(utc("2026-11-02T06:00:00Z")),
                    end: utc("2026-11-09T06:00:00Z"),
                    final_percent: 40.0,
                    lost: Some(60.0),
                    last_sample: utc("2026-11-09T05:55:00Z"),
                    plan: Some("AI Pro".to_string()),
                    uncertain: false,
                    reset: false,
                    from: None,
                },
            ])
            .unwrap();

        let q = Query {
            range: crate::stats::RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let page = projects_page(&tiny.ctx(), &q).unwrap();
        let ov = crate::stats::overview::overview(&tiny.ctx(), &q).unwrap();

        let nodes_money: f64 = page
            .nodes
            .iter()
            .filter(|n| n.level == 0)
            .filter_map(|n| n.values.subscription)
            .fold(0.0, |sum, v| sum + v);
        let outside_money: f64 = page.outside.iter().map(|o| o.money).fold(0.0, |s, v| s + v);
        assert!(
            (nodes_money + outside_money - ov.total.money.used).abs() < 0.005,
            "nodes ({nodes_money}) + outside ({outside_money}) != used ({})",
            ov.total.money.used
        );
        assert!(
            (page.total.used - ov.total.money.used).abs() < 0.005,
            "total.used ({}) != overview used ({})",
            page.total.used,
            ov.total.money.used
        );

        let go_out = page
            .outside
            .iter()
            .find(|o| o.subscription == go.acc && o.kind == OutsideKind::NoRecord)
            .expect("Google used week without records is listed as noRecord");
        let expected_go = crate::money::week_price(26.0) * 0.40;
        assert!((go_out.money - expected_go).abs() < 0.005);

        let oa_out = page
            .outside
            .iter()
            .find(|o| o.subscription == oa.acc && o.kind == OutsideKind::NoRecord)
            .expect("used OA week without a record is listed as noRecord");
        let expected_oa = crate::money::week_price(26.0) * 0.50;
        assert!((oa_out.money - expected_oa).abs() < 0.005);

        // Verify camelCase wire format for total and outside kinds.
        let json = serde_json::to_value(&page).unwrap();
        assert_eq!(json["total"]["tokensOut"], page.total.tokens_out);
        let kinds: Vec<&str> = json["outside"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o["kind"].as_str())
            .collect();
        assert!(kinds.contains(&"noRecord"));
    }

    #[test]
    fn a_chosen_host_puts_the_other_hosts_work_outside() {
        let tiny = tiny();
        let vega_dir = HistoryDir::at(tiny.dir.path(), "vega");
        vega_dir
            .append(&Event {
                t: utc("2026-11-02T08:00:00Z"),
                kind: EventKind::Live {
                    account: Some(tiny.lb_ref()),
                },
            })
            .unwrap();
        std::fs::write(
            tiny.dir.path().join("vega/host.json"),
            "{\"machineId\":\"0b4e7c22-6a1d-4e3f-8c59-2d7a9e1b4f60\"}",
        )
        .unwrap();
        vega_dir
            .append(&record(
                "2026-11-04T10:00:00Z",
                "sv1",
                "/home/sam/projects/ledger",
                ProjectKey::Repo("github.com/sam/ledger".to_string()),
                "claude-opus-5-5",
                2_000_000,
            ))
            .unwrap();
        let (projects, _) = crate::projects::load(&tiny.history, &tiny.accounts).unwrap();
        let mut ctx = tiny.ctx();
        ctx.projects = &projects;

        let q = Query {
            range: crate::stats::RangeKey::Weeks5,
            accounts: Vec::new(),
            host: Some("atlas".to_string()),
        };
        let page = projects_page(&ctx, &q).unwrap();
        let ov = crate::stats::overview::overview(&ctx, &q).unwrap();

        let other = page
            .outside
            .iter()
            .find(|o| o.subscription == tiny.lb().id && o.kind == OutsideKind::OtherHosts)
            .expect("vega's LB work appears as otherHosts");
        assert!(other.money > 0.0);

        let nodes_money: f64 = page
            .nodes
            .iter()
            .filter(|n| n.level == 0)
            .filter_map(|n| n.values.subscription)
            .fold(0.0, |sum, v| sum + v);
        let outside_money: f64 = page.outside.iter().map(|o| o.money).fold(0.0, |s, v| s + v);
        assert!(
            (nodes_money + outside_money - ov.total.money.used).abs() < 0.005,
            "nodes ({nodes_money}) + outside ({outside_money}) != used ({})",
            ov.total.money.used
        );
    }

    #[test]
    fn a_week_above_one_hundred_percent_gives_its_projects_the_used_money_only() {
        let tiny = tiny();
        // Second window in LB's first week (distinct start and end, midpoint
        // still in week 2 Nov): 100% + 48% = 148% -> Used = 100%, Extra = 48%.
        tiny.history
            .append(&WindowRecord {
                account: tiny.lb_ref(),
                k: crate::api::LimitKind::WeeklyAll,
                m: None,
                start: Some(utc("2026-11-06T00:00:00Z")),
                end: utc("2026-11-08T17:00:00Z"),
                final_percent: 48.0,
                lost: Some(52.0),
                last_sample: utc("2026-11-08T16:55:00Z"),
                plan: Some("Max".to_string()),
                uncertain: false,
                reset: true,
                from: None,
            })
            .unwrap();
        let q = Query {
            range: crate::stats::RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let page = projects_page(&tiny.ctx(), &q).unwrap();
        let ov = crate::stats::overview::overview(&tiny.ctx(), &q).unwrap();
        assert!(
            ov.total.money.extra > 0.0,
            "overview sees the extra above 100%"
        );

        let nodes_money: f64 = page
            .nodes
            .iter()
            .filter(|n| n.level == 0)
            .filter_map(|n| n.values.subscription)
            .fold(0.0, |sum, v| sum + v);
        let outside_money: f64 = page.outside.iter().map(|o| o.money).fold(0.0, |s, v| s + v);
        assert!(
            (nodes_money + outside_money - ov.total.money.used).abs() < 0.005,
            "projects + outside ({}) must equal Used ({}), never Used + Extra",
            nodes_money + outside_money,
            ov.total.money.used
        );
    }

    #[test]
    fn a_session_on_two_hosts_counts_twice_and_over_two_weeks_once() {
        let tiny = tiny();
        // Same session id "s1" on atlas in a second week -> still counts once on atlas.
        tiny.history
            .append(&record(
                "2026-11-11T10:00:00Z",
                "s1",
                "/home/sam/projects/atlas/engine",
                atlas(),
                "claude-opus-5-5",
                500_000,
            ))
            .unwrap();
        // Same session id "s1" on vega -> counts separately (R10: (host, session)).
        let vega_dir = HistoryDir::at(tiny.dir.path(), "vega");
        vega_dir
            .append(&Event {
                t: utc("2026-11-02T08:00:00Z"),
                kind: EventKind::Live {
                    account: Some(tiny.lb_ref()),
                },
            })
            .unwrap();
        std::fs::write(
            tiny.dir.path().join("vega/host.json"),
            "{\"machineId\":\"0b4e7c22-6a1d-4e3f-8c59-2d7a9e1b4f60\"}",
        )
        .unwrap();
        vega_dir
            .append(&record(
                "2026-11-04T10:00:00Z",
                "s1",
                "/home/sam/projects/atlas/engine",
                atlas(),
                "claude-opus-5-5",
                500_000,
            ))
            .unwrap();
        let (projects, _) = crate::projects::load(&tiny.history, &tiny.accounts).unwrap();
        let mut ctx = tiny.ctx();
        ctx.projects = &projects;

        let q = Query {
            range: crate::stats::RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let page = projects_page(&ctx, &q).unwrap();
        let detail = project_detail(&ctx, &q, &atlas()).unwrap();

        // atlas has s1 (two weeks on atlas -> 1), s4 (atlas -> 1), s3 (atlas -> 1), s1 (vega -> 1) = 4.
        let atlas_node = node(&page, "atlas");
        assert_eq!(atlas_node.sessions, 4);
        assert_eq!(detail.sessions, 4);
        // Total sessions: atlas's 4 + acme-kb's s2 = 5.
        assert_eq!(page.total.sessions, 5);
    }

    #[test]
    fn the_matrix_total_is_the_projects_money() {
        let tiny = tiny();
        let q = Query {
            range: crate::stats::RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let page = projects_page(&tiny.ctx(), &q).unwrap();
        let nodes_money: f64 = page
            .nodes
            .iter()
            .filter(|n| n.level == 0)
            .filter_map(|n| n.values.subscription)
            .fold(0.0, |sum, v| sum + v);
        let matrix_money = page.matrix.total.subscription.expect("matrix total");
        assert!(
            (matrix_money - nodes_money).abs() < 0.005,
            "matrix total ({matrix_money}) != nodes money ({nodes_money})"
        );
    }

    #[test]
    fn a_projects_detail_lists_its_four_largest_sessions_and_three_folders() {
        let tiny = tiny();
        // Add 5 sessions across 4 folders of atlas (plus existing s1, s4, s3).
        tiny.history
            .append_many(&[
                record(
                    "2026-11-11T12:00:00Z",
                    "s5",
                    "/home/sam/projects/atlas/api",
                    atlas(),
                    "claude-opus-5-5",
                    5_000_000,
                ),
                record(
                    "2026-11-11T13:00:00Z",
                    "s6",
                    "/home/sam/projects/atlas/cli",
                    atlas(),
                    "claude-opus-5-5",
                    4_000_000,
                ),
                record(
                    "2026-11-11T14:00:00Z",
                    "s7",
                    "/home/sam/projects/atlas/engine",
                    atlas(),
                    "claude-opus-5-5",
                    2_500_000,
                ),
                // Cache-read-only record in another hour must not add to worked_hours (R9).
                TokenRecord {
                    t: utc("2026-11-11T15:00:00Z"),
                    minutes: 60,
                    session: "s5".to_string(),
                    cwd: "/home/sam/projects/atlas/api".to_string(),
                    project: atlas(),
                    model: "claude-opus-5-5".to_string(),
                    input: 0,
                    out: 0,
                    cw: 0,
                    cr: 1_000_000,
                    answers: 1,
                    agent_answers: 0,
                    company: None,
                },
            ])
            .unwrap();
        let (projects, _) = crate::projects::load(&tiny.history, &tiny.accounts).unwrap();
        let mut ctx = tiny.ctx();
        ctx.projects = &projects;

        let q = Query {
            range: crate::stats::RangeKey::Weeks5,
            accounts: Vec::new(),
            host: None,
        };
        let detail = project_detail(&ctx, &q, &atlas()).unwrap();

        assert_eq!(detail.largest.len(), 4, "top 4 sessions");
        assert_eq!(detail.largest[0].tokens.out, 5_000_000);
        assert_eq!(
            detail.largest[0].worked_hours, 1,
            "cache-read-only hour does not count as worked_hours (R9)"
        );
        assert_eq!(detail.largest[1].tokens.out, 4_000_000);
        assert_eq!(detail.largest[2].tokens.out, 3_000_000);
        assert_eq!(detail.largest[3].tokens.out, 2_500_000);

        assert_eq!(detail.folders.len(), 3, "top 3 folders by output");
        // engine = 2M (s1) + 1M (s4) + 2.5M (s7) = 5.5M; api = 5M; cli = 4M; frontend = 3M (4th, omitted).
        assert_eq!(detail.folders[0].0, "engine");
        assert_eq!(detail.folders[0].1, 5_500_000);
        assert_eq!(detail.folders[1].0, "api");
        assert_eq!(detail.folders[1].1, 5_000_000);
        assert_eq!(detail.folders[2].0, "cli");
        assert_eq!(detail.folders[2].1, 4_000_000);
    }

    /// R6 / Review Focus 4: an unpriced model (`qwen-local`) alongside priced
    /// work in another subscription/organization must never turn `matrix.total`,
    /// `matrix.row_totals` or `matrix.column_totals` into `api_partial: true`.
    #[test]
    fn an_unpriced_model_does_not_make_matrix_totals_partial() {
        let mut tiny = tiny();
        let oa = crate::history::AccountRef {
            acc: "oa-matrix-r6".to_string(),
            org: "codex".to_string(),
        };
        tiny.provider_subscriptions
            .push(crate::store::ProviderSubscription {
                account: oa.clone(),
                label: "OpenAI".to_string(),
                abbr: "OA".to_string(),
                color: "#db2777".to_string(),
                plan: Some("Plus".to_string()),
                price: Some(23.0),
                price_currency: Some("EUR".to_string()),
            });
        // Priced OpenAI record in atlas + unpriced local-model record in notes.
        tiny.prices.take(
            std::collections::BTreeMap::from([(
                "openai/gpt-6".to_string(),
                crate::money::ModelPrice {
                    input: 1.0,
                    output: 10.0,
                    cache_write: 0.0,
                    cache_read: 0.1,
                    tiered: false,
                },
            )]),
            utc("2026-10-01T00:00:00Z"),
        );
        tiny.history
            .append_many(&[
                record(
                    "2026-11-10T10:00:00Z",
                    "oa-priced",
                    "/home/sam/projects/atlas/engine",
                    atlas(),
                    "gpt-6",
                    100_000,
                ),
                record(
                    "2026-11-10T11:00:00Z",
                    "oa-unpriced",
                    "/home/sam/notes",
                    ProjectKey::Folder("notes".to_string()),
                    "qwen-local",
                    2,
                ),
            ])
            .unwrap();
        let (projects, _) = crate::projects::load(&tiny.history, &tiny.accounts).unwrap();
        let mut ctx = tiny.ctx();
        ctx.projects = &projects;

        let page = projects_page_in(&ctx, &two_weeks(), &all()).unwrap();
        assert!(
            !page.matrix.total.api_partial,
            "matrix.total must not be partial due to qwen-local: {:?}",
            page.matrix.total
        );
        for (i, row) in page.matrix.row_totals.iter().enumerate() {
            assert!(
                !row.api_partial,
                "matrix.row_totals[{i}] must not be partial: {row:?}"
            );
        }
        for (i, col) in page.matrix.column_totals.iter().enumerate() {
            assert!(
                !col.api_partial,
                "matrix.column_totals[{i}] must not be partial: {col:?}"
            );
        }
        assert!(page
            .notes
            .unpriced_models
            .iter()
            .any(|m| m.model == "qwen-local" && m.tokens == 2));
    }
}
