use super::insights::{
    Row, critic_row, metacritic_platform, minutes, playtime_platform, playtime_row, year,
};
use crate::Result;
use regex::Regex;
use serde_json::Value;
use std::{collections::BTreeMap, sync::LazyLock};

fn embedded(html: &str, id: &str) -> Result<Value> {
    static SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<script\b[^>]*\sid\s*=\s*["'](__NUXT_DATA__|__NEXT_DATA__)["'][^>]*>(.*?)</script\s*>"#).unwrap()
    });
    let payload = SCRIPT
        .captures_iter(html)
        .find(|script| script[1].eq_ignore_ascii_case(id))
        .ok_or("game page is missing its data script")?;
    Ok(serde_json::from_str(&payload[2])?)
}

// A Metacritic page stores the game payload in Nuxt's indexed JSON table. Read
// only the product and platform fields so unrelated reviews never enter staging.
struct Nuxt<'a> {
    table: &'a [Value],
}

impl<'a> Nuxt<'a> {
    fn resolve(&self, reference: &Value) -> Option<&'a Value> {
        let mut reference = reference.as_u64()?;
        for _ in 0..8 {
            let value = self.table.get(usize::try_from(reference).ok()?)?;
            if let Some([kind, inner]) = value.as_array().map(Vec::as_slice)
                && matches!(
                    kind.as_str(),
                    Some("Reactive" | "ShallowReactive" | "Ref" | "ShallowRef")
                )
            {
                reference = inner.as_u64()?;
            } else {
                return Some(value);
            }
        }
        None
    }

    fn field(&self, node: &Value, key: &str) -> Option<&'a Value> {
        self.resolve(node.get(key)?)
    }

    fn text(&self, node: &Value, key: &str) -> Option<&'a str> {
        self.field(node, key)?.as_str()
    }
}

pub(super) fn metacritic(html: &str, slug: &str) -> Result<Vec<Row>> {
    let payload = embedded(html, "__NUXT_DATA__")?;
    let nuxt = Nuxt {
        table: payload.as_array().ok_or("invalid Metacritic data table")?,
    };
    let products = nuxt.table.iter().filter(|node| {
        nuxt.text(node, "type") == Some("game-title") && nuxt.text(node, "slug") == Some(slug)
    });
    let mut rows: BTreeMap<_, Row> = BTreeMap::new();
    let mut identified = false;
    for product in products {
        let Some(title) = nuxt
            .text(product, "title")
            .filter(|title| !title.trim().is_empty())
        else {
            continue;
        };
        let platforms = nuxt.field(product, "platforms").and_then(Value::as_array);
        let primary = nuxt.field(product, "platform").and_then(|platform| {
            let name = nuxt
                .text(platform, "name")
                .or_else(|| platform.as_str())
                .or_else(|| nuxt.text(platform, "slug"))
                .and_then(metacritic_platform)?;
            Some((name, nuxt.text(platform, "slug"), product))
        });
        if platforms.is_none() && primary.is_none() {
            continue;
        }
        identified = true;
        let summary = |node| {
            nuxt.field(node, "criticScoreSummary")
                .and_then(|summary| nuxt.field(summary, "score"))
                .and_then(number)
                .filter(|score| *score <= 100)
        };
        let versions = platforms.into_iter().flatten().filter_map(|reference| {
            let version = nuxt.resolve(reference)?;
            let name = nuxt
                .text(version, "name")
                .or_else(|| nuxt.text(version, "slug"))
                .and_then(metacritic_platform)?;
            Some((name, nuxt.text(version, "slug"), version))
        });
        for (name, platform_slug, version) in versions.chain(primary) {
            let date = nuxt.text(version, "releaseDate").and_then(year);
            let rank = |row: &Row| (row.record.is_some(), row.year.is_some());
            let row = critic_row(
                title.into(),
                &name,
                date,
                summary(version),
                Some(metacritic_url(slug, &name, platform_slug)),
            );
            if rows
                .get(name.as_ref())
                .is_none_or(|current| rank(&row) > rank(current))
            {
                rows.insert(name.into_owned(), row);
            }
        }
    }
    if !identified {
        return Err("Metacritic page does not identify the requested game".into());
    }
    Ok(rows.into_values().collect())
}

fn metacritic_url(slug: &str, platform: &str, platform_slug: Option<&str>) -> String {
    let label = match platform {
        "ps5" => "playstation-5",
        "ps4" => "playstation-4",
        "ps2" => "playstation-2",
        "ps3" => "playstation-3",
        "vita" => "playstation-vita",
        "playstation" => return format!("https://www.metacritic.com/game/{slug}/"),
        label => platform_slug
            .filter(|slug| {
                !slug.is_empty()
                    && slug
                        .bytes()
                        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-')
            })
            .unwrap_or(label),
    };
    format!("https://www.metacritic.com/game/{slug}/critic-reviews/?platform={label}")
}

fn number(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .and_then(|number| u32::try_from(number).ok())
        .or_else(|| value.as_str()?.parse().ok())
}

