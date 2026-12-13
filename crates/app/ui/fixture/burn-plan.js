// Auto-burn's plan fixture: `burn_forecast`.

import { ensureFixture } from "../fixture.js";

const HOUR = 3600000;
const VIEW_ABBRS = ["PR", "LB", "AC"];
const ACCOUNTS = [
  { id: null, abbr: "LB", price: 180, now: 40 },
  { id: null, abbr: "AC", price: 140, now: 48 },
  { id: null, abbr: "PR", price: 360, now: 70 },
];

function resolveIds() {
  const fixture = ensureFixture();
  if (!fixture || !Array.isArray(fixture.accounts)) {
    throw new Error("the built-in snapshot has no account rows");
  }
  for (const account of ACCOUNTS) {
    const row = fixture.accounts.find(
      (candidate) => candidate && candidate.abbr === account.abbr
    );
    if (!row || typeof row.id !== "string" || row.id === "") {
      throw new Error(`the built-in snapshot has no account ${JSON.stringify(account.abbr)}`);
    }
    account.id = row.id;
  }
}

function accountById(id) {
  return ACCOUNTS.find((account) => account.id === id) || null;
}

function viewOrder() {
  return VIEW_ABBRS.map((abbr) => {
    const account = ACCOUNTS.find((candidate) => candidate.abbr === abbr);
    if (!account) throw new Error(`unknown account abbreviation ${JSON.stringify(abbr)}`);
    return account.id;
  });
}

function sum(values) {
  let total = 0;
  for (const value of values) {
    if (typeof value === "number" && Number.isFinite(value)) total += value;
  }
  return total;
}

function round2(value) {
  return Math.round(value * 100) / 100;
}

function weeklyPrice(account) {
  return (account.price * 12) / 52;
}

function statsEmpty() {
  return (
    typeof location !== "undefined" &&
    new URLSearchParams(location.search).get("fixture") === "stats-empty"
  );
}

// ---------------------------------------------------------------------------
// Burn plan (R14; data.py's forecast('slack') and forecast('stay'))
// ---------------------------------------------------------------------------

