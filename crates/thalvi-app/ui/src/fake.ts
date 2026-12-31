// Dev-only backend for `?fake`. `at` pins status, `look` picks the look, `long` lengthens user content,
// `lists` puts at least two items in each Settings list, and `fail` and `slow` take comma-separated Settings operations.

import { DownloadFailure } from "./contract.ts";
import { OVERLAY_PREVIEW_STATES, type AudioStatus, type Backend, type BuildInfo, type ChatModelInfo, type Draft, type HistoryEntry, type KeyGrant, type Learning, type OverlayPreviewState, type PendingModel, type Settings, type SpeechModelInfo, type SpeechModelProgress, type Status, type UpdateState, type WakeModelInfo } from "./contract.ts";
import { LOOKS } from "./look.ts";
import type { SettingsPatch } from "./patch.ts";

function isObject(value: unknown): value is { [key: string]: unknown } {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

const LONG_UNBROKEN = "PneumonoultramicroscopicsilicovolcanoconiosisAntidisestablishmentarianismSupercalifragilisticexpialidocious";
const LONG_WORDS = "with many separate words that must wrap onto more than one line at every window size and in every look including the narrowest one";
const LONG_CJK = "漢字中文日本語한국어繁體字の長い文章";
const LONG_EMOJI = "🎙️🚀✨🎧📝🌍🔥🦄";
const LONG = `${LONG_UNBROKEN} ${LONG_WORDS} ${LONG_CJK} ${LONG_EMOJI}`;

/** A user- or model-supplied string at its longest: an unbroken word, many words, CJK and emoji. */
function lengthen(value: string): string {
  return `${value} ${LONG}`;
}

/** An address stays a valid URL; only its path grows. */
function lengthenUrl(value: string): string {
  return `${value.replace(/\/+$/, "")}/${LONG_UNBROKEN}/${LONG_WORDS.replaceAll(" ", "-")}/${encodeURIComponent(LONG_CJK)}/${encodeURIComponent(LONG_EMOJI)}`;
}

/** `target` with `patch` merged in, as the desktop merges it; `target` is left alone. */
export function applyPatch<T extends object>(target: T, patch: SettingsPatch): T {
  const merged = new Map<string, unknown>(Object.entries(target));
  for (const [key, value] of Object.entries(patch)) {
    const was = merged.get(key);
    if (value === null) merged.delete(key);
    else if (isObject(value)) merged.set(key, applyPatch(isObject(was) ? was : {}, value));
    else merged.set(key, value);
  }
  return Object.fromEntries(merged) as T;
}

const UNIFIED_LANGUAGES = [
  "Bulgarian",
  "Croatian",
  "Czech",
  "Danish",
  "Dutch",
  "English",
  "Estonian",
  "Finnish",
  "French",
  "German",
  "Greek",
  "Hungarian",
  "Italian",
  "Latvian",
  "Lithuanian",
  "Maltese",
  "Polish",
  "Portuguese",
  "Romanian",
  "Russian",
  "Slovak",
  "Slovenian",
  "Spanish",
  "Swedish",
  "Ukrainian",
];

const SETTINGS: Settings = {
  wake: {
    capture: { model: "hey_thalvi", threshold: 0.7 },
    enabled: true,
  },
  cues: { wake: true, provisional: true, cancelled: true, accepted: true, error: true },
  ending_pause: { paste: 0.7, submit: 2.5, task: 2.5 },
  capture_limits: { idle: 60, max: 300 },
  endings: {
    "paste that": "paste",
    "write that out": "write",
    "finish dictation": "paste",
    submit: "submit",
    "do that": "task",
    "scratch that": "scratch",
    "never mind": "cancel",
  },
  stt: {
    entries: [
      { kind: "realtime", id: "realtime", name: "Realtime transcription (WebSocket)", active: false, address: "wss://asr.example", model: "nemotron", has_key: true },
      { kind: "open_ai", id: "gateway", name: "LLM Gateway", active: false, address: "https://gw.example/v1", model: "whisper-1", request: "transcriptions", language: "", has_key: true },
      { kind: "on_device", id: "on-device", name: "On this computer", active: true, model: "nemotron_160ms" },
    ],
    learn_from_corrections: false,
  },
  apps: { slack: { classes: ["Slack"], executables: ["slack.exe"], input_keys: [] } },
  scripts: [{ phrase: "open the docs", action: "open_url", destination: "https://example.com/docs", label: "docs" }],
  overlay: { show: true, draft: true },
  microphone: null,
  look: "plain",
  color_scheme: "system",
  update_channel: "stable",
  recordings: { metrics: true, text: false, audio: false },
  keys: [
    { action: "dictate", mode: "hold", key: "Alt+KeyZ" },
    { action: "write", mode: "hold", key: "Alt+KeyX" },
  ],
  desktop_control: false,
  control_key: "Alt+KeyC",
  audio: { paste: true, skip: [] },
  writing: null,
  writing_default_prompt: "Write what I dictated as clear text.",
  history: { enabled: true, limit: 200 },
  gnome_paste: false,
};

/** `base` with two items in each list that has fewer, so a removal leaves a neighbour. */
function fillLists(base: Settings): Settings {
  return {
    ...base,
    stt: { ...base.stt, phrases: ["Cybrex2", "Thalvi"], replacements: [{ heard: "get hub", written: "GitHub" }, { heard: "open ai", written: "OpenAI" }], words_folder: "/home/user/Sync/Thalvi" },
    audio: { ...base.audio, skip: ["Slack.exe", "firefox"] },
    apps: { ...base.apps, firefox: { classes: ["firefox"], executables: [], input_keys: [] } },
    scripts: [...base.scripts, { phrase: "open the news", action: "open_url", destination: "https://news.example", label: "news" }],
    writing: {
      url: "http://127.0.0.1:8000/v1",
      model: "writer",
      openings: [{ phrase: "write one", prompt: "One." }, { phrase: "write two", prompt: "Two." }],
      apps: [{ app: "firefox", prompt: "One." }, { app: "kitty", prompt: "Two." }],
    },
  };
}

/** The settings as the desktop holds them, with every string a person or a model can supply made long. */
function lengthenSettings(base: Settings): Settings {
  const settings = structuredClone(base);
  settings.endings = Object.fromEntries(Object.entries(settings.endings).map(([phrase, action]) => [lengthen(phrase), action]));
  settings.stt.entries = settings.stt.entries.map((entry) => {
    switch (entry.kind) {
      case "realtime":
        return { ...entry, name: lengthen(entry.name), address: lengthenUrl(entry.address), model: lengthen(entry.model) };
      case "open_ai":
        return { ...entry, name: lengthen(entry.name), address: lengthenUrl(entry.address), model: lengthen(entry.model), language: lengthen(entry.language) };
      case "on_device":
        return { ...entry, name: lengthen(entry.name) };
    }
  });
  settings.apps = Object.fromEntries(Object.entries(settings.apps).map(([name, app]) => [lengthen(name), {
    classes: app.classes.map(lengthen),
    executables: app.executables.map(lengthen),
    input_keys: app.input_keys.map(lengthen),
  }]));
  settings.scripts = settings.scripts.map((script) => ({
    ...script,
    phrase: lengthen(script.phrase),
    destination: lengthenUrl(script.destination),
    ...(script.label == null ? {} : { label: lengthen(script.label) }),
  }));
  settings.keys = settings.keys.map((bind) => ({ ...bind, key: lengthen(bind.key) }));
  settings.writing_default_prompt = lengthen(settings.writing_default_prompt);
  const writing = settings.writing;
  if (writing !== null) {
    settings.writing = {
      ...writing,
      ...(writing.url ? { url: lengthenUrl(writing.url) } : {}),
      ...(writing.model ? { model: lengthen(writing.model) } : {}),
      ...(writing.prompt ? { prompt: lengthen(writing.prompt) } : {}),
      ...(writing.openings ? { openings: writing.openings.map((opening) => ({ ...opening, phrase: lengthen(opening.phrase), prompt: lengthen(opening.prompt) })) } : {}),
      ...(writing.apps ? { apps: writing.apps.map((style) => ({
        ...style,
        app: lengthen(style.app),
        ...(style.title ? { title: lengthen(style.title) } : {}),
        prompt: lengthen(style.prompt),
      })) } : {}),
    };
  }
  return settings;
}

const SENTENCE = "Hey, I'm running a few minutes late, can we push the call to half past?";
const SLOW_MS = 2000;
type Operation = "wake-list" | "wake-download" | "speech-download" | "save" | "update-check" | "switch";

function script(text: (value: string) => string): Status[] {
  const words = SENTENCE.split(" ");
  const slack = text("Slack");
  return [
    { state: "listening" },
    { state: "starting", target: slack },
    { state: "capturing", target: slack, committed: "", partial: words.slice(0, 3).join(" "), notice: null },
    { state: "capturing", target: slack, committed: words.slice(0, 7).join(" "), partial: words.slice(7, 10).join(" "), notice: null },
    { state: "capturing", target: slack, committed: SENTENCE.repeat(3), partial: "and bring the", notice: null },
    { state: "capturing", target: slack, committed: SENTENCE, partial: null, notice: null },
    { state: "pending", target: slack, route: "submit", text: text(SENTENCE), waitingForQuiet: true, pauseMs: 2500, copies: false },
    { state: "pending", target: slack, route: "submit", text: text(SENTENCE), waitingForQuiet: false, pauseMs: 2500, copies: false },
    { state: "working", target: slack, route: "submit" },
    { state: "done", target: slack, route: "submit", notice: text("Sent") },
    { state: "paused" },
    { state: "listening" },
    { state: "starting", target: slack },
    { state: "capturing", target: slack, committed: "Remind me to call", partial: null, notice: null },
    { state: "pending", target: slack, route: "paste", text: text("Remind me to call"), waitingForQuiet: false, pauseMs: 700, copies: false },
    { state: "done", target: slack, route: "paste", notice: text("Pasted") },
    { state: "starting", target: null },
    { state: "failed", notice: text("Thalvi could not reach the speech server at ws://127.0.0.1:8080 (connection refused). Check that it is running, or fix its address under Settings → Providers."), headline: text("Can't reach speech server — Settings"), causes: [], kind: "other", offer: null },
    { state: "loading", notice: text("Loading the speech model.") },
    { state: "failed", notice: text("This computer can't keep up with Nemotron Streaming. Nothing was delivered."), headline: text("Nemotron Streaming is too slow"), causes: [], kind: "recognizer", offer: { name: "parakeet_tdt_v3", title: text("Parakeet TDT v3") } },
    { state: "starting", target: text("Firefox") },
    { state: "capturing", target: text("Firefox"), committed: "", partial: null, notice: null },
    { state: "pending", target: text("Firefox"), route: "task", text: text("open the calendar"), waitingForQuiet: false, pauseMs: 2500, copies: false },
    { state: "working", target: text("Firefox"), route: "task" },
    { state: "done", target: text("Firefox"), route: "task", notice: text("Opened the calendar") },
  ];
}

export function fakeBackend(params: URLSearchParams): Backend {
  const fail = new Set(params.get("fail")?.split(","));
  const slow = new Set(params.get("slow")?.split(","));
  const long = params.has("long");
  const text = (value: string): string => long ? lengthen(value) : value;
  const link = (value: string): string => long ? lengthenUrl(value) : value;
  let running = 0;
  const showRunning = (): void => {
    Reflect.set(window, "__fakeRunning", running);
  };
  showRunning();
  const begin = (): (() => void) => {
    running += 1;
    showRunning();
    return () => {
      running -= 1;
      showRunning();
    };
  };
  const track = <T>(work: Promise<T>): Promise<T> => {
    const end = begin();
    return work.finally(end);
  };
  const complete = <T>(operation: Operation, run: () => Promise<T>): Promise<T> => {
    const work = slow.has(operation) ? new Promise<void>((resolve) => { setTimeout(resolve, SLOW_MS); }).then(run) : run();
    return track(work);
  };
  const statuses = script(text);
  const pinned = params.get("at");
  let index = 0;
  let status: Status = { state: "listening" };
  let level = 0;
  const requested = params.get("look");
  const look = LOOKS.find(([name]) => name === requested)?.[0] ?? "plain";
  const statusListeners: ((status: Status) => void)[] = [];
  const levelListeners: ((level: number) => void)[] = [];
  const audioListeners: ((audio: AudioStatus) => void)[] = [];
  const speechListeners: ((progress: SpeechModelProgress) => void)[] = [];
  const elsewhereListeners: (() => void)[] = [];
  let pendingModel: PendingModel | null = null;
  const wakeModels: WakeModelInfo[] = [
    { name: "hey_thalvi", title: text("Hey Thalvi"), size: 395_406, cached: true, threshold: 0.7 },
    { name: "hey_mycroft", title: text("Hey Mycroft"), size: 857_691, cached: false, threshold: 0.5 },
    { name: "hey_jarvis", title: text("Hey Jarvis"), size: 1_271_370, cached: false, threshold: 0.5 },
  ];
  const chatModel: ChatModelInfo = {
    title: text("Qwen3 4B · Q4_K_M"), size: 2533261953, license: text("Apache-2.0"),
    languages: ["English", "German", "Spanish"].map(text), build: "vulkan", build_label: "Vulkan",
    model_installed: false, runtime_installed: false,
  };
  const chatListeners: ((progress: SpeechModelProgress) => void)[] = [];
  const speechModels: SpeechModelInfo[] = [
    {
      name: "nemotron_160ms",
      title: text("Nemotron Streaming"),
      description: text("From NVIDIA: the lightest on the CPU, and text appears soonest. Mostly without punctuation. The default."),
      size: 661_919_416,
      source: link("https://huggingface.co/csukuangfj2/sherpa-onnx-nemotron-speech-streaming-en-0.6b-160ms-int8-2026-04-25"),
      license: text("NVIDIA Open Model License"),
      languages: ["English"].map(text),
      cached: false,
      fit: "keeps_up",
      on_gpu: false,
    },
    {
      name: "unified_160ms",
      title: text("Nemotron Unified"),
      description: text("From NVIDIA: fewest word errors in our tests, with punctuation and capitals. It reads the last six seconds again every 160 ms, so it runs on a discrete GPU on Linux, and otherwise needs a fast CPU. Text appears about half a second later. Exported by Thalvi."),
      size: 646_518_349,
      source: link("https://huggingface.co/nvidia/nemotron-labs-unified-asr-0.6b"),
      license: text("OpenMDW-1.1"),
      languages: UNIFIED_LANGUAGES.map(text),
      cached: false,
      fit: "likely_too_slow",
      on_gpu: false,
    },
  ];
  const speak = (progress: SpeechModelProgress): void => {
    for (const listener of speechListeners) listener(progress);
  };
  const defaultMicrophone = text("Built-in Audio Analog Stereo");
  const microphones = [defaultMicrophone, text("USB Microphone")];
  let audioState: AudioStatus = { selected: null, active: defaultMicrophone, paused: false, problem: null };
  const emitAudio = (next: AudioStatus): void => {
    audioState = next;
    for (const listener of audioListeners) listener(next);
  };
  const activeFor = (selected: string | null): string | null => {
    if (selected === null) return defaultMicrophone;
    return microphones.includes(selected) ? selected : null;
  };
  const emit = (next: Status): void => {
    status = next;
    for (const listener of statusListeners) listener(next);
  };

  if (params.has("offer")) {
    status = statuses.find((candidate) => candidate.state === "failed" && candidate.offer !== null) ?? status;
  } else if (pinned !== null) {
    status = statuses[Number(pinned)] ?? status;
  } else {
    setInterval(() => {
      index = (index + 1) % statuses.length;
      const next = statuses[index];
      if (next) emit(next);
    }, 2200);
  }
  setInterval(() => {
    level = status.state === "listening" || status.state === "starting" || status.state === "capturing" || status.state === "pending"
      ? Math.max(0, Math.min(1, level * 0.5 + Math.random() * 0.7))
      : 0;
    for (const listener of levelListeners) listener(level);
  }, 80);

  const now = Date.now();
  let history: HistoryEntry[] = [
    { id: 3, timestamp_ms: now - 60_000, text: text("Remind me to call the dentist tomorow morning."), target: text("Slack"), outcome: "accepted", corrected: text("Remind me to call the dentist tomorrow morning.") },
    { id: 2, timestamp_ms: now - 3_600_000, text: text("Thalvi could not reach the window that was open when you started."), target: null, outcome: "failed" },
    { id: 1, timestamp_ms: now - 86_400_000, text: text("Hey, I'm running a few minutes late"), target: text("Firefox"), outcome: "cancelled" },
  ];
  /** The entry of the dictation that is also the draft. */
  const DRAFT_ENTRY = 3;
  let draft: Draft | null = {
    id: 1,
    original: text("Remind me to call the dentist tomorow morning."),
    text: text("Remind me to call the dentist tomorow morning."),
    target: text("Slack"),
    outcome: "failed",
    newerWaiting: false,
    corrected: text("Remind me to call the dentist tomorrow morning."),
  };
  const learningListeners: ((learning: Learning) => void)[] = [];
  let learning: Learning = {
    suggestions: params.has("suggestions")
      ? [{ word: text("Cybrex2"), heard: text("Cyber X2") }, { word: text("HarborMark7"), heard: text("harbor mark seven") }, { word: text("Ty"), heard: text("tie") }]
      : [],
    limit: params.has("learning-limit")
      ? text("Thalvi can't reach this desktop's accessibility service.")
      : null,
  };
  const tellLearning = (): void => {
    for (const listener of learningListeners) listener(structuredClone(learning));
  };
  let startAtLogin = false;
  let menuEntry = false;
  const updateListeners: ((state: UpdateState) => void)[] = [];
  let update: UpdateState = { phase: { state: "idle" }, notes: null, notice: null };
  const tell = (next: UpdateState): void => {
    update = next;
    for (const listener of updateListeners) listener(structuredClone(next));
  };
  let keyGrant: KeyGrant | null = !params.has("gnome")
    ? null
    : params.has("gnome-problem")
      ? { kind: "failed", reason: text("GNOME gave Thalvi no keys, because its dialog was closed without Add.") }
      : { kind: "not_set_up" };
  const keyGrantListeners: ((grant: KeyGrant) => void)[] = [];
  const tellKeys = (next: KeyGrant): void => {
    keyGrant = next;
    for (const listener of keyGrantListeners) listener(next);
  };
  const hyprland = params.has("hyprland");
  const installer = params.has("installer");
  const base = params.has("lists") ? fillLists(SETTINGS) : SETTINGS;
  let saved = { ...(long ? lengthenSettings(base) : structuredClone(base)), look };
  return {
    getStatus: () => Promise.resolve(status),
    onStatus: (listener) => statusListeners.push(listener),
    onLevel: (listener) => levelListeners.push(listener),
    getAudio: () => Promise.resolve(structuredClone(audioState)),
    onAudio: (listener) => audioListeners.push(listener),
    getRebuilding: () => Promise.resolve(false),
    onRebuilding: () => undefined,
    getUnloaded: () => Promise.resolve(null),
    onUnloaded: () => undefined,
    onSettingsChangedElsewhere: (listener) => elsewhereListeners.push(listener),
    getSettings: () => Promise.resolve(structuredClone(saved)),
    setDark: () => Promise.resolve(),
    onThemeChanged: () => undefined,
    previewOverlay: (state: OverlayPreviewState, scale: number) => {
      const ratio = Math.round(scale);
      const width = 460 * ratio;
      const height = 200 * ratio;
      const bytes = new Uint8ClampedArray(8 + width * height * 4);
      const view = new DataView(bytes.buffer);
      view.setUint32(0, width, true);
      view.setUint32(4, height, true);
      const shade = OVERLAY_PREVIEW_STATES.indexOf(state) + 1;
      for (let at = 8; at < bytes.length; at += 4) {
        bytes[at] = shade * 40;
        bytes[at + 1] = 255 - shade * 40;
        bytes[at + 2] = shade * 20;
        bytes[at + 3] = 255;
      }
      return Promise.resolve(bytes.buffer);
    },
    settingsReady: () => Promise.resolve(),
    saveSettings: (patch) => complete("save", () => {
      if (fail.has("save")) return Promise.reject(new Error(text("The settings could not be saved: permission denied.")));
      // A setting the patch removed is back at its default.
      const next: Settings = Object.assign({ writing: null, microphone: null }, applyPatch(saved, patch));
      if (next.stt.entries.filter((entry) => entry.active).length !== 1) {
        return Promise.reject(new Error(text("The desktop config is not valid: exactly one live speech server must be active.")));
      }
      saved = structuredClone(next);
      emitAudio({ selected: next.microphone, active: audioState.paused ? null : activeFor(next.microphone), paused: audioState.paused, problem: null });
      return Promise.resolve();
    }),
    pickWordsFolder: () => Promise.resolve(text("/home/user/Sync/Thalvi")),
    getWordsNotes: () => Promise.resolve(params.has("words-notes")
      ? [
        text("The sync folder /home/user/Sync/Thalvi can't be used: it does not answer. Dictation goes on with this computer's copy, and Thalvi tries again when it starts or Settings opens."),
        text("Skipped thalvi-words-0f8e2c4b6a1d4735b9c0d1e2f3a4b5c6.json in the sync folder: it is incomplete or damaged (EOF while parsing a value at line 1 column 0). What it held before stays in use."),
      ]
      : []),
    onWordsChanged: () => undefined,
    setListening: (on) => {
      emitAudio({ selected: audioState.selected, active: on ? activeFor(audioState.selected) : null, paused: !on, problem: null });
      emit(on ? { state: "listening" } : { state: "paused" });
      return Promise.resolve();
    },
    dismissError: () => Promise.resolve(),
    copyReport: () => Promise.resolve(),
    listMicrophones: () => Promise.resolve([...microphones]),
    openRecordings: () => Promise.resolve(),
    getHistory: () => Promise.resolve(structuredClone(history)),
    deleteHistoryEntry: (id) => {
      history = history.filter((entry) => entry.id !== id);
      if (id === DRAFT_ENTRY) draft = null;
      return Promise.resolve();
    },
    clearHistory: () => {
      history = [];
      draft = null;
      return Promise.resolve();
    },
    getDraft: () => Promise.resolve(structuredClone(draft)),
    getLearning: () => Promise.resolve(structuredClone(learning)),
    acceptSuggestion: (word) => {
      learning = { ...learning, suggestions: learning.suggestions.filter((suggestion) => suggestion.word !== word) };
      saved.stt.phrases = [...(saved.stt.phrases ?? []), word];
      tellLearning();
      return Promise.resolve();
    },
    dismissSuggestion: (word) => {
      learning = { ...learning, suggestions: learning.suggestions.filter((suggestion) => suggestion.word !== word) };
      tellLearning();
      return Promise.resolve();
    },
    onLearningChanged: (listener) => learningListeners.push(listener),
    editDraft: (text) => {
      if (draft) draft.text = text;
      return Promise.resolve();
    },
    copyText: () => Promise.resolve(),
    deleteDraft: () => {
      draft = null;
      history = history.filter((entry) => entry.id !== DRAFT_ENTRY);
      return Promise.resolve();
    },
    onOpenPage: () => undefined,
    getKeyGrant: () => Promise.resolve(keyGrant),
    onKeyGrant: (listener) => keyGrantListeners.push(listener),
    setUpKeys: () => {
      tellKeys({ kind: "asking" });
      setTimeout(() => {
        tellKeys({ kind: "granted", triggers: saved.keys.map((bind) => `Press ${bind.key}`) });
      }, 1500);
      return Promise.resolve();
    },
    changeKeys: () => Promise.resolve(false),
    getAppStylesUnavailable: () => Promise.resolve(null),
    getCurrentApp: () => Promise.resolve({ app: text("firefox"), title: text("Gmail") }),
    getKeyDefaults: () =>
      Promise.resolve({
        keys: [
          { action: "dictate", mode: "hold", key: text("Alt+KeyZ") },
          { action: "audio", mode: "hold", key: text("Alt+KeyX") },
        ],
      }),
    getStartAtLogin: () =>
      Promise.resolve(
        hyprland
          ? {
              kind: "unavailable",
              reason: text("Hyprland does not start login entries by itself, so a switch here would do nothing. To start Thalvi at login, add this line to hyprland.conf:"),
              line: text("exec-once = '/home/me/My Apps/Thalvi.AppImage' --login"),
            }
          : { kind: "available", on: startAtLogin, problem: null },
      ),
    setStartAtLogin: (on) => complete("switch", () => {
      startAtLogin = on;
      return Promise.resolve();
    }),
    getMenuEntry: () =>
      Promise.resolve(
        installer
          ? { kind: "unavailable", reason: text("Added by the installer; uninstalling removes it."), line: null }
          : { kind: "available", on: menuEntry, problem: null },
      ),
    getPasteKeysSwitch: () =>
      Promise.resolve(
        params.has("gnome")
          ? { kind: "offered", problem: params.has("gnome-problem") ? text("GNOME refused Thalvi's request to press keys.") : null }
          : { kind: "not_offered" },
      ),
    setMenuEntry: (on) => complete("switch", () => {
      menuEntry = on;
      return Promise.resolve();
    }),
    copyLoginLine: () => Promise.resolve(),
    validateSpeechModelFolder: (path) =>
      path.includes("missing") ? Promise.reject(new Error(text("Missing required file: tokens.txt"))) : Promise.resolve(),
    listWakeModels: () => complete("wake-list", () => {
      if (fail.has("wake-list")) return Promise.reject(new Error(text("Thalvi could not read the wake models: the connection timed out.")));
      return Promise.resolve(structuredClone(wakeModels));
    }),
    validateWakeModels: (capture) => {
      if (!wakeModels.some((info) => info.name === capture) && (capture.includes("bad") || capture.includes("missing") || !capture.endsWith(".onnx"))) {
        return Promise.reject(new Error(text(`The wake model ${capture} could not be loaded: not a wake model.`)));
      }
      return Promise.resolve();
    },
    downloadWakeModel: (name) => complete("wake-download", () => {
      if (fail.has("wake-download")) return Promise.reject(new Error(text("Thalvi could not download the wake model: the connection timed out.")));
      const model = wakeModels.find((candidate) => candidate.name === name);
      if (model) model.cached = true;
      return Promise.resolve();
    }),
    pickWakeModelFile: () => Promise.resolve("/models/custom.onnx"),
    getChatModel: (build) => Promise.resolve({ ...chatModel, ...(build ? { build, build_label: build === "cpu" ? "CPU" : "Vulkan" } : {}) }),
    downloadChatModel: (build) => {
      chatModel.build = build;
      chatModel.build_label = build === "cpu" ? "CPU" : "Vulkan";
      chatModel.model_installed = true;
      chatModel.runtime_installed = true;
      for (const listener of chatListeners) listener({ name: "chat", percent: 100, status: "done", message: null, causes: [] });
      return Promise.resolve();
    },
    removeChatModel: () => { chatModel.model_installed = false; return Promise.resolve(); },
    onChatModelProgress: (listener) => chatListeners.push(listener),
    listSpeechModels: () => Promise.resolve(structuredClone(speechModels)),
    downloadSpeechModel: (name) => {
      speak({ name, percent: 0, status: "verifying", message: null, causes: [] });
      return complete("speech-download", () => {
        if (fail.has("speech-download")) {
          const failure = new DownloadFailure(text("Thalvi could not download the speech model."), [text("The connection timed out.")]);
          speak({ name, percent: 0, status: "failed", message: failure.message, causes: failure.causes });
          return Promise.reject(failure);
        }
        return new Promise((resolve) => {
          let percent = 0;
          const timer = setInterval(() => {
            percent += 10;
            if (percent < 100) {
              speak({ name, percent, status: "downloading", message: null, causes: [] });
              return;
            }
            clearInterval(timer);
            const model = speechModels.find((candidate) => candidate.name === name);
            if (model) model.cached = true;
            speak({ name, percent: 100, status: "done", message: null, causes: [] });
            resolve();
          }, 400);
        });
      });
    },
    switchSpeechModel(id, name) {
      const entry = saved.stt.entries.find((candidate) => candidate.id === id);
      if (entry?.kind !== "on_device") return Promise.reject(new Error(text("That recognizer no longer runs on this computer.")));
      if ((entry.model ?? "nemotron_160ms") === name) {
        pendingModel = null;
        return Promise.resolve();
      }
      const choice = { id, name };
      pendingModel = choice;
      const fetched = /[\\/]/.test(name) ? Promise.resolve() : this.downloadSpeechModel(name);
      return fetched.then(
        () => {
          if (pendingModel !== choice) return;
          pendingModel = null;
          entry.model = name;
          for (const listener of elsewhereListeners) listener();
        },
        (error: unknown) => {
          if (pendingModel !== choice) return;
          pendingModel = null;
          throw error;
        },
      );
    },
    pendingSpeechModel: () => Promise.resolve(pendingModel === null ? null : { ...pendingModel }),
    useLighterModel: (name) => {
      const entry = saved.stt.entries.find((candidate) => candidate.kind === "on_device" && candidate.active);
      if (entry) entry.model = name;
      return Promise.resolve();
    },
    cancelSpeechDownload: () => Promise.resolve(),
    onSpeechModelProgress: (listener) => speechListeners.push(listener),
    speechDevice: (name) =>
      Promise.resolve(text(name === "unified_160ms" ? "Will run on the GPU (NVIDIA GeForce RTX 5070 Ti, Vulkan)" : "Will run on the CPU")),
    openSpeechModelSource: () => Promise.resolve(),
    checkSpeechEntry: (entry) => {
      const web = entry.kind !== "realtime";
      return "address" in entry && !(web ? /^https?:\/\// : /^wss?:\/\//).test(entry.address)
        ? Promise.reject(new Error(text(`Speech server "${entry.name}": the address must start with ${web ? "http:// or https://" : "ws:// or wss://"}.`)))
        : Promise.resolve();
    },
    wordListSupport: (entry) => Promise.resolve(entry.kind !== "realtime"),
    appVersion: () => Promise.resolve(text("0.1.0 (fake)")),
    buildInfo: () => Promise.resolve({ kind: "release", test: null } satisfies BuildInfo),
    getUpdateState: () => Promise.resolve(structuredClone(update)),
    onUpdate: (listener) => updateListeners.push(listener),
    checkForUpdates: () => {
      tell({ phase: { state: "checking" }, notes: null, notice: null });
      const end = begin();
      setTimeout(() => {
        const phase: UpdateState["phase"] = fail.has("update-check")
          ? { state: "failed", message: text("Thalvi could not check for updates: the connection timed out.") }
          : { state: "upToDate" };
        tell({ phase, notes: null, notice: null });
        end();
      }, slow.has("update-check") ? SLOW_MS : 800);
      return Promise.resolve();
    },
    openReleaseNotes: () => Promise.resolve(),
    openBuildPullRequest: () => Promise.resolve(),
  };
}
