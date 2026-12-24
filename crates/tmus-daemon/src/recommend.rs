//! Гибридный локальный движок рекомендаций (`tmus recommend`).
//!
//! Строит профиль вкуса локально из SQLite (`ratings`, `track_stats`, `audio`),
//! параллельно собирает кандидатов из YTMusic (радио, похожие артисты) и
//! SoundCloud (related-радио, репосты, похожие артисты, кросс-провайдерный мост),
//! переранжирует по со-встречаемости + аффинити + MMR-разнообразию артистов и
//! кэширует результат в памяти на 15 минут.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tmus_core::cache::TasteRecord;
use tmus_core::model::{
    ArtistFeedKind, ArtistId, ArtistSummary, ProviderId, Rating, RecommendFeed, RecommendedArtist,
    RecommendedTrack, SearchKind, SearchResult, TasteSummary, Track, TrackId,
};

use crate::app::App;

const RECOMMEND_TTL_SECS: u64 = 900;
const SOURCE_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Default)]
pub(crate) struct RecommendCache {
    entries: HashMap<String, (Instant, RecommendFeed)>,
}

struct SeedTrack {
    track: Track,
    score: f64,
}

struct SeedArtist {
    id: ArtistId,
    name: String,
    score: f64,
}

struct TasteProfile {
    summary: TasteSummary,
    disliked_tracks: HashSet<TrackId>,
    artist_scores: HashMap<String, f64>,
    taste_tokens: HashSet<String>,
    ytm_track_seeds: Vec<SeedTrack>,
    sc_track_seeds: Vec<SeedTrack>,
    artist_seeds: Vec<SeedArtist>,
    top_artist_names: Vec<(String, ProviderId)>,
}

struct CandidateEntry {
    track: Track,
    base_score: f64,
    co_occurrence: usize,
    reason: String,
    sources: HashSet<String>,
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn norm(s: &str) -> String {
    s.trim().to_lowercase()
}

fn tokenize(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_lowercase())
        .filter(|w| w.chars().count() >= 3)
        .collect()
}

fn primary_artist_lower(track: &Track) -> String {
    track
        .artists
        .first()
        .map(|a| norm(a))
        .unwrap_or_default()
}

