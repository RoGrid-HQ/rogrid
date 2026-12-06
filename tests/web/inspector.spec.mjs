// Zero-dependency behavioral tests for the embedded V4 Inspector UI (`app.js`).
// Run with: `node --test tests/web/inspector.spec.mjs`

import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const APP_JS_PATH = path.resolve(__dirname, "../../crates/rogrid/web/inspector/app.js");
const APP_JS_SOURCE = fs.readFileSync(APP_JS_PATH, "utf8");

class FakeClassList {
  constructor(node) {
    this.node = node;
    this.set = new Set();
  }
  _syncFrom(cls) {
    this.set = new Set(String(cls || "").split(/\s+/).filter(Boolean));
  }
  add(...names) {
    for (const n of names) if (n) this.set.add(n);
    this.node._className = [...this.set].join(" ");
  }
  remove(...names) {
    for (const n of names) this.set.delete(n);
    this.node._className = [...this.set].join(" ");
  }
  toggle(name, force) {
    const on = force !== undefined ? Boolean(force) : !this.set.has(name);
    if (on) this.set.add(name);
    else this.set.delete(name);
    this.node._className = [...this.set].join(" ");
    return on;
  }
  contains(name) {
    return this.set.has(name);
  }
}

class FakeNode {
  constructor(tag, id = "") {
    this.tagName = tag.toUpperCase();
    this.id = id;
    this._className = "";
    this.classList = new FakeClassList(this);
    this.children = [];
    this.parentNode = null;
    this.attributes = new Map();
    this.dataset = {};
    this.style = {};
    this.listeners = new Map();
    this._textContent = "";
    this.value = "";
    this.type = "";
    this.clearCount = 0;
  }
  get className() {
    return this._className;
  }
  set className(val) {
    this._className = String(val || "");
    this.classList._syncFrom(this._className);
  }
  get firstChild() {
    return this.children[0] || null;
  }
  get textContent() {
    if (this.children.length === 0) return this._textContent;
    return this.children.map((c) => c.textContent).join("");
  }
  set textContent(v) {
    this.children = [];
    this._textContent = String(v);
  }
  appendChild(child) {
    if (child.tagName === "#FRAGMENT") {
      for (const c of child.children) {
        c.parentNode = this;
        this.children.push(c);
      }
      child.children = [];
      return child;
    }
    child.parentNode = this;
    this.children.push(child);
    return child;
  }
  removeChild(child) {
    const idx = this.children.indexOf(child);
    if (idx !== -1) {
      this.children.splice(idx, 1);
      child.parentNode = null;
      this.clearCount++;
    }
    return child;
  }
  setAttribute(k, v) {
    this.attributes.set(k, String(v));
  }
  getAttribute(k) {
    return this.attributes.has(k) ? this.attributes.get(k) : null;
  }
  hasAttribute(k) {
    return this.attributes.has(k);
  }
  addEventListener(evt, fn) {
    if (!this.listeners.has(evt)) this.listeners.set(evt, []);
    this.listeners.get(evt).push(fn);
  }
  dispatch(evt, eventObj = {}) {
    const ev = { target: this, preventDefault() {}, ...eventObj };
    for (const fn of this.listeners.get(evt) || []) fn(ev);
  }
  contains(other) {
    if (other === this) return true;
    return this.children.some((c) => c.contains && c.contains(other));
  }
  closest(selector) {
    if (selector.startsWith(".")) {
      const cls = selector.slice(1);
      let cur = this;
      while (cur) {
        if (cur.classList && cur.classList.contains(cls)) return cur;
        cur = cur.parentNode;
      }
    }
    return null;
  }
  querySelector(selector) {
    return this.querySelectorAll(selector)[0] || null;
  }
  querySelectorAll(selector) {
    const out = [];
    const match = (n) => {
      if (selector === ".net-row.selected") {
        return n.classList.contains("net-row") && n.classList.contains("selected");
      }
      const seqM = selector.match(/^\.net-row\[data-seq="(\d+)"\]$/);
      if (seqM) {
        return n.classList.contains("net-row") && String(n.dataset.seq) === seqM[1];
      }
      if (selector.startsWith(".")) return n.classList.contains(selector.slice(1));
      return false;
    };
    const walk = (n) => {
      for (const c of n.children) {
        if (match(c)) out.push(c);
        walk(c);
      }
    };
    walk(this);
    return out;
  }
  scrollIntoView() {}
}

