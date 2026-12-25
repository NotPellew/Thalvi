// Written by crates/thalvi-app/src/samples.rs: UPDATE_SAMPLES=1 cargo test -p thalvi-app samples

import type { Matches, Mismatch } from "./contract.check.ts";
import type * as Contract from "./contract.ts";

export const AudioStatus = [
  {
    "active": null,
    "paused": false,
    "problem": null,
    "selected": null
  },
  {
    "active": "",
    "paused": true,
    "problem": "",
    "selected": ""
  },
  {
    "active": "text",
    "paused": false,
    "problem": "text",
    "selected": "text"
  }
] satisfies Contract.AudioStatus[];
export type AudioStatusMatches = Matches<Mismatch<"AudioStatus", Contract.AudioStatus, (typeof AudioStatus)[number]>>;

export const BuildInfo = [
  {
    "kind": "release",
    "test": null
  },
  {
    "kind": "development",
    "test": null
  },
  {
    "kind": "test",
    "test": {
      "badge": "Test build · PR #0 · ",
      "commit": "",
      "pr": 0,
      "prUrl": "https://github.com/NotPellew/Thalvi/pull/0"
    }
  },
  {
    "kind": "test",
    "test": {
      "badge": "Test build · PR #1 · text",
      "commit": "text",
      "pr": 1,
      "prUrl": "https://github.com/NotPellew/Thalvi/pull/1"
    }
  }
] satisfies Contract.BuildInfo[];
export type BuildInfoMatches = Matches<Mismatch<"BuildInfo", Contract.BuildInfo, (typeof BuildInfo)[number]>>;

export const ChatModelInfo = [
  {
    "build": "vulkan",
    "build_label": "",
    "languages": [
      "en"
    ],
    "license": "",
    "model_installed": false,
    "runtime_installed": false,
    "size": 0,
    "title": ""
  },
  {
    "build": "cpu",
    "build_label": "text",
    "languages": [
      "en"
    ],
    "license": "text",
    "model_installed": true,
    "runtime_installed": true,
    "size": 1,
    "title": "text"
  }
] satisfies Contract.ChatModelInfo[];
export type ChatModelInfoMatches = Matches<Mismatch<"ChatModelInfo", Contract.ChatModelInfo, (typeof ChatModelInfo)[number]>>;

export const CurrentApp = [
  {
    "app": "",
    "title": ""
  },
  {
    "app": "text",
    "title": "text"
  }
] satisfies Contract.CurrentApp[];
export type CurrentAppMatches = Matches<Mismatch<"CurrentApp", Contract.CurrentApp, (typeof CurrentApp)[number]>>;

export const DownloadRejection = [
  {
    "causes": [],
    "message": ""
  },
  {
    "causes": [
      "",
      "text"
    ],
    "message": "text"
  }
] satisfies Contract.DownloadRejection[];
export type DownloadRejectionMatches = Matches<Mismatch<"DownloadRejection", Contract.DownloadRejection, (typeof DownloadRejection)[number]>>;

export const Draft = [
  {
    "corrected": null,
    "id": 0,
    "newerWaiting": false,
    "original": "",
    "outcome": "delivered",
    "raw": null,
    "target": null,
    "text": ""
  },
  {
    "corrected": "",
    "id": 1,
    "newerWaiting": true,
    "original": "text",
    "outcome": "cancelled",
    "raw": "",
    "target": "",
    "text": "text"
  },
  {
    "corrected": "text",
    "id": 0,
    "newerWaiting": false,
    "original": "",
    "outcome": "failed",
    "raw": "text",
    "target": "text",
    "text": ""
  },
  {
    "corrected": null,
    "id": 1,
    "newerWaiting": true,
    "original": "text",
    "outcome": "maybePartial",
    "raw": null,
    "target": null,
    "text": "text"
  }
] satisfies Contract.Draft[];
export type DraftMatches = Matches<Mismatch<"Draft", Contract.Draft, (typeof Draft)[number]>>;

export const HistoryEntry = [
  {
    "id": 0,
    "outcome": "accepted",
    "target": null,
    "text": "",
    "timestamp_ms": 0
  },
  {
    "cleanup": "",
    "corrected": "",
    "id": 1,
    "outcome": "cancelled",
    "route": "paste",
    "target": "",
    "text": "text",
    "timestamp_ms": 1
  },
  {
    "cleanup": "text",
    "corrected": "text",
    "id": 0,
    "outcome": "failed",
    "route": "write",
    "target": "text",
    "text": "",
    "timestamp_ms": 0
  },
  {
    "id": 1,
    "outcome": "accepted",
    "route": "submit",
    "target": null,
    "text": "text",
    "timestamp_ms": 1
  },
  {
    "cleanup": "",
    "corrected": "",
    "id": 0,
    "outcome": "cancelled",
    "route": "task",
    "target": "",
    "text": "",
    "timestamp_ms": 0
  },
  {
    "cleanup": "text",
    "corrected": "text",
    "id": 1,
    "outcome": "failed",
    "route": "control",
    "target": "text",
    "text": "text",
    "timestamp_ms": 1
  }
] satisfies Contract.HistoryEntry[];
export type HistoryEntryMatches = Matches<Mismatch<"HistoryEntry", Contract.HistoryEntry, (typeof HistoryEntry)[number]>>;

