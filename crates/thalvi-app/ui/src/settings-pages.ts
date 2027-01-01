// The settings pages: each builds its rows from the settings and applies a change as soon as it is valid.

import type {
  AudioStatus,
  Backend,
  BuildInfo,
  ChatBuild,
  Draft,
  DraftOutcome,
  Ending,
  HistoryEntry,
  HistoryOutcome,
  KeyBind,
  KeyGrant,
  KeyDefaults,
  KeyMode,
  Learning,
  ScriptActionKind,
  ScriptSettings,
  AppSettings,
  LiveEntry,
  Look,
  OnDeviceEntry,
  OpenAiEntry,
  PasteKeysState,
  PendingModel,
  PhraseReplacement,
  RealtimeEntry,
  OpenAiRequest,
  Settings,
  SpeechModelInfo,
  SpeechModelProgress,
  Status,
  SpeechEntry,
  UpdateChannel,
  UpdateState,
  WakeModelInfo,
  SwitchState,
  WritingAppStyle,
  WritingOpening,
  WritingSettings,
} from "./contract.ts";
import { DownloadFailure, errorText } from "./contract.ts";
import type { Controls, Field } from "./controls.ts";
import { uid } from "./controls.ts";
import { banner, disclosureMemory, el, focusAfterRemoval, setChildren } from "./dom.ts";
import { lookPicker } from "./look.ts";

/** What a control says once its value is applied. */
export const APPLIED_TEXT = "Applied.";
/** What it says while a capture runs: the running one keeps the settings it started with. */
export const APPLIED_LATER_TEXT = "Applied. From the next dictation.";

/** While one of these runs, a change is held until the capture is over. */
export const DURING_CAPTURE: readonly Status["state"][] = ["starting", "capturing", "recordingAudio", "picking", "pending", "writing", "thinking", "startingChat", "working", "transcribing", "finishing", "cleaningUp"];

/** The settings as the desktop holds them: pages read them and change them only through `apply`. */
type DeepReadonly<T> = T extends (infer U)[] ? readonly DeepReadonly<U>[] : T extends object ? { readonly [K in keyof T]: DeepReadonly<T[K]> } : T;

export interface PageContext {
  settings: DeepReadonly<Settings>;
  backend: Backend;
  controls: Controls;
  /** Microphone names, or why they could not be listed. */
  microphones: string[] | { error: string };
  /** The microphone actually open when the pages were built. */
  audio: AudioStatus;
  /** What GNOME, which hands out keys itself, has given Thalvi; null on the other desktops. */
  keyGrant: KeyGrant | null;
  /** Why this desktop cannot match app styles, or null where it can. */
  appStylesUnavailable: string | null;
  /** The keys this desktop starts with. */
  keyDefaults: KeyDefaults;
  /** Whether the OS starts Thalvi at login, or why that could not be read. */
  startAtLogin: SwitchRead;
  /** Whether Thalvi is in the app menu, or why that could not be read. */
  menuEntry: SwitchRead;
  /** Whether this desktop offers the paste-keys switch, or why that could not be read. */
  pasteKeys: PasteKeysRead;
  /** Shows a look on this window at once, before the desktop has saved it. */
  showLook: (look: Look) => void;
  /** Shows the page with this id. */
  open: (id: string) => void;
  /** Moves focus to the shell's search, for when a page-level focus target cannot take it (a search can hide it). */
  focusSearch: () => void;
  /** Hooks the shell calls on live events; a page assigns the ones it shows. */
  live: {
    level: (level: number) => void;
    listening: (on: boolean) => void;
    audio: (audio: AudioStatus) => void;
    speechModel: (progress: SpeechModelProgress) => void;
    status: (status: Status) => void;
    /** The page with this id was opened, or is shown again after a rebuild. */
    opened: (id: string) => void;
    /** The look shown on this window changed. */
    look: (look: Look) => void;
    /** The app's state changed, so what a page shows from disk may be out of date. */
    refresh: () => void;
    /** The held word list was read again. */
    words: () => void;
    /** The update's state changed. */
    update: (state: UpdateState) => void;
    /** GNOME granted, changed or took back the keys. */
    keyGrant: (grant: KeyGrant) => void;
  };
  /** Applies `change` on top of the settings now held; rejects with the plain reason it was refused, and then nothing changed. */
  apply: (change: (settings: Settings) => void, options?: ApplyOptions) => Promise<void>;
  /** Reads the word list again after a suggestion was accepted. */
  reloadWordList: () => void;
}

export interface ApplyOptions {
  /** Rewrites the reason a refused change is shown with. */
  explain?: (reason: string) => string;
}

const DROPPED_TEXT = "This entry changed elsewhere, so the typed text was dropped.";

/** A refusal that already shows on its row, because the entry's typed text was dropped. */
export class DroppedTextError extends Error {
  constructor() {
    super(DROPPED_TEXT);
  }
}

/** Shows on the row that its entry changed elsewhere and the typed text was dropped. */
export function showDroppedText(row: HTMLElement | null | undefined): void {
  const notice = row?.querySelector<HTMLElement>(":scope > .ctl > .stack.wide > .note");
  if (notice == null) return;
  notice.textContent = DROPPED_TEXT;
  notice.hidden = false;
}

/** True while the row shows that its entry changed elsewhere and the typed text was dropped. */
export function showsDroppedText(row: HTMLElement | null | undefined): boolean {
  const notice = row?.querySelector<HTMLElement>(":scope > .ctl > .stack.wide > .note");
  return notice != null && !notice.hidden && notice.textContent === DROPPED_TEXT;
}

function droppedTextError(rowLabel: string): DroppedTextError {
  const row = Array.from(document.querySelectorAll<HTMLElement>(".row")).find((known) => known.dataset["label"] === rowLabel);
  showDroppedText(row);
  return new DroppedTextError();
}

function sameScript(a: ScriptSettings, b: ScriptSettings): boolean {
  return a.phrase === b.phrase && a.action === b.action && a.destination === b.destination && (a.label ?? null) === (b.label ?? null);
}

function sameAppStyle(a: WritingAppStyle, b: WritingAppStyle): boolean {
  return a.app === b.app && (a.title ?? null) === (b.title ?? null);
}

/** Finds the entry that was at `index` in `before` in `after`, or null when it changed or cannot be identified. */
function matchedEntry<T>(before: readonly T[], index: number, after: readonly T[], same: (a: T, b: T) => boolean): number | null {
  const typed = before[index];
  if (typed === undefined) return null;
  if (after.length === before.length && after.every((entry, at) => {
    if (at === index) return true;
    const earlier = before[at];
    return earlier !== undefined && same(entry, earlier);
  })) {
    return index;
  }
  // The saved values must be unique in both lists, or the match is ambiguous.
  const beforeCount = before.filter((entry) => same(entry, typed)).length;
  const matches = after.map((entry, at) => (same(entry, typed) ? at : -1)).filter((at) => at >= 0);
  if (beforeCount !== 1 || matches.length !== 1) return null;
  return matches[0] ?? null;
}

/** The index a script built at `index` from `before` has in `after`, or null when it is gone or ambiguous. */
export function scriptIndex(before: readonly ScriptSettings[], index: number, after: readonly ScriptSettings[]): number | null {
  return matchedEntry(before, index, after, sameScript);
}

/** The index an app style built at `index` from `before` has in `after`, or null when it is gone or ambiguous. */
export function appStyleIndex(before: readonly WritingAppStyle[], index: number, after: readonly WritingAppStyle[]): number | null {
  const app = before[index]?.app;
  const [match, ...others] = after.flatMap((style, at) => (style.app === app ? [at] : []));
  if (match !== undefined && others.length === 0 && before.filter((style) => style.app === app).length === 1) return match;
  // Several styles share the app, so the title or the position tells them apart.
  const at = matchedEntry(before, index, after, sameAppStyle);
  return at !== null && after[at]?.app === before[index]?.app ? at : null;
}

/** An OS switch as read, or why it could not be. */
export type SwitchRead = SwitchState | { kind: "unreadable"; message: string };

/** The paste-keys switch as read, or why it could not be. */
export type PasteKeysRead = PasteKeysState | { kind: "unreadable"; message: string };

export interface Page {
  id: string;
  title: string;
  summary: string;
  node: HTMLElement;
}

const ENDINGS: readonly (readonly [Ending, string])[] = [
  ["paste", "Paste"],
  ["write", "Write & paste"],
  ["submit", "Paste + Enter"],
  ["task", "Run task"],
  ["scratch", "Scratch draft"],
  ["cancel", "Cancel"],
];
const SCRIPT_ACTIONS: readonly (readonly [ScriptActionKind, string])[] = [
  ["open_url", "Open web address"],
  ["focus_app", "Focus app"],
];
const OPEN_AI_REQUESTS: readonly (readonly [OpenAiRequest, string])[] = [
  ["transcriptions", "Transcriptions"],
  ["chat", "Chat with audio"],
];
const SPEECH_MODEL = "nemotron_160ms";
/** Like the config, a speech model name with a path separator is a folder of the user's own. */
const isModelFolder = (name: string): boolean => /[\\/]/.test(name);
const WAKE_MODELS: readonly (readonly [string, string])[] = [
  ["hey_thalvi", "Hey Thalvi"],
  ["hey_mycroft", "Hey Mycroft"],
  ["hey_jarvis", "Hey Jarvis"],
];
const CUSTOM_MODEL = "__custom";
const OUTCOMES: Record<HistoryOutcome, string> = { accepted: "Delivered", cancelled: "Cancelled", failed: "Failed" };
const DRAFT_OUTCOMES: Record<DraftOutcome, string> = {
  delivered: "Delivered.",
  cancelled: "You cancelled this one, so nothing was pasted.",
  failed: "This was not delivered.",
  maybePartial: "Thalvi may or may not have pasted this text. Check the window before trying again, or use Copy text.",
};
/** While one of these runs the status changes with every word; the draft is read again once it ends. */
const CAPTURE_STATES: readonly Status["state"][] = ["starting", "capturing", "recordingAudio", "pending", "writing", "thinking", "working", "cleaningUp"];
const WHEN = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });

/**
 * Characters a hint may use and still fit on one line at a 400 px window, in every look.
 * At `max-width: 560px` the page padding is 10 px a side. Neon leaves a folded row 372 px.
 * Holo and Gunmetal pad the group as well (16 px and 14 px a side) and draw a 1 px or 3 px
 * border, leaving 340 px and 344 px. Their hints are 11.5 px monospace (`--mono`, Noto Sans
 * Mono here) at 6.90 px a character of ordinary prose, so `floor(340 / 6.90)` is 49. Neon is
 * wider. 48 stays inside that.
 */
export const HINT_BUDGET = 48;

export function row(label: string, hint: string | readonly string[] | null, control: Field | HTMLElement, support?: HTMLElement): HTMLElement {
  const labelId = uid("l");
  const field = control instanceof HTMLElement ? { node: control, field: null } : control;
  const labelable =
    field.field instanceof HTMLInputElement ||
    field.field instanceof HTMLSelectElement ||
    field.field instanceof HTMLTextAreaElement ||
    field.field instanceof HTMLButtonElement;
  const name =
    labelable && field.field
      ? el("label", { id: labelId, for: field.field.id }, label)
      : el("span", { id: labelId }, label);
  if (!labelable) {
    field.node.setAttribute("aria-labelledby", labelId);
    if (field.field === null) field.node.setAttribute("role", "group");
  }
  const what = el("div", { class: "what" }, name);
  if (hint) for (const line of typeof hint === "string" ? [hint] : hint) what.append(el("small", {}, line));
  if (support !== undefined) what.append(support);
  const result = el("div", { class: "row" }, what, el("div", { class: "ctl" }, field.node));
  result.dataset["label"] = label.toLowerCase();
  if (field.node.classList.contains("wide")) result.classList.add("wide");
  return result;
}

/** Open disclosures, for the life of this window. Keyed by page, group and entry, not by the node a rebuild replaces. */
const disclosed = disclosureMemory();

/** While true, the user chose "On a server" but has not saved an address and model yet. */
let serverDraft = false;

/**
 * Secondary controls behind the existing native Details pattern.
 * A default starts closed. A changed value stays closed and the summary names what changed.
 * An invalid value opens the disclosure so it is never hidden. A secret is only "key set".
 */
function details(
  id: string,
  summary: string,
  body: HTMLElement[],
  options: { open?: boolean; invalid?: boolean } = {},
): HTMLDetailsElement {
  const node = el("details", { class: "fold", "data-fold": id }, el("summary", {}, summary), ...body);
  const open = options.invalid === true || disclosed.has(id);
  node.open = open;
  if (options.invalid === true) disclosed.add(id);
  const remember = (): void => {
    if (node.open) disclosed.add(id);
    else disclosed.delete(id);
  };
  node.addEventListener("toggle", remember);
  // A summary click flips the disclosure. jsdom does that without a toggle event, so the click is remembered too.
  node.querySelector("summary")?.addEventListener("click", () => {
    queueMicrotask(remember);
  });
  return node;
}

/** The catalog threshold of a dictation wake model; a file of the user's own starts at 0.5. */
function defaultThreshold(model: string): number {
  if (model === "hey_thalvi") return 0.7;
  return 0.5;
}

/** A number as its row shows it: a slider prints two decimals and drops trailing zeros. */
export function shownNumber(value: number): string {
  return value.toFixed(2).replace(/\.?0+$/, "");
}

/** A short summary of values that differ from the defaults; empty when nothing does. */
function changedSummary(parts: readonly (readonly [string, string | number, string | number])[]): string {
  const text = (value: string | number): string => typeof value === "number" ? shownNumber(value) : value;
  const changed = parts.filter(([, value, start]) => value !== start).map(([name, value]) => `${name} ${text(value)}`);
  return changed.length === 0 ? "" : ` · ${changed.join(", ")}`;
}

function button(label: string, onClick: () => void, className = ""): HTMLButtonElement {
  const node = el("button", { type: "button", class: className }, label);
  node.addEventListener("click", () => {
    if (node.getAttribute("aria-disabled") !== "true") onClick();
  });
  return node;
}

/** Marks a control busy: unlike `disabled`, it keeps keyboard focus. A `button` and `switchRow`'s switch ignore presses meanwhile. */
function busy(node: HTMLButtonElement | HTMLInputElement, on: boolean): void {
  if (on) node.setAttribute("aria-disabled", "true");
  else node.removeAttribute("aria-disabled");
}

function note(): HTMLElement {
  return banner("error");
}

function say(target: HTMLElement, message: string): void {
  target.textContent = message;
  target.hidden = message === "";
}

function listText(values: readonly string[]): string {
  return values.join(", ");
}

function parseList(value: string): string[] {
  return value
    .split(",")
    .map((part) => part.trim())
    .filter((part) => part !== "");
}

function normalize(phrase: string): string {
  return phrase.toLowerCase().split(/\s+/).filter(Boolean).join(" ");
}

/** Reads a phrase the way the desktop does: lowercase, runs of anything but letters and digits one space. */
function openingWords(phrase: string): string {
  return phrase.toLowerCase().split(/[^\p{Alphabetic}\p{N}]+/u).filter(Boolean).join(" ");
}

function miniField(label: string, field: Field): HTMLElement {
  return el("label", { class: "mini" }, el("span", {}, label), field.node);
}

function fileName(path: string): string {
  return path.split(/[\\/]/).pop() ?? path;
}

interface WakeHead {
  custom: boolean;
  customPath: string;
  render: () => void;
  sayProblem: (message: string) => void;
  /** Says why the last read failed, until a read works. */
  readFailed: (message: string) => void;
  readDone: () => void;
}

/** The dictation wake picker: catalog phrases with download badges, or a custom `.onnx` file. */
function wakeHeads(context: PageContext): { model: HTMLElement; threshold: HTMLElement } {
  const { settings, controls, backend, live, apply } = context;
  const infos = new Map<string, WakeModelInfo>();
  const downloading = new Set<string>();
  const heads: WakeHead[] = [];
  let readFailed = false;
  let reads = 0;

  function head(): { model: HTMLElement; threshold: HTMLElement } {
    const name = "dictation";
    const picker = el("select", { id: uid("f") });
    const badge = el("span", { class: "badge" });
    const problem = note();
    const readProblem = note();
    const chosenFile = el("span", { class: "unit" });
    const applied = el("small", { class: "applied", role: "status" });
    const model = (): string => settings.wake.capture.model;
    let failedDownload: string | null = null;
    const state: WakeHead = {
      custom: !WAKE_MODELS.some(([known]) => known === model()),
      customPath: "",
      render: () => undefined,
      sayProblem: (message) => {
        failedDownload = null;
        say(problem, message);
      },
      readFailed: (message) => {
        say(readProblem, message);
      },
      readDone: () => {
        say(readProblem, "");
        if (failedDownload !== null && infos.get(failedDownload)?.cached === true) state.sayProblem("");
      },
    };
    if (state.custom) state.customPath = model();
    function startDownload(wanted: string): void {
      state.sayProblem("");
      downloading.add(wanted);
      state.render();
      backend.downloadWakeModel(wanted).then(
        () => {
          downloading.delete(wanted);
          const info = infos.get(wanted);
          if (info) info.cached = true;
          for (const other of heads) other.render();
        },
        (error: unknown) => {
          downloading.delete(wanted);
          state.sayProblem(errorText(error));
          failedDownload = wanted;
          const onRow = field.node.contains(document.activeElement);
          state.render();
          if (onRow && !download.hidden) {
            download.focus();
            // Leaving an open picker commits its highlighted choice before Download takes focus, which can hide Download.
            if (document.activeElement !== download) picker.focus();
          }
        },
      );
    }
    const download = button("Download", () => {
      startDownload(model());
    });

    /** Applies a model, and the threshold it starts at when it has one; says why not, and keeps the model in use. */
    function use(wanted: string, threshold: number | undefined, wasCustom: boolean): Promise<boolean> {
      state.sayProblem("");
      applied.textContent = "";
      return apply((next) => {
        next.wake.capture.model = wanted;
        if (threshold !== undefined) next.wake.capture.threshold = threshold;
      }).then(
        () => {
          applied.textContent = controls.confirmation();
          return true;
        },
        (error: unknown) => {
          state.custom = wasCustom;
          state.sayProblem(errorText(error));
          return false;
        },
      );
    }

    /** Checks the model file is a wake model, then applies it. */
    function useFile(path: string, wasCustom: boolean): void {
      backend.validateWakeModels(path).then(
        () => use(path, undefined, wasCustom),
        (error: unknown) => {
          state.sayProblem(errorText(error));
        },
      ).then(() => {
        for (const other of heads) other.render();
      }, () => undefined);
    }

    const browse = button("Browse…", () => {
      backend.pickWakeModelFile().then(
        (path) => {
          if (path === null) return;
          state.customPath = path;
          state.render();
          useFile(path, state.custom);
        },
        (error: unknown) => {
          state.sayProblem(errorText(error));
        },
      );
    });
    const customRow = el("div", { class: "trow file" }, el("span", { class: "supporting" }, "Custom model"), browse, chosenFile);
    state.render = () => {
      picker.replaceChildren(
        ...WAKE_MODELS.map(([known, label]) => {
          const info = infos.get(known);
          const status = downloading.has(known)
            ? "Downloading…"
            : readFailed
              ? "Unknown"
              : info
                ? info.cached ? "Ready" : "Not downloaded"
                : "";
          return el("option", { value: known }, status === "" ? label : `${label} — ${status}`);
        }),
        el("option", { value: CUSTOM_MODEL }, "Custom model…"),
      );
      picker.value = state.custom ? CUSTOM_MODEL : model();
      const info = infos.get(model());
      badge.textContent = state.custom
        ? state.customPath === ""
          ? "No file chosen"
          : "Custom model"
        : downloading.has(model())
          ? "Downloading…"
          : readFailed
            ? "Unknown"
            : info
              ? info.cached
                ? "Ready"
                : "Not downloaded"
              : "Checking…";
      badge.dataset["on"] = String(!state.custom && !readFailed && info?.cached === true);
      const hideDownload = state.custom || downloading.has(model()) || readFailed || info?.cached !== false;
      // Hiding a focused Download would drop focus to the page.
      if (hideDownload && document.activeElement === download) picker.focus();
      download.hidden = hideDownload;
      customRow.hidden = !state.custom;
      chosenFile.textContent = state.customPath === "" ? "" : fileName(state.customPath);
    };
    picker.addEventListener("change", () => {
      const wasCustom = state.custom;
      if (picker.value === CUSTOM_MODEL) {
        state.custom = true;
        if (state.customPath === "") state.sayProblem("Pick a wake model file with Browse… first.");
        else useFile(state.customPath, wasCustom);
      } else {
        state.custom = false;
        const wanted = picker.value;
        if (infos.get(wanted)?.cached === false && !downloading.has(wanted)) startDownload(wanted);
        const start = infos.get(wanted)?.threshold;
        if (start !== undefined) {
          const slider = threshold.field as HTMLInputElement;
          slider.value = String(start);
          slider.dispatchEvent(new Event("input"));
        }
        use(wanted, start, wasCustom).then((used) => {
          if (!used) {
            const slider = threshold.field as HTMLInputElement;
            slider.value = String(settings.wake.capture.threshold);
            slider.dispatchEvent(new Event("input"));
          }
          for (const other of heads) other.render();
        }, () => undefined);
      }
      for (const other of heads) other.render();
    });
    const threshold = controls.slider(settings.wake.capture.threshold, { min: 0.05, max: 1, step: 0.05 }, (value) =>
      apply((next) => {
        next.wake.capture.threshold = value;
      }),
    );
    heads.push(state);
    const field: Field = {
      node: el("div", { class: "stack wide" }, el("div", { class: "trow pick" }, picker, badge, download), customRow, applied, readProblem, problem),
      field: picker,
    };
    const thresholdRow = row(
      `Threshold (${name})`,
      "Higher is stricter; fewer false wakes.",
      threshold,
    );
    const shown = settings.wake.capture.threshold;
    const start = defaultThreshold(model());
    return {
      model: row(`Wake model (${name})`, ["Change the words you say to start dictation.", "Or add your own .onnx model file."], field),
      threshold: details("listening/Dictation wake word/threshold", `Wake sensitivity${changedSummary([["threshold", shown, start]])}`, [thresholdRow]),
    };
  }

  const nodes = head();
  function refresh(): void {
    const read = ++reads;
    backend.listWakeModels().then(
      (models) => {
        if (read !== reads) return;
        const changed = readFailed || models.some((info) => infos.get(info.name)?.cached !== info.cached);
        readFailed = false;
        for (const info of models) infos.set(info.name, info);
        for (const state of heads) state.readDone();
        // Rebuilding the options would disturb a dropdown the user has open.
        if (changed) for (const state of heads) state.render();
      },
      (error: unknown) => {
        if (read !== reads) return;
        const wasFailed = readFailed;
        readFailed = true;
        const message = errorText(error);
        for (const state of heads) {
          state.readFailed(message);
          if (!wasFailed) state.render();
        }
      },
    );
  }
  const before = live.refresh;
  live.refresh = () => {
    before();
    refresh();
  };
  refresh();
  for (const state of heads) state.render();
  return nodes;
}

