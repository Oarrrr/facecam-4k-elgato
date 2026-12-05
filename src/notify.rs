//! Desktop notifications over D-Bus (org.freedesktop.Notifications).
//! Works with mako, dunst, swaync, fnott, GNOME and KDE.

use std::collections::HashMap;
use zbus::blocking::Connection;
use zbus::zvariant::Value;

pub struct Notifier {
    conn: Option<Connection>,
    enabled: bool,
    last_id: u32,
}

impl Notifier {
    pub fn new(enabled: bool) -> Self {
        let conn = if enabled {
            Connection::session().map_err(|e| log::warn!("sin bus de sesión D-Bus para notificaciones: {e}")).ok()
        } else {
            None
        };
        Notifier { conn, enabled, last_id: 0 }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if enabled && self.conn.is_none() {
            *self = Notifier::new(true);
        }
        self.enabled = enabled;
    }

    pub fn send(&mut self, summary: &str, body: &str, urgent: bool) {
        if !self.enabled {
            return;
        }
        let Some(conn) = &self.conn else { return };
        let mut hints: HashMap<&str, Value> = HashMap::new();
        hints.insert("urgency", Value::U8(if urgent { 2 } else { 1 }));
        hints.insert("desktop-entry", Value::from("facecam-vcam"));
        let icon = if urgent { "camera-web-symbolic" } else { "camera-video-symbolic" };
        let reply = conn.call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            // Replace the previous notification instead of stacking them.
            &("Facecam VirtualCam", self.last_id, icon, summary, body, Vec::<&str>::new(), hints, 4000i32),
        );
        match reply.and_then(|m| m.body().deserialize::<u32>()) {
            Ok(id) => self.last_id = id,
            Err(e) => log::debug!("notificación no enviada: {e}"),
        }
    }
}
