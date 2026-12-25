import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  type Limit, type Provider, type Snapshot, type UsageRow,
  buckets, collected, compact, dayLabel, duration, elapsed, lastDays, monthLabel, period, runsOutIn, sum, tokens, totals,
} from "./data";
import { drawShare, toPng } from "./share";

type View = "limits" | "usage" | "lifetime" | "settings";

let data: Snapshot | null = null;
let view: View = "limits";
let range = 7;
let refreshing = false;
let autostart = false;
let settingsError = "";
let shared: { canvas: HTMLCanvasElement; status: string } | null = null;

const RANGES = [[1, "Today"], [7, "7 days"], [30, "30 days"]] as const;

type Child = Node | string | null | false;

/** Builds an element. Text always goes in as text, so nothing read from a log can become markup. */
function h(tag: string, props: Record<string, unknown> = {}, ...children: Child[]): HTMLElement {
  const element = document.createElement(tag);
  for (const [name, value] of Object.entries(props)) {
    if (name.startsWith("on")) element.addEventListener(name.slice(2), value as EventListener);
    else if (name === "style") element.setAttribute("style", String(value));
    else if (value !== false && value != null) element.setAttribute(name, value === true ? "" : String(value));
  }
  element.append(...children.filter((c): c is Node | string => c !== null && c !== false));
  return element;
}

/** A 20 by 20 line icon, from the path data of its strokes. */
function icon(path: string): SVGElement {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 0 20 20");
  svg.setAttribute("aria-hidden", "true");
  svg.append(document.createElementNS("http://www.w3.org/2000/svg", "path"));
  svg.firstElementChild!.setAttribute("d", path);
  return svg;
}
const ICONS = {
  refresh: "M16 10a6 6 0 1 1-1.8-4.3L16 7.5M16 3.5v4h-4",
  settings: "M3 6h8M15 6h2M3 14h2M9 14h8M13 4v4M7 12v4",
  share: "M10 12V3M6.5 6.5 10 3l3.5 3.5M4 11v5h12v-5",
  back: "M12 4l-6 6 6 6",
  info: "M10 17a7 7 0 1 0 0-14 7 7 0 0 0 0 14M10 9.5v4M10 6.5v.01",
};

const color = (provider: string) => `var(--${provider})`;
const swatch = (provider: string) => h("span", { class: "swatch", style: `background:${color(provider)}` });

function render() {
  const app = document.getElementById("app")!;
  const scroll = app.querySelector("main")?.scrollTop ?? 0;
  const focused = document.activeElement?.id;
  const screen = shared ? "share" : view;
  const sameView = app.dataset.view === screen;
  app.dataset.view = screen;
  app.replaceChildren(header(), h("main", {}, ...content()));
  if (sameView) app.querySelector("main")!.scrollTop = scroll;
  if (focused) document.getElementById(focused)?.focus();
}

function header(): HTMLElement {
  const open = (id: View) => () => { view = id; shared = null; render(); };
  const tab = (id: View, label: string) =>
    h("button", { id: `tab-${id}`, class: "tab", "aria-current": view === id && "page", onclick: open(id) }, label);
  return h("header", {},
    h("nav", { "aria-label": "Views" },
      tab("limits", "Limits"), tab("usage", "Usage"), tab("lifetime", "Lifetime"),
      h("button", {
        id: "tab-settings", class: "tool", "aria-label": "Settings", title: "Settings",
        "aria-current": view === "settings" && "page", onclick: open("settings"),
      }, icon(ICONS.settings))),
    h("button", {
      id: "refresh", class: refreshing ? "tool busy" : "tool", "aria-label": "Refresh", title: "Refresh",
      disabled: refreshing, onclick: refresh,
    }, icon(ICONS.refresh)));
}

function refresh() {
  refreshing = true;
  render();
  void invoke("refresh");
}

const clock = (ms: number) => new Date(ms).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });

