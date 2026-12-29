# Installs the built desktop app, checks its Whisper helpers, starts it, opens Settings, feeds a
# dictation fixture into Notepad, and saves screenshots of the desktop. Heavy CI can instead run a
# signed local update on a fresh account and record the NSIS process exit status.
param(
  [Parameter(Mandatory)][string]$Installer,
  [Parameter(Mandatory)][string]$OutDir,
  [string]$UpdateFeed,
  [string]$ExpectedInstaller
)
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force $OutDir | Out-Null

if ($UpdateFeed) {
  $exitWatch = Start-Job -ArgumentList $ExpectedInstaller -ScriptBlock {
    param([string]$InstallerName)
    $name = [IO.Path]::GetFileNameWithoutExtension($InstallerName)
    $deadline = [DateTime]::UtcNow.AddMinutes(15)
    do {
      foreach ($process in [Diagnostics.Process]::GetProcessesByName($name)) {
        try {
          [void]$process.Handle
        } catch [InvalidOperationException] {
          continue
        }
        if (-not $process.WaitForExit(120000)) { throw 'the NSIS updater did not exit' }
        return @{ process = $InstallerName; pid = $process.Id; exit_code = $process.ExitCode }
      }
      Start-Sleep -Milliseconds 50
    } while ([DateTime]::UtcNow -lt $deadline)
  }
  try {
    python (Join-Path $PSScriptRoot 'e2e/update-fixture.py') drive $Installer $OutDir $UpdateFeed
    if ($LASTEXITCODE -ne 0) { throw "the signed update fixture exited with $LASTEXITCODE" }
    if (-not (Wait-Job $exitWatch -Timeout 15)) { throw 'the NSIS updater process was not observed' }
    $stopped = Receive-Job $exitWatch
    if ($null -eq $stopped) { throw 'the NSIS updater did not report an exit status' }
    $stopped | ConvertTo-Json | Set-Content -Encoding utf8 (Join-Path $OutDir 'update-installer.json')
    if ($stopped.exit_code -ne 0) { throw "the NSIS updater exited with $($stopped.exit_code)" }
  } finally {
    Remove-Job $exitWatch -Force
  }
  return
}

$config = Join-Path $env:APPDATA 'thalvi\desktop.json'
New-Item -ItemType Directory -Force (Split-Path $config) | Out-Null
Set-Content $config '{"stt":{"learn_from_corrections":true,"entries":[{"kind":"on_device","id":"ci","name":"On this computer","active":true,"model":"nemotron_160ms"}]},"history":{"enabled":true},"recordings":{"metrics":true}}'

Start-Process $Installer -ArgumentList '/S' -Wait
$exe = Join-Path $env:LOCALAPPDATA 'Programs\Thalvi\thalvi-desktop.exe'
if (-not (Test-Path $exe)) { throw "the installer left no app at $exe" }
foreach ($dll in 'webgpu_dawn.dll', 'dxcompiler.dll') {
  if (-not (Test-Path (Join-Path (Split-Path $exe) $dll))) { throw "the installer left no $dll beside $exe" }
}

function Wait-Until([scriptblock]$Done, [string]$What, [int]$Seconds = 60) {
  $deadline = (Get-Date).AddSeconds($Seconds)
  while ((Get-Date) -lt $deadline) {
    if (& $Done) { return }
    Start-Sleep -Milliseconds 500
  }
  throw "timed out waiting for $What"
}

# The helpers with a small pinned Whisper model; the app's own Whisper Turbo files are 574 MB.
$whisper = Join-Path (Split-Path $exe) 'whisper'
foreach ($variant in 'cpu', 'vulkan') {
  if (-not (Test-Path "$whisper\$variant\whisper-server.exe")) { throw "the installer left no $variant Whisper helper" }
}
$files = Join-Path $env:RUNNER_TEMP 'whisper-smoke'
New-Item -ItemType Directory -Force $files | Out-Null
$pinned = @(
  @{ Name = 'ggml-tiny.en-q5_1.bin'; Sha = 'c77c5766f1cef09b6b7d47f21b546cbddd4157886b3b5d6d4f709e91e66c7c2b'
     Url = 'https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-tiny.en-q5_1.bin' },
  @{ Name = 'ggml-silero-v6.2.0.bin'; Sha = '2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987'
     Url = 'https://huggingface.co/ggml-org/whisper-vad/resolve/9ffd54a1e1ee413ddf265af9913beaf518d1639b/ggml-silero-v6.2.0.bin' }
)
foreach ($file in $pinned) {
  $path = Join-Path $files $file.Name
  if (-not ((Test-Path -LiteralPath $path) -and ((Get-FileHash -Algorithm SHA256 $path).Hash.ToLowerInvariant() -eq $file.Sha))) {
    Invoke-WebRequest -Uri $file.Url -OutFile $path
    if ((Get-FileHash -Algorithm SHA256 $path).Hash.ToLowerInvariant() -ne $file.Sha) { throw "$($file.Name) does not match its checksum" }
  }
}
$wav = Join-Path $files 'phrase.wav'
# System.Speech is in Windows PowerShell, not in pwsh.
powershell.exe -NoProfile -Command @"
Add-Type -AssemblyName System.Speech
`$voice = New-Object System.Speech.Synthesis.SpeechSynthesizer
`$format = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo 16000, ([System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen), ([System.Speech.AudioFormat.AudioChannel]::Mono)
`$voice.SetOutputToWaveFile('$wav', `$format)
`$voice.Speak('The quick brown fox jumps over the lazy dog.')
`$voice.Dispose()
"@
if (-not (Test-Path $wav)) { throw 'no spoken phrase was generated' }

