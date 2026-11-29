//! `UsbScreenshot` backend: poll `idevicescreenshot` (libimobiledevice) over USB.
//!
//! Needs nothing beyond the libimobiledevice tools WinIOS Studio already installs,
//! so it is the default backend. It is slow (a few frames per second) compared
//! with UxPlay's H.264 stream, but works without Wi-Fi, AirPlay or WebDriverAgent.
//!
//! The iPhone's `screenshotr` service only exists while the **developer disk
//! image** (DDI) is mounted. When it is missing the engine looks for
//! `<ddi_dir>\<major.minor>\DeveloperDiskImage.dmg` (+ `.signature`) and mounts it
//! with `ideviceimagemounter`, then retries.
//!
//! Commands (all through [`winios_core::CommandRunner`]):
//!
//! ```text
//! idevicescreenshot [-u <udid>] <file>
//! ideviceinfo [-u <udid>] -k ProductVersion
//! ideviceimagemounter [-u <udid>] <DeveloperDiskImage.dmg> <DeveloperDiskImage.dmg.signature>
//! ```

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::time::MissedTickBehavior;
use winios_core::{CommandSpec, SharedRunner};

use crate::capture::{image_dimensions, MAX_SCREENSHOT_FAILURES};
use crate::engine::FrameSink;
use crate::{FrameFormat, MirrorError, Result};

/// Maximum `idevicescreenshot` polling rate (each call takes ~150–400 ms).
pub const MAX_USB_SCREENSHOT_FPS: u32 = 5;
/// Timeout for one `idevicescreenshot` call.
pub const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(15);
/// Timeout for mounting the developer disk image.
const MOUNT_TIMEOUT: Duration = Duration::from_secs(60);
/// DDI file name inside a version folder.
pub const DDI_IMAGE: &str = "DeveloperDiskImage.dmg";
/// DDI signature file name inside a version folder.
pub const DDI_SIGNATURE: &str = "DeveloperDiskImage.dmg.signature";

/// Why an `idevicescreenshot` call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScreenshotFailure {
    /// Windows can't see an iPhone.
    NoDevice,
    /// The iPhone hasn't trusted this PC (lockdown pairing failed).
    NotPaired,
    /// `screenshotr` isn't running: the developer disk image isn't mounted.
    NeedsDiskImage,
    /// Anything else (tool output tail).
    Other(String),
}

/// Classify `idevicescreenshot` output (stdout + stderr).
pub fn classify_failure(output: &str) -> ScreenshotFailure {
    let lower = output.to_ascii_lowercase();
    if lower.contains("screenshotr") || lower.contains("developer disk image") {
        ScreenshotFailure::NeedsDiskImage
    } else if lower.contains("no device found") || lower.contains("device not found") {
        ScreenshotFailure::NoDevice
    } else if lower.contains("lockdown")
        || lower.contains("pair")
        || lower.contains("trust")
        || lower.contains("password protected")
    {
        ScreenshotFailure::NotPaired
    } else {
        let tail: Vec<&str> = output.lines().filter(|l| !l.trim().is_empty()).collect();
        let start = tail.len().saturating_sub(3);
        ScreenshotFailure::Other(tail[start..].join(" / "))
    }
}

/// `major.minor` of an iOS version (`"16.7.2"` → `"16.7"`), or `None` if unparsable.
pub fn ddi_version(product_version: &str) -> Option<String> {
    let mut parts = product_version.trim().split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next().map_or(Some(0), |m| m.parse().ok())?;
    Some(format!("{major}.{minor}"))
}

/// iOS 17 and later use a personalized disk image that `ideviceimagemounter`
/// can't mount from a plain `.dmg` + `.signature` pair.
pub fn needs_personalized_ddi(product_version: &str) -> bool {
    product_version
        .trim()
        .split('.')
        .next()
        .and_then(|m| m.parse::<u32>().ok())
        .is_some_and(|major| major >= 17)
}

fn with_udid(spec: CommandSpec, udid: Option<&str>) -> CommandSpec {
    match udid {
        Some(u) => spec.arg("-u").arg(u),
        None => spec,
    }
}

