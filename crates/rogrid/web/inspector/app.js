"use strict";

(function () {
  const STORAGE_KEY = "rogrid_inspector_token";
  const POLL_MS = 350;
  const MAX_CLIENT_EVENTS = 1500;

  const $ = function (id) {
    return document.getElementById(id);
  };

  const dom = {
    authGate: $("auth-gate"),
    authForm: $("auth-form"),
    authInput: $("auth-input"),
    authError: $("auth-error"),
    workspace: $("workspace"),
    projectName: $("project-name"),
    liveDot: $("live-dot"),
    sessionLabel: $("session-label"),
    stalePill: $("stale-pill"),
    readonlyPill: $("readonly-pill"),
    sessionPicker: $("session-picker"),
    sessionBtn: $("session-btn"),
    sessionMenu: $("session-menu"),
    pauseBtn: $("pause-btn"),
    clearBtn: $("clear-btn"),
    viewNetwork: $("view-network"),
    viewState: $("view-state"),
    viewEndpoints: $("view-endpoints"),
    errCount: $("err-count"),
    netSearch: $("net-search"),
    netRows: $("net-rows"),
    netFooterStatus: $("net-footer-status"),
    netDetail: $("net-detail"),
    stateRailSearch: $("state-rail-search"),
    stateRailList: $("state-rail-list"),
    stateRailFooter: $("state-rail-footer"),
    stateTitle: $("state-title"),
    stateSrc: $("state-src"),
    stateEntryBar: $("state-entry-bar"),
    stateSnapshotBody: $("state-snapshot-body"),
    stateApplyBar: $("state-apply-bar"),
    mutationsCount: $("mutations-count"),
    mutationsRows: $("mutations-rows"),
    endpointsSummary: $("endpoints-summary"),
    epSearch: $("ep-search"),
    epSort: $("ep-sort"),
    epRows: $("ep-rows"),
    epCliCopy: $("ep-cli-copy"),
    epInvokeCard: $("ep-invoke-card"),
  };

  const state = {
    token: "",
    readOnly: false,
    tab: "network",
    paused: false,
    epoch: 0,
    sessionId: null,
    sessions: [],
    lastSessionsSig: "",
    latestSeq: 0,
    clearedBeforeSeq: 0,
    events: [],
    eventsBySeq: new Map(),
    selectedSeq: null,
    lastDetailSeq: undefined,
    replayOpenSeq: null,
    hasRenderedNetwork: false,
    netFilter: "all",
    netSearch: "",
    stateData: null,
    lastStateRaw: "",
    selectedStore: null,
    stateMode: "tree",
    stateRailFilter: "",
    entryFilter: "",
    collapsedGroups: {},
    editingPath: null,
    pendingTarget: null,
    pendingOps: new Map(),
    pendingJsonText: null,
    applyStatus: null,
    commandBusy: false,
    endpointsData: null,
    lastEndpointsRaw: "",
    selectedEndpointKey: null,
    lastRenderedEpKey: null,
    lastRenderedEpReadOnly: null,
    epSearch: "",
    epSort: "rejections",
    pollTimer: null,
    inFlight: false,
  };

  // --- Safe DOM helpers (textContent-only DOM construction — strict Trusted Types & CSP compliant) ---
  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function clearNode(node) {
    while (node.firstChild) {
      node.removeChild(node.firstChild);
    }
  }

  function formatClock(ms) {
    if (!ms) return "--:--:--";
    return new Date(ms).toTimeString().slice(0, 8);
  }

  function formatAgo(ms) {
    if (!ms) return "";
    const secs = Math.max(0, Math.floor((Date.now() - ms) / 1000));
    if (secs < 2) return "just now";
    if (secs < 60) return secs + "s ago";
    const mins = Math.floor(secs / 60);
    if (mins < 60) return mins + "m ago";
    return Math.floor(mins / 60) + "h ago";
  }

  function formatDuration(ev) {
    if (ev.aggregated) return "×" + (ev.count || 1) + " batched";
    if (ev.direction === "s2c") return "—";
    const ms = Number(ev.durationMs || 0);
    return ms < 0.1 ? "<0.1 ms" : ms.toFixed(1) + " ms";
  }

  function displayEndpoint(key) {
    return String(key || "").replace(/::/g, ".");
  }

  function buildEndpointCell(endpointKey, direction, extraBadge) {
    const cell = el("div", "cell-endpoint");
    cell.appendChild(el("span", "dir-arrow" + (direction === "s2c" ? " s2c" : ""), direction === "s2c" ? "S\u2192C" : "C\u2192S"));
    const epText = el("span", "");
    const str = displayEndpoint(endpointKey);
    const idx = str.lastIndexOf(".");
    if (idx !== -1) epText.appendChild(el("span", "ep-ns", str.slice(0, idx + 1)));
    epText.appendChild(el("span", "ep-fn", idx === -1 ? str : str.slice(idx + 1)));
    cell.appendChild(epText);
    if (extraBadge) cell.appendChild(extraBadge);
    return cell;
  }

  function indexEvent(ev) {
    ev._search = (
      displayEndpoint(ev.endpoint) + "\n" +
      (ev.player && ev.player.name ? ev.player.name : "") + "\n" +
      (ev.detail || "") + "\n" +
      (ev.args !== undefined ? JSON.stringify(ev.args) : "")
    ).toLowerCase();
    return ev;
  }

  function formatPreviewInline(val) {
    if (val === null || val === undefined) return "nil";
    if (typeof val === "string") return JSON.stringify(val);
    if (typeof val === "number" || typeof val === "boolean") return String(val);
    if (Array.isArray(val)) return "[" + val.length + " items]";
    if (typeof val === "object") {
      if (val.t === "nil") return "nil";
      if (val.t === "Instance") return "Instance<" + (val.class || "Instance") + ">(" + (val.path || "") + ")";
      if (val.t === "buffer" || val.t === "bytes") return val.t + "(" + (val.len || 0) + "B)";
      if (val.t && val.v !== undefined) return val.t + "(" + val.v + ")";
      if (val.t) return "<" + val.t + ">";
      return "{...}";
    }
    return String(val);
  }

  function renderSyntaxValue(container, val, indent) {
    const pad = "  ".repeat(indent);
    if (val === null || val === undefined) {
      container.appendChild(el("span", "tok-muted", "nil"));
      return;
    }
    if (typeof val === "boolean") {
      container.appendChild(el("span", "tok-bool", String(val)));
      return;
    }
    if (typeof val === "number") {
      container.appendChild(el("span", "tok-num", String(val)));
      return;
    }
    if (typeof val === "string") {
      container.appendChild(el("span", "tok-str", JSON.stringify(val)));
      return;
    }
    if (Array.isArray(val)) {
      if (val.length === 0) {
        container.appendChild(el("span", "tok-muted", "[]"));
        return;
      }
      container.appendChild(document.createTextNode("[\n"));
      val.forEach(function (item, idx) {
        container.appendChild(document.createTextNode(pad + "  "));
        renderSyntaxValue(container, item, indent + 1);
        container.appendChild(document.createTextNode(idx + 1 < val.length ? ",\n" : "\n"));
      });
      container.appendChild(document.createTextNode(pad + "]"));
      return;
    }
    if (typeof val === "object") {
      if (val.t === "nil") {
        container.appendChild(el("span", "tok-muted", "nil"));
        return;
      }
      if (val.t === "Instance") {
        container.appendChild(el("span", "tok-type", "Instance<" + (val.class || "Instance") + ">"));
        container.appendChild(el("span", "tok-muted", " " + (val.path || "")));
        return;
      }
      if (val.t === "buffer" || val.t === "bytes") {
        container.appendChild(el("span", "tok-type", val.t + "(" + (val.len || 0) + "B)"));
        if (val.hex) {
          container.appendChild(el("span", "tok-muted", " 0x" + val.hex + (val.truncated ? "..." : "")));
        }
        return;
      }
      const keys = Object.keys(val);
      if (val.t && val.v !== undefined && keys.length <= 4) {
        container.appendChild(el("span", "tok-type", String(val.t)));
        container.appendChild(document.createTextNode("("));
        container.appendChild(el("span", "tok-num", String(val.v)));
        container.appendChild(document.createTextNode(")"));
        return;
      }
      if (keys.length === 0) {
        container.appendChild(el("span", "tok-muted", "{}"));
        return;
      }
      container.appendChild(document.createTextNode("{\n"));
      keys.forEach(function (k, idx) {
        container.appendChild(document.createTextNode(pad + "  "));
        container.appendChild(el("span", "tok-key", k));
        container.appendChild(document.createTextNode(" = "));
        renderSyntaxValue(container, val[k], indent + 1);
        container.appendChild(document.createTextNode(idx + 1 < keys.length ? ",\n" : "\n"));
      });
      container.appendChild(document.createTextNode(pad + "}"));
    }
  }

  function copyText(text, btn) {
    if (!navigator.clipboard) return;
    navigator.clipboard.writeText(text).then(function () {
      if (!btn) return;
      const prev = btn.textContent;
      btn.textContent = "Copied";
      setTimeout(function () {
        btn.textContent = prev;
      }, 1100);
    }).catch(function () {});
  }

  // --- Auth & Token Bootstrap ---
  function loadToken() {
    const match = (window.location.hash || "").match(/(?:^#|&)t=([a-fA-F0-9]{16,128})/);
    if (match && match[1]) {
      state.token = match[1];
      try { sessionStorage.setItem(STORAGE_KEY, state.token); } catch (_) {}
      try { history.replaceState(null, "", window.location.pathname + window.location.search); } catch (_) {}
      return true;
    }
    try {
      const saved = sessionStorage.getItem(STORAGE_KEY);
      if (saved) {
        state.token = saved;
        return true;
      }
    } catch (_) {}
    return false;
  }

  function apiGetText(path) {
    return fetch(path, {
      method: "GET",
      headers: { Authorization: "Bearer " + state.token },
      cache: "no-store",
    }).then(function (res) {
      if (res.status === 401) {
        showAuthGate("Invalid or expired session token. Paste the token from .rogrid/companion.json.");
        throw new Error("unauthorized");
      }
      if (!res.ok) throw new Error("HTTP " + res.status);
      return res.text();
    });
  }

  function apiGet(path) {
    return apiGetText(path).then(JSON.parse);
  }

  function apiPostJson(path, body) {
    return fetch(path, {
      method: "POST",
      headers: {
        Authorization: "Bearer " + state.token,
        "Content-Type": "application/json",
      },
      body: JSON.stringify(body),
      cache: "no-store",
    }).then(function (res) {
      if (res.status === 401) {
        showAuthGate("Invalid or expired session token. Paste the token from .rogrid/companion.json.");
        throw new Error("unauthorized");
      }
      return res.text().then(function (txt) {
        let parsed = null;
        try { parsed = JSON.parse(txt); } catch (_) { parsed = { ok: false, error: txt || ("HTTP " + res.status) }; }
        return { status: res.status, data: parsed };
      });
    });
  }

  function sleepMs(ms) {
    return new Promise(function (resolve) { setTimeout(resolve, ms); });
  }

  function runInspectorCommand(payload) {
    if (state.readOnly) {
      return Promise.resolve({ ok: false, status: "failed", error: "Inspector is running in --read-only mode" });
    }
    const reqBody = Object.assign({}, payload);
    if (state.sessionId && !reqBody.sessionId) reqBody.sessionId = state.sessionId;
    return apiPostJson("/v1/inspect/command", reqBody).then(function (submitted) {
      if (submitted.status !== 202 && submitted.status !== 200) {
        return {
          ok: false,
          status: "failed",
          error: (submitted.data && submitted.data.error) || ("HTTP " + submitted.status),
        };
      }
      const cmdId = submitted.data && submitted.data.id;
      if (!cmdId) {
        return { ok: false, status: "failed", error: "missing command id from companion server" };
      }
      const deadline = Date.now() + 16500;
      function pollCmd() {
        return apiGet("/v1/inspect/command/" + encodeURIComponent(cmdId)).then(function (res) {
          if (res.status !== "pending") {
            return res;
          }
          if (Date.now() >= deadline) {
            return {
              ok: false,
              id: cmdId,
              status: "timeout",
              error: "timed out waiting for Play Solo (command may still complete)",
            };
          }
          return sleepMs(90).then(pollCmd);
        });
      }
      return pollCmd();
    });
  }

  function getKnownPlayers() {
    const byKey = {};
    const out = [];
    function addPlayer(p) {
      if (!p || !p.name) return;
      const k = p.userId ? "id:" + p.userId : "n:" + p.name;
      if (byKey[k]) return;
      byKey[k] = true;
      out.push({ name: p.name, userId: p.userId || 0 });
    }
    if (state.stateData) {
      (state.stateData.players || []).forEach(addPlayer);
      (state.stateData.hydrated || []).forEach(addPlayer);
    }
    for (let i = state.events.length - 1; i >= 0 && out.length < 32; i--) {
      if (state.events[i].player) addPlayer(state.events[i].player);
    }
    return out;
  }

  function isPreviewTruncatedOrLossy(val) {
    if (val === null || val === undefined || typeof val !== "object") return false;
    if (Array.isArray(val)) return val.some(isPreviewTruncatedOrLossy);
    if (val.truncated === true || val.__truncated === true) return true;
    const keys = Object.keys(val);
    if (val.t && keys.length <= 4) {
      if (val.t === "nil" || val.t === "EnumItem") return false;
      return true;
    }
    return keys.some(function (k) { return isPreviewTruncatedOrLossy(val[k]); });
  }

  function unboxPreviewForJson(val) {
    if (val === null || val === undefined) return null;
    if (typeof val !== "object") return val;
    if (Array.isArray(val)) return val.map(unboxPreviewForJson);
    const keys = Object.keys(val);
    if (val.t && keys.length <= 4) {
      if (val.t === "nil") return null;
      if (val.t === "EnumItem") return val.v;
    }
    const out = {};
    keys.forEach(function (k) { out[k] = unboxPreviewForJson(val[k]); });
    return out;
  }

  function defaultArgForType(typeStr) {
    const t = String(typeStr || "").trim();
    if (t === "number" || /^RoGrid\.(u8|u16|u32|i8|i16|i32|f32)$/.test(t)) return 0;
    if (t === "boolean") return false;
    if (t === "string") return "";
    if (t.endsWith("?")) return null;
    if (t.startsWith("{")) return [];
    const lit = t.match(/^"([^"]*)"/);
    if (lit) return lit[1];
    return "";
  }

  function showAuthGate(errMsg) {
    dom.authGate.classList.remove("hidden");
    dom.workspace.classList.add("hidden");
    if (errMsg) {
      dom.authError.textContent = errMsg;
      dom.authError.classList.remove("hidden");
    } else {
      dom.authError.classList.add("hidden");
    }
  }

  function hideAuthGate() {
    dom.authGate.classList.add("hidden");
    dom.workspace.classList.remove("hidden");
  }

  // --- Topbar & Session Chrome ---
  function updateChrome(meta) {
    if (meta.projectName && dom.projectName.textContent !== meta.projectName) {
      dom.projectName.textContent = meta.projectName;
    }
    if (Array.isArray(meta.sessions)) {
      state.sessions = meta.sessions;
    }
    if (meta.sessionId && !state.sessionId) {
      state.sessionId = meta.sessionId;
    }

    const targetId = state.sessionId || meta.sessionId;
    const cur = state.sessions.find(function (s) { return s.sessionId === targetId; });
    dom.liveDot.classList.toggle("live", Boolean(cur && cur.live));
    dom.liveDot.classList.toggle("ended", Boolean(cur && !cur.live));
    const nextLabel = cur
      ? (cur.live ? "Play Solo · " : "Ended · ") + cur.sessionId
      : "Waiting for Studio";
    if (dom.sessionLabel.textContent !== nextLabel) {
      dom.sessionLabel.textContent = nextLabel;
    }

    if (typeof meta.readOnly === "boolean") {
      state.readOnly = meta.readOnly;
      if (dom.readonlyPill) {
        dom.readonlyPill.classList.toggle("hidden", !state.readOnly);
      }
    }

    if (meta.staleBuild && meta.sessionBuildId && meta.latestBuildId) {
      dom.stalePill.textContent = "Build #" + meta.sessionBuildId + " → #" + meta.latestBuildId;
      dom.stalePill.classList.remove("hidden");
    } else {
      dom.stalePill.classList.add("hidden");
    }

    if (!dom.sessionMenu.classList.contains("hidden")) {
      renderSessionMenu();
    }
  }

  function renderSessionMenu() {
    const sig = state.sessionId + "|" + state.sessions.map(function (s) {
      return s.sessionId + ":" + (s.live ? 1 : 0) + ":" + s.eventCount;
    }).join(",");
    if (sig === state.lastSessionsSig) return;
    state.lastSessionsSig = sig;

    clearNode(dom.sessionMenu);
    if (state.sessions.length === 0) {
      dom.sessionMenu.appendChild(el("div", "empty-state", "No Studio Play sessions yet"));
      return;
    }
    const frag = document.createDocumentFragment();
    state.sessions.forEach(function (s) {
      const btn = el("button", "session-option" + (s.sessionId === state.sessionId ? " active" : ""));
      btn.type = "button";
      btn.appendChild(el("span", "", (s.live ? "● " : "○ ") + s.sessionId));
      btn.appendChild(el("span", "muted-meta", (s.live ? "live" : "ended") + " · " + s.eventCount + " ev"));
      btn.addEventListener("click", function () {
        state.sessionId = s.sessionId;
        state.latestSeq = 0;
        state.clearedBeforeSeq = 0;
        state.events = [];
        state.eventsBySeq.clear();
        state.selectedSeq = null;
        state.lastDetailSeq = undefined;
        state.hasRenderedNetwork = false;
        state.lastStateRaw = "";
        state.lastEndpointsRaw = "";
        dom.sessionMenu.classList.add("hidden");
        dom.sessionBtn.setAttribute("aria-expanded", "false");
        pollNow();
      });
      frag.appendChild(btn);
    });
    dom.sessionMenu.appendChild(frag);
  }

  // --- Network Rendering ---
  function getFilteredEvents() {
    const q = state.netSearch.trim().toLowerCase();
    return state.events.filter(function (ev) {
      if (ev.seq <= state.clearedBeforeSeq) return false;
      if (state.netFilter === "request" && ev.kind !== "request") return false;
      if (state.netFilter === "event" && ev.kind !== "event" && ev.kind !== "unreliable") return false;
      if (state.netFilter === "errors" && ev.outcome === "ok" && !ev.sizeWarn) return false;
      if (q && (ev._search || "").indexOf(q) === -1) return false;
      return true;
    });
  }

  function eventStatusBadge(ev) {
    if (ev.outcome === "rejected") {
      const failedCheck = (ev.checks || []).find(function (c) { return c.outcome === "reject"; });
      return { cls: "pill pill-rejected", text: failedCheck ? failedCheck.label : "Rejected" };
    }
    if (ev.outcome === "invalid") return { cls: "pill pill-invalid", text: "Invalid" };
    if (ev.outcome === "error") return { cls: "pill pill-rejected", text: "Error" };
    if (ev.outcome === "left") return { cls: "pill pill-muted", text: "Left" };
    if (ev.sizeWarn) return { cls: "pill pill-warn", text: (ev.approxBytes || 0) + "B warn" };
    return { cls: "pill pill-ok", text: ev.direction === "s2c" ? "Sent" : "OK" };
  }

  function buildNetworkRow(ev) {
    const row = el("div", "net-row net-grid" + (ev.seq === state.selectedSeq ? " selected" : ""));
    row.dataset.seq = String(ev.seq);
    row.appendChild(el("span", "cell-time", formatClock(ev.receivedAt)));
    row.appendChild(buildEndpointCell(ev.endpoint, ev.direction));
    row.appendChild(el("span", "cell-player", ev.player && ev.player.name ? ev.player.name : "—"));
    const st = eventStatusBadge(ev);
    const stWrap = el("div");
    stWrap.appendChild(el("span", st.cls, st.text));
    row.appendChild(stWrap);
    row.appendChild(el("span", "cell-dur", formatDuration(ev)));
    return row;
  }

  function selectNetworkSeq(nextSeq, scrollIntoView) {
    if (state.selectedSeq === nextSeq) return;
    const prevNode = dom.netRows.querySelector(".net-row.selected");
    if (prevNode) prevNode.classList.remove("selected");
    state.selectedSeq = nextSeq;
    const nextNode = dom.netRows.querySelector('.net-row[data-seq="' + nextSeq + '"]');
    if (nextNode) {
      nextNode.classList.add("selected");
      if (scrollIntoView && nextNode.scrollIntoView) {
        nextNode.scrollIntoView({ block: "nearest" });
      }
    }
    renderDetail(state.eventsBySeq.get(nextSeq) || null);
  }

  function renderNetwork() {
    state.hasRenderedNetwork = true;
    let visibleCount = 0;
    let errorCount = 0;
    for (let i = 0; i < state.events.length; i++) {
      const e = state.events[i];
      if (e.seq > state.clearedBeforeSeq) {
        visibleCount++;
        if (e.outcome !== "ok" || e.sizeWarn) errorCount++;
      }
    }
    dom.errCount.textContent = String(errorCount);

    const list = getFilteredEvents();
    clearNode(dom.netRows);

    if (list.length === 0) {
      dom.netRows.appendChild(el("div", "empty-state", visibleCount === 0
        ? "No network events yet. Press Play in Roblox Studio to start streaming."
        : "No events match the current filter."));
      dom.netFooterStatus.textContent =
        (state.paused ? "Paused · " : "Streaming · ") + visibleCount + " messages";
      renderDetail(null);
      return;
    }

    let selected = null;
    for (let i = 0; i < list.length; i++) {
      if (list[i].seq === state.selectedSeq) {
        selected = list[i];
        break;
      }
    }
    if (!selected) {
      selected = list[list.length - 1];
      state.selectedSeq = selected.seq;
    }

    const frag = document.createDocumentFragment();
    for (let i = list.length - 1; i >= 0; i--) {
      frag.appendChild(buildNetworkRow(list[i]));
    }
    dom.netRows.appendChild(frag);

    dom.netFooterStatus.textContent =
      (state.paused ? "Paused · " : "Streaming · ") + list.length + " shown (" + visibleCount + " total)";
    renderDetail(selected);
  }

  function renderDetail(ev) {
    const seqKey = ev ? ev.seq : null;
    if (seqKey === state.lastDetailSeq) return;
    state.lastDetailSeq = seqKey;

    clearNode(dom.netDetail);
    if (!ev) {
      dom.netDetail.appendChild(el("div", "empty-state", "Select a network event to inspect its checks pipeline, decoded payload, and outcome."));
      return;
    }

    const head = el("div", "detail-header");
    const titleGroup = el("div", "detail-title-group");
    const epRow = el("div", "detail-ep-row");
    epRow.appendChild(el("span", "detail-ep", displayEndpoint(ev.endpoint)));
    epRow.appendChild(el("span", "kind-tag", ev.kind + " · " + (ev.direction === "s2c" ? "S→C" : "C→S")));
    titleGroup.appendChild(epRow);

    const metaRow = el("div", "detail-ep-row");
    if (ev.src) metaRow.appendChild(el("span", "source-tag", ev.src));
    const pName = ev.player && ev.player.name ? ev.player.name : "Server";
    metaRow.appendChild(el("span", "muted-meta", pName + " · " + formatClock(ev.receivedAt) + " · " + formatDuration(ev)));
    titleGroup.appendChild(metaRow);
    head.appendChild(titleGroup);

    const actionsWrap = el("div", "detail-header-actions");
    const canReplay = ev.direction === "c2s" && !ev.aggregated && !state.readOnly;
    if (canReplay) {
      const replayBtn = el("button", "top-btn" + (state.replayOpenSeq === ev.seq ? " accent" : ""), "Replay");
      replayBtn.type = "button";
      replayBtn.addEventListener("click", function () {
        state.replayOpenSeq = state.replayOpenSeq === ev.seq ? null : ev.seq;
        state.lastDetailSeq = undefined;
        renderDetail(ev);
      });
      actionsWrap.appendChild(replayBtn);
    }

    const copyBtn = el("button", "top-btn", "Copy JSON");
    copyBtn.type = "button";
    copyBtn.addEventListener("click", function () {
      const clean = Object.assign({}, ev);
      delete clean._search;
      copyText(JSON.stringify(clean, null, 2), copyBtn);
    });
    actionsWrap.appendChild(copyBtn);
    head.appendChild(actionsWrap);
    dom.netDetail.appendChild(head);

    const body = el("div", "detail-body");

    if (ev.direction === "c2s") {
      const pipeSec = el("div");
      pipeSec.appendChild(el("div", "section-label", "Server Validation & Checks"));
      const track = el("div", "pipeline-wrap");

      const typesPassed = ev.outcome !== "invalid";
      const typesNode = el("span", "check-step " + (typesPassed ? "pass" : "fail"));
      typesNode.appendChild(el("span", "", (typesPassed ? "✓ " : "✕ ") + "Types"));
      track.appendChild(typesNode);

      (ev.checks || []).forEach(function (ch) {
        track.appendChild(el("span", "pipe-arrow", "→"));
        const ok = ch.outcome === "pass";
        const node = el("span", "check-step " + (ok ? "pass" : "fail"));
        node.appendChild(el("span", "", (ok ? "✓ " : "✕ ") + ch.label));
        if (typeof ch.durationMs === "number") {
          node.appendChild(el("span", "check-ms", ch.durationMs.toFixed(2) + "ms"));
        }
        track.appendChild(node);
      });
      pipeSec.appendChild(track);
      body.appendChild(pipeSec);
    }

    if (ev.outcome === "rejected") {
      body.appendChild(el("div", "verdict-box", "Rejected: " + (ev.detail ? JSON.stringify(ev.detail) : "Request rejected")));
    } else if (ev.outcome === "invalid") {
      body.appendChild(el("div", "verdict-box invalid", "Invalid payload: " + (ev.detail || "failed type validation")));
    } else if (ev.outcome === "error") {
      body.appendChild(el("div", "verdict-box", "Server error: " + (ev.detail || "handler threw")));
    } else if (ev.sizeWarn) {
      body.appendChild(el("div", "verdict-box warn", "Unreliable payload ~" + (ev.approxBytes || 0) + "B approaches Roblox's ~900B silent drop limit."));
    }

    if (canReplay && state.replayOpenSeq === ev.seq) {
      const defPlayer = ev.player
        ? (ev.player.userId ? String(ev.player.userId) : (ev.player.name || ""))
        : "";
      body.appendChild(buildInvokeDrawer({
        title: "Replay / Invoke in Play Solo",
        endpointKey: ev.endpoint,
        wire: ev.wire || "standard",
        defaultPlayer: defPlayer,
        defaultArgs: isPreviewTruncatedOrLossy(ev.args) ? "[]" : JSON.stringify(unboxPreviewForJson(ev.args || [])),
        lossyWarning: isPreviewTruncatedOrLossy(ev.args)
          ? "Captured args contained truncated/non-JSON preview values — enter explicit JSON args below."
          : "",
        buttonLabel: "Send",
      }));
    }

    const argsSec = el("div");
    argsSec.appendChild(el("div", "section-label", "Payload (" + (ev.approxBytes || 0) + "B approx)"));
    const argsCode = el("pre", "code-card");
    const argsVal = Array.isArray(ev.args) && ev.params && ev.params.length === ev.args.length
      ? ev.params.reduce(function (acc, p, idx) {
          acc[p.name + " : " + p.type] = ev.args[idx];
          return acc;
        }, {})
      : ev.args;
    renderSyntaxValue(argsCode, argsVal, 0);
    argsSec.appendChild(argsCode);
    body.appendChild(argsSec);

    if (ev.reply !== undefined && ev.reply !== null) {
      const repSec = el("div");
      repSec.appendChild(el("div", "section-label", "Reply" + (ev.returnType ? " (" + ev.returnType + ")" : "")));
      const repCode = el("pre", "code-card");
      renderSyntaxValue(repCode, ev.reply, 0);
      repSec.appendChild(repCode);
      body.appendChild(repSec);
    }

    dom.netDetail.appendChild(body);

    const cliText = "rogrid inspect events --endpoint " + displayEndpoint(ev.endpoint) +
      (ev.outcome !== "ok" ? " --outcome " + ev.outcome : "");
    const cliBar = el("div", "cli-bar");
    cliBar.appendChild(el("span", "cli-cmd", cliText));
    const cliCopy = el("button", "cli-copy-inline", "Copy CLI");
    cliCopy.type = "button";
    cliCopy.addEventListener("click", function () { copyText(cliText, cliCopy); });
    cliBar.appendChild(cliCopy);
    dom.netDetail.appendChild(cliBar);
  }

  function buildInvokeDrawer(cfg) {
    const drawer = el("div", "replay-drawer");
    const headRow = el("div", "replay-row");
    headRow.appendChild(el("span", "section-label", cfg.title));

    const isStandardWire = cfg.wire === "standard";
    const rawLabel = el("label", "raw-toggle");
    const rawCheck = el("input");
    rawCheck.type = "checkbox";
    rawCheck.disabled = !isStandardWire;
    rawLabel.appendChild(rawCheck);
    rawLabel.appendChild(el("span", "", isStandardWire ? "--raw (bypass arg schema)" : "--raw (standard wire only)"));
    headRow.appendChild(rawLabel);
    drawer.appendChild(headRow);

    if (cfg.lossyWarning) {
      drawer.appendChild(el("div", "apply-msg err", cfg.lossyWarning));
    }

    const ctrlRow = el("div", "replay-row");
    const knownPlayers = getKnownPlayers();
    const playerInput = knownPlayers.length > 0 ? el("select", "select-input") : el("input", "search-input");
    if (knownPlayers.length > 0) {
      playerInput.style.flex = "1";
      knownPlayers.forEach(function (p) {
        const opt = el("option", "", p.name + (p.userId ? " (" + p.userId + ")" : ""));
        opt.value = p.userId ? ("id:" + p.userId) : ("name:" + p.name);
        if (cfg.defaultPlayer && (String(p.userId) === cfg.defaultPlayer || p.name === cfg.defaultPlayer)) {
          opt.selected = true;
        }
        playerInput.appendChild(opt);
      });
      const hasDefault = knownPlayers.some(function (p) {
        return cfg.defaultPlayer && (String(p.userId) === cfg.defaultPlayer || p.name === cfg.defaultPlayer);
      });
      if (cfg.defaultPlayer && !hasDefault) {
        const opt = el("option", "", cfg.defaultPlayer);
        opt.value = "raw:" + cfg.defaultPlayer;
        opt.selected = true;
        playerInput.appendChild(opt);
      }
    } else {
      playerInput.type = "text";
      playerInput.placeholder = "Player name or UserId";
      playerInput.value = cfg.defaultPlayer || "";
      playerInput.style.flex = "1";
    }
    ctrlRow.appendChild(playerInput);

    const sendBtn = el("button", "primary-btn", cfg.buttonLabel || "Send");
    sendBtn.type = "button";
    ctrlRow.appendChild(sendBtn);
    drawer.appendChild(ctrlRow);

    const argsTa = el("textarea", "code-card json-editor");
    argsTa.style.minHeight = "56px";
    argsTa.value = cfg.defaultArgs || "[]";
    drawer.appendChild(argsTa);

    const statusLine = el("div", "apply-msg", "Runs server validation, checks, and handler with reply captured here.");
    drawer.appendChild(statusLine);

    sendBtn.addEventListener("click", function () {
      const rawPlayerVal = (playerInput.value || "").trim();
      if (!rawPlayerVal) {
        statusLine.className = "apply-msg err";
        statusLine.textContent = "Choose a live player name or UserId first.";
        return;
      }
      let playerVal = rawPlayerVal;
      if (rawPlayerVal.indexOf("id:") === 0) {
        playerVal = Number(rawPlayerVal.slice(3));
      } else if (rawPlayerVal.indexOf("name:") === 0) {
        playerVal = rawPlayerVal.slice(5);
      } else if (rawPlayerVal.indexOf("raw:") === 0) {
        playerVal = rawPlayerVal.slice(4);
      }
      let parsedArgs;
      try {
        parsedArgs = JSON.parse(argsTa.value || "[]");
      } catch (err) {
        statusLine.className = "apply-msg err";
        statusLine.textContent = "Invalid JSON args: " + err.message;
        return;
      }
      if (!Array.isArray(parsedArgs)) {
        statusLine.className = "apply-msg err";
        statusLine.textContent = "Arguments must be a JSON array, e.g. [\"Sword\", 1].";
        return;
      }
      sendBtn.disabled = true;
      statusLine.className = "apply-msg";
      statusLine.textContent = "Executing in Play Solo...";
      runInspectorCommand({
        kind: "callEndpoint",
        endpoint: cfg.endpointKey,
        player: playerVal,
        args: parsedArgs,
        raw: Boolean(rawCheck.checked),
      }).then(function (resp) {
        sendBtn.disabled = false;
        if (resp.status === "completed" && resp.result) {
          const outcome = resp.result.outcome || "ok";
          const detail = resp.result.detail ? " (" + resp.result.detail + ")" : "";
          const reply = resp.result.reply !== undefined && resp.result.reply !== null
            ? " · reply: " + JSON.stringify(resp.result.reply)
            : "";
          statusLine.className = outcome === "ok" ? "apply-msg ok" : "apply-msg err";
          statusLine.textContent = "Outcome: " + outcome + detail + reply;
          state.lastEndpointsRaw = "";
          pollNow();
        } else {
          statusLine.className = "apply-msg err";
          statusLine.textContent = resp.error || "Command failed";
        }
      }).catch(function (err) {
        sendBtn.disabled = false;
        statusLine.className = "apply-msg err";
        statusLine.textContent = String(err && err.message ? err.message : err);
      });
    });

    return drawer;
  }

  // --- State Rendering (Scalable Rail + Inline/JSON Live Editing) ---
  function hasPendingStateEdits() {
    return state.pendingOps.size > 0 || state.pendingJsonText !== null || state.editingPath !== null;
  }

  function clearPendingStateEdits() {
    state.editingPath = null;
    state.pendingTarget = null;
    state.pendingOps.clear();
    state.pendingJsonText = null;
    state.applyStatus = null;
  }

  function bindPendingTarget(activeMeta, selectedEntry) {
    state.pendingTarget = {
      key: activeMeta ? activeMeta.key : null,
      stateKind: activeMeta ? activeMeta.stateKind : null,
      entry: selectedEntry ? selectedEntry.id : null,
    };
  }

  function resolveFieldSchema(rootSchema, pathSegments) {
    let cur = rootSchema;
    let isOptional = false;
    for (let i = 0; i < pathSegments.length; i++) {
      if (!cur || typeof cur !== "object") return { schema: null, optional: false };
      if (cur.kind === "optional") {
        cur = cur.inner;
      }
      if (!cur) return { schema: null, optional: false };
      const seg = pathSegments[i];
      if (cur.kind === "record" && Array.isArray(cur.fields)) {
        const f = cur.fields.find(function (x) { return x.name === seg; });
        if (!f) return { schema: null, optional: false };
        isOptional = Boolean(f.optional);
        cur = f.schema;
      } else if (cur.kind === "map") {
        isOptional = true;
        cur = cur.value;
      } else {
        return { schema: null, optional: false };
      }
    }
    if (cur && cur.kind === "optional") {
      isOptional = true;
      cur = cur.inner;
    }
    return { schema: cur, optional: isOptional };
  }

  function buildStoreCatalog(data) {
    const declMap = {};
    (data.declaredStates || []).forEach(function (d) { declMap[d.key] = d; });
    const catalog = [];
    const seen = {};

    Object.keys(data.global || {}).sort().forEach(function (k) {
      seen[k] = true;
      const g = data.global[k];
      const decl = declMap[k] || {};
      const stateKind = g.stateKind || decl.stateKind || "state";
      const keyKind = g.keyKind || decl.keyKind || null;
      const count = stateKind === "publicMap" && g.value && typeof g.value === "object"
        ? Object.keys(g.value).length
        : null;
      catalog.push({
        key: k,
        scope: "global",
        stateKind: stateKind,
        keyKind: keyKind,
        src: g.src || decl.src || "",
        schema: g.schema || decl.schema || null,
        count: count,
      });
    });

    Object.keys(data.player || {}).sort().forEach(function (k) {
      seen[k] = true;
      const ps = data.player[k];
      const decl = declMap[k] || {};
      const pmRows = data.privateMaps && data.privateMaps[k];
      const stateKind = ps.stateKind || decl.stateKind || (pmRows ? "privateMap" : "playerState");
      const keyKind = ps.keyKind || decl.keyKind || null;
      const count = stateKind === "privateMap" && pmRows
        ? Object.keys(pmRows).length
        : Object.keys(ps.players || {}).length;
      catalog.push({
        key: k,
        scope: "player",
        stateKind: stateKind,
        keyKind: keyKind,
        src: ps.src || decl.src || "",
        schema: ps.schema || decl.schema || null,
        readOnly: Boolean(ps.readOnly || decl.readOnly || stateKind === "savedState" || stateKind === "mirrorState"),
        count: count,
      });
    });

    Object.keys(data.privateMaps || {}).sort().forEach(function (k) {
      if (seen[k]) return;
      seen[k] = true;
      const decl = declMap[k] || {};
      const pmRows = data.privateMaps[k] || {};
      catalog.push({
        key: k,
        scope: "player",
        stateKind: "privateMap",
        keyKind: decl.keyKind || null,
        src: decl.src || "",
        schema: decl.schema || null,
        count: Object.keys(pmRows).length,
      });
    });

    return catalog;
  }

  function renderState() {
    const data = state.stateData;
    clearNode(dom.stateRailList);
    if (!data) return;

    const catalog = buildStoreCatalog(data);
    const hydratedSet = {};
    const playerNameById = {};
    (data.hydrated || []).forEach(function (h) {
      hydratedSet[h.name] = true;
      if (h.userId) playerNameById[String(h.userId)] = h.name;
    });
    (data.players || []).forEach(function (p) {
      if (p.userId) playerNameById[String(p.userId)] = p.name;
    });

    function isPerPlayerStoreKind(kind) {
      return kind === "playerState" || kind === "savedState" || kind === "mirrorState";
    }

    // Preserve or choose default selection
    let activeMeta = state.selectedStore
      ? catalog.find(function (c) { return c.key === state.selectedStore.key; })
      : null;
    if (!activeMeta && catalog.length > 0) {
      activeMeta = catalog.find(function (c) { return isPerPlayerStoreKind(c.stateKind); }) || catalog[0];
      state.selectedStore = { scope: activeMeta.scope, key: activeMeta.key, entry: null };
    }

    // Build scalable, searchable, collapsible left rail grouped by stateKind
    const filterQ = (state.stateRailFilter || "").trim().toLowerCase();
    const groupsDef = [
      { id: "state", title: "Global · state" },
      { id: "playerState", title: "Per-player · playerState" },
      { id: "savedState", title: "Saved · savedState" },
      { id: "mirrorState", title: "Mirrored · mirrorState" },
      { id: "publicMap", title: "Public Maps · publicMap" },
      { id: "privateMap", title: "Private Maps · privateMap" },
    ];

    const railFrag = document.createDocumentFragment();
    let shownStores = 0;
    groupsDef.forEach(function (gd) {
      const items = catalog.filter(function (c) {
        if (c.stateKind !== gd.id) return false;
        if (!filterQ) return true;
        return displayEndpoint(c.key).toLowerCase().indexOf(filterQ) !== -1 ||
          c.stateKind.toLowerCase().indexOf(filterQ) !== -1;
      });
      if (items.length === 0) return;
      shownStores += items.length;

      const grp = el("div");
      const collapsed = Boolean(state.collapsedGroups[gd.id]) && !filterQ;
      const gBtn = el("button", "rail-group-btn");
      gBtn.type = "button";
      gBtn.appendChild(el("span", "", (collapsed ? "▸ " : "▾ ") + gd.title));
      gBtn.appendChild(el("span", "rail-count-badge", String(items.length)));
      gBtn.addEventListener("click", function () {
        state.collapsedGroups[gd.id] = !state.collapsedGroups[gd.id];
        renderState();
      });
      grp.appendChild(gBtn);

      if (!collapsed) {
        items.forEach(function (item) {
          const isActive = activeMeta && activeMeta.key === item.key;
          const btn = el("button", "rail-item" + (isActive ? " active" : ""));
          btn.type = "button";
          btn.appendChild(el("span", "rail-item-name", displayEndpoint(item.key)));
          if (item.count !== null) {
            btn.appendChild(el("span", "rail-count-badge", String(item.count)));
          }
          btn.addEventListener("click", function () {
            if (!state.selectedStore || state.selectedStore.key !== item.key) {
              clearPendingStateEdits();
              state.entryFilter = "";
              state.selectedStore = { scope: item.scope, key: item.key, entry: null };
            }
            renderState();
          });
          grp.appendChild(btn);
        });
      }
      railFrag.appendChild(grp);
    });

    if (shownStores === 0 && catalog.length > 0) {
      railFrag.appendChild(el("div", "empty-state", "No stores match filter."));
    }
    dom.stateRailList.appendChild(railFrag);

    dom.stateRailFooter.textContent =
      catalog.length + " store" + (catalog.length === 1 ? "" : "s") + " · " + (data.hydrated || []).length + " hydrated";

    // Resolve entries & selected snapshot for activeMeta
    clearNode(dom.stateSnapshotBody);
    if (dom.stateEntryBar) clearNode(dom.stateEntryBar);
    if (dom.stateApplyBar) clearNode(dom.stateApplyBar);

    let snapValue = null;
    let snapSrc = activeMeta ? activeMeta.src : "";
    let snapTitle = activeMeta ? displayEndpoint(activeMeta.key) : "Live Snapshot";
    let entries = []; // { id, label, value, viewers?, playerName?, wireKey? }
    let selectedEntry = null;

    if (activeMeta) {
      if (activeMeta.stateKind === "state") {
        const g = data.global && data.global[activeMeta.key];
        snapValue = g ? g.value : null;
      } else if (isPerPlayerStoreKind(activeMeta.stateKind)) {
        const ps = data.player && data.player[activeMeta.key];
        const pMap = (ps && ps.players) || {};
        Object.keys(pMap).sort().forEach(function (pn) {
          const pInfo = pMap[pn] && pMap[pn].player;
          const statusTag = pMap[pn] && pMap[pn].status ? " · " + pMap[pn].status : "";
          entries.push({
            id: pn,
            label: pn + (hydratedSet[pn] ? " (Hydrated)" : "") + statusTag,
            playerName: pn,
            userId: pInfo && pInfo.userId ? pInfo.userId : null,
            value: pMap[pn].value,
          });
        });
      } else if (activeMeta.stateKind === "publicMap") {
        const g = data.global && data.global[activeMeta.key];
        const mapVal = g && g.value && typeof g.value === "object" ? g.value : {};
        Object.keys(mapVal).sort().forEach(function (wk) {
          const pLabel = activeMeta.keyKind === "Player" && playerNameById[wk]
            ? playerNameById[wk] + " (" + wk + ")"
            : wk;
          entries.push({ id: wk, wireKey: wk, label: pLabel, value: mapVal[wk] });
        });
      } else if (activeMeta.stateKind === "privateMap") {
        const pmRows = (data.privateMaps && data.privateMaps[activeMeta.key]) || {};
        Object.keys(pmRows).sort().forEach(function (wk) {
          const row = pmRows[wk] || {};
          let lbl = wk;
          if (row.key && typeof row.key === "object" && row.key.name) {
            lbl = row.key.name + (row.key.userId ? " (" + row.key.userId + ")" : "");
          } else if (activeMeta.keyKind === "Player" && playerNameById[wk]) {
            lbl = playerNameById[wk] + " (" + wk + ")";
          }
          entries.push({
            id: wk,
            wireKey: wk,
            label: lbl,
            viewers: Array.isArray(row.viewers) ? row.viewers : [],
            value: row.value,
          });
        });
      }

      if (entries.length > 0) {
        const desired = state.selectedStore && (state.selectedStore.entry || state.selectedStore.player);
        const exactMatch = desired ? entries.find(function (e) { return e.id === desired; }) : null;
        if (
          hasPendingStateEdits() &&
          state.pendingTarget &&
          state.pendingTarget.key === activeMeta.key &&
          state.pendingTarget.entry !== null &&
          (!exactMatch || exactMatch.id !== state.pendingTarget.entry)
        ) {
          clearPendingStateEdits();
          state.applyStatus = {
            ok: false,
            msg: "Selected player/row disappeared — unsaved edits were discarded.",
          };
        }
        selectedEntry = exactMatch || entries[0];
        state.selectedStore.entry = selectedEntry.id;
        if (isPerPlayerStoreKind(activeMeta.stateKind)) state.selectedStore.player = selectedEntry.id;
        snapValue = selectedEntry.value;
        snapTitle = displayEndpoint(activeMeta.key) + " · " + selectedEntry.label;
      } else if (
        hasPendingStateEdits() &&
        state.pendingTarget &&
        state.pendingTarget.key === activeMeta.key &&
        state.pendingTarget.entry !== null
      ) {
        clearPendingStateEdits();
        state.applyStatus = {
          ok: false,
          msg: "Selected player/row disappeared — unsaved edits were discarded.",
        };
      }
    }

    dom.stateTitle.textContent = snapTitle;
    dom.stateSrc.textContent = snapSrc;

    // Render scalable Entry / Player / Map-Row / Viewers Bar above #state-snapshot-body
    if (dom.stateEntryBar && activeMeta && activeMeta.stateKind !== "state") {
      dom.stateEntryBar.classList.remove("hidden");
      const topRow = el("div", "entry-bar-row");
      const leftGrp = el("div", "entry-bar-group");

      const ef = (state.entryFilter || "").trim().toLowerCase();
      const filteredEntries = ef
        ? entries.filter(function (e) {
            return e.label.toLowerCase().indexOf(ef) !== -1 || e.id.toLowerCase().indexOf(ef) !== -1;
          })
        : entries;

      if (entries.length > 6) {
        const fInput = el("input", "search-input entry-filter-input");
        fInput.type = "text";
        fInput.placeholder = "Filter " + entries.length + " entries...";
        fInput.value = state.entryFilter;
        fInput.addEventListener("input", function () {
          state.entryFilter = fInput.value || "";
          renderState();
        });
        leftGrp.appendChild(fInput);
      }

      if (filteredEntries.length > 0) {
        const sel = el("select", "select-input entry-select");
        filteredEntries.forEach(function (e, idx) {
          const opt = el("option", "", e.label + " (" + (idx + 1) + "/" + filteredEntries.length + ")");
          opt.value = e.id;
          if (selectedEntry && selectedEntry.id === e.id) opt.selected = true;
          sel.appendChild(opt);
        });
        sel.addEventListener("change", function () {
          clearPendingStateEdits();
          state.selectedStore.entry = sel.value;
          if (isPerPlayerStoreKind(activeMeta.stateKind)) state.selectedStore.player = sel.value;
          renderState();
        });
        leftGrp.appendChild(sel);
      } else {
        leftGrp.appendChild(el("span", "muted-meta", entries.length === 0 ? "No rows yet" : "No matching rows"));
      }
      topRow.appendChild(leftGrp);

      if (activeMeta.readOnly) {
        const roLabel = activeMeta.stateKind === "mirrorState"
          ? "Read-only (mirrored from DataStore)"
          : "Read-only (DataStore-backed)";
        topRow.appendChild(el("span", "muted-meta", roLabel));
      }

      // + Add Row / Remove Row for non-Player maps (when writes enabled)
      const canAddRemove = !state.readOnly &&
        (activeMeta.stateKind === "publicMap" || activeMeta.stateKind === "privateMap") &&
        activeMeta.keyKind !== "Player";
      if (canAddRemove) {
        const mapActions = el("div", "apply-actions");
        const addKeyInput = el("input", "search-input entry-filter-input");
        addKeyInput.type = activeMeta.keyKind === "number" ? "number" : "text";
        addKeyInput.placeholder = activeMeta.keyKind === "number" ? "New int key..." : "New key...";
        addKeyInput.style.width = "120px";
        mapActions.appendChild(addKeyInput);

        const addBtn = el("button", "top-btn", "+ Add");
        addBtn.type = "button";
        addBtn.addEventListener("click", function () {
          const rawKey = (addKeyInput.value || "").trim();
          if (!rawKey) return;
          const kVal = activeMeta.keyKind === "number" ? Number(rawKey) : rawKey;
          addBtn.disabled = true;
          runInspectorCommand({
            kind: "setState",
            store: activeMeta.key,
            action: "add",
            key: kVal,
          }).then(function (resp) {
            addBtn.disabled = false;
            if (resp.status === "completed") {
              state.selectedStore.entry = String(kVal);
              state.applyStatus = { ok: true, msg: "Added row " + JSON.stringify(kVal) };
              state.lastStateRaw = "";
              pollNow();
            } else {
              state.applyStatus = { ok: false, msg: resp.error || "Failed to add row" };
              renderStateApplyBar(activeMeta, selectedEntry, snapValue);
            }
          }).catch(function (err) {
            addBtn.disabled = false;
            state.applyStatus = { ok: false, msg: String(err && err.message ? err.message : err) };
            renderStateApplyBar(activeMeta, selectedEntry, snapValue);
          });
        });
        mapActions.appendChild(addBtn);

        if (selectedEntry) {
          const rmBtn = el("button", "top-btn", "Remove");
          rmBtn.type = "button";
          rmBtn.addEventListener("click", function () {
            const kVal = activeMeta.keyKind === "number" ? Number(selectedEntry.id) : selectedEntry.id;
            rmBtn.disabled = true;
            runInspectorCommand({
              kind: "setState",
              store: activeMeta.key,
              action: "remove",
              key: kVal,
            }).then(function (resp) {
              rmBtn.disabled = false;
              if (resp.status === "completed") {
                clearPendingStateEdits();
                state.selectedStore.entry = null;
                state.applyStatus = { ok: true, msg: "Removed row " + selectedEntry.label };
                state.lastStateRaw = "";
                pollNow();
              } else {
                state.applyStatus = { ok: false, msg: resp.error || "Failed to remove row" };
                renderStateApplyBar(activeMeta, selectedEntry, snapValue);
              }
            }).catch(function (err) {
              rmBtn.disabled = false;
              state.applyStatus = { ok: false, msg: String(err && err.message ? err.message : err) };
              renderStateApplyBar(activeMeta, selectedEntry, snapValue);
            });
          });
          mapActions.appendChild(rmBtn);
        }
        topRow.appendChild(mapActions);
      }
      dom.stateEntryBar.appendChild(topRow);

      // Viewers row for privateMap
      if (activeMeta.stateKind === "privateMap" && selectedEntry) {
        const vRow = el("div", "entry-bar-row");
        vRow.appendChild(el("span", "muted-meta", "Viewers:"));
        const vPills = el("div", "viewer-pills");
        const activeViewerIds = {};
        (selectedEntry.viewers || []).forEach(function (v) {
          activeViewerIds[v.userId ? "id:" + v.userId : "n:" + v.name] = true;
        });
        const livePlayers = getKnownPlayers();
        if (livePlayers.length === 0) {
          vPills.appendChild(el("span", "muted-meta", "No live players"));
        } else {
          livePlayers.forEach(function (p) {
            const pk = p.userId ? "id:" + p.userId : "n:" + p.name;
            const isOn = Boolean(activeViewerIds[pk]);
            const vBtn = el("button", "viewer-pill" + (isOn ? " on" : ""), (isOn ? "✓ " : "+ ") + p.name);
            vBtn.type = "button";
            vBtn.disabled = state.readOnly;
            vBtn.addEventListener("click", function () {
              const nextViewers = livePlayers
                .filter(function (lp) {
                  const lpk = lp.userId ? "id:" + lp.userId : "n:" + lp.name;
                  return lpk === pk ? !isOn : Boolean(activeViewerIds[lpk]);
                })
                .map(function (lp) { return lp.userId || lp.name; });
              const keyVal = activeMeta.keyKind === "number"
                ? Number(selectedEntry.id)
                : activeMeta.keyKind === "Player"
                  ? (Number(selectedEntry.id) || selectedEntry.id)
                  : selectedEntry.id;
              vBtn.disabled = true;
              runInspectorCommand({
                kind: "setViewers",
                store: activeMeta.key,
                key: keyVal,
                viewers: nextViewers,
              }).then(function (resp) {
                if (resp.status === "completed") {
                  state.applyStatus = { ok: true, msg: "Updated viewers for " + selectedEntry.label };
                  state.lastStateRaw = "";
                  pollNow();
                } else {
                  vBtn.disabled = false;
                  state.applyStatus = { ok: false, msg: resp.error || "Failed to update viewers" };
                  renderStateApplyBar(activeMeta, selectedEntry, snapValue);
                }
              }).catch(function (err) {
                vBtn.disabled = false;
                state.applyStatus = { ok: false, msg: String(err && err.message ? err.message : err) };
                renderStateApplyBar(activeMeta, selectedEntry, snapValue);
              });
            });
            vPills.appendChild(vBtn);
          });
        }
        vRow.appendChild(vPills);
        dom.stateEntryBar.appendChild(vRow);
      }
    } else if (dom.stateEntryBar) {
      dom.stateEntryBar.classList.add("hidden");
    }

    const recentPaths = {};
    (data.mutations || []).slice(0, 12).forEach(function (m) {
      if (!activeMeta || m.key !== activeMeta.key) return;
      if (isPerPlayerStoreKind(activeMeta.stateKind) && selectedEntry && m.player && m.player.name !== selectedEntry.id) return;
      (m.diffs || []).forEach(function (d) {
        if (!recentPaths[d.path]) recentPaths[d.path] = m.receivedAt;
      });
    });

    const canEdit = Boolean(
      activeMeta &&
      !state.readOnly &&
      !activeMeta.readOnly &&
      (activeMeta.stateKind === "state" || selectedEntry)
    );

    if (snapValue === null || snapValue === undefined) {
      dom.stateSnapshotBody.appendChild(el("div", "empty-state", "No state values captured yet."));
    } else if (state.stateMode === "json") {
      if (canEdit) {
        const ta = el("textarea", "code-card json-editor");
        ta.value = state.pendingJsonText !== null
          ? state.pendingJsonText
          : JSON.stringify(unboxPreviewForJson(snapValue), null, 2);
        ta.addEventListener("input", function () {
          bindPendingTarget(activeMeta, selectedEntry);
          state.pendingJsonText = ta.value;
          renderStateApplyBar(activeMeta, selectedEntry, snapValue);
        });
        dom.stateSnapshotBody.appendChild(ta);
      } else {
        const pre = el("pre", "code-card");
        renderSyntaxValue(pre, snapValue, 0);
        dom.stateSnapshotBody.appendChild(pre);
      }
    } else {
      const treeFrag = document.createDocumentFragment();
      renderTreeNodes(
        treeFrag,
        snapValue,
        "",
        [],
        0,
        recentPaths,
        activeMeta ? activeMeta.schema : null,
        canEdit,
        activeMeta,
        selectedEntry
      );
      dom.stateSnapshotBody.appendChild(treeFrag);
    }

    renderStateApplyBar(activeMeta, selectedEntry, snapValue);

    clearNode(dom.mutationsRows);
    const muts = data.mutations || [];
    if (muts.length === 0) {
      dom.mutationsCount.textContent = "0 recorded";
      dom.mutationsRows.appendChild(el("div", "empty-state", "No state mutations recorded yet."));
      return;
    }

    let totalDiffs = 0;
    const mutFrag = document.createDocumentFragment();
    muts.slice(0, 40).forEach(function (m) {
      const diffs = m.diffs || [];
      totalDiffs += diffs.length;
      diffs.forEach(function (d) {
        const row = el("div", "mut-row mut-grid");
        const baseName = displayEndpoint(m.key) + (m.player ? "[" + m.player.name + "]" : "");
        const fieldPath = d.path || "";
        const fieldName = !fieldPath || fieldPath === "(root)"
          ? baseName
          : (fieldPath.charAt(0) === "[" ? baseName + fieldPath : baseName + "." + fieldPath);
        row.appendChild(el("span", "cell-endpoint", fieldName));
        const diffCell = el("span");
        diffCell.appendChild(el("span", "diff-old", formatPreviewInline(d.old)));
        diffCell.appendChild(document.createTextNode(" → "));
        diffCell.appendChild(el("span", "diff-new", formatPreviewInline(d.new)));
        row.appendChild(diffCell);
        const viaCls = m.via === "Inspector" ? "via-inspector" : "muted-meta";
        row.appendChild(el("span", viaCls, m.via ? "via " + displayEndpoint(m.via) : "direct"));
        row.appendChild(el("span", "source-tag", m.source || "—"));
        row.appendChild(el("span", "cell-dur", formatAgo(m.receivedAt)));
        mutFrag.appendChild(row);
      });
    });
    dom.mutationsCount.textContent =
      totalDiffs + (totalDiffs === 1 ? " diff" : " diffs") +
      " (" + muts.length + (muts.length === 1 ? " write)" : " writes)");
    dom.mutationsRows.appendChild(mutFrag);
  }

  function renderStateApplyBar(activeMeta, selectedEntry, snapValue) {
    if (!dom.stateApplyBar) return;
    clearNode(dom.stateApplyBar);
    const opsCount = state.pendingOps.size;
    const hasOps = opsCount > 0;
    const hasJsonEdit = state.stateMode === "json" && state.pendingJsonText !== null;
    const showStatus = Boolean(state.applyStatus);
    if (!hasOps && !hasJsonEdit && !showStatus) {
      dom.stateApplyBar.classList.add("hidden");
      return;
    }
    dom.stateApplyBar.classList.remove("hidden");

    const msgText = state.applyStatus
      ? state.applyStatus.msg
      : hasJsonEdit
        ? "Unsaved JSON edit — validated on Apply"
        : opsCount + " unsaved edit" + (opsCount === 1 ? "" : "s") + " — validated on Apply";
    const msgCls = state.applyStatus
      ? ("apply-msg " + (state.applyStatus.ok ? "ok" : "err"))
      : "apply-msg";
    dom.stateApplyBar.appendChild(el("span", msgCls, msgText));

    if (hasOps || hasJsonEdit) {
      const actions = el("div", "apply-actions");
      const cancelBtn = el("button", "top-btn", "Cancel");
      cancelBtn.type = "button";
      cancelBtn.disabled = state.commandBusy;
      cancelBtn.addEventListener("click", function () {
        clearPendingStateEdits();
        renderState();
      });
      actions.appendChild(cancelBtn);

      const applyBtn = el("button", "primary-btn", state.commandBusy ? "Applying..." : "Apply");
      applyBtn.type = "button";
      applyBtn.disabled = state.commandBusy || state.readOnly;
      applyBtn.addEventListener("click", function () {
        if (!activeMeta) return;
        const curEntryId = selectedEntry ? selectedEntry.id : null;
        if (
          state.pendingTarget &&
          (state.pendingTarget.key !== activeMeta.key || state.pendingTarget.entry !== curEntryId)
        ) {
          clearPendingStateEdits();
          state.applyStatus = { ok: false, msg: "Target changed before Apply — edits were discarded." };
          renderState();
          return;
        }
        const payload = {
          kind: "setState",
          store: activeMeta.key,
        };
        if (activeMeta.stateKind === "playerState" && selectedEntry) {
          payload.player = selectedEntry.userId || selectedEntry.id;
        } else if ((activeMeta.stateKind === "publicMap" || activeMeta.stateKind === "privateMap") && selectedEntry) {
          payload.key = activeMeta.keyKind === "number"
            ? Number(selectedEntry.id)
            : activeMeta.keyKind === "Player"
              ? (Number(selectedEntry.id) || selectedEntry.id)
              : selectedEntry.id;
        }

        if (hasJsonEdit) {
          let parsed;
          try {
            parsed = JSON.parse(state.pendingJsonText);
          } catch (err) {
            state.applyStatus = { ok: false, msg: "Invalid JSON: " + err.message };
            renderStateApplyBar(activeMeta, selectedEntry, snapValue);
            return;
          }
          payload.action = "replace";
          payload.value = parsed;
        } else {
          payload.action = "patch";
          payload.ops = Array.from(state.pendingOps.values());
        }

        state.commandBusy = true;
        state.applyStatus = null;
        renderStateApplyBar(activeMeta, selectedEntry, snapValue);
        runInspectorCommand(payload).then(function (resp) {
          state.commandBusy = false;
          if (resp.status === "completed") {
            clearPendingStateEdits();
            state.applyStatus = { ok: true, msg: "Validated & replicated to Play Solo." };
            state.lastStateRaw = "";
            pollNow();
          } else {
            state.applyStatus = { ok: false, msg: resp.error || "Apply failed" };
            renderStateApplyBar(activeMeta, selectedEntry, snapValue);
          }
        }).catch(function (err) {
          state.commandBusy = false;
          state.applyStatus = { ok: false, msg: String(err && err.message ? err.message : err) };
          renderStateApplyBar(activeMeta, selectedEntry, snapValue);
        });
      });
      actions.appendChild(applyBtn);
      dom.stateApplyBar.appendChild(actions);
    }
  }

  function renderTreeNodes(container, val, prefix, segs, depth, recentPaths, rootSchema, canEdit, activeMeta, selectedEntry) {
    if (val === null || typeof val !== "object" || (val.t && Object.keys(val).length <= 4)) {
      const row = el("div", "tree-row");
      row.style.paddingLeft = (8 + depth * 20) + "px";
      row.appendChild(el("span", "", formatPreviewInline(val)));
      container.appendChild(row);
      return;
    }
    const isArr = Array.isArray(val);
    const keys = isArr ? val.map(function (_, i) { return String(i + 1); }) : Object.keys(val);

    keys.forEach(function (k, idx) {
      const itemVal = isArr ? val[idx] : val[k];
      const fullPath = isArr
        ? (prefix ? prefix + "[" + k + "]" : "[" + k + "]")
        : (prefix ? prefix + "." + k : k);
      const nextSegs = isArr ? null : segs.concat([k]);
      const isNested = itemVal !== null && typeof itemVal === "object" && !(itemVal.t && Object.keys(itemVal).length <= 4);

      const pendingOp = !isArr && state.pendingOps.has(fullPath) ? state.pendingOps.get(fullPath) : null;
      const effectiveVal = pendingOp ? (pendingOp.op === "unset" ? { t: "nil" } : pendingOp.value) : itemVal;
      const fMeta = !isArr && rootSchema && nextSegs ? resolveFieldSchema(rootSchema, nextSegs) : { schema: null, optional: false };
      const fieldReadonly = (fMeta.schema && fMeta.schema.kind === "readonly") || isPreviewTruncatedOrLossy(itemVal);
      const rowEditable = Boolean(canEdit && !isArr && !isNested && !fieldReadonly);

      const row = el("div", "tree-row" + (recentPaths[fullPath] || pendingOp ? " changed" : "") + (rowEditable ? " editable" : ""));
      row.style.paddingLeft = (8 + depth * 20) + "px";

      const left = el("div", "tree-left");
      left.appendChild(el("span", "tok-key", k));
      if (!isNested) {
        left.appendChild(document.createTextNode(":"));
        if (rowEditable && state.editingPath === fullPath) {
          left.appendChild(buildInlineFieldEditor(fullPath, nextSegs, effectiveVal, fMeta, activeMeta, selectedEntry));
        } else if (rowEditable) {
          const valBtn = el("button", "inline-val-btn");
          valBtn.type = "button";
          renderSyntaxValue(valBtn, effectiveVal, 0);
          valBtn.addEventListener("click", function () {
            state.editingPath = fullPath;
            state.applyStatus = null;
            renderState();
          });
          left.appendChild(valBtn);
        } else {
          const valSpan = el("span");
          renderSyntaxValue(valSpan, effectiveVal, 0);
          left.appendChild(valSpan);
        }
      } else {
        const count = Array.isArray(itemVal) ? itemVal.length : Object.keys(itemVal).length;
        left.appendChild(el("span", "tok-muted", Array.isArray(itemVal) ? "[" + count + "]" : "{" + count + "}"));
      }
      row.appendChild(left);

      const right = el("div", "tree-right");
      if (pendingOp) {
        right.appendChild(el("span", "changed-badge", "edited"));
      } else if (recentPaths[fullPath]) {
        right.appendChild(el("span", "changed-badge", "changed " + formatAgo(recentPaths[fullPath])));
      } else if (rowEditable && state.editingPath !== fullPath) {
        right.appendChild(el("span", "edit-hint", "click to edit"));
      }
      const tyLabel = Array.isArray(itemVal)
        ? "array"
        : (itemVal && typeof itemVal === "object" && itemVal.t ? itemVal.t : typeof itemVal);
      right.appendChild(el("span", "tree-type", tyLabel));
      row.appendChild(right);
      container.appendChild(row);

      if (isNested && depth < 4) {
        renderTreeNodes(container, itemVal, fullPath, nextSegs || [], depth + 1, recentPaths, rootSchema, canEdit && !isArr, activeMeta, selectedEntry);
      }
    });
  }

  function buildInlineFieldEditor(fullPath, segs, currentVal, fMeta, activeMeta, selectedEntry) {
    const wrap = el("span", "inline-edit-wrap");
    const sc = fMeta.schema || {};
    const isNilVal = currentVal === null || currentVal === undefined || (typeof currentVal === "object" && currentVal.t === "nil");
    let control;

    function closeEditor() {
      state.editingPath = null;
      renderState();
    }

    function commitVal(nextVal) {
      bindPendingTarget(activeMeta, selectedEntry);
      state.pendingOps.set(fullPath, { op: "set", path: segs, value: nextVal });
      state.editingPath = null;
      state.applyStatus = null;
      renderState();
    }

    if (sc.kind === "union" && Array.isArray(sc.options)) {
      control = el("select", "inline-select");
      if (isNilVal) {
        const nilOpt = el("option", "", "(nil)");
        nilOpt.value = "__nil__";
        nilOpt.selected = true;
        control.appendChild(nilOpt);
      }
      sc.options.forEach(function (opt) {
        const o = el("option", "", String(opt));
        o.value = JSON.stringify(opt);
        if (!isNilVal && currentVal === opt) o.selected = true;
        control.appendChild(o);
      });
      control.addEventListener("change", function () {
        if (control.value === "__nil__") {
          closeEditor();
          return;
        }
        commitVal(JSON.parse(control.value));
      });
      control.addEventListener("keydown", function (e) {
        if (e.key === "Escape") closeEditor();
      });
      control.addEventListener("blur", closeEditor);
    } else if (sc.kind === "boolean" || typeof currentVal === "boolean") {
      control = el("select", "inline-select");
      if (isNilVal) {
        const nilOpt = el("option", "", "(nil)");
        nilOpt.value = "__nil__";
        nilOpt.selected = true;
        control.appendChild(nilOpt);
      }
      ["false", "true"].forEach(function (b) {
        const o = el("option", "", b);
        o.value = b;
        if (!isNilVal && String(Boolean(currentVal)) === b) o.selected = true;
        control.appendChild(o);
      });
      control.addEventListener("change", function () {
        if (control.value === "__nil__") {
          closeEditor();
          return;
        }
        commitVal(control.value === "true");
      });
      control.addEventListener("keydown", function (e) {
        if (e.key === "Escape") closeEditor();
      });
      control.addEventListener("blur", closeEditor);
    } else if (sc.kind === "number" || typeof currentVal === "number") {
      control = el("input", "inline-input");
      control.type = "number";
      control.step = sc.int ? "1" : "any";
      const initialStr = isNilVal ? "" : String(currentVal);
      control.value = initialStr;
      function saveNum() {
        if (control.value === initialStr) {
          closeEditor();
          return;
        }
        const n = Number(control.value);
        if (control.value.trim() !== "" && Number.isFinite(n)) commitVal(n);
        else closeEditor();
      }
      control.addEventListener("keydown", function (e) {
        if (e.key === "Enter") saveNum();
        else if (e.key === "Escape") closeEditor();
      });
      control.addEventListener("blur", saveNum);
    } else if (sc.kind === "string" || sc.kind === "enum" || sc.kind === "player" || typeof currentVal === "string") {
      control = el("input", "inline-input");
      control.type = "text";
      const initialStr = isNilVal ? "" : (typeof currentVal === "object" && currentVal.v ? String(currentVal.v) : String(currentVal));
      control.value = initialStr;
      function saveStr() {
        if (control.value === initialStr) {
          closeEditor();
          return;
        }
        if (isNilVal && control.value === "") {
          closeEditor();
          return;
        }
        commitVal(control.value);
      }
      control.addEventListener("keydown", function (e) {
        if (e.key === "Enter") saveStr();
        else if (e.key === "Escape") closeEditor();
      });
      control.addEventListener("blur", saveStr);
    } else {
      control = el("input", "inline-input");
      control.type = "text";
      control.placeholder = "JSON value";
      const initialStr = isNilVal ? "" : JSON.stringify(unboxPreviewForJson(currentVal));
      control.value = initialStr;
      function saveJson() {
        if (control.value === initialStr) {
          closeEditor();
          return;
        }
        try {
          commitVal(JSON.parse(control.value));
        } catch (_) {
          closeEditor();
        }
      }
      control.addEventListener("keydown", function (e) {
        if (e.key === "Enter") saveJson();
        else if (e.key === "Escape") closeEditor();
      });
      control.addEventListener("blur", saveJson);
    }

    wrap.appendChild(control);
    if (fMeta.optional) {
      const nilBtn = el("button", "inline-nil-btn", "Set nil");
      nilBtn.type = "button";
      nilBtn.addEventListener("mousedown", function (e) {
        e.preventDefault();
        bindPendingTarget(activeMeta, selectedEntry);
        state.pendingOps.set(fullPath, { op: "unset", path: segs });
        state.editingPath = null;
        state.applyStatus = null;
        renderState();
      });
      wrap.appendChild(nilBtn);
    }
    setTimeout(function () { if (control.focus) control.focus(); }, 0);
    return wrap;
  }

  // --- Endpoints Rendering ---
  function renderEndpoints() {
    const data = state.endpointsData;
    if (!data) return;

    const totals = data.totals || {};
    dom.endpointsSummary.textContent =
      (totals.declared || 0) + " declared · " +
      (totals.active || 0) + " active · " +
      ((totals.rejections || 0) + (totals.invalid || 0) + (totals.errors || 0)) + " rejections/errors · " +
      (totals.sizeWarnings || 0) + " size warnings";

    const q = state.epSearch.trim().toLowerCase();
    const rows = (data.endpoints || []).filter(function (ep) {
      if (!q) return true;
      return displayEndpoint(ep.key).toLowerCase().indexOf(q) !== -1 ||
        (ep.src || "").toLowerCase().indexOf(q) !== -1;
    }).slice();

    rows.sort(function (a, b) {
      if (state.epSort === "calls") return (b.calls || 0) - (a.calls || 0);
      if (state.epSort === "maxMs") return (b.maxMs || 0) - (a.maxMs || 0);
      if (state.epSort === "name") return a.key.localeCompare(b.key);
      const af = (a.rejections || 0) + (a.invalid || 0) + (a.errors || 0);
      const bf = (b.rejections || 0) + (b.invalid || 0) + (b.errors || 0);
      return bf - af || (b.calls || 0) - (a.calls || 0);
    });

    const maxFails = rows.reduce(function (m, r) {
      return Math.max(m, (r.rejections || 0) + (r.invalid || 0) + (r.errors || 0));
    }, 1);

    clearNode(dom.epRows);
    if (rows.length === 0) {
      dom.epRows.appendChild(el("div", "empty-state", "No declared endpoints match the filter."));
      return;
    }

    const frag = document.createDocumentFragment();
    rows.forEach(function (ep) {
      const invocable = ep.direction === "c2s" && !state.readOnly;
      const isSel = invocable && state.selectedEndpointKey === ep.key;
      const row = el("div", "ep-row ep-grid" + (ep.unused ? " unused" : "") + (invocable ? " invocable" : "") + (isSel ? " selected" : ""));
      row.appendChild(buildEndpointCell(ep.key, ep.direction, ep.unused ? el("span", "pill pill-muted", "Unused") : null));
      row.appendChild(el("span", "kind-tag", ep.kind));
      row.appendChild(el("span", "cell-dur", String(ep.calls || 0)));

      const fails = (ep.rejections || 0) + (ep.invalid || 0) + (ep.errors || 0);
      const rejCell = el("div", "rej-cell");
      rejCell.appendChild(el("span", fails > 0 ? "tok-num" : "tok-muted", String(fails)));
      if (fails > 0) {
        const track = el("div", "rej-bar-track");
        const fill = el("div", "rej-bar-fill");
        fill.style.width = Math.max(8, Math.round((fails / maxFails) * 100)) + "%";
        track.appendChild(fill);
        rejCell.appendChild(track);
      }
      row.appendChild(rejCell);

      row.appendChild(el("span", "cell-dur", ep.calls > 0 ? Number(ep.maxMs || 0).toFixed(1) + " ms" : "—"));
      row.appendChild(el("span", "source-tag", ep.src || "—"));
      if (invocable) {
        row.addEventListener("click", function () {
          state.selectedEndpointKey = state.selectedEndpointKey === ep.key ? null : ep.key;
          renderEndpoints();
        });
      }
      frag.appendChild(row);
    });
    dom.epRows.appendChild(frag);
    renderEndpointInvokeCard(rows);
  }

  function renderEndpointInvokeCard(rows) {
    if (!dom.epInvokeCard) return;
    if (state.readOnly || !state.selectedEndpointKey) {
      state.lastRenderedEpKey = null;
      state.lastRenderedEpReadOnly = state.readOnly;
      clearNode(dom.epInvokeCard);
      dom.epInvokeCard.classList.add("hidden");
      return;
    }
    const ep = rows.find(function (r) { return r.key === state.selectedEndpointKey && r.direction === "c2s"; });
    if (!ep) {
      state.lastRenderedEpKey = null;
      state.lastRenderedEpReadOnly = state.readOnly;
      clearNode(dom.epInvokeCard);
      dom.epInvokeCard.classList.add("hidden");
      return;
    }
    // Preserve typed args and live result banner across background polls for the same endpoint
    if (
      state.lastRenderedEpKey === ep.key &&
      state.lastRenderedEpReadOnly === state.readOnly &&
      !dom.epInvokeCard.classList.contains("hidden")
    ) {
      return;
    }
    state.lastRenderedEpKey = ep.key;
    state.lastRenderedEpReadOnly = state.readOnly;
    clearNode(dom.epInvokeCard);
    dom.epInvokeCard.classList.remove("hidden");

    const head = el("div", "detail-header");
    const tg = el("div", "detail-title-group");
    const r1 = el("div", "detail-ep-row");
    r1.appendChild(el("span", "detail-ep", displayEndpoint(ep.key)));
    r1.appendChild(el("span", "kind-tag", ep.kind + " · " + (ep.wire || "standard")));
    tg.appendChild(r1);
    const sig = "(" + (ep.params || []).map(function (p) { return p.name + ": " + p.type; }).join(", ") + ")" +
      (ep.returnType ? " -> " + ep.returnType : "");
    tg.appendChild(el("span", "source-tag", sig));
    head.appendChild(tg);

    const closeBtn = el("button", "top-btn", "Close");
    closeBtn.type = "button";
    closeBtn.addEventListener("click", function () {
      state.selectedEndpointKey = null;
      renderEndpoints();
    });
    head.appendChild(closeBtn);
    dom.epInvokeCard.appendChild(head);

    const body = el("div", "detail-body");
    const defaultArgs = (ep.params || []).map(function (p) { return defaultArgForType(p.type); });
    body.appendChild(buildInvokeDrawer({
      title: "Invoke in Play Solo",
      endpointKey: ep.key,
      wire: ep.wire || "standard",
      defaultPlayer: "",
      defaultArgs: JSON.stringify(defaultArgs),
      lossyWarning: "",
      buttonLabel: "Invoke",
    }));
    dom.epInvokeCard.appendChild(body);
  }

  function pendingTargetEntryStillExists(res) {
    const pt = state.pendingTarget;
    if (!pt || pt.entry === null) return true;
    const key = pt.key;
    if (pt.stateKind === "playerState") {
      const ps = res && res.player && res.player[key];
      return Boolean(ps && ps.players && Object.prototype.hasOwnProperty.call(ps.players, pt.entry));
    }
    if (pt.stateKind === "publicMap") {
      const g = res && res.global && res.global[key];
      return Boolean(g && g.value && typeof g.value === "object" && Object.prototype.hasOwnProperty.call(g.value, pt.entry));
    }
    if (pt.stateKind === "privateMap") {
      const pm = res && res.privateMaps && res.privateMaps[key];
      return Boolean(pm && Object.prototype.hasOwnProperty.call(pm, pt.entry));
    }
    return true;
  }

  // --- Polling Loop (GET-only, non-overlapping) ---
  function schedulePoll() {
    if (state.pollTimer) clearTimeout(state.pollTimer);
    if (!state.token || state.paused || document.hidden) return;
    state.pollTimer = setTimeout(pollNow, POLL_MS);
  }

  function pollNow() {
    if (!state.token || state.paused || document.hidden || state.inFlight) return;
    state.inFlight = true;
    const sessParam = state.sessionId ? "&session=" + encodeURIComponent(state.sessionId) : "";
    const sessOnly = state.sessionId ? "session=" + encodeURIComponent(state.sessionId) : "";
    let req;

    if (state.tab === "network") {
      req = apiGet("/v1/inspect/events?since=" + state.latestSeq + "&limit=250" + sessParam)
        .then(function (res) {
          let reset = false;
          if (state.epoch && res.epoch && res.epoch !== state.epoch) {
            state.events = [];
            state.eventsBySeq.clear();
            state.latestSeq = 0;
            state.clearedBeforeSeq = 0;
            state.sessionId = null;
            state.selectedSeq = null;
            state.lastDetailSeq = undefined;
            reset = true;
          }
          state.epoch = res.epoch || state.epoch;
          updateChrome(res);
          const incoming = Array.isArray(res.events) ? res.events : [];
          if (incoming.length > 0) {
            for (let i = 0; i < incoming.length; i++) {
              const ev = indexEvent(incoming[i]);
              state.events.push(ev);
              state.eventsBySeq.set(ev.seq, ev);
              if (ev.seq > state.latestSeq) state.latestSeq = ev.seq;
            }
            if (state.events.length > MAX_CLIENT_EVENTS) {
              const removed = state.events.splice(0, state.events.length - MAX_CLIENT_EVENTS);
              for (let i = 0; i < removed.length; i++) {
                state.eventsBySeq.delete(removed[i].seq);
              }
            }
          }
          if (reset || incoming.length > 0 || !state.hasRenderedNetwork) {
            renderNetwork();
          }
        });
    } else if (state.tab === "state") {
      req = apiGetText("/v1/inspect/state?" + sessOnly).then(function (raw) {
        if (raw === state.lastStateRaw) return;
        state.lastStateRaw = raw;
        const res = JSON.parse(raw);
        state.epoch = res.epoch || state.epoch;
        state.stateData = res;
        updateChrome(res);
        if (!hasPendingStateEdits() || !pendingTargetEntryStillExists(res)) {
          renderState();
        }
      });
    } else {
      req = apiGetText("/v1/inspect/endpoints?" + sessOnly).then(function (raw) {
        if (raw === state.lastEndpointsRaw) return;
        state.lastEndpointsRaw = raw;
        const res = JSON.parse(raw);
        state.epoch = res.epoch || state.epoch;
        state.endpointsData = res;
        updateChrome(res);
        renderEndpoints();
      });
    }

    req.catch(function () {}).finally(function () {
      state.inFlight = false;
      schedulePoll();
    });
  }

  function startPolling() {
    if (state.pollTimer) clearTimeout(state.pollTimer);
    pollNow();
  }

  // --- Wire UI Events ---
  function wireToggleGroup(selector, attr, onSelect) {
    const buttons = Array.prototype.slice.call(document.querySelectorAll(selector));
    buttons.forEach(function (btn) {
      btn.addEventListener("click", function () {
        buttons.forEach(function (b) {
          const active = b === btn;
          b.classList.toggle("active", active);
          if (b.hasAttribute("aria-selected")) {
            b.setAttribute("aria-selected", active ? "true" : "false");
          }
        });
        onSelect(btn.getAttribute(attr) || "");
      });
    });
  }

  wireToggleGroup(".nav-tab", "data-tab", function (tab) {
    state.tab = tab || "network";
    dom.viewNetwork.classList.toggle("hidden", state.tab !== "network");
    dom.viewState.classList.toggle("hidden", state.tab !== "state");
    dom.viewEndpoints.classList.toggle("hidden", state.tab !== "endpoints");
    pollNow();
  });

  wireToggleGroup("#net-filter-group .seg-btn", "data-filter", function (f) {
    state.netFilter = f || "all";
    renderNetwork();
  });

  wireToggleGroup("#state-view-toggle .seg-btn", "data-mode", function (m) {
    state.stateMode = m || "tree";
    state.editingPath = null;
    state.pendingJsonText = null;
    renderState();
  });

  if (dom.stateRailSearch) {
    dom.stateRailSearch.addEventListener("input", function (ev) {
      state.stateRailFilter = ev.target.value || "";
      renderState();
    });
  }

  // Single delegated click listener for all network rows
  dom.netRows.addEventListener("click", function (ev) {
    const row = ev.target && ev.target.closest ? ev.target.closest(".net-row") : null;
    if (!row || !row.dataset.seq) return;
    selectNetworkSeq(Number(row.dataset.seq), false);
  });

  dom.sessionBtn.addEventListener("click", function () {
    const open = dom.sessionMenu.classList.toggle("hidden") === false;
    dom.sessionBtn.setAttribute("aria-expanded", open ? "true" : "false");
    if (open) renderSessionMenu();
  });

  document.addEventListener("click", function (ev) {
    if (!dom.sessionPicker.contains(ev.target)) {
      dom.sessionMenu.classList.add("hidden");
      dom.sessionBtn.setAttribute("aria-expanded", "false");
    }
  });

  dom.pauseBtn.addEventListener("click", function () {
    state.paused = !state.paused;
    dom.pauseBtn.classList.toggle("active", state.paused);
    dom.pauseBtn.textContent = state.paused ? "Resume" : "Pause";
    if (state.paused) {
      if (state.pollTimer) clearTimeout(state.pollTimer);
    } else {
      pollNow();
    }
    renderNetwork();
  });

  dom.clearBtn.addEventListener("click", function () {
    state.clearedBeforeSeq = state.latestSeq;
    state.selectedSeq = null;
    state.lastDetailSeq = undefined;
    renderNetwork();
  });

  dom.netSearch.addEventListener("input", function (ev) {
    state.netSearch = ev.target.value || "";
    renderNetwork();
  });

  dom.epSearch.addEventListener("input", function (ev) {
    state.epSearch = ev.target.value || "";
    renderEndpoints();
  });

  dom.epSort.addEventListener("change", function (ev) {
    state.epSort = ev.target.value || "rejections";
    renderEndpoints();
  });

  dom.epCliCopy.addEventListener("click", function () {
    copyText("rogrid inspect endpoints --unused", dom.epCliCopy);
  });

  dom.authForm.addEventListener("submit", function (ev) {
    ev.preventDefault();
    const val = (dom.authInput.value || "").trim();
    if (!val) return;
    state.token = val;
    try { sessionStorage.setItem(STORAGE_KEY, val); } catch (_) {}
    apiGet("/v1/inspect/ping")
      .then(function () {
        hideAuthGate();
        startPolling();
      })
      .catch(function () {});
  });

  document.addEventListener("keydown", function (ev) {
    const tag = document.activeElement ? document.activeElement.tagName : "";
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") {
      if (ev.key === "Escape") document.activeElement.blur();
      return;
    }
    if (ev.key === "/") {
      ev.preventDefault();
      const target = state.tab === "endpoints" ? dom.epSearch : dom.netSearch;
      if (target) target.focus();
      return;
    }
    if (state.tab === "network" && (ev.key === "ArrowDown" || ev.key === "ArrowUp")) {
      const list = getFilteredEvents();
      if (list.length === 0) return;
      ev.preventDefault();
      // Visual order is newest first (index len-1 down to 0)
      let curIdx = -1;
      for (let i = list.length - 1; i >= 0; i--) {
        if (list[i].seq === state.selectedSeq) {
          curIdx = list.length - 1 - i;
          break;
        }
      }
      const nextVis = ev.key === "ArrowDown"
        ? Math.min(list.length - 1, curIdx + 1)
        : Math.max(0, curIdx - 1);
      selectNetworkSeq(list[list.length - 1 - nextVis].seq, true);
    }
  });

  document.addEventListener("visibilitychange", function () {
    if (!document.hidden) pollNow();
  });

  // Boot
  if (loadToken()) {
    hideAuthGate();
    startPolling();
  } else {
    showAuthGate("");
  }
})();
