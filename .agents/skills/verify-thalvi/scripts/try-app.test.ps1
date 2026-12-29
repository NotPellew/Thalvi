# Exercises try-app.ps1's journal, machine lock and restore with temporary folders, a test registry key
# and a stub app. Windows PowerShell 5.1; ASCII only.

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false
$OutputEncoding = [Console]::OutputEncoding

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$tryScript = Join-Path $here 'try-app.ps1'
$scratch = Join-Path ([System.IO.Path]::GetTempPath()) ('thalvi-try-app-test-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force -Path $scratch | Out-Null

$env:THALVI_TRY_APP_STATE_DIR = Join-Path $scratch 'state'
$env:THALVI_TRY_APP_DATA_DIR = Join-Path $scratch 'data'
$regBase = 'HKCU:\Software\ThalviTryAppTest\' + [guid]::NewGuid().ToString('N').Substring(0, 8)
$env:THALVI_TRY_APP_REG_BASE = $regBase
$env:THALVI_TRY_APP_LOCK_SECONDS = '20'

$script:Failures = 0
$script:Passes = 0
$script:Processes = @()
$script:StubDir = Join-Path $scratch 'stub'
$script:StubExe = Join-Path $scratch 'stub.exe'
$script:StubBuilt = $false

function Pass([string]$Name) {
  $script:Passes++
  Write-Output "PASS $Name"
}

function Fail([string]$Name) {
  $script:Failures++
  Write-Output "FAIL $Name"
}

function Check([bool]$Condition, [string]$Name) {
  if ($Condition) { Pass $Name } else { Fail $Name }
}

function Stop-TrackedProcesses {
  foreach ($process in $script:Processes) {
    if ($null -ne $process) {
      try {
        if (-not $process.HasExited) { Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue }
      } catch {}
    }
  }
  $script:Processes = @()
}

function Clear-TestState {
  Stop-TrackedProcesses
  if (Test-Path -LiteralPath $script:StateRoot) {
    Remove-Item -LiteralPath $script:StateRoot -Recurse -Force -ErrorAction SilentlyContinue
  }
  if (Test-Path -LiteralPath $script:DataDir) {
    Remove-Item -LiteralPath $script:DataDir -Recurse -Force -ErrorAction SilentlyContinue
  }
  Get-ChildItem -LiteralPath $scratch -Filter 'data.try-app-saved-*' -Directory -ErrorAction SilentlyContinue |
    ForEach-Object { Remove-Item -LiteralPath $_.FullName -Recurse -Force -ErrorAction SilentlyContinue }
  foreach ($stubFile in @('started.txt', 'paused.txt')) {
    $path = Join-Path $script:StubDir $stubFile
    if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue }
  }
  if (Test-Path -LiteralPath $script:RunKey) {
    foreach ($name in @((Get-Item -LiteralPath $script:RunKey).GetValueNames())) {
      Remove-ItemProperty -LiteralPath $script:RunKey -Name $name -ErrorAction SilentlyContinue
    }
  }
  if (Test-Path -LiteralPath $script:ApprovedKey) {
    foreach ($name in @((Get-Item -LiteralPath $script:ApprovedKey).GetValueNames())) {
      Remove-ItemProperty -LiteralPath $script:ApprovedKey -Name $name -ErrorAction SilentlyContinue
    }
  }
  New-Item -ItemType Directory -Force -Path $script:StateRoot | Out-Null
}

function Wait-ForFile([string]$Path, [int]$Milliseconds = 5000) {
  $deadline = [DateTime]::UtcNow.AddMilliseconds($Milliseconds)
  while ([DateTime]::UtcNow -lt $deadline) {
    if (Test-Path -LiteralPath $Path) { return $true }
    Start-Sleep -Milliseconds 50
  }
  return (Test-Path -LiteralPath $Path)
}

function Get-LiveProcess {
  $process = Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') `
    -ArgumentList @('-NoProfile', '-Command', 'Start-Sleep -Seconds 120') -PassThru -WindowStyle Hidden
  $script:Processes += $process
  for ($i = 0; $i -lt 50; $i++) {
    $start = Get-ProcessStart $process.Id
    if ($null -ne $start) { return [pscustomobject]@{ Process = $process; Start = $start } }
    Start-Sleep -Milliseconds 20
  }
  throw 'could not start a live holder process'
}