/// `idevicescreenshot [-u udid] <path>`.
pub fn screenshot_spec(udid: Option<&str>, path: &Path) -> CommandSpec {
    with_udid(CommandSpec::new("idevicescreenshot"), udid)
        .arg(path.to_string_lossy())
        .timeout(SCREENSHOT_TIMEOUT)
}

/// `ideviceinfo [-u udid] -k ProductVersion`.
pub fn product_version_spec(udid: Option<&str>) -> CommandSpec {
    with_udid(CommandSpec::new("ideviceinfo"), udid)
        .args(["-k", "ProductVersion"])
        .timeout(SCREENSHOT_TIMEOUT)
}

/// `ideviceimagemounter [-u udid] <image> <signature>`.
pub fn mount_spec(udid: Option<&str>, image: &Path, signature: &Path) -> CommandSpec {
    with_udid(CommandSpec::new("ideviceimagemounter"), udid)
        .arg(image.to_string_lossy())
        .arg(signature.to_string_lossy())
        .timeout(MOUNT_TIMEOUT)
}

/// Image format from magic bytes; `None` for anything the UI can't show (e.g.
/// the TIFF that very old iOS versions return).
pub fn screenshot_format(data: &[u8]) -> Option<FrameFormat> {
    if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some(FrameFormat::Png)
    } else if data.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(FrameFormat::Jpeg)
    } else {
        None
    }
}

/// Polling period for `target_fps` (capped at [`MAX_USB_SCREENSHOT_FPS`]).
pub fn usb_screenshot_interval(target_fps: u32) -> Duration {
    let fps = target_fps.clamp(1, MAX_USB_SCREENSHOT_FPS);
    Duration::from_micros(1_000_000 / u64::from(fps))
}

/// User-facing error for a failure (`version` = iOS version, when known).
pub fn failure_error(
    failure: &ScreenshotFailure,
    version: Option<&str>,
    ddi_root: Option<&Path>,
) -> MirrorError {
    let msg = match failure {
        ScreenshotFailure::NoDevice => "USB screenshots: Windows can't see an iPhone. Plug it in \
             and unlock it. If it is shared with WSL (usbipd), Windows can't use it at the same \
             time: detach it, or switch Mirror backend to \"QuickTime USB\" in Settings."
            .to_string(),
        ScreenshotFailure::NotPaired => "USB screenshots: the iPhone hasn't trusted this PC yet. \
             Unlock it and tap \"Trust\" on the \"Trust This Computer?\" prompt, then start \
             mirroring again."
            .to_string(),
        ScreenshotFailure::NeedsDiskImage => match version {
            Some(v) if needs_personalized_ddi(v) => format!(
                "USB screenshots need the developer disk image, and iOS {v} uses a personalized \
                 one that can't be mounted from Windows yet. Switch Mirror backend to \
                 \"UxPlay (AirPlay)\" or \"WDA screenshots\" in Settings."
            ),
            _ => {
                let ver = version
                    .and_then(ddi_version)
                    .unwrap_or_else(|| "<version>".into());
                let dir = ddi_root
                    .map(|d| d.join(&ver).display().to_string())
                    .unwrap_or_else(|| format!("%LOCALAPPDATA%\\WinIOS-Studio\\cache\\ddi\\{ver}"));
                format!(
                    "USB screenshots need the iPhone's developer disk image mounted. Copy \
                     {DDI_IMAGE} and {DDI_SIGNATURE} for iOS {ver} (from Xcode: \
                     Contents/Developer/Platforms/iPhoneOS.platform/DeviceSupport/{ver}) into \
                     {dir} and start mirroring again; WinIOS mounts it automatically."
                )
            }
        },
        ScreenshotFailure::Other(tail) if tail.is_empty() => {
            "USB screenshot failed (idevicescreenshot gave no output)".to_string()
        }
        ScreenshotFailure::Other(tail) => format!("USB screenshot failed: {tail}"),
    };
    MirrorError::Capture(msg)
}

