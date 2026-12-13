// The Subscriptions page (R13 Subscriptions, S-2): Each subscription, Week by
// week, and the selected subscription detail on the right. Formats and draws
// the Rust `SubscriptionsPage` struct; nothing is computed from other figures
// except a percent of two shown amounts.

import {
  accountName,
  accountNameText,
  accountView,
  clear,
  dateTimeText,
  emptyLine,
  h,
  hoursText,
  isObject,
  kpi,
  shortDate,
  tokens,
  valueNode,
} from "../../common.js";

const COMPANY_NAMES = {
  anthropic: "Claude",
  openai: "OpenAI",
  ollama: "Ollama",
  google: "Google",
};

function hasCurrency(currency) {
  return typeof currency === "string" && /^[A-Z]{3}$/.test(currency);
}

function percentNode(part, whole, suffix, zeroReason) {
  if (typeof part !== "number" || typeof whole !== "number" || whole <= 0) {
    return h("span", { class: "stats-sub-muted", text: "—", title: zeroReason });
  }
  const text = `${Math.round((part / whole) * 100)} %${suffix ? ` ${suffix}` : ""}`;
  return h("span", { text });
}

function extraAmount(amount, env, opts) {
  const node = env.amount(amount, opts);
  if (!hasCurrency(env.currency)) return node;
  return h("span", {}, [document.createTextNode("+"), node]);
}

function formatTimes(value) {
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) return null;
  return value >= 10 ? `${Math.round(value)} ×` : `${value.toFixed(1)} ×`;
}

function validateSplit(split, label) {
  if (!isObject(split)) throw new Error(`${label} is missing its money split`);
  for (const field of ["paid", "used", "expired", "open", "notRead", "extra"]) {
    if (typeof split[field] !== "number" || !Number.isFinite(split[field]) || split[field] < 0) {
      throw new Error(`${label}.${field} is invalid: ${JSON.stringify(split[field])}`);
    }
  }
}

function validateCell(cell, label) {
  if (!isObject(cell) || typeof cell.subscription !== "string" || cell.subscription === "") {
    throw new Error(`${label} is invalid`);
  }
  if (cell.span !== "week" && cell.span !== "month") {
    throw new Error(`${label}.span is invalid: ${JSON.stringify(cell.span)}`);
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
    throw new Error(`${label}.usedPercent is invalid`);
  }
  if (
    typeof cell.extraPercent !== "number" ||
    !Number.isFinite(cell.extraPercent) ||
    cell.extraPercent < 0
  ) {
    throw new Error(`${label}.extraPercent is invalid`);
  }
  if (cell.money !== null) validateSplit(cell.money, `${label}.money`);
  if (!Array.isArray(cell.windows)) throw new Error(`${label}.windows is missing`);
  for (const [wi, win] of cell.windows.entries()) {
    if (
      !isObject(win) ||
      typeof win.end !== "string" ||
      typeof win.used !== "number" ||
      !Number.isFinite(win.used) ||
      win.used < 0 ||
      typeof win.running !== "boolean" ||
      typeof win.reset !== "boolean"
    ) {
      throw new Error(`${label}.windows[${wi}] is invalid`);
    }
  }
}

function validateGridCell(entry, label) {
  if (entry === "none") return;
  if (!isObject(entry)) throw new Error(`${label} is invalid`);
  if (Object.prototype.hasOwnProperty.call(entry, "month")) {
    if (!isObject(entry.month) || typeof entry.month.ends !== "string") {
      throw new Error(`${label}.month is invalid`);
    }
    return;
  }
  if (Object.prototype.hasOwnProperty.call(entry, "cell")) {
    validateCell(entry.cell, `${label}.cell`);
    return;
  }
  throw new Error(`${label} has unknown grid variant`);
}

