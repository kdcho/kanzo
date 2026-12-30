"use strict";

// The board runs on browsers back to Safari 13.1, Chrome 80 and Firefox 78. These
// two are newer than that, and are all it needs on top.
if (!Element.prototype.replaceChildren) {
  Element.prototype.replaceChildren = function (...nodes) {
    this.textContent = "";
    this.append(...nodes);
  };
}
if (!HTMLFormElement.prototype.requestSubmit) {
  HTMLFormElement.prototype.requestSubmit = function () {
    if (this.reportValidity()) this.dispatchEvent(new Event("submit", { cancelable: true }));
  };
}

const $ = (sel, root = document) => root.querySelector(sel);
const STATUS_COLORS = ["#8a8a83", "#3b82f6", "#e8a317", "#2f9e44", "#ae3ec9", "#e8590c"];

const state = {
  project: "all",
  // Which board is on screen: this computer's, or the shared one it joined ("shared").
  on: "local",
  // The shared board's address while this computer has joined one.
  joined: null,
  // The projects of the board not on screen, for the sidebar of a joined board.
  other: null,
  sharedDown: false,
  board: null,
  changes: null,
  task: null,
  chatId: null,
  dragging: null,
  dropped: false,
  layout: "",
  allDone: false,
  menu: null,
  net: null,
  guests: null,
  selected: new Set(),
  sweeping: false,
};

// A joined board's page reaches the shared board under remote/. Every URL is relative to the
// page, so the board also works under a path, like /kanzo/ behind a proxy.
const base = (board = state.on) => board === "shared" ? "./remote" : ".";

// Slugs are lowercase letters, digits and -, so this never matches a project.
const PROJECT_PICK_MENU = "$task-project";

async function api(method, path, body, board) {
  const image = body instanceof Blob;
  const res = await fetch(base(board) + "/api" + path, {
    method,
    headers: body ? { "Content-Type": image ? body.type : "application/json" } : {},
    body: image || !body ? body : JSON.stringify(body),
  });
  noticeVersion(res.headers.get("x-kanzo-version"));
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw Object.assign(new Error(data.error || res.statusText), { data });
  return data;
}

// An update restarts the board under the page, which then reloads to match it. Not while
// someone types, though: the next reply tries again.
let pageVersion = null;

function noticeVersion(version) {
  if (!version) return;
  if (pageVersion === null) pageVersion = version;
  if (version !== pageVersion && !document.activeElement?.matches("input, textarea, select")) location.reload();
}

function plural(n, word) {
  // In zh-CN the noun's translation carries its measure word: 个任务, 条评论, 台电脑.
  const w = DICT?.[word] ?? `${word}${n === 1 ? "" : "s"}`;
  return `${n} ${w}`;
}

// Storage can be off, as in private windows.
function localStorageGet(k) {
  try { return localStorage.getItem(k); } catch { return null; }
}

function localStorageSet(k, v) {
  try { localStorage.setItem(k, v); } catch {}
}

const systemTheme = matchMedia("(prefers-color-scheme: dark)");
let themePreference = readThemePreference();

function readThemePreference() {
  const saved = localStorageGet("kanzo.theme");
  return saved === "light" || saved === "dark" || saved === "gray" ? saved : "system";
}

function applyTheme() {
  const gray = themePreference === "gray";
  const dark = themePreference === "dark" || (themePreference === "system" && systemTheme.matches);
  document.documentElement.dataset.theme = gray ? "gray" : dark ? "dark" : "light";
  $('meta[name="theme-color"]').content = gray ? "#232323" : dark ? "#000000" : "#f9f9f9";
  $("#settings-theme").value = themePreference;
}

function onSystemThemeChange() {
  if (themePreference === "system") applyTheme();
}

// Safari 13.1 only supports the older MediaQueryList API.
if (systemTheme.addEventListener) systemTheme.addEventListener("change", onSystemThemeChange);
else systemTheme.addListener(onSystemThemeChange);
window.addEventListener("storage", (e) => {
  if (e.key === "kanzo.theme" || e.key === null) {
    themePreference = readThemePreference();
    applyTheme();
  }
});
$("#settings-theme").addEventListener("change", (e) => {
  themePreference = e.target.value;
  localStorageSet("kanzo.theme", themePreference);
  applyTheme();
});
applyTheme();

// The board's language: a saved choice wins, else the browser's. English is the
// source strings, so it runs with no dictionary at all.
const LANG = (() => {
  const saved = localStorageGet("kanzo.lang");
  if (saved === "zh-cn" || saved === "en") return saved;
  return (navigator.language || "").toLowerCase().startsWith("zh") ? "zh-cn" : "en";
})();

let DICT = null;

// Looks a string up in the dictionary; {0}, {1}… fill in the pieces that move
// around in another language. Without a dictionary every string is itself.
function tr(s, ...args) {
  const out = LANG === "en" || !DICT ? s : (DICT[s] ?? s);
  return out.replace(/\{(\d+)\}/g, (_, i) => args[i] ?? "");
}

function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v == null || v === false) continue;
    if (k.startsWith("on")) node.addEventListener(k.slice(2), v);
    else if (k === "class") node.className = v;
    else node.setAttribute(k, v === true ? "" : v);
  }
  node.append(...children.flat().filter((c) => c != null && c !== false));
  return node;
}

// From Lucide, ISC licence.
const ICONS = {
  newProject: '<path d="M12 3H5a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-7"/><path d="M18.4 2.6a2.1 2.1 0 0 1 3 3L12 15l-4 1 1-4Z"/>',
  board: '<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M8 7v7M12 7v4M16 7v9"/>',
  arrow: '<path d="M5 12h14m-6-6 6 6-6 6"/>',
  terminal: '<path d="m5 17 5-5-5-5M13 18h7"/>',
  laptop: '<path d="M20 16V7a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v9m16 0H4m16 0 1.28 2.55a1 1 0 0 1-.9 1.45H3.62a1 1 0 0 1-.9-1.45L4 16"/>',
  folder: '<path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/>',
  search: '<circle cx="11" cy="11" r="7"/><path d="m20 20-3.5-3.5"/>',
  close: '<path d="M18 6 6 18M6 6l12 12"/>',
  more: '<circle cx="5" cy="12" r="1"/><circle cx="12" cy="12" r="1"/><circle cx="19" cy="12" r="1"/>',
  plus: '<path d="M5 12h14M12 5v14"/>',
  list: '<path d="M4 6h16M4 12h16M4 18h16"/>',
  code: '<path d="m8 7-5 5 5 5"/><path d="m16 7 5 5-5 5"/>',
  reply: '<path d="M9 14 4 9l5-5"/><path d="M4 9h10a6 6 0 0 1 6 6v5"/>',
  trash: '<path d="M3 6h18M8 6V4h8v2M19 6l-1 14H6L5 6M10 11v6M14 11v6"/>',
  check: '<path d="M20 6 9 17l-5-5"/>',
  copy: '<rect width="14" height="14" x="8" y="8" rx="2"/><path d="M4 16a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2"/>',
  human: '<circle cx="12" cy="8" r="4"/><path d="M5 21v-1a6 6 0 0 1 6-6h2a6 6 0 0 1 6 6v1"/>',
  flag: '<path d="M4 15s1-1 4-1 5 2 8 2 4-1 4-1V3s-1 1-4 1-5-2-8-2-4 1-4 1zM4 22v-7"/>',
  url: '<path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71"/><path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71"/>',
  github: '<path d="M15 22v-4a4.8 4.8 0 0 0-1-3.5c3 0 6-2 6-5.5.1-1.3-.3-2.5-1-3.5.3-1.2.3-2.4 0-3.5 0 0-1 0-3 1.5a12 12 0 0 0-8 0C6 2 5 2 5 2c-.3 1.2-.3 2.4 0 3.5A5.4 5.4 0 0 0 4 9c0 3.5 3 5.5 6 5.5-.4.5-.7 1-.8 1.7-.2.6-.3 1.2-.2 1.8v4"/><path d="M9 18c-4.5 2-5-2-7-2"/>',
  gitBranch: '<path d="M6 3v12"/><circle cx="18" cy="6" r="3"/><circle cx="6" cy="18" r="3"/><path d="M18 9a9 9 0 0 1-9 9"/>',
  sync: '<path d="M12 13v8"/><path d="M4 14.9A7 7 0 1 1 15.7 8h1.8a4.5 4.5 0 0 1 2.5 8.2"/><path d="m8 17 4-4 4 4"/>',
  collapse: '<path d="m13 17 5-5-5-5M6 17l5-5-5-5"/>',
  expand: '<path d="m11 17-5-5 5-5M18 17l-5-5 5-5"/>',
  rename: '<path d="M12 20h9"/><path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4Z"/>',
  update: '<circle cx="12" cy="12" r="9"/><path d="M12 7v9M8 12l4 4 4-4"/>',
  settings: '<path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z"/><circle cx="12" cy="12" r="3"/>',
  send: '<path d="M12 19V5M5 12l7-7 7 7"/>',
  info: '<circle cx="12" cy="12" r="9"/><path d="M12 16v-4M12 8h.01"/>',
  sidebar: '<rect x="3" y="4" width="18" height="16" rx="4"/><path d="M9 4v16"/>',
  waits: '<path d="M6 3h12M6 21h12M7 3v4l5 5 5-5V3M7 21v-4l5-5 5 5v4"/>',
  news: '<path d="M12 3l2.6 5.6 6.1.7-4.5 4.2 1.2 6-5.4-3-5.4 3 1.2-6-4.5-4.2 6.1-.7z"/>',
  comment: '<path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/>',
  archive: '<rect width="20" height="5" x="2" y="3" rx="1"/><path d="M4 8v11a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8"/><path d="M10 12h4"/>',
  restore: '<rect width="20" height="5" x="2" y="3" rx="1"/><path d="M4 8v11a2 2 0 0 0 2 2h2"/><path d="M20 8v11a2 2 0 0 1-2 2h-2"/><path d="m9 15 3-3 3 3"/><path d="M12 12v9"/>',
  share: '<circle cx="18" cy="5" r="3"/><circle cx="6" cy="12" r="3"/><circle cx="18" cy="19" r="3"/><path d="m8.6 13.5 6.8 4M15.4 6.5l-6.8 4"/>',
  arrowLeft: '<path d="M19 12H5m6 6-6-6 6-6"/>',
  image: '<rect width="18" height="18" x="3" y="3" rx="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3.1-3.1a2 2 0 0 0-2.8 0L6 21"/>',
  chevronDown: '<path d="m6 9 6 6 6-6"/>',
};

function icon(name, color) {
  const span = el("span", { class: "icon", style: color ? `color:${color}` : null });
  span.innerHTML = `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${ICONS[name]}</svg>`;
  return span;
}

document.querySelectorAll("[data-icon]").forEach((n) => n.replaceWith(icon(n.dataset.icon)));

let toastTimer;
// The clipboard API needs a secure page; a board opened from another device over plain
// HTTP falls back.
async function copyKey(text) {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    const area = el("textarea", { style: "position:fixed;opacity:0" });
    area.value = text;
    document.body.append(area);
    area.select();
    document.execCommand("copy");
    area.remove();
  }
  toast(tr("Copied {0}", text));
}

function toast(message) {
  document.querySelector(".toast")?.remove();
  const t = el("div", { class: "toast" }, message);
  document.body.append(t);
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => t.remove(), 3500);
}

// The names match PROJECT_COLORS in store.rs.
const PROJECT_COLORS = {
  gray: "#8e8e93", red: "#ef4444", orange: "#f97316", yellow: "#eab308", green: "#22c55e",
  teal: "#14b8a6", blue: "#3b82f6", purple: "#a855f7", pink: "#ec4899",
};

function projectColorName(slug, board = state.on) {
  const picked = projectsOf(board).find((p) => p.slug === slug)?.color;
  if (PROJECT_COLORS[picked]) return picked;
  const names = Object.keys(PROJECT_COLORS).filter((n) => n !== "gray");
  let h = 0;
  for (const c of slug) h = (h * 31 + c.charCodeAt(0)) % 997;
  return names[h % names.length];
}

function projectColor(slug, board) {
  return PROJECT_COLORS[projectColorName(slug, board)];
}

function projectsOf(board) {
  return (board === state.on ? state.board?.projects : state.other?.projects) || [];
}

// The rule of Project::out_of_sight in store.rs: archived, with no open task.
function outOfSight(p) {
  return p.archived_at && !p.open;
}

function statusStep(status) {
  const { statuses } = state.board;
  const i = statuses.indexOf(status);
  return i < 0 ? 0 : i - statuses.indexOf("todo");
}

function statusColor(status) {
  // Closed is grey like a column not started, not the next colour after done.
  const i = state.board && status !== "closed" ? statusStep(status) : 0;
  return STATUS_COLORS[Math.max(i, 0) % STATUS_COLORS.length];
}

function statusIcon(status) {
  const step = statusStep(status), steps = statusStep("done");
  const f = Math.max(step, 0) / steps;
  const color = statusColor(status);
  const dash = step < 0 ? ' stroke-dasharray="2.36 2.36"' : "";
  let inside = "";
  if (f >= 1) {
    inside = `<circle cx="7" cy="7" r="6" fill="${color}"/>` +
      `<path d="${status === "closed" ? "m4.8 4.8 4.4 4.4m0-4.4-4.4 4.4" : "m4.4 7.2 1.8 1.8 3.4-3.6"}" fill="none" stroke="var(--bg)" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>`;
  } else if (f > 0) {
    const r = 3.4, a = f * 2 * Math.PI;
    const x = (7 + r * Math.sin(a)).toFixed(2), y = (7 - r * Math.cos(a)).toFixed(2);
    inside = `<path d="M7 7L7 ${7 - r}A${r} ${r} 0 ${f > 0.5 ? 1 : 0} 1 ${x} ${y}Z" fill="${color}"/>`;
  }
  const span = el("span", { class: "status-icon" });
  span.innerHTML = `<svg viewBox="0 0 14 14" aria-hidden="true"><circle cx="7" cy="7" r="6" fill="none" stroke="${color}" stroke-width="1.5"${dash}/>${inside}</svg>`;
  return span;
}

const key = (t) => `${t.project}#${t.id}`;

function parseTime(ts) {
  return new Date(ts.replace(" ", "T"));
}

function ago(ts) {
  const s = (Date.now() - parseTime(ts)) / 1000;
  if (s < 60) return tr("just now");
  if (s < 3600) return tr("{0}m ago", Math.floor(s / 60));
  if (s < 86400) return tr("{0}h ago", Math.floor(s / 3600));
  if (s < 86400 * 7) return tr("{0}d ago", Math.floor(s / 86400));
  return parseTime(ts).toLocaleDateString();
}

function timeEl(ts) {
  return el("time", { datetime: ts, title: parseTime(ts).toLocaleString() }, ago(ts));
}

