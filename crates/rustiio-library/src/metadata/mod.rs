//! Posteri i metapodaci: red izvora koji pada s jednog na drugi.
//!
//! Redoslijed je namjeran — prvo ono što je lokalno i točno, pa službeni API
//! ako imamo ključ, pa keyless javni izvori:
//!
//! 1. `poster.jpg` / `folder.jpg` / `<film>.jpg` uz datoteku (vidi `local`)
//! 2. TMDB s ključem (API v3 ili v4 token)
//! 3. TMDB bez ključa (web stranica + `media.themoviedb.org`)
//! 4. Wikipedia (`pageimages` s `pilicense=any` — bez toga posteri ne izlaze)
//! 5. TVmaze (serije), Cover Art Archive (glazba)
//!
//! Ništa se ne dohvaća samo zato što može: bez pronađenog postera nema upisa.

pub mod cache;
pub mod enrich;
pub mod keyless;
pub mod local;
pub mod pacing;
pub mod tmdb;

use std::path::PathBuf;

/// Što tražimo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    /// Očišćen naslov ("Sicario", "Dark Matter").
    pub title: String,
    /// Godina ako se da izvući iz imena datoteke.
    pub year: Option<u32>,
    /// Serija ili film (TVmaze radi samo serije).
    pub is_series: bool,
}

/// Odakle je poster došao.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Local,
    Tmdb,
    TmdbWeb,
    Wikipedia,
    Tvmaze,
    CoverArt,
}

impl Source {
    /// Kratko ime za log i bazu.
    pub fn as_str(&self) -> &'static str {
        match self {
            Source::Local => "local",
            Source::Tmdb => "tmdb",
            Source::TmdbWeb => "tmdb-web",
            Source::Wikipedia => "wikipedia",
            Source::Tvmaze => "tvmaze",
            Source::CoverArt => "coverart",
        }
    }
}

/// Nađeni poster (još nije na disku).
#[derive(Debug, Clone)]
pub struct Found {
    pub source: Source,
    pub url: String,
    pub bytes: Vec<u8>,
    pub extension: &'static str,
}

/// Poster koji je završio u kešu (ili je već tamo bio).
#[derive(Debug, Clone)]
pub struct Poster {
    pub path: PathBuf,
    /// Odakle je došao; `None` znači da je već bio u kešu.
    pub source: Option<Source>,
    pub bytes: usize,
}

/// Ishod traženja sličice epizode.
///
/// Razlika `Missing` / `Unknown` je bitna: `Missing` se pamti (`still = 'none'`,
/// epizoda se više ne pita), a `Unknown` se ne pamti — mrežni promašaj ne smije
/// zauvijek ostaviti epizodu bez sličice.
#[derive(Debug, Clone)]
pub enum StillOutcome {
    Found(Poster),
    Missing,
    Unknown,
}

/// Širina sličice epizode (`w300` = 16:9 kadar, dovoljno za popis na TV-u).
pub const STILL_WIDTH: &str = "w300";

/// Red izvora: lokalno → TMDB (ključ ili web) → Wikipedia → TVmaze → Cover Art Archive.
pub use enrich::{
    PassSummary, forget_video_posters, forget_video_stills, run_pass, run_still_pass, run_until_done,
    stills_until_done,
};

use crate::store::titles::ResolvedTitle;

pub struct Enricher {
    agent: ureq::Agent,
    api_key: Option<String>,
    art_dir: PathBuf,
    width: String,
}

