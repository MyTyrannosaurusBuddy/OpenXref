param(
    [string]$ServletApi = "",
    [string]$Out = ""
)

$ErrorActionPreference = "Stop"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo = Resolve-Path (Join-Path $here "..\..")
if (-not $ServletApi) { $ServletApi = Join-Path $repo "output\deploy\servlet-api.jar" }
if (-not $Out) { $Out = Join-Path $repo "output\deploy\openxref.war" }
if (-not (Test-Path $ServletApi)) {
    throw "Servlet API jar not found: $ServletApi (copy it from Tomcat's lib/servlet-api.jar)"
}

$stage = Join-Path $repo "output\deploy\war-stage"
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force (Join-Path $stage "WEB-INF\classes") | Out-Null
New-Item -ItemType Directory -Force (Join-Path $stage "WEB-INF") | Out-Null
Copy-Item (Join-Path $here "src\main\webapp\WEB-INF\web.xml") (Join-Path $stage "WEB-INF\web.xml")

$sources = Get-ChildItem (Join-Path $here "src\main\java") -Recurse -Filter *.java | ForEach-Object { $_.FullName }
& javac --release 11 -encoding UTF-8 -cp $ServletApi -d (Join-Path $stage "WEB-INF\classes") $sources
if ($LASTEXITCODE -ne 0) { throw "javac failed" }

New-Item -ItemType Directory -Force (Split-Path -Parent $Out) | Out-Null
if (Test-Path $Out) { Remove-Item $Out -Force }
& jar --create --file $Out -C $stage .
if ($LASTEXITCODE -ne 0) { throw "jar failed" }
Write-Output "built $Out"
