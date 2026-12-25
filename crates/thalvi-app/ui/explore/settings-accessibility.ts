// Runs axe-core's default rules over every Settings page, and once with the error bar open, in every look and scheme
// at both window sizes.

import { createServer } from "vite";
import { chromium, type Browser, type Page } from "playwright-core";
import axe from "axe-core";

const looks = ["plain", "gunmetal", "holo", "neon"] as const;
const schemes = ["light", "dark"] as const;
const viewports = [
  { width: 400, height: 680 },
  { width: 1280, height: 900 },
] as const;
const PINNED_TIME = new Date("2026-11-17T12:00:00Z");
/** The fake backend's "can't reach speech server" status, which opens the error bar. */
const FAILED_STATUS = 17;

async function open(page: Page, url: string): Promise<void> {
  await page.clock.setFixedTime(PINNED_TIME);
  await page.goto(url);
  const nav = page.getByRole("navigation", { name: "Settings pages" });
  await nav.getByRole("searchbox").waitFor({ timeout: 30000 });
  await nav.getByRole("button", { includeHidden: true }).first().waitFor({ state: "attached" });
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
  await page.addScriptTag({ content: axe.source });
}

async function scan(page: Page, where: string): Promise<string[]> {
  const violations = await page.evaluate(async () => {
    const results = await (window as unknown as { axe: typeof axe }).axe.run(document);
    return results.violations;
  });
  return violations.flatMap((violation) => violation.nodes.map((node) => {
    const element = node.target.map((part) => Array.isArray(part) ? part.join(" >>> ") : part).join(" >>> ");
    const summary = (node.failureSummary ?? violation.help).replace(/\s+/g, " ").trim();
    return `${where} rule=${violation.id} element=${element}: ${summary}`;
  }));
}

async function scanPage(page: Page, where: string): Promise<string[]> {
  const nav = page.getByRole("navigation", { name: "Settings pages" });
  const picker = nav.getByRole("combobox", { name: "Settings page" });
  const narrow = await picker.isVisible();
  const names = narrow
    ? await picker.locator("option").allInnerTexts()
    : await nav.getByRole("button").allInnerTexts();
  const failures: string[] = [];
  for (const rawName of names) {
    const name = rawName.trim();
    if (narrow) await picker.selectOption({ label: name });
    else await nav.getByRole("button", { name, exact: true }).click();
    await page.getByRole("region", { name, exact: true }).waitFor();
    failures.push(...await scan(page, `${where} page=${name}`));
  }
  return failures;
}

const server = await createServer({ server: { host: "127.0.0.1", port: 0 }, logLevel: "silent" });
try {
  await server.listen();
  const base = server.resolvedUrls?.local[0];
  if (base === undefined) throw new Error("Settings dev server has no local URL");
  const browser: Browser = await chromium.launch();
  try {
    const concurrency = Math.max(2, Math.min(navigator.hardwareConcurrency, 6));
    const tasks = looks.flatMap((look) => schemes.flatMap((scheme) => viewports.map((viewport) => ({ look, scheme, viewport }))));
    const failures: string[] = [];
    let next = 0;
    const worker = async (): Promise<void> => {
      for (;;) {
        const task = tasks[next];
        next += 1;
        if (task === undefined) return;
        const { look, scheme, viewport } = task;
        const size = `${String(viewport.width)}×${String(viewport.height)}`;
        const page = await browser.newPage({ viewport, colorScheme: scheme, locale: "en-US", timezoneId: "UTC" });
        page.setDefaultTimeout(5000);
        try {
          const where = `look=${look} scheme=${scheme} size=${size}`;
          await open(page, `${base}settings.html?fake&at=0&look=${look}`);
          failures.push(...await scanPage(page, where));
          await open(page, `${base}settings.html?fake&at=${String(FAILED_STATUS)}&look=${look}`);
          await page.getByRole("alert", { name: "Error message" }).waitFor();
          failures.push(...await scan(page, `${where} error bar`));
        } catch (error) {
          failures.push(`look=${look} scheme=${scheme} size=${size}: ${error instanceof Error ? error.message : String(error)}`);
        } finally {
          await page.close();
        }
      }
    };
    await Promise.all(Array.from({ length: concurrency }, worker));
    if (failures.length) {
      for (const failure of failures) console.error(failure);
      throw new Error(`Settings accessibility scan found ${String(failures.length)} problems`);
    }
    console.log(`Settings passes axe-core's default rules on every page, and with the error bar open, in ${String(looks.length)} looks, ${String(schemes.length)} schemes and ${String(viewports.length)} window sizes.`);
  } finally {
    await browser.close();
  }
} finally {
  await server.close();
}
