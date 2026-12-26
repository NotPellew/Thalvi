# Runs inside Invoke-FileDelivery, with its owned Notepad and clipboard helpers.
function Test-ControlReady {
  $state = Read-Thalvi state
  return $state.ok -and !$state.paused -and $state.recognizer.kind -eq 'open_ai' -and
    $state.recognizer.status -eq 'ready' -and
    ($state.state -eq 'keyboard' -or
      ($state.state -eq 'failed' -and $state.failure.headline -match '^(No microphone found|Microphone not connected)'))
}

# A local window with the service's process name makes a foreground change observable.
$source = Join-Path $OutDir 'player.cs'
$playerExe = Join-Path $OutDir 'Spotify.exe'
Set-Content -LiteralPath $source -Value @'
using System.Windows.Forms;
class Player {
  [System.STAThread] static void Main() {
    Application.Run(new Form { Text = "Thalvi control fixture" });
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
  Set-Content -LiteralPath $reply -Value 'play One on Spotify' -Encoding ascii
  $fake = Join-Path $PSScriptRoot '../fake-openai'
  $server = Start-Process python -ArgumentList @("`"$fake`"", '--port', '18083', '--log', "`"$requests`"", '--ready', "`"$ready`"", '--hold', "`"$hold`"", '--reply', "`"$reply`"") -PassThru -WindowStyle Hidden
  Wait-Until { Test-Path $ready } 'the loopback recognizer'
  $change = '{"desktop_control":true,"wake":{"enabled":false},"stt":{"entries":[{"kind":"open_ai","id":"upload","name":"Upload","active":true,"address":"http://127.0.0.1:18083/v1","model":"fake"}]}}'
  $saved = Read-Thalvi settings set $change
  if (!$saved.ok) { throw "Control settings refused: $($saved.error)" }
  Wait-Until { Test-ControlReady } 'the file recognizer'
  foreach ($stop in $true, $false) {
    $before = Focus-NotepadEditor
    $sequence = [Windows]::GetClipboardSequenceNumber()
    Set-Content -LiteralPath $hold -Value 'wait'
    $count = if ($stop) { 1 } else { 2 }
    [Windows]::StartForegroundLog()
    try {
      $feeding = Start-Process $exe -ArgumentList @('feed', "`"$wav`"") -PassThru -WindowStyle Hidden
      Wait-Until { (Read-Thalvi state).feeding } 'the command audio'
      [System.Windows.Forms.SendKeys]::SendWait('%c')
      Wait-Until { (Read-Thalvi state).state -eq 'capturing' } 'Alt+C to start Control'
      if (!$feeding.WaitForExit(30000) -or $feeding.ExitCode) { throw 'Control feed failed' }
      [System.Windows.Forms.SendKeys]::SendWait('%c')
      Wait-Until { (Test-Path $requests) -and @(Select-String -Path $requests -Pattern '"held": true' -ErrorAction SilentlyContinue).Count -eq $count } 'the blocked final'
      if ($stop) {
        $pressedAt = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        [System.Windows.Forms.SendKeys]::SendWait('%c')
        Wait-Until {
          (Test-ControlReady) -and
            @(Get-Announcement $app.Id | Where-Object { $_.At -ge $pressedAt -and $_.Text -eq 'Stopped.' }).Count -gt 0
        } 'Stop before the recognizer answers' 5
      }
      Remove-Item -LiteralPath $hold
      Wait-Until { (Test-Path $requests) -and @(Select-String -Path $requests -Pattern '"answered"').Count -eq $count } 'the final transcript'
      if (!$stop) { Wait-Until { [Windows]::Foreground() -eq $player.MainWindowHandle } 'the unstopped switch to the player' }
    } finally {
      $changes = [Windows]::StopForegroundLog()
    }
    if ($stop -and $changes -match '\(Spotify\)') { throw "Stop allowed a foreground change: $changes" }
    if ([Windows]::GetClipboardSequenceNumber() -ne $sequence) { throw 'Control wrote to the clipboard' }
    if ((Focus-NotepadEditor) -cne $before) { throw 'Control changed the Notepad text' }
  }
  Write-StepNote 'Injected Alt+C stopped a held Control final. Only the unstopped request focused the fixture. Notepad and clipboard unchanged.'

  # A spoken phrase switches to Notepad while its only window is minimized.
  # The clip is silent for 0.9 s after the wake word, longer than the default paste pause.
  $change = '{"wake":{"enabled":true},"ending_pause":{"paste":2},"apps":{"notepad":{"executables":["notepad.exe"]}},"scripts":[{"phrase":"switch to notepad","action":"focus_app","destination":"notepad"}]}'
  $saved = Read-Thalvi settings set $change
  if (!$saved.ok) { throw "Script settings refused: $($saved.error)" }
  Wait-Until {
    $state = Read-Thalvi state
    $state.ok -and $state.recognizer.status -eq 'ready' -and $state.state -in 'listening', 'failed'
  } 'the wake listener'
  $script:owned.Refresh()
  $notepad = $script:owned.MainWindowHandle
  [void][Windows]::ShowWindow($notepad, 6)
  Wait-Until { [Windows]::IsIconic($notepad) -and [Windows]::Foreground() -ne $notepad } 'Notepad to be minimized'
  Set-Content -LiteralPath $reply -Value 'switch to notepad do that' -Encoding ascii
  $fed = Read-Thalvi feed $wav
  if ($fed.ok -ne $true) { throw "thalvi-desktop feed was refused: $($fed | ConvertTo-Json -Compress)" }
  Wait-Until { ![Windows]::IsIconic($notepad) -and [Windows]::Foreground() -eq $notepad } 'the spoken switch to restore the minimized Notepad'
  Write-StepNote 'A spoken phrase restored the minimized Notepad and brought it to the front.'
} finally {
  if ($server) { Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue }
  Stop-Process -Id $player.Id -Force -ErrorAction SilentlyContinue
}