function escapeHtml(s) {
  return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

// Code spans, links and bare URLs are swapped for placeholders as soon as they are
// rendered, so later rules never see, or rewrite, the HTML they produced. The input
// is already HTML-escaped, so it holds no tags or raw quotes of its own.
function inline(s) {
  const saved = [];
  const keep = (html) => `\u0000${saved.push(html) - 1}\u0000`;
  const link = (url, text) => keep(`<a href="${url}" target="_blank" rel="noopener">${text}</a>`);
  s = s
    .replace(/\u0000/g, "")
    .replace(/`([^`]+)`/g, (_, code) => keep(`<code>${code}</code>`))
    .replace(/\[([^\]]+)\]\(((?:https?:\/\/|mailto:|file:\/\/\/)[^\s)\u0000]+)\)/g, (_, text, url) => link(url, emphasis(text)))
    .replace(/(^|[\s(]|<br>)(https?:\/\/[^\s)<\u0000]*[^\s)<\u0000.,;:!?])/g, (_, before, url) => before + link(url, url));
  const restore = (html) => html.replace(/\u0000(\d+)\u0000/g, (_, i) => restore(saved[i]));
  return restore(emphasis(s));
}

function emphasis(s) {
  return s
    .replace(/\*\*(.+?)\*\*/g, "<strong>$1</strong>")
    .replace(/(^|[^\w*])\*(?!\s)(.+?)\*(?!\w)/g, "$1<em>$2</em>")
    .replace(/(^|[^\w])_(?!\s)(.+?)_(?!\w)/g, "$1<em>$2</em>")
    .replace(/~~(.+?)~~/g, "<del>$1</del>");
}

// The cells of a table row, with its outer pipes dropped. An escaped \| stays in its cell.
function tableCells(line) {
  const row = line.trim().replace(/\\\|/g, "\u0001").replace(/^\|/, "").replace(/\|$/, "");
  return row.split("|").map((c) => c.trim().replace(/\u0001/g, "|"));
}

const TABLE_DELIMITER = /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$/;

function markdown(src) {
  const lines = escapeHtml(src.replace(/\r\n?/g, "\n")).split("\n");
  const out = [];
  let para = [];
  let list = null;
  const flushPara = () => { if (para.length) out.push(`<p>${inline(para.join("<br>"))}</p>`); para = []; };
  const flushList = () => {
    if (!list) return;
    out.push(`<${list.type}>${list.items.join("")}</${list.type}>`);
    list = null;
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    let m;
    if ((m = line.match(/^\s*```/))) {
      flushPara(); flushList();
      const code = [];
      while (++i < lines.length && !/^\s*```/.test(lines[i])) code.push(lines[i]);
      out.push(`<pre><code>${code.join("\n")}</code></pre>`);
    } else if ((m = line.match(/^(#{1,6})\s+(.*)$/))) {
      flushPara(); flushList();
      const n = Math.min(m[1].length, 4);
      out.push(`<h${n}>${inline(m[2])}</h${n}>`);
    } else if (line.includes("|") && TABLE_DELIMITER.test(lines[i + 1] || "")
               && tableCells(line).length === tableCells(lines[i + 1]).length) {
      // A table may follow a line of text directly, as on GitHub. Its body runs to the
      // first line with no pipe; short rows get empty cells and long ones are cut.
      flushPara(); flushList();
      const align = tableCells(lines[++i]).map((d) =>
        d.startsWith(":") ? (d.endsWith(":") ? "center" : "left") : d.endsWith(":") ? "right" : "");
      const row = (tag, cells) => "<tr>" + align.map((a, j) =>
        `<${tag}${a ? ` style="text-align:${a}"` : ""}>${inline(cells[j] || "")}</${tag}>`).join("") + "</tr>";
      const body = [];
      while (i + 1 < lines.length && lines[i + 1].includes("|")) body.push(row("td", tableCells(lines[++i])));
      out.push(`<div class="table"><table><thead>${row("th", tableCells(line))}</thead>`
        + (body.length ? `<tbody>${body.join("")}</tbody>` : "") + "</table></div>");
    } else if ((m = line.match(/^\s*(?:[-*+]|(\d+)[.)])\s+(.*)$/))) {
      flushPara();
      const type = m[1] ? "ol" : "ul";
      if (list && list.type !== type) flushList();
      list = list || { type, items: [] };
      const check = m[2].match(/^\[( |x|X)\]\s+(.*)$/);
      list.items.push(check
        ? `<li class="check"><input type="checkbox" disabled ${check[1] === " " ? "" : "checked"}> ${inline(check[2])}</li>`
        : `<li>${inline(m[2])}</li>`);
    } else if ((m = line.match(/^&gt;\s?(.*)$/))) {
      flushPara(); flushList();
      const quote = [m[1]];
      while (i + 1 < lines.length && (m = lines[i + 1].match(/^&gt;\s?(.*)$/))) { quote.push(m[1]); i++; }
      out.push(`<blockquote>${inline(quote.join("<br>"))}</blockquote>`);
    } else if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) {
      flushPara(); flushList();
      out.push("<hr>");
    } else if (line.trim() === "") {
      flushPara(); flushList();
    } else if (list && /^\s{2,}\S/.test(line)) {
      list.items[list.items.length - 1] = list.items[list.items.length - 1].replace(/<\/li>$/, ` ${inline(line.trim())}</li>`);
    } else {
      flushList();
      para.push(line);
    }
  }
  flushPara(); flushList();
  return out.join("");
}

// Loads can overlap (a poll, a drop, an edit); only the newest one may render,
// so a slow older reply never undoes what is on screen.
let boardRequest = 0;

async function loadBoard() {
  const request = ++boardRequest;
  try {
    const done = state.allDone ? "&done=all" : "";
    const q = filterQuery();
    const board = await api("GET", "/board?project=" + encodeURIComponent(state.project) + done
                            + (q ? "&q=" + encodeURIComponent(q) : ""));
    if (request !== boardRequest) return;
    state.board = board;
    document.documentElement.dataset.hide = (board.hidden_properties || []).join(" ");
    state.changes = board.changes;
    $("#offline").hidden = true;
    render();
    paintRuns();
    syncChatTitlesFromBoard();
    if (state.chatId) loadChatTask();
    offerNotifications();
  } catch (e) {
    if (request !== boardRequest) return;
    if (state.project !== "all" && /no project/.test(e.message)) {
      setProject("all");
    } else {
      toast(e.message);
    }
  }
}

// The shared board's projects start with @, as its slugs can be this computer's too.
function updateHash() {
  const prefix = "#" + (state.on === "shared" ? "@" : "") + state.project;
  const hash = state.chatId
    ? prefix + "/chat/" + state.chatId + (state.task ? "/" + state.task : "")
    : prefix + (state.task ? "/" + state.task : "");
  if (location.hash !== hash) history.replaceState(null, "", hash);
}

function readHash() {
  let hash = location.hash.slice(1);
  try { hash = decodeURIComponent(hash); } catch {}
  const shared = hash.startsWith("@");
  const parts = hash.slice(shared ? 1 : 0).split("/");
  const slug = parts[0] || null;
  if (parts[1] === "chat" && parts[2]) {
    return { slug, chatId: parts[2], task: Number(parts[3]) || null, board: shared ? "shared" : "local" };
  }
  return { slug, chatId: null, task: Number(parts[1]) || null, board: shared ? "shared" : "local" };
}

function setProject(slug, board = state.on, keepChat = false) {
  if (board === "shared" && !state.joined) board = "local";
  if (!keepChat && state.chatId) {
    state.chatId = null;
    activeChatDetail = null;
  }
  if (board !== state.on) {
    if (state.task) closeTask();
    // A project's menu acts on the board on screen, so it can't outlive it.
    if ($(".nav .menu-open")) closeMenu();
    // The board on screen becomes the other one in the sidebar, until each reloads.
    state.other = state.board && { projects: state.board.projects, changes: state.changes };
    state.on = board;
    state.changes = null;
    state.board = state.board && { ...state.board, projects: [], tasks: [] };
  }
  state.project = slug;
  localStorageSet("kanzo.project", (board === "shared" ? "@" : "") + slug);
  updateHash();
  state.layout = "";
  syncMainVisibility();
  loadBoard();
  loadOther();
  loadChatsList();
}

// The other board's projects, for the sidebar. Only a joined board has one.
let otherRequest = 0;

async function loadOther() {
  const request = ++otherRequest;
  if (!state.joined) {
    state.other = null;
    if (state.board) renderNav();
    return;
  }
  const board = state.on === "shared" ? "local" : "shared";
  let other;
  try { other = await api("GET", "/projects", null, board); } catch { other = { projects: [], changes: null }; }
  if (request !== otherRequest) return;
  state.other = other;
  if (state.board) renderNav();
}

function syncMainVisibility() {
  const inChat = Boolean(state.chatId);
  const head = $("main > header");
  if (head) head.hidden = inChat;
  $("#chat-view").hidden = !inChat;
  if (inChat) {
    $("#columns").hidden = true;
    $("#list").hidden = true;
  }
}

function render() {
  syncMainVisibility();
  renderNav();
  if (!state.chatId) {
    renderHeader();
    renderColumns();
  } else {
    renderColumns();
    $("#columns").hidden = true;
    $("#list").hidden = true;
  }
}

function isProjectChatsFolded(board, slug) {
  return localStorageGet(`kanzo.foldChats.${board}.${slug}`) === "1";
}

function toggleProjectChatsFold(board, slug) {
  const next = !isProjectChatsFolded(board, slug);
  localStorageSet(`kanzo.foldChats.${board}.${slug}`, next ? "1" : "0");
  renderNav();
}

function renderNav() {
  // Redrawing would take the field away from someone renaming a project.
  if (renaming && document.contains(renaming.input)) return;
  if (renamingChat && document.contains(renamingChat.input)) return;
  // Nor while dragging a project: it would cancel the drag.
  if (movingProject) return;
  const agentBoard = state.joined ? "shared" : "local";
  const link = (board, slug, name, count, glyph) =>
    el("a", { href: "#" + (board === "shared" ? "@" : "") + slug, title: name, draggable: "false",
              class: !state.chatId && state.on === board && state.project === slug ? "active" : null,
              onclick: (e) => { e.preventDefault(); setProject(slug, board, false); } },
      glyph,
      el("span", { class: "name" }, name),
      el("span", { class: "count" }, String(count)));

  const chatRowsFor = (board, slug) => {
    if (board !== agentBoard || !agents.length) return [];
    return sidebarChats.filter((c) => !c.archived && c.project === slug && c.shared === (board === "shared"));
  };

  const renderChatRow = (board, c) => {
    if (renamingChat && renamingChat.id === c.id) {
      return el("div", { class: "item renaming" }, renamingChat.input);
    }
    const asks = c.run?.questions?.length > 0;
    const running = c.run?.state === "running";
    const failed = c.run?.state === "failed";
    const indicator = asks
      ? el("span", { class: "pulse", style: "background:#f5a524", title: tr("{0} asks you", AGENT_NAMES[c.agent]) })
      : running ? el("span", { class: "pulse", style: "background:#2f9e44;animation:pulse 1.4s infinite", title: c.run.doing || tr("Working") })
      : failed ? el("span", { class: "pulse", style: "background:var(--danger)", title: c.run.error || tr("Stopped") })
      : el("span", { class: "agent-dot by-" + c.agent, title: AGENT_NAMES[c.agent] }, (AGENT_NAMES[c.agent] || "A")[0]);
    const num = c.task_key ? "#" + c.task_key.split("#")[1] : null;
    const href = "#" + (board === "shared" ? "@" : "") + c.project + "/chat/" + c.id;
    return el("div", { class: "chat-item" + (state.chatId === c.id ? " active" : "") + (state.menu === "$chat:" + c.id ? " menu-open" : "") },
      el("a", { href, title: c.title + (num ? ` (${c.task_key})` : ""), onclick: (e) => { e.preventDefault(); openChatView(c.id, board, c.project); } },
        indicator,
        el("span", { class: "chat-title" }, c.title),
        num ? el("span", { class: "chat-key mono" }, num) : null),
      el("button", { type: "button", class: "chat-more", title: tr("Chat options"), "aria-label": tr("Chat options"),
                     onclick: (e) => { e.stopPropagation(); toggleChatMenu(c, e.currentTarget, board); } }, icon("more")));
  };

  // The board on screen's projects can be changed from here; the other's once it is on screen.
  // One in the Archived group keeps its menu, for Restore, but is not dragged: the group has no order.
  const item = (board, archived) => (p) => {
    if (renaming && renaming.slug === p.slug && board === state.on) {
      return el("div", { class: "item renaming" }, icon("folder", projectColor(p.slug, board)), renaming.input);
    }
    const pChats = archived ? [] : chatRowsFor(board, p.slug);
    const hasFold = pChats.length > 0;
    const folded = hasFold && isProjectChatsFolded(board, p.slug);
    const canStartChat = !archived && board === agentBoard && agents.length > 0;
    const foldBtn = hasFold
      ? el("button", { type: "button", class: "fold-chats" + (folded ? " folded" : ""),
                       title: folded ? tr("Show chats") : tr("Hide chats"),
                       onclick: (e) => { e.stopPropagation(); toggleProjectChatsFold(board, p.slug); } }, icon("chevronDown"))
      : null;
    const newChatBtn = canStartChat
      ? el("button", { type: "button", class: "new-chat", title: tr("New chat in {0}", p.name), "aria-label": tr("New chat in {0}", p.name),
                       onclick: (e) => { e.stopPropagation(); startProjectChat(p.slug, board); } }, icon("plus"))
      : null;
    const row = board !== state.on
      ? el("div", { class: "item" + (hasFold ? " has-fold" : "") }, foldBtn, link(board, p.slug, p.name, p.open, icon("folder", projectColor(p.slug, board))), newChatBtn)
      : el("div", { class: "item" + (hasFold ? " has-fold" : "") + (state.menu === p.slug ? " menu-open" : ""), draggable: !archived && "true", "data-slug": !archived && p.slug },
          foldBtn,
          link(board, p.slug, p.name, p.open, icon("folder", projectColor(p.slug, board))),
          newChatBtn,
          el("button", { class: "more", title: tr("More"), "aria-label": tr("More for {0}", p.name), "aria-haspopup": "menu",
                         onclick: (e) => toggleProjectMenu(p, e.currentTarget) }, icon("more")));
    if (!hasFold) return row;
    return el("div", { class: "project-group" },
      row,
      el("div", { class: "project-chats", hidden: folded }, ...pChats.map((c) => renderChatRow(board, c))));
  };
  const all = (board, projects) => link(board, "all", tr("All projects"), projects.reduce((n, p) => n + p.open, 0), icon("board"));
  // An Archived group is closed on each page load; a redraw keeps it as the user left it.
  const opened = new Set([...$("#nav").querySelectorAll("details.archived[open]")].map((d) => d.dataset.board));
  // A board's projects, then its Archived group if some are out of sight.
  const list = (board, projects) => {
    const archived = projects.filter(outOfSight);
    return [
      ...projects.filter((p) => !outOfSight(p)).flatMap(item(board)),
      ...(archived.length ? [el("details", { class: "archived", "data-board": board, open: opened.has(board) },
        el("summary", { title: tr("Archived") }, el("span", { class: "name" }, tr("Archived"))), ...archived.map(item(board, true)))] : []),
    ];
  };
  if (!state.joined) {
    const { projects } = state.board;
    $("#nav").replaceChildren(
      all("local", projects),
      ...(projects.some((p) => !outOfSight(p)) ? [el("div", { class: "label" }, tr("Projects"))] : []),
      ...list("local", projects),
    );
    return;
  }
  const local = projectsOf("local"), shared = projectsOf("shared");
  const host = state.joined.replace(/:4242$/, "");
  $("#nav").replaceChildren(
    el("div", { class: "label board-label", title: tr("This computer") }, icon("laptop"), el("span", { class: "board-name" }, tr("This computer"))),
    all("local", local),
    ...list("local", local),
    el("div", { class: "board-sep" }),
    el("div", { class: "label board-label", title: tr("Shared by {0}", host) }, icon("share"),
      el("span", { class: "board-name" }, tr("Shared · {0}", host)),
      state.sharedDown ? el("span", { class: "down" }, tr("unreachable")) : null),
    all("shared", shared),
    ...list("shared", shared),
  );
}

// `state.menu` holds the slug, so the row keeps its highlight while polling redraws the sidebar.
function toggleProjectMenu(p, button) {
  if (!toggleMenu(p.slug)) return;
  button.closest(".item").classList.add("menu-open");
  const swatches = el("div", { class: "swatches", role: "group", "aria-label": tr("Color") });
  const drawSwatches = () => swatches.replaceChildren(...Object.entries(PROJECT_COLORS).map(([name, hex]) => {
    const current = projectColorName(p.slug) === name;
    return el("button", { class: "swatch", style: `background:${hex}`, title: tr(name), "aria-label": tr(name),
                          "aria-pressed": String(current), onclick: () => pickColor(p.slug, name).then(drawSwatches) },
      current ? icon("check") : null);
  }));
  drawSwatches();
  const repos = el("div", { class: "repos" });
  const drawRepos = (list, focus) => {
    const input = el("input", { class: "field", placeholder: tr("Link a repo: owner/repo or its URL"), "aria-label": tr("Link a repo"),
                                autocomplete: "off", spellcheck: "false" });
    input.addEventListener("keydown", async (e) => {
      if (e.key !== "Enter" || !input.value.trim()) return;
      const q = await changeRepo(p.slug, "POST", input.value);
      if (q) drawRepos(q.repos, true);
    });
    repos.replaceChildren(...list.map((r) => el("div", { class: "repo" }, el("span", { class: "name" }, r),
      el("button", { class: "unlink", title: tr("Unlink {0}", r), "aria-label": tr("Unlink {0}", r),
                     onclick: async () => { const q = await changeRepo(p.slug, "DELETE", r); if (q) drawRepos(q.repos); } },
        icon("close")))), input);
    if (focus) input.focus();
  };
  drawRepos(p.repos);
  const rename = el("button", { onclick: () => startRename(p) }, icon("rename"), tr("Rename"));
  // Archive only a project with no open task; Restore any archived project. A board without
  // archiving, like a shared one on an older Kanzo, sends no archived_at.
  const archived = Boolean(p.archived_at);
  const archive = "archived_at" in p && (archived || !p.open) && el("button", { onclick: () => { closeMenu(); setArchived(p.slug, !archived); } },
    icon(archived ? "restore" : "archive"), archived ? tr("Restore") : tr("Archive"));
  const remove = el("button", { class: "danger", onclick: () => { closeMenu(); deleteProject(p); } },
    icon("trash"), tr("Delete project"));
  const workfolder = agents.length
    ? el("button", { onclick: () => { closeMenu(); chooseRepo(p.slug); } },
        icon("folder"), folders[p.slug] ? tr("Workfolder: {0}", folderName(folders[p.slug])) : tr("Choose workfolder…"))
    : null;
  const newChat = agents.length && state.on === (state.joined ? "shared" : "local")
    ? el("button", { onclick: () => { closeMenu(); startProjectChat(p.slug, state.on); } }, icon("comment"), tr("New chat"))
    : null;
  const menu = el("div", { class: "menu", role: "menu", tabindex: "-1" },
    el("div", { class: "label" }, tr("Color")), swatches, el("div", { class: "label" }, tr("Repos")), repos,
    el("div", { class: "sep" }), newChat, workfolder, rename, archive, remove);
  document.body.append(menu);
  const r = button.getBoundingClientRect();
  const below = r.bottom + 4 + menu.offsetHeight <= innerHeight;
  menu.style.top = `${below ? r.bottom + 4 : r.top - 4 - menu.offsetHeight}px`;
  menu.style.left = `${Math.max(8, Math.min(r.left, innerWidth - menu.offsetWidth - 8))}px`;
  // Focus the menu itself, so Tab reaches its buttons without one looking selected.
  menu.focus();
}

let renaming = null;
let movingProject = null;
const projectLine = el("div", { class: "drop-line" });
// Past the last project, the line goes right under it: an Archived group or the other board comes next.
const projectAfter = (y) => {
  const items = [...$("#nav").querySelectorAll("[data-slug]")];
  return items.find((i) => { const r = i.getBoundingClientRect(); return y < r.top + r.height / 2; })
    || items[items.length - 1]?.nextSibling || null;
};

$("#nav").addEventListener("dragstart", (e) => {
  // Or it's text dragged out of the field renaming a project.
  movingProject = e.target.dataset?.slug;
  if (!movingProject) return;
  e.dataTransfer.effectAllowed = "move";
  e.dataTransfer.setData("text/plain", movingProject);
});
$("#nav").addEventListener("dragover", (e) => {
  if (!movingProject) return;
  e.preventDefault();
  $("#nav").insertBefore(projectLine, projectAfter(e.clientY));
});
$("#nav").addEventListener("dragleave", (e) => { if (!$("#nav").contains(e.relatedTarget)) projectLine.remove(); });
$("#nav").addEventListener("drop", async (e) => {
  if (!movingProject) return;
  e.preventDefault();
  const before = projectAfter(e.clientY)?.dataset.slug || null;
  try { await api("POST", `/projects/${encodeURIComponent(movingProject)}/move`, { before }); } catch (err) { toast(err.message); }
  loadBoard();
});
$("#nav").addEventListener("dragend", () => {
  movingProject = null;
  projectLine.remove();
  renderNav();
});

function startRename(p) {
  closeMenu();
  const input = el("input", { class: "field", "aria-label": tr("Rename {0}", p.name), spellcheck: "false", autocomplete: "off" });
  input.value = p.name;
  renaming = { slug: p.slug, input };
  let finished = false;
  const finish = async (save) => {
    if (finished) return;
    finished = true;
    const name = input.value.trim();
    renaming = null;
    if (save && name && name !== p.name) {
      try { await api("PATCH", `/projects/${encodeURIComponent(p.slug)}`, { name }); } catch (err) { toast(err.message); }
    }
    loadBoard();
  };
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") { e.preventDefault(); finish(true); }
    else if (e.key === "Escape") { e.stopPropagation(); finish(false); }
  });
  input.addEventListener("blur", () => finish(true));
  renderNav();
  input.focus();
  input.select();
}

async function changeRepo(slug, method, repo) {
  try {
    const p = await api(method, `/projects/${encodeURIComponent(slug)}/repos`, { repo });
    loadBoard();
    return p;
  } catch (err) { toast(err.message); return null; }
}

async function pickColor(slug, color) {
  try {
    await api("PATCH", `/projects/${encodeURIComponent(slug)}`, { color });
    await loadBoard();
  } catch (err) { toast(err.message); }
}

// The selected project stays selected when it goes into the Archived group.
async function setArchived(slug, archived) {
  try {
    await api("PATCH", `/projects/${encodeURIComponent(slug)}`, { archived });
    await loadBoard();
  } catch (err) { toast(err.message); }
}

function toggleMenu(name) {
  const wasOpen = state.menu === name;
  closeMenu();
  if (wasOpen) return false;
  state.menu = name;
  return true;
}

function closeMenu() {
  const pick = $("#p-project .project-pick");
  if (pick) pick.setAttribute("aria-expanded", "false");
  if (!state.menu) return;
  const picking = state.menu === PROJECT_PICK_MENU;
  state.menu = null;
  document.querySelector(".menu")?.remove();
  document.querySelectorAll(".nav .menu-open").forEach((i) => i.classList.remove("menu-open"));
  $("#settings").classList.remove("open");
  $("#network-menu").hidden = true;
  $("#network").classList.remove("open");
  // Polling leaves the button alone while its menu is open; the task may have moved meanwhile.
  if (picking && panelTask) renderProjectPick(panelTask);
}

// A click on a menu's own button is left to toggle it.
document.addEventListener("mousedown", (e) => {
  if (!e.target.closest(".menu, .nav .more, .chat-more, #chat-more-btn, #settings, #network, #network-menu, .project-pick, .hand")) closeMenu();
});
document.addEventListener("mousedown", (e) => {
  if (state.task && e.button === 0 && !e.target.closest("#panel, .card, .menu, .search-dialog, #chat-ticket-btn")) closeTask();
});
window.addEventListener("resize", closeMenu);
window.addEventListener("blur", closeMenu);
$("#nav").addEventListener("scroll", closeMenu);

function currentProject() {
  return state.board.projects.find((p) => p.slug === state.project) || null;
}

function renderHeader() {
  const p = currentProject();
  const { projects, tasks } = state.board;
  const header = $("#header");
  $("#new-task").hidden = !projects.length;
  $("#human-only").hidden = !projects.length || isPropertyHidden("human");
  $("#filter-box").hidden = !projects.length;
  $("#view").hidden = !projects.length;
  $("#view").setAttribute("aria-pressed", String(isList()));
  $("#filters").replaceChildren(...(projects.length ? savedFilters() : []).map((f, i) =>
    el("span", { class: "chip" }, el("span", {}, queryNodes(f)),
      el("button", { type: "button", title: tr(`Remove "{0}"`, f), "aria-label": tr("Remove the filter {0}", f),
                     onclick: () => setFilters(savedFilters().filter((_, j) => j !== i)) }, icon("close")))));
  $("#human-only").setAttribute("aria-pressed", String(isHumanOnly()));
  if (!projects.length) { header.replaceChildren(); return; }
  const open = (n) => plural(n, "open task");
  if (!p) {
    const count = projects.reduce((n, p) => n + p.open, 0);
    header.replaceChildren(el("h1", {}, tr("All projects")),
      el("span", { class: "sub" }, tr("{0} in {1}", open(count), plural(projects.length, "project"))));
    return;
  }
  header.replaceChildren(
    el("h1", {}, p.name),
    el("span", { class: "sub" }, open(p.open)),
    // A board on an older version sends no repo_urls.
    ...p.repos.map((r, i) => {
      const url = p.repo_urls?.[i] ?? `https://github.com/${r}`, host = new URL(url).host;
      return el("a", { class: "repo-link", href: url, target: "_blank", rel: "noopener", title: tr("Open {0} on {1}", r, host) },
        icon(host === "github.com" ? "github" : "gitBranch"), r);
    }),
  );
}

async function deleteProject(p) {
  const tasks = p.total ? tr(" and its {0}, with their comments", plural(p.total, "task")) : "";
  if (!(await ask(tr("Delete project {0}{1}? This cannot be undone.", p.slug, tasks)))) return;
  try {
    await api("DELETE", `/projects/${encodeURIComponent(p.slug)}`);
    if (panelTask?.project === p.slug) { fresh = null; closeTask(); }
    if (state.project === p.slug) setProject("all"); else loadBoard();
  } catch (err) { toast(err.message); }
}

function renderColumns() {
  const { statuses, projects, tasks } = state.board;
  const columns = $("#columns");
  const inList = isList() && projects.length > 0;
  columns.hidden = inList;
  $("#list").hidden = $("#list-tools").hidden = !inList;
  if (!projects.length) {
    state.layout = "";
    columns.style.display = "flex";
    columns.replaceChildren(el("div", { class: "empty" },
      el("h1", {}, tr("Welcome to Kanzo")),
      el("p", {}, tr("Create your first project in the sidebar. Link it to a git repo and agents working in that repo will find it on their own.")),
      el("button", { class: "btn primary", onclick: showNewProject }, tr("New project"))));
    return;
  }
  columns.style.display = "";

  // Build the columns once per layout so a refresh never wipes a half-typed task.
  const layout = statuses.join(",") + "|" + state.project;
  if (state.layout !== layout) {
    state.layout = layout;
    columns.replaceChildren(...statuses.map((status) => {
      const collapsible = ["backlog", "done", "closed"].includes(status);
      const col = el("section", { class: "column", "data-status": status },
        el("h2", {},
          statusIcon(status), tr(status),
          el("span", { class: "count" }),
          // Starts a task in this column, so an idea for later goes straight to backlog. A new task is never finished.
          status === "done" || status === "closed" ? null : el("button", { class: "add", title: tr("New task"), "aria-label": tr("New task"), onclick: () => newTask(status) }, icon("plus")),
          collapsible ? el("button", { class: "collapse", onclick: (e) => { e.stopPropagation(); setCollapsed(status, !isCollapsed(status)); } }) : null),
        el("div", { class: "cards" }),
      );
      wireDrop(col, col.querySelector(".cards"), status);
      if (collapsible) col.addEventListener("click", () => { if (isCollapsed(status)) setCollapsed(status, false); });
      return col;
    }));
    showCollapsed();
    $("#bulk-status").replaceChildren(el("option", { value: "", hidden: true }, "Move to…"), ...statuses.map((s) => el("option", { value: s }, s)));
  }

  // During a drag the DOM is being moved by hand; refresh once it ends.
  if (state.dragging || state.sweeping || state.settling) return;
  const all = state.project === "all";
  const humanOnly = isHumanOnly();
  const query = filterQuery();
  $("#filter").classList.toggle("on", query.length > 0);
  // Filtered, the server's count of older done tasks says nothing about human ones.
  const filtered = humanOnly || query.length > 0;
  // Only done and closed leave older tasks out.
  const hidden = (status) => (state.allDone ? 0 : state.board[status + "_hidden"] || 0);
  const more = (older) => older
    ? [el("button", { class: "ghost more", onclick: () => { state.allDone = true; loadBoard(); } },
          filtered ? tr("Show older") : tr("Show {0} older", older))]
    : [];
  if (inList) {
    renderList(tasks.filter((t) => !humanOnly || t.human), all, more(hidden("done") + hidden("closed")));
  } else {
    for (const status of statuses) {
      const col = columns.querySelector(`[data-status="${CSS.escape(status)}"]`);
      const mine = tasks.filter((t) => t.status === status && (!humanOnly || t.human));
      const older = hidden(status);
      const count = mine.length + (filtered ? 0 : older);
      col.querySelector("h2 .count").textContent = count ? String(count) : "";
      col.querySelector(".cards").replaceChildren(...more(older), ...mine.map((t) => card(t, all)));
    }
  }
  highlight("filter", inList ? $("#list") : columns, wordsOf(query));
  for (const id of [...state.selected]) {
    if (!document.querySelector(`.card[data-id="${id}"]`)) state.selected.delete(id);
  }
  showSelection();
}

function isList() {
  return localStorageGet("kanzo.view") === "list";
}

// Only the view on screen is rendered: every refresh would otherwise build both.
$("#view").addEventListener("click", () => {
  localStorageSet("kanzo.view", isList() ? "" : "list");
  state.layout = "";
  render();
});
for (const [select, name] of [[$("#list-sort"), "kanzo.sort"], [$("#list-group"), "kanzo.group"]]) {
  select.value = localStorageGet(name) || "";
  select.addEventListener("change", () => { localStorageSet(name, select.value); renderColumns(); });
}

function renderList(tasks, all, more) {
  const { statuses, projects } = state.board;
  const by = $("#list-sort").value, group = $("#list-group").value;
  // Tasks without a priority last, as when grouped; a tie keeps board order, since sort is stable.
  const rank = (t) => t.priority ?? 4;
  const sorted = !by ? tasks : [...tasks].sort((a, b) =>
    by === "id" ? a.id - b.id : by === "title" ? a.title.localeCompare(b.title) : by === "priority" ? rank(a) - rank(b) : b[by].localeCompare(a[by]));
  const firstGroups = group === "status" ? statuses : group === "project" ? projects.map((p) => p.slug) : group === "priority" ? ["P0", "P1", "P2", "P3", ""] : [];
  const groups = new Map(firstGroups.map((g) => [g, []]));
  const groupOf = (t) => group === "priority" ? priorityLabel(t) : group ? t[group] : "";
  for (const t of sorted) {
    for (const g of group === "tags" ? (t.tags.length ? t.tags : [""]) : [groupOf(t)]) {
      if (!groups.has(g)) groups.set(g, []);
      groups.get(g).push(t);
    }
  }
  const names = group === "tags" ? [...groups.keys()].sort((a, b) => !a - !b || a.localeCompare(b)) : [...groups.keys()];
  $("#list").replaceChildren(...names.flatMap((g) => !groups.get(g).length ? [] : [
    group ? el("h2", { style: group === "status" ? "text-transform:capitalize" : null }, g || (group === "priority" ? tr("No priority") : "No tag"), el("span", { class: "count" }, String(groups.get(g).length))) : null,
    ...groups.get(g).map((t) => card(t, all, true)),
  ]).filter(Boolean), ...more);
}

function showSelection() {
  $("#bulk").hidden = !state.selected.size;
  $("#bulk-count").textContent = `${state.selected.size} selected`;
}

function setSelected(id, on) {
  if (on) state.selected.add(id); else state.selected.delete(id);
  // Grouped by tag, a task can have several rows.
  document.querySelectorAll(`.card[data-id="${id}"]`).forEach((n) => n.classList.toggle("selected", on));
}

