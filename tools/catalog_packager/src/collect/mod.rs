pub(crate) mod insight_feeds;
mod insight_page_data;
pub(crate) mod insight_pages;
pub(crate) mod insights;
mod padrino;
pub(crate) mod pspkg;
pub(crate) mod snapshots;
mod sources;
pub(crate) mod staged;
pub(crate) mod update;

pub use insight_feeds::InsightFeeds;
pub use insight_pages::InsightLookups;
pub use sources::{PreparedSources, prepare_sources};
pub use update::UpdateWindow;

pub(crate) fn pegasus_providers() -> impl Iterator<Item = &'static str> {
    sources::PEGASUS_PROVIDERS.iter().map(|&(name, _)| name)
}
