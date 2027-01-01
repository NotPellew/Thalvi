// The real backend: Tauri commands and events.

import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { DownloadFailure, errorText } from "./contract.ts";
import type { AudioStatus, Backend, BuildInfo, ChatModelInfo, CurrentApp, Draft, HistoryEntry, KeyDefaults, KeyGrant, Learning, Level, PasteKeysState, PendingModel, SwitchState, Settings, SpeechModelInfo, SpeechModelProgress, Status, UpdateState, WakeModelInfo } from "./contract.ts";

/** The rejection of `download_speech_model`, which carries `{ message, causes }`, as a typed error. */
function downloadFailure(rejection: unknown): DownloadFailure {
  if (typeof rejection === "object" && rejection !== null && "message" in rejection && typeof rejection.message === "string" && "causes" in rejection && Array.isArray(rejection.causes)) {
    return new DownloadFailure(rejection.message, rejection.causes.filter((cause): cause is string => typeof cause === "string"));
  }
  return new DownloadFailure(errorText(rejection), []);
}

type Subscribe<T> = (listener: (payload: T) => void) => void;

/** Subscribes listeners to the payloads of one of the app's events. */
function events<T>(name: string): Subscribe<T> {
  return (listener) => {
    void listen<T>(name, (event) => {
      listener(event.payload);
    });
  };
}

