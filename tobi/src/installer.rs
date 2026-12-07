use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use clap::ValueEnum;
use flate2::read::GzDecoder;
use reqwest::StatusCode;
use reqwest::header::{CONTENT_RANGE, RANGE};
use sha2::{Digest, Sha256};
use xz2::read::XzDecoder;
use zstd::stream::read::Decoder as ZstdDecoder;

use crate::boot_patch::{
    BootPatchReport, BootPatchStatus, EmmcBootPartition, patch_installed_boot_media,
    target_needs_boot_patch,
};
use crate::boot_source::{boot_target_identity, current_boot_target};
use crate::device::{InstallTarget, TargetKind};
use crate::manifest::{ImageEntry, ImageFormat};
use crate::memory::ensure_image_memory;

const WRITE_BUFFER_SIZE: usize = 128 * 1024;
const WRITE_SYNC_INTERVAL: u64 = 64 * 1024 * 1024;
#[cfg(target_os = "linux")]
const MEMORY_LOG_PATH: &str = "/run/tobi-memory.log";

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum RunMode {
    Mock,
    Live,
}

#[derive(Clone, Debug)]
pub struct InstallRequest {
    pub update_boot_media: bool,
    pub boot_media_identity: Option<String>,
    pub image: ImageEntry,
    pub board_id: Option<String>,
    pub target: InstallTarget,
    pub run_mode: RunMode,
    pub allow_write: bool,
    pub proxy_url: Option<String>,
    pub reboot_after_install: bool,
}

#[derive(Clone, Debug)]
pub enum InstallEvent {
    Phase(String),
    Progress {
        phase: String,
        current: u64,
        total: Option<u64>,
        source_current: Option<u64>,
        source_total: Option<u64>,
    },
    Complete(String),
    Failed(String),
}

/// The web review retains the selected media so pathname reuse, including on a
/// download retry, cannot redirect a confirmed write to a different disk.
pub(crate) struct ReviewedMedia {
    pub target: File,
    pub source: Option<File>,
}

pub fn start_install(request: InstallRequest) -> Receiver<InstallEvent> {
    start_install_with_media(request, None)
}

pub(crate) fn start_install_with_media(
    request: InstallRequest,
    media: Option<ReviewedMedia>,
) -> Receiver<InstallEvent> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = match request.run_mode {
            RunMode::Mock => run_mock_install(&request, &tx),
            RunMode::Live => run_live_install(&request, &tx, media),
        };

        if let Err(error) = result {
            let _ = tx.send(InstallEvent::Failed(format!("{error:#}")));
        }
    });
    rx
}

/// Shared by target review and the writer. Always recheck immediately before install.
pub fn validate_install_destination(
    mode: RunMode,
    image: &ImageEntry,
    board_id: Option<&str>,
    target: &InstallTarget,
) -> anyhow::Result<()> {
    image.validate_persistent_target(board_id, target)?;
    if target.kind == TargetKind::File || mode == RunMode::Mock {
        return Ok(());
    }
    let resident = crate::persistent::resident_boot(mode)?;
    if resident {
        // Device hints supplied by --target can refer to a partition or alias.
        // Only whole devices enumerated by sysfs may be selected from resident recovery.
        let inventory = crate::device::list_devices(crate::device::DeviceMode::Live, None)?;
        let actual = inventory
            .iter()
            .find(|disk| disk.path == target.path && disk.kind == target.kind)
            .context("resident recovery requires a recognized whole storage device")?;
        validate_resident_install(actual.kind, image.is_persistent_emmc())?;
    }
    Ok(())
}

fn validate_resident_install(target: TargetKind, persistent_image: bool) -> anyhow::Result<()> {
    if target == TargetKind::Emmc && !persistent_image {
        bail!(
            "This image would erase resident TOBI from eMMC. Choose a persistent eMMC OS image, or use installer SD media to replace the whole disk."
        );
    }
    Ok(())
}

fn run_mock_install(request: &InstallRequest, tx: &Sender<InstallEvent>) -> anyhow::Result<()> {
    validate_install_destination(
        request.run_mode,
        &request.image,
        request.board_id.as_deref(),
        &request.target,
    )?;
    tx.send(InstallEvent::Phase(
        "Preparing RAM-only installer environment".to_string(),
    ))?;
    thread::sleep(Duration::from_millis(350));
    tx.send(InstallEvent::Phase(format!(
        "Selected {} for {}",
        request.image.name,
        request.target.path.display()
    )))?;
    thread::sleep(Duration::from_millis(350));

    let total = request
        .image
        .extract_size
        .or(request.image.image_download_size)
        .unwrap_or(100);
    let source_total = request.image.image_download_size.unwrap_or(total);
    for step in 0..=100 {
        let current = total.saturating_mul(step) / 100;
        tx.send(InstallEvent::Progress {
            phase: "Simulating download, decompression, write, and verify".to_string(),
            current,
            total: Some(total),
            source_current: Some(source_total.saturating_mul(step) / 100),
            source_total: Some(source_total),
        })?;
        thread::sleep(Duration::from_millis(28));
    }

    tx.send(InstallEvent::Complete(format!(
        "Install succeeded.\n\nImage: {}\nTarget: {}\n\nMock mode did not write any storage.",
        request.image.name, request.target.name
    )))?;
    Ok(())
}