impl Enricher {
    /// `art_dir` je mapa s kešom (`<config_dir>/art`).
    ///
    /// `ip_family` je tekst iz configa (`ipv4` / `ipv6` / `any`). Na mrezama s
    /// polomljenim IPv6-om `ipv4` je razlika izmedju "radi" i "visi 20 s po
    /// zahtjevu", pa se vrijednost logira pri stvaranju.
    pub fn new(api_key: Option<String>, art_dir: PathBuf, ip_family: &str) -> Self {
        let family = parse_ip_family(ip_family);
        tracing::info!(ip_family = ?family, "mreza za dohvat postera");
        let config = ureq::Agent::config_builder()
            .ip_family(family)
            // Kratak connect timeout: mrtva adresa ne smije pojesti cijeli zahtjev.
            .timeout_connect(Some(std::time::Duration::from_secs(4)))
            .timeout_global(Some(std::time::Duration::from_secs(20)))
            // Redirect lanac ne smije biti beskonacan ni voditi daleko od trazenog hosta.
            .max_redirects(3)
            .user_agent(keyless::USER_AGENT)
            .build();
        let normalized = api_key.map(|key| key.trim().to_string()).filter(|key| !key.is_empty());
        Self { agent: config.into(), api_key: normalized, art_dir, width: tmdb::DEFAULT_WIDTH.to_string() }
    }

    /// Ključ iz okoline (`TMDB_API_KEY`); prazno znači "radi bez ključa".
    pub fn from_env(art_dir: PathBuf, ip_family: &str) -> Self {
        Self::new(std::env::var("TMDB_API_KEY").ok(), art_dir, ip_family)
    }

    pub fn has_api_key(&self) -> bool {
        self.api_key.is_some()
    }

    pub fn art_dir(&self) -> &std::path::Path {
        &self.art_dir
    }

    /// Poster za konkretnu video datoteku: keš → uz datoteku → mreža.
    pub fn poster_for(&self, item_id: i64, video: &std::path::Path) -> Option<Poster> {
        if let Some(path) = cache::existing(&self.art_dir, item_id) {
            return Some(Poster { bytes: 0, path, source: None });
        }
        if let Some((found_at, bytes)) = local::find_local(video) {
            let extension = local::extension_of(&bytes);
            let path = cache::store(&self.art_dir, item_id, extension, &bytes).ok()?;
            tracing::info!(id = item_id, from = %found_at.display(), "poster uz datoteku");
            return Some(Poster { path, source: Some(Source::Local), bytes: bytes.len() });
        }
        let stem = video.file_stem()?.to_str()?;
        self.poster_for_query(item_id, &guess_title(stem))
    }

    /// Godina iz imena datoteke (`Fall.2.2026.1080p…` → 2026).
    pub fn year_of_sample(&self, sample: &std::path::Path) -> Option<u32> {
        let stem = sample.file_stem()?.to_str()?;
        guess_title(stem).year
    }

    /// Riješi naslov u kanonski ID (pretraga + provjera naslova i godine).
    ///
    /// ID se pamti u bazi, pa se poster nakon toga vuče **po ID-u** — nikad više
    /// pogrešna slika zbog toga što je pretraga po imenu vratila tuđi naslov.
    pub fn resolve_title(
        &self,
        sample: &std::path::Path,
        title: &str,
        is_series: bool,
    ) -> Option<ResolvedTitle> {
        if title.trim().is_empty() {
            return None;
        }
        let stem = sample.file_stem()?.to_str()?;
        let mut query = guess_title(stem);
        // Serijal: ime iz baze je čisto (`Slow Horses`). Film: ime datoteke je
        // čišće od naslova u bazi (`The Fix (2026)` bi pokvarilo pretragu).
        if is_series || query.title.trim().is_empty() {
            query.title = title.trim().to_string();
        }
        query.is_series = is_series;
        let (kind, hit, _source) = tmdb::find(&self.agent, &query, self.api_key.as_deref())?;
        if !tmdb::titles_match(&query.title, &hit.title, query.year, hit.year) {
            tracing::warn!(
                trazeno = %query.title,
                nadjeno = %hit.title,
                trazena_godina = ?query.year,
                nadjena_godina = ?hit.year,
                "pogodak se ne poklapa — ID se ne pamti"
            );
            return None;
        }
        Some(ResolvedTitle {
            kind,
            provider: "tmdb".to_string(),
            provider_id: hit.id,
            title: hit.title,
            year: hit.year,
        })
    }