function validateSubscriptions(data) {
  if (!isObject(data)) throw new Error("stats_subscriptions returned an unexpected reply");
  if (!Array.isArray(data.weeks) || !data.weeks.every((w) => typeof w === "string")) {
    throw new Error("subscriptions.weeks is invalid");
  }
  if (data.runningWeek !== null && typeof data.runningWeek !== "string") {
    throw new Error("subscriptions.runningWeek is invalid");
  }
  if (!Array.isArray(data.rows)) throw new Error("subscriptions.rows is missing");
  for (const [index, row] of data.rows.entries()) {
    if (
      !isObject(row) ||
      typeof row.id !== "string" ||
      row.id === "" ||
      typeof row.company !== "string"
    ) {
      throw new Error(`subscriptions.rows[${index}] is invalid`);
    }
    if (
      row.priceMonth !== null &&
      (typeof row.priceMonth !== "number" || !Number.isFinite(row.priceMonth) || row.priceMonth < 0)
    ) {
      throw new Error(`subscriptions.rows[${index}].priceMonth is invalid`);
    }
    if (row.money !== null) validateSplit(row.money, `subscriptions.rows[${index}].money`);
    if (row.api !== null && !isObject(row.api)) {
      throw new Error(`subscriptions.rows[${index}].api is invalid`);
    }
    if (
      row.timesPaid !== null &&
      (typeof row.timesPaid !== "number" || !Number.isFinite(row.timesPaid) || row.timesPaid < 0)
    ) {
      throw new Error(`subscriptions.rows[${index}].timesPaid is invalid`);
    }
    if (!Array.isArray(row.grid) || row.grid.length !== data.weeks.length) {
      throw new Error(`subscriptions.rows[${index}].grid length does not match weeks`);
    }
    row.grid.forEach((cell, ci) =>
      validateGridCell(cell, `subscriptions.rows[${index}].grid[${ci}]`)
    );
    if (row.now !== null) {
      if (
        !isObject(row.now) ||
        typeof row.now.usedPercent !== "number" ||
        !Number.isFinite(row.now.usedPercent) ||
        row.now.usedPercent < 0 ||
        typeof row.now.resetsAt !== "string"
      ) {
        throw new Error(`subscriptions.rows[${index}].now is invalid`);
      }
    }
    if (row.notReadSince !== null && typeof row.notReadSince !== "string") {
      throw new Error(`subscriptions.rows[${index}].notReadSince is invalid`);
    }
    if (row.fullWeek !== null) {
      if (
        !isObject(row.fullWeek) ||
        typeof row.fullWeek.tokens !== "number" ||
        !Number.isFinite(row.fullWeek.tokens) ||
        row.fullWeek.tokens < 0 ||
        typeof row.fullWeek.basisHours !== "number" ||
        !Number.isFinite(row.fullWeek.basisHours) ||
        row.fullWeek.basisHours < 0
      ) {
        throw new Error(`subscriptions.rows[${index}].fullWeek is invalid`);
      }
    } else if (typeof row.fullWeekMissing !== "string" || row.fullWeekMissing === "") {
      throw new Error(`subscriptions.rows[${index}].fullWeekMissing is missing`);
    }
  }
  if (data.unknown !== null && !isObject(data.unknown)) {
    throw new Error("subscriptions.unknown is invalid");
  }
  if (!isObject(data.total)) throw new Error("subscriptions.total is missing");
  if (
    typeof data.total.priceMonth !== "number" ||
    !Number.isFinite(data.total.priceMonth) ||
    data.total.priceMonth < 0
  ) {
    throw new Error("subscriptions.total.priceMonth is invalid");
  }
  validateSplit(data.total.money, "subscriptions.total.money");
  if (!isObject(data.total.api)) throw new Error("subscriptions.total.api is missing");
  if (
    data.total.timesPaid !== null &&
    (typeof data.total.timesPaid !== "number" ||
      !Number.isFinite(data.total.timesPaid) ||
      data.total.timesPaid < 0)
  ) {
    throw new Error("subscriptions.total.timesPaid is invalid");
  }
  if (!isObject(data.notes)) throw new Error("subscriptions.notes is missing");
}

function firstMonthEntry(grid) {
  for (const item of grid) {
    if (isObject(item) && Object.prototype.hasOwnProperty.call(item, "month")) {
      return item.month;
    }
  }
  return null;
}

function firstCellMissing(grid) {
  for (const item of grid) {
    if (
      isObject(item) &&
      Object.prototype.hasOwnProperty.call(item, "cell") &&
      typeof item.cell.moneyMissing === "string" &&
      item.cell.moneyMissing !== ""
    ) {
      return item.cell.moneyMissing;
    }
  }
  return null;
}