function Write-LiveJournal($Holder, [string]$Worktree) {
  $journal = New-JournalObject 'test'
  $journal.worktree = $Worktree
  $journal.holderPid = ([int]$Holder.Process.Id)
  $journal.holderStart = ([string]$Holder.Start)
  Write-JsonFileAtomic $script:JournalPath $journal
  return $journal
}

function New-LockHelper {
  $path = Join-Path $scratch 'lock-helper.ps1'
  @'
param([string]$TryScript, [string]$Started, [string]$Acquired)
. $TryScript
if ($Started) { [System.IO.File]::WriteAllText($Started, 'started') }
try {
  $journal = Enter-TryAppLock 'test'
  if ($Acquired) { [System.IO.File]::WriteAllText($Acquired, [string]$journal.runId) }
  exit 0
} catch {
  [Console]::Error.WriteLine($_.Exception.Message)
  exit 1
}
'@ | Set-Content -LiteralPath $path -Encoding ascii
  return $path
}

function Start-LockHelper([string]$Helper, [string]$Started, [string]$Acquired, [string]$ErrorFile, [string]$OutFile, [string]$Seconds) {
  $savedSeconds = $env:THALVI_TRY_APP_LOCK_SECONDS
  $env:THALVI_TRY_APP_LOCK_SECONDS = $Seconds
  try {
    $process = Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') `
      -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $Helper,
        '-TryScript', $tryScript, '-Started', $Started, '-Acquired', $Acquired) `
      -PassThru -WindowStyle Hidden -RedirectStandardError $ErrorFile -RedirectStandardOutput $OutFile
    $null = $process.Handle
    $script:Processes += $process
    return $process
  } finally {
    $env:THALVI_TRY_APP_LOCK_SECONDS = $savedSeconds
  }
}

function Build-StubApp {
  if ($script:StubBuilt) { return }
  $source = Join-Path $scratch 'stub.cs'
  @'
using System;
using System.IO;
class Stub {
  static int Main(string[] args) {
    string dir = Environment.GetEnvironmentVariable("TRY_APP_TEST_STUB_DIR");
    if (string.IsNullOrEmpty(dir)) dir = ".";
    string action = args.Length > 0 ? args[0] : "start";
    if (action == "state") {
      Console.WriteLine("{\"ok\":true,\"state\":\"listening\",\"paused\":false}");
      return 0;
    }
    if (action == "pause") {
      File.AppendAllText(Path.Combine(dir, "paused.txt"), "pause\n");
      return 0;
    }
    if (action == "quit") {
      return 0;
    }
    File.AppendAllText(Path.Combine(dir, "started.txt"), action + "\n");
    return 0;
  }
}
'@ | Set-Content -LiteralPath $source -Encoding ascii
  New-Item -ItemType Directory -Force -Path $script:StubDir | Out-Null
  $csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
  $output = & $csc /nologo /target:exe "/out:$($script:StubExe)" $source 2>&1
  if ($LASTEXITCODE -ne 0) { throw "could not build the stub app: $($output -join ' ')" }
  $env:TRY_APP_TEST_STUB_DIR = $script:StubDir
  $script:StubBuilt = $true
}

function Check-RegValue($Actual, [bool]$Exists, [string]$Kind, [string]$Data) {
  if ($null -eq $Actual) { return $false }
  if ([bool]$Actual.exists -ne $Exists) { return $false }
  if (-not $Exists) { return $true }
  if ([string]$Actual.kind -ne $Kind) { return $false }
  if ([string]$Actual.data -ne $Data) { return $false }
  return $true
}

function Test-Arguments {
  $out = & (Join-Path $PSHOME 'powershell.exe') -NoProfile -ExecutionPolicy Bypass -File $tryScript 2>&1
  Check ([int]$LASTEXITCODE -eq 2 -and ($out -join "`n") -match 'usage: try-app') 'try-app.ps1 with no command prints usage and exits 2'
  $out = & (Join-Path $PSHOME 'powershell.exe') -NoProfile -ExecutionPolicy Bypass -File $tryScript check --desktop hyprland 2>&1
  Check ([int]$LASTEXITCODE -eq 1 -and ($out -join "`n") -match 'Windows has one desktop') 'check rejects a Linux desktop on Windows'
  $out = & (Join-Path $PSHOME 'powershell.exe') -NoProfile -ExecutionPolicy Bypass -File $tryScript press 2>&1
  Check ([int]$LASTEXITCODE -eq 1 -and ($out -join "`n") -match 'press takes one control name') 'press without a name fails'
}