function createHarness({ hash = "", fetchImpl }) {
  const ids = [
    "auth-gate", "auth-form", "auth-input", "auth-error", "workspace",
    "project-name", "live-dot", "session-label", "stale-pill",
    "session-picker", "session-btn", "session-menu", "pause-btn", "clear-btn",
    "view-network", "view-state", "view-endpoints", "err-count", "net-search",
    "net-rows", "net-footer-status", "net-detail", "state-rail-list",
    "state-rail-footer", "state-title", "state-src", "state-snapshot-body",
    "mutations-count", "mutations-rows", "endpoints-summary", "ep-search",
    "ep-sort", "ep-rows", "ep-cli-copy",
  ];
  const byId = new Map();
  for (const id of ids) byId.set(id, new FakeNode("div", id));
  byId.get("session-menu").classList.add("hidden");
  byId.get("auth-gate").classList.add("hidden");

  const navTabs = ["network", "state", "endpoints"].map((tab) => {
    const b = new FakeNode("button");
    b.className = "nav-tab" + (tab === "network" ? " active" : "");
    b.setAttribute("data-tab", tab);
    b.setAttribute("aria-selected", tab === "network" ? "true" : "false");
    return b;
  });
  const filterBtns = ["all", "request", "event", "errors"].map((f) => {
    const b = new FakeNode("button");
    b.className = "seg-btn" + (f === "all" ? " active" : "");
    b.setAttribute("data-filter", f);
    return b;
  });
  const stateBtns = ["tree", "json"].map((m) => {
    const b = new FakeNode("button");
    b.className = "seg-btn" + (m === "tree" ? " active" : "");
    b.setAttribute("data-mode", m);
    return b;
  });

  const docListeners = new Map();
  const storage = new Map();
  const replacedUrls = [];
  let pendingTimer = null;

  const document = {
    hidden: false,
    activeElement: null,
    getElementById: (id) => byId.get(id) || null,
    createElement: (tag) => new FakeNode(tag),
    createTextNode: (txt) => {
      const n = new FakeNode("#TEXT");
      n._textContent = String(txt);
      return n;
    },
    createDocumentFragment: () => new FakeNode("#FRAGMENT"),
    querySelectorAll: (sel) => {
      if (sel === ".nav-tab") return navTabs;
      if (sel === "#net-filter-group .seg-btn") return filterBtns;
      if (sel === "#state-view-toggle .seg-btn") return stateBtns;
      return [];
    },
    addEventListener: (evt, fn) => {
      if (!docListeners.has(evt)) docListeners.set(evt, []);
      docListeners.get(evt).push(fn);
    },
  };

  const sandbox = {
    window: { location: { hash, pathname: "/inspector", search: "" } },
    document,
    sessionStorage: {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
    },
    history: {
      replaceState: (_s, _t, url) => replacedUrls.push(url),
    },
    navigator: {},
    fetch: fetchImpl,
    setTimeout: (fn) => {
      pendingTimer = fn;
      return 1;
    },
    clearTimeout: () => {
      pendingTimer = null;
    },
    encodeURIComponent,
    Map,
    JSON,
    Date,
    Number,
    String,
    Boolean,
    Array,
    Object,
    Math,
    Error,
  };

  vm.runInNewContext(APP_JS_SOURCE, sandbox, { filename: "app.js" });

  return {
    byId,
    storage,
    replacedUrls,
    filterBtns,
    navTabs,
    async flushPoll() {
      // Allow current microtasks to settle, then trigger scheduled poll timer
      for (let i = 0; i < 6; i++) await Promise.resolve();
      if (pendingTimer) {
        const fn = pendingTimer;
        pendingTimer = null;
        fn();
        for (let i = 0; i < 6; i++) await Promise.resolve();
      }
    },
    async settle() {
      for (let i = 0; i < 8; i++) await Promise.resolve();
    },
  };
}

