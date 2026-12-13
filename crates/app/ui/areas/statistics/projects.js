// The Projects page (R5, R10, R13 Projects, P-2): the tree of organizations,
// projects and folders, the lines outside, the All work total row, the
// organization × subscription matrix below, and the selected project on the
// right. Formats and draws the Rust `ProjectsPage` and `ProjectDetail` structs;
// computes no sums, shares or sentences in JavaScript.

import {
  accountName,
  accountNameText,
  accountView,
  amountTip,
  banner,
  clear,
  emptyLine,
  errorMessage,
  foldMemory,
  h,
  hoursText,
  isColor,
  isObject,
  kpi,
  percentText,
  plural,
  sessionName,
  shortDate,
  showTokens,
  subscriptionSplit,
  valueNode,
} from "../../common.js";

// The user's folds, made once so they last while the window is open:
// an organization is open until folded, a project is folded until unfolded.
const folds = foldMemory();

const CELL_UNKNOWN =
  "some of this work has no subscription value; the totals keep the known part";

const NO_SHARE = "no priced API value for this row's use";

const OUTSIDE_TEXT = {
  notRecorded: "work is not recorded, so it has no project",
  noRecord: "used with no priced record in the range",
  otherHosts: "work on other hosts",
};

const NODE_NOUN = { org: "organization", project: "project", folder: "folder" };

function hasCurrency(currency) {
  return typeof currency === "string" && /^[A-Z]{3}$/.test(currency);
}

function sameKey(first, second) {
  return Boolean(first && second && first.kind === second.kind && first.id === second.id);
}

function hasChildren(nodes, index) {
  return index + 1 < nodes.length && nodes[index + 1].level > nodes[index].level;
}

function foldKey(node) {
  if (node.kind === "org") return `org:${node.name}`;
  if (node.kind === "project") {
    if (!isObject(node.key)) {
      throw new Error(`a project row needs its key, not ${JSON.stringify(node.key)}`);
    }
    return `project:${JSON.stringify(node.key)}`;
  }
  throw new Error(`a ${JSON.stringify(node.kind)} row has no fold of its own`);
}

function defaultOpen(node) {
  if (node.kind === "org") return true;
  if (node.kind === "project") return false;
  throw new Error(`a ${JSON.stringify(node.kind)} row has no fold of its own`);
}

function isNodeOpen(node) {
  return folds.isOpen(foldKey(node), defaultOpen(node));
}

function visibleRows(nodes, mode) {
  const rows = [];
  const stack = [];
  for (let index = 0; index < nodes.length; index += 1) {
    const node = nodes[index];
    while (stack.length > 0 && stack[stack.length - 1].node.level >= node.level) stack.pop();
    if (mode === "plain" && node.kind === "org") continue;
    const hidden = stack.some((entry) => !isNodeOpen(entry.node));
    if (!hidden) {
      rows.push({
        node,
        index,
        level: mode === "plain" ? Math.max(0, node.level - 1) : node.level,
      });
    }
    if (hasChildren(nodes, index)) stack.push({ node });
  }
  return rows;
}

function parentOrgName(nodes, projectKey) {
  let currentOrg = null;
  for (const node of nodes) {
    if (node.kind === "org") {
      currentOrg = node.name;
    } else if (node.kind === "project" && sameKey(node.key, projectKey)) {
      return currentOrg;
    }
  }
  return null;
}

