// The Statistics area of the large window (spec §3, R11–R12): the range, the
// subscriptions, the host, the four page tabs, the shared notes block, and the
// pages under areas/statistics/. Plain ES2020, no framework.

import {
  accountNameText,
  amountNode,
  amountText,
  amountTip,
  banner,
  clear,
  contrastText,
  dateText,
  errorMessage,
  h,
  isColor,
  isObject,
  plural,
  readChoice,
  tokens,
  writeChoice,
} from "../common.js";
import { hideTip } from "../charts.js";

const RANGE_KEY = "seatswap.stats.range";
const ACCOUNTS_KEY = "seatswap.stats.accounts";
const HOST_KEY = "seatswap.stats.host";
const TAB_KEY = "seatswap.stats.tab";

const RANGES = [
  { id: "thisWeek", label: "This week" },
  { id: "lastWeek", label: "Last week" },
  { id: "weeks5", label: "5 weeks" },
  { id: "weeks13", label: "13 weeks" },
  { id: "weeks52", label: "52 weeks" },
  { id: "all", label: "All" },
];

const PAGES = [
  { id: "overview", title: "Overview" },
  { id: "subscriptions", title: "Subscriptions" },
  { id: "projects", title: "Projects" },
  { id: "activity", title: "Activity" },
];
const PAGE_IDS = PAGES.map((page) => page.id);

const state = {
  active: false,
  container: null,
  context: null,
  snapshot: null,
  root: null,
  head: null,
  tabrow: null,
  errorHost: null,
  notesHost: null,
  pageHost: null,
  accounts: [],
  hosts: null,
  historyStart: null,
  historyBytes: null,
  loadSecs: null,
  hostError: null,
  choiceError: null,
  // A frame question of `refreshNewInstall` is under way.
  frameAsked: false,
  range: "weeks5",
  excluded: new Set(),
  host: "*",
  page: "overview",
  query: null,
  accountKey: "",
  loadToken: 0,
};

// The page's empty text: exactly the text the plan gives, with the stats pages'
// date ("Mon 9 Nov"), or without a date when the history has no first record.
function emptyRangeText(recordingSince) {
  if (typeof recordingSince !== "string" || recordingSince === "") return "Nothing recorded yet.";
  if (Number.isNaN(Date.parse(recordingSince))) return "Nothing recorded yet.";
  return `Nothing recorded yet. seatswap has been recording since ${dateText(recordingSince)}.`;
}

// A new install: a history with no reading and no switch yet (the frame's
// `historyStart` is null). Every page would be cards of dashes, so the area
// shows this one note in place of the page instead. A history of accounts that
// were all removed since stays on show. A frame that could not be read is not a
// new install: its banner stands.
function newInstall() {
  if (state.hostError !== null || state.historyBytes === null) return false;
  return state.historyStart === null;
}

function newInstallNote() {
  const first =
    state.accounts.length === 0
      ? "Save your first account in the pop-up. Statistics start with its first usage reading."
      : "Statistics start with the first usage reading, which comes with the next usage poll.";
  return h("div", { class: "stats-fresh" }, [
    h("p", { class: "stats-fresh-title", text: "No statistics yet" }),
    h("p", { class: "stats-fresh-text", text: first }),
    h("p", {
      class: "stats-fresh-text",
      text: "Then Activity fills in as you work, the money once a first limit window is read.",
    }),
  ]);
}

class EmptyRange extends Error {
  constructor(recordingSince) {
    super(emptyRangeText(recordingSince));
    this.name = "EmptyRange";
    this.recordingSince =
      typeof recordingSince === "string" && recordingSince !== "" ? recordingSince : null;
  }
}

// The one list of views the frame and every page use: the stored accounts and,
// after them, one view per provider subscription. A provider subscription's id
// is its `account.acc`. `price` is the snapshot's monthly price, `null` when
// none is entered.
function accountsFrom(snapshot) {
  if (!isObject(snapshot)) return [];
  const views = [];
  if (Array.isArray(snapshot.accounts)) {
    for (const account of snapshot.accounts) {
      if (!isObject(account) || typeof account.id !== "string") continue;
      views.push({
        id: account.id,
        abbr: account.abbr,
        label: account.label,
        color: account.color,
        plan: account.plan,
        price: typeof account.price === "number" ? account.price : null,
      });
    }
  }
  if (Array.isArray(snapshot.providerSubscriptions)) {
    for (const subscription of snapshot.providerSubscriptions) {
      if (
        !isObject(subscription) ||
        !isObject(subscription.account) ||
        typeof subscription.account.acc !== "string"
      ) {
        continue;
      }
      views.push({
        id: subscription.account.acc,
        abbr: subscription.abbr,
        label: subscription.label,
        color: subscription.color,
        plan: subscription.plan,
        price: typeof subscription.price === "number" ? subscription.price : null,
      });
    }
  }
  return views;
}

