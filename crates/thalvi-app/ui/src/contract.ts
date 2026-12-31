// The Rust app <-> UI contract; mirrors crates/thalvi-app/src/status.rs and the desktop config.

import type { SettingsPatch } from "./patch.ts";

export type Route = "paste" | "write" | "submit" | "task" | "control";

/** What a failure stopped: only `delivery` means a capture's text did not reach its destination. */
export type FailureKind = "delivery" | "recognizer" | "other";

export type Status =
  | { state: "recordingAudio" }
  | { state: "picking" } // the held paste-last key lists the recent dictations
  | { state: "paused" }
  | { state: "listening" }
  | { state: "keyboardOnly" } // listening with wake words off: only the hold keys start a capture
  | { state: "starting"; target: string | null }
  | {
      state: "capturing";
      target: string | null;
      committed: string;
      partial: string | null;
      /** Something to tell the user while the capture goes on; it holds no dictated words and goes with the next words. */
      notice: string | null;
    }
  | {
      state: "pending";
      target: string | null;
      route: Route;
      text: string;
      waitingForQuiet: boolean;
      pauseMs: number;
      /** The desktop can only copy dictation to the clipboard, so a paste or submit ending is a copy. */
      copies: boolean;
    }
  | { state: "writing"; target: string | null; text: string } // the writing model is at work; text is what has come in so far; cancellable until the paste
  | { state: "thinking"; target: string | null } // the writing model is reasoning and has written no text yet; cancellable
  | { state: "startingChat"; target: string | null; again: boolean } // the chat model on this computer is starting before it writes; again: after it stopped
  | { state: "working"; target: string | null; route: Route } // Control remains cancellable during execution
  | { state: "transcribing"; target: string | null; route: Route } // a buffered live recognizer is catching up; cancellable
  | { state: "finishing"; target: string | null; route: Route } // a released hold whose recognizer is catching up; cancellable
  | { state: "cleaningUp"; target: string | null } // a dictation is being cleaned before it is pasted; cancellable
  | { state: "done"; target: string | null; route: Route; notice: string }
  | { state: "failed"; notice: string; headline: string; causes: string[]; kind: FailureKind; offer: LighterModel | null } // headline: notice in one short line for the overlay; causes: the technical chain behind it, for the error report; offer: a lighter on-device model to switch to after a cant-keep-up failure
  | { state: "loading"; notice: string }; // the speech model is being fetched or loaded

/** A lighter on-device model offered after this computer could not keep up. */
export interface LighterModel {
  /** The catalog name the settings store. */
  name: string;
  /** What Settings calls it. */
  title: string;
}

export interface Level {
  level: number;
}

/** The saved microphone choice, the device actually open, and whether listening is paused. */
export interface AudioStatus {
  selected: string | null;
  active: string | null;
  paused: boolean;
  /** Why the selected device could not be opened while `active` stays open; null otherwise. */
  problem: string | null;
}

export type Ending = "paste" | "write" | "submit" | "task" | "scratch" | "cancel";
export type ScriptActionKind = "open_url" | "focus_app";
/** How a live OpenAI-compatible entry sends each capture. */
export type OpenAiRequest = "transcriptions" | "chat";
export type Look = "plain" | "gunmetal" | "holo" | "neon";
export type ColorScheme = "system" | "light" | "dark";
/** An overlay state the renderer can draw a preview for. */
export type OverlayPreviewState = "live" | "quiet" | "working" | "pending" | "done" | "failed";
export const OVERLAY_PREVIEW_STATES: readonly OverlayPreviewState[] = ["live", "quiet", "working", "pending", "done", "failed"];
/** Which builds Thalvi keeps itself updated to. */
export type UpdateChannel = "stable" | "development";

export interface HeadSettings {
  model: string;
  threshold: number;
}

interface EntryBase {
  /** Never shown; the key saved for an entry belongs to its id. */
  id: string;
  name: string;
  /** The one live entry in use. */
  active: boolean;
}

type LiveBase = EntryBase;

