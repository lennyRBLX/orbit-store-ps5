use crate::{
    Result,
    categorize::{
        apply_cached_pages, clear_mismatched_provider_records, correct_catalogue_title,
        match_pspkg_entries, restore_packaged,
    },
    collect::staged,
    io::{lock_catalog_stage, read_gzip, read_json},
    package::{filter_packaged_games, packaged_game_routes},
    qualify::{
        game_metadata::{
            how_long_to_beat, inherit_canonical_insights, metacritic, score, unscored_release,
        },
        verified_indexes,
    },
    schema::{Game, GamesPackage},
};
use chrono::{NaiveDate, Utc};
use prost::Message;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
};

struct PendingGame {
    id: String,
    title: String,
    unscored_release: Option<NaiveDate>,
    priority: f32,
}

fn complete(game: &Game) -> bool {
    game.metacritic_score.is_some_and(|score| score <= 100)
        && [
            game.main_story_hours,
            game.main_plus_extras_hours,
            game.completionist_hours,
        ]
        .into_iter()
        .flatten()
        .any(|hours| hours > 0.0 && hours <= 10_000.0)
}

/// Resolve current and older IDs to the owners used by the lookup pass.
pub(crate) fn canonical_insight_owners<'a>(
    games: &'a [Value],
    canonical: &[usize],
) -> HashMap<&'a str, usize> {
    let mut owners: HashMap<_, _> = games
        .iter()
        .zip(canonical)
        .filter_map(|(game, &owner)| Some((game["id"].as_str()?, owner)))
        .collect();
    let mut legacy = HashMap::new();
    for (game, &owner) in games.iter().zip(canonical) {
        for id in game["legacyIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            legacy
                .entry(id)
                .and_modify(|previous| {
                    if *previous != Some(owner) {
                        *previous = None;
                    }
                })
                .or_insert(Some(owner));
        }
    }
    for (id, owner) in legacy {
        if let Some(owner) = owner {
            owners.entry(id).or_insert(owner);
        }
    }
    owners
}

/// Write staged IDs for catalogue games that still lack a Metacritic score or HLTB estimate.
/// Prioritize recent releases missing a Metascore, then rank by known scores.
pub fn write_enrichment_ids(root: &Path, output: &Path) -> Result<usize> {
    let _lock = lock_catalog_stage(root)?;
    let stage_manifest = root.join(".tmp/games/manifest.json");
    if !stage_manifest.is_file() {
        return Err("no staged catalogue; run catalog-stage build --stage-only first".into());
    }
    let manifest = read_json(&stage_manifest)?;
    let expected = manifest["outputCounts"]["games"]
        .as_u64()
        .ok_or("staged catalogue manifest has no game count")?;
    let mut staged_games = staged::games(root)?;
    if staged_games.len() as u64 != expected {
        return Err(format!(
            "staged catalogue has {} game files, expected {expected}",
            staged_games.len()
        )
        .into());
    }

    for game in &mut staged_games {
        correct_catalogue_title(game);
        clear_mismatched_provider_records(game);
    }
    let mut entries = verified_indexes(root, &manifest)?;
    filter_packaged_games(&mut staged_games, &mut entries);
    let (canonical, indexes_by_game, _) = match_pspkg_entries(entries, &staged_games)?;
    let has_route = packaged_game_routes(&staged_games, &canonical, &indexes_by_game);
    inherit_canonical_insights(&mut staged_games, &canonical)?;

    let archive_path = root.join("data/games.pb.gz");
    let mut ratings = HashMap::new();
    if archive_path.try_exists()? {
        let archive = GamesPackage::decode(read_gzip(&archive_path)?.as_slice())?;
        restore_packaged(&mut staged_games, &canonical, &archive);
        let owners = canonical_insight_owners(&staged_games, &canonical);
        for game in archive.games {
            if let Some(&owner) = owners.get(game.orbit_id.as_str())
                && let Some(rating) = game
                    .playstation_rating
                    .filter(|rating| (0.0..=5.0).contains(rating))
            {
                ratings
                    .entry(owner)
                    .and_modify(|previous: &mut f32| *previous = previous.max(rating))
                    .or_insert(rating);
            }
        }
    }
    apply_cached_pages(
        &mut staged_games,
        &canonical,
        &root.join("data/.cache/insight-pages"),
    )?;

    let mut pending = Vec::new();
    let mut ids = HashSet::new();
    let today = Utc::now().date_naive();
    for (position, game) in staged_games.iter().enumerate() {
        if canonical[position] != position
            || !has_route[position]
            || (metacritic(game).is_some() && how_long_to_beat(game).is_some())
        {
            continue;
        }
        let id = game["id"]
            .as_str()
            .filter(|id| {
                id.trim() == *id
                    && !id.contains(['\r', '\n'])
                    && Path::new(id).file_name().and_then(|part| part.to_str()) == Some(id)
            })
            .ok_or("staged game has no valid ID")?;
        if !ids.insert(id) {
            return Err(format!("duplicate staged game ID {id}").into());
        }
        pending.push(PendingGame {
            id: id.to_owned(),
            title: game["title"].as_str().unwrap_or("").to_lowercase(),
            unscored_release: unscored_release(game, today),
            priority: metacritic(game)
                .and_then(score)
                .map(|score| score as f32)
                .or_else(|| ratings.get(&position).map(|rating| rating * 20.0))
                .unwrap_or(-1.0),
        });
    }
    pending.sort_by(|left, right| {
        right
            .unscored_release
            .cmp(&left.unscored_release)
            .then_with(|| right.priority.total_cmp(&left.priority))
            .then_with(|| left.title.cmp(&right.title))
            .then_with(|| left.id.cmp(&right.id))
    });
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    let ids = pending.iter().map(|game| game.id.as_str());
    write_ids(output, ids)?;
    Ok(pending.len())
}