function content(): Child[] {
  if (!data?.updatedAt) return [h("p", { class: "empty" }, "Reading your agents' usage…")];
  if (view === "settings") return settings(data);
  if (view === "usage") return usage(data);
  if (view === "lifetime") return lifetime(data);
  return limits(data);
}

// Limits

function limits(snapshot: Snapshot): Child[] {
  const cards = snapshot.providers
    .map((provider) => card(provider, snapshot))
    .filter((c): c is HTMLElement => c !== null);
  if (cards.length) {
    return [...cards, h("p", { class: "updated", role: "status" }, refreshing ? "Refreshing…" : `Updated ${clock(snapshot.updatedAt)}`)];
  }
  return [h("p", { class: "empty" },
    "No agents found yet. Sign in to Claude Code, Codex, Antigravity, Cursor or another supported agent, then choose Refresh.")];
}

function card(provider: Provider, snapshot: Snapshot): HTMLElement | null {
  const { reading } = provider;
  const rows = snapshot.usage.filter((r) => r.provider === provider.id);
  if (!reading && !rows.length) return null;
  const today = sum(rows.filter((r) => r.day === snapshot.today), tokens);
  return h("section", {},
    h("h2", {}, swatch(provider.id), provider.name, reading?.plan ? h("span", { class: "plan" }, reading.plan) : null),
    ...(reading?.limits ?? []).map((limit) => limitRow(provider.id, limit, reading!.readAt, snapshot.settings.showLeft)),
    ...(reading?.extras ?? []).map((extra) => pair(extra.name, extra.value)),
    rows.length > 0 && pair("Tokens today", compact(today)),
    reading?.problem
      ? h("p", { class: "note" }, reading.problem, reading.readAt ? ` Last reading ${duration(Date.now() - reading.readAt)} ago.` : "")
      : null);
}

const pair = (name: string, value: string) => h("div", { class: "pair" }, h("span", {}, name), h("span", {}, value));

function limitRow(provider: string, limit: Limit, readAt: number, showLeft: boolean): HTMLElement {
  const hasReset = limit.resetsAt !== null && limit.resetsAt <= Date.now();
  if (hasReset) {
    return h("div", { class: "limit" },
      h("div", { class: "pair" }, h("span", {}, limit.name), h("span", { class: "muted" }, "Reset since the last reading")));
  }
  const used = Math.min(100, Math.max(0, limit.usedPercent));
  const left = 100 - used;
  const state = left <= 10 ? "critical" : left <= 30 ? "warning" : "ok";
  const amount = showLeft ? `${Math.round(left)}% left` : `${Math.round(used)}% used`;
  const shown = showLeft ? left : used;
  const runsOut = runsOutIn(limit, readAt);
  const details = [
    limit.resetsAt && `Resets in ${duration(limit.resetsAt - Date.now())}`,
    runsOut !== null && `Runs out in ${duration(readAt + runsOut - Date.now())} at this pace`,
  ].filter(Boolean).join(" · ");
  return h("div", { class: "limit" },
    h("div", { class: "pair" },
      h("span", {}, limit.name),
      h("span", {}, state !== "ok" && h("span", { class: `badge ${state}` }, left <= 0 ? "Used up" : left <= 10 ? "Almost out" : "Low"), " ", amount)),
    h("div", {
      class: `meter ${state}`, style: `--fill:${color(provider)}`, role: "meter", "aria-label": limit.name, "aria-valuetext": amount,
      "aria-valuemin": 0, "aria-valuemax": 100, "aria-valuenow": Math.round(shown),
    }, h("div", { style: `width:${shown}%` })),
    details && h("div", { class: "muted", title: limit.resetsAt ? new Date(limit.resetsAt).toLocaleString() : false }, details));
}

// Usage

