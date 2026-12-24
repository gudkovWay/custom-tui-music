//! Провайдер SoundCloud: каталог через api-v2, поток через yt-dlp.
//!
//! Правило крейта, нарушение которого = брак: **ни одна структура
//! ответа SoundCloud не покидает этот крейт**. Наружу уходят только
//! типы `tmus-core`, общие для всех провайдеров (см. `tmus-core/src/
//! model.rs`).
//!
//! Замеры, на которых держатся решения (21.09.2026):
//! - резолв `yt-dlp` по `https://api.soundcloud.com/tracks/<id>` →
//!   m4a 160k;
//! - auth: POST `api-auth.soundcloud.com/connect/session` → 200/401;
//! - api-v2: `/search/tracks|albums|playlists|users`,
//!   `/search/queries`, `/me/playlists`, `/playlists/{id}`,
//!   `/e1/me/track_likes` (PUT/DELETE), `/stream`, POST/PUT/DELETE
//!   `/playlists`. Все — с `client_id` в query; auth-эндпоинты без
//!   oauth-параметра отвечают 404, а не 401.

mod api;
mod auth;
mod parse;

use std::collections::HashSet;
use std::io;
use std::sync::Arc;

use async_trait::async_trait;
use tmus_core::config::Config;
use tmus_core::cookies::CookieSource;
use tmus_core::error::CoreError;
use tmus_core::model::{
    ArtistFeedKind, ArtistId, ArtistProfile, ArtistSummary, AuthStatus, CatalogCapabilities,
    HomePage, Playlist, PlaylistId, ProviderId, RadioPage, Rating, SearchKind, SearchResult,
    StreamSource, Track, TrackId,
};
use tmus_provider::ytdlp::{YtDlp, YtDlpRequest};
use tmus_provider::{
    Account, Catalog, Provider, ProviderError, Resolver, Result, TrackPage,
};

use crate::api::Api;
use crate::auth::ScAuth;

/// Имя для UI. Не из конфига: это имя сервиса, а не пользовательская
/// настройка.
const DISPLAY_NAME: &str = "SoundCloud";

/// Селектор формата для yt-dlp: прогрессивный HTTP-аудио, HLS — только
/// фолбэком. См. поле `SoundCloud::format`.
const SC_FORMAT: &str = "bestaudio[protocol*=http]/bestaudio";

/// Провайдер SoundCloud.
pub struct SoundCloud {
    id: ProviderId,
    auth: Arc<ScAuth>,
    api: Api,
    yt_dlp: YtDlp,
    /// Формат резолва: прогрессивный MP3, а не HLS. Замерено 21.09.2026:
    /// yt-dlp на SoundCloud выбирает HLS-манифест (aac 160k), и офлайн-кэш
    /// сохранил бы `playlist.m3u8` вместо аудио — «скачано, но не играет
    /// офлайн». `protocol*=http` отдаёт прямой `cf-media.sndcdn.com/….mp3`
    /// (128k), который кэшируется честно. Конфиг `audio_format` для
    /// SoundCloud не применяется: его селекторы написаны под YouTube.
    format: &'static str,
    /// Сессия для yt-dlp. Cookies у api-v2 берёт [`ScAuth`] — из того
    /// же источника, но своим jar'ом; источнику здесь принадлежит
    /// последнее слово, потому что его перечитывает `refresh`.
    cookies: CookieSource,
}

impl SoundCloud {
    /// Собрать провайдера.
    ///
    /// Cookies приходят снаружи готовым [`CookieSource`]: автодетект
    /// профиля браузера — дело ядра, а не провайдера, и одна ошибка
    /// настройки должна выглядеть одинаково у всех провайдеров.
    pub fn new(config: &Config, cookies: CookieSource) -> tmus_core::Result<Self> {
        let auth = Arc::new(ScAuth::load(&cookies)?);
        let api = Api::new(Arc::clone(&auth), config)
            // Сборка HTTP-клиента — отказ окружения (TLS-бэкенд), а не
            // сервиса: `ProviderError::Network` здесь соврал бы про
            // причину (образец — `YtMusic::new`).
            .map_err(|error| CoreError::Io(io::Error::other(error.to_string())))?;

        Ok(Self {
            id: ProviderId::SOUNDCLOUD,
            auth,
            api,
            yt_dlp: YtDlp::new(config.yt_dlp.clone()),
            format: SC_FORMAT,
            cookies,
        })
    }
}

#[async_trait]
impl Account for SoundCloud {
    fn provider(&self) -> ProviderId {
        self.id
    }

