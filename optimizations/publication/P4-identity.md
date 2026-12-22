# P4 · Title identity, bundles and enrichment queue

[System index](../README.md) · [Plan](../PLAN.md) · [Host profile](../PROFILE.md)

Static review. Paths start at `tools/catalog_packager/src/`. Validation below is proposed.

<a id="p41"></a>

## P4.1 · Record completion when saving staged games

[Store step 09](../PLAN.md#step-09) · 1 system · P4

[`categorize/games.rs:1122–1125`](../../tools/catalog_packager/src/categorize/games.rs#L1122) saves every game. After manifest save, `stage_with_sources` ([`categorize/mod.rs:160–165`](../../tools/catalog_packager/src/categorize/mod.rs#L160)) calls `prune_staged_completed` ([`enrichment_ids.rs:221–233`](../../tools/catalog_packager/src/enrichment_ids.rs#L221)), which stats and reparses a file per valid queued ID that exists.

Return a set of IDs with both provider records from successful saves. After manifest success, filter the queue against the set under the existing lock. Preserve exact filename checks, unknown IDs and ordering. This trades ID memory for file opens and no longer independently verifies staged bytes, so retain validation where files may be externally modified. Compare opens and queue bytes with partial, complete, missing and invalid IDs and an interrupted manifest write.

<a id="p42"></a>

## P4.2 · Batch completed owner removals

[Store step 12](../PLAN.md#step-12) · 2 systems · P2, P4

Separate from the final pass in P4.1.

[`categorize/insights.rs:2559–2574`](../../tools/catalog_packager/src/categorize/insights.rs#L2559) saves a completed owner before calling `remove_completed_ids`. [`enrichment_ids.rs:199–218,236–238`](../../tools/catalog_packager/src/enrichment_ids.rs#L199) rereads and filters the whole remaining queue per completion and rewrites it whenever IDs match.

Accumulate saved owner and alias IDs in a set and compact the queue once per checkpoint and on normal exit, preserving line order and counts. If per-owner durability is required, append acknowledged IDs to a replayable journal before batching. Otherwise a crash can leave already saved work queued again. Compare queue reads, bytes rewritten and resumed output after a failure between record save and compaction.

<details>
<summary>File inventory · 13 primary files</summary>

**`tools/catalog_packager/src`**

[enrichment_ids.rs](../../tools/catalog_packager/src/enrichment_ids.rs) · [reviewed-game-bundles.tsv](../../tools/catalog_packager/src/reviewed-game-bundles.tsv) · [reviewed-game-exclusions.tsv](../../tools/catalog_packager/src/reviewed-game-exclusions.tsv) · [reviewed_bundles.rs](../../tools/catalog_packager/src/reviewed_bundles.rs)

**`tools/catalog_packager/src/bin`**

[catalog-enrichment-ids.rs](../../tools/catalog_packager/src/bin/catalog-enrichment-ids.rs)

**`tools/catalog_packager/src/categorize`**

[addons.rs](../../tools/catalog_packager/src/categorize/addons.rs) · [catalogue-aliases.tsv](../../tools/catalog_packager/src/categorize/catalogue-aliases.tsv) · [collections.rs](../../tools/catalog_packager/src/categorize/collections.rs) · [games.rs](../../tools/catalog_packager/src/categorize/games.rs) · [matcher.rs](../../tools/catalog_packager/src/categorize/matcher.rs) · [mod.rs](../../tools/catalog_packager/src/categorize/mod.rs) · [reviewed-game-titles.tsv](../../tools/catalog_packager/src/categorize/reviewed-game-titles.tsv) · [titles.rs](../../tools/catalog_packager/src/categorize/titles.rs)

</details>
