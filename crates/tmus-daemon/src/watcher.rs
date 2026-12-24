use std::sync::Arc;
use std::time::Duration;

use tmus_core::model::{PlaybackStatus, TrackId};
use tmus_core::protocol::Event;

use crate::app::App;

/// Вахтер состояния: рассылает позицию и замечает смену трека.
///
/// Почему не подписка на события mpv: `Player` забирает приёмник себе в
/// конструкторе и сам ведёт переходы по очереди — второго читателя у
/// `mpsc` быть не может. Поэтому вахтёр просыпается по двум причинам:
/// раз в секунду (позиция) и по сигналу `Player::changed`, который
/// плеер даёт на смену трека, паузу, приехавшую длительность и падение
/// mpv. Чистый секундный опрос давал замеренный рассинк бара: до
/// секунды `--:--` вместо длительности и двойная перерисовка на скип.
///
/// Здесь же единственное место, где состояние сравнивается с прошлым:
/// подписчик получает `TrackChanged` ровно один раз на трек, а не на
/// каждый тик — поэтому команды сами событий смены трека не шлют.
pub async fn run_state_watcher(app: Arc<App>) {
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let initial = app.player.state().await;
    let mut last_track: Option<TrackId> = initial.track.as_ref().map(|t| t.id.clone());
    let mut last_status = initial.status;
    let mut last_duration: Option<Duration> = initial.duration;
    let mut last_error: Option<String> = initial.last_error;
    let mut last_offline = initial.offline;
    let mut last_queue = (initial.queue_len, initial.queue_index);

    // Телеметрия прослушиваний текущего трека для `track_stats`.
    let mut listened_ms: u64 = 0;
    let mut active_duration_ms: Option<u64> = initial
        .duration
        .or_else(|| initial.track.as_ref().and_then(|t| t.duration))
        .map(|d| d.as_millis() as u64);
    let mut play_recorded = false;

    loop {
        // Тик нужен позиции, сигнал — всему остальному: первый из двух
        // и будит цикл.
        let ticked = tokio::select! {
            _ = ticker.tick() => true,
            () = app.player.changed() => false,
        };
        let state = app.player.state().await;

        // Радио- и плейлист-догрузка: переход плеера (смена трека, шаффл, конец
        // трека) мог придвинуть очередь к хвосту — даём активной сессии шанс
        // дописать продолжение. Внутри — дешёвая проверка под замком;
        // сетевой заход уходит в фоновую задачу.
        app.maybe_refill_radio().await;
        app.maybe_refill_playlist().await;

        let track = state.track.as_ref().map(|t| t.id.clone());
        if track != last_track {
            if let Some(prev) = &last_track {
                if play_recorded {
                    let (finished, skipped) = classify_session(listened_ms, active_duration_ms);
                    let _ = app.with_cache(|c| {
                        c.record_track_session(prev, listened_ms, finished, skipped)
                    });
                }
            }
            listened_ms = 0;
            active_duration_ms = state
                .duration
                .or_else(|| state.track.as_ref().and_then(|t| t.duration))
                .map(|d| d.as_millis() as u64);
            play_recorded = false;

            last_track = track;
            app.emit(Event::TrackChanged {
                track: state.track.clone(),
                queue_index: state.queue_index,
            });
            app.emit(Event::StateChanged { state: state.clone() });
        } else if state.status != last_status
            || state.duration != last_duration
            || state.last_error != last_error
            || state.offline != last_offline
        {
            if state.status == PlaybackStatus::Stopped && play_recorded {
                if let Some(cur) = &last_track {
                    let (finished, skipped) = classify_session(listened_ms, active_duration_ms);
                    let _ = app.with_cache(|c| {
                        c.record_track_session(cur, listened_ms, finished, skipped)
                    });
                }
                listened_ms = 0;
                play_recorded = false;
            }
            // Длительность, ошибка и флаг офлайн-кэша приезжают асинхронно.
            app.emit(Event::StateChanged { state: state.clone() });
        }
        if let Some(d) = state
            .duration
            .or_else(|| state.track.as_ref().and_then(|t| t.duration))
        {
            active_duration_ms = Some(d.as_millis() as u64);
        }
        if matches!(state.status, PlaybackStatus::Playing) {
            if let Some(cur) = &last_track {
                if !play_recorded {
                    let _ = app.with_cache(|c| c.record_play_start(cur));
                    play_recorded = true;
                }
            }
            if ticked {
                listened_ms = listened_ms.saturating_add(1_000);
            }
        }
        last_status = state.status;
        last_duration = state.duration;
        last_error = state.last_error.clone();
        last_offline = state.offline;

        let queue = (state.queue_len, state.queue_index);
        if queue != last_queue {
            last_queue = queue;
            app.emit(Event::QueueChanged { len: queue.0, index: queue.1 });
        }

        if !ticked || !matches!(state.status, PlaybackStatus::Playing) {
            continue;
        }
        if let Some(position) = state.position {
            app.emit(Event::Position { position, duration: state.duration });
        }
    }
}

fn classify_session(listened_ms: u64, duration_ms: Option<u64>) -> (bool, bool) {
    match duration_ms.filter(|&d| d > 0) {
        Some(dur) => {
            let ratio = listened_ms as f64 / dur as f64;
            let finished = ratio >= 0.50 || listened_ms >= 90_000;
            let skipped = !finished && ratio < 0.25 && listened_ms >= 1_000;
            (finished, skipped)
        }
        None => {
            let finished = listened_ms >= 45_000;
            let skipped = listened_ms >= 1_000 && listened_ms < 15_000;
            (finished, skipped)
        }
    }
}