    /// Реализовано: оценки и создание/удаление плейлистов. Правка
    /// состава (add/remove) не заявляется: JSON-протокол PUT-правки
    /// сервис отвергает 400, см. `playlist_add`.
    fn capabilities(&self) -> CatalogCapabilities {
        CatalogCapabilities {
            rate: true,
            playlist_create: true,
            playlist_add: false,
            playlist_remove: false,
            playlist_delete: true,
        }
    }

    fn display_name(&self) -> &str {
        DISPLAY_NAME
    }

    fn glyph(&self) -> &'static str {
        "☁"
    }

    fn color(&self) -> &'static str {
        "#ff5500"
    }

    fn auth(&self) -> AuthStatus {
        self.auth.cached()
    }

    async fn refresh(&self) -> Result<AuthStatus> {
        // Сначала перечитываем cookies: пользователь мог залогиниться
        // уже после старта демона, и тогда чинить нечего.
        let reloaded =
            self.auth
                .reload(&self.cookies)
                .map_err(|error| ProviderError::Auth {
                    provider: self.id,
                    reason: error.to_string(),
                })?;
        // Сбрасываем кэш uid: пользователь мог перелогиниться в другой аккаунт.
        self.api.clear_uid();
        if matches!(reloaded, AuthStatus::Missing { .. }) {
            return Ok(reloaded);
        }

        // Токен на месте — но живой ли он, знает только сервис.
        match self.api.verify_session().await {
            // Отказ уже помечен внутри клиента (401 → `Expired`), а
            // для UI это не ошибка, а состояние.
            Ok(AuthStatus::Ready) => {
                self.auth.mark_ready();
                Ok(AuthStatus::Ready)
            }
            Err(ProviderError::Auth { .. }) => Ok(self.auth.cached()),
            Ok(status) => Ok(status),
            Err(other) => Err(other),
        }
    }
}

#[async_trait]
impl Catalog for SoundCloud {
    fn provider(&self) -> ProviderId {
        self.id
    }

    async fn search(&self, query: &str, kind: SearchKind) -> Result<Vec<SearchResult>> {
        let page = self.api.search(query, kind).await?;
        let found = if kind == SearchKind::Artists {
            parse::search_artists_ranked(&page)
        } else {
            parse::search_results(&page)
        };
        // Вид уже отфильтрован сервисом (отдельный эндпоинт), но отбор
        // дублируется: ответ без учёта вида не должен подсунуть TUI
        // артистов в список треков.
        Ok(found
            .into_iter()
            .filter(|result| matches_kind(result, kind))
            .collect())
    }

    async fn suggest(&self, query: &str) -> Result<Vec<String>> {
        let page = self.api.suggest(query).await?;
        Ok(parse::suggestions_of(&page))
    }

    async fn playlists(&self) -> Result<Vec<Playlist>> {
        let page = self.api.me_playlists().await?;
        Ok(parse::playlists(&page))
    }

    async fn playlist_tracks(&self, playlist: &PlaylistId) -> Result<Vec<Track>> {
        // Дочитываем целиком с защитой от зацикливания курсора.
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen = std::collections::HashSet::new();
        const MAX_PLAYLIST_PAGES: usize = 50;
        for _ in 0..MAX_PLAYLIST_PAGES {
            let page = self
                .playlist_tracks_page(playlist, cursor.as_deref())
                .await?;
            all.extend(page.tracks);
            match page.next {
                Some(next) if seen.insert(next.clone()) => cursor = Some(next),
                _ => return Ok(all),
            }
        }
        Ok(all)
    }

    /// Страница треков плейлиста. Первая (`cursor: None`) идёт через
    /// `/playlists/{id}`: там вложенный `tracks` с собственным
    /// `next_href`. Продолжение (`Some(url)`) — готовый `next_href`,
    /// чья коллекция уже плоская. Разные формы ответа разбирают
    /// разные функции `parse` — сервису так проще ломаться по-своему
    /// на каждом конце.
    async fn playlist_tracks_page(
        &self,
        playlist: &PlaylistId,
        cursor: Option<&str>,
    ) -> Result<TrackPage> {
        if playlist.provider != self.id {
            return Err(ProviderError::NoSuchPlaylist(playlist.clone()));
        }
        let (tracks, next) = match cursor {
            None => {
                let page = self.api.playlist(&playlist.id).await?;
                let (mut tracks, stub_ids) = parse::playlist_tracks_with_stubs(&page);
                if !stub_ids.is_empty() {
                    for chunk in stub_ids.chunks(50) {
                        if let Ok(hydrated) = self.api.tracks_by_ids(chunk).await {
                            tracks.extend(parse::tracks_array(&hydrated));
                        }
                    }
                }
                (tracks, None)
            }
            Some(url) => {
                let page = self.api.get_url(url).await?;
                parse::collection_page(&page)
            }
        };
        Ok(TrackPage { tracks, next })
    }

