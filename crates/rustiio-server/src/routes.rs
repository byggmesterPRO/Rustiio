//! HTTP rute: UPnP (device.xml, SCPD, control, eventing) + mediji + REST API.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post, put};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio_util::io::ReaderStream;
use tower_http::trace::TraceLayer;
use tracing::{debug, info, warn};

use rustiio_cds::{BrowseOptions, BrowseRequest, MAX_RESULTS, browse, sort_capabilities};

/// Veličina sličice za pločicu na televizoru (`DLNA.ORG_PN=JPEG_TN`).
const DLNA_THUMB: u32 = 160;
use rustiio_core::{SERVICE_CONNECTION_MANAGER, SERVICE_CONTENT_DIRECTORY};
use rustiio_profiles::{DeviceIdentity as DeviceKey, Profile};
use rustiio_transcode::{PlaybackMode, StartRequest};
use rustiio_upnp::protocol;
use rustiio_upnp::{device_description, escape, scpd, soap};

use crate::gena;
use crate::playback::PlaybackEngine;
use crate::state::AppState;

const XML_CONTENT_TYPE: &str = "text/xml; charset=\"utf-8\"";

/// Sastavi router (bez bindanja — to radi `apps/rustiio`).
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(health))
        .route("/rootDesc.xml", get(root_desc))
        .route("/ContentDirectory/scpd.xml", get(content_directory_scpd))
        .route("/ConnectionManager/scpd.xml", get(connection_manager_scpd))
        .route("/ContentDirectory/control", post(content_directory_control))
        .route("/ConnectionManager/control", post(connection_manager_control))
        .route("/ContentDirectory/event", any(content_directory_event))
        .route("/ConnectionManager/event", any(connection_manager_event))
        .route("/res/{id}", get(media_by_id))
        .route("/res/{id}/{filename}", get(media_by_name))
        .route("/sub/{id}/{filename}", get(subtitle_by_name))
        // Transcode/remux: isti objekt, ali kroz ffmpeg (profil uredjaja je odlucio).
        .route("/tr/{id}", get(transcode_by_id))
        .route("/tr/{id}/{filename}", get(transcode_by_name))
        .route("/api/status", get(api_status))
        .route("/api/rescan", post(api_rescan))
        .route("/api/devices", get(api_devices))
        .route("/api/profiles", get(api_profiles).post(api_profile_create))
        .route("/api/profiles/reload", post(api_profiles_reload))
        .route("/api/profiles/{id}", put(api_profile_save))
        .route("/api/profiles/{id}/reset", post(api_profile_reset))
        .route("/api/profiles/{id}/delete", post(api_profile_delete))
        .route("/api/device-profile", put(api_device_profile))
        // Ključ uređaja nosi „/“ i razmake (`ua:VLC/3.0.23 LibVLC/3.0.23`), pa ne
        // može u putanju — ide u tijelu, kao i kod izbora profila.
        .route("/api/device-delete", post(api_device_delete))
        .route("/api/profile/{key}", get(api_profile_for_device).post(crate::api::profiles::save))
        .route("/api/streams", get(api_streams))
        .route("/api/search", get(api_search))
        .route("/api/library", get(api_library))
        .route("/api/continue", get(api_continue))
        .route("/api/playstate/{id}", get(api_playstate).put(api_set_playstate).delete(api_clear_playstate))
        .route("/api/decision/{id}", get(api_decision))
        .route("/art/{id}", get(api_art))
        .route("/still/{id}", get(api_still))
        .route("/folderart/{id}", get(api_folder_art))
        .route("/collage/{id}", get(api_collage))
        .route("/api/folderart/{id}", post(api_folder_art_post))
        .route("/api/posters", get(api_posters))
        .route("/api/posters/refresh", post(api_posters_refresh))
        .route("/api/metadata/refresh", post(api_metadata_refresh))
        .merge(crate::api::browse::routes())
        .merge(crate::api::fs::routes())
        .merge(crate::api::stats::routes())
        .merge(crate::api::hardware::routes())
        .merge(crate::api::logs::routes())
        .merge(crate::api::settings::routes())
        .merge(crate::api::transcode::routes())
        .merge(crate::api::prepare::routes())
        .merge(crate::assets::routes())
        .with_state(state)
        .layer(TraceLayer::new_for_http())
}

// ---------------------------------------------------------------- UPnP osnova

async fn root_desc(State(state): State<AppState>) -> Response {
    xml_response(device_description(&state.device_meta()))
}

async fn content_directory_scpd() -> Response {
    static_response(scpd::CONTENT_DIRECTORY_SCPD)
}

async fn connection_manager_scpd() -> Response {
    static_response(scpd::CONNECTION_MANAGER_SCPD)
}

// -------------------------------------------------------------- GENA / eventing

async fn content_directory_event(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    eventing(state, gena::CONTENT_DIRECTORY, method, headers).await
}

async fn connection_manager_event(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    eventing(state, gena::CONNECTION_MANAGER, method, headers).await
}

/// `SUBSCRIBE` (nova pretplata ili obnova), `UNSUBSCRIBE`, sve ostalo 405.
async fn eventing(state: AppState, service: &str, method: Method, headers: HeaderMap) -> Response {
    match method.as_str() {
        "SUBSCRIBE" => subscribe(state, service, headers).await,
        "UNSUBSCRIBE" => {
            let Some(sid) = header_str(&headers, "sid") else {
                return precondition_failed("UNSUBSCRIBE bez SID-a");
            };
            if state.gena.unsubscribe(&sid) {
                debug!(service = %service, sid = %sid, "pretplata ukinuta");
                empty_ok()
            } else {
                precondition_failed("nepoznat SID")
            }
        }
        other => {
            warn!(service = %service, method = %other, "nepodrzana metoda na eventing ruti");
            method_not_allowed()
        }
    }
}

async fn subscribe(state: AppState, service: &str, headers: HeaderMap) -> Response {
    let sid = header_str(&headers, "sid");
    let callback = header_str(&headers, "callback");
    let notification_type = header_str(&headers, "nt");
    let timeout = header_str(&headers, "timeout");

    // Obnova postojece pretplate (TV salje samo SID).
    let Some(callback) = callback else {
        let Some(sid) = sid else {
            return precondition_failed("SUBSCRIBE bez CALLBACK i bez SID-a");
        };
        return match state.gena.renew(&sid) {
            Some(_) => {
                debug!(service = %service, sid = %sid, "pretplata obnovljena");
                event_ok(&sid, &gena::timeout_header(timeout.as_deref()))
            }
            None => precondition_failed("nepoznat SID"),
        };
    };

    if sid.is_some() {
        return precondition_failed("SUBSCRIBE ne smije imati i SID i CALLBACK");
    }
    if !notification_type.map(|value| value.eq_ignore_ascii_case("upnp:event")).unwrap_or(false) {
        return precondition_failed("fali NT: upnp:event");
    }
    let mut callbacks = gena::parse_callbacks(&callback);
    if callbacks.is_empty() {
        return precondition_failed("CALLBACK nije valjan URL");
    }
    callbacks.truncate(gena::MAX_CALLBACKS);
    if state.gena.len() >= gena::MAX_SUBSCRIPTIONS {
        return precondition_failed("previse aktivnih pretplata");
    }

    let subscription = state.gena.subscribe(service, callbacks);
    debug!(service = %service, sid = %subscription.sid, "nova pretplata");

    // Inicijalni NOTIFY (SEQ 0) — TV tako odmah dobije pocetno stanje varijabli.
    let body = event_body(&state, service);
    let registry = state.gena.clone();
    let pending = subscription.clone();
    tokio::spawn(async move {
        if gena::send_notify(&pending, &body, Duration::from_secs(5)).await {
            registry.bump_seq(&pending.sid);
        } else {
            warn!(sid = %pending.sid, "inicijalni NOTIFY nije prosao — pretplata ostaje na cekanju");
        }
    });

    event_ok(&subscription.sid, &gena::timeout_header(timeout.as_deref()))
}

fn event_body(state: &AppState, service: &str) -> String {
    match service {
        gena::CONNECTION_MANAGER => gena::connection_manager_body(
            &protocol::source_protocol_info(&state.config.library.video_extensions),
            "",
        ),
        _ => gena::content_directory_body(state.update_id()),
    }
}

// ------------------------------------------------------------ SOAP / control