function endingsTable({ settings, controls, apply }: PageContext): HTMLElement {
  const list = el("div", { class: "table" });
  const problem = note();
  const phrase = controls.draftText("", () => undefined, { label: "New ending phrase", placeholder: "New phrase" });
  let chosen: Ending = "paste";
  const action = controls.draftSelect(ENDINGS, chosen, (value) => {
    chosen = value;
  }, "New ending action");

  /** Applies a change to the list and shows it; says why not in the table's note. */
  function change(edit: (endings: Record<string, Ending>) => void): Promise<void> {
    say(problem, "");
    return apply((next) => {
      edit(next.endings);
    }).then(render, (error: unknown) => {
      say(problem, errorText(error));
    });
  }

  let removes: [string, HTMLButtonElement][] = [];

  function render(): void {
    const removed = removes.findIndex(([words, node]) => node === document.activeElement && !Object.hasOwn(settings.endings, words));
    removes = [];
    list.replaceChildren(
      ...Object.entries(settings.endings).map(([words, ending]) => {
        const picker = controls.select(ENDINGS, ending, (value) =>
          apply((next) => {
            next.endings[words] = value;
          }), `Action for “${words}”`);
        const remove = button("Remove", () => {
          void change((endings) => {
            Reflect.deleteProperty(endings, words);
          });
        }, "destructive remove-compact");
        const label = `Remove “${words}”`;
        remove.setAttribute("aria-label", label);
        remove.title = label;
        removes.push([words, remove]);
        return el("div", { class: "trow ending" }, el("span", { class: "phrase" }, `“${words}”`),
          el("div", { class: "ending-actions" }, picker.node, remove));
      }),
    );
    if (removed !== -1) focusAfterRemoval(removes.map(([, node]) => node), removed, phrase.field);
  }
  render();
  const add = button("Add", () => {
    const input = phrase.field as HTMLInputElement;
    const words = normalize(input.value);
    if (words === "") {
      say(problem, "Type the phrase to add first.");
      return;
    }
    if (Object.hasOwn(settings.endings, words)) {
      say(problem, `“${words}” is already in the list.`);
      return;
    }
    const action = chosen;
    void change((endings) => {
      endings[words] = action;
    }).then(() => {
      if (!Object.hasOwn(settings.endings, words)) return;
      input.value = "";
      input.focus();
    });
  });
  return el("div", { class: "stack wide" }, list, el("div", { class: "trow add phrase-add" }, phrase.node, action.node, add), problem);
}

/** The word list as chips with a remove button each, and one box whose Add (or Enter) adds its word. */
function wordListTable({ settings, controls, apply }: PageContext): { node: HTMLElement; enable: (on: boolean) => void; render: () => void } {
  const chips = el("div", { class: "chips" });
  const problem = note();
  const entry = controls.draftText("", () => undefined, { label: "New word", placeholder: "Add a name or term" });
  const input = entry.field as HTMLInputElement;
  let enabled = true;
  let removes: HTMLButtonElement[] = [];

  function change(edit: (words: string[]) => string[]): Promise<boolean> {
    say(problem, "");
    return apply((next) => {
      const words = edit(next.stt.phrases ?? []);
      if (words.length > 0) next.stt.phrases = words;
      else delete next.stt.phrases;
    }).then(
      () => {
        render();
        return true;
      },
      (error: unknown) => {
        say(problem, errorText(error));
        return false;
      },
    );
  }

  function render(): void {
    const focused = removes.findIndex((node) => node === document.activeElement);
    const words = settings.stt.phrases ?? [];
    removes = [];
    chips.replaceChildren(
      ...words.map((word) => {
        const remove = button("×", () => {
          void change((kept) => kept.filter((known) => known !== word));
        }, "destructive");
        remove.setAttribute("aria-label", `Remove ${word}`);
        remove.disabled = !enabled;
        removes.push(remove);
        return el("span", { class: "badge chip" }, el("span", {}, word), remove);
      }),
    );
    if (focused !== -1) focusAfterRemoval(removes, focused, input);
  }

  function addWord(): void {
    const word = input.value.trim();
    const words = settings.stt.phrases ?? [];
    if (word === "") {
      say(problem, "Type the word to add first.");
      return;
    }
    if (words.includes(word)) {
      say(problem, `${word} is already in the list.`);
      return;
    }
    void change((kept) => [...kept, word]).then((applied) => {
      if (!applied) return;
      input.value = "";
      input.focus();
    });
  }

  const add = button("Add", addWord);
  add.setAttribute("aria-label", "Add the word");
  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      addWord();
    }
  });
  render();
  return {
    node: el("div", { class: "stack wide" }, chips, el("div", { class: "trow add word-add" }, entry.node, add), problem),
    enable: (on) => {
      enabled = on;
      input.disabled = !on;
      add.disabled = !on;
      // Not a render: status changes come here, and focusing a rebuilt chip scrolls Settings back to it.
      for (const remove of removes) remove.disabled = !on;
    },
    render,
  };
}

/** Edits the corrections applied after recognition. */
function replacementsTable({ settings, apply, appStylesUnavailable }: PageContext): HTMLElement {
  const list = el("div", { class: "table" });
  const problem = note();
  const heard = el("input", { type: "text", "aria-label": "Heard phrase", placeholder: "Heard", spellcheck: "false", autocomplete: "off" });
  const written = el("input", { type: "text", "aria-label": "Written replacement", placeholder: "Written", spellcheck: "false", autocomplete: "off" });
  const app = el("select", { "aria-label": "App for this replacement" });
  // The apps table can change the configured apps after this page was built; refill the choice
  // from the current settings each time the select is opened, keeping the current choice.
  const fillApps = (): void => {
    const current = app.value;
    app.replaceChildren(
      el("option", { value: "" }, "Everywhere"),
      ...Object.keys(settings.apps).map((name) => el("option", { value: name }, name)),
    );
    if (current in settings.apps) app.value = current;
  };
  app.addEventListener("focus", fillApps);
  fillApps();
  if (appStylesUnavailable !== null) app.disabled = true;
  const add = el("button", { type: "submit" }, "Add");
  const form = el("form", { class: "trow add replacement" }, heard, el("span", { "aria-hidden": "true" }, "→"), written, app, add);

  async function change(edit: (rules: PhraseReplacement[]) => PhraseReplacement[]): Promise<boolean> {
    try {
      await apply((next) => {
        const rules = edit(next.stt.replacements ?? []);
        if (rules.length > 0) next.stt.replacements = rules;
        else delete next.stt.replacements;
      });
    } catch (error) {
      say(problem, errorText(error));
      return false;
    }
    say(problem, "");
    return true;
  }

  function render(): void {
    list.replaceChildren(...(settings.stt.replacements ?? []).map((rule, index) => {
      const remove = button("×", () => {
        busy(remove, true);
        void change((rules) => rules.filter((known) => known.heard !== rule.heard || known.app !== rule.app)).then((applied) => {
          if (!applied) {
            busy(remove, false);
            return;
          }
          const focused = document.activeElement === remove;
          render();
          if (focused) focusAfterRemoval(Array.from(list.querySelectorAll("button")), index, heard);
        });
      }, "destructive");
      remove.setAttribute("aria-label", `Remove replacement for ${rule.heard}`);
      return el("div", { class: "trow replacement" },
        el("span", { class: "phrase" }, rule.heard),
        el("span", { "aria-hidden": "true" }, "→"),
        el("span", { class: "phrase" }, rule.written),
        el("span", { class: "supporting" }, rule.app ?? "Everywhere"),
        remove,
      );
    }));
  }

  form.addEventListener("submit", (event) => {
    event.preventDefault();
    if (add.getAttribute("aria-disabled") === "true") return;
    const rule: PhraseReplacement = { heard: heard.value, written: written.value };
    if (app.value !== "") rule.app = app.value;
    busy(add, true);
    void change((rules) => [...rules, rule]).then((applied) => {
      busy(add, false);
      if (!applied) return;
      render();
      if (heard.value === rule.heard && written.value === rule.written) {
        heard.value = written.value = "";
        app.value = "";
      }
      if (document.activeElement === add) heard.focus();
    });
  });
  render();
  const unavailableNote = appStylesUnavailable !== null
    ? unavailable({ kind: "unavailable", reason: appStylesUnavailable, line: null })
    : null;
  return el("div", { class: "stack wide" }, ...(unavailableNote ? [unavailableNote] : []), list, form, problem);
}

const IDLE_MINUTES = [5, 15, 30, 60] as const;

/** When idle models give their memory back, and that the speech model has. */
function memory({ settings, controls, backend, apply }: PageContext): HTMLElement {
  const choice = controls.select(
    [["off", "Off"], ...IDLE_MINUTES.map((minutes) => [String(minutes), `${String(minutes)} minutes`] as const)],
    String(settings.stt.unload_after_minutes ?? "off"),
    (value) => apply((next) => {
      const minutes = IDLE_MINUTES.find((known) => String(known) === value);
      if (minutes === undefined) delete next.stt.unload_after_minutes;
      else next.stt.unload_after_minutes = minutes;
    }),
  );
  const state = el("small", { class: "supporting", role: "status" });
  const show = (unloaded: string | null): void => {
    state.textContent = unloaded === null ? "" : `Speech model: ${unloaded}`;
  };
  backend.onUnloaded(show);
  backend.getUnloaded().then(show, () => undefined);
  return row("Free memory when idle", "Unloads the speech and writing models.", {
    node: el("span", { class: "stack" }, choice.node, state),
    field: choice.field,
  });
}

/** The switch and the pending names, both driven by what learning holds in memory. */
function learning({ settings, controls, backend, apply, reloadWordList }: PageContext): { switchRow: HTMLElement; suggestions: HTMLElement } {
  const limitNode = el("span", { class: "stack wide" });
  const toggle = controls.toggle(settings.stt.learn_from_corrections, (wanted) => apply((next) => {
    next.stt.learn_from_corrections = wanted;
  }));
  const switchRow = row("Learn from my corrections", [
    "Keeps your fixes to a paste and suggests names.",
    "Reads the field you pasted into, for 5 minutes.",
  ], {
    node: el("span", { class: "stack" }, toggle.node, limitNode),
    field: toggle.field,
  });

  const label = el("small", { class: "suggested" }, "Suggested");
  const list = el("div", { class: "stack wide suggestions" });
  const problem = note();
  function render(next: Learning): void {
    label.hidden = next.suggestions.length === 0;
    limitNode.replaceChildren(...(next.limit === null ? [] : [unavailable({ kind: "unavailable", reason: next.limit, line: null })]));
    const active = document.activeElement;
    const verb = active instanceof HTMLElement && list.contains(active) ? active.getAttribute("aria-label")?.split(" ")[0] : undefined;
    const same = (): HTMLButtonElement[] => verb === undefined
      ? []
      : Array.from(list.querySelectorAll<HTMLButtonElement>(`button[aria-label^="${verb} "]`));
    const position = same().findIndex((node) => node === active);
    list.replaceChildren(
      label,
      ...next.suggestions.map(({ word, heard }) => {
        const add = button("Add", () => {
          say(problem, "");
          backend.acceptSuggestion(word).then(reloadWordList, (error: unknown) => {
            say(problem, errorText(error));
          });
        });
        add.setAttribute("aria-label", `Add ${word}`);
        const dismiss = button("Dismiss", () => {
          say(problem, "");
          backend.dismissSuggestion(word).catch((error: unknown) => {
            say(problem, errorText(error));
          });
        }, "quiet");
        dismiss.setAttribute("aria-label", `Dismiss ${word}`);
        return el("div", { class: "suggestion", "data-word": word },
          el("div", { class: "trow" }, el("span", { class: "badge" }, word), add, dismiss),
          el("small", { class: "supporting" }, `(you corrected “${heard}”)`));
      }),
      problem,
    );
    if (position >= 0) {
      const fallback = list.parentElement?.querySelector<HTMLElement>('input[aria-label="New word"]') ?? list;
      focusAfterRemoval(same(), position, fallback);
    }
  }
  backend.getLearning().then(render, () => undefined);
  backend.onLearningChanged(render);
  return { switchRow, suggestions: list };
}

/** The GNOME-only switch that makes Thalvi press Ctrl+V itself; no row where it is not offered. */
function pasteKeysRow({ settings, controls, apply, backend, live, pasteKeys }: PageContext): HTMLElement[] {
  if (pasteKeys.kind !== "offered") return [];
  const problem = note();
  say(problem, pasteKeys.problem ?? "");
  // A refusal happens during a dictation, after the page was built.
  const before = live.refresh;
  live.refresh = () => {
    before();
    void backend.getPasteKeysSwitch().then(
      (state) => { say(problem, state.kind === "offered" ? state.problem ?? "" : ""); },
      (error: unknown) => { say(problem, errorText(error)); },
    );
  };
  const toggle = controls.toggle(settings.gnome_paste, (wanted) => apply((next) => {
    next.gnome_paste = wanted;
  }));
  return [
    row("Paste into the focused window (at your own risk)", [
      "GNOME doesn't tell Thalvi which window is focused.",
      "Text goes to whatever has focus when the pause ends, and multi-line text can run in a terminal.",
      "Off: dictation stays on the clipboard.",
    ], {
      node: el("span", { class: "stack" }, toggle.node, problem),
      field: toggle.field,
    }),
  ];
}

/** The voice activation switch: off, Thalvi keeps listening but only keybinds start a capture. */
function wakeSwitch({ settings, controls, backend, apply }: PageContext): HTMLElement[] {
  const state = el("div", { class: "state", role: "status" });
  let paused = false;
  const show = (): void => {
    state.textContent = paused
      ? "Paused: neither keybinds nor wake words start a capture."
      : settings.wake.enabled
        ? "Wake words and keybinds can start dictation."
        : "Only keybinds can start dictation.";
  };
  const toggle = controls.toggle(settings.wake.enabled, (wanted) =>
    apply((next) => {
      next.wake.enabled = wanted;
    }).then(show));
  const follow = (status: Status): void => {
    paused = status.state === "paused";
    show();
  };
  backend.onStatus(follow);
  backend.getStatus().then(follow, () => undefined);
  show();
  return [
    row("Start dictation by voice", null,
      { node: toggle.node, field: toggle.field }, state),
  ];
}

/** The key a `keydown` names as the settings file does, such as `Alt+KeyZ`; null for a modifier alone, except AltGr. */
function recordedKey(event: KeyboardEvent): string | null {
  // Windows reports AltGr as a left Ctrl it adds, then the right Alt with both flags set; neither is the user's.
  const altGr = event.code === "AltRight";
  if (!altGr && /^(?:Control|Shift|Alt|Meta)(?:Left|Right)$/.test(event.code)) return null;
  const modifiers = [!altGr && event.ctrlKey && "Ctrl", event.shiftKey && "Shift", !altGr && event.altKey && "Alt", event.metaKey && "Win"].filter((name) => name !== false);
  return [...modifiers, event.code].join("+");
}

/** Text with every key written as the keyboard shows it, not as the settings file names it: `Alt+KeyZ` is "Alt+Z" and `AltRight` is "AltGr". */
function keyLabel(text: string): string {
  return text.replace(/(?:Key|Digit)(?=[A-Z0-9](?![A-Za-z0-9]))/g, "").replaceAll("AltRight", "AltGr");
}

/** Why `recorded` was refused, in the words of the rows; a name that is no key at all can't be used, however it is spelled. */
function keyNotice(reason: string, recorded: string): string {
  if (reason.startsWith(`The key "${recorded}" is not a key name`)) {
    return `${keyLabel(recorded)} can't be used as a key. Use a letter, a digit, Space or F1 to F12, alone or with Ctrl, Shift, Alt or Win.`;
  }
  return keyLabel(reason);
}

/** Records the next key combination pressed on `window`; Escape or `cancel` ends it without one. */
function recordKey(
  start: HTMLButtonElement,
  prompt: HTMLElement,
  others: readonly HTMLElement[],
  picked: (name: string) => void,
  cancelled: () => void,
): void {
  const stop = (): void => {
    window.removeEventListener("keydown", record, true);
    start.removeEventListener("blur", cancel);
    busy(start, false);
  };
  const cancel = (): void => {
    stop();
    cancelled();
  };
  const record = (event: KeyboardEvent): void => {
    event.preventDefault();
    event.stopPropagation();
    const name = recordedKey(event);
    if (event.code === "Escape") cancel();
    else if (name !== null) {
      stop();
      picked(name);
    }
  };
  for (const notice of others) say(notice, "");
  say(prompt, "Press the new key. Escape cancels.");
  busy(start, true);
  start.focus();
  window.addEventListener("keydown", record, true);
  start.addEventListener("blur", cancel);
}

