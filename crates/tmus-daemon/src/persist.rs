//! Персист очереди: queue.json рядом со стейтом каталога.
//!
//! Зачем: state.json хранит только настройки (36 байт), и рестарт демона
//! стирал очередь — замер 18.09. Здесь очередь+позиция живут отдельным
//! файлом, демонт стартует с восстановленной очередью, но БЕЗ автоплея:
//! mpv по-прежнему молчит, пока человек не нажмёт play.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tmus_core::model::{EqState, LoopMode, PlaylistId, Track};
use tmus_core::paths::Paths;
use tmus_core::protocol::Event;

use crate::app::App;

/// Имя файла очереди в каталоге стейта (`~/.local/state/tmus/`).
const QUEUE_FILE: &str = "queue.json";

/// Снапшот очереди. Формат стабильный и плоский: треки в исходном
/// порядке, `index` — позиция в этом же порядке (при shuffle это индекс
/// в векторе треков, а не в перестановке — его и восстанавливает
/// `Queue::restore`).
#[derive(Serialize, Deserialize)]
struct PersistState {
    queue: Vec<Track>,
    index: Option<usize>,
    loop_mode: LoopMode,
    shuffle: bool,
    /// Громкость на момент записи. `Option` + `default`: старые
    /// queue.json без этих полей обязаны парситься — миграции формата
    /// нет, и обратная совместимость достигается отсутствием значения.
    #[serde(default)]
    volume: Option<f64>,
    /// Состояние эквалайзера. `None` для старых файлов: тогда действует
    /// конфиговый EQ, наложенный на старте до `restore`.
    #[serde(default)]
    equalizer: Option<EqState>,
    /// Исходный плейлист очереди, чтобы после перезапуска демона хвост
    /// продолжал догружаться при подходе к концу очереди.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    playlist: Option<PlaylistId>,
}

/// Путь файла очереди. Каталог тот же, куда пишет
/// `tmus_core::catalog_source::save`, — два стейта в разных местах
/// разъехались бы при бэкапе.
fn queue_file(paths: &Paths) -> std::path::PathBuf {
    paths.state_dir().join(QUEUE_FILE)
}

/// Записать снапшот очереди немедленно. Атомарно: tmp-файл + rename,
/// как у `catalog_source::save` — оборванная запись не должна оставлять
/// после себя битый queue.json.
pub async fn flush_now(app: &App) -> anyhow::Result<()> {
    let snapshot = app
        .player()
        .with_queue(|q| (q.tracks().to_vec(), q.current_index(), q.loop_mode(), q.shuffle()))
        .await;
    let state = PersistState {
        queue: snapshot.0,
        index: snapshot.1,
        loop_mode: snapshot.2,
        shuffle: snapshot.3,
        volume: Some(app.player().volume().await),
        equalizer: Some(app.player().equalizer().await),
        playlist: app.active_playlist_queue().await,
    };
    let file = queue_file(app.paths());
    let state_dir = app.paths().state_dir().to_path_buf();
    let bytes = serde_json::to_vec(&state).map_err(|err| std::io::Error::other(err.to_string()))?;
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        use std::io::Write as _;
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        std::fs::create_dir_all(&state_dir)?;
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = state_dir.join(format!("queue.{}.{seq}.tmp", std::process::id()));
        let write_res = (|| -> std::io::Result<()> {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(err.into());
        }
        if let Err(err) = std::fs::rename(&tmp, &file) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err.into());
        }
        Ok(())
    })
    .await??;
    Ok(())
}

/// Фоновая запись: очередь меняется событиями шины, а не по таймеру,
/// поэтому пишем по грязному флагу раз в 5 с — Position идёт каждую
/// секунду, и писать на каждый тик означало бы бессмысленный износ диска.
pub async fn run(app: Arc<App>) {
    let mut events = app.subscribe();
    let mut dirty = false;
    // Инициализируем снимок из текущего состояния до цикла, чтобы ПЕРВОЕ
    // изменение громкости/EQ/loop/shuffle не терялось и `Cmd::SetLoop`
    // гарантированно персистился.
    let initial = app.player().state().await;
    let mut last = (
        initial.volume,
        initial.equalizer,
        initial.loop_mode,
        initial.shuffle,
    );
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(Event::QueueChanged { .. } | Event::TrackChanged { .. }) => dirty = true,
                Ok(Event::StateChanged { state }) => {
                    let now = (
                        state.volume,
                        state.equalizer.clone(),
                        state.loop_mode,
                        state.shuffle,
                    );
                    if last != now {
                        last = now;
                        dirty = true;
                    }
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => dirty = true,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            },
            _ = tick.tick() => {
                if dirty {
                    match flush_now(&app).await {
                        Ok(()) => dirty = false,
                        Err(err) => tracing::warn!(%err, "очередь не записалась"),
                    }
                }
            }
        }
    }
}