async fn content_directory_control(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let action_header = header_str(&headers, "soapaction").unwrap_or_default();
    let Some(request) = soap::parse_action_header(&action_header) else {
        warn!(header = %action_header, "SOAP zahtjev bez valjanog SOAPACTION headera");
        return soap_fault_response(401, "Invalid Action");
    };
    let args = soap::parse_args(&String::from_utf8_lossy(&body));

    debug!(
        action = %request.action,
        device = %header_str(&headers, "user-agent").unwrap_or_else(|| "-".to_string()),
        "ContentDirectory akcija"
    );

    match request.action.as_str() {
        "Browse" => {
            let browse_request = BrowseRequest {
                object_id: arg(&args, "ObjectID").unwrap_or_else(|| "0".to_string()),
                browse_flag: arg(&args, "BrowseFlag").unwrap_or_default(),
                filter: arg(&args, "Filter").unwrap_or_else(|| "*".to_string()),
                starting_index: arg(&args, "StartingIndex").and_then(|v| v.parse().ok()).unwrap_or(0),
                requested_count: arg(&args, "RequestedCount").and_then(|v| v.parse().ok()).unwrap_or(0),
                sort_criteria: arg(&args, "SortCriteria").unwrap_or_default(),
            };
            let profile = profile_for(&state, &headers, Some(peer)).await;
            // Metapodaci prije ispisa: bez njih ne znamo treba li uredjaju transcode.
            prefetch_media(&state, &browse_request).await;

            let catalog = state.catalog.read().await;
            let engine = PlaybackEngine::new(
                &profile,
                state.sessions.hw(),
                &state.media_probe,
                state.config.transcode.enabled,
                state.config.transcode.what.clone(),
            );
            let art = crate::art::StoreArt::new(state.store.clone(), state.base_url.clone())
                .with_catalog(state.catalog.clone())
                .with_art_dir(state.enricher.art_dir().to_path_buf())
                .with_thumbnail();
            let ugradjeni = crate::library::EmbeddedSubtitles {
                catalog: std::sync::Arc::clone(&state.catalog),
                probe: std::sync::Arc::clone(&state.media_probe),
            };
            let options = BrowseOptions {
                base_url: &state.base_url,
                max_results: MAX_RESULTS,
                views: state.config.library.views,
                view_list: &state.config.library.view_list,
                language: &state.config.ui.language,
                recent_limit: state.config.library.recent_limit,
                playback: Some(&engine),
                art: Some(&art),
                subs: Some(&ugradjeni),
            };
            match browse(&catalog, &browse_request, &options) {
                Ok(outcome) => {
                    debug!(
                        object_id = %browse_request.object_id,
                        total = outcome.total,
                        returned = outcome.returned,
                        profile = %profile.id,
                        "Browse"
                    );
                    let inner = format!(
                        "      <Result>{}</Result>\n      <NumberReturned>{}</NumberReturned>\n      <TotalMatches>{}</TotalMatches>\n      <UpdateID>{}</UpdateID>",
                        escape(&outcome.didl),
                        outcome.returned,
                        outcome.total,
                        outcome.update_id
                    );
                    xml_response(soap::response(SERVICE_CONTENT_DIRECTORY, &request.action, &inner))
                }
                Err(err) => soap_fault_response(err.code(), &err.description()),
            }
        }
        // Prava pretraga nad FTS indeksom: TV-i šalju `dc:title contains "..."` kriterij.
        "Search" => {
            let search_request = rustiio_cds::SearchRequest {
                container_id: arg(&args, "ContainerID").unwrap_or_else(|| "0".to_string()),
                criteria: arg(&args, "SearchCriteria").unwrap_or_default(),
                filter: arg(&args, "Filter").unwrap_or_else(|| "*".to_string()),
                starting_index: arg(&args, "StartingIndex").and_then(|v| v.parse().ok()).unwrap_or(0),
                requested_count: arg(&args, "RequestedCount").and_then(|v| v.parse().ok()).unwrap_or(0),
                sort_criteria: arg(&args, "SortCriteria").unwrap_or_default(),
            };
            let profile = profile_for(&state, &headers, Some(peer)).await;
            // Search ne prolazi kroz `prefetch_media` (ono gleda decu jednog cvora), pa
            // metapodatke za kandidate pripremamo ovde — bez njih bi odluka bila "direct".
            if let Ok(redovi) = rustiio_cds::search_rows(&state.store, &search_request) {
                let putevi: Vec<PathBuf> = redovi
                    .into_iter()
                    .filter(|item| matches!(item.kind.as_str(), "video" | "audio"))
                    .map(|item| item.path)
                    .collect();
                prefetch_paths(&state, putevi).await;
            }
            let catalog = state.catalog.read().await;
            let engine = PlaybackEngine::new(
                &profile,
                state.sessions.hw(),
                &state.media_probe,
                state.config.transcode.enabled,
                state.config.transcode.what.clone(),
            );
            let art = crate::art::StoreArt::new(state.store.clone(), state.base_url.clone())
                .with_catalog(state.catalog.clone())
                .with_art_dir(state.enricher.art_dir().to_path_buf())
                .with_thumbnail();
            let ugradjeni = crate::library::EmbeddedSubtitles {
                catalog: std::sync::Arc::clone(&state.catalog),
                probe: std::sync::Arc::clone(&state.media_probe),
            };
            let options = BrowseOptions {
                base_url: &state.base_url,
                max_results: MAX_RESULTS,
                views: state.config.library.views,
                view_list: &state.config.library.view_list,
                language: &state.config.ui.language,
                recent_limit: state.config.library.recent_limit,
                playback: Some(&engine),
                art: Some(&art),
                subs: Some(&ugradjeni),
            };
            let criteria = rustiio_cds::parse_criteria(&search_request.criteria);
            // FTS upit nad lokalnim indeksom je sub-milisekundni; držimo ga u istoj dretvi
            // kao i Browse (katalog je pod read-lockom pa ga ne možemo poslati u spawn_blocking).
            let search_result =
                rustiio_cds::search_catalog(&state.store, &catalog, &search_request, &options);
            match search_result {
                Ok(outcome) => {
                    info!(
                        criteria = %search_request.criteria,
                        total = outcome.total,
                        returned = outcome.returned,
                        device = %header_str(&headers, "user-agent").unwrap_or_else(|| "-".to_string()),
                        "Search"
                    );
                    let inner = format!(
                        "      <Result>{}</Result>\n      <NumberReturned>{}</NumberReturned>\n      <TotalMatches>{}</TotalMatches>\n      <UpdateID>{}</UpdateID>",
                        escape(&outcome.didl),
                        outcome.returned,
                        outcome.total,
                        outcome.update_id
                    );
                    xml_response(soap::response(SERVICE_CONTENT_DIRECTORY, &request.action, &inner))
                }
                Err(err) => {
                    warn!(criteria = %criteria.phrases.join(" "), error = %err.description(), "Search nije uspio");
                    soap_fault_response(err.code(), &err.description())
                }
            }
        }
        "GetSortCapabilities" => xml_response(soap::response(
            SERVICE_CONTENT_DIRECTORY,
            &request.action,
            &format!("      <SortCaps>{}</SortCaps>", sort_capabilities()),
        )),
        "GetSearchCapabilities" => xml_response(soap::response(
            SERVICE_CONTENT_DIRECTORY,
            &request.action,
            &format!("      <SearchCaps>{}</SearchCaps>", rustiio_cds::SEARCH_CAPABILITIES),
        )),
        "GetSystemUpdateID" => {
            let catalog = state.catalog.read().await;
            xml_response(soap::response(
                SERVICE_CONTENT_DIRECTORY,
                &request.action,
                &format!("      <Id>{}</Id>", catalog.update_id),
            ))
        }
        other => {
            warn!(action = %other, "nepodrzana ContentDirectory akcija");
            soap_fault_response(401, "Invalid Action")
        }
    }
}

async fn connection_manager_control(
    State(state): State<AppState>,
    headers: HeaderMap,
    _body: Bytes,
) -> Response {
    let action_header = header_str(&headers, "soapaction").unwrap_or_default();
    let Some(request) = soap::parse_action_header(&action_header) else {
        return soap_fault_response(401, "Invalid Action");
    };

    match request.action.as_str() {
        "GetProtocolInfo" => {
            let source = protocol::source_protocol_info(&state.config.library.video_extensions);
            let inner = format!("      <Source>{}</Source>\n      <Sink></Sink>", escape(&source));
            xml_response(soap::response(SERVICE_CONNECTION_MANAGER, &request.action, &inner))
        }
        "GetCurrentConnectionIDs" => xml_response(soap::response(
            SERVICE_CONNECTION_MANAGER,
            &request.action,
            "      <ConnectionIDs>0</ConnectionIDs>",
        )),
        "GetCurrentConnectionInfo" => xml_response(soap::response(
            SERVICE_CONNECTION_MANAGER,
            &request.action,
            "      <RcSID>0</RcSID>\n      <AVTransportID>0</AVTransportID>\n      <ProtocolInfo></ProtocolInfo>\n      <PeerConnectionManager></PeerConnectionManager>\n      <PeerConnectionID>-1</PeerConnectionID>\n      <Direction>Output</Direction>\n      <Status>OK</Status>",
        )),
        other => {
            warn!(action = %other, "nepodrzana ConnectionManager akcija");
            soap_fault_response(401, "Invalid Action")
        }
    }
}

// -------------------------------------------------------------------- mediji

async fn media_by_id(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    method: Method,
) -> Response {
    serve_node(&state, &id, &headers, method == Method::HEAD).await
}

async fn media_by_name(
    State(state): State<AppState>,
    Path((id, _filename)): Path<(String, String)>,
    headers: HeaderMap,
    method: Method,
) -> Response {
    serve_node(&state, &id, &headers, method == Method::HEAD).await
}

async fn subtitle_by_name(
    State(state): State<AppState>,
    Path((id, filename)): Path<(String, String)>,
    headers: HeaderMap,
    method: Method,
) -> Response {
    // Trazimo stazu cije se posluzeno ime poklapa s trazenim (`Film.en.srt`,
    // `Lanterns.S01E06.hrv.srt`). Ugradjeni titl se izvuce iz kontejnera u SRT.
    let nadjeno = {
        let catalog = state.catalog.read().await;
        let cvor = catalog.get(&id).map(|node| (node.path.clone(), node.subtitles.clone()));
        cvor.and_then(|(video, vanjski)| {
            let stem = video.file_stem().map(|ime| ime.to_string_lossy().to_string()).unwrap_or_default();
            // Vanjski titlovi su u katalogu, ugradjeni u probe kesu (isto kao DIDL) —
            // bez ovoga bi uredjaj dobio 404 za svaki titl iz kontejnera.
            let ugradjeni = state
                .media_probe
                .get(&video)
                .or_else(|| state.media_probe.probe(&video))
                .map(|info| info.subtitles)
                .unwrap_or_default();
            let staza = vanjski
                .iter()
                .chain(ugradjeni.iter())
                .find(|staza| staza.serve_name(&stem) == filename)
                .cloned();
            match staza {
                Some(izbor) if izbor.path().is_some() => {
                    izbor.path().map(|putanja| (izbor.clone(), putanja.to_path_buf()))
                }
                Some(izbor) => Some((izbor, video)),
                None => None,
            }
        })
    };
    let path = match nadjeno {
        Some((staza, video)) => match staza.path() {
            Some(putanja) => Some(putanja.to_path_buf()),
            None => izvuci_ugradjeni(&state, &staza, &video).await,
        },
        None => None,
    };
    match path {
        Some(path) => {
            let duration = probe_duration(&state, &path).await;
            rustiio_http::serve_file(&path, &headers, method == Method::HEAD, duration).await
        }
        None => (StatusCode::NOT_FOUND, "no subtitle").into_response(),
    }
}