    /// Лайки. Звуковый лайк — не плейлист (в отличие от YouTube Music):
    /// отдельный эндпоинт с пагинацией `next_href`. Страницы — по 200
    /// (лимит сервиса), продолжения приходят такими же like-объектами,
    /// поэтому разбор у всех страниц один — [`parse::liked_of`].
    async fn liked_page(&self, cursor: Option<&str>) -> Result<TrackPage> {
        // None — свежий запрос лимита; Some — готовый `next_href` из
        // прошлого ответа, отдельного разбора не требует.
        let page = match cursor {
            None => self.api.likes(200).await?,
            Some(url) => self.api.get_url(url).await?,
        };
        let (tracks, next) = parse::liked_of(&page);
        Ok(TrackPage { tracks, next })
    }

    async fn liked(&self) -> Result<Vec<Track>> {
        // Дочитываем до `next_href = None`; повтор `next_href` —
        // зацикливание сервиса, о нём предупреждаем и отдаём собранное.
        let mut all = Vec::new();
        let mut seen = HashSet::new();
        let (mut page_items, mut next) = {
            let page = self.api.likes(200).await?;
            parse::liked_of(&page)
        };
        all.append(&mut page_items);
        while let Some(url) = next {
            if !seen.insert(url.clone()) {
                tracing::warn!(
                    provider = "soundcloud",
                    href = %url,
                    "лайки не дочитаны: сервис зациклил next_href"
                );
                break;
            }
            let page = self.api.get_url(&url).await?;
            let (page_items, next_href) = parse::liked_of(&page);
            all.extend(page_items);
            next = next_href;
        }
        Ok(all)
    }

    /// Поток — одним куском: у стрима SoundCloud продолжения курсором
    /// в [`Catalog::home_page`] не заводим. Повторный вызов с чужим
    /// или истёкшим токеном обязан кончиться пустой страницей, а не
    /// сетевым ходом или ошибкой.
    async fn home_page(&self, cursor: Option<&str>) -> Result<HomePage> {
        if cursor.is_some() {
            return Ok(HomePage { shelves: Vec::new(), next: None });
        }
        let page = self.api.stream().await?;
        Ok(HomePage {
            shelves: parse::stream_shelves(&page),
            next: None,
        })
    }

    async fn rate(&self, id: &TrackId, rating: Rating) -> Result<()> {
        // Чужой трек — не наша оценка: провайдер отвечает только за
        // свои идентификаторы.
        if id.provider != self.id {
            return Err(ProviderError::NoSuchTrack(id.clone()));
        }
        match rating {
            Rating::Liked => self.api.like(&id.id).await,
            Rating::None => self.api.unlike(&id.id).await,
            // У SoundCloud нет дизлайка: оценка остаётся локальной у
            // демона. Это не ошибка — вызывающий обязан трактовать
            // отсутствие поддержки как штатный случай.
            Rating::Disliked => Ok(()),
        }
    }

    async fn playlist_create(&self, title: &str) -> Result<Playlist> {
        let page = self.api.create_playlist(title).await?;
        // Сервис обязан вернуть собранный плейлист; без него дальше
        // работать нечем — это поломка формата, а не пустой результат.
        parse::playlist(&page).ok_or_else(|| ProviderError::Format {
            provider: self.id,
            reason: "ответ на создание плейлиста не содержит плейлиста".into(),
        })
    }

    async fn playlist_add(&self, playlist: &PlaylistId, track: &TrackId) -> Result<()> {
        // И плейлист, и трек обязаны быть нашими: править чужой
        // идентификатор провайдер не может.
        if playlist.provider != self.id {
            return Err(ProviderError::NoSuchPlaylist(playlist.clone()));
        }
        if track.provider != self.id {
            return Err(ProviderError::NoSuchTrack(track.clone()));
        }
        // Правка состава (PUT /playlists/:id) переехала на JSON-протокол
        // веб-клиента, формат которого не подтверждён живым запросом:
        // все опробованные тела (id, urn, полные объекты треков) сервис
        // отвергает 400. Честный Unsupported лучше молчаливой лжи.
        Err(ProviderError::Unsupported {
            provider: self.id,
            what: "добавление в плейлист",
        })
    }

