<#
.SYNOPSIS
Force-kill regression for the out-of-process audio host, against real hardware.

.DESCRIPTION
Each cycle starts asio-test-host (standing in for a game), waits for the stream
to run, kills its process tree the way the launcher's Stop does, then checks
that the orphaned MarqueeAsioHost stopped and released the hardware, and that a
fresh session can open the same device straight afterwards.

Runs against an isolated %APPDATA% fixture under target\asio-validation: it does
not register anything or touch your saved settings. Close games and anything
else using the interface first. Build beforehand:

    cargo build --profile driver -p marquee-asio -p asio-test-host

.PARAMETER Driver
Hardware ASIO driver name. Defaults to the one saved in Marquee ASIO's settings.

.PARAMETER Loopback
Also run the OBS mirror, using the mirror endpoint from your saved settings.
#>
param(
    [string]$BuildDirectory = 'target\driver',
    [string]$Driver = '',
    [int]$Cycles = 3,
    [switch]$Loopback
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$settingsPath = Join-Path $env:APPDATA 'MarqueeASIO\asio-settings.json'
$saved = if (Test-Path -LiteralPath $settingsPath) { Get-Content -Raw -LiteralPath $settingsPath | ConvertFrom-Json } else { $null }
if (!$Driver) {
    if (!$saved -or !$saved.output_asio_driver) { throw "No -Driver given and none saved in $settingsPath." }
    $Driver = $saved.output_asio_driver
}
Write-Host "Hardware driver: $Driver"
$build = [IO.Path]::GetFullPath((Join-Path $root $BuildDirectory))
$fixture = Join-Path $root ('target\asio-validation\' + [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss-fff'))
$data = Join-Path $fixture 'MarqueeASIO'
New-Item -ItemType Directory -Force -Path (Join-Path $data 'driver') | Out-Null
Copy-Item -LiteralPath (Join-Path $build 'MarqueeAsioHost.exe') -Destination (Join-Path $data 'driver\MarqueeAsioHost64.exe')
Copy-Item -LiteralPath (Join-Path $build 'MarqueeAsioHost.exe') -Destination (Join-Path $data 'driver\MarqueeAsioHost32.exe')
$config = @{output_asio_driver=$Driver; buffer_frames=256; output_volume=100; loopback_volume=100; mirror_enabled=$false; log_level='debug'; game_name='Reconnect regression'}
if ($Loopback) {
    if (!$saved -or !$saved.mirror_device_id) { throw 'Configure a loopback endpoint before requesting the loopback test.' }
    $config.mirror_enabled = $true
    $config.mirror_device_id = $saved.mirror_device_id
}
$config | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $data 'asio.json')
$priorAppData = $env:APPDATA
# The test host prints UTF-8; decode it as such, not with the OEM code page.
$priorEncoding = [Console]::OutputEncoding
try {
    [Console]::OutputEncoding = [Text.Encoding]::UTF8
    $env:APPDATA = $fixture
    for ($cycle=1; $cycle -le $Cycles; $cycle++) {
        $stdout = Join-Path $fixture "killed-$cycle.out"
        $stderr = Join-Path $fixture "killed-$cycle.err"
        $launchTime = [DateTime]::UtcNow
        $child = Start-Process -FilePath (Join-Path $build 'asio-test-host.exe') -ArgumentList @(('"' + (Join-Path $build 'marquee_asio.dll') + '"'), '60') -WindowStyle Hidden -PassThru -RedirectStandardOutput $stdout -RedirectStandardError $stderr
        # Wait for successful initialization before deliberately killing the game.
        $deadline = [DateTime]::UtcNow.AddSeconds(15)
        do {
            Start-Sleep -Milliseconds 50
            $started = (Test-Path (Join-Path $data 'asio-driver.log')) -and ((Get-Item (Join-Path $data 'asio-driver.log')).LastWriteTimeUtc -ge $launchTime) -and ((Get-Content -Raw (Join-Path $data 'asio-driver.log')) -match 'start: ASIO route')
            if ($child.HasExited) { throw "Test client exited early: $(Get-Content -Raw $stderr)" }
        } while (!$started -and [DateTime]::UtcNow -lt $deadline)
        if (!$started) { throw 'Timed out waiting for the audio stream.' }
        Start-Sleep -Seconds 2
        & taskkill /PID $child.Id /T /F | Out-Null
        $child.WaitForExit()
        $cleanupDeadline=[DateTime]::UtcNow.AddSeconds(10)
        $cleanup = ''
        do {
            Start-Sleep -Milliseconds 100
            # Only this cycle's host: the previous cycle's reopen session also
            # ends with a clean "stop=0, dispose=0" and would pass the check.
            $owner = Get-ChildItem -LiteralPath $data -Filter 'asio-host-*.log' |
                Where-Object { $_.CreationTimeUtc -ge $launchTime } |
                Sort-Object LastWriteTime | Select-Object -Last 1
            if ($owner) { $cleanup = Get-Content -Raw -LiteralPath $owner.FullName }
        } while ($cleanup -notmatch 'disconnect cleanup: stop=0, dispose=0' -and [DateTime]::UtcNow -lt $cleanupDeadline)
        if ($cleanup -notmatch 'disconnect cleanup: stop=0, dispose=0') { throw "Hardware owner did not clean up after taskkill: $cleanup" }
        # Windows PowerShell 5.1 turns each native stderr line into an error
        # record, which 'Stop' makes fatal; the test host logs to stderr.
        $ErrorActionPreference = 'Continue'
        & (Join-Path $build 'asio-test-host.exe') (Join-Path $build 'marquee_asio.dll') 3 --restart 2>&1 |
            ForEach-Object { "$_" } | Tee-Object -FilePath (Join-Path $fixture "reopened-$cycle.log")
        $reopenExit = $LASTEXITCODE
        $ErrorActionPreference = 'Stop'
        if ($reopenExit -ne 0) { throw "Reopen failed in cycle $cycle" }
        Write-Host "PASS cycle $cycle : forced process-tree kill, hardware cleanup, reopen, normal teardown"
    }
} finally {
    $env:APPDATA = $priorAppData
    [Console]::OutputEncoding = $priorEncoding
}
Write-Host "Validation logs: $fixture"
