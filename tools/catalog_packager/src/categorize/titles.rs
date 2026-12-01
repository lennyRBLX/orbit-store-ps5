use regex::Regex;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::LazyLock};
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;

pub(super) fn casefold(s: &str) -> String {
    s.case_fold().collect()
}

// Keep edition and sequel words when matching cover art or corroborating a title.
pub(crate) fn full_title_key(title: &str) -> String {
    casefold(
        &title
            .replace(['™', '®', '©', '\'', '’'], "")
            .replace('&', " and "),
    )
    .nfkd()
    .filter(|ch| !unicode_normalization::char::is_combining_mark(*ch))
    .map(|ch| {
        if ch.is_alphanumeric() || matches!(ch, '+' | '&') {
            ch
        } else {
            ' '
        }
    })
    .collect::<String>()
    .split_whitespace()
    .collect::<Vec<_>>()
    .join(" ")
}

pub(crate) fn without_platform_label(title: &str) -> &str {
    static PLATFORM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:\s*\((?:PS4|PS5)\)|\s+PS4\s*(?:&|and)\s*PS5)\s*$").unwrap()
    });
    PLATFORM
        .find(title)
        .map_or(title, |suffix| title[..suffix.start()].trim_end())
}

pub(crate) fn without_edition_suffix(title: &str) -> Option<&str> {
    let mut base = title.trim();
    while let Some(shorter) = strip_edition_suffix(base) {
        base = shorter;
    }
    (base != title.trim()).then_some(base)
}

pub(crate) fn catalogue_display_base(title: &str) -> &str {
    static LABEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?ix)(?:",
            r"(?:\s*[:–—-]\s*|\s+)master\s+collection\s+version|",
            r"\s*[\[(][^\[\]()]*\bedition\s*[\])]|",
            r"(?:\s*[:–—,-]\s*|\s+)(?:the\s+)?(?:",
            r"anniversary\s+collectors|apex|apocalypse|architects|atlus\s+35th\s+digital\s+anniversary|",
            r"awesome\s+max|bass\s+pro\s+shops|behemoth|bone\s+a\s+fide|break|community|critical\s+mass|",
            r"darkest|double\s+shot|doppelganger|eldritch|enhanced\s+complete|extended\s+dream|",
            r"forty\s+years\s+of\s+wrestlemania|full\s+house|full\s+time|home|landmark|last\s+tuesday|",
            r"legends?|lightspeed|magical\s+masters|masterwork|oleti|premier|primogen|",
            r"reloaded|slightly\s+better|storm\s+warning|superslime|turbo|ubel|",
            r"valiant|valhalla|warrior|year\s+one\s+complete|zen|zeno",
            r")\s+edition|\s+edition",
            r")$",
        ))
        .unwrap()
    });
    fn trim_label_separator(title: &str) -> &str {
        title.trim_end_matches(|ch: char| {
            ch.is_whitespace() || matches!(ch, '–' | '—' | ':' | '-' | ',')
        })
    }

    let title = title.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{200b}');
    let mut base = without_platform_label(title);
    loop {
        // Branded labels can end in a generic tier, so prefer the longest known match.
        let catalogue = LABEL.find(base).map(|suffix| suffix.start());
        let standard = strip_edition_suffix(base).map(str::len);
        let Some(end) = catalogue.into_iter().chain(standard).min() else {
            return base;
        };
        let shorter = trim_label_separator(&base[..end]);
        if shorter.is_empty() {
            return base;
        }
        base = shorter;
    }
}

fn strip_edition_suffix(title: &str) -> Option<&str> {
    static EDITION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)(?:\s*[:–—(-]\s*|\s+)(?:(?:the|digital|premium)\s+)*(?:",
            r"gold|the one|deluxe|ultimate|complete|definitive|premium|standard|evolved|special|",
            r"game of the year|goty|collector['’]?s|limited|(?:\d+(?:st|nd|rd|th) )?anniversary|",
            r"bonus|championship|enhanced|console|extended|final|gourmet|legendary|royal|remastered|",
            r"director['’]?s(?: cut)?|playstation[® ]*4|platinum|day one|season pass|",
            r"the fire fades|game of the yorha|ultimate evil|spacer['’]s choice|warmastered|deathinitive|",
            r"crimewave|voidheart|full clip|karakuri|abducted|modore|champions?|classic|",
            r"ancestral|enchanted|executive|immortal|overkill|colossal|origins|ballpark",
            r")\s+edition\)?$",
        )).unwrap()
    });
    let suffix = EDITION.find(title)?;
    // A package tier can include branded words inside a parenthetical label.
    let end = if title.trim_end().ends_with(')')
        && let Some(open) = title[..suffix.end() - 1].rfind('(')
        && open < suffix.start()
        && !title[open + 1..suffix.start()].contains(')')
    {
        open
    } else {
        suffix.start()
    };
    let base = title[..end]
        .trim_end_matches(|ch: char| ch.is_whitespace() || matches!(ch, '–' | '—' | ':' | '-'))
        .trim_start();
    (!base.is_empty()).then_some(base)
}

