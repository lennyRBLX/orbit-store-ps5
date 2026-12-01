use super::titles::{
    full_title_key, normalized_title, reviewed_catalogue_title, without_platform_label,
};
use crate::{
    Result,
    collect::{
        pspkg::PspkgEntry,
        staged::{game_id, string, strings},
    },
    qualify::game_metadata::title_ids,
    schema::{MatchConfidence, PlayStationPackageIndex},
};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    sync::LazyLock,
};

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

pub(crate) fn is_pspkg_game(platform: &str, title: &str) -> bool {
    // These index entries describe extras or mods for existing games.
    let excluded: &[&str] = match platform {
        "ps4" => &[
            "God of War - Digital Comic Issue 0",
            "eFootball PES 2019 MEGA PATCH LEGENDS Cracks Legends",
            "eFootball PES 2026 Monster Patch",
            "eFootball PES 21 DAENG PATCH SEASON SUMMER 2026 v1.50",
            "eFootball PES monster patch 27",
            "Grand Theft Auto San Andreas Ben 10",
            "Grand Theft Auto San Andreas Deadpool",
            "Grand Theft Auto San Andreas Minecraft",
            "Grand Theft Auto San Andreas SONIC RINGS",
            "Minecraft TGM",
            "PES 2027 PS2",
            "PES 6 Captain Tsubasa",
            "PES 6 Zidane Edition",
            "PES eFootball DEMISAN PATCH 2026 ALPHA",
            "PES eFootball UFL 2.0",
            "Resident Evil 4 666 (hard mod)",
        ],
        "ps5" => &["PES 2027 PS2"],
        _ => &[],
    };
    !excluded
        .iter()
        .any(|entry| entry.eq_ignore_ascii_case(title))
}

fn reviewed_aliases(games: &[Value]) -> Vec<usize> {
    let by_id: HashMap<_, _> = games
        .iter()
        .enumerate()
        .map(|(index, game)| (string(game, "id"), index))
        .collect();
    let mut by_legacy_id = HashMap::new();
    for (index, game) in games.iter().enumerate() {
        for legacy in strings(game.get("legacyIds")) {
            by_legacy_id
                .entry(legacy)
                .and_modify(|owner| {
                    if *owner != Some(index) {
                        *owner = None;
                    }
                })
                .or_insert(Some(index));
        }
    }
    let resolve = |id: &str| {
        by_id
            .get(id)
            .copied()
            .or_else(|| by_legacy_id.get(id).copied().flatten())
    };
    let mut canonical: Vec<_> = (0..games.len()).collect();
    for line in include_str!("catalogue-aliases.tsv").lines() {
        let mut fields = line.split('\t');
        let (Some(alias), Some(target)) = (fields.next(), fields.next()) else {
            continue;
        };
        let index_only = fields.next() == Some("index-only");
        if let (Some(alias), Some(target)) = (resolve(alias), resolve(target))
            && matches!(games[alias]["platforms"][0].as_str(), Some("ps4" | "ps5"))
            && games[alias]["platforms"] == games[target]["platforms"]
            && (is_anchor(&games[target])
                || (index_only
                    && full_title_key(string(&games[alias], "title"))
                        == full_title_key(string(&games[target], "title"))))
        {
            canonical[alias] = target;
        }
    }
    // Localized packages with different CUSA IDs for the same PS4 release.
    const REGIONAL_PACKAGES: &[(&str, &str)] =
        &[("CUSA27159", "CUSA27305"), ("CUSA13348", "CUSA15972")];
    let by_title_id: HashMap<_, _> = games
        .iter()
        .enumerate()
        .filter(|(_, game)| game["platforms"][0] == "ps4")
        .flat_map(|(index, game)| title_ids(game).into_iter().map(move |id| (id, index)))
        .collect();
    for (alias, target) in REGIONAL_PACKAGES {
        if let (Some(&alias), Some(&target)) = (by_title_id.get(*alias), by_title_id.get(*target))
            && full_title_key(string(&games[alias], "title"))
                == full_title_key(string(&games[target], "title"))
        {
            canonical[alias] = canonical[target];
        }
    }
    canonical
}