function clearSelection() {
  state.selected.forEach((id) => setSelected(id, false));
  showSelection();
}

// Closes the panel: one or the other, so the bar can't cover it.
function toggleSelected(id) {
  if (state.task) closeTask();
  setSelected(id, !state.selected.has(id));
  showSelection();
}

// Drag on empty board space to select, with ⌘ to add to what's selected. Cards are measured once, when
// the drag starts, so moving the mouse never forces a layout.
function sweep(down) {
  const marquee = el("div", { class: "marquee" });
  const kept = new Set(down.metaKey || down.ctrlKey ? state.selected : []);
  let cards, x, y, frame = 0;
  const paint = () => {
    frame = 0;
    const x1 = Math.min(down.clientX, x), x2 = Math.max(down.clientX, x), y1 = Math.min(down.clientY, y), y2 = Math.max(down.clientY, y);
    marquee.style.cssText = `left:${x1}px;top:${y1}px;width:${x2 - x1}px;height:${y2 - y1}px`;
    for (const { id, r, list } of cards) {
      // A card scrolled out of its column can't be under the box.
      const hit = r.right > x1 && r.left < x2 && r.bottom > Math.max(y1, list.top) && r.top < Math.min(y2, list.bottom);
      if ((hit || kept.has(id)) !== state.selected.has(id)) setSelected(id, !state.selected.has(id));
    }
    showSelection();
  };
  const move = (e) => {
    x = e.clientX; y = e.clientY;
    if (!cards) {
      if (Math.hypot(x - down.clientX, y - down.clientY) < 4) return;
      state.sweeping = true;
      document.body.append(marquee);
      cards = [...$("#columns").querySelectorAll(".column:not(.collapsed) .card")].map((n) =>
        ({ id: +n.dataset.id, r: n.getBoundingClientRect(), list: n.parentNode.getBoundingClientRect() }));
    }
    if (!frame) frame = requestAnimationFrame(paint);
  };
  const up = () => {
    cancelAnimationFrame(frame);
    document.removeEventListener("mousemove", move);
    document.removeEventListener("mouseup", up);
    marquee.remove();
    state.sweeping = false;
    if (cards) renderColumns();
    else if (!kept.size) clearSelection();
  };
  document.addEventListener("mousemove", move);
  document.addEventListener("mouseup", up);
}

$("#columns").addEventListener("mousedown", (e) => {
  const onScrollbar = e.offsetX > e.target.clientWidth || e.offsetY > e.target.clientHeight;
  if (e.button || onScrollbar || e.target.closest(".card, button, a, .collapsed")) return;
  e.preventDefault();
  sweep(e);
});

async function changeSelected(change, selected = state.selected) {
  const ids = state.board.tasks.filter((t) => selected.has(t.id)).map((t) => t.id);
  try { await api("POST", "/tasks/bulk", { ids, ...change }); } catch (err) { toast(err.message); }
  loadBoard();
}

$("#bulk").addEventListener("keydown", (e) => {
  const { name, value } = e.target;
  if (e.key === "Escape") { e.stopPropagation(); e.target.blur(); clearSelection(); }
  else if (e.key === "Enter" && name && value.trim()) { changeSelected({ [name]: value }); e.target.value = ""; }
});
$("#bulk-status").addEventListener("change", (e) => {
  changeSelected({ status: e.target.value });
  e.target.value = "";
});
$("#bulk-delete").addEventListener("click", async () => {
  const selected = new Set(state.selected);
  if (await ask(`Delete ${plural(selected.size, "task")}, with comments and images? This cannot be undone.`)) changeSelected({ delete: true }, selected);
});
$("#bulk-clear").addEventListener("click", clearSelection);

function savedFilters() {
  try { return JSON.parse(localStorageGet("kanzo.filters")) || []; } catch { return []; }
}

function setFilters(filters) {
  localStorageSet("kanzo.filters", JSON.stringify(filters));
  loadBoard();
}

function filterQuery() {
  return [...savedFilters(), $("#filter").value].join(" ").trim();
}

const anyText = () => true;
const isNumber = (v) => /^[+-]?\d+$/.test(v);
const isDate = (v) => /^\d{4}-\d{2}-\d{2}$/.test(v);
const inRange = (side) => (v) => {
  const ends = v.split("..");
  return ends.length > 1 ? ends.length === 2 && ends.every(side) : side(v.replace(/^(>=|<=|>|<)/, ""));
};
const isField = (v) => ["description", "priority", "tags", "url", "comments", "images"].includes(v);
const isPriority = (v) => /^p?[0-3]$/.test(v);
// What the server takes as each qualifier's value: anything else makes it a plain word.
const QUALIFIERS = new Map([
  ["tag", anyText], ["status", anyText], ["project", anyText], ["title", anyText], ["description", anyText],
  ["url", anyText], ["comment", anyText], ["id", inRange(isNumber)], ["comments", inRange(isNumber)],
  ["images", inRange(isNumber)], ["created", inRange(isDate)], ["updated", inRange(isDate)], ["priority", inRange(isPriority)],
  ["is", (v) => ["human", "waiting", "escalated"].includes(v)], ["has", isField], ["no", isField],
]);

