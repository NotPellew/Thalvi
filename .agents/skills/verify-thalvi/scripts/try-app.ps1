# Starts the checked-out Thalvi with test settings on an opted-in Windows desktop, drives its real
# Settings controls through UI Automation, feeds a WAV and puts everything back. Windows PowerShell 5.1.
# Keep this file ASCII: Windows PowerShell 5.1 reads a BOM-less script in the ANSI code page.

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false
$OutputEncoding = [Console]::OutputEncoding

$script:Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\..')).Path
$script:Self = 'try-app'
$script:StateRoot = if ($env:THALVI_TRY_APP_STATE_DIR) { $env:THALVI_TRY_APP_STATE_DIR } else { Join-Path $env:LOCALAPPDATA 'thalvi-try-app' }
$script:DataDir = if ($env:THALVI_TRY_APP_DATA_DIR) { $env:THALVI_TRY_APP_DATA_DIR } else { Join-Path $env:LOCALAPPDATA 'thalvi' }
$script:Marker = Join-Path $script:StateRoot 'opt-in'
$script:JournalPath = Join-Path $script:StateRoot 'run.json'
$script:PrivateDir = Join-Path $script:StateRoot 'private'
$script:RegBase = if ($env:THALVI_TRY_APP_REG_BASE) { $env:THALVI_TRY_APP_REG_BASE } else { 'HKCU:\Software\Microsoft\Windows\CurrentVersion' }
$script:RunKey = $script:RegBase + '\Run'
$script:ApprovedKey = $script:RegBase + '\Explorer\StartupApproved\Run'
$script:LockSeconds = if ($env:THALVI_TRY_APP_LOCK_SECONDS) { [int]$env:THALVI_TRY_APP_LOCK_SECONDS } else { 1200 }
$script:Win32Loaded = $false
$script:UiaLoaded = $false
$script:FormsLoaded = $false
$script:PinnedModels = $null

$script:DefaultConfig = '{"wake":{"enabled":true},"cues":{"wake":false,"provisional":false,"cancelled":false,"accepted":false,"error":false},"recordings":{"metrics":true,"text":false,"audio":false},"microphone":"Thalvi test microphone not connected","stt":{"entries":[{"kind":"on_device","id":"try","name":"On this computer","active":true,"model":"nemotron_160ms"}]}}'

function Stop-TryApp {
  param([string]$Message, [string]$Next = '')
  [Console]::Error.WriteLine("try-app: $Message")
  if ($Next) { [Console]::Error.WriteLine("next: $Next") }
  exit 1
}

function Normalize-Path([string]$Path) {
  if ($null -eq $Path) { return '' }
  return $Path.TrimEnd('\').ToLowerInvariant()
}

function Get-ShortHash([string]$Text) {
  $sha = [System.Security.Cryptography.SHA256]::Create()
  try {
    $bytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($Text.ToLowerInvariant()))
    return ([System.BitConverter]::ToString($bytes) -replace '-', '').Substring(0, 10).ToLowerInvariant()
  } finally { $sha.Dispose() }
}

function Get-WorktreeDir {
  return (Join-Path $script:StateRoot ('w-' + (Get-ShortHash $script:Root)))
}