    async fn playlist_remove(&self, playlist: &PlaylistId, track: &TrackId) -> Result<()> {
        if playlist.provider != self.id {
            return Err(ProviderError::NoSuchPlaylist(playlist.clone()));
        }
        if track.provider != self.id {
            return Err(ProviderError::NoSuchTrack(track.clone()));
        }
        // См. playlist_add: PUT полного состава не подтверждён.
        Err(ProviderError::Unsupported {
            provider: self.id,
            what: "удаление из плейлиста",
        })
    }

    async fn playlist_delete(&self, playlist: &PlaylistId) -> Result<()> {
        if playlist.provider != self.id {
            return Err(ProviderError::NoSuchPlaylist(playlist.clone()));
        }
        self.api.delete_playlist(&playlist.id).await
    }

    async fn artist(&self, artist: &ArtistId) -> Result<ArtistProfile> {
        if artist.provider != self.id {
            return Err(ProviderError::Format {
                provider: self.id,
                reason: format!("чужой провайдер артиста: {}", artist.provider),
            });
        }
        api::validate_sc_id(&artist.id)?;
        let id = artist.id.as_str();
        let (user_res, top_res, tracks_res, albums_res, playlists_res, related_res) = tokio::join!(
            self.api.user(id),
            self.api.user_toptracks(id, 20),
            self.api.user_tracks(id, 20),
            self.api.user_albums(id, 20),
            self.api.user_playlists(id, 20),
            self.api.user_related_artists(id, 12),
        );
        let user = user_res?;
        let top = top_res.ok();
        let tracks = tracks_res.ok();
        let albums = albums_res.ok();
        let playlists = playlists_res.ok();
        let related = related_res.ok();
        parse::artist_profile(
            &user,
            top.as_ref(),
            tracks.as_ref(),
            albums.as_ref(),
            playlists.as_ref(),
            related.as_ref(),
        )
        .ok_or_else(|| ProviderError::Format {
            provider: self.id,
            reason: format!("профиль артиста {} не разобрался", artist.id),
        })
    }

    async fn artist_tracks_page(
        &self,
        artist: &ArtistId,
        cursor: Option<&str>,
    ) -> Result<TrackPage> {
        if artist.provider != self.id {
            return Err(ProviderError::Format {
                provider: self.id,
                reason: format!("чужой провайдер артиста: {}", artist.provider),
            });
        }
        let Some(url) = cursor else {
            return Ok(TrackPage { tracks: Vec::new(), next: None });
        };
        let page = self.api.get_url(url).await?;
        let (tracks, next) = parse::collection_page(&page);
        Ok(TrackPage { tracks, next })
    }

    async fn track_artist(&self, track: &TrackId) -> Result<Option<ArtistSummary>> {
        if track.provider != self.id {
            return Err(ProviderError::NoSuchTrack(track.clone()));
        }
        let page = self.api.track_meta(&track.id).await?;
        Ok(page.get("user").and_then(parse::artist_summary))
    }

    async fn radio(&self, seed: &TrackId, cursor: Option<&str>) -> Result<RadioPage> {
        if seed.provider != self.id {
            return Err(ProviderError::NoSuchTrack(seed.clone()));
        }
        let page = match cursor {
            None => self.api.track_related(&seed.id, 20).await?,
            Some(url) => self.api.get_url(url).await?,
        };
        let (tracks, next) = parse::collection_page(&page);
        Ok(RadioPage { tracks, next })
    }

    async fn artist_feed(&self, artist: &ArtistId, kind: ArtistFeedKind) -> Result<Vec<Track>> {
        if artist.provider != self.id {
            return Err(ProviderError::Format {
                provider: self.id,
                reason: format!("чужой провайдер артиста: {}", artist.provider),
            });
        }
        api::validate_sc_id(&artist.id)?;
        match kind {
            ArtistFeedKind::Reposts => {
                let page = self.api.user_stream(&artist.id, 30).await?;
                Ok(parse::stream_reposts(&page))
            }
            ArtistFeedKind::Likes => {
                let page = self.api.user_track_likes(&artist.id, 30).await?;
                Ok(parse::liked_of(&page).0)
            }
        }
    }
}

#[async_trait]
impl Resolver for SoundCloud {
    fn provider(&self) -> ProviderId {
        self.id
    }