function validateProjects(data) {
  if (!isObject(data)) throw new Error("stats_projects returned an unexpected reply");
  if (!Array.isArray(data.nodes)) throw new Error("projects.nodes is missing");
  for (const [i, node] of data.nodes.entries()) {
    if (
      !isObject(node) ||
      !Object.prototype.hasOwnProperty.call(NODE_NOUN, node.kind) ||
      typeof node.level !== "number" ||
      typeof node.name !== "string" ||
      !Array.isArray(node.orgAccounts) ||
      !isObject(node.tokens) ||
      typeof node.tokens.out !== "number" ||
      !Number.isFinite(node.tokens.out) ||
      node.tokens.out < 0 ||
      !isObject(node.values) ||
      !Array.isArray(node.bySubscription) ||
      typeof node.sessions !== "number" ||
      !Number.isFinite(node.sessions) ||
      node.sessions < 0
    ) {
      throw new Error(`projects.nodes[${i}] is invalid`);
    }
    if (
      node.share !== null &&
      (typeof node.share !== "number" || !Number.isFinite(node.share) || node.share < 0)
    ) {
      throw new Error(`projects.nodes[${i}].share is invalid`);
    }
  }
  if (
    !isObject(data.matrix) ||
    !Array.isArray(data.matrix.orgs) ||
    !Array.isArray(data.matrix.subscriptions) ||
    !Array.isArray(data.matrix.cells) ||
    !Array.isArray(data.matrix.rowTotals) ||
    !Array.isArray(data.matrix.columnTotals) ||
    !isObject(data.matrix.total) ||
    !Array.isArray(data.matrix.sentences)
  ) {
    throw new Error("projects.matrix is invalid");
  }
  if (!isObject(data.total)) throw new Error("projects.total is missing");
  if (
    typeof data.total.tokensOut !== "number" ||
    !Number.isFinite(data.total.tokensOut) ||
    data.total.tokensOut < 0 ||
    typeof data.total.used !== "number" ||
    !Number.isFinite(data.total.used) ||
    data.total.used < 0 ||
    !isObject(data.total.api) ||
    typeof data.total.sessions !== "number" ||
    !Number.isFinite(data.total.sessions) ||
    data.total.sessions < 0
  ) {
    throw new Error("projects.total is invalid");
  }
  if (!Array.isArray(data.outside)) throw new Error("projects.outside is missing");
  for (const [i, item] of data.outside.entries()) {
    if (
      !isObject(item) ||
      !Object.prototype.hasOwnProperty.call(OUTSIDE_TEXT, item.kind) ||
      typeof item.subscription !== "string" ||
      item.subscription === "" ||
      typeof item.money !== "number" ||
      !Number.isFinite(item.money) ||
      item.money < 0
    ) {
      throw new Error(`projects.outside[${i}] is invalid`);
    }
  }
  if (!isObject(data.notes)) throw new Error("projects.notes is missing");
}

function validateDetail(detail) {
  if (!isObject(detail) || typeof detail.name !== "string") {
    throw new Error("stats_project_detail returned an unexpected reply");
  }
  if (
    !isObject(detail.tokens) ||
    typeof detail.tokens.out !== "number" ||
    !Number.isFinite(detail.tokens.out) ||
    detail.tokens.out < 0
  ) {
    throw new Error("projectDetail.tokens is invalid");
  }
  if (
    detail.share !== null &&
    (typeof detail.share !== "number" || !Number.isFinite(detail.share) || detail.share < 0)
  ) {
    throw new Error("projectDetail.share is invalid");
  }
  if (!isObject(detail.values)) throw new Error("projectDetail.values is invalid");
  if (!Array.isArray(detail.bySubscription)) {
    throw new Error("projectDetail.bySubscription is missing");
  }
  if (!Array.isArray(detail.bySubscriptionMoney)) {
    throw new Error("projectDetail.bySubscriptionMoney is missing");
  }
  for (const [i, entry] of detail.bySubscriptionMoney.entries()) {
    if (
      !Array.isArray(entry) ||
      entry.length !== 2 ||
      (entry[0] !== null && (typeof entry[0] !== "string" || entry[0] === "")) ||
      (entry[1] !== null &&
        (typeof entry[1] !== "number" || !Number.isFinite(entry[1]) || entry[1] < 0))
    ) {
      throw new Error(`projectDetail.bySubscriptionMoney[${i}] is invalid`);
    }
  }
  if (
    typeof detail.sessions !== "number" ||
    !Number.isFinite(detail.sessions) ||
    detail.sessions < 0
  ) {
    throw new Error("projectDetail.sessions is invalid");
  }
  if (!Array.isArray(detail.largest)) throw new Error("projectDetail.largest is missing");
  for (const [i, sess] of detail.largest.entries()) {
    if (
      !isObject(sess) ||
      typeof sess.label !== "string" ||
      sess.label === "" ||
      typeof sess.workedHours !== "number" ||
      !Number.isFinite(sess.workedHours) ||
      sess.workedHours < 0 ||
      !isObject(sess.tokens) ||
      typeof sess.tokens.out !== "number" ||
      !Number.isFinite(sess.tokens.out) ||
      sess.tokens.out < 0 ||
      !isObject(sess.values)
    ) {
      throw new Error(`projectDetail.largest[${i}] is invalid`);
    }
  }
  if (!Array.isArray(detail.folders)) throw new Error("projectDetail.folders is missing");
  for (const [i, entry] of detail.folders.entries()) {
    if (
      !Array.isArray(entry) ||
      entry.length !== 3 ||
      typeof entry[0] !== "string" ||
      typeof entry[1] !== "number" ||
      !Number.isFinite(entry[1]) ||
      entry[1] < 0 ||
      !isObject(entry[2])
    ) {
      throw new Error(`projectDetail.folders[${i}] is invalid`);
    }
  }
}

