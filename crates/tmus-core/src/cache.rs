//! Офлайн-кэш: метаданные в SQLite, скачанные аудиофайлы — на диске.
//!
//! Офлайн заказан явно, а не «допилим потом»: в дороге сети нет, и без
//! этого плеер бесполезен ровно там, где нужен. Отсюда две части в одном
//! модуле — база нужна и чтобы найти скачанное, и чтобы решить, что
//! выкидывать при переполнении.
//!
//! В каждой таблице первичный ключ составной `(provider, id)`. Это не
//! педантизм, а прямое следствие главного правила проекта: строковый id
//! не уникален между провайдерами, и `ytmusic:x` с `soundcloud:x` —
//! разные записи. С ключом только по `id` вторая молча перетёрла бы
//! первую, а в UI это выглядело бы как «плейлист подменился».
//!
//! Модуль синхронный: `rusqlite` блокирует поток, и делать вид, что это
//! не так, оборачивая его в `async`, — обманывать вызывающего. Где его
//! крутить, решает демон.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::error::{CoreError, Result};
use crate::model::{ArtistRef, Playlist, PlaylistId, ProviderId, Rating, Track, TrackId};
use crate::paths::Paths;
use crate::protocol::CacheStats;

/// Локальная статистика прослушиваний трека для движка рекомендаций.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrackStat {
    pub play_count: u64,
    pub finish_count: u64,
    pub skip_count: u64,
    pub total_listen_ms: u64,
    pub last_played_at: i64,
}

/// Строка локального пула вкуса: трек + его оценка, статистика и время
/// последнего доступа к аудио-кэшу (если трек закэширован офлайн).
#[derive(Clone, Debug)]
pub struct TasteRecord {
    pub track: Track,
    pub rating: Option<Rating>,
    pub stat: Option<TrackStat>,
    pub cached_at: Option<i64>,
}

/// Схема. Идемпотентна: `Cache::open` вызывается на каждом старте, а
/// миграций пока нет — перезапись живых данных была бы их потерей.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS tracks (
    provider    TEXT    NOT NULL,
    id          TEXT    NOT NULL,
    title       TEXT    NOT NULL,
    -- JSON-массив: артистов бывает несколько, фиксированных колонок не
    -- хватит, и «feat.» уехал бы в title.
    artists     TEXT    NOT NULL,
    album       TEXT,
    duration_ms INTEGER,
    art_url     TEXT,
    page_url    TEXT,
    updated_at  INTEGER NOT NULL,
    artist_id   TEXT,
    artist_refs TEXT,
    album_id    TEXT,
    plays       INTEGER,
    year        TEXT,
    PRIMARY KEY (provider, id)
);

CREATE TABLE IF NOT EXISTS playlists (
    provider    TEXT    NOT NULL,
    id          TEXT    NOT NULL,
    title       TEXT    NOT NULL,
    subtitle    TEXT,
    art_url     TEXT,
    track_count INTEGER,
    updated_at  INTEGER NOT NULL,
    PRIMARY KEY (provider, id)
);

-- Порядок в плейлисте значим, поэтому позиция входит в ключ, а не лежит
-- атрибутом: иначе восстановление очереди после рестарта перемешало бы
-- треки.
CREATE TABLE IF NOT EXISTS playlist_tracks (
    provider       TEXT    NOT NULL,
    playlist       TEXT    NOT NULL,
    position       INTEGER NOT NULL,
    track_provider TEXT    NOT NULL,
    track_id       TEXT    NOT NULL,
    PRIMARY KEY (provider, playlist, position)
);

-- Учёт офлайн-файлов. `path` и `bytes` пишутся из файловой системы, а не
-- из аргументов вызова: иначе учёт разъедется с диском, и gc будет
-- считать лимит по несуществующим байтам.
CREATE TABLE IF NOT EXISTS audio (
    provider    TEXT    NOT NULL,
    id          TEXT    NOT NULL,
    path        TEXT    NOT NULL,
    bytes       INTEGER NOT NULL,
    ext         TEXT,
    pinned      INTEGER NOT NULL DEFAULT 0,
    accessed_at INTEGER NOT NULL,
    PRIMARY KEY (provider, id)
);

-- Метка свежести состава плейлиста: читать из кэша, пока не протухла.
-- `continuation`/`fetched` — курсор ленивой догрузки: срез треков в
-- `playlist_tracks` может быть частичным, пока токен не пуст.
CREATE TABLE IF NOT EXISTS playlist_sync (
    provider     TEXT    NOT NULL,
    playlist     TEXT    NOT NULL,
    updated_at   INTEGER NOT NULL,
    continuation TEXT,
    fetched      INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (provider, playlist)
);

-- Локальный журнал оценок. Дублирует состояние на сервере намеренно:
-- панель должна показывать оценку мгновенно и офлайн, а подтверждение
-- сервера приходит асинхронно. `Rating::None` в таблице не живёт —
-- отсутствие оценки это отсутствие строки, а не её значение.
CREATE TABLE IF NOT EXISTS ratings (
    provider    TEXT    NOT NULL,
    id          TEXT    NOT NULL,
    kind        TEXT    NOT NULL,
    updated_at  INTEGER NOT NULL,
    PRIMARY KEY (provider, id)
);

