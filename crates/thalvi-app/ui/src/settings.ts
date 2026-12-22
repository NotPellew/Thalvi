// The settings window: sidebar, search, pages, and the one way a change is applied.

import type { AudioStatus, Backend, Look, Settings, Status } from "./contract.ts";
import { errorText } from "./contract.ts";
import { createControls } from "./controls.ts";
import { banner, el } from "./dom.ts";
import { applyLook } from "./look.ts";
import { settingsPatch } from "./patch.ts";
import {
  APPLIED_LATER_TEXT,
  APPLIED_TEXT,
  type ApplyOptions,
  buildPages,
  DURING_CAPTURE,
  type Page,
  type PageContext,
  type PasteKeysRead,
  type SwitchRead,
} from "./settings-pages.ts";

export { APPLIED_LATER_TEXT, APPLIED_TEXT };

/** Where the user was typing, so a refresh from outside leaves the text and the caret alone. */
interface Typing {
  page: string;
  row: string;
  index: number;
  value: string;
  start: number | null;
  end: number | null;
}

type PageInputs = Pick<PageContext, "microphones" | "holdKeyUnavailable" | "appStylesUnavailable" | "keyDefaults" | "startAtLogin" | "menuEntry" | "pasteKeys">;

/** The sidebar's groups, in route order: what a dictation does, and the desktop around it. */
const NAV_GROUPS: ReadonlyArray<readonly [label: string, pageIds: readonly string[]]> = [
  ["Dictation", ["listening", "recognition", "commands", "providers", "chat", "formatting"]],
  ["Desktop", ["overlay", "history", "app"]],
];

const PAGE_ICONS: Readonly<Record<string, string>> = {
  listening: "M9 10V5a3 3 0 0 1 6 0v5a3 3 0 0 1-6 0ZM5 10a7 7 0 0 0 14 0m-7 7v4m-3 0h6",
  recognition: "M3 10v4m4-8v12m5-16v20m5-16v12m4-8v4",
  commands: "m4 6 5 5-5 5m8 1h8",
  providers: "M4 3h16v7H4Zm0 11h16v7H4Zm3-7.5h.01M7 17.5h.01",
  chat: "m4 16-1 5 5-1L20 8l-4-4L4 16Zm10-10 4 4",
  formatting: "M4 5h16M4 9h11m-2 4-3 3 3 3m-3-3h10v-4",
  overlay: "M3 5h18v14H3Zm5 7h8",
  history: "M4 9a8 8 0 1 1 0 6M4 4v5h5m3-2v5l3 2",
  app: "M4 4h16v16H4Zm0 5h16M7 6.5h.01",
};

function pageIcon(id: string): SVGSVGElement {
  const namespace = "http://www.w3.org/2000/svg";
  const icon = document.createElementNS(namespace, "svg");
  icon.setAttribute("class", "nav-icon");
  icon.setAttribute("viewBox", "0 0 24 24");
  icon.setAttribute("aria-hidden", "true");
  const path = document.createElementNS(namespace, "path");
  path.setAttribute("d", PAGE_ICONS[id] ?? "");
  icon.append(path);
  return icon;
}

/**
 * A picker too narrow for its chosen option shows that option's full name just below it while the pointer is over it or
 * the keyboard has focused it; a picker can't scroll its text, and a sighted user would otherwise never read the end.
 */