const SAMPLE_EVENTS = [
  {
    seq: 1,
    receivedAt: Date.now() - 2000,
    direction: "c2s",
    endpoint: "Movement::updatePos",
    kind: "unreliable",
    player: { name: "Alice", userId: 1 },
    outcome: "ok",
    durationMs: 0.1,
    approxBytes: 24,
    args: ["north"],
  },
  {
    seq: 2,
    receivedAt: Date.now() - 1000,
    direction: "c2s",
    endpoint: "Shop::buyItem",
    kind: "request",
    player: { name: "Bob", userId: 2 },
    outcome: "rejected",
    detail: "NotEnoughGold",
    durationMs: 1.5,
    approxBytes: 40,
    args: ["void_blade", 1],
    params: [
      { name: "itemId", type: "string" },
      { name: "qty", type: "number" },
    ],
    reply: "NotEnoughGold",
    checks: [
      { index: 1, label: "isAlive", outcome: "pass", durationMs: 0.02 },
      { index: 2, label: "hasGold", outcome: "reject", durationMs: 0.05 },
    ],
  },
];

test("app.js extracts hash token, scrubs URL, renders events, skips idle DOM rebuilds, and handles O(1) click + search + epoch reset", async () => {
  const token = "a".repeat(64);
  const requests = [];
  let pollStep = 0;

  const h = createHarness({
    hash: `#t=${token}`,
    fetchImpl: async (url, opts) => {
      requests.push({ url, opts });
      pollStep++;
      let payload;
      if (pollStep === 1) {
        payload = {
          ok: true,
          epoch: 100,
          projectName: "DungeonRPG",
          latestBuildId: 1,
          sessionBuildId: 1,
          sessionId: "s-1",
          live: true,
          staleBuild: false,
          sessions: [{ sessionId: "s-1", live: true, eventCount: 2, failureCount: 1 }],
          events: SAMPLE_EVENTS,
        };
      } else if (pollStep === 2) {
        // Idle poll: 0 new events!
        payload = {
          ok: true,
          epoch: 100,
          projectName: "DungeonRPG",
          latestBuildId: 1,
          sessionBuildId: 1,
          sessionId: "s-1",
          live: true,
          staleBuild: false,
          sessions: [{ sessionId: "s-1", live: true, eventCount: 2, failureCount: 1 }],
          events: [],
        };
      } else {
        // Server restarted with new epoch!
        payload = {
          ok: true,
          epoch: 200,
          projectName: "DungeonRPG",
          latestBuildId: 2,
          sessionBuildId: 2,
          sessionId: "s-2",
          live: true,
          staleBuild: false,
          sessions: [{ sessionId: "s-2", live: true, eventCount: 1, failureCount: 0 }],
          events: [
            {
              seq: 1,
              receivedAt: Date.now(),
              direction: "s2c",
              endpoint: "Hud::notify",
              kind: "event",
              player: { name: "Alice", userId: 1 },
              outcome: "ok",
              durationMs: 0,
              approxBytes: 12,
              args: ["welcome"],
            },
          ],
        };
      }
      const txt = JSON.stringify(payload);
      return { ok: true, status: 200, text: async () => txt, json: async () => payload };
    },
  });

  await h.settle();

  // 1. Token extracted, saved to sessionStorage, stripped from URL, sent via Bearer GET
  assert.equal(h.storage.get("rogrid_inspector_token"), token);
  assert.deepEqual(h.replacedUrls, ["/inspector"]);
  assert.equal(requests[0].opts.method, "GET");
  assert.equal(requests[0].opts.headers.Authorization, `Bearer ${token}`);
  assert.equal(h.byId.get("project-name").textContent, "DungeonRPG");

  // 2. Initial render: 2 rows newest-first, newest (#2) selected, detail shows check pipeline
  const netRows = h.byId.get("net-rows");
  const netDetail = h.byId.get("net-detail");
  assert.equal(netRows.children.length, 2);
  assert.equal(netRows.children[0].dataset.seq, "2");
  assert.ok(netRows.children[0].classList.contains("selected"));
  assert.ok(netDetail.textContent.includes("hasGold"));
  assert.ok(netDetail.textContent.includes("void_blade"));

  // 3. Idle poll with 0 new events performs ZERO DOM clears on #net-rows or #net-detail!
  const rowsClearsBefore = netRows.clearCount;
  const detailClearsBefore = netDetail.clearCount;
  await h.flushPoll();
  assert.equal(requests.length, 2);
  assert.ok(requests[1].url.includes("since=2"));
  assert.equal(netRows.clearCount, rowsClearsBefore, "idle poll must not rebuild #net-rows");
  assert.equal(netDetail.clearCount, detailClearsBefore, "idle poll must not rebuild #net-detail");

  // 4. Delegated O(1) click on row #1 updates selection & detail without clearing #net-rows
  const row1 = netRows.children[1];
  netRows.dispatch("click", { target: row1 });
  assert.equal(netRows.clearCount, rowsClearsBefore, "clicking row must not rebuild table");
  assert.ok(row1.classList.contains("selected"));
  assert.ok(!netRows.children[0].classList.contains("selected"));
  assert.ok(netDetail.textContent.includes("Movement.updatePos"));

  // 5. Pre-indexed search filters by payload argument (`void_blade`)
  const searchInput = h.byId.get("net-search");
  searchInput.value = "void_blade";
  searchInput.dispatch("input", { target: searchInput });
  assert.equal(netRows.children.length, 1);
  assert.equal(netRows.children[0].dataset.seq, "2");

  // Clear search before epoch-reset poll
  searchInput.value = "";
  searchInput.dispatch("input", { target: searchInput });
  assert.equal(netRows.children.length, 2);

  // 6. Server restart (new epoch) resets old client events and renders fresh stream
  await h.flushPoll();
  assert.equal(netRows.children.length, 1);
  assert.ok(netRows.children[0].textContent.includes("Hud.notify"));
});

