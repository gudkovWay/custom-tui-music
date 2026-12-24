//! Разбор ответов SoundCloud. Весь и только здесь.
//!
//! Ответы — JSON без схемы: сервис может убрать или переименовать поле
//! в любой момент, поэтому обход через `Value::get`, а не через
//! serde-модели — ошибка формата должна стоить одной пропущенной
//! записи, а не падения всего плеера. Наружу уходят только типы
//! `tmus-core`.

use std::time::Duration;

use serde_json::Value;
use tmus_core::model::{
    ArtistId, ArtistProfile, ArtistRef, ArtistRelease, ArtistSummary, CatalogShelf, Playlist,
    PlaylistId, ProviderId, ReleaseKind, SearchResult, Track, TrackId,
};

const PROVIDER: ProviderId = ProviderId::SOUNDCLOUD;

/// Поднять разрешение обложки/аватара SoundCloud (`-large.` → `-t500x500.`).
/// `default_avatar_large.png` не трогаем — его `-t500x500` версия отдаёт 404.
#[must_use]
pub(crate) fn hi_res_art(url: &str) -> String {
    if url.contains("default_avatar") {
        url.to_owned()
    } else {
        url.replace("-large.", "-t500x500.")
    }
}

fn format_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn artist_subtitle(v: &Value) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(followers) = v.get("followers_count").and_then(Value::as_u64) {
        parts.push(format!("{} followers", format_count(followers)));
    }
    if let Some(tracks) = v.get("track_count").and_then(Value::as_u64) {
        let label = if tracks == 1 { "track" } else { "tracks" };
        parts.push(format!("{tracks} {label}"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn extract_year_from_iso(v: &Value) -> Option<String> {
    let raw = v
        .get("release_date")
        .and_then(Value::as_str)
        .filter(|s| s.len() >= 4)
        .or_else(|| {
            v.get("display_date")
                .and_then(Value::as_str)
                .filter(|s| s.len() >= 4)
        })
        .or_else(|| {
            v.get("created_at")
                .and_then(Value::as_str)
                .filter(|s| s.len() >= 4)
        })?;
    let year = &raw[..4];
    (year.bytes().all(|b| b.is_ascii_digit())).then(|| year.to_owned())
}

/// Трек из объекта api-v2. Числовые id приходят числами — приводятся к
/// строке, потому что [`TrackId`] хранит строку.
///
/// `artwork_url` трека может отсутствовать — тогда берётся
/// `avatar_url` автора (замер живого ответа: одно из двух есть всегда,
/// но полагаться на «всегда» не стоит — вернём `None`).
#[must_use]
pub(crate) fn track(v: &Value) -> Option<Track> {
    // Негодные для воспроизведения треки отсеиваем здесь, у входа:
    // `policy == "SNIPPET"` — превью-отрезок вместо полного стрима,
    // `streamable == false` — стрим отрезан вовсе (замер живого ответа:
    // DRM-треки приходят именно так). Оба поля опциональны — без меты
    // трек принимаем, решать «нельзя» по отсутствию поля нельзя.
    if v.get("policy").and_then(Value::as_str) == Some("SNIPPET")
        || v.get("streamable").and_then(Value::as_bool) == Some(false)
    {
        return None;
    }
    let id = v.get("id")?.as_u64()?.to_string();
    let title = v.get("title")?.as_str()?.to_owned();
    let user = v.get("user")?;
    let artist = user.get("username")?.as_str()?.to_owned();
    let artist_id = user.get("id").and_then(Value::as_u64).map(|n| n.to_string());
    let duration_ms = v.get("duration").and_then(Value::as_u64);
    let art_url = v
        .get("artwork_url")
        .and_then(Value::as_str)
        .or_else(|| user.get("avatar_url").and_then(Value::as_str))
        .map(hi_res_art);
    let page_url = v
        .get("permalink_url")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let plays = v.get("playback_count").and_then(Value::as_u64);
    let year = extract_year_from_iso(v);
    let artist_refs = vec![ArtistRef {
        name: artist.clone(),
        id: artist_id.clone(),
    }];
    Some(Track {
        id: TrackId::new(PROVIDER, id),
        title,
        artists: vec![artist],
        album: None,
        duration: duration_ms.map(Duration::from_millis),
        art_url,
        page_url,
        artist_id,
        artist_refs,
        album_id: None,
        plays,
        year,
    })
}

/// Плейлист из объекта api-v2.
#[must_use]
pub(crate) fn playlist(v: &Value) -> Option<Playlist> {
    let id = v.get("id")?.as_u64()?.to_string();
    let title = v.get("title")?.as_str()?.to_owned();
    let user = v.get("user")?;
    let art_url = v
        .get("artwork_url")
        .and_then(Value::as_str)
        .or_else(|| user.get("avatar_url").and_then(Value::as_str))
        .map(hi_res_art);
    let page_url = v
        .get("permalink_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some(Playlist {
        id: PlaylistId::new(PROVIDER, id),
        title,
        subtitle: user.get("username").and_then(Value::as_str).map(str::to_owned),
        art_url,
        track_count: v.get("track_count").and_then(Value::as_u64).map(|n| n as u32),
        page_url,
    })
}

/// Артист из объекта пользователя api-v2.
#[must_use]
pub(crate) fn artist(v: &Value) -> Option<SearchResult> {
    let id = v.get("id")?.as_u64()?.to_string();
    let name = v.get("username")?.as_str()?.to_owned();
    let art_url = v
        .get("avatar_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(hi_res_art);
    let subtitle = artist_subtitle(v);
    let page_url = v
        .get("permalink_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some(SearchResult::Artist {
        provider: PROVIDER,
        id,
        name,
        art_url,
        subtitle,
        page_url,
    })
}

/// Краткая карточка артиста (`ArtistSummary`) из объекта пользователя api-v2.
#[must_use]
pub(crate) fn artist_summary(v: &Value) -> Option<ArtistSummary> {
    let id = v.get("id")?.as_u64()?.to_string();
    let name = v.get("username")?.as_str()?.to_owned();
    let art_url = v
        .get("avatar_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(hi_res_art);
    let subtitle = artist_subtitle(v);
    let page_url = v
        .get("permalink_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some(ArtistSummary {
        id: ArtistId::new(PROVIDER, id),
        name,
        art_url,
        subtitle,
        page_url,
    })
}

/// Поиск артистов с приоритетом реальных музыкантов (`track_count > 0`)
/// над пустыми профилями слушателей (`track_count == 0`).
#[must_use]
pub(crate) fn search_artists_ranked(value: &Value) -> Vec<SearchResult> {
    let Some(collection) = value.get("collection").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut with_tracks = Vec::new();
    let mut without_tracks = Vec::new();
    for item in collection {
        let user = item.get("user").unwrap_or(item);
        let Some(res) = artist(user) else {
            continue;
        };
        let tracks = user.get("track_count").and_then(Value::as_u64).unwrap_or(0);
        if tracks > 0 {
            with_tracks.push(res);
        } else {
            without_tracks.push(res);
        }
    }
    with_tracks.extend(without_tracks);
    with_tracks
}

/// Результаты поиска. Форматы разных эндпоинтов различаются:
/// `/search/tracks` отдаёт `{"collection":[{"kind":"track","track":{…}}…]}`,
/// `/search/users` — объекты-пользователи без обёртки. Различие
/// обрабатывается здесь, а не на вызывающем.
#[must_use]
pub(crate) fn search_results(value: &Value) -> Vec<SearchResult> {
    let Some(collection) = value.get("collection").and_then(Value::as_array) else {
        return Vec::new();
    };
    collection
        .iter()
        .filter_map(|item| match item.get("kind").and_then(Value::as_str) {
            // /search/* отдаёт объекты голыми (`kind` стоит на самом
            // объекте), поэтому обёртку `.track`/`.playlist` берём
            // только когда она есть: `unwrap_or(item)` покрывает обе
            // формы. Замерено 21.09.2026 на /search/tracks.
            Some("track") => track(item.get("track").unwrap_or(item)).map(SearchResult::Track),
            Some("album") => {
                playlist(item.get("playlist").unwrap_or(item)).map(SearchResult::Album)
            }
            Some("playlist") => {
                let raw = item.get("playlist").unwrap_or(item);
                let is_album = raw.get("is_album").and_then(Value::as_bool) == Some(true);
                playlist(raw).map(|p| {
                    if is_album {
                        SearchResult::Album(p)
                    } else {
                        SearchResult::Playlist(p)
                    }
                })
            }
            // user-объекты приходят и с `kind: "user"`, и без обёртки.
            _ => artist(item.get("user").unwrap_or(item)),
        })
        .collect()
}

/// Плейлисты аккаунта из `me/playlists`.
#[must_use]
pub(crate) fn playlists(value: &Value) -> Vec<Playlist> {
    value
        .get("collection")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(playlist).collect())
        .unwrap_or_default()
}

/// Треки плейлиста. С `linked_partitioning=1` сервис отдаёт их целиком
/// массивом `tracks: [ {track…}, … ]` — без пагинации и `next_href`
/// (замерено 21.09.2026: плейлист на 33 трека приехал одним ответом).
#[cfg(test)]
#[must_use]
pub(crate) fn playlist_tracks(value: &Value) -> (Vec<Track>, Option<String>) {
    let (tracks, _) = playlist_tracks_with_stubs(value);
    (tracks, None)
}

/// Разбор `playlists/{id}` с выделением stub-записей (`{"id": 123}` без `title`/`user`),
/// которые можно догрузить через `GET tracks?ids=…`.
#[must_use]
pub(crate) fn playlist_tracks_with_stubs(value: &Value) -> (Vec<Track>, Vec<String>) {
    let mut tracks = Vec::new();
    let mut stub_ids = Vec::new();
    let Some(items) = value.get("tracks").and_then(Value::as_array) else {
        return (tracks, stub_ids);
    };
    for item in items {
        if let Some(parsed) = track(item) {
            tracks.push(parsed);
        } else if item.get("title").is_none() {
            if let Some(id) = item.get("id").and_then(Value::as_u64) {
                stub_ids.push(id.to_string());
            }
        }
    }
    (tracks, stub_ids)
}

/// Разбор ответа `GET tracks?ids=…` (массив объектов треков).
#[must_use]
pub(crate) fn tracks_array(value: &Value) -> Vec<Track> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(track).collect())
        .unwrap_or_default()
}