function Start-Helper([string]$Variant, [string[]]$Device) {
  $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
  $listener.Start(); $port = $listener.LocalEndpoint.Port; $listener.Stop()
  $log = Join-Path $OutDir "whisper-$Variant-$port"
  $process = Start-Process "$whisper\$Variant\whisper-server.exe" -PassThru -WindowStyle Hidden `
    -RedirectStandardOutput "$log.out" -RedirectStandardError "$log.err" -ArgumentList (@(
      '-m', (Join-Path $files 'ggml-tiny.en-q5_1.bin'), '--vad', '-vm', (Join-Path $files 'ggml-silero-v6.2.0.bin'),
      '--host', '127.0.0.1', '--port', $port, '-nt', '-t', '2') + $Device)
  @{ Process = $process; Port = $port; Log = $log }
}
function Test-Ready($Helper) {
  if ($Helper.Process.HasExited) { return $true }
  try { (Invoke-WebRequest "http://127.0.0.1:$($Helper.Port)/health" -UseBasicParsing -TimeoutSec 2).StatusCode -eq 200 } catch { $false }
}
function Get-Text($Helper) {
  $reply = curl.exe -s -m 120 -F "file=@$wav" -F response_format=json -F language=en "http://127.0.0.1:$($Helper.Port)/inference"
  ($reply | ConvertFrom-Json).text
}
function Assert-Transcribes($Helper, [string]$What) {
  Wait-Until { Test-Ready $Helper } "the $What to start" 60
  if ($Helper.Process.HasExited) { throw "the $What exited with $($Helper.Process.ExitCode): $(Get-Content "$($Helper.Log).err" -Raw)" }
  $text = Get-Text $Helper
  "The $What heard: $text"
  if ($text -notmatch 'quick brown fox') { throw "the $What transcribed '$text'" }
}

$cpu = Start-Helper 'cpu' @('-ng')
Assert-Transcribes $cpu 'CPU helper'
Stop-Process -Id $cpu.Process.Id -Force
$cpu.Process.WaitForExit()
$cpu = Start-Helper 'cpu' @('-ng')
Assert-Transcribes $cpu 'restarted CPU helper'

$vulkan = Start-Helper 'vulkan' @('-dev', '0')
Wait-Until { Test-Ready $vulkan } 'the Vulkan helper to start or exit' 60
if ($vulkan.Process.HasExited) {
  # STATUS_DLL_NOT_FOUND: no vulkan-1.dll, which the graphics driver installs.
  "The Vulkan helper exited with $('0x{0:X8}' -f $vulkan.Process.ExitCode)."
} else {
  'The Vulkan helper started: ' + ((Get-Content "$($vulkan.Log).err") -match 'ggml_vulkan|using Vulkan|no GPU found' -join ' / ')
  Stop-Process -Id $vulkan.Process.Id -Force
}
Assert-Transcribes $cpu 'CPU helper after the Vulkan attempt'
Stop-Process -Id $cpu.Process.Id -Force

Add-Type @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
public static class Windows {
  delegate bool Visit(IntPtr window, IntPtr data);
  [DllImport("user32.dll")] static extern bool EnumWindows(Visit visit, IntPtr data);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr window, StringBuilder text, int size);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr window, StringBuilder text, int size);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr FindWindow(string className, string windowName);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr window, int command);
  [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr window);
  [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
  [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
  [DllImport("user32.dll")] static extern bool AttachThreadInput(uint sourceThread, uint targetThread, bool attach);
  [DllImport("user32.dll")] static extern bool BringWindowToTop(IntPtr window);
  public static List<string> Of(uint wanted) {
    var found = new List<string>();
    EnumWindows((window, data) => {
      uint process;
      GetWindowThreadProcessId(window, out process);
      if (process == wanted) {
        var text = new StringBuilder(256);
        GetWindowText(window, text, 256);
        found.Add((IsWindowVisible(window) ? "visible " : "hidden ") + text);
      }
      return true;
    }, IntPtr.Zero);
    return found;
  }
  public static bool Focus(uint wanted) {
    var found = new List<IntPtr>();
    EnumWindows((window, data) => {
      uint process;
      GetWindowThreadProcessId(window, out process);
      if (process == wanted && IsWindowVisible(window)) found.Add(window);
      return true;
    }, IntPtr.Zero);
    if (found.Count == 0) return false;
    IntPtr window = found[0];
    if (IsIconic(window)) ShowWindow(window, 9);
    uint ignored;
    uint foregroundThread = GetWindowThreadProcessId(GetForegroundWindow(), out ignored);
    uint targetThread = GetWindowThreadProcessId(window, out ignored);
    uint current = GetCurrentThreadId();
    if (foregroundThread != 0) AttachThreadInput(current, foregroundThread, true);
    if (targetThread != 0) AttachThreadInput(current, targetThread, true);
    BringWindowToTop(window);
    bool ok = SetForegroundWindow(window);
    if (targetThread != 0) AttachThreadInput(current, targetThread, false);
    if (foregroundThread != 0) AttachThreadInput(current, foregroundThread, false);
    return ok;
  }
  [DllImport("user32.dll")] public static extern uint GetClipboardSequenceNumber();
  public static IntPtr Foreground() { return GetForegroundWindow(); }
  public static string ForegroundClass() {
    var name = new StringBuilder(256);
    GetClassName(GetForegroundWindow(), name, 256);
    return name.ToString();
  }
  static System.Threading.Thread watcher;
  static volatile bool watching;
  static List<string> changes = new List<string>();
  // Polls the foreground window, so a window that is in front for a moment is still named.
  public static void StartForegroundLog() {
    lock (changes) changes.Clear();
    watching = true;
    watcher = new System.Threading.Thread(() => {
      IntPtr last = IntPtr.Zero;
      while (watching) {
        IntPtr now = GetForegroundWindow();
        if (now != last) {
          last = now;
          var name = new StringBuilder(256);
          GetClassName(now, name, 256);
          uint process;
          GetWindowThreadProcessId(now, out process);
          string image = "";
          try { image = System.Diagnostics.Process.GetProcessById((int)process).ProcessName; } catch {}
          lock (changes) changes.Add(DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() + " " + name + " (" + image + ")");
        }
        System.Threading.Thread.Sleep(1);
      }
    });
    watcher.IsBackground = true;
    watcher.Start();
  }
  public static string StopForegroundLog() {
    watching = false;
    if (watcher != null) watcher.Join();
    lock (changes) return string.Join("; ", changes);
  }
  public static bool FocusTaskbar() {
    var bar = FindWindow("Shell_TrayWnd", null);
    if (bar == IntPtr.Zero) return false;
    return SetForegroundWindow(bar) && ForegroundClass() == "Shell_TrayWnd";
  }
}
'@

function Save-Screen([string]$Name) {
  Add-Type -AssemblyName System.Windows.Forms, System.Drawing
  $bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
  $bitmap = New-Object System.Drawing.Bitmap $bounds.Width, $bounds.Height
  $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
  $graphics.CopyFromScreen($bounds.Location, [System.Drawing.Point]::Empty, $bounds.Size)
  $bitmap.Save((Join-Path $OutDir "$Name.png"))
  $graphics.Dispose()
  $bitmap.Dispose()
}

function Read-Thalvi {
  param([Parameter(ValueFromRemainingArguments = $true)][string[]]$ArgumentList)
  $output = & $exe @ArgumentList 2>&1 | Out-String
  $line = @($output -split '\r?\n' | Where-Object { $_.Trim().StartsWith('{') } | Select-Object -Last 1)
  if (-not $line) { throw "thalvi-desktop $($ArgumentList -join ' ') printed no JSON: $output" }
  return $line | ConvertFrom-Json
}
function Test-FileFeedReady($State) {
  if ($State.ok -ne $true -or $State.paused -eq $true -or $State.recognizer.model -ne 'nemotron_160ms') {
    return $false
  }
  return $State.recognizer.status -eq 'ready' -or
    ($State.state -eq 'failed' -and $State.failure.headline -match '^(No microphone found|Microphone not connected)')
}

# Records UI Automation notifications, as a screen reader hears them, with the process that raised each.
function Start-AnnouncementLog {
  Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
  $references = @(
    [System.Windows.Automation.AutomationElement].Assembly.Location,
    [System.Windows.Automation.AutomationElementIdentifiers].Assembly.Location,
    'System.Collections.Concurrent', 'System.Runtime', 'System.Collections', 'System.Linq'
  )
  Add-Type -ReferencedAssemblies $references -TypeDefinition @'
using System;
using System.Collections.Concurrent;
using System.Windows.Automation;
public static class Announcements {
  public static readonly ConcurrentQueue<Tuple<long, int, string>> Heard = new ConcurrentQueue<Tuple<long, int, string>>();
  static AutomationEventHandler handler;
  public static void Start() {
    handler = (sender, args) => {
      var note = args as NotificationEventArgs;
      if (note == null) return;
      int process = -1;
      try { process = ((AutomationElement)sender).Current.ProcessId; } catch (ElementNotAvailableException) {}
      Heard.Enqueue(Tuple.Create(DateTimeOffset.UtcNow.ToUnixTimeMilliseconds(), process, note.DisplayString));
    };
    Automation.AddAutomationEventHandler(AutomationElement.NotificationEvent, AutomationElement.RootElement, TreeScope.Subtree, handler);
  }
  public static void Stop() { Automation.RemoveAllEventHandlers(); }
}
'@
  [Announcements]::Start()
}

# What `ProcessId` announced, each with the Unix time in ms it was heard, as metrics' `ts_ms`.
function Get-Announcement([int]$ProcessId) {
  @([Announcements]::Heard.ToArray() | Where-Object { $_.Item2 -eq $ProcessId } |
    ForEach-Object { [pscustomobject]@{ At = $_.Item1; Text = $_.Item3 } })
}

# Each capture's span in metrics.jsonl: a capture_flow line is written when the capture ends.
function Get-CaptureSpan([string]$Metrics) {
  @(Get-Content -LiteralPath $Metrics -ErrorAction SilentlyContinue | ForEach-Object { $_ | ConvertFrom-Json } |
    Where-Object { $_.event -eq 'desktop_capture_flow' } |
    ForEach-Object { [pscustomobject]@{ Start = $_.ts_ms - $_.duration_ms; End = $_.ts_ms } })
}

# The deliver host call's own latency in ms; never the text it pasted.
function Get-DeliveryMs([string]$Metrics) {
  @(Get-Content -LiteralPath $Metrics -ErrorAction SilentlyContinue | ForEach-Object { $_ | ConvertFrom-Json } |
    Where-Object { $_.event -eq 'desktop_host_call' -and $_.call -eq 'deliver' } |
    ForEach-Object { $_.duration_ms })
}

# History stores the oldest entry first.
function Get-NewestHistoryEntry([string]$Path) {
  if (-not (Test-Path -LiteralPath $Path)) { return $null }
  try {
    $entries = @(Get-Content -LiteralPath $Path -Raw -ErrorAction Stop | ConvertFrom-Json)
  } catch { return $null }
  return $entries | Select-Object -Last 1
}

# The last field watch's outcome and why it ended, from the metrics log.
function Get-LearnOutcome([string]$Metrics) {
  @(Get-Content -LiteralPath $Metrics -ErrorAction SilentlyContinue | ForEach-Object { $_ | ConvertFrom-Json } |
    Where-Object { $_.event -eq 'desktop_field_watch' } |
    Select-Object -Last 1 | ForEach-Object { "$($_.outcome)/$($_.end)" }) -join ''
}

function Write-StepNote([string]$Note) {
  Write-Output $Note
  if ($env:GITHUB_STEP_SUMMARY) {
    Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value $Note -Encoding utf8
  }
}

function Invoke-FileDelivery {
  . (Join-Path $PSScriptRoot 'e2e/windows/transcript.ps1')
  $PSNativeCommandUseErrorActionPreference = $false
  $script:owned = $null
  $script:actual = ''
  $script:readyState = ''
  $script:readError = ''
  $script:listening = $false
  $script:listenError = ''
  $script:held = $null
  $mine = 'Thalvi smoke clipboard'
  $mineHtml = "<b>$mine</b>"

  function Read-NotepadText([int]$ProcessId, [switch]$PrepareFocus) {
    $reader = Join-Path $PSScriptRoot 'e2e/windows/read-notepad.ps1'
    $args = @("-ProcessId", $ProcessId)
    if ($PrepareFocus) { $args += "-PrepareFocus" }
    $output = & powershell.exe -NoProfile -NonInteractive -File $reader @args 2>&1 | Out-String
    $line = @($output -split '\r?\n' | Where-Object { $_.Trim().StartsWith('{') } | Select-Object -Last 1)
    if (-not $line) { return [pscustomobject]@{ ok = $false; text = ''; error = $output } }
    return $line | ConvertFrom-Json
  }

  function Focus-NotepadEditor {
    if (-not [Windows]::Focus([uint32]$script:owned.Id)) {
      throw "Notepad could not be brought to the front. Foreground class: $([Windows]::ForegroundClass())"
    }
    $read = Read-NotepadText $script:owned.Id -PrepareFocus
    if ($read.ok -ne $true) { throw "The Notepad editor could not get focus: $($read.error)" }
    return $read.text
  }

  function Invoke-NotepadPaste {
    try {
      $null = Focus-NotepadEditor
      Add-Type -AssemblyName System.Windows.Forms
      [System.Windows.Forms.SendKeys]::SendWait('^a{DELETE}')
      $read = Read-NotepadText $script:owned.Id
      if ($read.ok -ne $true) { throw "The cleared editor could not be read: $($read.error)" }
      if (-not [string]::IsNullOrWhiteSpace($read.text)) { throw 'The injected keys did not clear the Notepad editor' }
    } catch {
      return @{ error = $_.Exception.Message }
    }
    $before = @(Get-DeliveryMs $metrics).Count
    $fed = Read-Thalvi feed $wav
    if ($fed.ok -ne $true) { throw "thalvi-desktop feed was refused: $($fed | ConvertTo-Json -Compress)" }
    Wait-Until {
      $read = Read-NotepadText $script:owned.Id
      $read.ok -eq $true -and
        (ConvertTo-DictationComparable $read.text) -eq (ConvertTo-DictationComparable $expected)
    } 'Notepad to show the timing fixture' 180
    Wait-Until { @(Get-DeliveryMs $metrics).Count -gt $before } 'the Notepad delivery timing' 30
    return @{ ms = (Get-DeliveryMs $metrics | Select-Object -Last 1) }
  }

  function Set-CorrectionLearning([bool]$Enabled) {
    $change = @{ stt = @{ learn_from_corrections = $Enabled } } | ConvertTo-Json -Compress
    $reply = Read-Thalvi settings set $change
    if ($reply.ok -ne $true) { throw "Could not set Learn from my corrections: $($reply | ConvertTo-Json -Compress)" }
  }

  function Invoke-Clipboard([string]$Mode) {
    $helper = Join-Path $PSScriptRoot 'e2e/windows/clipboard.ps1'
    $output = & powershell.exe -NoProfile -NonInteractive -STA -File $helper -Mode $Mode -Text $mine -Html $mineHtml 2>&1 | Out-String
    $line = @($output -split '\r?\n' | Where-Object { $_.Trim().StartsWith('{') } | Select-Object -Last 1)
    if (-not $line) { return [pscustomobject]@{ ok = $false; text = ''; html = ''; error = $output } }
    return $line | ConvertFrom-Json
  }

  try {
    $wav = Join-Path $PSScriptRoot 'e2e/fixtures/dictation-feed.wav'
    $expectedFile = Join-Path $PSScriptRoot 'e2e/fixtures/dictation.txt'
    if (-not (Test-Path -LiteralPath $wav)) { throw "the dictation fixture is missing: $wav" }
    if (-not (Test-Path -LiteralPath $expectedFile)) { throw "the expected transcript is missing: $expectedFile" }
    $wav = (Resolve-Path -LiteralPath $wav).Path
    $expected = Get-Content -LiteralPath $expectedFile -Raw

    try {
      Wait-Until {
        $state = Read-Thalvi state
        $script:readyState = $state | ConvertTo-Json -Compress
        return $state.ok -eq $true -and $state.state -ne 'loading'
      } 'the app to finish loading Nemotron' 1500
    } catch {
      if ($_.Exception.Message -notlike 'timed out waiting for*') { throw }
      throw "timed out waiting for the app to finish loading Nemotron. Last state: $script:readyState"
    }
    $download = Read-Thalvi model-download speech nemotron_160ms
    if ($download.ok -ne $true) {
      $reason = [string]$download.error
      if ($reason -notlike '*already being downloaded*') {
        throw "thalvi-desktop model-download speech nemotron_160ms was refused: $reason"
      }
      Wait-Until {
        $listed = Read-Thalvi models
        $model = @($listed.models) | Where-Object { $_.kind -eq 'speech' -and $_.name -eq 'nemotron_160ms' } | Select-Object -First 1
        $model.downloaded -eq $true
      } 'the Nemotron model to finish downloading' 1500
    }
    try {
      Wait-Until {
        $state = Read-Thalvi state
        $script:readyState = $state | ConvertTo-Json -Compress
        Test-FileFeedReady $state
      } 'the Nemotron recognizer to be ready' 300
    } catch {
      if ($_.Exception.Message -notlike 'timed out waiting for*') { throw }
      throw "timed out waiting for the Nemotron recognizer to be ready. Last state: $script:readyState"
    }

    $seen = @(Get-Process -Name notepad -ErrorAction SilentlyContinue | ForEach-Object Id)
    Start-Process notepad.exe | Out-Null
    Wait-Until {
      $candidate = @(Get-Process -Name notepad -ErrorAction SilentlyContinue) |
        Where-Object { $seen -notcontains $_.Id -and $_.ProcessName -eq 'notepad' -and ([Windows]::Of([uint32]$_.Id) -match 'visible ') } |
        Select-Object -First 1
      if ($null -eq $candidate) { return $false }
      $script:owned = $candidate
      return $true
    } 'an owned Notepad window' 30
    try {
      Wait-Until {
        try {
          $text = Focus-NotepadEditor
        } catch {
          $script:readError = $_.Exception.Message
          return $false
        }
        if (-not [string]::IsNullOrWhiteSpace($text)) { throw "Notepad was not empty before dictation: '$text'" }
        return $true
      } "Notepad's focused editor to be readable" 30
    } catch {
      if ($_.Exception.Message -notlike 'timed out waiting for*') { throw }
      throw "Could not read Notepad's focused editor. Last reader error: $script:readError"
    }
    Save-Screen 'notepad'

    try {
      Start-AnnouncementLog
      $script:listening = $true
    } catch {
      $script:listenError = $_.Exception.Message
    }
    $set = Invoke-Clipboard Set
    $clipboardSet = $set.ok -eq $true -and $set.text -eq $mine -and $set.html -like "*$mineHtml*"
    $taskbar = @{ focused = $false; output = '' }
    try {
      $taskbar.focused = [Windows]::FocusTaskbar()
      $taskbar.output = "foreground class after the attempt: $([Windows]::ForegroundClass())"
    } catch {
      $taskbar.output = $_ | Out-String
    }
    $taskbarNote = if ($taskbar.focused) {
      'Taskbar focus step: run — the taskbar was in front before delivery.'
    } else {
      "Taskbar focus step: not run — $($taskbar.output.Trim())"
    }
    Write-Output $taskbarNote
    Set-Content -LiteralPath (Join-Path $OutDir 'shell-taskbar.txt') -Value $taskbarNote -Encoding utf8
    if ($env:GITHUB_STEP_SUMMARY) {
      Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value $taskbarNote -Encoding utf8
    }

    $metrics = Join-Path $env:LOCALAPPDATA 'thalvi\recordings\metrics.jsonl'
    $before = @(Get-DeliveryMs $metrics).Count
    $fed = Read-Thalvi feed $wav
    if ($fed.ok -ne $true) { throw "thalvi-desktop feed was refused: $($fed | ConvertTo-Json -Compress)" }
    $script:shellNotice = ''
    try {
      Wait-Until {
        $read = Read-NotepadText $script:owned.Id
        if ($read.ok -eq $true) {
          $script:actual = [string]$read.text
          $script:readError = ''
          if ((ConvertTo-DictationComparable $script:actual) -eq (ConvertTo-DictationComparable $expected)) { return $true }
        } else {
          $script:readError = [string]$read.error
        }
        if ($taskbar.focused) {
          try {
            $state = Read-Thalvi state
            if ([string]$state.notice -match 'desktop was in front') {
              $script:shellNotice = [string]$state.notice
              return $true
            }
          } catch {}
        }
        return $false
      } 'Notepad to show the dictation or a copied notice' 180
    } catch {
      if ($_.Exception.Message -notlike 'timed out waiting for*') { throw }
      if (-not $script:shellNotice) {
        try { Assert-DictationText -Actual $script:actual -Expected $expected } catch {
          $detail = $_.Exception.Message
          if ($script:readError) { $detail = "$detail Last reader error: $script:readError" }
          throw $detail
        }
      }
      throw
    }
    if ($script:shellNotice) {
      Write-Output "Taskbar delivery notice: $script:shellNotice"
      Set-Content -LiteralPath (Join-Path $OutDir 'shell-notice.txt') -Value $script:shellNotice -Encoding utf8
      Write-StepNote 'Clipboard restore after the paste: not run, the desktop was in front, so the dictation was only copied.'
    } else {
      Assert-DictationText -Actual $script:actual -Expected $expected
      if ($clipboardSet) {
        try {
          Wait-Until {
            $script:held = Invoke-Clipboard Read
            $script:held.ok -eq $true -and $script:held.text -eq $mine -and $script:held.html -like "*$mineHtml*"
          } 'the clipboard to hold its HTML and text again after the paste' 10
        } catch {
          if ($_.Exception.Message -notlike 'timed out waiting for*') { throw }
          throw "The clipboard was not put back after the paste. Last read: $($script:held | ConvertTo-Json -Compress)"
        }
        Write-StepNote 'Clipboard restore after the paste: HTML and text are back.'
      } else {
        Write-StepNote "Clipboard restore after the paste: not run, this session's clipboard could not be set: $($set | ConvertTo-Json -Compress)"
      }
    }

    if ($script:listening) {
      try {
        Wait-Until { @(Get-Announcement $app.Id | Where-Object { $_.Text -like 'Sent to *' -or ($script:shellNotice -and $_.Text -like 'Copied*') }).Count -gt 0 } 'the delivery announcement' 30
      } catch {
        if ($_.Exception.Message -notlike 'timed out waiting for*') { throw }
        throw "Thalvi announced no delivery to screen readers. It announced: $((Get-Announcement $app.Id).Text -join ' | ')"
      }
      Wait-Until { (Get-CaptureSpan $metrics).Count -gt 0 } 'the capture to be recorded in metrics.jsonl' 30
      $spans = Get-CaptureSpan $metrics
      $heard = Get-Announcement $app.Id
      $said = ($heard | ForEach-Object { "$($_.Text) (+$($_.At - $spans[0].Start) ms)" }) -join ' | '
      $during = @($heard | Where-Object { $at = $_.At; @($spans | Where-Object { $at -gt $_.Start -and $at -lt $_.End }).Count -gt 0 })
      if ($during.Count -gt 0) {
        $spanText = ($spans | ForEach-Object { "$($_.Start)..$($_.End)" }) -join ', '
        throw "Thalvi announced while the capture ran ($spanText ms): $(($during | ForEach-Object { "$($_.At) $($_.Text)" }) -join ' | ')"
      }
      $words = ConvertTo-DictationComparable $expected
      if (@($heard | Where-Object { (ConvertTo-DictationComparable $_.Text).Contains($words) }).Count -gt 0) {
        throw "Thalvi announced the dictated text. It announced: $said"
      }
      Write-StepNote "Screen-reader announcements, ms from the capture's start ($([math]::Round($spans[0].End - $spans[0].Start)) ms long): $said"
    } else {
      Write-StepNote "Screen-reader announcement check: not run. The session could not listen for UI Automation events: $script:listenError"
    }

    if (-not $script:shellNotice) {
      $null = Focus-NotepadEditor
      Add-Type -AssemblyName System.Windows.Forms
      [System.Windows.Forms.SendKeys]::SendWait('^{END}+{ENTER}')
      $fed = Read-Thalvi feed $wav
      if ($fed.ok -ne $true) { throw "thalvi-desktop feed was refused: $($fed | ConvertTo-Json -Compress)" }
      $script:line = ''
      Wait-Until {
        $read = Read-NotepadText $script:owned.Id
        if ($read.ok -ne $true) { return $false }
        $lines = @(([string]$read.text) -split '\r\n|\r|\n')
        $script:line = $lines[-1]
        $lines.Count -gt 1 -and (ConvertTo-DictationComparable $script:line) -eq (ConvertTo-DictationComparable $expected)
      } 'Notepad to show a dictation on a line of its own' 180
      if ($script:line -match '^\s') {
        throw "A dictation after Shift+Enter starts with a space: $($script:line | ConvertTo-Json -Compress)"
      }
      Write-StepNote 'Dictation after Shift+Enter: passed. The new line starts without a space.'
    }

    $history = Join-Path $env:LOCALAPPDATA 'thalvi\history.json'
    # A fresh paste, edited at once, so no earlier check can move focus and end its watch first.
    [Windows]::StartForegroundLog()
    $steps = [System.Collections.Generic.List[string]]::new()
    function Add-Step([string]$Name) { $steps.Add("$([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()) $Name") }
    $learningOn = Invoke-NotepadPaste
    Add-Step 'paste seen'
    $afterPaste = [Windows]::ForegroundClass()
    if ($learningOn.error) {
      $null = [Windows]::StopForegroundLog()
      throw "Correction check: not run. The session could not paste into the Notepad editor. $($learningOn.error)"
    } else {
      $injectError = ''
      $focusLost = ''
      $edited = ''
      try {
        $read = Read-NotepadText $script:owned.Id
        if ($read.ok -ne $true) { throw "The pasted Notepad text could not be read: $($read.error)" }
        $original = [string]$read.text
        $beforeEdit = [Windows]::ForegroundClass()
        if ($beforeEdit -ne 'Notepad') { $focusLost = $beforeEdit; throw 'focus left Notepad' }
        Add-Type -AssemblyName System.Windows.Forms
        [System.Windows.Forms.SendKeys]::SendWait('^{HOME}')
        # A paste that continues another starts with a space, which is not part of the first word.
        $lead = $original.Length - $original.TrimStart().Length
        if ($lead) { [System.Windows.Forms.SendKeys]::SendWait("{RIGHT $lead}") }
        [System.Windows.Forms.SendKeys]::SendWait('^+{RIGHT}')
        [System.Windows.Forms.SendKeys]::SendWait('Zed ')
        Add-Step 'keys sent'
        $read = Read-NotepadText $script:owned.Id
        if ($read.ok -ne $true) { throw "The edited Notepad text could not be read: $($read.error)" }
        $edited = [string]$read.text
        Add-Step 'edit read back'
        $expectedEdit = (ConvertTo-DictationComparable $expected) -replace '^\S+', 'zed'
        if ((ConvertTo-DictationComparable $edited) -ne $expectedEdit) {
          throw 'The injected keys did not replace the first word of the pasted text in Notepad'
        }
        # Windows names no foreground window for a moment while it switches.
        $null = [Windows]::FocusTaskbar()
        try {
          Wait-Until { [Windows]::ForegroundClass() -eq 'Shell_TrayWnd' } 'the taskbar' 5
        } catch {
          throw "The taskbar could not be brought to the front. Foreground class: $([Windows]::ForegroundClass())"
        }
        Add-Step 'taskbar in front'
      } catch {
        $injectError = $_.Exception.Message
      }
      Start-Sleep -Milliseconds 600
      $foregrounds = [Windows]::StopForegroundLog()
      $watches = @(Get-Content -LiteralPath $metrics -ErrorAction SilentlyContinue | ForEach-Object { $_ | ConvertFrom-Json } |
        Where-Object { $_.event -in 'desktop_field_watch', 'desktop_host_call' } |
        ForEach-Object { "$($_.ts_ms) $($_.event) $($_.call)$($_.outcome)/$($_.end) reads=$($_.reads)" } | Select-Object -Last 6)
      Write-StepNote "Correction check timeline (unix ms). Steps: $($steps -join '; '). Foreground: $foregrounds. Metrics: $($watches -join '; ')"
      if ($focusLost) {
        throw "Focus left Notepad between the paste and the edit, which ends the field watch. Foreground after the paste: $afterPaste; before the edit: $focusLost. Last field watch (outcome/end): $(Get-LearnOutcome $metrics)."
      }
      if ($injectError) {
        $skipped = "Correction check: not run. The session could not edit the field and move focus. $injectError"
        # The only reasons that leave the job green: Windows decides who may take the foreground.
        $mayNotRun = @('The taskbar could not be brought to the front.')
        if (-not ($mayNotRun | Where-Object { $injectError.StartsWith($_) })) { throw $skipped }
        Write-StepNote $skipped
      } else {
        try {
          Wait-Until {
            $entry = Get-NewestHistoryEntry $history
            $null -ne $entry -and $entry.corrected -and
              (ConvertTo-DictationComparable ([string]$entry.text)) -eq (ConvertTo-DictationComparable $original) -and
              (ConvertTo-DictationComparable ([string]$entry.corrected)) -eq (ConvertTo-DictationComparable $edited)
          } 'the corrected text in the newest History entry' 30
        } catch {
          $entry = Get-NewestHistoryEntry $history
          $shown = { param($Text) ([string]$Text | ConvertTo-Json -Compress) }
          throw "$($_.Exception.Message). Last field watch (outcome/end): $(Get-LearnOutcome $metrics). Foreground after the paste: $afterPaste. Fixture text only: History text $(& $shown $entry.text), History corrected $(& $shown $entry.corrected), Notepad before the edit $(& $shown $original), after $(& $shown $edited)."
        }
        Wait-Until { (Get-LearnOutcome $metrics) -like 'corrected/*' } 'the learn outcome in metrics.jsonl' 30
        Write-StepNote "Correction check: passed. History's newest entry has the edited text and the watch recorded corrected."
      }
      # High risk: #875 - the watched field must never reach the app's logs.
      foreach ($name in 'app.log', 'app.err') {
        $log = [string](Get-Content -LiteralPath (Join-Path $OutDir $name) -Raw)
        if ($log.Contains($original.Trim()) -or $log.Contains($edited.Trim())) {
          throw "A watched field reached $name"
        }
      }
      Write-StepNote 'Watched field check: passed. Neither app log holds it.'

      Set-CorrectionLearning $false
      try {
        $learningOff = Invoke-NotepadPaste
      } finally {
        Set-CorrectionLearning $true
      }
      if ($learningOff.error) {
        Write-StepNote "Delivery timing with learning on: $($learningOn.ms) ms. Delivery timing without learning: not run. $($learningOff.error)"
      } else {
        $delta = $learningOn.ms - $learningOff.ms
        Write-StepNote "Notepad deliver host call with learning on: $($learningOn.ms) ms. With learning off: $($learningOff.ms) ms. On minus off: $delta ms."
      }
    }
    . (Join-Path $PSScriptRoot 'e2e/windows/control.ps1')
  } finally {
    if ($script:listening) {
      [Announcements]::Heard.ToArray() | ForEach-Object { "$($_.Item1)`t$($_.Item2)`t$($_.Item3)" } |
        Set-Content -LiteralPath (Join-Path $OutDir 'announcements.txt') -Encoding utf8
      [Announcements]::Stop()
    }
    try {
      $metrics = Join-Path $env:LOCALAPPDATA 'thalvi\recordings\metrics.jsonl'
      $kept = Join-Path $OutDir 'metrics.jsonl'
      if (Test-Path -LiteralPath $metrics) {
        Copy-Item -LiteralPath $metrics -Destination $kept -Force
      } else {
        Set-Content -LiteralPath $kept -Value 'metrics.jsonl was not written' -Encoding utf8
      }
      Set-Content -LiteralPath (Join-Path $OutDir 'notepad.txt') -Value $script:actual -Encoding utf8
      Save-Screen 'delivery'
    } finally {
      if ($null -ne $script:owned) {
        Stop-Process -Id $script:owned.Id -Force -ErrorAction SilentlyContinue
        try { [void]$script:owned.WaitForExit(5000) } catch {}
      }
      $beep = 'The file-input smoke test does not measure start-beep, end-beep, or hold-release timing.'
      Write-Output $beep
      if ($env:GITHUB_STEP_SUMMARY) {
        Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value $beep -Encoding utf8
      }
    }
  }
}

$previousRustLog = $env:RUST_LOG
$env:RUST_LOG = 'warn,thalvi_desktop::learn=trace,thalvi_desktop::host::windows::field=trace'
try {
  $app = Start-Process $exe -PassThru `
    -RedirectStandardOutput (Join-Path $OutDir 'app.log') -RedirectStandardError (Join-Path $OutDir 'app.err')
} finally {
  $env:RUST_LOG = $previousRustLog
}
try {
  $log = Join-Path $OutDir 'app.log'
  Wait-Until { (Get-Content $log -Raw -ErrorAction SilentlyContinue) -match 'Transcribing through' } 'the app to finish starting'
  Get-Content $log

  python (Join-Path $PSScriptRoot 'e2e/windows/terminal.py') $exe $app.Id $OutDir
  if ($LASTEXITCODE -ne 0) { throw "the terminal check exited with $LASTEXITCODE" }

  Invoke-FileDelivery
  Wait-Until {
    if ($app.HasExited) { throw "the app exited with $($app.ExitCode)" }
    if ([Windows]::Of($app.Id) -contains 'visible Thalvi settings') { return $true }
    $relaunch = Start-Process $exe -PassThru
    if (-not $relaunch.WaitForExit(5000)) { $relaunch.Kill() }
    [Windows]::Of($app.Id) -contains 'visible Thalvi settings'
  } 'the Settings window' 45
  Save-Screen 'settings'
  if ($app.HasExited) { throw "the app exited with $($app.ExitCode)" }
  'The app is running and its Settings window is open.'
} finally {
  'Windows at the end:'
  [Windows]::Of($app.Id)
  Save-Screen 'final'
  if (-not $app.HasExited) { Stop-Process -Id $app.Id -Force }
}
