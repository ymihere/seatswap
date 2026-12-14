// The Sessions area's fixture: `sessions_view` and the `?fixture=agents400`
// session the bench opens.

import { isObject } from "../common.js";
import { currentFixture, isoIn } from "../fixture.js";

// ---------------------------------------------------------------------------
// the Sessions area's made-up view (spec §3.8), shaped by gui/window.rs
// ---------------------------------------------------------------------------

const SESSION_SUBV = 1.4696153846153845; // EUR per million output tokens
const SESSION_APIV = 20.357142857142858; // EUR at API prices
// The reason live_sessions.rs gives an agent whose model is not known yet.
const NO_AGENT_MODEL = "the agent's model is not known yet";
// The reason live_sessions.rs gives a Codex row whose last hour is not known.
const CODEX_LAST_HOUR_UNKNOWN =
  "the Codex session's token total went down, so its last hour is not known";
const DEEPSEEK_MODEL = "deepseek-v4.1-flash:cloud";
// `?fixture=longorg`: the in-use account's 40-character organization name.
const LONG_ORG_NAME = "Acme International Holdings and Partners";
const SESSION_PROJECTS = {
  atlas: "github.com/sam/atlas",
  "acme-kb": "github.com/acme/acme-kb",
  ledger: "github.com/sam/ledger",
  notes: "github.com/sam/notes",
};

// The page-shot hook below marks both running agents of session `dsh-b7` as
// done; every view built afterwards carries them done.
let agentsFinished = false;
let lastFinishedSession = null;
// The options of the last `sessions_view`, so a pushed view lists what the page
// asked for.
let lastOptions = { closed: "none", host: null };

function fixtureTokenCounts(million) {
  return { input: 0, out: Math.round(million * 1000000), cw: 0, cr: 0 };
}

// Nothing used is a known 0, as `Values::of(&[])` says: a session without
// answers and an hour without tokens are worth 0 in both halves, never "no
// tokens yet".
function fixtureSessionValues(million, currency = "EUR") {
  if (!(million > 0)) {
    return {
      api: 0,
      apiCurrency: currency,
      apiMissing: null,
      apiPartial: false,
      subscription: 0,
      currency,
      subscriptionMissing: null,
      subscriptionPartial: false,
    };
  }
  return {
    api: Number((million * SESSION_APIV).toFixed(2)),
    apiCurrency: currency,
    apiMissing: null,
    apiPartial: false,
    subscription: Number((million * SESSION_SUBV).toFixed(2)),
    currency,
    subscriptionMissing: null,
    subscriptionPartial: false,
  };
}

// A `Values` with both halves missing for one reason, as Values::missing does.
function fixtureMissingValues(reason) {
  return {
    api: null,
    apiCurrency: null,
    apiMissing: reason,
    apiPartial: false,
    subscription: null,
    currency: "EUR",
    subscriptionMissing: reason,
    subscriptionPartial: false,
  };
}

// The work of an unpriced subscription (R3): its API value is known, its
// subscription half is missing with the reason, so a sum keeps the priced part.
function fixtureUnpricedSubscriptionValues(million, reason, currency = "EUR") {
  return {
    ...fixtureSessionValues(million, currency),
    subscription: null,
    subscriptionMissing: reason,
    subscriptionPartial: false,
  };
}

// The value of a row's done agents: the sum of their tokens at the same
// per-million rate as the row's values. A done agent without a model keeps the
// missing reason in the sum, never dropping that agent.
function fixtureAgentsDoneValues(agents, currency = "EUR") {
  const done = agents.filter((agent) => !agent.running);
  if (done.some((agent) => agent.model === null || agent.model === undefined)) {
    return { ...fixtureMissingValues(NO_AGENT_MODEL), currency };
  }
  const million = done.reduce(
    (sum, agent) => sum + (agent.tokens && Number.isFinite(agent.tokens.out) ? agent.tokens.out : 0),
    0
  ) / 1000000;
  return fixtureSessionValues(million, currency);
}

function fixtureTodayAt(hours, minutes) {
  const date = new Date();
  date.setHours(hours, minutes, 0, 0);
  if (date.getTime() > Date.now()) date.setTime(Date.now() - (hours * 60 + minutes) * 60000);
  return date.toISOString();
}