function splitBar(node, env) {
  const noun = NODE_NOUN[node.kind];
  if (!noun) throw new Error(`unknown row kind ${JSON.stringify(node.kind)}`);
  return subscriptionSplit(node.bySubscription, env.accounts, (name, percent) => {
    const label = name === "unknown account" ? "account not known" : name;
    return `${label} · ${percentText(percent)} of this ${noun}'s API value`;
  });
}

function shareText(share) {
  if (share === null) return { text: "—", title: NO_SHARE };
  return { text: percentText(share), title: "" };
}

function usdRateLine(rate) {
  if (
    !isObject(rate) ||
    typeof rate.value !== "number" ||
    !Number.isFinite(rate.value) ||
    rate.value <= 0
  ) {
    throw new Error(`the page's dollar rate is not a positive number: ${JSON.stringify(rate)}`);
  }
  if (typeof rate.currency !== "string" || !/^[A-Z]{3}$/.test(rate.currency)) {
    throw new Error(`the dollar rate's currency is missing: ${JSON.stringify(rate.currency)}`);
  }
  if (typeof rate.varies !== "boolean") {
    throw new Error(`the dollar rate's varies is missing: ${JSON.stringify(rate.varies)}`);
  }
  const value = String(rate.value);
  const date =
    rate.date === null || rate.date === undefined
      ? ""
      : ` (${shortDate(`${rate.date}T00:00:00`)})`;
  const latest = `1 USD = ${value} ${rate.currency}${date}`;
  return rate.varies
    ? `API values at each day's rate; latest ${latest}.`
    : `API values at ${latest}.`;
}

