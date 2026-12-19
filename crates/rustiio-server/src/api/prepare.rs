//! Priprema videa za uredjaje koji ne podnose sve — s **redom** za poslove.
//!
//! - [`api_prepare_ac3`] — DD+/eac3 zvuk u AC-3 2ch (slika se kopira)
//! - [`api_prepare_titles`] — vanjski `hr`/`en` titlovi **u kontejner** (slika i zvuk se kopiraju)
//! - [`api_status`] — cijeli red: sto ceka, sto radi, sto je gotovo, sto je palo
//!
//! Zasto titlovi u kontejner: Samsung preko DLNA cita **samo jedan** vanjski titl
//! (`sec:CaptionInfoEx`), pa se iz vanjskih `.hr.srt`/`.en.srt` ne moze birati jezik.
//! Kao **staze u MKV-u** oba se vide u izborniku titlova na televizoru i mogu se
//! mijenjati u toku gledanja.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::state::AppState;

/// Vrsta posla — po njoj radnik zna sto pokrece.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Vrsta {
    /// Zvuk u AC-3 2ch (za TV-e koji ne pustaju DD+ u MKV-u).
    Ac3,
    /// Vanjski `hr`/`en` titlovi kao staze u kontejneru.
    Titlovi,
    /// Cijeli fajl pretvoren u ono sto TV pusta iz fajla (H.264 8-bit + AC-3 2ch + titlovi).
    Tv,
}

impl Vrsta {
    fn oznaka(self) -> &'static str {
        match self {
            Vrsta::Ac3 => "ac3",
            Vrsta::Titlovi => "titlovi",
            Vrsta::Tv => "tv",
        }
    }
}

/// Jedan posao u redu.
#[derive(Clone, serde::Serialize)]
pub struct Posao {
    pub id: String,
    pub title: String,
    pub out: String,
    /// `ceka` | `radi` | `gotovo` | `greska`
    pub state: String,
    pub message: String,
    /// Redni broj prijave — za stabilan poredak u prikazu.
    pub redni: u64,
    /// `ac3` ili `titlovi`.
    pub vrsta: String,
}

fn red() -> &'static Mutex<VecDeque<Posao>> {
    static R: OnceLock<Mutex<VecDeque<Posao>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn sljedeci_redni() -> u64 {
    static N: OnceLock<AtomicU64> = OnceLock::new();
    N.get_or_init(|| AtomicU64::new(1)).fetch_add(1, Ordering::Relaxed)
}

/// Vrti li radnik (jedan po procesu).
static RADNIK_ZIV: AtomicBool = AtomicBool::new(false);

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/prepare/ac3", post(api_prepare_ac3))
        .route("/api/prepare/tv", post(api_prepare_tv))
        .route("/api/prepare/titles", post(api_prepare_titles))
        .route("/api/prepare/titles/all", post(api_prepare_all_titles))
        .route("/api/prepare/status", get(api_status))
}

#[derive(Debug, Deserialize)]
struct PrepareBody {
    /// ID objekta iz knjiznice (isti ID koji vidi TV).
    id: String,
}

/// `GET /api/prepare/status` — cijeli red + sazetak za UI.
async fn api_status() -> Response {
    let poslovi: Vec<Posao> = red().lock().map(|r| r.iter().cloned().collect()).unwrap_or_default();
    let ceka = poslovi.iter().filter(|p| p.state == "ceka").count();
    let radi = poslovi.iter().any(|p| p.state == "radi");
    Json(json!({ "ok": true, "poslovi": poslovi, "ceka": ceka, "radi": radi })).into_response()
}

/// `POST /api/prepare/ac3` — stavi u red za konverziju zvuka (jedan po jedan).
async fn api_prepare_ac3(State(state): State<AppState>, Json(body): Json<PrepareBody>) -> Response {
    ubaci_u_red(state, body.id, Vrsta::Ac3).await
}