function fixtureDaysAgoAt(days, hours, minutes) {
  const date = new Date();
  date.setDate(date.getDate() - days);
  date.setHours(hours, minutes, 0, 0);
  return date.toISOString();
}

// `provider` is the agent's own: a flash job and its workers under a Claude
// Code session are DeepSeek Harness agents.
function fixtureAgent(session, key, parent, kind, task, model, running, first, last, million, provider = "Claude Code") {
  return {
    agent: `${session}-${key}`,
    parent: parent ? `${session}-${parent}` : null,
    kind,
    task,
    provider,
    model,
    running,
    first,
    last,
    tokens: fixtureTokenCounts(million),
    values: fixtureSessionValues(million),
  };
}

function fixtureFinishedAgents(session, host, count, tokensFor) {
  const agents = [];
  for (let index = 0; index < count; index += 1) {
    const last = new Date(Date.now() - (index + 1) * 7 * 60000).toISOString();
    agents.push(
      fixtureAgent(
        session,
        `done-${index}`,
        null,
        index % 3 === 0 ? "general-purpose" : "Explore",
        host === "atlas" ? `finished task ${index + 1}` : null,
        index % 2 === 0 ? "claude-sonnet-5-5" : "claude-opus-5-5",
        false,
        new Date(Date.parse(last) - 5 * 60000).toISOString(),
        last,
        tokensFor(index)
      )
    );
  }
  return agents;
}

// `?fixture=agents400` in the address lists one very large session: 400 agents,
// 380 completed and 20 running, five of the running ones with agents of their
// own. It exercises the tree's depth and its many-agent case.
function fixtureWantsAgents400() {
  if (typeof location === "undefined" || typeof URLSearchParams !== "function") return false;
  try {
    return new URLSearchParams(location.search).get("fixture") === "agents400";
  } catch {
    return false;
  }
}

// `?fixture=noprovider` takes the provider away from the session with the flash
// job and from its agents, so the page's "a missing provider is an error on the
// row" can be seen.
function fixtureWantsNoProvider() {
  if (typeof location === "undefined" || typeof URLSearchParams !== "function") return false;
  try {
    return new URLSearchParams(location.search).get("fixture") === "noprovider";
  } catch {
    return false;
  }
}

// `?fixture=longorg` makes the in-use account's organization name 40
// characters long, so the "In use" KPI shows that it wraps inside its box.
function fixtureWantsLongOrg() {
  if (typeof location === "undefined" || typeof URLSearchParams !== "function") return false;
  try {
    return new URLSearchParams(location.search).get("fixture") === "longorg";
  } catch {
    return false;
  }
}

// The window reads the fixture object itself, not a copy, so changing the
// active view here reaches the KPI that shows the account in use.
function fixtureApplyLongOrg() {
  if (!fixtureWantsLongOrg()) return;
  const snapshot = currentFixture();
  if (!isObject(snapshot) || !Array.isArray(snapshot.views)) return;
  const active = snapshot.views.find(
    (view) => isObject(view) && (view.isActive === true || view.id === snapshot.activeId)
  );
  if (!isObject(active)) return;
  active.label = LONG_ORG_NAME;
  if (Array.isArray(snapshot.accounts)) {
    const account = snapshot.accounts.find((entry) => isObject(entry) && entry.id === active.id);
    if (isObject(account)) account.orgName = LONG_ORG_NAME;
  }
}

function fixtureAgents400(session, host) {
  const agents = [];
  const task = (index) =>
    host === "atlas" ? `many-agent task ${index + 1}` : null;
  for (let index = 0; index < 10; index += 1) {
    agents.push(
      fixtureAgent(
        session,
        `run-${index}`,
        null,
        index % 3 === 0 ? "Plan" : index % 2 === 0 ? "Explore" : "general-purpose",
        task(index),
        index % 2 === 0 ? "claude-sonnet-5-5" : "claude-opus-5-5",
        true,
        isoIn(-(index + 1) * 60000),
        null,
        0.05
      )
    );
    if (index < 5) {
      for (let child = 0; child < 2; child += 1) {
        agents.push(
          fixtureAgent(
            session,
            `run-${index}-child-${child}`,
            `run-${index}`,
            "Explore",
            task(10 + index * 2 + child),
            "claude-sonnet-5-5",
            true,
            isoIn(-(index + 2) * 60000),
            null,
            0.05
          )
        );
      }
    }
  }
  agents.push(...fixtureFinishedAgents(session, host, 380, () => 0.01));
  return agents;
}

