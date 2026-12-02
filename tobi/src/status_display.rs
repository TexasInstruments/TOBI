//! Optional 96x16 OLED status. A separate process owns the framebuffer so slow
//! catalog requests and display failures cannot hold up the installer. Each UI
//! publishes its own RAM-backed status; an active install takes priority.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::app::{App, Screen, SystemStatus};
use crate::installer::RunMode;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct DisplayStatus {
    priority: u8,
    first: String,
    second: String,
}

impl DisplayStatus {
    #[cfg(any(target_os = "linux", test))]
    fn starting() -> Self {
        Self::new(1, "TOBI STARTING", "LOADING CATALOG")
    }

    fn new(priority: u8, first: impl Into<String>, second: impl Into<String>) -> Self {
        Self {
            priority,
            first: first.into(),
            second: second.into(),
        }
    }

    fn idle(network: &SystemStatus) -> Self {
        use crate::network::LinkState;
        Self::new(
            0,
            match network.ethernet_link {
                LinkState::Up => "TOBI ETH UP",
                LinkState::Down => "TOBI ETH DOWN",
                LinkState::Unknown => "TOBI ETH UNKNOWN",
                LinkState::Missing => "NO ETHERNET",
            },
            match network.ethernet_link {
                LinkState::Up => network
                    .ethernet_ip
                    .clone()
                    .unwrap_or_else(|| "WAITING FOR DHCP".into()),
                LinkState::Down => "NO LINK".into(),
                LinkState::Unknown => network
                    .ethernet_ip
                    .clone()
                    .unwrap_or_else(|| "PRESS L FOR LOG".into()),
                LinkState::Missing => "CHECK DRIVERS".into(),
            },
        )
    }

    fn from_app(app: &App) -> Self {
        let target = app
            .selected_target()
            .and_then(|target| target.path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        match app.screen() {
            Screen::Installing => Self::installing(app.status(), app.progress(), &target),
            Screen::Complete => Self::new(2, "FLASH COMPLETE", target),
            Screen::Error => Self::new(2, "TOBI ERROR", "SEE CONSOLE"),
            _ => Self::idle(app.system_status()),
        }
    }

    fn installing(
        status: &str,
        progress: Option<&crate::app::ProgressState>,
        target: &str,
    ) -> Self {
        let phase = status.to_ascii_lowercase();
        if phase.starts_with("verif") {
            Self::new(3, "VERIFYING", "IMAGE CHECKSUMS")
        } else if phase.starts_with("checking") {
            Self::new(3, "CHECKING IMAGE", "IMAGE SIZE")
        } else if phase.contains("sync") {
            Self::new(3, "SYNCING TARGET", "PLEASE WAIT")
        } else if phase.contains("retry") || phase.contains("interrupted") {
            Self::new(3, "RETRY DOWNLOAD", target)
        } else if phase.contains("boot") || phase.contains("uenv") {
            Self::new(3, "PREPARING BOOT", target)
        } else if phase.contains("writ") {
            let percent = progress.and_then(|progress| {
                progress.total.filter(|total| *total > 0).map(|total| {
                    ((u128::from(progress.current) * 100 / u128::from(total)).min(100)) as u8
                })
            });
            Self::new(
                3,
                percent
                    .map(|percent| format!("FLASHING {percent}%"))
                    .unwrap_or_else(|| "FLASHING".to_string()),
                target,
            )
        } else if phase.contains("opening") {
            Self::new(3, "OPENING IMAGE", target)
        } else {
            Self::new(3, "INSTALLING", target)
        }
    }
}

#[derive(Default)]
pub(crate) struct StatusPublisher {
    path: Option<PathBuf>,
    last: Option<DisplayStatus>,
}

impl StatusPublisher {
    pub(crate) fn start(mode: RunMode) -> Self {
        #[cfg(target_os = "linux")]
        if mode == RunMode::Live && linux::find_framebuffer().is_some() {
            match Self::in_directory(std::path::Path::new(linux::STATUS_DIR)) {
                Ok(mut publisher) => {
                    publisher.publish(DisplayStatus::starting());
                    return publisher;
                }
                Err(error) => eprintln!("OLED status unavailable: {error}"),
            }
        }
        let _ = mode;
        Self::default()
    }

