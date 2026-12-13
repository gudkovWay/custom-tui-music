//! mpv как дочерний процесс и JSON-IPC с ним.
//!
//! mpv запускается подпроцессом, а не через libmpv, по двум замеренным
//! причинам: краш плеера не убивает демон, и mpv уже решил seek, gapless
//! и вывод в PipeWire — своё аудио на rodio/symphonia это тот путь, на
//! котором конкурирующий проект youtui застрял на gapless.
//!
//! IPC — newline-delimited JSON по unix-сокету: запрос
//! `{"command":[...],"request_id":N}`, ответ повторяет `request_id`,
//! события приходят без него — по этому признаку они и различаются.

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinHandle;
use tmus_core::model::StreamSource;
use tmus_core::paths::Paths;

/// Сокет должен появиться после spawn; connect сразу после запуска
/// гонится с созданием сокета, поэтому опрашиваем с суммарным лимитом.
const SPAWN_TIMEOUT: Duration = Duration::from_secs(5);
const SPAWN_POLL: Duration = Duration::from_millis(50);
/// Супервизор: не чаще раза в 2 с и не больше 5 попыток подряд.
pub const RESTART_COOLDOWN: Duration = Duration::from_secs(2);
pub const MAX_CONSECUTIVE_RESTARTS: u32 = 5;

/// События от mpv, уже отвязанные от деталей IPC.
#[derive(Clone, Debug, PartialEq)]
pub enum MpvEvent {
    Position { position: Duration },
    Duration(Duration),
    Paused(bool),
    EndOfFile,
    /// mpv отказался играть файл по своей причине (HTTP 403 по ссылке,
    /// нераскрываемый формат и т.п.). Об отказе mpv сообщает НЕ
    /// синхронным ответом на `loadfile` (тот отвечает ok), а асинхронным
    /// `end-file` с `reason != eof/stop/quit` — до 20.09.2026 эти
    /// события молча глотались, и человек видел трек с `--:--` и тишину
    /// без единой строки в журнале демона.
    PlaybackFailed { reason: String },
    /// mpv ушёл в idle: плейлист кончился или файл не загрузился.
    Idle,
    /// Супервизор перезапустил упавший процесс. Наружу состояние
    /// падения выставлять обязательно: молча пропавший звук для
    /// человека неотличим от «плеер сломался».
    Restarted,
    /// Лимит перезапусков исчерпан — дальше только ручное вмешательство.
    GaveUp { attempts: u32 },
}

#[derive(Debug, thiserror::Error)]
pub enum MpvError {
    #[error("mpv IPC: {0}")]
    Ipc(String),
    #[error("сокет mpv не появился за {0:?}")]
    SpawnTimeout(Duration),
    #[error("соединение с mpv закрыто")]
    Closed,
    #[error("mpv ответил ошибкой: {0}")]
    Command(String),
}

/// Аргументы запуска mpv. Отдельная функция — её тестироват без сети и
/// без реального процесса.
pub fn mpv_args(socket: &Path, volume: f64) -> Vec<String> {
    let volume = if volume.is_finite() {
        volume.clamp(0.0, 100.0)
    } else {
        70.0
    };
    vec![
        // idle: mpv не выходит после stop, супервизор не перезапускает
        // его на каждой паузе.
        "--idle=yes".into(),
        "--no-video".into(),
        // --no-ytdl обязателен: URL мы резолвим сами, встроенный
        // ytdl_hook на закрытых треках падает в бот-гейт и не умеет seek
        // по нашим ссылкам.
        "--no-ytdl".into(),
        "--no-terminal".into(),
        format!("--input-ipc-server={}", socket.display()),
        format!("--volume={volume}"),
        // Кэш демуксера сглаживает старт удалённого потока до полной
        // загрузки; локальным файлам не мешает.
        "--cache=yes".into(),
        "--demuxer-max-bytes=33554432".into(),
    ]
}