/// Ugradjeni titl pretvori u SRT u privremenu mapu (isti posao se ne radi dvaput).
async fn izvuci_ugradjeni(
    state: &AppState,
    staza: &rustiio_library::subtitles::SubtitleTrack,
    video: &std::path::Path,
) -> Option<std::path::PathBuf> {
    let rustiio_library::subtitles::Source::Embedded { index } = staza.source else {
        return None;
    };
    if !staza.is_text() {
        // Slikovni titl (PGS/VobSub) se ne moze dati kao SRT.
        warn!(titl = %staza.display_name(), "slikovni titl se ne moze posluziti kao srt");
        return None;
    }
    let mapa = std::env::temp_dir().join("rustiio-titlovi");
    tokio::fs::create_dir_all(&mapa).await.ok()?;
    // Ime kesa nosi i putanju videa: dva fajla sa istim klicem (npr. S01E01.mkv u
    // dve serije) ne smiju da dele izvuceni titl.
    let mut hasher = Sha256::new();
    hasher.update(video.to_string_lossy().as_bytes());
    let oznaka: String = format!("{:x}", hasher.finalize()).chars().take(12).collect();
    let osnova = staza.serve_name("izvucen");
    let osnova = osnova.strip_suffix(".srt").unwrap_or(&osnova);
    let ime = format!("{osnova}-{oznaka}-{index}.srt");
    let izlaz = mapa.join(&ime);
    if izlaz.metadata().map(|meta| meta.len() > 0).unwrap_or(false) {
        return Some(izlaz);
    }
    // Privremeno ime je jedinstveno po zahtevu, pa se u kes prebacuje tek kad je
    // ceo fajl napisan (dva paralelna zahteva ne citaju pola fajla).
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let privremeni =
        mapa.join(format!(".{ime}.{}-{}.part", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let mut naredba = tokio::process::Command::new(state.sessions.ffmpeg_path());
    naredba
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"])
        .arg(video)
        .args(["-map", &format!("0:{index}"), "-f", "srt"])
        .arg(&privremeni)
        .kill_on_drop(true);
    // Titl na MKV-u sa 20 staza zna da se vuce minutama — bez granice bi zahtev visio.
    let ishod = match tokio::time::timeout(Duration::from_secs(60), naredba.output()).await {
        Ok(rezultat) => rezultat,
        Err(_) => {
            let _ = tokio::fs::remove_file(&privremeni).await;
            warn!(title = %staza.display_name(), "izvlacenje ugradjenog titla je isteklo");
            return None;
        }
    };
    match ishod {
        Ok(izlaz_procesa)
            if izlaz_procesa.status.success()
                && privremeni.metadata().map(|meta| meta.len() > 0).unwrap_or(false) =>
        {
            if let Err(greska) = tokio::fs::rename(&privremeni, &izlaz).await {
                let _ = tokio::fs::remove_file(&privremeni).await;
                warn!(%greska, "izvuceni titl nije premiesten u kes");
                return None;
            }
            debug!(putanja = %izlaz.display(), "ugradjeni titl izvucen");
            Some(izlaz)
        }
        Ok(izlaz_procesa) => {
            let _ = tokio::fs::remove_file(&privremeni).await;
            warn!(greska = %String::from_utf8_lossy(&izlaz_procesa.stderr), "titl se nije izvukao");
            None
        }
        Err(greska) => {
            let _ = tokio::fs::remove_file(&privremeni).await;
            warn!(%greska, "ffmpeg za titl nije pokrenut");
            None
        }
    }
}

async fn serve_node(state: &AppState, id: &str, headers: &HeaderMap, head_only: bool) -> Response {
    let path = {
        let catalog = state.catalog.read().await;
        match catalog.get(id) {
            Some(node) if !node.is_container() => Some(node.path.clone()),
            _ => None,
        }
    };
    let Some(path) = path else {
        return (StatusCode::NOT_FOUND, "no such object").into_response();
    };

    // Ovdje se vidi tocno sto koji uredjaj trazi (korisno za nove TV profile).
    debug!(
        object_id = %id,
        range = %header_str(headers, "range").unwrap_or_else(|| "-".to_string()),
        time_seek = %header_str(headers, "timeseekrange.dlna.org").unwrap_or_else(|| "-".to_string()),
        transfer_mode = %header_str(headers, "transfermode.dlna.org").unwrap_or_else(|| "-".to_string()),
        device = %header_str(headers, "user-agent").unwrap_or_else(|| "-".to_string()),
        "media zahtjev"
    );

    let duration = probe_duration(state, &path).await;
    rustiio_http::serve_file(&path, headers, head_only, duration).await
}

/// Trajanje fajla preko ffprobe-a (blokirajuce, zato `spawn_blocking`).
async fn probe_duration(state: &AppState, path: &FsPath) -> Option<u64> {
    if !state.config.transcode.probe_duration {
        return None;
    }
    let probe = state.duration_probe.clone();
    let owned: PathBuf = path.to_path_buf();
    tokio::task::spawn_blocking(move || probe.duration_ms(&owned)).await.ok().flatten()
}

// --------------------------------------------------- transcode (ffmpeg stream)

async fn transcode_by_id(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    headers: HeaderMap,
    method: Method,
) -> Response {
    serve_transcoded(&state, &id, &headers, Some(peer), method == Method::HEAD).await
}

async fn transcode_by_name(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((id, _filename)): Path<(String, String)>,
    headers: HeaderMap,
    method: Method,
) -> Response {
    serve_transcoded(&state, &id, &headers, Some(peer), method == Method::HEAD).await
}

/// Posluzi objekt kroz ffmpeg — ili original, ako profil kaze da uredjaj moze sam.
async fn serve_transcoded(
    state: &AppState,
    id: &str,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    head_only: bool,
) -> Response {
    let node = {
        let catalog = state.catalog.read().await;
        match catalog.get(id) {
            Some(node) if !node.is_container() => node.clone(),
            _ => return (StatusCode::NOT_FOUND, "no such object").into_response(),
        }
    };

    let profile = profile_for(state, headers, peer).await;

    // Metapodaci su blokirajuci (ffprobe) — prvi zahtjev za novi fajl to plati jednom.
    if !state.media_probe.is_known(&node.path) {
        let probe = state.media_probe.clone();
        let path = node.path.clone();
        let _ = tokio::task::spawn_blocking(move || {
            probe.probe(&path);
        })
        .await;
    }

    let engine = PlaybackEngine::new(
        &profile,
        state.sessions.hw(),
        &state.media_probe,
        state.config.transcode.enabled,
        state.config.transcode.what.clone(),
    );
    match engine.decision(&node) {
        // Uredjaj moze original (ili ne znamo dovoljno) — saljemo fajl kakav jest.
        None => return serve_node(state, id, headers, head_only).await,
        Some(decision) if decision.mode == PlaybackMode::Direct => {
            return serve_node(state, id, headers, head_only).await;
        }
        Some(decision) => {
            if let Some((mode, reasons)) = engine.decision_summary(&node) {
                info!(
                    object_id = %id,
                    profile = %profile.id,
                    mode = %mode,
                    reasons = %reasons,
                    device = %header_str(headers, "user-agent").unwrap_or_else(|| "-".to_string()),
                    "transcode"
                );
            }
            serve_ffmpeg(state, &node, &decision, id, headers, peer, head_only).await
        }
    }
}

/// Pokreni ffmpeg i vrati tijelo koje ga drzi na zivotu dok TV gleda.
async fn serve_ffmpeg(
    state: &AppState,
    node: &rustiio_library::Node,
    decision: &rustiio_transcode::Decision,
    id: &str,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    head_only: bool,
) -> Response {
    state.capture.note_stream(&device_key(headers, peer), id);

    // `TimeSeekRange` na transcode streamu = `-ss` prije ulaza (TV premotava film).
    let start_at = header_str(headers, "timeseekrange.dlna.org")
        .and_then(|value| rustiio_http::parse_time_seek(&value))
        .map(|seek| seek.start_ms)
        .filter(|ms| *ms > 0);

    let extension =
        node.path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let duration_ms = state.media_probe.get(&node.path).and_then(|info| info.duration_ms);
    // Sta TV stvarno posalje kad premota/pauzira — bez ovoga se seek ne moze dijagnosticirati.
    tracing::debug!(
        object_id = %id,
        range = %header_str(headers, "range").unwrap_or_else(|| "-".to_string()),
        time_seek = %header_str(headers, "timeseekrange.dlna.org").unwrap_or_else(|| "-".to_string()),
        transfer_mode = %header_str(headers, "transfermode.dlna.org").unwrap_or_else(|| "-".to_string()),
        speed = %header_str(headers, "playback-rate.dlna.org").unwrap_or_else(|| "-".to_string()),
        device = %header_str(headers, "user-agent").unwrap_or_else(|| "-".to_string()),
        duration_ms = duration_ms.unwrap_or(0),
        "transcode zahtjev"
    );
    let request = StartRequest {
        input: &node.path,
        source_ext: &extension,
        decision,
        ffmpeg_path: state.sessions.ffmpeg_path(),
        start_at_ms: start_at,
        subtitle: node.subtitles.iter().find(|staza| staza.is_text()).and_then(|staza| staza.path()),
    };

    if head_only {
        return transcode_response(
            decision,
            &content_features(&decision.protocol_info),
            None,
            start_at,
            duration_ms,
        );
    }

    let mut session = match state.sessions.start(&request, id, decision.hw.name()).await {
        Ok(session) => session,
        Err(error) => {
            warn!(object_id = %id, %error, "transcode nije pokrenut");
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("transcode: {error}")).into_response();
        }
    };
    let Some(stdout) = session.take_stdout() else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "ffmpeg nije dao izlaz").into_response();
    };

    // Sesija putuje s tijelom: kad TV zatvori stream, ffmpeg se ubija i mjesto se vraca.
    let stream = SessionStream { inner: ReaderStream::new(stdout), _session: session };
    transcode_response(
        decision,
        &content_features(&decision.protocol_info),
        Some(axum::body::Body::from_stream(stream)),
        start_at,
        duration_ms,
    )
}

/// DLNA `contentFeatures.dlna.org` je dio `protocolInfo`-a nakon cetvrtog dvotocka.
fn content_features(protocol_info: &str) -> String {
    protocol_info.splitn(4, ':').nth(3).unwrap_or_default().to_string()
}

fn transcode_response(
    decision: &rustiio_transcode::Decision,
    content_features: &str,
    body: Option<axum::body::Body>,
    start_at: Option<u64>,
    duration_ms: Option<u64>,
) -> Response {
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, decision.mime.clone())
        // Serviio trik: Samsungov DLNA player trazi duljinu odgovora. Za zivi stream
        // je stvarna duljina nepoznata, pa se (kao Serviio) salje velika zamjenska
        // vrijednost — TV tada otvori stream umjesto da vrti loading/error.
        .header(header::CONTENT_LENGTH, "50000000000")
        .header("transfermode.dlna.org", "Streaming")
        .header("contentfeatures.dlna.org", content_features)
        .header(header::CACHE_CONTROL, "no-store")
        // Duljina streama se ne zna unaprijed, a TV-i ne vole chunked bez ovoga.
        .header(header::CONNECTION, "close");
    // Vremenski seek: DLNA trazi `npt=<pocetak>-<kraj>/<trajanje>`. Bez trajanja i bez
    // kraja uredjaj ne zna dokle ide pa traku za premotavanje ne pokaze (Samsung).
    // Saljemo ga i na obican zahtjev (`npt=0-...`), ne samo na seek.
    if let Some(duration) = duration_ms.filter(|vrijednost| *vrijednost > 0) {
        let start = start_at.unwrap_or(0);
        builder = builder.header(
            "timeseekrange.dlna.org",
            rustiio_http::time_seek::response_header(start.min(duration), duration, duration),
        );
    } else if let Some(start_ms) = start_at {
        builder = builder.header(
            "timeseekrange.dlna.org",
            format!("npt={}-", rustiio_http::time_seek::format_npt(start_ms)),
        );
    }
    builder
        .body(body.unwrap_or_else(axum::body::Body::empty))
        .unwrap_or_else(|_| (StatusCode::INTERNAL_SERVER_ERROR, "response").into_response())
}

/// HTTP tijelo koje drzi ffmpeg sesiju — drop sesije ubija proces.
struct SessionStream {
    inner: ReaderStream<tokio::process::ChildStdout>,
    _session: rustiio_transcode::Session,
}

impl futures_core::Stream for SessionStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_next(cx)
    }
}

// ------------------------------------------------- uredjaji, profili, streamovi

/// Prepoznaj uredjaj iz zaglavlja; zapisi ga (osnova za nove profile).
async fn profile_for(state: &AppState, headers: &HeaderMap, peer: Option<SocketAddr>) -> Profile {
    let identity = device_key(headers, peer);

    // Izričit izbor korisnika nadjačava automatsko prepoznavanje: TV uvijek
    // dobiva profil koji mu je dodijeljen, bez obzira na User-Agent.
    let izbor = rustiio_library::store::devices::profile_choice(&state.store, &identity.key()).ok().flatten();
    let (profile, reasons) = {
        let profiles = state.profiles.read().await;
        let odabran =
            izbor.as_deref().and_then(|id| profiles.all().iter().find(|item| item.id == id).cloned());
        match odabran {
            Some(profile) => {
                (profile.clone(), vec![format!("izbor korisnika: {}", izbor.clone().unwrap_or_default())])
            }
            None => {
                let outcome = profiles.identify(&identity);
                (outcome.profile.clone(), outcome.reasons.clone())
            }
        }
    };
    if state.config.profiles.capture {
        let record = state.capture.record(&identity, &profile.id, &dlna_headers(headers));
        // Uređaj se pamti i u bazi: bez toga je stranica Uređaji nakon svakog
        // dizanja servera prazna, iako su TV-i isti.
        if let Err(error) =
            rustiio_library::store::devices::save(&state.store, &crate::state::uredjaj_u_bazu(&record))
        {
            warn!(%error, "ne mogu zapamtiti uredjaj");
        }
    }
    debug!(
        device = %identity.user_agent.clone().unwrap_or_default(),
        profile = %profile.id,
        reasons = %reasons.join("; "),
        "profil uredjaja"
    );
    profile
}