const FORECAST_NOW = Date.parse("2026-11-12T10:00:00.000Z");
const FORECAST_FROM = "2026-11-12T10:00:00.000Z";
const FORECAST_TO = new Date(FORECAST_NOW + 7 * 24 * HOUR).toISOString();
export const FORECAST_NO_PLAN = "the forecast needs a reading of every account first";
const FORECAST_RESETS = {
  LB: "2026-11-16T17:00:00.000Z",
  AC: "2026-11-16T02:00:00.000Z",
  PR: "2026-11-14T19:00:00.000Z",
};
const FORECAST_FULL = {
  LB: "2026-11-15T20:30:00.000Z",
  AC: "2026-11-15T10:00:00.000Z",
  PR: "2026-11-14T11:30:00.000Z",
};
const FORECAST_LOW = { LB: 86, AC: 90, PR: 97 };
const FORECAST_SWITCHES = 42;
const FORECAST_SWITCHES_ONLY_WHEN_FULL = 11;
const FORECAST_PLANNED_AT_RESET = { LB: 100, AC: 100, PR: 100 };
const FORECAST_LAZY_AT_RESET = { LB: 90, AC: 80, PR: 100 };
const FORECAST_RUNS = [
  ["2026-11-12T10:00:00.000Z", "2026-11-12T12:00:00.000Z", "AC"],
  ["2026-11-12T12:00:00.000Z", "2026-11-12T13:00:00.000Z", "LB"],
  ["2026-11-12T14:00:00.000Z", "2026-11-12T15:00:00.000Z", "LB"],
  ["2026-11-12T15:00:00.000Z", "2026-11-12T17:00:00.000Z", "AC"],
  ["2026-11-12T17:00:00.000Z", "2026-11-12T19:00:00.000Z", "PR"],
  ["2026-11-12T19:30:00.000Z", "2026-11-12T20:00:00.000Z", "PR"],
  ["2026-11-12T20:00:00.000Z", "2026-11-12T22:00:00.000Z", "AC"],
  ["2026-11-12T22:00:00.000Z", "2026-11-13T00:00:00.000Z", "PR"],
  ["2026-11-13T08:00:00.000Z", "2026-11-13T10:00:00.000Z", "AC"],
  ["2026-11-13T10:00:00.000Z", "2026-11-13T13:00:00.000Z", "PR"],
  ["2026-11-13T14:00:00.000Z", "2026-11-13T17:30:00.000Z", "PR"],
  ["2026-11-13T17:30:00.000Z", "2026-11-13T19:00:00.000Z", "LB"],
  ["2026-11-13T19:30:00.000Z", "2026-11-13T20:30:00.000Z", "LB"],
  ["2026-11-13T20:30:00.000Z", "2026-11-13T22:30:00.000Z", "AC"],
  ["2026-11-13T22:30:00.000Z", "2026-11-14T00:00:00.000Z", "PR"],
  ["2026-11-14T09:00:00.000Z", "2026-11-14T11:30:00.000Z", "PR"],
  ["2026-11-14T11:30:00.000Z", "2026-11-14T13:00:00.000Z", "LB"],
  ["2026-11-14T15:00:00.000Z", "2026-11-14T16:00:00.000Z", "LB"],
  ["2026-11-14T16:00:00.000Z", "2026-11-14T18:00:00.000Z", "AC"],
  ["2026-11-14T18:00:00.000Z", "2026-11-14T20:30:00.000Z", "LB"],
  ["2026-11-14T20:30:00.000Z", "2026-11-14T21:00:00.000Z", "PR"],
  ["2026-11-15T09:00:00.000Z", "2026-11-15T10:00:00.000Z", "AC"],
  ["2026-11-15T10:00:00.000Z", "2026-11-15T12:30:00.000Z", "LB"],
  ["2026-11-15T12:30:00.000Z", "2026-11-15T13:00:00.000Z", "PR"],
  ["2026-11-15T15:00:00.000Z", "2026-11-15T17:30:00.000Z", "LB"],
  ["2026-11-15T17:30:00.000Z", "2026-11-15T20:00:00.000Z", "PR"],
  ["2026-11-15T20:00:00.000Z", "2026-11-15T20:30:00.000Z", "LB"],
  ["2026-11-15T20:30:00.000Z", "2026-11-15T21:00:00.000Z", "PR"],
  ["2026-11-16T08:00:00.000Z", "2026-11-16T10:00:00.000Z", "AC"],
  ["2026-11-16T10:00:00.000Z", "2026-11-16T13:00:00.000Z", "PR"],
  ["2026-11-16T14:00:00.000Z", "2026-11-16T16:00:00.000Z", "AC"],
  ["2026-11-16T16:00:00.000Z", "2026-11-16T17:00:00.000Z", "PR"],
  ["2026-11-16T17:00:00.000Z", "2026-11-16T19:00:00.000Z", "LB"],
  ["2026-11-16T19:30:00.000Z", "2026-11-16T21:30:00.000Z", "AC"],
  ["2026-11-16T21:30:00.000Z", "2026-11-16T23:30:00.000Z", "PR"],
  ["2026-11-16T23:30:00.000Z", "2026-11-17T00:00:00.000Z", "LB"],
  ["2026-11-17T08:00:00.000Z", "2026-11-17T10:00:00.000Z", "AC"],
  ["2026-11-17T10:00:00.000Z", "2026-11-17T13:00:00.000Z", "PR"],
  ["2026-11-17T14:00:00.000Z", "2026-11-17T16:00:00.000Z", "AC"],
  ["2026-11-17T16:00:00.000Z", "2026-11-17T18:30:00.000Z", "PR"],
  ["2026-11-17T18:30:00.000Z", "2026-11-17T19:00:00.000Z", "LB"],
  ["2026-11-17T19:30:00.000Z", "2026-11-17T21:30:00.000Z", "AC"],
  ["2026-11-17T21:30:00.000Z", "2026-11-18T00:00:00.000Z", "PR"],
  ["2026-11-18T08:00:00.000Z", "2026-11-18T10:00:00.000Z", "AC"],
  ["2026-11-18T10:00:00.000Z", "2026-11-18T13:00:00.000Z", "PR"],
  ["2026-11-18T14:00:00.000Z", "2026-11-18T16:00:00.000Z", "AC"],
  ["2026-11-18T16:00:00.000Z", "2026-11-18T18:30:00.000Z", "LB"],
  ["2026-11-18T18:30:00.000Z", "2026-11-18T19:00:00.000Z", "PR"],
  ["2026-11-18T19:30:00.000Z", "2026-11-19T00:00:00.000Z", "PR"],
  ["2026-11-19T08:00:00.000Z", "2026-11-19T10:00:00.000Z", "PR"],
];

