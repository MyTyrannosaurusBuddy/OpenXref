# XNU extractor 18 → 19 symbol delta

This document records a same-corpus, fresh-build comparison for issue #32. It
does not try to restore an old total and does not compare bare numeric ids.

## Corpus and environment

- Source: `~/decompile/xnu` via `~/openxref/src/xnu`, commit
  `f6217f891ac0bb64f3d375211650a4c1ff8ca1ea`, 244 MB.
- 5,683 indexed files in both builds; file corpus digest
  (`path/hash/lang/repo/size` sorted, SHA-256) is identical:
  `a1cf8742ed148de4d1243bf65bd5816e804eff55d667705a2f7bd5814cfee0c2`.
- L1 tree-sitter only; no SCIP origins. Index format 21, facts schema 2.
- Host: compute cloud, Ubuntu 20.04, 256 cores / 503 GB RAM.
- `RAYON_NUM_THREADS=64`, default `parse_chunk=256`, `ref_batch=100000`.
- Both runs were fresh generations in independent output directories. The
  production index and `CURRENT` were not touched.

## Binaries and commands

| Build | Extractor | Binary SHA-256 | Generation | Wall | Peak RSS |
|---|---:|---|---|---:|---:|
| d7eeb7c | 18 | `e2de9878ce75897c1d97d7057f1eabfa01cb918d52a1db885af943e057238860` | `gen-1797343240572` | 157.5 s | 642,700 KB |
| ee56641 | 19 | `9653b7d796da5adf1ba4e394bb2044648b08c9800c9b80f20b093395976e1a6b` | `gen-1797343398117` | 156.1 s | 642,004 KB |

```bash
/usr/bin/time -v env RAYON_NUM_THREADS=64 XREF_TIMING=1 \
  bin/xref.extractor18 index src/xnu -o perf/extractor-diff/idx18
/usr/bin/time -v env RAYON_NUM_THREADS=64 XREF_TIMING=1 \
  bin/xref index src/xnu -o perf/extractor-diff/idx19

python3 tools/compare-extractor-snapshots.py \
  perf/extractor-diff/idx18 perf/extractor-diff/idx19 \
  --source-root src/xnu --json perf/extractor-diff/diff-18-19.json
```

The extractor-18 builder embedded `commit=unknown`; it was built from worktree
`d7eeb7c`, while the extractor-19 binary reports `ee56641`. Both report format
21 and facts schema 2. The full machine-readable diff is
`docs/data/extractor-diff-18-19.json`.

## Counts

| Metric | Extractor 18 | Extractor 19 | Delta |
|---|---:|---:|---:|
| symbols | 405,273 | 404,624 | -649 |
| symbol locations | 488,059 | 486,823 | -1,236 |
| refs | 2,202,696 | 2,203,737 | +1,041 |
| resolved refs | 1,519,821 | 1,520,756 | +935 |
| ambiguous refs | 214,632 | 213,715 | -917 |
| unresolved refs | 167,415 | 168,438 | +1,023 |

Symbols differ by 663 removed / 14 added identities; 404,610 are common.
14,209 common symbols changed only their `local` flag from false to true;
54 common symbols changed locations only. All other common semantic fields
(scope, kind, linkage, name) are unchanged.

## Where the -649 comes from

The net is entirely field/struct identity churn:

- 653 field identities removed.
- 10 struct identities removed, 14 structs added (`<prototype@…>` scoped
  nested tags); net +4.
- `653 - 4 = 649`.

The 653 removed field identities classify as:

| Class | Count |
|---|---:|
| reclassified on the same path, by new kind | 323 |
| changed to another kind elsewhere | 132 |
| same name/kind under another path (scope/merge) | 74 |
| **field name still present in source but not extracted** | **119** |
| macro invocation field removed (phantom) | 5 |

The 323 same-path reclassifications become: struct 184, field 97, macro 88,
variable 56, enum 9, function 6, class 2 (`removed_field_reclassified_as`
counts kinds, so one old field can map to multiple new kinds). Examples:

- `struct ExpansionData { ... }` nested in a class was an old `field`
  identity; extractor 19 emits a `struct`.
- forward declarations such as `struct pfioc_qstats {` / `struct Inner;`
  no longer create phantom fields; the tag identity owns them.
- `NSTAT_SRC_UPDATE_FIELDS;` / `PAD_ARG_(...)` macro calls were old phantom
  fields; only 5 remain as a separate macro-invocation class in this corpus.

The 74 scope/merge cases are the same name/kind under another path; the 132
"changed elsewhere" are same-name identities with a different kind and no
same-path match. These are not lost definitions; they are identity/kind moves.

## Real defect candidate: 119 fields with source names still present

The 119 identities are not explained by reclassification: the source line
still contains the old field name, and the new build does not expose it under
any identity. Minimal reproduction with real extractor binaries:

```c
struct task {
#if CONFIG_CSR
    struct ipc_port * XNU_PTRAUTH_SIGNED_PTR("task.itk_settable_self") itk_settable_self;
#endif
    struct exception_action exc_actions[EXC_TYPES_COUNT];
};
```

- extractor 18: `XNU_PTRAUTH_SIGNED_PTR` **and**
  `itk_settable_self` fields at the same line.
- extractor 19: only `XNU_PTRAUTH_SIGNED_PTR`; the real field is absent.

Other examples: `bpfp_header` (`bsd/net/bpf_private.h:307`),
`bd_prev_fbuf` (`bsd/net/bpfdesc.h:165`), `mnt_vnodecovered`
(`bsd/sys/mount_internal.h`). The common shape is an attribute/macro between
the type and the declarator (`__sized_by`, `__counted_by`, `__indexable`,
`XNU_PTRAUTH_SIGNED_PTR`, `STAILQ_ENTRY`). The extractor-19 field-capture
cleanup skipped/deprioritized nodes whose tree-sitter `declarator` resolution
is hidden by those decorations.

This is reported as a defect candidate for Review scheduling; this branch does
not change the parser or extractor version, so it does not silently alter the
production snapshot. Evidence is reproducible with the snippet above and the
two binaries listed in this document.

## Reference changes

`only_old=14,880`, `only_new=15,921`; unsupported is unchanged. The status
shift is +935 resolved, -917 ambiguous, +1,023 unresolved. This matches the
14,209 symbols whose local flag was corrected: references inside nested scopes
can no longer bind to an unrelated non-local tag and instead stay local,
unresolved or resolve to the correct local identity. Reference counts are not
claimed as accuracy — no resolved-ratio oracle is used here.

## Early 434,529 record

The 2026-12-11 first deployment recorded 434,529 symbols / 2,150,402 refs on
the same source commit `f6217f8` and the same 5,683 indexed files. That
record did **not** preserve the builder or extractor version; the nearest
commit at generation time (`8bdbf01`, 2026-12-11 12:32 +0800) has extractor 2,
not 18. Therefore:

- corpus source/file identity is comparable;
- extractor/config identity is **unknown and not assumed equal**;
- the 434,529 → 405,273 delta is not attributed to a specific extractor
  change in this report. Only the fixed extractor 18 → 19 comparison above is
  claimed.

## Limits

- L1 only; no SCIP/compiler context, so this says nothing about L2 accuracy.
- One corpus (XNU), one host; not extrapolated to AOSP.
- The 119 missing-field defect is measured but intentionally left for Review
  to schedule a parser fix. No old symbol total was restored artificially.
