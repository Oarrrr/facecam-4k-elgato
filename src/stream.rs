//! The ffmpeg child process that copies camera frames into the loopback node.

use crate::config::{self, Config};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub input: PathBuf,
    pub output: PathBuf,
    pub input_format: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub out_width: u32,
    pub out_height: u32,
    pub pix_fmt: String,
}

impl Plan {
    pub fn summary(&self) -> String {
        let scale = if (self.out_width, self.out_height) != (self.width, self.height) {
            format!(" → {}x{}", self.out_width, self.out_height)
        } else {
            String::new()
        };
        format!("{}x{}@{} {}{} → {}", self.width, self.height, self.fps, self.input_format, scale, self.pix_fmt)
    }
}

pub fn ffmpeg_args(cfg: &Config, plan: &Plan) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut push = |xs: &[&str]| a.extend(xs.iter().map(|s| s.to_string()));
    push(&["-hide_banner", "-nostdin", "-loglevel", &cfg.ffmpeg.loglevel]);
    // Input: the physical camera.
    // No -thread_queue_size here: recent ffmpeg (Arch ships 7.x/8.x) rejects it
    // as an input option ("cannot be applied to input url"). Add it through
    // [ffmpeg] extra_input_args if your build accepts it.
    push(&["-f", "v4l2", "-use_wallclock_as_timestamps", "1"]);
    push(&["-input_format", &plan.input_format]);
    push(&["-framerate", &plan.fps.to_string()]);
    push(&["-video_size", &format!("{}x{}", plan.width, plan.height)]);
    a.extend(cfg.ffmpeg.extra_input_args.iter().cloned());
    a.extend(["-i".to_string(), plan.input.display().to_string()]);
    // Output: the v4l2loopback node, in a pixel format browsers accept.
    let mut push = |xs: &[&str]| a.extend(xs.iter().map(|s| s.to_string()));
    push(&["-an", "-fflags", "+genpts"]);
    if (plan.out_width, plan.out_height) != (plan.width, plan.height) {
        push(&["-vf", &format!("scale={}:{}:flags=bicubic", plan.out_width, plan.out_height)]);
    }
    push(&["-pix_fmt", &plan.pix_fmt]);
    a.extend(cfg.ffmpeg.extra_output_args.iter().cloned());
    a.extend(["-f".to_string(), "v4l2".to_string(), plan.output.display().to_string()]);
    a
}

pub struct Stream {
    child: Child,
    pub started: Instant,
    pub plan: Plan,
}

impl Stream {
    pub fn spawn(cfg: &Config, plan: Plan) -> io::Result<Stream> {
        let log_path = config::ffmpeg_log_path();
        if let Some(dir) = log_path.parent() {
            fs::create_dir_all(dir)?;
        }
        if fs::metadata(&log_path).map(|m| m.len() > MAX_LOG_BYTES).unwrap_or(false) {
            let _ = fs::rename(&log_path, log_path.with_extension("log.old"));
        }
        let mut log = OpenOptions::new().create(true).append(true).open(&log_path)?;
        let args = ffmpeg_args(cfg, &plan);
        writeln!(log, "\n=== {} — {} {}", timestamp(), cfg.ffmpeg.path, shell_join(&args))?;

        let mut cmd = Command::new(&cfg.ffmpeg.path);
        cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(log);
        // SAFETY: prctl is async-signal-safe. If we die (even SIGKILL), ffmpeg
        // gets SIGTERM instead of holding the camera forever.
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let child = cmd.spawn()?;
        log::info!("ffmpeg pid {} — {}", child.id(), plan.summary());
        Ok(Stream { child, started: Instant::now(), plan })
    }

    /// `Some(status)` once ffmpeg has exited.
    pub fn poll(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    pub fn uptime(&self) -> Duration {
        self.started.elapsed()
    }

    /// Graceful stop: SIGINT lets ffmpeg release the devices cleanly.
    pub fn stop(mut self) {
        if self.poll().is_some() {
            return;
        }
        // SAFETY: plain kill(2) on our own child.
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGINT);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if self.poll().is_some() {
                log::info!("ffmpeg detenido");
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        log::warn!("ffmpeg no respondió a SIGINT, enviando SIGKILL");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Last meaningful line ffmpeg wrote, to show the user why it failed.
pub fn last_log_line() -> Option<String> {
    let mut f = fs::File::open(config::ffmpeg_log_path()).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(4096))).ok()?;
    let mut buf = String::new();
    f.read_to_string(&mut buf).ok()?;
    // Only look at the latest run (each run starts with a "=== " header).
    buf.lines()
        .rev()
        .map(str::trim)
        .take_while(|l| !l.starts_with("=== "))
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(200).collect())
}

fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if a.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=+@,".contains(c)) {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', r"'\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn timestamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    humantime_like(secs)
}

/// UTC "YYYY-MM-DD HH:MM:SS" without pulling a date crate.
fn humantime_like(secs: u64) -> String {
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (h, m, s) = (rem / 3600, rem % 3600 / 60, rem % 60);
    // Civil-from-days (Howard Hinnant).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(mo <= 2);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02} UTC")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Plan {
        Plan {
            input: "/dev/video2".into(),
            output: "/dev/video10".into(),
            input_format: "nv12".into(),
            width: 3840,
            height: 2160,
            fps: 30,
            out_width: 1920,
            out_height: 1080,
            pix_fmt: "yuv420p".into(),
        }
    }

    #[test]
    fn args_have_input_before_output() {
        let a = ffmpeg_args(&Config::default(), &plan());
        let i = a.iter().position(|x| x == "-i").unwrap();
        assert_eq!(a[i + 1], "/dev/video2");
        assert_eq!(a.last().unwrap(), "/dev/video10");
        assert!(a.contains(&"scale=1920:1080:flags=bicubic".to_string()));
        let fmt = a.iter().position(|x| x == "-input_format").unwrap();
        assert!(fmt < i && a[fmt + 1] == "nv12");
        // Rejected as an input option by current ffmpeg releases.
        assert!(!a.iter().any(|x| x == "-thread_queue_size"));
    }

    #[test]
    fn no_scale_when_sizes_match() {
        let mut p = plan();
        p.out_width = 3840;
        p.out_height = 2160;
        assert!(!ffmpeg_args(&Config::default(), &p).iter().any(|x| x == "-vf"));
    }

    #[test]
    fn date_formatting() {
        assert_eq!(humantime_like(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(humantime_like(1_796_428_800), "2026-12-05 00:00:00 UTC");
    }
}
