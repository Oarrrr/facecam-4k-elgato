//! The long-running supervisor: watches for the camera (hot-plug), keeps
//! ffmpeg alive with back-off, and publishes its state to the tray, the
//! control socket and desktop notifications.

use crate::config::{self, Config};
use crate::notify::Notifier;
use crate::stream::{self, Plan, Stream};
use crate::v4l2::{self, VideoNode};
use serde::{Deserialize, Serialize};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// Root-owned helper installed by the package, authorised through polkit.
pub const RELOAD_HELPER: &str = "/usr/lib/facecam-vcam/reload-v4l2loopback";
/// A stream that survives this long resets the failure back-off.
const HEALTHY_AFTER: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Streaming,
    Starting,
    Stopped,
    NoCamera,
    WaitingCamera,
    NoLoopback,
    Reloading,
    Error,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            State::Streaming => "Transmitiendo",
            State::Starting => "Iniciando…",
            State::Stopped => "Detenida (cámara lista)",
            State::NoCamera => "Detenida (cámara no conectada)",
            State::WaitingCamera => "Esperando la cámara…",
            State::NoLoopback => "Falta el dispositivo v4l2loopback",
            State::Reloading => "Reiniciando v4l2loopback…",
            State::Error => "Error (reintentando)",
        }
    }

    pub fn look(self) -> crate::icon::Look {
        use crate::icon::Look;
        match self {
            State::Streaming => Look::Streaming,
            State::Starting | State::Reloading => Look::Busy,
            State::Stopped | State::NoCamera | State::WaitingCamera => Look::Ready,
            State::NoLoopback | State::Error => Look::Error,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub state: State,
    pub wanted: bool,
    pub camera: Option<String>,
    pub camera_dev: Option<String>,
    pub loopback_dev: Option<String>,
    pub mode: Option<String>,
    pub uptime_secs: u64,
    pub error: Option<String>,
    pub warning: Option<String>,
}

impl Snapshot {
    pub fn describe(&self) -> String {
        let mut s = format!("Estado:   {}\n", self.state.label());
        if let (Some(name), Some(dev)) = (&self.camera, &self.camera_dev) {
            s += &format!("Cámara:   {name} ({dev})\n");
        } else {
            s += "Cámara:   no detectada\n";
        }
        s += &format!("Virtual:  {}\n", self.loopback_dev.as_deref().unwrap_or("no encontrada"));
        if let Some(m) = &self.mode {
            s += &format!("Modo:     {m}\n");
        }
        if self.state == State::Streaming {
            s += &format!("Activa:   {}\n", fmt_duration(self.uptime_secs));
        }
        if let Some(w) = &self.warning {
            s += &format!("Aviso:    {w}\n");
        }
        if let Some(e) = &self.error {
            s += &format!("Error:    {e}\n");
        }
        s
    }
}

pub fn fmt_duration(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min", s / 60),
        s => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

pub enum Cmd {
    Start,
    Stop,
    Toggle,
    Status(Sender<Snapshot>),
    ReloadConfig,
    ReloadLoopback,
    LoopbackReloaded(Result<(), String>),
    Quit,
}

pub struct Supervisor {
    cfg: Config,
    tx: Sender<Cmd>,
    notifier: Notifier,
    wanted: bool,
    stream: Option<Stream>,
    nodes: Vec<VideoNode>,
    camera: Option<VideoNode>,
    loopback: Option<VideoNode>,
    failures: u32,
    next_attempt: Instant,
    last_error: Option<String>,
    warning: Option<String>,
    reloading: bool,
    prev_state: Option<State>,
    notified_error: Option<String>,
}

impl Supervisor {
    pub fn new(cfg: Config, tx: Sender<Cmd>) -> Self {
        let mut s = Supervisor {
            notifier: Notifier::new(cfg.notifications),
            wanted: cfg.auto_start,
            cfg,
            tx,
            stream: None,
            nodes: Vec::new(),
            camera: None,
            loopback: None,
            failures: 0,
            next_attempt: Instant::now(),
            last_error: None,
            warning: None,
            reloading: false,
            prev_state: None,
            notified_error: None,
        };
        s.scan();
        s
    }

    pub fn poll_interval(&self) -> Duration {
        Duration::from_secs(self.cfg.poll_interval_secs.clamp(1, 60))
    }

    fn scan(&mut self) {
        self.nodes = v4l2::list_nodes();
        self.camera = v4l2::find_camera(&self.nodes, &self.cfg);
        self.loopback = v4l2::find_loopback(&self.nodes, &self.cfg);
    }

    fn backoff(&mut self) {
        let secs = 1u64 << self.failures.min(5); // 2, 4, 8, 16, 32
        self.next_attempt = Instant::now() + Duration::from_secs(secs.min(30));
    }

    /// Returns false when the daemon should exit.
    pub fn handle(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::Start => {
                self.wanted = true;
                self.failures = 0;
                self.last_error = None;
                self.next_attempt = Instant::now();
            }
            Cmd::Stop => {
                self.wanted = false;
                self.stop_stream();
            }
            Cmd::Toggle => {
                let on = self.stream.is_some() || self.wanted;
                return self.handle(if on { Cmd::Stop } else { Cmd::Start });
            }
            Cmd::Status(reply) => {
                self.tick();
                let _ = reply.send(self.snapshot());
                return true;
            }
            Cmd::ReloadConfig => match Config::load() {
                Ok(cfg) => {
                    log::info!("configuración recargada");
                    let restart = self.stream.is_some() && cfg != self.cfg;
                    self.notifier.set_enabled(cfg.notifications);
                    self.cfg = cfg;
                    if restart {
                        self.stop_stream();
                        self.next_attempt = Instant::now();
                    }
                }
                Err(e) => {
                    log::error!("configuración inválida, se mantiene la anterior: {e}");
                    self.notifier.send("Configuración inválida", &e, true);
                }
            },
            Cmd::ReloadLoopback => {
                if !self.reloading {
                    self.reload_loopback();
                }
            }
            Cmd::LoopbackReloaded(res) => {
                self.reloading = false;
                self.next_attempt = Instant::now();
                match res {
                    Ok(()) => {
                        self.last_error = None;
                        self.notifier.send("v4l2loopback reiniciado", "Dispositivo virtual recreado", false);
                    }
                    Err(e) => {
                        log::error!("no se pudo reiniciar v4l2loopback: {e}");
                        self.notifier.send("No se pudo reiniciar v4l2loopback", &e, true);
                    }
                }
            }
            Cmd::Quit => return false,
        }
        self.tick();
        true
    }

    pub fn tick(&mut self) {
        self.scan();

        if let Some(s) = self.stream.as_mut() {
            if let Some(status) = s.poll() {
                let up = s.uptime();
                self.stream = None;
                if self.camera.is_none() {
                    log::info!("ffmpeg terminó: la cámara se desconectó");
                } else {
                    let msg = stream::last_log_line().unwrap_or_else(|| format!("ffmpeg terminó ({status})"));
                    log::warn!("ffmpeg terminó ({status}) tras {:?}: {msg}", up);
                    self.failures = if up > HEALTHY_AFTER { 1 } else { self.failures + 1 };
                    self.last_error = Some(msg);
                    self.backoff();
                }
            } else if self.camera.is_none() {
                log::info!("cámara desconectada, deteniendo ffmpeg");
                self.stop_stream();
            } else {
                if s.uptime() > HEALTHY_AFTER && (self.failures > 0 || self.last_error.is_some()) {
                    self.failures = 0;
                    self.last_error = None;
                }
                let max = self.cfg.restart_after_minutes;
                if max > 0 && s.uptime() > Duration::from_secs(max * 60) {
                    log::info!("reinicio preventivo tras {max} min");
                    self.stop_stream();
                    self.next_attempt = Instant::now();
                }
            }
        }

        if !self.wanted && self.stream.is_some() {
            self.stop_stream();
        }
        if self.wanted
            && self.stream.is_none()
            && !self.reloading
            && Instant::now() >= self.next_attempt
            && self.camera.is_some()
            && self.loopback.is_some()
        {
            self.try_start();
        }
        self.notify_transitions();
    }

    fn try_start(&mut self) {
        match self.plan().and_then(|plan| {
            Stream::spawn(&self.cfg, plan).map_err(|e| format!("no se pudo ejecutar {}: {e}", self.cfg.ffmpeg.path))
        }) {
            Ok(s) => self.stream = Some(s),
            Err(e) => {
                log::error!("{e}");
                self.failures += 1;
                self.last_error = Some(e);
                self.backoff();
            }
        }
    }

    /// Probe the camera and decide the exact ffmpeg mode.
    fn plan(&mut self) -> Result<Plan, String> {
        let cam = self.camera.clone().ok_or("cámara no detectada")?;
        let lb = self.loopback.clone().ok_or("dispositivo virtual no encontrado")?;
        let c = &self.cfg.camera;

        // With auto-detection, double-check which node really captures video.
        let mut input = cam.dev.clone();
        if c.device == "auto" {
            let mut found = None;
            for n in v4l2::camera_candidates(&self.nodes, &self.cfg) {
                match v4l2::query_caps(&n.dev) {
                    Ok(caps) if caps.is_capture() => {
                        found = Some(n.dev);
                        break;
                    }
                    Ok(_) => {}
                    Err(e) => return Err(open_error(&n.dev, e)),
                }
            }
            input = found.ok_or("la cámara no expone ningún nodo de captura")?;
        }

        let formats = v4l2::enum_formats(&input).map_err(|e| open_error(&input, e))?;
        let (fmt, warning) = if formats.is_empty() && c.input_format != "auto" {
            (c.input_format.clone(), None)
        } else {
            v4l2::choose_format(&formats, &c.input_format, c.width, c.height, c.framerate)?
        };
        if let Some(w) = &warning {
            log::warn!("{w}");
        }
        self.warning = warning;
        let (out_width, out_height) = self.cfg.output_size();
        Ok(Plan {
            input,
            output: lb.dev,
            input_format: fmt,
            width: c.width,
            height: c.height,
            fps: c.framerate,
            out_width,
            out_height,
            pix_fmt: self.cfg.output.pix_fmt.clone(),
        })
    }

    fn stop_stream(&mut self) {
        if let Some(s) = self.stream.take() {
            s.stop();
        }
    }

    fn reload_loopback(&mut self) {
        self.stop_stream();
        if !std::path::Path::new(RELOAD_HELPER).exists() {
            self.notifier.send(
                "No se puede reiniciar v4l2loopback",
                "Falta el helper del paquete. Ejecutá: sudo modprobe -r v4l2loopback && sudo modprobe v4l2loopback",
                true,
            );
            return;
        }
        self.reloading = true;
        let tx = self.tx.clone();
        // pkexec blocks on the polkit password dialog; keep the loop responsive.
        std::thread::spawn(move || {
            let res = std::process::Command::new("pkexec")
                .arg(RELOAD_HELPER)
                .output()
                .map_err(|e| format!("pkexec: {e}"))
                .and_then(|o| {
                    if o.status.success() {
                        Ok(())
                    } else {
                        let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
                        Err(if err.is_empty() { format!("pkexec terminó con {}", o.status) } else { err })
                    }
                });
            let _ = tx.send(Cmd::LoopbackReloaded(res));
        });
    }

    pub fn state(&self) -> State {
        if self.reloading {
            return State::Reloading;
        }
        if let Some(s) = &self.stream {
            return if s.uptime() < Duration::from_secs(2) { State::Starting } else { State::Streaming };
        }
        match (self.wanted, self.camera.is_some(), self.loopback.is_some()) {
            (false, true, _) => State::Stopped,
            (false, false, _) => State::NoCamera,
            (true, false, _) => State::WaitingCamera,
            (true, true, false) => State::NoLoopback,
            (true, true, true) if self.last_error.is_some() => State::Error,
            (true, true, true) => State::Starting,
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            state: self.state(),
            wanted: self.wanted,
            camera: self.camera.as_ref().map(|c| c.display_name()),
            camera_dev: self
                .stream
                .as_ref()
                .map(|s| s.plan.input.display().to_string())
                .or_else(|| self.camera.as_ref().map(|c| c.dev.display().to_string())),
            loopback_dev: self.loopback.as_ref().map(|l| l.dev.display().to_string()),
            mode: self.stream.as_ref().map(|s| s.plan.summary()),
            uptime_secs: self.stream.as_ref().map(|s| s.uptime().as_secs()).unwrap_or(0),
            // A stale error is noise while ffmpeg is up again.
            error: if self.stream.is_some() { None } else { self.last_error.clone() },
            warning: self.warning.clone(),
        }
    }

    fn notify_transitions(&mut self) {
        let now = self.state();
        let prev = self.prev_state.replace(now);
        if prev == Some(now) && now != State::Error {
            return;
        }
        match now {
            State::Streaming => {
                self.notified_error = None;
                let snap = self.snapshot();
                let body = format!("{} → {}", snap.mode.unwrap_or_default(), snap.loopback_dev.unwrap_or_default());
                self.notifier.send("Cámara virtual activa", &body, false);
            }
            State::Stopped if prev == Some(State::Streaming) => {
                self.notifier.send("Cámara virtual detenida", "", false);
            }
            State::WaitingCamera if prev.is_some() => {
                self.notifier.send("Esperando la cámara", "La transmisión arranca sola al conectarla", false);
            }
            State::NoLoopback => {
                self.notifier.send(
                    "Falta el dispositivo v4l2loopback",
                    "¿Está instalado v4l2loopback-dkms para tu kernel? Probá «facecam-vcam doctor»",
                    true,
                );
            }
            State::Error => {
                if let Some(e) = self.last_error.clone() {
                    if self.notified_error.as_ref() != Some(&e) {
                        self.notifier.send("Error en la cámara virtual", &e, true);
                        self.notified_error = Some(e);
                    }
                }
            }
            _ => {}
        }
    }

    pub fn shutdown(&mut self) {
        self.stop_stream();
    }
}

fn open_error(dev: &std::path::Path, e: std::io::Error) -> String {
    match e.raw_os_error() {
        Some(libc::EACCES) | Some(libc::EPERM) => {
            format!("sin permiso para abrir {} (¿sesión logind activa o usuario en el grupo video?)", dev.display())
        }
        Some(libc::EBUSY) => format!("{} está ocupada por otra aplicación", dev.display()),
        _ => format!("{}: {e}", dev.display()),
    }
}

/// Run the supervisor loop until Quit. `publish` is called whenever the
/// snapshot changes (used to refresh the tray).
pub fn run_loop(mut sup: Supervisor, rx: Receiver<Cmd>, mut publish: impl FnMut(&Snapshot)) {
    let mut last: Option<Snapshot> = None;
    sup.tick();
    loop {
        let snap = sup.snapshot();
        // Uptime changes every second; only refresh when something visible changed.
        let changed = last.as_ref().is_none_or(|l| {
            let mut a = l.clone();
            let mut b = snap.clone();
            a.uptime_secs /= 60;
            b.uptime_secs /= 60;
            a != b
        });
        if changed {
            publish(&snap);
            last = Some(snap);
        }
        match rx.recv_timeout(sup.poll_interval()) {
            Ok(cmd) => {
                if !sup.handle(cmd) {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => sup.tick(),
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    log::info!("saliendo");
    sup.shutdown();
}

/// Where the ffmpeg log lives (shown in the tray / doctor).
pub fn log_hint() -> String {
    config::ffmpeg_log_path().display().to_string()
}