/// Заголовки для `http-header-fields` перед загрузкой источника.
///
/// Для `Remote` это РОВНО одно значение `User-Agent`. Больше передавать
/// нельзя: mpv разрезает значения опции по запятым, а `Accept` от
/// yt-dlp содержит запятые — запрос распадается на мусорные поля и
/// googlevideo отвечает `400 Bad Request`, хотя тот же URL в curl даёт
/// `206`. Замерено 17.09.2026. Для `Local` заголовки не выставляются
/// вовсе: локальному файлу они не нужны, а лишняя опция — лишний шанс
/// на ту же граблю.
pub fn header_option(source: &StreamSource) -> Option<Vec<String>> {
    match source {
        StreamSource::Local(_) => None,
        StreamSource::Remote {
            user_agent: Some(ua),
            ..
        } => {
            // Защита от CRLF-инъекции и разбиения опции mpv по запятым.
            let clean: String = ua
                .chars()
                .filter(|c| !matches!(c, '\r' | '\n' | '\0' | ','))
                .collect();
            let clean = clean.trim();
            if clean.is_empty() {
                None
            } else {
                Some(vec![format!("User-Agent: {clean}")])
            }
        }
        StreamSource::Remote { user_agent: None, .. } => None,
    }
}

/// Сколько ждать подтверждения записи `quit`.
const QUIT_ACK_TIMEOUT: Duration = Duration::from_millis(500);

/// Сколько ждать, пока mpv уйдёт сам после `quit`.
const QUIT_WAIT: Duration = Duration::from_millis(1500);

/// Живой, но зависший mpv не отвечает по IPC: без таймаута он вешал бы
/// `on_track_end`, а с ним весь цикл событий плеера. Поздний ответ просто
/// не найдёт ждущего (запись в pending убирает reader), утечки нет.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Жив ли процесс. `kill(pid, 0)` ничего не посылает — только проверяет
/// право послать, то есть существование процесса.
fn process_alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Формат значения `af` для провода в mpv IPC. Node-формат требует список
/// мап `{name, params}`; список строк mpv отвергает ошибкой «unsupported
/// format for accessing property» (замер живого сокета). Строка же парсится
/// тем же текстовым парсером, что и `--af=`, поэтому все фильтры уходят
/// одной склейкой через запятую; пустой срез — пустой node-список, который
/// mpv понимает как «очистить фильтры».
fn af_wire_value(entries: &[String]) -> serde_json::Value {
    if entries.is_empty() {
        json!([])
    } else {
        json!(entries.join(","))
    }
}

/// Кадр IPC, уже разобранный по наличию `request_id`.
#[derive(Clone, Debug, PartialEq)]
pub enum IpcFrame {
    Response {
        request_id: u64,
        error: String,
        data: Value,
    },
    Event {
        name: String,
        data: Value,
    },
}

fn parse_frame(line: &str) -> Option<IpcFrame> {
    let value: Value = serde_json::from_str(line).ok()?;
    if let Some(id) = value.get("request_id").and_then(Value::as_u64) {
        let error = value.get("error")?.as_str()?.to_owned();
        Some(IpcFrame::Response {
            request_id: id,
            error,
            data: value.get("data").cloned().unwrap_or(Value::Null),
        })
    } else {
        let name = value.get("event")?.as_str()?.to_owned();
        Some(IpcFrame::Event { name, data: value })
    }
}

/// Секунды mpv → Duration. Отрицательные и нечисловые значения mpv
/// иногда шлёт в момент смены трека — их молча игнорируем, а не паникуем.
fn secs_to_duration(secs: f64) -> Option<Duration> {
    if secs.is_finite() && secs >= 0.0 {
        Some(Duration::from_secs_f64(secs))
    } else {
        None
    }
}