const KEY_ACTION_LABELS: Readonly<Record<KeyBind["action"], string>> = { dictate: "Dictate", write: "Write", audio: "Record audio", paste_last: "Paste last dictation" };
const KEY_MODE_LABELS: Readonly<Record<KeyMode, string>> = { hold: "Hold", toggle: "Toggle", start: "Start", stop: "Stop" };
const KEY_ACTIONS = (["dictate", "write", "audio", "paste_last"] as const).map((action) => [action, KEY_ACTION_LABELS[action]] as const);
const KEY_MODES = (["hold", "toggle", "start", "stop"] as const).map((mode) => [mode, KEY_MODE_LABELS[mode]] as const);
/** The actions that fix their row's mode, with the hint each shows. */
const FIXED_HINTS = {
  audio: "Hold to record. Let go to paste the WAV.",
  paste_last: "Tap to paste the last one. Hold to pick.",
} as const;
type FixedAction = keyof typeof FIXED_HINTS;
const fixedMode = (action: KeyBind["action"]): action is FixedAction => action in FIXED_HINTS;
const MODE_HINTS: Readonly<Record<Exclude<KeyBind["action"], FixedAction>, Readonly<Record<KeyMode, string>>>> = {
  dictate: {
    hold: "Hold it, speak, let go to paste.",
    toggle: "Press to start, press again to stop and paste.",
    start: "Press to start dictating.",
    stop: "Press to stop and paste.",
  },
  write: {
    hold: "Hold to speak. Release to write and paste.",
    toggle: "Press to speak, again to write and paste.",
    start: "Press to start a writing instruction.",
    stop: "Press to write and paste.",
  },
};

/** One keybind: a summary of its key, mode and action, and an inline editor for them and its removal, with the errors this row's changes were refused with. */
function keybindRow(
  index: number,
  bind: KeyBind,
  { settings, controls, apply }: PageContext,
  grant: () => KeyGrant | null,
  rebuilt: () => void,
): { node: HTMLElement; refresh: () => void } {
  const label = `Key ${String(index + 1)}`;
  const shown = el("kbd", { class: "key", "aria-live": "polite" });
  const meaning = el("span", { class: "keys-meaning" });
  const hint = el("small", {});
  const applied = el("small", { class: "applied keybind-applied", role: "status" });
  const problem = note();
  problem.classList.add("keybind-note");
  const describe = (saved: KeyBind): void => {
    const key = keyShown(saved.key, grant(), index);
    shown.textContent = key.label;
    const fixed = fixedMode(saved.action);
    const how = fixed ? "" : ` · ${KEY_MODE_LABELS[saved.mode]}`;
    meaning.textContent = `${how} · ${KEY_ACTION_LABELS[saved.action]}${key.note}`;
    hint.textContent = fixedMode(saved.action) ? FIXED_HINTS[saved.action] : MODE_HINTS[saved.action][saved.mode];
    mode.field.value = saved.mode;
    mode.field.disabled = fixed;
  };
  const clear = (): void => {
    say(applied, "");
    say(problem, "");
  };
  const change = (edit: (row: KeyBind) => KeyBind, explain?: (reason: string) => string): Promise<void> => {
    clear();
    return apply((next) => {
      const row = next.keys[index];
      if (row === undefined) return;
      next.keys[index] = edit(row);
    }, explain === undefined ? {} : { explain }).then(() => {
      say(applied, APPLIED_TEXT);
      describe(settings.keys[index] ?? bind);
    });
  };
  const failed = (error: unknown): void => {
    say(problem, errorText(error));
    const saved = settings.keys[index] ?? bind;
    action.field.value = saved.action;
    describe(saved);
  };
  const action = controls.draftSelect(KEY_ACTIONS, bind.action, (value) => {
    mode.field.disabled = fixedMode(value);
    void change((row): KeyBind => {
      switch (value) {
        case "audio":
          return { key: row.key, action: value, mode: "hold" };
        case "paste_last":
          return { key: row.key, action: value, mode: "start" };
        case "dictate":
        case "write":
          return { key: row.key, action: value, mode: fixedMode(row.action) ? "hold" : row.mode };
      }
    }).catch(failed);
  }, "Action");
  const mode = controls.draftSelect(KEY_MODES, bind.mode, (value) => {
    void change((row) => row.action === "audio" || row.action === "paste_last" ? row : { ...row, mode: value }).catch(failed);
  }, "Mode");
  describe(bind);
  const pick = button("Change…", () => {
    recordKey(
      pick,
      shown,
      [problem, applied],
      (name) => {
        void change((row) => ({ ...row, key: name }), (reason) => keyNotice(reason, name)).catch(failed);
      },
      () => {
        describe(settings.keys[index] ?? bind);
      },
    );
  });
  const remove = button("Remove", () => {
    clear();
    apply((next) => {
      next.keys.splice(index, 1);
    }).then(rebuilt, (error: unknown) => {
      say(problem, errorText(error));
    });
  }, "destructive");
  const editorId = `keys-editor-${String(index + 1)}`;
  const editor = el("div", { class: "trow keys-editor", id: editorId, role: "group", "aria-label": `Edit ${label}`, hidden: true },
    el("span", { class: "keys-group" }, action.node, mode.node),
    el("span", { class: "keys-group keys-actions" }, ...(grant() === null ? [pick] : []), remove),
  );
  const toggle = button("Edit", () => {
    const opening = editor.hidden;
    editor.hidden = !opening;
    toggle.setAttribute("aria-expanded", String(opening));
    if (opening) action.field.focus();
  }, "quiet");
  toggle.setAttribute("aria-label", `Edit ${label}`);
  toggle.setAttribute("aria-controls", editorId);
  toggle.setAttribute("aria-expanded", "false");
  editor.addEventListener("keydown", (event) => {
    if (event.key !== "Escape" || event.defaultPrevented) return;
    event.preventDefault();
    editor.hidden = true;
    toggle.setAttribute("aria-expanded", "false");
    toggle.focus();
  });
  const node = el(
    "div",
    { class: "row", "data-label": label.toLowerCase() },
    el("div", { class: "what" }, el("span", {}, label), hint),
    el("div", { class: "ctl" }, el("span", { class: "stack" },
      el("span", { class: "trow keys-summary" }, el("span", { class: "keys-bind" }, shown, meaning), toggle),
      editor,
      applied,
      problem,
    )),
  );
  return { node, refresh: () => { describe(settings.keys[index] ?? bind); } };
}

/** A row's key: the one saved, or on a desktop that hands out keys what it granted, as that desktop writes it. */
function keyShown(saved: string, grant: KeyGrant | null, index: number): { label: string; note: string } {
  if (grant === null) return { label: keyLabel(saved), note: "" };
  if (grant.kind !== "granted") return { label: keyLabel(saved), note: " · not set up" };
  const trigger = grant.triggers[index] ?? null;
  if (trigger === null) return { label: "No key", note: " · set one in GNOME" };
  // GNOME writes "Press <Control><Alt>d" in the user's language; only the English word is known here.
  const label = trigger
    .replace(/^Press /, "")
    .replace("<Control>", "Ctrl+")
    .replace(/<(\w+)>/g, "$1+")
    .replace(/\+\w$/, (letter) => letter.toUpperCase());
  return { label, note: " · set in GNOME" };
}

/** Setting up and changing the keys where GNOME hands them out, and why it gave none. */
function gnomeKeys(backend: Backend): { node: HTMLElement; show: (grant: KeyGrant) => void } {
  const failure = banner("warning");
  const where = banner("info");
  const problem = note();
  const clear = (): void => {
    say(where, "");
    say(problem, "");
  };
  const setUp = button("Set up keys in GNOME…", () => {
    clear();
    backend.setUpKeys().catch((error: unknown) => {
      say(problem, errorText(error));
    });
  });
  const change = button("Change in GNOME…", () => {
    clear();
    backend.changeKeys().then((opened) => {
      if (!opened) say(where, "Change them in GNOME’s own Settings: Apps → Thalvi → Global Shortcuts.");
    }, (error: unknown) => {
      say(problem, errorText(error));
    });
  });
  const hint = el("small", {});
  const node = row("Keys in GNOME", null, el("span", { class: "stack" }, setUp, change, where, problem), el("div", {}, hint, failure));
  return {
    node,
    show: (grant) => {
      clear();
      say(failure, grant.kind === "failed" ? grant.reason : "");
      const hadFocus = document.activeElement === setUp || document.activeElement === change;
      setUp.hidden = grant.kind === "granted";
      change.hidden = !setUp.hidden;
      if (hadFocus) (setUp.hidden ? change : setUp).focus();
      hint.textContent = GNOME_KEY_HINTS[grant.kind];
    },
  };
}

const GNOME_KEY_HINTS: Readonly<Record<KeyGrant["kind"], string>> = {
  not_set_up: "GNOME asks you once which keys to use. This also adds Thalvi to the app menu.",
  asking: "Choose Add in GNOME’s dialog.",
  granted: "GNOME holds these keys for Thalvi.",
  failed: "The keys do nothing until you set them up.",
};

/** The list of keybinds: each row's action, mode and key, adding a row, and the desktop's defaults. */
function keybinds(context: PageContext): { rows: HTMLElement[]; add: HTMLElement[] } {
  const { settings, apply, keyDefaults, live, backend } = context;
  let grant = context.keyGrant;
  let shownRows: ReturnType<typeof keybindRow>[] = [];
  const list = el("div", { class: "keys" });
  const applied = el("small", { class: "applied keybind-applied", role: "status" });
  const problem = note();
  problem.classList.add("keybind-note");
  const render = (focus: number | null = null): void => {
    shownRows = settings.keys.map((bind, index) => keybindRow(index, bind, context, () => grant, () => {
      render(settings.keys.length === 0 ? null : Math.min(index, settings.keys.length - 1));
      if (settings.keys.length === 0) add.focus();
    }));
    const rows = shownRows.map((shown) => shown.node);
    if (rows.length === 0) {
      rows.push(row("Keys", "No keys yet. Add one to get started.", el("span", {})));
    }
    list.replaceChildren(...rows);
    if (focus !== null) {
      list.querySelector<HTMLElement>(`[data-label="key ${String(focus + 1)}"] .keys-summary > button`)?.focus();
    }
  };
  const add = button("+ Add keybind", () => {
    for (const notice of [problem, applied]) say(notice, "");
    recordKey(
      add,
      applied,
      [problem],
      (name) => {
        say(applied, "");
        apply((next) => {
          next.keys.push({ action: "dictate", mode: "hold", key: name });
        }, { explain: (reason) => keyNotice(reason, name) }).then(
          () => {
            render();
          },
          (error: unknown) => {
            say(problem, errorText(error));
          },
        );
      },
      () => {
        say(applied, "");
      },
    );
  });
  const restore = button("Restore defaults", () => {
    for (const notice of [problem, applied]) say(notice, "");
    apply((next) => {
      next.keys = keyDefaults.keys.map((bind) => ({ ...bind }));
    }).then(
      () => {
        render(0);
      },
      (error: unknown) => {
        say(problem, errorText(error));
      },
    );
  }, "destructive");
  render();
  const gnome = grant === null ? null : gnomeKeys(backend);
  if (grant !== null) gnome?.show(grant);
  live.keyGrant = (next) => {
    grant = next;
    for (const shown of shownRows) shown.refresh();
    gnome?.show(next);
  };
  return {
    rows: gnome === null ? [list] : [list, gnome.node],
    add: [row("Add a keybind", "Edit a key to dictate, write or record audio.", el("span", { class: "stack" }, add, restore, applied, problem))],
  };
}

/** The Desktop control switch and its one key: a press starts a request, the next ends it. */
function desktopControl({ settings, controls, apply, keyGrant }: PageContext): HTMLElement[] {
  const toggle = controls.toggle(settings.desktop_control, (wanted) => apply((next) => {
    next.desktop_control = wanted;
  }));
  if (keyGrant !== null) {
    return [row("Desktop control", [
      "There’s no global Control key on this desktop.",
      "Use thalvi-desktop control-toggle to start and end a request.",
      "Choose Cancel on the overlay to stop it.",
    ], toggle)];
  }
  const shown = el("kbd", { class: "key", "aria-live": "polite" }, keyLabel(settings.control_key));
  const applied = el("small", { class: "applied keybind-applied", role: "status" });
  const problem = note();
  problem.classList.add("keybind-note");
  const describe = (): void => {
    shown.textContent = keyLabel(settings.control_key);
  };
  const change = button("Change…", () => {
    for (const notice of [applied, problem]) say(notice, "");
    recordKey(
      change,
      shown,
      [problem, applied],
      (name) => {
        void apply((next) => {
          next.control_key = name;
        }, { explain: (reason) => keyNotice(reason, name) }).then(() => {
          say(applied, APPLIED_TEXT);
          describe();
        }, (error: unknown) => {
          say(problem, errorText(error));
          describe();
        });
      },
      describe,
    );
  });
  describe();
  return [
    row("Desktop control", [
      "Press the Control key, say what to play.",
      "Press it again to send the request.",
      "The words are never pasted or copied.",
      "Off: the key does nothing.",
    ], { node: el("span", { class: "stack" }, toggle.node), field: toggle.field }),
    row("Control key", [
      "One key: press to start, again to end.",
      "While a request runs, a press stops it.",
    ],
      { node: el("span", { class: "stack" }, el("span", { class: "trow keys-summary" }, shown, change), applied, problem), field: change }),
  ];
}

/** Where the Record audio key pastes: a switch for every app and a list of apps that only get a copy. */
function audioPaste({ keyGrant, settings, controls, apply, backend }: PageContext): HTMLElement[] {
  if (keyGrant !== null) return [];
  const problem = note();
  const setAudio = (change: (audio: Settings["audio"]) => Settings["audio"]): Promise<void> => {
    say(problem, "");
    return apply((next) => { next.audio = change(next.audio); }).then(render, (error: unknown) => {
      say(problem, errorText(error));
    });
  };
  const toggle = controls.toggle(settings.audio.paste, (wanted) => apply((next) => {
    next.audio = { ...next.audio, paste: wanted };
  }));
  const warning = banner("warning", "Some apps, T3 among them, upload a pasted file right away, before you press Send, sometimes to another computer. Apps and clipboard history may keep copies.");
  const pasteRow = row("Paste recordings", [
    "Pastes the WAV into the app you were in.",
    "Terminals and listed apps get a copy only.",
  ], toggle, warning);

  const list = el("div", { class: "stack wide" });
  const removeButtons = (): HTMLButtonElement[] => Array.from(list.querySelectorAll<HTMLButtonElement>("button"));
  function render(): void {
    const focused = removeButtons().findIndex((node) => node === document.activeElement);
    list.replaceChildren(...settings.audio.skip.map((app) => {
      const remove = button("Remove", () => {
        void setAudio((audio) => ({ ...audio, skip: audio.skip.filter((other) => other !== app) }));
      }, "destructive");
      remove.setAttribute("aria-label", `Remove “${app}”`);
      return el("div", { class: "trow server" }, el("span", { class: "phrase" }, app), remove);
    }));
    if (focused !== -1) focusAfterRemoval(removeButtons(), focused, byName);
  }
  const name = controls.draftText("", () => undefined, { label: "App that gets no paste", placeholder: "Slack.exe or firefox" });
  const nameInput = name.field as HTMLInputElement;
  const add = (app: string): void => {
    if (app === "") {
      say(problem, "Type the app name to add first.");
      return;
    }
    if (settings.audio.skip.some((other) => other.toLowerCase() === app.toLowerCase())) {
      say(problem, `${app} is already on the list.`);
      return;
    }
    void setAudio((audio) => ({ ...audio, skip: [...audio.skip, app] })).then(() => {
      nameInput.value = "";
      const hadFocus = addRow.contains(document.activeElement);
      addRow.hidden = true;
      if (hadFocus) byName.focus();
    });
  };
  const addRow = el("div", { class: "trow kind-add", hidden: true }, miniField("App", name), button("Add", () => { add(nameInput.value.trim()); }));
  const byName = button("Add by name", () => {
    say(problem, "");
    nameInput.value = "";
    addRow.hidden = false;
    nameInput.focus();
  }, "quiet");
  const current = button("Add the app you're in now", () => {
    say(problem, "");
    void backend.getCurrentApp().then((app) => {
      if (app === null) {
        say(problem, "Thalvi doesn't know which app you were in yet. Choose Add by name, or switch to the app and try again.");
        return;
      }
      add(app.app);
    }, (error: unknown) => {
      say(problem, errorText(error));
    });
  }, "quiet");
  render();
  return [
    pasteRow,
    row("Don't paste in", "These apps get the recording as a copy only.", el("div", { class: "stack wide" }, list, el("div", { class: "trow kind-add" }, current, byName), addRow, problem)),
  ];
}

function commands(context: PageContext): {
  endings: HTMLElement[];
  quiet: HTMLElement;
  appNames: HTMLDataListElement;
  apps: HTMLElement;
  scripts: HTMLElement;
} {
  const { settings, controls, apply, live } = context;
  const pause = (key: "paste" | "submit" | "task", label: string, hint: string): HTMLElement =>
    row(
      label,
      hint,
      controls.number(settings.ending_pause[key], { min: 0, max: 5, step: 0.1, unit: "s" }, (value) =>
        apply((next) => {
          next.ending_pause[key] = value;
        }),
      ),
    );
  const timings = [
    pause("paste", "Quiet before paste", "Pause before paste, not send, 0 to 5 s."),
    pause("submit", "Quiet before paste and Enter", "Pause to cancel before paste and send, 0 to 5 s."),
    pause("task", "Quiet before running a task", "Time to keep talking or cancel, 0 to 5 s."),
  ];
  const pauses = settings.ending_pause;
  const parakeetHint = el("p", { class: "note ok" }, "Parakeet may not hear an English ending after speech in another language. Add endings in the language you dictate, like “text einfügen”.");
  const endingsRow = row("Ending phrases", "Say one to finish. Every action needs one.", endingsTable(context), parakeetHint);
  const showEndingHint = (): void => {
    const active = settings.stt.entries.find((entry) => entry.active);
    parakeetHint.hidden = active?.kind !== "on_device" || active.model !== "parakeet_tdt_v3";
  };
  showEndingHint();
  const beforeRefresh = live.refresh;
  live.refresh = () => {
    beforeRefresh();
    showEndingHint();
  };
  const quiet = details(
    "commands/quiet/timings",
    `Delays before paste, send or task${changedSummary([["paste", pauses.paste, 0.7], ["paste and Enter", pauses.submit, 2.5], ["task", pauses.task, 2.5]])}`,
    timings,
  );
  const taskRows = tasks(context);
  return {
    endings: [endingsRow],
    quiet,
    ...taskRows,
  };
}

function formatSize(bytes: number): string {
  if (bytes >= 1e9) return `${(bytes / 1e9).toFixed(1)} GB`;
  if (bytes >= 1e6) return `${String(Math.round(bytes / 1e6))} MB`;
  return `${String(Math.round(bytes / 1e3))} kB`;
}

/** The model drop-down's entry for a folder the user points to. */
const OWN_FOLDER = "__folder";

/** How each recognizer kind is named and explained in its setup form. */
interface Kind {
  /** Its name in the Add form's Kind drop-down. */
  title: string;
  about: string;
  /** The default name of a new entry. */
  name: string;
}

const KINDS: Record<SpeechEntry["kind"], Kind> = {
  realtime: {
    title: "Streaming server",
    about: "Words appear while you speak. Connect Thalvi's own recognizer, which runs on a computer with an NVIDIA GPU, or another server with the same WebSocket protocol for realtime transcription.",
    name: "Realtime transcription (WebSocket)",
  },
  open_ai: {
    title: "After-you-stop server",
    about: "Sends each capture once you stop to an OpenAI-compatible endpoint.",
    name: "OpenAI transcriptions",
  },
  on_device: {
    title: "On this computer",
    about: "Runs a downloaded speech model on this computer, so your audio stays here. Choose its model on its row.",
    name: "On this computer",
  },
};
const SERVER_KINDS = ["realtime", "open_ai"] as const;
const ARRIVES: Record<Exclude<LiveEntry["kind"], "on_device">, string> = { realtime: "text arrives as you speak", open_ai: "text arrives after you stop" };

function hasKey(entry: SpeechEntry): boolean {
  if (entry.kind !== "realtime" && entry.kind !== "open_ai") return false;
  return entry.api_key === undefined ? entry.has_key === true : entry.api_key !== "";
}

/** A server row's detail: where it is, its model, when text arrives, and whether a key is saved. */
function serverWhere(entry: RealtimeEntry | OpenAiEntry): string {
  const parts = [new URL(entry.address).host, entry.model, entry.kind === "open_ai" ? "after you stop" : "", hasKey(entry) ? "key saved" : ""];
  return parts.filter((part) => part !== "").join(" · ");
}