export const KeyDefaults = [
  {
    "keys": []
  },
  {
    "keys": [
      {
        "action": "dictate",
        "key": "F11",
        "mode": "hold"
      },
      {
        "action": "dictate",
        "key": "F11",
        "mode": "toggle"
      },
      {
        "action": "dictate",
        "key": "F11",
        "mode": "start"
      },
      {
        "action": "dictate",
        "key": "F11",
        "mode": "stop"
      },
      {
        "action": "write",
        "key": "F11",
        "mode": "hold"
      },
      {
        "action": "write",
        "key": "F11",
        "mode": "toggle"
      },
      {
        "action": "write",
        "key": "F11",
        "mode": "start"
      },
      {
        "action": "write",
        "key": "F11",
        "mode": "stop"
      },
      {
        "action": "audio",
        "key": "F11",
        "mode": "hold"
      },
      {
        "action": "paste_last",
        "key": "F11",
        "mode": "start"
      }
    ]
  }
] satisfies Contract.KeyDefaults[];
export type KeyDefaultsMatches = Matches<Mismatch<"KeyDefaults", Contract.KeyDefaults, (typeof KeyDefaults)[number]>>;

export const Learning = [
  {
    "limit": null,
    "suggestions": []
  },
  {
    "limit": "",
    "suggestions": [
      {
        "heard": "",
        "word": ""
      },
      {
        "heard": "text",
        "word": "text"
      }
    ]
  },
  {
    "limit": "text",
    "suggestions": []
  }
] satisfies Contract.Learning[];
export type LearningMatches = Matches<Mismatch<"Learning", Contract.Learning, (typeof Learning)[number]>>;

export const Level = [
  {
    "level": 0.0
  },
  {
    "level": 0.5
  }
] satisfies Contract.Level[];
export type LevelMatches = Matches<Mismatch<"Level", Contract.Level, (typeof Level)[number]>>;

export const PasteKeysState = [
  {
    "kind": "not_offered"
  },
  {
    "kind": "offered",
    "problem": null
  },
  {
    "kind": "offered",
    "problem": ""
  },
  {
    "kind": "offered",
    "problem": "text"
  }
] satisfies Contract.PasteKeysState[];
export type PasteKeysStateMatches = Matches<Mismatch<"PasteKeysState", Contract.PasteKeysState, (typeof PasteKeysState)[number]>>;

export const PendingModel = [
  {
    "id": "",
    "name": ""
  },
  {
    "id": "text",
    "name": "text"
  }
] satisfies Contract.PendingModel[];
export type PendingModelMatches = Matches<Mismatch<"PendingModel", Contract.PendingModel, (typeof PendingModel)[number]>>;