fn release_year(game: &Value) -> Option<u16> {
    string(&game["metadata"], "releaseDate")
        .get(..4)?
        .parse()
        .ok()
}

fn merge_cross_platform_aliases(games: &[Value], canonical: &mut [usize]) {
    let mut by_title = BTreeMap::<_, [Vec<usize>; 2]>::new();
    for (index, game) in games.iter().enumerate() {
        if canonical[index] != index {
            continue;
        }
        let (platform, suffix) = match game["platforms"][0].as_str() {
            Some("ps4") => (0, " ps4"),
            Some("ps5") => (1, " ps5"),
            _ => continue,
        };
        let title = full_title_key(without_platform_label(string(game, "title")));
        let title = title.strip_suffix(suffix).unwrap_or(&title);
        if !title.is_empty() {
            by_title.entry(title.to_owned()).or_default()[platform].push(index);
        }
    }
    let mut cross_platform = HashMap::new();
    for [ps4_games, ps5_games] in by_title.values() {
        let ([ps4], [ps5]) = (ps4_games.as_slice(), ps5_games.as_slice()) else {
            continue;
        };
        let (ps4_game, ps5_game) = (&games[*ps4], &games[*ps5]);
        let ps4_ids = title_ids(ps4_game);
        let ps5_ids = title_ids(ps5_game);
        // This pair is a verified port despite the gap between release years.
        let reviewed = ps4_ids.iter().any(|id| id == "CUSA10960")
            && ps5_ids.iter().any(|id| id == "PPSA35154");
        let same_package = ps4_ids.iter().any(|id| ps5_ids.contains(id));
        let releases_compatible = release_year(ps4_game)
            .zip(release_year(ps5_game))
            .is_none_or(|(ps4, ps5)| ps4.abs_diff(ps5) <= 2);
        if reviewed || same_package || releases_compatible {
            cross_platform.insert(*ps4, *ps5);
        }
    }
    for owner in canonical {
        if let Some(&ps5) = cross_platform.get(owner) {
            *owner = ps5;
        }
    }
}

type IndexBuild = (Vec<usize>, Vec<Vec<PlayStationPackageIndex>>, Vec<Value>);

pub(crate) fn match_pspkg_entries(entries: Vec<PspkgEntry>, games: &[Value]) -> Result<IndexBuild> {
    let owners = pspkg_index_owners(games);
    let lookup = anchor_index(games);
    let reviewed = reviewed_aliases(games);
    let mut canonical = reviewed.clone();
    let mut matched_entries = Vec::new();
    for entry in entries {
        if !is_pspkg_game(&entry.platform, &entry.title) {
            continue;
        }
        let owner = *owners
            .get(&(entry.platform.clone(), entry.ordinal))
            .ok_or_else(|| {
                format!(
                    "PSPKG row has no extracted game: {}:{}",
                    entry.platform, entry.ordinal
                )
            })?;
        let (selected, confidence) = if reviewed[owner] != owner {
            (reviewed[owner], MatchConfidence::Alias)
        } else if is_anchor(&games[owner]) {
            (owner, MatchConfidence::Source)
        } else if let Some((candidate, stripped)) = high_confidence_match(&entry, &lookup, games) {
            let name = string(&games[candidate], "title");
            let confidence = if entry.title.eq_ignore_ascii_case(name) {
                MatchConfidence::ExactName
            } else if stripped || entry.title.to_ascii_lowercase().starts_with("gta ") {
                MatchConfidence::Alias
            } else {
                MatchConfidence::NormalizedName
            };
            (reviewed[candidate], confidence)
        } else {
            (owner, MatchConfidence::Source)
        };
        if canonical[owner] != owner && canonical[owner] != selected {
            return Err(format!("conflicting PSPKG matches for {}", game_id(&games[owner])).into());
        }
        canonical[owner] = selected;
        matched_entries.push((owner, entry, confidence));
    }
    merge_cross_platform_aliases(games, &mut canonical);

    let mut indexes_by_game = vec![Vec::new(); games.len()];
    let mut matched = Vec::new();
    for (owner, entry, confidence) in matched_entries {
        let selected = canonical[owner];
        let confidence = if games[selected]["platforms"][0] != entry.platform {
            MatchConfidence::Alias
        } else {
            confidence
        };
        if selected != owner {
            matched.push(
                json!({"platform": entry.platform, "indexId": entry.index_id,
                "indexTitle": entry.title, "canonicalGameId": game_id(&games[selected]),
                "canonicalTitle": string(&games[selected], "title")}),
            );
        }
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

fn strip_parenthetical_suffix(title: &str) -> String {
    let suffix = Regex::new(r"\s*(?:\([^)]*\)|\[[^]]*\])\s*$").expect("valid suffix regex");
    let mut base = title.trim().to_string();
    while let Some(found) = suffix.find(&base) {
        base.truncate(found.start());
        base = base.trim().to_string();
    }
    base
}

fn title_keys(title: &str) -> Vec<String> {
    let full = normalized_title(title);
    let base = normalized_title(&strip_parenthetical_suffix(title));
    if base != full && !base.is_empty() {
        vec![full, base]
    } else {
        vec![full]
    }
}

pub(super) fn qualifier_year(title: &str) -> Option<&str> {
    static SUFFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[\[(]\s*((?:19|20)\d{2})\s*[\])]\s*$").expect("valid year regex")
    });
    SUFFIX
        .captures(title)
        .and_then(|capture| capture.get(1).map(|year| year.as_str()))
}