fn write_ids<'a>(path: &Path, ids: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let mut body = String::new();
    for id in ids {
        body.push_str(id);
        body.push('\n');
    }
    let temporary = path.with_extension(format!("txt.{}.tmp", std::process::id()));
    fs::write(&temporary, body)?;
    fs::rename(temporary, path)?;
    Ok(())
}

/// Remove worklist entries whose canonical packaged game has both providers.
fn prune_ids(path: &Path, mut is_complete: impl FnMut(&str) -> Result<bool>) -> Result<usize> {
    let original = match fs::read_to_string(path) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
    };
    let mut remaining = Vec::new();
    let mut removed = 0;
    for id in original.lines().map(str::trim).filter(|id| !id.is_empty()) {
        if is_complete(id)? {
            removed += 1;
        } else {
            remaining.push(id);
        }
    }
    if removed > 0 {
        write_ids(path, remaining)?;
    }
    Ok(removed)
}

/// Prune only after all staged game files and the stage manifest are saved.
pub(crate) fn prune_staged_completed(path: &Path, stage_dir: &Path) -> Result<usize> {
    prune_ids(path, |id| {
        if Path::new(id).file_name().and_then(|part| part.to_str()) != Some(id) {
            return Ok(false);
        }
        let game_path = stage_dir.join(format!("{id}.json"));
        if !game_path.is_file() {
            return Ok(false);
        }
        let game = read_json(&game_path)?;
        Ok(metacritic(&game).is_some() && how_long_to_beat(&game).is_some())
    })
}

/// Drop a game's queued IDs after its complete staged record has been saved.
pub(crate) fn remove_completed_ids(path: &Path, ids: &[&str]) -> Result<usize> {
    prune_ids(path, |candidate| Ok(ids.contains(&candidate)))
}

