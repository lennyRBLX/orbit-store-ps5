use super::playstation_store::{Metadata, asset_key, is_store_cover, product_url};
use crate::{
    categorize::{
        catalogue_display_base, clear_mismatched_provider_records, full_title_key,
        without_platform_label,
    },
    collect::staged::{game_id, string, strings},
    schema::{Game, PlayStationPackageIndex},
};
use chrono::NaiveDate;
use reqwest::Url;
use serde_json::Value;
use std::collections::BTreeSet;

fn release_date(value: &Value) -> String {
    if let Some(date) = value
        .pointer("/metadata/releaseDate")
        .and_then(Value::as_str)
        .filter(|date| !date.is_empty())
    {
        return date.get(..10).unwrap_or(date).to_owned();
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

pub(crate) fn unscored_release(game: &Value, today: NaiveDate) -> Option<NaiveDate> {
    if metacritic(game).is_some() {
        return None;
    }
    std::iter::once(&game["metadata"]["releaseDate"])
        .chain(
            game["releaseDates"]
                .as_object()
                .into_iter()
                .flat_map(|dates| dates.values()),
        )
        .filter_map(|date| NaiveDate::parse_from_str(date.as_str()?.get(..10)?, "%Y-%m-%d").ok())
        .filter(|&date| date <= today)
        .max()
}

pub(crate) const PLAYTIME_FIELDS: [&str; 3] =
    ["mainMinutes", "extrasMinutes", "completionistMinutes"];

pub(crate) fn hours(record: &Value, field: &str) -> Option<f32> {
    record[field]
        .as_f64()
        .filter(|minutes| *minutes > 0.0 && *minutes <= 600_000.0)
        .map(|minutes| (minutes / 60.0) as f32)
}

pub(crate) fn score(record: &Value) -> Option<u32> {
    record["score"]
        .as_u64()
        .filter(|score| *score <= 100)
        .map(|score| score as u32)
}

fn insight<'a>(
    value: &'a Value,
    provider: &str,
    valid: impl Fn(&Value) -> bool,
) -> Option<&'a Value> {
    [&value["metadata"]["insights"], &value["insights"]]
        .into_iter()
        .filter_map(|insights| insights.get(provider))
        .find(|record| valid(record))
}

pub(crate) fn metacritic(value: &Value) -> Option<&Value> {
    insight(value, "metacritic", |record| score(record).is_some())
}

pub(crate) fn packaged_metacritic(game: &Game) -> Option<Value> {
    let score = game.metacritic_score.filter(|score| *score <= 100)?;
    let mut record = serde_json::json!({"score": score});
    if let Some(platform) = &game.metacritic_platform {
        record["platform"] = platform.as_str().into();
    }
    if let Some(url) = &game.metacritic_url {
        record["url"] = url.as_str().into();
        record["dataSource"] = url.as_str().into();
    }
    if !game.metacritic_checked_at.is_empty() {
        record["checkedAt"] = game.metacritic_checked_at.as_str().into();
    }
    Some(record)
}

pub(crate) fn set_metacritic(game: &mut Game, record: &Value) {
    game.metacritic_score = score(record);
    game.metacritic_checked_at = string(record, "checkedAt").to_owned();
    game.metacritic_platform = record["platform"]
        .as_str()
        .and_then(crate::collect::insights::metacritic_platform)
        .map(std::borrow::Cow::into_owned);
    game.metacritic_url = source_url(record, &["metacritic.com", "www.metacritic.com"]);
}

pub(crate) fn how_long_to_beat(value: &Value) -> Option<&Value> {
    insight(value, "howLongToBeat", |record| {
        PLAYTIME_FIELDS
            .into_iter()
            .any(|field| hours(record, field).is_some())
    })
}

pub(crate) fn packaged_playtime(game: &Game) -> Option<Value> {
    let mut record = serde_json::json!({});
    for (field, hours) in PLAYTIME_FIELDS.into_iter().zip([
        game.main_story_hours,
        game.main_plus_extras_hours,
        game.completionist_hours,
    ]) {
        if let Some(hours) = hours {
            let minutes = (f64::from(hours) * 60.0).round();
            if (1.0..=600_000.0).contains(&minutes) {
                record[field] = (minutes as u32).into();
            }
        }
    }
    if record.as_object()?.is_empty() {
        return None;
    }
    if let Some(url) = &game.how_long_to_beat_url {
        record["url"] = url.as_str().into();
        record["dataSource"] = url.as_str().into();
    }
    if !game.completion_hours_checked_at.is_empty() {
        record["checkedAt"] = game.completion_hours_checked_at.as_str().into();
    }
    Some(record)
}

