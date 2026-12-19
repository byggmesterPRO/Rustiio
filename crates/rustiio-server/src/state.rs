//! Dijeljeno stanje servera.

use std::collections::HashSet;
// Za kratke, sinkrone sekcije (jezik sučelja) — tokijev RwLock traži `.await`.
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock as SyncRwLock};
use std::time::{Duration, Instant};

use rustiio_core::DeviceIdentity;
use rustiio_core::config::Config;
use rustiio_library::metadata::Enricher;
use rustiio_library::store::items;
use rustiio_library::{Catalog, DurationProbe, MediaProbe, NodeKind, ScanOptions, Store, scan};
use rustiio_profiles::capture::DeviceRecord;
use rustiio_profiles::{Capture, ProfileSet};
use rustiio_transcode::{HwSupport, SessionManager, detect_hw};
use rustiio_upnp::DeviceMeta;
use tokio::sync::RwLock;
use tracing::{info, warn};

use crate::gena;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub identity: DeviceIdentity,
    /// `http://10.0.0.10:8200` — osnova svih URL-ova u DIDL-u.
    pub base_url: Arc<String>,
    pub scan_options: Arc<ScanOptions>,
    pub catalog: Arc<RwLock<Catalog>>,
    /// Lijeno trajanje (ffprobe) — treba samo za `TimeSeekRange`.
    pub duration_probe: Arc<DurationProbe>,
    /// Metapodaci (kodek, rezolucija, kanali) — treba decision engineu.
    pub media_probe: Arc<MediaProbe>,
    /// Aktivne GENA pretplate (TV-i koji cekaju evente).
    pub gena: Arc<gena::Registry>,
    /// Profili uredjaja (ugradjeni + korisnicki iz `<config_dir>/profiles`).
    pub profiles: Arc<RwLock<ProfileSet>>,
    /// Zapisi stvarnih uredjaja (User-Agent, DLNA zaglavlja) — osnova za nove profile.
    pub capture: Arc<Capture>,
    /// Transcode sesije (ffmpeg) s limitom paralelnih.
    pub sessions: Arc<SessionManager>,
    /// SQLite indeks: stabilni id-evi, pretraga (FTS), watch-state.
    pub store: Arc<Store>,
    /// Dohvat postera (TMDB / Wikipedia / TVmaze / Cover Art) — jedan agent i jedan kes.
    pub enricher: Arc<Enricher>,
    /// Putanja `config.toml` (web sučelje ga čita i piše).
    pub config_path: Arc<PathBuf>,
    /// Jezik sučelja **u radu**. `ui.*` se primjenjuje bez restarta, pa ovo mora
    /// živjeti odvojeno od `config` (koji je `Arc` i ne mijenja se u hodu).
    /// Bez toga `/api/status` vraća stari jezik i sučelje se pri osvježavanju vrati na njega.
    pub ui_language: Arc<SyncRwLock<String>>,
    /// Config **kakav je bio na disku pri dizanju procesa**, prije nego su
    /// priloženi alati razriješeni u prave putanje (`resolve_tools`). Po njemu
    /// `/api/settings` računa „čeka restart" — inače razriješeni `/usr/local/bin/ffmpeg`
    /// u radu vječno izgleda kao promjena koju je korisnik napravio.
    pub boot_config: Arc<Config>,

    /// Mapa s korisnickim profilima.
    profiles_dir: Arc<PathBuf>,
    /// Prolaz dohvata postera upravo radi (sprijeci da se dva skena zalepe na isti posao).
    poster_pass: Arc<AtomicBool>,
    /// Isto za sličice epizoda.
    still_pass: Arc<AtomicBool>,
    /// Isto za ffprobe prolaz nad novim datotekama.
    probe_pass: Arc<AtomicBool>,
    /// Jedan sken u isto vrijeme: auto-sken, watcher, `/api/rescan` i prepare worker
    /// inace mogu da krenu paralelno i gaze isti katalog/bazu.
    scan_lock: Arc<tokio::sync::Mutex<()>>,
    /// Dopuna metapodataka (dubina boje, jezici titlova) — jedan prolaz u isto vreme.
    backfill_pass: Arc<AtomicBool>,
    started: Instant,
}

impl AppState {
    /// Jezik sučelja u radu (čita ga `/api/status`, a PUT ga mijenja bez restarta).
    pub fn ui_language(&self) -> String {
        self.ui_language
            .read()
            .map(|language| language.clone())
            .unwrap_or_else(|_| self.config.ui.language.clone())
    }