fn run_live_install(
    request: &InstallRequest,
    tx: &Sender<InstallEvent>,
    mut media: Option<ReviewedMedia>,
) -> anyhow::Result<()> {
    if !request.allow_write {
        bail!("live mode refuses to write without --allow-write");
    }
    if request.image.url.starts_with("mock://") {
        bail!("mock images cannot be written in live mode");
    }
    // Every physical-media install shares a lock across framebuffer and serial
    // processes, so an ordinary OS write cannot race an automatic TOBI update.
    let install_lock_path = if request.target.kind == crate::device::TargetKind::File {
        std::env::temp_dir().join("tobi-file-install.lock")
    } else {
        Path::new("/run/tobi-install.lock").to_path_buf()
    };
    let _install_lock = lock_install(&install_lock_path)?;
    validate_install_destination(
        request.run_mode,
        &request.image,
        request.board_id.as_deref(),
        &request.target,
    )?;
    if request.update_boot_media && crate::persistent::resident_boot(request.run_mode)? {
        bail!("Whole-device TOBI self-update is disabled in resident recovery.");
    }
    ensure_image_memory(&request.image)?;
    log_memory_snapshot("live install: start");

    let attempts = if is_remote_image(&request.image) {
        3
    } else {
        1
    };
    let mut last_error = None;
    for attempt in 1..=attempts {
        if attempt > 1 {
            tx.send(InstallEvent::Progress {
                phase: format!("Retrying download from the beginning ({attempt}/{attempts})"),
                current: 0,
                total: request.image.extract_size,
                source_current: Some(0),
                source_total: request.image.image_download_size,
            })?;
        }

        match write_image_once(request, tx, attempt, attempts, media.as_ref()) {
            Ok(written) => {
                drop(media.take()); // Release exclusive disk access for eMMC boot setup.
                let boot_patch = patch_boot_media_after_install(request, tx)?;
                complete_successful_live_install(written, request, tx, boot_patch.as_ref())?;
                return Ok(());
            }
            Err(error) if attempt < attempts && is_retryable_download_error(&error) => {
                tx.send(InstallEvent::Phase(format!(
                    "Download interrupted: {error}. Retrying from byte 0."
                )))?;
                let _ = Command::new("sync").status();
                thread::sleep(Duration::from_secs(u64::from(attempt)));
                last_error = Some(error);
            }
            Err(error) => return Err(error),
        }
    }

    Err(last_error.unwrap_or_else(|| anyhow!("install failed")))
}

fn write_image_once(
    request: &InstallRequest,
    tx: &Sender<InstallEvent>,
    attempt: u8,
    attempts: u8,
    media: Option<&ReviewedMedia>,
) -> anyhow::Result<u64> {
    tx.send(InstallEvent::Phase(if attempts > 1 {
        format!("Opening source image (attempt {attempt}/{attempts})")
    } else {
        "Opening source image".to_string()
    }))?;
    log_memory_snapshot("install attempt: opening source");
    let source: Box<dyn Read + Send> = match media.and_then(|m| m.source.as_ref()) {
        Some(file) => Box::new(rewind_handle(file)?),
        None => open_image_source(&request.image, request.proxy_url.as_deref())?,
    };
    let hashing_source = HashingReader::new(source);
    let mut decoded = decoder_for_format(request.image.format, hashing_source)?;

    let target = if let Some(media) = media {
        rewind_handle(&media.target)?
    } else if request.update_boot_media {
        // Open without truncation, then verify this retained descriptor before
        // writing. A replaced device node must never turn an update into a file write.
        OpenOptions::new()
            .write(true)
            .open(&request.target.path)
            .context("failed to open the current boot media for update")?
    } else if request.image.is_persistent_emmc() {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_EXCL | libc::O_NOFOLLOW)
            .open(&request.target.path)
            .context("persistent eMMC target is mounted, busy, or unavailable")?
    } else {
        open_target(&request.target.path)?
    };

    if request.target.kind == TargetKind::File && !target.metadata()?.is_file() {
        bail!("the reviewed file target is no longer a regular file");
    }
    if request.image.is_persistent_emmc() {
        // The UI size/label is a snapshot. Recheck physical MMC type, capacity,
        // and node identity using the actual descriptor on every retry.
        boot_target_identity(RunMode::Live, &request.target)?;
        let required = request
            .image
            .extract_size
            .context("persistent image has no extracted size")?;
        if opened_update_capacity(&target, &request.target.path)? < required {
            bail!("the opened eMMC is too small for the persistent image");
        }
    }
    if request.update_boot_media {
        let current = current_boot_target(RunMode::Live, std::slice::from_ref(&request.target))
            .context("current boot media could not be verified before writing the update")?;
        if current.path != request.target.path {
            bail!("boot media changed before the update started; no data was written");
        }
        let expected = request
            .boot_media_identity
            .as_ref()
            .context("TOBI update is missing the original boot card identity")?;
        if boot_target_identity(RunMode::Live, &current)? != *expected {
            bail!("the boot card was replaced since the update prompt; no data was written");
        }
        let required = request
            .image
            .extract_size
            .context("TOBI update has no extracted size")?;
        let capacity = opened_update_capacity(&target, &current.path)?;
        if capacity < required {
            bail!("current boot media is too small for the TOBI update; no data was written");
        }
    }

    tx.send(InstallEvent::Phase(format!(
        "Writing {} to {}",
        request.image.name,
        request.target.path.display()
    )))?;

    let mut writer = BufWriter::with_capacity(WRITE_BUFFER_SIZE, target);
    let mut output_hash = Sha256::new();
    let total = request.image.extract_size;
    let mut written = 0_u64;
    let mut last_sync = 0_u64;
    let mut last_memory_log = 0_u64;
    let mut buffer = [0_u8; WRITE_BUFFER_SIZE];

    loop {
        let count = decoded
            .read(&mut buffer)
            .context("failed while reading image stream")?;
        if count == 0 {
            break;
        }
        if request.image.is_persistent_emmc()
            && total.is_some_and(|limit| written.saturating_add(count as u64) > limit)
        {
            bail!("persistent image exceeds its declared extracted size");
        }
        writer
            .write_all(&buffer[..count])
            .context("failed while writing target")?;
        output_hash.update(&buffer[..count]);
        written += count as u64;
        tx.send(InstallEvent::Progress {
            phase: "Writing image".to_string(),
            current: written,
            total,
            source_current: Some(decoded.get_ref().bytes_read()),
            source_total: request.image.image_download_size,
        })?;

        if written.saturating_sub(last_sync) >= WRITE_SYNC_INTERVAL {
            writer.flush().context("failed to flush target writes")?;
            writer
                .get_ref()
                .sync_data()
                .context("failed to sync target data")?;
            drop_written_cache(writer.get_ref(), last_sync, written - last_sync);
            last_sync = written;
        }

        if written.saturating_sub(last_memory_log) >= WRITE_SYNC_INTERVAL {
            log_memory_snapshot("install attempt: writing image");
            last_memory_log = written;
        }
    }
    // A decoder may read the end of the compressed stream while returning zero
    // output bytes. Report that final source offset before the sync phase.
    tx.send(InstallEvent::Progress {
        phase: "Writing image".to_string(),
        current: written,
        total,
        source_current: Some(decoded.get_ref().bytes_read()),
        source_total: request.image.image_download_size,
    })?;
    tx.send(InstallEvent::Phase("Syncing target".to_string()))?;
    writer.flush().context("failed to flush target writes")?;
    writer
        .get_ref()
        .sync_all()
        .context("failed to sync target writes")?;
    drop_written_cache(
        writer.get_ref(),
        last_sync,
        written.saturating_sub(last_sync),
    );
    drop(writer);
    log_memory_snapshot("install attempt: write complete");

    let verification_phase = if request.image.extract_sha256.is_some()
        || (!request.image.format.is_compressed() && request.image.image_download_sha256.is_some())
    {
        Some("Verifying image checksums")
    } else if !request.image.format.is_compressed() && request.image.image_download_size.is_some() {
        Some("Checking image size")
    } else {
        None
    };
    if let Some(phase) = verification_phase {
        tx.send(InstallEvent::Phase(phase.to_string()))?;
    }
    if request.image.is_persistent_emmc() && request.image.format.is_compressed() {
        // Some decoders stop at the end of the first frame. Include any remaining
        // bytes (e.g. XZ padding) in the publisher's compressed-file checksum.
        let expected = request
            .image
            .image_download_size
            .context("persistent image has no download size")?;
        let remaining = expected
            .saturating_sub(decoded.get_ref().bytes_read())
            .saturating_add(1);
        io::copy(&mut decoded.get_mut().take(remaining), &mut io::sink())
            .context("could not finish verifying the persistent image download")?;
    }
    let downloaded = decoded.get_ref().bytes_read();
    if !request.image.format.is_compressed() || request.image.is_persistent_emmc() {
        let downloaded_hash = decoded.get_ref().sha256_hex();
        verify_download_size(request.image.image_download_size, downloaded)?;
        verify_hash(
            "downloaded image",
            request.image.image_download_sha256.as_deref(),
            &downloaded_hash,
        )?;
    }

    if request.image.is_persistent_emmc() {
        anyhow::ensure!(
            request.image.extract_size == Some(written),
            "persistent image extracted size mismatch"
        );
    }
    let extracted_hash = hex::encode(output_hash.finalize());
    verify_hash(
        "extracted image",
        request.image.extract_sha256.as_deref(),
        &extracted_hash,
    )?;

    Ok(written)
}