/** Hosts that look like this computer, a private network or a tailnet, as `URL.hostname` writes them; the route is not known. */
const PRIVATE_HOST = new RegExp([
  String.raw`^[^.:]+\.?$`,
  String.raw`\.(?:localhost|local|lan|home|internal|home\.arpa|ts\.net)\.?$`,
  String.raw`^(?:0|10|127)(?:\.\d+){3}$`,
  String.raw`^(?:192\.168|169\.254|172\.(?:1[6-9]|2\d|3[01])|100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7]))(?:\.\d+){2}$`,
  String.raw`^\[(?:::1\]|f[cd][0-9a-f]{2}:|fe[89ab][0-9a-f]:)`,
].join("|"));

/** What is wrong with a server address, also a half-typed one, that sends over the internet without encryption; empty when nothing is. */
function unencrypted(address: string): string {
  if (!URL.canParse(address.trim())) return "";
  const url = new URL(address.trim());
  if (!["http:", "ws:"].includes(url.protocol) || PRIVATE_HOST.test(url.hostname)) return "";
  const secure = url.protocol === "ws:" ? "wss://" : "https://";
  return `This connection is not encrypted: others on the way can read what Thalvi sends, including any API key. Use ${secure} instead, unless a VPN protects the connection.`;
}

/** Shows what is wrong with `address` while it is typed; an unchanged warning is not announced again. */
function warnUnencrypted(target: HTMLElement, address: string): void {
  const warning = unencrypted(address);
  if (target.textContent !== warning) say(target, warning);
}

/** A catalog model as the model drop-down lists it: what it is, its size, and `state`. */
function modelLabel(info: SpeechModelInfo, state: string): string {
  const languages = info.languages.length === 1 ? info.languages.join("") : `${String(info.languages.length)} languages`;
  const slow = info.fit === "likely_too_slow" ? "likely too slow here" : "";
  return [info.title, languages, formatSize(info.size), state, slow].filter((part) => part !== "").join(" · ");
}

/** The line under the on-device row: whether the model in use will likely keep up here. */
function fitLine(info: SpeechModelInfo): string {
  return `${info.fit === "likely_too_slow" ? "Likely too slow" : "Keeps up"} on this ${info.on_gpu ? "GPU" : "CPU"}`;
}

/** The warning shown for a pick that will likely be too slow on this computer. */
function slowWarning(info: SpeechModelInfo): string {
  const parakeet = info.languages.some((language) => language !== "English")
    ? " Parakeet TDT v3 covers the same languages and is lighter."
    : "";
  return `${info.title} will likely be too slow on this computer's ${info.on_gpu ? "GPU" : "CPU"}.${parakeet}`;
}

/** Whether a download step is still running. */
function running(step: SpeechModelProgress | undefined): step is SpeechModelProgress & { status: "verifying" | "downloading" } {
  return step?.status === "verifying" || step?.status === "downloading";
}

function stepText(step: SpeechModelProgress & { status: "verifying" | "downloading" }): string {
  return step.status === "verifying" ? "checking files" : `downloading ${String(step.percent)}%`;
}

/** On this computer entries first, then the servers, each in saved order. */
function shownOrder(entries: readonly SpeechEntry[]): SpeechEntry[] {
  return [...entries.filter((entry) => entry.kind === "on_device"), ...entries.filter((entry) => entry.kind !== "on_device")];
}

function blankEntry(kind: SpeechEntry["kind"], name: string): LiveEntry {
  const base = { id: `e-${Math.random().toString(36).slice(2, 10)}`, name, active: false };
  switch (kind) {
    case "realtime":
      return { ...base, kind, address: "", model: "" };
    case "open_ai":
      return { ...base, kind, address: "", model: "", request: "transcriptions", language: "" };
    case "on_device":
      return { ...base, kind };
  }
}

/** Recognition, server setup and writing rows backed by the same live settings. */
interface SpeechRows {
  recognition: {
    recognizer: HTMLElement[];
    words: HTMLElement;
    replacements: HTMLElement;
    learning: HTMLElement;
  };
  speechServers: HTMLElement[];
  openings: HTMLElement;
  openingSetup: HTMLElement;
  formatting: HTMLElement[];
  chat: Record<"source" | "localRuntime" | "localModel" | "endpoint" | "setup" | "style" | "formattingSetup" | "cleanup" | "prompt" | "appStyles", HTMLElement[]>;
}

