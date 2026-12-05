//! facecam-vcam — Elgato Facecam / Facecam 4K as a browser-friendly virtual
//! webcam (v4l2loopback) on Arch Linux + Wayland.

mod config;
mod daemon;
mod icon;
mod ipc;
mod notify;
mod stream;
mod tray;
mod v4l2;

use config::Config;
use daemon::{Cmd, Snapshot, State, Supervisor};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::mpsc;

const HELP: &str = "\
facecam-vcam — Elgato Facecam como cámara virtual (v4l2loopback) para Wayland

USO:
    facecam-vcam [run] [--no-tray]   Demonio con ícono en la bandeja (por defecto)
    facecam-vcam start|stop|toggle   Controla el demonio en ejecución
    facecam-vcam status              Estado actual (código 0 = transmitiendo)
    facecam-vcam reload              Recarga config.toml
    facecam-vcam reload-loopback     Recrea /dev/videoN virtual (pide contraseña vía polkit)
    facecam-vcam quit                Cierra el demonio
    facecam-vcam waybar              JSON para un módulo custom de waybar
    facecam-vcam list                Lista dispositivos de video detectados
    facecam-vcam formats [DISPOSITIVO]  Formatos/resoluciones/fps de la cámara
    facecam-vcam doctor              Diagnóstico completo del sistema
    facecam-vcam config [--init]     Muestra (o crea) el archivo de configuración

Log del demonio: journalctl --user -u facecam-vcam -f   (RUST_LOG=debug para más detalle)
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("run");
    let rest = if args.is_empty() { &args[..] } else { &args[1..] };
    match cmd {
        "run" | "--no-tray" => {
            let no_tray = args.iter().any(|a| a == "--no-tray");
            run(no_tray)
        }
        "start" | "stop" | "toggle" | "status" | "reload" | "reload-loopback" | "quit" => control(cmd),
        "waybar" => waybar(),
        "list" => list(),
        "formats" => formats(rest.first().map(PathBuf::from)),
        "doctor" => doctor(),
        "config" => config_cmd(rest.iter().any(|a| a == "--init")),
        "-h" | "--help" | "help" => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        "-V" | "--version" => {
            println!("facecam-vcam {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("comando desconocido: {other}\n\n{HELP}");
            ExitCode::from(2)
        }
    }
}

fn load_config() -> Result<Config, ExitCode> {
    Config::load().map_err(|e| {
        eprintln!("❌ configuración inválida: {e}");
        ExitCode::FAILURE
    })
}

fn run(no_tray: bool) -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).format_target(false).init();
    let cfg = match load_config() {
        Ok(c) => c,
        Err(code) => return code,
    };
    let (tx, rx) = mpsc::channel::<Cmd>();

    let _server = match ipc::serve(tx.clone()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("❌ {e}");
            return ExitCode::FAILURE;
        }
    };

    {
        use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
        let tx = tx.clone();
        match signal_hook::iterator::Signals::new([SIGINT, SIGTERM, SIGHUP]) {
            Ok(mut signals) => {
                std::thread::spawn(move || {
                    for sig in signals.forever() {
                        let _ = tx.send(if sig == SIGHUP { Cmd::ReloadConfig } else { Cmd::Quit });
                    }
                });
            }
            Err(e) => log::warn!("no se pudieron instalar manejadores de señales: {e}"),
        }
    }

    let sup = Supervisor::new(cfg, tx.clone());
    log::info!("facecam-vcam {} iniciado — {}", env!("CARGO_PKG_VERSION"), sup.snapshot().state.label());

    let handle = if no_tray {
        None
    } else {
        use ksni::blocking::TrayMethods;
        let t = tray::VcamTray { snap: sup.snapshot(), tx: tx.clone() };
        // assume_sni_available: on login we may start before waybar / the
        // panel; the icon appears as soon as a StatusNotifierWatcher shows up.
        match t.assume_sni_available(true).spawn() {
            Ok(h) => Some(h),
            Err(e) => {
                log::warn!("sin bandeja del sistema ({e}); sigo en modo sin ícono");
                None
            }
        }
    };

    daemon::run_loop(sup, rx, |snap| {
        if let Some(h) = &handle {
            let snap = snap.clone();
            h.update(move |t| t.snap = snap);
        }
    });
    if let Some(h) = handle {
        h.shutdown().wait();
    }
    ExitCode::SUCCESS
}

