//! One board-owned installation job, shared by all browser connections.
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::board::DetectedBoard;
use crate::custom_image::scan_custom_images;
use crate::device::{self, InstallTarget, TargetKind};
use crate::installer::{self, InstallEvent, InstallRequest, ReviewedMedia, RunMode};
use crate::manifest::{self, ImageEntry};

pub(crate) struct WebInstaller {
    board: DetectedBoard,
    mode: RunMode,
    allow_write: bool,
    manifest: String,
    default_proxy: Option<String>,
    target: Option<PathBuf>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    catalog: Option<Vec<ImageEntry>>,
    loading: bool,
    catalog_message: String,
    network: [Option<SystemTime>; 2],
    proxy_mode: Option<&'static str>,
    proxy: Option<String>,
    generation: u64,
    review: Option<Review>,
    job: Job,
}

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Phase {
    #[default]
    Idle,
    Installing,
    Complete,
    Failed,
    Rebooting,
}

#[derive(Default)]
struct Job {
    state: Phase,
    phase: String,
    message: String,
    image: Option<(String, String)>,
    storage: Option<(String, String)>,
    current: u64,
    total: Option<u64>,
    stats: Option<TransferStats>,
    can_reboot: bool,
    deadline: Option<Instant>,
}

#[derive(Clone, Copy)]
struct TransferSample {
    at: Instant,
    source: u64,
    written: u64,
}

struct TransferStats {
    started: Instant,
    finished: Option<Instant>,
    remote: bool,
    source_total: Option<u64>,
    write_total: Option<u64>,
    latest: TransferSample,
    // At most one baseline per second. Polling clients share the same five-second window.
    samples: VecDeque<TransferSample>,
}

impl TransferStats {
    fn new(image: &ImageEntry, now: Instant) -> Self {
        Self {
            started: now,
            finished: None,
            remote: installer::is_remote_image(image),
            source_total: image.image_download_size,
            write_total: image.extract_size,
            latest: TransferSample {
                at: now,
                source: 0,
                written: 0,
            },
            samples: VecDeque::new(),
        }
    }

    const WINDOW: Duration = Duration::from_secs(5);

    fn record(&mut self, now: Instant, source: u64, written: u64) {
        if source < self.latest.source || written < self.latest.written {
            self.samples.clear(); // A new attempt starts from byte zero.
        }
        self.latest = TransferSample {
            at: now,
            source,
            written,
        };
        while self
            .samples
            .front()
            .is_some_and(|s| now.duration_since(s.at) > Self::WINDOW)
        {
            self.samples.pop_front();
        }
        if self
            .samples
            .back()
            .is_none_or(|s| now.duration_since(s.at) >= Duration::from_secs(1))
        {
            self.samples.push_back(self.latest);
        }
    }

    fn rates(&self, now: Instant) -> Option<(u64, u64)> {
        if self.samples.is_empty() {
            return None;
        }
        if now.duration_since(self.latest.at) >= Self::WINDOW {
            return Some((0, 0));
        }
        let base = self
            .samples
            .iter()
            .find(|s| now.duration_since(s.at) <= Self::WINDOW)?;
        let interval = now.duration_since(base.at);
        if interval < Duration::from_secs(1) {
            return None;
        }
        let per_second = |bytes: u64| (bytes as f64 / interval.as_secs_f64()).round() as u64;
        Some((
            per_second(self.latest.source - base.source),
            per_second(self.latest.written - base.written),
        ))
    }

    fn finish(&mut self, now: Instant) {
        self.samples.clear();
        self.finished = Some(now);
    }

    fn json(&self, now: Instant) -> Value {
        let rates = self.rates(now);
        json!({"sourceKind": if self.remote { "download" } else { "local" },
            "elapsedSeconds":self.finished.unwrap_or(now).duration_since(self.started).as_secs(),
            "sourceBytes":self.latest.source,"sourceTotal":self.source_total,
            "writtenBytes":self.latest.written,"writeTotal":self.write_total,
            "transferring":!self.samples.is_empty(),"sourceBytesPerSecond":rates.map(|r| r.0),
            "writeBytesPerSecond":rates.map(|r| r.1)})
    }
}