    /// Primijeni `ui.*` bez restarta — zove `PUT /api/settings` nakon spremanja.
    pub fn set_ui_language(&self, language: &str) {
        if let Ok(mut current) = self.ui_language.write() {
            *current = language.to_string();
        }
    }

    /// Isti kao [`AppState::new`], ali s izricitom mapom profila.
    pub fn with_profiles_dir(mut self, dir: PathBuf) -> Self {
        self.profiles_dir = Arc::new(dir);
        self
    }

    /// Config s diska kakav je bio **pri dizanju** (prije razrješavanja alata) —
    /// osnova za „čeka restart" u sučelju.
    pub fn with_boot_config(mut self, config: Config) -> Self {
        self.boot_config = Arc::new(config);
        self
    }

    /// Putanja configa — treba je web sučelje (`/api/settings`).
    pub fn with_config_path(mut self, path: PathBuf) -> Self {
        self.config_path = Arc::new(path);
        self
    }

    /// Poster helper (kljucevi iz okoline, kes u `<config_dir>/art`).
    pub fn with_enricher(mut self, enricher: Enricher) -> Self {
        self.enricher = Arc::new(enricher);
        self
    }

    /// Zamijeni bazu u memoriji pravom (datoteka) i uskladi id-eve kataloga.
    pub fn with_store(mut self, store: Store) -> Self {
        self.store = Arc::new(store);
        let configured: Vec<std::path::PathBuf> =
            self.config.library.roots.iter().map(|root| root.path.clone()).collect();
        if let Ok(mut catalog) = self.catalog.try_write() {
            let summary = crate::library::sync_catalog(&self.store, &mut catalog, &configured);
            info!(roots = summary.roots, remapped = summary.remapped, "katalog prebacen na id-eve iz baze");
        }
        // Uređaji se pamte u bazi, ali se ovdje (gdje je prava baza, ne ona u
        // memoriji iz `new`) učitavaju u živi registar — stranica Uređaji tako
        // poslije restarta pokazuje iste TV-e, a ne prazan popis.
        match rustiio_library::store::devices::all(&self.store) {
            Ok(zapisi) => {
                let broj = zapisi.len();
                self.capture.seed(zapisi.into_iter().map(uredjaj_iz_baze).collect());
                info!(broj, "uredjaji ucitani iz baze");
            }
            Err(error) => warn!(%error, "ne mogu ucitati uredjaje iz baze"),
        }
        self
    }

    pub fn new(
        config: Arc<Config>,
        identity: DeviceIdentity,
        base_url: String,
        catalog: Catalog,
        scan_options: ScanOptions,
        profiles: ProfileSet,
    ) -> Self {
        // Baza u memoriji dok `with_store` ne preda pravu datoteku. Id-evi se
        // dodjeljuju odmah (isti kod kao za datoteku) da `/api/search` radi i bez nje.
        let store = Arc::new(Store::open_memory().expect("SQLite u memoriji"));
        // Dohvat postera: obitelj adresa iz configa (kucne mreze cesto imaju polomljen IPv6).
        let enricher = Enricher::from_env(PathBuf::from("art"), &config.network.ip_family);
        let mut catalog = catalog;
        let configured: Vec<std::path::PathBuf> =
            config.library.roots.iter().map(|root| root.path.clone()).collect();
        crate::library::sync_catalog(&store, &mut catalog, &configured);

        let duration_probe = Arc::new(DurationProbe::new(
            config.transcode.ffprobe_path.clone(),
            config.transcode.probe_duration,
        ));
        let media_probe = Arc::new(MediaProbe::new(
            config.transcode.ffprobe_path.clone(),
            config.transcode.probe_duration || config.transcode.enabled,
        ));
        // Detekcija HW ubrzanja je testno enkodiranje — samo ako transcode radi.
        let mut hw = if config.transcode.enabled {
            detect_hw(&config.transcode.ffmpeg_path, &config.transcode.hw_accel)
        } else {
            HwSupport::software()
        };
        // Odabir iz configa (enkoder, niti, HW dekodiranje) upisujemo u detekciju —
        // odluka o transcodeu i ffmpeg zastavice čitaju odatle.
        hw.apply_tuning(&rustiio_transcode::Tuning {
            encoder: Some(config.transcode.encoder.clone()),
            threads: config.transcode.threads,
            hardware_decode: config.transcode.hardware_decode,
        });
        if config.transcode.enabled {
            info!(
                hw = %hw.summary(),
                encoders = ?hw.available.iter().map(|hw| hw.name()).collect::<Vec<_>>(),
                izabran = hw.encoder.as_deref().unwrap_or("auto"),
                niti = hw.threads,
                hw_dekodiranje = hw.hardware_decode,
                "transcode pripremljen"
            );
        }
        let sessions = Arc::new(SessionManager::new(
            config.transcode.ffmpeg_path.clone(),
            hw,
            config.transcode.max_concurrent,
        ));

        Self {
            ui_language: Arc::new(SyncRwLock::new(config.ui.language.clone())),
            boot_config: Arc::clone(&config),
            config,
            identity,
            base_url: Arc::new(base_url),
            scan_options: Arc::new(scan_options),
            catalog: Arc::new(RwLock::new(catalog)),
            duration_probe,
            media_probe,
            gena: Arc::new(gena::Registry::new()),
            profiles: Arc::new(RwLock::new(profiles)),
            capture: Arc::new(Capture::new()),
            sessions,
            store,
            enricher: Arc::new(enricher),
            config_path: Arc::new(PathBuf::new()),
            profiles_dir: Arc::new(PathBuf::from("profiles")),
            poster_pass: Arc::new(AtomicBool::new(false)),
            still_pass: Arc::new(AtomicBool::new(false)),
            probe_pass: Arc::new(AtomicBool::new(false)),
            scan_lock: Arc::new(tokio::sync::Mutex::new(())),
            backfill_pass: Arc::new(AtomicBool::new(false)),
            started: Instant::now(),
        }
    }

