# Paginated differential between two OpenXref servers.
#   pwsh -File tools/compare-pages.ps1 -UrlA http://127.0.0.1:7896 -UrlB http://127.0.0.1:7897
# Hard cap: 50 pages per query; next_offset must strictly increase; every page
# must carry the same snapshot_id (also sent explicitly after the first page);
# termination is next_offset == null. Hits AND page metadata are compared.
param(
  [string]$UrlA,
  [string]$UrlB,
  [string[]]$Queries = @('zmalloc', 'replicaof', 'diskless'),
  [int]$Limit = 100,
  [int]$MaxPages = 50
)
$ErrorActionPreference = 'Stop'
# Allow -Queries a,b,c from the command line (pwsh -File passes one string).
$Queries = $Queries | ForEach-Object { $_ -split ',' } | Where-Object { $_ }

$MetaFields = @('next_offset', 'complete', 'truncated', 'candidate_files',
  'scanned_files', 'full_scan', 'degraded')

function Collect([string]$base, [string]$q) {
  $snapshot = $null
  $hits = New-Object System.Collections.Generic.List[string]
  $meta = New-Object System.Collections.Generic.List[string]
  $offset = 0
  for ($page = 0; $page -lt $MaxPages; $page++) {
    $url = "$base/api/v1/search?q=$([uri]::EscapeDataString($q))&limit=$Limit&offset=$offset"
    if ($null -ne $snapshot) { $url += "&snapshot_id=$([uri]::EscapeDataString($snapshot))" }
    $r = Invoke-RestMethod $url
    if ($null -eq $snapshot) { $snapshot = $r.snapshot_id }
    elseif ($r.snapshot_id -ne $snapshot) { throw "snapshot changed mid-pagination: $($r.snapshot_id) != $snapshot" }
    foreach ($h in $r.hits) { $hits.Add(($h | ConvertTo-Json -Compress)) }
    $meta.Add(($MetaFields | ForEach-Object { "$_=$($r.$_)" }) -join ' ')
    if ($null -eq $r.next_offset) {
      return [pscustomobject]@{ Snapshot = $snapshot; Hits = $hits; Meta = $meta; Pages = $page + 1 }
    }
    $next = [int]$r.next_offset
    if ($next -le $offset) { throw "next_offset did not increase: $offset -> $next" }
    $offset = $next
  }
  throw "pagination exceeded $MaxPages pages for $q"
}

$ok = $true
foreach ($q in $Queries) {
  $ra = Collect $UrlA $q
  $rb = Collect $UrlB $q
  $hitsSame = (($ra.Hits -join "`n") -eq ($rb.Hits -join "`n"))
  $metaSame = (($ra.Meta -join "`n") -eq ($rb.Meta -join "`n"))
  $pagesSame = ($ra.Pages -eq $rb.Pages)
  Write-Host ("{0,-12} pages A/B={1}/{2} hits A/B={3}/{4} hits_same={5} meta_same={6}" -f `
      $q, $ra.Pages, $rb.Pages, $ra.Hits.Count, $rb.Hits.Count, $hitsSame, $metaSame)
  if (-not ($hitsSame -and $metaSame -and $pagesSame)) {
    $ok = $false
    if (-not $metaSame) {
      for ($i = 0; $i -lt [Math]::Max($ra.Meta.Count, $rb.Meta.Count); $i++) {
        if ($ra.Meta[$i] -ne $rb.Meta[$i]) { Write-Host "  page $i A: $($ra.Meta[$i])"; Write-Host "  page $i B: $($rb.Meta[$i])" }
      }
    }
  }
}
if ($ok) { Write-Host 'PAGED DIFFERENTIAL: SAME' } else { Write-Host 'PAGED DIFFERENTIAL: DIFFERENT'; exit 1 }
