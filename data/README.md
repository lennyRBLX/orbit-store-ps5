# Compressed Protobuf catalogue

`games.pb.gz`, `release_locations.pb.gz`, `addons.pb.gz`, and
`franchises.pb.gz` are gzip compressed messages described by
[`proto/orbit_catalog.proto`](../proto/orbit_catalog.proto). `manifest.json`
records counts, source revisions, hashes of the compressed files, probe
outcomes, and fields unavailable from the sources. Artwork fields hold URLs
only. Theme colors are stored as `#RRGGBB` strings.

`Game.release_regions` records verified release markets from catalogue
metadata, PlayStation product IDs, regional storefronts, and exact title ID
matches in the OrbisPatches and ProsperoPatches databases. PlayStation CDN
artwork URLs also supply a region when their publisher code is recognized
and the URL contains the game's exact title ID. The codes are
`USA`, `EUR`, `JPN`, `ASIA`, `KOR`, `CHN`, and `WORLD`. An empty list
means unknown. `WORLD` requires explicit worldwide evidence.
`Game.playstation_store_countries` records the country codes confirmed by
PlayStation Store listings. Online builds refresh a bounded batch of regions
and save observations in `data/.cache/playstation-regions.json` for offline
builds. Run the packager with `--refresh-regions N` to check up to `N` more
regional storefronts and title IDs.

For a full rebuild, the Rust staging tool takes prepared Orbit records from `data/.cache/sources/`.
On a fresh checkout, supply the snapshot directory with `--orbit-sources DIR`. It expects
`orbit-v3.json.gz` through `orbit-v8.json.gz`, plus `orbit-{games,releases,addons,catalog}.json.gz`.
It refreshes Atlas, Pegasus and PSPKG game indexes with HTTP validators and checks
the Padrino revision. Atlas supplies PlayStation Store concept and product
IDs. The US Store supplies box art, background art, screenshots, release
dates, maturity labels, and aggregate player ratings.
When Atlas uses a shortened title, the packager checks compatible product
IDs from that listing and requires the official product page to confirm
the full catalogue title.
When Atlas has no matching Store page, the packager checks known PS4 and PS5
title IDs in the patch indexes for candidate product IDs. It verifies each
candidate against the official US product page and the catalogue title or an
alias. Verified product links for the game's title IDs are published in
`Game.playstation_store_url`.
The packager derives the theme color from the artwork and uses existing
developer data when a Store listing omits the developer. The packager prefers
Store box art, including Store covers already present in staged records. It
uses verified standard edition listings for NBA 2K27 and Marvel’s Wolverine,
with their cover and logo URLs available to offline builds. When Store box art
is unavailable, the packager favors existing cover art closest to square when
it can determine the dimensions. For `Game.key_art`, the
packager matches games against PlayStation’s public US game-page sitemap and
extracts the desktop source from each matched page’s hero picture. Store-backed
heroes use the official key-art role for the exact page title and a matching
catalogue title ID when available. Previously cached art remains available for
titles without a match. A gallery contains at least two images after removing
duplicates and any copy of the key art.
Reviewed artwork fills gaps on later builds and corrects known mismatches
when the catalogue still identifies the same game and edition.