    #[cfg(any(target_os = "linux", test))]
    fn in_directory(directory: &std::path::Path) -> std::io::Result<Self> {
        fs::create_dir_all(directory)?;
        Ok(Self {
            path: Some(directory.join(format!("{}.json", std::process::id()))),
            last: None,
        })
    }

    pub(crate) fn update(&mut self, app: &App) {
        if self.path.is_some() {
            self.publish(DisplayStatus::from_app(app));
        }
    }

    fn publish(&mut self, status: DisplayStatus) {
        let Some(path) = self.path.as_ref() else {
            return;
        };
        if self.last.as_ref() == Some(&status) {
            return;
        }
        let temporary = path.with_extension("tmp");
        let result = (|| -> anyhow::Result<()> {
            fs::write(&temporary, serde_json::to_vec(&status)?)?;
            fs::rename(&temporary, path)?;
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("OLED status unavailable: {error}");
            let _ = fs::remove_file(&temporary);
            let _ = fs::remove_file(path);
            self.path = None;
        } else {
            self.last = Some(status);
        }
    }
}

impl Drop for StatusPublisher {
    fn drop(&mut self) {
        if let Some(path) = self.path.as_ref() {
            let _ = fs::remove_file(path);
        }
    }
}

pub(crate) fn run() -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    return linux::run();
    #[cfg(not(target_os = "linux"))]
    anyhow::bail!("OLED status display requires Linux")
}

pub(crate) fn prepare_reboot() -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    return linux::prepare_reboot();
    #[cfg(not(target_os = "linux"))]
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn select_status(
    statuses: impl Iterator<Item = (std::time::SystemTime, DisplayStatus)>,
) -> Option<DisplayStatus> {
    statuses
        .max_by_key(|(changed, status)| (status.priority, *changed))
        .map(|(_, status)| status)
}

/// SSD1307 fbdev consumes rows with the leftmost pixel in bit zero; the
/// kernel converts this into SSD1306 controller pages. This is not page data.
#[cfg(any(target_os = "linux", test))]
fn render(status: &DisplayStatus, stride: usize) -> Vec<u8> {
    let mut pixels = vec![0; stride * 16];
    for (line, text) in [&status.first, &status.second].into_iter().enumerate() {
        for (column, ch) in text.chars().take(16).enumerate() {
            for (dx, bits) in glyph(ch.to_ascii_uppercase()).into_iter().enumerate() {
                for dy in 0..7 {
                    if bits & (1 << dy) != 0 {
                        let x = column * 6 + dx;
                        pixels[(line * 8 + dy) * stride + x / 8] |= 1 << (x % 8);
                    }
                }
            }
        }
    }
    pixels
}

// Five columns of seven pixels, with one blank column between characters.
#[cfg(any(target_os = "linux", test))]
fn glyph(ch: char) -> [u8; 5] {
    match ch {
        ' ' => [0; 5],
        'A' => [0x7e, 0x11, 0x11, 0x11, 0x7e],
        'B' => [0x7f, 0x49, 0x49, 0x49, 0x36],
        'C' => [0x3e, 0x41, 0x41, 0x41, 0x22],
        'D' => [0x7f, 0x41, 0x41, 0x22, 0x1c],
        'E' => [0x7f, 0x49, 0x49, 0x49, 0x41],
        'F' => [0x7f, 0x09, 0x09, 0x09, 0x01],
        'G' => [0x3e, 0x41, 0x49, 0x49, 0x7a],
        'H' => [0x7f, 0x08, 0x08, 0x08, 0x7f],
        'I' => [0, 0x41, 0x7f, 0x41, 0],
        'J' => [0x20, 0x40, 0x41, 0x3f, 0x01],
        'K' => [0x7f, 0x08, 0x14, 0x22, 0x41],
        'L' => [0x7f, 0x40, 0x40, 0x40, 0x40],
        'M' => [0x7f, 0x02, 0x0c, 0x02, 0x7f],
        'N' => [0x7f, 0x04, 0x08, 0x10, 0x7f],
        'O' => [0x3e, 0x41, 0x41, 0x41, 0x3e],
        'P' => [0x7f, 0x09, 0x09, 0x09, 0x06],
        'Q' => [0x3e, 0x41, 0x51, 0x21, 0x5e],
        'R' => [0x7f, 0x09, 0x19, 0x29, 0x46],
        'S' => [0x46, 0x49, 0x49, 0x49, 0x31],
        'T' => [0x01, 0x01, 0x7f, 0x01, 0x01],
        'U' => [0x3f, 0x40, 0x40, 0x40, 0x3f],
        'V' => [0x1f, 0x20, 0x40, 0x20, 0x1f],
        'W' => [0x3f, 0x40, 0x38, 0x40, 0x3f],
        'X' => [0x63, 0x14, 0x08, 0x14, 0x63],
        'Y' => [0x07, 0x08, 0x70, 0x08, 0x07],
        'Z' => [0x61, 0x51, 0x49, 0x45, 0x43],
        '0' => [0x3e, 0x51, 0x49, 0x45, 0x3e],
        '1' => [0, 0x42, 0x7f, 0x40, 0],
        '2' => [0x42, 0x61, 0x51, 0x49, 0x46],
        '3' => [0x21, 0x41, 0x45, 0x4b, 0x31],
        '4' => [0x18, 0x14, 0x12, 0x7f, 0x10],
        '5' => [0x27, 0x45, 0x45, 0x45, 0x39],
        '6' => [0x3c, 0x4a, 0x49, 0x49, 0x30],
        '7' => [0x01, 0x71, 0x09, 0x05, 0x03],
        '8' => [0x36, 0x49, 0x49, 0x49, 0x36],
        '9' => [0x06, 0x49, 0x49, 0x29, 0x1e],
        '.' => [0, 0x60, 0x60, 0, 0],
        '%' => [0x63, 0x13, 0x08, 0x64, 0x63],
        '/' => [0x20, 0x10, 0x08, 0x04, 0x02],
        '-' => [0x08; 5],
        '_' => [0x40; 5],
        ':' => [0, 0x36, 0x36, 0, 0],
        _ => [0x02, 0x01, 0x51, 0x09, 0x06],
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use anyhow::Context;
    use std::fs::{File, OpenOptions};
    use std::io::{Seek, SeekFrom, Write};
    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    pub(super) const STATUS_DIR: &str = "/run/tobi-oled";
    const STOP_PATH: &str = "/run/tobi-oled-stop";
    const LOCK_PATH: &str = "/run/tobi-oled.lock";
    static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

    extern "C" fn request_stop(_: libc::c_int) {
        STOP_REQUESTED.store(true, Ordering::Relaxed);
    }

    fn install_stop_handlers() -> std::io::Result<()> {
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = request_stop as *const () as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        for signal in [libc::SIGTERM, libc::SIGINT] {
            if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }

    struct OledFramebuffer {
        file: File,
        blank: PathBuf,
        stride: usize,
    }

    impl OledFramebuffer {
        fn open(path: &std::path::Path, stride: usize) -> anyhow::Result<Self> {
            Ok(Self {
                file: File::options()
                    .write(true)
                    .open(path)
                    .with_context(|| format!("open {}", path.display()))?,
                blank: PathBuf::from("/sys/class/graphics")
                    .join(path.file_name().context("OLED device name missing")?)
                    .join("blank"),
                stride,
            })
        }

        fn write_frame(&mut self, pixels: &[u8]) -> std::io::Result<()> {
            self.file.seek(SeekFrom::Start(0))?;
            self.file.write_all(pixels)
        }

        fn clear_and_blank(&mut self) -> anyhow::Result<()> {
            let cleared = self
                .write_frame(&vec![0; self.stride * 16])
                .context("clear OLED pixels");
            // Always try DISPLAY_OFF even if the pixel write failed.
            let blanked = fs::write(&self.blank, "4").context("disable OLED display");
            cleared.and(blanked)
        }
    }

    impl Drop for OledFramebuffer {
        fn drop(&mut self) {
            if let Err(error) = self.clear_and_blank() {
                eprintln!("Could not clear OLED on service exit: {error:#}");
            }
        }
    }

    fn display_lock() -> std::io::Result<File> {
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(LOCK_PATH)
    }

    pub(super) fn prepare_reboot() -> anyhow::Result<()> {
        let Some((path, stride)) = find_framebuffer() else {
            return Ok(());
        };
        // Prevent the service from repainting while this process prepares reboot.
        fs::write(STOP_PATH, "reboot\n").context("stop OLED service")?;
        let lock = display_lock()?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::WouldBlock {
                return Err(error.into());
            }
            if Instant::now() >= deadline {
                anyhow::bail!("OLED service did not stop before reboot");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        OledFramebuffer::open(&path, stride)?.clear_and_blank()
    }

    pub(super) fn find_framebuffer() -> Option<(PathBuf, usize)> {
        find_framebuffer_in(std::path::Path::new("/sys/class/graphics"))
    }

    fn find_framebuffer_in(graphics: &std::path::Path) -> Option<(PathBuf, usize)> {
        fs::read_dir(graphics)
            .ok()?
            .filter_map(Result::ok)
            .find_map(|entry| {
                let name = entry.file_name();
                if !name.to_str()?.starts_with("fb")
                    || fs::read_to_string(entry.path().join("name")).ok()?.trim()
                        != "Solomon SSD1307"
                    || fs::read_to_string(entry.path().join("virtual_size"))
                        .ok()?
                        .trim()
                        != "96,16"
                    || fs::read_to_string(entry.path().join("bits_per_pixel"))
                        .ok()?
                        .trim()
                        != "1"
                {
                    return None;
                }
                let stride = fs::read_to_string(entry.path().join("stride"))
                    .ok()?
                    .trim()
                    .parse::<usize>()
                    .ok()?;
                (12..=256)
                    .contains(&stride)
                    .then(|| (PathBuf::from("/dev").join(name), stride))
            })
    }

    fn latest_status() -> Option<DisplayStatus> {
        let entries = fs::read_dir(STATUS_DIR).ok()?;
        select_status(entries.filter_map(Result::ok).filter_map(|entry| {
            let path = entry.path();
            if path.extension()?.to_str()? != "json" {
                return None;
            }
            let pid = path.file_stem()?.to_str()?.parse::<u32>().ok()?;
            if !PathBuf::from(format!("/proc/{pid}")).is_dir() {
                let _ = fs::remove_file(path);
                return None;
            }
            let metadata = entry.metadata().ok()?;
            if metadata.len() > 4096 {
                return None;
            }
            let status: DisplayStatus = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
            Some((metadata.modified().ok()?, status))
        }))
    }

    pub(super) fn run() -> anyhow::Result<()> {
        let Some((path, stride)) = find_framebuffer() else {
            eprintln!("No supported 96x16 OLED framebuffer; status display disabled.");
            return Ok(());
        };
        let _lock = display_lock()?;
        // Only the display service owns the panel. UI and installer processes
        // never perform I2C or framebuffer writes.
        if unsafe { libc::flock(_lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(std::io::Error::last_os_error()).context("OLED service is already running");
        }
        install_stop_handlers()?;
        let mut framebuffer = OledFramebuffer::open(&path, stride)?;
        framebuffer.clear_and_blank()?;
        if PathBuf::from(STOP_PATH).exists() {
            return Ok(());
        }
        fs::write(&framebuffer.blank, "0").context("unblank OLED")?;
        eprintln!(
            "TOBI OLED status on {} (96x16, stride {stride}).",
            path.display()
        );
        let mut network = crate::app::read_system_status();
        let mut network_checked = Instant::now();
        let mut last = Vec::new();
        while !STOP_REQUESTED.load(Ordering::Relaxed) && !PathBuf::from(STOP_PATH).exists() {
            if network_checked.elapsed() >= Duration::from_secs(1) {
                network = crate::app::read_system_status();
                network_checked = Instant::now();
            }
            let status = latest_status()
                .filter(|status| status.priority > 0)
                .unwrap_or_else(|| DisplayStatus::idle(&network));
            let pixels = render(&status, stride);
            if pixels != last {
                framebuffer
                    .write_frame(&pixels)
                    .context("write OLED framebuffer")?;
                last = pixels;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_supported_monochrome_oled_can_be_opened() {
            let root = tempfile::tempdir().unwrap();
            let fb = root.path().join("fb7");
            fs::create_dir(&fb).unwrap();
            fs::write(fb.join("name"), "Solomon SSD1307\n").unwrap();
            fs::write(fb.join("virtual_size"), "96,16\n").unwrap();
            fs::write(fb.join("bits_per_pixel"), "1\n").unwrap();
            fs::write(fb.join("stride"), "12\n").unwrap();
            assert_eq!(
                find_framebuffer_in(root.path()),
                Some((PathBuf::from("/dev/fb7"), 12))
            );
            for (property, bad, good) in [
                ("name", "HDMI", "Solomon SSD1307"),
                ("virtual_size", "128,64", "96,16"),
                ("bits_per_pixel", "32", "1"),
                ("stride", "11", "12"),
                ("stride", "99999999", "12"),
            ] {
                fs::write(fb.join(property), bad).unwrap();
                assert!(find_framebuffer_in(root.path()).is_none(), "{property}");
                fs::write(fb.join(property), good).unwrap();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    #[test]
    fn idle_shows_link_and_full_ipv4_without_interface_or_prefix() {
        let mut network = SystemStatus {
            time: String::new(),
            ip: "eth0 255.255.255.255/24".into(),
            ethernet: "connected (eth0 255.255.255.255/24)".into(),
            ethernet_link: crate::network::LinkState::Up,
            ethernet_ip: Some("255.255.255.255".into()),
        };
        assert_eq!(
            DisplayStatus::idle(&network),
            DisplayStatus::new(0, "TOBI ETH UP", "255.255.255.255")
        );
        network.ip = "no IPv4".into();
        network.ethernet = "connected (eth1, waiting for DHCP)".into();
        network.ethernet_ip = None;
        assert_eq!(DisplayStatus::idle(&network).second, "WAITING FOR DHCP");
        network.ethernet = "not connected".into();
        network.ethernet_link = crate::network::LinkState::Down;
        assert_eq!(
            DisplayStatus::idle(&network),
            DisplayStatus::new(0, "TOBI ETH DOWN", "NO LINK")
        );
    }

    #[test]
    fn connected_port_address_wins_over_stale_primary_address() {
        let mut network = SystemStatus {
            time: String::new(),
            ip: "eth0 10.1.1.1".into(),
            ethernet: "connected (eth1 192.168.1.5)".into(),
            ethernet_link: crate::network::LinkState::Up,
            ethernet_ip: Some("192.168.1.5".into()),
        };
        assert_eq!(DisplayStatus::idle(&network).second, "192.168.1.5");
        network.ethernet = "connected (eth1, waiting for DHCP)".into();
        network.ethernet_ip = None;
        assert_eq!(DisplayStatus::idle(&network).second, "WAITING FOR DHCP");
        network.ethernet_link = crate::network::LinkState::Unknown;
        assert_eq!(DisplayStatus::idle(&network).first, "TOBI ETH UNKNOWN");
        network.ethernet_link = crate::network::LinkState::Missing;
        assert_eq!(DisplayStatus::idle(&network).first, "NO ETHERNET");
    }

    #[test]
    fn install_phase_supersedes_old_write_progress_and_handles_unknown_size() {
        let mut progress = crate::app::ProgressState {
            phase: "Writing image".into(),
            current: 42,
            total: Some(100),
            source_current: None,
            source_total: None,
        };
        assert_eq!(
            DisplayStatus::installing("Writing image", Some(&progress), "mmcblk0").first,
            "FLASHING 42%"
        );
        assert_eq!(
            DisplayStatus::installing("Verifying image checksums", Some(&progress), "mmcblk0")
                .first,
            "VERIFYING"
        );
        assert_eq!(
            DisplayStatus::installing("Syncing target", Some(&progress), "mmcblk0").first,
            "SYNCING TARGET"
        );
        assert_eq!(
            DisplayStatus::installing("Patching boot media", Some(&progress), "mmcblk0").first,
            "PREPARING BOOT"
        );
        assert_eq!(
            DisplayStatus::installing("Checking image size", Some(&progress), "mmcblk0").first,
            "CHECKING IMAGE"
        );
        progress.total = None;
        assert_eq!(
            DisplayStatus::installing("Writing image", Some(&progress), "mmcblk0").first,
            "FLASHING"
        );
        progress.total = Some(0);
        assert_eq!(
            DisplayStatus::installing("Writing image", Some(&progress), "mmcblk0").first,
            "FLASHING"
        );
        progress.total = Some(1);
        progress.current = u64::MAX;
        assert_eq!(
            DisplayStatus::installing("Writing image", Some(&progress), "mmcblk0").first,
            "FLASHING 100%"
        );
    }

    #[test]
    fn other_idle_console_cannot_hide_install_or_result() {
        let now = SystemTime::now();
        let idle = DisplayStatus::new(0, "TOBI ETH UP", "1.2.3.4");
        let complete = DisplayStatus::new(2, "FLASH COMPLETE", "MMCBLK0");
        let installing = DisplayStatus::new(3, "FLASHING 42%", "MMCBLK0");
        assert_eq!(
            select_status(
                [
                    (now, installing.clone()),
                    (now + Duration::from_secs(1), complete.clone()),
                    (now + Duration::from_secs(2), idle.clone())
                ]
                .into_iter()
            ),
            Some(installing)
        );
        assert_eq!(
            select_status(
                [
                    (now, complete.clone()),
                    (now + Duration::from_secs(2), idle)
                ]
                .into_iter()
            ),
            Some(complete)
        );
    }

    #[test]
    fn most_recent_status_wins_with_equal_priority() {
        let now = SystemTime::now();
        let first = DisplayStatus::starting();
        let second = DisplayStatus::new(1, "STARTING", "NEW SESSION");
        assert_eq!(
            select_status(
                [(now, first), (now + Duration::from_secs(1), second.clone())].into_iter()
            ),
            Some(second)
        );
    }

    #[test]
    fn framebuffer_uses_rows_lsb_pixels_and_respects_stride() {
        let pixels = render(&DisplayStatus::new(0, "A", "."), 16);
        assert_eq!(pixels.len(), 256);
        // A's top row is .###.; second row is #...#.
        assert_eq!(pixels[0], 0b0000_1110);
        assert_eq!(pixels[16], 0b0001_0001);
        // A period is at y=13,14 in the second line, columns 1 and 2.
        assert_eq!(pixels[13 * 16], 0b0000_0110);
        for row in pixels.chunks(16) {
            assert!(row[12..].iter().all(|byte| *byte == 0));
        }
        let full = render(
            &DisplayStatus::new(0, "255.255.255.255", "ABCDEFGHIJKLMNOPextra"),
            12,
        );
        assert_eq!(full.len(), 192);
        assert_eq!(
            full,
            render(
                &DisplayStatus::new(0, "255.255.255.255", "ABCDEFGHIJKLMNOP"),
                12
            )
        );
    }

    #[test]
    fn status_publishing_is_atomic_and_removed_on_exit() {
        let directory = tempfile::tempdir().unwrap();
        let mut publisher = StatusPublisher::in_directory(directory.path()).unwrap();
        let path = publisher.path.clone().unwrap();
        publisher.publish(DisplayStatus::starting());
        let decoded: DisplayStatus = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(decoded, DisplayStatus::starting());
        assert!(!path.with_extension("tmp").exists());
        publisher.publish(DisplayStatus::new(3, "VERIFYING", "IMAGE CHECKSUMS"));
        assert_eq!(
            serde_json::from_slice::<DisplayStatus>(&fs::read(&path).unwrap())
                .unwrap()
                .priority,
            3
        );
        drop(publisher);
        assert!(!path.exists());
    }
}
