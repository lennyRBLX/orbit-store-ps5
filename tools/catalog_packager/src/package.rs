use crate::{
    Result,
    categorize::{
        addon_types, apply_cached_pages_for_package, apply_staged_insights,
        clear_mismatched_provider_records, correct_catalogue_title, explicit_release_addon_types,
        is_pspkg_game, match_pspkg_entries, restore_packaged,
    },
    collect::{
        pspkg::PspkgEntry,
        staged::{self, game_id, releases, string, strings},
        update::{FETCH_DATE, UpdateSelection, saved_fetch_date},
    },
    enrichment_ids::{canonical_insight_owners, prune_completed},
    io::{gzip, read_gzip, read_json, sha256_hex},
    now_unix,
    published::{self, Locations, index_key, location_key},
    qualify::{
        artwork,
        download_links::{link_info, qualify_links, url},
        game_metadata::{
            display_title, game_message, inherit_canonical_insights, merge_game_metadata, title_ids,
        },
        regions, title_platform, verified_indexes,
    },
    schema::{
        AddonLocationGroup, AddonsPackage, DownloadLinkInfo, FranchiseGroup, FranchisesPackage,
        Game, GamesPackage, PackageHeader, PackageIndexKey, PackageIndexKind,
        PlayStationPackageIndex, ReleaseLocationGroup, ReleaseLocationsPackage,
    },
};
use prost::Message;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
};

type DerivedAddonGroups =
    BTreeMap<(String, String, String), (Vec<i32>, BTreeMap<String, DownloadLinkInfo>)>;

const EXCLUDED_GAME_TITLE: &str = "Fortnite";
const ARCHIVES: [&str; 4] = [
    "games.pb.gz",
    "release_locations.pb.gz",
    "addons.pb.gz",
    "franchises.pb.gz",
];

#[derive(Default)]
pub struct Options {
    pub root: PathBuf,
    pub fetch_html: bool,
    pub fetch_artwork: bool,
    pub refresh_key_art: bool,
    pub refresh_covers: bool,
    pub region_request_limit: Option<usize>,
    pub retry_failed: bool,
    pub probe_limit: Option<usize>,
    pub workers: usize,
}

#[derive(Default)]
struct LinkCounts {
    total: usize,
    missing_sizes: usize,
    missing_names: usize,
    missing_versions: usize,
    missing_extensions: usize,
}

#[derive(Default)]
struct GameCoverage {
    indexes: usize,
    regions: usize,
    countries: usize,
    scores: usize,
    hours: usize,
    icons: usize,
    logos: usize,
    previews: usize,
    key_art: usize,
    backgrounds: usize,
    colors: usize,
    developers: usize,
    labels: usize,
    ratings: usize,
}

fn package_key(kind: PackageIndexKind, id: String, platform: String) -> PackageIndexKey {
    PackageIndexKey {
        kind: kind as i32,
        index_id: id,
        platform,
    }
}

fn stage_archive<M: Message + Default + PartialEq>(
    path: &Path,
    message: &M,
) -> Result<(usize, String)> {
    let compressed = gzip(&message.encode_to_vec())?;
    let temp = path.with_extension("tmp");
    fs::write(&temp, &compressed)?;
    let info = (compressed.len(), sha256_hex(&compressed));
    drop(compressed);
    if M::decode(read_gzip(&temp)?.as_slice())? != *message {
        return Err(format!("Protobuf round-trip changed {}", path.display()).into());
    }
    Ok(info)
}

fn prepare_games(games: &mut [Game]) {
    let mut order: Vec<_> = games
        .iter_mut()
        .enumerate()
        .map(|(i, game)| {
            // Source records can also contain homebrew product codes. Older
            // clients reject the entire archive if one appears in this field.
            game.playstation_title_ids
                .retain(|id| title_platform(id).is_some());
            (game.title.to_lowercase(), i)
        })
        .collect();
    order.sort_unstable_by(|(a, i), (b, j)| {
        a.cmp(b)
            .then_with(|| games[*i].orbit_id.cmp(&games[*j].orbit_id))
            .then_with(|| i.cmp(j))
    });
    // Apply each cycle once. Mark finished positions with their own index.
    for start in 0..order.len() {
        let mut pos = start;
        while order[pos].1 != start {
            let next = order[pos].1;
            games.swap(pos, next);
            order[pos].1 = pos;
            pos = next;
        }
        order[pos].1 = pos;
    }
}

