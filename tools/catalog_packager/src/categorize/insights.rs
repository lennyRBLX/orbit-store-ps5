use super::{
    matcher::qualifier_year,
    titles::{casefold, catalogue_display_base},
};
#[cfg(test)]
use crate::io::read_json;
use crate::{
    collect::{
        InsightLookups,
        insight_pages::{GamePage, PageFetcher, PageResult},
        insights::{Provider, Row, Snapshot, year},
    },
    enrichment_ids::{CompletionBatch, canonical_insight_owners},
    io::save_json,
    qualify::game_metadata::{
        PLAYTIME_FIELDS, hours, how_long_to_beat, metacritic, packaged_metacritic,
        packaged_playtime, score, set_metacritic, set_playtime, title_ids, unscored_release,
    },
    schema::{Game, GamesPackage},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

fn title_key(title: &str) -> String {
    let mut title = title.trim();
    if let Some((prefix, rest)) = title.split_once(']')
        && matches!(
            prefix.to_ascii_lowercase().as_str(),
            "[exfat" | "[fpkg" | "[ps4" | "[ps5"
        )
    {
        title = rest;
    }
    // Keep decimal collection numbers equivalent when the provider uses Roman numerals.
    static DECIMAL_ROMAN: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)\b(i{1,3})\.(\d+)").unwrap());
    let title = DECIMAL_ROMAN.replace_all(title, |m: &regex::Captures<'_>| {
        format!("{}.{}", m[1].len(), &m[2])
    });
    // Preserve sequel numbers, edition names and '+' in bundle titles.
    let clean = title
        .replace(['™', '®', '©', '℠', '\'', '’'], "")
        .replace('&', " and ");
    let key = casefold(&clean)
        .nfkd()
        .filter(|ch| !is_combining_mark(*ch))
        .map(|ch| {
            if ch.is_alphanumeric() || ch == '+' {
                ch
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if let Some(series) = key.strip_prefix("ea sports ")
        && ["fifa ", "madden nfl ", "nhl ", "nba live "]
            .iter()
            .any(|prefix| series.starts_with(prefix))
    {
        return series.to_owned();
    }
    key
}

const PLAYTIME_TITLE_SUFFIX: &str = " the game";

// Regional catalogue titles that need a Latin-script Metacritic lookup key.
fn localized_critic_title(title: &str) -> Option<&'static str> {
    Some(match title {
        "受讚頌者 給逝者的搖籃曲" => "Utawarerumono: Prelude to the Fallen",
        "花咲ワークスプリング！" => "Hanasaki Work Spring!",
        "王牌香蕉" => "Ace Banana",
        "ラズベリーキューブ" => "Raspberry Cube",
        "フローラル・フローラブ" => "Floral Flowlove",
        "メガトン級ムサシ" => "Megaton Musashi",
        "ボクと彼女の研修日誌" => "Boku to Kanojo no Kenshuu Nisshi",
        "鬼滅之刃 火之神血風譚" => {
            "Demon Slayer: Kimetsu no Yaiba - The Hinokami Chronicles"
        }
        "アエリアル・ライフ" => "Aerial Life",
        "初情スプリンクル" => "Hatsujou Sprinkle",
        "見鏡澄香の制服活動" => "Mikagami Sumika no Seifuku Katsudou",
        "魔法大作戦" => "Sorcer Striker",
        "穢翼のユースティア" => "Aiyoku no Eustia",
        "ゆらぎ荘の幽奈さん 湯けむり迷宮" => {
            "Yuuna and the Haunted Hot Springs: The Thrilling Steamy Maze"
        }
        "アイカノ～雪空のトライアングル～" => "Aikano: Yukizora no Triangle",
        "じんるいのみなさまへ" => "To All of Mankind",
        "那由多之軌跡：改" => "The Legend of Nayuta: Boundless Trails",
        "飛翔鮫！鮫！鮫！" => "Toaplan Arcade Garage: Flying Fire Shark",
        "南瓜先生大冒险" => "Mr. Pumpkin Adventure",
        "究極タイガーヘリ" => "Kyukyoku Tiger-Heli - Toaplan Arcade Garage",
        "エスプレイドΨ" => "ESP Ra.De. Psi",
        "春音アリス*グラム" => "Haruoto Alice Gram: Snow Drop",
        "婆裟羅コレクション" => "VASARA Collection",
        "瞳：祈愿" => "Pupil: Wandering VR",
        "ドリームクラブ　ホストガールオンステージ" => {
            "Dream Club: Host Girls on Stage"
        }
        "メイドさんのいる暮らし" => "Maid-san no Iru Kurashi",
        "超级连击王" => "Super ComboMan: Smash Edition",
        "フユキス" => "Fuyukiss",
        _ => return None,
    })
}

fn qualified_critic_base(title: &str) -> Option<String> {
    qualifier_year(title)?;
    let (start, _) = title.rmatch_indices(['(', '[']).next()?;
    Some(title_key(&title[..start]))
}

const SEQUEL_NUMERALS: [(&str, &str); 9] = [
    ("2", "ii"),
    ("3", "iii"),
    ("4", "iv"),
    ("5", "v"),
    ("6", "vi"),
    ("7", "vii"),
    ("8", "viii"),
    ("9", "ix"),
    ("10", "x"),
];

fn numeral_variants(key: &str) -> Vec<String> {
    let words = key.split_whitespace().collect::<Vec<_>>();
    let mut variants = Vec::new();
    for (index, word) in words.iter().enumerate() {
        if let Some((arabic, roman)) = SEQUEL_NUMERALS
            .iter()
            .find(|(arabic, roman)| word == arabic || word == roman)
        {
            let mut alternate = words.clone();
            alternate[index] = if word == arabic { roman } else { arabic };
            variants.push(alternate.join(" "));
        }
    }
    variants
}

fn numeral_key(key: &str) -> String {
    key.split_whitespace()
        .map(|word| {
            SEQUEL_NUMERALS
                .iter()
                .find_map(|(arabic, roman)| (*roman == word).then_some(*arabic))
                .unwrap_or(word)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn platform_suffix_fallback(game: &Value) -> Option<(String, &'static str)> {
    let title = title_key(game["title"].as_str()?);
    for platform in ["ps4", "ps5"] {
        if let Some(base) = title.strip_suffix(&format!(" {platform}"))
            && !base.is_empty()
        {
            return Some((base.to_owned(), platform));
        }
    }
    None
}

fn without_remastered(key: &str) -> Option<String> {
    let words = key.split_whitespace().collect::<Vec<_>>();
    let shortened = words
        .iter()
        .copied()
        .filter(|word| *word != "remastered")
        .collect::<Vec<_>>();
    (shortened.len() < words.len() && !shortened.is_empty()).then(|| shortened.join(" "))
}

fn edition_base(title: &str) -> Option<&str> {
    let title = title.trim_end();
    let title = [" (PS4)", " (PS5)", " PS4", " PS5"]
        .into_iter()
        .find_map(|suffix| {
            let start = title.len().checked_sub(suffix.len())?;
            title
                .get(start..)?
                .eq_ignore_ascii_case(suffix)
                .then(|| &title[..start])
        })
        .unwrap_or(title);
    let base = catalogue_display_base(title);
    (base != title).then_some(base)
}

struct TitleFallback {
    key: String,
    platform: Option<&'static str>,
    base_game: bool,
    status: &'static str,
}

fn title_fallbacks(
    title: &str,
    platform_fallback: Option<&(String, &'static str)>,
) -> Vec<TitleFallback> {
    let key = title_key(title);
    let mut fallbacks = Vec::new();
    if let Some((key, platform)) = platform_fallback {
        fallbacks.push(TitleFallback {
            key: key.clone(),
            platform: Some(*platform),
            base_game: false,
            status: "added (without platform suffix)",
        });
    }
    if let Some(key) = without_remastered(&key) {
        fallbacks.push(TitleFallback {
            key,
            platform: None,
            base_game: true,
            status: "added (without Remastered)",
        });
    }
    if let Some((platform_key, platform)) = platform_fallback
        && let Some(key) = without_remastered(platform_key)
    {
        fallbacks.push(TitleFallback {
            key,
            platform: Some(*platform),
            base_game: true,
            status: "added (without platform suffix and Remastered)",
        });
    }
    if let Some(base) = edition_base(title) {
        let base = title_key(base);
        if !base.is_empty() && base != key {
            fallbacks.push(TitleFallback {
                key: base,
                platform: None,
                base_game: true,
                status: "added (without edition suffix)",
            });
        }
    }
    // Only drop explicit bundle or bonus-content labels. A colon can introduce
    // the subtitle that identifies a separate game in the same franchise.
    let base = title.split_once(" + ").map(|(base, _)| base).or_else(|| {
        let (base, suffix) = title.rsplit_once(':')?;
        (title_key(suffix) == "bonus content").then_some(base)
    });
    if let Some(base) = base {
        let base_key = title_key(base);
        if !base_key.is_empty() && base_key != key {
            fallbacks.push(TitleFallback {
                key: base_key,
                platform: None,
                base_game: true,
                status: "added (base title)",
            });
        }
    }
    fallbacks
}

fn fallback_hltb_id(
    ids: &HashMap<(String, &'static str), Vec<u32>>,
    key: &str,
    platforms: &[&'static str],
) -> Option<u32> {
    let keys = std::iter::once(key.to_owned())
        .chain(numeral_variants(key))
        .collect::<Vec<_>>();
    for platform in platforms.iter().copied().chain(std::iter::once("pc")) {
        for key in &keys {
            if let Some(id) = ids
                .get(&(key.clone(), platform))
                .and_then(|ids| ids.first())
            {
                return Some(*id);
            }
        }
    }
    None
}

struct GameEvidence {
    years: BTreeMap<&'static str, BTreeSet<u16>>,
    release: Option<u16>,
    title_year: Option<u16>,
    classic_port: bool,
}

impl GameEvidence {
    fn for_owners(games: &[Value], canonical: &[usize]) -> Vec<Self> {
        let mut evidence: Vec<_> = games.iter().map(Self::new).collect();
        for (member, &owner) in canonical.iter().enumerate() {
            if member != owner {
                for (platform, years) in evidence[member].years.clone() {
                    evidence[owner].years.entry(platform).or_insert(years);
                }
            }
        }
        evidence
    }

    fn platforms(&self, fallback: Option<&(String, &'static str)>) -> Vec<&'static str> {
        let fallback = fallback.map(|(_, platform)| *platform);
        fallback
            .into_iter()
            .chain(["ps5", "ps4"].into_iter().filter(|platform| {
                Some(*platform) != fallback && self.years.contains_key(platform)
            }))
            .collect()
    }

    fn new(game: &Value) -> Self {
        let mut years = BTreeMap::new();
        for platform in ["ps4", "ps5"] {
            if game["platforms"]
                .as_array()
                .is_some_and(|platforms| platforms.iter().any(|p| p == platform))
            {
                let dates = game["titleIds"][platform]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter_map(|id| year(game["releaseDates"][id].as_str()?))
                    .collect();
                years.insert(platform, dates);
            }
        }
        let description = game["metadata"]["description"]
            .as_str()
            .unwrap_or("")
            .to_ascii_lowercase();
        let classic_port = [
            "playstation classic",
            "original playstation adventure",
            "original playstation game",
            "ps2 game",
            "for ps2",
            "playstation 2 game",
            "originally released on the playstation",
        ]
        .iter()
        .any(|label| description.contains(label));
        Self {
            years,
            classic_port,
            release: game["metadata"]["releaseDate"].as_str().and_then(year),
            title_year: game["title"]
                .as_str()
                .and_then(qualifier_year)
                .and_then(year),
        }
    }

    fn has_release_date(&self) -> bool {
        self.title_year.is_some()
            || self.release.is_some()
            || self.years.values().any(|years| !years.is_empty())
    }

    fn has_conflicting_title_year(&self, row: &Row) -> bool {
        self.title_year
            .zip(row.year)
            .is_some_and(|(expected, actual)| expected.abs_diff(actual) > 1)
    }

    fn release_near(&self, release: Option<u16>, tolerance: u16) -> bool {
        release.is_some_and(|release| {
            self.title_year
                .into_iter()
                .chain(self.release)
                .chain(self.years.values().flatten().copied())
                .any(|known| known.abs_diff(release) <= tolerance)
        })
    }

    fn compatible(&self, provider: Provider, row: &Row, key: &str) -> bool {
        let platform_years: Vec<_> = row
            .platforms
            .iter()
            .filter_map(|platform| self.years.get(platform))
            .collect();
        if platform_years.is_empty() {
            // Other platforms can supply a score for the same edition.
            let generic_playstation = row.platforms == ["playstation"];
            let other = row.platforms == ["other"];
            let fallback_year = if generic_playstation {
                self.title_year
                    .or(self.release)
                    .or_else(|| self.years.values().flatten().copied().min())
            } else {
                self.title_year
            };
            return provider == Provider::Metacritic
                && (row.platforms == ["pc"] || generic_playstation || other)
                && (!other
                    || self.title_year.is_some()
                    || row.year.is_none()
                    || !self.has_release_date()
                    || self.release_near(row.year, 1))
                && match (fallback_year, row.year) {
                    (Some(title_year), Some(released)) => title_year.abs_diff(released) <= 1,
                    _ => key.chars().filter(|ch| ch.is_alphanumeric()).count() >= 5,
                };
        }
        // Metacritic scores are platform-specific. HLTB estimates and its year
        // describe the game, which can have several PlayStation release dates.
        let mut years = BTreeSet::new();
        match provider {
            Provider::Metacritic => {
                years.extend(platform_years.into_iter().flatten().copied());
                if years.is_empty() {
                    years.extend(self.release);
                }
            }
            Provider::HowLongToBeat => {
                if let Some(title_year) = self.title_year {
                    years.insert(title_year);
                } else {
                    years.extend(self.years.values().flatten().copied());
                    years.extend(self.release);
                }
            }
        }
        match row.year {
            Some(released) if !years.is_empty() => {
                years.iter().any(|year| year.abs_diff(released) <= 1)
            }
            _ => key.chars().filter(|ch| ch.is_alphanumeric()).count() >= 5,
        }
    }

    fn accepts_playtime_search(&self, row: &Row, key: &str) -> bool {
        if !row
            .platforms
            .iter()
            .any(|platform| *platform == "pc" || self.years.contains_key(platform))
        {
            return false;
        }
        let known_years = self.years.values().flatten().copied().chain(self.release);
        match (self.title_year, row.year) {
            (Some(expected), Some(year)) => expected.abs_diff(year) <= 1,
            (None, Some(year)) if known_years.clone().next().is_some() => known_years
                .into_iter()
                .any(|expected| expected.abs_diff(year) <= 1),
            _ => key.chars().filter(|ch| ch.is_alphanumeric()).count() >= 5,
        }
    }
}

struct Candidate<'a> {
    source: &'a Snapshot,
    row: &'a Row,
    key: String,
}

#[derive(Clone, Copy)]
struct ReviewedProviderPages {
    critic_slug: &'static str,
    playtime_id: Option<u32>,
    fallback_score_platform: Option<&'static str>,
}

fn reviewed_provider_pages(game: &Value) -> Option<ReviewedProviderPages> {
    let id = game["id"].as_str()?;
    if id == "minecraft-story-mode-the-complete-adventure" {
        return Some(ReviewedProviderPages {
            critic_slug: "minecraft-story-mode-a-telltale-games-series-the",
            playtime_id: None,
            fallback_score_platform: None,
        });
    }
    let (critic_slug, playtime_id, fallback_score_platform) = match id {
        "back-4-blood" | "back-4-blood-ultimate-edition" => ("back-4-blood", 67_709, None),
        "crisis-core-final-fantasy-vii"
        | "crisis-core-final-fantasy-vii-reunion-ps4"
        | "crisis-core-final-fantasy-vii-reunion" => {
            ("crisis-core-final-fantasy-vii-reunion", 109_435, None)
        }
        "final-fantasy-pixel-remaster" => ("final-fantasy-pixel-remaster", 3_480, None),
        "final-fantasy-ii" => ("final-fantasy-ii-pixel-remaster", 3_495, None),
        "final-fantasy-iii-3d-remake" => ("final-fantasy-iii-3d-remake", 3_497, None),
        "final-fantasy-iii-pixel-remaster" => ("final-fantasy-iii-pixel-remaster", 94_537, None),
        "final-fantasy-iv-pixel-remaster" => ("final-fantasy-iv-pixel-remaster", 3_499, None),
        "final-fantasy-v-pixel-remaster" => ("final-fantasy-v-pixel-remaster", 3_516, None),
        "final-fantasy-vi-pixel-remaster" => ("final-fantasy-vi-pixel-remaster", 3_519, None),
        "final-fantasy-ivi-pixel-remaster" => (
            "final-fantasy-pixel-remaster-ff35th-anniversary",
            130_012,
            None,
        ),
        "final-fantasy-origins" => ("final-fantasy-origins", 3_510, Some("playstation")),
        "final-fantasy-resonance" => ("final-fantasy-resonance", 187_293, None),
        "final-fantasy-tactics-the-ivalice-chronicles"
        | "final-fantasy-tactics-the-ivalice-chronicles-ps4" => (
            "final-fantasy-tactics-the-ivalice-chronicles",
            169_173,
            None,
        ),
        // HowLongToBeat lists Intergrade as an alias of the main Remake campaign.
        "final-fantasy-vii-remake-intergrade" => {
            ("final-fantasy-vii-remake-intergrade", 57_686, None)
        }
        "final-fantasy-viii" | "final-fantasy-viii-remastered" => {
            ("final-fantasy-viii-remastered", 3_524, None)
        }
        "final-fantasy-xv-multiplayer-comrades" => (
            "final-fantasy-xv-multiplayer-expansion-comrades",
            65_937,
            None,
        ),
        "final-fantasy-xv-pocket-edition-hd" => ("final-fantasy-xv-pocket-edition", 53_142, None),
        "stranger-of-paradise-final-fantasy-origin-ps4"
        | "stranger-of-paradise-final-fantasy-origin" => {
            ("stranger-of-paradise-final-fantasy-origin", 93_954, None)
        }
        "minecraft-ps5" => ("minecraft", 6_064, Some("ps5")),
        "minecraft-dungeons-ii" => ("minecraft-dungeons-ii", 183_502, None),
        "metal-gear-solid-4-guns-of-the-patriots"
        | "metal-gear-solid-4-guns-of-the-patriots-master-collection-version" => (
            "metal-gear-solid-4-guns-of-the-patriots-master",
            5_916,
            None,
        ),
        "metal-gear-solid-peace-walker-master-collection-version" => (
            "metal-gear-solid-peace-walker-master-collection",
            5_919,
            None,
        ),
        "samson-a-tyndalston-story" => ("samson", 178_539, None),
        "minecraft-story-mode" => ("minecraft-story-mode-a-telltale-games-series", 30_914, None),
        "minecraft-story-mode-season-two" => {
            ("minecraft-story-mode-season-two-the-telltale", 47_324, None)
        }
        "jojos-bizarre-adventure" => ("jojos-bizarre-adventure", 4_861, Some("playstation")),
        "jojo-s-bizarre-adventure-all-star-battle-r"
        | "jojos-bizarre-adventure-all-star-battle-r" => {
            ("jojos-bizarre-adventure-all-star-battle-r", 106_334, None)
        }
        "nba-2k27" => ("nba-2k27", 189_055, None),
        "nba-live-19-the-one-edition" => ("nba-live-19", 61_335, None),
        "prototype" => ("prototype-2009", 7_365, Some("ps3")),
        "untitled-f16463fd" | "super-comboman" => ("super-comboman-smash-edition", 20_967, None),
        "oddworld-new-n-tasty" => ("oddworld-abes-oddysee-new-n-tasty", 20_113, None),
        "need-for-speed-carbon-own-the-city" => ("need-for-speed-carbon", 14_799, Some("psp")),
        "resident-evil-2-classic" | "resident-evil-2-1998" | "resident-evil-2-1998-ps4" => {
            ("resident-evil-2-1998", 7_718, Some("playstation"))
        }
        "resident-evil-2-remake" => ("resident-evil-2", 57_479, None),
        "resident-evil-3-nemesis" | "resident-evil-3-nemesis-ps4" => {
            ("resident-evil-3-nemesis", 7_719, Some("playstation"))
        }
        "resident-evil-3" | "resident-evil-3-remake" => ("resident-evil-3", 72_822, None),
        "resident-evil-4-2005" => ("resident-evil-4-2005", 7_720, Some("ps2")),
        "resident-evil-4-2023" => ("resident-evil-4", 108_881, None),
        "silent-hill-2-classic" => ("silent-hill-2-2001", 8_523, Some("ps2")),
        "silent-hill-2" => ("silent-hill-2", 114_905, None),
        "silent-hill-shattered-memories" => ("silent-hill-shattered-memories", 8_535, Some("ps2")),
        "persona-3-portable" => ("persona-3-portable", 8_442, None),
        "persona-4-arena"
        | "persona-4-arena-ultimax"
        | "persona-4-the-ultimax-ultra-suplex-hold-remastered"
        | "persona4-the-ultimax-ultra-suplex-hold" => ("persona-4-arena-ultimax", 21_257, None),
        _ => return None,
    };
    Some(ReviewedProviderPages {
        critic_slug,
        playtime_id: Some(playtime_id),
        fallback_score_platform,
    })
}

fn complete_adventure_playtime_title(title: &str) -> bool {
    let key = title_key(title);
    matches!(
        key.strip_suffix(" edition").unwrap_or(&key),
        "minecraft story mode the complete adventure"
            | "minecraft story mode complete adventure"
            | "minecraft story mode a telltale games series the complete adventure"
    )
}

impl ReviewedProviderPages {
    fn matches_record(self, provider: Provider, record: &Value) -> bool {
        match provider {
            Provider::Metacritic => {
                metacritic_page_slug(record).as_deref() == Some(self.critic_slug)
                    // Own the City is a different game bundled under Carbon's
                    // Metacritic slug. Only its PSP score belongs to this record.
                    && (self.critic_slug != "need-for-speed-carbon" || record["platform"] == "psp")
            }
            Provider::HowLongToBeat => hltb_page_id(record).is_some_and(|id| {
                self.playtime_id.map_or_else(
                    || {
                        !matches!(id, 6064 | 30914 | 47324)
                            && record["edition"]
                                .as_str()
                                .is_none_or(complete_adventure_playtime_title)
                    },
                    |expected| id == expected,
                )
            }),
        }
    }

    fn matches_row(self, provider: Provider, row: &Row) -> bool {
        match provider {
            Provider::Metacritic => row
                .record
                .as_ref()
                .is_some_and(|record| self.matches_record(provider, record)),
            Provider::HowLongToBeat => self.playtime_id.map_or_else(
                || {
                    row.identity
                        .is_some_and(|id| !matches!(id, 0 | 6064 | 30914 | 47324))
                        && complete_adventure_playtime_title(&row.title)
                },
                |expected| row.identity == Some(expected),
            ),
        }
    }
}

fn metacritic_page_slug(record: &Value) -> Option<String> {
    let url = reqwest::Url::parse(record["url"].as_str()?).ok()?;
    if !matches!(
        url.host_str(),
        Some("metacritic.com" | "www.metacritic.com")
    ) {
        return None;
    }
    let mut path = url.path_segments()?;
    if path.next()? != "game" {
        return None;
    }
    let slug = path.next()?;
    match slug {
        "playstation" | "playstation-2" | "playstation-3" | "playstation-4" | "playstation-5"
        | "psp" | "playstation-vita" | "pc" => Some(path.next()?.to_owned()),
        _ => Some(slug.to_owned()),
    }
}

fn reviewed_playtime_id(game: &Value) -> Option<u32> {
    match game["id"].as_str()? {
        // The HD release shares the Absolution campaign and playtime page.
        "hitman-absolution-hd" => Some(4475),
        // Both console releases share a page. The game named only "Away" is separate.
        "away-the-survival-series" | "away-the-survival-series-ps4" => Some(78_270),
        // The provider includes these catalogue titles as aliases on the same page.
        "akai-katana-shin" => Some(308),
        "battle-garegga-rev-2016" => Some(913),
        "broken-sword-shadow-of-the-templars-reforged" => Some(1338),
        "disco-elysium-the-final-cut" => Some(57335),
        "esp-ra-de-psi" | "esp-ra-de-psi-bf80b344" | "untitled-bf80b344" => Some(73002),
        _ => None,
    }
}

pub(crate) fn clear_mismatched_provider_records(game: &mut Value) {
    let reviewed = reviewed_provider_pages(game);
    let playtime = reviewed_playtime_id(game);
    for container in ["/metadata/insights", "/insights"] {
        if let Some(insights) = game.pointer_mut(container).and_then(Value::as_object_mut) {
            for provider in [Provider::Metacritic, Provider::HowLongToBeat] {
                let mismatched = insights.get(provider.field()).is_some_and(|record| {
                    reviewed.is_some_and(|pages| !pages.matches_record(provider, record))
                        || provider == Provider::HowLongToBeat
                            && playtime.is_some_and(|id| hltb_page_id(record) != Some(id))
                });
                if mismatched {
                    insights.remove(provider.field());
                }
            }
        }
    }
}

struct GameIndex {
    titles: HashMap<String, BTreeSet<usize>>,
    evidence: Vec<GameEvidence>,
    keys: Vec<BTreeSet<String>>,
    primary_keys: Vec<String>,
    edition_keys: Vec<Option<String>>,
    critic_aliases: HashMap<String, BTreeSet<usize>>,
    critic_keys: Vec<BTreeSet<String>>,
    reviewed: Vec<Option<ReviewedProviderPages>>,
    playtime_ids: Vec<Option<u32>>,
    playtime_base_titles: HashMap<String, BTreeSet<usize>>,
}

impl GameIndex {
    fn new(games: &[Value], canonical: &[usize]) -> Self {
        let mut titles = HashMap::<String, BTreeSet<usize>>::new();
        let mut keys = vec![BTreeSet::new(); games.len()];
        let mut critic_aliases = HashMap::<String, BTreeSet<usize>>::new();
        let mut critic_keys = vec![BTreeSet::new(); games.len()];
        let primary_keys: Vec<_> = games
            .iter()
            .map(|game| title_key(game["title"].as_str().unwrap_or("")))
            .collect();
        let mut playtime_base_titles = HashMap::<_, BTreeSet<_>>::new();
        for (owner, key) in primary_keys.iter().enumerate() {
            if canonical[owner] == owner
                && let Some(base) = key.strip_suffix(PLAYTIME_TITLE_SUFFIX)
            {
                playtime_base_titles
                    .entry(base.to_owned())
                    .or_default()
                    .insert(owner);
            }
        }
        for (position, game) in games.iter().enumerate() {
            let owner = canonical[position];
            if let Some(title) = game["title"].as_str() {
                for key in localized_critic_title(title)
                    .map(title_key)
                    .into_iter()
                    .chain(qualified_critic_base(title))
                {
                    critic_aliases.entry(key.clone()).or_default().insert(owner);
                    critic_keys[owner].insert(key);
                }
            }
            for key in std::iter::once(&game["title"])
                .chain(game["aliases"].as_array().into_iter().flatten())
                .filter_map(Value::as_str)
                .map(title_key)
                .filter(|key| !key.is_empty())
            {
                for alternate in std::iter::once(key.clone()).chain(numeral_variants(&key)) {
                    titles.entry(alternate.clone()).or_default().insert(owner);
                    keys[owner].insert(alternate);
                }
            }
        }
        Self {
            titles,
            evidence: GameEvidence::for_owners(games, canonical),
            keys,
            primary_keys,
            critic_aliases,
            critic_keys,
            edition_keys: games
                .iter()
                .map(|game| game["title"].as_str().and_then(edition_base).map(title_key))
                .collect(),
            reviewed: games.iter().map(reviewed_provider_pages).collect(),
            playtime_ids: games.iter().map(reviewed_playtime_id).collect(),
            playtime_base_titles,
        }
    }

    fn title_owners<'a>(&'a self, key: &str) -> impl Iterator<Item = usize> + 'a {
        let owners = self.titles.get(key).into_iter().flatten();
        let key = numeral_key(key);
        let exact = move |owner: usize| numeral_key(&self.primary_keys[owner]) == key;
        let has_exact = owners.clone().copied().any(&exact);
        owners
            .copied()
            .filter(move |&owner| !has_exact || exact(owner))
    }

    fn critic_owners<'a>(&'a self, key: &str) -> impl Iterator<Item = usize> + 'a {
        self.title_owners(key)
            .chain(self.critic_aliases.get(key).into_iter().flatten().copied())
    }

    fn targets(&self, provider: Provider, row: &Row, key: &str) -> Vec<usize> {
        let mut targets: Vec<_> = self
            .titles
            .get(key)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&owner| {
                self.reviewed[owner].is_none_or(|pages| pages.matches_row(provider, row))
            })
            .filter(|&owner| {
                if provider == Provider::HowLongToBeat
                    && let Some(id) = self.playtime_ids[owner]
                {
                    return row.identity == Some(id);
                }
                self.evidence[owner].compatible(provider, row, key)
            })
            .collect();
        // A bundle's source aliases can include the names of its individual games.
        // Rank exact catalogue titles before filtering for platform compatibility.
        if provider != Provider::Metacritic || !self.same_critic_edition(&targets, row) {
            let preferred: BTreeSet<_> = self.title_owners(key).collect();
            targets.retain(|owner| preferred.contains(owner));
        }
        targets
    }

    fn same_title_on_both_platforms(&self, a: usize, b: usize) -> bool {
        let a_platforms = &self.evidence[a].years;
        let b_platforms = &self.evidence[b].years;
        self.primary_keys[a] == self.primary_keys[b]
            && a_platforms.len() == 1
            && b_platforms.len() == 1
            && a_platforms.keys().ne(b_platforms.keys())
    }

    fn accepts(&self, targets: &[usize], key: &str, owner: usize) -> bool {
        if !targets.contains(&owner) {
            return false;
        }
        if targets.len() == 1 {
            return true;
        }
        !numeral_variants(key).is_empty()
            && targets
                .iter()
                .all(|&candidate| numeral_key(&self.primary_keys[candidate]) == numeral_key(key))
    }

    fn same_critic_edition(&self, targets: &[usize], row: &Row) -> bool {
        let ([a, b], [platform @ ("ps4" | "ps5")]) = (targets, row.platforms.as_slice()) else {
            return false;
        };
        let Some(base) = edition_base(&row.title) else {
            return false;
        };
        let key = numeral_key(&title_key(&row.title));
        let base = numeral_key(&title_key(base));
        let primary = |owner: usize| {
            let key = &self.primary_keys[owner];
            numeral_key(
                key.strip_suffix(" ps4")
                    .or_else(|| key.strip_suffix(" ps5"))
                    .unwrap_or(key),
            )
        };
        if !((primary(*a) == key && primary(*b) == base)
            || (primary(*b) == key && primary(*a) == base))
        {
            return false;
        }
        let platform_year = |owner: usize| {
            let evidence = &self.evidence[owner];
            evidence
                .years
                .get(platform)?
                .first()
                .copied()
                .or(evidence.release)
        };
        match (platform_year(*a), platform_year(*b)) {
            (Some(a), Some(b)) => a.abs_diff(b) <= 1,
            _ => true,
        }
    }

    fn accepts_playtime_title_variant(&self, owner: usize, row: &Row, key: &str) -> bool {
        let evidence = &self.evidence[owner];
        self.reviewed[owner].is_none()
            && self.playtime_ids[owner].is_none()
            && self
                .playtime_base_titles
                .get(key)
                .is_some_and(|owners| owners.len() == 1 && owners.contains(&owner))
            && evidence.release_near(row.year, 1)
            && evidence.accepts_playtime_search(row, key)
            && !self.title_owners(key).any(|other| {
                other != owner && self.evidence[other].accepts_playtime_search(row, key)
            })
    }

    fn accepts_playtime_search(&self, owner: usize, row: &Row, base_key: Option<&str>) -> bool {
        if let Some(id) = self.playtime_ids[owner] {
            return row.identity == Some(id);
        }
        if let Some(pages) = self.reviewed[owner] {
            return pages.matches_row(Provider::HowLongToBeat, row);
        }
        let key = title_key(&row.title);
        if let Some(base) = base_key {
            return numeral_key(&key) == numeral_key(base)
                && self.evidence[owner].accepts_playtime_search(row, &key);
        }
        let mut owners = self
            .title_owners(&key)
            .filter(|&candidate| self.evidence[candidate].accepts_playtime_search(row, &key));
        match (owners.next(), owners.next(), owners.next()) {
            (Some(candidate), None, None) => candidate == owner,
            (Some(a), Some(b), None) => {
                [a, b].contains(&owner) && self.same_title_on_both_platforms(a, b)
            }
            _ => false,
        }
    }

    fn critic_remaster_match(&self, owner: usize, row: &Row, key: &str) -> bool {
        let Some(base) = key
            .strip_suffix(" remaster")
            .or_else(|| key.strip_suffix(" remastered"))
        else {
            return false;
        };
        numeral_key(base) == numeral_key(&self.primary_keys[owner])
            && self.evidence[owner].release_near(row.year, 1)
    }

    fn critic_title_fallback(&self, owner: usize, row: &Row, key: &str) -> bool {
        let owners: BTreeSet<_> = self.critic_owners(key).collect();
        let evidence = &self.evidence[owner];
        let edition = self.edition_keys[owner]
            .as_deref()
            .is_some_and(|base| numeral_key(base) == numeral_key(key))
            && evidence.release_near(row.year, 0)
            && owners
                .iter()
                .all(|&other| other == owner || !self.evidence[other].release_near(row.year, 0));
        let remaster = self.critic_remaster_match(owner, row, key);
        if !owners.contains(&owner) && !edition && !remaster {
            return false;
        }
        if evidence.has_conflicting_title_year(row) {
            return false;
        }
        let same_title = owners.iter().all(|&other| {
            numeral_key(&self.primary_keys[other]) == numeral_key(&self.primary_keys[owner])
                || self.critic_keys[other].contains(key)
                    && self.evidence[other].release_near(row.year, 0)
                || self.critic_keys[owner].contains(key)
                    && self.evidence[owner].release_near(row.year, 0)
        });
        let platform = row.platforms.first().copied();
        let original_classic = matches!(
            platform,
            Some("playstation" | "ps2" | "ps3" | "psp" | "vita")
        ) && evidence.classic_port
            && same_title
            && row.year.is_some_and(|year| year < 2014);
        if original_classic
            || self.critic_keys[owner].contains(key)
                && platform.is_some_and(|platform| evidence.years.contains_key(platform))
                && evidence.compatible(Provider::Metacritic, row, key)
        {
            return true;
        }
        let date_confirmed = owners
            .iter()
            .any(|&other| self.evidence[other].release_near(row.year, 1));
        let other_release = owners.iter().any(|&other| {
            self.evidence[other].has_release_date()
                && !self.evidence[other].release_near(row.year, 1)
        });
        let confirmed_same_release = same_title && date_confirmed && !other_release;
        let platform_sibling = matches!(platform, Some("ps4" | "ps5"))
            && row.year.is_some()
            && owners.iter().any(|&other| {
                self.same_title_on_both_platforms(owner, other)
                    && (!evidence.has_release_date() || evidence.release_near(row.year, 2))
                    && self.evidence[other].release_near(row.year, 1)
                    && self.evidence[other].compatible(Provider::Metacritic, row, key)
            });
        if owners.len() > 1
            && !confirmed_same_release
            && !platform_sibling
            && !(evidence.release_near(row.year, 0)
                && owners.iter().all(|&other| {
                    other == owner || !self.evidence[other].release_near(row.year, 0)
                }))
        {
            return false;
        }
        if evidence.compatible(Provider::Metacritic, row, key) {
            return true;
        }
        if matches!(platform, Some("ps4" | "ps5")) {
            return edition
                || remaster
                || evidence.release_near(row.year, 1)
                || confirmed_same_release
                || platform_sibling
                || (owners.len() == 1
                    && evidence.release.is_none()
                    && evidence.years.values().all(BTreeSet::is_empty));
        }
        matches!(
            platform,
            Some("playstation" | "ps2" | "ps3" | "psp" | "vita")
        ) && (evidence.release_near(row.year, 1)
            || (owners.len() == 1
                && evidence.release.is_none()
                && evidence.years.values().all(BTreeSet::is_empty)))
    }

    fn critic_page_port(&self, owner: usize, row: &Row, key: &str, page: &PageResult) -> bool {
        let evidence = &self.evidence[owner];
        if self.reviewed[owner].is_some()
            || evidence.title_year.is_some()
            || !self.critic_owners(key).any(|candidate| candidate == owner)
            || row
                .platforms
                .iter()
                .any(|platform| evidence.years.contains_key(platform))
        {
            return false;
        }
        let mut native_rows = page.rows.iter().filter(|native| {
            title_key(&native.title) == key
                && native
                    .platforms
                    .iter()
                    .any(|platform| evidence.years.contains_key(platform))
        });
        if row.platforms != ["playstation"]
            && native_rows.clone().next().is_none()
            && self.primary_keys[owner] == key
            && self.title_owners(key).eq(std::iter::once(owner))
        {
            return true;
        }
        native_rows.any(|native| {
            native.year.is_some()
                && evidence.compatible(Provider::Metacritic, native, key)
                && (evidence.release_near(native.year, 1)
                    || !evidence.has_release_date()
                        && numeral_key(&self.primary_keys[owner]) == numeral_key(key)
                        && native
                            .year
                            .zip(row.year)
                            .is_some_and(|(native, scored)| native.abs_diff(scored) <= 1))
        })
    }

    fn accepts_cached_title(
        &self,
        owner: usize,
        game_id: &str,
        provider: Provider,
        row: &Row,
        key: &str,
    ) -> bool {
        if provider == Provider::HowLongToBeat
            && let Some(id) = self.playtime_ids[owner]
        {
            return row.identity == Some(id);
        }
        if self.reviewed[owner].is_some() {
            return false;
        }
        if provider == Provider::Metacritic {
            return (self.keys[owner].contains(key)
                || cached_title_aliases(game_id)
                    .iter()
                    .any(|alias| title_key(alias) == key))
                && cached_metacritic_release(game_id).is_some_and(|(platform, year)| {
                    row.platforms == [platform] && row.year == Some(year)
                })
                || self.critic_title_fallback(owner, row, key);
        }

        if self.accepts_playtime_title_variant(owner, row, key) {
            return true;
        }
        let owners: Vec<_> = self.title_owners(key).collect();
        if !owners.contains(&owner)
            || (owners.len() > 1
                && !matches!(owners.as_slice(), [a, b] if self.same_title_on_both_platforms(*a, *b)))
        {
            return false;
        }
        let evidence = &self.evidence[owner];
        if let (Some(title_year), Some(page_year)) = (evidence.title_year, row.year)
            && title_year.abs_diff(page_year) > 1
        {
            return false;
        }
        row.platforms
            .iter()
            .any(|p| matches!(*p, "ps4" | "ps5" | "pc"))
    }
}

fn searched_playtime_id(
    index: &GameIndex,
    owner: usize,
    rows: &[Row],
    base_key: Option<&str>,
) -> Option<u32> {
    let mut exact = BTreeSet::new();
    let mut shortened = BTreeSet::new();
    for row in rows {
        let Some(id) = row.identity.filter(|id| *id > 0) else {
            continue;
        };
        if index.accepts_playtime_search(owner, row, base_key) {
            exact.insert(id);
        } else if base_key.is_none()
            && index.accepts_playtime_title_variant(owner, row, &title_key(&row.title))
        {
            shortened.insert(id);
        }
    }
    let matches = if exact.is_empty() { shortened } else { exact };
    matches.first().copied().filter(|_| matches.len() == 1)
}

enum PlaytimeAttempt<'a> {
    Page(u32, &'a str, Option<&'a TitleFallback>),
    VerifyPage(u32),
    Search(&'a str, Option<&'a str>),
}

// Provider page titles that differ from the storefront spelling.
fn cached_title_aliases(id: &str) -> &[&'static str] {
    match id {
        "accounting-plus" => &["Accounting+"],
        "cat-quest-ii" => &["Cat Quest II: The Lupus Empire"],
        "dnf-duel" | "dnf-duel-ps4" => &["DNF Duel: Who's Next"],
        "fia-european-truck-racing-championship" => &["Truck Racing Championship"],
        "lacuna" => &["Lacuna - A Sci-Fi Noir Adventure"],
        "metro-exodus" => &["Metro Exodus: Enhanced Edition"],
        "mudrunner" => &["Spintires: MudRunner"],
        "oddworld-stranger-s-wrath" => &["Oddworld: Stranger's Wrath HD"],
        "poppy-playtime-chapter-1" | "poppy-playtime-chapter-1-ps4" => {
            &["Poppy Playtime: Chapter 1 - A Tight Squeeze"]
        }
        "qube-2" => &["Q.U.B.E. 2"],
        "senua-s-saga-hellblade-ii" => &["Hellblade II: Senua's Saga"],
        "starwhal" => &["Starwhal: Just the Tip"],
        "tannenberg" => &["WWI Tannenberg: Eastern Front"],
        "the-caligula-effect-overdose-ps4" => &["The Caligula Effect"],
        "the-legend-of-heroes-trails-of-cold-steel-iv" => {
            &["The Legend of Heroes: Trails of Cold Steel IV - The End of Saga"]
        }
        "the-legend-of-heroes-trails-from-zero-deluxe-edition" => {
            &["The Legend of Heroes: Trails from Zero"]
        }
        "torn" => &["Torn (2018)"],
        "verdun" => &["WWI: Verdun - Western Front"],
        _ => &[],
    }
}

// Original releases for known ports whose PlayStation listing has a later date.
fn cached_metacritic_release(id: &str) -> Option<(&'static str, u16)> {
    Some(match id {
        "kingdom-come-deliverance" => ("ps4", 2018),
        "one-night-stand" => ("ps4", 2019),
        "oddworld-stranger-s-wrath" => ("ps3", 2011),
        "r4-ridge-racer-type-4" | "r4-ridge-racer-type-4-ps4" => ("playstation", 1999),
        "roki" => ("ps5", 2021),
        "shantae-half-genie-hero-ultimate-edition" => ("ps4", 2018),
        "the-legend-of-dragoon" => ("playstation", 2000),
        _ => return None,
    })
}

fn present(game: &Value, provider: Provider) -> bool {
    current_insight(game, provider).is_some()
}

fn current_insight(game: &Value, provider: Provider) -> Option<&Value> {
    match provider {
        Provider::Metacritic => metacritic(game),
        Provider::HowLongToBeat => how_long_to_beat(game),
    }
}

fn insight_date(record: &Value) -> Option<chrono::NaiveDate> {
    ["snapshotAt", "checkedAt"].into_iter().find_map(|field| {
        chrono::NaiveDate::parse_from_str(record[field].as_str()?.get(..10)?, "%Y-%m-%d").ok()
    })
}

fn hltb_page_id(record: &Value) -> Option<u32> {
    let url = reqwest::Url::parse(record["url"].as_str()?).ok()?;
    if !matches!(
        url.host_str(),
        Some("howlongtobeat.com" | "www.howlongtobeat.com")
    ) {
        return None;
    }
    url.path()
        .strip_prefix("/game/")?
        .trim_end_matches('/')
        .parse()
        .ok()
}

fn score_priority(record: &Value, platforms: &[&str]) -> u8 {
    match record["platform"].as_str() {
        Some("ps5") if platforms.contains(&"ps5") => 9,
        Some("ps4") if platforms.contains(&"ps4") => 8,
        Some("pc") => 7,
        Some("ps5") => 6,
        Some("ps4") => 5,
        Some("ps3") => 4,
        Some("ps2") => 3,
        Some("playstation" | "psp" | "vita") => 2,
        Some(platform) if !platform.is_empty() => 1,
        _ => 0,
    }
}

fn reconcile_insight(
    provider: Provider,
    current: Option<&Value>,
    mut incoming: Value,
    platforms: &[&str],
    refresh_equal_date: bool,
) -> Option<Value> {
    let Some(current) = current else {
        return Some(incoming);
    };
    let incoming_date = insight_date(&incoming);
    let current_date = insight_date(current);
    let newer = incoming_date > current_date
        || (refresh_equal_date && incoming_date.is_some() && incoming_date == current_date);
    match provider {
        Provider::Metacritic => {
            let priority = score_priority(&incoming, platforms);
            let existing = score_priority(current, platforms);
            if priority < existing || priority == existing && !newer {
                return None;
            }
            if incoming["url"].is_null()
                && incoming["platform"] == current["platform"]
                && let Some(url) = current.get("url")
            {
                incoming["url"] = url.clone();
            }
        }
        Provider::HowLongToBeat => {
            let same_page = match (hltb_page_id(current), hltb_page_id(&incoming)) {
                (Some(current_id), incoming_id) if Some(current_id) != incoming_id => return None,
                (Some(_), Some(_)) => true,
                _ => false,
            };
            if !newer && !same_page {
                return None;
            }
            // Keep the newest values and fill missing categories from the same page.
            let older = (!newer).then(|| std::mem::replace(&mut incoming, current.clone()));
            let older = older.as_ref().unwrap_or(current);
            for field in PLAYTIME_FIELDS {
                if hours(&incoming, field).is_none() && hours(older, field).is_some() {
                    if !same_page {
                        return None;
                    }
                    incoming[field] = older[field].clone();
                }
            }
        }
    }
    Some(incoming)
}

pub(crate) fn restore_packaged(
    games: &mut [Value],
    canonical: &[usize],
    package: &GamesPackage,
) -> [usize; 2] {
    let archived = package
        .games
        .iter()
        .map(|game| (game.orbit_id.as_str(), game))
        .collect::<HashMap<_, _>>();
    let legacy_by_owner = {
        let mut legacy_by_owner = vec![Vec::new(); games.len()];
        for (id, owner) in canonical_insight_owners(games, canonical) {
            if games[owner]["id"].as_str() != Some(id)
                && let Some(previous) = archived.get(id)
            {
                legacy_by_owner[owner].push(*previous);
            }
        }
        legacy_by_owner
    };
    let evidence = GameEvidence::for_owners(games, canonical);
    let mut added = [0, 0];
    for (position, game) in games.iter_mut().enumerate() {
        if canonical[position] != position {
            continue;
        }
        let archive_title_key = |title: &str| title_key(catalogue_display_base(title));
        let names: BTreeSet<_> = std::iter::once(&game["title"])
            .chain(game["aliases"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .map(archive_title_key)
            .filter(|title| !title.is_empty())
            .collect();
        let matches_title =
            |previous: &crate::schema::Game| names.contains(&archive_title_key(&previous.title));
        let legacy = legacy_by_owner[position]
            .iter()
            .copied()
            .filter(|previous| matches_title(previous));
        let direct = game["id"]
            .as_str()
            .and_then(|id| archived.get(id).copied())
            .filter(|previous| previous.title.is_empty() || matches_title(previous));
        let playstation_ids = title_ids(game);
        let previous_for = |valid: fn(&crate::schema::Game) -> bool| {
            direct.filter(|game| valid(game)).or_else(|| {
                let mut candidates = legacy.clone().filter(|game| valid(game));
                // A localized package and its English index entry can share one owner.
                let mut package_matches = candidates.clone().filter(|previous| {
                    playstation_ids
                        .iter()
                        .any(|id| previous.playstation_title_ids.contains(id))
                });
                if let Some(candidate) = package_matches.next() {
                    return package_matches.next().is_none().then_some(candidate);
                }
                let candidate = candidates.next()?;
                candidates.next().is_none().then_some(candidate)
            })
        };
        let platforms = evidence[position].platforms(platform_suffix_fallback(game).as_ref());
        let reviewed = reviewed_provider_pages(game);
        if let Some(record) =
            previous_for(|game| game.metacritic_score.is_some_and(|score| score <= 100))
                .and_then(packaged_metacritic)
        {
            let current = metacritic(game);
            let archived_link = current
                .filter(|current| {
                    current["url"].is_null()
                        && current["platform"].is_string()
                        && current["platform"] == record["platform"]
                        && current["score"] == record["score"]
                })
                .filter(|_| {
                    record["url"]
                        .as_str()
                        .is_some_and(|url| url.starts_with("https://"))
                        && metacritic_page_slug(&record).is_some_and(|slug| {
                            !slug.is_empty()
                                && (names.iter().any(|name| metacritic_slug(name) == slug)
                                    || reviewed.is_some_and(|pages| {
                                        pages.matches_record(Provider::Metacritic, &record)
                                    }))
                        })
                })
                .map(|current| {
                    let mut current = current.clone();
                    current["url"] = record["url"].clone();
                    current
                });
            if let Some(record) =
                reconcile_insight(Provider::Metacritic, current, record, &platforms, false)
                    .or(archived_link)
                && current != Some(&record)
                && reviewed.is_none_or(|pages| pages.matches_record(Provider::Metacritic, &record))
            {
                game["metadata"]["insights"]["metacritic"] = record;
                added[0] += 1;
            }
        }
        if let Some(record) =
            previous_for(|game| packaged_playtime(game).is_some()).and_then(packaged_playtime)
        {
            let current = how_long_to_beat(game);
            if let Some(record) =
                reconcile_insight(Provider::HowLongToBeat, current, record, &platforms, false)
                && current != Some(&record)
                && reviewed
                    .is_none_or(|pages| pages.matches_record(Provider::HowLongToBeat, &record))
                && reviewed_playtime_id(game).is_none_or(|id| hltb_page_id(&record) == Some(id))
            {
                game["metadata"]["insights"]["howLongToBeat"] = record;
                added[1] += 1;
            }
        }
    }
    added
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CachedPageCoverage {
    pages_read: usize,
    pages_with_data: usize,
    pages_matched: usize,
    records_refreshed: usize,
    invalid_records: usize,
    unmatched_pages: Vec<String>,
}

/// Import validated page results independently of the requested lookup order.
pub(crate) fn apply_cached_pages(
    games: &mut [Value],
    canonical: &[usize],
    cache_dir: &Path,
) -> crate::Result<([usize; 2], [CachedPageCoverage; 2])> {
    apply_cached_pages_for_package(games, canonical, cache_dir, &mut HashMap::new())
}

pub(crate) fn apply_cached_pages_for_package(
    games: &mut [Value],
    canonical: &[usize],
    cache_dir: &Path,
    published: &mut HashMap<usize, &mut Game>,
) -> crate::Result<([usize; 2], [CachedPageCoverage; 2])> {
    let mut coverage: [CachedPageCoverage; 2] = Default::default();
    let entries = match fs::read_dir(cache_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(([0, 0], coverage));
        }
        Err(error) => return Err(error.into()),
    };
    // Staging may already have applied the same cache entry. Compare against
    // the published protobuf when deciding whether to update an existing game.
    let published_insights: HashMap<_, _> = published
        .iter()
        .map(|(&owner, game)| (owner, [packaged_metacritic(game), packaged_playtime(game)]))
        .collect();
    let mut index = GameIndex::new(games, canonical);
    let reviewed = index
        .reviewed
        .iter()
        .copied()
        .enumerate()
        .filter_map(|(owner, pages)| (canonical[owner] == owner).then_some((owner, pages?)))
        .collect::<Vec<_>>();
    let mut playtime_owners = HashMap::<u32, Vec<usize>>::new();
    for (owner, id) in index.playtime_ids.iter().enumerate() {
        if canonical[owner] == owner
            && let Some(id) = id
        {
            playtime_owners.entry(*id).or_default().push(owner);
        }
    }
    let mut fallback_by_key: HashMap<String, Vec<(usize, String, Option<&'static str>, bool)>> =
        HashMap::new();
    for (owner, game) in games.iter().enumerate() {
        for alias in cached_title_aliases(game["id"].as_str().unwrap_or("")) {
            let key = title_key(alias);
            for alternate in numeral_variants(&key)
                .into_iter()
                .chain(std::iter::once(key))
            {
                index
                    .titles
                    .entry(alternate)
                    .or_default()
                    .insert(canonical[owner]);
            }
        }
        if canonical[owner] != owner {
            continue;
        }
        let title = game["title"].as_str().unwrap_or("");
        let platform = platform_suffix_fallback(game);
        let mut keys = vec![TitleFallback {
            key: title_key(title),
            platform: None,
            base_game: false,
            status: "added",
        }];
        keys.extend(title_fallbacks(title, platform.as_ref()));
        for variant in keys {
            fallback_by_key
                .entry(numeral_key(&variant.key))
                .or_default()
                .push((owner, variant.key, variant.platform, variant.base_game));
        }
    }
    let mut paths = entries
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.sort();
    let mut best: HashMap<(usize, usize), ((u8, u8, u64), Value)> = HashMap::new();
    for path in paths {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let (provider, provider_index) =
            if name.starts_with("metacritic-") && name.ends_with(".json") {
                (Provider::Metacritic, 0)
            } else if name.starts_with("howlongtobeat-") && name.ends_with(".json") {
                (Provider::HowLongToBeat, 1)
            } else {
                continue;
            };
        if matches!(
            name,
            "metacritic-retry.json" | "howLongToBeat-retry.json" | "howlongtobeat-retry.json"
        ) {
            continue;
        }
        let mut result = PageResult::read(&path)
            .map_err(|error| format!("Invalid insight page cache {}: {error}", path.display()))?;
        let page_coverage = &mut coverage[provider_index];
        page_coverage.pages_read += 1;
        if provider == Provider::HowLongToBeat {
            let Some(id) = name
                .strip_prefix("howlongtobeat-")
                .and_then(|name| name.strip_suffix(".json"))
                .and_then(|id| id.parse::<u32>().ok())
            else {
                return Err(format!("Invalid HowLongToBeat cache filename {name}").into());
            };
            if result.rows.iter().any(|row| row.identity != Some(id)) {
                return Err(format!("HowLongToBeat page ID does not match {name}").into());
            }
        }
        for row in &mut result.rows {
            if row.record.as_ref().is_some_and(|record| match provider {
                Provider::Metacritic => score(record).is_none(),
                Provider::HowLongToBeat => PLAYTIME_FIELDS
                    .iter()
                    .all(|field| hours(record, field).is_none()),
            }) {
                row.record = None;
                page_coverage.invalid_records += 1;
            }
        }
        if !result.rows.iter().any(|row| row.record.is_some()) {
            continue;
        }
        page_coverage.pages_with_data += 1;
        let mut owners = BTreeSet::new();
        for row in result.rows.iter().filter(|row| row.record.is_some()) {
            let key = title_key(&row.title);
            if provider == Provider::HowLongToBeat
                && let Some(id) = row.identity
            {
                owners.extend(playtime_owners.get(&id).into_iter().flatten().copied());
                owners.extend(
                    index
                        .playtime_base_titles
                        .get(&key)
                        .into_iter()
                        .flatten()
                        .copied(),
                );
            }
            owners.extend(index.titles.get(&key).into_iter().flatten().copied());
            if provider == Provider::Metacritic {
                owners.extend(index.critic_owners(&key));
                if let Some(base) = key
                    .strip_suffix(" remaster")
                    .or_else(|| key.strip_suffix(" remastered"))
                {
                    owners.extend(index.title_owners(base));
                }
            }
            owners.extend(
                reviewed.iter().filter_map(|(owner, pages)| {
                    pages.matches_row(provider, row).then_some(*owner)
                }),
            );
            if let Some(fallbacks) = fallback_by_key.get(&numeral_key(&key)) {
                owners.extend(fallbacks.iter().map(|(owner, _, _, _)| *owner));
            }
        }
        let mut matched = false;
        for owner in owners {
            let game_id = games[owner]["id"].as_str().unwrap_or("");
            let platforms =
                index.evidence[owner].platforms(platform_suffix_fallback(&games[owner]).as_ref());
            let (title_match, exact_rank) = if provider == Provider::Metacritic {
                let record = lookup_critic_insight(&index, owner, game_id, &platforms, &result);
                let native = record.as_ref().is_some_and(|record| {
                    record["platform"]
                        .as_str()
                        .is_some_and(|platform| platforms.contains(&platform))
                });
                (record, native)
            } else {
                let exact = page_insight(&index, owner, provider, &result);
                let matched = exact.is_some();
                let record = exact
                    .or_else(|| cached_title_insight(&index, owner, game_id, provider, &result));
                (record, matched)
            };
            let match_rank = u8::from(title_match.is_some()) + u8::from(exact_rank);
            let record = title_match.or_else(|| {
                result
                    .rows
                    .iter()
                    .filter(|row| row.record.is_some())
                    .find_map(|row| {
                        let key = numeral_key(&title_key(&row.title));
                        fallback_by_key
                            .get(&key)?
                            .iter()
                            .filter(|(candidate, _, _, _)| *candidate == owner)
                            .find_map(|(_, title, platform, base_game)| {
                                let single = platform.map(|platform| [platform]);
                                let allowed = single
                                    .as_ref()
                                    .map(|values| values.as_slice())
                                    .unwrap_or(&platforms);
                                fallback_page_insight(
                                    &index, owner, provider, &result, title, allowed, *base_game,
                                )
                            })
                    })
            });
            if let Some(record) = record {
                matched = true;
                let current = cached_page_baseline(
                    &games[owner],
                    provider,
                    published_insights
                        .get(&owner)
                        .map(|records| &records[provider_index]),
                );
                let staged = current_insight(&games[owner], provider);
                if match_rank == 0
                    && [current, staged]
                        .into_iter()
                        .flatten()
                        .any(|current| match provider {
                            Provider::Metacritic => {
                                current["url"].is_null() || current["url"] != record["url"]
                            }
                            Provider::HowLongToBeat => {
                                hltb_page_id(current).is_none()
                                    || hltb_page_id(current) != hltb_page_id(&record)
                            }
                        })
                {
                    continue;
                }
                let priority = (
                    match_rank,
                    score_priority(&record, &platforms),
                    result.checked_timestamp(),
                );
                let Some(record) = reconcile_insight(provider, current, record, &platforms, true)
                else {
                    continue;
                };
                if published_insights.contains_key(&owner)
                    && reconcile_insight(provider, staged, record.clone(), &platforms, true)
                        .is_none()
                {
                    continue;
                }
                match best.entry((owner, provider_index)) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert((priority, record));
                    }
                    std::collections::hash_map::Entry::Occupied(mut entry)
                        if priority > entry.get().0 =>
                    {
                        entry.insert((priority, record));
                    }
                    _ => {}
                }
            }
        }
        if matched {
            page_coverage.pages_matched += 1;
        } else {
            page_coverage.unmatched_pages.push(name.to_owned());
        }
    }
    let mut added = [0, 0];
    for ((owner, provider_index), (_, record)) in best {
        let provider = [Provider::Metacritic, Provider::HowLongToBeat][provider_index];
        let current = cached_page_baseline(
            &games[owner],
            provider,
            published_insights
                .get(&owner)
                .map(|records| &records[provider_index]),
        );
        if current == Some(&record) {
            continue;
        }
        if current.is_some() {
            coverage[provider_index].records_refreshed += 1;
        } else {
            added[provider_index] += 1;
        }
        if let Some(game) = published.get_mut(&owner) {
            match provider {
                Provider::Metacritic => set_metacritic(game, &record),
                Provider::HowLongToBeat => set_playtime(game, &record),
            }
        }
        games[owner]["metadata"]["insights"][provider.field()] = record;
    }
    Ok((added, coverage))
}

fn cached_page_baseline<'a>(
    game: &'a Value,
    provider: Provider,
    published_record: Option<&'a Option<Value>>,
) -> Option<&'a Value> {
    match published_record {
        Some(record) => record.as_ref(),
        None => current_insight(game, provider),
    }
}

pub(crate) fn apply_staged_insights(
    games: &[Value],
    canonical: &[usize],
    published: HashMap<usize, &mut Game>,
) {
    if published.is_empty() {
        return;
    }
    let evidence = GameEvidence::for_owners(games, canonical);
    for (owner, previous) in published {
        let fallback = platform_suffix_fallback(&games[owner]);
        let platforms = evidence[owner].platforms(fallback.as_ref());
        for provider in [Provider::Metacritic, Provider::HowLongToBeat] {
            let Some(record) = current_insight(&games[owner], provider) else {
                continue;
            };
            let current = match provider {
                Provider::Metacritic => packaged_metacritic(previous),
                Provider::HowLongToBeat => packaged_playtime(previous),
            };
            if current.as_ref() != Some(record)
                && let Some(record) =
                    reconcile_insight(provider, current.as_ref(), record.clone(), &platforms, true)
            {
                match provider {
                    Provider::Metacritic => set_metacritic(previous, &record),
                    Provider::HowLongToBeat => set_playtime(previous, &record),
                }
            }
        }
    }
}

fn same_game(provider: Provider, candidates: &[Candidate<'_>]) -> bool {
    let Some(first) = candidates.first() else {
        return false;
    };
    if provider == Provider::HowLongToBeat {
        return candidates
            .iter()
            .all(|candidate| candidate.row.identity == first.row.identity);
    }
    if candidates
        .iter()
        .any(|candidate| numeral_key(&candidate.key) != numeral_key(&first.key))
    {
        return false;
    }
    for platform in ["ps4", "ps5", "playstation", "ps2", "ps3", "psp", "vita"] {
        let mut years = BTreeSet::new();
        let mut scores = BTreeMap::new();
        for candidate in candidates
            .iter()
            .filter(|candidate| candidate.row.platforms.contains(&platform))
        {
            years.extend(candidate.row.year);
            if let Some(record) = &candidate.row.record {
                let score = &record["score"];
                if scores
                    .insert(candidate.source.dated_at(), score)
                    .is_some_and(|known| known != score)
                {
                    return false;
                }
            }
        }
        if matches!((years.first(), years.last()), (Some(old), Some(new)) if new - old > 1) {
            return false;
        }
    }
    true
}

pub(super) fn apply<'a>(
    games: &mut [Value],
    canonical: &[usize],
    snapshots: impl Iterator<Item = &'a Snapshot> + Clone,
) -> [usize; 2] {
    if snapshots.clone().next().is_none() {
        return [0, 0];
    }
    let index = GameIndex::new(games, canonical);
    let mut edition_owners = HashMap::<String, Vec<usize>>::new();
    for (owner, base) in index.edition_keys.iter().enumerate() {
        if canonical[owner] == owner
            && index.reviewed[owner].is_none()
            && let Some(base) = base
        {
            edition_owners
                .entry(numeral_key(base))
                .or_default()
                .push(owner);
        }
    }

    let mut added = [0, 0];
    for (provider_index, provider) in [Provider::Metacritic, Provider::HowLongToBeat]
        .into_iter()
        .enumerate()
    {
        let mut candidates: Vec<Vec<Candidate<'_>>> =
            (0..games.len()).map(|_| Vec::new()).collect();
        let mut editions: Vec<Vec<Candidate<'_>>> = (0..games.len()).map(|_| Vec::new()).collect();
        let mut critic_fallbacks: Vec<Vec<Candidate<'_>>> =
            (0..games.len()).map(|_| Vec::new()).collect();
        let mut ambiguous = BTreeSet::new();
        for source in snapshots
            .clone()
            .filter(|source| source.provider == provider)
        {
            for row in &source.rows {
                let key = title_key(&row.title);
                let matched = index.targets(provider, row, &key);
                if provider == Provider::Metacritic && row.record.is_some() {
                    let remaster_base = key
                        .strip_suffix(" remaster")
                        .or_else(|| key.strip_suffix(" remastered"));
                    let owners: BTreeSet<_> = index
                        .critic_owners(&key)
                        .chain(
                            remaster_base
                                .into_iter()
                                .flat_map(|base| index.title_owners(base)),
                        )
                        .chain(
                            edition_owners
                                .get(&numeral_key(&key))
                                .into_iter()
                                .flatten()
                                .copied(),
                        )
                        .collect();
                    for owner in owners {
                        if index.reviewed[owner].is_none()
                            && !matched.contains(&owner)
                            // A regional alias is checked against a provider page before importing a score.
                            && (!index.critic_keys[owner].contains(&key)
                                || index.evidence[owner].title_year.is_some())
                            && index.critic_title_fallback(owner, row, &key)
                        {
                            critic_fallbacks[owner].push(Candidate {
                                source,
                                row,
                                key: key.clone(),
                            });
                        }
                    }
                }
                if row.record.is_some()
                    && let Some(owners) = edition_owners.get(&numeral_key(&key))
                {
                    for &owner in owners {
                        if index.evidence[owner].compatible(provider, row, &key)
                            && match provider {
                                Provider::Metacritic => matched.iter().all(|&other| other == owner),
                                Provider::HowLongToBeat => index.playtime_ids[owner].is_none(),
                            }
                        {
                            editions[owner].push(Candidate {
                                source,
                                row,
                                key: key.clone(),
                            });
                        }
                    }
                }
                match matched.as_slice() {
                    [owner] => candidates[*owner].push(Candidate { source, row, key }),
                    [a, b]
                        if provider == Provider::HowLongToBeat
                            && index.same_title_on_both_platforms(*a, *b)
                            || provider == Provider::Metacritic
                                && index.same_critic_edition(&matched, row) =>
                    {
                        candidates[*a].push(Candidate {
                            source,
                            row,
                            key: key.clone(),
                        });
                        candidates[*b].push(Candidate { source, row, key });
                    }
                    // Cross-platform score fallbacks cannot disqualify an
                    // independently matched PlayStation score.
                    _ if row.record.is_some()
                        && !(provider == Provider::Metacritic
                            && matches!(
                                row.platforms.as_slice(),
                                ["pc"] | ["playstation"] | ["other"]
                            )) =>
                    {
                        ambiguous.extend(matched)
                    }
                    _ => {}
                }
            }
        }
        for (position, game) in games.iter_mut().enumerate() {
            let exact = &mut candidates[position];
            if provider == Provider::Metacritic {
                let is_native = |candidate: &Candidate<'_>| {
                    candidate
                        .row
                        .platforms
                        .iter()
                        .any(|p| index.evidence[position].years.contains_key(p))
                };
                if exact
                    .iter()
                    .any(|candidate| candidate.row.record.is_some() && is_native(candidate))
                {
                    exact.retain(is_native);
                }
            }
            if provider == Provider::Metacritic && index.edition_keys[position].is_some() {
                let title = numeral_key(&index.primary_keys[position]);
                if exact.iter().any(|candidate| {
                    candidate.row.record.is_some() && numeral_key(&candidate.key) == title
                }) {
                    exact.retain(|candidate| numeral_key(&candidate.key) == title);
                }
            }
            let candidates = if exact.iter().any(|candidate| candidate.row.record.is_some()) {
                exact
            } else if editions[position]
                .iter()
                .any(|candidate| candidate.row.record.is_some())
            {
                &editions[position]
            } else {
                &critic_fallbacks[position]
            };
            if present(game, provider)
                || ambiguous.contains(&position)
                || !same_game(provider, candidates)
            {
                continue;
            }
            let platforms = index.evidence[position].platforms(None);
            let Some((best, record)) = candidates
                .iter()
                .filter_map(|candidate| Some((candidate, candidate.row.record.as_ref()?)))
                .max_by_key(|(candidate, record)| {
                    (
                        if provider == Provider::Metacritic {
                            score_priority(record, &platforms)
                        } else {
                            0
                        },
                        candidate.source.dated_at(),
                        candidate.row.platforms.contains(&"ps5"),
                    )
                })
            else {
                continue;
            };
            let mut record = record.clone();
            record["checkedAt"] = json!(best.source.checked_at);
            if let Some(snapshot_at) = &best.source.snapshot_at {
                record["snapshotAt"] = json!(snapshot_at);
            }
            record["dataSource"] = json!(best.source.url);
            if let Some(license) = &best.source.license {
                record["license"] = json!(license);
            }
            game["metadata"]["insights"][provider.field()] = record;
            added[provider_index] += 1;
        }
    }
    added
}