function speech(context: PageContext): SpeechRows {
  const { settings, controls, backend, apply } = context;
  const entries = (): readonly SpeechEntry[] => settings.stt.entries;
  const activeLive = (): LiveEntry | undefined => entries().find((entry) => entry.active);

  const editor = el("div", { class: "editor", hidden: true });
  let editingId: string | null = null;
  let editingLocal = false;
  let focusOnClose: () => HTMLElement | null = () => null;
  /** Keeps the open form in step with the entries, such as Remove on the entry that just became the one in use. */
  let syncEditor: () => void = () => undefined;
  /** The "Applied." of the last change, on its row until the next change. */
  let rowNote: { id: string; text: string } | null = null;
  /** Why the last change on a row failed, there until the next change; `causes` go into a copied report. */
  let rowProblem: { id: string; text: string; causes: string[] } | null = null;
  /** The model a switch is fetching for an on-device entry, until it is saved, replaced or fails. */
  let pending: PendingModel | null = null;
  /** The latest step of each speech model download. */
  const steps = new Map<string, SpeechModelProgress>();
  const nextName = el("strong");
  const nextModel = el("span");
  const nextState = el("span");
  const detail = (value: HTMLElement): HTMLElement =>
    el("span", { class: "next-detail" }, el("span", { class: "next-separator", "aria-hidden": "true" }, "· "), value);
  const nextDictation = el("p", { class: "next-dictation", role: "status", hidden: true },
    nextName, " ", detail(nextModel), " ", detail(nextState));
  const useServer = button("Use a speech server instead", openSpeechServerSetup);
  const lighterProblem = note();
  const lighterMeter = el("progress", { max: "100", value: "0", "aria-label": "Download of the lighter model", hidden: true });
  const lighterStatus = el("span", { class: "supporting", role: "status" });
  /** The model the offer is switching to, while its download runs. */
  let switching: string | null = null;
  let cancelledByUser = false;
  const cancelLighter = button("Cancel", () => {
    if (switching === null) return;
    cancelledByUser = true;
    busy(cancelLighter, true);
    backend.cancelSpeechDownload(switching).catch((error: unknown) => {
      say(lighterProblem, errorText(error));
    });
  }, "quiet");
  cancelLighter.hidden = true;
  const lighter = button("Use the lighter model", () => {
    const offer = currentStatus.state === "failed" ? (currentStatus.offer ?? null) : null;
    const entry = activeLive();
    if (offer === null || entry?.kind !== "on_device") return;
    say(lighterProblem, "");
    busy(lighter, true);
    cancelledByUser = false;
    switching = offer.name;
    lighterMeter.value = 0;
    lighterMeter.hidden = false;
    lighterStatus.textContent = "Checking files…";
    cancelLighter.hidden = false;
    backend.useLighterModel(offer.name).then(
      () => {
        forgetNotes();
        rowNote = { id: entry.id, text: controls.confirmation() };
        render();
      },
      (error: unknown) => {
        say(lighterProblem, cancelledByUser ? `Download cancelled. ${modelTitleFor(entry)} is still the model.` : errorText(error));
      },
    ).finally(() => {
      switching = null;
      busy(lighter, false);
      busy(cancelLighter, false);
      lighterMeter.hidden = true;
      lighterStatus.textContent = "";
      const cancelHadFocus = document.activeElement === cancelLighter;
      cancelLighter.hidden = true;
      updateSummary();
      if (cancelHadFocus) (lighter.hidden ? addRecognizerButton : lighter).focus();
    });
  });
  const summaryActions = el("div", { class: "trow recovery", hidden: true }, useServer, lighter, cancelLighter, lighterMeter, lighterStatus, lighterProblem);
  let currentStatus: Status = { state: "listening" };
  let rebuilding = false;
  const modelTitles = new Map<string, string>();
  let speechModelList: SpeechModelInfo[] = [];
  /** Why the catalog could not be listed, shown on each On this computer row. */
  let modelsProblem = "";
  context.live.speechModel = (event) => {
    steps.set(event.name, event);
    if (event.status === "done") {
      const info = speechModelList.find((item) => item.name === event.name);
      if (info) info.cached = true;
    }
    if (event.status === "failed" && pending?.name === event.name) {
      rowProblem = { id: pending.id, text: event.message ?? "The download failed.", causes: event.causes };
      pending = null;
      render();
    }
    if (switching !== null && event.name === switching) {
      lighterMeter.hidden = !running(event);
      lighterMeter.value = event.percent;
      lighterStatus.textContent = running(event) ? (event.status === "verifying" ? "Checking files…" : `Downloading… ${String(event.percent)}%`) : "";
    }
    for (const choice of devices.values()) choice.refresh();
  };
  /** Asks which models are on disk again: the app downloads the model in use by itself, without progress events. */
  function loadModels(): void {
    backend.listSpeechModels().then(
      (models) => {
        speechModelList = models;
        modelsProblem = "";
        for (const info of models) modelTitles.set(info.name, info.title);
        render();
        checkWordList();
      },
      (error: unknown) => {
        modelsProblem = errorText(error);
        render();
      },
    );
  }
  loadModels();
  backend.pendingSpeechModel().then(
    (known) => {
      pending = known;
      render();
    },
    () => undefined,
  );
  backend.onStatus((status) => {
    currentStatus = status;
    if (!DURING_CAPTURE.includes(status.state)) {
      if (rowNote?.text === APPLIED_LATER_TEXT) rowNote = { ...rowNote, text: APPLIED_TEXT };
      if (serverApplied.textContent === APPLIED_LATER_TEXT) serverApplied.textContent = APPLIED_TEXT;
    }
    updateSummary();
  });
  backend.getStatus().then(
    (status) => {
      currentStatus = status;
      updateSummary();
    },
    () => undefined,
  );
  backend.onRebuilding((queued) => {
    rebuilding = queued;
    updateSummary();
  });
  backend.getRebuilding().then(
    (queued) => {
      rebuilding = queued;
      updateSummary();
    },
    () => undefined,
  );

  const titleOf = (model: string): string => modelTitles.get(model) ?? (isModelFolder(model) ? fileName(model) : model);
  const modelTitleFor = (entry: OnDeviceEntry): string => titleOf(entry.model ?? SPEECH_MODEL);

  function statusState(status: Status): string {
    switch (status.state) {
      case "listening":
      case "keyboardOnly":
      case "done":
        return "Ready";
      case "starting":
      case "recordingAudio":
      case "picking":
      case "capturing":
      case "pending":
      case "writing":
      case "thinking":
      case "startingChat":
      case "working":
        return rebuilding ? "Loads after this dictation" : "Ready";
      case "transcribing":
        return "Transcribing…";
      case "finishing":
        return "Finishing…";
      case "cleaningUp":
        return "Cleaning up…";
      case "loading":
        return status.notice;
      case "paused":
        return "Paused — resume to dictate";
      case "failed":
        return status.kind === "recognizer" ? status.headline : "Ready";
    }
  }

  /** The kind of state the next dictation line names, for its glyph: never ready while the recognizer is failed, paused or busy. */
  function readiness(status: Status): "ready" | "busy" | "paused" | "failed" {
    switch (status.state) {
      case "failed":
        return status.kind === "recognizer" ? "failed" : "ready";
      case "paused":
        return "paused";
      case "loading":
      case "transcribing":
      case "finishing":
      case "cleaningUp":
        return "busy";
      default:
        return DURING_CAPTURE.includes(status.state) && rebuilding ? "busy" : "ready";
    }
  }

  function updateSummary(): void {
    const entry = activeLive();
    nextDictation.hidden = entry === undefined;
    if (entry === undefined) return;
    const how = entry.kind === "on_device" ? modelTitleFor(entry) : ARRIVES[entry.kind];
    nextName.textContent = `Next dictation: ${entry.name}`;
    nextModel.textContent = how;
    nextState.textContent = statusState(currentStatus);
    nextDictation.dataset["state"] = readiness(currentStatus);
    const recognizerFailed = currentStatus.state === "failed" && currentStatus.kind === "recognizer";
    const offer = currentStatus.state === "failed" ? (currentStatus.offer ?? null) : null;
    const preparing = entry.kind === "on_device" && (currentStatus.state === "loading" || recognizerFailed);
    useServer.hidden = !preparing || entries().some((known) => known.kind !== "on_device");
    summaryActions.hidden = useServer.hidden && offer === null && switching === null;
    lighter.hidden = offer === null;
    if (offer !== null) {
      const wanted = `Use ${offer.title} (lighter on this computer)`;
      if (lighter.textContent !== wanted) lighter.textContent = wanted;
    } else {
      say(lighterProblem, "");
    }
  }

  function uniqueName(base: string): string {
    const taken = new Set(entries().map((entry) => entry.name.toLowerCase()));
    for (let count = 1; ; count += 1) {
      const name = count === 1 ? base : `${base} ${String(count)}`;
      if (!taken.has(name.toLowerCase())) return name;
    }
  }

  /** Makes `id` the entry in use; a refusal leaves the old one in use and says why on the row. */
  function useLive(id: string): void {
    forgetNotes();
    apply((next) => {
      if (!next.stt.entries.some((entry) => entry.id === id)) throw new Error("This recognizer was removed.");
      for (const entry of next.stt.entries) {
        entry.active = entry.id === id;
      }
    }).then(
      () => {
        rowNote = { id, text: controls.confirmation() };
        render();
        checkWordList();
      },
      (error: unknown) => {
        rowProblem = { id, text: errorText(error), causes: [] };
        render();
      },
    );
  }

  function remove(entry: SpeechEntry): Promise<void> {
    forgetNotes();
    return apply((next) => {
      next.stt.entries = next.stt.entries.filter((known) => known.id !== entry.id);
    });
  }

  const radioName = uid("recognizer");
  const headId = uid("l");
  const choiceList = el("div", { class: "choices", role: "radiogroup", "aria-labelledby": headId });
  const serverList = el("div", { class: "choices server-list", "aria-label": "Speech servers" });
  const serverApplied = el("small", { class: "applied", role: "status" });
  const selectedServer = el("select", { id: uid("speech-server") });
  selectedServer.addEventListener("change", () => { useLive(selectedServer.value); });
  const noServer = el("option", { value: "", disabled: true }, "No speech server selected");
  const selectionApplied = el("small", { class: "applied", role: "status" });
  const selectionProblem = note();
  const serverSelection = row("Active speech server", "Use a saved server for the next dictation.", {
    node: el("span", { class: "stack" }, selectedServer, selectionApplied, selectionProblem),
    field: selectedServer,
  });
  const addServer = button("Add a speech server", () => {
    openEditor(addServer, null);
  }, "primary");
  function openSpeechServerSetup(): void {
    context.open("providers");
    openEditor(addServer, null);
  }
  const addRecognizerButton = button("Add a recognizer", openSpeechServerSetup, "quiet");
  const addRecognizer = el("div", { class: "trow settings-jump" }, addRecognizerButton);
  const chooseRecognizer = button("Choose a recognizer", () => {
    context.open("recognition");
    choiceList.querySelector<HTMLInputElement>('input[type="radio"]:checked')?.focus();
  }, "quiet");
  const addDevice = button("Add an on-device model", () => {
    openEditor(addDevice, null, "on_device");
  });
  const addDeviceRow = el("div", { class: "trow add-recognizer", "data-label": "add an on-device model" }, addDevice);
  const head = el("div", { class: "row" }, el("div", { class: "what" }, el("span", { id: headId }, "Recognizer"), el("small", {}, "The one that turns your speech into text.")));
  head.dataset["label"] = "recognizer · speech model · on this computer";

  /** Clears what the last change said, so "Applied." and a problem only ever describe the latest one. */
  function forgetNotes(): void {
    rowNote = null;
    rowProblem = null;
    serverApplied.textContent = "";
    selectionApplied.textContent = "";
    say(selectionProblem, "");
  }

  /** The radio, name and notes every row has; `sync` shows the entry's state and its row's notes. */
  function choiceBase(id: string) {
    const radio = el("input", { type: "radio", name: radioName, value: id, id: uid("r") });
    radio.addEventListener("change", () => {
      if (radio.checked) useLive(id);
    });
    const name = el("label", { class: "phrase", for: radio.id });
    const applied = el("small", { class: "applied", role: "status" });
    const problem = note();
    const copyProblem = note();
    const copyReport = button("Copy report", () => {
      const failure = rowProblem;
      if (failure === null) return;
      backend.copyReport(failure.text, failure.causes).then(
        () => {
          say(copyProblem, "");
          copyReport.textContent = "Copied";
        },
        (error: unknown) => {
          say(copyProblem, `Could not copy: ${errorText(error)}`);
        },
      );
    }, "quiet");
    const notes = el("div", { class: "notes" }, applied, problem, copyReport, copyProblem);
    const node = el("div", { class: "choice", "data-id": id });
    const sync = (entry: SpeechEntry): void => {
      radio.checked = entry.active;
      node.dataset["on"] = String(entry.active);
      name.textContent = entry.name;
      applied.textContent = rowNote?.id === id ? rowNote.text : "";
      const failure = rowProblem?.id === id ? rowProblem : null;
      say(problem, failure?.text ?? "");
      if (copyReport.hidden !== (failure === null || failure.causes.length === 0)) {
        copyReport.hidden = !copyReport.hidden;
        copyReport.textContent = "Copy report";
        say(copyProblem, "");
      }
    };
    copyReport.hidden = true;
    return { radio, name, notes, node, sync };
  }

  interface ServerChoice {
    choice: HTMLElement;
    provider: HTMLElement;
    option: HTMLOptionElement;
    edit: HTMLButtonElement;
    update: (entry: RealtimeEntry | OpenAiEntry) => void;
  }

  function serverChoice(id: string): ServerChoice {
    const base = choiceBase(id);
    const option = el("option", { value: id });
    const timing = el("small", { class: "supporting" });
    const name = el("strong", { class: "phrase" });
    const where = el("small", { class: "supporting" });
    const warning = banner("warning");
    const edit = button("Edit", () => {
      const entry = entries().find((known) => known.id === id);
      if (entry) openEditor(edit, entry);
    }, "quiet");
    base.node.append(base.radio, base.name, el("span", { class: "detail" }, timing), base.notes);
    return {
      choice: base.node,
      provider: el("div", { class: "trow server" }, name, el("span", { class: "tail" }, edit), where, warning),
      edit,
      option,
      update: (entry) => {
        base.sync(entry);
        timing.textContent = ARRIVES[entry.kind];
        name.textContent = entry.name;
        option.textContent = entry.name;
        where.textContent = serverWhere(entry);
        say(warning, [unencrypted(entry.address), entry.key_warning ?? ""].filter((part) => part !== "").join(" "));
        edit.setAttribute("aria-label", `Edit ${entry.name}`);
        edit.setAttribute("aria-expanded", String(editingId === id));
      },
    };
  }

  interface DeviceChoice {
    node: HTMLElement;
    radio: HTMLInputElement;
    update: (entry: OnDeviceEntry) => void;
    /** Shows the latest download steps and the switch in flight. */
    refresh: () => void;
  }

  /** An On this computer row: its model drop-down, where the model runs, and any switch in flight. */
  function deviceChoice(id: string): DeviceChoice {
    const base = choiceBase(id);
    let shown: OnDeviceEntry = { id, kind: "on_device", name: "", active: false };
    const saved = (): string => shown.model ?? SPEECH_MODEL;
    /** The likely too slow pick the warning is asking about, until it is answered. */
    let slowChoice: string | null = null;
    const picker = el("select", { id: uid("f") });
    const line = el("small", { class: "device" });
    const meter = el("progress", { max: "100", value: "0", hidden: true });
    const status = el("span", { class: "supporting", role: "status" });
    const cancel = button("Cancel", () => {
      if (pending?.id === id) {
        choose(saved());
        return;
      }
      backend.cancelSpeechDownload(saved()).catch((error: unknown) => {
        forgetNotes();
        rowProblem = { id, text: errorText(error), causes: [] };
        render();
      });
    }, "quiet");
    const download = button("Download", () => {
      forgetNotes();
      const model = saved();
      steps.set(model, { name: model, percent: 0, status: "verifying", message: null, causes: [] });
      render();
      backend.downloadSpeechModel(model).then(
        () => {
          steps.set(model, { name: model, percent: 100, status: "done", message: null, causes: [] });
          const info = speechModelList.find((item) => item.name === model);
          if (info) info.cached = true;
          render();
        },
        (error: unknown) => {
          steps.delete(model);
          rowProblem = { id, text: errorText(error), causes: error instanceof DownloadFailure ? error.causes : [] };
          render();
        },
      );
    });
    const progress = el("div", { class: "trow progress", hidden: true }, meter, status, cancel);
    const warnText = banner("warning");
    const useAnyway = button("Use anyway", () => {
      if (slowChoice === null) return;
      startSwitch(slowChoice);
      picker.focus();
    });
    const keepCurrent = button("Keep current", () => {
      slowChoice = null;
      render();
      picker.focus();
    }, "quiet");
    const warning = el("div", { class: "trow warning", hidden: true }, warnText, useAnyway, keepCurrent);
    const folderPath = controls.draftText("", () => undefined, { placeholder: "/path/to/model-folder", label: "Your own model folder" });
    const folderInput = folderPath.field as HTMLInputElement;
    const useFolder = button("Use folder", () => {
      const path = folderInput.value.trim();
      if (path === "") {
        forgetNotes();
        rowProblem = { id, text: "Type the folder path first.", causes: [] };
        render();
        return;
      }
      choose(path);
    });
    const folder = el("div", { class: "trow check", hidden: true }, folderPath.node, useFolder);
    const about = el("small", { class: "facts" });
    const listProblem = note();
    const source = button("Source", () => {
      backend.openSpeechModelSource(saved()).catch((error: unknown) => {
        forgetNotes();
        rowProblem = { id, text: errorText(error), causes: [] };
        render();
      });
    }, "quiet");
    const facts = details(`recognition/on-device/${id}/details`, "Details", [about, source]);
    base.node.append(base.radio, base.name, el("span", { class: "detail" }, picker), el("div", { class: "under" }, line, listProblem, warning, progress, download, folder, facts), base.notes);

    picker.addEventListener("change", () => {
      if (picker.value === OWN_FOLDER) {
        slowChoice = null;
        folder.hidden = false;
        refresh();
        folderInput.focus();
        return;
      }
      folder.hidden = true;
      choose(picker.value);
    });

    /** Asks about `model` first when it will likely be too slow here; otherwise starts the switch to it. */
    function choose(model: string): void {
      if (model === saved() && slowChoice !== null && pending?.id !== id) {
        slowChoice = null;
        render();
        return;
      }
      if (model !== saved() && speechModelList.find((info) => info.name === model)?.fit === "likely_too_slow") {
        forgetNotes();
        slowChoice = model;
        render();
        return;
      }
      startSwitch(model);
    }

    /** Fetches `model` and makes it this entry's model, or stops the switch in flight when it is the saved one. */
    function startSwitch(model: string): void {
      forgetNotes();
      slowChoice = null;
      const choice = model === saved() ? null : { id, name: model };
      pending = choice;
      if (choice === null) folder.hidden = true;
      render();
      backend.switchSpeechModel(id, model).catch((error: unknown) => {
        if (pending !== choice) return;
        pending = null;
        rowProblem = { id, text: errorText(error), causes: error instanceof DownloadFailure ? error.causes : [] };
        render();
      });
    }

    function modelState(info: SpeechModelInfo): string {
      const step = steps.get(info.name);
      if (running(step)) return stepText(step);
      return info.cached && info.name !== saved() ? "downloaded" : "";
    }

    function refresh(): void {
      const mine = pending?.id === id ? pending : null;
      const wanted = slowChoice ?? mine?.name ?? saved();
      const options: [string, string][] = speechModelList.map((info) => [info.name, modelLabel(info, modelState(info))]);
      if (!speechModelList.some((info) => info.name === saved()) && !isModelFolder(saved())) options.push([saved(), titleOf(saved())]);
      for (const own of new Set([saved(), wanted].filter(isModelFolder))) options.push([own, `Your own folder · ${fileName(own)}`]);
      options.push([OWN_FOLDER, "Your own model folder…"]);
      const known = Array.from(picker.options);
      if (known.length === options.length && known.every((option, index) => option.value === options[index]?.[0])) {
        known.forEach((option, index) => {
          const label = options[index]?.[1] ?? "";
          if (option.textContent !== label) option.textContent = label;
        });
      } else {
        picker.replaceChildren(...options.map(([value, label]) => el("option", { value }, label)));
      }
      picker.value = folder.hidden ? wanted : OWN_FOLDER;

      const step = steps.get(mine?.name ?? saved());
      const info = speechModelList.find((item) => item.name === saved());
      if (mine !== null) {
        const where = running(step) ? `: ${stepText(step)}` : isModelFolder(mine.name) ? ": checking the folder" : "";
        status.textContent = `Getting ${titleOf(mine.name)} ready${where}. ${modelTitleFor(shown)} stays in use until then.`;
      } else {
        status.textContent = running(step) ? `${titleOf(saved())}: ${stepText(step)}.` : "";
      }
      meter.hidden = !running(step);
      meter.value = step?.percent ?? 0;
      meter.setAttribute("aria-label", `Download of ${titleOf(mine?.name ?? saved())}`);
      progress.hidden = status.textContent === "";
      const idle = mine === null && !running(step);
      if (idle && document.activeElement === cancel) picker.focus();
      cancel.hidden = idle;
      const fetched = mine !== null || info === undefined || info.cached;
      if (fetched && document.activeElement === download) picker.focus();
      download.hidden = fetched;
      busy(download, running(step));
      if (info !== undefined) download.textContent = `Download ${info.title} (${formatSize(info.size)})`;
      say(listProblem, modelsProblem);
      const slowInfo = slowChoice === null ? undefined : speechModelList.find((info) => info.name === slowChoice);
      warning.hidden = slowInfo === undefined;
      if (slowInfo !== undefined) say(warnText, slowWarning(slowInfo));
      facts.hidden = info === undefined;
      if (info !== undefined) about.textContent = `${info.description} Languages: ${info.languages.join(", ")}. License: ${info.license}. `;
    }

    return {
      node: base.node,
      radio: base.radio,
      update: (entry) => {
        shown = entry;
        base.sync(entry);
        picker.setAttribute("aria-label", `Model for ${entry.name}`);
        const model = saved();
        const info = speechModelList.find((item) => item.name === model);
        if (isModelFolder(model)) {
          line.removeAttribute("title");
          line.textContent = `Your own model folder: ${model} · audio stays here`;
        } else {
          line.textContent = info === undefined ? "" : `${fitLine(info)} · audio stays here`;
          backend.speechDevice(model).then(
            (text) => {
              if (saved() === model) line.title = text;
            },
            (error: unknown) => {
              if (saved() === model) line.title = errorText(error);
            },
          );
        }
        refresh();
      },
      refresh,
    };
  }

  const servers = new Map<string, ServerChoice>();
  const devices = new Map<string, DeviceChoice>();

  const editButtonFor = (id: string): HTMLButtonElement | null => servers.get(id)?.edit ?? null;

  const hasWritingEndpoint = (candidate: { readonly url?: string; readonly model?: string; readonly local?: boolean } | null): boolean =>
    candidate !== null && (candidate.local === true || ((candidate.url ?? "").trim() !== "" && (candidate.model ?? "").trim() !== ""));
  const hasEndpoint = (): boolean => hasWritingEndpoint(settings.writing);
  function localFormattingOnly(writing: WritingSettings): WritingSettings {
    const formatting: WritingSettings = {};
    if (writing.style !== undefined) formatting.style = writing.style;
    if (writing.numbers_as_digits !== undefined) formatting.numbers_as_digits = writing.numbers_as_digits;
    if (writing.spoken_formatting !== undefined) formatting.spoken_formatting = writing.spoken_formatting;
    if (writing.spoken_symbols !== undefined) formatting.spoken_symbols = writing.spoken_symbols;
    return formatting;
  }
  function localFormattingToggle(key: "numbers_as_digits" | "spoken_formatting" | "spoken_symbols", defaultOn: boolean) {
    return controls.toggle(settings.writing?.[key] ?? defaultOn, (on) => apply((next) => {
      if (on !== defaultOn) next.writing = { ...next.writing, [key]: on };
      else if (next.writing !== null) Reflect.deleteProperty(next.writing, key);
    }));
  }
  const dictationStyle = controls.select(
    [["as_said", "As said"], ["polished", "Polished"], ["casual", "Casual"], ["notes", "Notes"]],
    settings.writing?.style ?? "as_said",
    (style) => apply((next) => {
      if (style !== "as_said") next.writing = { ...next.writing, style };
      else if (next.writing !== null) delete next.writing.style;
    }),
  );
  const numbers = localFormattingToggle("numbers_as_digits", true);
  const spokenFormatting = localFormattingToggle("spoken_formatting", false);
  const spokenSymbols = localFormattingToggle("spoken_symbols", false);
  const cleanup = controls.toggle(settings.writing?.clean_dictation === true, (on) => {
    if (!hasEndpoint()) return Promise.reject(new Error("Set up a writing model under Providers first."));
    return apply((next) => {
      if (next.writing === null) throw new Error("Set up a writing model under Providers first.");
      if (on) next.writing.clean_dictation = true;
      else delete next.writing.clean_dictation;
    });
  });
  const cleanupInput = cleanup.field as HTMLInputElement;
  const cleanupWhy = banner("info", "Set up a writing model under Providers first.");
  cleanupWhy.id = uid("n");
  cleanupInput.setAttribute("aria-describedby", cleanupWhy.id);
  function syncCleanup(): void {
    const locked = !hasEndpoint();
    cleanupInput.disabled = locked;
    cleanupWhy.hidden = !locked;
    if (locked) cleanupInput.checked = false;
  }

  function render(): void {
    if (editingId !== null && !entries().some((entry) => entry.id === editingId)) {
      editingId = null;
      editor.hidden = true;
      editor.replaceChildren();
      syncEditor = () => undefined;
    }
    const shown = shownOrder(entries());
    const choices: HTMLElement[] = [];
    const providers: HTMLElement[] = [];
    const options = [noServer];
    let activeServer = "";
    for (const entry of shown) {
      if (entry.kind === "on_device") {
        const device = devices.get(entry.id) ?? deviceChoice(entry.id);
        devices.set(entry.id, device);
        device.update(entry);
        choices.push(device.node);
      } else {
        const server = servers.get(entry.id) ?? serverChoice(entry.id);
        servers.set(entry.id, server);
        server.update(entry);
        choices.push(server.choice);
        providers.push(server.provider);
        options.push(server.option);
        if (entry.active) activeServer = entry.id;
        if (!editor.hidden && editingId === entry.id) providers.push(editor);
      }
    }
    if (!editor.hidden && editingLocal) choices.push(editor);
    else if (editor.hidden || editingId === null) providers.push(editor);
    for (const map of [servers, devices]) {
      for (const id of map.keys()) if (!shown.some((entry) => entry.id === id)) map.delete(id);
    }
    addDeviceRow.classList.toggle("off", shown.some((entry) => entry.kind === "on_device"));
    setChildren(choiceList, ...choices);
    setChildren(serverList, ...providers);
    setChildren(selectedServer, ...options);
    selectedServer.value = activeServer;
    serverSelection.classList.toggle("off", options.length === 1);
    selectionApplied.textContent = rowNote?.id === activeServer ? rowNote.text : "";
    say(selectionProblem, rowProblem !== null && servers.has(rowProblem.id) ? rowProblem.text : "");
    updateSummary();
    syncCleanup();
    syncEditor();
  }
  // The model loads behind this long-lived window, so what runs where is asked again when the app's state changes.
  const before = context.live.refresh;
  context.live.refresh = () => {
    before();
    // A model switch the app saved settles the pending one and its download step; a newer choice still in flight stays.
    const inFlight = pending;
    if (inFlight !== null) {
      const saved = entries().find((entry) => entry.id === inFlight.id);
      if (saved?.kind === "on_device" && (saved.model ?? SPEECH_MODEL) === inFlight.name) {
        pending = null;
        steps.delete(inFlight.name);
      }
    }
    render();
    loadModels();
  };

  /** True when `node` is attached and nothing hides it, so it can take focus; a search can hide its row. */
  function canTakeFocus(node: HTMLElement): boolean {
    return node.isConnected && node.closest("[hidden]") === null;
  }

  /** Gives focus to `target` when it can take it; otherwise hands focus to the shell's search, never dropping it to the body. */
  function focusOrSearch(target: HTMLElement | null): void {
    if (target !== null && canTakeFocus(target)) target.focus();
    else context.focusSearch();
  }

  function closeEditor(returnFocus = true): void {
    const back = focusOnClose;
    editingId = null;
    editor.replaceChildren();
    editor.hidden = true;
    syncEditor = () => undefined;
    render();
    if (returnFocus) {
      focusOrSearch(back());
      queueMicrotask(() => {
        focusOrSearch(back());
      });
    }
  }

  /** Closing gives focus to the saved entry's control or returns it to the opener. */
  function openEditor(opener: HTMLElement, existing: SpeechEntry | null, kind: SpeechEntry["kind"] = "realtime"): void {
    editingId = existing?.id ?? null;
    const editingKind = existing?.kind ?? kind;
    editingLocal = editingKind === "on_device";
    syncEditor = () => undefined;
    const working: SpeechEntry = existing ? structuredClone(existing) : blankEntry(editingKind, uniqueName(KINDS[editingKind].name));
    focusOnClose = () => editButtonFor(working.id) ?? devices.get(working.id)?.radio ?? opener;
    const message = note();
    const sized = (node: HTMLElement, size: "half" | "third"): HTMLElement => {
      node.classList.add(size);
      return node;
    };
    const rows: HTMLElement[] = [];
    if (existing === null && editingKind !== "on_device") {
      rows.push(row("Kind", "Where your speech is turned into text.", controls.draftSelect(SERVER_KINDS.map((option) => [option, KINDS[option].title] as const), editingKind, (value) => {
        openEditor(opener, null, value);
      })));
    }
    rows.push(
      row("Name", "How it is listed here and when something fails.", controls.draftText(working.name, (value) => {
        working.name = value;
      })),
    );
    const address = (hint: string, placeholder: string): HTMLElement => {
      const saved = "address" in working ? working.address : "";
      // Saving sends the key to an active server at once, so the warning shows before that.
      const warning = banner("warning");
      warnUnencrypted(warning, saved);
      const field = controls.draftText(saved, (value) => {
        if ("address" in working) working.address = value;
        warnUnencrypted(warning, value);
      }, { placeholder });
      return sized(row("Address", hint, { node: el("div", { class: "stack wide" }, field.node, warning), field: field.field }), "half");
    };
    const modelRow = (size: "half" | "third", hint = "The model named in each request."): HTMLElement =>
      sized(row("Model", hint, controls.draftText("model" in working ? (working.model ?? "") : "", (value) => {
        if (working.kind === "realtime" || working.kind === "open_ai") working.model = value;
      })), size);
    const key: { input?: HTMLInputElement } = {};
    let clearKey = false;
    const keyRow = (hint = "Kept in the system keyring. Never shown again."): HTMLElement => {
      const saved = hasKey(working);
      const field = controls.draftText("", () => undefined, {
        type: "password",
        placeholder: saved ? "Saved — leave blank to keep it" : "",
        label: "API key",
      });
      key.input = field.field as HTMLInputElement;
      const cleared = el("small", { class: "supporting", hidden: true }, "The saved key is cleared when you save.");
      const clear = button("Clear saved key", () => {
        clearKey = true;
        clear.hidden = true;
        cleared.hidden = false;
        field.field.focus();
      }, "destructive");
      clear.hidden = !saved;
      return sized(row("API key", hint, {
        node: el("div", { class: "stack wide" }, field.node, clear, cleared),
        field: field.field,
      }), "half");
    };
    switch (working.kind) {
      case "realtime":
        rows.push(
          address("The server's ws:// or wss:// address. Thalvi's own recognizer uses port 8012.", "ws://127.0.0.1:8012"),
          keyRow("Only if the server needs one. Kept in the system keyring, never shown."),
          modelRow("half", "The model the server should use. Thalvi's own recognizer accepts any name."),
        );
        break;
      case "open_ai":
        rows.push(
          address("Where each capture is sent for transcription.", "http://127.0.0.1:9000/v1"),
          keyRow(),
          modelRow("third"),
          sized(row("Request", "Transcriptions, or Chat with audio.", controls.draftSelect(OPEN_AI_REQUESTS, working.request, (value) => {
            working.request = value;
          })), "third"),
          sized(row("Language", "A two-letter code such as de. Empty detects it.", controls.draftText(working.language, (value) => {
            working.language = value;
          }, { placeholder: "Detect automatically" })), "third"),
        );
        break;
      case "on_device":
        break;
    }
    const save = button("Save", () => {
      say(message, "");
      const typed = key.input?.value ?? "";
      const entry = structuredClone(working);
      if (entry.kind === "realtime" || entry.kind === "open_ai") {
        if (typed !== "") entry.api_key = typed;
        else if (clearKey) entry.api_key = "";
      }
      entry.name = entry.name.trim();
      const others = entries().filter((known) => known.id !== entry.id);
      if (others.some((known) => known.name.toLowerCase() === entry.name.toLowerCase())) {
        say(message, `Two recognizers are called "${entry.name}". Give each its own name.`);
        return;
      }
      const sent: SpeechEntry & { has_key?: boolean; key_warning?: string } = structuredClone(entry);
      delete sent.has_key;
      delete sent.key_warning;
      backend.checkSpeechEntry(sent)
        .then(() =>
          apply((next) => {
            const currentEntry = next.stt.entries.find((known) => known.id === entry.id);
            if (currentEntry) Object.assign(currentEntry, { ...entry, active: currentEntry.active });
            else if (existing === null) next.stt.entries.push(entry);
            else throw new Error("This speech server was removed.");
          }),
        )
        .then(() => {
          forgetNotes();
          if (entry.kind === "on_device") rowNote = { id: entry.id, text: controls.confirmation() };
          else serverApplied.textContent = controls.confirmation();
          closeEditor();
          checkWordList();
        })
        .catch((error: unknown) => {
          say(message, errorText(error));
        });
    }, "primary");
    const cancel = button("Cancel", () => {
      closeEditor();
    }, "quiet");
    const actions = el("div", { class: "trow actions" }, cancel, save);
    if (existing) actions.prepend(removal(existing, message));
    const headingId = uid("editor");
    editor.setAttribute("aria-labelledby", headingId);
    editor.replaceChildren(
      el("h3", { id: headingId }, existing ? `Editing “${existing.name}”` : opener.textContent),
      el("p", { class: "about" }, KINDS[editingKind].about),
      el("div", { class: "fields" }, ...rows),
      actions,
      message,
    );
    editor.hidden = false;
    render();
    editor.querySelector<HTMLElement>("input, select, textarea")?.focus();
  }

  /** Remove in an entry's form: it asks first when a saved key would be lost, and is locked while the entry is in use. */
  function removal(entry: SpeechEntry, message: HTMLElement): HTMLElement {
    const act = (): void => {
      say(message, "");
      const position = Array.from(servers.keys()).indexOf(entry.id);
      remove(entry).then(
        () => {
          closeEditor(false);
          checkWordList();
          serverApplied.textContent = controls.confirmation();
          const edits = Array.from(servers.values(), (server) => server.edit);
          focusOrSearch(edits[position] ?? edits.at(-1) ?? addServer);
        },
        (error: unknown) => {
          say(message, errorText(error));
        },
      );
    };
    const label = `Remove ${entry.name}`;
    const plain = button("Remove", act, "destructive");
    const [node, ask] = hasKey(entry)
      ? confirmed("Remove", `Remove ${entry.name} and its saved key?`, "Yes, remove", "Keep", act, label)
      : [plain, plain];
    node.setAttribute("aria-label", label);
    const reason = el("small", { class: "supporting", id: uid("r") }, "Choose another recognizer under Speech & spelling first.");
    syncEditor = () => {
      const locked = entries().some((known) => known.id === entry.id && known.active);
      ask.disabled = locked;
      reason.hidden = !locked;
      if (locked) ask.setAttribute("aria-describedby", reason.id);
      else ask.removeAttribute("aria-describedby");
    };
    return el("span", { class: "trow remove" }, node, reason);
  }

  const writing = settings.writing;
  const chatProblem = note();
  const sourceNote = el("p", { class: "note ok", role: "status", hidden: true }, "The model on this computer is still in use. Save a server address and model to switch to it.");
  const source = controls.select([["manual", "On a server"], ["local", "On this computer"]], !serverDraft && writing?.local === true ? "local" : "manual", (value) => {
    if (value === "manual" && !(settings.writing?.url && settings.writing.model)) {
      serverDraft = true;
      syncChatSource();
      return null;
    }
    return apply((next) => {
      next.writing = { ...next.writing, local: value === "local" };
    }).then(() => {
      serverDraft = false;
      syncChatSource();
    });
  });
  let chosenBuild: ChatBuild = writing?.chat_build ?? "vulkan";
  const chatBuild = controls.select([["vulkan", "Vulkan GPU, with CPU fallback"], ["cpu", "CPU"]], chosenBuild, (value) => {
    chosenBuild = value === "cpu" ? "cpu" : "vulkan";
    return apply((next) => {
      if (next.writing?.local === true) next.writing.chat_build = chosenBuild;
    }).then(refreshChat);
  });
  const chatDetails = el("p", { class: "note ok" });
  const chatProgress = el("progress", { max: "100", value: "0", hidden: true, "aria-label": "Chat model download" });
  const chatState = el("output", { class: "note ok" });
  let installingChat = false;
  const installChat = button("Download chat model", () => {
    say(chatProblem, "");
    chatState.textContent = "";
    installingChat = true;
    busy(installChat, true);
    chatProgress.hidden = false;
    backend.downloadChatModel(chosenBuild).then(() => {
      chatState.textContent = "Installed. Starts when writing or merging first needs it.";
    }, (error: unknown) => {
      chatState.textContent = "";
      say(chatProblem, errorText(error));
    }).finally(() => {
      installingChat = false;
      chatProgress.hidden = true;
      void refreshChat();
    });
  });
  const [removeChat] = confirmed("Remove chat model", "Delete the downloaded chat model from this computer?", "Yes, delete model", "Keep model", () => {
    say(chatProblem, "");
    chatState.textContent = "";
    backend.removeChatModel().then(refreshChat, (error: unknown) => { say(chatProblem, errorText(error)); });
  });
  function refreshChat(): Promise<void> {
    return backend.getChatModel(chosenBuild).then((info) => {
      chatDetails.textContent = `${info.title} · ${formatSize(info.size)} · ${info.license} · ${info.languages.join(", ")}. Runs on ${info.build_label}.`;
      const installed = info.model_installed && info.runtime_installed;
      installChat.textContent = installed ? "Installed" : "Download chat model";
      busy(installChat, installed || installingChat);
      const hadFocus = removeChat.contains(document.activeElement);
      removeChat.hidden = !info.model_installed;
      if (hadFocus && removeChat.hidden) installChat.focus();
    }, (error: unknown) => { say(chatProblem, errorText(error)); });
  }
  backend.onChatModelProgress((progress) => {
    chatProgress.value = progress.percent;
    if (progress.status === "verifying") chatState.textContent = "Checking the installation and download checksums…";
    else if (progress.status === "downloading") chatState.textContent = `Downloading and checking checksums… ${String(progress.percent)}%`;
    else if (progress.status === "failed") {
      chatState.textContent = "";
      say(chatProblem, progress.message ?? "The download failed.");
    }
  });
  void refreshChat();
  const localRuntime = row("Local chat runtime", "A usable GPU, otherwise the CPU.", chatBuild);
  const localModel = row("Local chat model", "Downloads only to this computer.", el("div", { class: "stack wide" }, chatDetails, el("span", { class: "trow" }, installChat, removeChat), chatProgress, chatState, chatProblem));
  const localRows = [localRuntime, localModel];
  const manualRows: HTMLElement[] = [];
  function syncChatSource(): void {
    const local = !serverDraft && settings.writing?.local === true;
    for (const item of localRows) item.classList.toggle("off", !local);
    for (const item of manualRows) {
      item.classList.toggle("off", local);
      for (const row of item.querySelectorAll<HTMLElement>(".row")) row.classList.toggle("off", local);
    }
    sourceNote.hidden = !serverDraft;
  }
  const writingUrl = controls.text(writing?.url ?? "", () => applyWriting(), { placeholder: "http://127.0.0.1:8000/v1" });
  const writingUrlWarning = banner("warning");
  warnUnencrypted(writingUrlWarning, writing?.url ?? "");
  writingUrl.field.addEventListener("input", () => {
    warnUnencrypted(writingUrlWarning, writingUrl.field.value);
  });
  const writingUrlField = { node: el("div", { class: "stack" }, writingUrl.node, writingUrlWarning), field: writingUrl.field };
  const writingModel = controls.text(writing?.model ?? "", () => applyWriting());
  const writingKey = controls.text("", () => applyWriting(true), { type: "password", placeholder: writing?.has_key === true ? "A key is saved" : "" });
  const defaultPrompt = settings.writing_default_prompt;
  const writingPrompt = controls.text(writing?.prompt ?? defaultPrompt, () => applyWriting().then(showPromptState), { rows: 8 });
  const promptArea = writingPrompt.field as HTMLTextAreaElement;
  const restorePrompt = button("Restore default prompt", () => {
    promptArea.value = defaultPrompt;
    promptArea.dispatchEvent(new Event("change"));
  }, "destructive");
  const writingPromptField = { node: el("div", { class: "stack wide" }, writingPrompt.node, restorePrompt), field: promptArea };
  const clearProblem = note();
  const writingKeyWarning = banner("warning");
  say(writingKeyWarning, writing?.key_warning ?? "");
  const clearWritingKey = button("Clear saved writing key", () => {
    const input = writingKey.field as HTMLInputElement;
    input.value = "";
    say(clearProblem, "");
    applyWriting(true).then(() => {
      input.placeholder = "Cleared";
      const hadFocus = document.activeElement === clearWritingKey;
      clearWritingKey.hidden = true;
      if (hadFocus) input.focus();
    }, (error: unknown) => {
      say(clearProblem, errorText(error));
    });
  }, "destructive");
  clearWritingKey.hidden = writing?.has_key !== true;
  const writingKeyField = { node: el("div", { class: "stack" }, writingKey.node, clearWritingKey, writingKeyWarning, clearProblem), field: writingKey.field };
  const showPromptState = (): void => {
    const atDefault = promptArea.value.trim() === defaultPrompt.trim();
    // A focused button that becomes disabled drops focus to the body; hand it to the prompt.
    const hadFocus = document.activeElement === restorePrompt;
    restorePrompt.disabled = atDefault;
    if (hadFocus && atDefault) promptArea.focus();
  };
  showPromptState();

  /** Applies the endpoint, key and prompt as one: nothing half-filled is sent. The prompt is kept only when it is not the default, so an unchanged one follows future defaults. */
  function applyWriting(replaceKey = false): Promise<void> {
    const url = writingUrl.field.value;
    const model = writingModel.field.value;
    const key = writingKey.field.value;
    const custom = promptArea.value.trim() !== defaultPrompt.trim();
    const hasOpenings = (settings.writing?.openings ?? []).length > 0;
    const hasAppStyles = (settings.writing?.apps ?? []).length > 0;
    const local = settings.writing?.local === true;
    const noEndpoint = url.trim() === "" && model.trim() === "";
    const removeEndpoint = !local && noEndpoint;
    if ((removeEndpoint && (custom || hasOpenings || hasAppStyles || key !== "")) || (serverDraft && replaceKey && noEndpoint)) {
      return Promise.reject(new Error("Set the address and the model of the writing endpoint first."));
    }
    if ((serverDraft || !local) && (url.trim() === "") !== (model.trim() === "")) {
      return Promise.reject(new Error("The address and the model of the writing endpoint go together: fill in both."));
    }
    return apply((next) => {
      if (removeEndpoint) {
        if (next.writing !== null) next.writing = localFormattingOnly(next.writing);
        return;
      }
      const endpoint: WritingSettings = { ...next.writing, ...(url.trim() !== "" || model.trim() !== "" ? { url, model } : {}), ...(replaceKey ? { api_key: key } : {}) };
      if (serverDraft && url.trim() !== "" && model.trim() !== "") endpoint.local = false;
      if (custom) endpoint.prompt = promptArea.value;
      else delete endpoint.prompt;
      next.writing = endpoint;
    }).then(() => {
      writingUrl.acknowledge(settings.writing?.url ?? "");
      writingModel.acknowledge(settings.writing?.model ?? "");
      say(writingKeyWarning, settings.writing?.key_warning ?? "");
      writingDetails.firstElementChild?.replaceChildren(writingSummary());
      if (settings.writing?.url) serverDraft = false;
      syncCleanup();
      syncChatSource();
    });
  }

  const removeButtons = (list: HTMLElement): HTMLButtonElement[] => Array.from(list.querySelectorAll<HTMLButtonElement>('button[aria-label^="Remove"]'));
  const openingsList = el("div", { class: "stack wide" });
  const openingProblem = note();
  const openingPhrase = controls.draftText("", () => undefined, { label: "New opening phrase", placeholder: "Write me an email" });

  function setOpenings(change: (openings: WritingOpening[]) => WritingOpening[], rebuild = true): Promise<void> {
    say(openingProblem, "");
    return apply((next) => {
      if (next.writing === null) throw new Error("Set the writing endpoint first: the address and the model.");
      const openings = change(next.writing.openings ?? []);
      if (openings.length > 0) next.writing.openings = openings;
      else delete next.writing.openings;
    }).then(() => {
      if (rebuild) renderOpenings();
    });
  }

  function renderOpenings(): void {
    const openings = settings.writing?.openings ?? [];
    const focused = removeButtons(openingsList).findIndex((node) => node === document.activeElement);
    openingsList.replaceChildren(
      ...openings.map((opening) => {
        const prompt = controls.text(opening.prompt, (value) =>
          setOpenings((known) => known.map((other) => (other.phrase === opening.phrase ? { ...other, prompt: value } : other)), false),
        { rows: 5, label: `Prompt for “${opening.phrase}”` });
        const remove = button("Remove", () => {
          void setOpenings((known) => known.filter((other) => other.phrase !== opening.phrase)).catch((error: unknown) => {
            say(openingProblem, errorText(error));
          });
        }, "destructive");
        remove.setAttribute("aria-label", `Remove “${opening.phrase}”`);
        return el("div", { class: "stack wide" }, el("div", { class: "trow" }, el("span", { class: "phrase" }, `“${opening.phrase}”`), remove), prompt.node);
      }),
    );
    if (focused !== -1) focusAfterRemoval(removeButtons(openingsList), focused, openingPhrase.field);
  }
  renderOpenings();

  const addOpening = button("Add", () => {
    const input = openingPhrase.field as HTMLInputElement;
    const phrase = openingWords(input.value);
    if (phrase === "") {
      say(openingProblem, "Type the phrase to add first.");
      return;
    }
    const openings = settings.writing?.openings ?? [];
    if (openings.some((known) => known.phrase === phrase)) {
      say(openingProblem, `“${phrase}” is already in the list.`);
      return;
    }
    const prompt = promptArea.value;
    void setOpenings((known) => [...known, { phrase, prompt }]).then(() => {
      if (!(settings.writing?.openings ?? []).some((known) => known.phrase === phrase)) return;
      input.value = "";
      input.focus();
    }, (error: unknown) => {
      say(openingProblem, errorText(error));
    });
  });
  const openingsField = el(
    "div",
    { class: "stack wide" },
    openingsList,
    el("div", { class: "trow add phrase-add" }, openingPhrase.node, addOpening),
    openingProblem,
  );

  const appStylesList = el("div", { class: "stack wide" });
  const appStyleProblem = note();
  const appStylesField = el("div", { class: "stack wide" }, appStylesList, appStyleProblem);

  function setAppStyles(change: (apps: WritingAppStyle[]) => WritingAppStyle[], rebuild = true): Promise<void> {
    say(appStyleProblem, "");
    return apply((next) => {
      if (next.writing === null) throw new Error("Set the writing endpoint first: the address and the model.");
      const apps = change(next.writing.apps ?? []);
      if (apps.length > 0) next.writing.apps = apps;
      else delete next.writing.apps;
    }).then(() => {
      if (rebuild) renderAppStyles();
    });
  }

  function renderAppStyles(): void {
    const focused = removeButtons(appStylesList).findIndex((node) => node === document.activeElement);
    appStylesList.replaceChildren(...(settings.writing?.apps ?? []).map((style, index) => {
      if (context.appStylesUnavailable !== null) {
        const prompt = el("textarea", { rows: "4", readonly: "", "aria-label": `Prompt for app “${style.app}”` });
        prompt.defaultValue = style.prompt;
        return el("div", { class: "stack wide", "data-entry": "" }, el("div", { class: "trow server" }, el("span", { class: "phrase" }, style.app), el("span", { class: "supporting" }, `Title contains: ${style.title ?? "—"}`)), prompt);
      }
      const update = (change: (app: WritingAppStyle) => WritingAppStyle): Promise<void> =>
        setAppStyles((known) => {
          const found = appStyleIndex(settings.writing?.apps ?? [], index, known);
          if (found === null) throw droppedTextError("app styles");
          return known.map((other, at) => at === found ? change(other) : other);
        }, false).catch((error: unknown) => {
          say(appStyleProblem, errorText(error));
          throw error;
        });
      const app = controls.text(style.app, (value) => update((other) => ({ ...other, app: value.trim() })), { label: `App for “${style.app}”` });
      const title = controls.text(style.title ?? "", (value) => update((other) => {
        const next = { ...other };
        if (value.trim() === "") delete next.title;
        else next.title = value.trim();
        return next;
      }), { label: `Title contains for “${style.app}”`, placeholder: "—" });
      const prompt = controls.text(style.prompt, (value) => update((other) => ({ ...other, prompt: value })), { rows: 4, label: `Prompt for app “${style.app}”` });
      const remove = button("Remove", () => {
        void setAppStyles((known) => known.filter((_, at) => at !== index)).catch((error: unknown) => {
          say(appStyleProblem, errorText(error));
        });
      }, "destructive");
      remove.setAttribute("aria-label", `Remove app style for “${style.app}”`);
      return el("div", { class: "stack wide", "data-entry": "" }, el("div", { class: "trow kind-add" }, miniField("App", app), miniField("Title contains (optional)", title), remove), miniField("Prompt", prompt));
    }));
    if (focused !== -1) focusAfterRemoval(removeButtons(appStylesList), focused, byName);
  }
  renderAppStyles();

  const newApp = controls.draftText("", () => undefined, { label: "New app", placeholder: "Slack.exe or firefox" });
  const newTitle = controls.draftText("", () => undefined, { label: "New title contains (optional)", placeholder: "Any window title" });
  const appInput = newApp.field as HTMLInputElement;
  const titleInput = newTitle.field as HTMLInputElement;
  const add = button("Add", () => {
    const app = appInput.value.trim();
    if (app === "") {
      say(appStyleProblem, "Type the app name to add first.");
      return;
    }
    const title = titleInput.value.trim();
    void setAppStyles((known) => [...known, { app, ...(title === "" ? {} : { title }), prompt: promptArea.value }]).then(() => {
      appInput.value = "";
      titleInput.value = "";
      addRow.hidden = true;
      byName.focus();
    }, (error: unknown) => {
      say(appStyleProblem, errorText(error));
    });
  });
  const addRow = el("div", { class: "trow kind-add", hidden: true }, miniField("App", newApp), miniField("Title contains (optional)", newTitle), add);
  const byName = button("Add by name", () => {
    say(appStyleProblem, "");
    appInput.value = "";
    titleInput.value = "";
    addRow.hidden = false;
    appInput.focus();
  }, "quiet");
  const currentApp = button("Add the app you're in now", () => {
    say(appStyleProblem, "");
    void backend.getCurrentApp().then((current) => {
      if (current === null) {
        say(appStyleProblem, "Thalvi doesn't know which app you were in yet. Choose Add by name, or write into the app once and try again.");
        return;
      }
      appInput.value = current.app;
      titleInput.value = current.title;
      addRow.hidden = false;
      titleInput.focus();
    }, (error: unknown) => {
      say(appStyleProblem, errorText(error));
    });
  }, "quiet");
  if (context.appStylesUnavailable !== null) {
    appStylesField.prepend(unavailable({ kind: "unavailable", reason: context.appStylesUnavailable, line: null }));
  } else {
    appStylesField.insertBefore(el("div", { class: "trow kind-add" }, currentApp, byName), appStyleProblem);
    appStylesField.insertBefore(addRow, appStyleProblem);
  }

  const words = wordListTable(context);
  context.live.words = words.render;
  const wordProblem = note();
  words.node.append(wordProblem);
  const learned = learning(context);
  words.node.insertBefore(learned.suggestions, words.node.querySelector(".word-add"));
  const wordListHint = "Names and terms, added one at a time.";
  const wordRow = row("Word list", wordListHint, words.node);
  const wordHint = wordRow.querySelector(".what small");
  let wordListRequest = 0;
  const cantUse = (name: string): string => {
    const named = `${name} can't use the word list`;
    return named.length <= HINT_BUDGET ? named : "This recognizer can't use the word list";
  };
  function checkWordList(): void {
    const request = (wordListRequest += 1);
    const active = activeLive();
    say(wordProblem, "");
    if (active?.kind === "open_ai") {
      const named = `${active.name} uses this word list.`;
      if (wordHint) wordHint.textContent = named.length <= HINT_BUDGET ? named : "This recognizer uses this word list.";
      words.enable(true);
      return;
    }
    if (wordHint) wordHint.textContent = wordListHint;
    if (active === undefined || active.kind !== "realtime") {
      words.enable(true);
      return;
    }
    backend.wordListSupport(active).then(
      (supported) => {
        if (request !== wordListRequest) return;
        if (wordHint) wordHint.textContent = supported ? wordListHint : cantUse(active.name);
        words.enable(true);
      },
      (error: unknown) => {
        if (request !== wordListRequest) return;
        words.enable(false);
        say(wordProblem, errorText(error));
      },
    );
  }
  render();
  checkWordList();

  const writingUnset = (writing?.url ?? "").trim() === "" || (writing?.model ?? "").trim() === "";
  const writingSummary = (): string => {
    const { url = "", model = "", has_key = false } = settings.writing ?? {};
    return ["Server address, model & key", url, model, has_key ? "key set" : "", unencrypted(url) === "" ? "" : "not encrypted"]
      .filter((part) => part !== "").join(" · ");
  };
  const writingDetails = details(
    "chat/writing/endpoint",
    writingSummary(),
    [
      row("Writing endpoint address", "Send writing requests to this server address.", writingUrlField),
      row("Model on this server", "Choose which writing model the server uses.", writingModel),
      row("Writing API key", ["The API key the writing server requires.", "Blank keeps the saved key."], writingKeyField),
    ],
    { open: writingUnset, invalid: writingUnset },
  );
  manualRows.push(writingDetails);
  syncChatSource();
  const writingSetup = button("Writing model setup", () => {
    context.open("providers");
    if (settings.writing?.local === true) {
      source.field.focus();
      return;
    }
    writingDetails.open = true;
    writingUrl.field.focus();
  }, "quiet");
  const formattingSetup = button("Spoken formatting setup", () => {
    context.open("formatting");
    spokenFormatting.field.focus();
  }, "quiet");
  const openingSetup = button("Opening phrase setup", () => {
    context.open("chat");
    openingPhrase.field.focus();
  }, "quiet");
  return {
    openingSetup: el("div", { class: "trow settings-jump" }, openingSetup),
    openings: row("Opening phrase prompts", "Say “email me” to use its own writing rules.", openingsField),
    formatting: [
      row("Spoken formatting", "Line breaks, say “new line” or “new paragraph”.", spokenFormatting),
      row("Spoken punctuation & symbols", "Types symbols for “comma”, “period”, “at sign”.", spokenSymbols),
      row("Write numbers as digits", "“Fifteen” comes out as digits, “15”.", numbers),
    ],
    recognition: {
      recognizer: [head, el("div", { class: "recognizer-status" }, nextDictation, summaryActions), choiceList, addDeviceRow, addRecognizer],
      words: wordRow,
      replacements: row("Replacements", "Fix words after recognition.", replacementsTable(context)),
      learning: learned.switchRow,
    },
    speechServers: [
      serverSelection,
      serverList,
      el("div", { class: "trow add-recognizer", "data-label": "add a speech server · add a recognizer · speech servers" },
        addServer, el("span", { class: "settings-jump" }, chooseRecognizer)),
      serverApplied,
    ],
    chat: {
      source: [row("Local or server", ["Run writing on this computer", "or a hosted service."], source, sourceNote)],
      localRuntime: [localRuntime],
      localModel: [localModel],
      endpoint: manualRows,
      setup: [el("div", { class: "writing-setup" }, cleanupWhy, el("div", { class: "trow settings-jump" }, writingSetup))],
      style: [row("Dictation style", ["Tone: As said, Polished, Casual or Notes.", "Shapes the pasted text; works offline."], dictationStyle)],
      formattingSetup: [el("div", { class: "trow settings-jump" }, formattingSetup)],
      cleanup: [
        row(
          "Clean up dictation",
          "Tidies each dictation; cutting “um” is one fix.",
          cleanup,
        ),
      ],
      prompt: [details("chat/writing/prompt", "Edit writing prompt", [
        row("Writing prompt", "Standing rules the rewriter follows each time.", writingPromptField),
      ])],
      appStyles: [
        row(
          "App styles",
          "A prompt for the app you write into.",
          appStylesField,
        ),
      ],
    },
  };
}