fn supports_qualified_year(game: &Value, year: &str) -> bool {
    if string(game, "title").contains(year) {
        return true;
    }
    if game
        .get("metadata")
        .and_then(|metadata| metadata.get("releaseDate"))
        .and_then(Value::as_str)
        .is_some_and(|date| date.starts_with(year))
    {
        return true;
    }
    game.get("releaseDates")
        .and_then(Value::as_object)
        .is_some_and(|dates| {
            dates
                .values()
                .filter_map(Value::as_str)
                .any(|date| date.starts_with(year))
        })
}

fn aliases(value: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(title) = value.get("title").and_then(Value::as_str) {
        out.push(title.to_string());
    }
    if let Some(extra) = value.get("aliases").and_then(Value::as_array) {
        out.extend(extra.iter().filter_map(Value::as_str).map(str::to_string));
    }
    out
}

fn is_anchor(value: &Value) -> bool {
    value
        .get("catalogues")
        .and_then(Value::as_array)
        .is_some_and(|sources| {
            sources
                .iter()
                .filter_map(Value::as_str)
                .any(|source| !source.starts_with("pspkg-"))
        })
        || value
            .get("titleIds")
            .and_then(Value::as_object)
            .is_some_and(|ids| {
                ids.values()
                    .any(|value| value.as_array().is_some_and(|rows| !rows.is_empty()))
            })
}

fn anchor_index(games: &[Value]) -> BTreeMap<String, Vec<usize>> {
    let mut lookup: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (index, game) in games.iter().enumerate() {
        if !is_anchor(game) {
            continue;
        }
        for alias in aliases(game) {
            for key in title_keys(&alias) {
                if !key.is_empty() {
                    let candidates = lookup.entry(key).or_default();
                    if !candidates.contains(&index) {
                        candidates.push(index);
                    }
                }
            }
        }
    }
    lookup
}