function fixtureSessionRows() {
  const atlasDone = fixtureFinishedAgents("atlas-a6", "atlas", 38, (index) => {
    if (index === 0) return 0.3;
    if (index === 1) return 0.9;
    return Number(((9.6 - 1.2) / 36).toFixed(4));
  });
  atlasDone[0].task = "find the config loader";
  atlasDone[0].last = fixtureTodayAt(9, 2);
  atlasDone[0].first = new Date(Date.parse(atlasDone[0].last) - 5 * 60000).toISOString();
  atlasDone[1].task = "write the migration";
  atlasDone[1].last = fixtureTodayAt(8, 41);
  atlasDone[1].first = new Date(Date.parse(atlasDone[1].last) - 5 * 60000).toISOString();
  for (const index of [36, 37]) {
    atlasDone[index].last = isoIn(-26 * 3600000);
    atlasDone[index].first = isoIn(-27 * 3600000);
  }

  const a6Children = [
    fixtureAgent(
      "atlas-a6",
      "gp-explore",
      "gp",
      "Explore",
      "find the callers of retry()",
      "claude-sonnet-5-5",
      true,
      isoIn(-2 * 60000),
      null,
      0.1
    ),
  ];
  const a6Agents = [
    fixtureAgent(
      "atlas-a6",
      "gp",
      null,
      "general-purpose",
      "fix the failing tests",
      "claude-opus-5-5",
      true,
      isoIn(-12 * 60000),
      null,
      1.1
    ),
    fixtureAgent(
      "atlas-a6",
      "plan",
      null,
      "Plan",
      "design the retry logic",
      "claude-opus-5-5",
      true,
      isoIn(-60000),
      null,
      0.2
    ),
    fixtureAgent(
      "atlas-a6",
      "explore",
      null,
      "Explore",
      "map the order engine",
      "claude-sonnet-5-5",
      true,
      isoIn(-3 * 60000),
      null,
      0.4
    ),
    // A flash job that has not answered yet: no model and, while it runs, no
    // label, so its row is the flash tag alone under "DeepSeek Harness · no
    // answers yet".
    fixtureAgent(
      "atlas-a6",
      "flash-new",
      null,
      "flash",
      null,
      null,
      true,
      isoIn(-30 * 1000),
      null,
      0,
      "DeepSeek Harness"
    ),
    ...a6Children,
    ...atlasDone,
  ];

  const s56Agents = fixtureFinishedAgents("atlas-56", "atlas", 12, () => 0.1);
  s56Agents[0].task = "read the pricing module";

  const ddAgents = [
    fixtureAgent(
      "acme-kb-dd",
      "explore",
      null,
      "Explore",
      "list the ingest sources",
      "claude-sonnet-5-5",
      true,
      isoIn(-2 * 60000),
      null,
      0.1
    ),
    ...fixtureFinishedAgents("acme-kb-dd", "atlas", 6, () => 0.2166667),
  ];

  const b3Agents = fixtureFinishedAgents("atlas-b3", "vega", 4, () => 0.1);
  b3Agents[0].task = null;
  const staleFableAgents = fixtureFinishedAgents("acme-kb-91", "ledger", 5, () => 0.1);
  for (const agent of staleFableAgents.slice(0, 3)) {
    agent.running = true;
    agent.last = null;
  }
  const staleSonnetAgents = fixtureFinishedAgents("acme-kb-a2", "ledger", 3, () => 0.08);
  staleSonnetAgents[0].running = true;
  staleSonnetAgents[0].last = null;
  const ledgerAgents = fixtureFinishedAgents("ledger-02", "vega", 1, () => 0.05);
  // One done agent without a model, so its row's agentsDoneValues carries the
  // missing reason (as Values::sum keeps it).
  ledgerAgents[0].model = null;
  ledgerAgents[0].values = fixtureMissingValues(NO_AGENT_MODEL);
  const s47Agents = fixtureFinishedAgents("notes-47", "atlas", 2, (index) =>
    index === 0 ? 0.6 : 0.5
  );
  s47Agents[0].task = "research a usage endpoint";
  s47Agents[1].task = "research a second provider";

  // A Claude session with a flash job (kind "flash") and its two workers: the
  // job is one agent of the session and the workers hang under it (S-3). The
  // job's task is its label; its workers have no task. All three are DeepSeek
  // Harness agents under a Claude Code session.
  const flashAgents = [
    fixtureAgent(
      "notes-62",
      "flash",
      null,
      "flash",
      "seatswap link test: direct job",
      "deepseek-v4.1-flash:cloud",
      true,
      isoIn(-9 * 60000),
      null,
      0.3,
      "DeepSeek Harness"
    ),
    fixtureAgent(
      "notes-62",
      "flash-worker-1",
      "flash",
      null,
      null,
      "deepseek-v4.1-flash:cloud",
      true,
      isoIn(-7 * 60000),
      null,
      0.2,
      "DeepSeek Harness"
    ),
    fixtureAgent(
      "notes-62",
      "flash-worker-2",
      "flash",
      null,
      null,
      "deepseek-v4.1-flash:cloud",
      true,
      isoIn(-8 * 60000),
      null,
      0.1,
      "DeepSeek Harness"
    ),
  ];
  // A second flash job with exactly one worker (N-1), in a session of project
  // `ledger`: it is a leaf, so the job row keeps its figures and its "1
  // running" agents cell while the worker has no row of its own.
  const oneWorkerFlashAgents = [
    fixtureAgent(
      "ledger-4a",
      "flash-one",
      null,
      "flash",
      "ledger import: one worker",
      "deepseek-v4.1-flash:cloud",
      true,
      isoIn(-5 * 60000),
      null,
      0.6,
      "DeepSeek Harness"
    ),
    fixtureAgent(
      "ledger-4a",
      "flash-one-worker",
      "flash-one",
      null,
      null,
      "deepseek-v4.1-flash:cloud",
      true,
      isoIn(-3 * 60000),
      null,
      0.3,
      "DeepSeek Harness"
    ),
  ];
  // A Harness session of its own (no Claude session owns it): its agents are
  // its workers, not flash jobs.
  const harnessAgents = [
    fixtureAgent(
      "dsh-b7",
      "worker-1",
      null,
      null,
      "index the ledger",
      "deepseek-v4.1-flash:cloud",
      true,
      isoIn(-11 * 60000),
      null,
      0.4,
      "DeepSeek Harness"
    ),
    fixtureAgent(
      "dsh-b7",
      "worker-2",
      null,
      null,
      "check the totals",
      "deepseek-v4.1-flash:cloud",
      true,
      isoIn(-6 * 60000),
      null,
      0.2,
      "DeepSeek Harness"
    ),
    fixtureAgent(
      "dsh-b7",
      "worker-3",
      null,
      null,
      "read the old entries",
      "deepseek-v4.1-flash:cloud",
      false,
      isoIn(-20 * 60000),
      isoIn(-12 * 60000),
      0.1,
      "DeepSeek Harness"
    ),
  ];
  // An Antigravity (`agy`) session with one running and one finished subagent.
  const agyAgents = [
    fixtureAgent(
      "atlas-ag",
      "sub-1",
      null,
      "research",
      "check token bucket boundaries",
      "gemini-3.5-pro-high",
      true,
      isoIn(-7 * 60000),
      null,
      0.25,
      "Antigravity"
    ),
    fixtureAgent(
      "atlas-ag",
      "sub-2",
      null,
      "research",
      "read the annotation titles",
      "gemini-3.5-pro-high",
      false,
      isoIn(-18 * 60000),
      isoIn(-9 * 60000),
      0.15,
      "Antigravity"
    ),
  ];

  const make = (name, project, host, status, model, since, million, lastHour, running, done, agents, options = {}) => ({
    session: name,
    host,
    label: name,
    title: options.title === undefined ? null : options.title,
    projectId: { kind: "repo", id: SESSION_PROJECTS[project] },
    project,
    org: null,
    cwd: `/home/sam/projects/${project}`,
    provider: options.provider || "Claude Code",
    model,
    tied: options.tied === true,
    status,
    since,
    started: since,
    agentsRunning: running,
    agentsDone: done,
    agents,
    tokens: fixtureTokenCounts(million),
    lastHour: options.lastHourMissing ? null : fixtureTokenCounts(lastHour),
    values: options.subscriptionMissing
      ? fixtureUnpricedSubscriptionValues(
          million,
          options.subscriptionMissing,
          options.currency || "EUR"
        )
      : fixtureSessionValues(million, options.currency || "EUR"),
    lastHourValues: options.lastHourMissing
      ? fixtureMissingValues(options.lastHourMissing)
      : fixtureSessionValues(lastHour, options.currency || "EUR"),
    agentsDoneValues: fixtureAgentsDoneValues(agents, options.currency || "EUR"),
  });

  const rows = [
    make("atlas-a6", "atlas", "atlas", "busy", "claude-opus-5-5", isoIn(-(2 * 60 + 31) * 60000), 12.4, 1.9, 4, 38, a6Agents, {
      title: "Fix the invoice export",
    }),
    make("atlas-56", "atlas", "atlas", "idle", "claude-opus-5-5", isoIn(-6 * 3600000), 8.1, 0, 0, 12, s56Agents, {
      title: "Ledger import speed-up",
    }),
    make("atlas-11", "atlas", "atlas", "closed", "claude-opus-5-5", fixtureTodayAt(9, 12), 7.9, 0, 0, 17, [], {
      title: "Weekly rings in the pop-up",
    }),
    make("atlas-b3", "atlas", "vega", "idle", "claude-fable-5-2", isoIn(-100 * 60000), 3.9, 0.5, 0, 4, b3Agents, {
      title: "Retry the failed sync",
      tied: true,
      currency: "USD",
    }),
    make("acme-kb-dd", "acme-kb", "atlas", "waiting", "claude-opus-5-5", isoIn(-4 * 60000), 2.2, 0.8, 1, 6, ddAgents, {
      title: "Rebuild the Acme knowledge-base index after the schema change",
    }),
    make("acme-kb-3c", "acme-kb", "atlas", "closed", "claude-opus-5-5", fixtureTodayAt(8, 40), 4.4, 0, 0, 9, [], {
      title: "Trim the release notes",
    }),
    make("atlas-c4", "atlas", "atlas", "closed", "claude-mythos-5-2", fixtureTodayAt(7, 30), 1.1, 0, 0, 5, [], {
      title: "Audit the retry logic",
      tied: true,
    }),
    make("acme-kb-74", "acme-kb", "atlas", "idle", "claude-sonnet-5-5", isoIn(-10 * 3600000), 0.3, 0, 0, 0, [], {
      title: "Map the order engine",
      tied: true,
    }),
    make("acme-kb-91", "acme-kb", "ledger", { other: "no report" }, "claude-fable-5-2", isoIn(-3 * 3600000), 1.2, 0, 3, 2, staleFableAgents, {
      title: "Check the stale report",
      tied: true,
    }),
    make("acme-kb-a2", "acme-kb", "ledger", { other: "no report" }, "claude-sonnet-5-5", isoIn(-3 * 3600000), 0.9, 0, 1, 2, staleSonnetAgents, {
      title: "Read the ingest sources",
    }),
    make("ledger-02", "ledger", "vega", "idle", "claude-opus-5-5", isoIn(-17 * 3600000), 0.1, 0, 0, 1, ledgerAgents, {
      title: "Speed up the ledger export",
    }),
    make("ledger-9e", "ledger", "vega", "closed", "claude-opus-5-5", fixtureDaysAgoAt(3, 22, 5), 1.6, 0, 0, 3, []),
    make("ledger-c1", "ledger", "atlas", "idle", "gpt-6-astra", isoIn(-35 * 60000), 0.4, 0, 0, 0, [], {
      provider: "Codex",
      title: "Identify the ledger rounding",
      lastHourMissing: CODEX_LAST_HOUR_UNKNOWN,
      subscriptionMissing: "no price entered",
    }),
    make("dsh-b7", "atlas", "atlas", "busy", DEEPSEEK_MODEL, isoIn(-11 * 60000), 0.7, 0.6, 2, 1, harnessAgents, {
      provider: "DeepSeek Harness",
      title: "Atlas link test",
    }),
    make("atlas-ag", "atlas", "atlas", "busy", "gemini-3.5-pro-high", isoIn(-14 * 60000), 1.4, 0.7, 1, 1, agyAgents, {
      provider: "Antigravity",
      title: "Audit the Antigravity reader",
    }),
    make("notes-62", "notes", "atlas", "busy", "claude-fable-5-2", isoIn(-20 * 1000), 1.8, 0.5, 3, 0, flashAgents, {
      title: "Patch the release notes",
    }),
    make("ledger-4a", "ledger", "vega", "busy", "claude-opus-5-5", isoIn(-20 * 1000), 1.3, 0.3, 2, 0, oneWorkerFlashAgents, {
      title: "Ledger import with one flash worker",
    }),
    make("notes-47", "notes", "atlas", "busy", "claude-fable-5-2", isoIn(-6 * 60000), 5.3, 1.2, 0, 2, s47Agents, {
      title: "Research a usage endpoint",
      tied: true,
    }),
    make("notes-b9", "notes", "atlas", "idle", null, isoIn(-19 * 3600000), 0, 0, 0, 0, []),
  ];
  if (fixtureWantsAgents400()) {
    rows.push(
      make(
        "atlas-7c",
        "atlas",
        "atlas",
        "busy",
        "claude-opus-5-5",
        isoIn(-60 * 60000),
        4.8,
        0.8,
        20,
        380,
        fixtureAgents400("atlas-7c", "atlas")
      )
    );
  }
  if (agentsFinished) fixtureFinishTwoAgents(rows);
  return rows;
}