function pageFromSub(sub) {
  if (typeof sub !== "string" || sub === "") return null;
  if (PAGE_IDS.includes(sub)) {
    writeChoice(TAB_KEY, sub);
    return sub;
  }
  console.warn(`[statistics] unknown tab ${JSON.stringify(sub)} in the address; keeping the chosen tab`);
  return null;
}

// The query's account list: empty means every account, also those no longer
// stored whose history still counts; only a chip taken out names the chosen ids.
function chosenIds() {
  if (state.excluded.size === 0) return [];
  return state.accounts.filter((view) => !state.excluded.has(view.id)).map((view) => view.id);
}

function chosenAccounts() {
  return state.accounts.filter((view) => !state.excluded.has(view.id));
}

function buildQuery() {
  return {
    range: state.range,
    accounts: chosenIds(),
    host: state.host === "*" ? null : state.host,
  };
}

function writeExcluded() {
  const ordered = state.accounts
    .map((view) => view.id)
    .filter((id) => state.excluded.has(id));
  writeChoice(ACCOUNTS_KEY, ordered.join(","));
}

function reconcileExcluded(excluded, accounts, keepAtLeastOne) {
  state.choiceError = null;
  const known = new Set(accounts.map((view) => view.id));
  const next = new Set();
  for (const id of excluded) {
    if (known.has(id)) next.add(id);
    else console.warn(`[statistics] dropped the kept account ${JSON.stringify(id)}: it is no longer stored`);
  }
  if (keepAtLeastOne && accounts.length > 0 && next.size >= accounts.length) {
    // The stored choice would leave no account at all. It is reset, and the
    // area shows that in its error banner: never a silent fallback.
    state.choiceError =
      "the kept account choice leaves no account; every account is shown again";
    next.clear();
  }
  return next;
}

function readExcluded(accounts) {
  const raw = readChoice(ACCOUNTS_KEY, (value) => typeof value === "string", "");
  const ids = raw
    .split(",")
    .map((id) => id.trim())
    .filter((id) => id !== "");
  return reconcileExcluded(new Set(ids), accounts, true);
}

// ---------------------------------------------------------------------------
// the frame
// ---------------------------------------------------------------------------

function accountChip(view) {
  const chosen = !state.excluded.has(view.id);
  const color = isColor(view.color) ? view.color : "var(--muted)";
  const onlyChosen = chosen && chosenIds().length === 1;
  const label = String(view.abbr || view.label || view.id);
  const node = h("button", {
    type: "button",
    class: `stats-account${chosen ? "" : " stats-account-off"}`,
    "aria-label": `Show ${label}`,
    "aria-pressed": chosen ? "true" : "false",
    disabled: onlyChosen,
    title: onlyChosen
      ? "at least one account"
      : `${label}${view.label ? ` · ${view.label}` : ""} — click to ${
          chosen ? "take it out" : "bring it back"
        }`,
  });
  node.textContent = label;
  node.style.borderColor = color;
  if (chosen) {
    node.style.background = color;
    node.style.color = contrastText(color);
  } else {
    node.style.background = "transparent";
    node.style.color = "var(--text)";
  }
  node.addEventListener("click", () => toggleAccount(view.id));
  return node;
}

function renderChips() {
  const host = h("div", { class: "stats-chips" });
  for (const view of state.accounts) host.appendChild(accountChip(view));
  return host;
}

function renderHostSelect() {
  if (!Array.isArray(state.hosts) || state.hosts.length <= 1) return null;
  const select = h("select", {
    class: "stats-host",
    "aria-label": "Host",
    onchange: (event) => selectHost(event.target.value),
  });
  const all = h("option", { value: "*", text: "All hosts" });
  if (state.host === "*") all.selected = true;
  select.appendChild(all);
  for (const name of state.hosts) {
    const option = h("option", { value: name, text: name });
    if (state.host === name) option.selected = true;
    select.appendChild(option);
  }
  return select;
}

