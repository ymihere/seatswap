// The Overview page (R13 Overview, O-2): the six tiles, the range bar and its
// legend, Each week (with click-to-select), What stands out, and the selected
// week detail on the right. Formats and draws the Rust `Overview` struct;
// nothing is computed from other figures except a percent or ratio of two
// shown amounts.

import {
  accountName,
  accountNameText,
  clear,
  dateText,
  emptyLine,
  h,
  hoursText,
  isObject,
  kpi,
  plural,
  shortDate,
  showTokens,
  tokens,
  valueNode,
} from "../../common.js";

const BLOCKED_TIP =
  "the time the Claude account in use on a machine was at a limit, in the hours of the week you usually have agent work";

const PROJECT_COLORS = [
  "var(--focus)",
  "var(--warn)",
  "var(--pill-text)",
  "var(--muted)",
];

function hasCurrency(currency) {
  return typeof currency === "string" && /^[A-Z]{3}$/.test(currency);
}

function percentNode(part, whole, suffix, zeroReason) {
  if (typeof part !== "number" || typeof whole !== "number" || whole <= 0) {
    return h("span", { class: "stats-ov-muted", text: "—", title: zeroReason });
  }
  const text = `${Math.round((part / whole) * 100)} %${suffix ? ` ${suffix}` : ""}`;
  return h("span", { text });
}

function formatRatio(api, paid, currency) {
  if (
    !isObject(api) ||
    typeof api.api !== "number" ||
    !Number.isFinite(api.api) ||
    api.apiPartial === true ||
    api.apiMissing != null ||
    !hasCurrency(currency) ||
    (api.api > 0 && api.apiCurrency !== currency) ||
    typeof paid !== "number" ||
    paid <= 0
  ) {
    return null;
  }
  const ratio = api.api / paid;
  if (!Number.isFinite(ratio)) return null;
  return ratio >= 10 ? `${Math.round(ratio)} ×` : `${ratio.toFixed(1)} ×`;
}

function extraAmount(amount, env, opts) {
  const node = env.amount(amount, opts);
  if (!hasCurrency(env.currency)) return node;
  return h("span", {}, [document.createTextNode("+"), node]);
}