function usage(snapshot: Snapshot): Child[] {
  const days = lastDays(snapshot.today, range);
  const { rows, activeMs } = period(snapshot, days[0]);
  const picker = h("div", { class: "segments", role: "group", "aria-label": "Period" },
    ...RANGES.map(([count, label]) => h("button", {
      id: `range-${count}`, "aria-pressed": String(range === count),
      onclick: () => { range = count; render(); },
    }, label)));
  if (!rows.length) return [picker, h("p", { class: "empty" }, "No usage logged in this period.")];

  const providers = providersIn(snapshot, rows);
  return [
    picker,
    h("section", {}, hero(rows, "tokens, cached input included"), range > 1 && chart(days, rows, providers)),
    h("section", {}, stats(rows, stat("Time worked", activeMs === null ? "Unavailable" : elapsed(activeMs)))),
    ...breakdown(rows, providers),
  ];
}

function lifetime(snapshot: Snapshot): Child[] {
  const history = collected(snapshot);
  if (!history) return [h("p", { class: "empty" }, "No usage collected yet.")];
  if (shared) return shareScreen(shared);

  const { rows, perDay, first, days, bars } = history;
  const [busiest, most] = perDay[0]!;
  const { activeMs } = period(snapshot);
  const providers = providersIn(snapshot, rows);
  const share = () => {
    shared = { canvas: drawShare(snapshot, providers), status: "" };
    render();
    document.getElementById("share-copy")!.focus();
  };
  return [
    h("section", {},
      h("button", { id: "share", class: "corner", onclick: share }, icon(ICONS.share), "Share"),
      hero(rows, `tokens since ${dayLabel(first, true)}, cached input included`),
      chart(bars, rows, providers)),
    h("section", {}, stats(rows,
      stat("Time worked", activeMs === null ? "Unavailable" : elapsed(activeMs), "The total time working with AI agents."),
      stat("Time worked per day used", activeMs === null ? "Unavailable" : elapsed(activeMs / perDay.length),
        "The average time working with AI agents on the days you used them."),
      stat("Days used", `${perDay.length} of ${days.length}`),
      stat("Average per day used", compact(sum(rows, tokens) / perDay.length)),
      stat("Busiest day", compact(most)),
      stat("Busiest date", dayLabel(busiest, true)))),
    ...breakdown(rows, providers),
    h("p", { class: "updated" },
      "Starts with the oldest logs your agents still had when LLM Usage first ran. Everything since then is kept, even after an agent deletes its own logs. Time worked counts only while agents were working: a pause of over 10 minutes counts for nothing, and agents running at the same time count once."),
  ];
}

function shareScreen(share: NonNullable<typeof shared>): Child[] {
  const run = async (action: () => Promise<string>, failure: string) => {
    try {
      share.status = await action();
    } catch {
      share.status = failure;
    }
    render();
  };
  // The clipboard takes the unfinished image, because it must be asked during the click itself.
  const copy = () => run(async () => {
    await navigator.clipboard.write([new ClipboardItem({ "image/png": toPng(share.canvas) })]);
    return "Copied. Paste it anywhere.";
  }, "Couldn't copy the image. Try saving it instead.");
  const save = () => run(async () => {
    const png = Array.from(new Uint8Array(await (await toPng(share.canvas)).arrayBuffer()));
    return `Saved as ${await invoke<string>("save_image", { png })} in Downloads.`;
  }, "Couldn't save the image to Downloads. Try copying it instead.");
  share.canvas.setAttribute("role", "img");
  share.canvas.setAttribute("aria-label", "Preview of the image: your lifetime tokens, split by agent");
  return [h("div", { class: "share" },
    h("button", {
      id: "share-close", class: "back",
      onclick: () => { shared = null; render(); document.getElementById("share")?.focus(); },
    }, icon(ICONS.back), "Back"),
    share.canvas,
    h("button", { id: "share-copy", class: "action primary", onclick: copy }, "Copy image"),
    h("button", { id: "share-save", class: "action", onclick: save }, "Save to Downloads"),
    h("p", { class: "muted", role: "status" }, share.status))];
}