function renderRangeTabs() {
  const tabs = h("div", { class: "stats-tabs", role: "group", "aria-label": "Range" });
  for (const range of RANGES) {
    tabs.appendChild(
      h(
        "button",
        {
          type: "button",
          class: `stats-tab${state.range === range.id ? " stats-tab-on" : ""}`,
          "aria-pressed": state.range === range.id ? "true" : "false",
          onclick: () => selectRange(range.id),
        },
        range.label
      )
    );
  }
  return tabs;
}

function renderPageTabs() {
  const tabs = h("div", { class: "stats-tabs", role: "tablist", "aria-label": "Page" });
  for (const page of PAGES) {
    tabs.appendChild(
      h(
        "button",
        {
          type: "button",
          role: "tab",
          class: `stats-tab${state.page === page.id ? " stats-tab-on" : ""}`,
          "aria-selected": state.page === page.id ? "true" : "false",
          onclick: () => selectTab(page.id),
        },
        page.title
      )
    );
  }
  return tabs;
}

// "4.6 MB": the history's size as the frame writes it, one decimal and one
// megabyte = 1 048 576 bytes.
function historySizeText(bytes) {
  if (typeof bytes !== "number" || !Number.isSafeInteger(bytes) || bytes < 0) {
    throw new Error(`invalid history size ${String(bytes)}: use a whole number of bytes`);
  }
  return `${(bytes / 1048576).toFixed(1)} MB`;
}

function renderFrame() {
  if (!state.head || !state.tabrow) return;
  clear(state.head);
  clear(state.tabrow);

  const accounts = state.accounts.length;
  const meta = [
    plural(accounts, "subscription", "subscriptions"),
    Array.isArray(state.hosts) ? plural(state.hosts.length, "host", "hosts") : "— hosts",
  ];
  if (typeof state.historyStart === "string") {
    meta.push(`since ${dateText(state.historyStart)} · now`);
  }
  state.head.appendChild(
    h("p", {
      class: "stats-meta",
      text: meta.join(" · "),
      title:
        state.hostError === null
          ? undefined
          : `the host list could not be read: ${state.hostError}`,
    })
  );

  const controls = h("div", { class: "stats-controls" });
  controls.appendChild(renderChips());
  const hostSelect = renderHostSelect();
  if (hostSelect) controls.appendChild(hostSelect);
  controls.appendChild(renderRangeTabs());
  state.head.appendChild(controls);

  state.tabrow.appendChild(renderPageTabs());
  const spacer = h("span", { class: "sp" });
  state.tabrow.appendChild(spacer);
  const metaParts = [];
  if (state.historyBytes !== null) {
    metaParts.push(`history: ${historySizeText(state.historyBytes)}`);
  }
  if (typeof state.loadSecs === "number" && Number.isFinite(state.loadSecs)) {
    metaParts.push(`page in ${state.loadSecs.toFixed(1)} s`);
  }
  if (metaParts.length > 0) {
    state.tabrow.appendChild(
      h("span", {
        class: "stats-history",
        text: metaParts.join(" · "),
      })
    );
  }
  state.tabrow.appendChild(
    h(
      "button",
      {
        type: "button",
        class: "hbtn xs stats-export",
        title: "The export lives in Settings → History and hosts",
        onclick: () => {
          location.hash = "settings/history";
        },
      },
      "Export"
    )
  );
}

// ---------------------------------------------------------------------------
// the choices
// ---------------------------------------------------------------------------

function selectRange(id) {
  if (!RANGES.some((range) => range.id === id)) throw new Error(`unknown range ${JSON.stringify(id)}`);
  state.range = id;
  writeChoice(RANGE_KEY, id);
  state.query = buildQuery();
  renderFrame();
  void loadPage();
}

function toggleAccount(id) {
  if (!state.accounts.some((view) => view.id === id)) return;
  state.choiceError = null;
  const chosen = chosenIds();
  if (chosen.includes(id) && chosen.length === 1) return;
  if (state.excluded.has(id)) state.excluded.delete(id);
  else state.excluded.add(id);
  writeExcluded();
  state.query = buildQuery();
  renderFrame();
  void loadPage();
}

function selectHost(value) {
  state.host = value;
  writeChoice(HOST_KEY, value);
  state.query = buildQuery();
  renderFrame();
  void loadPage();
}

