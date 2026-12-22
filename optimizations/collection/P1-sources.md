# P1 · Source staging and validators

[System index](../README.md) · [Plan](../PLAN.md) · [Host profile](../PROFILE.md)

Static review. Paths start at `tools/catalog_packager/src/`. Validation below is proposed.

<a id="p11"></a>

## P1.1 · Bound index reads before buffering

[Store step 06](../PLAN.md#step-06) · 1 system · P1

[`collect/sources.rs:155–185`](../../tools/catalog_packager/src/collect/sources.rs#L155) (`fetch_index`) checks advertised length but calls `response.bytes()` before checking actual length. A chunked response can exceed the 12,000,000-byte limit in memory. JSON validation builds and discards an entire Value tree.

Read through `take(12_000_001)`, reject overflow or empty input, then validate JSON with a consuming visitor that checks the same numeric, nesting and trailing-input rules. Keep the existing parser until parity is proven. Preserve HTML checks and commit validators only after a successful write. Compare peak heap and consumed bytes with missing-length, exact-limit, over-limit and malformed fixtures. Early overflow rejection may forfeit socket reuse.

<a id="p12"></a>

## P1.2 · Skip unchanged index rewrites

[Store step 07](../PLAN.md#step-07) · 1 system · P1

`prepare_sources` already shares a client ([`collect/sources.rs:284–307`](../../tools/catalog_packager/src/collect/sources.rs#L284)) and `fetch_index` uses validators (128–145). Offline and 304 hits still inflate a full Vec solely to check integrity (`copy_cache`, 110–116 and [`io.rs:35–38`](../../tools/catalog_packager/src/io.rs#L35)), copy to stage, then copy back through a temporary file (`persist`, 70–108).

Stream the integrity check to a sink and track unchanged immutable index names under the stage lock. Skip only their cache writeback if still unchanged. Keep the stage copy, independent baseline initialization and online promotion, and all generated or mutable outputs. This adds bookkeeping. Count bytes written and peak heap across offline, 304 and changed runs. Compare baseline hashes and require corrupt gzip to fail before publication.

### Working tree follow-up

The update path changed during review. The local `bin/catalog-stage.rs` now allows updates without legacy snapshots. `collect/sources.rs` marks this case with `published-baseline`, and `collect/snapshots.rs` plus `collect/update.rs` skip missing legacy inputs. Preserve that distinction in P1.2. Never suppress the marker or provider index refresh. Compare full build, published-only update and explicit legacy update separately. The local Padrino parser also accepts a trailing comma. Keep its JavaScript array handling separate from the strict JSON index reader in P1.1.

<details>
<summary>File inventory · 9 primary files</summary>

**`tools/catalog_packager/src`**

[io.rs](../../tools/catalog_packager/src/io.rs)

**`tools/catalog_packager/src/bin`**

[catalog-stage.rs](../../tools/catalog_packager/src/bin/catalog-stage.rs)

**`tools/catalog_packager/src/collect`**

[mod.rs](../../tools/catalog_packager/src/collect/mod.rs) · [padrino.rs](../../tools/catalog_packager/src/collect/padrino.rs) · [pspkg.rs](../../tools/catalog_packager/src/collect/pspkg.rs) · [snapshots.rs](../../tools/catalog_packager/src/collect/snapshots.rs) · [sources.rs](../../tools/catalog_packager/src/collect/sources.rs) · [staged.rs](../../tools/catalog_packager/src/collect/staged.rs) · [update.rs](../../tools/catalog_packager/src/collect/update.rs)

</details>
