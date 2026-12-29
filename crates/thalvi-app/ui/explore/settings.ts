// Settings exploration for #526: fast-check drives Playwright against the vite dev server with `?fake`.

import { createServer, type ViteDevServer } from "vite";
import fc from "fast-check";
import { chromium, type Browser, type BrowserContext, type Page } from "playwright-core";

const EPOCH = new Date("2026-11-17T12:00:00Z").getTime();
const DEFAULT_SEED = 1;
const DEFAULT_RUNS = 40;
const TIME_LIMIT_MS = 150_000;
const CONCURRENCY = Math.max(2, Math.min(navigator.hardwareConcurrency, 6));
const LOCALE = "en-US";
const TIME_ZONE = "UTC";
const PINNED = "fake&at=0";
const WAKE_LABEL = "Wake model (dictation)";
const WAKE_FAULT = "fail=wake-download&slow=wake-download";
const KEYS = ["Tab", "Shift+Tab", "Enter", "Space", "Escape", "ArrowDown", "ArrowUp", "ArrowLeft", "ArrowRight"] as const;

type Key = (typeof KEYS)[number];
type WakeStatus = "Downloading…" | "Ready" | "Unknown";

/** One step. A generated click picks the n-th visible control; a regression click names its control. */
type Action =
  | { kind: "click"; n: number }
  | { kind: "click"; name: string }
  | { kind: "clickFocused" }
  | { kind: "plant"; how: "hidden" | "disabled" }
  | { kind: "focus"; name: string; row?: string; atBottom?: true }
  | { kind: "selectWake"; model: string }
  | { kind: "type"; text: string }
  | { kind: "key"; key: Key }
  | { kind: "wait"; ms: number };

type Step = Action & {
  expect?: {
    downloadFocused?: true;
    focusedRowInView?: true;
    wake?: { model: string; status: WakeStatus };
    refusal?: string;
    /** A visible button, or a switch that is on, with this accessible name. */
    present?: string;
    absent?: string;
  };
};

interface Target {
  x: number;
  y: number;
  what: string;
}

interface Observation {
  focus: string;
  onBody: boolean;
  /** Focus is on something shown and enabled. */
  usable: boolean;
  progress: string[];
  silent: string[];
  unnamed: string[];
  wake: {
    model: string;
    badge: string;
    option: string;
    canDownload: boolean;
    downloadFocused: boolean;
  } | null;
  running: number;
  now: number;
}

interface Inputs {
  seed: number;
  numRuns: number;
  path: string | undefined;
}

class Violation extends Error {}

class BadInput extends Error {}

/** The process fields this file reads. Declared here so the spec needs no `@types/node`. */
declare const process: {
  env: Record<string, string | undefined>;
  exitCode: number | undefined;
};

function integer(raw: string | undefined, name: string, fallback: number): number {
  if (raw === undefined || raw === "") return fallback;
  if (!/^\d+$/.test(raw)) throw new BadInput(`${name} must be a non-negative integer, got ${JSON.stringify(raw)}`);
  return Number(raw);
}

/** Validates the process environment once; everything after this trusts `Inputs`. */
function readInputs(env: Record<string, string | undefined>): Inputs {
  const path = env["EXPLORE_PATH"];
  return {
    seed: integer(env["EXPLORE_SEED"], "EXPLORE_SEED", DEFAULT_SEED),
    numRuns: integer(env["EXPLORE_RUNS"], "EXPLORE_RUNS", DEFAULT_RUNS),
    path: path === undefined || path === "" ? undefined : path,
  };
}

const action: fc.Arbitrary<Action> = fc.oneof(
  { weight: 40, arbitrary: fc.record({ kind: fc.constant("click" as const), n: fc.nat(255) }) },
  { weight: 15, arbitrary: fc.record({ kind: fc.constant("type" as const), text: fc.stringMatching(/^[a-z0-9:/.]{1,6}$/) }) },
  { weight: 25, arbitrary: fc.record({ kind: fc.constant("key" as const), key: fc.constantFrom(...KEYS) }) },
  { weight: 15, arbitrary: fc.record({ kind: fc.constant("wait" as const), ms: fc.constantFrom(100, 1000, 2200, 5000) }) },
);
const trace = fc.array(action, { minLength: 1, maxLength: 60, size: "max" });