pub(crate) fn filter_packaged_games(
    sources: &mut Vec<Value>,
    entries: &mut Vec<PspkgEntry>,
) -> BTreeSet<String> {
    let mut reviewed_game_ids = crate::reviewed_bundles::game_ids().clone();
    let mut reviewed_package_indexes = BTreeSet::new();
    for line in include_str!("reviewed-game-exclusions.tsv").lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split('\t');
        reviewed_game_ids.extend(fields.next());
        reviewed_package_indexes.extend(fields.filter_map(|field| field.split_once(':')));
    }
    let excluded_games: Vec<_> = sources
        .iter()
        .filter(|game| {
            let title = string(game, "title");
            reviewed_game_ids.contains(string(game, "id"))
                || title.eq_ignore_ascii_case(EXCLUDED_GAME_TITLE)
                || ["ps4", "ps5"].into_iter().any(|platform| {
                    !is_pspkg_game(platform, title)
                        && game["catalogues"] == json!([format!("pspkg-{platform}")])
                })
        })
        .collect();
    let mut excluded_ids: BTreeSet<_> = excluded_games.iter().map(|game| game_id(game)).collect();
    let excluded_source_refs: BTreeSet<_> = excluded_games
        .into_iter()
        .flat_map(|game| strings(game.get("sourceRefs")))
        .collect();
    excluded_ids.extend(reviewed_game_ids.into_iter().map(str::to_owned));
    sources.retain(|game| !excluded_ids.contains(string(game, "id")));
    entries.retain(|entry| {
        !entry.title.eq_ignore_ascii_case(EXCLUDED_GAME_TITLE)
            && !reviewed_package_indexes
                .contains(&(entry.platform.as_str(), entry.index_id.as_str()))
            && !crate::reviewed_bundles::contains_index(&entry.platform, &entry.index_id)
            && !excluded_source_refs
                .contains(&format!("pspkg-{}:{}", entry.platform, entry.ordinal))
    });
    excluded_ids
}

pub(crate) fn packaged_game_routes(
    sources: &[Value],
    canonical: &[usize],
    indexes_by_game: &[Vec<PlayStationPackageIndex>],
) -> Vec<bool> {
    let mut has_route: Vec<_> = indexes_by_game
        .iter()
        .map(|indexes| !indexes.is_empty())
        .collect();
    for (source, &owner) in sources.iter().zip(canonical) {
        has_route[owner] |= releases(source)
            .iter()
            .any(|release| !url(release).is_empty());
    }
    has_route
}

fn published_games_by_source<'a>(
    sources: &[Value],
    canonical: &[usize],
    owner_ids: &[String],
    published: &'a mut BTreeMap<String, Game>,
) -> HashMap<usize, &'a mut Game> {
    let mut positions = HashMap::<&str, Option<usize>>::new();
    for (index, id) in owner_ids.iter().enumerate() {
        if canonical[index] != index || !published.contains_key(id) {
            continue;
        }
        // Prefer a direct ID when several staged games point to one published
        // game. Without a direct ID, accept only an unambiguous mapping.
        let position = positions.entry(id.as_str()).or_insert(Some(index));
        if string(&sources[index], "id") == id.as_str() {
            *position = Some(index);
        } else if position
            .is_some_and(|other| other != index && string(&sources[other], "id") != id.as_str())
        {
            *position = None;
        }
    }
    published
        .iter_mut()
        .filter_map(|(id, game)| Some((positions.get(id.as_str()).copied().flatten()?, game)))
        .collect()
}