function hasAnyGridCell(grid) {
  return grid.some((g) => isObject(g) && Object.prototype.hasOwnProperty.call(g, "cell"));
}

function noPriceNode(id) {
  return h("span", { class: "stats-sub-no-price" }, [
    document.createTextNode("· no price yet · "),
    h("a", {
      href: `#settings/accounts?${id}`,
      class: "stats-sub-set-price",
      text: "set it",
      title: "Enter the monthly price in Settings → Accounts",
      onclick: (event) => event.stopPropagation(),
    }),
  ]);
}

function planPriceNode(row, env, { withPeriod = false } = {}) {
  const planName = row.plan || COMPANY_NAMES[row.company] || row.company;
  if (row.priceMonth === null) {
    return h("span", { class: "stats-sub-plan" }, [
      h("span", { class: "stats-sub-plan-name", text: planName, title: row.planNote || planName }),
      noPriceNode(row.id),
    ]);
  }
  const priceChildren = [document.createTextNode("· "), env.amount(row.priceMonth)];
  if (withPeriod) priceChildren.push(document.createTextNode(" a month"));
  const node = h("span", { class: "stats-sub-plan" }, [
    h("span", { class: "stats-sub-plan-name", text: planName }),
    h("span", { class: "stats-sub-muted stats-sub-plan-price" }, priceChildren),
  ]);
  if (row.planNote) node.title = row.planNote;
  return node;
}

function maxExtraScale(rows, totalMoney) {
  let scale = 1;
  const check = (m) => {
    if (m && m.paid > 0 && m.extra > 0) {
      scale = Math.max(scale, 1 + m.extra / m.paid);
    }
  };
  for (const row of rows) check(row.money);
  check(totalMoney);
  return scale;
}

function timesNode(timesPaid, reason) {
  const text = formatTimes(timesPaid);
  if (text !== null) return h("span", { text });
  return h("span", { class: "stats-sub-muted", text: "—", title: reason });
}

function rowMissingReason(row) {
  if (row.priceMonth === null) return "no monthly price set";
  const cellMissing = firstCellMissing(row.grid);
  if (cellMissing !== null) return cellMissing;
  const month = firstMonthEntry(row.grid);
  if (month !== null) {
    return `monthly limit: counted in the week it ends, ${shortDate(month.ends)}`;
  }
  if (row.money === null) return "no usage reading yet";
  return "nothing paid in this range";
}

function rowTimesReason(row, currency) {
  if (row.api === null) return "seatswap does not record this provider's work";
  if (row.priceMonth === null) return "no monthly price set";
  if (row.money === null || row.money.paid <= 0) return rowMissingReason(row);
  if (row.api.apiPartial || row.api.api === null) {
    return row.api.apiMissing || "API value is partial";
  }
  if (hasCurrency(currency) && row.api.apiCurrency && row.api.apiCurrency !== currency) {
    return `API value is in ${row.api.apiCurrency}, not ${currency}`;
  }
  return "not available";
}

function totalTimesReason(total, currency) {
  if (total.money.paid <= 0) return "nothing paid in this range";
  if (total.api.apiPartial || total.api.api === null) {
    return total.api.apiMissing || "API value is partial";
  }
  if (hasCurrency(currency) && total.api.apiCurrency && total.api.apiCurrency !== currency) {
    return `API value is in ${total.api.apiCurrency}, not ${currency}`;
  }
  return "ratio requires full API value and paid money";
}

