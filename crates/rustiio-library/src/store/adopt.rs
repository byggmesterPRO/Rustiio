//! Prihvat skena u bazu: jedan prolaz koji upiše katalog i vrati mu stabilne id-eve.
//!
//! Nalazi se u biblioteci (ne u serveru) jer je čista operacija nad `Catalog` + `Store`:
//! skener proizvede stablo, baza mu dodijeli id-eve, i to je sve.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use tracing::{info, warn};

use super::Store;
use super::items::{self, ScanItem};
use crate::scan::{Catalog, NodeKind};

/// Što je jedan prolaz promijenio.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SyncSummary {
    pub roots: usize,
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
    /// Koliko je čvorova u katalogu dobilo id iz baze.
    pub remapped: usize,
}

/// Upiši katalog u bazu i prebaci id-eve kataloga na id-eve iz baze.
///
/// Idempotentno: drugi poziv nad istim sadržajem ne mijenja id-eve.
pub fn adopt_catalog(store: &Store, catalog: &mut Catalog) -> SyncSummary {
    adopt_catalog_with(store, catalog, &[])
}

/// Kao [`adopt_catalog`], ali uz spisak **svih konfigurisanih** root mapa.
///
/// Mapa koja je u configu ali ovaj sken nije prošao (odmontiran disk, nečitljiva
/// mapa, `SQLITE_BUSY` pri upisu) se **ne briše** iz baze — inače bi privremeno
/// odmontiran disk obrisao id-eve, pozicije gledanja i pamćenje TV-a. Brišu se
/// samo mape kojih više nema u konfiguraciji.
pub fn adopt_catalog_with(store: &Store, catalog: &mut Catalog, configured_roots: &[PathBuf]) -> SyncSummary {
    let mut summary = SyncSummary::default();
    let now = Store::now();
    let mut synced_roots: Vec<i64> = Vec::new();

    for root in catalog.top_level() {
        if root.path.as_os_str().is_empty() || root.kind != NodeKind::Container {
            continue;
        }
        let label = root.title.clone();
        let path = root.path.to_string_lossy().to_string();
        let root_id = match items::upsert_root(store, &label, &path, "video") {
            Ok(root_id) => root_id,
            Err(error) => {
                warn!(root = %path, error = %error, "mapa nije upisana u bazu");
                continue;
            }
        };

        let batch: Vec<ScanItem> =
            catalog.under(&root.path).iter().filter_map(|node| ScanItem::from_node(node, catalog)).collect();

        match items::sync(store, root_id, &batch, now) {
            Ok(report) => {
                summary.roots += 1;
                summary.added += report.added;
                summary.updated += report.updated;
                summary.removed += report.removed;
                synced_roots.push(root_id);
            }
            Err(error) => warn!(root = %path, error = %error, "sken nije upisan u bazu"),
        }
    }

    // Mape kojih više nema u configu (ugašena Muzika, stare putanje) — inače
    // njihovi redovi ostaju u bazi i pretraga vraća duhove.
    //
    // Ali mapa koja je u configu, a ovaj sken je nije dao (nedostupna mapa, pao
    // upis): zadrži njen root i sve redove, da id-evi i pozicije prežive.
    let configured: HashSet<String> =
        configured_roots.iter().map(|path| path.to_string_lossy().to_string()).collect();
    if !configured.is_empty()
        && let Ok(stored) = items::list_roots(store)
    {
        for (id, path) in stored {
            if !synced_roots.contains(&id) && configured.contains(&path) {
                warn!(root = %path, "mapa u configu nije uspjela u ovom skenu — zadrzavam njene redove");
                synced_roots.push(id);
            }
        }
    }
    match items::prune_roots(store, &synced_roots) {
        Ok(removed) if removed > 0 => {
            info!(removed, "ostaci mapa kojih nema u configu obrisani");
            summary.removed += removed;
        }
        Ok(_) => {}
        Err(error) => warn!(error = %error, "ostaci starih mapa nisu obrisani"),
    }

    match store.ids_by_path() {
        Ok(rows) => {
            let ids: HashMap<PathBuf, String> =
                rows.into_iter().map(|(path, id)| (PathBuf::from(path), id.to_string())).collect();
            summary.remapped = catalog.remap_ids(&ids);
        }
        Err(error) => warn!(error = %error, "id-evi iz baze nisu procitani"),
    }

    info!(
        roots = summary.roots,
        added = summary.added,
        updated = summary.updated,
        removed = summary.removed,
        remapped = summary.remapped,
        "biblioteka uskladena s bazom"
    );
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ScanOptions;
    use crate::scan::scan;
    use rustiio_core::config::{Root, RootKind};

    fn temp_dir(name: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let unique = format!(
            "rustiio-adopt-{}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            name
        );
        let path = std::env::temp_dir().join(unique);
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(path.join("Serije/S01")).expect("mape");
        std::fs::write(path.join("Test Film (2026).mkv"), b"film").expect("film");
        std::fs::write(path.join("Serije/S01/Zlo S01E03.mkv"), b"epizoda").expect("epizoda");
        path
    }

    fn catalog_for(path: &std::path::Path) -> Catalog {
        let options = ScanOptions::new(
            vec![Root { label: "Filmovi".to_string(), path: path.to_path_buf(), kind: RootKind::Video }],
            vec!["mkv".to_string()],
        );
        scan(&options)
    }

    #[test]
    fn adopt_remaps_ids_and_keeps_them_on_second_pass() {
        let dir = temp_dir("ids");
        let store = Store::open_memory().expect("baza");
        let mut catalog = catalog_for(&dir);

        let first = adopt_catalog(&store, &mut catalog);
        assert_eq!(first.roots, 1);
        assert_eq!(
            first.added, 3,
            "korijen + film + epizoda: mape se prazne jer epizode idu pod seriju, pa ih nema"
        );
        assert!(first.remapped >= 3);

        let film = catalog
            .of_kinds(&[NodeKind::Video])
            .into_iter()
            .find(|node| node.title.contains("Test Film"))
            .expect("film");
        let db_id = store.item_id(&film.path).unwrap().expect("id u bazi");
        assert_eq!(film.id, db_id.to_string(), "DLNA id dolazi iz baze");

        // Djeca pokazuju na id-eve koji postoje.
        let root = catalog.top_level().first().cloned().expect("root");
        assert!(!root.children.is_empty());
        for child in &root.children {
            assert!(catalog.get(child).is_some(), "child id {child} postoji");
        }

        let second = adopt_catalog(&store, &mut catalog);
        assert_eq!(second.added, 0, "resken ne dodaje nove id-eve");
        let film_again = catalog
            .of_kinds(&[NodeKind::Video])
            .into_iter()
            .find(|node| node.title.contains("Test Film"))
            .expect("film");
        assert_eq!(film_again.id, db_id.to_string());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleted_files_are_removed_from_the_database() {
        let dir = temp_dir("delete");
        let store = Store::open_memory().expect("baza");
        let mut catalog = catalog_for(&dir);
        adopt_catalog(&store, &mut catalog);
        let before = store.item_count().unwrap();

        std::fs::remove_file(dir.join("Test Film (2026).mkv")).expect("brisanje");
        let mut fresh = catalog_for(&dir);
        let summary = adopt_catalog(&store, &mut fresh);
        assert_eq!(summary.removed, 1);
        assert_eq!(store.item_count().unwrap(), before - 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dropped_root_is_pruned_from_the_database() {
        // Scenarij s boxa: mapa izbačena iz configa (Muzika / stara putanja) mora
        // nestati iz baze, inače pretraga i "Nedavno dodano" vraćaju duhove.
        let dir = temp_dir("prune");
        let store = Store::open_memory().expect("baza");

        let films = dir.join("a");
        let music = dir.join("b");
        for (label, path) in [("Filmovi", &films), ("Muzika", &music)] {
            std::fs::create_dir_all(path).expect("mapa");
            std::fs::write(path.join(format!("{label}.mkv")), b"x").expect("datoteka");
        }

        let roots = |path: std::path::PathBuf| {
            vec![Root { label: "Filmovi".to_string(), path, kind: RootKind::Video }]
        };
        // Prvo sken s OBJE mape (kao pravi config), pa sken sa samo jednom.
        let mut both = scan(&ScanOptions::new(
            vec![
                Root { label: "Filmovi".to_string(), path: films.clone(), kind: RootKind::Video },
                Root { label: "Muzika".to_string(), path: music.clone(), kind: RootKind::Video },
            ],
            vec!["mkv".to_string()],
        ));
        adopt_catalog(&store, &mut both);
        let with_both = store.item_count().unwrap();
        assert!(with_both >= 4, "dvije mape + dva filma, a ima {with_both}");

        let mut only_films = scan(&ScanOptions::new(roots(films), vec!["mkv".to_string()]));
        let summary = adopt_catalog(&store, &mut only_films);
        assert!(summary.removed >= 2, "stara mapa i njezin film moraju otići: {summary:?}");
        assert!(store.item_count().unwrap() < with_both, "baza mora biti manja nakon izbacivanja mape");
        let paths: Vec<String> = store.ids_by_path().unwrap().into_iter().map(|(path, _)| path).collect();
        assert!(!paths.iter().any(|path| path.contains("Muzika")), "duh Muzike: {paths:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn series_metadata_lands_in_the_database() {
        let dir = temp_dir("series");
        let store = Store::open_memory().expect("baza");
        let mut catalog = catalog_for(&dir);
        adopt_catalog(&store, &mut catalog);

        let episodes = super::items::by_kind(&store, "video", 50).unwrap();
        // Epizoda se u bazi traži po seriji (naslov je sada čitljiv: `S01E03`), a serija
        // dolazi iz imena datoteke — ne iz naslova za prikaz.
        let episode = episodes
            .iter()
            .find(|item| item.series.as_deref() == Some("Zlo"))
            .expect("epizoda sa serijom iz imena datoteke");
        assert_eq!(episode.title, "S01E03", "u bazi je čitljiv naslov");
        assert_eq!(
            (episode.series.as_deref(), episode.season, episode.episode),
            (Some("Zlo"), Some(1), Some(3))
        );
        assert_eq!(super::items::series_list(&store).unwrap(), vec![("Zlo".to_string(), 1)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn configured_root_missing_from_scan_keeps_its_rows() {
        // Odmontiran disk: sken ne vidi root, ali root je u configu — id-evi i pozicije moraju preživeti.
        let dir = temp_dir("keep");
        let store = Store::open_memory().expect("baza");
        let mut catalog = catalog_for(&dir);
        adopt_catalog_with(&store, &mut catalog, std::slice::from_ref(&dir));
        let film_path = dir.join("Test Film (2026).mkv");
        let film_id = store.item_id(&film_path).unwrap().expect("id");
        crate::store::play_state::set(&store, "tv", film_id, 60_000, Some(100_000), Store::now()).unwrap();
        let before = store.item_count().unwrap();

        // Sken bez te mape (kao da je disk odmontiran), ali mapa je i dalje u configu.
        let mut prazan = Catalog::default();
        let summary = adopt_catalog_with(&store, &mut prazan, std::slice::from_ref(&dir));
        assert_eq!(summary.removed, 0);
        assert_eq!(store.item_count().unwrap(), before, "redovi mape u configu ostaju");
        assert_eq!(store.item_id(&film_path).unwrap(), Some(film_id));
        assert_eq!(
            crate::store::play_state::get(&store, "tv", film_id).unwrap().unwrap().position_ms,
            60_000
        );

        // Ista mapa izbacena iz configa (u configu je samo druga mapa) — tada se brise.
        let drugi = temp_dir("keep-drugi");
        let configured = vec![drugi.clone()];
        let mut novi = catalog_for(&drugi);
        let summary = adopt_catalog_with(&store, &mut novi, &configured);
        assert!(summary.removed > 0, "stara mapa van configa se brise: {summary:?}");
        assert_eq!(store.item_id(&film_path).unwrap(), None);

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&drugi);
    }
}
