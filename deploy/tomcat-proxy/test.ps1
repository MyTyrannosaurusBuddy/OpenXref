param(
    [string]$ServletApi = ""
)

$ErrorActionPreference = "Stop"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo = Resolve-Path (Join-Path $here "..\..")
if (-not $ServletApi) { $ServletApi = Join-Path $repo "output\deploy\servlet-api.jar" }
if (-not (Test-Path $ServletApi)) {
    throw "Servlet API jar not found: $ServletApi (copy it from Tomcat's lib/servlet-api.jar)"
}

$classes = Join-Path $repo "output\deploy\proxy-test-classes"
if (Test-Path $classes) { Remove-Item $classes -Recurse -Force }
New-Item -ItemType Directory -Force $classes | Out-Null

$sources = @(
    Get-ChildItem (Join-Path $here "src\main\java") -Recurse -Filter *.java
    Get-ChildItem (Join-Path $here "test\java") -Recurse -Filter *.java
) | ForEach-Object { $_.FullName }

& javac --release 11 -encoding UTF-8 -cp $ServletApi -d $classes $sources
if ($LASTEXITCODE -ne 0) { throw "javac failed" }

$sep = [IO.Path]::PathSeparator
foreach ($mode in @("legacy", "no-legacy")) {
    & java -cp "${classes}${sep}${ServletApi}" com.openxref.ProxySmoke $mode
    if ($LASTEXITCODE -ne 0) { throw "ProxySmoke failed ($mode)" }
}