/** Waits two real animation frames, pops any clicked element, and snapshots the page. Runs in the page. */
async function settleAndObserve(): Promise<{ landed: { what: string; control: boolean }; observation: Observation }> {
  await new Promise<void>((resolve) => {
    const raf = Reflect.get(window, "__raf") as (callback: () => void) => void;
    raf(() => { raf(() => { resolve(); }); });
  });
  const rawPressed: unknown = Reflect.get(window, "__pressed");
  Reflect.deleteProperty(window, "__pressed");
  const landed = typeof rawPressed === "object" && rawPressed !== null &&
    "what" in rawPressed && typeof rawPressed.what === "string" &&
    "control" in rawPressed && typeof rawPressed.control === "boolean"
    ? { what: rawPressed.what, control: rawPressed.control }
    : { what: "nothing", control: false };
  const textOf = (node: Node | null): string => node?.textContent?.trim() ?? "";
  const attr = (el: Element, name: string): string => el.getAttribute(name)?.trim() ?? "";
  const doc = document;
  const visible = (el: Element): boolean => el.checkVisibility() && el.getClientRects().length > 0;
  const active = doc.activeElement;
  const onBody = active === null || active === doc.body || active === doc.documentElement;
  const usable = !onBody && active.checkVisibility({ visibilityProperty: true }) && active.getClientRects().length > 0 && !active.matches(":disabled");
  const nameOf = (el: Element): string => {
    const labelled = attr(el, "aria-label");
    if (labelled !== "") return labelled;
    const label = el instanceof HTMLInputElement ? (el.labels?.item(0) ?? null) : null;
    return textOf(label ?? el).slice(0, 40);
  };
  const focus = onBody
    ? "body"
    : `${active.tagName.toLowerCase()}${active.id === "" ? "" : `#${active.id}`} "${nameOf(active)}"`;
  const progress: string[] = [];
  for (const node of doc.querySelectorAll("[role=status], .applied, .note, output, option:checked, .badge, small, p")) {
    const text = textOf(node);
    if (!visible(node)) continue;
    if (/(ing|ing [^…]*)…(\s*\d+%)?$/.test(text) || text.startsWith("Downloading") || text.startsWith("Checking")) progress.push(text);
  }
  const silent: string[] = [];
  for (const input of doc.querySelectorAll("[aria-invalid=true]")) {
    if (!visible(input)) continue;
    const stack = input.closest(".stack") ?? input.parentElement;
    const alert = stack?.querySelector("[role=alert]");
    const alertHidden = alert instanceof HTMLElement && alert.hidden;
    if (alert === null || alert === undefined || alertHidden || textOf(alert) === "") silent.push(input.id === "" ? nameOf(input) : input.id);
  }
  const unnamed: string[] = [];
  const controls = doc.querySelectorAll("button, input, select, textarea, summary, a[href], [role=button], [role=switch], [role=tab], [tabindex]:not([tabindex='-1'])");
  for (const control of controls) {
    if (!visible(control) || (control instanceof HTMLInputElement && control.type === "hidden")) continue;
    const labelledBy = attr(control, "aria-labelledby");
    const byIds = labelledBy.split(/\s+/).map((id) => textOf(doc.getElementById(id))).join(" ").trim();
    const forLabel = control.id === "" ? "" : textOf(doc.querySelector(`label[for="${CSS.escape(control.id)}"]`));
    const wrapping = textOf(control.closest("label"));
    const text = control.matches("button, summary, a, [role=button], [role=tab]") ? textOf(control) : "";
    const own = `${attr(control, "aria-label")}${attr(control, "title")}${attr(control, "placeholder")}`;
    if (byIds === "" && forLabel === "" && wrapping === "" && text === "" && own === "") {
      unnamed.push(`${control.tagName.toLowerCase()}${control.id === "" ? "" : `#${control.id}`}`);
    }
  }
  const wakeRow = doc.querySelector('[data-label="wake model (dictation)"]');
  let wake: Observation["wake"] = null;
  if (wakeRow !== null && visible(wakeRow)) {
    const picker = wakeRow.querySelector("select");
    const badge = wakeRow.querySelector(".trow.pick .badge");
    const download = wakeRow.querySelector(".trow.pick button");
    const canDownload = download !== null && visible(download) && !download.matches(':disabled, [aria-disabled="true"]');
    wake = {
      model: picker?.value ?? "",
      badge: badge?.checkVisibility({ visibilityProperty: true, opacityProperty: true }) === true ? textOf(badge) : "",
      option: textOf(picker?.selectedOptions.item(0) ?? null),
      canDownload,
      downloadFocused: canDownload && active === download,
    };
  }
  const rawRunning: unknown = Reflect.get(window, "__fakeRunning");
  const running = typeof rawRunning === "number" ? rawRunning : 0;
  return { landed, observation: { focus, onBody, usable, progress, silent, unnamed, wake, running, now: Date.now() } };
}

/** Scrolls the n-th visible control into view. Runs in the page. */
function target(n: number): Target | null {
  const textOf = (node: Node | null): string => node?.textContent?.trim() ?? "";
  const attr = (el: Element, name: string): string => el.getAttribute(name)?.trim() ?? "";
  const all = [...document.querySelectorAll("button, input, select, textarea, summary, a[href], label, [role=button], [role=switch], [role=tab]")]
    .filter((el) => el.checkVisibility() && el.getClientRects().length > 0 && !el.matches(":disabled"));
  const el = all.length === 0 ? undefined : all[n % all.length];
  if (el === undefined) return null;
  el.scrollIntoView({ block: "center", behavior: "instant" });
  const box = el.getBoundingClientRect();
  const labelled = attr(el, "aria-label");
  const label = labelled === "" ? textOf(el).slice(0, 40) : labelled;
  return {
    x: box.left + box.width / 2,
    y: box.top + box.height / 2,
    what: `${el.tagName.toLowerCase()}${el.id === "" ? "" : `#${el.id}`} "${label}"`,
  };
}

/** Clicks the visible control whose accessible name or text is `wanted`. Runs in the page. */
function targetNamed(wanted: string): Target | null {
  const textOf = (node: Node | null): string => node?.textContent?.trim() ?? "";
  const attr = (el: Element, name: string): string => el.getAttribute(name)?.trim() ?? "";
  const all = [...document.querySelectorAll("button, input, select, textarea, summary, a[href], [role=button], [role=switch], [role=tab]")]
    .filter((el) => el.checkVisibility() && el.getClientRects().length > 0 && !el.matches(":disabled"));
  const el = all.find((candidate) => {
    const labelled = attr(candidate, "aria-label");
    const label = labelled === "" ? textOf(candidate) : labelled;
    const row = candidate.closest(".row")?.getAttribute("data-label") ?? "";
    return label === wanted || label.startsWith(wanted) || `${label} ${row}` === wanted || `${row} ${label}` === wanted;
  });
  if (el === undefined) return null;
  el.scrollIntoView({ block: "center", behavior: "instant" });
  const box = el.getBoundingClientRect();
  const labelled = attr(el, "aria-label");
  const label = (labelled === "" ? textOf(el) : labelled).slice(0, 80);
  return { x: box.left + box.width / 2, y: box.top + box.height / 2, what: `${el.tagName.toLowerCase()} "${label}"` };
}

function describe(step: Action, what: string): string {
  switch (step.kind) {
    case "click":
      return `click ${what === "" ? "(nothing)" : what}`;
    case "clickFocused":
      return "click the focused control";
    case "plant":
      return `plant a control that becomes ${step.how}`;
    case "focus":
      return step.row === undefined ? `focus ${step.name}` : `focus ${step.name} in ${step.row}`;
    case "selectWake":
      return `select wake model ${step.model}`;
    case "type":
      return `type "${step.text}"`;
    case "key":
      return `press ${step.key}`;
    case "wait":
      return `wait ${String(step.ms)} ms`;
  }
}

/** Chromium moves focus off a removed or disabled control at the next real frame, which the fake clock does not drive. */
function settle(page: Page): Promise<void> {
  return page.evaluate(() => new Promise<void>((resolve) => {
    const raf = Reflect.get(window, "__raf") as (callback: () => void) => void;
    raf(() => { raf(() => { resolve(); }); });
  }));
}

interface Session {
  browser: Browser;
  base: string;
}

async function openContext(session: Session, viewport: { width: number; height: number } = { width: 1000, height: 760 }): Promise<{ context: BrowserContext; page: Page; errors: string[] }> {
  const context = await session.browser.newContext({ viewport, locale: LOCALE, timezoneId: TIME_ZONE });
  await context.addInitScript(() => {
    Reflect.set(window, "__raf", window.requestAnimationFrame.bind(window));
    document.addEventListener("pointerdown", (event) => {
      const target = event.target;
      Reflect.set(window, "__pressed", target instanceof Element
        ? {
            what: target.tagName.toLowerCase(),
            control: target.closest("button, input, select, textarea, summary, a[href], [role=button], [role=switch], [role=tab], [tabindex]") !== null,
          }
        : { what: "nothing", control: false });
    }, true);
    let state = 0x2545f491;
    Math.random = () => {
      state = (state + 0x6d2b79f5) | 0;
      let mixed = Math.imul(state ^ (state >>> 15), 1 | state);
      mixed = (mixed + Math.imul(mixed ^ (mixed >>> 7), 61 | mixed)) ^ mixed;
      return ((mixed ^ (mixed >>> 14)) >>> 0) / 4294967296;
    };
    window.addEventListener("unhandledrejection", (event) => {
      console.error("unhandled rejection", String(event.reason));
    });
  });
  const page = await context.newPage();
  const errors: string[] = [];
  page.on("pageerror", (error) => { errors.push(`uncaught: ${error.message}`); });
  page.on("console", (message) => {
    if (message.type() === "error" && !message.location().url.endsWith("/favicon.ico")) {
      errors.push(`console: ${message.text()} at ${message.location().url}`);
    }
  });
  page.on("response", (response) => {
    if (response.status() >= 400 && !response.url().endsWith("/favicon.ico")) errors.push(`http ${String(response.status())} ${response.url()}`);
  });
  // The fake clock runs between these calls, before any app timers are installed.
  await page.clock.install({ time: EPOCH - 60_000 });
  await page.clock.pauseAt(EPOCH + 1);
  return { context, page, errors };
}

/** Waits until a page control has rendered. `boot.ts` imports the fake after `load`. */
async function gotoSettings(page: Page, base: string, query: string): Promise<void> {
  await page.goto(`${base}/settings.html?${query}`, { waitUntil: "commit" });
  await page.locator("nav[aria-label='Settings pages'] button").first().waitFor({ state: "visible" });
  await page.clock.runFor(500);
}

function checkWakeStatus(wake: Observation["wake"], status: WakeStatus, model?: string): void {
  const property = status === "Ready" ? "progressEnds" : status === "Unknown" ? "wakeUnknown" : "wakeDownloadStatus";
  if (wake === null) throw new Violation(`${property}: the wake model row is hidden`);
  if (model !== undefined && wake.model !== model) {
    throw new Violation(`${property}: expected ${model} selected, saw "${wake.option}"`);
  }
  // Plain hides the redundant Ready badge; any other badge beside "— Ready" contradicts it.
  const badgeSays = wake.badge === status || (status === "Ready" && wake.badge === "");
  if (!badgeSays || !wake.option.endsWith(` — ${status}`) || wake.canDownload) {
    throw new Violation(`${property}: expected ${status} with ${status === "Ready" ? "badge Ready or absent" : `badge ${status}`}, Download unavailable, saw badge "${wake.badge}", option "${wake.option}", Download ${wake.canDownload ? "enabled" : "unavailable"}`);
  }
}

async function play(session: Session, steps: readonly Step[], query: string, log?: string[]): Promise<void> {
  const { context, page, errors } = await openContext(session);
  try {
    await gotoSettings(page, session.base, query);
    let { observation: before } = await page.evaluate(settleAndObserve);
    let progressSince: number | null = null;
    for (const step of steps) {
      let what = "";
      let clickedWhat: string | null = null;
      if (step.kind === "click") {
        const hit = "name" in step ? await page.evaluate(targetNamed, step.name) : await page.evaluate(target, step.n);
        if (hit !== null) {
          await page.mouse.click(hit.x, hit.y);
          clickedWhat = hit.what;
        } else if ("name" in step) {
          throw new Violation(`no visible control named ${step.name}`);
        }
      } else if (step.kind === "clickFocused") {
        await page.locator(":focus").click();
        clickedWhat = "the focused control";
      } else if (step.kind === "plant") {
        await page.evaluate((how) => {
          const planted = document.createElement("button");
          planted.textContent = "Planted control";
          planted.addEventListener("click", () => { planted[how] = true; });
          document.querySelector("main")?.prepend(planted);
        }, step.how);
      } else if (step.kind === "focus") {
        const scope = step.row === undefined ? page.locator("body") : page.locator(`.row[data-label="${step.row}"]`);
        const exact = { name: step.name, exact: true };
        const labelled = scope.locator("input, select, textarea").and(page.getByLabel(step.name, { exact: true }));
        const field = labelled.or(scope.getByRole("button", exact)).filter({ visible: true });
        await field.focus();
        if (step.atBottom) await field.evaluate((node) => node.closest(".row")?.scrollIntoView({ block: "end" }));
      } else if (step.kind === "selectWake") {
        const picker = page.getByLabel(WAKE_LABEL, { exact: true });
        await picker.focus();
        await picker.selectOption(step.model);
      } else if (step.kind === "type") {
        await page.keyboard.type(step.text);
      } else if (step.kind === "key") {
        await page.keyboard.press(step.key);
      } else {
        await page.clock.runFor(step.ms);
      }
      await page.clock.runFor(16);
      const { landed, observation: after } = await page.evaluate(settleAndObserve);
      const pressedPlain = clickedWhat !== null && !landed.control;
      if (clickedWhat !== null) {
        what = pressedPlain && !clickedWhat.startsWith("label") ? `${clickedWhat} (pressed ${landed.what})` : clickedWhat;
      }
      log?.push(`${describe(step, what)}  -> focus ${after.focus}`);
      // A click is the user moving focus only when it presses something that can't take focus: a label hands focus
      // to its control, plain content takes it to the body. A layout shift during the press can put plain content there.
      // Tab and Shift+Tab stay exempt: they are the user moving focus on purpose.
      const tabbed = step.kind === "key" && step.key.endsWith("Tab");
      const userMoved = pressedPlain || tabbed;
      if (errors.length > 0) throw new Violation(`errors: ${errors.join("; ")}`);
      if (!before.onBody && !after.usable && !userMoved) {
        const where = after.onBody ? after.focus : `${after.focus}, which is hidden or disabled,`;
        throw new Violation(`focusNotDropped: ${before.focus} -> ${where} after ${describe(step, what)}`);
      }
      if (step.expect?.downloadFocused && !after.wake?.downloadFocused) {
        throw new Violation(`focusNotDropped: expected focus on Download after ${describe(step, what)}, saw ${after.focus}`);
      }
      if (step.expect?.focusedRowInView && !await page.evaluate(() => {
        const active = document.activeElement;
        const row = active?.closest(".row")?.getBoundingClientRect();
        const pages = active?.closest(".pages")?.getBoundingClientRect();
        return row !== undefined && pages !== undefined && row.top >= pages.top - 1 && row.bottom <= pages.bottom + 1;
      })) {
        throw new Violation(`focusedRowInView: ${after.focus} has a clipped settings row`);
      }
      progressSince = after.progress.length > 0 ? (progressSince ?? after.now) : null;
      if (progressSince !== null) {
        if (after.running === 0) throw new Violation(`progressEnds: ${after.progress.join(" | ")} with no call running`);
        if (after.now - progressSince > 20_000) throw new Violation(`progressEnds: ${after.progress.join(" | ")}`);
      }
      const wake = after.wake;
      const expectedWake = step.expect?.wake;
      if (expectedWake !== undefined) checkWakeStatus(wake, expectedWake.status, expectedWake.model);
      else if (wake?.badge === "Downloading…" || wake?.option.endsWith(" — Downloading…")) checkWakeStatus(wake, "Downloading…");
      if (after.silent.length > 0) throw new Violation(`refusalsSayWhy: ${after.silent.join(", ")}`);
      const refusal = step.expect?.refusal;
      if (refusal !== undefined && await page.getByRole("alert").filter({ hasText: refusal, visible: true }).count() === 0) {
        throw new Violation(`refusalsSayWhy: no visible alert containing "${refusal}"`);
      }
      for (const [name, wanted] of [[step.expect?.present, 1], [step.expect?.absent, 0]] as const) {
        if (name === undefined) continue;
        const exact = { name, exact: true };
        const found = await page.getByRole("button", exact).or(page.getByRole("switch", { ...exact, checked: true })).filter({ visible: true }).count();
        if (found !== wanted) throw new Violation(`actionTookEffect: ${String(found)} of "${name}" after ${describe(step, what)}`);
      }
      if (after.unnamed.length > 0) throw new Violation(`controlsHaveNames: ${after.unnamed.join(", ")}`);
      before = after;
    }
  } finally {
    await context.close();
  }
}

const WAKE_DOWNLOADING = { model: "hey_mycroft", status: "Downloading…" } as const;
const WAKE_READY = { ...WAKE_DOWNLOADING, status: "Ready" } as const;
const WAKE_START: readonly Step[] = [
  { kind: "click", name: "Listening & keys" },
  { kind: "selectWake", model: WAKE_DOWNLOADING.model, expect: { wake: WAKE_DOWNLOADING } },
];

/** Named regressions for fixed bugs. Most pin the unrelated capture status. */
const REGRESSIONS: { issue: number; title: string; query?: string; steps: Step[] }[] = [
  {
    issue: 454,
    title: "status refresh while the On this computer model picker is focused",
    query: "fake",
    steps: [{ kind: "focus", name: "Model for On this computer" }, { kind: "wait", ms: 5000 }],
  },
  {
    issue: 531,
    title: "Listening, Change…, Space (hold-key recorder)",
    steps: [
      { kind: "click", name: "Listening & keys" },
      { kind: "click", name: "Edit Key 1" },
      { kind: "click", name: "Change…" },
      { kind: "key", key: "Space" },
    ],
  },
  {
    issue: 532,
    title: "History, delete an entry",
    steps: [
      { kind: "click", name: "History & privacy" },
      { kind: "click", name: "Delete the entry from" },
    ],
  },
  {
    issue: 533,
    title: "Commands, Remove an app with Space",
    steps: [
      { kind: "click", name: "Paste & actions" },
      { kind: "click", name: "New app name" },
      { kind: "key", key: "Shift+Tab" },
      { kind: "key", key: "Space" },
    ],
  },
  {
    issue: 534,
    title: "Delete the last dictation",
    steps: [
      { kind: "click", name: "History & privacy" },
      { kind: "key", key: "Tab" },
      { kind: "click", name: "Delete the last dictation" },
      { kind: "type", text: "." },
    ],
  },
  {
    issue: 535,
    title: "Check for updates",
    steps: [
      { kind: "click", name: "App updates" },
      { kind: "click", name: "Check for updates" },
    ],
  },
  {
    issue: 536,
    title: "speech-model Download, then the refresh when it finishes",
    steps: [
      { kind: "click", name: "Speech & spelling" },
      { kind: "click", name: "Download Nemotron Streaming" },
      { kind: "key", key: "Tab" },
      { kind: "wait", ms: 5000 },
    ],
  },
  {
    issue: 546,
    title: "Commands, Remove an ending phrase",
    steps: [
      { kind: "click", name: "Paste & actions" },
      { kind: "click", name: "Remove “never mind”" },
    ],
  },
  {
    issue: 551,
    title: "Listening, Restore default after changing the hold key",
    steps: [
      { kind: "click", name: "Listening & keys" },
      { kind: "click", name: "Edit Key 1" },
      { kind: "click", name: "Change…" },
      { kind: "type", text: "q" },
      { kind: "click", name: "Restore default" },
    ],
  },
  {
    issue: 552,
    title: "Commands, Remove script 1",
    steps: [
      { kind: "click", name: "Paste & actions" },
      { kind: "click", name: "Remove script 1" },
    ],
  },
  {
    issue: 579,
    title: "Clear saved key in a speech server's form",
    steps: [
      { kind: "click", name: "Providers" },
      { kind: "click", name: "Edit LLM Gateway" },
      { kind: "click", name: "Clear saved key" },
    ],
  },
  {
    issue: 593,
    title: "wake model status and Download while a model is in flight",
    query: `${PINNED}&slow=wake-download`,
    steps: [
      ...WAKE_START,
      { kind: "wait", ms: 1000, expect: { wake: WAKE_DOWNLOADING } },
      { kind: "wait", ms: 1200, expect: { wake: WAKE_READY } },
    ],
  },
  {
    issue: 594,
    title: "retry a failed wake-model download with the keyboard",
    query: `${PINNED}&${WAKE_FAULT}`,
    steps: [
      ...WAKE_START,
      { kind: "wait", ms: 2200 },
      { kind: "focus", name: WAKE_LABEL },
      { kind: "key", key: "Tab", expect: { downloadFocused: true } },
      { kind: "key", key: "Enter", expect: { wake: WAKE_DOWNLOADING } },
      { kind: "wait", ms: 2200, expect: { downloadFocused: true, refusal: "Could not download the wake model: the connection timed out." } },
    ],
  },
  {
    issue: 596,
    title: "a refused save keeps keyboard focus and gives a reason",
    query: `${PINNED}&fail=save`,
    steps: [
      { kind: "click", name: "Listening & keys" },
      { kind: "focus", name: "Start dictation by voice" },
      { kind: "key", key: "Space", expect: { refusal: "The settings could not be saved: permission denied." } },
    ],
  },
  {
    issue: 620,
    title: "error bar clears while Copied is focused",
    query: "fake",
    steps: [
      { kind: "wait", ms: 37_000 },
      { kind: "click", name: "Copy" },
      { kind: "wait", ms: 2200 },
    ],
  },
  {
    issue: 620,
    title: "Dismiss error in the footer bar",
    query: "fake",
    steps: [
      { kind: "wait", ms: 37_000 },
      { kind: "click", name: "Dismiss error" },
    ],
  },
  {
    issue: 620,
    title: "a new Settings error leaves the focused History recording row visible",
    query: "fake&long",
    steps: [
      { kind: "click", name: "History & privacy" },
      { kind: "focus", name: "Text recording", atBottom: true, expect: { focusedRowInView: true } },
      { kind: "wait", ms: 37_000, expect: { refusal: "could not reach the speech server", focusedRowInView: true } },
    ],
  },
  {
    issue: 914,
    title: "failed wake-model download with the picker focused",
    query: `${PINNED}&${WAKE_FAULT}`,
    steps: [
      ...WAKE_START,
      { kind: "key", key: "Enter" },
      { kind: "key", key: "ArrowLeft" },
      { kind: "key", key: "ArrowUp" },
      { kind: "wait", ms: 5000 },
    ],
  },
  {
    issue: 1017,
    title: "Cancel while search filters out the Add a speech server opener returns focus to the search",
    steps: [
      { kind: "click", name: "Providers" },
      { kind: "click", name: "Add a speech server" },
      // Typing "Kind" hides the opening Add a speech server row; Cancel must not drop focus to the body.
      { kind: "click", name: "Search settings" },
      { kind: "type", text: "Kind" },
      { kind: "click", name: "Cancel" },
    ],
  },
  {
    issue: 973,
    title: "restoring the default writing prompt keeps keyboard focus",
    steps: [
      { kind: "click", name: "Providers" },
      { kind: "focus", name: "Writing endpoint address" },
      { kind: "type", text: "http://127.0.0.1:9/v1" },
      { kind: "key", key: "Tab" },
      { kind: "focus", name: "Model on this server" },
      { kind: "type", text: "writer" },
      { kind: "key", key: "Tab" },
      { kind: "click", name: "Writing & formatting" },
      { kind: "click", name: "Edit writing prompt" },
      { kind: "focus", name: "Writing prompt" },
      { kind: "type", text: "abc" },
      { kind: "key", key: "Tab" },
      { kind: "click", name: "Restore default prompt" },
    ],
  },
  {
    issue: 1062,
    title: "status refresh while the recognizer radio is focused",
    query: "fake",
    steps: [{ kind: "focus", name: "On this computer" }, { kind: "wait", ms: 5000 }],
  },
  {
    issue: 1162,
    title: "a failed wake model read says the state is unknown",
    query: `${PINNED}&fail=wake-list`,
    steps: [
      { kind: "click", name: "Listening & keys", expect: { wake: { model: "hey_thalvi", status: "Unknown" }, refusal: "Thalvi could not read the wake models: the connection timed out." } },
    ],
  },
  {
    issue: 1183,
    title: "failed wake-model download while the open picker highlights Custom model",
    query: `${PINNED}&${WAKE_FAULT}`,
    steps: [
      ...WAKE_START,
      { kind: "clickFocused" },
      { kind: "type", text: "c" },
      { kind: "wait", ms: 5000 },
    ],
  },
];

const ACTIVATIONS = ["click", "Enter", "Space"] as const;
type Activation = (typeof ACTIVATIONS)[number];

/** Focuses the control, then activates it, so the rule sees it focused before the press. */
type Press = (name: string, row?: string) => Step[];

function pressBy(how: Activation): Press {
  return (name, row) => [
    { kind: "focus", name, ...(row === undefined ? {} : { row }) },
    how === "click" ? { kind: "clickFocused" } : { kind: "key", key: how },
  ];
}

const fill = (name: string, text: string): Step[] => [{ kind: "focus", name }, { kind: "type", text }];

/** Add and Remove for every Settings list, on `?lists&suggestions`. */
const LIST_CASES: readonly { title: string; page: string; steps: (press: Press) => Step[]; expect: NonNullable<Step["expect"]> }[] = [
  { title: "Ending phrases: Add", page: "Paste & actions", steps: (press) => [...fill("New ending phrase", "wrap up"), ...press("Add", "ending phrases")], expect: { present: "Remove “wrap up”" } },
  { title: "Ending phrases: Remove", page: "Paste & actions", steps: (press) => press("Remove “paste that”"), expect: { absent: "Remove “paste that”" } },
  { title: "Apps: Add", page: "Paste & actions", steps: (press) => [...fill("New app name", "kitty"), ...press("Add app")], expect: { present: "Remove kitty" } },
  { title: "Apps: Remove", page: "Paste & actions", steps: (press) => press("Remove slack"), expect: { absent: "Remove slack" } },
  { title: "Scripts: Add", page: "Paste & actions", steps: (press) => [...fill("New script phrase", "do thing"), ...fill("New script destination", "slack"), ...press("Add script")], expect: { present: "Remove script 3" } },
  { title: "Scripts: Remove", page: "Paste & actions", steps: (press) => press("Remove script 1"), expect: { absent: "Remove script 2" } },
  { title: "Word list: Add", page: "Speech & spelling", steps: (press) => [...fill("New word", "Neon"), ...press("Add the word")], expect: { present: "Remove Neon" } },
  { title: "Word list: Remove", page: "Speech & spelling", steps: (press) => press("Remove Cybrex2"), expect: { absent: "Remove Cybrex2" } },
  { title: "Replacements: Add", page: "Speech & spelling", steps: (press) => [...fill("Heard phrase", "new thing"), ...fill("Written replacement", "Thing"), ...press("Add", "replacements")], expect: { present: "Remove replacement for new thing" } },
  { title: "Replacements: Remove", page: "Speech & spelling", steps: (press) => press("Remove replacement for get hub"), expect: { absent: "Remove replacement for get hub" } },
  { title: "Suggested names: Add", page: "Speech & spelling", steps: (press) => press("Add HarborMark7"), expect: { present: "Remove HarborMark7" } },
  { title: "Suggested names: Dismiss", page: "Speech & spelling", steps: (press) => press("Dismiss HarborMark7"), expect: { absent: "Dismiss HarborMark7" } },
  { title: "Keybinds: Add", page: "Listening & keys", steps: (press) => [...press("+ Add keybind"), { kind: "type", text: "q" }], expect: { present: "Edit Key 3" } },
  { title: "Keybinds: Remove", page: "Listening & keys", steps: (press) => [...press("Edit Key 1"), ...press("Remove", "key 1")], expect: { absent: "Edit Key 2" } },
  { title: "Don't paste in: Add", page: "Listening & keys", steps: (press) => [...press("Add by name"), ...fill("App that gets no paste", "Signal.exe"), ...press("Add", "don't paste in")], expect: { present: "Remove “Signal.exe”" } },
  { title: "Don't paste in: Remove", page: "Listening & keys", steps: (press) => press("Remove “Slack.exe”"), expect: { absent: "Remove “Slack.exe”" } },
  { title: "Opening phrase prompts: Add", page: "Writing & formatting", steps: (press) => [...fill("New opening phrase", "write note"), ...press("Add", "opening phrase prompts")], expect: { present: "Remove “write note”" } },
  { title: "Opening phrase prompts: Remove", page: "Writing & formatting", steps: (press) => press("Remove “write one”"), expect: { absent: "Remove “write one”" } },
  { title: "App styles: Add", page: "Writing & formatting", steps: (press) => [...press("Add by name"), ...fill("New app", "zed"), ...press("Add", "app styles")], expect: { present: "Remove app style for “zed”" } },
  { title: "App styles: Remove", page: "Writing & formatting", steps: (press) => press("Remove app style for “firefox”"), expect: { absent: "Remove app style for “firefox”" } },
  { title: "Speech servers: Add", page: "Providers", steps: (press) => [...press("Add a speech server"), ...fill("Address", "ws://h:1"), ...fill("Model", "m"), ...press("Save")], expect: { present: "Edit Realtime transcription (WebSocket) 2" } },
  { title: "Speech servers: Remove", page: "Providers", steps: (press) => [...press("Edit LLM Gateway"), ...press("Remove LLM Gateway"), ...press("Yes, remove")], expect: { absent: "Edit LLM Gateway" } },
  { title: "History: Delete", page: "History & privacy", steps: (press) => [...press("Delete the entry from Nov 17, 2026, 11:59 AM"), ...press("Yes, delete")], expect: { absent: "Delete the entry from Nov 17, 2026, 11:59 AM" } },
];

const SWITCH_ROWS = ["Start Thalvi when I log in", "Show Thalvi in the app menu"] as const;

interface FixedCase {
  title: string;
  query: string;
  steps: readonly Step[];
}

const FIXED: readonly FixedCase[] = [
  ...REGRESSIONS.map(({ issue, title, query, steps }) => ({ title: `#${String(issue)} (${title})`, query: query ?? PINNED, steps })),
  ...LIST_CASES.flatMap(({ title, page, steps, expect }) => ACTIVATIONS.map((how): FixedCase => ({
    title: `${title} by ${how}`,
    query: `${PINNED}&lists&suggestions`,
    steps: [{ kind: "click", name: page }, ...steps(pressBy(how)), { kind: "wait", ms: 100, expect }],
  }))),
  // The answer is held past real frames, so a switch that turns itself off while saving is seen doing it.
  ...SWITCH_ROWS.map((name): FixedCase => ({
    title: `${name}: a delayed save`,
    query: `${PINNED}&slow=switch`,
    steps: [{ kind: "click", name: "App updates" }, { kind: "focus", name }, { kind: "key", key: "Space" }, { kind: "wait", ms: 2200, expect: { present: name } }],
  })),
];

/** The focus rule has to catch a control that hides or disables itself while focused, and name it and the step. */
async function plantedControl(session: Session, how: "hidden" | "disabled"): Promise<void> {
  const steps: Step[] = [{ kind: "plant", how }, { kind: "focus", name: "Planted control" }, { kind: "key", key: "Enter" }];
  const caught = await play(session, steps, PINNED).then(() => "nothing", thrownMessage);
  if (!/^focusNotDropped: button "Planted control" -> .* after press Enter$/.test(caught)) {
    throw new Error(`a planted control that becomes ${how} was not reported: ${caught}`);
  }
}

function replayLine(seed: number, path: string | undefined): string {
  const seedPart = `EXPLORE_SEED=${String(seed)}`;
  const pathPart = path === undefined ? "" : ` EXPLORE_PATH=${path}`;
  return `${seedPart}${pathPart} npm run explore --prefix crates/thalvi-app/ui`;
}

function reportFailure(seed: number, path: string | null, query: string, message: string, log: string[]): string {
  const lines = [
    "Settings exploration failed.",
    `backend: ?${query}`,
    `seed: ${String(seed)}`,
    `counterexample path: ${path ?? "(none)"}`,
    `property: ${message === "" ? "(no message)" : message}`,
    "trace:",
    ...log.map((line, index) => `  ${String(index + 1)}. ${line}`),
    `replay: ${replayLine(seed, path ?? undefined)}`,
  ];
  return lines.join("\n");
}

/** The lighter-model offer's controls at the reported narrow Settings window: no label spills out of its button and no reason out of the window. */
async function offerLayout(session: Session, size: { width: number; height: number }): Promise<void> {
  const { context, page, errors } = await openContext(session, size);
  try {
    await page.goto(`${session.base}/settings.html?fake&offer`, { waitUntil: "commit" });
    await page.locator("nav[aria-label='Settings pages'] button").first().waitFor({ state: "visible" });
    await page.getByRole("navigation", { name: "Settings pages" }).getByRole("button", { name: "Speech & spelling", exact: true }).click();
    await page.getByRole("button", { name: "Use Parakeet TDT v3 (lighter on this computer)", exact: true }).waitFor({ state: "visible" });
    await page.clock.runFor(500);
    await settle(page);
    const spill = await page.evaluate(() => {
      const bad: string[] = [];
      const row = document.querySelector(".next-dictation + div");
      if (!(row instanceof HTMLElement) || row.hidden) return ["the recovery row is missing or hidden"];
      for (const node of row.querySelectorAll<HTMLElement>("button, .note")) {
        if (!node.checkVisibility() || node.getClientRects().length === 0) continue;
        const label = `${node.tagName.toLowerCase()} "${node.textContent.trim()}"`;
        if (node.scrollHeight > node.clientHeight + 1) bad.push(`${label}: its text runs below its box`);
        if (node.scrollWidth > node.clientWidth + 1) bad.push(`${label}: its text runs past its box`);
        const rect = node.getBoundingClientRect();
        if (rect.left < -0.5 || rect.right > window.innerWidth + 0.5) bad.push(`${label}: outside the window`);
      }
      return bad;
    });
    if (errors.length > 0) throw new Violation(`errors: ${errors.join("; ")}`);
    if (spill.length > 0) throw new Violation(`#705 the offer's recovery row overflows at ${String(size.width)}×${String(size.height)}: ${spill.join("; ")}`);
  } finally {
    await context.close();
  }
}

async function runPool(
  tasks: readonly (() => Promise<void>)[],
  concurrency: number,
  deadline?: number,
  onTimeout?: () => Error,
): Promise<void> {
  if (tasks.length === 0) return;
  let next = 0;
  const outcome: { stopped: boolean; failures: Error[] } = { stopped: false, failures: [] };
  const stopped = (): boolean => outcome.stopped;
  const worker = async (): Promise<void> => {
    while (!stopped()) {
      if (deadline !== undefined && Date.now() >= deadline) {
        outcome.stopped = true;
        outcome.failures.push(onTimeout?.() ?? new Error(`Timed out after ${String(TIME_LIMIT_MS / 1000)} s`));
        return;
      }
      const index = next;
      next += 1;
      const task = tasks[index];
      if (task === undefined) return;
      try {
        await task();
      } catch (error) {
        outcome.stopped = true;
        outcome.failures.push(error instanceof Error ? error : new Error(String(error)));
        return;
      }
    }
  };
  const workers = Promise.all(Array.from({ length: Math.min(concurrency, tasks.length) }, worker));
  let timedOutError: Error | undefined;
  if (deadline === undefined) {
    await workers;
  } else {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const timeout = new Promise<never>((_, reject) => {
      timer = setTimeout(() => {
        outcome.stopped = true;
        reject(onTimeout?.() ?? new Error(`Timed out after ${String(TIME_LIMIT_MS / 1000)} s`));
      }, Math.max(0, deadline - Date.now()));
    });
    try {
      await Promise.race([workers, timeout]);
    } catch (error) {
      timedOutError = error instanceof Error ? error : new Error(String(error));
    } finally {
      clearTimeout(timer);
    }
  }
  if (outcome.failures.length > 0) {
    const traceFailures = outcome.failures.filter((error): error is TraceFailure => error instanceof TraceFailure);
    if (traceFailures.length > 0) {
      traceFailures.sort((a, b) => a.specIndex - b.specIndex || a.index - b.index);
      const earliest = traceFailures[0];
      if (earliest !== undefined) throw earliest;
    }
    const [firstFailure] = outcome.failures;
    if (firstFailure !== undefined) throw firstFailure;
  }
  if (timedOutError !== undefined) throw timedOutError;
}

async function regressions(session: Session): Promise<void> {
  const tasks: (() => Promise<void>)[] = [
    ...FIXED.map(({ title, query, steps }) => async () => {
      const log: string[] = [];
      try {
        await play(session, steps, query, log);
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        throw new Error(`${title} failed: ${message}\n${log.map((line, index) => `  ${String(index + 1)}. ${line}`).join("\n")}`);
      }
    }),
    () => plantedControl(session, "hidden"),
    () => plantedControl(session, "disabled"),
    () => offerLayout(session, { width: 613, height: 858 }),
  ];
  await runPool(tasks, CONCURRENCY);
}

function thrownMessage(error: unknown): string {
  return error instanceof Error ? error.message : "";
}

async function explore(session: Session, inputs: Inputs, query: string, start: readonly Step[] = []): Promise<void> {
  const started = Date.now();
  const property = fc.asyncProperty(trace, async (steps) => {
    await play(session, [...start, ...steps], query);
  });
  const details = await fc.check(property, {
    seed: inputs.seed,
    numRuns: inputs.numRuns,
    ...(inputs.path === undefined ? {} : { path: inputs.path }),
    endOnFailure: true,
    interruptAfterTimeLimit: TIME_LIMIT_MS,
    markInterruptAsFailure: true,
  });
  const seconds = (Date.now() - started) / 1000;
  if (details.failed || details.interrupted) {
    const steps = details.counterexample?.[0] ?? [];
    const log: string[] = [];
    let message = thrownMessage(details.errorInstance);
    try {
      await play(session, [...start, ...steps], query, log);
    } catch (error) {
      // The replay names each control; an interrupt has no property message of its own.
      if (message === "") message = thrownMessage(error);
    }
    throw new Error(reportFailure(inputs.seed, details.counterexamplePath, query, message, log));
  }
  console.log(`?${query}, seed ${String(inputs.seed)}: ${String(details.numRuns)} runs in ${seconds.toFixed(1)} s`);
}

interface ExploreSpec {
  query: string;
  start: readonly Step[];
}

class TraceFailure extends Error {
  readonly specIndex: number;
  readonly spec: ExploreSpec;
  readonly index: number;
  readonly original: unknown;

  constructor(specIndex: number, spec: ExploreSpec, index: number, original: unknown) {
    super(original instanceof Error ? original.message : String(original));
    this.specIndex = specIndex;
    this.spec = spec;
    this.index = index;
    this.original = original;
  }
}

async function exploreParallel(session: Session, inputs: Inputs, specs: readonly ExploreSpec[]): Promise<void> {
  const batches = specs.map((spec) => {
    const traces: Action[][] = [];
    fc.check(fc.property(trace, (steps) => { traces.push(steps); }), {
      seed: inputs.seed,
      numRuns: inputs.numRuns,
    });
    return { spec, traces, started: null as number | null, done: 0, ended: null as number | null };
  });
  const tasks = batches.flatMap((batch, specIndex) =>
    batch.traces.map((steps, index) => async () => {
      batch.started ??= Date.now();
      try {
        await play(session, [...batch.spec.start, ...steps], batch.spec.query);
      } catch (error) {
        throw new TraceFailure(specIndex, batch.spec, index, error);
      }
      batch.done += 1;
      if (batch.done === batch.traces.length) batch.ended = Date.now();
    }),
  );
  try {
    await runPool(
      tasks,
      CONCURRENCY,
      Date.now() + TIME_LIMIT_MS,
      () => new Error(reportFailure(inputs.seed, null, specs.map((spec) => spec.query).join(" & "), `Timed out after ${String(TIME_LIMIT_MS / 1000)} s`, [])),
    );
  } catch (caught) {
    if (!(caught instanceof TraceFailure)) throw caught;
    const { specIndex, spec, index, original } = caught;
    const steps = batches[specIndex]?.traces[index] ?? [];
    const log: string[] = [];
    let message = thrownMessage(original);
    try {
      await play(session, [...spec.start, ...steps], spec.query, log);
    } catch (replayError) {
      if (message === "") message = thrownMessage(replayError);
    }
    throw new Error(reportFailure(inputs.seed, String(index), spec.query, message, log));
  }
  for (const batch of batches) {
    const seconds = batch.started !== null && batch.ended !== null ? (batch.ended - batch.started) / 1000 : 0;
    console.log(`?${batch.spec.query}, seed ${String(inputs.seed)}: ${String(batch.traces.length)} runs in ${seconds.toFixed(1)} s`);
  }
}

async function serve(): Promise<{ server: ViteDevServer; base: string }> {
  const server = await createServer({ server: { host: "127.0.0.1", port: 0, strictPort: false }, logLevel: "silent" });
  await server.listen();
  const base = server.resolvedUrls?.local[0];
  if (base === undefined) throw new Error("vite did not report a local url");
  return { server, base: base.replace(/\/$/, "") };
}

async function main(): Promise<void> {
  const inputs = readInputs(process.env);
  const { server, base } = await serve();
  let browser: Browser | undefined;
  try {
    browser = await chromium.launch({ headless: true });
    const session: Session = { browser, base };
    await regressions(session);
    const specs: readonly ExploreSpec[] = [
      { query: "fake", start: [] },
      { query: `fake&${WAKE_FAULT}`, start: WAKE_START },
    ];
    if (inputs.path === undefined) {
      await exploreParallel(session, inputs, specs);
    } else {
      for (const spec of specs) await explore(session, inputs, spec.query, spec.start);
    }
  } finally {
    await browser?.close();
    await server.close();
  }
}

main().catch((error: unknown) => {
  console.error(error instanceof Error ? error.message : String(error));
  process.exitCode = 1;
});
