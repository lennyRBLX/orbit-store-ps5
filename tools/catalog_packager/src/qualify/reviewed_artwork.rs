use super::{
    artwork::steam_app,
    game_metadata::{deduplicate_gallery, normalize_gallery},
    playstation_store::{asset_key, patch_host},
};
use crate::{Result, categorize::full_title_key, schema::Game};
use reqwest::Url;
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Role {
    Cover,
    KeyArt,
    Logo,
    Previews,
}

enum Excluded<'a> {
    Asset(&'a str),
    SteamApp(u64),
}

struct Review<'a> {
    title: String,
    title_ids: Vec<&'a str>,
    assets: Vec<&'a str>,
    excluded: Vec<Excluded<'a>>,
}

impl Review<'_> {
    fn matches(&self, game: &Game, title: &str) -> bool {
        title == self.title
            && (self.title_ids.is_empty()
                || game.playstation_title_ids.is_empty()
                || game
                    .playstation_title_ids
                    .iter()
                    .any(|id| self.title_ids.contains(&id.as_str())))
    }

    fn excludes(&self, url: &str) -> bool {
        self.excluded.iter().any(|excluded| match excluded {
            Excluded::Asset(asset) => asset_key(url) == *asset,
            Excluded::SteamApp(app) => steam_app(url) == Some(*app),
        })
    }

    fn apply(&self, game: &mut Game, role: Role) {
        match role {
            Role::Cover => {
                if game.icon_url.is_empty() || self.excludes(&game.icon_url) {
                    game.icon_url = self.assets[0].to_owned();
                }
                if self.excludes(&game.icon_fallback_url) {
                    game.icon_fallback_url.clear();
                }
                if game
                    .icon_alternate_url
                    .as_deref()
                    .is_some_and(|url| self.excludes(url))
                {
                    game.icon_alternate_url = None;
                }
            }
            Role::KeyArt => fill(&mut game.key_art, self.assets[0]),
            Role::Logo => fill(&mut game.text_logo, self.assets[0]),
            Role::Previews => {
                let before = game.preview_urls.len();
                game.preview_urls.retain(|url| !self.excludes(url));
                let removed = game.preview_urls.len() < before;
                deduplicate_gallery(game.key_art.as_deref(), &mut game.preview_urls);
                if removed || game.preview_urls.len() < 2 {
                    game.preview_urls
                        .extend(self.assets.iter().map(|url| (*url).to_owned()));
                }
            }
        }
    }
}

fn fill(slot: &mut Option<String>, url: &str) {
    if slot.as_deref().is_none_or(str::is_empty) {
        *slot = Some(url.to_owned());
    }
}

fn https_url(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

fn excluded(value: &str, role: Role) -> Option<Excluded<'_>> {
    if role == Role::Previews
        && let Some(app) = value.strip_prefix("steam:")
    {
        return app.parse().ok().map(Excluded::SteamApp);
    }
    (matches!(role, Role::Cover | Role::Previews) && https_url(value))
        .then(|| Excluded::Asset(asset_key(value)))
}

fn reviews() -> Result<BTreeMap<&'static str, BTreeMap<Role, Review<'static>>>> {
    let mut reviews = BTreeMap::<_, BTreeMap<_, _>>::new();
    for (index, line) in include_str!("reviewed-artwork.tsv").lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let invalid = || format!("invalid reviewed artwork row {}", index + 1);
        let columns: Vec<_> = line.split('\t').collect();
        let &[id, title, ids, role, assets, ignored, evidence] = columns.as_slice() else {
            return Err(invalid().into());
        };
        let role = match role {
            "cover" => Role::Cover,
            "key-art" => Role::KeyArt,
            "logo" => Role::Logo,
            "previews" => Role::Previews,
            _ => return Err(invalid().into()),
        };
        let title = full_title_key(title);
        let title_ids: Vec<_> = ids.split_ascii_whitespace().collect();
        let assets: Vec<_> = assets.split_ascii_whitespace().collect();
        let excluded = ignored
            .split_ascii_whitespace()
            .map(|value| excluded(value, role))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(&invalid)?;
        let valid_count = if role == Role::Previews {
            (2..=64).contains(&assets.len())
        } else {
            assets.len() == 1
        };
        if id.is_empty()
            || title.is_empty()
            || evidence.is_empty()
            || !valid_count
            || !assets.iter().all(|url| https_url(url))
            || !title_ids.iter().all(|id| patch_host(id).is_some())
        {
            return Err(invalid().into());
        }
        let review = Review {
            title,
            title_ids,
            assets,
            excluded,
        };
        if review.assets.iter().any(|url| review.excludes(url))
            || reviews
                .entry(id)
                .or_default()
                .insert(role, review)
                .is_some()
        {
            return Err(invalid().into());
        }
    }
    Ok(reviews)
}

