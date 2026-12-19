# Runs a script inside this account's interactive desktop session, for SSH sessions (which have no desktop): relay,
# browsers and fixture then start where the person can watch. Holds the shared desktop lock meanwhile.
# Usage: powershell -File desktop.ps1 -Script run_windows.ps1 -Arguments "-Lane edge" [-Owner "thread title"]
param([Parameter(Mandatory)][string]$Script, [string]$Arguments = "", [string]$Owner = "thalvi browse-bench")
$B = $PSScriptRoot; $lock = "$env:USERPROFILE\vox-desktop.lock"; $log = "$B\results\desktop-$([IO.Path]::GetFileNameWithoutExtension($Script)).log"
New-Item -ItemType Directory -Force "$B\results" | Out-Null
if (Test-Path $lock) { throw "desktop busy: $(Get-Content $lock)" }
"$Owner $(Get-Date -Format o)" | Set-Content $lock
try {
  $task = "thalvi-browse-bench"
  $cmd = "-NoProfile -ExecutionPolicy Bypass -WindowStyle Minimized -Command `"& '$B\$Script' $Arguments *> '$log'`""
  $a = New-ScheduledTaskAction -Execute "powershell.exe" -Argument $cmd -WorkingDirectory $B
  $p = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" -LogonType Interactive
  $s = New-ScheduledTaskSettingsSet -ExecutionTimeLimit (New-TimeSpan -Hours 2)
  Register-ScheduledTask -TaskName $task -Action $a -Principal $p -Settings $s -Force | Out-Null
  Start-ScheduledTask -TaskName $task
  Start-Sleep 3
  while ((Get-ScheduledTask -TaskName $task).State -eq "Running") { Start-Sleep 5 }
  Unregister-ScheduledTask -TaskName $task -Confirm:$false
  Get-Content $log -ErrorAction SilentlyContinue | Select-Object -Last 5
} finally { Remove-Item $lock -ErrorAction SilentlyContinue }
