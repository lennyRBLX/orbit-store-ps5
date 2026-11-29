# Compressed Protobuf catalogue

`games.pb.gz`, `release_locations.pb.gz`, `addons.pb.gz`, and
`franchises.pb.gz` are gzip compressed messages described by
[`proto/orbit_catalog.proto`](../proto/orbit_catalog.proto). `manifest.json`
records counts, source revisions, hashes of the compressed files, probe
outcomes, and fields unavailable from the sources. Icon and thumbnail fields
hold URLs only.

The Rust staging tool takes prepared Orbit records from `data/.cache/sources/`.
On a fresh checkout, supply the snapshot directory with `--orbit-sources DIR`. It expects
`orbit-v3.json.gz` through `orbit-v8.json.gz`, plus `orbit-{games,releases,addons,catalog}.json.gz`.
It refreshes Atlas, Pegasus and PSPKG game indexes with HTTP validators and checks
the Padrino revision. Pass `--offline` to use cached provider indexes.
Staging deduplicates games in `.tmp/games/` and groups franchises in `.tmp/collections/`. The Rust packager probes only
previously unseen download URLs, writes these four files, and verifies their
Protobuf round trips. On success, staging removes `.tmp/`. Source and probe
caches under `data/.cache/` are ignored by Git; they avoid refetching
unchanged data on later builds. A failed stage leaves `.tmp/` for inspection.

From this checkout:

```sh
cargo build --release --bins --manifest-path tools/catalog_packager/Cargo.toml
tools/catalog_packager/target/release/catalog-stage --root .
```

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

The public PSPKG PS4 and PS5 lists contribute game titles and package-index
page URLs to `games.pb.gz`. The builder does not fetch PSPKG download pages or
package their download links; the app's Fetch PSPKG action resolves those live.
Other providers sometimes rate-limit or omit file metadata; those fields remain
unset rather than being guessed. Metacritic and completion hours are frozen
from available source metadata, with check dates when known.

To rebuild individual staging outputs from prepared source snapshots, run `catalog-stage games --root .` followed by `catalog-stage collections --root .` from the release binaries directory or with that directory on your PATH.