/// Profil za zapamćeni uređaj (bez živog zahtjeva): identitet se čita iz baze, pa
/// isti redoslijed kao `profile_for` — izbor korisnika prvo, onda prepoznavanje.
async fn profile_for_stored(state: &AppState, key: &str) -> Option<Profile> {
    let records = rustiio_library::store::devices::all(&state.store).ok()?;
    let record = records.into_iter().find(|device| device.key == key)?;
    let identity = DeviceKey {
        user_agent: Some(record.user_agent.clone()).filter(|ua| !ua.trim().is_empty()),
        friendly_name: record.friendly_name.clone().filter(|ime| !ime.trim().is_empty()),
        ip: Some(record.ip.clone()).filter(|ip| !ip.trim().is_empty()),
        device_type: None,
    };
    let profiles = state.profiles.read().await;
    let izbor = record.profile_choice.trim();
    if !izbor.is_empty()
        && let Some(profile) = profiles.all().iter().find(|item| item.id == izbor).cloned()
    {
        return Some(profile);
    }
    Some(profiles.identify(&identity).profile.clone())
}

fn device_key(headers: &HeaderMap, peer: Option<SocketAddr>) -> DeviceKey {
    DeviceKey {
        user_agent: header_str(headers, "user-agent"),
        friendly_name: header_str(headers, "x-friendly-name"),
        ip: peer.map(|addr| addr.ip().to_string()),
        device_type: header_str(headers, "x-av-client-type"),
    }
}

/// DLNA zaglavlja koja pamtimo — bez njih se profil pise na pamet.
fn dlna_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    const WANTED: [&str; 12] = [
        "user-agent",
        "transfermode.dlna.org",
        "getcontentfeatures.dlna.org",
        "contentfeatures.dlna.org",
        "timeseekrange.dlna.org",
        "range",
        "x-av-client-type",
        "x-av-transport",
        "playback-capacity",
        "real-time-info",
        "x-dlna-conversion",
        "sony-av-transport",
    ];
    WANTED
        .iter()
        .filter_map(|name| header_str(headers, name).map(|value| (name.to_string(), value)))
        .collect()
}

/// Ucitaj metapodatke za objekte koje cemo ispisati (paralelno, ograniceno).
async fn prefetch_media(state: &AppState, request: &BrowseRequest) {
    if !state.config.transcode.enabled {
        return;
    }
    let paths: Vec<PathBuf> = {
        let catalog = state.catalog.read().await;
        let nodes = match rustiio_cds::views::find(&request.object_id) {
            Some(view) => view.items(&catalog, state.config.library.recent_limit),
            None => catalog.children(&request.object_id),
        };
        nodes
            .into_iter()
            .filter(|node| {
                matches!(node.kind, rustiio_library::NodeKind::Video | rustiio_library::NodeKind::Audio)
            })
            .map(|node| node.path)
            .collect()
    };
    prefetch_paths(state, paths).await;
}

/// Pripremi metapodatke (ffprobe) za putanje koje jos nisu poznate, 4 u paraleli.
async fn prefetch_paths(state: &AppState, paths: Vec<PathBuf>) {
    if !state.config.transcode.enabled {
        return;
    }
    let paths: Vec<PathBuf> =
        paths.into_iter().filter(|path| !state.media_probe.is_known(path)).take(200).collect();
    if paths.is_empty() {
        return;
    }
    debug!(count = paths.len(), "pripremam metapodatke");
    for chunk in paths.chunks(4) {
        let mut set = tokio::task::JoinSet::new();
        for path in chunk {
            let probe = state.media_probe.clone();
            let path = path.clone();
            set.spawn_blocking(move || {
                probe.probe(&path);
            });
        }
        while set.join_next().await.is_some() {}
    }
}

/// Uredjaji koji su stvarno nesto trazili (User-Agent, DLNA zaglavlja, profil).
async fn api_devices(State(state): State<AppState>) -> Response {
    let devices: Vec<_> = state
        .capture
        .all()
        .into_iter()
        .map(|record| {
            json!({
                "key": record.key,
                "ip": record.ip,
                "user_agent": record.user_agent,
                "friendly_name": record.friendly_name,
                "profile": record.profile_id,
                "profile_choice": rustiio_library::store::devices::profile_choice(&state.store, &record.key)
                    .ok()
                    .flatten()
                    .unwrap_or_default(),
                "requests": record.requests,
                "first_seen": record.first_seen,
                "last_seen": record.last_seen,
                "streams": record.streams,
                "headers": record.headers,
            })
        })
        .collect();
    axum::Json(json!({ "count": devices.len(), "devices": devices })).into_response()
}

/// Spoji izmjenu u postojeći JSON (djelomični upit ne resetira ostala polja).
fn spoji_json(postojeci: &mut serde_json::Value, izmjena: &serde_json::Value) {
    if let (serde_json::Value::Object(staro), serde_json::Value::Object(novo)) = (&mut *postojeci, izmjena) {
        for (kljuc, vrijednost) in novo {
            match staro.get_mut(kljuc) {
                Some(postojeci) => spoji_json(postojeci, vrijednost),
                None => {
                    staro.insert(kljuc.clone(), vrijednost.clone());
                }
            }
        }
    } else {
        *postojeci = izmjena.clone();
    }
}

/// Izmijeni pravila profila i spremi ih kao `<profiles_dir>/<id>.toml`.
///
/// Tako se `max_bit_depth` (i ostala pravila) mijenja po uređaju, a izmjena
/// preživi restart jer `load_dir` čita datoteku preko ugrađenog profila.
async fn api_profile_save(
    State(state): State<AppState>,
    Path(id): Path<String>,
    axum::Json(mut izmjena): axum::Json<serde_json::Value>,
) -> Response {
    // U TOML-u se pravila prepoznavanja zovu `match` (serde rename), a sučelje ih šalje
    // kao `rules` — bez ovoga se pravila tiho izgube (polja ostane prazno).
    if let Some(pravila) = izmjena.get_mut("rules").map(|vrijednost| vrijednost.take()) {
        if let Some(objekt) = izmjena.as_object_mut() {
            objekt.entry("match".to_string()).or_insert(pravila);
        }
    }
    let trenutni = {
        let profiles = state.profiles.read().await;
        profiles.all().iter().find(|item| item.id == id).cloned()
    };
    let Some(trenutni) = trenutni else {
        return (StatusCode::NOT_FOUND, format!("nepoznat profil: {id}")).into_response();
    };
    if !valid_profile_id(&id) {
        return (StatusCode::BAD_REQUEST, "neispravan id profila").into_response();
    }

    let mut spojeni = serde_json::to_value(&trenutni).unwrap_or(serde_json::Value::Null);
    spoji_json(&mut spojeni, &izmjena);
    let mut osvjezen: rustiio_profiles::Profile = match serde_json::from_value(spojeni) {
        Ok(profil) => profil,
        Err(error) => {
            return (StatusCode::BAD_REQUEST, format!("pravila nisu ispravna: {error}")).into_response();
        }
    };
    // ID i pravila prepoznavanja ostaju kakvi su bili — mijenjaju se samo pravila.
    osvjezen.id = trenutni.id.clone();

    let dir = state.profiles_dir();
    if let Err(error) = std::fs::create_dir_all(&dir) {
        return (StatusCode::INTERNAL_SERVER_ERROR, format!("mapa profila: {error}")).into_response();
    }
    let putanja = dir.join(format!("{}.toml", osvjezen.id));
    let tekst = match toml::to_string_pretty(&osvjezen) {
        Ok(tekst) => tekst,
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("zapis profila: {error}")).into_response();
        }
    };
    if let Err(error) = std::fs::write(&putanja, tekst) {
        return (StatusCode::INTERNAL_SERVER_ERROR, format!("pisanje {}: {error}", putanja.display()))
            .into_response();
    }

    let broj = state.reload_profiles().await;
    info!(profile = %osvjezen.id, file = %putanja.display(), "pravila profila spremljena");
    axum::Json(json!({
        "ok": true,
        "profile": osvjezen,
        "profiles": broj,
        "file": putanja.display().to_string(),
    }))
    .into_response()
}

/// Vrati profil na ugrađena pravila (briše `<profiles_dir>/<id>.toml`).
async fn api_profile_reset(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if !valid_profile_id(&id) {
        return (StatusCode::BAD_REQUEST, "neispravan id profila").into_response();
    }
    let postoji = {
        let profiles = state.profiles.read().await;
        profiles.all().iter().any(|profile| profile.id == id)
    };
    if !postoji {
        return (StatusCode::NOT_FOUND, format!("nepoznat profil: {id}")).into_response();
    }
    let putanja = state.profiles_dir().join(format!("{id}.toml"));
    if putanja.exists() {
        if let Err(error) = std::fs::remove_file(&putanja) {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("brisanje {}: {error}", putanja.display()))
                .into_response();
        }
    }
    let broj = state.reload_profiles().await;
    info!(profile = %id, file = %putanja.display(), "profil vracen na ugradena pravila");
    axum::Json(json!({ "ok": true, "profile": id, "profiles": broj })).into_response()
}

/// Izbriši profil: briše `<profiles_dir>/<id>.toml` i skida ga s uređaja.
///
/// Ugrađeni profil bez datoteke nema se što izbrisati — njega se samo vraća na
/// zadana pravila (`/reset`), pa tu vraćamo jasnu grešku umjesto tihe laži.
async fn api_profile_delete(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if !valid_profile_id(&id) {
        return (StatusCode::BAD_REQUEST, "neispravan id profila").into_response();
    }
    let (postoji, ugradjen) = {
        let profiles = state.profiles.read().await;
        let postoji = profiles.all().iter().any(|profile| profile.id == id);
        let ugradjen = rustiio_profiles::builtin::load().all().iter().any(|profile| profile.id == id);
        (postoji, ugradjen)
    };
    if !postoji {
        return (StatusCode::NOT_FOUND, format!("nepoznat profil: {id}")).into_response();
    }

    let putanja = state.profiles_dir().join(format!("{id}.toml"));
    if !putanja.exists() {
        return (
            StatusCode::BAD_REQUEST,
            format!("profil {id} je ugrađen i nema svoju datoteku — koristi „vrati na ugrađeno“"),
        )
            .into_response();
    }
    if let Err(error) = std::fs::remove_file(&putanja) {
        return (StatusCode::INTERNAL_SERVER_ERROR, format!("brisanje {}: {error}", putanja.display()))
            .into_response();
    }

    // Uređaji koji su koristili taj profil vraćaju se na prepoznavanje.
    let ocisceno = rustiio_library::store::devices::clear_profile_choice(&state.store, &id).unwrap_or(0);
    let broj = state.reload_profiles().await;
    info!(
        profile = %id,
        file = %putanja.display(),
        devices = ocisceno,
        builtin = ugradjen,
        "profil izbrisan"
    );
    axum::Json(json!({
        "ok": true,
        "profile": id,
        "profiles": broj,
        "devices_cleared": ocisceno,
        "builtin": ugradjen,
    }))
    .into_response()
}