struct ReviewedTitle {
    title: &'static str,
    aliases: Vec<&'static str>,
}

static REVIEWED_TITLES: LazyLock<HashMap<&str, ReviewedTitle>> = LazyLock::new(|| {
    include_str!("reviewed-game-titles.tsv")
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let mut fields = line.split('\t');
            let original = fields.next().unwrap();
            let title = fields.next().expect("reviewed title missing");
            let aliases = fields.collect();
            (original, ReviewedTitle { title, aliases })
        })
        .collect()
});

pub(super) fn reviewed_catalogue_title(title: &str) -> Option<&'static str> {
    REVIEWED_TITLES.get(title.trim()).map(|entry| entry.title)
}

fn apply_reviewed_title(game: &mut Value) {
    let Some(original) = game["title"].as_str() else {
        return;
    };
    let Some(entry) = REVIEWED_TITLES.get(original.trim()) else {
        return;
    };
    let original = json!(original);
    game["title"] = json!(entry.title);
    if !game["aliases"].is_array() {
        game["aliases"] = json!([]);
    }
    let aliases = game["aliases"].as_array_mut().unwrap();
    for alias in std::iter::once(original).chain(entry.aliases.iter().map(|alias| json!(alias))) {
        if !aliases.contains(&alias) {
            aliases.push(alias);
        }
    }
}

pub(crate) fn correct_catalogue_title(game: &mut Value) {
    if let Some(title) = game["title"].as_str()
        && let Some((tag, rest)) = title.split_once(']')
        && tag.eq_ignore_ascii_case("[exfat")
        && !rest.trim().is_empty()
    {
        let without_tag = rest.trim();
        let display = without_edition_suffix(without_tag)
            .map(|base| {
                let key = grouping_key(base);
                game["aliases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .find(|alias| {
                        grouping_key(alias) == key && without_edition_suffix(alias).is_none()
                    })
                    .unwrap_or(base)
            })
            .unwrap_or(without_tag);
        let original = json!(title);
        game["title"] = json!(display);
        if let Some(aliases) = game["aliases"].as_array_mut()
            && !aliases.contains(&original)
        {
            aliases.push(original);
        } else if game["aliases"].is_null() {
            game["aliases"] = json!([original]);
        }
    }
    apply_reviewed_title(game);
    let id = game["id"].as_str().unwrap_or("");
    let title = match id {
        "a-king-s-tale-final-fantasy-xv" => "A King's Tale: Final Fantasy XV",
        "crisis-core-final-fantasy-vii"
        | "crisis-core-final-fantasy-vii-reunion-ps4"
        | "crisis-core-final-fantasy-vii-reunion" => "Crisis Core: Final Fantasy VII Reunion",
        "final-fantasy-crystal-chronicles-remastered-edition" => {
            "Final Fantasy Crystal Chronicles Remastered Edition"
        }
        "final-fantasy-ii" => "Final Fantasy II Pixel Remaster",
        "final-fantasy-iii-3d-remake" => "Final Fantasy III (3D Remake)",
        "final-fantasy-ivi-pixel-remaster" => "Final Fantasy I–VI Pixel Remaster",
        "final-fantasy-tactics-the-ivalice-chronicles-ps4" => {
            "Final Fantasy Tactics: The Ivalice Chronicles"
        }
        "final-fantasy-vii" => "Final Fantasy VII",
        "final-fantasy-viii" => "Final Fantasy VIII Remastered",
        "final-fantasy-x-x-2" => "Final Fantasy X/X-2 HD Remaster",
        "final-fantasy-xii-the-zodiac-age" => "Final Fantasy XII: The Zodiac Age",
        "final-fantasy-xv-multiplayer-comrades" => "Final Fantasy XV Multiplayer: Comrades",
        "final-fantasy-xv-pocket-edition-hd" => "Final Fantasy XV: Pocket Edition HD",
        "monster-of-the-deep-final-fantasy-xv" => "Monster of the Deep: Final Fantasy XV",
        "stranger-of-paradise-final-fantasy-origin-ps4" => {
            "Stranger of Paradise: Final Fantasy Origin"
        }
        "world-of-final-fantasy" => "World of Final Fantasy",
        "jojos-bizarre-adventure" => "JoJo's Bizarre Adventure",
        "jojo-s-bizarre-adventure-all-star-battle-r"
        | "jojos-bizarre-adventure-all-star-battle-r" => {
            "JoJo's Bizarre Adventure: All-Star Battle R"
        }
        "minecraft-story-mode" => "Minecraft: Story Mode",
        "exfat-sherlock-holmes-the-awakened-deluxe-edition"
        | "sherlock-holmes-the-awakened-deluxe-edition" => "Sherlock Holmes The Awakened",
        "silent-hill-2-classic" => "Silent Hill 2 (Classic)",
        "silent-hill-shattered-memories" => "Silent Hill: Shattered Memories",
        "persona-4-arena"
        | "persona4-the-ultimax-ultra-suplex-hold"
        | "persona-4-the-ultimax-ultra-suplex-hold-remastered" => "Persona 4 Arena Ultimax",
        "persona-5-scramble-the-phantom-strikers" => "Persona 5 Strikers",
        "resident-evil-2-1998-ps4" => "Resident Evil 2 (Classic)",
        "resident-evil-3-remake" => "Resident Evil 3 (Remake)",
        "resident-evil-7-biohazard" => "Resident Evil 7: Biohazard",
        "resident-evil-7-biohazard-gold-edition" => "Resident Evil 7: Biohazard Gold Edition",
        "nba-live-19-the-one-edition" => "NBA Live 19: The One Edition",
        "nba-street-v-3" => "NBA Street V3",
        "nba-street-vol-2" => "NBA Street Vol. 2",
        "nba-2k26" => {
            if let Some(aliases) = game["aliases"].as_array_mut() {
                aliases.retain(|alias| {
                    !alias.as_str().is_some_and(|title| {
                        title.to_ascii_lowercase().starts_with("suicide squad")
                    })
                });
            }
            return;
        }
        _ => return,
    };
    game["title"] = json!(title);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewed_display_titles_keep_the_source_name_and_provider_aliases() {
        let mut shark = json!({"id": "untitled-96761106", "title": "飛翔鮫！鮫！鮫！"});
        correct_catalogue_title(&mut shark);
        assert_eq!(shark["title"], "Flying Fire Shark");
        assert_eq!(
            shark["aliases"],
            json!([
                "飛翔鮫！鮫！鮫！",
                "Toaplan Arcade Garage: Flying Fire Shark",
                "Hishou Same! Same! Same!"
            ])
        );
        let corrected = shark.clone();
        correct_catalogue_title(&mut shark);
        assert_eq!(shark, corrected);

        let raw = "Metal Gear Solid 4: Guns of the Patriots - Master Collection Version";
        let mut metal_gear = json!({"title": raw, "releases": [{"edition": "Master Collection"}]});
        correct_catalogue_title(&mut metal_gear);
        assert_eq!(
            metal_gear["title"],
            "Metal Gear Solid 4: Guns of the Patriots"
        );
        assert_eq!(metal_gear["aliases"], json!([raw]));
        assert_eq!(metal_gear["releases"][0]["edition"], "Master Collection");
        assert_eq!(catalogue_display_base(raw), metal_gear["title"]);
        assert_eq!(
            catalogue_display_base("Metal Gear Solid: Master Collection Vol. 2"),
            "Metal Gear Solid: Master Collection Vol. 2"
        );
    }

    #[test]
    fn exfat_titles_remove_the_package_tag_and_standard_edition_labels() {
        let raw = "[EXFAT] SHERLOCK HOLMES THE AWAKENED DELUXE EDITION";
        let mut game = json!({
            "id": "exfat-sherlock-holmes-the-awakened-deluxe-edition",
            "title": raw, "aliases": ["Sherlock Holmes The Awakened"],
            "releases": [{"edition": "Deluxe Edition"}]
        });
        correct_catalogue_title(&mut game);
        assert_eq!(game["title"], "Sherlock Holmes The Awakened");
        assert_eq!(
            game["id"],
            "exfat-sherlock-holmes-the-awakened-deluxe-edition"
        );
        assert_eq!(game["releases"][0]["edition"], "Deluxe Edition");
        assert!(game["aliases"].as_array().unwrap().contains(&json!(raw)));

        let mut expansion = json!({"title": "[exFAT] MudRunner American Wilds Edition"});
        correct_catalogue_title(&mut expansion);
        assert_eq!(expansion["title"], "MudRunner American Wilds Edition");
    }
}

