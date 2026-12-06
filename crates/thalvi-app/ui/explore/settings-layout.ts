// Sweep the rendered Settings controls, labels and messages at the supported window sizes, in every look and content mode.

import { createServer } from "vite";
import { chromium, webkit, type Browser, type Page } from "playwright-core";
import { measureSettingsBoxes } from "./settings-boxes.ts";

declare const process: { exitCode: number | undefined };

// The 1000×760 size recorded in #728 checks Speech & spelling only.
const viewports = [
  { width: 400, height: 680, pages: null },
  { width: 561, height: 680, pages: ["Listening & keys"] },
  { width: 613, height: 858, pages: null },
  { width: 640, height: 850, pages: null },
  { width: 780, height: 680, pages: null },
  { width: 1000, height: 760, pages: ["Speech & spelling"] },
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
  const failures = await page.getByRole("region", { name: "Speech & spelling", exact: true }).locator(".choices").evaluate((list) => {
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
    const settings = document.getElementById("settings");
    const prose = settings === null ? "" : getComputedStyle(settings).fontFamily;
    for (const line of document.querySelectorAll(".choice > .detail > small, .server-list .server > small")) {
      if (getComputedStyle(line).fontFamily !== prose) {
        problems.push(`Recognizer description uses a different font from Settings prose: ${line.textContent}`);
      }
    }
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
  const heading = `${pass.engine} ${pass.size} ${pass.look} ${pass.mode} Speech & spelling > recognizer list`;
  if (failures.length) {
    console.error(`${heading}\n  ${failures.join("\n  ")}`);
    process.exitCode = 1;
  } else {
    console.log(`${heading}: aligned and contained`);
  }
}

/** At 400×680 the first settings of the opened page must sit above the fold, under the nav's chooser. */
async function checkFirstSettingsAboveTheFold(page: Page, pass: Pass, name: string): Promise<void> {
  const problem = await page.evaluate(() => {
    const scroller = document.querySelector<HTMLElement>("main .pages");
    if (scroller !== null) scroller.scrollTop = 0;
    const section = Array.from(document.querySelectorAll<HTMLElement>("main section[data-page]")).find((node) => !node.hidden);
    if (section === undefined) return "no page is shown";
    const row = Array.from(section.querySelectorAll<HTMLElement>(".row, .trow.add-recognizer, .server-list > .server button")).find((node) => node.checkVisibility());
    if (row === undefined) return "the page has no visible row";
    const box = row.getBoundingClientRect();
    const nav = document.querySelector("nav")?.getBoundingClientRect();
    if (box.top >= window.innerHeight) return `the first settings start at y=${String(Math.round(box.top))}, below the ${String(window.innerHeight)} px fold`;
    if (nav !== undefined && box.top < nav.bottom - 0.5) return `the first settings start at y=${String(Math.round(box.top))}, under the nav (bottom ${String(Math.round(nav.bottom))})`;
    return null;
  });
  const heading = `${pass.engine} ${pass.size} ${pass.look} ${pass.mode} ${name} > first settings above the fold`;
  if (problem !== null) {
    console.error(`${heading}\n  ${problem}`);
    process.exitCode = 1;
  } else {
    console.log(`${heading}: passed`);
  }
}

/** At 400×680 in Plain, the ordinary endings stay compact enough that the Quiet before acting group sits above the fold. */
async function checkQuietBeforeActingAboveTheFold(page: Page, pass: Pass): Promise<void> {
  const problem = await page.evaluate(() => {
    const scroller = document.querySelector<HTMLElement>("main .pages");
    if (scroller !== null) scroller.scrollTop = 0;
    const section = Array.from(document.querySelectorAll<HTMLElement>("main section[data-page]")).find((node) => !node.hidden);
    const heading = Array.from(section?.querySelectorAll("h4") ?? []).find((node) => node.textContent === "Quiet before acting");
    if (heading === undefined) return "no Quiet before acting heading on the shown page";
    const box = heading.getBoundingClientRect();
    if (box.bottom > window.innerHeight + 0.5) return `Quiet before acting ends at y=${String(Math.round(box.bottom))}, below the ${String(window.innerHeight)} px fold`;
    return null;
  });
  const heading = `${pass.engine} ${pass.size} ${pass.look} ${pass.mode} Paste & actions > Quiet before acting above the fold`;
  if (problem !== null) {
    console.error(`${heading}\n  ${problem}`);
    process.exitCode = 1;
  } else {
    console.log(`${heading}: passed`);
  }
}

/** At 400×680 in Plain, every default ending row keeps its phrase and actions on one line and shows its action label in full. */
async function checkEndingRowsInline(page: Page, pass: Pass): Promise<void> {
  const problem = await page.evaluate(() => {
    const section = Array.from(document.querySelectorAll<HTMLElement>("main section[data-page]")).find((node) => !node.hidden);
    const rows = Array.from(section?.querySelectorAll<HTMLElement>(".trow.ending") ?? []);
    if (rows.length !== 7) return `expected the 7 default ending rows, found ${String(rows.length)}`;
    const canvas = document.createElement("canvas").getContext("2d");
    if (canvas === null) return "no 2d context to measure picker labels";
    const problems: string[] = [];
    for (const row of rows) {
      const phrase = row.querySelector<HTMLElement>(":scope > .phrase")?.getBoundingClientRect();
      const actions = row.querySelector<HTMLElement>(".ending-actions")?.getBoundingClientRect();
      if (phrase === undefined || actions === undefined || actions.top > phrase.bottom - 1) {
        problems.push(`ending row "${row.querySelector(":scope > .phrase")?.textContent ?? "?"}" wraps its actions under the phrase`);
      }
      const picker = row.querySelector<HTMLSelectElement>(".ending-actions select");
      const option = picker?.selectedOptions[0];
      if (picker !== null && option !== undefined) {
        const style = getComputedStyle(picker);
        canvas.font = `${style.fontStyle} ${style.fontWeight} ${style.fontSize} ${style.fontFamily}`;
        const text = option.textContent;
        const label = canvas.measureText(text).width;
        const room = picker.clientWidth - parseFloat(style.paddingInlineStart) - parseFloat(style.paddingInlineEnd);
        if (label > room) problems.push(`ending picker "${text}" needs ${String(Math.round(label))} px, has ${String(Math.round(room))} px`);
      }
    }
    return problems.length ? problems.join("; ") : null;
  });
  const heading = `${pass.engine} ${pass.size} ${pass.look} ${pass.mode} Paste & actions > ending rows inline`;
  if (problem !== null) {
    console.error(`${heading}\n  ${problem}`);
    process.exitCode = 1;
  } else {
    console.log(`${heading}: passed`);
  }
}

async function sweep(page: Page, url: string, pass: Pass): Promise<void> {
  await page.clock.setFixedTime(new Date("2026-11-17T12:00:00Z"));
  await page.goto(url);
  const nav = page.getByRole("navigation", { name: "Settings pages" });
  const buttons = nav.getByRole("button");
  const picker = nav.getByRole("combobox", { name: "Settings page" });
  await nav.getByRole("searchbox").waitFor();
  // The searchbox mounts with the shell before the pages load; wait for a real page button to be attached so a zero-page sweep cannot pass.
  await nav.getByRole("button", { includeHidden: true }).first().waitFor({ state: "attached" });
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
  // At the narrow width the grouped sidebar is replaced by the labeled page chooser; reach every page through the real one.
  const narrow = await picker.isVisible();
  if (!narrow && pass.look === "plain") {
    const writing = nav.getByRole("button", { name: "Writing & formatting", exact: true });
    await writing.click();
    const fits = await writing.evaluate((button) => {
      const label = Array.from(button.childNodes).find((node) => node.nodeType === Node.TEXT_NODE);
      if (label === undefined) return false;
      const range = document.createRange();
      range.selectNode(label);
      const [text, wrapped] = Array.from(range.getClientRects());
      return text !== undefined && wrapped === undefined && text.right <= button.getBoundingClientRect().right;
    });
    if (!fits) throw new Error("Writing & formatting wraps or runs out of the sidebar");
  }
  const names = narrow ? await picker.locator("option").allInnerTexts() : await buttons.allInnerTexts();
  const details = page.locator('details[data-fold="chat/writing/endpoint"]');
  for (const rawName of names) {
    const name = rawName.trim();
    if (pass.pages !== null && !pass.pages.includes(name)) continue;
    if (narrow) await picker.selectOption({ label: name });
    else await nav.getByRole("button", { name, exact: true }).click();
    await page.getByRole("region", { name, exact: true }).waitFor();
    if (pass.size === "1280×900" && pass.look === "plain") {
      const widest = await page.getByRole("region", { name, exact: true }).locator(".row:visible").evaluateAll((rows) =>
        Math.max(0, ...rows.map((row) => row.getBoundingClientRect().width)));
      if (widest > 760) throw new Error(`${name} has a ${String(Math.round(widest))} px row at desktop width`);
    }
    if (pass.size === "400×680") await checkFirstSettingsAboveTheFold(page, pass, name);
    if (pass.size === "400×680" && pass.look === "plain") {
      const wrapped = await page.getByRole("region", { name, exact: true })
        .locator(".row:visible").evaluateAll((rows) => rows.flatMap((row) => {
          const toggle = row.querySelector<HTMLInputElement>(":scope > .ctl input[type=checkbox]");
          const label = row.querySelector(":scope > .what");
          const otherControls = row.querySelector(":scope > .ctl :is(input:not([type=checkbox]), select, textarea, button)");
          if (!toggle?.checkVisibility() || label === null || otherControls !== null) return [];
          const controlBox = toggle.getBoundingClientRect();
          const labelBox = label.getBoundingClientRect();
          return controlBox.left < labelBox.right - 1 || controlBox.top >= labelBox.bottom
            ? [row.getAttribute("data-label")]
            : [];
        }));
      if (wrapped.length) throw new Error(`${name} has switches below their labels: ${wrapped.join(", ")}`);
    }
    if (pass.size === "400×680" && pass.look === "plain" && pass.mode === "normal" && name === "Paste & actions") {
      await checkQuietBeforeActingAboveTheFold(page, pass);
      await checkEndingRowsInline(page, pass);
    }
    if (name === "Providers" && await details.evaluate((node: HTMLDetailsElement) => node.open)) {
      await details.locator("summary").click();
    }
    await check(page, name, pass);
    if (name === "Listening & keys" && pass.look === "plain") {
      const keyRows = page.locator(".keys > .row:visible");
      const positions = await keyRows.evaluateAll((rows) => rows.map((row) =>
        Array.from(row.querySelectorAll(".keys-summary :is(kbd, button)"), (control) => {
          const box = control.getBoundingClientRect();
          return [Math.round(box.left), Math.round(box.top + box.height / 2)];
        })));
      const [first, ...others] = positions;
      if (first === undefined || others.length === 0 || others.some((row) => row.some(([left], index) => left !== first[index]?.[0]))) {
        throw new Error(`${name} keybinding controls do not align vertically across rows`);
      }
      if (pass.size === "1280×900" && positions.some((row) => new Set(row.map(([, center]) => center)).size > 1)) {
        throw new Error(`${name} splits a keybinding's controls across lines at desktop width`);
      }
    }
    if (name === "Listening & keys") {
      const edit = page.getByRole("button", { name: "Edit Key 1", exact: true });
      await edit.click();
      if (!await page.getByRole("group", { name: "Edit Key 1" }).getByRole("combobox", { name: "Action" }).evaluate((field) => field === document.activeElement)) {
        throw new Error("Opening a keybind's editor should put focus on its Action");
      }
      await check(page, `${name} > Edit Key 1`, pass);
      await page.keyboard.press("Escape");
      await page.getByRole("group", { name: "Edit Key 1" }).waitFor({ state: "hidden" });
    }
    if (name === "Writing & formatting") {
      const prompt = page.getByRole("textbox", { name: "Writing prompt", exact: true });
      if (await prompt.isVisible()) throw new Error("The Writing prompt editor should start closed");
      await page.getByText("Edit writing prompt", { exact: true }).click();
      await prompt.waitFor();
      await check(page, `${name} > Edit writing prompt`, pass);
    }
    if (name === "Speech & spelling") {
      await checkRecognizerList(page, pass);
      await page.getByRole("region", { name, exact: true }).locator(".choices select").first().selectOption({ label: "Your own model folder…" });
      await page.getByRole("textbox", { name: "Your own model folder" }).waitFor();
      await check(page, `${name} > Your own model folder`, pass);
    }
    if (name === "Providers") {
      const editor = page.locator(".choices > .editor:visible");
      for (const kind of kinds) {
        await page.getByRole("button", { name: "Add a speech server", exact: true }).click();
        await editor.getByRole("combobox", { name: "Kind" }).selectOption({ label: kind });
        await editor.getByRole("heading").waitFor();
        await check(page, `${name} > Add a speech server > ${kind}`, pass);
        await editor.getByRole("button", { name: "Cancel", exact: true }).click();
      }
      await page.getByRole("region", { name, exact: true }).locator(".choices .tail button").first().click();
      await editor.getByRole("heading").waitFor();
      await check(page, `${name} > Edit`, pass);
      await editor.getByRole("button", { name: "Cancel", exact: true }).click();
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