    /// Poster **točno po ID-u** zapisa kod izvora.
    pub fn poster_by_id(&self, item_id: i64, resolved: &ResolvedTitle) -> Option<Poster> {
        if let Some(path) = cache::existing(&self.art_dir, item_id) {
            return Some(Poster { bytes: 0, path, source: None });
        }
        let gallery = tmdb::gallery_best_poster(
            &self.agent,
            &resolved.kind,
            &resolved.provider_id,
            self.api_key.as_deref(),
        );
        // Ako TMDB nema ni jedan plakat s glasom zajednice, TVmaze ima kurirani
        // plakat serije — bolje to nego tuđa slika s nula glasova.
        let found = match gallery {
            Some((_, 0)) => {
                let mut query = guess_title(&resolved.title);
                query.title = resolved.title.clone();
                query.year = resolved.year;
                query.is_series = resolved.kind == "tv";
                keyless::tvmaze_poster(&self.agent, &query).or_else(|| {
                    tmdb::poster_by_id(
                        &self.agent,
                        &resolved.kind,
                        &resolved.provider_id,
                        self.api_key.as_deref(),
                        &self.width,
                    )
                })?
            }
            _ => tmdb::poster_by_id(
                &self.agent,
                &resolved.kind,
                &resolved.provider_id,
                self.api_key.as_deref(),
                &self.width,
            )?,
        };
        if !cache::is_image(&found.bytes) {
            tracing::warn!(provider_id = %resolved.provider_id, url = %found.url, "dohvaceno nije slika");
            return None;
        }
        let path = cache::store(&self.art_dir, item_id, found.extension, &found.bytes).ok()?;
        tracing::info!(
            id = item_id,
            provider_id = %resolved.provider_id,
            naslov = %resolved.title,
            godina = ?resolved.year,
            source = found.source.as_str(),
            "poster po ID-u"
        );
        Some(Poster { path, source: Some(found.source), bytes: found.bytes.len() })
    }

    /// Slika koja stoji uz samu datoteku (bez mreže) — namjerno stavljena, zato prva.
    pub fn poster_local(&self, item_id: i64, sample: &std::path::Path) -> Option<Poster> {
        if let Some(path) = cache::existing(&self.art_dir, item_id) {
            return Some(Poster { bytes: 0, path, source: None });
        }
        let (found_at, bytes) = local::find_local(sample)?;
        let extension = local::extension_of(&bytes);
        let path = cache::store(&self.art_dir, item_id, extension, &bytes).ok()?;
        tracing::info!(id = item_id, from = %found_at.display(), "poster uz datoteku");
        Some(Poster { path, source: Some(Source::Local), bytes: bytes.len() })
    }

    /// Poster za **cijelu seriju**: jedna slika za sve epizode i sezone.
    ///
    /// Traži se po imenu serijala (ne po imenu epizode): u nazivu epizode su i
    /// kvaliteta i release pa upit lako promaši i vrati tuđu sliku — zato su
    /// dosad epizode iste serije imale svaka svoju, pogrešnu.
    pub fn poster_for_series(
        &self,
        item_id: i64,
        sample: &std::path::Path,
        series_title: &str,
    ) -> Option<Poster> {
        if let Some(path) = cache::existing(&self.art_dir, item_id) {
            return Some(Poster { bytes: 0, path, source: None });
        }
        if let Some((found_at, bytes)) = local::find_local(sample) {
            let extension = local::extension_of(&bytes);
            let path = cache::store(&self.art_dir, item_id, extension, &bytes).ok()?;
            tracing::info!(id = item_id, from = %found_at.display(), "poster serijala uz datoteku");
            return Some(Poster { path, source: Some(Source::Local), bytes: bytes.len() });
        }
        let stem = sample.file_stem()?.to_str()?;
        let mut query = guess_title(stem);
        query.title = series_title.trim().to_string();
        query.is_series = true;
        self.poster_for_query(item_id, &query)
    }