pub(crate) fn set_playtime(game: &mut Game, record: &Value) {
    game.main_story_hours = hours(record, "mainMinutes");
    game.main_plus_extras_hours = hours(record, "extrasMinutes");
    game.completionist_hours = hours(record, "completionistMinutes");
    game.completion_hours_checked_at = string(record, "checkedAt").to_owned();
    game.how_long_to_beat_url = source_url(record, &["howlongtobeat.com", "www.howlongtobeat.com"]);
}

fn source_url(record: &Value, hosts: &[&str]) -> Option<String> {
    let url = Url::parse(record["url"].as_str()?).ok()?;
    (url.scheme() == "https"
        && hosts.contains(&url.host_str()?)
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.path().starts_with("/game/")
        && url.as_str().len() < 2048)
        .then(|| url.into())
}

pub(crate) fn title_ids(value: &Value) -> Vec<String> {
    let mut ids = BTreeSet::new();
    if let Some(platforms) = value.get("titleIds").and_then(Value::as_object) {
        for rows in platforms.values() {
            ids.extend(strings(Some(rows)));
        }
    }
    ids.into_iter().collect()
}

pub(crate) fn merge_game_metadata(game: &mut Value, alias: &Value) {
    for (platform, ids) in alias["titleIds"].as_object().into_iter().flatten() {
        let mut merged: BTreeSet<_> = strings(game["titleIds"].get(platform))
            .into_iter()
            .collect();
        merged.extend(strings(Some(ids)));
        game["titleIds"][platform] = serde_json::json!(merged);
    }
    for (id, date) in alias["releaseDates"].as_object().into_iter().flatten() {
        if game["releaseDates"][id].is_null() {
            game["releaseDates"][id] = date.clone();
        }
    }
    for field in [
        "releaseDate",
        "cover",
        "coverFallback",
        "hero",
        "heroFallback",
        "developer",
    ] {
        if string(&game["metadata"], field).is_empty()
            && !string(&alias["metadata"], field).is_empty()
        {
            game["metadata"][field] = alias["metadata"][field].clone();
        }
    }
}

fn inherit_insights(game: &mut Value, alias: &Value) {
    for (provider, read) in [
        ("metacritic", metacritic as fn(&Value) -> Option<&Value>),
        ("howLongToBeat", how_long_to_beat),
    ] {
        if read(game).is_none()
            && let Some(record) = read(alias)
        {
            game["metadata"]["insights"][provider] = record.clone();
        }
    }
}

pub(crate) fn inherit_canonical_insights(
    games: &mut [Value],
    canonical: &[usize],
) -> crate::Result<()> {
    for (alias, &owner) in canonical.iter().enumerate() {
        if alias != owner {
            let [game, alias] = games.get_disjoint_mut([owner, alias])?;
            inherit_insights(game, alias);
            clear_mismatched_provider_records(game);
        }
    }
    Ok(())
}

fn preview_urls(value: &Value, padrino_pages: &Value) -> Vec<String> {
    let mut previews = Vec::new();
    for tid in title_ids(value) {
        if let Some(shots) = padrino_pages
            .get(&tid)
            .and_then(|page| page.get("shots"))
            .and_then(Value::as_array)
        {
            for shot in shots {
                let url = shot
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|url| url.starts_with("https://"))
                    .or_else(|| {
                        shot["thumb"]
                            .as_str()
                            .filter(|url| url.starts_with("https://"))
                    });
                if let Some(url) = url {
                    previews.push(url.to_owned());
                }
            }
        }
    }
    previews
}

