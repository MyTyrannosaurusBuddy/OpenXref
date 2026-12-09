# Repeatable UI end-to-end check for OpenXref (M3 acceptance evidence).
#
#   pwsh -File tools/ui-e2e.ps1 [-Port 7893]
#
# It builds a >5000-line fixture, indexes it, serves the built web UI, drives a
# real Chrome through pwcli, asserts the windowed file view + xref flows, and
# always cleans up (server, browser, temp dir). Requires: cargo-built
# target\release\xref.exe, web/dist, and pwcli on PATH.

param([int]$Port = 7893)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $repo 'target\release\xref.exe'
$dist = Join-Path $repo 'web\dist'
$fixture = Join-Path $env:TEMP 'openxref-ui-e2e'

if (-not (Test-Path $exe)) { throw "missing $exe (run: cargo build --release -p xref-cli)" }
if (-not (Test-Path (Join-Path $dist 'index.html'))) { throw "missing web/dist (run: cd web; npm run build)" }

Write-Host '== preparing fixture =='
Remove-Item -Recurse -Force $fixture -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force (Join-Path $fixture 'src') | Out-Null

# 6501 lines; markers well past the 5000-line file cap.
$lines = 1..6500 | ForEach-Object { "int filler_$_ = $_;" }
$lines[6099] = 'int late_fn(void) { return 42; }'
$lines[6199] = 'int caller(void) { return late_fn(); }'
Set-Content (Join-Path $fixture 'src\big.c') ($lines -join "`n")

@'
class Over {
  int f(int x) { return x; }
  int f(String y) { return y.length(); }
  int g() { return f(1); }
}
'@ | Set-Content (Join-Path $fixture 'src\Over.java')

& $exe index $fixture -o (Join-Path $fixture '.xref') | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'indexing failed' }

Write-Host '== starting server =='
$srv = Start-Process -PassThru -WindowStyle Hidden -FilePath $exe -ArgumentList @(
  'serve', '--index', (Join-Path $fixture '.xref'), '--static-dir', $dist, '--port', "$Port"
)
$ok = $false
for ($i = 0; $i -lt 50; $i++) {
  Start-Sleep -Milliseconds 200
  try { Invoke-RestMethod "http://127.0.0.1:$Port/api/v1/stats" | Out-Null; $ok = $true; break } catch {}
}
if (-not $ok) { Stop-Process -Id $srv.Id -Force -ErrorAction SilentlyContinue; throw 'server did not start' }

$pw = Join-Path $fixture 'pw'
New-Item -ItemType Directory -Force $pw | Out-Null
Push-Location $pw
$result = $null
try {
  # pwcli writes progress to stderr; do not let it abort the script.
  $ErrorActionPreference = 'Continue'
  Write-Host '== driving Chrome =='
  pwcli --session openxref-e2e kill-all 2>&1 | Out-Null
  pwcli --session openxref-e2e open "http://127.0.0.1:$Port/" | Out-Null
  Start-Sleep -Seconds 2
  $code = @'
async page => {
  const clickToken = async (lineText, token, offsetInToken = 1) => {
    const pt = await page.evaluate(([lineText, token, off]) => {
      const line = [...document.querySelectorAll('.cm-line')].find(l => l.textContent.includes(lineText));
      if (!line) return null;
      const walker = document.createTreeWalker(line, NodeFilter.SHOW_TEXT);
      const nodes = []; let full = ''; let node;
      while ((node = walker.nextNode())) { nodes.push([node, full.length]); full += node.textContent; }
      const idx = full.indexOf(token);
      if (idx < 0) return null;
      for (let i = nodes.length - 1; i >= 0; i--) {
        const [n, start] = nodes[i];
        if (start <= idx) {
          const range = document.createRange();
          range.setStart(n, idx - start);
          range.setEnd(n, Math.min(n.textContent.length, idx - start + off));
          const r = range.getBoundingClientRect();
          return { x: r.x + 1, y: r.y + r.height / 2 };
        }
      }
      return null;
    }, [lineText, token, offsetInToken]);
    if (!pt) throw new Error('token not found: ' + token);
    await page.mouse.click(pt.x, pt.y);
  };

  // 1. Jump into the second half of a >5000-line file.
  await page.fill('#search', 'late_fn');
  await page.keyboard.press('Enter');
  await page.waitForTimeout(700);
  // Click the hit row (carries the line number), not the file title.
  await page.click('.hit:has-text("late_fn")');
  await page.waitForTimeout(900);
  const filebar = await page.textContent('#filebar');
  const gutter = (await page.$$eval('.cm-lineNumbers .cm-gutterElement', els => els.map(e => e.textContent).filter(Boolean)));
  const hasAbs = gutter.includes('6100');
  const visibleLate = (await page.textContent('.cm-content')).includes('late_fn');
  await clickToken('int late_fn', 'late_fn');
  await page.waitForTimeout(900);
  const xref = await page.textContent('#xref');

  // 2. Ambiguous target picker.
  await page.fill('#search', 'Over');
  await page.keyboard.press('Enter');
  await page.waitForTimeout(700);
  await page.click('text=src/Over.java');
  await page.waitForTimeout(800);
  await clickToken('return f(1)', 'f(1)', 4);
  await page.waitForTimeout(800);
  const amb = await page.textContent('#xref');
  const targetCount = (await page.$$('.xref-target')).length;
  if (targetCount > 0) { await page.click('.xref-target'); await page.waitForTimeout(800); }
  const refCount = (await page.$$('.xref-ref')).length;
  const refs = await page.textContent('#xref');

  const pass = filebar.includes('of 6501') && hasAbs && visibleLate &&
    xref.includes('RESOLVED') && amb.includes('AMBIGUOUS') && targetCount === 2 &&
    refCount >= 1;
  return (pass ? 'PASS' : 'FAIL') +
    ' | filebar=' + filebar + ' | gutter_6100=' + hasAbs + ' | visible=' + visibleLate +
    ' | xref=' + xref.slice(0, 40) + ' | ambiguous=' + amb.slice(0, 38) +
    ' | targets=' + targetCount + ' | refs=' + refCount + ':' + refs.slice(0, 24);
}
'@
  $codeFile = Join-Path $fixture 'case.js'
  Set-Content -Encoding utf8 $codeFile $code
  $runner = Join-Path $fixture 'run-case.ps1'
  @'
param([string]$CodeFile)
$code = Get-Content -Raw -Encoding utf8 $CodeFile
pwcli --session openxref-e2e run-code $code
'@ | Set-Content $runner
  # pwcli writes to the console directly, so run it in a child process and
  # capture the child's stdout.
  $out = & pwsh -NoProfile -File $runner -CodeFile $codeFile 2>&1
  Set-Content (Join-Path $fixture 'pwcli-out.txt') $out
  $line = ($out | Select-String -Pattern '(PASS|FAIL) \|' | Select-Object -First 1).Line
  if (-not $line) { $result = 'FAIL (no result)'; Write-Host ($out | Out-String) }
  else {
    $result = $line.Trim().Trim('"').Trim()
    Write-Host $result
  }
} finally {
  pwcli --session openxref-e2e close-all 2>&1 | Out-Null
  Stop-Process -Id $srv.Id -Force -ErrorAction SilentlyContinue
  Pop-Location
}

if ($result -like 'PASS*') {
  Write-Host '== UI E2E PASSED =='
  exit 0
} else {
  Write-Host '== UI E2E FAILED =='
  exit 1
}

