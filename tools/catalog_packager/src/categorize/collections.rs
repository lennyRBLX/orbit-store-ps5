const FRANCHISES: &[&str] = &[
    "Assassin's Creed",
    "Call of Duty",
    "Final Fantasy",
    "Resident Evil",
    "The Last of Us",
    "Grand Theft Auto",
    "God of War",
    "Marvel's Spider-Man",
    "Spider-Man",
    "Horizon",
    "Like a Dragon",
    "Yakuza",
    "Uncharted",
    "Tomb Raider",
    "Far Cry",
    "Battlefield",
    "Mortal Kombat",
    "Street Fighter",
    "Tekken",
    "Need for Speed",
    "Gran Turismo",
    "Red Dead Redemption",
    "Persona",
    "Kingdom Hearts",
    "Dark Souls",
    "Monster Hunter",
    "Dragon Ball",
    "Naruto",
    "One Piece",
    "Sonic",
    "Crash Bandicoot",
    "Ratchet & Clank",
    "Silent Hill",
    "Dead Space",
    "Mass Effect",
    "Dragon Age",
    "Watch Dogs",
    "Borderlands",
    "BioShock",
    "The Witcher",
    "Metal Gear",
    "Devil May Cry",
    "Dying Light",
    "Alan Wake",
    "NBA 2K",
    "WWE 2K",
    "MLB The Show",
    "Madden NFL",
    "Just Dance",
    "The Sims",
    "Hitman",
    "DOOM",
    "Wolfenstein",
    "Darksiders",
    "Saints Row",
    "The Crew",
    "Diablo",
    "Warhammer",
    "Star Wars",
    "Star Trek",
    "LEGO",
    "F1",
    "FIFA",
    "EA Sports FC",
    "Minecraft",
    "Batman",
    "Prince of Persia",
    "Tales of",
    "Ys",
    "Atelier",
    "Disgaea",
    "Dragon Quest",
    "Castlevania",
    "Mega Man",
    "Shin Megami Tensei",
    "Ni no Kuni",
    "Little Nightmares",
    "Five Nights at Freddy's",
];
use super::{
    pruning,
    titles::{casefold, grouping_key, slug},
};
use crate::{
    Result,
    io::{read_json, save_json},
};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::Path,
    sync::LazyLock,
};

pub fn build(root: &Path) -> Result<Value> {
    let game_dir = root.join(".tmp/games");
    let mut games = Vec::new();
    for item in fs::read_dir(&game_dir)? {
        let path = item?.path();
        if path.extension().is_some_and(|s| s == "json")
            && path.file_name().is_some_and(|s| s != "manifest.json")
        {
            let game = read_json(&path)?;
            games.push((
                game["id"].as_str().ok_or("missing game ID")?.to_string(),
                game["title"].as_str().ok_or("missing title")?.to_string(),
            ));
        }
    }
    let output = root.join(".tmp/collections");
    fs::create_dir_all(&output)?;
    let mut written = BTreeSet::new();
    let mut member_count = 0;
    for (id, name, members) in group_games(games) {
        member_count += members.len();
        let members: Vec<_> = members
            .into_iter()
            .map(|(id, title)| json!({"id":id,"title":title,"file":format!("games/{id}.json")}))
            .collect();
        save_json(
            &output.join(format!("{id}.json")),
            &json!({"id":id,"name":name,"games":members}),
        )?;
        written.insert(id);
    }
    pruning(&output, &written)?;
    Ok(json!({"collections":written.len(),"gamesInCollections":member_count}))
}

type Group = (String, String, Vec<(String, String)>);

pub(crate) fn group_games(mut games: Vec<(String, String)>) -> Vec<Group> {
    games.sort_by_cached_key(|(id, title)| (casefold(title), id.clone()));
    let mut counts = HashMap::new();
    let titles: BTreeSet<_> = games.iter().map(|(_, title)| grouping_key(title)).collect();
    for normal in titles {
        let mut prefix = String::new();
        for word in normal.split_whitespace() {
            if !prefix.is_empty() {
                prefix.push(' ');
            }
            prefix.push_str(word);
            *counts.entry(prefix.clone()).or_insert(0usize) += 1;
        }
    }
    static SERIES: LazyLock<Vec<(String, &'static str)>> = LazyLock::new(|| {
        let mut names = FRANCHISES.to_vec();
        names.sort_by_key(|s| std::cmp::Reverse(s.len()));
        names.iter().map(|s| (grouping_key(s), *s)).collect()
    });
    static BASE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(.+?)\s*(?::|\s+[2-9]\b|\s+(?:ii|iii|iv|v|vi)\b)").unwrap()
    });
    let mut groups: BTreeMap<String, (BTreeSet<String>, Vec<(String, String)>)> = BTreeMap::new();
    for (id, title) in games {
        let normalized = grouping_key(&title);
        let known = SERIES
            .iter()
            .find(|(prefix, _)| {
                normalized == *prefix
                    || normalized
                        .strip_prefix(prefix.as_str())
                        .is_some_and(|rest| rest.starts_with(' '))
            })
            .map(|(_, name)| *name);
        let inferred = || {
            let cap = BASE.captures(&title)?;
            let name = cap.get(1)?.as_str().trim_matches([' ', '-', ':']);
            let key = grouping_key(name);
            (key.chars().count() >= 5 && counts.get(&key).copied().unwrap_or(0) >= 2)
                .then_some(name)
        };
        if let Some(name) = known.or_else(inferred) {
            let (names, members) = groups.entry(slug(name)).or_default();
            names.insert(name.to_owned());
            members.push((id, title));
        }
    }
    let mut franchises = Vec::new();
    for (id, (names, members)) in groups {
        let titles: BTreeSet<_> = members
            .iter()
            .map(|(_, title)| grouping_key(title))
            .collect();
        if titles.len() < 2 {
            continue;
        }
        let name = names
            .iter()
            .max_by_key(|n| {
                (
                    FRANCHISES.contains(&n.as_str()),
                    n.to_uppercase() != n.as_str(),
                    !n.contains('™'),
                    n.chars().count(),
                )
            })
            .unwrap();
        franchises.push((id, name.clone(), members));
    }
    franchises
}
