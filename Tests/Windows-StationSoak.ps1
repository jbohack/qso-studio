#Requires -Version 5.1
<#
.SYNOPSIS
Runs a bounded, idle Windows station soak against an existing QSO Studio build.
.EXAMPLE
.\Tests\Windows-StationSoak.ps1 -Executable .\target\release\qso-studio.exe -DurationSeconds 300 -IntervalSeconds 5
.DESCRIPTION
Emits one Sample object per poll and a final Summary object. Process counts and
memory are point-in-time measurements. API timings include receiving the response
body. The idle simulation exercises station ticks and loopback HTTP. It does not
exercise RF, decoding, QSO sequencing or graceful application shutdown.
#>
[CmdletBinding()]
param(
    [string] $Executable = (Join-Path $PSScriptRoot '..\target\release\qso-studio.exe'),
    [ValidateRange(1, 86400)]
    [int] $DurationSeconds = 300,
    [ValidateRange(1, 3600)]
    [int] $IntervalSeconds = 5
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Net.Http

function Read-StationApi([string] $Endpoint) {
    $elapsed = [Diagnostics.Stopwatch]::StartNew()
    $response = $client.GetAsync("$baseUrl/api/$Endpoint").GetAwaiter().GetResult()
    try {
        $null = $response.EnsureSuccessStatusCode()
        if ($response.Content.Headers.ContentType.MediaType -ne 'application/json') {
            throw "/api/$Endpoint returned an unexpected content type."
        }
        $body = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
        $elapsed.Stop()
        [pscustomobject]@{
            Data = ConvertFrom-Json -InputObject $body
            Milliseconds = [Math]::Round($elapsed.Elapsed.TotalMilliseconds, 2)
        }
    } finally {
        $response.Dispose()
    }
}

function Confirm-RepresentativeApi {
    $events = (Read-StationApi 'events').Data.events
    if ($events.text -notcontains 'DRY RUN: simulated radio, silent audio') {
        throw 'The station Activity endpoint did not confirm simulation.'
    }
    $decodes = (Read-StationApi 'decodes').Data
    if ($null -eq $decodes.PSObject.Properties['rows'] -or @($decodes.rows).Count -ne 0) {
        throw 'The silent station was expected to have no decode rows.'
    }
}

$exeItem = Get-Item -LiteralPath $Executable
if ($exeItem.PSIsContainer -or $exeItem.Extension -ine '.exe') {
    throw "Expected a QSO Studio Windows executable at $Executable."
}
$tempRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
$dataPath = Join-Path $tempRoot ('qso-studio-soak-' + [guid]::NewGuid().ToString('N'))
$child = $null
$client = $null
$dataCreated = $false
try {
    $null = New-Item -ItemType Directory -Path $dataPath
    $dataCreated = $true
    [IO.File]::WriteAllText((Join-Path $dataPath 'settings.json'),
        '{"webEnabled":false,"lotwUpload":false,"connectAtLaunch":false,"writeWsjtxLog":false}')

    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = $exeItem.FullName
    $start.WorkingDirectory = $dataPath
    $start.Arguments = '--headless --port 0'
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    foreach ($name in @($start.EnvironmentVariables.Keys)) {
        if ($name -match '^(QSO_STUDIO|QSOSTUDIO)_') {
            $start.EnvironmentVariables.Remove($name)
        }
    }
    $start.EnvironmentVariables['QSOSTUDIO_SIMULATE'] = '1'
    $start.EnvironmentVariables['QSO_STUDIO_DATA'] = $dataPath
    $start.EnvironmentVariables['QSOSTUDIO_SIM_LOG'] = Join-Path $dataPath 'dry.adi'
    $start.EnvironmentVariables['QSOSTUDIO_OWN_DECODER'] = '1'
    $child = [Diagnostics.Process]::Start($start)

    $handler = [Net.Http.HttpClientHandler]::new()
    $handler.UseProxy = $false
    $handler.AllowAutoRedirect = $false
    $client = [Net.Http.HttpClient]::new($handler)
    $client.Timeout = [TimeSpan]::FromSeconds(3)

    # Port 0 reserves a free port in the child. Match its listening socket by PID
    # and the wildcard remote endpoint instead of relying on localized state text.
    $startup = [Diagnostics.Stopwatch]::StartNew()
    $bind = $null
    while ($null -eq $bind -and $startup.Elapsed.TotalSeconds -lt 15) {
        if ($child.HasExited) {
            throw "Station exited during startup with code $($child.ExitCode)."
        }
        $listeners = @(
            foreach ($line in (& "$env:SystemRoot\System32\netstat.exe" -ano -p tcp)) {
                if ($line -match "^\s*TCP\s+(\S+)\s+0\.0\.0\.0:0\s+\S+\s+$($child.Id)\s*$") {
                    $Matches[1]
                }
            }
        )
        if ($LASTEXITCODE -ne 0) {
            throw "netstat failed with code $LASTEXITCODE."
        }
        if ($listeners.Count -gt 0) {
            if ($listeners.Count -ne 1 -or $listeners[0] -notmatch '^127\.0\.0\.1:[1-9][0-9]*$') {
                throw 'Expected exactly one IPv4 listener on 127.0.0.1 for the station process.'
            }
            $bind = $listeners[0]
        } else {
            Start-Sleep -Milliseconds 200
        }
    }
    if ($null -eq $bind) {
        throw 'Timed out waiting for the station to bind a loopback listener.'
    }

    $baseUrl = "http://$bind"
    Confirm-RepresentativeApi
    $soak = [Diagnostics.Stopwatch]::StartNew()
    $latencies = [Collections.Generic.List[double]]::new()
    $first = $null
    $last = $null
    do {
        if ($child.HasExited) {
            throw "Station exited during the soak with code $($child.ExitCode)."
        }

        $probe = Read-StationApi 'state'
        $state = $probe.Data
        if ($state.local -ne $true -or $state.running -ne $false -or
            $state.transmitting -ne $false -or $state.tuning -ne $false -or
            $state.followingWSJTX -ne $false -or $state.audio.ok -ne $false -or
            $state.audio.title -ne 'Audio disabled for dry run' -or
            $state.counts.total -ne 0) {
            throw 'Expected an idle, silent, local simulated station with an empty log.'
        }
        $child.Refresh()
        $last = [pscustomobject]@{
            Kind = 'Sample'
            Seconds = [Math]::Round($soak.Elapsed.TotalSeconds, 2)
            ApiMilliseconds = $probe.Milliseconds
            PrivateBytes = $child.PrivateMemorySize64
            WorkingSetBytes = $child.WorkingSet64
            Threads = $child.Threads.Count
            Handles = $child.HandleCount
            Slot = $state.slot
        }
        if ($null -eq $first) { $first = $last }
        $latencies.Add($last.ApiMilliseconds)
        $last

        $remaining = $DurationSeconds * 1000 - $soak.ElapsedMilliseconds
        if ($remaining -le 0) { break }
        Start-Sleep -Milliseconds ([Math]::Min($IntervalSeconds * 1000, $remaining))
    } while ($true)
    Confirm-RepresentativeApi

    $ordered = @($latencies | Sort-Object)
    [pscustomobject]@{
        Kind = 'Summary'
        PID = $child.Id
        Listener = $bind
        AppVersion = $state.appVersion
        Samples = $latencies.Count
        Seconds = $last.Seconds
        ApiP95Milliseconds = $ordered[[int][Math]::Ceiling(0.95 * $ordered.Count) - 1]
        ApiMaxMilliseconds = $ordered[-1]
        PrivateBytesChange = $last.PrivateBytes - $first.PrivateBytes
        WorkingSetBytesChange = $last.WorkingSetBytes - $first.WorkingSetBytes
        ThreadChange = $last.Threads - $first.Threads
        HandleChange = $last.Handles - $first.Handles
        SlotsElapsed = $last.Slot - $first.Slot
    }
} finally {
    try {
        if ($null -ne $client) { $client.Dispose() }
        if ($null -ne $child -and -not $child.HasExited) {
            $child.Kill()
            if (-not $child.WaitForExit(5000)) {
                throw "Timed out stopping simulated station PID $($child.Id)."
            }
        }
    } finally {
        if ($null -ne $child) { $child.Dispose() }
        if ($dataCreated) {
            $target = Get-Item -LiteralPath $dataPath
            if ($target.Parent.FullName.TrimEnd('\') -ne $tempRoot.TrimEnd('\') -or
                $target.Name -notmatch '^qso-studio-soak-[a-f0-9]{32}$' -or
                ($target.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                throw "Unexpected temporary directory path: $dataPath"
            }
            Remove-Item -LiteralPath $target.FullName -Recurse -Force
        }
    }
}