function buildWindowRows(row, env) {
  const list = h("div", { class: "stats-sub-wins" });
  const entries = [];
  let prevPlan = null;

  for (const item of row.grid) {
    if (!isObject(item) || !Object.prototype.hasOwnProperty.call(item, "cell")) continue;
    const cell = item.cell;
    if (cell.state === "notRead") {
      entries.push({ kind: "notRead", cell });
      continue;
    }
    const cellMissing =
      typeof cell.moneyMissing === "string" && cell.moneyMissing !== ""
        ? cell.moneyMissing
        : rowMissingReason(row);

    cell.windows.forEach((win, wi) => {
      const notes = [];
      if (win.reset) notes.push("reset early");
      if (wi > 0 && cell.extraPercent > 0) notes.push("second window: extra");
      if (cell.span === "month") notes.push("one month");
      if (win.plan && prevPlan && win.plan !== prevPlan) {
        notes.push(`plan changed to ${win.plan}`);
      }
      if (win.plan) prevPlan = win.plan;
      entries.push({
        kind: "window",
        cell,
        win,
        isLastInCell: wi === cell.windows.length - 1,
        notes,
        cellMissing,
      });
    });
  }

  if (entries.length === 0) {
    const month = firstMonthEntry(row.grid);
    if (month !== null) {
      list.appendChild(
        emptyLine(`monthly limit: counted in the week it ends, ${shortDate(month.ends)}`)
      );
    } else {
      list.appendChild(emptyLine("no usage reading yet"));
    }
    return list;
  }

  // Oldest first, matching #mk-subs and "Week by week" so plan changes read in order.
  for (const entry of entries) {
    if (entry.kind === "notRead") {
      const { cell } = entry;
      const noteEl = cell.money
        ? h("span", { class: "stats-sub-win-note" }, [
            env.amount(cell.money.paid),
            document.createTextNode(" paid"),
          ])
        : h("span", {
            class: "stats-sub-win-note",
            text: cell.moneyMissing || rowMissingReason(row),
          });
      list.appendChild(
        h("div", { class: "stats-sub-win" }, [
          h("span", { class: "stats-sub-win-end", text: `week of ${shortDate(cell.week)}` }),
          h("span", { class: "stats-sub-num" }, [
            h("span", { class: "stats-sub-tag stats-sub-tag-warn", text: "not read" }),
          ]),
          h("span", {
            class: "stats-sub-num stats-sub-muted",
            text: "—",
            title: "usage was not read; neither used nor expired",
          }),
          noteEl,
        ])
      );
      continue;
    }

    const { cell, win, isLastInCell, notes, cellMissing } = entry;
    const endChildren = [document.createTextNode(shortDate(win.end))];
    if (win.running) {
      endChildren.push(h("span", { class: "stats-sub-tag stats-sub-tag-open", text: "open" }));
    }

    let expEl;
    if (!cell.money) {
      expEl = env.amount(null, { reason: cellMissing });
    } else if (win.running) {
      expEl = h("span", { class: "stats-sub-muted", text: "open" });
    } else if (!isLastInCell) {
      expEl = h("span", {
        class: "stats-sub-muted",
        text: "–",
        title: "expired money is counted on the week's last window",
      });
    } else if (cell.money.expired > 0) {
      expEl = h("span", { class: "stats-sub-exp-val" }, [
        env.amount(cell.money.expired, { bare: true }),
      ]);
    } else {
      expEl = h("span", { class: "stats-sub-muted" }, [env.amount(0, { bare: true })]);
    }

    const rowEl = h("div", { class: "stats-sub-win" }, [
      h("span", { class: "stats-sub-win-end" }, endChildren),
      h("span", {
        class: "stats-sub-num",
        text: `${Math.round(win.used)} %`,
        title: `${Math.round(win.used)} % of its limit`,
      }),
      h("span", { class: "stats-sub-num" }, [expEl]),
      h("span", {
        class: "stats-sub-win-note",
        text: notes.join(" · "),
        title: notes.join(" · "),
      }),
    ]);
    list.appendChild(rowEl);
  }
  return list;
}

