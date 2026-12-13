//! What one full week (Ollama: month) of a subscription gives, from the one
//! estimator in [`crate::burn::rates`] (R13 Subscriptions, S-1). Reads only
//! from [`super::book::Book`].

use std::collections::BTreeMap;

use chrono::{Duration, TimeZone};
use serde::Serialize;

use crate::burn::fit::Factor;
use crate::burn::rates::{self, worked_hour, RateAccount, WorkedHour};
use crate::burn::{usd_hours, RHYTHM_WEEKS};
use crate::history::{AccountRef, Hosted, TokenRecord};
use crate::money::{Company, Missing};

use super::book::Book;
use super::Ctx;

/// Why a subscription has no full-week figure: `rates_in_with` found no pair
/// whose work is priced in the range.
const NO_FACTOR_REASON: &str = "not measured yet: no pair with priced work in this range";
/// Why a subscription has no full-week figure: its pairs have not reached the
/// measured threshold (`LEARN_MIN_USD`) yet, so it would only rest on a prior.
const TOO_LITTLE_WORK_REASON: &str = "not measured yet: too little priced work in this range";
/// Why a subscription with a factor has no full-week figure: no priced work
/// in the last 4 weeks to define a worked hour.
const NO_WORKED_HOUR_REASON: &str = "not measured yet: no priced work in the last 4 weeks";

/// What one full week (or Ollama month) holds of the owner's actual work
/// (tokens of all kinds, cache reads included) and the hours it was measured
/// over (R13 Subscriptions, S-1).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FullWeek {
    pub tokens: u64,
    pub basis_hours: f64,
}

fn all_subjects<Tz: TimeZone + Copy>(ctx: &Ctx<Tz>) -> Vec<RateAccount> {
    let mut subjects = Vec::with_capacity(ctx.accounts.len() + ctx.provider_subscriptions.len());
    for account in ctx.accounts {
        subjects.push(RateAccount::of(account));
    }
    for sub in ctx.provider_subscriptions {
        subjects.push(RateAccount::of_provider(sub));
    }
    subjects
}

fn full_limit_tokens(factor: &Factor, hour: WorkedHour) -> Option<f64> {
    let usd = 100.0 / factor.value;
    usd_hours(usd, hour.usd).map(|hours| hours * hour.tokens)
}

/// Compute `FullWeek` (or the reason it cannot be measured yet) for every
/// stored subscription from the reads already held in `book` (R15).
pub(crate) fn full_weeks<Tz: TimeZone + Copy>(
    book: &Book<Tz>,
) -> BTreeMap<AccountRef, Result<FullWeek, String>> {
    let ctx = &book.ctx;
    // Run the fit over every stored subscription regardless of chips so taking
    // a chip out never changes another subscription's factor or prior.
    let every_stored = all_subjects(ctx);
    let pools = rates::WindowPools::of(&book.events, ctx.provider_subscriptions);
    let lines = rates::sample_lines_by_account(&every_stored, &book.samples);
    let learned = rates::rates_in_with(
        &every_stored,
        &lines,
        &book.samples,
        &book.all_tokens,
        &pools,
        ctx.prices,
        book.range.from,
        book.range.to,
    );

    let rhythm_from = ctx.now - Duration::weeks(RHYTHM_WEEKS);
    let rhythm_tokens: Vec<Hosted<TokenRecord>> = book
        .all_tokens
        .iter()
        .filter(|hosted| hosted.record.t >= rhythm_from && hosted.record.t < ctx.now)
        .cloned()
        .collect();
    let mut worked_cache: BTreeMap<Company, Option<WorkedHour>> = BTreeMap::new();

    let mut result = BTreeMap::new();
    for subject in &every_stored {
        if !subject.company.work_recorded() {
            result.insert(
                subject.account.clone(),
                Err(Missing::WorkNotRecorded.to_string()),
            );
            continue;
        }
        let Some(rates) = learned.rates.get(&subject.account) else {
            result.insert(subject.account.clone(), Err(NO_FACTOR_REASON.to_string()));
            continue;
        };
        if !rates.c.measured {
            let reason = if rates.c.basis_usd <= 0.0 {
                NO_FACTOR_REASON
            } else {
                TOO_LITTLE_WORK_REASON
            };
            result.insert(subject.account.clone(), Err(reason.to_string()));
            continue;
        }
        let worked = *worked_cache.entry(subject.company).or_insert_with(|| {
            worked_hour(
                &rhythm_tokens,
                ctx.now,
                &ctx.zone,
                ctx.prices,
                subject.company,
            )
        });
        let Some(hour) = worked else {
            result.insert(
                subject.account.clone(),
                Err(NO_WORKED_HOUR_REASON.to_string()),
            );
            continue;
        };
        let tokens = full_limit_tokens(&rates.c, hour);
        let basis_hours = usd_hours(rates.c.basis_usd, hour.usd);
        match (tokens, basis_hours) {
            (Some(tokens), Some(basis_hours))
                if tokens.is_finite()
                    && tokens >= 0.0
                    && basis_hours.is_finite()
                    && basis_hours >= 0.0 =>
            {
                result.insert(
                    subject.account.clone(),
                    Ok(FullWeek {
                        tokens: tokens.round() as u64,
                        basis_hours,
                    }),
                );
            }
            _ => {
                result.insert(
                    subject.account.clone(),
                    Err(NO_WORKED_HOUR_REASON.to_string()),
                );
            }
        }
    }
    result
}
