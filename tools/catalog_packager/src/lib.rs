pub mod categorize;
pub mod collect;
mod enrichment_ids;
mod io;
mod package;
mod published;
pub mod qualify;
mod reviewed_bundles;
mod schema;

pub use enrichment_ids::write_enrichment_ids;
pub use io::{lock_catalog_stage, run_command};
pub use package::{Options as PackageOptions, write_catalog};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}