fn build_taste_profile(
    records: &[TasteRecord],
    provider_filter: Option<&str>,
    now: i64,
) -> TasteProfile {
    let mut disliked_tracks = HashSet::new();
    let mut artist_scores: HashMap<String, f64> = HashMap::new();
    let mut artist_display: HashMap<String, String> = HashMap::new();
    let mut artist_best_id: HashMap<(String, ProviderId), (String, f64)> = HashMap::new();
    let mut artist_provider_weight: HashMap<String, (f64, f64)> = HashMap::new();
    let mut taste_tokens: HashSet<String> = HashSet::new();

    let mut cached_count = 0usize;
    let mut liked_count = 0usize;
    let mut played_count = 0usize;
    let mut ytm_weight = 0.0_f64;
    let mut sc_weight = 0.0_f64;

    let mut scored_tracks: Vec<SeedTrack> = Vec::new();

    for rec in records {
        if rec.cached_at.is_some() {
            cached_count += 1;
        }
        if rec.rating == Some(Rating::Liked) {
            liked_count += 1;
        }
        if rec.stat.as_ref().is_some_and(|s| s.play_count > 0) {
            played_count += 1;
        }

        if let Some(filter) = provider_filter {
            if rec.track.id.provider.as_str() != filter {
                continue;
            }
        }

        if rec.rating == Some(Rating::Disliked) {
            disliked_tracks.insert(rec.track.id.clone());
            for a in &rec.track.artists {
                let k = norm(a);
                if !k.is_empty() {
                    *artist_scores.entry(k).or_insert(0.0) -= 1.5;
                }
            }
            continue;
        }

        let mut score = 0.0_f64;
        if rec.rating == Some(Rating::Liked) {
            score += 3.0;
        }
        if let Some(stat) = &rec.stat {
            let age_days = ((now - stat.last_played_at).max(0) as f64) / 86_400.0;
            let recency = 1.0 + 0.6 * (-age_days / 14.0).exp();
            let raw = stat.finish_count as f64 * 1.4
                + stat.play_count as f64 * 0.6
                - stat.skip_count as f64 * 1.2;
            score += raw * recency;
        }
        if let Some(cached_at) = rec.cached_at {
            let age_days = ((now - cached_at).max(0) as f64) / 86_400.0;
            score += 0.8 + 0.7 * (-age_days / 30.0).exp();
        }

        if score <= 0.0 {
            continue;
        }

        match rec.track.id.provider {
            ProviderId::YTMUSIC => ytm_weight += score,
            ProviderId::SOUNDCLOUD => sc_weight += score,
            _ => {}
        }

        for a in &rec.track.artists {
            let k = norm(a);
            if k.is_empty() {
                continue;
            }
            *artist_scores.entry(k.clone()).or_insert(0.0) += score;
            artist_display.entry(k.clone()).or_insert_with(|| a.clone());
            let pw = artist_provider_weight.entry(k.clone()).or_insert((0.0, 0.0));
            if rec.track.id.provider == ProviderId::YTMUSIC {
                pw.0 += score;
            } else if rec.track.id.provider == ProviderId::SOUNDCLOUD {
                pw.1 += score;
            }
            if let Some(aid) = rec.track.primary_artist_id() {
                let key = (k.clone(), rec.track.id.provider);
                let replace = artist_best_id
                    .get(&key)
                    .is_none_or(|(_, prev)| score > *prev);
                if replace {
                    artist_best_id.insert(key, (aid.to_owned(), score));
                }
            }
        }

        if score >= 1.5 {
            taste_tokens.extend(tokenize(&rec.track.title));
            for a in &rec.track.artists {
                taste_tokens.extend(tokenize(a));
            }
        }

        scored_tracks.push(SeedTrack {
            track: rec.track.clone(),
            score,
        });
    }

    scored_tracks.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.track.id.cmp(&b.track.id))
    });

    // Выбираем разнообразные сид-треки (разные артисты) по провайдерам.
    let pick_seeds = |provider: ProviderId, limit: usize| -> Vec<SeedTrack> {
        let mut out = Vec::new();
        let mut used_artists = HashSet::new();
        for st in &scored_tracks {
            if st.track.id.provider != provider {
                continue;
            }
            let artist_key = primary_artist_lower(&st.track);
            if !artist_key.is_empty() && !used_artists.insert(artist_key) {
                continue;
            }
            out.push(SeedTrack {
                track: st.track.clone(),
                score: st.score,
            });
            if out.len() >= limit {
                break;
            }
        }
        out
    };

    let ytm_track_seeds = pick_seeds(ProviderId::YTMUSIC, 2);
    let sc_track_seeds = pick_seeds(ProviderId::SOUNDCLOUD, 2);

    let mut ranked_artists: Vec<(String, f64)> = artist_scores
        .iter()
        .filter(|(_, s)| **s > 0.0)
        .map(|(k, s)| (k.clone(), *s))
        .collect();
    ranked_artists.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });

    let top_artists: Vec<String> = ranked_artists
        .iter()
        .take(5)
        .filter_map(|(k, _)| artist_display.get(k).cloned())
        .collect();

    let top_artist_names: Vec<(String, ProviderId)> = ranked_artists
        .iter()
        .take(3)
        .filter_map(|(k, _)| {
            let name = artist_display.get(k)?.clone();
            let (yt, sc) = artist_provider_weight.get(k).copied().unwrap_or((0.0, 0.0));
            let dom = if sc > yt {
                ProviderId::SOUNDCLOUD
            } else {
                ProviderId::YTMUSIC
            };
            Some((name, dom))
        })
        .collect();

    // Сид-артисты с известным ArtistId (до 1 YTM + 1 SC).
    let mut artist_seeds: Vec<SeedArtist> = Vec::new();
    for prov in [ProviderId::YTMUSIC, ProviderId::SOUNDCLOUD] {
        for (k, total_score) in &ranked_artists {
            if let Some((aid, _)) = artist_best_id.get(&(k.clone(), prov)) {
                artist_seeds.push(SeedArtist {
                    id: ArtistId::new(prov, aid.clone()),
                    name: artist_display.get(k).cloned().unwrap_or_else(|| k.clone()),
                    score: *total_score,
                });
                break;
            }
        }
    }

    let total_w = ytm_weight + sc_weight;
    let (ytm_share, sc_share) = if total_w > 0.0 {
        let y = ((ytm_weight / total_w) * 100.0).round().clamp(0.0, 100.0) as u8;
        (y, 100_u8.saturating_sub(y))
    } else {
        (0, 0)
    };

    TasteProfile {
        summary: TasteSummary {
            cached_count,
            liked_count,
            played_count,
            top_artists,
            ytm_share,
            sc_share,
        },
        disliked_tracks,
        artist_scores,
        taste_tokens,
        ytm_track_seeds,
        sc_track_seeds,
        artist_seeds,
        top_artist_names,
    }
}