-- gc ходит именно так: незакреплённые, самые старые первыми.
CREATE INDEX IF NOT EXISTS audio_lru ON audio (pinned, accessed_at);
CREATE TABLE IF NOT EXISTS local_playlists (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    title      TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS local_playlist_tracks (
    playlist_id     INTEGER NOT NULL,
    position        INTEGER NOT NULL,
    track_provider  TEXT NOT NULL,
    track_id        TEXT NOT NULL,
    PRIMARY KEY (playlist_id, position),
    FOREIGN KEY (playlist_id) REFERENCES local_playlists(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS local_playlist_track_lookup
    ON local_playlist_tracks (playlist_id, track_provider, track_id);

-- Локальная телеметрия воспроизведений для гибридного движка рекомендаций.
CREATE TABLE IF NOT EXISTS track_stats (
    provider        TEXT    NOT NULL,
    id              TEXT    NOT NULL,
    play_count      INTEGER NOT NULL DEFAULT 0,
    finish_count    INTEGER NOT NULL DEFAULT 0,
    skip_count      INTEGER NOT NULL DEFAULT 0,
    total_listen_ms INTEGER NOT NULL DEFAULT 0,
    last_played_at  INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (provider, id)
);
";

/// Догрузка колонок для баз, созданных до ленивой пагинации плейлистов.
/// `CREATE TABLE IF NOT EXISTS` старую таблицу не трогает, а пересоздание
/// с переносом данных кэшу не нужно: все данные восстановимы повторным
/// запросом к провайдеру.
const MIGRATIONS: &[&str] = &[
    "ALTER TABLE playlist_sync ADD COLUMN continuation TEXT",
    "ALTER TABLE playlist_sync ADD COLUMN fetched INTEGER NOT NULL DEFAULT 0",
    "ALTER TABLE tracks ADD COLUMN artist_id TEXT",
    "ALTER TABLE tracks ADD COLUMN artist_refs TEXT",
    "ALTER TABLE tracks ADD COLUMN album_id TEXT",
    "ALTER TABLE tracks ADD COLUMN plays INTEGER",
    "ALTER TABLE tracks ADD COLUMN year TEXT",
];

/// Колонки трека в том порядке, в котором их читает [`track_from_row`].
/// Одна константа на все запросы: разъехавшийся порядок колонок — это
/// перепутанные артист с альбомом, а не ошибка компиляции.
const TRACK_COLUMNS: &str =
    "t.provider, t.id, t.title, t.artists, t.album, t.duration_ms, t.art_url, t.page_url, \
     t.artist_id, t.artist_refs, t.album_id, t.plays, t.year";

const TRACK_UPSERT: &str = "
INSERT INTO tracks (
    provider, id, title, artists, album, duration_ms, art_url, page_url,
    updated_at, artist_id, artist_refs, album_id, plays, year
)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
ON CONFLICT (provider, id) DO UPDATE SET
    title       = excluded.title,
    artists     = excluded.artists,
    album       = excluded.album,
    duration_ms = excluded.duration_ms,
    art_url     = excluded.art_url,
    page_url    = excluded.page_url,
    updated_at  = excluded.updated_at,
    artist_id   = COALESCE(excluded.artist_id, tracks.artist_id),
    artist_refs = COALESCE(excluded.artist_refs, tracks.artist_refs),
    album_id    = COALESCE(excluded.album_id, tracks.album_id),
    plays       = COALESCE(excluded.plays, tracks.plays),
    year        = COALESCE(excluded.year, tracks.year)";

const PLAYLIST_COLUMNS: &str =
    "p.provider, p.id, p.title, p.subtitle, p.art_url, p.track_count";

const PLAYLIST_UPSERT: &str = "
INSERT INTO playlists (provider, id, title, subtitle, art_url, track_count, updated_at)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
ON CONFLICT (provider, id) DO UPDATE SET
    title       = excluded.title,
    subtitle    = excluded.subtitle,
    art_url     = excluded.art_url,
    track_count = excluded.track_count,
    updated_at  = excluded.updated_at";

const AUDIO_UPSERT: &str = "
INSERT INTO audio (provider, id, path, bytes, ext, pinned, accessed_at)
VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)
ON CONFLICT (provider, id) DO UPDATE SET
    path        = excluded.path,
    bytes       = excluded.bytes,
    ext         = excluded.ext,
    accessed_at = excluded.accessed_at";

/// Порог устаревания LRU-метки: `lookup_audio` обновляет `accessed_at`
/// только если существующая старше этого числа секунд. Вытеснение LRU
/// сортирует по секундам и минутной гранулярности не портится, а запись
/// на каждый скип — fsync на каждый скип.
const ACCESS_TOUCH_INTERVAL_SECS: i64 = 60;

/// Метаданные и учёт офлайн-файлов.
pub struct Cache {
    conn: Connection,
    paths: Paths,
    limit_bytes: u64,
}

impl Cache {
    /// Открыть (создать при необходимости) базу в `paths.database()`.
    ///
    /// `limit_bytes` приходит снаружи и здесь не проверяется: сколько
    /// места отдавать кэшу — решение конфига, а не базы.
    pub fn open(paths: &Paths, limit_bytes: u64) -> Result<Self> {
        let db = paths.database();
        // Каталоги создаём сами: на чистой машине их ещё нет, а падать
        // на первом запуске из-за отсутствия каталога незачем.
        if let Some(parent) = db.parent() {
            create_dir(parent)?;
        }
        create_dir(&paths.audio_dir())?;

        let conn = Connection::open(&db).map_err(|source| CoreError::Database {
            path: db.clone(),
            source,
        })?;
        // busy_timeout обязан стоять ДО `journal_mode = WAL`, иначе
        // конкурентное открытие сразу получает SQLITE_BUSY на write-lock.
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|source| CoreError::Database { path: db.clone(), source })?;
        // WAL: демон читает статистику, пока идёт запись метаданных; без
        // него читатель и писатель блокируют друг друга.
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|source| CoreError::Database { path: db.clone(), source })?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(|source| CoreError::Database { path: db.clone(), source })?;
        // В WAL `synchronous=NORMAL` стоит потерю последних коммитов
        // только при падении ОС; содержимое здесь — кэш метаданных и
        // учёт файлов, восстановимое повторным запросом/сканом, поэтому
        // fsync на каждый скип трека не оправдан.
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|source| CoreError::Database { path: db.clone(), source })?;
        // Автозачекпойнт каждые 256 страниц (~1 МиБ): без него WAL растёт
        // до ~4.4 МиБ при базе 700 КиБ и в покое не усекается.
        conn.pragma_update(None, "wal_autocheckpoint", 256)
            .map_err(|source| CoreError::Database { path: db.clone(), source })?;
        conn.execute_batch(SCHEMA)
            .map_err(|source| CoreError::Database { path: db.clone(), source })?;
        // Мягкая миграция: каждая правка идемпотентна по ошибке
        // «колонка уже есть» — открытие происходит на каждом старте.
        for statement in MIGRATIONS {
            if let Err(source) = conn.execute_batch(statement) {
                if !source.to_string().contains("duplicate column") {
                    return Err(CoreError::Database { path: db, source });
                }
            }
        }

        Ok(Self {
            conn,
            paths: paths.clone(),
            limit_bytes,
        })
    }
    fn local_playlist_key(&self, id: &PlaylistId) -> Result<i64> {
        if id.provider != ProviderId::LOCAL {
            return Err(self.db_error(rusqlite::Error::InvalidParameterName(
                "local playlist id must use provider local".into(),
            )));
        }
        id.id.parse().map_err(|_| {
            self.db_error(rusqlite::Error::InvalidParameterName(
                "local playlist id must contain an integer row id".into(),
            ))
        })
    }

    fn local_title(&self, title: &str) -> Result<String> {
        let title = title.trim();
        if title.is_empty() {
            return Err(self.db_error(rusqlite::Error::InvalidParameterName(
                "local playlist title must not be empty".into(),
            )));
        }
        Ok(title.to_owned())
    }

    /// Создать локальный плейлист приложения.
    pub fn local_playlist_create(&self, title: &str) -> Result<Playlist> {
        let title = self.local_title(title)?;
        let now = now_secs();
        self.conn
            .execute(
                "INSERT INTO local_playlists (title, created_at, updated_at)
                 VALUES (?1, ?2, ?2)",
                params![title, now],
            )
            .map_err(|e| self.db_error(e))?;
        Ok(Playlist {
            id: PlaylistId::new(ProviderId::LOCAL, self.conn.last_insert_rowid().to_string()),
            title,
            subtitle: None,
            art_url: None,
            track_count: Some(0),
            page_url: None,
        })
    }

    /// Переименовать локальный плейлист приложения.
    pub fn local_playlist_rename(&self, id: &PlaylistId, title: &str) -> Result<()> {
        let key = self.local_playlist_key(id)?;
        let title = self.local_title(title)?;
        let changed = self
            .conn
            .execute(
                "UPDATE local_playlists SET title = ?1, updated_at = ?2 WHERE id = ?3",
                params![title, now_secs(), key],
            )
            .map_err(|e| self.db_error(e))?;
        if changed == 0 {
            return Err(self.db_error(rusqlite::Error::QueryReturnedNoRows));
        }
        Ok(())
    }

    /// Удалить локальный плейлист и его записи.
    pub fn local_playlist_delete(&self, id: &PlaylistId) -> Result<()> {
        let key = self.local_playlist_key(id)?;
        let deleted = self
            .conn
            .execute("DELETE FROM local_playlists WHERE id = ?1", [key])
            .map_err(|e| self.db_error(e))?;
        if deleted == 0 {
            return Err(self.db_error(rusqlite::Error::QueryReturnedNoRows));
        }
        Ok(())
    }

    /// Получить локальные плейлисты приложения.
    pub fn local_playlists(&self) -> Result<Vec<Playlist>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT p.id, p.title, COUNT(t.position)
                 FROM local_playlists p
                 LEFT JOIN local_playlist_tracks t ON t.playlist_id = p.id
                 GROUP BY p.id ORDER BY p.title COLLATE NOCASE",
            )
            .map_err(|e| self.db_error(e))?;
        let rows = stmt
            .query_map([], |row| {
                Ok(Playlist {
                    id: PlaylistId::new(ProviderId::LOCAL, row.get::<_, i64>(0)?.to_string()),
                    title: row.get(1)?,
                    subtitle: None,
                    art_url: None,
                    track_count: u32::try_from(row.get::<_, i64>(2)?).ok(),
                    page_url: None,
                })
            })
            .map_err(|e| self.db_error(e))?;
        collect(rows, |e| self.db_error(e))
    }

    /// Добавить запись, сохранив дубликаты и порядок.
    pub fn local_playlist_add(&self, playlist: &PlaylistId, track: &TrackId) -> Result<()> {
        let key = self.local_playlist_key(playlist)?;
        let tx = self.transaction()?;
        let position: i64 = tx.query_row(
            "SELECT IFNULL(MAX(position), -1) + 1
             FROM local_playlist_tracks WHERE playlist_id = ?1",
            [key], |row| row.get(0),
        ).map_err(|e| self.db_error(e))?;
        tx.execute(
            "INSERT INTO local_playlist_tracks
             VALUES (?1, ?2, ?3, ?4)",
            params![key, position, track.provider.as_str(), track.id.as_str()],
        ).map_err(|e| self.db_error(e))?;
        tx.execute(
            "UPDATE local_playlists SET updated_at = ?1 WHERE id = ?2",
            params![now_secs(), key],
        ).map_err(|e| self.db_error(e))?;
        tx.commit().map_err(|e| self.db_error(e))
    }

    /// Удалить запись и атомарно уплотнить позиции.
    pub fn local_playlist_remove_at(&self, playlist: &PlaylistId, position: usize) -> Result<()> {
        let key = self.local_playlist_key(playlist)?;
        let tx = self.transaction()?;
        let removed = tx.execute(
            "DELETE FROM local_playlist_tracks WHERE playlist_id = ?1 AND position = ?2",
            params![key, position as i64],
        ).map_err(|e| self.db_error(e))?;
        if removed == 0 {
            return Err(self.db_error(rusqlite::Error::QueryReturnedNoRows));
        }
        tx.execute(
            "UPDATE local_playlist_tracks SET position = -position - 1
             WHERE playlist_id = ?1 AND position > ?2",
            params![key, position as i64],
        ).map_err(|e| self.db_error(e))?;
        tx.execute(
            "UPDATE local_playlist_tracks SET position = -position - 2
             WHERE playlist_id = ?1 AND position < 0",
            [key],
        ).map_err(|e| self.db_error(e))?;
        tx.execute(
            "UPDATE local_playlists SET updated_at = ?1 WHERE id = ?2",
            params![now_secs(), key],
        ).map_err(|e| self.db_error(e))?;
        tx.commit().map_err(|e| self.db_error(e))
    }

    /// Прочитать локальные записи с кэшированными метаданными.
    pub fn local_playlist_tracks(&self, playlist: &PlaylistId) -> Result<Vec<Track>> {
        let key = self.local_playlist_key(playlist)?;
        let tx = self.transaction()?;
        let sql = format!(
            "SELECT {TRACK_COLUMNS} FROM local_playlist_tracks pt
             JOIN tracks t ON t.provider = pt.track_provider AND t.id = pt.track_id
             WHERE pt.playlist_id = ?1 ORDER BY pt.position"
        );
        let tracks = {
            let mut stmt = tx.prepare(&sql).map_err(|e| self.db_error(e))?;
            let rows = stmt
                .query_map([key], track_from_row)
                .map_err(|e| self.db_error(e))?;
            collect(rows, |e| self.db_error(e))?
        };
        let count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM local_playlist_tracks WHERE playlist_id = ?1",
                [key],
                |row| row.get(0),
            )
            .map_err(|e| self.db_error(e))?;
        if i64::try_from(tracks.len()).unwrap_or(i64::MAX) != count {
            return Err(self.db_error(rusqlite::Error::InvalidParameterName(
                "local playlist entry has no cached track metadata".into(),
            )));
        }
        Ok(tracks)
    }

    /// Прочитать локально отмеченные треки и время оценки.
    pub fn liked_tracks(&self) -> Result<Vec<(Track, i64)>> {
        let sql = format!(
            "SELECT {TRACK_COLUMNS}, r.updated_at FROM ratings r
             JOIN tracks t ON t.provider = r.provider AND t.id = r.id
             WHERE r.kind = 'liked' ORDER BY r.updated_at DESC"
        );
        let mut stmt = self.conn.prepare(&sql).map_err(|e| self.db_error(e))?;
        let rows = stmt.query_map([], |row| Ok((track_from_row(row)?, row.get(13)?)))
            .map_err(|e| self.db_error(e))?;
        collect(rows, |e| self.db_error(e))
    }

    /// Записать треки. Существующие записи обновляются: провайдер мог
    /// поправить название или длительность.
    pub fn put_tracks(&self, tracks: &[Track]) -> Result<()> {
        let updated_at = now_secs();
        let tx = self.transaction()?;
        {
            let mut upsert = tx.prepare(TRACK_UPSERT).map_err(|e| self.db_error(e))?;
            for track in tracks {
                self.upsert_track(&mut upsert, track, updated_at)?;
            }
        }
        tx.commit().map_err(|e| self.db_error(e))?;
        Ok(())
    }

    pub fn track(&self, id: &TrackId) -> Result<Option<Track>> {
        let sql =
            format!("SELECT {TRACK_COLUMNS} FROM tracks t WHERE t.provider = ?1 AND t.id = ?2");
        self.conn
            .query_row(
                &sql,
                params![id.provider.as_str(), id.id.as_str()],
                track_from_row,
            )
            .optional()
            .map_err(|e| self.db_error(e))
    }

    pub fn put_playlists(&self, playlists: &[Playlist]) -> Result<()> {
        let updated_at = now_secs();
        let tx = self.transaction()?;
        {
            let mut upsert = tx.prepare(PLAYLIST_UPSERT).map_err(|e| self.db_error(e))?;
            for playlist in playlists {
                upsert
                    .execute(params![
                        playlist.id.provider.as_str(),
                        playlist.id.id.as_str(),
                        playlist.title.as_str(),
                        playlist.subtitle.as_deref(),
                        playlist.art_url.as_deref(),
                        playlist.track_count.map(i64::from),
                        updated_at,
                    ])
                    .map_err(|e| self.db_error(e))?;
            }
        }
        tx.commit().map_err(|e| self.db_error(e))?;
        Ok(())
    }

    /// Плейлисты, при желании — только одного провайдера.
    pub fn playlists(&self, provider: Option<&str>) -> Result<Vec<Playlist>> {
        // `provider IS NULL` в условии вместо двух запросов: ветвление в
        // SQL дешевле, чем дублирование списка колонок, который обязан
        // совпадать с `playlist_from_row`.
        let sql = format!(
            "SELECT {PLAYLIST_COLUMNS} FROM playlists p
             WHERE ?1 IS NULL OR p.provider = ?1
             ORDER BY p.provider, p.title COLLATE NOCASE"
        );
        let mut stmt = self.conn.prepare(&sql).map_err(|e| self.db_error(e))?;
        let rows = stmt
            .query_map(params![provider], playlist_from_row)
            .map_err(|e| self.db_error(e))?;
        collect(rows, |e| self.db_error(e))
    }

    /// Заменить состав плейлиста целиком, сохранив порядок.
    pub fn put_playlist_tracks(&self, playlist: &PlaylistId, tracks: &[Track]) -> Result<()> {
        let updated_at = now_secs();
        let tx = self.transaction()?;
        {
            // Сначала чистим: плейлист мог укоротиться, и хвост прежних
            // позиций иначе остался бы в очереди навсегда.
            tx.execute(
                "DELETE FROM playlist_tracks WHERE provider = ?1 AND playlist = ?2",
                params![playlist.provider.as_str(), playlist.id.as_str()],
            )
            .map_err(|e| self.db_error(e))?;

            let mut insert = tx
                .prepare(
                    "INSERT INTO playlist_tracks
                         (provider, playlist, position, track_provider, track_id)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(|e| self.db_error(e))?;
            let mut upsert = tx.prepare(TRACK_UPSERT).map_err(|e| self.db_error(e))?;
            for (position, track) in tracks.iter().enumerate() {
                // Треки кладём и в `tracks`: иначе плейлист читался бы
                // как набор id без названий, а в UI это пустые строки.
                self.upsert_track(&mut upsert, track, updated_at)?;
                insert
                    .execute(params![
                        playlist.provider.as_str(),
                        playlist.id.as_str(),
                        position as i64,
                        track.id.provider.as_str(),
                        track.id.id.as_str(),
                    ])
                    .map_err(|e| self.db_error(e))?;
            }

            // Метка свежести состава: при полной замене сбрасываем
            // устаревший курсор продолжения и фиксируем фактическое число
            // загруженных треков, чтобы старый курсор не дописывал дубли.
            tx.execute(
                "INSERT INTO playlist_sync (provider, playlist, updated_at, continuation, fetched)
                 VALUES (?1, ?2, ?3, NULL, ?4)
                 ON CONFLICT (provider, playlist) DO UPDATE SET
                     updated_at = excluded.updated_at,
                     continuation = NULL,
                     fetched = excluded.fetched",
                params![
                    playlist.provider.as_str(),
                    playlist.id.as_str(),
                    updated_at,
                    i64::try_from(tracks.len()).unwrap_or(i64::MAX),
                ],
            )
            .map_err(|e| self.db_error(e))?;
        }
        tx.commit().map_err(|e| self.db_error(e))?;
        Ok(())
    }

    /// Треки плейлиста в сохранённом порядке.
    pub fn playlist_tracks(&self, playlist: &PlaylistId) -> Result<Vec<Track>> {
        let sql = format!(
            "SELECT {TRACK_COLUMNS}
             FROM playlist_tracks pt
             JOIN tracks t ON t.provider = pt.track_provider AND t.id = pt.track_id
             WHERE pt.provider = ?1 AND pt.playlist = ?2
             ORDER BY pt.position"
        );
        let mut stmt = self.conn.prepare(&sql).map_err(|e| self.db_error(e))?;
        let rows = stmt
            .query_map(
                params![playlist.provider.as_str(), playlist.id.as_str()],
                track_from_row,
            )
            .map_err(|e| self.db_error(e))?;
        collect(rows, |e| self.db_error(e))
    }

    /// Состав плейлиста, если метка свежести моложе max_age. None —
    /// протухло или плейлист никогда не синкался: тогда вызывающий идёт
    /// в сеть.
    pub fn playlist_tracks_if_fresh(
        &self,
        id: &PlaylistId,
        max_age_secs: i64,
    ) -> Result<Option<Vec<Track>>> {
        let fresh: Option<i64> = self
            .conn
            .query_row(
                "SELECT updated_at FROM playlist_sync WHERE provider = ?1 AND playlist = ?2",
                params![id.provider.as_str(), id.id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| self.db_error(e))?;
        let Some(updated_at) = fresh else { return Ok(None) };
        if now_secs() - updated_at >= max_age_secs {
            return Ok(None);
        }
        self.playlist_tracks(id).map(Some)
    }

    /// Сбросить метку свежести состава плейлиста: следующий запрос пойдёт
    /// в сеть, а не в TTL-ветку [`Cache::playlist_tracks_if_fresh`].
    ///
    /// Нужен после лайка у провайдера: плейлист лайкнутого (`LM`) меняется
    /// на сервере, и держать состав ещё `PLAYLIST_TTL_SECS` значило бы
    /// показывать библиотеку без только что добавленного трека.
    pub fn forget_playlist_sync(&self, id: &PlaylistId) -> Result<()> {
        self.conn
            .execute(
                "DELETE FROM playlist_sync WHERE provider = ?1 AND playlist = ?2",
                params![id.provider.as_str(), id.id.as_str()],
            )
            .map_err(|e| self.db_error(e))?;
        Ok(())
    }

    /// Дописать страницу треков в конец плейлиста, продолжив позиции с
    /// `MAX(position)+1`. Полная перезапись ([`Self::put_playlist_tracks`])
    /// для догрузки не годится: она стирает уже загруженные страницы.
    pub fn append_playlist_tracks(
        &self,
        provider: &str,
        playlist: &PlaylistId,
        tracks: &[Track],
    ) -> Result<()> {
        let updated_at = now_secs();
        let tx = self.transaction()?;
        let mut max: i64 = tx
            .query_row(
                "SELECT IFNULL(MAX(position), -1) FROM playlist_tracks
                 WHERE provider = ?1 AND playlist = ?2",
                params![provider, playlist.id.as_str()],
                |row| row.get(0),
            )
            .map_err(|e| self.db_error(e))?;

        {
            let mut insert = tx
                .prepare(
                    "INSERT INTO playlist_tracks
                         (provider, playlist, position, track_provider, track_id)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(|e| self.db_error(e))?;
            let mut upsert = tx.prepare(TRACK_UPSERT).map_err(|e| self.db_error(e))?;
            for track in tracks {
                max += 1;
                self.upsert_track(&mut upsert, track, updated_at)?;
                insert
                    .execute(params![
                        provider,
                        playlist.id.as_str(),
                        max,
                        track.id.provider.as_str(),
                        track.id.id.as_str(),
                    ])
                    .map_err(|e| self.db_error(e))?;
            }
        }
        tx.commit().map_err(|e| self.db_error(e))?;
        Ok(())
    }

    /// Сохранить курсор догрузки и число уже подтянутых треков.
    /// `updated_at` намеренно не трогается: это метка свежести среза
    /// ([`Self::playlist_tracks_if_fresh`]), а догрузка меняет лишь
    /// полноту среза, не его возраст.
    pub fn put_playlist_continuation(
        &self,
        provider: &str,
        playlist: &PlaylistId,
        continuation: Option<&str>,
        fetched: usize,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO playlist_sync (provider, playlist, updated_at, continuation, fetched)
                 VALUES (?1, ?2, 0, ?3, ?4)
                 ON CONFLICT (provider, playlist) DO UPDATE SET
                     continuation = excluded.continuation,
                     fetched = excluded.fetched",
                params![
                    provider,
                    playlist.id.as_str(),
                    continuation,
                    fetched as i64,
                ],
            )
            .map_err(|e| self.db_error(e))?;
        Ok(())
    }

    /// Текущий курсор догрузки: нет строки, NULL или пустая строка —
    /// плейлист дочитан.
    pub fn playlist_continuation(
        &self,
        provider: &str,
        playlist: &PlaylistId,
    ) -> Result<Option<String>> {
        let cursor: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT continuation FROM playlist_sync WHERE provider = ?1 AND playlist = ?2",
                params![provider, playlist.id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| self.db_error(e))?;
        Ok(cursor.flatten().filter(|token| !token.is_empty()))
    }

    /// Сохранить оценку трека. `Rating::None` удаляет строку: отсутствие
    /// оценки — отсутствие записи, а не значение `kind`.
    pub fn set_rating(&self, id: &TrackId, rating: Rating) -> Result<()> {
        if rating == Rating::None {
            self.conn
                .execute(
                    "DELETE FROM ratings WHERE provider = ?1 AND id = ?2",
                    params![id.provider.as_str(), id.id.as_str()],
                )
                .map_err(|e| self.db_error(e))?;
            return Ok(());
        }
        self.conn
            .execute(
                "INSERT INTO ratings (provider, id, kind, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (provider, id) DO UPDATE SET
                     kind = excluded.kind,
                     updated_at = excluded.updated_at",
                params![
                    id.provider.as_str(),
                    id.id.as_str(),
                    rating_kind(rating),
                    now_secs()
                ],
            )
            .map_err(|e| self.db_error(e))?;
        Ok(())
    }

    /// Локальная оценка трека, если она есть.
    pub fn get_rating(&self, id: &TrackId) -> Result<Option<Rating>> {
        let kind: Option<String> = self
            .conn
            .query_row(
                "SELECT kind FROM ratings WHERE provider = ?1 AND id = ?2",
                params![id.provider.as_str(), id.id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| self.db_error(e))?;
        Ok(kind.and_then(|kind| match rating_from_kind(&kind) {
            Some(rating) => Some(rating),
            // Испорченная строка не должна подменять оценку «какой-нибудь»:
            // пропускаем с журналом, как в [`Cache::ratings`].
            None => {
                tracing::debug!(provider = %id.provider, id = %id.id, %kind,
                    "неизвестный kind оценки в кэше — запись пропущена");
                None
            }
        }))
    }

    /// Все локальные оценки. Порядок не специфицирован: потребитель —
    /// панель, ей порядок безразличен.
    pub fn ratings(&self) -> Result<Vec<(TrackId, Rating)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT provider, id, kind FROM ratings")
            .map_err(|e| self.db_error(e))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| self.db_error(e))?;
        let mut out = Vec::new();
        for row in rows {
            let (provider, id, kind) = row.map_err(|e| self.db_error(e))?;
            let Some(rating) = rating_from_kind(&kind) else {
                tracing::debug!(%provider, %id, %kind,
                    "неизвестный kind оценки в кэше — запись пропущена");
                continue;
            };
            // Незнакомое имя провайдера здесь не ошибка базы, а мусорная
            // строка: `provider_from_db` громко падает, а список оценок
            // обязан читаться целиком. Поэтому тихий skip с журналом.
            let Some(provider) = ProviderId::from_name(&provider) else {
                tracing::debug!(%provider, %id,
                    "провайдер оценки не объявлен в ядре — запись пропущена");
                continue;
            };
            out.push((TrackId::new(provider, id), rating));
        }
        Ok(out)
    }

    /// Куда класть скачанный файл.
    ///
    /// Имя санируется: провайдерский id — чужая строка, и `../../etc/passwd`
    /// без этого увёл бы запись за пределы кэша. Это защита, а не
    /// косметика.
    ///
    /// Плата за неё — теоретическое слияние двух разных id в одно имя
    /// (`a/b` и `a_b`): реальные id провайдеров алфавитно-цифровые, а
    /// выход за каталог кэша стоит дороже возможного повторного
    /// скачивания.
    #[must_use]
    pub fn audio_path(&self, id: &TrackId, ext: &str) -> PathBuf {
        let name = format!("{}.{}", sanitize(&id.id), sanitize(ext));
        self.paths.audio_dir_for(id.provider.as_str()).join(name)
    }

    /// Путь к скачанному файлу, если он есть и на записи, и на диске.
    ///
    /// Запись без файла удаляется: кэш мог быть подчищен снаружи
    /// (tmpfiles, ручной `rm`, чистка диска), и висячая запись врала бы
    /// и вызывающему, и учёту лимита.
    ///
    /// Попадание обновляет `accessed_at` — на этом держится LRU в
    /// [`Cache::gc`]. Метка пишется не на каждое попадание, а когда
    /// существующая старше порога: вытеснение сортирует по секундам и
    /// минутной гранулярности не портится, а запись на каждый скип —
    /// fsync на каждый скип (сделан после замера потока коммитов при
    /// быстрых переключениях треков).
    pub fn lookup_audio(&self, id: &TrackId) -> Result<Option<PathBuf>> {
        let found: Option<(String, i64)> = self
            .conn
            .query_row(
                "SELECT path, accessed_at FROM audio WHERE provider = ?1 AND id = ?2",
                params![id.provider.as_str(), id.id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|e| self.db_error(e))?;
        let Some((found, accessed_at)) = found else {
            return Ok(None);
        };

        let path = PathBuf::from(found);
        if !path.is_file() {
            self.forget_audio(id.provider.as_str(), &id.id)?;
            return Ok(None);
        }
        if is_audio_manifest(&path).map_err(|source| CoreError::Cache {
            path: path.clone(),
            source,
        })? {
            // Старый загрузчик принимал HLS-плейлисты за готовое аудио.
            // Удаляем только такой файл: следующий резолв вернётся в сеть.
            if let Err(source) = std::fs::remove_file(&path) {
                if source.kind() != io::ErrorKind::NotFound {
                    return Err(CoreError::Cache { path, source });
                }
            }
            self.forget_audio(id.provider.as_str(), &id.id)?;
            return Ok(None);
        }

        if now_secs().saturating_sub(accessed_at) >= ACCESS_TOUCH_INTERVAL_SECS {
            self.conn
                .execute(
                    "UPDATE audio SET accessed_at = ?3 WHERE provider = ?1 AND id = ?2",
                    params![id.provider.as_str(), id.id.as_str(), now_secs()],
                )
                .map_err(|e| self.db_error(e))?;
        }
        Ok(Some(path))
    }

    /// Взять файл на учёт. Размер читается из файловой системы, а не
    /// берётся параметром: переданное число рано или поздно разойдётся с
    /// диском (обрезка, чужая запись) и лимит поедет.
    pub fn register_audio(&self, id: &TrackId, path: &Path, ext: &str) -> Result<()> {
        if is_audio_manifest(path).map_err(|source| CoreError::Cache {
            path: path.to_path_buf(),
            source,
        })? {
            return Err(CoreError::Cache {
                path: path.to_path_buf(),
                source: io::Error::new(io::ErrorKind::InvalidData, "HLS-плейлист вместо аудио"),
            });
        }
        let bytes = std::fs::metadata(path)
            .map_err(|source| CoreError::Cache {
                path: path.to_path_buf(),
                source,
            })?
            .len();
        // В базе путь лежит текстом; молча потерять не-UTF-8 путь нельзя —
        // тогда `lookup_audio` вернул бы другую строку, чем записали.
        let stored = path.to_str().ok_or_else(|| CoreError::Cache {
            path: path.to_path_buf(),
            source: io::Error::new(io::ErrorKind::InvalidData, "путь кэша не в UTF-8"),
        })?;

        let prev_path: Option<String> = self
            .conn
            .query_row(
                "SELECT path FROM audio WHERE provider = ?1 AND id = ?2",
                params![id.provider.as_str(), id.id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| self.db_error(e))?;

        self.conn
            .execute(
                AUDIO_UPSERT,
                params![
                    id.provider.as_str(),
                    id.id.as_str(),
                    stored,
                    i64::try_from(bytes).unwrap_or(i64::MAX),
                    ext,
                    now_secs(),
                ],
            )
            .map_err(|e| self.db_error(e))?;
        // Если расширение/путь трека сменились (например .webm -> .m4a),
        // удаляем прежний файл, чтобы он не стал неучтённым сиротой на диске.
        if let Some(prev) = prev_path {
            let prev = PathBuf::from(prev);
            if prev != path && prev.starts_with(self.paths.audio_dir()) {
                let _ = std::fs::remove_file(&prev);
            }
        }
        Ok(())
    }

    /// Закрепить или открепить треки. Закреплённое не вытесняется
    /// [`Cache::gc`] никогда: офлайн-кэш без этого съел бы диск и всё
    /// равно выбросил то, что нужно в дороге.
    ///
    /// Закреплять имеет смысл только уже взятые на учёт треки: у
    /// незарегистрированного файла нет ни пути, ни размера, и
    /// [`Cache::lookup_audio`] снёс бы такую запись при первой же
    /// проверке вместе с пинком.
    pub fn set_pinned(&self, ids: &[TrackId], pinned: bool) -> Result<()> {
        let tx = self.transaction()?;
        {
            let mut stmt = tx
                .prepare("UPDATE audio SET pinned = ?3 WHERE provider = ?1 AND id = ?2")
                .map_err(|e| self.db_error(e))?;
            for id in ids {
                stmt.execute(params![id.provider.as_str(), id.id.as_str(), pinned])
                    .map_err(|e| self.db_error(e))?;
            }
        }
        tx.commit().map_err(|e| self.db_error(e))?;
        Ok(())
    }

    /// `tracks`/`bytes` — офлайн-файлы, а не строки метаданных: рядом
    /// стоят `pinned_tracks`/`pinned_bytes`, и они обязаны быть их
    /// подмножеством, иначе цифры в UI не сходятся.
    pub fn stats(&self) -> Result<CacheStats> {
        let (tracks, bytes, pinned_tracks, pinned_bytes): (i64, i64, i64, i64) = self
            .conn
            .query_row(
                "SELECT COUNT(*),
                        COALESCE(SUM(bytes), 0),
                        COALESCE(SUM(pinned), 0),
                        COALESCE(SUM(CASE WHEN pinned = 1 THEN bytes ELSE 0 END), 0)
                 FROM audio",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .map_err(|e| self.db_error(e))?;
        Ok(CacheStats {
            tracks: to_u64(tracks),
            bytes: to_u64(bytes),
            limit_bytes: self.limit_bytes,
            pinned_tracks: to_u64(pinned_tracks),
            pinned_bytes: to_u64(pinned_bytes),
        })
    }

    /// Вытеснить самое старое, пока незакреплённое не влезет в лимит.
    /// Возвращает освобождённые на диске байты.
    ///
    /// Решение о вытеснении принимается по учтённым размерам, а
    /// возвращаемое число — по факту: файла могло уже не быть, и
    /// рапортовать о несуществующих байтах нельзя.
    pub fn gc(&self) -> Result<u64> {
        let limit = i64::try_from(self.limit_bytes).unwrap_or(i64::MAX);
        let mut remaining: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(bytes), 0) FROM audio WHERE pinned = 0",
                [],
                |row| row.get(0),
            )
            .map_err(|e| self.db_error(e))?;
        if remaining <= limit {
            return Ok(0);
        }

        let mut stmt = self
            .conn
            .prepare(
                "SELECT provider, id, path, bytes FROM audio
                 WHERE pinned = 0
                 ORDER BY accessed_at, provider, id",
            )
            .map_err(|e| self.db_error(e))?;
        let rows = stmt
            .query_map([], |row| {
                Ok(Victim {
                    provider: row.get(0)?,
                    id: row.get(1)?,
                    path: PathBuf::from(row.get::<_, String>(2)?),
                    bytes: row.get(3)?,
                })
            })
            .map_err(|e| self.db_error(e))?;
        // Список кандидатов разворачиваем до удалений: удалять строки
        // из таблицы, которую прямо сейчас листает открытый курсор, —
        // полагаться на недокументированный порядок, а набор кандидатов
        // известен заранее и в процессе меняться не должен.
        let victims: Vec<Victim> = collect(rows, |e| self.db_error(e))?;
        drop(stmt);

        let audio_root = self.paths.audio_dir();
        let mut freed = 0_u64;
        for victim in victims {
            if remaining <= limit {
                break;
            }
            // Сначала атомарно удаляем строку с условием `pinned = 0`, чтобы
            // конкурентный `set_pinned(..., true)` защитил файл от удаления.
            let deleted = self
                .conn
                .execute(
                    "DELETE FROM audio WHERE provider = ?1 AND id = ?2 AND pinned = 0",
                    params![&victim.provider, &victim.id],
                )
                .map_err(|e| self.db_error(e))?;
            if deleted == 0 {
                continue;
            }
            if victim.path.starts_with(&audio_root) {
                match std::fs::metadata(&victim.path) {
                    Ok(meta) => {
                        match std::fs::remove_file(&victim.path) {
                            Ok(()) => freed = freed.saturating_add(meta.len()),
                            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                            Err(source) => {
                                return Err(CoreError::Cache {
                                    path: victim.path.clone(),
                                    source,
                                });
                            }
                        }
                    }
                    // Файла нет — не ошибка, запись уже удалена выше.
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(source) => {
                        return Err(CoreError::Cache {
                            path: victim.path,
                            source,
                        });
                    }
                }
            }
            remaining = remaining.saturating_sub(victim.bytes.max(0));
        }
        Ok(freed)
    }

    fn upsert_track(
        &self,
        stmt: &mut rusqlite::Statement<'_>,
        track: &Track,
        updated_at: i64,
    ) -> Result<()> {
        let artists = serde_json::to_string(&track.artists).map_err(|e| {
            // `Vec<String>` сериализуется без ошибок, но паниковать в
            // библиотеке из-за этого нельзя.
            CoreError::Io(io::Error::new(io::ErrorKind::InvalidData, e))
        })?;
        let artist_refs = if track.artist_refs.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&track.artist_refs).map_err(|e| {
                CoreError::Io(io::Error::new(io::ErrorKind::InvalidData, e))
            })?)
        };
        stmt.execute(params![
            track.id.provider.as_str(),
            track.id.id.as_str(),
            track.title.as_str(),
            artists.as_str(),
            track.album.as_deref(),
            track.duration.map(duration_to_ms),
            track.art_url.as_deref(),
            track.page_url.as_deref(),
            updated_at,
            track.artist_id.as_deref(),
            artist_refs.as_deref(),
            track.album_id.as_deref(),
            track.plays.map(|v| i64::try_from(v).unwrap_or(i64::MAX)),
            track.year.as_deref(),
        ])
        .map_err(|e| self.db_error(e))?;
        Ok(())
    }

    /// Зафиксировать старт прослушивания трека.
    pub fn record_play_start(&self, id: &TrackId) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO track_stats (provider, id, play_count, last_played_at)
                 VALUES (?1, ?2, 1, ?3)
                 ON CONFLICT (provider, id) DO UPDATE SET
                     play_count = track_stats.play_count + 1,
                     last_played_at = excluded.last_played_at",
                params![id.provider.as_str(), id.id.as_str(), now_secs()],
            )
            .map_err(|e| self.db_error(e))?;
        Ok(())
    }

    /// Зафиксировать итог сессии трека (длительность, дослушивание или ранний скип).
    pub fn record_track_session(
        &self,
        id: &TrackId,
        listened_ms: u64,
        finished: bool,
        skipped: bool,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO track_stats
                     (provider, id, play_count, finish_count, skip_count, total_listen_ms, last_played_at)
                 VALUES (?1, ?2, 0, ?3, ?4, ?5, ?6)
                 ON CONFLICT (provider, id) DO UPDATE SET
                     finish_count = track_stats.finish_count + excluded.finish_count,
                     skip_count = track_stats.skip_count + excluded.skip_count,
                     total_listen_ms = track_stats.total_listen_ms + excluded.total_listen_ms,
                     last_played_at = MAX(track_stats.last_played_at, excluded.last_played_at)",
                params![
                    id.provider.as_str(),
                    id.id.as_str(),
                    i64::from(finished),
                    i64::from(skipped),
                    i64::try_from(listened_ms).unwrap_or(i64::MAX),
                    now_secs(),
                ],
            )
            .map_err(|e| self.db_error(e))?;
        Ok(())
    }

    /// Статистика одного трека (для тестов и диагностики).
    pub fn track_stat(&self, id: &TrackId) -> Result<Option<TrackStat>> {
        self.conn
            .query_row(
                "SELECT play_count, finish_count, skip_count, total_listen_ms, last_played_at
                 FROM track_stats WHERE provider = ?1 AND id = ?2",
                params![id.provider.as_str(), id.id.as_str()],
                |row| {
                    Ok(TrackStat {
                        play_count: to_u64(row.get(0)?),
                        finish_count: to_u64(row.get(1)?),
                        skip_count: to_u64(row.get(2)?),
                        total_listen_ms: to_u64(row.get(3)?),
                        last_played_at: row.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(|e| self.db_error(e))
    }

    /// Все треки, по которым есть локальный сигнал вкуса (оценка, статистика
    /// прослушиваний или скачанный офлайн-файл).
    pub fn taste_pool(&self) -> Result<Vec<TasteRecord>> {
        let sql = format!(
            "SELECT {TRACK_COLUMNS},
                    r.kind,
                    s.play_count, s.finish_count, s.skip_count, s.total_listen_ms, s.last_played_at,
                    a.accessed_at
             FROM tracks t
             LEFT JOIN ratings r ON r.provider = t.provider AND r.id = t.id
             LEFT JOIN track_stats s ON s.provider = t.provider AND s.id = t.id
             LEFT JOIN audio a ON a.provider = t.provider AND a.id = t.id
             WHERE r.kind IS NOT NULL OR s.play_count IS NOT NULL OR a.accessed_at IS NOT NULL"
        );
        let mut stmt = self.conn.prepare(&sql).map_err(|e| self.db_error(e))?;
        let rows = stmt
            .query_map([], |row| {
                let track = track_from_row(row)?;
                let rating = row
                    .get::<_, Option<String>>(13)?
                    .and_then(|k| rating_from_kind(&k));
                let play_count: Option<i64> = row.get(14)?;
                let stat = play_count.map(|pc| TrackStat {
                    play_count: to_u64(pc),
                    finish_count: to_u64(row.get::<_, Option<i64>>(15).ok().flatten().unwrap_or(0)),
                    skip_count: to_u64(row.get::<_, Option<i64>>(16).ok().flatten().unwrap_or(0)),
                    total_listen_ms: to_u64(row.get::<_, Option<i64>>(17).ok().flatten().unwrap_or(0)),
                    last_played_at: row.get::<_, Option<i64>>(18).ok().flatten().unwrap_or(0),
                });
                let cached_at: Option<i64> = row.get(19)?;
                Ok(TasteRecord {
                    track,
                    rating,
                    stat,
                    cached_at,
                })
            })
            .map_err(|e| self.db_error(e))?;
        collect(rows, |e| self.db_error(e))
    }

    /// Все известные локально ключи треков (кэшированные, оценённые, слушавшиеся)
    /// — для строгого отбора `discover_unheard`.
    pub fn all_known_track_keys(&self) -> Result<HashSet<TrackId>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT provider, id FROM audio
                 UNION SELECT provider, id FROM ratings
                 UNION SELECT provider, id FROM track_stats",
            )
            .map_err(|e| self.db_error(e))?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .map_err(|e| self.db_error(e))?;
        let mut out = HashSet::new();
        for row in rows {
            let (prov, id) = row.map_err(|e| self.db_error(e))?;
            if let Some(provider) = ProviderId::from_name(&prov) {
                out.insert(TrackId::new(provider, id));
            }
        }
        Ok(out)
    }

    /// Забытые локально закэшированные треки (офлайн 0мс), не дизлайкнутые,
    /// отсортированные от самых давно не слушавшихся к более свежим.
    pub fn forgotten_cached_tracks(&self, provider: Option<&str>, limit: usize) -> Result<Vec<Track>> {
        let sql = format!(
            "SELECT {TRACK_COLUMNS}
             FROM audio a
             JOIN tracks t ON t.provider = a.provider AND t.id = a.id
             LEFT JOIN ratings r ON r.provider = a.provider AND r.id = a.id
             LEFT JOIN track_stats s ON s.provider = a.provider AND s.id = a.id
             WHERE (?1 IS NULL OR a.provider = ?1)
               AND COALESCE(r.kind, '') != 'disliked'
             ORDER BY COALESCE(s.last_played_at, a.accessed_at) ASC, a.accessed_at ASC
             LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql).map_err(|e| self.db_error(e))?;
        let rows = stmt
            .query_map(params![provider, limit as i64], track_from_row)
            .map_err(|e| self.db_error(e))?;
        collect(rows, |e| self.db_error(e))
    }

    fn forget_audio(&self, provider: &str, id: &str) -> Result<()> {
        self.conn
            .execute(
                "DELETE FROM audio WHERE provider = ?1 AND id = ?2",
                params![provider, id],
            )
            .map_err(|e| self.db_error(e))?;
        Ok(())
    }

    /// Транзакция по `&self`: `Cache` держат в одном месте и шарят между
    /// задачами, поэтому `&mut self` у методов записи не было бы.
    fn transaction(&self) -> Result<rusqlite::Transaction<'_>> {
        self.conn
            .unchecked_transaction()
            .map_err(|e| self.db_error(e))
    }

    /// Принудительно усечь WAL: автозачекпойнт срабатывает редко,
    /// а пустой демон не должен держать файл вчетверо больше базы.
    pub fn checkpoint_wal(&self) -> Result<()> {
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .map_err(|e| self.db_error(e))?;
        Ok(())
    }

    fn db_error(&self, source: rusqlite::Error) -> CoreError {
        CoreError::Database {
            path: self.paths.database(),
            source,
        }
    }
}