/// Everything the `UsbScreenshot` loop needs.
#[derive(Debug, Clone)]
pub(crate) struct UsbScreenshotter {
    pub runner: SharedRunner,
    pub udid: Option<String>,
    /// Temporary file `idevicescreenshot` writes to.
    pub path: PathBuf,
    /// Root of the per-version DDI folders.
    pub ddi_root: Option<PathBuf>,
}

impl UsbScreenshotter {
    /// Take one screenshot. `Err` carries the classified failure.
    async fn capture(&self) -> std::result::Result<Vec<u8>, ScreenshotFailure> {
        let spec = screenshot_spec(self.udid.as_deref(), &self.path);
        let out = match self.runner.run(&spec).await {
            Ok(out) => out,
            Err(err) => return Err(ScreenshotFailure::Other(err.to_string())),
        };
        let text = format!("{}\n{}", out.stdout, out.stderr);
        if !out.success() {
            return Err(classify_failure(&text));
        }
        let data = tokio::fs::read(&self.path)
            .await
            .map_err(|e| ScreenshotFailure::Other(format!("cannot read screenshot: {e}")))?;
        let _ = tokio::fs::remove_file(&self.path).await;
        if screenshot_format(&data).is_none() {
            return Err(ScreenshotFailure::Other(
                "the iPhone returned an image format WinIOS can't show (TIFF); \
                 this iOS version is too old for USB screenshots"
                    .into(),
            ));
        }
        Ok(data)
    }

    async fn product_version(&self) -> Option<String> {
        let out = self
            .runner
            .run(&product_version_spec(self.udid.as_deref()))
            .await
            .ok()?;
        let v = out.stdout.trim().to_string();
        (out.success() && !v.is_empty()).then_some(v)
    }

    /// Mount the DDI for `version` from `ddi_root`, if present. Returns whether
    /// a mount was attempted successfully.
    async fn mount_disk_image(&self, version: &str) -> bool {
        let (Some(root), Some(ver)) = (&self.ddi_root, ddi_version(version)) else {
            return false;
        };
        let image = root.join(&ver).join(DDI_IMAGE);
        let signature = root.join(&ver).join(DDI_SIGNATURE);
        let present = tokio::fs::try_exists(&image).await.unwrap_or(false)
            && tokio::fs::try_exists(&signature).await.unwrap_or(false);
        if !present {
            tracing::info!(dir = %root.join(&ver).display(), "no developer disk image to mount");
            return false;
        }
        let spec = mount_spec(self.udid.as_deref(), &image, &signature);
        tracing::info!(cmd = %spec, "mounting developer disk image");
        match self.runner.run(&spec).await {
            Ok(out) if out.success() => true,
            Ok(out) => {
                tracing::warn!(stderr = %out.stderr, "mounting developer disk image failed");
                false
            }
            Err(err) => {
                tracing::warn!(%err, "mounting developer disk image failed");
                false
            }
        }
    }

    /// First screenshot: fails fast with a clear error, mounting the DDI if needed.
    pub(crate) async fn probe(&self) -> Result<Vec<u8>> {
        match self.capture().await {
            Ok(image) => Ok(image),
            Err(ScreenshotFailure::NeedsDiskImage) => {
                let version = self.product_version().await;
                let mountable = version
                    .as_deref()
                    .is_some_and(|v| !needs_personalized_ddi(v));
                if mountable {
                    if let Some(v) = version.as_deref() {
                        if self.mount_disk_image(v).await {
                            if let Ok(image) = self.capture().await {
                                return Ok(image);
                            }
                        }
                    }
                }
                Err(failure_error(
                    &ScreenshotFailure::NeedsDiskImage,
                    version.as_deref(),
                    self.ddi_root.as_deref(),
                ))
            }
            Err(other) => Err(failure_error(&other, None, self.ddi_root.as_deref())),
        }
    }
}

fn emit(sink: &mut FrameSink, image: Vec<u8>, started: Instant) {
    let latency_ms = started.elapsed().as_secs_f32() * 1000.0;
    let format = screenshot_format(&image).unwrap_or(FrameFormat::Png);
    let dims = image_dimensions(&image);
    sink.emit(
        format,
        true,
        bytes::Bytes::from(image),
        dims,
        Some(latency_ms),
    );
}

