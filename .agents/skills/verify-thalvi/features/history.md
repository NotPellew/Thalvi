# History and privacy

Separate the editable last dictation, saved history and diagnostic files.
Turning off one of them must not silently erase the others.

Spec: none — the package checks do not drive draft recovery, deletion and restart together.

## Sub-features

- `history-recover` edit, copy, reset the last text, or put the words from
  before dictation cleanup back into it without sending it.
- `history-retain` enforce the entry limit and keep earlier rows when saving stops.
- `history-delete` confirm removal of one dictation with its draft and
  recordings, from either place, or of the entire log.
- `history-recordings` control metrics, diagnostic text and audio independently of history.
- `history-cut-short` a transcript a speech server cut short keeps a **Cut short** badge, while the overlay says so after the paste.

## How to get to it (user POV)

Open **Settings → History & privacy**. **Last dictation** holds the latest
draft. **Recent dictations** lists saved entries newest first. Diagnostic
recordings have their own switches below the list.

## Driving it with the rig

Preconditions: [disposable targets](README.md#disposable-targets). Use a
fresh private home. Let `D=$R/home/.local/share/thalvi`. Keep evidence outside
the run and inspect only this run's synthetic data.

1. With **Keep a history** on, make three captures, including a
   [cancelled final preview](submit.md). Compare outcomes, text, target and
   IDs in `$D/history.json` against the UI. Match by ID and time, since two
   rows can have identical words. The file is oldest first.
2. Set **Entries to keep** to 2. Only the newest two IDs survive. Try
   `$H ctl "$R" settings set '{"history":{"limit":0}}'`. Expect rejection,
   unchanged rows and 2 in both the saved and running settings.
3. Enable **Metrics**, **Text** and **Audio recording** for a synthetic
   capture. Check for new metrics and the capture's `text.txt`, `speech.wav`
   and `wake.wav` below `$D/recordings`. Record the paths and sizes and
   preserve the two history entries.
4. Turn off all three switches and **Keep a history**. Once applied, feed a
   different sentence and check the target bytes. Nothing in the recordings
   inventory grows and the history file is byte-identical. The new text
   still appears in **Last dictation**. There is no new metric to wait for.
5. Edit that draft to **Draft 1**. Neither target nor clipboard changes.
   Activate **Copy text**, read the exact clipboard bytes, then **Reset to
   original**. The original draft returns. Saved history stays unchanged.
6. On the newest row select **Delete**. Check **Keep** has focus. Confirm
   **Yes, delete** and verify just that ID and its recordings folder (the
   entry's `dictation`) disappear. Feed one more capture with **Keep a history**
   and the recordings on, then **Delete** it under **Last dictation**: its row
   and folder go too. Select **Clear history**
   and accept the default **Keep history** first. Reopen and choose **Yes,
   clear history**. Expect **Nothing has been kept yet.**, no history file,
   no folder of a deleted entry, and unchanged metrics.
7. [Restart without replacing the config](settings.md). Check the empty list,
   **Nothing to recover yet**, limit 2 and all four switches off. Compare
   `.settings | {history,recordings}` from `ctl settings get` with
   `{history,recordings}` from the run's `desktop.json` using `jq`.
8. Start the [writing fixture](writing.md#offline-writing) with `--reply "The blue umbrella, cleaned."`,
   enable `clean_dictation` as in [Writing](writing.md#offline-writing), and
   feed the [dictation clip](dictation.md). Open **History & privacy**:
   **Last dictation** starts with **The blue umbrella, cleaned.** and shows
   `Before cleanup: The blue umbrella` above **Use before cleanup**. Selecting
   **Use before cleanup** puts **The blue umbrella** into the editor without
   changing the target or asking the model again, and **Reset to original**
   restores **The blue umbrella, cleaned.** Without cleanup, or when cleanup
   returns the same words, neither the line nor the button appears.

### A cut-short transcript

A loopback `open_ai` transcriptions entry whose reply is rewritten between dictations. Step 4 also needs
a debug build from before the badge, such as `main` at `7f387da4`.

1. Answer the first upload with `{"text":"And then the next line.","lengthStop":true}` and dictate it with a hold capture. The victim receives the text; the overlay shows **Pasted into foot. Delivered. Cut short: the recognizer repeated itself.** (or the route's equivalent). That entry in `$D/history.json` holds `"cleanup":"cut short"`, or its cleanup result with the mark added, such as `"cleaned; cut short"`, when [cleanup](writing.md#offline-writing) ran, and no `length_stop` key: older builds call a file with that key damaged.
2. With cleanup off, rewrite the reply to `{"text":"Plain second line."}` and repeat. The victim receives the second text, the overlay shows **Pasted into foot. Delivered.** without the cut-short note, and the new history entry has no `cleanup` key.
3. Open **Settings → History & privacy**: only the rows answered with `lengthStop` have the **Cut short** badge.
4. Roll back: `ctl quit`, `app-stop`, then `app-start` the older build on the same run without `--config`. **History & privacy** lists every row, without badges and without a damaged-file error. Dictate once more, quit, and start the new build the same way. Every row is there, the older build's included, and the same rows have the badge.

## Layout and timing

Use [the three sizes](README.md#layout-checks) on **History & privacy** with
`switch=Keep a history`, `spinbutton=Entries to keep`, `button=Clear history`,
`switch=Metrics recording`, `switch=Text recording` and `switch=Audio recording`.
On `History & privacy>Clear history` check `button=Keep history` and
`button=Yes, clear history`. In the real window check the editor, row text,
Copy and Delete, and both confirmation choices with populated data.

Use the [Settings](settings.md) open and save checks. On 2026-12-12 Return on
**Copy text** to exact clipboard readback took 49, 51 and 47 ms for three
different drafts. Limit 200 ms. A copy error or stale text fails the check.

## Gotchas

- Deleting an entry written before entries named their `dictation` leaves its
  recordings, and so does ageing out past the limit. Never exercise deletion against a developer profile.
- A cancellation before any words are available is a poor recovery fixture.
  Wait for the complete sentence in the preview before cancelling.