    pub fn device_meta(&self) -> DeviceMeta {
        DeviceMeta {
            udn: self.identity.udn.clone(),
            friendly_name: self.identity.friendly_name.clone(),
            manufacturer: self.identity.manufacturer.clone(),
            model_name: self.identity.model_name.clone(),
            model_number: self.identity.model_number.clone(),
            model_description: "Rustiio DLNA/UPnP media server".to_string(),
            serial_number: self.identity.serial_number.clone(),
            base_url: self.base_url.as_ref().clone(),
        }
    }

    pub fn uptime_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    pub fn update_id(&self) -> u32 {
        self.catalog.try_read().map(|catalog| catalog.update_id).unwrap_or(0)
    }

    /// Ponovno skeniraj mape i zamijeni katalog (REST: `POST /api/rescan`).
    ///
    /// Nakon skena salje evente pretplacenim uredjajima — inace TV drzi stari popis.
    pub async fn rescan(&self) -> usize {
        // Sken je blokirajuc (obilazak diska), pa ide u `spawn_blocking`, i to jedan
        // po jedan — paralelni skenovi bi gaze isti katalog i bazu.
        let _guard = self.scan_lock.lock().await;
        let options = Arc::clone(&self.scan_options);
        let mut fresh = tokio::task::spawn_blocking(move || scan(&options)).await.unwrap_or_default();
        let configured: Vec<std::path::PathBuf> =
            self.config.library.roots.iter().map(|root| root.path.clone()).collect();
        let summary = crate::library::sync_catalog(&self.store, &mut fresh, &configured);
        let count = fresh.len();
        // `updated` sada broji samo stvarne promjene (usporedba redaka u `items::sync`).
        let changed = summary.added + summary.updated + summary.removed > 0;
        let update_id = {
            let mut catalog = self.catalog.write().await;
            // Bez promjene se `update_id` NE dize — inace auto-sken svakih 15 min
            // posalje uredjajima event da se knjiznica promijenila, a neki playeri
            // na to prekinu reprodukciju.
            let next_update_id = if changed {
                catalog.update_id.wrapping_add(1).max(fresh.update_id)
            } else {
                catalog.update_id.max(fresh.update_id)
            };
            *catalog = fresh;
            catalog.update_id = next_update_id;
            next_update_id
        };
        info!(
            added = summary.added,
            updated = summary.updated,
            removed = summary.removed,
            promjena = changed,
            "sken upisan u bazu"
        );
        if !changed {
            return count;
        }
        // Kesevima se vjeruje dok se datoteke ne promijene — ciscenje na svakom
        // skenu tjeralo je ffprobe da radi iznova pri svakoj reprodukciji.
        self.duration_probe.clear();
        self.media_probe.clear();
        self.warm_probe_from_db();
        self.notify_all(update_id).await;
        // Novi filmovi/serije nemaju poster dok neki prolaz ne prođe — a prolaz je
        // dosad radio samo pri dizanju, pa je sve dodano u radu ostajalo bez slike.
        if summary.added > 0 {
            self.spawn_missing_posters();
            self.spawn_missing_probes();
        }
        // Prolaz i sam ne ponavlja objekte koje je propustio (slika je uz datoteku
        // došla poslije skena), pa ga auto-sken ponovno zakuca dok nešto čeka.
        self.spawn_pending_art();
        count
    }

