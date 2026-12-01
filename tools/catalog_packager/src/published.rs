use crate::{
    Result,
    categorize::{group_games, normalized_title},
    collect::staged::{string, strings},
    io::read_gzip,
    qualify::game_metadata::title_ids,
    schema::{
        AddonLocationGroup, AddonsPackage, FranchiseGroup, FranchisesPackage, GamesPackage,
        PackageIndexKey, PackageIndexKind, PlayStationPackageIndex, ReleaseLocationsPackage,
    },
};
use prost::Message;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};

pub(crate) struct Locations {
    pub releases: ReleaseLocationsPackage,
    pub addons: AddonsPackage,
    pub franchises: FranchisesPackage,
}

impl Locations {
    pub fn read(data: &Path) -> Result<Self> {
        let read = |name: &str| read_gzip(&data.join(name));
        Ok(Self {
            releases: ReleaseLocationsPackage::decode(read("release_locations.pb.gz")?.as_slice())?,
            addons: AddonsPackage::decode(read("addons.pb.gz")?.as_slice())?,
            franchises: FranchisesPackage::decode(read("franchises.pb.gz")?.as_slice())?,
        })
    }

    pub fn prune_bundles(
        &mut self,
        package: &mut GamesPackage,
    ) -> (BTreeSet<String>, BTreeSet<(String, String)>) {
        const GTA_III: &str = "grand-theft-auto-iii-the-definitive-edition";
        let legacy_gta = package.games.iter().any(|game| {
            game.orbit_id == GTA_III
                && game
                    .playstation_title_ids
                    .iter()
                    .any(|id| id == "PPSA03524")
        });
        let mut links = BTreeSet::new();
        let mut indexes = BTreeSet::new();
        let ids = crate::reviewed_bundles::game_ids();
        let mut removed_titles = BTreeSet::new();
        package.games.retain_mut(|game| {
            if ids.contains(game.orbit_id.as_str()) {
                removed_titles.insert(game.title.clone());
                indexes.extend(
                    game.playstation_package_indices
                        .iter()
                        .map(|index| (index.platform.clone(), index.index_id.clone())),
                );
                return false;
            }
            let normalize_gta = legacy_gta && game.orbit_id == GTA_III;
            if normalize_gta {
                game.playstation_title_ids.retain(|id| {
                    matches!(
                        id.as_str(),
                        "CUSA23501" | "CUSA26613" | "PPSA03527" | "PPSA03528"
                    )
                });
            }
            game.playstation_package_indices.retain(|index| {
                if normalize_gta && matches!(index.index_id.as_str(), "6689" | "7305") {
                    indexes.insert((index.platform.clone(), index.index_id.clone()));
                    return false;
                }
                !crate::reviewed_bundles::contains_index(&index.platform, &index.index_id)
            });
            true
        });
        let retained_titles: BTreeSet<_> = package
            .games
            .iter()
            .map(|game| game.title.as_str())
            .collect();
        removed_titles.retain(|title| !retained_titles.contains(title.as_str()));

        let removed_key = |index: Option<&PackageIndexKey>| {
            let (kind, id, platform) = location_key(index);
            match PackageIndexKind::try_from(kind) {
                Ok(PackageIndexKind::Orbit) => ids.contains(id),
                Ok(PackageIndexKind::PlayStation) => {
                    crate::reviewed_bundles::contains_index(platform, id)
                }
                _ => false,
            }
        };
        self.releases.groups.retain(|group| {
            let owner = group.orbit_game_id.as_str();
            if ids.contains(owner) || (legacy_gta && owner == GTA_III) {
                links.extend(group.download_links.iter().map(|link| link.link.clone()));
                return false;
            }
            !removed_key(group.package_index.as_ref())
        });
        self.addons
            .groups
            .retain(|group| !removed_key(group.package_index.as_ref()));
        self.franchises.groups.retain_mut(|group| {
            group
                .game_titles
                .retain(|title| !removed_titles.contains(title));
            !group.game_titles.is_empty()
        });
        (links, indexes)
    }
}