    /// Zaboravi keširanu sliku objekta (prije ponovnog dohvaćanja postera).
    pub fn forget(&self, item_id: i64) {
        let _ = cache::remove(&self.art_dir, item_id);
    }

    /// Zaboravi i sličicu epizode (`art/<id>-still.jpg`).
    pub fn forget_still(&self, item_id: i64) {
        let _ = cache::remove_still(&self.art_dir, item_id);
    }

    /// Sličica (kadar) **epizode** — po ID-u serijala, nikad po imenu epizode.
    ///
    /// Plakat serijala ostaje netaknut (`items.poster`); ovo je druga slika,
    /// `items.still`. Tako TV u popisu epizoda vidi kadar, a kartica serije i
    /// dalje nosi plakat.
    pub fn episode_still(
        &self,
        item_id: i64,
        resolved: &ResolvedTitle,
        season: i64,
        episode: i64,
    ) -> StillOutcome {
        if resolved.kind != "tv" {
            return StillOutcome::Missing;
        }
        if let Some(path) = cache::existing_still(&self.art_dir, item_id) {
            return StillOutcome::Found(Poster { bytes: 0, path, source: None });
        }
        match tmdb::episode_still(
            &self.agent,
            &resolved.provider_id,
            season,
            episode,
            self.api_key.as_deref(),
            STILL_WIDTH,
        ) {
            Ok(Some(found)) if cache::is_image(&found.bytes) => {
                let Ok(path) = cache::store_still(&self.art_dir, item_id, found.extension, &found.bytes)
                else {
                    return StillOutcome::Unknown;
                };
                tracing::info!(
                    id = item_id,
                    provider_id = %resolved.provider_id,
                    sezona = season,
                    epizoda = episode,
                    "slicica epizode po ID-u"
                );
                StillOutcome::Found(Poster { path, source: Some(found.source), bytes: found.bytes.len() })
            }
            Ok(Some(found)) => {
                tracing::warn!(id = item_id, url = %found.url, "dohvacena slicica nije slika");
                StillOutcome::Unknown
            }
            Ok(None) => StillOutcome::Missing,
            Err(()) => StillOutcome::Unknown,
        }
    }

    /// Poster za naslov (film, serija ili album).
    pub fn poster_for_query(&self, item_id: i64, query: &Query) -> Option<Poster> {
        if query.title.trim().is_empty() {
            return None;
        }
        if let Some(path) = cache::existing(&self.art_dir, item_id) {
            return Some(Poster { bytes: 0, path, source: None });
        }

        let found = tmdb::poster(&self.agent, query, self.api_key.as_deref(), &self.width)
            .or_else(|| keyless::wikipedia_poster(&self.agent, query))
            .or_else(|| keyless::tvmaze_poster(&self.agent, query))
            .or_else(|| keyless::coverart_poster(&self.agent, query))
            .inspect(|found| {
                tracing::debug!(title = %query.title, source = found.source.as_str(), "izvor postera")
            })
            .or_else(|| {
                // Nijedan izvor nije nasao nista — u `debug` logu se vidi tocno koji je upit bio.
                tracing::debug!(
                    title = %query.title,
                    year = ?query.year,
                    series = query.is_series,
                    tmdb_key = self.api_key.is_some(),
                    "nijedan izvor nije nasao poster"
                );
                None
            })?;

        if !cache::is_image(&found.bytes) {
            tracing::warn!(title = %query.title, url = %found.url, "dohvaceno nije slika");
            return None;
        }
        let path = cache::store(&self.art_dir, item_id, found.extension, &found.bytes).ok()?;
        tracing::info!(
            id = item_id,
            title = %query.title,
            source = found.source.as_str(),
            bytes = found.bytes.len(),
            "poster dohvacen"
        );
        Some(Poster { path, source: Some(found.source), bytes: found.bytes.len() })
    }
}

