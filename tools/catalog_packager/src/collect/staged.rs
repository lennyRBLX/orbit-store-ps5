use crate::{Result, io::read_json};
use serde_json::Value;
use std::{fs, path::Path};

pub(crate) fn games(root: &Path) -> Result<Vec<Value>> {
    records(&root.join(".tmp/games"), Some("manifest.json"))
}

pub(crate) fn addons(root: &Path) -> Result<Vec<Value>> {
    records(&root.join(".tmp/games/addons"), None)
}

fn records(dir: &Path, excluded: Option<&str>) -> Result<Vec<Value>> {
    let mut paths: Vec<_> = fs::read_dir(dir)?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
                && excluded.is_none_or(|file| path.file_name().is_some_and(|name| name != file))
        })
        .collect();
    paths.sort();
    paths.iter().map(|path| read_json(path)).collect()
}

pub(crate) fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

pub(crate) fn game_id(value: &Value) -> String {
    string(value, "id").to_string()
}

pub(crate) fn releases(row: &Value) -> &[Value] {
    row.get("releases")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

pub(crate) fn source_names(row: &Value) -> Vec<String> {
    let mut names = strings(row.get("filenames"));
    let direct = string(row, "filename");
    if !direct.is_empty() && !names.iter().any(|name| name == direct) {
        names.push(direct.to_string());
    }
    names.sort();
    names.dedup();
    names
}