/// Восстановить очередь при старте. Отсутствие файла или битый JSON —
/// тихий debug: первый запуск и повреждённый файл — штатные случаи,
/// демон ОБЯЗАН стартовать в любом из них.
pub async fn restore(app: &App) {
    let bytes = match std::fs::read(queue_file(app.paths())) {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::debug!(%err, "персиста очереди нет — стартуем с пустой");
            return;
        }
    };
    let state: PersistState = match serde_json::from_slice(&bytes) {
        Ok(state) => state,
        Err(err) => {
            tracing::debug!(%err, "персист очереди не читается — стартуем с пустой");
            return;
        }
    };
    let len = state.queue.len();
    app.player()
        .with_queue(|q| q.restore(state.queue, state.index, state.loop_mode, state.shuffle))
        .await;
    if let Some(playlist) = state.playlist {
        app.set_playlist_queue(playlist).await;
    }
    // Громкость и эквалайзер применяются после очереди и НЕ валят старт:
    // битое сохранённое значение не должно стоить человеку музыки.
    if let Some(volume) = state.volume.filter(|v| v.is_finite()) {
        if let Err(err) = app.player().set_volume(volume.clamp(0.0, 100.0)).await {
            tracing::warn!(%err, "сохранённая громкость не применилась");
        }
    }
    if let Some(eq) = state.equalizer {
        if let Err(err) = app.player().set_equalizer(eq).await {
            tracing::warn!(%err, "сохранённый эквалайзер не применился");
        }
    }
    tracing::info!("очередь восстановлена: {} треков", len);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Старый queue.json без volume/equalizer обязан парситься: миграции
    /// формата нет, а отсутствие полей — штатный случай первого запуска
    /// после обновления.
    #[test]
    fn old_snapshot_without_audio_fields_parses_as_none() {
        let state: PersistState = serde_json::from_str(
            r#"{"queue":[],"index":null,"loop_mode":"none","shuffle":false}"#,
        )
        .expect("старый снапшот обязан парситься");
        assert_eq!(state.volume, None);
        assert_eq!(state.equalizer, None);
        assert_eq!(state.playlist, None);
    }

    /// Снапшот с исходным плейлистом сохраняет и восстанавливает `playlist`.
    #[test]
    fn snapshot_with_playlist_source_round_trips() {
        let state: PersistState = serde_json::from_str(
            r#"{"queue":[],"index":null,"loop_mode":"none","shuffle":false,
                "playlist":{"provider":"local","id":"liked"}}"#,
        )
        .expect("снапшот с плейлистом обязан парситься");
        let playlist = state.playlist.expect("плейлист должен сохраняться");
        assert_eq!(playlist.provider.as_str(), "local");
        assert_eq!(playlist.id, "liked");
    }

    /// Новый снапшот несёт громкость и эквалайзер: парсятся как есть.
    #[test]
    fn new_snapshot_with_audio_fields_parses_values() {
        let state: PersistState = serde_json::from_str(
            r#"{"queue":[],"index":null,"loop_mode":"none","shuffle":false,
                "volume":73.5,
                "equalizer":{"enabled":true,"preset":"Rock","bands":[5.0,4.0,2.0,0.0,-1.0,-1.0,0.0,2.0,4.0,5.0]}}"#,
        )
        .expect("новый снапшот обязан парситься");
        assert_eq!(state.volume, Some(73.5));
        let eq = state.equalizer.expect("эквалайзер должен быть");
        assert!(eq.enabled);
        assert_eq!(eq.preset, "Rock");
        assert_eq!(eq.bands[0], 5.0);
    }
}