pub fn write_catalog(options: Options) -> Result<()> {
    let root = &options.root;
    let manifest_bytes = fs::read(root.join(".tmp/games/manifest.json"))?;
    let source_manifest: Value = serde_json::from_slice(&manifest_bytes)?;
    let update: Option<UpdateSelection> = source_manifest
        .get("catalogueUpdate")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?;
    let mut sources = staged::games(root)?;
    for game in &mut sources {
        correct_catalogue_title(game);
        clear_mismatched_provider_records(game);
    }
    let mut entries = verified_indexes(root, &source_manifest)?;
    let excluded_ids = filter_packaged_games(&mut sources, &mut entries);
    let mut selected_indexes = BTreeMap::<String, BTreeSet<String>>::new();
    if let Some(update) = &update {
        for entry in &entries {
            if update.contains(&format!("pspkg-{}:{}", entry.platform, entry.ordinal)) {
                selected_indexes
                    .entry(entry.platform.clone())
                    .or_default()
                    .insert(entry.index_id.clone());
            }
        }
    }
    let mut addons = staged::addons(root)?;
    addons.retain(|addon| !excluded_ids.contains(string(addon, "baseGameId")));
    let (canonical, mut indexes_by_game, matches) = match_pspkg_entries(entries, &sources)?;
    let padrino: Value = serde_json::from_slice(&read_gzip(
        &root.join(".tmp/games/_sources/padrino-upstream.json.gz"),
    )?)?;
    let pages = padrino.get("pages").ok_or("Padrino pages missing")?;
    let output_dir = root.join("data");
    fs::create_dir_all(&output_dir)?;
    let cache_dir = output_dir.join(".cache");
    fs::create_dir_all(&cache_dir)?;
    inherit_canonical_insights(&mut sources, &canonical)?;
    let archive_path = output_dir.join("games.pb.gz");
    let mut archived = archive_path
        .try_exists()?
        .then(|| -> Result<_> { Ok(GamesPackage::decode(read_gzip(&archive_path)?.as_slice())?) })
        .transpose()?;
    let published_manifest = output_dir.join("manifest.json");
    let fetch_date = published_manifest
        .try_exists()?
        .then(|| read_json(&published_manifest))
        .transpose()?
        .as_ref()
        .map(saved_fetch_date)
        .transpose()?
        .flatten();
    if let Some(update) = &update
        && fetch_date.is_some_and(|date| date.to_string() != update.cutoff)
    {
        return Err("staged update uses an older catalogue fetch date; restage the update".into());
    }
    let mut locations = update
        .as_ref()
        .map(|_| Locations::read(&output_dir))
        .transpose()?;
    // The corrected stage can republish verified standalone routes even when
    // their former bundle links are older than the incremental fetch cutoff.
    let (bundle_links, bundle_indexes) = archived
        .as_mut()
        .zip(locations.as_mut())
        .map_or_else(Default::default, |(previous, locations)| {
            locations.prune_bundles(previous)
        });
    let owner_ids: Vec<_> =
        if let Some((update, locations)) = update.as_ref().zip(locations.as_ref()) {
            let previous = archived
                .as_ref()
                .ok_or("update requires an existing games archive")?;
            let owner_ids = published::owner_ids(&sources, &canonical, &indexes_by_game, previous);
            let known_links: BTreeSet<_> = locations
                .releases
                .groups
                .iter()
                .flat_map(|group| {
                    let (_, _, platform) = location_key(group.package_index.as_ref());
                    group.download_links.iter().map(move |link| {
                        (group.orbit_game_id.as_str(), platform, link.link.as_str())
                    })
                })
                .collect();
            let known_indexes: BTreeSet<_> = previous
                .games
                .iter()
                .flat_map(|game| game.playstation_package_indices.iter().map(index_key))
                .collect();
            for indexes in &mut indexes_by_game {
                indexes.retain(|index| {
                    (selected_indexes
                        .get(&index.platform)
                        .is_some_and(|ids| ids.contains(&index.index_id))
                        || bundle_indexes
                            .contains(&(index.platform.clone(), index.index_id.clone())))
                        && !known_indexes.contains(&index_key(index))
                });
            }
            for (i, source) in sources.iter_mut().enumerate() {
                if let Some(rows) = source["releases"].as_array_mut() {
                    let owner = owner_ids[canonical[i]].as_str();
                    rows.retain(|row| {
                        (update.matches(row) || bundle_links.contains(url(row)))
                            && !known_links.contains(&(owner, string(row, "platform"), url(row)))
                    });
                }
            }
            owner_ids
        } else {
            sources.iter().map(game_id).collect()
        };
    let has_route = packaged_game_routes(&sources, &canonical, &indexes_by_game);
    let restored = archived.as_ref().map_or([0, 0], |archive| {
        restore_packaged(&mut sources, &canonical, archive)
    });
    // Capture the pre-edit cover choices before applying new insights or
    // updating published records. The remaining game data now has one owner.
    let mut published_games = BTreeMap::new();
    let archived_covers = archived.map_or_else(Default::default, |previous| {
        let covers = artwork::ArchivedCovers::snapshot(&previous.games);
        if update.is_some() {
            published_games.extend(
                previous
                    .games
                    .into_iter()
                    .map(|game| (game.orbit_id.clone(), game)),
            );
        }
        covers
    });
    let mut published_by_source =
        published_games_by_source(&sources, &canonical, &owner_ids, &mut published_games);
    let (cached, coverage) = apply_cached_pages_for_package(
        &mut sources,
        &canonical,
        &cache_dir.join("insight-pages"),
        &mut published_by_source,
    )?;
    apply_staged_insights(&sources, &canonical, published_by_source);
    let [metacritic_cache, hltb_cache] = coverage;
    let (probe_count, probes) = qualify_links(
        &sources,
        &addons,
        &cache_dir.join("metadata-probes.jsonl"),
        options.fetch_html,
        options.retry_failed,
        options.probe_limit,
        options.workers,
    )?;
    let header = PackageHeader {
        schema_version: 1,
        source_manifest_sha256: sha256_hex(&manifest_bytes),
        packaged_at_unix_seconds: now_unix(),
        metadata_probe_count: probes.len() as u32,
    };
    let packaged_at = header.packaged_at_unix_seconds;

    let mut games = Vec::new();
    let canonical_by_id: HashMap<_, _> = canonical_insight_owners(&sources, &canonical)
        .into_iter()
        .map(|(id, owner)| (id.to_owned(), owner_ids[owner].clone()))
        .collect();
    let mut aliases = vec![Vec::new(); sources.len()];
    for (index, source) in sources.iter().enumerate() {
        let owner = canonical[index];
        if owner != index {
            aliases[owner].push(source);
        }
    }
    let mut merged_title_ids = vec![false; sources.len()];
    for (index, source) in sources.iter().enumerate() {
        if canonical[index] != index || !has_route[index] {
            continue;
        }
        let indexes = std::mem::take(&mut indexes_by_game[index]);
        if let Some(game) = published_games.get_mut(&owner_ids[index]) {
            game.playstation_package_indices.extend(indexes);
            let new_title_ids = std::iter::once(source)
                .chain(aliases[index].iter().copied())
                .flat_map(releases)
                .flat_map(|row| strings(row.get("titleIds")));
            for id in new_title_ids {
                if !game.playstation_title_ids.contains(&id) {
                    game.playstation_title_ids.push(id);
                }
            }
            continue;
        }
        let game = if aliases[index].is_empty() {
            game_message(source, indexes, pages)
        } else {
            let mut merged = source.clone();
            for alias in &aliases[index] {
                merge_game_metadata(&mut merged, alias);
            }
            let game = game_message(&merged, indexes, pages);
            merged_title_ids[index] = game.playstation_title_ids.len() > title_ids(source).len();
            game
        };
        games.push(game);
    }

    let mut release_groups: BTreeMap<
        (i32, String, String, String),
        BTreeMap<String, DownloadLinkInfo>,
    > = BTreeMap::new();
    if let Some(previous) = locations.as_mut() {
        for group in std::mem::take(&mut previous.releases.groups) {
            let (kind, id, platform) = location_key(group.package_index.as_ref());
            let key = (
                kind,
                id.to_owned(),
                platform.to_owned(),
                group.orbit_game_id,
            );
            release_groups.entry(key).or_default().extend(
                group
                    .download_links
                    .into_iter()
                    .map(|link| (link.link.clone(), link)),
            );
        }
    }
    for (index, source) in sources.iter().enumerate() {
        let owner = &owner_ids[canonical[index]];
        if let Some(releases) = source.get("releases").and_then(Value::as_array) {
            for row in releases {
                let link = url(row);
                if link.is_empty() {
                    continue;
                }
                let platform = string(row, "platform").to_string();
                let mut info = link_info(row, &probes, strings(row.get("catalogues")));
                if merged_title_ids[canonical[index]]
                    && info.playstation_title_id.is_empty()
                    && let [id] = strings(row.get("titleIds")).as_slice()
                    && title_platform(id) == Some(platform.as_str())
                {
                    info.playstation_title_id.clone_from(id);
                }
                let key = (
                    PackageIndexKind::Orbit as i32,
                    owner.clone(),
                    platform,
                    owner.clone(),
                );
                release_groups
                    .entry(key)
                    .or_default()
                    .entry(link.to_string())
                    .or_insert(info);
            }
        }
    }
    let release_groups: Vec<_> = release_groups
        .into_iter()
        .map(
            |((kind, id, platform, owner), links)| ReleaseLocationGroup {
                package_index: Some(PackageIndexKey {
                    kind,
                    index_id: id,
                    platform,
                }),
                orbit_game_id: owner,
                download_links: links.into_values().collect(),
            },
        )
        .collect();
    let releases_package = ReleaseLocationsPackage {
        header: Some(header.clone()),
        groups: release_groups,
    };

    let new_titles: BTreeSet<_> = if update.is_some() {
        games.iter().map(|game| game.title.clone()).collect()
    } else {
        BTreeSet::new()
    };
    if !games.is_empty() {
        artwork::apply(
            &mut games,
            &sources,
            &canonical,
            &padrino,
            &archived_covers,
            &options,
            update.is_some(),
        )?;
        regions::apply(&mut games, &sources, &canonical, pages, &options)?;
    }
    games.extend(published_games.into_values());
    prepare_games(&mut games);
    let games_package = GamesPackage {
        header: Some(header.clone()),
        games,
    };

    let mut addon_groups = Vec::new();
    for addon in &addons {
        let id = string(addon, "id").to_string();
        let base = string(addon, "baseGameId");
        let owner = canonical_by_id.get(base).cloned().unwrap_or_else(|| {
            if base.is_empty() {
                id.clone()
            } else {
                base.to_string()
            }
        });
        let mut links = BTreeMap::new();
        for row in releases(addon) {
            if !url(row).is_empty() {
                links
                    .entry(url(row).to_string())
                    .or_insert_with(|| link_info(row, &probes, strings(addon.get("catalogues"))));
            }
        }
        addon_groups.push(AddonLocationGroup {
            package_index: Some(package_key(
                PackageIndexKind::Orbit,
                owner,
                string(addon, "platform").to_string(),
            )),
            addon_id: id,
            title: string(addon, "title").to_string(),
            types: addon_types(addon),
            download_links: links.into_values().collect(),
        });
    }
    // Explicit backport/fix/mod/cheat-labelled release links remain available as
    // game releases and are also indexed by add-on type for focused discovery.
    let mut derived: DerivedAddonGroups = BTreeMap::new();
    for (index, source) in sources.iter().enumerate() {
        let owner = &owner_ids[canonical[index]];
        if let Some(releases) = source.get("releases").and_then(Value::as_array) {
            for row in releases {
                let types = explicit_release_addon_types(row);
                if types.is_empty() || url(row).is_empty() {
                    continue;
                }
                let platform = string(row, "platform").to_string();
                let type_key = types
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("-");
                let group = derived
                    .entry((owner.clone(), platform, type_key))
                    .or_insert_with(|| (types, BTreeMap::new()));
                group
                    .1
                    .entry(url(row).to_string())
                    .or_insert_with(|| link_info(row, &probes, strings(row.get("catalogues"))));
            }
        }
    }
    for ((owner, platform, type_key), (types, links)) in derived {
        let base_title = sources
            .iter()
            .find(|game| game_id(game) == owner)
            .map(display_title)
            .unwrap_or("");
        addon_groups.push(AddonLocationGroup {
            package_index: Some(package_key(
                PackageIndexKind::Orbit,
                owner.clone(),
                platform.clone(),
            )),
            addon_id: format!("derived-{owner}-{platform}-{type_key}"),
            title: format!("{base_title} — labelled add-on options"),
            types,
            download_links: links.into_values().collect(),
        });
    }
    if let Some(previous) = locations.as_mut() {
        let additions = std::mem::replace(
            &mut addon_groups,
            std::mem::take(&mut previous.addons.groups),
        );
        published::merge_addons(&mut addon_groups, additions);
    }
    addon_groups.sort_by(|a, b| a.addon_id.cmp(&b.addon_id));
    let addons_package = AddonsPackage {
        header: Some(header.clone()),
        groups: addon_groups,
    };

    let game_title: HashMap<_, _> = games_package
        .games
        .iter()
        .map(|game| (game.orbit_id.clone(), game.title.clone()))
        .collect();
    let mut franchises = Vec::new();
    if let Some(previous) = locations {
        franchises = published::merge_franchises(previous.franchises, game_title, &new_titles);
    } else {
        for entry in fs::read_dir(root.join(".tmp/collections"))? {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let collection = read_json(&path)?;
            let mut titles = BTreeSet::new();
            if let Some(members) = collection.get("games").and_then(Value::as_array) {
                for member in members {
                    let id = string(member, "id");
                    let canonical_id = canonical_by_id.get(id).map(String::as_str).unwrap_or(id);
                    if let Some(title) = game_title.get(canonical_id) {
                        titles.insert(title.clone());
                    }
                }
            }
            if !titles.is_empty() {
                franchises.push(FranchiseGroup {
                    collection_name: string(&collection, "name").to_string(),
                    game_titles: titles.into_iter().collect(),
                });
            }
        }
    }
    franchises.sort_by(|a, b| a.collection_name.cmp(&b.collection_name));
    let franchises_package = FranchisesPackage {
        header: Some(header),
        groups: franchises,
    };

    let (games_size, games_hash) = stage_archive(&output_dir.join(ARCHIVES[0]), &games_package)?;
    let (releases_size, releases_hash) =
        stage_archive(&output_dir.join(ARCHIVES[1]), &releases_package)?;
    let (addons_size, addons_hash) = stage_archive(&output_dir.join(ARCHIVES[2]), &addons_package)?;
    let (franchises_size, franchises_hash) =
        stage_archive(&output_dir.join(ARCHIVES[3]), &franchises_package)?;
    let mut probe_status_counts = BTreeMap::<String, usize>::new();
    for probe in probes.values() {
        *probe_status_counts.entry(probe.status.clone()).or_default() += 1;
    }
    let mut links = LinkCounts::default();
    for group in &releases_package.groups {
        links.total += group.download_links.len();
        for link in &group.download_links {
            links.missing_sizes += usize::from(link.file_size_bytes.is_none());
            links.missing_names += usize::from(link.file_name.is_empty());
            links.missing_versions += usize::from(link.game_version.is_empty());
            links.missing_extensions += usize::from(link.file_extension.is_empty());
        }
    }
    let mut coverage = GameCoverage::default();
    for game in &games_package.games {
        coverage.indexes += game.playstation_package_indices.len();
        coverage.regions += usize::from(!game.release_regions.is_empty());
        coverage.countries += usize::from(!game.playstation_store_countries.is_empty());
        coverage.scores += usize::from(game.metacritic_score.is_some());
        coverage.hours += usize::from(game.main_story_hours.is_some());
        coverage.icons += usize::from(!game.icon_url.is_empty());
        coverage.logos += usize::from(game.text_logo.is_some());
        coverage.previews += usize::from(!game.preview_urls.is_empty());
        coverage.key_art += usize::from(game.key_art.is_some());
        coverage.backgrounds += usize::from(game.background_url.is_some());
        coverage.colors += usize::from(game.theme_color.is_some());
        coverage.developers += usize::from(game.developer_name.is_some());
        coverage.labels += usize::from(game.maturity_label.is_some());
        coverage.ratings += usize::from(game.playstation_rating.is_some());
    }
    let mut metadata = json!({
        "schemaVersion": 1,
        "schemaSha256": sha256_hex(&fs::read(root.join("proto/orbit_catalog.proto"))?),
        "sourceManifestSha256": sha256_hex(&manifest_bytes),
        "packagedAtUnixSeconds": packaged_at,
        "pspkgHighConfidenceMerges": matches.len(),
        "pspkgMatchedAliases": matches,
        "insightPageCache": {
            "metacritic": metacritic_cache,
            "howLongToBeat": hltb_cache,
            "scoresAdded": cached[0],
            "playtimesAdded": cached[1],
            "scoresCarriedForward": restored[0],
            "playtimesCarriedForward": restored[1],
        },
        "probeCandidates": probe_count,
        "probeRecords": probes.len(),
        "probeStatusCounts": probe_status_counts,
        "counts": {
            "games": games_package.games.len(),
            "playStationPackageIndexes": coverage.indexes,
            "releaseLocationGroups": releases_package.groups.len(),
            "releaseLinks": links.total,
            "addons": addons_package.groups.len(),
            "addonLinks": addons_package.groups.iter().map(|group| group.download_links.len()).sum::<usize>(),
            "franchises": franchises_package.groups.len(),
            "gamesWithReleaseRegions": coverage.regions,
            "gamesWithPlayStationStoreCountries": coverage.countries,
            "gamesWithMetacriticScore": coverage.scores,
            "gamesWithCompletionHours": coverage.hours,
            "gamesWithIcon": coverage.icons,
            "gamesWithTextLogo": coverage.logos,
            "gamesWithPreviews": coverage.previews,
            "gamesWithKeyArt": coverage.key_art,
            "gamesWithBackground": coverage.backgrounds,
            "gamesWithThemeColor": coverage.colors,
            "gamesWithDeveloper": coverage.developers,
            "gamesWithMaturityLabel": coverage.labels,
            "gamesWithPlayStationRating": coverage.ratings,
        },
        "unresolvedReleaseFields": {"fileName": links.missing_names, "fileSize": links.missing_sizes,
            "gameVersion": links.missing_versions, "fileExtension": links.missing_extensions},
        "files": {
            "games.pb.gz": {"bytes": games_size, "sha256": games_hash},
            "release_locations.pb.gz": {"bytes": releases_size, "sha256": releases_hash},
            "addons.pb.gz": {"bytes": addons_size, "sha256": addons_hash},
            "franchises.pb.gz": {"bytes": franchises_size, "sha256": franchises_hash},
        }
    });
    if let Some(date) = fetch_date {
        metadata[FETCH_DATE] = json!(date.to_string());
    }
    let removed = prune_completed(
        &output_dir.join("enrichment-ids.txt"),
        &games_package,
        &canonical_by_id,
    )?;
    if removed > 0 {
        eprintln!("Removed {removed} completed IDs from data/enrichment-ids.txt");
    }
    for name in ARCHIVES {
        let path = output_dir.join(name);
        fs::rename(path.with_extension("tmp"), path)?;
    }
    crate::io::save_pretty_json(&published_manifest, &metadata)?;
    println!("{}", serde_json::to_string_pretty(&metadata)?);
    Ok(())
}