function selectTab(id) {
  if (!PAGE_IDS.includes(id)) throw new Error(`unknown tab ${JSON.stringify(id)}`);
  state.page = id;
  writeChoice(TAB_KEY, id);
  const target = `statistics/${id}`;
  if (location.hash.slice(1) !== target) location.hash = target;
  // The address change asks the window to render the area; load here too so the
  // page is shown even when this module's render sees the tab already chosen.
  renderFrame();
  void loadPage();
}

// ---------------------------------------------------------------------------
// shared helpers handed to every page in `env` (U-1, R11, R12)
// ---------------------------------------------------------------------------

function mondayOf(date) {
  const local = new Date(date.getFullYear(), date.getMonth(), date.getDate());
  const offset = (local.getDay() + 6) % 7;
  local.setDate(local.getDate() - offset);
  return local;
}

function rangeWordsFor(range, historyStart) {
  switch (range) {
    case "thisWeek":
      return "this week";
    case "lastWeek":
      return "last week";
    case "weeks5":
      return "the 5 weeks";
    case "weeks13":
      return "the 13 weeks";
    case "weeks52":
      return "the 52 weeks";
    case "all": {
      if (typeof historyStart !== "string") return "all weeks";
      const start = new Date(historyStart);
      if (Number.isNaN(start.getTime())) return "all weeks";
      const a = mondayOf(start);
      const b = mondayOf(new Date());
      const weeks = Math.max(1, Math.round((b.getTime() - a.getTime()) / (7 * 86400000)) + 1);
      return weeks === 1 ? "this week" : `the ${weeks} weeks`;
    }
    default:
      throw new Error(`unknown range ${JSON.stringify(range)}`);
  }
}

function subscriptionAbbr(id) {
  return accountNameText(state.accounts, id);
}

function noteLines(notes, warnings) {
  const lines = [];
  if (isObject(notes)) {
    if (Array.isArray(notes.neverRead)) {
      for (const id of notes.neverRead) {
        lines.push(`${subscriptionAbbr(id)} has a price and no usage reading yet: it is not in Paid.`);
      }
    }
    if (Array.isArray(notes.withoutPrice)) {
      for (const id of notes.withoutPrice) {
        lines.push(`No price for ${subscriptionAbbr(id)}: it is not in the money.`);
      }
    }
    if (Array.isArray(notes.unpricedModels)) {
      for (const item of notes.unpricedModels) {
        if (
          !isObject(item) ||
          typeof item.model !== "string" ||
          item.model === "" ||
          typeof item.tokens !== "number" ||
          !Number.isSafeInteger(item.tokens) ||
          item.tokens < 0
        ) {
          throw new Error(`invalid unpricedModels entry ${JSON.stringify(item)}`);
        }
        const unit = item.tokens === 1 ? "token" : "tokens";
        lines.push(`No API price for ${item.model} (${tokens(item.tokens)} ${unit}): not in API value.`);
      }
    }
  } else if (Array.isArray(notes)) {
    for (const line of notes) {
      if (typeof line !== "string") throw new Error(`invalid note ${JSON.stringify(line)}`);
      if (line !== "") lines.push(line);
    }
  }
  if (Array.isArray(warnings)) {
    for (const warning of warnings) {
      if (typeof warning !== "string") throw new Error(`invalid warning ${JSON.stringify(warning)}`);
      if (warning !== "" && !lines.includes(warning)) lines.push(warning);
    }
  }
  return lines;
}

function renderNotes(token, notes, warnings) {
  if (token !== state.loadToken || !state.active || !state.notesHost) return;
  clear(state.notesHost);
  const lines = noteLines(notes, warnings);
  for (const text of lines) {
    state.notesHost.appendChild(h("p", { class: "stats-note", text }));
  }
}

function makeAmount(defaultCurrency) {
  return function amount(value, options) {
    const opts = isObject(options)
      ? options
      : typeof options === "string"
        ? { reason: options }
        : {};
    const currency = typeof opts.currency === "string" ? opts.currency : defaultCurrency;
    if (value === null || value === undefined) {
      const node = h("span", { text: "—" });
      const reason =
        typeof opts.reason === "string" && opts.reason !== ""
          ? opts.reason
          : typeof currency !== "string" || !/^[A-Z]{3}$/.test(currency)
            ? "no currency set in Settings"
            : "not available";
      node.title = reason;
      return node;
    }
    if (typeof value !== "number" || !Number.isFinite(value) || value < 0) {
      throw new Error(`invalid money amount ${String(value)}`);
    }
    if (opts.bare === true && typeof currency === "string" && /^[A-Z]{3}$/.test(currency)) {
      const full = amountText(value, currency);
      const suffix = ` ${currency}`;
      const text = full.endsWith(suffix) ? full.slice(0, -suffix.length) : full;
      return h("span", { text, title: full });
    }
    return amountNode(value, currency);
  };
}

