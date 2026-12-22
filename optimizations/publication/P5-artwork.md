# P5 · Artwork, covers and key art

[System index](../README.md) · [Plan](../PLAN.md) · [Host profile](../PROFILE.md)

Static review. Paths start at `tools/catalog_packager/src/`. Validation below is proposed.

<a id="p51"></a>

## P5.1 · Check freshness before requesting the sitemap

[Store step 04](../PLAN.md#step-04) · 1 system · P5

[`qualify/playstation_game_pages.rs:153–195`](../../tools/catalog_packager/src/qualify/playstation_game_pages.rs#L153) (`collect`) returns immediately offline, but online builds a client and fetches the sitemap even when every requested name has fresh key art. Factor the existing checked-hero, URL and age predicate into a helper. Before building the client, return if no requested name needs checking. Use the same helper when grouping sitemap matches. This adds a short scan on cold runs. Verify zero requests with empty or entirely fresh names, and unchanged jobs for expired, missing or unchecked rows and sitemap failure.

<a id="p52"></a>

## P5.2 · Reuse public artwork connections across phases

[Store step 04](../PLAN.md#step-04) · 1 system · P5

[`qualify/artwork.rs:640–653,773`](../../tools/catalog_packager/src/qualify/artwork.rs#L640) sequences game pages, title artwork and covers. Each phase builds a separate no-redirect client ([`playstation_game_pages.rs:169–173`](../../tools/catalog_packager/src/qualify/playstation_game_pages.rs#L169), [`artwork.rs:405–409`](../../tools/catalog_packager/src/qualify/artwork.rs#L405), [`covers.rs:321–325`](../../tools/catalog_packager/src/qualify/covers.rs#L321), all under `qualify/`). Workers already share clients within phases. The cover phase even constructs one for cached-only selection when distances exist.

Pass a lazy shared client through compatible public requests with per-request timeouts (15, 10 and 8 seconds respectively) and original user agents. Keep authenticated headers request-local and isolate incompatible policy. Pool reuse depends on common origins, response completion and idle time. Measure accepted connections and handshake count with a local keep-alive server serving overlapping origins. Check offline construction count, redirects and header isolation.

<a id="p53"></a>

## P5.3 · Coalesce identical dimension checks

[Store step 14](../PLAN.md#step-14) · 2 systems · P3, P5

Distinct from P3.4, which concerns Store HTML.

[`qualify/artwork.rs:477–492`](../../tools/catalog_packager/src/qualify/artwork.rs#L477) caches distances per title. [`qualify/covers.rs:458–480,507–529`](../../tools/catalog_packager/src/qualify/covers.rs#L458) deduplicates by asset key within its own batch but calls `cover_distance` again for Store icons. Each miss can start another image GET and buffer up to 256 KiB ([`qualify/playstation_store.rs:627–644,658–680`](../../tools/catalog_packager/src/qualify/playstation_store.rs#L627)).

Share in-flight checks and successful distances across both phases for identical effective URLs and compatible request policies. Keep resizing queries distinct and retain each cache's existing key semantics. Never persist failure as a valid measurement. This adds synchronization and a per-run map. Replay repeated icons, query variants and failed reads. Compare GETs per URL and final cover order including ties.

<details>
<summary>File inventory · 6 primary files</summary>

**`tools/catalog_packager/src/qualify`**

[artwork.rs](../../tools/catalog_packager/src/qualify/artwork.rs) · [covers.rs](../../tools/catalog_packager/src/qualify/covers.rs) · [playstation_game_pages.rs](../../tools/catalog_packager/src/qualify/playstation_game_pages.rs) · [reviewed-artwork.tsv](../../tools/catalog_packager/src/qualify/reviewed-artwork.tsv) · [reviewed-covers.tsv](../../tools/catalog_packager/src/qualify/reviewed-covers.tsv) · [reviewed_artwork.rs](../../tools/catalog_packager/src/qualify/reviewed_artwork.rs)

</details>