/// `POST /api/prepare/tv` — ISKLJUCENO: konverzija je prepisala original (2026-12-06).
///
/// Posao se ne pokrece dok se ne dokaze da izlazna putanja ne moze pasti na izvor.
async fn api_prepare_tv(State(_state): State<AppState>, Json(_body): Json<PrepareBody>) -> Response {
    Json(json!({
        "ok": false,
        "greska": "Priprema TV kopije je iskljucena — konverzija je jednom prepisala original. Radi se na premotavanju zivog streama."
    }))
    .into_response()
}

/// `POST /api/prepare/titles` — stavi u red da se `hr`/`en` titlovi ugrade u kontejner.
async fn api_prepare_titles(State(state): State<AppState>, Json(body): Json<PrepareBody>) -> Response {
    ubaci_u_red(state, body.id, Vrsta::Titlovi).await
}

/// `POST /api/prepare/titles/all` — svi video zapisi koji imaju vanjske `hr`/`en` titlove
/// a nemaju ih ugradjene. Poslovi idu u red (jedan po jedan).
async fn api_prepare_all_titles(State(state): State<AppState>) -> Response {
    let kandidati: Vec<(String, PathBuf, String)> = {
        let catalog = state.catalog.read().await;
        catalog
            .nodes()
            .filter(|node| !node.is_container())
            .filter(|node| node.subtitles.iter().any(|staza| staza.path().is_some()))
            .map(|node| (node.id.clone(), node.path.clone(), node.title.clone()))
            .collect()
    };

    let ffprobe = ffprobe_path(&state);
    let mut ubaceno = 0usize;
    let mut preskoceno = 0usize;
    for (id, putanja, naslov) in kandidati {
        // Preskoci sto je vec ugradjeno (drugo pokretanje bi dodalo duple staze).
        if vanjski_titlovi(&putanja).iter().all(|(_, jezik)| ima_ugradjeni(&ffprobe, &putanja, jezik)) {
            preskoceno += 1;
            continue;
        }
        if u_red(&id, &putanja, &naslov, Vrsta::Titlovi).is_ok() {
            ubaceno += 1;
        } else {
            preskoceno += 1;
        }
    }
    if ubaceno > 0 {
        pokreni_radnika(state);
    }

    Json(json!({
        "ok": true,
        "ubaceno": ubaceno,
        "preskoceno": preskoceno,
        "poruka": format!("U redu: {ubaceno} naslova, preskoceno {preskoceno}.")
    }))
    .into_response()
}

/// Upis u red (bez provjera nad izvorom) — vrati izlaznu putanju i poziciju.
fn u_red(id: &str, putanja: &Path, naslov: &str, vrsta: Vrsta) -> Result<(String, usize), String> {
    let mut r = red().lock().map_err(|_| "Red je zakljucan.".to_string())?;
    // Stari gotovi/pali poslovi se sklanjaju da red ne raste zauvek (in-memory).
    while r.len() >= 100 {
        match r.iter().position(|p| p.state == "gotovo" || p.state == "greska") {
            Some(index) => {
                r.remove(index);
            }
            None => break,
        }
    }
    if r.iter().any(|p| p.id == id && p.vrsta == vrsta.oznaka() && (p.state == "ceka" || p.state == "radi")) {
        return Err("Taj naslov je vec u redu.".to_string());
    }
    let izlaz = match vrsta {
        Vrsta::Ac3 => putanja.with_file_name(izlazno_ime(putanja)).display().to_string(),
        Vrsta::Tv => putanja.with_file_name(izlazno_ime_tv(putanja)).display().to_string(),
        // Titlovi se ugradjuju u isti fajl (privremeno ime, pa zamjena).
        Vrsta::Titlovi => privremeno_ime(putanja).display().to_string(),
    };
    // Nikad ne pisati preko izvora i nikad preko postojeceg fajla — greska u putanji
    // bi prepisala original (desilo se 2026-12-06: `.TV.mkv` je zavrsio kao `.mkv`).
    if Path::new(&izlaz) == putanja {
        return Err("izlazna putanja je ista kao izvor — posao odbijen".to_string());
    }
    if Path::new(&izlaz).exists() {
        return Err(format!("izlaz vec postoji: {}", ime_datoteke(Path::new(&izlaz))));
    }
    r.push_back(Posao {
        id: id.to_string(),
        title: naslov.to_string(),
        out: izlaz.clone(),
        state: "ceka".into(),
        message: String::new(),
        redni: sljedeci_redni(),
        vrsta: vrsta.oznaka().to_string(),
    });
    let pozicija = r.iter().filter(|p| p.state == "ceka").count();
    Ok((izlaz, pozicija))
}