struct Review {
    token: String,
    at: Instant,
    image: ImageEntry,
    target: InstallTarget,
    target_file: Option<File>,
    disk_sequence: Option<u64>,
    source: Option<File>,
    source_time: Option<SystemTime>,
}

fn image_json(image: &ImageEntry) -> Value {
    json!({"id":image.id,"name":image.name,"description":image.description,
        "category":image.category_label(),"version":image.version,"channel":image.channel,"format":image.format.label(),
        "downloadBytes":image.image_download_size,"writeBytes":image.extract_size,
        "recommended":image.recommended,"persistentEmmc":image.is_persistent_emmc()})
}

fn storage_json(target: &InstallTarget) -> Value {
    let kind = match target.kind {
        TargetKind::Emmc => "emmc",
        TargetKind::Sd => "sd",
        TargetKind::Usb => "usb",
        TargetKind::Nvme => "nvme",
        TargetKind::File => "file",
        TargetKind::Unknown => "unknown",
    };
    json!({"id":target.id,"name":target.name,"path":target.path,"kind":kind,"bytes":target.size_bytes})
}

impl Job {
    fn json(&self) -> Value {
        let state = match self.state {
            Phase::Idle => "idle",
            Phase::Installing => "installing",
            Phase::Complete => "complete",
            Phase::Failed => "failed",
            Phase::Rebooting => "rebooting",
        };
        let seconds = self.deadline.map(|deadline| {
            let remaining = deadline.saturating_duration_since(Instant::now());
            remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)
        });
        json!({"state":state,"phase":self.phase,"message":self.message,
            "imageId":self.image.as_ref().map(|i| &i.0),"imageName":self.image.as_ref().map(|i| &i.1),
            "storageId":self.storage.as_ref().map(|i| &i.0),"storageName":self.storage.as_ref().map(|i| &i.1),
            "current":self.current,"total":self.total,"stats":self.stats.as_ref().map(|s| s.json(Instant::now())),
            "canReboot":self.can_reboot,"rebootSeconds":seconds})
    }

    fn accepts_install(&self) -> bool {
        !matches!(self.state, Phase::Installing | Phase::Rebooting) && self.deadline.is_none()
    }
}