function makeMoneyBar(currency) {
  return function moneyBar(split, options) {
    if (!isObject(split)) {
      throw new Error("moneyBar needs a Split object");
    }
    const opts = isObject(options) ? options : {};
    for (const name of ["paid", "used", "expired", "open", "notRead", "extra"]) {
      const num = split[name];
      if (typeof num !== "number" || !Number.isFinite(num) || num < 0) {
        throw new Error(`invalid split.${name}: ${JSON.stringify(num)}`);
      }
    }
    const { paid, used, expired, open, notRead, extra } = split;
    const neededScale = paid > 0 && extra > 0 ? 1 + extra / paid : 1;
    let extraScale = neededScale;
    if (opts.extraScale !== undefined) {
      if (
        typeof opts.extraScale !== "number" ||
        !Number.isFinite(opts.extraScale) ||
        opts.extraScale < 1
      ) {
        throw new Error(`invalid extraScale: ${JSON.stringify(opts.extraScale)}`);
      }
      if (neededScale > opts.extraScale + 1e-9) {
        throw new Error(
          `split extra ratio ${neededScale.toFixed(4)} exceeds extraScale ${opts.extraScale}`
        );
      }
      extraScale = opts.extraScale;
    }
    const fmt = (v) => amountTip(v, currency);
    const tipParts = [`Paid ${fmt(paid)}`];
    if (used > 0) tipParts.push(`Used ${fmt(used)}`);
    if (expired > 0) tipParts.push(`Expired ${fmt(expired)}`);
    if (open > 0) tipParts.push(`still open ${fmt(open)}`);
    if (notRead > 0) tipParts.push(`not read ${fmt(notRead)}`);
    if (extra > 0) tipParts.push(`Extra +${fmt(extra)}`);
    const row = h("span", {
      class: `stats-mrow${opts.big ? " stats-mrow-big" : ""}`,
      title: tipParts.join(" · "),
    });
    const hasExtraSpace = extraScale > 1;
    const bar = h("span", { class: "stats-mbar" });
    bar.style.width = hasExtraSpace
      ? `calc((100% - 3px) * ${(1 / extraScale).toFixed(6)})`
      : "100%";
    if (paid > 0) {
      const segs = [
        ["u", used, `Used ${fmt(used)}`],
        ["e", expired, `Expired ${fmt(expired)}`],
        ["o", open, `still open ${fmt(open)}`],
        ["q", notRead, `not read ${fmt(notRead)}`],
      ];
      for (const [cls, val, tip] of segs) {
        if (val <= 0) continue;
        const part = h("i", { class: `stats-mbar-${cls}`, title: tip });
        part.style.width = `${((val / paid) * 100).toFixed(2)}%`;
        bar.appendChild(part);
      }
    }
    row.appendChild(bar);
    if (paid > 0 && extra > 0) {
      const extraEl = h("span", {
        class: "stats-mbar-x",
        title: `Extra +${fmt(extra)}, outside Paid`,
      });
      extraEl.style.width = `calc((100% - 3px) * ${(extra / paid / extraScale).toFixed(6)})`;
      row.appendChild(extraEl);
    }
    return row;
  };
}

// ---------------------------------------------------------------------------
// the commands
// ---------------------------------------------------------------------------

// A command's reply as it comes, asked with the page's query.
async function ask(command, extra) {
  const args = { query: state.query };
  if (isObject(extra)) Object.assign(args, extra);
  const reply = await state.context.invoke(command, args);
  if (!isObject(reply)) throw new Error(`${command} returned an unexpected reply`);
  return reply;
}

// A page command's data; a range with no record is the error EmptyRange.
async function call(command, extra) {
  const reply = await ask(command, extra);
  if (Object.prototype.hasOwnProperty.call(reply, "empty")) {
    const empty = isObject(reply.empty) ? reply.empty : {};
    throw new EmptyRange(empty.recordingSince === undefined ? null : empty.recordingSince);
  }
  if (!Object.prototype.hasOwnProperty.call(reply, "data")) {
    throw new Error(`${command} returned an unexpected reply`);
  }
  return reply.data;
}