// A part of a query, read as the server reads it. Null for a word.
function qualifierIn(part) {
  const match = !part.startsWith('"') && part.replace(/"/g, "").toLowerCase().match(/^(-?)([^:]+):(.*)$/);
  const valid = match && QUALIFIERS.get(match[2]);
  if (!valid) return null;
  const [, negated, name, value] = match;
  // With no value yet it's still being typed; with a wrong one, it's a word.
  return !value || valid(value) ? { negated: negated === "-", name, value } : null;
}

// The text to highlight on cards: words, phrases, and what tag:, title: and description: look for.
function wordsOf(query) {
  const words = [];
  for (const part of query.match(/(?:[^\s"]+|"[^"]*"?)+/g) || []) {
    const qualifier = qualifierIn(part);
    if (!qualifier) words.push(part.replace(/"/g, "").toLowerCase());
    else if (!qualifier.negated && ["tag", "title", "description"].includes(qualifier.name)) words.push(qualifier.value);
  }
  return words.filter(Boolean);
}

// A query as text, with its qualifiers marked. Keeps every character, for .query-mirror to line up.
function queryNodes(query) {
  return (query.match(/\s+|(?:[^\s"]+|"[^"]*"?)+/g) || []).flatMap((part) => {
    if (!qualifierIn(part)) return part;
    const key = part.indexOf(":") + 1;
    return [el("span", { class: "qualifier-key" }, part.slice(0, key)), part.slice(key)];
  });
}

// An input can't color part of its text, so a copy behind it shows it, and the input keeps the caret.
function paintQuery(input) {
  const mirror = input.previousElementSibling;
  mirror.firstElementChild.replaceChildren(...queryNodes(input.value));
  mirror.scrollLeft = input.scrollLeft;
}

for (const input of document.querySelectorAll(".query input")) {
  for (const type of ["input", "scroll", "keyup", "click"]) input.addEventListener(type, () => paintQuery(input));
}

function highlight(name, root, words) {
  if (!window.Highlight) return;
  const re = new RegExp(words.map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("|"), "gi");
  const ranges = [];
  for (const node of words.length ? root.querySelectorAll(".title, .desc, .tag") : []) {
    const text = node.firstChild;
    for (const m of text?.nodeType === Node.TEXT_NODE ? text.data.matchAll(re) : []) {
      const range = new Range();
      range.setStart(text, m.index);
      range.setEnd(text, m.index + m[0].length);
      ranges.push(range);
    }
  }
  CSS.highlights.set(name, new Highlight(...ranges));
}

function summary(t, ...extra) {
  const chips = [...extra.filter(Boolean), ...(isPropertyHidden("tags") ? [] : t.tags.map((tag) => el("span", { class: "tag" }, tag)))];
  return [
    t.description ? el("span", { class: "desc" }, plainText(t.description)) : null,
    chips.length ? el("span", { class: "tags" }, chips) : null,
  ];
}

// "P1", or "" for a task without a priority.
function priorityLabel(t) {
  return t.priority == null ? "" : `P${t.priority}`;
}

// Only on cards: search rows are buttons, and a link can't sit inside one.
function urlChip(t) {
  if (!t.url || isPropertyHidden("url")) return null;
  return el("a", { class: "tag url", href: t.url, target: "_blank", rel: "noopener", title: t.url, draggable: "false",
                   onclick: (e) => e.stopPropagation() },
    icon("url"), t.url.split("/")[2].replace(/^www\./, ""));
}

// Who took a task in doing or refinement, like an agent, and when it last changed: one that died
// leaves a card that only gets older. The server clears the name when the task leaves the column.
function takenChip(t) {
  return t.taken_by ? el("span", { class: "taken", title: tr("Taken by {0}", t.taken_by) }, t.taken_by, " · ", ago(t.updated_at)) : null;
}

// Only on cards, like the URL. Most tasks have no waiting_on at all, to keep the board's reply small.
function waitChip(t) {
  return t.waiting_on ? el("span", { class: "waits" }, icon("waits"), `Waits on ${t.waiting_on.map((id) => `#${id}`).join(", ")}`) : null;
}

// A board on an older version sends no hidden_properties.
function isPropertyHidden(property) {
  return (state.board?.hidden_properties || []).includes(property);
}

function isHumanOnly() {
  return localStorageGet("kanzo.humanOnly") === "1" && !isPropertyHidden("human");
}

function setHumanOnly(humanOnly) {
  localStorageSet("kanzo.humanOnly", humanOnly ? "1" : "0");
  render();
}

function isCollapsed(status) {
  return localStorageGet(`kanzo.${status}Collapsed`) !== "0";
}

function setCollapsed(status, collapsed) {
  localStorageSet(`kanzo.${status}Collapsed`, collapsed ? "1" : "0");
  showCollapsed();
}

function showCollapsed() {
  const columns = $("#columns");
  const cols = [...columns.querySelectorAll(".column")];
  if (!cols.length) return;
  for (const col of cols) {
    const button = col.querySelector(".collapse");
    if (!button) continue;
    const { status } = col.dataset;
    const collapsed = isCollapsed(status);
    col.classList.toggle("collapsed", collapsed);
    // The arrows point the way the column folds: to the right edge, or for backlog,
    // to the left one.
    const left = status === "backlog";
    button.replaceChildren(icon(collapsed !== left ? "expand" : "collapse"));
    button.title = collapsed ? tr("Show {0}", tr(status)) : tr("Collapse {0}", tr(status));
    button.setAttribute("aria-label", button.title);
  }
  columns.style.gridTemplateColumns = cols.map((c) => (c.classList.contains("collapsed") ? "48px" : "minmax(260px, 1fr)")).join(" ");
}

function plainText(md) {
  return md.split("\n")
    .map((l) => l.replace(/^\s*(#{1,6}|>|[-*+]|\d+[.)])\s+/, "").replace(/^\[[ xX]\]\s+/, ""))
    .filter((l) => l.trim() && !/^\s*```/.test(l))
    .join(" ")
    .replace(/\*\*|__|`/g, "")
    .replace(/\s+/g, " ")
    .trim();
}

// Dragging a selected card takes the others along: they fly behind it, and spread out where it lands.
const MOTION = { duration: 180, easing: "ease-out" };
const MOST_FLYING = 30;
const STACK_TOP = 8;

function calm() {
  return matchMedia("(prefers-reduced-motion: reduce)").matches;
}

function inView(card) {
  const r = card.getBoundingClientRect(), list = card.parentNode.getBoundingClientRect();
  return r.width > 0 && r.bottom > list.top && r.top < list.bottom;
}

// The browser draws the dragged image, and only from what's on the page when the drag starts.
function stackImage(card, count) {
  const stack = el("div", { class: "stack", style: `width:${card.offsetWidth}px` },
    card.cloneNode(true), el("span", { class: "stack-count" }, String(count)));
  document.body.append(stack);
  requestAnimationFrame(() => stack.remove());
  return stack;
}

// A copy above the board, so that its column can't clip it.
function fly(card, from, to, fade) {
  const { width, height } = card.getBoundingClientRect();
  const ghost = card.cloneNode(true);
  ghost.classList.add("flying");
  ghost.style.cssText = `left:${from.left}px;top:${from.top}px;width:${width}px;height:${height}px`;
  document.body.append(ghost);
  const end = `translate(${to.left - from.left}px,${to.top - from.top}px)`;
  const flight = ghost.animate([{ transform: "none", opacity: 1 }, { transform: end, opacity: fade ? 0 : 1 }], MOTION);
  return new Promise((done) => { flight.onfinish = () => { ghost.remove(); done(); }; });
}

// Makes a change to the board, then glides the cards it moved from where they were.
function shift(change) {
  const tops = new Map(calm() ? [] : [...$("#columns").querySelectorAll(".card:not(.gathered)")].filter(inView)
    .map((c) => [c, c.getBoundingClientRect().top]));
  change();
  tops.forEach((top, c) => {
    const r = c.getBoundingClientRect();
    if (r.width && r.top !== top) c.animate([{ transform: `translateY(${top - r.top}px)` }, { transform: "none" }], MOTION);
  });
}

function gather(group, grabbed) {
  const to = grabbed.getBoundingClientRect();
  const others = group.filter((c) => c !== grabbed);
  if (!calm()) others.filter(inView).slice(0, MOST_FLYING).forEach((c) => fly(c, c.getBoundingClientRect(), to, true));
  shift(() => {
    grabbed.classList.add("dragging");
    others.forEach((c) => c.classList.add("dragging", "gathered"));
  });
}

// `place` puts the cards where they land. A refresh waits, as it would replace what's flying.
async function spread(group, grabbed, from, place) {
  state.settling = true;
  shift(() => {
    place();
    group.forEach((c) => c.classList.remove("dragging", "gathered"));
  });
  const others = calm() ? [] : group.filter((c) => c !== grabbed && inView(c)).slice(0, MOST_FLYING);
  const flying = calm() || !inView(grabbed) ? others : [...others, grabbed];
  await Promise.all(flying.map((c) => {
    const landed = fly(c, from, c.getBoundingClientRect(), false);
    c.classList.add("landing");
    return landed.then(() => c.classList.remove("landing"));
  }));
  state.settling = false;
}

// In the list, a row: no drag to reorder, since a sorted list has no one position to drop into.
function card(t, showProject, row) {
  // An agent handed it to you: said in words too, not only in the border and tint.
  const refined = t.status === "refinement";
  const escalated = t.escalated
    ? el("span", { class: "escalated-mark", title: refined ? tr("An agent refined it or has questions: move it to todo, or open it to refine it again")
                                                           : tr("An agent asks you to look; moving the task clears it") },
        icon("flag"), refined ? tr("Needs your OK") : tr("Escalated"))
    : null;
  const node = el("div", { class: "card" + (row ? " row" : "") + (state.task === t.id ? " open" : "") + (t.waiting_on ? " waiting" : "") + (t.escalated ? " escalated" : "") + (state.selected.has(t.id) ? " selected" : ""),
                           draggable: row ? null : "true", "data-id": t.id,
                           onclick: (e) => { if (e.metaKey || e.ctrlKey) toggleSelected(t.id); else openTask(t.id); } },
    row ? statusIcon(t.status) : null,
    el("div", { class: "head" },
      t.priority == null ? null : el("span", { class: `prio p${t.priority}`, title: tr("Priority") }, priorityLabel(t)),
      el("div", { class: "title" }, t.title),
      t.human ? el("span", { class: "human-mark", title: tr("Human task: agents skip it") }, icon("human")) : null,
      // On a board card the words get their own line, so a narrow column keeps room for the title.
      row ? escalated : null,
      handButton(t),
      el("span", { class: "num", title: tr("Copy {0}", key(t)), onclick: (e) => { e.stopPropagation(); copyKey(key(t)); } },
        showProject ? el("span", { class: "dot", style: `background:${projectColor(t.project)}` }) : null, `#${t.id}`)),
    row ? null : escalated,
    ...summary(t, takenChip(t), waitChip(t), urlChip(t)).slice(row ? 1 : 0));
  node.addEventListener("dragstart", (e) => {
    state.dragging = t.id;
    e.dataTransfer.effectAllowed = "move";
    e.dataTransfer.setData("text/plain", String(t.id));
    const selected = state.selected.has(t.id) ? [...$("#columns").querySelectorAll(".card.selected")] : [];
    const group = state.group = selected.length > 1 ? selected : null;
    if (group) {
      const r = node.getBoundingClientRect();
      state.grip = { x: e.clientX - r.left, y: e.clientY - r.top };
      e.dataTransfer.setDragImage(stackImage(node, group.length), state.grip.x, state.grip.y + STACK_TOP);
    }
    requestAnimationFrame(() => { if (group) gather(group, node); else if (state.dragging) { node.classList.add("dragging"); showZones(t); } });
  });
  node.addEventListener("dragend", async () => {
    node.classList.remove("dragging");
    document.querySelectorAll(".drop-line").forEach((d) => d.remove());
    hideZones();
    state.dragging = null;
    const { dropped, group } = state;
    state.dropped = false;
    state.group = null;
    // A drop reloads once the move is saved; a cancelled drag puts the card back.
    if (dropped) return;
    if (group) await spread(group, node, node.getBoundingClientRect(), () => {});
    loadBoard();
  });
  return node;
}

// While a card is dragged, todo offers to start an agent on it too: the one that last worked on
// it first, then the other, and below them only the move.
function showZones(t) {
  const col = document.querySelector('.column[data-status="todo"]');
  if (!col || !agents.length || t.human || t.status === "todo") return;
  const zone = (cls, mark, title, note, then) => {
    const node = el("div", { class: "zone " + cls }, icon(mark), el("b", {}, title), el("span", {}, note));
    node.addEventListener("dragover", (e) => {
      e.preventDefault();
      e.stopPropagation();
      e.dataTransfer.dropEffect = "move";
      node.classList.add("over");
    });
    node.addEventListener("dragleave", (e) => { if (!node.contains(e.relatedTarget)) node.classList.remove("over"); });
    node.addEventListener("drop", async (e) => {
      e.preventDefault();
      e.stopPropagation();
      state.dropped = true;
      if (fresh === t.id) fresh = null;
      const dragged = document.querySelector(`.card[data-id="${t.id}"]`);
      if (dragged) col.querySelector(".cards").append(dragged);
      hideZones();
      try {
        await api("POST", `/tasks/${t.id}/move`, { status: "todo", before: null });
        if (state.task === t.id) refreshTask();
        if (then) await then();
      } catch (err) { toast(err.message); }
      loadBoard();
    });
    return node;
  };
  col.append(el("div", { class: "zones" },
    ...agentsFor(key(t)).map(({ agent, last, resumes }) => zone("agent" + (last ? " last" : ""), "terminal", tr("Start with {0}", AGENT_NAMES[agent]),
      resumes ? tr("Continues its chat") : tr("In a new chat"), () => handTo(agent, key(t), "todo"))),
    zone("", "arrow", tr("Move to todo"), tr("Starts nothing"), null)));
}

const hideZones = () => document.querySelectorAll(".zones").forEach((z) => z.remove());

function wireDrop(col, list, status) {
  const line = el("div", { class: "drop-line" });
  const cardAfter = (y) => {
    const cards = [...list.querySelectorAll(".card:not(.dragging)")];
    return cards.find((c) => { const r = c.getBoundingClientRect(); return y < r.top + r.height / 2; }) || null;
  };
  col.addEventListener("dragover", (e) => {
    if (!state.dragging) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "move";
    const after = cardAfter(e.clientY);
    if (after) list.insertBefore(line, after); else list.append(line);
  });
  col.addEventListener("dragleave", (e) => {
    if (!col.contains(e.relatedTarget)) line.remove();
  });
  col.addEventListener("drop", async (e) => {
    e.preventDefault();
    const id = state.dragging;
    if (!id) return;
    const after = cardAfter(e.clientY);
    const dragged = document.querySelector(`.card[data-id="${id}"]`);
    const spot = line.parentNode === list ? line : null;
    state.dropped = true;
    if (fresh === id) fresh = null;
    const before = after ? Number(after.dataset.id) : null;
    const { group } = state;
    if (group) {
      const from = { left: e.clientX - state.grip.x, top: e.clientY - state.grip.y };
      const ids = group.map((c) => Number(c.dataset.id));
      const landed = spread(group, dragged, from, () => {
        group.forEach((c) => list.insertBefore(c, spot));
        line.remove();
      });
      try {
        await api("POST", "/tasks/move", { ids, status, before });
        if (ids.includes(state.task)) refreshTask();
      } catch (err) { toast(err.message); }
      await landed;
      loadBoard();
      return;
    }
    if (dragged) list.insertBefore(dragged, spot);
    line.remove();
    try {
      await api("POST", `/tasks/${id}/move`, { status, before });
      if (state.task === id) refreshTask();
    } catch (err) { toast(err.message); }
    loadBoard();
  });
}

const NEW_TITLE = "New task";
let fresh = null;

async function newTask(status) {
  const { projects } = state.board;
  if (!projects.length) { toast(tr("Create a project first")); return; }
  const last = localStorageGet("kanzo.newTaskProject");
  const project = state.project !== "all" ? state.project
    : projects.some((p) => p.slug === last) ? last : projects[0].slug;
  try {
    const task = await api("POST", "/tasks", { project, title: NEW_TITLE, status });
    await openTask(task.id);
    fresh = task.id;
    loadBoard();
    $("#p-title").focus({ preventScroll: true });
    $("#p-title").select();
  } catch (err) { toast(err.message); }
}

function dropFresh() {
  if (!fresh) return;
  const id = fresh;
  fresh = null;
  api("DELETE", `/tasks/${id}`).then(loadBoard, () => {});
}

// A reload or a closed tab may never blur the field being typed in.
window.addEventListener("pagehide", () => {
  const active = document.activeElement;
  const fields = !panelTask ? null
    : active === $("#p-desc") && active.value.trim() !== panelTask.description ? { description: active.value }
    : active === $("#p-tags") && cleanTags(active.value).join() !== panelTask.tags.join() ? { tags: cleanTags(active.value).join() }
    : null;
  if (fields) {
    fresh = null;
    fetch(`${base()}/api/tasks/${panelTask.id}`, { method: "PATCH", keepalive: true,
                                          headers: { "Content-Type": "application/json" }, body: JSON.stringify(fields) });
  }
  if (fresh) fetch(`${base()}/api/tasks/${fresh}`, { method: "DELETE", keepalive: true });
});

// The folder chosen for the project being created, saved once the project exists, and the
// repo of its git remote. Only without one is there a repo to type.
let newProjectFolder = "", newProjectLink = null;

function setNewProjectFolder(folder, repo = null, link = null) {
  const owner = repo && projectsOf(state.on).find((p) => p.repos.includes(repo));
  newProjectFolder = folder;
  newProjectLink = owner ? null : link;
  $("#new-project [name=repo]").hidden = !!newProjectLink;
  $("#new-project-repo-note").hidden = !repo;
  $("#new-project-repo-note").textContent = !repo ? ""
    : owner ? tr("{0} is already linked to {1}, so it won't be linked to this project.", repo, owner.slug)
    : tr("Links the repo {0}, from the folder's git remote.", repo);
  $("#new-project-folder").classList.toggle("chosen", !!folder);
  $("#new-project-folder .text").textContent = folder || tr("Workfolder on this computer (optional)");
  $("#new-project-folder-pick").title = folder;
  $("#new-project-folder-clear").hidden = !folder;
}

function showNewProject() {
  setNewProjectFolder("");
  // Only for the board whose projects agents here work on.
  $("#new-project-folder").hidden = !agents.length || state.on !== (state.joined ? "shared" : "local");
  $("#project-dialog").hidden = false;
  $("#new-project [name=slug]").focus();
}

function hideNewProject() {
  $("#new-project").reset();
  $("#project-dialog").hidden = true;
}

// The browser's own confirm dialog, in the page: a browser can turn the native one
// off, as a sandboxed frame does, and it then answers Cancel without asking.
let answerAsk = null;

// `onYes` runs in the click itself, where a browser lets the page ask for a permission.
function ask(message, { yes = tr("OK"), no = tr("Cancel"), onYes } = {}) {
  answerAsk?.(false);
  const back = document.activeElement;
  $("#ask-text").textContent = message;
  $("#ask-ok").textContent = yes;
  $("#ask-cancel").textContent = no;
  $("#ask-dialog").hidden = false;
  $("#ask-ok").focus();
  return new Promise((resolve) => {
    answerAsk = (answer) => {
      answerAsk = null;
      $("#ask-dialog").hidden = true;
      back?.focus?.();
      if (answer) onYes?.();
      resolve(answer);
    };
  });
}

$("#ask").addEventListener("submit", (e) => { e.preventDefault(); answerAsk?.(true); });
$("#ask-cancel").addEventListener("click", () => answerAsk?.(false));

$("#new-task").addEventListener("click", () => newTask());
$("#human-only").addEventListener("click", () => setHumanOnly(!isHumanOnly()));
let filterTimer;
$("#filter").addEventListener("input", () => { clearTimeout(filterTimer); filterTimer = setTimeout(loadBoard, 120); });
$("#filter").addEventListener("keydown", (e) => {
  const box = e.target, text = box.value.trim();
  if (e.key === "Escape") { e.stopPropagation(); box.value = ""; paintQuery(box); loadBoard(); box.blur(); }
  else if (e.key === "Enter" && text) { box.value = ""; paintQuery(box); setFilters([...savedFilters(), text]); }
  else if (e.key === "Backspace" && !box.value && savedFilters().length) setFilters(savedFilters().slice(0, -1));
});
$("#new-project-toggle").addEventListener("click", showNewProject);
$("#new-project-cancel").addEventListener("click", hideNewProject);
$("#new-project-folder-pick").addEventListener("click", () => {
  const slug = $("#new-project [name=slug]").value.trim();
  chooseRepo(slug, { title: tr("Workfolder for the new project"), current: newProjectFolder, onPick: async (folder) => {
    const found = await api("POST", "/agents/repo", { folder }, "local");
    return () => setNewProjectFolder(found.folder, found.repo, found.link);
  } });
});
$("#new-project-folder-clear").addEventListener("click", () => { setNewProjectFolder(""); $("#new-project-folder-pick").focus(); });
$("#new-project").addEventListener("submit", async (e) => {
  e.preventDefault();
  const f = new FormData(e.target), folder = newProjectFolder;
  try {
    const p = await api("POST", "/projects", { slug: f.get("slug"), name: f.get("name"), repo: newProjectLink || f.get("repo") || null });
    hideNewProject();
    setProject(p.slug);
    // The project is there now: a folder that can't be used is chosen again, not a reason to fail.
    if (folder && !await saveFolder(p.slug, folder)) chooseRepo(p.slug);
  } catch (err) { toast(err.message); }
});

const panel = $("#panel");
let panelTask = null;
let panelWaits = "";
// Unsent comments by task, so closing the panel doesn't lose one.
const drafts = new Map();

const taskLink = (t) => el("button", { type: "button", class: "tag", title: key(t), onclick: () => pick(t) },
  statusIcon(t.status), el("span", {}, t.title));

async function openTask(id) {
  if (state.menu === PROJECT_PICK_MENU) closeMenu();
  clearSelection();
  leavePanelField();
  if (fresh !== id) dropFresh();
  state.task = id;
  document.querySelectorAll(".card.open").forEach((c) => c.classList.remove("open"));
  document.querySelector(`.card[data-id="${id}"]`)?.classList.add("open");
  $("#p-comment").value = drafts.get(id) || "";
  pending = [];
  renderPending();
  renderReplying();
  fit($("#p-comment"));
  updateHash();
  await refreshTask();
  if (state.task !== id) return;
  panel.classList.add("shown");
  panel.setAttribute("aria-hidden", "false");
}

// Blurring a field saves it, so do that before the panel lets go of a task.
function leavePanelField() {
  if (panel.contains(document.activeElement)) document.activeElement.blur();
}

function closeTask() {
  if (state.menu === PROJECT_PICK_MENU) closeMenu();
  leavePanelField();
  dropFresh();
  state.task = null;
  panelTask = null;
  updateHash();
  panel.classList.remove("shown");
  panel.setAttribute("aria-hidden", "true");
  document.querySelectorAll(".card.open").forEach((c) => c.classList.remove("open"));
}

async function refreshTask() {
  const id = state.task;
  if (!id) return;
  let data;
  try {
    data = await api("GET", `/tasks/${id}`);
  } catch (e) {
    if (state.task === id && /no task/.test(e.message)) { toast(tr("That task was deleted")); closeTask(); }
    return;
  }
  // Another task may have taken the panel meanwhile.
  if (state.task !== id) return;
  // A board on an older version sends neither list.
  const { task, comments, images, waits_on = [], blocks = [] } = data;
  panelTask = task;
  panelWaits = waits_on.map(key).join(", ");
  $("#p-key").textContent = key(task);
  $("#p-key").title = tr("Copy {0}", key(task));
  // Never overwrite what is being picked.
  if (state.menu !== PROJECT_PICK_MENU) renderProjectPick(task);
  for (const [field, value] of [[$("#p-title"), task.title], [$("#p-desc"), task.description], [$("#p-tags"), task.tags.join(", ")], [$("#p-url"), task.url || ""], [$("#p-waits"), panelWaits]]) {
    if (document.activeElement !== field) { field.value = value; fit(field); }
  }
  showDesc();
  const status = $("#p-status");
  const statuses = state.board ? state.board.statuses : [task.status];
  status.replaceChildren(...statuses.map((s) => el("option", { value: s }, s)));
  if (!statuses.includes(task.status)) status.append(el("option", { value: task.status }, task.status));
  status.value = task.status;
  $("#p-hand").hidden = !canHand(task);
  $("#p-refine-row").hidden = task.status !== "refinement" || !(task.escalated || task.taken_by);
  $("#p-human").checked = task.human;
  $("#p-priority").value = priorityLabel(task);
  $("#p-waits-links").replaceChildren(...waits_on.map(taskLink));
  $("#p-blocks").replaceChildren(...blocks.map(taskLink));
  $("#p-blocks-row").hidden = !blocks.length;
  $("#p-created").replaceChildren(timeEl(task.created_at));
  $("#p-updated").replaceChildren(timeEl(task.updated_at));
  $("#p-comment-count").textContent = comments.length ? String(comments.length) : "";
  $("#p-images").replaceChildren(...images.filter((i) => i.comment_id === null).map((i) =>
    thumb(i.file, async () => {
      try { await api("DELETE", `/images/${i.id}`); refreshTask(); } catch (err) { toast(err.message); }
    })));
  // Newest first, under the box they are written in.
  $("#p-comments").replaceChildren(...comments.map((c) => {
    const body = el("div", { class: "md" });
    body.innerHTML = markdown(c.body);
    markMentions(body);
    linkQuote(body, c, comments);
    const attached = images.filter((i) => i.comment_id === c.id);
    const by = writer(c.author);
    return el("div", { "data-comment": c.id, class: `comment by-${by.id}` + (by.id === "me" ? " mine" : "") },
      avatar(by),
      el("div", { class: "who" }, el("b", { title: c.author }, by.name), by.terminal ? el("span", { class: "via" }, tr("in the terminal")) : null, timeEl(c.created_at),
        el("button", { class: "remove reply", title: tr("Reply"), "aria-label": tr("Reply"), onmousedown: (e) => e.preventDefault(),
                       onclick: () => replyTo(c) }, icon("reply")),
        el("button", { class: "remove", title: tr("Delete comment"), "aria-label": tr("Delete comment"),
                       onclick: () => deleteComment(c) }, icon("trash"))),
      c.body ? el("div", { class: "said" }, body) : null,
      attached.length ? el("div", { class: "thumbs" }, attached.map((i) => thumb(i.file))) : null);
  }).reverse());
  paintRuns();
}

// Who wrote a comment. Agents sign with their MCP client's name, like claude-code, or as
// src/runs.rs posts for them. The user's own say `me`.
function writer(author) {
  if (author === "me") return { id: "me", name: tr("You") };
  if (/^claude/i.test(author)) return { id: "claude", name: "Claude", terminal: author !== "claude" };
  if (/gemini|antigravity/i.test(author)) return { id: "gemini", name: "Gemini", terminal: author !== "gemini" };
  return { id: "agent", name: author };
}

const avatar = (by) => el("span", { class: `avatar by-${by.id}`, "aria-hidden": "true" }, by.id === "me" ? icon("human") : by.name[0].toUpperCase());

// A reply is a quote on top of the comment, so agents and boards of any version read it too.
let replying = null;

// A comment's words without its own quote or Markdown's marks, as a quote shows them.
function wordsOnly(body) {
  const node = el("div");
  node.innerHTML = markdown(body);
  if (node.firstElementChild?.matches("blockquote")) node.firstElementChild.remove();
  node.querySelectorAll("p, li, h1, h2, h3, h4, pre, tr, br").forEach((n) => n.after(" "));
  return node.textContent.replace(/\s+/g, " ").trim();
}

function replyTo(c) {
  const by = writer(c.author), box = $("#p-comment");
  // The part selected in it, if any, like one of an agent's questions.
  const picked = getSelection(), said = document.querySelector(`[data-comment="${c.id}"] .said`);
  const part = said && picked.rangeCount && said.contains(picked.anchorNode) && said.contains(picked.focusNode) ? picked.toString().replace(/\s+/g, " ").trim() : "";
  const words = part || wordsOnly(c.body) || tr("an image");
  replying = { task: state.task, name: by.name, mine: by.id === "me", words: words.length > 160 ? words.slice(0, 159).trimEnd() + "…" : words };
  renderReplying();
  // Its agent answers a reply, unless the user takes the mention out.
  if (agents.includes(by.id) && !mentioned(box.value).includes(by.id)) {
    box.value = `@${by.id} ${box.value}`;
    box.dispatchEvent(new Event("input", { bubbles: true }));
  }
  box.focus();
  box.setSelectionRange(box.value.length, box.value.length);
  closeMentions();
  $("#p-comment-form").scrollIntoView({ block: "nearest" });
}

function renderReplying() {
  if (replying && replying.task !== state.task) replying = null;
  $("#p-replying").hidden = !replying;
  $("#p-replying").replaceChildren(...(replying ? [el("span", { class: "quoted" }, el("b", {}, tr("Reply to {0}", replying.name)), " ", replying.words),
    el("button", { type: "button", class: "ghost", title: tr("Cancel the reply"), "aria-label": tr("Cancel the reply"),
                   onclick: () => { replying = null; renderReplying(); $("#p-comment").focus(); } }, icon("close"))] : []));
}

// Markdown's marks are escaped by leaving them out: the quote is plain words already.
// The user is `me` in it, as on their comments: to an agent that reads it, "You" would be itself.
const quoteOf = (r) => `> **${r.mine ? "me" : r.name}:** ${r.words.replace(/[`*[\]<>|]/g, "")}\n\n`;

// A click on a reply's quote goes to the comment it is from: the last one before it with those words.
function linkQuote(body, c, comments) {
  const quote = body.firstElementChild;
  const name = quote?.matches("blockquote") && quote.querySelector("strong, b");
  if (!name) return;
  if (name.textContent === "me:") name.textContent = tr("You") + ":";
  // Compared without the marks a quote loses, or its rendering takes for emphasis.
  const plain = (s) => s.replace(/[`*_[\]<>|]/g, "");
  const words = plain(quote.textContent.replace(/^[^:]*:\s*/, "").replace(/…$/, "")).trim();
  const from = comments.filter((o) => o.id < c.id && words && plain(wordsOnly(o.body)).includes(words)).pop();
  if (!from) return;
  quote.classList.add("linked");
  quote.title = tr("Go to this comment");
  quote.addEventListener("click", () => {
    const node = document.querySelector(`[data-comment="${from.id}"]`);
    node?.scrollIntoView({ block: "center", behavior: calm() ? "auto" : "smooth" });
    node?.classList.remove("flash");
    requestAnimationFrame(() => node?.classList.add("flash"));
  });
}

// Colors @claude and @gemini in a rendered comment, except in code and links.
function markMentions(body) {
  const texts = [], walk = document.createTreeWalker(body, NodeFilter.SHOW_TEXT);
  while (walk.nextNode()) if (!walk.currentNode.parentElement.closest("code, pre, a")) texts.push(walk.currentNode);
  for (const text of texts) {
    const parts = text.data.split(/((?:^|[^\w@/.-])@(?:claude|gemini)(?![\w-]))/i);
    if (parts.length < 2) continue;
    text.replaceWith(...parts.flatMap((p, i) => {
      if (i % 2 === 0) return [p];
      const at = p.indexOf("@");
      return [p.slice(0, at), el("span", { class: "mention by-" + p.slice(at + 1).toLowerCase() }, p.slice(at))];
    }));
  }
}

async function deleteComment(c) {
  if (!(await ask(tr("Delete this comment? This cannot be undone.")))) return;
  try {
    await api("DELETE", `/comments/${c.id}`);
    await refreshTask();
    loadBoard();
  } catch (err) { toast(err.message); }
}

// The agents this computer can run, their models/defaults, and each project's folder here.
let agents = [], folders = {}, extraFolders = {}, agentDefaults = {}, agentModels = {};
let sidebarChats = [], activeChatDetail = null, renamingChat = null, chatStream = null;
let chatPending = [], chatSending = false, chatDiffOpen = false;
const chatDrafts = new Map();
const AGENT_NAMES = { claude: "Claude", gemini: "Gemini" };
const folderName = (path) => (path || "").split(/[\\/]/).filter(Boolean).pop() || path || "";

function populateModelSelect(select, agent, selectedValue) {
  const list = agentModels[agent] || [];
  const opts = [...list];
  if (selectedValue && !opts.some((m) => m.id === selectedValue)) {
    opts.push({ id: selectedValue, name: selectedValue });
  }
  if (!opts.length) opts.push({ id: "", name: tr("Default") });
  select.replaceChildren(...opts.map((m) => el("option", { value: m.id }, m.name)));
  select.value = selectedValue && opts.some((m) => m.id === selectedValue) ? selectedValue : (opts[0]?.id || "");
}

async function loadAgents() {
  try {
    const offer = await api("GET", "/agents", null, "local");
    agents = offer.agents || [];
    folders = offer.folders || {};
    extraFolders = offer.extras || {};
    agentDefaults = offer.defaults || {};
    agentModels = offer.models || {};
  } catch { agents = []; }
  document.documentElement.classList.toggle("can-hand", agents.length > 0);
  $("#settings-agents-tab").hidden = !agents.length;
  if (agents.length) {
    $("#p-comment").placeholder = tr("Add a comment, or ask @claude or @gemini");
    renderAgentSettings();
    connectChatStream();
    loadChatsList();
  }
  loadRuns();
}

function renderAgentSettings() {
  for (const a of ["gemini", "claude"]) {
    const has = agents.includes(a);
    $(`#settings-${a}-mode-row`).hidden = !has;
    $(`#settings-${a}-model-row`).hidden = !has;
    if (!has) continue;
    const pref = agentDefaults[a] || { mode: "auto", model: "" };
    $(`#settings-mode-${a}`).value = pref.mode || "auto";
    populateModelSelect($(`#settings-model-${a}`), a, pref.model || "");
  }
  renderSettingsFolders();
}

function renderSettingsFolders() {
  const box = $("#settings-project-folders");
  if (!box) return;
  const agentBoard = state.joined ? "shared" : "local";
  const projects = projectsOf(agentBoard).filter((p) => !outOfSight(p));
  if (!projects.length) {
    box.replaceChildren(el("p", {}, tr("No active projects yet.")));
    return;
  }
  box.replaceChildren(...projects.flatMap((p) => {
    const mapped = folders[p.slug];
    return [el("div", { class: "setting" },
      el("span", { class: "text" }, p.name, el("span", { class: "mono" }, mapped || tr("No workfolder chosen"))),
      mapped ? el("button", { type: "button", class: "btn", title: tr("Another folder agents may use for {0}", p.name), onclick: () => addExtra(p) },
        tr("Add folder…")) : null,
      el("button", { type: "button", class: "btn", onclick: () => chooseRepo(p.slug, { then: () => renderSettingsFolders() }) },
        mapped ? tr("Change…") : tr("Choose…"))),
      ...(extraFolders[p.slug] || []).map((x) => extraRow(p, x))];
  }));
}

function extraRow(p, x) {
  const others = () => (extraFolders[p.slug] || []).filter((o) => o.folder !== x.folder);
  const note = el("input", { class: "field", value: x.note, placeholder: tr("What is it for? Agents read this"), maxlength: "500",
                             autocomplete: "off", "aria-label": tr("What {0} is for", folderName(x.folder)) });
  note.addEventListener("change", () => saveExtras(p.slug, (extraFolders[p.slug] || []).map((o) => o.folder === x.folder ? { folder: o.folder, note: note.value } : o)));
  return el("div", { class: "setting extra" },
    el("span", { class: "text" }, el("span", { class: "mono" }, x.folder), note),
    el("button", { type: "button", class: "btn", "aria-label": tr("Remove {0}", folderName(x.folder)),
                   onclick: async () => { if (await saveExtras(p.slug, others())) renderSettingsFolders(); } }, tr("Remove")));
}

async function saveExtras(project, extras) {
  try {
    extraFolders[project] = (await api("PUT", "/agents/extras", { project, extras }, "local")).extras;
    return true;
  } catch (e) { toast(e.message); return false; }
}

function addExtra(p) {
  chooseRepo(p.slug, {
    title: tr("Another folder agents may use for {0}", p.name),
    current: null,
    onPick: async (folder) => {
      const had = extraFolders[p.slug] || [];
      const saved = await api("PUT", "/agents/extras", { project: p.slug, extras: [...had, { folder, note: "" }] }, "local");
      extraFolders[p.slug] = saved.extras;
      return () => {
        renderSettingsFolders();
        const label = tr("What {0} is for", folderName(saved.extras[saved.extras.length - 1].folder));
        const note = [...document.querySelectorAll("#settings-project-folders input")].find((i) => i.getAttribute("aria-label") === label);
        if (note) note.focus();
      };
    },
  });
}

async function loadChatsList() {
  if (!agents.length) return;
  const shared = Boolean(state.joined);
  try {
    const res = await api("GET", `/chats?shared=${shared}`, null, "local");
    sidebarChats = res.chats || [];
    if (state.board) renderNav();
  } catch {}
}

let lastSyncedTitles = "";
async function syncChatTitlesFromBoard() {
  if (!agents.length || !state.board) return;
  const agentBoard = state.joined ? "shared" : "local";
  if (state.on !== agentBoard) return;
  const titles = {};
  let count = 0;
  for (const t of state.board.tasks || []) {
    const k = key(t);
    const hit = sidebarChats.find((c) => c.task_key === k && !c.title_custom && c.title !== t.title);
    if (hit) {
      titles[k] = t.title;
      count++;
    }
  }
  if (!count) return;
  const sig = JSON.stringify(titles);
  if (sig === lastSyncedTitles) return;
  lastSyncedTitles = sig;
  try {
    await api("POST", "/chats/titles", { shared: state.on === "shared", titles }, "local");
    await loadChatsList();
    if (activeChatDetail && titles[activeChatDetail.chat.task_key]) {
      activeChatDetail.chat.title = titles[activeChatDetail.chat.task_key];
      $("#chat-title").textContent = activeChatDetail.chat.title;
    }
  } catch {}
}

function connectChatStream() {
  if (chatStream || !agents.length || typeof EventSource === "undefined") return;
  chatStream = new EventSource("./api/chats/stream");
  chatStream.onmessage = (e) => {
    let ev;
    try { ev = JSON.parse(e.data); } catch { return; }
    handleChatStreamEvent(ev);
  };
  chatStream.onerror = () => {
    // Browser EventSource reconnects automatically; refresh active state on hiccup.
  };
}

function isChatScrolledNearBottom() {
  const sc = $("#chat-scroll");
  return sc.scrollHeight - sc.scrollTop - sc.clientHeight < 120;
}

function scrollChatToBottom(force = false) {
  const sc = $("#chat-scroll");
  if (force || isChatScrolledNearBottom()) {
    sc.scrollTop = sc.scrollHeight;
  }
}

function handleChatStreamEvent(ev) {
  if (ev.type === "models_updated") {
    loadAgents();
    return;
  }
  if (ev.type === "chat_created" || ev.type === "chat_updated" || ev.type === "chat_deleted") {
    loadChatsList();
    if (state.chatId && ev.chat_id === state.chatId && ev.type === "chat_deleted") {
      closeChatView();
    }
    return;
  }
  if (ev.type === "title") {
    const item = sidebarChats.find((c) => c.id === ev.chat_id);
    if (item && !item.title_custom) { item.title = ev.title; if (state.board) renderNav(); }
    if (activeChatDetail && activeChatDetail.chat.id === ev.chat_id && !activeChatDetail.chat.title_custom) {
      activeChatDetail.chat.title = ev.title;
      $("#chat-title").textContent = ev.title;
    }
    return;
  }
  if (ev.type === "run_started") {
    loadChatsList();
    loadRuns();
    if (state.chatId === ev.chat_id) refreshActiveChat(false);
    return;
  }
  if (state.chatId === ev.chat_id && activeChatDetail) {
    const nearBottom = isChatScrolledNearBottom();
    if (!activeChatDetail.run) {
      activeChatDetail.run = {
        id: ev.run_id || 0,
        chat_id: ev.chat_id,
        agent: activeChatDetail.chat.agent,
        state: "running",
        doing: tr("starting"),
        streaming_body: "",
        streaming_steps: [],
        questions: [],
        seconds: 0,
      };
    }
    if (ev.type === "delta") {
      activeChatDetail.run.streaming_body = (activeChatDetail.run.streaming_body || "") + (ev.text || "");
      paintChatLive();
      if (nearBottom) scrollChatToBottom(true);
      return;
    }
    if (ev.type === "step" && ev.step) {
      const list = activeChatDetail.run.streaming_steps || [];
      const idx = list.findIndex((s) => s.id === ev.step.id);
      if (idx >= 0) list[idx] = ev.step;
      else list.push(ev.step);
      activeChatDetail.run.streaming_steps = list;
      activeChatDetail.run.doing = ev.step.label;
      paintChatLive();
      if (nearBottom) scrollChatToBottom(true);
      return;
    }
    if (ev.type === "question" && ev.question) {
      const qs = activeChatDetail.run.questions || [];
      qs.push(ev.question);
      activeChatDetail.run.questions = qs;
      paintChatLive();
      scrollChatToBottom(true);
      loadChatsList();
      loadRuns();
      return;
    }
  }
  if (ev.type === "question") {
    loadChatsList();
    loadRuns();
    return;
  }
  if (ev.type === "done" || ev.type === "error" || ev.type === "stopped" || ev.type === "message_posted") {
    loadChatsList();
    loadRuns();
    loadBoard();
    if (state.task) refreshTask();
    if (state.chatId === ev.chat_id) refreshActiveChat(true);
  }
}

async function startProjectChat(project, board = state.on) {
  const shared = board === "shared";
  if (!folders[project]) {
    return chooseRepo(project, { then: () => startProjectChat(project, board) });
  }
  const preferredAgent = agents.includes("gemini") ? "gemini" : agents[0];
  try {
    const detail = await api("POST", "/chats", { project, shared, agent: preferredAgent, new: true }, "local");
    await loadChatsList();
    await openChatView(detail.chat.id, board, project, detail);
    $("#chat-input").focus();
  } catch (e) { toast(e.message); }
}

async function openChatView(chatId, board = state.on, project = state.project, preloaded = null) {
  if (board !== state.on || (project && project !== state.project)) {
    state.chatId = chatId;
    setProject(project || state.project, board, true);
  } else {
    state.chatId = chatId;
    updateHash();
    syncMainVisibility();
    if (state.board) renderNav();
  }
  chatDiffOpen = false;
  $("#chat-diff-box").hidden = true;
  $("#chat-input").value = chatDrafts.get(chatId) || "";
  chatPending = [];
  renderChatPending();
  fit($("#chat-input"));
  if (preloaded && preloaded.chat?.id === chatId) {
    activeChatDetail = preloaded;
    paintChatDetail(true);
  } else {
    await refreshActiveChat(true);
  }
}

function closeChatView() {
  if (!state.chatId) return;
  state.chatId = null;
  activeChatDetail = null;
  updateHash();
  syncMainVisibility();
  if (state.board) render();
}

async function refreshActiveChat(scrollBottom = false) {
  const id = state.chatId;
  if (!id) return;
  try {
    const detail = await api("GET", `/chats/${encodeURIComponent(id)}`, null, "local");
    if (state.chatId !== id) return;
    activeChatDetail = detail;
    paintChatDetail(scrollBottom);
  } catch (e) {
    if (state.chatId === id) {
      toast(e.message);
      closeChatView();
    }
  }
}

function paintChatDetail(scrollBottom = false) {
  if (!activeChatDetail) return;
  const { chat, messages, changes: diffFiles = [] } = activeChatDetail;
  const proj = projectsOf(state.on).find((p) => p.slug === chat.project);
  $("#chat-project-name").textContent = proj ? proj.name : chat.project;
  $("#chat-title").textContent = chat.title;

  const ticketBtn = $("#chat-ticket-btn");
  if (chat.task_key) {
    const num = Number(chat.task_key.split("#")[1]);
    ticketBtn.hidden = false;
    ticketBtn.replaceChildren(icon("board"), el("span", { class: "mono" }, "#" + num));
    ticketBtn.title = tr("View ticket {0}", chat.task_key);
    ticketBtn.onclick = () => {
      if (state.task === num) closeTask();
      else openTask(num);
    };
  } else {
    ticketBtn.hidden = true;
  }

  $("#chat-repo-label").textContent = folderName(chat.folder);
  $("#chat-repo-btn").title = `${chat.folder} — ${tr("Click to open in VS Code")}`;

  const diffBtn = $("#chat-diff-btn");
  if (diffFiles.length) {
    diffBtn.hidden = false;
    diffBtn.classList.add("has-changes");
    diffBtn.replaceChildren(icon("code"), diffFiles.length === 1 ? tr("1 file changed") : tr("{0} files changed", diffFiles.length));
    if (chatDiffOpen) renderChatDiffDrawer();
  } else {
    diffBtn.hidden = true;
    $("#chat-diff-box").hidden = true;
  }

  // Controls bar: agent, model, mode
  const agentSel = $("#chat-agent");
  agentSel.replaceChildren(...agents.map((a) => el("option", { value: a }, AGENT_NAMES[a] || a)));
  agentSel.value = chat.agent;
  const defaultModel = agentDefaults[chat.agent]?.model || "";
  populateModelSelect($("#chat-model"), chat.agent, chat.model || defaultModel);
  $("#chat-mode").value = chat.mode || "auto";

  // Messages transcript
  const container = $("#chat-messages");
  if (!messages.length && !activeChatDetail.run) {
    const starters = chat.task_key
      ? [
          { label: tr("Work on {0}", chat.task_key), send: () => triggerTicketTurn(chat, "work") },
          { label: tr("Create a plan first"), send: () => sendQuickChatPrompt(tr("Read ticket {0} with get_task and propose a step-by-step plan before making edits.", chat.task_key), "plan") },
          { label: tr("Refine ticket"), send: () => triggerTicketTurn(chat, "refine") },
        ]
      : [
          { label: tr("Summarize recent changes"), send: () => sendQuickChatPrompt("Summarize the recent git commits and current status of this repository.") },
          { label: tr("Pick next ticket"), send: () => sendQuickChatPrompt(`Check the open todo tasks for project ${chat.project} using list_tasks and recommend what to tackle next.`) },
        ];
    container.replaceChildren(
      el("div", { class: "chat-empty" },
        el("h2", {}, chat.title),
        el("p", {}, tr("Workfolder: {0}", chat.folder)),
        el("div", { class: "starters" }, ...starters.map((s) =>
          el("button", { type: "button", class: "starter", onclick: s.send }, s.label)))));
  } else {
    container.replaceChildren(...messages.map((m) => renderChatMessage(chat, m)));
  }

  paintChatLive();
  loadChatTask();
  if (scrollBottom) scrollChatToBottom(true);
}

function renderStepsDisclosure(steps, isLive) {
  if (!steps || !steps.length) return null;
  const last = steps[steps.length - 1];
  const summaryLabel = isLive
    ? `${last.label} (${plural(steps.length, "step")})`
    : `${plural(steps.length, "step")} · ${steps.slice(0, 3).map((s) => s.label).join(", ")}${steps.length > 3 ? "…" : ""}`;
  return el("details", { class: "chat-steps", open: isLive ? "" : null },
    el("summary", {}, icon("terminal"), el("span", {}, summaryLabel)),
    el("div", { class: "step-list" }, ...steps.map((s) =>
      el("div", { class: "step-row " + (s.status || "completed") },
        el("span", { class: "step-dot" }),
        el("span", {}, s.label)))));
}

function renderChatMessage(chat, m) {
  if (m.role === "system") {
    const sys = el("div", { class: "chat-sys md" });
    sys.innerHTML = markdown(m.body);
    return sys;
  }
  const mine = m.role === "user" || m.author === "me";
  const by = mine ? { id: "me", name: tr("You") } : writer(m.author);
  const body = el("div", { class: "md" });
  body.innerHTML = markdown(m.body || "");
  markMentions(body);

  const actions = !mine ? el("div", { class: "msg-actions" },
    el("button", { type: "button", class: "msg-btn", title: tr("Copy response"), onclick: () => copyKey(m.body) },
      icon("copy"), tr("Copy")),
    chat.task_key ? el("button", {
      type: "button",
      class: "msg-btn" + (m.posted_to_task ? " posted" : ""),
      disabled: m.posted_to_task,
      title: m.posted_to_task ? tr("Posted to {0}", chat.task_key) : tr("Post as comment on {0}", chat.task_key),
      onclick: () => postMessageToTicket(chat.id, m.id),
    }, icon(m.posted_to_task ? "check" : "comment"), m.posted_to_task ? tr("Posted") : tr("Post to ticket")) : null
  ) : null;

  return el("div", { class: `comment by-${by.id}` + (mine ? " mine" : ""), "data-msg": m.id },
    avatar(by),
    el("div", { class: "who" }, el("b", {}, by.name), timeEl(m.created_at), actions),
    !mine ? renderStepsDisclosure(m.steps, false) : null,
    m.body ? el("div", { class: "said" }, body) : null,
    m.images?.length ? el("div", { class: "thumbs" }, m.images.map((f) => localThumb(f))) : null);
}

function paintChatLive() {
  const box = $("#chat-live");
  const run = activeChatDetail?.run;
  const running = run && run.state === "running";
  $("#chat-stop").hidden = !running;
  $("#chat-send").hidden = Boolean(running);
  paintReview();
  if (!run) {
    box.replaceChildren();
    return;
  }
  const by = writer(run.agent);
  if (run.state === "failed") {
    const retry = () => {
      const chat = activeChatDetail.chat;
      if (chat.task_key && run.why && run.why !== "chat") {
        triggerTicketTurn(chat, run.why);
        return;
      }
      const lastUser = [...(activeChatDetail.messages || [])].reverse().find((m) => m.role === "user" && m.body);
      if (lastUser) sendQuickChatPrompt(lastUser.body);
      else if (chat.task_key) triggerTicketTurn(chat, "refine");
    };
    box.replaceChildren(
      el("div", { class: "run failed by-" + by.id },
        avatar(by),
        el("span", { class: "says" }, el("b", {}, by.name), " ", run.error || tr("Run failed")),
        el("button", { type: "button", class: "btn primary", onclick: retry }, tr("Try again")),
        el("button", { type: "button", class: "btn", onclick: () => stopChatRun(activeChatDetail.chat.id) }, tr("Dismiss"))));
    return;
  }
  const bodyNode = run.streaming_body
    ? (() => { const d = el("div", { class: "md" }); d.innerHTML = markdown(run.streaming_body); return el("div", { class: "said" }, d); })()
    : null;
  const qCards = (run.questions || []).map((q) => chatQuestionBox(activeChatDetail.chat.id, run.agent, q));
  box.replaceChildren(
    el("div", { class: `comment by-${by.id}` },
      avatar(by),
      el("div", { class: "who" },
        el("b", {}, by.name),
        el("span", { class: "pulse", style: "background:#2f9e44;animation:pulse 1.4s infinite" }),
        el("span", {}, run.questions?.length ? tr("waits for your answer") : (run.doing || tr("thinking…")))),
      renderStepsDisclosure(run.streaming_steps, true),
      bodyNode,
      ...(qCards.length ? [el("div", { class: "asking by-" + by.id }, ...qCards)] : [])));
}

function chatQuestionBox(chatId, agent, q) {
  const title = {
    Bash: "wants to run", PowerShell: "wants to run", run_command: "wants to run",
    Edit: "wants to edit", edit_file: "wants to edit",
    Write: "wants to write", write_file: "wants to write",
    Read: "wants to read", read_file: "wants to read",
  }[q.tool];
  const answer = (allow, always = false) => async (e) => {
    e.currentTarget.closest(".question").querySelectorAll("button").forEach((b) => { b.disabled = true; });
    try {
      await api("POST", `/chats/${encodeURIComponent(chatId)}/answer`, { question: q.id, allow, always }, "local");
      if (activeChatDetail?.run) {
        activeChatDetail.run.questions = (activeChatDetail.run.questions || []).filter((x) => x.id !== q.id);
        paintChatLive();
      }
    } catch (err) { toast(err.message); }
    loadChatsList();
    loadRuns();
  };
  const button = (label, cls, onclick, hint) => el("button", { type: "button", class: "btn " + cls, title: hint || null, onclick }, label);
  return el("div", { class: "question", role: "group", "aria-label": tr("{0} asks you", AGENT_NAMES[agent]) },
    el("div", { class: "asks" }, el("b", {}, AGENT_NAMES[agent]), " ", title ? tr(title) : tr("wants to use {0}", q.tool)),
    el("pre", {}, q.what), q.about ? el("div", { class: "about" }, q.about) : null,
    el("div", { class: "answers" }, button(tr("Allow"), "primary", answer(true)),
      q.always ? button(tr("Always allow"), "", answer(true, true), tr("Allows this in this session/repo: {0}", q.always)) : null,
      button(tr("Deny"), "", answer(false))));
}

async function postMessageToTicket(chatId, messageId) {
  try {
    await api("POST", `/chats/${encodeURIComponent(chatId)}/post-comment`, { message_id: messageId }, "local");
    toast(tr("Posted to ticket"));
    await refreshActiveChat(false);
    if (state.task) refreshTask();
    loadBoard();
  } catch (e) { toast(e.message); }
}

async function stopChatRun(chatId) {
  try { await api("POST", `/chats/${encodeURIComponent(chatId)}/stop`, null, "local"); } catch (e) { toast(e.message); }
  setTimeout(() => { refreshActiveChat(false); loadChatsList(); loadRuns(); }, 250);
}

async function triggerTicketTurn(chat, why) {
  try {
    const detail = await api("POST", "/chats", {
      project: chat.project,
      shared: chat.shared,
      task_key: chat.task_key,
      agent: chat.agent,
      model: $("#chat-model").value || null,
      mode: $("#chat-mode").value || chat.mode,
      why,
    }, "local");
    activeChatDetail = detail;
    paintChatDetail(true);
    loadChatsList();
    loadRuns();
  } catch (e) { toast(e.message); }
}

async function sendQuickChatPrompt(text, modeOverride = null) {
  if (!activeChatDetail) return;
  if (modeOverride) $("#chat-mode").value = modeOverride;
  $("#chat-input").value = text;
  $("#chat-send").disabled = false;
  $("#chat-form").requestSubmit();
}

function localThumb(file, onRemove) {
  const url = `./images/${file}`;
  return el("div", { class: "thumb" },
    el("a", { href: url, target: "_blank", rel: "noopener" }, el("img", { src: url, alt: tr("Attached image") })),
    onRemove ? el("button", { type: "button", class: "remove-image", title: tr("Remove image"), "aria-label": tr("Remove image"), onclick: onRemove }, icon("close")) : null);
}

function renderChatPending() {
  $("#chat-pending").replaceChildren(...chatPending.map((file, i) => localThumb(file, () => { chatPending.splice(i, 1); renderChatPending(); })));
  $("#chat-send").disabled = !$("#chat-input").value.trim() && !chatPending.length;
}

async function attachChatImages(files) {
  for (const image of files) {
    try {
      const saved = await api("POST", "/images", image, "local");
      chatPending.push(saved.file);
      renderChatPending();
    } catch (e) { toast(e.message); }
  }
}

function renderChatDiffDrawer() {
  const box = $("#chat-diff-box");
  if (!activeChatDetail || !activeChatDetail.changes?.length || !chatDiffOpen) {
    box.hidden = true;
    return;
  }
  const target = activeChatDetail.chat.task_key || `chat:${activeChatDetail.chat.id}`;
  box.hidden = false;
  box.replaceChildren(changesBox({ task: target, files: activeChatDetail.changes }));
}

function toggleChatMenu(c, button, board = state.on) {
  const menuKey = "$chat:" + c.id;
  if (!toggleMenu(menuKey)) return;
  button.closest(".chat-item")?.classList.add("menu-open");
  const item = (ic, label, onclick, cls = "") => el("button", { type: "button", class: cls, onclick: () => { closeMenu(); onclick(); } }, icon(ic), label);
  const menu = el("div", { class: "menu", role: "menu", tabindex: "-1" },
    c.task_key ? item("board", tr("Open ticket {0}", c.task_key), () => {
      const num = Number(c.task_key.split("#")[1]);
      if (state.on !== board || state.project !== c.project) setProject(c.project, board, Boolean(state.chatId));
      openTask(num);
    }) : null,
    item("rename", tr("Rename chat"), () => startChatRename(c)),
    item("plus", tr("New chat in {0}", c.project), () => startProjectChat(c.project, board)),
    item("archive", tr("Archive chat"), async () => {
      try {
        await api("PATCH", `/chats/${encodeURIComponent(c.id)}`, { archived: true }, "local");
        if (state.chatId === c.id) closeChatView();
        loadChatsList();
      } catch (e) { toast(e.message); }
    }),
    item("trash", tr("Delete chat"), async () => {
      if (!(await ask(tr("Delete chat \"{0}\"? Its message history in Kanzo will be removed.", c.title)))) return;
      try {
        await api("DELETE", `/chats/${encodeURIComponent(c.id)}`, null, "local");
        if (state.chatId === c.id) closeChatView();
        loadChatsList();
      } catch (e) { toast(e.message); }
    }, "danger"));
  document.body.append(menu);
  const r = button.getBoundingClientRect();
  const below = r.bottom + 4 + menu.offsetHeight <= innerHeight;
  menu.style.top = `${below ? r.bottom + 4 : Math.max(8, r.top - 4 - menu.offsetHeight)}px`;
  menu.style.left = `${Math.max(8, Math.min(r.left, innerWidth - menu.offsetWidth - 8))}px`;
  menu.focus();
}

function startChatRename(c) {
  const input = el("input", { class: "field", "aria-label": tr("Rename chat"), spellcheck: "false", autocomplete: "off" });
  input.value = c.title;
  renamingChat = { id: c.id, input };
  let finished = false;
  const finish = async (save) => {
    if (finished) return;
    finished = true;
    const title = input.value.trim();
    renamingChat = null;
    if (save && title && title !== c.title) {
      try {
        await api("PATCH", `/chats/${encodeURIComponent(c.id)}`, { title }, "local");
        if (activeChatDetail?.chat.id === c.id) {
          activeChatDetail.chat.title = title;
          activeChatDetail.chat.title_custom = true;
          $("#chat-title").textContent = title;
        }
      } catch (e) { toast(e.message); }
    }
    await loadChatsList();
    if (state.board) renderNav();
  };
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") { e.preventDefault(); finish(true); }
    else if (e.key === "Escape") { e.stopPropagation(); finish(false); }
  });
  input.addEventListener("blur", () => finish(true));
  if (state.board) renderNav();
  input.focus();
  input.select();
}

$("#chat-back").addEventListener("click", closeChatView);
$("#chat-repo-btn").addEventListener("click", () => {
  if (!activeChatDetail) return;
  const target = activeChatDetail.chat.task_key || `chat:${activeChatDetail.chat.id}`;
  openCode(target);
});
$("#chat-diff-btn").addEventListener("click", () => {
  chatDiffOpen = !chatDiffOpen;
  renderChatDiffDrawer();
});
$("#chat-more-btn").addEventListener("click", (e) => {
  if (activeChatDetail) toggleChatMenu(activeChatDetail.chat, e.currentTarget, state.on);
});
$("#chat-view").addEventListener("click", async (e) => {
  const link = e.target.closest('a[href^="file:///"]');
  if (!link) return;
  e.preventDefault();
  try {
    const path = decodeURIComponent(link.getAttribute("href").slice(7)).replace(/^\/([a-zA-Z]:)/, "$1");
    await api("POST", "/open", { path }, "local");
  } catch (err) { toast(err.message); }
});

$("#chat-agent").addEventListener("change", async (e) => {
  const agent = e.target.value;
  const defModel = agentDefaults[agent]?.model || "";
  populateModelSelect($("#chat-model"), agent, defModel);
  if (!activeChatDetail) return;
  try {
    const res = await api("PATCH", `/chats/${encodeURIComponent(activeChatDetail.chat.id)}`, {
      agent,
      model: $("#chat-model").value,
    }, "local");
    activeChatDetail.chat = res.chat;
    loadChatsList();
  } catch (err) { toast(err.message); }
});
$("#chat-model").addEventListener("change", async (e) => {
  if (!activeChatDetail) return;
  try {
    const res = await api("PATCH", `/chats/${encodeURIComponent(activeChatDetail.chat.id)}`, { model: e.target.value }, "local");
    activeChatDetail.chat = res.chat;
  } catch (err) { toast(err.message); }
});
$("#chat-mode").addEventListener("change", async (e) => {
  if (!activeChatDetail) return;
  try {
    const res = await api("PATCH", `/chats/${encodeURIComponent(activeChatDetail.chat.id)}`, { mode: e.target.value }, "local");
    activeChatDetail.chat = res.chat;
  } catch (err) { toast(err.message); }
});
$("#chat-attach").addEventListener("click", () => $("#chat-file-input").click());
$("#chat-file-input").addEventListener("change", (e) => {
  const files = [...(e.target.files || [])].filter((f) => f.type.startsWith("image/"));
  e.target.value = "";
  if (files.length) attachChatImages(files);
});
$("#chat-stop").addEventListener("click", () => { if (activeChatDetail) stopChatRun(activeChatDetail.chat.id); });

$("#chat-input").addEventListener("input", (e) => {
  if (state.chatId) {
    if (e.target.value) chatDrafts.set(state.chatId, e.target.value);
    else chatDrafts.delete(state.chatId);
  }
  $("#chat-send").disabled = !e.target.value.trim() && !chatPending.length;
  fit(e.target);
});
$("#chat-input").addEventListener("paste", (e) => {
  const imgs = imagesIn(e.clipboardData);
  if (!imgs.length) return;
  e.preventDefault();
  attachChatImages(imgs);
});
$("#chat-form").addEventListener("dragover", (e) => {
  if (!e.dataTransfer || ![...e.dataTransfer.types].includes("Files")) return;
  e.preventDefault();
  $("#chat-form").classList.add("dropping");
});
$("#chat-form").addEventListener("dragleave", (e) => {
  if (!$("#chat-form").contains(e.relatedTarget)) $("#chat-form").classList.remove("dropping");
});
$("#chat-form").addEventListener("drop", (e) => {
  $("#chat-form").classList.remove("dropping");
  const imgs = imagesIn(e.dataTransfer);
  if (!imgs.length) return;
  e.preventDefault();
  attachChatImages(imgs);
});
$("#chat-input").addEventListener("keydown", (e) => {
  if (e.key !== "Enter" || e.shiftKey || e.isComposing || e.defaultPrevented) return;
  if (!e.metaKey && !e.ctrlKey && matchMedia("(pointer: coarse)").matches) return;
  e.preventDefault();
  if (!e.repeat) $("#chat-form").requestSubmit();
});
// Whether the message got there.
async function sendChat({ body, images = [], mode, changes = false }) {
  if (chatSending || !activeChatDetail) return false;
  chatSending = true;
  const chatId = activeChatDetail.chat.id, task = chatTask;
  const model = $("#chat-model").value;
  let moved = false;
  try {
    // Before the agent starts: its move back to review is what posts its answer to the task.
    if (changes) {
      await api("PATCH", `/tasks/${task.id}`, { status: "doing" });
      moved = true;
    }
    const detail = await api("POST", `/chats/${encodeURIComponent(chatId)}/messages`, { body, images, model, mode, changes }, "local");
    if (changes) chatChanging = null;
    if (state.chatId === chatId) {
      activeChatDetail = detail;
      paintChatDetail(true);
    }
    loadChatsList();
    loadRuns();
    if (changes) loadBoard();
    return true;
  } catch (err) {
    toast(err.message);
    if (moved) await api("PATCH", `/tasks/${task.id}`, { status: "review" }).catch(() => {});
    return false;
  } finally {
    chatSending = false;
  }
}

// The open chat's task, as the board has it, and what the user does with it in review.
let chatTask = null, chatChanging = null, chatChecking = false, reviewShown = "";
const chatTaskIs = (status) => Boolean(chatTask && activeChatDetail?.chat.task_key === key(chatTask) && chatTask.status === status);
const inReview = () => chatTaskIs("review");

async function loadChatTask() {
  const chat = activeChatDetail?.chat;
  if (!chat?.task_key) { chatTask = null; paintReview(); return; }
  let task = null;
  try { ({ task } = await api("GET", `/tasks/${chat.task_key.split("#")[1]}`)); } catch {}
  if (activeChatDetail?.chat.id !== chat.id) return;
  chatTask = task;
  paintReview();
}

// The ways on from review, above the message box, and that the task is done once it is.
function paintReview() {
  const box = $("#chat-review");
  const done = chatTaskIs("done");
  const show = done || (inReview() && activeChatDetail.run?.state !== "running");
  const changing = show && !done && chatChanging === activeChatDetail.chat.id;
  const now = JSON.stringify(show && [key(chatTask), done, chatTask.url, chatTask.human, changing, chatChecking]);
  // Redrawing would take the focus from a button.
  if (now === reviewShown) return;
  reviewShown = now;
  box.hidden = !show;
  $("#chat-input").placeholder = changing ? tr("What should change?") : tr("Message agent… (Enter to send, Shift+Enter for new line)");
  if (!show) { box.replaceChildren(); return; }
  const button = (label, title, onclick, attrs = {}) => el("button", { type: "button", class: "btn", title, onclick, ...attrs }, label);
  const link = /^https?:\/\//i.test(chatTask.url || "") ? chatTask.url : null;
  const says = el("span", { class: "says" }, ...(done ? [statusIcon("done")] : []),
    tr(done ? "{0} is done" : "{0} is ready for your review", key(chatTask)),
    ...(link ? [" · ", el("a", { href: link, target: "_blank", rel: "noopener" }, tr("Open its link"))] : []));
  if (done) { box.replaceChildren(says); return; }
  box.replaceChildren(says,
    // An agent only reads a task that is the user's own.
    ...(chatTask.human ? [] : [
      button(tr("Request changes"), tr("Write what should change. Sending it moves the task back to doing"), requestChanges, { "aria-pressed": String(changing) }),
      button(link ? tr("Commit & push") : tr("Commit & open PR"), tr("Asks the agent to commit this task's work and push it, for a pull request"), commitWork),
    ]),
    button(chatChecking ? tr("Checking…") : tr("Mark done"), tr("Checks that the work is committed and merged, then moves the task to done"), markDone,
      { class: "btn primary", disabled: chatChecking }));
}

function requestChanges() {
  chatChanging = chatChanging === activeChatDetail.chat.id ? null : activeChatDetail.chat.id;
  paintReview();
  $("#chat-input").focus();
}

function commitWork() {
  const k = key(chatTask);
  const body = [
    `I reviewed the work on ${k} and it's good. Commit it and put it up for a pull request:`,
    "",
    "- Follow this repo's own rules for branches, commits, pull requests and the branch they go into.",
    `- Commit only what belongs to ${k}, in commits that each make sense alone. If the default branch is checked out, make a branch first.`,
    "- Push the branch. Open a pull request, or if it has one, update that.",
    "- If the branch has other tasks' work that isn't merged yet, name those tasks in the description.",
    `- Put the pull request's link in the url of ${k} with update_task, and leave the task in review.`,
    "- If you can't open one from here, give me the link where I can create it.",
    "- Don't merge it.",
    ...((extraFolders[activeChatDetail.chat.project] || []).length
      ? ["- If the task also changed one of the project's other folders, commit that there too, and ask me before you push it."] : []),
  ].join("\n");
  // In plan mode it could do none of this.
  const mode = $("#chat-mode").value;
  chatChanging = null;
  sendChat({ body, mode: mode === "plan" ? "default" : mode });
}

async function markDone() {
  const chatId = activeChatDetail.chat.id, task = chatTask, k = key(task), board = state.on;
  chatChecking = true;
  paintReview();
  const warnings = [];
  try {
    const { left: repos } = await api("GET", `/chats/${encodeURIComponent(chatId)}/left`, null, "local");
    for (const left of repos) {
      const where = left.repo ? left.repo + ": " : "";
      if (left.uncommitted) warnings.push(where + tr("{0} with uncommitted changes on {1}.", plural(left.uncommitted, "file"), left.branch || "HEAD"));
      if (left.unmerged) warnings.push(where + tr("{0} has work that isn't in {1} yet.", left.branch || "HEAD", left.bases.join(tr(" or ")))
        + (left.fresh ? "" : " " + tr("The remote couldn't be reached, so this may be out of date.")));
    }
  } catch (e) { warnings.push(tr("The repo couldn't be checked: {0}", e.message)); }
  chatChecking = false;
  paintReview();
  // The user went elsewhere meanwhile: ask nothing about a task they no longer look at.
  if (state.chatId !== chatId || state.on !== board) return;
  if (warnings.length && !(await ask([...warnings, "", tr("Mark {0} done anyway?", k)].join("\n"), { yes: tr("Mark done") }))) return;
  try {
    await api("PATCH", `/tasks/${task.id}`, { status: "done" }, board);
    toast(tr("{0} is done", k));
  } catch (e) { toast(e.message); }
  loadBoard();
  if (state.task === task.id) refreshTask();
}

$("#chat-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  if (chatSending || !activeChatDetail) return;
  const body = $("#chat-input").value.trim();
  if (!body && !chatPending.length) return;
  const chatId = activeChatDetail.chat.id;
  const imgs = [...chatPending];
  const mode = $("#chat-mode").value;
  // A plan changes nothing yet, so the task stays in review until the changes are asked for.
  const changes = chatChanging === chatId && inReview() && mode !== "plan";
  $("#chat-input").value = "";
  chatDrafts.delete(chatId);
  chatPending = [];
  renderChatPending();
  fit($("#chat-input"));
  if (await sendChat({ body, images: imgs, mode, changes })) return;
  if (state.chatId !== chatId) { chatDrafts.set(chatId, body); return; }
  $("#chat-input").value = body;
  chatPending = imgs;
  renderChatPending();
  fit($("#chat-input"));
});

loadAgents();

// Agents answering on tasks from this computer, and the chats they have here. See src/runs.rs.
let runs = [], chats = [], changes = [], runsShown = "";
const onBoard = (r) => r.shared === (state.on === "shared");
const mentioned = (text) => agents.filter((a) => new RegExp(`(^|[^\\w@/.\`-])@${a}(?![\\w-])`, "i").test(text));

async function loadRuns() {
  if (!agents.length) return;
  const before = runs;
  try { ({ runs, chats, changes = [] } = await api("GET", "/agents/runs", null, "local")); } catch { return; }
  for (const r of runs) {
    const label = r.task || r.project;
    const watching = (state.chatId && state.chatId === r.chat_id) || (panelTask && onBoard(r) && key(panelTask) === r.task);
    if (r.questions?.length && !before.find((b) => b.id === r.id)?.questions?.length && !watching) {
      toast(tr("{0} asks you something on {1}", AGENT_NAMES[r.agent], label));
    }
  }
  for (const r of before) {
    const label = r.task || r.project;
    const watching = (state.chatId && state.chatId === r.chat_id) || (panelTask && onBoard(r) && key(panelTask) === r.task);
    if (r.state === "running" && !r.stopped && !runs.some((n) => n.id === r.id) && !watching) {
      toast(tr("{0} answered on {1}", AGENT_NAMES[r.agent], label));
    }
  }
  paintRuns();
}

const lasted = (s) => `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;

function paintRuns() {
  document.querySelectorAll(".card .run-chip").forEach((c) => c.remove());
  for (const r of runs.filter((x) => onBoard(x) && x.task)) {
    const card = document.querySelector(`.card[data-id="${r.task.split("#")[1]}"]`);
    const asks = r.questions?.length > 0;
    const words = asks ? "{0} asks you" : { queued: "{0} is next", running: "{0} is working", failed: "{0} stopped" }[r.state];
    card?.querySelector(".head").after(el("div", { class: "run-chip " + (asks ? "asks" : r.state) }, el("span", { class: "pulse" }), tr(words, AGENT_NAMES[r.agent])));
  }
  const mine = panelTask ? runs.filter((r) => onBoard(r) && r.task === key(panelTask)) : [];
  const taskChats = panelTask ? sidebarChats.filter((c) => !c.archived && c.shared === (state.on === "shared") && c.task_key === key(panelTask)) : [];
  const talks = panelTask ? chatsOn(key(panelTask)).filter((c) => c.resumes && !mine.some((r) => r.agent === c.agent && r.state === "running")) : [];
  const changed = panelTask && changes.find((c) => onBoard(c) && c.task === key(panelTask) && c.files.length);
  const shown = JSON.stringify([panelTask && key(panelTask), mine.map((r) => [r.id, r.state, r.doing, r.questions?.map((q) => q.id)]), taskChats.map((c) => c.id), talks, changed]);
  if (shown !== runsShown) {
    runsShown = shown;
    $("#p-runs").replaceChildren(
      ...mine.map(runRow),
      ...(changed ? [changesBox(changed)] : []),
      el("div", { class: "opens" },
        ...taskChats.map((c) => el("button", { type: "button", class: "chat-open", onclick: () => { const cid = c.id, prj = c.project; closeTask(); openChatView(cid, state.on, prj); } },
          icon("comment"), tr("Open {0} chat", AGENT_NAMES[c.agent]))),
        ...talks.map((c) => el("button", { type: "button", class: "chat-open", onclick: () => openChat(c) },
          icon("terminal"), tr("Open {0} in a terminal", AGENT_NAMES[c.agent]))),
        taskChats.length || talks.length || changed ? el("button", { type: "button", class: "chat-open", onclick: () => openCode(key(panelTask)) },
          icon("code"), tr("Open the repo in VS Code")) : null));
  }
  for (const r of mine) {
    const time = $(`#p-runs [data-run="${r.id}"] .lasted`);
    if (time) time.textContent = lasted(r.seconds);
  }
}

// What an agent changed on a task. A click shows the file next to how it was before.
function changesBox({ task, files }) {
  const kinds = { new: tr("new"), edited: tr("edited"), deleted: tr("deleted") };
  return el("details", { class: "changes", open: files.length <= 12 ? "" : null },
    el("summary", {}, files.length === 1 ? tr("1 file changed") : tr("{0} files changed", files.length)),
    ...files.map((f) => el("button", { type: "button", title: tr("Compare in VS Code"), onclick: () => openCode(task, f.path, f.repo) },
      el("span", { class: "path" }, f.repo ? folderName(f.repo) + ": " + f.path : f.path), el("span", { class: "how " + f.how }, kinds[f.how]))));
}

async function openCode(task, file = null, repo = null) {
  try { await api("POST", "/agents/changes", { task, file, repo, shared: state.on === "shared" }, "local"); } catch (e) { toast(e.message); }
}

// Permission prompt inside the ticket slide-over panel.
function questionBox(r, q) {
  const title = {
    Bash: "wants to run", PowerShell: "wants to run", run_command: "wants to run",
    Edit: "wants to edit", edit_file: "wants to edit",
    Write: "wants to write", write_file: "wants to write",
    Read: "wants to read", read_file: "wants to read",
  }[q.tool];
  const answer = (allow, always = false) => async (e) => {
    e.currentTarget.closest(".question").querySelectorAll("button").forEach((b) => { b.disabled = true; });
    try { await api("POST", `/agents/runs/${r.id}/answer`, { question: q.id, allow, always }, "local"); } catch (err) { toast(err.message); }
    loadRuns();
  };
  const button = (label, cls, onclick, hint) => el("button", { type: "button", class: "btn " + cls, title: hint || null, onclick }, label);
  return el("div", { class: "question", role: "group", "aria-label": tr("{0} asks you", AGENT_NAMES[r.agent]) },
    el("div", { class: "asks" }, el("b", {}, AGENT_NAMES[r.agent]), " ", title ? tr(title) : tr("wants to use {0}", q.tool)),
    el("pre", {}, q.what), q.about ? el("div", { class: "about" }, q.about) : null,
    el("div", { class: "answers" }, button(tr("Allow"), "primary", answer(true)),
      q.always ? button(tr("Always allow"), "", answer(true, true), tr("Allows this in this repo from now on: {0}", q.always)) : null,
      button(tr("Deny"), "", answer(false))));
}

function runRow(r) {
  if (!r.questions?.length) return runLine(r);
  return el("div", { class: "asking by-" + writer(r.agent).id }, ...r.questions.map((q) => questionBox(r, q)), runLine(r));
}

function runLine(r) {
  const button = (label, onclick) => el("button", { type: "button", class: "btn", onclick }, label);
  const by = writer(r.agent), name = el("b", {}, by.name);
  if (r.state === "failed") {
    return el("div", { class: "run failed by-" + by.id, "data-run": r.id }, avatar(by), el("span", { class: "says" }, name, " ", r.error),
      r.task ? button(tr("Try again"), () => startRun(r.agent, r.task, r.why)) : null,
      button(tr("Dismiss"), () => stopRun(r)));
  }
  return el("div", { class: `run ${r.state} by-${by.id}`, "data-run": r.id }, avatar(by),
    el("span", { class: "says" }, name, " ", r.state === "queued" ? tr("waits for its turn") : r.questions?.length ? tr("waits for your answer") : r.doing),
    el("span", { class: "pulse" }), r.state === "running" ? el("span", { class: "lasted" }) : null,
    r.chat_id ? button(tr("Open chat"), () => { const cid = r.chat_id, prj = r.project; closeTask(); openChatView(cid, state.on, prj); }) : null,
    button(tr("Stop"), () => stopRun(r)));
}

async function startRun(agent, task, why, fresh = false, openView = false) {
  const project = task.split("#")[0];
  if (!folders[project]) return chooseRepo(project, { then: () => startRun(agent, task, why, fresh, openView) });
  try {
    const detail = await api("POST", "/agents/runs", { agent, task, why, new: fresh, shared: state.on === "shared" }, "local");
    await loadChatsList();
    loadRuns();
    if (openView && detail?.chat?.id) {
      closeTask();
      await openChatView(detail.chat.id, state.on, project, detail);
    }
  } catch (e) { toast(e.message); }
}

async function stopRun(r) {
  r.stopped = true;
  try { await api("DELETE", `/agents/runs/${r.id}`, null, "local"); } catch (e) { toast(e.message); }
  setTimeout(() => { loadRuns(); loadChatsList(); }, 300);
}

async function openChat({ agent, task, shared }) {
  try { await api("POST", "/agents/chat", { agent, task, shared }, "local"); } catch (e) { toast(e.message); }
}

const canHand = (t) => !t.human && !["done", "closed"].includes(t.status);

// On every card, but shown only once loadAgents finds agents.
function handButton(t) {
  if (!canHand(t)) return null;
  return el("button", { type: "button", class: "hand", title: tr("Hand to agent"), "aria-label": tr("Hand to agent"), "aria-haspopup": "menu",
                        onclick: (e) => { e.stopPropagation(); toggleHandMenu(e.currentTarget, t); } }, icon("terminal"));
}

// The chats agents have here on a task, the last one first.
const chatsOn = (task) => chats.filter((c) => onBoard(c) && c.task === task).sort((a, b) => b.at - a.at);

// The agents, the one that last worked on the task first, with whether its chat goes on.
function agentsFor(task) {
  const had = sidebarChats.filter((c) => !c.archived && c.shared === (state.on === "shared") && c.task_key === task);
  const last = had[0]?.agent;
  return [...agents].sort((a, b) => (b === last) - (a === last))
    .map((agent) => ({ agent, last: agent === last, resumes: had.some((c) => c.agent === agent) }));
}

function toggleHandMenu(button, t) {
  if (!toggleMenu(`$hand ${button.id || t.id}`)) return;
  const { project } = t, task = key(t), folder = folders[project];
  const item = (label, onclick) => el("button", { type: "button", role: "menuitem", onclick }, label);
  const menu = el("div", { class: "menu", role: "menu", "aria-label": tr("Hand to agent"), tabindex: "-1" },
    ...agentsFor(task).flatMap(({ agent, resumes }) => {
      const start = (fresh) => () => { closeMenu(); handTo(agent, task, t.status, fresh); };
      return resumes && t.status !== "refinement"
        ? [item(tr("{0}: open chat", AGENT_NAMES[agent]), () => {
            closeMenu();
            const existing = sidebarChats.find((c) => !c.archived && c.shared === (state.on === "shared") && c.task_key === task && c.agent === agent);
            if (existing) { closeTask(); openChatView(existing.id, state.on, project); }
            else handTo(agent, task, t.status, false);
          }),
          item(tr("{0}: continue work", AGENT_NAMES[agent]), start(false)),
          item(tr("{0}: new chat", AGENT_NAMES[agent]), start(true))]
        : [item(AGENT_NAMES[agent], start(false))];
    }),
    t.status !== "refinement" ? item(tr("Open in a terminal ({0})", AGENT_NAMES[agentsFor(task)[0]?.agent || "claude"]), () => {
      closeMenu();
      handTo(agentsFor(task)[0]?.agent || "claude", task, t.status, false, true);
    }) : null,
    el("div", { class: "label", title: folder || null }, folder ? tr("In {0}", folderName(folder)) : tr("No repo chosen for {0}", project)),
    item(folder ? tr("Change repo…") : tr("Choose repo…"), () => { closeMenu(); chooseRepo(project); }));
  document.body.append(menu);
  const r = button.getBoundingClientRect();
  const below = r.bottom + 4 + menu.offsetHeight <= innerHeight;
  menu.style.top = `${below ? r.bottom + 4 : Math.max(8, r.top - 4 - menu.offsetHeight)}px`;
  menu.style.left = `${Math.max(8, Math.min(r.left, innerWidth - menu.offsetWidth - 8))}px`;
  menu.querySelector("button")?.focus();
}

$("#p-hand").addEventListener("click", (e) => { if (panelTask) toggleHandMenu(e.currentTarget, panelTask); });

// Opens or starts the ticket's integrated chat in Kanzo (or opens a terminal when requested).
async function handTo(agent, task, status, fresh = false, terminal = false) {
  if (!terminal) {
    return startRun(agent, task, status === "refinement" ? "refine" : "work", fresh, true);
  }
  const project = task.split("#")[0], shared = state.on === "shared";
  if (!folders[project]) return chooseRepo(project, { then: () => handTo(agent, task, status, fresh, terminal) });
  try {
    await api("POST", "/agents", { agent, task, shared, new: fresh }, "local");
    toast(tr("{0} opens in a terminal with {1}", AGENT_NAMES[agent] || agent, task));
  } catch (e) { toast(e.message); }
  loadRuns();
}

// Which folder on this computer a project's agents open in. `then` runs once one is chosen. A
// project still being created has nowhere to save it yet, so `onPick` checks
// the folder instead, and returns what to do with it once the picker is closed.
let repoChoice = null;

async function chooseRepo(project, { then, onPick, title, current = folders[project] } = {}) {
  const choice = repoChoice = { project, then, onPick, current, repos: null, back: document.activeElement };
  $("#repo-title").textContent = title || tr("Repo for {0} on this computer", project);
  $("#repo-filter").placeholder = tr("Filter, or paste a folder's full path");
  $("#repo-filter").value = "";
  renderRepos();
  $("#repo-dialog").hidden = false;
  $("#repo-filter").focus();
  let repos = [];
  try { repos = await api("GET", "/agents/repo", null, "local"); } catch (e) { toast(e.message); }
  if (repoChoice !== choice) return;
  // The likely ones first: named like the project.
  const like = (p) => folderName(p).toLowerCase().includes(project.toLowerCase()) ? 0 : 1;
  choice.repos = repos.sort((a, b) => like(a) - like(b));
  renderRepos();
}

const isPath = (s) => /^["']?(~|\/|[a-z]:[\\/]|\\\\)/i.test(s);

function shownRepos() {
  const typed = $("#repo-filter").value.trim();
  if (isPath(typed)) return [typed];
  return (repoChoice?.repos || []).filter((p) => p.toLowerCase().includes(typed.toLowerCase()));
}

function renderRepos() {
  if (!repoChoice) return;
  const shown = shownRepos(), { current } = repoChoice;
  $("#repo-list").replaceChildren(...shown.map((p) => el("button", { type: "button", class: "result", onclick: () => pickRepo(p) },
    el("span", { class: "body" }, el("span", { class: "title" }, folderName(p)), el("span", { class: "desc" }, p)),
    p === current ? el("span", { class: "meta" }, icon("check")) : null)));
  if (!shown.length) {
    $("#repo-list").append(el("div", { class: "note" }, repoChoice.repos ? tr("No git repo found. Paste its folder's full path above.") : tr("Looking for git repos…")));
  }
}

async function saveFolder(project, folder) {
  try {
    const chosen = await api("PUT", "/agents/repo", { project, folder }, "local");
    folders[project] = chosen.folder;
    return true;
  } catch (e) { toast(e.message); return false; }
}

async function pickRepo(folder) {
  const choice = repoChoice, { project, then, onPick } = choice;
  if (onPick) {
    try {
      const use = await onPick(folder);
      if (repoChoice === choice) { closeRepos(); use(); }
    } catch (e) { toast(e.message); }
    return;
  }
  if (!await saveFolder(project, folder)) return;
  closeRepos();
  if (then) then();
  else toast(tr("Agents for {0} open in {1}", project, folderName(folders[project])));
}

function closeRepos() {
  const back = repoChoice?.onPick && repoChoice.back;
  repoChoice = null;
  $("#repo-dialog").hidden = true;
  // Back in the dialog under this one, where Escape and Enter go on working.
  if (back) back.focus();
}

$("#repo-filter").addEventListener("input", renderRepos);
$("#repo-filter").addEventListener("keydown", (e) => {
  const [first] = shownRepos();
  if (e.key === "Enter" && !e.isComposing && first) { e.preventDefault(); pickRepo(first); }
});

// Changed in place, so a button that has the focus keeps it.
function renderProjectPick(task) {
  let button = $("#p-project .project-pick");
  if (!button) {
    button = el("button", { type: "button", class: "tag project-pick", title: tr("Project"), "aria-haspopup": "menu",
                            "aria-expanded": "false", onclick: () => toggleProjectPick(button) });
    $("#p-project").replaceChildren(button);
  }
  button.setAttribute("aria-label", `${tr("Project")} ${task.project}`);
  button.replaceChildren(el("span", { class: "dot", style: `background:${projectColor(task.project)}` }), task.project);
}

function toggleProjectPick(button) {
  if (!panelTask || !toggleMenu(PROJECT_PICK_MENU)) return;
  button.setAttribute("aria-expanded", "true");
  const current = panelTask.project;
  const projects = (state.board ? state.board.projects : []).map((p) => ({ slug: p.slug, name: p.name }));
  if (!projects.some((p) => p.slug === current)) projects.push({ slug: current, name: current });
  const menu = el("div", { class: "menu", role: "menu", "aria-label": tr("Project"), tabindex: "-1" },
    ...projects.map((p) => el("button", { type: "button", role: "menuitemradio", "aria-checked": String(p.slug === current),
                                          onclick: () => pickTaskProject(p.slug) },
      el("span", { class: "dot", style: `background:${projectColor(p.slug)}` }),
      el("span", { class: "name" }, p.name),
      p.slug === current ? el("span", { class: "value" }, icon("check")) : null)));
  document.body.append(menu);
  const r = button.getBoundingClientRect();
  const below = r.bottom + 4 + menu.offsetHeight <= innerHeight;
  menu.style.top = `${below ? r.bottom + 4 : r.top - 4 - menu.offsetHeight}px`;
  menu.style.left = `${Math.max(8, Math.min(r.left, innerWidth - menu.offsetWidth - 8))}px`;
  menu.addEventListener("keydown", (e) => {
    if (!/^(ArrowDown|ArrowUp|Home|End)$/.test(e.key)) return;
    const items = [...menu.querySelectorAll("button")];
    if (!items.length) return;
    e.preventDefault();
    const i = items.indexOf(document.activeElement);
    const next = e.key === "Home" ? 0
      : e.key === "End" ? items.length - 1
      : i < 0 ? (e.key === "ArrowDown" ? 0 : items.length - 1)
      : (i + (e.key === "ArrowDown" ? 1 : -1) + items.length) % items.length;
    items[next].focus();
  });
  (menu.querySelector('[aria-checked="true"]') || menu).focus();
}

function pickTaskProject(slug) {
  closeMenu();
  // Back to the button, as Escape does, so a keyboard pick doesn't drop the focus.
  $("#p-project .project-pick")?.focus();
  // The task's project now, which an agent may have changed while the menu was open.
  if (!panelTask || slug === panelTask.project) return;
  localStorageSet("kanzo.newTaskProject", slug);
  patchTask({ project: slug });
}

function fit(t) {
  if (t.tagName !== "TEXTAREA") return;
  t.style.height = "auto";
  t.style.height = t.scrollHeight + "px";
}

async function patchTask(fields) {
  if (!panelTask) return;
  if (fresh === panelTask.id) fresh = null;
  try {
    await api("PATCH", `/tasks/${panelTask.id}`, fields);
    await refreshTask();
    loadBoard();
  } catch (e) { toast(e.message); refreshTask(); }
}

function cancelField(e, saved) {
  e.stopPropagation();
  if (fresh && fresh === state.task) { closeTask(); return; }
  e.target.value = saved;
  fit(e.target);
  e.target.blur();
}

// For writing worth keeping: Esc leaves the field, and leaving it saves. Closing a new task
// saves what was typed, and drops the task if nothing was.
function leaveField(e) {
  e.stopPropagation();
  if (fresh && fresh === state.task) closeTask();
  else e.target.blur();
}

// The installed app's window would open a link in the browser it runs in. The board opens it in the
// system's default one instead. In a tab, links stay in the browser the user chose for the board.
// While capturing, as a card's link keeps its click to itself.
function openInDefaultBrowser(e) {
  if (e.type === "auxclick" && e.button !== 1) return;
  const link = e.target.closest?.("a[target=_blank]");
  if (!link || !/^https?:$/.test(link.protocol) || !matchMedia("(display-mode: standalone)").matches) return;
  e.preventDefault();
  const url = link.href;
  // On another computer than the board's, only its own browser can open it.
  api("POST", "/open-link", { url }, "local").catch(() => window.open(url, "_blank", "noopener"));
}
document.addEventListener("click", openInDefaultBrowser, true);
document.addEventListener("auxclick", openInDefaultBrowser, true);

// A page can't open a file: link, so the board does, on the computer it runs on.
panel.addEventListener("click", async (e) => {
  const link = e.target.closest('a[href^="file:///"]');
  if (!link) return;
  e.preventDefault();
  try {
    const path = decodeURIComponent(link.getAttribute("href").slice(7)).replace(/^\/([a-zA-Z]:)/, "$1");
    await api("POST", "/open", { path }, "local");
  } catch (err) { toast(err.message); }
});

// "" is the default width. A drag saves and refits only when it ends: browsers send one move a frame.
function setPanelWidth(width, save) {
  panel.style.setProperty("--panel-width", width);
  if (!save) return;
  localStorageSet("kanzo.panelWidth", width);
  [$("#p-title"), $("#p-desc"), $("#p-comment")].forEach(fit);
}

setPanelWidth(localStorageGet("kanzo.panelWidth") || "");
$("#p-wide").addEventListener("click", () => setPanelWidth(panel.style.getPropertyValue("--panel-width") === "100vw" ? "" : "100vw", true));
$("#p-edge").addEventListener("dblclick", () => setPanelWidth("", true));
$("#p-edge").addEventListener("pointerdown", (down) => {
  const edge = down.target;
  edge.setPointerCapture(down.pointerId);
  edge.onpointermove = (e) => setPanelWidth(`${Math.max(360, innerWidth - e.clientX)}px`);
  edge.onpointerup = () => {
    edge.onpointermove = edge.onpointerup = null;
    setPanelWidth(panel.style.getPropertyValue("--panel-width"), true);
  };
});

$("#p-close").addEventListener("click", closeTask);
$("#p-key").addEventListener("click", () => { if (panelTask) copyKey(key(panelTask)); });
for (const field of [$("#p-title"), $("#p-desc")]) field.addEventListener("input", () => fit(field));

$("#p-title").addEventListener("keydown", (e) => {
  if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) { e.preventDefault(); closeTask(); }
  else if ((e.key === "Enter" || e.key === "Tab") && !e.shiftKey) { e.preventDefault(); editDesc(); }
  else if (e.key === "Escape") cancelField(e, panelTask ? panelTask.title : "");
});
$("#p-title").addEventListener("blur", (e) => {
  if (!panelTask) return;
  const v = e.target.value.trim();
  if (v && v !== panelTask.title) patchTask({ title: v });
  else { e.target.value = panelTask.title; fit(e.target); }
});

$("#p-desc").addEventListener("keydown", (e) => {
  if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) { e.preventDefault(); closeTask(); }
  else if (e.key === "Escape") leaveField(e);
});
$("#p-desc").addEventListener("blur", (e) => {
  if (panelTask && e.target.value.trim() !== panelTask.description) patchTask({ description: e.target.value });
  showDesc();
});