/// Provjere + upis u red za jedan naslov (zajednicko za sve vrste poslova).
async fn ubaci_u_red(state: AppState, id: String, vrsta: Vrsta) -> Response {
    // 1) putanja i naslov iz kataloga (nikad ne primamo putanju izvana)
    let (putanja, naslov) = {
        let catalog = state.catalog.read().await;
        match catalog.get(&id) {
            Some(node) if !node.is_container() => (node.path.clone(), node.title.clone()),
            _ => {
                return Json(json!({ "ok": false, "greska": "Nema takvog objekta u knjiznici." }))
                    .into_response();
            }
        }
    };
    if !putanja.is_file() {
        return Json(json!({ "ok": false, "greska": "Izvor nije datoteka." })).into_response();
    }

    // 2) sto posao trazi od izvora
    match vrsta {
        Vrsta::Ac3 => {
            let izlaz = putanja.with_file_name(izlazno_ime(&putanja));
            if izlaz.exists() {
                return Json(json!({
                    "ok": false,
                    "greska": format!("Kopija vec postoji: {}", ime_datoteke(&izlaz))
                }))
                .into_response();
            }
        }
        Vrsta::Tv => {
            let izlaz = putanja.with_file_name(izlazno_ime_tv(&putanja));
            if izlaz.exists() {
                return Json(json!({
                    "ok": false,
                    "greska": format!("TV kopija vec postoji: {}", ime_datoteke(&izlaz))
                }))
                .into_response();
            }
        }
        Vrsta::Titlovi => {
            let vanjski = vanjski_titlovi(&putanja);
            if vanjski.is_empty() {
                return Json(json!({
                    "ok": false,
                    "greska": "Uz ovaj video nema vanjskih .hr.srt/.en.srt titlova."
                }))
                .into_response();
            }
            // Vec ugradjeno (npr. posao je odradjen, pa se server restartao i red je prazan):
            // drugo pokretanje bi dodalo duple staze.
            let ffprobe = ffprobe_path(&state);
            if vanjski.iter().all(|(_, jezik)| ima_ugradjeni(&ffprobe, &putanja, jezik)) {
                return Json(json!({
                    "ok": false,
                    "greska": "Titlovi su vec u kontejneru — nema sto dodavati."
                }))
                .into_response();
            }
        }
    }

    // 3) u red — bez duplikata (isti naslov koji vec ceka ili se radi)
    let (izlaz, pozicija) = match u_red(&id, &putanja, &naslov, vrsta) {
        Ok(rezultat) => rezultat,
        Err(greska) => return Json(json!({ "ok": false, "greska": greska })).into_response(),
    };

    pokreni_radnika(state);

    Json(json!({
        "ok": true,
        "pozicija": pozicija,
        "title": naslov,
        "out": izlaz,
        "poruka": if pozicija > 1 {
            format!("U redu — {pozicija}. na redu.")
        } else {
            "Posao pocinje odmah.".to_string()
        }
    }))
    .into_response()
}