pub(crate) fn prune_completed(
    path: &Path,
    package: &GamesPackage,
    canonical_by_id: &HashMap<String, String>,
) -> Result<usize> {
    let complete_ids = package
        .games
        .iter()
        .filter(|game| complete(game))
        .map(|game| game.orbit_id.as_str())
        .collect::<HashSet<_>>();
    prune_ids(path, |id| {
        let canonical = canonical_by_id.get(id).map(String::as_str).unwrap_or(id);
        Ok(complete_ids.contains(canonical))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::{gzip, save_json};
    use serde_json::json;

    fn test_directory() -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "orbit-enrichment-queue-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn builder_queues_current_owners_and_merges_existing_provider_coverage() {
        let dir = test_directory();
        let stage = dir.join(".tmp/games");
        let indexes = stage.join("_sources");
        let cache = dir.join("data/.cache/insight-pages");
        fs::create_dir_all(&indexes).unwrap();
        fs::create_dir_all(&cache).unwrap();

        let records = [
            json!({"id": "owner", "title": "Shared Game", "platforms": ["ps5"],
            "catalogues": ["orbit-games"], "metadata": {"insights": {
                "metacritic": {"score": 85, "platform": "ps5"}
            }}}),
            json!({"id": "package-alias", "title": "Shared Game", "platforms": ["ps5"],
                "catalogues": ["pspkg-ps5"], "sourceRefs": ["pspkg-ps5:0"],
                "metadata": {"insights": {"howLongToBeat": {"mainMinutes": 120}}}}),
            json!({"id": "new-id", "legacyIds": ["untitled-old"], "title": "New Game",
                "platforms": ["ps5"], "catalogues": ["orbit-games"],
                "releases": [{"url": "https://example.org/new-game.pkg"}],
                "metadata": {"insights": {"metacritic": {"score": 80, "platform": "ps5"}}}}),
            json!({"id": "cached", "title": "Cache Game", "platforms": ["ps5"],
                "releases": [{"url": "https://example.org/cache-game.pkg"}],
                "catalogues": ["orbit-games"], "metadata": {"releaseDate": "2025-05-01",
                "insights": {"howLongToBeat": {"mainMinutes": 150}}}}),
            json!({"id": "prior", "title": "Prior Game", "platforms": ["ps5"],
                "releases": [{"url": "https://example.org/prior-game.pkg"}],
                "catalogues": ["orbit-games"],
                "metadata": {"insights": {"howLongToBeat": {"mainMinutes": 150}}}}),
            json!({"id": "unscored-release", "title": "Unscored Release", "platforms": ["ps5"],
                "releases": [{"url": "https://example.org/unscored-release.pkg"}],
                "metadata": {"releaseDate": "2025-10-24"}}),
            json!({"id": "unavailable", "title": "Unavailable Game", "platforms": ["ps5"],
                "catalogues": ["orbit-games"], "metadata": {}}),
            json!({"id": "fortnite", "title": "Fortnite", "platforms": ["ps5"],
                "releases": [{"url": "https://example.org/fortnite.pkg"}],
                "catalogues": ["orbit-games"], "metadata": {}}),
        ];
        for record in &records {
            let id = record["id"].as_str().unwrap();
            save_json(&stage.join(format!("{id}.json")), record).unwrap();
        }
        save_json(
            &stage.join("manifest.json"),
            &json!({"outputCounts": {"games": records.len()},
                "sourceCounts": {"pspkgIndexEntries": {"ps4": 0, "ps5": 1}}}),
        )
        .unwrap();
        fs::write(indexes.join("pspkg-ps4.html.gz"), gzip(b"").unwrap()).unwrap();
        fs::write(
            indexes.join("pspkg-ps5.html.gz"),
            gzip(br#"<a href="/ps5/shared-game-4318.html"><span class="gl-t">Shared Game</span></a>"#)
                .unwrap(),
        )
        .unwrap();
        save_json(
            &cache.join("metacritic-cache-game.json"),
            &json!({"checked": 1_796_000_000_u64, "rows": [{
                "title": "Cache Game", "platforms": ["ps5"], "year": 2025,
                "record": {"score": 60, "platform": "ps5"}
            }]}),
        )
        .unwrap();

        let queue = dir.join("data/enrichment-ids.txt");
        assert_eq!(write_enrichment_ids(&dir, &queue).unwrap(), 3);
        assert_eq!(
            fs::read_to_string(&queue).unwrap(),
            "unscored-release\nnew-id\nprior\n"
        );

        let archive = GamesPackage {
            games: vec![Game {
                orbit_id: "prior".into(),
                title: "Prior Game".into(),
                metacritic_platform: Some("ps5".into()),
                metacritic_score: Some(90),
                ..Default::default()
            }],
            ..Default::default()
        };
        fs::write(
            dir.join("data/games.pb.gz"),
            gzip(&archive.encode_to_vec()).unwrap(),
        )
        .unwrap();
        assert_eq!(write_enrichment_ids(&dir, &queue).unwrap(), 2);
        assert_eq!(
            fs::read_to_string(&queue).unwrap(),
            "unscored-release\nnew-id\n"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn current_and_unambiguous_legacy_ids_resolve_to_canonical_owners() {
        let games = [
            json!({"id": "current", "legacyIds": ["old", "ambiguous"]}),
            json!({"id": "alias", "legacyIds": ["old"]}),
            json!({"id": "different", "legacyIds": ["current", "ambiguous"]}),
        ];
        assert_eq!(
            canonical_insight_owners(&games, &[0, 0, 2]),
            HashMap::from([("current", 0), ("alias", 0), ("old", 0), ("different", 2)])
        );
    }

    #[test]
    fn queue_keeps_only_games_missing_a_provider() {
        let dir = test_directory();
        fs::create_dir(&dir).unwrap();
        let queue = dir.join("enrichment-ids.txt");
        fs::write(&queue, "complete\nalias\npartial\nunknown\n").unwrap();
        let staged = dir.join("stage");
        fs::create_dir(&staged).unwrap();
        fs::write(
            staged.join("complete.json"),
            serde_json::to_vec(&json!({
                "metadata": {"insights": {
                    "metacritic": {"score": 90},
                    "howLongToBeat": {"mainMinutes": 600}
                }}
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(prune_staged_completed(&queue, &staged).unwrap(), 1);
        assert_eq!(
            fs::read_to_string(&queue).unwrap(),
            "alias\npartial\nunknown\n"
        );

        let package = GamesPackage {
            games: vec![
                Game {
                    orbit_id: "complete".into(),
                    metacritic_score: Some(90),
                    main_story_hours: Some(10.0),
                    ..Default::default()
                },
                Game {
                    orbit_id: "partial".into(),
                    metacritic_score: Some(80),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let aliases = HashMap::from([("alias".to_string(), "complete".to_string())]);
        assert_eq!(prune_completed(&queue, &package, &aliases).unwrap(), 1);
        assert_eq!(fs::read_to_string(&queue).unwrap(), "partial\nunknown\n");
        assert_eq!(remove_completed_ids(&queue, &["complete"]).unwrap(), 0);
        fs::remove_dir_all(dir).unwrap();
    }
}
