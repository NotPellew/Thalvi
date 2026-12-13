# Clipboard and temporary audio

A successful paste should give back the previous clipboard unless the user
copied something newer. Record audio pastes or copies a temporary file.

Spec: none — package paste checks do not race a newer copy or inspect expired WAV files.

## Sub-features

- `clipboard-restore` restore the previous text after a successful paste.
- `clipboard-newer` leave a later copy alone.
- `clipboard-audio` check the WAV contents, cancellation, expiry, quit and startup cleanup.

## How to get to it (user POV)

Copy text, dictate into an editor and paste again. For a recording, hold the
**Record audio** key (F10 on Hyprland by default) while speaking and release.
With **Paste recordings** off, paste the file manually within five minutes.

## Driving it with the rig

Preconditions: [disposable targets](README.md#disposable-targets), `wl-clipboard`,
`ffmpeg` and a synthetic microphone. Keep metrics on and diagnostic audio off.

1. Seed a marker. Run a [Paste](dictation.md). Wait for a **new**
   `desktop_clipboard_restore` with `outcome: restored` after successful
   delivery. Verify the target sentence and read back the original marker.
2. Seed a different marker. Start `$H ctl "$R" feed "$WAV"` in the
   background. As soon as the first new byte arrives, copy **newer**.
   Start the watcher with the feed. A manual reaction can miss the window.

```sh
file=$R/out/typed.txt
old=$(stat -c%s "$file")
$H ctl "$R" feed "$WAV" >"$R/out/newer.reply" & feed=$!
timeout 20 bash -c 'until [ "$(stat -c%s "$1")" -gt "$2" ]; do :; done' _ "$file" "$old" &&
  $H hypr "$R" dispatch exec 'wl-copy newer'
wait "$feed"
```

Check for `outcome: newer` and read back **newer** after that event. A
`restored` event before the copy means the race was missed. A restore after
the new value was observed is a failure.

3. Follow [Record audio](controls.md#record-audio). For the tone use
   `ffmpeg -f lavfi -i sine=frequency=530:duration=1 -af apad=pad_dur=1.5 -ar 16000 -ac 1 "$TONE"`
   with a fresh scratch WAV path. Read the `text/uri-list` offer, strip CRLF
   and find its basename in `$R/rt/thalvi/clipboard`. Check mono 16 kHz PCM16,
   about one second of 530 Hz sound, and no new text or history. After a
   second hold, cancel and release. Compare the entire URI and file list.
4. Keep the app alive. Track that specific WAV from creation to deletion
   (five minutes, 310 s observation deadline). Verify it remains readable
   before expiry. Make a fresh copy and quit before expiry. Check removal
   before tearing down the sandbox.
5. With the app stopped, simulate an interrupted write in that same private
   directory. Copy the tone to `Thalvi-0123012301230123.wav`, its `.wav.tmp`
   sibling, and `unrelated.wav`. Age all three with `touch -d '6 minutes ago'`.
   Add a fresh `Thalvi-3210321032103210.wav`. Restart without replacing config.
   Only the two old Thalvi files should disappear. This checks startup cleanup,
   separate from the live timer.

## Layout and timing

At 1920×1080 with live drafts off, check the jade waveform, **Recording audio** and, after release,
**Audio copied · Ctrl+V to paste within 5 min** without overlap or clipping.
On 2026-12-12 press to recording frame took 121, 93 and 119 ms, release to
copied frame 90, 110 and 101 ms. Limit 450 ms each. Fail on error or stale URI.
Delivery to restore took 503, 503 and 502 ms by metric timestamps. Limit 2 s.

## Gotchas

- The microphone queue can still have buffered samples at `played`. Without
  trailing silence, two of three captures lost part of the tone. Inspect
  the sound interval, not just total file length or a nonempty header.
- Clipboard bytes, file lifetime and successful import into an offline
  composer are distinct checks. A stale URI can outlive the file.