/// Jedan radnik za cijeli proces: uzima poslove iz reda i radi ih **jedan po jedan**.
fn pokreni_radnika(state: AppState) {
    if RADNIK_ZIV.swap(true, Ordering::SeqCst) {
        return; // vec vrti
    }
    tokio::spawn(async move {
        loop {
            // 1) uzmi sljedeci koji ceka i oznaci ga kao aktivnog
            // (bez .await dok je lock drzan — guard ne smije prijeci preko await-a)
            let posao = match red().lock() {
                Ok(mut r) => match r.iter_mut().find(|p| p.state == "ceka") {
                    Some(p) => {
                        p.state = "radi".into();
                        p.message = match p.vrsta.as_str() {
                            "titlovi" => "ugradjujem titlove u kontejner…".into(),
                            _ => "kopiram sliku, pretvaram zvuk u AC-3…".into(),
                        };
                        Some((p.id.clone(), p.out.clone(), p.vrsta.clone()))
                    }
                    None => None,
                },
                Err(_) => None,
            };

            let Some((id, izlaz, vrsta)) = posao else {
                tokio::time::sleep(Duration::from_millis(700)).await;
                continue;
            };

            // 2) odradi ga do kraja (jedan po jedan)
            let (novo_stanje, poruka) = match vrsta.as_str() {
                "titlovi" => obradi_titlove(&state, &id).await,
                "tv" => obradi_tv(&state, &id, &izlaz).await,
                _ => obradi(&state, &id, &izlaz).await,
            };

            if let Ok(mut r) = red().lock() {
                if let Some(p) = r.iter_mut().find(|p| p.id == id && p.vrsta == vrsta) {
                    p.state = novo_stanje;
                    p.message = poruka;
                }
            }

            // 3) knjiznica odmah vidi promjenu
            state.rescan().await;
        }
    });
}

/// Pokreni ffmpeg sa rokom: prekoracenje ubija proces i vraca gresku (posao ne visi zauvek).
fn izvrsi_sa_rokom(cmd: &mut std::process::Command, rok: Duration) -> Result<(bool, String), String> {
    use std::process::Stdio;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let log = std::env::temp_dir().join(format!(
        "rustiio-ffmpeg-{}-{}.log",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let fajl = std::fs::File::create(&log).map_err(|e| format!("log: {e}"))?;
    let stderr = fajl.try_clone().map_err(|e| format!("log: {e}"))?;
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::from(stderr));
    let mut child = cmd.spawn().map_err(|e| format!("ffmpeg se nije mogao pokrenuti: {e}"))?;
    drop(fajl);
    let pocetak = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if pocetak.elapsed() > rok {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = std::fs::remove_file(&log);
                    return Err(format!("ffmpeg je prekoracio rok ({} min)", rok.as_secs() / 60));
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(error) => {
                let _ = std::fs::remove_file(&log);
                return Err(format!("ffmpeg: {error}"));
            }
        }
    };
    let tekst = std::fs::read_to_string(&log).unwrap_or_default();
    let _ = std::fs::remove_file(&log);
    Ok((status.success(), tekst.trim().replace('\n', " ")))
}

/// Odradi AC-3 posao: ffmpeg (slika copy, zvuk ac3 2ch), pa titlovi + original u `.off`.
async fn obradi(state: &AppState, id: &str, izlaz: &str) -> (String, String) {
    let putanja = {
        let catalog = state.catalog.read().await;
        catalog.get(id).map(|node| node.path.clone())
    };
    let Some(izvor) = putanja else {
        return ("greska".into(), "objekt je u meduvremenu nestao iz knjiznice".into());
    };

    let Some(ffmpeg) = ffmpeg_path(state) else {
        return ("greska".into(), "Nema putanje do ffmpeg-a u configu.".into());
    };

    let ulaz = izvor.to_string_lossy().to_string();
    let izlaz_s = izlaz.to_string();
    let rezultat = tokio::task::spawn_blocking(move || {
        let mut naredba = std::process::Command::new(&ffmpeg);
        naredba
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-n", "-i"])
            .arg(&ulaz)
            .args(["-map", "0:v:0", "-map", "0:a:0?"])
            .args(["-c:v", "copy", "-c:a", "ac3", "-b:a", "192k", "-ac", "2"])
            .args(["-map_metadata", "0", "-f", "matroska"])
            .arg(&izlaz_s);
        izvrsi_sa_rokom(&mut naredba, Duration::from_secs(6 * 3600))
    })
    .await;

    let (uspjelo, poruka) = match rezultat {
        Ok(Ok((true, _))) => (true, "Gotovo.".to_string()),
        Ok(Ok((false, greska))) => {
            let _ = std::fs::remove_file(izlaz); // ne ostavljaj polovicnu datoteku
            (false, if greska.is_empty() { "ffmpeg nije uspio.".to_string() } else { greska })
        }
        Ok(Err(greska)) => {
            let _ = std::fs::remove_file(izlaz);
            (false, greska)
        }
        Err(error) => (false, format!("posao je prekinut: {error}")),
    };

    if !uspjelo {
        return ("greska".into(), poruka);
    }

    // titlovi uz kopiju (pa i ona ima hr/en kao original)
    let osnova = izvor.with_extension("").to_string_lossy().to_string();
    let izlaz_osnova = Path::new(izlaz).with_extension("").to_string_lossy().to_string();
    for jezik in ["hr", "en"] {
        let stari = format!("{osnova}.{jezik}.srt");
        if Path::new(&stari).is_file() {
            let _ = std::fs::copy(&stari, format!("{izlaz_osnova}.{jezik}.srt"));
        }
    }
    // original u `.off` — nema duplog videa u knjiznici
    if let Err(greska) = std::fs::rename(&izvor, format!("{osnova}.off")) {
        return (
            "greska".into(),
            format!("kopija je napravljena, ali original nije premjesten u .off: {greska}"),
        );
    }

    ("gotovo".into(), "Gotovo — kopija je u knjiznici, original je u .off.".into())
}

