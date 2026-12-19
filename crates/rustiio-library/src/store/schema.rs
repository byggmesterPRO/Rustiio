//! Shema baze i migracije. SQL je na jednom mjestu — lakše ga je čitati i mijenjati.
//!
//! Pravilo: **stabilni id-evi**. `items.id` se dodjeljuje jednom i ne mijenja se
//! pri ponovnom skeniranju (upsert po `path`), jer watch-state i "nastavi gledati"
//! vise o tom id-u.

use rusqlite::Connection;

/// Verzija sheme; raste sa svakom izmjenom tablica (`PRAGMA user_version`).
pub const VERSION: i32 = 8;

/// v7 → v8: sličica epizode (`still`), odvojeno od postera serijala.
///
/// `poster` nosi **plakat serijala** (isti za sve epizode, po njemu serija i
/// sezona dobivaju sliku), a `still` sličicu same epizode — tako TV u popisu
/// epizoda vidi kadar, a kartica serije i dalje plakat. `'none'` znači
/// "provjereno, sličice nema" (prolaz je preskače).
const MIGRATION_V8: &str = r#"
ALTER TABLE items ADD COLUMN still TEXT;
"#;

/// v6 → v7: staze titlova iz kontejnera (`[{index, codec, language, label, forced…}]`).
/// `NULL` znaci "nije probano", `[]` znaci "probano, titlova nema" — po tome dopuna
/// zna sto jos treba probati.
const MIGRATION_V7: &str = r#"
ALTER TABLE items ADD COLUMN subtitles TEXT;
"#;

/// v1 → v2: dva stupca za poster (datoteka u kešu + odakle je došao).
const MIGRATION_V2: &str = r#"
ALTER TABLE items ADD COLUMN poster        TEXT;
ALTER TABLE items ADD COLUMN poster_source TEXT;
"#;

/// v4 → v5: dubina boje i profil video zapisa (`yuv420p10le`, `Main 10`).
///
/// Bez toga se 10-bit HEVC ne razlikuje od 8-bit — isti je kodek — pa odluka
/// o puštanju pošalje original TV-u koji ga ne može dekodirati.
const MIGRATION_V5: &str = r#"
ALTER TABLE items ADD COLUMN video_pix_fmt TEXT;
ALTER TABLE items ADD COLUMN video_profile TEXT;
"#;

/// v5 → v6: profil koji je korisnik *izabrao* za uređaj (prazno = automatski).
///
/// `profile_id` ostaje ono što je matcher pogodio; ovime korisnik može reći
/// „ovaj TV uvijek koristi ovaj profil" i to nadjačava prepoznavanje.
const MIGRATION_V6: &str = r#"
ALTER TABLE devices ADD COLUMN profile_choice TEXT NOT NULL DEFAULT '';
"#;

const SCHEMA_V1: &str = r#"
-- Mape koje skeniramo (labela + putanja + vrsta).
CREATE TABLE IF NOT EXISTS roots (
    id      INTEGER PRIMARY KEY,
    label   TEXT    NOT NULL,
    path    TEXT    NOT NULL UNIQUE,
    kind    TEXT    NOT NULL
);

-- Sve što je na disku: mape, video, audio, slike.
CREATE TABLE IF NOT EXISTS items (
    id            INTEGER PRIMARY KEY,
    root_id       INTEGER NOT NULL REFERENCES roots(id) ON DELETE CASCADE,
    parent_id     INTEGER REFERENCES items(id) ON DELETE CASCADE,
    path          TEXT    NOT NULL UNIQUE,
    kind          TEXT    NOT NULL,
    title         TEXT    NOT NULL,
    ext           TEXT    NOT NULL DEFAULT '',
    size          INTEGER NOT NULL DEFAULT 0,
    mtime         INTEGER NOT NULL DEFAULT 0,
    added_at      INTEGER NOT NULL DEFAULT 0,
    -- ffprobe (NULL dok se ne izmjeri)
    duration_ms   INTEGER,
    width         INTEGER,
    height        INTEGER,
    video_codec   TEXT,
    audio_codec   TEXT,
    audio_channels INTEGER,
    bitrate       INTEGER,
    probed_at     INTEGER,
    -- serije (iz imena datoteke)
    series        TEXT,
    season        INTEGER,
    episode       INTEGER
);

CREATE INDEX IF NOT EXISTS items_parent ON items(parent_id);
CREATE INDEX IF NOT EXISTS items_kind   ON items(kind);
CREATE INDEX IF NOT EXISTS items_series ON items(series, season, episode);