/// HLS-плейлист не является автономным аудио, независимо от расширения.
/// Читаем только префикс: попадание в кэш не должно читать весь трек.
pub fn is_audio_manifest(path: &Path) -> io::Result<bool> {
    use std::io::Read;
    let mut prefix = [0_u8; 64];
    let mut file = std::fs::File::open(path)?;
    let mut len = 0;
    while len < prefix.len() {
        let n = file.read(&mut prefix[len..])?;
        if n == 0 {
            break;
        }
        len += n;
    }
    let prefix = prefix[..len].strip_prefix(b"\xef\xbb\xbf").unwrap_or(&prefix[..len]);
    Ok(prefix.trim_ascii_start().starts_with(b"#EXTM3U"))
}

/// Кандидат на вытеснение.
struct Victim {
    provider: String,
    id: String,
    path: PathBuf,
    bytes: i64,
}

fn create_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|source| CoreError::Cache {
        path: dir.to_path_buf(),
        source,
    })
}

fn collect<T>(
    rows: rusqlite::MappedRows<'_, impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>>,
    wrap: impl Fn(rusqlite::Error) -> CoreError,
) -> Result<Vec<T>> {
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(&wrap)?);
    }
    Ok(out)
}

/// Читает трек из колонок [`TRACK_COLUMNS`].
///
/// Битая строка артистов не превращается в пустой список: молчаливая
/// потеря артистов хуже громкой ошибки о испорченной базе.
fn track_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Track> {
    let provider: String = row.get(0)?;
    let id: String = row.get(1)?;
    let artists_json: String = row.get(3)?;
    let artists: Vec<String> = serde_json::from_str(&artists_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
    })?;

    let artist_refs_json: Option<String> = row.get(9)?;
    let artist_refs: Vec<ArtistRef> = match artist_refs_json {
        Some(raw) if !raw.is_empty() => serde_json::from_str(&raw).unwrap_or_default(),
        _ => Vec::new(),
    };

    Ok(Track {
        id: TrackId::new(provider_from_db(&provider)?, id),
        title: row.get(2)?,
        artists,
        album: row.get(4)?,
        duration: row.get::<_, Option<i64>>(5)?.and_then(duration_from_ms),
        art_url: row.get(6)?,
        page_url: row.get(7)?,
        artist_id: row.get(8)?,
        artist_refs,
        album_id: row.get(10)?,
        plays: row.get::<_, Option<i64>>(11)?.and_then(|v| u64::try_from(v).ok()),
        year: row.get(12)?,
    })
}