fn mmr_diversify(
    mut scored: Vec<(Track, f64, String)>,
    limit: usize,
    max_per_artist: usize,
) -> Vec<RecommendedTrack> {
    if scored.is_empty() || limit == 0 {
        return Vec::new();
    }
    scored.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.id.cmp(&b.0.id))
    });
    let max_raw = scored.first().map_or(1.0, |x| x.1).max(0.001);
    let mut chosen: Vec<RecommendedTrack> = Vec::with_capacity(limit);
    let mut artist_counts: HashMap<String, usize> = HashMap::new();
    let mut remaining = scored;

    while chosen.len() < limit && !remaining.is_empty() {
        let best_idx = remaining
            .iter()
            .enumerate()
            .filter(|(_, (t, _, _))| {
                let ak = primary_artist_lower(t);
                ak.is_empty() || artist_counts.get(&ak).copied().unwrap_or(0) < max_per_artist
            })
            .max_by(|(_, (ta, sa, _)), (_, (tb, sb, _))| {
                let pa = artist_counts.get(&primary_artist_lower(ta)).copied().unwrap_or(0) as f64;
                let pb = artist_counts.get(&primary_artist_lower(tb)).copied().unwrap_or(0) as f64;
                let adj_a = *sa - pa * 2.5;
                let adj_b = *sb - pb * 2.5;
                adj_a
                    .partial_cmp(&adj_b)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(idx, _)| idx);

        let Some(idx) = best_idx else {
            break;
        };
        let (track, raw_score, reason) = remaining.remove(idx);
        let ak = primary_artist_lower(&track);
        if !ak.is_empty() {
            *artist_counts.entry(ak).or_insert(0) += 1;
        }
        let norm_score = ((raw_score / max_raw) * 100.0).round().clamp(1.0, 100.0) as u16;
        chosen.push(RecommendedTrack {
            track,
            reason,
            score: norm_score,
        });
    }
    chosen
}