function joinNames(accounts, ids) {
  const names = ids.map((id) => accountNameText(accounts, id));
  if (names.length === 0) return "";
  if (names.length === 1) return names[0];
  return `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
}

function inclusiveEndDate(weekStartIso) {
  const ms = Date.parse(weekStartIso);
  if (Number.isNaN(ms)) throw new Error(`invalid week start date ${JSON.stringify(weekStartIso)}`);
  // Six days plus two hours from Monday 00:00 lands cleanly on Sunday in every
  // timezone and across spring-forward / fall-back DST transitions.
  return dateText(new Date(ms + 6 * 86400_000 + 2 * 3600_000).toISOString());
}

function defaultSelectedIndex(weeks) {
  for (let i = weeks.length - 1; i >= 0; i -= 1) {
    if (!weeks[i].running) return i;
  }
  return weeks.length - 1;
}

function maxExtraScale(weeks) {
  let scale = 1;
  for (const w of weeks) {
    const m = w.figures.money;
    if (m.paid > 0 && m.extra > 0) {
      scale = Math.max(scale, 1 + m.extra / m.paid);
    }
  }
  return scale;
}

function validateSplit(split, label) {
  if (!isObject(split)) throw new Error(`${label} is missing its money split`);
  for (const field of ["paid", "used", "expired", "open", "notRead", "extra"]) {
    if (typeof split[field] !== "number" || !Number.isFinite(split[field]) || split[field] < 0) {
      throw new Error(`${label}.${field} is invalid: ${JSON.stringify(split[field])}`);
    }
  }
}

function validateFigures(figures, label) {
  if (!isObject(figures)) throw new Error(`${label} is missing its figures`);
  validateSplit(figures.money, `${label}.money`);
  if (!isObject(figures.api)) throw new Error(`${label}.api is missing`);
  if (
    typeof figures.tokensOut !== "number" ||
    !Number.isFinite(figures.tokensOut) ||
    figures.tokensOut < 0
  ) {
    throw new Error(`${label}.tokensOut is invalid`);
  }
  if (
    typeof figures.blockedHours !== "number" ||
    !Number.isFinite(figures.blockedHours) ||
    figures.blockedHours < 0
  ) {
    throw new Error(`${label}.blockedHours is invalid`);
  }
}

function validateCell(cell, label) {
  if (!isObject(cell) || typeof cell.subscription !== "string" || cell.subscription === "") {
    throw new Error(`${label} is invalid`);
  }
  if (cell.state !== "finished" && cell.state !== "running" && cell.state !== "notRead") {
    throw new Error(`${label}.state is invalid: ${JSON.stringify(cell.state)}`);
  }
  if (cell.state === "notRead") {
    if (cell.usedPercent !== null) {
      throw new Error(`${label}.usedPercent must be null for notRead`);
    }
  } else if (
    typeof cell.usedPercent !== "number" ||
    !Number.isFinite(cell.usedPercent) ||
    cell.usedPercent < 0
  ) {
    throw new Error(`${label}.usedPercent is invalid: ${JSON.stringify(cell.usedPercent)}`);
  }
  if (
    typeof cell.extraPercent !== "number" ||
    !Number.isFinite(cell.extraPercent) ||
    cell.extraPercent < 0
  ) {
    throw new Error(`${label}.extraPercent is invalid: ${JSON.stringify(cell.extraPercent)}`);
  }
  if (cell.money !== null) {
    validateSplit(cell.money, `${label}.money`);
  }
}

function validateOverview(data) {
  if (!isObject(data)) throw new Error("stats_overview returned an unexpected reply");
  validateFigures(data.total, "overview.total");
  if (
    typeof data.subscriptions !== "number" ||
    !Number.isInteger(data.subscriptions) ||
    data.subscriptions < 0
  ) {
    throw new Error("overview.subscriptions is invalid");
  }
  if (!Array.isArray(data.weeks)) throw new Error("overview.weeks is missing");
  for (const [index, w] of data.weeks.entries()) {
    if (
      !isObject(w) ||
      typeof w.week !== "string" ||
      typeof w.end !== "string" ||
      typeof w.running !== "boolean"
    ) {
      throw new Error(`overview.weeks[${index}] is invalid`);
    }
    validateFigures(w.figures, `overview.weeks[${index}].figures`);
    if (!Array.isArray(w.cells)) throw new Error(`overview.weeks[${index}].cells is missing`);
    for (const [ci, cell] of w.cells.entries()) {
      validateCell(cell, `overview.weeks[${index}].cells[${ci}]`);
    }
    if (!Array.isArray(w.monthWeeks)) {
      throw new Error(`overview.weeks[${index}].monthWeeks is missing`);
    }
    for (const [mi, mw] of w.monthWeeks.entries()) {
      if (
        !isObject(mw) ||
        typeof mw.subscription !== "string" ||
        mw.subscription === "" ||
        typeof mw.ends !== "string"
      ) {
        throw new Error(`overview.weeks[${index}].monthWeeks[${mi}] is invalid`);
      }
    }
    if (!Array.isArray(w.projects)) throw new Error(`overview.weeks[${index}].projects is missing`);
    for (const [pi, pair] of w.projects.entries()) {
      if (
        !Array.isArray(pair) ||
        pair.length !== 2 ||
        typeof pair[0] !== "string" ||
        typeof pair[1] !== "number" ||
        !Number.isFinite(pair[1]) ||
        pair[1] < 0 ||
        pair[1] > 100.01
      ) {
        throw new Error(`overview.weeks[${index}].projects[${pi}] is invalid`);
      }
    }
  }
  if (!Array.isArray(data.findings) || !data.findings.every((f) => typeof f === "string")) {
    throw new Error("overview.findings is invalid");
  }
  if (!Array.isArray(data.expiredMost) || !data.expiredMost.every((id) => typeof id === "string")) {
    throw new Error("overview.expiredMost is invalid");
  }
  if (
    data.blockedMost !== null &&
    (!Array.isArray(data.blockedMost) ||
      data.blockedMost.length !== 2 ||
      typeof data.blockedMost[0] !== "string" ||
      typeof data.blockedMost[1] !== "number" ||
      !Number.isFinite(data.blockedMost[1]) ||
      data.blockedMost[1] < 0)
  ) {
    throw new Error("overview.blockedMost is invalid");
  }
  if (!isObject(data.notes)) throw new Error("overview.notes is missing");
}

function buildTiles(data, env) {
  const { total, subscriptions, weeks, expiredMost, blockedMost } = data;
  const m = total.money;
  const paidSub = `${plural(subscriptions, "subscription", "subscriptions")} · ${env.rangeWords}`;
  const zeroRangeReason = "nothing paid in this range";

  const usedSubNodes = [percentNode(m.used, m.paid, "of paid", zeroRangeReason)];
  if (m.extra > 0) {
    usedSubNodes.push(document.createTextNode(" · "));
    usedSubNodes.push(extraAmount(m.extra, env));
    usedSubNodes.push(document.createTextNode(" extra"));
  }
  const usedSub = h("span", {}, usedSubNodes);

  const expSubNodes = [percentNode(m.expired, m.paid, "of paid", zeroRangeReason)];
  if (expiredMost.length > 0) {
    expSubNodes.push(
      document.createTextNode(` · most on ${joinNames(env.accounts, expiredMost)}`)
    );
  }
  const expSub = h("span", {}, expSubNodes);

  const ratio = formatRatio(total.api, m.paid, env.currency);
  const apiSub = ratio !== null ? `${ratio} what you paid` : "";

  const perWeek = weeks.length > 0 ? `${tokens(total.tokensOut / weeks.length)} a week` : "";

  const blockedSub =
    blockedMost !== null && blockedMost[1] > 0
      ? `${hoursText(blockedMost[1], { upTo: "h" })} of it in the week of ${shortDate(blockedMost[0])}`
      : "none in this range";

  const blockedTile = kpi(
    "Blocked",
    hoursText(total.blockedHours, { upTo: "h" }),
    blockedSub,
    BLOCKED_TIP
  );

  return h("div", { class: "hcard stats-ov-kpis" }, [
    h("div", { class: "stats-kpis" }, [
      kpi("Paid", env.amount(m.paid), paidSub),
      kpi("Used", env.amount(m.used), usedSub),
      kpi("Expired", env.amount(m.expired), expSub),
      kpi("API value", valueNode(total.api, "api"), apiSub),
      kpi("Output tokens", showTokens(h("span"), total.tokensOut), perWeek),
      blockedTile,
    ]),
  ]);
}

function legendDot(cls, label, amountEl, suffix) {
  const textNodes = [document.createTextNode(label), amountEl];
  if (suffix) textNodes.push(document.createTextNode(suffix));
  return h("span", { class: "stats-ov-lg" }, [
    h("i", { class: `stats-ov-dot ${cls}` }),
    h("span", {}, textNodes),
  ]);
}

function buildRangeBar(data, env) {
  const m = data.total.money;
  const legend = h("div", { class: "stats-ov-legend" }, [
    legendDot("stats-lg-u", "used ", env.amount(m.used)),
    legendDot("stats-lg-e", "expired ", env.amount(m.expired)),
  ]);
  if (m.open > 0) {
    legend.appendChild(legendDot("stats-lg-o", "still open ", env.amount(m.open)));
  }
  if (m.notRead > 0) {
    legend.appendChild(legendDot("stats-lg-q", "not read ", env.amount(m.notRead)));
  }
  if (m.extra > 0) {
    legend.appendChild(
      legendDot("stats-lg-x", "extra ", extraAmount(m.extra, env), ", outside paid")
    );
  }
  return h("div", { class: "hcard stats-ov-bar-card" }, [
    env.moneyBar(m, { big: true }),
    legend,
  ]);
}

function buildWeekDetail(week, env) {
  const m = week.figures.money;
  const subTitle = `${week.running ? "running · " : ""}${dateText(week.week)} – ${inclusiveEndDate(week.week)}`;
  const zeroWeekReason = "nothing paid in this week";

  const kpis = h("div", { class: "stats-ov-dkpis" }, [
    kpi("Paid", env.amount(m.paid), ""),
    kpi("Used", env.amount(m.used), percentNode(m.used, m.paid, "of paid", zeroWeekReason)),
    kpi("Expired", env.amount(m.expired), percentNode(m.expired, m.paid, "of paid", zeroWeekReason)),
  ]);

  // By subscription
  const subList = h("div", { class: "stats-ov-dsubs" });
  const cellExtraScale = Math.max(
    1,
    ...week.cells.map((c) =>
      c.money && c.money.paid > 0 && c.money.extra > 0 ? 1 + c.money.extra / c.money.paid : 1
    )
  );
  for (const cell of week.cells) {
    const chip = accountName(env.accounts, cell.subscription);
    const missingReason =
      typeof cell.moneyMissing === "string" && cell.moneyMissing !== ""
        ? cell.moneyMissing
        : "no monthly price set";

    if (cell.state === "notRead") {
      const priceNode = cell.money
        ? env.amount(cell.money.paid, { bare: true })
        : env.amount(null, { reason: missingReason });
      subList.appendChild(
        h("div", { class: "stats-ov-dsub stats-ov-dsub-note" }, [
          chip,
          h("span", { class: "stats-ov-tag stats-ov-tag-warn", text: "not read" }),
          h("span", { class: "stats-ov-num" }, [priceNode]),
          h("span", {
            class: "stats-ov-num stats-ov-muted",
            text: "—",
            title: "usage was not read; neither used nor expired",
          }),
        ])
      );
      continue;
    }

    const barEl = cell.money
      ? env.moneyBar(cell.money, { extraScale: cellExtraScale })
      : h("span", { class: "stats-ov-muted", text: "no price", title: missingReason });

    const pctChildren = [document.createTextNode(`${Math.round(cell.usedPercent)} %`)];
    if (cell.extraPercent > 0) {
      pctChildren.push(
        h("span", {
          class: "stats-ov-extra-pill",
          text: `+${Math.round(cell.extraPercent)}`,
        })
      );
    }

    const paidCell = cell.money
      ? env.amount(cell.money.paid, { bare: true })
      : env.amount(null, { reason: missingReason });

    let tailCell;
    if (!cell.money) {
      tailCell = env.amount(null, { reason: missingReason });
    } else if (cell.state === "running") {
      tailCell = h("span", { class: "stats-ov-tag stats-ov-tag-open", text: "open" });
    } else if (cell.money.expired > 0) {
      tailCell = h("span", { class: "stats-ov-exp-val" }, [
        env.amount(cell.money.expired, { bare: true }),
      ]);
    } else {
      tailCell = h("span", { class: "stats-ov-muted" }, [env.amount(0, { bare: true })]);
    }

    subList.appendChild(
      h("div", { class: "stats-ov-dsub" }, [
        chip,
        h("span", { class: "stats-ov-dbar" }, [barEl]),
        h("span", { class: "stats-ov-num stats-ov-pct" }, pctChildren),
        h("span", { class: "stats-ov-num" }, [paidCell]),
        h("span", { class: "stats-ov-num" }, [tailCell]),
      ])
    );
  }
  for (const mw of week.monthWeeks) {
    subList.appendChild(
      h("div", { class: "stats-ov-dsub stats-ov-dsub-month" }, [
        accountName(env.accounts, mw.subscription),
        h("span", {
          class: "stats-ov-muted",
          text: `monthly limit: counted in the week it ends, ${shortDate(mw.ends)}`,
        }),
      ])
    );
  }
  if (week.cells.length === 0 && week.monthWeeks.length === 0) {
    subList.appendChild(emptyLine("no subscriptions in this week"));
  }

  // Where the work went
  const projList = h("div", { class: "stats-ov-dprojs" });
  if (week.projects.length === 0) {
    projList.appendChild(emptyLine("no priced work in this week"));
  } else {
    week.projects.forEach(([name, share], idx) => {
      const color =
        name === "other" ? "var(--muted)" : PROJECT_COLORS[idx % (PROJECT_COLORS.length - 1)];
      const fill = h("i");
      fill.style.width = `${share.toFixed(2)}%`;
      fill.style.background = color;
      const shareLabel = `${Math.round(share)} % of this week's API value`;
      projList.appendChild(
        h("div", { class: "stats-ov-dproj", title: `${name} · ${shareLabel}` }, [
          h("span", { class: "stats-ov-dproj-name", text: name, title: name }),
          h("span", { class: "stats-ov-dproj-bar" }, [fill]),
          h("span", { class: "stats-ov-num", text: `${Math.round(share)} %`, title: shareLabel }),
        ])
      );
    });
  }

  // Bottom API value, Output, Blocked
  const ratio = formatRatio(week.figures.api, m.paid, env.currency);
  const apiNodes = [valueNode(week.figures.api, "api")];
  if (ratio !== null) {
    apiNodes.push(h("span", { class: "stats-ov-muted", text: ` · ${ratio} paid` }));
  }

  const footer = h("div", { class: "stats-ov-dfoot" }, [
    h("div", { class: "stats-ov-dfrow" }, [
      h("span", { class: "stats-ov-dflab", text: "API value" }),
      h("span", { class: "stats-ov-num" }, apiNodes),
    ]),
    h("div", { class: "stats-ov-dfrow" }, [
      h("span", { class: "stats-ov-dflab", text: "Output tokens" }),
      showTokens(h("span", { class: "stats-ov-num" }), week.figures.tokensOut),
    ]),
    h("div", { class: "stats-ov-dfrow" }, [
      h("span", { class: "stats-ov-dflab", text: "Blocked", title: BLOCKED_TIP }),
      h("span", {
        class: `stats-ov-num${week.figures.blockedHours > 0 ? "" : " stats-ov-muted"}`,
        text:
          week.figures.blockedHours > 0
            ? hoursText(week.figures.blockedHours, { upTo: "h" })
            : "–",
      }),
    ]),
  ]);

  const bySubLabel = hasCurrency(env.currency)
    ? `By subscription · money in ${env.currency}`
    : "By subscription";
  const head = h("div", { class: "stats-ov-dsub-head" }, [
    h("span"),
    h("span"),
    h("span", { class: "stats-ov-num", text: "Of its limit" }),
    h("span", { class: "stats-ov-num", text: "Paid" }),
    h("span", { class: "stats-ov-num", text: "Expired" }),
  ]);

  return [
    h("div", { class: "ch" }, [
      h("span", { class: "t", text: `Week of ${shortDate(week.week)}` }),
      h("span", { class: "s", text: subTitle }),
    ]),
    h("div", { class: "stats-ov-dbody" }, [
      kpis,
      h("div", { class: "stats-ov-section-lab", text: bySubLabel }),
      ...(week.cells.length > 0 ? [head] : []),
      subList,
      h("div", {
        class: "stats-ov-section-lab",
        text: "Where the work went · share of API value",
      }),
      projList,
      footer,
    ]),
  ];
}