/// Профиль артиста SoundCloud, собранный из `users/{id}` и параллельных
/// коллекций `toptracks`, `tracks`, `albums`, `playlists_without_albums`,
/// `relatedartists`.
#[must_use]
pub(crate) fn artist_profile(
    user: &Value,
    top_tracks_val: Option<&Value>,
    tracks_val: Option<&Value>,
    albums_val: Option<&Value>,
    playlists_val: Option<&Value>,
    related_val: Option<&Value>,
) -> Option<ArtistProfile> {
    let id = user.get("id")?.as_u64()?.to_string();
    let name = user.get("username")?.as_str()?.to_owned();
    let avatar_url = user
        .get("avatar_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(hi_res_art);
    let banner_url = user
        .pointer("/visuals/visuals/0/visual_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let subtitle = artist_subtitle(user);
    let description = user
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let page_url = user
        .get("permalink_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut top_tracks = Vec::new();
    let mut seen_tracks = std::collections::HashSet::new();
    if let Some(val) = top_tracks_val {
        let (list, _) = collection_page(val);
        for t in list {
            if seen_tracks.insert(t.id.clone()) {
                top_tracks.push(t);
            }
        }
    }
    let mut tracks_next = None;
    if let Some(val) = tracks_val {
        let (list, next) = collection_page(val);
        tracks_next = next;
        for t in list {
            if seen_tracks.insert(t.id.clone()) {
                top_tracks.push(t);
            }
        }
    }

    let mut releases = Vec::new();
    let mut seen_releases = std::collections::HashSet::new();
    for (source, kind) in [
        (albums_val, ReleaseKind::Album),
        (playlists_val, ReleaseKind::Playlist),
    ] {
        let Some(items) = source.and_then(|v| v.get("collection")).and_then(Value::as_array) else {
            continue;
        };
        for item in items {
            let raw = item.get("playlist").unwrap_or(item);
            let Some(pl) = playlist(raw) else {
                continue;
            };
            if !seen_releases.insert(pl.id.clone()) {
                continue;
            }
            let effective_kind = if raw.get("is_album").and_then(Value::as_bool) == Some(true) {
                ReleaseKind::Album
            } else {
                kind
            };
            releases.push(ArtistRelease {
                id: pl.id,
                title: pl.title,
                kind: effective_kind,
                year: extract_year_from_iso(raw),
                subtitle: pl.subtitle,
                art_url: pl.art_url,
                track_count: pl.track_count,
                page_url: pl.page_url,
            });
        }
    }

    let related_artists = related_val
        .and_then(|v| v.get("collection"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| artist_summary(item.get("user").unwrap_or(item)))
                .collect()
        })
        .unwrap_or_default();

    let radio_seed = top_tracks.first().map(|t| t.id.clone());

    Some(ArtistProfile {
        id: ArtistId::new(PROVIDER, id),
        name,
        avatar_url,
        banner_url,
        subtitle,
        description,
        page_url,
        top_tracks,
        releases,
        related_artists,
        all_tracks_playlist: None,
        tracks_next,
        radio_seed,
    })
}

/// Страница общей коллекции треков: `{"collection":[…],"next_href":…}` —
/// продолжение пагинации и `liked_of`.
#[must_use]
pub(crate) fn collection_page(value: &Value) -> (Vec<Track>, Option<String>) {
    let collection = value
        .get("collection")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(track).collect())
        .unwrap_or_default();
    let next = value
        .get("next_href")
        .and_then(Value::as_str)
        .map(str::to_owned);
    (collection, next)
}

/// Лайки аккаунта. Каждый элемент либо сам трек, либо `{"track":{…}}` —
/// бери `item.get("track").unwrap_or(item)`.
#[must_use]
pub(crate) fn liked_of(value: &Value) -> (Vec<Track>, Option<String>) {
    let collection = value
        .get("collection")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| track(item.get("track").unwrap_or(item)))
                .collect()
        })
        .unwrap_or_default();
    let next = value
        .get("next_href")
        .and_then(Value::as_str)
        .map(str::to_owned);
    (collection, next)
}