// Empty, the textarea stays, so its placeholder has something to click.
function showDesc() {
  const desc = $("#p-desc"), view = $("#p-desc-view");
  const editing = document.activeElement === desc || !desc.value.trim();
  desc.hidden = !editing;
  view.hidden = editing;
  // Hidden, it measured 0, as it does when the task before this one had a description.
  if (editing) fit(desc);
  else view.innerHTML = markdown(desc.value);
}

function editDesc() {
  const desc = $("#p-desc");
  $("#p-desc-view").hidden = true;
  desc.hidden = false;
  fit(desc);
  desc.focus();
}

// A click on a link opens it instead of editing.
$("#p-desc-view").addEventListener("mousedown", (e) => { if (e.target.closest("a")) e.preventDefault(); });
$("#p-desc-view").addEventListener("focus", editDesc);

$("#p-status").addEventListener("change", (e) => patchTask({ status: e.target.value }));
$("#p-refine").addEventListener("click", async () => {
  if (!panelTask) return;
  try {
    await api("POST", `/tasks/${panelTask.id}/refine`);
    await refreshTask();
    loadBoard();
  } catch (e) { toast(e.message); refreshTask(); }
});
$("#p-priority").addEventListener("change", (e) => patchTask({ priority: e.target.value }));
$("#p-human").addEventListener("change", (e) => patchTask({ human: e.target.checked }));