/// Poll screenshots at `interval`, starting with the probe's `first` image.
pub(crate) async fn run_usb(
    shooter: &UsbScreenshotter,
    first: Vec<u8>,
    interval: Duration,
    sink: &mut FrameSink,
) -> Result<()> {
    emit(sink, first, Instant::now());
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ticker.tick().await;
    let mut failures = 0u32;
    loop {
        ticker.tick().await;
        let started = Instant::now();
        match shooter.capture().await {
            Ok(image) => {
                failures = 0;
                emit(sink, image, started);
            }
            Err(failure) => {
                failures += 1;
                tracing::warn!(?failure, failures, "USB screenshot failed");
                if failures >= MAX_SCREENSHOT_FAILURES {
                    return Err(failure_error(&failure, None, shooter.ddi_root.as_deref()));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_real_tool_output() {
        assert_eq!(
            classify_failure(
                "Could not start screenshotr service! Remember that you have to mount the \
                 Developer disk image on your device if you want to use the screenshotr service."
            ),
            ScreenshotFailure::NeedsDiskImage
        );
        assert_eq!(
            classify_failure("No device found, is it plugged in?"),
            ScreenshotFailure::NoDevice
        );
        assert_eq!(
            classify_failure("ERROR: Could not connect to lockdownd, error code -18"),
            ScreenshotFailure::NotPaired
        );
        assert_eq!(
            classify_failure("\nboom\n\nreally bad\n"),
            ScreenshotFailure::Other("boom / really bad".into())
        );
    }

    #[test]
    fn ddi_versions() {
        assert_eq!(ddi_version("16.7.2").as_deref(), Some("16.7"));
        assert_eq!(ddi_version("15").as_deref(), Some("15.0"));
        assert_eq!(ddi_version("x"), None);
        assert!(needs_personalized_ddi("17.0.3"));
        assert!(needs_personalized_ddi("18.1"));
        assert!(!needs_personalized_ddi("16.7.2"));
        assert!(!needs_personalized_ddi("garbage"));
    }

    #[test]
    fn specs_include_udid_only_when_given() {
        let p = Path::new("shot.png");
        assert_eq!(screenshot_spec(None, p).args, vec!["shot.png".to_string()]);
        assert_eq!(
            screenshot_spec(Some("abc"), p).args,
            vec!["-u".to_string(), "abc".into(), "shot.png".into()]
        );
        assert_eq!(
            product_version_spec(Some("abc")).args,
            vec!["-u", "abc", "-k", "ProductVersion"]
        );
        let m = mount_spec(None, Path::new("a.dmg"), Path::new("a.dmg.signature"));
        assert_eq!(m.program, "ideviceimagemounter");
        assert_eq!(m.args, vec!["a.dmg", "a.dmg.signature"]);
    }

    #[test]
    fn formats_and_interval() {
        assert_eq!(screenshot_format(b"\x89PNG\r\n"), Some(FrameFormat::Png));
        assert_eq!(
            screenshot_format(&[0xff, 0xd8, 0xff, 0xe0]),
            Some(FrameFormat::Jpeg)
        );
        assert_eq!(screenshot_format(b"II*\0"), None);
        assert_eq!(usb_screenshot_interval(60), Duration::from_millis(200));
        assert_eq!(usb_screenshot_interval(0), Duration::from_secs(1));
    }

    #[test]
    fn error_messages_are_actionable() {
        let e = failure_error(
            &ScreenshotFailure::NeedsDiskImage,
            Some("16.7.2"),
            Some(Path::new("D")),
        );
        let s = e.to_string();
        assert!(s.contains("16.7") && s.contains(DDI_SIGNATURE), "{s}");
        let e = failure_error(&ScreenshotFailure::NeedsDiskImage, Some("17.4"), None);
        assert!(e.to_string().contains("personalized"), "{e}");
        let e = failure_error(&ScreenshotFailure::NoDevice, None, None);
        assert!(e.to_string().contains("usbipd"), "{e}");
    }
}