function showFullChoices(root: HTMLElement): void {
  let hint: HTMLElement | null = null;
  let shown: HTMLSelectElement | null = null;
  const tooNarrow = (select: HTMLSelectElement): boolean => {
    const option = select.selectedOptions[0];
    if (option === undefined) return false;
    const alone = select.cloneNode(false) as HTMLSelectElement;
    alone.removeAttribute("id");
    alone.append(option.cloneNode(true));
    alone.style.cssText = "position:fixed;left:0;top:0;visibility:hidden;width:auto;min-width:0;max-width:none;flex:none";
    select.after(alone);
    const needs = alone.getBoundingClientRect().width;
    alone.remove();
    return needs > select.getBoundingClientRect().width + 1;
  };
  const hide = (): void => {
    if (hint !== null) hint.hidden = true;
    shown = null;
  };
  const place = (select: HTMLSelectElement): void => {
    if (!tooNarrow(select)) {
      hide();
      return;
    }
    hint ??= root.appendChild(el("div", { class: "full-choice", "aria-hidden": "true" }));
    hint.textContent = select.selectedOptions[0]?.textContent ?? "";
    hint.hidden = false;
    shown = select;
    const box = select.getBoundingClientRect();
    const own = hint.getBoundingClientRect();
    const below = box.bottom + 4;
    hint.style.left = `${String(Math.max(8, Math.min(box.left, innerWidth - own.width - 8)))}px`;
    hint.style.top = `${String(below + own.height > innerHeight - 8 ? Math.max(8, box.top - 4 - own.height) : below)}px`;
  };
  const target = (event: Event): HTMLSelectElement | null => event.target instanceof HTMLSelectElement ? event.target : null;
  root.addEventListener("pointerover", (event) => {
    const select = target(event);
    if (select !== null) place(select);
  });
  root.addEventListener("pointerout", (event) => {
    if (shown !== null && target(event) === shown && !shown.matches(":focus-visible")) hide();
  });
  root.addEventListener("focusin", (event) => {
    const select = target(event);
    if (select?.matches(":focus-visible") === true) place(select);
  });
  root.addEventListener("focusout", (event) => {
    const select = target(event);
    if (select !== null && select === shown && !select.matches(":hover")) hide();
  });
  root.addEventListener("change", (event) => {
    const select = target(event);
    if (select !== null && select === shown) place(select);
  });
  addEventListener("scroll", () => {
    if (shown !== null) place(shown);
  }, { capture: true, passive: true });
}