-- Pretraga po naslovu/putanji (FTS5, bez dijakritike za hrvatska slova).
CREATE VIRTUAL TABLE IF NOT EXISTS items_fts USING fts5(
    title,
    path,
    content='items',
    content_rowid='id',
    tokenize="unicode61 remove_diacritics 2"
);

CREATE TRIGGER IF NOT EXISTS items_fts_insert AFTER INSERT ON items BEGIN
    INSERT INTO items_fts(rowid, title, path) VALUES (new.id, new.title, new.path);
END;

CREATE TRIGGER IF NOT EXISTS items_fts_delete AFTER DELETE ON items BEGIN
    INSERT INTO items_fts(items_fts, rowid, title, path) VALUES ('delete', old.id, old.title, old.path);
END;

CREATE TRIGGER IF NOT EXISTS items_fts_update AFTER UPDATE OF title, path ON items BEGIN
    INSERT INTO items_fts(items_fts, rowid, title, path) VALUES ('delete', old.id, old.title, old.path);
    INSERT INTO items_fts(rowid, title, path) VALUES (new.id, new.title, new.path);
END;

-- Gdje je koji uređaj stao (ključ je UDN, a ako ga nema — User-Agent).
CREATE TABLE IF NOT EXISTS play_state (
    device      TEXT    NOT NULL,
    item_id     INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    position_ms INTEGER NOT NULL DEFAULT 0,
    duration_ms INTEGER,
    played      INTEGER NOT NULL DEFAULT 0,
    updated_at  INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (device, item_id)
);

CREATE INDEX IF NOT EXISTS play_state_recent ON play_state(device, updated_at DESC);

-- Uređaji koje smo vidjeli (capture: što su tražili, koji profil im je dodijeljen).
CREATE TABLE IF NOT EXISTS devices (
    key           TEXT PRIMARY KEY,
    user_agent    TEXT NOT NULL DEFAULT '',
    friendly_name TEXT NOT NULL DEFAULT '',
    profile_id    TEXT NOT NULL DEFAULT '',
    first_seen    INTEGER NOT NULL DEFAULT 0,
    last_seen     INTEGER NOT NULL DEFAULT 0,
    requests      INTEGER NOT NULL DEFAULT 0,
    streams       INTEGER NOT NULL DEFAULT 0
);
"#;

/// v3: zapamćeni ID naslova (TMDB id serijala/filma) — poster se vuče po ID-u,
/// bez ponovnog pogađanja naslova.
const MIGRATION_V3: &str = r#"
CREATE TABLE IF NOT EXISTS title_ids (
    scope        TEXT PRIMARY KEY,
    kind         TEXT NOT NULL,
    provider     TEXT NOT NULL,
    provider_id  TEXT NOT NULL,
    title        TEXT NOT NULL,
    year         INTEGER,
    resolved_at  INTEGER NOT NULL
);
"#;

/// v4: uz uređaje se pamte i IP te DLNA zaglavlja (stranica Uređaji čita i
/// ono što je viđeno prije zadnjeg dizanja servera).
const MIGRATION_V4: &str = r#"
ALTER TABLE devices ADD COLUMN ip      TEXT NOT NULL DEFAULT '';
ALTER TABLE devices ADD COLUMN headers TEXT NOT NULL DEFAULT '{}';
"#;

/// Otvori (ili napravi) bazu i primijeni migracije. Idempotentno.
pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    // WAL: čitanje ne blokira pisanje tijekom skena.
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;

    let current: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if current >= VERSION {
        return Ok(());
    }

    // Sve migracije i `user_version` u JEDNOJ transakciji: prekid usred migracije
    // (npr. posle `ALTER TABLE ... still`, prije upisa verzije) bi ostavio bazu koja
    // pri sledećem dizanju ponavlja isti `ADD COLUMN` i puca sa "duplicate column".
    let tx = conn.unchecked_transaction()?;

    if current < 1 {
        tx.execute_batch(SCHEMA_V1)?;
    }

    // v2: poster koji je server našao/dohvatio (`art/<id>.<ext>` u config mapi).
    if current < 2 {
        tx.execute_batch(MIGRATION_V2)?;
    }

    if current < 3 {
        tx.execute_batch(MIGRATION_V3)?;
    }

    if current < 4 {
        tx.execute_batch(MIGRATION_V4)?;
    }

    if current < 5 {
        tx.execute_batch(MIGRATION_V5)?;
    }

    if current < 6 {
        tx.execute_batch(MIGRATION_V6)?;
    }

    if current < 7 {
        tx.execute_batch(MIGRATION_V7)?;
    }

    if current < 8 {
        tx.execute_batch(MIGRATION_V8)?;
    }

    tx.pragma_update(None, "user_version", VERSION)?;
    tx.commit()?;
    Ok(())
}
