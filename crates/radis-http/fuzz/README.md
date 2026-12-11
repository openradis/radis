# radis-http fuzzing

`structured_fields` exercises every RADIS-defined parser for externally
supplied Structured Fields: `Cache-Groups`, `Cache-Group-Invalidation`, and
`RADIS-Invalidation-Origin`, plus the inner URI-origin parser. `radis-edge`
and `radis-sync` call these same functions; duplicating the parser into their
fuzz packages would weaken the single-code-path guarantee.

```console
cargo +nightly-2026-09-07 install cargo-fuzz --version 0.13.2 --locked
cd crates/radis-http
cargo +nightly-2026-09-07 fuzz run structured_fields -- -runs=10000 -max_len=4096
```

For a publishable campaign, replace the run count with a time bound and keep
the raw final statistics:

```console
mkdir -p fuzz/reports
cargo +nightly-2026-09-07 fuzz run structured_fields -- \
  -max_total_time=14400 -timeout=10 -print_final_stats=1 \
  2>&1 | tee "fuzz/reports/structured-fields-$(date -u +%Y%m%dT%H%M%SZ).log"
```

Four hours is an example, not a project claim. Record the corpus commit,
nightly toolchain, host, executions, coverage counters, crashes, OOMs, and
timeouts. Minimize any artifact, add it as a regression test, then retain the
reviewed minimized input in `corpus/`.
