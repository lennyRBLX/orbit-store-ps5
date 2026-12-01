mod addons;
mod collections;
mod games;
mod insights;
mod matcher;
mod titles;

pub(crate) use addons::{addon_types, explicit_release_addon_types};
pub(crate) use collections::group_games;
pub(crate) use insights::{
    apply_cached_pages, apply_cached_pages_for_package, apply_staged_insights,
    clear_mismatched_provider_records, restore_packaged,
};
pub(crate) use matcher::{is_pspkg_game, match_pspkg_entries};
pub(crate) use titles::{
    catalogue_display_base, correct_catalogue_title, full_title_key, normalized_title,
    without_platform_label,
};

use crate::{
    Result,
    collect::{
        InsightFeeds, InsightLookups, insight_feeds,
        insight_pages::PageFetcher,
        insights as insight_sources,
        snapshots::{Snapshots, read_snapshots},
        update::UpdateWindow,
    },
    enrichment_ids::prune_staged_completed,
    io::{read_gzip, read_json, save_json},
    schema::GamesPackage,
};
use prost::Message;
use serde_json::json;
use std::{collections::BTreeSet, fs, path::Path};

fn pruning(dir: &Path, keep: &BTreeSet<String>) -> Result<()> {
    for item in fs::read_dir(dir)? {
        let path = item?.path();
        if path.extension().is_some_and(|s| s == "json")
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| !keep.contains(s))
        {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}
pub fn stage_collections(root: &Path) -> Result<()> {
    let path = root.join(".tmp/games/manifest.json");
    let mut manifest = read_json(&path)?;
    let counts = collections::build(root)?;
    manifest["outputCounts"]
        .as_object_mut()
        .ok_or("manifest lacks outputCounts")?
        .extend(counts.as_object().unwrap().clone());
    save_json(&path, &manifest)?;
    println!("{counts}");
    Ok(())
}

pub fn stage_games(root: &Path) -> Result<()> {
    stage_games_with_feeds(root, None, false)
}

pub fn stage_games_with_feeds(
    root: &Path,
    feeds: Option<&InsightFeeds>,
    offline: bool,
) -> Result<()> {
    stage_games_with_sources(root, feeds, None, offline)
}

pub fn stage_games_with_sources(
    root: &Path,
    feeds: Option<&InsightFeeds>,
    lookups: Option<&InsightLookups>,
    offline: bool,
) -> Result<()> {
    stage_with_sources(root, feeds, lookups, offline, None)
}

pub fn stage_catalogue_update(
    root: &Path,
    feeds: Option<&InsightFeeds>,
    lookups: Option<&InsightLookups>,
    offline: bool,
    window: &UpdateWindow,
) -> Result<()> {
    stage_with_sources(root, feeds, lookups, offline, Some(window))
}

fn stage_with_sources(
    root: &Path,
    feeds: Option<&InsightFeeds>,
    lookups: Option<&InsightLookups>,
    offline: bool,
    window: Option<&UpdateWindow>,
) -> Result<()> {
    let dir = root.join(".tmp/games");
    let Snapshots {
        data,
        mut sources,
        revisions,
        counts: input,
        pspkg_entries,
    } = read_snapshots(&dir)?;
    let update = window
        .map(|window| window.select(&data, &pspkg_entries, &root.join("data/.cache")))
        .transpose()?;
    let snapshots = insight_sources::read(&dir.join("_sources"), &mut sources)?;
    let fetched = feeds
        .map(|feeds| insight_feeds::read(root, feeds, offline, &mut sources))
        .transpose()?
        .unwrap_or_default();
    let mut fetcher = lookups
        .map(|settings| PageFetcher::new(root, settings, offline))
        .transpose()?;
    let archive_path = root.join("data/games.pb.gz");
    let archived = if archive_path.is_file() {
        Some(GamesPackage::decode(read_gzip(&archive_path)?.as_slice())?)
    } else {
        None
    };
    let outputs = games::build(
        &dir,
        &data,
        pspkg_entries,
        &snapshots,
        &fetched,
        archived.as_ref(),
        &root.join("data/.cache/insight-pages"),
        lookups.zip(fetcher.as_mut()),
        update.as_ref(),
    )?;
    if let Some(fetcher) = &fetcher {
        sources["individualInsightLookups"] = fetcher.stats();
    }
    let mut manifest = json!({
        "schemaVersion": 1,
        "generatedAt": chrono::Utc::now().to_rfc3339(),
        "sources": sources,
        "sourceRevisions": revisions,
        "sourceCounts": input,
        "outputCounts": outputs,
        "notes": [
            "Official feed snapshots retain original rows; derived snapshots group games and add-ons by ID.",
            "Game releases merge by platform and exact URL; each row keeps source references.",
            "Metacritic and HowLongToBeat snapshots fill missing provider records after game grouping.",
            "Configured insight feeds fill gaps after the pinned snapshots.",
            "Individual lookups verify titles and platforms for remaining gaps.",
            "Franchise collections use conservative title matching and explicit series names."
        ]
    });
    if let Some(update) = update {
        manifest["catalogueUpdate"] = serde_json::to_value(update)?;
    }
    save_json(&dir.join("manifest.json"), &manifest)?;
    if let Some(path) = lookups.and_then(|settings| settings.game_order_path.as_deref()) {
        let removed = prune_staged_completed(path, &dir)?;
        if removed > 0 {
            eprintln!("Removed {removed} completed IDs from {}", path.display());
        }
    }
    println!("{}", json!({"sourceCounts":input,"outputCounts":outputs}));
    Ok(())
}