The packager resolves optional title logos from PlayStation Store, Steam
Library, or SteamGridDB in that order. Set `STEAMGRIDDB_API_KEY` to enable
SteamGridDB lookups. Artwork and Store metadata share the existing cache
under `data/.cache/`. Pass `--offline` to reuse cached indexes and metadata.
After staging, pass `--refresh-covers` to `orbit-catalog-packager` to measure
cover dimensions and fill gaps. The pass checks catalogue and package art,
matching PlayStation Store and Atlas listings, and exact Libretro PlayStation
box art for eligible classics. It promotes a verified square or near-square
image and retains the prior cover as a fallback when it still matches the game.
An offline build reuses the cover measurements and verified URLs in
`data/.cache/square-covers.json`.
After staging, pass `--refresh-key-art` to `orbit-catalog-packager` to update
key art from public game pages while keeping the rest of the cached metadata.
Staging deduplicates games within each PlayStation platform in `.tmp/games/` and
groups franchises in `.tmp/collections/`. PS4 and PS5 releases retain their
platform-specific title IDs, release links, and package indexes when their
catalogue entries share a canonical game ID.
Games excludes reviewed multi-product bundles and combined provider listings.
When a listing contains links to verified individual PlayStation packages,
the packager keeps them with the corresponding games. Single-product remasters,
integrated compilations, and base-game editions with DLC remain eligible.
After grouping games, staging fills missing Metacritic and HowLongToBeat
records from versioned public snapshots. This also covers games supplied only
by third-party catalogues. Matches require an exact normalized title or known
alias and compatible release evidence. Metacritic scores can come from any
platform for the matched game. Ambiguous matches stay blank and existing provider records take
precedence. Enrichment uses the same PSPKG alias mapping as the packager.
The stage manifest records snapshot provenance and counts of added records.
On later restages, missing scores and playtimes are also carried forward from
the existing `data/games.pb.gz` archive before individual page lookups.
Verified cached game pages are matched against all staged games before the
ordered lookup pass, so a cached result is not lost when its game ID is absent
from `--insight-order`.
Packaging reads the page cache directly and embeds compatible newer scores and
playtimes in `games.pb.gz`. It preserves a higher-priority Metacritic platform
and keeps existing playtime categories when a newer result from the same page
omits them. The package manifest reports pages read, records refreshed, and
pages with data that could not be confidently matched to a published game.

The bulk inputs are the [March 2023 Metacritic export][metacritic-2023],
the [October 2025 Metacritic export][metacritic-2025], and the
[February 2025 HowLongToBeat export][hltb-2025]. Online staging downloads
and verifies missing inputs. Offline staging uses verified copies in
`data/.cache/sources/`. An unavailable snapshot is skipped with a diagnostic.

The Rust packager probes only
previously unseen download URLs, writes these four files, and verifies their
Protobuf round trips. On success, staging removes `.tmp/`. Source and probe
caches under `data/.cache/` are ignored by Git; they avoid refetching
unchanged data on later builds. A failed stage leaves `.tmp/` for inspection.

In `tools/catalog_packager/src/`, `collect/` acquires and parses provider
snapshots, `categorize/` owns title matching and record grouping, and
`qualify/` verifies source counts and resolves metadata evidence. Staging
qualifies Atlas dates before grouping games. The packager verifies the staged
PSPKG counts before matching their titles, then applies download and artwork
metadata before serializing the archives.

From this checkout:

```sh
cargo build --release --bins --manifest-path tools/catalog_packager/Cargo.toml
tools/catalog_packager/target/release/catalog-stage --root .
```

Pass `--stage-only` to prepare sources and stage games and collections without
writing Protobuf archives. The command leaves the JSON records in `.tmp/`.

### Incremental catalogue updates

```sh
tools/catalog_packager/target/release/catalog-stage update --root .
```

`data/manifest.json` records `lastCatalogueFetchDate` as a local calendar
date. Incremental updates use the four published Protobuf archives as their
baseline and fetch current provider indexes. To include optional legacy Orbit
snapshots, pass `--orbit-sources DIR`. Updates take entries added after the
saved date, using the catalogue
operator's time zone for timestamps. For undated entries, including PSPKG
indexes, the updater detects additions by comparing with the previous
published source snapshot. A feed without a previous snapshot establishes
its baseline on the first successful online run.

An update adds new games, release locations, package indexes, and add-ons to
the existing archives. Staged and verified cached Metacritic scores and HowLongToBeat estimates can
also refresh published games without new releases. New games go through the normal Metacritic,
HowLongToBeat, artwork, PlayStation Store metadata, and region lookups, and
join matching franchises. The update preserves published games and skips
duplicate locations. An online update saves yesterday's date, measured when
the fetch started, after packaging and saving the source snapshots. This
lets the next update pick up entries listed later on the same day.
`--offline` and `--stage-only` leave the fetch date in place.

### Additional score and playtime feeds

