//! Discord Rich Presence.
//!
//! Требование хозяина буквально: «RPC для всех библиотек». Поэтому
//! здесь нет ни одного упоминания провайдера — только абстрактный
//! [`Track`]. Что показать в профиле — решает то, что вернул
//! провайдер, а не имя сервиса.
//!
//! Крейт `discord-rich-presence` синхронный, а Discord может не
//! ответить вовсе. Весь его ввод-вывод вынесен в выделенный поток:
//! блокировать рантайм tokio нельзя, иначе вместе с Discord встал бы
//! и плеер.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context as _;
use discord_rich_presence::{activity, DiscordIpc, DiscordIpcClient};
use tmus_core::model::{PlaybackStatus, Track, TrackId};
use tmus_core::protocol::{Cmd, Event, Payload};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;

/// Имя переменной окружения с Application ID. Его надо завести руками
/// в Discord Developer Portal (discord.com/developers/applications):
/// вымышленный ID показывал бы в профиле человека чужое приложение.
const APP_ID_ENV: &str = "TMUS_DISCORD_APP_ID";

/// У Discord жёсткий rate limit на обновления presence: частые записи
/// он молча отбрасывает. Обновляемся не чаще раза в 15 с.
const MIN_UPDATE_INTERVAL: Duration = Duration::from_secs(15);

/// Начальная пауза перед переподключением. Растёт до максимума:
/// Discord может быть выключен сутками, и сыпать ошибками в журнал
/// на каждой попытке нельзя.
const RECONNECT_MIN: Duration = Duration::from_secs(5);
const RECONNECT_MAX: Duration = Duration::from_secs(60);

/// Снимок presence, готовый к отправке. Чистые данные — без клиента,
/// чтобы таймстампы и отсутствие пустых полей проверялись тестами.
#[derive(Clone)]
struct PresenceData {
    details: String,
    state: Option<String>,
    large_image: Option<String>,
    large_text: Option<String>,
    /// Миллисекунды с эпохи Unix — формат Discord API (i64).
    start_ms: Option<i64>,
    end_ms: Option<i64>,
}

/// Presence для играющего трека: `start` сдвинут на текущую позицию,
/// `end` = `start` + длительность — Discord сам рисует прогресс.
fn presence_for(
    track: &Track,
    position: Duration,
    duration: Option<Duration>,
    now_ms: i64,
) -> PresenceData {
    let start = now_ms - position.as_millis() as i64;
    PresenceData {
        details: track.title.clone(),
        // Пустой `state` Discord показывает как пустую строку в
        // профиле, поэтому поля просто нет.
        state: {
            let artists = track.artist_line();
            (!artists.is_empty()).then_some(artists)
        },
        large_image: track.art_url.clone(),
        large_text: track.album.clone(),
        start_ms: Some(start),
        end_ms: duration.map(|d| start + d.as_millis() as i64),
    }
}

/// Гейт частоты обновлений. Второе обновление в пределах интервала
/// отбрасывается, кроме смены трека: человек переключил трек — это
/// стоит мгновенного обновления, даже если предыдущее было секунду
/// назад.
#[derive(Default)]
struct UpdateGate {
    last_track: Option<String>,
    last_at: Option<Instant>,
}

impl UpdateGate {
    fn allows(&mut self, track_id: Option<&TrackId>, now: Instant) -> bool {
        let key = track_id.map(|t| t.to_string());
        let track_changed = key != self.last_track;
        let enough_time = self
            .last_at
            .is_none_or(|at| now.duration_since(at) >= MIN_UPDATE_INTERVAL);
        if track_changed || enough_time {
            self.last_track = key;
            self.last_at = Some(now);
            true
        } else {
            false
        }
    }

    /// Пауза/стоп сбрасывает гейт: вернуться к игре того же трека
    /// нужно успеть без пятнадцатисекундной тишины в профиле.
    fn reset(&mut self) {
        self.last_at = None;
    }
}

