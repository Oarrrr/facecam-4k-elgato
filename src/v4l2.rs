//! Camera / loopback discovery through sysfs, and format probing through raw
//! V4L2 ioctls (no v4l-utils needed at runtime).

use crate::config::Config;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

/// USB vendor id of Elgato (Corsair).
pub const ELGATO_VENDOR: u16 = 0x0fd9;

#[derive(Debug, Clone, PartialEq)]
pub struct UsbInfo {
    pub vendor: u16,
    pub product: u16,
    pub product_name: String,
    pub speed_mbps: Option<u32>,
}

/// One /dev/videoN node as seen in /sys/class/video4linux.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoNode {
    pub dev: PathBuf,
    pub name: String,
    pub index: u32,
    pub usb: Option<UsbInfo>,
    /// Driver bound to the parent device ("uvcvideo", "v4l2loopback", ...).
    pub driver: Option<String>,
}

impl VideoNode {
    pub fn display_name(&self) -> String {
        match &self.usb {
            Some(u) if !u.product_name.is_empty() && u.product_name != self.name => {
                format!("{} [{}]", self.name, u.product_name)
            }
            _ => self.name.clone(),
        }
    }

    fn is_loopback(&self) -> bool {
        self.usb.is_none() && self.driver.as_deref().is_none_or(|d| d.contains("loopback"))
    }
}

fn read_trim(p: &Path) -> Option<String> {
    fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

fn find_usb(start: &Path) -> Option<UsbInfo> {
    let mut dir = fs::canonicalize(start).ok()?;
    for _ in 0..6 {
        if let Some(v) = read_trim(&dir.join("idVendor")) {
            let vendor = u16::from_str_radix(&v, 16).ok()?;
            let product = read_trim(&dir.join("idProduct")).and_then(|p| u16::from_str_radix(&p, 16).ok()).unwrap_or(0);
            return Some(UsbInfo {
                vendor,
                product,
                product_name: read_trim(&dir.join("product")).unwrap_or_default(),
                speed_mbps: read_trim(&dir.join("speed")).and_then(|s| s.parse::<f64>().ok()).map(|s| s as u32),
            });
        }
        if !dir.pop() {
            break;
        }
    }
    None
}

/// Enumerate every V4L2 node. `sysfs` is normally "/sys" (overridable for tests).
pub fn list_nodes_in(sysfs: &Path) -> Vec<VideoNode> {
    let class = sysfs.join("class/video4linux");
    let Ok(entries) = fs::read_dir(&class) else { return Vec::new() };
    let mut nodes: Vec<VideoNode> = entries
        .flatten()
        .filter_map(|e| {
            let fname = e.file_name().to_string_lossy().into_owned();
            if !fname.starts_with("video") {
                return None;
            }
            let sys = e.path();
            let device = sys.join("device");
            let driver = fs::read_link(device.join("driver"))
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
            Some(VideoNode {
                dev: PathBuf::from("/dev").join(&fname),
                name: read_trim(&sys.join("name")).unwrap_or_default(),
                index: read_trim(&sys.join("index")).and_then(|i| i.parse().ok()).unwrap_or(0),
                usb: find_usb(&device),
                driver,
            })
        })
        .collect();
    nodes.sort_by_key(|n| dev_number(&n.dev));
    nodes
}

pub fn list_nodes() -> Vec<VideoNode> {
    list_nodes_in(Path::new("/sys"))
}

fn dev_number(p: &Path) -> u32 {
    p.file_name().and_then(|n| n.to_str()).and_then(|n| n.trim_start_matches("video").parse().ok()).unwrap_or(u32::MAX)
}

/// Candidate capture nodes for the configured camera, best first.
pub fn camera_candidates(nodes: &[VideoNode], cfg: &Config) -> Vec<VideoNode> {
    let needle = cfg.camera.name_match.to_lowercase();
    let mut c: Vec<VideoNode> = nodes
        .iter()
        .filter(|n| {
            let Some(u) = &n.usb else { return false };
            u.vendor == ELGATO_VENDOR
                && (needle.is_empty()
                    || n.name.to_lowercase().contains(&needle)
                    || u.product_name.to_lowercase().contains(&needle))
        })
        .cloned()
        .collect();
    // UVC exposes the capture node at index 0 and a metadata node at index 1.
    c.sort_by_key(|n| (n.index, dev_number(&n.dev)));
    c
}

/// Resolve the camera node. With `device = "auto"` this only looks at sysfs
/// (cheap, does not wake the camera up), so it is safe to call every poll.
pub fn find_camera(nodes: &[VideoNode], cfg: &Config) -> Option<VideoNode> {
    if cfg.camera.device != "auto" {
        let path = PathBuf::from(&cfg.camera.device);
        let real = fs::canonicalize(&path).ok()?;
        let mut node = nodes.iter().find(|n| n.dev == real).cloned().unwrap_or(VideoNode {
            dev: real.clone(),
            name: cfg.camera.device.clone(),
            index: 0,
            usb: None,
            driver: None,
        });
        node.dev = real;
        return Some(node);
    }
    camera_candidates(nodes, cfg).into_iter().find(|n| n.index == 0)
}

pub fn find_loopback(nodes: &[VideoNode], cfg: &Config) -> Option<VideoNode> {
    if cfg.virtual_dev.device != "auto" {
        let real = fs::canonicalize(&cfg.virtual_dev.device).ok()?;
        return nodes.iter().find(|n| n.dev == real).cloned().or(Some(VideoNode {
            dev: real,
            name: cfg.virtual_dev.label.clone(),
            index: 0,
            usb: None,
            driver: None,
        }));
    }
    let label = cfg.virtual_dev.label.trim();
    nodes
        .iter()
        .find(|n| {
            n.is_loopback()
                && !label.is_empty()
                && (n.name == label || label.starts_with(&n.name) && n.name.len() >= 31)
        })
        .cloned()
}

/// Stable /dev/v4l/by-id/ symlink pointing at `dev`, if any.
pub fn by_id_path(dev: &Path) -> Option<PathBuf> {
    let real = fs::canonicalize(dev).ok()?;
    fs::read_dir("/dev/v4l/by-id")
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| fs::canonicalize(p).ok().as_deref() == Some(real.as_path()))
}