// The fixture hook's change, made on every view built after it was called: the
// session `dsh-b7`, which has exactly two running agents, gets them done, so
// the page sees `agentsRunning` drop from 2 to 0 as a live view would show it.
function fixtureFinishTwoAgents(rows) {
  const session = rows.find((row) => row.session === "dsh-b7");
  if (!session) throw new Error("the fixture session dsh-b7 is missing");
  const agents = Array.isArray(session.agents) ? session.agents : [];
  const running = agents.filter((agent) => agent.running === true);
  if (running.length !== 2) {
    throw new Error(
      `the fixture session ${session.session} has ${running.length} running agents, not 2`
    );
  }
  const at = new Date().toISOString();
  for (const agent of running) {
    agent.running = false;
    agent.last = at;
  }
  session.agentsRunning = 0;
  session.agentsDone = agents.filter((agent) => agent.running !== true).length;
  session.agentsDoneValues = fixtureAgentsDoneValues(agents);
  lastFinishedSession = session.session;
}

function fixtureAddTokens(one, other) {
  return {
    input: one.input + other.input,
    out: one.out + other.out,
    cw: one.cw + other.cw,
    cr: one.cr + other.cr,
  };
}

// The values of a group per R3: a row's missing half keeps the known parts of
// the other rows and makes that half partial with the first reason; a half with
// no known part stays missing. The made-up rows are all priced at the same
// rate, so the known parts add up through `of`.
function fixtureSumValues(rows, field, millionOf, of) {
  const known = { api: 0, subscription: 0 };
  const missing = { api: 0, subscription: 0 };
  const millions = { api: 0, subscription: 0 };
  const reason = { api: null, subscription: null };
  for (const row of rows) {
    const values = row[field];
    if (!isObject(values)) continue;
    for (const half of ["api", "subscription"]) {
      const amount = half === "api" ? values.api : values.subscription;
      const why = half === "api" ? values.apiMissing : values.subscriptionMissing;
      const partial =
        half === "api" ? values.apiPartial === true : values.subscriptionPartial === true;
      if (amount !== null && amount !== undefined) {
        known[half] += 1;
        millions[half] += millionOf(row);
      }
      if (amount === null || amount === undefined || partial) {
        missing[half] += 1;
        if (reason[half] === null && typeof why === "string") reason[half] = why;
      }
    }
  }
  const api = known.api > 0 ? of(millions.api) : null;
  const subscription = known.subscription > 0 ? of(millions.subscription) : null;
  const zero = of(0);
  return {
    api: api ? api.api : null,
    apiCurrency: api ? api.apiCurrency : null,
    apiMissing: missing.api > 0 ? reason.api : null,
    apiPartial: api !== null && missing.api > 0,
    subscription: subscription ? subscription.subscription : null,
    currency: subscription ? subscription.currency : zero.currency,
    subscriptionMissing: missing.subscription > 0 ? reason.subscription : null,
    subscriptionPartial: subscription !== null && missing.subscription > 0,
  };
}

