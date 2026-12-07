# Writes THIRD-PARTY-NOTICES.txt for one shipped app, for create-release.bat
# to put in its zip. Run from the checkout root.
#
# MIT, BSD, Apache-2.0, ISC, Zlib and the like ask that their copyright and
# licence notices go with every binary copy. This lists every package linked
# into the named app (and into the driver and audio host embedded in it), with
# its licence and the licence files it ships.
#
# The packages are the ones `cargo metadata` resolves for the Windows targets,
# followed from the roots through normal dependencies only: build dependencies
# and procedural macros run at compile time and are not in the binary. The
# workspace's own packages are left out.
#
# Usage: third-party-notices.ps1 -App "Marquee Launcher" -Roots marquee-slint,marquee-asio -Out <file>
param(
    [Parameter(Mandatory = $true)][string]$App,
    [Parameter(Mandatory = $true)][string[]]$Roots,
    [Parameter(Mandatory = $true)][string]$Out,
    [string[]]$Platforms = @('x86_64-pc-windows-msvc', 'i686-pc-windows-msvc')
)

$ErrorActionPreference = 'Stop'

# With -File, "a,b" arrives as one string.
$Roots = $Roots | ForEach-Object { $_ -split ',' } | Where-Object { $_ }
$Platforms = $Platforms | ForEach-Object { $_ -split ',' } | Where-Object { $_ }

$metaArgs = @('metadata', '--format-version', '1', '--locked')
foreach ($plat in $Platforms) {
    $metaArgs += @('--filter-platform', $plat)
}
$json = & cargo @metaArgs
if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
$meta = $json | ConvertFrom-Json

$packages = @{}
foreach ($p in $meta.packages) { $packages[$p.id] = $p }
$nodes = @{}
foreach ($n in $meta.resolve.nodes) { $nodes[$n.id] = $n }
$own = @{}
foreach ($id in $meta.workspace_members) { $own[$id] = $true }

# Walk normal dependencies from the roots.
$seen = @{}
$queue = New-Object System.Collections.Generic.Queue[string]
foreach ($root in $Roots) {
    $hit = $meta.packages | Where-Object { $_.name -eq $root -and $own[$_.id] }
    if (-not $hit) { throw "no workspace package named $root" }
    $queue.Enqueue($hit.id)
}
while ($queue.Count -gt 0) {
    $id = $queue.Dequeue()
    if ($seen[$id]) { continue }
    $seen[$id] = $true
    foreach ($dep in $nodes[$id].deps) {
        $normal = $dep.dep_kinds | Where-Object { $null -eq $_.kind }
        if (-not $normal) { continue }
        # A procedural macro is compiled into the compiler's process, not the app.
        $isMacro = $packages[$dep.pkg].targets | Where-Object { $_.kind -contains 'proc-macro' }
        if ($isMacro) { continue }
        $queue.Enqueue($dep.pkg)
    }
}

$rule = '=' * 78
$lines = New-Object System.Collections.Generic.List[string]
$lines.Add("$App is built on the open-source components listed below. Each is")
$lines.Add('used under its own licence, given with it; where a component offers a choice of')
$lines.Add('licences, any of them may be chosen. Source code for every component is at the')
$lines.Add('repository named with it (crates.io has each exact version).')
$lines.Add('')
$lines.Add("$App source code is under the GNU General Public License, version 3 or")
$lines.Add('later (LICENSE.txt).')
if ($seen.Keys | Where-Object { $packages[$_].name -eq 'slint' }) {
    $lines.Add('Slint offers three licences; it is used here under GPL-3.0-only, so the')
    $lines.Add('combined binary is distributed under GPL-3.0-only.')
}
$lines.Add('')

$third = $seen.Keys | Where-Object { -not $own[$_] } | ForEach-Object { $packages[$_] } |
    Sort-Object name, version
$missing = 0
foreach ($p in $third) {
    $lines.Add($rule)
    $lines.Add("$($p.name) $($p.version)")
    $licence = if ($p.license) { $p.license } else { 'see the licence file below' }
    $lines.Add("Licence: $licence")
    if ($p.repository) { $lines.Add("Source: $($p.repository)") }
    $lines.Add($rule)
    $dir = Split-Path -Parent $p.manifest_path
    $files = Get-ChildItem -LiteralPath $dir -File |
        Where-Object { $_.Name -match '^(LICEN[CS]E|COPYING|COPYRIGHT|NOTICE|UNLICENSE)' } |
        Sort-Object Name
    # Some packages (Slint's) keep them in a LICENSES folder instead.
    $sub = Join-Path $dir 'LICENSES'
    if (-not $files -and (Test-Path -LiteralPath $sub)) {
        $files = Get-ChildItem -LiteralPath $sub -File | Sort-Object Name
    }
    # Some packages specify an explicit license-file in Cargo.toml outside the standard names.
    if (-not $files -and $p.license_file) {
        $explicit = Join-Path $dir $p.license_file
        if (Test-Path -LiteralPath $explicit -PathType Leaf) {
            $files = @(Get-Item -LiteralPath $explicit)
        }
    }
    if (-not $files) {
        $missing++
        $lines.Add('')
        $lines.Add("(This package ships no licence file; its licence is $licence.)")
    }
    foreach ($f in $files) {
        $lines.Add('')
        $lines.Add("--- $($f.Name) ---")
        $lines.Add('')
        foreach ($l in [IO.File]::ReadAllLines($f.FullName)) { $lines.Add($l.TrimEnd()) }
    }
    $lines.Add('')
}

$outPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
$dirOut = Split-Path -Parent $outPath
if ($dirOut) { New-Item -ItemType Directory -Force -Path $dirOut | Out-Null }
[IO.File]::WriteAllLines($outPath, $lines, (New-Object System.Text.UTF8Encoding $false))
Write-Host "Third-party notices for $App`: $($third.Count) packages ($missing without a licence file) written to $outPath"