/** A recognizer the desktop connects to itself, speaking Meta's realtime ASR protocol. */
export interface RealtimeEntry extends LiveBase {
  kind: "realtime";
  address: string;
  model: string;
  /** Present only when the user replaced or cleared the key; absent keeps the saved one. */
  api_key?: string;
  /** Whether a key is saved; the key itself never reaches the window. */
  has_key?: boolean;
  /** What is wrong with where the key is, such as plain text in the config. */
  key_warning?: string;
}

/** The speech model on this computer. */
export interface OnDeviceEntry extends LiveBase {
  kind: "on_device";
  /** A catalog name or a model folder; its default when absent. */
  model?: string;
}

/** A buffered OpenAI-compatible transcription endpoint used for live dictation. */
export interface OpenAiEntry extends LiveBase {
  kind: "open_ai";
  address: string;
  model: string;
  request: OpenAiRequest;
  /** A two-letter ISO 639-1 code, or empty to let the server detect it. */
  language: string;
  api_key?: string;
  has_key?: boolean;
  key_warning?: string;
}

/** A Writing prompt for dictations that begin with `phrase`, which the desktop stores normalized. */
export interface WritingOpening {
  phrase: string;
  prompt: string;
}

export interface WritingAppStyle {
  app: string;
  title?: string;
  prompt: string;
}

export interface CurrentApp {
  app: string;
  title: string;
}

export type ChatBuild = "cpu" | "vulkan";
export interface ChatModelInfo {
  title: string;
  size: number;
  license: string;
  languages: string[];
  build: ChatBuild;
  build_label: string;
  model_installed: boolean;
  runtime_installed: boolean;
}

export interface WritingSettings {
  url?: string;
  model?: string;
  local?: boolean;
  chat_build?: ChatBuild;
  api_key?: string;
  has_key?: boolean;
  key_warning?: string;
  /** Set only when it differs from `Settings.writing_default_prompt`; Settings shows the prompt in effect. */
  prompt?: string;
  /** Absent when there are none. */
  openings?: WritingOpening[];
  /** Absent when there are none. */
  apps?: WritingAppStyle[];
  /** Present only when dictation is cleaned before it is pasted. */
  clean_dictation?: boolean;
  /** Whether a delivered dictation gets its number words as digits; absent with no writing settings (the default, on). */
  numbers_as_digits?: boolean;
  style?: "polished" | "casual" | "notes";
  /** Present when spoken line breaks and quotes are enabled. */
  spoken_formatting?: boolean;
  /** Present when spoken punctuation and symbols are enabled. */
  spoken_symbols?: boolean;
}
export type LiveEntry = RealtimeEntry | OnDeviceEntry | OpenAiEntry;
export type SpeechEntry = LiveEntry;

export interface AppSettings {
  classes: string[];
  executables: string[];
  input_keys: string[];
  references?: "t3-pull-request";
}

export interface ScriptSettings {
  phrase: string;
  action: ScriptActionKind;
  destination: string;
  label?: string | null;
}

export interface PhraseReplacement {
  heard: string;
  written: string;
  /** The key of an `apps` entry this replacement is limited to; absent means every app. */
  app?: string;
}

/** The word list and replacements a change was made on. */
export interface SeenLists {
  phrases: string[];
  replacements: PhraseReplacement[];
}

