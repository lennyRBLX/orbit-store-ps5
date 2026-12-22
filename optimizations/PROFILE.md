# Catalogue publication profile

[Audit index](README.md) · [Implementation order](PLAN.md)

**The incremental game map is worth measuring first for memory.** Replaying the existing map construction on 6,296 games requested 15,638,212 bytes in 154,750 allocator calls. This includes map nodes, keys and nested game data. Moving records will still need keys and a cover projection. Use this baseline to evaluate [P6.4](publication/P6-packaging.md#p64).

## Local inputs and method

Measured on an Apple M4 Mac at `1f16960` with Rust 1.100.0 in release mode. Used the four tracked archives under [data](../data/README.md). All four compressed byte counts and SHA-256 values matched the manifest. One temporary Cargo target was shared with the consumer audit. Dependency preparation used the Cargo registry. All timed work used local inputs, with no provider, staging service or console access. This exercise isolates the wire and map operations. It omits the full staging process.

The driver imported [schema.rs](../tools/catalog_packager/src/schema.rs) and replayed the operations in [stage_archive](../tools/catalog_packager/src/package.rs#L71) and [gzip](../tools/catalog_packager/src/io.rs#L41) with prost 0.14.6 and flate2 1.1.11. It used an already inflated slice for decode, an existing message for encode and an already encoded slice for compression. After one warmup per operation it measured nine decodes, nine encodes and five compressions per part. Timing stops before dropping each result. The table shows median process CPU milliseconds, followed by median elapsed milliseconds in parentheses.

| Part | Compressed bytes on disk | Wire bytes | Decode | Encode | gzip best |
|---|---:|---:|---:|---:|---:|
| Games | 2,168,494 | 7,136,336 | 6.147 (6.501) | 2.096 (2.160) | 121.088 (122.574) |
| Release locations | 1,628,582 | 7,705,188 | 17.205 (17.988) | 5.865 (6.072) | 141.684 (147.243) |
| Add-ons | 291,111 | 1,343,582 | 2.322 (2.421) | 0.618 (0.636) | 23.608 (25.153) |
| Franchises | 13,468 | 34,745 | 0.056 (0.057) | 0.011 (0.011) | 0.473 (0.472) |

Peak process RSS was 139,165,696 bytes from `/usr/bin/time -l` for this run, including retained comparison buffers. Wall time varied with host load. Compare like-for-like CPU and allocation counts before drawing conclusions about latency.

**Important for release verification.** Re-encoding reproduced all four uncompressed byte sequences. Locally recompressed bytes differed from all four tracked gzip files. Compare against a same-toolchain control, round-trip the staged files, preserve header checks and derive the manifest hashes from the actual files written. Compression dominated measured CPU. Changing its level would also change transfer sizes and is outside the proposed buffer-lifetime change.

## Allocation and workload checks

- **P6.2** — The comparator at [package.rs line 466](../tools/catalog_packager/src/package.rs#L466) ran 6,295 times on published order and 84,942 times on a deterministic permutation. This requests 12,590 and 169,884 lowercase keys respectively. The whole sort requested 4,031,267 and 7,250,422 bytes including sort scratch. Check staging order before paying for cached keys on every run.
- **P6.4** — Decode games once, reset allocation counters, then extend an empty BTreeMap with cloned IDs and cloned games as at [line 251](../tools/catalog_packager/src/package.rs#L251). The temporary counting allocator forwarded to System and summed requested sizes. Cumulative bytes differ from live heap and RSS.
- **P3.2** — The release archive contains 44,731 link records and 44,683 distinct literal link strings. The largest group has 316 records. These counts cover published records. Probe traffic was not traced. Exact URL deduplication alone would cover at most 48 repeated occurrences within this dataset. Check actual scheduling before changing concurrency.
- **P6 and the reader** — One timestamp enters all four package headers at [package.rs lines 318–324](../tools/catalog_packager/src/package.rs#L318). The consumer requires an exact header match. Do not skip transferring individual parts merely because their rows are unchanged.

[Reproduction instructions and host driver](../../orbit-source/optimizations/REPRODUCE.md) assume sibling checkouts. The full application, providers, live database and consoles were not profiled.

While the review was in progress, the store working tree changed its staging inputs, games file and manifest. The final Rust measurements use isolated Git exports at the pinned revisions. The UI input was byte-identical to a fresh export. No local edits were reverted.