fn control(cmd: &str) -> ExitCode {
    let res = ipc::request(cmd).and_then(|snap| {
        // Give ffmpeg a moment, then report what actually happened.
        if matches!(cmd, "start" | "toggle" | "reload" | "reload-loopback") {
            std::thread::sleep(std::time::Duration::from_millis(2500));
            ipc::request("status")
        } else {
            Ok(snap)
        }
    });
    match res {
        Ok(Some(snap)) => {
            print!("{}", snap.describe());
            if cmd == "status" && snap.state != State::Streaming {
                return ExitCode::from(3);
            }
            ExitCode::SUCCESS
        }
        Ok(None) => ExitCode::SUCCESS,
        Err(ipc::ClientError::NotRunning) => {
            eprintln!(
                "El demonio no está corriendo. Inicialo con:\n  systemctl --user enable --now facecam-vcam.service\no directamente: facecam-vcam run"
            );
            ExitCode::from(2)
        }
        Err(ipc::ClientError::Other(e)) => {
            eprintln!("❌ {e}");
            ExitCode::FAILURE
        }
    }
}

/// One JSON line for waybar's `custom` module (return-type: json).
fn waybar() -> ExitCode {
    let out = match ipc::request("status") {
        Ok(Some(s)) => waybar_json(&s),
        _ => serde_json::json!({
            "text": "",
            "alt": "offline",
            "class": "offline",
            "tooltip": "facecam-vcam no está corriendo",
        }),
    };
    println!("{out}");
    ExitCode::SUCCESS
}

fn waybar_json(s: &Snapshot) -> serde_json::Value {
    let alt = serde_json::to_value(s.state).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
    let mut tooltip = s.describe().trim_end().to_string();
    tooltip.push_str("\n\nClic: iniciar/detener");
    serde_json::json!({
        // waybar hides a custom module whose text is empty, so always say something.
        "text": match s.state {
            State::Streaming => daemon::fmt_duration(s.uptime_secs),
            State::Starting | State::Reloading => "…".to_string(),
            State::Stopped => "off".to_string(),
            State::NoCamera | State::WaitingCamera => "sin cámara".to_string(),
            State::NoLoopback | State::Error => "error".to_string(),
        },
        "alt": alt,
        "class": alt,
        "tooltip": tooltip,
    })
}

fn list() -> ExitCode {
    let cfg = Config::load().unwrap_or_default();
    let nodes = v4l2::list_nodes();
    if nodes.is_empty() {
        println!("No hay dispositivos /dev/video*.");
        return ExitCode::FAILURE;
    }
    let cam = v4l2::find_camera(&nodes, &cfg);
    let lb = v4l2::find_loopback(&nodes, &cfg);
    for n in &nodes {
        let tag = if cam.as_ref().map(|c| &c.dev) == Some(&n.dev) {
            "  ← cámara"
        } else if lb.as_ref().map(|l| &l.dev) == Some(&n.dev) {
            "  ← virtual"
        } else {
            ""
        };
        let usb = n
            .usb
            .as_ref()
            .map(|u| {
                format!(
                    " usb {:04x}:{:04x}{}",
                    u.vendor,
                    u.product,
                    u.speed_mbps.map(|s| format!(" @{s}Mbps")).unwrap_or_default()
                )
            })
            .unwrap_or_default();
        let drv = n.driver.as_deref().map(|d| format!(" [{d}]")).unwrap_or_default();
        println!("{:<12} idx{} {}{}{}{}", n.dev.display(), n.index, n.display_name(), usb, drv, tag);
        if let Some(by_id) = v4l2::by_id_path(&n.dev) {
            println!("             {}", by_id.display());
        }
    }
    ExitCode::SUCCESS
}