export const Settings = [
  {
    "apps": {
      "app": {
        "classes": [],
        "executables": [],
        "input_keys": []
      }
    },
    "audio": {
      "paste": true,
      "skip": []
    },
    "capture_limits": {
      "idle": 60,
      "max": 300
    },
    "color_scheme": "system",
    "control_key": "F11",
    "cues": {
      "accepted": false,
      "cancelled": false,
      "error": false,
      "provisional": false,
      "wake": false
    },
    "desktop_control": false,
    "ending_pause": {
      "paste": 0.7,
      "submit": 2.5,
      "task": 2.5
    },
    "endings": {
      "cancel": "cancel",
      "paste": "paste",
      "scratch": "scratch",
      "submit": "submit",
      "task": "task",
      "write": "write"
    },
    "gnome_paste": false,
    "history": {
      "enabled": true,
      "limit": 200
    },
    "keys": [],
    "look": "plain",
    "microphone": null,
    "overlay": {
      "draft": false,
      "show": false
    },
    "recordings": {
      "audio": false,
      "metrics": false,
      "text": false
    },
    "scripts": [
      {
        "action": "open_url",
        "destination": "https://example.com/",
        "label": "text",
        "phrase": "text"
      },
      {
        "action": "focus_app",
        "destination": "app",
        "label": "text",
        "phrase": "text"
      }
    ],
    "stt": {
      "entries": [
        {
          "active": true,
          "id": "on-device",
          "kind": "on_device",
          "model": "nemotron_160ms",
          "name": "On this computer"
        }
      ],
      "learn_from_corrections": false
    },
    "update_channel": "stable",
    "wake": {
      "capture": {
        "model": "hey_thalvi",
        "threshold": 0.699999988079071
      },
      "enabled": true
    },
    "writing": null,
    "writing_default_prompt": "You write text for the user from words they dictated. Their message is what they said. If it asks for a kind of text, such as an email or a message, or for a tone or wording, write that. Otherwise write what they meant as clear, correct text, keeping their own wording and meaning. Write in the language they spoke. Use only what they said: keep every fact, name and number, and add no sentences, offers, promises or commitments and no names or details they did not give. Never write placeholders such as [Name]: leave out a greeting or sign-off name you do not have. Reply with the finished text only, with line breaks only where the text needs them, such as between the parts of an email: no quotes, no notes, no comment on the request."
  },
  {
    "apps": {
      "app": {
        "classes": [
          "",
          "text"
        ],
        "executables": [
          "",
          "text"
        ],
        "input_keys": [
          "k"
        ],
        "references": "t3-pull-request"
      }
    },
    "audio": {
      "paste": false,
      "skip": [
        "text"
      ]
    },
    "capture_limits": {
      "idle": 60,
      "max": 300
    },
    "color_scheme": "light",
    "control_key": "F11",
    "cues": {
      "accepted": true,
      "cancelled": true,
      "error": true,
      "provisional": true,
      "wake": true
    },
    "desktop_control": true,
    "ending_pause": {
      "paste": 0.7,
      "submit": 2.5,
      "task": 2.5
    },
    "endings": {
      "cancel": "cancel",
      "paste": "paste",
      "scratch": "scratch",
      "submit": "submit",
      "task": "task",
      "write": "write"
    },
    "gnome_paste": true,
    "history": {
      "enabled": false,
      "limit": 1
    },
    "keys": [
      {
        "action": "dictate",
        "key": "F11",
        "mode": "hold"
      },
      {
        "action": "dictate",
        "key": "F11",
        "mode": "toggle"
      },
      {
        "action": "dictate",
        "key": "F11",
        "mode": "start"
      },
      {
        "action": "dictate",
        "key": "F11",
        "mode": "stop"
      },
      {
        "action": "write",
        "key": "F11",
        "mode": "hold"
      },
      {
        "action": "write",
        "key": "F11",
        "mode": "toggle"
      },
      {
        "action": "write",
        "key": "F11",
        "mode": "start"
      },
      {
        "action": "write",
        "key": "F11",
        "mode": "stop"
      },
      {
        "action": "audio",
        "key": "F11",
        "mode": "hold"
      },
      {
        "action": "paste_last",
        "key": "F11",
        "mode": "start"
      }
    ],
    "look": "neon",
    "microphone": "",
    "overlay": {
      "draft": true,
      "show": true
    },
    "recordings": {
      "audio": true,
      "metrics": true,
      "text": true
    },
    "scripts": [
      {
        "action": "open_url",
        "destination": "https://example.com/",
        "label": "text",
        "phrase": "text"
      },
      {
        "action": "focus_app",
        "destination": "app",
        "label": "text",
        "phrase": "text"
      }
    ],
    "stt": {
      "entries": [
        {
          "active": true,
          "id": "0",
          "kind": "on_device",
          "model": "nemotron_160ms",
          "name": "0"
        },
        {
          "active": false,
          "address": "ws://localhost",
          "has_key": false,
          "id": "1",
          "kind": "realtime",
          "model": "text",
          "name": "1"
        },
        {
          "active": false,
          "address": "http://localhost",
          "has_key": false,
          "id": "2",
          "kind": "open_ai",
          "language": "",
          "model": "text",
          "name": "2",
          "request": "transcriptions"
        },
        {
          "active": false,
          "address": "http://localhost",
          "has_key": false,
          "id": "3",
          "kind": "open_ai",
          "language": "",
          "model": "text",
          "name": "3",
          "request": "chat"
        }
      ],
      "learn_from_corrections": true,
      "phrases": [
        "text"
      ],
      "replacements": [
        {
          "heard": "text",
          "written": "text"
        }
      ]
    },
    "update_channel": "development",
    "wake": {
      "capture": {
        "model": "hey_thalvi",
        "threshold": 0.699999988079071
      },
      "enabled": false
    },
    "writing": {
      "has_key": false,
      "local": true,
      "numbers_as_digits": true,
      "prompt": "You write text for the user from words they dictated. Their message is what they said. If it asks for a kind of text, such as an email or a message, or for a tone or wording, write that. Otherwise write what they meant as clear, correct text, keeping their own wording and meaning. Write in the language they spoke. Use only what they said: keep every fact, name and number, and add no sentences, offers, promises or commitments and no names or details they did not give. Never write placeholders such as [Name]: leave out a greeting or sign-off name you do not have. Reply with the finished text only, with line breaks only where the text needs them, such as between the parts of an email: no quotes, no notes, no comment on the request."
    },
    "writing_default_prompt": "You write text for the user from words they dictated. Their message is what they said. If it asks for a kind of text, such as an email or a message, or for a tone or wording, write that. Otherwise write what they meant as clear, correct text, keeping their own wording and meaning. Write in the language they spoke. Use only what they said: keep every fact, name and number, and add no sentences, offers, promises or commitments and no names or details they did not give. Never write placeholders such as [Name]: leave out a greeting or sign-off name you do not have. Reply with the finished text only, with line breaks only where the text needs them, such as between the parts of an email: no quotes, no notes, no comment on the request."
  },
  {
    "apps": {
      "app": {
        "classes": [],
        "executables": [],
        "input_keys": []
      }
    },
    "audio": {
      "paste": true,
      "skip": []
    },
    "capture_limits": {
      "idle": 60,
      "max": 300
    },
    "color_scheme": "dark",
    "control_key": "F11",
    "cues": {
      "accepted": false,
      "cancelled": false,
      "error": false,
      "provisional": false,
      "wake": false
    },
    "desktop_control": false,
    "ending_pause": {
      "paste": 0.7,
      "submit": 2.5,
      "task": 2.5
    },
    "endings": {
      "cancel": "cancel",
      "paste": "paste",
      "scratch": "scratch",
      "submit": "submit",
      "task": "task",
      "write": "write"
    },
    "gnome_paste": false,
    "history": {
      "enabled": true,
      "limit": 200
    },
    "keys": [],
    "look": "holo",
    "microphone": "text",
    "overlay": {
      "draft": false,
      "show": false
    },
    "recordings": {
      "audio": false,
      "metrics": false,
      "text": false
    },
    "scripts": [
      {
        "action": "open_url",
        "destination": "https://example.com/",
        "label": "text",
        "phrase": "text"
      },
      {
        "action": "focus_app",
        "destination": "app",
        "label": "text",
        "phrase": "text"
      }
    ],
    "stt": {
      "entries": [
        {
          "active": true,
          "id": "on-device",
          "kind": "on_device",
          "model": "nemotron_160ms",
          "name": "On this computer"
        }
      ],
      "learn_from_corrections": false
    },
    "update_channel": "stable",
    "wake": {
      "capture": {
        "model": "hey_thalvi",
        "threshold": 0.699999988079071
      },
      "enabled": true
    },
    "writing": {
      "apps": [
        {
          "app": "text",
          "prompt": "text"
        },
        {
          "app": "text",
          "prompt": "text",
          "title": "text"
        }
      ],
      "chat_build": "vulkan",
      "clean_dictation": true,
      "has_key": true,
      "local": true,
      "model": "text",
      "numbers_as_digits": false,
      "openings": [
        {
          "phrase": "text",
          "prompt": "text"
        }
      ],
      "prompt": "text",
      "spoken_formatting": true,
      "spoken_symbols": true,
      "url": "http://localhost"
    },
    "writing_default_prompt": "You write text for the user from words they dictated. Their message is what they said. If it asks for a kind of text, such as an email or a message, or for a tone or wording, write that. Otherwise write what they meant as clear, correct text, keeping their own wording and meaning. Write in the language they spoke. Use only what they said: keep every fact, name and number, and add no sentences, offers, promises or commitments and no names or details they did not give. Never write placeholders such as [Name]: leave out a greeting or sign-off name you do not have. Reply with the finished text only, with line breaks only where the text needs them, such as between the parts of an email: no quotes, no notes, no comment on the request."
  },
  {
    "apps": {
      "app": {
        "classes": [
          "",
          "text"
        ],
        "executables": [
          "",
          "text"
        ],
        "input_keys": [
          "k"
        ],
        "references": "t3-pull-request"
      }
    },
    "audio": {
      "paste": false,
      "skip": [
        "text"
      ]
    },
    "capture_limits": {
      "idle": 60,
      "max": 300
    },
    "color_scheme": "system",
    "control_key": "F11",
    "cues": {
      "accepted": true,
      "cancelled": true,
      "error": true,
      "provisional": true,
      "wake": true
    },
    "desktop_control": true,
    "ending_pause": {
      "paste": 0.7,
      "submit": 2.5,
      "task": 2.5
    },
    "endings": {
      "cancel": "cancel",
      "paste": "paste",
      "scratch": "scratch",
      "submit": "submit",
      "task": "task",
      "write": "write"
    },
    "gnome_paste": true,
    "history": {
      "enabled": false,
      "limit": 1
    },
    "keys": [
      {
        "action": "dictate",
        "key": "F11",
        "mode": "hold"
      },
      {
        "action": "dictate",
        "key": "F11",
        "mode": "toggle"
      },
      {
        "action": "dictate",
        "key": "F11",
        "mode": "start"
      },
      {
        "action": "dictate",
        "key": "F11",
        "mode": "stop"
      },
      {
        "action": "write",
        "key": "F11",
        "mode": "hold"
      },
      {
        "action": "write",
        "key": "F11",
        "mode": "toggle"
      },
      {
        "action": "write",
        "key": "F11",
        "mode": "start"
      },
      {
        "action": "write",
        "key": "F11",
        "mode": "stop"
      },
      {
        "action": "audio",
        "key": "F11",
        "mode": "hold"
      },
      {
        "action": "paste_last",
        "key": "F11",
        "mode": "start"
      }
    ],
    "look": "gunmetal",
    "microphone": null,
    "overlay": {
      "draft": true,
      "show": true
    },
    "recordings": {
      "audio": true,
      "metrics": true,
      "text": true
    },
    "scripts": [
      {
        "action": "open_url",
        "destination": "https://example.com/",
        "label": "text",
        "phrase": "text"
      },
      {
        "action": "focus_app",
        "destination": "app",
        "label": "text",
        "phrase": "text"
      }
    ],
    "stt": {
      "entries": [
        {
          "active": true,
          "id": "0",
          "kind": "on_device",
          "model": "nemotron_160ms",
          "name": "0"
        },
        {
          "active": false,
          "address": "ws://localhost",
          "has_key": false,
          "id": "1",
          "kind": "realtime",
          "model": "text",
          "name": "1"
        },
        {
          "active": false,
          "address": "http://localhost",
          "has_key": false,
          "id": "2",
          "kind": "open_ai",
          "language": "",
          "model": "text",
          "name": "2",
          "request": "transcriptions"
        },
        {
          "active": false,
          "address": "http://localhost",
          "has_key": false,
          "id": "3",
          "kind": "open_ai",
          "language": "",
          "model": "text",
          "name": "3",
          "request": "chat"
        }
      ],
      "learn_from_corrections": true,
      "phrases": [
        "text"
      ],
      "replacements": [
        {
          "heard": "text",
          "written": "text"
        }
      ]
    },
    "update_channel": "development",
    "wake": {
      "capture": {
        "model": "hey_thalvi",
        "threshold": 0.699999988079071
      },
      "enabled": false
    },
    "writing": {
      "apps": [
        {
          "app": "text",
          "prompt": "text"
        },
        {
          "app": "text",
          "prompt": "text",
          "title": "text"
        }
      ],
      "chat_build": "cpu",
      "clean_dictation": true,
      "has_key": true,
      "local": true,
      "model": "text",
      "numbers_as_digits": false,
      "openings": [
        {
          "phrase": "text",
          "prompt": "text"
        }
      ],
      "prompt": "text",
      "spoken_formatting": true,
      "spoken_symbols": true,
      "style": "polished",
      "url": "http://localhost"
    },
    "writing_default_prompt": "You write text for the user from words they dictated. Their message is what they said. If it asks for a kind of text, such as an email or a message, or for a tone or wording, write that. Otherwise write what they meant as clear, correct text, keeping their own wording and meaning. Write in the language they spoke. Use only what they said: keep every fact, name and number, and add no sentences, offers, promises or commitments and no names or details they did not give. Never write placeholders such as [Name]: leave out a greeting or sign-off name you do not have. Reply with the finished text only, with line breaks only where the text needs them, such as between the parts of an email: no quotes, no notes, no comment on the request."
  },
  {
    "apps": {
      "app": {
        "classes": [],
        "executables": [],
        "input_keys": []
      }
    },
    "audio": {
      "paste": true,
      "skip": []
    },
    "capture_limits": {
      "idle": 60,
      "max": 300
    },
    "color_scheme": "light",
    "control_key": "F11",
    "cues": {
      "accepted": false,
      "cancelled": false,
      "error": false,
      "provisional": false,
      "wake": false
    },
    "desktop_control": false,
    "ending_pause": {
      "paste": 0.7,
      "submit": 2.5,
      "task": 2.5
    },
    "endings": {
      "cancel": "cancel",
      "paste": "paste",
      "scratch": "scratch",
      "submit": "submit",
      "task": "task",
      "write": "write"
    },
    "gnome_paste": false,
    "history": {
      "enabled": true,
      "limit": 200
    },
    "keys": [],
    "look": "plain",
    "microphone": "",
    "overlay": {
      "draft": false,
      "show": false
    },
    "recordings": {
      "audio": false,
      "metrics": false,
      "text": false
    },
    "scripts": [
      {
        "action": "open_url",
        "destination": "https://example.com/",
        "label": "text",
        "phrase": "text"
      },
      {
        "action": "focus_app",
        "destination": "app",
        "label": "text",
        "phrase": "text"
      }
    ],
    "stt": {
      "entries": [
        {
          "active": true,
          "id": "on-device",
          "kind": "on_device",
          "model": "nemotron_160ms",
          "name": "On this computer"
        }
      ],
      "learn_from_corrections": false
    },
    "update_channel": "stable",
    "wake": {
      "capture": {
        "model": "hey_thalvi",
        "threshold": 0.699999988079071
      },
      "enabled": true
    },
    "writing": {
      "apps": [
        {
          "app": "text",
          "prompt": "text"
        },
        {
          "app": "text",
          "prompt": "text",
          "title": "text"
        }
      ],
      "chat_build": "vulkan",
      "clean_dictation": true,
      "has_key": true,
      "local": true,
      "model": "text",
      "numbers_as_digits": false,
      "openings": [
        {
          "phrase": "text",
          "prompt": "text"
        }
      ],
      "prompt": "text",
      "spoken_formatting": true,
      "spoken_symbols": true,
      "style": "casual",
      "url": "http://localhost"
    },
    "writing_default_prompt": "You write text for the user from words they dictated. Their message is what they said. If it asks for a kind of text, such as an email or a message, or for a tone or wording, write that. Otherwise write what they meant as clear, correct text, keeping their own wording and meaning. Write in the language they spoke. Use only what they said: keep every fact, name and number, and add no sentences, offers, promises or commitments and no names or details they did not give. Never write placeholders such as [Name]: leave out a greeting or sign-off name you do not have. Reply with the finished text only, with line breaks only where the text needs them, such as between the parts of an email: no quotes, no notes, no comment on the request."
  },
  {
    "apps": {
      "app": {
        "classes": [
          "",
          "text"
        ],
        "executables": [
          "",
          "text"
        ],
        "input_keys": [
          "k"
        ],
        "references": "t3-pull-request"
      }
    },
    "audio": {
      "paste": false,
      "skip": [
        "text"
      ]
    },
    "capture_limits": {
      "idle": 60,
      "max": 300
    },
    "color_scheme": "dark",
    "control_key": "F11",
    "cues": {
      "accepted": true,
      "cancelled": true,
      "error": true,
      "provisional": true,
      "wake": true
    },
    "desktop_control": true,
    "ending_pause": {
      "paste": 0.7,
      "submit": 2.5,
      "task": 2.5
    },
    "endings": {
      "cancel": "cancel",
      "paste": "paste",
      "scratch": "scratch",
      "submit": "submit",
      "task": "task",
      "write": "write"
    },
    "gnome_paste": true,
    "history": {
      "enabled": false,
      "limit": 1
    },
    "keys": [
      {
        "action": "dictate",
        "key": "F11",
        "mode": "hold"
      },
      {
        "action": "dictate",
        "key": "F11",
        "mode": "toggle"
      },
      {
        "action": "dictate",
        "key": "F11",
        "mode": "start"
      },
      {
        "action": "dictate",
        "key": "F11",
        "mode": "stop"
      },
      {
        "action": "write",
        "key": "F11",
        "mode": "hold"
      },
      {
        "action": "write",
        "key": "F11",
        "mode": "toggle"
      },
      {
        "action": "write",
        "key": "F11",
        "mode": "start"
      },
      {
        "action": "write",
        "key": "F11",
        "mode": "stop"
      },
      {
        "action": "audio",
        "key": "F11",
        "mode": "hold"
      },
      {
        "action": "paste_last",
        "key": "F11",
        "mode": "start"
      }
    ],
    "look": "neon",
    "microphone": "text",
    "overlay": {
      "draft": true,
      "show": true
    },
    "recordings": {
      "audio": true,
      "metrics": true,
      "text": true
    },
    "scripts": [
      {
        "action": "open_url",
        "destination": "https://example.com/",
        "label": "text",
        "phrase": "text"
      },
      {
        "action": "focus_app",
        "destination": "app",
        "label": "text",
        "phrase": "text"
      }
    ],
    "stt": {
      "entries": [
        {
          "active": true,
          "id": "0",
          "kind": "on_device",
          "model": "nemotron_160ms",
          "name": "0"
        },
        {
          "active": false,
          "address": "ws://localhost",
          "has_key": false,
          "id": "1",
          "kind": "realtime",
          "model": "text",
          "name": "1"
        },
        {
          "active": false,
          "address": "http://localhost",
          "has_key": false,
          "id": "2",
          "kind": "open_ai",
          "language": "",
          "model": "text",
          "name": "2",
          "request": "transcriptions"
        },
        {
          "active": false,
          "address": "http://localhost",
          "has_key": false,
          "id": "3",
          "kind": "open_ai",
          "language": "",
          "model": "text",
          "name": "3",
          "request": "chat"
        }
      ],
      "learn_from_corrections": true,
      "phrases": [
        "text"
      ],
      "replacements": [
        {
          "heard": "text",
          "written": "text"
        }
      ]
    },
    "update_channel": "development",
    "wake": {
      "capture": {
        "model": "hey_thalvi",
        "threshold": 0.699999988079071
      },
      "enabled": false
    },
    "writing": {
      "apps": [
        {
          "app": "text",
          "prompt": "text"
        },
        {
          "app": "text",
          "prompt": "text",
          "title": "text"
        }
      ],
      "chat_build": "cpu",
      "clean_dictation": true,
      "has_key": true,
      "local": true,
      "model": "text",
      "numbers_as_digits": false,
      "openings": [
        {
          "phrase": "text",
          "prompt": "text"
        }
      ],
      "prompt": "text",
      "spoken_formatting": true,
      "spoken_symbols": true,
      "style": "notes",
      "url": "http://localhost"
    },
    "writing_default_prompt": "You write text for the user from words they dictated. Their message is what they said. If it asks for a kind of text, such as an email or a message, or for a tone or wording, write that. Otherwise write what they meant as clear, correct text, keeping their own wording and meaning. Write in the language they spoke. Use only what they said: keep every fact, name and number, and add no sentences, offers, promises or commitments and no names or details they did not give. Never write placeholders such as [Name]: leave out a greeting or sign-off name you do not have. Reply with the finished text only, with line breaks only where the text needs them, such as between the parts of an email: no quotes, no notes, no comment on the request."
  }
] satisfies Contract.Settings[];
export type SettingsMatches = Matches<Mismatch<"Settings", Contract.Settings, (typeof Settings)[number]>>;