function openMicrophoneName(audio: AudioStatus): string {
  if (audio.active === null) return "None — no microphone is open";
  if (audio.selected === null) return `System default (${audio.active})`;
  return audio.active;
}

function microphone({ settings, backend, controls, microphones, live, audio, apply }: PageContext): { banners: HTMLElement[]; listening: HTMLElement[]; active: HTMLElement[]; level: HTMLElement[]; device: HTMLElement[] } {
  const names = Array.isArray(microphones) ? microphones : [];
  const chosen = settings.microphone;
  const options: (readonly [string, string])[] = [
    ["", "System default"],
    ...names.map((name) => [name, name] as const),
  ];
  if (chosen !== null && !names.includes(chosen)) options.push([chosen, `${chosen} (not found)`]);
  const picker = controls.select(options, chosen ?? "", (value) =>
    apply((next) => {
      next.microphone = value === "" ? null : value;
    }),
  );
  const active = el("output", { class: "badge" }, "");
  const refused = note();
  const showAudio = (next: AudioStatus): void => {
    active.textContent = openMicrophoneName(next);
    active.dataset["on"] = String(next.active !== null);
    active.dataset["state"] = next.active !== null ? "open" : next.paused ? "paused" : "missing";
    say(
      refused,
      next.problem === null ? "" : `${next.problem}${next.active === null ? "" : ` ${next.active} is open instead.`}`,
    );
  };
  showAudio(audio);
  live.audio = showAudio;
  const chosenDevice = row("Microphone", Array.isArray(microphones) ? "Opens now, or after the capture that is running." : null, {
    node: el("div", { class: "stack wide" }, el("div", { class: "trow pick" }, picker.node)),
    field: picker.field,
  });
  const meter = el("b");
  const meterNode = el("span", { class: "meter", role: "meter", "aria-valuemin": "0", "aria-valuemax": "1", "aria-valuenow": "0" }, meter);
  live.level = (level) => {
    const shown = Math.min(1, Math.max(0, level)).toFixed(3);
    meter.style.transform = `scaleX(${shown})`;
    meterNode.setAttribute("aria-valuenow", shown);
  };
  const listening = controls.bareToggle(true);
  const listeningInput = listening.field as HTMLInputElement;
  const problem = note();
  listeningInput.addEventListener("change", () => {
    say(problem, "");
    const wanted = listeningInput.checked;
    backend.setListening(wanted).catch((error: unknown) => {
      listeningInput.checked = !wanted;
      say(problem, errorText(error));
    });
  });
  live.listening = (on) => {
    listeningInput.checked = on;
  };
  return {
    banners: [
      ...(Array.isArray(microphones) ? [] : [banner("error", `Microphones could not be listed: ${microphones.error}`)]),
      refused,
      problem,
    ],
    listening: [
      row("Listening", "Turns the microphone on or off now.", {
        node: listening.node,
        field: listeningInput,
      }),
    ],
    active: [
      row("Active microphone", "The device actually open now.", {
        node: active,
        field: el("span", { id: uid("f") }),
      }),
    ],
    level: [
      row("Level", "Moves while Thalvi is listening or capturing.", {
        node: meterNode,
        field: el("span", { id: uid("f") }),
      }),
    ],
    device: [chosenDevice],
  };
}