    /// ffprobe za nove datoteke, u pozadini — bez toga nemaju trajanje (TV ne moze
    /// premotavati) ni metapodatke, pa ih svaka reprodukcija mjeri iznova.
    pub fn spawn_missing_probes(&self) {
        if !self.config.transcode.enabled {
            return;
        }
        if self.probe_pass.swap(true, Ordering::SeqCst) {
            return;
        }
        let worker = self.clone();
        tokio::spawn(async move {
            let probed = worker.warm_media_cache(500).await;
            worker.probe_pass.store(false, Ordering::SeqCst);
            if probed > 0 {
                info!(probed, "metapodaci za nove objekte pripremljeni");
            }
        });
    }

    /// Prolaz dohvata postera za objekte bez slike, u pozadini i samo jedan u isti mah.
    ///
    /// Zove se nakon skena koji je našao nove datoteke i pri dizanju servera.
    /// `mark_missing` je namjerno `false` — offline pokretanje ne smije trajno
    /// zapisati „nema ga" (to smije samo `/api/posters/refresh`).
    pub fn spawn_missing_posters(&self) {
        if !self.config.library.posters {
            return;
        }
        if self.poster_pass.swap(true, Ordering::SeqCst) {
            info!("prolaz postera vec radi — preskacem");
            return;
        }
        let worker = self.clone();
        tokio::spawn(async move {
            let state = worker.clone();
            let processed = tokio::task::spawn_blocking(move || enrich_posters(&state, 25, false, 200))
                .await
                .unwrap_or(0);
            worker.poster_pass.store(false, Ordering::SeqCst);
            if processed > 0 {
                info!(processed, "posteri za nove objekte dohvaceni");
            }
        });
    }

    /// Sličice epizoda: kadar za svaku epizodu koja ga još nema, u pozadini.
    ///
    /// Odvojeno od postera namjerno: plakat serijala (`items.poster`) i kadar
    /// epizode (`items.still`) su dvije slike s dva različita pravila.
    pub fn spawn_missing_stills(&self) {
        if !self.config.library.posters {
            return;
        }
        if self.still_pass.swap(true, Ordering::SeqCst) {
            info!("prolaz slicica vec radi — preskacem");
            return;
        }
        let worker = self.clone();
        tokio::spawn(async move {
            let state = worker.clone();
            let processed =
                tokio::task::spawn_blocking(move || enrich_stills(&state, 25, 200)).await.unwrap_or(0);
            worker.still_pass.store(false, Ordering::SeqCst);
            if processed > 0 {
                info!(processed, "slicice epizoda dohvacene");
            }
        });
    }

    /// Prolaz postera/sličica **samo ako nešto stvarno čeka** sliku.
    ///
    /// Prolaz se sam ne vraća na objekte koje je jednom propustio (sken je vidio
    /// datoteku prije nego je uz nju stigla slika), pa je auto-sken taj koji
    /// ponovno zakuca — inače novi film ostane bez plakata zauvijek.
    pub fn spawn_pending_art(&self) {
        let posters = items::poster_stats(&self.store).map(|stats| stats.pending).unwrap_or(0);
        if posters > 0 {
            self.spawn_missing_posters();
        }
        let stills = items::stills_pending(&self.store).unwrap_or(0);
        if stills > 0 {
            self.spawn_missing_stills();
        }
    }

    /// Napuni `MediaProbe` cache iz baze (nakon restarta nema ponovnog ffprobe-a).
    pub fn warm_probe_from_db(&self) -> usize {
        let count = crate::library::warm_probe_cache(&self.store, &self.media_probe);

        // Zapisi iz starijih shema nemaju dubinu boje; dopuni je u pozadini da
        // prvi TV koji naleti na 10-bit fajl ne dobije original koji ne otvara.
        // Jedan takav prolaz u isto vrijeme (rescan ga zove svaki put kad se nesto promijeni).
        if !self.backfill_pass.swap(true, Ordering::SeqCst) {
            let store = Arc::clone(&self.store);
            let probe = Arc::clone(&self.media_probe);
            let ffmpeg = self.sessions.ffmpeg_path().to_string();
            let state = self.clone();
            std::thread::spawn(move || {
                let updated = crate::library::backfill_bit_depth(&store, &probe, &ffmpeg);
                state.backfill_pass.store(false, Ordering::SeqCst);
                if updated > 0 {
                    info!(count = updated, "dopunjeni metapodaci (dubina boje, jezici titlova)");
                }
            });
        }

        count
    }

