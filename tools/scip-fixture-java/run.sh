#!/usr/bin/env bash
# Run the real scip-javac plugin + scip-java aggregate over the Java fixture.
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
scip_java_jar="${SCIP_JAVA_JAR:?set SCIP_JAVA_JAR to the scip-java 0.14.2 fat jar}"
scip_javac_jar="${SCIP_JAVAC_JAR:?set SCIP_JAVAC_JAR to scip-javac-0.14.2.jar}"
scip_shared_jar="${SCIP_SHARED_JAR:?set SCIP_SHARED_JAR to scip-shared-0.14.2.jar}"
javac="${JAVAC:-javac}"
java="${JAVA:-java}"
revision="${SOURCE_REVISION:-fixture-java-20261216}"

cd "$root"
rm -rf classes targetroot
mkdir -p classes targetroot

classpath="$scip_javac_jar:$scip_shared_jar:$scip_java_jar"
"$javac" \
  -cp "$classpath" \
  "-Xplugin:scip -sourceroot:$root -targetroot:$root/targetroot" \
  -d "$root/classes" \
  $(find "$root/src" -name '*.java' | sort)

"$java" -jar "$scip_java_jar" aggregate \
  --targetroot "$root/targetroot" \
  --output "$root/index.scip"

javac_version="$("$javac" -version 2>&1 | head -1)"
java_version="$("$java" -version 2>&1 | head -1)"
build_inputs="scip-java 0.14.2 release (aggregate); scip-javac 0.14.2; scip-shared 0.14.2; ${javac_version}; ${java_version}; direct javac all src/**/*.java from fixture root"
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
