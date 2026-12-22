pub(crate) mod artwork;
mod atlas;
mod covers;
pub(crate) mod download_links;
mod download_probes;
pub(crate) mod game_metadata;
mod playstation_game_pages;
mod playstation_store;
mod pspkg;
pub(crate) mod regions;
mod reviewed_artwork;

pub use atlas::stage_atlas_dates;
pub(crate) use pspkg::verified_indexes;

pub(crate) fn title_platform(id: &str) -> Option<&'static str> {
    let (prefix, digits) = id.as_bytes().split_at_checked(4)?;
    if digits.len() != 5 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    match prefix {
        b"CUSA" => Some("ps4"),
        b"PPSA" => Some("ps5"),
        _ => None,
    }
}