let pending = [];

function imagesIn(transfer) {
  if (!transfer) return [];
  const fromItems = transfer.items ? [...transfer.items].filter((i) => i.kind === "file").map((i) => i.getAsFile()) : [];
  return (fromItems.length ? fromItems : [...(transfer.files || [])]).filter((f) => f && f.type.startsWith("image/"));
}

async function uploadImage(image) {
  return (await api("POST", "/images", image)).file;
}

async function attachImages(images, toComment) {
  if (!panelTask) return;
  const task = panelTask.id;
  try {
    for (const image of images) {
      const file = await uploadImage(image);
      if (toComment) {
        pending.push(file);
        renderPending();
      } else {
        await api("POST", `/tasks/${task}/images`, { file });
        if (fresh === task) fresh = null;
      }
    }
    if (!toComment) refreshTask();
  } catch (err) { toast(err.message); }
}

function thumb(file, onRemove) {
  return el("div", { class: "thumb" },
    el("a", { href: `${base()}/images/${file}`, target: "_blank", rel: "noopener" }, el("img", { src: `${base()}/images/${file}`, alt: tr("Attached image") })),
    onRemove ? el("button", { type: "button", class: "remove-image", title: tr("Remove image"), "aria-label": tr("Remove image"), onclick: onRemove }, icon("close")) : null);
}

