# Synthetic compile-database readiness method fixture (#149)

This public fixture is **synthetic**. It only proves the independent
`tools/verify_compdb_readiness.py` checking method for a small compile database
entry closure. It is **not** Android17/Soong output, not a real build-system
capture and not evidence that a real Soong `compile_commands.json` exists.

The fixture contains:

- `compile_commands.arguments.json` and `compile_commands.command.json`:
  one translation unit each, with a relative `directory: "."`, a source path
  containing a space, a relative placeholder compiler path, a response file
  path containing a space, include directories, macros and target/sysroot
  flags;
- `src dir/main file.c`: includes the generated header and uses the expected
  macro configuration;
- `gen/include/generated.h`: generated header under the configured
  `--generated-root gen`;
- `src dir/args.rsp`: response file carrying a macro, target, sysroot and
  nested include directory tokens;
- `toolchain/clang++`: placeholder file checked only for presence; the checker
  never executes it.

Positive check (sanitized JSON, no raw paths/arguments/config values):

```bash
python3 tools/verify_compdb_readiness.py \
  --compdb tools/compdb-fixture-method/compile_commands.arguments.json \
  --root tools/compdb-fixture-method \
  --generated-root gen \
  --expect-macro MODE=1 \
  --expect-macro PLATFORM_MODE=2 \
  --expect-target aarch64-linux-android
```

The same command with `compile_commands.command.json` exercises exact POSIX
command parsing. Negative controls copy the fixture to a temporary directory
(never modifying the committed fixture) and cover:

- missing generated header (`generated_header_missing`);
- wrong macro value and wrong target config
  (`macro_config_mismatch`, `target_config_mismatch`) and missing macro
  (`macro_missing`);
- missing response file (`response_file_missing`).

Run the public unit tests:

```bash
python3 tools/test_verify_compdb_readiness.py -v
```

The checker reports only typed status, booleans and category counts; tests
assert sanitized output contains none of the fixture's raw paths, source name,
compiler path, macro/target values or raw arguments. Real authorized-environment findings are kept
separate from this synthetic method proof; this fixture does not claim Soong,
full-tree or SCIP acceptance.
