# Runs inside Invoke-FileDelivery, with its owned Notepad and clipboard helpers.
function Test-ControlReady {
  $state = Read-Thalvi state
  return $state.ok -and !$state.paused -and $state.recognizer.kind -eq 'open_ai' -and
    $state.recognizer.status -eq 'ready' -and
    ($state.state -eq 'keyboard' -or
      ($state.state -eq 'failed' -and $state.failure.headline -match '^(No microphone found|Microphone not connected)'))
}

# An unfamiliar app name with one observable window.
$source = Join-Path $OutDir 'player.cs'
$playerExe = Join-Path $OutDir 'Leaflet.exe'
Set-Content -LiteralPath $source -Value @'
using System.Windows.Forms;
class Player {
  [System.STAThread] static void Main() {
    var window = new Form { Text = "Preview fixture" };
    var page = new Label { Text = "Page 1", Top = 60 };
    var next = new Button { Text = "Last" };
    next.Click += (sender, e) => window.Text = "Unexpected action";
    window.Controls.Add(page);
    window.Controls.Add(next);
    Application.Run(window);
  }
}
'@
& "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:winexe "/out:$playerExe" /reference:System.Windows.Forms.dll $source
if ($LASTEXITCODE) { throw 'Could not build the Control window fixture' }
$player = Start-Process $playerExe -PassThru
$server = $null
try {
  Wait-Until { $player.Refresh(); $player.MainWindowHandle -ne 0 } 'the player fixture'
  $ready = Join-Path $OutDir 'control.ready'
  $hold = Join-Path $OutDir 'control.hold'
  $reply = Join-Path $OutDir 'control.reply'
  $requests = Join-Path $OutDir 'control.jsonl'
  Set-Content -LiteralPath $reply -Value 'Open Leaflet and go to the last page' -Encoding ascii
  $fake = Join-Path $PSScriptRoot '../fake-openai'
  $server = Start-Process python -ArgumentList @("`"$fake`"", '--port', '18083', '--log', "`"$requests`"", '--ready', "`"$ready`"", '--hold', "`"$hold`"", '--reply', "`"$reply`"") -PassThru -WindowStyle Hidden
  Wait-Until { Test-Path $ready } 'the loopback recognizer'
  $change = '{"desktop_control":true,"wake":{"enabled":false},"stt":{"entries":[{"kind":"open_ai","id":"upload","name":"Upload","active":true,"address":"http://127.0.0.1:18083/v1","model":"fake"}]}}'
  $saved = Read-Thalvi settings set $change
  if (!$saved.ok) { throw "Control settings refused: $($saved.error)" }
  Wait-Until { Test-ControlReady } 'the file recognizer'
  $groups = whoami.exe /groups /fo csv /nh
  if ($LASTEXITCODE) { throw 'Could not determine the runner integrity level' }
  $elevated = [bool]($groups -match '"S-1-16-12288"')
  # Keep the lead-in for the hotkey, but silence the separate wake phrase.
  $spoken = Join-Path $OutDir 'control.wav'
  @'
import sys, wave
with wave.open(sys.argv[1]) as source, wave.open(sys.argv[2], "wb") as target:
    target.setparams(source.getparams())
    target.writeframes(bytes(len(source.readframes(source.getframerate()))))
    target.writeframes(source.readframes(source.getnframes()))
'@ | python - $wav $spoken
  if ($LASTEXITCODE) { throw 'Could not prepare the single command' }
  foreach ($stop in $true, $false) {
    $before = Focus-NotepadEditor
    $sequence = [Windows]::GetClipboardSequenceNumber()
    Set-Content -LiteralPath $hold -Value 'wait'
    $count = if ($stop) { 1 } else { 2 }
    [Windows]::StartForegroundLog()
    try {
      $feeding = Start-Process $exe -ArgumentList @('feed', "`"$spoken`"") -PassThru -WindowStyle Hidden
      Wait-Until { (Read-Thalvi state).feeding } 'the command audio'
      [System.Windows.Forms.SendKeys]::SendWait('%c')
      Wait-Until { (Read-Thalvi state).state -eq 'capturing' } 'Alt+C to start Control'
      if (!$feeding.WaitForExit(30000) -or $feeding.ExitCode) { throw 'Control feed failed' }
      Wait-Until { (Test-Path $requests) -and @(Select-String -Path $requests -Pattern '"held": true' -ErrorAction SilentlyContinue).Count -eq $count } 'the blocked final'
      if ($stop) {
        $pressedAt = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        [System.Windows.Forms.SendKeys]::SendWait('%c')
        Wait-Until {
          (Test-ControlReady) -and
            @(Get-Announcement $app.Id | Where-Object { $_.At -ge $pressedAt -and $_.Text -eq 'Stopped.' }).Count -gt 0
        } 'Stop before the recognizer answers' 5
      }
      $releasedAt = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
      Remove-Item -LiteralPath $hold
      Wait-Until { (Test-Path $requests) -and @(Select-String -Path $requests -Pattern '"answered"').Count -eq $count } 'the final transcript'
      if (!$stop) {
        if ($elevated) {
          Wait-Until {
            @(Get-Announcement $app.Id | Where-Object {
              $_.At -ge $releasedAt -and $_.Text -eq 'Control paused. Start again when ready.'
            }).Count -gt 0
          } 'refusal in the elevated session'
        } else {
          Wait-Until { [Windows]::Foreground() -eq $player.MainWindowHandle } 'the named fixture to receive focus'
        }
      }
    } finally {
      $changes = [Windows]::StopForegroundLog()
    }
    if (($stop -or $elevated) -and $changes -match '\(Leaflet\)') { throw "Stop allowed a foreground change: $changes" }
    $player.Refresh()
    if ($player.MainWindowTitle -ne 'Preview fixture') { throw 'Preview invoked a button' }
    if ([Windows]::GetClipboardSequenceNumber() -ne $sequence) { throw 'Control wrote to the clipboard' }
    if ((Focus-NotepadEditor) -cne $before) { throw 'Control changed the Notepad text' }
  }
  Write-StepNote 'Injected Alt+C stopped a held Control final. Checked foreground permissions and no button invocation. Notepad and clipboard unchanged.'
} finally {
  if ($server) { Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue }
  Stop-Process -Id $player.Id -Force -ErrorAction SilentlyContinue
}