fn formats(dev: Option<PathBuf>) -> ExitCode {
    let cfg = Config::load().unwrap_or_default();
    let dev = match dev.or_else(|| {
        let nodes = v4l2::list_nodes();
        v4l2::find_camera(&nodes, &cfg).map(|n| n.dev)
    }) {
        Some(d) => d,
        None => {
            eprintln!("❌ No se detectó la cámara. Pasá el dispositivo: facecam-vcam formats /dev/videoN");
            return ExitCode::FAILURE;
        }
    };
    match v4l2::query_caps(&dev) {
        Ok(c) => println!("{} — {} ({}, {})\n", dev.display(), c.card, c.driver, c.bus_info),
        Err(e) => {
            eprintln!("❌ {}: {e}", dev.display());
            return ExitCode::FAILURE;
        }
    }
    let fmts = match v4l2::enum_formats(&dev) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("❌ {}: {e}", dev.display());
            return ExitCode::FAILURE;
        }
    };
    for f in &fmts {
        println!(
            "{} ({}){} → ffmpeg: {}",
            f.fourcc,
            f.description,
            if f.compressed { " [comprimido]" } else { "" },
            f.ffmpeg_name().unwrap_or("no soportado")
        );
        for s in &f.sizes {
            match s {
                v4l2::FrameSize::Discrete { width, height, fps } => {
                    let fps: Vec<String> = fps.iter().map(|x| format!("{}", (x * 100.0).round() / 100.0)).collect();
                    println!("    {width}x{height} @ {} fps", fps.join(", "));
                }
                v4l2::FrameSize::Range { min_w, max_w, min_h, max_h, .. } => {
                    println!("    {min_w}x{min_h} … {max_w}x{max_h} (continuo)");
                }
            }
        }
    }
    let c = &cfg.camera;
    match v4l2::choose_format(&fmts, &c.input_format, c.width, c.height, c.framerate) {
        Ok((f, w)) => {
            println!("\nCon tu config ({}x{}@{}) se usará: -input_format {f}", c.width, c.height, c.framerate);
            if let Some(w) = w {
                println!("⚠️  {w}");
            }
        }
        Err(e) => println!("\n❌ Con tu config: {e}"),
    }
    ExitCode::SUCCESS
}

pub fn write_default_config() -> std::io::Result<PathBuf> {
    let path = config::config_path();
    if !path.exists() {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, config::DEFAULT_CONFIG_TOML)?;
    }
    Ok(path)
}

fn config_cmd(init: bool) -> ExitCode {
    let path = config::config_path();
    if init {
        let existed = path.exists();
        match write_default_config() {
            Ok(p) if existed => println!("Ya existe: {}", p.display()),
            Ok(p) => println!("Creado: {}", p.display()),
            Err(e) => {
                eprintln!("❌ {}: {e}", path.display());
                return ExitCode::FAILURE;
            }
        }
        return ExitCode::SUCCESS;
    }
    println!(
        "# {}{}",
        path.display(),
        if path.exists() { "" } else { " (no existe: valores por defecto; crealo con --init)" }
    );
    match Config::load() {
        Ok(c) => {
            print!("{}", toml::to_string_pretty(&c).unwrap_or_default());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("❌ {e}");
            ExitCode::FAILURE
        }
    }
}

// ---------------------------------------------------------------------------
// doctor

struct Report {
    problems: u32,
}

impl Report {
    fn ok(&self, msg: impl AsRef<str>) {
        println!("  ✅ {}", msg.as_ref());
    }
    fn warn(&mut self, msg: impl AsRef<str>) {
        println!("  ⚠️  {}", msg.as_ref());
    }
    fn bad(&mut self, msg: impl AsRef<str>) {
        self.problems += 1;
        println!("  ❌ {}", msg.as_ref());
    }
    fn hint(&self, msg: impl AsRef<str>) {
        println!("     → {}", msg.as_ref());
    }
}

fn which(bin: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")?.to_str()?.split(':').map(|d| Path::new(d).join(bin)).find(|p| p.is_file())
}

fn cmd_output(bin: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(bin).args(args).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

fn dbus_has_owner(conn: &zbus::blocking::Connection, name: &str) -> bool {
    conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "NameHasOwner",
        &(name,),
    )
    .and_then(|m| m.body().deserialize::<bool>())
    .unwrap_or(false)
}

/// Non-comment lines containing `needle` in `/etc/<sub>` and `/usr/lib/<sub>`.
fn grep_conf(sub: &str, needle: &str) -> Vec<(PathBuf, String)> {
    ["/etc", "/usr/lib", "/run"].iter().flat_map(|base| grep_dir(&format!("{base}/{sub}"), needle)).collect()
}

fn grep_dir(dir: &str, needle: &str) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if let Ok(text) = std::fs::read_to_string(e.path()) {
                for line in text.lines() {
                    let l = line.trim();
                    if !l.starts_with('#') && l.contains(needle) {
                        out.push((e.path(), l.to_string()));
                    }
                }
            }
        }
    }
    out
}