/** The desktop config file with every field filled. */
export interface Settings {
  /** `enabled` is the voice activation switch: off, only the hold keys start a capture. */
  wake: { capture: HeadSettings; enabled: boolean };
  cues: { wake: boolean; provisional: boolean; cancelled: boolean; accepted: boolean; error: boolean };
  ending_pause: { paste: number; submit: number; task: number };
  capture_limits: { idle: number; max: number };
  endings: Record<string, Ending>;
  stt: {
    /** Live entries, exactly one active. */
    entries: SpeechEntry[];
    /** Spellings recognition favours; absent when empty. */
    phrases?: string[];
    /** Corrections applied to final dictation text; absent when empty. */
    replacements?: PhraseReplacement[];
    /** The folder the word list and replacements are synced through; absent when sync is off. */
    words_folder?: string;
    /** Whether Thalvi watches a field after a paste. */
    learn_from_corrections: boolean;
    /** After how many minutes without a dictation the models are unloaded; absent when they stay loaded. */
    unload_after_minutes?: 5 | 15 | 30 | 60;
  };
  apps: Record<string, AppSettings>;
  scripts: ScriptSettings[];
  overlay: { show: boolean; draft: boolean };
  microphone: string | null;
  look: Look;
  color_scheme: ColorScheme;
  update_channel: UpdateChannel;
  recordings: { metrics: boolean; text: boolean; audio: boolean };
  /** The keys Settings → Listening & keys → Keys lists, in order. */
  keys: KeyBind[];
  /** Whether the Control route runs spoken play requests as intents; off unless the user switches it on. */
  desktop_control: boolean;
  /** The key that starts and ends a Control request, such as `Alt+KeyC` or `F11`. */
  control_key: string;
  /** Whether the Record audio key pastes, and the apps (Hyprland class or Windows program file) that only get a copy. */
  audio: { paste: boolean; skip: string[] };
  /** The chat endpoint that writes dictation out; null until one is set up. */
  writing: WritingSettings | null;
  /** The writing prompt used until the user sets their own; read only. */
  writing_default_prompt: string;
  /** Whether finished captures are kept on this computer, and how many. */
  history: { enabled: boolean; limit: number };
  /** Whether a GNOME user lets Thalvi press the paste keys itself through the portal; the row is offered only there. */
  gnome_paste: boolean;
}

export type HistoryOutcome = "accepted" | "cancelled" | "failed";

/** One kept dictation; `target` is the window it was meant for, when there was one. */
export interface HistoryEntry {
  id: number;
  timestamp_ms: number;
  text: string;
  target: string | null;
  route?: Route;
  outcome: HistoryOutcome;
  /** How a dictation cleanup ended, `cleaned` or `raw: <reason>`; absent when none ran. */
  cleanup?: string;
  /** The user's cleanup of the pasted span; absent when none was kept. */
  corrected?: string;
  /** The capture it came from, which names its recordings; absent in older entries. */
  dictation?: string;
}

export type DraftOutcome = "delivered" | "cancelled" | "failed" | "maybePartial";

/** The last dictation, held in memory; `text` is the user's edit and `original` what was heard. */
export interface Draft {
  /** Changes when a different dictation becomes the draft, so the text is reloaded only then. */
  id: number;
  original: string;
  text: string;
  /** The window the dictation was meant for, when one was bound. */
  target: string | null;
  outcome: DraftOutcome;
  /** A newer dictation ended while this one had unsent edits; deleting this one shows it. */
  newerWaiting: boolean;
  /** The words as recognized, when a cleanup pasted something else. */
  raw?: string | null;
  /** The user's cleanup of the pasted span, which Copy uses without their own edits. */
  corrected: string | null;
}

/** A name the user corrected, with what Thalvi wrote. */
export interface Suggestion {
  word: string;
  heard: string;
}

/** The in-memory suggestions and why the last field could not be watched. */
export interface Learning {
  suggestions: Suggestion[];
  limit: string | null;
}

/** Whether a model will likely keep up with speech on this computer, estimated from its measured speed on the effective device. */
export type Fit = "keeps_up" | "likely_too_slow";

/** A speech model Thalvi can download, as the Rust catalog describes it. */
export interface SpeechModelInfo {
  name: string;
  title: string;
  description: string;
  /** Bytes to download in all. */
  size: number;
  /** The model's page. */
  source: string;
  license: string;
  /** The languages it recognizes. */
  languages: string[];
  /** Every file is on disk and matches its checksum. */
  cached: boolean;
  /** Whether the model will likely keep up with speech on this computer's effective device. */
  fit: Fit;
  /** Whether the effective device the model loads on here is a GPU. */
  on_gpu: boolean;
}

/** A wake head Thalvi can download, as the Rust catalog describes it. */
export interface WakeModelInfo {
  name: string;
  title: string;
  /** Bytes to download. */
  size: number;
  /** The file is on disk at its pinned size. */
  cached: boolean;
  /** The threshold the head starts at. */
  threshold: number;
}