function Test-CheckMarker {
  $savedState = $env:THALVI_TRY_APP_STATE_DIR
  $stateDir = Join-Path $scratch 'marker-state'
  $marker = Join-Path $stateDir 'opt-in'
  $env:THALVI_TRY_APP_STATE_DIR = $stateDir
  try {
    $stdoutFile = Join-Path $scratch 'check.out'
    $stderrFile = Join-Path $scratch 'check.err'
    $process = Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') `
      -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $tryScript, 'check') `
      -PassThru -WindowStyle Hidden -RedirectStandardOutput $stdoutFile -RedirectStandardError $stderrFile
    # Windows PowerShell 5.1 reports a null ExitCode for redirected processes unless the handle is cached first.
    $null = $process.Handle
    $null = $process.WaitForExit(60000)
    $errorText = ''
    if (Test-Path -LiteralPath $stderrFile) { $errorText = [System.IO.File]::ReadAllText($stderrFile) }
    $code = $process.ExitCode
    Check ($code -eq 1 -and $errorText -match [regex]::Escape($marker) -and $errorText -match 'New-Item') 'check without the opt-in marker exits 1 and names the marker fix'
  } finally {
    $env:THALVI_TRY_APP_STATE_DIR = $savedState
  }
}

function Test-LockAndJournal {
  $holder = Get-LiveProcess
  $null = Write-LiveJournal $holder $script:Root
  $helper = New-LockHelper
  $started = Join-Path $scratch 'lock-started'
  $acquired = Join-Path $scratch 'lock-acquired'
  $err = Join-Path $scratch 'lock-wait.err'
  $out = Join-Path $scratch 'lock-wait.out'
  $waiter = Start-LockHelper $helper $started $acquired $err $out '15'
  $startedOk = Wait-ForFile $started 5000
  $waited = $startedOk
  if ($startedOk) {
    for ($i = 0; $i -lt 10; $i++) {
      if ($waiter.HasExited -or (Test-Path -LiteralPath $acquired)) { $waited = $false; break }
      Start-Sleep -Milliseconds 50
    }
  }
  Remove-Item -LiteralPath $script:JournalPath -Force
  $finished = $waiter.WaitForExit(10000)
  Check ($waited -and $finished -and $waiter.ExitCode -eq 0 -and (Test-Path -LiteralPath $acquired)) 'a second lock waits for the holder and then acquires'
  Remove-Item -LiteralPath $script:JournalPath -Force -ErrorAction SilentlyContinue

  $holder2 = Get-LiveProcess
  $null = Write-LiveJournal $holder2 $script:Root
  $started2 = Join-Path $scratch 'lock-started2'
  $acquired2 = Join-Path $scratch 'lock-acquired2'
  $err2 = Join-Path $scratch 'lock-timeout.err'
  $out2 = Join-Path $scratch 'lock-timeout.out'
  $timed = Start-LockHelper $helper $started2 $acquired2 $err2 $out2 '1'
  $null = $timed.WaitForExit(10000)
  $errorText = ''
  if (Test-Path -LiteralPath $err2) { $errorText = [System.IO.File]::ReadAllText($err2) }
  Check ($timed.ExitCode -eq 1 -and $errorText -match 'another run holds this machine' -and
    $errorText -match 'pid' -and -not (Test-Path -LiteralPath $acquired2)) 'a lock wait times out and names the holder'
  Remove-Item -LiteralPath $script:JournalPath -Force -ErrorAction SilentlyContinue

  $deadPid = 2147483000
  $stale = New-JournalObject 'test'
  $stale.holderPid = $deadPid
  $stale.holderStart = '2000-01-01T00:00:00.0000000Z'
  $stale.takeover = $false
  Write-JsonFileAtomic $script:JournalPath $stale
  $started3 = Join-Path $scratch 'lock-started3'
  $acquired3 = Join-Path $scratch 'lock-acquired3'
  $err3 = Join-Path $scratch 'lock-dead.err'
  $out3 = Join-Path $scratch 'lock-dead.out'
  $cleaner = Start-LockHelper $helper $started3 $acquired3 $err3 $out3 '5'
  $null = $cleaner.WaitForExit(10000)
  $newJournal = $null
  if (Test-Path -LiteralPath $script:JournalPath) { $newJournal = Read-JsonFile $script:JournalPath }
  Check ($cleaner.ExitCode -eq 0 -and (Test-Path -LiteralPath $acquired3) -and $null -ne $newJournal -and
    [string]$newJournal.runId -ne [string]$stale.runId) 'a dead holder does not block a new lock'
  Remove-Item -LiteralPath $script:JournalPath -Force -ErrorAction SilentlyContinue
}

function Test-RestoreNormal {
  Clear-TestState
  Build-StubApp
  New-Item -ItemType Directory -Force -Path $script:DataDir | Out-Null
  [System.IO.File]::WriteAllText((Join-Path $script:DataDir 'history.json'), '{"entries":[]}')
  New-Item -ItemType Directory -Force -Path (Join-Path $script:DataDir 'models') | Out-Null
  [System.IO.File]::WriteAllText((Join-Path $script:DataDir 'models\keep.bin'), 'model bytes')
  New-Item -ItemType File -Force -Path (Join-Path $script:StateRoot 'opt-in') | Out-Null
  New-Item -ItemType Directory -Force -Path $script:RunKey | Out-Null
  New-Item -ItemType Directory -Force -Path $script:ApprovedKey | Out-Null
  New-ItemProperty -LiteralPath $script:RunKey -Name 'Thalvi' -Value '"C:\Thalvi\thalvi-desktop.exe" --login' -PropertyType String -Force | Out-Null
  New-ItemProperty -LiteralPath $script:RunKey -Name 'Other' -Value 'keep me' -PropertyType String -Force | Out-Null
  $savedStartup = Save-StartupRegistry
  $approvedBefore = Get-RegValue $script:ApprovedKey 'Thalvi'
  New-ItemProperty -LiteralPath $script:RunKey -Name 'Thalvi' -Value '"C:\Test\other.exe" --login' -PropertyType String -Force | Out-Null
  New-ItemProperty -LiteralPath $script:ApprovedKey -Name 'Thalvi' -Value ([byte[]](3, 0, 0, 0, 9, 9, 9, 9)) -PropertyType Binary -Force | Out-Null
  $backupDir = Join-Path $scratch 'data.try-app-saved-normal'
  Move-Item -LiteralPath $script:DataDir -Destination $backupDir
  New-Item -ItemType Directory -Force -Path $script:DataDir | Out-Null
  [System.IO.File]::WriteAllText((Join-Path $script:DataDir '.try-app-test'), 'test')
  [System.IO.File]::WriteAllText((Join-Path $script:DataDir 'test-only.txt'), 'test data')
  New-Item -ItemType Directory -Force -Path $script:PrivateDir | Out-Null
  [System.IO.File]::WriteAllText((Join-Path $script:PrivateDir 'clipboard-test.json'), '{}')
  $journal = New-JournalObject 'app-started'
  $journal.takeover = $true
  $journal.originalPresent = $true
  $journal.backupDir = $backupDir
  $journal.startupSaved = $true
  $journal.startup = $savedStartup
  $journal.clipboardSaved = $false
  $journal.resident = ([pscustomobject]@{ ran = $true; path = $script:StubExe; paused = $true })
  Write-JsonFileAtomic $script:JournalPath $journal
  $startedFile = Join-Path $script:StubDir 'started.txt'
  $pausedFile = Join-Path $script:StubDir 'paused.txt'
  if (Test-Path -LiteralPath $startedFile) { Remove-Item -LiteralPath $startedFile -Force }
  if (Test-Path -LiteralPath $pausedFile) { Remove-Item -LiteralPath $pausedFile -Force }
  Invoke-Down
  $historyOk = (Test-Path -LiteralPath (Join-Path $script:DataDir 'history.json')) -and
    ([System.IO.File]::ReadAllText((Join-Path $script:DataDir 'history.json')) -eq '{"entries":[]}') -and
    (-not (Test-Path -LiteralPath (Join-Path $script:DataDir '.try-app-test'))) -and
    (-not (Test-Path -LiteralPath (Join-Path $script:DataDir 'test-only.txt'))) -and
    (-not (Test-Path -LiteralPath $backupDir))
  Check $historyOk 'down puts the original data folder back and removes the test folder'
  $runAfter = Get-RegValue $script:RunKey 'Thalvi'
  $approvedAfter = Get-RegValue $script:ApprovedKey 'Thalvi'
  Check ((Check-RegValue $runAfter $true 'String' '"C:\Thalvi\thalvi-desktop.exe" --login') -and
    (Check-RegValue $approvedAfter ([bool]$approvedBefore.exists) ([string]$approvedBefore.kind) ([string]$approvedBefore.data))) 'down restores the Run and StartupApproved values, including absent'
  $startedOk = (Test-Path -LiteralPath $startedFile) -and
    ([System.IO.File]::ReadAllText($startedFile) -match '--login')
  $pausedOk = (Test-Path -LiteralPath $pausedFile) -and
    ([System.IO.File]::ReadAllText($pausedFile) -match 'pause')
  Check ($startedOk -and $pausedOk) 'down restarts the resident app with --login and pauses it again'
  Check ((-not (Test-Path -LiteralPath $script:JournalPath)) -and (-not (Test-Path -LiteralPath $script:PrivateDir))) 'down removes the journal and the private folder'
  $second = Invoke-Down
  Check (($second -join ' ') -match 'nothing to stop') 'a second down is a no-op'
}

function Test-DownOtherWorktree {
  Clear-TestState
  $holder = Get-LiveProcess
  $null = Write-LiveJournal $holder 'C:\some\other\worktree'
  $blocked = $false
  try { Invoke-Down } catch { $blocked = $_.Exception.Message -match 'another worktree holds this machine' }
  Check ($blocked -and (Test-Path -LiteralPath $script:JournalPath)) 'down from another worktree does not stop a live holder'
  Remove-Item -LiteralPath $script:JournalPath -Force
}

function Test-RestorePartial {
  Clear-TestState
  Build-StubApp
  New-Item -ItemType Directory -Force -Path $script:DataDir | Out-Null
  [System.IO.File]::WriteAllText((Join-Path $script:DataDir 'history.json'), 'original')
  $backupDir = Join-Path $scratch 'data.try-app-saved-partial'
  Move-Item -LiteralPath $script:DataDir -Destination $backupDir
  New-Item -ItemType Directory -Force -Path $script:StateRoot | Out-Null
  New-Item -ItemType Directory -Force -Path $script:PrivateDir | Out-Null
  [System.IO.File]::WriteAllText((Join-Path $script:PrivateDir 'clipboard-test.json'), '{}')
  $journal = New-JournalObject 'moving-data'
  $journal.takeover = $true
  $journal.originalPresent = $true
  $journal.backupDir = $backupDir
  $journal.startupSaved = $false
  $journal.clipboardSaved = $false
  Write-JsonFileAtomic $script:JournalPath $journal
  Invoke-Down
  Check ((Test-Path -LiteralPath (Join-Path $script:DataDir 'history.json')) -and
    ([System.IO.File]::ReadAllText((Join-Path $script:DataDir 'history.json')) -eq 'original') -and
    (-not (Test-Path -LiteralPath $backupDir)) -and (-not (Test-Path -LiteralPath $script:JournalPath))) 'down restores a run cut off after moving the data folder aside'
}

function Test-RestoreNoOriginal {
  Clear-TestState
  New-Item -ItemType Directory -Force -Path $script:RunKey | Out-Null
  New-Item -ItemType Directory -Force -Path $script:ApprovedKey | Out-Null
  Remove-ItemProperty -LiteralPath $script:RunKey -Name 'Thalvi' -ErrorAction SilentlyContinue
  Remove-ItemProperty -LiteralPath $script:ApprovedKey -Name 'Thalvi' -ErrorAction SilentlyContinue
  $savedStartup = Save-StartupRegistry
  New-ItemProperty -LiteralPath $script:RunKey -Name 'Thalvi' -Value 'added' -PropertyType String -Force | Out-Null
  New-ItemProperty -LiteralPath $script:ApprovedKey -Name 'Thalvi' -Value ([byte[]](2, 0, 0, 0)) -PropertyType Binary -Force | Out-Null
  New-Item -ItemType Directory -Force -Path $script:DataDir | Out-Null
  [System.IO.File]::WriteAllText((Join-Path $script:DataDir '.try-app-test'), 'test')
  $backupDir = Join-Path $scratch 'data.try-app-saved-none'
  $journal = New-JournalObject 'test-data'
  $journal.takeover = $true
  $journal.originalPresent = $false
  $journal.backupDir = $backupDir
  $journal.startupSaved = $true
  $journal.startup = $savedStartup
  $journal.clipboardSaved = $false
  Write-JsonFileAtomic $script:JournalPath $journal
  Invoke-Down
  $runAfter = Get-RegValue $script:RunKey 'Thalvi'
  $approvedAfter = Get-RegValue $script:ApprovedKey 'Thalvi'
  Check ((-not (Test-Path -LiteralPath $script:DataDir)) -and
    (Check-RegValue $runAfter $false '' '') -and (Check-RegValue $approvedAfter $false '' '') -and
    (-not (Test-Path -LiteralPath $script:JournalPath))) 'down leaves no folder when none existed and restores absent startup values'
}

function Test-RestoreMarkerSafety {
  Clear-TestState
  New-Item -ItemType Directory -Force -Path $script:DataDir | Out-Null
  [System.IO.File]::WriteAllText((Join-Path $script:DataDir 'precious.txt'), 'do not delete')
  $backupDir = Join-Path $scratch 'data.try-app-saved-safety'
  New-Item -ItemType Directory -Force -Path $backupDir | Out-Null
  [System.IO.File]::WriteAllText((Join-Path $backupDir 'original.txt'), 'original')
  $journal = New-JournalObject 'test-data'
  $journal.takeover = $true
  $journal.originalPresent = $true
  $journal.backupDir = $backupDir
  $journal.startupSaved = $false
  $journal.clipboardSaved = $false
  Write-JsonFileAtomic $script:JournalPath $journal
  $failed = $false
  try { Invoke-DownJournal $journal $script:JournalPath } catch { $failed = $_.Exception.Message -match 'no try-app marker' }
  Check ($failed -and (Test-Path -LiteralPath (Join-Path $script:DataDir 'precious.txt')) -and
    (Test-Path -LiteralPath $backupDir) -and (Test-Path -LiteralPath $script:JournalPath)) 'down refuses to delete a data folder without the marker'
}

function Test-ClipboardFormats {
  Ensure-Forms
  Add-Type -AssemblyName System.Drawing
  $bitmap = New-Object System.Drawing.Bitmap 20, 10
  $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
  $graphics.Clear([System.Drawing.Color]::FromArgb(255, 200, 30, 40))
  $graphics.Dispose()
  $data = New-Object System.Windows.Forms.DataObject
  $data.SetImage($bitmap)
  $data.SetData([System.Windows.Forms.DataFormats]::UnicodeText, 'clipboard text')
  $data.SetData([System.Windows.Forms.DataFormats]::Html, '<b>clipboard text</b>')
  $data.SetData([System.Windows.Forms.DataFormats]::Rtf, '{\rtf1 clipboard text}')
  $collection = New-Object System.Collections.Specialized.StringCollection
  [void]$collection.Add('C:\one.txt')
  [void]$collection.Add('C:\two.txt')
  $data.SetFileDropList($collection)
  $snapshot = ConvertTo-ClipboardSnapshot $data
  $json = ConvertTo-Json -InputObject $snapshot -Depth 8
  $round = $json | ConvertFrom-Json
  $restored = New-ClipboardDataObject $round
  $image = $restored.GetImage()
  $fileList = $restored.GetFileDropList()
  $files = @()
  if ($null -ne $fileList) { foreach ($file in $fileList) { $files += [string]$file } }
  $ok = ($null -ne $image) -and ($image.Width -eq 20) -and ($image.Height -eq 10) -and
    ([string]$restored.GetData([System.Windows.Forms.DataFormats]::UnicodeText) -eq 'clipboard text') -and
    ([string]$restored.GetData([System.Windows.Forms.DataFormats]::Html) -eq '<b>clipboard text</b>') -and
    ([string]$restored.GetData([System.Windows.Forms.DataFormats]::Rtf) -eq '{\rtf1 clipboard text}') -and
    ($files.Count -eq 2) -and ($files[0] -eq 'C:\one.txt') -and ($files[1] -eq 'C:\two.txt')
  if ($null -ne $image) { $image.Dispose() }
  $bitmap.Dispose()
  Check $ok 'clipboard snapshot restores image, text, HTML, RTF and files'
  $data2 = New-Object System.Windows.Forms.DataObject
  $data2.SetData('Thalvi Try App Unsupported Format', [byte[]](1, 2, 3))
  $refused = $false
  try { $null = ConvertTo-ClipboardSnapshot $data2 } catch { $refused = $_.Exception.Message -match 'cannot restore' }
  Check $refused 'clipboard snapshot refuses a format it cannot restore'
  $emptySnapshot = ConvertTo-ClipboardSnapshot $null
  $emptyData = New-ClipboardDataObject $emptySnapshot
  Check (($emptySnapshot.empty -eq $true) -and ($null -eq $emptyData)) 'empty clipboard snapshot clears rather than storing contents'
}

function Test-CutOffBeforeTakeover {
  Clear-TestState
  Build-StubApp
  New-Item -ItemType Directory -Force -Path $script:DataDir | Out-Null
  [System.IO.File]::WriteAllText((Join-Path $script:DataDir 'history.json'), 'untouched')
  New-Item -ItemType Directory -Force -Path $script:PrivateDir | Out-Null
  [System.IO.File]::WriteAllText((Join-Path $script:PrivateDir 'clipboard-test.json'), '{}')
  $stale = New-JournalObject 'build'
  $stale.holderPid = 2147483000
  $stale.holderStart = '2000-01-01T00:00:00.0000000Z'
  $stale.takeover = $false
  Write-JsonFileAtomic $script:JournalPath $stale
  Invoke-Down
  $startedFile = Join-Path $script:StubDir 'started.txt'
  Check (([System.IO.File]::ReadAllText((Join-Path $script:DataDir 'history.json')) -eq 'untouched') -and
    (-not (Test-Path -LiteralPath $script:JournalPath)) -and (-not (Test-Path -LiteralPath $script:PrivateDir)) -and
    (-not (Test-Path -LiteralPath $startedFile))) 'down removes a journal from a cut-off build without touching the app or data'
}

function Cleanup {
  Stop-TrackedProcesses
  if (Test-Path -LiteralPath $script:JournalPath) { Remove-Item -LiteralPath $script:JournalPath -Force -ErrorAction SilentlyContinue }
  if (Test-Path -LiteralPath $regBase) { Remove-Item -LiteralPath $regBase -Recurse -Force -ErrorAction SilentlyContinue }
  Remove-Item -LiteralPath $scratch -Recurse -Force -ErrorAction SilentlyContinue
}

try {
  New-Item -ItemType Directory -Force -Path $scratch | Out-Null
  New-Item -ItemType Directory -Force -Path (Join-Path $scratch 'state') | Out-Null
  . $tryScript
  Test-Arguments
  Test-CheckMarker
  Test-LockAndJournal
  Test-RestoreNormal
  Test-DownOtherWorktree
  Test-RestorePartial
  Test-RestoreNoOriginal
  Test-RestoreMarkerSafety
  Test-ClipboardFormats
  Test-CutOffBeforeTakeover
} catch {
  Fail ("unexpected error: " + $_.Exception.Message)
} finally {
  Cleanup
}

Write-Output ("{0} passed, {1} failed" -f $script:Passes, $script:Failures)
if ($script:Failures -gt 0) { exit 1 }
exit 0