#[cfg(target_os = "linux")]
fn opened_update_capacity(file: &File, path: &Path) -> anyhow::Result<u64> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let opened = file
        .metadata()
        .context("cannot inspect the opened update device")?;
    let current = fs::metadata(path).context("the update device is no longer available")?;
    if !opened.file_type().is_block_device()
        || opened.rdev() != current.rdev()
        || opened.dev() != current.dev()
        || opened.ino() != current.ino()
    {
        bail!(
            "the opened update device does not match the verified boot media; no data was written"
        );
    }
    // A stale /dev/mmcblkN node can still point at a different physical disk.
    // Match the opened descriptor to the sysfs disk whose type and CID we read.
    let name = path.file_name().context("MMC target has no device name")?;
    let sys_dev = fs::read_to_string(Path::new("/sys/class/block").join(name).join("dev"))
        .context("cannot verify the physical MMC device number")?;
    let opened_dev = format!(
        "{}:{}",
        libc::major(opened.rdev()),
        libc::minor(opened.rdev())
    );
    anyhow::ensure!(
        sys_dev.trim() == opened_dev,
        "the opened device is not the selected physical MMC disk"
    );
    let mut capacity = 0_u64;
    // linux/fs.h defines BLKGETSIZE64 as _IOR(0x12, 114, size_t).
    // The libc crate does not expose this request on the supported ARM64/x86 builds.
    const BLKGETSIZE64: libc::c_ulong = (2 << 30)
        | ((std::mem::size_of::<libc::size_t>() as libc::c_ulong) << 16)
        | (0x12 << 8)
        | 114;
    if unsafe { libc::ioctl(file.as_raw_fd(), BLKGETSIZE64, &mut capacity) } != 0 {
        return Err(io::Error::last_os_error())
            .context("cannot read the opened boot media capacity");
    }
    Ok(capacity)
}

#[cfg(not(target_os = "linux"))]
fn opened_update_capacity(_file: &File, _path: &Path) -> anyhow::Result<u64> {
    bail!("automatic boot-media updates require the Linux RAM environment");
}

#[cfg(target_os = "linux")]
pub(crate) fn mount_image_sources() -> anyhow::Result<()> {
    let helper = Path::new("/usr/share/tobi/mount-image-source");
    if helper.exists() {
        let _lock = lock_install(Path::new("/run/tobi-install.lock"))?;
        let status = std::process::Command::new(helper)
            .status()
            .context("cannot check attached image media")?;
        anyhow::ensure!(
            status.success(),
            "unable to mount the attached image library"
        );
    }
    Ok(())
}

#[cfg(unix)]
fn lock_install(path: &Path) -> anyhow::Result<InstallLock> {
    use std::os::fd::AsRawFd;

    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .context("failed to open the TOBI installation lock")?;
    // Keep this guard alive through the install to coordinate the HDMI/serial UIs.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error())
            .context("another TOBI installation may already be running. No data was written");
    }
    Ok(InstallLock { file: lock })
}

#[cfg(not(unix))]
fn lock_install(_path: &Path) -> anyhow::Result<InstallLock> {
    bail!("automatic boot-media updates are only supported on Linux");
}

struct InstallLock {
    file: File,
}

#[cfg(unix)]
impl Drop for InstallLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // Explicitly unlock even if a helper process briefly inherited the file
        // descriptor. Closing the descriptor alone can leave the lock held.
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn emmc_boot_partition_for_board(board_id: Option<&str>) -> EmmcBootPartition {
    match board_id {
        // These boards enter the eMMC hardware boot path. Only tiboot3.bin is
        // placed in Boot0; TOBI's patched SPL loads later stages from the FAT
        // filesystem in the user area.
        Some("beagleplay" | "sk-am69") => EmmcBootPartition::Boot0,
        _ => EmmcBootPartition::UserArea,
    }
}

