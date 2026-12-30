// seatswap pop-up panel.
// Plain ES2020, no build step. Talks to the tray app through the Tauri 2 global API;
// without it, runs on a built-in fixture snapshot so the page can be checked in a browser.

import {
  HAS_TAURI,
  LEVEL_COLORS,
  TRAY_GREY,
  applyTheme,
  banner,
  clamp,
  clear,
  contrastText,
  durationText,
  errorMessage,
  followTheme,
  h,
  isColor,
  isActiveView,
  isObject,
  invoke,
  limitLevel,
  listen,
  loginDaysLeft,
  mixHex,
  money,
  plural,
  rgba,
  shortPercent,
  switchControl,
  textInput,
} from "./common.js";
import { currentFixture, ensureFixture } from "./fixture.js";

const DEFAULT_PROVIDER_ORDER = ["claude", "google", "codex", "ollama"];

const PROVIDER_META = {
  claude: { name: "Claude", canAdd: true },
  google: { name: "Gemini", canAdd: false },
  codex: { name: "Codex", canAdd: true },
  ollama: { name: "Ollama", canAdd: false },
};

const PROVIDER_DEFAULTS = {
  google: { abbr: "GO", label: "Google", color: "#0d9488" },
  codex: { abbr: "OA", label: "OpenAI", color: "#db2777" },
  ollama: { abbr: "OL", label: "Ollama", color: "#ea580c" },
};

const state = {
  snapshot: null,
  view: "main",
  // The card the keyboard cursor (↑/↓, Enter) is on (`claude:<id>` or
  // `codex:<org>:<acc>`); null = no cursor shown. Cleared every time the
  // pop-up opens, so it never outlives one use.
  cursorKey: null,
  // Collapsed provider groups (`"claude"`, `"google"`, `"codex"`, `"ollama"`).
  collapsedGroups: new Set(),
  // Inline `codex login` instructions banner inside the Codex group.
  codexAddOpen: false,
  // The account a switch waits for the person to confirm; only a switch with
  // sessions on a model that loses its thinking asks (spec §2.12).
  confirmSwitchId: null,
  pendingKey: null,
  pendingLabel: "",
  unknownKey: null,
  unknownLabel: "",
  refreshing: false,
  // A snapshot came while the pop-up was hidden and is not drawn yet.
  undrawn: false,
  // The note a Codex switch left ("Codex now uses O2..."), shown inside the
  // Codex group for ten seconds (R8); the timer clears it.
  codexNote: null,
  codexNoteTimer: null,
  // The `org:acc` of the login whose switch is running: every Codex card waits,
  // and that card says "switching…" until the worker answers.
  codexPending: null,
  // The worker's error answer, shown in the Codex group until the next click.
  codexSwitchError: null,
  // Connect on the Gemini card is running, and the worker's refusal, shown in
  // the card until the next click (spec §7.9).
  agyPending: false,
  agyConnectError: null,
  lastPercents: new Map(),
  // Per-group last card order (for FLIP reorder animation inside Claude & Codex).
  lastGroupOrder: new Map(),
  // Incremental rendering keys and reusable group/card nodes so background
  // updates (sessions busy count, poll age, another account's usage) never tear
  // down unchanged cards, SVG gauges or hover states.
  sectionKeys: {
    banners: null,
    burnHeader: null,
    burnSessions: null,
    footer: null,
  },
  groupNodes: new Map(),
  cardKeys: new Map(),
  cardNodes: new Map(),
  // Cached Rust-formatted time texts (`${style}|${iso}` -> text) so newly built
  // time nodes render populated immediately instead of flashing blank while
  // `time_texts` is in flight.
  timeCache: new Map(),
  timeRequestToken: 0,
  lastFittedHeight: null,
  viewToken: 0,
  errors: {
    banner: null,
    burn: null,
    accounts: {},
    add: null,
  },
};

// The line a card shows when the reply carried no usage limits at all.
const NO_LIMITS_TEXT = "No usage limits in the reply.";

// The quiet line of a provider that is installed but not running (R6): no
// error colour and no error banner.
const NOT_RUNNING_TEXT = "Ollama is not running.";

function fmtPercent(value) {
  return `${shortPercent(value)} %`;
}

