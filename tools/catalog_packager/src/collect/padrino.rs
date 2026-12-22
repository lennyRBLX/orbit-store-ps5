use crate::{Result, io::save_gzip_json};
use regex::Regex;
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

fn js_array(module: &str, name: &str) -> Result<Value> {
    let assignment = Regex::new(&format!(r"(?m)^\s*var {name}\s*=\s*\["))?
        .find(module)
        .ok_or_else(|| format!("missing Padrino {name} assignment"))?;
    // Padrino writes JavaScript arrays with an optional final comma.
    let array =
        Regex::new(r"(?m),[ \t]*\r?\n\s*\];")?.replace(&module[assignment.end() - 1..], "];");
    let bytes = array.as_bytes();
    let mut stream = serde_json::Deserializer::from_slice(bytes).into_iter::<Vec<Value>>();
    Ok(Value::Array(stream.next().ok_or("missing Padrino array")??))
}

pub(super) fn stage(checkout: &Path, stage: &Path) -> Result<()> {
    let data = checkout.join("app/data");
    let module = fs::read_to_string(data.join("catalog.js"))?;
    let revision = Command::new("git")
        .arg("-C")
        .arg(checkout)
        .args(["rev-parse", "HEAD"])
        .output()?;
    if !revision.status.success() {
        return Err("could not read Padrino checkout revision".into());
    }
    let mut source = json!({
        "commit": std::str::from_utf8(&revision.stdout)?.trim(),
        "games": js_array(&module, "games")?,
        "twins": js_array(&module, "twins")?,
    });
    for name in ["pages", "releases"] {
        let mut entries = serde_json::Map::new();
        let directory = data.join(name);
        if !directory.try_exists()? {
            source[name] = Value::Object(entries);
            continue;
        }
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if path.extension().is_some_and(|s| s == "json") {
                let key = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .ok_or("invalid Padrino filename")?;
                entries.insert(key.to_string(), serde_json::from_slice(&fs::read(&path)?)?);
            }
        }
        source[name] = Value::Object(entries);
    }
    save_gzip_json(&stage.join("padrino-upstream.json.gz"), &source)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_only_the_assigned_array() {
        let js = "var games = null;\n  var games = [\"a];\"];\nvar twins = [];\n";
        assert_eq!(js_array(js, "games").unwrap(), json!(["a];"]));
        assert_eq!(js_array(js, "twins").unwrap(), json!([]));
        assert!(js_array("var games = {};", "games").is_err());
    }
}