/// Событие IPC → `MpvEvent`.
fn map_event(name: &str, data: &Value) -> Option<MpvEvent> {
    match name {
        "property-change" => {
            let prop = data.get("name")?.as_str()?;
            // Значение всегда в поле `data`, а НЕ в поле, названном по
            // имени свойства. Замерено на живом mpv 0.41:
            //   {"event":"property-change","id":2,"name":"duration","data":266.921}
            // Чтение из `position`/`duration`/`pause`/`eof` давало None на
            // каждом кадре, и наружу не уходили ни позиция, ни длительность,
            // ни пауза, ни конец трека — плеер выглядел молчащим.
            //
            // Поля `data` может не быть вовсе: сразу после
            // `observe_property` mpv присылает кадр без него, когда
            // свойство ещё не определено (нет загруженного файла).
            let value = data.get("data")?;
            match prop {
                "time-pos" => value
                    .as_f64()
                    .and_then(secs_to_duration)
                    .map(|position| MpvEvent::Position { position }),
                "duration" => value
                    .as_f64()
                    .and_then(secs_to_duration)
                    .map(MpvEvent::Duration),
                "pause" => value.as_bool().map(MpvEvent::Paused),
                _ => None,
            }
        }
        "end-file" => match data.get("reason").and_then(Value::as_str) {
            Some("eof") => Some(MpvEvent::EndOfFile),
            // stop/quit — человек или демон; redirect — штатный переезд,
            // mpv сам догрузит по новому адресу. Их сюда: превращение в
            // «сбой» останавливало бы переход по очереди.
            Some("stop") | Some("quit") | Some("redirect") | None => None,
            // Остальное (error, unsupported и т.п.) — реальный отказ на
            // стороне mpv. Текст ошибки mpv кладёт в поле `error`/
            // `file_error` только иногда, поэтому падаем на текст из
            // самого reason.
            Some(reason) => {
                let detail = data
                    .get("error")
                    .or_else(|| data.get("file_error"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("end-file: {reason}"));
                Some(MpvEvent::PlaybackFailed { reason: detail })
            }
        },
        "idle" => Some(MpvEvent::Idle),
        _ => None,
    }
}

enum ConnMsg {
    /// Записать строку и подтвердить, что байты ушли в сокет. Нужно
    /// ровно для `quit` при гашении: без подтверждения демон успевает
    /// выйти раньше, чем `writer_task` доберётся до записи, и mpv
    /// остаётся жить сиротой. Замерено на стенде.
    LineAcked(String, oneshot::Sender<()>),
    /// Подмена потока записи при (пере)запуске mpv.
    SetWriteHalf(tokio::net::unix::OwnedWriteHalf),
    Line(String),
}

struct Inner {
    /// Pid текущего mpv. Обновляется при каждом (пере)запуске.
    /// Нужен, чтобы гашение могло дождаться реальной смерти процесса и
    /// при необходимости добить его: `Child` живёт в супервизоре и
    /// наружу не отдаётся.
    child_pid: std::sync::atomic::AtomicI32,
    /// Демон гасится. Супервизор обязан это видеть: иначе он воспримет
    /// наш `quit` как падение и поднимет mpv заново, а тот переживёт
    /// демон. Замерено на стенде: три прогона оставили пять осиротевших
    /// mpv по ~100 МБ.
    shutting_down: std::sync::atomic::AtomicBool,
    conn: mpsc::Sender<ConnMsg>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, MpvError>>>>,
    events: mpsc::Sender<MpvEvent>,
    next_id: AtomicU64,
}

impl Inner {
    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed) + 1
    }
}

/// Дескриптор живого mpv: команды и наблюдение. Клонируется.
#[derive(Clone)]
pub struct Mpv {
    inner: Arc<Inner>,
}

impl Mpv {
    /// Запустить mpv и начать супервизию. Возвращает дескриптор и
    /// поток событий; при смерти процесса соединение и процесс
    /// восстанавливаются самостоятельно, с ограничением частоты.
    pub async fn spawn(
        binary: std::path::PathBuf,
        paths: &Paths,
        volume: f64,
    ) -> Result<(Self, mpsc::Receiver<MpvEvent>), MpvError> {
        let (events_tx, events_rx) = mpsc::channel(256);
        let (conn_tx, conn_rx) = mpsc::channel(64);

        let (child, stream) = spawn_mpv(&binary, paths, volume).await?;
        let inner = Arc::new(Inner {
            conn: conn_tx.clone(),
            pending: Mutex::new(HashMap::new()),
            events: events_tx.clone(),
            next_id: AtomicU64::new(1),
            shutting_down: std::sync::atomic::AtomicBool::new(false),
            child_pid: std::sync::atomic::AtomicI32::new(
                child.id().map_or(0, |id| id as i32),
            ),
        });
        tokio::spawn(writer_task(conn_rx, Arc::downgrade(&inner)));
        let (read, write) = stream.into_split();
        conn_tx
            .send(ConnMsg::SetWriteHalf(write))
            .await
            .map_err(|_| MpvError::Closed)?;
        spawn_reader(read, Arc::downgrade(&inner));

        tokio::spawn(supervise(
            child,
            binary,
            paths.clone(),
            volume,
            conn_tx,
            events_tx,
            Arc::downgrade(&inner),
            Instant::now(),
        ));
        Ok((Self { inner }, events_rx))
    }