function overlay({ settings, controls, apply }: PageContext): { show: HTMLElement[]; draft: HTMLElement[] } {
  return {
    show: [
      row("Show the overlay", ["Shows the floating indicator while dictating.", "Submit still shows its preview."],
        controls.toggle(settings.overlay.show, (value) =>
          apply((next) => {
            next.overlay.show = value;
          }), true)),
    ],
    draft: [
      row("Show the draft", "The text so far, under the pill.",
        controls.toggle(settings.overlay.draft, (value) =>
          apply((next) => {
            next.overlay.draft = value;
          }), true)),
    ],
  };
}

function look(context: PageContext): HTMLElement[] {
  const { settings, controls, apply, showLook } = context;
  const applied = el("small", { class: "applied", role: "status" });
  const problem = note();
  const picker = lookPicker(settings.look, (next) => {
    applied.textContent = "";
    say(problem, "");
    showLook(next);
    apply((draft) => {
      draft.look = next;
    }).then(
      () => {
        applied.textContent = controls.confirmation(true);
      },
      (error: unknown) => {
        say(problem, errorText(error));
        showLook(settings.look);
        for (const input of picker.querySelectorAll<HTMLInputElement>("input")) input.checked = input.value === settings.look;
      },
    );
  });
  return [
    row("Look", "How the overlay and this window look.",
      el("div", { class: "stack wide" }, picker, applied, problem)),
    row("Theme", "System, light or dark for Plain and Neon.",
      controls.select<Settings["color_scheme"]>(
        [["system", "System"], ["light", "Light"], ["dark", "Dark"]],
        settings.color_scheme,
        (value) => apply((next) => {
          next.color_scheme = value;
        }),
        undefined,
        true,
      )),
  ];
}

function sounds({ settings, controls, apply }: PageContext): Record<keyof Settings["cues"], HTMLElement> {
  const sound = (key: keyof Settings["cues"], label: string, hint: string): HTMLElement =>
    row(`${label} sound`, hint, controls.toggle(settings.cues[key], (value) =>
      apply((next) => {
        next.cues[key] = value;
      })));
  return {
    wake: sound("wake", "Wake", "Thalvi heard the wake phrase and is listening."),
    provisional: sound("provisional", "Ending heard", "An ending phrase was heard; the countdown began."),
    cancelled: sound("cancelled", "Cancelled", "The capture was cancelled."),
    accepted: sound("accepted", "Accepted", "Plays after Thalvi delivers a dictation."),
    error: sound("error", "Error", "Something failed."),
  };
}

function appsTable({ settings, controls, apply }: PageContext, onApps: () => void): HTMLElement {
  const list = el("div", { class: "cards" });
  const problem = note();
  const name = controls.draftText("", () => undefined, { label: "New app name", placeholder: "App name" });

  function change(edit: (apps: Record<string, AppSettings>) => void): Promise<boolean> {
    say(problem, "");
    return apply((next) => {
      edit(next.apps);
    }).then(
      () => {
        render();
        onApps();
        return true;
      },
      (error: unknown) => {
        say(problem, errorText(error));
        return false;
      },
    );
  }

  let removes: [string, HTMLButtonElement][] = [];

  function render(): void {
    const removed = removes.findIndex(([appName, node]) => node === document.activeElement && !(appName in settings.apps));
    removes = [];
    list.replaceChildren(
      ...Object.entries(settings.apps).map(([appName, app]) => {
        const remove = button("Remove", () => {
          void change((apps) => {
            Reflect.deleteProperty(apps, appName);
          });
        }, "destructive");
        remove.setAttribute("aria-label", `Remove ${appName}`);
        removes.push([appName, remove]);
        const edit = (label: string, values: readonly string[], key: "classes" | "executables" | "input_keys"): HTMLElement =>
          miniField(label, controls.text(listText(values), (value) =>
            apply((next) => {
              const entry = next.apps[appName];
              if (entry) entry[key] = parseList(value);
            }), { label: `${label} of ${appName}` }));
        const fields = [
          edit("Window classes", app.classes, "classes"),
          edit("Executables", app.executables, "executables"),
          edit("Keys pressed after focusing", app.input_keys, "input_keys"),
        ];
        const where = [...app.classes, ...app.executables].filter((part) => part !== "").join(", ");
        return el(
          "fieldset",
          { class: "card" },
          el("legend", {}, appName),
          details(
            `commands/apps/${appName}/match`,
            `Details · ${appName}${where === "" ? "" : ` · ${where}`}`,
            fields,
          ),
          remove,
        );
      }),
    );
    if (removed !== -1) focusAfterRemoval(removes.map(([, node]) => node), removed, add);
  }
  const add = button("Add app", () => {
    const input = name.field as HTMLInputElement;
    input.focus();
    const appName = input.value.trim();
    if (appName === "") {
      say(problem, "Type the app's name first.");
      return;
    }
    if (appName in settings.apps) {
      say(problem, `An app named ${appName} already exists.`);
      return;
    }
    void change((apps) => {
      apps[appName] = { classes: [], executables: [], input_keys: [] };
    }).then((applied) => {
      if (applied) input.value = "";
    });
  });
  render();
  return el("div", { class: "stack wide" }, list, el("div", { class: "trow add" }, name.node, add), problem);
}

function scriptsTable({ settings, controls, apply }: PageContext, appNames: HTMLElement): HTMLElement {
  const list = el("div", { class: "cards" });
  const problem = note();

  function change(edit: (scripts: ScriptSettings[]) => void, removed: number | null = null): Promise<boolean> {
    say(problem, "");
    return apply((next) => {
      edit(next.scripts);
    }).then(
      () => {
        render(removed);
        return true;
      },
      (error: unknown) => {
        say(problem, errorText(error));
        return false;
      },
    );
  }

  let removes: HTMLButtonElement[] = [];

  /** Rebuilds the list; a focused Remove keeps its script's focus, or passes it on when its script was `removed`. */
  function render(removed: number | null = null): void {
    const focused = removes.findIndex((node) => node === document.activeElement);
    removes = [];
    list.replaceChildren(
      ...settings.scripts.map((script, index) => {
        const remove = button("Remove", () => {
          void change((scripts) => {
            scripts.splice(index, 1);
          }, index);
        }, "destructive");
        remove.setAttribute("aria-label", `Remove script ${String(index + 1)}`);
        removes.push(remove);
        const edit = <T>(apply_: (script: ScriptSettings, value: T) => void) => (value: T): Promise<void> =>
          apply((next) => {
            const at = scriptIndex(settings.scripts, index, next.scripts);
            if (at === null) throw droppedTextError("scripts");
            const found = next.scripts[at];
            if (found) apply_(found, value);
          });
        return el(
          "div",
          { class: "card", "data-entry": "" },
          miniField("Phrase", controls.text(script.phrase, edit((found, value) => { found.phrase = value; }), { label: `Phrase of script ${String(index + 1)}` })),
          miniField("Action", controls.select(SCRIPT_ACTIONS, script.action, edit((found: ScriptSettings, value: ScriptActionKind) => { found.action = value; }), `Action of script ${String(index + 1)}`)),
          miniField("Destination", controls.text(script.destination, edit((found, value) => { found.destination = value; }), { list: appNames.id, label: `Destination of script ${String(index + 1)}` })),
          details(
            `commands/scripts/${String(index)}/label`,
            `Details${script.label ? ` · ${script.label}` : ""}`,
            [miniField("Label", controls.text(script.label ?? "", edit((found, value) => { found.label = value === "" ? null : value; }), { label: `Label of script ${String(index + 1)}` }))],
          ),
          remove,
        );
      }),
    );
    if (focused === -1) return;
    if (focused === removed) focusAfterRemoval(removes, focused, phrase.field);
    else removes[removed !== null && focused > removed ? focused - 1 : focused]?.focus();
  }
  render();

  let action: ScriptActionKind = "open_url";
  const phrase = controls.draftText("", () => undefined, { label: "New script phrase", placeholder: "Phrase" });
  const kind = controls.draftSelect(SCRIPT_ACTIONS, action, (value) => {
    action = value;
  }, "New script action");
  const destination = controls.draftText("", () => undefined, { list: appNames.id, label: "New script destination", placeholder: "Destination" });
  const add = button("Add script", () => {
    const phraseInput = phrase.field as HTMLInputElement;
    const destinationInput = destination.field as HTMLInputElement;
    phraseInput.focus();
    const entry: ScriptSettings = { phrase: phraseInput.value, action, destination: destinationInput.value, label: null };
    if (entry.phrase.trim() === "" || entry.destination.trim() === "") {
      say(problem, "Type the phrase and the destination first.");
      return;
    }
    void change((scripts) => {
      scripts.push(entry);
    }).then((applied) => {
      if (!applied) return;
      phraseInput.value = "";
      destinationInput.value = "";
    });
  });
  return el(
    "div",
    { class: "stack wide" },
    list,
    el("div", { class: "trow add" }, phrase.node, kind.node, destination.node, add),
    problem,
  );
}

function tasks(context: PageContext): { appNames: HTMLDataListElement; apps: HTMLElement; scripts: HTMLElement } {
  const appNames = el("datalist", { id: uid("apps") });
  const refresh = (): void => {
    appNames.replaceChildren(...Object.keys(context.settings.apps).map((name) => el("option", { value: name })));
  };
  refresh();
  return {
    appNames,
    apps: row("Apps", "Windows a script can focus.", appsTable(context, refresh)),
    scripts: row("Scripts", "Say “do that” after a phrase to run it.", scriptsTable(context, appNames)),
  };
}

function limits({ settings, controls, apply }: PageContext): HTMLElement[] {
  const limits = settings.capture_limits;
  return [
    details(
      "listening/capture-limits/limits",
      `Details${changedSummary([["silence", limits.idle, 60], ["stop after", limits.max, 300]])}`,
      [
        row("Stop after silence", "No words for this long ends it, 10 to 600 s.",
          controls.number(limits.idle, { min: 10, max: 600, step: 1, unit: "s" }, (value) =>
            apply((next) => {
              next.capture_limits.idle = value;
            }))),
        row("Stop after", "This long stops any capture, 60 to 3600 s.",
          controls.number(limits.max, { min: 60, max: 3600, step: 1, unit: "s" }, (value) =>
            apply((next) => {
              next.capture_limits.max = value;
            }))),
      ],
    ),
  ];
}

interface SwitchOps {
  read: () => Promise<SwitchState>;
  set: (on: boolean) => Promise<void>;
  copy?: () => Promise<void>;
}

/** A switch that takes effect at once, shows the OS's state, and re-reads it after a failure; or the reason there is none. */
function switchRow(label: string, hint: string, shown: SwitchRead, controls: Controls, ops: SwitchOps): HTMLElement {
  if (shown.kind === "unavailable") return row(label, hint, unavailable(shown, ops.copy));
  const toggle = controls.bareToggle(shown.kind === "available" && shown.on);
  const input = toggle.field as HTMLInputElement;
  const problem = note();
  const applied = el("small", { class: "applied", role: "status" });
  if (shown.kind === "unreadable") {
    input.disabled = true;
    say(problem, shown.message);
  } else {
    say(problem, shown.problem ?? "");
  }
  // Cancelling the click also puts the checkedness back, so no `change` follows.
  input.addEventListener("click", (event) => {
    if (input.getAttribute("aria-disabled") === "true") event.preventDefault();
  });
  input.addEventListener("change", () => {
    say(problem, "");
    applied.textContent = "";
    const wanted = input.checked;
    busy(input, true);
    ops
      .set(wanted)
      .then(() => {
        applied.textContent = controls.confirmation();
      })
      .catch(async (error: unknown) => {
        say(problem, errorText(error));
        input.checked = await ops
          .read()
          .then((state) => state.kind === "available" && state.on)
          .catch(() => !wanted);
      })
      .finally(() => {
        busy(input, false);
      });
  });
  return row(label, hint, { node: el("span", { class: "stack" }, toggle.node, applied, problem), field: input });
}

function unavailable({ reason, line }: Extract<SwitchState, { kind: "unavailable" }>, copy?: () => Promise<void>): HTMLElement {
  const node = el("span", { class: "stack wide" }, el("p", { class: "note ok" }, reason));
  if (line !== null && copy) {
    const problem = note();
    const copyButton = button("Copy", () => {
      say(problem, "");
      copy()
        .then(() => {
          copyButton.textContent = "Copied";
        })
        .catch((error: unknown) => {
          say(problem, errorText(error));
        });
    });
    node.append(el("code", { class: "line" }, line), copyButton, problem);
  }
  return node;
}

function startup({ backend, controls, startAtLogin, menuEntry }: PageContext, build: Promise<BuildInfo>): HTMLElement[] {
  const login = switchRow(
    "Start Thalvi when I log in",
    "Starts the voice app at login.",
    startAtLogin,
    controls,
    { read: () => backend.getStartAtLogin(), set: (on) => backend.setStartAtLogin(on), copy: () => backend.copyLoginLine() },
  );
  const menu = switchRow(
    "Show Thalvi in the app menu",
    "Starts Thalvi from your desktop's app menu.",
    menuEntry,
    controls,
    { read: () => backend.getMenuEntry(), set: (on) => backend.setMenuEntry(on) },
  );
  const notice = banner("info");
  if (startAtLogin.kind === "unavailable" && startAtLogin.line === null && menuEntry.kind === "unavailable" && menuEntry.line === null) {
    void build.then((info) => {
      if (info.test === null) return;
      say(notice, "Use your usual build to change login and app menu settings.");
      for (const setting of [login, menu]) {
        const control = setting.querySelector<HTMLElement>(".ctl");
        if (control !== null) control.hidden = true;
      }
    }, () => undefined);
  }
  return [notice, login, menu];
}

function recordings({ settings, backend, controls, apply }: PageContext): Record<keyof Settings["recordings"] | "folder", HTMLElement> {
  const problem = note();
  const open = button("Open folder", () => {
    say(problem, "");
    backend.openRecordings().catch((error: unknown) => {
      say(problem, errorText(error));
    });
  });
  const recording = (kind: keyof Settings["recordings"], label: string, hint: string): HTMLElement =>
    row(`${label} recording`, hint,
      controls.toggle(settings.recordings[kind], (value) =>
        apply((next) => {
          next.recordings[kind] = value;
        })));
  return {
    metrics: recording("metrics", "Metrics", "Stats on when and how you dictate; kept locally."),
    text: recording("text", "Text", "One diagnostic transcript file per dictation."),
    audio: recording("audio", "Audio", "What the microphone heard during a capture."),
    folder: row("Recordings folder", ["Open the folder with saved audio and text.", "Everything is stored on this computer."], {
      node: el("span", { class: "stack" }, open, problem),
      field: open,
    }),
  };
}

function entryCard(entry: HistoryEntry, remove: () => void, copyText: (text: string) => Promise<void>): [HTMLElement, HTMLButtonElement] {
  const when = new Date(entry.timestamp_ms);
  const time = el("time", { datetime: when.toISOString() }, WHEN.format(when));
  const header = el("header", {}, time);
  const target = entry.route === "control" ? "Control" : entry.target;
  if (target !== null) header.append(el("span", { class: "target" }, target));
  header.append(el("span", { class: "outcome" }, OUTCOMES[entry.outcome]));
  if (entry.length_stop === true) header.append(el("span", { class: "badge cut-short" }, "Cut short"));
  const result = el("p", { class: "note", role: "status", hidden: true });
  const body = entry.corrected ?? entry.text;
  const copy = button("Copy", () => {
    copyText(body).then(
      () => {
        result.className = "note ok";
        say(result, "Copied to the clipboard.");
      },
      (error: unknown) => {
        result.className = "note";
        say(result, errorText(error));
      },
    );
  }, "quiet");
  copy.setAttribute("aria-label", `Copy the entry from ${time.textContent}`);
  const [deleting, del] = confirmed("Delete", DELETE_QUESTION, "Yes, delete", "Keep", remove, `Delete the entry from ${time.textContent}`);
  const kept = entry.corrected === undefined ? [] : [el("p", { class: "corrected" }, `Heard: ${entry.text}`)];
  return [el("article", { class: "entry", "data-outcome": entry.outcome }, header, el("p", {}, body), ...kept, result, el("span", { class: "trow" }, copy, deleting)), del];
}