// ---------------------------------------------------------------------------
// ioctls (layouts from <linux/videodev2.h>, checked against the C header)

const VIDIOC_QUERYCAP: u64 = 0x8068_5600;
const VIDIOC_ENUM_FMT: u64 = 0xC040_5602;
const VIDIOC_ENUM_FRAMESIZES: u64 = 0xC02C_564A;
const VIDIOC_ENUM_FRAMEINTERVALS: u64 = 0xC034_564B;

const BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
const CAP_VIDEO_OUTPUT: u32 = 0x0000_0002;
const CAP_DEVICE_CAPS: u32 = 0x8000_0000;
const FMT_FLAG_COMPRESSED: u32 = 0x0001;
const FRMSIZE_TYPE_DISCRETE: u32 = 1;
const FRMIVAL_TYPE_DISCRETE: u32 = 1;

#[repr(C)]
struct RawCapability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
struct RawFmtDesc {
    index: u32,
    type_: u32,
    flags: u32,
    description: [u8; 32],
    pixelformat: u32,
    mbus_code: u32,
    reserved: [u32; 3],
}

#[repr(C)]
struct RawFrmSizeEnum {
    index: u32,
    pixel_format: u32,
    type_: u32,
    // union { discrete {w,h}; stepwise {min_w,max_w,step_w,min_h,max_h,step_h} }
    u: [u32; 6],
    reserved: [u32; 2],
}

#[repr(C)]
struct RawFrmIvalEnum {
    index: u32,
    pixel_format: u32,
    width: u32,
    height: u32,
    type_: u32,
    // union { discrete fract; stepwise {min,max,step} fract }
    u: [u32; 6],
    reserved: [u32; 2],
}

const _: () = {
    assert!(std::mem::size_of::<RawCapability>() == 104);
    assert!(std::mem::size_of::<RawFmtDesc>() == 64);
    assert!(std::mem::size_of::<RawFrmSizeEnum>() == 44);
    assert!(std::mem::size_of::<RawFrmIvalEnum>() == 52);
};

fn zeroed<T>() -> T {
    // SAFETY: only used for the plain-old-data structs above.
    unsafe { std::mem::zeroed() }
}