fn high_confidence_match(
    entry: &PspkgEntry,
    lookup: &BTreeMap<String, Vec<usize>>,
    games: &[Value],
) -> Option<(usize, bool)> {
    let corrected = reviewed_catalogue_title(&entry.title).map(normalized_title);
    for (position, key) in title_keys(&entry.title)
        .into_iter()
        .chain(corrected)
        .enumerate()
    {
        let Some(found) = lookup.get(&key) else {
            continue;
        };
        let year = qualifier_year(&entry.title);
        let mut candidates = found.iter().copied().filter(|&index| {
            let game = &games[index];
            game["platforms"]
                .as_array()
                .is_some_and(|platforms| platforms.iter().any(|p| p == &entry.platform))
                && year.is_none_or(|year| supports_qualified_year(game, year))
        });
        if let (Some(candidate), None) = (candidates.next(), candidates.next()) {
            return Some((candidate, position > 0));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(title: &str, platform: &str) -> PspkgEntry {
        PspkgEntry {
            platform: platform.into(),
            index_id: "1".into(),
            title: title.into(),
            page_url: String::new(),
            ordinal: 0,
        }
    }

    #[test]
    fn gta_vi_alias_matches_without_matching_vice_city() {
        let games = vec![
            serde_json::json!({"title":"Grand Theft Auto VI","aliases":[],"catalogues":["padrino-upstream"],"platforms":["ps5"]}),
            serde_json::json!({"title":"Grand Theft Auto Vice City","aliases":[],"catalogues":["orbit-games"],"platforms":["ps4"]}),
        ];
        let lookup = anchor_index(&games);
        let resolve = |title| high_confidence_match(&entry(title, "ps5"), &lookup, &games);
        assert_eq!(resolve("Grand Theft Auto VI (GTA 6)"), Some((0, true)));
        assert_eq!(resolve("GTA VI"), Some((0, false)));
        assert_eq!(resolve("Grand Theft Auto Vice City"), None);
        assert_eq!(
            high_confidence_match(&entry("Grand Theft Auto Vice City", "ps4"), &lookup, &games),
            Some((1, false))
        );
    }

    #[test]
    fn year_qualified_titles_do_not_merge_distinct_releases() {
        let games = vec![
            serde_json::json!({"title":"Star Wars Battlefront II","metadata":{"releaseDate":"2017-11-17"},"catalogues":["orbit-games"],"platforms":["ps4"]}),
            serde_json::json!({"title":"DOOM 2 (1994)","metadata":{"releaseDate":"2019-07-26"},"catalogues":["orbit-games"],"platforms":["ps4"]}),
        ];
        let lookup = anchor_index(&games);
        let resolve = |title| high_confidence_match(&entry(title, "ps4"), &lookup, &games);
        assert_eq!(resolve("Star Wars Battlefront II (2005)"), None);
        assert_eq!(resolve("DOOM 2 (1994)"), Some((1, false)));
    }

    #[test]
    fn reviewed_aliases_keep_game_indexes_and_skip_the_comic() {
        let games = vec![
            json!({"id":"god-of-war", "title":"God of War", "platforms":["ps4"], "catalogues":["orbit-games"]}),
            json!({"id":"god-of-war-2018", "title":"God of War 2018", "platforms":["ps4"], "sourceRefs":["pspkg-ps4:0"]}),
            json!({"id":"god-of-war-iii-remastered", "title":"God of War III Remastered", "platforms":["ps4"], "catalogues":["orbit-games"]}),
            json!({"id":"god-of-war-3-remastered", "title":"God of War 3 Remastered", "platforms":["ps4"], "sourceRefs":["pspkg-ps4:1"]}),
        ];
        let entries = [
            "God of War 2018",
            "God of War 3 Remastered",
            "God of War - Digital Comic Issue 0",
        ]
        .into_iter()
        .enumerate()
        .map(|(ordinal, title)| PspkgEntry {
            ordinal,
            index_id: ordinal.to_string(),
            ..entry(title, "ps4")
        })
        .collect();
        let (canonical, indexes, matches) = match_pspkg_entries(entries, &games).unwrap();
        assert_eq!(canonical, [0, 0, 2, 2]);
        assert_eq!(matches.len(), 2);
        assert_eq!(indexes[0][0].catalogue_title, "God of War 2018");
        assert_eq!(indexes[2][0].catalogue_title, "God of War 3 Remastered");
        assert!(indexes[1].is_empty() && indexes[3].is_empty());
    }

    #[test]
    fn reviewed_aliases_require_the_same_platform_and_a_canonical_record() {
        let mut games = vec![
            json!({"id":"alan-wake-ii", "platforms":["ps5"], "catalogues":["pegasus-pfs"]}),
            json!({"id":"alan-wake-2", "platforms":["ps4"], "catalogues":["orbit-games"]}),
        ];
        assert_eq!(reviewed_aliases(&games), [0, 1]);
        games[1]["platforms"] = json!(["ps5"]);
        assert_eq!(reviewed_aliases(&games), [1, 1]);
        assert_eq!(reviewed_aliases(&games[..1]), [0]);
    }

    #[test]
    fn verified_store_edition_names_find_the_base_game_within_platform() {
        let games = [
            json!({
                "id": "ark-survival-evolved", "title": "ARK: Survival Evolved",
                "platforms": ["ps4"], "titleIds": {"ps4": ["CUSA06782"]},
            }),
            json!({
                "id": "ark-ultimate-survivor-edition", "title": "ARK: Survival Evolved",
                "platforms": ["ps4"], "sourceRefs": ["pspkg-ps4:0"],
            }),
            json!({
                "id": "ark-survival-ascended", "title": "ARK: Survival Ascended",
                "platforms": ["ps5"], "titleIds": {"ps5": ["PPSA16810"]},
            }),
        ];
        let index = entry("ARK Ultimate Survivor Edition", "ps4");
        let (canonical, indexes, _) = match_pspkg_entries(vec![index], &games).unwrap();
        assert_eq!(canonical, [0, 0, 2]);
        assert_eq!(
            indexes[0][0].catalogue_title,
            "ARK Ultimate Survivor Edition"
        );
    }

    #[test]
    fn cross_platform_merges_keep_indexes_on_their_original_platforms() {
        let mut games = vec![
            json!({
                "id": "hello-neighbor-ps4", "title": "Hello Neighbor", "platforms": ["ps4"],
                "titleIds": {"ps4": ["CUSA10960"]}, "sourceRefs": ["pspkg-ps4:0"],
                "releases": [{"url": "https://example.test/ps4"}],
            }),
            json!({
                "id": "hello-neighbor", "title": "Hello Neighbor", "platforms": ["ps5"],
                "titleIds": {"ps5": ["PPSA35154"]}, "sourceRefs": ["pspkg-ps5:0"],
                "releases": [{"url": "https://example.test/ps5"}],
            }),
            json!({
                "id": "simulator-ps4", "title": "Simulator PS4", "platforms": ["ps4"],
                "sourceRefs": ["pspkg-ps4:1"],
                "releases": [{"url": "https://pspkg.com/ps4/simulator"}],
            }),
            json!({
                "id": "simulator", "title": "Simulator", "platforms": ["ps5"],
                "releases": [{"url": "https://example.test/simulator"}],
            }),
        ];
        let entries = vec![
            entry("Hello Neighbor", "ps4"),
            entry("Hello Neighbor", "ps5"),
            PspkgEntry {
                ordinal: 1,
                index_id: "2".into(),
                ..entry("Simulator", "ps4")
            },
        ];
        let (canonical, indexes, matches) = match_pspkg_entries(entries.clone(), &games).unwrap();
        assert_eq!(canonical, [1, 1, 3, 3]);
        assert_eq!(indexes[1].len(), 2);
        assert_eq!(indexes[1][0].platform, "ps4");
        assert_eq!(indexes[1][1].platform, "ps5");
        assert_eq!(indexes[3][0].platform, "ps4");
        assert_eq!(matches.len(), 2);

        games[2]["releases"] = json!([{"url": "https://example.test/own-ps4-version"}]);
        let (canonical, _, _) = match_pspkg_entries(entries.clone(), &games).unwrap();
        assert_eq!(canonical, [1, 1, 3, 3]);

        games[2]["releases"] = json!([]);
        games[2]["metadata"] = json!({"releaseDate": "2015-01-01"});
        games[3]["metadata"] = json!({"releaseDate": "2026-01-01"});
        let (canonical, _, _) = match_pspkg_entries(entries, &games).unwrap();
        assert_eq!(canonical, [1, 1, 2, 3]);
    }
}