    async fn resolve(&self, track: &TrackId) -> Result<StreamSource> {
        if track.provider != self.id {
            return Err(ProviderError::NoSuchTrack(track.clone()));
        }
        api::validate_sc_id(&track.id)?;

        // Сначала пробуем прямой api-v2 progressive-стрим (~150мс, без Python yt-dlp).
        match self.api.resolve_progressive_stream(&track.id).await {
            Ok(Some((url, expires_at))) => {
                tracing::info!(
                    provider = "soundcloud",
                    track_id = %track.id,
                    "поток резолвлен напрямую через api-v2"
                );
                return Ok(StreamSource::Remote {
                    url,
                    user_agent: None,
                    expires_at,
                });
            }
            Ok(None) => {
                tracing::debug!(
                    provider = "soundcloud",
                    track_id = %track.id,
                    "progressive transcoding отсутствует, фолбэк на yt-dlp"
                );
            }
            Err(err) => {
                tracing::debug!(
                    provider = "soundcloud",
                    track_id = %track.id,
                    %err,
                    "прямой резолв SoundCloud не удался, фолбэк на yt-dlp"
                );
            }
        }

        let page_url = format!("https://api.soundcloud.com/tracks/{}", track.id);
        let media = self
            .yt_dlp
            .media(&YtDlpRequest {
                provider: self.id,
                page_url: &page_url,
                format: self.format,
                extractor_args: &[],
                cookies: Some(&self.cookies),
            })
            .await?;
        tracing::info!(
            provider = "soundcloud",
            track_id = %track.id,
            ext = %media.ext,
            "поток резолвлен через yt-dlp"
        );
        Ok(YtDlp::to_stream_source(media))
    }
}

impl Provider for SoundCloud {
    fn account(&self) -> &dyn Account {
        self
    }

    fn catalog(&self) -> &dyn Catalog {
        self
    }

    fn resolver(&self) -> &dyn Resolver {
        self
    }
}

/// Совпадает ли найденное с запрошенным видом.
///
/// Альбом выражается плейлистом (в модели нет типа «альбом»), поэтому
/// `Albums` и `Playlists` проверяются одинаково — разделяет их сервис.
fn matches_kind(result: &SearchResult, kind: SearchKind) -> bool {
    kind.matches_result(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tmus_core::model::PlaylistId;

    #[test]
    fn kind_filter_matches_catalog_types() {
        use tmus_core::model::{Playlist, Track, TrackId};

        let track = SearchResult::Track(Track {
            id: TrackId::new(ProviderId::SOUNDCLOUD, "1"),
            title: "t".into(),
            artists: vec![],
            album: None,
            duration: None,
            art_url: None,
            page_url: None,
            artist_id: None,
            artist_refs: Vec::new(),
            album_id: None,
            plays: None,
            year: None,
        });
        let pl = SearchResult::Playlist(Playlist {
            id: PlaylistId::new(ProviderId::SOUNDCLOUD, "2"),
            title: "p".into(),
            subtitle: None,
            art_url: None,
            track_count: None,
            page_url: None,
        });
        let artist = SearchResult::Artist {
            provider: ProviderId::SOUNDCLOUD,
            id: "3".into(),
            name: "a".into(),
            art_url: None,
            subtitle: None,
            page_url: None,
        };

        assert!(matches_kind(&track, SearchKind::Tracks));
        assert!(!matches_kind(&pl, SearchKind::Tracks));
        // Альбомы выражаются плейлистом.
        assert!(matches_kind(&pl, SearchKind::Albums));
        assert!(matches_kind(&pl, SearchKind::Playlists));
        assert!(matches_kind(&artist, SearchKind::Artists));
        assert!(!matches_kind(&artist, SearchKind::Tracks));
    }

    #[tokio::test]
    async fn resolve_rejects_foreign_track() {
        // Провайдер собирается без сети: cookies из файла не читаются
        // до load, поэтому здесь проверяется только граница чужого id.
        // Сборка Api требует Config — берём дефолтный.
        let dir = std::env::temp_dir().join(format!("sc-resolve-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("временный каталог создаётся");
        let path = dir.join("cookies.txt");
        std::fs::write(&path, ".soundcloud.com\tTRUE\t/\tFALSE\t0\toauth_token\ttok")
            .expect("файл cookies пишется");
        let provider = SoundCloud::new(
            &Config::default(),
            CookieSource::File { path },
        )
        .expect("провайдер собирается");
        let foreign = TrackId::new(ProviderId::YTMUSIC, "1");
        let error = provider
            .resolve(&foreign)
            .await
            .expect_err("чужой трек отвергается без yt-dlp");
        assert!(matches!(error, ProviderError::NoSuchTrack(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
