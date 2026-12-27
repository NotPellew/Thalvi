// Sweep the rendered Settings controls, labels and messages at the supported window sizes, in every look and content mode.

import { createServer } from "vite";
import { chromium, webkit, type Browser, type Locator, type Page } from "playwright-core";
import { fullTextMissing, installStateProbe, measureSettingsBoxes, type StateProbe } from "./settings-boxes.ts";

declare const process: { exitCode: number | undefined };

// The 1000×760 size recorded in #728 checks Speech & spelling only.
const viewports = [
  { width: 400, height: 680, pages: null, states: true },
  { width: 561, height: 680, pages: ["Listening & keys"], states: false },
  { width: 613, height: 858, pages: null, states: false },
  { width: 780, height: 680, pages: null, states: false },
  { width: 1000, height: 760, pages: ["Speech & spelling"], states: false },
  { width: 1280, height: 900, pages: null, states: true },
];
const looks = ["plain", "gunmetal", "holo", "neon"] as const;
const modes = [
  { name: "normal", query: "at=0" },
  { name: "long", query: "at=17&long" },
] as const;
const kinds = ["Streaming server", "After-you-stop server"] as const;
const controls = "button, input:not([type=hidden]), select, textarea, summary, a[href], label, legend, small, code.line, .what > span, .trow > .phrase, .trow > .unit, .badge, .note, .err, .msg, .applied, .next-dictation, .entry p, .entry header, [role=button], [role=switch], [role=tab], [tabindex]:not([tabindex='-1'])";
const hoverable = "button, input:not([type=hidden]), select, textarea, summary, a[href], [role=button], [role=switch], [role=tab], [tabindex]:not([tabindex='-1']), .choice > .phrase";

/** The in-page state probe that `installStateProbe` defines; only called inside `page.evaluate`. */
declare function probe(): StateProbe;
/** Reads `read` once `node`'s scroll from a key press has come to rest; defined with the probe. */
declare function settled<T>(node: Element, read: () => T): Promise<T>;
/** Whether `reached` holds once `node`'s scroll from a key press has reached it and come to rest; defined with the probe. */
declare function scrolledTo(node: Element, reached: () => boolean): Promise<boolean>;

interface Pass {
  engine: string;
  size: string;
  look: string;
  mode: string;
  /** The pages this size checks; null checks every page. */
  pages: readonly string[] | null;
  /** Whether this pass checks hover, focus and control state stability across page and sub-panels. */
  states: boolean;
  /** Whether this pass checks compact-sidebar hover, focus and page selection without full page state sweeps. */
  sidebarStates: boolean;
}

