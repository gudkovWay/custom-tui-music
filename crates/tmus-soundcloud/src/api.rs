//! HTTP-клиент api-v2 SoundCloud.
//!
//! Структуры ответов наружу не уходят: [`request`] возвращает
//! `serde_json::Value`, разбор — дело [`crate::parse`]. То же правило
//! крейта, что и у InnerTube: неофициальный API меняется молча, и
//! поломка должна оставаться внутри провайдера.
//!
//! Замеры, на которых держатся решения (21.09.2026):
//! - `POST api-auth.soundcloud.com/connect/session` с телом
//!   `{"session":{"access_token":…}}` → 200 на живой сессии, 401 на
//!   отвергнутой;
//! - `client_id` не нужен в заголовках, но обязателен в query каждого
//!   запроса к api-v2; без oauth-параметра auth-эндпоинты отвечают
//!   404, а не 401.

use std::sync::{PoisonError, RwLock};
use std::time::Duration;

use serde_json::{Value, json};
use tmus_core::config::Config;
use tmus_core::model::{ProviderId, SearchKind};
use tmus_provider::ProviderError;

use crate::auth::{ScAuth, MISSING_HINT};

const API_BASE: &str = "https://api-v2.soundcloud.com/";
const SESSION_URL: &str = "https://api-auth.soundcloud.com/connect/session";

/// Живой client_id. Извлечение с сайта — ленивое: ходить в сеть за
/// JS-ассетами на старте демона нельзя, поэтому стартуем с известного
/// рабочего значения и переизвлекаем только после отказа.
const FALLBACK_CLIENT_ID: &str = "wWpjnJprPZHR7iMxKjkXiVEcOEGPrC6t";

/// Десктопный Chrome: на «пустой» User-Agent сервис отвечает иначе
/// (та же причина, что в `tmus-ytmusic/src/innertube.rs`).
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) \
                          Chrome/124.0.0.0 Safari/537.36";

/// Зависший запрос хуже ошибки: каталог за ним просто не отвечает.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Сниппет тела в ошибку разбора. Режется по символам, а не по байтам:
/// в теле бывает UTF-8.
const SNIPPET_CHARS: usize = 240;

/// HTTP-клиент api-v2 SoundCloud.
pub struct Api {
    http: reqwest::Client,
    auth: std::sync::Arc<ScAuth>,
    /// client_id кэшируется: строка живёт месяцами, а переизвлечение
    /// стоит похода в сеть за страницей и JS-ассетами. Пустая строка —
    /// маркер «кэш отравлен, надо переизвлечь».
    client_id: RwLock<String>,
    /// Числовой id аккаунта из `/me`. Пути библиотеки строятся как
    /// `users/:userId/…`: `me/…` у SoundCloud отвалился (404).
    uid: RwLock<Option<String>>,
}

