# Paginated differential between two OpenXref servers.
#   pwsh -File tools/compare-pages.ps1 -A http://127.0.0.1:7896 -B http://127.0.0.1:7897
# Hard cap: 50 pages per query; next_offset must strictly increase; every page
# must carry the same snapshot_id; termination is next_offset == null.
param(
  [string]$UrlA,
  [string]$UrlB,
  [string[]]$Queries = @('zmalloc', 'int', 'ab'),
  [int]$Limit = 5,
  [int]$MaxPages = 50
)
$ErrorActionPreference = 'Stop'
# Allow -Queries a,b,c from the command line (pwsh -File passes one string).
$Queries = $Queries | ForEach-Object { $_ -split ',' } | Where-Object { $_ }

function Collect([string]$base, [string]$q) {
  $snapshot = $null
  $hits = New-Object System.Collections.Generic.List[string]
  $offset = 0
  for ($page = 0; $page -lt $MaxPages; $page++) {
    $r = Invoke-RestMethod "$base/api/v1/search?q=$q&limit=$Limit&offset=$offset"
    if ($null -eq $snapshot) { $snapshot = $r.snapshot_id }
    elseif ($r.snapshot_id -ne $snapshot) { throw "snapshot changed mid-pagination: $($r.snapshot_id) != $snapshot" }
    foreach ($h in $r.hits) { $hits.Add(($h | ConvertTo-Json -Compress)) }
    if ($null -eq $r.next_offset) { return [pscustomobject]@{ Snapshot = $snapshot; Hits = $hits; Pages = $page + 1 } }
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
  $same = (($ra.Hits -join "`n") -eq ($rb.Hits -join "`n"))
  Write-Host ("{0,-12} A: pages={1} hits={2}  B: pages={3} hits={4}  same={5}" -f $q, $ra.Pages, $ra.Hits.Count, $rb.Pages, $rb.Hits.Count, $same)
  if (-not $same) { $ok = $false }
}
if ($ok) { Write-Host 'PAGED DIFFERENTIAL: SAME' } else { Write-Host 'PAGED DIFFERENTIAL: DIFFERENT'; exit 1 }


