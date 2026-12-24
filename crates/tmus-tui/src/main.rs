//! `tmus` — клиент демона. Без аргументов поднимает TUI, с подкомандой
//! делает один запрос и печатает результат; подкоманды вешаются на
//! медиа-клавиши Hyprland и дергаются плагином noctalia, поэтому каждая
//! обязана завершаться сама и не трогать терминал.

mod client;
mod ui;

use std::time::Duration;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand, ValueEnum};
use tmus_core::model::{
    ArtistFeedKind, ArtistId, EqState, LoopMode, PlaylistId, ProviderId, Rating, SearchKind,
    TrackId, EQ_GAIN_LIMIT_DB,
};
use tmus_core::protocol::{Cmd, Payload};
use tmus_core::Paths;

#[derive(Parser)]
#[command(name = "tmus", about = "Клиент tmus: TUI и одноразовые команды")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<CliCmd>,
}

#[derive(Subcommand)]
enum CliCmd {
    /// Диагностика: RTT демона без поднятия нового.
    Ping,
    /// Играть трек (по умолчанию — текущий/первый из очереди).
    Play { track_id: Option<String> },
    Pause,
    Toggle,
    Stop,
    Next,
    Prev,
    /// Позиция в секундах: со знаком — относительный сдвиг; минус —
    /// значение, не флаг (см. Vol).
    Seek {
        #[arg(allow_hyphen_values = true)]
        seconds: String,
    },
    /// Громкость 0..100: со знаком — от текущей. Минус обязан
    /// разбираться как значение, а не флаг: панель шлёт `vol -5`.
    Vol {
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// Эквалайзер: без флагов печатает состояние, с флагами правит.
    /// Флаги комбинируются, каждый заданный — применяется; один
    /// `--band` за вызов.
    Eq {
        #[arg(long)]
        on: bool,
        #[arg(long)]
        off: bool,
        #[arg(long)]
        preset: Option<String>,
        /// Полоса и абсолютное усиление: `3:-4.5` — третья полоса
        /// в −4.5 дБ. Абсолютное, а не относительное: панель noctalia
        /// считает дельту у себя и шлёт итог.
        #[arg(long)]
        band: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Состояние плеера.
    Status {
        #[arg(long)]
        json: bool,
    },
    Providers {
        #[arg(long)]
        json: bool,
    },
    Liked {
        #[arg(long)]
        json: bool,
    },
    /// Оценить трек: `tmus rate <provider>:<id> like|dislike|none`.
    Rate { track: String, rating: String },
    /// Все локальные оценки демона.
    Ratings {
        #[arg(long)]
        json: bool,
    },
    Source {
        arg: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Library {
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Треки плейлиста.
    LibraryTracks {
        playlist_id: String,
        /// Перечитать состав из сети, минуя TTL-кэш.
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Следующая страница треков плейлиста (ленивая догрузка от
    /// сохранённого курсора; пустой ответ — «дочитано»).
    LibraryTracksMore {
        playlist_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Домашняя лента рекомендаций (полки).
    Home {
        #[arg(long)]
        provider: Option<String>,
        /// Перечитать рекомендации из сети, минуя TTL-кэш.
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Следующая страница домашней ленты по непрозрачному курсору
    /// демона (из ответа `home`); пустой `next` — лента дочитана.
    HomeMore {
        cursor: String,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Запустить радио по сид-треку: очередь заменяется сидом плюс
    /// рекомендациями; провайдер без радио играет один трек.
    Radio { track: String },
    /// Перейти к треку очереди по индексу (0-базный) и играть.
    QueueGoto { index: usize },
    /// Вставить треки сразу после текущего (Play Next), через запятую.
    QueueNext { tracks: String },
    /// Добавить треки в конец очереди, через запятую.
    QueueAppend { tracks: String },
    /// Удалить трек из очереди по 0-базному индексу.
    QueueRm { index: usize },
    /// Переместить трек в очереди с позиции `from` на позицию `to`.
    QueueMove { from: usize, to: usize },
    /// Очистить очередь.
    QueueClear,
    /// Сохранить текущую очередь в новый локальный плейлист.
    QueueSave {
        title: String,
        #[arg(long)]
        json: bool,
    },
    Loop {
        mode: String,
    },
    Shuffle {
        mode: String,
    },
    Queue {
        #[arg(long)]
        json: bool,
    },
    /// Поиск; `--kind` выбирает, что искать.
    Search {
        query: String,
        /// `all` — треки, артисты и плейлисты параллельно за один запрос;
        /// без флага ищем треки, как раньше.
        #[arg(long, value_enum, default_value_t = SearchKindArg::Tracks)]
        kind: SearchKindArg,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Автодополнение поиска (подсказки + прямые карточки артистов/треков).
    Suggest {
        query: String,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Профиль артиста: шапка, популярные треки, релизы и похожие.
    Artist {
        artist_id: String,
        /// Перечитать профиль из сети, минуя TTL-кэш.
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Следующая страница треков артиста (догрузка по курсору демона).
    ArtistTracksMore {
        artist_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Лента активности артиста (репосты / лайки SoundCloud).
    ArtistFeed {
        artist_id: String,
        #[arg(long, value_enum)]
        kind: ArtistFeedKindArg,
        #[arg(long)]
        json: bool,
    },
    /// Найти артиста по треку (`--track prov:id`) или по имени (`--name` + `--provider`).
    ArtistResolve {
        #[arg(long)]
        track: Option<String>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Найти альтернативу трека у другого провайдера (`ytmusic` ↔ `soundcloud`).
    FindAlt {
        track: String,
        #[arg(long)]
        json: bool,
    },
    /// Нативный текст песни (фолбэк YouTube Music).
    Lyrics {
        track: String,
        #[arg(long)]
        json: bool,
    },
    /// Персональная лента `For You` (локальный вкус + кандидаты YTM/SC).
    Recommend {
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Играть контекст: список составных id "prov:id" через запятую.
    PlayContext {
        tracks: String,
        #[arg(long)]
        start: usize,
    },
    /// Играть плейлист с начала или с `--track`.
    PlayPlaylist {
        playlist_id: String,
        #[arg(long)]
        track: Option<String>,
    },
    /// Работа с плейлистами. `pl`, а не `playlist`: подкоманду дергает
    /// сервис плагина noctalia на каждое действие пользователя с
    /// плейлистами, и сокращение экономит и строку конфига, и набор в
    /// шелле.
    #[command(subcommand)]
    Pl(PlCmd),
    #[command(subcommand)]
    Cache(CacheCmd),
    /// Стрим событий демона построчно в stdout (для noctalia.runStream).
    Events,
    StopDaemon,
}

#[derive(Subcommand)]
enum CacheCmd {
    Stats {
        #[arg(long)]
        json: bool,
    },
    Pin { track_id: String },
    Unpin { track_id: String },
    Gc,
    /// Докачать плейлист в офлайн-кэш в фоне.
    Warm { playlist_id: String },
}

/// Подкоманды `tmus pl`. Названия повторяют контракт сервиса плагина:
/// `new/add/rm/del/ls` зовутся из luau-кода ровно в такой форме.
#[derive(Subcommand)]
enum PlCmd {
    /// Создать плейлист; печатает id созданного. По умолчанию —
    /// локальный плейлист приложения (смешанные провайдеры);
    /// `--provider` требует нативный у конкретного клиента.
    New {
        title: String,
        /// Кому создавать: "local" или опущенный флаг — плейлист
        /// приложения; имя удалённого провайдера — нативный плейлист.
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Добавить трек в плейлист.
    Add { playlist_id: String, track: String },
    /// Убрать трек из плейлиста (нативно, по id).
    Rm { playlist_id: String, track: String },
    /// Переименовать плейлист; локальные — в кэше демона.
    Rename { playlist_id: String, title: String },
    /// Убрать из локального плейлиста запись по позиции (0-базная):
    /// дубликаты одного трека независимы.
    RmAt { playlist_id: String, position: usize },
    /// Удалить плейлист вместе с содержимым.
    Del { playlist_id: String },
    /// Список библиотечных плейлистов; `--json` — как есть из демона.
    Ls {
        #[arg(long)]
        json: bool,
    },
}

/// Метка жизни потока `events`: печатается при простое, парсится
/// сервисом плагина как неизвестное событие и игнорируется всем
/// остальным. Отдельная const, а не литерал в `println!`: у форм-строки
/// с одним строковым литералом clippy справедливо спрашивает, зачем
/// формат вообще, а литерал с `{}` в `println!` — это сломанный формат.
const KEEPALIVE_LINE: &str = r#"{"event":"keepalive"}"#;

/// `--kind` команды `search`. Отдельный тип, а не свободная строка:
/// набор значений задаёт clap, поэтому опечатка падает до похода в
/// демон, а не превращается в пустой результат.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum ArtistFeedKindArg {
    Reposts,
    Likes,
}

impl From<ArtistFeedKindArg> for ArtistFeedKind {
    fn from(v: ArtistFeedKindArg) -> Self {
        match v {
            ArtistFeedKindArg::Reposts => Self::Reposts,
            ArtistFeedKindArg::Likes => Self::Likes,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum SearchKindArg {
    /// Треки, артисты, альбомы и плейлисты параллельно за один запрос.
    All,
    Tracks,
    Albums,
    Artists,
    Playlists,
}

impl SearchKindArg {
    /// Виды протокола, которые надо спросить, в порядке склейки.
    #[must_use]
    fn kinds(self) -> &'static [SearchKind] {
        match self {
            Self::All => &[
                SearchKind::Tracks,
                SearchKind::Artists,
                SearchKind::Albums,
                SearchKind::Playlists,
            ],
            Self::Tracks => &[SearchKind::Tracks],
            Self::Albums => &[SearchKind::Albums],
            Self::Artists => &[SearchKind::Artists],
            Self::Playlists => &[SearchKind::Playlists],
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let paths = Paths::resolve()?;

    let Some(cmd) = cli.cmd else {
        return ui::run(&paths).await;
    };

    // `events` — не команда демона, а режим подписки: своё соединение,
    // из которого читаем бесконечно. По этой же причине идёт до
    // connect_or_spawn — демон при необходимости поднимет подписка.
    if let CliCmd::Events = cmd {
        return run_events(&paths).await;
    }

    if let CliCmd::Ping = cmd {
        return run_ping(&paths).await;
    }

    let mut client = client::Client::connect_or_spawn(&paths).await?;
    let cmd = match cmd {
        CliCmd::Events => unreachable!("обработан выше"),
        CliCmd::Play { track_id } => match track_id {
            Some(id) => Cmd::PlayTrack { track: parse_track_id(&id)? },
            // Без id просим играть то, что уже выбрано: медиа-клавиша
            // Hyprland не знает про очередь, это знает демон.
            None => Cmd::Play,
        },
        CliCmd::Pause => Cmd::Pause,
        CliCmd::Toggle => Cmd::Toggle,
        CliCmd::Stop => Cmd::Stop,
        CliCmd::Next => Cmd::Next,
        CliCmd::Prev => Cmd::Prev,
        CliCmd::Seek { seconds } => parse_seek(&seconds)?,
        CliCmd::Vol { value } => {
            let trimmed = value.trim();
            let base = if trimmed.starts_with('+') || trimmed.starts_with('-') {
                current_volume(&mut client).await?
            } else {
                0.0
            };
            parse_vol(&value, base)?
        }
        CliCmd::Eq { on, off, preset, band, json } => {
            let enabled = match (on, off) {
                (true, true) => bail!("--on и --off вместе задавать нельзя"),
                (true, false) => Some(true),
                (false, true) => Some(false),
                (false, false) => None,
            };
            let bands = match &band {
                Some(spec) => {
                    let (index, gain) = parse_band(spec)?;
                    let mut eq = current_equalizer(&mut client).await?;
                    eq[index] = gain;
                    Some(eq.to_vec())
                }
                None => None,
            };
            if enabled.is_none() && preset.is_none() && bands.is_none() {
                let payload = client.call(Cmd::State).await?;
                if json {
                    return print_payload(payload, true);
                }
                match payload {
                    Payload::State(state) => println!("{}", format_eq(&state.equalizer)),
                    _ => bail!("неожиданный ответ на State"),
                }
                return Ok(());
            }
            let payload = client.call(Cmd::Equalizer { enabled, preset, bands }).await?;
            return print_payload(payload, json);
        }
        CliCmd::Status { json } => return print_payload(client.call(Cmd::State).await?, json),
        CliCmd::Providers { json } => return print_payload(client.call(Cmd::Providers).await?, json),
        CliCmd::Library { provider, json } => {
            let provider = resolve_provider(&mut client, provider.as_deref()).await?;
            return print_payload(client.call(Cmd::Library { provider }).await?, json);
        }
        CliCmd::Home { provider, refresh, json } => {
            let provider = resolve_provider(&mut client, provider.as_deref()).await?;
            return print_payload(client.call(Cmd::Home { provider, refresh }).await?, json);
        }
        CliCmd::HomeMore { cursor, provider, json } => {
            // Курсором владеет демон и он помнит своего провайдера:
            // сохранённый источник каталога здесь ни при чём, поэтому
            // разбирается только явный флаг (`all` — «без провайдера»).
            let provider = provider.as_deref().and_then(parse_provider_flag);
            let cmd = Cmd::HomeMore { provider, cursor };
            return print_payload(client.call(cmd).await?, json);
        }
        CliCmd::Radio { track } => Cmd::PlayRadio { track: parse_track_id(&track)? },
        CliCmd::Liked { json } => return print_payload(client.call(Cmd::Liked { provider: None }).await?, json),
        CliCmd::Rate { track, rating } => Cmd::Rate {
            track: parse_track_id(&track)?,
            rating: parse_rating(&rating)?,
        },
        CliCmd::Ratings { json } => return print_payload(client.call(Cmd::Ratings).await?, json),
        CliCmd::Source { arg, json } => {
            let cmd = match arg {
                Some(arg) => Cmd::SetCatalogSource {
                    source: tmus_core::protocol::CatalogSource { provider: parse_source_arg(&arg)? },
                },
                None => Cmd::GetCatalogSource,
            };
            return print_payload(client.call(cmd).await?, json);
        }
        CliCmd::LibraryTracks { playlist_id, refresh, json } => {
            let cmd = Cmd::LibraryTracks { playlist: parse_playlist_id(&playlist_id)?, refresh };
            return print_payload(client.call(cmd).await?, json);
        }
        CliCmd::LibraryTracksMore { playlist_id, json } => {
            // Тот же Cmd, что и первая страница: курсор догрузки хранит
            // демон, клиенту достаточно составного id плейлиста.
            let cmd = Cmd::LibraryTracksPage { playlist: parse_playlist_id(&playlist_id)? };
            return print_payload(client.call(cmd).await?, json);
        }
        CliCmd::Loop { mode } => Cmd::SetLoop { mode: parse_loop(&mode)? },
        CliCmd::Shuffle { mode } => match parse_shuffle(&mode)? {
            Some(shuffle) => Cmd::SetShuffle { shuffle },
            None => {
                let current = match client.call(Cmd::State).await? {
                    Payload::State(state) => state.shuffle,
                    _ => false,
                };
                Cmd::SetShuffle { shuffle: !current }
            }
        },
        CliCmd::Queue { json } => return print_payload(client.call(Cmd::Queue).await?, json),
        CliCmd::QueueGoto { index } => {
            return print_payload(client.call(Cmd::QueueGoto { index }).await?, false)
        }
        CliCmd::QueueNext { tracks } => {
            let ids = parse_track_id_csv(&tracks)?;
            Cmd::QueueInsertNext { tracks: ids }
        }
        CliCmd::QueueAppend { tracks } => {
            let ids = parse_track_id_csv(&tracks)?;
            Cmd::QueueAppend { tracks: ids }
        }
        CliCmd::QueueRm { index } => Cmd::QueueRemove { index },
        CliCmd::QueueMove { from, to } => Cmd::QueueMove { from, to },
        CliCmd::QueueClear => Cmd::QueueClear,
        CliCmd::QueueSave { title, json } => {
            let payload = client.call(Cmd::QueueSave { title }).await?;
            return print_payload(payload, json);
        }
        CliCmd::Search { query, kind, provider, json } => {
            let provider = resolve_provider(&mut client, provider.as_deref()).await?;
            return run_search(&mut client, &query, kind, provider, json).await;
        }
        CliCmd::Suggest { query, provider, json } => {
            let provider = resolve_provider(&mut client, provider.as_deref()).await?;
            let cmd = Cmd::Suggest { query, provider };
            return print_payload(client.call(cmd).await?, json);
        }
        CliCmd::Artist { artist_id, refresh, json } => {
            let cmd = Cmd::Artist { artist: parse_artist_id(&artist_id)?, refresh };
            return print_payload(client.call(cmd).await?, json);
        }
        CliCmd::ArtistTracksMore { artist_id, json } => {
            let cmd = Cmd::ArtistTracksMore { artist: parse_artist_id(&artist_id)? };
            return print_payload(client.call(cmd).await?, json);
        }
        CliCmd::ArtistFeed { artist_id, kind, json } => {
            let cmd = Cmd::ArtistFeed {
                artist: parse_artist_id(&artist_id)?,
                kind: kind.into(),
            };
            return print_payload(client.call(cmd).await?, json);
        }
        CliCmd::ArtistResolve { track, name, provider, json } => {
            if track.is_none() && name.is_none() {
                bail!("укажите --track <provider>:<id> или --name <имя>");
            }
            let track = track.as_deref().map(parse_track_id).transpose()?;
            let provider = match provider.as_deref() {
                Some(flag) => parse_provider_flag(flag),
                None => None,
            };
            let cmd = Cmd::ArtistResolve { track, name, provider };
            return print_payload(client.call(cmd).await?, json);
        }
        CliCmd::FindAlt { track, json } => {
            let cmd = Cmd::FindAlt { track: parse_track_id(&track)? };
            return print_payload(client.call(cmd).await?, json);
        }
        CliCmd::Lyrics { track, json } => {
            let cmd = Cmd::Lyrics { track: parse_track_id(&track)? };
            return print_payload(client.call(cmd).await?, json);
        }
        CliCmd::Recommend { provider, refresh, json } => {
            let provider = resolve_provider(&mut client, provider.as_deref()).await?;
            let cmd = Cmd::Recommend { provider, refresh };
            return print_payload(client.call(cmd).await?, json);
        }
        CliCmd::PlayContext { tracks, start } => {
            let ids = tracks
                .split(',')
                .map(|s| parse_track_id(s.trim()))
                .collect::<Result<Vec<_>>>()?;
            if ids.is_empty() {
                bail!("пустой список треков: укажите хотя бы один prov:id");
            }
            if start >= ids.len() {
                bail!("--start ({start}) выходит за пределы списка из {} треков", ids.len());
            }
            Cmd::PlayContext { tracks: ids, start }
        }
        CliCmd::PlayPlaylist { playlist_id, track } => Cmd::PlayPlaylist {
            playlist: parse_playlist_id(&playlist_id)?,
            track: track.as_deref().map(parse_track_id).transpose()?,
        },
        CliCmd::Pl(action) => return run_pl(&mut client, action).await,
        CliCmd::Cache(cache) => match cache {
            CacheCmd::Stats { json } => return print_payload(client.call(Cmd::CacheStats).await?, json),
            CacheCmd::Pin { track_id } => {
                Cmd::CachePin { tracks: vec![parse_track_id(&track_id)?] }
            }
            CacheCmd::Unpin { track_id } => {
                Cmd::CacheUnpin { tracks: vec![parse_track_id(&track_id)?] }
            }
            CacheCmd::Gc => Cmd::CacheGc,
            CacheCmd::Warm { playlist_id } => {
                // Двухходовка: сначала треки плейлиста, затем заказ
                // фонового прогрева. Ошибка любого хода — Err в caller,
                // как у остальных подкоманд.
                let ids = match client
                    .call(Cmd::LibraryTracks { playlist: parse_playlist_id(&playlist_id)?, refresh: false })
                    .await?
                {
                    Payload::Tracks(tracks) => tracks.into_iter().map(|t| t.id).collect::<Vec<_>>(),
                    _ => anyhow::bail!("неожиданный ответ на LibraryTracks"),
                };
                let n = ids.len();
                match client.call(Cmd::CacheWarm { tracks: ids }).await? {
                    Payload::Ack(_) => {
                        println!("грею {} треков в фоне; прогресс — tmus cache stats", n);
                    }
                    _ => anyhow::bail!("неожиданный ответ на CacheWarm"),
                }
                return Ok(());
            }
        },
        CliCmd::StopDaemon => Cmd::Shutdown,
        // Обработан до connect_or_spawn; ветка для полноты match.
        CliCmd::Ping => unreachable!("обработан выше"),
    };

    print_payload(client.call(cmd).await?, false)
}

/// `tmus pl …`: действия над плейлистами. Все ходят в те же Cmd,
/// что и TUI; `new` разворачивает `Payload::PlaylistCreated` в голый
/// id — потребителю (сервису плагина) больше ничего не нужно, а id он
/// сразу передаёт в `pl add`. По умолчанию плейлист создаётся
/// локальным (смешанные провайдеры); `--provider <имя>` требует
/// нативный у конкретного клиента. `ls` переиспользует путь `library/list`
/// (`Cmd::Library`).
async fn run_pl(client: &mut client::Client, action: PlCmd) -> Result<()> {
    match action {
        PlCmd::New { title, provider, json } => {
            let payload = client.call(Cmd::PlaylistCreate { title, provider }).await?;
            if json {
                return print_payload(payload, true);
            }
            match payload {
                Payload::PlaylistCreated { playlist } => {
                    println!("{playlist}");
                    Ok(())
                }
                _ => bail!("неожиданный ответ на PlaylistCreate"),
            }
        }
        PlCmd::Add { playlist_id, track } => {
            let cmd = Cmd::PlaylistAdd {
                playlist: parse_playlist_id(&playlist_id)?,
                track: parse_track_id(&track)?,
            };
            print_payload(client.call(cmd).await?, false)
        }
        PlCmd::Rm { playlist_id, track } => {
            let cmd = Cmd::PlaylistRemove {
                playlist: parse_playlist_id(&playlist_id)?,
                track: parse_track_id(&track)?,
            };
            print_payload(client.call(cmd).await?, false)
        }
        PlCmd::Rename { playlist_id, title } => {
            let cmd = Cmd::PlaylistRename {
                playlist: parse_playlist_id(&playlist_id)?,
                title,
            };
            print_payload(client.call(cmd).await?, false)
        }
        PlCmd::RmAt { playlist_id, position } => {
            let cmd = Cmd::PlaylistRemoveAt {
                playlist: parse_playlist_id(&playlist_id)?,
                position,
            };
            print_payload(client.call(cmd).await?, false)
        }
        PlCmd::Del { playlist_id } => {
            let cmd = Cmd::PlaylistDelete { playlist: parse_playlist_id(&playlist_id)? };
            print_payload(client.call(cmd).await?, false)
        }
        PlCmd::Ls { json } => {
            let provider = resolve_provider(client, None).await?;
            print_payload(client.call(Cmd::Library { provider }).await?, json)
        }
    }
}

/// `tmus ping`: время отклика живого демона (connect + Cmd::State).
/// В отличие от остальных подкоманд НЕ автозапускает демона — смысл
/// команды в диагностике того, что уже работает; поднятый ради пинга
/// новый демон исказил бы результат. Состояние не трогает.
async fn run_ping(paths: &Paths) -> Result<()> {
    let t0 = std::time::Instant::now();
    let result = async {
        let mut client = client::Client::connect(paths).await?;
        client.call(Cmd::State).await
    }
    .await;
    match result {
        Ok(_) => {
            println!("tmusd отвечает за {} мс", t0.elapsed().as_millis());
            Ok(())
        }
        Err(e) => {
            eprintln!("tmusd не отвечает: {e}");
            Err(e)
        }
    }
}

/// Текущая громкость нужна только для относительной `vol`; отдельный
/// запрос дешевле и честнее, чем хранить состояние в клиенте, который
/// живёт полсекунды.
async fn current_volume(client: &mut client::Client) -> Result<f64> {
    Ok(match client.call(Cmd::State).await? {
        Payload::State(state) => state.volume,
        _ => 0.0,
    })
}

/// Текущие полосы нужны `--band`: демон принимает только полную
/// десятку, а клиент правит одну полосу.
async fn current_equalizer(client: &mut client::Client) -> Result<[f64; 10]> {
    Ok(match client.call(Cmd::State).await? {
        Payload::State(state) => state.equalizer.bands,
        _ => [0.0; 10],
    })
}

/// Короткий текст состояния эквалайзера: `eq off` либо
/// `eq on <preset> +5.0 +4.0 …` — все десять полос с одной десятичной
/// и ведущим знаком.
fn format_eq(eq: &EqState) -> String {
    if !eq.enabled {
        return "eq off".to_owned();
    }
    let bands = eq
        .bands
        .iter()
        .map(|g| format!("{g:+.1}"))
        .collect::<Vec<_>>()
        .join(" ");
    format!("eq on {} {bands}", eq.preset)
}

/// `"3:-4.5" → (2, -4.5)`. Полоса 1-базная (1..=10), усиление в дБ
/// −[`EQ_GAIN_LIMIT_DB`]..=[`EQ_GAIN_LIMIT_DB`]. Чистая функция ради
/// тестов: разбор аргумента не должен требовать живого демона.
fn parse_band(s: &str) -> Result<(usize, f64)> {
    let Some((raw_n, raw_gain)) = s.split_once(':') else {
        bail!("полоса: ожидается N:GAIN, например 3:-4.5, получено {s:?}")
    };
    let n: usize = raw_n
        .parse()
        .map_err(|_| anyhow::anyhow!("номер полосы: целое 1..=10, получено {raw_n:?}"))?;
    if !(1..=10).contains(&n) {
        bail!("номер полосы: 1..=10, получено {n}")
    }
    let gain: f64 = raw_gain
        .parse()
        .map_err(|_| anyhow::anyhow!("усиление: число в дБ, получено {raw_gain:?}"))?;
    if !(-EQ_GAIN_LIMIT_DB..=EQ_GAIN_LIMIT_DB).contains(&gain) {
        bail!("усиление: -{EQ_GAIN_LIMIT_DB}..={EQ_GAIN_LIMIT_DB} дБ, получено {gain}")
    }
    Ok((n - 1, gain))
}

fn print_payload(payload: Payload, json: bool) -> Result<()> {
    let text = if json {
        serde_json::to_string(&payload)?
    } else {
        format_payload(&payload)
    };
    let _ = write_stdout_line(&text)?;
    Ok(())
}

/// Короткий текст для человека. Отдельная функция, чтобы `--json`
/// оставался точным зеркалом протокола.
fn format_payload(payload: &Payload) -> String {
    match payload {
        Payload::Ack(_) => "ok".to_owned(),
        Payload::State(s) => {
            let track = s
                .track
                .as_ref()
                .map(|t| format!("{} — {}", t.artist_line(), t.title))
                .unwrap_or_else(|| "—".to_owned());
            let pos = fmt_time(s.position.map(|d| d.as_secs()));
            let dur = fmt_time(s.duration.map(|d| d.as_secs()));
            // Причина последнего сбоя воспроизведения (403 от
            // googlevideo и т.п.): без неё отказ mpv выглядел в тексте
            // как обычное «stopped» — тишина без объяснений.
            let err = s
                .last_error
                .as_deref()
                .map(|e| format!(" error={e}"))
                .unwrap_or_default();
            format!("{track} [{:?}] {pos}/{dur} vol={}{}{}", s.status, s.volume.round() as u64, if s.shuffle { " shuffle" } else { "" }, err)
        }
        Payload::Queue(q) => q
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| format!("{}: {} — {}", i, t.artist_line(), t.title))
            .collect::<Vec<_>>()
            .join("\n"),
        Payload::Tracks(tracks) => tracks
            .iter()
            .map(|t| format!("{}: {} — {}", t.id, t.artist_line(), t.title))
            .collect::<Vec<_>>()
            .join("\n"),
        Payload::Results(results) => results
            .iter()
            .map(format_search_result)
            .collect::<Vec<_>>()
            .join("\n"),
        Payload::Playlists(playlists) => playlists
            .iter()
            .map(|p| format!("{}: {}", p.id, p.title))
            .collect::<Vec<_>>()
            .join("\n"),
        Payload::Home(page) => page
            .shelves
            .iter()
            .map(|shelf| {
                let head = match &shelf.subtitle {
                    Some(s) => format!("▌{} — {}", shelf.title, s),
                    None => format!("▌{}", shelf.title),
                };
                let items =
                    shelf.items.iter().map(format_search_result).collect::<Vec<_>>().join("\n  ");
                format!("{head}\n  {items}")
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        Payload::Providers(providers) => providers
            .iter()
            .map(|p| format!("{} ({}): {:?}", p.id, p.name, p.auth))
            .collect::<Vec<_>>()
            .join("\n"),
        Payload::Catalog(s) => s.provider.clone().unwrap_or_else(|| "all".to_owned()),
        Payload::Cache(c) => format!(
            "треков {} ({:.1} МиБ), закреплено {} ({:.1} МиБ), лимит {:.1} МиБ",
            c.tracks,
            c.bytes as f64 / 1048576.0,
            c.pinned_tracks,
            c.pinned_bytes as f64 / 1048576.0,
            c.limit_bytes as f64 / 1048576.0,
        ),
        Payload::Ratings(ratings) => ratings
            .iter()
            .map(|(id, r)| format!("{id}: {r:?}"))
            .collect::<Vec<_>>()
            .join("\n"),
        // Страница плейлиста (ленивая догрузка): тот же вид, что у
        // полного Tracks, хвост помечаем курсором продолжения.
        Payload::TracksPage { tracks, next } => {
            let mut lines: Vec<String> = tracks
                .iter()
                .map(|t| format!("{}: {} — {}", t.id, t.artist_line(), t.title))
                .collect();
            if let Some(next) = next {
                lines.push(format!("… продолжение: {next}"));
            }
            lines.join("\n")
        }
        // Содержательный вид нужен только CLI `pl new`, который
        // разворачивает payload сам; здесь — просто id.
        Payload::PlaylistCreated { playlist } => playlist.to_string(),
        Payload::Artist(profile) => {
            let mut lines = vec![match &profile.subtitle {
                Some(sub) => format!("{} ({}) — {}", profile.name, profile.id, sub),
                None => format!("{} ({})", profile.name, profile.id),
            }];
            if !profile.top_tracks.is_empty() {
                lines.push(format!("Треки ({}):", profile.top_tracks.len()));
                for t in &profile.top_tracks {
                    lines.push(format!("  {}: {} — {}", t.id, t.artist_line(), t.title));
                }
            }
            if !profile.releases.is_empty() {
                lines.push(format!("Релизы ({}):", profile.releases.len()));
                for r in &profile.releases {
                    lines.push(format!("  {}: {} [{:?}]", r.id, r.title, r.kind));
                }
            }
            if !profile.related_artists.is_empty() {
                lines.push(format!("Похожие ({}):", profile.related_artists.len()));
                for a in &profile.related_artists {
                    lines.push(format!("  {}: {}", a.id, a.name));
                }
            }
            lines.join("\n")
        }
        Payload::ArtistResolved(resolved) => match &resolved.artist.subtitle {
            Some(sub) => format!("{}: {} ({})", resolved.artist.id, resolved.artist.name, sub),
            None => format!("{}: {}", resolved.artist.id, resolved.artist.name),
        },
        Payload::Recommend(feed) => {
            let mut lines = vec![format!(
                "Вкус: кэш {}, лайков {}, прослушано {}, YTM {}% / SC {}%",
                feed.summary.cached_count,
                feed.summary.liked_count,
                feed.summary.played_count,
                feed.summary.ytm_share,
                feed.summary.sc_share,
            )];
            if !feed.personal_mix.is_empty() {
                lines.push(format!("Personal Mix ({}):", feed.personal_mix.len()));
                for r in feed.personal_mix.iter().take(10) {
                    lines.push(format!(
                        "  {} [{}]: {} — {} ({})",
                        r.track.id, r.score, r.track.artist_line(), r.track.title, r.reason
                    ));
                }
            }
            if !feed.discover_unheard.is_empty() {
                lines.push(format!("Discover ({}):", feed.discover_unheard.len()));
                for r in feed.discover_unheard.iter().take(10) {
                    lines.push(format!(
                        "  {} [{}]: {} — {} ({})",
                        r.track.id, r.score, r.track.artist_line(), r.track.title, r.reason
                    ));
                }
            }
            if !feed.forgotten_gems.is_empty() {
                lines.push(format!("Vault Gems ({}):", feed.forgotten_gems.len()));
                for r in feed.forgotten_gems.iter().take(5) {
                    lines.push(format!("  {}: {} — {}", r.track.id, r.track.artist_line(), r.track.title));
                }
            }
            lines.join("\n")
        }
        Payload::Suggestions(sug) => {
            let mut lines = sug.queries.clone();
            for item in &sug.items {
                lines.push(format!("  {}", format_search_result(item)));
            }
            lines.join("\n")
        }
        Payload::Lyrics(lyrics) => match (&lyrics.text, &lyrics.source) {
            (Some(text), Some(src)) => format!("{text}\n\n— {src}"),
            (Some(text), None) => text.clone(),
            (None, _) => "Текст песни не найден".to_owned(),
        },
    }
}

/// Формат одного элемента полки/выдачи: общий у `Results` и полок `Home`,
/// чтобы лента выглядела как продолжение поиска.
fn format_search_result(r: &tmus_core::model::SearchResult) -> String {
    match r {
        tmus_core::model::SearchResult::Track(t) => {
            format!("{}: {} — {}", t.id, t.artist_line(), t.title)
        }
        tmus_core::model::SearchResult::Album(p) | tmus_core::model::SearchResult::Playlist(p) => {
            format!("{}: {}", p.id, p.title)
        }
        tmus_core::model::SearchResult::Artist { provider, id, name, subtitle, .. } => match subtitle {
            Some(sub) => format!("{provider}:{id}: {name} ({sub})"),
            None => format!("{provider}:{id}: {name}"),
        },
    }
}

fn write_stdout_line(line: &str) -> std::io::Result<bool> {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    match writeln!(out, "{line}").and_then(|()| out.flush()) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(false),
        Err(err) => Err(err),
    }
}

async fn run_events(paths: &Paths) -> Result<()> {
    let mut rx = client::Client::subscribe(paths).await?;
    loop {
        tokio::select! {
            event = rx.recv() => {
                let Some(event) = event else { break };
                let line = serde_json::to_string(&event)?;
                if !write_stdout_line(&line)? {
                    break;
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(2)) => {
                if !write_stdout_line(KEEPALIVE_LINE)? {
                    break;
                }
            }
        }
    }
    Ok(())
}

/// `"<provider>:<id>"`. Деление по ПЕРВОМУ двоеточию: id у провайдеров
/// бывает с двоеточием внутри (`video:abc`).
pub fn parse_track_id(s: &str) -> Result<TrackId> {
    let (provider, id) = split_provider(s)?;
    Ok(TrackId::new(provider, id))
}

fn parse_track_id_csv(s: &str) -> Result<Vec<TrackId>> {
    let ids = s
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(parse_track_id)
        .collect::<Result<Vec<_>>>()?;
    if ids.is_empty() {
        bail!("пустой список треков: укажите хотя бы один prov:id");
    }
    Ok(ids)
}

pub fn parse_playlist_id(s: &str) -> Result<PlaylistId> {
    let (provider, id) = split_provider(s)?;
    Ok(PlaylistId::new(provider, id))
}

pub fn parse_artist_id(s: &str) -> Result<ArtistId> {
    let (provider, id) = split_provider(s)?;
    Ok(ArtistId::new(provider, id))
}

fn split_provider(s: &str) -> Result<(ProviderId, String)> {
    let Some((name, id)) = s.split_once(':') else {
        bail!("ожидался идентификатор вида <provider>:<id>, получено {s:?}");
    };
    if id.is_empty() {
        bail!("пустой идентификатор после префикса провайдера: {s:?}");
    }
    let provider = ProviderId::from_name(name).ok_or_else(|| {
        let known = ProviderId::ALL.iter().map(|p| p.as_str()).collect::<Vec<_>>().join(", ");
        anyhow::anyhow!("неизвестный провайдер {name:?}; известны: {known}")
    })?;
    Ok((provider, id.to_owned()))
}

fn parse_finite_f64(raw: &str, what: &str) -> Result<f64> {
    let val: f64 = raw.parse()?;
    if !val.is_finite() {
        bail!("недопустимое значение {what}: {raw:?}");
    }
    Ok(val)
}

/// Знак решает режим: `"+15"`/`"-15"` — сдвиг от текущей позиции,
/// `"90"` — абсолютная позиция от начала.
pub fn parse_seek(s: &str) -> Result<Cmd> {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix('+') {
        return Ok(Cmd::SeekBy { delta: parse_finite_f64(rest, "сдвига")? });
    }
    if let Some(rest) = s.strip_prefix('-') {
        return Ok(Cmd::SeekBy { delta: -parse_finite_f64(rest, "сдвига")? });
    }
    let secs = parse_finite_f64(s, "позиции")?;
    let position = Duration::try_from_secs_f64(secs)
        .map_err(|_| anyhow::anyhow!("позиция вне допустимого диапазона: {s:?}"))?;
    Ok(Cmd::Seek { position })
}

/// `"+5"`/`"-5"` считаются от текущей и зажимаются в 0..100, `"40"` —
/// абсолютное значение.
pub fn parse_vol(s: &str, current: f64) -> Result<Cmd> {
    let s = s.trim();
    let value = if let Some(rest) = s.strip_prefix('+') {
        (current + parse_finite_f64(rest, "громкости")?).clamp(0.0, 100.0)
    } else if let Some(rest) = s.strip_prefix('-') {
        (current - parse_finite_f64(rest, "громкости")?).clamp(0.0, 100.0)
    } else {
        parse_finite_f64(s, "громкости")?.clamp(0.0, 100.0)
    };
    Ok(Cmd::SetVolume { volume: value })
}

fn parse_source_arg(s: &str) -> Result<Option<String>> {
    if s == "all" {
        Ok(None)
    } else {
        Ok(Some(s.to_owned()))
    }
}

fn parse_provider_flag(s: &str) -> Option<String> {
    (s != "all").then(|| s.to_owned())
}

async fn resolve_provider(
    client: &mut client::Client,
    flag: Option<&str>,
) -> Result<Option<String>> {
    match flag {
        Some(flag) => Ok(parse_provider_flag(flag)),
        None => Ok(match client.call(Cmd::GetCatalogSource).await? {
            Payload::Catalog(source) => source.provider,
            _ => None,
        }),
    }
}

/// Один вид — один запрос, ответ демона печатаем как есть: форма payload
/// не должна зависеть от того, задан `--kind` явно или нет. `all` —
/// столько запросов, сколько видов, с тем же провайдером и запросом;
/// склейка здесь, а не в демоне: демон ищет строго в рамках вида, и
/// расширять протокол ради сахара незачем.
async fn run_search(
    client: &mut client::Client,
    query: &str,
    kind: SearchKindArg,
    provider: Option<String>,
    json: bool,
) -> Result<()> {
    let kinds = kind.kinds();
    let payload = if let [only] = kinds {
        client
            .call(Cmd::Search { query: query.to_owned(), kind: *only, provider })
            .await?
    } else {
        client
            .call(Cmd::SearchMulti {
                query: query.to_owned(),
                kinds: kinds.to_vec(),
                provider,
            })
            .await?
    };
    print_payload(payload, json)
}

fn parse_loop(s: &str) -> Result<LoopMode> {
    match s {
        "none" => Ok(LoopMode::None),
        "track" => Ok(LoopMode::Track),
        "queue" => Ok(LoopMode::Queue),
        _ => bail!("режим повтора: none|track|queue, получено {s:?}"),
    }
}

/// Слово оценки команды `rate`. Отдельная функция ради тестов: разбор
/// аргумента не должен требовать живого демона.
fn parse_rating(s: &str) -> Result<Rating> {
    match s {
        "like" => Ok(Rating::Liked),
        "dislike" => Ok(Rating::Disliked),
        "none" => Ok(Rating::None),
        _ => bail!("оценка: like|dislike|none, получено {s:?}"),
    }
}

fn parse_shuffle(s: &str) -> Result<Option<bool>> {
    match s {
        "on" => Ok(Some(true)),
        "off" => Ok(Some(false)),
        "toggle" => Ok(None),
        _ => bail!("режим шафла: on|off|toggle, получено {s:?}"),
    }
}

/// `187 с → "3:07"`, `3723 с → "1:02:03"`. `None` — длительность
/// неизвестна провайдеру.
pub fn fmt_time(secs: Option<u64>) -> String {
    let Some(secs) = secs else { return "--:--".to_owned() };
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        // Минуты без ведущего нуля: acceptance задаёт «3:07».
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_id_splits_at_first_colon() {
        let id = parse_track_id("ytmusic:abc").expect("valid");
        assert_eq!(id.provider, ProviderId::YTMUSIC);
        assert_eq!(id.id, "abc");

        // Внутренние двоеточия — часть id, а не структура.
        let nested = parse_track_id("ytmusic:video:abc").expect("valid");
        assert_eq!(nested.id, "video:abc");
    }

    #[test]
    fn unknown_provider_error_lists_known() {
        let err = parse_track_id("nosuch:abc").expect_err("must fail");
        let text = err.to_string();
        assert!(text.contains("nosuch"), "текст: {text}");
        assert!(text.contains("ytmusic"), "текст: {text}");
        assert!(text.contains("soundcloud"), "текст: {text}");
    }

    #[test]
    fn signed_seek_is_relative_bare_is_absolute() {
        assert!(matches!(parse_seek("+15").expect("ok"), Cmd::SeekBy { delta } if delta == 15.0));
        assert!(matches!(parse_seek("-15").expect("ok"), Cmd::SeekBy { delta } if delta == -15.0));
        assert!(matches!(parse_seek("90").expect("ok"), Cmd::Seek { position } if position == Duration::from_secs(90)));
    }

    #[test]
    fn signed_volume_is_relative_and_clamped() {
        assert!(matches!(parse_vol("+5", 10.0).expect("ok"), Cmd::SetVolume { volume } if volume == 15.0));
        assert!(matches!(parse_vol("-5", 10.0).expect("ok"), Cmd::SetVolume { volume } if volume == 5.0));
        // Зажим на границах: громкость не уходит за 0 и 100.
        assert!(matches!(parse_vol("+5", 99.0).expect("ok"), Cmd::SetVolume { volume } if volume == 100.0));
        assert!(matches!(parse_vol("-5", 3.0).expect("ok"), Cmd::SetVolume { volume } if volume == 0.0));
        assert!(matches!(parse_vol("40", 10.0).expect("ok"), Cmd::SetVolume { volume } if volume == 40.0));
    }

    #[test]
    fn vol_and_seek_negative_values_are_values_not_flags() {
        // Регрессия 19.09: `tmus vol -5` падал «unexpected argument»,
        // потому что clap разбирал минус как флаг — vol-down панели
        // был мёртв, громкость росла, но не падала.
        let vol = Cli::try_parse_from(["tmus", "vol", "-5"]).expect("минус — значение, не флаг");
        assert!(matches!(vol.cmd, Some(CliCmd::Vol { value }) if value == "-5"));
        let seek = Cli::try_parse_from(["tmus", "seek", "-30"]).expect("минус — значение, не флаг");
        assert!(matches!(seek.cmd, Some(CliCmd::Seek { seconds }) if seconds == "-30"));
    }

    #[test]
    fn source_arg_maps_all_to_none_else_provider() {
        assert_eq!(parse_source_arg("all").expect("ok"), None);
        assert_eq!(parse_source_arg("ytmusic").expect("ok"), Some("ytmusic".to_owned()));
    }

    #[test]
    fn provider_flag_maps_all_to_none_else_provider() {
        assert_eq!(parse_provider_flag("all"), None);
        assert_eq!(parse_provider_flag("soundcloud"), Some("soundcloud".to_owned()));
    }

    #[test]
    fn library_tracks_subcommand_parses_explicit_refresh() {
        for (args, expected_refresh) in [
            (vec!["tmus", "library-tracks", "local:liked", "--json"], false),
            (vec!["tmus", "library-tracks", "local:liked", "--refresh", "--json"], true),
        ] {
            match Cli::try_parse_from(args).expect("valid playlist read").cmd {
                Some(CliCmd::LibraryTracks { playlist_id, refresh, json }) => {
                    assert_eq!(playlist_id, "local:liked");
                    assert_eq!(refresh, expected_refresh);
                    assert!(json);
                }
                _ => panic!("expected library-tracks"),
            }
        }
    }

    /// Контракт `home`: провайдер и json — флаги, оба по умолчанию пусты.
    #[test]
    fn home_subcommand_parses_flags() {
        match Cli::try_parse_from(["tmus", "home"]).expect("valid").cmd {
            Some(CliCmd::Home { provider, refresh, json }) => {
                assert_eq!(provider, None);
                assert!(!json);
                assert!(!refresh);
            }
            _ => panic!("ожидалась подкоманда home"),
        }
        match Cli::try_parse_from(["tmus", "home", "--provider", "ytmusic", "--refresh", "--json"])
            .expect("valid")
            .cmd
        {
            Some(CliCmd::Home { provider, refresh, json }) => {
                assert_eq!(provider.as_deref(), Some("ytmusic"));
                assert!(json);
                assert!(refresh);
            }
            _ => panic!("ожидалась подкоманда home с флагами"),
        }
    }

    /// Контракт `queue-goto`: индекс позиционный, 0-базный, без флагов.
    #[test]
    fn queue_goto_parses_index() {
        match Cli::try_parse_from(["tmus", "queue-goto", "3"]).expect("valid").cmd {
            Some(CliCmd::QueueGoto { index }) => assert_eq!(index, 3),
            _ => panic!("ожидалась подкоманда queue-goto"),
        }
        assert!(Cli::try_parse_from(["tmus", "queue-goto", "x"]).is_err());
    }

    #[test]
    fn loop_mode_parses_three_names_only() {
        assert_eq!(parse_loop("none").expect("ok"), LoopMode::None);
        assert_eq!(parse_loop("track").expect("ok"), LoopMode::Track);
        assert_eq!(parse_loop("queue").expect("ok"), LoopMode::Queue);
        assert!(parse_loop("forever").is_err());
    }

    #[test]
    fn rating_parses_three_names_only() {
        assert_eq!(parse_rating("like").expect("ok"), Rating::Liked);
        assert_eq!(parse_rating("dislike").expect("ok"), Rating::Disliked);
        assert_eq!(parse_rating("none").expect("ok"), Rating::None);
        assert!(parse_rating("liked").is_err());
        assert!(parse_rating("").is_err());
    }

    /// Контракт команды `rate`: track в формате TrackId, rating словом.
    #[test]
    fn rate_subcommand_parses_track_and_rating() {
        let cmd = Cli::try_parse_from(["tmus", "rate", "ytmusic:abc", "dislike"]).expect("valid");
        match cmd.cmd {
            Some(CliCmd::Rate { track, rating }) => {
                assert_eq!(parse_track_id(&track).expect("valid").id, "abc");
                assert_eq!(parse_rating(&rating).expect("valid"), Rating::Disliked);
            }
            _ => panic!("ожидалась подкоманда rate"),
        }
        // rating — свободная строка, невалидное слово ловит parse_rating
        // уже после разбора argv (как у loop/shuffle).
        assert!(parse_rating("meh").is_err());
    }

    /// Контракт `pl`: подкоманды, id-строки доходят до тех же
    /// парсеров, что и у соседних команд; `ls` знает `--json`.
    #[test]
    fn pl_subcommands_parse_ids_title_and_json_flag() {
        match Cli::try_parse_from(["tmus", "pl", "new", "Chill"]).expect("valid").cmd {
            Some(CliCmd::Pl(PlCmd::New { title, provider, json })) => {
                assert_eq!(title, "Chill");
                // По умолчанию — локальный плейлист приложения.
                assert_eq!(provider, None);
                assert!(!json);
            }
            _ => panic!("ожидалась подкоманда pl new"),
        }
        match Cli::try_parse_from(["tmus", "pl", "new", "Chill", "--provider", "ytmusic", "--json"])
            .expect("valid")
            .cmd
        {
            Some(CliCmd::Pl(PlCmd::New { provider, json, .. })) => {
                assert_eq!(provider.as_deref(), Some("ytmusic"));
                assert!(json);
            }
            _ => panic!("ожидалась подкоманда pl new с провайдером"),
        }
        match Cli::try_parse_from(["tmus", "pl", "add", "ytmusic:PL1", "ytmusic:abc"])
            .expect("valid")
            .cmd
        {
            Some(CliCmd::Pl(PlCmd::Add { playlist_id, track })) => {
                assert_eq!(parse_playlist_id(&playlist_id).expect("valid").id, "PL1");
                assert_eq!(parse_track_id(&track).expect("valid").id, "abc");
            }
            _ => panic!("ожидалась подкоманда pl add"),
        }
        match Cli::try_parse_from(["tmus", "pl", "rm", "ytmusic:PL1", "ytmusic:abc"])
            .expect("valid")
            .cmd
        {
            Some(CliCmd::Pl(PlCmd::Rm { playlist_id, track })) => {
                assert_eq!(parse_playlist_id(&playlist_id).expect("valid").id, "PL1");
                assert_eq!(parse_track_id(&track).expect("valid").id, "abc");
            }
            _ => panic!("ожидалась подкоманда pl rm"),
        }
        match Cli::try_parse_from(["tmus", "pl", "rename", "local:1", "New name"])
            .expect("valid")
            .cmd
        {
            Some(CliCmd::Pl(PlCmd::Rename { playlist_id, title })) => {
                assert_eq!(parse_playlist_id(&playlist_id).expect("valid").id, "1");
                assert_eq!(title, "New name");
            }
            _ => panic!("ожидалась подкоманда pl rename"),
        }
        match Cli::try_parse_from(["tmus", "pl", "rm-at", "local:1", "3"]).expect("valid").cmd {
            Some(CliCmd::Pl(PlCmd::RmAt { playlist_id, position })) => {
                assert_eq!(parse_playlist_id(&playlist_id).expect("valid").id, "1");
                assert_eq!(position, 3);
            }
            _ => panic!("ожидалась подкоманда pl rm-at"),
        }
        assert!(Cli::try_parse_from(["tmus", "pl", "rm-at", "local:1", "x"]).is_err());
        match Cli::try_parse_from(["tmus", "pl", "del", "ytmusic:PL1"]).expect("valid").cmd {
            Some(CliCmd::Pl(PlCmd::Del { playlist_id })) => {
                assert_eq!(parse_playlist_id(&playlist_id).expect("valid").id, "PL1");
            }
            _ => panic!("ожидалась подкоманда pl del"),
        }
        for (args, json) in [
            (vec!["tmus", "pl", "ls"], false),
            (vec!["tmus", "pl", "ls", "--json"], true),
        ] {
            match Cli::try_parse_from(args).expect("valid").cmd {
                Some(CliCmd::Pl(PlCmd::Ls { json: got })) => assert_eq!(got, json),
                _ => panic!("ожидалась подкоманда pl ls"),
            }
        }
        // Незнакомый провайдер ловится тем же парсером id, что и везде.
        assert!(parse_playlist_id("nosuch:PL").is_err());
    }

    #[test]
    fn shuffle_parses_on_off_toggle() {
        assert_eq!(parse_shuffle("on").expect("ok"), Some(true));
        assert_eq!(parse_shuffle("off").expect("ok"), Some(false));
        assert_eq!(parse_shuffle("toggle").expect("ok"), None);
        assert!(parse_shuffle("maybe").is_err());
    }

    /// Контракт `--kind`: три вида плюс `all`, по умолчанию — треки.
    #[test]
    fn search_kind_flag_tokens_and_default() {
        let kind = |args: &[&str]| match Cli::try_parse_from(args).expect("valid").cmd {
            Some(CliCmd::Search { kind, .. }) => kind,
            _ => panic!("ожидалась подкоманда search"),
        };

        assert!(matches!(kind(&["tmus", "search", "test"]), SearchKindArg::Tracks));
        assert!(matches!(kind(&["tmus", "search", "test", "--kind", "tracks"]), SearchKindArg::Tracks));
        assert!(matches!(kind(&["tmus", "search", "test", "--kind", "albums"]), SearchKindArg::Albums));
        assert!(matches!(kind(&["tmus", "search", "test", "--kind", "artists"]), SearchKindArg::Artists));
        assert!(matches!(kind(&["tmus", "search", "test", "--kind", "playlists"]), SearchKindArg::Playlists));
        // `all` — четыре вида в порядке склейки.
        assert!(matches!(kind(&["tmus", "search", "test", "--kind", "all"]), SearchKindArg::All));
        let all: &[SearchKind] = &[
            SearchKind::Tracks,
            SearchKind::Artists,
            SearchKind::Albums,
            SearchKind::Playlists,
        ];
        assert_eq!(SearchKindArg::All.kinds(), all);
    }

    #[test]
    fn phase3_subcommands_parse_correctly() {
        assert!(matches!(
            Cli::try_parse_from(["tmus", "queue-next", "ytmusic:a,soundcloud:b"]).unwrap().cmd,
            Some(CliCmd::QueueNext { .. })
        ));
        assert!(matches!(
            Cli::try_parse_from(["tmus", "queue-append", "ytmusic:a"]).unwrap().cmd,
            Some(CliCmd::QueueAppend { .. })
        ));
        assert!(matches!(
            Cli::try_parse_from(["tmus", "queue-rm", "2"]).unwrap().cmd,
            Some(CliCmd::QueueRm { index: 2 })
        ));
        assert!(matches!(
            Cli::try_parse_from(["tmus", "queue-move", "3", "1"]).unwrap().cmd,
            Some(CliCmd::QueueMove { from: 3, to: 1 })
        ));
        assert!(matches!(
            Cli::try_parse_from(["tmus", "queue-clear"]).unwrap().cmd,
            Some(CliCmd::QueueClear)
        ));
        assert!(matches!(
            Cli::try_parse_from(["tmus", "queue-save", "Night Mix", "--json"]).unwrap().cmd,
            Some(CliCmd::QueueSave { json: true, .. })
        ));
        assert!(matches!(
            Cli::try_parse_from(["tmus", "suggest", "dary", "--json"]).unwrap().cmd,
            Some(CliCmd::Suggest { json: true, .. })
        ));
        assert!(matches!(
            Cli::try_parse_from(["tmus", "artist-feed", "soundcloud:1464335983", "--kind", "reposts", "--json"]).unwrap().cmd,
            Some(CliCmd::ArtistFeed { kind: ArtistFeedKindArg::Reposts, json: true, .. })
        ));
        assert!(matches!(
            Cli::try_parse_from(["tmus", "find-alt", "ytmusic:8Ll8jLFzRfo", "--json"]).unwrap().cmd,
            Some(CliCmd::FindAlt { json: true, .. })
        ));
        assert!(matches!(
            Cli::try_parse_from(["tmus", "lyrics", "ytmusic:8Ll8jLFzRfo", "--json"]).unwrap().cmd,
            Some(CliCmd::Lyrics { json: true, .. })
        ));
        assert!(matches!(
            Cli::try_parse_from(["tmus", "recommend", "--refresh", "--json"]).unwrap().cmd,
            Some(CliCmd::Recommend { refresh: true, json: true, .. })
        ));
    }

    #[test]
    fn artist_subcommands_parse_ids_and_flags() {
        match Cli::try_parse_from(["tmus", "artist", "ytmusic:UCT5FQ", "--refresh", "--json"])
            .expect("artist")
            .cmd
        {
            Some(CliCmd::Artist { artist_id, refresh, json }) => {
                assert_eq!(parse_artist_id(&artist_id).expect("id").id, "UCT5FQ");
                assert!(refresh);
                assert!(json);
            }
            _ => panic!("expected artist"),
        }
        match Cli::try_parse_from(["tmus", "artist-tracks-more", "soundcloud:1464335983", "--json"])
            .expect("artist-tracks-more")
            .cmd
        {
            Some(CliCmd::ArtistTracksMore { artist_id, json }) => {
                assert_eq!(parse_artist_id(&artist_id).expect("id").id, "1464335983");
                assert!(json);
            }
            _ => panic!("expected artist-tracks-more"),
        }
        match Cli::try_parse_from([
            "tmus",
            "artist-resolve",
            "--track",
            "ytmusic:abc",
            "--name",
            "daryana",
            "--provider",
            "ytmusic",
            "--json",
        ])
        .expect("artist-resolve")
        .cmd
        {
            Some(CliCmd::ArtistResolve { track, name, provider, json }) => {
                assert_eq!(track.as_deref(), Some("ytmusic:abc"));
                assert_eq!(name.as_deref(), Some("daryana"));
                assert_eq!(provider.as_deref(), Some("ytmusic"));
                assert!(json);
            }
            _ => panic!("expected artist-resolve"),
        }
    }

    #[test]
    fn time_formatting() {
        assert_eq!(fmt_time(Some(187)), "3:07");
        assert_eq!(fmt_time(Some(3723)), "1:02:03");
        assert_eq!(fmt_time(None), "--:--");
    }

    /// Контракт `--band`: 1-базный номер в 0-базный индекс, дробное
    /// усиление, границы допустимы.
    #[test]
    fn band_parses_one_based_index_and_gain() {
        assert_eq!(parse_band("1:0").expect("ok"), (0, 0.0));
        assert_eq!(parse_band("10:+15").expect("ok"), (9, 15.0));
        assert_eq!(parse_band("3:-4.5").expect("ok"), (2, -4.5));
        // Границы обе включены.
        assert_eq!(parse_band("1:-15").expect("ok"), (0, -15.0));
    }

    #[test]
    fn band_rejects_out_of_range_and_garbage() {
        for bad in ["0:1", "11:1", "1:15.1", "1:-15.1", "1", "1:", "a:1", "1:x"] {
            let err = parse_band(bad).expect_err("must fail");
            let text = err.to_string();
            assert!(!text.is_empty(), "{bad}: пустой текст ошибки");
        }
    }

    /// Текст состояния: выключенный — две колонки, включённый — все
    /// десять полос с одной десятичной и ведущим знаком.
    #[test]
    fn eq_state_formats_on_and_off() {
        let mut eq = EqState::default();
        assert_eq!(format_eq(&eq), "eq off");
        eq.enabled = true;
        eq.preset = "Rock".to_owned();
        eq.bands = [5.0, 4.0, 2.0, 0.0, -1.0, 0.0, 0.0, 2.0, 4.0, 5.0];
        assert_eq!(
            format_eq(&eq),
            "eq on Rock +5.0 +4.0 +2.0 +0.0 -1.0 +0.0 +0.0 +2.0 +4.0 +5.0"
        );
    }

    #[test]
    fn cli_parsers_reject_non_finite_and_empty_ids() {
        assert!(parse_seek("NaN").is_err());
        assert!(parse_seek("+inf").is_err());
        assert!(parse_seek("-NaN").is_err());
        assert!(parse_vol("NaN", 50.0).is_err());
        assert!(parse_vol("+inf", 50.0).is_err());
        assert!(split_provider("ytmusic:").is_err());
        assert!(split_provider(":abc").is_err());
    }
}