/** A model a switch is fetching for an on-device entry; the entry keeps its saved model until it is saved. */
export interface PendingModel {
  id: string;
  name: string;
}

/** One step of a speech model download; `message` is the plain reason and `causes` what lay behind it, only with `failed`. */
export interface SpeechModelProgress {
  name: string;
  percent: number;
  status: "verifying" | "downloading" | "done" | "failed";
  message: string | null;
  causes: string[];
}

/** Why a speech model download failed: the plain reason, and the causes a copied report adds. */
export class DownloadFailure extends Error {
  constructor(
    message: string,
    readonly causes: string[],
  ) {
    super(message);
  }
}

/** What the update is doing; mirrors `Phase` in crates/thalvi-app/src/update.rs. */
export type UpdatePhase =
  | { state: "idle" } // no check has run yet
  | { state: "checking" }
  | { state: "upToDate" }
  | { state: "downloading"; version: string; percent: number | null }
  | { state: "ready"; version: string } // downloaded and verified; installs once Thalvi is idle
  | { state: "installing"; version: string }
  | { state: "failed"; message: string } // the installed version is as it was
  | { state: "unsupported"; message: string }; // this install cannot update itself

export interface UpdateState {
  phase: UpdatePhase;
  /** The release page of the version being fetched or waiting. */
  notes: string | null;
  /** What happened at this start, such as "Updated to 0.2.0." */
  notice: string | null;
}

/** What kind of build this is: a stable release, a development build, or a test build of a pull request. */
export interface BuildInfo {
  kind: "release" | "development" | "test";
  /** The test build's identity, or null for a normal build. */
  test: { pr: number; commit: string; badge: string; prUrl: string } | null;
}

