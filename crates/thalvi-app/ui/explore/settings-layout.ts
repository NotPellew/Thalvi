// Sweep the rendered Settings controls, labels and messages at the supported window sizes, in every look and content mode.

import { createServer } from "vite";
import { chromium, webkit, type Browser, type Page } from "playwright-core";
import { measureSettingsBoxes } from "./settings-boxes.ts";

declare const process: { exitCode: number | undefined };

// The two sizes #728 recorded the Recognition page at check only that page.
const viewports = [
  { width: 400, height: 680, pages: null },
  { width: 613, height: 858, pages: ["Recognition"] },
  { width: 640, height: 850, pages: null },
  { width: 780, height: 680, pages: null },
  { width: 1000, height: 760, pages: ["Recognition"] },
  { width: 1280, height: 900, pages: null },
];
const looks = ["plain", "gunmetal", "holo", "neon"] as const;
const modes = [
  { name: "normal", query: "at=0" },
  { name: "long", query: "at=17&long" },
] as const;
const kinds = ["Streaming server", "After-you-stop server"] as const;
const controls = "button, input:not([type=hidden]), select, textarea, summary, a[href], label, legend, small, code.line, .what > span, .trow > .phrase, .trow > .unit, .badge, .note, .err, .msg, .applied, .next-dictation, .entry p, .entry header, [role=button], [role=switch], [role=tab], [tabindex]:not([tabindex='-1'])";

interface Pass {
  engine: string;
  size: string;
  look: string;
  mode: string;
  /** The pages this size checks; null checks every page. */
  pages: readonly string[] | null;
}

async function check(page: Page, state: string, pass: Pass): Promise<void> {
  const { boxes, overflow } = await page.locator(controls).evaluateAll(measureSettingsBoxes, true);
  const failures = boxes.flatMap(({ label, x, y, w, h, problems }) =>
    problems.map((problem) => `${label} ${JSON.stringify({ x, y, w, h })}: ${problem}`));
  const heading = `${pass.engine} ${pass.size} ${pass.look} ${pass.mode} ${state}`;
  if (failures.length || overflow.length || boxes.length === 0) {
    console.error(`${heading}\n  ${[...failures, ...overflow, ...(boxes.length === 0 ? ["no controls found"] : [])].join("\n  ")}`);
    process.exitCode = 1;
  } else {
    console.log(`${heading}: ${String(boxes.length)} controls and labels passed`);
  }
}

// One list of recognizers: its rows line up on one grid and stay inside the card and the window. WebKitGTK sizes
// a picker from its unbroken option text where Playwright's WebKit shrinks it, so the model picker gets that width.
async function checkRecognizerList(page: Page, pass: Pass): Promise<void> {
  const failures = await page.locator(".choices").evaluate((list) => {
    const problems: string[] = [];
    const card = list.closest(".grp");
    const pages = document.querySelector("main .pages");
    const picker = list.querySelector<HTMLSelectElement>(".choice > .detail > select");
    picker?.style.setProperty("width", "600px");
    const aligned = (selector: string, what: string): void => {
      const lefts = Array.from(list.querySelectorAll(selector), (node) => Math.round(node.getBoundingClientRect().left));
      if (new Set(lefts).size > 1) problems.push(`${what} are not aligned: x=${lefts.join(", ")}`);
    };
    aligned(".choice > input[type=radio]", "radios");
    aligned(".choice > .detail", "row details");
    aligned(".choice > .tail button", "Edit buttons");
    if (card !== null) {
      const bounds = card.getBoundingClientRect();
      for (const node of card.querySelectorAll("*")) {
        const box = node.getBoundingClientRect();
        if (box.width === 0) continue;
        if (box.left < bounds.left - 0.5 || box.right > bounds.right + 0.5) {
          problems.push(`${node.tagName.toLowerCase()}.${node.className} leaves the card (${String(Math.round(box.left))}–${String(Math.round(box.right))} of ${String(Math.round(bounds.left))}–${String(Math.round(bounds.right))})`);
        }
      }
    }
    for (const [label, element] of [["Recognizer card", card], ["Settings scroll container", pages], ["window", document.documentElement]] as const) {
      if (element !== null && element.scrollWidth > element.clientWidth + 1) {
        problems.push(`${label} scrolls sideways (scrollWidth=${String(element.scrollWidth)}, clientWidth=${String(element.clientWidth)})`);
      }
    }
    picker?.style.removeProperty("width");
    return problems;
  });
  const heading = `${pass.engine} ${pass.size} ${pass.look} ${pass.mode} Recognition > recognizer list`;
  if (failures.length) {
    console.error(`${heading}\n  ${failures.join("\n  ")}`);
    process.exitCode = 1;
  } else {
    console.log(`${heading}: aligned and contained`);
  }
}