/// Задание для потока с Discord-клиентом.
#[derive(Clone)]
enum Op {
    Set(PresenceData),
    Clear,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// Полный цикл подсистемы.
pub async fn run(app: Arc<crate::app::App>) -> anyhow::Result<()> {
    // Конфиг важнее окружения: у systemd-юнита своё окружение, и
    // держать id в `Environment=` неудобнее, чем в `config.toml`.
    // Переменная остаётся для случая, когда id не хочется класть в файл.
    let app_id = match app.config().discord_app_id.clone() {
        Some(id) if !id.trim().is_empty() => id,
        _ => std::env::var(APP_ID_ENV).with_context(|| {
            format!(
                "Application ID не задан: создайте приложение в Discord Developer Portal и \
                 укажите его как `discord_app_id` в ~/.config/tmus/config.toml либо через \
                 переменную {APP_ID_ENV}. Чужой ID показывал бы в профиле чужое приложение"
            )
        })?,
    };

    // `watch::channel` хранит только последнее актуальное состояние:
    // при выключенном Discord память не растёт, а при переподключении
    // уходит один свежий presence вместо шторма устаревших.
    let (tx, rx) = watch::channel(Op::Clear);
    std::thread::Builder::new()
        .name("tmus-discord".to_owned())
        .spawn(move || ipc_loop(app_id, rx))?;

    let mut events = app.subscribe();
    let mut gate = UpdateGate::default();
    let mut cleared = true;
    loop {
        let st = match events.recv().await {
            Ok(Event::StateChanged { state }) => state,
            Ok(Event::TrackChanged { .. }) => match app.handle(Cmd::State).await {
                Ok(Payload::State(st)) => st,
                _ => continue,
            },
            Ok(_) => continue,
            Err(RecvError::Lagged(skipped)) => {
                tracing::debug!(skipped, "Discord RPC пропустил события, догоняю снимком");
                match app.handle(Cmd::State).await {
                    Ok(Payload::State(st)) => st,
                    _ => continue,
                }
            }
            Err(RecvError::Closed) => break,
        };
        let Some(track) = st.track else {
            gate.reset();
            if !cleared {
                cleared = true;
                let _ = tx.send(Op::Clear);
            }
            continue;
        };
        if st.status != PlaybackStatus::Playing {
            gate.reset();
            if !cleared {
                cleared = true;
                let _ = tx.send(Op::Clear);
            }
            continue;
        }
        if !gate.allows(Some(&track.id), Instant::now()) {
            continue;
        }
        cleared = false;
        let position = st.position.unwrap_or_default();
        let _ = tx.send(Op::Set(presence_for(&track, position, st.duration, now_ms())));
    }
    Ok(())
}

/// Владеет клиентом и переподключается молча. Живёт в отдельном
/// потоке, поэтому синхронный сон и `watch::Receiver` здесь законны.
fn ipc_loop(app_id: String, mut rx: watch::Receiver<Op>) {
    let mut backoff = RECONNECT_MIN;
    let mut client: Option<DiscordIpcClient> = None;
    loop {
        if client.is_none() {
            if !rx.has_changed().unwrap_or(false) && matches!(*rx.borrow(), Op::Clear) {
                if !wait_watch_change(&mut rx) {
                    return;
                }
            }
            match connect(&app_id) {
                Ok(c) => {
                    client = Some(c);
                    backoff = RECONNECT_MIN;
                }
                Err(e) => {
                    tracing::debug!(
                        "Discord RPC недоступен, повтор через {backoff:?}: {e}"
                    );
                    std::thread::sleep(backoff);
                    backoff = (backoff * 2).min(RECONNECT_MAX);
                    continue;
                }
            }
        }
        let op = rx.borrow_and_update().clone();
        let Some(c) = client.as_mut() else {
            continue;
        };
        let result = match op {
            Op::Set(p) => c.set_activity(build_activity(p)).map(|_| ()),
            Op::Clear => c.clear_activity().map(|_| ()),
        };
        if let Err(e) = result {
            tracing::debug!("обновление presence не прошло: {e}");
            client = None;
            continue;
        }
        if !wait_watch_change(&mut rx) {
            return;
        }
    }
}

fn wait_watch_change(rx: &mut watch::Receiver<Op>) -> bool {
    // В выделенном системном потоке ждём следующего изменения канала.
    let rt = match tokio::runtime::Builder::new_current_thread().build() {
        Ok(rt) => rt,
        Err(_) => return false,
    };
    rt.block_on(rx.changed()).is_ok()
}

fn connect(app_id: &str) -> anyhow::Result<DiscordIpcClient> {
    // `new` валиден всегда; упасть может только `connect`.
    let mut client = DiscordIpcClient::new(app_id);
    client.connect().context("Discord не принял соединение")?;
    Ok(client)
}

fn build_activity(p: PresenceData) -> activity::Activity<'static> {
    // Тип активности обязателен, и по умолчанию его нет: без него
    // Discord пишет «Playing tmus», как про игру. Музыке нужен
    // `Listening` — тогда строка становится «Listening to …».
    //
    // `status_display_type` решает, ЧТО подставить после «Listening to»
    // в списке участников: `Name` даёт имя приложения, `State` —
    // артиста, `Details` — название трека. Берём `Details`: в списке
    // видно именно то, что играет, а артист и так стоит строкой ниже.
    let mut act = activity::Activity::new()
        .activity_type(activity::ActivityType::Listening)
        .status_display_type(activity::StatusDisplayType::Details)
        .details(p.details);
    if let Some(state) = p.state {
        act = act.state(state);
    }
    let mut assets = activity::Assets::new();
    if let Some(image) = p.large_image {
        assets = assets.large_image(image);
    }
    if let Some(text) = p.large_text {
        assets = assets.large_text(text);
    }
    act = act.assets(assets);
    if p.start_ms.is_some() || p.end_ms.is_some() {
        let mut ts = activity::Timestamps::new();
        if let Some(start) = p.start_ms {
            ts = ts.start(start);
        }
        if let Some(end) = p.end_ms {
            ts = ts.end(end);
        }
        act = act.timestamps(ts);
    }
    act
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_track() -> Track {
        Track {
            id: TrackId::new(tmus_core::model::ProviderId::YTMUSIC, "abc"),
            title: "Song".into(),
            artists: vec!["Artist".into()],
            album: Some("Album".into()),
            duration: Some(Duration::from_secs(90)),
            art_url: Some("https://example/art".into()),
            page_url: None,
            artist_id: None,
            artist_refs: Vec::new(),
            album_id: None,
            plays: None,
            year: None,
        }
    }

