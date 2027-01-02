import fc from "fast-check";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Draft, HistoryEntry, KeyGrant, Learning, OnDeviceEntry, Settings, SpeechEntry, Status, UpdateState, WakeModelInfo, WritingSettings } from "./contract.ts";
import { DownloadFailure } from "./contract.ts";
import settingsCss from "./settings.css?raw";
import settingsLooksCss from "./settings-looks.css?raw";
import { disclosureMemory } from "./dom.ts";
import { fakeBackend } from "./fake.ts";
import { settingsPatch } from "./patch.ts";
import { HINT_BUDGET, shownNumber } from "./settings-pages.ts";
import { APPLIED_LATER_TEXT, APPLIED_TEXT, mountSettings } from "./settings.ts";
import { NEMOTRON, SETTINGS, settle, stubBackend, UNIFIED, WAKE_MODELS_INFO, WHISPER } from "./testing.ts";

let root: HTMLElement;

beforeEach(() => {
  disclosureMemory().clear();
  document.body.innerHTML = '<div id="settings"></div>';
  root = document.getElementById("settings") as HTMLElement;
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function open(settings: Settings = SETTINGS) {
  const stub = stubBackend(settings);
  mountSettings(root, stub.backend);
  await settle();
  return stub;
}

function rowOf(label: string): HTMLElement {
  const found = Array.from(root.querySelectorAll<HTMLElement>(".row")).find((row) => row.dataset["label"] === label.toLowerCase());
  if (!found) throw new Error(`no row ${label}`);
  return found;
}

function control<K extends "input" | "select">(label: string, tag: K): HTMLElementTagNameMap[K] {
  const found = rowOf(label).querySelector(tag);
  if (!found) throw new Error(`no ${tag} in ${label}`);
  return found;
}

/** Types a value and leaves the field, which is what applies a typed field. */
function type(input: HTMLInputElement | HTMLTextAreaElement, value: string): void {
  typeIn(input, value);
  input.dispatchEvent(new Event("change", { bubbles: true }));
}

/** Types a value and stays in the field. */
function typeIn(input: HTMLInputElement | HTMLTextAreaElement, value: string): void {
  input.value = value;
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

function choose(select: HTMLSelectElement, value: string): void {
  select.value = value;
  select.dispatchEvent(new Event("change", { bubbles: true }));
}

function flip(input: HTMLInputElement): void {
  input.click();
}

function button(name: string): HTMLButtonElement {
  const found = Array.from(root.querySelectorAll("button")).find((candidate) => candidate.textContent === name);
  if (!found) throw new Error(`no button ${name}`);
  return found;
}

function within(parent: HTMLElement, name: string): HTMLButtonElement {
  const found = Array.from(parent.querySelectorAll("button")).find((candidate) => candidate.textContent === name);
  if (!found) throw new Error(`no button ${name}`);
  return found;
}

/** Presses `action` inside `parent`, then the yes of the question it asks. */
function confirmIn(parent: HTMLElement, action: string, yes: string): void {
  within(parent, action).click();
  within(parent, yes).click();
}

function goTo(page: string): void {
  (root.querySelector(`nav [data-page="${page}"]`) as HTMLElement).click();
}

/** The settings of the latest call to `saveSettings`: every change is applied on top of the ones before. */
function sent(stub: Awaited<ReturnType<typeof open>>): Settings {
  const latest = stub.applied().at(-1);
  if (!latest) throw new Error("nothing was applied");
  return latest;
}

const SERVER: SpeechEntry = { kind: "realtime", id: "direct", name: "Realtime speech server", active: true, address: "ws://127.0.0.1:8012", model: "nemotron" };

function device(model?: string, active = true): OnDeviceEntry {
  return { kind: "on_device", id: "on-device", name: "On this computer", active, ...(model ? { model } : {}) };
}

function stt(entries: SpeechEntry[]): Settings["stt"] {
  return { entries, learn_from_corrections: false };
}

/** Settings whose live entry in use is the on-device model, beside a realtime speech server entry not in use. */
function local(model?: string): Settings {
  return { ...SETTINGS, stt: stt([device(model), { ...SERVER, active: false }]) };
}

function edit(name: string): void {
  goTo("providers");
  (root.querySelector(`button[aria-label="Edit ${name}"]`) as HTMLButtonElement).click();
}

const recognition = (): HTMLElement => root.querySelector("section[data-page=recognition]") as HTMLElement;
const providers = (): HTMLElement => root.querySelector("section[data-page=providers]") as HTMLElement;
const serverList = (): HTMLElement => providers().querySelector(".server-list") as HTMLElement;
const serverRow = (name: string): HTMLElement => editButton(name).closest(".server") as HTMLElement;
/** The radio group that lists the recognizers. */
const choices = (): HTMLElement => recognition().querySelector(".choices") as HTMLElement;

/** The row of the recognizer called `name`. */
function choiceNamed(name: string): HTMLElement {
  const found = Array.from(root.querySelectorAll<HTMLElement>(".choice")).find((choice) => choice.querySelector(".phrase")?.textContent === name);
  if (!found) throw new Error(`no recognizer ${name}`);
  return found;
}

const radioOf = (name: string): HTMLInputElement => choiceNamed(name).querySelector('input[type="radio"]') as HTMLInputElement;

/** Chooses the recognizer called `name` with its radio. */
function use(name: string): void {
  radioOf(name).click();
}

const shownNames = (): string[] => Array.from(choices().querySelectorAll(".choice > .phrase"), (phrase) => phrase.textContent);
const checkedNames = (): string[] =>
  Array.from(choices().querySelectorAll<HTMLInputElement>('input[type="radio"]'))
    .filter((radio) => radio.checked)
    .map((radio) => radio.closest(".choice")?.querySelector(".phrase")?.textContent ?? "");
/** What the row of `name` says went wrong, or "". */
const problemOf = (name: string): string => choiceNamed(name).querySelector<HTMLElement>(".notes > .note:not([hidden])")?.textContent ?? "";
const modelPicker = (name = "On this computer"): HTMLSelectElement => root.querySelector(`select[aria-label="Model for ${name}"]`) as HTMLSelectElement;

/** Opens the form for the requested recognizer kind on its Settings page. */
async function addKind(kind: SpeechEntry["kind"]): Promise<void> {
  goTo(kind === "on_device" ? "recognition" : "providers");
  button(kind === "on_device" ? "Add an on-device model" : "Add a speech server").click();
  await settle();
  if (kind === "open_ai") choose(control("Kind", "select"), kind);
  await settle();
}

async function saveServer(): Promise<void> {
  within(root.querySelector(".editor") as HTMLElement, "Save").click();
  await settle();
}

/** A promise the test settles. */
function deferred(): { promise: Promise<void>; resolve: () => void; reject: (error: unknown) => void } {
  let resolve: () => void = () => undefined;
  let reject: (error: unknown) => void = () => undefined;
  const promise = new Promise<void>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, resolve, reject };
}

const editorNote = (): string => root.querySelector(".editor > .note:not([hidden])")?.textContent ?? "";

describe("pages", () => {
  it("offers nine pages in order, each holding its controls under the right group", async () => {
    await open();
    const shape = Array.from(root.querySelectorAll<HTMLElement>("section[data-page]")).map((page) => ({
      id: page.dataset["page"],
      title: page.querySelector("h1")?.textContent,
      groups: Object.fromEntries(
        Array.from(page.querySelectorAll(".grp")).map((group): [string, (string | undefined)[]] => [
          group.querySelector("h2")?.textContent ?? group.querySelector(".row .what > :first-child")?.textContent ?? "",
          Array.from(group.querySelectorAll<HTMLElement>(".row")).map((row) => row.dataset["label"]),
        ]),
      ),
    }));
    expect(Array.from(root.querySelectorAll("nav [data-page]")).map((item) => item.getAttribute("data-page"))).toEqual(
      shape.map((page) => page.id),
    );
    expect(Array.from(root.querySelectorAll("nav [data-page]"), (item) => item.textContent)).toEqual(
      shape.map((page) => page.title),
    );
    expect(root.querySelectorAll('nav [data-page] > svg[aria-hidden="true"]')).toHaveLength(shape.length);
    expect(shape).toEqual([
      {
        id: "listening",
        title: "Listening & keys",
        groups: {
          "Right now": ["listening", "active microphone", "level", "microphone"],
          "Wake phrase & activation": ["wake model (dictation)", "start dictation by voice", "threshold (dictation)"],
          Keys: ["key 1", "key 2", "add a keybind"],
          "Desktop control": ["desktop control", "control key"],
          "Recorded audio": ["paste recordings", "don't paste in"],
          "Capture limits": ["stop after silence", "stop after"],
        },
      },
      {
        id: "recognition",
        title: "Speech & spelling",
        groups: {
          Recognizer: ["recognizer · speech model · on this computer"],
          "Words & corrections": ["word list", "replacements", "learn from my corrections"],
          Memory: ["free memory when idle"],
        },
      },
      {
        id: "commands",
        title: "Paste & actions",
        groups: {
          "Ending phrases": ["ending phrases"],
          "Quiet before acting": ["quiet before paste", "quiet before paste and enter", "quiet before running a task"],
          Apps: ["apps"],
          Scripts: ["scripts"],
        },
      },
      {
        id: "providers",
        title: "Providers",
        groups: {
          "Speech servers": ["active speech server"],
          "Writing model": ["local or server", "writing endpoint address", "model on this server", "writing api key", "local chat runtime", "local chat model"],
        },
      },
      {
        id: "chat",
        title: "Writing & formatting",
        groups: {
          "Style & formatting": ["dictation style", "clean up dictation"],
          "Writing rules": ["writing prompt", "opening phrase prompts", "app styles"],
        },
      },
      {
        id: "formatting",
        title: "Spoken formatting",
        groups: { "Typed text": ["spoken formatting", "spoken punctuation & symbols", "write numbers as digits"] },
      },
      {
        id: "overlay",
        title: "Overlay & sounds",
        groups: {
          Overlay: ["show the overlay", "show the draft"],
          Appearance: ["look", "theme"],
          Sounds: ["wake sound", "ending heard sound", "cancelled sound", "accepted sound", "error sound"],
        },
      },
      {
        id: "history",
        title: "History & privacy",
        groups: {
          "Latest draft": ["last dictation"],
          "History retention": ["keep a history", "entries to keep"],
          "Saved dictations": ["recent dictations", "clear history"],
          "Diagnostic recordings": ["metrics recording", "text recording", "audio recording"],
          "Recordings folder": ["recordings folder"],
        },
      },
      {
        id: "app",
        title: "App updates",
        groups: {
          Startup: ["start thalvi when i log in", "show thalvi in the app menu"],
          Updates: ["update channel", "check for updates"],
          About: ["version"],
        },
      },
    ]);
    const labels = Array.from(root.querySelectorAll<HTMLElement>(".row")).map((row) => row.dataset["label"]);
    expect(labels.filter((label, at) => labels.indexOf(label) !== at)).toEqual([]);
  });

  it("moves focus off a hidden page's picker to the newly opened page, leaving the picker unchanged and unsaved", async () => {
    const stub = await open();
    goTo("app");
    const channel = control("Update channel", "select");
    const before = channel.value;
    channel.focus();
    expect(document.activeElement).toBe(channel);
    stub.openPage("overlay");
    const section = root.querySelector<HTMLElement>('section[data-page="overlay"]');
    expect(document.activeElement).toBe(section);
    expect(section?.hidden).toBe(false);
    expect(channel.value).toBe(before);
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
  });

  it("leaves focus on the sidebar button when a page opens", async () => {
    const stub = await open();
    const button = root.querySelector<HTMLElement>('nav [data-page="app"]');
    button?.focus();
    stub.openPage("overlay");
    expect(document.activeElement).toBe(button);
  });

  it("goes from Providers to the active recognizer without changing the selection", async () => {
    const stub = await open(several());
    goTo("providers");
    button("Choose a recognizer").click();
    expect(recognition().hidden).toBe(false);
    expect(document.activeElement).toBe(radioOf("Realtime speech server"));
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
  });

  it.each([
    [false, "Writing endpoint address"],
    [true, "Local or server"],
  ] as const)("opens model setup from Writing and focuses its first field with local mode %s", async (localModel, field) => {
    const stub = await open({
      ...SETTINGS,
      writing: { url: "http://127.0.0.1:8000/v1", model: "writer", local: localModel },
    });
    goTo("chat");
    button("Writing model setup").click();
    expect(providers().hidden).toBe(false);
    expect(document.activeElement).toBe(control(field, localModel ? "select" : "input"));
    expect(document.activeElement?.closest("[hidden], .off, details:not([open])")).toBeNull();
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
  });

  it("offers a labeled page picker with the nine pages, in DOM order after the search, kept in sync with opening a page", async () => {
    const stub = await open();
    const nav = root.querySelector("nav") as HTMLElement;
    expect(Array.from(nav.children, (child) => child.className)).toEqual(["brand", "search", "page-picker", "items"]);
    const picker = root.querySelector<HTMLSelectElement>("nav select.page-picker");
    if (!picker) throw new Error("no page picker");
    expect(picker.getAttribute("aria-label")).toBe("Settings page");
    expect(Array.from(picker.options, (option) => [option.value, option.textContent])).toEqual([
      ["listening", "Listening & keys"],
      ["recognition", "Speech & spelling"],
      ["commands", "Paste & actions"],
      ["providers", "Providers"],
      ["chat", "Writing & formatting"],
      ["formatting", "Spoken formatting"],
      ["overlay", "Overlay & sounds"],
      ["history", "History & privacy"],
      ["app", "App updates"],
    ]);
    expect(picker.value).toBe("recognition");
    stub.openPage("app");
    expect(picker.value).toBe("app");
    picker.value = "history";
    picker.dispatchEvent(new Event("change", { bubbles: true }));
    expect(picker.value).toBe("history");
    expect(root.querySelector('nav [aria-current="page"]')?.getAttribute("data-page")).toBe("history");
    expect(root.querySelector<HTMLElement>("section[data-page=history]")?.hidden).toBe(false);
  });
});

describe("applying a change", () => {
  const rowText = (label: string): string => rowOf(label).querySelector(".applied")?.textContent ?? "";
  const reasonOf = (label: string): string => rowOf(label).querySelector<HTMLElement>(".note:not([hidden])")?.textContent ?? "";

  const leave = (input: HTMLElement): void => {
    input.dispatchEvent(new Event("change", { bubbles: true }));
  };
  const nothing = (): void => undefined;
  const script1Label = (): HTMLInputElement => root.querySelector<HTMLInputElement>('input[aria-label="Label of script 1"]') as HTMLInputElement;

  // (control kind, page, what the user does short of the trigger, the trigger, the whole of what is sent, the applied value read back, what it is)
  const triggers: [string, string, () => void, () => void, unknown, (settings: Settings) => unknown, unknown][] = [
    ["a number, when it loses focus", "commands", () => { typeIn(control("Quiet before paste", "input"), "1.5"); }, () => { leave(control("Quiet before paste", "input")); }, { ending_pause: { paste: 1.5 } }, (s) => s.ending_pause.paste, 1.5],
    ["a slider, when it is let go", "listening", () => { typeIn(control("Threshold (dictation)", "input"), "0.8"); }, () => { leave(control("Threshold (dictation)", "input")); }, { wake: { capture: { threshold: 0.8 } } }, (s) => s.wake.capture.threshold, 0.8],
    ["a typed field, when it loses focus", "commands", () => { typeIn(script1Label(), "new label"); }, () => { leave(script1Label()); }, { scripts: [{ action: "open_url", destination: "https://example.com", label: "new label", phrase: "open the docs" }] }, (s) => s.scripts[0]?.label, "new label"],
    ["a text field, when the window hides with it focused", "commands", () => { const input = script1Label(); typeIn(input, "new label"); input.focus(); }, () => { script1Label().blur(); }, { scripts: [{ action: "open_url", destination: "https://example.com", label: "new label", phrase: "open the docs" }] }, (s) => s.scripts[0]?.label, "new label"],
    ["a number field, when the window hides with it focused", "commands", () => { const input = control("Quiet before paste", "input"); typeIn(input, "1.5"); input.focus(); }, () => { control("Quiet before paste", "input").blur(); }, { ending_pause: { paste: 1.5 } }, (s) => s.ending_pause.paste, 1.5],
    ["a switch, as it is flipped", "overlay", nothing, () => { flip(control("Show the draft", "input")); }, { overlay: { draft: false } }, (s) => s.overlay.draft, false],
    ["a choice, as it is made", "app", nothing, () => { choose(control("Update channel", "select"), "development"); }, { update_channel: "development" }, (s) => s.update_channel, "development"],
    ["a microphone choice, as it is made", "listening", nothing, () => { choose(control("Microphone", "select"), "USB Microphone"); }, { microphone: "USB Microphone" }, (s) => s.microphone, "USB Microphone"],
    ["a list entry, as it is removed", "commands", nothing, () => { (root.querySelector('button[aria-label="Remove “never mind”"]') as HTMLButtonElement).click(); }, { endings: { "never mind": null } }, (s) => Object.keys(s.endings).includes("never mind"), false],
  ];

  it.each(triggers)("applies %s, and not before, sending only what changed", async (_kind, page, edit, trigger, patch, read, expected) => {
    const stub = await open();
    goTo(page);
    edit();
    await settle();
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    trigger();
    await settle();
    expect(stub.backend.saveSettings).toHaveBeenCalledTimes(1);
    expect(stub.backend.saveSettings.mock.calls.map(([sentPatch]) => sentPatch)).toEqual([patch]);
    expect(read(sent(stub))).toEqual(expected);
  });

  it("does not send a change back that another program made since the window looked", async () => {
    const stub = await open();
    const changed = structuredClone(SETTINGS);
    changed.overlay.draft = false;
    stub.backend.getSettings.mockResolvedValue(changed);
    goTo("overlay");
    flip(control("Wake sound", "input"));
    await settle();
    expect(stub.backend.saveSettings.mock.calls.map(([patch]) => patch)).toEqual([{ cues: { wake: false } }]);
  });

  it("sends nothing when the value is the one already applied", async () => {
    const stub = await open();
    goTo("listening");
    choose(control("Microphone", "select"), "");
    await settle();
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
  });

  it("has no Save or Revert on any page", async () => {
    await open();
    const labels = Array.from(root.querySelectorAll("button")).map((candidate) => candidate.textContent);
    expect(labels).not.toContain("Save");
    expect(labels).not.toContain("Revert");
    expect(root.textContent).not.toMatch(/Unsaved changes|Save server|Saved with Save/);
  });

  it("stacks quick changes: each is applied on top of the one before", async () => {
    const stub = await open();
    goTo("overlay");
    flip(control("Show the draft", "input"));
    flip(control("Wake sound", "input"));
    await settle();
    const [first, second] = stub.applied().map((settings) => [settings.overlay.draft, settings.cues.wake]);
    expect([first, second]).toEqual([[false, true], [false, false]]);
  });

  it("shows the reason under a number out of its range, keeps its details open and sends nothing", async () => {
    const stub = await open();
    const limits = control("Stop after silence", "input").closest("details");
    if (!(limits instanceof HTMLDetailsElement)) throw new Error("no details around the limit");
    expect(limits.open).toBe(false);
    limits.open = true;
    type(control("Stop after silence", "input"), "5");
    await settle();
    expect(limits.open).toBe(true);
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    expect(reasonOf("Stop after silence")).toBe("Enter a number from 10 to 600 s.");
    expect(control("Stop after silence", "input").getAttribute("aria-invalid")).toBe("true");
  });

  it("shows the reason under a field the app refuses, keeps what is typed, and keeps the applied value working", async () => {
    const stub = await open();
    goTo("commands");
    stub.backend.saveSettings.mockRejectedValueOnce("The desktop config is not valid: bad pause.");
    type(control("Quiet before paste", "input"), "1.5");
    await settle();
    expect(reasonOf("Quiet before paste")).toBe("The desktop config is not valid: bad pause.");
    expect(control("Quiet before paste", "input").value).toBe("1.5");
    expect(rowText("Quiet before paste")).toBe("");
    flip(control("Wake sound", "input"));
    goTo("overlay");
    flip(control("Wake sound", "input"));
    await settle();
    expect(sent(stub).ending_pause.paste).toBe(SETTINGS.ending_pause.paste);
  });

  it.each([
    ["on its own", false, true],
    ["after an earlier save", true, false],
  ] as const)("puts a refused switch back %s", async (_order, earlier, saved) => {
    const stub = await open();
    goTo("overlay");
    const input = control("Show the draft", "input");
    const first = deferred();
    const saving = deferred();
    if (earlier) {
      stub.backend.saveSettings.mockImplementationOnce(() => first.promise);
      flip(input);
    }
    stub.backend.saveSettings.mockImplementationOnce(() => saving.promise);
    flip(input);
    expect(input.checked).toBe(!saved);
    expect(rowText("Show the draft")).toBe("");
    if (earlier) {
      first.resolve();
      await settle();
      expect(rowText("Show the draft")).toBe(APPLIED_TEXT);
    }
    saving.reject(new Error("Thalvi could not apply it."));
    await settle();
    expect(input.checked).toBe(saved);
    expect(reasonOf("Show the draft")).toBe("Thalvi could not apply it.");
    expect(rowText("Show the draft")).toBe("");
  });

  it("claims a saved switch only once its save succeeds, keeping the native value meanwhile", async () => {
    const stub = await open();
    goTo("overlay");
    const input = control("Wake sound", "input");
    const acknowledged = input.checked;
    const saving = deferred();
    stub.backend.saveSettings.mockImplementationOnce(() => saving.promise);
    flip(input);
    expect(input.checked).toBe(!acknowledged);
    expect(rowText("Wake sound")).toBe("");
    saving.resolve();
    await settle();
    expect(input.checked).toBe(!acknowledged);
    expect(rowText("Wake sound")).toBe(APPLIED_TEXT);
  });

  it("dispatches fast repeated flips and lets a superseded refusal neither overwrite the native value nor leave a stale failure", async () => {
    const stub = await open();
    goTo("overlay");
    const input = control("Wake sound", "input");
    const acknowledged = input.checked;
    const refused = deferred();
    const saving = deferred();
    stub.backend.saveSettings
      .mockImplementationOnce(() => refused.promise)
      .mockImplementationOnce(() => saving.promise);
    flip(input);
    flip(input);
    flip(input);
    await settle();
    expect(stub.backend.saveSettings).toHaveBeenCalledTimes(1);
    expect(input.checked).toBe(!acknowledged);
    refused.reject(new Error("Thalvi could not apply it."));
    await settle();
    expect(stub.backend.saveSettings).toHaveBeenCalledTimes(2);
    expect(input.checked).toBe(!acknowledged);
    expect(reasonOf("Wake sound")).toBe("");
    saving.resolve();
    await settle();
    expect(input.checked).toBe(!acknowledged);
    expect(reasonOf("Wake sound")).toBe("");
    expect(rowText("Wake sound")).toBe(APPLIED_TEXT);
  });

  it("restores the applied value on Escape", async () => {
    const stub = await open();
    goTo("commands");
    const field = control("Quiet before paste", "input");
    stub.backend.saveSettings.mockRejectedValueOnce("Too long.");
    type(field, "4");
    await settle();
    expect(reasonOf("Quiet before paste")).toBe("Too long.");
    field.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(field.value).toBe(String(SETTINGS.ending_pause.paste));
    expect(reasonOf("Quiet before paste")).toBe("");
    expect(field.getAttribute("aria-invalid")).toBe("false");
  });

  const CAPTURING: Status = { state: "capturing", target: null, committed: "", partial: null, notice: null };
  const DELIVERING: Status = { state: "working", target: null, route: "paste" };
  const flipSwitch = (label: string) => (): void => { flip(control(label, "input")); };
  const pickLook = (): void => { (root.querySelector('[data-choice="holo"] input') as HTMLInputElement).click(); };

  // (when the change is made, the status then, the setting and how it is changed, what its row says)
  const confirmations: [string, Status, string, () => void, string][] = [
    ["an ordinary setting while listening", { state: "listening" }, "Wake sound", flipSwitch("Wake sound"), APPLIED_TEXT],
    ["an ordinary setting while paused", { state: "paused" }, "Wake sound", flipSwitch("Wake sound"), APPLIED_TEXT],
    ["an ordinary setting while a capture runs", CAPTURING, "Wake sound", flipSwitch("Wake sound"), APPLIED_LATER_TEXT],
    ["an ordinary setting while a dictation is being delivered", DELIVERING, "Wake sound", flipSwitch("Wake sound"), APPLIED_LATER_TEXT],
    ["an ordinary setting while the chat model starts", { state: "startingChat", target: null, again: true }, "Wake sound", flipSwitch("Wake sound"), APPLIED_LATER_TEXT],
    ["Show the overlay while a capture runs", CAPTURING, "Show the overlay", flipSwitch("Show the overlay"), APPLIED_TEXT],
    ["Show the draft while a capture runs", CAPTURING, "Show the draft", flipSwitch("Show the draft"), APPLIED_TEXT],
    ["the look while a capture runs", CAPTURING, "Look", pickLook, APPLIED_TEXT],
  ];

  it.each(confirmations)("says next to the control how it applies: %s", async (_when, status, label, change, text) => {
    const stub = await open();
    goTo("overlay");
    stub.emit(status);
    change();
    await settle();
    expect(rowText(label)).toBe(text);
  });

  it("says a change made during a capture is in effect once the capture is over", async () => {
    const stub = await open();
    goTo("overlay");
    stub.emit(CAPTURING);
    flipSwitch("Wake sound")();
    await settle();
    expect(rowText("Wake sound")).toBe(APPLIED_LATER_TEXT);
    stub.emit({ state: "listening" });
    expect(rowText("Wake sound")).toBe(APPLIED_TEXT);
  });

  it("applies a form of several fields only as a whole", async () => {
    const stub = await open();
    goTo("commands");
    const phraseBox = root.querySelector<HTMLInputElement>('input[aria-label="New script phrase"]') as HTMLInputElement;
    const destinationBox = root.querySelector<HTMLInputElement>('input[aria-label="New script destination"]') as HTMLInputElement;
    type(phraseBox, "open the news");
    button("Add script").click();
    await settle();
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    expect(rowOf("Scripts").querySelector(".note:not([hidden])")?.textContent).toBe("Type the phrase and the destination first.");
    type(destinationBox, "https://news.example");
    button("Add script").click();
    await settle();
    expect(stub.backend.saveSettings).toHaveBeenCalledTimes(1);
    expect(sent(stub).scripts.at(-1)).toEqual({ phrase: "open the news", action: "open_url", destination: "https://news.example", label: null });
    expect(phraseBox.value).toBe("");
  });

  it("applies a speech server only once its editor is finished and the app accepted it", async () => {
    const stub = await open();
    goTo("recognition");
    edit("Realtime speech server");
    type(control("Address", "input"), "wss://thalvi.example");
    type(control("Model", "input"), "other");
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    stub.backend.checkSpeechEntry.mockRejectedValueOnce("The address is not reachable.");
    await saveServer();
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    expect(editorNote()).toBe("The address is not reachable.");
    await saveServer();
    expect(stub.backend.saveSettings).toHaveBeenCalledTimes(1);
    expect(sent(stub).stt.entries[0]).toMatchObject({ address: "wss://thalvi.example", model: "other" });
  });

  describe("when the settings change from elsewhere", () => {
    it("refreshes the page but keeps the text of the field being typed in, which applies when the user leaves it", async () => {
      const stub = await open();
      goTo("commands");
      const changed = structuredClone(SETTINGS);
      changed.ending_pause.submit = 4;
      changed.overlay.draft = false;
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(changed)));
      const timings = control("Quiet before paste", "input").closest("details");
      if (timings instanceof HTMLDetailsElement) timings.open = true;
      typeIn(control("Quiet before paste", "input"), "1.5");
      control("Quiet before paste", "input").focus();
      stub.changedElsewhere();
      await settle();
      expect(control("Quiet before paste and Enter", "input").value).toBe("4");
      expect(control("Quiet before paste", "input").value).toBe("1.5");
      expect(document.activeElement).toBe(control("Quiet before paste", "input"));
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      control("Quiet before paste", "input").blur();
      await settle();
      // Only the field the user changed is sent, so the change from elsewhere is not sent back stale.
      expect(stub.backend.saveSettings.mock.calls.map(([patch]) => patch)).toEqual([{ ending_pause: { paste: 1.5 } }]);
      goTo("overlay");
      expect(control("Show the draft", "input").checked).toBe(false);
    });

    // (field, page, the control, the outside change to its setting, what the control then shows)
    const focusedOnly: [string, string, () => HTMLInputElement | HTMLTextAreaElement, (settings: Settings) => void, string][] = [
      ["a number", "commands", () => control("Quiet before paste", "input"), (s) => { s.ending_pause.paste = 2.5; }, "2.5"],
      ["a text field", "commands", () => root.querySelector<HTMLInputElement>('input[aria-label="Label of script 1"]') as HTMLInputElement, (s) => { (s.scripts[0] as Settings["scripts"][number]).label = "their label"; }, "their label"],
      ["a slider", "listening", () => control("Threshold (dictation)", "input"), (s) => { s.wake.capture.threshold = 0.8; }, "0.8"],
      ["a read-only prompt", "chat", () => root.querySelector<HTMLTextAreaElement>('textarea[aria-label="Prompt for app “firefox”"]') as HTMLTextAreaElement, (s) => { (s.writing?.apps?.[0] as { prompt: string }).prompt = "Their prompt."; }, "Their prompt."],
    ];

    it.each(focusedOnly)("shows the new value in %s that has focus but no typed text, and saves nothing on leaving", async (_kind, page, field, change, shown) => {
      // App styles the desktop cannot match show their prompts read-only.
      const applied: Settings = { ...SETTINGS, writing: { url: "http://127.0.0.1:8000/v1", model: "writer", apps: [{ app: "firefox", prompt: "One." }] } };
      const stub = stubBackend(applied);
      stub.backend.getAppStylesUnavailable.mockResolvedValue("GNOME doesn't say which app you're in.");
      mountSettings(root, stub.backend);
      await settle();
      goTo(page);
      const changed = structuredClone(applied);
      change(changed);
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(changed)));
      field().focus();
      stub.changedElsewhere();
      await settle();
      expect(field().value).toBe(shown);
      expect(document.activeElement).toBe(field());
      // A slider's thumb and the number beside it agree.
      if (field().type === "range") expect(field().closest(".slider")?.querySelector("output")?.textContent).toBe(Number(field().value).toFixed(2));
      field().blur();
      await settle();
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    });

    it.each(["typed before the reload", "typed during the reload", "saved during the reload"] as const)("keeps only unsaved text: %s", async (when) => {
      const stub = await open();
      goTo("commands");
      const field = (): HTMLInputElement => control("Quiet before paste", "input");
      const read = deferred();
      // The other program's change lands after anything saved here, so it is what the reload reads.
      const changed = structuredClone(SETTINGS);
      changed.ending_pause.paste = 2.5;
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(changed)));
      stub.backend.listMicrophones.mockImplementationOnce(() => read.promise.then(() => []));
      field().focus();
      if (when === "typed before the reload") typeIn(field(), "1.5");
      stub.changedElsewhere();
      await settle();
      if (when !== "typed before the reload") typeIn(field(), "1.5");
      if (when === "saved during the reload") field().dispatchEvent(new Event("change", { bubbles: true }));
      await settle();
      read.resolve();
      await settle();
      expect(field().value).toBe(when === "saved during the reload" ? "2.5" : "1.5");
    });

    it("loads the new settings and stays on the current page", async () => {
      const stub = await open(several());
      const changed = several();
      changed.stt.entries = changed.stt.entries.map((entry) => ({ ...entry, active: entry.id === "cybrex2" }));
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(changed)));
      goTo("recognition");
      expect(checkedNames()).toEqual(["Realtime speech server"]);
      stub.changedElsewhere();
      await settle();
      expect(checkedNames()).toEqual(["Cybrex2"]);
      expect(root.querySelector('nav [aria-current="page"]')?.getAttribute("data-page")).toBe("recognition");
      goTo("app");
      const appButton = button("App updates");
      appButton.focus();
      expect(document.activeElement).toBe(appButton);
      expect(control("Update channel", "select").value).toBe("stable");
      changed.update_channel = "development";
      stub.changedElsewhere();
      await settle();
      expect(control("Update channel", "select").value).toBe("development");
      expect(root.querySelector('nav [aria-current="page"]')?.getAttribute("data-page")).toBe("app");
      expect(document.activeElement).toBe(appButton);

      expect(control("Start Thalvi when I log in", "input").checked).toBe(false);
      changed.stt.entries = changed.stt.entries.map((entry) => entry.kind === "on_device" ? { ...entry, model: "unified_160ms" } : entry);
      stub.backend.getStartAtLogin.mockResolvedValue({ kind: "available", on: true, problem: null });
      stub.changedElsewhere();
      await settle();
      expect(control("Start Thalvi when I log in", "input").checked).toBe(true);
      expect(document.activeElement).toBe(appButton);
    });

    const scriptOne = { phrase: "open the docs", action: "open_url", destination: "https://example.com", label: "docs" } as const;
    const scriptTwo = { phrase: "open the news", action: "open_url", destination: "https://news.example", label: null } as const;
    const scriptThree = { phrase: "open the mail", action: "open_url", destination: "https://mail.example", label: null } as const;
    const phraseOf = (n: number): HTMLInputElement => root.querySelector<HTMLInputElement>(`input[aria-label="Phrase of script ${String(n)}"]`) as HTMLInputElement;
    const scriptsNotice = (): string => rowOf("Scripts").querySelector(":scope > .ctl > .stack.wide > .note:not([hidden])")?.textContent ?? "";
    const appStylesNotice = (): string => rowOf("App styles").querySelector(":scope > .ctl > .stack.wide > .note:not([hidden])")?.textContent ?? "";

    /** Holds a reload's settings read until the test releases it. */
    async function holdRead(stub: Awaited<ReturnType<typeof open>>, read: Settings): Promise<() => void> {
      const gate = deferred();
      stub.backend.getSettings.mockImplementationOnce(() => gate.promise.then(() => structuredClone(read)));
      stub.changedElsewhere();
      await settle();
      return () => { gate.resolve(); };
    }

    const reloadCases: {
      name: string;
      page: string;
      change: () => void;
      read: () => void;
      saved: () => void;
    }[] = [
      {
        name: "a slider",
        page: "listening",
        change: () => {
          type(control("Threshold (dictation)", "input"), "0.8");
        },
        read: () => {
          const slider = control("Threshold (dictation)", "input");
          expect(slider.value).toBe("0.5");
          expect(slider.closest(".slider")?.querySelector("output")?.textContent).toBe("0.50");
        },
        saved: () => {
          const slider = control("Threshold (dictation)", "input");
          expect(slider.value).toBe("0.8");
          expect(slider.closest(".slider")?.querySelector("output")?.textContent).toBe("0.80");
        },
      },
      {
        name: "a number field",
        page: "commands",
        change: () => {
          const field = control("Quiet before paste", "input");
          field.focus();
          type(field, "1.5");
        },
        read: () => {
          const field = control("Quiet before paste", "input");
          expect(field.value).toBe("0.7");
          expect(field.defaultValue).toBe("0.7");
        },
        saved: () => {
          const field = control("Quiet before paste", "input");
          expect(field.value).toBe("1.5");
          expect(field.defaultValue).toBe("1.5");
        },
      },
      {
        name: "a switch",
        page: "overlay",
        change: () => { flip(control("Show the draft", "input")); },
        read: () => { expect(control("Show the draft", "input").checked).toBe(true); },
        saved: () => { expect(control("Show the draft", "input").checked).toBe(false); },
      },
      {
        name: "a choice",
        page: "app",
        change: () => { choose(control("Update channel", "select"), "development"); },
        read: () => { expect(control("Update channel", "select").value).toBe("stable"); },
        saved: () => { expect(control("Update channel", "select").value).toBe("development"); },
      },
    ];

    it.each(reloadCases)("shows the saved value in $name changed while the reload is still reading", async (current) => {
      const stub = await open();
      goTo(current.page);
      const release = await holdRead(stub, SETTINGS);
      current.change();
      release();
      await settle();
      await settle();
      current.saved();
      expect(stub.backend.saveSettings).toHaveBeenCalledTimes(1);
    });

    it.each(reloadCases)("shows the read value and the reason when $name changed during the reload is refused", async (current) => {
      const stub = await open();
      goTo(current.page);
      const release = await holdRead(stub, SETTINGS);
      stub.backend.saveSettings.mockRejectedValueOnce(new Error("Disk full."));
      current.change();
      release();
      await settle();
      await settle();
      current.read();
      expect(root.querySelector(".banner.err:not([hidden])")?.textContent).toBe("Disk full.");
    });

    it("lets a later outside change win after a number field was saved while the reload was still reading", async () => {
      const stub = await open();
      goTo("commands");
      const field = (): HTMLInputElement => control("Quiet before paste", "input");
      const release = await holdRead(stub, SETTINGS);
      field().focus();
      type(field(), "1.5");
      release();
      await settle();
      await settle();
      expect(field().value).toBe("1.5");
      expect(field().defaultValue).toBe("1.5");
      expect(stub.backend.saveSettings).toHaveBeenCalledTimes(1);
      const outside = structuredClone(SETTINGS);
      outside.ending_pause.paste = 3;
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(outside)));
      stub.changedElsewhere();
      await settle();
      expect(field().value).toBe("3");
      expect(field().defaultValue).toBe("3");
      field().focus();
      field().blur();
      await settle();
      expect(stub.backend.saveSettings).toHaveBeenCalledTimes(1);
    });

    it("keeps text typed after a save started as unsaved text", async () => {
      const stub = await open();
      goTo("commands");
      const field = (): HTMLInputElement => control("Quiet before paste", "input");
      const release = await holdRead(stub, SETTINGS);
      field().focus();
      type(field(), "1.5");
      typeIn(field(), "1.7");
      release();
      await settle();
      await settle();
      expect(field().value).toBe("1.7");
      expect(field().defaultValue).toBe("1.5");
      expect(document.activeElement).toBe(field());
      expect(stub.backend.saveSettings).toHaveBeenCalledTimes(1);
    });

    it.each([
      ["Title contains", "title"],
      ["App", "app"],
    ] as const)("keeps text typed after saving an app rename during a reload in the %s field", async (_label, fieldKind) => {
      const writing = { url: "http://127.0.0.1:8000/v1", model: "writer", apps: [{ app: "firefox", prompt: "Prompt." }] };
      const applied = { ...SETTINGS, writing };
      const stub = await open(applied);
      goTo("chat");
      const appField = (app: string): HTMLInputElement => root.querySelector<HTMLInputElement>(`input[aria-label="App for “${app}”"]`) as HTMLInputElement;
      const titleField = (app: string): HTMLInputElement => root.querySelector<HTMLInputElement>(`input[aria-label="Title contains for “${app}”"]`) as HTMLInputElement;
      const release = await holdRead(stub, applied);
      type(appField("firefox"), "chromium");
      const after = fieldKind === "title" ? titleField("firefox") : appField("firefox");
      after.focus();
      typeIn(after, "typed after");
      release();
      await settle();
      await settle();
      const field = fieldKind === "title" ? titleField("chromium") : appField("chromium");
      expect(field.value).toBe("typed after");
      expect(document.activeElement).toBe(field);
      expect(appStylesNotice()).toBe("");
      expect(stub.backend.saveSettings).toHaveBeenCalledTimes(1);
    });

    it("shows a saved number in the spelling the desktop kept", async () => {
      const stub = await open();
      goTo("commands");
      const field = (): HTMLInputElement => control("Quiet before paste", "input");
      const release = await holdRead(stub, SETTINGS);
      field().focus();
      type(field(), "1.50");
      release();
      await settle();
      await settle();
      expect(field().value).toBe("1.5");
      expect(field().defaultValue).toBe("1.5");
    });

    it("shows a look saved while the reload was still reading", async () => {
      const stub = await open();
      goTo("overlay");
      const changed = structuredClone(SETTINGS);
      changed.look = "holo";
      const release = await holdRead(stub, changed);
      (root.querySelector('[data-choice="gunmetal"] input') as HTMLInputElement).click();
      release();
      await settle();
      await settle();
      expect(root.dataset["look"]).toBe("gunmetal");
      expect((root.querySelector('[data-choice="gunmetal"] input') as HTMLInputElement).checked).toBe(true);
    });

    it("keeps the look read elsewhere when a look change during the reload is refused", async () => {
      const stub = await open();
      goTo("overlay");
      const changed = structuredClone(SETTINGS);
      changed.look = "holo";
      const release = await holdRead(stub, changed);
      stub.backend.saveSettings.mockRejectedValueOnce(new Error("That look is not available."));
      (root.querySelector('[data-choice="gunmetal"] input') as HTMLInputElement).click();
      release();
      await settle();
      await settle();
      expect(root.dataset["look"]).toBe("holo");
      expect((root.querySelector('[data-choice="holo"] input') as HTMLInputElement).checked).toBe(true);
      expect(root.querySelector(".banner.err:not([hidden])")?.textContent).toBe("That look is not available.");
    });

    it("shows the dropped-text notice again after a save rebuilds the pages", async () => {
      const stub = await open({ ...SETTINGS, scripts: [scriptOne, scriptTwo, scriptThree] });
      goTo("commands");
      const changed = structuredClone(SETTINGS);
      changed.scripts = [scriptOne, scriptThree];
      const release = await holdRead(stub, changed);
      flip(control("Show the draft", "input"));
      typeIn(phraseOf(2), "two typed");
      phraseOf(2).focus();
      release();
      await settle();
      await settle();
      expect(scriptsNotice()).toBe("This entry changed elsewhere, so the typed text was dropped.");
      expect(control("Show the draft", "input").checked).toBe(false);
      expect(sent(stub).overlay.draft).toBe(false);
    });

    /** Reloads while Chromium's change and blur events from removing the focused field fire during every page replacement. */
    async function replaceFiring(change: () => void): Promise<void> {
      const pagesNode = root.querySelector<HTMLElement>(".pages") as HTMLElement;
      const replaceChildren = pagesNode.replaceChildren.bind(pagesNode);
      pagesNode.replaceChildren = (...nodes: Node[]) => {
        const old = document.activeElement;
        old?.dispatchEvent(new Event("change", { bubbles: true }));
        old?.dispatchEvent(new Event("blur"));
        replaceChildren(...nodes);
      };
      try {
        change();
        await settle();
        // A save fired by the first replacement can bring a second one.
        await settle();
      } finally {
        Reflect.deleteProperty(pagesNode, "replaceChildren");
      }
    }

    it("ignores change and blur from the old field when an earlier script is removed elsewhere", async () => {
      const stub = await open({ ...SETTINGS, scripts: [scriptOne, scriptTwo, scriptThree] });
      goTo("commands");
      const changed = structuredClone(SETTINGS);
      changed.scripts = [scriptTwo, scriptThree];
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(changed)));
      const old = phraseOf(2);
      typeIn(old, "two typed");
      old.focus();
      await replaceFiring(() => { stub.changedElsewhere(); });
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      expect(phraseOf(1).value).toBe("two typed");
      expect(document.activeElement).toBe(phraseOf(1));
      phraseOf(1).blur();
      await settle();
      expect(sent(stub).scripts).toEqual([
        { ...scriptTwo, phrase: "two typed" },
        scriptThree,
      ]);
    });

    it("ignores change and blur from the old field when the script being typed in is removed elsewhere", async () => {
      const stub = await open({ ...SETTINGS, scripts: [scriptOne, scriptTwo, scriptThree] });
      goTo("commands");
      const changed = structuredClone(SETTINGS);
      changed.scripts = [scriptOne, scriptThree];
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(changed)));
      const old = phraseOf(2);
      typeIn(old, "two typed");
      old.focus();
      await replaceFiring(() => { stub.changedElsewhere(); });
      expect(scriptsNotice()).toBe("This entry changed elsewhere, so the typed text was dropped.");
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      // Nothing is saved into any script when any field loses focus.
      const first = phraseOf(1);
      first.focus();
      first.blur();
      await settle();
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      expect(phraseOf(1).value).toBe(scriptOne.phrase);
      expect(phraseOf(2).value).toBe(scriptThree.phrase);
    });

    it("shows no dropped-text notice when a script removed elsewhere had only focus and nothing typed", async () => {
      const stub = await open({ ...SETTINGS, scripts: [scriptOne, scriptTwo] });
      goTo("commands");
      const changed = structuredClone(SETTINGS);
      changed.scripts = [scriptOne];
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(changed)));
      phraseOf(2).focus();
      stub.changedElsewhere();
      await settle();
      expect(scriptsNotice()).toBe("");
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      expect(phraseOf(1).value).toBe(scriptOne.phrase);
    });

    it("opens the script label fold when typed label text follows the script to a new position", async () => {
      const stub = await open({ ...SETTINGS, scripts: [scriptOne, scriptTwo, scriptThree] });
      goTo("commands");
      const changed = structuredClone(SETTINGS);
      changed.scripts = [scriptTwo, scriptThree];
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(changed)));
      const labelOf = (n: number): HTMLInputElement => root.querySelector<HTMLInputElement>(`input[aria-label="Label of script ${String(n)}"]`) as HTMLInputElement;
      const foldOf = (n: number): HTMLDetailsElement => root.querySelector<HTMLDetailsElement>(`details[data-fold="commands/scripts/${String(n - 1)}/label"]`) as HTMLDetailsElement;
      foldOf(2).open = true;
      foldOf(2).dispatchEvent(new Event("toggle"));
      typeIn(labelOf(2), "my label");
      labelOf(2).focus();
      stub.changedElsewhere();
      await settle();
      expect(labelOf(1).value).toBe("my label");
      expect(foldOf(1).open).toBe(true);
      expect(document.activeElement).toBe(labelOf(1));
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      labelOf(1).blur();
      await settle();
      expect(sent(stub).scripts).toEqual([{ ...scriptTwo, label: "my label" }, scriptThree]);
    });

    it("saves typed text into the script it was typed in when the field is left during a pending reload", async () => {
      const stub = await open({ ...SETTINGS, scripts: [scriptOne, scriptTwo, scriptThree] });
      goTo("commands");
      const read = deferred();
      const changed = structuredClone(SETTINGS);
      changed.scripts = [scriptTwo, scriptThree];
      stub.backend.getSettings.mockImplementation(() => read.promise.then(() => structuredClone(changed)));
      typeIn(phraseOf(2), "two typed");
      phraseOf(2).focus();
      stub.changedElsewhere();
      await settle();
      phraseOf(2).blur();
      await settle();
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      read.resolve();
      await settle();
      expect(sent(stub).scripts).toEqual([{ ...scriptTwo, phrase: "two typed" }, scriptThree]);
    });

    it("drops typed text and shows a notice when the script being typed in is removed during a pending reload", async () => {
      const stub = await open({ ...SETTINGS, scripts: [scriptOne, scriptTwo, scriptThree] });
      goTo("commands");
      const read = deferred();
      const changed = structuredClone(SETTINGS);
      changed.scripts = [scriptOne, scriptThree];
      stub.backend.getSettings.mockImplementation(() => read.promise.then(() => structuredClone(changed)));
      typeIn(phraseOf(2), "two typed");
      phraseOf(2).focus();
      stub.changedElsewhere();
      await settle();
      phraseOf(2).blur();
      await settle();
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      read.resolve();
      await settle();
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      expect(scriptsNotice()).toBe("This entry changed elsewhere, so the typed text was dropped.");
      expect(phraseOf(1).value).toBe(scriptOne.phrase);
      expect(phraseOf(2).value).toBe(scriptThree.phrase);
    });

    it("keeps saving an opening prompt when its old field fires change and blur on removal elsewhere", async () => {
      const first = { phrase: "write one", prompt: "Prompt one." };
      const second = { phrase: "write two", prompt: "Prompt two." };
      const writing = { url: "http://127.0.0.1:8000/v1", model: "writer", openings: [first, second] };
      const stub = await open({ ...SETTINGS, writing: structuredClone(writing) });
      goTo("chat");
      const changed = structuredClone({ ...SETTINGS, writing: structuredClone({ ...writing, openings: [second] }) });
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(changed)));
      const old = root.querySelector<HTMLTextAreaElement>('textarea[aria-label="Prompt for “write two”"]') as HTMLTextAreaElement;
      typeIn(old, "typed text");
      old.focus();
      await replaceFiring(() => { stub.changedElsewhere(); });
      expect(sent(stub).writing?.openings).toEqual([{ phrase: "write two", prompt: "typed text" }]);
    });

    it("saves a typed writing key once when its field fires change and blur on every page replacement", async () => {
      const writing = { url: "http://127.0.0.1:8000/v1", model: "writer" };
      const stub = await open({ ...SETTINGS, writing });
      goTo("providers");
      // The desktop never returns a key, only that there is one.
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone({ ...SETTINGS, writing: { ...writing, has_key: true } })));
      typeIn(control("Writing API key", "input"), "made-up");
      control("Writing API key", "input").focus();
      await replaceFiring(() => { stub.changedElsewhere(); });
      expect(stub.backend.saveSettings).toHaveBeenCalledTimes(1);
      expect(sent(stub).writing?.api_key).toBe("made-up");
      expect(control("Writing API key", "input").value).toBe("made-up");
      expect(document.activeElement).toBe(control("Writing API key", "input"));
    });

    it("keeps typed text in the same app style when an earlier app style is removed elsewhere", async () => {
      const appA = { app: "a", prompt: "Prompt A." };
      const appB = { app: "b", prompt: "Prompt B." };
      const appC = { app: "c", prompt: "Prompt C." };
      const writing = { url: "http://127.0.0.1:8000/v1", model: "writer", apps: [appA, appB, appC] };
      const stub = await open({ ...SETTINGS, writing });
      goTo("chat");
      const promptOf = (app: string): HTMLTextAreaElement => root.querySelector<HTMLTextAreaElement>(`textarea[aria-label="Prompt for app “${app}”"]`) as HTMLTextAreaElement;
      const changed = structuredClone({ ...SETTINGS, writing });
      changed.writing = { ...writing, apps: [appB, appC] };
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(changed)));
      typeIn(promptOf("b"), "b typed");
      promptOf("b").focus();
      stub.changedElsewhere();
      await settle();
      expect(promptOf("b").value).toBe("b typed");
      expect(document.activeElement).toBe(promptOf("b"));
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      promptOf("b").blur();
      await settle();
      expect(sent(stub).writing?.apps).toEqual([
        { app: "b", prompt: "b typed" },
        { app: "c", prompt: "Prompt C." },
      ]);
    });

    it("drops typed text and shows a notice when the app style being typed in is replaced by another app's style", async () => {
      const appA = { app: "a", prompt: "Prompt A." };
      const appB = { app: "b", prompt: "Prompt B." };
      const appC = { app: "c", prompt: "Prompt C." };
      const writing = { url: "http://127.0.0.1:8000/v1", model: "writer", apps: [appA, appB, appC] };
      const stub = await open({ ...SETTINGS, writing });
      goTo("chat");
      const changed = structuredClone({ ...SETTINGS, writing });
      changed.writing = { ...writing, apps: [appA, { app: "d", prompt: "Prompt D." }, appC] };
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(changed)));
      const promptOf = (app: string): HTMLTextAreaElement => root.querySelector<HTMLTextAreaElement>(`textarea[aria-label="Prompt for app “${app}”"]`) as HTMLTextAreaElement;
      typeIn(promptOf("b"), "b typed");
      promptOf("b").focus();
      stub.changedElsewhere();
      await settle();
      expect(appStylesNotice()).toBe("This entry changed elsewhere, so the typed text was dropped.");
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      expect(promptOf("d").value).toBe("Prompt D.");
    });

    it.each([
      ["it and an earlier one get titles", [{ app: "a", title: "Mail", prompt: "Prompt A." }, { app: "b", title: "Docs", prompt: "Prompt B." }, { app: "c", prompt: "Prompt C." }]],
      ["it gets a title and an earlier one is removed", [{ app: "b", title: "Docs", prompt: "Prompt B." }, { app: "c", prompt: "Prompt C." }]],
    ])("keeps typed text in the only style for its app when %s elsewhere", async (_outside, apps) => {
      const writing = { url: "http://127.0.0.1:8000/v1", model: "writer", apps: [{ app: "a", prompt: "Prompt A." }, { app: "b", prompt: "Prompt B." }, { app: "c", prompt: "Prompt C." }] };
      const stub = await open({ ...SETTINGS, writing });
      goTo("chat");
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone({ ...SETTINGS, writing: { ...writing, apps } })));
      const prompt = (): HTMLTextAreaElement => root.querySelector<HTMLTextAreaElement>('textarea[aria-label="Prompt for app “b”"]') as HTMLTextAreaElement;
      typeIn(prompt(), "b typed");
      prompt().focus();
      stub.changedElsewhere();
      await settle();
      expect(document.activeElement).toBe(prompt());
      prompt().blur();
      await settle();
      expect(sent(stub).writing?.apps).toEqual(apps.map((style) => (style.app === "b" ? { ...style, prompt: "b typed" } : style)));
    });

    it("keeps a new script's typed phrase out of a script added elsewhere", async () => {
      const stub = await open({ ...SETTINGS, scripts: [scriptOne, scriptTwo] });
      goTo("commands");
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone({ ...SETTINGS, scripts: [scriptOne, scriptTwo, scriptThree] })));
      const newPhrase = (): HTMLInputElement => root.querySelector<HTMLInputElement>('input[aria-label="New script phrase"]') as HTMLInputElement;
      typeIn(newPhrase(), "new typed");
      newPhrase().focus();
      stub.changedElsewhere();
      await settle();
      expect(newPhrase().value).toBe("new typed");
      expect(document.activeElement).toBe(newPhrase());
      expect(phraseOf(3).value).toBe(scriptThree.phrase);
      newPhrase().blur();
      await settle();
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    });

    it("keeps a new app style's typed name out of a style added elsewhere", async () => {
      const apps = [{ app: "a", prompt: "Prompt A." }, { app: "b", prompt: "Prompt B." }];
      const writing = { url: "http://127.0.0.1:8000/v1", model: "writer", apps };
      const stub = await open({ ...SETTINGS, writing });
      goTo("chat");
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone({ ...SETTINGS, writing: { ...writing, apps: [...apps, { app: "c", prompt: "Prompt C." }] } })));
      within(rowOf("App styles"), "Add by name").click();
      const newApp = (): HTMLInputElement => root.querySelector<HTMLInputElement>('input[aria-label="New app"]') as HTMLInputElement;
      typeIn(newApp(), "new typed");
      newApp().focus();
      stub.changedElsewhere();
      await settle();
      expect(newApp().value).toBe("new typed");
      expect(root.querySelector<HTMLInputElement>('input[aria-label="App for “c”"]')?.value).toBe("c");
      (document.activeElement as HTMLElement).blur();
      await settle();
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    });

    it.each([
      ["the app styles stay the same", (changed: Settings) => { changed.color_scheme = "dark"; }],
      ["an earlier app style is removed", (changed: Settings) => {
        const writing = changed.writing;
        if (writing !== null) changed.writing = { ...writing, apps: (writing.apps ?? []).slice(1) };
      }],
    ])("keeps typed text in the right app style when two styles share an app and %s elsewhere", async (outside, change) => {
      const styles = [
        { app: "other", prompt: "Prompt O." },
        { app: "firefox", title: "Mail", prompt: "Prompt A." },
        { app: "firefox", title: "Docs", prompt: "Prompt B." },
      ];
      const writing = { url: "http://127.0.0.1:8000/v1", model: "writer", apps: styles };
      const stub = await open({ ...SETTINGS, writing: structuredClone(writing) });
      goTo("chat");
      const changed = structuredClone({ ...SETTINGS, writing: structuredClone(writing) });
      change(changed);
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(changed)));
      const prompts = (): HTMLTextAreaElement[] =>
        Array.from(root.querySelectorAll<HTMLTextAreaElement>('textarea[aria-label="Prompt for app “firefox”"]'));
      typeIn(prompts()[1] as HTMLTextAreaElement, "Docs typed");
      prompts()[1]?.focus();
      stub.changedElsewhere();
      await settle();
      expect(prompts().map((field) => field.value)).toEqual(["Prompt A.", "Docs typed"]);
      expect(document.activeElement).toBe(prompts()[1]);
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      prompts()[1]?.blur();
      await settle();
      const expected = (outside === "the app styles stay the same" ? styles : styles.slice(1)).map((style) =>
        style.title === "Docs" ? { ...style, prompt: "Docs typed" } : style);
      expect(sent(stub).writing?.apps).toEqual(expected);
    });

    it("saves typed text into the app style it was typed for when the field is left during a pending reload", async () => {
      const appA = { app: "a", prompt: "Prompt A." };
      const appB = { app: "b", prompt: "Prompt B." };
      const appC = { app: "c", prompt: "Prompt C." };
      const writing = { url: "http://127.0.0.1:8000/v1", model: "writer", apps: [appA, appB, appC] };
      const stub = await open({ ...SETTINGS, writing });
      goTo("chat");
      const read = deferred();
      const changed = structuredClone({ ...SETTINGS, writing });
      changed.writing = { ...writing, apps: [appB, appC] };
      stub.backend.getSettings.mockImplementation(() => read.promise.then(() => structuredClone(changed)));
      const prompt = (): HTMLTextAreaElement => root.querySelector<HTMLTextAreaElement>('textarea[aria-label="Prompt for app “b”"]') as HTMLTextAreaElement;
      typeIn(prompt(), "b typed");
      prompt().focus();
      stub.changedElsewhere();
      await settle();
      prompt().blur();
      await settle();
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      read.resolve();
      await settle();
      expect(sent(stub).writing?.apps).toEqual([{ app: "b", prompt: "b typed" }, { app: "c", prompt: "Prompt C." }]);
    });

    it("drops typed text and shows a notice when the app style being typed in is replaced by another app's style during a pending reload", async () => {
      const appA = { app: "a", prompt: "Prompt A." };
      const appB = { app: "b", prompt: "Prompt B." };
      const appC = { app: "c", prompt: "Prompt C." };
      const writing = { url: "http://127.0.0.1:8000/v1", model: "writer", apps: [appA, appB, appC] };
      const stub = await open({ ...SETTINGS, writing });
      goTo("chat");
      const read = deferred();
      const changed = structuredClone({ ...SETTINGS, writing });
      changed.writing = { ...writing, apps: [appA, { app: "d", prompt: "Prompt D." }, appC] };
      stub.backend.getSettings.mockImplementation(() => read.promise.then(() => structuredClone(changed)));
      const promptOf = (app: string): HTMLTextAreaElement => root.querySelector<HTMLTextAreaElement>(`textarea[aria-label="Prompt for app “${app}”"]`) as HTMLTextAreaElement;
      typeIn(promptOf("b"), "b typed");
      promptOf("b").focus();
      stub.changedElsewhere();
      await settle();
      promptOf("b").blur();
      await settle();
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      read.resolve();
      await settle();
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      expect(appStylesNotice()).toBe("This entry changed elsewhere, so the typed text was dropped.");
      expect(promptOf("d").value).toBe("Prompt D.");
    });

    it("keeps typed text in the same script when a script is added before it elsewhere", async () => {
      const stub = await open({ ...SETTINGS, scripts: [scriptOne, scriptTwo] });
      goTo("commands");
      const added = { phrase: "open the calendar", action: "open_url", destination: "https://cal.example", label: null } as const;
      const changed = structuredClone(SETTINGS);
      changed.scripts = [added, scriptOne, scriptTwo];
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(changed)));
      typeIn(phraseOf(2), "two typed");
      phraseOf(2).focus();
      stub.changedElsewhere();
      await settle();
      // The text follows the script it was typed in, now the third one.
      expect(phraseOf(3).value).toBe("two typed");
      expect(document.activeElement).toBe(phraseOf(3));
      phraseOf(3).blur();
      await settle();
      expect(sent(stub).scripts).toEqual([added, scriptOne, { ...scriptTwo, phrase: "two typed" }]);
    });

    it("keeps typed text when the script being typed in is edited elsewhere in its place", async () => {
      const stub = await open({ ...SETTINGS, scripts: [scriptOne, scriptTwo, scriptThree] });
      goTo("commands");
      const changed = structuredClone(SETTINGS);
      changed.scripts = [scriptOne, { ...scriptTwo, destination: "https://news.example/changed" }, scriptThree];
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(changed)));
      typeIn(phraseOf(2), "two typed");
      phraseOf(2).focus();
      stub.changedElsewhere();
      await settle();
      // Same length and every other script unchanged: the script at the same position.
      expect(phraseOf(2).value).toBe("two typed");
      expect(document.activeElement).toBe(phraseOf(2));
      phraseOf(2).blur();
      await settle();
      expect(sent(stub).scripts).toEqual([
        scriptOne,
        { ...scriptTwo, phrase: "two typed", destination: "https://news.example/changed" },
        scriptThree,
      ]);
    });

    it("drops typed text and shows a notice when two identical scripts make the entry ambiguous", async () => {
      const stub = await open({ ...SETTINGS, scripts: [scriptTwo, scriptTwo, scriptThree] });
      goTo("commands");
      const changed = structuredClone(SETTINGS);
      changed.scripts = [scriptTwo, scriptThree];
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(changed)));
      typeIn(phraseOf(2), "two typed");
      phraseOf(2).focus();
      stub.changedElsewhere();
      await settle();
      expect(scriptsNotice()).toBe("This entry changed elsewhere, so the typed text was dropped.");
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    });
  });
});

describe("the ending hint", () => {
  const HINT = "Parakeet may not hear an English ending after speech in another language. Add endings in the language you dictate, like “text einfügen”.";

  const endingNote = (): HTMLParagraphElement | null =>
    root.querySelector('[data-label="ending phrases"] .what > p.note:not([hidden])');

  const cases: [string, Settings, string][] = [
    ["Parakeet on device", local("parakeet_tdt_v3"), HINT],
    ["Nemotron on device by default", local(), ""],
    ["a realtime live recognizer", SETTINGS, ""],
  ];

  it.each(cases)("shows the hint only with %s live", async (_case, settings, hint) => {
    await open(settings);
    goTo("commands");
    const note = endingNote();
    expect(note?.textContent ?? "").toBe(hint);
    if (note !== null) {
      expect(note.hasAttribute("role")).toBe(false);
      expect(note.classList.contains("ok")).toBe(true);
      expect(note.hidden).toBe(false);
    }
  });

  it("follows the live recognizer when the settings change elsewhere", async () => {
    const stub = await open(local());
    goTo("commands");
    expect(endingNote()).toBeNull();
    stub.backend.getSettings.mockImplementation(() => Promise.resolve(local("parakeet_tdt_v3")));
    stub.changedElsewhere();
    await settle();
    expect(endingNote()?.textContent).toBe(HINT);
    stub.backend.getSettings.mockImplementation(() => Promise.resolve(local()));
    stub.changedElsewhere();
    await settle();
    expect(endingNote()).toBeNull();
  });
});

describe("tables", () => {
  it("adds an ending phrase normalized and removes another", async () => {
    const stub = await open();
    goTo("commands");
    const add = rowOf("Ending phrases");
    type(add.querySelector<HTMLInputElement>(".add input") as HTMLInputElement, "  Send   It ");
    choose(add.querySelector<HTMLSelectElement>(".add select") as HTMLSelectElement, "submit");
    (add.querySelector(".add button") as HTMLElement).click();
    await settle();
    const phrases = Array.from(add.querySelectorAll(".table .phrase"), (node) => node.textContent);
    expect(phrases.at(-1)).toBe("“send it”");
    expect(add.querySelector(".table")?.nextElementSibling).toBe(add.querySelector(".trow.add"));
    root.querySelector<HTMLElement>('button[aria-label="Remove “never mind”"]')?.click();
    await settle();
    const expected = structuredClone(SETTINGS);
    expected.endings = {
      "paste that": "paste",
      "write that out": "write",
      submit: "submit",
      "do that": "task",
      "scratch that": "scratch",
      "send it": "submit",
    };
    expect(sent(stub).endings).toEqual(expected.endings);
  });

  it.each([
    ["the same action", "paste that", "paste", true],
    ["a different action", "paste that", "submit", true],
    ["different case and spacing", "  Paste   THAT ", "paste", true],
    ["a new phrase, which also clears the earlier notice", "Hold  On", "submit", false],
  ] as const)("adds an ending phrase given %s only when it is not already listed", async (_name, typed, ending, refused) => {
    await open();
    goTo("commands");
    const table = rowOf("Ending phrases");
    const field = table.querySelector<HTMLInputElement>(".add input") as HTMLInputElement;
    const picker = table.querySelector<HTMLSelectElement>(".add select") as HTMLSelectElement;
    const notice = (): string => table.querySelector(".note:not([hidden])")?.textContent ?? "";
    const phrases = (): (string | null)[] => Array.from(table.querySelectorAll(".table .phrase"), (node) => node.textContent);
    const existing = (): string => table.querySelector<HTMLSelectElement>('select[aria-label="Action for “paste that”"]')?.value ?? "";
    const before = phrases();
    const tryAdd = async (text: string, action: string): Promise<void> => {
      type(field, text);
      choose(picker, action);
      (table.querySelector(".add button") as HTMLElement).click();
      await settle();
    };
    if (!refused) {
      await tryAdd("paste that", "scratch");
      expect(notice()).toBe("“paste that” is already in the list.");
    }
    await tryAdd(typed, ending);
    expect(existing()).toBe("paste");
    if (refused) {
      expect(notice()).toBe("“paste that” is already in the list.");
      expect(field.value).toBe(typed);
      expect(picker.value).toBe(ending);
      expect(phrases()).toEqual(before);
    } else {
      expect(notice()).toBe("");
      expect(field.value).toBe("");
      expect(phrases()).toEqual([...before, "“hold on”"]);
      expect(table.querySelector<HTMLSelectElement>('select[aria-label="Action for “hold on”"]')?.value).toBe("submit");
    }
  });

  it("edits an app and a script, and adds a script from its own form", async () => {
    const stub = await open();
    goTo("commands");
    const app = root.querySelector<HTMLDetailsElement>('details[data-fold="commands/apps/slack/match"]');
    const script = root.querySelector<HTMLDetailsElement>('details[data-fold="commands/scripts/0/label"]');
    if (app) app.open = true;
    if (script) script.open = true;
    type(root.querySelector<HTMLInputElement>('input[aria-label="Executables of slack"]') as HTMLInputElement, "slack, slack.exe");
    type(root.querySelector<HTMLInputElement>('input[aria-label="Label of script 1"]') as HTMLInputElement, "");
    type(root.querySelector<HTMLInputElement>('input[aria-label="New script phrase"]') as HTMLInputElement, "focus slack");
    choose(root.querySelector<HTMLSelectElement>('select[aria-label="New script action"]') as HTMLSelectElement, "focus_app");
    type(root.querySelector<HTMLInputElement>('input[aria-label="New script destination"]') as HTMLInputElement, "slack");
    button("Add script").click();
    await settle();
    const saved = sent(stub);
    expect(saved.apps["slack"]?.executables).toEqual(["slack", "slack.exe"]);
    expect(saved.scripts).toEqual([
      { phrase: "open the docs", action: "open_url", destination: "https://example.com", label: null },
      { phrase: "focus slack", action: "focus_app", destination: "slack", label: null },
    ]);
  });

  it("refuses a duplicate app name inline", async () => {
    await open();
    goTo("commands");
    type(root.querySelector<HTMLInputElement>('input[aria-label="New app name"]') as HTMLInputElement, "slack");
    button("Add app").click();
    expect(root.querySelector(".note[role=alert]:not([hidden])")?.textContent).toBe("An app named slack already exists.");
  });

  const twoApps = {
    firefox: { classes: ["firefox"], executables: [], input_keys: [] },
    slack: { classes: ["Slack"], executables: [], input_keys: [] },
  };
  it.each([
    ["the first app", ["firefox", "slack"], "firefox", true, null, "Remove slack"],
    ["the last app", ["firefox", "slack"], "slack", true, null, "Remove firefox"],
    ["the only app", ["slack"], "slack", true, null, "Add app"],
    ["an app, refused", ["firefox", "slack"], "slack", true, "Thalvi could not apply it.", "Remove slack"],
    ["an app while nothing has focus", ["firefox", "slack"], "slack", false, null, "BODY"],
  ] as const)("after removing %s, focus is on its neighbour's Remove, else Add app", async (_case, apps, removed, focused, refusal, expected) => {
    const stub = await open({ ...SETTINGS, apps: Object.fromEntries(apps.map((name) => [name, twoApps[name]])) });
    if (refusal) stub.backend.saveSettings.mockRejectedValueOnce(refusal);
    goTo("commands");
    const remove = root.querySelector<HTMLButtonElement>(`button[aria-label="Remove ${removed}"]`) as HTMLButtonElement;
    if (focused) remove.focus();
    remove.click();
    await settle();
    const active = document.activeElement as HTMLElement;
    expect(active.getAttribute("aria-label") ?? (active === document.body ? "BODY" : active.textContent)).toBe(expected);
    expect(rowOf("Apps").querySelector(".note:not([hidden])")?.textContent ?? null).toBe(refusal);
  });

  it.each([
    ["the first phrase", SETTINGS.endings, "paste that", true, null, "Remove “write that out”"],
    ["the last phrase", SETTINGS.endings, "never mind", true, null, "Remove “scratch that”"],
    ["the only phrase", { "never mind": "cancel" }, "never mind", true, null, "New ending phrase"],
    ["a phrase, refused", SETTINGS.endings, "never mind", true, "Thalvi could not apply it.", "Remove “never mind”"],
    ["a phrase while nothing has focus", SETTINGS.endings, "never mind", false, null, "BODY"],
  ] as const)("after removing %s, focus is on its neighbour's Remove, else New ending phrase", async (_case, endings, removed, focused, refusal, expected) => {
    const stub = await open({ ...SETTINGS, endings });
    if (refusal) stub.backend.saveSettings.mockRejectedValueOnce(refusal);
    goTo("commands");
    const remove = root.querySelector<HTMLButtonElement>(`button[aria-label="Remove “${removed}”"]`) as HTMLButtonElement;
    if (focused) remove.focus();
    remove.click();
    await settle();
    const active = document.activeElement as HTMLElement;
    expect(active.getAttribute("aria-label") ?? (active === document.body ? "BODY" : active.textContent)).toBe(expected);
    expect(rowOf("Ending phrases").querySelector(".note:not([hidden])")?.textContent ?? null).toBe(refusal);
  });

  const docs = { phrase: "open the docs", action: "open_url", destination: "https://example.com", label: null } as const;
  const news = { phrase: "open the news", action: "open_url", destination: "https://news.example", label: null } as const;
  it.each([
    ["the first script", [docs, news], 1, true, null, "Remove script 1", ["open the news"]],
    ["the last script", [docs, news], 2, true, null, "Remove script 1", ["open the docs"]],
    ["the only script", [docs], 1, true, null, "New script phrase", []],
    ["a script, refused", [docs, news], 2, true, "Thalvi could not apply it.", "Remove script 2", ["open the docs", "open the news"]],
    ["a script while nothing has focus", [docs, news], 2, false, null, "BODY", ["open the docs"]],
  ] as const)("after removing %s, focus is on its neighbour's Remove, else New script phrase", async (_case, scripts, removed, focused, refusal, expected, left) => {
    const stub = await open({ ...SETTINGS, scripts: [...scripts] });
    if (refusal) stub.backend.saveSettings.mockRejectedValueOnce(refusal);
    goTo("commands");
    const remove = root.querySelector<HTMLButtonElement>(`button[aria-label="Remove script ${String(removed)}"]`) as HTMLButtonElement;
    if (focused) remove.focus();
    remove.click();
    await settle();
    const active = document.activeElement as HTMLElement;
    expect(active.getAttribute("aria-label") ?? (active === document.body ? "BODY" : active.textContent)).toBe(expected);
    expect([...root.querySelectorAll<HTMLInputElement>('input[aria-label^="Phrase of script"]')].map((input) => input.value)).toEqual(left);
    expect(rowOf("Scripts").querySelector(".note:not([hidden])")?.textContent ?? null).toBe(refusal);
  });

  it("a script whose Remove gains focus while another script's removal saves keeps it", async () => {
    const mail = { ...news, phrase: "open the mail" };
    const stub = await open({ ...SETTINGS, scripts: [docs, news, mail] });
    let release = (): void => undefined;
    stub.backend.saveSettings.mockReturnValueOnce(new Promise<void>((resolve) => { release = resolve; }));
    goTo("commands");
    const remove = (n: number): HTMLButtonElement => root.querySelector<HTMLButtonElement>(`button[aria-label="Remove script ${String(n)}"]`) as HTMLButtonElement;
    remove(1).focus();
    remove(1).click();
    await settle();
    remove(2).focus();
    release();
    await settle();
    const active = document.activeElement as HTMLElement;
    expect(active.getAttribute("aria-label")).toBe("Remove script 1");
    expect(active.closest(".card")?.querySelector<HTMLInputElement>('input[aria-label^="Phrase of script"]')?.value).toBe("open the news");
  });
});

describe("the wake word picker", () => {
  async function openCapture(settings: Settings = SETTINGS) {
    const stub = await open(settings);
    goTo("listening");
    return stub;
  }
  const WITH_WAKE = "Wake words and keybinds can start dictation.";
  const KEYBOARD = "Only keybinds can start dictation.";
  const PAUSED = "Paused: neither keybinds nor wake words start a capture.";

  // (saved switch, paused, clicked, the desktop refuses with, switch after, sent, status text, notice)
  const switches: [boolean, boolean, boolean, string | null, boolean, boolean | null, string, string][] = [
    [true, false, true, null, false, false, KEYBOARD, ""],
    [false, false, true, null, true, true, WITH_WAKE, ""],
    [true, true, true, null, false, false, PAUSED, ""],
    [true, false, true, "Thalvi could not apply it.", true, false, WITH_WAKE, "Thalvi could not apply it."],
    [false, false, false, null, false, null, KEYBOARD, ""],
  ];

  it.each(switches)("wake words saved %j, paused %j, clicked %j, refused with %j: shows %j, sends %j, says %j", async (saved, paused, clicked, refusal, after, sent, text, notice) => {
    const stub = await openCapture({ ...SETTINGS, wake: { ...SETTINGS.wake, enabled: saved } });
    if (paused) stub.emit({ state: "paused" });
    if (refusal !== null) stub.backend.saveSettings.mockRejectedValue(refusal);
    const input = control("Start dictation by voice", "input");
    expect(input.checked).toBe(saved);
    if (clicked) flip(input);
    await settle();

    expect(input.checked).toBe(after);
    expect(stub.backend.saveSettings.mock.calls.map(([patch]) => patch)).toEqual(sent === null ? [] : [{ wake: { enabled: sent } }]);
    expect(rowOf("Start dictation by voice").querySelector(".what > .state[role=status]")?.textContent).toBe(text);
    expect(rowOf("Start dictation by voice").querySelector(".note:not([hidden])")?.textContent ?? "").toBe(notice);
  });

  it("offers the paste-keys row only where the desktop offers the switch", async () => {
    const stub = await open();
    expect(stub.backend.getPasteKeysSwitch).toHaveBeenCalledTimes(1);
    expect(Array.from(root.querySelectorAll<HTMLElement>(".row")).some((row) => row.dataset["label"] === "paste into the focused window (at your own risk)")).toBe(false);

    stub.backend.getPasteKeysSwitch.mockResolvedValue({ kind: "offered", problem: null });
    document.body.innerHTML = '<div id="settings"></div>';
    root = document.getElementById("settings") as HTMLElement;
    mountSettings(root, stub.backend);
    await settle();
    const input = control("Paste into the focused window (at your own risk)", "input");
    expect(input.checked).toBe(false);

    flip(input);
    await settle();
    expect(stub.backend.saveSettings.mock.calls.map(([patch]) => patch)).toEqual([{ gnome_paste: true }]);
    expect(sent(stub).gnome_paste).toBe(true);
  });

  it("shows the paste-keys row's risk text and the last portal problem on GNOME, also after a dictation refused", async () => {
    const stub = await open();
    stub.backend.getPasteKeysSwitch.mockResolvedValue({ kind: "offered", problem: null });
    document.body.innerHTML = '<div id="settings"></div>';
    root = document.getElementById("settings") as HTMLElement;
    mountSettings(root, stub.backend);
    await settle();
    const row = rowOf("Paste into the focused window (at your own risk)");
    expect(row.textContent).toContain("GNOME doesn't tell Thalvi which window is focused.");
    expect(row.textContent).toContain("Off: dictation stays on the clipboard.");
    expect(row.querySelector(".note:not([hidden])")).toBeNull();

    // The refusal comes during a dictation, while the window stays open.
    stub.backend.getPasteKeysSwitch.mockResolvedValue({
      kind: "offered",
      problem: "GNOME refused Thalvi's request to press keys.",
    });
    stub.emit({ state: "capturing", target: null, committed: "", partial: null, notice: null });
    stub.emit({ state: "listening" });
    await settle();
    expect(rowOf("Paste into the focused window (at your own risk)").querySelector(".note:not([hidden])")?.textContent)
      .toBe("GNOME refused Thalvi's request to press keys.");
  });


  const badge = (label: string): string => rowOf(label).querySelector(".badge")?.textContent ?? "";
  const problem = (label: string): string =>
    rowOf(label).querySelector<HTMLElement>(".note:not([hidden])")?.textContent ?? "";
  const problems = (label: string): string[] =>
    Array.from(rowOf(label).querySelectorAll(".note:not([hidden])"), (shown) => shown.textContent);

  it("shows catalog phrases and downloads the selected dictation head", async () => {
    const stub = await openCapture();
    expect(badge("Wake model (dictation)")).toBe("Ready");
    const dictation = control("Wake model (dictation)", "select");
    expect(Array.from(dictation.options).map((option) => option.textContent)).toEqual([
      "Hey Thalvi — Ready",
      "Hey Mycroft — Not downloaded",
      "Hey Jarvis — Not downloaded",
      "Custom model…",
    ]);
    let finish = (): void => { throw new Error("download has not started"); };
    stub.backend.downloadWakeModel.mockImplementationOnce(() => new Promise<void>((resolve) => { finish = resolve; }));
    choose(dictation, "hey_mycroft");
    await settle();
    expect(stub.backend.downloadWakeModel).toHaveBeenCalledTimes(1);
    expect(stub.backend.downloadWakeModel).toHaveBeenCalledWith("hey_mycroft");
    expect(badge("Wake model (dictation)")).toBe("Downloading…");
    expect(Array.from(dictation.options).map((option) => option.textContent)).toEqual([
      "Hey Thalvi — Ready",
      "Hey Mycroft — Downloading…",
      "Hey Jarvis — Not downloaded",
      "Custom model…",
    ]);
    expect(within(rowOf("Wake model (dictation)"), "Download").hidden).toBe(true);
    finish();
    await settle();
    expect(badge("Wake model (dictation)")).toBe("Ready");
  });

  it("shows a failed download of a picked dictation head and offers Download again", async () => {
    const stub = await openCapture();
    stub.backend.downloadWakeModel.mockRejectedValueOnce("The download broke off.");
    choose(control("Wake model (dictation)", "select"), "hey_mycroft");
    await settle();
    expect(stub.backend.downloadWakeModel).toHaveBeenCalledWith("hey_mycroft");
    expect(problem("Wake model (dictation)")).toBe("The download broke off.");
    expect(badge("Wake model (dictation)")).toBe("Not downloaded");
    expect(within(rowOf("Wake model (dictation)"), "Download").hidden).toBe(false);
    within(rowOf("Wake model (dictation)"), "Download").click();
    await settle();
    expect(badge("Wake model (dictation)")).toBe("Ready");
    expect(problem("Wake model (dictation)")).toBe("");
  });

  it.each([
    ["presses Download", "stays", "Download", "retries"],
    ["picks the model", "stays", "Download", "retries"],
    ["presses Download", "moves to Details", "Details", "retries"],
    ["picks the model", "stays", "Download", "picks a downloaded model"],
  ] as const)("when the user %s, focus %s and the download fails, focus is on %s, and stays in the row when the user %s", async (start, move, expected, then) => {
    const uncached = { ...SETTINGS, wake: { ...SETTINGS.wake, capture: { model: "hey_mycroft", threshold: 0.5 } } };
    const stub = await openCapture(start === "presses Download" ? uncached : SETTINGS);
    let fail = (): void => { throw new Error("download has not started"); };
    stub.backend.downloadWakeModel.mockImplementationOnce(() => new Promise<void>((_, reject) => { fail = () => { reject(new Error("offline")); }; }));
    const picker = control("Wake model (dictation)", "select");
    const download = within(rowOf("Wake model (dictation)"), "Download");
    const folder = rowOf("Threshold (dictation)").closest("details")?.querySelector("summary");
    if (start === "presses Download") {
      download.focus();
      download.click();
    } else {
      picker.focus();
      choose(picker, "hey_mycroft");
    }
    await settle();
    expect(download.hidden).toBe(true);
    expect(document.activeElement).toBe(picker);
    if (move === "moves to Details") folder?.focus();
    fail();
    await settle();

    expect(problem("Wake model (dictation)")).toBe("offline");
    expect(download.hidden).toBe(false);
    expect(document.activeElement).toBe(expected === "Details" ? folder : download);
    if (then === "picks a downloaded model") {
      choose(picker, "hey_thalvi");
      await settle();
      expect(download.hidden).toBe(true);
      expect(document.activeElement).toBe(picker);
      return;
    }
    (document.activeElement as HTMLElement).click();
    await settle();
    expect(stub.backend.downloadWakeModel).toHaveBeenCalledTimes(expected === "Details" ? 1 : 2);
  });

  it("does not download a dictation head the user picks that is already cached", async () => {
    const stub = await openCapture({ ...SETTINGS, wake: { ...SETTINGS.wake, capture: { model: "hey_mycroft", threshold: 0.5 } } });
    choose(control("Wake model (dictation)", "select"), "hey_thalvi");
    await settle();
    expect(stub.backend.downloadWakeModel).not.toHaveBeenCalled();
    expect(badge("Wake model (dictation)")).toBe("Ready");
  });

  it("says the wake model state is unknown when the read fails and replaces it when a read works", async () => {
    const stub = stubBackend(SETTINGS);
    stub.backend.listWakeModels.mockRejectedValueOnce(new Error("The wake model list could not be read."));
    mountSettings(root, stub.backend);
    await settle();
    goTo("listening");
    expect(badge("Wake model (dictation)")).toBe("Unknown");
    expect(problem("Wake model (dictation)")).toBe("The wake model list could not be read.");
    expect(Array.from(control("Wake model (dictation)", "select").options).map((option) => option.textContent)).toEqual([
      "Hey Thalvi — Unknown",
      "Hey Mycroft — Unknown",
      "Hey Jarvis — Unknown",
      "Custom model…",
    ]);
    stub.backend.listWakeModels.mockResolvedValueOnce(structuredClone(WAKE_MODELS_INFO));
    stub.emit({ state: "loading", notice: "Loading." });
    await settle();
    expect(badge("Wake model (dictation)")).toBe("Ready");
    expect(problem("Wake model (dictation)")).toBe("");
    expect(Array.from(control("Wake model (dictation)", "select").options).map((option) => option.textContent)).toEqual([
      "Hey Thalvi — Ready",
      "Hey Mycroft — Not downloaded",
      "Hey Jarvis — Not downloaded",
      "Custom model…",
    ]);
  });

  it("keeps the failed read error through picker changes and a refused save until a read works", async () => {
    const stub = stubBackend(SETTINGS);
    stub.backend.listWakeModels.mockRejectedValue(new Error("The wake model list could not be read."));
    mountSettings(root, stub.backend);
    await settle();
    goTo("listening");
    const option = control("Wake model (dictation)", "select").options[0];
    stub.emit({ state: "loading", notice: "Loading." });
    await settle();
    expect(control("Wake model (dictation)", "select").options[0]).toBe(option);
    choose(control("Wake model (dictation)", "select"), "hey_mycroft");
    await settle();
    expect(sent(stub).wake.capture.model).toBe("hey_mycroft");
    expect(badge("Wake model (dictation)")).toBe("Unknown");
    expect(problems("Wake model (dictation)")).toEqual(["The wake model list could not be read."]);

    stub.backend.saveSettings.mockRejectedValueOnce("Permission denied.");
    choose(control("Wake model (dictation)", "select"), "hey_jarvis");
    await settle();
    expect(problems("Wake model (dictation)")).toEqual(["The wake model list could not be read.", "Permission denied."]);

    stub.backend.listWakeModels.mockResolvedValue(structuredClone(WAKE_MODELS_INFO));
    stub.emit({ state: "listening" });
    await settle();
    expect(badge("Wake model (dictation)")).toBe("Not downloaded");
    expect(problems("Wake model (dictation)")).toEqual(["Permission denied."]);
  });

  it("ignores an older read that finishes after a newer one", async () => {
    const stub = stubBackend(SETTINGS);
    let failOld: (error: Error) => void = () => undefined;
    let finishNew: (models: WakeModelInfo[]) => void = () => undefined;
    stub.backend.listWakeModels
      .mockImplementationOnce(() => new Promise((_, reject) => { failOld = reject; }))
      .mockImplementationOnce(() => new Promise((resolve) => { finishNew = resolve; }));
    mountSettings(root, stub.backend);
    await settle();
    stub.emit({ state: "loading", notice: "Loading." });
    finishNew(structuredClone(WAKE_MODELS_INFO));
    await settle();
    goTo("listening");
    expect(badge("Wake model (dictation)")).toBe("Ready");
    failOld(new Error("The old read failed."));
    await settle();
    expect(badge("Wake model (dictation)")).toBe("Ready");
    expect(problem("Wake model (dictation)")).toBe("");
  });

  it("shows a dictation model downloaded while the window stayed open and drops its failed download", async () => {
    const settings = {
      ...SETTINGS,
      wake: { ...SETTINGS.wake, capture: { model: "hey_jarvis", threshold: 0.5 } },
    };
    const stub = await openCapture(settings);
    expect(badge("Wake model (dictation)")).toBe("Not downloaded");
    stub.backend.downloadWakeModel.mockRejectedValueOnce("The download broke off.");
    within(rowOf("Wake model (dictation)"), "Download").click();
    await settle();
    expect(problems("Wake model (dictation)")).toEqual(["The download broke off."]);
    stub.backend.listWakeModels.mockResolvedValueOnce(
      WAKE_MODELS_INFO.map((info) => ({ ...info, cached: info.cached || info.name === "hey_jarvis" })),
    );
    stub.emit({ state: "loading", notice: "Downloading the wake word model." });
    await settle();
    expect(badge("Wake model (dictation)")).toBe("Ready");
    expect(problems("Wake model (dictation)")).toEqual([]);
    expect(Array.from(control("Wake model (dictation)", "select").options).map((option) => option.textContent)).toEqual([
      "Hey Thalvi — Ready",
      "Hey Mycroft — Not downloaded",
      "Hey Jarvis — Ready",
      "Custom model…",
    ]);
  });

  it("leaves the wake pickers alone when a state change finds nothing new on disk", async () => {
    const stub = await openCapture();
    const option = control("Wake model (dictation)", "select").options[0];
    stub.emit({ state: "loading", notice: "Loading." });
    await settle();
    expect(stub.backend.listWakeModels.mock.calls.length).toBeGreaterThan(1);
    expect(control("Wake model (dictation)", "select").options[0]).toBe(option);
  });

  it("shows catalog choices in the dictation picker", async () => {
    await openCapture();
    const dictation = control("Wake model (dictation)", "select");
    expect(Array.from(dictation.options).filter((option) => option.disabled)).toEqual([]);
  });

  it("moves the threshold to the chosen catalog phrase's default and saves it", async () => {
    const stub = await openCapture({ ...SETTINGS, wake: { ...SETTINGS.wake, capture: { model: "hey_thalvi", threshold: 0.9 } } });
    const shown = (): string => rowOf("Threshold (dictation)").querySelector("output")?.textContent ?? "";
    expect(shown()).toBe("0.90");
    choose(control("Wake model (dictation)", "select"), "hey_jarvis");
    expect(shown()).toBe("0.50");
    choose(control("Wake model (dictation)", "select"), "hey_thalvi");
    expect(shown()).toBe("0.70");
    await settle();
    await settle();
    expect(sent(stub).wake.capture).toEqual({ model: "hey_thalvi", threshold: 0.7 });
  });

  it("shows the picked custom file name and saves its path", async () => {
    const stub = await openCapture();
    choose(control("Wake model (dictation)", "select"), "__custom");
    within(rowOf("Wake model (dictation)"), "Browse…").click();
    await settle();
    expect(stub.backend.pickWakeModelFile).toHaveBeenCalledTimes(1);
    expect(rowOf("Wake model (dictation)").textContent).toContain("custom.onnx");
    await settle();
    await settle();
    expect(stub.backend.validateWakeModels).toHaveBeenCalledWith("/models/custom.onnx");
    expect(sent(stub).wake.capture.model).toBe("/models/custom.onnx");
  });

  it("shows an invalid custom file at once and does not save it", async () => {
    const stub = await openCapture();
    stub.backend.pickWakeModelFile.mockResolvedValue("/models/bad.onnx");
    choose(control("Wake model (dictation)", "select"), "__custom");
    within(rowOf("Wake model (dictation)"), "Browse…").click();
    await settle();
    expect(problem("Wake model (dictation)")).toBe("The wake model /models/bad.onnx could not be loaded: not a wake model.");
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
  });

  it("shows a saved custom file by name when Settings opens", async () => {
    await openCapture({
      ...SETTINGS,
      wake: { capture: { model: "/models/mine.onnx", threshold: 0.5 }, enabled: true },
    });
    expect(control("Wake model (dictation)", "select").value).toBe("__custom");
    expect(rowOf("Wake model (dictation)").textContent).toContain("mine.onnx");
  });
});

describe("recognition replacements", () => {
  function field(label: string): HTMLInputElement {
    const input = rowOf("Replacements").querySelector<HTMLInputElement>(`input[aria-label="${label}"]`);
    if (!input) throw new Error(`no field ${label}`);
    return input;
  }

  it("adds a replacement under the word list and removes it through the settings patch", async () => {
    const stub = await open({ ...SETTINGS, stt: { ...stt([device()]), phrases: ["Thalvi"] } });
    goTo("recognition");
    expect(rowOf("Word list").nextElementSibling).toBe(rowOf("Replacements"));
    type(field("Heard phrase"), "get hub");
    type(field("Written replacement"), " GitHub ");
    within(rowOf("Replacements"), "Add").click();
    await settle();
    expect(stub.backend.saveSettings).toHaveBeenLastCalledWith({
      stt: { replacements: [{ heard: "get hub", written: " GitHub " }] },
    });
    expect(rowOf("Replacements").textContent).toContain("GitHub");
    expect(field("Written replacement").value).toBe("");
    const remove = rowOf("Replacements").querySelector<HTMLButtonElement>('[aria-label="Remove replacement for get hub"]');
    if (!remove) throw new Error("no remove button for get hub");
    remove.click();
    await settle();
    expect(stub.backend.saveSettings).toHaveBeenLastCalledWith({ stt: { replacements: null } });
    expect(rowOf("Replacements").textContent).not.toContain("GitHub");
    expect(sent(stub).stt.phrases).toEqual(["Thalvi"]);
  });

  it("shows a refused replacement inline and keeps both fields", async () => {
    const stub = await open({
      ...SETTINGS, stt: { ...stt([device()]), replacements: [{ heard: "get hub", written: "GitHub" }] },
    });
    goTo("recognition");
    const refusal = "Each heard phrase must be unique, ignoring case, within one app.";
    stub.backend.saveSettings.mockRejectedValueOnce(refusal);
    type(field("Heard phrase"), "GET HUB");
    type(field("Written replacement"), "github again");
    within(rowOf("Replacements"), "Add").click();
    await settle();
    const problem = rowOf("Replacements").querySelector<HTMLElement>('[role="alert"]');
    expect(problem?.hidden).toBe(false);
    expect(problem?.textContent).toBe(refusal);
    expect(field("Heard phrase").value).toBe("GET HUB");
    expect(field("Written replacement").value).toBe("github again");
    expect(rowOf("Replacements").querySelectorAll('button[aria-label^="Remove replacement"]')).toHaveLength(1);
    expect(stub.applied()).toHaveLength(0);
  });

  it("adds a replacement limited to one app and shows the app on its row", async () => {
    const stub = await open({
      ...SETTINGS,
      apps: { t3code: { classes: ["t3code"], executables: [], input_keys: [] } },
      stt: { ...stt([device()]) },
    });
    goTo("recognition");
    type(field("Heard phrase"), "neon");
    type(field("Written replacement"), "Gemini 4 Neon");
    const appSelect = rowOf("Replacements").querySelector<HTMLSelectElement>('select[aria-label="App for this replacement"]');
    if (!appSelect) throw new Error("no app select");
    appSelect.value = "t3code";
    within(rowOf("Replacements"), "Add").click();
    await settle();
    expect(stub.backend.saveSettings).toHaveBeenLastCalledWith({
      stt: { replacements: [{ heard: "neon", written: "Gemini 4 Neon", app: "t3code" }] },
    });
    expect(rowOf("Replacements").textContent).toContain("t3code");
  });

  it("removes one of two entries with the same heard in different apps", async () => {
    const stub = await open({
      ...SETTINGS,
      apps: {
        one: { classes: ["one"], executables: [], input_keys: [] },
        two: { classes: ["two"], executables: [], input_keys: [] },
      },
      stt: { ...stt([device()]), replacements: [
        { heard: "neon", written: "A", app: "one" },
        { heard: "neon", written: "B", app: "two" },
      ] },
    });
    goTo("recognition");
    const removes = rowOf("Replacements").querySelectorAll<HTMLButtonElement>('button[aria-label^="Remove replacement"]');
    expect(removes).toHaveLength(2);
    removes[0]?.click();
    await settle();
    expect(stub.backend.saveSettings).toHaveBeenLastCalledWith({
      stt: { replacements: [{ heard: "neon", written: "B", app: "two" }] },
    });
  });

  it("shows the unavailable reason, disables the app choice and still lists saved app entries", async () => {
    const reason = "GNOME doesn't say which app you're in, so app styles don't apply here.";
    const stub = stubBackend({
      ...SETTINGS,
      apps: { t3code: { classes: ["t3code"], executables: [], input_keys: [] } },
      stt: { ...stt([device()]), replacements: [
        { heard: "neon", written: "Gemini 4 Neon", app: "t3code" },
        { heard: "get hub", written: "GitHub" },
      ] },
    });
    stub.backend.getAppStylesUnavailable.mockResolvedValue(reason);
    mountSettings(root, stub.backend);
    await settle();
    goTo("recognition");
    const row = rowOf("Replacements");
    expect(row.textContent).toContain(reason);
    expect(row.textContent).toContain("t3code");
    expect(row.textContent).toContain("Everywhere");
    const appSelect = row.querySelector<HTMLSelectElement>('select[aria-label="App for this replacement"]');
    expect(appSelect?.disabled).toBe(true);
  });
});

describe("the word list", () => {
  const FAVOURED = "Names and terms, added one at a time.";
  const VULKAN_TITLE = "Whisper Turbo · Vulkan GPU (experimental)";
  const cant = (name: string): string => `${name} can't use the word list`;

  async function openWordList(phrases?: string[]) {
    const stub = await open({ ...SETTINGS, stt: { ...stt([device()]), ...(phrases ? { phrases } : {}) } });
    goTo("recognition");
    return stub;
  }

  function chips(): string[] {
    return Array.from(rowOf("Word list").querySelectorAll(".chip > span")).map((chip) => chip.textContent);
  }

  function wordHint(): string {
    return rowOf("Word list").querySelector(".what small")?.textContent ?? "";
  }

  function listedModels() {
    return [
      { ...NEMOTRON },
      { ...UNIFIED },
      { ...NEMOTRON, name: "parakeet_tdt_v3", title: "Parakeet TDT v3" },
      { ...WHISPER },
      { ...WHISPER, name: "whisper_turbo_vulkan", title: VULKAN_TITLE },
    ];
  }

  async function add(word: string, by: "plus" | "enter" = "plus"): Promise<void> {
    const box = rowOf("Word list").querySelector('input[aria-label="New word"]') as HTMLInputElement;
    type(box, word);
    if (by === "enter") box.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    else (rowOf("Word list").querySelector('button[aria-label="Add the word"]') as HTMLButtonElement).click();
    await settle();
  }

  it("keeps the list available, edits terms, and saves them locally", async () => {
    const stub = await openWordList();
    expect(rowOf("Word list").hidden).toBe(false);
    await add("  Cybrex2 ");
    await add("Thalvi", "enter");
    expect(chips()).toEqual(["Cybrex2", "Thalvi"]);
    await settle();
    await settle();
    expect(sent(stub).stt.phrases).toEqual(["Cybrex2", "Thalvi"]);
  });

  it.each(["saved", "still saving"] as const)("keeps a word added during a slow reload, %s when the reload ends", async (save) => {
    const stub = await openWordList(["Alpha"]);
    stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(stub.applied().at(-1) ?? { ...SETTINGS, stt: { ...stt([device()]), phrases: ["Alpha"] } })));
    const listing = deferred();
    stub.backend.listMicrophones.mockImplementationOnce(() => listing.promise.then(() => []));
    const saving = deferred();
    const accept = stub.backend.saveSettings.getMockImplementation();
    if (save === "still saving") {
      stub.backend.saveSettings.mockImplementationOnce(async (patch) => {
        await saving.promise;
        await accept?.(patch);
      });
    }

    stub.changedElsewhere();
    await settle();
    await add("Beta");
    listing.resolve();
    await settle();
    saving.resolve();
    await settle();
    expect(chips()).toEqual(["Alpha", "Beta"]);

    await add("Gamma");
    expect(sent(stub).stt.phrases).toEqual(["Alpha", "Beta", "Gamma"]);
  });

  it("shows saved terms and removes them", async () => {
    const stub = await openWordList(["Cybrex2", "Thalvi"]);
    expect(chips()).toEqual(["Cybrex2", "Thalvi"]);
    (rowOf("Word list").querySelector('button[aria-label="Remove Cybrex2"]') as HTMLButtonElement).click();
    await settle();
    expect(chips()).toEqual(["Thalvi"]);
    await settle();
    await settle();
    expect(sent(stub).stt.phrases).toEqual(["Thalvi"]);
  });

  it("offers the list to direct recognizers that announce phrase boosting", async () => {
    const stub = stubBackend({ ...SETTINGS, stt: stt([{ ...SERVER, active: true }]) });
    stub.backend.wordListSupport.mockResolvedValue(false);
    mountSettings(root, stub.backend);
    await settle();
    expect(stub.backend.wordListSupport).toHaveBeenCalledWith(expect.objectContaining({ kind: "realtime" }));
    expect(rowOf("Word list").classList.contains("off")).toBe(false);
    expect(wordHint()).toBe(cant("Realtime speech server"));
  });

  const ACTIVE_USES_WORDS: [string, SpeechEntry, string][] = [
    ["An after-you-stop entry", { ...GATEWAY, active: true }, `${GATEWAY.name} uses this word list.`],
    ["A long-named after-you-stop entry", { ...GATEWAY, name: "An after-you-stop recognizer whose name is long", active: true }, "This recognizer uses this word list."],
  ];

  it.each(ACTIVE_USES_WORDS)("%s uses the word list when active", async (_case, entry, expected) => {
    const stub = stubBackend({ ...SETTINGS, stt: stt([entry]) });
    mountSettings(root, stub.backend);
    await settle();
    expect(wordHint()).toBe(expected);
    expect(stub.backend.wordListSupport).not.toHaveBeenCalled();
    expect((rowOf("Word list").querySelector('input[aria-label="New word"]') as HTMLInputElement).disabled).toBe(false);
  });

  it.each([
    ["Whisper Turbo on the CPU", "whisper_turbo_cpu", FAVOURED],
    ["Whisper Turbo on the Vulkan GPU", "whisper_turbo_vulkan", FAVOURED],
    ["Nemotron", "nemotron_160ms", FAVOURED],
    ["Parakeet", "parakeet_tdt_v3", FAVOURED],
    ["no model", undefined, FAVOURED],
    ["a model folder", "/models/mine", FAVOURED],
  ] as const)("with %s active, the word list hint says whether that recognizer uses it", async (_name, model, expected) => {
    const stub = stubBackend({ ...SETTINGS, stt: stt([device(model)]) });
    stub.backend.listSpeechModels.mockResolvedValue(listedModels());
    mountSettings(root, stub.backend);
    await settle();
    expect(wordHint()).toBe(expected);
    expect(rowOf("Word list").hidden).toBe(false);
    expect(rowOf("Word list").classList.contains("off")).toBe(false);
    expect((rowOf("Word list").querySelector('input[aria-label="New word"]') as HTMLInputElement).disabled).toBe(false);
  });

});

describe("learning from corrections", () => {
  const LIMIT = "Thalvi can't reach this desktop's accessibility service.";
  const DESCRIPTION = [
    "Keeps your fixes to a paste and suggests names.",
    "Reads the field you pasted into, for 5 minutes.",
  ];
  const SUGGESTION = { word: "Cybrex2", heard: "Cyber X2" };

  async function openLearning(limit: string | null = null, suggestions = [SUGGESTION]) {
    const stub = stubBackend();
    stub.learningChanged({ suggestions: structuredClone(suggestions), limit });
    mountSettings(root, stub.backend);
    await settle();
    goTo("recognition");
    return stub;
  }

  const suggestions = (): HTMLElement[] => Array.from(rowOf("Word list").querySelectorAll<HTMLElement>(".suggestion"));
  const suggestedLabel = (): HTMLElement | null => rowOf("Word list").querySelector<HTMLElement>(".suggested");

  it("saves the switch with its explanation and shows why watching is not available", async () => {
    const stub = await openLearning(null, []);
    const input = control("Learn from my corrections", "input");
    expect(input.checked).toBe(false);
    expect(Array.from(rowOf("Learn from my corrections").querySelectorAll(".what small"), (line) => line.textContent)).toEqual(DESCRIPTION);
    expect(rowOf("Learn from my corrections").querySelector(".ctl input[type=checkbox]")).not.toBeNull();
    expect(rowOf("Learn from my corrections").textContent).not.toContain(LIMIT);

    flip(input);
    await settle();
    expect(sent(stub).stt.learn_from_corrections).toBe(true);

    stub.learningChanged({ suggestions: [], limit: LIMIT });
    await settle();
    expect(rowOf("Learn from my corrections").textContent).toContain(LIMIT);
  });

  it("lists a corrected name under the word list and follows the change event", async () => {
    const stub = await openLearning();
    expect(suggestedLabel()?.textContent).toBe("Suggested");
    expect(suggestedLabel()?.hidden).toBe(false);
    expect(suggestions()).toHaveLength(1);
    const line = suggestions()[0]?.querySelector<HTMLElement>(".trow");
    expect(line?.querySelector(".badge")?.textContent).toBe("Cybrex2");
    expect(suggestions()[0]?.querySelector("small")?.textContent).toBe("(you corrected “Cyber X2”)");
    expect(within(suggestions()[0] as HTMLElement, "Add").closest(".trow")).toBe(line);
    expect(within(suggestions()[0] as HTMLElement, "Dismiss").closest(".trow")).toBe(line);
    expect(suggestions()[0]?.textContent).toContain("Cybrex2");
    expect(suggestions()[0]?.textContent).toContain("(you corrected “Cyber X2”)");

    stub.learningChanged({ suggestions: [{ word: "Thalvi", heard: "Talvi" }], limit: null });
    await settle();
    expect(suggestions()).toHaveLength(1);
    expect(suggestions()[0]?.textContent).toContain("Thalvi");
    expect(suggestions()[0]?.textContent).toContain("(you corrected “Talvi”)");

    stub.learningChanged({ suggestions: [], limit: null });
    await settle();
    expect(suggestions()).toEqual([]);
    expect(suggestedLabel()?.hidden).toBe(true);
    expect(stub.backend.getLearning).toHaveBeenCalled();
  });

  it("adds a suggested name to the word list when Add is chosen", async () => {
    const stub = await openLearning();
    within(suggestions()[0] as HTMLElement, "Add").click();
    await settle();
    expect(stub.backend.acceptSuggestion).toHaveBeenCalledExactlyOnceWith("Cybrex2");
    expect(Array.from(rowOf("Word list").querySelectorAll(".chip > span")).map((chip) => chip.textContent)).toEqual(["Cybrex2"]);
    expect(suggestions()).toEqual([]);
  });

  it("takes a suggestion away without adding it when Dismiss is chosen", async () => {
    const stub = await openLearning();
    within(suggestions()[0] as HTMLElement, "Dismiss").click();
    await settle();
    expect(stub.backend.dismissSuggestion).toHaveBeenCalledExactlyOnceWith("Cybrex2");
    expect(suggestions()).toEqual([]);
    expect(rowOf("Word list").querySelectorAll(".chip")).toHaveLength(0);
  });
});

const CYBREX: SpeechEntry = {
  kind: "realtime",
  id: "cybrex2",
  name: "Cybrex2",
  active: false,
  address: "ws://100.64.0.2:8012",
  model: "nemotron",
  has_key: true,
};
const GATEWAY: SpeechEntry = {
  kind: "open_ai",
  id: "gateway",
  name: "LLM Gateway",
  active: false,
  address: "https://gw.example/v1",
  model: "whisper-1",
  request: "transcriptions",
  language: "",
};

const WRITING = { url: "http://127.0.0.1:8000/v1", model: "glimmer" };

/** A realtime recognizer in use, another recognizer, the on-device model and an after-you-stop server, with a writing endpoint set. */
function several(): Settings {
  return { ...SETTINGS, writing: WRITING, stt: stt([{ ...SERVER }, { ...CYBREX }, device(undefined, false), { ...GATEWAY }]) };
}

/** Servers only, so Recognition lets you add an on-device model. */
function serversOnly(): Settings {
  return { ...several(), stt: stt([{ ...SERVER }, { ...GATEWAY }]) };
}

const editorEl = (): HTMLElement => root.querySelector(".editor") as HTMLElement;
const editButton = (name: string): HTMLButtonElement => root.querySelector(`button[aria-label="Edit ${name}"]`) as HTMLButtonElement;
const summaryText = (): string => recognition().querySelector(".next-dictation")?.textContent ?? "";
const recovery = (): HTMLElement => recognition().querySelector(".next-dictation + div") as HTMLElement;
/** The "Applied." under the list, which a removal leaves. */
const listApplied = (): HTMLElement => providers().querySelector(".trow.add-recognizer + .applied") as HTMLElement;
const REFUSED = "The settings could not be saved.";

describe("the Recognition page", () => {
  async function openSeveral() {
    const stub = await open(several());
    goTo("recognition");
    return stub;
  }

  const CANT_KEEP_UP: Status = {
    state: "failed",
    notice: "This computer can't keep up with Nemotron Streaming. Nothing was delivered.",
    headline: "Nemotron Streaming is too slow",
    causes: [],
    kind: "recognizer",
    offer: { name: "parakeet_tdt_v3", title: "Parakeet TDT v3" },
  };
  const LIGHTER = "Use Parakeet TDT v3 (lighter on this computer)";

  it("offers the lighter on-device model after a cant-keep-up failure and switches through the desktop", async () => {
    const stub = await open(local("nemotron_160ms"));
    goTo("recognition");
    stub.emit(CANT_KEEP_UP);
    await settle();
    button(LIGHTER).click();
    await settle();
    expect(stub.backend.useLighterModel).toHaveBeenCalledExactlyOnceWith("parakeet_tdt_v3");
  });

  it("keeps the model in use and says why when the lighter model cannot be downloaded", async () => {
    const stub = await open(local("nemotron_160ms"));
    goTo("recognition");
    const message = "Could not download the speech model. Check the internet connection and try again.";
    stub.backend.useLighterModel.mockRejectedValueOnce(new DownloadFailure(message, ["connection refused"]));
    stub.emit(CANT_KEEP_UP);
    await settle();
    button(LIGHTER).click();
    await settle();
    expect(recognition().textContent).toContain(message);
    expect(summaryText()).toContain("Nemotron Streaming");
    expect(stub.applied().length).toBe(0);
  });

  it("shows the lighter model's download and cancels it, keeping the old model in use", async () => {
    const stub = await open(local("nemotron_160ms"));
    goTo("recognition");
    let stop: () => void = () => {
      throw new Error("the download has not started");
    };
    stub.backend.useLighterModel.mockImplementationOnce(
      () =>
        new Promise<void>((_, reject) => {
          stop = () => {
            reject(new DownloadFailure("The download was cancelled.", []));
          };
        }),
    );
    stub.backend.cancelSpeechDownload.mockImplementationOnce(() => {
      stop();
      return Promise.resolve();
    });
    stub.emit(CANT_KEEP_UP);
    await settle();
    button(LIGHTER).click();
    await settle();
    expect([button(LIGHTER).disabled, button(LIGHTER).getAttribute("aria-disabled")]).toEqual([false, "true"]);
    const meter = recovery().querySelector("progress") as HTMLProgressElement;
    expect(meter.hidden).toBe(false);
    expect(recovery().textContent).toContain("Checking files…");
    stub.speechProgress({ name: "parakeet_tdt_v3", percent: 42, status: "downloading", message: null, causes: [] });
    await settle();
    expect(recovery().textContent).toContain("Downloading… 42%");
    const cancel = within(recovery(), "Cancel");
    expect(cancel.hidden).toBe(false);
    cancel.focus();
    cancel.click();
    expect([cancel.disabled, cancel.getAttribute("aria-disabled")]).toEqual([false, "true"]);
    await settle();
    expect(stub.backend.cancelSpeechDownload).toHaveBeenCalledExactlyOnceWith("parakeet_tdt_v3");
    expect(recovery().textContent).toContain("Download cancelled. Nemotron Streaming is still the model.");
    expect(meter.hidden).toBe(true);
    expect([button(LIGHTER).disabled, button(LIGHTER).hasAttribute("aria-disabled"), document.activeElement]).toEqual([false, false, button(LIGHTER)]);
    expect(summaryText()).toContain("Nemotron Streaming");
    expect(stub.applied().length).toBe(0);
  });

  it("takes the offer away when the failure stops carrying one", async () => {
    const stub = await open(local("nemotron_160ms"));
    goTo("recognition");
    stub.emit(CANT_KEEP_UP);
    await settle();
    expect(root.textContent).toContain(LIGHTER);
    (root.querySelector("footer.bar button[aria-label='Dismiss error']") as HTMLButtonElement).click();
    await settle();
    expect(stub.backend.dismissError).toHaveBeenCalled();
    stub.emit({ ...CANT_KEEP_UP, offer: null });
    await settle();
    expect(button(LIGHTER).hidden).toBe(true);
    expect(root.querySelector("footer.bar")?.textContent).not.toContain(CANT_KEEP_UP.notice);
  });

  it("shows the recognizers in one labelled radio group under the next dictation, then the word list", async () => {
    await openSeveral();
    const heads = Array.from(recognition().querySelectorAll<HTMLElement>(".grp")).map((box) => {
      const head = box.querySelector<HTMLElement>(".row") as HTMLElement;
      return [head.querySelector(".what > :first-child")?.textContent, head.querySelector(".what small")?.textContent];
    });
    expect(heads).toEqual([
      ["Recognizer", "The one that turns your speech into text."],
      ["Word list", "Names and terms, added one at a time."],
      ["Free memory when idle", "Unloads the speech and writing models."],
    ]);
    const first = recognition().querySelector(".grp") as HTMLElement;
    const body = first.querySelector(":scope > .grp-body") as HTMLElement;
    expect(Array.from(body.children).filter((node) => !(node as HTMLElement).hidden && node.textContent !== "").map((node) => node.className)).toEqual(["row", "recognizer-status", "choices", "trow add-recognizer off", "trow settings-jump"]);
    expect(summaryText()).toBe("Next dictation: Realtime speech server · text arrives as you speak · Ready");
    expect(choices().getAttribute("role")).toBe("radiogroup");
    expect(document.getElementById(choices().getAttribute("aria-labelledby") ?? "")?.textContent).toBe("Recognizer");
    for (const hint of recognition().querySelectorAll<HTMLElement>(".grp .what small")) expect(hint.textContent.length).toBeLessThanOrEqual(HINT_BUDGET);
    expect(Array.from(recognition().querySelectorAll("select"), (select) => select.getAttribute("aria-label"))).toEqual(["Model for On this computer", "App for this replacement", null]);
    expect(recognition().textContent).not.toContain("Live streams.");
  });

  it("lists On this computer first, then the servers in saved order, each named by its radio, with only the one in use checked", async () => {
    await open({ ...several(), stt: stt([{ ...SERVER }, { ...GATEWAY }, device(undefined, false), { ...CYBREX }]) });
    goTo("recognition");
    expect(shownNames()).toEqual(["On this computer", "Realtime speech server", "LLM Gateway", "Cybrex2"]);
    expect(checkedNames()).toEqual(["Realtime speech server"]);
    expect(Array.from(choices().querySelectorAll<HTMLElement>(".choice"), (choice) => choice.dataset["on"])).toEqual(["false", "true", "false", "false"]);
    for (const name of shownNames()) expect(radioOf(name).labels?.[0]?.textContent).toBe(name);
  });

  it.each([
    ["Realtime speech server", "127.0.0.1:8012 · nemotron"],
    ["Cybrex2", "100.64.0.2:8012 · nemotron · key saved"],
    ["LLM Gateway", "gw.example · whisper-1 · after you stop"],
  ])("shows %s with where it runs, its model, when text arrives and a saved key, and only an Edit", async (name, detail) => {
    await openSeveral();
    goTo("providers");
    const row = serverRow(name);
    expect(row.querySelector("small")?.textContent).toBe(detail);
    expect(choiceNamed(name).querySelector('button[aria-label^="Edit "]')).toBeNull();
    expect(Array.from(row.querySelectorAll("button")).filter((node) => !node.hidden).map((node) => [node.textContent, node.getAttribute("aria-label"), node.getAttribute("aria-expanded")])).toEqual([["Edit", `Edit ${name}`, "false"]]);
    expect(row.querySelector("input[type=checkbox]")).toBeNull();
  });

  it("switches the recognizer from either page and keeps the previous choice and focus on refusal", async () => {
    const stub = await openSeveral();
    const order = shownNames();
    radioOf("Cybrex2").focus();
    use("Cybrex2");
    await settle();
    expect(stub.backend.saveSettings).toHaveBeenCalledTimes(1);
    expect(sent(stub).stt.entries.map((entry) => [entry.name, entry.active])).toEqual([
      ["Realtime speech server", false],
      ["Cybrex2", true],
      ["On this computer", false],
      ["LLM Gateway", false],
    ]);
    expect(checkedNames()).toEqual(["Cybrex2"]);
    expect(document.activeElement).toBe(radioOf("Cybrex2"));
    expect(shownNames()).toEqual(order);
    expect(summaryText()).toBe("Next dictation: Cybrex2 · text arrives as you speak · Ready");

    stub.backend.saveSettings.mockRejectedValueOnce(REFUSED);
    use("On this computer");
    await settle();
    expect(checkedNames()).toEqual(["Cybrex2"]);
    expect(problemOf("On this computer")).toBe(REFUSED);
    expect(summaryText()).toBe("Next dictation: Cybrex2 · text arrives as you speak · Ready");

    goTo("providers");
    const selector = control("Active speech server", "select");
    expect(selector.value).toBe(CYBREX.id);
    selector.focus();
    choose(selector, GATEWAY.id);
    await settle();
    expect(checkedNames()).toEqual([GATEWAY.name]);
    expect(document.activeElement).toBe(selector);
    expect(rowOf("Active speech server").querySelector(".applied")?.textContent).toBe("Applied.");

    stub.backend.saveSettings.mockRejectedValueOnce(REFUSED);
    choose(selector, CYBREX.id);
    await settle();
    expect(selector.value).toBe(GATEWAY.id);
    expect(checkedNames()).toEqual([GATEWAY.name]);
    expect(document.activeElement).toBe(selector);
    expect(rowOf("Active speech server").querySelector('.note:not([hidden])')?.textContent).toBe(REFUSED);
    expect(rowOf("Active speech server").querySelector(".applied")?.textContent).toBe("");
  });

  const where = (text: string): string => {
    const found = Array.from(root.querySelectorAll<HTMLElement>("section .applied, section .note")).find((node) => !node.hidden && node.textContent === text);
    if (!found) return "nowhere";
    if (found.closest(".editor")) return "form";
    const choice = found.closest(".choice");
    if (choice) return `row ${choice.querySelector(".phrase")?.textContent ?? ""}`;
    if (found === listApplied()) return "under the list";
    return found.closest(".row")?.getAttribute("data-label") ?? "elsewhere";
  };
  const choice = async (): Promise<void> => { use("Cybrex2"); await settle(); };
  const savedEdit = (name: string) => async (): Promise<void> => { edit(name); type(control("Model", "input"), "other"); await saveServer(); };
  const removal = async (): Promise<void> => { edit("LLM Gateway"); within(editorEl(), "Remove").click(); await settle(); };
  it.each([
    ["choosing a recognizer", false, choice, APPLIED_TEXT, "row Cybrex2"],
    ["a refused choice", true, choice, REFUSED, "row Cybrex2"],
    ["a saved edit", false, savedEdit("Cybrex2"), APPLIED_TEXT, "under the list"],
    ["a refused edit", true, savedEdit("Cybrex2"), REFUSED, "form"],
    ["a removal", false, removal, APPLIED_TEXT, "under the list"],
    ["a refused removal", true, removal, REFUSED, "form"],
  ] as const)("shows how %s went in the form, on its row or under the list", async (_case, refuse, act, text, expected) => {
    const stub = await openSeveral();
    if (refuse) stub.backend.saveSettings.mockRejectedValueOnce(REFUSED);
    await act();
    expect(where(text)).toBe(expected);
  });

  it.each([
    ["a choice", choice, "row Cybrex2"],
    ["a saved edit", savedEdit("Cybrex2"), "under the list"],
  ] as const)("keeps the Applied. of %s through status changes until the next change", async (_case, act, expected) => {
    const stub = await openSeveral();
    const capturing: Status = { state: "capturing", target: null, committed: "", partial: null, notice: null };
    stub.emit(capturing);
    await act();
    expect(where(APPLIED_LATER_TEXT)).toBe(expected);
    for (const status of [{ state: "working", target: null, route: "paste" }, { state: "listening" }, capturing] as const) stub.emit(status);
    await settle();
    expect(where(APPLIED_TEXT)).toBe(expected);
    await savedEdit("LLM Gateway")();
    expect(Array.from(root.querySelectorAll("section .applied")).filter((node) => node.textContent !== "").map((node) => where(node.textContent))).toEqual(["under the list"]);
  });

  it.each([
    ["a choice", "a removal", choice, removal, listApplied],
    ["a choice", "a saved edit", choice, savedEdit("Cybrex2"), listApplied],
    ["a saved edit", "another saved edit", savedEdit("Cybrex2"), savedEdit("LLM Gateway"), listApplied],
  ] as const)("after %s, shows only the Applied. of %s", async (_first, _then, before, act, owner) => {
    await openSeveral();
    await before();
    await act();
    const shown = Array.from(root.querySelectorAll<HTMLElement>("section .applied")).filter((node) => node.textContent === APPLIED_TEXT);
    expect(shown).toHaveLength(1);
    expect(owner().contains(shown[0] ?? null)).toBe(true);
  });

  const KIND = ["Kind", "Where your speech is turned into text."];
  const NAME = ["Name", "How it is listed here and when something fails."];
  it.each([
    ["realtime", "Realtime transcription (WebSocket)", "Words appear while you speak. Connect Thalvi's own recognizer, which runs on a computer with an NVIDIA GPU, or another server with the same WebSocket protocol for realtime transcription.", [KIND, NAME, ["Address", "The server's ws:// or wss:// address. Thalvi's own recognizer uses port 8012."], ["API key", "Only if the server needs one. Kept in the system keyring, never shown."], ["Model", "The model the server should use. Thalvi's own recognizer accepts any name."]]],
    ["open_ai", "OpenAI transcriptions", "Sends each capture once you stop to an OpenAI-compatible endpoint.", [KIND, NAME, ["Address", "Where each capture is sent for transcription."], ["API key", "Kept in the system keyring. Never shown again."], ["Model", "The model named in each request."], ["Request", "Transcriptions, or Chat with audio."], ["Language", "A two-letter code such as de. Empty detects it."]]],
    ["on_device", "On this computer", "Runs a downloaded speech model on this computer, so your audio stays here. Choose its model on its row.", [NAME]],
  ] as const)("opens the add form for the %s form at the end of the list, with its default name, explanation and explained fields, then Cancel and Save", async (kind, name, about, fields) => {
    await open(serversOnly());
    goTo("recognition");
    await addKind(kind);
    expect(root.querySelectorAll(".editor:not([hidden])")).toHaveLength(1);
    expect((kind === "on_device" ? choices() : serverList()).lastElementChild).toBe(editorEl());
    expect(editorEl().querySelector("h3")?.textContent).toBe(kind === "on_device" ? "Add an on-device model" : "Add a speech server");
    expect(editorEl().querySelector("h3 + p")?.textContent).toBe(about);
    expect(Array.from(editorEl().querySelectorAll<HTMLElement>(".row")).map((row) => [row.querySelector(".what > :first-child")?.textContent, row.querySelector(".what > small")?.textContent ?? null])).toEqual(fields);
    if (kind !== "on_device") expect(control("Kind", "select").value).toBe(kind);
    expect(document.activeElement).toBe(kind === "on_device" ? control("Name", "input") : control("Kind", "select"));
    expect(control("Name", "input").value).toBe(name);
    expect(Array.from(editorEl().querySelectorAll(".actions button")).map((node) => node.textContent)).toEqual(["Cancel", "Save"]);
  });

  it("offers a local model only while there is none, and adds it unselected at the top of Recognition", async () => {
    const stub = await open(serversOnly());
    goTo("recognition");
    await addKind("on_device");
    await saveServer();
    expect(stub.backend.checkSpeechEntry).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ kind: "on_device", name: "On this computer", active: false }));
    expect(sent(stub).stt.entries.map((entry) => [entry.kind, entry.active])).toEqual([["realtime", true], ["open_ai", false], ["on_device", false]]);
    expect(shownNames()).toEqual(["On this computer", "Realtime speech server", "LLM Gateway"]);
    expect(checkedNames()).toEqual(["Realtime speech server"]);
    expect(button("Add an on-device model").closest(".trow")?.classList.contains("off")).toBe(true);
    expect(document.activeElement).toBe(radioOf("On this computer"));
  });

  it("numbers a default name that is taken", async () => {
    await open({ ...several(), stt: stt([{ ...SERVER, name: "Realtime transcription (WebSocket)" }, { ...GATEWAY, name: "LLM Gateway" }]) });
    goTo("recognition");
    await addKind("realtime");
    expect(control("Name", "input").value).toBe("Realtime transcription (WebSocket) 2");
    await addKind("open_ai");
    expect(control("Name", "input").value).toBe("OpenAI transcriptions");
  });

  it("opens Edit right under its row, one form at a time, with Remove before Cancel and Save", async () => {
    await openSeveral();
    edit("Cybrex2");
    await settle();
    expect(serverRow("Cybrex2").nextElementSibling).toBe(editorEl());
    expect(editButton("Cybrex2").getAttribute("aria-expanded")).toBe("true");
    expect(editorEl().querySelector("h3")?.textContent).toBe("Editing “Cybrex2”");
    expect(editorEl().querySelector(".row")?.getAttribute("data-label")).toBe("name");
    expect(document.activeElement).toBe(control("Name", "input"));
    expect(Array.from(editorEl().querySelectorAll<HTMLElement>(".actions button")).filter((node) => node.closest("[hidden]") === null).map((node) => node.textContent)).toEqual(["Remove", "Cancel", "Save"]);
    await addKind("open_ai");
    expect(root.querySelectorAll(".editor")).toHaveLength(1);
    expect(serverList().lastElementChild).toBe(editorEl());
    expect(serverRow("Cybrex2").nextElementSibling).toBe(serverRow("LLM Gateway"));
    expect(editButton("Cybrex2").getAttribute("aria-expanded")).toBe("false");
  });

  it.each([
    ["realtime", "Cancel", "Add a speech server"],
    ["realtime", "Save", "the new entry's Edit"],
    ["open_ai", "Cancel", "Add a speech server"],
    ["open_ai", "Save", "the new entry's Edit"],
    ["edit", "Cancel", "its Edit"],
    ["edit", "Save", "its Edit"],
  ] as const)("returns focus from a %s form closed with %s to %s", async (opener, close, expected) => {
    const stub = await openSeveral();
    if (opener === "edit") edit("Cybrex2");
    else await addKind(opener);
    await settle();
    const name = control("Name", "input").value;
    if (opener === "realtime") type(control("Address", "input"), "ws://127.0.0.1:8013");
    if (opener === "open_ai") type(control("Address", "input"), "http://127.0.0.1:9000/v1");
    if (opener === "edit") type(control("Model", "input"), "other");
    within(editorEl(), close).click();
    await settle();
    expect(editorEl().hidden).toBe(true);
    expect(document.activeElement).toBe(expected === "Add a speech server" ? button("Add a speech server") : editButton(name));
    expect(stub.backend.saveSettings).toHaveBeenCalledTimes(close === "Save" ? 1 : 0);
  });

  it("returns focus to the search when Cancel closes a form whose opener the search filtered out", async () => {
    await openSeveral();
    await addKind("realtime");
    await settle();
    const search = root.querySelector<HTMLInputElement>(".search") as HTMLInputElement;
    typeIn(search, "kind");
    expect(providers().querySelector<HTMLElement>(".trow.add-recognizer")?.hidden).toBe(true);
    within(editorEl(), "Cancel").click();
    await settle();
    expect(editorEl().hidden).toBe(true);
    expect(document.activeElement).toBe(search);
  });

  it("saves a new entry unselected at the end once the app accepts it, refuses a name already taken, and changes nothing on Cancel", async () => {
    const stub = await openSeveral();
    await addKind("open_ai");
    type(control("Name", "input"), " cybrex2 ");
    await saveServer();
    expect(editorNote()).toBe('Two recognizers are called "cybrex2". Give each its own name.');
    expect(stub.backend.checkSpeechEntry).not.toHaveBeenCalled();
    type(control("Name", "input"), "Local Whisper");
    type(control("Address", "input"), "http://127.0.0.1:9000/v1");
    type(control("Model", "input"), "whisper-large");
    type(control("API key", "input"), "local-secret");
    choose(control("Request", "select"), "chat");
    type(control("Language", "input"), "de");
    await saveServer();
    expect(stub.backend.checkSpeechEntry).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ kind: "open_ai", name: "Local Whisper", api_key: "local-secret" }));
    expect(sent(stub).stt.entries.at(-1)).toMatchObject({ kind: "open_ai", name: "Local Whisper", active: false, api_key: "local-secret", request: "chat", language: "de" });
    expect(shownNames()).toEqual(["On this computer", "Realtime speech server", "Cybrex2", "LLM Gateway", "Local Whisper"]);
    expect(checkedNames()).toEqual(["Realtime speech server"]);
    expect(serverRow("Local Whisper").querySelector("small")?.textContent).toBe("127.0.0.1:9000 · whisper-large · after you stop · key saved");
    edit("Local Whisper");
    type(control("Name", "input"), "Dropped");
    within(editorEl(), "Cancel").click();
    await settle();
    expect(shownNames()).toEqual(["On this computer", "Realtime speech server", "Cybrex2", "LLM Gateway", "Local Whisper"]);
    expect(stub.applied()).toHaveLength(1);
  });

  it("warns beside a key kept in plain text, from the start and after a save, and sends a typed key once", async () => {
    const warning = "This key is stored in plain text in desktop.json because no keyring (GNOME Keyring or KWallet) is running.";
    const warned = { has_key: true, key_warning: warning };
    const writing: WritingSettings = { url: "http://127.0.0.1:8000/v1", model: "m", ...warned };
    const stub = await open({ ...several(), writing, stt: stt([{ ...SERVER }, { ...CYBREX }, { ...GATEWAY }]) });
    const shown = (node: Element | null | undefined): string => Array.from(node?.querySelectorAll<HTMLElement>('.banner[data-tone="warning"]:not([hidden])') ?? []).map((banner) => banner.textContent).join();
    goTo("providers");
    expect(shown(control("Writing API key", "input").closest(".row"))).toBe(warning);
    expect(shown(serverRow("Cybrex2"))).toBe("");

    stub.backend.getSettings.mockImplementation(() => Promise.resolve({ ...several(), writing, stt: stt([{ ...SERVER }, { ...CYBREX, ...warned }, { ...GATEWAY }]) }));
    edit("Cybrex2");
    type(control("API key", "input"), "typed-secret");
    await saveServer();
    expect(sent(stub).stt.entries.find((entry) => entry.id === CYBREX.id)).toMatchObject({ api_key: "typed-secret" });
    expect(shown(serverRow("Cybrex2"))).toBe(warning);

    edit("Cybrex2");
    type(control("Model", "input"), "other");
    await saveServer();
    expect(stub.backend.checkSpeechEntry).toHaveBeenLastCalledWith(expect.not.objectContaining({ key_warning: warning }));
    expect(sent(stub).stt.entries.find((entry) => entry.id === CYBREX.id)).not.toHaveProperty("api_key");
  });

  it("warns beside a server reached over the internet without encryption, and not in a private network", async () => {
    const addresses: [address: string, secure: string | null][] = [
      ["ws://asr.example:8012", "wss://"], ["ws://203.0.113.7", "wss://"], ["ws://172.32.0.1", "wss://"], ["ws://100.128.0.1", "wss://"],
      ["ws://10.example.com", "wss://"], ["ws://localhost.example", "wss://"], ["ws://[2001:db8::1]:8012", "wss://"],
      ["wss://asr.example", null], ["ws://localhost:8012", null], ["ws://127.0.0.1:8012", null], ["ws://[::1]:8012", null],
      ["ws://192.168.1.5", null], ["ws://172.16.0.1", null], ["ws://10.0.0.2", null], ["ws://100.64.0.2:8012", null],
      ["ws://[fd7a:115c::1]", null], ["ws://[fe80::1]", null], ["ws://nas:8012", null], ["ws://nas.local", null], ["ws://nas.local.", null], ["ws://gpu.tail1234.ts.net", null],
    ];
    const entries = addresses.map(([address], index): SpeechEntry => ({ ...CYBREX, id: `s${String(index)}`, name: address, active: index === 0, address }));
    await open({ ...several(), stt: stt(entries) });
    goTo("providers");
    const shown = (node: Element | null | undefined): string => node?.querySelector('.banner[data-tone="warning"]:not([hidden])')?.textContent ?? "";
    for (const [address, secure] of addresses) {
      if (secure === null) expect(shown(serverRow(address)), address).toBe("");
      else expect(shown(serverRow(address)), address).toMatch(new RegExp(`is not encrypted.*${secure}`));
    }
  });

  it("warns about an unencrypted address while it is typed, before anything is sent", async () => {
    const stub = await openSeveral();
    goTo("providers");
    const shown = (label: string): string => control(label, "input").closest(".row")?.querySelector('.banner[data-tone="warning"]:not([hidden])')?.textContent ?? "";
    const draft = (label: string, value: string): string => {
      const input = control(label, "input");
      input.value = value;
      input.dispatchEvent(new Event("input", { bubbles: true }));
      return shown(label);
    };
    edit("Cybrex2");
    stub.backend.wordListSupport.mockClear();
    for (const [label, plain, secure] of [["Address", "ws://asr.example", "wss://asr.example"], ["Writing endpoint address", "http://llm.example/v1", "https://llm.example/v1"]] as const) {
      expect(shown(label)).toBe("");
      expect(draft(label, plain)).toContain("is not encrypted");
      expect(draft(label, secure)).toBe("");
      expect(draft(label, "not an address")).toBe("");
      expect(draft(label, `\u00a0${plain}`)).toContain("is not encrypted");
    }
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    expect(stub.backend.wordListSupport).not.toHaveBeenCalled();
  });

  it("keeps the writing address warning and the closed details' summary in step with saves, Escape and a reload", async () => {
    const [plain, secure] = ["http://llm.example/v1", "https://llm.example/v1"];
    const stub = await open({ ...several(), writing: { ...WRITING, url: plain } });
    goTo("providers");
    const field = () => control("Writing endpoint address", "input");
    const state = (): [boolean, string | undefined] => [
      field().closest(".row")?.querySelector('.banner[data-tone="warning"]:not([hidden])') !== null,
      root.querySelector('[data-fold="chat/writing/endpoint"] > summary')?.textContent,
    ];
    const closed = { plain: `Server address, model & key · ${plain} · glimmer · not encrypted`, secure: `Server address, model & key · ${secure} · glimmer` };
    expect(state()).toEqual([true, closed.plain]);
    type(field(), secure);
    await settle();
    expect(state()).toEqual([false, closed.secure]);
    type(field(), plain);
    await settle();
    expect(state()).toEqual([true, closed.plain]);

    stub.backend.saveSettings.mockRejectedValueOnce("No.");
    type(field(), secure);
    await settle();
    expect(state()).toEqual([false, closed.plain]);
    field().dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(state()).toEqual([true, closed.plain]);

    field().focus();
    field().value = secure;
    stub.backend.getSettings.mockResolvedValue({ ...several(), look: "holo", writing: { ...WRITING, url: plain } });
    stub.changedElsewhere();
    await settle();
    expect(field().value).toBe(secure);
    expect(state()).toEqual([false, closed.plain]);
  });

  it("clears a saved key on Save, keeping focus in the key field once Clear saved key hides", async () => {
    const stub = await openSeveral();
    edit("Cybrex2");
    await settle();
    const clear = within(editorEl(), "Clear saved key");
    clear.focus();
    clear.click();
    await settle();
    expect(clear.hidden).toBe(true);
    expect(document.activeElement).toBe(control("API key", "input"));
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    await saveServer();
    expect(sent(stub).stt.entries.find((entry) => entry.id === CYBREX.id)).toMatchObject({ api_key: "" });
  });

  it.each([
    ["a saved key", "Cybrex2", true],
    ["no key", "LLM Gateway", false],
  ] as const)("removes an entry with %s from its form, asking first only when a key would be lost", async (_case, name, asks) => {
    const stub = await openSeveral();
    edit(name);
    await settle();
    within(editorEl(), "Remove").click();
    await settle();
    if (asks) {
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      expect(editorEl().querySelector('[role="group"]')?.getAttribute("aria-label")).toBe(`Remove ${name} and its saved key?`);
      within(editorEl(), "Yes, remove").click();
      await settle();
    }
    expect(sent(stub).stt.entries.map((entry) => entry.name)).not.toContain(name);
    expect(editorEl().hidden).toBe(true);
  });

  it("disables Remove on the entry in use and says why on screen", async () => {
    await openSeveral();
    edit("Realtime speech server");
    await settle();
    const remove = within(editorEl(), "Remove");
    expect(remove.disabled).toBe(true);
    const reason = document.getElementById(remove.getAttribute("aria-describedby") ?? "");
    expect(reason?.textContent).toBe("Choose another recognizer under Speech & spelling first.");
    expect(reason?.closest(".editor")).toBe(editorEl());
    expect(reason?.hidden).toBe(false);
    goTo("recognition");
    use("Cybrex2");
    await settle();
    goTo("providers");
    expect(remove.disabled).toBe(false);
    expect(reason?.hidden).toBe(true);
    type(control("Model", "input"), "updated");
    await saveServer();
    expect(checkedNames()).toEqual(["Cybrex2"]);
  });

  it.each([
    ["the Edit button now at its place", "Cybrex2", "LLM Gateway"],
    ["the last Edit button", "LLM Gateway", "Cybrex2"],
  ] as const)("moves focus after Remove to %s", async (_case, name, expected) => {
    await open({ ...several(), stt: stt([{ ...SERVER }, { ...CYBREX, has_key: false }, device(undefined, false), { ...GATEWAY }]) });
    goTo("recognition");
    edit(name);
    await settle();
    within(editorEl(), "Remove").focus();
    within(editorEl(), "Remove").click();
    await settle();
    expect(document.activeElement).toBe(editButton(expected));
  });
});

describe("one recognizer per capture", () => {
  it("shows no Extra or Final pass switch, no merge switch, no extras summary, no extras prompt and no extra-only card", async () => {
    const stub = await open(several());
    goTo("recognition");
    expect(stub.backend.getStatus).toHaveBeenCalled();
    expect(recognition().querySelector('input[aria-label^="Extra:"]')).toBeNull();
    expect(recognition().querySelector('input[aria-label^="Final pass:"]')).toBeNull();
    expect(recognition().querySelector('input[aria-label="Merge with the chat model"]')).toBeNull();
    expect(recognition().querySelector(".extras")).toBeNull();
    expect(recognition().querySelector(".needs-chat")).toBeNull();
    expect(recognition().querySelector('[data-kind="extra"]')).toBeNull();
    expect(recognition().textContent).not.toContain("Extra-only servers");
    expect(recognition().textContent).not.toContain("Extra:");
    expect(recognition().textContent).not.toContain("Merge with the chat model");
    expect(recognition().textContent).not.toContain("Extra switches need a chat model");
    expect(recognition().textContent).not.toContain("Final pass");
  });
});

describe("roles on the Recognition page against the fake backend", () => {
  type Step =
    | { kind: "live"; at: number }
    | { kind: "add"; entry: SpeechEntry["kind"] }
    | { kind: "remove"; at: number };
  const step: fc.Arbitrary<Step> = fc.oneof(
    fc.record({ kind: fc.constant("live" as const), at: fc.nat(9) }),
    fc.record({ kind: fc.constant("add" as const), entry: fc.constantFrom<SpeechEntry["kind"]>("realtime", "on_device") }),
    fc.record({ kind: fc.constant("remove" as const), at: fc.nat(9) }),
  );
  const byId = (settings: Settings): Map<string, SpeechEntry> => new Map(settings.stt.entries.map((entry) => [entry.id, entry]));
  const START: Settings = { ...SETTINGS, writing: WRITING, stt: stt([{ ...SERVER }, { ...CYBREX, has_key: false }, { ...GATEWAY }]) };

  async function act(backend: ReturnType<typeof fakeBackend>, next: Step): Promise<string | null> {
    const rows = Array.from(choices().querySelectorAll<HTMLElement>(".choice"));
    const picked = rows[("at" in next ? next.at : 0) % Math.max(rows.length, 1)];
    const id = picked?.dataset["id"] ?? null;
    switch (next.kind) {
      case "live": {
        goTo("recognition");
        if (picked === undefined) return null;
        (picked.querySelector('input[type="radio"]') as HTMLInputElement).click();
        await settle();
        return id;
      }
      case "add": {
        if (next.entry === "on_device" && button("Add an on-device model").closest(".off")) return null;
        await addKind(next.entry);
        if (next.entry === "realtime") type(control("Address", "input"), "ws://127.0.0.1:8013");
        if (next.entry !== "on_device") type(control("Model", "input"), "m");
        await saveServer();
        await settle();
        const ids = (await backend.getSettings()).stt.entries.map((entry) => entry.id);
        return ids.at(-1) ?? null;
      }
      case "remove": {
        const name = picked?.querySelector(".phrase")?.textContent;
        if (name === undefined || !providers().querySelector(`button[aria-label="Edit ${name}"]`)) return null;
        edit(name);
        await settle();
        const remove = within(editorEl(), "Remove");
        if (remove.disabled) {
          within(editorEl(), "Cancel").click();
          return null;
        }
        remove.click();
        await settle();
        const sure = Array.from(editorEl().querySelectorAll("button")).find((node) => node.textContent === "Yes, remove" && !node.closest("[hidden]"));
        sure?.click();
        await settle();
        return id;
      }
    }
  }

  it("changes only the chosen entry, turns nothing else on, and keeps exactly one entry in use", async () => {
    vi.useFakeTimers();
    await fc.assert(
      fc.asyncProperty(fc.array(step, { minLength: 1, maxLength: 8 }), async (steps) => {
        document.body.innerHTML = '<div id="settings"></div>';
        root = document.getElementById("settings") as HTMLElement;
        const backend = fakeBackend(new URLSearchParams("at=0"));
        await backend.saveSettings(settingsPatch(await backend.getSettings(), START));
        mountSettings(root, backend);
        await settle();
        goTo("recognition");
        for (const next of steps) {
          const before = byId(await backend.getSettings());
          const target = await act(backend, next);
          const after = await backend.getSettings();
          expect(after.stt.entries.filter((entry) => entry.active), JSON.stringify(steps)).toHaveLength(1);
          expect(checkedNames(), JSON.stringify(steps)).toEqual(after.stt.entries.filter((entry) => entry.active).map((entry) => entry.name));
          for (const entry of after.stt.entries) {
            const was = before.get(entry.id);
            if (was === undefined) {
              expect([next.kind, entry.id, entry.active]).toEqual(["add", target, false]);
              continue;
            }
            if (entry.id === target && next.kind === "live") {
              expect(entry.active).toBe(true);
              continue;
            }
            if (next.kind === "live" && entry.id !== target) {
              expect(entry.active).toBe(false);
              continue;
            }
            expect(entry, JSON.stringify(steps)).toEqual(was);
          }
          if (next.kind === "remove" && target !== null) expect(after.stt.entries.some((entry) => entry.id === target)).toBe(false);
        }
      }),
      { numRuns: 40, seed: 558 },
    );
  });
});

describe("the fake backend's address check", () => {
  it.each([
    ["realtime", { ...SERVER, address: "wss://asr.example" }, { ...SERVER, address: "https://asr.example" }, "ws:// or wss://"],
    ["open_ai", { ...GATEWAY, address: "http://127.0.0.1:9000/v1" }, { ...GATEWAY, address: "ws://127.0.0.1:9000/v1" }, "http:// or https://"],
  ] as const)("accepts the addresses the desktop takes for kind %s and refuses another", async (_kind, good, bad, wanted) => {
    const backend = fakeBackend(new URLSearchParams());
    await expect(backend.checkSpeechEntry(good)).resolves.toBeUndefined();
    await expect(backend.checkSpeechEntry(bad)).rejects.toThrow(`the address must start with ${wanted}.`);
  });
});

describe("the fake backend's asynchronous Settings actions", () => {
  it.each([false, true])("keeps slow actions pending until the page clock advances (failures: %s)", async (fails) => {
    vi.useFakeTimers();
    const operations = "wake-download,speech-download,save,update-check";
    const params = new URLSearchParams({ at: "0", slow: operations });
    if (fails) params.set("fail", operations);
    const backend = fakeBackend(params);
    const wake = async () => (await backend.listWakeModels()).find((model) => model.name === "hey_mycroft")?.cached;
    const speech = async () => (await backend.listSpeechModels()).find((model) => model.name === "nemotron_160ms")?.cached;
    const wakeResult = backend.downloadWakeModel("hey_mycroft");
    const saveResult = backend.saveSettings({ cues: { wake: false } });
    const progress = vi.fn();
    backend.onSpeechModelProgress(progress);
    const speechResult = backend.downloadSpeechModel("nemotron_160ms");
    const finished = vi.fn();
    const results = [wakeResult, saveResult, speechResult];
    for (const result of results) void result.then(finished, finished);
    await backend.checkForUpdates();

    await vi.advanceTimersByTimeAsync(1999);
    expect(finished).not.toHaveBeenCalled();
    expect(await wake()).toBe(false);
    expect((await backend.getSettings()).cues.wake).toBe(true);
    expect((await backend.getUpdateState()).phase).toEqual({ state: "checking" });
    expect(progress).toHaveBeenLastCalledWith(expect.objectContaining({ status: "verifying" }));

    await vi.advanceTimersByTimeAsync(1);
    expect(await wake()).toBe(!fails);
    expect((await backend.getSettings()).cues.wake).toBe(fails);
    expect((await backend.getUpdateState()).phase).toEqual(fails
      ? { state: "failed", message: "Thalvi could not check for updates: the connection timed out." }
      : { state: "upToDate" });
    expect(await speech()).toBe(false);
    if (fails) {
      await expect(wakeResult).rejects.toThrow(/could not download the wake model/i);
      await expect(saveResult).rejects.toThrow(/settings could not be saved/i);
      await expect(speechResult).rejects.toBeInstanceOf(DownloadFailure);
    } else {
      await vi.advanceTimersByTimeAsync(4000);
      await Promise.all(results);
    }
    expect(await speech()).toBe(!fails);
    expect(progress).toHaveBeenLastCalledWith(expect.objectContaining({ status: fails ? "failed" : "done" }));
  });

  it.each([false, true])("counts a slow wake model read as running until it settles (fails: %s)", async (fails) => {
    vi.useFakeTimers();
    const params = new URLSearchParams({ slow: "wake-list" });
    if (fails) params.set("fail", "wake-list");
    const backend = fakeBackend(params);
    const running = (): unknown => Reflect.get(window, "__fakeRunning");
    const read = backend.listWakeModels();
    const outcome = read.then(
      (models) => ({ models, failure: null }),
      (failure: unknown) => ({ models: null, failure }),
    );
    expect(running()).toBe(1);
    await vi.advanceTimersByTimeAsync(1999);
    expect(running()).toBe(1);
    await vi.advanceTimersByTimeAsync(1);
    const settled = await outcome;
    if (fails) expect(settled.failure instanceof Error ? settled.failure.message : "").toBe("Thalvi could not read the wake models: the connection timed out.");
    else expect(settled.models?.find((model) => model.name === "hey_mycroft")?.cached).toBe(false);
    expect(running()).toBe(0);
  });
});

describe("the fake backend's long-content mode", () => {
  /** The long variant carries an unbroken word, many words, CJK and emoji. */
  function long(value: string | null | undefined): void {
    expect(value).toBeTruthy();
    const text = value ?? "";
    expect(text.length, text).toBeGreaterThan(100);
    expect(text).toMatch(/\S{60,}/);
    expect(decodeURIComponent(text)).toMatch(/\p{Script=Han}/u);
    expect(decodeURIComponent(text)).toMatch(/\p{Extended_Pictographic}/u);
  }

  it("lengthens the user and model strings the Settings show, the addresses and the error bar", async () => {
    const fake = fakeBackend(new URLSearchParams("long&at=17&learning-limit"));
    const settings = await fake.getSettings();
    for (const entry of settings.stt.entries) {
      long(entry.name);
      if (entry.kind !== "on_device") long(entry.address);
    }
    long(Object.keys(settings.endings)[0]);
    for (const script of settings.scripts) {
      long(script.phrase);
      long(script.destination);
      long(script.label);
    }
    for (const name of Object.keys(settings.apps)) long(name);
    for (const bind of settings.keys) long(bind.key);
    long(settings.writing_default_prompt);
    const status = await fake.getStatus();
    long(status.state === "failed" ? status.notice : null);
    for (const entry of await fake.getHistory()) {
      long(entry.text);
      if (entry.target !== null) long(entry.target);
      if (entry.corrected !== undefined) long(entry.corrected);
    }
    const draft = await fake.getDraft();
    long(draft?.text);
    long(draft?.original);
    long(draft?.target);
    const learning = await fake.getLearning();
    for (const suggestion of learning.suggestions) {
      long(suggestion.word);
      long(suggestion.heard);
    }
    if (learning.limit !== null) long(learning.limit);
    for (const model of await fake.listSpeechModels()) {
      long(model.title);
      long(model.description);
      long(model.source);
      long(model.license);
    }
    for (const model of await fake.listWakeModels()) long(model.title);
    long((await fake.getChatModel()).title);
    long(await fake.appVersion());
  });

  it("lengthens the reasons downloads and other refused actions give", async () => {
    vi.useFakeTimers();
    const fake = fakeBackend(new URLSearchParams("long&fail=wake-download,speech-download,save,update-check"));
    await expect(fake.downloadWakeModel("hey_thalvi")).rejects.toThrow(/Antidisestablishmentarianism/);
    const progress = vi.fn();
    fake.onSpeechModelProgress(progress);
    await expect(fake.downloadSpeechModel("nemotron_160ms")).rejects.toBeInstanceOf(DownloadFailure);
    const failed = progress.mock.calls.map(([event]) => event as { message: string | null }).find((event) => event.message !== null);
    long(failed?.message);
    await expect(fake.saveSettings({ cues: { wake: false } })).rejects.toThrow(/Antidisestablishmentarianism/);
    void fake.checkForUpdates();
    await vi.advanceTimersByTimeAsync(800);
    const phase = (await fake.getUpdateState()).phase;
    long(phase.state === "failed" ? phase.message : null);
  });
});

describe("the Recognition page against the fake backend", () => {
  it("never calls a streaming server Meta realtime, in the form or in the saved row", async () => {
    mountSettings(root, fakeBackend(new URLSearchParams()));
    await settle();
    goTo("recognition");
    const shown = (): string => [providers().textContent, ...Array.from(providers().querySelectorAll("input"), (input) => input.value)].join("\n");
    await addKind("realtime");
    expect(shown()).not.toContain("Meta realtime");
    type(control("Address", "input"), "ws://127.0.0.1:8012");
    type(control("Model", "input"), "nemotron");
    await saveServer();
    expect(shownNames()).toContain("Realtime transcription (WebSocket) 2");
    expect(shown()).not.toContain("Meta realtime");
  });
});

describe("the attached speech editor", () => {
  async function openSeveral() {
    const stub = await open(several());
    goTo("recognition");
    return stub;
  }

  it("keeps the focused editor field, caret and draft untouched by status and download refreshes", async () => {
    const stub = await openSeveral();
    edit("Cybrex2");
    await settle();
    const editor = editorEl();
    const name = editor.querySelector("input") as HTMLInputElement;
    name.focus();
    typeIn(name, "My server");
    name.setSelectionRange(3, 3);
    const events = vi.fn();
    for (const event of ["blur", "focus", "change"]) name.addEventListener(event, events);
    const saves = stub.backend.saveSettings.mock.calls.length;
    const progressShown = (): boolean => !(choiceNamed("On this computer").querySelector(".trow.progress") as HTMLElement).hidden;

    // High risk: #883 — the reload event that follows a successful background model switch, with a
    // switch still in flight, must keep the open editor attached, focused, with its draft and caret.
    const switched = several();
    switched.stt.entries = switched.stt.entries.map((entry) => (entry.kind === "on_device" ? { ...entry, model: "unified_160ms" } : entry));
    const reloadAfterSwitch = (): void => {
      choose(modelPicker(), "unified_160ms");
      stub.backend.getSettings.mockImplementation(() => Promise.resolve(structuredClone(switched)));
      stub.changedElsewhere();
    };

    for (const trigger of [
      () => { stub.emit({ state: "paused" }); },
      () => { stub.speechProgress({ name: "nemotron_160ms", percent: 100, status: "done", message: null, causes: [] }); },
      reloadAfterSwitch,
    ]) {
      trigger();
      await settle();
      expect.soft(document.activeElement).toBe(name);
      expect.soft(editorEl()).toBe(editor);
      expect.soft(name.value).toBe("My server");
      expect.soft([name.selectionStart, name.selectionEnd]).toEqual([3, 3]);
      expect.soft(events).not.toHaveBeenCalled();
      expect.soft(stub.backend.saveSettings).toHaveBeenCalledTimes(saves);
    }

    // After the reload the selected model is the new one and the pending switch is settled, without another UI settings save.
    expect(modelPicker().value).toBe("unified_160ms");
    expect(progressShown()).toBe(false);
  });

  it.each(["Edit button", "radio", "model drop-down", "search box", "body"] as const)("keeps focus on the %s after a status refresh", async (where) => {
    const stub = await openSeveral();
    if (where === "Edit button") goTo("providers");
    const focused = where === "Edit button" ? editButton("Cybrex2")
      : where === "radio" ? radioOf("Cybrex2")
      : where === "model drop-down" ? modelPicker()
      : where === "search box" ? root.querySelector<HTMLInputElement>('input[aria-label="Search settings"]') as HTMLInputElement
      : document.body;
    focused.focus();
    expect(document.activeElement).toBe(focused);
    stub.emit({ state: "paused" });
    await settle();
    expect(document.activeElement).toBe(focused);
  });
});

describe("the next dictation summary and state words", () => {

  it.each([
    ["listening", { state: "listening" }, "Ready", "ready"],
    ["starting", { state: "starting", target: null }, "Ready", "ready"],
    ["recording audio", { state: "recordingAudio" }, "Ready", "ready"],
    ["capturing", { state: "capturing", target: null, committed: "", partial: null, notice: null }, "Ready", "ready"],
    ["pending", { state: "pending", target: null, route: "paste", text: "hi", waitingForQuiet: false, pauseMs: 0, copies: false }, "Ready", "ready"],
    ["writing", { state: "writing", target: null, text: "" }, "Ready", "ready"],
    ["thinking", { state: "thinking", target: null }, "Ready", "ready"],
    ["starting the chat model", { state: "startingChat", target: null, again: false }, "Ready", "ready"],
    ["working", { state: "working", target: null, route: "paste" }, "Ready", "ready"],
    ["transcribing", { state: "transcribing", target: null, route: "paste" }, "Transcribing…", "busy"],
    ["finishing", { state: "finishing", target: null, route: "paste" }, "Finishing…", "busy"],
    ["cleaning up", { state: "cleaningUp", target: null }, "Cleaning up…", "busy"],
    ["done", { state: "done", target: null, route: "paste", notice: "Pasted" }, "Ready", "ready"],
    ["loading", { state: "loading", notice: "Loading the speech model." }, "Loading the speech model.", "busy"],
    ["paused", { state: "paused" }, "Paused — resume to dictate", "paused"],
    ["failed", { state: "failed", notice: "n", headline: "Can't reach speech server — Settings", causes: [], kind: "recognizer", offer: null }, "Can't reach speech server — Settings", "failed"],
    ["failed delivery", { state: "failed", notice: "n", headline: "Nothing was pasted — Settings", causes: [], kind: "delivery", offer: null }, "Ready", "ready"],
  ] as const)("shows %s as the summary state pushed through onStatus", async (_name, status, state, readiness) => {
    const stub = await open(several());
    goTo("recognition");
    await settle();
    stub.emit(status as never);
    await settle();
    expect(summaryText()).toBe(`Next dictation: Realtime speech server · text arrives as you speak · ${state}`);
    expect(recognition().querySelector<HTMLElement>(".next-dictation")?.dataset["state"]).toBe(readiness);
  });

  it("frees memory after the chosen idle time, keeps the models when off, and says while the speech model is unloaded", async () => {
    const stub = await open(local());
    const choice = control("Free memory when idle", "select");
    const state = (): string | undefined => rowOf("Free memory when idle").querySelector<HTMLElement>(".supporting[role=status]")?.textContent;
    expect(Array.from(choice.options, (option) => option.textContent)).toEqual(["Off", "5 minutes", "15 minutes", "30 minutes", "60 minutes"]);
    expect([choice.value, state()]).toEqual(["off", ""]);

    choose(choice, "15");
    await settle();
    expect(stub.backend.saveSettings).toHaveBeenLastCalledWith({ stt: { unload_after_minutes: 15 } });
    choose(choice, "off");
    await settle();
    expect(stub.backend.saveSettings).toHaveBeenLastCalledWith({ stt: { unload_after_minutes: null } });

    const note = "unloaded to free memory — loads on your next dictation (about 2 s)";
    stub.unloaded(note);
    expect(state()).toBe(`Speech model: ${note}`);
    stub.unloaded(null);
    expect(state()).toBe("");
  });

  it("says a queued rebuild loads after the running dictation, then shows the load itself", async () => {
    const stub = await open(local());
    goTo("recognition");
    await settle();
    stub.emit({ state: "capturing", target: null, committed: "", partial: null, notice: null });
    stub.rebuilding(true);
    await settle();
    expect(summaryText()).toBe("Next dictation: On this computer · Nemotron Streaming · Loads after this dictation");
    expect(recognition().querySelector<HTMLElement>(".next-dictation")?.dataset["state"]).toBe("busy");
    stub.emit({ state: "loading", notice: "Loading the speech model." });
    await settle();
    expect(summaryText()).toBe("Next dictation: On this computer · Nemotron Streaming · Loading the speech model.");
    stub.rebuilding(false);
    stub.emit({ state: "listening" });
    await settle();
    expect(summaryText()).toBe("Next dictation: On this computer · Nemotron Streaming · Ready");
  });

  describe("the summary's actions while the recognizer is being prepared", () => {
    const LOADING: Status = { state: "loading", notice: "Downloading the speech model — 42%" };
    const FAILED: Status = { state: "failed", notice: "n", headline: "Download failed", causes: [], kind: "recognizer", offer: null };
    const onlyDevice = (): Settings => ({ ...SETTINGS, stt: stt([device()]) });
    const actions = (): string[] => {
      const row = root.querySelector(".next-dictation + div");
      return row === null || (row as HTMLElement).hidden
        ? []
        : Array.from(row.querySelectorAll("button"))
            .filter((candidate) => !candidate.hidden)
            .map((candidate) => candidate.textContent);
    };

    it.each([
      ["on this computer, loading with no saved server", onlyDevice, LOADING, ["Use a speech server instead"]],
      ["on this computer, failed with no saved server", onlyDevice, FAILED, ["Use a speech server instead"]],
      ["on this computer, loading with a saved server", local, LOADING, []],
      ["on this computer, failed with a saved server", local, FAILED, []],
      ["on this computer, listening", local, { state: "listening" }, []],
      ["on this computer, paused", local, { state: "paused" }, []],
      ["a server, loading", several, LOADING, []],
      ["a server, failed", several, FAILED, []],
      ["on this computer, a delivery failed", local, { ...FAILED, kind: "delivery" }, []],
    ] as [string, () => Settings, Status, string[]][])("offers the right actions for %s", async (_name, settings, status, expected) => {
      const stub = await open(settings());
      goTo("recognition");
      await settle();
      stub.emit(status);
      await settle();
      expect(actions()).toEqual(expected);
    });

    it.each(["Add a recognizer", "Use a speech server instead"])("opens the Providers form from %s with focus in Kind", async (action) => {
      const stub = await open(onlyDevice());
      goTo("recognition");
      if (action === "Use a speech server instead") stub.emit(LOADING);
      await settle();
      const opener = button(action);
      opener.focus();
      opener.click();
      expect(providers().hidden).toBe(false);
      expect(editorEl().hidden).toBe(false);
      expect(serverList().lastElementChild).toBe(editorEl());
      expect(editorEl().querySelector("h3")?.textContent).toBe("Add a speech server");
      expect(control("Kind", "select").value).toBe("realtime");
      expect(document.activeElement).toBe(control("Kind", "select"));
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      expect(stub.backend.downloadSpeechModel).not.toHaveBeenCalled();
      expect(stub.backend.switchSpeechModel).not.toHaveBeenCalled();
    });
  });
});

describe("the on-device row", () => {
  const DEVICE = "On this computer";
  async function openRow(settings: Settings = local(), prepare: (stub: ReturnType<typeof stubBackend>) => void = () => undefined) {
    const stub = stubBackend(settings);
    prepare(stub);
    mountSettings(root, stub.backend);
    await settle();
    goTo("recognition");
    return stub;
  }
  const row = (): HTMLElement => choiceNamed(DEVICE);
  const listed = (): string[][] => Array.from(modelPicker().options, (option) => [option.value, option.textContent]);
  const progress = (): HTMLElement => row().querySelector(".trow.progress") as HTMLElement;
  const status = (): string => (progress().hidden ? "" : (progress().querySelector("[role=status]")?.textContent ?? ""));
  const meter = (): HTMLProgressElement => progress().querySelector("progress") as HTMLProgressElement;
  const cancel = (): HTMLButtonElement => within(progress(), "Cancel");
  const deviceLine = (): string => row().querySelector(".device")?.textContent ?? "";
  const deviceTitle = (): string => row().querySelector<HTMLElement>(".device")?.title ?? "";
  const warning = (): HTMLElement | null => row().querySelector<HTMLElement>(".trow.warning");
  const download = (): HTMLButtonElement | undefined => Array.from(row().querySelectorAll("button")).find((node) => node.textContent.startsWith("Download"));
  const copy = (): HTMLButtonElement | undefined => Array.from(row().querySelectorAll("button")).find((node) => node.textContent.startsWith("Cop"));
  const problem = (): string => problemOf(DEVICE);
  const folderForm = (): HTMLElement => row().querySelector(".trow.check") as HTMLElement;
  const folderPath = (): HTMLInputElement => row().querySelector('input[aria-label="Your own model folder"]') as HTMLInputElement;
  /** Confirms the warning shown for a likely too slow pick. */
  const useAnyway = (): void => {
    within(warning() as HTMLElement, "Use anyway").click();
  };
  const MESSAGE = "Could not download Nemotron Unified: could not connect to huggingface.co. Check the internet connection and try again.";
  const CAUSES = ["error sending request", "connection refused"];

  it("lists every catalog model with its languages, size and download state, then a folder of the user's own, with the saved model chosen", async () => {
    const stub = await openRow(local(), (s) => {
      s.backend.listSpeechModels.mockResolvedValue([{ ...NEMOTRON, cached: true }, { ...UNIFIED, cached: true }, { ...WHISPER }]);
    });
    expect(listed()).toEqual([
      ["nemotron_160ms", "Nemotron Streaming · English · 662 MB"],
      ["unified_160ms", "Nemotron Unified · 25 languages · 647 MB · downloaded · likely too slow here"],
      ["whisper_turbo_cpu", "Whisper Turbo · CPU (experimental) · 2 languages · 575 MB · likely too slow here"],
      ["__folder", "Your own model folder…"],
    ]);
    expect(modelPicker().value).toBe("nemotron_160ms");
    expect(row().querySelector('button[aria-label^="Edit"]')).toBeNull();
    stub.speechProgress({ name: "whisper_turbo_cpu", percent: 0, status: "verifying", message: null, causes: [] });
    expect(listed()[2]).toEqual(["whisper_turbo_cpu", "Whisper Turbo · CPU (experimental) · 2 languages · 575 MB · checking files · likely too slow here"]);
    stub.speechProgress({ name: "whisper_turbo_cpu", percent: 40, status: "downloading", message: null, causes: [] });
    expect(listed()[2]).toEqual(["whisper_turbo_cpu", "Whisper Turbo · CPU (experimental) · 2 languages · 575 MB · downloading 40% · likely too slow here"]);
    expect([modelPicker().value, status()]).toEqual(["nemotron_160ms", ""]);
  });

  it.each([
    [661_919_416, "662 MB"],
    [1_540_000_000, "1.5 GB"],
    [8_952, "9 kB"],
  ])("shows %i bytes as %s", async (size, shown) => {
    await openRow(local(), (s) => {
      s.backend.listSpeechModels.mockResolvedValueOnce([{ ...NEMOTRON, size }]);
    });
    expect(listed()[0]).toEqual(["nemotron_160ms", `Nemotron Streaming · English · ${shown}`]);
  });

  it("tells about the saved model in a closed Details fold and opens its source through the app", async () => {
    const stub = await openRow(local("unified_160ms"));
    const fold = row().querySelector("details") as HTMLDetailsElement;
    expect([fold.open, fold.hidden, fold.querySelector("summary")?.textContent]).toEqual([false, false, "Details"]);
    expect(fold.textContent).toContain(UNIFIED.description);
    expect(fold.textContent).toContain(`Languages: ${UNIFIED.languages.join(", ")}.`);
    expect(fold.textContent).toContain("License: OpenMDW-1.1.");
    const source = within(fold, "Source");
    source.click();
    expect(stub.backend.openSpeechModelSource).toHaveBeenCalledWith("unified_160ms");

    stub.backend.openSpeechModelSource.mockRejectedValueOnce("No browser could be opened.");
    source.click();
    await settle();
    expect(problem()).toBe("No browser could be opened.");
  });

  it("says whether the saved model keeps up here and that audio stays here, asks again after a status change and a finished download, and not for a folder", async () => {
    const stub = await openRow(local(), (s) => {
      s.backend.speechDevice.mockResolvedValue("Runs on the CPU: no usable GPU");
    });
    expect(stub.backend.speechDevice).toHaveBeenCalledWith("nemotron_160ms");
    expect(deviceLine()).toBe("Keeps up on this CPU · audio stays here");
    expect(deviceTitle()).toBe("Runs on the CPU: no usable GPU");

    // The model loads behind the window: when the app's state changes, the models are listed again.
    stub.backend.listSpeechModels.mockResolvedValue([{ ...NEMOTRON, on_gpu: true }, { ...UNIFIED }]);
    stub.backend.speechDevice.mockResolvedValue("Runs on the GPU (NVIDIA GeForce RTX 5070 Ti, Vulkan)");
    stub.emit({ state: "loading", notice: "Loading the speech model." });
    stub.emit({ state: "listening" });
    await settle();
    expect(deviceLine()).toBe("Keeps up on this GPU · audio stays here");

    // A download finishes without a state change, so its end makes the row ask again too.
    stub.backend.listSpeechModels.mockResolvedValue([{ ...NEMOTRON, fit: "likely_too_slow" }, { ...UNIFIED }]);
    stub.speechProgress({ name: "nemotron_160ms", percent: 100, status: "done", message: null, causes: [] });
    await settle();
    expect(deviceLine()).toBe("Likely too slow on this CPU · audio stays here");

    root.replaceChildren();
    const folder = await openRow(local("/models/mine"));
    expect(folder.backend.speechDevice).not.toHaveBeenCalled();
    expect(deviceLine()).toBe("Your own model folder: /models/mine · audio stays here");
    expect(modelPicker().value).toBe("/models/mine");
    expect(listed().slice(-2)).toEqual([["/models/mine", "Your own folder · mine"], ["__folder", "Your own model folder…"]]);
    expect((row().querySelector("details") as HTMLElement).hidden).toBe(true);
    expect(download()?.hidden).toBe(true);
  });

  it("offers the saved model's download with its size while it is missing, keeps it busy while it runs, and hides it once done", async () => {
    const stub = await openRow(local("unified_160ms"), (s) => {
      s.backend.listSpeechModels.mockResolvedValue([{ ...NEMOTRON }, { ...UNIFIED, size: 1_287_000_000 }]);
      s.backend.speechDevice.mockResolvedValue("Runs on the CPU: the GPU model isn't downloaded");
    });
    expect(deviceLine()).toBe("Likely too slow on this CPU · audio stays here");
    expect(deviceTitle()).toBe("Runs on the CPU: the GPU model isn't downloaded");
    const start = download() as HTMLButtonElement;
    expect([start.textContent, start.hidden]).toEqual(["Download Nemotron Unified (1.3 GB)", false]);
    const run = deferred();
    stub.backend.downloadSpeechModel.mockReturnValueOnce(run.promise);
    start.click();
    start.click();
    expect(stub.backend.downloadSpeechModel).toHaveBeenCalledExactlyOnceWith("unified_160ms");
    expect([start.hidden, start.getAttribute("aria-disabled")]).toEqual([false, "true"]);
    expect(status()).toBe("Nemotron Unified: checking files.");
    stub.speechProgress({ name: "unified_160ms", percent: 40, status: "downloading", message: null, causes: [] });
    expect(status()).toBe("Nemotron Unified: downloading 40%.");
    expect([meter().hidden, meter().value]).toEqual([false, 40]);

    stub.backend.speechDevice.mockResolvedValue("Runs on the CPU. The GPU model is downloaded now and is used the next time the speech model loads.");
    stub.backend.listSpeechModels.mockResolvedValue([{ ...NEMOTRON }, { ...UNIFIED, size: 1_287_000_000, cached: true }]);
    stub.speechProgress({ name: "unified_160ms", percent: 100, status: "done", message: null, causes: [] });
    run.resolve();
    await settle();
    expect(start.hidden).toBe(true);
    expect(status()).toBe("");
    expect(listed()[1]).toEqual(["unified_160ms", "Nemotron Unified · 25 languages · 1.3 GB · likely too slow here"]);
    expect(deviceLine()).toBe("Likely too slow on this CPU · audio stays here");
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    expect(stub.backend.switchSpeechModel).not.toHaveBeenCalled();
    expect(stub.backend.setListening).not.toHaveBeenCalled();
  });

  it.each([
    ["stays on Download", "done", "the model drop-down"],
    ["moves to Details", "done", "Details"],
    ["stays on Download", "failed", "Download"],
  ] as const)("keeps focus on the busy Download; when the user %s and the download ends %s, focus is on %s", async (move, end, expected) => {
    const stub = await openRow();
    const run = deferred();
    stub.backend.downloadSpeechModel.mockReturnValueOnce(run.promise);
    const start = download() as HTMLButtonElement;
    const details = row().querySelector("summary") as HTMLElement;
    start.focus();
    start.click();
    stub.speechProgress({ name: "nemotron_160ms", percent: 40, status: "downloading", message: null, causes: [] });
    expect(document.activeElement).toBe(start);
    if (move === "moves to Details") details.focus();
    if (end === "done") {
      stub.backend.listSpeechModels.mockResolvedValue([{ ...NEMOTRON, cached: true }, { ...UNIFIED }]);
      stub.speechProgress({ name: "nemotron_160ms", percent: 100, status: "done", message: null, causes: [] });
      run.resolve();
    } else {
      run.reject(new Error("offline"));
    }
    await settle();
    expect(document.activeElement).toBe(expected === "the model drop-down" ? modelPicker() : expected === "Details" ? details : start);
  });

  it("cancels a running download through the app, says how it ended, and hides Download once the app has fetched the model by itself", async () => {
    const stub = await openRow();
    const run = deferred();
    stub.backend.downloadSpeechModel.mockReturnValueOnce(run.promise);
    stub.backend.cancelSpeechDownload.mockImplementationOnce(() => {
      run.reject(new DownloadFailure("The download was cancelled.", []));
      return Promise.resolve();
    });
    download()?.click();
    cancel().click();
    await settle();
    expect(stub.backend.cancelSpeechDownload).toHaveBeenCalledExactlyOnceWith("nemotron_160ms");
    expect(stub.backend.switchSpeechModel).not.toHaveBeenCalled();
    expect(problem()).toBe("The download was cancelled.");
    expect(status()).toBe("");
    expect([download()?.hidden, download()?.hasAttribute("aria-disabled")]).toEqual([false, false]);

    // The app downloads the model in use by itself, without progress events.
    stub.backend.listSpeechModels.mockResolvedValue([{ ...NEMOTRON, cached: true }, { ...UNIFIED }]);
    stub.emit({ state: "loading", notice: "Downloading the speech model." });
    await settle();
    expect(download()?.hidden).toBe(true);
  });

  it("says plainly why a download failed, copies its report with the causes, and clears it when the user tries again", async () => {
    const stub = await openRow();
    expect(copy()?.hidden).toBe(true);
    stub.backend.downloadSpeechModel.mockRejectedValueOnce(new DownloadFailure(MESSAGE, CAUSES));
    download()?.click();
    await settle();
    expect(problem()).toBe(MESSAGE);
    expect(status()).toBe("");
    expect([download()?.hidden, download()?.hasAttribute("aria-disabled")]).toEqual([false, false]);
    expect(copy()?.hidden).toBe(false);

    stub.backend.copyReport.mockRejectedValueOnce("No clipboard tool is installed.");
    copy()?.click();
    await settle();
    expect(row().textContent).toContain("Could not copy: No clipboard tool is installed.");
    expect(copy()?.textContent).toBe("Copy report");
    copy()?.click();
    await settle();
    expect(stub.backend.copyReport).toHaveBeenLastCalledWith(MESSAGE, CAUSES);
    expect(copy()?.textContent).toBe("Copied");

    download()?.click();
    expect(problem()).toBe("");
    expect(copy()?.hidden).toBe(true);
    await settle();
    expect(download()?.hidden).toBe(true);
  });

  it("gets a chosen model ready through the app, showing its progress while the saved one stays in use, until the app saves it", async () => {
    const stub = await openRow();
    stub.speechProgress({ name: "unified_160ms", percent: 40, status: "downloading", message: null, causes: [] });
    choose(modelPicker(), "unified_160ms");
    useAnyway();
    await settle();
    expect(stub.backend.switchSpeechModel).toHaveBeenCalledExactlyOnceWith("on-device", "unified_160ms");
    expect(modelPicker().value).toBe("unified_160ms");
    expect(status()).toBe("Getting Nemotron Unified ready: downloading 40%. Nemotron Streaming stays in use until then.");
    expect([meter().hidden, meter().value, cancel().hidden, download()?.hidden]).toEqual([false, 40, false, true]);
    expect(summaryText()).toBe("Next dictation: On this computer · Nemotron Streaming · Ready");
    stub.speechProgress({ name: "unified_160ms", percent: 100, status: "verifying", message: null, causes: [] });
    expect(status()).toBe("Getting Nemotron Unified ready: checking files. Nemotron Streaming stays in use until then.");
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();

    stub.backend.getSettings.mockResolvedValue(local("unified_160ms"));
    stub.changedElsewhere();
    await settle();
    expect(summaryText()).toBe("Next dictation: On this computer · Nemotron Unified · Ready");
    expect([modelPicker().value, status()]).toEqual(["unified_160ms", ""]);
  });

  it("shows a switch already in flight when the page opens", async () => {
    await openRow(local(), (s) => {
      s.backend.pendingSpeechModel.mockResolvedValue({ id: "on-device", name: "unified_160ms" });
    });
    expect(modelPicker().value).toBe("unified_160ms");
    expect(status()).toBe("Getting Nemotron Unified ready. Nemotron Streaming stays in use until then.");
    expect(cancel().hidden).toBe(false);
  });

  it("follows the latest of two choices and ignores the failure of the one it replaced", async () => {
    const stub = await openRow(local(), (s) => {
      s.backend.listSpeechModels.mockResolvedValue([{ ...NEMOTRON }, { ...UNIFIED }, { ...WHISPER }]);
    });
    const first = deferred();
    stub.backend.switchSpeechModel.mockReturnValueOnce(first.promise);
    choose(modelPicker(), "unified_160ms");
    useAnyway();
    choose(modelPicker(), "whisper_turbo_cpu");
    useAnyway();
    first.reject(new DownloadFailure("The download was replaced.", ["replaced"]));
    await settle();
    expect(stub.backend.switchSpeechModel.mock.calls).toEqual([["on-device", "unified_160ms"], ["on-device", "whisper_turbo_cpu"]]);
    expect(modelPicker().value).toBe("whisper_turbo_cpu");
    expect(status()).toBe("Getting Whisper Turbo · CPU (experimental) ready. Nemotron Streaming stays in use until then.");
    expect(problem()).toBe("");
  });

  it.each([
    ["Cancel", () => { cancel().focus(); cancel().click(); }],
    ["choosing the saved model again", () => { modelPicker().focus(); choose(modelPicker(), "nemotron_160ms"); }],
  ] as const)("stops a switch in flight with %s, back to the saved model, with focus on the model picker", async (_case, stop) => {
    const stub = await openRow();
    const first = deferred();
    stub.backend.switchSpeechModel.mockReturnValueOnce(first.promise);
    choose(modelPicker(), "unified_160ms");
    useAnyway();
    stop();
    first.reject(new DownloadFailure("The download was cancelled.", []));
    await settle();
    expect(stub.backend.switchSpeechModel.mock.calls).toEqual([["on-device", "unified_160ms"], ["on-device", "nemotron_160ms"]]);
    expect(stub.backend.cancelSpeechDownload).not.toHaveBeenCalled();
    expect([modelPicker().value, status(), problem()]).toEqual(["nemotron_160ms", "", ""]);
    expect(document.activeElement).toBe(modelPicker());
  });

  it.each([
    ["the app refuses it", (stub: ReturnType<typeof stubBackend>) => {
      stub.backend.switchSpeechModel.mockRejectedValueOnce(new DownloadFailure(MESSAGE, CAUSES));
      return () => undefined;
    }],
    ["its download fails", (stub: ReturnType<typeof stubBackend>) => {
      const run = deferred();
      stub.backend.switchSpeechModel.mockReturnValueOnce(run.promise);
      return () => {
        stub.speechProgress({ name: "unified_160ms", percent: 0, status: "failed", message: MESSAGE, causes: CAUSES });
        run.reject(new DownloadFailure(MESSAGE, CAUSES));
      };
    }],
  ] as const)("says plainly why a chosen model could not be got ready when %s, and keeps the saved one", async (_case, prepare) => {
    const stub = await openRow();
    const fail = prepare(stub);
    choose(modelPicker(), "unified_160ms");
    useAnyway();
    fail();
    await settle();
    expect(problem()).toBe(MESSAGE);
    expect(copy()?.hidden).toBe(false);
    expect([modelPicker().value, status()]).toEqual(["nemotron_160ms", ""]);
    expect(summaryText()).toBe("Next dictation: On this computer · Nemotron Streaming · Ready");
  });

  it("gets a model folder of the user's own ready through the app, asking for its path first", async () => {
    const stub = await openRow();
    expect(folderForm().hidden).toBe(true);
    choose(modelPicker(), "__folder");
    expect(folderForm().hidden).toBe(false);
    expect(document.activeElement).toBe(folderPath());
    within(row(), "Use folder").click();
    await settle();
    expect(problem()).toBe("Type the folder path first.");
    expect(copy()?.hidden).toBe(true);
    expect(stub.backend.switchSpeechModel).not.toHaveBeenCalled();

    stub.backend.switchSpeechModel.mockRejectedValueOnce(new DownloadFailure("There is no folder at /models/gone.", []));
    typeIn(folderPath(), " /models/gone ");
    within(row(), "Use folder").click();
    expect(stub.backend.switchSpeechModel).toHaveBeenCalledExactlyOnceWith("on-device", "/models/gone");
    expect(problem()).toBe("");
    expect(status()).toBe("Getting gone ready: checking the folder. Nemotron Streaming stays in use until then.");
    await settle();
    expect(problem()).toBe("There is no folder at /models/gone.");
    expect([modelPicker().value, status(), folderForm().hidden, folderPath().value]).toEqual(["__folder", "", false, " /models/gone "]);
    expect(summaryText()).toBe("Next dictation: On this computer · Nemotron Streaming · Ready");
  });

  it("says why the catalog could not be listed and still offers a model folder of the user's own", async () => {
    const stub = await openRow(local(), (s) => {
      s.backend.listSpeechModels.mockRejectedValueOnce("Thalvi could not find a folder to keep its models in.");
    });
    expect(row().textContent).toContain("Thalvi could not find a folder to keep its models in.");
    expect(listed().at(-1)).toEqual(["__folder", "Your own model folder…"]);
    choose(modelPicker(), "__folder");
    typeIn(folderPath(), "/models/mine");
    within(row(), "Use folder").click();
    expect(stub.backend.switchSpeechModel).toHaveBeenCalledExactlyOnceWith("on-device", "/models/mine");
  });

  it("warns before a likely too slow model switches: nothing is fetched on the pick or Keep current, Use anyway switches once", async () => {
    const stub = await openRow(local(), (s) => {
      s.backend.listSpeechModels.mockResolvedValue([{ ...NEMOTRON, cached: true }, { ...UNIFIED }, { ...WHISPER }]);
    });
    expect(listed()[1]).toEqual(["unified_160ms", "Nemotron Unified · 25 languages · 647 MB · likely too slow here"]);

    choose(modelPicker(), "unified_160ms");
    await settle();
    expect(stub.backend.switchSpeechModel).not.toHaveBeenCalled();
    expect(stub.backend.downloadSpeechModel).not.toHaveBeenCalled();
    expect(stub.backend.cancelSpeechDownload).not.toHaveBeenCalled();
    expect(modelPicker().value).toBe("unified_160ms"); // the pick stays shown while the warning is up
    expect(warning()?.hidden).toBe(false);
    expect(warning()?.textContent ?? "").toContain("Nemotron Unified will likely be too slow on this computer's CPU.");
    expect(warning()?.textContent ?? "").toContain("Parakeet TDT v3 covers the same languages and is lighter.");

    within(warning() as HTMLElement, "Keep current").focus();
    within(warning() as HTMLElement, "Keep current").click();
    await settle();
    expect(stub.backend.switchSpeechModel).not.toHaveBeenCalled();
    expect(stub.backend.downloadSpeechModel).not.toHaveBeenCalled();
    expect([modelPicker().value, warning()?.hidden]).toEqual(["nemotron_160ms", true]);
    // focus returns to the drop-down
    expect(document.activeElement).toBe(modelPicker());

    choose(modelPicker(), "unified_160ms");
    choose(modelPicker(), "nemotron_160ms");
    expect(stub.backend.switchSpeechModel).not.toHaveBeenCalled();
    expect([modelPicker().value, warning()?.hidden]).toEqual(["nemotron_160ms", true]);

    choose(modelPicker(), "unified_160ms");
    within(warning() as HTMLElement, "Use anyway").focus();
    within(warning() as HTMLElement, "Use anyway").click();
    await settle();
    expect(stub.backend.switchSpeechModel).toHaveBeenCalledExactlyOnceWith("on-device", "unified_160ms");
    expect(warning()?.hidden).toBe(true);
    // focus returns to a visible control
    expect(document.activeElement).toBe(modelPicker());
    expect(status()).toBe("Getting Nemotron Unified ready. Nemotron Streaming stays in use until then.");
    expect(modelPicker().value).toBe("unified_160ms"); // the switch in flight is the selection
  });

  it("names Parakeet TDT v3 in the warning only for a model with languages other than English", async () => {
    const englishOnly = { ...UNIFIED, name: "slow_english", title: "Slow English", languages: ["English"] };
    await openRow(local(), (s) => {
      s.backend.listSpeechModels.mockResolvedValue([{ ...NEMOTRON, cached: true }, englishOnly]);
    });
    choose(modelPicker(), "slow_english");
    await settle();
    expect(warning()?.hidden).toBe(false);
    expect(warning()?.textContent ?? "").toContain("Slow English will likely be too slow on this computer's CPU.");
    expect(warning()?.textContent ?? "").not.toContain("Parakeet");
  });

  it("leaves a running download and its cancel untouched while the warning is up", async () => {
    const stub = await openRow();
    const run = deferred();
    stub.backend.downloadSpeechModel.mockReturnValueOnce(run.promise);
    download()?.click();
    stub.speechProgress({ name: "nemotron_160ms", percent: 40, status: "downloading", message: null, causes: [] });
    choose(modelPicker(), "unified_160ms");
    await settle();
    expect(warning()?.hidden).toBe(false);
    expect(status()).toBe("Nemotron Streaming: downloading 40%.");
    expect(stub.backend.switchSpeechModel).not.toHaveBeenCalled();
    within(warning() as HTMLElement, "Keep current").click();
    await settle();
    expect(status()).toBe("Nemotron Streaming: downloading 40%.");
    expect(stub.backend.cancelSpeechDownload).not.toHaveBeenCalled();
    expect(stub.backend.switchSpeechModel).not.toHaveBeenCalled();
    run.resolve();
  });
});

describe("writing", () => {
  const endpoint = { url: "http://127.0.0.1:8000/v1", model: "glimmer", api_key: "k" };
  const reason = (label: string): string => rowOf(label).querySelector<HTMLElement>(".note:not([hidden])")?.textContent ?? "";

  it.each([
    ["Writing endpoint address", "Model on this server"],
    ["Model on this server", "Writing endpoint address"],
  ] as const)("applies the endpoint with a masked key and clears the error when %s is entered first", async (first, second) => {
    const stub = await open();
    goTo("providers");
    expect(sent_writing_fields()).toEqual(["", "", ""]);
    const field = control(first, "input");
    const values = { "Writing endpoint address": endpoint.url, "Model on this server": endpoint.model };
    type(field, values[first]);
    await settle();
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    const incomplete = "The address and the model of the writing endpoint go together: fill in both.";
    expect(reason(first)).toBe(incomplete);
    expect(field.getAttribute("aria-invalid")).toBe("true");

    const saved = deferred();
    const save = stub.backend.saveSettings.getMockImplementation();
    stub.backend.saveSettings.mockImplementationOnce(async (patch) => {
      await saved.promise;
      return save?.(patch);
    });
    const calls = () => Object.entries(stub.backend).map(([name, call]) => [name, call.mock.calls.length]);
    const before = calls();
    type(control(second, "input"), values[second]);
    await settle();
    expect(reason(first)).toBe(incomplete);
    saved.resolve();
    await settle();

    expect(reason(first)).toBe("");
    expect(field.getAttribute("aria-invalid")).toBe("false");
    field.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(field.value).toBe(values[first]);
    type(control("Writing API key", "input"), endpoint.api_key);
    expect(control("Writing API key", "input").type).toBe("password");
    await settle();
    expect(sent(stub).writing).toEqual(endpoint);
    const grew = calls()
      .filter(([, count], index) => count !== before[index]?.[1])
      .map(([name]) => name);
    // The settings are read back for where the key is kept now.
    expect(grew).toEqual(["getSettings", "saveSettings"]);
  });

  it("shows a saved endpoint and removes it once both its address and model are emptied", async () => {
    const stub = await open({ ...SETTINGS, writing: { url: endpoint.url, model: endpoint.model, has_key: true } });
    goTo("providers");
    expect(sent_writing_fields()).toEqual([endpoint.url, endpoint.model, ""]);
    expect(control("Writing API key", "input").placeholder).toBe("A key is saved");
    type(control("Writing endpoint address", "input"), "");
    await settle();
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    type(control("Model on this server", "input"), "");
    await settle();
    expect(sent(stub).writing).toBeNull();
  });

  it("keeps the saved writing key unless its field is edited or it is cleared", async () => {
    const writing = { url: endpoint.url, model: endpoint.model, has_key: true };
    const stub = await open({ ...SETTINGS, writing });
    goTo("providers");
    type(control("Model on this server", "input"), "updated");
    await settle();
    expect(sent(stub).writing).toEqual({ ...writing, model: "updated" });
    const clear = button("Clear saved writing key");
    clear.focus();
    clear.click();
    await settle();
    expect(stub.applied()[1]?.writing).toEqual({ ...writing, model: "updated", api_key: "" });
    expect(clear.hidden).toBe(true);
    expect(document.activeElement).toBe(control("Writing API key", "input"));
  });

  describe("prompt", () => {
    const fallback = SETTINGS.writing_default_prompt;
    const area = (): HTMLTextAreaElement => rowOf("Writing prompt").querySelector("textarea") as HTMLTextAreaElement;
    const disclosure = (): HTMLDetailsElement => root.querySelector('details[data-fold="chat/writing/prompt"]') as HTMLDetailsElement;
    const showPrompt = (): void => {
      if (!disclosure().open) disclosure().querySelector("summary")?.click();
    };
    const restore = (): HTMLButtonElement => button("Restore default prompt");
    const saved = { url: endpoint.url, model: endpoint.model, has_key: true };

    it.each(["with focus on Restore", "after focus moves"] as const)("shows the default, applies an edit with the endpoint, and restores the default %s", async (focus) => {
      const stub = await open({ ...SETTINGS, writing: saved });
      goTo("chat");
      showPrompt();
      expect(area().value).toBe(fallback);
      expect(restore().disabled).toBe(true);

      typeIn(area(), "Write short emails.\nNo greeting.");
      await settle();
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      area().dispatchEvent(new Event("change", { bubbles: true }));
      await settle();
      expect(restore().disabled).toBe(false);
      expect(sent(stub).writing).toEqual({ ...saved, prompt: "Write short emails.\nNo greeting." });

      const saving = deferred();
      const save = stub.backend.saveSettings.getMockImplementation();
      stub.backend.saveSettings.mockImplementationOnce(async (patch) => {
        await saving.promise;
        await save?.(patch);
      });
      restore().focus();
      restore().click();
      await settle();
      expect(restore().disabled).toBe(false);
      const expectedFocus = focus === "after focus moves" ? button("Writing & formatting") : area();
      if (focus === "after focus moves") expectedFocus.focus();
      saving.resolve();
      await settle();
      expect(area().value).toBe(fallback);
      expect(restore().disabled).toBe(true);
      expect(document.activeElement).toBe(expectedFocus);
      expect(stub.applied()[1]?.writing).toEqual(saved);
    });

    it("shows a saved prompt when Settings is reopened and keeps it through other edits", async () => {
      const writing = { ...saved, prompt: "Be brief." };
      const stub = await open({ ...SETTINGS, writing });
      goTo("chat");
      showPrompt();
      expect(area().value).toBe("Be brief.");
      expect(restore().disabled).toBe(false);
      goTo("providers");
      type(control("Model on this server", "input"), "updated");
      await settle();
      expect(sent(stub).writing).toEqual({ ...writing, model: "updated" });
    });

    it("applies no prompt while the endpoint is empty", async () => {
      const stub = await open();
      goTo("chat");
      showPrompt();
      type(area(), "Be brief.");
      await settle();
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      expect(reason("Writing prompt")).toBe("Set the address and the model of the writing endpoint first.");
    });

    it("shows the app's refusal of a blank prompt under it", async () => {
      const withEndpoint = await open({ ...SETTINGS, writing: saved });
      goTo("chat");
      showPrompt();
      withEndpoint.backend.saveSettings.mockRejectedValue("writing.prompt must not be blank. Restore the default to start over.");
      type(area(), "  ");
      await settle();
      expect(reason("Writing prompt")).toBe("writing.prompt must not be blank. Restore the default to start over.");
      expect(area().value).toBe("  ");
    });
  });

  describe("dictation style", () => {
    const picker = (): HTMLSelectElement => control("Dictation style", "select");

    it("is As said by default, works without an endpoint and stores a chosen style", async () => {
      const stub = await open();
      goTo("chat");
      expect(picker().value).toBe("as_said");
      expect(picker().disabled).toBe(false);
      for (const style of ["polished", "casual", "notes"]) {
        choose(picker(), style);
        await settle();
        expect(sent(stub).writing).toEqual({ style });
        expect(picker().value).toBe(style);
      }
    });

    it("keeps the style through other edits and clearing the endpoint, and removes it on As said", async () => {
      const writing = { url: endpoint.url, model: endpoint.model, has_key: true, style: "casual" } as const;
      const stub = await open({ ...SETTINGS, writing });
      goTo("chat");
      expect(picker().value).toBe("casual");
      goTo("providers");
      type(control("Model on this server", "input"), "updated");
      await settle();
      expect(sent(stub).writing).toEqual({ ...writing, model: "updated" });
      type(control("Writing endpoint address", "input"), "");
      type(control("Model on this server", "input"), "");
      await settle();
      expect(sent(stub).writing).toEqual({ style: "casual" });
      goTo("chat");
      choose(picker(), "as_said");
      await settle();
      expect(sent(stub).writing).toBeNull();
      expect(picker().value).toBe("as_said");
    });
  });

  describe("write numbers as digits", () => {
    const toggle = (): HTMLInputElement => control("Write numbers as digits", "input");

    it("is on by default and works without a writing endpoint", async () => {
      const stub = await open();
      goTo("formatting");
      expect(toggle().checked).toBe(true);
      expect(toggle().disabled).toBe(false);
      toggle().click();
      await settle();
      expect(sent(stub).writing).toEqual({ numbers_as_digits: false });
      toggle().click();
      await settle();
      expect(sent(stub).writing).toBeNull();
    });

    it("keeps an explicit off through other edits and clearing the endpoint", async () => {
      const writing = { url: endpoint.url, model: endpoint.model, has_key: true };
      const stub = await open({ ...SETTINGS, writing });
      goTo("formatting");
      toggle().click();
      await settle();
      expect(sent(stub).writing).toEqual({ ...writing, numbers_as_digits: false });
      goTo("providers");
      type(control("Model on this server", "input"), "updated");
      await settle();
      expect(sent(stub).writing).toEqual({
        ...writing,
        model: "updated",
        numbers_as_digits: false,
      });
      type(control("Writing endpoint address", "input"), "");
      type(control("Model on this server", "input"), "");
      await settle();
      expect(sent(stub).writing).toEqual({ numbers_as_digits: false });
      goTo("formatting");
      expect(toggle().checked).toBe(false);
    });

    it("shows an explicit off from the file and turns it back on", async () => {
      const stub = await open({ ...SETTINGS, writing: { ...endpoint, has_key: true, numbers_as_digits: false } });
      goTo("formatting");
      expect(toggle().checked).toBe(false);
      toggle().click();
      await settle();
      expect(sent(stub).writing).not.toHaveProperty("numbers_as_digits");
      expect(sent(stub).writing?.url).toBe(endpoint.url);
    });
  });

  describe("spoken commands", () => {
    const formatting = (): HTMLInputElement => control("Spoken formatting", "input");
    const symbols = (): HTMLInputElement => control("Spoken punctuation & symbols", "input");

    it("stores the independent switches only when on and needs no endpoint", async () => {
      const stub = await open();
      goTo("chat");
      button("Spoken formatting setup").click();
      expect(formatting().closest("section")?.hidden).toBe(false);
      expect(document.activeElement).toBe(formatting());
      for (const toggle of [formatting(), symbols()]) {
        expect(toggle.checked).toBe(false);
        expect(toggle.disabled).toBe(false);
      }
      formatting().click();
      await settle();
      expect(sent(stub).writing).toEqual({ spoken_formatting: true });
      symbols().click();
      await settle();
      expect(sent(stub).writing).toEqual({ spoken_formatting: true, spoken_symbols: true });
      goTo("formatting");
      formatting().click();
      await settle();
      expect(sent(stub).writing).toEqual({ spoken_symbols: true });
      goTo("formatting");
      symbols().click();
      await settle();
      expect(stub.backend.saveSettings).toHaveBeenLastCalledWith({ writing: { spoken_symbols: null } });
      expect(sent(stub).writing).toBeNull();
    });

    it("does not erase a writing setting that changed elsewhere while turning off the last switch it shows", async () => {
      const stub = await open({ ...SETTINGS, writing: { spoken_symbols: true } });
      goTo("formatting");
      await stub.backend.saveSettings({ writing: { spoken_formatting: true } });
      symbols().click();
      await settle();
      expect(sent(stub).writing).toEqual({ spoken_formatting: true });
    });

    it("keeps local formatting when the writing endpoint is cleared", async () => {
      const stub = await open({
        ...SETTINGS,
        writing: { ...endpoint, has_key: true, spoken_formatting: true, spoken_symbols: true, numbers_as_digits: false },
      });
      goTo("formatting");
      expect(formatting().checked).toBe(true);
      expect(symbols().checked).toBe(true);
      goTo("providers");
      type(control("Writing endpoint address", "input"), "");
      type(control("Model on this server", "input"), "");
      await settle();
      expect(sent(stub).writing).toEqual({
        spoken_formatting: true,
        spoken_symbols: true,
        numbers_as_digits: false,
      });
    });
  });

  describe("clean up dictation", () => {
    const toggle = (): HTMLInputElement => control("Clean up dictation", "input");

    it("is disabled until a writing endpoint is set, then stores the switch only when on", async () => {
      const stub = await open();
      goTo("chat");
      expect(toggle().disabled).toBe(true);
      expect(rowOf("Clean up dictation").closest(".grp")?.querySelector('[role="status"]:not([hidden])')?.textContent).toBe("Set up a writing model under Providers first.");
      toggle().click();
      await settle();
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();

      goTo("providers");
      type(control("Writing endpoint address", "input"), endpoint.url);
      type(control("Model on this server", "input"), endpoint.model);
      await settle();
      goTo("chat");
      expect(toggle().disabled).toBe(false);
      const notice = document.getElementById(control("Clean up dictation", "input").getAttribute("aria-describedby") ?? "");
      expect(notice?.hidden).toBe(true);
      toggle().click();
      await settle();
      expect(sent(stub).writing).toMatchObject({ clean_dictation: true });

      toggle().click();
      await settle();
      expect(sent(stub).writing).not.toHaveProperty("clean_dictation");
    });
  });

  describe("opening phrases", () => {
    const saved = { url: endpoint.url, model: endpoint.model, has_key: true };
    const rows = (): HTMLElement => rowOf("Opening phrase prompts");
    const addField = (): HTMLInputElement => rows().querySelector<HTMLInputElement>(".add input") as HTMLInputElement;
    const add = async (phrase: string): Promise<void> => {
      type(addField(), phrase);
      (rows().querySelector(".add button") as HTMLElement).click();
      await settle();
    };
    const notice = (): string => rows().querySelector(".note:not([hidden])")?.textContent ?? "";
    const phrases = (): (string | null)[] => Array.from(rows().querySelectorAll(".phrase:not(.add *)"), (node) => node.textContent);
    const promptOf = (phrase: string): HTMLTextAreaElement =>
      rows().querySelector(`textarea[aria-label="Prompt for “${phrase}”"]`) as HTMLTextAreaElement;

    it("adds a rule that starts as a copy of the Writing prompt and applies an edit of it", async () => {
      const stub = await open({ ...SETTINGS, writing: { ...saved, prompt: "Be brief." } });
      goTo("commands");
      button("Opening phrase setup").click();
      expect(rows().closest("section")?.hidden).toBe(false);
      expect(document.activeElement).toBe(addField());
      await add("  Write me an E-mail, ");
      expect(phrases()).toEqual(["“write me an e mail”"]);
      expect(promptOf("write me an e mail").value).toBe("Be brief.");
      expect(addField().value).toBe("");
      type(promptOf("write me an e mail"), "Greeting, body, sign-off.");
      await add("write a message");
      expect(promptOf("write a message").value).toBe("Be brief.");
      expect(sent(stub).writing).toEqual({
        ...saved,
        prompt: "Be brief.",
        openings: [
          { phrase: "write me an e mail", prompt: "Greeting, body, sign-off." },
          { phrase: "write a message", prompt: "Be brief." },
        ],
      });
    });

    it("shows saved rules, removes one, and sends no list once the last is gone", async () => {
      const openings = [
        { phrase: "write me an email", prompt: "Email." },
        { phrase: "write a message", prompt: "Message." },
      ];
      const stub = await open({ ...SETTINGS, writing: { ...saved, openings } });
      goTo("chat");
      expect(phrases()).toEqual(["“write me an email”", "“write a message”"]);
      expect(promptOf("write a message").value).toBe("Message.");
      const removeFirst = rows().querySelector<HTMLElement>('button[aria-label="Remove “write me an email”"]') as HTMLElement;
      removeFirst.focus();
      removeFirst.click();
      await settle();
      expect(sent(stub).writing).toEqual({ ...saved, openings: [openings[1]] });
      const removeLast = rows().querySelector<HTMLElement>('button[aria-label="Remove “write a message”"]') as HTMLElement;
      expect(document.activeElement).toBe(removeLast);
      removeLast.click();
      await settle();
      expect(stub.applied()[1]?.writing).toEqual(saved);
      expect(document.activeElement).toBe(addField());
    });

    it("refuses a phrase that is already there, ignoring case and punctuation, and an empty one", async () => {
      const stub = await open({ ...SETTINGS, writing: { ...saved, openings: [{ phrase: "write me an email", prompt: "Email." }] } });
      goTo("chat");
      await add("Write me an email!");
      expect(notice()).toBe("“write me an email” is already in the list.");
      expect(addField().value).toBe("Write me an email!");
      expect(phrases()).toEqual(["“write me an email”"]);
      expect(promptOf("write me an email").value).toBe("Email.");
      await add(" ?! ");
      expect(notice()).toBe("Type the phrase to add first.");
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    });

    it("adds no rule while the endpoint is empty", async () => {
      const stub = await open();
      goTo("chat");
      await add("write me an email");
      expect(notice()).toBe("Set the writing endpoint first: the address and the model.");
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    });

    it("shows the app's refusal of a blank rule prompt under it", async () => {
      const withEndpoint = await open({ ...SETTINGS, writing: { ...saved, openings: [{ phrase: "write me an email", prompt: "Email." }] } });
      goTo("chat");
      withEndpoint.backend.saveSettings.mockRejectedValue("writing.openings has a blank prompt for “write me an email”.");
      type(promptOf("write me an email"), "  ");
      await settle();
      expect(notice()).toBe("writing.openings has a blank prompt for “write me an email”.");
      expect(promptOf("write me an email").value).toBe("  ");
      const prompt = promptOf("write me an email");
      expect(rows().textContent).not.toContain("Applied.");
      prompt.dispatchEvent(new Event("blur"));
      await settle();
      expect(withEndpoint.backend.saveSettings).toHaveBeenCalledTimes(2);
      prompt.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
      expect(prompt.value).toBe("Email.");
      expect(notice()).toBe("");
    });

    it("keeps the prompt field in the page when a blur saves an edit", async () => {
      const stub = await open({ ...SETTINGS, writing: { ...saved, openings: [{ phrase: "write me an email", prompt: "Email." }] } });
      goTo("chat");
      const prompt = promptOf("write me an email");
      typeIn(prompt, "Greeting, body, sign-off.");
      prompt.focus();
      prompt.blur();
      await settle();
      expect(stub.backend.saveSettings).toHaveBeenCalledTimes(1);
      expect(promptOf("write me an email")).toBe(prompt);
      expect(document.activeElement).not.toBe(prompt);
      prompt.focus();
      typeIn(prompt, "Greeting, body, sign-off. Done.");
      prompt.blur();
      await settle();
      expect(sent(stub).writing?.openings).toEqual([{ phrase: "write me an email", prompt: "Greeting, body, sign-off. Done." }]);
    });
  });

  describe("app styles", () => {
    const saved = { url: endpoint.url, model: endpoint.model, has_key: true };
    const style = { app: "firefox", prompt: "Polite email." };
    const rows = (): HTMLElement => rowOf("App styles");
    const field = (label: string): HTMLInputElement | HTMLTextAreaElement =>
      rows().querySelector(`[aria-label="${label}"]`) as HTMLInputElement | HTMLTextAreaElement;
    const notice = (): string => rows().querySelector(".ctl > .stack > .note:not([hidden])")?.textContent ?? "";

    it.each([undefined, "Be brief."])("adds by name with a copy of the Writing prompt (%s)", async (prompt) => {
      const writing = { ...saved, ...(prompt === undefined ? {} : { prompt }) };
      const stub = await open({ ...SETTINGS, writing });
      goTo("chat");
      within(rows(), "Add by name").click();
      typeIn(field("New app"), "  Slack.exe  ");
      within(rows(), "Add").click();
      await settle();
      expect(sent(stub).writing).toEqual({ ...writing, apps: [{ app: "Slack.exe", prompt: prompt ?? SETTINGS.writing_default_prompt }] });
      expect(field("Prompt for app “Slack.exe”").value).toBe(prompt ?? SETTINGS.writing_default_prompt);
      expect(field("Title contains for “Slack.exe”").getAttribute("placeholder")).toBe("—");
      expect(field("New app").value).toBe("");
      expect(document.activeElement).toBe(within(rows(), "Add by name"));
      expect(rows().textContent).toContain("A prompt for the app you write into.");
    });

    it.each(["Gmail", ""])("offers the current app's title and lets it be cleared before adding (%s)", async (title) => {
      const stub = await open({ ...SETTINGS, writing: saved });
      stub.backend.getCurrentApp.mockResolvedValue({ app: "firefox", title: "Gmail" });
      goTo("chat");
      within(rows(), "Add the app you're in now").click();
      await settle();
      expect(stub.backend.getCurrentApp).toHaveBeenCalledOnce();
      expect(field("New app").value).toBe("firefox");
      expect(field("New title contains (optional)").value).toBe("Gmail");
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      typeIn(field("New title contains (optional)"), title);
      within(rows(), "Add").click();
      await settle();
      expect(sent(stub).writing?.apps).toEqual([{ app: "firefox", ...(title === "" ? {} : { title }), prompt: SETTINGS.writing_default_prompt }]);
    });

    it.each([
      ["App", undefined, "kitty", { app: "kitty" }],
      ["Prompt for app", undefined, "One-line commit message.", { prompt: "One-line commit message." }],
      ["Title contains", undefined, "  Gmail  ", { title: "Gmail" }],
      ["Title contains", "Gmail", "  ", {}],
    ] as const)("saves an edit of %s from title %s to %s, keeping the other style", async (label, title, value, changed) => {
      const apps = [{ ...style, ...(title === undefined ? {} : { title }) }, { ...style, title: "Work", prompt: "Work email." }];
      const stub = await open({ ...SETTINGS, writing: { ...saved, apps } });
      goTo("chat");
      type(field(`${label}${label === "Prompt for app" ? "" : " for"} “firefox”`), value);
      await settle();
      expect(sent(stub).writing?.apps).toEqual([{ ...style, ...changed }, apps[1]]);
    });

    it("keeps the prompt field in the page when a blur saves an edit", async () => {
      const stub = await open({ ...SETTINGS, writing: { ...saved, apps: [style] } });
      goTo("chat");
      const prompt = field("Prompt for app “firefox”") as HTMLTextAreaElement;
      typeIn(prompt, "One-line commit message.");
      prompt.focus();
      prompt.blur();
      await settle();
      expect(stub.backend.saveSettings).toHaveBeenCalledTimes(1);
      expect(field("Prompt for app “firefox”")).toBe(prompt);
      prompt.focus();
      typeIn(prompt, "One-line commit message. Done.");
      prompt.blur();
      await settle();
      expect(sent(stub).writing?.apps).toEqual([{ ...style, prompt: "One-line commit message. Done." }]);
    });

    it("removes only the chosen style and drops apps from settings when the last is gone", async () => {
      const apps = [style, { ...style, title: "Work", prompt: "Work email." }];
      const openings = [{ phrase: "write an email", prompt: "Email." }];
      const stub = await open({ ...SETTINGS, writing: { ...saved, apps, openings } });
      goTo("chat");
      const remove = (): HTMLButtonElement => rows().querySelector('button[aria-label="Remove app style for “firefox”"]') as HTMLButtonElement;
      remove().focus();
      remove().click();
      await settle();
      expect(sent(stub).writing).toEqual({ ...saved, apps: [apps[1]], openings });
      expect(document.activeElement).toBe(remove());
      remove().click();
      await settle();
      expect(sent(stub).writing).toEqual({ ...saved, openings });
      expect(document.activeElement).toBe(within(rows(), "Add by name"));
      expect(stub.backend.saveSettings).toHaveBeenLastCalledWith({ writing: { apps: null } });
      expect(rows().querySelector("textarea")).toBeNull();
    });

    it.each([
      [saved, "  ", "Type the app name to add first."],
      [null, "firefox", "Set the writing endpoint first: the address and the model."],
    ])("refuses an add with endpoint %s and app %s", async (writing, app, message) => {
      const stub = await open({ ...SETTINGS, writing });
      goTo("chat");
      within(rows(), "Add by name").click();
      typeIn(field("New app"), app);
      within(rows(), "Add").click();
      await settle();
      expect(notice()).toBe(message);
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      expect(field("New app").value).toBe(app);
    });

    it.each(["add", "prompt", "remove"])("shows a refused %s in the section and keeps the saved list", async (action) => {
      const stub = await open({ ...SETTINGS, writing: { ...saved, apps: [style] } });
      const refusal = "Thalvi could not save the app style: the config file is read-only.";
      stub.backend.saveSettings.mockRejectedValue(refusal);
      goTo("chat");
      if (action === "add") {
        within(rows(), "Add by name").click();
        typeIn(field("New app"), "kitty");
        within(rows(), "Add").click();
      } else if (action === "prompt") {
        type(field("Prompt for app “firefox”"), "Be brief.");
      } else {
        within(rows(), "Remove").click();
      }
      await settle();
      expect(notice()).toBe(refusal);
      expect(stub.applied()).toEqual([]);
      expect(field("App for “firefox”").value).toBe("firefox");
      expect(rows().querySelector(".applied")?.textContent ?? "").toBe("");
    });

    it.each([false, true])("explains an unknown current app or a lookup failure (failure %s)", async (failure) => {
      const stub = await open({ ...SETTINGS, writing: saved });
      if (failure) stub.backend.getCurrentApp.mockRejectedValue("Thalvi could not read the current app.");
      goTo("chat");
      within(rows(), "Add the app you're in now").click();
      await settle();
      expect(notice()).toBe(failure ? "Thalvi could not read the current app." : "Thalvi doesn't know which app you were in yet. Choose Add by name, or write into the app once and try again.");
      expect(field("New app").closest("[hidden]")).not.toBeNull();
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    });

    it("shows GNOME's reason and the existing app styles read-only", async () => {
      const apps = [style, { app: "kitty", title: "Thalvi", prompt: "One-line commit message." }];
      const stub = stubBackend({ ...SETTINGS, writing: { ...saved, apps } });
      const reason = "GNOME doesn't say which app you're in, so app styles don't apply here.";
      stub.backend.getAppStylesUnavailable.mockResolvedValue(reason);
      mountSettings(root, stub.backend);
      await settle();
      goTo("chat");
      expect(rows().textContent).toContain(reason);
      expect(rows().textContent).toContain("firefox");
      expect(rows().textContent).toContain("Title contains: —");
      expect(rows().textContent).toContain("Title contains: Thalvi");
      expect(Array.from(rows().querySelectorAll("textarea"), (area) => [area.value, area.readOnly])).toEqual(apps.map((app) => [app.prompt, true]));
      expect(rows().querySelector("input, button")).toBeNull();
      expect(stub.backend.getCurrentApp).not.toHaveBeenCalled();
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    });

    it.each([
      { apps: [style] },
      { openings: [{ phrase: "write an email", prompt: "Email." }] },
    ])("refuses to clear an endpoint that still has rules (%s)", async (rules) => {
      const stub = await open({ ...SETTINGS, writing: { ...saved, ...rules } });
      goTo("providers");
      type(control("Writing endpoint address", "input"), "");
      await settle();
      type(control("Model on this server", "input"), "");
      await settle();
      expect(reason("Model on this server")).toBe("Set the address and the model of the writing endpoint first.");
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    });
  });

  function sent_writing_fields(): string[] {
    return ["Writing endpoint address", "Model on this server", "Writing API key"].map((label) => control(label, "input").value);
  }
});

describe("folded settings", () => {
  const foldOf = (label: string): HTMLDetailsElement => {
    const row = rowOf(label);
    const fold = row.closest("details.fold") ?? row.parentElement?.querySelector<HTMLDetailsElement>(":scope > details.fold");
    if (!(fold instanceof HTMLDetailsElement)) throw new Error(`no details around ${label}`);
    return fold;
  };
  const summaryOf = (label: string): string => foldOf(label).querySelector("summary")?.textContent ?? "";

  it.each([
    ["a default threshold stays closed with only the base summary", { ...SETTINGS, wake: { ...SETTINGS.wake, capture: { model: "hey_thalvi", threshold: 0.7 } } }, "Threshold (dictation)", false, "Wake sensitivity"],
    ["a changed threshold stays closed and names the value", { ...SETTINGS, wake: { ...SETTINGS.wake, capture: { model: "hey_thalvi", threshold: 0.6 } } }, "Threshold (dictation)", false, "Wake sensitivity · threshold 0.6"],
    ["a default capture limit stays closed", { ...SETTINGS }, "Stop after silence", false, "Details"],
    ["a changed capture limit stays closed and names it", { ...SETTINGS, capture_limits: { idle: 90, max: 300 } }, "Stop after silence", false, "Details · silence 90"],
    ["default quiet timings stay closed", { ...SETTINGS }, "Quiet before paste", false, "Delays before paste, send or task"],
    ["a changed quiet timing stays closed and names it", { ...SETTINGS, ending_pause: { paste: 1.2, submit: 2.5, task: 2.5 } }, "Quiet before paste", false, "Delays before paste, send or task · paste 1.2"],
  ])("%s", async (_name, settings, label, isOpen, summary) => {
    await open(settings);
    goTo(label.startsWith("Quiet") ? "commands" : "listening");
    const fold = foldOf(label);
    expect(fold.open).toBe(isOpen);
    expect(fold.querySelector("summary")?.textContent).toBe(summary);
    expect(rowOf(label).hidden).toBe(false);
  });

  it.each([
    [0.6000000238418579, "0.6"],
    [0.55, "0.55"],
    [0.7, "0.7"],
  ])("names a threshold of %s as %s, the way its slider shows it", async (value, shown) => {
    expect(shownNumber(value)).toBe(shown);
    await open({ ...SETTINGS, wake: { ...SETTINGS.wake, capture: { model: "hey_jarvis", threshold: value } } });
    goTo("listening");
    expect(summaryOf("Threshold (dictation)")).toBe(`Wake sensitivity · threshold ${shown}`);
  });

  it("shows a group whose rows all sit inside a fold", async () => {
    await open();
    const hide = settingsLooksCss.match(/\.grp:not\(:has\(.+?\)\)\)/)?.[0];
    if (hide === undefined) throw new Error("no group hiding rule");
    for (const title of ["Capture limits", "Quiet before acting"]) {
      const heading = Array.from(root.querySelectorAll("h2")).find((node) => node.textContent === title);
      const group = heading?.closest(".grp");
      if (!(group instanceof HTMLElement)) throw new Error(`no group ${title}`);
      expect(group.matches(hide), title).toBe(false);
    }
  });

  it("folds an app's window classes and a script label, naming the class and the label", async () => {
    await open();
    goTo("commands");
    const app = root.querySelector<HTMLDetailsElement>('details[data-fold="commands/apps/slack/match"]');
    const script = root.querySelector<HTMLDetailsElement>('details[data-fold="commands/scripts/0/label"]');
    if (!app || !script) throw new Error("no app or script details");
    expect(app.open).toBe(false);
    expect(app.querySelector("summary")?.textContent).toBe("Details · slack · Slack");
    expect(script.open).toBe(false);
    expect(script.querySelector("summary")?.textContent).toBe("Details · docs");
  });

  it("keeps every hint inside one line at the narrow width", async () => {
    await open({ ...SETTINGS, stt: stt([{ ...SERVER }]) });
    goTo("recognition");
    await addKind("on_device");
    const hints = Array.from(root.querySelectorAll<HTMLElement>(".what small"), (node) => node.textContent);
    expect(hints.filter((hint) => hint.length > HINT_BUDGET)).toEqual([]);
  });

  it("remembers a disclosure the user opened across a settings reload", async () => {
    const stub = await open();
    goTo("listening");
    const before = foldOf("Stop after silence");
    before.querySelector("summary")?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    expect(before.dataset["fold"]).toBe("listening/capture-limits/limits");
    await Promise.resolve();
    stub.changedElsewhere();
    await settle();
    goTo("listening");
    expect(foldOf("Stop after silence").open).toBe(true);
    expect(summaryOf("Stop after silence")).toBe("Details");
  });
});

describe("search", () => {
  it.each([
    ["listening", "Stop after silence"],
    ["recognition", "Word list"],
    ["commands", "Scripts"],
    ["chat", "Opening phrase prompts"],
    ["overlay", "Show the draft"],
    ["history", "Recent dictations"],
    ["app", "Update channel"],
  ])("finds a setting of the %s page, and shows that page", async (page, label) => {
    await open();
    type(root.querySelector<HTMLInputElement>(".search") as HTMLInputElement, label);
    const visible = Array.from(root.querySelectorAll<HTMLElement>(".row")).filter((row) => !row.hidden && !row.closest("[hidden]"));
    expect(visible.map((row) => [row.closest("section")?.dataset["page"], row.dataset["label"]])).toEqual([[page, label.toLowerCase()]]);
  });

  it.each([
    ["listening", "onnx", "wake model (dictation)"],
    ["recognition", "terms", "word list"],
    ["commands", "windows", "apps"],
    ["chat", "offline", "dictation style"],
    ["overlay", "pill", "show the draft"],
    ["history", "damaged", "clear history"],
    ["app", "once a day", "check for updates"],
  ])("finds a setting of the %s page by the hint word “%s”, and shows that page", async (page, word, label) => {
    await open();
    type(root.querySelector<HTMLInputElement>(".search") as HTMLInputElement, word);
    const visible = Array.from(root.querySelectorAll<HTMLElement>(".row")).filter((row) => !row.hidden && !row.closest("[hidden]"));
    expect(visible.map((row) => [row.closest("section")?.dataset["page"], row.dataset["label"]])).toEqual([[page, label]]);
  });

  it("finds a folded setting by a hint word and opens its disclosure", async () => {
    await open();
    const search = root.querySelector<HTMLInputElement>(".search") as HTMLInputElement;
    const limits = root.querySelector<HTMLDetailsElement>('details[data-fold="listening/capture-limits/limits"]');
    if (!limits) throw new Error("missing details");
    expect(limits.open).toBe(false);

    type(search, "600");
    expect(limits.open).toBe(true);
    const visible = Array.from(root.querySelectorAll<HTMLElement>(".row")).filter((row) => !row.hidden && !row.closest("[hidden]"));
    expect(visible.map((row) => [row.closest("section")?.dataset["page"], row.dataset["label"]])).toEqual([
      ["listening", "stop after silence"],
      ["listening", "stop after"],
    ]);
  });

  it.each([
    ["dictation style and cleanup", "chat", "Style & formatting", "clean up dictation"],
    ["model that rewrites", "providers", "Speech servers", "writing api key"],
  ])("opens a page whose subtitle matches %s", async (query, expectedPage, group, row) => {
    await open();
    const search = root.querySelector<HTMLInputElement>(".search") as HTMLInputElement;
    type(search, query);
    const pages = Array.from(root.querySelectorAll<HTMLElement>("section[data-page]:not([hidden])"));
    expect(pages.map((page) => page.dataset["page"])).toEqual([expectedPage]);
    expect(pages[0]?.querySelector("[data-group]:not([hidden])")?.textContent).toBe(group);
    expect(pages[0]?.querySelector(`[data-label="${row}"]:not([hidden])`)).not.toBeNull();
  });

  it.each([
    ["recognizer", [["recognition", "Recognizer"]]],
    ["speech model", [["recognition", "Recognizer"]]],
    // The provider source and recording folder also mention where they run.
    ["on this computer", [["recognition", "Recognizer"], ["providers", "Local or server"], ["history", "Recordings folder"]]],
    ["word list", [["recognition", "Word list"]]],
  ])("finds the Recognition page by %s", async (term, titles) => {
    await open();
    type(root.querySelector<HTMLInputElement>(".search") as HTMLInputElement, term);
    const visible = Array.from(root.querySelectorAll<HTMLElement>(".row")).filter((row) => !row.hidden && !row.closest("[hidden]"));
    expect(visible.map((row) => [row.closest("section")?.dataset["page"], row.querySelector(".what > :first-child")?.textContent])).toEqual(titles);
  });

  it.each(["add a speech server", "add a recognizer", "speech servers"])("finds the Providers action for %s", async (query) => {
    await open();
    type(root.querySelector<HTMLInputElement>(".search") as HTMLInputElement, query);
    const visible = Array.from(root.querySelectorAll<HTMLElement>(".row, .trow.add-recognizer")).filter((row) => !row.closest("[hidden], .off"));
    expect(visible).toEqual([button("Add a speech server").parentElement]);
    expect(providers().hidden).toBe(false);
  });

  it("shows matching rows from every page and nothing else", async () => {
    await open();
    const search = root.querySelector<HTMLInputElement>(".search") as HTMLInputElement;
    type(search, "quiet");
    const visible = Array.from(root.querySelectorAll<HTMLElement>(".row")).filter((row) => !row.hidden && !row.closest("[hidden]"));
    expect(visible.map((row) => row.dataset["label"])).toEqual(["quiet before paste", "quiet before paste and enter", "quiet before running a task"]);

    type(search, "sound");
    const sounds = Array.from(root.querySelectorAll<HTMLElement>(".row")).filter((row) => !row.hidden && !row.closest("[hidden]"));
    expect(sounds).toHaveLength(5);

    type(search, "zzz");
    expect(root.querySelector(".empty")?.hasAttribute("hidden")).toBe(false);

    type(search, "");
    expect(root.querySelector<HTMLElement>("section[data-page=recognition]")?.hidden).toBe(false);
    expect(root.querySelector<HTMLElement>("section[data-page=listening]")?.hidden).toBe(true);
  });

  it("finds a folded setting and nested fields, opens their details, and closes only what the search opened", async () => {
    await open();
    const search = root.querySelector<HTMLInputElement>(".search") as HTMLInputElement;
    const limits = root.querySelector<HTMLDetailsElement>('details[data-fold="listening/capture-limits/limits"]');
    const app = root.querySelector<HTMLDetailsElement>('details[data-fold="commands/apps/slack/match"]');
    const prompt = root.querySelector<HTMLDetailsElement>('details[data-fold="chat/writing/prompt"]');
    if (!limits || !app || !prompt) throw new Error("missing details");
    expect(limits.open).toBe(false);

    type(search, "stop after silence");
    expect(limits.open).toBe(true);
    expect(limits.closest("section")?.hidden).toBe(false);
    expect(rowOf("Stop after silence").hidden).toBe(false);
    const limitsGroup = limits.closest(".grp");
    expect(limitsGroup?.matches(".grp:not(:has(.row:not([hidden])))")).toBe(false);

    type(search, "window classes");
    expect(app.open).toBe(true);
    expect(app.closest("section")?.hidden).toBe(false);
    const classes = root.querySelector<HTMLElement>('[aria-label="Window classes of slack"]');
    expect(classes?.closest("[hidden]")).toBeNull();

    expect(prompt.open).toBe(false);
    type(search, "Writing prompt");
    expect(prompt.open).toBe(true);
    expect(prompt.closest("section")?.hidden).toBe(false);
    expect(rowOf("Writing prompt").hidden).toBe(false);

    app.open = false;
    // WebKit fires toggle asynchronously after the programmatic open, which must not count as a touch.
    await new Promise((resolve) => { setTimeout(resolve, 0); });
    limits.dispatchEvent(new Event("toggle", { bubbles: true }));
    type(search, "");
    expect(limits.open).toBe(false);
    expect(app.open).toBe(false);
    expect(prompt.open).toBe(false);
    expect(root.querySelector<HTMLElement>("section[data-page=recognition]")?.hidden).toBe(false);
  });

  it("keeps a disclosure the user opened during a search after the search is cleared", async () => {
    await open();
    const search = root.querySelector<HTMLInputElement>(".search") as HTMLInputElement;
    type(search, "quiet before paste");
    const fold = root.querySelector<HTMLDetailsElement>('details[data-fold="commands/quiet/timings"]');
    if (!fold) throw new Error("no timings details");
    expect(fold.open).toBe(true);
    fold.querySelector("summary")?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    expect(fold.open).toBe(false);
    await Promise.resolve();
    fold.querySelector("summary")?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    expect(fold.open).toBe(true);
    await Promise.resolve();
    type(search, "");
    goTo("commands");
    expect(root.querySelector<HTMLDetailsElement>('details[data-fold="commands/quiet/timings"]')?.open).toBe(true);
  });

  it("keeps a disclosure open across page navigation and an entry re-render", async () => {
    const stub = await open(local());
    goTo("listening");
    const limits = root.querySelector<HTMLDetailsElement>('details[data-fold="listening/capture-limits/limits"]');
    if (!limits) throw new Error("no limits");
    limits.querySelector("summary")?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    await Promise.resolve();
    goTo("recognition");
    goTo("listening");
    expect(root.querySelector<HTMLDetailsElement>('details[data-fold="listening/capture-limits/limits"]')?.open).toBe(true);

    const search = root.querySelector<HTMLInputElement>(".search");
    if (search && search.value !== "") type(search, "");
    goTo("recognition");
    await settle();
    const fold = (): HTMLDetailsElement | null => choiceNamed("On this computer").querySelector<HTMLDetailsElement>("details.fold");
    fold()?.querySelector("summary")?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    await Promise.resolve();
    expect(fold()?.open).toBe(true);
    stub.emit({ state: "loading", notice: "Loading." });
    await settle();
    expect(fold()?.open).toBe(true);
    stub.changedElsewhere();
    await settle();
    expect(fold()?.open).toBe(true);
  });
});

describe("live controls", () => {
  it("turns listening off and puts the switch back when that fails", async () => {
    const stub = await open();
    const toggle = control("Listening", "input");
    flip(toggle);
    expect(stub.backend.setListening).toHaveBeenCalledWith(false);

    stub.backend.setListening.mockRejectedValue("No microphone.");
    flip(toggle);
    await settle();
    expect(toggle.checked).toBe(false);
    const listening = rowOf("Listening");
    const refusal = listening.closest(".grp")?.querySelector('[role="alert"]:not([hidden])');
    expect(refusal?.textContent).toBe("No microphone.");
    expect(refusal?.nextElementSibling).toBe(listening);
  });

  it("starts at login only once the OS holds the entry, and shows the OS state on load", async () => {
    const stub = await open();
    const toggle = control("Start Thalvi when I log in", "input");
    expect(toggle.checked).toBe(false);
    expect(stub.backend.getStartAtLogin).toHaveBeenCalledTimes(1);

    let saved = (): void => undefined;
    stub.backend.setStartAtLogin.mockImplementationOnce(() => new Promise<void>((resolve) => { saved = resolve; }));
    goTo("app");
    toggle.focus();
    toggle.click();
    // While the save runs the switch keeps focus and ignores another press.
    toggle.click();
    expect(toggle.disabled).toBe(false);
    expect(toggle.getAttribute("aria-disabled")).toBe("true");
    saved();
    await settle();
    expect(stub.backend.setStartAtLogin.mock.calls).toEqual([[true]]);
    expect(toggle.checked).toBe(true);
    expect(toggle.hasAttribute("aria-disabled")).toBe(false);
    expect(document.activeElement).toBe(toggle);
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();

    stub.backend.getStartAtLogin.mockResolvedValue({ kind: "available", on: true, problem: null });
    document.body.innerHTML = '<div id="settings"></div>';
    root = document.getElementById("settings") as HTMLElement;
    mountSettings(root, stub.backend);
    await settle();
    expect(control("Start Thalvi when I log in", "input").checked).toBe(true);
  });

  it("shows the refusal and the real state when the startup entry cannot be changed", async () => {
    const stub = await open();
    const toggle = control("Start Thalvi when I log in", "input");
    stub.backend.setStartAtLogin.mockRejectedValue("Thalvi could not be set to start at login: permission denied");
    flip(toggle);
    expect(toggle.getAttribute("aria-disabled")).toBe("true");
    await settle();
    expect(toggle.checked).toBe(false);
    expect(toggle.hasAttribute("aria-disabled")).toBe(false);
    expect(rowOf("Start Thalvi when I log in").querySelector(".note")?.textContent).toBe(
      "Thalvi could not be set to start at login: permission denied",
    );

    stub.backend.getStartAtLogin.mockResolvedValue({ kind: "available", on: true, problem: null });
    stub.backend.setStartAtLogin.mockRejectedValue("Thalvi could not be stopped from starting at login: busy");
    flip(toggle);
    await settle();
    expect(toggle.checked).toBe(true);
  });

  it("says why the entry was not put back on start while leaving the switch usable", async () => {
    const stub = stubBackend();
    stub.backend.getStartAtLogin.mockResolvedValue({
      kind: "available",
      on: false,
      problem: "Thalvi is turned off in the system's list of startup apps. Turn it on there, or switch it off and on here.",
    });
    mountSettings(root, stub.backend);
    await settle();
    const toggle = control("Start Thalvi when I log in", "input");
    expect(toggle.checked).toBe(false);
    expect(toggle.disabled).toBe(false);
    expect(rowOf("Start Thalvi when I log in").querySelector(".note")?.textContent).toBe(
      "Thalvi is turned off in the system's list of startup apps. Turn it on there, or switch it off and on here.",
    );
  });

  it("keeps the switch off and says why when the OS entry cannot be read", async () => {
    const stub = stubBackend();
    stub.backend.getStartAtLogin.mockRejectedValue("Thalvi could not check its startup entry: no home folder");
    mountSettings(root, stub.backend);
    await settle();
    const toggle = control("Start Thalvi when I log in", "input");
    expect(toggle.checked).toBe(false);
    expect(toggle.disabled).toBe(true);
    expect(rowOf("Start Thalvi when I log in").querySelector(".note")?.textContent).toBe(
      "Thalvi could not check its startup entry: no home folder",
    );
  });

  it("sets the keys up in GNOME, shows what it granted and why it gave none", async () => {
    const style = document.head.appendChild(document.createElement("style"));
    style.textContent = settingsCss + settingsLooksCss;
    try {
      const stub = stubBackend({
        ...SETTINGS,
        keys: [
          { action: "dictate", mode: "hold", key: "F9" },
          { action: "write", mode: "toggle", key: "F10" },
        ],
      });
      stub.backend.getKeyGrant.mockResolvedValue({ kind: "not_set_up" });
      mountSettings(root, stub.backend);
      await settle();
      const tell = stub.backend.onKeyGrant.mock.calls[0]?.[0] as (grant: KeyGrant) => void;
      const keys = rowOf("Keys in GNOME");
      const buttons = (): string[] => Array.from(keys.querySelectorAll("button"))
        .filter((button) => getComputedStyle(button).display !== "none")
        .map((button) => button.textContent);
      const banner = keys.querySelector<HTMLElement>(".banner") as HTMLElement;
      const SET_UP = "Set up keys in GNOME…";
      const CHANGE = "Change in GNOME…";
      const NOT_SET_UP = ["F9 · Hold · Dictate · not set up", "F10 · Toggle · Write · not set up"];
      const states: [KeyGrant, string[], string, string][] = [
        [{ kind: "not_set_up" }, NOT_SET_UP, SET_UP, ""],
        [{ kind: "asking" }, NOT_SET_UP, SET_UP, ""],
        [{ kind: "granted", triggers: ["Press F9", "Press <Control><Super>x"] }, ["F9 · Hold · Dictate · set in GNOME", "Ctrl+Super+X · Toggle · Write · set in GNOME"], CHANGE, ""],
        [{ kind: "granted", triggers: ["Press F8", null] }, ["F8 · Hold · Dictate · set in GNOME", "No key · Toggle · Write · set one in GNOME"], CHANGE, ""],
        [{ kind: "failed", reason: "The desktop portal did not answer." }, NOT_SET_UP, SET_UP, "The desktop portal did not answer."],
      ];
      for (const [grant, shown, button, reason] of states) {
        if (grant.kind !== "not_set_up") tell(grant);
        expect(["Key 1", "Key 2"].map((label) => rowOf(label).querySelector(".keys-bind")?.textContent)).toEqual(shown);
        expect(buttons()).toEqual([button]);
        expect(banner.hidden ? "" : banner.textContent).toBe(reason);
      }

      within(keys, SET_UP).click();
      expect(stub.backend.setUpKeys).toHaveBeenCalledOnce();
      tell({ kind: "granted", triggers: ["Press F9", "Press F10"] });
      within(keys, CHANGE).click();
      await settle();
      expect(keys.textContent).toContain("Change them in GNOME’s own Settings: Apps → Thalvi → Global Shortcuts.");

      // GNOME holds the keys, so no row records one; the rest of the row is edited as elsewhere.
      within(rowOf("Key 2"), "Edit").click();
      expect(() => within(rowOf("Key 2"), "Change…")).toThrow();
      within(rowOf("Key 2"), "Remove").click();
      await settle();
      expect(stub.backend.saveSettings).toHaveBeenLastCalledWith({ keys: [{ action: "dictate", mode: "hold", key: "F9" }] });
      expect(rowOf("Key 1").querySelector(".keys-bind")?.textContent).toBe("F9 · Hold · Dictate · set in GNOME");

      expect(() => rowOf("Paste recordings")).toThrow("no row Paste recordings");
      expect(() => rowOf("Control key")).toThrow("no row Control key");
      expect(rowOf("Desktop control").textContent).toContain("Cancel on the overlay");
    } finally {
      style.remove();
    }
  });

  describe("keys", () => {
    function press(code: string, modifiers: { ctrlKey?: boolean; shiftKey?: boolean; altKey?: boolean; metaKey?: boolean } = {}): void {
      window.dispatchEvent(new KeyboardEvent("keydown", { code, bubbles: true, cancelable: true, ...modifiers }));
    }

    const BOUND = "F8 is already bound in Hyprland. Pick another key or remove that bind. The keys that were set before still work.";
    const TAB = "Tab can't be used as a key. Use a letter, a digit, Space or F1 to F12, alone or with Ctrl, Shift, Alt or Win.";
    const DICTATE = { action: "dictate", mode: "hold", key: "Alt+KeyZ" };
    const WRITE = { action: "write", mode: "hold", key: "Alt+KeyX" };

    it("records a key into its row and sends the whole list with it", async () => {
      const stub = await open();
      goTo("listening");
      const row = rowOf("Key 1");
      const editor = row.querySelector<HTMLElement>('[role="group"]') as HTMLElement;
      expect(row.querySelector(".keys-bind")?.textContent).toBe("Alt+Z · Hold · Dictate");
      expect(editor.hidden).toBe(true);
      const edit = within(row, "Edit");
      edit.click();
      expect(editor.hidden).toBe(false);
      expect(edit.getAttribute("aria-expanded")).toBe("true");
      expect(document.activeElement).toBe(row.querySelector("select"));
      within(row, "Change…").click();
      expect(row.querySelector("kbd")?.textContent).toBe("Press the new key. Escape cancels.");
      press("KeyY", { ctrlKey: true, shiftKey: true });
      await settle();

      const recorded = "Ctrl+Shift+KeyY";
      expect(stub.backend.saveSettings.mock.calls.map(([patch]) => patch)).toEqual([
        { keys: [{ ...DICTATE, key: recorded }, WRITE] },
      ]);
      expect(row.querySelector(".keys-bind")?.textContent).toBe("Ctrl+Shift+Y · Hold · Dictate");
      expect(row.querySelector(".keybind-applied")?.textContent).toBe(APPLIED_TEXT);
      expect(row.querySelector<HTMLElement>(".keybind-applied")?.hidden).toBe(false);
      expect(row.querySelector(".keybind-note")?.textContent ?? "").toBe("");
    });

    it("records AltGr alone as its own key, and ignores the Ctrl Windows adds to it", async () => {
      const stub = await open();
      goTo("listening");
      const row = rowOf("Key 2");
      within(row, "Change…").click();
      press("ControlLeft", { ctrlKey: true });
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      press("AltRight", { ctrlKey: true, altKey: true });
      await settle();
      expect(stub.backend.saveSettings.mock.calls.map(([patch]) => patch)).toEqual([
        { keys: [DICTATE, { ...WRITE, key: "AltRight" }] },
      ]);
      expect(row.querySelector("kbd")?.textContent).toBe("AltGr");
    });

    it("keeps the key and shows why when the desktop refuses it", async () => {
      const stub = await open();
      goTo("listening");
      stub.backend.saveSettings.mockRejectedValue(BOUND);
      const row = rowOf("Key 1");
      within(row, "Change…").click();
      press("F8");
      await settle();

      expect(row.querySelector("kbd")?.textContent).toBe("Alt+Z");
      expect(row.querySelector(".keybind-note")?.textContent).toBe(BOUND);
      expect(row.querySelector(".keybind-applied")?.textContent).toBe("");
    });

    it("keeps the key and shows why when the key has no name it can use", async () => {
      const stub = await open();
      goTo("listening");
      stub.backend.saveSettings.mockRejectedValue(
        'The key "Tab" is not a key name such as Alt+KeyZ: modifiers Ctrl, Shift, Alt or Win, then a key such as KeyZ, Digit1, F9 or Space, joined by +.',
      );
      const row = rowOf("Key 2");
      within(row, "Change…").click();
      press("Tab");
      await settle();

      expect(stub.backend.saveSettings.mock.calls.map(([patch]) => patch)).toEqual([
        { keys: [DICTATE, { ...WRITE, key: "Tab" }] },
      ]);
      expect(row.querySelector("kbd")?.textContent).toBe("Alt+X");
      expect(row.querySelector(".keybind-note")?.textContent).toBe(TAB);
    });

    it("cancels a recording with Escape or by leaving the button, changing nothing", async () => {
      const stub = await open();
      goTo("listening");
      const row = rowOf("Key 1");
      const edit = within(row, "Edit");
      edit.click();
      const change = within(row, "Change…");
      change.click();
      expect(change.getAttribute("aria-disabled")).toBe("true");
      press("Escape");
      await settle();
      expect(change.hasAttribute("aria-disabled")).toBe(false);
      expect(document.activeElement).toBe(change);
      expect(row.querySelector(".keys-bind")?.textContent).toBe("Alt+Z · Hold · Dictate");

      change.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
      expect(row.querySelector<HTMLElement>('[role="group"]')?.hidden).toBe(true);
      expect(edit.getAttribute("aria-expanded")).toBe("false");
      expect(document.activeElement).toBe(edit);

      edit.click();
      change.click();
      const search = root.querySelector<HTMLInputElement>('input[aria-label="Search settings"]') as HTMLInputElement;
      search.focus();
      await settle();
      expect(stub.backend.saveSettings).not.toHaveBeenCalled();
      expect(row.querySelector("kbd")?.textContent).toBe("Alt+Z");
      expect(change.hasAttribute("aria-disabled")).toBe(false);
    });

    it("adds a row with the key recorded and the action and mode it starts with", async () => {
      const stub = await open();
      goTo("listening");
      const add = button("+ Add keybind");
      const recording = "Press the new key. Escape cancels.";
      add.click();
      expect(add.closest(".row")?.textContent).toContain(recording);
      expect(add.closest(".row")?.querySelector<HTMLElement>(".keybind-applied")?.hidden).toBe(false);
      press("Escape");
      expect(add.closest(".row")?.textContent).not.toContain(recording);
      add.click();
      press("F8");
      await settle();

      expect(stub.backend.saveSettings.mock.calls.map(([patch]) => patch)).toEqual([
        { keys: [DICTATE, WRITE, { action: "dictate", mode: "hold", key: "F8" }] },
      ]);
      expect(rowOf("Key 3").querySelector("kbd")?.textContent).toBe("F8");
      expect(add.closest(".row")?.textContent).not.toContain(recording);
    });

    it("changes a row's action and mode", async () => {
      const stub = await open();
      goTo("listening");
      const row = rowOf("Key 1");
      const [action, mode] = Array.from(row.querySelectorAll("select"));
      const missingEnd = "The Dictate keys can start a capture but none can end it.";
      stub.backend.saveSettings.mockRejectedValueOnce(new Error(missingEnd));
      choose(mode as HTMLSelectElement, "start");
      await settle();
      expect(mode?.value).toBe("hold");
      expect(row.textContent).toContain(missingEnd);
      choose(action as HTMLSelectElement, "write");
      await settle();
      choose(rowOf("Key 1").querySelectorAll("select")[1] as HTMLSelectElement, "toggle");
      await settle();

      expect(stub.backend.saveSettings.mock.calls.map(([patch]) => patch)).toEqual([
        { keys: [{ ...DICTATE, mode: "start" }, WRITE] },
        { keys: [{ ...DICTATE, action: "write" }, WRITE] },
        { keys: [{ ...DICTATE, action: "write", mode: "toggle" }, WRITE] },
      ]);
      expect(rowOf("Key 1").textContent).toContain("Press to speak, again to write and paste.");
      expect(rowOf("Key 1").querySelector(".keys-bind")?.textContent).toBe("Alt+Z · Toggle · Write");
      expect(Array.from(row.querySelectorAll('[role="alert"]:not([hidden])'), (alert) => alert.textContent)).not.toContain(missingEnd);
      expect(mode?.value).toBe("toggle");

      choose(control("Key 1", "select"), "audio");
      await settle();
      expect(stub.backend.saveSettings).toHaveBeenLastCalledWith({
        keys: [{ action: "audio", mode: "hold", key: "Alt+KeyZ" }, WRITE],
      });
      expect(row.querySelector(".keys-bind")?.textContent).toBe("Alt+Z · Record audio");
      expect(mode?.value).toBe("hold");
      expect(mode?.disabled).toBe(true);
      expect(row.textContent).toContain("Let go to paste the WAV.");
      expect(Array.from(row.querySelectorAll("option"), (option) => option.textContent)).toEqual(["Dictate", "Write", "Record audio", "Paste last dictation", "Hold", "Toggle", "Start", "Stop"]);
      expect(Array.from(row.querySelectorAll("button"), (node) => node.textContent)).toEqual(["Edit", "Change…", "Remove"]);
      choose(control("Key 1", "select"), "dictate");
      await settle();
      expect(mode?.disabled).toBe(false);
      expect(row.textContent).not.toContain("WAV");

      choose(control("Key 1", "select"), "paste_last");
      await settle();
      expect(stub.backend.saveSettings).toHaveBeenLastCalledWith({
        keys: [{ action: "paste_last", mode: "start", key: "Alt+KeyZ" }, WRITE],
      });
      expect(row.querySelector(".keys-bind")?.textContent).toBe("Alt+Z · Paste last dictation");
      expect(mode?.value).toBe("start");
      expect(mode?.disabled).toBe(true);
      expect(row.textContent).toContain("Tap to paste the last one. Hold to pick.");
      choose(control("Key 1", "select"), "write");
      await settle();
      expect(stub.backend.saveSettings).toHaveBeenLastCalledWith({
        keys: [{ action: "write", mode: "hold", key: "Alt+KeyZ" }, WRITE],
      });
      expect(mode?.disabled).toBe(false);
    });

    it("pastes recordings into every app unless switched off, and keeps listed apps to a copy", async () => {
      const stub = await open();
      stub.backend.getCurrentApp.mockResolvedValue({ app: "firefox", title: "Gmail" });
      goTo("listening");
      const paste = control("Paste recordings", "input");
      expect(paste.checked).toBe(true);
      expect(rowOf("Paste recordings").textContent).toContain("before you press Send");
      expect(root.textContent.split("upload a pasted file").length).toBe(2);
      flip(paste);
      await settle();
      within(rowOf("Don't paste in"), "Add by name").click();
      typeIn(rowOf("Don't paste in").querySelector("input") as HTMLInputElement, " Slack.exe ");
      within(rowOf("Don't paste in"), "Add").click();
      await settle();
      within(rowOf("Don't paste in"), "Add the app you're in now").click();
      await settle();
      within(rowOf("Don't paste in"), "Add the app you're in now").click();
      await settle();
      expect(rowOf("Don't paste in").textContent).toContain("firefox is already on the list.");
      rowOf("Don't paste in").querySelector<HTMLButtonElement>('button[aria-label="Remove “Slack.exe”"]')?.click();
      await settle();

      expect(stub.backend.saveSettings.mock.calls.map(([patch]) => patch)).toEqual([
        { audio: { paste: false } },
        { audio: { skip: ["Slack.exe"] } },
        { audio: { skip: ["Slack.exe", "firefox"] } },
        { audio: { skip: ["firefox"] } },
      ]);
      expect(sent(stub).audio).toEqual({ paste: false, skip: ["firefox"] });
      expect(rowOf("Don't paste in").querySelector(".phrase")?.textContent).toBe("firefox");
    });

    it("removes a row and sends the rows that are left", async () => {
      const stub = await open();
      goTo("listening");
      within(rowOf("Key 1"), "Remove").click();
      await settle();

      expect(stub.backend.saveSettings.mock.calls.map(([patch]) => patch)).toEqual([{ keys: [WRITE] }]);
      expect(() => rowOf("Key 2")).toThrow("no row Key 2");
      expect(rowOf("Key 1").querySelector("kbd")?.textContent).toBe("Alt+X");
      expect(document.activeElement).toBe(within(rowOf("Key 1"), "Edit"));
    });

    it("restores the desktop's default rows", async () => {
      const stub = await open({ ...SETTINGS, keys: [{ action: "dictate", mode: "toggle", key: "F7" }] });
      goTo("listening");
      button("Restore defaults").click();
      await settle();

      expect(stub.backend.saveSettings.mock.calls.map(([patch]) => patch)).toEqual([{ keys: [DICTATE, { action: "audio", mode: "hold", key: "Alt+KeyX" }] }]);
      expect(rowOf("Key 1").querySelector("kbd")?.textContent).toBe("Alt+Z");
      expect(rowOf("Key 2").querySelector(".keys-bind")?.textContent).toBe("Alt+X · Record audio");
    });
  });

  it("shows the line for hyprland.conf instead of a switch and copies it", async () => {
    const stub = stubBackend();
    const line = "exec-once = /home/me/Thalvi.AppImage --login";
    stub.backend.getStartAtLogin.mockResolvedValue({ kind: "unavailable", reason: "Hyprland does not start login entries.", line });
    mountSettings(root, stub.backend);
    await settle();
    const login = rowOf("Start Thalvi when I log in");
    expect(login.querySelector("input")).toBeNull();
    expect(login.querySelector("code")?.textContent).toBe(line);
    expect(login.textContent).toContain("Hyprland does not start login entries.");

    within(login, "Copy").click();
    await settle();
    expect(stub.backend.copyLoginLine).toHaveBeenCalledTimes(1);
    expect(within(login, "Copied")).toBeDefined();

    stub.backend.copyLoginLine.mockRejectedValue("wl-copy is not installed.");
    within(login, "Copied").click();
    await settle();
    expect(login.querySelector(".note:not(.ok)")?.textContent).toBe("wl-copy is not installed.");
  });

  it("adds and removes the app menu entry at once, and shows the real state after a failure", async () => {
    const stub = await open();
    const toggle = control("Show Thalvi in the app menu", "input");
    expect(toggle.checked).toBe(false);
    flip(toggle);
    await settle();
    expect(stub.backend.setMenuEntry).toHaveBeenLastCalledWith(true);
    expect(toggle.checked).toBe(true);
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();

    stub.backend.getMenuEntry.mockResolvedValue({ kind: "available", on: true, problem: null });
    stub.backend.setMenuEntry.mockRejectedValue("Thalvi could not remove Thalvi from the app menu: read-only folder");
    flip(toggle);
    await settle();
    expect(toggle.checked).toBe(true);
    expect(rowOf("Show Thalvi in the app menu").querySelector(".note")?.textContent).toBe(
      "Thalvi could not remove Thalvi from the app menu: read-only folder",
    );
  });

  it("says who adds the app menu entry instead of offering a switch where Thalvi cannot", async () => {
    const stub = stubBackend();
    stub.backend.getMenuEntry.mockResolvedValue({
      kind: "unavailable",
      reason: "Added by the installer; uninstalling removes it.",
      line: null,
    });
    mountSettings(root, stub.backend);
    await settle();
    const menu = rowOf("Show Thalvi in the app menu");
    expect(menu.querySelector("input")).toBeNull();
    expect(menu.querySelector("button")).toBeNull();
    expect(menu.textContent).toContain("Added by the installer; uninstalling removes it.");
  });

  it("changes the device while listening and pauses and resumes from the Listening page only", async () => {
    const stub = await open();
    const pageOf = (label: string): string | null => rowOf(label).closest("section")?.getAttribute("data-page") ?? null;
    expect(pageOf("Listening")).toBe("listening");
    expect(root.querySelectorAll('.row[data-label="listening"]')).toHaveLength(1);
    expect(root.querySelectorAll('section[data-page="app"] .row[data-label="listening"]')).toHaveLength(0);

    goTo("listening");
    const toggle = control("Listening", "input");
    const picker = control("Microphone", "select");
    expect(picker.disabled).toBe(false);
    choose(picker, "USB Microphone");
    await settle();
    expect(sent(stub).microphone).toBe("USB Microphone");
    expect(rowOf("Microphone").querySelector(".applied")?.textContent).toBe(APPLIED_TEXT);
    expect(stub.backend.setListening).not.toHaveBeenCalled();

    flip(toggle);
    expect(stub.backend.setListening).toHaveBeenLastCalledWith(false);
    stub.emit({ state: "paused" });
    flip(toggle);
    expect(stub.backend.setListening).toHaveBeenLastCalledWith(true);
  });

  it("follows the status for the listening switch", async () => {
    const stub = await open();
    stub.emit({ state: "paused" });
    expect(control("Listening", "input").checked).toBe(false);
  });

  it("moves the microphone meter with the level", async () => {
    const stub = await open();
    const meter = root.querySelector(".meter") as HTMLElement;
    expect(meter.getAttribute("aria-valuenow")).toBe("0");
    stub.level(0.5);
    expect((meter.querySelector("b") as HTMLElement).style.transform).toBe("scaleX(0.500)");
    expect(meter.getAttribute("aria-valuenow")).toBe("0.500");
  });

  it("lists the microphones and keeps a saved device that is gone", async () => {
    await open({ ...SETTINGS, microphone: "Old Mic" });
    const options = Array.from(control("Microphone", "select").options).map((option) => option.textContent);
    expect(options).toEqual(["System default", "USB Microphone", "Built-in", "Old Mic (not found)"]);
  });

  it("says which microphone is open instead when the chosen one could not be opened", async () => {
    const stub = await open();
    goTo("listening");
    const refusal = (): string => rowOf("Microphone").closest(".grp")?.querySelector('[role="alert"]:not([hidden])')?.textContent ?? "";
    choose(control("Microphone", "select"), "USB Microphone");
    await settle();
    stub.audio({ selected: "USB Microphone", active: "Built-in", paused: false, problem: "USB Microphone is not connected." });
    expect(refusal()).toBe("USB Microphone is not connected. Built-in is open instead.");
    expect(rowOf("Active microphone").querySelector("output")?.textContent).toBe("Built-in");
    stub.audio({ selected: "USB Microphone", active: "USB Microphone", paused: false, problem: null });
    expect(refusal()).toBe("");
  });

  it.each<[string, string | null, string | null, boolean, string, string]>([
    ["the system default is chosen", null, "Default Audio Device", false, "System default (Default Audio Device)", "open"],
    ["a named device is chosen", "USB Microphone", "USB Microphone", false, "USB Microphone", "open"],
    ["listening is paused", null, null, true, "None — no microphone is open", "paused"],
    ["no device opens while listening", "USB Microphone", null, false, "None — no microphone is open", "missing"],
  ])("names the open microphone and its state when %s", async (_case, selected, active, paused, shown, state) => {
    const stub = await open({ ...SETTINGS, microphone: selected });
    goTo("listening");
    stub.audio({ selected, active, paused, problem: null });
    const output = rowOf("Active microphone").querySelector("output");
    expect(output?.textContent).toBe(shown);
    expect(output?.dataset["state"]).toBe(state);
  });

  it.each(["the settings are read", "a save is pending"] as const)("keeps an audio change that arrives during a reload while %s", async (when) => {
    const stub = await open();
    goTo("listening");
    const listing = deferred();
    const held = deferred();
    stub.backend.listMicrophones.mockImplementationOnce(() => listing.promise.then(() => ["USB Microphone", "Built-in"]));
    if (when === "a save is pending") stub.backend.saveSettings.mockImplementationOnce(() => held.promise);
    else stub.backend.getSettings.mockImplementationOnce(() => held.promise.then(() => structuredClone(SETTINGS)));

    stub.changedElsewhere();
    await settle();
    if (when === "a save is pending") choose(control("Microphone", "select"), "USB Microphone");
    listing.resolve();
    await settle();
    stub.audio({ selected: null, active: null, paused: true, problem: null });
    held.resolve();
    await settle();

    expect(control("Listening", "input").checked).toBe(false);
    expect(rowOf("Active microphone").querySelector("output")?.textContent).toBe("None — no microphone is open");
  });

  it("lays the microphone picker out like the wake model row", async () => {
    await open();
    goTo("listening");
    const microphone = rowOf("Microphone");
    const wake = rowOf("Wake model (dictation)");
    expect(microphone.classList.contains("wide")).toBe(wake.classList.contains("wide"));
    expect(microphone.querySelector(".stack.wide .trow.pick select")).not.toBeNull();
    expect(microphone.querySelector(".what small")?.textContent).toBe(
      "Opens now, or after the capture that is running.",
    );
  });

  it("shows the active microphone separately from the chosen one and stays paused after choosing while paused", async () => {
    const stub = await open();
    goTo("listening");
    expect(rowOf("Active microphone").querySelector("output")?.textContent).toBe("System default (Built-in)");
    stub.emit({ state: "paused" });
    expect(rowOf("Active microphone").querySelector("output")?.textContent).toBe("None — no microphone is open");
    choose(control("Microphone", "select"), "USB Microphone");
    await settle();
    await settle();
    expect(sent(stub).microphone).toBe("USB Microphone");
    expect(control("Microphone", "select").value).toBe("USB Microphone");
    expect(rowOf("Active microphone").querySelector("output")?.textContent).toBe("None — no microphone is open");
    expect(control("Listening", "input").checked).toBe(false);
  });

  it("shows a failed apply plainly", async () => {
    const stub = await open();
    stub.emit({ state: "failed", notice: "The saved microphone could not be opened.", headline: "Failed — Settings", causes: [], kind: "other", offer: null });
    const err = root.querySelector<HTMLElement>(".err");
    expect(err?.textContent).toBe("The saved microphone could not be opened.");
    expect(err?.getAttribute("role")).toBe("alert");
    expect(err?.tabIndex).toBe(0);
    expect(err?.getAttribute("aria-label")).toBe("Error message");
  });

  it.each<[string, (stub: Awaited<ReturnType<typeof open>>) => Promise<void>, string, string[], (stub: Awaited<ReturnType<typeof open>>) => Promise<void>, number]>([
    [
      "a runtime failure",
      (stub) => {
        stub.emit({ state: "failed", notice: "The speech server is not reachable.", headline: "Failed — Settings", causes: ["connection refused (os error 111)"], kind: "other", offer: null });
        return Promise.resolve();
      },
      "The speech server is not reachable.",
      ["connection refused (os error 111)"],
      (stub) => {
        stub.emit({ state: "starting", target: null });
        return Promise.resolve();
      },
      1,
    ],
  ])("keeps %s until dismissed or fixed, and copies its report", async (_name, raise, text, causes, fix, dismissals) => {
    vi.useFakeTimers();
    const stub = await open();
    const shown = (): string => root.querySelector(".err")?.textContent ?? "";

    await raise(stub);
    vi.advanceTimersByTime(60_000);
    expect(shown()).toBe(text);

    button("Copy").click();
    await settle();
    expect(stub.backend.copyReport).toHaveBeenCalledWith(text, causes);
    expect(button("Copied").hidden).toBe(false);

    button("×").click();
    await settle();
    expect(shown()).toBe("");
    expect(button("Copy").hidden).toBe(true);
    expect(stub.backend.dismissError).toHaveBeenCalledTimes(dismissals);

    await raise(stub);
    expect(shown()).toBe(text);
    await fix(stub);
    expect(shown()).toBe("");
  });

  it("says plainly when the report could not be copied and shows Copied only on success", async () => {
    const stub = await open();
    stub.backend.copyReport.mockRejectedValueOnce("No clipboard tool is installed.");
    stub.emit({ state: "failed", notice: "The speech server is not reachable.", headline: "Failed — Settings", causes: [], kind: "other", offer: null });
    button("Copy").click();
    await settle();
    expect(root.querySelector(".msg")?.textContent).toBe("Could not copy: No clipboard tool is installed.");
    expect(button("Copy").hidden).toBe(false);
    button("Copy").click();
    await settle();
    expect(button("Copied").hidden).toBe(false);
    expect(root.querySelector(".msg")?.textContent).toBe("");
  });

  it.each([
    {
      name: "moves focus to the active page when recovery clears the bar while Copied is focused",
      query: "",
      trigger: async (stub: Awaited<ReturnType<typeof open>>) => {
        const copy = button("Copy");
        copy.focus();
        copy.click();
        await settle();
        expect(button("Copied")).toBe(copy);
        expect(document.activeElement).toBe(copy);
        stub.emit({ state: "listening" });
      },
      expected: () => root.querySelector<HTMLElement>('section[data-page="recognition"]'),
    },
    {
      name: "moves focus to the active page when Dismiss error hides the bar",
      query: "",
      trigger: () => {
        const dismiss = button("×");
        dismiss.focus();
        dismiss.click();
        return Promise.resolve();
      },
      expected: () => root.querySelector<HTMLElement>('section[data-page="recognition"]'),
    },
    {
      name: "moves focus to search when recovery clears the bar while no page matches the search",
      query: "no-such-setting-xyz",
      trigger: (stub: Awaited<ReturnType<typeof open>>) => {
        button("Copy").focus();
        stub.emit({ state: "listening" });
        return Promise.resolve();
      },
      expected: () => root.querySelector<HTMLElement>('input[type="search"]'),
    },
    {
      name: "leaves focus alone when recovery clears the bar while another control is focused",
      query: "",
      trigger: (stub: Awaited<ReturnType<typeof open>>) => {
        const nav = root.querySelector<HTMLElement>('nav [data-page="app"]');
        nav?.focus();
        stub.emit({ state: "listening" });
        return Promise.resolve();
      },
      expected: () => root.querySelector<HTMLElement>('nav [data-page="app"]'),
    },
  ])("$name", async ({ query, trigger, expected }) => {
    const stub = await open();
    stub.emit({ state: "failed", notice: "The speech server is not reachable.", headline: "Failed — Settings", causes: [], kind: "other", offer: null });
    if (query !== "") {
      const search = root.querySelector<HTMLInputElement>('input[type="search"]');
      expect(search).not.toBeNull();
      type(search as HTMLInputElement, query);
    }
    await trigger(stub);
    await settle();
    expect(root.querySelector<HTMLElement>("footer.bar")?.hidden).toBe(true);
    expect(document.activeElement).toBe(expected());
  });

  it("resets the microphone meter when listening pauses", async () => {
    const stub = await open();
    goTo("listening");
    const meter = root.querySelector(".meter") as HTMLElement;
    stub.level(0.5);
    expect((meter.querySelector("b") as HTMLElement).style.transform).toBe("scaleX(0.500)");
    expect(meter.getAttribute("aria-valuenow")).toBe("0.500");
    stub.emit({ state: "paused" });
    expect((meter.querySelector("b") as HTMLElement).style.transform).toBe("scaleX(0.000)");
    expect(meter.getAttribute("aria-valuenow")).toBe("0.000");
    stub.level(0.6);
    expect((meter.querySelector("b") as HTMLElement).style.transform).toBe("scaleX(0.000)");
    expect(meter.getAttribute("aria-valuenow")).toBe("0.000");
  });

  it.each([false, true])("uses audio state for listening controls when a failure occurs (paused=%s)", async (paused) => {
    const stub = await open();
    stub.audio({ selected: null, active: paused ? null : "Built-in", paused, problem: null });
    stub.emit({ state: "failed", notice: "The last operation failed.", headline: "Failed — Settings", causes: [], kind: "other", offer: null });
    expect(control("Listening", "input").checked).toBe(!paused);
  });

  it("retains a runtime problem through an applied change and clears it on recovery", async () => {
    const stub = await open();
    stub.emit({ state: "failed", notice: "The chosen microphone is unavailable.", headline: "Failed — Settings", causes: [], kind: "other", offer: null });
    goTo("commands");
    type(control("Quiet before paste", "input"), "1.5");
    await settle();
    expect(root.querySelector(".err")?.textContent).toBe("The chosen microphone is unavailable.");
    stub.emit({ state: "listening" });
    expect(root.querySelector(".err")?.textContent).toBe("");
  });

  it("opens the recordings folder", async () => {
    const stub = await open();
    button("Open folder").click();
    expect(stub.backend.openRecordings).toHaveBeenCalledOnce();
  });

  it.each([
    ["Metrics recording", "metrics", false],
    ["Text recording", "text", true],
    ["Audio recording", "audio", true],
  ] as const)("shows %s as a switch and sends it with Save", async (label, kind, turnedOn) => {
    const stub = await open();
    const switches = ["Metrics recording", "Text recording", "Audio recording"].map(
      (name) => control(name, "input").checked,
    );
    expect(switches).toEqual([true, false, false]);
    expect(rowOf(label).textContent).not.toContain("THALVI_RECORD");

    flip(control(label, "input"));
    await settle();
    const expected = structuredClone(SETTINGS);
    expected.recordings[kind] = turnedOn;
    expect(sent(stub)).toEqual(expected);
  });

  it("shows the version", async () => {
    await open();
    expect(rowOf("Version").querySelector("output")?.textContent).toBe("1.2.3");
  });

  it("shows no test-build mark on a normal build", async () => {
    await open();
    expect(rowOf("Version").querySelector<HTMLElement>("span.badge")?.hidden).toBe(true);
    expect(rowOf("Version").querySelector("a")).toBeNull();
  });

  it("marks a test build of a pull request beside the version, with the PR linked", async () => {
    const stub = stubBackend();
    stub.backend.appVersion.mockResolvedValue("0.1.5-pr.1020.12");
    stub.backend.buildInfo.mockResolvedValue({
      kind: "test",
      test: {
        pr: 1020,
        commit: "a4c7246",
        badge: "Test build · PR #1020 · a4c7246",
        prUrl: "https://github.com/NotPellew/Thalvi/pull/1020",
      },
    });
    mountSettings(root, stub.backend);
    await settle();
    const version = rowOf("Version");
    expect(version.querySelector("output")?.textContent).toBe("0.1.5-pr.1020.12");
    const link = version.querySelector("a");
    expect(link?.textContent).toBe("PR #1020");
    expect(link?.getAttribute("href")).toBe("https://github.com/NotPellew/Thalvi/pull/1020");
    expect(version.querySelector("span.badge")?.textContent).toBe("Test build · PR #1020 · a4c7246");
    stub.backend.openBuildPullRequest.mockRejectedValueOnce("No browser could be opened.");
    link?.click();
    await settle();
    expect(stub.backend.openBuildPullRequest).toHaveBeenCalledOnce();
    expect(version.querySelector(".note")?.textContent).toBe("No browser could be opened.");
  });
});

describe("updates", () => {
  const state = (phase: UpdateState["phase"], notes: string | null = null, notice: string | null = null): UpdateState => ({ phase, notes, notice });
  const group = () => rowOf("Check for updates").closest(".grp");
  const status = () => rowOf("Check for updates").querySelector(".state output:not([hidden])")
    ?? group()?.querySelector(".grp-body > .banner:not([hidden])");
  const inRow = (name: string) => within(rowOf("Check for updates"), name);
  const free = [false, null];
  const busy = [false, "true"];
  const off = [true, null];

  async function openOn(version: string, channel: Settings["update_channel"] = "stable") {
    const stub = stubBackend({ ...structuredClone(SETTINGS), update_channel: channel });
    stub.backend.appVersion.mockResolvedValue(version);
    mountSettings(root, stub.backend);
    await settle();
    return stub;
  }

  it("offers Stable first", async () => {
    await open();
    const channel = control("Update channel", "select");
    expect(Array.from(channel.options).map((option) => [option.value, option.textContent])).toEqual([
      ["stable", "Stable"],
      ["development", "Development"],
    ]);
    expect(channel.value).toBe("stable");
  });

  it.each([
    [state({ state: "idle" }), "Thalvi has not checked for updates yet. It checks by itself shortly after it starts.", "Check for updates", free, null],
    [state({ state: "checking" }), "Checking for updates…", "Check for updates", busy, null],
    [state({ state: "upToDate" }), "Thalvi 1.2.3 is up to date.", "Check for updates", free, null],
    [state({ state: "downloading", version: "1.3.0", percent: 40 }, "https://example.com/1.3.0"), "Downloading 1.3.0 — 40%…", "Check for updates", busy, null],
    [state({ state: "downloading", version: "1.3.0", percent: null }), "Downloading 1.3.0…", "Check for updates", busy, null],
    [state({ state: "ready", version: "1.3.0" }, "https://example.com/1.3.0"), "1.3.0 is downloaded. Thalvi installs it and restarts when it is idle: not during a dictation.", "Check for updates", free, null],
    [state({ state: "installing", version: "1.3.0" }), "Installing 1.3.0. Thalvi restarts in a moment.", "Check for updates", busy, null],
    [state({ state: "failed", message: "Thalvi could not reach the update server." }), "Thalvi could not reach the update server.", "Retry", free, "error"],
    [state({ state: "unsupported", message: "Run Thalvi as the AppImage to update it." }), "Run Thalvi as the AppImage to update it.", "Check for updates", off, "warning"],
  ])("shows the update's state in plain words: %j", async (next, text, label, availability, tone) => {
    const stub = await open();
    stub.update(next);
    expect(status()?.textContent).toBe(text);
    expect(status()?.getAttribute("data-tone")).toBe(tone);
    expect([inRow(label).disabled, inRow(label).getAttribute("aria-disabled")]).toEqual(availability);
  });

  it.each([
    state({ state: "checking" }),
    state({ state: "downloading", version: "1.3.0", percent: 40 }),
    state({ state: "installing", version: "1.3.0" }),
  ])("keeps focus on the busy button, ignores its presses, and retries from it after a failure: %j", async (working) => {
    const stub = await open();
    goTo("app");
    const check = inRow("Check for updates");
    check.focus();
    expect(document.activeElement).toBe(check);
    check.click();
    stub.update(working);
    expect(document.activeElement).toBe(check);
    expect(check.getAttribute("aria-disabled")).toBe("true");
    check.click();
    expect(stub.backend.checkForUpdates).toHaveBeenCalledTimes(1);

    stub.update(state({ state: "failed", message: "Thalvi could not reach the update server." }));
    expect(document.activeElement).toBe(inRow("Retry"));
    expect(check.hasAttribute("aria-disabled")).toBe(false);
    inRow("Retry").click();
    expect(stub.backend.checkForUpdates).toHaveBeenCalledTimes(2);
  });

  it("tells a failed check apart from being up to date", async () => {
    const stub = await open();
    stub.update(state({ state: "upToDate" }));
    const upToDate = [status()?.textContent, status()?.className];
    stub.update(state({ state: "failed", message: "Thalvi could not reach the update server." }));
    expect([status()?.textContent, status()?.className]).not.toEqual(upToDate);
    expect(inRow("Retry")).toBeDefined();
  });

  it("shows the state it was opened in, then follows it", async () => {
    const stub = stubBackend();
    stub.update(state({ state: "ready", version: "1.3.0" }));
    mountSettings(root, stub.backend);
    await settle();
    expect(status()?.textContent).toContain("1.3.0 is downloaded");
    stub.update(state({ state: "upToDate" }));
    expect(status()?.textContent).toBe("Thalvi 1.2.3 is up to date.");
  });

  it("checks on a click, and says why it could not ask", async () => {
    const stub = await open();
    inRow("Check for updates").click();
    expect(stub.backend.checkForUpdates).toHaveBeenCalledTimes(1);

    stub.backend.checkForUpdates.mockRejectedValueOnce(new Error("Thalvi is shutting down."));
    inRow("Check for updates").click();
    await settle();
    expect(group()?.querySelector('[role="alert"]:not([hidden])')?.textContent).toBe("Thalvi is shutting down.");
  });

  it("offers the release notes only when the update has some, and says why they would not open", async () => {
    const stub = await open();
    expect(inRow("Release notes").hidden).toBe(true);
    stub.update(state({ state: "ready", version: "1.3.0" }, "https://example.com/1.3.0"));
    expect(inRow("Release notes").hidden).toBe(false);

    inRow("Release notes").click();
    expect(stub.backend.openReleaseNotes).toHaveBeenCalledTimes(1);
    stub.backend.openReleaseNotes.mockRejectedValueOnce(new Error("No browser could be started."));
    inRow("Release notes").click();
    await settle();
    expect(group()?.querySelector('[role="alert"]:not([hidden])')?.textContent).toBe("No browser could be started.");

    stub.update(state({ state: "upToDate" }));
    expect(inRow("Release notes").hidden).toBe(true);
  });

  it("says once what the last update did, without hiding the state", async () => {
    const stub = await open();
    stub.update(state({ state: "idle" }, null, "Updated to 1.2.3."));
    const notes = Array.from(rowOf("Check for updates").querySelectorAll("p")).map((paragraph) => [paragraph.textContent, paragraph.hidden]);
    expect(notes).toContainEqual(["Updated to 1.2.3.", false]);
    expect(status()?.textContent).toContain("has not checked");
  });

  it.each([
    ["0.2.0-dev.3", "stable", true],
    ["0.2.0-dev.3", "development", false],
    ["0.2.0-dev.3+abc", "stable", true],
    ["1.2.3", "stable", false],
    ["1.2.3+build-5", "stable", false],
  ] as const)("on %s with %s chosen, the note that Thalvi stays on its build is shown: %s", async (version, channel, shown) => {
    await openOn(version, channel);
    const note = Array.from(rowOf("Update channel").querySelectorAll("p")).find((paragraph) => paragraph.textContent.includes("stays on this build"));
    expect(note !== undefined && !note.hidden).toBe(shown);
    if (shown) expect(note?.textContent).toBe(`You are on the development build ${version}. On Stable, Thalvi stays on this build until a newer stable release is published.`);
  });

  it("shows the note as soon as Stable is applied on a development build", async () => {
    await openOn("0.2.0-dev.3", "development");
    const note = () => Array.from(rowOf("Update channel").querySelectorAll("p")).find((paragraph) => !paragraph.hidden);
    expect(note()).toBeUndefined();
    choose(control("Update channel", "select"), "stable");
    await settle();
    expect(note()?.textContent).toContain("stays on this build");
  });

  it("on a test build, says it never updates itself and how to return, and hides the development-build note", async () => {
    const stub = stubBackend({ ...structuredClone(SETTINGS), update_channel: "stable" });
    stub.backend.appVersion.mockResolvedValue("0.1.5-pr.1020.12");
    stub.backend.buildInfo.mockResolvedValue({
      kind: "test",
      test: {
        pr: 1020,
        commit: "a4c7246",
        badge: "Test build · PR #1020 · a4c7246",
        prUrl: "https://github.com/NotPellew/Thalvi/pull/1020",
      },
    });
    stub.backend.getStartAtLogin.mockResolvedValue({ kind: "unavailable", reason: "This build cannot change startup.", line: null });
    stub.backend.getMenuEntry.mockResolvedValue({ kind: "unavailable", reason: "This build cannot change the app menu.", line: null });
    mountSettings(root, stub.backend);
    await settle();
    const login = rowOf("Start Thalvi when I log in");
    const menu = rowOf("Show Thalvi in the app menu");
    expect(login.closest(".grp")?.querySelector('[role="status"]:not([hidden])')?.textContent).toBe("Use your usual build to change login and app menu settings.");
    expect(login.querySelector(".ctl")?.hasAttribute("hidden")).toBe(true);
    expect(menu.querySelector(".ctl")?.hasAttribute("hidden")).toBe(true);
    const testNote = group()?.querySelector(".grp-body > [role=status]:not([hidden])");
    expect(testNote?.textContent).toBe("Test build of PR #1020. It doesn't update itself. Run try-pr --back to return to your usual build.");
    expect(testNote?.querySelector("code")?.textContent).toBe("try-pr --back");
    expect(testNote?.parentElement?.firstElementChild).toBe(testNote);

    stub.update(state({ state: "unsupported", message: "Test build of PR #1020. It doesn't update itself." }));
    expect(group()?.querySelector('[role="alert"]:not([hidden])')).toBeNull();
    expect(group()?.textContent.match(/doesn't update itself/g)).toHaveLength(1);
    const check = inRow("Check for updates");
    expect(check.disabled).toBe(false);
    check.click();
    expect(stub.backend.checkForUpdates).toHaveBeenCalledOnce();

    const stays = Array.from(rowOf("Update channel").querySelectorAll("p")).find((paragraph) => paragraph.textContent.includes("stays on this build"));
    expect(stays === undefined || stays.hidden).toBe(true);
  });
});

describe("history", () => {
  const ENTRIES: HistoryEntry[] = [
    { id: 30, timestamp_ms: Date.UTC(2026, 10, 3, 9, 30), text: "Remind me to call.", target: "Slack", outcome: "accepted" },
    { id: 20, timestamp_ms: Date.UTC(2026, 10, 2, 18, 5), text: "The window was gone.", target: null, outcome: "failed" },
    { id: 10, timestamp_ms: Date.UTC(2026, 10, 1, 7, 0), text: "Never mind this one", target: "Firefox", outcome: "cancelled" },
  ];

  async function openHistory(...lists: (HistoryEntry[] | Error)[]) {
    const stub = stubBackend();
    for (const list of lists) {
      if (list instanceof Error) stub.backend.getHistory.mockRejectedValueOnce(list);
      else stub.backend.getHistory.mockResolvedValueOnce(structuredClone(list));
    }
    mountSettings(root, stub.backend);
    await settle();
    return stub;
  }

  const cards = (): HTMLElement[] => Array.from(root.querySelectorAll<HTMLElement>(".entry"));
  const shown = (card: HTMLElement) => ({
    time: card.querySelector("time")?.getAttribute("datetime"),
    target: card.querySelector(".target")?.textContent ?? null,
    outcome: card.querySelector(".outcome")?.textContent,
    text: card.querySelector("p")?.textContent,
  });

  it("lists the entries newest first with their time, target, outcome and text", async () => {
    await openHistory([{ id: 40, timestamp_ms: Date.UTC(2026, 10, 4), text: "play One on Spotify", target: null, route: "control", outcome: "cancelled" }, ...ENTRIES]);
    expect(cards().map(shown)).toEqual([
      { time: "2026-11-04T00:00:00.000Z", target: "Control", outcome: "Cancelled", text: "play One on Spotify" },
      { time: "2026-11-03T09:30:00.000Z", target: "Slack", outcome: "Delivered", text: "Remind me to call." },
      { time: "2026-11-02T18:05:00.000Z", target: null, outcome: "Failed", text: "The window was gone." },
      { time: "2026-11-01T07:00:00.000Z", target: "Firefox", outcome: "Cancelled", text: "Never mind this one" },
    ]);
    expect(cards().every((card) => (card.querySelector("time")?.textContent ?? "") !== "")).toBe(true);
  });

  it("shows a Cut short badge only on entries the speech server cut short", async () => {
    await openHistory([
      { ...ENTRIES[0] as HistoryEntry, length_stop: true },
      { ...ENTRIES[1] as HistoryEntry, length_stop: false },
      ENTRIES[2] as HistoryEntry,
    ]);
    const badges = cards().map((card) => card.querySelector(".cut-short")?.textContent ?? null);
    expect(badges).toEqual(["Cut short", null, null]);
  });

  it("shows the fix as an entry's text with one Heard line, and nothing extra without a fix", async () => {
    const heard = "send the cyber x2 build log to the team";
    const fixed = "Send the Cybrex2 build log to the team.";
    await openHistory([{ ...ENTRIES[0] as HistoryEntry, text: heard, corrected: fixed }, ENTRIES[1] as HistoryEntry]);
    const [kept, plain] = cards();
    expect(kept?.querySelector("p:not(.corrected)")?.textContent).toBe(fixed);
    expect(kept?.querySelectorAll(".corrected")).toHaveLength(1);
    expect(kept?.querySelector(".corrected")?.textContent).toBe(`Heard: ${heard}`);
    expect(kept?.textContent).not.toContain("Your fix:");
    expect(plain?.querySelector("p:not(.corrected)")?.textContent).toBe("The window was gone.");
    expect(plain?.querySelector(".corrected")).toBeNull();
    expect(plain?.textContent).not.toContain("Heard:");
    expect(plain?.textContent).not.toContain("Your fix:");
  });

  it("says so when nothing has been kept, and reads the list again when the page is opened or a fix arrives", async () => {
    const fixed = "Remind me to call Cybrex2.";
    const stub = await openHistory([], ENTRIES, [{ ...ENTRIES[0] as HistoryEntry, corrected: fixed }]);
    expect(root.querySelector(".entries")?.textContent).toBe("Nothing has been kept yet.");
    expect(stub.backend.getHistory).toHaveBeenCalledTimes(1);
    goTo("history");
    await settle();
    expect(cards()).toHaveLength(3);
    stub.learningChanged({ suggestions: [], limit: null });
    await settle();
    expect(cards().map((card) => shown(card).text)).toEqual([fixed]);
  });

  it("deletes one entry by id and shows the list without it", async () => {
    const stub = await openHistory(ENTRIES, [ENTRIES[0] as HistoryEntry, ENTRIES[2] as HistoryEntry]);
    confirmIn(cards()[1] as HTMLElement, "Delete", "Yes, delete");
    await settle();
    expect(stub.backend.deleteHistoryEntry).toHaveBeenCalledExactlyOnceWith(20);
    expect(cards().map((card) => shown(card).text)).toEqual(["Remind me to call.", "Never mind this one"]);
  });

  it.each([
    ["the first of three", ENTRIES, 0, null, 1],
    ["the middle of three", ENTRIES, 1, null, 2],
    ["the last of three", ENTRIES, 2, null, 1],
    ["the only entry", ENTRIES.slice(0, 1), 0, null, "Nothing has been kept yet."],
    ["an entry, refused", ENTRIES, 1, "The history could not be written.", 1],
  ] as const)("after deleting %s, focus is on its neighbour's Delete, else the empty note", async (_case, list, deleted, refusal, expected) => {
    const stub = await openHistory(list, list, list.filter((_, index) => index !== deleted));
    goTo("history");
    await settle();
    if (refusal) stub.backend.deleteHistoryEntry.mockRejectedValueOnce(refusal);
    const labels = cards().map((card) => within(card, "Delete").getAttribute("aria-label"));
    confirmIn(cards()[deleted] as HTMLElement, "Delete", "Yes, delete");
    await settle();
    const active = document.activeElement as HTMLElement;
    expect(active.getAttribute("aria-label") ?? active.textContent).toBe(typeof expected === "number" ? labels[expected] : expected);
  });

  it("keeps the list and says why when an entry cannot be deleted", async () => {
    const stub = await openHistory(ENTRIES);
    stub.backend.deleteHistoryEntry.mockRejectedValueOnce("The history could not be written.");
    confirmIn(cards()[0] as HTMLElement, "Delete", "Yes, delete");
    await settle();
    expect(cards()).toHaveLength(3);
    expect(rowOf("Recent dictations").querySelector(".note")?.textContent).toBe("The history could not be written.");
  });

  it("asks before clearing: keeping changes nothing, and confirming clears at once", async () => {
    const stub = await openHistory(ENTRIES, []);
    const group = (): HTMLElement => rowOf("Clear history");
    expect(group().querySelector(".trow")?.hasAttribute("hidden")).toBe(true);

    within(group(), "Clear history").click();
    expect(group().querySelector(".trow")?.hasAttribute("hidden")).toBe(false);
    expect(group().textContent).toContain("Delete every entry and its recording? This cannot be undone.");
    expect(within(group(), "Clear history").hidden).toBe(true);
    within(group(), "Keep history").click();
    await settle();
    expect(stub.backend.clearHistory).not.toHaveBeenCalled();
    expect(cards()).toHaveLength(3);
    expect(within(group(), "Clear history").hidden).toBe(false);

    within(group(), "Clear history").click();
    within(group(), "Yes, clear history").click();
    await settle();
    expect(stub.backend.clearHistory).toHaveBeenCalledOnce();
    expect(cards()).toHaveLength(0);
    expect(root.querySelector(".entries")?.textContent).toBe("Nothing has been kept yet.");
    expect(group().querySelector(".trow")?.hasAttribute("hidden")).toBe(true);
  });

  it("copies exactly one entry's text and says so on that row, or says why it could not", async () => {
    const heard = "send the cyber x2 build log to the team";
    const fixed = "Send the Cybrex2 build log to the team.";
    const stub = await openHistory([{ ...ENTRIES[0] as HistoryEntry, text: heard, corrected: fixed }, ...ENTRIES.slice(1)]);
    const rows = cards();
    within(rows[1] as HTMLElement, "Copy").click();
    await settle();
    expect(stub.backend.copyText).toHaveBeenCalledExactlyOnceWith("The window was gone.");
    expect(rows.map((card) => card.querySelector(".note")?.textContent ?? "")).toEqual(["", "Copied to the clipboard.", ""]);
    expect(within(rows[1] as HTMLElement, "Copy").getAttribute("aria-label")).toMatch(/^Copy the entry from /);

    stub.backend.copyText.mockRejectedValueOnce("The clipboard is locked.");
    within(rows[0] as HTMLElement, "Copy").click();
    await settle();
    expect(stub.backend.copyText).toHaveBeenLastCalledWith(fixed);
    expect(rows.map((card) => card.querySelector(".note")?.textContent ?? "")).toEqual(["The clipboard is locked.", "Copied to the clipboard.", ""]);
  });

  it("shows why the history cannot be read and lets the user start a new one", async () => {
    const damaged = "The history file /home/me/history.json is damaged (EOF). Clear the history to start a new one.";
    const stub = await openHistory(new Error(damaged), [ENTRIES[0] as HistoryEntry]);
    expect(rowOf("Recent dictations").querySelector(".note")?.textContent).toBe(damaged);
    expect(cards()).toHaveLength(0);
    expect(root.querySelector(".entries")?.textContent).toBe("");

    within(rowOf("Clear history"), "Clear history").click();
    within(rowOf("Clear history"), "Yes, clear history").click();
    await settle();
    expect(stub.backend.clearHistory).toHaveBeenCalledOnce();
    expect(rowOf("Recent dictations").querySelector(".note")?.hasAttribute("hidden")).toBe(true);
    expect(cards()).toHaveLength(1);
  });

  it("saves the switch and the limit with Save, and says that turning it off keeps what is there", async () => {
    const stub = await open();
    expect(control("Keep a history", "input").checked).toBe(true);
    expect(control("Entries to keep", "input").value).toBe("200");
    expect(rowOf("Keep a history").textContent).toContain("Keeps a saved log of text and delivery outcomes.");
    expect(rowOf("Text recording").textContent).toContain("One diagnostic transcript file per dictation.");

    flip(control("Keep a history", "input"));
    type(control("Entries to keep", "input"), "50");
    await settle();
    const expected = structuredClone(SETTINGS);
    expected.history = { enabled: false, limit: 50 };
    expect(sent(stub)).toEqual(expected);
    expect(stub.backend.clearHistory).not.toHaveBeenCalled();
  });
});

describe("last dictation", () => {
  const DRAFT: Draft = {
    id: 7,
    original: "Remind me to call the dentist tomorow.",
    text: "Remind me to call the dentist tomorow.",
    target: "foot",
    outcome: "failed",
    newerWaiting: false,
    corrected: null,
  };
  const FIX = "Remind me to call the dentist tomorrow morning.";

  async function openDraft(draft: Draft | null = DRAFT) {
    const stub = stubBackend();
    stub.backend.getDraft.mockImplementation(() => Promise.resolve(draft === null ? null : structuredClone(draft)));
    mountSettings(root, stub.backend);
    await settle();
    return stub;
  }

  const area = (): HTMLTextAreaElement => rowOf("Last dictation").querySelector("textarea") as HTMLTextAreaElement;
  const section = (): HTMLElement => rowOf("Last dictation");
  const buttons = (): string[] => Array.from(section().querySelectorAll("button")).filter(shownInSection).map((candidate) => candidate.textContent);
  const notes = (): string[] => Array.from(section().querySelectorAll<HTMLElement>(".note")).filter(shownInSection).map((node) => node.textContent);

  function shownInSection(node: HTMLElement): boolean {
    for (let at: HTMLElement | null = node; at !== null && at !== section().parentElement; at = at.parentElement) if (at.hidden) return false;
    return true;
  }

  function edit(value: string): void {
    area().value = value;
    area().dispatchEvent(new Event("input", { bubbles: true }));
  }

  it("says there is nothing to recover when there is no draft", async () => {
    await openDraft(null);
    expect(notes()).toEqual(["Nothing to recover yet. The last dictation appears here, also when it failed or you cancelled it."]);
    expect(section().querySelector<HTMLElement>(".stack > .stack")?.hidden).toBe(true);
  });

  it("shows the draft with how it ended and the window it was meant for", async () => {
    for (const [outcome, sentence] of [
      ["delivered", "Delivered. Meant for foot."],
      ["cancelled", "You cancelled this one, so nothing was pasted. Meant for foot."],
      ["failed", "This was not delivered. Meant for foot."],
      ["maybePartial", "Thalvi may or may not have pasted this text. Check the window before trying again, or use Copy text. Meant for foot."],
    ] as const) {
      document.body.innerHTML = '<div id="settings"></div>';
      root = document.getElementById("settings") as HTMLElement;
      await openDraft({ ...DRAFT, outcome });
      expect(area().value, outcome).toBe(DRAFT.text);
      expect(notes()[0], outcome).toBe(sentence);
      expect(buttons(), outcome).toEqual(["Copy text", "Reset to original", "Delete"]);
    }
  });

  it.each([
    ["no fix was kept", null, DRAFT.text, []],
    ["a fix was kept", FIX, FIX, [`Heard: ${DRAFT.original}`]],
  ] as const)("starts from %s and shows only what was heard", async (_case, corrected, expectedText, expectedNotes) => {
    await openDraft({ ...DRAFT, corrected });
    expect(area().value).toBe(expectedText);
    for (const line of expectedNotes) expect(notes()).toContain(line);
    expect(notes().some((line) => line.startsWith("Your fix:"))).toBe(false);
    if (corrected === null) expect(notes().some((line) => line.startsWith("Heard:"))).toBe(false);
  });

  it("shows the words before cleanup and puts them into the editor", async () => {
    const cleaned = "Remind me to call the dentist tomorrow morning.";
    const raw = "Remind me to call the dentist tomorow.";
    const stub = await openDraft({ ...DRAFT, original: cleaned, text: cleaned, raw });
    goTo("history");
    expect(area().value).toBe(cleaned);
    expect(notes()).toContain(`Before cleanup: ${raw}`);
    expect(notes().some((line) => line.startsWith("Heard:"))).toBe(false);
    within(section(), "Use before cleanup").focus();
    within(section(), "Use before cleanup").click();
    expect(area().value).toBe(raw);
    expect(document.activeElement).toBe(area());
    expect(stub.backend.editDraft).toHaveBeenLastCalledWith(raw);
    expect(stub.backend.copyText).not.toHaveBeenCalled();
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    expect(within(section(), "Use before cleanup").disabled).toBe(true);
  });

  it("hides the words before cleanup when cleanup changed nothing", async () => {
    await openDraft({ ...DRAFT, raw: null });
    expect(notes().some((line) => line.startsWith("Before cleanup:"))).toBe(false);
    expect(buttons()).toEqual(["Copy text", "Reset to original", "Delete"]);
    expect(within(section(), "Use before cleanup").hidden).toBe(true);
  });

  it("takes a fix that arrives later, but keeps the user's own edit instead", async () => {
    const stub = await openDraft();
    stub.backend.getDraft.mockImplementation(() => Promise.resolve({ ...DRAFT, corrected: FIX, text: FIX }));
    stub.learningChanged({ suggestions: [], limit: null });
    await settle();
    expect(area().value).toBe(FIX);
    expect(notes()).toContain(`Heard: ${DRAFT.original}`);
    edit("My own edit.");
    stub.backend.getDraft.mockImplementation(() => Promise.resolve({ ...DRAFT, corrected: FIX, text: "My own edit." }));
    stub.emit({ state: "listening" });
    await settle();
    expect(area().value).toBe("My own edit.");
    expect(stub.backend.editDraft).toHaveBeenLastCalledWith("My own edit.");
    expect(notes()).toContain(`Heard: ${DRAFT.original}`);
    expect(notes().some((line) => line.startsWith("Your fix:"))).toBe(false);
  });

  it("keeps an edit without recognizing, copying or sending anything, and can reset it", async () => {
    const stub = await openDraft();
    goTo("history");
    expect(within(section(), "Reset to original").disabled).toBe(true);
    edit("Remind me to call the dentist tomorrow.");
    expect(stub.backend.editDraft).toHaveBeenLastCalledWith("Remind me to call the dentist tomorrow.");
    expect(within(section(), "Reset to original").disabled).toBe(false);
    within(section(), "Reset to original").focus();
    within(section(), "Reset to original").click();
    expect(area().value).toBe(DRAFT.original);
    // Reset disables itself, so focus moves to the restored text instead of dropping to the page.
    expect(document.activeElement).toBe(area());
    expect(stub.backend.editDraft).toHaveBeenLastCalledWith(DRAFT.original);
    expect(stub.backend.copyText).not.toHaveBeenCalled();
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
  });

  it("offers no Copy for an empty edit", async () => {
    await openDraft();
    for (const blank of ["", "   "]) {
      edit(blank);
      expect(within(section(), "Copy text").disabled, blank).toBe(true);
    }
    edit("back");
    expect(within(section(), "Copy text").disabled).toBe(false);
  });

  it("copies the edited text, and says why when it could not", async () => {
    const stub = await openDraft();
    edit("fixed text");
    within(section(), "Copy text").click();
    await settle();
    expect(stub.backend.copyText).toHaveBeenCalledExactlyOnceWith("fixed text");
    expect(notes()).toContain("Copied to the clipboard.");

    stub.backend.copyText.mockRejectedValueOnce("The clipboard is locked.");
    within(section(), "Copy text").click();
    await settle();
    expect(notes()).toContain("The clipboard is locked.");
    expect(notes()).not.toContain("Copied to the clipboard.");
    expect(area().value).toBe("fixed text");
  });

  it("checks the draft again when a capture ends, not while it runs", async () => {
    const stub = await openDraft();
    const calls = stub.backend.getDraft.mock.calls.length;
    for (const state of [
      { state: "capturing", target: "foot", committed: "", partial: null, notice: null },
      { state: "working", target: "foot", route: "paste" },
    ] as const) stub.emit(state);
    await settle();
    expect(stub.backend.getDraft.mock.calls.length).toBe(calls);
    stub.emit({ state: "listening" });
    await settle();
    expect(stub.backend.getDraft.mock.calls.length).toBe(calls + 1);
  });

  it("shows a new dictation, but keeps the edits and says a newer one waits when there are unsent edits", async () => {
    const stub = await openDraft();
    stub.backend.getDraft.mockImplementation(() => Promise.resolve({ ...DRAFT, id: 8, original: "A newer one.", text: "A newer one." }));
    stub.emit({ state: "listening" });
    await settle();
    expect(area().value).toBe("A newer one.");

    edit("A newer one, fixed.");
    stub.backend.getDraft.mockImplementation(() => Promise.resolve({ ...DRAFT, id: 8, original: "A newer one.", text: "A newer one, fixed.", newerWaiting: true }));
    stub.emit({ state: "listening" });
    await settle();
    expect(area().value).toBe("A newer one, fixed.");
    expect(notes()).toContain("A newer dictation is waiting. Delete this one to see it.");
  });

  it("ignores a draft answer that a newer refresh and a later edit superseded", async () => {
    const stub = await openDraft();
    let answerOlder: (draft: Draft | null) => void = () => undefined;
    let answerNewer: (draft: Draft | null) => void = () => undefined;
    stub.backend.getDraft
      .mockImplementationOnce(() => new Promise<Draft | null>((resolve) => { answerOlder = resolve; }))
      .mockImplementationOnce(() => new Promise<Draft | null>((resolve) => { answerNewer = resolve; }));
    stub.emit({ state: "listening" });
    stub.emit({ state: "listening" });
    answerNewer({ ...DRAFT, id: 8, original: "A newer one.", text: "A newer one." });
    await settle();
    expect(area().value).toBe("A newer one.");

    edit("A newer one, fixed.");
    answerOlder(structuredClone(DRAFT));
    await settle();
    expect(area().value).toBe("A newer one, fixed.");
    expect(stub.backend.editDraft).toHaveBeenLastCalledWith("A newer one, fixed.");
  });

  it("keeps Reset when an earlier draft refresh arrives afterward", async () => {
    const stub = await openDraft();
    edit("Typed edit.");
    let answerOlder: (draft: Draft | null) => void = () => undefined;
    stub.backend.getDraft.mockImplementationOnce(() => new Promise<Draft | null>((resolve) => { answerOlder = resolve; }));
    stub.emit({ state: "listening" });
    within(section(), "Reset to original").click();
    answerOlder({ ...DRAFT, id: 6, original: "An older draft.", text: "An older draft." });
    await settle();
    expect(area().value).toBe(DRAFT.original);
    expect(stub.backend.editDraft).toHaveBeenLastCalledWith(DRAFT.original);
  });

  it("deletes the draft and shows the one that waited", async () => {
    const stub = await openDraft({ ...DRAFT, newerWaiting: true });
    stub.backend.getDraft.mockResolvedValueOnce({ ...DRAFT, id: 9, original: "Waiting.", text: "Waiting." });
    confirmIn(section(), "Delete", "Yes, delete");
    await settle();
    expect(stub.backend.deleteDraft).toHaveBeenCalledExactlyOnceWith(DRAFT.id);
    expect(area().value).toBe("Waiting.");
    expect(notes()).not.toContain("A newer dictation is waiting. Delete this one to see it.");

    stub.backend.getDraft.mockResolvedValueOnce(null);
    confirmIn(section(), "Delete", "Yes, delete");
    await settle();
    expect(notes()[0]).toContain("Nothing to recover yet.");
  });

  it.each([
    ["nothing is left", null, null, "Nothing to recover yet. The last dictation appears here, also when it failed or you cancelled it."],
    ["a newer draft waits", { ...DRAFT, id: 9, original: "Waiting.", text: "Waiting." }, null, "Delete"],
    ["the delete is refused", null, "The draft could not be removed.", "Delete"],
  ] as const)("after deleting the draft when %s, focus is on the empty note, else on Delete", async (_case, next, refusal, expected) => {
    const stub = await openDraft({ ...DRAFT, newerWaiting: next !== null });
    goTo("history");
    await settle();
    if (refusal) stub.backend.deleteDraft.mockRejectedValueOnce(refusal);
    else stub.backend.getDraft.mockResolvedValueOnce(next);
    confirmIn(section(), "Delete", "Yes, delete");
    await settle();
    expect(document.activeElement?.textContent).toBe(expected);
  });

  it.each([
    ["an entry", () => root.querySelector<HTMLElement>(".entry") ?? root, /^Delete the entry from .*\d/, "Nothing has been kept yet."],
    ["the last dictation", section, /^Delete the last dictation$/, "Nothing to recover yet. The last dictation appears here, also when it failed or you cancelled it."],
  ] as const)("deleting %s asks first: Keep changes nothing and returns to it, the yes acts once and empties both lists", async (what, scope, name, after) => {
    const question = "Delete this dictation and its recording? This cannot be undone.";
    const stub = stubBackend();
    let entries: HistoryEntry[] = [{ id: 30, timestamp_ms: Date.UTC(2026, 10, 3, 9, 30), text: "Remind me to call.", target: "Slack", outcome: "accepted" }];
    let draft: Draft | null = DRAFT;
    stub.backend.getHistory.mockImplementation(() => Promise.resolve(structuredClone(entries)));
    stub.backend.deleteHistoryEntry.mockImplementation(() => { entries = []; draft = null; return Promise.resolve(); });
    stub.backend.getDraft.mockImplementation(() => Promise.resolve(structuredClone(draft)));
    stub.backend.deleteDraft.mockImplementation(() => { entries = []; draft = null; return Promise.resolve(); });
    mountSettings(root, stub.backend);
    await settle();
    goTo("history");
    await settle();
    const sent = what === "an entry" ? stub.backend.deleteHistoryEntry : stub.backend.deleteDraft;
    const ask = within(scope(), "Delete");
    expect(ask.getAttribute("aria-label") ?? ask.textContent).toMatch(name);
    const asking = (): HTMLElement | null => scope().querySelector<HTMLElement>(`[role="group"][aria-label="${question}"]`);

    ask.focus();
    ask.click();
    await settle();
    expect(sent).not.toHaveBeenCalled();
    expect(ask.hidden).toBe(true);
    expect(asking()?.hidden).toBe(false);
    expect(asking()?.textContent).toContain(question);
    expect(document.activeElement?.textContent).toBe("Keep");

    within(scope(), "Keep").click();
    await settle();
    expect(sent).not.toHaveBeenCalled();
    expect(ask.hidden).toBe(false);
    expect(asking()?.hidden).toBe(true);
    expect(document.activeElement).toBe(ask);

    ask.click();
    within(scope(), "Yes, delete").click();
    await settle();
    expect(sent).toHaveBeenCalledOnce();
    expect(document.activeElement?.textContent).toBe(after);
    expect(root.querySelector(".entries")?.textContent).toBe("Nothing has been kept yet.");
    expect(notes()[0]).toContain("Nothing to recover yet.");
  });

  it("opens on the Recognition page, where a first start leaves it", async () => {
    await openDraft();
    expect(root.querySelector('nav [aria-current="page"]')?.getAttribute("data-page")).toBe("recognition");
    expect(root.querySelector<HTMLElement>('section[data-page="recognition"]')?.hidden).toBe(false);
  });

  it("opens on the History page when the tray asks for it", async () => {
    const stub = await openDraft();
    expect(root.querySelector<HTMLElement>('section[data-page="history"]')?.hidden).toBe(true);
    stub.openPage("history");
    expect(root.querySelector<HTMLElement>('section[data-page="history"]')?.hidden).toBe(false);
    stub.openPage("nowhere");
    expect(root.querySelector<HTMLElement>('section[data-page="history"]')?.hidden).toBe(false);
  });
});

describe("switch colours", () => {
  it.each(["neon", "holo", "gunmetal"])("draws an off switch in %s without the error colour, and an on switch keeps its on colour", (look) => {
    const style = document.head.appendChild(document.createElement("style"));
    style.textContent = settingsCss + settingsLooksCss;
    try {
      const rules = Array.from(style.sheet?.cssRules ?? []).filter((rule): rule is CSSStyleRule => rule instanceof CSSStyleRule);
      const applies = (selector: string): boolean => selector.includes('input[type="checkbox"]') && (!selector.includes("data-look") || selector.includes(`data-look="${look}"`));
      const switchRules = rules.filter((rule) => rule.selectorText.split(/,(?![^(]*\))/).some(applies));
      const off = switchRules.filter((rule) => !rule.selectorText.includes(":checked"));
      expect(off.length).toBeGreaterThan(0);
      for (const rule of off) expect(rule.style.cssText, rule.selectorText).not.toMatch(/--bad|--warn/);
      if (look === "gunmetal") {
        const on = switchRules.filter((rule) => rule.selectorText.includes(":checked"));
        expect(on.map((rule) => rule.style.cssText).join(" ")).toContain("--ok");
      }
    } finally {
      style.remove();
    }
  });
});

describe("the failure bar", () => {
  // jsdom does not load the app's stylesheet, and what shows depends on it.
  beforeEach(() => {
    document.head.appendChild(document.createElement("style")).textContent = settingsCss;
  });
  afterEach(() => {
    document.head.querySelector("style")?.remove();
  });

  it("holds nothing but a failure: it is hidden until one comes and is gone when it recovers", async () => {
    const stub = await open();
    const bar = root.querySelector<HTMLElement>("footer.bar") as HTMLElement;
    expect(getComputedStyle(bar).display).toBe("none");
    stub.emit({ state: "failed", notice: "Could not download the wake model.", headline: "Failed — Settings", causes: [], kind: "other", offer: null });
    expect(getComputedStyle(bar).display).not.toBe("none");
    expect(getComputedStyle(root.querySelector(".err") as HTMLElement).display).not.toBe("none");
    expect(getComputedStyle(root.querySelector(".msg") as HTMLElement).display).toBe("none");
    expect(Array.from(bar.querySelectorAll("button"), (candidate) => candidate.textContent)).toEqual(["Copy", "×"]);
    stub.emit({ state: "listening" });
    expect(getComputedStyle(bar).display).toBe("none");
  });
});

describe("local chat model", () => {
  it("preserves the manual endpoint and prompt while switching to the local model and back", async () => {
    const writing = { url: "http://127.0.0.1:8181/v1", model: "saved", has_key: true, prompt: "Keep my words." };
    const stub = await open({ ...SETTINGS, writing });
    goTo("providers");
    choose(control("Local or server", "select"), "local");
    await settle();
    expect(sent(stub).writing).toEqual({ ...writing, local: true });
    expect(rowOf("Writing endpoint address").classList.contains("off")).toBe(true);
    expect(rowOf("Local chat model").classList.contains("off")).toBe(false);
    expect(rowOf("Local chat model").textContent).toContain("Apache-2.0");
    expect(rowOf("Local chat model").textContent).toContain("English, German, Spanish");
    choose(control("Local or server", "select"), "manual");
    await settle();
    expect(sent(stub).writing).toEqual({ ...writing, local: false });
    expect(rowOf("Writing endpoint address").classList.contains("off")).toBe(false);
    expect(rowOf("Local chat model").classList.contains("off")).toBe(true);
    expect(control("Writing endpoint address", "input").value).toBe(writing.url);
  });

  it("keeps the prompt, openings, app styles and cleanup when switching to a server and saving one", async () => {
    const writing: WritingSettings = {
      local: true,
      prompt: "Keep my words.",
      openings: [{ phrase: "email me", prompt: "Write an email." }],
      apps: [{ app: "slack", prompt: "Be casual." }],
      clean_dictation: true,
      chat_build: "vulkan",
    };
    const stub = await open({ ...SETTINGS, writing });
    goTo("providers");

    // Switching to "On a server" with no server saved changes nothing in the config.
    choose(control("Local or server", "select"), "manual");
    await settle();
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    expect(rowOf("Writing endpoint address").classList.contains("off")).toBe(false);
    expect(rowOf("Local chat model").classList.contains("off")).toBe(true);
    const note = rowOf("Local or server").querySelector<HTMLElement>(".note.ok");
    expect(note?.hidden).toBe(false);
    expect(note?.textContent).toContain("still in use");
    expect(rowOf("Local or server").querySelector(".applied")?.textContent).toBe("");

    // Going back before saving a server changes nothing either.
    choose(control("Local or server", "select"), "local");
    await settle();
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    expect(rowOf("Local chat model").classList.contains("off")).toBe(false);
    expect(note?.hidden).toBe(true);
    choose(control("Local or server", "select"), "manual");
    await settle();

    // Saving a server keeps every writing rule.
    type(control("Writing endpoint address", "input"), "http://127.0.0.1:8000/v1");
    type(control("Model on this server", "input"), "glimmer");
    await settle();
    expect(sent(stub).writing).toEqual({
      ...writing,
      local: false,
      url: "http://127.0.0.1:8000/v1",
      model: "glimmer",
    });
  });

  it("refuses a key and a lone address while the server choice is unsaved", async () => {
    const writing: WritingSettings = { local: true, prompt: "Keep my words." };
    const stub = await open({ ...SETTINGS, writing });
    goTo("providers");
    const reason = (label: string): string => rowOf(label).querySelector<HTMLElement>(".note:not([hidden])")?.textContent ?? "";

    choose(control("Local or server", "select"), "manual");
    await settle();

    // A key before the address and model is refused, not silently dropped.
    type(control("Writing API key", "input"), "secret");
    await settle();
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    expect(reason("Writing API key")).toBe("Set the address and the model of the writing endpoint first.");

    // A lone address shows the plain sentence, not a raw config error.
    type(control("Writing endpoint address", "input"), "http://127.0.0.1:8000/v1");
    await settle();
    expect(stub.backend.saveSettings).not.toHaveBeenCalled();
    expect(reason("Writing endpoint address")).toBe("The address and the model of the writing endpoint go together: fill in both.");

    // Both together save and keep the prompt.
    type(control("Model on this server", "input"), "glimmer");
    await settle();
    expect(sent(stub).writing).toEqual({
      ...writing,
      local: false,
      url: "http://127.0.0.1:8000/v1",
      model: "glimmer",
    });
  });

  it("installs with checksum progress and asks before removing the file", async () => {
    const stub = await open({ ...SETTINGS, writing: { local: true } });
    goTo("providers");
    expect(rowOf("Local chat model").textContent).toContain("Qwen3 4B");
    stub.backend.downloadChatModel.mockImplementation(() => {
      const progress = stub.backend.onChatModelProgress.mock.calls[0]?.[0];
      progress?.({ name: "chat", percent: 42, status: "downloading", message: null, causes: [] });
      expect(rowOf("Local chat model").textContent).toContain("checking checksums… 42%");
      stub.backend.getChatModel.mockResolvedValueOnce({ title: "Qwen3 4B", size: 2533261953, license: "Apache-2.0", languages: ["English", "German", "Spanish"], build: "vulkan", build_label: "Vulkan", model_installed: true, runtime_installed: true });
      expect([button("Download chat model").disabled, button("Download chat model").getAttribute("aria-disabled")]).toEqual([false, "true"]);
      return Promise.resolve();
    });
    button("Download chat model").click();
    await settle();
    expect(stub.backend.downloadChatModel).toHaveBeenCalledWith("vulkan");
    expect([button("Installed").disabled, button("Installed").getAttribute("aria-disabled")]).toEqual([false, "true"]);
    button("Remove chat model").click();
    expect(stub.backend.removeChatModel).not.toHaveBeenCalled();
    button("Keep model").click();
    expect(stub.backend.removeChatModel).not.toHaveBeenCalled();
    button("Remove chat model").click();
    button("Yes, delete model").click();
    await settle();
    expect(stub.backend.removeChatModel).toHaveBeenCalledOnce();
    expect(document.activeElement).toBe(button("Download chat model"));
  });

  it("clears the checking status when a chat model download fails and leaves retry enabled", async () => {
    const stub = await open({ ...SETTINGS, writing: { local: true } });
    goTo("providers");
    stub.backend.downloadChatModel.mockImplementation(() => {
      const progress = stub.backend.onChatModelProgress.mock.calls[0]?.[0];
      progress?.({ name: "chat", percent: 0, status: "verifying", message: null, causes: [] });
      expect(rowOf("Local chat model").querySelector("output")?.textContent).toBe("Checking the installation and download checksums…");
      return Promise.reject(new Error("Could not download the chat runtime: could not connect to github.com."));
    });
    button("Download chat model").click();
    await settle();
    const row = rowOf("Local chat model");
    expect(row.querySelector('[role="alert"]')?.textContent).toContain("Could not download the chat runtime");
    expect((row.querySelector("progress") as HTMLProgressElement).hidden).toBe(true);
    expect([button("Download chat model").disabled, button("Download chat model").hasAttribute("aria-disabled")]).toEqual([false, false]);
    expect(row.querySelector("output")?.textContent).toBe("");
  });
});

describe("focus after Add and Remove in Settings lists", () => {
  const lists: { name: string; page: string; writing: Partial<WritingSettings>; target: string }[] = [
    { name: "Opening phrase prompts", page: "chat", writing: { openings: [{ phrase: "write the first note", prompt: "First." }, { phrase: "write the second note", prompt: "Second." }] }, target: "New opening phrase" },
    { name: "App styles", page: "chat", writing: { apps: [{ app: "firefox", prompt: "First." }, { app: "kitty", prompt: "Second." }] }, target: "Add the app you're in now" },
  ];
  const refusal = "The config file is read-only.";
  const labelOf = (node: Element | null): string | null => node?.getAttribute("aria-label") ?? node?.textContent ?? null;

  it.each(lists.flatMap((list) => (["saved", "refused"] as const).flatMap((outcome) => (["stays on Remove", "moves on"] as const).map((focus) => ({ ...list, outcome, focus })))))(
    "$name: a removal that is $outcome while focus $focus leaves focus where it belongs",
    async ({ name, page, writing, target, outcome, focus }) => {
      const stub = await open({ ...SETTINGS, writing: { url: "https://example.test", model: "test-model", ...writing } });
      goTo(page);
      const row = rowOf(name);
      const removes = (): HTMLButtonElement[] => Array.from(row.querySelectorAll<HTMLButtonElement>('button[aria-label^="Remove"]'));
      const elsewhere = Array.from(row.querySelectorAll<HTMLElement>("input, button")).find((node) => labelOf(node) === target) as HTMLElement;
      const save = stub.backend.saveSettings.getMockImplementation();
      let settle_save = (): void => { throw new Error("the save has not started"); };
      stub.backend.saveSettings.mockImplementationOnce((patch) => new Promise<void>((resolve, reject) => {
        settle_save = () => { if (outcome === "saved") resolve(save?.(patch)); else reject(new Error(refusal)); };
      }));
      const [first, second] = removes() as [HTMLButtonElement, HTMLButtonElement];
      first.focus();
      first.click();
      await settle();
      if (focus === "moves on") elsewhere.focus();
      settle_save();
      await settle();

      expect(removes().map(labelOf)).toEqual(outcome === "saved" ? [labelOf(second)] : [labelOf(first), labelOf(second)]);
      const expected = focus === "moves on" ? elsewhere : outcome === "saved" ? removes()[0] : first;
      expect(labelOf(document.activeElement)).toBe(labelOf(expected ?? null));
    },
  );

  type Activation = "click" | "Enter" | "Space";
  const ACTIVATIONS: readonly Activation[] = ["click", "Enter", "Space"];

  function press(node: HTMLElement, how: Activation): void {
    node.focus();
    if (how !== "click") {
      node.dispatchEvent(new KeyboardEvent("keydown", { key: how === "Enter" ? "Enter" : " ", bubbles: true, cancelable: true }));
    }
    // A browser turns Enter and Space on a focused button into a click; jsdom leaves that to the caller.
    node.click();
  }

  function labelled(label: string, scope: ParentNode = root): HTMLButtonElement {
    const found = Array.from(scope.querySelectorAll<HTMLButtonElement>("button")).find((node) => node.getAttribute("aria-label") === label);
    if (!found) throw new Error(`no button labelled ${label}`);
    return found;
  }

  function field(label: string, scope: ParentNode = root): HTMLInputElement | HTMLTextAreaElement {
    const found = Array.from(scope.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>("input, textarea"))
      .find((node) => node.getAttribute("aria-label") === label);
    if (!found) throw new Error(`no field labelled ${label}`);
    return found;
  }

  const endpoint = { url: "https://example.test", model: "test-model" };
  const twoPhrases = { ...SETTINGS.stt, phrases: ["Cybrex2", "Thalvi"] };
  const twoReplacements = {
    ...SETTINGS.stt,
    replacements: [{ heard: "get hub", written: "GitHub" }, { heard: "open ai", written: "OpenAI" }],
  };
  const twoApps = {
    slack: SETTINGS.apps["slack"] as NonNullable<Settings["apps"][string]>,
    firefox: { classes: ["firefox"], executables: [], input_keys: [] },
  };
  const twoScripts = [
    { phrase: "open the docs", action: "open_url" as const, destination: "https://example.com", label: "docs" },
    { phrase: "open the news", action: "open_url" as const, destination: "https://news.example", label: "news" },
  ];
  const twoServers = stt([{ ...SERVER }, { kind: "open_ai", id: "gateway", name: "LLM Gateway", active: false, address: "https://gw.example/v1", model: "whisper-1", request: "transcriptions", language: "" }]);

  interface FocusCase {
    name: string;
    page: string;
    settings?: Settings;
    learning?: Learning;
    prepare?: (stub: ReturnType<typeof stubBackend>) => void;
    action: (how: Activation) => void | Promise<void>;
    expected: () => HTMLElement;
  }

  const cases: FocusCase[] = [
    {
      name: "Ending phrases: Add",
      page: "commands",
      action: (how) => {
        const row = rowOf("Ending phrases");
        typeIn(row.querySelector<HTMLInputElement>(".add input") as HTMLInputElement, "Wrap up");
        press(row.querySelector<HTMLButtonElement>(".add button") as HTMLButtonElement, how);
      },
      expected: () => rowOf("Ending phrases").querySelector<HTMLInputElement>(".add input") as HTMLInputElement,
    },
    {
      name: "Ending phrases: Remove",
      page: "commands",
      action: (how) => { press(labelled("Remove “paste that”"), how); },
      expected: () => labelled("Remove “write that out”"),
    },
    {
      name: "Word list: Add",
      page: "recognition",
      settings: { ...SETTINGS, stt: twoPhrases },
      action: (how) => {
        typeIn(field("New word"), "Neon");
        press(labelled("Add the word"), how);
      },
      expected: () => field("New word"),
    },
    {
      name: "Word list: Remove",
      page: "recognition",
      settings: { ...SETTINGS, stt: twoPhrases },
      action: (how) => { press(labelled("Remove Cybrex2"), how); },
      expected: () => labelled("Remove Thalvi"),
    },
    {
      name: "Replacements: Add",
      page: "recognition",
      settings: { ...SETTINGS, stt: twoReplacements },
      action: (how) => {
        typeIn(field("Heard phrase"), "new thing");
        typeIn(field("Written replacement"), "Thing");
        press(within(rowOf("Replacements"), "Add"), how);
      },
      expected: () => field("Heard phrase"),
    },
    {
      name: "Replacements: Remove",
      page: "recognition",
      settings: { ...SETTINGS, stt: twoReplacements },
      action: (how) => { press(labelled("Remove replacement for get hub"), how); },
      expected: () => labelled("Remove replacement for open ai"),
    },
    {
      name: "Suggested names: Add",
      page: "recognition",
      learning: { suggestions: [{ word: "Cybrex2", heard: "Cyber X2" }, { word: "Thalvi", heard: "Talvi" }], limit: null },
      action: (how) => { press(labelled("Add Cybrex2"), how); },
      expected: () => labelled("Add Thalvi"),
    },
    {
      name: "Suggested names: Dismiss",
      page: "recognition",
      learning: { suggestions: [{ word: "Cybrex2", heard: "Cyber X2" }, { word: "Thalvi", heard: "Talvi" }], limit: null },
      action: (how) => { press(labelled("Dismiss Cybrex2"), how); },
      expected: () => labelled("Dismiss Thalvi"),
    },
    {
      name: "Suggested names: Add the last row",
      page: "recognition",
      learning: { suggestions: [{ word: "Cybrex2", heard: "Cyber X2" }, { word: "Thalvi", heard: "Talvi" }], limit: null },
      action: (how) => { press(labelled("Add Thalvi"), how); },
      expected: () => labelled("Add Cybrex2"),
    },
    {
      name: "Suggested names: Add after a writing endpoint edit",
      page: "providers",
      settings: { ...SETTINGS, writing: { ...endpoint, prompt: SETTINGS.writing_default_prompt } },
      learning: { suggestions: [{ word: "Cybrex2", heard: "Cyber X2" }, { word: "Thalvi", heard: "Talvi" }], limit: null },
      prepare: (stub) => {
        const get = stub.backend.getSettings.getMockImplementation();
        if (get === undefined) throw new Error("getSettings has no implementation");
        stub.backend.getSettings.mockImplementation(async () => {
          const current = await get();
          return current.writing === null
            ? current
            : { ...current, writing: { ...current.writing, prompt: SETTINGS.writing_default_prompt, has_key: false } };
        });
      },
      action: async (how) => {
        type(control("Writing endpoint address", "input"), "https://new.example.test/v1");
        await settle();
        goTo("recognition");
        await settle();
        press(labelled("Add Cybrex2"), how);
      },
      expected: () => labelled("Add Thalvi"),
    },
    {
      name: "Keybinds: Add",
      page: "listening",
      action: (how) => {
        press(button("+ Add keybind"), how);
        window.dispatchEvent(new KeyboardEvent("keydown", { code: "F8", bubbles: true, cancelable: true }));
      },
      expected: () => button("+ Add keybind"),
    },
    {
      name: "Keybinds: Remove",
      page: "listening",
      action: (how) => {
        within(rowOf("Key 1"), "Edit").click();
        press(within(rowOf("Key 1"), "Remove"), how);
      },
      expected: () => within(rowOf("Key 1"), "Edit"),
    },
    {
      name: "Don't paste in: Add",
      page: "listening",
      action: (how) => {
        const row = rowOf("Don't paste in");
        within(row, "Add by name").click();
        typeIn(field("App that gets no paste", row), "Signal.exe");
        press(within(row, "Add"), how);
      },
      expected: () => within(rowOf("Don't paste in"), "Add by name"),
    },
    {
      name: "Don't paste in: Remove",
      page: "listening",
      settings: { ...SETTINGS, audio: { paste: true, skip: ["Slack.exe", "firefox"] } },
      action: (how) => { press(labelled("Remove “Slack.exe”"), how); },
      expected: () => labelled("Remove “firefox”"),
    },
    {
      name: "Apps: Add",
      page: "commands",
      settings: { ...SETTINGS, apps: twoApps },
      action: (how) => {
        typeIn(field("New app name"), "kitty");
        press(button("Add app"), how);
      },
      expected: () => field("New app name"),
    },
    {
      name: "Apps: Remove",
      page: "commands",
      settings: { ...SETTINGS, apps: twoApps },
      action: (how) => { press(labelled("Remove slack"), how); },
      expected: () => labelled("Remove firefox"),
    },
    {
      name: "Scripts: Add",
      page: "commands",
      settings: { ...SETTINGS, scripts: twoScripts },
      action: (how) => {
        typeIn(field("New script phrase"), "do thing");
        typeIn(field("New script destination"), "slack");
        press(button("Add script"), how);
      },
      expected: () => field("New script phrase"),
    },
    {
      name: "Scripts: Remove",
      page: "commands",
      settings: { ...SETTINGS, scripts: twoScripts },
      action: (how) => { press(labelled("Remove script 1"), how); },
      expected: () => labelled("Remove script 1"),
    },
    {
      name: "Opening phrase prompts: Add",
      page: "chat",
      settings: {
        ...SETTINGS,
        writing: { ...endpoint, openings: [{ phrase: "write one", prompt: "One." }, { phrase: "write two", prompt: "Two." }] },
      },
      action: (how) => {
        typeIn(field("New opening phrase"), "write note");
        press(within(rowOf("Opening phrase prompts"), "Add"), how);
      },
      expected: () => field("New opening phrase"),
    },
    {
      name: "Opening phrase prompts: Remove",
      page: "chat",
      settings: {
        ...SETTINGS,
        writing: { ...endpoint, openings: [{ phrase: "write one", prompt: "One." }, { phrase: "write two", prompt: "Two." }] },
      },
      action: (how) => { press(labelled("Remove “write one”"), how); },
      expected: () => labelled("Remove “write two”"),
    },
    {
      name: "App styles: Add",
      page: "chat",
      settings: {
        ...SETTINGS,
        writing: { ...endpoint, apps: [{ app: "firefox", prompt: "One." }, { app: "kitty", prompt: "Two." }] },
      },
      action: (how) => {
        const row = rowOf("App styles");
        within(row, "Add by name").click();
        typeIn(field("New app", row), "slack");
        press(within(row, "Add"), how);
      },
      expected: () => within(rowOf("App styles"), "Add by name"),
    },
    {
      name: "App styles: Remove",
      page: "chat",
      settings: {
        ...SETTINGS,
        writing: { ...endpoint, apps: [{ app: "firefox", prompt: "One." }, { app: "kitty", prompt: "Two." }] },
      },
      action: (how) => { press(labelled("Remove app style for “firefox”"), how); },
      expected: () => labelled("Remove app style for “kitty”"),
    },
    {
      name: "Speech servers: Add",
      page: "providers",
      action: (how) => {
        button("Add a speech server").click();
        type(control("Name", "input"), "Second server");
        type(control("Address", "input"), "ws://127.0.0.1:8013");
        type(control("Model", "input"), "m");
        press(within(editorEl(), "Save"), how);
      },
      expected: () => editButton("Second server"),
    },
    {
      name: "Speech servers: Remove",
      page: "providers",
      settings: { ...SETTINGS, stt: twoServers },
      action: (how) => {
        editButton("LLM Gateway").click();
        press(within(editorEl(), "Remove"), how);
      },
      expected: () => editButton("Realtime speech server"),
    },
  ];

  it.each(cases.flatMap((entry) => ACTIVATIONS.map((how) => ({ ...entry, how }))))(
    "$name by $how keeps focus in the list",
    async ({ page, settings, learning, prepare, action, expected, how }) => {
      const stub = stubBackend(settings ?? SETTINGS);
      if (learning !== undefined) stub.learningChanged(learning);
      prepare?.(stub);
      mountSettings(root, stub.backend);
      await settle();
      goTo(page);
      await settle();
      await action(how);
      await settle();
      expect(document.activeElement).toBe(expected());
    },
  );

  it("keeps a focused word chip in place when the app's status changes", async () => {
    const stub = stubBackend({ ...SETTINGS, stt: twoPhrases });
    mountSettings(root, stub.backend);
    await settle();
    goTo("recognition");
    await settle();
    const remove = labelled("Remove Cybrex2");
    remove.focus();
    stub.emit({ state: "recordingAudio" });
    await settle();
    // A rebuilt chip has to be focused again, and focusing it scrolls Settings back to the word list.
    expect(document.activeElement).toBe(remove);
  });
});

describe("desktop control", () => {
  function press(code: string, modifiers: { ctrlKey?: boolean; shiftKey?: boolean; altKey?: boolean; metaKey?: boolean } = {}): void {
    window.dispatchEvent(new KeyboardEvent("keydown", { code, bubbles: true, cancelable: true, ...modifiers }));
  }

  const NOT_A_KEY = "Tab can't be used as a key. Use a letter, a digit, Space or F1 to F12, alone or with Ctrl, Shift, Alt or Win.";

  it("saves the switch on its own", async () => {
    const stub = await open({ ...SETTINGS, desktop_control: true });
    goTo("listening");
    const row = rowOf("Desktop control");
    expect(row.textContent).toContain("Off: the key does nothing.");
    const input = control("Desktop control", "input");
    expect(input.checked).toBe(true);
    flip(input);
    await settle();
    expect(stub.backend.saveSettings.mock.calls.map(([patch]) => patch)).toEqual([{ desktop_control: false }]);
    expect(sent(stub).desktop_control).toBe(false);
  });

  it("records the key that starts and ends a control request", async () => {
    const stub = await open();
    goTo("listening");
    const row = rowOf("Control key");
    expect(row.querySelector("kbd")?.textContent).toBe("Alt+C");
    within(row, "Change…").click();
    expect(row.querySelector("kbd")?.textContent).toBe("Press the new key. Escape cancels.");
    press("KeyG", { ctrlKey: true });
    await settle();
    expect(stub.backend.saveSettings.mock.calls.map(([patch]) => patch)).toEqual([{ control_key: "Ctrl+KeyG" }]);
    expect(row.querySelector("kbd")?.textContent).toBe("Ctrl+G");
    expect(row.querySelector(".keybind-applied")?.textContent).toBe(APPLIED_TEXT);
    expect(row.querySelector<HTMLElement>(".keybind-applied")?.hidden).toBe(false);
    expect(row.querySelector(".keybind-note")?.textContent ?? "").toBe("");
  });

  it("keeps the key and says why when the new one is no key", async () => {
    const stub = await open();
    goTo("listening");
    stub.backend.saveSettings.mockRejectedValue(
      'The key "Tab" is not a key name such as Alt+KeyZ: modifiers Ctrl, Shift, Alt or Win, then a key such as KeyZ, Digit1, F9 or Space, joined by +.',
    );
    const row = rowOf("Control key");
    within(row, "Change…").click();
    press("Tab");
    await settle();
    expect(row.querySelector("kbd")?.textContent).toBe("Alt+C");
    expect(row.querySelector(".keybind-note")?.textContent).toBe(NOT_A_KEY);
    expect(row.querySelector(".keybind-applied")?.textContent ?? "").toBe("");
  });
});
