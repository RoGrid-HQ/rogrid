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
    stateRailList: $("state-rail-list"),
    stateRailFooter: $("state-rail-footer"),
    stateTitle: $("state-title"),
    stateSrc: $("state-src"),
    stateSnapshotBody: $("state-snapshot-body"),
    mutationsCount: $("mutations-count"),
    mutationsRows: $("mutations-rows"),
    endpointsSummary: $("endpoints-summary"),
    epSearch: $("ep-search"),
    epSort: $("ep-sort"),
    epRows: $("ep-rows"),
    epCliCopy: $("ep-cli-copy"),
  };

  const state = {
    token: "",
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
    hasRenderedNetwork: false,
    netFilter: "all",
    netSearch: "",
    stateData: null,
    lastStateRaw: "",
    selectedStore: null,
    stateMode: "tree",
    endpointsData: null,
    lastEndpointsRaw: "",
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

    const copyBtn = el("button", "top-btn", "Copy JSON");
    copyBtn.type = "button";
    copyBtn.addEventListener("click", function () {
      const clean = Object.assign({}, ev);
      delete clean._search;
      copyText(JSON.stringify(clean, null, 2), copyBtn);
    });
    head.appendChild(copyBtn);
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

  // --- State Rendering ---
  function renderState() {
    const data = state.stateData;
    clearNode(dom.stateRailList);
    if (!data) return;

    const globalKeys = Object.keys(data.global || {}).sort();
    const playerKeys = Object.keys(data.player || {}).sort();
    const hydratedSet = {};
    (data.hydrated || []).forEach(function (h) { hydratedSet[h.name] = true; });

    if (!state.selectedStore) {
      if (playerKeys.length > 0) {
        const firstP = Object.keys((data.player[playerKeys[0]] && data.player[playerKeys[0]].players) || {})[0];
        state.selectedStore = { scope: "player", key: playerKeys[0], player: firstP };
      } else if (globalKeys.length > 0) {
        state.selectedStore = { scope: "global", key: globalKeys[0] };
      }
    }

    const railFrag = document.createDocumentFragment();
    if (globalKeys.length > 0) {
      const grp = el("div");
      grp.appendChild(el("div", "rail-group-title", "Global · RoGrid.state"));
      globalKeys.forEach(function (k) {
        const active = state.selectedStore && state.selectedStore.scope === "global" && state.selectedStore.key === k;
        const btn = el("button", "rail-item" + (active ? " active" : ""), displayEndpoint(k));
        btn.type = "button";
        btn.addEventListener("click", function () {
          state.selectedStore = { scope: "global", key: k };
          renderState();
        });
        grp.appendChild(btn);
      });
      railFrag.appendChild(grp);
    }

    if (playerKeys.length > 0) {
      const grp = el("div");
      grp.appendChild(el("div", "rail-group-title", "Per-player · playerState"));
      playerKeys.forEach(function (k) {
        const pNames = Object.keys((data.player[k] && data.player[k].players) || {}).sort();
        const headerBtn = el("button", "rail-item", displayEndpoint(k));
        headerBtn.type = "button";
        headerBtn.addEventListener("click", function () {
          state.selectedStore = { scope: "player", key: k, player: pNames[0] };
          renderState();
        });
        grp.appendChild(headerBtn);

        pNames.forEach(function (pn) {
          const active = state.selectedStore && state.selectedStore.scope === "player" &&
            state.selectedStore.key === k && state.selectedStore.player === pn;
          const pBtn = el("button", "rail-item rail-sub" + (active ? " active" : ""));
          pBtn.type = "button";
          pBtn.appendChild(el("span", "", pn));
          if (hydratedSet[pn]) pBtn.appendChild(el("span", "hydrated-dot", "Hydrated"));
          pBtn.addEventListener("click", function () {
            state.selectedStore = { scope: "player", key: k, player: pn };
            renderState();
          });
          grp.appendChild(pBtn);
        });
      });
      railFrag.appendChild(grp);
    }
    dom.stateRailList.appendChild(railFrag);

    const totalStores = globalKeys.length + playerKeys.length;
    dom.stateRailFooter.textContent =
      totalStores + " store" + (totalStores === 1 ? "" : "s") + " · " + (data.hydrated || []).length + " hydrated";

    clearNode(dom.stateSnapshotBody);
    let snapValue = null;
    let snapSrc = "";
    let snapTitle = "Live Snapshot";
    if (state.selectedStore) {
      if (state.selectedStore.scope === "global" && data.global && data.global[state.selectedStore.key]) {
        const g = data.global[state.selectedStore.key];
        snapValue = g.value;
        snapSrc = g.src || "";
        snapTitle = displayEndpoint(state.selectedStore.key);
      } else if (state.selectedStore.scope === "player" && data.player && data.player[state.selectedStore.key]) {
        const ps = data.player[state.selectedStore.key];
        snapSrc = ps.src || "";
        const pn = state.selectedStore.player;
        snapTitle = displayEndpoint(state.selectedStore.key) + (pn ? " · " + pn : "");
        if (pn && ps.players && ps.players[pn]) snapValue = ps.players[pn].value;
      }
    }

    dom.stateTitle.textContent = snapTitle;
    dom.stateSrc.textContent = snapSrc;

    const recentPaths = {};
    (data.mutations || []).slice(0, 12).forEach(function (m) {
      if (!state.selectedStore || m.key !== state.selectedStore.key) return;
      if (state.selectedStore.scope === "player" && m.player && m.player.name !== state.selectedStore.player) return;
      (m.diffs || []).forEach(function (d) {
        if (!recentPaths[d.path]) recentPaths[d.path] = m.receivedAt;
      });
    });

    if (snapValue === null || snapValue === undefined) {
      dom.stateSnapshotBody.appendChild(el("div", "empty-state", "No state values captured yet."));
    } else if (state.stateMode === "json") {
      const pre = el("pre", "code-card");
      renderSyntaxValue(pre, snapValue, 0);
      dom.stateSnapshotBody.appendChild(pre);
    } else {
      const treeFrag = document.createDocumentFragment();
      renderTreeNodes(treeFrag, snapValue, "", 0, recentPaths);
      dom.stateSnapshotBody.appendChild(treeFrag);
    }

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
        row.appendChild(el("span", "muted-meta", m.via ? "via " + displayEndpoint(m.via) : "direct"));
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

  function renderTreeNodes(container, val, prefix, depth, recentPaths) {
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
      const isNested = itemVal !== null && typeof itemVal === "object" && !(itemVal.t && Object.keys(itemVal).length <= 4);

      const row = el("div", "tree-row" + (recentPaths[fullPath] ? " changed" : ""));
      row.style.paddingLeft = (8 + depth * 20) + "px";

      const left = el("div", "tree-left");
      left.appendChild(el("span", "tok-key", k));
      if (!isNested) {
        left.appendChild(document.createTextNode(":"));
        const valSpan = el("span");
        renderSyntaxValue(valSpan, itemVal, 0);
        left.appendChild(valSpan);
      } else {
        const count = Array.isArray(itemVal) ? itemVal.length : Object.keys(itemVal).length;
        left.appendChild(el("span", "tok-muted", Array.isArray(itemVal) ? "[" + count + "]" : "{" + count + "}"));
      }
      row.appendChild(left);

      const right = el("div", "tree-right");
      if (recentPaths[fullPath]) {
        right.appendChild(el("span", "changed-badge", "changed " + formatAgo(recentPaths[fullPath])));
      }
      const tyLabel = Array.isArray(itemVal)
        ? "array"
        : (itemVal && typeof itemVal === "object" && itemVal.t ? itemVal.t : typeof itemVal);
      right.appendChild(el("span", "tree-type", tyLabel));
      row.appendChild(right);
      container.appendChild(row);

      if (isNested && depth < 4) {
        renderTreeNodes(container, itemVal, fullPath, depth + 1, recentPaths);
      }
    });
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
      const row = el("div", "ep-row ep-grid" + (ep.unused ? " unused" : ""));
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
      frag.appendChild(row);
    });
    dom.epRows.appendChild(frag);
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
        renderState();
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
    renderState();
  });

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
