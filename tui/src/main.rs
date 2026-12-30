use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyEventKind};
use tidetable_tui::app::{App, Load, ModeArg};
use tidetable_tui::hub::{spawn_stream, HubSource, StreamMsg, UreqHttp};
use tidetable_tui::motion;
use tidetable_tui::refresh::{Refresher, Watcher};
use tidetable_tui::review::Ticks;
use tidetable_tui::source::{LocalSource, Snapshot, SourceError};
use tidetable_tui::theme::Theme;
use tidetable_tui::ui;
use tidetable_tui::worker::{Answer, Worker};

const USAGE: &str = "usage: tidetable-tui [TODO_FILE | SLUG] [--mode auto|standard|side|bottom] [--palette NAME]\n\
                     \x20                   [--read-only] [--owner NAME] [--server URL] [--token TOKEN] [--local]\n\
                     hub: with --server (or $TIDETABLE_SERVER) the argument is the project slug,\n\
                     else $TIDETABLE_PROJECT, then .tidetable/config.json \"slug\", then a picker;\n\
                     an existing TODO_FILE wins over $TIDETABLE_SERVER, not over --server;\n\
                     prefer $TIDETABLE_TOKEN over --token, which shows up in process listings";

struct Args {
    file: Option<String>,
    mode: ModeArg,
    palette: Option<String>,
    read_only: bool,
    owner: Option<String>,
    server: Option<String>,
    token: Option<String>,
    local: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        file: None,
        mode: ModeArg::Auto,
        palette: None,
        read_only: false,
        owner: None,
        server: None,
        token: None,
        local: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--mode" => {
                let v = it.next().ok_or("--mode needs a value")?;
                a.mode = ModeArg::parse(&v).ok_or(format!("unknown mode {v:?}"))?;
            }
            "--palette" => a.palette = Some(it.next().ok_or("--palette needs a value")?),
            "--read-only" => a.read_only = true,
            "--local" => a.local = true,
            "--owner" => a.owner = Some(it.next().ok_or("--owner needs a value")?),
            "--server" => a.server = Some(it.next().ok_or("--server needs a value")?),
            "--token" => a.token = Some(it.next().ok_or("--token needs a value")?),
            "-h" | "--help" => return Err(String::new()),
            f if !f.starts_with('-') => a.file = Some(f.to_string()),
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(a)
}

fn now_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Watch and read one hub project: its event stream and the thread that asks for snapshots.
fn open_hub(
    url: &str,
    token: Option<String>,
    slug: String,
    owner: Option<String>,
) -> Result<(Receiver<StreamMsg>, Worker), String> {
    let http = UreqHttp::new(url, token.clone())?;
    let (tx, rx) = mpsc::channel();
    spawn_stream(UreqHttp::new(url, token)?, slug.clone(), tx);
    let source = HubSource::new(http, slug).with_owner(owner);
    Ok((rx, Worker::spawn(source)))
}

fn open_local(cwd: &Path, file: Option<PathBuf>, owner: Option<String>) -> Worker {
    #[cfg(feature = "core")]
    let runner = tidetable_tui::CoreRunner;
    #[cfg(not(feature = "core"))]
    let runner = tidetable_tui::CliRunner::default();
    let mut local = LocalSource::new(runner, cwd.to_path_buf()).with_owner(owner);
    if let Some(f) = file {
        local.choose(f);
    }
    Worker::spawn(local)
}

fn or_exit<T>(r: Result<T, String>) -> T {
    r.unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    })
}

/// What one refresh attempt did; `Denied` must halt the retry loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refreshed {
    /// A snapshot is on screen (or a picker was opened).
    Ok,
    /// Transient: keep the last snapshot and retry with backoff.
    Stale,
    /// 401/403: retrying cannot help.
    Denied { forbidden: bool },
    /// No data and no retry value (local failure).
    Failed,
}

