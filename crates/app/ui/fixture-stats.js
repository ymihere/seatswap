// The statistics fixture (G-1): serves the exported JSON answers of the demo
// history (`crates/app/ui/fixture/stats/*.json`) produced directly by the Rust
// core via `export_stats`. A query the exported files do not hold is an error
// that says so; it is never answered with another query's file.

import { ensureFixture } from "./fixture.js";

// The two Claude account ids that `stats::fixture::write` creates; mapped to
// the built-in snapshot's LB and AC ids so account chips and links match in
// browser fixture mode without altering the exported JSON files.
const DEMO_LB_ID = "7c1e4b2a9d3f4e6ab8c52f0a1d7e9b34";
const DEMO_AC_ID = "2b7d9c1e5a4f4c3b9e8d7f6a5b4c3d2e";

const SUPPORTED_RANGES = new Set(["weeks5", "thisWeek"]);
const PAGE_COMMANDS = new Set([
  "stats_overview",
  "stats_subscriptions",
  "stats_projects",
  "stats_project_detail",
  "stats_activity",
]);
const fileCache = new Map();

function fixtureMode() {
  if (typeof location === "undefined" || typeof URLSearchParams !== "function") return null;
  return new URLSearchParams(location.search).get("fixture");
}

function idMap() {
  const snapshot = ensureFixture();
  const map = new Map();
  if (snapshot && Array.isArray(snapshot.accounts)) {
    const lb = snapshot.accounts.find((a) => a && a.abbr === "LB");
    const ac = snapshot.accounts.find((a) => a && a.abbr === "AC");
    if (lb && typeof lb.id === "string" && lb.id !== "") map.set(DEMO_LB_ID, lb.id);
    if (ac && typeof ac.id === "string" && ac.id !== "") map.set(DEMO_AC_ID, ac.id);
  }
  return map;
}

function remapIds(value, map) {
  if (map.size === 0 || value === null || value === undefined) return value;
  if (typeof value === "string") return map.get(value) ?? value;
  if (Array.isArray(value)) return value.map((item) => remapIds(item, map));
  if (typeof value === "object") {
    const out = {};
    for (const [k, v] of Object.entries(value)) {
      const mappedKey = map.get(k) ?? k;
      out[mappedKey] = remapIds(v, map);
    }
    return out;
  }
  return value;
}

async function loadJson(filename) {
  let cached = fileCache.get(filename);
  if (!cached) {
    const url = new URL(`./fixture/stats/${filename}`, import.meta.url);
    cached = fetch(url)
      .then(async (response) => {
        if (!response.ok) {
          throw new Error(`cannot load statistics fixture ${filename} (${response.status})`);
        }
        return response.json();
      })
      .catch((error) => {
        fileCache.delete(filename);
        throw error;
      });
    fileCache.set(filename, cached);
  }
  const raw = await cached;
  return remapIds(raw, idMap());
}

function sameProjectKey(a, b) {
  if (!a || !b || typeof a !== "object" || typeof b !== "object") return false;
  return a.kind === b.kind && a.id === b.id && a.repo === b.repo && a.folder === b.folder;
}

function requireDemoRange(query) {
  if (!query || typeof query !== "object") {
    throw new Error("statistics fixture requires a query object");
  }
  if (!SUPPORTED_RANGES.has(query.range)) {
    throw new Error(
      `the demo fixture has no file for range ${JSON.stringify(query.range)} (only weeks5 and thisWeek)`
    );
  }
  if (Array.isArray(query.accounts) && query.accounts.length > 0) {
    throw new Error("the demo fixture has no file for a subset of accounts");
  }
  if (query.host !== null && query.host !== undefined) {
    throw new Error(`the demo fixture has no file for host ${JSON.stringify(query.host)}`);
  }
  return query.range;
}

export async function fixtureStats(command, args) {
  const mode = fixtureMode();
  const params = args || {};
  if (command === "stats_frame") {
    if (mode === "stats-fresh") {
      return { hosts: ["atlas"], historyStart: null, historyBytes: 0 };
    }
    return loadJson("frame.json");
  }
  if (!PAGE_COMMANDS.has(command)) {
    throw new Error(`unknown command ${JSON.stringify(command)}`);
  }
  if (mode === "stats-empty") {
    return { empty: { recordingSince: "2026-11-09T08:00:00Z" } };
  }
  const range = requireDemoRange(params.query);
  switch (command) {
    case "stats_overview":
      return { data: await loadJson(`overview-${range}.json`) };
    case "stats_subscriptions":
      return { data: await loadJson(`subscriptions-${range}.json`) };
    case "stats_projects":
      return { data: await loadJson(`projects-${range}.json`) };
    case "stats_project_detail": {
      const list = await loadJson(`projectDetails-${range}.json`);
      const entry = Array.isArray(list)
        ? list.find((item) => item && sameProjectKey(item.key, params.key))
        : null;
      if (!entry) {
        throw new Error(
          `the demo fixture has no project detail for ${JSON.stringify(params.key)} in ${range}`
        );
      }
      return { data: entry.detail };
    }
    case "stats_activity":
      return { data: await loadJson(`activity-${range}.json`) };
    default:
      throw new Error(`unknown command ${JSON.stringify(command)}`);
  }
}