function prefersReducedMotion() {
  return Boolean(
    typeof window !== "undefined" &&
      window.matchMedia &&
      window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

function currentThemeSetting() {
  if (state.snapshot && isObject(state.snapshot.settings) && state.snapshot.settings.theme) {
    return state.snapshot.settings.theme;
  }
  return "system";
}

function button(label, variant, onclick, props) {
  const extra = props || {};
  const className = ["btn", variant || "", extra.class || ""].filter(Boolean).join(" ");
  const merged = Object.assign({ type: "button" }, extra, {
    class: className,
    onclick,
  });
  return h("button", merged, label);
}

// ---------------------------------------------------------------------------
// snapshot field readers (the shape is docs/implementation.md, serde camelCase)
// ---------------------------------------------------------------------------

function allViews() {
  if (!state.snapshot || !Array.isArray(state.snapshot.views)) return [];
  return state.snapshot.views;
}

function viewIsActive(view) {
  return isActiveView(view, state.snapshot);
}

// Every Claude account, the active one too, stands by its weekly reset: the one
// whose week expires next on top. An account without a weekly reset follows
// them, and equal resets keep the list order.
function orderedViews(views) {
  const resetMs = (view) => {
    const week = findLimit(view, "weekly_all");
    const ms = week && week.resetsAt ? Date.parse(week.resetsAt) : NaN;
    return Number.isFinite(ms) ? ms : Infinity;
  };
  return (Array.isArray(views) ? views.slice() : []).sort((a, b) =>
    resetMs(a) === resetMs(b) ? 0 : resetMs(a) < resetMs(b) ? -1 : 1
  );
}

function findView(id) {
  if (!id) return null;
  return allViews().find((view) => view.id === id) || null;
}

function providerViews() {
  if (!state.snapshot || !Array.isArray(state.snapshot.providers)) return [];
  return state.snapshot.providers.filter(isObject);
}

function findProviderView(provider) {
  return providerViews().find((view) => view.provider === provider) || null;
}

// The saved Codex logins (R8), one entry per login as the provider thread sends
// them, the live one first. Empty while the Codex card is off.
function codexLogins() {
  if (!state.snapshot || !Array.isArray(state.snapshot.codexLogins)) return [];
  return state.snapshot.codexLogins.filter(isObject);
}

// The key a saved Codex login is known by while its switch runs, or null when
// the snapshot's account is not a full `{acc, org}`.
function codexAccountKey(account) {
  if (!isObject(account)) return null;
  if (typeof account.acc !== "string" || account.acc === "") return null;
  if (typeof account.org !== "string" || account.org === "") return null;
  return `${account.org}:${account.acc}`;
}

function accountLimits(view) {
  if (!view || !isObject(view.usage) || !Array.isArray(view.usage.limits)) return [];
  return view.usage.limits;
}

function limitKindName(limit) {
  if (!isObject(limit)) return "";
  const kind = limit.kind;
  if (typeof kind === "string") return kind;
  // serde serializes LimitKind::Other("daily_tokens") as {"other":"daily_tokens"}.
  if (isObject(kind) && typeof kind.other === "string") return kind.other;
  return "";
}

// The model group a limit counts, or "" for a limit of every model.
function limitModel(limit) {
  return typeof limit.model === "string" ? limit.model : "";
}

// The limit of `kind` that counts every model: the account's own session or
// week, never a limit of one model group.
function findLimit(view, kind) {
  return (
    accountLimits(view).find(
      (limit) => limitKindName(limit) === kind && limitModel(limit) === ""
    ) || null
  );
}

function findScopedLimit(view, kind, model) {
  return (
    accountLimits(view).find(
      (limit) => limitKindName(limit) === kind && limitModel(limit) === model
    ) || null
  );
}

// The limits of one model group, in the reply's order: every per-model week
// and every 5 h session of one model group (Google's Gemini and Claude/GPT, a
// Codex model's own 5 h).
function scopedLimits(view) {
  return accountLimits(view).filter((limit) => {
    const kind = limitKindName(limit);
    return kind === "weekly_scoped" || (kind === "session" && limitModel(limit) !== "");
  });
}

// Every limit that is neither a session nor a week nor Ollama's monthly_credits:
// its own kind name, and the model's name before it when the reply names one.
function otherLimits(view) {
  const known = new Set(["session", "weekly_all", "weekly_scoped", "monthly_credits"]);
  return accountLimits(view)
    .map((limit) => {
      const kind = limitKindName(limit);
      if (!kind || known.has(kind)) return null;
      const name =
        typeof limit.model === "string" && limit.model !== ""
          ? `${limit.model} · ${kind}`
          : kind;
      return { name, limit };
    })
    .filter(Boolean);
}

// The outer (main) and inner (5h) limits a card's circular `.gauge` renders:
// - Claude, Codex, legacy Ollama: outer = weekly_all, inner = session
// - Gemini: outer = weekly_scoped "Gemini" (or first weekly_scoped), inner = session "Gemini"
// - Ollama monthly-credit plans: outer = monthly_credits, inner = null
function cardGaugeLimits(provider, view) {
  if (provider === "google") {
    const outer =
      findScopedLimit(view, "weekly_scoped", "Gemini") ||
      findLimit(view, "weekly_all") ||
      scopedLimits(view).find((limit) => limitKindName(limit) === "weekly_scoped") ||
      null;
    const inner = findScopedLimit(view, "session", "Gemini");
    return { outer, inner };
  }
  if (provider === "ollama") {
    const monthly = findLimit(view, "monthly_credits");
    if (monthly) return { outer: monthly, inner: null };
    return {
      outer: findLimit(view, "weekly_all"),
      inner: findLimit(view, "session"),
    };
  }
  return {
    outer: findLimit(view, "weekly_all"),
    inner: findLimit(view, "session"),
  };
}

function viewPollFailed(view) {
  if (!isObject(view)) return false;
  return Boolean(
    view.error ||
      view.lastError ||
      view.notRunning === true ||
      view.state === "error" ||
      view.state === "expired"
  );
}

// Whether a view's usage age is shown: older than two minutes or after a failed poll.
function usageAgeShown(view) {
  if (!view || !(view.usage || view.credits) || !view.fetchedAt) return false;
  const time = Date.parse(view.fetchedAt);
  if (!Number.isFinite(time)) return false;
  return viewPollFailed(view) || Date.now() - time >= 120000;
}

// The age of an account's usage or a provider's last reading.
function usageAge(view) {
  if (!usageAgeShown(view)) return null;
  return h("span", {}, ["usage ", timeNode(view.fetchedAt, "age")]);
}

function accountLabel(view) {
  if (!view) return "?";
  return view.abbr || view.label || "?";
}

// The one account chip of the pop-up: the account cards' `badge`, coloured in
// the account's colour. The cards put it on their edit button; the auto-burn
// line puts the same element and class on a span.
function styleChip(node, abbr, color) {
  const accent = isColor(color) ? color : TRAY_GREY;
  node.textContent = abbr;
  node.style.background = accent;
  node.style.color = contrastText(accent);
  return node;
}

// The one header of every account card: the chip in its colour, the label,
// time-left and hover edit pencil between, and the status on the right.
function renderCardTop({ chip, label, extra = [], status = [] }) {
  const text = label || "?";
  const parts = [
    chip,
    h("span", { class: "card-label", text, title: text }),
    ...extra,
  ];
  if (status.length > 0) parts.push(h("div", { class: "card-status" }, status));
  return h("div", { class: "card-top" }, parts);
}

// Resolve the Settings target for a card's badge & edit pencil. `window.rs`'s
// `parse_target` accepts only `[a-z0-9-]+` after `settings/accounts?`, so a
// subscription whose `acc` is an email (Google) opens `settings/accounts`
// cleanly instead of failing target validation; a provider without a stored
// subscription yet opens `settings/providers`.
function editTargetForAccount(account) {
  if (typeof account === "string" && account !== "") {
    return /^[a-z0-9-]+$/.test(account) ? `settings/accounts?${account}` : "settings/accounts";
  }
  if (isObject(account) && typeof account.acc === "string" && account.acc !== "") {
    return /^[a-z0-9-]+$/.test(account.acc)
      ? `settings/accounts?${account.acc}`
      : "settings/accounts";
  }
  return "settings/providers";
}

function ollamaHost() {
  const raw =
    state.snapshot &&
    isObject(state.snapshot.settings) &&
    typeof state.snapshot.settings.ollamaUrl === "string"
      ? state.snapshot.settings.ollamaUrl.trim()
      : "";
  if (!raw) return null;
  try {
    return new URL(raw).host || raw;
  } catch {
    return raw;
  }
}

function loginWarningText(warning) {
  if (!isObject(warning)) return "";
  const account = findView(warning.id);
  const name = account ? account.label : "An account";
  if (warning.kind === "soon") {
    const days = warning.daysLeft;
    if (!Number.isInteger(days) || days < 0) {
      throw new Error(`a login warning's daysLeft is not a day count: ${JSON.stringify(days)}`);
    }
    return `${name} — login ends in ${durationText(days * 86400)}`;
  }
  if (warning.kind === "tomorrow") return `${name} — login ends tomorrow`;
  if (warning.kind === "ended") return `${name} — login ended, log in again`;
  return "";
}

// ---------------------------------------------------------------------------
// provider group ordering & visibility (matches settings.trayGauges)
// ---------------------------------------------------------------------------

function configuredProviderOrder() {
  const settings = state.snapshot && isObject(state.snapshot.settings)
    ? state.snapshot.settings
    : null;
  const gauges = settings && Array.isArray(settings.trayGauges) ? settings.trayGauges : null;
  if (!gauges || gauges.length === 0) return DEFAULT_PROVIDER_ORDER.slice();
  const seen = new Set();
  const order = [];
  for (const entry of gauges) {
    if (!isObject(entry)) continue;
    const provider = entry.provider;
    if (PROVIDER_META[provider] && !seen.has(provider)) {
      seen.add(provider);
      order.push(provider);
    }
  }
  for (const provider of DEFAULT_PROVIDER_ORDER) {
    if (!seen.has(provider)) order.push(provider);
  }
  return order;
}

function claudeEnabledInTray(settings) {
  if (!settings || !Array.isArray(settings.trayGauges)) return true;
  const entry = settings.trayGauges.find((item) => isObject(item) && item.provider === "claude");
  return entry ? entry.enabled === true : true;
}

function visibleProviders() {
  if (!state.snapshot) return [];
  const settings = isObject(state.snapshot.settings) ? state.snapshot.settings : null;
  const google =
    (settings ? settings.googleCard === true : true) && findProviderView("google") !== null;
  const codex =
    (settings ? settings.codexCard === true : true) &&
    (codexLogins().length > 0 || findProviderView("codex") !== null);
  const ollama =
    (settings ? settings.ollamaCard === true : true) && findProviderView("ollama") !== null;
  const claude =
    allViews().length > 0 ||
    (claudeEnabledInTray(settings) && !state.snapshot.claudeNotSetUp) ||
    (!google && !codex && !ollama);
  const visible = { claude, google, codex, ollama };
  return configuredProviderOrder().filter((provider) => visible[provider]);
}

// ---------------------------------------------------------------------------
// rendering: main view
// ---------------------------------------------------------------------------

function bannersKey() {
  const snapshot = state.snapshot;
  if (!snapshot) return JSON.stringify({ error: state.errors.banner || null });
  const sessions = snapshot.sessions;
  const confirm =
    state.confirmSwitchId && sessions && Number(sessions.tied) > 0 && findView(state.confirmSwitchId)
      ? {
          id: state.confirmSwitchId,
          running: sessions.running,
          busy: sessions.busy,
          tied: sessions.tied,
        }
      : null;
  const warnings = Array.isArray(snapshot.warnings)
    ? snapshot.warnings.map((warning) => {
        const account = isObject(warning) ? findView(warning.id) : null;
        return [warning, account ? account.label : null];
      })
    : [];
  return JSON.stringify({
    bannerError: state.errors.banner || null,
    error: snapshot.error || null,
    secretsWarning: snapshot.secretsWarning || null,
    claudeNotSetUp: Boolean(snapshot.claudeNotSetUp),
    pending: snapshot.pending || null,
    unknownLive:
      !snapshot.pending && snapshot.live && snapshot.live.kind === "unknown"
        ? snapshot.live
        : null,
    suggestion:
      isObject(snapshot.burn) && isObject(snapshot.burn.suggestion)
        ? snapshot.burn.suggestion
        : null,
    confirm,
    warnings,
  });
}

function burnHeaderKey() {
  const burn = state.snapshot && isObject(state.snapshot.burn) ? state.snapshot.burn : null;
  if (!burn) return null;
  const pausedAt =
    typeof burn.pausedUntil === "string" ? Date.parse(burn.pausedUntil) : NaN;
  const chips = [];
  if (Array.isArray(burn.line)) {
    for (const part of burn.line) {
      if (isObject(part) && typeof part.account === "string" && part.account !== "") {
        const view = findView(part.account);
        chips.push(view ? [view.id, view.abbr, view.label, view.color] : [part.account, null]);
      }
    }
  }
  const waitingTargetView =
    isObject(burn.waiting) && typeof burn.waiting.to === "string"
      ? findView(burn.waiting.to)
      : null;
  return JSON.stringify({
    on: burn.on,
    pausedUntil: burn.pausedUntil ?? null,
    pausedActive: Number.isFinite(pausedAt) && pausedAt > Date.now(),
    line: burn.line ?? null,
    waiting: burn.waiting ?? null,
    waitingTarget: waitingTargetView
      ? [waitingTargetView.id, waitingTargetView.abbr, waitingTargetView.label]
      : null,
    chips,
    error: state.errors.burn || null,
  });
}

function burnSessionsKey() {
  const snapshot = state.snapshot;
  const burn = snapshot && isObject(snapshot.burn) ? snapshot.burn : null;
  return JSON.stringify({
    sessions: snapshot ? snapshot.sessions ?? null : null,
    hasPlan: Boolean(burn && burn.measured != null),
  });
}

function cardTagData(view) {
  const burn = state.snapshot && isObject(state.snapshot.burn) ? state.snapshot.burn : null;
  if (!burn || burn.on !== true || viewIsActive(view) || view.loginState === "loggedOut") {
    return null;
  }
  if (isObject(burn.waiting) && burn.waiting.to === view.id) {
    return { kind: "waiting", latest: burn.waiting.latest ?? null };
  }
  const planned = isObject(burn.planned) ? burn.planned[view.id] : null;
  if (typeof planned === "string") return { kind: "next", at: planned };
  return null;
}

function viewForKey(view) {
  if (!isObject(view) || usageAgeShown(view)) return view;
  const copy = Object.assign({}, view);
  copy.fetchedAt = null;
  return copy;
}

function claudeCardKey(view) {
  return JSON.stringify({
    view: viewForKey(view),
    active: viewIsActive(view),
    ageShown: usageAgeShown(view),
    daysLeft: loginDaysLeft(view),
    error: state.errors.accounts[view.id] || null,
  });
}

function codexLoginCardKey(login, liveError) {
  const key = codexAccountKey(login.account);
  return JSON.stringify({
    login: viewForKey(login),
    ageShown: usageAgeShown(login),
    pending: key !== null && state.codexPending === key,
    waiting: Boolean(state.codexPending),
    liveError: liveError || null,
  });
}

function providerCardKey(provider, view) {
  return JSON.stringify({
    provider,
    view: viewForKey(view),
    ageShown: usageAgeShown(view),
    host: provider === "ollama" ? ollamaHost() : null,
    agyPending: provider === "google" ? Boolean(state.agyPending) : false,
    agyConnectError: provider === "google" ? state.agyConnectError || null : null,
  });
}

// Update an existing card's `next · about HH:MM` / `waiting · latest HH:MM`
// pill in place so minute ticks never tear down the card or flash the pill
// blank while `time_texts` is in flight.
function updateCardTag(card, view) {
  const metaRow = card.querySelector(".card-meta-row");
  if (!metaRow) return;
  const existing = metaRow.querySelector(".card-tag");
  const tag = cardTagData(view);
  if (!tag) {
    if (existing) existing.remove();
    return;
  }
  if (tag.kind === "next" && existing && existing.classList.contains("next")) {
    const timeSpan = existing.querySelector("[data-time]");
    if (timeSpan) {
      if (timeSpan.getAttribute("data-time") !== tag.at) {
        timeSpan.setAttribute("data-time", tag.at);
      }
      return;
    }
  }
  if (
    tag.kind === "waiting" &&
    typeof tag.latest === "string" &&
    existing &&
    existing.classList.contains("waiting")
  ) {
    const timeSpan = existing.querySelector("[data-time]");
    if (timeSpan) {
      if (timeSpan.getAttribute("data-time") !== tag.latest) {
        timeSpan.setAttribute("data-time", tag.latest);
      }
      return;
    }
  }
  const nextTag = renderCardTag(view);
  if (existing && nextTag) {
    metaRow.replaceChild(nextTag, existing);
  } else if (nextTag) {
    metaRow.appendChild(nextTag);
  } else if (existing) {
    existing.remove();
  }
}

// Keep previous displayed time text on a rebuilt card for any uncached slot
// until `updateTimes` returns, so newly rolled timestamps never flash blank.
function carryCardTimeTexts(oldCard, newCard) {
  if (!oldCard || !newCard) return;
  const copySlot = (selector) => {
    const oldSpan = oldCard.querySelector(selector);
    const newSpan = newCard.querySelector(selector);
    if (
      oldSpan &&
      newSpan &&
      newSpan.textContent === "" &&
      oldSpan.textContent !== "" &&
      oldSpan.getAttribute("data-time-style") === newSpan.getAttribute("data-time-style")
    ) {
      newSpan.textContent = oldSpan.textContent;
    }
  };
  copySlot(".card-week-left [data-time]");
  copySlot(".card-tag [data-time]");
  copySlot(".card-meta [data-time]");

  const oldRows = new Map();
  for (const row of oldCard.querySelectorAll(".usage-row")) {
    const name = row.querySelector(".usage-name");
    const reset = row.querySelector(".reset-time[data-time]");
    if (name && reset && reset.textContent !== "") {
      oldRows.set(name.textContent, reset.textContent);
    }
  }
  for (const row of newCard.querySelectorAll(".usage-row")) {
    const name = row.querySelector(".usage-name");
    const reset = row.querySelector(".reset-time[data-time]");
    if (name && reset && reset.textContent === "" && oldRows.has(name.textContent)) {
      reset.textContent = oldRows.get(name.textContent);
    }
  }
}

function syncChildren(container, nextNodes) {
  const keep = new Set(nextNodes);
  for (let index = container.children.length - 1; index >= 0; index -= 1) {
    const child = container.children[index];
    if (!keep.has(child)) container.removeChild(child);
  }
  for (let index = 0; index < nextNodes.length; index += 1) {
    const node = nextNodes[index];
    const current = container.children[index] || null;
    if (current !== node) container.insertBefore(node, current);
  }
}

function ensureGroupNode(provider) {
  let entry = state.groupNodes.get(provider);
  if (entry) return entry;

  const meta = PROVIDER_META[provider];
  const countNode = h("span", { class: "group-count" });
  const toggleBtn = h(
    "button",
    {
      type: "button",
      class: "group-toggle",
      "aria-expanded": "true",
    },
    [
      h("span", { class: "group-disc", "aria-hidden": "true" }),
      h("span", { class: "group-name", text: meta.name }),
      countNode,
      h("span", { class: "group-chevron", "aria-hidden": "true", text: "\u25BE" }),
    ]
  );

  const headParts = [toggleBtn];
  if (meta.canAdd) {
    const addBtn = button(
      "+ Add",
      "ghost small group-add",
      (event) => {
        event.stopPropagation();
        if (provider === "claude") {
          setView("add");
        } else if (provider === "codex") {
          const wasCollapsed = state.collapsedGroups.delete("codex");
          state.codexAddOpen = wasCollapsed ? true : !state.codexAddOpen;
          renderMain();
        }
      },
      { title: provider === "claude" ? "Add a Claude account" : "Add a Codex account" }
    );
    headParts.push(addBtn);
  }

  const head = h("div", { class: "group-head" }, headParts);
  head.addEventListener("click", (event) => {
    if (event.target instanceof Element && event.target.closest(".group-add")) return;
    toggleGroup(provider);
  });

  const body = h("div", { class: "group-body", role: "list" });
  const section = h(
    "section",
    {
      class: `group g-${provider}`,
      dataset: { provider },
    },
    [head, body]
  );

  entry = { section, head, toggleBtn, countNode, body };
  state.groupNodes.set(provider, entry);
  return entry;
}

function toggleGroup(provider) {
  const entry = state.groupNodes.get(provider);
  if (!entry) return;
  const collapsed = !state.collapsedGroups.has(provider);
  if (collapsed) state.collapsedGroups.add(provider);
  else state.collapsedGroups.delete(provider);

  entry.section.classList.toggle("collapsed", collapsed);
  entry.toggleBtn.setAttribute("aria-expanded", collapsed ? "false" : "true");
  entry.body.hidden = collapsed;

  // If the keyboard cursor was on a card inside this collapsed group, clear it.
  if (collapsed && state.cursorKey) {
    const focused = entry.body.querySelector(".card.focused");
    if (focused) {
      focused.classList.remove("focused");
      state.cursorKey = null;
    }
  }

  renderFooter();
  fitPanel();
}

function renderMain(options) {
  const deferFit = Boolean(options && options.deferFit);
  const skipTimes = Boolean(options && options.skipTimes);
  applyTheme(currentThemeSetting());
  const groupsRoot = document.getElementById("groups");
  const banners = document.getElementById("banners");
  if (!groupsRoot || !banners) return;

  const views = orderedViews(state.snapshot ? state.snapshot.views : []);
  if (state.confirmSwitchId && !views.some((view) => view.id === state.confirmSwitchId)) {
    state.confirmSwitchId = null;
  }

  const nextBannersKey = bannersKey();
  if (nextBannersKey !== state.sectionKeys.banners) {
    const activeElement = document.activeElement;
    const focusField =
      activeElement && activeElement.dataset && activeElement.dataset.field
        ? activeElement.dataset.field
        : null;
    const focusSelection =
      focusField && activeElement && typeof activeElement.selectionStart === "number"
        ? activeElement.selectionStart
        : null;

    clear(banners);
    renderBanners(banners);
    state.sectionKeys.banners = nextBannersKey;

    if (focusField) {
      const next = document.querySelector(`[data-field="${focusField}"]`);
      if (next && typeof next.focus === "function") {
        next.focus();
        if (focusSelection !== null && typeof next.setSelectionRange === "function") {
          try {
            next.setSelectionRange(focusSelection, focusSelection);
          } catch {
            // not a text field; ignore
          }
        }
      }
    }
  }

  const visible = visibleProviders();
  const nextCardIds = new Set();
  const groupElements = [];

  for (const provider of visible) {
    const entry = ensureGroupNode(provider);
    const collapsed = state.collapsedGroups.has(provider);
    entry.section.classList.toggle("collapsed", collapsed);
    entry.toggleBtn.setAttribute("aria-expanded", collapsed ? "false" : "true");
    entry.body.hidden = collapsed;

    if (provider === "claude") {
      renderClaudeGroup(entry, views, nextCardIds);
    } else if (provider === "google") {
      renderSimpleProviderGroup(entry, "google", findProviderView("google"), nextCardIds);
    } else if (provider === "codex") {
      renderCodexGroup(entry, nextCardIds);
    } else if (provider === "ollama") {
      renderSimpleProviderGroup(entry, "ollama", findProviderView("ollama"), nextCardIds);
    }
    groupElements.push(entry.section);
  }

  syncChildren(groupsRoot, groupElements);

  // Drop cached cards that are no longer rendered.
  for (const id of Array.from(state.cardNodes.keys())) {
    if (!nextCardIds.has(id)) {
      state.cardNodes.delete(id);
      state.cardKeys.delete(id);
    }
  }

  // If Claude is no longer shown, clear burn cache keys so re-showing builds fresh.
  if (!visible.includes("claude")) {
    state.sectionKeys.burnHeader = null;
    state.sectionKeys.burnSessions = null;
    state.errors.burn = null;
  }

  // Validate cursorKey against currently visible navigable cards.
  if (state.cursorKey) {
    const items = navigableItems();
    if (!items.some((item) => item.key === state.cursorKey)) {
      state.cursorKey = null;
    }
    syncFocusedCardClass();
  }

  renderFooter();
  if (!skipTimes) updateAge();
  if (!deferFit) fitPanel();
}

function renderClaudeGroup(entry, views, nextCardIds) {
  entry.countNode.textContent = plural(views.length, "account", "accounts");

  const previousPositions = captureGroupCardPositions(entry.body);
  const nextChildren = [];

  // Auto-burn strip sits at the top of Claude's `.group-body`.
  let strip = entry.body.querySelector("#burn-strip");
  if (state.snapshot && isObject(state.snapshot.burn)) {
    const nextBurnHeader = burnHeaderKey();
    const nextBurnSessions = burnSessionsKey();
    if (!strip || nextBurnHeader !== state.sectionKeys.burnHeader) {
      strip = renderBurnStrip();
      state.sectionKeys.burnHeader = nextBurnHeader;
      state.sectionKeys.burnSessions = nextBurnSessions;
    } else if (nextBurnSessions !== state.sectionKeys.burnSessions) {
      const oldSessions = strip.querySelector(".burn-sessions");
      if (state.snapshot.sessions != null) {
        const nextSessions = sessionsLineNode(state.snapshot.sessions, "burn-sessions");
        if (oldSessions) {
          strip.replaceChild(nextSessions, oldSessions);
        } else {
          const firstError = strip.querySelector(".burn-error");
          if (firstError) strip.insertBefore(nextSessions, firstError);
          else strip.appendChild(nextSessions);
        }
      } else if (oldSessions) {
        oldSessions.remove();
      }
      state.sectionKeys.burnSessions = nextBurnSessions;
    }
    if (strip) nextChildren.push(strip);
  } else {
    state.errors.burn = null;
    state.sectionKeys.burnHeader = null;
    state.sectionKeys.burnSessions = null;
  }

  const nextOrder = [];
  if (views.length > 0) {
    views.forEach((view, index) => {
      const cardId = `claude:${view.id}`;
      nextCardIds.add(cardId);
      nextOrder.push(cardId);
      const key = claudeCardKey(view);
      let node = state.cardNodes.get(cardId);
      if (node && state.cardKeys.get(cardId) === key) {
        node.dataset.index = String(index);
        node.classList.toggle("focused", cardId === state.cursorKey);
        updateCardTag(node, view);
      } else {
        const nextNode = renderClaudeCard(view, index, cardId);
        carryCardTimeTexts(node, nextNode);
        node = nextNode;
        state.cardNodes.set(cardId, node);
        state.cardKeys.set(cardId, key);
      }
      nextChildren.push(node);
    });
  } else {
    nextChildren.push(
      h("div", {
        class: "group-empty",
        text: "No saved Claude accounts yet. Use + Add above to add one.",
      })
    );
  }

  syncChildren(entry.body, nextChildren);
  animateGroupReorder("claude", entry.body, nextOrder, previousPositions);
}

function renderCodexGroup(entry, nextCardIds) {
  const logins = codexLogins();
  const codexView = findProviderView("codex");
  const count = logins.length > 0 ? logins.length : codexView ? 1 : 0;
  entry.countNode.textContent = plural(count, "account", "accounts");

  const previousPositions = captureGroupCardPositions(entry.body);
  const nextChildren = [];
  const nextOrder = [];

  if (state.codexAddOpen) {
    nextChildren.push(
      banner(
        "info",
        "ℹ",
        [
          "To add another Codex account, run ",
          h("code", { text: "codex login" }),
          " in a terminal while seatswap is running. seatswap saves the new login automatically.",
        ],
        [
          h("div", { class: "banner-actions" }, [
            button("Close", "ghost small", () => {
              state.codexAddOpen = false;
              renderMain();
            }),
          ]),
        ]
      )
    );
  }

  if (logins.length > 0) {
    const live = logins.find((login) => login.live === true) || null;
    const liveMessage =
      live && typeof live.message === "string" && live.message !== "" ? live.message : null;
    const cardError =
      codexView &&
      typeof codexView.error === "string" &&
      codexView.error !== "" &&
      codexView.error !== liveMessage
        ? codexView.error
        : null;

    for (const login of logins) {
      const accountKey = codexAccountKey(login.account);
      const cardId = accountKey ? `codex:${accountKey}` : `codex:anon:${login.abbr || "?"}`;
      nextCardIds.add(cardId);
      nextOrder.push(cardId);
      const liveError = login.live === true ? cardError : null;
      const key = codexLoginCardKey(login, liveError);
      let node = state.cardNodes.get(cardId);
      if (node && state.cardKeys.get(cardId) === key) {
        node.classList.toggle("focused", cardId === state.cursorKey);
      } else {
        const nextNode = renderCodexLoginCard(login, cardId, liveError);
        carryCardTimeTexts(node, nextNode);
        node = nextNode;
        state.cardNodes.set(cardId, node);
        state.cardKeys.set(cardId, key);
      }
      nextChildren.push(node);
    }

    if (!live && cardError) {
      nextChildren.push(
        h("div", { class: "card-note error", text: cardError, title: cardError })
      );
    }
    if (codexView && Array.isArray(codexView.notes)) {
      for (const text of codexView.notes) {
        nextChildren.push(h("div", { class: "card-note", text, title: text }));
      }
    }
  } else if (codexView) {
    const cardId = "codex:fallback";
    nextCardIds.add(cardId);
    nextOrder.push(cardId);
    const key = providerCardKey("codex", codexView);
    let node = state.cardNodes.get(cardId);
    if (!node || state.cardKeys.get(cardId) !== key) {
      const nextNode = renderProviderViewCard("codex", codexView, cardId);
      carryCardTimeTexts(node, nextNode);
      node = nextNode;
      state.cardNodes.set(cardId, node);
      state.cardKeys.set(cardId, key);
    }
    nextChildren.push(node);
  }

  if (state.codexNote) {
    nextChildren.push(h("div", { class: "codex-note", text: state.codexNote }));
  }
  if (state.codexSwitchError) {
    nextChildren.push(
      h("div", {
        class: "card-note error",
        text: state.codexSwitchError,
        title: state.codexSwitchError,
      })
    );
  }

  syncChildren(entry.body, nextChildren);
  animateGroupReorder("codex", entry.body, nextOrder, previousPositions);
}

function renderSimpleProviderGroup(entry, provider, view, nextCardIds) {
  entry.countNode.textContent = plural(view ? 1 : 0, "account", "accounts");
  const nextChildren = [];
  if (view) {
    const cardId = `provider:${provider}`;
    nextCardIds.add(cardId);
    const key = providerCardKey(provider, view);
    let node = state.cardNodes.get(cardId);
    if (!node || state.cardKeys.get(cardId) !== key) {
      const nextNode = renderProviderViewCard(provider, view, cardId);
      carryCardTimeTexts(node, nextNode);
      node = nextNode;
      state.cardNodes.set(cardId, node);
      state.cardKeys.set(cardId, key);
    }
    nextChildren.push(node);
  }
  syncChildren(entry.body, nextChildren);
}

// A page link: the pop-up's text-link style, carrying the target it opens so
// the page's own DOM says where it goes (spec §3.5, item 19).
function linkButton(text, target, className) {
  const node = h("button", {
    type: "button",
    class: className ? `link ${className}` : "link",
    text,
    dataset: { openTarget: target },
  });
  node.addEventListener("click", (event) => {
    event.preventDefault();
    openWindowTarget(target);
  });
  return node;
}

// The target of the waiting link: that session's `sessions?<id>`, or Sessions
// itself when the pop-up has no session id for it. The window checks the id
// (`parse_target`) and a refused one shows as the banner's error.
function waitingTarget(sessions) {
  const first = Array.isArray(sessions.waiting) ? sessions.waiting[0] : null;
  const id = isObject(first) ? first.session : null;
  return typeof id === "string" && id !== "" ? `sessions?${id}` : "sessions";
}

// The running sessions and the number that wait for you (spec §4.1). The strip
// carries the same line while Claude's group is visible & expanded with
// auto-burn; the footer keeps it otherwise.
function sessionsLineNode(sessions, className) {
  if (sessions.unavailable != null) {
    return h("span", { class: className, text: String(sessions.unavailable) });
  }
  const waiting = Array.isArray(sessions.waiting) ? sessions.waiting.length : 0;
  const line = h("span", { class: className }, [
    linkButton(`${sessions.running} sessions`, "sessions"),
    ` · ${sessions.busy} busy`,
  ]);
  if (waiting > 0) {
    line.appendChild(document.createTextNode(" · "));
    line.appendChild(
      linkButton(`${waiting} waiting for you`, waitingTarget(sessions), "footer-waiting")
    );
  }
  const burn = state.snapshot ? state.snapshot.burn : null;
  if (isObject(burn) && burn.measured != null) {
    line.appendChild(document.createTextNode(" · "));
    line.appendChild(linkButton("see the plan", "settings/auto-burn"));
  }
  return line;
}

// The footer line beside "Statistics ↗": the running sessions (whenever the
// burn strip is absent or Claude's group is collapsed/hidden), and a warning
// mark whose tooltip is the sessions thread's warning (spec §1.6).
function renderFooter() {
  const footer = document.querySelector(".footer");
  if (!footer) return;
  const snapshot = state.snapshot;
  const claudeVisible = visibleProviders().includes("claude");
  const burnShown = Boolean(
    snapshot &&
      isObject(snapshot.burn) &&
      claudeVisible &&
      !state.collapsedGroups.has("claude")
  );
  const sessions = snapshot ? snapshot.sessions ?? null : null;
  const hasPlan = Boolean(snapshot && isObject(snapshot.burn) && snapshot.burn.measured != null);
  const nextKey = JSON.stringify({ burnShown, sessions, hasPlan });
  if (nextKey === state.sectionKeys.footer) return;
  state.sectionKeys.footer = nextKey;

  for (const old of footer.querySelectorAll(".footer-sessions, .footer-warning")) {
    old.remove();
  }
  if (sessions == null) return;
  const statistics = footer.querySelector(".footer-statistics");
  const insert = (node) => {
    if (statistics) footer.insertBefore(node, statistics);
    else footer.appendChild(node);
  };
  if (!burnShown) {
    insert(sessionsLineNode(sessions, "footer-sessions"));
  }
  if (sessions.warning != null) {
    insert(
      h("span", {
        class: "footer-warning",
        title: String(sessions.warning),
        text: "⚠",
      })
    );
  }
}

// The auto-burn line as `burn_text::line` sends it: texts and account parts.
// Every account part is the pop-up's chip, coloured from the snapshot's view
// of that id; a part that is neither is an error, never a guessed word.
function burnLineNode(parts, errors) {
  const line = h("p", { class: "burn-line" });
  if (!Array.isArray(parts)) {
    errors.push("The auto-burn line is not a list of parts.");
    return line;
  }
  for (const part of parts) {
    if (isObject(part) && typeof part.text === "string") {
      line.appendChild(document.createTextNode(part.text));
      continue;
    }
    if (isObject(part) && typeof part.account === "string" && part.account !== "") {
      if (typeof part.abbr !== "string" || part.abbr === "") {
        errors.push("The auto-burn line names an account without an abbreviation.");
        continue;
      }
      const view = findView(part.account);
      if (!view) {
        errors.push("The auto-burn line names an account that is not in the list.");
        line.appendChild(document.createTextNode(part.abbr));
        continue;
      }
      line.appendChild(
        styleChip(
          h("span", { class: "badge", title: view.label || part.abbr }),
          part.abbr,
          view.color
        )
      );
      continue;
    }
    errors.push("The auto-burn line has a part that is neither a text nor an account.");
  }
  return line;
}

// The strip above the Claude cards: the auto-burn switch, Pause/Resume, the
// plan's line, a waiting switch and the running sessions (spec §2.4, §2.12).
function renderBurnStrip() {
  const burn = state.snapshot.burn;
  const strip = h("div", {
    class: "burn-strip",
    id: "burn-strip",
    role: "group",
    "aria-label": "Auto-burn",
  });
  const errors = [];

  if (typeof burn.on !== "boolean") {
    errors.push("The auto-burn state is missing.");
  }
  const on = burn.on === true;
  const row = h("div", { class: "burn-row" }, [
    h("b", { class: "burn-title", text: "Auto-burn" }),
    typeof burn.on === "boolean"
      ? switchControl(on, "Auto-burn", setAutoBurn, { popup: true }).button
      : null,
    h("span", { class: "burn-state", text: on ? "On" : "Off" }),
    h("span", { class: "burn-spacer" }),
  ]);

  let pausedAt = NaN;
  if (burn.pausedUntil != null) {
    if (typeof burn.pausedUntil === "string") {
      pausedAt = Date.parse(burn.pausedUntil);
    }
    if (!Number.isFinite(pausedAt)) {
      errors.push("The auto-burn pause time is not a time.");
      pausedAt = NaN;
    }
  }
  if (pausedAt > Date.now()) {
    const paused = h("span", { class: "burn-paused" }, [
      "Auto-burn paused until ",
      timeNode(burn.pausedUntil, "clock"),
      " · ",
    ]);
    paused.appendChild(button("Resume", "ghost small", () => pauseBurn(null)));
    row.appendChild(paused);
  } else {
    row.appendChild(button("Pause 4h", "ghost small", () => pauseBurn(4)));
  }
  strip.appendChild(row);

  if (burn.line != null) {
    strip.appendChild(burnLineNode(burn.line, errors));
  }

  if (burn.waiting != null) {
    const waiting = isObject(burn.waiting) ? burn.waiting : null;
    const target = waiting ? findView(waiting.to) : null;
    const tiedBusy = waiting ? Number(waiting.tiedBusy) : NaN;
    if (!waiting) {
      errors.push("The waiting switch is incomplete.");
    } else if (!target) {
      errors.push("The waiting switch names an account that is not in the list.");
    } else if (!Number.isInteger(tiedBusy) || tiedBusy < 0) {
      errors.push("The waiting switch has no valid number of busy sessions.");
    } else if (typeof waiting.latest !== "string") {
      errors.push("The waiting switch has no latest time.");
    } else {
      strip.appendChild(
        h("p", { class: "burn-waiting" }, [
          `A switch to ${accountLabel(target)} is waiting: ${tiedBusy} ${
            tiedBusy === 1 ? "session" : "sessions"
          } on a model that would lose its thinking ${
            tiedBusy === 1 ? "is" : "are"
          } busy. At the latest `,
          timeNode(waiting.latest, "clock"),
          ".",
        ])
      );
    }
  }

  if (state.snapshot.sessions != null) {
    strip.appendChild(sessionsLineNode(state.snapshot.sessions, "burn-sessions"));
  }

  if (state.errors.burn) errors.unshift(state.errors.burn);
  for (const text of errors) {
    strip.appendChild(h("div", { class: "inline-error burn-error", text }));
  }
  return strip;
}

async function setAutoBurn(on) {
  state.errors.burn = null;
  try {
    // A warning is not a refused save: the setting is saved, the warning shown.
    const warning = await invoke("set_auto_burn", { on });
    afterCommand();
    if (typeof warning === "string" && warning !== "") {
      state.errors.burn = warning;
      renderMain();
    }
  } catch (error) {
    state.errors.burn = errorMessage(error);
    renderMain();
  }
}

async function pauseBurn(hours) {
  state.errors.burn = null;
  try {
    await invoke("pause_burn", { hours });
    afterCommand();
  } catch (error) {
    state.errors.burn = errorMessage(error);
    renderMain();
  }
}

function captureGroupCardPositions(container) {
  const positions = new Map();
  if (!container) return positions;
  for (const child of container.children) {
    if (child.dataset && child.dataset.cardId) {
      positions.set(child.dataset.cardId, child.getBoundingClientRect().top);
    }
  }
  return positions;
}

function animateGroupReorder(groupKey, container, nextOrder, previousPositions) {
  const last = state.lastGroupOrder.get(groupKey) || [];
  const reordered =
    last.length === nextOrder.length &&
    last.some((id, index) => id !== nextOrder[index]);
  state.lastGroupOrder.set(groupKey, nextOrder);
  if (!reordered || document.hidden || prefersReducedMotion()) return;
  for (const child of container.children) {
    const id = child.dataset ? child.dataset.cardId : null;
    if (!id || !previousPositions.has(id)) continue;
    const delta = previousPositions.get(id) - child.getBoundingClientRect().top;
    if (Math.abs(delta) < 1) continue;
    child.style.transition = "none";
    child.style.transform = `translateY(${delta}px)`;
    void child.getBoundingClientRect();
    requestAnimationFrame(() => {
      child.style.transition = "transform 250ms cubic-bezier(0.34, 1.3, 0.64, 1)";
      child.style.transform = "translateY(0)";
      setTimeout(() => {
        child.style.transition = "";
        child.style.transform = "";
      }, 280);
    });
  }
}

function renderBanners(container) {
  const snapshot = state.snapshot;
  if (!snapshot) return;

  if (state.errors.banner) {
    container.appendChild(
      banner("error", "⚠", state.errors.banner, [
        button(
          "Dismiss",
          "ghost",
          () => {
            state.errors.banner = null;
            renderMain();
          },
          { class: "small" }
        ),
      ])
    );
  }

  if (snapshot.error) {
    container.appendChild(banner("error", "⚠", String(snapshot.error)));
  }

  if (snapshot.secretsWarning) {
    container.appendChild(banner("warn", "⚠", String(snapshot.secretsWarning)));
  }

  // Claude Code's folder does not exist yet: a normal state, not an error.
  if (snapshot.claudeNotSetUp) {
    container.appendChild(
      banner("info", "ℹ", [
        "Claude Code is not set up on this machine yet. In a terminal run ",
        h("code", { text: "claude" }),
        " and log in; seatswap notices the login by itself.",
      ])
    );
  }

  if (snapshot.pending) {
    container.appendChild(renderPendingBanner(snapshot.pending));
  } else {
    state.pendingKey = null;
    if (snapshot.live && snapshot.live.kind === "unknown") {
      container.appendChild(renderUnknownLoginBanner(snapshot.live));
    } else {
      state.unknownKey = null;
    }
  }

  if (isObject(snapshot.burn) && isObject(snapshot.burn.suggestion)) {
    container.appendChild(renderBurnSuggestion(snapshot.burn.suggestion));
  }
  const confirmation = renderSwitchConfirmation();
  if (confirmation) container.appendChild(confirmation);

  if (Array.isArray(snapshot.warnings)) {
    for (const warning of snapshot.warnings) {
      const text = loginWarningText(warning);
      if (!text) continue;
      const kind = warning.kind === "ended" ? "error" : "warn";
      container.appendChild(banner(kind, "⏳", text));
    }
  }
}

function pendingLabel(pending) {
  const key = `${pending.targetId || ""}|${pending.email || ""}|${pending.orgName || ""}`;
  if (state.pendingKey !== key) {
    state.pendingKey = key;
    state.pendingLabel = String(pending.orgName || pending.email || "New account").slice(0, 40);
  }
  return state.pendingLabel;
}

function renderPendingBanner(pending) {
  const label = pendingLabel(pending);
  const input = textInput({
    value: label,
    maxlength: "40",
    "aria-label": "Label for the saved account",
    class: "banner-label-input",
    dataset: { field: "pending-label" },
  });
  input.addEventListener("input", () => {
    state.pendingLabel = input.value;
  });

  const actions = h("div", { class: "banner-actions" }, [
    button("Save as new account", "primary small", () =>
      switchWithPolicy(pending.targetId, "save", state.pendingLabel)
    ),
    button("Discard it", "danger small", () =>
      switchWithPolicy(pending.targetId, "discard", null)
    ),
    button("Cancel", "ghost small", cancelPending),
  ]);

  const email = pending.email || pending.orgName || "unknown login";
  const target = pending.targetLabel ? ` the switch to ${pending.targetLabel}` : " the switch";
  const body = h("div", { class: "banner-body" }, [
    h("div", {
      class: "banner-text",
      text: `The current login (${email}) is not saved. Save it as a new account, discard it, or cancel${target}.`,
    }),
    h("div", { class: "banner-label" }, [
      h("span", { class: "field-label", text: "Label" }),
      input,
    ]),
    actions,
  ]);

  return h(
    "div",
    { class: "banner info", role: "status" },
    [h("span", { class: "banner-icon", "aria-hidden": "true", text: "ⓘ" }), body]
  );
}

function unknownLabel(live) {
  const key = `${live.email || ""}|${live.orgName || ""}`;
  if (state.unknownKey !== key) {
    state.unknownKey = key;
    state.unknownLabel = String(live.orgName || live.email || "New account").slice(0, 40);
  }
  return state.unknownLabel;
}

function renderUnknownLoginBanner(live) {
  const label = unknownLabel(live);
  const input = textInput({
    value: label,
    maxlength: "40",
    "aria-label": "Label for the new account",
    class: "banner-label-input",
    dataset: { field: "unknown-label" },
  });
  input.addEventListener("input", () => {
    state.unknownLabel = input.value;
  });

  const body = h("div", { class: "banner-body" }, [
    h("div", {
      class: "banner-text",
      text: `New login found: ${live.email || live.orgName || "unknown account"}`,
    }),
    h("div", { class: "banner-label" }, [
      h("span", { class: "field-label", text: "Label" }),
      input,
    ]),
    h("div", { class: "banner-actions" }, [
      button("Save as account", "primary small", () => saveCurrent(state.unknownLabel)),
    ]),
  ]);

  return h(
    "div",
    { class: "banner info", role: "status" },
    [h("span", { class: "banner-icon", "aria-hidden": "true", text: "＋" }), body]
  );
}

// The suggestion auto-burn would carry out while it is off (spec §2.5).
function renderBurnSuggestion(suggestion) {
  const to = typeof suggestion.to === "string" ? suggestion.to : "";
  const text = typeof suggestion.text === "string" ? suggestion.text : "";
  if (!to || !text) {
    return banner("error", "⚠", "The switch suggestion is incomplete.");
  }
  return banner("info", "⚠", text, [
    h("div", { class: "banner-actions" }, [
      button("Switch", "primary small", () => switchTo(to)),
    ]),
  ]);
}

// A manual switch while sessions hold thinking the new account cannot keep
// (spec §2.12): the person decides, so this asks once.
function renderSwitchConfirmation() {
  const key = state.confirmSwitchId;
  if (!key) return null;
  const sessions = state.snapshot ? state.snapshot.sessions : null;
  if (!sessions || !(Number(sessions.tied) > 0)) {
    state.confirmSwitchId = null;
    return null;
  }
  if (!findView(key)) {
    state.confirmSwitchId = null;
    return null;
  }
  const text = `${sessions.running} sessions · ${sessions.busy} busy · ${sessions.tied} on a model that will work without its earlier thinking until you switch back.`;
  return banner("warn", "⚠", text, [
    h("div", { class: "banner-actions" }, [
      button("Switch", "primary small", confirmSwitch),
      button("Cancel", "ghost small", () => {
        state.confirmSwitchId = null;
        renderMain();
      }),
    ]),
  ]);
}

// "next · about 12:00" or, when a switch waits for a quiet moment,
// "waiting · latest 12:40" (spec §3.7.1). Only while auto-burn is on.
function renderCardTag(view) {
  const burn = state.snapshot && isObject(state.snapshot.burn) ? state.snapshot.burn : null;
  if (!burn || burn.on !== true || viewIsActive(view) || view.loginState === "loggedOut") {
    return null;
  }
  if (isObject(burn.waiting) && burn.waiting.to === view.id) {
    if (typeof burn.waiting.latest === "string") {
      return h("span", { class: "card-tag waiting" }, [
        "waiting · latest ",
        timeNode(burn.waiting.latest, "clock"),
      ]);
    }
    return h("span", { class: "card-tag error", text: "waiting · latest time missing" });
  }
  const planned = isObject(burn.planned) ? burn.planned[view.id] : null;
  if (typeof planned === "string") {
    return h("span", { class: "card-tag next" }, [
      "next · about ",
      timeNode(planned, "clock"),
    ]);
  }
  return null;
}

// ---------------------------------------------------------------------------
// shared account card builder (Claude, Gemini, Codex, Ollama)
// ---------------------------------------------------------------------------

function buildAccountCard({
  cardId,
  provider,
  isProviderCard,
  active,
  stale,
  pending,
  focused,
  navKey,
  dataset,
  color,
  abbr,
  label,
  editTarget,
  outerLimit,
  innerLimit,
  ringKey,
  switchTip,
  onSwitch,
  mainResetAt,
  mainResetTitle,
  statusNodes,
  metaParts,
  metaTitle,
  tagNode,
  bodyNodes,
}) {
  const accent = isColor(color) ? color : TRAY_GREY;
  const classNames = ["card"];
  if (isProviderCard) classNames.push("provider-card");
  if (active) classNames.push("active");
  if (stale) classNames.push("stale");
  if (pending) classNames.push("pending");
  if (focused) classNames.push("focused");

  const cardData = Object.assign({ cardId, provider }, dataset || {});
  if (navKey) cardData.navKey = navKey;

  const card = h("div", {
    class: classNames.join(" "),
    role: "listitem",
    tabindex: "-1",
    "aria-busy": pending ? "true" : null,
    dataset: cardData,
    style: { "--accent": accent, "--accent-border": rgba(accent, 0.55) },
  });

  const gauge = renderGauge(outerLimit, innerLimit, ringKey);
  if (typeof onSwitch === "function") {
    gauge.classList.add("switchable");
    const tip = document.createElementNS("http://www.w3.org/2000/svg", "title");
    tip.textContent = switchTip || `Switch to ${label || "this account"}`;
    gauge.prepend(tip);
    gauge.addEventListener("click", onSwitch);
  }
  card.appendChild(gauge);

  const main = h("div", { class: "card-main" });

  const edit = (event) => {
    event.stopPropagation();
    openWindowTarget(editTarget);
  };
  const badge = styleChip(
    h("button", {
      type: "button",
      class: "badge",
      title: `Edit ${label || "account"}`,
      "aria-label": `Edit account ${abbr || ""}`,
    }),
    abbr || "?",
    accent
  );
  badge.addEventListener("click", edit);

  const pencil = h(
    "button",
    {
      type: "button",
      class: "icon-btn edit-btn",
      title: `Edit ${label || "account"}`,
      "aria-label": `Edit account ${abbr || ""}`,
    },
    [h("span", { "aria-hidden": "true", text: "\u270E" })]
  );
  pencil.addEventListener("click", edit);

  const extra = [pencil];
  if (mainResetAt) {
    extra.unshift(
      h("span", { class: "card-week-left", title: mainResetTitle || "until reset" }, [
        timeNode(mainResetAt, "left"),
      ])
    );
  }

  main.appendChild(
    renderCardTop({
      chip: badge,
      label: label || "Unnamed account",
      extra,
      status: statusNodes || [],
    })
  );

  if ((metaParts && metaParts.length > 0) || tagNode) {
    const metaRow = h("div", { class: "card-meta-row" }, [
      h("div", { class: "card-meta", title: metaTitle || null }, metaParts || []),
    ]);
    if (tagNode) metaRow.appendChild(tagNode);
    main.appendChild(metaRow);
  }

  for (const node of bodyNodes || []) {
    if (node) main.appendChild(node);
  }

  card.appendChild(main);
  return card;
}

function renderClaudeCard(view, index, cardId) {
  const active = viewIsActive(view);
  const loggedOut = view.loginState === "loggedOut";
  const switchable = !loggedOut && !active;
  const switchHere = (event) => {
    event.stopPropagation();
    switchTo(view.id);
  };

  const { outer, inner } = cardGaugeLimits("claude", view);
  const statusNodes = [];
  if (loggedOut) {
    statusNodes.push(h("span", { class: "card-note", text: "Logged out" }));
  } else if (active) {
    statusNodes.push(h("span", { class: "pill", text: "Active" }));
  } else {
    statusNodes.push(button("Switch", "small", switchHere));
  }

  const metaItems = [];
  if (view.email) metaItems.push(view.email);
  if (view.plan) metaItems.push(view.plan);
  const metaText = metaItems.length ? metaItems.join(" · ") : "no login details";
  const age = usageAge(view);
  const metaParts = age ? [metaText, " · ", age] : [metaText];

  const bodyNodes = [];
  if (loggedOut) {
    bodyNodes.push(renderLoggedOut());
  } else {
    const rows = renderLimitRows(view);
    if (rows.length > 0) {
      bodyNodes.push(h("div", { class: "usage-rows" }, rows));
    } else if (!view.usage) {
      bodyNodes.push(h("div", { class: "card-note", text: "Usage not fetched yet." }));
    } else {
      bodyNodes.push(h("div", { class: "card-note", text: NO_LIMITS_TEXT }));
    }
  }

  if (view.usage && view.usage.extraUsageEnabled) {
    bodyNodes.push(h("div", { class: "card-note", text: "Extra usage is enabled." }));
  }

  const daysLeft = loginDaysLeft(view);
  if (typeof daysLeft === "number" && !loggedOut && daysLeft <= 5) {
    let text;
    if (daysLeft < 0) text = "login ended — log in again";
    else if (daysLeft === 0) text = "login ends today";
    else text = `login ends in ${durationText(daysLeft * 86400)}`;
    bodyNodes.push(h("div", { class: "login-ends", text }));
  }

  if (view.lastError) {
    bodyNodes.push(
      h("div", { class: "card-note", text: String(view.lastError), title: String(view.lastError) })
    );
  }

  const actionError = state.errors.accounts[view.id];
  if (actionError) {
    bodyNodes.push(h("div", { class: "card-note error", text: actionError }));
  }

  return buildAccountCard({
    cardId,
    provider: "claude",
    isProviderCard: false,
    active,
    stale: false,
    pending: false,
    focused: cardId === state.cursorKey,
    navKey: cardId,
    dataset: { index: String(index), accountId: view.id },
    color: view.color,
    abbr: view.abbr || "?",
    label: view.label || "Unnamed account",
    editTarget: editTargetForAccount(view.id),
    outerLimit: outer,
    innerLimit: inner,
    ringKey: view.id,
    switchTip: `Switch to ${view.label || "this account"}`,
    onSwitch: switchable ? switchHere : null,
    mainResetAt: outer && outer.resetsAt && !loggedOut ? outer.resetsAt : null,
    mainResetTitle: "until the weekly reset",
    statusNodes,
    metaParts,
    metaTitle: metaText,
    tagNode: renderCardTag(view),
    bodyNodes,
  });
}

function renderCodexLoginCard(login, cardId, liveError) {
  const def = PROVIDER_DEFAULTS.codex;
  const abbr = typeof login.abbr === "string" && login.abbr !== "" ? login.abbr : def.abbr;
  const label = typeof login.label === "string" && login.label !== "" ? login.label : def.label;
  const color = isColor(login.color) ? login.color : def.color;
  const live = login.live === true;
  const expired = login.state === "expired";
  const failed = expired || login.state === "error";
  const message =
    typeof login.message === "string" && login.message !== "" ? login.message : null;
  const key = codexAccountKey(login.account);
  const pending = key !== null && state.codexPending === key;
  const waiting = Boolean(state.codexPending);
  const switchable = !live && !expired && key !== null;
  const canClickNow = switchable && !waiting;
  const switchHere = (event) => {
    event.stopPropagation();
    if (!state.codexPending) switchCodexLogin(login);
  };

  const { outer, inner } = cardGaugeLimits("codex", login);
  const statusNodes = [];
  if (pending) {
    statusNodes.push(h("span", { class: "pill", text: "switching…" }));
  } else if (live) {
    statusNodes.push(h("span", { class: "pill", text: "Active" }));
  } else if (expired) {
    statusNodes.push(h("span", { class: "card-note", text: "Expired" }));
  } else if (switchable) {
    statusNodes.push(
      button("Switch", "small", switchHere, {
        disabled: waiting,
        title: waiting ? "A Codex switch is still running" : `Switch Codex to ${abbr}`,
      })
    );
  }

  const metaItems = [];
  if (typeof login.plan === "string" && login.plan !== "") metaItems.push(login.plan);
  else metaItems.push("OpenAI");
  const metaText = metaItems.join(" · ");
  const age = usageAge(login);
  const metaParts = age ? [metaText, " · ", age] : [metaText];

  const bodyNodes = [];
  if (isObject(login.usage)) {
    const limits = renderLimitRows(login);
    if (limits.length > 0) {
      bodyNodes.push(h("div", { class: "usage-rows" }, limits));
    } else {
      bodyNodes.push(h("div", { class: "card-note", text: NO_LIMITS_TEXT }));
    }
  } else if (!failed && !liveError) {
    bodyNodes.push(h("div", { class: "card-note", text: "Usage not fetched yet." }));
  }
  if (message) {
    bodyNodes.push(h("div", { class: "card-note error", text: message, title: message }));
  }
  if (liveError) {
    bodyNodes.push(h("div", { class: "card-note error", text: liveError, title: liveError }));
  }

  const account = isObject(login.account) ? login.account : {};
  return buildAccountCard({
    cardId,
    provider: "codex",
    isProviderCard: true,
    active: live,
    stale: failed && isObject(login.usage),
    pending,
    focused: cardId === state.cursorKey,
    navKey: switchable ? cardId : null,
    dataset: {
      acc: typeof account.acc === "string" ? account.acc : null,
      org: typeof account.org === "string" ? account.org : null,
    },
    color,
    abbr,
    label,
    editTarget: editTargetForAccount(login.account),
    outerLimit: outer,
    innerLimit: inner,
    ringKey: cardId,
    switchTip: `Switch Codex to ${label}`,
    onSwitch: canClickNow ? switchHere : null,
    mainResetAt: outer && outer.resetsAt ? outer.resetsAt : null,
    mainResetTitle: "until the weekly reset",
    statusNodes,
    metaParts,
    metaTitle: metaText,
    tagNode: null,
    bodyNodes,
  });
}

function renderProviderViewCard(provider, view, cardId) {
  const def = PROVIDER_DEFAULTS[provider] || { abbr: "?", label: view.title || provider, color: TRAY_GREY };
  const abbr = typeof view.abbr === "string" && view.abbr !== "" ? view.abbr : def.abbr;
  const label = typeof view.label === "string" && view.label !== "" ? view.label : def.label;
  const color = isColor(view.color) ? view.color : def.color;
  const credits = isObject(view.credits) ? view.credits : null;
  const hasNumbers = Boolean(credits || view.usage);
  const stale = (Boolean(view.error) || view.notRunning === true) && hasNumbers;

  const { outer, inner } = cardGaugeLimits(provider, view);
  const mainResetAt =
    (outer && outer.resetsAt) || (provider === "ollama" && credits && credits.until) || null;

  const statusNodes = [];
  if (provider === "google" && view.canConnect === true) {
    statusNodes.push(
      button(state.agyPending ? "Connecting…" : "Connect agy", "primary small", connectAgy, {
        disabled: state.agyPending,
        title: "Add seatswap's status line to agy's settings (backed up first)",
      })
    );
  } else if (hasNumbers && view.notRunning !== true) {
    statusNodes.push(h("span", { class: "pill", text: "Active" }));
  }

  const metaItems = [];
  if (typeof view.email === "string" && view.email !== "") {
    metaItems.push(view.email);
  } else if (provider === "ollama") {
    const host = ollamaHost();
    if (host) metaItems.push(host);
  }
  if (typeof view.plan === "string" && view.plan !== "") {
    metaItems.push(view.plan);
  }
  if (metaItems.length === 0 && typeof view.title === "string" && view.title !== "") {
    metaItems.push(view.title);
  }
  const metaText = metaItems.join(" · ");
  const age = hasNumbers ? usageAge(view) : null;
  const metaParts = metaText
    ? age
      ? [metaText, " · ", age]
      : [metaText]
    : age
      ? [age]
      : [];

  const bodyNodes = [];
  if (view.usage) {
    const limits = renderLimitRows(view);
    if (limits.length > 0) {
      bodyNodes.push(h("div", { class: "usage-rows" }, limits));
    } else if (!credits && !(Array.isArray(view.notes) && view.notes.length > 0)) {
      bodyNodes.push(h("div", { class: "card-note", text: NO_LIMITS_TEXT }));
    }
  }
  if (credits) {
    bodyNodes.push(renderOllamaCreditsSummary(view, credits));
  }

  for (const text of Array.isArray(view.notes) ? view.notes : []) {
    bodyNodes.push(h("div", { class: "card-note", text, title: text }));
  }

  if (view.notRunning === true) {
    bodyNodes.push(
      h("div", { class: "card-note", text: NOT_RUNNING_TEXT, title: NOT_RUNNING_TEXT })
    );
  } else if (view.error) {
    bodyNodes.push(
      h("div", { class: "card-note error", text: String(view.error), title: String(view.error) })
    );
  }

  if (provider === "google" && state.agyConnectError) {
    bodyNodes.push(
      h("div", {
        class: "card-note error",
        text: state.agyConnectError,
        title: state.agyConnectError,
      })
    );
  }

  return buildAccountCard({
    cardId,
    provider,
    isProviderCard: true,
    active: hasNumbers && view.notRunning !== true && view.canConnect !== true,
    stale,
    pending: false,
    focused: false,
    navKey: null,
    dataset: {
      acc: isObject(view.account) && typeof view.account.acc === "string" ? view.account.acc : null,
      org: isObject(view.account) && typeof view.account.org === "string" ? view.account.org : null,
    },
    color,
    abbr,
    label,
    editTarget: editTargetForAccount(view.account),
    outerLimit: outer,
    innerLimit: inner,
    ringKey: cardId,
    switchTip: null,
    onSwitch: null,
    mainResetAt,
    mainResetTitle: provider === "ollama" && credits ? "until monthly reset" : "until reset",
    statusNodes,
    metaParts,
    metaTitle: metaText,
    tagNode: null,
    bodyNodes,
  });
}

// Compact single-line Ollama credits summary under the Month bar, using
// `common.js`'s `money(val, "USD")` for every USD amount.
function renderOllamaCreditsSummary(view, credits) {
  const parts = [];
  if (typeof credits.left === "number" && Number.isFinite(credits.left)) {
    parts.push(h("b", { text: money(credits.left, "USD") }));
    if (typeof credits.allowance === "number" && Number.isFinite(credits.allowance)) {
      parts.push(` of ${money(credits.allowance, "USD")} left`);
    } else {
      parts.push(" left");
    }
  }
  if (typeof credits.purchased === "number" && Number.isFinite(credits.purchased) && credits.purchased > 0) {
    if (parts.length > 0) parts.push(" · ");
    parts.push(`+${money(credits.purchased, "USD")} purchased`);
  }

  const spendError =
    typeof view.spend24hError === "string" && view.spend24hError !== ""
      ? view.spend24hError
      : null;
  if (spendError !== null) {
    if (parts.length > 0) parts.push(" · ");
    parts.push(
      h("span", {
        class: "not-read",
        text: `24h not read: ${spendError}`,
        title: spendError,
      })
    );
  } else if (typeof view.spend24h === "number" && Number.isFinite(view.spend24h)) {
    if (parts.length > 0) parts.push(" · ");
    parts.push(`24h ${money(view.spend24h, "USD")}`);
  }

  return h("div", { class: "card-note" }, parts);
}

function renderLoggedOut() {
  return h("div", { class: "logged-out" }, [
    h("div", { class: "logged-out-title", text: "Logged out — log in again" }),
    h("ol", {}, [
      h("li", {}, [
        "In a terminal run ",
        h("code", { text: "claude" }),
        ".",
      ]),
      h("li", {}, [
        "Run ",
        h("code", { text: "/login" }),
        " and sign in with this account.",
      ]),
      h("li", { text: "seatswap sees the new login — save it here." }),
    ]),
  ]);
}

// One account card's limit rows: Month (Ollama monthly_credits), Week, Session,
// per-model limits (Gemini / Claude/GPT / Fable / Opus / gpt-6-astra · 5h), and
// any other limit, in that order.
function renderLimitRows(view) {
  const rows = [];
  const monthly = findLimit(view, "monthly_credits");
  if (monthly) {
    const resetAt =
      monthly.resetsAt || (isObject(view.credits) && view.credits.until) || null;
    rows.push(renderUsageRow("Month", monthly, Boolean(resetAt), "day", resetAt));
  }
  const week = findLimit(view, "weekly_all");
  if (week) rows.push(renderUsageRow("Week", week, true));
  const session = findLimit(view, "session");
  if (session) rows.push(renderUsageRow("Session", session, true));
  // A per-model week is named by its model; a per-model 5 h session by its
  // model and its window, with its reset as the session's. A per-model week
  // shows its reset only on a card without the week of every model: beside
  // that week (Claude's Fable week) it resets with it, without it (Google's
  // weeks) its own reset is the only one the card has.
  for (const scoped of scopedLimits(view)) {
    const model = limitModel(scoped) || "Scoped";
    if (limitKindName(scoped) === "session") {
      rows.push(renderUsageRow(`${model} · 5h`, scoped, true));
    } else {
      rows.push(renderUsageRow(model, scoped, !week));
    }
  }
  for (const other of otherLimits(view)) {
    rows.push(renderUsageRow(other.name, other.limit, Boolean(other.limit.resetsAt)));
  }
  return rows;
}

function renderUsageRow(name, limit, showReset, resetStyle = "countdown", resetOverride = null) {
  const level = limitLevel(limit);
  const color = LEVEL_COLORS[level];
  const percent = Number(limit.percent);
  const width = Number.isFinite(percent) ? clamp(percent, 0, 100) : 0;

  const fill = h("span", { class: "usage-fill" });
  fill.style.width = `${width}%`;
  fill.style.backgroundColor = color;

  const percentNode = h("span", { class: `usage-percent lv-${level}` }, [
    h("span", { text: fmtPercent(percent) }),
  ]);
  if (level === "locked") {
    percentNode.appendChild(
      h("span", { class: "lock", text: "🔒", title: "Limit reached" })
    );
  }

  const resetIso = resetOverride || limit.resetsAt;
  const reset =
    showReset && resetIso
      ? timeNode(resetIso, resetStyle, "reset-time")
      : h("span", { class: "reset-time" });

  return h("div", { class: "usage-row" }, [
    h("span", { class: "usage-name", text: name, title: name }),
    h("span", { class: "usage-track" }, [fill]),
    percentNode,
    reset,
  ]);
}

// ---------------------------------------------------------------------------
// ring gauges
// ---------------------------------------------------------------------------

let gaugeSequence = 0;

function renderGauge(outer, inner, ringKey) {
  const template = document.getElementById("gauge-template");
  const gauge = template.content.firstElementChild.cloneNode(true);

  // Outer ring: the main limit (Week, Gemini, or Month). Inner ring: the 5 h
  // session, left out entirely on plans that have no session limit.
  setupArc(
    gauge,
    gauge.querySelector(".ring-arc.ring-outer"),
    gauge.querySelector(".grad-week"),
    outer,
    ringKey,
    "week"
  );
  setupArc(
    gauge,
    gauge.querySelector(".ring-arc.ring-inner"),
    gauge.querySelector(".grad-session"),
    inner,
    ringKey,
    "session"
  );

  const weekText = gauge.querySelector(".gauge-week");
  setGaugeText(weekText, outer);
  setGaugeText(gauge.querySelector(".gauge-session"), inner);
  if (!inner) {
    gauge.querySelector(".ring-track.ring-inner").remove();
    // Alone in the middle: centre the main figure vertically.
    weekText.setAttribute("y", "36");
  }
  return gauge;
}

function setGaugeText(node, limit) {
  if (!node) return;
  if (!limit) {
    node.textContent = "";
    return;
  }
  node.textContent = shortPercent(limit.percent);
  node.classList.add(`lv-${limitLevel(limit)}`);
}

function setupArc(gauge, arc, gradient, limit, ringKey, slot) {
  if (!arc) return;
  if (!limit) {
    arc.style.display = "none";
    return;
  }

  const radius = Number(arc.getAttribute("r")) || 1;
  const circumference = 2 * Math.PI * radius;
  const level = limitLevel(limit);
  const base = LEVEL_COLORS[level];

  if (gradient) {
    const id = `gauge-gradient-${++gaugeSequence}`;
    gradient.id = id;
    const start = gradient.querySelector(".grad-start");
    const end = gradient.querySelector(".grad-end");
    if (start) start.setAttribute("stop-color", base);
    if (end) {
      end.setAttribute(
        "stop-color",
        mixHex(base, level === "critical" || level === "locked" ? "#fecaca" : "#ffffff", 0.3)
      );
    }
    arc.setAttribute("stroke", `url(#${id})`);
  } else {
    arc.setAttribute("stroke", base);
  }

  if (level === "critical" || level === "locked") arc.classList.add("glow");

  const target = clamp(Number(limit.percent) || 0, 0, 100);
  const key = `${ringKey}:${slot}`;
  const startPercent = state.lastPercents.has(key) ? state.lastPercents.get(key) : 0;

  arc.style.strokeDasharray = String(circumference);
  arc.style.strokeDashoffset = String(circumference * (1 - clamp(startPercent, 0, 100) / 100));
  arc.style.transition = "none";
  arc.style.opacity = target <= 0 ? "0" : "1";

  if (prefersReducedMotion() || document.hidden || Math.abs(startPercent - target) < 0.01) {
    arc.style.strokeDashoffset = String(circumference * (1 - target / 100));
  } else {
    void arc.getBoundingClientRect();
    requestAnimationFrame(() => {
      arc.style.transition = "stroke-dashoffset 400ms cubic-bezier(0.22, 1, 0.36, 1)";
      arc.style.strokeDashoffset = String(circumference * (1 - target / 100));
    });
  }

  state.lastPercents.set(key, target);
}

// ---------------------------------------------------------------------------
// provider actions (Codex switch, Gemini Connect agy)
// ---------------------------------------------------------------------------

// Switching to a login Codex already uses changes nothing and says nothing; the
// worker's reply is then empty. The note stays in the Codex group for ten
// seconds. The clicked card says "switching…" and no card accepts a click until
// the answer; a failed answer shows in the Codex group.
async function switchCodexLogin(login) {
  if (state.codexPending) return;
  const account = isObject(login.account) ? login.account : null;
  const key = codexAccountKey(account);
  if (!key) {
    state.errors.banner = "This Codex login has no account in the snapshot.";
    renderMain();
    return;
  }
  state.codexPending = key;
  state.codexSwitchError = null;
  renderMain();
  try {
    const note = await invoke("switch_codex", {
      account: { acc: account.acc, org: account.org },
    });
    state.codexPending = null;
    if (typeof note === "string" && note !== "") {
      showCodexNote(note);
      afterCommand();
    } else {
      afterCommand();
      renderMain();
    }
  } catch (error) {
    state.codexPending = null;
    state.codexSwitchError = errorMessage(error);
    renderMain();
  }
}

// Connect `agy` (spec §7.9). The provider thread polls Google right after, so
// the card's next update says it is connected; a refusal shows in the card.
async function connectAgy() {
  if (state.agyPending) return;
  state.agyPending = true;
  state.agyConnectError = null;
  renderMain();
  try {
    await invoke("connect_agy", {});
    state.agyPending = false;
    afterCommand();
    renderMain();
  } catch (error) {
    state.agyPending = false;
    state.agyConnectError = errorMessage(error);
    renderMain();
  }
}

function showCodexNote(text) {
  state.codexNote = text;
  if (state.codexNoteTimer) clearTimeout(state.codexNoteTimer);
  state.codexNoteTimer = setTimeout(() => {
    state.codexNote = null;
    state.codexNoteTimer = null;
    renderMain();
  }, 10000);
  renderMain();
}

// ---------------------------------------------------------------------------
// add Claude account view
// ---------------------------------------------------------------------------

function renderAdd(options) {
  const deferFit = Boolean(options && options.deferFit);
  const root = document.getElementById("view-add");
  if (!root) return;
  clear(root);

  root.appendChild(
    h("div", { class: "view-head" }, [
      button("‹ Back", "ghost", () => setView("main")),
      h("span", { class: "view-heading", text: "Add an account" }),
    ])
  );

  const live = state.snapshot && isObject(state.snapshot.live) ? state.snapshot.live : { kind: "noLogin" };
  const steps = h("ol", { class: "steps" });
  steps.appendChild(renderAddStepOne(live));
  steps.appendChild(
    h("li", {}, [
      h("div", { class: "step-title", text: "Log in with the other account" }),
      h("div", { class: "step-body" }, [
        "In a terminal run ",
        h("code", { text: "claude" }),
        ", then ",
        h("code", { text: "/login" }),
        " with the other account. A ",
        h("code", { text: "/logout" }),
        " first is usually not needed.",
      ]),
    ])
  );
  steps.appendChild(
    h("li", {}, [
      h("div", { class: "step-title", text: "Save the new login" }),
      h("div", {
        class: "step-body",
        text: "seatswap notices the new login and offers “Save as new account” here.",
      }),
    ])
  );
  root.appendChild(steps);

  if (state.errors.add) {
    root.appendChild(h("div", { class: "inline-error", text: state.errors.add }));
  }

  root.appendChild(
    h("div", { class: "settings-actions" }, [
      button("Done", "ghost", () => setView("main")),
    ])
  );

  if (!deferFit) fitPanel();
}

function renderAddStepOne(live) {
  const item = h("li", {});
  item.appendChild(h("div", { class: "step-title", text: "Save the current login" }));

  if (live.kind === "known") {
    const account = findView(live.accountId);
    const name = account ? `${account.abbr} — ${account.label}` : "the current account";
    item.appendChild(
      h("div", { class: "step-body", text: `Your current account (${name}) is saved.` })
    );
    return item;
  }

  if (live.kind === "unknown") {
    const email = live.email || live.orgName || "unknown login";
    item.appendChild(
      h("div", { class: "step-body", text: `The live login (${email}) is not saved yet.` })
    );
    const label = unknownLabel(live);
    const input = textInput({
      value: label,
      maxlength: "40",
      "aria-label": "Label for the new account",
    });
    input.addEventListener("input", () => {
      state.unknownLabel = input.value;
    });
    item.appendChild(
      h("div", { class: "inline-form" }, [
        h("label", { class: "field" }, [
          h("span", { class: "field-label", text: "Label" }),
          input,
        ]),
        h("div", { class: "banner-actions" }, [
          button("Save", "primary small", () => saveCurrent(state.unknownLabel)),
        ]),
      ])
    );
    return item;
  }

  if (live.kind === "ended") {
    item.appendChild(
      h("div", {
        class: "step-body",
        text: "The live login has ended. Log in again in Claude Code first.",
      })
    );
    return item;
  }

  item.appendChild(
    h("div", {
      class: "step-body",
      text: "No live login found. Run claude once and sign in first.",
    })
  );
  return item;
}

async function saveCurrent(labelValue) {
  const label = String(labelValue || "").trim();
  if (!label || label.length > 40) {
    state.errors.add = "Enter a label of 1 to 40 characters.";
    if (state.view === "add") {
      renderAdd();
    } else {
      state.errors.banner = state.errors.add;
      renderMain();
    }
    return;
  }
  try {
    await invoke("save_current", { label });
    state.errors.add = null;
    afterCommand();
  } catch (error) {
    state.errors.add = errorMessage(error);
    if (state.view === "add") renderAdd();
    else {
      state.errors.banner = state.errors.add;
      renderMain();
    }
  }
}

// ---------------------------------------------------------------------------
// commands
// ---------------------------------------------------------------------------

function afterCommand() {
  const fixture = currentFixture();
  if (HAS_TAURI || !fixture) return;
  state.snapshot = fixture;
  applyTheme(currentThemeSetting());
  if (state.view === "main") {
    renderMain();
  } else if (state.view === "add") {
    renderAdd();
    updateAge();
  }
}

async function switchTo(key) {
  const sessions = state.snapshot ? state.snapshot.sessions : null;
  if (sessions && Number(sessions.tied) > 0) {
    state.confirmSwitchId = key;
    state.errors.banner = null;
    renderMain();
    return;
  }
  state.confirmSwitchId = null;
  return switchWithPolicy(key, "refuse", null);
}

function confirmSwitch() {
  const key = state.confirmSwitchId;
  state.confirmSwitchId = null;
  if (!key) {
    renderMain();
    return;
  }
  return switchWithPolicy(key, "refuse", null);
}

async function switchWithPolicy(key, unsaved, label) {
  state.confirmSwitchId = null;
  const cleanLabel = label === undefined || label === null ? null : String(label).trim();
  if (unsaved === "save" && !cleanLabel) {
    state.errors.banner = "Enter a label of 1 to 40 characters for the new account.";
    renderMain();
    return;
  }
  state.errors.banner = null;
  delete state.errors.accounts[key];
  try {
    await invoke("switch_account", {
      key,
      unsaved,
      label: cleanLabel,
    });
    delete state.errors.accounts[key];
    afterCommand();
  } catch (error) {
    const message = errorMessage(error);
    if (message === "not saved" || message.indexOf("not saved") !== -1) {
      // The next snapshot carries `pending`; leave the question to that banner.
      afterCommand();
      return;
    }
    if (findView(key)) state.errors.accounts[key] = message;
    else state.errors.banner = message;
    renderMain();
  }
}

async function cancelPending() {
  try {
    await invoke("cancel_pending", {});
    afterCommand();
  } catch (error) {
    state.errors.banner = errorMessage(error);
    renderMain();
  }
}

async function refreshNow() {
  if (state.refreshing) return;
  state.refreshing = true;
  updateAge();
  try {
    await invoke("refresh_now", {});
  } catch (error) {
    state.errors.banner = errorMessage(error);
    if (state.view === "main") renderMain();
  } finally {
    if (!HAS_TAURI) {
      state.refreshing = false;
      afterCommand();
      updateAge();
    } else {
      setTimeout(() => {
        if (!state.refreshing) return;
        state.refreshing = false;
        updateAge();
      }, 1500);
    }
  }
}

async function hidePanel() {
  try {
    await invoke("hide_panel", {});
  } catch {
    // the window is going away; nothing useful to show
  }
}

// Report the panel's natural unscrolled height so `fit_panel` shrinks when a
// group collapses and clamps cleanly to `work_area` when taller than the screen.
function measurePanelHeight() {
  const panel = document.getElementById("panel");
  const scroller = document.getElementById("panel-scroll");
  if (panel && panel.offsetHeight > 0) {
    if (scroller) {
      return panel.offsetHeight - scroller.clientHeight + scroller.scrollHeight;
    }
    return panel.offsetHeight;
  }
  return document.body.scrollHeight;
}

function fitPanel(options) {
  const force = Boolean(options && options.force);
  const height = measurePanelHeight();
  if (!Number.isFinite(height) || height < 1) return;
  if (!force && state.lastFittedHeight !== null && Math.abs(height - state.lastFittedHeight) < 1) {
    return;
  }
  state.lastFittedHeight = height;
  invoke("fit_panel", { height }).catch(() => {});
}

// ---------------------------------------------------------------------------
// header age and live countdowns
// ---------------------------------------------------------------------------

// The header's poll age, then every time text on the page (`updateTimes`).
// Runs every second and after each state change.
function updateAge() {
  const node = document.getElementById("poll-age");
  if (node) {
    const refresh = document.getElementById("refresh-btn");
    if (refresh) refresh.classList.toggle("refreshing", state.refreshing);
    const polled = state.snapshot && state.snapshot.lastPollAt;
    const status = state.refreshing
      ? "refreshing…"
      : !state.snapshot
        ? "loading…"
        : !polled || !Number.isFinite(Date.parse(polled))
          ? "never"
          : null;
    if (status) {
      node.removeAttribute("data-time");
      node.textContent = status;
    } else {
      node.setAttribute("data-time", polled);
      node.setAttribute("data-time-style", "age");
    }
  }
  return updateTimes();
}

function timeCacheKey(iso, style) {
  if (style === "clock" || style === "countdown") {
    const ms = Date.parse(iso);
    if (Number.isFinite(ms)) {
      return `${style}|${Math.ceil(ms / 60000)}`;
    }
  }
  return `${style}|${iso}`;
}

// A time written by `updateTimes`. `style` is `countdown` (`35min`, `1h 5min`,
// `1d 18h`, `Sun 02:00`), `clock` (`14:40`, `Sun 02:00`), `day` (`3 Jan`),
// `left` (`3d 5h`) or `age` (`12s ago`, `5min ago`).
function timeNode(iso, style, className) {
  const key = timeCacheKey(String(iso), style);
  const cached = state.timeCache.get(key);
  const props = {
    class: className || "",
    "data-time": String(iso),
    "data-time-style": style,
  };
  if (cached !== undefined) props.text = cached;
  return h("span", props);
}

// Every time text on the page, written by the Rust side (`time_texts`), so the
// panel, the tray menu, the tooltip and the CLI share one rule (`format.rs`).
async function updateTimes() {
  const nodes = Array.from(document.querySelectorAll("[data-time]"));
  if (nodes.length === 0) return;
  const token = ++state.timeRequestToken;
  const times = nodes.map((node) => ({
    at: node.getAttribute("data-time"),
    style: node.getAttribute("data-time-style"),
  }));
  try {
    const texts = await invoke("time_texts", { times });
    if (token !== state.timeRequestToken) return;
    if (!Array.isArray(texts) || texts.length !== nodes.length) {
      throw new Error("time_texts returned an unexpected reply");
    }
    let changed = false;
    const activeKeys = new Set();
    nodes.forEach((node, index) => {
      const key = timeCacheKey(times[index].at, times[index].style);
      activeKeys.add(key);
      state.timeCache.set(key, texts[index]);
      // The node may have changed meaning while the request ran (the header
      // switching to "refreshing…"); only write the text it asked for.
      if (node.getAttribute("data-time") !== times[index].at) return;
      if (node.textContent !== texts[index]) {
        node.textContent = texts[index];
        changed = true;
      }
      node.removeAttribute("title");
    });
    if (state.timeCache.size > 200) {
      for (const key of Array.from(state.timeCache.keys())) {
        if (!activeKeys.has(key)) state.timeCache.delete(key);
      }
    }
    if (changed && !document.hidden) fitPanel();
  } catch (error) {
    if (token !== state.timeRequestToken) return;
    const message = errorMessage(error);
    console.error(`time texts: ${message}`);
    for (const node of nodes) {
      node.textContent = "?";
      node.title = message;
    }
  }
}

// ---------------------------------------------------------------------------
// views, cross-group keyboard navigation
// ---------------------------------------------------------------------------

function viewFromHash() {
  const raw = String(location.hash || "").replace(/^#/, "").toLowerCase();
  if (raw === "add") return raw;
  return "main";
}

// The one way from the pop-up to the large window (spec §3.5): its gear, the
// sessions and plan links and "Statistics ↗" all use it.
async function openWindowTarget(target) {
  try {
    await invoke("open_window", { target });
  } catch (error) {
    state.errors.banner = errorMessage(error);
    if (state.view === "main") renderMain();
  }
}

// The pop-up has no settings view (spec §3.7): its gear and the comma open the
// large window at Settings instead.
async function openSettings() {
  await openWindowTarget("settings");
}

async function setView(view, options) {
  const wanted = view === "add" ? view : "main";
  const token = ++state.viewToken;
  state.view = wanted;
  state.undrawn = false;

  const banners = document.getElementById("banners");
  const main = document.getElementById("view-main");
  const add = document.getElementById("view-add");
  const footer = document.getElementById("panel-footer");
  const scroller = document.getElementById("panel-scroll");
  if (banners) banners.hidden = wanted !== "main";
  if (main) main.hidden = wanted !== "main";
  if (add) add.hidden = wanted !== "add";
  if (footer) footer.hidden = wanted !== "main";
  if (scroller) scroller.scrollTop = 0;

  if (wanted === "main") {
    renderMain({ deferFit: true, skipTimes: true });
  } else {
    state.errors.add = null;
    renderAdd({ deferFit: true });
  }

  if (!options || !options.noHash) {
    try {
      history.replaceState(null, "", `#${wanted}`);
    } catch {
      // some webviews refuse history changes; the view still switched
    }
  }
  // Fill every time span before measuring and revealing the window, so a hidden
  // panel never opens with blank countdowns or jumps in height once they arrive.
  await updateAge();
  if (token !== state.viewToken) return;
  fitPanel({ force: true });
}

// All switchable/navigable account cards currently visible in visual group
// order: Claude accounts and inactive switchable Codex logins.
function navigableItems() {
  const groupsRoot = document.getElementById("groups");
  if (!groupsRoot) return [];
  const items = [];
  for (const group of groupsRoot.querySelectorAll(":scope > .group:not(.collapsed)")) {
    for (const card of group.querySelectorAll(".card[data-nav-key]")) {
      const key = card.dataset.navKey;
      const provider = card.dataset.provider;
      if (provider === "claude") {
        const id = card.dataset.accountId;
        const view = findView(id);
        if (view) {
          items.push({
            key,
            provider,
            active: viewIsActive(view),
            card,
            activate: () => switchTo(view.id),
          });
        }
      } else if (provider === "codex") {
        const acc = card.dataset.acc;
        const org = card.dataset.org;
        const login = codexLogins().find(
          (entry) => isObject(entry.account) && entry.account.acc === acc && entry.account.org === org
        );
        if (login && login.live !== true && login.state !== "expired") {
          items.push({
            key,
            provider,
            active: false,
            card,
            activate: () => switchCodexLogin(login),
          });
        }
      }
    }
  }
  return items;
}

function syncFocusedCardClass() {
  const groupsRoot = document.getElementById("groups");
  if (!groupsRoot) return;
  for (const card of groupsRoot.querySelectorAll(".card")) {
    const key = card.dataset.navKey || null;
    card.classList.toggle("focused", Boolean(state.cursorKey && key === state.cursorKey));
  }
}

// Move the keyboard cursor by `step` cards across all visible groups. Without a
// cursor it starts from the active Claude account so the first ↑ lands above it.
function moveCursor(step) {
  const items = navigableItems();
  if (items.length === 0) return;
  let from = items.findIndex((item) => item.key === state.cursorKey);
  if (from < 0) from = items.findIndex((item) => item.active);
  if (from < 0) from = step > 0 ? -1 : items.length;
  const index = (((from + step) % items.length) + items.length) % items.length;
  const target = items[index];
  state.cursorKey = target.key;
  syncFocusedCardClass();
  if (target.card) {
    if (typeof target.card.focus === "function") {
      try {
        target.card.focus({ preventScroll: true });
      } catch {
        target.card.focus();
      }
    }
    if (typeof target.card.scrollIntoView === "function") {
      target.card.scrollIntoView({ block: "nearest" });
    }
  }
}

function typingTarget(target) {
  if (!target || !(target instanceof HTMLElement)) return false;
  if (target.isContentEditable) return true;
  return Boolean(target.closest("input, textarea, select, [contenteditable='true']"));
}

function onKeyDown(event) {
  if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey) return;
  const target = event.target;

  if (event.key === "Escape") {
    event.preventDefault();
    if (state.view !== "main") {
      setView("main");
      return;
    }
    hidePanel();
    return;
  }

  if (typingTarget(target)) return;
  if (state.view !== "main") return;

  const items = navigableItems();
  const onControl =
    target instanceof HTMLElement && target.closest("button, a, [role='button']");

  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    if (items.length === 0) return;
    event.preventDefault();
    moveCursor(event.key === "ArrowDown" ? 1 : -1);
    return;
  }

  if (event.key === "Enter") {
    if (!state.cursorKey || onControl) return;
    const item = items.find((entry) => entry.key === state.cursorKey);
    if (!item) return;
    event.preventDefault();
    item.activate();
    return;
  }

  if (/^[1-9]$/.test(event.key)) {
    const item = items[Number(event.key) - 1];
    if (!item) return;
    event.preventDefault();
    item.activate();
    return;
  }

  if (event.key === ",") {
    event.preventDefault();
    openSettings();
  }
}

// ---------------------------------------------------------------------------
// boot
// ---------------------------------------------------------------------------

function wireStatic() {
  const refresh = document.getElementById("refresh-btn");
  if (refresh) refresh.addEventListener("click", refreshNow);
  const settings = document.getElementById("settings-btn");
  if (settings) settings.addEventListener("click", openSettings);
  const close = document.getElementById("close-btn");
  if (close) close.addEventListener("click", hidePanel);
  const statistics = document.getElementById("statistics-btn");
  if (statistics) statistics.addEventListener("click", () => openWindowTarget("statistics"));

  document.addEventListener("keydown", onKeyDown);
  window.addEventListener("hashchange", () => {
    const wanted = viewFromHash();
    if (wanted !== state.view) setView(wanted, { noHash: true });
  });
}

// A hidden pop-up only keeps the newest snapshot. WebKit runs no animation
// frame in a hidden page, so each drawing would stay in memory until the next
// opening, waiting for its ring and card animations (1.4.2: gigabytes a day).
// Every opening draws through `navigate` → `setView`; a snapshot that comes
// while the page is still hidden is drawn when it becomes visible.
function handleSnapshot(snapshot) {
  if (!isObject(snapshot)) return;
  state.snapshot = snapshot;
  state.refreshing = false;
  if (document.hidden) {
    state.undrawn = true;
    return;
  }
  drawSnapshot();
}

function drawSnapshot() {
  state.undrawn = false;
  applyTheme(currentThemeSetting());

  if (state.view === "main") {
    renderMain();
  } else if (state.view === "add") {
    const active = document.activeElement;
    const typing =
      active && typeof active.closest === "function"
        ? active.closest("input, textarea, select")
        : null;
    if (!typing) renderAdd();
    updateAge();
  }
}

async function boot() {
  wireStatic();
  followTheme(currentThemeSetting);
  if (typeof ResizeObserver === "function") {
    const observer = new ResizeObserver(() => {
      if (!document.hidden) fitPanel();
    });
    for (const id of ["panel", "banners", "view-main", "view-add"]) {
      const node = document.getElementById(id);
      if (node) observer.observe(node);
    }
  }
  if (!HAS_TAURI) {
    ensureFixture();
    // The fixture's test hooks change the snapshot and announce it.
    window.addEventListener("seatswap:fixture", () => {
      const fixture = currentFixture();
      if (fixture) handleSnapshot(fixture);
    });
  }
  applyTheme(currentThemeSetting());
  setView(viewFromHash(), { noHash: true });

  await listen("snapshot", (payload) => handleSnapshot(payload));
  await listen("navigate", (payload) => {
    const view = typeof payload === "string" ? payload : payload && payload.view;
    // Sent each time the pop-up opens: start without a keyboard cursor.
    state.cursorKey = null;
    if (view === "main" || view === "add") setView(view);
  });

  try {
    const snapshot = await invoke("get_snapshot", {});
    handleSnapshot(snapshot);
  } catch (error) {
    state.errors.banner = errorMessage(error);
    if (state.view === "main") renderMain();
  }

  document.addEventListener("visibilitychange", () => {
    if (!document.hidden && state.undrawn) drawSnapshot();
  });
  setInterval(() => {
    if (!document.hidden) updateAge();
  }, 1000);
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", boot, { once: true });
} else {
  boot();
}