fn playlist_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Playlist> {
    let provider: String = row.get(0)?;
    Ok(Playlist {
        id: PlaylistId::new(provider_from_db(&provider)?, row.get::<_, String>(1)?),
        title: row.get(2)?,
        subtitle: row.get(3)?,
        art_url: row.get(4)?,
        track_count: row
            .get::<_, Option<i64>>(5)?
            .and_then(|count| u32::try_from(count).ok()),
        page_url: None,
    })
}

/// Имя провайдера из строки базы.
///
/// Разбор один на весь проект — [`ProviderId::from_name`]: второй список
/// констант рядом с первым разошёлся бы с ним молча, и расхождение
/// проявилось бы как «трек есть в базе, но не играется».
///
/// Незнакомое имя — громкая ошибка, а не подстановка «какого-нибудь»
/// провайдера: подстановка смешала бы треки разных сервисов, то есть
/// ровно то, от чего защищает составной ключ.
fn provider_from_db(name: &str) -> rusqlite::Result<ProviderId> {
    ProviderId::from_name(name)
        .ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                Box::new(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("провайдер {name} не объявлен в ядре (ProviderId)"),
                )),
            )
        })
}

/// Строковое представление оценки в базе. Один источник истины с
/// serde-представлением [`Rating`] (`snake_case`): вторая таблица
/// констант рядом с ним разошлась бы молча.
fn rating_kind(rating: Rating) -> &'static str {
    rating.as_str()
}