export const SpeechModelInfo = [
  {
    "cached": false,
    "description": "",
    "fit": "keeps_up",
    "languages": [
      "en"
    ],
    "license": "",
    "name": "",
    "on_gpu": false,
    "size": 0,
    "source": "",
    "title": ""
  },
  {
    "cached": true,
    "description": "text",
    "fit": "likely_too_slow",
    "languages": [
      "en"
    ],
    "license": "text",
    "name": "text",
    "on_gpu": true,
    "size": 1,
    "source": "text",
    "title": "text"
  }
] satisfies Contract.SpeechModelInfo[];
export type SpeechModelInfoMatches = Matches<Mismatch<"SpeechModelInfo", Contract.SpeechModelInfo, (typeof SpeechModelInfo)[number]>>;

export const SpeechModelProgress = [
  {
    "causes": [],
    "message": null,
    "name": "text",
    "percent": 0,
    "status": "verifying"
  },
  {
    "causes": [],
    "message": null,
    "name": "text",
    "percent": 0,
    "status": "downloading"
  },
  {
    "causes": [],
    "message": null,
    "name": "text",
    "percent": 1,
    "status": "downloading"
  },
  {
    "causes": [],
    "message": null,
    "name": "text",
    "percent": 100,
    "status": "done"
  },
  {
    "causes": [],
    "message": "",
    "name": "text",
    "percent": 0,
    "status": "failed"
  },
  {
    "causes": [
      "",
      "text"
    ],
    "message": "text",
    "name": "text",
    "percent": 0,
    "status": "failed"
  }
] satisfies Contract.SpeechModelProgress[];
export type SpeechModelProgressMatches = Matches<Mismatch<"SpeechModelProgress", Contract.SpeechModelProgress, (typeof SpeechModelProgress)[number]>>;

