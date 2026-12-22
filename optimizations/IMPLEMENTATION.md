# Publisher implementation and host checks

[Numbered plan](PLAN.md) · [Original measurements](PROFILE.md)

The comparison used the working tree at the start of implementation, including the existing baseline edits. The offline driver used temporary output files, a fixed catalogue, local page captures and loopback responses. No staging artifacts were published. Allocation counters measure the named operations, not process RSS.

## Single-system changes

| Steps | Local observation |
|---|---|
| 01 | Dropping compressed staging buffers before verification lowered peak live bytes from 28,580,513 to 24,384,992 for games and from 44,176,017 to 42,078,288 for release locations. Same-toolchain byte and decode checks passed. Failed staging preserved the prior files. |
| 02 | Sorting 6,456 shuffled games lowered lowercase conversions from 176,466 to 6,456 and requested bytes from 7,290,402 to 336,281. Already sorted input fell from 4,132,949 to 336,281 bytes. The ID order matched. |
| 03 | Coverage, missing fields and link counts agreed for the full, sparse and empty inputs. |
| 04 | Fresh names needed no client. Three compatible HTTP phases shared one accepted loopback socket with request-specific headers. |
| 05 | Moving large Store sections into the parser lowered peak live bytes in the large fixture from 7,867,295 to 4,211,759. |
| 06–07 | The index reader stopped at 12,000,001 bytes on overflow. Verified 304 and offline gzip hits preserved existing files. The gzip validation peak fell from 8,468,932 to 80,392 bytes. Corrupt input failed. |
| 08 | Across 205 retained page results, total requested bytes fell from 721,955 to 295,542. Peak live bytes fell from 149,981 to 130,505 after trimming excess row capacity and sizing platform lists from decoded names. Candidate reuse and duplicate-field checks passed. |
| 09–10 | Record completed pairs while staging and filter after manifest success. A local 1,000-row probe used 32 journal writes. Host caps, blocked hosts, torn journal recovery and write-failure cancellation passed. |

The first batch passed all 92 existing host tests. These observations do not establish public-provider latency or throughput.

## Two-system changes

| Step | Local observation |
|---|---|
| 11 | The 6,456-game update map matched the previous result. Moving rows after projecting cover ownership reduced requested bytes from 15,966,104 to 11,055,793, allocation calls from 157,633 to 21,034 and extra peak live bytes from 15,966,104 to 9,007,249. |
| 12 | The 95-owner fixture acknowledged 190 IDs. Two 32-owner checkpoints wrote 1,631 queue bytes. On restart the remaining 31 owners replayed from the journal and unknown IDs stayed in order. |
| 13 | Exact, shortened and alias fallback candidates used one Store request. HTTP 429 and 500 responses were retried independently. |
| 14 | Twelve concurrent dimension checks and a later phase shared one load. Resized query variants remained distinct and a failed load retried. |

The two-system offline batch passed all 92 host tests again. After the final capacity adjustment, all 41 affected insight tests passed. Both publisher binaries built. The local driver used isolated baseline and output directories, so previously generated store data was left in place.

## Consumer compatibility

The [source integration run](../../orbit-source/optimizations/IMPLEMENTATION.md#integration-checks) read the existing four archives and manifest through a sandboxed loopback fixture. At revision `1797964726`, the host accepted 6,456 games, 1,770 add-ons and 283 franchises. The reader excludes auxiliary product codes from artwork and platform identity. The prior working tree's data patch was byte-identical after verification.

### Community Fork .14 release check

The previous .13 reader rejected the full catalogue when a game also listed an auxiliary product code. The packager now limits published PlayStation title IDs to CUSA or PPSA and five digits. The release snapshot removes only `MWIV00001` and `BREW05001` from that field. A decoded comparison confirmed the remaining game fields and order were identical. The other three archives are unchanged. The original staged catalogue remains in commit `94be2be`.

The original .13 reader and the rebuilt .14 host both accepted all 7,143 game rows and 1,770 add-ons. The host also completed the private download fixture. All 92 publisher tests passed after this change.