const providersIn = (snapshot: Snapshot, rows: UsageRow[]) =>
  snapshot.providers.filter((p) => rows.some((r) => r.provider === p.id));

const hero = (rows: UsageRow[], caption: string) =>
  h("div", {}, h("div", { class: "hero" }, compact(sum(rows, tokens))), h("div", { class: "muted" }, caption));

/** A figure and its name. `info` explains it in a tip shown on hover or keyboard focus. */
function stat(name: string, value: string, info?: string): HTMLElement {
  const id = `info-${name.toLowerCase().replace(/\W+/g, "-")}`;
  const about = info
    ? h("span", { class: "info" },
      h("button", { type: "button", class: "info-button", "aria-label": `About ${name}`, "aria-describedby": id }, icon(ICONS.info)),
      h("span", { id, class: "info-tip", role: "tooltip" }, info))
    : null;
  return h("div", { class: info ? "explained" : false }, h("dt", {}, name, about), h("dd", {}, value));
}

function stats(rows: UsageRow[], ...more: HTMLElement[]): HTMLElement {
  const cost = sum(rows, (r) => r.costUsd);
  return h("dl", { class: "stats" },
    stat("Input", compact(sum(rows, (r) => r.input + r.cacheWrite))),
    stat("Cached input", compact(sum(rows, (r) => r.cacheRead))),
    stat("Output", compact(sum(rows, (r) => r.output))),
    stat("Model calls", sum(rows, (r) => r.requests).toLocaleString("en")),
    ...more,
    cost > 0 && stat("Cost recorded by OpenCode", `$${cost.toFixed(2)}`));
}

function breakdown(rows: UsageRow[], providers: Provider[]): HTMLElement[] {
  return [
    h("section", {}, h("h2", {}, "Where you used it"), ...providers.map((p) => surfaces(p, rows))),
    h("section", {}, h("h2", {}, "Models"), ...models(rows)),
  ];
}

function surfaces(provider: Provider, rows: UsageRow[]): HTMLElement {
  const own = rows.filter((r) => r.provider === provider.id);
  return h("div", { class: "group" },
    h("div", { class: "pair strong" }, h("span", {}, swatch(provider.id), provider.name), h("span", {}, compact(sum(own, tokens)))),
    ...totals(own, (r) => r.surface).map(([name, count]) => pair(name, compact(count))));
}

function models(rows: UsageRow[]): HTMLElement[] {
  const all = totals(rows, (r) => r.model || "Unknown");
  const top = all.slice(0, 8).map(([name, count]) => pair(name, compact(count)));
  const rest = all.slice(8);
  return rest.length ? [...top, pair(`${rest.length} more`, compact(sum(rest, ([, count]) => count)))] : top;
}

