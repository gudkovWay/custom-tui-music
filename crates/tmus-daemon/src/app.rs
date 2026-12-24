//! Ядро демона: одна точка обработки команд и одна шина событий.
//!
//! Правило, которое здесь закреплено кодом: **у плеера нет других
//! потребителей, кроме [`App`]**. Control-socket, MPRIS, иконка в трее и
//! Discord RPC — все зовут [`App::handle`] и все слушают
//! [`App::subscribe`]. Причина не в красоте: четыре подсистемы,
//! дёргающие плеер напрямую, разошлись бы в том, что считают текущим
//! состоянием, и расхождение увидел бы человек — панель noctalia
//! показывала бы одно, Discord другое.
//!
//! Второе правило: здесь нет ни одного упоминания конкретного сервиса.
//! Провайдеры приходят через [`Registry`], и добавление провайдера не
//! требует правок ни в одной подсистеме.

use std::sync::Arc;

use tmus_core::cache::Cache;
use tmus_core::config::Config;
use tmus_core::model::{
    eq_presets, LoopMode, PlaybackStatus, PlaylistId, Track, TrackId, EQ_GAIN_LIMIT_DB,
};
use tmus_core::paths::Paths;
use tmus_core::protocol::{Ack, ArtistResolved, CatalogSource, Cmd, Event, Payload, QueueView};
use tmus_player::Player;
use tmus_provider::Registry;
use tokio::sync::broadcast;

use crate::catalog::{
    resolve_catalog_source, ArtistCache, ArtistFeedCache, HomeCache, PlaylistQueueSession,
    RadioSession,
};
use crate::filler;
use crate::recommend::RecommendCache;

/// Сколько событий держится в шине для отстающего подписчика.
///
/// `Position` идёт раз в секунду, и подписчик, уснувший на минуту,
/// должен потерять старые позиции, а не заблокировать шину. Потеря
/// части событий безопасна: `StateChanged` восстанавливает полную
/// картину.
const EVENT_BUFFER: usize = 256;

pub struct App {
    // доступ модулей filler/watcher после сплита
    pub(crate) player: Player,
    // доступ каталожных модулей после сплита
    pub(crate) registry: Registry,
    /// `rusqlite::Connection` не `Sync` (внутри `RefCell`), поэтому
    /// без замка `Arc<App>` нельзя отдать в `tokio::spawn` — а его
    /// ждут все четыре подсистемы. Замок берётся на один вызов и
    /// НИКОГДА не удерживается через `await`: все методы `Cache`
    /// синхронные и короткие.
    cache: Arc<std::sync::Mutex<Cache>>,
    config: Config,
    paths: Paths,
    events: broadcast::Sender<Event>,
    auth_events: std::sync::Mutex<std::collections::HashMap<String, tmus_core::model::AuthStatus>>,
    pub(crate) catalog_source: std::sync::Mutex<CatalogSource>,
    /// Кэш домашней ленты. tokio-замок: держится через await —
    /// параллельные `Cmd::Home` сливаются в один сетевой заход
    /// (single-flight).
    pub(crate) home_cache: tokio::sync::Mutex<Option<HomeCache>>,
    /// Кэш профилей артистов с TTL и курсорами догрузки треков.
    pub(crate) artist_cache: tokio::sync::Mutex<ArtistCache>,
    /// Кэш лент активности артистов (репосты / лайки SoundCloud).
    pub(crate) artist_feed_cache: tokio::sync::Mutex<ArtistFeedCache>,
    /// Кэш гибридной ленты рекомендаций `For You` (15 мин TTL).
    pub(crate) recommend_cache: tokio::sync::Mutex<RecommendCache>,
    /// Активная радио-сессия (`Cmd::PlayRadio`): провайдер, сид, курсор
    /// догрузки и флаги исчерпания/догрузки. tokio-замок: берётся в
    /// вахтёре и в обработчиках команд, сетевой заход идёт мимо него.
    pub(crate) radio: tokio::sync::Mutex<Option<RadioSession>>,
    /// Single-flight пейджинга виртуального `local:liked` и прямого
    /// нативного `ytmusic:LM`: сетевые чтения и запись курсоров не могут
    /// пересечься с инвалидацией рейтинга.
    pub(crate) liked_pager: tokio::sync::Mutex<()>,
    /// Поколение радио-сессии: каждый `PlayRadio` берёт следующий номер
    /// и сравнивает его с сессией после сетевого захода. Ответ первой
    /// страницы, опоздавший к явной замене контекста, обязан уйти в
    /// никуда, а не перезаписать новую очередь.
    pub(crate) radio_generation: std::sync::atomic::AtomicU64,
    /// Активная сессия догрузки очереди, запущенной из плейлиста (`Cmd::PlayPlaylist`).
    pub(crate) playlist_queue: tokio::sync::Mutex<Option<PlaylistQueueSession>>,
    /// Поколение сессии плейлиста: защищает новую очередь от опоздавшего
    /// ответа `playlist_tracks_page` предыдущей сессии.
    pub(crate) playlist_queue_generation: std::sync::atomic::AtomicU64,
    /// Уведомление о завершении текущей догрузки хвоста плейлиста (чтобы
    /// `Cmd::Next` на последнем треке мог дождаться фонового refill без дубля).
    pub(crate) playlist_refill_done: tokio::sync::Notify,
    /// Сигнал «пора гаситься». Нужен, потому что `Cmd::Shutdown`
    /// приходит из задачи control-socket, а гасить обязан `main`: только
    /// он снимает файл сокета и убивает mpv. Вызов `std::process::exit`
    /// из подсистемы обходил бы обе очистки — замерено, оставались
    /// осиротевшие mpv по ~100 МБ и мёртвый файл сокета.
    shutdown: tokio::sync::watch::Sender<bool>,
    /// Момент последней попытки перечитать cookies, по провайдеру.
    /// Без кулдауна ливень auth-ошибок превращается в ливень чтений
    /// профиля браузера.
    pub(crate) auth_retry: std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
    /// Слабая ссылка на себя для фоновых задач: команды приходят по
    /// `&self`, а фоновая работа (грядущий `Cmd::CacheWarm`) должна
    /// пережить ответ клиенту, но и не держать `Arc` вечно.
    pub(crate) self_arc: std::sync::OnceLock<std::sync::Weak<App>>,
    /// Общий семафор резолвов на процесс. Один и тот же `Arc` внедряется
    /// и в плеер, и в филлер: параллельные yt-dlp не имеют смысла
    /// (замер перф-раунда: 0.9 CPU-с и 335 МБ на процесс), а филлер без
    /// общего гейта обгонял плеер и запускал второй yt-dlp параллельно.
    resolve_gate: Arc<tokio::sync::Semaphore>,
}

impl App {
    pub fn new(
        player: Player,
        registry: Registry,
        cache: Arc<std::sync::Mutex<Cache>>,
        config: Config,
        paths: Paths,
        resolve_gate: Arc<tokio::sync::Semaphore>,
    ) -> Arc<Self> {
        let (events, _) = broadcast::channel(EVENT_BUFFER);
        let saved = tmus_core::catalog_source::load(&paths);
        let connected: Vec<String> =
            registry.iter().map(|provider| provider.id().as_str().to_owned()).collect();
        let catalog_source = resolve_catalog_source(saved.as_ref(), connected);
        let (shutdown, _) = tokio::sync::watch::channel(false);
        let arc = Arc::new(Self {
            player,
            registry,
            cache,
            config,
            paths,
            events,
            auth_events: std::sync::Mutex::new(std::collections::HashMap::new()),
            catalog_source: std::sync::Mutex::new(catalog_source),
            home_cache: tokio::sync::Mutex::new(None),
            artist_cache: tokio::sync::Mutex::new(ArtistCache::default()),
            artist_feed_cache: tokio::sync::Mutex::new(ArtistFeedCache::default()),
            recommend_cache: tokio::sync::Mutex::new(RecommendCache::default()),
            radio: tokio::sync::Mutex::new(None),
            liked_pager: tokio::sync::Mutex::new(()),
            radio_generation: std::sync::atomic::AtomicU64::new(0),
            playlist_queue: tokio::sync::Mutex::new(None),
            playlist_queue_generation: std::sync::atomic::AtomicU64::new(0),
            playlist_refill_done: tokio::sync::Notify::new(),
            shutdown,
            auth_retry: std::sync::Mutex::new(std::collections::HashMap::new()),
            self_arc: std::sync::OnceLock::new(),
            resolve_gate,
        });
        // Поле нельзя заполнить внутри конструируемого `Self`: нужен
        // готовый `Arc`. Слабая ссылка не продлевает жизнь, а фоновые
        // задачи через `self_arc()` просто не стартуют, если демон
        // уже гасится.
        let _ = arc.self_arc.set(Arc::downgrade(&arc));
        arc
    }

    /// Arc на себя для фоновых задач из handle(): команды приходят по
    /// `&self`, а фоновая работа должна пережить ответ клиенту.
    pub(crate) fn self_arc(&self) -> Option<Arc<Self>> {
        self.self_arc.get().and_then(std::sync::Weak::upgrade)
    }

    /// Общий семафор резолвов на процесс (см. поле).
    pub(crate) fn resolve_gate(&self) -> Arc<tokio::sync::Semaphore> {
        Arc::clone(&self.resolve_gate)
    }

    pub fn player(&self) -> &Player {
        &self.player
    }