export async function show(container, env) {
  const data = await env.call("stats_projects");
  validateProjects(data);
  env.notes(data.notes);

  clear(container);

  const state = {
    mode: "org",
    detail: null,
    detailKey: null,
    detailError: null,
    detailEmpty: false,
    detailToken: 0,
  };

  const page = h("div", { class: "stats-projects" });
  const left = h("div", { class: "stats-proj-left" });
  const treeCard = h("div", { class: "hcard stats-proj-tree-card" });
  const matrixCard = h("div", { class: "hcard stats-proj-matrix-card" });
  const detailCard = h("div", { class: "hcard stats-proj-detail" });

  left.appendChild(treeCard);
  left.appendChild(matrixCard);
  page.appendChild(left);
  page.appendChild(detailCard);
  container.appendChild(page);

  function modeSwitch() {
    const switchNode = h("div", {
      class: "stats-tabs stats-mode",
      role: "group",
      "aria-label": "Tree",
    });
    for (const [id, label] of [
      ["org", "By organization"],
      ["plain", "Plain folder tree"],
    ]) {
      switchNode.appendChild(
        h(
          "button",
          {
            type: "button",
            class: `stats-tab${state.mode === id ? " stats-tab-on" : ""}`,
            "aria-pressed": state.mode === id ? "true" : "false",
            onclick: () => {
              state.mode = id;
              paintTree();
            },
          },
          label
        )
      );
    }
    return switchNode;
  }

  function treeTable() {
    const list = h("div", { class: "stats-tree" });
    const firstCol = state.mode === "plain" ? "Project · folder" : "Organization · project";
    const usedHead = hasCurrency(env.currency) ? `Used ${env.currency}` : "Used";
    const head = h("div", { class: "stats-tree-row stats-tree-row-head" }, [
      h("span", { text: firstCol }),
      h("span", { class: "stats-proj-num", text: "Output" }),
      h("span", { class: "stats-proj-num", text: "Share" }),
      h("span", {}),
      h("span", { class: "stats-proj-num", text: usedHead }),
      h("span", { class: "stats-proj-num", text: "API value" }),
      h("span", { text: "By subscription" }),
      h("span", { class: "stats-proj-num", text: "Sess." }),
    ]);
    list.appendChild(head);

    for (const { node, index, level } of visibleRows(data.nodes, state.mode)) {
      const group = hasChildren(data.nodes, index);
      const selected = node.key !== null && sameKey(node.key, state.detailKey);
      const classes = [
        "stats-tree-row",
        node.kind === "org" ? "stats-tree-row-org" : "",
        selected ? "stats-tree-row-selected" : "",
      ];
      const row = h("div", { class: classes.filter(Boolean).join(" ") });

      const nameCell = h("span", { class: "stats-tree-name" });
      nameCell.style.paddingLeft = `${level * 14}px`;
      if (group) {
        const open = isNodeOpen(node);
        const caret = h("button", {
          type: "button",
          class: "stats-caret",
          "aria-label": open ? "Close" : "Open",
          "aria-expanded": open ? "true" : "false",
          text: open ? "▾" : "▸",
          onclick: (event) => {
            event.stopPropagation();
            folds.set(foldKey(node), !open);
            paintTree();
          },
        });
        nameCell.appendChild(caret);
      } else {
        nameCell.appendChild(h("span", { class: "stats-caret-space" }));
      }
      nameCell.appendChild(
        h("span", {
          class: `stats-tree-title${node.kind === "org" ? " stats-tree-org-title" : ""}`,
          text: node.name,
          title: node.name,
        })
      );
      if (node.kind === "org") {
        for (const id of node.orgAccounts) {
          nameCell.appendChild(accountName(env.accounts, id));
        }
      }
      row.appendChild(nameCell);

      row.appendChild(showTokens(h("span", { class: "stats-proj-num" }), node.tokens.out));
      const share = shareText(node.share);
      row.appendChild(
        h("span", {
          class: "stats-proj-num stats-proj-muted",
          text: share.text,
          title: share.title || undefined,
        })
      );
      const usage = h("span", { class: "stats-ubar" });
      usage.appendChild(
        h("i", {
          style: {
            width: typeof node.share === "number" ? `${node.share}%` : "0%",
          },
        })
      );
      row.appendChild(usage);
      row.appendChild(
        h("span", { class: "stats-proj-num" }, [
          valueNode(node.values, "subscription", env.currency),
        ])
      );
      row.appendChild(
        h("span", { class: "stats-proj-num" }, [valueNode(node.values, "api", env.currency)])
      );
      row.appendChild(splitBar(node, env));
      row.appendChild(h("span", { class: "stats-proj-num", text: String(node.sessions) }));

      if (node.kind === "project" && node.key) {
        row.classList.add("stats-tree-row-click");
        row.setAttribute("tabindex", "0");
        row.setAttribute("role", "button");
        row.setAttribute("aria-pressed", selected ? "true" : "false");
        row.title = `${node.name} — show its detail`;
        row.addEventListener("click", () => void selectDetail(node.key));
        row.addEventListener("keydown", (event) => {
          if (event.target && event.target.closest("button")) return;
          if (event.key !== "Enter" && event.key !== " ") return;
          event.preventDefault();
          void selectDetail(node.key);
        });
      }
      list.appendChild(row);
    }

    // Lines outside the projects tree (R5)
    for (const item of data.outside) {
      const reason = OUTSIDE_TEXT[item.kind];
      const outRow = h("div", { class: "stats-tree-row stats-tree-row-outside" }, [
        h("span", { class: "stats-proj-outside-desc" }, [
          accountName(env.accounts, item.subscription),
          h("span", { class: "stats-proj-muted", text: reason, title: reason }),
        ]),
        h("span", { class: "stats-proj-num" }, [env.amount(item.money, { bare: true })]),
        h("span", { class: "stats-proj-num stats-proj-muted", text: "–", title: reason }),
        h("span"),
        h("span"),
      ]);
      list.appendChild(outRow);
    }

    // Total row: All work (R13 Projects)
    const hasPricedApi = typeof data.total.api.api === "number" && data.total.api.api > 0;
    const shareTotalEl = hasPricedApi
      ? h("span", { class: "stats-proj-num", text: "100 %" })
      : h("span", {
          class: "stats-proj-num stats-proj-muted",
          text: "—",
          title: data.total.api.apiMissing || "no priced API value in this range",
        });
    const hostFiltered = Boolean(env.query && env.query.host);
    const overviewHint = hostFiltered ? "" : "as on Overview";
    const totalRow = h("div", { class: "stats-tree-row stats-tree-row-total" }, [
      h("span", { class: "stats-tree-total-label", text: "All work" }),
      showTokens(h("span", { class: "stats-proj-num" }), data.total.tokensOut),
      shareTotalEl,
      h("span"),
      h("span", { class: "stats-proj-num" }, [env.amount(data.total.used, { bare: true })]),
      h("span", { class: "stats-proj-num" }, [valueNode(data.total.api, "api", env.currency)]),
      h("span", { class: "stats-proj-muted stats-proj-total-hint", text: overviewHint }),
      h("span", { class: "stats-proj-num", text: String(data.total.sessions) }),
    ]);
    list.appendChild(totalRow);

    return list;
  }

  function paintTree() {
    clear(treeCard);
    const subParts = [];
    if (hasCurrency(env.currency)) subParts.push(`money in ${env.currency}`);
    subParts.push("share of API value");
    subParts.push("click a project");
    const subTip =
      "share = share of API value · grey in a bar = account not known · click a project";

    treeCard.appendChild(
      h("div", { class: "ch stats-proj-tree-head" }, [
        h("span", { class: "t", text: "Where the work went" }),
        h("span", { class: "s", text: subParts.join(" · "), title: subTip }),
        h("span", { class: "sp" }),
        modeSwitch(),
      ])
    );
    const body = h("div", { class: "stats-tree-body" });
    if (data.nodes.length === 0 && data.outside.length === 0) {
      body.appendChild(emptyLine("no session in the range"));
    } else {
      body.appendChild(treeTable());
    }
    if (data.usdRate !== null && data.usdRate !== undefined) {
      body.appendChild(
        h("p", { class: "stats-proj-rate-note", text: usdRateLine(data.usdRate) })
      );
    }
    treeCard.appendChild(body);
  }

  function paintMatrix() {
    clear(matrixCard);
    const subText = hasCurrency(env.currency)
      ? `used money in ${env.currency}`
      : "used subscription money";
    matrixCard.appendChild(
      h("div", { class: "ch" }, [
        h("span", { class: "t", text: "Organization × subscription" }),
        h("span", { class: "s", text: subText }),
      ])
    );
    const body = h("div", { class: "stats-matrix-body" });
    if (data.matrix.subscriptions.length === 0 || data.matrix.orgs.length === 0) {
      body.appendChild(emptyLine("no session in the range"));
      matrixCard.appendChild(body);
      return;
    }
    const table = h("div", { class: "stats-matrix" });
    const width = `minmax(88px, 1.2fr) repeat(${data.matrix.subscriptions.length}, minmax(52px, 1fr)) minmax(54px, auto)`;
    table.style.setProperty("--stats-matrix-columns", width);
    const head = h("div", { class: "stats-matrix-row stats-matrix-row-head" });
    head.appendChild(h("span", { text: "Organization" }));
    for (const id of data.matrix.subscriptions) {
      head.appendChild(
        h("span", { class: "stats-matrix-head-cell" }, [accountName(env.accounts, id)])
      );
    }
    head.appendChild(
      h("span", {
        class: "stats-matrix-head-total",
        text: hasCurrency(env.currency) ? env.currency : "",
      })
    );
    table.appendChild(head);
    for (const [rowIndex, org] of data.matrix.orgs.entries()) {
      const cells = data.matrix.cells[rowIndex];
      if (!Array.isArray(cells) || cells.length !== data.matrix.subscriptions.length) {
        throw new Error(`the matrix row ${JSON.stringify(org)} does not match the subscriptions`);
      }
      const row = h("div", { class: "stats-matrix-row" });
      row.appendChild(h("span", { class: "stats-matrix-org", text: org, title: org }));
      for (const [column, id] of data.matrix.subscriptions.entries()) {
        const value = cells[column];
        const view = accountView(env.accounts, id);
        const color = view && isColor(view.color) ? view.color : "var(--muted)";
        const style = { "--stats-matrix-color": color };
        if (value === null) {
          row.appendChild(
            h("span", {
              class: "stats-matrix-cell stats-matrix-cell-none",
              text: "—",
              title: CELL_UNKNOWN,
              style,
            })
          );
        } else if (typeof value === "number" && Number.isFinite(value)) {
          const zero = value === 0;
          row.appendChild(
            h(
              "span",
              {
                class: `stats-matrix-cell${zero ? " stats-matrix-cell-zero" : ""}`,
                title: `${org} on ${accountNameText(env.accounts, id)}: ${amountTip(
                  value,
                  env.currency
                )}`,
                style,
              },
              [env.amount(value, { bare: true })]
            )
          );
        } else {
          throw new Error(
            `the matrix cell of ${JSON.stringify(org)} and ${JSON.stringify(id)} is not a number or null: ${JSON.stringify(value)}`
          );
        }
      }
      row.appendChild(
        h("span", { class: "stats-matrix-total" }, [
          valueNode(data.matrix.rowTotals[rowIndex], "subscription", env.currency),
        ])
      );
      table.appendChild(row);
    }
    if (data.matrix.orgs.length > 0) {
      const foot = h("div", { class: "stats-matrix-row stats-matrix-row-foot" });
      foot.appendChild(h("span", { class: "stats-matrix-org", text: "Used" }));
      for (const [column, id] of data.matrix.subscriptions.entries()) {
        foot.appendChild(
          h(
            "span",
            {
              class: "stats-matrix-foot-cell",
              title: `${accountNameText(env.accounts, id)}: used in the range`,
            },
            [valueNode(data.matrix.columnTotals[column], "subscription", env.currency)]
          )
        );
      }
      foot.appendChild(
        h(
          "span",
          {
            class: "stats-matrix-total",
            title: "every organization: used in the range",
          },
          [valueNode(data.matrix.total, "subscription", env.currency)]
        )
      );
      table.appendChild(foot);
    }
    body.appendChild(table);
    if (data.matrix.sentences.length > 0) {
      const sentences = h("ul", { class: "stats-proj-sentences" });
      for (const sentence of data.matrix.sentences) {
        sentences.appendChild(h("li", { text: sentence }));
      }
      body.appendChild(sentences);
    }
    matrixCard.appendChild(body);
  }

  function detailBody() {
    if (state.detailError !== null) {
      if (state.detailEmpty) return emptyLine(state.detailError);
      return banner("error", "⚠", state.detailError);
    }
    if (state.detail === null) return emptyLine("no project in the range");
    const detail = state.detail;
    const card = h("div", { class: "stats-proj-dbody" });

    // 1. Three KPIs: Output tokens, Used, API value
    const kpis = h("div", { class: "stats-proj-dkpis" }, [
      kpi(
        "Output tokens",
        showTokens(h("span"), detail.tokens.out),
        plural(detail.sessions, "session", "sessions")
      ),
      kpi("Used", valueNode(detail.values, "subscription"), ""),
      kpi("API value", valueNode(detail.values, "api"), ""),
    ]);
    card.appendChild(kpis);

    // 2. By subscription (chip, bar, percent, money; – for account not known)
    card.appendChild(h("div", { class: "stats-proj-section-lab", text: "By subscription" }));
    if (detail.bySubscription.length === 0) {
      card.appendChild(emptyLine("no subscription share for this project"));
    } else {
      const moneyById = new Map();
      for (const [id, money] of detail.bySubscriptionMoney) {
        moneyById.set(id, money);
      }
      const subs = h("div", { class: "stats-proj-dsubs" });
      for (const [id, percent] of detail.bySubscription) {
        const isUnknown = id === null;
        const name = isUnknown ? "account not known" : accountNameText(env.accounts, id);
        const tag = isUnknown
          ? h("span", {
              class: "stats-acc stats-proj-acc-un",
              text: "?",
              title:
                "Account not known: the tokens were written while seatswap knew no active account",
            })
          : accountName(env.accounts, id);

        let moneyEl;
        if (isUnknown) {
          moneyEl = h("span", {
            class: "stats-proj-muted",
            text: "–",
            title: "account not known: not tied to a subscription",
          });
        } else {
          const money = moneyById.has(id) ? moneyById.get(id) : null;
          if (money !== null) {
            moneyEl = env.amount(money);
          } else {
            moneyEl = h("span", {
              class: "stats-proj-muted",
              text: "—",
              title: detail.values.subscriptionMissing || "no subscription money for this account",
            });
          }
        }

        subs.appendChild(
          h("div", { class: "stats-proj-dsub" }, [
            tag,
            subscriptionSplit([[id, percent]], env.accounts, () =>
              `${name} · ${percentText(percent)} of this project's API value`),
            h("span", {
              class: "stats-proj-num",
              text: `${Math.round(percent)} %`,
              title: `${percentText(percent)} of this project's API value`,
            }),
            h("span", { class: "stats-proj-num" }, [moneyEl]),
          ])
        );
      }
      card.appendChild(subs);
    }

    // 3. Largest sessions (up to 4: title, hours with agent work, output, API value)
    const apiColHead = hasCurrency(env.currency) ? `API ${env.currency}` : "API value";
    card.appendChild(h("div", { class: "stats-proj-section-lab", text: "Largest sessions" }));
    if (detail.largest.length === 0) {
      card.appendChild(emptyLine("no session in the range"));
    } else {
      card.appendChild(
        h("div", { class: "stats-proj-dsess-head" }, [
          h("span", { text: "Session" }),
          h("span", { class: "stats-proj-num", text: "Work", title: "hours with agent work" }),
          h("span", { class: "stats-proj-num", text: "Output" }),
          h("span", { class: "stats-proj-num", text: apiColHead }),
        ])
      );
      const sessList = h("div", { class: "stats-proj-dlist" });
      for (const sess of detail.largest) {
        const hrs = hoursText(sess.workedHours, { upTo: "h" });
        sessList.appendChild(
          h("div", { class: "stats-proj-dsess" }, [
            h("span", { class: "stats-proj-tr" }, sessionName(sess)),
            h("span", {
              class: "stats-proj-num stats-proj-muted",
              text: hrs,
              title: `${hrs} with agent work`,
            }),
            showTokens(h("span", { class: "stats-proj-num" }), sess.tokens.out),
            h("span", { class: "stats-proj-num" }, [valueNode(sess.values, "api", env.currency)]),
          ])
        );
      }
      card.appendChild(sessList);
    }

    // 4. Folders (up to 3 by output; omitted for single-folder projects where Rust sends [])
    if (detail.folders.length > 0) {
      card.appendChild(h("div", { class: "stats-proj-section-lab", text: "Folders" }));
      card.appendChild(
        h("div", { class: "stats-proj-dfold-head" }, [
          h("span", { text: "Folder" }),
          h("span", { class: "stats-proj-num", text: "Output" }),
          h("span", { class: "stats-proj-num", text: apiColHead }),
        ])
      );
      const folderList = h("div", { class: "stats-proj-dlist" });
      for (const [folderName, tokensOut, values] of detail.folders) {
        folderList.appendChild(
          h("div", { class: "stats-proj-dfold" }, [
            h("span", { class: "stats-proj-tr", text: folderName, title: folderName }),
            showTokens(h("span", { class: "stats-proj-num" }), tokensOut),
            h("span", { class: "stats-proj-num" }, [valueNode(values, "api", env.currency)]),
          ])
        );
      }
      card.appendChild(folderList);
    }

    return card;
  }

  function paintDetail() {
    clear(detailCard);
    const head = h("div", { class: "ch stats-proj-dhead" });
    if (state.detail !== null && state.detailError === null) {
      head.appendChild(
        h("span", { class: "t", text: state.detail.name, title: state.detail.name })
      );
      const orgName = parentOrgName(data.nodes, state.detailKey);
      const share = shareText(state.detail.share);
      const subParts = [];
      if (orgName) subParts.push(orgName);
      subParts.push(`${share.text} of all work`);
      head.appendChild(
        h("span", {
          class: "s",
          text: subParts.join(" · "),
          title: share.title || undefined,
        })
      );
    } else {
      head.appendChild(h("span", { class: "t", text: "Project" }));
    }
    detailCard.appendChild(head);
    detailCard.appendChild(detailBody());
  }

  function paint() {
    paintTree();
    paintMatrix();
    paintDetail();
  }

  async function selectDetail(key) {
    const token = ++state.detailToken;
    try {
      const detail = await env.call("stats_project_detail", { key });
      if (token !== state.detailToken) return;
      validateDetail(detail);
      state.detail = detail;
      state.detailKey = key;
      state.detailError = null;
      state.detailEmpty = false;
      paintTree();
      paintDetail();
    } catch (error) {
      if (token !== state.detailToken) return;
      state.detail = null;
      state.detailKey = key;
      state.detailError = errorMessage(error);
      state.detailEmpty = Boolean(error && error.name === "EmptyRange");
      paintTree();
      paintDetail();
    }
  }

  paint();
  const first = data.nodes.find((node) => node.kind === "project" && node.key !== null);
  if (first) await selectDetail(first.key);
}