/** The Tauri commands and events, behind one interface so tests inject a fake. */
export interface Backend {
  getStatus(): Promise<Status>;
  onStatus(listener: (status: Status) => void): void;
  onLevel(listener: (level: number) => void): void;
  getAudio(): Promise<AudioStatus>;
  onAudio(listener: (audio: AudioStatus) => void): void;
  /** Whether a saved change rebuilds the engine and the next dictation waits for it, even while a capture runs on the old one. */
  getRebuilding(): Promise<boolean>;
  onRebuilding(listener: (rebuilding: boolean) => void): void;
  /** That the speech model was unloaded to free memory, in words to show after its name; null while it is not. */
  getUnloaded(): Promise<string | null>;
  onUnloaded(listener: (unloaded: string | null) => void): void;
  /** An agent changed the saved settings or a switch the window reads from the OS; the window's own saves never fire this. */
  onSettingsChangedElsewhere(listener: () => void): void;
  getSettings(): Promise<Settings>;
  /** Picks the Neon palette the overlay draws with, and the palette a preview draws with. */
  setDark(dark: boolean): Promise<void>;
  /** Reports the system colour scheme now and whenever it changes. */
  onThemeChanged(listener: (dark: boolean) => void): void;
  /** Straight-alpha RGBA of one overlay state: width and height as u32 LE, then width * height * 4 bytes. */
  previewOverlay(state: OverlayPreviewState, scale: number): Promise<ArrayBuffer>;
  /** Says this window has its styles, so a show asked for meanwhile can happen. */
  settingsReady(): Promise<void>;
  /** Applies a merge patch of the settings that changed: it is merged into the config the desktop holds when it runs, so it can't undo a change saved since. Rejects with the plain reason it was refused. With a changed word list or replacements, `seen` holds both lists as they were before the change, so entries that arrived from another computer since are kept. */
  saveSettings(patch: SettingsPatch, seen?: SeenLists): Promise<void>;
  /** Opens the system folder chooser; null when it was closed without a choice. */
  pickWordsFolder(): Promise<string | null>;
  /** Why the word list and replacements are not synced or not all in use, one sentence each. */
  getWordsNotes(): Promise<string[]>;
  /** The word list, the replacements or their notes may have changed. */
  onWordsChanged(listener: () => void): void;
  setListening(on: boolean): Promise<void>;
  /** The user dismissed the latest error; the overlay stops showing it. */
  dismissError(): Promise<void>;
  /** Puts an error report for `message` on the clipboard; rejects with the plain reason it could not. */
  copyReport(message: string, causes: string[]): Promise<void>;
  listMicrophones(): Promise<string[]>;
  openRecordings(): Promise<void>;
  /** The kept dictations, newest first; rejects with the plain reason the history cannot be read. */
  getHistory(): Promise<HistoryEntry[]>;
  /** Deletes the entry with its recordings and draft. */
  deleteHistoryEntry(id: number): Promise<void>;
  /** Deletes every entry with its recordings and draft, and a damaged history file with them. */
  clearHistory(): Promise<void>;
  /** The last dictation, or null when there is none. */
  getDraft(): Promise<Draft | null>;
  /** The pending name suggestions and why the last field could not be watched. */
  getLearning(): Promise<Learning>;
  /** Adds a suggested name to the word list through the normal settings save. */
  acceptSuggestion(word: string): Promise<void>;
  dismissSuggestion(word: string): Promise<void>;
  /** Fires when a suggestion or the field limit changes. */
  onLearningChanged(listener: (learning: Learning) => void): void;
  /** Keeps the edited text; nothing is recognized, copied or typed. */
  editDraft(text: string): Promise<void>;
  /** Puts the text on the clipboard through the desktop; rejects with the plain reason it could not. */
  copyText(text: string): Promise<void>;
  /** Deletes the draft with its history entry and recordings. */
  deleteDraft(id: number): Promise<void>;
  /** The tray asked for the settings page with this id. */
  onOpenPage(listener: (page: string) => void): void;
  /** What a desktop that hands out keys itself, as GNOME does, has given Thalvi; null where Thalvi binds the keys. */
  getKeyGrant(): Promise<KeyGrant | null>;
  onKeyGrant(listener: (grant: KeyGrant) => void): void;
  /** Asks that desktop for the keys, which opens its dialog; the answer arrives as the grant changes. */
  setUpKeys(): Promise<void>;
  /** Opens that desktop's own dialog to change the keys; false when it has none. */
  changeKeys(): Promise<boolean>;
  /** Why this desktop cannot match app styles, or null where it can. */
  getAppStylesUnavailable(): Promise<string | null>;
  /** The app focused before Settings, or the last bound target; null when neither is known. */
  getCurrentApp(): Promise<CurrentApp | null>;
  /** The keys this desktop starts with, which Settings restores. */
  getKeyDefaults(): Promise<KeyDefaults>;
  /** Whether the OS starts Thalvi at login, read from the OS, and why Thalvi could not put its entry back on start. */
  getStartAtLogin(): Promise<SwitchState>;
  /** Adds or removes the startup entry; rejects unless the OS then holds it as asked. */
  setStartAtLogin(on: boolean): Promise<void>;
  /** Whether Thalvi is in the app menu, or why it offers no switch for that. */
  getMenuEntry(): Promise<SwitchState>;
  /** Whether this desktop offers the paste-keys switch, with the last problem in plain words. */
  getPasteKeysSwitch(): Promise<PasteKeysState>;
  /** Adds or removes the app menu entry; rejects with the plain reason it could not. */
  setMenuEntry(on: boolean): Promise<void>;
  /** Puts the line that starts Thalvi at login on the clipboard, when the state carries one. */
  copyLoginLine(): Promise<void>;
  /** Resolves when the folder holds a speech model; rejects with the plain reason it does not. */
  validateSpeechModelFolder(path: string): Promise<void>;
  listWakeModels(): Promise<WakeModelInfo[]>;
  /** Resolves when the dictation wake choice can be used; rejects with the plain reason it cannot. */
  validateWakeModels(capture: string): Promise<void>;
  /** Resolves when the catalog wake head is on disk and verified; rejects with the plain reason it is not. */
  downloadWakeModel(name: string): Promise<void>;
  /** The `.onnx` file the user picked, or null when they cancelled. */
  pickWakeModelFile(): Promise<string | null>;
  getChatModel(build?: ChatBuild): Promise<ChatModelInfo>;
  downloadChatModel(build: ChatBuild): Promise<void>;
  removeChatModel(): Promise<void>;
  onChatModelProgress(listener: (progress: SpeechModelProgress) => void): void;
  listSpeechModels(): Promise<SpeechModelInfo[]>;
  /** Resolves when the model is on disk and verified; rejects with a `DownloadFailure`. */
  downloadSpeechModel(name: string): Promise<void>;
  /** Downloads the lighter model a failure offers and makes it the model in use; resolves the same way. */
  useLighterModel(name: string): Promise<void>;
  /** Fetches `name`, a catalog model or a model folder, then makes it the model of the on-device entry `id` unless a later choice replaced it; the saved model stops the switch in flight. Rejects with a `DownloadFailure`. */
  switchSpeechModel(id: string, name: string): Promise<void>;
  /** The model a switch is fetching, or null. */
  pendingSpeechModel(): Promise<PendingModel | null>;
  /** Stops a speech model download that is running; files already downloaded stay. */
  cancelSpeechDownload(name: string): Promise<void>;
  onSpeechModelProgress(listener: (progress: SpeechModelProgress) => void): void;
  /** Where the model runs, or will run when it loads, in plain words: the GPU, or the CPU and why. */
  speechDevice(name: string): Promise<string>;
  /** Opens the model's page in the browser. */
  openSpeechModelSource(name: string): Promise<void>;
  /** Resolves when the entry's fields can be used; rejects with the plain reason they cannot. */
  checkSpeechEntry(entry: SpeechEntry): Promise<void>;
  /** Whether a direct realtime recognizer boosts the word list. */
  wordListSupport(entry: LiveEntry): Promise<boolean>;
  appVersion(): Promise<string>;
  buildInfo(): Promise<BuildInfo>;
  openBuildPullRequest(): Promise<void>;
  getUpdateState(): Promise<UpdateState>;
  onUpdate(listener: (state: UpdateState) => void): void;
  /** Checks now, or joins the check that is running; the answer arrives as the update's state changes. */
  checkForUpdates(): Promise<void>;
  /** Opens the release page of the update being fetched or waiting; rejects with the plain reason it could not. */
  openReleaseNotes(): Promise<void>;
}