function renderPending() {
  $("#p-pending").replaceChildren(...pending.map((file, i) => thumb(file, () => { pending.splice(i, 1); renderPending(); })));
  $("#p-send").disabled = !$("#p-comment").value.trim() && !pending.length;
}

for (const field of [$("#p-title"), $("#p-desc"), $("#p-comment")]) {
  field.addEventListener("paste", (e) => {
    const images = imagesIn(e.clipboardData);
    if (!images.length) return;
    e.preventDefault();
    attachImages(images, field.id === "p-comment");
  });
}
for (const [zone, toComment] of [[$("#p-desc").closest(".section"), false], [$("#p-comment-form"), true]]) {
  zone.addEventListener("dragover", (e) => {
    if (!e.dataTransfer || ![...e.dataTransfer.types].includes("Files")) return;
    e.preventDefault();
    zone.classList.add("dropping");
  });
  zone.addEventListener("dragleave", (e) => { if (!zone.contains(e.relatedTarget)) zone.classList.remove("dropping"); });
  zone.addEventListener("drop", (e) => {
    zone.classList.remove("dropping");
    const images = imagesIn(e.dataTransfer);
    if (!images.length) return;
    e.preventDefault();
    attachImages(images, toComment);
  });
}

const cleanTags = (text) => [...new Set(text.split(",").map((t) => t.trim().replace(/\s+/g, " ").toLowerCase()).filter(Boolean))];
$("#p-tags").addEventListener("keydown", (e) => {
  if (e.key === "Enter") { e.preventDefault(); e.target.blur(); }
  else if (e.key === "Escape") leaveField(e);
});
$("#p-tags").addEventListener("blur", (e) => {
  if (!panelTask) return;
  const tags = cleanTags(e.target.value);
  if (tags.join(",") !== panelTask.tags.join(",")) patchTask({ tags: tags.join(", ") });
  else e.target.value = panelTask.tags.join(", ");
});

$("#p-url").addEventListener("keydown", (e) => {
  if (e.key === "Enter") { e.preventDefault(); e.target.blur(); }
  else if (e.key === "Escape") cancelField(e, panelTask ? panelTask.url || "" : "");
});
$("#p-url").addEventListener("blur", (e) => {
  if (!panelTask) return;
  const url = e.target.value.trim();
  if (url !== (panelTask.url || "")) patchTask({ url });
  else e.target.value = url;
});

let waitResults = [], waitSelected = 0, waitRequest = 0, waitTimer;

function closeWaits() {
  clearTimeout(waitTimer);
  waitRequest++;
  waitResults = [];
  $("#p-waits-list").hidden = true;
  $("#p-waits").setAttribute("aria-expanded", "false");
}

// The search behind the filter, for what's typed after the last comma.
async function findWaits() {
  const parts = $("#p-waits").value.split(",").map((part) => part.trim());
  const words = parts[parts.length - 1];
  if (!words || !panelTask) { closeWaits(); return; }
  const { id, project } = panelTask;
  const request = ++waitRequest;
  try {
    const found = await api("GET", "/search?q=" + encodeURIComponent(`project:${project} -status:done -status:closed ${words}`));
    if (request !== waitRequest) return;
    waitResults = found.filter((t) => t.id !== id && !parts.includes(key(t))).slice(0, 8);
    waitSelected = 0;
    const list = $("#p-waits-list");
    list.replaceChildren(...waitResults.map((t, i) => el("button", { type: "button", tabindex: "-1", role: "option", class: "result" + (i === 0 ? " selected" : ""),
                                                                     onmousemove: () => selectWait(i),
                                                                     // Before the field loses focus, which would save half a word.
                                                                     onmousedown: (e) => { e.preventDefault(); pickWait(t); } },
      el("span", { class: "mono" }, `#${t.id}`),
      el("span", { class: "title" }, t.title),
      el("span", { class: "meta" }, t.status))));
    if (!waitResults.length) list.append(el("span", { class: "note" }, "No tasks match."));
    list.hidden = false;
    $("#p-waits").setAttribute("aria-expanded", "true");
    highlight("search", list, wordsOf(words));
  } catch (err) { toast(err.message); }
}

function selectWait(i) {
  const rows = $("#p-waits-list").querySelectorAll(".result");
  waitSelected = (i + rows.length) % rows.length;
  rows.forEach((r, j) => r.classList.toggle("selected", j === waitSelected));
  rows[waitSelected].scrollIntoView({ block: "nearest" });
}

function pickWait(t) {
  const input = $("#p-waits");
  const kept = input.value.split(",").slice(0, -1).map((part) => part.trim()).filter(Boolean);
  input.value = [...kept, key(t)].join(", ") + ", ";
  closeWaits();
}

$("#p-waits").addEventListener("input", () => { clearTimeout(waitTimer); waitTimer = setTimeout(findWaits, 120); });
$("#p-waits").addEventListener("keydown", (e) => {
  const listed = waitResults.length > 0;
  if ((e.key === "ArrowDown" || e.key === "ArrowUp") && listed) { e.preventDefault(); selectWait(waitSelected + (e.key === "ArrowDown" ? 1 : -1)); }
  else if (e.key === "Enter") { e.preventDefault(); if (listed) pickWait(waitResults[waitSelected]); else e.target.blur(); }
  else if (e.key === "Escape" && !$("#p-waits-list").hidden) { e.stopPropagation(); closeWaits(); }
  else if (e.key === "Escape") cancelField(e, panelWaits);
});
$("#p-waits").addEventListener("blur", (e) => {
  closeWaits();
  e.target.value = e.target.value.replace(/[,\s]+$/, "");
  if (panelTask && e.target.value !== panelWaits) patchTask({ waits_on: e.target.value });
});

let sending = false;

$("#p-comment-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  // A second Enter while the first is on its way must not post it twice.
  if (sending) return;
  const body = $("#p-comment").value.trim();
  if ((!body && !pending.length) || !panelTask) return;
  sending = true;
  try {
    const task = key(panelTask);
    await api("POST", `/tasks/${panelTask.id}/comments`, { body: replying ? quoteOf(replying) + body : body, images: pending });
    replying = null;
    renderReplying();
    // Only here: a mention in an agent's comment starts nothing.
    for (const a of mentioned(body)) startRun(a, task, "mention");
    if (fresh === panelTask.id) fresh = null;
    drafts.delete(panelTask.id);
    $("#p-comment").value = "";
    pending = [];
    renderPending();
    fit($("#p-comment"));
    closeMentions();
    await refreshTask();
    // The new comment shows right under the box.
    $("#p-comment-form").scrollIntoView({ block: "nearest" });
    loadBoard();
  } catch (err) { toast(err.message); }
  finally { sending = false; }
});
$("#p-comment").addEventListener("input", (e) => {
  if (e.target.value) drafts.set(state.task, e.target.value); else drafts.delete(state.task);
  $("#p-send").disabled = !e.target.value.trim() && !pending.length;
  fit(e.target);
  suggestAgents();
});

// Typing @ in a comment offers the agents this computer can ask.
let mentionPicks = [], mentionSelected = 0;