async function check(page: Page, state: string, pass: Pass): Promise<void> {
  await page.evaluate(() => {
    for (const node of document.querySelectorAll("[data-overflowing-value], [data-scrolling-text]")) {
      node.removeAttribute("data-overflowing-value");
      node.removeAttribute("data-scrolling-text");
    }
  });
  const { boxes, overflow } = await page.locator(controls).evaluateAll(measureSettingsBoxes, true);
  // The long fixture's values outgrow any single-line field. Such a value passes only through a route to all of it: in a
  // text field, clicked into, End scrolls to the value's end with the caret there and Home brings its start back; a picker
  // can't scroll, so hovering it and reaching it with Tab must each show its chosen option's full name. Ordinary values,
  // and placeholders in every mode, must fit.
  const scrolled = new Set<number>();
  const routes = new Map<number, string>();
  if (pass.mode === "long") {
    for (const field of await page.$$("[data-overflowing-value]")) {
      const index = Number(await field.getAttribute("data-overflowing-value"));
      const fieldState = await field.evaluate((node) => {
        const isSelect = node instanceof HTMLSelectElement;
        const sig = !isSelect && node instanceof HTMLInputElement
          ? `${String(node.scrollWidth)}x${String(node.clientWidth)}:${node.value}`
          : "";
        return { isSelect, sig, cached: sig !== "" && node.getAttribute("data-scroll-route-ok") === sig };
      });
      if (fieldState.cached) {
        scrolled.add(index);
        continue;
      }
      if (fieldState.isSelect) {
        await field.scrollIntoViewIfNeeded();
        const box = await field.boundingBox();
        if (box === null) continue;
        await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
        const hovered = await field.evaluate(fullTextMissing);
        await park(page);
        const left = await field.evaluate(fullTextMissing);
        await field.focus();
        await page.keyboard.press("Shift+Tab");
        await page.keyboard.press("Tab");
        const tabbed = await field.evaluate((select) => document.activeElement === select ? null : "Tab does not come back to it");
        const focused = tabbed ?? await field.evaluate(fullTextMissing);
        await field.evaluate((select: HTMLSelectElement) => { select.blur(); });
        const missing = [hovered === null ? null : `hovered: ${hovered}`, left === null ? "its full name stays shown after the pointer leaves" : null,
          focused === null ? null : `reached with Tab: ${focused}`].filter((reason) => reason !== null);
        if (missing.length === 0) scrolled.add(index);
        else routes.set(index, missing.join("; "));
        continue;
      }
      await field.click();
      await page.keyboard.press("End");
      const end = await field.evaluate((input: HTMLInputElement) => scrolledTo(input, () => document.activeElement === input && input.selectionStart === input.value.length &&
        // WebKit stops a couple of pixels short of the scroll end with the caret already at the value's end.
        input.scrollLeft > 0 && input.scrollLeft + input.clientWidth >= input.scrollWidth - 3));
      await page.keyboard.press("Home");
      const start = await field.evaluate((input: HTMLInputElement) => scrolledTo(input, () => input.selectionStart === 0 && input.scrollLeft === 0));
      await field.evaluate((input: HTMLInputElement, { ok, sig }) => {
        input.blur();
        if (ok && sig !== "") input.setAttribute("data-scroll-route-ok", sig);
      }, { ok: end && start, sig: fieldState.sig });
      if (end && start) scrolled.add(index);
    }
  }
  // Prose that scrolls inside its own box passes when Tab can reach it and End and Home scroll it to its end and back.
  for (const prose of await page.$$("[data-scrolling-text]")) {
    const index = Number(await prose.getAttribute("data-scrolling-text"));
    const proseState = await prose.evaluate((node: HTMLElement) => {
      const reachable = node.tabIndex >= 0;
      const sig = `${String(node.scrollWidth)}x${String(node.scrollHeight)}:${String(node.clientWidth)}x${String(node.clientHeight)}:${node.textContent}`;
      return { reachable, sig, cached: reachable && node.getAttribute("data-scroll-route-ok") === sig };
    });
    if (!proseState.reachable) continue;
    if (proseState.cached) {
      scrolled.add(index);
      continue;
    }
    await prose.focus();
    await page.keyboard.press("End");
    const end = await prose.evaluate((node) => scrolledTo(node, () => node.scrollTop + node.clientHeight >= node.scrollHeight - 3 && node.scrollLeft + node.clientWidth >= node.scrollWidth - 3));
    await page.keyboard.press("Home");
    const start = await prose.evaluate((node) => scrolledTo(node, () => node.scrollTop === 0 && node.scrollLeft === 0));
    await prose.evaluate((node: HTMLElement, { ok, sig }) => {
      node.blur();
      if (ok) node.setAttribute("data-scroll-route-ok", sig);
    }, { ok: end && start, sig: proseState.sig });
    if (end && start) scrolled.add(index);
  }
  const failures = boxes.flatMap(({ label, index, x, y, w, h, problems }) =>
    problems.filter((problem) => !(scrolled.has(index) && (problem.startsWith("value ") || problem.startsWith("picker ") || problem.startsWith("scrolls: "))))
      .map((problem) => `${label} ${JSON.stringify({ x, y, w, h })}: ${problem}${routes.has(index) && problem.startsWith("picker ") ? ` (${routes.get(index) ?? ""})` : ""}`));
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

/** At 400×680 in Plain, each default short ending phrase shares one line with its aligned action picker and Remove. */
async function checkEndingRows(page: Page, pass: Pass): Promise<void> {
  const problems = await page.evaluate(() => {
    const section = Array.from(document.querySelectorAll<HTMLElement>("main section[data-page]")).find((node) => !node.hidden);
    const rows = Array.from(section?.querySelectorAll<HTMLElement>(".trow.ending") ?? []);
    if (rows.length !== 7) return [`expected the 7 default ending rows, found ${String(rows.length)}`];
    const columns: { name: string; pickerLeft: number; pickerRight: number; removeLeft: number }[] = [];
    const found = rows.flatMap((row) => {
      const phraseNode = row.querySelector(":scope > .phrase");
      const name = phraseNode?.textContent ?? "?";
      const phrase = phraseNode?.getBoundingClientRect();
      const picker = row.querySelector(".ending-actions select")?.getBoundingClientRect();
      const remove = row.querySelector(".ending-actions button")?.getBoundingClientRect();
      if (phraseNode === null || phrase === undefined || picker === undefined || remove === undefined) {
        return [`ending row "${name}" lacks its phrase, picker or Remove`];
      }
      const range = document.createRange();
      range.selectNodeContents(phraseNode);
      const textBox = range.getBoundingClientRect();
      const lines = new Set(Array.from(range.getClientRects(), (rect) => Math.round(rect.top))).size;
      const issues: string[] = [];
      if (lines > 1) issues.push(`ending row "${name}" wraps its short phrase onto ${String(lines)} lines`);
      if (Math.abs(phrase.top + phrase.height / 2 - (picker.top + picker.height / 2)) > 2 || textBox.right + 6 > picker.left) {
        issues.push(`ending row "${name}" does not fit its phrase and picker on one line with spacing`);
      }
      if (Math.abs(picker.top + picker.height / 2 - (remove.top + remove.height / 2)) > 1 || remove.left < picker.right) {
        issues.push(`ending row "${name}" splits or misaligns its picker and Remove`);
      }
      columns.push({ name, pickerLeft: picker.left, pickerRight: picker.right, removeLeft: remove.left });
      return issues;
    });
    const first = columns[0];
    if (first !== undefined) {
      for (const column of columns.slice(1)) {
        if (Math.abs(column.pickerLeft - first.pickerLeft) > 1 || Math.abs(column.pickerRight - first.pickerRight) > 1) {
          found.push(`ending row "${column.name}" shifts its picker column (${column.pickerLeft.toFixed(1)}–${column.pickerRight.toFixed(1)} vs ${first.pickerLeft.toFixed(1)}–${first.pickerRight.toFixed(1)})`);
        }
        if (Math.abs(column.removeLeft - first.removeLeft) > 1) {
          found.push(`ending row "${column.name}" shifts its Remove column (${column.removeLeft.toFixed(1)} vs ${first.removeLeft.toFixed(1)})`);
        }
      }
    }
    return found;
  });
  if (problems.length) fail(pass, "Paste & actions > ending rows", problems);
  else console.log(`${pass.engine} ${pass.size} ${pass.look} ${pass.mode} Paste & actions > ending rows: short phrases inline with aligned picker and Remove`);
}

/**
 * At 400×680 in Plain, Quiet before acting stays reachable: Tab from the sidebar reaches its first control, scrolled wholly
 * into the window, below the sidebar and uncovered. This replaces a check that the group sat above the fold, which the
 * approved narrow ending rows (phrase on its own line, picker and Remove below) gave up for unclipped action names.
 */
async function checkQuietReachable(page: Page, pass: Pass): Promise<void> {
  await page.evaluate(() => { document.querySelector<HTMLElement>("nav input, nav select")?.focus(); });
  let problem: string | null = "Tab never reaches a Quiet before acting control in 200 presses";
  for (let presses = 0; presses < 200; presses += 1) {
    await page.keyboard.press("Tab");
    const found = await page.evaluate(() => settled(document.querySelector("main .pages") ?? document.body, () => {
      const active = document.activeElement;
      const group = active?.closest(".grp");
      if (active === null || !Array.from(group?.querySelectorAll("h2") ?? []).some((heading) => heading.textContent === "Quiet before acting")) return undefined;
      const box = active.getBoundingClientRect();
      const nav = document.querySelector("nav")?.getBoundingClientRect();
      const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
      if (box.top < (nav?.bottom ?? 0) - 0.5 || box.bottom > innerHeight + 0.5) return `its first control is at y=${box.top.toFixed(1)}–${box.bottom.toFixed(1)}, not between the sidebar and the window's bottom`;
      return hit !== null && (active.contains(hit) || (active instanceof HTMLInputElement && Array.from(active.labels ?? []).some((label) => label.contains(hit)))) ? null : "its first control is covered";
    }));
    if (found !== undefined) {
      problem = found;
      break;
    }
  }
  await page.evaluate(() => { (document.activeElement as HTMLElement | null)?.blur(); });
  if (problem !== null) fail(pass, "Paste & actions > Quiet before acting reachable", [problem]);
  else console.log(`${pass.engine} ${pass.size} ${pass.look} ${pass.mode} Paste & actions > Quiet before acting reachable: Tab shows its first control`);
}

function fail(pass: Pass, what: string, problems: readonly string[]): void {
  console.error(`${pass.engine} ${pass.size} ${pass.look} ${pass.mode} ${what}\n  ${problems.join("\n  ")}`);
  process.exitCode = 1;
}

/** Moves the pointer onto the page's own padding, where it hovers no control. */
async function park(page: Page): Promise<void> {
  const spot = await page.evaluate(() => {
    const pages = document.querySelector("main .pages")?.getBoundingClientRect();
    return pages === undefined ? { x: 0, y: 0 } : { x: pages.left + 2, y: pages.bottom - 2 };
  });
  await page.mouse.move(spot.x, spot.y);
}

/**
 * Rule: hover, keyboard focus and a switch's flip restyle a control in place. Every sidebar and page box, and the control
 * itself, keeps its position and size (in scroll-independent coordinates). Each visible control the sweep measures is
 * hovered with the real pointer and focused as the keyboard focuses it; the sidebar's controls once per pass.
 */
async function checkStates(page: Page, pass: Pass, name: string, withNav: boolean, flip = false, within?: string): Promise<void> {
  await park(page);
  await page.evaluate(({ controls, hoverable, withNav, within }) => {
    probe().rest(controls);
    probe().mark(hoverable, withNav, within);
  }, { controls, hoverable, withNav, within });
  const problems: string[] = [];
  let hovered = 0;
  let focused = 0;
  let step = await page.evaluate(() => probe().step(null, 0));
  while (step.next !== null) {
    const { index, x, y } = step.next;
    await page.mouse.move(x, y);
    step = await page.evaluate((index) => probe().step(index, index + 1), index);
    hovered += 1;
    problems.push(...step.problems);
  }
  // Keyboard focus as the user moves it: Tab from the top of the document (or within a sub-panel) through every control.
  await park(page);
  let cycled = false;
  let ready = true;
  if (within === undefined || within === "nav") {
    await page.evaluate(() => { document.querySelector<HTMLElement>("nav input, nav select")?.focus(); });
  } else {
    ready = await page.evaluate((selector) => {
      const container = document.querySelector(`main section[data-page]:not([hidden]) ${selector}`);
      if (container === null) return false;
      const focusable = 'button, input:not([type=hidden]), select, textarea, summary, a[href], [role=button], [role=switch], [role=tab], [tabindex]:not([tabindex="-1"])';
      const first = Array.from(container.querySelectorAll<HTMLElement>(focusable))
        .find((node) => node.checkVisibility({ visibilityProperty: true }) && node.getClientRects().length > 0 && !node.matches(":disabled") && node.closest("[inert], details:not([open]) > :not(summary)") === null);
      if (first === undefined) return false;
      first.focus();
      return document.activeElement === first;
    }, within);
    if (!ready) {
      problems.push(`no focusable control inside ${within}`);
    } else {
      await page.keyboard.press("Shift+Tab");
      await page.keyboard.press("Tab");
    }
  }
  if (ready) {
    for (let presses = 0; presses < 400 && !cycled; presses += 1) {
      const tab = await page.evaluate(({ withNav, within }) => probe().tabbed(withNav, within), { withNav, within });
      cycled = tab.done;
      if (tab.counted) focused += 1;
      problems.push(...tab.problems);
      if (!cycled) await page.keyboard.press("Tab");
    }
    // A walk that reached nothing, or never came back round, has not tested keyboard focus.
    if (!cycled) problems.push("Tab never came back round to the first control in 400 presses");
    if (focused === 0) problems.push("Tab reached no control on this page");
  }
  await page.evaluate(() => { (document.activeElement as HTMLElement | null)?.blur(); });
  if (problems.length) fail(pass, `${name} > hover and focus`, problems);
  else console.log(`${pass.engine} ${pass.size} ${pass.look} ${pass.mode} ${name} > hover and focus: ${String(hovered)} hovered and ${String(focused)} focused in place`);
  if (flip) {
    await checkSwitches(page, pass, name.split(" > ")[0] ?? name);
    await checkSelections(page, pass, name.split(" > ")[0] ?? name);
  }
}

async function clickCenter(page: Page, target: Locator): Promise<void> {
  const hit = await target.evaluate((node) => {
    node.scrollIntoView({ block: "center", inline: "nearest", behavior: "instant" });
    const box = node.getBoundingClientRect();
    if (box.width === 0 || box.height === 0) return null;
    const x = box.left + box.width / 2;
    const y = box.top + box.height / 2;
    const top = document.elementFromPoint(x, y);
    const reachable = top !== null && (node.contains(top) ||
      (node instanceof HTMLInputElement && Array.from(node.labels ?? []).some((label) => label.contains(top))));
    return reachable ? { x, y } : null;
  });
  if (hit === null) {
    await target.click();
    return;
  }
  await page.mouse.click(hit.x, hit.y);
}

/** A switch saves and flips: once its Applied confirmation is shown, flipping it back and forth moves nothing. */
async function checkSwitches(page: Page, pass: Pass, name: string): Promise<void> {
  const switches = page.getByRole("region", { name, exact: true }).getByRole("switch");
  const problems: string[] = [];
  let flipped = 0;
  for (const toggle of await switches.all()) {
    if (!await toggle.isVisible() || !await toggle.isEnabled()) continue;
    flipped += 1;
    const label = await toggle.evaluate((node) => node.closest(".row")?.getAttribute("data-label") ?? node.getAttribute("aria-label") ?? "?");
    const wasChecked = await toggle.evaluate((node) => node instanceof HTMLInputElement ? node.checked : node.getAttribute("aria-checked") === "true");
    await clickCenter(page, toggle);
    const toggled = await toggle.evaluate(async (node, { before, selector }) => {
      await new Promise<void>((resolve) => { requestAnimationFrame(() => { requestAnimationFrame(() => { resolve(); }); }); });
      probe().rest(selector);
      const now = node instanceof HTMLInputElement ? node.checked : node.getAttribute("aria-checked") === "true";
      return now !== before;
    }, { before: wasChecked, selector: controls });
    if (!toggled) problems.push(`flipping ${label} did not change state on the first click`);
    await clickCenter(page, toggle);
    const { restored, result: { problems: moved, content } } = await toggle.evaluate(async (node, { before, targetWhere }) => {
      await new Promise<void>((resolve) => { requestAnimationFrame(() => { requestAnimationFrame(() => { resolve(); }); }); });
      const now = node instanceof HTMLInputElement ? node.checked : node.getAttribute("aria-checked") === "true";
      return { restored: now === before, result: probe().moved(targetWhere) };
    }, { before: wasChecked, targetWhere: stateContent.switches[label]?.where });
    if (!restored) problems.push(`flipping ${label} did not restore state on the second click`);
    problems.push(...[...moved.map((problem) => `moves ${problem}`), ...content].map((problem) => `flipping ${label} ${problem}`));
  }
  if (problems.length) fail(pass, `${name} > switches`, problems);
  else console.log(`${pass.engine} ${pass.size} ${pass.look} ${pass.mode} ${name} > switches: ${String(flipped)} flipped in place`);
}

// The only content a state change may show, hide or rewrite, and why; any other content change fails like a move.
const stateContent = {
  page: { where: "nav select", why: "the narrow page chooser names the chosen page" },
  switches: {
    listening: { where: ".row[data-label='active microphone'] output, .row[data-label='start dictation by voice']", why: "the open microphone and what can start dictation follow listening" },
    "start dictation by voice": { where: ".row[data-label='start dictation by voice']", why: "the row says what can start dictation now" },
  } as Record<string, { where: string; why: string }>,
  choices: [
    { group: ".choices", where: ".choice .applied, .next-dictation, .row[data-label='word list'] .what small", why: "the chosen recognizer's Applied note, the next dictation line and the word list hint follow the recognizer" },
  ],
};
// A look restyles the whole window, which each look's own pass checks, so the look radios are not chosen here.
const unchosen = ".looks";

/**
 * Rule: choosing a radio or tab restyles the choice in place. Each visible, enabled, unchosen radio or tab on the page is
 * chosen with the pointer and the first chosen one chosen back; the page and sidebar boxes then match the chosen state.
 */
async function checkSelections(page: Page, pass: Pass, name: string): Promise<void> {
  const region = page.getByRole("region", { name, exact: true });
  const choices = region.locator("input[type=radio], [role=tab]");
  const problems: string[] = [];
  let chosen = 0;
  for (const choice of await choices.all()) {
    if (!await choice.isVisible() || !await choice.isEnabled()) continue;
    const current = await choice.evaluate((node) => node instanceof HTMLInputElement ? node.checked : node.getAttribute("aria-selected") === "true");
    if (current || await choice.evaluate((node, unchosen) => node.closest(unchosen) !== null, unchosen)) continue;
    const original = await choice.evaluate((node) => {
      const group = node instanceof HTMLInputElement ? Array.from(document.querySelectorAll<HTMLInputElement>(`input[type=radio][name="${node.name}"]`)).find((radio) => radio.checked)
        : Array.from(node.closest("[role=tablist]")?.querySelectorAll("[role=tab]") ?? []).find((tab) => tab.getAttribute("aria-selected") === "true");
      group?.setAttribute("data-original-choice", "");
      return group !== undefined;
    });
    if (!original) continue;
    const label = await choice.evaluate((node) => (node instanceof HTMLInputElement ? node.labels?.[0]?.textContent : node.textContent)?.trim().slice(0, 48) ?? "?");
    const where = await choice.evaluate((node, groups) => groups.find(({ group }) => node.closest(group) !== null)?.where, stateContent.choices);
    chosen += 1;
    await clickCenter(page, choice);
    const selected = await choice.evaluate(async (node, selector) => {
      await new Promise<void>((resolve) => { requestAnimationFrame(() => { requestAnimationFrame(() => { resolve(); }); }); });
      probe().rest(selector);
      return node instanceof HTMLInputElement ? node.checked : node.getAttribute("aria-selected") === "true";
    }, controls);
    if (!selected) problems.push(`choosing ${label} did not select it`);
    await clickCenter(page, page.locator("[data-original-choice]"));
    const { restored, result: { problems: moved, content } } = await page.locator("[data-original-choice]").evaluate(async (node, targetWhere) => {
      await new Promise<void>((resolve) => { requestAnimationFrame(() => { requestAnimationFrame(() => { resolve(); }); }); });
      node.removeAttribute("data-original-choice");
      const now = node instanceof HTMLInputElement ? node.checked : node.getAttribute("aria-selected") === "true";
      return { restored: now, result: probe().moved(targetWhere) };
    }, where);
    if (!restored) problems.push(`choosing ${label} did not restore the original choice`);
    problems.push(...[...moved.map((problem) => `moves ${problem}`), ...content].map((problem) => `choosing ${label} ${problem}`));
  }
  if (chosen === 0) return;
  if (problems.length) fail(pass, `${name} > selections`, problems);
  else console.log(`${pass.engine} ${pass.size} ${pass.look} ${pass.mode} ${name} > selections: ${String(chosen)} chosen in place`);
}

/** The Opening phrase field fills its row with Add beside it at its height, and an ordinary phrase typed into it fits. */
async function checkOpeningAdd(page: Page, pass: Pass): Promise<void> {
  const field = page.getByRole("textbox", { name: "New opening phrase", exact: true });
  const problems = await field.evaluate((input) => {
    const add = input.parentElement?.querySelector(":scope > button");
    if (add === null || add === undefined) return ["no Add beside the field"];
    const a = input.getBoundingClientRect();
    const b = add.getBoundingClientRect();
    const found: string[] = [];
    if (Math.abs(a.top - b.top) > 0.5 || b.left < a.right) found.push(`Add sits at (${b.left.toFixed(1)}, ${b.top.toFixed(1)}), not beside the field ending at (${a.right.toFixed(1)}, ${a.top.toFixed(1)})`);
    if (Math.abs(a.height - b.height) > 0.5) found.push(`Add is ${b.height.toFixed(1)} px tall, the field ${a.height.toFixed(1)} px`);
    if (add.classList.contains("primary")) found.push("Add is styled as the primary action");
    const row = input.parentElement?.getBoundingClientRect();
    if (row !== undefined && Math.abs(row.right - b.right) > 0.5) found.push(`the field and Add end ${(row.right - b.right).toFixed(1)} px short of their row`);
    return found;
  });
  await field.fill("write me a short email");
  const { boxes } = await field.evaluateAll(measureSettingsBoxes);
  problems.push(...boxes.flatMap((box) => box.problems.map((problem) => `typed phrase: ${problem}`)));
  await field.fill("");
  if (problems.length) fail(pass, "Writing & formatting > Opening phrase field and Add", problems);
  else console.log(`${pass.engine} ${pass.size} ${pass.look} ${pass.mode} Writing & formatting > Opening phrase field and Add: one row, one height`);
}

/** Every replacement row, and the row that adds one, ends its first line with its button. */
async function checkReplacementButtons(page: Page, pass: Pass): Promise<void> {
  const problems = await page.locator(".trow.replacement").evaluateAll((rows) => rows.flatMap((row) => {
    const first = row.firstElementChild?.getBoundingClientRect();
    const button = row.querySelector(":scope > button")?.getBoundingClientRect();
    if (first === undefined || button === undefined) return ["a replacement row has no button"];
    const middle = (first.top + first.bottom) / 2;
    return button.top < middle && middle < button.bottom && Math.abs(row.getBoundingClientRect().right - button.right) <= 0.5
      ? []
      : [`a replacement's button sits at (${button.left.toFixed(1)}, ${button.top.toFixed(1)}), not at the end of the line at ${first.top.toFixed(1)}`];
  }));
  if (problems.length) fail(pass, "Speech & spelling > replacement buttons", problems);
  else console.log(`${pass.engine} ${pass.size} ${pass.look} ${pass.mode} Speech & spelling > replacement buttons: at the end of their line`);
}

/** Loads Settings into the page until its shell, its pages and its fonts are in; no layout is checked yet. */
async function open(page: Page, url: string): Promise<void> {
  await page.clock.setFixedTime(new Date("2026-11-17T12:00:00Z"));
  await page.goto(url);
  const nav = page.getByRole("navigation", { name: "Settings pages" });
  // The dev server compiles on first request, and several passes load at once.
  await nav.getByRole("searchbox").waitFor({ timeout: 30000 });
  // The searchbox mounts with the shell before the pages load; wait for a real page button to be attached so a zero-page sweep cannot pass.
  await nav.getByRole("button", { includeHidden: true }).first().waitFor({ state: "attached" });
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
}

async function sweep(page: Page, pass: Pass): Promise<void> {
  const nav = page.getByRole("navigation", { name: "Settings pages" });
  const buttons = nav.getByRole("button");
  const picker = nav.getByRole("combobox", { name: "Settings page" });
  // At the narrow width the grouped sidebar is replaced by the labeled page chooser; reach every page through the real one.
  const narrow = await picker.isVisible();
  // Plain's sidebar keeps each short label on one line; the other looks may wrap one, the same in every state.
  if (!narrow && pass.look === "plain") {
    const wrapped = await buttons.evaluateAll((items) => items.flatMap((button) => {
      const lines = Array.from(button.childNodes).filter((node) => node.nodeType === Node.TEXT_NODE).flatMap((node) => {
        const range = document.createRange();
        range.selectNodeContents(node);
        return Array.from(range.getClientRects(), (line) => Math.round(line.top));
      });
      return new Set(lines).size > 1 ? [button.textContent.trim()] : [];
    }));
    if (wrapped.length) fail(pass, "sidebar labels", [`wrap onto a second line: ${wrapped.join(", ")}`]);
  }
  const names = narrow ? await picker.locator("option").allInnerTexts() : await buttons.allInnerTexts();
  const targetNames = pass.pages === null || pass.sidebarStates
    ? names
    : names.filter((rawName) => pass.pages?.includes(rawName.trim()) === true);
  const details = page.locator('details[data-fold="chat/writing/endpoint"]');
  for (const [index, rawName] of targetNames.entries()) {
    const name = rawName.trim();
    // Choosing a page restyles its sidebar item or picker in place: the sidebar keeps every box where it was.
    if (pass.states || pass.sidebarStates) {
      await park(page);
      await page.evaluate(() => { probe().rest(); });
    }
    if (narrow) await picker.selectOption({ label: name });
    else await clickCenter(page, nav.getByRole("button", { name, exact: true }));
    await page.getByRole("region", { name, exact: true }).waitFor();
    if (pass.states || pass.sidebarStates) {
      await park(page);
      const { problems: moved, content } = await page.evaluate((where) => probe().moved(where), stateContent.page.where);
      if (moved.length || content.length) fail(pass, `choosing ${name} moves the sidebar`, [...moved, ...content]);
    }
    if (pass.sidebarStates && index === 0) await checkStates(page, pass, "sidebar", true, false, "nav");
    if (pass.pages !== null && !pass.pages.includes(name)) continue;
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
      await checkEndingRows(page, pass);
      await checkQuietReachable(page, pass);
    }
    if (name === "Providers" && await details.evaluate((node: HTMLDetailsElement) => node.open)) {
      await details.locator("summary").click();
    }
    await check(page, name, pass);
    if (pass.states) await checkStates(page, pass, name, index === 0 || pass.pages !== null, true);
    if (name === "Listening & keys" && pass.look === "plain") {
      const keyRows = page.locator(".keys > .row:visible");
      const positions = await keyRows.evaluateAll((rows) => rows.map((row) =>
        Array.from(row.querySelectorAll(".keys-summary :is(kbd, button)"), (control): [number, number] => {
          const box = control.getBoundingClientRect();
          return [Math.round(box.left), box.top + box.height / 2];
        })));
      const [first, ...others] = positions;
      if (first === undefined || others.length === 0 || others.some((row) => row.some(([left], index) => left !== first[index]?.[0]))) {
        throw new Error(`${name} keybinding controls do not align vertically across rows`);
      }
      // Engines snap boxes to fractions of a pixel, so centers on one line can differ by that much and round apart.
      const split = Math.max(0, ...positions.map((row) => {
        const centers = row.map(([, center]) => center);
        return Math.max(...centers) - Math.min(...centers);
      }));
      if (pass.size === "1280×900" && split > 0.5) {
        throw new Error(`${name} splits a keybinding's controls across lines at desktop width: centers ${split.toFixed(2)} px apart`);
      }
    }
    if (name === "Listening & keys") {
      const edit = page.getByRole("button", { name: "Edit Key 1", exact: true });
      await edit.click();
      if (!await page.getByRole("group", { name: "Edit Key 1" }).getByRole("combobox", { name: "Action" }).evaluate((field) => field === document.activeElement)) {
        throw new Error("Opening a keybind's editor should put focus on its Action");
      }
      await check(page, `${name} > Edit Key 1`, pass);
      if (pass.states) await checkStates(page, pass, `${name} > Edit Key 1`, false, false, ".keys-editor:not([hidden])");
      const action = page.getByRole("group", { name: "Edit Key 1" }).getByRole("combobox", { name: "Action" });
      await action.selectOption({ label: "Record audio" });
      await page.locator(".keys").getByText("Hold to record. Let go to paste the WAV.").first().waitFor();
      await check(page, `${name} > Record audio`, pass);
      await action.focus();
      await page.keyboard.press("Escape");
      await page.getByRole("group", { name: "Edit Key 1" }).waitFor({ state: "hidden" });
    }
    if (name === "Speech & spelling") await checkReplacementButtons(page, pass);
    if (name === "Writing & formatting") {
      await checkOpeningAdd(page, pass);
      const prompt = page.getByRole("textbox", { name: "Writing prompt", exact: true });
      if (await prompt.isVisible()) throw new Error("The Writing prompt editor should start closed");
      await page.getByText("Edit writing prompt", { exact: true }).click();
      await prompt.waitFor();
      await check(page, `${name} > Edit writing prompt`, pass);
      if (pass.states) await checkStates(page, pass, `${name} > Edit writing prompt`, false, false, 'details[data-fold="chat/writing/prompt"]');
    }
    if (name === "Speech & spelling") {
      await checkRecognizerList(page, pass);
      await page.getByRole("region", { name, exact: true }).locator(".choices select").first().selectOption({ label: "Your own model folder…" });
      await page.getByRole("textbox", { name: "Your own model folder" }).waitFor();
      await check(page, `${name} > Your own model folder`, pass);
      if (pass.states) await checkStates(page, pass, `${name} > Your own model folder`, false, false, ".choice .trow.check:not([hidden])");
    }
    if (name === "Providers") {
      const editor = page.locator(".choices > .editor:visible");
      for (const kind of kinds) {
        await page.getByRole("button", { name: "Add a speech server", exact: true }).click();
        await editor.getByRole("combobox", { name: "Kind" }).selectOption({ label: kind });
        await editor.getByRole("heading").waitFor();
        await check(page, `${name} > Add a speech server > ${kind}`, pass);
        if (pass.states) await checkStates(page, pass, `${name} > Add a speech server > ${kind}`, false, false, ".choices > .editor");
        await editor.getByRole("button", { name: "Cancel", exact: true }).click();
      }
      await page.getByRole("region", { name, exact: true }).locator(".choices .tail button").first().click();
      await editor.getByRole("heading").waitFor();
      await check(page, `${name} > Edit`, pass);
      if (pass.states) await checkStates(page, pass, `${name} > Edit`, false, false, ".choices > .editor");
      await editor.getByRole("button", { name: "Cancel", exact: true }).click();
      await details.locator("summary").click();
      await details.getByRole("textbox", { name: "Writing endpoint address" }).waitFor();
      await check(page, `${name} > Details`, pass);
      if (pass.states) await checkStates(page, pass, `${name} > Details`, false, false, 'details[data-fold="chat/writing/endpoint"]');
    }
  }
}

