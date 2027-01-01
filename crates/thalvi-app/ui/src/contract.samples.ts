// Written by crates/thalvi-app/src/samples.rs: UPDATE_SAMPLES=1 cargo test -p thalvi-app samples

import type * as Contract from "./contract.ts";

export const HistoryEntry = [
  {
    "id": 0,
    "timestamp_ms": 0,
    "text": "",
    "target": null,
    "outcome": "accepted"
  },
  {
    "id": 1,
    "timestamp_ms": 1,
    "text": "text",
    "target": "",
    "route": "paste",
    "outcome": "cancelled",
    "cleanup": "",
    "corrected": "",
    "length_stop": true,
    "dictation": "2026-12-27/04-21-00"
  },
  {
    "id": 0,
    "timestamp_ms": 0,
    "text": "",
    "target": "text",
    "route": "write",
    "outcome": "failed",
    "cleanup": "text",
    "corrected": "text"
  },
  {
    "id": 1,
    "timestamp_ms": 1,
    "text": "text",
    "target": null,
    "route": "submit",
    "outcome": "accepted",
    "length_stop": true,
    "dictation": "2026-12-27/04-21-00"
  },
  {
    "id": 0,
    "timestamp_ms": 0,
    "text": "",
    "target": "",
    "route": "task",
    "outcome": "cancelled",
    "cleanup": "",
    "corrected": ""
  },
  {
    "id": 1,
    "timestamp_ms": 1,
    "text": "text",
    "target": "text",
    "route": "control",
    "outcome": "failed",
    "cleanup": "text",
    "corrected": "text",
    "length_stop": true,
    "dictation": "2026-12-27/04-21-00"
  }
] satisfies Contract.HistoryEntry[];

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

export const KeyGrant = [
  {
    "kind": "not_set_up"
  },
  {
    "kind": "asking"
  },
  {
    "kind": "granted",
    "triggers": []
  },
  {
    "kind": "granted",
    "triggers": [
      null,
      "",
      "text"
    ]
  },
  {
    "kind": "failed",
    "reason": ""
  },
  {
    "kind": "failed",
    "reason": "text"
  }
] satisfies Contract.KeyGrant[];