    /// Погасить mpv вместе с демоном.
    ///
    /// Сначала штатный `quit` по IPC — mpv закрывает вывод и снимает
    /// сокет сам. Ответа не ждём: mpv уходит, не отвечая на `quit`, и
    /// ожидание всегда истекало бы таймаутом.
    pub async fn shutdown(&self) {
        use std::sync::atomic::Ordering;

        self.inner.shutting_down.store(true, Ordering::SeqCst);

        let id = self.inner.alloc_id();
        let line = json!({ "command": ["quit"], "request_id": id }).to_string();
        let (ack, acked) = oneshot::channel();
        if self
            .inner
            .conn
            .send(ConnMsg::LineAcked(line, ack))
            .await
            .is_ok()
        {
            // Ждём именно записи байтов, а не ответа: на `quit` mpv не
            // отвечает — он уходит.
            let _ = tokio::time::timeout(QUIT_ACK_TIMEOUT, acked).await;
        }

        let pid = self.inner.child_pid.load(Ordering::SeqCst);
        if pid <= 0 {
            return;
        }

        // Опрашиваем, пока процесс не исчезнет. `quit` штатно занимает
        // десятки миллисекунд; ждать бесконечно нельзя — залипший mpv
        // не должен задерживать выход демона.
        let deadline = Instant::now() + QUIT_WAIT;
        while Instant::now() < deadline {
            if !process_alive(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Не ушёл сам — добиваем. Оставить его жить нельзя: осиротевший
        // mpv держит ~40 МБ и продолжает играть без всякого управления.
        tracing::warn!(pid, "mpv не ушёл по quit, добиваю");
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }

    /// Наблюдать свойства, из которых собираются `MpvEvent`.
    pub async fn observe(&self) -> Result<(), MpvError> {
        for (id, name) in [(1u64, "time-pos"), (2, "duration"), (3, "pause")] {
            self.request(vec![json!("observe_property"), json!(id), json!(name)])
                .await?;
        }
        Ok(())
    }

    /// Загрузить источник. Для удалённых URL сначала выставляется
    /// единственный заголовок User-Agent (см. `header_option`); при
    /// переходе на локальный файл или источник без UA свойство очищается,
    /// чтобы не протекал заголовок прошлого провайдера.
    pub async fn load(&self, source: &StreamSource) -> Result<(), MpvError> {
        let headers = header_option(source).unwrap_or_default();
        self.set_property("http-header-fields", json!(headers)).await?;
        let target = match source {
            StreamSource::Local(path) => path.display().to_string(),
            StreamSource::Remote { url, .. } => url.clone(),
        };
        self.request(vec![json!("loadfile"), json!(target), json!("replace")])
            .await?;
        Ok(())
    }

    pub async fn pause(&self, paused: bool) -> Result<(), MpvError> {
        self.set_property("pause", json!(paused)).await
    }

    pub async fn seek_absolute(&self, position: Duration) -> Result<(), MpvError> {
        self.request(vec![json!("seek"), json!(position.as_secs_f64()), json!("absolute")])
            .await?;
        Ok(())
    }

    pub async fn seek_relative(&self, delta: f64) -> Result<(), MpvError> {
        self.request(vec![json!("seek"), json!(delta), json!("relative")])
            .await?;
        Ok(())
    }

    pub async fn set_volume(&self, volume: f64) -> Result<(), MpvError> {
        if !volume.is_finite() {
            return Err(MpvError::Command("недопустимое значение громкости".into()));
        }
        self.set_property("volume", json!(volume.clamp(0.0, 100.0)))
            .await
    }

    /// Применить цепочку аудиофильтров (`af`). Эквалайзер приходит
    /// одним lavfi-графом — mpv собирает цепочку биквадов за один
    /// вызов, а не перенастраивает десять свойств по отдельности.
    /// Пустой срез очищает `af` целиком: выключенный эквалайзер — это
    /// отсутствие фильтра, а не фильтр с нулевыми усилениями, который
    /// продолжал бы тратить CPU.
    pub async fn set_audio_filter(&self, entries: &[String]) -> Result<(), MpvError> {
        self.set_property("af", af_wire_value(entries)).await
    }

    /// Остановить воспроизведение; благодаря `--idle=yes` процесс живёт.
    pub async fn stop(&self) -> Result<(), MpvError> {
        self.request(vec![json!("stop")]).await?;
        Ok(())
    }

    /// Пуст ли плейлист mpv прямо сейчас.
    ///
    /// Событие `idle` приходит в общей очереди и разбирается позже, чем
    /// случилось: конец трека обрабатывается с ожиданием резолва и
    /// загрузки, а стоящий за ним `idle` тогда относится уже к прошлому
    /// файлу. Свойство отвечает про «сейчас», поэтому вопрос задаём
    /// mpv, а не догадываемся по порядку событий.
    pub async fn idle_active(&self) -> Result<bool, MpvError> {
        let value = self
            .request(vec![json!("get_property"), json!("idle-active")])
            .await?;
        Ok(value.as_bool().unwrap_or(false))
    }

    async fn set_property(&self, name: &str, value: Value) -> Result<(), MpvError> {
        self.request(vec![json!("set_property"), json!(name), value])
            .await?;
        Ok(())
    }

    async fn request(&self, command: Vec<Value>) -> Result<Value, MpvError> {
        let id = self.inner.alloc_id();
        let (tx, rx) = oneshot::channel();
        self.inner.pending.lock().await.insert(id, tx);

        let line = json!({ "command": command, "request_id": id }).to_string();
        if self.inner.conn.send(ConnMsg::Line(line)).await.is_err() {
            self.inner.pending.lock().await.remove(&id);
            return Err(MpvError::Closed);
        }

        match tokio::time::timeout(REQUEST_TIMEOUT, rx).await {
            Ok(Ok(result)) => result,
            // Отправитель выброшен: reader умер и разослал ошибки, либо
            // запись в мёртвый сокет не удалась.
            Ok(Err(_)) => {
                self.inner.pending.lock().await.remove(&id);
                Err(MpvError::Closed)
            }
            Err(_) => {
                self.inner.pending.lock().await.remove(&id);
                Err(MpvError::Ipc("mpv не ответил за 5 с".into()))
            }
        }
    }
}

impl Drop for Inner {
    // Страховочное гашение для владельцев, которые забыли позвать
    // `shutdown()`: `cargo test --workspace` без него оставлял ~15 живых
    // mpv на прогон (`/tmp/.tmp*/run/tmus-mpv.sock`, `--idle=yes`) — тесты
    // роняют Player без явного `shutdown()`.
    //
    // Drop именно на `Inner`, а не на `Mpv`: `Mpv` — клонируемый
    // дескриптор над общей `Arc<Inner>`, и Drop на первом же клоне убивал
    // бы плеер живьём, пока остальные клоны ещё им пользуются.
    //
    // `kill` по pid, а не `Child::kill`: `Child` принадлежит задаче-
    // супервизору и до Drop не доходит.
    //
    // `shutting_down` выставляется ДО сигнала: иначе ещё живой супервизор
    // воспримет смерть mpv как падение и поднимет его заново — та же
    // ловушка, от которой `shutdown()` защищается первым делом.
    fn drop(&mut self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let pid = self.child_pid.load(Ordering::SeqCst);
        if pid > 0 {
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
        }
    }
}

impl Inner {
    /// Разослать всем ждущим командам закрытие соединения. Вызывается
    /// при смерти reader'а: иначе команда висела бы вечно.
    async fn fail_pending(&self) {
        let mut pending = self.pending.lock().await;
        for (_, tx) in pending.drain() {
            let _ = tx.send(Err(MpvError::Closed));
        }
    }
}

async fn writer_task(mut rx: mpsc::Receiver<ConnMsg>, inner: std::sync::Weak<Inner>) {
    let mut out: Option<tokio::net::unix::OwnedWriteHalf> = None;
    while let Some(msg) = rx.recv().await {
        match msg {
            ConnMsg::SetWriteHalf(half) => out = Some(half),
            ConnMsg::Line(line) => {
                let Some(half) = out.as_mut() else {
                    if let Some(inner) = inner.upgrade() {
                        inner.fail_pending().await;
                    }
                    continue;
                };
                if half.write_all(line.as_bytes()).await.is_err()
                    || half.write_all(b"\n").await.is_err()
                {
                    // Сокет умер: обнуляем и сразу будим ждущих, чтобы
                    // не висеть до 5-секундного таймаута.
                    out = None;
                    if let Some(inner) = inner.upgrade() {
                        inner.fail_pending().await;
                    }
                }
            }
            ConnMsg::LineAcked(line, ack) => {
                if let Some(half) = out.as_mut() {
                    if half.write_all(line.as_bytes()).await.is_err()
                        || half.write_all(b"\n").await.is_err()
                        || half.flush().await.is_err()
                    {
                        out = None;
                    }
                }
                // Подтверждаем и при неудаче: вызывающему важно не
                // «получилось», а «ждать больше нечего».
                let _ = ack.send(());
            }
        }
    }
}

/// Цикл чтения одной генерации соединения. Отделяет ответы от событий
/// по наличию `request_id` и умирает вместе с сокетом.
///
/// Держит `Weak<Inner>`, чтобы `Drop for Inner` реально срабатывал при
/// потере последнего дескриптора `Mpv`. `Position` шлётся через `try_send`,
/// чтобы заполненный канал событий никогда не блокировал доставку RPC-ответов.
fn spawn_reader(read: tokio::net::unix::OwnedReadHalf, inner: std::sync::Weak<Inner>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = BufReader::new(read).lines();
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    let Some(strong) = inner.upgrade() else { break };
                    match parse_frame(&line) {
                        Some(IpcFrame::Response { request_id, error, data }) => {
                            let tx = strong.pending.lock().await.remove(&request_id);
                            if let Some(tx) = tx {
                                let _ = tx.send(if error == "success" {
                                    Ok(data)
                                } else {
                                    Err(MpvError::Command(error))
                                });
                            }
                        }
                        Some(IpcFrame::Event { name, data }) => {
                            if let Some(event) = map_event(&name, &data) {
                                if matches!(event, MpvEvent::Position { .. }) {
                                    let _ = strong.events.try_send(event);
                                } else if strong.events.try_send(event).is_err() {
                                    tracing::warn!(name = %name, "очередь событий mpv переполнена, событие пропущено");
                                }
                            }
                        }
                        None => {}
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
        if let Some(strong) = inner.upgrade() {
            strong.fail_pending().await;
        }
    })
}

async fn spawn_mpv(
    binary: &std::path::Path,
    paths: &Paths,
    volume: f64,
) -> Result<(Child, UnixStream), MpvError> {
    let socket = paths.mpv_socket();
    // Устаревший сокет от прошлого запуска мешает mpv создать новый.
    let _ = std::fs::remove_file(&socket);

    let mut child = Command::new(binary)
        .args(mpv_args(&socket, volume))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            MpvError::Ipc(format!("не удалось запустить {}: {e}", binary.display()))
        })?;

    let stream = match wait_for_socket(&socket).await {
        Ok(stream) => stream,
        Err(e) => {
            // Если сокет так и не появился, процесс бесполезен; реапим, чтобы не оставить зомби.
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(e);
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600));
    }
    Ok((child, stream))
}