function pageCurrency() {
  const settings = isObject(state.snapshot) ? state.snapshot.settings : null;
  return isObject(settings) && typeof settings.currency === "string" ? settings.currency : null;
}

async function loadFrame() {
  try {
    const reply = await state.context.invoke("stats_frame", {});
    if (!isObject(reply)) throw new Error("stats_frame returned an unexpected reply");
    const names = reply.hosts;
    if (!Array.isArray(names) || !names.every((name) => typeof name === "string")) {
      throw new Error("stats_frame returned an unexpected host list");
    }
    const start = reply.historyStart;
    if (
      start !== null &&
      (typeof start !== "string" || start === "" || Number.isNaN(Date.parse(start)))
    ) {
      throw new Error("stats_frame returned an unexpected history start");
    }
    const bytes = reply.historyBytes;
    if (typeof bytes !== "number" || !Number.isSafeInteger(bytes) || bytes < 0) {
      throw new Error("stats_frame returned an unexpected history size");
    }
    state.hosts = names;
    state.historyStart = start;
    state.historyBytes = bytes;
    state.hostError = null;
  } catch (error) {
    state.hosts = null;
    state.historyStart = null;
    state.historyBytes = null;
    state.hostError = errorMessage(error);
  }
}

function showHostError() {
  if (state.hostError === null) return;
  state.errorHost.appendChild(banner("error", "⚠", state.hostError));
}

function showChoiceError() {
  if (state.choiceError === null) return;
  state.errorHost.appendChild(banner("error", "⚠", state.choiceError));
}

async function loadPage() {
  if (!state.active || !state.pageHost) return;
  hideTip();
  const token = ++state.loadToken;
  state.loadSecs = null;
  clear(state.errorHost);
  if (state.notesHost) clear(state.notesHost);
  state.query = buildQuery();
  renderFrame();
  showHostError();
  showChoiceError();

  if (newInstall()) {
    clear(state.pageHost);
    state.pageHost.appendChild(newInstallNote());
    return;
  }

  let module;
  try {
    module = await import(`./statistics/${state.page}.js`);
  } catch (error) {
    if (token !== state.loadToken) return;
    console.warn(`[statistics] cannot load statistics/${state.page}.js`, error);
    clear(state.pageHost);
    state.pageHost.appendChild(
      banner("error", "⚠", `Cannot show ${state.page}: ${errorMessage(error)}`)
    );
    return;
  }
  if (token !== state.loadToken || !state.active) return;
  const currency = pageCurrency();
  const historyStart = typeof state.historyStart === "string" ? state.historyStart : null;
  const env = {
    query: state.query,
    call,
    ask,
    accounts: chosenAccounts(),
    currency,
    historyStart,
    rangeWords: rangeWordsFor(state.range, historyStart),
    notes: (notes, warnings) => renderNotes(token, notes, warnings),
    moneyBar: makeMoneyBar(currency),
    amount: makeAmount(currency),
  };
  // A page draws into its own stage: a page that loses the race to a newer load
  // writes into a stage that is never shown, so it cannot leave half a page.
  const stage = h("div", { class: "stats-page-stage" });
  const startedAt = performance.now();
  try {
    await module.show(stage, env);
  } catch (error) {
    if (token !== state.loadToken || !state.active) return;
    clear(state.pageHost);
    if (state.notesHost) clear(state.notesHost);
    if (error && error.name === "EmptyRange") {
      state.pageHost.appendChild(h("p", { class: "stats-empty", text: errorMessage(error) }));
    } else {
      state.pageHost.appendChild(banner("error", "⚠", errorMessage(error)));
    }
    return;
  }
  if (token !== state.loadToken || !state.active) return;
  state.loadSecs = (performance.now() - startedAt) / 1000;
  renderFrame();
  clear(state.pageHost);
  state.pageHost.appendChild(stage);
}

// ---------------------------------------------------------------------------
// enter, leave, update
// ---------------------------------------------------------------------------

