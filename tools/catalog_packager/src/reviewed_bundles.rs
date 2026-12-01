use std::{collections::BTreeSet, sync::LazyLock};

static BUNDLES: LazyLock<(BTreeSet<&str>, BTreeSet<(&str, &str)>)> = LazyLock::new(|| {
    let mut ids = BTreeSet::new();
    let mut indexes = BTreeSet::new();
    for row in include_str!("reviewed-game-bundles.tsv").lines() {
        if row.is_empty() || row.starts_with('#') {
            continue;
        }
        let mut fields = row.split('\t');
        ids.extend(fields.next());
        indexes.extend(fields.filter_map(|field| field.split_once(':')));
    }
    (ids, indexes)
});

pub(crate) fn game_ids() -> &'static BTreeSet<&'static str> {
    &BUNDLES.0
}

pub(crate) fn contains_index(platform: &str, id: &str) -> bool {
    BUNDLES.1.contains(&(platform, id))
}

// Provider pages sometimes file independent PS4 or PS5 packages under the
// storefront bundle's name. These IDs identify the individual applications.
pub(crate) fn standalone_title(id: &str) -> Option<&'static str> {
    Some(match id {
        "CUSA57547" => "Call of Duty: Black Ops",
        "CUSA57548" => "Call of Duty: Black Ops II",
        "CUSA10785" => "Mega Man X Legacy Collection",
        "CUSA10788" => "Mega Man X Legacy Collection 2",
        "CUSA01401" => "Borderlands: The Handsome Collection",
        "CUSA43932" => "S.T.A.L.K.E.R.: Shadow of Chornobyl",
        "CUSA43978" => "S.T.A.L.K.E.R.: Call of Prypiat",
        "CUSA43980" => "S.T.A.L.K.E.R.: Clear Sky",
        "CUSA23501" | "CUSA26613" | "PPSA03527" | "PPSA03528" => {
            "Grand Theft Auto III – The Definitive Edition"
        }
        "CUSA26615" | "CUSA26616" | "PPSA03530" | "PPSA03531" => {
            "Grand Theft Auto: Vice City – The Definitive Edition"
        }
        "CUSA26618" | "CUSA26619" | "PPSA03524" | "PPSA03525" => {
            "Grand Theft Auto: San Andreas – The Definitive Edition"
        }
        "PPSA14363" | "PPSA14364" => "METAL GEAR SOLID - Master Collection Version",
        "PPSA14326" | "PPSA14396" => {
            "Metal Gear Solid 2: Sons of Liberty – Master Collection Version"
        }
        "PPSA14404" => "METAL GEAR SOLID 3: Snake Eater - Master Collection Version",
        _ => return None,
    })
}
