mod enrich;
mod matcher;
mod schema;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::read::GzDecoder;
use flate2::{Compression, GzBuilder};
use prost::Message;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use enrich::{Probe, ProbeKind, ProbeTask, collect, direct_extension};
use matcher::{PspkgEntry, anchor_index, high_confidence_match, is_anchor, parse_pspkg_index};
use schema::{
    AddonLocationGroup, AddonType, AddonsPackage, DownloadLinkInfo, FranchiseGroup,
    FranchisesPackage, Game, GamesPackage, MatchConfidence, PackageHeader, PackageIndexKey,
    PackageIndexKind, PlayStationPackageIndex, ReleaseLocationGroup, ReleaseLocationsPackage,
};

type AppResult<T> = Result<T, Box<dyn std::error::Error>>;
type IndexBuild = (Vec<usize>, Vec<Vec<PlayStationPackageIndex>>, Vec<Value>);
type DerivedAddonGroups =
    BTreeMap<(String, String, String), (Vec<i32>, BTreeMap<String, DownloadLinkInfo>)>;

#[derive(Default)]
struct Options {
    root: PathBuf,
    fetch_html: bool,
    retry_failed: bool,
    probe_limit: Option<usize>,
    workers: usize,
}

fn options() -> AppResult<Options> {
    let mut output = Options {
        root: Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
        workers: 32,
        ..Options::default()
    };
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => output.root = PathBuf::from(args.next().ok_or("--root needs a path")?),
            "--fetch-html" => output.fetch_html = true,
            "--retry-failed" => output.retry_failed = true,
            "--probe-limit" => {
                output.probe_limit =
                    Some(args.next().ok_or("--probe-limit needs a number")?.parse()?)
            }
            "--workers" => {
                output.workers = args.next().ok_or("--workers needs a number")?.parse()?
            }
            "--help" | "-h" => {
                println!(
                    "Usage: orbit-catalog-packager [--root PATH] [--fetch-html] [--retry-failed] [--probe-limit N] [--workers N]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }
    output.root = output.root.canonicalize()?;
    if !output.root.join(".tmp/games/manifest.json").is_file() {
        return Err(format!(
            "{} has no staged .tmp/games/manifest.json",
            output.root.display()
        )
        .into());
    }
    Ok(output)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn json_file(path: &Path) -> AppResult<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn gzip_file(path: &Path) -> AppResult<Vec<u8>> {
    let mut output = Vec::new();
    GzDecoder::new(fs::File::open(path)?).read_to_end(&mut output)?;
    Ok(output)
}

fn source_games(root: &Path) -> AppResult<Vec<Value>> {
    let mut paths: Vec<_> = fs::read_dir(root.join(".tmp/games"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
                && path.file_name().is_some_and(|name| name != "manifest.json")
        })
        .collect();
    paths.sort();
    paths.iter().map(|path| json_file(path)).collect()
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn game_id(value: &Value) -> String {
    string(value, "id").to_string()
}

fn release_date(value: &Value) -> String {
    if let Some(date) = value
        .pointer("/metadata/releaseDate")
        .and_then(Value::as_str)
        && date.len() >= 10
    {
        return date[..10].to_string();
    }
    value
        .get("releaseDates")
        .and_then(Value::as_object)
        .map(|dates| {
            dates
                .values()
                .filter_map(Value::as_str)
                .min()
                .unwrap_or("")
                .to_string()
        })
        .unwrap_or_default()
}

fn hours(value: &Value, field: &str) -> Option<f32> {
    value
        .pointer(&format!("/metadata/insights/howLongToBeat/{field}"))
        .and_then(Value::as_f64)
        .filter(|minutes| *minutes > 0.0)
        .map(|minutes| (minutes / 60.0) as f32)
}

fn pspkg_index_owners(games: &[Value]) -> HashMap<(String, usize), usize> {
    let mut owners = HashMap::new();
    for (index, game) in games.iter().enumerate() {
        for reference in strings(game.get("sourceRefs")) {
            if let Some(number) = reference
                .strip_prefix("pspkg-ps4:")
                .and_then(|value| value.parse().ok())
            {
                owners.insert(("ps4".into(), number), index);
            } else if let Some(number) = reference
                .strip_prefix("pspkg-ps5:")
                .and_then(|value| value.parse().ok())
            {
                owners.insert(("ps5".into(), number), index);
            }
        }
    }
    owners
}

fn package_indexes(root: &Path, source_manifest: &Value, games: &[Value]) -> AppResult<IndexBuild> {
    let mut entries: Vec<PspkgEntry> = Vec::new();
    for platform in ["ps4", "ps5"] {
        let html = String::from_utf8(gzip_file(
            &root.join(format!(".tmp/games/_sources/pspkg-{platform}.html.gz")),
        )?)?;
        let found = parse_pspkg_index(&html, platform)?;
        let expected = source_manifest
            .pointer(&format!("/sourceCounts/pspkgIndexEntries/{platform}"))
            .and_then(Value::as_u64)
            .ok_or("PSPKG count missing from source manifest")?;
        if found.len() as u64 != expected {
            return Err(format!(
                "{platform} PSPKG parser found {}, expected {expected}",
                found.len()
            )
            .into());
        }
        entries.extend(found);
    }
    let owners = pspkg_index_owners(games);
    let lookup = anchor_index(games);
    let mut canonical: Vec<usize> = (0..games.len()).collect();
    let mut indexes_by_game = vec![Vec::new(); games.len()];
    let mut matched = Vec::new();
    for entry in entries {
        let owner = *owners
            .get(&(entry.platform.clone(), entry.ordinal))
            .ok_or_else(|| {
                format!(
                    "PSPKG row has no extracted game: {}:{}",
                    entry.platform, entry.ordinal
                )
            })?;
        let (selected, confidence) = if is_anchor(&games[owner]) {
            (owner, MatchConfidence::Source)
        } else if let Some((candidate, stripped)) = high_confidence_match(&entry, &lookup, games) {
            if candidate != owner {
                matched.push(json!({"platform": entry.platform.clone(), "indexId": entry.index_id.clone(),
                    "indexTitle": entry.title.clone(), "canonicalGameId": game_id(&games[candidate]),
                    "canonicalTitle": string(&games[candidate], "title")}));
            }
            let name = string(&games[candidate], "title");
            let confidence = if entry.title.eq_ignore_ascii_case(name) {
                MatchConfidence::ExactName
            } else if stripped || entry.title.to_ascii_lowercase().starts_with("gta ") {
                MatchConfidence::Alias
            } else {
                MatchConfidence::NormalizedName
            };
            (candidate, confidence)
        } else {
            (owner, MatchConfidence::Source)
        };
        if canonical[owner] != owner && canonical[owner] != selected {
            return Err(format!("conflicting PSPKG matches for {}", game_id(&games[owner])).into());
        }
        canonical[owner] = selected;
        indexes_by_game[selected].push(PlayStationPackageIndex {
            index_id: entry.index_id,
            platform: entry.platform,
            catalogue_title: entry.title,
            page_url: entry.page_url,
            confidence: confidence as i32,
        });
    }
    for indexes in &mut indexes_by_game {
        indexes.sort_by(|a, b| {
            (a.platform.as_str(), a.index_id.as_str())
                .cmp(&(b.platform.as_str(), b.index_id.as_str()))
        });
        indexes.dedup_by(|a, b| a.platform == b.platform && a.index_id == b.index_id);
    }
    Ok((canonical, indexes_by_game, matched))
}

fn source_link_urls(row: &Value) -> Vec<&Value> {
    row.get("releases")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
        .iter()
        .collect()
}

fn url(row: &Value) -> &str {
    let link = row
        .get("url")
        .or_else(|| row.get("browserUrl"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let host = enrich::host(link);
    if matches!(host.split(':').next(), Some("pspkg.com" | "www.pspkg.com")) {
        ""
    } else {
        link
    }
}

fn source_names(row: &Value) -> Vec<String> {
    let mut names = strings(row.get("filenames"));
    let direct = string(row, "filename");
    if !direct.is_empty() && !names.iter().any(|name| name == direct) {
        names.push(direct.to_string());
    }
    names.sort();
    names.dedup();
    names
}

fn source_versions(row: &Value) -> Vec<String> {
    let mut versions = strings(row.get("versions"));
    let direct = string(row, "version");
    if !direct.is_empty() && !versions.iter().any(|version| version == direct) {
        versions.push(direct.to_string());
    }
    versions.retain(|version| {
        !matches!(
            version.to_ascii_lowercase().as_str(),
            "unknown" | "none" | "n/a"
        )
    });
    versions.sort();
    versions.dedup();
    versions
}

fn source_size(row: &Value) -> Option<u64> {
    row.get("sizeBytes")
        .and_then(|value| {
            value.as_u64().or_else(|| {
                value
                    .as_array()
                    .and_then(|items| items.iter().filter_map(Value::as_u64).min())
            })
        })
        .filter(|size| *size > 0)
}

fn extension(row: &Value, filename: &str, link: &str) -> String {
    if let Some(found) = direct_extension(filename).or_else(|| direct_extension(link)) {
        return found;
    }
    let compression = strings(row.get("compressions"))
        .first()
        .cloned()
        .unwrap_or_else(|| string(row, "compression").to_string())
        .to_ascii_lowercase();
    if matches!(compression.as_str(), "rar" | "zip" | "7z" | "zst") {
        return compression;
    }
    let format = strings(row.get("formats"))
        .first()
        .cloned()
        .unwrap_or_else(|| string(row, "format").to_string())
        .to_ascii_lowercase();
    match format.as_str() {
        "pkg" | "fpkg" => "pkg",
        "ffpfsc" => "ffpfsc",
        "exfat" => "exfat",
        _ => "",
    }
    .to_string()
}

fn link_info(
    row: &Value,
    probes: &HashMap<String, Probe>,
    catalogues: Vec<String>,
) -> DownloadLinkInfo {
    let link = url(row).to_string();
    let probe = probes.get(&link);
    let names = source_names(row);
    let versions = source_versions(row);
    let file_name = probe
        .and_then(|value| value.file_name.clone())
        .or_else(|| {
            names
                .iter()
                .find(|name| direct_extension(name).is_some())
                .cloned()
        })
        .or_else(|| {
            names
                .iter()
                .find(|name| !name.ends_with(".binary") && !name.contains("-game-unknown-"))
                .cloned()
        })
        .or_else(|| {
            let path = link.split(['?', '#']).next().unwrap_or(&link);
            if direct_extension(path).is_some() {
                Some(path.rsplit('/').next().unwrap_or("").to_string())
            } else {
                None
            }
        })
        .unwrap_or_default();
    let file_size_bytes = probe
        .and_then(|value| value.size_bytes)
        .or_else(|| source_size(row));
    let game_version = versions
        .first()
        .cloned()
        .or_else(|| probe.and_then(|value| value.version.clone()))
        .unwrap_or_default();
    let file_extension = probe
        .and_then(|value| value.extension.clone())
        .unwrap_or_else(|| extension(row, &file_name, &link));
    let mut catalogue_sources = catalogues;
    catalogue_sources.sort();
    catalogue_sources.dedup();
    DownloadLinkInfo {
        link,
        file_name: file_name.clone(),
        file_size_bytes,
        game_version: game_version.clone(),
        file_extension,
        catalogue_sources,
        metadata_status: probe.map_or("catalogue_only".into(), |value| value.status.clone()),
        probed_at_unix_seconds: probe.map_or(0, |value| value.fetched_at),
        metadata_evidence: probe
            .map_or("catalogue snapshot".into(), |value| value.evidence.clone()),
        alternate_file_names: names
            .into_iter()
            .filter(|name| name != &file_name)
            .collect(),
        alternate_game_versions: versions
            .into_iter()
            .filter(|version| version != &game_version)
            .collect(),
        file_size_is_estimate: probe
            .is_some_and(|value| value.status == "ok_html" && value.size_bytes.is_some()),
    }
}

fn probe_tasks(games: &[Value], addons: &[Value]) -> Vec<ProbeTask> {
    let mut tasks = BTreeMap::<String, ProbeKind>::new();
    let mut consider = |row: &Value| {
        let link = url(row);
        if !link.starts_with("https://") && !link.starts_with("http://") {
            return;
        }
        let kind = if direct_extension(link).is_some() {
            if source_size(row).is_some() && !source_names(row).is_empty() {
                return;
            }
            ProbeKind::Head
        } else {
            ProbeKind::Html
        };
        tasks
            .entry(link.to_string())
            .and_modify(|old| {
                if kind == ProbeKind::Html {
                    *old = kind;
                }
            })
            .or_insert(kind);
    };
    for game in games {
        if let Some(releases) = game.get("releases").and_then(Value::as_array) {
            for row in releases {
                consider(row);
            }
        }
    }
    for addon in addons {
        for row in source_link_urls(addon) {
            consider(row);
        }
    }
    tasks
        .into_iter()
        .map(|(url, kind)| ProbeTask { url, kind })
        .collect()
}

fn title_ids(value: &Value) -> Vec<String> {
    let mut ids = BTreeSet::new();
    if let Some(platforms) = value.get("titleIds").and_then(Value::as_object) {
        for rows in platforms.values() {
            ids.extend(strings(Some(rows)));
        }
    }
    ids.into_iter().collect()
}

fn thumbnail_urls(value: &Value, padrino_pages: &Value) -> Vec<String> {
    let mut thumbnails = BTreeSet::new();
    for field in ["hero", "heroFallback", "cover", "coverFallback"] {
        if let Some(url) = value
            .pointer(&format!("/metadata/{field}"))
            .and_then(Value::as_str)
            && url.starts_with("https://")
        {
            thumbnails.insert(url.to_string());
        }
    }
    for tid in title_ids(value) {
        if let Some(shots) = padrino_pages
            .get(&tid)
            .and_then(|page| page.get("shots"))
            .and_then(Value::as_array)
        {
            for shot in shots {
                let url = shot
                    .get("thumb")
                    .or_else(|| shot.get("url"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if url.starts_with("https://") {
                    thumbnails.insert(url.to_string());
                }
            }
        }
    }
    thumbnails.into_iter().collect()
}

fn game_message(value: &Value, indexes: Vec<PlayStationPackageIndex>, pages: &Value) -> Game {
    let icon_url = value
        .pointer("/metadata/cover")
        .and_then(Value::as_str)
        .or_else(|| {
            value
                .pointer("/metadata/coverFallback")
                .and_then(Value::as_str)
        })
        .unwrap_or("")
        .to_string();
    let thumbnails = thumbnail_urls(value, pages);
    Game {
        orbit_id: game_id(value),
        title: string(value, "title").to_string(),
        release_date: release_date(value),
        metacritic_score: value
            .pointer("/metadata/insights/metacritic/score")
            .and_then(Value::as_u64)
            .filter(|score| *score <= 100)
            .map(|score| score as u32),
        main_story_hours: hours(value, "mainMinutes"),
        main_plus_extras_hours: hours(value, "extrasMinutes"),
        completionist_hours: hours(value, "completionistMinutes"),
        playstation_package_indices: indexes,
        playstation_title_ids: title_ids(value),
        thumbnail_urls: thumbnails,
        icon_fallback_url: value
            .pointer("/metadata/coverFallback")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        icon_url,
        metacritic_checked_at: value
            .pointer("/metadata/insights/metacritic/checkedAt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        completion_hours_checked_at: value
            .pointer("/metadata/insights/howLongToBeat/checkedAt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    }
}

fn load_addons(root: &Path) -> AppResult<Vec<Value>> {
    let mut paths: Vec<_> = fs::read_dir(root.join(".tmp/games/addons"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    paths.sort();
    paths.iter().map(|path| json_file(path)).collect()
}

fn addon_types(addon: &Value) -> Vec<i32> {
    let mut types = vec![AddonType::Dlc as i32];
    let mut searchable = format!(
        "{} {}",
        string(addon, "title"),
        string(addon, "description")
    );
    for row in source_link_urls(addon) {
        searchable.push(' ');
        searchable.push_str(string(row, "filename"));
        searchable.push(' ');
        searchable.push_str(string(row, "label"));
    }
    for (word, value) in [
        ("backport", AddonType::Backport),
        ("fix", AddonType::Fix),
        ("mod", AddonType::Mod),
        ("cheat", AddonType::Cheat),
    ] {
        let pattern = Regex::new(&format!(r"(?i)\b{word}\b")).expect("valid type regex");
        if pattern.is_match(&searchable) {
            types.push(value as i32);
        }
    }
    types
}

fn explicit_release_addon_types(row: &Value) -> Vec<i32> {
    let mut searchable = source_names(row).join(" ");
    searchable.push(' ');
    searchable.push_str(&strings(row.get("labels")).join(" "));
    let mut types = Vec::new();
    for (word, value) in [
        ("backport", AddonType::Backport),
        ("fix", AddonType::Fix),
        ("mod", AddonType::Mod),
        ("cheat", AddonType::Cheat),
    ] {
        let pattern = Regex::new(&format!(r"(?i)\b{word}\b")).expect("valid type regex");
        if pattern.is_match(&searchable) {
            types.push(value as i32);
        }
    }
    types
}

fn package_key(kind: PackageIndexKind, id: String, platform: String) -> PackageIndexKey {
    PackageIndexKey {
        kind: kind as i32,
        index_id: id,
        platform,
    }
}

fn package_bytes<M: Message>(path: &Path, message: &M) -> AppResult<(usize, String)> {
    let bytes = message.encode_to_vec();
    let mut encoder = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::best());
    encoder.write_all(&bytes)?;
    let compressed = encoder.finish()?;
    let temp = path.with_extension("tmp");
    fs::write(&temp, &compressed)?;
    fs::rename(temp, path)?;
    Ok((compressed.len(), sha256_hex(&compressed)))
}

fn main() -> AppResult<()> {
    let options = options()?;
    let root = &options.root;
    let manifest_bytes = fs::read(root.join(".tmp/games/manifest.json"))?;
    let source_manifest: Value = serde_json::from_slice(&manifest_bytes)?;
    let sources = source_games(root)?;
    let addons = load_addons(root)?;
    let (canonical, indexes_by_game, matches) = package_indexes(root, &source_manifest, &sources)?;
    let padrino: Value = serde_json::from_slice(&gzip_file(
        &root.join(".tmp/games/_sources/padrino-upstream.json.gz"),
    )?)?;
    let pages = padrino.get("pages").ok_or("Padrino pages missing")?;
    let output_dir = root.join("data");
    fs::create_dir_all(&output_dir)?;
    let cache_dir = output_dir.join(".cache");
    fs::create_dir_all(&cache_dir)?;
    let tasks = probe_tasks(&sources, &addons);
    let task_urls: HashSet<_> = tasks.iter().map(|task| task.url.as_str()).collect();
    let probes: HashMap<_, _> = collect(
        tasks.clone(),
        &cache_dir.join("metadata-probes.jsonl"),
        options.fetch_html,
        options.retry_failed,
        options.probe_limit,
        options.workers,
    )?
    .into_iter()
    .filter(|(url, _)| task_urls.contains(url.as_str()))
    .collect();
    let header = PackageHeader {
        schema_version: 1,
        source_manifest_sha256: sha256_hex(&manifest_bytes),
        packaged_at_unix_seconds: now_unix(),
        metadata_probe_count: probes.len() as u32,
    };
    let packaged_at = header.packaged_at_unix_seconds;

    let mut games = Vec::new();
    let mut canonical_by_id = HashMap::new();
    for (index, source) in sources.iter().enumerate() {
        canonical_by_id.insert(game_id(source), game_id(&sources[canonical[index]]));
        if canonical[index] == index {
            games.push(game_message(source, indexes_by_game[index].clone(), pages));
        }
    }
    games.sort_by(|a, b| {
        (a.title.to_lowercase(), &a.orbit_id).cmp(&(b.title.to_lowercase(), &b.orbit_id))
    });
    let games_package = GamesPackage {
        header: Some(header.clone()),
        games,
    };

    let mut release_groups: BTreeMap<
        (i32, String, String, String),
        BTreeMap<String, DownloadLinkInfo>,
    > = BTreeMap::new();
    for (index, source) in sources.iter().enumerate() {
        let owner = game_id(&sources[canonical[index]]);
        if let Some(releases) = source.get("releases").and_then(Value::as_array) {
            for row in releases {
                let link = url(row);
                if link.is_empty() {
                    continue;
                }
                let platform = string(row, "platform").to_string();
                let key = (
                    PackageIndexKind::Orbit as i32,
                    owner.clone(),
                    platform,
                    owner.clone(),
                );
                let info = link_info(row, &probes, strings(row.get("catalogues")));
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
        for row in source_link_urls(addon) {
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
        let owner = game_id(&sources[canonical[index]]);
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
            .map(|game| string(game, "title"))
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
    for entry in fs::read_dir(root.join(".tmp/collections"))? {
        let path = entry?.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let collection = json_file(&path)?;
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
    franchises.sort_by(|a, b| a.collection_name.cmp(&b.collection_name));
    let franchises_package = FranchisesPackage {
        header: Some(header),
        groups: franchises,
    };

    let (games_size, games_hash) = package_bytes(&output_dir.join("games.pb.gz"), &games_package)?;
    let (releases_size, releases_hash) = package_bytes(
        &output_dir.join("release_locations.pb.gz"),
        &releases_package,
    )?;
    let (addons_size, addons_hash) =
        package_bytes(&output_dir.join("addons.pb.gz"), &addons_package)?;
    let (franchises_size, franchises_hash) =
        package_bytes(&output_dir.join("franchises.pb.gz"), &franchises_package)?;
    let games_roundtrip =
        GamesPackage::decode(gzip_file(&output_dir.join("games.pb.gz"))?.as_slice())?;
    let releases_roundtrip = ReleaseLocationsPackage::decode(
        gzip_file(&output_dir.join("release_locations.pb.gz"))?.as_slice(),
    )?;
    let addons_roundtrip =
        AddonsPackage::decode(gzip_file(&output_dir.join("addons.pb.gz"))?.as_slice())?;
    let franchises_roundtrip =
        FranchisesPackage::decode(gzip_file(&output_dir.join("franchises.pb.gz"))?.as_slice())?;
    if games_roundtrip != games_package
        || releases_roundtrip != releases_package
        || addons_roundtrip != addons_package
        || franchises_roundtrip != franchises_package
    {
        return Err("Protobuf round-trip changed catalogue records".into());
    }
    let mut probe_status_counts = BTreeMap::<String, usize>::new();
    for probe in probes.values() {
        *probe_status_counts.entry(probe.status.clone()).or_default() += 1;
    }
    let all_links = releases_package
        .groups
        .iter()
        .map(|group| group.download_links.len())
        .sum::<usize>();
    let missing_sizes = releases_package
        .groups
        .iter()
        .flat_map(|group| &group.download_links)
        .filter(|link| link.file_size_bytes.is_none())
        .count();
    let missing_names = releases_package
        .groups
        .iter()
        .flat_map(|group| &group.download_links)
        .filter(|link| link.file_name.is_empty())
        .count();
    let missing_versions = releases_package
        .groups
        .iter()
        .flat_map(|group| &group.download_links)
        .filter(|link| link.game_version.is_empty())
        .count();
    let missing_extensions = releases_package
        .groups
        .iter()
        .flat_map(|group| &group.download_links)
        .filter(|link| link.file_extension.is_empty())
        .count();
    let metadata = json!({
        "schemaVersion": 1,
        "schemaSha256": sha256_hex(&fs::read(root.join("proto/orbit_catalog.proto"))?),
        "sourceManifestSha256": sha256_hex(&manifest_bytes),
        "packagedAtUnixSeconds": packaged_at,
        "pspkgHighConfidenceMerges": matches.len(),
        "pspkgMatchedAliases": matches,
        "probeCandidates": tasks.len(),
        "probeRecords": probes.len(),
        "probeStatusCounts": probe_status_counts,
        "counts": {
            "games": games_package.games.len(),
            "playStationPackageIndexes": games_package.games.iter().map(|game| game.playstation_package_indices.len()).sum::<usize>(),
            "releaseLocationGroups": releases_package.groups.len(),
            "releaseLinks": all_links,
            "addons": addons_package.groups.len(),
            "addonLinks": addons_package.groups.iter().map(|group| group.download_links.len()).sum::<usize>(),
            "franchises": franchises_package.groups.len(),
            "gamesWithMetacriticScore": games_package.games.iter().filter(|game| game.metacritic_score.is_some()).count(),
            "gamesWithCompletionHours": games_package.games.iter().filter(|game| game.main_story_hours.is_some()).count(),
            "gamesWithIcon": games_package.games.iter().filter(|game| !game.icon_url.is_empty()).count(),
            "gamesWithThumbnails": games_package.games.iter().filter(|game| !game.thumbnail_urls.is_empty()).count(),
        },
        "unresolvedReleaseFields": {"fileName": missing_names, "fileSize": missing_sizes,
            "gameVersion": missing_versions, "fileExtension": missing_extensions},
        "files": {
            "games.pb.gz": {"bytes": games_size, "sha256": games_hash},
            "release_locations.pb.gz": {"bytes": releases_size, "sha256": releases_hash},
            "addons.pb.gz": {"bytes": addons_size, "sha256": addons_hash},
            "franchises.pb.gz": {"bytes": franchises_size, "sha256": franchises_hash},
        }
    });
    fs::write(
        output_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&metadata)?,
    )?;
    println!("{}", serde_json::to_string_pretty(&metadata)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pspkg_urls_are_not_packaged_as_downloads() {
        for link in [
            "https://pspkg.com/ps4/download-example.html",
            "https://www.pspkg.com:443/ps5/download-example.html",
        ] {
            assert_eq!(url(&json!({"url": link})), "");
        }
        assert_eq!(
            url(&json!({"url": "https://other.example/game.pkg"})),
            "https://other.example/game.pkg"
        );
    }
}