function buildRoot(container) {
  clear(container);
  const root = h("div", { class: "stats" });
  state.head = h("div", { class: "stats-head" });
  state.tabrow = h("div", { class: "stats-tabrow" });
  state.errorHost = h("div", { class: "stats-errors" });
  state.notesHost = h("div", { class: "stats-notes" });
  state.pageHost = h("div", { class: "stats-page" });
  root.appendChild(state.head);
  root.appendChild(state.tabrow);
  root.appendChild(state.errorHost);
  root.appendChild(state.notesHost);
  root.appendChild(state.pageHost);
  container.appendChild(root);
  state.root = root;
}

export async function render(container, context) {
  if (!isObject(context)) throw new Error("the Statistics area needs its context");

  if (state.active && state.container === container) {
    state.context = context;
    const snapshot = isObject(context.snapshot) ? context.snapshot : state.snapshot;
    const nextAccounts = accountsFrom(snapshot);
    const nextKey = nextAccounts.map((view) => view.id).join("\u0000");
    const subPage = pageFromSub(context.sub);
    state.snapshot = snapshot;
    if (nextKey !== state.accountKey) {
      state.accountKey = nextKey;
      state.accounts = nextAccounts;
      state.excluded = reconcileExcluded(state.excluded, state.accounts, true);
      writeExcluded();
      state.query = buildQuery();
      if (subPage !== null) state.page = subPage;
      renderFrame();
      await loadPage();
      return;
    }
    if (subPage !== null && subPage !== state.page) {
      state.page = subPage;
      renderFrame();
      await loadPage();
      return;
    }
    renderFrame();
    return;
  }

  if (state.active) unmount();
  state.active = true;
  state.container = container;
  state.context = context;
  state.snapshot = isObject(context.snapshot) ? context.snapshot : null;
  state.accounts = accountsFrom(state.snapshot);
  state.accountKey = state.accounts.map((view) => view.id).join("\u0000");
  state.excluded = readExcluded(state.accounts);
  writeExcluded();
  state.range = readChoice(RANGE_KEY, RANGES.map((range) => range.id), "weeks5");
  state.host = readChoice(HOST_KEY, (value) => typeof value === "string" && value !== "", "*");
  state.page = pageFromSub(context.sub) || readChoice(TAB_KEY, PAGE_IDS, "overview");
  state.query = buildQuery();
  state.historyStart = null;
  state.historyBytes = null;
  state.hostError = null;
  state.loadToken += 1;

  buildRoot(container);
  await loadFrame();
  if (!state.active) return;
  if (state.hosts && state.host !== "*" && !state.hosts.includes(state.host)) {
    console.warn(`[statistics] dropped the kept host ${JSON.stringify(state.host)}: it is not in the history`);
    state.host = "*";
    writeChoice(HOST_KEY, "*");
  }
  state.query = buildQuery();
  renderFrame();
  await loadPage();
}

// While the area shows the new-install note, every snapshot asks the frame
// again: the first reading or the first saved account ends the note without
// leaving the area. One question at a time.
async function refreshNewInstall() {
  if (state.frameAsked || !newInstall()) return;
  state.frameAsked = true;
  const token = state.loadToken;
  try {
    await loadFrame();
  } finally {
    state.frameAsked = false;
  }
  if (!state.active || token !== state.loadToken) return;
  renderFrame();
  if (!newInstall()) await loadPage();
}

export function update(snapshot) {
  if (!state.active || !isObject(snapshot)) return;
  state.snapshot = snapshot;
  const nextAccounts = accountsFrom(snapshot);
  const nextKey = nextAccounts.map((view) => view.id).join("\u0000");
  if (nextKey !== state.accountKey) {
    state.accountKey = nextKey;
    state.accounts = nextAccounts;
    state.excluded = reconcileExcluded(state.excluded, state.accounts, true);
    writeExcluded();
    state.query = buildQuery();
    renderFrame();
    void loadPage();
  } else {
    state.accounts = nextAccounts;
    renderFrame();
  }
  void refreshNewInstall();
}

export function unmount() {
  state.active = false;
  state.loadToken += 1;
  state.container = null;
  state.context = null;
  state.snapshot = null;
  state.root = null;
  state.head = null;
  state.tabrow = null;
  state.errorHost = null;
  state.notesHost = null;
  state.pageHost = null;
  state.accounts = [];
  state.hosts = null;
  state.historyStart = null;
  state.historyBytes = null;
  state.loadSecs = null;
  state.hostError = null;
  state.choiceError = null;
  state.excluded = new Set();
  state.query = null;
  state.accountKey = "";
  hideTip();
}