    /// Ponovno ucitaj profile s diska (REST: `POST /api/profiles/reload`).
    pub async fn reload_profiles(&self) -> usize {
        let mut fresh = rustiio_profiles::builtin::load();
        let dir = self.profiles_dir();
        let loaded = fresh.load_dir(&dir);
        if !loaded.is_empty() {
            info!(count = loaded.len(), dir = %dir.display(), "korisnicki profili ucitani");
        }
        let mut profiles = self.profiles.write().await;
        *profiles = fresh;
        profiles.all().len()
    }

    /// Mapa s korisnickim profilima (`<config_dir>/profiles` ako nije zadano).
    pub fn profiles_dir(&self) -> PathBuf {
        self.profiles_dir.as_ref().clone()
    }

    /// Posalji evente svim pretplatama (ContentDirectory + ConnectionManager).
    pub async fn notify_all(&self, update_id: u32) -> usize {
        let bodies = [
            (gena::CONTENT_DIRECTORY, gena::content_directory_body(update_id)),
            (
                gena::CONNECTION_MANAGER,
                gena::connection_manager_body(
                    &rustiio_upnp::protocol::source_protocol_info(&self.config.library.video_extensions),
                    "",
                ),
            ),
        ];

        let mut delivered = 0;
        for (service, body) in bodies {
            let subscriptions = self.gena.list(service);
            // Paralelno: mrtva pretplata sa 5 s timeoutom inace blokira sve ostale
            // i citav rescan (TV-i cekaju event).
            let mut set = tokio::task::JoinSet::new();
            for subscription in subscriptions {
                let body = body.clone();
                set.spawn(async move {
                    let ok = gena::send_notify(&subscription, &body, Duration::from_secs(5)).await;
                    (subscription.sid, ok)
                });
            }
            while let Some(rezultat) = set.join_next().await {
                let Ok((sid, ok)) = rezultat else { continue };
                if ok {
                    self.gena.bump_seq(&sid);
                    delivered += 1;
                } else {
                    warn!(sid = %sid, "pretplata nedostupna — brisem je");
                    self.gena.unsubscribe(&sid);
                }
            }
        }
        self.gena.purge_expired();
        delivered
    }

    /// Ucitaj metapodatke za fajlove koji jos nisu u cacheu (pozadinski "warm up").
    ///
    /// Bez ovoga bi prvi Browse s transcodeom cekao ffprobe za svaki fajl; s ovim se
    /// cache puni nakon skena, pa je odluka trenutna.
    pub async fn warm_media_cache(&self, limit: usize) -> usize {
        if !self.config.transcode.enabled {
            return 0;
        }
        let paths: Vec<PathBuf> = {
            let catalog = self.catalog.read().await;
            let mut seen = HashSet::new();
            catalog
                .of_kinds(&[NodeKind::Video, NodeKind::Audio])
                .into_iter()
                .filter(|node| !self.media_probe.is_known(&node.path))
                .filter(|node| seen.insert(node.path.clone()))
                .map(|node| node.path)
                .take(limit)
                .collect()
        };
        let pending = paths.len();
        for chunk in paths.chunks(4) {
            let mut set = tokio::task::JoinSet::new();
            for path in chunk {
                let probe = self.media_probe.clone();
                let store = self.store.clone();
                let path = path.clone();
                set.spawn_blocking(move || {
                    probe.probe(&path);
                    // Metapodatke odmah zapisi u bazu: sljedeci start ih ne mjeri ponovno.
                    if let Some(info) = probe.get(&path)
                        && let Ok(Some(item_id)) = store.item_id(&path)
                    {
                        let _ =
                            rustiio_library::store::items::update_media(&store, item_id, &info, Store::now());
                    }
                });
            }
            while set.join_next().await.is_some() {}
        }
        pending
    }
}

