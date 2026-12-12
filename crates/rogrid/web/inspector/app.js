(() => {
  "use strict";

  const $ = id => document.getElementById(id);
  const el = (tag, cls, ...children) => {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    node.append(...children);
    return node;
  };
  const span = (cls, ...children) => el("span", cls, ...children);
  const dot = (cls = "") => span("dot " + cls);
  const empty = text => el("div", "empty", text);
  const nameOf = key => key.replace(/::/g, ".");
  const capital = text => text[0].toUpperCase() + text.slice(1);
  const count = (n, label) => n.toLocaleString("en-US") + " " + label + (n === 1 ? "" : "s");
  const duration = ms => ms == null ? "–" : ms.toFixed(2) + " ms";
  const query = id => $(id + "-search").value.trim().toLowerCase();
  const build = () => "#" + (meta.sessionBuildId ?? meta.latestBuildId);
  const issue = ev => ev.outcome !== "ok" || ev.sizeWarn;
  const host = window.location.host;
  const storageKey = "rogrid_inspector_token";
  const tabs = ["network", "state", "endpoints"];

  let token, timer, request, meta = {}, session, dismissed, waiting = false, paused = false;
  let tab = "network", filter = "all", mode = "tree";
  let latestSeq = 0, selected, closed = false, visible = [], lastBucket;
  const events = new Map(), buckets = new Map();
  let snapshot, endpoints, invoked, store, entryId, player, clearedMutation = 0, baseline;
  let lastState, lastAudit, offline = false;
  const folded = new Set(), expandedStores = new Set(), collapsedGroups = new Set();

  function svg(tag, attrs) {
    const node = document.createElementNS("http://www.w3.org/2000/svg", tag);
    for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, v);
    return node;
  }

  function icon(id, tone = "") {
    const node = svg("svg", { class: "icon " + tone, "aria-hidden": true });
    node.append(svg("use", { href: "#i-" + id }));
    return node;
  }

  function button(cls, label, action, ...children) {
    const node = el("button", cls, ...children);
    node.type = "button";
    node.setAttribute("aria-label", label);
    node.addEventListener("click", action);
    return node;
  }

  function cell(text, cls = "") {
    const node = span("truncate " + cls, text);
    node.title = text;
    return node;
  }

  async function copy(btn, value) {
    try {
      await navigator.clipboard.writeText(value);
      btn.classList.add("copied");
      setTimeout(() => btn.classList.remove("copied"), 1200);
    } catch {
      btn.title = "Clipboard unavailable. Select and copy the text manually.";
    }
  }

  function copyButton(value, label, cls, ...children) {
    const btn = button(cls, label, () => copy(btn, value), ...children);
    btn.title = label;
    return btn;
  }

  function cli(text) {
    return copyButton(text, "Copy command", "cli", icon("terminal"), span("", text), icon("copy"));
  }

  function route(dir, full = false) {
    const back = dir === "s2c";
    const [client, server] = full ? ["Client", "Server"] : ["C", "S"];
    return span(full ? "line" : "line route mono" + (back ? " reverse" : ""),
      back ? server : client, icon("arrow"), back ? client : server);
  }

  function bar(value, max) {
    const fill = span();
    fill.style.width = Math.min(100, 100 * value / (max || 1)) + "%";
    if (value) fill.style.minWidth = "3px";
    return span("track", fill);
  }

  // Tagged values come from the runtime preview encoder.
  function preview(value) {
    if (value == null || value.t === "nil") return "nil";
    if (value.t === "Instance") return "Instance<" + value.class + ">(" + value.path + ")";
    if (value.t === "buffer" || value.t === "bytes") return value.t + "(" + value.len + " bytes)";
    if (typeof value.t === "string") return value.t + "(" + (value.v ?? "…") + ")";
    if (typeof value === "object") return count(Object.keys(value).length, "item");
    return JSON.stringify(value);
  }

  function syntax(pre, value, params, indent = "") {
    if (value == null || typeof value !== "object" || typeof value.t === "string") {
      pre.append(span(value?.t ? "typed" : typeof value, preview(value)));
      if (value?.hex) pre.append(span("muted", " 0x" + value.hex + (value.truncated ? "…" : "")));
      return;
    }
    const keys = Object.keys(value);
    const named = Array.isArray(value) && params?.length === keys.length;
    pre.append("{");
    keys.forEach((key, i) => {
      pre.append(i ? ",\n" : "\n", indent + "  ");
      if (named || !Array.isArray(value)) {
        pre.append(span("key", named ? params[i].name : key));
        if (named && params[i].type) pre.append(span("muted", " : " + params[i].type));
        pre.append(" = ");
      }
      syntax(pre, value[key], null, indent + "  ");
    });
    pre.append(keys.length ? "\n" + indent + "}" : "}");
  }

  const writable = () => meta.live && !meta.readOnly;
  const playerKey = p => p.userId || p.name;
  const canInvoke = ep => writable() && ep.direction === "c2s" && !ep.aggregated;
  const authError = "Invalid or expired session token. Paste the token from .rogrid/companion.json.";

  async function command(payload) {
    if (!writable()) throw new Error("This session is read-only.");
    const { sessionId, epoch } = meta;
    const url = "/v1/inspect/command";
    const headers = { Authorization: "Bearer " + token, "Content-Type": "application/json" };
    async function send(path, options) {
      const res = await fetch(path, { headers, cache: "no-store", ...options });
      if (sessionId !== meta.sessionId || epoch !== meta.epoch) throw new Error("The playtest changed.");
      if (res.status === 401) auth(authError);
      const text = await res.text();
      let data;
      try { data = JSON.parse(text); } catch { throw new Error(text || "HTTP " + res.status); }
      if (!res.ok) throw new Error(data.error || "HTTP " + res.status);
      return data;
    }
    const { id } = await send(url, { method: "POST", body: JSON.stringify({ ...payload, sessionId }) });
    if (!id) throw new Error("The companion returned no command ID.");
    const deadline = Date.now() + 16500;
    for (;;) {
      const data = await send(url + "/" + encodeURIComponent(id), { method: "GET" });
      if (data.status === "completed") return data.result;
      if (data.status !== "pending") throw new Error(data.error || "Command failed.");
      if (Date.now() >= deadline) throw new Error("Play Solo timed out. The command may still complete.");
      await new Promise(resolve => setTimeout(resolve, 90));
    }
  }

  function knownPlayers() {
    const players = new Map();
    function add(p) {
      if (p?.name) players.set(playerKey(p), p);
    }
    (snapshot?.players || []).forEach(add);
    (snapshot?.hydrated || []).forEach(add);
    if (!players.size) for (const { ev } of events.values()) add(ev.player);
    return [...players.values()];
  }

  function lossy(v) {
    if (!v || typeof v !== "object") return false;
    if (v.truncated === true || v.__truncated === true) return true;
    if (typeof v.t === "string" && Object.keys(v).length <= 4) return !["nil", "EnumItem"].includes(v.t);
    return Object.values(v).some(lossy);
  }

  function jsonValue(v) {
    if (v == null || v.t === "nil") return null;
    if (v.t === "EnumItem") return v.v;
    if (Array.isArray(v)) return v.map(jsonValue);
    if (typeof v !== "object") return v;
    return Object.fromEntries(Object.entries(v).map(([k, value]) => [k, jsonValue(value)]));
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

  function option(value, label, selected = false) {
    const node = el("option", "", label);
    node.value = value;
    node.selected = selected;
    return node;
  }

  function control(tag, cls, label) {
    const node = el(tag, cls);
    node.setAttribute("aria-label", label);
    return node;
  }

  function invokeForm(ep, replay = false) {
    const title = el("h2", "", replay ? "Replay in Play Solo" : "Invoke");
    const players = knownPlayers();
    if (ep.player && !players.some(p => playerKey(p) === playerKey(ep.player))) players.push(ep.player);
    const who = control(players.length ? "select" : "input", "control", "Player");
    who.placeholder = "Player name or UserId";
    players.forEach((p, i) => who.append(option(i, p.name, ep.player && playerKey(p) === playerKey(ep.player))));
    const raw = el("input");
    raw.type = "checkbox";
    raw.disabled = (ep.wire || "standard") !== "standard";
    const toggle = el("label", "line raw", raw, "Raw",
      span("muted", raw.disabled ? "(standard wire only)" : "(bypass argument schema)"));
    const args = control("textarea", "control mono", "Arguments as a JSON array");
    args.spellcheck = false;
    const params = ep.params || [];
    const truncated = replay && lossy(ep.args);
    const defaults = replay ? jsonValue(ep.args || []) : params.map(p => defaultArgForType(p.type));
    args.value = truncated ? "" : JSON.stringify(defaults);
    args.placeholder = "Enter a JSON array";
    const status = el("div", truncated ? "negative" : "muted",
      truncated ? "The capture is incomplete. Enter the full arguments before sending." : "Runs validation, checks, and the server handler.");
    status.setAttribute("role", "status");
    const send = button("btn primary primary-btn", "Send", async () => {
      const player = players.length ? playerKey(players[who.value]) : who.value.trim();
      try {
        if (!player) throw new Error("Choose a player name or UserId.");
        const values = JSON.parse(args.value);
        if (!Array.isArray(values)) throw new Error("Arguments must be a JSON array.");
        send.disabled = true;
        status.className = "muted";
        status.textContent = "Executing in Play Solo…";
        const result = await command({ kind: "callEndpoint", endpoint: ep.endpoint || ep.key, player,
          args: values, raw: !!raw.checked && !raw.disabled });
        const { outcome = "ok", detail, reply } = result;
        status.className = "line result " + (outcome === "ok" ? "positive" : "negative");
        status.replaceChildren(icon(outcome === "ok" ? "check" : "alert"), "Outcome: " + outcome);
        if (detail) status.append(" (" + detail + ")");
        if (reply != null) status.append(span("mono", "reply: " + JSON.stringify(reply)));
        lastAudit = undefined;
        poll();
      } catch (err) {
        status.className = "negative";
        status.textContent = err.message;
      } finally {
        send.disabled = false;
      }
    }, icon("play"), "Send");
    const controls = el("div", "line invoke-controls");
    if (!replay) controls.append(span("muted", "Player"));
    controls.append(span("line player-input", icon("person"), who));
    if (replay) {
      title.append(toggle);
    } else {
      const signature = "(" + params.map(p => p.name + ": " + p.type).join(", ") + ")" + (ep.returnType ? " → " + ep.returnType : "");
      title.append(span("mono blue", nameOf(ep.key)), cell(signature, "mono muted"),
        button("push muted", "Close", () => setInvocation(), icon("close")));
      controls.append(toggle);
    }
    controls.append(send);
    return el("div", "invoke", title, controls, replay ? args : el("label", "muted", "Arguments · JSON array", args), status);
  }

  // Only rebuild the form when the target changes, so polling preserves edits and results.
  function setInvocation(ep) {
    const card = $("ep-invoke-card");
    invoked = ep?.key;
    card.classList.toggle("hidden", !ep);
    card.replaceChildren(...(ep ? [invokeForm(ep)] : []));
    for (const row of $("ep-rows").querySelectorAll(".ep-row")) row.classList.toggle("selected", row.dataset.key === invoked);
  }

  // Network activity uses half-second buckets independent of the bounded row list.
  function ingest(ev) {
    const search = [nameOf(ev.endpoint), ev.player?.name, ev.detail, JSON.stringify(ev.args)].join("\n");
    events.set(ev.seq, { ev, search: search.toLowerCase() });
    latestSeq = ev.seq;
    const time = Math.floor(ev.receivedAt / 500);
    const b = buckets.get(time) || { calls: 0, errors: 0, warnings: 0 };
    b.calls += ev.count || 1;
    if (ev.outcome !== "ok") b.errors++;
    if (ev.sizeWarn) b.warnings++;
    buckets.set(time, b);
    if (events.size > 1500) {
      const oldest = events.keys().next().value;
      events.get(oldest).row?.remove();
      events.delete(oldest);
    }
  }

  function activity(force) {
    const current = meta.sessions?.find(s => s.sessionId === meta.sessionId);
    const end = meta.live ? Date.now() : current?.endedAt || current?.lastSeen || Date.now();
    const now = Math.floor(end / 500);
    if (!force && lastBucket === now) return;
    lastBucket = now;
    let calls = 0, errors = 0, warnings = 0, max = 1;
    for (const [time, b] of buckets) {
      if (time <= now - 120) {
        buckets.delete(time);
        continue;
      }
      calls += b.calls;
      errors += b.errors;
      warnings += b.warnings;
      max = Math.max(max, b.calls);
    }
    const bars = document.createDocumentFragment();
    const step = 1040 / 120;
    for (const [time, b] of buckets) {
      const height = Math.max(2, 66 * b.calls / max);
      const x = (119 + time - now) * step + 1;
      const rect = (y, height, fill) => svg("rect", { x, y, width: step - 2.6, height, rx: 1.25, fill });
      const column = rect(76 - height, height, b.calls === max ? "#245beb" : "#6894f8");
      const title = svg("title", {});
      title.textContent = count(b.calls, "call") + ", " + count(b.errors, "error") + ", " + count(b.warnings, "warning");
      column.append(title);
      bars.append(column);
      if (b.errors || b.warnings) bars.append(rect(67 - height, 7, b.errors ? "#e14956" : "#edb65b"));
    }
    $("bars").replaceChildren(bars);
    $("calls").textContent = calls.toLocaleString("en-US");
    $("errors").textContent = count(errors, "error");
    $("warnings").textContent = count(warnings, "warning");
  }

  function outcome(ev) {
    if (ev.outcome !== "ok") return span("outcome line negative", icon("alert"), capital(ev.outcome));
    if (ev.sizeWarn) return span("outcome line warning", icon("warn"), "Size warning");
    return ev.direction === "s2c" ? span("outcome line muted", dot(), "Sent") : span("outcome line positive", dot(), "OK");
  }

  function networkRow(ev) {
    const date = new Date(ev.receivedAt);
    const time = date.toTimeString().slice(0, 8) + "." + String(date.getMilliseconds()).padStart(3, "0");
    const endpoint = span("line endpoint mono", cell(nameOf(ev.endpoint)));
    if (ev.aggregated) endpoint.append(span("badge", "×" + ev.count));
    const ms = ev.direction === "s2c" ? null : ev.maxMs ?? ev.durationMs;
    const row = el("button", "net-row grid net-grid",
      span("mono muted", time), route(ev.direction), endpoint, cell(ev.player?.name || "Server", "muted"),
      outcome(ev), span(ms == null ? "mono secondary" : "mono", duration(ms)));
    row.dataset.seq = String(ev.seq);
    return row;
  }

  function select(seq, scroll = false) {
    if (seq != null && seq === selected && !scroll) return;
    const previous = events.get(selected);
    previous?.row.classList.remove("selected");
    const current = events.get(seq);
    $("net-detail").hidden = !current;
    selected = seq;
    if (!current) {
      $("net-detail").replaceChildren();
      return;
    }
    current.row.classList.add("selected");
    if (scroll) current.row.scrollIntoView({ block: "nearest" });
    if (current !== previous) renderDetail(current.ev);
  }

  function renderNetwork(incremental = false) {
    const q = query("net");
    const rows = document.createDocumentFragment();
    let issues = 0;
    visible = [];
    for (const record of Array.from(events.values()).reverse()) {
      const { ev, search } = record;
      if (issue(ev)) issues++;
      if ((filter === "errors" && !issue(ev)) ||
          (filter === "request" && ev.kind !== "request") ||
          (filter === "event" && ev.kind === "request") || !search.includes(q)) continue;
      record.row ??= networkRow(ev);
      visible.push(ev.seq);
      if (!incremental || !record.row.parentNode) rows.append(record.row);
    }
    if (incremental) $("net-rows").prepend(rows);
    else $("net-rows").replaceChildren(rows);
    $("err-count").textContent = issues;
    $("filter-info").hidden = !q && filter === "all" && !!visible.length;
    $("filter-label").textContent = !events.size ? "Waiting for network calls" :
      "Showing " + count(visible.length, filter === "errors" ? "issue" : "call");
    $("reset-filter").hidden = !q && filter === "all";
    select(closed ? undefined : visible.includes(selected) ? selected : visible[0]);
  }

  function renderDetail(ev) {
    const endpoint = nameOf(ev.endpoint);
    const close = button("push", "Close details", closeDetails, icon("close"));
    const json = copyButton(JSON.stringify(ev, null, 2), "Copy JSON", "btn push", icon("copy"), "Copy JSON");
    const head = el("div", "detail-heading",
      el("div", "line muted", span("blue", capital(ev.kind)), route(ev.direction, true), close),
      el("div", "line", el("h2", "mono", endpoint), json));
    if (ev.src) head.append(span("line mono muted", icon("source"), cell(ev.src)));
    const body = el("div", "scroll", head);
    const bytes = "~" + (ev.approxBytes || 0) + " B";
    if (ev.outcome !== "ok") {
      const failed = ev.checks?.find(c => c.outcome === "reject");
      const label = failed ? "Rejected by " + failed.label : capital(ev.outcome);
      const box = el("div", "verdict", el("strong", "line", icon("alert"), label));
      if (ev.detail || failed?.detail) box.append(el("p", "", ev.detail || failed.detail));
      body.append(box);
    }
    if (ev.sizeWarn) {
      body.append(el("div", "verdict warning",
        el("strong", "line", icon("warn"), "Large unreliable payload", span("push mono", bytes)),
        bar(ev.approxBytes, 1024), el("p", "", "Near the drop limit. Send fewer samples per update.")));
    }
    if (canInvoke(ev)) {
      const holder = el("div");
      const replay = button("btn blue", "Replay", () => {
        const open = !holder.firstChild;
        replay.setAttribute("aria-expanded", open);
        holder.replaceChildren(...(open ? [invokeForm(ev, true)] : []));
      }, icon("history"), "Replay");
      replay.setAttribute("aria-expanded", false);
      json.parentNode.append(replay);
      body.append(holder);
    }
    if (ev.direction === "c2s") {
      const title = el("h2", "", "Server checks");
      const checks = ev.checks || [];
      if (checks.length) title.append(span("push mono muted", duration(ev.durationMs)));
      const list = el("div", "checks", title);
      const types = { label: "Types", outcome: ev.outcome === "invalid" ? "invalid" : "pass" };
      for (const check of [types, ...checks]) {
        const ok = check.outcome === "pass";
        const text = ok ? "Passed" : check.outcome === "reject" ? "Rejected" : capital(check.outcome);
        const row = el("div", "line check", ok ? icon("check", "positive") : icon("close", "negative"),
          cell(check.label, "mono"), span(ok ? "push positive" : "push negative", text));
        if (checks.length) row.append(span("mono muted", duration(check.durationMs)));
        list.append(row);
      }
      body.append(list);
    }
    function payload(label, type, value, params) {
      const pre = el("pre");
      syntax(pre, value, params);
      const copyValue = copyButton(JSON.stringify(value, null, 2), "Copy " + label, "push muted", icon("copy"));
      body.append(el("div", "payload", el("h2", "", label, span("mono muted", type), copyValue), pre));
    }
    payload("Payload", bytes, ev.args, ev.params);
    if (ev.reply != null) payload("Reply", ev.returnType || "", ev.reply);
    const cmd = "rogrid inspect" + placeFlag() + " events --endpoint " + endpoint + (ev.outcome === "ok" ? "" : " --outcome " + ev.outcome);
    $("net-detail").replaceChildren(body, cli(cmd));
  }

  function closeDetails() {
    closed = true;
    select();
  }

  // State snapshots and mutations share Luau's one-based array paths.
  function pathOf(base, field) {
    if (!field || field === "(root)") return base;
    return base && !field.startsWith("[") ? base + "." + field : base + field;
  }

  function when(ms) {
    const time = el("time", "muted", "–");
    if (ms) {
      time.dataset.ms = ms;
      time.title = new Date(ms).toLocaleString();
      updateAge(time);
    }
    return time;
  }

  function updateAge(time) {
    const age = Math.max(0, Math.floor((Date.now() - time.dataset.ms) / 1000));
    time.textContent = age < 60 ? age + " s ago" : age < 3600 ? Math.floor(age / 60) + " m ago" : Math.floor(age / 3600) + " h ago";
    time.classList.toggle("recent", age <= 2);
    if (age > 2) time.parentNode?.classList.remove("changed");
  }

  // A draft belongs to one session, store and entry. Never retarget it on refresh.
  const newDraft = () => ({ ops: new Map() });
  let draft = newDraft();
  const dirty = () => draft.ops.size > 0 || draft.json !== undefined;

  async function submitState(payload) {
    if (draft.busy || !draft.target || !writable()) return;
    if (dirty() && payload.action !== "patch" && payload.action !== "replace") {
      draft.error = "Apply or cancel the pending changes first.";
      renderApply();
      return;
    }
    const pending = draft;
    pending.busy = true;
    pending.message = pending.error = "";
    renderApply();
    try {
      await command({ kind: "setState", store, ...payload });
      if (draft !== pending) return;
      draft = newDraft();
      if (payload.action === "add") entryId = String(payload.key);
      if (payload.action === "remove") entryId = undefined;
      draft.message = "Updated in Play Solo.";
      lastState = undefined;
      if (paused) renderState();
      else poll();
    } catch (err) {
      if (draft !== pending) return;
      draft.busy = false;
      draft.error = err.message;
      renderApply();
    }
  }

  function renderApply() {
    const bar = $("state-apply-bar");
    for (const btn of document.querySelectorAll("#state-view-toggle .seg-btn")) {
      btn.disabled = dirty() && btn.getAttribute("data-mode") !== mode;
    }
    const error = draft.invalid || draft.error;
    const message = draft.busy ? "Applying…" : error || draft.message;
    bar.classList.toggle("hidden", !dirty() && !message);
    bar.classList.toggle("error", !!error);
    const label = draft.json !== undefined ? "Pending JSON replacement" : count(draft.ops.size, "pending change");
    bar.replaceChildren(error ? icon("alert") : dot(), message || label);
    if (!dirty()) return;
    const cancel = button("btn push", "Cancel", () => {
      draft = newDraft();
      renderState();
    }, "Cancel");
    const apply = button("btn primary primary-btn", "Apply", () => {
      if (draft.invalid) return;
      const change = draft.json !== undefined ? { action: "replace", value: JSON.parse(draft.json) }
        : { action: "patch", ops: [...draft.ops.values()] };
      submitState({ ...draft.target, ...change });
    }, "Apply");
    cancel.disabled = !!draft.busy;
    apply.disabled = !!(draft.invalid || draft.busy);
    bar.append(cancel, apply);
  }

  function jsonEditor(value, editable) {
    if (!editable) {
      const pre = el("pre");
      syntax(pre, value);
      return pre;
    }
    const initial = JSON.stringify(jsonValue(value), null, 2);
    const input = control("textarea", "control mono json-editor", "State JSON");
    input.spellcheck = false;
    input.value = draft.json ?? initial;
    input.addEventListener("input", () => {
      if (draft.busy) return;
      draft.error = draft.message = draft.invalid = "";
      draft.json = input.value === initial ? undefined : input.value;
      try { JSON.parse(input.value); } catch (err) { draft.invalid = "Invalid JSON. " + err.message; }
      input.setAttribute("aria-invalid", !!draft.invalid);
      renderApply();
    });
    input.setAttribute("aria-invalid", !!draft.invalid);
    return input;
  }

  function inlineValue(v, path, segments, schema, optional) {
    const op = draft.ops.get(path);
    const current = op ? op.value : jsonValue(v);
    const value = preview(current);
    const kind = schema?.kind || typeof current;
    const options = kind === "union" ? schema.options : kind === "boolean" ? [true, false] : null;
    const cls = "mono " + (current == null ? "muted" : typeof current);
    const holder = span("line");
    function edit() {
      if (draft.busy) return;
      const input = options ? control("select", "control inline-select", path) : control("input", "control inline-input", path);
      if (options) {
        if (current == null) input.append(option("", "nil", true));
        for (const opt of options) input.append(option(JSON.stringify(opt), String(opt), current === opt));
      } else {
        input.type = kind === "number" ? "number" : "text";
        input.value = current ?? "";
      }
      const initial = input.value;
      const editing = draft;
      let done = false;
      function finish(cancel = false, unset = false) {
        if (done || editing !== draft) return;
        done = true;
        draft.editing = false;
        if (!cancel && (unset || input.value !== initial)) {
          const raw = input.value;
          const val = unset ? null : options ? JSON.parse(raw) : kind === "number" ? Number(raw) : raw;
          draft.error = draft.message = "";
          if (kind === "number" && !unset && (!raw || !Number.isFinite(val))) draft.error = "Enter a valid number.";
          else if (val === jsonValue(v)) draft.ops.delete(path);
          else draft.ops.set(path, unset ? { op: "unset", path: segments } : { op: "set", path: segments, value: val });
        }
        renderState();
      }
      draft.editing = true;
      holder.replaceChildren(input);
      if (optional) {
        const nil = button("blue", "Set nil", () => finish(false, true), "Set nil");
        nil.addEventListener("mousedown", e => e.preventDefault());
        holder.append(nil);
      }
      if (options) input.addEventListener("change", () => finish());
      input.addEventListener("blur", () => finish());
      input.addEventListener("keydown", e => {
        if (e.key === "Escape" || e.key === "Enter") {
          e.stopPropagation();
          finish(e.key === "Escape");
        }
      });
      input.focus();
    }
    const change = button("inline-val-btn " + cls, "Edit " + path, edit, value);
    if (op) holder.append(cell(preview(v), "mono muted"), icon("arrow", "muted"), change, icon("check", "blue"));
    else holder.append(change);
    return holder;
  }

  function renderTree(body, value, changes, schema, writable, prefix = "", segments = []) {
    const table = v => v && typeof v === "object" && typeof v.t !== "string";
    const depth = segments.length;
    if (schema?.kind === "optional") schema = schema.inner;
    const entries = table(value) ? Object.entries(value) : [["(root)", value]];
    for (const [k, v] of entries) {
      const field = Array.isArray(value) ? "[" + (Number(k) + 1) + "]" : k;
      const path = pathOf(prefix, field) || "(root)";
      const parts = [...segments, k];
      const desc = schema?.fields?.find(f => f.name === k);
      const child = desc?.schema || schema?.value;
      const optional = desc?.optional || schema?.kind === "map" || child?.kind === "optional";
      const fieldSchema = child?.kind === "optional" ? child.inner : child;
      const editable = writable && table(value) && !Array.isArray(value) && fieldSchema?.kind !== "readonly";
      const type = table(v) ? "table" : v?.t || (v == null ? "nil" : typeof v);
      const open = !folded.has(path);
      let label = cell(field, "field mono");
      if (table(v)) {
        label = button("field mono line", path, () => {
          if (open) folded.add(path);
          else folded.delete(path);
          renderState();
        }, icon(open ? "down" : "right"), cell(field));
        label.setAttribute("aria-expanded", open);
      }
      label.style.paddingLeft = depth * 34 + 22 + "px";
      label.style.backgroundPositionX = depth ? depth * 34 - 25 + "px" : "-1px";
      const changed = changes.get(path);
      const pending = draft.ops.has(path);
      const display = editable && !table(v) && !lossy(v)
        ? inlineValue(v, path, parts, fieldSchema, optional)
        : cell(preview(v), "mono " + (table(v) ? "muted" : type));
      const row = el("div", "grid tree-grid" + (pending ? " pending" : ""), label, display,
        cell(type, "mono muted"), pending ? span("blue", "Pending") : when(changed?.at));
      if (changed?.direct && Date.now() - changed.at < 3000) row.classList.add("changed");
      body.append(row);
      if (table(v) && open) renderTree(body, v, changes, fieldSchema, editable, path, parts);
    }
  }

  function mutations() {
    const changes = new Map(), rows = document.createDocumentFragment();
    let writes = 0, diffs = 0;
    for (const m of snapshot.mutations || []) {
      if (clearedMutation && m.seq <= clearedMutation) continue;
      const local = m.key === store && (!player || !m.player || m.player.name === player);
      const base = nameOf(m.key) + (m.player ? "[" + m.player.name + "]" : "");
      writes++;
      for (const d of m.diffs) {
        diffs++;
        if (local) {
          let path = d.path;
          while (path && !changes.has(path)) {
            changes.set(path, { at: m.receivedAt, direct: path === d.path });
            path = path.replace(/(\.[^.[\]]+|\[\d+\]|^[^.[\]]+)$/, "");
          }
        }
        const full = pathOf(base, d.path);
        const label = cell(local && d.path !== "(root)" ? d.path : full, "mono");
        label.title = full;
        const change = span("line mono", cell(preview(d.old), "negative"), icon("arrow", "muted"), cell(preview(d.new), "positive"));
        const trigger = m.via === "Inspector" ? span("badge", "Inspector")
          : m.via ? cell(nameOf(m.via), "mono blue") : span("muted", "Direct");
        rows.append(el("div", "grid mutation-grid", label, change, trigger, cell(m.source || "–", "mono muted"), when(m.receivedAt)));
      }
    }
    $("mutations-count").textContent = diffs + " recorded";
    $("mutations-count").title = count(diffs, "diff") + " (" + count(writes, "write") + ")";
    $("mutations-rows").replaceChildren(diffs ? rows : empty("No state mutations recorded yet."));
    return changes;
  }

  const storeGroups = {
    state: "Global", playerState: "Per player", savedState: "Saved · savedState",
    mirrorState: "Mirrored · mirrorState", publicMap: "Public maps", privateMap: "Private maps",
  };

  function catalog() {
    if (!snapshot) return [];
    const { global = {}, player = {}, privateMaps = {}, declaredStates = [] } = snapshot;
    const declarations = new Map(declaredStates.map(d => [d.key, d]));
    const keys = new Set([...Object.keys(global), ...Object.keys(player), ...Object.keys(privateMaps)]);
    return [...keys].sort().map(key => {
      const data = { ...declarations.get(key), ...(global[key] || player[key]) };
      const kind = data.stateKind || (privateMaps[key] ? "privateMap" : player[key] ? "playerState" : "state");
      const map = kind === "publicMap" || kind === "privateMap";
      const entries = kind === "privateMap" ? privateMaps[key] : map ? data.value : data.players;
      const readOnly = data.readOnly || kind === "savedState" || kind === "mirrorState";
      return { ...data, key, kind, map, readOnly, entries: entries || {} };
    });
  }

  function chooseStore(key, id) {
    if (store !== key || entryId !== id) {
      draft = newDraft();
      folded.clear();
    }
    store = key;
    entryId = id;
    renderState();
  }

  function renderRail(stores) {
    const q = query("state-rail");
    const rail = document.createDocumentFragment();
    const hydrated = new Set((snapshot?.hydrated || []).map(p => p.name));
    for (const [kind, title] of Object.entries(storeGroups)) {
      const match = k => nameOf(k).toLowerCase().includes(q);
      const group = stores.filter(s => s.kind === kind && (match(s.key) || match(kind) ||
        (kind === "playerState" && Object.keys(s.entries).some(match))));
      if (!group.length) continue;
      const collapsed = collapsedGroups.has(kind) && !q;
      const header = button("group", title, () => {
        if (collapsed) collapsedGroups.delete(kind);
        else collapsedGroups.add(kind);
        renderRail(stores);
      }, title, span("push mono", group.length));
      header.setAttribute("aria-expanded", !collapsed);
      rail.append(header);
      if (collapsed) continue;
      for (const { key, entries, map, readOnly } of group) {
        const players = kind === "playerState" && Object.keys(entries).length > 0;
        const open = players && (expandedStores.has(key) || !match(key));
        const active = store === key && !open;
        const glyph = readOnly ? "lock" : map ? "state" : kind === "state" ? "cube" : open ? "down" : "right";
        const item = button("rail-item" + (active ? " selected" : ""), nameOf(key), () => {
          if (open) expandedStores.delete(key);
          else if (players) expandedStores.add(key);
          chooseStore(key, store === key ? entryId : undefined);
        }, icon(glyph), cell(nameOf(key), "mono"));
        if (players) item.setAttribute("aria-expanded", open);
        rail.append(item);
        if (!open) continue;
        for (const name of Object.keys(entries).sort()) {
          if (!match(key) && !match(kind) && !match(name)) continue;
          const btn = button("player" + (store === key && name === entryId ? " selected" : ""), name,
            () => chooseStore(key, name), icon("person"), cell(name));
          if (hydrated.has(name)) btn.append(dot("push positive"));
          rail.append(btn);
        }
      }
    }
    $("state-rail-list").replaceChildren(rail.firstChild ? rail : empty("No stores found."));
    $("stores-count").textContent = stores.length;
    $("state-rail-footer").replaceChildren(dot(hydrated.size ? "positive" : "secondary"), count(hydrated.size, "player") + " hydrated");
    return hydrated;
  }

  function mapKey(s, id) {
    return s.keyKind === "number" ? Number(id) : s.keyKind === "Player" ? Number(id) || id : id;
  }

  function renderEntries(s, ids, entry, label) {
    const bar = $("state-entry-bar");
    bar.replaceChildren();
    const show = s && (s.map || s.readOnly || ids.length > 1 || entry?.status);
    bar.classList.toggle("hidden", !show);
    if (!show) return;
    const title = s.map && s.keyKind !== "Player" ? "Key" : "Player";
    const select = control("select", "control entry-select", title);
    const filter = control("input", "control", "Filter entries");
    function options() {
      const list = ids.filter(id => label(id).toLowerCase().includes(filter.value.toLowerCase()));
      select.replaceChildren(...list.map((id, i) => option(id, label(id) + "  (" + (i + 1) + "/" + list.length + ")", id === entryId)));
      if (!list.includes(entryId)) {
        const prompt = option("", list.length ? "Select a row" : ids.length ? "No matching rows" : "No rows yet", true);
        prompt.disabled = true;
        select.append(prompt);
      }
    }
    bar.append(span("muted", title));
    if (ids.length > 6) {
      filter.placeholder = "Filter " + ids.length + " entries";
      filter.addEventListener("input", options);
      bar.append(filter);
    }
    options();
    select.addEventListener("change", () => chooseStore(s.key, select.value));
    if (title === "Player") bar.append(span("line player-input", icon("person"), select));
    else bar.append(select);
    if (entry?.status) bar.append(span("line positive", icon("check"), capital(entry.status)));
    if (s.readOnly) {
      const source = s.kind === "mirrorState" ? "mirrored from DataStore" : "DataStore-backed";
      bar.append(span("line push muted", icon("lock"), "Read-only (" + source + ")"));
      return;
    }
    if (s.map && writable() && s.keyKind !== "Player") {
      const input = control("input", "control", "New key");
      input.type = s.keyKind === "number" ? "number" : "text";
      input.placeholder = input.type === "number" ? "New integer key" : "New key";
      if (entryId != null) bar.append(button("btn negative", "Remove", () =>
        submitState({ action: "remove", key: mapKey(s, entryId) }), "Remove"));
      bar.append(span("line push", input, button("btn blue", "Add", () => {
        const value = input.value.trim();
        if (value) submitState({ action: "add", key: mapKey(s, value) });
      }, "+ Add")));
    }
    if (s.kind !== "privateMap" || !entry) return;
    const viewers = new Set((entry.viewers || []).map(playerKey));
    const players = knownPlayers();
    bar.append(span("muted viewers", "Viewers"));
    if (!players.length) bar.append(span("muted", "No live players"));
    for (const p of players) {
      const id = playerKey(p), on = viewers.has(id);
      const pill = button("btn viewer-pill" + (on ? " on" : ""), p.name, () => {
        const next = new Set(viewers);
        if (on) next.delete(id);
        else next.add(id);
        submitState({ kind: "setViewers", key: mapKey(s, entryId), viewers: [...next] });
      }, on ? icon("check") : span("", "+"), p.name);
      pill.setAttribute("aria-pressed", on);
      pill.disabled = !writable();
      bar.append(pill);
    }
  }

  function renderState(refresh = false) {
    if (!snapshot) return;
    const stores = catalog();
    let s = stores.find(item => item.key === store);
    if (!s) {
      s = stores.find(item => !item.map && item.kind !== "state") || stores[0];
      store = s?.key;
      entryId = undefined;
      if (s) expandedStores.add(store);
    }
    const ids = Object.keys(s?.entries || {}).sort();
    if (!ids.includes(entryId)) entryId = ids[0];
    const entry = s?.entries[entryId];
    player = s && !s.map && s.kind !== "state" ? entryId : undefined;
    const value = s?.kind === "state" ? s.value : s?.kind === "publicMap" ? entry : entry?.value;
    const editable = writable() && !s?.readOnly && value !== undefined;
    const binding = JSON.stringify([store, s?.kind, entryId, entry?.player?.userId, editable]);
    const focused = document.activeElement;
    const typing = ["INPUT", "SELECT", "TEXTAREA"].includes(focused?.tagName) &&
      ($("state-entry-bar").contains(focused) || $("snapshot").contains(focused));
    if (draft.binding && draft.binding !== binding) {
      const lost = dirty() || draft.editing;
      draft = newDraft();
      if (lost) draft.error = "The selected player or row changed. Unsaved edits were discarded.";
    } else if (refresh && (dirty() || draft.editing || draft.busy || typing)) {
      if (typing) lastState = undefined;
      return;
    }
    draft.binding = binding;
    draft.target = player ? { player: entry?.player?.userId || player } : {};
    if (s?.map && entryId != null) draft.target.key = mapKey(s, entryId);
    if (!s || s.readOnly) draft.target = null;
    const players = knownPlayers();
    const label = id => s?.keyKind === "Player"
      ? s.entries[id]?.key?.name || players.find(p => String(p.userId) === id)?.name || id : id;
    const hydrated = renderRail(stores);
    const title = $("state-title");
    title.replaceChildren(cell(store ? nameOf(store) : "State", "mono"));
    if (entryId != null) title.append(icon("right", "muted"), cell(label(entryId)));
    if (hydrated.has(player)) title.append(span("line positive", icon("check"), "Hydrated"));
    $("state-src").textContent = s?.src || "";
    renderEntries(s, ids, entry, label);
    const changes = mutations();
    const body = document.createDocumentFragment();
    $("tree-head").hidden = mode === "json";
    if (value === undefined) body.append(empty("No state values captured yet."));
    else if (mode === "json") body.append(jsonEditor(value, editable && !lossy(value)));
    else renderTree(body, value, changes, s.schema, editable);
    $("state-snapshot-body").replaceChildren(body);
    renderApply();
    footer();
  }

  // Endpoint counts are cumulative on the server. Clear only changes the local baseline.
  function renderEndpoints() {
    if (!endpoints) return;
    const q = query("ep");
    const sort = $("ep-sort").value || "rejections";
    const all = endpoints.endpoints.map(ep => {
      const before = baseline?.get(ep.key);
      const delta = k => (ep[k] || 0) - (before?.[k] || 0);
      return { ...ep, calls: delta("calls"), rejections: delta("rejections") + delta("errors") + delta("invalid"),
        sizeWarnings: delta("sizeWarnings") };
    });
    const rows = all.filter(ep => nameOf(ep.key).toLowerCase().includes(q) || ep.src.toLowerCase().includes(q));
    if (invoked && !rows.some(ep => ep.key === invoked && canInvoke(ep))) setInvocation();
    rows.sort((a, b) => sort === "name" ? a.key.localeCompare(b.key) : b[sort] - a[sort] || b.calls - a.calls);
    const active = all.filter(ep => ep.calls).length;
    const sum = k => all.reduce((n, ep) => n + ep[k], 0);
    const metrics = [
      ["Declared", "cube", all.length, ""], ["Active", "network", active, ""],
      ["Unused", "clear", all.length - active, "muted"], ["Rejections", "alert", sum("rejections"), "negative"],
      ["Size warnings", "warn", sum("sizeWarnings"), "warning"],
    ];
    $("endpoints-summary").replaceChildren(...metrics.map(([title, id, n, tone]) =>
      el("div", "metric", span("line muted", icon(id, tone), title), el("strong", tone, n))));
    $("audit-project").textContent = meta.projectName + " · " + $("session-label").textContent + " · Build " + build();
    const columns = ["Endpoint", "Route", "Kind", "Calls", "Rejections", "Max time", "Source"];
    const sorted = { name: 0, calls: 3, rejections: 4, maxMs: 5 }[sort];
    $("ep-columns").replaceChildren(...columns.map((label, i) => {
      const node = span("", label);
      if (i === sorted) node.append(" ", icon("descending", sort === "name" ? "ascending" : ""));
      return node;
    }));
    const maxCalls = Math.max(1, ...rows.map(ep => ep.calls));
    const maxRej = Math.max(1, ...rows.map(ep => ep.rejections));
    const list = document.createDocumentFragment();
    for (const ep of rows) {
      const endpoint = span("line mono endpoint", cell(nameOf(ep.key)));
      if (!ep.calls) endpoint.append(span("badge", "Unused"));
      const kind = span("line", capital(ep.kind));
      if (ep.sizeWarnings) kind.append(icon("warn", "warning"));
      const volume = span("line mono volume", span("", ep.calls), bar(ep.calls, maxCalls));
      const failures = span("line mono " + (ep.rejections ? "negative" : "secondary"), ep.rejections);
      if (ep.rejections) failures.append(bar(ep.rejections, maxRej));
      const fields = [endpoint, route(ep.direction), kind, volume, failures,
        span("mono", duration(ep.calls ? ep.maxMs : null)), cell(ep.src, "mono muted")];
      const cls = "grid ep-grid ep-row" + (ep.calls ? "" : " secondary") + (ep.key === invoked ? " selected" : "");
      const row = canInvoke(ep) ? button(cls, "Invoke " + nameOf(ep.key), () => setInvocation(ep), ...fields)
        : el("div", cls, ...fields);
      row.dataset.key = ep.key;
      list.append(row);
    }
    $("ep-rows").replaceChildren(rows.length ? list : empty("No declared endpoints match the filter."));
    $("build").textContent = "Showing " + (q ? rows.length + " of " : "all ") + count(all.length, "declaration");
  }

  function footer(offline = false) {
    const status = $("status");
    const live = !offline && (waiting || meta.live);
    const label = offline ? "Reconnecting" : waiting ? "Dev server ready" : live ? "Live" : "Ended";
    status.className = "line " + (paused ? "warning" : live ? "positive" : "muted");
    status.replaceChildren(paused ? icon("pause") : dot(live ? "live" : ""), paused ? "Paused" : label);
    const audit = tab === "endpoints" && !waiting;
    $("address").hidden = audit;
    if (!audit) $("build").textContent = "Build #" + (waiting ? meta.latestBuildId : meta.sessionBuildId ?? meta.latestBuildId);
    const shortcuts = tab === "network" && !paused && !waiting;
    $("shortcuts").hidden = !shortcuts;
    const info = $("footer-info");
    info.hidden = shortcuts;
    if (waiting) info.textContent = "Waiting for Play Solo";
    else if (audit) info.replaceChildren(cli("rogrid inspect" + placeFlag() + " endpoints --unused"));
    else if (tab === "state" && store) {
      info.replaceChildren(cli("rogrid inspect" + placeFlag() + " state --store " + nameOf(store) + (player ? " --player " + player : "")));
    } else info.textContent = paused ? "Resume to load new events" : "";
  }

  function placeFlag() {
    return meta.multiPlace && meta.place ? " --place " + meta.place : "";
  }

  function showTab() {
    for (const id of tabs) $("view-" + id).hidden = waiting || id !== tab;
    $("waiting").hidden = !waiting;
    $(tab + "-actions").append($("actions"));
    footer();
  }

  function menu(open) {
    $("session-menu").hidden = !open;
    $("session-btn").setAttribute("aria-expanded", open);
    if (!open) return;
    const choices = (meta.sessions || []).map(s => button("", s.sessionId, () => pick(s),
      dot(s.live ? "live" : "secondary"), cell(s.sessionId, "mono"), span("push muted", s.live ? "Live" : "Ended")));
    $("session-menu").replaceChildren(...(choices.length ? choices : [empty("No sessions yet.")]));
  }

  function pick(s) {
    menu(false);
    session = s.live && s === meta.sessions[0] ? undefined : s.sessionId;
    lastState = lastAudit = undefined;
    setPaused(false);
  }

  function updateSession(data) {
    const accessChanged = meta.live !== data.live || !!meta.readOnly !== !!data.readOnly;
    const reset = data.epoch !== meta.epoch || data.sessionId !== meta.sessionId;
    if (reset) {
      if (!data.sessionId || (meta.epoch && data.epoch !== meta.epoch)) session = undefined;
      latestSeq = clearedMutation = 0;
      snapshot = endpoints = store = entryId = player = baseline = dismissed = selected = undefined;
      closed = false;
      events.clear();
      buckets.clear();
      expandedStores.clear();
      folded.clear();
      renderNetwork();
      for (const id of ["state-title", "state-src", "stores-count", "state-rail-list", "state-rail-footer",
        "state-snapshot-body", "mutations-rows", "mutations-count", "ep-rows", "endpoints-summary", "audit-project"]) {
        $(id).replaceChildren();
      }
    }
    const changed = reset || accessChanged || meta.staleBuild !== data.staleBuild ||
      meta.latestBuildId !== data.latestBuildId || meta.projectName !== data.projectName ||
      meta.place !== data.place || !!meta.multiPlace !== !!data.multiPlace;
    meta = data;
    if (reset || accessChanged) {
      draft = newDraft();
      setInvocation();
      for (const id of ["state-entry-bar", "state-apply-bar"]) $(id).classList.add("hidden");
      if (events.has(selected)) renderDetail(events.get(selected).ev);
      if (endpoints && tab !== "endpoints") renderEndpoints();
      if (snapshot && tab !== "state") renderState();
    }
    $("readonly-pill").classList.toggle("hidden", !meta.readOnly);
    const placePill = $("place-pill");
    if (placePill) {
      const showPlace = !!(meta.multiPlace && meta.place);
      placePill.classList.toggle("hidden", !showPlace);
      placePill.textContent = showPlace ? meta.place : "";
    }
    const wait = !meta.sessionId || (!meta.live && !session);
    if (!changed && wait === waiting) return reset;
    waiting = wait;
    $("project-name").textContent = meta.projectName;
    $("session-label").textContent = waiting ? "Sessions" : meta.live ? "Play Solo" : "Ended";
    $("live-dot").classList.toggle("live", !!meta.live);
    $("stale").hidden = waiting || !meta.staleBuild || dismissed === meta.latestBuildId;
    $("stale-current").textContent = "Studio is running build " + build() + ".";
    $("stale-next").textContent = "Restart Play Solo to use build #" + meta.latestBuildId + ".";
    if (waiting) {
      const recent = meta.sessions.slice(0, 3);
      $("recent").hidden = !recent.length;
      $("recent-project").textContent = meta.projectName;
      $("recent-list").replaceChildren(...recent.map(s =>
        button("", "Inspect " + s.sessionId, () => pick(s), span("line mono", dot(), cell(s.sessionId)),
          span("muted", "Ended"), span("mono muted", count(s.eventCount, "call")),
          span(s.failureCount ? "negative" : "muted", count(s.failureCount, "error")), icon("right"))));
    }
    showTab();
    return reset;
  }

  function auth(message) {
    const locked = message !== undefined;
    $("auth-gate").classList.toggle("hidden", !locked);
    $("workspace").classList.toggle("hidden", locked);
    $("server").hidden = !locked;
    $("tabs").hidden = $("session-picker").hidden = locked;
    $("auth-error").textContent = message || "";
    if (locked) {
      token = "";
      $("auth-input").focus();
    } else {
      $("auth-input").value = "";
    }
    try { sessionStorage.setItem(storageKey, token); } catch {}
  }

  // Supersede an in-flight response when the user changes views, pauses or switches sessions.
  async function poll() {
    clearTimeout(timer);
    request?.abort();
    if (!token || paused || document.hidden) return;
    const controller = new AbortController();
    request = controller;
    const pin = session ? "&session=" + encodeURIComponent(session) : "";
    const path = tab === "network" ? "events?since=" + latestSeq + "&limit=1000" + pin : tab + "?" + pin.slice(1);
    try {
      let raw;
      try {
        const res = await fetch("/v1/inspect/" + path, {
          method: "GET", headers: { Authorization: "Bearer " + token }, cache: "no-store", signal: controller.signal,
        });
        if (controller.signal.aborted) return;
        if (res.status === 401) return auth(authError);
        if (!res.ok) throw new Error("HTTP " + res.status);
        raw = await res.text();
      } catch {
        if (!controller.signal.aborted) {
          offline = true;
          footer(true);
        }
        return;
      }
      if (controller.signal.aborted) return;
      if (offline) {
        offline = false;
        footer();
      }
      if (tab === "state" && raw === lastState) {
        for (const node of document.querySelectorAll("time[data-ms]")) updateAge(node);
        return;
      }
      if (tab === "endpoints" && raw === lastAudit) return;
      const data = JSON.parse(raw);
      const oldSeq = latestSeq;
      const reset = updateSession(data);
      if (reset) lastState = lastAudit = undefined;
      if (tab === "network") {
        // A new session can restart its sequence below the previous cursor.
        if (reset && oldSeq && data.totalInRing > data.events.length) return poll();
        for (const ev of data.events) if (ev.seq > latestSeq) ingest(ev);
        const changed = reset || data.events.length > 0;
        if (changed) renderNetwork(!reset);
        activity(changed);
      } else if (tab === "state") {
        lastState = raw;
        snapshot = data;
        renderState(true);
      } else {
        lastAudit = raw;
        endpoints = data;
        renderEndpoints();
      }
    } finally {
      if (!controller.signal.aborted && token && !paused && !document.hidden) timer = setTimeout(poll, 350);
    }
  }

  function setPaused(value) {
    paused = value;
    $("pause-btn").classList.toggle("primary", paused);
    $("pause-btn").replaceChildren(icon(paused ? "play" : "pause"), paused ? "Resume" : "Pause");
    footer();
    poll();
  }

  function toggleGroup(selector, attr, change) {
    const controls = document.querySelectorAll(selector);
    for (const control of controls) {
      control.setAttribute("aria-pressed", control.classList.contains("active"));
      control.addEventListener("click", () => {
        for (const other of controls) {
          other.classList.toggle("active", control === other);
          other.setAttribute("aria-pressed", control === other);
        }
        change(control.getAttribute("data-" + attr));
      });
    }
  }

  toggleGroup(".nav-tab", "tab", next => {
    tab = next;
    showTab();
    if (tab === "endpoints") renderEndpoints();
    if (tab === "state") renderState();
    if (paused && ((tab === "endpoints" && !endpoints) || (tab === "state" && !snapshot))) {
      $(tab === "state" ? "state-snapshot-body" : "ep-rows").replaceChildren(empty("Resume to load this view."));
    }
    poll();
  });
  toggleGroup("#net-filter-group .seg-btn", "filter", value => {
    filter = value;
    renderNetwork();
  });
  toggleGroup("#state-view-toggle .seg-btn", "mode", value => {
    if (dirty() && value !== mode) return;
    mode = value;
    renderState();
  });
  $("session-btn").addEventListener("click", () => menu($("session-menu").hidden));
  document.addEventListener("click", e => {
    if (!$("session-picker").contains(e.target)) menu(false);
  });
  $("dismiss").addEventListener("click", () => {
    dismissed = meta.latestBuildId;
    $("stale").hidden = true;
  });
  $("pause-btn").addEventListener("click", () => setPaused(!paused));
  $("clear-btn").addEventListener("click", () => {
    if (tab === "network") {
      events.clear();
      buckets.clear();
      closed = false;
      renderNetwork();
      activity(true);
    } else if (tab === "state" && snapshot) {
      clearedMutation = snapshot.mutations[0]?.seq || 0;
      renderState();
    } else if (endpoints) {
      baseline = new Map(endpoints.endpoints.map(ep => [ep.key, ep]));
      renderEndpoints();
    }
  });

  $("net-rows").addEventListener("click", e => {
    const row = e.target.closest(".net-row");
    if (row) {
      closed = false;
      select(Number(row.dataset.seq));
    }
  });
  $("net-search").addEventListener("input", () => renderNetwork());
  $("reset-filter").addEventListener("click", () => {
    $("net-search").value = "";
    document.querySelector("#net-filter-group .seg-btn").click();
  });
  $("state-rail-search").addEventListener("input", () => renderRail(catalog()));
  $("ep-search").addEventListener("input", renderEndpoints);
  $("ep-sort").addEventListener("change", renderEndpoints);
  for (const btn of document.querySelectorAll("[data-copy]")) btn.addEventListener("click", () => copy(btn, btn.dataset.copy));

  $("reveal").addEventListener("click", () => {
    const reveal = $("auth-input").type === "password";
    $("auth-input").type = reveal ? "text" : "password";
    $("reveal").setAttribute("aria-pressed", reveal);
  });
  $("auth-form").addEventListener("submit", async e => {
    e.preventDefault();
    const value = $("auth-input").value.trim();
    if (!value) return;
    try {
      const res = await fetch("/v1/inspect/ping", { method: "GET", headers: { Authorization: "Bearer " + value }, cache: "no-store" });
      if (!res.ok) return auth("Invalid or expired session token.");
      token = value;
      auth();
      poll();
    } catch {
      auth("Cannot reach the dev server. Check that rogrid dev is running.");
    }
  });
  document.addEventListener("keydown", e => {
    if (!token || waiting || e.metaKey || e.ctrlKey || e.altKey) return;
    if (["INPUT", "SELECT", "TEXTAREA"].includes(document.activeElement?.tagName)) {
      if (e.key === "Escape") document.activeElement.blur();
      return;
    }
    if (e.key === "/") {
      e.preventDefault();
      $(({ network: "net", endpoints: "ep", state: "state-rail" })[tab] + "-search").focus();
    } else if (e.key === "Escape") {
      if (!$("session-menu").hidden) menu(false);
      else if (tab === "network") closeDetails();
      else if (tab === "endpoints") setInvocation();
    } else if (tab === "network" && visible.length && ["ArrowUp", "ArrowDown"].includes(e.key)) {
      e.preventDefault();
      const index = visible.indexOf(selected) + (e.key === "ArrowDown" ? 1 : -1);
      closed = false;
      select(visible[Math.max(0, Math.min(visible.length - 1, index))], true);
    }
  });
  document.addEventListener("visibilitychange", poll);

  $("host").textContent = $("address").textContent = host;
  const match = window.location.hash.match(/(?:^#|&)t=([a-fA-F0-9]{16,128})/);
  if (match) {
    token = match[1];
    history.replaceState(null, "", window.location.pathname + window.location.search);
  } else {
    try { token = sessionStorage.getItem(storageKey); } catch {}
  }
  auth(token ? undefined : "");
  if (token) poll();
})();
