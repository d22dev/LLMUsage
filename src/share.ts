/** The picture of lifetime usage people can share. It has totals only: no names, paths or plans. */

import { type Provider, type Snapshot, buckets, collected, compact, dayLabel, elapsed, period, sum, tokens, totals } from "./data";

const WIDTH = 1600;
const HEIGHT = 900;
const EDGE = 90;

/** Only called when there is usage to show. */
export function drawShare(snapshot: Snapshot, providers: Provider[]): HTMLCanvasElement {
  const { rows, first, days, perDay, bars } = collected(snapshot)!;
  const total = sum(rows, tokens);
  const shares = providers
    .map((p) => ({ ...p, count: sum(rows.filter((r) => r.provider === p.id), tokens) }))
    .filter((p) => p.count > 0)
    .sort((a, b) => b.count - a.count);
  const [topModel] = totals(rows, (r) => r.model || "Unknown")[0]!;

  const canvas = document.createElement("canvas");
  canvas.width = WIDTH;
  canvas.height = HEIGHT;
  const c = canvas.getContext("2d")!;
  // The app's own colors, so the picture is light or dark like the panel.
  const theme = getComputedStyle(document.documentElement);
  const color = (name: string) => theme.getPropertyValue(`--${name}`).trim();
  const text = (value: string, x: number, y: number, font: string, ink = "ink", align: CanvasTextAlign = "left", room = WIDTH) => {
    c.font = `${font} system-ui, "Segoe UI", sans-serif`;
    c.fillStyle = color(ink);
    c.textAlign = align;
    let shown = value;
    while (shown && c.measureText(shown === value ? value : `${shown}…`).width > room) shown = shown.slice(0, -1);
    c.fillText(shown === value ? value : `${shown.trimEnd()}…`, x, y);
  };
  const block = (x: number, y: number, width: number, height: number, fill: string, radius: number | number[]) => {
    c.fillStyle = fill;
    c.beginPath();
    c.roundRect(x, y, width, height, radius);
    c.fill();
  };

  c.fillStyle = color("page");
  c.fillRect(0, 0, WIDTH, HEIGHT);
  // A glow in the most used agent's color.
  const glow = c.createRadialGradient(WIDTH * 0.9, 0, 0, WIDTH * 0.9, 0, 1000);
  glow.addColorStop(0, `${color(shares[0]!.id)}59`);
  glow.addColorStop(1, `${color(shares[0]!.id)}00`);
  c.fillStyle = glow;
  c.fillRect(0, 0, WIDTH, HEIGHT);

  text("My AI agent usage", EDGE, 125, "600 38px");
  text(`${dayLabel(first, true)} – ${dayLabel(snapshot.today, true)}`, WIDTH - EDGE, 125, "400 32px", "ink", "right");
  text(compact(total), EDGE - 8, 335, "700 220px");
  text("tokens, cached input included", EDGE, 395, "400 34px", "ink-2");

  const { activeMs } = period(snapshot);
  const stats: [name: string, value: string, note?: string][] = [
    // Left out, rather than shown as unavailable, if it couldn't be worked out.
    ...(activeMs === null ? [] : [["Time worked", elapsed(activeMs), "The total time working with AI agents."] as [string, string, string]]),
    ["Model calls", sum(rows, (r) => r.requests).toLocaleString("en")],
    ["Days used", `${perDay.length} of ${days.length}`],
    ["Busiest day", compact(perDay[0]![1])],
    ["Top model", topModel],
  ];
  // Five rows and one note end above the chart at 460.
  let y = 200;
  for (const [name, value, note] of stats) {
    text(name, 940, y, "400 30px", "ink-2");
    text(value, WIDTH - EDGE, y, "600 32px", "ink", "right", 370);
    if (note) {
      text(note, 940, y + 26, "400 17px", "ink-2", "left", WIDTH - EDGE - 940);
      y += 22;
    }
    y += 54;
  }

  // Bars over time, stacked in the same order as the panel's chart.
  const [top, base] = [460, 710];
  const perBar = buckets(bars, rows, providers).map(({ parts }) =>
    parts.filter((part) => part.count > 0).map(({ provider, count }) => ({ id: provider.id, count })));
  const peak = Math.max(...perBar.map((parts) => sum(parts, (p) => p.count)));
  const slot = (WIDTH - 2 * EDGE) / bars.length;
  const gap = Math.min(20, slot * 0.25);
  perBar.forEach((parts, i) => {
    let y = base;
    parts.forEach(({ id, count }, layer) => {
      const height = (count / peak) * (base - top);
      const last = layer === parts.length - 1;
      const seam = last ? 0 : Math.min(3, height / 2);
      const round = last ? Math.min(10, height, (slot - gap) / 2) : 0;
      block(EDGE + i * slot + gap / 2, y - height + seam, slot - gap, height - seam, color(id), [round, round, 0, 0]);
      y -= height;
    });
  });
  c.fillStyle = color("axis");
  c.fillRect(EDGE, base, WIDTH - 2 * EDGE, 2);

  const column = (WIDTH - 2 * EDGE) / Math.max(4, shares.length);
  shares.forEach((p, i) => {
    const x = EDGE + i * column;
    const percent = (p.count / total) * 100;
    block(x, 759, 22, 22, color(p.id), 6);
    text(p.name, x + 34, 780, shares.length > 5 ? "600 20px" : "600 30px", "ink", "left", column - 50);
    text(`${percent < 1 ? "<1" : Math.round(percent)}% · ${compact(p.count)}`, x + 34, 822, "400 28px", "ink-2", "left", column - 50);
  });
  text("Made with LLM Usage", WIDTH - EDGE, 868, "400 22px", "ink-2", "right");
  return canvas;
}

export const toPng = (canvas: HTMLCanvasElement) =>
  new Promise<Blob>((resolve, reject) =>
    canvas.toBlob((blob) => (blob ? resolve(blob) : reject(new Error("No image"))), "image/png"));