/// Pozadinski prolaz obogacivanja (poster za videe koji ga nemaju).
///
/// Logika je u biblioteci (`metadata::enrich`) — dijeli je CLI `rustiio posters`.
/// Vraca broj obradenih objekata.
/// Ponovno dohvati postere serijala: prvo obriše stare (i keširane slike), pa
/// prođe biblioteku — svaka epizoda dobije sliku svog serijala.
pub fn refresh_posters(state: &AppState, batch: usize, max_batches: usize) -> usize {
    match rustiio_library::metadata::forget_video_posters(&state.store, &state.enricher) {
        Ok(broj) => info!(broj, "posteri serijala obrisani — dohvacamo iznova po imenu serijala"),
        Err(error) => warn!(%error, "brisanje postera serijala nije uspjelo"),
    }
    enrich_posters(state, batch, true, max_batches)
}

/// Zapamćeni uređaj → živi zapis (zaglavlja su u bazi JSON).
fn uredjaj_iz_baze(zapis: rustiio_library::store::devices::StoredDevice) -> DeviceRecord {
    let headers: std::collections::BTreeMap<String, String> =
        serde_json::from_str(&zapis.headers).unwrap_or_default();
    DeviceRecord {
        key: zapis.key,
        ip: zapis.ip,
        user_agent: zapis.user_agent,
        friendly_name: zapis.friendly_name,
        profile_id: zapis.profile_id,
        first_seen: zapis.first_seen,
        last_seen: zapis.last_seen,
        requests: zapis.requests,
        // Popis puštenih objekata je živi podatak; u bazi je samo brojka.
        streams: Vec::new(),
        headers,
    }
}

/// Živi zapis → red u bazi.
pub fn uredjaj_u_bazu(record: &DeviceRecord) -> rustiio_library::store::devices::StoredDevice {
    rustiio_library::store::devices::StoredDevice {
        key: record.key.clone(),
        ip: record.ip.clone(),
        user_agent: record.user_agent.clone(),
        friendly_name: record.friendly_name.clone(),
        profile_id: record.profile_id.clone(),
        // Izbor korisnika se ne dira pri svakom zahtjevu — samo `set_profile_choice`.
        profile_choice: String::new(),
        first_seen: record.first_seen,
        last_seen: record.last_seen,
        requests: record.requests,
        streams: record.streams.len() as u64,
        headers: serde_json::to_string(&record.headers).unwrap_or_else(|_| "{}".to_string()),
    }
}

pub fn enrich_posters(state: &AppState, batch: usize, mark_missing: bool, max_batches: usize) -> usize {
    match rustiio_library::metadata::run_until_done(
        &state.store,
        &state.enricher,
        batch,
        mark_missing,
        max_batches,
    ) {
        Ok(summary) => {
            if summary.processed > 0 {
                info!(
                    processed = summary.processed,
                    found = summary.found,
                    missing = summary.missing,
                    "prolaz postera gotov"
                );
            }
            summary.processed
        }
        Err(error) => {
            warn!(%error, "prolaz postera nije uspio");
            0
        }
    }
}

/// Sličice epizoda (kadar po epizodi) — isti obrazac kao `enrich_posters`.
pub fn enrich_stills(state: &AppState, batch: usize, max_batches: usize) -> usize {
    match rustiio_library::metadata::stills_until_done(&state.store, &state.enricher, batch, max_batches) {
        Ok(summary) => {
            if summary.processed > 0 {
                info!(
                    processed = summary.processed,
                    found = summary.found,
                    missing = summary.missing,
                    "prolaz slicica gotov"
                );
            }
            summary.processed
        }
        Err(error) => {
            warn!(%error, "prolaz slicica nije uspio");
            0
        }
    }
}

/// Auto-sken u pozadini: knjiznica se sama osvjezi (novi film ne ceka rucni klik).
///
/// Interval je `library.auto_scan_minutes` (`None` = 15 minuta, `0` = iskljuceno).
pub fn start_auto_scan(state: &AppState) {
    let minuta = state.config.library.auto_scan_minutes.unwrap_or(15);
    if minuta == 0 {
        info!("auto-sken iskljucen (library.auto_scan_minutes = 0)");
        return;
    }
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        warn!("auto-sken nije pokrenut (nema tokio konteksta)");
        return;
    };
    let state = state.clone();
    handle.spawn(async move {
        let period = std::time::Duration::from_secs(minuta * 60);
        loop {
            tokio::time::sleep(period).await;
            let count = state.rescan().await;
            info!(count, minuta, "auto-sken gotov");
        }
    });
    info!(minuta, "auto-sken pokrenut");
}
