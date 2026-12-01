use prost::Message;

#[derive(Clone, PartialEq, Message)]
pub struct PackageHeader {
    #[prost(uint32, tag = "1")]
    pub schema_version: u32,
    #[prost(string, tag = "2")]
    pub source_manifest_sha256: String,
    #[prost(uint64, tag = "3")]
    pub packaged_at_unix_seconds: u64,
    #[prost(uint32, tag = "4")]
    pub metadata_probe_count: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, prost::Enumeration)]
#[repr(i32)]
pub enum MatchConfidence {
    Unspecified = 0,
    Source = 1,
    ExactName = 2,
    NormalizedName = 3,
    Alias = 4,
}

#[derive(Clone, PartialEq, Message)]
pub struct PlayStationPackageIndex {
    #[prost(string, tag = "1")]
    pub index_id: String,
    #[prost(string, tag = "2")]
    pub platform: String,
    #[prost(string, tag = "3")]
    pub catalogue_title: String,
    #[prost(string, tag = "4")]
    pub page_url: String,
    #[prost(enumeration = "MatchConfidence", tag = "5")]
    pub confidence: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct Game {
    #[prost(string, tag = "1")]
    pub orbit_id: String,
    #[prost(string, tag = "2")]
    pub title: String,
    #[prost(string, tag = "3")]
    pub release_date: String,
    #[prost(uint32, optional, tag = "4")]
    pub metacritic_score: Option<u32>,
    #[prost(float, optional, tag = "5")]
    pub main_story_hours: Option<f32>,
    #[prost(float, optional, tag = "6")]
    pub main_plus_extras_hours: Option<f32>,
    #[prost(float, optional, tag = "7")]
    pub completionist_hours: Option<f32>,
    #[prost(message, repeated, tag = "8")]
    pub playstation_package_indices: Vec<PlayStationPackageIndex>,
    #[prost(string, repeated, tag = "9")]
    pub playstation_title_ids: Vec<String>,
    #[prost(string, tag = "10")]
    pub icon_url: String,
    #[prost(string, repeated, tag = "11")]
    pub preview_urls: Vec<String>,
    #[prost(string, tag = "12")]
    pub icon_fallback_url: String,
    #[prost(string, tag = "13")]
    pub metacritic_checked_at: String,
    #[prost(string, tag = "14")]
    pub completion_hours_checked_at: String,
    #[prost(string, optional, tag = "15")]
    pub text_logo: Option<String>,
    #[prost(string, optional, tag = "16")]
    pub theme_color: Option<String>,
    #[prost(string, optional, tag = "17")]
    pub key_art: Option<String>,
    #[prost(string, optional, tag = "18")]
    pub background_url: Option<String>,
    #[prost(string, optional, tag = "19")]
    pub developer_name: Option<String>,
    #[prost(string, optional, tag = "20")]
    pub maturity_label: Option<String>,
    #[prost(float, optional, tag = "21")]
    pub playstation_rating: Option<f32>,
    #[prost(uint32, optional, tag = "22")]
    pub playstation_rating_count: Option<u32>,
    #[prost(string, optional, tag = "23")]
    pub icon_alternate_url: Option<String>,
    #[prost(string, optional, tag = "24")]
    pub metacritic_platform: Option<String>,
    #[prost(string, optional, tag = "25")]
    pub metacritic_url: Option<String>,
    #[prost(string, optional, tag = "26")]
    pub how_long_to_beat_url: Option<String>,
    #[prost(string, repeated, tag = "27")]
    pub release_regions: Vec<String>,
    #[prost(string, repeated, tag = "28")]
    pub playstation_store_countries: Vec<String>,
    #[prost(string, optional, tag = "29")]
    pub playstation_store_url: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct GamesPackage {
    #[prost(message, optional, tag = "1")]
    pub header: Option<PackageHeader>,
    #[prost(message, repeated, tag = "2")]
    pub games: Vec<Game>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, prost::Enumeration)]
#[repr(i32)]
pub enum PackageIndexKind {
    Unspecified = 0,
    PlayStation = 1,
    Orbit = 2,
}

#[derive(Clone, PartialEq, Message)]
pub struct PackageIndexKey {
    #[prost(enumeration = "PackageIndexKind", tag = "1")]
    pub kind: i32,
    #[prost(string, tag = "2")]
    pub index_id: String,
    #[prost(string, tag = "3")]
    pub platform: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct DownloadLinkInfo {
    #[prost(string, tag = "1")]
    pub link: String,
    #[prost(string, tag = "2")]
    pub file_name: String,
    #[prost(uint64, optional, tag = "3")]
    pub file_size_bytes: Option<u64>,
    #[prost(string, tag = "4")]
    pub game_version: String,
    #[prost(string, tag = "5")]
    pub file_extension: String,
    #[prost(string, repeated, tag = "6")]
    pub catalogue_sources: Vec<String>,
    #[prost(string, tag = "7")]
    pub metadata_status: String,
    #[prost(uint64, tag = "8")]
    pub probed_at_unix_seconds: u64,
    #[prost(string, tag = "9")]
    pub metadata_evidence: String,
    #[prost(string, repeated, tag = "10")]
    pub alternate_file_names: Vec<String>,
    #[prost(string, repeated, tag = "11")]
    pub alternate_game_versions: Vec<String>,
    #[prost(bool, tag = "12")]
    pub file_size_is_estimate: bool,
    #[prost(string, tag = "13")]
    pub playstation_title_id: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct ReleaseLocationGroup {
    #[prost(message, optional, tag = "1")]
    pub package_index: Option<PackageIndexKey>,
    #[prost(string, tag = "2")]
    pub orbit_game_id: String,
    #[prost(message, repeated, tag = "3")]
    pub download_links: Vec<DownloadLinkInfo>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ReleaseLocationsPackage {
    #[prost(message, optional, tag = "1")]
    pub header: Option<PackageHeader>,
    #[prost(message, repeated, tag = "2")]
    pub groups: Vec<ReleaseLocationGroup>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, prost::Enumeration)]
#[repr(i32)]
pub enum AddonType {
    Unspecified = 0,
    Dlc = 1,
    Backport = 2,
    Fix = 3,
    Mod = 4,
    Cheat = 5,
}

#[derive(Clone, PartialEq, Message)]
pub struct AddonLocationGroup {
    #[prost(message, optional, tag = "1")]
    pub package_index: Option<PackageIndexKey>,
    #[prost(string, tag = "2")]
    pub addon_id: String,
    #[prost(string, tag = "3")]
    pub title: String,
    #[prost(enumeration = "AddonType", repeated, tag = "4")]
    pub types: Vec<i32>,
    #[prost(message, repeated, tag = "5")]
    pub download_links: Vec<DownloadLinkInfo>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AddonsPackage {
    #[prost(message, optional, tag = "1")]
    pub header: Option<PackageHeader>,
    #[prost(message, repeated, tag = "2")]
    pub groups: Vec<AddonLocationGroup>,
}

#[derive(Clone, PartialEq, Message)]
pub struct FranchiseGroup {
    #[prost(string, tag = "1")]
    pub collection_name: String,
    #[prost(string, repeated, tag = "2")]
    pub game_titles: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct FranchisesPackage {
    #[prost(message, optional, tag = "1")]
    pub header: Option<PackageHeader>,
    #[prost(message, repeated, tag = "2")]
    pub groups: Vec<FranchiseGroup>,
}