const DELETE_QUESTION = "Delete this dictation and its recording? This cannot be undone.";

/** A button that asks before it acts: it is replaced by the question and a yes and a no. Returns the whole and the button. */
function confirmed(label: string, question: string, yes: string, no: string, act: () => void, askLabel?: string): [HTMLElement, HTMLButtonElement] {
  const ask = button(label, () => {
    ask.hidden = true;
    sure.hidden = false;
    keep.focus();
  }, "destructive");
  const close = (): void => {
    sure.hidden = true;
    ask.hidden = false;
    ask.focus();
  };
  if (askLabel) ask.setAttribute("aria-label", askLabel);
  const keep = button(no, close, "quiet");
  const sure = el("span", { class: "trow", role: "group", "aria-label": question, hidden: true }, question, button(yes, () => {
    close();
    act();
  }, "destructive confirm"), keep);
  return [el("span", { class: "stack" }, ask, sure), ask];
}

/** The text a draft starts with: the cleanup until its own text was edited. */
function startingText(draft: Draft): string {
  return draft.corrected !== null && draft.text === draft.original ? draft.corrected : draft.text;
}

/** The last dictation: editable, with Copy, Reset and Delete. Editing sends and copies nothing. `deleted` runs once its history entry is gone too. */
function lastDictation({ backend, live }: PageContext, deleted: () => void): { row: HTMLElement[]; refresh: () => void } {
  let current: Draft | null = null;
  const empty = el("p", { class: "note ok", tabindex: "-1" }, "Nothing to recover yet. The last dictation appears here, also when it failed or you cancelled it.");
  const outcome = el("p", { class: "note ok" });
  const newer = banner("warning");
  newer.textContent = "A newer dictation is waiting. Delete this one to see it.";
  const text = el("textarea", { rows: "4", spellcheck: "false", "aria-label": "Last dictation text" });
  const heardLine = el("p", { class: "note ok", hidden: true });
  const beforeCleanupLine = el("p", { class: "note ok", hidden: true });
  const done = el("p", { class: "note ok", role: "status", hidden: true });
  const problem = note();
  const copy = button("Copy text", () => {
    say(problem, "");
    backend.copyText(text.value).then(
      () => {
        say(done, "Copied to the clipboard.");
      },
      (error: unknown) => {
        say(done, "");
        say(problem, errorText(error));
      },
    );
  });
  const reset = button("Reset to original", () => {
    if (current === null) return;
    text.value = current.corrected ?? current.original;
    sync();
    text.focus();
    saveEdit();
  }, "quiet");
  const useBeforeCleanup = button("Use before cleanup", () => {
    const raw = current?.raw ?? null;
    if (raw === null) return;
    text.value = raw;
    sync();
    text.focus();
    saveEdit();
  }, "quiet");
  const [remove] = confirmed("Delete", DELETE_QUESTION, "Yes, delete", "Keep", () => {
    if (current === null) return;
    say(problem, "");
    say(done, "");
    backend.deleteDraft(current.id).then(() => {
      refresh();
      deleted();
    }, (error: unknown) => {
      say(problem, errorText(error));
    });
  }, "Delete the last dictation");
  const editor = el("div", { class: "stack wide", hidden: true }, newer, outcome, text, heardLine, beforeCleanupLine, el("span", { class: "trow" }, copy, reset, useBeforeCleanup, remove), done);

  function saveEdit(): void {
    latestRefresh += 1;
    backend.editDraft(text.value).catch((error: unknown) => {
      say(problem, errorText(error));
    });
  }
  function sync(): void {
    if (current === null) return;
    copy.disabled = text.value.trim() === "";
    reset.disabled = text.value === (current.corrected ?? current.original);
    useBeforeCleanup.disabled = current.raw == null || text.value === current.raw;
  }
  function show(next: Draft | null): void {
    if (next?.id !== current?.id) {
      say(done, "");
      say(problem, "");
    }
    const untouched = current !== null && text.value === startingText(current);
    if (next !== null && (next.id !== current?.id || untouched)) text.value = startingText(next);
    current = next;
    const hadFocus = editor.contains(document.activeElement);
    empty.hidden = next !== null;
    editor.hidden = next === null;
    if (next === null) {
      if (hadFocus) empty.focus();
      return;
    }
    outcome.textContent = next.target === null ? DRAFT_OUTCOMES[next.outcome] : `${DRAFT_OUTCOMES[next.outcome]} Meant for ${next.target}.`;
    newer.hidden = !next.newerWaiting;
    heardLine.hidden = next.corrected === null;
    heardLine.textContent = next.corrected === null ? "" : `Heard: ${next.original}`;
    const raw = next.raw ?? null;
    beforeCleanupLine.hidden = raw === null;
    beforeCleanupLine.textContent = raw === null ? "" : `Before cleanup: ${raw}`;
    useBeforeCleanup.hidden = raw === null;
    sync();
  }
  // Bumped by every refresh and edit, so a slow answer never replaces a newer draft or an edit.
  let latestRefresh = 0;
  function refresh(): void {
    const asked = ++latestRefresh;
    backend.getDraft().then(
      (next) => {
        if (asked === latestRefresh) show(next);
      },
      (error: unknown) => {
        if (asked === latestRefresh) say(problem, errorText(error));
      },
    );
  }
  text.addEventListener("input", () => {
    sync();
    saveEdit();
  });
  live.status = (status) => {
    if (!CAPTURE_STATES.includes(status.state)) refresh();
  };
  backend.onLearningChanged(refresh);
  refresh();

  return {
    row: [
      row("Last dictation", ["Edit and copy your most recent text.", "Editing sends nothing."],
        { node: el("div", { class: "stack wide" }, empty, editor, problem), field: text }),
    ],
    refresh,
  };
}

function history(context: PageContext): { last: HTMLElement[]; keep: HTMLElement[]; entries: HTMLElement[]; recent: HTMLElement[]; clear: HTMLElement[] } {
  const { settings, backend, controls, live, apply } = context;
  const last = lastDictation(context, refresh);
  const list = el("div", { class: "entries" });
  const problem = note();
  const nothing = el("p", { class: "note ok", tabindex: "-1" }, "Nothing has been kept yet.");
  let shown: { id: number; card: HTMLElement; del: HTMLButtonElement }[] = [];

  function refresh(): void {
    backend.getHistory().then(
      (entries) => {
        say(problem, "");
        const removed = shown.findIndex(({ id, del }) => del === document.activeElement && !entries.some((entry) => entry.id === id));
        shown = entries.map((entry) => {
          const [card, del] = entryCard(entry, () => { change(backend.deleteHistoryEntry(entry.id)); }, (text) => backend.copyText(text));
          return { id: entry.id, card, del };
        });
        list.replaceChildren(...(shown.length === 0 ? [nothing] : shown.map(({ card }) => card)));
        if (removed !== -1) focusAfterRemoval(shown.map(({ del }) => del), removed, nothing);
      },
      (error: unknown) => {
        say(problem, errorText(error));
        list.replaceChildren();
      },
    );
  }
  function change(done: Promise<void>): void {
    say(problem, "");
    done.then(() => {
      refresh();
      last.refresh();
    }, (error: unknown) => {
      say(problem, errorText(error));
    });
  }
  const before = live.opened;
  live.opened = (id) => {
    before(id);
    if (id === "history") {
      refresh();
      last.refresh();
    }
  };
  backend.onLearningChanged(refresh);
  refresh();

  return {
    last: last.row,
    keep: [
      row("Keep a history", "Keeps a saved log of text and delivery outcomes.",
        controls.toggle(settings.history.enabled, (value) =>
          apply((next) => {
            next.history.enabled = value;
          }))),
    ],
    entries: [
      row("Entries to keep", "The oldest go first past this number, 1 to 1000.",
        controls.number(settings.history.limit, { min: 1, max: 1000, step: 1 }, (value) =>
          apply((next) => {
            next.history.limit = value;
          }))),
    ],
    recent: [
      row("Recent dictations", "Newest first. Delete removes the recording too.", el("div", { class: "stack wide" }, problem, list)),
    ],
    clear: [
      row("Clear history", "Deletes entries, recordings and a damaged file.",
        confirmed("Clear history", "Delete every entry and its recording? This cannot be undone.", "Yes, clear history", "Keep history", () => {
          change(backend.clearHistory());
        })[0]),
    ],
  };
}

function about({ backend }: PageContext, build: Promise<BuildInfo>): HTMLElement[] {
  const version = el("output", { class: "badge" }, "…");
  const testBuild = el("span", { class: "badge build-badge", hidden: true });
  const problem = note();
  backend
    .appVersion()
    .then((value) => {
      version.textContent = value;
    })
    .catch((error: unknown) => {
      version.textContent = errorText(error);
    });
  build.then((info) => {
      if (info.test === null) return;
      const link = el("a", { href: info.test.prUrl, class: "quiet" }, `PR #${String(info.test.pr)}`);
      link.addEventListener("click", (event) => {
        event.preventDefault();
        say(problem, "");
        backend.openBuildPullRequest().catch((error: unknown) => {
          say(problem, errorText(error));
        });
      });
      testBuild.append(document.createTextNode("Test build · "), link, document.createTextNode(` · ${info.test.commit}`));
      testBuild.hidden = false;
    })
    .catch(() => undefined);
  return [
    row("Version", null, { node: el("span", { class: "stack app-version" }, version, testBuild, problem), field: el("span", { id: uid("f") }) }),
  ];
}

const CHANNELS: readonly (readonly [UpdateChannel, string])[] = [
  ["stable", "Stable"],
  ["development", "Development"],
];

/** Whether a version such as `0.2.0-dev.3` is a pre-release; build metadata after `+` does not count. */
function isPrerelease(version: string): boolean {
  return (version.split("+")[0] ?? "").includes("-");
}

/** What the update is doing, in the words the Updates rows show; a failure is told apart from being up to date. */
function updateText(update: UpdateState, version: string): string {
  const phase = update.phase;
  switch (phase.state) {
    case "idle":
      return "Thalvi has not checked for updates yet. It checks by itself shortly after it starts.";
    case "checking":
      return "Checking for updates…";
    case "upToDate":
      return `Thalvi ${version} is up to date.`;
    case "downloading":
      return `Downloading ${phase.version}${phase.percent === null ? "" : ` — ${String(phase.percent)}%`}…`;
    case "ready":
      return `${phase.version} is downloaded. Thalvi installs it and restarts when it is idle: not during a dictation.`;
    case "installing":
      return `Installing ${phase.version}. Thalvi restarts in a moment.`;
    case "failed":
    case "unsupported":
      return phase.message;
  }
}

function updates({ settings, backend, controls, live, apply }: PageContext, build: Promise<BuildInfo>): { banners: HTMLElement[]; channel: HTMLElement[]; check: HTMLElement[] } {
  let installed = "";
  let testBuild: BuildInfo["test"] = null;
  let latest: UpdateState = { phase: { state: "idle" }, notes: null, notice: null };
  const status = el("output", { class: "note ok", role: "status" });
  const notice = el("p", { class: "note ok", role: "status", hidden: true });
  const problem = note();
  const switchNote = el("p", { class: "note ok", hidden: true });
  const testNote = banner("info");
  const updateProblem = banner("error");
  build.then((info) => {
      testBuild = info.test;
      if (testBuild !== null) {
        testNote.append(
          `Test build of PR #${String(testBuild.pr)}. It doesn't update itself. Run `,
          el("code", {}, "try-pr --back"),
          " to return to your usual build.",
        );
        testNote.hidden = false;
      }
      showSwitchNote();
      show(latest);
    })
    .catch(() => undefined);
  const check = button("Check for updates", () => {
    say(problem, "");
    backend.checkForUpdates().catch((error: unknown) => {
      say(problem, errorText(error));
    });
  }, "primary");
  const notes = button("Release notes", () => {
    say(problem, "");
    backend.openReleaseNotes().catch((error: unknown) => {
      say(problem, errorText(error));
    });
  }, "quiet");
  notes.hidden = true;

  function showSwitchNote(): void {
    const stays = testBuild === null && isPrerelease(installed) && settings.update_channel === "stable";
    switchNote.hidden = !stays;
    switchNote.textContent = stays
      ? `You are on the development build ${installed}. On Stable, Thalvi stays on this build until a newer stable release is published.`
      : "";
  }

  function show(next: UpdateState): void {
    latest = next;
    const phase = next.phase;
    const unsupported = phase.state === "unsupported";
    const failed = phase.state === "failed";
    const showingTestNotice = testBuild !== null && (unsupported || phase.state === "idle");
    status.hidden = failed || unsupported || showingTestNotice;
    status.textContent = status.hidden ? "" : updateText(next, installed);
    updateProblem.dataset["tone"] = unsupported ? "warning" : "error";
    updateProblem.setAttribute("role", unsupported ? "status" : "alert");
    say(updateProblem, (failed || unsupported) && !showingTestNotice ? phase.message : "");
    check.textContent = phase.state === "failed" ? "Retry" : "Check for updates";
    check.disabled = phase.state === "unsupported" && testBuild === null;
    busy(check, phase.state === "checking" || phase.state === "downloading" || phase.state === "installing");
    notes.hidden = next.notes === null;
    const told = next.notice !== null && (phase.state === "idle" || phase.state === "upToDate");
    notice.hidden = !told;
    notice.textContent = told ? (next.notice ?? "") : "";
  }

  backend
    .appVersion()
    .then((value) => {
      installed = value;
      showSwitchNote();
      show(latest);
    })
    .catch(() => undefined);
  backend.getUpdateState().then(show, (error: unknown) => {
    say(problem, errorText(error));
  });
  live.update = show;
  show(latest);

  const channel = controls.select(CHANNELS, settings.update_channel, (value) =>
    apply((next) => {
      next.update_channel = value;
    }).then(showSwitchNote),
  );
  return {
    banners: [testNote, updateProblem, problem],
    channel: [
      row("Update channel", "Stable or Development.",
        { node: el("span", { class: "stack" }, channel.node, switchNote), field: channel.field }),
    ],
    check: [
      row("Check for updates", "Checks once a day and installs while idle.",
        { node: el("span", { class: "num" }, check, notes), field: check },
        el("div", { class: "state" }, status, notice)),
    ],
  };
}

/** A group box with an optional heading, or a standalone datalist. */
type LayoutItem = { heading: string | null; rows: readonly (HTMLElement | HTMLElement[])[] } | HTMLDataListElement;

function layoutNodes(items: readonly LayoutItem[]): HTMLElement[] {
  const nodes: HTMLElement[] = [];
  for (const item of items) {
    if (item instanceof HTMLDataListElement) {
      nodes.push(item);
      continue;
    }
    const { heading } = item;
    const rows = item.rows.flat();
    if (rows.length === 0) continue;
    const box = el("div", { class: "grp" });
    if (heading !== null) box.append(el("h2", { "data-group": "" }, heading));
    box.append(el("div", { class: "grp-body" }, ...rows));
    nodes.push(box);
  }
  return nodes;
}

export function buildPages(context: PageContext): Page[] {
  // Recognition and Chat share live state, and builders wrap live handlers in construction order.
  const speechRows = speech(context);
  const mic = microphone(context);
  const wake = wakeSwitch(context);
  const paste = pasteKeysRow(context);
  const wakeHead = wakeHeads(context);
  const keys = keybinds(context);
  const control = desktopControl(context);
  const recorded = audioPaste(context);
  const captureLimits = limits(context);
  const cmds = commands(context);
  const overlayRows = overlay(context);
  const lookRow = look(context);
  const cueRows = sounds(context);
  const hist = history(context);
  const rec = recordings(context);
  const build = context.backend.buildInfo();
  const start = startup(context, build);
  const upd = updates(context, build);
  const aboutRow = about(context, build);

  const PAGES: readonly (readonly [id: string, title: string, summary: string, items: readonly LayoutItem[]])[] = [
    ["listening", "Listening & keys", "Microphone, wake words, keyboard shortcuts, desktop control and capture limits.", [
      { heading: "Right now", rows: [
        mic.banners,
        mic.listening,
        mic.active,
        mic.level,
        mic.device,
      ] },
      { heading: "Wake phrase & activation", rows: [
        wakeHead.model,
        wake,
        wakeHead.threshold,
      ] },
      { heading: "Keys", rows: [
        keys.rows,
        keys.add,
      ] },
      { heading: "Desktop control", rows: [control] },
      { heading: "Recorded audio", rows: [recorded] },
      { heading: "Capture limits", rows: [captureLimits] },
    ]],
    ["recognition", "Speech & spelling", "Choose a speech recognizer and manage words and corrections.", [
      { heading: null, rows: [speechRows.recognition.recognizer] },
      { heading: "Words & corrections", rows: [
        speechRows.recognition.words,
        speechRows.recognition.replacements,
        speechRows.recognition.learning,
      ] },
      { heading: "Memory", rows: [memory(context)] },
    ]],
    ["commands", "Paste & actions", "Ending phrases, paste and send delays, and voice commands.", [
      { heading: null, rows: [cmds.endings] },
      { heading: "Quiet before acting", rows: [cmds.quiet] },
      { heading: "Paste delivery", rows: [paste] },
      cmds.appNames,
      // The row labels name the Apps and Scripts groups.
      { heading: null, rows: [cmds.apps] },
      { heading: null, rows: [cmds.scripts, speechRows.openingSetup] },
    ]],
    ["providers", "Providers", "Set up speech-to-text servers and the model that rewrites your dictation.", [
      { heading: "Speech servers", rows: speechRows.speechServers },
      { heading: "Writing model", rows: [
        speechRows.chat.source,
        speechRows.chat.endpoint,
        speechRows.chat.localRuntime,
        speechRows.chat.localModel,
      ] },
    ]],
    ["chat", "Writing & formatting", "Dictation style and cleanup. Set default and per-app writing prompts.", [
      { heading: "Style & formatting", rows: [
        speechRows.chat.setup,
        speechRows.chat.style,
        speechRows.chat.cleanup,
        speechRows.chat.formattingSetup,
      ] },
      { heading: "Writing rules", rows: [
        speechRows.chat.prompt,
        speechRows.openings,
        speechRows.chat.appStyles,
      ] },
    ]],
    ["formatting", "Spoken formatting", "Turn spoken line breaks, punctuation and numbers into typed text.", [
      { heading: "Typed text", rows: speechRows.formatting },
    ]],
    ["overlay", "Overlay & sounds", "The floating indicator, theme and sound cues.", [
      { heading: "Overlay", rows: [
        overlayRows.show,
        overlayRows.draft,
      ] },
      { heading: "Appearance", rows: [lookRow] },
      { heading: "Sounds", rows: [
        cueRows.wake,
        cueRows.provisional,
        cueRows.cancelled,
        cueRows.accepted,
        cueRows.error,
      ] },
    ]],
    ["history", "History & privacy", "Recover the last dictation and manage history and recordings.", [
      { heading: "Latest draft", rows: [hist.last] },
      { heading: "History retention", rows: [
        hist.keep,
        hist.entries,
      ] },
      { heading: "Saved dictations", rows: [
        hist.recent,
        hist.clear,
      ] },
      { heading: "Diagnostic recordings", rows: [
        rec.metrics,
        rec.text,
        rec.audio,
      ] },
      { heading: null, rows: [rec.folder] },
    ]],
    ["app", "App updates", "Start at login, app menu, updates and version.", [
      { heading: "Startup", rows: start },
      { heading: "Updates", rows: [
        upd.banners,
        upd.channel,
        upd.check,
      ] },
      { heading: "About", rows: [aboutRow] },
    ]],
  ];

  return PAGES.map(([id, title, summary, items]) => {
    const heading = el("header", { class: "page-heading" },
      el("h1", { id: `page-${id}` }, title),
      el("p", { class: "page-summary" }, summary));
    const node = el("section", { "data-page": id, "aria-labelledby": `page-${id}`, tabindex: "-1" }, heading, ...layoutNodes(items));
    return { id, title, summary, node };
  });
}
