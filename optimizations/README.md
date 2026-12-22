# orbit-store-ps5 optimization audit

**[Implementation and checks](IMPLEMENTATION.md) · [Implementation plan](PLAN.md) · [Local profile](PROFILE.md) · [Combined order](#order)**

6 systems · 17 discoveries · 14 implementation steps · `1f16960`

The store checkout contains the Rust catalogue producer. Collection includes the small source adapters, validators, lookups and matching feeds. Publication groups identity resolution, artwork selection, the wire schema and release assembly. The consumer lives in [orbit-source](../../orbit-source/optimizations/README.md).

**Start with archive buffer lifetime.** The next two steps reuse the same input to verify sort order and manifest counts. The largest measured allocation target here is copying the previous game map, which crosses into artwork preservation and therefore comes later.

The store working tree changed during review. The measured baseline is the Git export at `1f16960`. The [source staging notes](collection/P1-sources.md) cover the local published-baseline path too. The new checkout edits and repacked data were left intact.

## Systems

Each system has one discovery document. The file lists give primary ownership for navigation. Shared files can appear in another system’s evidence. The inventory maps code and build inputs, with findings focused on performance-sensitive paths.

### Collection and qualification

| System and discoveries | Findings | Scope |
|---|---:|---|
| [P1 · Source staging and validators](collection/P1-sources.md) | 2 | Stage inputs, source validators, offline reuse and baseline promotion |
| [P2 · Insight feeds and matching](collection/P2-insights.md) | 2 | Page fetching, typed decoding and evidence-based matches |
| [P3 · Store metadata, regions and link probes](collection/P3-qualification.md) | 4 | Probe scheduling, throttling, regional metadata and Store parsing |

### Catalogue publication

| System and discoveries | Findings | Scope |
|---|---:|---|
| [P4 · Title identity, bundles and enrichment queue](publication/P4-identity.md) | 2 | Canonical owners, aliases, staged saves and enrichment progress |
| [P5 · Artwork, covers and key art](publication/P5-artwork.md) | 3 | Sitemap freshness, public clients, image measurements and fallback selection |
| [P6 · Protobuf publication and updates](publication/P6-packaging.md) | 4 | Incremental ownership, sorting, manifests, schema and compressed files |

<a id="order"></a>

## Order across both repositories

The first pass stays within individual systems. Later passes widen the change one system at a time. The two repositories can progress independently within each row. Finish or explicitly defer each row before taking on the next. The step numbers are local to each plan.

| Systems affected per step | orbit-store-ps5 | orbit-source | Steps |
|---:|---|---|---:|
| 1 | [01–10](PLAN.md#scope-1) | [01–47](../../orbit-source/optimizations/PLAN.md#scope-1) | 57 |
| 2 | [11–14](PLAN.md#scope-2) | [48–60](../../orbit-source/optimizations/PLAN.md#scope-2) | 17 |
| 3 | — | [61–67](../../orbit-source/optimizations/PLAN.md#scope-3) | 7 |
| 4 | — | [68](../../orbit-source/optimizations/PLAN.md#scope-4) | 1 |
| 5 | — | [69](../../orbit-source/optimizations/PLAN.md#scope-5) | 1 |

The review produced 97 findings. Two catalogue proposals [stay out of the queue](../../orbit-source/optimizations/PLAN.md#held). The other 95 findings are consolidated into 83 steps. Each finding appears in one step. Cross-repository links assume sibling checkouts.

## Review basis

GPT-6.3 Astra agents used medium reasoning and wrote one document per system during discovery. The final review reconciled overlaps, checked key paths against code and compared the catalogue assumptions with host data. Counts describe distinct systems whose implementation or contract changes in that step. Callers that only require regression checks are excluded. Static assets, historical release notes, lockfiles and generated output were not treated as standalone systems. No product changes, deployments or console operations were performed.
