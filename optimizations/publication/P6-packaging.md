# P6 · Protobuf publication and updates

[System index](../README.md) · [Plan](../PLAN.md) · [Host profile](../PROFILE.md)

Static review. Paths start at `tools/catalog_packager/src/`. Validation below is proposed.

<a id="p61"></a>

## P6.1 · Shorten archive buffer lifetimes

[Store step 01](../PLAN.md#step-01) · 1 system · P6

[`package.rs:71–82,602–607`](../../tools/catalog_packager/src/package.rs#L71) (`stage_archive`) holds a complete encoded message while compressing to memory. Compressed bytes remain live through disk reread, inflation and decoding solely for length and digest. Archives already stage sequentially.

Calculate length and digest after writing and drop compressed bytes before verifying. If compression still sets the memory peak, gzip the encoded slice to a buffered temporary file through a counting and hashing writer, handling partial writes, finish and flush errors. Keep disk round-trip equality and the rename boundary (701–704). Compare peak resident memory, compressed bytes and manifest digests with fixed input, plus short writes and corrupt temporary files.

<a id="p62"></a>

## P6.2 · Cache normalized sort keys

[Store step 02](../PLAN.md#step-02) · 1 system · P6

`write_catalog` ([`package.rs:465–468`](../../tools/catalog_packager/src/package.rs#L465)) allocates two lowercased titles per comparison. Cache one Unicode lowercase key per game and sort indices using the original ID as the secondary key, then permute once. This uses extra live key and index memory. Preserve stable ties. Compare allocation count, sort time and exact ID order on multilingual and repeated titles.

<a id="p63"></a>

## P6.3 · Consolidate manifest counts

[Store step 03](../PLAN.md#step-03) · 1 system · P6

[`package.rs:612–640,659–682`](../../tools/catalog_packager/src/package.rs#L612) traverses release groups for link totals and four missing-field counts, then scans games separately for index totals and each coverage field. Use one accumulator per collection in `write_catalog`, counting each missing field independently. Keep add-ons separate. More counters are live together, so measure CPU time and compare every manifest count on empty and partially populated packages.

<a id="p64"></a>

## P6.4 · Move previous games into the update map

[Store step 11](../PLAN.md#step-11) · 2 systems · P5, P6

[`package.rs:243–255`](../../tools/catalog_packager/src/package.rs#L243) deep-clones every previous game into the incremental update map. The archive remains necessary for filtering and insight restoration (267–298). Its later artwork use (453–465) needs only ID and cover fields ([`qualify/artwork.rs:745–771`](../../tools/catalog_packager/src/qualify/artwork.rs#L745)).

After restoration and before `published_games_by_source`, project a compact immutable cover map, then move the old games into the update map. Keep pre-edit artwork values, ID conflict order and the full-build fallback. The projection duplicates cover strings but avoids copying nested game metadata. The [allocation replay](../PROFILE.md) measured 154,750 calls and 15,638,212 cumulative requested bytes for the existing map construction. Compare peak heap and output for retained games, removed bundles and restored fallback art with refresh on and off.

<details>
<summary>File inventory · 7 primary files</summary>

**`proto`**

[orbit_catalog.proto](../../proto/orbit_catalog.proto)

**`tools/catalog_packager`**

[Cargo.toml](../../tools/catalog_packager/Cargo.toml)

**`tools/catalog_packager/src`**

[lib.rs](../../tools/catalog_packager/src/lib.rs) · [main.rs](../../tools/catalog_packager/src/main.rs) · [package.rs](../../tools/catalog_packager/src/package.rs) · [published.rs](../../tools/catalog_packager/src/published.rs) · [schema.rs](../../tools/catalog_packager/src/schema.rs)

</details>