pub(super) fn how_long_to_beat(html: &str, id: u32) -> Result<Vec<Row>> {
    let payload = embedded(html, "__NEXT_DATA__")?;
    let game = payload
        .pointer("/props/pageProps/game/data/game/0")
        .ok_or("HowLongToBeat game data is missing")?;
    if number(&game["game_id"]) != Some(id) {
        return Err("HowLongToBeat page does not identify the requested game".into());
    }
    let title = game["game_name"]
        .as_str()
        .filter(|title| !title.trim().is_empty())
        .ok_or("HowLongToBeat title is missing")?;
    let platforms = game["profile_platform"]
        .as_str()
        .unwrap_or("")
        .split(',')
        .filter_map(playtime_platform)
        .collect();
    let release = ["release_world", "release_na", "release_eu", "release_jp"]
        .into_iter()
        .find_map(|key| {
            game[key].as_str().and_then(year).or_else(|| {
                number(&game[key])
                    .and_then(|y| u16::try_from(y).ok())
                    .filter(|y| (1900..2100).contains(y))
            })
        });
    // Comrades is also sold standalone, despite its provider's DLC classification.
    let timings = if matches!(
        game["game_type"].as_str(),
        Some("game" | "compil" | "sports" | "multi" | "endless")
    ) || id == 65_937 && game["game_type"] == "dlc"
    {
        [
            ("comp_main_count", "comp_main"),
            ("comp_plus_count", "comp_plus"),
            ("comp_100_count", "comp_100"),
        ]
        .map(|(count, value)| {
            minutes(
                number(&game[count]).unwrap_or(0),
                number(&game[value]).unwrap_or(0),
            )
        })
    } else {
        [None; 3]
    };
    Ok(playtime_row(title.into(), id, platforms, release, timings)
        .into_iter()
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn permits_playtime_for_the_reviewed_standalone_expansion() {
        for (id, expected) in [(65_937, Some(120)), (93_443, None)] {
            let game = json!({
                "game_id": id, "game_name": "Example expansion", "game_type": "dlc",
                "profile_platform": "PlayStation 4", "comp_main_count": 1, "comp_main": 7200
            });
            let payload = json!({"props":{"pageProps":{"game":{"data":{"game":[game]}}}}});
            let html = format!(r#"<script id="__NEXT_DATA__">{payload}</script>"#);
            let rows = how_long_to_beat(&html, id).unwrap();
            assert_eq!(
                rows[0]
                    .record
                    .as_ref()
                    .and_then(|row| row["mainMinutes"].as_u64()),
                expected
            );
        }
    }

    #[test]
    fn metacritic_keeps_generic_playstation_score() {
        let payload = json!([
            {"type": 1, "slug": 2, "title": 3, "platforms": 4},
            "game-title", "example-adventure", "Example Adventure", [5],
            {"name": 6, "criticScoreSummary": 7, "releaseDate": 9},
            "Playstation", {"score": 8}, 91, "2024-01-01"
        ]);
        let html = format!(r#"<script id="__NUXT_DATA__">{payload}</script>"#);
        let rows = metacritic(&html, "example-adventure").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].platforms, ["playstation"]);
        assert_eq!(rows[0].record.as_ref().unwrap()["score"], 91);
        assert_eq!(rows[0].record.as_ref().unwrap()["platform"], "playstation");
    }

    #[test]
    fn metacritic_keeps_platform_scores_across_matching_products() {
        let payload = json!([
            {"type": 1, "slug": 2, "title": 3, "platforms": 4},
            "game-title", "the-walking-dead-streets-of-survival", "The Walking Dead: Streets of Survival",
            [5], {"name": 6}, "PlayStation 5",
            {"type": 1, "slug": 2, "title": 3, "platforms": 8, "platform": 5,
                "criticScoreSummary": 9, "releaseDate": 11},
            [5, 12], {"score": 10}, "63", "2026-09-18",
            {"name": 13, "criticScoreSummary": 14, "releaseDate": 11}, "PC", {"score": 15}, 59,
            {"type": 1, "slug": 17, "title": 18, "platform": 5, "criticScoreSummary": 19},
            "another-game", "Another Game", {"score": 20}, 100
        ]);
        let html = format!(r#"<script id="__NUXT_DATA__">{payload}</script>"#);
        let rows = metacritic(&html, "the-walking-dead-streets-of-survival").unwrap();
        assert_eq!(rows.len(), 2);
        for (platform, score) in [("pc", 59), ("ps5", 63)] {
            let row = rows.iter().find(|row| row.platforms == [platform]).unwrap();
            assert_eq!(row.year, Some(2026));
            assert_eq!(row.record.as_ref().unwrap()["score"], score);
        }
    }

    #[test]
    fn metacritic_retains_distinct_fallback_platforms_and_unscored_rows() {
        let payload = json!([
            {"type": 1, "slug": 2, "title": 3, "platforms": 4},
            "game-title", "example-adventure", "Example Adventure", [5, 9, 14],
            {"name": 6, "criticScoreSummary": 7}, "PlayStation 5", {"score": 8}, "tbd",
            {"name": 10, "slug": 11, "criticScoreSummary": 12}, "Nintendo Switch",
            "nintendo-switch", {"score": 13}, 81,
            {"name": 15, "slug": 16, "criticScoreSummary": 17}, "Future Console",
            "future-device", {"score": 18}, 74
        ]);
        let html = format!(r#"<script id="__NUXT_DATA__">{payload}</script>"#);
        let rows = metacritic(&html, "example-adventure").unwrap();
        assert_eq!(rows.len(), 3);
        assert!(
            rows.iter()
                .any(|row| row.platforms == ["ps5"] && row.record.is_none())
        );
        for (platform, slug, expected) in [
            ("nintendo-switch", "nintendo-switch", 81),
            ("future-console", "future-device", 74),
        ] {
            let record = rows
                .iter()
                .filter_map(|row| row.record.as_ref())
                .find(|record| record["platform"] == platform)
                .unwrap();
            assert_eq!(record["score"], expected);
            assert!(
                record["url"]
                    .as_str()
                    .unwrap()
                    .ends_with(&format!("?platform={slug}"))
            );
        }
    }
}
