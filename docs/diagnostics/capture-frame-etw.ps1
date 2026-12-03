<#
.SYNOPSIS
Record a bounded, circular WPR trace and save QPC alignment markers.
Run in an elevated PowerShell on the capture machine.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$OutputDirectory,
    [ValidateRange(5, 90)]
    [int]$Seconds = 60,
    [ValidateRange(0, 2147483647)]
    [int]$TargetPid = 0,
    [switch]$Scheduling
)

$ErrorActionPreference = 'Stop'
if (-not [Diagnostics.Stopwatch]::IsHighResolution) {
    throw 'The high-resolution Windows performance counter is required.'
}
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Open PowerShell as Administrator to start the kernel trace.'
}
$profileSource = Join-Path $PSScriptRoot 'frame-timeline.wprp.txt'
$profileName = if ($Scheduling) { 'ArctoryScheduling.Light' } else { 'ArctoryFrame.Light' }
$captureId = [guid]::NewGuid().ToString('N')
$instance = "Arctory-$captureId"
$startedUtc = [DateTime]::UtcNow.ToString('yyyyMMddTHHmmssZ')
$root = New-Item -Path (Join-Path $OutputDirectory "$startedUtc-$captureId") -ItemType Directory
$etl = Join-Path $root.FullName 'frame.etl'
$profilePath = Join-Path $root.FullName 'frame-timeline.wprp'
[IO.File]::Copy($profileSource, $profilePath)

$target = $null
if ($TargetPid -ne 0) {
    $process = Get-Process -Id $TargetPid
    $target = @{
        pid = $TargetPid
        start_filetime_100ns = $process.StartTime.ToUniversalTime().ToFileTimeUtc().ToString()
        name = $process.ProcessName
    }
}

function New-AlignmentMarker([string]$Name) {
    $path = Join-Path $root.FullName "$Name-$captureId.marker"
    $before = [Diagnostics.Stopwatch]::GetTimestamp()
    $marker = [IO.File]::Open($path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
    $after = [Diagnostics.Stopwatch]::GetTimestamp()
    $marker.Dispose()
    return @{
        basename = [IO.Path]::GetFileName($path)
        qpc_before = $before.ToString()
        qpc_after = $after.ToString()
    }
}

$metadata = [ordered]@{
    capture_id = $captureId
    computer = $env:COMPUTERNAME
    capture_shell_pid = $PID
    wpr_instance = $instance
    profile = $profileName
    profile_sha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $profilePath).Hash
    target = $target
    qpc_frequency_hz = [Diagnostics.Stopwatch]::Frequency
    requested_seconds = $Seconds
    etl = $etl
}

wpr.exe -start "$profilePath!$profileName" -instancename $instance
if ($LASTEXITCODE -ne 0) { throw "WPR start failed ($LASTEXITCODE)." }
try {
    Write-Host "Recording for $Seconds seconds. ETL destination $etl"
    $metadata['start_marker'] = New-AlignmentMarker 'begin'
    Start-Sleep -Seconds $Seconds
    $metadata['end_marker'] = New-AlignmentMarker 'end'
}
finally {
    wpr.exe -stop $etl 'Arctory frame timeline' -skipPdbGen -instancename $instance
    $metadata['wpr_stop_exit_code'] = $LASTEXITCODE
    $metadata | ConvertTo-Json -Depth 5 | Set-Content -Encoding utf8 -LiteralPath (Join-Path $root.FullName 'capture.json')
    if ($metadata['wpr_stop_exit_code'] -ne 0) {
        throw "WPR stop failed. Inspect capture.json and the active instance $instance."
    }
}
