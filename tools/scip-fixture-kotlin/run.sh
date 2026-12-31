#!/usr/bin/env bash
# Run the real scip-java 0.14.2 bundled Kotlin analysis indexer + aggregate
# over the Kotlin fixture.
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
scip_java_jar="${SCIP_JAVA_JAR:?set SCIP_JAVA_JAR to the scip-java 0.14.2 fat jar}"
java="${JAVA:-java}"
jdk_home="${JDK_HOME:-$(dirname "$(dirname "$(readlink -f "$(command -v "$java")")")")}"
classpath="${KOTLIN_CLASSPATH:-$scip_java_jar}"
revision="${SOURCE_REVISION:-fixture-kotlin-20261216}"

cd "$root"
rm -rf targetroot
mkdir -p targetroot

"$java" -cp "$scip_java_jar" \
  org.scip_code.scip_java.kotlin_analysis.MainKt \
  --sourceroot "$root" \
  --targetroot "$root/targetroot" \
  --jdk-home "$jdk_home" \
  --classpath "$classpath" \
  "$root/src"

"$java" -jar "$scip_java_jar" aggregate \
  --targetroot "$root/targetroot" \
  --output "$root/index.scip"

java_version="$("$java" -version 2>&1 | head -1)"
jar_sha="$(sha256sum "$scip_java_jar" | awk '{print $1}')"
build_inputs="scip-java 0.14.2 release fat jar sha256=${jar_sha} (bundled scip-kotlin-analysis standalone indexer + aggregate); ${java_version}; direct KotlinAnalysisIndexer on src/**/*.kt with sourceroot=fixture root, classpath=scip-java fat jar; no Gradle/Maven"
python3 "$root/gen-source-manifest.py" "$root" \
  --revision "$revision" \
  --build-inputs "$build_inputs"

python3 - "$root/index.scip" "$root/index.scip.source.json" <<'PY'
import hashlib
import sys
from pathlib import Path
for path in map(Path, sys.argv[1:]):
    print(f"{path.name}: {path.stat().st_size} bytes sha256={hashlib.sha256(path.read_bytes()).hexdigest()}")
PY