impl Api {
    pub fn new(auth: std::sync::Arc<ScAuth>, config: &Config) -> Result<Self, ProviderError> {
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|error| ProviderError::Network(error.to_string()))?;
        // Оверрайд из конфига сильнее фолбэка: секция
        // `[providers.soundcloud] client_id = "…"` существует ровно на
        // случай, когда фолбэк умер, а ленивое извлечение не сработало.
        let client_id = config
            .provider("soundcloud")
            .client_id
            .clone()
            .unwrap_or_else(|| FALLBACK_CLIENT_ID.to_owned());
        Ok(Self {
            http,
            auth,
            client_id: RwLock::new(client_id),
            uid: RwLock::new(None),
        })
    }

    /// Сбросить кэш числового id аккаунта при смене/перезагрузке сессии.
    pub fn clear_uid(&self) {
        *write(&self.uid) = None;
    }

    /// Числовой id аккаунта из `/me`, кэшируется.
    async fn uid(&self) -> Result<String, ProviderError> {
        if let Some(uid) = read(&self.uid) {
            return Ok(uid);
        }
        let me = self.request(reqwest::Method::GET, "me", &[], None, true).await?;
        let uid = me
            .get("id")
            .and_then(Value::as_u64)
            .map(|id| id.to_string())
            .ok_or_else(|| ProviderError::Format {
                provider: ProviderId::SOUNDCLOUD,
                reason: "в ответе /me нет id".into(),
            })?;
        *write(&self.uid) = Some(uid.clone());
        Ok(uid)
    }

    /// oauth-токен из auth — заголовок `Authorization: OAuth …`.
    fn oauth(&self) -> Option<String> {
        self.auth.token().map(|token| format!("OAuth {token}"))
    }

    fn client_id(&self) -> String {
        read(&self.client_id)
    }

    /// Обёртка запроса api-v2. `path_or_url` — путь относительно
    /// [`API_BASE`] либо абсолютный URL (продолжения пагинации приходят
    /// готовыми `next_href` с уже вшитым `client_id`, поэтому их
    /// склеивать нельзя).
    ///
    /// `form` — тело как форма (`POST/PUT/DELETE` плейлистов SoundCloud
    /// принимает form-urlencoded, а не JSON). `auth_required` — ход с
    /// `Authorization: OAuth`; его отказ трактуется как сбой сессии, а
    /// не как мёртвый client_id.
    async fn request(
        &self,
        method: reqwest::Method,
        path_or_url: &str,
        query: &[(&str, &str)],
        json: Option<&Value>,
        auth_required: bool,
    ) -> Result<Value, ProviderError> {
        if auth_required && self.oauth().is_none() {
            return Err(ProviderError::Auth {
                provider: ProviderId::SOUNDCLOUD,
                reason: "нужна авторизация".into(),
            });
        }
        let mut attempt = 0;
        loop {
            // URL собирается ВНУТРИ цикла, чтобы повтор после переизвлечения
            // client_id действительно подставил свежий ключ (в т.ч. в next_href).
            let url = self.build_url(path_or_url)?;
            let mut req = self.http.request(method.clone(), &url).query(query);
            if let Some(oauth) = self.oauth() {
                req = req.header(reqwest::header::AUTHORIZATION, oauth);
            }
            if let Some(cookie) = self.auth.cookie_header() {
                req = req.header(reqwest::header::COOKIE, cookie);
            }
            if let Some(json) = json {
                req = req.json(json);
            }
            let response = req
                .send()
                .await
                .map_err(|error| ProviderError::Network(error.to_string()))?;
            let status = response.status();
            match status.as_u16() {
                200 | 201 => {
                    let value: Value = response
                        .json()
                        .await
                        .map_err(|error| ProviderError::Format {
                            provider: ProviderId::SOUNDCLOUD,
                            reason: format!("тело {status} не разбирается как JSON: {error}"),
                        })?;
                    return Ok(value);
                }
                204 => return Ok(Value::Null),
                _ => {}
            }

            let body = response.text().await.unwrap_or_default();
            if status.as_u16() == 401 && auth_required {
                self.auth.mark_expired();
                return Err(ProviderError::Auth {
                    provider: ProviderId::SOUNDCLOUD,
                    reason: "сессия отвергнута".into(),
                });
            }
            if matches!(status.as_u16(), 401 | 403) && attempt == 0 {
                attempt += 1;
                let fresh = self.extract_client_id().await?;
                *write(&self.client_id) = fresh;
                tracing::debug!(
                    provider = "soundcloud",
                    status = status.as_u16(),
                    "отказ с client_id, переизвлекли и повторяем"
                );
                continue;
            }
            if matches!(status.as_u16(), 401 | 403) {
                if auth_required {
                    self.auth.mark_expired();
                }
                return Err(ProviderError::Auth {
                    provider: ProviderId::SOUNDCLOUD,
                    reason: format!("HTTP {status}; тело: {}", snippet(&body)),
                });
            }
            return Err(ProviderError::Format {
                provider: ProviderId::SOUNDCLOUD,
                reason: format!("HTTP {status}; тело: {}", snippet(&body)),
            });
        }
    }

    /// URL запроса: абсолютный — строго проверяем хост `api-v2.soundcloud.com`
    /// (защита от утечки OAuth/Cookie через подменённый `next_href`) и
    /// обновляем `client_id`; относительный — приклеиваем к [`API_BASE`].
    fn build_url(&self, path_or_url: &str) -> Result<String, ProviderError> {
        let cid = self.client_id();
        if path_or_url.starts_with("https://") || path_or_url.starts_with("http://") {
            let mut parsed = reqwest::Url::parse(path_or_url).map_err(|e| {
                ProviderError::Format {
                    provider: ProviderId::SOUNDCLOUD,
                    reason: format!("невалидный URL SoundCloud: {e}"),
                }
            })?;
            if parsed.scheme() != "https"
                || parsed.host_str() != Some("api-v2.soundcloud.com")
            {
                return Err(ProviderError::Format {
                    provider: ProviderId::SOUNDCLOUD,
                    reason: format!(
                        "запрещённый хост в SoundCloud URL: {:?}",
                        parsed.host_str()
                    ),
                });
            }
            // Подменяем client_id на актуальный, если он был в query.
            let pairs: Vec<(String, String)> = parsed
                .query_pairs()
                .map(|(k, v)| {
                    if k == "client_id" && !cid.is_empty() {
                        (k.into_owned(), cid.clone())
                    } else {
                        (k.into_owned(), v.into_owned())
                    }
                })
                .collect();
            let has_cid = pairs.iter().any(|(k, _)| k == "client_id");
            {
                let mut q = parsed.query_pairs_mut();
                q.clear();
                for (k, v) in pairs {
                    q.append_pair(&k, &v);
                }
                if !has_cid && !cid.is_empty() {
                    q.append_pair("client_id", &cid);
                }
            }
            return Ok(parsed.into());
        }
        let mut url = format!("{API_BASE}{path_or_url}");
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str("client_id=");
        url.push_str(&cid);
        Ok(url)
    }

    /// Быстрый прямой резолв прогрессивного аудиопотока через api-v2 без yt-dlp.
    pub async fn resolve_progressive_stream(
        &self,
        id: &str,
    ) -> Result<Option<(String, Option<std::time::SystemTime>)>, ProviderError> {
        validate_sc_id(id)?;
        let path = format!("tracks/{id}");
        let track = self
            .request(reqwest::Method::GET, &path, &[], None, false)
            .await?;
        let track_auth = track
            .get("track_authorization")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let transcodings = track
            .pointer("/media/transcodings")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let chosen = transcodings.iter().find(|t| {
            t.pointer("/format/protocol").and_then(Value::as_str) == Some("progressive")
                && t.get("snipped").and_then(Value::as_bool) != Some(true)
        });
        let Some(transcoding) = chosen else {
            return Ok(None);
        };
        let Some(media_url) = transcoding.get("url").and_then(Value::as_str) else {
            return Ok(None);
        };
        let query: Vec<(&str, &str)> = if track_auth.is_empty() {
            Vec::new()
        } else {
            vec![("track_authorization", track_auth)]
        };
        let resolved = self
            .request(reqwest::Method::GET, media_url, &query, None, false)
            .await?;
        let Some(stream_url) = resolved.get("url").and_then(Value::as_str) else {
            return Ok(None);
        };
        let expires_at = tmus_provider::ytdlp::parse_expire(stream_url);
        Ok(Some((stream_url.to_owned(), expires_at)))
    }

    /// Извлечь живой client_id со страницы soundcloud.com: он зашит в
    /// JS-ассетах. По требованию — только после 401/403, не на старте.
    async fn extract_client_id(&self) -> Result<String, ProviderError> {
        let page = self
            .http
            .get("https://soundcloud.com/")
            .send()
            .await
            .map_err(|error| ProviderError::Network(error.to_string()))?
            .text()
            .await
            .map_err(|error| ProviderError::Network(error.to_string()))?;

        // Порядок ассетов в HTML не гарантирован — берём первый, в чьём
        // коде нашёлся client_id.
        for asset in asset_urls(&page) {
            let Ok(code) = self.http.get(&asset).send().await else {
                continue;
            };
            let Ok(text) = code.text().await else {
                continue;
            };
            if let Some(id) = client_id_in(&text) {
                return Ok(id.to_owned());
            }
        }
        // Ни один ассет не дал id — вернёмся к известному рабочему.
        Ok(FALLBACK_CLIENT_ID.to_owned())
    }

    /// Проверка сессии: сервис сам говорит, жив ли токен.
    pub async fn verify_session(&self) -> Result<tmus_core::model::AuthStatus, ProviderError> {
        use tmus_core::model::AuthStatus;

        let Some(token) = self.auth.token() else {
            return Ok(AuthStatus::Missing {
                hint: MISSING_HINT.to_owned(),
            });
        };
        let url = format!("{SESSION_URL}?client_id={}", self.client_id());
        let response = self
            .http
            .post(&url)
            .json(&json!({ "session": { "access_token": token } }))
            .send()
            .await
            .map_err(|error| ProviderError::Network(error.to_string()))?;
        match response.status().as_u16() {
            200 => {
                self.auth.mark_ready();
                Ok(AuthStatus::Ready)
            }
            401 => {
                self.auth.mark_expired();
                Ok(self.auth.cached())
            }
            status => Err(ProviderError::Auth {
                provider: ProviderId::SOUNDCLOUD,
                reason: format!("проверка сессии вернула HTTP {status}"),
            }),
        }
    }

    /// Поиск по виду. Вид уже отфильтрован сервисом эндпоинтом, но
    /// отбор дублируется в [`crate::SoundCloud::search`] — ответ без
    /// учёта вида не должен подсунуть TUI артистов в список треков.
    pub async fn search(&self, query: &str, kind: SearchKind) -> Result<Value, ProviderError> {
        let path = match kind {
            SearchKind::Tracks => "search/tracks",
            SearchKind::Albums => "search/albums",
            SearchKind::Playlists => "search/playlists",
            SearchKind::Artists => "search/users",
        };
        self.request(
            reqwest::Method::GET,
            path,
            &[("q", query), ("limit", "20"), ("linked_partitioning", "1")],
            None,
            false,
        )
        .await
    }

    /// Подсказки поисковой строки.
    pub async fn suggest(&self, query: &str) -> Result<Value, ProviderError> {
        self.request(
            reqwest::Method::GET,
            "search/queries",
            &[("q", query)],
            None,
            false,
        )
        .await
    }

    /// Плейлисты аккаунта. `/me/playlists` умер (404) — жив
    /// `users/:userId/playlists` (замерено 21.09.2026).
    pub async fn me_playlists(&self) -> Result<Value, ProviderError> {
        let uid = self.uid().await?;
        let path = format!("users/{uid}/playlists");
        self.request(
            reqwest::Method::GET,
            &path,
            &[("limit", "50"), ("linked_partitioning", "1")],
            None,
            true,
        )
        .await
    }

    /// Плейлист по id с пагинацией (`linked_partitioning`). Треки
    /// приходят целиком полем `tracks` — массивом, без пагинации.
    pub async fn playlist(&self, id: &str) -> Result<Value, ProviderError> {
        validate_sc_id(id)?;
        let path = format!("playlists/{id}?linked_partitioning=1");
        self.request(reqwest::Method::GET, &path, &[], None, false)
            .await
    }

    /// GET абсолютного продолжения (`next_href`) как есть.
    pub async fn get_url(&self, url: &str) -> Result<Value, ProviderError> {
        self.request(reqwest::Method::GET, url, &[], None, false)
            .await
    }

    /// Страница лайков. Живой путь — `users/:userId/likes`: элементы
    /// `{kind:"like", track:{…}}`, `next_href`, до 200 на страницу
    /// (проверено live 21.09.2026; `/e1/me/track_likes` — 404).
    pub async fn likes(&self, limit: u32) -> Result<Value, ProviderError> {
        let uid = self.uid().await?;
        let path = format!("users/{uid}/likes");
        self.request(
            reqwest::Method::GET,
            &path,
            &[("limit", &limit.to_string()), ("linked_partitioning", "1")],
            None,
            true,
        )
        .await
    }

    /// Лайк: `PUT users/:userId/track_likes/:id` (шаблон из JS-бандла
    /// веб-клиента; проверен live net-zero 21.09.2026).
    pub async fn like(&self, id: &str) -> Result<(), ProviderError> {
        validate_sc_id(id)?;
        let uid = self.uid().await?;
        let path = format!("users/{uid}/track_likes/{id}");
        self.request(reqwest::Method::PUT, &path, &[], None, true)
            .await?;
        Ok(())
    }

    /// Снять лайк: `DELETE users/:userId/track_likes/:id`.
    pub async fn unlike(&self, id: &str) -> Result<(), ProviderError> {
        validate_sc_id(id)?;
        let uid = self.uid().await?;
        let path = format!("users/{uid}/track_likes/{id}");
        self.request(reqwest::Method::DELETE, &path, &[], None, true)
            .await?;
        Ok(())
    }

    /// Лента рекомендаций.
    pub async fn stream(&self) -> Result<Value, ProviderError> {
        self.request(
            reqwest::Method::GET,
            "stream",
            &[("limit", "30"), ("linked_partitioning", "1")],
            None,
            true,
        )
        .await
    }

    /// Создать приватный плейлист. POST принимает JSON
    /// `{"playlist":{"title","sharing","tracks":[]}}` — без `tracks`
    /// сервис отвечает 404 (замерено 21.09.2026).
    pub async fn create_playlist(&self, title: &str) -> Result<Value, ProviderError> {
        let body = json!({
            "playlist": {
                "title": title,
                "sharing": "private",
                "tracks": [],
            }
        });
        self.request(reqwest::Method::POST, "playlists", &[], Some(&body), true)
            .await
    }

    /// Удалить плейлист. Отвечает 204 без тела.
    pub async fn delete_playlist(&self, id: &str) -> Result<(), ProviderError> {
        validate_sc_id(id)?;
        let path = format!("playlists/{id}");
        self.request(reqwest::Method::DELETE, &path, &[], None, true)
            .await?;
        Ok(())
    }

    /// Метаданные одного трека (включая `user` — автора трека).
    pub async fn track_meta(&self, id: &str) -> Result<Value, ProviderError> {
        validate_sc_id(id)?;
        let path = format!("tracks/{id}");
        self.request(reqwest::Method::GET, &path, &[], None, false)
            .await
    }

    /// Пакетная гидрация треков по списку числовых id (`GET tracks?ids=1,2,…`).
    /// Используется для дозагрузки stub-записей в больших плейлистах SoundCloud.
    pub async fn tracks_by_ids(&self, ids: &[String]) -> Result<Value, ProviderError> {
        for id in ids {
            validate_sc_id(id)?;
        }
        let joined = ids.join(",");
        self.request(
            reqwest::Method::GET,
            "tracks",
            &[("ids", joined.as_str())],
            None,
            false,
        )
        .await
    }

    /// Профиль пользователя/артиста (`GET users/{id}`).
    pub async fn user(&self, id: &str) -> Result<Value, ProviderError> {
        validate_sc_id(id)?;
        let path = format!("users/{id}");
        self.request(reqwest::Method::GET, &path, &[], None, false)
            .await
    }

    /// Популярные треки артиста (`GET users/{id}/toptracks`).
    pub async fn user_toptracks(&self, id: &str, limit: u32) -> Result<Value, ProviderError> {
        validate_sc_id(id)?;
        let path = format!("users/{id}/toptracks");
        let limit_s = limit.to_string();
        self.request(
            reqwest::Method::GET,
            &path,
            &[("limit", &limit_s), ("linked_partitioning", "1")],
            None,
            false,
        )
        .await
    }

    /// Хронологические треки артиста с пагинацией (`GET users/{id}/tracks`).
    pub async fn user_tracks(&self, id: &str, limit: u32) -> Result<Value, ProviderError> {
        validate_sc_id(id)?;
        let path = format!("users/{id}/tracks");
        let limit_s = limit.to_string();
        self.request(
            reqwest::Method::GET,
            &path,
            &[("limit", &limit_s), ("linked_partitioning", "1")],
            None,
            false,
        )
        .await
    }

    /// Альбомы артиста (`GET users/{id}/albums`).
    pub async fn user_albums(&self, id: &str, limit: u32) -> Result<Value, ProviderError> {
        validate_sc_id(id)?;
        let path = format!("users/{id}/albums");
        let limit_s = limit.to_string();
        self.request(
            reqwest::Method::GET,
            &path,
            &[("limit", &limit_s), ("linked_partitioning", "1")],
            None,
            false,
        )
        .await
    }

    /// Плейлисты артиста без альбомов (`GET users/{id}/playlists_without_albums`).
    pub async fn user_playlists(&self, id: &str, limit: u32) -> Result<Value, ProviderError> {
        validate_sc_id(id)?;
        let path = format!("users/{id}/playlists_without_albums");
        let limit_s = limit.to_string();
        self.request(
            reqwest::Method::GET,
            &path,
            &[("limit", &limit_s), ("linked_partitioning", "1")],
            None,
            false,
        )
        .await
    }

    /// Похожие артисты (`GET users/{id}/relatedartists`).
    pub async fn user_related_artists(&self, id: &str, limit: u32) -> Result<Value, ProviderError> {
        validate_sc_id(id)?;
        let path = format!("users/{id}/relatedartists");
        let limit_s = limit.to_string();
        self.request(
            reqwest::Method::GET,
            &path,
            &[("limit", &limit_s), ("linked_partitioning", "1")],
            None,
            false,
        )
        .await
    }

    /// Похожие треки для бесконечного радио SoundCloud (`GET tracks/{id}/related`).
    pub async fn track_related(&self, id: &str, limit: u32) -> Result<Value, ProviderError> {
        validate_sc_id(id)?;
        let path = format!("tracks/{id}/related");
        let limit_s = limit.to_string();
        self.request(
            reqwest::Method::GET,
            &path,
            &[("limit", &limit_s), ("linked_partitioning", "1")],
            None,
            false,
        )
        .await
    }

    /// Лента активности пользователя (репосты + загрузки: `GET stream/users/{id}`).
    pub async fn user_stream(&self, id: &str, limit: u32) -> Result<Value, ProviderError> {
        validate_sc_id(id)?;
        let path = format!("stream/users/{id}");
        let limit_s = limit.to_string();
        self.request(
            reqwest::Method::GET,
            &path,
            &[("limit", &limit_s), ("linked_partitioning", "1")],
            None,
            false,
        )
        .await
    }

    /// Лайки конкретного артиста/пользователя (`GET users/{id}/track_likes`).
    pub async fn user_track_likes(&self, id: &str, limit: u32) -> Result<Value, ProviderError> {
        validate_sc_id(id)?;
        let path = format!("users/{id}/track_likes");
        let limit_s = limit.to_string();
        self.request(
            reqwest::Method::GET,
            &path,
            &[("limit", &limit_s), ("linked_partitioning", "1")],
            None,
            false,
        )
        .await
    }
}

