# Switch the current Windows user between a published test build and their normal channel.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function Show-Usage {
    'Usage: try-pr.ps1 N | --back | --help'
    'Silently install and start PR N with word sync off, or reinstall the current channel and restore its settings.'
}

if ($args.Count -eq 1 -and $args[0] -eq '--help') {
    Show-Usage
    return
}

$choice = if ($args.Count -eq 1) { [string]$args[0] } else { '' }
if ($choice -ne '--back' -and $choice -cnotmatch '^[1-9][0-9]*$') {
    Show-Usage
    exit 2
}

$repo = 'NotPellew/Thalvi'
$api = "https://api.github.com/repos/$repo"
$releases = "https://github.com/$repo/releases"
$tag = 'desktop-test-builds'
$settings = Join-Path $env:APPDATA 'thalvi'
$config = Join-Path $settings 'desktop.json'
$words = Join-Path $settings 'words.json'
$backup = Join-Path $settings 'try-pr.backup'
$registry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Thalvi'

function Get-Thalvi {
    $location = Get-ItemPropertyValue -Path $registry -Name InstallLocation -ErrorAction SilentlyContinue
    if ($location) {
        return Join-Path $location.Trim('"') 'thalvi-desktop.exe'
    }
    Join-Path $env:LOCALAPPDATA 'Programs\Thalvi\thalvi-desktop.exe'
}

function Stop-Thalvi {
    $exe = Get-Thalvi
    $running = @(Get-Process -Name thalvi-desktop -ErrorAction SilentlyContinue |
        Where-Object Path -EQ $exe)
    if ($running.Count) {
        $quit = Start-Process $exe -ArgumentList 'quit' -PassThru
        if (!$quit.WaitForExit(10000) -or $quit.ExitCode -ne 0) {
            throw 'Thalvi did not accept the quit request.'
        }
        $running | Wait-Process -Timeout 15 -ErrorAction Stop
    }
}

function Get-PrHead([string]$Pr) {
    $pull = Invoke-RestMethod "$api/pulls/$Pr"
    if ($pull.state -eq 'open' -and $pull.head.sha -cmatch '^[0-9a-f]{40}$') {
        return $pull.head.sha
    }
}

function Get-TestBuild([string]$Pr, [string]$Head) {
    $missing = "PR #$Pr has no test build. Add the try label."
    if (!$Head) { throw $missing }
    try {
        $release = Invoke-RestMethod "$api/releases/tags/$tag"
    } catch {
        if ($_.Exception.Response -and [int]$_.Exception.Response.StatusCode -eq 404) {
            throw $missing
        }
        throw
    }
    $asset = "Thalvi-pr$Pr-$($Head.Substring(0, 7))-setup.exe"
    $build = $release.assets | Where-Object { $_.name -ceq $asset -and $_.label -ceq "$asset at $Head" }
    if ($build) {
        if ($build.digest -cnotmatch '^sha256:[0-9a-f]{64}$') {
            throw 'GitHub did not provide the test build checksum.'
        }
        return $build
    }
    if ($release.assets.name -cmatch "^Thalvi-pr$Pr-[0-9a-f]{7}-setup[.]exe$") {
        throw "PR #$Pr's test build is for an older commit. Wait for CI or re-add the try label."
    }
    throw $missing
}

function Save-Settings {
    if (Test-Path -LiteralPath $backup) { return }
    $stage = Join-Path $settings ('try-pr.backup.' + [guid]::NewGuid())
    New-Item -ItemType Directory -Path $stage | Out-Null
    try {
        if (Test-Path -LiteralPath $config) {
            Copy-Item -LiteralPath $config -Destination (Join-Path $stage 'desktop.json')
        }
        if (Test-Path -LiteralPath $words) {
            Copy-Item -LiteralPath $words -Destination (Join-Path $stage 'words.json')
        }
        Move-Item -LiteralPath $stage -Destination $backup
    } finally {
        if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
    }
}

function Restore-Setting([string]$Path) {
    $saved = Join-Path $backup (Split-Path $Path -Leaf)
    if (Test-Path -LiteralPath $saved) {
        Copy-Item -LiteralPath $saved -Destination $Path -Force
    } elseif (Test-Path -LiteralPath $Path) {
        Remove-Item -LiteralPath $Path
    }
}