    #[test]
    fn timestamps_span_the_track() {
        let p = presence_for(&sample_track(), Duration::from_secs(30), Some(Duration::from_secs(90)), 1_000_000);
        let start = p.start_ms.expect("start");
        let end = p.end_ms.expect("end");
        assert_eq!(start, 1_000_000 - 30_000); // сдвинут на позицию
        assert_eq!(end - start, 90_000); // равен длительности
    }

    #[test]
    fn without_duration_end_is_absent() {
        let mut track = sample_track();
        track.duration = None;
        let p = presence_for(&track, Duration::from_secs(10), None, 1_000_000);
        assert!(p.end_ms.is_none());
        assert!(p.start_ms.is_some());
    }

    #[test]
    fn empty_artists_leave_state_absent() {
        let mut track = sample_track();
        track.artists.clear();
        let p = presence_for(&track, Duration::ZERO, None, 0);
        assert!(p.state.is_none());
        assert_eq!(p.details, "Song");
    }

    #[test]
    fn gate_drops_rapid_updates_but_allows_track_change() {
        let mut gate = UpdateGate::default();
        let id_a = TrackId::new(tmus_core::model::ProviderId::YTMUSIC, "a");
        let id_b = TrackId::new(tmus_core::model::ProviderId::SOUNDCLOUD, "b");
        let t0 = Instant::now();
        assert!(gate.allows(Some(&id_a), t0));
        // Тот же трек через секунду — отбрасывается.
        assert!(!gate.allows(Some(&id_a), t0 + Duration::from_secs(1)));
        // Смена трека — пропускается немедленно.
        assert!(gate.allows(Some(&id_b), t0 + Duration::from_secs(2)));
        // Тот же трек по истечении интервала от ПОСЛЕДНЕЙ отправки —
        // пропускается (последняя была на t0+2с).
        assert!(gate.allows(Some(&id_b), t0 + Duration::from_secs(2) + MIN_UPDATE_INTERVAL));
    }
}