function buildDetail(row, env) {
  const view = accountView(env.accounts, row.id);
  const titleName = view && view.label ? view.label : accountNameText(env.accounts, row.id);
  const planSub = planPriceNode(row, env, { withPeriod: true });

  const headLeft = h("span", { class: "stats-sub-dhead-l" }, [
    accountName(env.accounts, row.id),
    h("span", { class: "t", text: titleName }),
  ]);

  const m = row.money;
  const reason = rowMissingReason(row);
  const zeroReason = m === null ? reason : "nothing paid in this range";
  const kpis = h("div", { class: "stats-sub-dkpis" }, [
    kpi("Paid", m ? env.amount(m.paid) : env.amount(null, { reason }), ""),
    kpi(
      "Used",
      m ? env.amount(m.used) : env.amount(null, { reason }),
      m ? percentNode(m.used, m.paid, "of paid", zeroReason) : ""
    ),
    kpi(
      "Expired",
      m ? env.amount(m.expired) : env.amount(null, { reason }),
      m ? percentNode(m.expired, m.paid, "of paid", zeroReason) : ""
    ),
  ]);

  const expiredHead = hasCurrency(env.currency) ? `Expired ${env.currency}` : "Expired";
  const winHead = h("div", { class: "stats-sub-win-head" }, [
    h("span", { text: "Ended" }),
    h("span", { class: "stats-sub-num", text: "Used", title: "percent of its limit" }),
    h("span", { class: "stats-sub-num", text: expiredHead }),
    h("span", { text: "Note" }),
  ]);

  let nowText;
  if (row.now !== null) {
    nowText = `${Math.round(row.now.usedPercent)} % used · resets ${dateTimeText(row.now.resetsAt)}`;
  } else if (row.notReadSince !== null) {
    nowText = `not read since ${shortDate(row.notReadSince)}`;
  } else if (hasAnyGridCell(row.grid) || firstMonthEntry(row.grid) !== null) {
    nowText = "no running window";
  } else {
    nowText = "not read yet";
  }

  let extraVal;
  if (m === null) {
    extraVal = h("span", { class: "stats-sub-muted", text: "—", title: reason });
  } else if (m.extra > 0) {
    extraVal = h("span", { class: "stats-sub-extra-text" }, [extraAmount(m.extra, env)]);
  } else {
    extraVal = h("span", { class: "stats-sub-muted", text: "–", title: "no extra use in this range" });
  }

  let apiVal;
  if (row.api === null) {
    apiVal = h("span", {
      class: "stats-sub-muted",
      text: "not recorded",
      title: "seatswap does not record this provider's work",
    });
  } else {
    const t = formatTimes(row.timesPaid);
    const nodes = [valueNode(row.api, "api")];
    if (t !== null) {
      nodes.push(h("span", { class: "stats-sub-muted", text: ` · ${t} paid` }));
    }
    apiVal = h("span", {}, nodes);
  }

  const fullPeriodLabel =
    row.company === "ollama" ? "One full month gives" : "One full week gives";
  let fullWeekEl;
  if (row.fullWeek !== null) {
    fullWeekEl = h("p", {
      class: "stats-sub-fw",
      text: `${tokens(row.fullWeek.tokens)} tokens, all kinds, cache reads included · measured over ${hoursText(row.fullWeek.basisHours, { upTo: "h" })} with agent work`,
    });
  } else {
    fullWeekEl = h("p", {
      class: "stats-sub-fw stats-sub-muted",
      text: row.fullWeekMissing,
    });
  }

  const bodyItems = [
    ...(row.planNote
      ? [h("p", { class: "stats-sub-plan-note", text: `Plan history: ${row.planNote}` })]
      : []),
    kpis,
    h("div", { class: "stats-sub-section-lab", text: "Its limit windows · % of limit" }),
    ...(hasAnyGridCell(row.grid) ? [winHead] : []),
    buildWindowRows(row, env),
    h("div", { class: "stats-sub-dfoot" }, [
      h("div", { class: "stats-sub-dfrow" }, [
        h("span", { class: "stats-sub-dflab", text: "Running now" }),
        h("span", { class: "stats-sub-dfval", text: nowText }),
      ]),
      h("div", { class: "stats-sub-dfrow" }, [
        h("span", { class: "stats-sub-dflab", text: "Extra" }),
        h("span", { class: "stats-sub-dfval" }, [extraVal]),
      ]),
      h("div", { class: "stats-sub-dfrow" }, [
        h("span", { class: "stats-sub-dflab", text: "API value" }),
        h("span", { class: "stats-sub-dfval" }, [apiVal]),
      ]),
    ]),
    h("div", { class: "stats-sub-section-lab", text: fullPeriodLabel }),
    fullWeekEl,
  ];

  return [
    h("div", { class: "ch stats-sub-dhead" }, [headLeft, h("span", { class: "s" }, [planSub])]),
    h("div", { class: "stats-sub-dbody" }, bodyItems),
  ];
}

