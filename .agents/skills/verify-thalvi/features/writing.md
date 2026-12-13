# Writing and formatting

Check what actually arrives in the target after a correction, spoken command,
rewrite or cleanup. Use different canned replies to identify the selected rule.

Spec: `.github/scripts/e2e-linux` (Hyprland, `e2e/hyprland/endings`) covers the write key and **Write that out** against a loopback model. Prompt selection and cleanup failure remain manual.

## Sub-features

- `writing-local` replacements, line breaks, punctuation and numbers.
- `writing-rules` default, app and opening prompts.
- `writing-cleanup` preview the cleaned text and recover from a failed model call.

## How to get to it (user POV)

**Speech & spelling → Replacements** corrects recognized words.
**Writing & formatting** holds **Spoken formatting setup**, **Clean up
dictation**, **Edit writing prompt**, **App styles** and **Opening phrase
prompts**. **Writing model setup** opens **Providers**. End with **Write that
out** for an explicit rewrite.

## Driving it with the rig

Preconditions: [disposable targets](README.md#disposable-targets), default
**As said**, no saved credentials. Use only the sandbox's loopback interface. Pass each settings patch to
`$H ctl "$R" settings set` as one JSON object.

### Local changes

- Set `stt.replacements` via `ctl settings set` to
  `[{"heard":"green","written":"yellow"},{"heard":"green room","written":"Office Fifteen"},{"heard":"Office","written":"Studio"}]`.
  Paste the baseline clip. Expect **Please book the Office Fifteen for
  Tuesday afternoon.** The longer phrase wins and its replacement survives
  both the Office rule and number formatting. Clear the array.
- Enable the three switches on **Spoken formatting**. Substitute **Red comma
  green new line fifteen chairs.** in the clip (Ryan, length scale 1.15 for
  this sentence). On foot expect **Copied — paste the lines yourself** and
  unchanged targets. Compare `wl-paste -n` with `printf 'Red, green\n15 chairs'`
  byte for byte. Check what was recognized if the phrase differs. Restore
  the two spoken-command switches to off. Leave numbers on.

### Offline writing

Start [the fixture](../scripts/writing-fixture.py) via Hyprland so it shares
the app's offline network. Wait up to 5 s for `ready` in `$R/out/writing.log`.

```sh
cp .agents/skills/verify-thalvi/scripts/writing-fixture.py "$R/home/"
$H hypr "$R" dispatch exec 'python3 /home/rig/writing-fixture.py > /tmp/out/writing.log 2>&1'
$H ctl "$R" settings set '{"writing":{"url":"http://127.0.0.1:18082/v1","model":"fixture","prompt":"Default rule","apps":[{"app":"foot","title":"victim","prompt":"Window rule"}]},"endings":{"finish dictation":"write"}}'
```

Feed the original clip once per row. Check one new POST, its rule in the log
and the exact target delta. The other file must stay unchanged. No Enter.

| Focus and change | Rule | Text |
|---|---|---|
| victim | Window rule | Window reply. |
| other | Default rule | Default reply. |
| victim, add the two openings below | Opening rule | Opening reply. |

```sh
$H ctl "$R" settings set '{"writing":{"openings":[{"phrase":"please","prompt":"Default rule"},{"phrase":"please book","prompt":"Opening rule"}]}}'
```

1. Set `writing.model` to `fail` and repeat the explicit Write. Check a 503,
   **Writing model failed**, no target growth and the raw sentence on the
   clipboard. Check the failed entry in history. If still failed, run Doctor,
   pause and resume before the next case.
2. Set `{"endings":{"finish dictation":"paste"},"writing":{"clean_dictation":true}}`.
   With the same 503, **Cleanup** now falls back to pasting the original
   sentence once. History records the reason alongside the accepted text.
3. Switch back to model `fixture` with cleanup still on. Repeat
   [Submit](submit.md) with **Cleanup**. Both the preview and the bytes
   before Enter must say **Book the green room for Tuesday afternoon.**
   Cancel a separate preview and check both files remain unchanged.

## Layout and timing

Use [all three sizes](README.md#layout-checks) on **Writing & formatting**
with `button=Writing model setup`, `combobox=Dictation style`, `switch=Clean up dictation`
and `button=Spoken formatting setup`. On **Spoken formatting** check switches
**Spoken formatting**, **Spoken punctuation & symbols** and **Write numbers as digits**.
Check prompt expansion and the app and title fields in the real window.
Use [Settings](settings.md) for saves. On 2026-12-12 the Ryan clip took
7.16, 7.17 and 7.16 s from feed start to Window reply in the target. Limit
25 s. A writing error, unexpected fallback or second request fails this path.

## Gotchas

- HTTP 400 means the synthetic request did not match the fixture. Verify
  the recognized sentence and rule. Only the `fail` model should return 503.
- The recorded time includes speech. The fixture establishes routing and
  recovery only. Real model latency and output quality remain unmeasured.
- Keep the rig offline. [Teardown](../desktop.md#teardown) stops the fixture.
