"use strict";

(function () {
  const STORAGE_KEY = "rogrid_inspector_token";
  const POLL_MS = 350;
  const MAX_CLIENT_EVENTS = 1500;

  const state = {
    token: "",
    tab: "network",
    paused: false,
    epoch: 0,
    sessionId: null,
    sessions: [],
    latestSeq: 0,
    clearedBeforeSeq: 0,
    events: [],
    selectedSeq: null,
    netFilter: "all",
    netSearch: "",
    stateData: null,
    selectedStore: null, // { scope: "global" | "player", key: string, player?: string }
    stateMode: "tree",
    endpointsData: null,
    epSearch: "",
    epSort: "rejections",
    pollTimer: null,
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
    const d = new Date(ms);
    return d.toTimeString().slice(0, 8);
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
    if (ev.aggregated) {
      return "×" + (ev.count || 1) + " batched";
    }
    if (ev.direction === "s2c") {
      return "—";
    }
    const ms = Number(ev.durationMs || 0);
    if (ms < 0.1) return "<0.1 ms";
    return ms.toFixed(1) + " ms";
  }

  function displayEndpoint(key) {
    return String(key || "").replace(/::/g, ".");
  }

  function splitEndpoint(key) {
    const str = displayEndpoint(key);
    const idx = str.lastIndexOf(".");
    if (idx === -1) return { ns: "", fn: str };
    return { ns: str.slice(0, idx + 1), fn: str.slice(idx + 1) };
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
        if (idx + 1 < val.length) container.appendChild(document.createTextNode(","));
        container.appendChild(document.createTextNode("\n"));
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
      if (val.t && val.v !== undefined && Object.keys(val).length <= 4) {
        container.appendChild(el("span", "tok-type", String(val.t)));
        container.appendChild(document.createTextNode("("));
        container.appendChild(el("span", "tok-num", String(val.v)));
        container.appendChild(document.createTextNode(")"));
        return;
      }
      const keys = Object.keys(val);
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
        if (idx + 1 < keys.length) container.appendChild(document.createTextNode(","));
        container.appendChild(document.createTextNode("\n"));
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
    const hash = window.location.hash || "";
    const match = hash.match(/(?:^#|&)t=([a-fA-F0-9]{16,128})/);
    if (match && match[1]) {
      state.token = match[1];
      try {
        sessionStorage.setItem(STORAGE_KEY, state.token);
      } catch (_) {}
      try {
        history.replaceState(null, "", window.location.pathname + window.location.search);
      } catch (_) {}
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

  function apiGet(path) {
    return fetch(path, {
      method: "GET",
      headers: {
        Authorization: "Bearer " + state.token,
      },
      cache: "no-store",
    }).then(function (res) {
      if (res.status === 401) {
        showAuthGate("Invalid or expired session token. Paste the token from .rogrid/companion.json.");
        throw new Error("unauthorized");
      }
      if (!res.ok) {
        throw new Error("HTTP " + res.status);
      }
      return res.json();
    });
  }

  function showAuthGate(errMsg) {
    document.getElementById("auth-gate").classList.remove("hidden");
    document.getElementById("workspace").classList.add("hidden");
    const errEl = document.getElementById("auth-error");
    if (errMsg) {
      errEl.textContent = errMsg;
      errEl.classList.remove("hidden");
    } else {
      errEl.classList.add("hidden");
    }
  }

  function hideAuthGate() {
    document.getElementById("auth-gate").classList.add("hidden");
    document.getElementById("workspace").classList.remove("hidden");
  }

  // --- Topbar & Session Chrome ---
  function updateChrome(meta) {
    if (meta.projectName) {
      document.getElementById("project-name").textContent = meta.projectName;
    }
    if (Array.isArray(meta.sessions)) {
      state.sessions = meta.sessions;
    }
    if (meta.sessionId && !state.sessionId) {
      state.sessionId = meta.sessionId;
    }

    const dot = document.getElementById("live-dot");
    const label = document.getElementById("session-label");
    dot.classList.remove("live", "ended");

    const cur = state.sessions.find(function (s) {
      return s.sessionId === (state.sessionId || meta.sessionId);
    });
    if (cur) {
      if (cur.live) {
        dot.classList.add("live");
        label.textContent = "Play Solo · " + cur.sessionId;
      } else {
        dot.classList.add("ended");
        label.textContent = "Ended · " + cur.sessionId;
      }
    } else {
      label.textContent = "Waiting for Studio";
    }

    const stale = document.getElementById("stale-pill");
    if (meta.staleBuild && meta.sessionBuildId && meta.latestBuildId) {
      stale.textContent = "Build #" + meta.sessionBuildId + " → #" + meta.latestBuildId;
      stale.classList.remove("hidden");
    } else {
      stale.classList.add("hidden");
    }

    renderSessionMenu();
  }

  function renderSessionMenu() {
    const menu = document.getElementById("session-menu");
    clearNode(menu);
    if (state.sessions.length === 0) {
      menu.appendChild(el("div", "empty-state", "No Studio Play sessions yet"));
      return;
    }
    state.sessions.forEach(function (s) {
      const btn = el("button", "session-option" + (s.sessionId === state.sessionId ? " active" : ""));
      btn.type = "button";
      const left = el("span", "", (s.live ? "● " : "○ ") + s.sessionId);
      const right = el("span", "muted-meta", (s.live ? "live" : "ended") + " · " + s.eventCount + " ev");
      btn.appendChild(left);
      btn.appendChild(right);
      btn.addEventListener("click", function () {
        state.sessionId = s.sessionId;
        state.latestSeq = 0;
        state.clearedBeforeSeq = 0;
        state.events = [];
        state.selectedSeq = null;
        menu.classList.add("hidden");
        document.getElementById("session-btn").setAttribute("aria-expanded", "false");
        pollNow();
      });
      menu.appendChild(btn);
    });
  }

  // --- Network Rendering ---
  function getFilteredEvents() {
    const q = state.netSearch.trim().toLowerCase();
    return state.events.filter(function (ev) {
      if (ev.seq <= state.clearedBeforeSeq) return false;
      if (state.netFilter === "request" && ev.kind !== "request") return false;
      if (state.netFilter === "event" && ev.kind !== "event" && ev.kind !== "unreliable") return false;
      if (state.netFilter === "errors" && ev.outcome === "ok" && !ev.sizeWarn) return false;
      if (q) {
        const ep = displayEndpoint(ev.endpoint).toLowerCase();
        const player = (ev.player && ev.player.name ? ev.player.name : "").toLowerCase();
        const detail = (ev.detail || "").toLowerCase();
        const argsStr = JSON.stringify(ev.args || "").toLowerCase();
        if (ep.indexOf(q) === -1 && player.indexOf(q) === -1 && detail.indexOf(q) === -1 && argsStr.indexOf(q) === -1) {
          return false;
        }
      }
      return true;
    });
  }

  function eventStatusBadge(ev) {
    if (ev.outcome === "rejected") {
      const failedCheck = (ev.checks || []).find(function (c) {
        return c.outcome === "reject";
      });
      return { cls: "pill pill-rejected", text: failedCheck ? failedCheck.label : "Rejected" };
    }
    if (ev.outcome === "invalid") {
      return { cls: "pill pill-invalid", text: "Invalid" };
    }
    if (ev.outcome === "error") {
      return { cls: "pill pill-rejected", text: "Error" };
    }
    if (ev.outcome === "left") {
      return { cls: "pill pill-muted", text: "Left" };
    }
    if (ev.sizeWarn) {
      return { cls: "pill pill-warn", text: (ev.approxBytes || 0) + "B warn" };
    }
    return { cls: "pill pill-ok", text: ev.direction === "s2c" ? "Sent" : "OK" };
  }

  function renderNetwork() {
    const visibleAll = state.events.filter(function (e) {
      return e.seq > state.clearedBeforeSeq;
    });
    const errorCount = visibleAll.filter(function (e) {
      return e.outcome !== "ok" || e.sizeWarn;
    }).length;
    document.getElementById("err-count").textContent = String(errorCount);

    const list = getFilteredEvents();
    const body = document.getElementById("net-rows");
    clearNode(body);

    if (list.length === 0) {
      body.appendChild(el("div", "empty-state", visibleAll.length === 0
        ? "No network events yet. Press Play in Roblox Studio to start streaming."
        : "No events match the current filter."));
      document.getElementById("net-footer-status").textContent = state.paused
        ? "Paused · " + visibleAll.length + " messages"
        : "Streaming · " + visibleAll.length + " messages";
      renderDetail(null);
      return;
    }

    if (!list.some(function (e) { return e.seq === state.selectedSeq; })) {
      state.selectedSeq = list[list.length - 1].seq;
    }

    // Show newest first
    for (let i = list.length - 1; i >= 0; i--) {
      const ev = list[i];
      const row = el("div", "net-row net-grid" + (ev.seq === state.selectedSeq ? " selected" : ""));
      row.appendChild(el("span", "cell-time", formatClock(ev.receivedAt)));

      const epCell = el("div", "cell-endpoint");
      epCell.appendChild(el("span", "dir-arrow" + (ev.direction === "s2c" ? " s2c" : ""), ev.direction === "s2c" ? "S\u2192C" : "C\u2192S"));
      const epText = el("span", "");
      const parts = splitEndpoint(ev.endpoint);
      if (parts.ns) epText.appendChild(el("span", "ep-ns", parts.ns));
      epText.appendChild(el("span", "ep-fn", parts.fn));
      epCell.appendChild(epText);
      row.appendChild(epCell);

      row.appendChild(el("span", "cell-player", ev.player && ev.player.name ? ev.player.name : "—"));

      const st = eventStatusBadge(ev);
      const stWrap = el("div");
      stWrap.appendChild(el("span", st.cls, st.text));
      row.appendChild(stWrap);

      row.appendChild(el("span", "cell-dur", formatDuration(ev)));

      row.addEventListener("click", function () {
        state.selectedSeq = ev.seq;
        renderNetwork();
      });
      body.appendChild(row);
    }

    document.getElementById("net-footer-status").textContent =
      (state.paused ? "Paused · " : "Streaming · ") + list.length + " shown (" + visibleAll.length + " total)";

    const selected = list.find(function (e) {
      return e.seq === state.selectedSeq;
    }) || null;
    renderDetail(selected);
  }

  function renderDetail(ev) {
    const card = document.getElementById("net-detail");
    clearNode(card);
    if (!ev) {
      card.appendChild(el("div", "empty-state", "Select a network event to inspect its checks pipeline, decoded payload, and outcome."));
      return;
    }

    const head = el("div", "detail-header");
    const titleGroup = el("div", "detail-title-group");
    const epRow = el("div", "detail-ep-row");
    epRow.appendChild(el("span", "detail-ep", displayEndpoint(ev.endpoint)));
    epRow.appendChild(el("span", "kind-tag", ev.kind + " · " + (ev.direction === "s2c" ? "S→C" : "C→S")));
    titleGroup.appendChild(epRow);

    const metaRow = el("div", "detail-ep-row");
    if (ev.src) {
      metaRow.appendChild(el("span", "source-tag", ev.src));
    }
    const pName = ev.player && ev.player.name ? ev.player.name : "Server";
    metaRow.appendChild(el("span", "muted-meta", pName + " · " + formatClock(ev.receivedAt) + " · " + formatDuration(ev)));
    titleGroup.appendChild(metaRow);
    head.appendChild(titleGroup);

    const copyBtn = el("button", "top-btn", "Copy JSON");
    copyBtn.type = "button";
    copyBtn.addEventListener("click", function () {
      copyText(JSON.stringify(ev, null, 2), copyBtn);
    });
    head.appendChild(copyBtn);
    card.appendChild(head);

    const body = el("div", "detail-body");

    // Checks pipeline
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

    // Outcome / rejection / warning verdict
    if (ev.outcome === "rejected") {
      body.appendChild(el("div", "verdict-box", "Rejected: " + (ev.detail ? JSON.stringify(ev.detail) : "Request rejected")));
    } else if (ev.outcome === "invalid") {
      body.appendChild(el("div", "verdict-box invalid", "Invalid payload: " + (ev.detail || "failed type validation")));
    } else if (ev.outcome === "error") {
      body.appendChild(el("div", "verdict-box", "Server error: " + (ev.detail || "handler threw")));
    } else if (ev.sizeWarn) {
      body.appendChild(el("div", "verdict-box warn", "Unreliable payload ~" + (ev.approxBytes || 0) + "B approaches Roblox's ~900B silent drop limit."));
    }

    // Decoded Payload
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

    // Reply (if request)
    if (ev.reply !== undefined && ev.reply !== null) {
      const repSec = el("div");
      repSec.appendChild(el("div", "section-label", "Reply" + (ev.returnType ? " (" + ev.returnType + ")" : "")));
      const repCode = el("pre", "code-card");
      renderSyntaxValue(repCode, ev.reply, 0);
      repSec.appendChild(repCode);
      body.appendChild(repSec);
    }

    card.appendChild(body);

    // Quiet CLI hint bar
    const cliText = "rogrid inspect events --endpoint " + displayEndpoint(ev.endpoint) +
      (ev.outcome !== "ok" ? " --outcome " + ev.outcome : "");
    const cliBar = el("div", "cli-bar");
    cliBar.appendChild(el("span", "cli-cmd", cliText));
    const cliCopy = el("button", "cli-copy-inline", "Copy CLI");
    cliCopy.type = "button";
    cliCopy.addEventListener("click", function () {
      copyText(cliText, cliCopy);
    });
    cliBar.appendChild(cliCopy);
    card.appendChild(cliBar);
  }

  // --- State Rendering ---
  function renderState() {
    const data = state.stateData;
    const rail = document.getElementById("state-rail-list");
    clearNode(rail);

    if (!data) {
      return;
    }

    const globalKeys = Object.keys(data.global || {}).sort();
    const playerKeys = Object.keys(data.player || {}).sort();
    const hydratedSet = {};
    (data.hydrated || []).forEach(function (h) {
      hydratedSet[h.name] = true;
    });

    // Pick default selected store if none selected
    if (!state.selectedStore) {
      if (playerKeys.length > 0) {
        const firstP = Object.keys((data.player[playerKeys[0]] && data.player[playerKeys[0]].players) || {})[0];
        state.selectedStore = { scope: "player", key: playerKeys[0], player: firstP };
      } else if (globalKeys.length > 0) {
        state.selectedStore = { scope: "global", key: globalKeys[0] };
      }
    }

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
      rail.appendChild(grp);
    }

    if (playerKeys.length > 0) {
      const grp = el("div");
      grp.appendChild(el("div", "rail-group-title", "Per-player · playerState"));
      playerKeys.forEach(function (k) {
        const storeObj = data.player[k] || {};
        const pNames = Object.keys(storeObj.players || {}).sort();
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
          if (hydratedSet[pn]) {
            pBtn.appendChild(el("span", "hydrated-dot", "Hydrated"));
          }
          pBtn.addEventListener("click", function () {
            state.selectedStore = { scope: "player", key: k, player: pn };
            renderState();
          });
          grp.appendChild(pBtn);
        });
      });
      rail.appendChild(grp);
    }

    const totalStores = globalKeys.length + playerKeys.length;
    document.getElementById("state-rail-footer").textContent =
      totalStores + " store" + (totalStores === 1 ? "" : "s") + " · " + (data.hydrated || []).length + " hydrated";

    // Snapshot body
    const snapBody = document.getElementById("state-snapshot-body");
    clearNode(snapBody);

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
        if (pn && ps.players && ps.players[pn]) {
          snapValue = ps.players[pn].value;
        }
      }
    }

    document.getElementById("state-title").textContent = snapTitle;
    document.getElementById("state-src").textContent = snapSrc;

    // Collect recently changed top-level field paths for highlight badges
    const recentPaths = {};
    (data.mutations || []).slice(0, 12).forEach(function (m) {
      if (!state.selectedStore || m.key !== state.selectedStore.key) return;
      if (state.selectedStore.scope === "player" && m.player && m.player.name !== state.selectedStore.player) return;
      (m.diffs || []).forEach(function (d) {
        if (!recentPaths[d.path]) recentPaths[d.path] = m.receivedAt;
      });
    });

    if (snapValue === null || snapValue === undefined) {
      snapBody.appendChild(el("div", "empty-state", "No state values captured yet."));
    } else if (state.stateMode === "json") {
      const pre = el("pre", "code-card");
      renderSyntaxValue(pre, snapValue, 0);
      snapBody.appendChild(pre);
    } else {
      renderTreeNodes(snapBody, snapValue, "", 0, recentPaths);
    }

    // Recent mutations
    const mutRows = document.getElementById("mutations-rows");
    clearNode(mutRows);
    const muts = data.mutations || [];
    document.getElementById("mutations-count").textContent = muts.length + " recorded";

    if (muts.length === 0) {
      mutRows.appendChild(el("div", "empty-state", "No state mutations recorded yet."));
      return;
    }

    muts.slice(0, 40).forEach(function (m) {
      (m.diffs || []).forEach(function (d) {
        const row = el("div", "mut-row mut-grid");
        const fieldName = displayEndpoint(m.key) + (m.player ? "[" + m.player.name + "]" : "") + "." + d.path;
        row.appendChild(el("span", "cell-endpoint", fieldName));

        const diffCell = el("span");
        diffCell.appendChild(el("span", "diff-old", formatPreviewInline(d.old)));
        diffCell.appendChild(document.createTextNode(" → "));
        diffCell.appendChild(el("span", "diff-new", formatPreviewInline(d.new)));
        row.appendChild(diffCell);

        row.appendChild(el("span", "muted-meta", m.via ? "via " + displayEndpoint(m.via) : "direct"));
        row.appendChild(el("span", "source-tag", m.source || "—"));
        row.appendChild(el("span", "cell-dur", formatAgo(m.receivedAt)));
        mutRows.appendChild(row);
      });
    });
  }

  function renderTreeNodes(container, val, prefix, depth, recentPaths) {
    if (val === null || typeof val !== "object" || (val.t && Object.keys(val).length <= 4)) {
      const row = el("div", "tree-row");
      row.style.paddingLeft = (8 + depth * 20) + "px";
      row.appendChild(el("span", "", formatPreviewInline(val)));
      container.appendChild(row);
      return;
    }
    const keys = Array.isArray(val)
      ? val.map(function (_, i) { return String(i + 1); })
      : Object.keys(val);

    keys.forEach(function (k, idx) {
      const itemVal = Array.isArray(val) ? val[idx] : val[k];
      const fullPath = prefix ? prefix + "." + k : k;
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
    document.getElementById("endpoints-summary").textContent =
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

    const body = document.getElementById("ep-rows");
    clearNode(body);

    if (rows.length === 0) {
      body.appendChild(el("div", "empty-state", "No declared endpoints match the filter."));
      return;
    }

    rows.forEach(function (ep) {
      const row = el("div", "ep-row ep-grid" + (ep.unused ? " unused" : ""));
      const epCell = el("div", "cell-endpoint");
      epCell.appendChild(el("span", "dir-arrow" + (ep.direction === "s2c" ? " s2c" : ""), ep.direction === "s2c" ? "S\u2192C" : "C\u2192S"));
      const epText = el("span", "");
      const parts = splitEndpoint(ep.key);
      if (parts.ns) epText.appendChild(el("span", "ep-ns", parts.ns));
      epText.appendChild(el("span", "ep-fn", parts.fn));
      epCell.appendChild(epText);
      if (ep.unused) {
        epCell.appendChild(el("span", "pill pill-muted", "Unused"));
      }
      row.appendChild(epCell);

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
      body.appendChild(row);
    });
  }

  // --- Polling Loop (GET-only) ---
  function pollNow() {
    if (!state.token || state.paused || document.hidden) return;
    const sessParam = state.sessionId ? "&session=" + encodeURIComponent(state.sessionId) : "";

    if (state.tab === "network") {
      apiGet("/v1/inspect/events?since=" + state.latestSeq + "&limit=250" + sessParam)
        .then(function (res) {
          if (state.epoch && res.epoch && res.epoch !== state.epoch) {
            state.events = [];
            state.latestSeq = 0;
            state.clearedBeforeSeq = 0;
            state.sessionId = null;
          }
          state.epoch = res.epoch || state.epoch;
          updateChrome(res);
          if (Array.isArray(res.events) && res.events.length > 0) {
            res.events.forEach(function (ev) {
              state.events.push(ev);
              if (ev.seq > state.latestSeq) state.latestSeq = ev.seq;
            });
            if (state.events.length > MAX_CLIENT_EVENTS) {
              state.events.splice(0, state.events.length - MAX_CLIENT_EVENTS);
            }
          }
          renderNetwork();
        })
        .catch(function () {});
    } else if (state.tab === "state") {
      apiGet("/v1/inspect/state?" + (state.sessionId ? "session=" + encodeURIComponent(state.sessionId) : ""))
        .then(function (res) {
          state.epoch = res.epoch || state.epoch;
          state.stateData = res;
          updateChrome(res);
          renderState();
        })
        .catch(function () {});
    } else if (state.tab === "endpoints") {
      apiGet("/v1/inspect/endpoints?" + (state.sessionId ? "session=" + encodeURIComponent(state.sessionId) : ""))
        .then(function (res) {
          state.epoch = res.epoch || state.epoch;
          state.endpointsData = res;
          updateChrome(res);
          renderEndpoints();
        })
        .catch(function () {});
    }
  }

  function startPolling() {
    if (state.pollTimer) clearInterval(state.pollTimer);
    pollNow();
    state.pollTimer = setInterval(pollNow, POLL_MS);
  }

  // --- Wire UI Events ---
  document.querySelectorAll(".nav-tab").forEach(function (btn) {
    btn.addEventListener("click", function () {
      state.tab = btn.getAttribute("data-tab") || "network";
      document.querySelectorAll(".nav-tab").forEach(function (b) {
        const active = b === btn;
        b.classList.toggle("active", active);
        b.setAttribute("aria-selected", active ? "true" : "false");
      });
      document.getElementById("view-network").classList.toggle("hidden", state.tab !== "network");
      document.getElementById("view-state").classList.toggle("hidden", state.tab !== "state");
      document.getElementById("view-endpoints").classList.toggle("hidden", state.tab !== "endpoints");
      pollNow();
    });
  });

  document.getElementById("session-btn").addEventListener("click", function () {
    const menu = document.getElementById("session-menu");
    const open = menu.classList.toggle("hidden") === false;
    document.getElementById("session-btn").setAttribute("aria-expanded", open ? "true" : "false");
  });

  document.addEventListener("click", function (ev) {
    const picker = document.getElementById("session-picker");
    if (!picker.contains(ev.target)) {
      document.getElementById("session-menu").classList.add("hidden");
      document.getElementById("session-btn").setAttribute("aria-expanded", "false");
    }
  });

  document.getElementById("pause-btn").addEventListener("click", function () {
    state.paused = !state.paused;
    const btn = document.getElementById("pause-btn");
    btn.classList.toggle("active", state.paused);
    btn.textContent = state.paused ? "Resume" : "Pause";
    if (!state.paused) pollNow();
    renderNetwork();
  });

  document.getElementById("clear-btn").addEventListener("click", function () {
    state.clearedBeforeSeq = state.latestSeq;
    state.selectedSeq = null;
    renderNetwork();
  });

  document.querySelectorAll("#net-filter-group .seg-btn").forEach(function (btn) {
    btn.addEventListener("click", function () {
      state.netFilter = btn.getAttribute("data-filter") || "all";
      document.querySelectorAll("#net-filter-group .seg-btn").forEach(function (b) {
        b.classList.toggle("active", b === btn);
      });
      renderNetwork();
    });
  });

  document.getElementById("net-search").addEventListener("input", function (ev) {
    state.netSearch = ev.target.value || "";
    renderNetwork();
  });

  document.querySelectorAll("#state-view-toggle .seg-btn").forEach(function (btn) {
    btn.addEventListener("click", function () {
      state.stateMode = btn.getAttribute("data-mode") || "tree";
      document.querySelectorAll("#state-view-toggle .seg-btn").forEach(function (b) {
        b.classList.toggle("active", b === btn);
      });
      renderState();
    });
  });

  document.getElementById("ep-search").addEventListener("input", function (ev) {
    state.epSearch = ev.target.value || "";
    renderEndpoints();
  });

  document.getElementById("ep-sort").addEventListener("change", function (ev) {
    state.epSort = ev.target.value || "rejections";
    renderEndpoints();
  });

  document.getElementById("ep-cli-copy").addEventListener("click", function () {
    copyText("rogrid inspect endpoints --unused", document.getElementById("ep-cli-copy"));
  });

  document.getElementById("auth-form").addEventListener("submit", function (ev) {
    ev.preventDefault();
    const val = (document.getElementById("auth-input").value || "").trim();
    if (!val) return;
    state.token = val;
    try {
      sessionStorage.setItem(STORAGE_KEY, val);
    } catch (_) {}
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
      const target = state.tab === "endpoints" ? document.getElementById("ep-search") : document.getElementById("net-search");
      if (target) target.focus();
      return;
    }
    if (state.tab === "network" && (ev.key === "ArrowDown" || ev.key === "ArrowUp")) {
      const list = getFilteredEvents();
      if (list.length === 0) return;
      ev.preventDefault();
      // Visual order is newest first (reversed list)
      const rev = list.slice().reverse();
      const curIdx = rev.findIndex(function (e) { return e.seq === state.selectedSeq; });
      const nextIdx = ev.key === "ArrowDown"
        ? Math.min(rev.length - 1, curIdx + 1)
        : Math.max(0, curIdx - 1);
      state.selectedSeq = rev[nextIdx].seq;
      renderNetwork();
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