async fn wait_for_socket(socket: &Path) -> Result<UnixStream, MpvError> {
    let deadline = Instant::now() + SPAWN_TIMEOUT;
    loop {
        if Instant::now() >= deadline {
            return Err(MpvError::SpawnTimeout(SPAWN_TIMEOUT));
        }
        match UnixStream::connect(socket).await {
            Ok(stream) => return Ok(stream),
            Err(_) => tokio::time::sleep(SPAWN_POLL).await,
        }
    }
}

/// Минимальный аптайм, после которого серия рестартов считается завершённой.
const HEALTHY_UPTIME: Duration = Duration::from_secs(10);

/// Супервизор: следит за процессом и перезапускает его с ограничением
/// частоты — не чаще раза в 2 с, не больше 5 попыток подряд. После
/// исчерпания лимита выставляет событие и прекращает попытки.
async fn supervise(
    mut child: Child,
    binary: std::path::PathBuf,
    paths: Paths,
    volume: f64,
    conn: mpsc::Sender<ConnMsg>,
    events: mpsc::Sender<MpvEvent>,
    inner: std::sync::Weak<Inner>,
    mut last_start: Instant,
) {
    let mut consecutive: u32 = 0;
    loop {
        let _ = child.wait().await;
        let Some(strong) = inner.upgrade() else { return };
        // Процесс уже реапнут — обнуляем pid, чтобы shutdown/Drop не ударили в переиспользованный PID.
        strong.child_pid.store(0, std::sync::atomic::Ordering::SeqCst);

        // Гасимся — значит процесс ушёл по нашей команде, а не упал.
        if strong.shutting_down.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        strong.fail_pending().await;

        if last_start.elapsed() >= HEALTHY_UPTIME {
            consecutive = 0;
        } else {
            consecutive += 1;
        }
        if consecutive >= MAX_CONSECUTIVE_RESTARTS {
            let _ = events.send(MpvEvent::GaveUp { attempts: consecutive }).await;
            return;
        }

        let since_start = last_start.elapsed();
        drop(strong);
        if since_start < RESTART_COOLDOWN {
            tokio::time::sleep(RESTART_COOLDOWN - since_start).await;
        }

        let Some(strong) = inner.upgrade() else { return };
        if strong.shutting_down.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }

        match spawn_mpv(&binary, &paths, volume).await {
            Ok((mut new_child, stream)) => {
                if strong.shutting_down.load(std::sync::atomic::Ordering::SeqCst) {
                    let _ = new_child.kill().await;
                    let _ = new_child.wait().await;
                    return;
                }
                strong.child_pid.store(
                    new_child.id().map_or(0, |id| id as i32),
                    std::sync::atomic::Ordering::SeqCst,
                );
                child = new_child;
                last_start = Instant::now();
                let (read, write) = stream.into_split();
                if conn.send(ConnMsg::SetWriteHalf(write)).await.is_err() {
                    return;
                }
                spawn_reader(read, Arc::downgrade(&strong));
                let mpv = Mpv { inner: Arc::clone(&strong) };
                drop(strong);
                if let Err(e) = mpv.observe().await {
                    tracing::warn!(%e, "observe после рестарта mpv не удался");
                }
                let _ = events.send(MpvEvent::Restarted).await;
            }
            Err(_) => {
                consecutive += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::SystemTime;

    #[test]
    fn af_wire_value_empty_clears_filters() {
        assert_eq!(af_wire_value(&[]), json!([]));
    }

    #[test]
    fn af_wire_value_single_filter_verbatim() {
        let lavfi = "lavfi=[firequalizer=gain_entry='entry(0,0);entry(1000,-3)']".to_string();
        assert_eq!(af_wire_value(&[lavfi.clone()]), json!(lavfi));
    }

    #[test]
    fn af_wire_value_multiple_filters_comma_joined() {
        assert_eq!(
            af_wire_value(&["lavfi=[a]".into(), "lavfi=[b]".into()]),
            json!("lavfi=[a],lavfi=[b]")
        );
    }

    fn remote(ua: Option<&str>) -> StreamSource {
        StreamSource::Remote {
            url: "https://example.invalid/stream".into(),
            user_agent: ua.map(str::to_owned),
            expires_at: Some(SystemTime::now() + Duration::from_secs(3600)),
        }
    }

    #[test]
    fn args_contain_no_ytdl_and_socket() {
        let args = mpv_args(&PathBuf::from("/run/user/1000/tmus-mpv.sock"), 80.0);
        assert!(args.iter().any(|a| a == "--no-ytdl"), "аргументы: {args:?}");
        assert!(args
            .iter()
            .any(|a| a == "--input-ipc-server=/run/user/1000/tmus-mpv.sock"));
        assert!(args.iter().any(|a| a == "--volume=80"));
        assert!(args.iter().any(|a| a == "--cache=yes"), "аргументы: {args:?}");
        assert!(args
            .iter()
            .any(|a| a == "--demuxer-max-bytes=33554432"));
    }

    #[test]
    fn local_source_gets_no_headers() {
        let source = StreamSource::Local(PathBuf::from("/tmp/a.opus"));
        assert_eq!(header_option(&source), None);
    }

    #[test]
    fn remote_source_gets_exactly_one_user_agent() {
        // Регресс на замеренную граблю: ровно одно значение, без Accept —
        // mpv режет значения по запятым, и запрос распадается.
        let headers = header_option(&remote(Some("Mozilla/5.0"))).expect("заголовки должны быть");
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0], "User-Agent: Mozilla/5.0");
    }

    #[test]
    fn remote_without_ua_gets_no_headers() {
        assert_eq!(header_option(&remote(None)), None);
    }

    #[test]
    fn frame_with_request_id_is_response() {
        let frame = parse_frame(r#"{"error":"success","data":1,"request_id":7}"#).expect("кадр должен разбираться");
        match frame {
            IpcFrame::Response { request_id, error, data } => {
                assert_eq!(request_id, 7);
                assert_eq!(error, "success");
                assert_eq!(data, json!(1));
            }
            IpcFrame::Event { .. } => panic!("ответ распознан как событие"),
        }
    }

    #[test]
    fn frame_without_request_id_is_event() {
        let frame = parse_frame(r#"{"event":"idle"}"#).expect("кадр должен разбираться");
        match frame {
            IpcFrame::Event { name, .. } => assert_eq!(name, "idle"),
            IpcFrame::Response { .. } => panic!("событие распознано как ответ"),
        }
    }

    #[test]
    fn property_change_maps_to_events() {
        let pos = map_event(
            "property-change",
            &json!({"event":"property-change","id":1,"name":"time-pos","data":12.5}),
        );
        assert_eq!(pos, Some(MpvEvent::Position { position: Duration::from_millis(12500) }));

        // false не должен изображать конец трека.
        assert_eq!(
            map_event("property-change", &json!({"event":"property-change","id":4,"name":"eof-reached","data":false})),
            None
        );
        assert_eq!(
            map_event("property-change", &json!({"event":"property-change","id":4,"name":"eof-reached","data":true})),
            None
        );

        // Кадр без `data` mpv присылает сразу после `observe_property`,
        // пока свойство не определено (файл ещё не загружен). Он не
        // должен ни падать, ни изображать событие.
        assert_eq!(
            map_event(
                "property-change",
                &json!({"event":"property-change","id":2,"name":"duration"})
            ),
            None
        );
        assert_eq!(map_event("exit", &json!({"event":"exit"})), None);
    }

    #[test]
    fn end_file_reason_eof_maps_to_end_of_file() {
        let eof = map_event(
            "end-file",
            &json!({"event":"end-file","reason":"eof","playlist_entry_id":1}),
        );
        assert_eq!(eof, Some(MpvEvent::EndOfFile));
    }

    #[test]
    fn end_file_other_reasons_do_not_advance() {
        for reason in ["stop", "quit", "redirect"] {
            let event = map_event(
                "end-file",
                &json!({"event":"end-file","reason":reason,"playlist_entry_id":1}),
            );
            assert_eq!(event, None, "reason={reason} не должен давать EndOfFile");
        }
        assert_eq!(
            map_event("end-file", &json!({"event":"end-file","playlist_entry_id":1})),
            None,
            "отсутствие reason не должен давать EndOfFile"
        );
    }

    #[test]
    fn end_file_error_maps_to_playback_failed() {
        // Текст ошибки берётся из поля `error`, если mpv его прислал.
        assert_eq!(
            map_event(
                "end-file",
                &json!({"event":"end-file","reason":"error","error":"HTTP 403","playlist_entry_id":1}),
            ),
            Some(MpvEvent::PlaybackFailed { reason: "HTTP 403".into() })
        );
        // Без текста падаем на сам reason.
        assert_eq!(
            map_event(
                "end-file",
                &json!({"event":"end-file","reason":"error","playlist_entry_id":1}),
            ),
            Some(MpvEvent::PlaybackFailed { reason: "end-file: error".into() })
        );
        // Альтернативное поле `file_error` тоже читается.
        assert_eq!(
            map_event(
                "end-file",
                &json!({"event":"end-file","reason":"error","file_error":"no codec","playlist_entry_id":1}),
            ),
            Some(MpvEvent::PlaybackFailed { reason: "no codec".into() })
        );
    }

    #[test]
    fn negative_time_pos_is_ignored() {
        assert_eq!(secs_to_duration(-0.5), None);
        assert_eq!(secs_to_duration(f64::NAN), None);
        assert_eq!(secs_to_duration(0.0), Some(Duration::ZERO));
    }
}