#[derive(serde::Deserialize)]
struct DeviceProfileBody {
    key: String,
    #[serde(default)]
    profile_id: String,
}

/// Dodijeli profil uređaju (prazan `profile_id` vraća automatsko prepoznavanje).
async fn api_device_profile(
    State(state): State<AppState>,
    axum::Json(telo): axum::Json<DeviceProfileBody>,
) -> Response {
    if !telo.profile_id.trim().is_empty() {
        let postoji = {
            let profiles = state.profiles.read().await;
            profiles.all().iter().any(|item| item.id == telo.profile_id)
        };
        if !postoji {
            return (StatusCode::BAD_REQUEST, format!("nepoznat profil: {}", telo.profile_id))
                .into_response();
        }
    }

    match rustiio_library::store::devices::set_profile_choice(&state.store, &telo.key, &telo.profile_id) {
        Ok(()) => {
            info!(device = %telo.key, profile = %telo.profile_id, "profil uredjaja postavljen");
            axum::Json(json!({ "ok": true, "key": telo.key, "profile": telo.profile_id })).into_response()
        }
        Err(error) => {
            (StatusCode::INTERNAL_SERVER_ERROR, format!("izbor nije spremljen: {error}")).into_response()
        }
    }
}

/// Stvori **novi** profil pod imenom, kao kopiju postojećeg (ili `00-generic`).
///
/// Pravila prepoznavanja se ne kopiraju: profil se dodjeljuje uređaju u sučelju, a
/// kopirana pravila bi presrela uređaje koje već hvata izvorni profil.
async fn api_profile_create(
    State(state): State<AppState>,
    axum::Json(tijelo): axum::Json<serde_json::Value>,
) -> Response {
    let ime = tijelo.get("name").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if ime.is_empty() {
        return (StatusCode::BAD_REQUEST, "profilu treba ime").into_response();
    }
    let izvor = tijelo.get("from").and_then(|v| v.as_str()).unwrap_or("00-generic");
    let dir = state.profiles_dir();
    let (osnova, zauzeti) = {
        let profiles = state.profiles.read().await;
        let osnova = profiles
            .all()
            .iter()
            .find(|profil| profil.id == izvor)
            .or_else(|| profiles.all().first())
            .cloned();
        let zauzeti: std::collections::HashSet<String> =
            profiles.all().iter().map(|profil| profil.id.clone()).collect();
        (osnova, zauzeti)
    };
    let Some(mut novi) = osnova else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "nema izvornog profila").into_response();
    };

    let osnova_id = slug_id(&ime);
    let mut id = osnova_id.clone();
    let mut redni = 2;
    while zauzeti.contains(&id) || dir.join(format!("{id}.toml")).exists() {
        id = format!("{osnova_id}-{redni}");
        redni += 1;
    }

    novi.id = id.clone();
    novi.name = ime;
    novi.rules = rustiio_profiles::MatchRules::default();
    novi.description = format!("Korisnički profil ({id})");

    if let Err(error) = std::fs::create_dir_all(&dir) {
        return (StatusCode::INTERNAL_SERVER_ERROR, format!("mapa profila: {error}")).into_response();
    }
    let putanja = dir.join(format!("{id}.toml"));
    let tekst = match toml::to_string_pretty(&novi) {
        Ok(tekst) => tekst,
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("zapis profila: {error}")).into_response();
        }
    };
    if let Err(error) = std::fs::write(&putanja, tekst) {
        return (StatusCode::INTERNAL_SERVER_ERROR, format!("pisanje {}: {error}", putanja.display()))
            .into_response();
    }

    let broj = state.reload_profiles().await;
    info!(profile = %id, file = %putanja.display(), "novi profil spremljen");
    axum::Json(json!({ "ok": true, "id": id, "file": putanja.display().to_string(), "profiles": broj }))
        .into_response()
}

/// Dozvoljen id profila: samo slova, cifre, `-` i `_`. Ime ide u putanju
/// (`<profiles_dir>/<id>.toml`), pa `../`, kosa crta ili tačka ne smeju proći.
fn valid_profile_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Ime profila u siguran id (`Samsung dnevna soba` → `samsung-dnevna-soba`).
fn slug_id(ime: &str) -> String {
    let mut izlaz = String::new();
    let mut crtica = false;
    for znak in ime.trim().chars() {
        let slovo = match znak.to_ascii_lowercase() {
            'č' | 'ć' => 'c',
            'đ' => 'd',
            'š' => 's',
            'ž' => 'z',
            ostalo => ostalo,
        };
        if slovo.is_ascii_alphanumeric() {
            izlaz.push(slovo);
            crtica = false;
        } else if !crtica && !izlaz.is_empty() {
            izlaz.push('-');
            crtica = true;
        }
    }
    let izlaz = izlaz.trim_matches('-').to_string();
    if izlaz.is_empty() { "profil".to_string() } else { izlaz }
}

async fn api_profiles(State(state): State<AppState>) -> Response {
    let dir = state.profiles_dir();
    // Ugrađeni profili nemaju datoteku; oni s datotekom su ili korisnički ili
    // izmijenjeni ugrađeni — zato sučelje nudi „izbriši", odnosno „vrati na ugrađeno".
    let ugradjeni: std::collections::HashSet<String> =
        rustiio_profiles::builtin::load().all().iter().map(|profile| profile.id.clone()).collect();
    let profiles = state.profiles.read().await;
    let list: Vec<_> = profiles
        .all()
        .iter()
        .map(|profile| {
            json!({
                "id": profile.id,
                "name": profile.name,
                "file": dir.join(format!("{}.toml", profile.id)).exists(),
                "builtin": ugradjeni.contains(&profile.id),
                "description": profile.description,
                "containers": profile.video.containers,
                "video_codecs": profile.video.codecs,
                "max_width": profile.video.max_width,
                "max_height": profile.video.max_height,
                // Dubina boje je ono što odlučuje hoće li 10-bit HEVC ići u transcode.
                "max_bit_depth": profile.video.max_bit_depth,
                "max_bitrate_kbps": profile.video.max_bitrate_kbps,
                "audio_codecs": profile.audio.codecs,
                "max_channels": profile.audio.max_channels,
                "subtitle_mode": format!("{:?}", profile.subtitle_mode()).to_ascii_lowercase(),
                "subtitles": {
                    "mode": format!("{:?}", profile.subtitles.mode).to_ascii_lowercase(),
                    "formats": profile.subtitles.formats,
                },
                "target": {
                    "container": profile.transcode.container,
                    "video_codec": profile.transcode.video_codec,
                    "audio_codec": profile.transcode.audio_codec,
                    "audio_channels": profile.transcode.audio_channels,
                    "max_bitrate_kbps": profile.transcode.max_bitrate_kbps,
                    "max_height": profile.transcode.max_height,
                    "allow_remux": profile.transcode.allow_remux,
                    "enabled": profile.transcode.enabled,
                },
                "dlna": {
                    "op": profile.dlna.op,
                    "flags": profile.dlna.flags,
                    "send_pn": profile.dlna.send_pn,
                    "time_seek": profile.dlna.time_seek,
                },
                "rules": {
                    "user_agent": profile.rules.user_agent,
                    "friendly_name": profile.rules.friendly_name,
                    "device_type": profile.rules.device_type,
                    "ip": profile.rules.ip,
                },
            })
        })
        .collect();
    axum::Json(json!({
        "count": list.len(),
        "dir": dir.display().to_string(),
        "generic": profiles.generic().id,
        "profiles": list,
    }))
    .into_response()
}

async fn api_profiles_reload(State(state): State<AppState>) -> Response {
    let count = state.reload_profiles().await;
    axum::Json(json!({ "ok": true, "profiles": count, "dir": state.profiles_dir().display().to_string() }))
        .into_response()
}

/// Gotov profil (TOML) za uredjaj koji je nesto trazio — kopiraj u mapu profila.
async fn api_profile_for_device(State(state): State<AppState>, Path(key): Path<String>) -> Response {
    let Some(record) = state.capture.get(&key) else {
        return (StatusCode::NOT_FOUND, "nepoznat uredjaj").into_response();
    };
    let base = {
        let profiles = state.profiles.read().await;
        profiles.get(&record.profile_id).cloned().unwrap_or_else(|| profiles.generic().clone())
    };
    let id = profile_id_from_key(&key);
    match state.capture.profile_toml(&key, &base, &id) {
        Some(text) => ([("content-type", "text/plain; charset=\"utf-8\"")], text).into_response(),
        None => (StatusCode::INTERNAL_SERVER_ERROR, "profil nije generiran").into_response(),
    }
}

/// Jedan objekt iz baze kao JSON (isto za pretragu, "nastavi gledati" i REST).
fn item_json(item: &rustiio_library::ItemRow) -> serde_json::Value {
    json!({
        "id": item.id,
        "title": item.title,
        "kind": item.kind,
        "path": item.path.to_string_lossy(),
        "file": item.file_name(),
        "size": item.size,
        "duration_ms": item.duration_ms,
        "series": item.series,
        "season": item.season,
        "episode": item.episode,
    })
}

/// Greška iz REST API-ja (uvijek JSON, nikad prazno tijelo).
fn api_error(status: StatusCode, message: &str) -> Response {
    (status, axum::Json(json!({ "ok": false, "error": message }))).into_response()
}

