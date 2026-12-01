use crate::{
    Result,
    collect::pspkg::{PspkgEntry, read_staged_index},
};
use serde_json::Value;
use std::path::Path;

pub(crate) fn verified_indexes(root: &Path, source_manifest: &Value) -> Result<Vec<PspkgEntry>> {
    let mut entries = Vec::new();
    for platform in ["ps4", "ps5"] {
        let found = read_staged_index(root, platform)?;
        let expected = source_manifest
            .pointer(&format!("/sourceCounts/pspkgIndexEntries/{platform}"))
            .and_then(Value::as_u64)
            .ok_or("PSPKG count missing from source manifest")?;
        if found.len() as u64 != expected {
            return Err(format!(
                "{platform} PSPKG parser found {}, expected {expected}",
                found.len()
            )
            .into());
        }
        entries.extend(found);
    }
    Ok(entries)
}