/// One snapshot, or the failure to get one, into the app.
fn show(app: &mut App, result: Result<Snapshot, SourceError>, hub: bool) -> Refreshed {
    app.now_epoch = now_epoch();
    match result {
        Ok(s) => {
            app.set_snapshot(s);
            app.last_ok = Some(app.now_epoch);
            Refreshed::Ok
        }
        Err(SourceError::Pick(files)) => {
            app.load = Load::Pick(files);
            Refreshed::Ok
        }
        Err(SourceError::Auth { forbidden, message }) => {
            app.load = Load::Failed(message);
            Refreshed::Denied { forbidden }
        }
        // A hub that drops out keeps the last snapshot on screen; the footer says it is stale.
        Err(_) if hub && app.load == Load::Ready => Refreshed::Stale,
        Err(e) => {
            app.load = Load::Failed(e.to_string());
            Refreshed::Failed
        }
    }
}

/// Feed one attempt into the poll/backoff state. Local failures keep polling.
fn note(refresher: &mut Refresher, outcome: Refreshed, hub: bool, now: Instant) {
    match outcome {
        Refreshed::Denied { forbidden } => refresher.deny(forbidden),
        Refreshed::Ok => refresher.record(true, now),
        Refreshed::Stale | Refreshed::Failed => refresher.record(!hub, now),
    }
}

