# Runs inside Invoke-FileDelivery, with its owned Notepad and clipboard helpers.
function Test-ControlReady {
  $state = Read-Thalvi state
  return $state.ok -and !$state.paused -and $state.recognizer.kind -eq 'open_ai' -and
    $state.recognizer.status -eq 'ready' -and
    ($state.state -eq 'keyboard' -or
      ($state.state -eq 'failed' -and $state.failure.headline -match '^(No microphone found|Microphone not connected)'))
}

# The runner must have no Spotify association. Never displace or open a real player.
$protocol = 'HKCU:\Software\Classes\spotify'
if ((Test-Path 'Registry::HKEY_CLASSES_ROOT\spotify') -or
    (Test-Path 'HKCU:\Software\Microsoft\Windows\Shell\Associations\UrlAssociations\spotify\UserChoice')) {
  throw 'The Control smoke test requires a clean runner without a Spotify handler'
}
$source = Join-Path $OutDir 'player.cs'
$playerExe = Join-Path (Resolve-Path $OutDir).Path 'Spotify.exe'
$receipt = Join-Path $OutDir 'control.uri'
if (Test-Path $receipt) { throw 'The Control fixture receipt already exists' }
Set-Content -LiteralPath $source -Value @'
using System.Windows.Forms;
class Player {
  [System.STAThread] static void Main(string[] args) {
    var receipt = System.IO.Path.Combine(Application.StartupPath, "control.uri");
    bool exact = args.Length == 1 && args[0] == "spotify:search:One";
    System.IO.File.AppendAllText(receipt, (exact ? "One" : "unexpected") + System.Environment.NewLine);
    var player = new Form { Text = "Thalvi control fixture" };
    player.Controls.Add(new Button { Text = "Log in" });
    Application.Run(player);
  }
}
'@
& "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:winexe "/out:$playerExe" /reference:System.Windows.Forms.dll $source
if ($LASTEXITCODE) { throw 'Could not build the Control window fixture' }
$server = $null
New-Item -Path $protocol | Out-Null
try {
  New-ItemProperty -LiteralPath $protocol -Name 'URL Protocol' -Value '' -PropertyType String | Out-Null
  $command = (Get-Item -LiteralPath $protocol).Name + '\shell\open\command'
  [Microsoft.Win32.Registry]::SetValue($command, '', ('"{0}" "%1"' -f $playerExe))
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
  # Start-Process launched the app with this runner's token. High integrity must refuse dispatch.
  $groups = whoami.exe /groups /fo csv /nh
  if ($LASTEXITCODE) { throw 'Could not determine the smoke runner integrity level' }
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
      # Silence must settle the request without a second press.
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
      if ($stop) {
        if (Test-Path $receipt) { throw 'Stop dispatched a Spotify search' }
      } elseif ($elevated) {
        Wait-Until {
          @(Get-Announcement $app.Id | Where-Object {
            $_.At -ge $releasedAt -and $_.Text -eq "Control can't verify that this window is safe to control at normal permissions."
          }).Count -gt 0
        } 'the elevated Control refusal'
        if (Test-Path $receipt) { throw 'Elevated Control dispatched a Spotify search' }
        if (Select-String -LiteralPath $metrics -SimpleMatch 'spotify.search' -Quiet) {
          throw 'Elevated Control tried to open a Spotify URI'
        }
      } else {
        Wait-Until {
          $player = Get-Process -Name Spotify -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $playerExe }
          $player -and $player.MainWindowHandle -ne 0 -and [Windows]::Foreground() -eq $player.MainWindowHandle
        } 'the unstopped switch to the player'
        if ((Get-Content -LiteralPath $receipt -Raw).Trim() -cne 'One') { throw 'Expected exactly one search for One' }
      }
    } finally {
      $changes = [Windows]::StopForegroundLog()
    }
    if (($stop -or $elevated) -and $changes -match '\(Spotify\)') { throw "Control unexpectedly switched windows: $changes" }
    if ([Windows]::GetClipboardSequenceNumber() -ne $sequence) { throw 'Control wrote to the clipboard' }
    if ((Focus-NotepadEditor) -cne $before) { throw 'Control changed the Notepad text' }
  }
  if ($elevated) {
    Write-StepNote 'Alt+C stopped a held final. The elevated runner refused the unstopped request before search. Notepad and clipboard unchanged.'
  } else {
    Write-StepNote 'Alt+C stopped a held final. Only the unstopped request searched for One and focused the fixture. Notepad and clipboard unchanged.'
  }
} finally {
  if ($server) { Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue }
  try {
    Remove-Item -LiteralPath $protocol -Recurse -Force
  } finally {
    Get-Process -Name Spotify -ErrorAction SilentlyContinue |
      Where-Object { $_.Path -eq $playerExe } | Stop-Process -Force -ErrorAction SilentlyContinue
  }
}