fn rating_from_kind(kind: &str) -> Option<Rating> {
    Rating::from_str_name(kind)
}

/// Оставить в имени только `[A-Za-z0-9_-]`, остальное заменить на `_`,
/// и ограничить длину под безопасный предел имени файла Linux.
fn sanitize(part: &str) -> String {
    let cleaned: String = part
        .chars()
        .take(128)
        .map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '_' | '-' => c,
            _ => '_',
        })
        .collect();
    if cleaned.is_empty() {
        "_".to_owned()
    } else {
        cleaned
    }
}

/// Секунды эпохи для `updated_at`/`accessed_at`. Целое, а не строка: по
/// ним сортируется LRU.
fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(i64::MAX))
}

fn duration_to_ms(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// SQLite хранит только знаковые i64, поэтому счётчики и размеры
/// приходят `i64`. Отрицательное значение здесь — признак испорченной
/// базы; показать 0 честнее, чем гигантское число из переполнения.
fn to_u64(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn duration_from_ms(ms: i64) -> Option<Duration> {
    u64::try_from(ms).ok().map(Duration::from_millis)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Component;

    fn bench(limit_bytes: u64) -> (tempfile::TempDir, Cache) {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache = Cache::open(&Paths::under(dir.path()), limit_bytes).expect("open");
        (dir, cache)
    }

    fn track(provider: ProviderId, id: &str, title: &str) -> Track {
        Track {
            id: TrackId::new(provider, id),
            title: title.to_owned(),
            artists: vec!["Артист".to_owned()],
            album: None,
            duration: None,
            art_url: None,
            page_url: None,
            artist_id: None,
            artist_refs: Vec::new(),
            album_id: None,
            plays: None,
            year: None,
        }
    }

    /// Создаёт файл и берёт его на учёт. Размер настоящий: `register_audio`
    /// читает его из файловой системы, подделкой его не обмануть.
    fn put_audio(cache: &Cache, id: &TrackId, bytes: usize) -> PathBuf {
        let path = cache.audio_path(id, "opus");
        std::fs::create_dir_all(path.parent().expect("каталог провайдера")).expect("audio dir");
        std::fs::write(&path, vec![0_u8; bytes]).expect("write");
        cache.register_audio(id, &path, "opus").expect("register");
        path
    }

    /// Правка `accessed_at` напрямую: LRU проверяется на разных временах,
    /// а спать в тестах секундами нельзя.
    fn set_accessed_at(cache: &Cache, id: &TrackId, at: i64) {
        cache
            .conn
            .execute(
                "UPDATE audio SET accessed_at = ?3 WHERE provider = ?1 AND id = ?2",
                params![id.provider.as_str(), id.id.as_str(), at],
            )
            .expect("touch");
    }

    #[test]
    fn track_survives_the_round_trip_with_all_artists() {
        let (_dir, cache) = bench(u64::MAX);
        let stored = Track {
            id: TrackId::new(ProviderId::YTMUSIC, "vid-1"),
            title: "Название".to_owned(),
            artists: vec!["Первый".to_owned(), "Второй".to_owned(), "Третий".to_owned()],
            album: Some("Альбом".to_owned()),
            duration: Some(Duration::from_millis(225_123)),
            art_url: Some("https://art/1".to_owned()),
            page_url: Some("https://page/1".to_owned()),
            artist_id: Some("UC1".to_owned()),
            artist_refs: vec![
                ArtistRef { name: "Первый".to_owned(), id: Some("UC1".to_owned()) },
                ArtistRef { name: "Второй".to_owned(), id: Some("UC2".to_owned()) },
            ],
            album_id: Some("MPREb_1".to_owned()),
            plays: Some(4_480_335),
            year: Some("2024".to_owned()),
        };

        cache.put_tracks(std::slice::from_ref(&stored)).expect("put");
        assert_eq!(cache.track(&stored.id).expect("get"), Some(stored));
    }

    #[test]
    fn track_stats_and_taste_pool_record_plays_finishes_and_skips() {
        let (_dir, cache) = bench(u64::MAX);
        let t1 = track(ProviderId::YTMUSIC, "v1", "Song 1");
        let t2 = track(ProviderId::SOUNDCLOUD, "v2", "Song 2");
        cache.put_tracks(&[t1.clone(), t2.clone()]).expect("put");
        cache.set_rating(&t1.id, Rating::Liked).expect("like");
        cache.record_play_start(&t1.id).expect("start");
        cache.record_track_session(&t1.id, 92_000, true, false).expect("finish");
        cache.record_play_start(&t2.id).expect("start2");
        cache.record_track_session(&t2.id, 5_000, false, true).expect("skip");

        let s1 = cache.track_stat(&t1.id).expect("stat").expect("present");
        assert_eq!(s1.play_count, 1);
        assert_eq!(s1.finish_count, 1);
        assert_eq!(s1.skip_count, 0);
        assert_eq!(s1.total_listen_ms, 92_000);

        let s2 = cache.track_stat(&t2.id).expect("stat").expect("present");
        assert_eq!(s2.skip_count, 1);

        let pool = cache.taste_pool().expect("pool");
        assert_eq!(pool.len(), 2);
        let known = cache.all_known_track_keys().expect("known");
        assert!(known.contains(&t1.id));
        assert!(known.contains(&t2.id));
    }

    #[test]
    fn migrates_legacy_tracks_table_without_artist_columns() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::under(dir.path());
        std::fs::create_dir_all(paths.database().parent().expect("parent")).expect("mkdir");
        {
            let conn = Connection::open(paths.database()).expect("raw open");
            conn.execute_batch(
                "CREATE TABLE tracks (
                    provider TEXT NOT NULL, id TEXT NOT NULL, title TEXT NOT NULL,
                    artists TEXT NOT NULL, album TEXT, duration_ms INTEGER,
                    art_url TEXT, page_url TEXT, updated_at INTEGER NOT NULL,
                    PRIMARY KEY (provider, id)
                );
                INSERT INTO tracks VALUES ('ytmusic','old1','Old Song','[\"daryana\"]',NULL,1000,NULL,NULL,10);",
            )
            .expect("seed legacy db");
        }
        let cache = Cache::open(&paths, u64::MAX).expect("migrate legacy db");
        let old = cache
            .track(&TrackId::new(ProviderId::YTMUSIC, "old1"))
            .expect("read")
            .expect("present");
        assert_eq!(old.title, "Old Song");
        assert_eq!(old.artist_id, None);
        assert!(old.artist_refs.is_empty());
        assert_eq!(old.album_id, None);
    }

    #[test]
    fn one_id_under_two_providers_stays_two_records() {
        let (_dir, cache) = bench(u64::MAX);
        let from_yt = track(ProviderId::YTMUSIC, "x", "от YouTube Music");
        let from_sc = track(ProviderId::SOUNDCLOUD, "x", "от SoundCloud");
        cache
            .put_tracks(&[from_yt.clone(), from_sc.clone()])
            .expect("put");

        assert_eq!(cache.track(&from_yt.id).expect("yt"), Some(from_yt));
        assert_eq!(cache.track(&from_sc.id).expect("sc"), Some(from_sc));
    }

    #[test]
    fn playlist_keeps_its_order() {
        let (_dir, cache) = bench(u64::MAX);
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "LM");
        let tracks: Vec<Track> = (0..5)
            .map(|i| track(ProviderId::YTMUSIC, &format!("t{i}"), &format!("Трек {i}")))
            .collect();

        cache
            .put_playlist_tracks(&playlist, &tracks)
            .expect("put");
        assert_eq!(cache.playlist_tracks(&playlist).expect("get"), tracks);

        // Укороченный плейлист не должен оставить хвост прежних позиций.
        let shorter = tracks[..2].to_vec();
        cache
            .put_playlist_tracks(&playlist, &shorter)
            .expect("put");
        assert_eq!(cache.playlist_tracks(&playlist).expect("get"), shorter);
    }

    #[test]
    fn rating_round_trip() {
        let (_dir, cache) = bench(u64::MAX);
        let a = TrackId::new(ProviderId::YTMUSIC, "vid-a");
        let b = TrackId::new(ProviderId::YTMUSIC, "vid-b");

        assert_eq!(cache.get_rating(&a).expect("get"), None);

        cache.set_rating(&a, Rating::Liked).expect("set liked");
        cache.set_rating(&b, Rating::Disliked).expect("set disliked");
        assert_eq!(cache.get_rating(&a).expect("get"), Some(Rating::Liked));

        // Перезапись оценки тем же треком не дублирует строки: ключ
        // составной (provider, id).
        cache.set_rating(&a, Rating::Disliked).expect("overwrite");
        assert_eq!(cache.get_rating(&a).expect("get"), Some(Rating::Disliked));

        let mut ratings = cache.ratings().expect("list");
        ratings.sort_by(|x, y| x.0.id.cmp(&y.0.id));
        assert_eq!(
            ratings,
            vec![(a.clone(), Rating::Disliked), (b.clone(), Rating::Disliked)]
        );
    }

    #[test]
    fn rating_none_deletes_row() {
        let (_dir, cache) = bench(u64::MAX);
        let id = TrackId::new(ProviderId::YTMUSIC, "vid-a");
        cache.set_rating(&id, Rating::Liked).expect("set");
        cache.set_rating(&id, Rating::None).expect("unset");
        assert_eq!(cache.get_rating(&id).expect("get"), None);
        assert!(cache.ratings().expect("list").is_empty());
    }

    #[test]
    fn rating_unknown_kind_is_skipped() {
        let (_dir, cache) = bench(u64::MAX);
        cache
            .conn
            .execute(
                "INSERT INTO ratings (provider, id, kind, updated_at)
                 VALUES ('ytmusic', 'good', 'liked', 0),
                        ('ytmusic', 'bad', 'meh', 0),
                        ('nosuch', 'x', 'liked', 0)",
                [],
            )
            .expect("insert");
        let ratings = cache.ratings().expect("list");
        assert_eq!(ratings.len(), 1, "мусорные строки пропущены: {ratings:?}");
        assert_eq!(ratings[0].0.id, "good");

        // Чтение одной записи тоже не поднимает мусорную строку.
        let bad = TrackId::new(ProviderId::YTMUSIC, "bad");
        assert_eq!(cache.get_rating(&bad).expect("get"), None);
    }

    #[test]
    fn append_continues_positions_after_max() {
        let (_dir, cache) = bench(u64::MAX);
        let provider = "ytmusic";
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "LM");
        let first: Vec<Track> = (0..3)
            .map(|i| track(ProviderId::YTMUSIC, &format!("a{i}"), &format!("Страница {i}")))
            .collect();
        cache
            .put_playlist_tracks(&playlist, &first)
            .expect("put first");

        // Догрузка второй страницы: позиции обязаны продолжиться с
        // MAX+1, а не с нуля — иначе порядок плейлиста перемешается.
        let second = vec![
            track(ProviderId::YTMUSIC, "b0", "Догрузка 0"),
            track(ProviderId::YTMUSIC, "b1", "Догрузка 1"),
        ];
        cache
            .append_playlist_tracks(provider, &playlist, &second)
            .expect("append");

        let mut expected = first.clone();
        expected.extend(second.clone());
        assert_eq!(cache.playlist_tracks(&playlist).expect("get"), expected);

        // Повторное чтение MAX внутри другой страницы плейлиста не
        // должно зацепить чужие позиции.
        let other = PlaylistId::new(ProviderId::YTMUSIC, "PLother");
        cache
            .put_playlist_tracks(&other, &first[..1])
            .expect("put other");
        cache
            .append_playlist_tracks(provider, &other, &second[..1])
            .expect("append other");
        assert_eq!(cache.playlist_tracks(&other).expect("get other").len(), 2);
    }

    #[test]
    fn continuation_cursor_survives_write_and_read() {
        let (_dir, cache) = bench(u64::MAX);
        let provider = "ytmusic";
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "LM");

        // Строки sync нет — дочитывать нечего.
        assert_eq!(
            cache
                .playlist_continuation(provider, &playlist)
                .expect("no row"),
            None
        );

        cache
            .put_playlist_continuation(provider, &playlist, Some("tok-2"), 100)
            .expect("put cursor");
        assert_eq!(
            cache.playlist_continuation(provider, &playlist).expect("get"),
            Some("tok-2".to_owned())
        );

        // Финальная страница: курсор пуст — плейлист дочитан.
        cache
            .put_playlist_continuation(provider, &playlist, None, 1100)
            .expect("clear cursor");
        assert_eq!(
            cache.playlist_continuation(provider, &playlist).expect("get"),
            None
        );
    }

    #[test]
    fn forget_playlist_sync_clears_the_cursor_too() {
        let (_dir, cache) = bench(u64::MAX);
        let provider = "ytmusic";
        let id = PlaylistId::new(ProviderId::YTMUSIC, "LM");
        cache
            .put_playlist_tracks(&id, &[track(ProviderId::YTMUSIC, "t1", "Трек")])
            .expect("put");
        cache
            .put_playlist_continuation(provider, &id, Some("tok-2"), 100)
            .expect("put cursor");

        // forget удаляет строку целиком: вместе с меткой свежести
        // сбрасывается и курсор, состав перечитывается с нуля.
        cache.forget_playlist_sync(&id).expect("forget");
        assert_eq!(
            cache.playlist_continuation(provider, &id).expect("get"),
            None,
            "курсор обязан сброситься вместе со строкой sync"
        );
    }

    #[test]
    fn playlist_sync_invalidation_forces_network_path() {
        let (_dir, cache) = bench(u64::MAX);
        let id = PlaylistId::new(ProviderId::YTMUSIC, "LM");
        let tracks = vec![track(ProviderId::YTMUSIC, "t1", "Трек")];
        cache.put_playlist_tracks(&id, &tracks).expect("put");
        assert_eq!(
            cache
                .playlist_tracks_if_fresh(&id, 600)
                .expect("fresh")
                .expect("попадание в TTL"),
            tracks
        );
        cache.forget_playlist_sync(&id).expect("forget");
        assert_eq!(
            cache.playlist_tracks_if_fresh(&id, 600).expect("stale"),
            None,
            "после сброса метки состав считается устаревшим"
        );
    }

    #[test]
    fn playlist_tracks_freshness_window() {
        let (_dir, cache) = bench(u64::MAX);
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "LM");
        let tracks: Vec<Track> = (0..3)
            .map(|i| track(ProviderId::YTMUSIC, &format!("t{i}"), &format!("Трек {i}")))
            .collect();

        // Никогда не синкался — в кэше метки нет, даже если состав
        // по какой-то причине на месте: идём в сеть.
        assert_eq!(cache.playlist_tracks_if_fresh(&playlist, 600).expect("get"), None);

        cache
            .put_playlist_tracks(&playlist, &tracks)
            .expect("put");
        // Свежая метка — читаем из кэша.
        assert_eq!(
            cache.playlist_tracks_if_fresh(&playlist, 600).expect("get"),
            Some(tracks.clone())
        );

        // Метку состарили — окно вышло, идём в сеть.
        cache
            .conn
            .execute(
                "UPDATE playlist_sync SET updated_at = ?3
                 WHERE provider = ?1 AND playlist = ?2",
                params![
                    playlist.provider.as_str(),
                    playlist.id.as_str(),
                    now_secs() - 601
                ],
            )
            .expect("age");
        assert_eq!(cache.playlist_tracks_if_fresh(&playlist, 600).expect("get"), None);
    }

    #[test]
    fn playlists_can_be_filtered_by_provider() {
        let (_dir, cache) = bench(u64::MAX);
        let from_yt = Playlist {
            id: PlaylistId::new(ProviderId::YTMUSIC, "LM"),
            title: "Лайки".to_owned(),
            subtitle: None,
            art_url: None,
            track_count: Some(42),
            page_url: None,
        };
        let from_sc = Playlist {
            id: PlaylistId::new(ProviderId::SOUNDCLOUD, "LM"),
            title: "Лайки".to_owned(),
            subtitle: None,
            art_url: None,
            track_count: None,
            page_url: None,
        };
        cache
            .put_playlists(&[from_yt.clone(), from_sc.clone()])
            .expect("put");

        let mut all = cache.playlists(None).expect("all");
        all.sort_by(|a, b| a.id.cmp(&b.id));
        let mut expected = vec![from_yt.clone(), from_sc.clone()];
        expected.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(all, expected);

        assert_eq!(
            cache.playlists(Some("ytmusic")).expect("filtered"),
            vec![from_yt]
        );
    }

    #[test]
    fn lookup_forgets_an_audio_file_that_disappeared() {
        let (_dir, cache) = bench(u64::MAX);
        let id = TrackId::new(ProviderId::YTMUSIC, "gone");
        let path = put_audio(&cache, &id, 16);
        assert_eq!(cache.lookup_audio(&id).expect("hit"), Some(path.clone()));

        std::fs::remove_file(&path).expect("rm");
        assert_eq!(cache.lookup_audio(&id).expect("miss"), None);

        // Запись обязана уйти вместе с файлом, иначе она навсегда висела
        // бы в учёте и в лимите.
        let stats = cache.stats().expect("stats");
        assert_eq!(stats.tracks, 0);
        assert_eq!(stats.bytes, 0);
    }

    #[test]
    fn audio_cache_rejects_hls_manifests() {
        for provider in [ProviderId::SOUNDCLOUD, ProviderId::YTMUSIC] {
            for content in [
                "#EXTM3U\n#EXT-X-VERSION:7\nsegment.m4s\n",
                "\u{feff}#EXTM3U\nsegment.ts\n",
            ] {
                let (_dir, cache) = bench(u64::MAX);
                let id = TrackId::new(provider, "manifest");
                let path = cache.audio_path(&id, "webm");
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, content).unwrap();
                assert!(matches!(
                    cache.register_audio(&id, &path, "webm"),
                    Err(CoreError::Cache { source, .. })
                        if source.kind() == io::ErrorKind::InvalidData
                ));
                assert_eq!(cache.lookup_audio(&id).unwrap(), None);
                let stats = cache.stats().unwrap();
                assert_eq!((stats.tracks, stats.bytes), (0, 0));
                assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
            }
        }
    }

    #[test]
    fn audio_cache_discards_legacy_manifest_but_keeps_audio() {
        let (_dir, cache) = bench(u64::MAX);
        let bad = TrackId::new(ProviderId::SOUNDCLOUD, "legacy");
        let good = TrackId::new(ProviderId::SOUNDCLOUD, "audio");
        let bad_path = put_audio(&cache, &bad, 16);
        let good_path = put_audio(&cache, &good, 32);
        cache.set_pinned(&[bad.clone(), good.clone()], true).unwrap();
        std::fs::write(&bad_path, b"\xef\xbb\xbf \n#EXTM3U\nsegment.m4s\n").unwrap();
        assert_eq!(cache.lookup_audio(&bad).unwrap(), None);
        assert_eq!(cache.lookup_audio(&bad).unwrap(), None);
        assert!(!bad_path.exists());
        assert_eq!(cache.lookup_audio(&good).unwrap(), Some(good_path));
        let stats = cache.stats().unwrap();
        assert_eq!((stats.tracks, stats.bytes), (1, 32));
        assert_eq!((stats.pinned_tracks, stats.pinned_bytes), (1, 32));
    }

    #[test]
    fn audio_cache_rejected_manifest_does_not_replace_pinned_audio() {
        let (_dir, cache) = bench(u64::MAX);
        let id = TrackId::new(ProviderId::SOUNDCLOUD, "audio");
        let good_path = put_audio(&cache, &id, 3);
        cache.set_pinned(std::slice::from_ref(&id), true).unwrap();
        let manifest_path = cache.audio_path(&id, "webm");
        std::fs::write(&manifest_path, "#EXTM3U\n").unwrap();

        assert!(matches!(
            cache.register_audio(&id, &manifest_path, "webm"),
            Err(CoreError::Cache { source, .. })
                if source.kind() == io::ErrorKind::InvalidData
        ));
        assert_eq!(cache.lookup_audio(&id).unwrap(), Some(good_path));
        let stats = cache.stats().unwrap();
        assert_eq!((stats.tracks, stats.bytes), (1, 3));
        assert_eq!((stats.pinned_tracks, stats.pinned_bytes), (1, 3));
    }

    #[test]
    fn lookup_makes_an_audio_file_the_freshest() {
        let (_dir, cache) = bench(6);
        let old = TrackId::new(ProviderId::YTMUSIC, "old");
        let fresh = TrackId::new(ProviderId::YTMUSIC, "fresh");
        let old_path = put_audio(&cache, &old, 6);
        let fresh_path = put_audio(&cache, &fresh, 6);
        set_accessed_at(&cache, &old, 100);
        set_accessed_at(&cache, &fresh, 200);

        // Обращение к старому делает свежим его, а не «fresh»: на этом
        // держится LRU, и без этого вытеснялось бы то, что слушают.
        assert!(cache.lookup_audio(&old).expect("hit").is_some());
        assert_eq!(cache.gc().expect("gc"), 6);

        assert!(old_path.exists());
        assert!(!fresh_path.exists());
    }

    #[test]
    fn lookup_touches_accessed_at_only_after_the_threshold() {
        let (_dir, cache) = bench(u64::MAX);
        let id = TrackId::new(ProviderId::YTMUSIC, "throttle");
        put_audio(&cache, &id, 16);
        let now = now_secs();
        set_accessed_at(&cache, &id, now);

        // Метка свежая (порог не вышел) — повторное попадание её не
        // трогает, то есть не порождает коммит на каждый скип.
        cache.lookup_audio(&id).expect("hit fresh");
        let touched: i64 = cache
            .conn
            .query_row(
                "SELECT accessed_at FROM audio WHERE provider = ?1 AND id = ?2",
                params![id.provider.as_str(), id.id.as_str()],
                |row| row.get(0),
            )
            .expect("read");
        assert_eq!(touched, now);

        // Запись с искусственно старой меткой обновляется до текущего
        // времени — LRU продолжает работать.
        set_accessed_at(&cache, &id, now - ACCESS_TOUCH_INTERVAL_SECS);
        cache.lookup_audio(&id).expect("hit stale");
        let refreshed: i64 = cache
            .conn
            .query_row(
                "SELECT accessed_at FROM audio WHERE provider = ?1 AND id = ?2",
                params![id.provider.as_str(), id.id.as_str()],
                |row| row.get(0),
            )
            .expect("read");
        assert!(refreshed >= now);
    }

    #[test]
    fn gc_evicts_the_oldest_unpinned_and_never_a_pinned() {
        let (_dir, cache) = bench(6);
        let pinned = TrackId::new(ProviderId::YTMUSIC, "pinned");
        let middle = TrackId::new(ProviderId::YTMUSIC, "middle");
        let newest = TrackId::new(ProviderId::YTMUSIC, "newest");
        let pinned_path = put_audio(&cache, &pinned, 6);
        let middle_path = put_audio(&cache, &middle, 6);
        let newest_path = put_audio(&cache, &newest, 6);
        cache
            .set_pinned(std::slice::from_ref(&pinned), true)
            .expect("pin");
        set_accessed_at(&cache, &pinned, 100);
        set_accessed_at(&cache, &middle, 200);
        set_accessed_at(&cache, &newest, 300);

        // Незакреплённых 12 байт при лимите 6: вытесняется ровно один —
        // самый старый из незакреплённых.
        assert_eq!(cache.gc().expect("gc"), 6);
        assert!(!middle_path.exists());
        assert!(newest_path.exists());
        assert!(pinned_path.exists(), "закреплённое не вытесняется никогда");

        // Закреплённые часы в лимит не входят: второй прогон не должен
        // тронуть ни их, ни оставшийся свежий файл.
        assert_eq!(cache.gc().expect("gc"), 0);
        assert!(pinned_path.exists());
        assert!(newest_path.exists());

        let stats = cache.stats().expect("stats");
        assert_eq!(stats.tracks, 2);
        assert_eq!(stats.bytes, 12);
        assert_eq!(stats.limit_bytes, 6);
        assert_eq!(stats.pinned_tracks, 1);
        assert_eq!(stats.pinned_bytes, 6);
    }

    #[test]
    fn audio_path_cannot_escape_the_cache_dir() {
        let (dir, cache) = bench(u64::MAX);
        let root = Paths::under(dir.path()).audio_dir();
        let provider_dir = cache.paths.audio_dir_for("ytmusic");

        for hostile in ["../../etc/passwd", "/etc/passwd", "a/../../b", "..", "трек/../../x"] {
            let id = TrackId::new(ProviderId::YTMUSIC, hostile);
            let path = cache.audio_path(&id, "opus");
            assert!(path.starts_with(&root), "{path:?} ушёл из {root:?}");
            assert!(
                !path.components().any(|c| matches!(c, Component::ParentDir)),
                "{path:?} содержит переход вверх"
            );
            assert_eq!(path.parent(), Some(provider_dir.as_path()), "{path:?}");
        }

        // Расширение приходит от провайдера и режет путь точно так же.
        let sneaky = cache.audio_path(&TrackId::new(ProviderId::YTMUSIC, "ok"), "../../x");
        assert!(sneaky.starts_with(&root), "{sneaky:?} ушёл из {root:?}");
        assert_eq!(sneaky.parent(), Some(provider_dir.as_path()));
    }
}