impl WebInstaller {
    pub fn new(board: DetectedBoard, args: crate::Args) -> Arc<Self> {
        Arc::new(Self {
            board,
            mode: args.mode.into(),
            allow_write: args.allow_write && !args.no_allow_write,
            manifest: args.manifest,
            default_proxy: args.proxy.clone(),
            target: args.target,
            state: Mutex::new(State {
                proxy: args.proxy,
                ..State::default()
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn devices(&self) -> Result<Vec<InstallTarget>> {
        device::list_devices(self.mode.into(), self.target.as_deref())
    }

    pub fn snapshot(self: &Arc<Self>) -> Value {
        self.refresh(false);
        let (storage, error) = match self.devices() {
            Ok(devices) => (
                devices.iter().map(storage_json).collect::<Vec<_>>(),
                String::new(),
            ),
            Err(error) => (Vec::new(), error.to_string()),
        };
        let state = self.lock();
        let images: Vec<_> = state.catalog.iter().flatten().map(image_json).collect();
        json!({"residentEmmc":crate::persistent::resident_boot(self.mode).unwrap_or(false),
            "catalogState":if state.loading {"loading"} else if state.catalog_message.is_empty() {"ready"} else {"error"},
            "catalogMessage":state.catalog_message,"images":images,"storage":storage,
            "storageMessage":error,"proxyMode":state.proxy_mode.unwrap_or("default"),"job":state.job.json()})
    }

    pub fn refresh(self: &Arc<Self>, requested: bool) {
        let network = ["/run/tobi-network-ready", crate::app::PORTAL_NETWORK_READY]
            .map(|path| std::fs::metadata(path).and_then(|m| m.modified()).ok());
        let mut state = self.lock();
        let new_connection = network
            .iter()
            .zip(state.network)
            .any(|(now, old)| now.is_some() && *now != old);
        if state.loading
            || (!requested
                && state.catalog.is_some()
                && !(new_connection && !state.catalog_message.is_empty()))
        {
            return;
        }
        state.network = network;
        state.loading = true;
        if requested {
            state.review = None;
        }
        let installer = Arc::clone(self);
        let result = std::thread::Builder::new()
            .name("web-catalog".into())
            .spawn(move || installer.load_images());
        if let Err(error) = result {
            state.loading = false;
            state.catalog.get_or_insert_with(Vec::new);
            state.catalog_message = format!("Could not start catalog loading: {error}");
        }
    }

    pub fn set_proxy(self: &Arc<Self>, mode: &str, url: Option<&str>) -> Result<()> {
        let (mode, proxy) = match (mode, url) {
            ("default", None) => (None, self.default_proxy.clone()),
            ("ti", None) => (Some("ti"), Some(crate::app::TI_PROXY_URL.to_string())),
            ("manual", Some(raw)) => {
                let raw = raw.trim();
                ensure!(
                    !raw.is_empty() && raw.len() <= 1024 && !raw.chars().any(char::is_whitespace),
                    "Enter an HTTP or HTTPS proxy address."
                );
                let normalized = if raw.contains("://") {
                    raw.to_owned()
                } else {
                    format!("http://{raw}")
                };
                let parsed = reqwest::Url::parse(&normalized)
                    .ok()
                    .filter(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
                    .context("Enter an HTTP or HTTPS proxy address.")?;
                (Some("manual"), Some(parsed.to_string()))
            }
            _ => bail!("Choose the default, TI, or manual proxy settings."),
        };
        let mut state = self.lock();
        ensure!(
            state.job.accepts_install(),
            "Wait for the active installation to finish."
        );
        state.proxy_mode = mode;
        state.proxy = proxy;
        state.review = None;
        state.catalog = None;
        state.catalog_message.clear();
        state.generation += 1;
        drop(state);
        self.refresh(true);
        Ok(())
    }

    fn load_images(&self) {
        loop {
            let (generation, proxy) = {
                let state = self.lock();
                (state.generation, state.proxy.clone())
            };
            let (images, message) = self.collect_images(generation, proxy.as_deref());
            let mut state = self.lock();
            // If proxy settings changed during the request, discard its result.
            // Keep a single loader regardless of how many browsers submit changes.
            if generation == state.generation {
                state.catalog = Some(images);
                state.catalog_message = message;
                state.loading = false;
                return;
            }
        }
    }

    fn collect_images(&self, generation: u64, proxy: Option<&str>) -> (Vec<ImageEntry>, String) {
        let mut images = Vec::new();
        let mut messages = Vec::new();
        match scan_custom_images(self.mode) {
            Ok(local) => {
                for image in local {
                    let mut image = match image.into_image_entry() {
                        Ok(image) => image,
                        Err(error) => {
                            messages.push(error.to_string());
                            continue;
                        }
                    };
                    if image.is_persistent_emmc() && !image.devices.iter().any(|id| Some(id) == self.board.id.as_ref()) {
                        continue;
                    }
                    image.id = format!(
                        "local:{}",
                        hex::encode(Sha256::digest(image.url.as_bytes()))
                    );
                    images.push(image);
                }
                // The local list is usable while a slow or offline LAN times out.
                let mut state = self.lock();
                if state.generation == generation {
                    state.catalog = Some(images.clone());
                }
            }
            Err(error) => messages.push(format!("Could not read attached images: {error}")),
        }
        match manifest::load_catalog_with_timeout(
            &self.manifest,
            proxy,
            Some(Duration::from_secs(15)),
        ) {
            Ok(mut catalog) => {
                crate::app::filter_catalog_for_board(&mut catalog, &self.board);
                crate::app::prepare_recovery_listing(&mut catalog, self.board.id.as_deref());
                let remote_catalog = manifest::is_remote_source(&self.manifest);
                images.extend(catalog.images.into_iter().filter(|image| {
                    image.category_label() != "TOBI"
                        && !image.id.starts_with("local:")
                        && (!remote_catalog || manifest::is_remote_source(&image.url))
                }));
            }
            Err(error) => messages.push(format!("Could not load the OS catalog: {error}")),
        }
        crate::app::sort_images_for_display(&mut images);
        (images, messages.join("\n"))
    }

    pub fn review(&self, image_id: &str, storage_id: &str) -> Result<Value> {
        ensure!(
            self.mode == RunMode::Mock || self.allow_write,
            "The installer is running read-only."
        );
        let devices = self.devices()?;
        let target = devices
            .into_iter()
            .find(|target| target.id == storage_id)
            .context("The selected storage is no longer available.")?;
        let mut state = self.lock();
        ensure!(
            state.job.accepts_install(),
            "An installation or reboot is in progress."
        );
        let mut entries = state
            .catalog
            .iter()
            .flatten()
            .filter(|image| image.id == image_id);
        let image = entries
            .next()
            .context("Choose an available image from the board catalog.")?
            .clone();
        ensure!(
            entries.next().is_none(),
            "This image has an ambiguous catalog identifier."
        );
        installer::validate_install_destination(self.mode, &image, self.board.id.as_deref(), &target)?;
        crate::memory::ensure_image_memory(&image)?;
        let mut source = None;
        let mut target_file = None;
        let mut sequence = None;
        let mut size = image.extract_size;
        if self.mode == RunMode::Live {
            let disk =
                File::open(&target.path).context("Cannot open the selected storage for review.")?;
            let meta = disk.metadata()?;
            ensure!(
                if target.kind == TargetKind::File {
                    meta.is_file()
                } else {
                    meta.file_type().is_block_device()
                },
                "Storage device type changed."
            );
            sequence = disk_sequence(&disk);
            if !manifest::is_remote_source(&image.url) {
                let path = image.url.strip_prefix("file://").unwrap_or(&image.url);
                let file = File::open(path).context("The selected local image is unavailable.")?;
                let from = file.metadata()?;
                ensure!(from.is_file(), "Local image must be a regular file.");
                ensure!(
                    (from.dev(), from.ino()) != (meta.dev(), meta.ino()),
                    "Choose storage other than the source image."
                );
                if !image.format.is_compressed() {
                    size = Some(from.len());
                }
                source = Some(file);
            }
            target_file = Some(disk);
        }
        if let (Some(capacity), Some(required)) = (target.size_bytes, size) {
            ensure!(
                capacity >= required,
                "The image needs {required} bytes; the storage has {capacity} bytes."
            );
        }
        let mut random = [0u8; 16];
        File::open("/dev/urandom")?.read_exact(&mut random)?;
        let token = hex::encode(random);
        let response =
            json!({"token":token,"image":image_json(&image),"storage":storage_json(&target)});
        let source_time = source
            .as_ref()
            .map(|f| f.metadata()?.modified())
            .transpose()?;
        state.review = Some(Review {
            token,
            at: Instant::now(),
            image,
            target,
            target_file,
            disk_sequence: sequence,
            source,
            source_time,
        });
        Ok(response)
    }

    pub fn start(self: &Arc<Self>, token: &str, erase: bool) -> Result<()> {
        ensure!(erase, "Confirm that the selected storage can be erased.");
        let mut state = self.lock();
        ensure!(
            state.job.accepts_install(),
            "An installation or reboot is already in progress."
        );
        ensure!(
            state
                .review
                .as_ref()
                .is_some_and(|review| review.token == token),
            "Review your image and storage again before installing."
        );
        let review = state.review.take().unwrap();
        ensure!(
            review.at.elapsed() < Duration::from_secs(600),
            "The review expired. Review the storage again."
        );
        let target = self
            .devices()?
            .into_iter()
            .find(|target| target.id == review.target.id)
            .context("The reviewed storage was removed.")?;
        ensure!(
            target.path == review.target.path
                && target.kind == review.target.kind
                && target.size_bytes == review.target.size_bytes,
            "The reviewed storage changed. Review it again."
        );
        let media = if let Some(old) = review.target_file {
            // Claim physical storage exclusively. Linux rejects a disk with mounted
            // partitions or other active exclusive users (including a mounted source).
            let flags = if target.kind == TargetKind::File {
                libc::O_NOFOLLOW
            } else {
                libc::O_NOFOLLOW | libc::O_EXCL
            };
            let file = OpenOptions::new()
                .write(true)
                .custom_flags(flags)
                .open(&target.path)
                .context("Storage is in use, read-only, or no longer available.")?;
            let before = old.metadata()?;
            let now = file.metadata()?;
            ensure!(
                (before.dev(), before.ino(), before.rdev()) == (now.dev(), now.ino(), now.rdev())
                    && disk_sequence(&file) == review.disk_sequence,
                "Storage was replaced. Review the new device."
            );
            if let Some(source) = review.source.as_ref() {
                ensure!(
                    source.metadata()?.modified().ok() == review.source_time,
                    "The reviewed source image changed."
                );
            }
            Some(ReviewedMedia {
                target: file,
                source: review.source,
            })
        } else {
            None
        };
        let auto = self.mode == RunMode::Live
            && !matches!(target.kind, TargetKind::Emmc | TargetKind::File);
        let physical = self.mode == RunMode::Live && target.kind != TargetKind::File;
        let job = Job {
            state: Phase::Installing,
            phase: "Starting installation".into(),
            image: Some((review.image.id.clone(), review.image.name.clone())),
            storage: Some((target.id.clone(), target.name.clone())),
            stats: Some(TransferStats::new(&review.image, Instant::now())),
            ..Job::default()
        };
        let request = InstallRequest {
            image: review.image,
            target,
            run_mode: self.mode,
            allow_write: self.allow_write,
            board_id: self.board.id.clone(),
            proxy_url: state.proxy.clone(),
            update_boot_media: false,
            boot_media_identity: None,
            reboot_after_install: auto,
        };
        let installer = Arc::clone(self);
        std::thread::Builder::new()
            .name("web-install".into())
            .spawn(move || {
                let events = installer::start_install_with_media(request, media);
                for event in events {
                    let mut state = installer.lock();
                    let job = &mut state.job;
                    let stats = job.stats.as_mut().expect("started job has transfer stats");
                    match event {
                        InstallEvent::Phase(text) => {
                            job.phase = text;
                            job.current = 0;
                            job.total = None;
                            stats.samples.clear();
                        }
                        InstallEvent::Progress {
                            phase,
                            current,
                            total,
                            source_current,
                            source_total,
                        } => {
                            job.phase = phase;
                            if let Some(source) = source_current {
                                stats.record(Instant::now(), source, current);
                                stats.source_total = source_total;
                                stats.write_total = total;
                            }
                            if total.is_none() && source_total.is_some() {
                                job.current = source_current.unwrap_or_default();
                                job.total = source_total;
                            } else {
                                job.current = current;
                                job.total = total;
                            }
                        }
                        InstallEvent::Failed(text) => {
                            stats.finish(Instant::now());
                            job.state = Phase::Failed;
                            job.message = text;
                            return;
                        }
                        InstallEvent::Complete(text) => {
                            stats.finish(Instant::now());
                            job.state = Phase::Complete;
                            job.message = text;
                            job.phase = "Installation complete".into();
                            job.can_reboot = physical;
                            if auto {
                                let delay = Duration::from_secs(10);
                                job.deadline = Some(Instant::now() + delay);
                                drop(state);
                                std::thread::sleep(delay);
                                let _ = installer.reboot_if_due();
                            }
                            return;
                        }
                    }
                }
                let mut state = installer.lock();
                if let Some(stats) = state.job.stats.as_mut() {
                    stats.finish(Instant::now());
                }
                state.job.state = Phase::Failed;
                state.job.message =
                    "The installation worker stopped before reporting completion.".into();
            })?;
        state.job = job;
        Ok(())
    }

    pub fn reboot(self: &Arc<Self>) -> Result<()> {
        self.request_reboot(false)
    }

    fn reboot_if_due(self: &Arc<Self>) -> Result<()> {
        self.request_reboot(true)
    }

    fn request_reboot(self: &Arc<Self>, due: bool) -> Result<()> {
        let mut state = self.lock();
        ensure!(
            state.job.state == Phase::Complete
                && state.job.can_reboot
                && (!due || state.job.deadline.is_some_and(|d| Instant::now() >= d)),
            "Reboot is available after a completed physical installation."
        );
        let installer = Arc::clone(self);
        std::thread::Builder::new()
            .name("web-reboot".into())
            .spawn(move || {
                // Flush the HTTP response and let the page display its final status.
                std::thread::sleep(Duration::from_millis(750));
                if let Err(error) = installer::reboot_now() {
                    let mut state = installer.lock();
                    state.job.state = Phase::Complete;
                    state.job.can_reboot = true;
                    state
                        .job
                        .message
                        .push_str(&format!("\nCould not reboot: {error}"));
                }
            })?;
        state.job.state = Phase::Rebooting;
        state.job.can_reboot = false;
        state.job.deadline = None;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn disk_sequence(file: &File) -> Option<u64> {
    use std::os::fd::AsRawFd;
    // BLKGETDISKSEQ in linux/fs.h identifies a disk even when Linux reuses its device number.
    let mut sequence: u64 = 0;
    (unsafe { libc::ioctl(file.as_raw_fd(), 0x8008_1280, &mut sequence) } == 0).then_some(sequence)
}
#[cfg(not(target_os = "linux"))]
fn disk_sequence(_: &File) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::fs;

    fn fixture(mode: &str, writable: bool) -> (tempfile::TempDir, Arc<WebInstaller>, String) {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("test-storage");
        let source = dir.path().join("os.img");
        let catalog_path = dir.path().join("catalog.json");
        fs::write(&target, vec![0xCC; 8192]).unwrap();
        fs::write(&source, b"test image").unwrap();
        let image = crate::custom_image::CustomImage {
            name: "Test OS".into(),
            path: source,
            size_bytes: Some(10),
            format: crate::manifest::ImageFormat::Raw,
        }
        .into_image_entry().unwrap();
        let mut catalog = manifest::fallback_catalog();
        catalog.images = vec![ImageEntry {
            id: "os".into(),
            ..image
        }];
        fs::write(&catalog_path, serde_json::to_vec(&catalog).unwrap()).unwrap();
        let flag = if writable {
            "--allow-write"
        } else {
            "--no-allow-write"
        };
        let args = crate::Args::parse_from([
            "tobi",
            "--mode",
            mode,
            flag,
            "--target",
            target.to_str().unwrap(),
            "--manifest",
            catalog_path.to_str().unwrap(),
        ]);
        let board = crate::board::detect_board(RunMode::Mock, &catalog);
        let web = WebInstaller::new(board, args);
        web.lock().catalog = Some(catalog.images);
        (dir, web, target.to_string_lossy().into_owned())
    }

    #[test]
    fn recovery_is_listed_once_and_can_be_reviewed_on_the_selected_storage() {
        let (dir, web, _) = fixture("mock", false);
        let mut catalog: manifest::Catalog =
            serde_json::from_str(include_str!("../../catalog.json")).unwrap();
        let board = web.board.id.as_deref().unwrap();
        let release = crate::update::latest_stable_image(&catalog, Some(board)).unwrap();
        let id = format!("tobi-recovery-{board}-{}", release.version);

        for has_recovery_entries in [true, false] {
            if !has_recovery_entries {
                catalog.images.retain(|image| image.category_label() != "Recovery");
            }
            fs::write(
                dir.path().join("catalog.json"),
                serde_json::to_vec(&catalog).unwrap(),
            ).unwrap();
            web.load_images();
            let review = web.review(&id, "mock-sd").unwrap();
            assert_eq!(review["image"]["category"], "Recovery");
            assert_eq!(review["storage"]["id"], "mock-sd");
            let state = web.lock();
            let images = state.catalog.as_ref().unwrap();
            assert_eq!(
                images.iter().filter(|image| image.category_label() == "Recovery").count(),
                1
            );
            assert!(!images.iter().any(|image| image.category_label() == "TOBI"));
        }
    }

    #[test]
    fn transfer_stats_follow_the_source_and_writer_across_stalls_retries_and_completion() {
        let (_dir, web, _) = fixture("mock", false);
        let mut image = web.lock().catalog.as_ref().unwrap()[0].clone();
        image.url = "https://example.invalid/os.img.xz".into();
        image.image_download_size = Some(1000);
        image.extract_size = None;
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut stats = TransferStats::new(&image, start);
        stats.record(at(0), 0, 0);
        assert!(stats.json(at(0))["sourceBytesPerSecond"].is_null());
        stats.record(at(1), 100, 350);
        stats.record(at(2), 200, 700);
        let json = stats.json(at(2));
        assert_eq!(json["sourceKind"], "download");
        assert_eq!(json["sourceBytesPerSecond"], 100);
        assert_eq!(json["writeBytesPerSecond"], 350);
        assert_eq!(json["sourceTotal"], 1000);
        assert!(json["writeTotal"].is_null());
        assert_eq!(stats.json(at(7))["sourceBytesPerSecond"], 0);

        stats.record(at(8), 0, 0);
        stats.record(at(9), 20, 90);
        assert_eq!(stats.json(at(9))["sourceBytesPerSecond"], 20);
        stats.finish(at(10));
        let done = stats.json(at(30));
        assert_eq!(done["elapsedSeconds"], 10);
        assert_eq!(done["sourceBytes"], 20);
        assert_eq!(done["writtenBytes"], 90);
        assert_eq!(done["transferring"], false);
        assert!(done["sourceBytesPerSecond"].is_null());
    }

    #[test]
    fn a_review_cannot_write_replaced_storage() {
        let (dir, installer, id) = fixture("live", true);
        let review = installer.review("os", &id).unwrap();
        fs::rename(&id, dir.path().join("old")).unwrap();
        let original = vec![7; 8192];
        fs::write(&id, &original).unwrap();
        let result = installer.start(review["token"].as_str().unwrap(), true);
        assert!(result.unwrap_err().to_string().contains("replaced"));
        assert_eq!(fs::read(id).unwrap(), original);
        assert!(installer.reboot().is_err());
    }

    #[test]
    fn confirmation_is_single_use_and_binds_the_board_selection() {
        let (_dir, installer, _) = fixture("mock", false);
        assert!(
            installer
                .review("file:///arbitrary.img", "mock-sd")
                .is_err()
        );
        assert!(installer.review("os", "/dev/mmcblk99").is_err());
        let review = installer.review("os", "mock-sd").unwrap();
        let token = review["token"].as_str().unwrap();
        assert!(installer.start("old-token", true).is_err());
        assert!(installer.start(token, false).is_err());
        installer.start(token, true).unwrap();
        assert!(installer.start(token, true).is_err());
        assert!(installer.review("os", "mock-sd").is_err());
        assert!(installer.reboot().is_err());
        let job = installer.lock().job.json();
        assert_eq!(job["imageId"], "os");
        assert_eq!(job["storageId"], "mock-sd");
        assert_eq!(job["state"], "installing");
    }

    #[test]
    fn read_only_portal_refuses_live_installation() {
        let (_dir, installer, id) = fixture("live", false);
        assert!(
            installer
                .review("os", &id)
                .unwrap_err()
                .to_string()
                .contains("read-only")
        );
        assert!(installer.reboot().is_err());
    }

    #[test]
    fn proxy_change_retries_catalog_and_invalidates_previous_review_without_echoing_credentials() {
        let (_dir, installer, id) = fixture("live", true);
        let review = installer.review("os", &id).unwrap();
        assert!(
            installer
                .set_proxy("manual", Some("ftp://private-secret@host"))
                .is_err()
        );
        assert!(
            installer
                .set_proxy("default", Some("http://stray-url"))
                .is_err()
        );
        installer
            .set_proxy("manual", Some("user:private-secret@localhost:8888"))
            .unwrap();
        assert!(
            installer
                .start(review["token"].as_str().unwrap(), true)
                .is_err()
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let snapshot = installer.snapshot();
            assert_eq!(snapshot["proxyMode"], "manual");
            assert!(!snapshot.to_string().contains("private-secret"));
            if snapshot["catalogState"] == "ready" {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            installer
                .lock()
                .proxy
                .as_ref()
                .unwrap()
                .starts_with("http://user:private-secret@")
        );
        installer.set_proxy("ti", None).unwrap();
        assert_eq!(
            installer.lock().proxy.as_deref(),
            Some(crate::app::TI_PROXY_URL)
        );
        installer.set_proxy("default", None).unwrap();
        assert_eq!(installer.lock().proxy, None);
    }
}