Use `--insight-feeds PATH` to fetch additional Metacritic and HowLongToBeat
exports during staging. Configure HTTPS endpoints or local exports that you
are authorized to use. The Rust fetcher refreshes configured feeds at build
time. Existing Orbit values and pinned
snapshot matches take precedence. The same title, platform, release-year,
and PSPKG alias checks apply to the additional rows.

Run `catalog-stage --stage-only --root . --insight-feeds path/to/feeds.json`
to test the configured feeds. Use `catalog-stage games --root . --insight-feeds
path/to/feeds.json` to update game records from an existing JSON stage.
Supply the same configuration when restaging. Keep the configuration and
local exports outside `.tmp/` because a full stage refresh replaces that directory.

The configuration is a JSON array with one entry per source.

```json
[
  {
    "provider": "metacritic",
    "location": "https://feeds.example.org/metacritic.json",
    "format": "json",
    "dataSource": "https://feeds.example.org/about",
    "bearerTokenEnv": "ORBIT_METACRITIC_FEED_TOKEN"
  },
  {
    "provider": "howLongToBeat",
    "location": "exports/playtimes.json",
    "format": "json",
    "dataSource": "https://feeds.example.org/about"
  }
]
```

Local paths are relative to the configuration file. If credentials are needed,
set the named environment variable. `dataSource` is an HTTPS attribution URL
for local and authenticated inputs. An anonymous HTTPS feed can use its own URL
for attribution. `license` and `snapshotAt` are optional. The stage manifest
records the response hash, source date, and whether it was downloaded or reused.
The output counts report additions from configured feeds separately.