async function sweep(page: Page, url: string, pass: Pass): Promise<void> {
  await page.clock.setFixedTime(new Date("2026-11-17T12:00:00Z"));
  await page.goto(url);
  const nav = page.getByRole("navigation", { name: "Settings pages" });
  const buttons = nav.getByRole("button");
  await buttons.first().waitFor();
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
  const details = page.locator('details[data-fold="chat/writing/endpoint"]');
  for (const button of await buttons.all()) {
    const name = (await button.innerText()).trim();
    if (pass.pages !== null && !pass.pages.includes(name)) continue;
    await button.click();
    await page.getByRole("region", { name, exact: true }).waitFor();
    if (name === "Chat model" && await details.evaluate((node: HTMLDetailsElement) => node.open)) {
      await details.locator("summary").click();
    }
    await check(page, name, pass);
    if (name === "Recognition") {
      await checkRecognizerList(page, pass);
      const editor = page.locator(".choices > .editor");
      for (const kind of kinds) {
        await page.getByRole("button", { name: "Add a recognizer", exact: true }).click();
        await editor.getByRole("combobox", { name: "Kind" }).selectOption({ label: kind });
        await editor.getByRole("heading").waitFor();
        await check(page, `${name} > Add a recognizer > ${kind}`, pass);
        await editor.getByRole("button", { name: "Cancel", exact: true }).click();
      }
      await page.locator(".choices .tail button").first().click();
      await editor.getByRole("heading").waitFor();
      await check(page, `${name} > Edit`, pass);
      await editor.getByRole("button", { name: "Cancel", exact: true }).click();
      await page.locator(".choices select").first().selectOption({ label: "Your own model folder…" });
      await page.getByRole("textbox", { name: "Your own model folder" }).waitFor();
      await check(page, `${name} > Your own model folder`, pass);
    }
    if (name === "Chat model") {
      await details.locator("summary").click();
      await details.getByRole("textbox", { name: "Writing endpoint address" }).waitFor();
      await check(page, `${name} > Details`, pass);
    }
  }
}

const engines: { name: string; launch: () => Promise<Browser> }[] = [
  { name: "chromium", launch: () => chromium.launch() },
  { name: "webkit", launch: () => webkit.launch() },
];

const server = await createServer({ server: { host: "127.0.0.1", port: 0 }, logLevel: "silent" });
try {
  await server.listen();
  const base = server.resolvedUrls?.local[0];
  if (base === undefined) throw new Error("Settings dev server has no local URL");
  for (const engine of engines) {
    const browser = await engine.launch();
    try {
      for (const viewport of viewports) {
        const size = `${String(viewport.width)}×${String(viewport.height)}`;
        const page = await browser.newPage({ viewport: { width: viewport.width, height: viewport.height }, locale: "en-US", timezoneId: "UTC" });
        page.setDefaultTimeout(5000);
        try {
          for (const look of looks) {
            const sweeps = engine.name === "webkit" ? modes.filter((mode) => mode.name === "long") : modes;
            for (const mode of sweeps) {
              const pass: Pass = { engine: engine.name, size, look, mode: mode.name, pages: viewport.pages };
              try {
                await sweep(page, `${base}settings.html?fake&${mode.query}&look=${look}&suggestions`, pass);
              } catch (error) {
                throw new Error(`Settings layout failed at ${engine.name} ${size} ${look} ${mode.name}`, { cause: error });
              }
            }
          }
        } finally {
          await page.close();
        }
      }
    } finally {
      await browser.close();
    }
  }
} finally {
  await server.close();
}
