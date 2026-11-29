use std::collections::{BTreeMap, BTreeSet};

use regex::Regex;
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug)]
pub struct PspkgEntry {
    pub platform: String,
    pub index_id: String,
    pub title: String,
    pub page_url: String,
    pub ordinal: usize,
}

pub fn parse_pspkg_index(html: &str, platform: &str) -> Result<Vec<PspkgEntry>, String> {
    let anchor = Regex::new(r#"(?is)<a\s+[^>]*href="(/ps[45]/[^"<>]+?-\d+\.html)"[^>]*>.*?<span\s+[^>]*class="gl-t"[^>]*>(.*?)</span>"#)
        .map_err(|error| error.to_string())?;
    let id = Regex::new(r"-(\d+)\.html$").map_err(|error| error.to_string())?;
    let mut entries = Vec::new();
    for cap in anchor.captures_iter(html) {
        let href = &cap[1];
        if !href.starts_with(&format!("/{platform}/")) {
            continue;
        }
        let Some(index_id) = id.captures(href).map(|match_| match_[1].to_string()) else {
            continue;
        };
        let title = html_escape::decode_html_entities(&cap[2])
            .trim()
            .to_string();
        if title.is_empty() {
            continue;
        }
        entries.push(PspkgEntry {
            platform: platform.to_string(),
            index_id,
            title,
            page_url: format!("https://pspkg.com{href}"),
            ordinal: entries.len(),
        });
    }
    let unique: BTreeSet<_> = entries
        .iter()
        .map(|entry| entry.page_url.as_str())
        .collect();
    if unique.len() != entries.len() {
        return Err(format!("duplicate {platform} PSPKG index URLs"));
    }
    Ok(entries)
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

fn roman_number(token: &str) -> Option<&'static str> {
    match token {
        "i" => Some("1"),
        "ii" => Some("2"),
        "iii" => Some("3"),
        "iv" => Some("4"),
        "v" => Some("5"),
        "vi" => Some("6"),
        "vii" => Some("7"),
        "viii" => Some("8"),
        "ix" => Some("9"),
        "x" => Some("10"),
        "xi" => Some("11"),
        "xii" => Some("12"),
        "xiii" => Some("13"),
        "xiv" => Some("14"),
        "xv" => Some("15"),
        _ => None,
    }
}

pub fn normalized_title(title: &str) -> String {
    let lower = title
        .nfkd()
        .filter(|c| !matches!(*c, '™' | '®' | '©' | '\u{0300}'..='\u{036f}'))
        .collect::<String>()
        .to_lowercase();
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in lower.chars() {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else if ch == '\'' || ch == '’' {
            continue;
        } else if ch == '&' {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            words.push("and".to_string());
        } else if !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    if words.first().map(String::as_str) == Some("gta") {
        words.splice(0..1, ["grand", "theft", "auto"].map(str::to_string));
    } else if words.first().map(String::as_str) == Some("rdr") {
        words.splice(0..1, ["red", "dead", "redemption"].map(str::to_string));
    } else if words.first().map(String::as_str) == Some("tlou") {
        words.splice(0..1, ["the", "last", "of", "us"].map(str::to_string));
    }
    if let Some(last) = words.last_mut()
        && let Some(number) = roman_number(last)
    {
        *last = number.to_string();
    }
    for suffix in [
        ["digital", "deluxe", "edition"].as_slice(),
        ["game", "of", "the", "year", "edition"].as_slice(),
        ["standard", "edition"].as_slice(),
        ["deluxe", "edition"].as_slice(),
        ["ultimate", "edition"].as_slice(),
        ["gold", "edition"].as_slice(),
        ["complete", "edition"].as_slice(),
        ["definitive", "edition"].as_slice(),
        ["premium", "edition"].as_slice(),
        ["special", "edition"].as_slice(),
    ] {
        if words.len() > suffix.len()
            && words[words.len() - suffix.len()..]
                .iter()
                .map(String::as_str)
                .eq(suffix.iter().copied())
        {
            words.truncate(words.len() - suffix.len());
            break;
        }
    }
    if words.len() > 2 && matches!(words.last().map(String::as_str), Some("ps4" | "ps5")) {
        words.pop();
    }
    words.join(" ")
}

pub fn title_keys(title: &str) -> Vec<String> {
    let full = normalized_title(title);
    let base = normalized_title(&strip_parenthetical_suffix(title));
    if base != full && !base.is_empty() {
        vec![full, base]
    } else {
        vec![full]
    }
}

fn qualifier_year(title: &str) -> Option<&str> {
    let suffix = Regex::new(r"[\[(]\s*((?:19|20)\d{2})\s*[\])]\s*$").expect("valid year regex");
    suffix
        .captures(title)
        .and_then(|capture| capture.get(1).map(|year| year.as_str()))
}

fn supports_qualified_year(game: &Value, year: &str) -> bool {
    if string_field(game, "title").contains(year) {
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

fn string_field<'a>(game: &'a Value, key: &str) -> &'a str {
    game.get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn aliases(value: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(title) = value.get("title").and_then(Value::as_str) {
        out.push(title.to_string());
    }
    if let Some(extra) = value.get("aliases").and_then(Value::as_array) {
        out.extend(extra.iter().filter_map(Value::as_str).map(str::to_string));
    }
    out
}

pub fn is_anchor(value: &Value) -> bool {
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

pub fn anchor_index(games: &[Value]) -> BTreeMap<String, Vec<usize>> {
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

pub fn high_confidence_match(
    entry: &PspkgEntry,
    lookup: &BTreeMap<String, Vec<usize>>,
    games: &[Value],
) -> Option<(usize, bool)> {
    for (position, key) in title_keys(&entry.title).into_iter().enumerate() {
        let Some(found) = lookup.get(&key) else {
            continue;
        };
        let mut candidates = found.clone();
        candidates.sort_unstable();
        candidates.dedup();
        if let Some(year) = qualifier_year(&entry.title) {
            candidates.retain(|index| supports_qualified_year(&games[*index], year));
        }
        if candidates.len() > 1 {
            let platform_matches: Vec<_> = candidates
                .iter()
                .copied()
                .filter(|index| {
                    games[*index]
                        .get("platforms")
                        .and_then(Value::as_array)
                        .is_some_and(|platforms| {
                            platforms
                                .iter()
                                .any(|platform| platform.as_str() == Some(&entry.platform))
                        })
                })
                .collect();
            if !platform_matches.is_empty() {
                candidates = platform_matches;
            }
        }
        if candidates.len() == 1 {
            return Some((candidates[0], position > 0));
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
        assert_eq!(resolve("Grand Theft Auto Vice City"), Some((1, false)));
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
}
