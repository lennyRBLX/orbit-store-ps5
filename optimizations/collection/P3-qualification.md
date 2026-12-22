# P3 · Store metadata, regions and link probes

[System index](../README.md) · [Plan](../PLAN.md) · [Host profile](../PROFILE.md)

Static review. Paths start at `tools/catalog_packager/src/`. Validation below is proposed.

<a id="p33"></a>

## P3.3 · Move Store section data out of the parser

[Store step 05](../PLAN.md#step-05) · 1 system · P3

[`qualify/playstation_store.rs:494–570`](../../tools/catalog_packager/src/qualify/playstation_store.rs#L494) (`parse`) extracts background, title, info, carousel, rating and CTA caches via `script(...)?.get("cache").cloned()`. Each successful section briefly owns two copies of its cache. Take the field from the owned script Value via mutable lookup, preserving missing versus null, and release sections after extracting owned metadata. This ties lifetimes to section use. Compare peak allocations and all fields on large carousels and missing sections.

<a id="p31"></a>

## P3.1 · Batch the probe journal

[Store step 10](../PLAN.md#step-10) · 1 system · P3

[`qualify/download_probes.rs:309–316,374–402`](../../tools/catalog_packager/src/qualify/download_probes.rs#L309) (`refresh`) serializes each probe, locks an unbuffered append file, writes a line, then locks a second results map and later merges it into cache. Each host slot stays held through these steps.

Use a bounded worker channel feeding one consumer that appends complete JSON lines through a buffered writer and inserts directly into the existing cache. Release host capacity after recording block status. Flush periodically and at completion, propagate write failures, cancel producers on consumer failure and join all workers. Buffering increases the number of recent probes lost on interruption. Compare write calls, peak heap and recovered rows with interrupted and disk-full fixtures.

<a id="p32"></a>

## P3.2 · Dispatch probes to available host capacity

[Store step 10](../PLAN.md#step-10) · 1 system · P3

`refresh` already rotates hosts and clones one pooled client ([`qualify/download_probes.rs:273–304,319–353`](../../tools/catalog_packager/src/qualify/download_probes.rs#L273)). A worker pops a task before locking one of eight URL-hashed slots. Collisions can park workers while other slots are free.

Keep the existing limited round-robin selection. Dispatch from ready hosts using per-host in-flight counters capped at eight, waking waiters on completion. Preserve same-URL exclusion, cooldown and 429/503 classification (265–289,354–373). Better utilization may increase bursts. With skewed host queues and a simulated 429, measure idle worker time, per-host peak concurrency, requests after block and final classifications.

<a id="p34"></a>

## P3.4 · Reuse Store responses across fallback paths

[Store step 13](../PLAN.md#step-13) · 2 systems · P3, P5

Shared with artwork collection.

[`qualify/artwork.rs:425–439`](../../tools/catalog_packager/src/qualify/artwork.rs#L425) calls `fetch_for_game` ([`qualify/playstation_store.rs:738–825`](../../tools/catalog_packager/src/qualify/playstation_store.rs#L738)). The initial `fetch` excludes a repeated verified product (842–868), but shorter-title products have a separate checked set and a patch-derived SKU triggers another GET even if the same product page already failed a stricter title check.

Pass a byte-bounded per-lookup response cache through these paths keyed by exact Store URL and request variant. Reuse successful bodies, reapply each path's own title, alias, SKU and developer rules in order, and retain current error and 429 behavior. Each page can reach 8 MiB, so evict before growing unbounded across workers. Replay overlapping product candidates with an alias-only final match, an error and throttling. Compare request counts, selected metadata and peak heap.

<details>
<summary>File inventory · 8 primary files</summary>

**`tools/catalog_packager/src/qualify`**

[atlas.rs](../../tools/catalog_packager/src/qualify/atlas.rs) · [download_links.rs](../../tools/catalog_packager/src/qualify/download_links.rs) · [download_probes.rs](../../tools/catalog_packager/src/qualify/download_probes.rs) · [game_metadata.rs](../../tools/catalog_packager/src/qualify/game_metadata.rs) · [mod.rs](../../tools/catalog_packager/src/qualify/mod.rs) · [playstation_store.rs](../../tools/catalog_packager/src/qualify/playstation_store.rs) · [pspkg.rs](../../tools/catalog_packager/src/qualify/pspkg.rs) · [regions.rs](../../tools/catalog_packager/src/qualify/regions.rs)

</details>