test("app.js shows auth gate on HTTP 401", async () => {
  const h = createHarness({
    hash: `#t=${"b".repeat(64)}`,
    fetchImpl: async () => ({ ok: false, status: 401, text: async () => "{}" }),
  });
  await h.settle();
  assert.ok(!h.byId.get("auth-gate").classList.contains("hidden"));
  assert.ok(h.byId.get("workspace").classList.contains("hidden"));
  assert.ok(h.byId.get("auth-error").textContent.includes("Invalid or expired"));
});

test("app.js State tab counts rendered diffs accurately and highlights array paths without extra dots", async () => {
  const token = "c".repeat(64);
  const now = Date.now();
  const h = createHarness({
    hash: `#t=${token}`,
    fetchImpl: async (url) => {
      let payload;
      if (url.includes("/v1/inspect/state")) {
        payload = {
          ok: true,
          epoch: 10,
          projectName: "Basic",
          latestBuildId: 1,
          sessionBuildId: 1,
          sessionId: "s-st-1",
          live: true,
          staleBuild: false,
          sessions: [{ sessionId: "s-st-1", live: true, eventCount: 0, failureCount: 0 }],
          declaredStates: [],
          global: {},
          player: {
            "Profile::data": {
              key: "Profile::data",
              src: "src/server/Profile.luau:9",
              players: {
                Alice: {
                  value: { coins: 125, inventory: ["StarterSword"] },
                  updatedAt: now,
                },
              },
            },
          },
          hydrated: [{ name: "Alice", userId: 1 }],
          mutations: [
            {
              key: "Profile::data",
              player: { name: "Alice", userId: 1 },
              source: "src/server/main.luau:12",
              receivedAt: now,
              diffs: [
                { path: "coins", old: 0, new: 125 },
                { path: "inventory[1]", old: { t: "nil" }, new: "StarterSword" },
              ],
            },
          ],
        };
      } else {
        payload = {
          ok: true,
          epoch: 10,
          projectName: "Basic",
          latestBuildId: 1,
          sessionBuildId: 1,
          sessionId: "s-st-1",
          live: true,
          staleBuild: false,
          sessions: [{ sessionId: "s-st-1", live: true, eventCount: 0, failureCount: 0 }],
          events: [],
        };
      }
      const txt = JSON.stringify(payload);
      return { ok: true, status: 200, text: async () => txt, json: async () => payload };
    },
  });

  await h.settle();
  // Click the State tab
  h.navTabs[1].dispatch("click", { target: h.navTabs[1] });
  await h.settle();

  assert.equal(h.byId.get("mutations-count").textContent, "2 diffs (1 write)");
  const mutText = h.byId.get("mutations-rows").textContent;
  assert.ok(mutText.includes("Profile.data[Alice].inventory[1]"), mutText);
  assert.ok(!mutText.includes("inventory.[1]"), mutText);

  // Verify the array element row in the State tree received the `changed` highlight
  const treeRows = h.byId.get("state-snapshot-body").children;
  const changedRows = treeRows.filter((r) => r.classList.contains("changed"));
  assert.equal(changedRows.length, 2, "both coins and inventory[1] rows must highlight as changed");
});