impl App {
    /// Гибридная лента рекомендаций `For You`: локальный вкус + параллельный
    /// сбор кандидатов из YTM/SC + MMR-переранжирование + 15-минутный кэш.
    pub(crate) async fn recommend(
        &self,
        provider_filter: Option<&str>,
        refresh: bool,
    ) -> anyhow::Result<RecommendFeed> {
        let cache_key = provider_filter.unwrap_or("all").to_owned();
        if !refresh {
            let guard = self.recommend_cache.lock().await;
            if let Some((at, feed)) = guard.entries.get(&cache_key) {
                if at.elapsed().as_secs() < RECOMMEND_TTL_SECS {
                    return Ok(feed.clone());
                }
            }
        }

        let (records, known_keys, forgotten_raw) = self.with_cache(|c| -> anyhow::Result<_> {
            Ok((
                c.taste_pool()?,
                c.all_known_track_keys()?,
                c.forgotten_cached_tracks(provider_filter, 40)?,
            ))
        })?;

        let profile = build_taste_profile(&records, provider_filter, now_unix_secs());

        // Забытые офлайн-жемчужины (0мс локальное воспроизведение).
        let forgotten_scored: Vec<(Track, f64, String)> = forgotten_raw
            .into_iter()
            .enumerate()
            .map(|(i, t)| {
                let artist = t.artists.first().cloned().unwrap_or_default();
                let reason = if artist.is_empty() {
                    "Cached offline · rediscover".to_owned()
                } else {
                    format!("Cached offline · {artist}")
                };
                let score = 90.0 - (i as f64 * 0.8);
                (t, score, reason)
            })
            .collect();
        let forgotten_gems = mmr_diversify(forgotten_scored, 20, 2);

        // Параллельный fan-out кандидатов по сидам.
        enum SourceBatch {
            Tracks {
                source_tag: String,
                reason: String,
                weight: f64,
                tracks: Vec<Track>,
            },
            Artists {
                reason: String,
                artists: Vec<ArtistSummary>,
            },
        }

        let mut futs: Vec<std::pin::Pin<Box<dyn std::future::Future<Output = Vec<SourceBatch>> + Send + '_>>> =
            Vec::new();

        // 1) YTM radio seeds
        if let Some(ytm) = self.registry.get(ProviderId::YTMUSIC) {
            if provider_filter.is_none() || provider_filter == Some("ytmusic") {
                for seed in &profile.ytm_track_seeds {
                    let seed_id = seed.track.id.clone();
                    let artist_label = seed
                        .track
                        .artists
                        .first()
                        .cloned()
                        .unwrap_or_else(|| seed.track.title.clone());
                    let seed_weight = (seed.score.ln_1p() + 1.0).clamp(1.0, 4.0);
                    futs.push(Box::pin(async move {
                        let res = tokio::time::timeout(
                            SOURCE_TIMEOUT,
                            ytm.catalog().radio(&seed_id, None),
                        )
                        .await;
                        match res {
                            Ok(Ok(page)) => vec![SourceBatch::Tracks {
                                source_tag: format!("ytm_radio:{seed_id}"),
                                reason: format!("Because you replay {artist_label}"),
                                weight: 2.4 * seed_weight,
                                tracks: page.tracks,
                            }],
                            _ => Vec::new(),
                        }
                    }));
                }
            }
        }

        // 2) SoundCloud related radio seeds
        if let Some(sc) = self.registry.get(ProviderId::SOUNDCLOUD) {
            if provider_filter.is_none() || provider_filter == Some("soundcloud") {
                for seed in &profile.sc_track_seeds {
                    let seed_id = seed.track.id.clone();
                    let title = seed.track.title.clone();
                    let seed_weight = (seed.score.ln_1p() + 1.0).clamp(1.0, 4.0);
                    futs.push(Box::pin(async move {
                        let res = tokio::time::timeout(
                            SOURCE_TIMEOUT,
                            sc.catalog().radio(&seed_id, None),
                        )
                        .await;
                        match res {
                            Ok(Ok(page)) => vec![SourceBatch::Tracks {
                                source_tag: format!("sc_radio:{seed_id}"),
                                reason: format!("SC related to {title}"),
                                weight: 2.4 * seed_weight,
                                tracks: page.tracks,
                            }],
                            _ => Vec::new(),
                        }
                    }));
                }
            }
        }

        // 3) Artist profiles (related artists + top tracks) + SC reposts
        for seed in &profile.artist_seeds {
            if let Some(filter) = provider_filter {
                if seed.id.provider.as_str() != filter {
                    continue;
                }
            }
            if let Some(provider) = self.registry.get(seed.id.provider) {
                let aid = seed.id.clone();
                let name = seed.name.clone();
                let w = (seed.score.ln_1p() + 1.0).clamp(1.0, 4.0);
                futs.push(Box::pin(async move {
                    let mut out = Vec::new();
                    if let Ok(Ok(ap)) = tokio::time::timeout(
                        SOURCE_TIMEOUT,
                        provider.catalog().artist(&aid),
                    )
                    .await
                    {
                        if !ap.top_tracks.is_empty() {
                            out.push(SourceBatch::Tracks {
                                source_tag: format!("artist_top:{aid}"),
                                reason: format!("More from {name}"),
                                weight: 1.8 * w,
                                tracks: ap.top_tracks,
                            });
                        }
                        if !ap.related_artists.is_empty() {
                            out.push(SourceBatch::Artists {
                                reason: format!("Similar to {name}"),
                                artists: ap.related_artists,
                            });
                        }
                    }
                    if aid.provider == ProviderId::SOUNDCLOUD {
                        if let Ok(Ok(reposts)) = tokio::time::timeout(
                            SOURCE_TIMEOUT,
                            provider.catalog().artist_feed(&aid, ArtistFeedKind::Reposts),
                        )
                        .await
                        {
                            if !reposts.is_empty() {
                                out.push(SourceBatch::Tracks {
                                    source_tag: format!("sc_reposts:{aid}"),
                                    reason: format!("Reposted by {name}"),
                                    weight: 2.2 * w,
                                    tracks: reposts,
                                });
                            }
                        }
                    }
                    out
                }));
            }
        }

        // 4) Cross-provider bridge: search top artist on the complementary provider
        if provider_filter.is_none() {
            if let Some((top_name, dom_prov)) = profile.top_artist_names.first().cloned() {
                let other = if dom_prov == ProviderId::YTMUSIC {
                    ProviderId::SOUNDCLOUD
                } else {
                    ProviderId::YTMUSIC
                };
                if let Some(provider) = self.registry.get(other) {
                    let other_label = if other == ProviderId::SOUNDCLOUD {
                        "SoundCloud"
                    } else {
                        "YouTube Music"
                    };
                    futs.push(Box::pin(async move {
                        let mut out = Vec::new();
                        if let Ok(Ok(res)) = tokio::time::timeout(
                            SOURCE_TIMEOUT,
                            provider.catalog().search(&top_name, SearchKind::Tracks),
                        )
                        .await
                        {
                            let tracks: Vec<Track> = res
                                .into_iter()
                                .filter_map(|r| match r {
                                    SearchResult::Track(t) => Some(t),
                                    _ => None,
                                })
                                .take(10)
                                .collect();
                            if !tracks.is_empty() {
                                out.push(SourceBatch::Tracks {
                                    source_tag: format!("cross:{other}:{top_name}"),
                                    reason: format!("Cross-platform {other_label} pick for {top_name}"),
                                    weight: 2.0,
                                    tracks,
                                });
                            }
                        }
                        if let Ok(Ok(res)) = tokio::time::timeout(
                            SOURCE_TIMEOUT,
                            provider.catalog().search(&top_name, SearchKind::Artists),
                        )
                        .await
                        {
                            let artists: Vec<ArtistSummary> = res
                                .into_iter()
                                .filter_map(|r| match r {
                                    SearchResult::Artist {
                                        provider,
                                        id,
                                        name,
                                        art_url,
                                        subtitle,
                                        page_url,
                                    } => Some(ArtistSummary {
                                        id: ArtistId::new(provider, id),
                                        name,
                                        art_url,
                                        subtitle,
                                        page_url,
                                    }),
                                    _ => None,
                                })
                                .take(3)
                                .collect();
                            if !artists.is_empty() {
                                out.push(SourceBatch::Artists {
                                    reason: format!("Also on {other_label}"),
                                    artists,
                                });
                            }
                        }
                        out
                    }));
                }
            }
        }

        let batches: Vec<SourceBatch> = futures_util::future::join_all(futs)
            .await
            .into_iter()
            .flatten()
            .collect();

        // Агрегация кандидатов: со-встречаемость + аффинити + токен-сходство.
        let mut candidates: HashMap<TrackId, CandidateEntry> = HashMap::new();
        let mut artists_for_you: Vec<RecommendedArtist> = Vec::new();
        let mut seen_artists: HashSet<ArtistId> = HashSet::new();
        let seed_artist_ids: HashSet<ArtistId> =
            profile.artist_seeds.iter().map(|s| s.id.clone()).collect();

        for batch in batches {
            match batch {
                SourceBatch::Tracks {
                    source_tag,
                    reason,
                    weight,
                    tracks,
                } => {
                    for (pos, track) in tracks.into_iter().enumerate() {
                        if profile.disliked_tracks.contains(&track.id) {
                            continue;
                        }
                        let pos_decay = 1.0 / (1.0 + pos as f64 * 0.08);
                        let contrib = weight * pos_decay;
                        candidates
                            .entry(track.id.clone())
                            .and_modify(|e| {
                                if e.sources.insert(source_tag.clone()) {
                                    e.co_occurrence += 1;
                                    e.base_score += contrib + 2.5;
                                    e.reason = format!("Co-matched by {} favorites", e.co_occurrence);
                                }
                            })
                            .or_insert_with(|| {
                                let mut sources = HashSet::new();
                                sources.insert(source_tag.clone());
                                CandidateEntry {
                                    track,
                                    base_score: contrib,
                                    co_occurrence: 1,
                                    reason: reason.clone(),
                                    sources,
                                }
                            });
                    }
                }
                SourceBatch::Artists { reason, artists } => {
                    for artist in artists {
                        if seed_artist_ids.contains(&artist.id) {
                            continue;
                        }
                        if seen_artists.insert(artist.id.clone()) {
                            artists_for_you.push(RecommendedArtist {
                                artist,
                                reason: reason.clone(),
                            });
                        }
                    }
                }
            }
        }

        artists_for_you.truncate(12);

        let mut mix_scored: Vec<(Track, f64, String)> = Vec::new();
        let mut discover_scored: Vec<(Track, f64, String)> = Vec::new();

        for entry in candidates.into_values() {
            let artist_key = primary_artist_lower(&entry.track);
            let aff = profile.artist_scores.get(&artist_key).copied().unwrap_or(0.0);
            if aff < -4.0 {
                continue;
            }
            let aff_bonus = (aff.max(0.0).ln_1p()) * 1.2;
            let tokens = tokenize(&entry.track.title);
            let overlap = if tokens.is_empty() || profile.taste_tokens.is_empty() {
                0.0
            } else {
                let common = tokens.intersection(&profile.taste_tokens).count() as f64;
                common / (tokens.len() as f64)
            };
            let total_score = entry.base_score + aff_bonus + overlap * 0.8;
            let is_known = known_keys.contains(&entry.track.id);
            mix_scored.push((entry.track.clone(), total_score, entry.reason.clone()));
            if !is_known {
                discover_scored.push((entry.track, total_score + 0.4, entry.reason));
            }
        }

        let personal_mix = mmr_diversify(mix_scored, 30, 2);
        let discover_unheard = mmr_diversify(discover_scored, 25, 2);

        // Записываем все рекомендованные треки в SQLite, чтобы Play/Radio/Like
        // работали мгновенно без повторной гидрации.
        let mut to_cache: Vec<Track> = Vec::new();
        to_cache.extend(personal_mix.iter().map(|r| r.track.clone()));
        to_cache.extend(discover_unheard.iter().map(|r| r.track.clone()));
        if !to_cache.is_empty() {
            let _ = self.with_cache(|c| c.put_tracks(&to_cache));
        }

        let feed = RecommendFeed {
            summary: profile.summary,
            personal_mix,
            discover_unheard,
            forgotten_gems,
            artists_for_you,
        };

        let mut guard = self.recommend_cache.lock().await;
        guard.entries.insert(cache_key, (Instant::now(), feed.clone()));
        Ok(feed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tmus_core::cache::TrackStat;

    fn mk_track(prov: ProviderId, id: &str, artist: &str, title: &str) -> Track {
        Track {
            id: TrackId::new(prov, id),
            title: title.to_owned(),
            artists: vec![artist.to_owned()],
            album: None,
            duration: None,
            art_url: None,
            page_url: None,
            artist_id: Some(format!("id_{artist}")),
            artist_refs: Vec::new(),
            album_id: None,
            plays: None,
            year: None,
        }
    }

    #[test]
    fn taste_profile_suppresses_disliked_and_computes_provider_shares() {
        let now = 1_700_000_000;
        let records = vec![
            TasteRecord {
                track: mk_track(ProviderId::YTMUSIC, "y1", "daryana", "романсы"),
                rating: Some(Rating::Liked),
                stat: Some(TrackStat {
                    play_count: 5,
                    finish_count: 4,
                    skip_count: 0,
                    total_listen_ms: 400_000,
                    last_played_at: now - 3600,
                }),
                cached_at: Some(now - 3600),
            },
            TasteRecord {
                track: mk_track(ProviderId::SOUNDCLOUD, "s1", "Weeka", "night"),
                rating: Some(Rating::Liked),
                stat: None,
                cached_at: Some(now - 7200),
            },
            TasteRecord {
                track: mk_track(ProviderId::YTMUSIC, "bad", "Spammer", "noise"),
                rating: Some(Rating::Disliked),
                stat: None,
                cached_at: Some(now),
            },
        ];

        let profile = build_taste_profile(&records, None, now);
        assert!(profile
            .disliked_tracks
            .contains(&TrackId::new(ProviderId::YTMUSIC, "bad")));
        assert_eq!(profile.summary.cached_count, 3);
        assert_eq!(profile.summary.liked_count, 2);
        assert_eq!(profile.summary.played_count, 1);
        assert_eq!(profile.summary.top_artists.first().map(String::as_str), Some("daryana"));
        assert_eq!(profile.summary.ytm_share + profile.summary.sc_share, 100);
        assert!(profile.summary.ytm_share > profile.summary.sc_share);
        assert_eq!(profile.ytm_track_seeds.len(), 1);
        assert_eq!(profile.sc_track_seeds.len(), 1);
    }

    #[test]
    fn mmr_diversify_caps_tracks_per_artist() {
        let input = vec![
            (mk_track(ProviderId::YTMUSIC, "1", "daryana", "a"), 10.0, "r".into()),
            (mk_track(ProviderId::YTMUSIC, "2", "daryana", "b"), 9.5, "r".into()),
            (mk_track(ProviderId::YTMUSIC, "3", "daryana", "c"), 9.0, "r".into()),
            (mk_track(ProviderId::SOUNDCLOUD, "4", "Weeka", "d"), 8.0, "r".into()),
        ];
        let out = mmr_diversify(input, 10, 2);
        assert_eq!(out.len(), 3);
        let daryana_count = out.iter().filter(|r| r.track.artists[0] == "daryana").count();
        assert_eq!(daryana_count, 2);
        assert_eq!(out[0].score, 100);
    }
}