fn metacritic_slug(key: &str) -> String {
    let verified = match key {
        "demon slayer kimetsu no yaiba the hinokami chronicles" => {
            "demon-slayer-kimetsu-no-yaiba-the-hinokami"
        }
        "kingdom hearts hd 1 5 + 2 5 remix" => "kingdom-hearts-hd-i5-plus-ii5-remix",
        "kingdom hearts hd 2 8 final chapter prologue" => {
            "kingdom-hearts-hd-28-final-chapter-prologue"
        }
        _ => "",
    };
    if !verified.is_empty() {
        return verified.into();
    }
    key.split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn platform_rank(row: &Row) -> u8 {
    [
        "ps5",
        "ps4",
        "pc",
        "ps3",
        "ps2",
        "playstation",
        "vita",
        "psp",
    ]
    .into_iter()
    .zip([7, 6, 5, 4, 3, 2, 1, 1])
    .find_map(|(platform, rank)| row.platforms.contains(&platform).then_some(rank))
    .unwrap_or(0)
}

fn page_insight(
    index: &GameIndex,
    owner: usize,
    provider: Provider,
    result: &PageResult,
) -> Option<Value> {
    if provider == Provider::HowLongToBeat
        && let Some(id) = index.playtime_ids[owner]
    {
        let record = result.rows.iter().find_map(|row| {
            (row.identity == Some(id))
                .then_some(row.record.as_ref())
                .flatten()
        })?;
        return Some(page_record(result, record));
    }
    let platforms = index.evidence[owner].platforms(None);
    if let Some(pages) = index.reviewed[owner] {
        return result
            .rows
            .iter()
            .filter_map(|row| {
                let record = row.record.as_ref()?;
                if !pages.matches_row(provider, row) {
                    return None;
                }
                let rank = match provider {
                    Provider::Metacritic => (
                        row.platforms.iter().any(|p| platforms.contains(p)),
                        pages
                            .fallback_score_platform
                            .is_some_and(|preferred| record["platform"] == preferred),
                        score_priority(record, &platforms),
                    ),
                    Provider::HowLongToBeat => (
                        row.platforms.iter().any(|p| platforms.contains(p)),
                        false,
                        platform_rank(row),
                    ),
                };
                Some((rank, record))
            })
            .max_by_key(|(rank, _)| *rank)
            .map(|(_, record)| page_record(result, record));
    }
    let (_, record) = result
        .rows
        .iter()
        .filter_map(|row| {
            let record = row.record.as_ref()?;
            let key = title_key(&row.title);
            let targets = index.targets(provider, row, &key);
            (index.accepts(&targets, &key, owner)
                || provider == Provider::Metacritic
                    && targets.contains(&owner)
                    && index.same_critic_edition(&targets, row))
            .then_some((row, record))
        })
        .max_by_key(|(row, record)| match provider {
            Provider::Metacritic => score_priority(record, &platforms),
            Provider::HowLongToBeat => platform_rank(row),
        })?;
    Some(page_record(result, record))
}

fn cached_title_insight(
    index: &GameIndex,
    owner: usize,
    game_id: &str,
    provider: Provider,
    result: &PageResult,
) -> Option<Value> {
    let platforms = index.evidence[owner].platforms(None);
    result
        .rows
        .iter()
        .filter_map(|row| {
            let record = row.record.as_ref()?;
            let key = title_key(&row.title);
            (index.accepts_cached_title(owner, game_id, provider, row, &key)
                || provider == Provider::Metacritic
                    && index.critic_page_port(owner, row, &key, result))
            .then_some((row, record))
        })
        .max_by_key(|(row, record)| match provider {
            Provider::Metacritic => (false, false, score_priority(record, &platforms)),
            Provider::HowLongToBeat => (
                row.platforms.iter().any(|p| platforms.contains(p)),
                row.platforms.contains(&"pc"),
                platform_rank(row),
            ),
        })
        .map(|(_, record)| page_record(result, record))
}

fn lookup_critic_insight(
    index: &GameIndex,
    owner: usize,
    game_id: &str,
    platforms: &[&str],
    result: &PageResult,
) -> Option<Value> {
    let provider = Provider::Metacritic;
    let exact = page_insight(index, owner, provider, result);
    if exact.as_ref().is_some_and(|record| {
        record["platform"]
            .as_str()
            .is_some_and(|platform| platforms.contains(&platform))
    }) {
        return exact;
    }
    cached_title_insight(index, owner, game_id, provider, result)
        .into_iter()
        .chain(exact)
        .max_by_key(|record| score_priority(record, platforms))
}

fn page_record(result: &PageResult, record: &Value) -> Value {
    let mut record = record.clone();
    record["checkedAt"] = json!(result.checked_at());
    record["dataSource"] = record["url"].clone();
    record
}

fn fallback_page_insight(
    index: &GameIndex,
    owner: usize,
    provider: Provider,
    result: &PageResult,
    key: &str,
    platforms: &[&'static str],
    base_game: bool,
) -> Option<Value> {
    if index.reviewed[owner].is_some() {
        return page_insight(index, owner, provider, result);
    }
    let (_, record) = result
        .rows
        .iter()
        .filter_map(|row| {
            let record = row.record.as_ref()?;
            let row_key = title_key(&row.title);
            if numeral_key(&row_key) != numeral_key(key) {
                return (provider == Provider::HowLongToBeat
                    && key == index.primary_keys[owner]
                    && index.accepts_playtime_title_variant(owner, row, &row_key))
                .then_some((row, record));
            }
            match provider {
                Provider::Metacritic => {
                    let edition = index.edition_keys[owner].as_deref() == Some(key);
                    if index.evidence[owner].has_conflicting_title_year(row)
                        || (!base_game && !index.evidence[owner].compatible(provider, row, key))
                        || row.platforms.is_empty()
                        || ((!base_game || edition)
                            && index
                                .targets(provider, row, &row_key)
                                .into_iter()
                                .any(|candidate| candidate != owner))
                    {
                        return None;
                    }
                }
                Provider::HowLongToBeat => {
                    if index.playtime_ids[owner].is_some_and(|id| row.identity != Some(id)) {
                        return None;
                    }
                    // Playtime is game-wide; a later console release can share
                    // the page even when its release year differs.
                    if (!row.platforms.iter().any(|p| platforms.contains(p))
                        && !row.platforms.contains(&"pc"))
                        || index.evidence[owner]
                            .title_year
                            .zip(row.year)
                            .is_some_and(|(expected, year)| expected.abs_diff(year) > 1)
                    {
                        return None;
                    }
                }
            }
            Some((row, record))
        })
        .max_by_key(|(row, record)| match provider {
            Provider::Metacritic => score_priority(record, platforms),
            Provider::HowLongToBeat => platform_rank(row),
        })?;
    Some(page_record(result, record))
}

fn prioritize_metacritic_lookups(owners: &mut [usize], games: &[Value], today: chrono::NaiveDate) {
    owners.sort_by_cached_key(|&owner| std::cmp::Reverse(unscored_release(&games[owner], today)));
}

pub(super) fn lookup_missing<'a>(
    games: &mut [Value],
    canonical: &[usize],
    sources: impl Iterator<Item = &'a Snapshot>,
    settings: &InsightLookups,
    fetcher: &mut PageFetcher,
    stage_dir: &Path,
) -> crate::Result<[usize; 2]> {
    let index = GameIndex::new(games, canonical);
    let mut ids = vec![BTreeSet::new(); games.len()];
    let mut alternate_ids = vec![BTreeSet::new(); games.len()];
    let mut fallback_ids = HashMap::<(String, &'static str), Vec<u32>>::new();
    let mut unclassified_ids = HashMap::<String, BTreeSet<u32>>::new();
    if settings.uses(Provider::HowLongToBeat) {
        for source in sources.filter(|source| source.provider == Provider::HowLongToBeat) {
            for row in &source.rows {
                if let Some(id) = row.identity {
                    let key = title_key(&row.title);
                    if row.platforms.is_empty() {
                        unclassified_ids.entry(key).or_default().insert(id);
                        continue;
                    }
                    for &platform in &row.platforms {
                        if matches!(platform, "ps4" | "ps5" | "pc") {
                            let candidates =
                                fallback_ids.entry((key.clone(), platform)).or_default();
                            if !candidates.contains(&id) {
                                candidates.push(id);
                            }
                        }
                    }
                    let targets = index.targets(source.provider, row, &key);
                    for &owner in &targets {
                        if index.accepts(&targets, &key, owner) {
                            ids[owner].insert(id);
                        }
                    }
                    for &owner in index.playtime_base_titles.get(&key).into_iter().flatten() {
                        if index.accepts_playtime_title_variant(owner, row, &key) {
                            alternate_ids[owner].insert(id);
                        }
                    }
                }
            }
        }
    }
    let mut owners = games
        .iter()
        .enumerate()
        .filter_map(|(owner, _game)| (canonical[owner] == owner).then_some(owner))
        .collect::<Vec<_>>();
    let mut queued = vec![Vec::new(); games.len()];
    let id_owners = canonical_insight_owners(games, canonical);
    if settings.game_order_path.is_some() {
        owners.clear();
        for id in &settings.game_order {
            if let Some(&owner) = id_owners.get(id.as_str()) {
                if queued[owner].is_empty() {
                    owners.push(owner);
                }
                queued[owner].push(id.as_str());
            }
        }
    }
    if let Some(selected) = &settings.update_game_ids {
        owners.retain(|&owner| {
            games[owner]["id"]
                .as_str()
                .is_some_and(|id| selected.contains(id))
        });
    }
    if settings.game_order_path.is_none() && settings.uses(Provider::Metacritic) {
        prioritize_metacritic_lookups(&mut owners, games, chrono::Utc::now().date_naive());
    }
    let mut configured_hltb = vec![BTreeSet::new(); games.len()];
    for (id, owner) in id_owners {
        if let Some(page) = settings.how_long_to_beat_id(id) {
            configured_hltb[owner].insert(page);
        }
    }
    let mut completions = settings
        .game_order_path
        .as_deref()
        .map(CompletionBatch::new);
    let total = owners.len();
    let mut added = [0, 0];
    for (position, owner) in owners.into_iter().enumerate() {
        let previous_added = added;
        let game = &mut games[owner];
        let raw_title = game["title"].as_str().unwrap_or("").to_owned();
        let game_id = game["id"].as_str().unwrap_or("").to_owned();
        let title = title_key(&raw_title);
        let fallback = platform_suffix_fallback(game);
        let title_fallbacks = title_fallbacks(&raw_title, fallback.as_ref());
        let platforms = index.evidence[owner].platforms(fallback.as_ref());
        let provider = Provider::Metacritic;
        let mut metacritic_status = if !settings.uses(provider) {
            "disabled"
        } else if present(game, provider) {
            "present"
        } else {
            "no valid slug"
        };
        if settings.uses(provider) && !present(game, provider) {
            let mut pages = HashMap::new();
            let mut slugs = index.reviewed[owner]
                .map(|pages| pages.critic_slug.to_owned())
                .into_iter()
                .chain(
                    std::iter::once(&title)
                        .chain(&index.keys[owner])
                        .chain(&index.critic_keys[owner])
                        .map(|key| metacritic_slug(key)),
                )
                .chain(
                    cached_title_aliases(game["id"].as_str().unwrap_or(""))
                        .iter()
                        .map(|title| metacritic_slug(&title_key(title))),
                )
                .filter(|slug| !slug.is_empty() && slug.len() <= 180)
                .peekable();
            if slugs.peek().is_some() {
                fetcher.count_eligible_game(provider);
            }
            for slug in slugs {
                if let std::collections::hash_map::Entry::Vacant(entry) = pages.entry(slug) {
                    metacritic_status = "unavailable";
                    let result = fetcher.lookup(GamePage::Metacritic(entry.key()))?;
                    if let Some(result) = entry.insert(result) {
                        metacritic_status = "checked, no matching score";
                        if let Some(record) = lookup_critic_insight(
                            &index,
                            owner,
                            game["id"].as_str().unwrap_or(""),
                            &platforms,
                            result,
                        ) {
                            game["metadata"]["insights"][provider.field()] = record;
                            added[0] += 1;
                            metacritic_status = "added";
                            break;
                        }
                    }
                }
            }
            for variant in &title_fallbacks {
                if present(game, provider) {
                    break;
                }
                let slug = metacritic_slug(&variant.key);
                if !slug.is_empty() && slug.len() <= 180 {
                    metacritic_status = "unavailable";
                    let result = match pages.entry(slug) {
                        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            let result = fetcher.lookup(GamePage::Metacritic(entry.key()))?;
                            entry.insert(result)
                        }
                    };
                    if let Some(result) = result {
                        metacritic_status = "checked, no matching score";
                        let single_platform = variant.platform.map(|platform| [platform]);
                        let allowed = single_platform
                            .as_ref()
                            .map(|values| values.as_slice())
                            .unwrap_or(&platforms);
                        if let Some(record) = fallback_page_insight(
                            &index,
                            owner,
                            provider,
                            result,
                            &variant.key,
                            allowed,
                            variant.base_game,
                        ) {
                            game["metadata"]["insights"][provider.field()] = record;
                            added[0] += 1;
                            metacritic_status = variant.status;
                        }
                    }
                }
            }
        }
        let provider = Provider::HowLongToBeat;
        let mut hltb_status = if !settings.uses(provider) {
            "disabled"
        } else if present(game, provider) {
            "present"
        } else {
            "no page ID"
        };
        if settings.uses(provider) && !present(game, provider) {
            let known_id = settings
                .how_long_to_beat_id(game["id"].as_str().unwrap_or(""))
                .or_else(|| {
                    let configured = &configured_hltb[owner];
                    (configured.len() == 1)
                        .then(|| configured.first().copied())
                        .flatten()
                })
                .or(index.reviewed[owner].and_then(|pages| pages.playtime_id))
                .or(index.playtime_ids[owner])
                .or_else(|| {
                    (ids[owner].len() == 1)
                        .then(|| ids[owner].first().copied())
                        .flatten()
                });
            let mut candidates = Vec::new();
            if let Some(id) = known_id {
                candidates.push(PlaytimeAttempt::Page(id, &title, None));
            }
            for key in std::iter::once(&title).chain(&index.keys[owner]) {
                if index.title_owners(key).any(|candidate| candidate == owner) {
                    if let Some(id) = fallback_hltb_id(&fallback_ids, key, &platforms) {
                        candidates.push(PlaytimeAttempt::Page(id, key, None));
                    }
                    if let Some(ids) = unclassified_ids.get(key)
                        && ids.len() == 1
                        && let Some(id) = ids.first()
                    {
                        candidates.push(PlaytimeAttempt::VerifyPage(*id));
                    }
                }
            }
            if alternate_ids[owner].len() == 1
                && let Some(id) = alternate_ids[owner].first()
            {
                candidates.push(PlaytimeAttempt::Page(*id, &title, None));
            }
            if fetcher.can_search_playtime() {
                candidates.push(PlaytimeAttempt::Search(&raw_title, None));
                if !title.is_empty() && !raw_title.trim().eq_ignore_ascii_case(&title) {
                    candidates.push(PlaytimeAttempt::Search(&title, Some(&title)));
                }
                candidates.extend(
                    index.keys[owner]
                        .iter()
                        .filter(|key| **key != title)
                        .map(|key| PlaytimeAttempt::Search(key, None)),
                );
                if let Some(base) = title.strip_suffix(PLAYTIME_TITLE_SUFFIX) {
                    candidates.push(PlaytimeAttempt::Search(base, None));
                }
            }
            for variant in &title_fallbacks {
                let single_platform = variant.platform.map(|platform| [platform]);
                let allowed = single_platform
                    .as_ref()
                    .map(|values| values.as_slice())
                    .unwrap_or(&platforms);
                if let Some(id) = fallback_hltb_id(&fallback_ids, &variant.key, allowed) {
                    candidates.push(PlaytimeAttempt::Page(id, &variant.key, Some(variant)));
                }
                if fetcher.can_search_playtime() {
                    candidates.push(PlaytimeAttempt::Search(&variant.key, Some(&variant.key)));
                }
            }
            let edition = edition_base(&raw_title);
            if fetcher.can_search_playtime()
                && let Some((base, key)) = edition.zip(index.edition_keys[owner].as_deref())
            {
                candidates.push(PlaytimeAttempt::Search(base, Some(key)));
            }
            if !candidates.is_empty() {
                fetcher.count_eligible_game(provider);
            } else if !fetcher.can_search_playtime() {
                hltb_status = "no page ID and title search is unconfigured";
            }
            let mut attempted = BTreeSet::new();
            let mut searched = BTreeSet::new();
            // Reuse only raw outcomes. Each distinct evidence tuple still
            // gets its own platform and title checks for this owner.
            let mut pages = HashMap::new();
            for attempt in candidates {
                let prerelease_id = matches!(attempt, PlaytimeAttempt::VerifyPage(_));
                let (id, key, variant, discovered) = match attempt {
                    PlaytimeAttempt::Page(id, key, variant) => (id, key, variant, None),
                    PlaytimeAttempt::VerifyPage(id) => (id, title.as_str(), None, Some(None)),
                    PlaytimeAttempt::Search(query, base_key) => {
                        if !searched.insert(query) {
                            continue;
                        }
                        hltb_status = "search found no verified page ID";
                        let Some(search) = fetcher.search_playtime(query)? else {
                            continue;
                        };
                        let Some(id) = searched_playtime_id(&index, owner, &search.rows, base_key)
                        else {
                            continue;
                        };
                        (id, base_key.unwrap_or(&title), None, Some(base_key))
                    }
                };
                if !attempted.insert((id, key, discovered)) {
                    continue;
                }
                hltb_status = "unavailable";
                if let Some(result) = fetcher.playtime_candidate(&mut pages, id)? {
                    hltb_status = "checked, no matching estimate";
                    let single_platform = variant
                        .and_then(|variant| variant.platform)
                        .map(|platform| [platform]);
                    let allowed = single_platform
                        .as_ref()
                        .map(|values| values.as_slice())
                        .unwrap_or(&platforms);
                    let record = if let Some(base_key) = discovered {
                        result.rows.iter().find_map(|row| {
                            let record = row.record.as_ref()?;
                            (row.identity == Some(id)
                                && (index.accepts_playtime_search(owner, row, base_key)
                                    || base_key.is_none()
                                        && index.accepts_playtime_title_variant(
                                            owner,
                                            row,
                                            &title_key(&row.title),
                                        )))
                            .then_some(record)
                            .filter(|record| {
                                PLAYTIME_FIELDS
                                    .iter()
                                    .any(|field| hours(record, field).is_some())
                            })
                            .map(|record| page_record(result, record))
                        })
                    } else {
                        page_insight(&index, owner, provider, result).or_else(|| {
                            fallback_page_insight(
                                &index, owner, provider, result, key, allowed, false,
                            )
                        })
                    };
                    if let Some(record) = record {
                        game["metadata"]["insights"][provider.field()] = record;
                        added[1] += 1;
                        hltb_status = if prerelease_id {
                            "added (verified prerelease page ID)"
                        } else if discovered.is_some() {
                            "added (title search)"
                        } else {
                            variant.map_or("added", |v| v.status)
                        };
                        break;
                    }
                }
            }
        }
        eprintln!(
            "Insight progress {}/{} ({:.1}%): {} [{}] — Metacritic {}, HowLongToBeat {}",
            position + 1,
            total,
            (position + 1) as f64 * 100.0 / total as f64,
            raw_title,
            game_id,
            metacritic_status,
            hltb_status
        );
        if let Some(batch) = &mut completions {
            let complete =
                present(game, Provider::Metacritic) && present(game, Provider::HowLongToBeat);
            if complete || added != previous_added {
                save_json(&stage_dir.join(format!("{game_id}.json")), game)?;
            }
            if complete {
                batch.acknowledge(&game_id, &queued[owner])?;
            }
        }
    }
    if let Some(batch) = &mut completions {
        batch.checkpoint()?;
    }
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metacritic_lookups_prioritize_recent_unscored_releases() {
        let games = [
            json!({"metadata": {"releaseDate": "2020-01-01"}}),
            json!({"metadata": {"releaseDate": "2026-12-01"}}),
            json!({"metadata": {
                "releaseDate": "2026-11-30",
                "insights": {"metacritic": {"score": 80}}
            }}),
            json!({"releaseDates": {"PPSA00001": "2026-09-24T00:00:00Z"}}),
            json!({}),
            json!({"metadata": {"releaseDate": "2026-09-30"}}),
        ];
        let mut owners = [0, 1, 2, 3, 4, 5];
        let today = chrono::NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();

        prioritize_metacritic_lookups(&mut owners, &games, today);

        assert_eq!(owners, [5, 3, 0, 1, 2, 4]);
    }

    #[test]
    fn localized_title_uses_provider_slug_and_keeps_its_catalogue_id() {
        let root =
            std::env::temp_dir().join(format!("orbit-localized-critic-{}", std::process::id()));
        let cache = root.join("data/.cache/insight-pages");
        fs::create_dir_all(&cache).unwrap();
        let title = "Demon Slayer: Kimetsu no Yaiba - The Hinokami Chronicles";
        let slug = "demon-slayer-kimetsu-no-yaiba-the-hinokami";
        save_json(
            &cache.join(format!("metacritic-{slug}.json")),
            &json!({
                "checked": 1796057100_u64, "rows": [{
                    "title": title, "platforms": ["ps4"], "year": 2021,
                    "record": {"score": 70, "platform": "ps4"}
                }]
            }),
        )
        .unwrap();
        let settings: InsightLookups =
            serde_json::from_value(json!({"providers": ["metacritic"]})).unwrap();
        let mut fetcher = PageFetcher::new(&root, &settings, true).unwrap();
        let mut games = [json!({
            "id": "untitled-46393c48", "title": "鬼滅之刃 火之神血風譚",
            "platforms": ["ps4"], "metadata": {"releaseDate": "2021-10-15"}
        })];
        assert_eq!(
            lookup_missing(
                &mut games,
                &[0],
                std::iter::empty(),
                &settings,
                &mut fetcher,
                &root
            )
            .unwrap(),
            [1, 0]
        );
        assert_eq!(metacritic(&games[0]).and_then(score), Some(70));
        assert_eq!(games[0]["id"], "untitled-46393c48");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn later_port_requires_evidence_from_the_provider_page() {
        let games = [
            json!({"title": "Example Collection", "platforms": ["ps5"],
                "metadata": {"releaseDate": "2024-10-08"}}),
            json!({"title": "Example Collection", "platforms": ["ps4"],
                "metadata": {"releaseDate": "2016-10-18"}}),
        ];
        let index = GameIndex::new(&games, &[0, 1]);
        let ps4 = json!({"title": "Example Collection", "platforms": ["ps4"], "year": 2016,
            "record": {"score": 73, "platform": "ps4"}});
        let ps5 = json!({"title": "Example Collection", "platforms": ["ps5"], "year": 2024});
        let result = |rows| {
            serde_json::from_value(json!({"checked": 1796057100_u64, "rows": rows})).unwrap()
        };
        assert!(
            lookup_critic_insight(&index, 0, "", &["ps5"], &result(vec![ps4.clone()])).is_none()
        );
        let record =
            lookup_critic_insight(&index, 0, "", &["ps5"], &result(vec![ps4, ps5])).unwrap();
        assert_eq!(record["score"], 73);
        assert_eq!(record["platform"], "ps4");
    }

    #[test]
    fn exact_title_wins_over_a_bundle_alias_even_on_another_console() {
        let games = [
            json!({"id": "fixture", "title": "Studio•Brand: Game!", "platforms": ["ps4"],
                "metadata": {"releaseDate": "2026-10-15"}}),
            json!({"id": "fixture-pack", "title": "Studio/Brand: Other Game Collection",
                "platforms": ["ps5"], "aliases": ["Studio/Brand: Game!"],
                "metadata": {"releaseDate": "2026-10-15"}}),
        ];
        let index = GameIndex::new(&games, &[0, 1]);
        let mut row = Row {
            title: "Studio/Brand: Game!".into(),
            platforms: vec!["ps5"],
            year: Some(2026),
            record: Some(json!({"score": 77, "platform": "ps5"})),
            identity: None,
        };
        let key = title_key(&row.title);
        assert!(index.targets(Provider::Metacritic, &row, &key).is_empty());
        assert!(index.accepts_cached_title(0, "fixture", Provider::Metacritic, &row, &key));
        assert!(!index.accepts_cached_title(1, "fixture-pack", Provider::Metacritic, &row, &key));

        row.platforms.push("pc");
        assert!(index.accepts_playtime_search(0, &row, None));
        assert!(!index.accepts_playtime_search(1, &row, None));
    }

    #[test]
    fn a_native_edition_score_can_fill_both_catalogue_names() {
        let mut games = [
            json!({"id": "fixture-base", "title": "Fixture 3: Wilds (PS5)",
                "aliases": ["Fixture 3 Wilds Complete Edition"], "platforms": ["ps5"],
                "metadata": {"releaseDate": "2022-12-14"}}),
            json!({"id": "fixture-edition", "title": "Fixture III Wilds Complete Edition",
                "platforms": ["ps5"], "metadata": {}}),
        ];
        let snapshot = Snapshot {
            provider: Provider::Metacritic,
            url: "https://example.org/snapshot".into(),
            checked_at: "2025-10-07".into(),
            snapshot_at: None,
            license: None,
            rows: vec![
                Row {
                    title: "Fixture 3: Wilds".into(),
                    platforms: vec!["pc"],
                    year: Some(2015),
                    record: Some(json!({"score": 93, "platform": "pc"})),
                    identity: None,
                },
                Row {
                    title: "Fixture 3: Wilds - Complete Edition".into(),
                    platforms: vec!["ps5"],
                    year: None,
                    record: Some(json!({"score": 94, "platform": "ps5"})),
                    identity: None,
                },
            ],
        };
        assert_eq!(apply(&mut games, &[0, 1], [&snapshot].into_iter()), [2, 0]);
        assert!(
            games
                .iter()
                .all(|game| metacritic(game).and_then(score) == Some(94))
        );
    }

    #[test]
    fn edition_can_share_playtime_while_retaining_its_own_metascore() {
        let mut games = [
            json!({"id": "fixture", "title": "Series: Game", "platforms": ["ps5"],
                "metadata": {"releaseDate": "2024-12-19"}}),
            json!({"id": "fixture-evolved-edition", "title": "Series: Game Evolved Edition",
                "aliases": ["Series: Game"], "platforms": ["ps5"],
                "metadata": {"releaseDate": "2025-09-30"}}),
        ];
        let row = |title: &str, year, record, identity| Row {
            title: title.into(),
            platforms: vec!["ps5"],
            year: Some(year),
            record: Some(record),
            identity,
        };
        let snapshot = |provider, rows| Snapshot {
            provider,
            url: "https://example.org/snapshot".into(),
            checked_at: "2025-10-07".into(),
            snapshot_at: None,
            license: None,
            rows,
        };
        let original_score = || row("Series: Game", 2024, json!({"score": 74}), None);
        let base_scores = [snapshot(Provider::Metacritic, vec![original_score()])];
        assert_eq!(apply(&mut games, &[0, 1], base_scores.iter()), [1, 0]);
        assert!(metacritic(&games[1]).is_none());

        let snapshots = [
            snapshot(
                Provider::Metacritic,
                vec![
                    original_score(),
                    row(
                        "Series: Game Evolved Edition",
                        2025,
                        json!({"score": 70}),
                        None,
                    ),
                ],
            ),
            snapshot(
                Provider::HowLongToBeat,
                vec![row(
                    "Series: Game",
                    2024,
                    json!({"mainMinutes": 600}),
                    Some(151_312),
                )],
            ),
        ];
        assert_eq!(apply(&mut games, &[0, 1], snapshots.iter()), [1, 2]);
        assert_eq!(metacritic(&games[1]).and_then(score), Some(70));
        assert_eq!(how_long_to_beat(&games[1]).unwrap()["mainMinutes"], 600);
        assert_eq!(
            crate::qualify::game_metadata::display_title(&games[1]),
            "Series: Game"
        );
        assert!(title_fallbacks("Series: Game", None).is_empty());
    }
    use crate::schema::Game;

    #[test]
    fn reviewed_back_4_blood_page_prefers_the_native_score_then_pc() {
        let games = [
            json!({"id": "back-4-blood", "title": "Back 4 Blood", "platforms": ["ps4"]}),
            json!({"id": "back-4-blood-ultimate-edition", "title": "Back 4 Blood Ultimate Edition",
                "platforms": ["ps5"]}),
        ];
        let index = GameIndex::new(&games, &[0, 1]);
        let row = |platform, score| {
            json!({
                "title": "Back 4 Blood", "platforms": [platform], "year": 2021,
                "record": {"score": score, "platform": platform, "url": "https://www.metacritic.com/game/back-4-blood/"}
            })
        };
        let result = serde_json::from_value(json!({
            "checked": 1_796_000_000_u64, "rows": [row("ps5", 77), row("pc", 75)]
        }))
        .unwrap();
        assert_eq!(
            page_insight(&index, 0, Provider::Metacritic, &result).unwrap()["platform"],
            "pc"
        );
        assert_eq!(
            page_insight(&index, 1, Provider::Metacritic, &result).unwrap()["platform"],
            "ps5"
        );
    }

    #[test]
    fn intergrade_uses_the_shared_campaign_page() {
        let game = json!({"id": "final-fantasy-vii-remake-intergrade"});
        let pages = reviewed_provider_pages(&game).unwrap();
        assert!(pages.matches_record(
            Provider::HowLongToBeat,
            &json!({
                "url": "https://howlongtobeat.com/game/57686"
            })
        ));
        assert!(!pages.matches_record(
            Provider::HowLongToBeat,
            &json!({
                "url": "https://howlongtobeat.com/game/93443"
            })
        ));
    }

    #[test]
    fn minecraft_complete_adventure_rejects_base_game_and_season_playtime() {
        let mut game = json!({
            "id": "minecraft-story-mode-the-complete-adventure",
            "title": "Minecraft: Story Mode - The Complete Adventure",
            "platforms": ["ps4"],
            "metadata": {"insights": {"howLongToBeat": {
                "mainMinutes": 3912, "url": "https://howlongtobeat.com/game/6064"
            }}}
        });
        clear_mismatched_provider_records(&mut game);
        assert!(how_long_to_beat(&game).is_none());
        let reviewed = reviewed_provider_pages(&game).unwrap();
        for (identity, title, expected) in [
            (6064, "Minecraft", false),
            (30914, "Minecraft: Story Mode", false),
            (47324, "Minecraft: Story Mode - Season Two", false),
            (
                123456,
                "Minecraft: Story Mode - The Complete Adventure Edition",
                true,
            ),
        ] {
            let row = Row {
                title: title.into(),
                identity: Some(identity),
                platforms: vec!["ps4"],
                year: Some(2016),
                record: None,
            };
            assert_eq!(
                reviewed.matches_row(Provider::HowLongToBeat, &row),
                expected
            );
        }
    }

    #[test]
    fn reviewed_classic_rejects_remake_even_when_the_page_title_overlaps() {
        let mut game = json!({
            "id": "silent-hill-2-classic", "title": "(Silent Hill 2 (Classic", "platforms": ["ps4"],
            "metadata": {"insights": {
                "metacritic": {"score": 86, "platform": "ps5",
                    "url": "https://www.metacritic.com/game/silent-hill-2/"},
                "howLongToBeat": {"mainMinutes": 956, "url": "https://howlongtobeat.com/game/114905"}
            }}
        });
        crate::categorize::correct_catalogue_title(&mut game);
        clear_mismatched_provider_records(&mut game);
        assert_eq!(game["title"], "Silent Hill 2 (Classic)");
        assert!(metacritic(&game).is_none());
        assert!(how_long_to_beat(&game).is_none());
        let index = GameIndex::new(&[game], &[0]);
        let page: PageResult = serde_json::from_value(json!({
            "checked": 1_796_000_000_u64, "rows": [
                {"title": "Silent Hill 2", "platforms": ["pc"], "year": 2024, "identity": 114905,
                    "record": {"mainMinutes": 956}},
                {"title": "Silent Hill 2", "platforms": ["pc", "ps2"], "year": 2001, "identity": 8523,
                    "record": {"mainMinutes": 490}}
            ]
        })).unwrap();
        assert_eq!(
            page_insight(&index, 0, Provider::HowLongToBeat, &page).unwrap()["mainMinutes"],
            490
        );
        let title = "Resident Evil 7: Biohazard Gold Edition";
        assert_eq!(
            title_fallbacks(title, None)[0].key,
            "resident evil 7 biohazard"
        );
    }

    #[test]
    fn discovers_playtime_id_and_verifies_the_game_page() {
        let root = std::env::temp_dir().join(format!(
            "orbit-playtime-search-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cache = root.join("data/.cache/insight-pages");
        fs::create_dir_all(&cache).unwrap();
        let title = "Example: Adventure Remake";
        let mut url = reqwest::Url::parse("https://example.org/playtime/search").unwrap();
        let settings: InsightLookups = serde_json::from_value(json!({
            "providers": ["howLongToBeat"], "howLongToBeatSearch": {"url": url.as_str()}
        }))
        .unwrap();
        url.query_pairs_mut().append_pair("q", title);
        let search = cache.join(format!(
            "hltb-search-{}.json",
            crate::io::sha256_hex(url.as_str().as_bytes())
        ));
        let result = |title, year, id| {
            json!({
                "title": title, "platforms": ["pc"], "year": year, "identity": id
            })
        };
        let write_search = |rows: Vec<Value>| {
            save_json(
                &search,
                &json!({"checked": 1_796_000_000_u64, "rows": rows}),
            )
            .unwrap();
        };
        let page = cache.join("howlongtobeat-102.json");
        let write_page = |name, year| {
            save_json(
                &page,
                &json!({"checked": 1_796_000_000_u64, "rows": [{
                    "title": name, "platforms": ["pc", "ps4"], "year": year, "identity": 102,
                    "record": {"mainMinutes": 123}
                }]}),
            )
            .unwrap();
        };
        let mut games = [json!({
            "id": "example-remake", "title": title, "aliases": ["Example Adventure Rebuilt"],
            "platforms": ["ps5"], "metadata": {"releaseDate": "2026-01-01"}
        })];
        let mut fetcher = PageFetcher::new(&root, &settings, true).unwrap();
        let mut run_lookup = || {
            lookup_missing(
                &mut games,
                &[0],
                std::iter::empty(),
                &settings,
                &mut fetcher,
                &root,
            )
            .unwrap()
        };
        write_search(vec![result(title, 2026, 102), result(title, 2026, 103)]);
        write_page(title, 2026);
        assert_eq!(run_lookup(), [0, 0]);
        write_search(vec![result(title, 2013, 101), result(title, 2026, 102)]);
        write_page("Example Adventure Original", 2013);
        assert_eq!(run_lookup(), [0, 0]);
        write_page("Example Adventure Rebuilt", 2026);
        assert_eq!(run_lookup(), [0, 1]);
        assert_eq!(how_long_to_beat(&games[0]).unwrap()["mainMinutes"], 123);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn saves_partial_queue_progress_and_verifies_shortened_playtime_titles() {
        let root = std::env::temp_dir().join(format!(
            "orbit-short-title-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cache = root.join("data/.cache/insight-pages");
        fs::create_dir_all(&cache).unwrap();
        let id = "example-adventure-the-game";
        let title = "Example Adventure: The Game";
        let queue = root.join("queue.txt");
        fs::write(&queue, format!("{id}\n")).unwrap();
        let mut search_url = reqwest::Url::parse("https://example.org/playtime/search").unwrap();
        let mut settings: InsightLookups = serde_json::from_value(json!({
            "providers": ["metacritic", "howLongToBeat"],
            "howLongToBeatSearch": {"url": search_url.as_str()}
        }))
        .unwrap();
        settings.set_game_order(vec![id.into()], queue.clone());
        search_url
            .query_pairs_mut()
            .append_pair("q", "example adventure");
        let page = |title, year, platforms, identity, record| {
            json!({"title": title, "year": year, "platforms": platforms,
                "identity": identity, "record": record})
        };
        let write_cache = |filename: &str, rows: Vec<Value>| {
            save_json(
                &cache.join(filename),
                &json!({"checked": 1_796_000_000_u64, "rows": rows}),
            )
            .unwrap();
        };
        write_cache(
            &format!("metacritic-{id}.json"),
            vec![page(
                title,
                2026,
                ["ps5"],
                None,
                json!({"score": 65, "platform": "ps5"}),
            )],
        );
        write_cache(
            &format!(
                "hltb-search-{}.json",
                crate::io::sha256_hex(search_url.as_str().as_bytes())
            ),
            vec![
                page("Example Adventure", 1983, ["pc"], Some(101), Value::Null),
                page("Example Adventure", 2026, ["pc"], Some(102), Value::Null),
            ],
        );
        let new_game = json!({
            "id": id, "title": title, "platforms": ["ps5"],
            "metadata": {"releaseDate": "2026-09-08"}
        });
        let candidates: Vec<Row> = serde_json::from_value(json!([
            page("Example Adventure", 2026, ["pc"], Some(102), Value::Null),
            page(title, 2026, ["ps5"], Some(103), Value::Null),
        ]))
        .unwrap();
        let index = GameIndex::new(std::slice::from_ref(&new_game), &[0]);
        assert_eq!(
            searched_playtime_id(&index, 0, &candidates, None),
            Some(103)
        );

        let mut games = [new_game.clone()];
        let mut fetcher = PageFetcher::new(&root, &settings, true).unwrap();
        let mut run_lookup = || {
            lookup_missing(
                &mut games,
                &[0],
                std::iter::empty(),
                &settings,
                &mut fetcher,
                &root,
            )
            .unwrap()
        };
        for (year, platform, expected) in [
            (1983, "pc", [1, 0]),
            (2026, "ps4", [0, 0]),
            (2026, "pc", [0, 1]),
        ] {
            write_cache(
                "howlongtobeat-102.json",
                vec![page(
                    "Example Adventure",
                    year,
                    [platform],
                    Some(102),
                    json!({"mainMinutes": 123}),
                )],
            );
            assert_eq!(run_lookup(), expected);
            let staged = read_json(&root.join(format!("{id}.json"))).unwrap();
            assert_eq!(metacritic(&staged).and_then(score), Some(65));
            assert_eq!(how_long_to_beat(&staged).is_some(), expected[1] == 1);
            assert_eq!(
                fs::read_to_string(&queue).unwrap().is_empty(),
                expected[1] == 1
            );
        }
        let mut rebuilt = [new_game];
        assert_eq!(
            apply_cached_pages(&mut rebuilt, &[0], &cache).unwrap().0,
            [1, 1]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn black_flag_resynced_uses_verified_hltb_id_without_a_snapshot() {
        let root = std::env::temp_dir().join(format!(
            "orbit-resynced-lookup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cache = root.join("data/.cache/insight-pages");
        fs::create_dir_all(&cache).unwrap();
        let title = "Assassin's Creed Black Flag Resynced";
        let id = "assassins-creed-black-flag-resynced";
        save_json(
            &cache.join("howlongtobeat-185013.json"),
            &json!({"checked": 1_796_000_000_u64, "rows": [{
                "title": title, "platforms": ["ps5"], "year": 2026, "identity": 185013,
                "record": {"mainMinutes": 1461}
            }]}),
        )
        .unwrap();
        let settings: InsightLookups =
            serde_json::from_value(json!({"providers": ["howLongToBeat"]})).unwrap();
        let mut fetcher = PageFetcher::new(&root, &settings, true).unwrap();
        let mut games = [json!({"id": id, "title": title, "platforms": ["ps5"]})];
        assert_eq!(
            lookup_missing(
                &mut games,
                &[0],
                std::iter::empty(),
                &settings,
                &mut fetcher,
                &root
            )
            .unwrap(),
            [0, 1]
        );
        assert_eq!(how_long_to_beat(&games[0]).unwrap()["mainMinutes"], 1461);
        let overridden: InsightLookups = serde_json::from_value(json!({
            "providers": ["howLongToBeat"], "howLongToBeatIds": {id: 42}
        }))
        .unwrap();
        assert_eq!(overridden.how_long_to_beat_id(id), Some(42));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn looks_up_prerelease_page_id_when_queue_has_older_catalogue_ids() {
        let root = std::env::temp_dir().join(format!(
            "orbit-prerelease-lookup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cache = root.join("data/.cache/insight-pages");
        fs::create_dir_all(&cache).unwrap();
        let queue = root.join("enrichment-ids.txt");
        fs::write(&queue, "untitled-123\nformer-ps4-alias\nuntouched\n").unwrap();
        let title = "Is This Seat Taken?";
        let snapshots = [Snapshot {
            provider: Provider::HowLongToBeat,
            url: String::new(),
            checked_at: String::new(),
            snapshot_at: None,
            license: None,
            rows: vec![Row {
                title: title.to_owned(),
                platforms: vec![],
                year: None,
                record: None,
                identity: Some(162_840),
            }],
        }];
        let mut settings: InsightLookups =
            serde_json::from_value(json!({"providers": ["howLongToBeat"]})).unwrap();
        settings.set_game_order(
            vec![
                "untitled-123".into(),
                "former-ps4-alias".into(),
                "untouched".into(),
            ],
            queue.clone(),
        );
        let mut fetcher = PageFetcher::new(&root, &settings, true).unwrap();
        let mut games = [
            json!({
                "id": "is-this-seat-taken", "legacyIds": ["untitled-123"], "title": title,
                "platforms": ["ps5"], "metadata": {"releaseDate": "2026-08-06",
                "insights": {"metacritic": {"score": 79, "platform": "pc"}}}
            }),
            json!({"id": "former-ps4-alias", "title": title, "platforms": ["ps4"]}),
        ];
        let canonical = [0, 0];
        let mut run_lookup = |page_title, platform, expected| {
            save_json(
                &cache.join("howlongtobeat-162840.json"),
                &json!({
                    "checked": 1_796_000_000_u64,
                    "rows": [{"title": page_title, "platforms": [platform], "year": 2025,
                    "identity": 162_840, "record": {"mainMinutes": 315}}]
                }),
            )
            .unwrap();
            assert_eq!(
                lookup_missing(
                    &mut games,
                    &canonical,
                    snapshots.iter(),
                    &settings,
                    &mut fetcher,
                    &root,
                )
                .unwrap(),
                [0, expected]
            );
        };
        run_lookup("Unrelated Game", "ps5", 0);
        assert!(fs::read_to_string(&queue).unwrap().contains("untitled-123"));
        run_lookup(title, "ps4", 1);
        assert_eq!(fs::read_to_string(&queue).unwrap(), "untouched\n");
        let staged = read_json(&root.join("is-this-seat-taken.json")).unwrap();
        assert_eq!(how_long_to_beat(&staged).unwrap()["mainMinutes"], 315);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn archive_restore_uses_verified_legacy_fields_when_current_id_is_incomplete() {
        let package = GamesPackage {
            games: vec![
                Game {
                    orbit_id: "placeholder-with-different-title".into(),
                    title: "Wrong Game".into(),
                    metacritic_score: Some(99),
                    ..Default::default()
                },
                Game {
                    orbit_id: "prior-platform-alias".into(),
                    title: "Game Story".into(),
                    metacritic_score: Some(80),
                    metacritic_platform: Some("ps4".into()),
                    ..Default::default()
                },
                Game {
                    orbit_id: "game-story".into(),
                    title: "Game Story".into(),
                    main_story_hours: Some(4.0),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let mut games = [
            json!({
                "id": "game-story", "title": "Game Story - Definitive Edition", "platforms": ["ps5"],
                "legacyIds": ["placeholder-with-different-title", "prior-platform-alias"]
            }),
            json!({"id": "prior-platform-alias", "title": "Game Story", "platforms": ["ps4"]}),
        ];
        assert_eq!(restore_packaged(&mut games, &[0, 0], &package), [1, 1]);
        assert_eq!(metacritic(&games[0]).unwrap()["score"], 80);
        assert_eq!(how_long_to_beat(&games[0]).unwrap()["mainMinutes"], 240);
    }

    #[test]
    fn archive_restore_fills_a_missing_link_for_the_same_score_and_title() {
        let previous = Game {
            orbit_id: "untitled-fixture".into(),
            title: "Game Story".into(),
            metacritic_score: Some(80),
            metacritic_platform: Some("ps4".into()),
            metacritic_url: Some("https://www.metacritic.com/game/game-story/".into()),
            metacritic_checked_at: "2025-10-01".into(),
            ..Default::default()
        };
        let game = json!({
            "id": "game-story", "title": "Game Story", "platforms": ["ps4"],
            "legacyIds": ["untitled-fixture"],
            "metadata": {"insights": {"metacritic": {
                "score": 80, "platform": "ps4", "checkedAt": "2026-01-01"
            }}}
        });
        let mut games = [game.clone()];
        let mut package = GamesPackage {
            games: vec![previous],
            ..Default::default()
        };
        assert_eq!(restore_packaged(&mut games, &[0], &package), [1, 0]);
        let record = metacritic(&games[0]).unwrap();
        assert_eq!(record["url"], "https://www.metacritic.com/game/game-story/");
        assert_eq!(record["checkedAt"], "2026-01-01");

        package.games[0].metacritic_url =
            Some("https://www.metacritic.com/game/other-game/".into());
        assert_eq!(restore_packaged(&mut [game], &[0], &package), [0, 0]);
    }

    #[test]
    fn archive_restore_disambiguates_legacy_rows_by_playstation_title_id() {
        let package = GamesPackage {
            games: vec![
                Game {
                    orbit_id: "game-story".into(),
                    title: "Game Story".into(),
                    metacritic_score: Some(55),
                    ..Default::default()
                },
                Game {
                    orbit_id: "untitled-fixture".into(),
                    title: "Game Story".into(),
                    metacritic_score: Some(81),
                    playstation_title_ids: vec!["CUSA12345".into()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let mut games = [
            json!({
                "id": "game-story-12345", "title": "Game Story", "platforms": ["ps4"],
                "legacyIds": ["untitled-fixture"], "titleIds": {"ps4": ["CUSA12345"]}
            }),
            json!({"id": "game-story", "title": "Game Story", "platforms": ["ps4"]}),
        ];
        assert_eq!(restore_packaged(&mut games, &[0, 0], &package), [1, 0]);
        assert_eq!(metacritic(&games[0]).unwrap()["score"], 81);
    }

    #[test]
    fn restage_carries_packaged_insights_without_overwriting_new_values() {
        let package = GamesPackage {
            games: vec![Game {
                orbit_id: "saved-game".into(),
                metacritic_score: Some(82),
                metacritic_platform: Some("pc".into()),
                metacritic_checked_at: "2026-11-30".into(),
                main_story_hours: Some(10.0),
                how_long_to_beat_url: Some("https://howlongtobeat.com/game/42".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut games = vec![json!({"id": "saved-game", "metadata": {}})];
        assert_eq!(restore_packaged(&mut games, &[0], &package), [1, 1]);
        assert_eq!(games[0]["metadata"]["insights"]["metacritic"]["score"], 82);
        assert_eq!(
            games[0]["metadata"]["insights"]["howLongToBeat"]["mainMinutes"],
            600
        );
        games[0]["metadata"]["insights"]["metacritic"]["score"] = json!(91);
        assert_eq!(restore_packaged(&mut games, &[0], &package), [0, 0]);
        assert_eq!(games[0]["metadata"]["insights"]["metacritic"]["score"], 91);
        games[0]["metadata"]["insights"]["metacritic"]["snapshotAt"] = json!("2025-10-07");
        assert_eq!(restore_packaged(&mut games, &[0], &package), [1, 0]);
        assert_eq!(metacritic(&games[0]).unwrap()["score"], 82);
    }

    #[test]
    fn cached_pages_fill_games_missing_from_the_order_file() {
        let dir = std::env::temp_dir().join(format!(
            "orbit-cached-insights-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join("metacritic-grand-theft-auto-vi.json"),
            serde_json::to_vec(&json!({
                "checked": 1_796_000_000_u64,
                "rows": [{
                    "title": "Grand Theft Auto VI", "platforms": ["ps5"],
                    "year": 2026,
                    "record": {"score": 99, "platform": "ps5"},
                    "identity": null
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("howlongtobeat-21924.json"),
            serde_json::to_vec(&json!({
                "checked": 1_796_000_000_u64,
                "rows": [{
                    "title": "Until Dawn", "platforms": ["ps4", "ps5"],
                    "year": 2015,
                    "record": {"mainMinutes": 480},
                    "identity": 21924
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        save_json(
            &dir.join("metacritic-ride.json"),
            &json!({"checked": 1_796_000_000_u64, "rows": [{
                "title": "RIDE", "platforms": ["ps4"], "year": 2015,
                "record": {"score": 66, "platform": "ps4"}
            }]}),
        )
        .unwrap();
        save_json(
            &dir.join("howlongtobeat-54421.json"),
            &json!({"checked": 1_796_000_000_u64, "rows": [{
                "title": "Example Console Port", "platforms": ["pc", "ps4"], "year": 2019,
                "record": {"mainMinutes": 256, "url": "https://howlongtobeat.com/game/54421"},
                "identity": 54421
            }]}),
        )
        .unwrap();
        let mut games = vec![
            json!({
                "id": "grand-theft-auto-vi", "title": "Grand Theft Auto VI",
                "platforms": ["ps5"], "titleIds": {"ps5": ["PPSA38500"]},
                "releaseDates": {"PPSA38500": "2026-11-25"}, "metadata": {}
            }),
            json!({
                "id": "grand-theft-auto-vi-gta-6",
                "title": "Grand Theft Auto VI (GTA 6)",
                "platforms": ["ps5"], "titleIds": {},
                "releaseDates": {}, "metadata": {}
            }),
            json!({
                "id": "until-dawn-ps5", "title": "Until Dawn (PS5)",
                "platforms": ["ps5"], "titleIds": {"ps5": ["PPSA15421"]},
                "releaseDates": {"PPSA15421": "2024-10-04"}, "metadata": {}
            }),
            json!({"id": "ride", "title": "Ride", "platforms": ["ps4"]}),
            json!({
                "id": "example-console-port", "title": "Example Console Port",
                "platforms": ["ps5"], "metadata": {"releaseDate": "2024-01-01"}
            }),
        ];
        let canonical = [0, 1, 2, 3, 4];
        let (added, [metacritic_cache, hltb_cache]) =
            apply_cached_pages(&mut games, &canonical, &dir).unwrap();
        assert_eq!(added, [2, 2]);
        assert_eq!(metacritic_cache.pages_matched, 2);
        assert_eq!(hltb_cache.pages_matched, 2);
        assert_eq!(games[0]["metadata"]["insights"]["metacritic"]["score"], 99);
        assert!(games[1]["metadata"]["insights"]["metacritic"].is_null());
        assert_eq!(
            games[2]["metadata"]["insights"]["howLongToBeat"]["mainMinutes"],
            480
        );
        assert_eq!(metacritic(&games[3]).unwrap()["score"], 66);
        assert_eq!(how_long_to_beat(&games[4]).unwrap()["mainMinutes"], 256);

        let critic = &mut games[3]["metadata"]["insights"]["metacritic"];
        critic["snapshotAt"] = json!("2025-10-01");
        critic["checkedAt"] = json!("2026-12-01");
        for (name, checked, score) in [
            ("metacritic-ride-newest.json", 1_796_000_300_u64, 72),
            ("metacritic-ride-older.json", 1_796_000_100_u64, 70),
        ] {
            save_json(
                &dir.join(name),
                &json!({"checked": checked, "rows": [{
                    "title": "RIDE", "platforms": ["ps4"], "year": 2015,
                    "record": {"score": score, "platform": "ps4"}
                }]}),
            )
            .unwrap();
        }
        games[4]["metadata"]["insights"]["howLongToBeat"]["extrasMinutes"] = json!(315);
        for (id, checked, minutes) in [(54421, 1_796_000_200_u64, 250), (54422, 1_796_000_300, 75)]
        {
            save_json(
                &dir.join(format!("howlongtobeat-{id}.json")),
                &json!({"checked": checked, "rows": [{
                    "title": "Example Console Port", "platforms": ["pc", "ps4"], "year": 2019,
                    "record": {"mainMinutes": minutes, "url": format!("https://howlongtobeat.com/game/{id}")},
                    "identity": id
                }]}),
            )
            .unwrap();
        }
        save_json(
            &dir.join("howlongtobeat-retry.json"),
            &json!(1_796_000_500_u64),
        )
        .unwrap();
        let (added, [metacritic_cache, hltb_cache]) =
            apply_cached_pages(&mut games, &canonical, &dir).unwrap();
        assert_eq!(added, [0, 0]);
        assert_eq!(metacritic_cache.records_refreshed, 1);
        assert_eq!(hltb_cache.records_refreshed, 1);
        assert_eq!(metacritic(&games[3]).unwrap()["score"], 72);
        let playtime = how_long_to_beat(&games[4]).unwrap();
        assert_eq!(playtime["mainMinutes"], 250);
        assert_eq!(playtime["extrasMinutes"], 315);
        let (_, coverage) = apply_cached_pages(&mut games, &canonical, &dir).unwrap();
        assert!(
            coverage
                .iter()
                .all(|provider| provider.records_refreshed == 0)
        );

        fs::write(dir.join("metacritic-damaged.json"), b"{").unwrap();
        assert!(
            apply_cached_pages(&mut games, &canonical, &dir)
                .err()
                .unwrap()
                .to_string()
                .contains("metacritic-damaged.json")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cached_score_updates_a_published_game_after_staging_applies_it() {
        let cache = std::env::temp_dir().join(format!(
            "orbit-published-cached-score-{}",
            std::process::id()
        ));
        fs::create_dir_all(&cache).unwrap();
        let record = json!({
            "score": 51, "platform": "pc",
            "url": "https://www.metacritic.com/game/example-adventure/critic-reviews/?platform=pc"
        });
        save_json(
            &cache.join("metacritic-example-adventure.json"),
            &json!({"checked": 1_796_078_372_u64, "rows": [
                {"title": "Example Adventure", "platforms": ["pc"], "year": 2026, "record": record},
                {"title": "Example Adventure", "platforms": ["ps5"], "year": 2026}
            ]}),
        )
        .unwrap();
        let mut staged = [json!({
            "id": "example-adventure", "title": "Example Adventure", "platforms": ["ps5"],
            "metadata": {"releaseDate": "2026-09-21"}
        })];
        assert_eq!(
            apply_cached_pages(&mut staged, &[0], &cache).unwrap().0,
            [1, 0]
        );
        let mut published = Game {
            orbit_id: "example-adventure".into(),
            main_story_hours: Some(5.0),
            ..Game::default()
        };
        let (added, _) = apply_cached_pages_for_package(
            &mut staged,
            &[0],
            &cache,
            &mut HashMap::from([(0, &mut published)]),
        )
        .unwrap();
        assert_eq!(added, [1, 0]);
        assert_eq!(published.metacritic_score, Some(51));
        assert_eq!(published.metacritic_platform.as_deref(), Some("pc"));
        assert_eq!(published.metacritic_url.as_deref(), record["url"].as_str());
        assert_eq!(published.metacritic_checked_at, "2026-11-30");
        assert_eq!(published.main_story_hours, Some(5.0));

        let (added, [critic_cache, _]) = apply_cached_pages_for_package(
            &mut staged,
            &[0],
            &cache,
            &mut HashMap::from([(0, &mut published)]),
        )
        .unwrap();
        assert_eq!(added, [0, 0]);
        assert_eq!(critic_cache.records_refreshed, 0);

        set_metacritic(&mut published, &json!({"score": 75, "platform": "ps5"}));
        apply_cached_pages_for_package(
            &mut staged,
            &[0],
            &cache,
            &mut HashMap::from([(0, &mut published)]),
        )
        .unwrap();
        assert_eq!(published.metacritic_score, Some(75));
        assert_eq!(published.metacritic_platform.as_deref(), Some("ps5"));

        let native = json!({
            "score": 75, "platform": "ps5", "checkedAt": "2026-11-30",
            "url": "https://www.metacritic.com/game/example-adventure/critic-reviews/?platform=playstation-5"
        });
        staged[0]["metadata"]["insights"]["metacritic"] = native.clone();
        let mut published = Game::default();
        let mut mapping = HashMap::from([(0, &mut published)]);
        assert_eq!(
            apply_cached_pages_for_package(&mut staged, &[0], &cache, &mut mapping)
                .unwrap()
                .0,
            [0, 0]
        );
        fs::remove_dir_all(cache).unwrap();
        apply_staged_insights(&staged, &[0], mapping);
        assert_eq!(published.metacritic_score, Some(75));
        assert_eq!(published.metacritic_platform.as_deref(), Some("ps5"));
        assert_eq!(published.metacritic_url.as_deref(), native["url"].as_str());
        assert_eq!(published.metacritic_checked_at, "2026-11-30");
    }

    #[test]
    fn cached_and_staged_playtime_update_an_already_published_game() {
        let cache = std::env::temp_dir().join(format!(
            "orbit-published-cached-playtime-{}",
            std::process::id()
        ));
        fs::create_dir_all(&cache).unwrap();
        let url = "https://howlongtobeat.com/game/42";
        save_json(
            &cache.join("howlongtobeat-42.json"),
            &json!({"checked": 1_796_078_372_u64, "rows": [{
                "title": "Example Adventure", "platforms": ["ps5"], "year": 2026,
                "identity": 42, "record": {"mainMinutes": 120, "url": url}
            }]}),
        )
        .unwrap();
        let mut staged = [json!({
            "id": "example-adventure", "title": "Example Adventure", "platforms": ["ps5"],
            "metadata": {"releaseDate": "2026-09-21"}
        })];
        assert_eq!(
            apply_cached_pages(&mut staged, &[0], &cache).unwrap().0,
            [0, 1]
        );
        let mut published = Game {
            main_story_hours: Some(1.0),
            completionist_hours: Some(5.0),
            completion_hours_checked_at: "2026-11-01".into(),
            how_long_to_beat_url: Some(url.into()),
            ..Game::default()
        };
        let (_, [_, coverage]) = apply_cached_pages_for_package(
            &mut staged,
            &[0],
            &cache,
            &mut HashMap::from([(0, &mut published)]),
        )
        .unwrap();
        assert_eq!(coverage.records_refreshed, 1);
        assert_eq!(published.main_story_hours, Some(2.0));
        assert_eq!(published.completionist_hours, Some(5.0));
        assert_eq!(published.how_long_to_beat_url.as_deref(), Some(url));
        fs::remove_dir_all(cache).unwrap();

        let mut published = Game::default();
        apply_staged_insights(&staged, &[0], HashMap::from([(0, &mut published)]));
        assert_eq!(published.main_story_hours, Some(2.0));
        assert_eq!(published.completion_hours_checked_at, "2026-11-30");
    }

    #[test]
    fn shared_playtime_and_platform_specific_scores_survive_the_split() {
        let mut games = ["ps4", "ps5"].map(|platform| {
            json!({"title": "Example Adventure", "platforms": [platform], "metadata": {}})
        });
        let snapshot = |provider, rows| Snapshot {
            provider,
            url: "https://example.test".into(),
            checked_at: "2025-01-01".into(),
            snapshot_at: None,
            license: None,
            rows,
        };
        let snapshots = [
            snapshot(
                Provider::HowLongToBeat,
                vec![Row {
                    title: "Example Adventure".into(),
                    platforms: vec!["ps4", "ps5"],
                    year: None,
                    record: Some(json!({"mainMinutes": 120})),
                    identity: Some(42),
                }],
            ),
            snapshot(
                Provider::Metacritic,
                [("ps4", 82), ("ps5", 90)]
                    .into_iter()
                    .map(|(platform, score)| Row {
                        title: "Example Adventure".into(),
                        platforms: vec![platform],
                        year: None,
                        record: Some(json!({"platform": platform, "score": score})),
                        identity: None,
                    })
                    .collect(),
            ),
        ];
        assert_eq!(apply(&mut games, &[0, 1], snapshots.iter()), [2, 2]);
        assert_eq!(metacritic(&games[0]).unwrap()["score"], 82);
        assert_eq!(metacritic(&games[1]).unwrap()["score"], 90);
        for game in &games {
            assert_eq!(how_long_to_beat(game).unwrap()["mainMinutes"], 120);
        }
    }

    #[test]
    fn metacritic_prefers_playstation_score_and_falls_back_to_pc() {
        let games = vec![json!({
            "id": "example-adventure",
            "title": "Example Adventure",
            "platforms": ["ps4", "ps5"],
            "titleIds": {"ps4": [], "ps5": []},
            "releaseDates": {},
            "metadata": {"releaseDate": "2024-01-01"}
        })];
        let index = GameIndex::new(&games, &[0]);
        let pc = json!({
            "title": "Example Adventure", "platforms": ["pc"], "year": 2019,
            "record": {"score": 90, "platform": "pc"}, "identity": null
        });
        let generic = json!({
            "title": "Example Adventure", "platforms": ["playstation"], "year": 2024,
            "record": {"score": 95, "platform": "playstation"}, "identity": null
        });
        let playstation = json!({
            "title": "Example Adventure", "platforms": ["ps4"], "year": 2024,
            "record": {"score": 80, "platform": "ps4"}, "identity": null
        });
        let generic_only: PageResult = serde_json::from_value(json!({
            "checked": 1_796_000_000_u64, "rows": [generic.clone()]
        }))
        .unwrap();
        assert_eq!(
            page_insight(&index, 0, Provider::Metacritic, &generic_only).unwrap()["platform"],
            "playstation"
        );
        let pc_only: PageResult = serde_json::from_value(json!({
            "checked": 1_796_000_000_u64, "rows": [pc.clone()]
        }))
        .unwrap();
        assert_eq!(
            page_insight(&index, 0, Provider::Metacritic, &pc_only).unwrap()["platform"],
            "pc"
        );

        let fallbacks: PageResult = serde_json::from_value(json!({
            "checked": 1_796_000_000_u64, "rows": [generic.clone(), pc.clone()]
        }))
        .unwrap();
        assert_eq!(
            page_insight(&index, 0, Provider::Metacritic, &fallbacks).unwrap()["platform"],
            "pc"
        );

        let both: PageResult = serde_json::from_value(json!({
            "checked": 1_796_000_000_u64, "rows": [pc, generic, playstation]
        }))
        .unwrap();
        let selected = page_insight(&index, 0, Provider::Metacritic, &both).unwrap();
        assert_eq!(selected["platform"], "ps4");
        assert_eq!(selected["score"], 80);

        let old_generic: PageResult = serde_json::from_value(json!({
            "checked": 1_796_000_000_u64,
            "rows": [{
                "title": "Example Adventure", "platforms": ["playstation"],
                "year": 1995, "record": {"score": 98, "platform": "playstation"},
                "identity": null
            }]
        }))
        .unwrap();
        assert!(page_insight(&index, 0, Provider::Metacritic, &old_generic).is_none());
    }

    #[test]
    fn cached_metacritic_keeps_any_scored_platform_and_prefers_native_scores() {
        let game = json!({
            "id": "example-adventure", "title": "Example Adventure",
            "platforms": ["ps4", "ps5"], "metadata": {"releaseDate": "2024-01-01"}
        });
        let root = std::env::temp_dir().join(format!(
            "orbit-critic-platform-fallback-{}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("metacritic-example-adventure.json");
        let row = |platform: &str, value: Option<u32>| {
            json!({
                "title": "Example Adventure", "platforms": [platform], "year": 2024,
                "record": value.map(|score| json!({
                    "score": score, "platform": platform,
                    "url": format!("https://www.metacritic.com/game/example-adventure/critic-reviews/?platform={platform}")
                }))
            })
        };
        let mut games = [game];
        let other = row("nintendo-switch", Some(81));
        for (rows, expected) in [
            (
                vec![
                    row("ps4", None),
                    row("ps5", None),
                    row("nintendo-switch", None),
                ],
                None,
            ),
            (
                vec![row("ps4", None), row("ps5", None), other.clone()],
                Some(("nintendo-switch", 81)),
            ),
            (
                vec![
                    row("ps4", None),
                    row("ps5", None),
                    other.clone(),
                    row("pc", Some(70)),
                ],
                Some(("pc", 70)),
            ),
            (
                vec![
                    row("ps4", Some(65)),
                    row("ps5", Some(60)),
                    other,
                    row("pc", Some(70)),
                ],
                Some(("ps5", 60)),
            ),
        ] {
            save_json(&path, &json!({"checked": 1_796_000_000_u64, "rows": rows})).unwrap();
            apply_cached_pages(&mut games, &[0], &root).unwrap();
            assert_eq!(
                metacritic(&games[0])
                    .and_then(|record| { Some((record["platform"].as_str()?, score(record)?)) }),
                expected
            );
            if let Some((platform, value)) = expected {
                let packaged =
                    crate::qualify::game_metadata::game_message(&games[0], vec![], &json!({}));
                assert_eq!(packaged.metacritic_platform.as_deref(), Some(platform));
                assert_eq!(packaged.metacritic_score, Some(value));
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn snapshot_score_fallback_prefers_pc_over_newer_generic_playstation() {
        let mut games = vec![json!({
            "id": "example-adventure", "title": "Example Adventure",
            "platforms": ["ps4"], "titleIds": {"ps4": []},
            "releaseDates": {}, "metadata": {"releaseDate": "2024-01-01"}
        })];
        let pc = Snapshot {
            provider: Provider::Metacritic,
            url: "https://example.org/pc".into(),
            checked_at: "2023-01-01".into(),
            snapshot_at: Some("2023-01-01".into()),
            license: None,
            rows: vec![Row {
                title: "Example Adventure".into(),
                platforms: vec!["pc"],
                year: Some(2019),
                record: Some(json!({"score": 70, "platform": "pc"})),
                identity: None,
            }],
        };
        let generic = Snapshot {
            provider: Provider::Metacritic,
            url: "https://example.org/playstation".into(),
            checked_at: "2025-01-01".into(),
            snapshot_at: Some("2025-01-01".into()),
            license: None,
            rows: vec![Row {
                title: "Example Adventure".into(),
                platforms: vec!["playstation"],
                year: Some(2024),
                record: Some(json!({"score": 90, "platform": "playstation"})),
                identity: None,
            }],
        };
        assert_eq!(apply(&mut games, &[0], [&pc, &generic].into_iter()), [1, 0]);
        assert_eq!(
            games[0]["metadata"]["insights"]["metacritic"]["platform"],
            "pc"
        );
    }

    #[test]
    fn ambiguous_fallback_scores_do_not_hide_a_ps5_score() {
        let mut games = vec![
            json!({
                "id": "shared-game-ps4", "title": "Shared Game",
                "platforms": ["ps4"], "titleIds": {"ps4": []},
                "releaseDates": {}, "metadata": {}
            }),
            json!({
                "id": "shared-game-ps5", "title": "Shared Game",
                "platforms": ["ps5"], "titleIds": {"ps5": []},
                "releaseDates": {}, "metadata": {}
            }),
        ];
        let snapshot = Snapshot {
            provider: Provider::Metacritic,
            url: "https://example.org/scores".into(),
            checked_at: "2025-01-01".into(),
            snapshot_at: Some("2025-01-01".into()),
            license: None,
            rows: vec![
                Row {
                    title: "Shared Game".into(),
                    platforms: vec!["playstation"],
                    year: None,
                    record: Some(json!({"score": 75, "platform": "playstation"})),
                    identity: None,
                },
                Row {
                    title: "Shared Game".into(),
                    platforms: vec!["pc"],
                    year: None,
                    record: Some(json!({"score": 79, "platform": "pc"})),
                    identity: None,
                },
                Row {
                    title: "Shared Game".into(),
                    platforms: vec!["ps5"],
                    year: None,
                    record: Some(json!({"score": 85, "platform": "ps5"})),
                    identity: None,
                },
            ],
        };
        assert_eq!(
            apply(&mut games, &[0, 1], std::iter::once(&snapshot)),
            [1, 0]
        );
        assert!(metacritic(&games[0]).is_none());
        assert_eq!(games[1]["metadata"]["insights"]["metacritic"]["score"], 85);
    }

    #[test]
    fn roman_numeral_title_finds_score_and_hltb_page_id_for_duplicate_game() {
        let games = vec![
            json!({
                "id": "the-last-of-us-part-2", "title": "The Last of Us Part 2",
                "platforms": ["ps4"], "titleIds": {"ps4": []},
                "releaseDates": {}, "metadata": {}
            }),
            json!({
                "id": "the-last-of-us-part-iitm", "title": "The Last of Us Part II™",
                "platforms": ["ps4"], "titleIds": {"ps4": ["CUSA10249"]},
                "releaseDates": {"CUSA10249": "2020-06-19"}, "metadata": {}
            }),
        ];
        let index = GameIndex::new(&games, &[0, 1]);
        let key = title_key("The Last of Us Part II");
        assert!(numeral_variants(&title_key("The Last of Us Part 2")).contains(&key));
        assert!(index.keys[0].contains(&key));

        let score_row = Row {
            title: "The Last of Us Part II".into(),
            platforms: vec!["ps4"],
            year: Some(2020),
            record: Some(json!({"score": 93, "platform": "ps4"})),
            identity: None,
        };
        let targets = index.targets(Provider::Metacritic, &score_row, &key);
        assert_eq!(targets, vec![0, 1]);
        assert!(index.accepts(&targets, &key, 0));

        let page: PageResult = serde_json::from_value(json!({
            "checked": 1_796_000_000_u64,
            "rows": [{
                "title": "The Last of Us Part II", "platforms": ["ps4"],
                "year": 2020, "record": {"score": 93, "platform": "ps4"},
                "identity": null
            }]
        }))
        .unwrap();
        assert_eq!(
            page_insight(&index, 0, Provider::Metacritic, &page).unwrap()["score"],
            93
        );

        let hltb_row = Row {
            identity: Some(41753),
            record: Some(json!({"mainMinutes": 1449})),
            ..score_row
        };
        let hltb_targets = index.targets(Provider::HowLongToBeat, &hltb_row, &key);
        assert!(index.accepts(&hltb_targets, &key, 0));
    }

    #[test]
    fn platform_suffix_fallback_accepts_matching_hltb_page_from_older_release() {
        let games = vec![json!({
            "id": "until-dawn-ps5", "title": "Until Dawn (PS5)",
            "aliases": ["Until Dawn"], "platforms": ["ps5"],
            "titleIds": {"ps5": ["PPSA15421"]},
            "releaseDates": {"PPSA15421": "2024-10-04"}, "metadata": {}
        })];
        let index = GameIndex::new(&games, &[0]);
        let (key, platform) = platform_suffix_fallback(&games[0]).unwrap();
        assert_eq!((key.as_str(), platform), ("until dawn", "ps5"));
        let page: PageResult = serde_json::from_value(json!({
            "checked": 1_796_000_000_u64,
            "rows": [{
                "title": "Until Dawn", "platforms": ["ps4", "ps5"],
                "year": 2015, "record": {"mainMinutes": 480}, "identity": 21924
            }]
        }))
        .unwrap();
        assert!(page_insight(&index, 0, Provider::HowLongToBeat, &page).is_none());
        assert_eq!(
            fallback_page_insight(
                &index,
                0,
                Provider::HowLongToBeat,
                &page,
                &key,
                &[platform],
                false
            )
            .unwrap()["mainMinutes"],
            480
        );
    }

    #[test]
    fn punctuation_and_roman_hltb_search_use_first_matching_page() {
        let key = title_key("The Escapists The Walking Dead");
        assert_eq!(key, title_key("The Escapists: The Walking Dead"));
        let ids = HashMap::from([
            ((key.clone(), "pc"), vec![30643, 99999]),
            (("the last of us part ii".to_owned(), "ps4"), vec![41753]),
        ]);
        assert_eq!(fallback_hltb_id(&ids, &key, &["ps4"]), Some(30643));
        assert_eq!(
            fallback_hltb_id(&ids, "the last of us part 2", &["ps4"]),
            Some(41753)
        );

        let games = vec![json!({
            "id": "the-escapists-the-walking-dead",
            "title": "The Escapists The Walking Dead", "platforms": ["ps4"],
            "titleIds": {}, "releaseDates": {}, "metadata": {}
        })];
        let index = GameIndex::new(&games, &[0]);
        let page: PageResult = serde_json::from_value(json!({
            "checked": 1_796_000_000_u64,
            "rows": [{
                "title": "The Escapists: The Walking Dead", "platforms": ["pc"],
                "year": 2015, "record": {"mainMinutes": 436}, "identity": 30643
            }]
        }))
        .unwrap();
        assert!(page_insight(&index, 0, Provider::HowLongToBeat, &page).is_none());
        assert_eq!(
            fallback_page_insight(
                &index,
                0,
                Provider::HowLongToBeat,
                &page,
                &key,
                &["ps4"],
                false
            )
            .unwrap()["mainMinutes"],
            436
        );
    }

    #[test]
    fn pc_hltb_page_enriches_catalogue_title_using_its_alias() {
        let root = std::env::temp_dir().join(format!(
            "orbit-hltb-fallback-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cache = root.join("data/.cache/insight-pages");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(
            cache.join("howlongtobeat-30643.json"),
            serde_json::to_vec(&json!({
                "checked": 1_796_000_000_u64,
                "rows": [{
                    "title": "The Escapists: The Walking Dead", "platforms": ["pc", "ps5"],
                    "year": 2015,
                    "record": {
                        "mainMinutes": 436,
                        "url": "https://howlongtobeat.com/game/30643"
                    },
                    "identity": 30643
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let settings: InsightLookups = serde_json::from_value(json!({
            "providers": ["howLongToBeat"]
        }))
        .unwrap();
        let mut fetcher = PageFetcher::new(&root, &settings, true).unwrap();
        let snapshot = Snapshot {
            provider: Provider::HowLongToBeat,
            url: "https://example.org/snapshot".into(),
            checked_at: "2025-02-16".into(),
            snapshot_at: Some("2025-02-16".into()),
            license: None,
            rows: vec![Row {
                title: "The Escapists: The Walking Dead".into(),
                platforms: vec!["pc", "ps5"],
                year: Some(2015),
                record: Some(json!({"mainMinutes": 436})),
                identity: Some(30643),
            }],
        };
        let mut games = vec![json!({
            "id": "the-escapists-the-walking-dead",
            "title": "The Escapists Walking Dead", "aliases": ["The Escapists The Walking Dead"],
            "platforms": ["ps4"],
            "titleIds": {}, "releaseDates": {}, "metadata": {}
        })];
        let added = lookup_missing(
            &mut games,
            &[0],
            std::iter::once(&snapshot),
            &settings,
            &mut fetcher,
            &root.join("stage"),
        )
        .unwrap();
        assert_eq!(added, [0, 1]);
        assert_eq!(
            games[0]["metadata"]["insights"]["howLongToBeat"]["mainMinutes"],
            436
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn variants_retry_base_game_for_both_providers() {
        let root = std::env::temp_dir().join(format!(
            "orbit-base-title-fallback-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cache = root.join("data/.cache/insight-pages");
        std::fs::create_dir_all(&cache).unwrap();
        let cases = [
            (
                "Assassin's Creed Rogue Remastered",
                "Assassin's Creed: Rogue",
            ),
            ("Cyberpunk 2077 + Phantom Liberty", "Cyberpunk 2077"),
            (
                "Marvel's Avengers: The Definitive Edition",
                "Marvel's Avengers",
            ),
            (
                "Grand Theft Auto VI: The Ultimate Edition",
                "Grand Theft Auto VI",
            ),
            ("Example Game: Bonus Content", "Example Game"),
            (
                "Example Series: Sequel + Expansion",
                "Example Series: Sequel",
            ),
            (
                "Other Series: Sequel: Special Edition",
                "Other Series: Sequel",
            ),
        ];
        let mut rows = Vec::new();
        let mut games = Vec::new();
        for (i, (title, base)) in cases.into_iter().enumerate() {
            let page_id = 21_246 + i as u32;
            std::fs::write(
                cache.join(format!(
                    "metacritic-{}.json",
                    metacritic_slug(&title_key(base))
                )),
                serde_json::to_vec(&json!({
                    "checked": 1_796_000_000_u64, "parser_version": 3,
                    "rows": [{
                        "title": base, "platforms": ["ps4"],
                        "year": 2014,
                        "record": {"score": 71, "platform": "ps4"},
                        "identity": null
                    }]
                }))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                cache.join(format!("howlongtobeat-{page_id}.json")),
                serde_json::to_vec(&json!({
                    "checked": 1_796_000_000_u64,
                    "rows": [{
                        "title": base, "platforms": ["ps4"],
                        "year": 2014,
                        "record": {
                            "mainMinutes": 632,
                            "url": format!("https://howlongtobeat.com/game/{page_id}")
                        },
                        "identity": page_id
                    }]
                }))
                .unwrap(),
            )
            .unwrap();
            rows.push(Row {
                title: base.into(),
                platforms: vec!["ps4"],
                year: Some(2014),
                record: Some(json!({"mainMinutes": 632})),
                identity: Some(page_id),
            });
            games.push(json!({
                "id": format!("test-game-{i}"),
                "title": title,
                "platforms": ["ps4"],
                "titleIds": {"ps4": ["CUSA10123"]},
                "releaseDates": {"CUSA10123": "2018-03-20"},
                "metadata": {}
            }));
        }
        let canonical: Vec<_> = (0..games.len()).collect();
        let settings: InsightLookups = serde_json::from_value(json!({
            "providers": ["metacritic", "howLongToBeat"]
        }))
        .unwrap();
        let mut fetcher = PageFetcher::new(&root, &settings, true).unwrap();
        let snapshot = Snapshot {
            provider: Provider::HowLongToBeat,
            url: "https://example.org/snapshot".into(),
            checked_at: "2025-02-16".into(),
            snapshot_at: Some("2025-02-16".into()),
            license: None,
            rows,
        };
        let mut cached_games = games.clone();
        let added = lookup_missing(
            &mut games,
            &canonical,
            std::iter::once(&snapshot),
            &settings,
            &mut fetcher,
            &root.join("stage"),
        )
        .unwrap();
        assert_eq!(added, [cases.len(); 2]);
        assert_eq!(
            apply_cached_pages(&mut cached_games, &canonical, &cache)
                .unwrap()
                .0,
            added
        );
        assert_eq!(cached_games, games);
        for game in games {
            assert_eq!(game["metadata"]["insights"]["metacritic"]["score"], 71);
            assert_eq!(
                game["metadata"]["insights"]["howLongToBeat"]["mainMinutes"],
                632
            );
        }
        std::fs::remove_dir_all(root).unwrap();

        let platform = ("rogue remastered".to_owned(), "ps5");
        let variants = title_fallbacks("rogue remastered ps5", Some(&platform));
        assert_eq!(variants.last().unwrap().key, "rogue");
    }
}