Each JSON feed has a `games` array and can include a `snapshotAt` date in
`YYYY-MM-DD` format. Metacritic rows use `title`, `platform`, and `score`, with
optional `releaseYear` and `url`. Supply the named platform's Metascore on the
0–100 scale. HowLongToBeat rows use `id` (the game page's numeric ID),
`title`, `platforms`, and optional `releaseYear`, `mainMinutes`, `extrasMinutes`,
and `completionistMinutes`. Use `ps4` and `ps5` for PlayStation platforms.

For `format: "csv"`, Metacritic exports use `name` or `title`, `platform`,
`release_date`, `metascore`, and optional `url`. HowLongToBeat CSV exports use
`id`, `name`, `type`, `platform`, `release_date`, `main_story`, `main_plus_sides`,
and `completionist`. CSV playtimes are in hours, and multiple platforms are
comma-separated in the `platform` field. `format: "zip"` accepts the same
archive layouts as the pinned inputs above.

HTTPS sources are cached under `data/.cache/insight-feeds/`. The fetcher
revalidates them with HTTP validators when available. If a refresh fails, the
last verified response can be reused. `--offline` uses the cache and local
exports. Temporarily unavailable feeds with no cache are reported and skipped.

### Individual game lookups

Pass `--insight-lookups PATH` when you have permission to automate requests to
the selected providers. This pass runs after the existing values, pinned
snapshots, and configured exports have filled what they can. It looks up
missing Metacritic scores using catalogue titles and aliases. HowLongToBeat
lookups use page IDs from matched snapshots or exports, verified mappings for
titles newer than the snapshots, or explicit mappings in the lookup settings.
An exact snapshot title can also supply a candidate ID when the snapshot
omits platforms. The game page must confirm the match and supply a usable
estimate. Explicit mappings take precedence. A configured title-search service
can discover new page IDs when those sources have no usable estimate.
Metacritic prefers scores for the game's PlayStation platforms, with PS5
first, then PS4. PC is the next choice, and scores from any other platform
can fill a gap when the Metacritic listing is verified for the game.
The score retains its original platform. A platform marked `tbd` supplies
no score, so the lookup continues to the next scored platform.
Each provider is skipped for games that already have its metadata.
Unmatched sequel titles also try equivalent Arabic and Roman numerals from
2/II through 10/X. HowLongToBeat can use a page ID from a matching snapshot
under either spelling. When no matched page ID or estimate is found, it searches
snapshot titles and catalogue aliases with punctuation removed, trying the
game's PlayStation platform first and then PC. It checks the fetched page's
title before saving a game-wide playtime. A trailing PS4/PS5 title suffix
is also removed for a second Metacritic or HowLongToBeat lookup when the first
lookup has no usable result.
If a title contains `Remastered`, an unsuccessful lookup also retries without
that word; titles with both a platform suffix and `Remastered` try both removals.
HowLongToBeat also tries the title without a trailing `The Game`. A shorter
listing must agree with the catalogue's release year within one year, list PC
or a compatible PlayStation platform, and have no competing catalogue match.

```json
{
  "providers": ["metacritic", "howLongToBeat"],
  "requestLimit": 200,
  "howLongToBeatIds": {},
  "howLongToBeatSearch": {
    "url": "https://search.example.org/howlongtobeat",
    "bearerTokenEnv": "HLTB_SEARCH_TOKEN"
  }
}
```

`howLongToBeatSearch` is optional. Supply an HTTPS search service you are
authorized to use. Staging queries it with a `q` parameter containing the
full catalogue title, before retrying a shortened title. Omit
`bearerTokenEnv` for services that do not require a token. The response can
use the same `{"games":[...]}` shape as a HowLongToBeat JSON feed or a
`{"items":[...]}` list with `id`, `name`, `platforms`, and
`release_year` fields. Search results supply candidate IDs only. The enricher
requires one compatible ID and verifies the title, platform, and release
year on its HowLongToBeat game page before saving estimates. Searches share
the HowLongToBeat request budget and reuse cached responses in offline runs.

The HowLongToBeat-only profile uses `https://howlongtobeat.com/api/search/site`.
It sends a JSON POST with the title split into search terms, requests the first
20 results, and reads candidate IDs, titles, platforms, and release years from
`data`. It reads the `x-auth-token` header value from `HLTB_SEARCH_TOKEN`.
Search results still require verification on the candidate's game page.

Once authorized, run the following from the repository root to use a temporary
token from `~/Downloads/howlongtobeat.com.har`. The token is scoped to this run.

```sh
(
  HLTB_SEARCH_TOKEN="$(python3 - "$HOME/Downloads/howlongtobeat.com.har" <<'PY'
import json
import sys

with open(sys.argv[1]) as capture:
    entries = json.load(capture)["log"]["entries"]
for entry in sorted(entries, key=lambda item: item["startedDateTime"], reverse=True):
    request = entry["request"]
    if (request["method"] == "POST"
            and request["url"] == "https://howlongtobeat.com/api/search/site"
            and entry["response"]["status"] == 200):
        for header in request["headers"]:
            if header["name"].lower() == "x-auth-token" and header["value"].strip():
                print(header["value"])
                sys.exit(0)
sys.exit("No x-auth-token found on a successful HowLongToBeat search in the HAR")
PY
  )" || exit 1
  export HLTB_SEARCH_TOKEN
  cargo run --release --manifest-path tools/catalog_packager/Cargo.toml \
    --bin catalog-stage -- games --root . \
    --insight-lookups tools/catalog_packager/lookups/howlongtobeat.json \
    --insight-order data/enrichment-ids.txt
)
```

A captured token may expire. If the API rejects it, the tool reports the HTTP
status and uses any cached search results for the rest of the run. Supply a
current authorized token for a later run. The `games` command reads the existing
staging sources and writes its results to the staged JSON. Custom search
services can still use `urlEnv` in place of `url` and `bearerTokenEnv` for
bearer authentication.

The request limit defaults to 200 per provider per run. The staging manifest
reports lookup attempts skipped because the provider reached its limit.
With Metacritic enabled, the default lookup order puts released games that
still need a score first, starting with the most recent release dates.
Lookups are cached under `data/.cache/insight-pages/`. The cache refreshes
after 30 days for games with data, one day for Metacritic listings awaiting
their first score, and seven days for missing pages or playtime estimates.
`--offline` uses cached results. The manifest reports eligible games,
requests, cache hits, errors, and additions by provider.

Pass `--insight-order PATH` with `--insight-lookups PATH` to process only the
listed staged game IDs, in file order (one ID per line). Merged and renamed IDs
resolve to their current staged owner. This lets a saved ID list control the
lookup sequence and resume with the same cache. On `update`, an explicit list
can include already-published games with no new releases.
Each queued game's new results are saved as its lookup finishes. The tool
removes its ID only when both providers have supplied usable data. The stage
pass also prunes any complete records after saving all games.
Packaging prunes `data/enrichment-ids.txt` for merged aliases. An ID remains
until its staged or packaged game has both a Metacritic score and a valid
HowLongToBeat estimate. Merged aliases follow their canonical game's status.
Run `cargo run --release --manifest-path tools/catalog_packager/Cargo.toml --bin catalog-enrichment-ids -- --root .`
from the repository root after staging to regenerate the ignored
`data/enrichment-ids.txt` list. The generator uses the current staging and
packaging rules to list each publishable game once. It checks staged metadata,
compatible published records, and verified cached pages for both providers.
The list starts with released games missing a Metascore, newest first. A known
Metascore or normalized PlayStation rating breaks date ties and orders the
remaining games.

Run `catalog-stage --stage-only --root . --insight-lookups path/to/lookups.json`
to test the pass in JSON staging. Supply the same option to the catalogue
build to enable it there. Keep the configuration outside `.tmp/`.
See the [Metacritic terms](https://www.fandom.com/terms-of-service-pp1) and
[HowLongToBeat terms](https://www.ziffdavis.com/terms-of-use/).

### Published catalogues

The ELF requests `data/manifest.json` on startup. For each new revision it
downloads all four archives and verifies their compressed sizes and SHA-256
hashes before switching catalogues. The last verified revision supports offline
browsing. Publish the manifest and all four archives together in the same Git
revision. The payload build only needs the schema contract.

From the companion `orbit-source` checkout, `cargo xtask build payload` builds
`build/orbit_store.elf`. To test the host runtime against these exact archives,
run the following with the two checkouts side by side. The test serves the
archives and a download fixture over loopback.

```sh
gmake build/orbit-test
ORBIT_CATALOG_DATA=../orbit-store/data ORBIT_TEST_HOST_BINARY="$PWD/build/orbit-test" \
  cargo xtask test catalog protobuf_real_http
```

To also check public artwork and game versions, build the desktop service with
`gmake host` and add `ORBIT_TEST_PUBLIC_GAME=astro-s-playroom` to the test
environment. The ordinary download check always uses the local fixture.

Run `gmake safari` from the companion checkout to open the actual Orbit Store
in Safari at `http://127.0.0.1:34177/`. The desktop runtime serves the bundled
HTML, assets and API on loopback and verifies the archives in this checkout's
`data` directory. Press Ctrl-C to stop it. Set `ORBIT_CATALOG_DATA` to use a
different archive directory, `SAFARI_PORT` to use a different port, or
`SAFARI_NO_OPEN=1` to start the preview without opening a browser.

The public PSPKG PS4 and PS5 lists contribute game titles and package-index
page URLs to `games.pb.gz`. The builder does not fetch PSPKG download pages or
package their download links; the app's Fetch PSPKG action resolves those live.
Other providers sometimes rate-limit or omit file metadata; those fields remain
unset rather than being guessed. Metacritic and completion hours are frozen
at catalogue build time, with snapshot or check dates when known.

To rebuild individual staging outputs from prepared source snapshots, run `catalog-stage games --root .` followed by `catalog-stage collections --root .` from the release binaries directory or with that directory on your PATH.

[metacritic-2023]: https://www.kaggle.com/datasets/sinaghafouri/video-games-on-metacriticcom/versions/2
[metacritic-2025]: https://github.com/StadynR/metacritic-reviews-dataset/blob/ab86cd5be4bce45daf16d4207f064e7be5f8788f/metacritic_dataset_raw.csv
[hltb-2025]: https://www.kaggle.com/datasets/zaireali/howlongtobeat-games-scraper-2162025/versions/1