# The config with word sync turned off, or nothing when it is off already and the file can stay as it is.
function Get-UnsyncedConfig {
    if (!(Test-Path -LiteralPath $config)) { return }
    $bytes = [IO.File]::ReadAllBytes($config)
    # ConvertFrom-Json drops the first of two equal fields; this reader keeps both.
    Add-Type -AssemblyName System.Runtime.Serialization
    $fields = New-Object Xml.XmlDocument
    try {
        $fields.Load([Runtime.Serialization.Json.JsonReaderWriterFactory]::CreateJsonReader(
                $bytes, [Xml.XmlDictionaryReaderQuotas]::Max))
    } catch {
        throw "desktop.json can't be read, so it is unclear whether word sync is on. Fix the file, then try again."
    }
    # A name that XML does not allow is in the attribute "item" instead.
    $folder = '/root/*[name()="stt" or @item="stt"]/*[name()="words_folder" or @item="words_folder"][@type!="null"]'
    if (!$fields.SelectNodes($folder).Count) { return }
    foreach ($object in $fields.SelectNodes('//*[@type="object"]')) {
        $seen = New-Object 'Collections.Generic.HashSet[string]'
        foreach ($field in $object.ChildNodes) {
            $name = if ($field.HasAttribute('item')) { $field.GetAttribute('item') } else { $field.Name }
            if (!$seen.Add($name)) {
                throw "desktop.json has the field `"$name`" twice, so word sync can't be turned off safely for the trial. Remove one of the two, then try again."
            }
        }
    }
    try {
        $form = [Text.Encoding]::UTF8.GetString($bytes) | ConvertFrom-Json
    } catch {
        throw "Word sync can't be turned off for the trial, because desktop.json can't be rewritten: $($_.Exception.Message)"
    }
    $form.stt.PSObject.Properties.Remove('words_folder')
    ConvertTo-Json $form -Depth 100
}

function Get-NormalBuild {
    $saved = Join-Path $backup 'desktop.json'
    $channel = if (Test-Path -LiteralPath $saved) {
        (Get-Content -LiteralPath $saved -Raw | ConvertFrom-Json).update_channel
    }
    $base = if ($channel -eq 'development') { "$releases/download/desktop-dev" } else { "$releases/latest/download" }
    $feed = Invoke-RestMethod "$base/latest.json"
    $url = $feed.platforms.'windows-x86_64'.url
    $prefix = [regex]::Escape("$releases/download/")
    $version = '[0-9]+[.][0-9]+[.][0-9]+(?:-dev[.][0-9]+)?'
    if ($url -cnotmatch "^${prefix}desktop-v($version)/Thalvi_\1_x64-setup[.]exe$") {
        throw 'The update feed does not name a Thalvi Windows installer.'
    }
    $url
}

$lock = $null
$installer = $null
try {
    New-Item -ItemType Directory -Path $settings -Force | Out-Null
    $lock = [IO.File]::Open((Join-Path $settings '.try-pr.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
    if ($choice -eq '--back') {
        if (!(Test-Path -LiteralPath $backup)) { throw 'There is no try-pr settings backup to restore.' }
        $url = Get-NormalBuild
    } else {
        try {
            $head = Get-PrHead $choice
        } catch {
            if (!$_.Exception.Response -or [int]$_.Exception.Response.StatusCode -ne 404) { throw }
            $head = $null
        }
        $build = Get-TestBuild $choice $head
        $url = "$releases/download/$tag/$($build.name)"
    }

    $installer = Join-Path ([IO.Path]::GetTempPath()) ('Thalvi-try-' + [guid]::NewGuid() + '-setup.exe')
    Invoke-WebRequest $url -UseBasicParsing -OutFile $installer
    if ($choice -ne '--back') {
        if ((Get-PrHead $choice) -cne $head) {
            throw "PR #$choice's test build is for an older commit. Wait for CI or re-add the try label."
        }
        if ((Get-FileHash $installer -Algorithm SHA256).Hash -ne $build.digest.Substring(7)) {
            throw 'The test build did not match its checksum. Try the download again.'
        }
    }
    if ($choice -ne '--back') { $unsynced = Get-UnsyncedConfig }
    Stop-Thalvi
    if ($choice -ne '--back') {
        Save-Settings
        # Thalvi refuses the byte order mark that Set-Content writes.
        if ($unsynced) { [IO.File]::WriteAllText($config, $unsynced) }
    }

    $install = Start-Process $installer -ArgumentList '/S', '/NS', '/UPDATE' -PassThru -Wait
    if ($install.ExitCode -ne 0) {
        throw "The Thalvi installer exited with code $($install.ExitCode). Run try-pr.ps1 --back to return."
    }
    $exe = Get-Thalvi
    if (!(Test-Path -LiteralPath $exe -PathType Leaf)) { throw 'The installer did not leave a Thalvi executable.' }

    if ($choice -eq '--back') {
        Restore-Setting $config
        Restore-Setting $words
        Start-Process $exe
        Remove-Item -LiteralPath $backup -Recurse
    } else {
        Start-Process $exe
    }
    "Starting $exe"
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
} finally {
    if ($lock) { $lock.Dispose() }
    if ($installer -and (Test-Path -LiteralPath $installer)) {
        Remove-Item -LiteralPath $installer -Force
    }
}