/// Očisti ime datoteke u naslov i godinu.
///
/// Ulaz su imena kakva stvarno dolaze s diska:
/// `Sicario.2015.1080p.BluRay.x264-[YTS.AM].mkv`, `Dark.Matter.S02E03.1080p.x265-ELiTE.mkv`,
/// `Zestoki.Decki.2016.HRTV.mp4`.
pub fn guess_title(stem: &str) -> Query {
    // Podnesi i puno ime datoteke i samo stem.
    let without_extension = match stem.rsplit_once('.') {
        Some((head, tail))
            if !head.is_empty()
                && matches!(
                    tail.to_lowercase().as_str(),
                    "mkv"
                        | "mp4"
                        | "avi"
                        | "m4v"
                        | "mov"
                        | "ts"
                        | "mpg"
                        | "mpeg"
                        | "flv"
                        | "webm"
                        | "mp3"
                        | "flac"
                        | "m4a"
                        | "ogg"
                ) =>
        {
            head
        }
        _ => stem,
    };
    let normalized = without_extension.replace(['_', '.'], " ");
    let mut is_series = false;
    let mut year = None;
    let mut title_words: Vec<&str> = Vec::new();

    for word in normalized.split_whitespace() {
        let trimmed = word.trim_matches(|c: char| !c.is_alphanumeric());
        let lower = trimmed.to_lowercase();

        // Oznaka epizode: S01E03 / s01e03 / 1x03.
        if rustiio_library_series_episode(&lower) {
            is_series = true;
            continue;
        }
        if year.is_none() && trimmed.len() == 4 && trimmed.chars().all(|c| c.is_ascii_digit()) {
            let parsed: u32 = trimmed.parse().unwrap_or(0);
            if (1900..=2100).contains(&parsed) {
                year = Some(parsed);
                continue;
            }
        }
        // Nakon godine u imenu datoteke dolazi samo izdanje/kanal (`2016 HRTV`),
        // osim ako je godina ujedno i cijeli naslov (`1917`).
        if year.is_some() && !title_words.is_empty() {
            continue;
        }
        if is_noise(&lower) {
            continue;
        }
        title_words.push(trimmed);
    }

    Query { title: title_words.join(" ").trim().to_string(), year, is_series }
}

/// `S01E03`, `s1e3`, `1x03` — ista logika kao u `series`, ali bez ovisnosti o njoj.
fn rustiio_library_series_episode(word: &str) -> bool {
    let lower = word.to_lowercase();
    if let Some((season, rest)) = lower.split_once('x') {
        if !season.is_empty()
            && season.chars().all(|c| c.is_ascii_digit())
            && !rest.is_empty()
            && rest.chars().all(|c| c.is_ascii_digit())
        {
            return true;
        }
    }
    let Some(start) = lower.find('s') else { return false };
    let rest = &lower[start + 1..];
    let Some(episode_at) = rest.find('e') else { return false };
    let season = &rest[..episode_at];
    let episode = &rest[episode_at + 1..];
    !season.is_empty()
        && !episode.is_empty()
        && season.chars().all(|c| c.is_ascii_digit())
        && episode.chars().all(|c| c.is_ascii_digit())
}

/// Release-šum koji ne ide u naslov.
fn is_noise(word: &str) -> bool {
    const NOISE: [&str; 24] = [
        "1080p", "720p", "2160p", "480p", "4k", "uhd", "bluray", "blu", "ray", "webrip", "web", "dl",
        "hdrip", "brrip", "dvdrip", "x264", "x265", "h264", "h265", "hevc", "aac", "ac3", "dts", "remux",
    ];
    if NOISE.contains(&word) {
        return true;
    }
    // `x265-ELiTE`, `h264-successfulcrab` — grupa je zalijepljena za oznaku kodeka.
    if let Some((codec, _group)) = word.split_once('-') {
        if NOISE.contains(&codec) {
            return true;
        }
    }
    // Kanal/grupa: `[YTS.AM]`, `-ELiTE`, `EZTVx.to`, `www.YTS.MX`.
    // NE gledati samo zavrsetak (`am`/`mx`): tako bi `Dream`, `Team`, `Steam`,
    // `Amsterdam` ispali iz naslova i pretraga postera bi promasila.
    word.contains('.')
        || word.contains('[')
        || word.contains(']')
        || word.starts_with("www")
        || word.starts_with('-')
}