pub(crate) fn validate_sc_id(id: &str) -> Result<(), ProviderError> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ProviderError::Format {
            provider: ProviderId::SOUNDCLOUD,
            reason: format!("недопустимый идентификатор SoundCloud: {id:?}"),
        });
    }
    Ok(())
}

/// URL JS-ассетов страницы. Regex ассетов ограничен доменом
/// `a-v2.sndcdn.com`: чужие скрипты аналитики client_id не содержат.
fn asset_urls(page: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = page;
    // Без crate regex: одна зависимость ради двух поисков по HTML
    // излишня — обе сигнатуры литеральны, и ручной скан дешевле.
    const NEEDLE: &str = "https://a-v2.sndcdn.com/assets/";
    while let Some(start) = rest.find(NEEDLE) {
        let tail = &rest[start..];
        // URL заканчивается кавычкой (src="…") — до неё и режем.
        let url = match tail.find('"') {
            Some(end) if end > NEEDLE.len() => &tail[..end],
            _ => {
                rest = &rest[start + NEEDLE.len()..];
                continue;
            }
        };
        if url.ends_with(".js") {
            found.push(url.to_owned());
        }
        rest = &rest[start + NEEDLE.len()..];
    }
    found
}

/// client_id в коде ассета. Значение — 32 символа `[0-9a-zA-Z]`, ровно
/// как в живых ассетах; короче/длиннее — другое поле, не трогаем.
fn client_id_in(code: &str) -> Option<&str> {
    const NEEDLE: &str = "client_id";
    let mut rest = code;
    while let Some(pos) = rest.find(NEEDLE) {
        let tail = &rest[pos + NEEDLE.len()..];
        // После `client_id` ждём `:` (возможно с пробелами), кавычку и
        // ровно 32 символа алфавита. Несовпадение — повод искать
        // следующее вхождение, а не сдаваться: в ассетах есть и другие
        // `client_id`-строки (обращения к полям), и они не последние.
        let Some(tail) = tail.trim_start().strip_prefix(':') else {
            rest = &rest[pos + NEEDLE.len()..];
            continue;
        };
        let trimmed = tail.trim_start();
        let (quote, quoted) = if let Some(q) = trimmed.strip_prefix('"') {
            ('"', q)
        } else if let Some(q) = trimmed.strip_prefix('\'') {
            ('\'', q)
        } else {
            rest = &rest[pos + NEEDLE.len()..];
            continue;
        };
        let value: String = quoted.chars().take(32).collect();
        if value.len() == 32
            && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
            && quoted.get(32..).is_some_and(|s| s.starts_with(quote))
        {
            return Some(&quoted[..32]);
        }
        rest = &rest[pos + NEEDLE.len()..];
    }
    None
}

