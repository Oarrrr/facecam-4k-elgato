//! TOML configuration (`$XDG_CONFIG_HOME/facecam-vcam/config.toml`).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const APP: &str = "facecam-vcam";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Start streaming as soon as the camera and the loopback device are present.
    pub auto_start: bool,
    /// Desktop notifications (org.freedesktop.Notifications) on state changes.
    pub notifications: bool,
    /// How often (seconds) to poll for camera hot-plug / ffmpeg health.
    pub poll_interval_secs: u64,
    /// Restart ffmpeg preventively after this many minutes (0 = never).
    pub restart_after_minutes: u64,
    pub camera: CameraConfig,
    #[serde(rename = "virtual")]
    pub virtual_dev: VirtualConfig,
    pub output: OutputConfig,
    pub ffmpeg: FfmpegConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CameraConfig {
    /// "auto" or an explicit node, e.g. /dev/v4l/by-id/usb-Elgato_Facecam_4K_...-video-index0
    pub device: String,
    /// Substring (case-insensitive) matched against the V4L2 card name / USB product.
    #[serde(rename = "match")]
    pub name_match: String,
    /// "auto", or an ffmpeg v4l2 input format: nv12, yuyv422, uyvy422, mjpeg, ...
    pub input_format: String,
    pub width: u32,
    pub height: u32,
    pub framerate: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct VirtualConfig {
    /// "auto" (find the v4l2loopback node by `label`) or an explicit path like /dev/video10.
    pub device: String,
    /// Must match `card_label` in /etc/modprobe.d/facecam-vcam.conf
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct OutputConfig {
    /// Pixel format written to the loopback. yuv420p is what browsers expect.
    pub pix_fmt: String,
    /// 0 = same as the capture size. Set e.g. 1920x1080 to downscale a 4K capture.
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct FfmpegConfig {
    pub path: String,
    pub loglevel: String,
    pub extra_input_args: Vec<String>,
    pub extra_output_args: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            auto_start: true,
            notifications: true,
            poll_interval_secs: 2,
            restart_after_minutes: 0,
            camera: CameraConfig::default(),
            virtual_dev: VirtualConfig::default(),
            output: OutputConfig::default(),
            ffmpeg: FfmpegConfig::default(),
        }
    }
}

impl Default for CameraConfig {
    fn default() -> Self {
        Self {
            device: "auto".into(),
            name_match: "Facecam".into(),
            input_format: "auto".into(),
            width: 1920,
            height: 1080,
            framerate: 30,
        }
    }
}

impl Default for VirtualConfig {
    fn default() -> Self {
        Self { device: "auto".into(), label: "Facecam Virtual".into() }
    }
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self { pix_fmt: "yuv420p".into(), width: 0, height: 0 }
    }
}

impl Default for FfmpegConfig {
    fn default() -> Self {
        Self {
            path: "ffmpeg".into(),
            loglevel: "warning".into(),
            extra_input_args: Vec::new(),
            extra_output_args: Vec::new(),
        }
    }
}

fn xdg_dir(var: &str, fallback: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(v) if !v.is_empty() && Path::new(&v).is_absolute() => PathBuf::from(v),
        _ => {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/tmp".into());
            home.join(fallback)
        }
    }
}

pub fn config_path() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", ".config").join(APP).join("config.toml")
}

pub fn state_dir() -> PathBuf {
    xdg_dir("XDG_STATE_HOME", ".local/state").join(APP)
}

pub fn ffmpeg_log_path() -> PathBuf {
    state_dir().join("ffmpeg.log")
}

pub fn socket_path() -> PathBuf {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => std::env::temp_dir(),
    };
    dir.join(format!("{APP}.sock"))
}

impl Config {
    pub fn parse(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    /// Load the config file; a missing file means defaults.
    pub fn load() -> Result<Self, String> {
        let path = config_path();
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Size written to the loopback device.
    pub fn output_size(&self) -> (u32, u32) {
        if self.output.width > 0 && self.output.height > 0 {
            (self.output.width, self.output.height)
        } else {
            (self.camera.width, self.camera.height)
        }
    }
}

/// Commented default config written by `facecam-vcam config --init`.
pub const DEFAULT_CONFIG_TOML: &str = r#"# facecam-vcam configuration
# Changes are applied with: facecam-vcam reload   (or restart the service)

# Start streaming automatically whenever the camera is plugged in.
auto_start = true
# Desktop notifications when the stream starts / stops / fails.
notifications = true
# Hot-plug / health check interval, in seconds.
poll_interval_secs = 2
# Restart ffmpeg preventively every N minutes (0 = never).
restart_after_minutes = 0

[camera]
# "auto" finds the first USB capture node from Elgato (vendor 0fd9) whose
# name contains `match`. Or pin a stable path from /dev/v4l/by-id/.
device = "auto"
match = "Facecam"
# "auto" picks the best format the camera offers for the size below
# (nv12 > yuyv422 > uyvy422 > mjpeg). Run `facecam-vcam formats` to see them.
input_format = "auto"
width = 1920
height = 1080
framerate = 30

[virtual]
# "auto" finds the v4l2loopback node whose name equals `label`.
device = "auto"
label = "Facecam Virtual"

[output]
pix_fmt = "yuv420p"
# 0 = same as the capture size (e.g. capture 3840x2160, output 1920x1080).
width = 0
height = 0

[ffmpeg]
path = "ffmpeg"
loglevel = "warning"
extra_input_args = []
extra_output_args = []
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_toml_matches_default_struct() {
        assert_eq!(Config::parse(DEFAULT_CONFIG_TOML).unwrap(), Config::default());
    }

    #[test]
    fn partial_config_fills_defaults() {
        let c = Config::parse("[camera]\nwidth = 3840\nheight = 2160\n").unwrap();
        assert_eq!(c.camera.width, 3840);
        assert_eq!(c.camera.framerate, 30);
        assert_eq!(c.virtual_dev.label, "Facecam Virtual");
        assert_eq!(c.output_size(), (3840, 2160));
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(Config::parse("autostart = true\n").is_err());
    }
}