/// Лента рекомендаций: элементы `collection` содержат `track` или
/// `playlist` (иногда прямо объект без обёртки). Две полки — «Tracks»
/// и «Playlists», пустые не выдаются: пустая полка в TUI — просто мусор
/// на экране.
#[must_use]
pub(crate) fn stream_shelves(value: &Value) -> Vec<CatalogShelf> {
    let Some(collection) = value.get("collection").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut tracks = Vec::new();
    let mut lists = Vec::new();
    for item in collection {
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
        if kind.contains("track") {
            if let Some(t) = track(item.get("track").unwrap_or(item)) {
                tracks.push(SearchResult::Track(t));
            }
        } else if kind.contains("playlist") {
            if let Some(p) = playlist(item.get("playlist").unwrap_or(item)) {
                lists.push(SearchResult::Playlist(p));
            }
        }
    }
    let mut shelves = Vec::new();
    if !tracks.is_empty() {
        shelves.push(CatalogShelf {
            title: "Tracks".to_owned(),
            subtitle: None,
            items: tracks,
        });
    }
    if !lists.is_empty() {
        shelves.push(CatalogShelf {
            title: "Playlists".to_owned(),
            subtitle: None,
            items: lists,
        });
    }
    shelves
}

/// Репосты треков из `GET stream/users/{id}`.
#[must_use]
pub(crate) fn stream_reposts(value: &Value) -> Vec<Track> {
    value
        .get("collection")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|item| {
                    item.get("type")
                        .and_then(Value::as_str)
                        .is_some_and(|t| t.contains("repost") && t.contains("track"))
                })
                .filter_map(|item| track(item.get("track").unwrap_or(item)))
                .collect()
        })
        .unwrap_or_default()
}