/** One bar per entry of `bars`, which are all days (YYYY-MM-DD) or all months (YYYY-MM). */
function chart(bars: string[], rows: UsageRow[], providers: Provider[]): HTMLElement {
  const monthly = bars[0]!.length === 7;
  const label = monthly ? monthLabel : (day: string) => dayLabel(day);
  const perBar = buckets(bars, rows, providers);
  const peak = niceCeiling(Math.max(...perBar.map((d) => sum(d.parts, (part) => part.count))));
  const tip = h("div", { class: "tip", hidden: true });

  const column = ({ bar, parts }: (typeof perBar)[number]) => {
    const present = parts.filter((part) => part.count > 0);
    const total = compact(sum(present, (part) => part.count));
    const show = (event: Event) => {
      tip.replaceChildren(
        h("strong", {}, `${label(bar)}: ${total}`),
        ...present.map(({ provider: p, count }) => h("div", { class: "pair" }, h("span", {}, swatch(p.id), p.name), h("span", {}, compact(count)))));
      tip.hidden = false;
      const target = event.currentTarget as HTMLElement;
      const limit = target.parentElement!.clientWidth - tip.offsetWidth;
      tip.style.left = `${Math.max(0, Math.min(limit, target.offsetLeft + target.offsetWidth / 2 - tip.offsetWidth / 2))}px`;
    };
    const hide = () => { tip.hidden = true; };
    return h("div", {
      class: "column", role: "img", tabindex: 0,
      "aria-label": `${label(bar)}: ${total} tokens. ${present.map(({ provider: p, count }) => `${p.name} ${compact(count)}`).join(", ")}`,
      onmouseenter: show, onmouseleave: hide, onfocus: show, onblur: hide,
    }, ...present.map(({ provider: p, count }) =>
      h("div", { style: `height:${(count / peak) * 100}%;background:${color(p.id)}` })));
  };

  return h("div", { class: "chart", role: "group", "aria-label": monthly ? "Tokens per month" : "Tokens per day" },
    h("div", { class: "legend" }, ...providers.map((p) => h("span", {}, swatch(p.id), p.name))),
    h("div", { class: "plot" },
      h("span", { class: "tick", style: "top:0" }, compact(peak)),
      h("span", { class: "tick", style: "top:50%" }, compact(peak / 2)),
      ...perBar.map(column), tip),
    h("div", { class: "axis" }, h("span", {}, label(bars[0]!)), h("span", {}, monthly ? "This month" : "Today")));
}

/** The next round number up whose half is also easy to read. */
function niceCeiling(value: number): number {
  const power = 10 ** Math.floor(Math.log10(Math.max(1, value)));
  return [1, 2, 3, 4, 6, 8, 10].map((step) => step * power).find((step) => step >= value)!;
}

// Settings

function settings(snapshot: Snapshot): Child[] {
  const toggle = (id: string, name: string, hint: string, on: boolean, change: (on: boolean) => void) =>
    h("label", { class: "toggle", for: id },
      h("span", {}, name, h("span", { class: "muted" }, hint)),
      h("input", {
        id, type: "checkbox", role: "switch", checked: on,
        onchange: (event: Event) => change((event.target as HTMLInputElement).checked),
      }));
  const save = (change: Partial<Snapshot["settings"]>) => {
    snapshot.settings = { ...snapshot.settings, ...change };
    void invoke("set_settings", { settings: snapshot.settings });
    render();
  };
  return [
    h("section", {},
      toggle("autostart", "Start when you sign in", "Opens in the tray, without this panel.", autostart, setAutostart),
      toggle("alerts", "Low limit alerts", "Notifies you at 30% and 10% left.", snapshot.settings.alerts, (alerts) => save({ alerts })),
      toggle("show-left", "Show what's left", "Shows 70% left instead of 30% used.", snapshot.settings.showLeft, (showLeft) => save({ showLeft })),
      settingsError ? h("p", { class: "note", role: "alert" }, settingsError) : null),
    h("section", {},
      h("h2", {}, "Your data"),
      h("p", { class: "muted" },
        "Usage is read from your agents' own files and kept on this computer. Limits come straight from each provider, using the sign-in its agent already has. That sign-in is never changed or sent anywhere else.")),
    snapshot.problems.length > 0 && h("section", {},
      h("h2", {}, "Problems"), ...snapshot.problems.map((problem) => h("p", { class: "note" }, problem))),
  ];
}

async function setAutostart(enabled: boolean) {
  try {
    await invoke("set_autostart", { enabled });
    settingsError = "";
  } catch {
    settingsError = "Couldn't change the startup setting. Try again, or set it in your system's startup apps.";
  }
  autostart = await invoke<boolean>("autostart");
  render();
}

// Start

document.addEventListener("keydown", (event) => {
  if (event.key === "Escape") void invoke("hide");
});

await listen<Snapshot>("snapshot", ({ payload }) => {
  data = payload;
  refreshing = payload.refreshing;
  render();
});
data = await invoke<Snapshot>("snapshot");
refreshing = data.refreshing;
autostart = await invoke<boolean>("autostart");
render();
setInterval(render, 30_000); // Countdowns.