function gridCellTooltip(cell, env) {
  const parts = [];
  if (cell.windows.length > 0) {
    const lastEnd = cell.windows[cell.windows.length - 1].end;
    parts.push(`${cell.state === "running" ? "resets" : "ended"} ${shortDate(lastEnd)}`);
  }
  parts.push(`${Math.round(cell.usedPercent)} % of its limit`);
  if (cell.extraPercent > 0) {
    parts.push(`+${Math.round(cell.extraPercent)} % extra`);
  }
  if (cell.money) {
    parts.push(`${env.amount(cell.money.paid).textContent} paid`);
    if (cell.money.expired > 0) {
      parts.push(`${env.amount(cell.money.expired).textContent} expired`);
    }
  } else if (cell.moneyMissing) {
    parts.push(cell.moneyMissing);
  }
  return parts.join(" · ");
}

function buildGridCellNode(entry, env) {
  if (entry === "none") {
    return h("span", {
      class: "stats-sub-gcell stats-sub-muted",
      text: "–",
      title: "no limit window in this week",
    });
  }
  if (Object.prototype.hasOwnProperty.call(entry, "month")) {
    return h("span", { class: "stats-sub-gcell" }, [
      h("span", {
        class: "stats-sub-tag stats-sub-tag-month",
        text: "month",
        title: `monthly limit: counted in the week it ends, ${shortDate(entry.month.ends)}`,
      }),
    ]);
  }
  const cell = entry.cell;
  if (cell.state === "notRead") {
    const tip = cell.money
      ? `not read · ${env.amount(cell.money.paid).textContent} paid`
      : `not read${cell.moneyMissing ? ` · ${cell.moneyMissing}` : ""}`;
    return h("span", { class: "stats-sub-gcell" }, [
      h("span", { class: "stats-sub-tag stats-sub-tag-warn", text: "not read", title: tip }),
    ]);
  }
  const parts = [h("span", { text: `${Math.round(cell.usedPercent)} %` })];
  if (cell.extraPercent > 0) {
    parts.push(
      h("span", {
        class: "stats-sub-extra-pill",
        text: `+${Math.round(cell.extraPercent)}`,
      })
    );
  }
  if (cell.state === "running") {
    parts.push(h("span", { class: "stats-sub-tag stats-sub-tag-open", text: "open" }));
  }
  return h(
    "span",
    { class: "stats-sub-gcell stats-sub-gcell-val", title: gridCellTooltip(cell, env) },
    parts
  );
}