// Preserve the title spelling distinctions used for provider record grouping.
pub(super) fn grouping_key(title: &str) -> String {
    static PLATFORM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\s*\((?:PS4|PS5)\)\s*$").unwrap());
    static EDITION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:\s*[-:()]\s*|\s+)(?:digital\s+)?(?:standard|deluxe|ultimate|gold|complete|definitive|premium|special|collector'?s|game of the year|goty)\s+edition\)?$").unwrap()
    });
    static SEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}_]+").unwrap());
    let full = title.nfkc().collect::<String>().replace(['™', '®'], "");
    let full = PLATFORM.replace(&full, "");
    let full = casefold(&EDITION.replace(&full, ""))
        .replace('&', " and ")
        .replace(['\'', '’'], "");
    SEP.replace_all(&full, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
pub(super) fn slug(title: &str) -> String {
    static SEP: LazyLock<Regex> = LazyLock::new(|| Regex::new("[^a-z0-9]+").unwrap());
    let ascii = title
        .nfkd()
        .filter(char::is_ascii)
        .collect::<String>()
        .to_lowercase();
    let name = SEP.replace_all(&ascii, "-");
    let name = name.trim_matches('-');
    if name.is_empty() {
        "untitled".to_string()
    } else {
        name[..name.len().min(100)].to_string()
    }
}

pub(super) fn roman_number(token: &str) -> Option<&'static str> {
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

// Cross-index and artwork lookup use alternate spellings and edition suffixes.
pub(crate) fn normalized_title(title: &str) -> String {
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