/// Pretraga biblioteke (FTS5): `?q=film&kind=video&limit=50`.
async fn api_search(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let query = params.get("q").cloned().unwrap_or_default();
    let kind = params.get("kind").cloned().filter(|kind| !kind.is_empty());
    let limit = params.get("limit").and_then(|limit| limit.parse::<usize>().ok()).unwrap_or(50).clamp(1, 500);

    let store = state.store.clone();
    let query_for_search = query.clone();
    let found = tokio::task::spawn_blocking(move || match kind.as_deref() {
        Some(kind) => rustiio_library::store::search::search_kind(&store, &query_for_search, kind, limit),
        None => rustiio_library::store::search::search(&store, &query_for_search, limit),
    })
    .await;

    match found {
        Ok(Ok(hits)) => axum::Json(json!({
            "query": query,
            "count": hits.len(),
            "hits": hits.iter().map(|hit| {
                let mut value = item_json(&hit.item);
                value["rank"] = json!(hit.rank);
                value
            }).collect::<Vec<_>>(),
        }))
        .into_response(),
        Ok(Err(error)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
        Err(error) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

/// Što je u bazi: stabilni indeks (brojevi po vrsti, serije, shema).
async fn api_library(State(state): State<AppState>) -> Response {
    let store = state.store.clone();
    let stats = tokio::task::spawn_blocking(move || {
        let counts = store.counts().map_err(|error| error.to_string())?;
        let items = store.item_count().map_err(|error| error.to_string())?;
        let schema = store.schema_version().map_err(|error| error.to_string())?;
        let series = rustiio_library::store::items::series_list(&store).map_err(|error| error.to_string())?;
        Ok::<_, String>((counts, items, schema, series))
    })
    .await;

    match stats {
        Ok(Ok((counts, items, schema, series))) => axum::Json(json!({
            "items": items,
            "schema": schema,
            "kinds": counts.iter().map(|(kind, count)| (kind.clone(), *count)).collect::<HashMap<_, _>>(),
            "series": series.iter().map(|(name, episodes)| json!({ "name": name, "episodes": episodes })).collect::<Vec<_>>(),
        }))
        .into_response(),
        Ok(Err(error)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
        Err(error) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

/// "Nastavi gledati" za uređaj koji pita (`?device=` ili zaglavlja).
async fn api_continue(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let device = params.get("device").cloned().unwrap_or_else(|| crate::library::device_key(&headers));
    let limit = params.get("limit").and_then(|limit| limit.parse::<usize>().ok()).unwrap_or(20).clamp(1, 100);
    let store = state.store.clone();
    let device_for_query = device.clone();

    let found = tokio::task::spawn_blocking(move || {
        rustiio_library::store::play_state::continue_watching(&store, &device_for_query, limit)
    })
    .await;

    match found {
        Ok(Ok(rows)) => axum::Json(json!({
        "device": device,
        "count": rows.len(),
        "items": rows.iter().map(|(item, position)| {
            let mut value = item_json(item);
            value["position_ms"] = json!(position.position_ms);
            value["progress"] = json!(position.progress());
            value["updated_at"] = json!(position.updated_at);
            value
        }).collect::<Vec<_>>(),
        }))
        .into_response(),
        Ok(Err(error)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
        Err(error) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

/// Pozicija uređaja na objektu.
async fn api_playstate(State(state): State<AppState>, Path(id): Path<i64>, headers: HeaderMap) -> Response {
    let device = crate::library::device_key(&headers);
    let store = state.store.clone();
    let device_for_query = device.clone();
    let found = tokio::task::spawn_blocking(move || {
        rustiio_library::store::play_state::get(&store, &device_for_query, id)
    })
    .await;

    match found {
        Ok(Ok(Some(position))) => axum::Json(json!({
            "device": device,
            "item_id": id,
            "position_ms": position.position_ms,
            "duration_ms": position.duration_ms,
            "played": position.played,
            "progress": position.progress(),
            "updated_at": position.updated_at,
        }))
        .into_response(),
        Ok(Ok(None)) => {
            axum::Json(json!({ "device": device, "item_id": id, "position": null })).into_response()
        }
        Ok(Err(error)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
        Err(error) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

/// Zapiši poziciju: `{"position_ms": 120000, "duration_ms": 7200000}`.
async fn api_set_playstate(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> Response {
    let device = body
        .get("device")
        .and_then(|device| device.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| crate::library::device_key(&headers));
    let position_ms = body.get("position_ms").and_then(serde_json::Value::as_i64).unwrap_or(0);
    let duration_ms = body.get("duration_ms").and_then(serde_json::Value::as_i64);
    let played = body.get("played").and_then(serde_json::Value::as_bool).unwrap_or(false);

    let store = state.store.clone();
    let device_for_write = device.clone();
    let written = tokio::task::spawn_blocking(move || {
        if played {
            return rustiio_library::store::play_state::mark_played(
                &store,
                &device_for_write,
                id,
                rustiio_library::Store::now(),
            );
        }
        rustiio_library::store::play_state::set(
            &store,
            &device_for_write,
            id,
            position_ms,
            duration_ms,
            rustiio_library::Store::now(),
        )
    })
    .await;

    match written {
        Ok(Ok(())) => {
            info!(device = %device, item = id, position_ms, "pozicija zapisana");
            axum::Json(json!({ "ok": true, "device": device, "item_id": id, "position_ms": position_ms }))
                .into_response()
        }
        Ok(Err(error)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
        Err(error) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

/// Zaboravi poziciju ("ne nastavljaj").
async fn api_clear_playstate(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Response {
    let device = crate::library::device_key(&headers);
    let store = state.store.clone();
    let device_for_write = device.clone();
    let cleared = tokio::task::spawn_blocking(move || {
        rustiio_library::store::play_state::clear(&store, &device_for_write, id)
    })
    .await;

    match cleared {
        Ok(Ok(())) => axum::Json(json!({ "ok": true, "device": device, "item_id": id })).into_response(),
        Ok(Err(error)) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
        Err(error) => api_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

async fn api_streams(State(state): State<AppState>) -> Response {
    let streams = state.sessions.active();
    let hw = state.sessions.hw();
    axum::Json(json!({
        "active": streams.len(),
        "max_concurrent": state.sessions.max_concurrent(),
        "available_slots": state.sessions.available_slots(),
        "hw": hw.summary(),
        "encoders": hw.available.iter().map(|hw| hw.name()).collect::<Vec<_>>(),
        "streams": streams,
    }))
    .into_response()
}

/// Zasto bi ovaj objekt isao kao transcode — za uredjaj koji pita (bez ffmpeg-a).
/// `GET /api/decision/{id}?device=<ključ>` — provera za uređaj koji trenutno ne
/// šalje zahtjev. Bez `device` odluka vrijedi za onoga koji pita (User-Agent).
#[derive(serde::Deserialize)]
struct DecisionQuery {
    #[serde(default)]
    device: Option<String>,
}

async fn api_decision(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<DecisionQuery>,
) -> Response {
    let node = {
        let catalog = state.catalog.read().await;
        catalog.get(&id).cloned()
    };
    let Some(node) = node else {
        return (StatusCode::NOT_FOUND, "nepoznat objekt").into_response();
    };
    let (profile, evaluated_for) = match query.device.as_deref().map(str::trim).filter(|key| !key.is_empty())
    {
        Some(key) => match profile_for_stored(&state, key).await {
            Some(profile) => (profile, Some(key.to_string())),
            None => return (StatusCode::NOT_FOUND, "nepoznat uredjaj").into_response(),
        },
        None => (profile_for(&state, &headers, Some(peer)).await, None),
    };

    if !state.media_probe.is_known(&node.path) {
        let probe = state.media_probe.clone();
        let path = node.path.clone();
        let _ = tokio::task::spawn_blocking(move || {
            probe.probe(&path);
        })
        .await;
    }

    let engine = PlaybackEngine::new(
        &profile,
        state.sessions.hw(),
        &state.media_probe,
        state.config.transcode.enabled,
        state.config.transcode.what.clone(),
    );
    let info = state.media_probe.get(&node.path);
    let summary = engine.decision_summary(&node);
    let file_name = rustiio_upnp::escape_path_segment(&node.file_name());
    axum::Json(json!({
        "object_id": node.id,
        "title": node.title,
        "profile": profile.id,
        "profile_name": profile.name,
        "evaluated_for": evaluated_for,
        "mode": summary.as_ref().map(|(mode, _)| mode.clone()),
        "reasons": summary.as_ref().map(|(_, reasons)| reasons.clone()),
        // Ista putanja koju TV dobiva u DIDL-u (ekstenzija izlaznog kontejnera).
        "resource": match engine.decision(&node) {
            Some(odluka) if !matches!(odluka.mode, PlaybackMode::Direct) => {
                PlaybackEngine::transcode_path_for(&node, &odluka.container)
            }
            _ => format!("/res/{}/{file_name}", node.id),
        },
        "media": info.map(|info| json!({
            "container": info.container,
            "duration_ms": info.duration_ms,
            "bitrate_kbps": info.bitrate_kbps,
            "video": info.video.map(|video| json!({
                "codec": video.codec,
                "width": video.width,
                "height": video.height,
                "bitrate_kbps": video.bitrate_kbps,
                // Dubina boje i profil idu u odgovor: bez njih UI ne može reći
                // zašto 10-bit HEVC ide u transcode (`pix_fmt` = yuv420p10le).
                "pix_fmt": video.pix_fmt,
                "profile": video.profile,
            })),
            "audio": info.audio.map(|audio| json!({
                "codec": audio.codec,
                "channels": audio.channels,
            })),
        })),
    }))
    .into_response()
}

/// `ua:SEC_HHP_[TV]ExampleTV/1.0` → `device-sec-hhp-tv-exampletv-1-0`.
fn profile_id_from_key(key: &str) -> String {
    let cleaned: String =
        key.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let mut id = String::from("device-");
    let mut last_dash = false;
    for c in cleaned.chars() {
        if c == '-' {
            if !last_dash {
                id.push('-');
            }
            last_dash = true;
        } else {
            id.push(c);
            last_dash = false;
        }
    }
    let id = id.trim_end_matches('-').to_string();
    id.chars().take(60).collect()
}

// --------------------------------------------------------------- REST i web

async fn api_status(State(state): State<AppState>) -> Response {
    let catalog = state.catalog.read().await;
    let counts = catalog.counts();
    let roots: Vec<_> = state
        .config
        .library
        .roots
        .iter()
        .map(|root| {
            json!({
                "label": root.label,
                "path": root.path.display().to_string(),
                "exists": root.path.is_dir(),
            })
        })
        .collect();

    axum::Json(json!({
        "app": rustiio_core::APP_NAME,
        "version": rustiio_core::VERSION,
        "udn": state.identity.udn,
        "friendly_name": state.identity.friendly_name,
        "base_url": state.base_url.as_str(),
        "http_port": state.config.server.http_port,
        "ssdp": state.config.server.ssdp,
        "transcode_enabled": state.config.transcode.enabled,
        "transcode": {
            "hw": state.sessions.hw().summary(),
            "encoders": state.sessions.hw().available.iter().map(|hw| hw.name()).collect::<Vec<_>>(),
            "encoder": state.sessions.hw().encoder.clone(),
            "threads": state.sessions.hw().threads,
            "hardware_decode": state.sessions.hw().hardware_decode,
            "mode": state.config.transcode.mode,
            "max_concurrent": state.sessions.max_concurrent(),
            "active": state.sessions.active().len(),
        },
        "profiles": {
            "count": state.profiles.read().await.all().len(),
            "dir": state.profiles_dir().display().to_string(),
            "devices": state.capture.len(),
        },
        "views": state.config.library.views,
        "view_list": state.config.library.view_list,
        "ui_language": state.ui_language(),
        "uptime_secs": state.uptime_secs(),
        "update_id": catalog.update_id,
        "items": catalog.len(),
        "media_probed": state.media_probe.len(),
        "counts": counts,
        "roots": roots,
        "subscriptions": state.gena.len(),
    }))
    .into_response()
}

async fn api_rescan(State(state): State<AppState>) -> Response {
    let count = state.rescan().await;
    let update_id = state.update_id();
    axum::Json(json!({ "ok": true, "items": count, "update_id": update_id })).into_response()
}

async fn health(State(state): State<AppState>) -> Response {
    let catalog = state.catalog.read().await;
    axum::Json(json!({
        "ok": true,
        "app": rustiio_core::APP_NAME,
        "version": rustiio_core::VERSION,
        "uptime_secs": state.uptime_secs(),
        "items": catalog.len(),
    }))
    .into_response()
}

// ------------------------------------------------------------------- pomocno

fn xml_response(body: String) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, XML_CONTENT_TYPE)
        .body(axum::body::Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn static_response(body: &'static str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, XML_CONTENT_TYPE)
        .body(axum::body::Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn empty_ok() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .body(axum::body::Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Uspjeh `SUBSCRIBE` — UPnP trazi `SID` i `TIMEOUT`, bez tijela.
fn event_ok(sid: &str, timeout: &str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header("SID", sid)
        .header("TIMEOUT", timeout)
        .header(header::CONTENT_LENGTH, "0")
        .body(axum::body::Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// UPnP: `412 Precondition Failed` kad pretplata nije valjana.
fn precondition_failed(reason: &str) -> Response {
    debug!(reason = %reason, "SUBSCRIBE/UNSUBSCRIBE odbijen");
    Response::builder()
        .status(StatusCode::PRECONDITION_FAILED)
        .body(axum::body::Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn method_not_allowed() -> Response {
    Response::builder()
        .status(StatusCode::METHOD_NOT_ALLOWED)
        .body(axum::body::Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// SOAP fault ide s HTTP 500, kako UPnP spec traza.
fn soap_fault_response(code: u32, description: &str) -> Response {
    Response::builder()
        .status(StatusCode::INTERNAL_SERVER_ERROR)
        .header(header::CONTENT_TYPE, XML_CONTENT_TYPE)
        .header("ext", "")
        .body(axum::body::Body::from(soap::fault(code, description)))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name).and_then(|value| value.to_str().ok()).map(|value| value.to_string())
}

fn arg(args: &std::collections::HashMap<String, String>, name: &str) -> Option<String> {
    args.get(name).cloned()
}

/// Poster objekta (`upnp:albumArtURI` u DIDL-u pokazuje ovamo).
async fn api_art(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Ok(item_id) = id.parse::<i64>() else {
        return (StatusCode::BAD_REQUEST, "neispravan id").into_response();
    };
    // `size=tn` = prava sličica za pločicu na televizoru (JPEG_TN, 160×160).
    let slicica = params.get("size").is_some_and(|size| size == "tn");
    let store = state.store.clone();
    let dir = state.enricher.art_dir().to_path_buf();
    let dir_za_serve = dir.clone();
    let found = tokio::task::spawn_blocking(move || crate::art::serve(&store, &dir_za_serve, item_id))
        .await
        .ok()
        .flatten();
    if let Some((path, _)) = &found
        && slicica
    {
        let izvor = path.clone();
        let cilj = dir.join(format!("slicica-{item_id}.jpg"));
        // Sličica se obnavlja kad je poster noviji od nje.
        let treba = match (std::fs::metadata(&cilj), std::fs::metadata(&izvor)) {
            (Ok(slicica), Ok(poster)) => match (slicica.modified(), poster.modified()) {
                (Ok(a), Ok(b)) => b > a,
                _ => true,
            },
            (Err(_), _) => true,
            _ => false,
        };
        if treba {
            let (izvor, cilj) = (izvor.clone(), cilj.clone());
            let _ =
                tokio::task::spawn_blocking(move || crate::art::napravi_slicicu(&izvor, &cilj, DLNA_THUMB))
                    .await;
        }
        if let Ok(bytes) = tokio::fs::read(&cilj).await {
            return (
                [
                    (header::CONTENT_TYPE, "image/jpeg".to_string()),
                    (header::CACHE_CONTROL, "public, max-age=3600".to_string()),
                ],
                bytes,
            )
                .into_response();
        }
        // Ako sličica nije uspjela, posluži poster (bolje ikakva slika nego prazna pločica).
    }
    match found {
        Some((path, content_type)) => match tokio::fs::read(&path).await {
            Ok(bytes) => (
                [
                    (header::CONTENT_TYPE, content_type.to_string()),
                    (header::CACHE_CONTROL, "public, max-age=3600".to_string()),
                    (
                        header::ETAG,
                        format!(
                            "\"{}\"",
                            crate::art::version_of(&state.store, state.enricher.art_dir(), item_id)
                                .unwrap_or_else(|| "0".to_string())
                        ),
                    ),
                ],
                bytes,
            )
                .into_response(),
            Err(_) => (StatusCode::NOT_FOUND, "slika nedostupna").into_response(),
        },
        None => (StatusCode::NOT_FOUND, "nema postera").into_response(),
    }
}

/// Slika epizode (`/still/{id}`) — kadar iz serije, odvojeno od plakata serijala.
async fn api_still(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let Ok(item_id) = id.parse::<i64>() else {
        return (StatusCode::BAD_REQUEST, "neispravan id").into_response();
    };
    let store = state.store.clone();
    let dir = state.enricher.art_dir().to_path_buf();
    let found = tokio::task::spawn_blocking(move || crate::art::serve_still(&store, &dir, item_id))
        .await
        .ok()
        .flatten();
    match found {
        Some((path, content_type)) => match tokio::fs::read(&path).await {
            Ok(bytes) => (
                [
                    (header::CONTENT_TYPE, content_type.to_string()),
                    (header::CACHE_CONTROL, "public, max-age=3600".to_string()),
                ],
                bytes,
            )
                .into_response(),
            Err(_) => (StatusCode::NOT_FOUND, "slika nedostupna").into_response(),
        },
        None => (StatusCode::NOT_FOUND, "nema slike").into_response(),
    }
}

/// Stanje postera: imamo / cekaju / probano bez uspjeha.
async fn api_posters(State(state): State<AppState>) -> Response {
    let store = state.store.clone();
    let stats =
        tokio::task::spawn_blocking(move || rustiio_library::store::items::poster_stats(&store)).await;
    match stats {
        Ok(Ok(stats)) => axum::Json(json!({
            "have": stats.have,
            "pending": stats.pending,
            "none": stats.none,
            "tmdb_key": state.enricher.has_api_key(),
            "art_dir": state.enricher.art_dir().display().to_string(),
        }))
        .into_response(),
        Ok(Err(error)) => (StatusCode::INTERNAL_SERVER_ERROR, format!("baza: {error}")).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, format!("posao: {error}")).into_response(),
    }
}

/// Ponovni prolaz: zaboravi "nema ga" i dohvati sto fali (radi u pozadini).
/// Osvježi metapodatke: seriju (sve epizode), sezonu ili pojedinu stavku (film).
///
/// Skup se ne skuplja hodanjem kataloga (sezona u katalogu ume nositi samo broj),
/// nego iz baze: po imenu serije ili po id-u stavke. Zatim se zaboravi riješeni
/// naslov i poster, obriše keširana slika, pa prolaz dohvati iznova — novi URL
/// nosi `?v=` pa i preglednik i televizor odmah vide novu sliku.
async fn api_metadata_refresh(
    State(state): State<AppState>,
    axum::Json(tijelo): axum::Json<serde_json::Value>,
) -> Response {
    let id = tijelo.get("id").and_then(|vrijednost| vrijednost.as_str()).unwrap_or("");
    if id.is_empty() {
        return (StatusCode::BAD_REQUEST, "treba id").into_response();
    }
    // Posteri su se mozda promijenili — obrisi predmemorirane kolaze da se sloze nanovo.
    if let Ok(ulaz) = std::fs::read_dir(state.enricher.art_dir()) {
        for stavka in ulaz.flatten() {
            if stavka.file_name().to_string_lossy().starts_with("kolaz-") {
                let _ = std::fs::remove_file(stavka.path());
            }
        }
    }

    // Serija (`s:slug`), sezona (`s:slug:2`) ili pojedina stavka (broj).
    let (stavka_id, serija) = {
        let catalog = state.catalog.read().await;
        match catalog.get(id) {
            Some(cvor) if cvor.is_container() => {
                let ime = if cvor.parent_id.starts_with("s:") {
                    catalog.get(&cvor.parent_id).map(|roditelj| roditelj.title.clone())
                } else {
                    Some(cvor.title.clone())
                };
                (None, ime)
            }
            Some(_) => (id.parse::<i64>().ok(), None),
            None => (id.parse::<i64>().ok(), None),
        }
    };

    let store = state.store.clone();
    let enricher = state.enricher.clone();
    let ocisceno = tokio::task::spawn_blocking(move || -> Result<usize, String> {
        use rustiio_library::store::{items, titles};
        let svi = items::by_kind(&store, "video", 20_000).map_err(|greska| greska.to_string())?;
        let odabrani: Vec<i64> = match stavka_id {
            Some(item_id) => vec![item_id],
            None => match serija.as_deref().map(str::trim) {
                Some(ime) if !ime.is_empty() => svi
                    .iter()
                    .filter(|red| red.series.as_deref().map(str::trim) == Some(ime))
                    .map(|red| red.id)
                    .collect(),
                _ => Vec::new(),
            },
        };
        for item_id in &odabrani {
            titles::forget(&store, &titles::scope(None, *item_id)).map_err(|greska| greska.to_string())?;
            // Oznaka izvora mora biti prazna: `Some("none")` znaci "provjereno, slike
            // nema" pa bi dopuna ovu stavku preskocila (found = 0, poster ostane null).
            items::update_poster(&store, *item_id, None, None).map_err(|greska| greska.to_string())?;
            enricher.forget(*item_id);
        }
        if let Some(ime) = serija.as_deref().map(str::trim).filter(|ime| !ime.is_empty()) {
            titles::forget(&store, &titles::scope(Some(ime), 0)).map_err(|greska| greska.to_string())?;
        }
        Ok(odabrani.len())
    })
    .await;

    let broj = match ocisceno {
        Ok(Ok(broj)) => broj,
        Ok(Err(greska)) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("baza: {greska}")).into_response();
        }
        Err(greska) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("posao: {greska}")).into_response();
        }
    };
    if broj == 0 {
        return (StatusCode::NOT_FOUND, format!("nema stavki za {id}")).into_response();
    }

    let store = state.store.clone();
    let enricher = state.enricher.clone();
    let summary = tokio::task::spawn_blocking(move || {
        rustiio_library::metadata::enrich::run_until_done(&store, &enricher, 25, true, 200)
    })
    .await;

    let art = crate::art::StoreArt::new(state.store.clone(), state.base_url.clone())
        .with_catalog(state.catalog.clone())
        .with_art_dir(state.enricher.art_dir().to_path_buf());
    let poster = rustiio_cds::ArtLookup::art_url(&art, id);
    match summary {
        Ok(Ok(summary)) => {
            info!(stavka = %id, stavki = broj, nadjeno = summary.found, "metapodaci osvjezeni");
            axum::Json(json!({
                "ok": true,
                "items": broj,
                "found": summary.found,
                "missing": summary.missing,
                "poster": poster,
            }))
            .into_response()
        }
        Ok(Err(greska)) => (StatusCode::INTERNAL_SERVER_ERROR, format!("dohvat: {greska}")).into_response(),
        Err(greska) => (StatusCode::INTERNAL_SERVER_ERROR, format!("posao: {greska}")).into_response(),
    }
}

async fn api_posters_refresh(State(state): State<AppState>) -> Response {
    let store = state.store.clone();
    let enricher = state.enricher.clone();
    // Prvo se obrišu stari posteri (i keširane slike), pa prolaz dohvaća iznova:
    // naslov se razriješi u ID i poster ide ravno na taj zapis kod izvora.
    let reset = tokio::task::spawn_blocking(move || {
        rustiio_library::metadata::forget_video_posters(&store, &enricher)
    })
    .await;
    match reset {
        Ok(Ok(reset)) => {
            let worker = state.clone();
            tokio::task::spawn_blocking(move || {
                crate::state::refresh_posters(&worker, 25, 200);
            });
            axum::Json(json!({ "reset": reset, "started": true })).into_response()
        }
        Ok(Err(error)) => (StatusCode::INTERNAL_SERVER_ERROR, format!("baza: {error}")).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, format!("posao: {error}")).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustiio_core::DeviceIdentity;
    use rustiio_library::{Catalog, ScanOptions};

    fn state() -> AppState {
        let mut config = rustiio_core::Config::default();
        config.server.udn = Some("uuid:test".to_string());
        config.server.friendly_name = Some("Rustiio (test)".to_string());
        let identity = DeviceIdentity::ensure(&mut config, std::path::Path::new("")).unwrap();
        AppState::new(
            std::sync::Arc::new(config),
            identity,
            "http://127.0.0.1:8200".to_string(),
            Catalog::default(),
            ScanOptions::default(),
            rustiio_profiles::builtin::load(),
        )
    }

    #[test]
    fn router_builds_without_panic() {
        let _ = router(state());
    }

    #[test]
    fn mime_helper_is_reachable() {
        assert_eq!(rustiio_upnp::protocol::mime_for_ext("mkv"), "video/x-matroska");
    }

    #[test]
    fn event_body_follows_the_service() {
        let state = state();
        let cd = event_body(&state, gena::CONTENT_DIRECTORY);
        assert!(cd.contains("SystemUpdateID"), "{cd}");
        let cm = event_body(&state, gena::CONNECTION_MANAGER);
        assert!(cm.contains("SourceProtocolInfo"), "{cm}");
        assert!(!cm.contains("SystemUpdateID"), "{cm}");
    }

    #[tokio::test]
    async fn subscribe_requires_callback_and_nt() {
        let state = state();

        // Bez icega -> 412
        let response = eventing(
            state.clone(),
            gena::CONTENT_DIRECTORY,
            Method::from_bytes(b"SUBSCRIBE").unwrap(),
            HeaderMap::new(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);

        // Samo CALLBACK bez NT -> 412
        let mut headers = HeaderMap::new();
        headers.insert("callback", "<http://127.0.0.1:9/ev>".parse().unwrap());
        let response = eventing(
            state.clone(),
            gena::CONTENT_DIRECTORY,
            Method::from_bytes(b"SUBSCRIBE").unwrap(),
            headers,
        )
        .await;
        assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);

        // Valjano -> 200 + SID + TIMEOUT
        let mut headers = HeaderMap::new();
        headers.insert("callback", "<http://127.0.0.1:9/ev>".parse().unwrap());
        headers.insert("nt", "upnp:event".parse().unwrap());
        headers.insert("timeout", "Second-300".parse().unwrap());
        let response = eventing(
            state.clone(),
            gena::CONTENT_DIRECTORY,
            Method::from_bytes(b"SUBSCRIBE").unwrap(),
            headers,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let sid = response.headers().get("sid").unwrap().to_str().unwrap().to_string();
        assert!(sid.starts_with("uuid:rustiio-"));
        assert_eq!(response.headers().get("timeout").unwrap(), "Second-300");
        assert_eq!(state.gena.len(), 1);
    }

    #[tokio::test]
    async fn subscribe_with_sid_renews_and_unknown_sid_is_412() {
        let state = state();
        let subscription =
            state.gena.subscribe(gena::CONTENT_DIRECTORY, vec!["http://127.0.0.1:9/ev".into()]);

        let mut headers = HeaderMap::new();
        headers.insert("sid", subscription.sid.parse().unwrap());
        let response = eventing(
            state.clone(),
            gena::CONTENT_DIRECTORY,
            Method::from_bytes(b"SUBSCRIBE").unwrap(),
            headers,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers().get("sid").unwrap(), subscription.sid.as_str());

        let mut headers = HeaderMap::new();
        headers.insert("sid", "uuid:nepostojeci".parse().unwrap());
        let response = eventing(
            state.clone(),
            gena::CONTENT_DIRECTORY,
            Method::from_bytes(b"SUBSCRIBE").unwrap(),
            headers,
        )
        .await;
        assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);
    }

    #[tokio::test]
    async fn unsubscribe_removes_the_subscription() {
        let state = state();
        let subscription =
            state.gena.subscribe(gena::CONTENT_DIRECTORY, vec!["http://127.0.0.1:9/ev".into()]);

        let mut headers = HeaderMap::new();
        headers.insert("sid", subscription.sid.parse().unwrap());
        let response = eventing(
            state.clone(),
            gena::CONTENT_DIRECTORY,
            Method::from_bytes(b"UNSUBSCRIBE").unwrap(),
            headers,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(state.gena.is_empty());
    }

    #[tokio::test]
    async fn other_methods_are_405() {
        let state = state();
        let response = eventing(state, gena::CONTENT_DIRECTORY, Method::POST, HeaderMap::new()).await;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }
}

/// Zaboravi uređaj: briše ga iz popisa (baza) i iz živog registra.
async fn api_device_delete(
    State(state): State<AppState>,
    axum::Json(zahtjev): axum::Json<DeviceDeleteBody>,
) -> Response {
    let kljuc = zahtjev.key.trim();
    if kljuc.is_empty() {
        return (StatusCode::BAD_REQUEST, axum::Json(json!({"greska": "nedostaje ključ uređaja"})))
            .into_response();
    }
    match rustiio_library::store::devices::delete(&state.store, kljuc) {
        Ok(broj) => {
            state.capture.forget(kljuc);
            info!(key = %kljuc, obrisan = broj > 0, "uredjaj obrisan");
            axum::Json(json!({"ok": true, "obrisan": broj > 0})).into_response()
        }
        Err(error) => {
            warn!(error = %error, key = %kljuc, "uredjaj nije obrisan");
            (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"greska": error.to_string()})))
                .into_response()
        }
    }
}

/// Tijelo za brisanje uređaja (ključ može sadržavati „/“).
#[derive(serde::Deserialize)]
struct DeviceDeleteBody {
    key: String,
}

/// `/folderart/{id}` — slika mape koju je korisnik stavio u mapu (`folder.jpg` i sl.).
/// Zadane slike za korijene (Filmovi/Serije) idu direktno s web sucelja, ne ovuda.
async fn api_folder_art(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let mapa = {
        let katalog = state.catalog.read().await;
        katalog.get(&id).map(|cvor| cvor.path.clone())
    };
    let Some(mapa) = mapa else {
        return (StatusCode::NOT_FOUND, "nema takve mape").into_response();
    };
    for ime in crate::art::IMENA_MAPNE_SLIKE {
        let putanja = mapa.join(ime);
        if !putanja.is_file() {
            continue;
        }
        return match tokio::fs::read(&putanja).await {
            Ok(bytes) => {
                let tip = if ime.ends_with(".png") { "image/png" } else { "image/jpeg" };
                (
                    [
                        (header::CONTENT_TYPE, tip.to_string()),
                        (header::CACHE_CONTROL, "public, max-age=3600".to_string()),
                    ],
                    bytes,
                )
                    .into_response()
            }
            Err(greska) => (StatusCode::INTERNAL_SERVER_ERROR, greska.to_string()).into_response(),
        };
    }
    (StatusCode::NOT_FOUND, "mapa nema svoju sliku").into_response()
}

/// `POST /api/folderart/{id}` — sprema sliku koju je korisnik poslao kao `folder.jpg`
/// (ili `folder.png`) u mapu. Zovemo ga iz web sucelja, gumbom "Postavi sliku".
async fn api_folder_art_post(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
    telo: axum::body::Bytes,
) -> Response {
    if telo.is_empty() {
        return (StatusCode::BAD_REQUEST, "prazna slika").into_response();
    }
    if telo.len() > 8 * 1024 * 1024 {
        return (StatusCode::PAYLOAD_TOO_LARGE, "slika je veca od 8 MB").into_response();
    }
    let mapa = {
        let katalog = state.catalog.read().await;
        katalog.get(&id).map(|cvor| cvor.path.clone())
    };
    let Some(mapa) = mapa else {
        return (StatusCode::NOT_FOUND, "nema takve mape").into_response();
    };
    let tip = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let ime = if tip.contains("png") { "folder.png" } else { "folder.jpg" };
    // Uklonimo samo PRETHODNO poslanu sliku (drugog formata); tudje slike ne diramo.
    for staro in ["folder.jpg", "folder.png"] {
        if staro != ime {
            let putanja = mapa.join(staro);
            if putanja.is_file() {
                let _ = tokio::fs::remove_file(&putanja).await;
            }
        }
    }
    match tokio::fs::write(mapa.join(ime), &telo).await {
        Ok(()) => axum::Json(json!({
            "ok": true,
            "mapa": mapa.to_string_lossy(),
            "datoteka": ime,
            "bajtova": telo.len(),
        }))
        .into_response(),
        Err(greska) => {
            (StatusCode::INTERNAL_SERVER_ERROR, format!("ne mogu spremiti sliku: {greska}")).into_response()
        }
    }
}

/// `/collage/{id}` — kolaz (2x2) od postera onoga sto je u mapi. Pravi se prvi put
/// kad ga netko zatrzi, a obnavlja se kad se pojavi noviji poster od postojeceg kolaza.
async fn api_collage(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let slicica = params.get("size").is_some_and(|size| size == "tn");
    let art = crate::art::StoreArt::new(state.store.clone(), state.base_url.clone())
        .with_art_dir(state.enricher.art_dir().to_path_buf())
        .with_catalog(state.catalog.clone());
    let (izlaz, posteri) = {
        let katalog = state.catalog.read().await;
        let Some(cvor) = katalog.get(&id) else {
            return (StatusCode::NOT_FOUND, "nema takve mape").into_response();
        };
        let Some(mut izlaz) = art.kolaz_putanja(&id) else {
            return (StatusCode::NOT_FOUND, "nema predmemorije za slike").into_response();
        };
        if slicica {
            // Sličica za pločicu je kvadrat 160×160 — isti kolaž, manji.
            izlaz = izlaz.with_file_name(format!(
                "slicica-{}.jpg",
                izlaz.file_stem().map(|ime| ime.to_string_lossy().to_string()).unwrap_or_default()
            ));
        }
        let posteri: Vec<std::path::PathBuf> = art
            .posteri_iz_podstabla(cvor, &katalog, 4)
            .into_iter()
            .filter_map(|poster| {
                crate::art::serve(state.store.as_ref(), state.enricher.art_dir(), poster)
                    .map(|(putanja, _)| putanja)
            })
            .collect();
        (izlaz, posteri)
    };
    let najnoviji = posteri.iter().filter_map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok()).max();
    let kolaz_vrijeme = std::fs::metadata(&izlaz).and_then(|m| m.modified()).ok();
    let treba_nov = match (kolaz_vrijeme, najnoviji) {
        (None, _) => true,
        (Some(kolaz), Some(poster)) => poster > kolaz,
        _ => false,
    };
    let velicina = if slicica { DLNA_THUMB } else { 720 };
    if treba_nov && crate::art::napravi_kolaz(&posteri, &izlaz, velicina).is_none() && !izlaz.is_file() {
        // Nema iz cega sloziti kolaz: umjesto greske vratimo ugradjenu zadanu sliku.
        return axum::response::Redirect::temporary("/folder-tv.png").into_response();
    }
    match tokio::fs::read(&izlaz).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "image/jpeg".to_string()),
                (header::CACHE_CONTROL, "public, max-age=600".to_string()),
            ],
            bytes,
        )
            .into_response(),
        Err(greska) => (StatusCode::INTERNAL_SERVER_ERROR, greska.to_string()).into_response(),
    }
}