export async function show(container, env) {
  const data = await env.call("stats_subscriptions");
  validateSubscriptions(data);
  env.notes(data.notes);

  const page = h("div", { class: "stats-subs" });
  const left = h("div", { class: "stats-sub-left" });
  const rightCard = h("div", { class: "hcard stats-sub-detail" });

  let selected = data.rows.length > 0 ? 0 : -1;
  const scale = maxExtraScale(data.rows, data.total.money);
  const currencyNote = hasCurrency(env.currency)
    ? `money in ${env.currency} for ${env.rangeWords} · click one`
    : `${env.rangeWords} · click one`;

  // 1. Each subscription card
  const listCard = h("div", { class: "hcard stats-sub-list-card" });
  listCard.appendChild(
    h("div", { class: "ch" }, [
      h("span", { class: "t", text: "Each subscription" }),
      h("span", { class: "s", text: currencyNote }),
    ])
  );

  const listRowEls = [];
  const gridRowEls = [];

  function paintSelection() {
    listRowEls.forEach((el, idx) => {
      const isSel = idx === selected;
      el.classList.toggle("is-selected", isSel);
      el.setAttribute("aria-pressed", isSel ? "true" : "false");
    });
    gridRowEls.forEach((el, idx) => {
      const isSel = idx === selected;
      el.classList.toggle("is-selected", isSel);
      el.setAttribute("aria-pressed", isSel ? "true" : "false");
    });
    clear(rightCard);
    if (selected >= 0 && selected < data.rows.length) {
      for (const child of buildDetail(data.rows[selected], env)) {
        rightCard.appendChild(child);
      }
    } else {
      rightCard.appendChild(emptyLine("no subscriptions in this range"));
    }
  }

  if (data.rows.length === 0) {
    listCard.appendChild(emptyLine("no subscriptions in this range"));
  } else {
    listCard.appendChild(
      h("div", { class: "stats-sub-row stats-sub-head" }, [
        h("span"),
        h("span", { text: "Plan · a month" }),
        h("span", { class: "stats-sub-num", text: "Paid" }),
        h("span", { text: "Of paid" }),
        h("span", { class: "stats-sub-num", text: "Used" }),
        h("span", { class: "stats-sub-num", text: "Expired" }),
        h("span", { class: "stats-sub-num", text: "Extra" }),
        h("span", { class: "stats-sub-num", text: "API value" }),
        h("span", { class: "stats-sub-num", text: "× paid" }),
      ])
    );

    data.rows.forEach((row, idx) => {
      const m = row.money;
      const reason = rowMissingReason(row);

      const paidEl = m ? env.amount(m.paid, { bare: true }) : env.amount(null, { reason });
      const barEl = m
        ? env.moneyBar(m, { extraScale: scale })
        : h("span", { class: "stats-sub-muted", text: "—", title: reason });
      const usedEl = m
        ? percentNode(m.used, m.paid, "", "nothing paid in this range")
        : h("span", { class: "stats-sub-muted", text: "—", title: reason });
      const expEl = m
        ? env.amount(m.expired, { bare: true })
        : h("span", { class: "stats-sub-muted", text: "—", title: reason });
      let extraEl;
      if (m === null) {
        extraEl = h("span", { class: "stats-sub-muted", text: "—", title: reason });
      } else if (m.extra > 0) {
        extraEl = h("span", { class: "stats-sub-extra-text" }, [
          extraAmount(m.extra, env, { bare: true }),
        ]);
      } else {
        extraEl = h("span", {
          class: "stats-sub-muted",
          text: "–",
          title: "no extra use in this range",
        });
      }

      const apiEl =
        row.api === null
          ? h("span", {
              class: "stats-sub-muted",
              text: "not recorded",
              title: "seatswap does not record this provider's work",
            })
          : valueNode(row.api, "api", env.currency);

      const selectRow = () => {
        selected = idx;
        paintSelection();
      };
      const rowBtn = h(
        "div",
        {
          role: "button",
          tabindex: "0",
          class: "stats-sub-row stats-sub-row-btn",
          onclick: selectRow,
          onkeydown: (event) => {
            if (event.target && event.target.closest("a")) return;
            if (event.key === "Enter" || event.key === " ") {
              event.preventDefault();
              selectRow();
            }
          },
        },
        [
          accountName(env.accounts, row.id),
          planPriceNode(row, env),
          h("span", { class: "stats-sub-num" }, [paidEl]),
          h("span", { class: "stats-sub-bar-cell" }, [barEl]),
          h("span", { class: "stats-sub-num" }, [usedEl]),
          h("span", { class: "stats-sub-num" }, [expEl]),
          h("span", { class: "stats-sub-num" }, [extraEl]),
          h("span", { class: "stats-sub-num" }, [apiEl]),
          h("span", { class: "stats-sub-num" }, [
            timesNode(row.timesPaid, rowTimesReason(row, env.currency)),
          ]),
        ]
      );
      listRowEls.push(rowBtn);
      listCard.appendChild(rowBtn);
    });

    // Account not known row (R6, R13 Subscriptions)
    if (
      data.unknown !== null &&
      ((typeof data.unknown.api === "number" && data.unknown.api > 0) ||
        data.unknown.apiPartial ||
        data.unknown.apiMissing != null)
    ) {
      const naTip = "not tied to a subscription";
      listCard.appendChild(
        h("div", { class: "stats-sub-row stats-sub-unknown" }, [
          h("span", {
            class: "stats-acc stats-sub-acc-un",
            text: "?",
            title:
              "Account not known: the tokens were written while seatswap knew no active account",
          }),
          h("span", { class: "stats-sub-muted", text: "account not known" }),
          h("span", { class: "stats-sub-num stats-sub-muted", text: "–", title: naTip }),
          h("span", { class: "stats-sub-muted", text: "–", title: naTip }),
          h("span", { class: "stats-sub-num stats-sub-muted", text: "–", title: naTip }),
          h("span", { class: "stats-sub-num stats-sub-muted", text: "–", title: naTip }),
          h("span", { class: "stats-sub-num stats-sub-muted", text: "–", title: naTip }),
          h("span", { class: "stats-sub-num" }, [valueNode(data.unknown, "api", env.currency)]),
          h("span", { class: "stats-sub-num stats-sub-muted", text: "–", title: naTip }),
        ])
      );
    }

    // Total row
    const tm = data.total.money;
    const totalExtra =
      tm.extra > 0
        ? h("span", { class: "stats-sub-extra-text" }, [
            extraAmount(tm.extra, env, { bare: true }),
          ])
        : h("span", {
            class: "stats-sub-muted",
            text: "–",
            title: "no extra use in this range",
          });
    const totalMonthEl =
      data.total.priceMonth > 0
        ? h("span", { class: "stats-sub-plan" }, [
            h("span", { class: "stats-sub-plan-name", text: "Total" }),
            h("span", { class: "stats-sub-muted stats-sub-plan-price" }, [
              document.createTextNode("· "),
              env.amount(data.total.priceMonth),
            ]),
          ])
        : h("span", { text: "Total" });

    listCard.appendChild(
      h("div", { class: "stats-sub-row stats-sub-total" }, [
        h("span"),
        totalMonthEl,
        h("span", { class: "stats-sub-num" }, [env.amount(tm.paid, { bare: true })]),
        h("span", { class: "stats-sub-bar-cell" }, [env.moneyBar(tm, { extraScale: scale })]),
        h("span", { class: "stats-sub-num" }, [
          percentNode(tm.used, tm.paid, "", "nothing paid in this range"),
        ]),
        h("span", { class: "stats-sub-num" }, [env.amount(tm.expired, { bare: true })]),
        h("span", { class: "stats-sub-num" }, [totalExtra]),
        h("span", { class: "stats-sub-num" }, [valueNode(data.total.api, "api", env.currency)]),
        h("span", { class: "stats-sub-num" }, [
          timesNode(data.total.timesPaid, totalTimesReason(data.total, env.currency)),
        ]),
      ])
    );
  }

  // 2. Week by week grid card
  const gridCard = h("div", { class: "hcard stats-sub-grid-card" });
  gridCard.appendChild(
    h("div", { class: "ch" }, [
      h("span", { class: "t", text: "Week by week" }),
      h("span", {
        class: "s",
        text: `percent of each limit · ${data.weeks.length} ${data.weeks.length === 1 ? "week" : "weeks"} · oldest first`,
      }),
    ])
  );

  let scrollHost = null;
  if (data.rows.length === 0 || data.weeks.length === 0) {
    gridCard.appendChild(emptyLine("no weeks in this range"));
  } else {
    const colTemplate = `44px repeat(${data.weeks.length}, minmax(88px, 1fr))`;
    const gridTable = h("div", { class: "stats-sub-grid" });

    const headRow = h("div", { class: "stats-sub-grow stats-sub-ghead" }, [
      h("span", { class: "stats-sub-gsticky" }),
      ...data.weeks.map((week) =>
        h(
          "span",
          {
            class: `stats-sub-ghead-col${week === data.runningWeek ? " is-running" : ""}`,
          },
          [
            document.createTextNode(shortDate(week)),
            ...(week === data.runningWeek
              ? [h("span", { class: "stats-sub-ghead-run", text: "running" })]
              : []),
          ]
        )
      ),
    ]);
    headRow.style.gridTemplateColumns = colTemplate;
    gridTable.appendChild(headRow);

    data.rows.forEach((row, idx) => {
      const grow = h(
        "button",
        {
          type: "button",
          class: "stats-sub-grow stats-sub-grow-btn",
          onclick: () => {
            selected = idx;
            paintSelection();
          },
        },
        [
          h("span", { class: "stats-sub-gsticky" }, [accountName(env.accounts, row.id)]),
          ...row.grid.map((entry) => buildGridCellNode(entry, env)),
        ]
      );
      grow.style.gridTemplateColumns = colTemplate;
      gridRowEls.push(grow);
      gridTable.appendChild(grow);
    });

    scrollHost = h("div", { class: "stats-sub-gscroll" }, [gridTable]);
    gridCard.appendChild(scrollHost);
  }

  left.appendChild(listCard);
  left.appendChild(gridCard);
  page.appendChild(left);
  page.appendChild(rightCard);

  paintSelection();

  clear(container);
  container.appendChild(page);

  if (scrollHost) {
    requestAnimationFrame(() => {
      scrollHost.scrollLeft = scrollHost.scrollWidth;
    });
  }
}
