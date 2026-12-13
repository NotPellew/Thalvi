# Submit and destination

Submit shows the final words and destination before pasting and pressing Enter.
Use two disposable windows so a focus change cannot hide a misdelivery.

Spec: `.github/scripts/e2e-linux` (Hyprland, `e2e/hyprland/endings`) covers the preview, Enter only after the pause, and speech during the pause. Two destinations and a closed window remain manual.

## Sub-features

- `submit-preview` the final text, app and countdown stay visible long enough to cancel.
- `submit-cancel` a cancelled preview sends no bytes and preserves the clipboard.
- `submit-target` one Enter goes to the original window, even after focus moves.
  Losing that window leaves the text available for recovery.

## How to get to it (user POV)

**Paste & actions → Ending phrases**. Say **Submit** after dictating. Watch
the countdown, or use **Cancel capture** before it runs out. The pause is the
confirmation window. There is no agent command to approve sending.

## Driving it with the rig

Preconditions: [disposable targets](README.md#disposable-targets) and a verified
Paste. Reuse that clip by changing its ending action only inside the offline run.

```sh
$H ctl "$R" settings set '{"endings":{"finish dictation":"submit"},"ending_pause":{"submit":3.0}}'
```

For each case, wait for readiness, focus **victim**, seed a fresh clipboard
marker and record the two file lengths and metric counts. Run the following in
one shell with `case_name` set to `cancel`, `stay`, `move` or `close`, in that
order. Run the two optional repeats below before **close**. If the preview wait fails, cancel and fail the case.

```sh
$H ctl "$R" feed "$WAV" >"$R/out/$case_name.reply" & feed=$!
if timeout 21 bash -c 'until "$1" ctl "$2" state | grep -q "\"awaiting_confirmation\":true"; do :; done' _ "$H" "$R"; then
  $H shot "$R" "$case_name"
  case "$case_name" in
    cancel) $H ctl "$R" cancel ;;
    stay)   : ;;
    move)   $H hypr "$R" dispatch focuswindow 'title:^other$'
            $H hypr "$R" activewindow ;;
    close)  $H hypr "$R" dispatch closewindow 'title:^victim$' ;;
  esac
else
  $H ctl "$R" cancel
  wait "$feed" || true
  echo 'FAIL missing preview' >&2
  exit 1
fi
wait "$feed" || cat "$R/out/$case_name.reply"
```

Verify the intervening focus or close took effect **during** the countdown.
Wait up to 10 s for a fresh outcome and settled state. Check both byte deltas.

| Case | Expected proof |
|---|---|
| cancel | `took_effect: true` for Cancel, `desktop_capture_flow` cancelled, listening again, no new deliver call, both files and marker unchanged. |
| stay, move | One successful Submit flow, one successful deliver. Only victim gains the full preview sentence followed by exactly one carriage return (`0d`). Check [clipboard restoration](clipboard.md). |
| close | The original window is gone. **Nothing was pasted** appears, neither file grows and the clipboard holds the exact sentence without Enter. |

Before **close**, repeat Cancel with `{"overlay":{"show":false}}`. The final Submit preview
must still appear. For transformed text repeat with [cleanup](writing.md).
Restore the original settings or tear the run down.

## Layout and timing

At 1920×1080 check the top-centre countdown, **foot**, the complete sentence
and the separate **submit** badge. No clipped words or overlap. On 2026-12-12
feed start to a frame showing the preview took 6.58, 6.67 and 6.69 s with the
Ryan clip on CPU. Limit 21 s. Fail on missing or truncated preview, error
overlay or delivery before confirmation. Smaller displays are unmeasured.

## Gotchas

- The final text excludes the ending badge. Check the picture as well as
  `awaiting_confirmation`. A partial transcript is insufficient.
- Cancelling can interrupt the file feed. An interrupted feed alone proves
  nothing about delivery. An accepted capture can still fail at the window.
- Hyprland can refocus the original window. **foot** identifies both windows.
  Only their byte logs distinguish them. Keep these expectations on Hyprland.