type EngineName = "chromium" | "webkit";

const engines: Record<EngineName, () => Promise<Browser>> = {
  chromium: () => chromium.launch(),
  webkit: () => webkit.launch(),
};

/** What a page reported while loading: failed and refused requests, error responses, script errors and crashes. */
function recordLoad(page: Page): string[] {
  const events: string[] = [];
  page.on("requestfailed", (request) => events.push(`request failed: ${request.url()} ${request.failure()?.errorText ?? ""}`));
  page.on("response", (response) => { if (response.status() >= 400) events.push(`HTTP ${String(response.status())}: ${response.url()}`); });
  page.on("console", (message) => { if (message.type() === "error") events.push(`console error: ${message.text()}`); });
  page.on("pageerror", (error) => events.push(`page error: ${error.message}`));
  page.on("crash", () => events.push("page crashed"));
  return events;
}

/** Resolves once the dev server answers a request with any status, or rejects after `ms`. */
async function serving(base: string, ms: number): Promise<void> {
  const deadline = Date.now() + ms;
  for (;;) {
    try {
      await fetch(base);
      return;
    } catch (error) {
      if (Date.now() > deadline) throw new Error(`the dev server at ${base} stopped answering`, { cause: error });
    }
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
}

// Loading is retried on a fresh page, a bounded number of times: on this shared runner a loopback connection is now and
// then refused for a fraction of a second while the server keeps listening. Nothing is retried once Settings has loaded.
const loadAttempts = 3;

const server = await createServer({ server: { host: "127.0.0.1", port: 0 }, logLevel: "silent" });
try {
  await server.listen();
  const base = server.resolvedUrls?.local[0];
  if (base === undefined) throw new Error("Settings dev server has no local URL");
  // Each worker owns its own dedicated browser per engine so concurrent WebKit passes do not contend on one UIProcess.
  const concurrency = Math.max(2, Math.min(navigator.hardwareConcurrency, 6));
  const workerSlots = Array.from({ length: concurrency }, () => new Map<EngineName, Browser>());
  const failures: unknown[] = [];
  let passes = 0;
  try {
    const tasks: { engine: EngineName; weight: number; run: (browser: Browser) => Promise<void> }[] = [];
    for (const name of ["chromium", "webkit"] as const) {
      for (const viewport of viewports) {
        const size = `${String(viewport.width)}×${String(viewport.height)}`;
        for (const look of looks) {
          for (const mode of modes) {
            if (look === "holo" && mode.name === "long" && size !== "400×680") continue;
            const states = (viewport.states && mode.name === "normal")
              || (mode.name === "long" && ((look === "plain" && size === "400×680") || (look === "gunmetal" && size === "1280×900")));
            const sidebarStates = !states && mode.name === "normal" && (size === "561×680" || size === "613×858");
            const pass: Pass = { engine: name, size, look, mode: mode.name, pages: viewport.pages, states, sidebarStates };
            const where = `${name} ${size} ${look} ${mode.name}`;
            passes += 1;
            const weight = (name === "webkit" ? 1000 : 500)
              + (states ? 2000 : 0)
              + (states && (look === "gunmetal" || look === "holo") ? 300 : 0)
              + (sidebarStates ? 400 : 0)
              + (viewport.pages === null ? 200 : 0)
              + (mode.name === "long" ? 50 : 0);
            tasks.push({
              engine: name,
              weight,
              run: async (browser) => {
                // A failed pass is reported and the sweep goes on, so one failure never hides another pass's result.
                for (let attempt = 1; ; attempt += 1) {
                  // A fresh page per pass: WebKit's page process does not last a whole size's worth of passes.
                  const page = await browser.newPage({ viewport: { width: viewport.width, height: viewport.height }, locale: "en-US", timezoneId: "UTC" });
                  page.setDefaultTimeout(5000);
                  await page.addInitScript(installStateProbe);
                  const events = recordLoad(page);
                  try {
                    try {
                      await open(page, `${base}settings.html?fake&${mode.query}&look=${look}&suggestions`);
                    } catch (error) {
                      const why = `${String(error).split("\n")[0] ?? ""}${events.length ? `\n    ${events.join("\n    ")}` : ""}`;
                      if (attempt >= loadAttempts) {
                        failures.push(new Error(`Settings did not load at ${where} in ${String(loadAttempts)} attempts; the last: ${why}`, { cause: error }));
                        break;
                      }
                      console.log(`${where}: Settings did not load on attempt ${String(attempt)}, loading it on a fresh page: ${why}`);
                      await serving(base, 10000);
                      continue;
                    }
                    await sweep(page, pass);
                  } catch (error) {
                    failures.push(new Error(`Settings layout failed at ${where}`, { cause: error }));
                  } finally {
                    await page.close();
                  }
                  break;
                }
              },
            });
          }
        }
      }
    }
    tasks.sort((a, b) => b.weight - a.weight);
    let nextTask = 0;
    const worker = async (slot: Map<EngineName, Browser>): Promise<void> => {
      for (;;) {
        const task = tasks[nextTask];
        nextTask += 1;
        if (task === undefined) return;
        let browser = slot.get(task.engine);
        if (browser === undefined) {
          browser = await engines[task.engine]();
          slot.set(task.engine, browser);
        }
        try {
          await task.run(browser);
        } catch (error) {
          failures.push(error);
        }
      }
    };
    await Promise.all(workerSlots.map(worker));
  } finally {
    await Promise.all(workerSlots.flatMap((slot) => Array.from(slot.values(), (browser) => browser.close())));
  }
  console.log(`${String(passes)} passes run`);
  if (failures.length) throw new AggregateError(failures, "Settings layout sweep failed");
} finally {
  await server.close();
}