export function tauriBackend(): Backend {
  const scheme = window.matchMedia("(prefers-color-scheme: dark)");
  return {
    getStatus: () => invoke<Status>("get_status"),
    onStatus: events<Status>("thalvi://status"),
    onLevel: (listener) => {
      void listen<Level>("thalvi://level", (event) => {
        listener(event.payload.level);
      });
    },
    getAudio: () => invoke<AudioStatus>("get_audio"),
    onAudio: events<AudioStatus>("thalvi://audio"),
    getRebuilding: () => invoke<boolean>("get_rebuilding"),
    onRebuilding: events<boolean>("thalvi://rebuilding"),
    getUnloaded: () => invoke<string | null>("get_unloaded"),
    onUnloaded: events<string | null>("thalvi://unloaded"),
    onSettingsChangedElsewhere: (listener) => {
      void listen("thalvi://settings-elsewhere", () => {
        listener();
      });
    },
    getSettings: () => invoke<Settings>("get_settings"),
    setDark: (dark) => invoke<undefined>("set_dark", { dark }),
    onThemeChanged: (listener) => {
      listener(scheme.matches);
      scheme.addEventListener("change", () => { listener(scheme.matches); });
    },
    settingsReady: () => invoke<undefined>("settings_ready"),
    saveSettings: (patch) => invoke<undefined>("save_settings", { patch }),
    setListening: (on) => invoke<undefined>("set_listening", { on }),
    dismissError: () => invoke<undefined>("dismiss_error"),
    copyReport: (message, causes) => invoke<undefined>("copy_report", { message, causes }),
    listMicrophones: () => invoke<string[]>("list_microphones"),
    openRecordings: () => invoke<undefined>("open_recordings"),
    getHistory: () => invoke<HistoryEntry[]>("get_history"),
    deleteHistoryEntry: (id) => invoke<undefined>("delete_history_entry", { id }),
    clearHistory: () => invoke<undefined>("clear_history"),
    getDraft: () => invoke<Draft | null>("get_draft"),
    getLearning: () => invoke<Learning>("get_learning"),
    acceptSuggestion: (word) => invoke<undefined>("accept_suggestion", { word }),
    dismissSuggestion: (word) => invoke<undefined>("dismiss_suggestion", { word }),
    onLearningChanged: events<Learning>("thalvi://learning-changed"),
    editDraft: (text) => invoke<undefined>("edit_draft", { text }),
    copyText: (text) => invoke<undefined>("copy_text", { text }),
    deleteDraft: (id) => invoke<undefined>("delete_draft", { id }),
    onOpenPage: events<string>("thalvi://open-page"),
    getKeyGrant: () => invoke<KeyGrant | null>("get_key_grant"),
    onKeyGrant: events<KeyGrant>("thalvi://key-grant"),
    setUpKeys: () => invoke<undefined>("set_up_keys"),
    changeKeys: () => invoke<boolean>("change_keys"),
    getAppStylesUnavailable: () => invoke<string | null>("get_app_styles_unavailable"),
    getCurrentApp: () => invoke<CurrentApp | null>("get_current_app"),
    getKeyDefaults: () => invoke<KeyDefaults>("get_key_defaults"),
    getStartAtLogin: () => invoke<SwitchState>("get_start_at_login"),
    setStartAtLogin: (on) => invoke<undefined>("set_start_at_login", { on }),
    getMenuEntry: () => invoke<SwitchState>("get_menu_entry"),
    getPasteKeysSwitch: () => invoke<PasteKeysState>("get_paste_keys_switch"),
    setMenuEntry: (on) => invoke<undefined>("set_menu_entry", { on }),
    copyLoginLine: () => invoke<undefined>("copy_login_line"),
    validateSpeechModelFolder: (path) => invoke<undefined>("validate_speech_model_folder", { path }),
    listWakeModels: () => invoke<WakeModelInfo[]>("list_wake_models"),
    validateWakeModels: (capture) => invoke<undefined>("validate_wake_model_choices", { capture }),
    downloadWakeModel: (name) => invoke<undefined>("download_wake_model", { name }),
    pickWakeModelFile: async () => {
      const picked = await open({
        multiple: false,
        directory: false,
        filters: [{ name: "Wake model", extensions: ["onnx"] }],
      });
      return typeof picked === "string" ? picked : null;
    },
    getChatModel: (build) => invoke<ChatModelInfo>("get_chat_model", { build }),
    downloadChatModel: (build) => invoke<undefined>("download_chat_model", { build }).catch((rejection: unknown) => { throw downloadFailure(rejection); }),
    removeChatModel: () => invoke<undefined>("remove_chat_model"),
    onChatModelProgress: events<SpeechModelProgress>("thalvi://chat-model-progress"),
    listSpeechModels: () => invoke<SpeechModelInfo[]>("list_speech_models"),
    downloadSpeechModel: (name) =>
      invoke<undefined>("download_speech_model", { name }).catch((rejection: unknown) => {
        throw downloadFailure(rejection);
      }),
    useLighterModel: (name) =>
      invoke<undefined>("use_lighter_model", { name }).catch((rejection: unknown) => {
        throw downloadFailure(rejection);
      }),
    switchSpeechModel: (id, name) =>
      invoke<undefined>("switch_speech_model", { id, name }).catch((rejection: unknown) => {
        throw downloadFailure(rejection);
      }),
    pendingSpeechModel: () => invoke<PendingModel | null>("pending_speech_model"),
    cancelSpeechDownload: (name) => invoke<undefined>("cancel_speech_download", { name }),
    onSpeechModelProgress: events<SpeechModelProgress>("thalvi://speech-model-progress"),
    speechDevice: (name) => invoke<string>("speech_device", { name }),
    openSpeechModelSource: (name) => invoke<undefined>("open_speech_model_source", { name }),
    checkSpeechEntry: (entry) => invoke<undefined>("check_speech_entry", { entry }),
    wordListSupport: (entry) => invoke<boolean>("word_list_support", { entry }),
    appVersion: getVersion,
    buildInfo: () => invoke<BuildInfo>("build_info"),
    getUpdateState: () => invoke<UpdateState>("get_update_state"),
    onUpdate: events<UpdateState>("thalvi://update"),
    checkForUpdates: () => invoke<undefined>("check_for_updates"),
    openReleaseNotes: () => invoke<undefined>("open_release_notes"),
    openBuildPullRequest: () => invoke<undefined>("open_build_pull_request"),
  };
}