export async function show(container, env) {
  const data = await env.call("stats_overview");
  validateOverview(data);
  env.notes(data.notes);

  const page = h("div", { class: "stats-overview" });
  page.appendChild(buildTiles(data, env));
  page.appendChild(buildRangeBar(data, env));

  const body = h("div", { class: "stats-ov-body" });
  const left = h("div", { class: "stats-ov-left" });
  const rightCard = h("div", { class: "hcard stats-ov-detail" });

  let selected = defaultSelectedIndex(data.weeks);
  const scale = maxExtraScale(data.weeks);
  const currencyNote = hasCurrency(env.currency)
    ? `money in ${env.currency} · click a week`
    : "click a week";

  const weeksCard = h("div", { class: "hcard stats-ov-weeks-card" });
  weeksCard.appendChild(
    h("div", { class: "ch" }, [
      h("span", { class: "t", text: "Each week" }),
      h("span", { class: "s", text: currencyNote }),
    ])
  );

  const rowEls = [];

  function paintSelection() {
    rowEls.forEach((el, idx) => {
      const isSel = idx === selected;
      el.classList.toggle("is-selected", isSel);
      el.setAttribute("aria-pressed", isSel ? "true" : "false");
    });
    clear(rightCard);
    if (selected >= 0 && selected < data.weeks.length) {
      for (const child of buildWeekDetail(data.weeks[selected], env)) {
        rightCard.appendChild(child);
      }
    } else {
      rightCard.appendChild(emptyLine("no weeks in this range"));
    }
  }

  if (data.weeks.length === 0) {
    weeksCard.appendChild(emptyLine("no weeks in this range"));
  } else {
    const headRow = h("div", { class: "stats-ov-row stats-ov-head" }, [
      h("span", { text: "Week of" }),
      h("span", { class: "stats-ov-num", text: "Paid" }),
      h("span", { text: "Of paid" }),
      h("span", { class: "stats-ov-num", text: "Used" }),
      h("span", { class: "stats-ov-num", text: "Expired" }),
      h("span", { class: "stats-ov-num", text: "Extra" }),
      h("span", { class: "stats-ov-num", text: "Output" }),
      h("span", { class: "stats-ov-num", text: "API value" }),
      h("span", { class: "stats-ov-num", text: "Blocked" }),
    ]);
    weeksCard.appendChild(headRow);

    const rowsWrap = h("div", {
      class: `stats-ov-rows${data.weeks.length > 13 ? " stats-ov-rows-scroll" : ""}`,
    });

    data.weeks.forEach((w, idx) => {
      const m = w.figures.money;
      const labelChildren = [document.createTextNode(shortDate(w.week))];
      if (w.running) {
        labelChildren.push(h("span", { class: "stats-ov-tag stats-ov-tag-open", text: "running" }));
      }
      const extraEl =
        m.extra > 0
          ? h("span", { class: "stats-ov-extra-text" }, [
              extraAmount(m.extra, env, { bare: true }),
            ])
          : h("span", { class: "stats-ov-muted", text: "–" });

      const blockedEl =
        w.figures.blockedHours > 0
          ? h("span", { text: hoursText(w.figures.blockedHours, { upTo: "h" }) })
          : h("span", { class: "stats-ov-muted", text: "–" });

      const rowBtn = h(
        "button",
        {
          type: "button",
          class: "stats-ov-row stats-ov-row-btn",
          onclick: () => {
            selected = idx;
            paintSelection();
          },
        },
        [
          h("span", { class: "stats-ov-week-label" }, labelChildren),
          h("span", { class: "stats-ov-num" }, [env.amount(m.paid, { bare: true })]),
          h("span", { class: "stats-ov-bar-cell" }, [env.moneyBar(m, { extraScale: scale })]),
          h("span", { class: "stats-ov-num" }, [
            percentNode(m.used, m.paid, "", "nothing paid in this week"),
          ]),
          h("span", { class: "stats-ov-num" }, [env.amount(m.expired, { bare: true })]),
          h("span", { class: "stats-ov-num" }, [extraEl]),
          showTokens(h("span", { class: "stats-ov-num" }), w.figures.tokensOut),
          h("span", { class: "stats-ov-num" }, [valueNode(w.figures.api, "api", env.currency)]),
          h("span", { class: "stats-ov-num" }, [blockedEl]),
        ]
      );
      rowEls.push(rowBtn);
      rowsWrap.appendChild(rowBtn);
    });
    weeksCard.appendChild(rowsWrap);

    // Total row
    const tm = data.total.money;
    const totalExtra =
      tm.extra > 0
        ? h("span", { class: "stats-ov-extra-text" }, [
            extraAmount(tm.extra, env, { bare: true }),
          ])
        : h("span", { class: "stats-ov-muted", text: "–" });
    const totalBlocked =
      data.total.blockedHours > 0
        ? h("span", { text: hoursText(data.total.blockedHours, { upTo: "h" }) })
        : h("span", { class: "stats-ov-muted", text: "–" });
    const totalLabel =
      data.weeks.length === 1
        ? data.weeks[0].running
          ? "This week"
          : "Last week"
        : `All ${data.weeks.length} weeks`;

    weeksCard.appendChild(
      h("div", { class: "stats-ov-row stats-ov-total" }, [
        h("span", { text: totalLabel }),
        h("span", { class: "stats-ov-num" }, [env.amount(tm.paid, { bare: true })]),
        h("span", { class: "stats-ov-bar-cell" }, [env.moneyBar(tm, { extraScale: scale })]),
        h("span", { class: "stats-ov-num" }, [
          percentNode(tm.used, tm.paid, "", "nothing paid in this range"),
        ]),
        h("span", { class: "stats-ov-num" }, [env.amount(tm.expired, { bare: true })]),
        h("span", { class: "stats-ov-num" }, [totalExtra]),
        showTokens(h("span", { class: "stats-ov-num" }), data.total.tokensOut),
        h("span", { class: "stats-ov-num" }, [valueNode(data.total.api, "api", env.currency)]),
        h("span", { class: "stats-ov-num" }, [totalBlocked]),
      ])
    );
  }

  // What stands out
  const findingsCard = h("div", { class: "hcard stats-ov-findings-card" });
  findingsCard.appendChild(
    h("div", { class: "ch" }, [h("span", { class: "t", text: "What stands out" })])
  );
  if (data.findings.length === 0) {
    findingsCard.appendChild(emptyLine("nothing stands out in this range"));
  } else {
    findingsCard.appendChild(
      h(
        "ul",
        { class: "stats-ov-findings" },
        data.findings.map((line) => h("li", { text: line }))
      )
    );
  }

  left.appendChild(weeksCard);
  left.appendChild(findingsCard);
  body.appendChild(left);
  body.appendChild(rightCard);
  page.appendChild(body);

  paintSelection();

  clear(container);
  container.appendChild(page);
}