export const Status = [
  {
    "state": "paused"
  },
  {
    "state": "listening"
  },
  {
    "state": "keyboardOnly"
  },
  {
    "state": "starting",
    "target": null
  },
  {
    "state": "starting",
    "target": ""
  },
  {
    "state": "starting",
    "target": "text"
  },
  {
    "state": "recordingAudio"
  },
  {
    "committed": "",
    "notice": null,
    "partial": null,
    "state": "capturing",
    "target": null
  },
  {
    "committed": "text",
    "notice": "",
    "partial": "",
    "state": "capturing",
    "target": ""
  },
  {
    "committed": "",
    "notice": "text",
    "partial": "text",
    "state": "capturing",
    "target": "text"
  },
  {
    "copies": false,
    "pauseMs": 0,
    "route": "paste",
    "state": "pending",
    "target": null,
    "text": "",
    "waitingForQuiet": false
  },
  {
    "copies": true,
    "pauseMs": 1,
    "route": "write",
    "state": "pending",
    "target": "",
    "text": "text",
    "waitingForQuiet": true
  },
  {
    "copies": false,
    "pauseMs": 0,
    "route": "submit",
    "state": "pending",
    "target": "text",
    "text": "",
    "waitingForQuiet": false
  },
  {
    "copies": true,
    "pauseMs": 1,
    "route": "task",
    "state": "pending",
    "target": null,
    "text": "text",
    "waitingForQuiet": true
  },
  {
    "copies": false,
    "pauseMs": 0,
    "route": "control",
    "state": "pending",
    "target": "",
    "text": "",
    "waitingForQuiet": false
  },
  {
    "state": "writing",
    "target": null,
    "text": ""
  },
  {
    "state": "writing",
    "target": "",
    "text": "text"
  },
  {
    "state": "writing",
    "target": "text",
    "text": ""
  },
  {
    "state": "thinking",
    "target": null
  },
  {
    "state": "thinking",
    "target": ""
  },
  {
    "state": "thinking",
    "target": "text"
  },
  {
    "again": false,
    "state": "startingChat",
    "target": null
  },
  {
    "again": true,
    "state": "startingChat",
    "target": ""
  },
  {
    "again": false,
    "state": "startingChat",
    "target": "text"
  },
  {
    "route": "paste",
    "state": "working",
    "target": null
  },
  {
    "route": "write",
    "state": "working",
    "target": ""
  },
  {
    "route": "submit",
    "state": "working",
    "target": "text"
  },
  {
    "route": "task",
    "state": "working",
    "target": null
  },
  {
    "route": "control",
    "state": "working",
    "target": ""
  },
  {
    "route": "paste",
    "state": "transcribing",
    "target": null
  },
  {
    "route": "write",
    "state": "transcribing",
    "target": ""
  },
  {
    "route": "submit",
    "state": "transcribing",
    "target": "text"
  },
  {
    "route": "task",
    "state": "transcribing",
    "target": null
  },
  {
    "route": "control",
    "state": "transcribing",
    "target": ""
  },
  {
    "route": "paste",
    "state": "finishing",
    "target": null
  },
  {
    "route": "write",
    "state": "finishing",
    "target": ""
  },
  {
    "route": "submit",
    "state": "finishing",
    "target": "text"
  },
  {
    "route": "task",
    "state": "finishing",
    "target": null
  },
  {
    "route": "control",
    "state": "finishing",
    "target": ""
  },
  {
    "state": "cleaningUp",
    "target": null
  },
  {
    "state": "cleaningUp",
    "target": ""
  },
  {
    "state": "cleaningUp",
    "target": "text"
  },
  {
    "notice": "",
    "route": "paste",
    "state": "done",
    "target": null
  },
  {
    "notice": "text",
    "route": "write",
    "state": "done",
    "target": ""
  },
  {
    "notice": "",
    "route": "submit",
    "state": "done",
    "target": "text"
  },
  {
    "notice": "text",
    "route": "task",
    "state": "done",
    "target": null
  },
  {
    "notice": "",
    "route": "control",
    "state": "done",
    "target": ""
  },
  {
    "causes": [],
    "headline": "",
    "kind": "delivery",
    "notice": "",
    "offer": null,
    "state": "failed"
  },
  {
    "causes": [
      "",
      "text"
    ],
    "headline": "text",
    "kind": "recognizer",
    "notice": "text",
    "offer": {
      "name": "",
      "title": ""
    },
    "state": "failed"
  },
  {
    "causes": [],
    "headline": "",
    "kind": "other",
    "notice": "",
    "offer": {
      "name": "text",
      "title": "text"
    },
    "state": "failed"
  },
  {
    "notice": "",
    "state": "loading"
  },
  {
    "notice": "text",
    "state": "loading"
  }
] satisfies Contract.Status[];
export type StatusMatches = Matches<Mismatch<"Status", Contract.Status, (typeof Status)[number]>>;