fn patch_boot_media_after_install(
    request: &InstallRequest,
    tx: &Sender<InstallEvent>,
) -> anyhow::Result<Option<BootPatchReport>> {
    if !target_needs_boot_patch(&request.target) {
        return Ok(None);
    }

    tx.send(InstallEvent::Phase(
        "Patching installed OS boot media for eMMC boot".to_string(),
    ))?;
    tx.send(InstallEvent::Progress {
        phase: "Patching boot media".to_string(),
        current: 0,
        total: Some(1),
        source_current: None,
        source_total: None,
    })?;

    let report = patch_installed_boot_media(
        &request.target,
        emmc_boot_partition_for_board(request.board_id.as_deref()),
        request.board_id.as_deref(),
        request.image.is_persistent_emmc(),
    );
    tx.send(InstallEvent::Progress {
        phase: "Patching boot media".to_string(),
        current: 1,
        total: Some(1),
        source_current: None,
        source_total: None,
    })?;
    tx.send(InstallEvent::Phase(report.phase_message()))?;
    Ok(Some(report))
}

fn complete_successful_live_install(
    written: u64,
    request: &InstallRequest,
    tx: &Sender<InstallEvent>,
    boot_patch: Option<&BootPatchReport>,
) -> anyhow::Result<()> {
    if let Some(report) = boot_patch {
        if report.status == BootPatchStatus::Warning {
            bail!(
                "Image written, but eMMC boot setup is incomplete.\n\n{}\n\nKeep the SD card available for recovery and retry after correcting the reported problem.",
                report.final_message()
            );
        }
    }
    tx.send(InstallEvent::Phase(format!(
        "Install complete. Wrote {} bytes to {}. Syncing target media.",
        written,
        request.target.path.display()
    )))?;
    let _ = Command::new("sync").status();
    log_memory_snapshot("live install: complete");

    let reboot_line = if request.image.is_persistent_emmc()
        && crate::persistent::resident_boot(request.run_mode).unwrap_or(false)
    {
        "\n\nReboot from eMMC. The menu starts the installed OS by default. Select TOBI Recovery to return to the installer.".to_owned()
    } else if request.target.kind == crate::device::TargetKind::Emmc {
        if let Some(guide) = request
            .board_id
            .as_deref()
            .and_then(crate::boot_guide::for_board)
        {
            format!(
                "\n\nPower off before changing boot settings.\n{}\nGuide: {}",
                guide.summary, guide.url
            )
        } else {
            "\n\nPower off and use the exact board manual to select the installed media. Do not copy another board's boot-switch settings.".to_string()
        }
    } else if request.reboot_after_install {
        "\n\nReady to reboot into the installed image.".to_string()
    } else {
        String::new()
    };
    let boot_patch_line = boot_patch
        .map(|report| format!("\n\n{}", report.final_message()))
        .unwrap_or_default();
    tx.send(InstallEvent::Complete(format!(
        "Install succeeded.\n\nImage: {}\nTarget: {}\nWrote: {} bytes{boot_patch_line}{reboot_line}",
        request.image.name,
        request.target.path.display(),
        written
    )))?;
    Ok(())
}

pub fn reboot_now() -> anyhow::Result<()> {
    let _install_lock = lock_install(Path::new("/run/tobi-install.lock"))?;
    if let Err(error) = crate::status_display::prepare_reboot() {
        eprintln!("Could not clear OLED before reboot: {error:#}");
    }
    force_reboot().context("failed to reboot after successful install")
}

fn force_reboot() -> anyhow::Result<()> {
    for args in [["-f"].as_slice(), [].as_slice()] {
        if let Ok(status) = Command::new("reboot").args(args).status() {
            if status.success() {
                thread::sleep(Duration::from_secs(10));
                bail!("reboot command returned but the system did not restart");
            }
        }
    }

    fs::write("/proc/sysrq-trigger", "b").context("failed to request sysrq reboot")?;
    thread::sleep(Duration::from_secs(10));
    bail!("sysrq reboot request returned but the system did not restart")
}

fn open_image_source(
    image: &ImageEntry,
    proxy_url: Option<&str>,
) -> anyhow::Result<Box<dyn Read + Send>> {
    if image.url.starts_with("http://") || image.url.starts_with("https://") {
        let mut client = reqwest::blocking::Client::builder()
            .timeout(None)
            .connect_timeout(Duration::from_secs(30));
        if let Some(proxy_url) = proxy_url.filter(|proxy_url| !proxy_url.trim().is_empty()) {
            client = client.proxy(
                reqwest::Proxy::all(proxy_url)
                    .with_context(|| format!("proxy URL is invalid: {proxy_url}"))?,
            );
        }

        let client = client.build().context("failed to create HTTP client")?;
        let mut source =
            ResumableHttpReader::new(client, image.url.clone(), image.image_download_size, 16);
        source
            .open_response()
            .with_context(|| format!("failed to request {}", image.url))?;
        return Ok(Box::new(source));
    }

    let path = image.url.strip_prefix("file://").unwrap_or(&image.url);
    let file = File::open(path).with_context(|| format!("failed to open image file {path}"))?;
    Ok(Box::new(BufReader::new(file)))
}

pub(crate) fn is_remote_image(image: &ImageEntry) -> bool {
    image.url.starts_with("http://") || image.url.starts_with("https://")
}

fn is_retryable_download_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        let message = cause.to_string();
        message.contains("failed while reading image stream")
            || message.contains("error reading a body from connection")
            || message.contains("end of file before message length reached")
            || message.contains("operation timed out")
            || message.contains("connection closed")
            || message.contains("downloaded image size mismatch")
    })
}