/// Подсказки поисковой строки: `collection[].query`.
#[must_use]
pub(crate) fn suggestions_of(value: &Value) -> Vec<String> {
    value
        .get("collection")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("query").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_track(id: u64) -> Value {
        json!({
            "id": id,
            "title": "Song",
            "duration": 215_000,
            "permalink_url": "https://soundcloud.com/artist/song",
            "artwork_url": "https://i1.sndcdn.com/artwork.jpg",
            "user": {
                "id": 7,
                "username": "Artist",
                "avatar_url": "https://i1.sndcdn.com/avatar.jpg"
            }
        })
    }

    #[test]
    fn track_is_parsed_with_ms_duration() {
        let t = track(&sample_track(42)).expect("трек разбирается");
        assert_eq!(t.id, TrackId::new(PROVIDER, "42"));
        assert_eq!(t.title, "Song");
        assert_eq!(t.artists, vec!["Artist"]);
        assert_eq!(t.artist_id.as_deref(), Some("7"));
        assert_eq!(t.artist_refs.len(), 1);
        assert_eq!(t.artist_refs[0].id.as_deref(), Some("7"));
        assert_eq!(t.duration, Some(Duration::from_millis(215_000)));
        assert_eq!(t.art_url.as_deref(), Some("https://i1.sndcdn.com/artwork.jpg"));
        assert_eq!(
            t.page_url.as_deref(),
            Some("https://soundcloud.com/artist/song")
        );
    }

    #[test]
    fn track_falls_back_to_avatar_art() {
        let mut v = sample_track(1);
        v.as_object_mut()
            .expect("объект")
            .remove("artwork_url");
        let t = track(&v).expect("трек разбирается");
        assert_eq!(t.art_url.as_deref(), Some("https://i1.sndcdn.com/avatar.jpg"));
    }

    #[test]
    fn playlist_is_parsed() {
        let v = json!({
            "id": 9,
            "title": "Mix",
            "track_count": 12,
            "user": {"username": "Artist"}
        });
        let p = playlist(&v).expect("плейлист разбирается");
        assert_eq!(p.id, PlaylistId::new(PROVIDER, "9"));
        assert_eq!(p.title, "Mix");
        assert_eq!(p.subtitle.as_deref(), Some("Artist"));
        assert_eq!(p.track_count, Some(12));
    }

    #[test]
    fn search_results_handle_wrapped_and_bare_users() {
        let value = json!({
            "collection": [
                {"kind": "track", "track": sample_track(1)},
                {"kind": "playlist", "playlist": {"id": 2, "title": "P", "user": {"username": "U"}}},
                {"kind": "user", "user": {"id": 3, "username": "Bare User"}}
            ]
        });
        let results = search_results(&value);
        assert_eq!(results.len(), 3);
        assert!(matches!(&results[0], SearchResult::Track(_)));
        assert!(matches!(&results[1], SearchResult::Playlist(_)));
        assert!(matches!(&results[2], SearchResult::Artist { name, .. } if name == "Bare User"));
    }

    #[test]
    fn liked_handles_both_item_shapes() {
        let value = json!({
            "collection": [
                {"track": sample_track(1)},
                sample_track(2)
            ],
            "next_href": "https://api-v2.soundcloud.com/e1/me/track_likes?cursor=abc"
        });
        let (tracks, next) = liked_of(&value);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[1].id.id, "2");
        assert!(next.is_some());
    }

    #[test]
    fn playlist_tracks_reads_full_array() {
        // Замерено 21.09.2026: `linked_partitioning=1` отдаёт треки
        // целиком массивом, без пагинации.
        let value = json!({
            "tracks": [sample_track(1), sample_track(2)]
        });
        let (tracks, next) = playlist_tracks(&value);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[1].id.id, "2");
        assert_eq!(next, None);
    }

    #[test]
    fn stream_shelves_split_tracks_and_playlists_and_skip_empty() {
        let value = json!({
            "collection": [
                {"type": "track", "track": sample_track(1)},
                {"type": "playlist-repost", "playlist": {"id": 5, "title": "P", "user": {"username": "U"}}}
            ]
        });
        let shelves = stream_shelves(&value);
        assert_eq!(shelves.len(), 2);
        assert_eq!(shelves[0].title, "Tracks");
        assert_eq!(shelves[0].items.len(), 1);
        assert_eq!(shelves[1].title, "Playlists");

        let empty = stream_shelves(&json!({"collection": []}));
        assert!(empty.is_empty());
    }

    #[test]
    fn suggestions_read_query_field() {
        let value = json!({"collection": [{"query": "lofi"}, {"query": "lofi beats"}]});
        assert_eq!(suggestions_of(&value), vec!["lofi", "lofi beats"]);
    }

    #[test]
    fn artist_search_ranks_active_artists_before_zero_track_users() {
        let value = json!({
            "collection": [
                {"id": 1, "username": "daryana", "track_count": 0, "followers_count": 2, "avatar_url": "https://a1.sndcdn.com/images/default_avatar_large.png"},
                {"id": 2, "username": "daryana", "track_count": 8, "followers_count": 1647, "avatar_url": "https://i1.sndcdn.com/avatars-abc-large.jpg"}
            ]
        });
        let ranked = search_artists_ranked(&value);
        assert_eq!(ranked.len(), 2);
        match &ranked[0] {
            SearchResult::Artist { id, art_url, subtitle, .. } => {
                assert_eq!(id, "2");
                assert_eq!(art_url.as_deref(), Some("https://i1.sndcdn.com/avatars-abc-t500x500.jpg"));
                assert_eq!(subtitle.as_deref(), Some("1.6K followers · 8 tracks"));
            }
            other => panic!("expected artist, got {other:?}"),
        }
        match &ranked[1] {
            SearchResult::Artist { id, art_url, .. } => {
                assert_eq!(id, "1");
                assert_eq!(art_url.as_deref(), Some("https://a1.sndcdn.com/images/default_avatar_large.png"));
            }
            other => panic!("expected artist, got {other:?}"),
        }
    }

    #[test]
    fn sc_artist_profile_merges_tracks_releases_and_related() {
        let user = json!({
            "id": 1464335983_u64,
            "username": "daryana",
            "followers_count": 1647,
            "track_count": 8,
            "description": "bio",
            "permalink_url": "https://soundcloud.com/daryana36710",
            "avatar_url": "https://i1.sndcdn.com/avatars-x-large.jpg",
            "visuals": { "visuals": [{ "visual_url": "https://i1.sndcdn.com/banner.jpg" }] }
        });
        let top = json!({ "collection": [sample_track(10)] });
        let tracks = json!({
            "collection": [sample_track(10), sample_track(11)],
            "next_href": "https://api-v2.soundcloud.com/users/1464335983/tracks?offset=2"
        });
        let albums = json!({ "collection": [{
            "id": 99, "title": "EP", "is_album": true, "track_count": 4,
            "release_date": "2025-01-01T00:00:00Z", "user": {"username": "daryana"}
        }] });
        let related = json!({ "collection": [{"id": 55, "username": "Weeka", "track_count": 9, "followers_count": 500}] });

        let profile = artist_profile(&user, Some(&top), Some(&tracks), Some(&albums), None, Some(&related))
            .expect("profile");
        assert_eq!(profile.id, ArtistId::new(PROVIDER, "1464335983"));
        assert_eq!(profile.banner_url.as_deref(), Some("https://i1.sndcdn.com/banner.jpg"));
        assert_eq!(profile.top_tracks.len(), 2);
        assert_eq!(profile.tracks_next.as_deref(), Some("https://api-v2.soundcloud.com/users/1464335983/tracks?offset=2"));
        assert_eq!(profile.releases.len(), 1);
        assert_eq!(profile.releases[0].kind, ReleaseKind::Album);
        assert_eq!(profile.releases[0].year.as_deref(), Some("2025"));
        assert_eq!(profile.related_artists.len(), 1);
        assert_eq!(profile.related_artists[0].name, "Weeka");
    }
}
