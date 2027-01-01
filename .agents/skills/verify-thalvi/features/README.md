# Thalvi verification map

Start with Build, Launch and Doctor in [the desktop guide](../desktop.md).
These journeys use its sandboxed Hyprland session.

## Baseline preconditions

- `H=.agents/skills/verify-thalvi/scripts/thalvi-desktop-rig`, run from the
  repository root, and `R` is a run this task started with `$H up`.
- The app is this task's build, started with `app-start ... --hosted` and a
  config with on-device Nemotron and `"recordings":{"metrics":true,"text":true,"audio":false}`.
- The model files a start needs are copied in (desktop.md, Launch), so nothing
  downloads unless the recipe says so.
- `MET=$R/home/.local/share/thalvi/recordings/metrics.jsonl`.
- Never drive an app or compositor this task did not start.

## Driving conventions

- Settings has no pointer: `$H sh $R wtype -k Tab` moves focus, `Return`
  activates, `space` flips a switch, `Down` changes a drop-down. Focus Settings
  first with `$H hypr $R dispatch focuswindow "title:^Thalvi settings\$"`.
- Take a screenshot (`$H shot $R NAME`) after each key and read the focus ring
  before the next one. Use the focused label to decide when to stop.
- Wait for an observable event (a metric line, `ctl state`, a changed frame)
  under `timeout`, never a fixed sleep.
- Time a wait with `$H burst $R NAME N 0.03` started right after the action,
  stamped with `$EPOCHREALTIME` before it; compare each frame's crop with a
  frame taken before the action.

## Disposable targets

For Submit, Writing, History and Clipboard, start a fresh `--offline --mic`
Hyprland run with the baseline models. Use only synthetic text and audio.
Make the [dictation clip](dictation.md) with **Please book the green room for
Tuesday afternoon.** as the sentence. Set `WAV` to its absolute path. First
prove a plain Paste produces that exact sentence, including the period.

Create these two recording windows once per run, before the baseline Paste. Both use foot, so the app
name alone cannot tell you which one got the text. Never target a real shell,
chat or recipient.

```sh
$H victim "$R"
$H hypr "$R" dispatch exec "foot -T other sh -c 'stty raw -echo; exec cat >> /tmp/out/other.txt'"
$H hypr "$R" clients
$H hypr "$R" dispatch focuswindow 'title:^victim$'
$H hypr "$R" activewindow
```

Wait for both titles, then verify the active title before every feed. Note the
byte lengths of `$R/out/typed.txt` (victim) and `$R/out/other.txt`. Compare
**all** the bytes added by each capture, including line endings, with
`tail -c +$((old+1)) "$file" | od -c`. Do not run `victim` again, it truncates
the evidence. For clipboard checks use `$H hypr "$R" dispatch exec 'wl-copy marker'`
and verify with `$H sh "$R" wl-paste -n` inside the same run.

After a settings patch, wait for `ctl state` to show `listening`, recognizer
`ready`, and `feeding: false`. Use a 20 s deadline. A successful feed reply
only means that the file ended. Wait for the new outcome, the target bytes
and any expected restore before starting another case. After an unexpected
failure run [Doctor](../desktop.md#doctor) and preserve the failed attempt.

## Proof and skip reporting

- Pair each action with its result: screenshot, `ctl` reply, metric line, or
  `$R/out/typed.txt`.
- A settings change is proven by the screen, `ctl settings get` and the run's
  own `$R/home/.config/thalvi/desktop.json`, then again after a restart.
- Report a step that could not run with the command and the missing
  precondition; never report it as covered by another path.

## Layout checks

The real window (WebKitGTK) exposes no DOM, so boxes are measured in Chromium
with the UI's fake backend. On Linux, `try-app look` reads the real controls over AT-SPI.

```sh
.agents/skills/verify-thalvi/scripts/settings-boxes PAGE 400x680,780x680,1280x900 OUT.json ROLE=NAME...
```

It needs `npm ci` in `crates/thalvi-app/ui` and the headless shell
(`npm exec --prefix crates/thalvi-app/ui -- playwright-core install --only-shell chromium`).
Each element is scrolled into view vertically only; it must be visible,
unoccluded and wholly inside the window, its painted text (a field's value or
placeholder, a picker's chosen option) must fit its usable content box, and no
two listed elements may overlap. Exit 1 names each failure. `PAGE>BUTTON` clicks that button after
opening the page (a form: `Providers>Add a speech server`), and
`LOOK=plain`, `LOOK=gunmetal`, `LOOK=holo` or `LOOK=neon` picks the look. Then check the same page in the real
window at 400×680 by screenshot (desktop.md, Drive: Window size). Chromium
loads each size fresh, but the real window can keep a layout from its previous
width: also open the page or form wide and shrink the window to the narrow size.
400×680 is the narrowest size the guides use; 780×680 is the window's opening
size; nothing sets a minimum.

## Feature entry contract

Each file: an H1 and one paragraph, a `Spec:` line, then `Sub-features`,
`How to get to it (user POV)`, `Driving it with the rig` (starting with
`Preconditions:`), `Layout and timing` where something is visible, and
`Gotchas`. Keep implementation details out; name user paths, commands and proof.

## Features

- [Settings](settings.md): open, keyboard navigation, autosave with **Applied.**, persistence across restarts.
- [Dictation](dictation.md): wake word or file feed, recognition, spoken ending, delivery into the focused window, and marking a server-cut transcript with `lengthStop`.
- [Listening controls](controls.md): pause, resume, toggle, hold, GNOME's keys, cancel and the overlay that shows them.
- [Recognition](recognition.md): Speech & spelling, Providers and what a capture does when one is unreachable or reports an error in its stream.
- [Model downloads](downloads.md): the wake model Download button, its notices, failure and success through the proxy.
- [Submit](submit.md) checks the preview, cancellation and Enter in the right window.
- [History & privacy](history.md) checks recovery, including the words before cleanup, retention, deletion, diagnostic files and the **Cut short** history badge.
- [Writing & formatting](writing.md) checks replacements, spoken commands, prompts and cleanup.
- [Clipboard](clipboard.md) checks restoration, newer copies and the lifetime of a copied WAV.
- [Try app](try-app.md): drive Settings and feed a WAV on an isolated Linux desktop.