/// Widgets first, then tachyonfx over the finished buffer.
fn draw(f: &mut ratatui::Frame, app: &mut App) {
    ui::draw(f, app);
    let rows = app.row_rects();
    let area = f.area();
    let accent = app.theme.accent;
    app.fx
        .run(f.buffer_mut(), area, &rows, accent, Instant::now());
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(m) => {
            if !m.is_empty() {
                eprintln!("{m}");
            }
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    let (theme, warn) = Theme::select(args.palette.as_deref(), |k| std::env::var(k).ok());
    if let Some(w) = warn {
        eprintln!("{w}");
    }
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let server = tidetable_tui::slug::server(
        args.local,
        args.server.clone(),
        env("TIDETABLE_SERVER"),
        args.file.as_deref(),
    );
    let token = args.token.clone().or_else(|| env("TIDETABLE_TOKEN"));
    if let (Some(url), Some(_)) = (&server, &token) {
        let allow = env("TIDETABLE_ALLOW_HTTP");
        if let Some(w) = tidetable_tui::hub::plain_http_warning(url, allow.as_deref()) {
            eprintln!("{w}");
        }
    }

    let owner = Some(tidetable_tui::source::default_owner(args.owner.clone()));
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut projects_picker: Option<Vec<(String, String)>> = None;
    let (mut rx, mut worker) = match &server {
        Some(url) => {
            let configured = tidetable_tui::slug::resolve(
                args.file.clone(),
                env("TIDETABLE_PROJECT"),
                tidetable_tui::slug::config_slug(&cwd),
            );
            match configured {
                Some(slug) => {
                    let (rx, w) = or_exit(open_hub(url, token.clone(), slug, owner.clone()));
                    (Some(rx), Some(w))
                }
                None => {
                    // No slug anywhere: list what this token can see and let the user pick.
                    let http = or_exit(UreqHttp::new(url, token.clone()));
                    projects_picker = Some(or_exit(tidetable_tui::hub::list_projects(&http)));
                    (None, None)
                }
            }
        }
        None => {
            let file = args.file.as_ref().map(PathBuf::from);
            (None, Some(open_local(&cwd, file, owner.clone())))
        }
    };
    let hub = server.is_some();
    let mut app = App::new(theme, args.mode, Ticks::open(&cwd, args.read_only));
    app.read_only = args.read_only;
    app.motion = motion::enabled(|k| std::env::var(k).ok());
    if let Some(projects) = projects_picker.take() {
        app.load = Load::PickProjects(projects);
    }

    // ratatui::init installs a panic hook that restores the terminal, all but the mouse.
    let mut terminal = ratatui::init();
    tidetable_tui::before_panic(|| {
        let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableMouseCapture);
    });
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture);
    let _ = terminal.draw(|f| draw(f, &mut app));
    let mut refresher = Refresher::new(hub, Instant::now());
    app.want_refresh = true;
    let mut watcher = Watcher::default();
    let mut dirty = true;
    // Sticky: a change seen while a snapshot is under way needs another one after it.
    let mut pushed = false;
    let mut died = false;

    while !app.quit {
        // Repaint only when something changed: an idle TUI costs no frames.
        if dirty && terminal.draw(|f| draw(f, &mut app)).is_err() {
            break;
        }
        dirty = false;
        // Fast wake-ups only while a pulse is live or an answer is due; otherwise block for the
        // housekeeping tick.
        let busy = worker.as_ref().is_some_and(Worker::busy);
        let wait = if app.fx.live() || busy { 50 } else { 250 };
        match event::poll(Duration::from_millis(wait)) {
            Ok(true) => {
                match event::read() {
                    Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => app.on_key(k),
                    Ok(Event::Mouse(m)) => app.on_mouse(m),
                    Ok(_) => {}
                    Err(_) => break,
                }
                dirty = true;
            }
            Ok(false) => {}
            Err(_) => break,
        }

        let now = Instant::now();
        if app.fx.live() {
            dirty = true;
        }
        if let Some(rx) = &rx {
            for m in rx.try_iter() {
                match m {
                    StreamMsg::Connected => refresher.set_stream(true),
                    StreamMsg::Changed => pushed = true,
                    StreamMsg::Disconnected | StreamMsg::Unsupported => refresher.set_stream(false),
                    StreamMsg::Denied { forbidden } => {
                        refresher.set_stream(false);
                        refresher.deny(forbidden);
                    }
                }
            }
        } else if !app.snap.todo_file.is_empty() {
            if !watcher.is_for(&app.snap.todo_file) {
                watcher = Watcher::for_todo(&app.snap.todo_file);
            }
            pushed |= watcher.changed();
        }

        if let Some(f) = app.chosen.take() {
            worker = Some(open_local(&cwd, Some(f), owner.clone()));
            app.load = Load::Loading;
            app.want_refresh = true;
            dirty = true;
        }
        if let Some(slug) = app.chosen_slug.take() {
            let url = server.as_deref().unwrap_or_default();
            match open_hub(url, token.clone(), slug, owner.clone()) {
                Ok((new_rx, w)) => {
                    rx = Some(new_rx);
                    worker = Some(w);
                    app.load = Load::Loading;
                    app.want_refresh = true;
                    refresher = Refresher::new(hub, now);
                }
                Err(e) => app.load = Load::Failed(e),
            }
            dirty = true;
        }
        if let Some(w) = &mut worker {
            loop {
                match w.poll(now) {
                    Ok(Some(Answer::Snapshot(r))) => {
                        let outcome = show(&mut app, r, hub);
                        note(&mut refresher, outcome, hub, now);
                    }
                    Ok(Some(Answer::Acted(r))) => app.action_done(r),
                    Ok(None) => break,
                    Err(_) => {
                        died = true;
                        break;
                    }
                }
                dirty = true;
            }
            if died {
                break;
            }
            if let Some(action) = app.take_action() {
                w.act(action, now);
            }
            if !w.busy() && (app.want_refresh || refresher.due(now, pushed)) {
                app.want_refresh = false;
                pushed = false;
                w.snapshot(now);
            }
            if app.set_waiting(w.waiting(now).map(|d| d.as_secs())) {
                app.now_epoch = now_epoch();
                dirty = true;
            }
        }
        let conn = refresher.conn(Instant::now());
        if conn != app.conn {
            app.conn = conn;
            app.now_epoch = now_epoch();
            dirty = true;
        }
    }
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableMouseCapture);
    ratatui::restore();
    if let Some(a) = &app.running {
        eprintln!("quit before {a} was answered; check whether it went through");
    }
    if died {
        eprintln!("internal error: the thread that reads the tasks stopped");
        std::process::exit(1);
    }
}