/// Odradi posao s titlovima: `hr`/`en` srt kao staze u kontejneru, pa zamjena fajla.
///
/// Fajl **zadrzava ime** (TV i korisnik vide isti naslov), a original se prepisuje
/// tek kad ffprobe potvrdi da su staze stvarno unutra — do tada je izvor netaknut.
async fn obradi_titlove(state: &AppState, id: &str) -> (String, String) {
    let putanja = {
        let catalog = state.catalog.read().await;
        catalog.get(id).map(|node| node.path.clone())
    };
    let Some(izvor) = putanja else {
        return ("greska".into(), "objekt je u meduvremenu nestao iz knjiznice".into());
    };
    let titlovi = vanjski_titlovi(&izvor);
    if titlovi.is_empty() {
        return ("greska".into(), "nema vanjskih hr/en titlova uz ovaj video".into());
    }
    let Some(ffmpeg) = ffmpeg_path(state) else {
        return ("greska".into(), "Nema putanje do ffmpeg-a u configu.".into());
    };
    let ffprobe = ffprobe_path(state);

    let privremeni = privremeno_ime(&izvor);
    // Broj postojecih titl-staza: nove idu iza njih, pa `-metadata:s:s:<n>` pogadja pravu.
    let postojecih = broj_titl_staza(&ffprobe, &izvor);
    let izvor_s = izvor.to_string_lossy().to_string();
    let izlaz_s = privremeni.to_string_lossy().to_string();
    let za_ffmpeg = titlovi.clone();
    // Fajl zadrzava ime, pa i kontejner mora ostati isti: MKV u matroska, MP4 u mp4
    // (tamo titlovi idu kao `mov_text`, jer MP4 ne nosi srt).
    let u_mkv = !matches!(
        izvor.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).as_deref(),
        Some("mp4") | Some("m4v") | Some("mov")
    );

    let rezultat = tokio::task::spawn_blocking(move || {
        let mut naredba = std::process::Command::new(&ffmpeg);
        naredba.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-n", "-i"]).arg(&izvor_s);
        for (putanja, _) in &za_ffmpeg {
            naredba.arg("-i").arg(putanja);
        }
        // Sve staze izvora (slika, zvuk, postojeci titlovi) + novi titlovi kao staze.
        naredba.args(["-map", "0", "-c", "copy"]);
        for (indeks, _) in za_ffmpeg.iter().enumerate() {
            naredba.arg("-map").arg(format!("{}", indeks + 1));
        }
        for (indeks, (_, jezik)) in za_ffmpeg.iter().enumerate() {
            let staza = postojecih + indeks;
            naredba
                .arg(format!("-metadata:s:s:{staza}"))
                .arg(format!("language={}", if *jezik == "hr" { "hrv" } else { "eng" }))
                .arg(format!("-metadata:s:s:{staza}"))
                .arg(format!("title={}", if *jezik == "hr" { "Croatian" } else { "English" }));
        }
        naredba.args(["-map_metadata", "0"]);
        if u_mkv {
            naredba.args(["-f", "matroska"]);
        } else {
            // MP4: sve titl-staze u `mov_text`, inace muxer odbije srt.
            naredba.args(["-c:s", "mov_text", "-movflags", "+faststart", "-f", "mp4"]);
        }
        naredba.arg(&izlaz_s);
        izvrsi_sa_rokom(&mut naredba, Duration::from_secs(1800))
    })
    .await;

    match rezultat {
        Ok(Ok((true, _))) => {}
        Ok(Ok((false, greska))) => {
            let _ = std::fs::remove_file(&privremeni);
            return (
                "greska".into(),
                if greska.is_empty() { "ffmpeg nije uspio.".to_string() } else { greska },
            );
        }
        Ok(Err(greska)) => {
            let _ = std::fs::remove_file(&privremeni);
            return ("greska".into(), greska);
        }
        Err(error) => {
            let _ = std::fs::remove_file(&privremeni);
            return ("greska".into(), format!("posao je prekinut: {error}"));
        }
    }

    // Provjera prije zamjene: izlaz mora imati sve stare staze + nove titlove.
    let ocekivano = postojecih + titlovi.len();
    let dobijeno = broj_titl_staza(&ffprobe, &privremeni);
    if dobijeno < ocekivano {
        let _ = std::fs::remove_file(&privremeni);
        return (
            "greska".into(),
            format!(
                "provjera nije prosla: titl-staza {dobijeno}, ocekivano {ocekivano} — original nije mijenjan"
            ),
        );
    }

    if let Err(error) = std::fs::rename(&privremeni, &izvor) {
        let _ = std::fs::remove_file(&privremeni);
        return ("greska".into(), format!("zamjena fajla nije uspjela: {error}"));
    }

    // Fajl je drugi (vise titl-staza) — ocisti ffprobe kes, inace naredni sken
    // vrati stari zapis i ugradjeni titlovi se ne vide.
    state.media_probe.forget(&izvor);

    (
        "gotovo".into(),
        format!(
            "Gotovo — {} titl-staza u kontejneru ({}).",
            dobijeno,
            titlovi.iter().map(|(_, j)| *j).collect::<Vec<_>>().join("+")
        ),
    )
}