// `?fixture=forecast-learning`: AC's rates are not known yet, and LB's are
// assumed from its plan. `?fixture=forecast-no-hours`: the rhythm has no
// typical working hour yet. `?fixture=forecast-unread`: no plan yet, AC still
// waits for its first reading (`window.rs`'s `no_plan_text`).
const FORECAST_NO_TYPICAL_HOUR = "no typical working hour yet";

function forecastVariant() {
  if (typeof location === "undefined" || typeof URLSearchParams !== "function") return null;
  return new URLSearchParams(location.search).get("fixture");
}

export function forecastPage() {
  const variant = forecastVariant();
  if (variant === "forecast-unread") {
    throw new Error(`${FORECAST_NO_PLAN}: AC has none yet; it comes with the next usage poll`);
  }
  const noTypicalHour = variant === "forecast-no-hours";
  const unknownRate = (abbr) => variant === "forecast-learning" && abbr === "AC";
  const assumedRate = (abbr) => variant === "forecast-learning" && abbr === "LB";
  const unknown = viewOrder().filter((id) => unknownRate(accountById(id).abbr));
  const assumed = viewOrder().filter((id) => assumedRate(accountById(id).abbr));
  const expire = (atReset) =>
    round2(
      sum(
        ACCOUNTS.map(
          (account) => ((100 - atReset[account.abbr]) / 100) * weeklyPrice(account)
        )
      )
    );
  const accounts = viewOrder().map((id) => {
    const account = accountById(id);
    const abbr = account.abbr;
    return {
      id,
      now: account.now,
      expected: unknownRate(abbr) ? null : FORECAST_PLANNED_AT_RESET[abbr],
      low: FORECAST_LOW[abbr],
      fullAt: FORECAST_FULL[abbr] === undefined ? null : FORECAST_FULL[abbr],
      resetsAt: FORECAST_RESETS[abbr],
      onlyWhenFullExpected: unknownRate(abbr) ? null : FORECAST_LAZY_AT_RESET[abbr],
      onlyWhenFullExpires: unknownRate(abbr)
        ? null
        : round2(((100 - FORECAST_LAZY_AT_RESET[abbr]) / 100) * weeklyPrice(account)),
    };
  });
  const lanes = viewOrder().map((id) => {
    const abbr = accountById(id).abbr;
    return {
      id,
      blocks: FORECAST_RUNS.filter(([, , account]) => account === abbr).map(([from, to]) => [
        from,
        to,
      ]),
      resets: [FORECAST_RESETS[abbr]],
    };
  });
  const prefixes = [];
  if (unknown.length > 0) {
    const names = unknown.map((id) => accountById(id).abbr).join(" and ");
    prefixes.push(`${names}'s rates are not known yet.`);
  }
  if (assumed.length > 0) {
    const names = assumed.map((id) => accountById(id).abbr).join(" and ");
    prefixes.push(`${names}'s rates are assumed from its plan.`);
  }
  return {
    basisWeeks: 12,
    assumed,
    unknown,
    kpis: {
      expirePlanned: expire(FORECAST_PLANNED_AT_RESET),
      expireOnlyWhenFull: expire(FORECAST_LAZY_AT_RESET),
      blockedHours: noTypicalHour ? null : 0,
      blockedHoursMissing: noTypicalHour ? FORECAST_NO_TYPICAL_HOUR : null,
      switches: FORECAST_SWITCHES,
      switchesPerDay: FORECAST_SWITCHES / 7,
      switchesOnlyWhenFull: FORECAST_SWITCHES_ONLY_WHEN_FULL,
    },
    accounts,
    lanes,
    laneOrder: [...viewOrder(), null],
    blocked: [],
    from: FORECAST_FROM,
    to: FORECAST_TO,
    sentence: [...prefixes, "Enough for the week."].join(" "),
  };
}

export function burnForecast() {
  resolveIds();
  if (statsEmpty()) throw new Error(FORECAST_NO_PLAN);
  return { data: forecastPage() };
}