// The @word the cursor is at the end of, or null.
function mentionAt(box) {
  const typed = box.value.slice(0, box.selectionStart).match(/(?:^|[^\w@/.`-])@([a-z]*)$/i);
  return box.selectionStart === box.selectionEnd && typed ? typed[1].toLowerCase() : null;
}

function suggestAgents() {
  const word = mentionAt($("#p-comment"));
  mentionPicks = word === null || !panelTask ? [] : agentsFor(key(panelTask)).filter(({ agent }) => agent.startsWith(word));
  mentionSelected = 0;
  $("#p-mentions").hidden = !mentionPicks.length;
  $("#p-mentions").replaceChildren(...mentionPicks.map(({ agent, resumes }, i) => {
    const by = writer(agent);
    return el("button", { type: "button", tabindex: "-1", role: "option", class: "result" + (i ? "" : " selected"), "aria-selected": String(!i),
                          // The click must not take the focus from the comment.
                          onmousedown: (e) => e.preventDefault(), onmousemove: () => selectMention(i), onclick: () => pickMention(agent) },
      avatar(by), el("span", { class: "title" }, "@" + agent), el("span", { class: "hint" }, resumes ? tr("Continues its chat") : tr("Answers here")));
  }));
}

function selectMention(i) {
  mentionSelected = (i + mentionPicks.length) % mentionPicks.length;
  $("#p-mentions").querySelectorAll(".result").forEach((r, j) => {
    r.classList.toggle("selected", j === mentionSelected);
    r.setAttribute("aria-selected", String(j === mentionSelected));
  });
}

function pickMention(agent) {
  const box = $("#p-comment"), end = box.selectionStart;
  const space = /^\s/.test(box.value.slice(end)) ? "" : " ";
  box.setRangeText(`@${agent}${space}`, end - mentionAt(box).length - 1, end, "end");
  box.dispatchEvent(new Event("input", { bubbles: true }));
}

function closeMentions() {
  mentionPicks = [];
  $("#p-mentions").hidden = true;
}

$("#p-comment").addEventListener("blur", closeMentions);
$("#p-comment").addEventListener("click", suggestAgents);
$("#p-comment").addEventListener("keydown", (e) => {
  if (!mentionPicks.length || e.isComposing || e.metaKey || e.ctrlKey) return;
  if (e.key === "ArrowDown" || e.key === "ArrowUp") selectMention(mentionSelected + (e.key === "ArrowDown" ? 1 : -1));
  else if (e.key === "Enter" || e.key === "Tab") pickMention(mentionPicks[mentionSelected].agent);
  else if (e.key === "Escape") closeMentions();
  else return;
  e.preventDefault();
  e.stopPropagation();
});
$("#p-comment").addEventListener("keydown", (e) => {
  // An Enter that picked a mention or ends a composed character doesn't send. An on-screen
  // keyboard has no Shift+Enter, so there it stays a new line.
  if (e.key !== "Enter" || e.shiftKey || e.isComposing || e.defaultPrevented) return;
  if (!e.metaKey && !e.ctrlKey && matchMedia("(pointer: coarse)").matches) return;
  e.preventDefault();
  if (!e.repeat) $("#p-comment-form").requestSubmit();
});

$("#p-delete").addEventListener("click", async () => {
  if (!panelTask) return;
  const task = panelTask;
  const extra = task.comments ? tr(" and its {0}", plural(task.comments, "comment")) : "";
  if (!(await ask(tr("Delete {0}{1}? This cannot be undone.", key(task), extra)))) return;
  try {
    if (fresh === task.id) fresh = null;
    await api("DELETE", `/tasks/${task.id}`);
    closeTask();
    loadBoard();
  } catch (err) { toast(err.message); }
});

let results = [], selected = 0, searchRequest = 0, searchTimer;

function openSearch() {
  closeMenu();
  $("#search-dialog").hidden = false;
  $("#search").value = "";
  paintQuery($("#search"));
  $("#search").focus();
  runSearch();
}

function closeSearch() {
  $("#search-dialog").hidden = true;
}

async function runSearch() {
  const q = $("#search").value.trim();
  const request = ++searchRequest;
  try {
    const found = await api("GET", "/search?q=" + encodeURIComponent(q));
    if (request !== searchRequest) return;
    results = found;
    selected = 0;
    $("#search-results").replaceChildren(
      ...(results.length ? [el("div", { class: "label" }, q ? tr("Tasks") : tr("Recent"))] : []),
      ...results.map((t, i) => el("button", { type: "button", class: "result" + (i === 0 ? " selected" : ""),
                                             onmousemove: () => select(i), onclick: () => pick(t) },
        el("span", { class: "dot", style: `background:${projectColor(t.project)}` }),
        el("span", { class: "body" }, el("span", { class: "title" }, t.title), ...summary(t)),
        el("span", { class: "meta" },
          t.comments ? el("span", { class: "comments", title: plural(t.comments, "comment") },
                          icon("comment"), String(t.comments)) : null,
          el("span", { class: "mono" }, key(t)), t.status))),
      ...(results.length ? [] : [el("div", { class: "note" }, q ? tr("No tasks match.") : tr("No tasks yet."))]));
    highlight("search", $("#search-results"), wordsOf(q));
  } catch (err) { toast(err.message); }
}

function select(i) {
  const rows = $("#search-results").querySelectorAll(".result");
  if (!rows.length) return;
  selected = (i + rows.length) % rows.length;
  rows.forEach((r, j) => r.classList.toggle("selected", j === selected));
  rows[selected].scrollIntoView({ block: "nearest" });
}

function pick(t) {
  closeSearch();
  if (state.project !== "all" && state.project !== t.project) setProject(t.project);
  openTask(t.id);
}

$("#search-open").addEventListener("click", openSearch);
$("#search").addEventListener("input", () => { clearTimeout(searchTimer); searchTimer = setTimeout(runSearch, 120); });
$("#search").addEventListener("keydown", (e) => {
  if (e.key === "ArrowDown" || e.key === "ArrowUp") { e.preventDefault(); select(selected + (e.key === "ArrowDown" ? 1 : -1)); }
  else if (e.key === "Enter" && results[selected]) { e.preventDefault(); pick(results[selected]); }
});

document.addEventListener("keydown", (e) => {
  // The board waits behind a question, as it would behind confirm().
  if (!$("#ask-dialog").hidden) return;
  const typing = e.target.closest("input, textarea, select");
  const plain = !typing && !e.metaKey && !e.ctrlKey;
  if (e.key === "Escape" && state.menu) {
    const pick = state.menu === PROJECT_PICK_MENU;
    closeMenu();
    if (pick) $("#p-project .project-pick")?.focus();
    return;
  }
  // Only in the installed app: in a browser tab, these keys belong to the browser.
  if (/^\d$/.test(e.key) && (e.metaKey || e.ctrlKey) && state.board && matchMedia("(display-mode: standalone)").matches) {
    // The numbers count the sidebar's rows, so the Archived group's projects have none.
    const projects = state.board.projects.filter((p) => !outOfSight(p));
    const slug = e.key === "0" ? "all" : projects[e.key === "9" ? projects.length - 1 : e.key - 1]?.slug;
    e.preventDefault();
    if (slug) setProject(slug);
  }
  if (e.key === "Escape" && state.task && !typing) closeTask();
  if (e.key === "Escape" && !typing) clearSelection();
  if ((e.key === "/" && plain) || (e.key === "k" && (e.metaKey || e.ctrlKey))) {
    e.preventDefault();
    openSearch();
  }
  if (e.key === "n" && plain && !$("#new-task").hidden) { e.preventDefault(); newTask(); }
  if (e.key === "f" && plain && !$("#filter-box").hidden) { e.preventDefault(); $("#filter").focus(); }
  if (e.key === "h" && plain && !$("#human-only").hidden) { e.preventDefault(); setHumanOnly(!isHumanOnly()); }
});

window.addEventListener("hashchange", () => {
  const { slug, chatId, task, board } = readHash();
  if ((slug || "all") !== state.project || board !== state.on) setProject(slug || "all", board, Boolean(chatId));
  if (chatId && chatId !== state.chatId) openChatView(chatId, board, slug || "all");
  else if (!chatId && state.chatId) closeChatView();
  if (task && task !== state.task) openTask(task);
  else if (!task && state.task) closeTask();
});

async function poll() {
  if (document.hidden) return schedulePoll();
  let local = null, shared = null;
  try { local = await api("GET", "/changes", null, "local"); } catch {}
  // Joining or leaving a board, even from the terminal, shows it in the sidebar or takes it away.
  const joined = local ? local.joined ?? null : state.joined;
  if (joined !== state.joined) {
    state.joined = joined;
    loadNetwork();
    checkSharedUpdate();
    if (!joined && state.on === "shared") setProject("all", "local");
    else loadOther();
  }
  if (state.joined) {
    try { shared = await api("GET", "/changes", null, "shared"); } catch {}
    if (!shared !== state.sharedDown) { state.sharedDown = !shared; if (state.board) renderNav(); }
  }
  const current = state.on === "shared" ? shared : local;
  const other = state.on === "shared" ? local : shared;
  $("#offline").hidden = !!current;
  // A joined board's count comes from the shared board.
  const guests = state.joined ? shared?.guests ?? null : local?.guests ?? null;
  if ((state.joined ? shared : local) && guests !== state.guests) {
    state.guests = guests;
    renderNetwork();
    if (state.menu === "network") loadNetwork();
  }
  if (current && current.changes !== state.changes) {
    state.changes = current.changes;
    await loadBoard();
    if (state.task) refreshTask();
  }
  if (state.joined && other && other.changes !== state.other?.changes) loadOther();
  await loadRuns();
  await loadChatsList();
  schedulePoll();
}

// The next check starts only after this one finished, so a slow or busy server
// never piles up requests.
function schedulePoll() {
  setTimeout(poll, 2000);
}

// A system notification when an agent escalates a task, even with no board page open: this
// computer's Kanzo pushes to the board's service worker, sw.js, which shows it. A click brings
// back the installed app's window, or a board tab, at the task. Turned on per browser.
let offered = false;

// Push needs a secure page, like localhost: over http from another computer, browsers refuse it.
const canNotify = () => "serviceWorker" in navigator && "PushManager" in window && "Notification" in window && window.isSecureContext;

function notifyOn() {
  return canNotify() && Notification.permission === "granted" && localStorageGet("kanzo.notify") === "1";
}

// The installed app's window says so in its address: that's how the service worker tells it
// from a tab when a notification is clicked. Again when the browser moves the page between a tab
// and the app's window, which it does without reloading.
{
  const standalone = matchMedia("(display-mode: standalone)");
  const mark = () => {
    const app = standalone.matches;
    if (app !== new URLSearchParams(location.search).has("app")) history.replaceState(null, "", (app ? "./?app" : "./") + location.hash);
  };
  mark();
  if (standalone.addEventListener) standalone.addEventListener("change", mark);
  else standalone.addListener(mark);
}
if ("serviceWorker" in navigator) {
  navigator.serviceWorker.addEventListener("message", (e) => { if (e.data?.open) location.hash = "#" + e.data.open; });
}

function fromBase64Url(text) {
  return Uint8Array.from(atob(text.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));
}

// Registers the worker, and this browser with Kanzo. Again on every load while they're on, so
// Kanzo learns it back if push.json was lost, and a new key or a subscription its push service
// refused gets a new subscription.
async function subscribe() {
  const worker = await navigator.serviceWorker.register("sw.js");
  await navigator.serviceWorker.ready;
  const key = fromBase64Url((await api("GET", "/push", null, "local")).key);
  const options = { userVisibleOnly: true, applicationServerKey: key };
  const tell = (sub) => api("POST", "/push", { endpoint: sub.endpoint, lang: LANG }, "local");
  let sub = await worker.pushManager.getSubscription();
  const had = new Uint8Array(sub?.options?.applicationServerKey || []);
  if (sub && (had.length !== key.length || had.some((b, i) => b !== key[i]))) {
    await sub.unsubscribe();
    sub = null;
  }
  if (!sub) sub = await worker.pushManager.subscribe(options);
  if ((await tell(sub)).renew) {
    await sub.unsubscribe();
    await tell(await worker.pushManager.subscribe(options));
  }
}

async function unsubscribe() {
  const worker = await navigator.serviceWorker.getRegistration("./");
  const sub = await worker?.pushManager.getSubscription();
  if (!sub) return;
  try { await api("DELETE", "/push", { endpoint: sub.endpoint }, "local"); } catch {}
  await sub.unsubscribe();
}

if (notifyOn()) subscribe().catch(() => {});

// Safari before 15 answers the permission request with a callback, not a promise.
function askNotifications() {
  return new Promise((resolve) => Notification.requestPermission(resolve)?.then(resolve));
}

// Called in a click: a browser asks for permission only then. A prompt closed without an answer
// leaves them undecided, so the board offers them again after the next update.
async function setNotifications(on) {
  if (on) {
    const answer = await askNotifications();
    if (answer === "denied") toast(tr("This browser blocks notifications from the board: allow them in its site settings."));
    if (answer !== "granted") return false;
    // Subscribing reaches the browser's push service, so it fails offline, and in a browser
    // that turns push off, like Brave by default.
    try { await subscribe(); } catch (err) {
      toast(tr("Notifications couldn't be turned on: {0}", err.message));
      return false;
    }
  } else {
    try { await unsubscribe(); } catch {}
  }
  localStorageSet("kanzo.notify", on ? "1" : "0");
  return on;
}

$("#settings-notify").addEventListener("change", async (e) => { e.target.checked = await setNotifications(e.target.checked); });

// The first time the board opens, and again after each update, until they're turned on, or off
// in Settings: "Not now" only waits for the next version. A browser never asks for permission
// without a click, so the board asks first, in the page. The version is this computer's, as a
// shared board's may differ and would bring the offer back on each switch between them.
function offerNotifications() {
  if (offered || !pageVersion || !canNotify() || Notification.permission === "denied") return;
  if (localStorageGet("kanzo.notify") !== null) return;
  if (localStorageGet("kanzo.notifyOffered") === pageVersion || !$("#ask-dialog").hidden) return;
  // Once a page too, where storage is off, as in some private windows.
  offered = true;
  localStorageSet("kanzo.notifyOffered", pageVersion);
  ask(tr("Get a notification on this computer when an agent escalates a task to you? You can change it in Settings."),
      { yes: tr("Turn on"), no: tr("Not now"), onYes: () => setNotifications(true) });
}

let syncing = false;

async function syncNow(keep) {
  if (syncing) return;
  syncing = true;
  toast(tr("Syncing…"));
  let diverged = null;
  try {
    toast((await api("POST", "/sync", { keep })).message);
    loadBoard();
  } catch (err) {
    if (err.data?.diverged) diverged = err.data;
    else toast(err.message);
  }
  syncing = false;
  if (diverged) chooseSide(diverged);
}

async function chooseSide({ first }) {
  const repo = repoName(syncRemote);
  if (first) {
    if (await ask(tr("{0} already has a board. Use it on this machine?\n\nThis machine's current board is kept in kanzo.db.bak.", repo))) syncNow("remote");
    else if (await ask(tr("Replace the board in {0} with this machine's board instead?", repo))) syncNow("local");
    return;
  }
  if (await ask(tr("This machine and another one both changed the board since the last sync, and boards can't be merged.\n\nKeep THIS machine's board, and overwrite the other one?"))) syncNow("local");
  else if (await ask(tr("Take the other machine's board instead? This machine's board is kept in kanzo.db.bak."))) syncNow("remote");
}

let syncRemote = null;

function repoName(url) {
  return (url || "").replace(/\.git$/, "").split(/[/:]/).filter(Boolean).slice(-2).join("/");
}

async function loadSyncRemote() {
  try { syncRemote = (await api("GET", "/sync")).remote; } catch {}
  return syncRemote;
}

async function sync() {
  closeMenu();
  if (await loadSyncRemote()) syncNow();
  else openSettings("sync");
}

$("#sync-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const save = $("#sync-save");
  save.disabled = true;
  save.textContent = tr("Checking…");
  try {
    syncRemote = (await api("PUT", "/sync", { url: $("#sync-url").value })).remote;
    closeSettings();
    syncNow();
  } catch (err) {
    $("#sync-error").textContent = err.message;
    $("#sync-error").hidden = false;
  }
  save.disabled = false;
  save.textContent = tr("Save and sync");
});

async function loadNetwork() {
  let net = null;
  try { net = await api("GET", "/network", null, "local"); } catch {}
  setNet(net);
}

function setNet(net) {
  state.net = net;
  // A joined board's count comes from its host, with each check of /api/changes.
  if (net && net.state !== "joined") state.guests = net.state === "sharing" ? net.guests.length : null;
  renderNetwork();
}

function renderNetwork() {
  const net = state.net;
  const button = $("#network");
  // Opened from another computer's browser, the board can't tell which computer it is on.
  // The base URL, not location: it is the board's address even where the page runs
  // without one of its own, as in an app that shows the board in a sandboxed frame.
  const here = new URL(document.baseURI).hostname;
  const away = !net && !["localhost", "127.0.0.1", "[::1]"].includes(here);
  const hosted = net?.state === "joined" || away;
  const host = net?.host?.replace(/:4242$/, "") || here;
  const n = state.guests;
  const shared = hosted || n != null;
  const computers = n == null ? "" : tr(": {0} connected", plural(n, "computer"));
  button.replaceChildren(icon("share"), ...(shared ? [tr("Shared")] : []), ...(shared && n != null ? [el("span", { class: "count" }, String(n))] : []));
  button.classList.toggle("on", shared);
  button.title = hosted ? tr("Shared by {0}{1}", host, computers)
    : shared ? tr("Shared on your network{0}", computers) : tr("Share this board, or join another");
  if (state.menu === "network") renderNetworkMenu();
}

// While a change is on its way, the popover keeps showing it.
let networkBusy = false;

function renderNetworkMenu() {
  if (networkBusy) return;
  const net = state.net;
  const now = net?.state;
  const share = $("#network-share");
  share.checked = now === "sharing";
  share.disabled = !net || now === "joined";
  $("#network-share-row").classList.toggle("disabled", share.disabled);
  $("#network-share-note").textContent =
    !net ? tr("Only the computer with the board can change this")
    : now === "sharing" ? tr("Other computers join it at {0}", net.addresses.length > 1 ? tr("the address for their network")
      : net.addresses.length ? tr("this address") : tr("this computer's IP address"))
    : now === "joined" ? tr("Leave the shared board to share this one")
    : tr("Other computers on your network can use it");
  const addresses = $("#network-addresses");
  addresses.hidden = now !== "sharing" || !net.addresses.length;
  if (now === "sharing") {
    addresses.replaceChildren(...net.addresses.map((a) => el("button", { class: "copy", type: "button", title: tr("Copy the address") },
      el("span", { class: "mono" }, a), icon("copy"))));
  }
  const guests = $("#network-guests");
  guests.hidden = now !== "sharing";
  if (now === "sharing") {
    guests.replaceChildren(
      el("span", { class: "label" }, net.guests.length ? tr("Connected now") : tr("No other computer is connected yet")),
      ...net.guests.map((g) => el("div", { class: "guest" },
        el("span", { class: "dot" }), g.name || tr("A browser"), el("span", { class: "address" }, g.address))));
  }
  const joined = now === "joined";
  $("#network-join").hidden = !net;
  $("#network-join").classList.toggle("disabled", now === "sharing");
  $("#network-join-text").replaceChildren(joined ? tr("Connected to {0}", net.host) : tr("Join a shared board"),
    el("span", {}, joined ? tr("Its projects show in the sidebar, under this computer's")
      : now === "sharing" ? tr("Stop sharing to join another board")
      : tr("The address the sharing computer shows")));
  $("#network-leave").hidden = !joined;
  $("#network-join-fields").hidden = joined;
  $("#join-host").disabled = $("#join-submit").disabled = now === "sharing";
}

function toggleNetworkMenu() {
  if (!toggleMenu("network")) return;
  const button = $("#network");
  button.classList.add("open");
  $("#network-error").hidden = true;
  renderNetworkMenu();
  const menu = $("#network-menu");
  menu.hidden = false;
  const r = button.getBoundingClientRect();
  menu.style.top = `${r.bottom + 6}px`;
  menu.style.left = `${Math.max(8, Math.min(r.right - menu.offsetWidth, innerWidth - menu.offsetWidth - 8))}px`;
  loadNetwork();
}

// Joining or leaving adds or takes away a board, so the page reloads, on the board just joined.
async function changeNetwork(change) {
  $("#network-error").hidden = true;
  networkBusy = true;
  let net = state.net;
  try {
    net = await api("POST", "/network", change, "local");
    if (change.action === "join" || change.action === "leave") {
      history.replaceState(null, "", change.action === "join" ? "#@all" : "#all");
      location.reload();
      return;
    }
  } catch (err) {
    $("#network-error").textContent = err.message;
    $("#network-error").hidden = false;
  }
  networkBusy = false;
  setNet(net);
}

$("#network").addEventListener("click", toggleNetworkMenu);
$("#network-share").addEventListener("change", (e) => changeNetwork({ action: e.target.checked ? "on" : "off" }));
$("#network-addresses").addEventListener("click", (e) => {
  const button = e.target.closest(".copy");
  if (!button) return;
  copyKey(button.textContent);
  button.querySelector(".icon").replaceWith(icon("check"));
  setTimeout(() => button.querySelector(".icon").replaceWith(icon("copy")), 1500);
});
$("#network-leave").addEventListener("click", () => changeNetwork({ action: "leave" }));
$("#network-join").addEventListener("submit", async (e) => {
  e.preventDefault();
  const submit = $("#join-submit");
  submit.disabled = true;
  submit.textContent = tr("Joining…");
  await changeNetwork({ action: "join", host: $("#join-host").value });
  submit.disabled = false;
  submit.textContent = tr("Join");
});

function toggleSettingsMenu() {
  if (!state.board || !toggleMenu("settings")) return;
  const button = $("#settings");
  button.classList.add("open");
  const menu = el("div", { class: "menu", role: "menu", tabindex: "-1" },
    el("button", { onclick: () => openSettings() }, icon("settings"), tr("Settings")),
    el("button", { onclick: () => { closeMenu(); checkForUpdates(); } }, icon("update"), tr("Check for updates"),
      el("span", { class: "value" }, `v${state.board.version}`)),
    el("button", { onclick: () => openSettings("about") }, icon("news"), tr("What's new?")),
    el("button", { onclick: sync }, icon("sync"), tr("Sync")));
  document.body.append(menu);
  const r = button.getBoundingClientRect();
  menu.style.width = `${r.width}px`;
  menu.style.left = `${r.left}px`;
  menu.style.top = `${r.top - 6 - menu.offsetHeight}px`;
  menu.focus();
}

$("#settings").addEventListener("click", toggleSettingsMenu);

function openSettings(section = "board") {
  closeMenu();
  $("#settings-backlog").checked = state.board?.statuses.includes("backlog") ?? false;
  $("#settings-refinement").checked = state.board?.statuses.includes("refinement") ?? false;
  $("#settings-closed").checked = state.board?.statuses.includes("closed") ?? false;
  // A board on an older version sends no events_kept.
  $("#settings-events-kept").value = state.board?.events_kept ?? 1000;
  $("#settings-notify-row").hidden = !canNotify();
  $("#settings-notify").checked = notifyOn();
  document.querySelectorAll("[data-property]").forEach((box) => { box.checked = !isPropertyHidden(box.dataset.property); });
  $("#sync-url").value = syncRemote || "";
  $("#sync-create").hidden = !!syncRemote;
  $("#sync-error").hidden = true;
  $("#settings-version").textContent = state.board ? `Kanzo ${state.board.version}` : "";
  showSection(section);
  $("#settings-dialog").hidden = false;
  if (section === "sync") $("#sync-url").focus();
  else $("#settings-close").focus();
}

function showSection(section) {
  document.querySelectorAll("#settings-nav button").forEach((b) => b.classList.toggle("active", b.dataset.section === section));
  document.querySelectorAll(".settings-pane").forEach((p) => { p.hidden = p.dataset.section !== section; });
  if (section === "about") loadWhatsNew();
  if (section === "agents") renderAgentSettings();
}

// Fetched when first shown, so the page doesn't carry the notes on every load.
async function loadWhatsNew() {
  const notes = $("#whats-new");
  if (notes.firstChild) return;
  try {
    const res = await fetch("changelog.md");
    if (res.ok) notes.innerHTML = markdown(await res.text());
  } catch {}
}

function closeSettings() {
  $("#settings-dialog").hidden = true;
}

$("#settings-nav").addEventListener("click", (e) => {
  const b = e.target.closest("button");
  if (b) showSection(b.dataset.section);
});
$("#settings-close").addEventListener("click", closeSettings);
for (const [dialog, close] of [[$("#project-dialog"), hideNewProject], [$("#search-dialog"), closeSearch], [$("#repo-dialog"), closeRepos],
                               [$("#settings-dialog"), closeSettings], [$("#ask-dialog"), () => answerAsk?.(false)]]) {
  dialog.addEventListener("mousedown", (e) => { if (e.target === dialog) close(); });
  dialog.addEventListener("keydown", (e) => { if (e.key === "Escape") { e.stopPropagation(); close(); } });
}
async function saveSetting(box, fields) {
  try {
    await api("PATCH", "/settings", fields);
    loadBoard();
  } catch (err) { box.checked = !box.checked; toast(err.message); }
}
for (const agent of ["claude", "gemini"]) {
  $(`#settings-mode-${agent}`).addEventListener("change", async (e) => {
    try { await api("PUT", "/agents", { agent, mode: e.target.value }, "local"); } catch (err) { toast(err.message); }
    loadAgents();
  });
  $(`#settings-model-${agent}`).addEventListener("change", async (e) => {
    try { await api("PUT", "/agents", { agent, model: e.target.value }, "local"); } catch (err) { toast(err.message); }
    loadAgents();
  });
}
$("#settings-backlog").addEventListener("change", (e) => saveSetting(e.target, { backlog: e.target.checked }));
$("#settings-refinement").addEventListener("change", (e) => saveSetting(e.target, { refinement: e.target.checked }));
$("#settings-closed").addEventListener("change", (e) => saveSetting(e.target, { closed: e.target.checked }));
$("#settings-events-kept").addEventListener("change", async (e) => {
  try {
    await api("PATCH", "/settings", { events_kept: Number(e.target.value) });
    loadBoard();
  } catch (err) { e.target.value = state.board?.events_kept ?? 1000; toast(err.message); }
});
$('.settings-pane[data-section="board"]').append(...["Description", "Priority", "Tags", "URL", "Human", "Waiting", "Created", "Updated", "Comments", "Images"].map((name) => {
  const property = name.toLowerCase();
  return el("label", { class: "setting" }, el("span", { class: "text" }, tr(name)),
    el("span", { class: "switch" },
      el("input", { type: "checkbox", "data-property": property, "aria-label": tr(name),
                    onchange: (e) => saveSetting(e.target, { property, visible: e.target.checked }) }),
      el("span")));
}));
{
  // The language choice, held in localStorage like the filters. Changing it
  // reloads, so every string and <html lang> come back in one piece.
  const pane = $('.settings-pane[data-section="board"]');
  const choose = el("select", { class: "field", style: "width:auto", "aria-label": tr("Language"),
                                onchange: (e) => { localStorageSet("kanzo.lang", e.target.value); location.reload(); } },
    el("option", { value: "en" }, "English"), el("option", { value: "zh-cn" }, "中文"));
  choose.value = LANG;
  pane.insertBefore(el("label", { class: "setting" },
    el("span", { class: "text" }, tr("Language"), el("span", {}, tr("The language of the board's interface"))), choose),
    pane.querySelector(".setting"));
}
$("#settings-update").addEventListener("click", checkForUpdates);

async function checkUpdate() {
  try {
    showUpdate(await api("GET", "/update", null, "local"));
  } catch {}
  checkSharedUpdate();
}

// The computer sharing the board may have no page open, like a Raspberry Pi: the
// computers that joined it offer its update, so it never falls behind them.
async function checkSharedUpdate() {
  let status = {};
  if (state.joined) try { status = await api("GET", "/update", null, "shared"); } catch {}
  showUpdate(status, "shared");
}

const UPDATE_TEXT = {
  local: { label: "Update to {0}", button: "#update" },
  shared: { label: "Update shared board to {0}", button: "#update-shared" },
};

function showUpdate({ current, available, command }, board = "local") {
  const button = $(UPDATE_TEXT[board].button);
  button.hidden = !available;
  if (!available) return;
  button.querySelector("span:last-child").textContent = tr(UPDATE_TEXT[board].label, available);
  button.title = board === "shared" ? tr("The shared board has {0}", current) : tr("You have {0}", current);
  if (command) {
    button.onclick = () => toast(howToUpdate(available, command, board));
    return;
  }
  const question = board === "shared"
    ? tr("Update the shared board from {0} to {1}? It restarts, which takes a few seconds.", current, available)
    : tr("Update Kanzo from {0} to {1}? The board restarts, which takes a few seconds.", current, available);
  button.onclick = async () => { if (await ask(question)) installUpdate(available, board); };
}

// Homebrew updates a Kanzo it installed, and the board then restarts on the new program by itself.
function howToUpdate(available, command, board = "local") {
  return board === "shared"
    ? tr("Kanzo {0} is out. To update the shared board, run {1} on its computer.", available, command)
    : tr("Kanzo {0} is out. Run {1} to update; the board restarts by itself.", available, command);
}

async function checkForUpdates() {
  toast(tr("Checking for updates…"));
  try {
    const status = await api("GET", "/update?now=1", null, "local");
    showUpdate(status);
    if (status.available && status.command) {
      toast(howToUpdate(status.available, status.command));
    } else if (status.available) {
      if (await ask(tr("Kanzo {0} is out (you have {1}). Download and install it now? The board restarts.", status.available, status.current))) {
        installUpdate(status.available);
      }
    } else if (status.latest) {
      toast(tr("Kanzo is up to date ({0})", status.current));
    } else {
      toast(tr("Can't reach GitHub to check for updates"));
    }
  } catch (err) { toast(err.message); }
}

async function installUpdate(available, board = "local") {
  const button = $(UPDATE_TEXT[board].button);
  const label = button.querySelector("span:last-child");
  button.hidden = false;
  button.disabled = true;
  label.textContent = tr("Updating…");
  let res;
  try {
    res = await api("POST", "/update", null, board);
  } catch (err) {
    toast(err.message);
    button.disabled = false;
    label.textContent = tr(UPDATE_TEXT[board].label, available);
    return;
  }
  if (!res.restarting) {
    label.textContent = tr("Restart Kanzo to finish");
    toast(board === "shared" ? tr("Kanzo {0} is installed on the shared board. Restart Kanzo there to use it.", available)
      : tr("Kanzo {0} is installed. Restart Kanzo to use it.", available));
    return;
  }
  // The old program answered, then gives way to the new one: wait for it, then reload.
  await new Promise((r) => setTimeout(r, 1500));
  for (let i = 0; i < 60; i++) {
    try { await api("GET", "/update", null, board); break; } catch { await new Promise((r) => setTimeout(r, 1000)); }
  }
  location.reload();
}

function setRail(on) {
  document.documentElement.classList.toggle("rail", on);
  $("#rail").setAttribute("aria-expanded", String(!on));
  localStorageSet("kanzo.rail", on ? "1" : "");
}
setRail(localStorageGet("kanzo.rail") === "1");
document.documentElement.classList.add("ready");
$("#rail").addEventListener("click", () => setRail($("#rail").getAttribute("aria-expanded") === "true"));

// Chromium's browsers ask this only while the board isn't installed; the others never do.
let installPrompt;
window.addEventListener("beforeinstallprompt", (e) => {
  e.preventDefault();
  installPrompt = e;
  $("#install").hidden = false;
});
window.addEventListener("appinstalled", () => { $("#install").hidden = true; });
$("#install").addEventListener("click", () => installPrompt.prompt());

setInterval(() => {
  document.querySelectorAll("time[datetime]").forEach((t) => { t.textContent = ago(t.getAttribute("datetime")); });
}, 60000);

// The dictionary is served separately and only fetched when the board isn't
// English. Everything below waits for it, so the first paint is never half
// translated, and a missing dictionary just stays English.
function loadDictionary() {
  if (LANG === "en") return Promise.resolve();
  return new Promise((resolve) => {
    const script = el("script", { src: `i18n/${LANG}.js` });
    script.addEventListener("load", () => { try { DICT = ZH_CN; } catch { DICT = null; } resolve(); });
    script.addEventListener("error", () => resolve());
    document.head.append(script);
  });
}

// Text, title, aria-label and placeholder from index.html: an exact dictionary
// match swaps them, anything else keeps the English original. Runs once, while
// the board's dynamic parts are still empty, so no task content is touched.
function walkStatic() {
  if (!DICT) return;
  document.documentElement.lang = LANG === "zh-cn" ? "zh-CN" : "en";
  for (const node of document.body.querySelectorAll("*")) {
    for (const attr of ["title", "aria-label", "placeholder"]) {
      const value = node.getAttribute(attr);
      if (value && DICT[value]) node.setAttribute(attr, DICT[value]);
    }
  }
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const text = node.textContent, hit = DICT[text.trim()];
    if (hit) node.textContent = text.replace(text.trim(), hit);
  }
}

loadDictionary().then(() => {
  walkStatic();
  checkUpdate();
  setInterval(checkUpdate, 24 * 60 * 60 * 1000);
  loadSyncRemote();
  loadNetwork();
  schedulePoll();
  {
    let { slug, chatId, task, board } = readHash();
    if (!slug) {
      const saved = localStorageGet("kanzo.project") || "all";
      board = saved.startsWith("@") ? "shared" : "local";
      slug = saved.replace(/^@/, "");
    }
    // The shared board shows only if this computer still uses it.
    api("GET", "/changes", null, "local").catch(() => ({})).then(({ joined = null }) => {
      state.joined = joined;
      checkSharedUpdate();
      state.on = joined ? board : "local";
      state.project = joined || board === "local" ? slug : "all";
      state.chatId = chatId;
      updateHash();
      syncMainVisibility();
      loadOther();
      loadChatsList();
      loadBoard().then(() => {
        if (chatId) openChatView(chatId, state.on, state.project);
        if (task) openTask(task);
      });
    });
  }
});
