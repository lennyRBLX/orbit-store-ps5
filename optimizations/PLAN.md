# orbit-store-ps5 implementation plan

[System index](README.md) · [Host measurements](PROFILE.md) · [Order across both repositories](README.md#order) · [Implementation and host checks](IMPLEMENTATION.md)

**14 proposed changes.** Follow the numbered rows from the fewest affected systems to the most. Open the finding IDs for source locations, tradeoffs, safeguards and failure checks. Rows with multiple IDs consolidate shared work. Within each group, start with measured costs and reusable prerequisites, then tackle the changes with more uncertainty. The numbers indicate sequence only.

Keep each step independently reversible. Record baseline counts on fixed input, make the smallest change described, then repeat the same check. Retain a change only if the target improves and outputs, error behavior and resource limits are preserved. For a combined row, validate each part before attributing additional savings.

<a id="scope-1"></a>

## 1 system

| Step | Systems | Findings | Change | Acceptance check |
|---:|---|---|---|---|
| <a id="step-01"></a>01 | P6 | [P6.1](publication/P6-packaging.md#p61) | Release the staged compressed buffer after hashing and writing, before disk verification. Stream it only if the remaining peak warrants it. | Same-toolchain control, full decode equality, lower peak live bytes and intact old files on failed writes. |
| <a id="step-02"></a>02 | P6 | [P6.2](publication/P6-packaging.md#p62) | Sort on one cached lowercase title and the existing ID tie-breaker. Measure on original and shuffled order. | Exact ID sequence, fewer lowercase conversions, no disproportionate scratch growth. |
| <a id="step-03"></a>03 | P6 | [P6.3](publication/P6-packaging.md#p63) | Accumulate coverage, missing fields and link totals once per collection. | Every manifest count agrees on complete, sparse and empty inputs. |
| <a id="step-04"></a>04 | P5 | [P5.1](publication/P5-artwork.md#p51) · [P5.2](publication/P5-artwork.md#p52) | Check the existing freshness predicate before constructing a lazy public artwork client. Pass it through compatible phases only. | Zero sitemap GETs when all names are fresh. Compare socket accepts on a cold run and preserve individual timeouts and headers. |
| <a id="step-05"></a>05 | P3 | [P3.3](collection/P3-qualification.md#p33) | Move each owned Store cache section into its parser and release it promptly. | Equal output for missing, null and large sections with fewer copied bytes. |
| <a id="step-06"></a>06 | P1 | [P1.1](collection/P1-sources.md#p11) | Enforce the index read cap before buffering. Keep full JSON validation until a consuming visitor proves equivalent. | Read at most the limit plus one byte and leave validators untouched on failure. |
| <a id="step-07"></a>07 | P1 | [P1.2](collection/P1-sources.md#p12) | Stream cached gzip validation and suppress immutable writeback on verified hits. | No redundant write on 304 or offline hits. Corrupt input still fails and baseline promotion still works. |
| <a id="step-08"></a>08 | P2 | [P2.2](collection/P2-insights.md#p22) · [P2.1](collection/P2-insights.md#p21) | Use one typed page decoder, then memoize candidate outcomes for just one matching loop. | One read or fetch per candidate ID. Preserve duplicate-key policy, distinct matching evidence and pacing. |
| <a id="step-09"></a>09 | P4 | [P4.1](publication/P4-identity.md#p41) | Record completed provider pairs during successful staging and filter the final queue after the manifest commits. | No per-ID reopen for trusted saves. Preserve missing, invalid and incomplete records. |
| <a id="step-10"></a>10 | P3 | [P3.1](collection/P3-qualification.md#p31) · [P3.2](collection/P3-qualification.md#p32) | Use one bounded result writer, then dispatch from ready hosts. Release capacity only after applying block state. | Fewer writes and idle workers. No cap or cooldown violation. Preserve recoverable rows on interruption and fail closed on writer error. |

<a id="scope-2"></a>

## 2 systems

| Step | Systems | Findings | Change | Acceptance check |
|---:|---|---|---|---|
| <a id="step-11"></a>11 | P5, P6 | [P6.4](publication/P6-packaging.md#p64) | Project the pre-edit cover fields once and move old games into the update map after restoration. | Beat the measured clone allocation total with identical owner, cover, insight and removal decisions. |
| <a id="step-12"></a>12 | P2, P4 | [P4.2](publication/P4-identity.md#p42) | Collect durable owner and alias acknowledgements and compact the enrichment queue at a checkpoint. | Bound rewrites per checkpoint, preserve order and replay the last durable acknowledgement on restart. |
| <a id="step-13"></a>13 | P3, P5 | [P3.4](collection/P3-qualification.md#p34) | Share bounded successful Store HTML within a single fallback search. Apply each candidate's own match criteria. | One GET per repeated eligible variant while retained. Errors, throttling and title selection remain unchanged. |
| <a id="step-14"></a>14 | P3, P5 | [P5.3](publication/P5-artwork.md#p53) | Share in-flight and successful image dimensions across artwork and cover selection, using the client from the first phase. | One check per compatible URL. Preserve resize variants, failure retry and stable cover ranking. |

## Validation during implementation

Use a stable copy of the four archives, staged snapshots when available and a separate temporary output directory per run. Use the same Cargo target, profile and lockfile within each comparison. Keep mutable journals separate. For the affected modules, select existing local cases with one filtered Cargo invocation per group from `tools/catalog_packager`. Inspect fixtures for external access before selecting them.

| Work | Smallest useful check |
|---|---|
| P1, P2, P4 | Exercise the corresponding collect, insight and enrichment fixtures. Compare owner IDs and queue bytes on success, failed save and resume. Check both published-only and explicit legacy inputs where supported. |
| P3, P5 | Reuse captured Store, probe and cover cases. Count logical requests separately from socket accepts on loopback. Include fresh, failed and throttled responses. |
| P6 | Reuse the [profile inputs](PROFILE.md). Check sorted IDs, decoded fields, coverage counts and each staged digest. Fail a partial write and verify the old publication survives. |
| Final boundary | Run the reader on the staged output once. Require exact publication headers, row and link counts, unchanged ordering and rejection of mixed revisions. No schema migration is proposed. |

**Limits on reuse.** P5.1 and P5.2 share the public client lifecycle. P3.4 and P5.3 reuse different data with different keys. Never share private headers or cache failed selection as a positive result. P4.1 removes redundant final reads. P4.2 reduces rewrites during incremental work. Measure these at different checkpoints. The durable record is authoritative after interruption.