function fixtureSums(rows) {
  const groups = new Map();
  const group = (of) => {
    const key = JSON.stringify(of);
    if (!groups.has(key)) {
      groups.set(key, {
        of,
        sessions: 0,
        agentsRunning: 0,
        agentsDone: 0,
        tokens: fixtureTokenCounts(0),
        lastHour: fixtureTokenCounts(0),
        lastHourUnknown: false,
        rows: [],
      });
    }
    return groups.get(key);
  };
  group({ kind: "all" });
  for (const row of rows) {
    const keys = [
      { kind: "all" },
      { kind: "provider", provider: row.provider },
      { kind: "project", project: row.projectId },
      { kind: "providerModel", provider: row.provider, model: row.model },
      { kind: "model", model: row.model },
    ];
    for (const key of keys) {
      const found = group(key);
      found.sessions += 1;
      found.agentsRunning += row.agentsRunning;
      found.agentsDone += row.agentsDone;
      found.tokens = fixtureAddTokens(found.tokens, row.tokens);
      if (row.lastHour === null) found.lastHourUnknown = true;
      else found.lastHour = fixtureAddTokens(found.lastHour, row.lastHour);
      found.rows.push(row);
    }
  }
  return Array.from(groups.values()).map((found) => ({
    of: found.of,
    sessions: found.sessions,
    agentsRunning: found.agentsRunning,
    agentsDone: found.agentsDone,
    tokens: found.tokens,
    lastHour: found.lastHourUnknown ? null : found.lastHour,
    values: fixtureSumValues(
      found.rows,
      "values",
      (row) => (row.tokens ? row.tokens.out : 0) / 1000000,
      fixtureSessionValues
    ),
    lastHourValues: fixtureSumValues(
      found.rows,
      "lastHourValues",
      (row) => (row.lastHour ? row.lastHour.out : 0) / 1000000,
      fixtureSessionValues
    ),
  }));
}

