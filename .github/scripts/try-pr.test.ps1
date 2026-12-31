# try-pr.ps1 against a fake GitHub, installer and running Thalvi, with settings folders of its own.
$ErrorActionPreference = 'Stop'
$root = Join-Path ([IO.Path]::GetTempPath()) ('try-pr-test-' + [guid]::NewGuid())
$env:LOCALAPPDATA = Join-Path $root 'local'
$app = Join-Path $env:LOCALAPPDATA 'Programs\Thalvi\thalvi-desktop.exe'
$setup = Join-Path $root 'setup'
$sha = 'a' * 40
$state = @{}

# try-pr.ps1 finds these before the commands of the same name.
function Get-ItemPropertyValue { }
function Get-Process { if ($state.Running) { [pscustomobject]@{ Path = $app } } }
function Wait-Process { }
function Start-Process($FilePath, $ArgumentList, [switch]$PassThru, [switch]$Wait) {
    if ($ArgumentList -eq 'quit') {
        $state.Running = $false
    } elseif ($PassThru) {
        $state.Installed = $true
    } else {
        $state.Running = $true
    }
    if ($PassThru) {
        [pscustomobject]@{ ExitCode = 0 } | Add-Member ScriptMethod WaitForExit { $true } -PassThru
    }
}
function Invoke-RestMethod($Uri) {
    if ($Uri -like '*/pulls/12') { return [pscustomobject]@{ state = 'open'; head = @{ sha = $sha } } }
    if ($Uri -like '*/latest.json') {
        $url = 'https://github.com/NotPellew/Thalvi/releases/download/desktop-v1.2.3/Thalvi_1.2.3_x64-setup.exe'
        return [pscustomobject]@{ platforms = @{ 'windows-x86_64' = @{ url = $url } } }
    }
    $name = 'Thalvi-pr12-aaaaaaa-setup.exe'
    $digest = 'sha256:' + (Get-FileHash $setup).Hash.ToLower()
    [pscustomobject]@{ assets = @([pscustomobject]@{ name = $name; label = "$name at $sha"; digest = $digest }) }
}
function Invoke-WebRequest($Uri, [switch]$UseBasicParsing, $OutFile) { Copy-Item $setup $OutFile }

function Assert($Holds, [string]$Message) { if (!$Holds) { throw "FAIL $Message" } }
function Get-SettingPath([string]$Name) { Join-Path $env:APPDATA "thalvi\$Name" }
function Read-Setting([string]$Name) { [IO.File]::ReadAllText((Get-SettingPath $Name)) }
function Write-Setting([string]$Name, [string]$Text) { [IO.File]::WriteAllText((Get-SettingPath $Name), $Text) }

# Returns the exit code and what the script printed as an error.
function Invoke-TryPr([string]$Choice) {
    $errors = New-Object IO.StringWriter
    $stderr = [Console]::Error
    [Console]::SetError($errors)
    $global:LASTEXITCODE = 0
    try { & (Join-Path $PSScriptRoot 'try-pr.ps1') $Choice | Out-Null } finally { [Console]::SetError($stderr) }
    [pscustomobject]@{ Code = $LASTEXITCODE; Errors = $errors.ToString() }
}

# Tries PR 12 in a new settings folder with desktop.json holding $Config and the normal app running.
function Start-Trial([string]$Config) {
    $env:APPDATA = Join-Path $root ([guid]::NewGuid())
    New-Item -ItemType Directory (Join-Path $env:APPDATA 'thalvi') | Out-Null
    Write-Setting 'desktop.json' $Config
    Write-Setting 'words.json' '{"records":["kept"]}'
    $state.Running = $true
    $state.Installed = $false
    Invoke-TryPr '12'
}

try {
    New-Item -ItemType Directory (Split-Path $app) | Out-Null
    Set-Content $app 'app'
    Set-Content $setup 'installer'

    # A config without a sync folder is used as it is.
    foreach ($config in @(
            '{ "recordings": {"audio": false, "audio": true} }',
            '{ "recordings": {"audio": false, "audio": true}, "stt": {"words_folder": null} }')) {
        $trial = Start-Trial $config
        Assert ($trial.Code -eq 0 -and $state.Installed) "the trial of $config did not start: $($trial.Errors)"
        Assert ((Read-Setting 'desktop.json') -ceq $config) "the trial changed $config"
    }

    # Only the sync folder is removed, and --back brings both files back.
    $config = '{"look":"neon","stt":{"words_folder":"C:\\Sync","entries":[{"id":"a","tags":[]},{"id":"b","tags":[]}]},"none":null}'
    $trial = Start-Trial $config
    Assert ($trial.Code -eq 0 -and $state.Installed) "the trial did not start: $($trial.Errors)"
    $written = (Read-Setting 'desktop.json') -replace '\s', ''
    Assert ($written -ceq $config.Replace('"words_folder":"C:\\Sync",', '')) "the trial has the config $written"
    Write-Setting 'words.json' 'changed in the trial'
    $back = Invoke-TryPr '--back'
    Assert ($back.Code -eq 0) "--back failed: $($back.Errors)"
    Assert ((Read-Setting 'desktop.json') -ceq $config) '--back did not restore desktop.json'
    Assert ((Read-Setting 'words.json') -ceq '{"records":["kept"]}') '--back did not restore words.json'

    # A sync folder that can't be removed safely stops the trial before the normal app.
    $refused = @(
        @('{"recordings":{"audio":false,"audio":true},"stt":{"words_folder":"C:\\Sync"}}', 'the field "audio" twice'),
        @('{"recordings":{"audio":false,"\u0061udio":true},"stt":{"words_folder":"C:\\Sync"}}', 'the field "audio" twice'),
        @('{"stt":{"words_folder":"C:\\Sync"},"stt":{"words_folder":null}}', 'the field "stt" twice'),
        @('{"stt":{"words_folder":"C:\\Sync","words_folder":null}}', 'the field "words_folder" twice'),
        @('{"stt":{"words_folder":"C:\\Sync","entries":[{"id":"a"},{"id":"b","id":"c"}]}}', 'the field "id" twice'),
        @('{"apps":{"T3 Code":{},"T3 Code":[]},"\u0073tt":{"words_folder":"C:\\Sync"}}', 'the field "T3 Code" twice'),
        @('{"stt":{"words_folder":"C:\\Sync"}', "Word sync can't be turned off"),
        @('{"stt" {"words_folder":"C:\\Sync"}}', 'unclear whether word sync is on'))
    foreach ($case in $refused) {
        $trial = Start-Trial $case[0]
        Assert ($trial.Code -eq 1 -and $trial.Errors.Contains($case[1])) "$($case[0]) ended with $($trial.Code): $($trial.Errors)"
        Assert ($state.Running -and !$state.Installed) "$($case[0]) stopped or replaced the normal app"
        Assert ((Read-Setting 'desktop.json') -ceq $case[0]) "$($case[0]) was changed"
        Assert (!(Test-Path (Get-SettingPath 'try-pr.backup'))) "$($case[0]) left a backup"
    }
    'try-pr.ps1 tests passed'
} finally {
    Remove-Item -LiteralPath $root -Recurse -Force
}