export function mountSettings(root: HTMLElement, backend: Backend): void {
  const search = el("input", { type: "search", "aria-label": "Search settings", placeholder: "Search settings", class: "search" });
  const items = el("div", { class: "items" });
  /** Where each page's button goes, keyed by page id; a page in no group lands directly in `items`. */
  const groupButtons = new Map<string, HTMLElement>();
  const groupLabels: HTMLElement[] = [];
  for (const [label, pageIds] of NAV_GROUPS) {
    const buttons = el("div", { class: "nav-group-items" });
    const heading = el("span", { class: "nav-group-label" }, label);
    groupLabels.push(heading);
    items.append(el("div", { class: "nav-group", role: "group", "aria-label": label }, heading, buttons));
    for (const id of pageIds) groupButtons.set(id, buttons);
  }
  /** The narrow window's page chooser: a native select right after the search, so Tab reaches it next, before the content. */
  const pagePicker = el("select", { class: "page-picker", "aria-label": "Settings page" });
  const nav = el("nav", { "aria-label": "Settings pages" }, el("span", { class: "brand" }, "THALVI"), search, pagePicker, items);
  const pagesNode = el("div", { class: "pages" });
  const empty = el("p", { class: "empty", hidden: true }, "No settings match your search.");
  const message = el("span", { class: "msg", role: "status" });
  const failure = banner("error");
  failure.classList.add("err");
  // A long failure scrolls inside the narrow bar; a tab stop lets the keyboard scroll it.
  failure.tabIndex = 0;
  failure.setAttribute("aria-label", "Error message");
  const copy = el("button", { type: "button", class: "quiet" }, "Copy");
  const dismiss = el("button", { type: "button", class: "quiet", "aria-label": "Dismiss error" }, "×");
  const bar = el("footer", { class: "bar", hidden: true }, message, failure, copy, dismiss);
  const main = el("main", {}, pagesNode, empty, bar);
  root.append(el("div", { class: "app" }, nav, main));
  showFullChoices(root);

  let pages: Page[] = [];
  let navButtons: HTMLButtonElement[] = [];
  let current = "recognition";
  /** Disclosures this search opened, so clearing it closes only those. */
  const openedBySearch = new Set<HTMLDetailsElement>();
  /** Disclosures whose open state search just set, so that toggle is not a user touch. */
  const openedProgrammatically = new Set<HTMLDetailsElement>();
  /** Disclosures the user opened or closed while searching; those keep that state. */
  const touchedDuringSearch = new Set<HTMLDetailsElement>();
  // What the desktop holds; pages read it and change it only through `apply`.
  let settings: Settings | null = null;
  let pageInputs: PageInputs | null = null;
  let loadRequest = 0;
  let windowReady = false;
  let runtimeFailure = "";
  let runtimeCauses: string[] = [];
  let loadFailure = "";
  let copyNote = "";
  let audio: AudioStatus = { selected: null, active: null, paused: false, problem: null };
  let status: Status = { state: "listening" };
  // Applies run one after another, each on top of the one before.
  let queue: Promise<unknown> = Promise.resolve();
  const live: PageContext["live"] = {
    level: () => undefined,
    listening: () => undefined,
    audio: () => undefined,
    speechModel: () => undefined,
    status: () => undefined,
    opened: () => undefined,
    look: () => undefined,
    refresh: () => undefined,
    update: () => undefined,
  };
  const controls = createControls((atOnce = false) => (!atOnce && DURING_CAPTURE.includes(status.state) ? APPLIED_LATER_TEXT : APPLIED_TEXT));

  /** A row, a nested field, or its hint matches. Only the row's own hint, so a nested row matches on its own. */
  function matchesQuery(node: HTMLElement, query: string): boolean {
    if (query === "") return true;
    const label = node.dataset["label"] ?? "";
    if (label.toLowerCase().includes(query)) return true;
    return (node.querySelector(":scope > .what")?.textContent ?? "").toLowerCase().includes(query);
  }

  function applyView(): void {
    const query = search.value.trim().toLowerCase();
    // A search can show several pages at once, and then each page keeps its heading; one shown page is named by the picker.
    root.dataset["searching"] = String(query !== "");
    if (query === "") {
      for (const node of openedBySearch) {
        if (!touchedDuringSearch.has(node)) node.open = false;
      }
      openedBySearch.clear();
      touchedDuringSearch.clear();
    }
    for (const label of groupLabels) label.hidden = query !== "";
    let matches = 0;
    for (const page of pages) {
      const rows = page.node.querySelectorAll<HTMLElement>(".row, .trow.add-recognizer");
      let shown = 0;
      for (const row of rows) {
        const match = matchesQuery(row, query);
        row.hidden = !match;
        // A row its page can't offer right now hides by its class and doesn't count as found.
        if (match && !row.classList.contains("off")) shown += 1;
        if (query !== "" && match) reveal(row);
      }
      if (query !== "") {
        for (const field of page.node.querySelectorAll<HTMLElement>(".mini")) {
          const name = field.querySelector("span")?.textContent ?? "";
          const labelled = field.querySelector("[aria-label]")?.getAttribute("aria-label") ?? "";
          if (`${name}\n${labelled}`.toLowerCase().includes(query)) {
            shown += 1;
            reveal(field);
          }
        }
      }
      for (const heading of page.node.querySelectorAll<HTMLElement>("[data-group]")) heading.hidden = query !== "";
      page.node.hidden = query === "" ? page.id !== current : shown === 0;
      matches += shown;
    }
    if (query !== "" && matches === 0) {
      for (const page of pages) {
        if (!`${page.title}\n${page.summary}`.toLowerCase().includes(query)) continue;
        page.node.hidden = false;
        for (const node of page.node.querySelectorAll<HTMLElement>(".row, .trow.add-recognizer, [data-group]")) node.hidden = false;
        matches += 1;
      }
    }
    empty.hidden = query === "" || matches > 0;
    for (const button of navButtons) {
      if (query === "" && button.dataset["page"] === current) button.setAttribute("aria-current", "page");
      else button.removeAttribute("aria-current");
    }
  }

  /** Opens every disclosure and hidden ancestor between `node` and its page, so a folded match can be used. */
  function reveal(node: HTMLElement): void {
    let currentNode: HTMLElement | null = node;
    while (currentNode !== null && !currentNode.matches("section[data-page]")) {
      if (currentNode instanceof HTMLDetailsElement && !currentNode.open) {
        openedBySearch.add(currentNode);
        openedProgrammatically.add(currentNode);
        currentNode.open = true;
      }
      const ancestor: HTMLElement | null = currentNode.parentElement;
      if (ancestor?.hidden === true && !ancestor.matches("section[data-page]")) ancestor.hidden = false;
      currentNode = ancestor;
    }
  }

  function feedback(): void {
    const shownFailure = loadFailure || runtimeFailure;
    if (failure.textContent === shownFailure && message.textContent === copyNote) return;
    const active = document.activeElement;
    const row = active instanceof HTMLElement && pagesNode.contains(active) ? active.closest(".row") ?? active : null;
    const before = row?.getBoundingClientRect();
    const viewport = before === undefined ? undefined : pagesNode.getBoundingClientRect();
    if (failure.textContent !== shownFailure) {
      copy.textContent = "Copy";
      copyNote = "";
    }
    failure.textContent = shownFailure;
    failure.hidden = shownFailure === "";
    if (shownFailure === "" && bar.contains(document.activeElement)) {
      const target = pages.find((page) => page.id === current && !page.node.hidden)?.node
        ?? pages.find((page) => !page.node.hidden)?.node
        ?? search;
      target.focus({ preventScroll: true });
    }
    copy.hidden = shownFailure === "";
    dismiss.hidden = shownFailure === "";
    message.textContent = copyNote;
    bar.hidden = shownFailure === "" && copyNote === "";
    // A taller footer can clip the row the user was on even though it leaves keyboard focus there.
    if (row !== null && before !== undefined && viewport !== undefined
        && before.top >= viewport.top - 1 && before.bottom <= viewport.bottom + 1
        && row.getBoundingClientRect().bottom > pagesNode.getBoundingClientRect().bottom + 1) {
      row.scrollIntoView({ block: "nearest" });
    }
  }

  let lastState: Status["state"] | null = null;
  const focusable = ":is(button, input, select, textarea, summary, [tabindex]):not(:disabled)";

  interface FocusPlace {
    page: string;
    row: string | null;
    control: string;
    index: number;
  }

  function controlKey(node: HTMLElement): string {
    const labelled = node.getAttribute("aria-label");
    if (labelled !== null && labelled !== "") return `${node.tagName}:${labelled}`;
    if (node instanceof HTMLInputElement || node instanceof HTMLTextAreaElement || node instanceof HTMLSelectElement) {
      const label = node.id === "" ? undefined : Array.from(document.querySelectorAll("label")).find((candidate) => candidate.htmlFor === node.id);
      const name = (label?.textContent ?? node.closest("label")?.textContent ?? "").trim();
      const placeholder = node.getAttribute("placeholder") ?? "";
      return `${node.tagName}:${name}:${placeholder}:${node instanceof HTMLInputElement ? node.type : ""}`;
    }
    return `${node.tagName}:${node.textContent.trim()}`;
  }

  function focusPlace(active: Element | null): FocusPlace | null {
    if (!(active instanceof HTMLElement) || !pagesNode.contains(active)) return null;
    const page = active.closest<HTMLElement>("section[data-page]");
    if (page === null) return null;
    const pageId = page.dataset["page"];
    if (pageId === undefined) return null;
    const row = active.closest<HTMLElement>(".row");
    const control = controlKey(active);
    const scope = row ?? page;
    const same = Array.from(scope.querySelectorAll<HTMLElement>(focusable)).filter((node) => controlKey(node) === control);
    return { page: pageId, row: row?.dataset["label"] ?? null, control, index: same.indexOf(active) };
  }

  function restoreFocus(place: FocusPlace): void {
    const page = pages.find((known) => known.id === place.page);
    if (page === undefined) return;
    const row = place.row === null
      ? undefined
      : Array.from(page.node.querySelectorAll<HTMLElement>(".row")).find((known) => known.dataset["label"] === place.row);
    const scope = row ?? page.node;
    const same = Array.from(scope.querySelectorAll<HTMLElement>(focusable)).filter((node) => controlKey(node) === place.control);
    const target = same[place.index] ?? same.at(-1);
    if (target !== undefined && target.closest("[hidden]") === null) target.focus();
    else if (!page.node.hidden) page.node.focus();
    else search.focus();
  }

  /** Reads again what lives on disk; focus stays on the user's control, or moves to its replacement when a page rebuilt it. */
  function refresh(): void {
    const active = document.activeElement;
    const container = active && pagesNode.contains(active) ? active.closest<HTMLElement>("[data-id]") : null;
    const page = container?.closest<HTMLElement>("section[data-page]")?.dataset["page"];
    const id = container?.dataset["id"];
    const index = active && container ? Array.from(container.querySelectorAll(focusable)).indexOf(active) : -1;
    live.refresh();
    if (index < 0 || pagesNode.contains(document.activeElement)) return;
    const rebuilt = Array.from(pages.find((known) => known.id === page)?.node.querySelectorAll<HTMLElement>("[data-id]") ?? [])
      .find((known) => known.dataset["id"] === id);
    rebuilt?.querySelectorAll<HTMLElement>(focusable)[index]?.focus();
  }

  function showStatus(next: Status): void {
    // A download or retry finishes behind this long-lived window, so what lives on disk is read again when the app's state changes.
    if (lastState !== null && next.state !== lastState) refresh();
    lastState = next.state;
    // A change made during a capture is in effect once the capture is over.
    if (DURING_CAPTURE.includes(status.state) && !DURING_CAPTURE.includes(next.state)) {
      for (const applied of pagesNode.querySelectorAll(".applied")) {
        if (applied.textContent === APPLIED_LATER_TEXT) applied.textContent = APPLIED_TEXT;
      }
    }
    // Dismissing takes the offer off the failure, and the app publishes it again; that keeps the dismissal.
    const offerTakenAway =
      status.state === "failed" && next.state === "failed" && status.notice === next.notice && status.offer !== null && next.offer === null;
    status = next;
    if (!offerTakenAway) {
      runtimeFailure = next.state === "failed" ? next.notice : "";
      runtimeCauses = next.state === "failed" ? next.causes : [];
    }
    live.status(next);
    feedback();
  }

  function showAudio(next: AudioStatus): void {
    audio = next;
    live.audio(next);
    live.listening(!next.paused);
    if (next.paused || next.active === null) live.level(0);
    feedback();
  }

  function typingNow(): Typing | null {
    const active = document.activeElement;
    if (!(active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement) || !pagesNode.contains(active)) return null;
    const row = active.closest<HTMLElement>(".row");
    const page = active.closest<HTMLElement>("section[data-page]");
    if (!row || !page) return null;
    const inputs = Array.from(row.querySelectorAll("input, textarea"));
    return {
      page: page.dataset["page"] ?? "",
      row: row.dataset["label"] ?? "",
      index: inputs.indexOf(active),
      value: active.value,
      start: active.selectionStart,
      end: active.selectionEnd,
    };
  }

  function typeAgain(typing: Typing): void {
    const page = pages.find((known) => known.id === typing.page);
    const row = Array.from(page?.node.querySelectorAll<HTMLElement>(".row") ?? []).find((known) => known.dataset["label"] === typing.row);
    const field = row?.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>("input, textarea")[typing.index];
    if (!field) return;
    field.value = typing.value;
    field.focus();
    // A number field has no caret.
    if (typing.start !== null && typing.end !== null) field.setSelectionRange(typing.start, typing.end);
    // Setting a value from code is not an edit, so leaving the field would not apply it unless it is told.
    field.addEventListener("blur", () => {
      field.dispatchEvent(new Event("change", { bubbles: true }));
    }, { once: true });
  }

  /** Shows a look at once; its stylesheet is already on the page. */
  function showLook(look: Look): void {
    applyLook(root, look);
    live.look(look);
  }

  /** The settings with every on-device model choice removed, so a model switch alone is not a difference. */
  function withoutModelChoice(value: Settings): Settings {
    const entries = value.stt.entries.map((entry) => {
      if (entry.kind !== "on_device") return entry;
      const withoutModel = { ...entry };
      delete withoutModel.model;
      return withoutModel;
    });
    return { ...value, stt: { ...value.stt, entries } };
  }

  /** True when an on-device model choice is the only difference between the held and the read settings. */
  function modelSwitchedOnly(before: Settings, after: Settings): boolean {
    if (Object.keys(settingsPatch(before, after)).length === 0) return false;
    return Object.keys(settingsPatch(withoutModelChoice(before), withoutModelChoice(after))).length === 0;
  }

  /** True when the word list is the only difference between the held and the read settings. */
  function phrasesOnly(before: Settings, after: Settings): boolean {
    const patch = settingsPatch(before, after);
    const keys = Object.keys(patch);
    if (keys.length !== 1 || keys[0] !== "stt") return false;
    const stt = patch["stt"];
    if (typeof stt !== "object" || stt === null || Array.isArray(stt)) return false;
    const sttKeys = Object.keys(stt);
    return sttKeys.length === 1 && sttKeys[0] === "phrases";
  }

  function load(typing: Typing | null = null): void {
    const request = ++loadRequest;
    void loadSettings(request, typing).catch((error: unknown) => {
      if (request !== loadRequest) return;
      loadFailure = errorText(error);
      feedback();
    }).finally(() => {
      if (request !== loadRequest || windowReady) return;
      windowReady = true;
      void backend.settingsReady().catch((error: unknown) => {
        loadFailure = errorText(error);
        feedback();
      });
    });
  }

  async function loadSettings(request: number, typing: Typing | null): Promise<void> {
    loadFailure = "";
    feedback();
    await queue;
    if (request !== loadRequest) return;
    const loaded = await backend.getSettings();
    if (request !== loadRequest) return;
    const microphones = await backend.listMicrophones().catch((error: unknown) => ({ error: errorText(error) }));
    const holdKeyUnavailable = await backend.getHoldKeyUnavailable();
    const appStylesUnavailable = await backend.getAppStylesUnavailable();
    const keyDefaults = await backend.getKeyDefaults();
    const startAtLogin = await backend.getStartAtLogin().catch((error: unknown): SwitchRead => ({ kind: "unreadable", message: errorText(error) }));
    const menuEntry = await backend.getMenuEntry().catch((error: unknown): SwitchRead => ({ kind: "unreadable", message: errorText(error) }));
    const pasteKeys = await backend.getPasteKeysSwitch().catch((error: unknown): PasteKeysRead => ({ kind: "unreadable", message: errorText(error) }));
    const loadedAudio = await backend.getAudio().catch(() => ({
      selected: loaded.microphone,
      active: null,
      paused: false,
      problem: null,
    }));
    if (request !== loadRequest) return;
    audio = loadedAudio;
    const nextInputs: PageInputs = { microphones, holdKeyUnavailable, appStylesUnavailable, keyDefaults, startAtLogin, menuEntry, pasteKeys };
    if (settings !== null && pageInputs !== null && Object.keys(settingsPatch(pageInputs, nextInputs)).length === 0) {
      if (modelSwitchedOnly(settings, loaded)) {
        // Pages keep their controls and any open draft through a model-only reload.
        settings.stt.entries = loaded.stt.entries;
        showAudio(audio);
        refresh();
        return;
      }
      if (phrasesOnly(settings, loaded)) {
        if (loaded.stt.phrases === undefined) delete settings.stt.phrases;
        else settings.stt.phrases = loaded.stt.phrases;
        showAudio(audio);
        refresh();
        return;
      }
    }
    const focused = focusPlace(document.activeElement);
    settings = loaded;
    pageInputs = nextInputs;
    root.dataset["colorScheme"] = loaded.color_scheme;
    showLook(loaded.look);
    live.opened = () => undefined;
    live.refresh = () => undefined;
    pages = buildPages({
      ...nextInputs, settings: loaded, backend, open, focusSearch: () => { search.focus({ preventScroll: true }); }, controls, audio, live, apply, reloadSettings: () => { load(typingNow()); }, showLook,
    });
    pagesNode.replaceChildren(...pages.map((page) => page.node));
    // Keep the fixed sidebar attached so its buttons never lose focus during a reload.
    if (navButtons.length === 0) {
      navButtons = pages.map((page) => {
        const button = el("button", { type: "button", "data-page": page.id }, pageIcon(page.id), page.title);
        button.addEventListener("click", () => {
          open(page.id);
        });
        (groupButtons.get(page.id) ?? items).append(button);
        return button;
      });
      pagePicker.replaceChildren(...pages.map((page) => el("option", { value: page.id }, page.title)));
      pagePicker.value = current;
    }
    showAudio(audio);
    feedback();
    applyView();
    if (typing) typeAgain(typing);
    if (focused !== null && !pagesNode.contains(document.activeElement)) restoreFocus(focused);
    live.opened(current);
  }

  /** Applies one change on top of what the desktop holds; rejects with the plain reason it was refused, and then nothing changed. */
  function apply(change: (settings: Settings) => void, options: ApplyOptions = {}): Promise<void> {
    const run = async (): Promise<void> => {
      if (settings === null) throw new Error("The settings are not loaded.");
      const next = structuredClone(settings);
      change(next);
      const patch = settingsPatch(settings, next);
      if (Object.keys(patch).length === 0) return;
      try {
        await backend.saveSettings(patch);
      } catch (error) {
        const reason = errorText(error);
        throw new Error(options.explain ? options.explain(reason) : reason);
      }
      for (const key of Object.keys(settings)) Reflect.deleteProperty(settings, key);
      Object.assign(settings, next);
      if ("color_scheme" in patch) root.dataset["colorScheme"] = next.color_scheme;
    };
    const result = queue.then(run);
    queue = result.catch(() => undefined);
    return result;
  }

  function open(id: string): void {
    const next = pages.find((page) => page.id === id);
    if (!next) return;
    const active = document.activeElement;
    if (active !== null && pagesNode.contains(active) && !next.node.contains(active)) {
      // A hidden page's focused select keeps WebKitGTK holding the keyboard, so focus must leave it.
      next.node.hidden = false;
      next.node.focus({ preventScroll: true });
    }
    current = id;
    pagePicker.value = id;
    search.value = "";
    applyView();
    live.opened(id);
  }

  search.addEventListener("input", applyView);
  pagePicker.addEventListener("change", () => {
    open(pagePicker.value);
  });
  const touchedByUser = (event: Event): void => {
    if (search.value.trim() === "") return;
    const node = event.target instanceof Element ? event.target.closest("details") : null;
    if (!(node instanceof HTMLDetailsElement) || !openedBySearch.has(node)) return;
    // Setting open fires toggle, synchronously in jsdom and later in WebKit. Both are the open
    // search made, so they are ignored until the user clicks the summary.
    if (event.type === "toggle" && openedProgrammatically.has(node)) return;
    openedProgrammatically.delete(node);
    touchedDuringSearch.add(node);
  };
  pagesNode.addEventListener("toggle", touchedByUser, true);
  pagesNode.addEventListener("click", (event) => {
    if (!(event.target instanceof Element) || !event.target.closest("summary")) return;
    queueMicrotask(() => { touchedByUser(event); });
  }, true);

  copy.addEventListener("click", () => {
    const causes = loadFailure === "" ? runtimeCauses : [];
    backend.copyReport(failure.textContent, causes).then(
      () => {
        copyNote = "";
        feedback();
        copy.textContent = "Copied";
      },
      (error: unknown) => {
        copyNote = `Could not copy: ${errorText(error)}`;
        feedback();
      },
    );
  });
  dismiss.addEventListener("click", () => {
    if (loadFailure !== "") {
      loadFailure = "";
    } else {
      runtimeFailure = "";
      backend.dismissError().catch((error: unknown) => {
        loadFailure = errorText(error);
        feedback();
      });
    }
    feedback();
  });

  backend.onLevel((level) => {
    live.level(audio.paused || audio.active === null ? 0 : level);
  });
  backend.onAudio(showAudio);
  backend.onSpeechModelProgress((progress) => {
    live.speechModel(progress);
    if (progress.status === "done") refresh();
  });
  backend.onOpenPage(open);
  backend.onUpdate((state) => {
    live.update(state);
  });
  backend.onThemeChanged((dark) => { void backend.setDark(dark); });
  backend.onSettingsChangedElsewhere(() => {
    load(typingNow());
  });
  backend.onStatus(showStatus);
  backend.getStatus().then(showStatus).catch((error: unknown) => {
    runtimeFailure = errorText(error);
    runtimeCauses = [];
    feedback();
  });
  load();
}