// Resolve recognized identities to the published IDs so a renamed source
// title can add locations without creating a second copy of the game.
pub(crate) fn owner_ids(
    sources: &[Value],
    canonical: &[usize],
    indexes: &[Vec<PlayStationPackageIndex>],
    published: &GamesPackage,
) -> Vec<String> {
    let mut by_title_id = BTreeMap::new();
    let mut by_index = BTreeMap::new();
    let mut exact_ids = BTreeSet::new();
    for game in &published.games {
        let id = game.orbit_id.as_str();
        exact_ids.insert(id);
        for title_id in &game.playstation_title_ids {
            by_title_id
                .entry(title_id.as_str())
                .or_insert_with(BTreeSet::new)
                .insert(id);
        }
        for index in &game.playstation_package_indices {
            by_index
                .entry(index_key(index))
                .or_insert_with(BTreeSet::new)
                .insert(id);
        }
    }
    let mut old_ids = vec![BTreeSet::new(); sources.len()];
    let mut evidence = vec![BTreeSet::new(); sources.len()];
    for (source, &owner) in sources.iter().zip(canonical) {
        let id = string(source, "id");
        old_ids[owner].extend(exact_ids.get(id).copied());
        for legacy in strings(source.get("legacyIds")) {
            old_ids[owner].extend(exact_ids.get(legacy.as_str()).copied());
        }
        for title_id in title_ids(source) {
            if let Some(ids) = by_title_id
                .get(title_id.as_str())
                .filter(|ids| ids.len() == 1)
            {
                evidence[owner].extend(ids);
            }
        }
    }
    sources
        .iter()
        .enumerate()
        .map(|(owner, source)| {
            let id = string(source, "id");
            if exact_ids.contains(id) {
                return id.to_owned();
            }
            let mut ids = std::mem::take(&mut evidence[owner]);
            for index in &indexes[owner] {
                if let Some(owners) = by_index
                    .get(&index_key(index))
                    .filter(|owners| owners.len() == 1)
                {
                    ids.extend(owners);
                }
            }
            let old = &old_ids[owner];
            let matched = if old.len() == 1 {
                old.first()
            } else if old.is_empty() && ids.len() == 1 {
                ids.first()
            } else {
                None
            };
            matched.copied().unwrap_or(id).to_owned()
        })
        .collect()
}

pub(crate) fn index_key(index: &PlayStationPackageIndex) -> (&str, &str) {
    (&index.platform, &index.index_id)
}

pub(crate) fn location_key(index: Option<&PackageIndexKey>) -> (i32, &str, &str) {
    index.map_or((0, "", ""), |key| (key.kind, &key.index_id, &key.platform))
}

pub(crate) fn merge_addons(
    groups: &mut Vec<AddonLocationGroup>,
    additions: Vec<AddonLocationGroup>,
) {
    let mut positions: BTreeMap<_, _> = groups
        .iter()
        .enumerate()
        .map(|(i, group)| {
            let (kind, id, platform) = location_key(group.package_index.as_ref());
            (
                (
                    group.addon_id.clone(),
                    kind,
                    id.to_owned(),
                    platform.to_owned(),
                ),
                i,
            )
        })
        .collect();
    for mut group in additions {
        let (kind, id, platform) = location_key(group.package_index.as_ref());
        let key = (
            group.addon_id.clone(),
            kind,
            id.to_owned(),
            platform.to_owned(),
        );
        if let Some(&i) = positions.get(&key) {
            let existing = &mut groups[i].download_links;
            let known: BTreeSet<_> = existing.iter().map(|link| link.link.as_str()).collect();
            group
                .download_links
                .retain(|link| !known.contains(link.link.as_str()));
            existing.extend(group.download_links);
        } else if !group.download_links.is_empty() {
            positions.insert(key, groups.len());
            groups.push(group);
        }
    }
}

pub(crate) fn merge_franchises(
    published: FranchisesPackage,
    games: HashMap<String, String>,
    new_titles: &BTreeSet<String>,
) -> Vec<FranchiseGroup> {
    if new_titles.is_empty() {
        return published.groups;
    }
    let mut groups: BTreeMap<_, _> = published
        .groups
        .into_iter()
        .map(|group| {
            (
                normalized_title(&group.collection_name),
                (
                    group.collection_name,
                    group.game_titles.into_iter().collect::<BTreeSet<_>>(),
                ),
            )
        })
        .collect();
    for (_, name, members) in group_games(games.into_iter().collect()) {
        if members.iter().any(|(_, title)| new_titles.contains(title)) {
            groups
                .entry(normalized_title(&name))
                .or_insert_with(|| (name, BTreeSet::new()))
                .1
                .extend(members.into_iter().map(|(_, title)| title));
        }
    }
    groups
        .into_values()
        .map(|(collection_name, titles)| FranchiseGroup {
            collection_name,
            game_titles: titles.into_iter().collect(),
        })
        .collect()
}