fn decoder_for_format(
    format: ImageFormat,
    reader: HashingReader<Box<dyn Read + Send>>,
) -> anyhow::Result<Box<dyn ReadWithHash + Send>> {
    if format.is_xz() {
        Ok(Box::new(DecoderWithHash::new(XzDecoder::new(reader))))
    } else if format.is_zstd() {
        Ok(Box::new(DecoderWithHash::new(ZstdDecoder::new(reader)?)))
    } else if format.is_gzip() {
        Ok(Box::new(DecoderWithHash::new(GzDecoder::new(reader))))
    } else {
        Ok(Box::new(DecoderWithHash::new(reader)))
    }
}

fn rewind_handle(file: &File) -> io::Result<File> {
    let mut handle = file.try_clone()?;
    handle.seek(SeekFrom::Start(0))?;
    Ok(handle)
}

fn open_target(path: &Path) -> anyhow::Result<File> {
    OpenOptions::new()
        .write(true)
        .open(path)
        .with_context(|| format!("failed to open target {} for writing", path.display()))
}

fn drop_written_cache(file: &File, offset: u64, len: u64) {
    if len == 0 {
        return;
    }

    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;

        let offset = offset.min(i64::MAX as u64) as libc::off_t;
        let len = len.min(i64::MAX as u64) as libc::off_t;
        unsafe {
            libc::posix_fadvise(file.as_raw_fd(), offset, len, libc::POSIX_FADV_DONTNEED);
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = file;
        let _ = offset;
        let _ = len;
    }
}

fn log_memory_snapshot(stage: &str) {
    #[cfg(target_os = "linux")]
    {
        let Ok(mut log) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(MEMORY_LOG_PATH)
        else {
            return;
        };

        let _ = writeln!(log, "\n== {stage} ==");
        if let Ok(output) = Command::new("date").arg("-u").output()
            && output.status.success()
        {
            let _ = write!(log, "time: {}", String::from_utf8_lossy(&output.stdout));
        }

        if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
            for line in meminfo.lines() {
                if line.starts_with("MemTotal:")
                    || line.starts_with("MemFree:")
                    || line.starts_with("MemAvailable:")
                    || line.starts_with("SwapTotal:")
                    || line.starts_with("SwapFree:")
                    || line.starts_with("Dirty:")
                    || line.starts_with("Writeback:")
                    || line.starts_with("Slab:")
                    || line.starts_with("SReclaimable:")
                    || line.starts_with("Cma")
                {
                    let _ = writeln!(log, "{line}");
                }
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = stage;
    }
}

fn verify_hash(label: &str, expected: Option<&str>, actual: &str) -> anyhow::Result<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    if expected.eq_ignore_ascii_case(actual) {
        Ok(())
    } else {
        bail!("{label} hash mismatch: expected {expected}, got {actual}")
    }
}

fn verify_download_size(expected: Option<u64>, actual: u64) -> anyhow::Result<()> {
    if let Some(expected) = expected
        && expected != actual
    {
        bail!(
            "downloaded image size mismatch: expected {} bytes, received {} bytes",
            expected,
            actual
        );
    }
    Ok(())
}

struct ResumableHttpReader {
    client: reqwest::blocking::Client,
    url: String,
    response: Option<reqwest::blocking::Response>,
    offset: u64,
    expected_len: Option<u64>,
    reconnects_left: usize,
}

impl ResumableHttpReader {
    fn new(
        client: reqwest::blocking::Client,
        url: String,
        expected_len: Option<u64>,
        reconnects_left: usize,
    ) -> Self {
        Self {
            client,
            url,
            response: None,
            offset: 0,
            expected_len,
            reconnects_left,
        }
    }

    fn open_response(&mut self) -> io::Result<()> {
        if self
            .expected_len
            .map(|expected_len| self.offset >= expected_len)
            .unwrap_or(false)
        {
            self.response = None;
            return Ok(());
        }

        let mut request = self.client.get(&self.url);
        if self.offset > 0 {
            request = request.header(RANGE, format!("bytes={}-", self.offset));
        }

        let response = request.send().map_err(to_http_io_error)?;
        let status = response.status();
        if !status.is_success() {
            return Err(io::Error::other(format!(
                "HTTP {status} while requesting {}",
                self.url
            )));
        }
        if self.offset > 0 && status != StatusCode::PARTIAL_CONTENT {
            return Err(io::Error::other(format!(
                "server did not honor resume request at byte {} for {}",
                self.offset, self.url
            )));
        }

        if self.offset == 0
            && let Some(content_length) = response.content_length()
        {
            self.expected_len = Some(content_length);
        }
        if self.offset > 0 {
            self.validate_content_range(&response)?;
        }

        self.response = Some(response);
        Ok(())
    }

    fn validate_content_range(&mut self, response: &reqwest::blocking::Response) -> io::Result<()> {
        let Some(range) = response.headers().get(CONTENT_RANGE) else {
            return Err(io::Error::other("resume response is missing Content-Range"));
        };
        let range = range
            .to_str()
            .map_err(|error| io::Error::other(format!("invalid Content-Range: {error}")))?;
        let Some((start, total)) = parse_content_range(range) else {
            return Err(io::Error::other(format!(
                "unsupported Content-Range: {range}"
            )));
        };
        if start != self.offset {
            return Err(io::Error::other(format!(
                "resume started at byte {start}, expected {}",
                self.offset
            )));
        }
        if let Some(total) = total {
            if total < self.offset {
                return Err(io::Error::other(format!(
                    "resume total {total} is smaller than current offset {}",
                    self.offset
                )));
            }
            self.expected_len = Some(total);
        }
        Ok(())
    }

    fn reconnect(&mut self, reason: &str) -> io::Result<()> {
        self.response = None;
        if self
            .expected_len
            .map(|expected_len| self.offset >= expected_len)
            .unwrap_or(false)
        {
            return Ok(());
        }
        if self.reconnects_left == 0 {
            return Err(io::Error::other(format!(
                "download interrupted at byte {} and resume retries are exhausted: {reason}",
                self.offset
            )));
        }

        self.reconnects_left -= 1;
        thread::sleep(Duration::from_millis(250));
        self.open_response()
    }
}