/// Сниппет тела в ошибку разбора: по символам, не по байтам (в теле
/// бывает UTF-8).
fn snippet(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.chars().count() <= SNIPPET_CHARS {
        return trimmed.to_owned();
    }
    let head: String = trimmed.chars().take(SNIPPET_CHARS).collect();
    format!("{head}…")
}

/// Отравленный лок не повод падать: под ним строка client_id.
fn read<T: Clone>(lock: &RwLock<T>) -> T {
    lock.read().unwrap_or_else(PoisonError::into_inner).clone()
}

fn write<'a, T>(lock: &'a RwLock<T>) -> std::sync::RwLockWriteGuard<'a, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assets_are_collected_from_html() {
        let page = r#"<html><script src="https://a-v2.sndcdn.com/assets/0-abc123.js">
        <script src="https://a-v2.sndcdn.com/assets/1-def456.js">
        <script src="https://google.com/analytics.js">"#;
        let urls = asset_urls(page);
        assert_eq!(urls.len(), 2);
        assert!(urls[0].starts_with("https://a-v2.sndcdn.com/assets/"));
        assert!(urls[0].ends_with(".js"));
    }

    #[test]
    fn client_id_is_read_from_asset_code() {
        let id = "Pb72ranhoyt6gw7hM7TkzUItXlMWSNSo";
        let code = format!(r#"var t = {{client_id: "{id}", other: 1}}"#);
        assert_eq!(client_id_in(&code), Some(id));
    }

    #[test]
    fn wrong_length_or_not_quoted_is_rejected() {
        assert_eq!(client_id_in("client_id: \"short\""), None);
        assert_eq!(client_id_in("client_id_x: \"Pb72ranhoyt6gw7hM7TkzUItXlMWSNSo\""), None);
    }

    #[test]
    fn snippet_cuts_by_chars_not_bytes() {
        let long = "ё".repeat(400);
        let cut = snippet(&long);
        assert_eq!(cut.chars().count(), SNIPPET_CHARS + 1); // + многоточие
    }

    #[test]
    fn build_url_blocks_ssrf_and_rewrites_client_id() {
        let auth = std::sync::Arc::new(
            ScAuth::load(&tmus_core::cookies::CookieSource::File {
                path: std::path::PathBuf::from("/dev/null"),
            })
            .expect("empty auth"),
        );
        let api = Api::new(auth, &Config::default()).expect("api");
        *write(&api.client_id) = "NEW_CLIENT_ID_123456789012345678".to_owned();

        assert!(api.build_url("https://evil.example.com/steal").is_err());
        assert!(api.build_url("http://api-v2.soundcloud.com/tracks/1").is_err());

        let rewritten = api
            .build_url("https://api-v2.soundcloud.com/search?q=test&client_id=OLD_ID")
            .expect("allowed api-v2 host");
        assert!(rewritten.contains("client_id=NEW_CLIENT_ID_123456789012345678"));
        assert!(!rewritten.contains("OLD_ID"));
    }
}