function Ensure-Win32 {
  if ($script:Win32Loaded) { return }
  Add-Type @'
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class TryAppWin32 {
  [StructLayout(LayoutKind.Sequential)]
  private struct SECURITY_ATTRIBUTES {
    public int nLength;
    public IntPtr lpSecurityDescriptor;
    public bool bInheritHandle;
  }
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  private struct STARTUPINFO {
    public int cb;
    public string lpReserved;
    public string lpDesktop;
    public string lpTitle;
    public int dwX;
    public int dwY;
    public int dwXSize;
    public int dwYSize;
    public int dwXCountChars;
    public int dwYCountChars;
    public int dwFillAttribute;
    public int dwFlags;
    public short wShowWindow;
    public short cbReserved2;
    public IntPtr lpReserved2;
    public IntPtr hStdInput;
    public IntPtr hStdOutput;
    public IntPtr hStdError;
  }
  [StructLayout(LayoutKind.Sequential)]
  private struct STARTUPINFOEX {
    public STARTUPINFO StartupInfo;
    public IntPtr lpAttributeList;
  }
  [StructLayout(LayoutKind.Sequential)]
  private struct PROCESS_INFORMATION {
    public IntPtr hProcess;
    public IntPtr hThread;
    public uint dwProcessId;
    public uint dwThreadId;
  }
  [StructLayout(LayoutKind.Sequential)]
  private struct RECT {
    public int Left;
    public int Top;
    public int Right;
    public int Bottom;
  }
  private delegate bool EnumWindowsProc(IntPtr hwnd, IntPtr lParam);
  [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
  private static extern bool CreateProcessW(string app, StringBuilder commandLine, IntPtr processAttributes,
    IntPtr threadAttributes, bool inheritHandles, uint creationFlags, IntPtr environment, string currentDirectory,
    ref STARTUPINFOEX startupInfo, out PROCESS_INFORMATION processInformation);
  [DllImport("kernel32.dll", SetLastError = true)]
  private static extern bool InitializeProcThreadAttributeList(IntPtr list, int count, uint flags, ref IntPtr size);
  [DllImport("kernel32.dll", SetLastError = true)]
  private static extern bool UpdateProcThreadAttribute(IntPtr list, uint flags, IntPtr attribute, IntPtr value,
    IntPtr size, IntPtr previousValue, IntPtr returnSize);
  [DllImport("kernel32.dll")]
  private static extern void DeleteProcThreadAttributeList(IntPtr list);
  [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
  private static extern IntPtr CreateFileW(string name, uint access, uint share, ref SECURITY_ATTRIBUTES attributes,
    uint disposition, uint flags, IntPtr template);
  [DllImport("kernel32.dll", SetLastError = true)]
  private static extern bool CloseHandle(IntPtr handle);
  [DllImport("kernel32.dll")]
  private static extern uint WTSGetActiveConsoleSessionId();
  [DllImport("wtsapi32.dll", SetLastError = true)]
  private static extern bool WTSQuerySessionInformationW(IntPtr server, int session, int infoClass,
    out IntPtr buffer, out uint bytes);
  [DllImport("wtsapi32.dll")]
  private static extern void WTSFreeMemory(IntPtr memory);
  [DllImport("user32.dll", SetLastError = true)]
  private static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
  [DllImport("user32.dll", SetLastError = true)]
  private static extern bool CloseDesktop(IntPtr desktop);
  [DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
  private static extern bool GetUserObjectInformationW(IntPtr obj, int index, StringBuilder info, uint length,
    out uint needed);
  [DllImport("user32.dll")]
  public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")]
  private static extern bool PrintWindow(IntPtr hwnd, IntPtr hdc, uint flags);
  [DllImport("user32.dll")]
  private static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);
  [DllImport("user32.dll")]
  private static extern bool SetForegroundWindow(IntPtr hwnd);
  [DllImport("user32.dll")]
  private static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")]
  private static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint processId);
  [DllImport("user32.dll")]
  private static extern bool ShowWindow(IntPtr hwnd, int command);
  [DllImport("user32.dll")]
  private static extern bool BringWindowToTop(IntPtr hwnd);
  [DllImport("user32.dll")]
  private static extern IntPtr SetFocus(IntPtr hwnd);
  [DllImport("user32.dll")]
  private static extern bool AttachThreadInput(uint attach, uint attachTo, bool doAttach);
  [DllImport("kernel32.dll")]
  private static extern uint GetCurrentThreadId();
  [DllImport("user32.dll")]
  private static extern bool EnumWindows(EnumWindowsProc callback, IntPtr lParam);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  private static extern int GetWindowTextW(IntPtr hwnd, StringBuilder text, int max);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  private static extern int GetClassNameW(IntPtr hwnd, StringBuilder text, int max);
  [DllImport("user32.dll")]
  private static extern bool IsWindowVisible(IntPtr hwnd);
  [DllImport("user32.dll")]
  private static extern bool PostMessageW(IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam);

  private static string QuoteArg(string arg) {
    if (arg == null) arg = "";
    if (arg.Length > 0 && arg.IndexOfAny(new char[] { ' ', '\t', '\n', '\v', '"' }) < 0) return arg;
    StringBuilder sb = new StringBuilder();
    sb.Append('"');
    int backslashes = 0;
    foreach (char c in arg) {
      if (c == '\\') { backslashes++; continue; }
      if (c == '"') { sb.Append('\\', backslashes * 2 + 1); sb.Append('"'); backslashes = 0; continue; }
      if (backslashes > 0) { sb.Append('\\', backslashes); backslashes = 0; }
      sb.Append(c);
    }
    if (backslashes > 0) sb.Append('\\', backslashes * 2);
    sb.Append('"');
    return sb.ToString();
  }

  private static string CommandLine(string app, string[] args) {
    StringBuilder sb = new StringBuilder();
    if (!string.IsNullOrEmpty(app)) sb.Append(QuoteArg(app));
    if (args != null) {
      foreach (string arg in args) {
        if (sb.Length > 0) sb.Append(' ');
        sb.Append(QuoteArg(arg));
      }
    }
    return sb.ToString();
  }

  public static int StartHidden(string app, string[] args, string cwd, string logPath) {
    SECURITY_ATTRIBUTES sa = new SECURITY_ATTRIBUTES();
    sa.nLength = Marshal.SizeOf(typeof(SECURITY_ATTRIBUTES));
    sa.bInheritHandle = true;
    IntPtr log = CreateFileW(logPath, 0x40000000, 3, ref sa, 4, 0x80, IntPtr.Zero);
    if (log == new IntPtr(-1)) throw new Win32Exception(Marshal.GetLastWin32Error(), "could not open the log file " + logPath);
    IntPtr nul = CreateFileW("NUL", 0x80000000, 3, ref sa, 3, 0x80, IntPtr.Zero);
    if (nul == new IntPtr(-1)) {
      CloseHandle(log);
      throw new Win32Exception(Marshal.GetLastWin32Error(), "could not open NUL");
    }
    STARTUPINFOEX si = new STARTUPINFOEX();
    si.StartupInfo.cb = Marshal.SizeOf(typeof(STARTUPINFOEX));
    si.StartupInfo.dwFlags = 0x100;
    si.StartupInfo.hStdInput = nul;
    si.StartupInfo.hStdOutput = log;
    si.StartupInfo.hStdError = log;
    PROCESS_INFORMATION pi = new PROCESS_INFORMATION();
    StringBuilder cmd = new StringBuilder(CommandLine(app, args));
    uint flags = 0x08000000 | 0x00000200 | 0x00080000;
    // Only these two handles go to the child. It would otherwise keep the caller's output pipe open, and an agent
    // reading that pipe would wait until the app quits.
    IntPtr handles = Marshal.AllocHGlobal(2 * IntPtr.Size);
    Marshal.WriteIntPtr(handles, 0, log);
    Marshal.WriteIntPtr(handles, IntPtr.Size, nul);
    IntPtr size = IntPtr.Zero;
    InitializeProcThreadAttributeList(IntPtr.Zero, 1, 0, ref size);
    si.lpAttributeList = Marshal.AllocHGlobal(size);
    bool listed = InitializeProcThreadAttributeList(si.lpAttributeList, 1, 0, ref size);
    bool ok = listed
      && UpdateProcThreadAttribute(si.lpAttributeList, 0, new IntPtr(0x00020002), handles, new IntPtr(2 * IntPtr.Size),
        IntPtr.Zero, IntPtr.Zero)
      && CreateProcessW(app, cmd, IntPtr.Zero, IntPtr.Zero, true, flags, IntPtr.Zero, cwd, ref si, out pi);
    int error = Marshal.GetLastWin32Error();
    if (listed) DeleteProcThreadAttributeList(si.lpAttributeList);
    Marshal.FreeHGlobal(si.lpAttributeList);
    Marshal.FreeHGlobal(handles);
    CloseHandle(log);
    CloseHandle(nul);
    if (!ok) throw new Win32Exception(error, "could not start " + app);
    CloseHandle(pi.hThread);
    CloseHandle(pi.hProcess);
    return (int)pi.dwProcessId;
  }

  public static string[] RunHidden(string app, string[] args, int timeoutMs) {
    ProcessStartInfo psi = new ProcessStartInfo();
    psi.FileName = app;
    psi.Arguments = CommandLine(null, args);
    psi.UseShellExecute = false;
    psi.CreateNoWindow = true;
    psi.RedirectStandardOutput = true;
    psi.RedirectStandardError = true;
    psi.StandardOutputEncoding = Encoding.UTF8;
    psi.StandardErrorEncoding = Encoding.UTF8;
    Process p = new Process();
    p.StartInfo = psi;
    if (!p.Start()) throw new InvalidOperationException("could not start " + app);
    string stdout = "";
    string stderr = "";
    Thread t1 = new Thread(delegate() { try { stdout = p.StandardOutput.ReadToEnd(); } catch { } });
    Thread t2 = new Thread(delegate() { try { stderr = p.StandardError.ReadToEnd(); } catch { } });
    t1.IsBackground = true;
    t2.IsBackground = true;
    t1.Start();
    t2.Start();
    if (!p.WaitForExit(timeoutMs)) {
      try { p.Kill(); } catch { }
      p.WaitForExit(2000);
    }
    t1.Join(2000);
    t2.Join(2000);
    int code = 1;
    try { code = p.HasExited ? p.ExitCode : 1; } catch { }
    return new string[] { code.ToString(), stdout, stderr };
  }

  public static string SessionProblem() {
    int session = Process.GetCurrentProcess().SessionId;
    if (session == 0) return "this shell is in session 0, not the logged-in desktop session";
    uint active = WTSGetActiveConsoleSessionId();
    if (active != 0xFFFFFFFF && (uint)session != active) {
      return "this shell is in session " + session + ", not the active desktop session " + active;
    }
    IntPtr buffer;
    uint bytes;
    if (WTSQuerySessionInformationW(IntPtr.Zero, session, 8, out buffer, out bytes)) {
      try {
        if (bytes >= 4) {
          int state = Marshal.ReadInt32(buffer);
          if (state != 0) return "the desktop session is not active (state " + state + ")";
        }
      } finally { WTSFreeMemory(buffer); }
    }
    IntPtr desktop = OpenInputDesktop(0, false, 0x0100);
    if (desktop == IntPtr.Zero) return "the desktop is locked or has no interactive input desktop";
    try {
      StringBuilder name = new StringBuilder(256);
      uint needed;
      if (GetUserObjectInformationW(desktop, 2, name, (uint)(name.Capacity * 2), out needed)) {
        if (!string.Equals(name.ToString(), "Default", StringComparison.OrdinalIgnoreCase)) {
          return "the desktop is locked (input desktop is " + name.ToString() + ")";
        }
      }
    } finally { CloseDesktop(desktop); }
    return null;
  }

  public static IntPtr FindWindow(int processId, string title) {
    IntPtr found = IntPtr.Zero;
    EnumWindows(delegate(IntPtr hwnd, IntPtr lParam) {
      uint pid;
      GetWindowThreadProcessId(hwnd, out pid);
      if ((int)pid != processId) return true;
      StringBuilder text = new StringBuilder(512);
      GetWindowTextW(hwnd, text, text.Capacity);
      if (title != null) {
        if (text.ToString() == title) { found = hwnd; return false; }
      } else if (IsWindowVisible(hwnd)) {
        found = hwnd;
      }
      return true;
    }, IntPtr.Zero);
    return found;
  }

  public static bool HasDialogWindow(int processId) {
    bool found = false;
    EnumWindows(delegate(IntPtr hwnd, IntPtr lParam) {
      uint pid;
      GetWindowThreadProcessId(hwnd, out pid);
      if ((int)pid != processId) return true;
      if (!IsWindowVisible(hwnd)) return true;
      StringBuilder cls = new StringBuilder(128);
      GetClassNameW(hwnd, cls, cls.Capacity);
      if (cls.ToString() == "#32770") { found = true; return false; }
      return true;
    }, IntPtr.Zero);
    return found;
  }

  public static int[] WindowRect(IntPtr hwnd) {
    RECT rect;
    if (!GetWindowRect(hwnd, out rect)) throw new Win32Exception(Marshal.GetLastWin32Error(), "could not read the window bounds");
    return new int[] { rect.Left, rect.Top, rect.Right, rect.Bottom };
  }

  public static bool PrintWindowTo(IntPtr hwnd, IntPtr hdc, uint flags) {
    return PrintWindow(hwnd, hdc, flags);
  }

  public static int ForegroundProcessId() {
    uint pid;
    GetWindowThreadProcessId(GetForegroundWindow(), out pid);
    return (int)pid;
  }

  public static bool FocusWindow(IntPtr hwnd) {
    if (hwnd == IntPtr.Zero) return false;
    ShowWindow(hwnd, 9);
    uint foregroundPid;
    uint foregroundThread = GetWindowThreadProcessId(GetForegroundWindow(), out foregroundPid);
    uint targetPid;
    uint targetThread = GetWindowThreadProcessId(hwnd, out targetPid);
    uint self = GetCurrentThreadId();
    bool a = AttachThreadInput(self, foregroundThread, true);
    bool b = AttachThreadInput(self, targetThread, true);
    BringWindowToTop(hwnd);
    bool ok = SetForegroundWindow(hwnd);
    SetFocus(hwnd);
    if (a) AttachThreadInput(self, foregroundThread, false);
    if (b) AttachThreadInput(self, targetThread, false);
    return ok;
  }

  public static void CloseWindowHandle(IntPtr hwnd) {
    if (hwnd != IntPtr.Zero) PostMessageW(hwnd, 0x0010, IntPtr.Zero, IntPtr.Zero);
  }
}
'@
  $script:Win32Loaded = $true
}

function Ensure-Uia {
  if ($script:UiaLoaded) { return }
  Add-Type -AssemblyName UIAutomationClient
  Add-Type -AssemblyName UIAutomationTypes
  $script:UiaLoaded = $true
}

function Ensure-Forms {
  if ($script:FormsLoaded) { return }
  Add-Type -AssemblyName System.Windows.Forms
  $script:FormsLoaded = $true
}

function Get-ProcessStart([int]$ProcessId) {
  try {
    $p = Get-Process -Id $ProcessId -ErrorAction Stop
    # An ended process can still be listed while another program holds a handle to it.
    if ($p.HasExited) { return $null }
    return $p.StartTime.ToUniversalTime().ToString('o')
  } catch {
    return $null
  }
}

function Get-OwnProcessStart {
  return (Get-Process -Id $PID).StartTime.ToUniversalTime().ToString('o')
}

function Test-ProcessIdentity([int]$ProcessId, $Start) {
  if ($ProcessId -le 0 -or $null -eq $Start) { return $false }
  $expected = if ($Start -is [datetime]) { $Start.ToUniversalTime().ToString('o') } else { [string]$Start }
  if ([string]::IsNullOrEmpty($expected)) { return $false }
  $actual = Get-ProcessStart $ProcessId
  return ($null -ne $actual -and $actual -eq $expected)
}

function Read-JsonFile([string]$Path) {
  if (-not (Test-Path -LiteralPath $Path)) { return $null }
  for ($i = 0; $i -lt 20; $i++) {
    try {
      $text = [System.IO.File]::ReadAllText($Path, [System.Text.Encoding]::UTF8)
      if ([string]::IsNullOrWhiteSpace($text)) { return $null }
      return ($text | ConvertFrom-Json)
    } catch [System.IO.IOException] {
      Start-Sleep -Milliseconds 40
    } catch [System.UnauthorizedAccessException] {
      Start-Sleep -Milliseconds 40
    } catch {
      return $null
    }
  }
  return $null
}

function Write-JsonFileAtomic([string]$Path, $Value) {
  $dir = Split-Path -Parent $Path
  if (-not (Test-Path -LiteralPath $dir)) {
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
  }
  $json = ConvertTo-Json -InputObject $Value -Depth 12
  $utf8 = New-Object System.Text.UTF8Encoding $false
  $tmp = $Path + '.tmp.' + $PID
  [System.IO.File]::WriteAllText($tmp, $json, $utf8)
  if (-not (Test-Path -LiteralPath $Path)) {
    [System.IO.File]::Move($tmp, $Path)
    return
  }
  # The path is missing for a moment, and a waiting run must not take that for a free machine.
  $mutex = Lock-Journal
  try {
    $moved = $false
    for ($i = 0; $i -lt 50; $i++) {
      try {
        [System.IO.File]::Replace($tmp, $Path, [NullString]::Value)
        $moved = $true
        break
      } catch [System.IO.IOException] {
        Start-Sleep -Milliseconds 20
      } catch [System.UnauthorizedAccessException] {
        Start-Sleep -Milliseconds 20
      }
    }
    if (-not $moved) {
      Remove-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
      [System.IO.File]::Move($tmp, $Path)
    }
  } finally { Unlock-Journal $mutex }
}

function Save-NewJournalExclusive([string]$Path, $Journal) {
  $dir = Split-Path -Parent $Path
  if (-not (Test-Path -LiteralPath $dir)) {
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
  }
  $json = ConvertTo-Json -InputObject $Journal -Depth 12
  $bytes = [System.Text.Encoding]::UTF8.GetBytes($json)
  try {
    $stream = [System.IO.File]::Open($Path, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::Write, [System.IO.FileShare]::Read)
  } catch [System.IO.IOException] {
    return $false
  }
  try {
    $stream.Write($bytes, 0, $bytes.Length)
    $stream.Flush()
  } finally { $stream.Close() }
  return $true
}

function Lock-Journal {
  $mutex = New-Object System.Threading.Mutex($false, 'Local\ThalviTryAppJournal')
  $got = $false
  try {
    try { $got = $mutex.WaitOne(30000) } catch [System.Threading.AbandonedMutexException] { $got = $true }
  } catch { $got = $false }
  if (-not $got) {
    try { $mutex.Dispose() } catch {}
    throw 'could not lock the try-app journal'
  }
  return $mutex
}

function Unlock-Journal($Mutex) {
  if ($null -eq $Mutex) { return }
  try { $Mutex.ReleaseMutex() } catch {}
  try { $Mutex.Dispose() } catch {}
}

function New-JournalObject([string]$Stage) {
  $runId = [guid]::NewGuid().ToString('N')
  $dataParent = Split-Path -Parent $script:DataDir
  $dataName = Split-Path -Leaf $script:DataDir
  return [pscustomobject]@{
    runId = $runId
    worktree = $script:Root
    stage = $Stage
    holderPid = $PID
    holderStart = (Get-OwnProcessStart)
    takeover = $false
    clipboardSaved = $false
    clipboardFile = $null
    startupSaved = $false
    startup = $null
    originalPresent = $false
    dataDir = $script:DataDir
    backupDir = (Join-Path $dataParent ($dataName + '.try-app-saved-' + $runId.Substring(0, 8)))
    testDir = (Join-Path $dataParent ($dataName + '.try-app-test-' + $runId.Substring(0, 8)))
    resident = $null
    appExe = $null
    appConfig = $null
    appPids = @()
    helperPids = @()
  }
}

function Update-JournalFields($Journal, [hashtable]$Fields) {
  $mutex = Lock-Journal
  try {
    $current = Read-JsonFile $script:JournalPath
    if ($null -eq $current -or $current.runId -ne $Journal.runId -or $current.holderPid -ne $Journal.holderPid) {
      throw 'this run no longer holds the machine'
    }
    foreach ($key in $Fields.Keys) { $Journal.$key = $Fields[$key] }
    Write-JsonFileAtomic $script:JournalPath $Journal
  } finally { Unlock-Journal $mutex }
}

function Test-JournalHolderAlive($Journal) {
  if ($null -eq $Journal) { return $false }
  $holderId = $Journal.holderPid
  $start = $Journal.holderStart
  if ($null -eq $holderId -or [string]::IsNullOrEmpty([string]$start)) { return $false }
  return (Test-ProcessIdentity ([int]$holderId) $start)
}

function Enter-TryAppLock([string]$Stage) {
  $journalPath = $script:JournalPath
  $deadline = [DateTime]::UtcNow.AddSeconds($script:LockSeconds)
  $announced = $false
  while ($true) {
    $action = ''
    $journal = $null
    $mutex = Lock-Journal
    try {
      if (-not (Test-Path -LiteralPath $journalPath)) {
        $fresh = New-JournalObject $Stage
        if (Save-NewJournalExclusive $journalPath $fresh) { return $fresh }
        $action = 'retry'
      } else {
        $journal = Read-JsonFile $journalPath
        if ($null -eq $journal) {
          $action = 'retry'
        } elseif ((Test-JournalHolderAlive $journal) -and -not ([string]$journal.stage -eq 'app-started' -and
            (Normalize-Path $journal.worktree) -eq (Normalize-Path $script:Root))) {
          # This worktree's own running app is replaced, as on Linux; waiting for it would never end.
          $action = 'wait'
        } else {
          $journal.holderPid = $PID
          $journal.holderStart = (Get-OwnProcessStart)
          $journal.stage = 'cleanup'
          Write-JsonFileAtomic $journalPath $journal
          $action = 'cleanup'
        }
      }
    } finally {
      Unlock-Journal $mutex
    }
    if ($action -eq 'retry') {
      Start-Sleep -Milliseconds 150
      continue
    }
    if ($action -eq 'wait') {
      if (-not $announced) {
        [Console]::Out.WriteLine("try-app: waiting for another run to finish: $($journal.worktree) (pid $($journal.holderPid), stage $($journal.stage))")
        $announced = $true
      }
      if ([DateTime]::UtcNow -ge $deadline) {
        Stop-TryApp "another run holds this machine: worktree $($journal.worktree), pid $($journal.holderPid), stage $($journal.stage)" "run try-app down in $($journal.worktree)"
      }
      Start-Sleep -Milliseconds 500
      continue
    }
    if ($action -eq 'cleanup') {
      [Console]::Out.WriteLine("try-app: cleaning up the earlier run in $($journal.worktree)")
      Invoke-DownJournal $journal $journalPath
      continue
    }
  }
}

function Get-PinnedModels {
  if ($null -ne $script:PinnedModels) { return $script:PinnedModels }
  $modelsRs = Join-Path $script:Root 'crates\thalvi-desktop\src\models.rs'
  if (-not (Test-Path -LiteralPath $modelsRs)) { throw "models.rs not found at $modelsRs" }
  $source = [System.IO.File]::ReadAllText($modelsRs)
  $pins = @{}
  $block = [regex]::Match($source, 'speech_assets!\(\s*"nemotron_160ms"\s*,\s*"[^"]*"\s*,\s*\(\s*([\d_]+)\s*,\s*"[0-9a-f]+"\s*\)\s*,\s*\(\s*([\d_]+)\s*,\s*"[0-9a-f]+"\s*\)\s*,\s*\(\s*([\d_]+)\s*,\s*"[0-9a-f]+"\s*\)\s*,\s*\(\s*([\d_]+)\s*,\s*"[0-9a-f]+"\s*\)\s*\)', [System.Text.RegularExpressions.RegexOptions]::Singleline)
  if (-not $block.Success) { throw "could not read the nemotron_160ms pins from $modelsRs" }
  $suffixes = @('encoder.int8.onnx', 'decoder.int8.onnx', 'joiner.int8.onnx', 'tokens.txt')
  for ($i = 0; $i -lt 4; $i++) {
    $raw = $block.Groups[$i + 1].Value -replace '_', ''
    $pins['nemotron_160ms.' + $suffixes[$i]] = [long]$raw
  }
  foreach ($match in [regex]::Matches($source, 'Asset\s*\{([^}]*)\}', [System.Text.RegularExpressions.RegexOptions]::Singleline)) {
    $body = $match.Groups[1].Value
    $nameMatch = [regex]::Match($body, 'file_name:\s*"([^"]+)"')
    $sizeMatch = [regex]::Match($body, 'size:\s*([\d_]+)')
    if ($nameMatch.Success -and $sizeMatch.Success) {
      $name = $nameMatch.Groups[1].Value
      if ($name -eq 'melspectrogram.onnx' -or $name -eq 'embedding_model.onnx' -or $name.StartsWith('hey_thalvi')) {
        $raw = $sizeMatch.Groups[1].Value -replace '_', ''
        $pins[$name] = [long]$raw
      }
    }
  }
  $hey = @($pins.Keys | Where-Object { $_.StartsWith('hey_thalvi') })
  if ($pins.Count -ne 7 -or $hey.Count -ne 1) {
    throw "expected seven pinned models with one hey_thalvi head in $modelsRs, found $($pins.Count)"
  }
  $list = @()
  foreach ($name in ($pins.Keys | Sort-Object)) {
    $list += [pscustomobject]@{ Name = $name; Size = [long]$pins[$name] }
  }
  $script:PinnedModels = $list
  return $list
}

function Test-UiNeedsBuild {
  $ui = Join-Path $script:Root 'crates\thalvi-app\ui'
  $dist = Join-Path $ui 'dist\settings.html'
  if (-not (Test-Path -LiteralPath $dist)) { return $true }
  $built = (Get-Item -LiteralPath $dist).LastWriteTimeUtc
  foreach ($rel in @('src', 'settings.html', 'vite.config.ts', 'package-lock.json', 'palette.json', 'tsconfig.json')) {
    $path = Join-Path $ui $rel
    if (-not (Test-Path -LiteralPath $path)) { continue }
    if (Test-Path -LiteralPath $path -PathType Leaf) {
      if ((Get-Item -LiteralPath $path).LastWriteTimeUtc -gt $built) { return $true }
    } else {
      $newer = Get-ChildItem -LiteralPath $path -Recurse -File -ErrorAction SilentlyContinue |
        Where-Object { $_.LastWriteTimeUtc -gt $built } | Select-Object -First 1
      if ($null -ne $newer) { return $true }
    }
  }
  return $false
}

function Get-CheckMissing {
  $missing = @()
  if (-not (Test-Path -LiteralPath $script:Marker -PathType Leaf)) {
    $missing += "the opt-in marker outside the repository (run: New-Item -ItemType File -Force `"$($script:Marker)`")"
  }
  Ensure-Win32
  $sessionProblem = [TryAppWin32]::SessionProblem()
  if ($sessionProblem) {
    $missing += "$sessionProblem (run: unlock the PC and run try-app check from the logged-in desktop session)"
  }
  if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
    $missing += "git (install: winget install --id Git.Git -e)"
  }
  if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    $missing += "cargo (install: winget install --id Rustlang.Rustup -e; then rustup default stable)"
  }
  if (Test-UiNeedsBuild) {
    if (-not (Get-Command node -ErrorAction SilentlyContinue)) {
      $missing += "node (install: winget install --id OpenJS.NodeJS.LTS -e)"
    }
    if (-not (Get-Command npm -ErrorAction SilentlyContinue)) {
      $missing += "npm (install: winget install --id OpenJS.NodeJS.LTS -e)"
    }
  }
  $modelsDir = Join-Path $script:DataDir 'models'
  foreach ($pin in @(Get-PinnedModels)) {
    $path = Join-Path $modelsDir $pin.Name
    $ok = $false
    if (Test-Path -LiteralPath $path -PathType Leaf) {
      try { if ((Get-Item -LiteralPath $path).Length -eq $pin.Size) { $ok = $true } } catch {}
    }
    if (-not $ok) {
      $missing += "model $($pin.Name) in $modelsDir (run: start the installed Thalvi and download the speech and wake models, or copy the pinned file there)"
    }
  }
  return $missing
}

function Write-CheckMissing([string[]]$Missing, [string]$Desktop) {
  [Console]::Error.WriteLine("try-app check: missing for ${Desktop}:")
  foreach ($item in $Missing) { [Console]::Error.WriteLine("  - $item") }
  [Console]::Error.WriteLine("next: install the missing items, then run $($script:Self) check")
}

function Invoke-Check {
  param([string]$Desktop = 'windows')
  $missing = @(Get-CheckMissing)
  if ($missing.Count -gt 0) {
    Write-CheckMissing $missing $Desktop
    exit 1
  }
  Write-Output "check: ready ($Desktop)"
}

function Invoke-AppCommandRaw([string]$Exe, [string[]]$Arguments, [int]$TimeoutMs) {
  Ensure-Win32
  $result = [TryAppWin32]::RunHidden($Exe, $Arguments, $TimeoutMs)
  return [pscustomobject]@{ exit = [int]$result[0]; stdout = [string]$result[1]; stderr = [string]$result[2] }
}

function Get-AppJson([string]$Exe, [string[]]$Arguments, [int]$TimeoutMs) {
  $res = Invoke-AppCommandRaw $Exe $Arguments $TimeoutMs
  if ($res.exit -ne 0) { return $null }
  try { return ($res.stdout | ConvertFrom-Json) } catch { return $null }
}

function Test-StateBusy($State) {
  if ($null -eq $State) { return $false }
  $word = [string]$State.state
  if ($State.feeding -eq $true) { return $true }
  return ($word -eq 'capturing' -or $word -eq 'processing' -or $word -eq 'delivering')
}

function Test-StateSettled($State) {
  if ($null -eq $State -or $State.ok -ne $true) { return 2 }
  $recognizer = $State.recognizer
  if ($null -eq $recognizer) { return 2 }
  $status = [string]$recognizer.status
  if ($status -eq 'ready') { return 0 }
  if ($status -eq 'failed' -or $status -eq 'unavailable') { return 1 }
  return 2
}

function Get-LogTail([string]$Path, [int]$Count = 10) {
  if (-not (Test-Path -LiteralPath $Path)) { return '' }
  $text = ''
  try { $text = [System.IO.File]::ReadAllText($Path, [System.Text.Encoding]::UTF8) } catch { return '' }
  $lines = @($text -split "`r?`n" | Where-Object { $_.Trim().Length -gt 0 })
  if ($lines.Count -eq 0) { return '' }
  return (($lines | Select-Object -Last $Count) -join ' | ')
}

function Stop-ProcessTree([int]$ProcessId) {
  if ($ProcessId -le 0) { return }
  & cmd.exe /d /c "taskkill.exe /PID $ProcessId /T /F >nul 2>&1"
}

function Test-ForbiddenConfig($Node) {
  if ($null -eq $Node) { return $null }
  if ($Node -is [System.Management.Automation.PSCustomObject]) {
    foreach ($prop in $Node.PSObject.Properties) {
      if ($prop.Name -eq 'api_key') { return 'api_key' }
      if ($prop.Name -eq 'key' -and [string]$prop.Value -eq 'keyring') { return '"key": "keyring"' }
      $found = Test-ForbiddenConfig $prop.Value
      if ($found) { return $found }
    }
    return $null
  }
  if ($Node -is [System.Collections.IEnumerable] -and -not ($Node -is [string])) {
    foreach ($item in $Node) {
      $found = Test-ForbiddenConfig $item
      if ($found) { return $found }
    }
  }
  return $null
}

# cmd.exe redirects, because Windows PowerShell 5.1 turns redirected stderr, such as cargo's progress, into an
# error that stops the script.
function Invoke-Logged([string]$CommandLine, [string]$Log) {
  & cmd.exe /d /s /c "$CommandLine >> `"$Log`" 2>&1"
  return $LASTEXITCODE
}

function Ensure-Built {
  $worktreeDir = Get-WorktreeDir
  $binDir = Join-Path $worktreeDir 'bin'
  $exe = Join-Path $binDir 'thalvi-desktop.exe'
  $stamp = Join-Path $worktreeDir 'build.stamp'
  $rebuild = $false
  if (-not (Test-Path -LiteralPath $exe) -or -not (Test-Path -LiteralPath $stamp)) {
    $rebuild = $true
  } else {
    $built = (Get-Item -LiteralPath $stamp).LastWriteTimeUtc
    foreach ($rel in @('crates', 'Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml', '.cargo')) {
      $path = Join-Path $script:Root $rel
      if (-not (Test-Path -LiteralPath $path)) { continue }
      if (Test-Path -LiteralPath $path -PathType Leaf) {
        if ((Get-Item -LiteralPath $path).LastWriteTimeUtc -gt $built) { $rebuild = $true; break }
      } else {
        $newer = Get-ChildItem -LiteralPath $path -Recurse -File -Force -ErrorAction SilentlyContinue |
          Where-Object { $_.FullName -notmatch '\\node_modules\\' -and $_.LastWriteTimeUtc -gt $built } |
          Select-Object -First 1
        if ($null -ne $newer) { $rebuild = $true; break }
      }
    }
  }
  if (-not $rebuild) { return $exe }
  New-Item -ItemType Directory -Force -Path $binDir | Out-Null
  $log = Join-Path $worktreeDir 'build.log'
  [System.IO.File]::WriteAllText($log, '', (New-Object System.Text.UTF8Encoding $false))
  if (Test-UiNeedsBuild) {
    [Console]::Out.WriteLine('try-app: building the UI...')
    $ui = Join-Path $script:Root 'crates\thalvi-app\ui'
    Push-Location $ui
    try {
      if (-not (Test-Path -LiteralPath (Join-Path $ui 'node_modules'))) {
        if ((Invoke-Logged 'npm.cmd ci' $log) -ne 0) { throw "the UI build failed (log: $log)" }
      }
      if ((Invoke-Logged 'npm.cmd run build' $log) -ne 0) { throw "the UI build failed (log: $log)" }
    } finally { Pop-Location }
  }
  [Console]::Out.WriteLine('try-app: building the app...')
  Push-Location $script:Root
  try {
    if ((Invoke-Logged 'cargo build -p thalvi-app --locked --target-dir target' $log) -ne 0) {
      $tail = Get-LogTail $log 12
      [Console]::Error.WriteLine($tail)
      throw "the app build failed (log: $log)"
    }
  } finally { Pop-Location }
  $targetDebug = Join-Path $script:Root 'target\debug'
  $builtExe = Join-Path $targetDebug 'thalvi-desktop.exe'
  if (-not (Test-Path -LiteralPath $builtExe)) { throw "the build did not produce $builtExe" }
  Copy-Item -LiteralPath $builtExe -Destination $exe -Force
  Get-ChildItem -LiteralPath $targetDebug -Filter '*.dll' -File -ErrorAction SilentlyContinue |
    ForEach-Object { Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $binDir $_.Name) -Force }
  if (-not (Test-Path -LiteralPath $stamp)) { New-Item -ItemType File -Path $stamp -Force | Out-Null }
  (Get-Item -LiteralPath $stamp).LastWriteTimeUtc = [DateTime]::UtcNow
  return $exe
}

function Get-RegValue([string]$KeyPath, [string]$Name) {
  if (-not (Test-Path -LiteralPath $KeyPath)) { return [pscustomobject]@{ exists = $false; kind = ''; data = $null } }
  $key = Get-Item -LiteralPath $KeyPath
  $names = @($key.GetValueNames())
  if ($names -notcontains $Name) { return [pscustomobject]@{ exists = $false; kind = ''; data = $null } }
  $kind = [string]$key.GetValueKind($Name)
  $raw = $key.GetValue($Name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
  $data = $null
  if ($raw -is [byte[]]) {
    $data = [Convert]::ToBase64String($raw)
  } elseif ($raw -is [string[]]) {
    $data = @($raw)
  } elseif ($null -eq $raw) {
    $data = $null
  } else {
    $data = [string]$raw
  }
  return [pscustomobject]@{ exists = $true; kind = $kind; data = $data }
}

function Set-RegValue([string]$KeyPath, [string]$Name, $Saved) {
  if ($null -eq $Saved -or -not $Saved.exists) {
    if (Test-Path -LiteralPath $KeyPath) {
      Remove-ItemProperty -LiteralPath $KeyPath -Name $Name -ErrorAction SilentlyContinue
    }
    return
  }
  if (-not (Test-Path -LiteralPath $KeyPath)) {
    New-Item -Path $KeyPath -Force | Out-Null
  }
  $kind = [string]$Saved.kind
  $value = $null
  switch ($kind) {
    'Binary' { $value = [byte[]][Convert]::FromBase64String([string]$Saved.data) }
    'MultiString' { $value = [string[]]@($Saved.data) }
    'DWord' { $value = [int][string]$Saved.data }
    'QWord' { $value = [long][string]$Saved.data }
    default { $value = [string]$Saved.data }
  }
  New-ItemProperty -LiteralPath $KeyPath -Name $Name -Value $value -PropertyType $kind -Force | Out-Null
}

function Save-StartupRegistry {
  return [pscustomobject]@{
    run = (Get-RegValue $script:RunKey 'Thalvi')
    approved = (Get-RegValue $script:ApprovedKey 'Thalvi')
  }
}

function Restore-StartupRegistry($Saved) {
  if ($null -eq $Saved) { return }
  Set-RegValue $script:RunKey 'Thalvi' $Saved.run
  Set-RegValue $script:ApprovedKey 'Thalvi' $Saved.approved
}

function ConvertTo-ClipboardSnapshot($Data) {
  Ensure-Forms
  Add-Type -AssemblyName System.Drawing
  $empty = [pscustomobject]@{
    empty = $true
    text = $null
    html = $null
    rtf = $null
    files = @()
    imagePng = $null
  }
  if ($null -eq $Data) { return $empty }
  $formats = @($Data.GetFormats())
  if ($formats.Count -eq 0) { return $empty }
  $allowed = @(
    [System.Windows.Forms.DataFormats]::UnicodeText,
    [System.Windows.Forms.DataFormats]::Text,
    [System.Windows.Forms.DataFormats]::OemText,
    [System.Windows.Forms.DataFormats]::Locale,
    [System.Windows.Forms.DataFormats]::Html,
    [System.Windows.Forms.DataFormats]::Rtf,
    [System.Windows.Forms.DataFormats]::FileDrop,
    'FileName',
    'FileNameW',
    [System.Windows.Forms.DataFormats]::StringFormat,
    [System.Windows.Forms.DataFormats]::Bitmap,
    [System.Drawing.Bitmap].FullName,
    [System.Windows.Forms.DataFormats]::Dib,
    'Format17' # CF_DIBV5, which Windows adds to every picture
  )
  $unsupported = @($formats | Where-Object { $allowed -notcontains $_ })
  if ($unsupported.Count -gt 0) {
    throw "the clipboard holds a format try-app cannot restore ($($unsupported -join ', ')); copy text, a picture or files, or clear the clipboard, then run try-app up"
  }
  $text = $null
  if ($Data.GetDataPresent([System.Windows.Forms.DataFormats]::UnicodeText)) {
    $text = [string]$Data.GetData([System.Windows.Forms.DataFormats]::UnicodeText)
  } elseif ($Data.GetDataPresent([System.Windows.Forms.DataFormats]::Text)) {
    $text = [string]$Data.GetData([System.Windows.Forms.DataFormats]::Text)
  } elseif ($Data.GetDataPresent([System.Windows.Forms.DataFormats]::OemText)) {
    $text = [string]$Data.GetData([System.Windows.Forms.DataFormats]::OemText)
  } elseif ($Data.GetDataPresent([System.Windows.Forms.DataFormats]::StringFormat)) {
    $value = $Data.GetData([System.Windows.Forms.DataFormats]::StringFormat)
    if ($value -is [string]) { $text = [string]$value }
  }
  $html = $null
  $rtf = $null
  if ($Data.GetDataPresent([System.Windows.Forms.DataFormats]::Html)) {
    $html = [string]$Data.GetData([System.Windows.Forms.DataFormats]::Html)
  }
  if ($Data.GetDataPresent([System.Windows.Forms.DataFormats]::Rtf)) {
    $rtf = [string]$Data.GetData([System.Windows.Forms.DataFormats]::Rtf)
  }
  $files = @()
  if ($Data.GetDataPresent([System.Windows.Forms.DataFormats]::FileDrop)) {
    $files = @($Data.GetData([System.Windows.Forms.DataFormats]::FileDrop))
  }
  $imagePng = $null
  $hasImageFormat = $Data.GetDataPresent([System.Windows.Forms.DataFormats]::Bitmap) -or
    $Data.GetDataPresent([System.Drawing.Bitmap].FullName) -or
    $Data.GetDataPresent([System.Windows.Forms.DataFormats]::Dib)
  if ($hasImageFormat) {
    $image = $null
    if ($Data.GetDataPresent([System.Windows.Forms.DataFormats]::Bitmap)) {
      try { $image = $Data.GetData([System.Windows.Forms.DataFormats]::Bitmap) } catch { $image = $null }
    }
    if ($null -eq $image -and $Data.GetDataPresent([System.Drawing.Bitmap].FullName)) {
      try { $image = $Data.GetData([System.Drawing.Bitmap].FullName) } catch { $image = $null }
    }
    if ($null -eq $image -and $Data.GetDataPresent([System.Windows.Forms.DataFormats]::Bitmap)) {
      try { $image = $Data.GetData([System.Windows.Forms.DataFormats]::Bitmap, $true) } catch { $image = $null }
    }
    if ($null -eq $image) {
      try { $image = [System.Windows.Forms.Clipboard]::GetImage() } catch { $image = $null }
    }
    if ($null -eq $image -or -not ($image -is [System.Drawing.Image])) {
      throw 'the clipboard holds a picture that could not be read; clear the clipboard, then run try-app up'
    }
    $stream = New-Object System.IO.MemoryStream
    try {
      $image.Save($stream, [System.Drawing.Imaging.ImageFormat]::Png)
      $imagePng = [Convert]::ToBase64String($stream.ToArray())
    } finally { $stream.Dispose() }
  }
  $hasData = ($null -ne $text) -or ($null -ne $html) -or ($null -ne $rtf) -or
    ($files.Count -gt 0) -or ($null -ne $imagePng)
  if (-not $hasData) {
    throw "the clipboard holds a format try-app cannot restore ($($formats -join ', ')); copy text, a picture or files, or clear the clipboard, then run try-app up"
  }
  return [pscustomobject]@{
    empty = $false
    text = $text
    html = $html
    rtf = $rtf
    files = @($files)
    imagePng = $imagePng
  }
}

function New-ClipboardDataObject($Snapshot) {
  Ensure-Forms
  Add-Type -AssemblyName System.Drawing
  if ($null -eq $Snapshot) { return $null }
  $text = $Snapshot.text
  $html = $Snapshot.html
  $rtf = $Snapshot.rtf
  $imagePng = $Snapshot.imagePng
  $files = @()
  if ($null -ne $Snapshot.files) {
    $files = @($Snapshot.files | Where-Object { $null -ne $_ })
  }
  $hasContent = ($null -ne $text) -or ($null -ne $html) -or ($null -ne $rtf) -or
    ($files.Count -gt 0) -or (-not [string]::IsNullOrEmpty([string]$imagePng))
  if (-not $hasContent) {
    if ($Snapshot.empty -eq $true) { return $null }
    throw 'the clipboard snapshot holds no restorable data'
  }
  $data = New-Object System.Windows.Forms.DataObject
  if (-not [string]::IsNullOrEmpty([string]$imagePng)) {
    $bytes = [Convert]::FromBase64String([string]$imagePng)
    $stream = New-Object System.IO.MemoryStream
    $stream.Write($bytes, 0, $bytes.Length)
    $stream.Position = 0
    $image = [System.Drawing.Image]::FromStream($stream)
    $bitmap = New-Object -TypeName System.Drawing.Bitmap -ArgumentList $image
    $image.Dispose()
    $stream.Dispose()
    $data.SetImage($bitmap)
  }
  if ($files.Count -gt 0) {
    $collection = New-Object System.Collections.Specialized.StringCollection
    foreach ($file in $files) { [void]$collection.Add([string]$file) }
    $data.SetFileDropList($collection)
  }
  if ($null -ne $rtf) {
    $data.SetData([System.Windows.Forms.DataFormats]::Rtf, [string]$rtf)
  }
  if ($null -ne $html) {
    $data.SetData([System.Windows.Forms.DataFormats]::Html, [string]$html)
  }
  if ($null -ne $text) {
    $data.SetData([System.Windows.Forms.DataFormats]::UnicodeText, [string]$text)
  }
  return $data
}

function Get-ClipboardSnapshot {
  Ensure-Forms
  $data = $null
  try {
    $data = [System.Windows.Forms.Clipboard]::GetDataObject()
  } catch {
    throw "could not read the clipboard: $($_.Exception.Message)"
  }
  return ConvertTo-ClipboardSnapshot $data
}

function Set-ClipboardSnapshot($Snapshot) {
  Ensure-Forms
  $data = New-ClipboardDataObject $Snapshot
  if ($null -eq $data) {
    [System.Windows.Forms.Clipboard]::Clear()
    return
  }
  [System.Windows.Forms.Clipboard]::SetDataObject($data, $true, 10, 100)
}

function New-PrivateDir([string]$Path) {
  if (-not (Test-Path -LiteralPath $Path)) {
    New-Item -ItemType Directory -Force -Path $Path | Out-Null
  }
  $acl = New-Object System.Security.AccessControl.DirectorySecurity
  $acl.SetAccessRuleProtection($true, $false)
  $sid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
  $rule = New-Object System.Security.AccessControl.FileSystemAccessRule(
    $sid,
    [System.Security.AccessControl.FileSystemRights]::FullControl,
    [System.Security.AccessControl.InheritanceFlags]'ContainerInherit,ObjectInherit',
    [System.Security.AccessControl.PropagationFlags]::None,
    [System.Security.AccessControl.AccessControlType]::Allow)
  $acl.SetAccessRule($rule)
  [System.IO.Directory]::SetAccessControl($Path, $acl)
}

function Get-SettingsWindow([int]$ProcessId) {
  Ensure-Uia
  $root = [System.Windows.Automation.AutomationElement]::RootElement
  $cond = New-Object System.Windows.Automation.PropertyCondition(
    [System.Windows.Automation.AutomationElement]::ProcessIdProperty, $ProcessId)
  $windows = $root.FindAll([System.Windows.Automation.TreeScope]::Children, $cond)
  foreach ($window in $windows) {
    try {
      if ($window.Current.Name -eq 'Thalvi settings') { return $window }
    } catch {}
  }
  return $null
}

function Get-SelectedUiaOption($Root) {
  try {
    $selectionPattern = $Root.GetCurrentPattern([System.Windows.Automation.SelectionPattern]::Pattern)
    $selected = @($selectionPattern.Current.GetSelection())
    if ($selected.Count -gt 0) {
      $name = [string]$selected[0].Current.Name
      if (-not [string]::IsNullOrWhiteSpace($name)) { return $name }
    }
  } catch {}
  try {
    $all = $Root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    foreach ($item in $all) {
      try {
        $name = [string]$item.Current.Name
        if ([string]::IsNullOrWhiteSpace($name)) { continue }
        $selection = $item.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern)
        if ($selection.Current.IsSelected) { return $name }
      } catch {}
    }
  } catch {}
  return ''
}

function Get-DropDownValue($Element, [bool]$AllowOpen) {
  try {
    $valuePattern = $Element.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
    $current = [string]$valuePattern.Current.Value
    if (-not [string]::IsNullOrEmpty($current)) { return $current }
  } catch {}
  $selected = Get-SelectedUiaOption $Element
  if (-not [string]::IsNullOrEmpty($selected)) { return $selected }
  if (-not $AllowOpen) { return 'value not exposed' }
  $expand = $null
  try { $expand = $Element.GetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern) } catch { return 'value not exposed' }
  if ($null -eq $expand) { return 'value not exposed' }
  try {
    if ($expand.Current.ExpandCollapseState -eq [System.Windows.Automation.ExpandCollapseState]::Collapsed) {
      $expand.Expand()
      Start-Sleep -Milliseconds 150
    }
    $selected = Get-SelectedUiaOption $Element
    try { $expand.Collapse() } catch {}
    if (-not [string]::IsNullOrEmpty($selected)) { return $selected }
  } catch {
    try { $expand.Collapse() } catch {}
  }
  return 'value not exposed'
}