/// Vanjski titlovi uz video, u redu `hr` pa `en` (samo oni koje Samsung moze prikazati).
fn vanjski_titlovi(video: &Path) -> Vec<(PathBuf, &'static str)> {
    let osnova = video.with_extension("");
    let osnova = osnova.to_string_lossy().to_string();
    let mut nadjeno = Vec::new();
    for jezik in ["hr", "en"] {
        let putanja = PathBuf::from(format!("{osnova}.{jezik}.srt"));
        if putanja.is_file() {
            nadjeno.push((putanja, jezik));
        }
    }
    nadjeno
}

/// Broj titl-staza u fajlu (`ffprobe`); 0 kad se ne moze procitati.
fn broj_titl_staza(ffprobe: &str, fajl: &Path) -> usize {
    let izlaz = std::process::Command::new(ffprobe)
        .args(["-v", "error", "-select_streams", "s", "-show_entries", "stream=index", "-of", "csv=p=0"])
        .arg(fajl)
        .output();
    match izlaz {
        Ok(out) if out.status.success() => {
            String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.trim().is_empty()).count()
        }
        _ => 0,
    }
}

/// Ima li fajl ugradjenu titl-stazu za jezik (`hr`/`hrv`, `en`/`eng`)?
///
/// Sluzi kao brana od duplih staza: drugi posao nad istim fajlom ne prolazi.
fn ima_ugradjeni(ffprobe: &str, fajl: &Path, jezik: &str) -> bool {
    let izlaz = std::process::Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "s",
            "-show_entries",
            "stream_tags=language",
            "-of",
            "csv=p=0",
        ])
        .arg(fajl)
        .output();
    let Ok(out) = izlaz else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|redak| redak.trim().to_ascii_lowercase().starts_with(jezik))
}