pub(crate) fn display_title(value: &Value) -> &str {
    match string(value, "id") {
        "marvels-avengers-definitive-edition" => return "Marvel’s Avengers",
        "helldivers-super-earth-ultimate-edition" => return "Helldivers",
        "harvest-moon-light-of-hope-special-edition"
        | "harvest-moon-light-of-hope-special-edition-complete" => {
            return "Harvest Moon: Light of Hope";
        }
        "honor-and-duty-arcade-edition" => return "Honor and Duty: Arcade",
        "final-fantasy-crystal-chronicles-remastered-edition" => {
            return "Final Fantasy Crystal Chronicles Remastered";
        }
        // Keep the distinctions between a named game or compilation and its base series.
        "mass-effect-legendary-edition" => return "Mass Effect Legendary",
        "pac-man-championship-edition" => return "PAC-MAN Championship",
        "street-fighter-v-arcade-edition" => return "Street Fighter V: Arcade Edition",
        "street-fighter-v-champion-edition" => return "Street Fighter V: Champion Edition",
        "sword-art-online-game-directors-edition" => {
            return "Sword Art Online: Game Director's Edition";
        }
        "until-dawn-ps5" => return "Until Dawn (2024)",
        "the-witcher-3-wild-hunt"
        | "the-witcher-3-wild-hunt-ps5"
        | "the-witcher-iii-wild-hunt-complete-edition" => return "The Witcher 3: Wild Hunt",
        _ => {}
    }

    let title = string(value, "title").trim();
    let base = catalogue_display_base(title);
    if base == without_platform_label(title) {
        return base;
    }
    let base_key = full_title_key(base);
    let punctuation = |title: &str| {
        title
            .chars()
            .filter(|ch| {
                !ch.is_alphanumeric() && !ch.is_whitespace() && !matches!(ch, '™' | '®' | '©')
            })
            .count()
    };
    let alias = value["aliases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|title| without_platform_label(title.trim()))
        .filter(|title| full_title_key(title) == base_key)
        .max_by_key(|title| punctuation(title));
    if let Some(alias) = alias {
        // Prefer the more fully punctuated spelling when sources disagree.
        return if punctuation(alias) > punctuation(base) {
            alias
        } else {
            base
        };
    }
    base
}

pub(crate) fn game_message(
    value: &Value,
    indexes: Vec<PlayStationPackageIndex>,
    pages: &Value,
) -> Game {
    let metadata = &value["metadata"];
    let mut covers = ["cover", "coverFallback"]
        .into_iter()
        .filter_map(|field| metadata[field].as_str())
        .filter(|url| url.starts_with("https://"));
    let icon_url = covers.next().unwrap_or("");
    let icon_fallback_url = covers
        .find(|url| asset_key(url) != asset_key(icon_url))
        .unwrap_or("");
    let background_url = ["hero", "heroFallback"]
        .into_iter()
        .filter_map(|field| metadata[field].as_str())
        .find(|url| {
            url.starts_with("https://")
                && asset_key(url) != asset_key(icon_url)
                && asset_key(url) != asset_key(icon_fallback_url)
        })
        .map(str::to_owned);
    let mut game = Game {
        orbit_id: game_id(value),
        title: display_title(value).to_owned(),
        release_date: release_date(value),
        playstation_package_indices: indexes,
        playstation_title_ids: title_ids(value),
        preview_urls: preview_urls(value, pages),
        background_url,
        developer_name: metadata["developer"]
            .as_str()
            .filter(|name| !name.is_empty())
            .map(str::to_owned),
        icon_fallback_url: icon_fallback_url.to_string(),
        icon_url: icon_url.to_string(),
        ..Game::default()
    };
    if let Some(record) = metacritic(value) {
        set_metacritic(&mut game, record);
    }
    if let Some(record) = how_long_to_beat(value) {
        set_playtime(&mut game, record);
    }
    game
}

pub(super) fn apply_store_metadata(
    game: &mut Game,
    store: Option<&Metadata>,
    verified_cover: Option<&str>,
    public_key_art: Option<&str>,
    atlas_developer: Option<&str>,
    use_store_date: bool,
    prefer_fallback: bool,
) {
    if prefer_fallback {
        std::mem::swap(&mut game.icon_url, &mut game.icon_fallback_url);
    }
    let store_icon = store
        .and_then(|metadata| metadata.icon.as_deref())
        .filter(|url| !prefer_fallback || asset_key(url) != asset_key(&game.icon_fallback_url));
    const PHANTOM_BLADE_COVER: &str = "https://image.api.playstation.com/vulcan/ap/rnd/202607/2810/8ea15bce1b7336894aa364867c03a3ea32ecd2f1455a4333.png";
    let staged_store_icon = [&game.icon_url, &game.icon_fallback_url]
        .into_iter()
        .take(if prefer_fallback { 1 } else { 2 })
        .find(|url| is_store_cover(url))
        .map(String::as_str);
    // Use the original package artwork for games now marketed as a different edition.
    let package_cover = match game.orbit_id.as_str() {
        "hitman-3"
            if game
                .playstation_title_ids
                .iter()
                .any(|id| id == "CUSA18201") =>
        {
            Some(
                "https://cdn.orbispatches.com/titles/CUSA18201_c9412c45b21b18c082be415c40c3e43f01fb5a3528cc1a28a6fedd92108e4d61/icon0.webp",
            )
        }
        "just-cause-4"
            if game
                .playstation_title_ids
                .iter()
                .any(|id| id == "CUSA09254") =>
        {
            Some(
                "https://cdn.orbispatches.com/titles/CUSA09254_5b0c4c93aba524bb43bead67d620a8df48e384c4273dbcc10a3645953b1a833d/icon0.webp",
            )
        }
        _ => None,
    };
    let icon = package_cover
        .or(store_icon.filter(|url| is_store_cover(url)))
        .or(verified_cover)
        .or(staged_store_icon)
        .or(store_icon.filter(|_| !prefer_fallback))
        .or_else(|| (game.orbit_id == "phantom-blade-zero").then_some(PHANTOM_BLADE_COVER));
    if let Some(icon) = icon {
        let (fallback, alternate) = {
            let mut seen = BTreeSet::from([asset_key(icon)]);
            let mut fallbacks = [&game.icon_url, &game.icon_fallback_url]
                .into_iter()
                .filter(|url| !url.is_empty() && seen.insert(asset_key(url)))
                .cloned();
            (fallbacks.next().unwrap_or_default(), fallbacks.next())
        };
        game.icon_url = icon.to_owned();
        game.icon_fallback_url = fallback;
        game.icon_alternate_url = alternate;
    }
    if let Some(store) = store {
        if let Some(url) = store
            .product_id
            .as_deref()
            .and_then(|id| product_url(id, &game.playstation_title_ids))
        {
            game.playstation_store_url = Some(url);
        }
        if let Some(title) = &store.title
            && crate::categorize::full_title_key(title)
                == crate::categorize::full_title_key(&game.title)
        {
            game.title.clone_from(title);
        }
        if store.background.is_some() {
            game.background_url.clone_from(&store.background);
        }
        game.key_art.clone_from(&store.key_art);
        game.theme_color.clone_from(&store.theme_color);
        game.maturity_label.clone_from(&store.maturity_label);
        if let Some((rating, count)) = store.rating {
            game.playstation_rating = Some(rating);
            game.playstation_rating_count = Some(count);
        }
        if use_store_date && let Some(date) = &store.release_date {
            game.release_date.clone_from(date);
        }
        if !store.previews.is_empty() {
            game.preview_urls.clone_from(&store.previews);
        }
        if store.developer.is_some() {
            game.developer_name.clone_from(&store.developer);
        }
    }
    if game.developer_name.is_none() {
        game.developer_name = atlas_developer.map(str::to_owned);
    }
    // PlayStation publishes this hero on the official game page.
    if let Some(key_art) = public_key_art {
        game.key_art = Some(key_art.to_owned());
    } else if game.orbit_id == "grand-theft-auto-vi" {
        game.key_art = Some("https://gmedia.playstation.com/is/image/SIEPDC/Grand-Theft-Auto-VI-pre-order-hero-desktop-03-19jun25$en?$1600px$".to_owned());
    }
    normalize_gallery(game.key_art.as_deref(), &mut game.preview_urls);
}

pub(super) fn deduplicate_gallery(key_art: Option<&str>, previews: &mut Vec<String>) {
    let mut seen = BTreeSet::new();
    previews.retain(|url| {
        let key = asset_key(url);
        Some(key) != key_art.map(asset_key) && seen.insert(key.to_owned())
    });
}

pub(super) fn normalize_gallery(key_art: Option<&str>, previews: &mut Vec<String>) {
    deduplicate_gallery(key_art, previews);
    if previews.len() == 1 {
        previews.clear();
    }
    previews.truncate(64);
}

#[cfg(test)]
mod tests {
    use super::{
        Game, Metadata, apply_store_metadata, display_title, game_message, normalize_gallery,
    };
    use serde_json::json;

    #[test]
    fn packages_generic_playstation_metacritic_platform() {
        let game = json!({
            "id": "example-adventure",
            "title": "Example Adventure",
            "metadata": {"insights": {"metacritic": {
                "score": 75,
                "platform": "playstation",
                "url": "https://www.metacritic.com/game/example-adventure/"
            }}}
        });
        let packaged = game_message(&game, Vec::new(), &json!({}));
        assert_eq!(packaged.metacritic_score, Some(75));
        assert_eq!(packaged.metacritic_platform.as_deref(), Some("playstation"));
    }

    #[test]
    fn keeps_the_avengers_id_and_prefers_the_store_cover() {
        let patch_icon = "https://example.com/icon0.webp";
        let store_cover = "https://image.api.playstation.com/vulcan/example.png?w=600";
        let game = json!({
            "id": "marvels-avengers-definitive-edition",
            "title": "Marvel’s Avengers: The Definitive Edition",
            "metadata": {"cover": patch_icon, "coverFallback": store_cover},
        });
        let mut packaged = game_message(&game, Vec::new(), &json!({}));
        apply_store_metadata(&mut packaged, None, None, None, None, false, false);
        assert_eq!(packaged.title, "Marvel’s Avengers");
        assert_eq!(packaged.orbit_id, "marvels-avengers-definitive-edition");
        assert_eq!(packaged.icon_url, store_cover);
        assert_eq!(packaged.icon_fallback_url, patch_icon);
        assert_eq!(packaged.icon_alternate_url, None);
    }

    #[test]
    fn preserves_the_closer_to_square_cover_when_store_art_is_already_staged() {
        let wide = "https://image.api.playstation.com/vulcan/wide.jpg";
        let square = "https://example.com/icon0.webp";
        let mut game = Game {
            icon_url: wide.to_owned(),
            icon_fallback_url: square.to_owned(),
            ..Game::default()
        };
        let mut store = Metadata::default();
        store.icon = Some(format!("{wide}?w=600"));
        apply_store_metadata(&mut game, Some(&store), None, None, None, false, true);
        assert_eq!(game.icon_url, square);
        assert_eq!(game.icon_fallback_url, wide);
    }

    #[test]
    fn applies_store_spelling_without_reintroducing_the_edition_label() {
        let mut game = Game {
            title: "Disney/Pixar Toy Story: Retro Roundup!".into(),
            ..Game::default()
        };
        let mut store = Metadata::default();
        store.title = Some("Disney•Pixar Toy Story: Retro Roundup!".into());
        apply_store_metadata(&mut game, Some(&store), None, None, None, false, false);
        assert_eq!(game.title, "Disney•Pixar Toy Story: Retro Roundup!");
        store.title = Some("Disney•Pixar Toy Story: Retro Roundup! Complete Edition".into());
        apply_store_metadata(&mut game, Some(&store), None, None, None, false, false);
        assert_eq!(game.title, "Disney•Pixar Toy Story: Retro Roundup!");
    }

    #[test]
    fn strips_edition_labels_and_keeps_sequel_names() {
        assert_eq!(
            display_title(
                &json!({"title": "Fixture: Digital Deluxe Edition", "aliases": ["Fixture"]})
            ),
            "Fixture"
        );
        assert_eq!(
            display_title(
                &json!({"title": "Fixture Deluxe Edition", "aliases": ["Fixture: Deluxe Edition"]})
            ),
            "Fixture"
        );
        assert_eq!(
            display_title(&json!({"title": "Fixture: Definitive Edition"})),
            "Fixture"
        );
        assert_eq!(
            display_title(
                &json!({"title": "Fixture: Definitive Edition (PS5)", "aliases": ["Fixture"]})
            ),
            "Fixture"
        );
        assert_eq!(
            display_title(&json!({"title": "Fixture: The Sequel Gold Edition"})),
            "Fixture: The Sequel"
        );
        assert_eq!(
            display_title(&json!({"title": "Fixture Premium Digital Deluxe Edition"})),
            "Fixture"
        );
        assert_eq!(
            display_title(&json!({"title": "Fixture: The Sequel (Regional Deluxe Edition)"})),
            "Fixture: The Sequel"
        );
        assert_eq!(
            display_title(&json!({"title": "PAC-MAN Championship Edition 2"})),
            "PAC-MAN Championship Edition 2"
        );
        assert_eq!(
            display_title(&json!({"title": "Fixture Special Edition PS4 & PS5"})),
            "Fixture"
        );
    }

    #[test]
    fn cleans_catalogue_labels_and_keeps_named_versions() {
        for (title, expected) in [
            ("Absolute Drift: Zen Edition", "Absolute Drift"),
            ("Braid, Anniversary Edition", "Braid"),
            (
                "Chou Kousoku Grandoll [Premium Edition]",
                "Chou Kousoku Grandoll",
            ),
            ("Dear Esther Landmark Edition\u{200b}", "Dear Esther"),
            ("Dirt Rally Legend Edition", "Dirt Rally"),
            (
                "Dark Souls 3 The Fire Fades Edition Game of The Year Edition",
                "Dark Souls 3",
            ),
            (
                "Kerbal Space Program Enhanced Complete Edition",
                "Kerbal Space Program",
            ),
            (
                "CHRONO CROSS: THE RADICAL DREAMERS EDITION",
                "CHRONO CROSS: THE RADICAL DREAMERS",
            ),
            ("OneShot: World Machine Edition", "OneShot: World Machine"),
            ("Super Kids Racing City Edition", "Super Kids Racing City"),
        ] {
            assert_eq!(display_title(&json!({"title": title})), expected, "{title}");
        }
        assert_eq!(
            display_title(&json!({
                "id": "honor-and-duty-arcade-edition",
                "title": "Honor_And_Duty_Arcade_Edition",
            })),
            "Honor and Duty: Arcade"
        );
        assert_eq!(
            display_title(&json!({
                "id": "harvest-moon-light-of-hope-special-edition-complete",
                "title": "Harvest Moon Light of Hope Special Edition Complete",
            })),
            "Harvest Moon: Light of Hope"
        );
    }

    #[test]
    fn preserves_street_fighter_editions_with_separate_provider_records() {
        for (id, title) in [
            (
                "street-fighter-v-arcade-edition",
                "Street Fighter V: Arcade Edition",
            ),
            (
                "street-fighter-v-champion-edition",
                "Street Fighter V: Champion Edition",
            ),
        ] {
            assert_eq!(display_title(&json!({"id": id, "title": title})), title);
        }
    }

    #[test]
    fn packages_witcher_titles_with_their_existing_ids() {
        for (id, title) in [
            ("the-witcher-3-wild-hunt", "The Witcher 3: Wild Hunt"),
            (
                "the-witcher-3-wild-hunt-ps5",
                "The Witcher 3: Wild Hunt (PS5)",
            ),
            (
                "the-witcher-iii-wild-hunt-complete-edition",
                "The Witcher III Wild Hunt Complete Edition",
            ),
        ] {
            let value = json!({"id": id, "title": title, "aliases": [title]});
            let packaged = game_message(&value, Vec::new(), &json!({}));
            assert_eq!(packaged.orbit_id, id);
            assert_eq!(packaged.title, "The Witcher 3: Wild Hunt");
            assert_eq!(value["aliases"], json!([title]));
        }
    }

    #[test]
    fn drops_lone_previews_and_filters_key_art_from_the_gallery() {
        let key_art = Some("https://example.com/one?width=800");
        let mut previews = vec![
            "https://example.com/one?w=100".into(),
            "https://example.com/one".into(),
        ];
        normalize_gallery(None, &mut previews);
        assert!(previews.is_empty());

        previews = vec![
            "https://example.com/one".into(),
            "https://example.com/two".into(),
        ];
        normalize_gallery(key_art, &mut previews);
        assert!(previews.is_empty());

        previews = vec![
            "https://example.com/one".into(),
            "https://example.com/two".into(),
            "https://example.com/three".into(),
        ];
        normalize_gallery(key_art, &mut previews);
        assert_eq!(
            previews,
            ["https://example.com/two", "https://example.com/three"]
        );
    }
}