export const SwitchState = [
  {
    "kind": "available",
    "on": false,
    "problem": null
  },
  {
    "kind": "available",
    "on": true,
    "problem": ""
  },
  {
    "kind": "available",
    "on": false,
    "problem": "text"
  },
  {
    "kind": "unavailable",
    "line": null,
    "reason": ""
  },
  {
    "kind": "unavailable",
    "line": "",
    "reason": "text"
  },
  {
    "kind": "unavailable",
    "line": "text",
    "reason": ""
  }
] satisfies Contract.SwitchState[];
export type SwitchStateMatches = Matches<Mismatch<"SwitchState", Contract.SwitchState, (typeof SwitchState)[number]>>;

export const UpdateState = [
  {
    "notes": null,
    "notice": null,
    "phase": {
      "state": "idle"
    }
  },
  {
    "notes": "",
    "notice": "",
    "phase": {
      "state": "checking"
    }
  },
  {
    "notes": "text",
    "notice": "text",
    "phase": {
      "state": "upToDate"
    }
  },
  {
    "notes": null,
    "notice": null,
    "phase": {
      "percent": null,
      "state": "downloading",
      "version": ""
    }
  },
  {
    "notes": "",
    "notice": "",
    "phase": {
      "percent": 0,
      "state": "downloading",
      "version": "text"
    }
  },
  {
    "notes": "text",
    "notice": "text",
    "phase": {
      "percent": 1,
      "state": "downloading",
      "version": ""
    }
  },
  {
    "notes": null,
    "notice": null,
    "phase": {
      "state": "ready",
      "version": ""
    }
  },
  {
    "notes": "",
    "notice": "",
    "phase": {
      "state": "ready",
      "version": "text"
    }
  },
  {
    "notes": "text",
    "notice": "text",
    "phase": {
      "state": "installing",
      "version": ""
    }
  },
  {
    "notes": null,
    "notice": null,
    "phase": {
      "state": "installing",
      "version": "text"
    }
  },
  {
    "notes": "",
    "notice": "",
    "phase": {
      "message": "",
      "state": "failed"
    }
  },
  {
    "notes": "text",
    "notice": "text",
    "phase": {
      "message": "text",
      "state": "failed"
    }
  },
  {
    "notes": null,
    "notice": null,
    "phase": {
      "message": "",
      "state": "unsupported"
    }
  },
  {
    "notes": "",
    "notice": "",
    "phase": {
      "message": "text",
      "state": "unsupported"
    }
  }
] satisfies Contract.UpdateState[];
export type UpdateStateMatches = Matches<Mismatch<"UpdateState", Contract.UpdateState, (typeof UpdateState)[number]>>;

export const WakeModelInfo = [
  {
    "cached": false,
    "name": "",
    "size": 0,
    "threshold": 0.0,
    "title": ""
  },
  {
    "cached": true,
    "name": "text",
    "size": 1,
    "threshold": 0.5,
    "title": "text"
  }
] satisfies Contract.WakeModelInfo[];
export type WakeModelInfoMatches = Matches<Mismatch<"WakeModelInfo", Contract.WakeModelInfo, (typeof WakeModelInfo)[number]>>;