fn ffprobe_path(state: &AppState) -> String {
    let putanja = state.config.transcode.ffprobe_path.clone();
    if putanja.trim().is_empty() { "ffprobe".to_string() } else { putanja }
}

fn ffmpeg_path(state: &AppState) -> Option<String> {
    let putanja = state.config.transcode.ffmpeg_path.clone();
    if putanja.trim().is_empty() { None } else { Some(putanja) }
}

fn ime_datoteke(putanja: &Path) -> String {
    putanja.file_name().map(|ime| ime.to_string_lossy().to_string()).unwrap_or_default()
}

/// Ime izlaza za zadani izvor (koristi i test).
pub fn izlazno_ime(izvor: &Path) -> String {
    let ime = izvor.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    format!("{ime}.AC3.mkv")
}

/// Ime TV kopije: `<ime>.TV.mkv` — isti direktorij, pa knjiznica odmah vidi novi fajl.
pub fn izlazno_ime_tv(izvor: &Path) -> String {
    let ime = izvor.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    format!("{ime}.TV.mkv")
}

/// Odradi TV posao: **cijeli fajl** u H.264 8-bit + AC-3 2ch, sa `hr`/`en` titlovima kao stazama.
///
/// Zasto fajl, a ne zivi stream: Samsung na zivom transcode streamu **nema premotavanje
/// ni pauzu** (stream nema velicinu ni byte-range). Iz fajla sve to radi kao za original,
/// a titlovi idu kao staze pa su u izborniku oba jezika.
async fn obradi_tv(state: &AppState, id: &str, izlaz: &str) -> (String, String) {
    let putanja = {
        let catalog = state.catalog.read().await;
        catalog.get(id).map(|node| node.path.clone())
    };
    let Some(izvor) = putanja else {
        return ("greska".into(), "objekt je u meduvremenu nestao iz knjiznice".into());
    };
    let Some(ffmpeg) = ffmpeg_path(state) else {
        return ("greska".into(), "Nema putanje do ffmpeg-a u configu.".into());
    };
    let titlovi = vanjski_titlovi(&izvor);
    // Sirina iz izvora: H.264 level 4.1 ne dopusta vise od 1920 (9180 makroblokova puca).
    let (sirina, visina) = state
        .media_probe
        .get(&izvor)
        .and_then(|info| info.video.map(|video| (video.width, video.height)))
        .unwrap_or((0, 0));
    let treba_skalirati = sirina > 1920 || visina > 1080;

    let hw = state.sessions.hw();
    let hw_preferred = hw.preferred;
    let enkoder =
        rustiio_transcode::hwaccel::video_encoder(hw_preferred, "h264").unwrap_or("libx264").to_string();

    let ulaz = izvor.to_string_lossy().to_string();
    let izlaz_s = izlaz.to_string();
    let za_ffmpeg = titlovi.clone();
    // U zapisnik ide TOCNO sto ffmpeg dobiva: bez toga se ne vidi je li putanja izlaza
    // onakva kakva treba (2026-12-06 je izlaz zavrsio pod imenom originala).
    tracing::info!(izvor = %ulaz, izlaz = %izlaz_s, enkoder = %enkoder, "TV kopija: ffmpeg");

    let rezultat = tokio::task::spawn_blocking(move || {
        let mut args: Vec<String> = vec![
            "-nostdin".into(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-n".into(),
            "-i".into(),
            ulaz,
        ];
        for (putanja, _) in &za_ffmpeg {
            args.push("-i".into());
            args.push(putanja.to_string_lossy().to_string());
        }
        args.extend(["-map".into(), "0:v:0".into(), "-map".into(), "0:a:0?".into()]);
        for (indeks, (_, jezik)) in za_ffmpeg.iter().enumerate() {
            args.push("-map".into());
            args.push(format!("{}", indeks + 1));
            args.push(format!("-metadata:s:s:{indeks}"));
            args.push(format!("language={}", if *jezik == "hr" { "hrv" } else { "eng" }));
            args.push(format!("-metadata:s:s:{indeks}"));
            args.push(format!("title={}", if *jezik == "hr" { "Croatian" } else { "English" }));
        }
        args.extend(["-c:v".into(), enkoder.clone(), "-pix_fmt".into(), "yuv420p".into()]);
        if enkoder.contains("h264") {
            // Isto kao u zivom transcodeu: TV trazi High do levela 4.1.
            args.extend(["-profile:v".into(), "high".into(), "-level".into(), "4.1".into()]);
        }
        if treba_skalirati {
            args.extend(["-vf".into(), "scale=1920:-2".into()]);
        }
        let mut bitrate_args = rustiio_transcode::hwaccel::encoder_args(hw_preferred, 5000, false);
        args.append(&mut bitrate_args);
        args.extend(["-c:a".into(), "ac3".into(), "-b:a".into(), "192k".into(), "-ac".into(), "2".into()]);
        args.extend(["-c:s".into(), "srt".into(), "-map_metadata".into(), "0".into()]);
        args.extend(["-f".into(), "matroska".into(), izlaz_s.clone()]);

        let mut naredba = std::process::Command::new(&ffmpeg);
        naredba.args(&args);
        izvrsi_sa_rokom(&mut naredba, Duration::from_secs(6 * 3600))
    })
    .await;

    match rezultat {
        Ok(Ok((true, _))) => {}
        Ok(Ok((false, greska))) => {
            let _ = std::fs::remove_file(izlaz);
            return (
                "greska".into(),
                if greska.is_empty() { "ffmpeg nije uspio.".to_string() } else { greska },
            );
        }
        Ok(Err(greska)) => {
            let _ = std::fs::remove_file(izlaz);
            return ("greska".into(), greska);
        }
        Err(error) => {
            let _ = std::fs::remove_file(izlaz);
            return ("greska".into(), format!("posao je prekinut: {error}"));
        }
    }

    // Original u `.off` — knjiznica vidi samo TV kopiju, nema duplog naslova.
    let osnova = izvor.with_extension("").to_string_lossy().to_string();
    if let Err(greska) = std::fs::rename(&izvor, format!("{osnova}.off")) {
        return (
            "greska".into(),
            format!("TV kopija je napravljena, ali original nije premjesten u .off: {greska}"),
        );
    }
    state.media_probe.forget(&izvor);

    (
        "gotovo".into(),
        format!("Gotovo — {} je u knjiznici, original je u .off.", ime_datoteke(Path::new(izlaz))),
    )
}

/// Privremeno ime za ugrađivanje titlova (u istom direktoriju, pa `rename` radi).
pub fn privremeno_ime(izvor: &Path) -> PathBuf {
    let ime = ime_datoteke(izvor);
    izvor.with_file_name(format!(".{ime}.titlovi"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn izlaz_za_ac3_nosi_oznaku() {
        assert_eq!(izlazno_ime(Path::new("/filmovi/Film (2019).mkv")), "Film (2019).AC3.mkv");
    }

    #[test]
    fn privremeno_ime_je_skriveno_u_istoj_mapi() {
        let ime = privremeno_ime(Path::new("/filmovi/Film (2019).mkv"));
        assert_eq!(ime, PathBuf::from("/filmovi/.Film (2019).mkv.titlovi"));
    }

    #[test]
    fn vanjski_titlovi_idu_hr_pa_en() {
        let dir = std::env::temp_dir().join(format!("rustiio-prepare-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("Film.mkv");
        std::fs::write(&video, b"x").unwrap();
        std::fs::write(dir.join("Film.en.srt"), b"1").unwrap();
        std::fs::write(dir.join("Film.hr.srt"), b"1").unwrap();
        std::fs::write(dir.join("Film.de.srt"), b"1").unwrap();

        let titlovi = vanjski_titlovi(&video);
        let jezici: Vec<&str> = titlovi.iter().map(|(_, jezik)| *jezik).collect();
        assert_eq!(jezici, vec!["hr", "en"], "hr prvi, njemacki se ne nudi");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