/// Je li URL bezbedan za dohvat slike iz vanjskog izvora: samo http(s), i to
/// javni host (bez localhosta, loopbacka, link-localea i `0.0.0.0`).
///
/// URL slike dolazi iz JSON-a trece strane (Wikipedia/TVmaze/Cover Art/TMDB), pa
/// bez ove provjere kompromitovan odgovor moze natjerati server da gadja LAN.
pub fn safe_image_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) else {
        return false;
    };
    if rest.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        stripped.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    let lower = host.to_ascii_lowercase();
    if lower.is_empty() || lower == "localhost" || lower.ends_with(".localhost") || lower.ends_with(".local")
    {
        return false;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        let zabranjeno = match ip {
            std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_link_local() || v4.is_unspecified(),
            std::net::IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified(),
        };
        if zabranjeno {
            return false;
        }
    }
    true
}

/// Tekst iz configa u obitelj adresa (`ipv4` je zadano).
pub fn parse_ip_family(value: &str) -> ureq::config::IpFamily {
    match value.trim().to_ascii_lowercase().as_str() {
        "ipv4" | "4" | "v4" => ureq::config::IpFamily::Ipv4Only,
        "ipv6" | "6" | "v6" => ureq::config::IpFamily::Ipv6Only,
        _ => ureq::config::IpFamily::Any,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_movie_file_names() {
        let query = guess_title("Sicario.2015.1080p.BluRay.x264-[YTS.AM]");
        assert_eq!(query.title, "Sicario");
        assert_eq!(query.year, Some(2015));
        assert!(!query.is_series);

        let hr = guess_title("Zestoki.Decki.2016.HRTV.mp4");
        assert_eq!(hr.title, "Zestoki Decki");
        assert_eq!(hr.year, Some(2016));
    }

    #[test]
    fn recognizes_series_and_keeps_title() {
        let query = guess_title("Dark.Matter.S02E03.1080p.x265-ELiTE");
        assert_eq!(query.title, "Dark Matter");
        assert!(query.is_series);
        assert_eq!(query.year, None);

        let other = guess_title("dark.matter.2024.s01e06.1080p.web.h264-successfulcrab");
        assert_eq!(other.title, "dark matter");
        assert!(other.is_series);
        assert_eq!(other.year, Some(2024));

        assert!(guess_title("Serija 1x03.avi").is_series);
    }

    #[test]
    fn title_without_noise_stays_untouched() {
        let query = guess_title("Test Film (2026)");
        assert_eq!(query.title, "Test Film");
        assert_eq!(query.year, Some(2026));
    }
}

#[cfg(test)]
mod url_tests {
    use super::safe_image_url;

    #[test]
    fn image_urls_must_be_public_http() {
        assert!(safe_image_url("https://image.tmdb.org/t/p/w500/abc.jpg"));
        assert!(safe_image_url("https://upload.wikimedia.org/x.png"));
        assert!(!safe_image_url("file:///etc/passwd"));
        assert!(!safe_image_url("http://127.0.0.1:8200/api/restart"));
        assert!(!safe_image_url("http://localhost/x"));
        assert!(!safe_image_url("http://169.254.169.254/latest/meta-data"));
        assert!(!safe_image_url("http://[::1]/x"));
        assert!(!safe_image_url("https://example.com/a b.png"));
    }
}