fn doctor() -> ExitCode {
    let mut r = Report { problems: 0 };
    let cfg = match Config::load() {
        Ok(c) => c,
        Err(e) => {
            println!("❌ {e}");
            return ExitCode::FAILURE;
        }
    };

    println!("Sesión");
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if std::env::var_os("WAYLAND_DISPLAY").is_some() || session == "wayland" {
        r.ok(format!("Wayland ({})", if desktop.is_empty() { "escritorio desconocido" } else { &desktop }));
    } else {
        r.warn(format!("no parece una sesión Wayland (XDG_SESSION_TYPE={session:?}); igual funciona en X11"));
    }
    if Path::new("/etc/arch-release").exists() {
        r.ok("Arch Linux");
    }

    println!("\nffmpeg");
    match cmd_output(&cfg.ffmpeg.path, &["-hide_banner", "-version"]) {
        Some(v) => {
            r.ok(v.lines().next().unwrap_or("ffmpeg"));
            match cmd_output(&cfg.ffmpeg.path, &["-hide_banner", "-muxers"]) {
                Some(m)
                    if m.lines()
                        .any(|l| l.split_whitespace().nth(1).is_some_and(|n| n.split(',').any(|x| x == "v4l2"))) =>
                {
                    r.ok("ffmpeg soporta salida v4l2")
                }
                _ => r.bad("este ffmpeg no tiene el muxer de salida v4l2"),
            }
        }
        None => {
            r.bad(format!("no se encontró '{}'", cfg.ffmpeg.path));
            r.hint("sudo pacman -S ffmpeg");
        }
    }

    println!("\nv4l2loopback");
    let loaded = Path::new("/sys/module/v4l2loopback").exists();
    match cmd_output("modinfo", &["-F", "version", "v4l2loopback"]) {
        Some(v) => r.ok(format!("módulo disponible para el kernel actual (v{})", v.trim())),
        None if loaded => r.ok("módulo cargado"),
        None => {
            r.bad("el módulo v4l2loopback no está compilado para el kernel actual");
            r.hint("sudo pacman -S v4l2loopback-dkms linux-headers   (o linux-zen-headers / linux-lts-headers según tu kernel)");
        }
    }
    if loaded {
        r.ok("módulo cargado");
    } else {
        r.bad("el módulo no está cargado");
        r.hint("sudo modprobe v4l2loopback   (el paquete lo carga en cada arranque vía modules-load.d)");
    }
    let opts = grep_conf("modprobe.d", "v4l2loopback");
    let opts: Vec<_> = opts.into_iter().filter(|(_, l)| l.starts_with("options")).collect();
    if opts.is_empty() {
        r.warn("sin opciones de v4l2loopback en modprobe.d (el dispositivo no tendría exclusive_caps ni etiqueta)");
    } else {
        for (p, l) in &opts {
            r.ok(format!("{}: {l}", p.display()));
        }
        if opts.len() > 1 {
            r.warn("hay varias líneas de opciones para v4l2loopback: pueden pisarse entre sí");
        }
        if !opts.iter().any(|(_, l)| l.contains("exclusive_caps=1")) {
            r.warn("falta exclusive_caps=1: Chrome/Chromium no listará la cámara virtual");
        }
    }
    if grep_conf("modules-load.d", "v4l2loopback").is_empty() {
        r.warn("v4l2loopback no se carga al arrancar (falta en modules-load.d)");
    }

    println!("\nDispositivos");
    let nodes = v4l2::list_nodes();
    let cam = v4l2::find_camera(&nodes, &cfg);
    match &cam {
        Some(c) => {
            r.ok(format!("cámara: {} en {}", c.display_name(), c.dev.display()));
            if let Some(u) = &c.usb {
                match u.speed_mbps {
                    Some(s) if s >= 5000 => r.ok(format!("USB {s} Mbps (SuperSpeed)")),
                    Some(s) => {
                        r.warn(format!(
                            "la cámara negocia sólo {s} Mbps: conectala a un puerto USB 3 (azul) con el cable original"
                        ));
                    }
                    None => {}
                }
            }
            match v4l2::query_caps(&c.dev) {
                Ok(caps) if caps.is_capture() => {
                    r.ok(format!("se puede abrir ({}, driver {})", caps.card, caps.driver))
                }
                Ok(_) => r.warn("el nodo index0 no es de captura; se buscará otro al iniciar"),
                Err(e) => {
                    r.bad(format!("no se puede abrir {}: {e}", c.dev.display()));
                    r.hint("¿estás en una sesión gráfica local? (logind da acceso vía uaccess) o: sudo usermod -aG video $USER");
                }
            }
            if let Ok(f) = v4l2::enum_formats(&c.dev) {
                let names: Vec<String> = f.iter().map(|f| f.fourcc.clone()).collect();
                r.ok(format!("formatos: {}", names.join(", ")));
                let cc = &cfg.camera;
                match v4l2::choose_format(&f, &cc.input_format, cc.width, cc.height, cc.framerate) {
                    Ok((fmt, w)) => {
                        r.ok(format!("modo elegido: {}x{}@{} {fmt}", cc.width, cc.height, cc.framerate));
                        if let Some(w) = w {
                            r.warn(w);
                        }
                    }
                    Err(e) => {
                        r.bad(e);
                        r.hint("ajustá [camera] en config.toml (ver: facecam-vcam formats)");
                    }
                }
            }
        }
        None => {
            let elgato: Vec<_> =
                nodes.iter().filter(|n| n.usb.as_ref().is_some_and(|u| u.vendor == v4l2::ELGATO_VENDOR)).collect();
            if elgato.is_empty() {
                r.bad("no se detectó ninguna cámara Elgato (USB 0fd9)");
                r.hint("revisá el cable/puerto; `lsusb | grep -i elgato`");
            } else {
                r.bad(format!(
                    "hay dispositivos Elgato pero ninguno coincide con match = {:?}: {}",
                    cfg.camera.name_match,
                    elgato.iter().map(|n| n.name.as_str()).collect::<Vec<_>>().join(", ")
                ));
            }
        }
    }
    match v4l2::find_loopback(&nodes, &cfg) {
        Some(l) => {
            r.ok(format!("dispositivo virtual: {} ({})", l.dev.display(), l.name));
            match v4l2::query_caps(&l.dev) {
                Ok(c) if c.is_capture() && !c.is_output() => r.ok("el dispositivo virtual está recibiendo video"),
                Ok(c) => r.ok(format!("driver {} listo para recibir video", c.driver)),
                Err(e) => r.bad(format!("no se puede abrir {}: {e}", l.dev.display())),
            }
        }
        None => {
            r.bad(format!("no hay un dispositivo v4l2loopback con etiqueta {:?}", cfg.virtual_dev.label));
            let others: Vec<_> =
                nodes.iter().filter(|n| n.usb.is_none()).map(|n| format!("{} ({})", n.dev.display(), n.name)).collect();
            if !others.is_empty() {
                r.hint(format!(
                    "dispositivos no-USB presentes: {} — ¿card_label distinto en modprobe.d?",
                    others.join(", ")
                ));
            }
        }
    }

    println!("\nEscritorio");
    match zbus::blocking::Connection::session() {
        Ok(conn) => {
            if dbus_has_owner(&conn, "org.kde.StatusNotifierWatcher") {
                r.ok("hay bandeja del sistema (StatusNotifierWatcher)");
            } else {
                r.warn("no hay bandeja StatusNotifierItem activa");
                let d = desktop.to_lowercase();
                if d.contains("gnome") {
                    r.hint("GNOME: sudo pacman -S gnome-shell-extension-appindicator y activala en Extensiones");
                } else {
                    r.hint("Hyprland/sway/niri: agregá el módulo \"tray\" a waybar (o usá `facecam-vcam waybar`)");
                }
            }
            if dbus_has_owner(&conn, "org.freedesktop.Notifications") {
                r.ok("hay demonio de notificaciones");
            } else {
                r.warn("sin demonio de notificaciones (mako, dunst, swaync…)");
            }
        }
        Err(e) => r.warn(format!("sin bus D-Bus de sesión: {e}")),
    }
    if Path::new(daemon::RELOAD_HELPER).exists() && which("pkexec").is_some() {
        r.ok("helper polkit para reiniciar v4l2loopback instalado");
    } else {
        r.warn("«Reiniciar dispositivo virtual» no disponible (falta pkexec o el helper del paquete)");
    }

    println!("\nDemonio");
    match ipc::request("status") {
        Ok(Some(s)) => {
            r.ok(format!("corriendo: {}", s.state.label()));
            if let Some(e) = &s.error {
                r.warn(format!("último error: {e}"));
            }
        }
        _ => {
            r.warn("no está corriendo");
            r.hint("systemctl --user enable --now facecam-vcam.service");
        }
    }
    if let Some(line) = stream::last_log_line() {
        println!("     última línea de {}: {line}", daemon::log_hint());
    }

    println!();
    if r.problems == 0 {
        println!("Todo en orden.");
        ExitCode::SUCCESS
    } else {
        println!("{} problema(s) encontrado(s).", r.problems);
        ExitCode::FAILURE
    }
}
