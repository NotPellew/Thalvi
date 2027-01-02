# Thalvi in Blood

An experiment on the long-lived `feat/blood` branch: parts of Thalvi rebuilt in
[Blood](https://github.com/anomalyco/blood). It never merges to `main` and never ships.

## Works

- **Hold to talk:** `thalvi` streams the microphone to the active realtime server in Thalvi's settings while the key is held,
  then pastes the text if the same window is still in front, and otherwise only copies it. As with Thalvi, the 480 ms before the
  press belong to it (`source.blood`); a recording to be pasted as a file begins at the press.
- **The end of a dictation:** a server that answers the session with `"streamComplete": true` gets `{"type":"endStream"}` after the
  last audio. It sends every text that is still to come, then `{"type":"streamComplete"}`, and the text is pasted at once. Another
  server does not say whether a phrase is still to come, so Blood waits for its quiet: 250 ms after the last audio at least, and
  700 ms when no text came. The same holds when a server promised the message and does not send it (`session.blood`).
- **Wake word:** "Hey Thalvi" starts a hands-free dictation. `wake.blood` runs openWakeWord's three models in pure Blood
  (`onnx.blood` reads the files), and its scores match ONNX Runtime's to 0.00003. "Hey Mycroft" and "Hey Jarvis" work too. It
  shares Thalvi's models and downloads missing ones in the background (`models.blood`). It takes the wake word, the
  threshold and the switch from its settings. With the switch off only the keys start a dictation; the microphone stays open, as with Thalvi.
  `thalvi wake FILE.wav` prints the scores for a recording.
- **Keys:** the rows from Thalvi's settings, with Hold, Toggle, Start and Stop, and the key that pastes the last dictation again;
  without any, Alt+Z on Windows and F9 on Linux (`keys.blood`). On Windows a keyboard hook keeps them from the app in front.
  Quit Thalvi first: on Windows both would start, and on Linux F8 dictates while Thalvi has the keys. On Hyprland a bind of the
  user's own on the same key works beside Blood's and is never removed; Thalvi itself refuses such a key since #1227. On GNOME the
  user lets Blood have them once: see [GNOME](#gnome).
- **Hands-free:** a tap on a Hold key, or any other key, starts a dictation that goes on without the key. It ends with another press, or with an ending
  phrase from Thalvi's settings ("paste that") once 0.7 s of quiet follow it. "Never mind" drops everything and "scratch that"
  the sentence before it. Until something was said, holding the tapped key again dictates as usual, so a slip costs nothing.
  A tap that nothing is said after ends by itself after 5 s. Later, without new words, it stops after a minute, and only copies
  the text. The pause and limits come from the settings too.
- **Submit and tasks:** "submit" pastes and presses Enter, and "do that" runs one of the tasks in Thalvi's settings or opens a
  spoken web address. Both wait for 2.5 s of quiet and count down in the overlay. A whole dictation that names a task needs no
  ending. Words before "do that" that name no task are pasted, "do that" included.
- **Chat model:** "write that out" and the write key have the server from Thalvi's settings put the words into proper text, with
  its prompt for the app or the first words. If that fails, the words are copied. The cleanup of dictations, when it is on, gives
  up after 3 s and pastes them as said; before a "submit" it runs first, so the countdown shows what will be sent. A dictation
  key stops either and drops the text (`writing.blood`).
- **TinyASR on this computer:** Telegram's model for 73 languages (`tiny.blood`), the default where the settings choose no
  recognizer: see [Languages of TinyASR](#languages-of-tinyasr). `thalvi speech install` downloads it, 35 MB for one language; it needs no
  ONNX Runtime. It hears one language at a time, so each dictation starts in the language of the one before, and is
  heard again from its start when TinyASR's language model says that it is another of the chosen ones. That takes 1 s of speech. It can
  change again, and no text is final, until there are 3 s of speech, or 5 s when the odds are unclear; pauses do not count. A single word with
  doubtful odds stays in the language before. With one chosen language nothing has to be found out, and text is final at once.
  The time it takes to hear the start again does not count as being behind. The final
  text comes from a full pass over each sentence, which favours the word list: of more than 32 words, those it finds rarest.
  Such a pass takes a second or two on a fully busy laptop, where 3 of 20 dictations of 15 to 19 s ended with "can't keep up".
  Without AVX (older than 2011) it says so. The library is built from a pinned commit (`tinyasr/`) and lies beside `thalvi`.
  On an i7-10510U, in three runs or more with a synthetic voice, for 15.1 s of English in sentences
  with pauses:

  | | TinyASR | Nemotron Streaming |
  | --- | --- | --- |
  | First text | 0.38–0.41 s | 0.76 s |
  | From the end to the last words | 0.1–0.3 s; 0.8–2.1 s for 16 s without pauses | 1.0–2.0 s |
  | Processor time, with loading | 8 s | 56–61 s |
  | Most memory | 81 MB, with two languages 138 MB, with four 255 MB | 754 MB |

  The last pass covers everything since the last pause, so TinyASR's last words come soon after a short last sentence and later
  after long speech without pauses. For 18.7 s of German in sentences they took 0.4–1.2 s.
  Known limit: a short first word before a pause sometimes comes out twice ("Also Also."). That is the library's doing, where it
  ends a sentence.

- **Where TinyASR is chosen:** once Blood uses TinyASR, as its default or by choice, it stays until another model is chosen in
  Blood. A model chosen in the released Thalvi then counts only for that one; a speech server chosen there counts in both. Blood keeps
  this in `blood.json` (`choices.blood`), because the released Thalvi ignores everything under `stt`, the speech servers too, when one
  model there is unknown to it, and its next save drops them. An entry without a model is otherwise for Nemotron in both.
  Where nobody chose a recognizer, Blood downloads TinyASR in the background when it starts, and the tray shows how far that is. Who
  has Nemotron from when that was the default goes on with it until then. Without the network it tries again every minute,
  and after a download that broke off or stood still for a minute it waits longer each time, up to an hour. `blood.json` notes the default at once,
  as still to come, so what Thalvi writes into the settings meanwhile does not count as a choice.
  A setting under `stt` that cannot be used has Blood run TinyASR meanwhile, but that is not noted as a choice.
- **`thalvi speech FILE.wav`** prints what the speech model in the settings hears in a recording, played at its own speed
  (`overheard.blood`), and when each part came. It needs no keys, microphone or clipboard.
- **Other speech models on this computer:** Nemotron Streaming, Nemotron Unified and Parakeet TDT v3, with Thalvi's
  words (`local.blood`, `hearing.blood`). `thalvi speech install` downloads the chosen one and Microsoft's ONNX Runtime 1.31.0. A
  folder with a model of the same kinds works too, as in Thalvi; for it the command gets only ONNX Runtime. It needs
  a fast processor. On Linux, a 9800X3D works 0.35 s (Nemotron) to 0.55 s (Unified) for each second of speech, and Blood uses
  about 0.8 GB with a model loaded. An i7-10510U keeps up with Nemotron while
  little else runs. When the computer falls three seconds behind, the message and the tray offer a lighter model
  (`SpeechModel.lighter` in `models.blood`) until a dictation works; choosing it in the tray downloads it and changes the recognizer in use.
  That is TinyASR, also for Parakeet, with a note on the languages that it hears; taking it counts as choosing it in Blood. Without
  AVX it is Parakeet for the Nemotron models. For TinyASR itself, Whisper and a folder of the user's own there is none.
- **Nemotron Unified on a graphics card**, by Thalvi's rules: a card of its own, or AMD's Strix Halo, with 16-bit floats
  (`devices.blood`; `onnx/vulkan.c` looks for one). `thalvi speech install` and the settings window then fetch Thalvi's files for it,
  1.29 GB, and Microsoft's WebGPU plugin for the same ONNX Runtime (18 MB on Windows, 7 MB on Linux) from PyPI. If it does not start there, or
  would leave arithmetic to the processor, the model runs on the processor and the settings say why. A note beside the models then has the
  next download bring the files for the processor too; each load still tries the card first.
- **Whisper Turbo**, on the processor or through Vulkan (`whisper.blood`), experimental as in Thalvi. It runs in Thalvi's own build of whisper.cpp's server,
  which Blood starts with Thalvi's arguments and time limits on a loopback port that Blood opens and keeps, so no other program can get a recording through it
  (`win/serve_win.c`, `linux/serve_linux.c`). Requests from web pages are refused. The helper ends when the model is switched or unloaded, and with Blood, also when that
  crashes. One that ended by itself is started again for the next dictation. While the settings name Whisper and it is not downloaded, a notice says so, and
  TinyASR hears where it is there. It is not downloaded for that: who names Whisper has chosen. A dictation is kept until its end, as for the servers below, and without a voice in it nothing is transcribed. Only the Vulkan one shows words
  meanwhile. A cancel while it works restarts it. The model is 575 MB, the helper 1.2 MB (processor) or 15 MB (Vulkan) on Windows; each comes only when it is chosen.
  On an i7-10510U with UHD Graphics neither is usable: 2.1 s of speech took longer than the 22 s it may take. Nor is the processor of GitHub's
  4-core machines fast enough, so CI runs a small Whisper model in its place.
  Whether the Vulkan one keeps up is not said, because nobody has measured it on a fast card.
- **Where a speech model runs** is in the settings window and in `thalvi models`, with Thalvi's warning before a switch to one that will likely be too slow.
- **Speech servers that take uploads** (`open_ai`, OpenAI's interface or a chat model that hears): the dictation is kept until the key comes up, then sent
  as one WAV, and its words show as they arrive (`uploads.blood`, `Clip` in `hearing.blood`). After the wake word, the pause before "paste that" ends it, because
  no words tell sooner; "submit" and tasks still count down after that. Who goes on talking then takes them back, and the next
  pause has all of it written again, three times at most; after that the text is only copied. Without 240 ms of a voice nothing is sent. Cancel works while the server writes. Where Thalvi drops a dictation that got too long, this one is sent and the text copied, and one that the
  screen lock ends is kept for after the unlock.
- **Chat model on this computer:** `thalvi chat install` downloads Thalvi's llama.cpp and Qwen3 4B. When the settings choose it, it
  starts with the first use and ends with Blood (`local_chat.blood`).
- **Text rules:** replacements, spoken formatting and symbols, numbers as digits, and the style, all from Thalvi's settings
  (`rules.blood`), with the word list and replacements read from `words.json` beside `desktop.json` (`words.blood`). A replacement with an `app`, the name of an entry in `apps`, applies only in that app, by its window class on
  Linux and its program on Windows, and beats one for everywhere. The rest of a name that was said around it goes with it, so
  "Gemini four Neon" is written once (`names.blood`). There can be 1,000 replacements. Text with line breaks is only copied when a terminal is in front, unless it is submitted.
- **Audio:** the recording key pastes what was said while it was down as a WAV file, by default with Alt+X or F10. The file is
  deleted after five minutes. Terminals and the apps the settings skip get it only on the clipboard (`clips.blood`).
- **Sounds:** Thalvi's five, each with its own switch in the settings. The countdown's plays once per ending. The voice
  detectors skip the microphone while it plays and 320 ms longer, for wireless speakers and echoes (`Mute` in `cues.blood`).
  Nothing is sent before they have then heard 240 ms without a voice, so a pause before "submit" or a task that is set shorter
  than about 0.9 s takes up to 0.7 s longer. With a server that takes uploads, a "No" that is over within about 0.5 s of the start of
  the sound is not noticed.
- **History:** every dictation goes into Thalvi's own history file. When the speech server fails, the words so far are copied.
- **Paste a recent dictation:** a tap of the key for "Paste last dictation" pastes the last one. Held, it lists the newest eight on the
  overlay (`list.blood`), also when that is switched off: the arrow keys move, letting go or Enter pastes, and Escape, another window, the
  screen lock or ten seconds without a key close it. Those keys are taken from the app only meanwhile, on Hyprland by a submap.
- **Screen lock:** it ends a recording, and until the unlock nothing starts and nothing is pasted (`screen.blood`). The words so far become the
  last dictation, and the overlay says so after the unlock.
- **Memory:** with `stt.unload_after_minutes` the speech model and the chat model's server go after that time without a dictation, and the next
  one loads them again.
- **API keys** are in the Windows Credential Manager or the Secret Service, under the names Thalvi uses, and the settings file says
  `"key": "keyring"` (`secrets.blood`). A start moves the ones it finds in the file, all or none. Where there is no store they stay in the file.
  Only a start and the settings window ask to unlock the store. At a start everything else works meanwhile, and a change of the settings
  keeps the keys that were read before.
- **Control by other programs:** `thalvi state`, `toggle`, `hold-start`, `feed FILE.wav`, `settings set JSON` and the others that
  `thalvi --help` lists ask the copy that runs and print its reply, with the requests, replies and refusals of Thalvi's `agent.rs`
  (`commands.blood`, `control.blood`). `thalvi status` is a module for Waybar. Each connection carries one JSON line each way, over a
  Unix socket in `$XDG_RUNTIME_DIR` or a named pipe (`port/`, `linux/port_linux.c`, `win/port_win.c`). Only the same user gets in, and the client
  checks that the other side is that user too. The address is Blood's own and holds a number made from the data folder, so a command never
  reaches Thalvi, or a Blood that runs with other folders; Thalvi's own `thalvi` never reaches Blood. A reply holds neither keys nor what was said, except that
  the settings have the user's phrases and a failure may name what failed. `settings` and `speech-check` are answered by
  `thalvi-settings answer` (`settings/answer.blood`), which has the rules. `feed` plays a file in place of the microphone, and `cancel` ends it.
  `cancel` and `pause` drop a dictation until its text is delivered, and a press that is answered with a refusal never starts one later.
- **Cut short:** when the speech server ended a text early because it repeated itself, the overlay and the history say so.
- **Tray icon:** Thalvi's seven shapes, and a menu to pause, cancel, copy the last dictation or a report of the last error (`report.blood`, also `copy-error`), open the settings window and quit.
  Pausing closes the microphone (`tray.blood`).
- **Microphone:** the one chosen in Thalvi's settings, or the default one. When it goes away, Blood opens it again as soon as it
  is back. Only one Blood runs at a time.
- Changed settings count from the next dictation on, without a restart. Without a settings file, Thalvi's defaults count.
  They also count for each setting that cannot be used, and Blood names it once, in a box when there is no terminal (`usable` in
  `settings.blood`). The file stays as it is, so there is no backup as with Thalvi, whose next save drops such a setting. A field that only a newer
  Thalvi knows costs nothing here; Thalvi ignores the whole setting then. Of a repeated field inside a setting, the first counts.
- A dictation into a window that got one in the last five minutes starts with a space. Not after
  Enter, with or without Shift: the keyboard hook sees it on Windows, and on Hyprland a bind that leaves the key to the app. No app
  is asked what stands before the cursor, so after a click elsewhere the space is one too many, and after Enter and typed words it is missing.
- **Your corrections:** with Thalvi's switch on, the text field of a paste is read for up to five minutes. What the user made of
  the pasted text goes beside the dictation in the history; nothing around it is kept or logged (`learn.blood`, `field.blood`).
  A window that hangs delays nothing.
- **Pull requests:** in an app set up with `references: t3-pull-request`, each "PR #12" is picked from the app's menu
  (`references.blood`).
- Half a second after a paste, the clipboard gets back everything it held, unless something newer was copied. Text that was not
  pasted stays on it. Clipboard histories leave dictations out: Windows' own, and on Hyprland those that heed KDE's hint for
  passwords, such as cliphist with wl-clipboard 2.3 or later. On GNOME the clipboard does not get back what it held: the dictation
  stays on it (`linux/clipboard_gnome.c`).
- **Overlay:** Thalvi's four looks, Plain and Neon also in light colours, with the words as they are heard. Blood draws them, text
  included (`overlay.blood`, `looks.blood`); C only opens the window. Chinese, Japanese and Korean use Windows' own fonts or Noto Sans
  CJK, read once such text comes up (`lettering.blood`, `cff.blood`).
- `thalvi --from FILE.wav` does the same with a recording, which tests everything but the microphone.
- `thalvi record SECONDS FILE.wav` records the microphone.
- `voice.blood` tells speech from noise: WebRTC's voice detector in pure Blood, matching the C code that Thalvi uses in every
  internal value. It hears the quiet after an ending phrase.

- **Word list and replacements sync:** the word list and replacements live as records in `words.json` beside `desktop.json` (version 1: 32 hex id, created and changed milliseconds, deleted, kind word / replacement / app-name). On the first start the old `stt.phrases` and `stt.replacements` move out of `desktop.json` only after `words.json` was written and read back equal. A **Sync folder** (`stt.words_folder`) reads every PC's `thalvi-words-<device>.json` when Blood starts, when Settings opens and when the folder is chosen, off the waiting path; each PC writes only its own file, atomically, including local edits at once.
  Sync keeps the newest change to each ID. Ties use the greater compact sorted-key JSON. When two IDs refer to the same entry,
  both stay on disk. The list shows the newest live copy, breaking ties by greater ID. Words distinguish case. Heard phrases
  and app names ignore case. Removing an entry deletes all copies known to that computer.
  Lists use the oldest visible entries up to the limit (100 words, 1,000 replacements). Settings reports overflow and names any
  broken, incomplete or newer-version files it skips. Synced app names supplement local ones. Dictation reads only the local
  `words.json`. See [the sync examples](../words-fixtures/README.md).
- **Settings window:** `settings/` is a program of its own, so that `thalvi` does not link Blood's GPU toolkit. It has the pages,
  words and order of Thalvi's settings in the Plain look, dark and light, and edits the same `desktop.json` and `words.json`. It changes only
  the settings that were edited, keeps what it does not know, refuses what Thalvi would refuse (`check.blood` repeats the rules of
  `config.rs`, so a rule that changes there changes here), and never writes to a file it cannot read. The History page lists,
  copies and deletes saved dictations with their recordings, and shows the last one's words before a cleanup. What is typed into a script
  or an app style stays with its entry when another program changes the file (`settings/places.blood`). Replacements are grouped by what they write, in a box of their own with a search. It draws only
  what is in sight, because the toolkit's scrolling column lays out every row, and its scroll bar is Blood's: the toolkit has none
  (`settings/replacements.blood`). The file keeps one entry for each heard phrase.
- **Recordings:** what the settings `recordings` (`metrics`, `text`, `audio`) switch on goes to `recordings` in Thalvi's data folder,
  in Thalvi's files and form, so that its own summary reads Blood's lines too; `"app":"blood"` marks them. A task of its own
  writes them (`record.blood`), so that dictating never waits. `capture.blood` follows one dictation, and `wake_stats.blood` the
  wake word's scores.
- **Transcripts of calls:** `thalvi transcript start` records what the computer plays ("Them") and the microphone ("Me") until
  Ctrl+C or `thalvi transcript stop`, has the active speech server transcribe both, and saves a Markdown file in
  `Documents/Thalvi/Transcripts`. The sound is deleted then, unless `--keep-audio` was given, and is kept when anything goes wrong: `retry`
  finishes it later (`calls.blood`, `recordings.blood`). Speech models mishear pieces of a second or two, such as a word said into the
  other's sentence, so pieces are also sent together with their neighbours on the same side, and `neighbours.blood` gives each its words
  of the longer text. What the user dictates to Thalvi or Blood meanwhile stays out. Where the speakers leak into the microphone,
  `echo.blood` silences them. It is a port of the private lab's Rust program with the same folders and files, so that either finishes
  the other's recordings; on the same three synthetic calls both wrote the same transcripts.
  Before the first one, and again for another speech server, it says what is recorded, where the sound goes and that the others must
  agree: in the terminal, or in a window of the settings program (`settings/ask.blood`). A side that delivers nothing for 2 s is
  opened again. One that gives only zeros, such as a muted headset, is left alone: after a minute the icon and the terminal say so.
  Neither goes for the computer's side on Windows, which sends nothing at all while nothing plays.
- **Calls in the tray:** a running recorder has an icon of its own, red, with the minutes and **Stop transcript**, however it was
  started; while it transcribes, a blue one with **Cancel transcription**. Thalvi's own menu starts and stops recordings, and lists
  the newest five without a transcript to transcribe or delete (`CallWatch` in `calls.blood`).
- **Installer:** a per-user one for Windows, and an archive with an install script for Linux, beside a released Thalvi. See
  [Packages](#packages).
- **Start at login:** `thalvi login on` in an installed copy, off by default. The choice is Blood's own (`blood.json` beside the
  settings), because Thalvi's `start_at_login` would start both programs. The system's entry is the truth: one that the user turned
  off in Windows stays off, and a lost one comes back at the next start (`login.blood`). The settings window has it under App.
- **Without a terminal** `thalvi` opens no console. If it cannot start, it says why in a box, and a second start opens the settings
  window (`start.blood`).
- **What the window shows of `thalvi`:** the listening switch, the open microphone and its level, the last dictation, names the
  user corrected, the app in front, and the downloads of wake words, speech models and the chat model. For each job the window
  starts `thalvi window …` (`helper.blood`), which prints its news as lines and cleans up when the window closes or crashes.
  The running program writes its state into a piece of memory of the same account (`live.blood`) and never waits for a reader.
  Dismissed names are in `blood-dismissed.json` beside the history, and go with it.

It runs on Windows 11 and on Linux with Hyprland or, with less, GNOME on Wayland; `thalvi record` needs no particular desktop. C covers what Blood has no
package for, once per system with the same functions: the microphone (`win/mic_win.c`, `linux/mic_linux.c`), the keys
(`win/keys_win.c`; `linux/keys_linux.c` and `linux/keys_gnome.c`), clipboard, paste and app switching (`win/desktop_win.c`; `linux/desktop_linux.c` and `linux/clipboard_linux.c`), the overlay's window
(`win/overlay_win.c`, `linux/overlay_linux.c`), sound output (`win/cue_win.c`, `linux/cue_linux.c`), the login entry
(`win/login_win.c`, `linux/login_linux.c`), starting without a terminal and quitting (`win/start_win.c`,
`linux/start_linux.c`), the memory the settings window's helper reads (`win/live_win.c`, `linux/live_linux.c`), the screen lock (`win/screen_win.c`,
`linux/screen_linux.c`), the way in for other programs (`port/port.c` with `win/port_win.c`, `linux/port_linux.c`), the store of API keys (`settings/win/secret_win.c`, `settings/linux/secret_linux.c`), and recording calls
(`linux/tape_linux.c`, `win/tape_win.c`). The one for Linux loads PulseAudio's library when a recording starts and declares what it needs of it
itself (`linux/pulse.h`), so neither building nor dictating needs it.

`linux/host_linux.c` chooses the desktop when `thalvi` starts and passes every call to its functions, all listed in
`linux/desktop.h`: `hyprland_*` in the files above, `gnome_*` in `linux/*_gnome.c`. As in Thalvi itself, GNOME gives an app no
name of the window in front. So the text is copied, and corrections, pull requests,
app styles, replacements for one app and switching apps do not work. With `"gnome_paste": true` in the settings, GNOME asks once whether Thalvi may
press keys, and the text is then pasted into whatever has the focus. Overlay and clipboard go through XWayland, because a
Wayland window would take the focus. Any other desktop gets a message, and `thalvi` ends.

### GNOME

The keys come from GNOME's global shortcuts portal (GNOME 48 or later; tried on 50), for which Blood needs the menu entry that its `install` makes.
"Set up keys in GNOME…" in the settings opens GNOME's dialog, and a start asks only for what was given before
(`blood-gnome-keys` beside the history), so it shows none unless the user removed the keys in GNOME. Changed rows ask again.
A row that changed while Blood was off, or whose dialog was closed, is left out: the other keys work, and the overlay at the start or the settings name the missing one. `portal_keys.blood` keeps track of that, and
`gnome_keys.blood` makes presses and releases of what GNOME reports:

- GNOME repeats a held key and may not report its release, for example when another modifier is down by then. A key then
  counts as released once no repeat has come for 3 s, or for 1 s with a modifier. Another key pressed during a hold stops the repeats, too. With key
  repeat switched off in GNOME, nothing tells of such a release. Press the key again and let go to end the dictation. Otherwise it ends by itself like a hands-free one,
  after `capture_limits`: a minute without new words, which does not count with an upload server, or five minutes in all. Its words are copied, and in the history. That holds for every hold there, also one whose key is still down. A late repeat does not end a hold, unlike in Thalvi.
- GNOME gives two programs the same key without a word, and only the one that started first hears it. Blood and the released Thalvi
  are two apps to GNOME, each with keys of its own. Blood says which of its keys something else has, and asks for them again when the other
  program quits. Thalvi, started second, gets its keys after a restart.
- When the portal stops, a hold ends, and Blood asks again by itself until it has its keys back.
- Only the user can close GNOME's dialog, so it stays when Blood quits. Choosing Add there still counts.
- To change a key, use GNOME's Settings: Apps → Thalvi in Blood → Global Shortcuts. The key that pastes the last dictation has no list, because the arrow keys
  stay with the app in front. A recording is copied, not pasted.

The tray and the desktop's dark or light setting come over D-Bus, through `libsystemd` (sd-bus, `linux/bus_linux.c`). `libdbus` loads that library itself on the usual desktops, so nothing
weighs less, and GIO would bring in all of GLib.

Corrections and pull requests read other apps over the accessibility bus, AT-SPI (`linux/field_linux.c`; `win/field_win.c`
uses UI Automation). GTK apps share their text there by themselves. Chromium and Electron apps do so when
started with `ACCESSIBILITY_ENABLED=1` and `--force-renderer-accessibility`. Terminals are never read on Linux.

On Linux, whoever copied something has to stay to serve it. A small process, `blood-clipboard`, does that for dictations and
for what they replaced. It stays after `thalvi` exits, until something else is copied.

`blood test` shows nothing, takes no key and leaves the clipboard alone: each C function behind a `System…` service has a stand-in
(`stage_tests.blood`, `room_tests.blood`), and no test may name such a service. CI checks that.

**Every change must keep working on Linux and Windows.** Both build from the same `package.blood` and `package.lock`. A change
to an `extern service` changes both C files, and a change that was tried on only one system says so in its commit.

### Languages of TinyASR

`languages.blood` has the 73 languages, their packs with size and checksum, and the rules below.

- **Which ones:** where nobody chose a recognizer, English and the language the system shows its menus in (Windows' preferred one; on Linux
  `LANGUAGE`, `LC_ALL`, `LC_MESSAGES` and `LANG`), with its script and region: `zh-TW` is traditional Chinese, `zh-HK` Cantonese. An English
  system gets only English. Where TinyASR lacks the language it is English too, and Blood says so once. Who had English and German from
  before keeps both. `tinyasr_languages` in `blood.json` notes them, and the settings change them without a restart.
- **Packs:** 30 to 39 MB for each download. Related languages share one, such as French and German, and it comes once. The model that
  tells languages apart, 4 MB, comes with the second language.
- **Four at most:** more languages make the first words less certain. Read sentences (FLEURS, 12 of each language), by how much had been heard:

  | Chosen | 1 s | 2 s | 3 s | All |
  | --- | --- | --- | --- | --- |
  | 2 | 93.6 % | 98.9 % | 99.5 % | 99.7 % |
  | 3 | 89.7 % | 98.3 % | 99.4 % | 99.8 % |
  | 4 | 85.9 % | 96.7 % | 98.5 % | 99.5 % |
  | 5 | | 96.3 % | 98.2 % | 99.2 % |
  | 8 | | 93.6 % | 96.6 % | 98.5 % |

  Free speech is harder than this. A look takes 17 to 100 ms, however many there are. Each pack adds about 57 MB of memory.
- **Not together:** Croatian, Serbian and Bosnian; Indonesian and Malay; Hindi and Urdu. It took one for the other in 12 to 33 of 100.
- **Text:** no space beside Chinese and Japanese, the punctuation of each script ends a sentence, and spoken endings are heard without spaces
  around them. Numbers as digits and spoken formatting know only the languages they know for the other models.
- **Speed:** packs over 35 MB are larger models and get two threads. On the i7-10510U their last words come 0.5 to 1 s after the end.
- **How well:** in short runs of read sentences (4 to 12 for each) most languages made up to 15 errors in 100 words. Above 20 were Hebrew, Gujarati, Punjabi,
  Odia, Malayalam, Swedish, Sorani and Tamil, partly for numbers in words and other ways to write the same. Kurmanji, Albanian, Norwegian Nynorsk, traditional Chinese
  and both Uzbek spellings have no figure of ours.
- **Left out:** Bashkir, Sinhala, Tatar and Turkmen, whose error rates nobody has published and we could not measure; and Uzbek in Latin
  letters, which it spells "ş" and "ö" where people write "sh" and "oʻ". In Cyrillic it is there.
- **Another pack for English:** put it first in `ENGLISH`, with its pin in `PACKS`. The old one is used until the new one is here and then removed.
  `en.tzf` of October 2026 is not used: on FLEURS it makes 6.2 errors in 100 words and `en-ru-uk.tzf` 7.3, but it takes two to three times the processor time,
  its last words come 0.7 to 0.9 s after the end instead of 0.1 s, and in free speech it sets full stops worse.

## Tried

- Pasting only when the detector heard three 80 ms frames of speech. Dropped: without it, the speech server already returned
  nothing for silence, hiss, fan noise and typing, so it could only lose quiet speech.

- Taking "scratch that" from finished stretches of speech, as Thalvi does. Dropped: the realtime server finishes none while
  audio keeps coming, not even after 3 s of silence, so the phrase works on sentences in the text.
- Asking the server for a final text after "paste that". Dropped: it rewrites the whole text each time and could garble the
  phrase, and the words had already stood through the quiet. It is asked only when the last words merely resemble a phrase,
  as in "Paste it": with a synthetic voice that raised recognized phrases from 9 to 18 of 36.

## Missing

- Updates: the code is there and switched off. See [Packages](#packages).
- Transcripts of calls with the speech models on this computer.
- Calls on Windows that play to its default *communications* device when that is not the default device: only the latter is recorded. And
  `thalvi quit`, which the installer uses, waits for a running recording and then says that Thalvi still runs; on Linux it leaves one alone.
- A port that is safe from other programs for the chat model on this computer: llama.cpp's server opens its port itself once the model is loaded, and until then another
  program could take it and get the words and the key. The prebuilt server takes no open socket. Thalvi has the same gap on Windows.
- The language that an upload server says it heard: numbers and style follow only the one in its settings.
- Words while a recording that will be pasted as a file is taken.
- A proxy from `HTTPS_PROXY` and the like, for speech servers, chat servers and downloads.
- The settings `desktop_control` and `control_key`: Blood has no Control key, and refuses `control-toggle`.
- On GNOME: the list of recent dictations, and a button that opens the keys in GNOME's own Settings.
- What a screen reader says about a dictation.
- `thalvi watch`, the live view in a terminal.
- In the recordings: the device's part of a sound's delay and the stage at which a microphone failed (both `null`); and the metrics `desktop_interrupted_wait`, `desktop_word_list` and `desktop_update`,
  because Blood does none of that. A microphone that does not open is told once, not at every try.
- In the overlay, variable fonts: Fedora and openSUSE install Noto Sans CJK as such, so Chinese, Japanese and Korean show boxes
  there. On Fedora the package `google-noto-sans-cjk-fonts` brings the kind that works.
- In the overlay: kerning, scripts that need shaping or go from right to left, and coloured emoji. It has no fonts for Thai and the scripts of
  India, Ethiopia, Burma and Cambodia; what is pasted there is right. The settings say so beside such a language.
- On Windows: giving the clipboard back when `thalvi` is closed within half a second of a paste.
- On Linux: other desktops than Hyprland and GNOME, and keeping dictations out of a clipboard history on GNOME.

- In the settings window: updates, and the app menu switch. `settings set` refuses `show_in_menu` too.
- In the settings window on Linux: a file dialog without `zenity` or `kdialog`, and on GNOME the app in front, which GNOME does
  not tell.
- In the settings window on Linux: changing a key reads the window's own keys, which follow the keyboard layout and lack AltGr.

## Set up

`thalvi-settings` finds `thalvi` beside itself or one folder up. Without it, the window edits settings and nothing else.

Both systems use the [v0.0.28 release](https://github.com/anomalyco/blood/releases/tag/v0.0.28) of Blood, and `package.blood`
pins Blood's packages to its commit, `c3b7430d`. Move the compiler and the pins together, on both systems.

### Windows

Install `blood-0.0.28-windows-x86_64.zip` with `tools/install/install.ps1 -ArchivePath … -ChecksumsPath …` from Blood's source at
that tag, and `-NoPathUpdate` to leave the user's `PATH` alone. It also needs LLVM 21 (`clang`, `lld-link`) on `PATH` and the Visual Studio C++ build tools.

```sh
blood check && blood test
blood build thalvi.main -o thalvi.exe
cd settings && blood check && blood test
blood build thalvi_settings.main -o thalvi-settings.exe
```

### Linux

Needs Clang 18 or newer, the ALSA headers (`libasound2-dev`), the Wayland client headers (`libwayland-dev`), the headers
of XCB (`libxcb1-dev`), xkbcommon (`libxkbcommon-dev`) and systemd (`libsystemd-dev`) and, to dictate, Hyprland or GNOME with XWayland. The tray icon needs a panel with a tray, such as Waybar. The overlay takes its fonts from fixed paths listed in `overlay.blood`: Noto Sans, Liberation Sans or
DejaVu Sans, and DejaVu Sans Mono or Liberation Mono, and for Chinese, Japanese and Korean Noto Sans CJK. Without them it shows no text; dictation still works.

Unpack `blood-0.0.28-linux-x86_64.tar.gz` of the release, for example in `~/.local/opt/blood-0.0.28`.

Then, in this folder with that `blood` on `PATH`:

```sh
blood pkg fetch    # once, and after package.lock changes
blood check && blood test
blood build thalvi.main -o thalvi
```

The settings window (`settings/`) is checked and tested in its own folder: `cd settings && blood pkg fetch && blood check && blood test`.
To draw, it needs the development packages of FreeType, HarfBuzz, Fontconfig, xkbcommon and XCB, a Vulkan driver, and
`wgpu-native` v29 from [its releases](https://github.com/gfx-rs/wgpu-native/releases). With that in `/usr/local/include/webgpu` and
`/usr/local/lib`, `blood build thalvi_settings.main -o thalvi-settings` there is enough. Without it the build succeeds too, but no
window opens. `blood` clears `C_INCLUDE_PATH` and refuses headers outside a package it fetched, so with the release unpacked in
`$WGPU` instead, build it as a member of Blood's own workspace. From this folder, with Blood's source of the commit above in `$BLOOD`:

```sh
cp -r settings $BLOOD/pkg/thalvi_settings && cp -r $WGPU/include/webgpu $BLOOD/pkg/ui/linux/
cd $BLOOD/pkg/thalvi_settings && rm package.lock
sed -E -i 's/, source: \.Git \{[^}]*\}//; s/, allow_callbacks: \[[^]]*\]//' package.blood
LIBRARY_PATH=$WGPU/lib blood build thalvi_settings.main -o thalvi-settings
LD_LIBRARY_PATH=$WGPU/lib ./thalvi-settings
```

`linux/generated/` is written by `wayland-scanner` and never edited. To regenerate it (`libwayland-bin`, `wayland-protocols`;
`linux/protocols/` holds the protocols that package lacks):

```sh
protocols=$(pkg-config --variable=pkgdatadir wayland-protocols)
for xml in $protocols/staging/ext-data-control/ext-data-control-v1.xml $protocols/stable/viewporter/viewporter.xml \
    linux/protocols/*.xml; do
    out=linux/generated/$(basename $xml .xml)
    wayland-scanner --strict client-header $xml $out.h && wayland-scanner --strict private-code $xml $out.c
done
wayland-scanner --strict private-code $protocols/stable/xdg-shell/xdg-shell.xml linux/generated/xdg-shell.c
```

### TinyASR

`thalvi` loads it from beside itself, so building and testing need nothing of it. To use it, build it with Rust and put it there:

```sh
cargo build --release --locked --manifest-path tinyasr/Cargo.toml --target-dir package/out/tinyasr
cp package/out/tinyasr/release/tinyasr.dll .       # on Linux libtinyasr.so
```

`tinyasr/Cargo.toml` and `Cargo.lock` pin its commit; `tinyasr/include` has the headers of the same one.

### Whisper helpers

`whisper.blood` downloads them from the release `whisper-helpers-v1` of this repository and pins their sizes and hashes. To make them anew, for
example after a change of `.github/scripts/whisper-helper`, take the artifacts `whisper-helpers-linux` and `whisper-helpers-windows` of the workflow `blood.yml`, which
packs them with `package/whisper-helpers.sh`, publish them under a new tag and change the pins: the archives' and, in `program_hash`, the
programs', which are looked at before each start. The Linux archives are built on Ubuntu 24.04, so that it can start them.
`.github/scripts/whisper-helper.patch` is the one of #1472, and also refuses requests with an `Origin`. If #1472 changes that patch before it is merged, the archives are built
and pinned anew when `main` comes in here. Each archive has whisper.cpp's MIT license and the notices of what else is in it; the WebGPU plugin's license and
notices are unpacked beside it.

## Packages

Both take their version from `VERSION` in `start.blood` and end up in `package/out/`. They install as "Thalvi in Blood" with a
folder, menu entry, login entry and uninstaller of their own. Uninstalling leaves the settings, models and history, which are
Thalvi's too, and removes what is Blood's alone. Installing over a running copy has it quit first (`thalvi quit`); only processes
from the same folder are asked, so a released Thalvi or another build goes on.

### Windows

Needs what building needs, Rust, PowerShell 7 and [NSIS 3](https://nsis.sourceforge.io/Download); its zip file is enough.

```sh
pwsh -File package/windows.ps1 -MakeNsis C:/path/to/makensis.exe
```

`/S` installs and uninstalls without a window. The programs go to `%LOCALAPPDATA%\Programs\Thalvi in Blood`, with `tinyasr.dll` and
Microsoft's `vcruntime140.dll`, which Windows lacks.

Blood links console programs only and takes no resources, so the script adds icon, version and manifest afterwards. The manifest's
`consoleAllocationPolicy` keeps the console window away and still lets `thalvi record` print in a terminal. That needs Windows 11
24H2; before it, a console window opens, and the installer says so. A program built without the script opens one as well.

### Linux

Needs what building both programs needs, Rust, and [`patchelf`](https://github.com/NixOS/patchelf/releases). `wgpu-native`'s release has
no licence files; add them from its repository to `$WGPU` before publishing. As with Thalvi, a plain Hyprland session runs no login
entries, so there `thalvi login` answers with an `exec-once` line for `hyprland.conf`.

```sh
WGPU=~/wgpu-native BLOOD_SOURCE=~/blood package/linux.sh
tar -xzf package/out/Thalvi-in-Blood_*_linux-x86_64.tar.gz && thalvi-blood/install
```

It installs to `~/.local/opt/thalvi-blood`. "Thalvi in Blood" in the app menu, and the command `thalvi-blood`, quit Thalvi, wait
until its keys are free and start Blood, or open Blood's settings when it runs already. "Back to Thalvi", or `thalvi-blood back`,
does the reverse and starts Thalvi by its own menu entry. If one does not quit or start, a notification says why and the other
runs. Neither changes what starts at login (`package/linux/switch`). Thalvi ships an AppImage; this is an archive
because `blood-clipboard` runs on after `thalvi` has ended, when an AppImage's files may be gone, and because the login
entry then keeps its path. The package needs the glibc of the system it was built on, or a newer one.

### Updates

`updates.blood` follows Thalvi's rules: the channel in the settings, a minisign signature that also names the version, never an
older version, and installing only between dictations. `update_feed` returns `.None`, so nothing is asked. To switch it on:

- A key pair of Blood's own (`tauri signer generate`), the public key in `update_feed`, and the private one where only an approved
  release job reaches it. Never Thalvi's key: either program could then be passed off as the other.
- For each channel a `latest.json` at a fixed HTTPS address, as `.github/scripts/updater-feed` writes it, with `windows-x86_64` (the
  installer) and `linux-x86_64` (the archive), each signed with `tauri signer sign --app-version VERSION`.
- Someone to vouch for Blood's Ed25519, BLAKE2b and TLS, which Blood calls unaudited and not for production.
- A place in the tray or settings that shows an update; so far only the console does.

## Reports to Blood

| Problem | Upstream |
| --- | --- |
| `blood lint` lists findings inside fetched packages | [#390](https://github.com/anomalyco/blood/issues/390), fixed |
| No Windows download | [#187](https://github.com/anomalyco/blood/issues/187) |
| A desktop app always opens a console; the packages get around it | [#353](https://github.com/anomalyco/blood/issues/353), `/SUBSYSTEM:WINDOWS` is allowed now |
| Other files than C in `c_sources` fail with a misleading error | [#4313](https://github.com/anomalyco/blood/issues/4313) |
| No text field that hides what is typed | [#4314](https://github.com/anomalyco/blood/issues/4314) |
| No way to ask for light or dark appearance on Windows and Linux | [#4315](https://github.com/anomalyco/blood/issues/4315) |
| No tray icon | [#169](https://github.com/anomalyco/blood/issues/169) |
| No transparent windows on Linux | [#160](https://github.com/anomalyco/blood/issues/160) |
| An array length cannot be a named `const` | part of [#234](https://github.com/anomalyco/blood/issues/234) |
| No microphone capture | [#610](https://github.com/anomalyco/blood/issues/610) |
| A `package.lock` from Windows is refused on Linux when a package holds an executable file | [#633](https://github.com/anomalyco/blood/issues/633), fixed in 0.0.22 |