export function fixtureSessionsView(args) {
  fixtureApplyLongOrg();
  const options = isObject(args) && isObject(args.options) ? args.options : {};
  const closed = typeof options.closed === "string" ? options.closed : "none";
  if (!["none", "day", "week", "month"].includes(closed)) {
    throw new Error(`unknown closed filter ${JSON.stringify(options.closed)}`);
  }
  const host = typeof options.host === "string" && options.host !== "" ? options.host : null;
  lastOptions = { closed, host };
  const now = Date.now();
  const days = closed === "day" ? 1 : closed === "week" ? 7 : closed === "month" ? 30 : 0;
  let rows = fixtureSessionRows();
  if (fixtureWantsNoProvider()) {
    const row = rows.find((candidate) => candidate.session === "notes-62");
    if (!row) throw new Error("the no-provider fixture row is missing");
    row.provider = null;
    for (const agent of row.agents) agent.provider = null;
  }
  if (closed === "none") {
    rows = rows.filter((row) => row.status !== "closed");
  } else {
    rows = rows.filter(
      (row) => row.status !== "closed" || Date.parse(row.since) >= now - days * 86400000
    );
  }
  if (host !== null) rows = rows.filter((row) => row.host === host);
  return {
    at: new Date(now).toISOString(),
    thisHost: "atlas",
    hosts: [
      { host: "atlas", at: new Date(now).toISOString(), stale: false, this: true },
      { host: "vega", at: new Date(now - 2 * 60000).toISOString(), stale: false, this: false },
      {
        host: "ledger",
        at: new Date(now - 3 * 3600000).toISOString(),
        stale: true,
        this: false,
      },
    ],
    sessions: rows,
    sums: fixtureSums(rows),
    switchEffect: {
      losesThinking: 3,
      losesThinkingBusy: 1,
      losesThinkingModels: ["claude-fable-5-2", "claude-sonnet-5-5"],
      resend: 2,
      free: 4,
    },
    currency: "EUR",
    unavailable: null,
  };
}

// The page-shot step calls `window.__sessionsFixture.finishAgents()`. The new
// view goes over a browser event of the same name the live app uses; the
// page's listener hands it to `applyView`, the path a live view takes.
function fixturePushSessionsView() {
  const view = fixtureSessionsView({ options: { ...lastOptions } });
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent("sessions-view", { detail: view }));
  }
  return view;
}

if (typeof window !== "undefined") {
  window.__sessionsFixture = {
    finishAgents() {
      agentsFinished = true;
      fixturePushSessionsView();
      return lastFinishedSession;
    },
  };
}