function Get-ComboOptions($Element) {
  $expand = $null
  try { $expand = $Element.GetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern) } catch {}
  if ($null -eq $expand) { return [pscustomobject]@{ Options = @(); Expand = $null } }
  try {
    if ($expand.Current.ExpandCollapseState -eq [System.Windows.Automation.ExpandCollapseState]::Collapsed) {
      $expand.Expand()
      Start-Sleep -Milliseconds 150
    }
  } catch {
    return [pscustomobject]@{ Options = @(); Expand = $expand }
  }
  $options = @()
  try {
    $all = $Element.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    foreach ($child in $all) {
      try {
        $name = [string]$child.Current.Name
        if ([string]::IsNullOrWhiteSpace($name)) { continue }
        $selection = $null
        try { $selection = $child.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern) } catch {}
        $type = $child.Current.ControlType.ProgrammaticName
        if ($null -eq $selection -and $type -ne 'ControlType.ListItem' -and $type -ne 'ControlType.MenuItem') { continue }
        $options += [pscustomobject]@{
          Element = $child
          Name = $name
          Selection = $selection
        }
      } catch {}
    }
  } catch {}
  return [pscustomobject]@{ Options = @($options); Expand = $expand }
}

function Get-Controls($Root, [switch]$ReadCombos) {
  Ensure-Uia
  $result = New-Object System.Collections.ArrayList
  $all = $null
  try {
    $all = $Root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
  } catch { return @() }
  foreach ($element in $all) {
    try {
      $type = $element.Current.ControlType.ProgrammaticName
      $name = [string]$element.Current.Name
      if ([string]::IsNullOrWhiteSpace($name)) { continue }
      $kind = $null
      switch ($type) {
        'ControlType.CheckBox' { $kind = 'switch' }
        'ControlType.RadioButton' { $kind = 'radio' }
        'ControlType.Edit' { $kind = 'text field' }
        'ControlType.Spinner' { $kind = 'number field' }
        'ControlType.ComboBox' { $kind = 'drop-down' }
        'ControlType.Slider' { $kind = 'slider' }
        'ControlType.Hyperlink' { $kind = 'link' }
        'ControlType.Button' { $kind = 'button' }
        default { }
      }
      if ($null -eq $kind) { continue }
      $toggle = $null
      $invoke = $null
      $selection = $null
      $valuePattern = $null
      if ($kind -eq 'switch') {
        try { $toggle = $element.GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern) } catch {}
        if ($null -eq $toggle) {
          try { $invoke = $element.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern) } catch {}
        }
      } elseif ($kind -eq 'radio') {
        try { $selection = $element.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern) } catch {}
        if ($null -eq $selection) {
          try { $toggle = $element.GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern) } catch {}
        }
      } elseif ($kind -eq 'button') {
        # Minimize, Maximize and Close belong to the window, and are there before the page is.
        $parent = [System.Windows.Automation.TreeWalker]::ControlViewWalker.GetParent($element)
        if ($null -ne $parent -and $parent.Current.ControlType.ProgrammaticName -eq 'ControlType.TitleBar') { continue }
        try { $toggle = $element.GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern) } catch {}
        if ($null -ne $toggle) { $kind = 'switch' }
        else {
          try { $invoke = $element.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern) } catch {}
        }
      } elseif ($kind -eq 'link') {
        try { $invoke = $element.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern) } catch {}
      } elseif ($kind -ne 'drop-down') {
        try { $valuePattern = $element.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern) } catch {}
      }
      $value = ''
      if ($kind -eq 'switch' -or $kind -eq 'radio') {
        if ($null -ne $toggle) {
          if ($toggle.Current.ToggleState -eq [System.Windows.Automation.ToggleState]::On) { $value = 'on' }
          else { $value = 'off' }
        } elseif ($null -ne $selection) {
          if ($selection.Current.IsSelected) { $value = 'on' } else { $value = 'off' }
        } else { $value = 'off' }
      } elseif ($kind -eq 'text field' -or $kind -eq 'number field') {
        if ($null -ne $valuePattern) {
          $found = [string]$valuePattern.Current.Value
          if ($found.Length -eq 0) { $value = '(empty)' } else { $value = $found -replace "`n", '\n' }
        } else { $value = '(empty)' }
      } elseif ($kind -eq 'drop-down') {
        $value = Get-DropDownValue $element ([bool]$ReadCombos)
      } elseif ($kind -eq 'slider') {
        if ($null -ne $valuePattern) { $value = [string]$valuePattern.Current.Value }
      }
      $result.Add([pscustomobject]@{
        Element = $element
        Kind = $kind
        Name = $name
        Value = $value
        Toggle = $toggle
        Invoke = $invoke
        Selection = $selection
        ValuePattern = $valuePattern
      }) | Out-Null
    } catch { }
  }
  return @($result)
}
function Get-MatchedControl($Controls, [string]$Name) {
  $wanted = $Name.Trim().ToLowerInvariant()
  $matches = @($Controls | Where-Object { $_.Name.Trim().ToLowerInvariant() -eq $wanted })
  $allNames = (@($Controls | ForEach-Object { "$($_.Kind) `"$($_.Name)`"" } | Select-Object -Unique) -join ', ')
  if ($matches.Count -eq 0) {
    throw "no control named `"$Name`". Controls: $allNames"
  }
  if ($matches.Count -gt 1) {
    $labels = (@($matches | ForEach-Object { "$($_.Kind) `"$($_.Name)`"" }) -join ', ')
    throw "several controls match `"$Name`": $labels. Controls: $allNames"
  }
  return $matches[0]
}

function Get-ControlsSnapshotForPid([int]$ProcessId) {
  $window = Get-SettingsWindow $ProcessId
  if ($null -eq $window) { return '' }
  $controls = @(Get-Controls $window)
  return (($controls | ForEach-Object { "$($_.Kind)|$($_.Name)|$($_.Value)" }) -join "`n")
}

function Wait-ControlsChanged([int]$ProcessId, [string]$Before, [int]$Milliseconds) {
  $deadline = [DateTime]::UtcNow.AddMilliseconds($Milliseconds)
  $changed = $false
  $last = $Before
  $stable = 0
  while ([DateTime]::UtcNow -lt $deadline) {
    Start-Sleep -Milliseconds 120
    $now = Get-ControlsSnapshotForPid $ProcessId
    if ($now -eq $last) {
      $stable++
      if ($changed -and $stable -ge 2) { return $true }
    } else {
      $last = $now
      $stable = 0
      if ($now -ne $Before) { $changed = $true }
    }
  }
  return $changed
}

function Ensure-SettingsWindow($Journal) {
  $appPid = Get-JournalAppPid $Journal
  $exe = [string]$Journal.appExe
  $deadline = [DateTime]::UtcNow.AddSeconds(20)
  while ([DateTime]::UtcNow -lt $deadline) {
    $window = Get-SettingsWindow $appPid
    if ($null -ne $window) { return $window }
    try { [void](Invoke-AppCommandRaw $exe @('show') 5000) } catch {}
    Start-Sleep -Milliseconds 300
  }
  throw 'the Settings window did not open'
}

function Get-JournalAppPid($Journal) {
  $entries = @()
  $raw = $Journal.appPids
  if ($null -ne $raw) { $entries = @($raw) }
  for ($i = $entries.Count - 1; $i -ge 0; $i--) {
    $entry = $entries[$i]
    if ($null -eq $entry) { continue }
    if (Test-ProcessIdentity ([int]$entry.pid) $entry.start) { return [int]$entry.pid }
  }
  return 0
}

function Get-ActiveJournal {
  if (-not (Test-Path -LiteralPath $script:JournalPath)) {
    Stop-TryApp 'no app is running for this worktree' "$($script:Self) up"
  }
  $journal = Read-JsonFile $script:JournalPath
  if ($null -eq $journal) {
    Stop-TryApp "the journal $($script:JournalPath) is unreadable" "$($script:Self) down"
  }
  if ((Normalize-Path $journal.worktree) -ne (Normalize-Path $script:Root)) {
    Stop-TryApp "another worktree holds this machine: $($journal.worktree) (pid $($journal.holderPid), stage $($journal.stage))" "run try-app down in $($journal.worktree)"
  }
  $appPid = Get-JournalAppPid $journal
  if ($appPid -le 0) {
    Stop-TryApp 'the app from this run is not running' "$($script:Self) up"
  }
  return $journal
}

function ConvertTo-SendKeys([string]$Text) {
  $special = '+-^%~(){}[]'
  $sb = New-Object System.Text.StringBuilder
  foreach ($ch in $Text.ToCharArray()) {
    $s = [string]$ch
    if ($ch -eq "`n") { [void]$sb.Append('{ENTER}') }
    elseif ($ch -eq "`t") { [void]$sb.Append('{TAB}') }
    elseif ($special.Contains($s)) {
      [void]$sb.Append('{')
      [void]$sb.Append($ch)
      [void]$sb.Append('}')
    } else { [void]$sb.Append($ch) }
  }
  return $sb.ToString()
}

function Wait-ControlValue([int]$ProcessId, [string]$Name, [string]$Expected, [int]$Milliseconds) {
  $deadline = [DateTime]::UtcNow.AddMilliseconds($Milliseconds)
  $wanted = $Name.Trim().ToLowerInvariant()
  while ([DateTime]::UtcNow -lt $deadline) {
    $window = Get-SettingsWindow $ProcessId
    if ($null -ne $window) {
      $controls = @(Get-Controls $window)
      $matches = @($controls | Where-Object { $_.Name.Trim().ToLowerInvariant() -eq $wanted })
      if ($matches.Count -eq 1 -and $matches[0].Value -eq $Expected) { return $true }
    }
    Start-Sleep -Milliseconds 150
  }
  return $false
}

function Save-WindowPicture([int]$ProcessId, [string]$Path) {
  Ensure-Win32
  [TryAppWin32]::SetProcessDPIAware() | Out-Null
  $hwnd = [TryAppWin32]::FindWindow($ProcessId, 'Thalvi settings')
  if ($hwnd -eq [IntPtr]::Zero) { throw 'the Settings window is not open' }
  $rect = [TryAppWin32]::WindowRect($hwnd)
  $width = [int]$rect[2] - [int]$rect[0]
  $height = [int]$rect[3] - [int]$rect[1]
  if ($width -le 0 -or $height -le 0) { throw 'the Settings window has no size' }
  Add-Type -AssemblyName System.Drawing
  $bitmap = New-Object System.Drawing.Bitmap($width, $height)
  $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
  $hdc = $graphics.GetHdc()
  $ok = [TryAppWin32]::PrintWindowTo($hwnd, $hdc, 2)
  if (-not $ok) { $ok = [TryAppWin32]::PrintWindowTo($hwnd, $hdc, 0) }
  $graphics.ReleaseHdc($hdc)
  $graphics.Dispose()
  if (-not $ok) {
    $bitmap.Dispose()
    throw 'PrintWindow could not take a picture of the Settings window'
  }
  $bitmap.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png)
  $bitmap.Dispose()
}

function Invoke-Look {
  $journal = Get-ActiveJournal
  $appPid = Get-JournalAppPid $journal
  $exe = [string]$journal.appExe
  $state = Get-AppJson $exe @('state') 8000
  if ($null -eq $state) {
    Stop-TryApp 'the app is not answering state' "$($script:Self) up"
  }
  Write-Output 'state:'
  Write-Output (ConvertTo-Json -InputObject $state -Depth 10)
  Ensure-SettingsWindow $journal | Out-Null
  $window = Get-SettingsWindow $appPid
  $controls = @()
  if ($null -ne $window) { $controls = @(Get-Controls $window -ReadCombos) }
  if ($controls.Count -gt 0) {
    Write-Output 'controls:'
    foreach ($control in $controls) {
      $line = $control.Kind.PadRight(11) + ' ' + $control.Name
      if ($control.Value) { $line += '  ' + $control.Value }
      Write-Output $line
    }
  } else {
    Write-Output 'controls: this webview did not expose its controls through UI Automation (state and picture follow)'
  }
  $picture = Join-Path (Get-WorktreeDir) 'look.png'
  if (Test-Path -LiteralPath $picture) { Remove-Item -LiteralPath $picture -Force }
  Save-WindowPicture $appPid $picture
  Write-Output "picture: $picture"
}

function Invoke-Press([string]$Name) {
  $journal = Get-ActiveJournal
  $appPid = Get-JournalAppPid $journal
  $window = Ensure-SettingsWindow $journal
  $controls = @(Get-Controls $window)
  if ($controls.Count -eq 0) {
    Stop-TryApp 'the Settings window has no controls exposed through UI Automation' "$($script:Self) look"
  }
  try { $control = Get-MatchedControl $controls $Name } catch { Stop-TryApp $_.Exception.Message "$($script:Self) look" }
  $before = Get-ControlsSnapshotForPid $appPid
  if ($null -ne $control.Toggle) {
    $control.Toggle.Toggle()
  } elseif ($null -ne $control.Selection) {
    $control.Selection.Select()
  } elseif ($null -ne $control.Invoke) {
    $control.Invoke.Invoke()
  } else {
    Stop-TryApp "`"$Name`" has no action to press" "$($script:Self) look"
  }
  [void](Wait-ControlsChanged $appPid $before 3000)
  Write-Output "pressed: $Name"
}

function Invoke-TypeControl([string]$Name, [string]$Text) {
  Ensure-Win32
  Ensure-Forms
  $journal = Get-ActiveJournal
  $appPid = Get-JournalAppPid $journal
  $window = Ensure-SettingsWindow $journal
  $controls = @(Get-Controls $window)
  if ($controls.Count -eq 0) {
    Stop-TryApp 'the Settings window has no controls exposed through UI Automation' "$($script:Self) look"
  }
  try { $control = Get-MatchedControl $controls $Name } catch { Stop-TryApp $_.Exception.Message "$($script:Self) look" }
  if ($control.Kind -ne 'text field' -and $control.Kind -ne 'number field' -and $control.Kind -ne 'drop-down') {
    Stop-TryApp "control `"$Name`" is a $($control.Kind), not a text field or drop-down" "$($script:Self) press `"$Name`""
  }
  $hwnd = [TryAppWin32]::FindWindow($appPid, 'Thalvi settings')
  if ($hwnd -eq [IntPtr]::Zero) { $hwnd = [TryAppWin32]::FindWindow($appPid, $null) }
  if ($hwnd -eq [IntPtr]::Zero) { Stop-TryApp 'the Settings window is not open' "$($script:Self) up" }
  [TryAppWin32]::FocusWindow($hwnd) | Out-Null
  Start-Sleep -Milliseconds 150
  if ($control.Kind -eq 'drop-down') {
    $comboState = Get-ComboOptions $control.Element
    $options = @($comboState.Options)
    if ($options.Count -eq 0) {
      try { if ($null -ne $comboState.Expand) { $comboState.Expand.Collapse() } } catch {}
      Stop-TryApp "could not read the options of drop-down `"$Name`"" "$($script:Self) look"
    }
    $optionNames = @($options | ForEach-Object { $_.Name })
    $wantedText = $Text.Trim().ToLowerInvariant()
    $matches = @($options | Where-Object { $_.Name.Trim().ToLowerInvariant() -eq $wantedText })
    if ($matches.Count -eq 0) {
      try { if ($null -ne $comboState.Expand) { $comboState.Expand.Collapse() } } catch {}
      Stop-TryApp "no option `"$Text`" in drop-down `"$Name`". Options: $($optionNames -join ', ')" "$($script:Self) look"
    }
    $target = $matches[0]
    $selected = $false
    if ($null -ne $target.Selection) {
      try { $target.Selection.Select(); $selected = $true } catch { $selected = $false }
    }
    if (-not $selected) {
      try {
        $invoke = $target.Element.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
        $invoke.Invoke()
        $selected = $true
      } catch { $selected = $false }
    }
    try { if ($null -ne $comboState.Expand) { $comboState.Expand.Collapse() } } catch {}
    if (-not $selected) {
      Stop-TryApp "could not select option `"$Text`" in drop-down `"$Name`"" "$($script:Self) look"
    }
    $confirmed = $false
    $deadline = [DateTime]::UtcNow.AddSeconds(3)
    while ([DateTime]::UtcNow -lt $deadline) {
      $currentWindow = Get-SettingsWindow $appPid
      if ($null -ne $currentWindow) {
        $currentControls = @(Get-Controls $currentWindow -ReadCombos)
        $wanted = $Name.Trim().ToLowerInvariant()
        $currentMatch = @($currentControls | Where-Object { $_.Name.Trim().ToLowerInvariant() -eq $wanted })
        if ($currentMatch.Count -eq 1 -and $currentMatch[0].Value -eq $Text) {
          $confirmed = $true
          break
        }
      }
      Start-Sleep -Milliseconds 150
    }
    if (-not $confirmed) {
      Stop-TryApp "the drop-down `"$Name`" did not become `"$Text`"" "$($script:Self) look"
    }
    Write-Output "typed: $Name = $Text"
    return
  }
  $control.Element.SetFocus()
  Start-Sleep -Milliseconds 100
  if ([TryAppWin32]::ForegroundProcessId() -ne $appPid) {
    Stop-TryApp 'the Settings window did not take the foreground for typing' "$($script:Self) up"
  }
  $typed = $false
  try {
    [System.Windows.Forms.SendKeys]::SendWait('^a')
    Start-Sleep -Milliseconds 60
    [System.Windows.Forms.SendKeys]::SendWait((ConvertTo-SendKeys $Text))
    Start-Sleep -Milliseconds 60
    [System.Windows.Forms.SendKeys]::SendWait('{TAB}')
    $typed = $true
  } catch { $typed = $false }
  if (-not $typed -or -not (Wait-ControlValue $appPid $Name $Text 2500)) {
    if ($null -ne $control.ValuePattern) {
      try {
        $control.ValuePattern.SetValue($Text)
        [TryAppWin32]::FocusWindow($hwnd) | Out-Null
        [System.Windows.Forms.SendKeys]::SendWait('{TAB}')
      } catch {}
    }
  }
  if (-not (Wait-ControlValue $appPid $Name $Text 6000)) {
    $actual = ''
    $currentWindow = Get-SettingsWindow $appPid
    if ($null -ne $currentWindow) {
      $current = @(Get-Controls $currentWindow)
      $wanted = $Name.Trim().ToLowerInvariant()
      $matches = @($current | Where-Object { $_.Name.Trim().ToLowerInvariant() -eq $wanted })
      if ($matches.Count -ge 1) { $actual = $matches[0].Value }
    }
    Stop-TryApp "`"$Name`" is `"$actual`", not `"$Text`"" "$($script:Self) look"
  }
  Write-Output "typed: $Name = $Text"
}

function Stop-AllThalvi {
  $procs = @(Get-Process -Name 'thalvi-desktop' -ErrorAction SilentlyContinue)
  if ($procs.Count -eq 0) { return }
  foreach ($p in $procs) {
    $path = $null
    try { $path = $p.Path } catch {}
    if ($path -and (Test-Path -LiteralPath $path)) {
      try { [void](Invoke-AppCommandRaw $path @('quit') 5000) } catch {}
    }
  }
  $deadline = [DateTime]::UtcNow.AddSeconds(10)
  while ([DateTime]::UtcNow -lt $deadline) {
    if (@(Get-Process -Name 'thalvi-desktop' -ErrorAction SilentlyContinue).Count -eq 0) { return }
    Start-Sleep -Milliseconds 200
  }
  foreach ($p in @(Get-Process -Name 'thalvi-desktop' -ErrorAction SilentlyContinue)) {
    Stop-ProcessTree $p.Id
  }
  $deadline = [DateTime]::UtcNow.AddSeconds(5)
  while ([DateTime]::UtcNow -lt $deadline) {
    if (@(Get-Process -Name 'thalvi-desktop' -ErrorAction SilentlyContinue).Count -eq 0) { return }
    Start-Sleep -Milliseconds 150
  }
  throw 'a Thalvi process did not stop'
}

function Stop-RecordedHelpers($Journal) {
  $helpers = @()
  $raw = $Journal.helperPids
  if ($null -ne $raw) { $helpers = @($raw) }
  foreach ($entry in $helpers) {
    if ($null -eq $entry) { continue }
    if (Test-ProcessIdentity ([int]$entry.pid) $entry.start) {
      Stop-ProcessTree ([int]$entry.pid)
    }
  }
}

# Ends an `up` of this worktree that still runs, whether it builds, waits for the machine or starts the app.
function Stop-RunningUp {
  $up = Read-JsonFile (Join-Path (Get-WorktreeDir) 'up.json')
  if ($null -eq $up -or -not (Test-ProcessIdentity ([int]$up.pid) $up.start)) { return $false }
  Stop-ProcessTree ([int]$up.pid)
  $deadline = [DateTime]::UtcNow.AddSeconds(10)
  while (Test-ProcessIdentity ([int]$up.pid) $up.start) {
    if ([DateTime]::UtcNow -ge $deadline) { throw "could not stop the running up (pid $($up.pid))" }
    Start-Sleep -Milliseconds 100
  }
  return $true
}

# The test folder leaves the data folder's place in one rename, so a down that is cut off while deleting it can be
# run again. Invoke-DownJournal deletes it.
function Restore-DataDir($Journal) {
  $dataDir = [string]$Journal.dataDir
  $backupDir = [string]$Journal.backupDir
  $testDir = [string]$Journal.testDir
  $markerPath = Join-Path $dataDir '.try-app-test'
  $originalPresent = $Journal.originalPresent -eq $true
  $hasMarker = Test-Path -LiteralPath $markerPath -PathType Leaf
  if ($originalPresent) {
    if (Test-Path -LiteralPath $backupDir) {
      if (Test-Path -LiteralPath $dataDir) {
        if (-not $hasMarker) {
          throw "refusing to replace ${dataDir}: it has no try-app marker and the saved folder is still at $backupDir"
        }
        Move-Item -LiteralPath $dataDir -Destination $testDir
      }
      Move-Item -LiteralPath $backupDir -Destination $dataDir
      return
    }
    if (Test-Path -LiteralPath $dataDir) {
      if ($hasMarker) {
        throw "the saved folder $backupDir is missing, and $dataDir is a test folder; refusing to delete it"
      }
      return
    }
    throw "both the original data folder $dataDir and its saved copy $backupDir are missing"
  }
  if (Test-Path -LiteralPath $dataDir) {
    if ($hasMarker) { Move-Item -LiteralPath $dataDir -Destination $testDir }
  }
}

function Invoke-DownJournal($Journal, [string]$JournalPath) {
  $runId = [string]($Journal.runId)
  $takeover = ($Journal.takeover) -eq $true
  if ($takeover) {
    Stop-RecordedHelpers $Journal
    $appPids = @()
    $rawApp = $Journal.appPids
    if ($null -ne $rawApp) { $appPids = @($rawApp) }
    foreach ($entry in $appPids) {
      if ($null -eq $entry) { continue }
      if (Test-ProcessIdentity ([int]$entry.pid) $entry.start) {
        Stop-ProcessTree ([int]$entry.pid)
      }
    }
    Stop-AllThalvi
    if (($Journal.startupSaved) -eq $true) {
      Restore-StartupRegistry ($Journal.startup)
    }
    Restore-DataDir $Journal
    if (($Journal.clipboardSaved) -eq $true) {
      $clipboardFile = [string]($Journal.clipboardFile)
      if ($clipboardFile -and (Test-Path -LiteralPath $clipboardFile)) {
        Set-ClipboardSnapshot (Import-Clixml -LiteralPath $clipboardFile)
      }
    }
    $resident = $Journal.resident
    if ($null -ne $resident -and $resident.ran -eq $true) {
      $residentPath = [string]$resident.path
      if (-not (Test-Path -LiteralPath $residentPath)) {
        throw "the resident Thalvi executable $residentPath is missing; it was not restarted"
      }
      $residentLog = Join-Path $script:StateRoot 'resident.log'
      if (Test-Path -LiteralPath $residentLog) { Remove-Item -LiteralPath $residentLog -Force }
      Ensure-Win32
      [TryAppWin32]::StartHidden($residentPath, @('--login'), $script:Root, $residentLog) | Out-Null
      $deadline = [DateTime]::UtcNow.AddSeconds(15)
      $started = $false
      while ([DateTime]::UtcNow -lt $deadline) {
        $state = Get-AppJson $residentPath @('state') 2000
        if ($null -ne $state -and $state.ok -eq $true) { $started = $true; break }
        Start-Sleep -Milliseconds 250
      }
      if (-not $started) { throw 'the resident Thalvi did not start again' }
      if ($resident.paused -eq $true) {
        [void](Invoke-AppCommandRaw $residentPath @('pause') 5000)
      }
    }
    $testDir = [string]$Journal.testDir
    if (Test-Path -LiteralPath $testDir) { Remove-Item -LiteralPath $testDir -Recurse -Force }
  }
  if (Test-Path -LiteralPath $script:PrivateDir) {
    Remove-Item -LiteralPath $script:PrivateDir -Recurse -Force -ErrorAction SilentlyContinue
  }
  if (Test-Path -LiteralPath $JournalPath) {
    $current = Read-JsonFile $JournalPath
    if ($null -eq $current -or [string]$current.runId -eq $runId) {
      Remove-Item -LiteralPath $JournalPath -Force
    }
  }
}

function Invoke-Down {
  $journalPath = $script:JournalPath
  $stoppedUp = Stop-RunningUp
  if ($stoppedUp) { Write-Output 'down: stopped the up that was still running' }
  if (-not (Test-Path -LiteralPath $journalPath)) {
    if (-not $stoppedUp) { Write-Output 'down: nothing to stop' }
    return
  }
  $mutex = Lock-Journal
  $journal = $null
  try {
    if (-not (Test-Path -LiteralPath $journalPath)) {
      if (-not $stoppedUp) { Write-Output 'down: nothing to stop' }
      return
    }
    $journal = Read-JsonFile $journalPath
    if ($null -eq $journal) { throw "the journal $journalPath is unreadable" }
    if (Test-JournalHolderAlive $journal) {
      if ((Normalize-Path $journal.worktree) -ne (Normalize-Path $script:Root)) {
        if ($stoppedUp) { return }
        throw "another worktree holds this machine: $($journal.worktree) (pid $($journal.holderPid), stage $($journal.stage)); run try-app down there"
      }
    }
    $journal.holderPid = $PID
    $journal.holderStart = (Get-OwnProcessStart)
    $journal.stage = 'down'
    Write-JsonFileAtomic $journalPath $journal
  } finally {
    Unlock-Journal $mutex
  }
  Invoke-DownJournal $journal $journalPath
  if (($journal.takeover) -eq $true) {
    Write-Output 'down: restored the machine'
  } elseif (-not $stoppedUp) {
    Write-Output 'down: nothing to stop'
  }
}

function Invoke-Feed([string]$Wav) {
  if ([string]::IsNullOrEmpty($Wav) -or -not (Test-Path -LiteralPath $Wav -PathType Leaf)) {
    Stop-TryApp "no WAV file: $Wav" "$($script:Self) feed <wav>"
  }
  $wavPath = (Resolve-Path -LiteralPath $Wav).Path
  $journal = Get-ActiveJournal
  $appPid = Get-JournalAppPid $journal
  $exe = [string]$journal.appExe
  $scratchDir = Join-Path (Get-WorktreeDir) 'scratch'
  New-Item -ItemType Directory -Force -Path $scratchDir | Out-Null
  $readback = Join-Path $scratchDir 'readback.txt'
  $helperScript = Join-Path $scratchDir 'scratch.ps1'
  $scratchLog = Join-Path $scratchDir 'scratch.log'
  if (Test-Path -LiteralPath $readback) { Remove-Item -LiteralPath $readback -Force }
  if (Test-Path -LiteralPath $scratchLog) { Remove-Item -LiteralPath $scratchLog -Force }
  [System.IO.File]::WriteAllText($readback, '', (New-Object System.Text.UTF8Encoding $false))
  $scriptText = @'
param([string]$Readback)
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false
$form = New-Object System.Windows.Forms.Form
$form.Text = 'Thalvi try-app scratch'
$form.Width = 650
$form.Height = 330
$form.StartPosition = 'CenterScreen'
$box = New-Object System.Windows.Forms.TextBox
$box.Multiline = $true
$box.Dock = 'Fill'
$form.Controls.Add($box)
$utf8 = New-Object System.Text.UTF8Encoding $false
$box.Add_TextChanged({ try { [System.IO.File]::WriteAllText($Readback, $box.Text, $utf8) } catch {} })
$form.Add_Shown({ $form.Activate(); $box.Focus() })
try { [System.Windows.Forms.Application]::Run($form) } finally { $form.Dispose() }
'@
  [System.IO.File]::WriteAllText($helperScript, $scriptText, (New-Object System.Text.UTF8Encoding $false))
  $psExe = Join-Path $PSHOME 'powershell.exe'
  if (-not (Test-Path -LiteralPath $psExe)) { $psExe = (Get-Process -Id $PID).Path }
  Ensure-Win32
  $helperPid = [TryAppWin32]::StartHidden($psExe, @('-NoProfile', '-STA', '-ExecutionPolicy', 'Bypass', '-File', $helperScript, '-Readback', $readback), $scratchDir, $scratchLog)
  $helperStart = Get-ProcessStart $helperPid
  $helpers = @()
  $rawHelpers = $journal.helperPids
  if ($null -ne $rawHelpers) { $helpers = @($rawHelpers) }
  if ($null -ne $helperStart) {
    $helpers += [pscustomobject]@{ pid = $helperPid; start = $helperStart }
    Update-JournalFields $journal @{ helperPids = $helpers }
  }
  $hwnd = [IntPtr]::Zero
  try {
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    while ([DateTime]::UtcNow -lt $deadline) {
      $hwnd = [TryAppWin32]::FindWindow($helperPid, 'Thalvi try-app scratch')
      if ($hwnd -ne [IntPtr]::Zero) { break }
      Start-Sleep -Milliseconds 150
    }
    if ($hwnd -eq [IntPtr]::Zero) { throw 'the scratch window did not open' }
    $focused = $false
    $deadline = [DateTime]::UtcNow.AddSeconds(5)
    while ([DateTime]::UtcNow -lt $deadline) {
      [TryAppWin32]::FocusWindow($hwnd) | Out-Null
      Start-Sleep -Milliseconds 100
      if ([TryAppWin32]::ForegroundProcessId() -eq $helperPid) { $focused = $true; break }
    }
    if (-not $focused) { throw 'the scratch window did not take focus' }
    $res = Invoke-AppCommandRaw $exe @('feed', $wavPath) 300000
    if ($res.exit -ne 0) {
      throw "the app refused the feed: $($res.stdout.Trim()) $($res.stderr.Trim())"
    }
    $reply = $null
    try { $reply = $res.stdout | ConvertFrom-Json } catch { throw "the app gave a bad feed reply: $($res.stdout.Trim())" }
    if ($reply.ok -ne $true) { throw "the app refused the feed: $($res.stdout.Trim())" }
    $deadline = [DateTime]::UtcNow.AddSeconds(45)
    $arrived = ''
    while ([DateTime]::UtcNow -lt $deadline) {
      $text = ''
      try { $text = [System.IO.File]::ReadAllText($readback, [System.Text.Encoding]::UTF8) } catch {}
      if (-not [string]::IsNullOrEmpty($text)) {
        $state = Get-AppJson $exe @('state') 5000
        if ($null -ne $state -and -not (Test-StateBusy $state)) {
          $arrived = $text
          break
        }
      }
      Start-Sleep -Milliseconds 250
    }
    if ([string]::IsNullOrEmpty($arrived)) {
      try { [void](Invoke-AppCommandRaw $exe @('cancel') 10000) } catch {}
      throw "no text arrived from $(Split-Path -Leaf $wavPath); feed needs a 16 kHz mono PCM WAV that starts with the wake phrase `"Hey Thalvi`" and ends with an ending phrase such as `"Finish dictation.`""
    }
    Write-Output "text: $arrived"
  } finally {
    [TryAppWin32]::CloseWindowHandle($hwnd)
    $deadline = [DateTime]::UtcNow.AddSeconds(3)
    while ($null -ne $helperStart -and (Test-ProcessIdentity $helperPid $helperStart) -and [DateTime]::UtcNow -lt $deadline) {
      Start-Sleep -Milliseconds 100
    }
    if ($null -ne $helperStart -and (Test-ProcessIdentity $helperPid $helperStart)) {
      Stop-ProcessTree $helperPid
    }
  }
}

function Invoke-Up {
  param([string]$ConfigFile = '')
  Ensure-Win32
  if ($ConfigFile) {
    if (-not (Test-Path -LiteralPath $ConfigFile -PathType Leaf)) {
      Stop-TryApp "config file not found: $ConfigFile" "$($script:Self) up"
    }
    $ConfigFile = (Resolve-Path -LiteralPath $ConfigFile).Path
    $rawConfig = [System.IO.File]::ReadAllText($ConfigFile, [System.Text.Encoding]::UTF8)
    $parsedConfig = $null
    try { $parsedConfig = $rawConfig | ConvertFrom-Json } catch {
      Stop-TryApp "config file is not valid JSON: $ConfigFile" "$($script:Self) up"
    }
    $forbidden = Test-ForbiddenConfig $parsedConfig
    if ($forbidden) {
      Stop-TryApp "a --config file with $forbidden is refused on Windows: it would use the real Credential Manager" "$($script:Self) up"
    }
  }
  $journal = $null
  try {
    [void](Stop-RunningUp)
    $up = [pscustomobject]@{ pid = $PID; start = (Get-OwnProcessStart) }
    Write-JsonFileAtomic (Join-Path (Get-WorktreeDir) 'up.json') $up
    $journal = Enter-TryAppLock 'build'
    $missing = @(Get-CheckMissing)
    if ($missing.Count -gt 0) {
      Remove-Item -LiteralPath $script:JournalPath -Force
      Write-CheckMissing $missing 'windows'
      exit 1
    }
    $exe = Ensure-Built
    Update-JournalFields $journal @{ stage = 'build-done'; appExe = $exe }
    $resident = [pscustomobject]@{ ran = $false; path = ''; paused = $false }
    $running = @(Get-Process -Name 'thalvi-desktop' -ErrorAction SilentlyContinue)
    if ($running.Count -gt 0) {
      $process = $running | Where-Object { $_.Path } | Select-Object -First 1
      if ($null -eq $process) { $process = $running[0] }
      $residentPath = $null
      try { $residentPath = $process.Path } catch {}
      if (-not $residentPath) { throw 'a Thalvi is running, but its executable path cannot be read' }
      $residentState = Get-AppJson $residentPath @('state') 5000
      if ($null -eq $residentState -or $residentState.ok -ne $true) {
        throw "the running Thalvi at $residentPath did not answer state"
      }
      if (Test-StateBusy $residentState) {
        throw 'the resident Thalvi is capturing; wait for the dictation to finish before try-app up'
      }
      $resident.ran = $true
      $resident.path = $residentPath
      $resident.paused = ($residentState.paused -eq $true)
    }
    Update-JournalFields $journal @{ stage = 'saving-state' }
    New-Item -ItemType Directory -Force -Path $script:PrivateDir | Out-Null
    New-PrivateDir $script:PrivateDir
    $startupSaved = Save-StartupRegistry
    $clipboardFile = Join-Path $script:PrivateDir ('clipboard-' + $journal.runId + '.xml')
    # ConvertFrom-Json in Windows PowerShell 5.1 refuses text over 2 MB, which a picture can reach.
    Get-ClipboardSnapshot | Export-Clixml -LiteralPath $clipboardFile
    Update-JournalFields $journal @{
      takeover = $true
      stage = 'takeover'
      resident = $resident
      startupSaved = $true
      startup = $startupSaved
      clipboardSaved = $true
      clipboardFile = $clipboardFile
    }
    if ($resident.ran) {
      try { [void](Invoke-AppCommandRaw $resident.path @('quit') 10000) } catch {}
      $deadline = [DateTime]::UtcNow.AddSeconds(15)
      while ([DateTime]::UtcNow -lt $deadline) {
        if (@(Get-Process -Name 'thalvi-desktop' -ErrorAction SilentlyContinue).Count -eq 0) { break }
        Start-Sleep -Milliseconds 200
      }
      if (@(Get-Process -Name 'thalvi-desktop' -ErrorAction SilentlyContinue).Count -gt 0) {
        throw 'the resident Thalvi did not quit'
      }
    }
    $dataDir = [string]$journal.dataDir
    $backupDir = [string]$journal.backupDir
    $originalPresent = Test-Path -LiteralPath $dataDir
    Update-JournalFields $journal @{ stage = 'moving-data'; originalPresent = $originalPresent }
    if ($originalPresent) {
      if (Test-Path -LiteralPath $backupDir) { throw "the saved folder $backupDir already exists" }
      Move-Item -LiteralPath $dataDir -Destination $backupDir
    }
    Update-JournalFields $journal @{ stage = 'creating-test-data' }
    # The marker is in the folder before the folder takes the data folder's place.
    $testDir = [string]$journal.testDir
    New-Item -ItemType Directory -Force -Path $testDir | Out-Null
    [System.IO.File]::WriteAllText((Join-Path $testDir '.try-app-test'), ([string]$journal.runId + "`n" + $script:Root + "`n"), (New-Object System.Text.UTF8Encoding $false))
    Move-Item -LiteralPath $testDir -Destination $dataDir
    $modelsSource = if ($originalPresent) { Join-Path $backupDir 'models' } else { '' }
    if (-not $modelsSource -or -not (Test-Path -LiteralPath $modelsSource)) {
      throw "the models folder is missing at $modelsSource; run try-app check"
    }
    $modelsDest = Join-Path $dataDir 'models'
    New-Item -ItemType Directory -Force -Path $modelsDest | Out-Null
    foreach ($pin in @(Get-PinnedModels)) {
      $source = Join-Path $modelsSource $pin.Name
      if (-not (Test-Path -LiteralPath $source)) { throw "missing model $source" }
      $dest = Join-Path $modelsDest $pin.Name
      try {
        New-Item -ItemType HardLink -Path $dest -Target $source -ErrorAction Stop | Out-Null
      } catch {
        Copy-Item -LiteralPath $source -Destination $dest -Force
      }
    }
    $configDir = Join-Path $dataDir 'try-app'
    New-Item -ItemType Directory -Force -Path $configDir | Out-Null
    $appConfig = Join-Path $configDir 'desktop.json'
    if ($ConfigFile) {
      Copy-Item -LiteralPath $ConfigFile -Destination $appConfig -Force
    } else {
      [System.IO.File]::WriteAllText($appConfig, $script:DefaultConfig, (New-Object System.Text.UTF8Encoding $false))
    }
    Update-JournalFields $journal @{ stage = 'starting-app'; appConfig = $appConfig }
    $worktreeDir = Get-WorktreeDir
    $appLog = Join-Path $worktreeDir 'app.log'
    if (Test-Path -LiteralPath $appLog) { Remove-Item -LiteralPath $appLog -Force }
    $savedProxy = @{
      HTTPS_PROXY = $env:HTTPS_PROXY
      HTTP_PROXY = $env:HTTP_PROXY
      ALL_PROXY = $env:ALL_PROXY
      NO_PROXY = $env:NO_PROXY
    }
    $appPid = 0
    try {
      $env:HTTPS_PROXY = 'http://127.0.0.1:1'
      $env:HTTP_PROXY = 'http://127.0.0.1:1'
      $env:ALL_PROXY = 'http://127.0.0.1:1'
      $env:NO_PROXY = ''
      $appPid = [TryAppWin32]::StartHidden($exe, @($appConfig), $script:Root, $appLog)
    } finally {
      $env:HTTPS_PROXY = $savedProxy.HTTPS_PROXY
      $env:HTTP_PROXY = $savedProxy.HTTP_PROXY
      $env:ALL_PROXY = $savedProxy.ALL_PROXY
      $env:NO_PROXY = $savedProxy.NO_PROXY
    }
    $appStart = Get-ProcessStart $appPid
    if ($null -eq $appStart) {
      throw "the app exited at once: $(Get-LogTail $appLog 8)"
    }
    $appPids = @([pscustomobject]@{ pid = $appPid; start = $appStart })
    Update-JournalFields $journal @{
      appPids = $appPids
      holderPid = $appPid
      holderStart = $appStart
      stage = 'app-started'
    }
    $state = $null
    $deadline = [DateTime]::UtcNow.AddSeconds(90)
    while ([DateTime]::UtcNow -lt $deadline) {
      if ([TryAppWin32]::HasDialogWindow($appPid)) {
        Start-Sleep -Milliseconds 300
        $tail = Get-LogTail $appLog 10
        Stop-ProcessTree $appPid
        throw "the app failed to start: $tail"
      }
      if (-not (Test-ProcessIdentity $appPid $appStart)) {
        $tail = Get-LogTail $appLog 10
        throw "the app exited before answering state: $tail"
      }
      $state = Get-AppJson $exe @('state') 5000
      if ($null -ne $state -and $state.ok -eq $true) { break }
      Start-Sleep -Milliseconds 400
    }
    if ($null -eq $state -or $state.ok -ne $true) {
      $tail = Get-LogTail $appLog 10
      Stop-ProcessTree $appPid
      throw "the app did not answer state within 90 s: $tail"
    }
    $deadline = [DateTime]::UtcNow.AddSeconds(120)
    while ($true) {
      $settled = Test-StateSettled $state
      if ($settled -ne 2) { break }
      if ([DateTime]::UtcNow -ge $deadline) {
        throw "the app did not become ready within 120 s (state: $($state | ConvertTo-Json -Compress -Depth 6))"
      }
      if (-not (Test-ProcessIdentity $appPid $appStart)) {
        throw "the app exited: $(Get-LogTail $appLog 10)"
      }
      Start-Sleep -Milliseconds 300
      $state = Get-AppJson $exe @('state') 5000
      if ($null -eq $state) { $state = [pscustomobject]@{ ok = $false } }
    }
    if ($settled -eq 1) {
      throw "the speech model did not become ready (state: $($state | ConvertTo-Json -Compress -Depth 6)): $(Get-LogTail $appLog 8)"
    }
    try { [void](Invoke-AppCommandRaw $exe @('show') 8000) } catch {}
    $deadline = [DateTime]::UtcNow.AddSeconds(20)
    $shown = $false
    while ([DateTime]::UtcNow -lt $deadline) {
      if ($null -ne (Get-SettingsWindow $appPid)) { $shown = $true; break }
      try { [void](Invoke-AppCommandRaw $exe @('show') 5000) } catch {}
      Start-Sleep -Milliseconds 300
    }
    if (-not $shown) { throw 'the Settings window did not open' }
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    while ([DateTime]::UtcNow -lt $deadline) {
      $window = Get-SettingsWindow $appPid
      if ($null -ne $window) {
        $controls = @(Get-Controls $window)
        if ($controls.Count -gt 0) { break }
      }
      Start-Sleep -Milliseconds 300
    }
    $commit = ''
    $git = Get-Command git -ErrorAction SilentlyContinue
    if ($git) {
      $gitResult = Invoke-AppCommandRaw $git.Source @('-C', $script:Root, 'rev-parse', 'HEAD') 5000
      if ($gitResult.exit -eq 0) { $commit = $gitResult.stdout.Trim() }
    }
    $sha = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Output "commit: $commit"
    Write-Output "binary: $exe"
    Write-Output "binary sha256: $sha"
    $stateText = $state | ConvertTo-Json -Compress -Depth 6
    if ($stateText -match 'Microphone not connected') {
      Write-Output 'state: failed (Microphone not connected is expected with the test settings)'
    }
  } catch {
    $message = $_.Exception.Message
    if ($null -eq $journal) {
      Stop-TryApp $message "$($script:Self) up"
    }
    $fresh = Read-JsonFile $script:JournalPath
    if ($null -eq $fresh -or $fresh.runId -ne $journal.runId) {
      Stop-TryApp $message "$($script:Self) up"
    }
    if ($fresh.takeover -ne $true) {
      Remove-Item -LiteralPath $script:JournalPath -Force -ErrorAction SilentlyContinue
      if (Test-Path -LiteralPath $script:PrivateDir) {
        Remove-Item -LiteralPath $script:PrivateDir -Recurse -Force -ErrorAction SilentlyContinue
      }
      Stop-TryApp $message "$($script:Self) up"
    }
    Stop-TryApp $message "$($script:Self) down"
  }
}

function Show-Usage {
  @'
usage: try-app check [--desktop windows]
       try-app up [--config FILE]
       try-app look
       try-app press NAME
       try-app type NAME TEXT
       try-app feed WAV
       try-app down
'@ | Write-Output
}

function Invoke-Main([string[]]$Arguments) {
  if ($Arguments.Count -eq 0) {
    Show-Usage
    exit 2
  }
  $command = $Arguments[0]
  $rest = @()
  if ($Arguments.Count -gt 1) { $rest = @($Arguments[1..($Arguments.Count - 1)]) }
  switch ($command) {
    'help' { Show-Usage; return }
    '-h' { Show-Usage; return }
    '--help' { Show-Usage; return }
    'check' {
      $desktop = 'windows'
      $i = 0
      while ($i -lt $rest.Count) {
        $arg = $rest[$i]
        if ($arg -eq '--desktop') {
          $i++
          if ($i -ge $rest.Count) { Stop-TryApp '--desktop needs windows' "$($script:Self) check" }
          $desktop = [string]$rest[$i]
          $i++
        } elseif ($arg -eq '-h' -or $arg -eq '--help') {
          Show-Usage
          return
        } else {
          Stop-TryApp "unknown argument: $arg" "$($script:Self) check"
        }
      }
      if ($desktop -ne 'windows') {
        Stop-TryApp "Windows has one desktop, not `"$desktop`"" "$($script:Self) check"
      }
      try { Invoke-Check $desktop } catch { Stop-TryApp $_.Exception.Message "$($script:Self) check" }
      return
    }
    'up' {
      $config = ''
      $i = 0
      while ($i -lt $rest.Count) {
        $arg = $rest[$i]
        if ($arg -eq '--config') {
          $i++
          if ($i -ge $rest.Count) { Stop-TryApp '--config needs a file' "$($script:Self) up" }
          $config = [string]$rest[$i]
          $i++
        } elseif ($arg -eq '--desktop') {
          $i++
          if ($i -ge $rest.Count) { Stop-TryApp '--desktop needs windows' "$($script:Self) up" }
          $desktop = [string]$rest[$i]
          if ($desktop -ne 'windows') { Stop-TryApp "Windows has one desktop, not `"$desktop`"" "$($script:Self) up" }
          $i++
        } elseif ($arg -eq '-h' -or $arg -eq '--help') {
          Show-Usage
          return
        } else {
          Stop-TryApp "unknown argument: $arg" "$($script:Self) up"
        }
      }
      try { Invoke-Up $config } catch { Stop-TryApp $_.Exception.Message "$($script:Self) up" }
      return
    }
    'look' {
      if ($rest.Count -ne 0) { Stop-TryApp 'look takes no arguments' "$($script:Self) look" }
      try { Invoke-Look } catch { Stop-TryApp $_.Exception.Message "$($script:Self) up" }
      return
    }
    'press' {
      if ($rest.Count -ne 1) { Stop-TryApp 'press takes one control name (quote names with spaces)' "$($script:Self) look" }
      try { Invoke-Press ([string]$rest[0]) } catch { Stop-TryApp $_.Exception.Message "$($script:Self) look" }
      return
    }
    'type' {
      if ($rest.Count -ne 2) { Stop-TryApp 'type takes a control name and text' "$($script:Self) look" }
      try { Invoke-TypeControl ([string]$rest[0]) ([string]$rest[1]) } catch { Stop-TryApp $_.Exception.Message "$($script:Self) look" }
      return
    }
    'feed' {
      if ($rest.Count -ne 1) { Stop-TryApp 'feed takes one WAV file' "$($script:Self) feed <wav>" }
      try { Invoke-Feed ([string]$rest[0]) } catch { Stop-TryApp $_.Exception.Message "$($script:Self) look" }
      return
    }
    'down' {
      if ($rest.Count -ne 0) { Stop-TryApp 'down takes no arguments' "$($script:Self) down" }
      try { Invoke-Down } catch { Stop-TryApp $_.Exception.Message "$($script:Self) down" }
      return
    }
    default {
      Show-Usage
      exit 2
    }
  }
}

if ($MyInvocation.InvocationName -ne '.') {
  Invoke-Main $args
}