fn ioctl<T>(f: &File, req: u64, arg: &mut T) -> io::Result<()> {
    loop {
        // SAFETY: `arg` is a #[repr(C)] struct whose size is encoded in `req`.
        let r = unsafe { libc::ioctl(f.as_raw_fd(), req as _, arg as *mut T) };
        if r >= 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

fn cstr(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).trim().to_string()
}

pub fn open(dev: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(dev)
}

#[derive(Debug, Clone)]
pub struct Caps {
    pub driver: String,
    pub card: String,
    pub bus_info: String,
    pub device_caps: u32,
}

impl Caps {
    pub fn is_capture(&self) -> bool {
        self.device_caps & CAP_VIDEO_CAPTURE != 0
    }
    pub fn is_output(&self) -> bool {
        self.device_caps & CAP_VIDEO_OUTPUT != 0
    }
}

pub fn query_caps(dev: &Path) -> io::Result<Caps> {
    let f = open(dev)?;
    let mut c: RawCapability = zeroed();
    ioctl(&f, VIDIOC_QUERYCAP, &mut c)?;
    let device_caps = if c.capabilities & CAP_DEVICE_CAPS != 0 { c.device_caps } else { c.capabilities };
    Ok(Caps { driver: cstr(&c.driver), card: cstr(&c.card), bus_info: cstr(&c.bus_info), device_caps })
}

#[derive(Debug, Clone, PartialEq)]
pub enum FrameSize {
    Discrete { width: u32, height: u32, fps: Vec<f64> },
    Range { min_w: u32, max_w: u32, step_w: u32, min_h: u32, max_h: u32, step_h: u32 },
}

impl FrameSize {
    pub fn supports(&self, w: u32, h: u32) -> bool {
        match *self {
            FrameSize::Discrete { width, height, .. } => width == w && height == h,
            FrameSize::Range { min_w, max_w, step_w, min_h, max_h, step_h } => {
                (min_w..=max_w).contains(&w)
                    && (min_h..=max_h).contains(&h)
                    && (w - min_w) % step_w.max(1) == 0
                    && (h - min_h) % step_h.max(1) == 0
            }
        }
    }

    /// `None` = unknown (stepwise sizes), treat as "probably fine".
    pub fn supports_fps(&self, fps: u32) -> Option<bool> {
        match self {
            FrameSize::Discrete { fps: list, .. } if !list.is_empty() => {
                Some(list.iter().any(|f| (f - fps as f64).abs() < 0.6))
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Format {
    pub fourcc: String,
    pub description: String,
    pub compressed: bool,
    pub sizes: Vec<FrameSize>,
}

impl Format {
    pub fn ffmpeg_name(&self) -> Option<&'static str> {
        fourcc_to_ffmpeg(&self.fourcc)
    }
}

pub fn fourcc_to_ffmpeg(fourcc: &str) -> Option<&'static str> {
    Some(match fourcc {
        "NV12" => "nv12",
        "NV21" => "nv21",
        "YUYV" => "yuyv422",
        "UYVY" => "uyvy422",
        "YVYU" => "yvyu422",
        "YU12" => "yuv420p",
        "MJPG" | "JPEG" => "mjpeg",
        "H264" => "h264",
        "HEVC" => "hevc",
        "P010" => "p010le",
        "RGB3" => "rgb24",
        "BGR3" => "bgr24",
        "GREY" => "gray",
        _ => return None,
    })
}

fn fourcc_str(v: u32) -> String {
    v.to_le_bytes()
        .iter()
        .map(|&b| if b.is_ascii_graphic() { b as char } else { ' ' })
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn enum_formats(dev: &Path) -> io::Result<Vec<Format>> {
    let f = open(dev)?;
    let mut out = Vec::new();
    for i in 0..64 {
        let mut d: RawFmtDesc = zeroed();
        d.index = i;
        d.type_ = BUF_TYPE_VIDEO_CAPTURE;
        if ioctl(&f, VIDIOC_ENUM_FMT, &mut d).is_err() {
            break;
        }
        out.push(Format {
            fourcc: fourcc_str(d.pixelformat),
            description: cstr(&d.description),
            compressed: d.flags & FMT_FLAG_COMPRESSED != 0,
            sizes: enum_sizes(&f, d.pixelformat),
        });
    }
    Ok(out)
}

fn enum_sizes(f: &File, pixfmt: u32) -> Vec<FrameSize> {
    let mut out = Vec::new();
    for i in 0..256 {
        let mut s: RawFrmSizeEnum = zeroed();
        s.index = i;
        s.pixel_format = pixfmt;
        if ioctl(f, VIDIOC_ENUM_FRAMESIZES, &mut s).is_err() {
            break;
        }
        if s.type_ == FRMSIZE_TYPE_DISCRETE {
            let (w, h) = (s.u[0], s.u[1]);
            out.push(FrameSize::Discrete { width: w, height: h, fps: enum_fps(f, pixfmt, w, h) });
        } else {
            out.push(FrameSize::Range {
                min_w: s.u[0],
                max_w: s.u[1],
                step_w: s.u[2],
                min_h: s.u[3],
                max_h: s.u[4],
                step_h: s.u[5],
            });
            break; // stepwise/continuous is reported once
        }
    }
    out
}

fn enum_fps(f: &File, pixfmt: u32, w: u32, h: u32) -> Vec<f64> {
    let mut out = Vec::new();
    for i in 0..64 {
        let mut iv: RawFrmIvalEnum = zeroed();
        iv.index = i;
        iv.pixel_format = pixfmt;
        iv.width = w;
        iv.height = h;
        if ioctl(f, VIDIOC_ENUM_FRAMEINTERVALS, &mut iv).is_err() || iv.type_ != FRMIVAL_TYPE_DISCRETE {
            break;
        }
        let (num, den) = (iv.u[0], iv.u[1]);
        if num > 0 {
            out.push(den as f64 / num as f64);
        }
    }
    out
}

/// Raw formats first (no decoding cost), MJPEG as fallback.
const PREFERENCE: &[&str] = &["nv12", "yuyv422", "uyvy422", "yuv420p", "nv21", "yvyu422", "mjpeg"];

/// Pick the ffmpeg `-input_format` for the requested mode.
/// Returns (format, warning-if-any).
pub fn choose_format(
    formats: &[Format],
    wanted: &str,
    w: u32,
    h: u32,
    fps: u32,
) -> Result<(String, Option<String>), String> {
    let usable: Vec<(&Format, &str)> = formats.iter().filter_map(|f| f.ffmpeg_name().map(|n| (f, n))).collect();
    let candidates: Vec<(&Format, &str)> = if wanted == "auto" {
        let mut v = usable.clone();
        v.sort_by_key(|(_, n)| PREFERENCE.iter().position(|p| p == n).unwrap_or(usize::MAX));
        v
    } else {
        let v: Vec<_> = usable.iter().copied().filter(|(_, n)| *n == wanted).collect();
        if v.is_empty() {
            let have: Vec<&str> = usable.iter().map(|(_, n)| *n).collect();
            return Err(format!("la cámara no ofrece el formato '{wanted}' (ofrece: {})", have.join(", ")));
        }
        v
    };
    // 1st pass: size and fps both match.
    for (f, n) in &candidates {
        if f.sizes.iter().any(|s| s.supports(w, h) && s.supports_fps(fps) != Some(false)) {
            return Ok((n.to_string(), None));
        }
    }
    // 2nd pass: size matches, fps does not (ffmpeg/driver will pick the closest).
    for (f, n) in &candidates {
        if let Some(FrameSize::Discrete { fps: list, .. }) = f.sizes.iter().find(|s| s.supports(w, h)) {
            let have: Vec<String> = list.iter().map(|x| format!("{x:.0}")).collect();
            return Ok((
                n.to_string(),
                Some(format!(
                    "{w}x{h} en {n} no soporta {fps} fps (sí: {}); el driver elegirá el más cercano",
                    have.join(", ")
                )),
            ));
        }
    }
    let mut sizes: Vec<String> = Vec::new();
    for (f, n) in &candidates {
        for s in &f.sizes {
            if let FrameSize::Discrete { width, height, .. } = s {
                sizes.push(format!("{width}x{height} ({n})"));
            }
        }
    }
    sizes.dedup();
    Err(format!("la cámara no soporta {w}x{h}; tamaños disponibles: {}", sizes.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn fake_sysfs() -> tempdir::Dir {
        let root = tempdir::Dir::new();
        let usb = root.path().join("devices/usb2/2-1");
        let intf = usb.join("2-1:1.0");
        fs::create_dir_all(&intf).unwrap();
        fs::write(usb.join("idVendor"), "0fd9\n").unwrap();
        fs::write(usb.join("idProduct"), "009c\n").unwrap();
        fs::write(usb.join("product"), "Elgato Facecam 4K\n").unwrap();
        fs::write(usb.join("speed"), "5000\n").unwrap();
        let lb = root.path().join("devices/virtual/v4l2loopback");
        fs::create_dir_all(&lb).unwrap();
        let class = root.path().join("class/video4linux");
        for (n, name, idx, parent) in
            [(2, "Elgato Facecam 4K", 0, &intf), (3, "Elgato Facecam 4K", 1, &intf), (10, "Facecam Virtual", 0, &lb)]
        {
            let d = class.join(format!("video{n}"));
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("name"), format!("{name}\n")).unwrap();
            fs::write(d.join("index"), format!("{idx}\n")).unwrap();
            symlink(parent, d.join("device")).unwrap();
        }
        root
    }

    #[test]
    fn discovers_camera_and_loopback() {
        let root = fake_sysfs();
        let nodes = list_nodes_in(root.path());
        assert_eq!(nodes.len(), 3);
        let cfg = Config::default();
        let cam = find_camera(&nodes, &cfg).unwrap();
        assert_eq!(cam.dev, PathBuf::from("/dev/video2"));
        assert_eq!(cam.usb.as_ref().unwrap().speed_mbps, Some(5000));
        let lb = find_loopback(&nodes, &cfg).unwrap();
        assert_eq!(lb.dev, PathBuf::from("/dev/video10"));

        let mut other = Config::default();
        other.camera.name_match = "Cam Link".into();
        assert!(find_camera(&nodes, &other).is_none());
    }

    fn fmt(fourcc: &str, sizes: Vec<FrameSize>) -> Format {
        Format { fourcc: fourcc.into(), description: fourcc.into(), compressed: fourcc == "MJPG", sizes }
    }
    fn d(w: u32, h: u32, fps: &[f64]) -> FrameSize {
        FrameSize::Discrete { width: w, height: h, fps: fps.to_vec() }
    }

    #[test]
    fn prefers_raw_then_mjpeg() {
        let formats = vec![
            fmt("MJPG", vec![d(3840, 2160, &[30.0, 60.0]), d(1920, 1080, &[30.0, 60.0])]),
            fmt("NV12", vec![d(1920, 1080, &[30.0, 60.0]), d(3840, 2160, &[15.0])]),
        ];
        assert_eq!(choose_format(&formats, "auto", 1920, 1080, 60).unwrap().0, "nv12");
        // 4K60 is only possible compressed.
        assert_eq!(choose_format(&formats, "auto", 3840, 2160, 60).unwrap().0, "mjpeg");
        assert!(choose_format(&formats, "uyvy422", 1920, 1080, 30).is_err());
        let err = choose_format(&formats, "auto", 1280, 720, 30).unwrap_err();
        assert!(err.contains("1920x1080"), "{err}");
    }

    #[test]
    fn fps_mismatch_is_a_warning() {
        let formats = vec![fmt("UYVY", vec![d(1280, 720, &[30.0, 60.0])])];
        let (f, warn) = choose_format(&formats, "auto", 1280, 720, 25).unwrap();
        assert_eq!(f, "uyvy422");
        assert!(warn.is_some());
    }

    #[test]
    fn stepwise_sizes() {
        let s = FrameSize::Range { min_w: 640, max_w: 3840, step_w: 8, min_h: 480, max_h: 2160, step_h: 8 };
        assert!(s.supports(1920, 1080));
        assert!(!s.supports(1921, 1080));
    }

    /// Minimal temp dir helper (avoids a dev-dependency).
    mod tempdir {
        use std::path::{Path, PathBuf};
        pub struct Dir(PathBuf);
        impl Dir {
            pub fn new() -> Self {
                use std::sync::atomic::{AtomicU32, Ordering};
                static N: AtomicU32 = AtomicU32::new(0);
                let p = std::env::temp_dir().join(format!(
                    "facecam-vcam-test-{}-{}",
                    std::process::id(),
                    N.fetch_add(1, Ordering::SeqCst)
                ));
                std::fs::create_dir_all(&p).unwrap();
                Dir(p)
            }
            pub fn path(&self) -> &Path {
                &self.0
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }
}
