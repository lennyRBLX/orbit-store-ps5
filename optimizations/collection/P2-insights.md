# P2 · Insight feeds and matching

[System index](../README.md) · [Plan](../PLAN.md) · [Host profile](../PROFILE.md)

Static review. Paths start at `tools/catalog_packager/src/`. Validation below is proposed.

<a id="p21"></a>

## P2.1 · Reuse a playtime page across matching attempts

[Store step 08](../PLAN.md#step-08) · 1 system · P2

[`categorize/insights.rs:2473–2504`](../../tools/catalog_packager/src/categorize/insights.rs#L2473) deduplicates searches by query and attempts by (ID, key, discovery evidence). Different evidence for one ID can still call `lookup` twice. [`collect/insight_pages.rs:443–492,589–615`](../../tools/catalog_packager/src/collect/insight_pages.rs#L443) shares a client and checks freshness but rereads disk each time. Failed or stale lookups may spend another request and pacing interval.

Memoize raw page outcomes per candidate loop by ID, including unavailable outcomes for that loop only. Reevaluate the matching rules for every distinct evidence tuple. Count reuse separately from real requests and keep provider pauses, limits and error propagation. A transient failure waits until a later loop to retry. Replay direct and search-derived candidates sharing an ID with fresh, failed and stale responses. Count reads and requests per ID and compare selected records.

<a id="p22"></a>

## P2.2 · Decode cached pages directly

[Store step 08](../PLAN.md#step-08) · 1 system · P2

Both the directory scan ([`categorize/insights.rs:1480–1511`](../../tools/catalog_packager/src/categorize/insights.rs#L1480)) and `lookup` ([`collect/insight_pages.rs:468–470`](../../tools/catalog_packager/src/collect/insight_pages.rs#L468)) build a JSON Value before converting to PageResult. Use one typed slice decoder for both. Keep the scan's path-specific errors and filename/identity checks, and the lookup's recoverable miss. Direct decoding can reject duplicate fields previously collapsed by Value. Check duplicate keys and legacy rows before switching. Measure allocations and elapsed time for a fixed cache corpus and compare coverage totals.

<details>
<summary>File inventory · 6 primary files</summary>

**`tools/catalog_packager/lookups`**

[howlongtobeat.json](../../tools/catalog_packager/lookups/howlongtobeat.json)

**`tools/catalog_packager/src/categorize`**

[insights.rs](../../tools/catalog_packager/src/categorize/insights.rs)

**`tools/catalog_packager/src/collect`**

[insight_feeds.rs](../../tools/catalog_packager/src/collect/insight_feeds.rs) · [insight_page_data.rs](../../tools/catalog_packager/src/collect/insight_page_data.rs) · [insight_pages.rs](../../tools/catalog_packager/src/collect/insight_pages.rs) · [insights.rs](../../tools/catalog_packager/src/collect/insights.rs)

</details>
