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
  (`macro_config_mismatch`, `target_config_mismatch`), missing macro
  (`macro_missing`), and effective last-target semantics (a trailing
  conflicting target fails instead of membership in an earlier token);
- missing response file (`response_file_missing`), invalid UTF-8 response
  file (`response_file_invalid_utf8`), with stable exit 2 sanitized JSON and
  no traceback/raw input output;
- entry declared TU (`file`) versus unique argument source consistency:
  missing declared file (`source_missing`, `declared_source_mismatch`),
  missing/multiple argument sources (`source_arg_missing`,
  `source_arg_multiple` — `file` is never used to fabricate a missing compile
  input);
- JSON `null` root / empty DB / non-list-or-object root / malformed or
  non-UTF-8 database / invalid entry schemas
  (`invalid_compdb_root`, `empty_compdb`, `invalid_compdb_json`,
  `compdb_invalid_utf8`, `invalid_entry_schema`);
- `--max-tus` overflow rejected before traversal (`too_many_tus`), and
  missing source/include dir (`source_missing`, `include_dir_missing`);
- input-driven path/encoding resolution failures mapped at the unified entry
  to fixed typed blockers, exit 2 sanitized JSON, empty stderr and no Python
  traceback or raw path/exception leak: NUL in `file`/`directory`/`compiler`/
  `@response` (`invalid_path_nul`), unpaired surrogate in
  `file`/`directory`/include (`invalid_path_encoding`), and fixture-local
  self-referential symlink loop via `directory`/`file`/`@response`/include/
  generated-root/root (`path_resolution_error`).

Run the public unit tests:

```bash
python3 tools/test_verify_compdb_readiness.py -v
```

The checker reports only typed status, booleans and category counts; tests
assert sanitized output contains none of the fixture's raw paths, source name,
compiler path, macro/target values or raw arguments. Expected failures exit 2
with sanitized JSON and no Python traceback. Real authorized-environment
findings are kept separate from this synthetic method proof; this fixture does
not claim Soong, full-tree or SCIP acceptance, and the real Soong
`compile_commands.json` artifact-missing blocker remains independent.