pub(super) fn apply(games: &mut [Game]) -> Result<()> {
    let covers: BTreeMap<_, _> = include_str!("reviewed-covers.tsv")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let (id, fields) = line.split_once('\t')?;
            let (cover, _) = fields.split_once('\t')?;
            Some((id, cover))
        })
        .collect();
    let artwork = reviews()?;
    for game in games {
        if game.icon_url.is_empty()
            && let Some(cover) = covers.get(game.orbit_id.as_str())
        {
            game.icon_url = (*cover).to_owned();
        }
        if let Some(fields) = artwork.get(game.orbit_id.as_str()) {
            let title = full_title_key(&game.title);
            let mut matched = false;
            for (&role, review) in fields {
                if review.matches(game, &title) {
                    review.apply(game, role);
                    matched = true;
                }
            }
            if matched {
                normalize_gallery(game.key_art.as_deref(), &mut game.preview_urls);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrects_the_mega_man_cover_and_checks_the_exact_edition() {
        let inherited = "https://image.api.playstation.com/cdn/UP0102/CUSA10785_00/RENEf8qZN6SSOt0AgWn4iXWmtLR8zR9w.png";
        let verified = "https://image.api.playstation.com/cdn/UP0102/CUSA10788_00/fZNqEjrvPUUjI9fqbUzZIXXuCopJnktF.png";
        let basic = Game {
            orbit_id: "mega-man-x-legacy-collection-2".into(),
            title: "Mega Man X Legacy Collection 2".into(),
            playstation_title_ids: vec!["CUSA10788".into()],
            icon_url: inherited.into(),
            icon_fallback_url: format!("{inherited}?w=600"),
            icon_alternate_url: Some(inherited.into()),
            ..Game::default()
        };
        let wrong_id = Game {
            playstation_title_ids: vec!["CUSA10785".into()],
            ..basic.clone()
        };
        let wrong_title = Game {
            title: "Mega Man X Legacy Collection 1+2".into(),
            ..basic.clone()
        };
        let mut games = [basic, wrong_id.clone(), wrong_title.clone()];
        apply(&mut games).unwrap();
        assert_eq!(games[0].icon_url, verified);
        assert!(games[0].icon_fallback_url.is_empty());
        assert!(games[0].icon_alternate_url.is_none());
        assert!(games[0].key_art.is_some());
        assert!(games[0].text_logo.is_some());
        assert!(games[0].preview_urls.len() >= 2);
        assert_eq!(games[1], wrong_id);
        assert_eq!(games[2], wrong_title);
    }

    #[test]
    fn removes_trilogy_and_sibling_previews_and_keeps_newer_art() {
        let shared = "https://image.api.playstation.com/vulcan/img/rnd/202111/0915/FkLizaTUlTlwwWeG08yqh8Mq.jpg";
        let sibling = "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/1547000/new-screenshot.jpg";
        let newer = "https://image.api.playstation.com/gta-iii-preview.jpg";
        let key_art = "https://image.api.playstation.com/gta-iii-key-art.jpg";
        let mut game = Game {
            orbit_id: "grand-theft-auto-iii-the-definitive-edition".into(),
            title: "Grand Theft Auto III".into(),
            playstation_title_ids: vec!["PPSA03527".into()],
            key_art: Some(key_art.into()),
            preview_urls: vec![
                format!("{shared}?w=1920"),
                sibling.into(),
                newer.into(),
                key_art.into(),
            ],
            ..Game::default()
        };
        apply(std::slice::from_mut(&mut game)).unwrap();
        assert_eq!(game.preview_urls.first().map(String::as_str), Some(newer));
        assert!(
            game.preview_urls
                .iter()
                .skip(1)
                .all(|url| steam_app(url) == Some(1546970))
        );
        assert!(game.preview_urls.len() >= 2);
    }

    #[test]
    fn retains_newer_media_when_the_rebuilt_fields_are_complete() {
        let mut game = Game {
            orbit_id: "mega-man-x-legacy-collection-2".into(),
            title: "Mega Man X Legacy Collection 2".into(),
            playstation_title_ids: vec!["CUSA10788".into()],
            icon_url: "https://image.api.playstation.com/new-cover.jpg".into(),
            key_art: Some("https://image.api.playstation.com/new-key-art.jpg".into()),
            text_logo: Some("https://image.api.playstation.com/new-logo.png".into()),
            preview_urls: vec![
                "https://image.api.playstation.com/new-preview-1.jpg".into(),
                "https://image.api.playstation.com/new-preview-2.jpg".into(),
            ],
            ..Game::default()
        };
        let newer = game.clone();
        apply(std::slice::from_mut(&mut game)).unwrap();
        assert_eq!(game, newer);
    }

    #[test]
    fn fills_an_exact_game_when_a_fresh_stage_has_no_title_ids() {
        let mut game = Game {
            orbit_id: "deracine".into(),
            title: "Déraciné".into(),
            ..Game::default()
        };
        apply(std::slice::from_mut(&mut game)).unwrap();
        assert!(game.text_logo.is_some());
    }
}