    /// Доступ к кэшу под замком. Замыкание, а не `&Cache`: так guard
    /// нельзя случайно пронести через `await` и получить взаимоблокировку.
    pub fn with_cache<R>(&self, f: impl FnOnce(&Cache) -> R) -> R {
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        f(&cache)
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    /// Попросить демон погаситься. Возврата к работе нет.
    /// `watch::channel` хранит флаг, поэтому ранний shutdown до `wait_shutdown()`
    /// не теряется (в отличие от `Notify::notify_waiters()`).
    pub fn request_shutdown(&self) {
        let _ = self.shutdown.send(true);
    }

    /// Дождаться просьбы погаситься.
    pub async fn wait_shutdown(&self) {
        let mut rx = self.shutdown.subscribe();
        if *rx.borrow() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }

    /// Подписаться на поток событий. Отстающий подписчик теряет старые
    /// события, а не тормозит остальных.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// Разослать событие. Отсутствие подписчиков — не ошибка: демон
    /// штатно работает без единого клиента.
    pub fn emit(&self, event: Event) {
        if let Event::AuthChanged { provider, auth } = &event {
            let mut states = self.auth_events.lock().expect("auth events");
            if let Some(previous) = states.get_mut(provider) {
                if previous == auth {
                    return;
                }
                previous.clone_from(auth);
            } else {
                states.insert(provider.clone(), auth.clone());
            }
            let _ = self.events.send(event);
            return;
        }
        let _ = self.events.send(event);
    }

    /// Разослать полное состояние. Зовётся после всякого изменения,
    /// которое подписчик не может вывести из частных событий.
    pub async fn emit_state(&self) {
        let state = self.player.state().await;
        self.emit(Event::StateChanged { state });
    }

    /// Единственная точка обработки команд.
    pub async fn handle(&self, cmd: Cmd) -> anyhow::Result<Payload> {
        match cmd {
            // `Subscribe` обрабатывает транспорт: это не команда плееру,
            // а смена режима соединения.
            Cmd::Subscribe => Ok(Payload::Ack(Ack::default())),

            Cmd::PlayTrack { track } => {
                self.play_track(&track).await?;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::PlayRadio { track } => {
                self.play_radio(&track).await?;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::PlayPlaylist { playlist, track } => {
                self.play_playlist(&playlist, track.as_ref()).await?;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::PlayContext { tracks, start } => {
                self.play_context(tracks, start).await?;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::Toggle => {
                // Медиа-клавиша play/pause обязана что-то делать в любом
                // статусе: на Stopped в пустом mpv пауза — тихий нооп.
                let state = self.player.state().await;
                match state.status {
                    PlaybackStatus::Playing => self.player.mpv().pause(true).await?,
                    PlaybackStatus::Stopped => match state.track {
                        // Трек из `state` берётся из очереди по индексу,
                        // значит он там гарантированно есть.
                        Some(track) => self.play_known(&track.id).await?,
                        None => return Ok(Payload::Ack(Ack::default())),
                    },
                    PlaybackStatus::Paused => self.player.mpv().pause(false).await?,
                }
                self.emit_state().await;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::Play => {
                let state = self.player.state().await;
                if state.status == PlaybackStatus::Stopped {
                    if let Some(track) = state.track {
                        self.play_known(&track.id).await?;
                    }
                } else {
                    self.player.mpv().pause(false).await?;
                }
                self.emit_state().await;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::Pause => {
                self.player.mpv().pause(true).await?;
                self.emit_state().await;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::Stop => {
                self.player.stop_playback().await?;
                self.emit_state().await;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::Next => {
                self.step(true).await?;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::Prev => {
                self.step(false).await?;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::Seek { position } => {
                self.player.mpv().seek_absolute(position).await?;
                self.player.set_cached_position(Some(position)).await;
                self.emit(Event::Position {
                    position,
                    duration: self.player.state().await.duration,
                });
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::SeekBy { delta } => {
                if !delta.is_finite() {
                    anyhow::bail!("недопустимый сдвиг позиции");
                }
                self.player.mpv().seek_relative(delta).await?;
                let st = self.player.state().await;
                if let Some(cur) = st.position {
                    let next_secs = (cur.as_secs_f64() + delta).max(0.0);
                    let next = std::time::Duration::from_secs_f64(next_secs);
                    self.player.set_cached_position(Some(next)).await;
                    self.emit(Event::Position {
                        position: next,
                        duration: st.duration,
                    });
                }
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::SetVolume { volume } => {
                if !volume.is_finite() {
                    anyhow::bail!("недопустимое значение громкости");
                }
                self.player.set_volume(volume.clamp(0.0, 100.0)).await?;
                self.emit_state().await;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::Equalizer { enabled, preset, bands } => {
                // Частичная команда сливается с текущим состоянием:
                // опущенные поля остаются как были (см. serde-контракт
                // `Cmd::Equalizer` в ядре).
                let mut eq = self.player.equalizer().await;
                if let Some(v) = enabled {
                    eq.enabled = v;
                }
                if let Some(name) = preset {
                    match eq_presets().iter().find(|(n, _)| *n == name) {
                        // Пресет подставляет и имя, и табличные полосы:
                        // держать полосы без имени значило бы терять
                        // происхождение настройки при следующем рестарте.
                        Some((matched, table)) => {
                            eq.preset = (*matched).to_owned();
                            eq.bands = *table;
                        }
                        None => {
                            // Не перечисляем пресеты — их двадцать, а
                            // клиенты знают их из eq_presets(). Намёк на
                            // формат дешевле и полезнее простыни имён.
                            return Err(anyhow::anyhow!(
                                "неизвестный пресет эквалайзера {name:?}; точное имя из списка пресетов (см. eq_presets)"
                            ));
                        }
                    }
                }
                if let Some(raw) = bands {
                    let out_of_range = |g: f64| {
                        !(-EQ_GAIN_LIMIT_DB..=EQ_GAIN_LIMIT_DB).contains(&g)
                    };
                    if raw.len() != 10 || raw.iter().copied().any(out_of_range) {
                        return Err(anyhow::anyhow!(
                            "bands: ожидается ровно 10 значений в диапазоне -{EQ_GAIN_LIMIT_DB}..={EQ_GAIN_LIMIT_DB} дБ"
                        ));
                    }
                    let gains: [f64; 10] = raw.try_into().expect("длина проверена выше");
                    // Точное совпадение с табличным пресетом сохраняет
                    // его имя — пользователь выбрал пресет, а не набрал
                    // свой; всё остальное честно зовётся Custom.
                    eq.preset = match eq_presets().iter().find(|(_, table)| *table == gains) {
                        Some((matched, _)) => (*matched).to_owned(),
                        None => "Custom".to_owned(),
                    };
                    eq.bands = gains;
                }
                self.player.set_equalizer(eq).await?;
                // emit_state публикует StateChanged — персист подхватит
                // громкость/эквалайзер через своё правило dirty.
                self.emit_state().await;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::SetLoop { mode } => {
                self.player.with_queue(|q| q.set_loop_mode(mode)).await;
                self.emit_state().await;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::SetShuffle { shuffle } => {
                let (len, index) = self.player.with_queue(|q| {
                    q.set_shuffle(shuffle);
                    (q.len(), q.current_index())
                }).await;
                self.emit(Event::QueueChanged { len, index });
                self.emit_state().await;
                Ok(Payload::Ack(Ack::default()))
            }

            Cmd::Queue => {
                let view = self
                    .player
                    .with_queue(|q| QueueView {
                        tracks: q.tracks().to_vec(),
                        index: q.current_index(),
                        order: q.playback_order().to_vec(),
                    })
                    .await;
                Ok(Payload::Queue(view))
            }
            Cmd::QueueAppend { tracks } => {
                let resolved = self.hydrate(&tracks)?;
                let (len, index) = self
                    .player
                    .with_queue(|q| {
                        for track in resolved {
                            q.append(track);
                        }
                        (q.len(), q.current_index())
                    })
                    .await;
                self.emit(Event::QueueChanged { len, index });
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::QueueInsertNext { tracks } => {
                let resolved = self.hydrate(&tracks)?;
                let (len, index) = self
                    .player
                    .with_queue(|q| {
                        q.insert_next(resolved);
                        (q.len(), q.current_index())
                    })
                    .await;
                self.emit(Event::QueueChanged { len, index });
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::QueueRemove { index } => {
                let outcome = self
                    .player
                    .with_queue(|q| {
                        let was_current = q.current_index() == Some(index);
                        if !q.remove(index) {
                            return None;
                        }
                        Some((was_current, q.len(), q.current_index(), q.current().cloned()))
                    })
                    .await;
                let Some((was_current, len, next_idx, next_track)) = outcome else {
                    anyhow::bail!("в очереди нет позиции {index}");
                };
                self.emit(Event::QueueChanged { len, index: next_idx });
                if was_current {
                    match next_track {
                        Some(t) => {
                            let _ = self.play_known(&t.id).await;
                        }
                        None => {
                            let _ = self.player.stop_playback().await;
                            self.emit_state().await;
                        }
                    }
                }
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::QueueMove { from, to } => {
                let res = self
                    .player
                    .with_queue(|q| {
                        if !q.move_item(from, to) {
                            return None;
                        }
                        Some((q.len(), q.current_index()))
                    })
                    .await;
                let Some((len, index)) = res else {
                    anyhow::bail!("индексы перемещения ({from} -> {to}) выходят за пределы очереди");
                };
                self.emit(Event::QueueChanged { len, index });
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::QueueSave { title } => {
                let tracks: Vec<Track> = self
                    .player
                    .with_queue(|q| q.tracks().to_vec())
                    .await;
                if tracks.is_empty() {
                    anyhow::bail!("очередь пуста — нечего сохранять");
                }
                let playlist = self.with_cache(|c| -> anyhow::Result<_> {
                    c.put_tracks(&tracks)?;
                    let pl = c.local_playlist_create(&title)?;
                    for t in &tracks {
                        c.local_playlist_add(&pl.id, &t.id)?;
                    }
                    Ok(pl)
                })?;
                self.emit(Event::PlaylistsChanged);
                Ok(Payload::PlaylistCreated { playlist: playlist.id })
            }
            Cmd::QueueClear => {
                // Явная замена контекста: хвост радио/плейлиста к пустой очереди
                // не прирастает, и mpv останавливается с очисткой current/pending.
                self.cancel_radio().await;
                self.cancel_playlist_queue().await;
                self.player.with_queue(|q| q.clear()).await;
                let _ = self.player.stop_playback().await;
                self.emit(Event::QueueChanged { len: 0, index: None });
                self.emit_state().await;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::QueueGoto { index } => {
                let track = self
                    .player
                    .with_queue(|q| {
                        if q.goto(index) {
                            q.current().cloned()
                        } else {
                            None
                        }
                    })
                    .await;
                match track {
                    Some(track) => {
                        // Позицию только что подтвердил `goto`, повторно
                        // искать и двигать очередь не нужно.
                        self.play_known(&track.id).await?;
                        Ok(Payload::Ack(Ack::default()))
                    }
                    None => anyhow::bail!("в очереди нет позиции {index}"),
                }
            }

            Cmd::State => Ok(Payload::State(self.player.state().await)),
            Cmd::Providers => Ok(Payload::Providers(self.providers())),
            Cmd::RefreshAuth { provider } => {
                for target in self.targets(provider.as_deref())? {
                    let id = target.id().as_str().to_owned();
                    // refresh ходит в сеть; клиент ждёт ответ, поэтому таймаут.
                    match tokio::time::timeout(std::time::Duration::from_secs(10), target.account().refresh()).await {
                        Ok(Ok(auth)) => self.emit(Event::AuthChanged { provider: id, auth }),
                        Ok(Err(err)) => tracing::debug!(provider = %id, %err, "перечитывание сессии не удалось"),
                        Err(_) => tracing::debug!(provider = %id, "перечитывание сессии не уложилось в таймаут"),
                    }
                }
                Ok(Payload::Ack(Ack::default()))
            }
            // Каталожные операции разбирают мегабайты JSON: библиотека
            // из 1000 треков приезжает десятком страниц продолжений.
            // После них арены glibc остаются раздутыми — замерено:
            // 9.9 МБ на старте → 187 МБ высокой метки, и на покое она
            // не опускается. Поэтому страницы возвращаются системе
            // явно, сразу после операции.
            Cmd::Search { query, kind, provider } => {
                let out = self.search(&query, kind, provider.as_deref()).await?;
                release_memory();
                Ok(Payload::Results(out))
            }
            Cmd::SearchMulti { query, kinds, provider } => {
                let out = self.search_multi(&query, &kinds, provider.as_deref()).await?;
                release_memory();
                Ok(Payload::Results(out))
            }
            Cmd::Suggest { query, provider } => {
                let out = self.suggest(&query, provider.as_deref()).await?;
                Ok(Payload::Suggestions(out))
            }
            Cmd::Artist { artist, refresh } => {
                let out = self.artist(&artist, refresh).await?;
                release_memory();
                Ok(Payload::Artist(out))
            }
            Cmd::ArtistTracksMore { artist } => {
                let (tracks, next) = self.artist_tracks_more(&artist).await?;
                release_memory();
                Ok(Payload::TracksPage { tracks, next })
            }
            Cmd::ArtistFeed { artist, kind } => {
                let out = self.artist_feed(&artist, kind).await?;
                release_memory();
                Ok(Payload::Tracks(out))
            }
            Cmd::ArtistResolve { track, name, provider } => {
                let artist = self
                    .artist_resolve(track.as_ref(), name.as_deref(), provider.as_deref())
                    .await?;
                Ok(Payload::ArtistResolved(ArtistResolved { artist }))
            }
            Cmd::FindAlt { track } => {
                let out = self.find_alt(&track).await?;
                release_memory();
                Ok(Payload::Tracks(out))
            }
            Cmd::Lyrics { track } => {
                let out = self.lyrics(&track).await?;
                Ok(Payload::Lyrics(out))
            }
            Cmd::Recommend { provider, refresh } => {
                let out = self.recommend(provider.as_deref(), refresh).await?;
                release_memory();
                Ok(Payload::Recommend(out))
            }
            Cmd::Library { provider } => {
                let out = self.library(provider.as_deref()).await?;
                release_memory();
                Ok(Payload::Playlists(out))
            }
            Cmd::LibraryTracks { playlist, refresh } => {
                let out = self.playlist_tracks(&playlist, refresh).await?;
                release_memory();
                Ok(Payload::Tracks(out))
            }
            Cmd::LibraryTracksPage { playlist } => {
                let (tracks, next) = self.playlist_tracks_page(&playlist).await?;
                release_memory(); // тот же мегабайтный JSON продолжений, что и у LibraryTracks
                Ok(Payload::TracksPage { tracks, next })
            }
            Cmd::Liked { provider } => {
                let out = self.liked(provider.as_deref()).await?;
                release_memory();
                Ok(Payload::Tracks(out))
            }
            Cmd::Home { provider, refresh } => {
                let out = self.home(provider.as_deref(), refresh).await?;
                release_memory(); // FEmusic_home — мегабайтный JSON, та же причина, что у каталожных arm'ов выше
                Ok(Payload::Home(out))
            }
            Cmd::HomeMore { provider, cursor } => {
                let out = self.home_more(provider.as_deref(), &cursor).await?;
                release_memory(); // тот же мегабайтный JSON продолжений
                Ok(Payload::Home(out))
            }

            // Оценки: список — из локального кэша, установка — через
            // оптимистичную запись и сетевой вызов провайдера
            // (см. `rate_track` в catalog.rs).
            Cmd::Rate { track, rating } => {
                self.rate_track(&track, rating).await?;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::Ratings => Ok(Payload::Ratings(self.with_cache(|c| c.ratings())?)),

            // Плейлистные мутации: локальные плейлисты (id с провайдером
            // local) правятся в кэше демона, нативные — идут в
            // провайдер. После успеха демон рассылает `PlaylistsChanged`,
            // а список клиенты перечитывают сами — см. `playlist_*` в
            // catalog.rs.
            Cmd::PlaylistCreate { title, provider } => {
                let playlist = self.playlist_create(&title, provider.as_deref()).await?;
                Ok(Payload::PlaylistCreated { playlist: playlist.id })
            }
            Cmd::PlaylistAdd { playlist, track } => {
                self.playlist_add(&playlist, &track).await?;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::PlaylistRemove { playlist, track } => {
                self.playlist_remove(&playlist, &track).await?;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::PlaylistRename { playlist, title } => {
                self.playlist_rename(&playlist, &title).await?;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::PlaylistRemoveAt { playlist, position } => {
                self.playlist_remove_at(&playlist, position).await?;
                Ok(Payload::Ack(Ack::default()))
            }
            Cmd::PlaylistDelete { playlist } => {
                self.playlist_delete(&playlist).await?;
                Ok(Payload::Ack(Ack::default()))
            }

            Cmd::GetCatalogSource => {
                Ok(Payload::Catalog(
                    self.catalog_source
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone(),
                ))
            }
            Cmd::SetCatalogSource { source } => {
                if let Some(provider) = &source.provider {
                    if self.registry.get_by_str(provider).is_none() {
                        anyhow::bail!("провайдер {provider} не подключён");
                    }
                }
                // Дисковый I/O вне std::sync::Mutex.
                tmus_core::catalog_source::save(&self.paths, &source)?;
                let mut guard = self
                    .catalog_source
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                *guard = source;
                Ok(Payload::Catalog(guard.clone()))
            }

            Cmd::CacheStats => Ok(Payload::Cache(self.with_cache(|c| c.stats())?)),
            Cmd::CachePin { tracks } => {
                self.with_cache(|c| c.set_pinned(&tracks, true))?;
                Ok(Payload::Cache(self.with_cache(|c| c.stats())?))
            }
            Cmd::CacheUnpin { tracks } => {
                self.with_cache(|c| c.set_pinned(&tracks, false))?;
                Ok(Payload::Cache(self.with_cache(|c| c.stats())?))
            }
            Cmd::CacheGc => {
                self.with_cache(|c| c.gc())?;
                Ok(Payload::Cache(self.with_cache(|c| c.stats())?))
            }
            Cmd::CacheWarm { tracks } => {
                // Прогрев сотен треков не должен держать соединение
                // клиента: спавним фоновую задачу и сразу отвечаем Ack.
                // Прогресс клиент видит потоком CacheProgress.
                let Some(app) = self.self_arc() else {
                    anyhow::bail!("демон гасится — прогрев не стартовал");
                };
                tokio::spawn(filler::warm(app, tracks));
                Ok(Payload::Ack(Ack::default()))
            }

            Cmd::Shutdown => {
                // Транспорт увидит `Ack` и закроется сам; гасит демон
                // `main`, чтобы не рвать соединение до ответа.
                Ok(Payload::Ack(Ack::default()))
            }
        }
    }

    // ────────────────────────────────────────────────── внутреннее

    /// Однотрековый контекст: очередь заменяется единственным треком.
    ///
    /// Раньше незнакомый трек дописывался в конец очереди, и трек из
    /// поиска жил позицией ~1001 в очереди старого плейлиста — next/prev
    /// продолжали играть старый контекст. Утверждённое решение: любой
    /// поштучный запуск — это новый контекст из одного трека.
    pub(crate) async fn play_track(&self, id: &TrackId) -> anyhow::Result<()> {
        // Любая поштучная замена контекста хоронит радио-сессию: к новой
        // очереди хвост старого автодополнения прирастать не должен.
        // (Для фолбэка `PlayRadio` на провайдере без радио сессия уже
        // снята — повторная отмена безвредна.)
        self.cancel_radio().await;
        self.cancel_playlist_queue().await;
        self.play_track_inner(id).await
    }

    /// Тело play_track без отмены радио. Отдельно, потому что фолбэк
    /// радио зовёт его, держа замок радио в руках: inner замок не
    /// берёт, повторного захвата (и deadlock) не случается.
    pub(crate) async fn play_track_inner(&self, id: &TrackId) -> anyhow::Result<()> {
        // `Player::state()` берёт текущий трек из очереди по индексу, и
        // без добавления в очередь `tmus play <id>` играл бы «в никуда»:
        // музыка идёт, а `status`, MPRIS и Discord показывают пустоту.
        // Замерено на стенде.
        let tracks = self.hydrate(std::slice::from_ref(id))?;
        let len = self
            .player
            .with_queue(|q| {
                q.replace(tracks, 0);
                q.len()
            })
            .await;
        self.emit(Event::QueueChanged { len, index: Some(0) });
        self.player.resolve_and_play(id).await?;
        // События о смене трека не шлём отсюда: плеер уже дал сигнал
        // вахтёру, а тот — единственный, кто сравнивает состояние с
        // прошлым. Дубль здесь давал на один скип два `TrackChanged` и
        // два `StateChanged` (замерено в потоке `tmus events`), то есть
        // двойную перерисовку бара, причём первый кадр — без
        // длительности, которую mpv сообщает позже.
        Ok(())
    }

    /// Запуск трека, который гарантированно уже в очереди: только
    /// навигация и резолв, очередь не трогаем.
    pub(crate) async fn play_known(&self, id: &TrackId) -> anyhow::Result<()> {
        let found = self.player.with_queue(|q| {
            if q.current().is_some_and(|track| &track.id == id) {
                return true;
            }
            match q.find_index(id) {
                Some(index) => q.goto(index),
                None => false,
            }
        }).await;
        if !found {
            anyhow::bail!("трека {id} нет в очереди");
        }
        self.player.resolve_and_play(id).await?;
        Ok(())
    }

    /// Контекст из готового списка треков — обобщение `play_playlist`
    /// без чтения плейлиста: список приносит сам клиент.
    async fn play_context(&self, ids: Vec<TrackId>, start: usize) -> anyhow::Result<()> {
        // Явная замена контекста хоронит радио- и плейлист-сессии.
        self.cancel_radio().await;
        self.cancel_playlist_queue().await;
        if ids.is_empty() {
            anyhow::bail!("пустой контекст воспроизведения");
        }
        let start = start.min(ids.len() - 1);
        let current = ids[start].clone();
        let tracks = self.hydrate(&ids)?;
        let len = self
            .player
            .with_queue(|q| {
                q.replace(tracks, start);
                q.len()
            })
            .await;
        self.emit(Event::QueueChanged { len, index: Some(start) });
        // The context already selected the exact occurrence, including duplicate IDs.
        self.player.resolve_and_play(&current).await?;
        Ok(())
    }

    async fn play_playlist(&self, id: &PlaylistId, requested: Option<&TrackId>) -> anyhow::Result<()> {
        // Явная замена контекста хоронит радио-сессию.
        self.cancel_radio().await;
        let mut tracks = self.playlist_tracks(id, false).await?;
        let mut empty_nonterminal = 0usize;
        while tracks.is_empty()
            || requested.is_some_and(|track| !tracks.iter().any(|candidate| &candidate.id == track))
        {
            let (page, next) = self.playlist_tracks_page(id).await?;
            if page.is_empty() {
                // Пустая страница не обязана значить конец: провайдер
                // может отдать пустой батч с живым курсором. Терминален
                // только `next=None`; непустые страницы сбрасывают счётчик,
                // серия пустых ограничена — вечный цикл на упорном сбое
                // провайдера исключён.
                if next.is_none() {
                    break;
                }
                empty_nonterminal += 1;
                if empty_nonterminal >= 3 {
                    break;
                }
                continue;
            }
            empty_nonterminal = 0;
            tracks.extend(page);
            if next.is_none() {
                break;
            }
        }
        if tracks.is_empty() {
            anyhow::bail!("плейлист {id} пуст");
        }
        let start = match requested {
            None => 0,
            Some(track) => tracks.iter().position(|candidate| &candidate.id == track)
                .ok_or_else(|| anyhow::anyhow!("трек {track} больше не входит в плейлист {id}"))?,
        };
        let first = tracks[start].id.clone();
        let len = self
            .player
            .with_queue(|q| {
                q.replace(tracks, start);
                q.len()
            })
            .await;
        self.set_playlist_queue(id.clone()).await;
        self.emit(Event::QueueChanged { len, index: Some(start) });
        self.play_known(&first).await
    }

    /// Шаг по очереди. Отдельно от `Cmd::Next`, потому что то же нужно
    /// по концу трека — и логика перехода обязана быть одна.
    ///
    /// Скип серие-поглощающий: `Player::skip` двигает очередь сразу и
    /// запускает трек после короткого покоя, поэтому `Next`/`Prev`
    /// отвечают `Ack` мгновенно, а не после резолва (~4 с на
    /// незакэшированном треке — закрывая давний пункт TODO). Ошибки
    /// запуска видны событием `StateChanged` и журналом демона.
    pub(crate) async fn step(&self, forward: bool) -> anyhow::Result<()> {
        if forward
            && self
                .player
                .with_queue(|q| q.positions_remaining() == 0 && q.loop_mode() == LoopMode::None)
                .await
        {
            self.refill_playlist_now().await;
        }
        match self.player.skip(forward).await {
            Some(_) => Ok(()),
            None => {
                self.player.mpv().stop().await?;
                self.emit_state().await;
                Ok(())
            }
        }
    }

    /// Достать полные `Track` по идентификаторам: из кэша метаданных, а
    /// при промахе — минимальной заглушкой с самим id.
    ///
    /// Заглушка честнее отказа: трек по id в очередь добавить можно и
    /// нужно (его метаданные приедут при воспроизведении), а падать на
    /// «нет в кэше» значило бы требовать от клиента заранее прогреть
    /// базу.
    pub(crate) fn hydrate(&self, ids: &[TrackId]) -> anyhow::Result<Vec<Track>> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let track = self.with_cache(|c| c.track(id))?.unwrap_or_else(|| Track {
                id: id.clone(),
                title: id.id.clone(),
                artists: Vec::new(),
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
            out.push(track);
        }
        Ok(out)
    }
}


/// Вернуть системе страницы, освобождённые аллокатором.
///
/// glibc держит освобождённую память в аренах и сам её не отдаёт, если
/// та фрагментирована. После разбора библиотеки это видно прямо:
/// замерено 9.9 МБ на старте демона, 14.4 МБ после чтения плейлистов,
/// **187 МБ высокой метки** после чтения 1000 лайков — и на покое она
/// не опускалась. Это не утечка: повторные вызовы упираются в то же
/// плато. Но 187 МБ в покое сводят на нет весь смысл замены Electron,
/// поэтому страницы возвращаются явно.
///
/// Функция специфична для glibc; на других аллокаторах она просто
/// ничего не сделает и вернёт 0.
pub(crate) fn release_memory() {
    #[cfg(target_env = "gnu")]
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tmus_core::model::{AuthStatus, Playlist, PlaylistId, ProviderId, Rating};
    use tmus_provider::{Catalog, Provider, ProviderError, Resolver};

    /// Фейковый провайдер: резолв отдаёт локальный WAV (mpv играет его
    /// без сети), rate ведёт себя по флагу — так проверяются и успех, и
    /// сетевой сбой с откатом.
    struct FakeProvider {
        id: ProviderId,
        auth: std::sync::Mutex<AuthStatus>,
        refresh_auth: std::sync::Mutex<AuthStatus>,
        audio: PathBuf,
        fail_rate: AtomicBool,
        /// Сбой плейлистных операций: отдельный флаг, чтобы не
        /// пересекаться с проверками rate.
        fail_playlist: AtomicBool,
        /// Журнал плейлистных вызовов: тесты проверяют не только ответ,
        /// но и что вызов дошёл до провайдера с правильными аргументами.
        playlist_calls: std::sync::Mutex<Vec<String>>,
        /// Постраничные данные состава: страница по индексу курсора.
        pages: std::sync::Mutex<Vec<Vec<Track>>>,
        fail_pages: AtomicBool,
        home_pages: std::sync::Mutex<Vec<tmus_core::model::HomePage>>,
        fail_home: AtomicBool,
    }

    impl FakeProvider {
        fn set_pages(&self, pages: Vec<Vec<Track>>) {
            *self.pages.lock().expect("pages") = pages;
        }
        fn record(&self, call: &str) {
            self.playlist_calls.lock().expect("calls").push(call.to_owned());
        }
        fn calls(&self) -> Vec<String> {
            self.playlist_calls.lock().expect("calls").clone()
        }
        fn playlist_error(&self) -> ProviderError {
            ProviderError::Format {
                provider: self.id,
                reason: "тестовый сбой сети".to_owned(),
            }
        }
    }

    #[async_trait::async_trait]
    impl tmus_provider::Account for FakeProvider {
        fn provider(&self) -> ProviderId {
            self.id
        }
        fn display_name(&self) -> &str {
            "Фейк"
        }
        fn auth(&self) -> AuthStatus {
            self.auth.lock().expect("auth").clone()
        }
        async fn refresh(&self) -> Result<AuthStatus, ProviderError> {
            let auth = self.refresh_auth.lock().expect("refresh auth").clone();
            *self.auth.lock().expect("auth") = auth.clone();
            Ok(auth)
        }
    }

    #[async_trait::async_trait]
    impl Catalog for FakeProvider {
        fn provider(&self) -> ProviderId {
            self.id
        }
        async fn search(
            &self,
            query: &str,
            kind: tmus_core::model::SearchKind,
        ) -> Result<Vec<tmus_core::model::SearchResult>, ProviderError> {
            self.record(&format!("search:{kind:?}:{query}"));
            match kind {
                tmus_core::model::SearchKind::Artists => Ok(vec![
                    tmus_core::model::SearchResult::Artist {
                        provider: self.id,
                        id: "UCexact".into(),
                        name: query.to_owned(),
                        art_url: Some("https://img/artist.jpg".into()),
                        subtitle: Some("478K subscribers".into()),
                        page_url: Some("https://music.youtube.com/channel/UCexact".into()),
                    },
                ]),
                tmus_core::model::SearchKind::Tracks => {
                    Ok(vec![tmus_core::model::SearchResult::Track(sample_track(
                        &TrackId::new(self.id, "s1"),
                    ))])
                }
                _ => Ok(Vec::new()),
            }
        }
        async fn playlists(&self) -> Result<Vec<tmus_core::model::Playlist>, ProviderError> {
            Ok(Vec::new())
        }
        async fn playlist_tracks(
            &self,
            _playlist: &tmus_core::model::PlaylistId,
        ) -> Result<Vec<Track>, ProviderError> {
            Ok(Vec::new())
        }
        /// Курсор — индекс страницы строкой: токен "3" открывает
        /// `pages[3]`, None — `pages[0]`. `next` указывает на следующую
        /// страницу или отсутствует на последней.
        async fn playlist_tracks_page(
            &self,
            _playlist: &tmus_core::model::PlaylistId,
            cursor: Option<&str>,
        ) -> Result<tmus_provider::TrackPage, ProviderError> {
            if self.fail_pages.load(Ordering::SeqCst) {
                return Err(self.playlist_error());
            }
            let idx: usize = match cursor {
                None => 0,
                Some(token) => token.parse().map_err(|_| ProviderError::Format {
                    provider: self.id,
                    reason: format!("плохой курсор {token}"),
                })?,
            };
            let pages = self.pages.lock().expect("pages");
            let tracks = pages.get(idx).cloned().unwrap_or_default();
            let next = (idx + 1 < pages.len()).then(|| (idx + 1).to_string());
            Ok(tmus_provider::TrackPage { tracks, next })
        }
        async fn home_page(
            &self,
            cursor: Option<&str>,
        ) -> Result<tmus_core::model::HomePage, ProviderError> {
            if self.fail_home.load(Ordering::SeqCst) {
                return Err(self.playlist_error());
            }
            let index = cursor.unwrap_or("0").parse::<usize>()
                .map_err(|_| self.playlist_error())?;
            self.home_pages.lock().expect("home pages").get(index)
                .cloned().ok_or_else(|| self.playlist_error())
        }
        async fn liked(&self) -> Result<Vec<Track>, ProviderError> {
            if self.fail_pages.load(Ordering::SeqCst) {
                return Err(self.playlist_error());
            }
            Ok(self.pages.lock().expect("pages").iter().flatten().cloned().collect())
        }
        async fn liked_page(
            &self,
            cursor: Option<&str>,
        ) -> Result<tmus_provider::TrackPage, ProviderError> {
            self.playlist_tracks_page(&PlaylistId::new(self.id, "LM"), cursor).await
        }
        async fn rate(&self, _id: &TrackId, _rating: Rating) -> Result<(), ProviderError> {
            if self.fail_rate.load(Ordering::SeqCst) {
                Err(ProviderError::Format {
                    provider: self.id,
                    reason: "тестовый сбой сети".to_owned(),
                })
            } else {
                Ok(())
            }
        }
        async fn playlist_create(&self, title: &str) -> Result<Playlist, ProviderError> {
            if self.fail_playlist.load(Ordering::SeqCst) {
                return Err(self.playlist_error());
            }
            self.record(&format!("create:{title}"));
            Ok(Playlist {
                id: PlaylistId::new(self.id, "PLnew"),
                title: title.to_owned(),
                subtitle: None,
                art_url: None,
                track_count: Some(0),
                page_url: None,
            })
        }
        async fn playlist_add(
            &self,
            playlist: &PlaylistId,
            track: &TrackId,
        ) -> Result<(), ProviderError> {
            if self.fail_playlist.load(Ordering::SeqCst) {
                return Err(self.playlist_error());
            }
            self.record(&format!("add:{playlist}:{track}"));
            Ok(())
        }
        async fn playlist_remove(
            &self,
            playlist: &PlaylistId,
            track: &TrackId,
        ) -> Result<(), ProviderError> {
            if self.fail_playlist.load(Ordering::SeqCst) {
                return Err(self.playlist_error());
            }
            self.record(&format!("remove:{playlist}:{track}"));
            Ok(())
        }
        async fn playlist_delete(&self, playlist: &PlaylistId) -> Result<(), ProviderError> {
            if self.fail_playlist.load(Ordering::SeqCst) {
                return Err(self.playlist_error());
            }
            self.record(&format!("delete:{playlist}"));
            Ok(())
        }
        async fn artist(
            &self,
            artist: &tmus_core::model::ArtistId,
        ) -> Result<tmus_core::model::ArtistProfile, ProviderError> {
            self.record(&format!("artist:{artist}"));
            let pages = self.pages.lock().expect("pages");
            let top_tracks = pages.first().cloned().unwrap_or_default();
            let tracks_next = (pages.len() > 1).then(|| "1".to_owned());
            let radio_seed = top_tracks.first().map(|t| t.id.clone());
            Ok(tmus_core::model::ArtistProfile {
                id: artist.clone(),
                name: "daryana".into(),
                avatar_url: Some("https://img/avatar.jpg".into()),
                banner_url: None,
                subtitle: Some("478K subscribers".into()),
                description: None,
                page_url: None,
                top_tracks,
                releases: Vec::new(),
                related_artists: Vec::new(),
                all_tracks_playlist: None,
                tracks_next,
                radio_seed,
            })
        }
        async fn artist_tracks_page(
            &self,
            artist: &tmus_core::model::ArtistId,
            cursor: Option<&str>,
        ) -> Result<tmus_provider::TrackPage, ProviderError> {
            let Some(token) = cursor else {
                return Ok(tmus_provider::TrackPage { tracks: Vec::new(), next: None });
            };
            self.record(&format!("artist_more:{artist}:{token}"));
            let idx: usize = token.parse().map_err(|_| ProviderError::Format {
                provider: self.id,
                reason: format!("bad cursor {token}"),
            })?;
            let pages = self.pages.lock().expect("pages");
            let tracks = pages.get(idx).cloned().unwrap_or_default();
            let next = (idx + 1 < pages.len()).then(|| (idx + 1).to_string());
            Ok(tmus_provider::TrackPage { tracks, next })
        }
    }

    #[async_trait::async_trait]
    impl Resolver for FakeProvider {
        fn provider(&self) -> ProviderId {
            self.id
        }
        async fn resolve(
            &self,
            _track: &TrackId,
        ) -> Result<tmus_core::model::StreamSource, ProviderError> {
            Ok(tmus_core::model::StreamSource::Local(self.audio.clone()))
        }
    }

    impl Provider for FakeProvider {
        fn account(&self) -> &dyn tmus_provider::Account {
            self
        }
        fn catalog(&self) -> &dyn Catalog {
            self
        }
        fn resolver(&self) -> &dyn Resolver {
            self
        }
    }

    /// Тишина в WAV-контейнере: настоящий playable-файл, чтобы mpv
    /// честно перешёл в Playing, но без слышимого звука.
    fn write_silence_wav(path: PathBuf) -> PathBuf {
        const RATE: u32 = 8000;
        const SECS: u32 = 1;
        let samples = (RATE * SECS) as usize;
        let data_len = (samples * 2) as u32;
        let mut bytes = Vec::with_capacity(44 + data_len as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1_u16.to_le_bytes()); // mono
        bytes.extend_from_slice(&RATE.to_le_bytes());
        bytes.extend_from_slice(&(RATE * 2).to_le_bytes()); // байт/с: mono 16-bit
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        bytes.resize(44 + data_len as usize, 0);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, bytes).expect("write wav");
        path
    }

    fn sample_track(id: &TrackId) -> Track {
        Track {
            id: id.clone(),
            title: id.id.clone(),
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

    /// Полный `App` с живым mpv (headless, сокет во временном каталоге)
    /// и одним фейковым провайдером.
    async fn app(fail_rate: bool) -> (Arc<App>, tempfile::TempDir) {
        let (app, _provider, dir) = app_full(fail_rate, false).await;
        (app, dir)
    }

    /// Вариант стенда с доступом к типизированному фейку: тесты читают
    /// журнал плейлистных вызовов, не даункастя `dyn Provider`.
    async fn app_full(
        fail_rate: bool,
        fail_playlist: bool,
    ) -> (Arc<App>, Arc<FakeProvider>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::under(dir.path());
        // mpv создаёт IPC-сокет сам, но каталог run/ должен уже быть.
        paths.ensure_dirs().expect("dirs");
        let audio = write_silence_wav(dir.path().join("audio/silence.wav"));
        let mut registry = Registry::new();
        let provider = Arc::new(FakeProvider {
            id: ProviderId::YTMUSIC,
            audio,
            auth: std::sync::Mutex::new(AuthStatus::Ready),
            refresh_auth: std::sync::Mutex::new(AuthStatus::Ready),
            fail_rate: AtomicBool::new(fail_rate),
            fail_playlist: AtomicBool::new(fail_playlist),
            playlist_calls: std::sync::Mutex::new(Vec::new()),
            pages: std::sync::Mutex::new(Vec::new()),
            fail_pages: AtomicBool::new(false),
            home_pages: std::sync::Mutex::new(Vec::new()),
            fail_home: AtomicBool::new(false),
        });
        registry.insert(Arc::clone(&provider) as Arc<dyn Provider>);
        let gate = Arc::new(tokio::sync::Semaphore::new(2));
        let player = Player::new(
            registry.clone(),
            std::path::PathBuf::from("mpv"),
            &paths,
            0.0,
            gate.clone(),
        )
        .await
        .expect("mpv запустился");
        let cache = Arc::new(std::sync::Mutex::new(
            Cache::open(&paths, u64::MAX).expect("cache"),
        ));
        let app = App::new(player, registry, cache, Config::default(), paths, gate);
        (app, provider, dir)
    }

    async fn app_with_soundcloud() -> (Arc<App>, Arc<FakeProvider>, Arc<FakeProvider>, tempfile::TempDir) {
        let (original, youtube, dir) = app_full(false, false).await;
        let soundcloud = Arc::new(FakeProvider {
            id: ProviderId::SOUNDCLOUD,
            audio: youtube.audio.clone(),
            auth: std::sync::Mutex::new(AuthStatus::Ready),
            refresh_auth: std::sync::Mutex::new(AuthStatus::Ready),
            fail_rate: AtomicBool::new(false),
            fail_playlist: AtomicBool::new(false),
            playlist_calls: std::sync::Mutex::new(Vec::new()),
            pages: std::sync::Mutex::new(Vec::new()),
            fail_pages: AtomicBool::new(false),
            home_pages: std::sync::Mutex::new(Vec::new()),
            fail_home: AtomicBool::new(false),
        });
        let mut registry = original.registry.clone();
        registry.insert(soundcloud.clone() as Arc<dyn Provider>);
        let app = App::new(
            original.player.clone(), registry, original.cache.clone(),
            original.config.clone(), original.paths.clone(), original.resolve_gate.clone(),
        );
        (app, youtube, soundcloud, dir)
    }

    #[tokio::test]
    async fn auth_changed_broadcasts_transitions_not_repeated_observations() {
        let (app, _dir) = app(false).await;
        let mut events = app.subscribe();
        let expired = AuthStatus::Expired { hint: "Sign in again".into() };
        for (provider, auth) in [
            ("ytmusic", expired.clone()),
            ("ytmusic", expired.clone()),
            ("soundcloud", expired.clone()),
            ("ytmusic", AuthStatus::Ready),
            ("ytmusic", AuthStatus::Ready),
            ("ytmusic", expired.clone()),
        ] {
            app.emit(Event::AuthChanged { provider: provider.into(), auth });
        }
        let mut received = Vec::new();
        while let Ok(Event::AuthChanged { provider, auth }) = events.try_recv() {
            received.push((provider, auth));
        }
        assert_eq!(received, [
            ("ytmusic".into(), expired.clone()),
            ("soundcloud".into(), expired.clone()),
            ("ytmusic".into(), AuthStatus::Ready),
            ("ytmusic".into(), expired),
        ]);
        app.player.mpv().shutdown().await;
    }

    #[tokio::test]
    async fn auth_error_does_not_broadcast_expired_before_successful_reauth() {
        let (app, fake, _dir) = app_full(false, false).await;
        let expired = AuthStatus::Expired { hint: "Sign in again".into() };
        *fake.auth.lock().expect("auth") = expired;
        *fake.refresh_auth.lock().expect("refresh auth") = AuthStatus::Ready;
        let provider = app.registry.get(ProviderId::YTMUSIC).expect("provider").clone();
        let mut events = app.subscribe();
        let error = ProviderError::Auth {
            provider: ProviderId::YTMUSIC,
            reason: "temporary rejection".into(),
        };

        app.report_auth_after_reauth(&provider, &error).await;

        assert!(matches!(
            events.try_recv().expect("ready event"),
            Event::AuthChanged { provider, auth: AuthStatus::Ready }
                if provider == "ytmusic"
        ));
        assert!(events.try_recv().is_err(), "stale Expired event was broadcast");
        app.player.mpv().shutdown().await;
    }

    #[tokio::test]
    async fn liked_library_remains_accessible_with_soundcloud_focus() {
        let (app, _, _, _dir) = app_with_soundcloud().await;
        for scope in [None, Some("soundcloud"), Some("ytmusic")] {
            let library = app.library(scope).await.expect("library");
            assert_eq!(library.iter().filter(|p| p.id == PlaylistId::new(ProviderId::LOCAL, "liked")).count(), 1);
        }
        assert!(app.library(Some("local")).await.expect("local").is_empty());
        app.player.mpv().shutdown().await;
    }

    #[tokio::test]
    async fn liked_refresh_updates_soundcloud_when_youtube_fails_without_losing_its_cursor() {
        let (app, youtube, soundcloud, _dir) = app_with_soundcloud().await;
        let yt = |id| sample_track(&TrackId::new(ProviderId::YTMUSIC, id));
        let sc = |id| sample_track(&TrackId::new(ProviderId::SOUNDCLOUD, id));
        youtube.set_pages(vec![vec![yt("yt-old")], vec![yt("yt-tail")]]);
        soundcloud.set_pages(vec![vec![sc("sc-old")], vec![sc("sc-old-tail")]]);
        let liked = PlaylistId::new(ProviderId::LOCAL, "liked");
        app.playlist_tracks(&liked, true).await.expect("initial");
        youtube.fail_pages.store(true, Ordering::SeqCst);
        soundcloud.set_pages(vec![vec![sc("sc-new")], vec![sc("sc-tail")]]);
        assert_eq!(app.playlist_tracks(&liked, true).await.expect("partial refresh"),
            [yt("yt-old"), sc("sc-new")]);
        assert_eq!(app.playlist_tracks(&liked, false).await.expect("cached"),
            [yt("yt-old"), sc("sc-new")]);
        youtube.fail_pages.store(false, Ordering::SeqCst);
        let (tail, next) = app.playlist_tracks_page(&liked).await.expect("preserved cursors");
        assert_eq!(tail, [yt("yt-tail"), sc("sc-tail")]);
        assert_eq!(next, None);
        app.player.mpv().shutdown().await;
    }

    fn home_fixture(id: &str, next: Option<&str>) -> tmus_core::model::HomePage {
        tmus_core::model::HomePage {
            shelves: vec![tmus_core::model::CatalogShelf {
                title: "Recommendations".to_owned(),
                subtitle: None,
                items: vec![tmus_core::model::SearchResult::Track(
                    sample_track(&TrackId::new(ProviderId::YTMUSIC, id)),
                )],
            }],
            next: next.map(str::to_owned),
        }
    }

    #[tokio::test]
    async fn liked_virtual_paging_deduplicates_tail_and_keeps_accumulated_snapshot() {
        let (app, provider, _dir) = app_full(false, false).await;
        let track = |id| sample_track(&TrackId::new(ProviderId::YTMUSIC, id));
        provider.set_pages(vec![vec![track("a"), track("b")], vec![track("b"), track("c")]]);
        let playlist = PlaylistId::new(ProviderId::LOCAL, "liked");
        let ids = |tracks: Vec<Track>| tracks.into_iter().map(|t| t.id.id).collect::<Vec<_>>();
        assert_eq!(ids(app.playlist_tracks(&playlist, false).await.expect("first page")), ["a", "b"]);
        let (tail, next) = app.playlist_tracks_page(&playlist).await.expect("next page");
        assert_eq!(ids(tail), ["c"]);
        assert_eq!(next, None);
        assert_eq!(ids(app.playlist_tracks(&playlist, false).await.expect("cached snapshot")),
            ["a", "b", "c"]);
        let (tail, next) = app.playlist_tracks_page(&playlist).await.expect("exhausted page");
        assert_eq!(tail, Vec::new());
        assert_eq!(next, None);
        app.player.mpv().shutdown().await;
    }

    #[tokio::test]
    async fn liked_remote_order_precedes_cached_local_ratings() {
        let (app, provider, _dir) = app_full(false, false).await;
        let track = |id| sample_track(&TrackId::new(ProviderId::YTMUSIC, id));
        let local = sample_track(&TrackId::new(ProviderId::SOUNDCLOUD, "local-only"));
        app.with_cache(|cache| {
            cache.put_tracks(&[track("old"), local.clone()])?;
            cache.set_rating(&track("old").id, Rating::Liked)?;
            cache.set_rating(&local.id, Rating::Liked)
        }).expect("local likes");
        provider.set_pages(vec![
            vec![track("new-youtube"), track("new-music"), track("old")],
            vec![track("old"), track("tail")],
        ]);
        let playlist = PlaylistId::new(ProviderId::LOCAL, "liked");
        let expected = vec![track("new-youtube"), track("new-music"), track("old"), local];
        assert_eq!(app.playlist_tracks(&playlist, true).await.expect("refresh"), expected);
        assert_eq!(app.playlist_tracks(&playlist, false).await.expect("cached"), expected);
        let (tail, next) = app.playlist_tracks_page(&playlist).await.expect("tail");
        assert_eq!(tail, [track("tail")]);
        assert_eq!(next, None);
        let mut complete = expected;
        complete.push(track("tail"));
        assert_eq!(app.playlist_tracks(&playlist, false).await.expect("complete"), complete);
        app.player.mpv().shutdown().await;
    }

    #[tokio::test]
    async fn liked_remote_order_is_shared_by_full_aggregate_and_offline_fallback() {
        let (app, provider, _dir) = app_full(false, false).await;
        let track = |id| sample_track(&TrackId::new(ProviderId::YTMUSIC, id));
        app.with_cache(|cache| {
            cache.put_tracks(&[track("old")])?;
            cache.set_rating(&track("old").id, Rating::Liked)
        }).expect("local like");
        provider.set_pages(vec![vec![track("new"), track("old"), track("new")]]);
        assert_eq!(app.liked(None).await.expect("full aggregate"), [track("new"), track("old")]);
        provider.fail_pages.store(true, Ordering::SeqCst);
        assert_eq!(app.liked(None).await.expect("offline"), [track("old")]);
        let playlist = PlaylistId::new(ProviderId::LOCAL, "liked");
        assert_eq!(app.playlist_tracks(&playlist, false).await.expect("offline page"), [track("old")]);
        app.player.mpv().shutdown().await;
    }

    #[tokio::test]
    async fn liked_remote_order_keeps_youtube_ahead_of_other_providers() {
        let (original, youtube, _dir) = app_full(false, false).await;
        let yt = sample_track(&TrackId::new(ProviderId::YTMUSIC, "new-youtube"));
        let sc = sample_track(&TrackId::new(ProviderId::SOUNDCLOUD, "soundcloud-like"));
        youtube.set_pages(vec![vec![yt.clone()]]);
        let soundcloud = Arc::new(FakeProvider {
            id: ProviderId::SOUNDCLOUD,
            audio: youtube.audio.clone(),
            auth: std::sync::Mutex::new(AuthStatus::Ready),
            refresh_auth: std::sync::Mutex::new(AuthStatus::Ready),
            fail_rate: AtomicBool::new(false),
            fail_playlist: AtomicBool::new(false),
            playlist_calls: std::sync::Mutex::new(Vec::new()),
            pages: std::sync::Mutex::new(vec![vec![sc.clone()]]),
            fail_pages: AtomicBool::new(false),
            home_pages: std::sync::Mutex::new(Vec::new()),
            fail_home: AtomicBool::new(false),
        });
        let mut registry = original.registry.clone();
        registry.insert(soundcloud as Arc<dyn Provider>);
        let app = App::new(
            original.player.clone(), registry, original.cache.clone(),
            original.config.clone(), original.paths.clone(), original.resolve_gate.clone(),
        );
        let playlist = PlaylistId::new(ProviderId::LOCAL, "liked");
        assert_eq!(app.playlist_tracks(&playlist, true).await.expect("mixed page"),
            [yt.clone(), sc.clone()]);
        assert_eq!(app.liked(None).await.expect("mixed full collection"), [yt, sc]);
        app.player.mpv().shutdown().await;
    }

    #[tokio::test]
    async fn liked_explicit_refresh_replaces_snapshot_and_restarts_paging() {
        let (app, provider, _dir) = app_full(false, false).await;
        let track = |id| sample_track(&TrackId::new(ProviderId::YTMUSIC, id));
        for playlist in [
            PlaylistId::new(ProviderId::LOCAL, "liked"),
            PlaylistId::new(ProviderId::YTMUSIC, "LM"),
        ] {
            provider.set_pages(vec![vec![track("old")], vec![track("old-tail")]]);
            assert_eq!(app.playlist_tracks(&playlist, false).await.expect("first page"), [track("old")]);
            app.playlist_tracks_page(&playlist).await.expect("old tail");
            provider.set_pages(vec![vec![track("new")], vec![track("new-tail")]]);
            assert_eq!(app.playlist_tracks(&playlist, false).await.expect("cached"),
                [track("old"), track("old-tail")]);

            let request: tmus_core::protocol::Request = serde_json::from_value(serde_json::json!({
                "id": 1, "cmd": "library_tracks", "playlist": playlist, "refresh": true,
            })).expect("refresh request");
            match app.handle(request.cmd).await.expect("refresh") {
                Payload::Tracks(tracks) => assert_eq!(tracks, [track("new")]),
                other => panic!("unexpected refresh payload: {other:?}"),
            }
            let (tail, next) = app.playlist_tracks_page(&playlist).await.expect("new tail");
            assert_eq!(tail, [track("new-tail")]);
            assert_eq!(next, None);
            assert_eq!(app.playlist_tracks(&playlist, false).await.expect("new snapshot"),
                [track("new"), track("new-tail")]);
        }
        app.player.mpv().shutdown().await;
    }

    #[tokio::test]
    async fn liked_explicit_refresh_failure_preserves_snapshot_and_cursor() {
        let (app, provider, _dir) = app_full(false, false).await;
        let track = |id| sample_track(&TrackId::new(ProviderId::YTMUSIC, id));
        for playlist in [
            PlaylistId::new(ProviderId::LOCAL, "liked"),
            PlaylistId::new(ProviderId::YTMUSIC, "LM"),
        ] {
            provider.set_pages(vec![vec![track("old")], vec![track("old-tail")]]);
            app.playlist_tracks(&playlist, false).await.expect("initial snapshot");
            provider.fail_pages.store(true, Ordering::SeqCst);
            assert!(app.handle(Cmd::LibraryTracks {
                playlist: playlist.clone(), refresh: true,
            }).await.is_err(), "failed refresh must not report success");
            assert_eq!(app.playlist_tracks(&playlist, false).await.expect("retained snapshot"),
                [track("old")]);
            provider.fail_pages.store(false, Ordering::SeqCst);
            let (tail, next) = app.playlist_tracks_page(&playlist).await.expect("retained cursor");
            assert_eq!(tail, [track("old-tail")]);
            assert_eq!(next, None);
        }
        app.player.mpv().shutdown().await;
    }

    #[tokio::test]
    async fn liked_and_home_snapshots_expire_after_remote_rating() {
        let (app, provider, _dir) = app_full(false, false).await;
        let track = |id| sample_track(&TrackId::new(ProviderId::YTMUSIC, id));
        provider.set_pages(vec![vec![track("old")]]);
        *provider.home_pages.lock().expect("home pages") = vec![home_fixture("old", None)];
        let playlist = PlaylistId::new(ProviderId::LOCAL, "liked");
        assert_eq!(app.playlist_tracks(&playlist, false).await.expect("liked"), [track("old")]);
        let old_home = app.home(Some("ytmusic"), false).await.expect("home");
        assert_eq!(old_home.shelves, home_fixture("old", None).shelves);
        provider.set_pages(vec![vec![track("fresh")]]);
        *provider.home_pages.lock().expect("home pages") = vec![home_fixture("fresh", None)];
        app.rate_track(&TrackId::new(ProviderId::YTMUSIC, "old"), Rating::None)
            .await.expect("remote rating");
        assert_eq!(app.playlist_tracks(&playlist, false).await.expect("refreshed liked"), [track("fresh")]);
        let fresh_home = app.home(Some("ytmusic"), false).await.expect("refreshed home");
        assert_eq!(fresh_home.shelves, home_fixture("fresh", None).shelves);
        app.player.mpv().shutdown().await;
    }

    #[tokio::test]
    async fn home_refresh_replaces_cached_cards_and_expires_old_cursor() {
        let (app, provider, _dir) = app_full(false, false).await;
        *provider.home_pages.lock().expect("home pages") =
            vec![home_fixture("old", Some("1")), home_fixture("tail", None)];
        let old = app.home(Some("ytmusic"), false).await.expect("home");
        let cursor = old.next.expect("next cursor");
        *provider.home_pages.lock().expect("home pages") =
            vec![home_fixture("fresh", Some("1")), home_fixture("tail", None)];
        let cached = app.home(Some("ytmusic"), false).await.expect("cached home");
        assert_eq!(cached.shelves, home_fixture("old", None).shelves);
        let fresh = app.home(Some("ytmusic"), true).await.expect("refresh");
        assert_eq!(fresh.shelves, home_fixture("fresh", None).shelves);
        assert!(app.home_more(Some("ytmusic"), &cursor).await.is_err());
        let tail = app.home_more(Some("ytmusic"), fresh.next.as_deref().expect("new cursor"))
            .await.expect("continue fresh feed");
        let ids: Vec<_> = tail.shelves[0].items.iter().map(|item| match item {
            tmus_core::model::SearchResult::Track(track) => track.id.id.as_str(),
            _ => panic!("expected track"),
        }).collect();
        assert_eq!(ids, ["fresh", "tail"]);
        assert_eq!(tail.next, None);
        app.player.mpv().shutdown().await;
    }

    #[tokio::test]
    async fn home_failed_refresh_preserves_cached_feed_and_cursor() {
        let (app, provider, _dir) = app_full(false, false).await;
        *provider.home_pages.lock().expect("home pages") =
            vec![home_fixture("old", Some("1")), home_fixture("tail", None)];
        let old = app.home(None, false).await.expect("home");
        provider.fail_home.store(true, Ordering::SeqCst);
        assert!(app.home(None, true).await.is_err());
        assert_eq!(app.home(None, false).await.expect("cached"), old);
        provider.fail_home.store(false, Ordering::SeqCst);
        let tail = app.home_more(None, old.next.as_deref().expect("cursor"))
            .await.expect("cursor survives failed refresh");
        let ids: Vec<_> = tail.shelves[0].items.iter().map(|item| match item {
            tmus_core::model::SearchResult::Track(track) => track.id.id.as_str(),
            _ => panic!("expected track"),
        }).collect();
        assert_eq!(ids, ["old", "tail"]);
        assert_eq!(tail.next, None);
        app.player.mpv().shutdown().await;
    }

    #[tokio::test]
    async fn home_successful_rating_expires_provider_and_aggregate_recommendations() {
        for scope in [None, Some("ytmusic")] {
            let (app, provider, _dir) = app_full(false, false).await;
            *provider.home_pages.lock().expect("home pages") =
                vec![home_fixture("old", Some("1")), home_fixture("tail", None)];
            let old = app.home(scope, false).await.expect("home");
            *provider.home_pages.lock().expect("home pages") =
                vec![home_fixture("fresh", Some("1")), home_fixture("tail", None)];
            app.rate_track(&TrackId::new(ProviderId::YTMUSIC, "old"), Rating::Liked)
                .await.expect("remote rating");
            assert!(app.home_more(scope, old.next.as_deref().expect("old cursor")).await.is_err());
            let fresh = app.home(scope, false).await.expect("invalidated home");
            assert_eq!(fresh.shelves, home_fixture("fresh", None).shelves);
            assert_ne!(fresh.next, old.next, "invalidated cursors cannot be reused");
            app.player.mpv().shutdown().await;
        }
    }

    #[tokio::test]
    async fn home_failed_or_local_rating_preserves_provider_snapshot() {
        let (app, provider, _dir) = app_full(true, false).await;
        *provider.home_pages.lock().expect("home pages") =
            vec![home_fixture("old", Some("1")), home_fixture("tail", None)];
        let old = app.home(Some("ytmusic"), false).await.expect("home");
        *provider.home_pages.lock().expect("home pages") = vec![home_fixture("fresh", None)];
        assert!(app.rate_track(&TrackId::new(ProviderId::YTMUSIC, "old"), Rating::Liked)
            .await.is_err());
        assert_eq!(app.home(Some("ytmusic"), false).await.expect("cached"), old);
        app.rate_track(&TrackId::new(ProviderId::LOCAL, "local-track"), Rating::Liked)
            .await.expect("local rating");
        assert_eq!(app.home(Some("ytmusic"), false).await.expect("unrelated cached"), old);
        app.player.mpv().shutdown().await;
    }

    /// Успешная оценка: пишется в кэш, вещается событие и видна в
    /// `Cmd::Ratings` — весь путь панели.
    #[tokio::test]
    async fn liked_rating_is_cached_broadcast_and_listed() {
        let (app, _dir) = app(false).await;
        let track = TrackId::new(ProviderId::YTMUSIC, "vid-1");
        let mut events = app.subscribe();

        app.handle(Cmd::Rate { track: track.clone(), rating: Rating::Liked })
            .await
            .expect("rate");

        let event = tokio::time::timeout(std::time::Duration::from_secs(1), events.recv())
            .await
            .expect("событие пришло")
            .expect("шина жива");
        assert!(
            matches!(&event, Event::RatingChanged { track: t, rating: Rating::Liked } if t == &track),
            "неожиданное событие: {event:?}"
        );
        assert_eq!(
            app.with_cache(|c| c.get_rating(&track)).expect("get"),
            Some(Rating::Liked)
        );

        match app.handle(Cmd::Ratings).await.expect("ratings") {
            Payload::Ratings(list) => assert_eq!(list, vec![(track, Rating::Liked)]),
            other => panic!("неожиданный ответ: {other:?}"),
        }
    }

    /// Дизлайк играющего трека скипает его немедленно.
    #[tokio::test]
    async fn disliked_playing_track_is_skipped() {
        let (app, _dir) = app(false).await;
        let first = TrackId::new(ProviderId::YTMUSIC, "vid-1");
        let second = TrackId::new(ProviderId::YTMUSIC, "vid-2");
        app.player
            .with_queue(|q| {
                q.append(sample_track(&first));
                q.append(sample_track(&second));
            })
            .await;
        app.play_known(&first).await.expect("play");
        assert_eq!(
            app.player.state().await.track.map(|t| t.id),
            Some(first.clone()),
            "первый трек должен играть"
        );

        app.handle(Cmd::Rate {
            track: first.clone(),
            rating: Rating::Disliked,
        })
        .await
        .expect("rate");

        // Скип асинхронный (короткий покой перед запуском следующего):
        // ждём смены играющего трека, а не мгновенного состояния.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if app.player.state().await.track.as_ref().map(|t| &t.id) == Some(&second) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "дизлайк играющего трека не скипнул его"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    /// Ошибка провайдера НЕ откатывает локальную оценку: локальная
    /// отметка — источник истины, зеркальная ошибка доходит наружу,
    /// событие RatingChanged уже разослано.
    #[tokio::test]
    async fn provider_error_keeps_local_rating_and_reports() {
        let (app, _dir) = app(true).await;
        let track = TrackId::new(ProviderId::YTMUSIC, "vid-1");
        let mut events = app.subscribe();

        let result = app
            .handle(Cmd::Rate { track: track.clone(), rating: Rating::Disliked })
            .await;
        assert!(result.is_err(), "ошибка зеркала обязана дойти наружу");
        assert_eq!(
            app.with_cache(|c| c.get_rating(&track)).expect("get"),
            Some(Rating::Disliked),
            "локальная оценка обязана пережить сбой провайдера"
        );

        let event = tokio::time::timeout(std::time::Duration::from_secs(1), events.recv())
            .await
            .expect("событие пришло")
            .expect("шина жива");
        assert!(
            matches!(&event, Event::RatingChanged { track: t, rating: Rating::Disliked } if t == &track),
            "событие локальной оценки обязано уйти до зеркала: {event:?}"
        );
    }

    /// Создание по умолчанию (provider: None) — локальный плейлист
    /// приложения: провайдер не вызывается, клиент получает id local:N,
    /// шина — сигнал перечитать список. Явный удалённый по-прежнему
    /// создаёт нативный плейлист.
    #[tokio::test]
    async fn playlist_create_returns_id_and_broadcasts() {
        let (app, provider, _dir) = app_full(false, false).await;
        let mut events = app.subscribe();

        let payload = app
            .handle(Cmd::PlaylistCreate { title: "Chill".into(), provider: None })
            .await
            .expect("create local");
        match payload {
            Payload::PlaylistCreated { playlist } => {
                assert_eq!(playlist.provider, ProviderId::LOCAL);
            }
            other => panic!("неожиданный ответ: {other:?}"),
        }
        assert!(
            provider.calls().is_empty(),
            "локальное создание не обязано трогать провайдера"
        );

        let payload = app
            .handle(Cmd::PlaylistCreate { title: "Native".into(), provider: Some("ytmusic".into()) })
            .await
            .expect("create native");
        match payload {
            Payload::PlaylistCreated { playlist } => {
                assert_eq!(playlist, PlaylistId::new(ProviderId::YTMUSIC, "PLnew"));
            }
            other => panic!("неожиданный ответ: {other:?}"),
        }
        assert_eq!(provider.calls(), vec!["create:Native".to_owned()]);

        // Два мутации — два сигнала.
        for _ in 0..2 {
            let event = tokio::time::timeout(std::time::Duration::from_secs(1), events.recv())
                .await
                .expect("событие пришло")
                .expect("шина жива");
            assert!(matches!(event, Event::PlaylistsChanged));
        }
    }

    /// Add/remove/delete проходят в провайдер с правильными аргументами
    /// и каждый успех сопровождается сигналом.
    #[tokio::test]
    async fn playlist_mutations_reach_provider_and_broadcast() {
        let (app, provider, _dir) = app_full(false, false).await;
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "PL1");
        let track = TrackId::new(ProviderId::YTMUSIC, "vid-1");
        let mut events = app.subscribe();

        app.handle(Cmd::PlaylistAdd { playlist: playlist.clone(), track: track.clone() })
            .await
            .expect("add");
        app.handle(Cmd::PlaylistRemove { playlist: playlist.clone(), track: track.clone() })
            .await
            .expect("remove");
        app.handle(Cmd::PlaylistDelete { playlist: playlist.clone() })
            .await
            .expect("delete");

        assert_eq!(
            provider.calls(),
            vec![
                format!("add:{playlist}:{track}"),
                format!("remove:{playlist}:{track}"),
                format!("delete:{playlist}"),
            ]
        );
        // Ровно три сигнала — по одному на каждую мутацию, без лишних.
        for _ in 0..3 {
            let event = events.try_recv().expect("событие в шине");
            assert!(matches!(event, Event::PlaylistsChanged));
        }
        assert!(events.try_recv().is_err(), "лишних событий быть не должно");
    }

    /// Ошибка нативного создания/удаления доходит наружу как обычная
    /// ошибка команды, вызова-ответа `PlaylistCreated` нет, и сигнал не
    /// разлетается. Локальное создание (provider: None) при этом не
    /// зависит от сети и проходит.
    #[tokio::test]
    async fn playlist_provider_error_yields_err_without_event() {
        let (app, provider, _dir) = app_full(false, true).await;
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "PL1");
        let mut events = app.subscribe();

        assert!(
            app.handle(Cmd::PlaylistCreate { title: "Chill".into(), provider: None })
                .await
                .is_ok(),
            "локальное создание не должно зависеть от сбоя провайдера"
        );
        assert!(
            app.handle(Cmd::PlaylistCreate { title: "Native".into(), provider: Some("ytmusic".into()) })
                .await
                .is_err(),
            "ошибка нативного создания обязана дойти наружу"
        );
        assert!(
            app.handle(Cmd::PlaylistAdd { playlist: playlist.clone(), track: TrackId::new(ProviderId::YTMUSIC, "vid-1") })
                .await
                .is_err()
        );
        assert!(app.handle(Cmd::PlaylistDelete { playlist: playlist.clone() }).await.is_err());

        assert_eq!(
            provider.calls(),
            Vec::<String>::new(),
            "при сбое нативные вызовы не должны числиться успешными"
        );
        // Единственный сигнал — от локального создания.
        let event = events.try_recv().expect("событие в шине");
        assert!(matches!(event, Event::PlaylistsChanged));
        assert!(events.try_recv().is_err(), "лишних событий быть не должно");
    }

    /// Поштучный запуск — новый контекст из одного трека: очередь
    /// старого плейлиста обязана уйти, а не дописаться хвостом.
    #[tokio::test]
    async fn play_track_replaces_queue_with_single_context() {
        let (app, _dir) = app(false).await;
        // Два трека старого контекста — как очередь после плейлиста.
        app.player
            .with_queue(|q| {
                q.append(sample_track(&TrackId::new(ProviderId::YTMUSIC, "old-1")));
                q.append(sample_track(&TrackId::new(ProviderId::YTMUSIC, "old-2")));
            })
            .await;
        let outsider = TrackId::new(ProviderId::YTMUSIC, "vid-out");

        app.handle(Cmd::PlayTrack { track: outsider.clone() }).await.expect("play");

        let state = app.player.state().await;
        assert_eq!(state.queue_len, 1, "очередь обязана замениться одним треком");
        assert_eq!(state.queue_index, Some(0));
        assert_eq!(state.track.map(|t| t.id), Some(outsider));
    }

    /// PlayContext: готовый список становится очередью, старт — с
    /// указанного индекса.
    #[tokio::test]
    async fn play_context_builds_queue_and_starts_at_index() {
        let (app, _dir) = app(false).await;
        let ids: Vec<_> = ["a", "b", "c"]
            .iter()
            .map(|s| TrackId::new(ProviderId::YTMUSIC, *s))
            .collect();

        app.handle(Cmd::PlayContext { tracks: ids.clone(), start: 1 })
            .await
            .expect("context");

        let state = app.player.state().await;
        assert_eq!(state.queue_len, 3);
        assert_eq!(state.queue_index, Some(1));
        assert_eq!(state.track.map(|t| t.id), Some(ids[1].clone()));
    }

    #[tokio::test]
    async fn play_context_with_existing_shuffle_keeps_a_complete_traversal() {
        let (app, _dir) = app(false).await;
        app.handle(Cmd::SetShuffle { shuffle: true }).await.unwrap();
        let ids = ["a", "b", "c", "d"]
            .map(|id| TrackId::new(ProviderId::YTMUSIC, id))
            .to_vec();
        for _ in 0..2 {
            app.handle(Cmd::PlayContext { tracks: ids.clone(), start: 2 }).await.unwrap();
            let state = app.player.state().await;
            assert_eq!(state.queue_index, Some(2));
            assert_eq!(state.track.unwrap().id, ids[2]);
            let (order, remaining) = app.player.with_queue(|q| {
                (q.playback_order().to_vec(), q.positions_remaining())
            }).await;
            assert_eq!(remaining, 3);
            assert_eq!(order[0], 2);
            let mut sorted = order;
            sorted.sort_unstable();
            assert_eq!(sorted, [0, 1, 2, 3]);
        }
    }

    /// QueueGoto после PlayContext двигает курсор, не трогая очередь.
    #[tokio::test]
    async fn queue_goto_after_play_context_moves_cursor_only() {
        let (app, _dir) = app(false).await;
        let ids: Vec<_> = ["a", "b", "c"]
            .iter()
            .map(|s| TrackId::new(ProviderId::YTMUSIC, *s))
            .collect();
        app.handle(Cmd::PlayContext { tracks: ids, start: 0 }).await.expect("context");

        app.handle(Cmd::QueueGoto { index: 2 }).await.expect("goto");

        let state = app.player.state().await;
        assert_eq!(state.queue_len, 3, "goto не должен менять размер очереди");
        assert_eq!(state.queue_index, Some(2));
        assert_eq!(state.track.map(|t| t.id), Some(TrackId::new(ProviderId::YTMUSIC, "c")));
    }

    #[tokio::test]
    async fn queue_goto_keeps_selected_duplicate_occurrence() {
        let (app, _dir) = app(false).await;
        let ids = ["a", "b", "a", "c"]
            .map(|id| TrackId::new(ProviderId::YTMUSIC, id))
            .to_vec();
        app.handle(Cmd::PlayContext { tracks: ids.clone(), start: 0 }).await.unwrap();
        app.handle(Cmd::QueueGoto { index: 2 }).await.unwrap();
        let state = app.player.state().await;
        assert_eq!(state.queue_index, Some(2));
        assert_eq!(state.track.unwrap().id, ids[2]);
        assert_eq!(
            app.player.with_queue(|q| q.peek_next().unwrap().id.clone()).await,
            ids[3],
        );
    }

    #[tokio::test]
    async fn queue_shuffle_change_invalidates_snapshot_and_preserves_indices() {
        let (app, _dir) = app(false).await;
        app.handle(Cmd::QueueAppend {
            tracks: ["a", "b", "c"].map(|id| TrackId::new(ProviderId::YTMUSIC, id)).to_vec(),
        }).await.unwrap();
        app.player.with_queue(|q| q.goto(1)).await;
        let mut events = app.subscribe();
        app.handle(Cmd::SetShuffle { shuffle: true }).await.unwrap();
        assert!(matches!(
            events.try_recv().unwrap(),
            Event::QueueChanged { len: 3, index: Some(1) },
        ));
        let Payload::Queue(view) = app.handle(Cmd::Queue).await.unwrap() else {
            panic!("expected queue");
        };
        let wire = serde_json::to_value(&view).unwrap();
        let order: Vec<usize> = serde_json::from_value(wire["order"].clone()).unwrap();
        assert_eq!(order[0], 1);
        assert_eq!(view.index, Some(1));
        assert_eq!(view.tracks.iter().map(|t| t.id.id.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        let mut traversed = vec![app.player.with_queue(|q| q.current_index().unwrap()).await];
        while let Some(index) = app.player.with_queue(|q| {
            q.next()?;
            q.current_index()
        }).await {
            traversed.push(index);
        }
        assert_eq!(traversed, order);
        app.handle(Cmd::SetShuffle { shuffle: false }).await.unwrap();
        let Payload::Queue(view) = app.handle(Cmd::Queue).await.unwrap() else {
            panic!("expected queue");
        };
        assert!(serde_json::to_value(view).unwrap().get("order").is_none());
    }

    /// Пустой контекст — ошибка команды, очередь не трогается.
    #[tokio::test]
    async fn play_context_with_empty_list_is_err() {
        let (app, _dir) = app(false).await;
        assert!(
            app.handle(Cmd::PlayContext { tracks: Vec::new(), start: 0 })
                .await
                .is_err()
        );
    }

    /// Страница из `n` треков с последовательными id "v0".."v{n-1}".
    fn page_of(base: usize, n: usize) -> Vec<Track> {
        (base..base + n)
            .map(|i| sample_track(&TrackId::new(ProviderId::YTMUSIC, format!("v{i}"))))
            .collect()
    }

    /// Полное чтение после протухания берёт первую страницу, а курсор
    /// остаётся на токене следующей страницы: хвост плейлиста догружается
    /// лениво через `playlist_tracks_page` до исчерпания.
    #[tokio::test]
    async fn stale_playlist_tracks_reads_first_page_and_keeps_cursor() {
        let (app, provider, _dir) = app_full(false, false).await;
        provider.set_pages((0..3).map(|i| page_of(i, 1)).collect());
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "LM");

        let out = app.playlist_tracks(&playlist, false).await.expect("first page");
        assert_eq!(out.len(), 1, "начальное чтение обязано взять первую страницу");
        assert_eq!(
            app.with_cache(|c| c.playlist_tracks(&playlist)).expect("cached").len(),
            1
        );
        assert_eq!(
            app.with_cache(|c| c.playlist_continuation(playlist.provider.as_str(), &playlist))
                .expect("cursor"),
            Some("1".to_owned()),
            "токен после первой страницы обязан сохраниться"
        );

        // Догрузка добирает хвост: позиции продолжаются, затем
        // исчерпание даёт None.
        let (second, next) = app
            .playlist_tracks_page(&playlist)
            .await
            .expect("page 1");
        assert_eq!(second.len(), 1);
        assert_eq!(next, Some("2".to_owned()));

        let (third, next) = app
            .playlist_tracks_page(&playlist)
            .await
            .expect("page 2");
        assert_eq!(third.len(), 1);
        assert_eq!(next, None);

        let cached = app
            .with_cache(|c| c.playlist_tracks(&playlist))
            .expect("cached");
        assert_eq!(cached.len(), 3);
        assert_eq!(cached[2].id.id, "v2", "догруженная страница встала в конец");
        assert_eq!(
            app.with_cache(|c| c.playlist_continuation(playlist.provider.as_str(), &playlist))
                .expect("cursor"),
            None,
            "после исчерпания курсор обязан быть стёрт"
        );
    }

    /// A selected track beyond the fresh first page must be fetched by stable ID.
    #[tokio::test]
    async fn play_playlist_fetches_pages_until_requested_track_found() {
        let (app, provider, _dir) = app_full(false, false).await;
        provider.set_pages((0..11).map(|i| page_of(i, 1)).collect());
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "LM");

        // Opening a playlist reads one page; playback fetches through the selected ID.
        let slice = app.playlist_tracks(&playlist, false).await.expect("first page");
        assert_eq!(slice.len(), 1, "fresh playlist read is limited to the first page");

        app.handle(Cmd::PlayPlaylist {
            playlist: playlist.clone(),
            track: Some(TrackId::new(ProviderId::YTMUSIC, "v10")),
        })
        .await
        .expect("play v10");

        let state = app.player.state().await;
        assert_eq!(
            state.track.map(|t| t.id),
            Some(TrackId::new(ProviderId::YTMUSIC, "v10")),
            "играет выбранный трек одиннадцатой страницы, а не хвост батча"
        );
        assert_eq!(state.queue_len, 11, "догруженный хвост обязан попасть в очередь");
        assert_eq!(state.queue_index, Some(10));
    }

    /// Запрошенный id исчез из состава (или его не было) — честная
    /// ошибка, а не тихий сдвиг на другой трек; старая очередь при этом
    /// не трогается.
    #[tokio::test]
    async fn play_playlist_rejects_missing_track_and_keeps_queue() {
        let (app, provider, _dir) = app_full(false, false).await;
        provider.set_pages((0..3).map(|i| page_of(i, 1)).collect());
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "LM");

        // Заранее наполняем очередь, чтобы убедиться: провал не мутирует её.
        app.handle(Cmd::PlayPlaylist { playlist: playlist.clone(), track: None })
            .await
            .expect("play whole playlist");
        let before = app.player.state().await;

        let err = app
            .handle(Cmd::PlayPlaylist {
                playlist: playlist.clone(),
                track: Some(TrackId::new(ProviderId::YTMUSIC, "v99")),
            })
            .await
            .expect_err("трека нет в плейлисте — отказ");
        assert!(
            err.to_string().contains("не входит в плейлист"),
            "неожиданная ошибка: {err}"
        );
        let after = app.player.state().await;
        assert_eq!(after.queue_len, before.queue_len, "очередь обязана остаться прежней");
        assert_eq!(after.track.as_ref().map(|t| &t.id), before.track.as_ref().map(|t| &t.id), "играющий трек не обязан меняться");
    }

    /// Одностраничный плейлист при первом чтении сразу фиксирует «дочитано»: курсор None.
    #[tokio::test]
    async fn full_read_to_exhaustion_clears_cursor() {
        let (app, provider, _dir) = app_full(false, false).await;
        provider.set_pages(vec![page_of(0, 3)]);
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "PL1");

        let out = app.playlist_tracks(&playlist, false).await.expect("full read");
        assert_eq!(out.len(), 3);
        assert_eq!(
            app.with_cache(|c| c.playlist_continuation(playlist.provider.as_str(), &playlist))
                .expect("cursor"),
            None,
            "исчерпанный плейлист обязан быть помечен дочитанным"
        );
    }

    /// LibraryTracksPage без курсора — пустая страница (панель
    /// прекратит догрузку).
    #[tokio::test]
    async fn library_tracks_page_without_cursor_is_empty() {
        let (app, _provider, _dir) = app_full(false, false).await;
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "PL1");
        match app.handle(Cmd::LibraryTracksPage { playlist }).await.expect("page") {
            Payload::TracksPage { tracks, next } => {
                assert!(tracks.is_empty());
                assert_eq!(next, None);
            }
            other => panic!("неожиданный ответ: {other:?}"),
        }
    }

    /// Полный путь догрузки через IPC: первая страница берётся `LibraryTracks`,
    /// последующие аппендятся с продолжающимися позициями, курсор движется,
    /// исчерпание даёт пустую страницу.
    #[tokio::test]
    async fn library_tracks_page_appends_and_advances_cursor() {
        let (app, provider, _dir) = app_full(false, false).await;
        // 3 страницы: начальное чтение берёт первую, дальше — две догрузки.
        provider.set_pages((0..3).map(|i| page_of(i, 1)).collect());
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "LM");

        app.handle(Cmd::LibraryTracks { playlist: playlist.clone(), refresh: false })
            .await
            .expect("first page");

        let payload = app
            .handle(Cmd::LibraryTracksPage { playlist: playlist.clone() })
            .await
            .expect("page");
        match payload {
            Payload::TracksPage { tracks, next } => {
                assert_eq!(tracks.len(), 1);
                assert_eq!(tracks[0].id.id, "v1");
                assert_eq!(next, Some("2".to_owned()));
            }
            other => panic!("неожиданный ответ: {other:?}"),
        }
        let payload = app
            .handle(Cmd::LibraryTracksPage { playlist: playlist.clone() })
            .await
            .expect("page");
        match payload {
            Payload::TracksPage { tracks, next } => {
                assert_eq!(tracks[0].id.id, "v2");
                assert_eq!(next, None);
            }
            other => panic!("неожиданный ответ: {other:?}"),
        }

        let cached = app
            .with_cache(|c| c.playlist_tracks(&playlist))
            .expect("cached");
        assert_eq!(cached.len(), 3, "догруженные страницы обязаны попасть в кэш");
        let ids: Vec<_> = cached.iter().map(|t| t.id.id.clone()).collect();
        let expected: Vec<_> = (0..3).map(|i| format!("v{i}")).collect();
        assert_eq!(ids, expected, "позиции страниц обязаны продолжиться по порядку");

        // Повторный вызов после исчерпания — пусто, без похода в сеть.
        let payload = app
            .handle(Cmd::LibraryTracksPage { playlist })
            .await
            .expect("page");
        match payload {
            Payload::TracksPage { tracks, next } => {
                assert!(tracks.is_empty());
                assert_eq!(next, None);
            }
            other => panic!("неожиданный ответ: {other:?}"),
        }
    }

    /// forget_playlist_sync затирает курсор вместе со строкой sync:
    /// после него догрузка обязана считаться «дочитанной» (пусто, None).
    #[tokio::test]
    async fn forget_playlist_sync_clears_cursor() {
        let (app, provider, _dir) = app_full(false, false).await;
        provider.set_pages((0..11).map(|i| page_of(i, 1)).collect());
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "LM");
        app.playlist_tracks(&playlist, false).await.expect("full read");
        assert!(
            app.with_cache(|c| c.playlist_continuation(playlist.provider.as_str(), &playlist))
                .expect("cursor")
                .is_some(),
            "перед forget курсор обязан существовать"
        );

        app.with_cache(|c| c.forget_playlist_sync(&playlist))
            .expect("forget");

        assert_eq!(
            app.with_cache(|c| c.playlist_continuation(playlist.provider.as_str(), &playlist))
                .expect("cursor"),
            None,
            "курсор обязан сброситься вместе со строкой sync"
        );
        let (tracks, next) = app
            .playlist_tracks_page(&playlist)
            .await
            .expect("page");
        assert!(tracks.is_empty());
        assert_eq!(next, None);
    }

    /// Очередь из плейлиста догружает следующую страницу при подходе к хвосту
    /// и при `Cmd::Next` на последнем треке, а после исчерпания останавливается.
    #[tokio::test]
    async fn play_playlist_refills_next_page_at_tail_and_on_next() {
        let (app, provider, _dir) = app_full(false, false).await;
        provider.set_pages(vec![page_of(0, 2), page_of(2, 2), page_of(4, 2)]);
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "PLrefill");

        app.handle(Cmd::PlayPlaylist { playlist: playlist.clone(), track: None })
            .await
            .expect("play playlist");
        assert_eq!(app.player.state().await.queue_len, 2);

        // remaining == 1 <= PLAYLIST_REFILL_AHEAD: фоновый refill подтянет page 2.
        let notified = app.playlist_refill_done.notified();
        app.maybe_refill_playlist().await;
        tokio::time::timeout(std::time::Duration::from_secs(5), notified)
            .await
            .expect("background refill completed");

        let queue = match app.handle(Cmd::Queue).await.expect("queue") {
            Payload::Queue(q) => q,
            other => panic!("неожиданный ответ: {other:?}"),
        };
        let ids: Vec<_> = queue.tracks.iter().map(|t| t.id.id.as_str()).collect();
        assert_eq!(ids, vec!["v0", "v1", "v2", "v3"]);

        // Переходим на последний загруженный трек и жмём Next: синхронная догрузка
        // подтягивает page 3 и переходит на v4 вместо остановки.
        app.handle(Cmd::QueueGoto { index: 3 }).await.expect("goto 3");
        app.handle(Cmd::Next).await.expect("next loads page 3");
        let state = app.player.state().await;
        assert_eq!(state.queue_len, 6);
        assert_eq!(state.queue_index, Some(4));
        assert_eq!(state.track.as_ref().map(|t| t.id.id.as_str()), Some("v4"));
    }

    /// Если UI уже пролистал страницу плейлиста в кэш (`LibraryTracksPage`),
    /// догрузка очереди забирает её из кэша и не перескакивает через неё.
    #[tokio::test]
    async fn play_playlist_refill_uses_cached_pages_before_fetching_next() {
        let (app, provider, _dir) = app_full(false, false).await;
        provider.set_pages(vec![page_of(0, 2), page_of(2, 2), page_of(4, 2)]);
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "PLcache");

        app.handle(Cmd::PlayPlaylist { playlist: playlist.clone(), track: None })
            .await
            .expect("play playlist");
        // Имитируем прокрутку плейлиста в GUI: страница 2 уже попала в SQLite,
        // а курсор провайдера сдвинулся к странице 3.
        app.handle(Cmd::LibraryTracksPage { playlist: playlist.clone() })
            .await
            .expect("ui page 2");

        app.handle(Cmd::QueueGoto { index: 1 }).await.expect("goto last of page 1");
        app.handle(Cmd::Next).await.expect("next picks cached page 2");
        let queue = match app.handle(Cmd::Queue).await.expect("queue") {
            Payload::Queue(q) => q,
            other => panic!("неожиданный ответ: {other:?}"),
        };
        let ids: Vec<_> = queue.tracks.iter().map(|t| t.id.id.as_str()).collect();
        assert_eq!(ids, vec!["v0", "v1", "v2", "v3"]);
        assert_eq!(queue.index, Some(2));

        // Дойдя до конца кэшированной страницы 2, следующий Next подтягивает page 3 из сети.
        app.handle(Cmd::QueueGoto { index: 3 }).await.expect("goto last of page 2");
        app.handle(Cmd::Next).await.expect("next fetches page 3");
        let queue = match app.handle(Cmd::Queue).await.expect("queue") {
            Payload::Queue(q) => q,
            other => panic!("неожиданный ответ: {other:?}"),
        };
        let ids: Vec<_> = queue.tracks.iter().map(|t| t.id.id.as_str()).collect();
        assert_eq!(ids, vec!["v0", "v1", "v2", "v3", "v4", "v5"]);
        assert_eq!(queue.index, Some(4));
    }

    /// Пустая нетерминальная страница провайдера пропускается до первой непустой.
    #[tokio::test]
    async fn play_playlist_refill_skips_empty_nonterminal_page() {
        let (app, provider, _dir) = app_full(false, false).await;
        provider.set_pages(vec![page_of(0, 1), Vec::new(), page_of(1, 1)]);
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "PLempty");

        app.handle(Cmd::PlayPlaylist { playlist, track: None })
            .await
            .expect("play playlist");
        assert_eq!(app.player.state().await.queue_len, 1);

        app.handle(Cmd::Next).await.expect("next skips empty page");
        let state = app.player.state().await;
        assert_eq!(state.queue_len, 2);
        assert_eq!(state.queue_index, Some(1));
        assert_eq!(state.track.as_ref().map(|t| t.id.id.as_str()), Some("v1"));
    }

    /// Смена контекста (`PlayTrack` / `QueueClear`) отменяет сессию догрузки плейлиста.
    #[tokio::test]
    async fn play_playlist_refill_cancelled_on_context_switch() {
        let (app, provider, _dir) = app_full(false, false).await;
        provider.set_pages(vec![page_of(0, 2), page_of(2, 2)]);
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "PLcancel");

        app.handle(Cmd::PlayPlaylist { playlist, track: None })
            .await
            .expect("play playlist");
        assert!(app.active_playlist_queue().await.is_some());

        app.handle(Cmd::PlayTrack { track: TrackId::new(ProviderId::YTMUSIC, "solo") })
            .await
            .expect("play track");
        assert!(app.active_playlist_queue().await.is_none());

        app.refill_playlist_now().await;
        assert_eq!(app.player.state().await.queue_len, 1);
    }

    /// В состоянии `Stopped` (после рестарта из `queue.json` до нажатия Play)
    /// фоновый вахтёр не ходит в сеть за хвостом плейлиста.
    #[tokio::test]
    async fn maybe_refill_playlist_skips_when_stopped() {
        let (app, provider, _dir) = app_full(false, false).await;
        provider.set_pages(vec![page_of(0, 1), page_of(1, 1)]);
        let playlist = PlaylistId::new(ProviderId::YTMUSIC, "PLstopped");

        let first = app.playlist_tracks(&playlist, false).await.expect("first page");
        app.player.with_queue(|q| q.replace(first, 0)).await;
        app.set_playlist_queue(playlist).await;

        assert_eq!(app.player.state().await.status, PlaybackStatus::Stopped);
        app.maybe_refill_playlist().await;
        tokio::task::yield_now().await;
        assert_eq!(app.player.state().await.queue_len, 1);
    }

    #[tokio::test]
    async fn artist_caches_profile_hydrates_tracks_and_paginates_deduped() {
        let (app, provider, _dir) = app_full(false, false).await;
        // Page 0: v0, v1; Page 1: v1 (dup), v2 (new)
        provider.set_pages(vec![page_of(0, 2), page_of(1, 2)]);
        let aid = tmus_core::model::ArtistId::new(ProviderId::YTMUSIC, "UCT5FQ");

        let first = match app
            .handle(Cmd::Artist { artist: aid.clone(), refresh: false })
            .await
            .expect("artist")
        {
            Payload::Artist(p) => p,
            other => panic!("expected Artist, got {other:?}"),
        };
        assert_eq!(first.top_tracks.len(), 2);
        assert!(first.tracks_next.is_some());
        // top_tracks hydrated into SQLite immediately
        assert!(app
            .with_cache(|c| c.track(&TrackId::new(ProviderId::YTMUSIC, "v0")))
            .expect("db")
            .is_some());

        // Second call within TTL hits cache without calling provider again
        let _cached = app
            .handle(Cmd::Artist { artist: aid.clone(), refresh: false })
            .await
            .expect("cached artist");
        assert_eq!(
            provider.calls().iter().filter(|c| c.starts_with("artist:")).count(),
            1
        );

        // ArtistTracksMore deduplicates v1 and returns only v2, then exhausts cursor
        let (more, next) = match app
            .handle(Cmd::ArtistTracksMore { artist: aid.clone() })
            .await
            .expect("artist tracks more")
        {
            Payload::TracksPage { tracks, next } => (tracks, next),
            other => panic!("expected TracksPage, got {other:?}"),
        };
        assert_eq!(more.iter().map(|t| t.id.id.as_str()).collect::<Vec<_>>(), vec!["v2"]);
        assert_eq!(next, None);

        // Explicit refresh bypasses TTL
        let _refreshed = app
            .handle(Cmd::Artist { artist: aid, refresh: true })
            .await
            .expect("refresh artist");
        assert_eq!(
            provider.calls().iter().filter(|c| c.starts_with("artist:")).count(),
            2
        );
    }

    #[tokio::test]
    async fn artist_resolve_uses_cached_artist_id_or_falls_back_to_search() {
        let (app, provider, _dir) = app_full(false, false).await;
        let tid = TrackId::new(ProviderId::YTMUSIC, "t_with_id");
        let mut t = sample_track(&tid);
        t.artists = vec!["daryana".into()];
        t.artist_id = Some("UCT5FQ".into());
        app.with_cache(|c| c.put_tracks(std::slice::from_ref(&t)))
            .expect("cache track");

        // Cache hit: zero network calls
        let resolved = match app
            .handle(Cmd::ArtistResolve {
                track: Some(tid),
                name: None,
                provider: None,
            })
            .await
            .expect("resolve cached")
        {
            Payload::ArtistResolved(r) => r.artist,
            other => panic!("expected ArtistResolved, got {other:?}"),
        };
        assert_eq!(resolved.id.id, "UCT5FQ");
        assert_eq!(resolved.name, "daryana");
        assert!(provider.calls().is_empty());

        // Fallback by name when track lacks artist_id
        let legacy_id = TrackId::new(ProviderId::YTMUSIC, "t_legacy");
        let mut legacy = sample_track(&legacy_id);
        legacy.artists = vec!["daryana".into()];
        app.with_cache(|c| c.put_tracks(std::slice::from_ref(&legacy)))
            .expect("cache legacy");
        let fallback = match app
            .handle(Cmd::ArtistResolve {
                track: Some(legacy_id),
                name: None,
                provider: None,
            })
            .await
            .expect("resolve fallback")
        {
            Payload::ArtistResolved(r) => r.artist,
            other => panic!("expected ArtistResolved, got {other:?}"),
        };
        assert_eq!(fallback.id.id, "UCexact");
        assert_eq!(fallback.name, "daryana");
    }

    #[tokio::test]
    async fn search_multi_combines_kinds_in_order() {
        let (app, _provider, _dir) = app_full(false, false).await;
        let results = match app
            .handle(Cmd::SearchMulti {
                query: "daryana".into(),
                kinds: vec![
                    tmus_core::model::SearchKind::Tracks,
                    tmus_core::model::SearchKind::Artists,
                ],
                provider: None,
            })
            .await
            .expect("search multi")
        {
            Payload::Results(r) => r,
            other => panic!("expected Results, got {other:?}"),
        };
        assert_eq!(results.len(), 2);
        assert!(matches!(results[0], tmus_core::model::SearchResult::Track(_)));
        assert!(matches!(results[1], tmus_core::model::SearchResult::Artist { .. }));
    }

    #[tokio::test]
    async fn queue_power_ops_insert_next_remove_move_and_save() {
        let (app, _provider, _dir) = app_full(false, false).await;
        let ids = vec![
            TrackId::new(ProviderId::YTMUSIC, "q0"),
            TrackId::new(ProviderId::YTMUSIC, "q1"),
        ];
        app.handle(Cmd::PlayContext { tracks: ids, start: 0 })
            .await
            .expect("play context");
        app.handle(Cmd::QueueInsertNext {
            tracks: vec![TrackId::new(ProviderId::YTMUSIC, "q_next")],
        })
        .await
        .expect("insert next");
        let q = match app.handle(Cmd::Queue).await.expect("queue") {
            Payload::Queue(q) => q,
            other => panic!("expected queue, got {other:?}"),
        };
        assert_eq!(
            q.tracks.iter().map(|t| t.id.id.as_str()).collect::<Vec<_>>(),
            vec!["q0", "q_next", "q1"]
        );

        app.handle(Cmd::QueueMove { from: 2, to: 1 })
            .await
            .expect("move");
        app.handle(Cmd::QueueRemove { index: 2 })
            .await
            .expect("remove");
        let saved = match app
            .handle(Cmd::QueueSave { title: "Saved Mix".into() })
            .await
            .expect("save")
        {
            Payload::PlaylistCreated { playlist } => playlist,
            other => panic!("expected PlaylistCreated, got {other:?}"),
        };
        assert_eq!(saved.provider, ProviderId::LOCAL);
        let saved_tracks = app
            .with_cache(|c| c.local_playlist_tracks(&saved))
            .expect("local playlist");
        assert_eq!(saved_tracks.len(), 2);
    }

    #[test]
    fn artist_ranking_puts_exact_matches_first_across_providers() {
        let mut items = vec![
            tmus_core::model::SearchResult::Artist {
                provider: ProviderId::YTMUSIC,
                id: "UCother".into(),
                name: "Danya Milohin".into(),
                art_url: None,
                subtitle: None,
                page_url: None,
            },
            tmus_core::model::SearchResult::Artist {
                provider: ProviderId::SOUNDCLOUD,
                id: "1464335983".into(),
                name: "daryana".into(),
                art_url: None,
                subtitle: None,
                page_url: None,
            },
            tmus_core::model::SearchResult::Artist {
                provider: ProviderId::YTMUSIC,
                id: "UCT5FQ".into(),
                name: "daryana".into(),
                art_url: None,
                subtitle: None,
                page_url: None,
            },
        ];
        crate::catalog::rank_artists_in_results("daryana", &mut items);
        let ids: Vec<&str> = items
            .iter()
            .filter_map(|r| match r {
                tmus_core::model::SearchResult::Artist { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(ids, vec!["UCT5FQ", "1464335983", "UCother"]);
    }
}
