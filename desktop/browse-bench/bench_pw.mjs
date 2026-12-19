// Same flow in Playwright, in-process, throwaway context. Reference for the Browse lane.
// Usage: node bench_pw.mjs N DELAY_MS [chromium|msedge] [headless|headed]
//   chromium: Playwright's bundled Chromium; msedge: the installed Edge (channel "msedge"), fresh temp profile.
// Needs playwright-core (pinned in package.json) and, for chromium, `npx playwright-core install chromium`.
import { chromium } from "playwright-core";

const [n, delay] = [Number(process.argv[2]), Number(process.argv[3])];
const channel = process.argv[4] === "msedge" ? "msedge" : undefined;
const headless = process.argv[5] !== "headed";
const base = process.env.FAKEAPP ?? "http://127.0.0.1:18777";
const c0 = performance.now();
const browser = await chromium.launch({ headless, channel });
const ctx = await browser.newContext();
const cold = performance.now() - c0;
const rows = [];
for (let i = 0; i < n; i++) {
  const T = {}; let t = performance.now(); const lap = (k) => { const x = performance.now(); T[k] = x - t; t = x; };
  const s = t;
  const page = await ctx.newPage(); lap("new_tab");
  await page.goto(`${base}/?delay=${delay}`); lap("open");
  await page.getByLabel("Search tickets").fill("backup job"); lap("find_fill");
  await page.getByRole("button", { name: "Search" }).click(); lap("click_search");
  await page.getByRole("link", { name: /DEMO-115/ }).click(); lap("find_click_result");
  const h = await page.getByRole("heading", { level: 1 }).textContent(); lap("verify");
  T.total = performance.now() - s; T.ok = h.includes("DEMO-115: Backup job fails nightly");
  await page.close(); rows.push(T);
}
const version = browser.version();
await browser.close();
const med = (a) => { const b = [...a].sort((x, y) => x - y); const m = b.length >> 1; return b.length % 2 ? b[m] : (b[m - 1] + b[m]) / 2; };
const pct = (a, q) => { const b = [...a].sort((x, y) => x - y); return b[Math.max(0, Math.ceil(q * b.length) - 1)]; };
console.log(`playwright ${channel ?? "chromium"} ${version} ${headless ? "headless" : "headed"} delay=${delay} n=${n} ` +
  `ok ${rows.filter((r) => r.ok).length}/${n} cold_launch ${cold.toFixed(0)} ms`);
for (const k of Object.keys(rows[0]).filter((k) => k !== "ok")) {
  const v = rows.map((r) => r[k]);
  console.log(`  ${k.padEnd(18)} p50 ${med(v).toFixed(0).padStart(6)}  p95 ${pct(v, 0.95).toFixed(0).padStart(6)}  ` +
    `range ${Math.min(...v).toFixed(0)}-${Math.max(...v).toFixed(0)} ms`);
}
