# Incremental indexing benchmark for OpenXref (records numbers, no thresholds).
#
#   pwsh -File tools/bench-incremental.ps1 [-Files 1000] [-Modified 100]
#
# Reports wall time plus per-stage timings (XREF_TIMING=1) for:
#   first build, a build with `Modified` changed files, and a build with
#   every file changed. Deleted/added/renamed counts are reported separately.

param(
  [int]$Files = 1000,
  [int]$Modified = 100,
  [string]$Work = "$env:TEMP\openxref-bench-inc"
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $repo 'target\release\xref.exe'
if (-not (Test-Path $exe)) { throw "missing $exe (cargo build --release -p xref-cli)" }

Remove-Item -Recurse -Force $Work -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force (Join-Path $Work 'src') | Out-Null
for ($i = 0; $i -lt $Files; $i++) {
  [IO.File]::WriteAllText((Join-Path $Work "src\f$i.c"), "int fn_$i(void) { int v = $i; return v; }`n")
}

function Show-Sizes {
  $xrefPath = Join-Path $Work '.xref'
  $current = (Get-Content (Join-Path $xrefPath 'CURRENT')).Trim()
  $genDir = Join-Path $xrefPath "generations\$current"
  $genBytes = (Get-ChildItem $genDir -Recurse -File | Measure-Object Length -Sum).Sum
  $factsDir = Join-Path $xrefPath 'facts'
  $factsBytes = if (Test-Path $factsDir) { (Get-ChildItem $factsDir -Recurse -File | Measure-Object Length -Sum).Sum } else { 0 }
  $docidFile = Join-Path $xrefPath 'docids.sqlite'
  $docidBytes = if (Test-Path $docidFile) { (Get-Item $docidFile).Length } else { 0 }
  $total = (Get-ChildItem $xrefPath -Recurse -File | Measure-Object Length -Sum).Sum
  # Referenced packs: every generation mentioned by the manifest that still has a pack.
  $manifest = Get-Content (Join-Path $genDir 'manifest.json') -Raw
  $packGens = [regex]::Matches($manifest, '"generation":\s*"([^"]+)"') |
    ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique
  $packBytes = 0
  $packCount = 0
  foreach ($g in $packGens) {
    $f = Join-Path $xrefPath "generations\$g\content.bin"
    if (Test-Path $f) { $packBytes += (Get-Item $f).Length; $packCount++ }
  }
  Write-Host ("  sizes: current_generation={0:N0}B referenced_packs={1:N0}B ({2} packs) facts={3:N0}B docids={4:N0}B total={5:N0}B" -f $genBytes, $packBytes, $packCount, $factsBytes, $docidBytes, $total)
}

function Run-Index([string]$label) {
  $env:XREF_TIMING = '1'
  $sw = [System.Diagnostics.Stopwatch]::StartNew()
  $out = & $exe index $Work -o (Join-Path $Work '.xref') 2>&1
  $sw.Stop()
  Remove-Item Env:XREF_TIMING
  Write-Host ""
  Write-Host ("== {0} ==" -f $label)
  Write-Host ("wall: {0:N2}s" -f $sw.Elapsed.TotalSeconds)
  $out | Select-String 'timing|facts:|files:|symbols:|refs:|trigram:|elapsed:' |
    ForEach-Object { '  ' + $_.Line.Trim() }
  Show-Sizes
}

Write-Host ("corpus: total_files={0} modified=0 deleted=0 added={0} renamed=0" -f $Files)
Run-Index 'first build'

for ($i = 0; $i -lt $Modified; $i++) {
  [IO.File]::WriteAllText((Join-Path $Work "src\f$i.c"), "int fn_$i(void) { int v = $i + 1; return v; }`n")
}
Write-Host ""
Write-Host ("corpus: total_files={0} modified={1} deleted=0 added=0 renamed=0" -f $Files, $Modified)
Run-Index "incremental: $Modified of $Files modified"

# Delete 10, add 10, rename 10: reported separately from "modified".
for ($i = 0; $i -lt 10; $i++) { Remove-Item (Join-Path $Work "src\f$i.c") }
for ($i = 0; $i -lt 10; $i++) { [IO.File]::WriteAllText((Join-Path $Work "src\new_$i.c"), "int new_$i(void) { return 0; }`n") }
for ($i = 10; $i -lt 20; $i++) { Rename-Item (Join-Path $Work "src\f$i.c") "renamed_$i.c" }
Write-Host ""
Write-Host ("corpus: total_files={0} modified=0 deleted=10 added=10 renamed=10" -f ($Files + 10))
Run-Index 'incremental: delete/add/rename'

for ($i = 0; $i -lt $Files; $i++) {
  $p = Join-Path $Work "src\f$i.c"
  if (Test-Path $p) { [IO.File]::WriteAllText($p, "int fn_$i(void) { int v = $i + 2; return v; }`n") }
}
Write-Host ""
Write-Host ("corpus: total_files={0} modified={1} (all remaining) deleted=0 added=0 renamed=0" -f ($Files + 10), ($Files - 20))
Run-Index 'incremental: all remaining files modified'
