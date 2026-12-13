// The Activity page (R8, R9, R10, R13 Activity, A-2): six tiles, When the
// agents ran (heat map + blocked per weekday), Hosts / Models tabbed card, and
// Largest sessions. Formats and draws the Rust `ActivityPage` struct.

import {
  WEEKDAYS,
  clear,
  dateTimeText,
  emptyLine,
  h,
  hoursText,
  isObject,
  kpi,
  modelName,
  pad,
  percentText,
  sessionName,
  showTokens,
  tokens,
  valueNode,
} from "../../common.js";
import { heat } from "../../charts.js";

const BLOCKED_TIP =
  "the time the Claude account in use on a machine was at a limit, in the hours of the week you usually have agent work";

const HOURS_WORK_TIP = "an hour in which a model wrote output tokens on a host";

function hasCurrency(currency) {
  return typeof currency === "string" && /^[A-Z]{3}$/.test(currency);
}

function joinWeekdays(indices) {
  const names = indices.map((idx) => {
    if (!Number.isInteger(idx) || idx < 0 || idx >= WEEKDAYS.length) {
      throw new Error(`invalid weekday index ${JSON.stringify(idx)}`);
    }
    return WEEKDAYS[idx];
  });
  if (names.length === 0) return "";
  if (names.length === 1) return names[0];
  if (names.length === 2) return `${names[0]} and ${names[1]}`;
  return `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
}

function perWeekCount(count, weeks) {
  const rate = count / weeks;
  if (rate >= 10 || Number.isInteger(rate)) return `${Math.round(rate)} a week`;
  return `${rate.toFixed(1)} a week`;
}

function validateActivity(data) {
  if (!isObject(data)) throw new Error("stats_activity returned an unexpected reply");
  if (!isObject(data.tiles) || !isObject(data.tiles.figures)) {
    throw new Error("activity.tiles is missing");
  }
  const fig = data.tiles.figures;
  if (
    typeof fig.tokensOut !== "number" ||
    !Number.isFinite(fig.tokensOut) ||
    fig.tokensOut < 0 ||
    typeof fig.blockedHours !== "number" ||
    !Number.isFinite(fig.blockedHours) ||
    fig.blockedHours < 0 ||
    !isObject(fig.api)
  ) {
    throw new Error("activity.tiles.figures is invalid");
  }
  if (
    typeof data.tiles.sessions !== "number" ||
    !Number.isFinite(data.tiles.sessions) ||
    data.tiles.sessions < 0
  ) {
    throw new Error("activity.tiles.sessions is invalid");
  }
  if (data.tiles.busiestHost !== null) {
    const bh = data.tiles.busiestHost;
    if (
      !isObject(bh) ||
      typeof bh.host !== "string" ||
      bh.host === "" ||
      typeof bh.hours !== "number" ||
      !Number.isFinite(bh.hours) ||
      bh.hours < 0 ||
      typeof bh.of !== "number" ||
      !Number.isFinite(bh.of) ||
      bh.of < 0
    ) {
      throw new Error("activity.tiles.busiestHost is invalid");
    }
  }
  if (data.tiles.busiestHour !== null) {
    const bh = data.tiles.busiestHour;
    if (
      !Array.isArray(bh) ||
      bh.length !== 2 ||
      typeof bh[0] !== "string" ||
      typeof bh[1] !== "number" ||
      !Number.isFinite(bh[1]) ||
      bh[1] < 0
    ) {
      throw new Error("activity.tiles.busiestHour is invalid");
    }
  }
  if (!Array.isArray(data.tiles.blockedMost)) {
    throw new Error("activity.tiles.blockedMost is missing");
  }
  if (!Number.isInteger(data.weeks) || data.weeks < 0) {
    throw new Error(`activity.weeks is invalid: ${JSON.stringify(data.weeks)}`);
  }
  if (
    !Array.isArray(data.heat) ||
    data.heat.length !== 168 ||
    !data.heat.every((v) => typeof v === "number" && Number.isFinite(v) && v >= 0)
  ) {
    throw new Error("activity.heat must have 168 non-negative numbers");
  }
  if (!Number.isInteger(data.emptyHours) || data.emptyHours < 0 || data.emptyHours > 168) {
    throw new Error(`activity.emptyHours is invalid: ${JSON.stringify(data.emptyHours)}`);
  }
  if (
    !Array.isArray(data.blockedByWeekday) ||
    data.blockedByWeekday.length !== 7 ||
    !data.blockedByWeekday.every(
      (v) => v === null || (typeof v === "number" && Number.isFinite(v) && v >= 0)
    )
  ) {
    throw new Error("activity.blockedByWeekday must have 7 numbers or nulls");
  }
  if (!Array.isArray(data.hosts)) throw new Error("activity.hosts is missing");
  for (const [i, row] of data.hosts.entries()) {
    if (
      !isObject(row) ||
      typeof row.host !== "string" ||
      row.host === "" ||
      typeof row.hours !== "number" ||
      !Number.isFinite(row.hours) ||
      row.hours < 0 ||
      typeof row.tokensOut !== "number" ||
      !Number.isFinite(row.tokensOut) ||
      row.tokensOut < 0 ||
      !isObject(row.api) ||
      !isObject(row.last7)
    ) {
      throw new Error(`activity.hosts[${i}] is invalid`);
    }
    for (const key of ["work", "on", "off", "unknown"]) {
      const v = row.last7[key];
      if (typeof v !== "number" || !Number.isFinite(v) || v < 0) {
        throw new Error(`activity.hosts[${i}].last7.${key} is invalid`);
      }
    }
  }
  if (!Array.isArray(data.models)) throw new Error("activity.models is missing");
  for (const [i, m] of data.models.entries()) {
    if (
      !isObject(m) ||
      typeof m.model !== "string" ||
      m.model === "" ||
      typeof m.tokensOut !== "number" ||
      !Number.isFinite(m.tokensOut) ||
      m.tokensOut < 0 ||
      typeof m.share !== "number" ||
      !Number.isFinite(m.share) ||
      m.share < 0
    ) {
      throw new Error(`activity.models[${i}] is invalid`);
    }
  }
  if (!Array.isArray(data.largest)) throw new Error("activity.largest is missing");
  for (const [i, s] of data.largest.entries()) {
    if (
      !isObject(s) ||
      typeof s.label !== "string" ||
      s.label === "" ||
      typeof s.project !== "string" ||
      typeof s.host !== "string" ||
      typeof s.workedHours !== "number" ||
      !Number.isFinite(s.workedHours) ||
      s.workedHours < 0 ||
      !isObject(s.tokens) ||
      typeof s.tokens.out !== "number" ||
      !Number.isFinite(s.tokens.out) ||
      s.tokens.out < 0 ||
      !isObject(s.values)
    ) {
      throw new Error(`activity.largest[${i}] is invalid`);
    }
    if (
      s.agents !== null &&
      (!Number.isInteger(s.agents) || s.agents < 0)
    ) {
      throw new Error(`activity.largest[${i}].agents is invalid`);
    }
  }
  if (!isObject(data.notes)) throw new Error("activity.notes is missing");
}

function buildTiles(data, env) {
  const { tiles, weeks } = data;
  const fig = tiles.figures;

  // 1. Output tokens
  const outTile = kpi(
    "Output tokens",
    showTokens(h("span"), fig.tokensOut),
    weeks > 0 ? `${tokens(Math.round(fig.tokensOut / weeks))} a week` : ""
  );

  // 2. Sessions
  const sessTile = kpi(
    "Sessions",
    String(tiles.sessions),
    weeks > 0 ? perWeekCount(tiles.sessions, weeks) : ""
  );

  // 3. Hours with agent work
  let hoursValue;
  let hoursSub;
  if (tiles.busiestHost !== null && tiles.busiestHost.of > 0) {
    const pct = Math.round((tiles.busiestHost.hours / tiles.busiestHost.of) * 100);
    hoursValue = `${pct} %`;
    hoursSub = `${tiles.busiestHost.hours} of ${tiles.busiestHost.of} h on ${tiles.busiestHost.host}`;
  } else {
    hoursValue = h("span", {
      class: "stats-act-muted",
      text: "—",
      title: "no host had agent work in this range",
    });
    hoursSub = "";
  }
  const hoursTile = kpi("Hours with agent work", hoursValue, hoursSub, HOURS_WORK_TIP);

  // 4. Busiest hour
  let peakTile;
  if (tiles.busiestHour !== null) {
    const [peakTime, peakOut] = tiles.busiestHour;
    peakTile = kpi(
      "Busiest hour",
      showTokens(h("span"), peakOut),
      "output tokens in one hour",
      `${dateTimeText(peakTime)} · ${tokens(peakOut)} output tokens`
    );
  } else {
    peakTile = kpi(
      "Busiest hour",
      h("span", {
        class: "stats-act-muted",
        text: "—",
        title: "no output tokens in this range",
      }),
      "output tokens in one hour"
    );
  }

  // 5. Blocked
  const blockedSub =
    fig.blockedHours > 0 && tiles.blockedMost.length > 0
      ? `most on ${joinWeekdays(tiles.blockedMost)}`
      : "none in this range";
  const blockedTile = kpi(
    "Blocked",
    hoursText(fig.blockedHours, { upTo: "h" }),
    blockedSub,
    BLOCKED_TIP
  );

  // 6. API value
  let apiSub = "";
  const apiUsable =
    weeks > 0 &&
    typeof fig.api.api === "number" &&
    Number.isFinite(fig.api.api) &&
    fig.api.api >= 0 &&
    !(fig.api.apiMissing && !fig.api.apiPartial);
  if (apiUsable && hasCurrency(fig.api.apiCurrency)) {
    const perWeek = fig.api.api / weeks;
    const perWeekNode =
      fig.api.apiCurrency === env.currency
        ? env.amount(perWeek)
        : env.amount(perWeek, { currency: fig.api.apiCurrency });
    const prefix = fig.api.apiPartial ? "≥ " : "";
    const subProps =
      fig.api.apiPartial && fig.api.apiMissing
        ? { title: `at least: ${fig.api.apiMissing}` }
        : {};
    apiSub = h("span", subProps, [
      ...(prefix ? [document.createTextNode(prefix)] : []),
      perWeekNode,
      document.createTextNode(" a week"),
    ]);
  }
  const apiTile = kpi("API value", valueNode(fig.api, "api"), apiSub);

  return h("div", { class: "hcard stats-act-kpis-card" }, [
    h("div", { class: "stats-kpis" }, [
      outTile,
      sessTile,
      hoursTile,
      peakTile,
      blockedTile,
      apiTile,
    ]),
  ]);
}

function buildHeatCard(data, env) {
  const card = h("div", { class: "hcard stats-act-heat-card" });
  card.appendChild(
    h("div", { class: "ch" }, [
      h("span", { class: "t", text: "When the agents ran" }),
      h("span", {
        class: "s",
        text: `output tokens by weekday and hour, average of ${env.rangeWords}`,
      }),
    ])
  );

  const rightRows = data.blockedByWeekday.map((value, day) => {
    const name = WEEKDAYS[day];
    if (value === null) {
      return {
        text: "—",
        tip: `${name} | this weekday has not begun in this range`,
      };
    }
    if (value === 0) {
      return {
        text: "–",
        tip: `${name} | no blocked time on this weekday`,
      };
    }
    const text = hoursText(value, { upTo: "h" });
    return {
      text,
      className: "chart-heat-right-bad",
      tip: `${name} | ${text} blocked per week, on average`,
    };
  });

  const heatChart = heat({
    rows: 7,
    cols: 24,
    values: data.heat,
    tip: (row, col, value) => {
      const label = `${WEEKDAYS[row]} ${pad(col)}:00`;
      if (!Number.isFinite(value) || value <= 0) {
        return `${label} | no output tokens in this hour`;
      }
      if (value < 1) {
        return `${label} | < 1 output token in this hour, on average`;
      }
      return `${label} | ${tokens(Math.round(value))} output tokens in this hour, on average`;
    },
    right: {
      head: "blocked",
      headTip:
        "Blocked | time on that weekday in which the Claude account in use on a machine was at a limit, per week",
      rows: rightRows,
    },
  });

  const swatches = h(
    "span",
    { class: "stats-act-heat-swatches", "aria-hidden": "true" },
    [5, 30, 55, 80, 100].map((v) =>
      h("i", { class: "chart-heat-tone", style: { "--chart-heat-strength": `${v}%` } })
    )
  );
  const emptyText =
    data.emptyHours === 0
      ? "no hour of the week is empty"
      : `${data.emptyHours} of 168 hours of the week ${data.emptyHours === 1 ? "is" : "are"} empty`;

  const foot = h("div", { class: "stats-act-heat-foot" }, [
    h("span", { class: "stats-act-heat-legend" }, [
      h("span", { text: "fewer" }),
      swatches,
      h("span", { text: "more output tokens" }),
    ]),
    h("span", { class: "stats-act-muted", text: emptyText }),
  ]);

  card.appendChild(h("div", { class: "stats-act-heat-body" }, [heatChart, foot]));
  return card;
}

function buildLast7Strip(hostRow) {
  const l = hostRow.last7;
  const total = l.work + l.on + l.off + l.unknown;
  const bar = h("span", { class: "stats-act-l7-bar" });
  if (total > 0) {
    const parts = [
      { key: "work", hours: l.work, cls: "stats-act-l7-work", label: "with agent work" },
      { key: "on", hours: l.on, cls: "stats-act-l7-on", label: "on, no agent work" },
      { key: "off", hours: l.off, cls: "stats-act-l7-off", label: "off" },
      { key: "unknown", hours: l.unknown, cls: "stats-act-l7-unknown", label: "not known" },
    ];
    for (const part of parts) {
      if (part.hours <= 0) continue;
      bar.appendChild(
        h("i", {
          class: part.cls,
          style: { width: `${(part.hours / total) * 100}%` },
          title: `${hostRow.host}: ${hoursText(part.hours, { upTo: "h" })} ${part.label}`,
        })
      );
    }
  }

  const summaryParts = [`${l.work} work`, `${l.on} on`, `${l.off} off`];
  if (l.unknown > 0) summaryParts.push(`${l.unknown} not known`);
  const summary = summaryParts.join(" · ");

  return h("div", { class: "stats-act-l7-row" }, [
    h("span", { class: "stats-act-tr", text: hostRow.host, title: hostRow.host }),
    bar,
    h("span", { class: "stats-act-num stats-act-muted stats-act-l7-sum", text: summary, title: summary }),
  ]);
}

function buildHostsModelsCard(data, env) {
  const card = h("div", { class: "hcard stats-act-hm-card" });
  let activeTab = "hosts";

  const tabBar = h("div", {
    class: "stats-tabs stats-mode",
    role: "tablist",
    "aria-label": "Hosts and models",
  });
  const hostsBtn = h(
    "button",
    {
      type: "button",
      class: "stats-tab",
      role: "tab",
      onclick: () => {
        activeTab = "hosts";
        paintPanel();
      },
    },
    "Hosts"
  );
  const modelsBtn = h(
    "button",
    {
      type: "button",
      class: "stats-tab",
      role: "tab",
      onclick: () => {
        activeTab = "models";
        paintPanel();
      },
    },
    "Models"
  );
  tabBar.appendChild(hostsBtn);
  tabBar.appendChild(modelsBtn);

  card.appendChild(
    h("div", { class: "ch stats-act-hm-head" }, [
      tabBar,
      h("span", { class: "s", text: "where and with what the tokens were written" }),
    ])
  );

  const panelHost = h("div", { class: "stats-act-hm-body", role: "tabpanel" });
  card.appendChild(panelHost);

  function renderHosts() {
    if (data.hosts.length === 0) {
      return [emptyLine("no host recorded in this range")];
    }
    const apiHead = hasCurrency(env.currency) ? `API ${env.currency}` : "API value";
    const table = h("div", { class: "stats-act-table" }, [
      h("div", { class: "stats-act-host-row stats-act-head" }, [
        h("span", { text: "Host" }),
        h("span", { class: "stats-act-num", text: "Hours", title: HOURS_WORK_TIP }),
        h("span", { class: "stats-act-num", text: "Output" }),
        h("span", { class: "stats-act-num", text: apiHead }),
      ]),
      ...data.hosts.map((row) =>
        h("div", { class: "stats-act-host-row" }, [
          h("span", { class: "stats-act-tr", text: row.host, title: row.host }),
          h("span", {
            class: "stats-act-num",
            text: hoursText(row.hours, { upTo: "h" }),
            title: `${hoursText(row.hours, { upTo: "h" })} with agent work`,
          }),
          showTokens(h("span", { class: "stats-act-num" }), row.tokensOut),
          h("span", { class: "stats-act-num" }, [valueNode(row.api, "api", env.currency)]),
        ])
      ),
    ]);

    const last7 = h("div", { class: "stats-act-l7" }, [
      h("div", { class: "stats-act-section-lab", text: "The last 7 days, hours" }),
      ...data.hosts.map((row) => buildLast7Strip(row)),
    ]);

    return [table, last7];
  }

  function renderModels() {
    if (data.models.length === 0) {
      return [emptyLine("no model output in this range")];
    }
    const visible = data.models.slice(0, 5).map((m) => ({
      name: modelName(m.model),
      tip: m.model,
      share: m.share,
      tokensOut: m.tokensOut,
    }));
    if (data.models.length > 5) {
      const rest = data.models.slice(5);
      const restShare = rest.reduce((sum, m) => sum + m.share, 0);
      const restTokens = rest.reduce((sum, m) => sum + m.tokensOut, 0);
      visible.push({
        name: `${rest.length} ${rest.length === 1 ? "other" : "others"}`,
        tip: rest.map((m) => `${modelName(m.model)} (${percentText(m.share)})`).join(", "),
        share: restShare,
        tokensOut: restTokens,
        muted: true,
      });
    }

    const table = h("div", { class: "stats-act-table" }, [
      h("div", { class: "stats-act-model-row stats-act-head" }, [
        h("span", { text: "Model" }),
        h("span"),
        h("span", { class: "stats-act-num", text: "Share", title: "share of output tokens" }),
        h("span", { class: "stats-act-num", text: "Output" }),
      ]),
      ...visible.map((row) =>
        h("div", { class: "stats-act-model-row" }, [
          h("span", {
            class: `stats-act-tr${row.muted ? " stats-act-muted" : ""}`,
            text: row.name,
            title: row.tip,
          }),
          h("span", { class: "stats-ubar" }, [
            h("i", { style: { width: `${row.share}%` } }),
          ]),
          h("span", { class: "stats-act-num", text: percentText(row.share) }),
          showTokens(h("span", { class: "stats-act-num" }), row.tokensOut),
        ])
      ),
    ]);
    return [table];
  }

  function paintPanel() {
    const isHosts = activeTab === "hosts";
    hostsBtn.classList.toggle("stats-tab-on", isHosts);
    hostsBtn.setAttribute("aria-selected", isHosts ? "true" : "false");
    modelsBtn.classList.toggle("stats-tab-on", !isHosts);
    modelsBtn.setAttribute("aria-selected", !isHosts ? "true" : "false");
    clear(panelHost);
    for (const node of isHosts ? renderHosts() : renderModels()) {
      panelHost.appendChild(node);
    }
  }

  paintPanel();
  return card;
}

function buildLargestCard(data, env) {
  const card = h("div", { class: "hcard stats-act-largest-card" });
  const subParts = [`by output tokens, in ${env.rangeWords}`];
  if (hasCurrency(env.currency)) subParts.push(`API value in ${env.currency}`);
  card.appendChild(
    h("div", { class: "ch" }, [
      h("span", { class: "t", text: "Largest sessions" }),
      h("span", { class: "s", text: subParts.join(" · ") }),
    ])
  );

  if (data.largest.length === 0) {
    card.appendChild(emptyLine("no session in the range"));
    return card;
  }

  const apiHead = hasCurrency(env.currency) ? `API ${env.currency}` : "API value";
  const table = h("div", { class: "stats-act-table" }, [
    h("div", { class: "stats-act-sess-row stats-act-head" }, [
      h("span", { text: "Session" }),
      h("span", { text: "Project" }),
      h("span", { text: "Host" }),
      h("span", {
        class: "stats-act-num",
        text: "Hours",
        title: "Hours with agent work: hours in which this session wrote output tokens",
      }),
      h("span", { class: "stats-act-num", text: "Output" }),
      h("span", { class: "stats-act-num", text: apiHead }),
      h("span", { class: "stats-act-num", text: "Agents" }),
    ]),
    ...data.largest.map((sess) => {
      const hrs = hoursText(sess.workedHours, { upTo: "h" });
      const agentsEl =
        sess.agents !== null
          ? h("span", { class: "stats-act-num", text: String(sess.agents) })
          : h("span", {
              class: "stats-act-num stats-act-muted",
              text: "—",
              title: "the session is still running: its agents are counted when it ends",
            });
      return h("div", { class: "stats-act-sess-row" }, [
        h("span", { class: "stats-act-tr" }, sessionName(sess)),
        h("span", {
          class: "stats-act-tr stats-act-muted",
          text: sess.project,
          title: sess.project,
        }),
        h("span", {
          class: "stats-act-tr stats-act-muted",
          text: sess.host,
          title: sess.host,
        }),
        h("span", {
          class: "stats-act-num",
          text: hrs,
          title: `${hrs} with agent work`,
        }),
        showTokens(h("span", { class: "stats-act-num" }), sess.tokens.out),
        h("span", { class: "stats-act-num" }, [valueNode(sess.values, "api", env.currency)]),
        agentsEl,
      ]);
    }),
  ]);
  card.appendChild(table);
  return card;
}

export async function show(container, env) {
  const data = await env.call("stats_activity");
  validateActivity(data);
  env.notes(data.notes);

  const page = h("div", { class: "stats-activity" }, [
    buildTiles(data, env),
    h("div", { class: "stats-act-mid" }, [
      buildHeatCard(data, env),
      buildHostsModelsCard(data, env),
    ]),
    buildLargestCard(data, env),
  ]);

  clear(container);
  container.appendChild(page);
}