/** Where a desktop that hands out keys itself is with Thalvi's. */
export type KeyGrant =
  | { kind: "not_set_up" }
  | { kind: "asking" }
  /** What to press for each row, in the desktop's words, or null when the user left it empty. */
  | { kind: "granted"; triggers: (string | null)[] }
  | { kind: "failed"; reason: string };

/** The key rows a desktop starts with, named as in `Settings`. */
export interface KeyDefaults {
  keys: KeyBind[];
}

/** How a keybind works: held, pressed to start or end, or only starting or only ending. */
export type KeyMode = "hold" | "toggle" | "start" | "stop";

/** One row of Settings → Listening & keys → Keys. Audio is recorded only while the key is held; a tap pastes the last dictation, a hold lists the recent ones. */
export type KeyBind = {
  /** The physical key, such as `Alt+KeyZ` or `F9`. */
  key: string;
} & ({ action: "dictate" | "write"; mode: KeyMode } | { action: "audio"; mode: "hold" } | { action: "paste_last"; mode: "start" });

/** An OS setting Thalvi can switch, or the reason it offers no switch and a line to do it by hand. */
export type SwitchState =
  | { kind: "available"; on: boolean; problem: string | null }
  | { kind: "unavailable"; reason: string; line: string | null };

/** Whether the desktop offers the switch that makes Thalvi press the paste keys itself, and the last problem in plain words. */
export type PasteKeysState =
  | { kind: "not_offered" }
  | { kind: "offered"; problem: string | null };

export function errorText(error: unknown): string {
  if (typeof error === "string") return error;
  if (error instanceof Error) return error.message;
  return "Something went wrong.";
}
