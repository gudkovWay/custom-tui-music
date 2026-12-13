//! Прослойка офлайн-кэша над провайдером.
//!
//! Без неё кэш односторонний: файлы на диск ложатся, а воспроизведение
//! всё равно идёт в сеть — замерено на стенде (`offline=false` при
//! готовом файле в `audio/ytmusic/<id>.webm`). Хозяин заказал офлайн
//! явно, и «скачано, но не используется» этого не закрывает.
//!
//! Почему обёртка, а не правка плеера или провайдеров. Плеер знает
//! только `Registry` и не должен знать про кэш; провайдеры не должны
//! знать про него тем более — их задача добыть поток. Обёртка живёт в
//! демоне, подставляется в реестр при сборке и одинаково работает для
//! любого провайдера: это то самое требование «фичи делаем глобально,
//! а не вокруг библиотеки».

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use tmus_core::cache::Cache;
use tmus_core::model::{ProviderId, StreamSource, TrackId};
use tmus_provider::{Account, Catalog, Provider, ProviderError, Resolver, Result};

/// Консервативный TTL кэша резолвов в памяти, если провайдер не вернул
/// явный `expires_at`, и запас до истечения явного срока.
const DEFAULT_MEMORY_TTL: Duration = Duration::from_secs(15 * 60);
const EXPIRY_SAFETY_MARGIN: Duration = Duration::from_secs(60);
const MAX_MEM_ENTRIES: usize = 256;

struct MemEntry {
    source: StreamSource,
    cached_at: Instant,
}

impl MemEntry {
    fn is_fresh(&self) -> bool {
        if self.cached_at.elapsed() >= DEFAULT_MEMORY_TTL {
            return false;
        }
        let check_at = SystemTime::now()
            .checked_add(EXPIRY_SAFETY_MARGIN)
            .unwrap_or_else(SystemTime::now);
        !self.source.is_expired(check_at)
    }
}

type InFlightTx = tokio::sync::broadcast::Sender<std::result::Result<StreamSource, String>>;

/// Провайдер, у которого резолв сначала смотрит в офлайн-кэш, затем в
/// кратковременный in-memory кэш и дедуплицирует одновременные резолвы
/// одного и того же трека (Player + preload + filler + warm).
pub struct Cached {
    inner: Arc<dyn Provider>,
    resolver: CachedResolver,
}

impl Cached {
    pub fn wrap(inner: Arc<dyn Provider>, cache: Arc<Mutex<Cache>>) -> Arc<dyn Provider> {
        let resolver = CachedResolver {
            provider: inner.id(),
            inner: Arc::clone(&inner),
            cache,
            mem: Mutex::new(HashMap::new()),
            in_flight: Mutex::new(HashMap::new()),
        };
        Arc::new(Self { inner, resolver })
    }
}

impl Provider for Cached {
    fn account(&self) -> &dyn Account {
        self.inner.account()
    }

    fn catalog(&self) -> &dyn Catalog {
        self.inner.catalog()
    }

    fn resolver(&self) -> &dyn Resolver {
        &self.resolver
    }
}

struct CachedResolver {
    provider: ProviderId,
    inner: Arc<dyn Provider>,
    cache: Arc<Mutex<Cache>>,
    mem: Mutex<HashMap<TrackId, MemEntry>>,
    in_flight: Mutex<HashMap<TrackId, InFlightTx>>,
}

struct InFlightGuard<'a> {
    map: &'a Mutex<HashMap<TrackId, InFlightTx>>,
    track: TrackId,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self.map.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(&self.track);
    }
}

#[async_trait]
impl Resolver for CachedResolver {
    fn provider(&self) -> ProviderId {
        self.provider
    }

    fn fast_cached(&self, track: &TrackId) -> Option<StreamSource> {
        let local = {
            let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.lookup_audio(track)
        };
        if let Ok(Some(path)) = local {
            return Some(StreamSource::Local(path));
        }
        let mut mem = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = mem.get(track) {
            if entry.is_fresh() {
                return Some(entry.source.clone());
            }
            mem.remove(track);
        }
        None
    }

    async fn resolve(&self, track: &TrackId) -> Result<StreamSource> {
        // 1. Офлайн-кэш на диске.
        let local = {
            let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.lookup_audio(track)
        };

        match local {
            Ok(Some(path)) => {
                tracing::debug!(track = %track, "играю из офлайн-кэша");
                return Ok(StreamSource::Local(path));
            }
            Ok(None) => {}
            // Сломанный кэш — не причина не играть: идём в сеть.
            Err(err) => tracing::warn!(track = %track, %err, "кэш не опрашивается"),
        }

        // 2. Свежий URL в памяти (общий для Player, preload, filler и warm).
        {
            let mut mem = self.mem.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = mem.get(track) {
                if entry.is_fresh() {
                    tracing::debug!(track = %track, "использую свежий резолв из памяти");
                    return Ok(entry.source.clone());
                }
                mem.remove(track);
            }
        }

        // 3. Single-flight: если этот же трек уже резолвится в другой задаче,
        //    ждём её результат вместо запуска второго yt-dlp.
        let maybe_rx = {
            let mut inflight = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(tx) = inflight.get(track) {
                Some(tx.subscribe())
            } else {
                let (tx, _) = tokio::sync::broadcast::channel(1);
                inflight.insert(track.clone(), tx);
                None
            }
        };

        if let Some(mut rx) = maybe_rx {
            match rx.recv().await {
                Ok(Ok(source)) => return Ok(source),
                Ok(Err(reason)) => {
                    return Err(ProviderError::Format {
                        provider: self.provider,
                        reason,
                    });
                }
                // Лидер был отменён (например скипом) — резолвим сами.
                Err(_) => {}
            }
        }

        let _guard = InFlightGuard {
            map: &self.in_flight,
            track: track.clone(),
        };

        let result = self.inner.resolver().resolve(track).await;
        let broadcast_val = match &result {
            Ok(source) => {
                if !source.is_local() {
                    let mut mem = self.mem.lock().unwrap_or_else(|e| e.into_inner());
                    if mem.len() >= MAX_MEM_ENTRIES {
                        mem.retain(|_, v| v.is_fresh());
                        if mem.len() >= MAX_MEM_ENTRIES {
                            mem.clear();
                        }
                    }
                    mem.insert(
                        track.clone(),
                        MemEntry {
                            source: source.clone(),
                            cached_at: Instant::now(),
                        },
                    );
                }
                Ok(source.clone())
            }
            Err(err) => Err(err.to_string()),
        };

        let tx = {
            let mut inflight = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            inflight.remove(track)
        };
        if let Some(tx) = tx {
            let _ = tx.send(broadcast_val);
        }

        result
    }
}
