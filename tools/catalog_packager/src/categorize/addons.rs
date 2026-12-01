use crate::{
    collect::staged::{releases, source_names, string, strings},
    schema::AddonType,
};
use regex::Regex;
use serde_json::Value;

pub(crate) fn addon_types(addon: &Value) -> Vec<i32> {
    let mut types = vec![AddonType::Dlc as i32];
    let mut searchable = format!(
        "{} {}",
        string(addon, "title"),
        string(addon, "description")
    );
    for row in releases(addon) {
        searchable.push(' ');
        searchable.push_str(string(row, "filename"));
        searchable.push(' ');
        searchable.push_str(string(row, "label"));
    }
    types.extend(label_types(&searchable));
    types
}

pub(crate) fn explicit_release_addon_types(row: &Value) -> Vec<i32> {
    let mut searchable = source_names(row).join(" ");
    searchable.push(' ');
    searchable.push_str(&strings(row.get("labels")).join(" "));
    label_types(&searchable)
}

fn label_types(searchable: &str) -> Vec<i32> {
    let mut types = Vec::new();
    for (word, value) in [
        ("backport", AddonType::Backport),
        ("fix", AddonType::Fix),
        ("mod", AddonType::Mod),
        ("cheat", AddonType::Cheat),
    ] {
        let pattern = Regex::new(&format!(r"(?i)\b{word}\b")).expect("valid type regex");
        if pattern.is_match(searchable) {
            types.push(value as i32);
        }
    }
    types
}