impl Read for ResumableHttpReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self
            .expected_len
            .map(|expected_len| self.offset >= expected_len)
            .unwrap_or(false)
        {
            return Ok(0);
        }

        loop {
            if self.response.is_none() {
                self.open_response()?;
            }

            let read_result = self.response.as_mut().expect("response is open").read(buf);
            match read_result {
                Ok(0) => {
                    if self
                        .expected_len
                        .map(|expected_len| self.offset < expected_len)
                        .unwrap_or(false)
                    {
                        self.reconnect("HTTP response ended before expected length")?;
                        continue;
                    }
                    self.response = None;
                    return Ok(0);
                }
                Ok(count) => {
                    self.offset += count as u64;
                    return Ok(count);
                }
                Err(error) if is_retryable_http_read_error(&error) => {
                    let reason = error.to_string();
                    self.reconnect(&reason)?;
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
    }
}

fn to_http_io_error(error: reqwest::Error) -> io::Error {
    io::Error::other(error)
}

fn is_retryable_http_read_error(error: &io::Error) -> bool {
    let message = error.to_string();
    message.contains("error reading a body from connection")
        || message.contains("request or response body error")
        || message.contains("end of file before message length reached")
        || message.contains("IncompleteBody")
        || message.contains("operation timed out")
        || message.contains("connection closed")
        || message.contains("connection reset")
}

fn parse_content_range(range: &str) -> Option<(u64, Option<u64>)> {
    let range = range.strip_prefix("bytes ")?;
    let (span, total) = range.split_once('/')?;
    let (start, _end) = span.split_once('-')?;
    let start = start.parse().ok()?;
    let total = if total == "*" {
        None
    } else {
        Some(total.parse().ok()?)
    };
    Some((start, total))
}

pub trait ReadWithHash: Read {
    fn get_ref(&self) -> &HashingReader<Box<dyn Read + Send>>;
    fn get_mut(&mut self) -> &mut HashingReader<Box<dyn Read + Send>>;
}

struct DecoderWithHash<R> {
    inner: R,
}

impl<R> DecoderWithHash<R> {
    fn new(inner: R) -> Self {
        Self { inner }
    }
}

impl<R: Read> Read for DecoderWithHash<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl ReadWithHash for DecoderWithHash<HashingReader<Box<dyn Read + Send>>> {
    fn get_ref(&self) -> &HashingReader<Box<dyn Read + Send>> {
        &self.inner
    }

    fn get_mut(&mut self) -> &mut HashingReader<Box<dyn Read + Send>> {
        &mut self.inner
    }
}

impl ReadWithHash for DecoderWithHash<XzDecoder<HashingReader<Box<dyn Read + Send>>>> {
    fn get_ref(&self) -> &HashingReader<Box<dyn Read + Send>> {
        self.inner.get_ref()
    }

    fn get_mut(&mut self) -> &mut HashingReader<Box<dyn Read + Send>> {
        self.inner.get_mut()
    }
}

impl ReadWithHash
    for DecoderWithHash<ZstdDecoder<'static, BufReader<HashingReader<Box<dyn Read + Send>>>>>
{
    fn get_ref(&self) -> &HashingReader<Box<dyn Read + Send>> {
        self.inner.get_ref().get_ref()
    }

    fn get_mut(&mut self) -> &mut HashingReader<Box<dyn Read + Send>> {
        self.inner.get_mut().get_mut()
    }
}

impl ReadWithHash for DecoderWithHash<GzDecoder<HashingReader<Box<dyn Read + Send>>>> {
    fn get_ref(&self) -> &HashingReader<Box<dyn Read + Send>> {
        self.inner.get_ref()
    }

    fn get_mut(&mut self) -> &mut HashingReader<Box<dyn Read + Send>> {
        self.inner.get_mut()
    }
}

pub struct HashingReader<R> {
    inner: R,
    sha256: Sha256,
    bytes_read: u64,
}

impl<R> HashingReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            sha256: Sha256::new(),
            bytes_read: 0,
        }
    }

    fn sha256_hex(&self) -> String {
        hex::encode(self.sha256.clone().finalize())
    }

    fn bytes_read(&self) -> u64 {
        self.bytes_read
    }
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buf)?;
        if count > 0 {
            self.sha256.update(&buf[..count]);
            self.bytes_read += count as u64;
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{InstallTarget, TargetKind};
    use crate::manifest::{ImageEntry, ImageFormat};

    #[cfg(unix)]
    #[test]
    fn update_lock_prevents_two_terminal_updates_and_releases_on_close() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("update.lock");
        let first = lock_install(&path).unwrap();
        assert!(lock_install(&path).is_err());
        drop(first);
        lock_install(&path).expect("update lock released after closing first descriptor");
    }

    #[test]
    fn resident_recovery_only_accepts_managed_reinstalls_on_emmc() {
        assert!(validate_resident_install(TargetKind::Emmc, false).is_err());
        assert!(validate_resident_install(TargetKind::Emmc, true).is_ok());
        assert!(validate_resident_install(TargetKind::Sd, false).is_ok());
    }

    #[test]
    fn automatic_update_respects_disabled_write_permission() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("existing.img");
        fs::write(&target, b"unchanged").unwrap();
        let mut request = request_for_success_message(TargetKind::File);
        request.update_boot_media = true;
        request.allow_write = false;
        request.target.path = target.clone();
        let (tx, _rx) = mpsc::channel();
        let error = run_live_install(&request, &tx, None).unwrap_err();
        assert!(error.to_string().contains("without --allow-write"));
        assert_eq!(fs::read(target).unwrap(), b"unchanged");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn automatic_update_rejects_an_opened_regular_file_without_changing_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fake-device");
        fs::write(&path, b"unchanged").unwrap();
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        assert!(opened_update_capacity(&file, &path).is_err());
        assert_eq!(fs::read(path).unwrap(), b"unchanged");
    }
    use std::fs;
    use std::net::{TcpListener, TcpStream};
    use xz2::write::XzEncoder as XzWriter;

    #[test]
    fn live_mode_writes_raw_file_target_when_allowed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let image_path = dir.path().join("image.raw");
        let target_path = dir.path().join("target.raw");
        fs::write(&image_path, b"hello-ti").expect("write source");
        File::create(&target_path).expect("create target");

        let mut hash = Sha256::new();
        hash.update(b"hello-ti");
        let digest = hex::encode(hash.finalize());

        let request = InstallRequest {
            update_boot_media: false,
            boot_media_identity: None,
            image: ImageEntry {
                id: "raw".to_string(),
                name: "raw".to_string(),
                description: "raw".to_string(),
                devices: vec![],
                category: Some("Test".to_string()),
                recommended: false,
                version: "0".to_string(),
                release_date: "2026-05-07".to_string(),
                channel: "dev".to_string(),
                url: format!("file://{}", image_path.display()),
                format: ImageFormat::Raw,
                image_download_sha256: Some(digest.clone()),
                extract_sha256: Some(digest),
                image_download_size: Some(8),
                extract_size: Some(8),
                decoder_memory_size: None,
                bmap_url: None,
                signature_url: None,
                install_profile: None,
            },
            board_id: None,
            target: InstallTarget {
                id: "target".to_string(),
                name: "target".to_string(),
                path: target_path.clone(),
                size_bytes: Some(0),
                kind: TargetKind::File,
                removable: false,
                partitions: Vec::new(),
                warning: None,
            },
            run_mode: RunMode::Live,
            allow_write: true,
            proxy_url: None,
            reboot_after_install: false,
        };

        let (tx, rx) = mpsc::channel();
        run_live_install(&request, &tx, None).expect("live file write");
        assert_eq!(fs::read(target_path).expect("read target"), b"hello-ti");
        let events = rx.try_iter().collect::<Vec<_>>();
        let syncing = events
            .iter()
            .position(
                |event| matches!(event, InstallEvent::Phase(phase) if phase == "Syncing target"),
            )
            .unwrap();
        let verifying = events.iter().position(|event| matches!(event, InstallEvent::Phase(phase) if phase == "Verifying image checksums")).unwrap();
        let complete = events
            .iter()
            .position(|event| matches!(event, InstallEvent::Complete(_)))
            .unwrap();
        assert!(syncing < verifying && verifying < complete);
    }

    #[test]
    fn live_mode_requires_allow_write() {
        let request = InstallRequest {
            update_boot_media: false,
            boot_media_identity: None,
            image: ImageEntry {
                id: "test".to_string(),
                name: "test".to_string(),
                description: "test".to_string(),
                devices: vec![],
                category: Some("Test".to_string()),
                recommended: false,
                version: "0".to_string(),
                release_date: "2026-05-07".to_string(),
                channel: "dev".to_string(),
                url: "file:///tmp/nonexistent".to_string(),
                format: ImageFormat::Raw,
                image_download_sha256: None,
                extract_sha256: None,
                image_download_size: None,
                extract_size: None,
                decoder_memory_size: None,
                bmap_url: None,
                signature_url: None,
                install_profile: None,
            },
            board_id: None,
            target: InstallTarget {
                id: "target".to_string(),
                name: "target".to_string(),
                path: "/tmp/target".into(),
                size_bytes: None,
                kind: TargetKind::File,
                removable: false,
                partitions: Vec::new(),
                warning: None,
            },
            run_mode: RunMode::Live,
            allow_write: false,
            proxy_url: None,
            reboot_after_install: false,
        };
        let (tx, _rx) = mpsc::channel();
        let error = run_live_install(&request, &tx, None).expect_err("should refuse");
        assert!(error.to_string().contains("--allow-write"));
    }

    #[test]
    fn sd_success_message_does_not_show_boot_patch_result() {
        let request = request_for_success_message(TargetKind::Sd);
        let (tx, rx) = mpsc::channel();

        complete_successful_live_install(123, &request, &tx, None).expect("complete");

        let complete = receive_complete_message(rx);
        assert!(!complete.contains("Boot patch"));
    }

    #[test]
    fn incomplete_emmc_boot_setup_cannot_report_install_success() {
        let request = request_for_success_message(TargetKind::Emmc);
        let report = BootPatchReport::warning("eMMC settings could not be verified", vec![]);
        let (tx, rx) = mpsc::channel();
        let error = complete_successful_live_install(123, &request, &tx, Some(&report))
            .expect_err("boot setup warning must fail installation");
        assert!(
            error
                .to_string()
                .contains("Image written, but eMMC boot setup is incomplete")
        );
        assert!(
            !rx.try_iter()
                .any(|event| matches!(event, InstallEvent::Complete(_)))
        );
    }

    #[test]
    fn beagleplay_completion_describes_boot0_power_cycle() {
        let mut request = request_for_success_message(TargetKind::Emmc);
        request.board_id = Some("beagleplay".to_string());
        let (tx, rx) = mpsc::channel();
        complete_successful_live_install(123, &request, &tx, None).expect("complete");
        assert!(receive_complete_message(rx).contains("USR released"));
    }

    #[test]
    fn hardware_boot_boards_select_boot0_bootstrap() {
        for board_id in ["beagleplay", "sk-am69"] {
            assert_eq!(
                emmc_boot_partition_for_board(Some(board_id)),
                EmmcBootPartition::Boot0,
                "{board_id}"
            );
        }
    }

    #[test]
    fn other_boards_keep_user_area_boot() {
        for board_id in [
            None,
            Some("sk-am62b"),
            Some("sk-am62-lp"),
            Some("sk-am62-sip"),
            Some("sk-am62p-lp"),
            Some("sk-am62a-lp"),
            Some("tmds62levm"),
            Some("tmds64evm"),
            Some("sk-am64b"),
            Some("sk-am68"),
            Some("unknown-board"),
        ] {
            assert_eq!(
                emmc_boot_partition_for_board(board_id),
                EmmcBootPartition::UserArea,
                "{board_id:?}"
            );
        }
    }

    #[test]
    fn sk_am69_completion_describes_hardware_boot_switches() {
        let mut request = request_for_success_message(TargetKind::Emmc);
        request.board_id = Some("sk-am69".to_string());
        let (tx, rx) = mpsc::channel();
        complete_successful_live_install(123, &request, &tx, None).expect("complete");
        let complete = receive_complete_message(rx);
        assert!(complete.contains("SW2: 1 OFF, 2 ON, 3 ON"));
        assert!(complete.contains("switch 4 unchanged"));
        assert!(complete.contains("/boards/sk-am69/"));
        assert!(!complete.contains("MMCSD filesystem boot"));
    }

    #[test]
    fn emmc_success_message_shows_boot_patch_result() {
        let request = request_for_success_message(TargetKind::Emmc);
        let report = BootPatchReport::patched(
            "updated uEnv.txt for eMMC boot on TI Yocto images",
            vec!["Set mmcdev=0 and rootfs bootpart=0:2.".to_string()],
        );
        let (tx, rx) = mpsc::channel();

        complete_successful_live_install(123, &request, &tx, Some(&report)).expect("complete");

        let complete = receive_complete_message(rx);
        assert!(complete.contains("Boot patch: applied"));
        assert!(complete.contains("mmcdev=0"));
    }

    #[test]
    fn resumable_http_reader_continues_compressed_stream_after_interruption() {
        let payload = b"complete compressed image after an interrupted HTTP response";
        let compressed = xz_compress(payload);
        let split = compressed.len().saturating_sub(12);
        let url = range_resume_test_server(compressed.clone(), split);
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("client");
        let mut reader = ResumableHttpReader::new(client, url, Some(compressed.len() as u64), 2);
        reader.open_response().expect("open initial response");
        let mut decoder = XzDecoder::new(reader);
        let mut decoded = Vec::new();

        decoder
            .read_to_end(&mut decoded)
            .expect("range resume should keep the xz stream alive");
        assert_eq!(decoded, payload);
    }

    #[test]
    fn resumable_http_reader_uses_http_size_over_manifest_size() {
        let payload = b"complete compressed image with a stale manifest byte count";
        let compressed = xz_compress(payload);
        let split = compressed.len().saturating_sub(12);
        let stale_manifest_size = compressed.len().saturating_sub(5) as u64;
        let url = range_resume_test_server(compressed.clone(), split);
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("client");
        let mut reader = ResumableHttpReader::new(client, url, Some(stale_manifest_size), 2);
        reader.open_response().expect("open initial response");
        let mut decoder = XzDecoder::new(reader);
        let mut decoded = Vec::new();

        decoder
            .read_to_end(&mut decoded)
            .expect("HTTP Content-Length should replace stale manifest size");
        assert_eq!(decoded, payload);
    }

    #[test]
    fn parse_content_range_extracts_resume_start_and_total() {
        assert_eq!(
            parse_content_range("bytes 123-456/789"),
            Some((123, Some(789)))
        );
        assert_eq!(parse_content_range("bytes 123-456/*"), Some((123, None)));
        assert_eq!(parse_content_range("octets 123-456/789"), None);
    }

    #[test]
    fn truncated_compressed_stream_without_resume_still_fails_decoder() {
        let mut compressed = xz_compress(b"truncated compressed image");
        compressed.truncate(compressed.len().saturating_sub(8));
        let mut decoder = XzDecoder::new(compressed.as_slice());
        let mut decoded = Vec::new();

        let error = decoder
            .read_to_end(&mut decoded)
            .expect_err("truncated xz stream should still fail");
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    fn xz_compress(payload: &[u8]) -> Vec<u8> {
        let mut encoder = XzWriter::new(Vec::new(), 6);
        encoder.write_all(payload).expect("write xz payload");
        encoder.finish().expect("finish xz stream")
    }

    fn request_for_success_message(kind: TargetKind) -> InstallRequest {
        InstallRequest {
            update_boot_media: false,
            boot_media_identity: None,
            image: ImageEntry {
                id: "test".to_string(),
                name: "test image".to_string(),
                description: "test".to_string(),
                devices: vec![],
                category: Some("Test".to_string()),
                recommended: false,
                version: "0".to_string(),
                release_date: "2026-05-07".to_string(),
                channel: "dev".to_string(),
                url: "file:///tmp/test.img".to_string(),
                format: ImageFormat::Raw,
                image_download_sha256: None,
                extract_sha256: None,
                image_download_size: None,
                extract_size: None,
                decoder_memory_size: None,
                bmap_url: None,
                signature_url: None,
                install_profile: None,
            },
            board_id: None,
            target: InstallTarget {
                id: "target".to_string(),
                name: "target".to_string(),
                path: match kind {
                    TargetKind::Sd => "/dev/mmcblk1".into(),
                    TargetKind::Emmc => "/dev/mmcblk0".into(),
                    _ => "/dev/test".into(),
                },
                size_bytes: None,
                kind,
                removable: kind != TargetKind::Emmc,
                partitions: Vec::new(),
                warning: None,
            },
            run_mode: RunMode::Live,
            allow_write: true,
            proxy_url: None,
            reboot_after_install: false,
        }
    }

    fn receive_complete_message(rx: Receiver<InstallEvent>) -> String {
        rx.try_iter()
            .find_map(|event| match event {
                InstallEvent::Complete(message) => Some(message),
                _ => None,
            })
            .expect("complete event")
    }

    fn range_resume_test_server(payload: Vec<u8>, split: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let addr = listener.local_addr().expect("server addr");
        thread::spawn(move || {
            let (mut first, _) = listener.accept().expect("first connection");
            let request = read_http_request(&mut first);
            assert!(!request.contains("Range:"));
            write!(
                first,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            )
            .expect("first headers");
            first.write_all(&payload[..split]).expect("first body");
            drop(first);

            let (mut second, _) = listener.accept().expect("second connection");
            let request = read_http_request(&mut second);
            let request_lower = request.to_ascii_lowercase();
            assert!(
                request_lower.contains(&format!("range: bytes={split}-")),
                "request did not contain expected range header: {request}"
            );
            write!(
                second,
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                payload.len() - split,
                split,
                payload.len() - 1,
                payload.len()
            )
            .expect("second headers");
            second.write_all(&payload[split..]).expect("second body");
        });
        format!("http://{addr}/image.wic.xz")
    }

    fn read_http_request(stream: &mut TcpStream) -> String {
        let mut request = Vec::new();
        let mut byte = [0_u8; 1];
        while stream.read_exact(&mut byte).is_ok() {
            request.push(byte[0]);
            if request.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8(request).expect("utf8 request")
    }
}
