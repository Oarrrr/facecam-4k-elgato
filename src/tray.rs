//! StatusNotifierItem tray (KDE/freedesktop spec over D-Bus).
//! Shown by KDE Plasma, GNOME (AppIndicator extension), waybar, ironbar,
//! sfwbar, etc. No X11 / XEmbed involved, so it is Wayland-native.

use crate::daemon::{self, Cmd, Snapshot, State};
use crate::icon;
use ksni::menu::{MenuItem, StandardItem};
use std::sync::mpsc::Sender;

pub struct VcamTray {
    pub snap: Snapshot,
    pub tx: Sender<Cmd>,
}

fn info(label: String) -> MenuItem<VcamTray> {
    StandardItem { label, enabled: false, ..Default::default() }.into()
}

fn action(label: &str, icon: &str, f: impl Fn(&mut VcamTray) + Send + 'static) -> MenuItem<VcamTray> {
    StandardItem { label: label.into(), icon_name: icon.into(), activate: Box::new(f), ..Default::default() }.into()
}

impl ksni::Tray for VcamTray {
    fn id(&self) -> String {
        "facecam-vcam".into()
    }

    fn title(&self) -> String {
        "Facecam VirtualCam".into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::Hardware
    }

    fn status(&self) -> ksni::Status {
        match self.snap.state {
            State::NoLoopback | State::Error => ksni::Status::NeedsAttention,
            _ => ksni::Status::Active,
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        icon::icons(self.snap.state.look())
    }

    fn attention_icon_pixmap(&self) -> Vec<ksni::Icon> {
        icon::icons(icon::Look::Error)
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let s = &self.snap;
        let mut description = String::new();
        if let Some(m) = &s.mode {
            description += &format!("{m}\n");
        }
        if let Some(cam) = &s.camera {
            description += &format!("Cámara: {cam}\n");
        }
        if let Some(lb) = &s.loopback_dev {
            description += &format!("Virtual: {lb}\n");
        }
        if let Some(e) = &s.error {
            description += &format!("Error: {e}\n");
        }
        ksni::ToolTip {
            title: format!("Facecam VirtualCam — {}", s.state.label()),
            description: description.trim_end().to_string(),
            ..Default::default()
        }
    }

    /// Left click toggles streaming.
    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(Cmd::Toggle);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let s = &self.snap;
        let dot = match s.state.look() {
            icon::Look::Streaming => "🟢",
            icon::Look::Busy => "🟡",
            icon::Look::Ready => "⚪",
            icon::Look::Error => "🔴",
        };
        let mut items = vec![info(format!("{dot} {}", s.state.label()))];
        if s.state == State::Streaming {
            items.push(info(format!(
                "    {} · {}",
                s.mode.clone().unwrap_or_default(),
                daemon::fmt_duration(s.uptime_secs)
            )));
        }
        items.push(info(match (&s.camera, &s.camera_dev) {
            (Some(c), Some(d)) => format!("    Cámara: {c} ({d})"),
            _ => "    Cámara: no detectada".into(),
        }));
        items.push(info(format!("    Virtual: {}", s.loopback_dev.as_deref().unwrap_or("no encontrada"))));
        if let Some(e) = &s.error {
            items.push(info(format!("    ⚠ {}", truncate(e, 80))));
        }
        items.push(MenuItem::Separator);

        let streaming = matches!(s.state, State::Streaming | State::Starting);
        if streaming || s.wanted {
            items.push(action("Detener cámara virtual", "media-playback-stop", |t| {
                let _ = t.tx.send(Cmd::Stop);
            }));
        } else {
            items.push(action("Iniciar cámara virtual", "media-playback-start", |t| {
                let _ = t.tx.send(Cmd::Start);
            }));
        }
        items.push(action("Reiniciar dispositivo virtual…", "view-refresh", |t| {
            let _ = t.tx.send(Cmd::ReloadLoopback);
        }));
        items.push(action("Recargar configuración", "document-revert", |t| {
            let _ = t.tx.send(Cmd::ReloadConfig);
        }));
        items.push(action("Abrir log de ffmpeg", "text-x-generic", |_| {
            xdg_open(&daemon::log_hint());
        }));
        items.push(action("Abrir configuración", "preferences-system", |_| {
            let path = crate::config::config_path();
            if !path.exists() {
                let _ = crate::write_default_config();
            }
            xdg_open(&path.display().to_string());
        }));
        items.push(MenuItem::Separator);
        items.push(action("Salir", "application-exit", |t| {
            let _ = t.tx.send(Cmd::Quit);
        }));
        items
    }

    fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
        log::warn!("no hay host de bandeja (StatusNotifierWatcher): {reason:?}; sigo sin ícono hasta que aparezca");
        true // keep running; the icon shows up once a host appears
    }

    fn watcher_online(&self) {
        log::info!("bandeja del sistema conectada");
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n - 1).collect::<String>() + "…"
    }
}

fn xdg_open(target: &str) {
    match std::process::Command::new("xdg-open").arg(target).spawn() {
        // Reap it so it does not linger as a zombie.
        Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
        Err(e) => log::warn!("xdg-open {target}: {e}"),
    }
}
