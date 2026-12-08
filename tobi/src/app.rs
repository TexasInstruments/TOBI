use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, bail};
use zeroize::{Zeroize, Zeroizing};

use crate::board::{self, DetectedBoard};
use crate::boot_source::{boot_target_identity, current_boot_target};
use crate::custom_image::{
    CustomImage, custom_placeholder, is_custom_placeholder, scan_custom_images,
};
use crate::device::{DeviceMode, InstallTarget, TargetKind, list_devices};
use crate::installer::{InstallEvent, InstallRequest, RunMode, reboot_now, start_install};
use crate::manifest::{self, Catalog, ImageEntry};
use crate::memory::{MemoryCheck, check_image_memory};
use crate::update::available_update;
use crate::wifi::{self, Network, Security};

pub const TI_PROXY_URL: &str = "http://webproxy.ext.ti.com:80";
pub(crate) const PORTAL_NETWORK_READY: &str = "/run/tobi-portal-network-ready";
const WIRED_NETWORK_READY: &str = "/run/tobi-network-ready";
const WIRED_NETWORK_DONE: &str = "/run/tobi-network-done";
const CATALOG_RETRY_TIMEOUT: Duration = Duration::from_secs(15);
const SYNC_CLOCK_HELPER: &str = "/usr/share/tobi/sync-clock";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Screen {
    Welcome,
    UpdatePrompt,
    ImageSelect,
    CustomImageSelect,
    TargetSelect,
    Confirm,
    Installing,
    Complete,
    Error,
    ProxyConfig,
    WifiConfig,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UpdateChoice {
    Install,
    Skip,
}

#[derive(Clone, Debug)]
pub struct ProgressState {
    pub phase: String,
    pub current: u64,
    pub total: Option<u64>,
    pub source_current: Option<u64>,
    pub source_total: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct SystemStatus {
    pub time: String,
    pub ip: String,
    pub ethernet: String,
    pub ethernet_link: crate::network::LinkState,
    pub ethernet_ip: Option<String>,
}

pub struct NetworkLogView {
    pub text: String,
    pub row: u16,
    pub column: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProxyConfigField {
    Time,
    ProxyChoice,
    Proxy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProxyMode {
    Ti,
    Manual,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WifiConfigField {
    Networks,
    Ssid,
    Password,
}

struct WifiConfig {
    field: WifiConfigField,
    ssid: String,
    password: Zeroizing<String>,
    password_required: bool,
    networks: Vec<Network>,
    network_index: usize,
    return_to: Screen,
    notice: Option<String>,
    work: Option<WifiWork>,
    station: Option<wifi::Station>,
}

type WifiScan = (Vec<Network>, Option<wifi::Station>);

enum WifiWork {
    Scan(Receiver<anyhow::Result<WifiScan>>),
    Connect(Receiver<WifiConnectEvent>),
}

enum WifiConnectEvent {
    SyncingClock,
    LoadingCatalog,
    Finished(anyhow::Result<WifiConnection>),
}

enum StartupCatalog {
    WaitingForNetwork,
    Loading(Receiver<anyhow::Result<Catalog>>),
}

struct WifiConnection {
    address: String,
    catalog: Option<anyhow::Result<Catalog>>,
}

#[derive(Clone, Debug)]
pub struct RunnerGame {
    tick: u64,
    score: u64,
    runner_y: i16,
    velocity: i16,
    viewport_width: i16,
    obstacles: Vec<RunnerObstacle>,
    next_obstacle: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RunnerObstacle {
    x: i16,
    kind: ObstacleKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObstacleKind {
    Cactus,
    Rock,
}

pub struct App {
    catalog: Catalog,
    board: DetectedBoard,
    devices: Vec<InstallTarget>,
    custom_images: Vec<CustomImage>,
    run_mode: RunMode,
    resident_emmc: Option<bool>,
    allow_write: bool,
    manifest_source: String,
    catalog_unavailable: bool,
    startup_catalog: Option<StartupCatalog>,
    catalog_retry: Option<Receiver<anyhow::Result<Catalog>>>,
    catalog_time_only: bool,
    proxy_url: Option<String>,
    proxy_input: String,
    proxy_time_input: String,
    proxy_config_field: ProxyConfigField,
    proxy_mode: ProxyMode,
    wifi: WifiConfig,
    screen: Screen,
    update_checked: bool,
    update_candidate: Option<ImageEntry>,
    update_image: Option<ImageEntry>,
    update_choice: UpdateChoice,
    update_target: Option<InstallTarget>,
    update_target_error: Option<String>,
    update_target_identity: Option<String>,
    image_index: usize,
    custom_image_index: usize,
    target_index: usize,
    expanded_targets: BTreeSet<String>,
    active_image: Option<ImageEntry>,
    active_image_is_custom: bool,
    active_image_is_update: bool,
    progress: Option<ProgressState>,
    install_started_at: Option<Instant>,
    success_completed_at: Option<Instant>,
    status: String,
    warning: Option<String>,
    install_rx: Option<Receiver<InstallEvent>>,
    runner: RunnerGame,
    setup_ap: Option<crate::portal::SetupAp>,
    station_address: Option<std::net::Ipv4Addr>,
    network_ready: [Option<SystemTime>; 2],
    system_status: SystemStatus,
    system_status_refreshed_at: Option<Instant>,
    system_status_override: Option<SystemStatus>,
    network_log: Option<NetworkLogView>,
}

impl App {
    pub fn new(
        mut catalog: Catalog,
        board: DetectedBoard,
        devices: Vec<InstallTarget>,
        run_mode: RunMode,
        allow_write: bool,
        manifest_source: String,
        proxy_url: Option<String>,
        warning: Option<String>,
    ) -> Self {
        let update_candidate = prepare_console_catalog(&mut catalog, &board);
        let image_index = catalog
            .images
            .iter()
            .position(|image| image.recommended)
            .unwrap_or(0);

        Self {
            catalog,
            board,
            devices,
            custom_images: Vec::new(),
            run_mode,
            resident_emmc: crate::persistent::resident_boot(run_mode).ok(),
            allow_write,
            catalog_unavailable: warning.is_some() && manifest::is_remote_source(&manifest_source),
            manifest_source,
            startup_catalog: None,
            catalog_retry: None,
            catalog_time_only: false,
            proxy_input: proxy_url.clone().unwrap_or_default(),
            proxy_time_input: current_utc_datetime_input(),
            proxy_config_field: ProxyConfigField::Time,
            proxy_mode: ProxyMode::Ti,
            proxy_url,
            wifi: WifiConfig {
                field: WifiConfigField::Networks,
                ssid: String::new(),
                password: Zeroizing::default(),
                password_required: false,
                networks: Vec::new(),
                network_index: 0,
                return_to: Screen::Welcome,
                notice: None,
                work: None,
                station: None,
            },
            screen: Screen::Welcome,
            update_checked: false,
            update_candidate,
            update_image: None,
            update_choice: UpdateChoice::Install,
            update_target: None,
            update_target_error: None,
            update_target_identity: None,
            image_index,
            custom_image_index: 0,
            target_index: 0,
            expanded_targets: BTreeSet::new(),
            active_image: None,
            active_image_is_custom: false,
            active_image_is_update: false,
            progress: None,
            install_started_at: None,
            success_completed_at: None,
            status: "Press Enter to continue.".to_string(),
            warning,
            install_rx: None,
            runner: RunnerGame::default(),
            setup_ap: crate::portal::SetupAp::read(run_mode),
            station_address: None,
            network_ready: [None; 2],
            system_status: read_system_status(),
            system_status_refreshed_at: Some(Instant::now()),
            system_status_override: None,
            network_log: None,
        }
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn board(&self) -> &DetectedBoard {
        &self.board
    }

    pub fn devices(&self) -> &[InstallTarget] {
        &self.devices
    }

    pub fn custom_images(&self) -> &[CustomImage] {
        &self.custom_images
    }

    pub fn run_mode(&self) -> RunMode {
        self.run_mode
    }

    pub fn screen(&self) -> Screen {
        self.screen
    }

    pub fn update_image(&self) -> Option<&ImageEntry> {
        self.update_image.as_ref()
    }

    pub fn update_choice(&self) -> UpdateChoice {
        self.update_choice
    }

    pub fn update_target(&self) -> Option<&InstallTarget> {
        self.update_target.as_ref()
    }

    pub fn update_target_error(&self) -> Option<&str> {
        self.update_target_error.as_deref()
    }

    pub fn is_tobi_update(&self) -> bool {
        self.active_image_is_update
    }

    pub fn image_index(&self) -> usize {
        self.image_index
    }

    pub fn custom_image_index(&self) -> usize {
        self.custom_image_index
    }

    pub fn target_index(&self) -> usize {
        self.target_index
    }

    pub fn selected_catalog_image(&self) -> Option<&ImageEntry> {
        self.catalog.images.get(self.image_index)
    }

    pub fn selected_image(&self) -> Option<&ImageEntry> {
        if self.active_image_is_update
            || matches!(
                self.screen,
                Screen::TargetSelect
                    | Screen::Confirm
                    | Screen::Installing
                    | Screen::Complete
                    | Screen::Error
            )
        {
            self.active_image
                .as_ref()
                .or_else(|| self.catalog.images.get(self.image_index))
        } else {
            self.catalog.images.get(self.image_index)
        }
    }

    pub fn selected_custom_image(&self) -> Option<&CustomImage> {
        self.custom_images.get(self.custom_image_index)
    }

    pub fn selected_target(&self) -> Option<&InstallTarget> {
        self.devices.get(self.target_index)
    }

    pub fn boot_guide(&self) -> Option<&'static crate::boot_guide::BootGuide> {
        if self.resident_emmc == Some(true) {
            return None;
        }
        if self.screen != Screen::Complete || self.selected_target()?.kind != TargetKind::Emmc {
            return None;
        }
        crate::boot_guide::for_board(self.board.id.as_deref()?)
    }

    pub fn is_target_expanded(&self, target_id: &str) -> bool {
        self.expanded_targets.contains(target_id)
    }

    pub fn progress(&self) -> Option<&ProgressState> {
        self.progress.as_ref()
    }

    pub fn install_elapsed(&self) -> Option<Duration> {
        self.install_started_at.map(|started| started.elapsed())
    }

    pub fn install_rate_bytes_per_second(&self) -> Option<u64> {
        let elapsed = self.install_elapsed()?.as_secs().max(1);
        let current = self.progress.as_ref()?.current;
        Some(current / elapsed)
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    pub fn has_warning(&self) -> bool {
        self.warning.is_some() && self.screen != Screen::ProxyConfig
    }

    pub fn proxy_input(&self) -> &str {
        &self.proxy_input
    }

    pub fn configured_proxy_url(&self) -> Option<&str> {
        self.proxy_url.as_deref()
    }

    pub fn proxy_status(&self) -> String {
        if let Some(proxy) = self
            .configured_proxy_url()
            .filter(|proxy| !proxy.trim().is_empty())
        {
            let name = if proxy == TI_PROXY_URL {
                "TI"
            } else {
                "manual"
            };
            return format!("{name} ({})", proxy_url_for_display(proxy));
        }
        if [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ]
        .iter()
        .any(|name| std::env::var(name).is_ok_and(|value| !value.trim().is_empty()))
        {
            return "environment (depends on URL / NO_PROXY)".to_string();
        }
        "none configured".to_string()
    }

    pub fn defer_startup_catalog(&mut self) {
        self.catalog_unavailable = true;
        self.startup_catalog = Some(StartupCatalog::WaitingForNetwork);
    }

    pub fn poll_startup_catalog(&mut self) {
        self.poll_time_catalog_retry();
        if !matches!(self.screen, Screen::Welcome | Screen::ImageSelect)
            || self.network_log.is_some()
        {
            return;
        }
        match &self.startup_catalog {
            Some(StartupCatalog::WaitingForNetwork) => {
                if self.network_ready.iter().any(Option::is_some) {
                    self.startup_catalog = self
                        .fetch_catalog_in_background()
                        .ok()
                        .map(StartupCatalog::Loading);
                } else if Path::new(WIRED_NETWORK_DONE).is_file() {
                    self.startup_catalog = None;
                }
            }
            Some(StartupCatalog::Loading(receiver)) => match receiver.try_recv() {
                Ok(Ok(catalog)) => {
                    let selected = if self.screen == Screen::ImageSelect {
                        self.selected_catalog_image().map(|image| image.id.clone())
                    } else {
                        None
                    };
                    self.replace_catalog(catalog);
                    if let Some(selected) = selected
                        && let Some(index) = self
                            .catalog
                            .images
                            .iter()
                            .position(|image| image.id == selected)
                    {
                        // The user may be preparing to select a local image.
                        self.image_index = index;
                    }
                }
                Ok(Err(_)) | Err(TryRecvError::Disconnected) => self.startup_catalog = None,
                Err(TryRecvError::Empty) => {}
            },
            None => {}
        }
    }

    fn fetch_catalog_in_background(&self) -> std::io::Result<Receiver<anyhow::Result<Catalog>>> {
        let source = self.manifest_source.clone();
        let proxy = self.proxy_url.clone();
        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("tobi-catalog".into())
            .spawn(move || {
                let catalog = manifest::load_catalog_with_timeout(
                    &source,
                    proxy.as_deref(),
                    Some(CATALOG_RETRY_TIMEOUT),
                );
                let _ = sender.send(catalog);
            })?;
        Ok(receiver)
    }

    pub fn catalog_status(&self) -> &'static str {
        if self.catalog_retry.is_some() {
            "loading online"
        } else if let Some(startup) = &self.startup_catalog {
            match startup {
                StartupCatalog::WaitingForNetwork => "waiting for network",
                StartupCatalog::Loading(_) => "loading online",
            }
        } else if self.catalog_unavailable {
            "unavailable (local images only)"
        } else if manifest::is_remote_source(&self.manifest_source) {
            "loaded online"
        } else {
            "loaded from local file"
        }
    }

    pub fn can_configure_proxy(&self) -> bool {
        matches!(self.screen, Screen::Welcome | Screen::ImageSelect)
    }

    pub fn network_log_path(&self) -> Option<&'static str> {
        let path = crate::network_log::NETWORK_LOG_PATH;
        std::path::Path::new(path).is_file().then_some(path)
    }

    pub fn network_log(&self) -> Option<&NetworkLogView> {
        self.network_log.as_ref()
    }

    pub fn open_network_log(&mut self) {
        self.network_log = Some(NetworkLogView {
            text: crate::network_log::capture(),
            row: 0,
            column: 0,
        });
    }

    pub fn close_network_log(&mut self) {
        self.network_log = None;
        if self.screen == Screen::Complete {
            self.success_completed_at = Some(Instant::now());
        }
    }

    pub fn scroll_network_log(&mut self, rows: i16, columns: i16) {
        if let Some(log) = self.network_log.as_mut() {
            let max_row = log
                .text
                .lines()
                .count()
                .saturating_sub(1)
                .min(u16::MAX as usize) as u16;
            let max_column = log
                .text
                .lines()
                .map(|line| line.chars().count())
                .max()
                .unwrap_or(0)
                .saturating_sub(1)
                .min(u16::MAX as usize) as u16;
            log.row = log.row.saturating_add_signed(rows).min(max_row);
            log.column = log.column.saturating_add_signed(columns).min(max_column);
        }
    }

    pub fn jump_network_log(&mut self, to_end: bool) {
        if let Some(log) = self.network_log.as_mut() {
            log.row = if to_end {
                log.text
                    .lines()
                    .count()
                    .saturating_sub(1)
                    .min(u16::MAX as usize) as u16
            } else {
                0
            };
            log.column = 0;
        }
    }

    pub fn proxy_time_input(&self) -> &str {
        &self.proxy_time_input
    }

    pub fn proxy_config_field(&self) -> ProxyConfigField {
        self.proxy_config_field
    }

    pub fn proxy_mode(&self) -> ProxyMode {
        self.proxy_mode
    }

    pub fn active_proxy_url_for_display(&self) -> &str {
        match self.proxy_mode {
            ProxyMode::Ti => TI_PROXY_URL,
            ProxyMode::Manual => self.proxy_input(),
        }
    }

    pub fn memory_check(&self) -> Option<MemoryCheck> {
        self.selected_image().map(check_image_memory)
    }

    pub fn runner(&self) -> &RunnerGame {
        &self.runner
    }

    pub fn set_terminal_size(&mut self, width: u16, _height: u16) {
        self.runner.set_viewport_width(width);
    }

    pub fn station_address(&self) -> Option<std::net::Ipv4Addr> { self.station_address }

    pub fn setup_ap(&self) -> Option<&crate::portal::SetupAp> {
        self.setup_ap.as_ref()
    }

    pub fn system_status(&self) -> &SystemStatus {
        &self.system_status
    }

    pub fn start_proxy_setup_test(&mut self, warning: String) {
        self.catalog_unavailable = true;
        self.system_status_override = Some(proxy_test_system_status());
        self.refresh_system_status_now();
        self.start_proxy_config();
        self.warning = Some(warning);
        self.status = "Connectivity test mode: set UTC time, then choose TI proxy or manual proxy."
            .to_string();
    }

    pub fn can_quit(&self) -> bool {
        !matches!(self.screen, Screen::Installing | Screen::WifiConfig)
    }

    pub fn can_reboot_after_complete(&self) -> bool {
        self.screen == Screen::Complete
            && self.run_mode == RunMode::Live
            && self
                .selected_target()
                .is_some_and(|target| target.kind != TargetKind::File)
    }

    pub fn complete_auto_reboot_seconds(&self) -> Option<u64> {
        if !self.can_reboot_after_complete()
            || self.active_image_is_update
            || self
                .selected_target()
                .is_some_and(|target| target.kind == TargetKind::Emmc)
        {
            return None;
        }

        let elapsed = self.success_completed_at?.elapsed();
        let remaining = Duration::from_secs(10).saturating_sub(elapsed);
        if remaining.is_zero() {
            Some(0)
        } else {
            Some(remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0))
        }
    }

    pub fn auto_reboot_if_due(&mut self) {
        if self.network_log.is_some() {
            return;
        }
        if self.complete_auto_reboot_seconds() == Some(0) {
            self.reboot_or_start_over();
        }
    }

    pub fn start_over(&mut self) {
        self.screen = Screen::Welcome;
        self.active_image = None;
        self.active_image_is_custom = false;
        self.active_image_is_update = false;
        self.progress = None;
        self.install_started_at = None;
        self.success_completed_at = None;
        self.install_rx = None;
        self.runner = RunnerGame::default();
        self.status = "Press Enter to continue.".to_string();
    }

    pub fn reboot_or_start_over(&mut self) {
        if !self.can_reboot_after_complete() {
            self.start_over();
            return;
        }

        self.status = "Reboot requested. If the board does not restart, reboot it manually from the serial console.".to_string();
        if let Err(error) = reboot_now() {
            self.screen = Screen::Error;
            self.status = format!(
                "Install succeeded, but TOBI could not reboot the board.\n\n{error:#}\n\nYou can reboot manually or press R to start over."
            );
        }
    }

    pub fn next(&mut self) {
        match self.screen {
            Screen::UpdatePrompt => self.toggle_update_choice(),
            Screen::ImageSelect => {
                self.image_index = next_index(self.image_index, self.catalog.images.len());
            }
            Screen::CustomImageSelect => {
                self.custom_image_index =
                    next_index(self.custom_image_index, self.custom_images.len());
            }
            Screen::ProxyConfig => {}
            Screen::TargetSelect => {
                self.target_index = next_index(self.target_index, self.devices.len());
            }
            _ => {}
        }
    }

    pub fn previous(&mut self) {
        match self.screen {
            Screen::UpdatePrompt => self.toggle_update_choice(),
            Screen::ImageSelect => {
                self.image_index = previous_index(self.image_index, self.catalog.images.len());
            }
            Screen::CustomImageSelect => {
                self.custom_image_index =
                    previous_index(self.custom_image_index, self.custom_images.len());
            }
            Screen::ProxyConfig => {}
            Screen::TargetSelect => {
                self.target_index = previous_index(self.target_index, self.devices.len());
            }
            _ => {}
        }
    }

    pub fn expand_target(&mut self) {
        if self.screen != Screen::TargetSelect {
            return;
        }
        let Some(target) = self.selected_target() else {
            return;
        };
        if !target.partitions.is_empty() {
            let target_id = target.id.clone();
            let target_name = target.name.clone();
            self.expanded_targets.insert(target_id);
            self.status = format!("Showing partitions for {target_name}.");
        }
    }

    pub fn collapse_target(&mut self) {
        if self.screen != Screen::TargetSelect {
            return;
        }
        let Some(target) = self.selected_target() else {
            return;
        };
        let target_id = target.id.clone();
        let target_name = target.name.clone();
        if self.expanded_targets.remove(&target_id) {
            self.status = format!("Hiding partitions for {target_name}.");
        }
    }

    pub fn back(&mut self) {
        match self.screen {
            Screen::UpdatePrompt => self.skip_update(),
            Screen::ImageSelect => {
                self.screen = Screen::Welcome;
                self.status = "Press Enter to continue.".to_string();
            }
            Screen::CustomImageSelect => {
                self.screen = Screen::ImageSelect;
                self.status = "Choose an operating system image.".to_string();
            }
            Screen::TargetSelect => {
                if self.active_image_is_custom {
                    self.screen = Screen::CustomImageSelect;
                    self.status = "Choose a custom image from attached media.".to_string();
                } else {
                    self.screen = Screen::ImageSelect;
                    self.status = "Choose an operating system image.".to_string();
                }
            }
            Screen::Confirm => {
                self.screen = Screen::TargetSelect;
                self.status = "Choose target media.".to_string();
            }
            Screen::Complete | Screen::Error => self.start_over(),
            Screen::ProxyConfig => self.cancel_proxy_config(),
            Screen::WifiConfig => self.back_wifi_config(),
            _ => {}
        }
    }

    pub fn activate_selected(&mut self) {
        match self.screen {
            Screen::Welcome => {
                self.continue_to_image_list();
            }
            Screen::UpdatePrompt => match self.update_choice {
                UpdateChoice::Install => self.install_update(),
                UpdateChoice::Skip => self.skip_update(),
            },
            Screen::ImageSelect => {
                let Some(image) = self.selected_catalog_image().cloned() else {
                    self.status = "No image selected.".to_string();
                    return;
                };
                if is_custom_placeholder(&image) {
                    self.refresh_custom_images();
                    self.screen = Screen::CustomImageSelect;
                    self.status = "Choose a custom image from attached media.".to_string();
                } else {
                    self.choose_install_target(image, false);
                }
            }
            Screen::CustomImageSelect => {
                let Some(custom_image) = self.selected_custom_image().cloned() else {
                    self.status =
                        "No custom images found. Attach media and press R to rescan.".to_string();
                    return;
                };
                let image = match custom_image.into_image_entry() {
                    Ok(image) => image,
                    Err(error) => {
                        self.warning = Some(error.to_string());
                        return;
                    }
                };
                self.choose_install_target(image, true);
            }
            Screen::TargetSelect => {
                if let (Some(image), Some(target)) = (self.selected_image(), self.selected_target())
                    && let Err(error) = crate::installer::validate_install_destination(
                        self.run_mode, image, self.board.id.as_deref(), target)
                {
                    self.warning = Some(error.to_string());
                    return;
                }
                self.screen = Screen::Confirm;
                self.status = "Confirm destructive write.".to_string();
            }
            Screen::Confirm => self.start_install(),
            Screen::Complete => self.reboot_or_start_over(),
            Screen::Error => self.start_over(),
            Screen::ProxyConfig if self.catalog_time_only => self.retry_catalog_with_manual_time(),
            Screen::ProxyConfig => self.apply_proxy_config(),
            Screen::WifiConfig => self.submit_wifi_config(),
            _ => {}
        }
    }

    fn choose_install_target(&mut self, image: ImageEntry, custom: bool) {
        if image.is_persistent_emmc()
            && let Some(index) = self.devices.iter().position(|d| d.kind == TargetKind::Emmc)
        {
            self.target_index = index;
        }
        self.active_image = Some(image);
        self.active_image_is_custom = custom;
        self.active_image_is_update = false;
        self.screen = Screen::TargetSelect;
        self.status = "Choose target media.".to_string();
    }

    pub fn dismiss_warning(&mut self) {
        self.warning = None;
    }

    fn continue_to_image_list(&mut self) {
        if !self.update_checked {
            self.update_checked = true;
            // The legacy update is a whole-device image. The resident disk also
            // contains the installed OS, so its flasher update must never be offered.
            if self.resident_emmc != Some(false) {
                self.screen = Screen::ImageSelect;
                self.status = "Choose an operating system image.".to_string();
                return;
            }
            self.update_image = self.update_candidate.take();
            if let Some(image) = &self.update_image {
                self.update_choice = UpdateChoice::Install;
                match current_boot_target(self.run_mode, &self.devices).and_then(|target| {
                    let identity = boot_target_identity(self.run_mode, &target)?;
                    Ok((target, identity))
                }) {
                    Ok((target, identity)) => {
                        self.update_target = Some(target);
                        self.update_target_identity = Some(identity);
                    }
                    Err(error) => {
                        self.update_target_error = Some(format!("{error:#}"));
                        self.update_choice = UpdateChoice::Skip;
                    }
                }
                self.screen = Screen::UpdatePrompt;
                self.status = format!(
                    "TOBI {} is available. Reboot required after installation.",
                    image.version
                );
                return;
            }
        }
        self.screen = Screen::ImageSelect;
        self.status = "Choose an operating system image.".to_string();
    }

    fn toggle_update_choice(&mut self) {
        self.update_choice = match self.update_choice {
            UpdateChoice::Install => UpdateChoice::Skip,
            UpdateChoice::Skip => UpdateChoice::Install,
        };
    }

    pub fn install_update(&mut self) {
        if self.screen != Screen::UpdatePrompt {
            return;
        }
        let Some(image) = self.update_image.clone() else {
            self.skip_update();
            return;
        };
        let Some(offered_target) = self.update_target.as_ref() else {
            self.status = "Automatic update is unavailable because the current boot media could not be verified. Choose Skip to continue.".to_string();
            return;
        };
        let target = match current_boot_target(self.run_mode, &self.devices) {
            Ok(target) if target.path == offered_target.path => target,
            Ok(_) => {
                self.update_target = None;
                self.update_target_error = Some("The boot media changed since the update prompt was shown. Restart TOBI before updating.".to_string());
                self.update_choice = UpdateChoice::Skip;
                return;
            }
            Err(error) => {
                self.update_target = None;
                self.update_target_error = Some(format!("{error:#}"));
                self.update_choice = UpdateChoice::Skip;
                return;
            }
        };
        if boot_target_identity(self.run_mode, &target).ok().as_ref()
            != self.update_target_identity.as_ref()
        {
            self.update_target = None;
            self.update_target_identity = None;
            self.update_target_error = Some("The boot card identity changed since the prompt was shown. Restart TOBI before updating.".to_string());
            self.update_choice = UpdateChoice::Skip;
            return;
        }
        let Some(index) = self
            .devices
            .iter()
            .position(|device| device.path == target.path)
        else {
            self.status = "The current boot media is no longer available. Choose Skip.".to_string();
            return;
        };
        self.target_index = index;
        self.devices[index] = target;
        self.active_image = Some(image);
        self.active_image_is_custom = false;
        self.active_image_is_update = true;
        self.start_install();
    }

    pub fn skip_update(&mut self) {
        if self.screen != Screen::UpdatePrompt {
            return;
        }
        self.active_image = None;
        self.active_image_is_update = false;
        self.screen = Screen::ImageSelect;
        self.status = "TOBI update skipped. Choose an operating system image.".to_string();
    }

    pub fn can_configure_wifi(&self) -> bool {
        matches!(self.screen, Screen::Welcome | Screen::ImageSelect)
            && match self.run_mode {
                RunMode::Live => wifi::available(),
                RunMode::Mock => self.board.id.as_deref() == Some("tmds62levm"),
            }
    }

    pub fn start_wifi_config(&mut self) {
        if !self.can_configure_wifi() {
            return;
        }
        self.wifi.return_to = self.screen;
        self.warning = None;
        self.wifi.field = WifiConfigField::Networks;
        self.wifi.ssid.clear();
        self.wifi.password.zeroize();
        self.wifi.password_required = false;
        self.wifi.networks.clear();
        self.wifi.network_index = 0;
        self.wifi.notice = None;
        self.screen = Screen::WifiConfig;
        self.rescan_wifi();
    }

    pub fn rescan_wifi(&mut self) {
        if !self.can_select_wifi_network() {
            return;
        }
        let run_mode = self.run_mode;
        let station = self.wifi.station.take();
        let (sender, receiver) = mpsc::channel();
        let started = std::thread::Builder::new()
            .name("tobi-wifi-scan".to_string())
            .spawn(move || {
                let result = match run_mode {
                    RunMode::Live => wifi::scan(station)
                        .map(|(networks, station)| (networks, Some(station))),
                    RunMode::Mock => Ok((
                        [
                            ("Workshop Wi-Fi", -39, Security::Personal),
                            ("Guest Wi-Fi", -52, Security::Open),
                            ("Enterprise Wi-Fi", -67, Security::Unsupported),
                        ]
                        .into_iter()
                        .map(|(ssid, signal_dbm, security)| Network {
                            ssid: ssid.to_string(),
                            signal_dbm,
                            security,
                        })
                        .collect(),
                        None,
                    )),
                };
                let _ = sender.send(result);
            });
        match started {
            Ok(_) => {
                self.wifi.work = Some(WifiWork::Scan(receiver));
                self.status = match run_mode {
                    RunMode::Live => "Scanning for Wi-Fi networks. Single-role adapters pause the setup AP.",
                    RunMode::Mock => "Scanning for Wi-Fi networks…",
                }
                .to_string();
            }
            Err(_) => {
                self.status = "Could not start the Wi-Fi scan. Try again or enter an SSID manually."
                    .to_string()
            }
        }
    }

    pub fn wifi_config_field(&self) -> WifiConfigField {
        self.wifi.field
    }

    pub fn wifi_networks(&self) -> &[Network] {
        &self.wifi.networks
    }

    pub fn wifi_network_index(&self) -> usize {
        self.wifi.network_index
    }

    pub fn wifi_ssid(&self) -> &str {
        &self.wifi.ssid
    }

    pub fn wifi_password_len(&self) -> usize {
        self.wifi.password.chars().count()
    }

    pub fn wifi_password_required(&self) -> bool {
        self.wifi.password_required
    }

    pub fn wifi_notice(&self) -> Option<&str> {
        self.wifi.notice.as_deref()
    }

    pub fn wifi_busy(&self) -> bool {
        self.wifi.work.is_some()
    }

    pub fn wifi_scanning(&self) -> bool {
        matches!(self.wifi.work, Some(WifiWork::Scan(_)))
    }

    fn can_select_wifi_network(&self) -> bool {
        self.screen == Screen::WifiConfig
            && self.wifi.field == WifiConfigField::Networks
            && !self.wifi_busy()
    }

    pub fn move_wifi_network(&mut self, forward: bool) {
        if !self.can_select_wifi_network() || self.wifi.networks.is_empty() {
            return;
        }
        self.wifi.network_index = if forward {
            (self.wifi.network_index + 1).min(self.wifi.networks.len() - 1)
        } else {
            self.wifi.network_index.saturating_sub(1)
        };
    }

    pub fn select_wifi_network(&mut self, index: usize) {
        if !self.can_select_wifi_network() {
            return;
        }
        let Some(network) = self.wifi.networks.get(index) else {
            self.status = if self.wifi.networks.is_empty() {
                wifi_scan_status(false).to_string()
            } else {
                "Choose a number from the Wi-Fi list.".to_string()
            };
            return;
        };
        self.wifi.network_index = index;
        if network.security == Security::Unsupported {
            self.status =
                "This network uses an authentication method TOBI does not support.".to_string();
            return;
        }
        self.wifi.ssid.clone_from(&network.ssid);
        self.wifi.password.zeroize();
        self.wifi.password_required = network.security == Security::Personal;
        if self.wifi.password_required {
            self.wifi.field = WifiConfigField::Password;
            self.status = "Enter the Wi-Fi password.".to_string();
        } else {
            self.start_wifi_connection();
        }
    }

    pub fn start_manual_wifi(&mut self) {
        if !self.can_select_wifi_network() {
            return;
        }
        self.wifi.field = WifiConfigField::Ssid;
        self.wifi.ssid.clear();
        self.wifi.password.zeroize();
        self.wifi.password_required = false;
        self.status = "Enter your Wi-Fi network name.".to_string();
    }

    pub fn back_wifi_config(&mut self) {
        if self.wifi_busy() {
            return;
        }
        self.wifi.password.zeroize();
        self.wifi.password_required = false;
        if self.wifi.field == WifiConfigField::Networks {
            self.wifi.station = None;
            self.screen = self.wifi.return_to;
            self.status = "Wi-Fi setup canceled.".to_string();
        } else {
            self.wifi.field = WifiConfigField::Networks;
            self.status = wifi_scan_status(!self.wifi.networks.is_empty()).to_string();
        }
    }

    pub fn next_wifi_field(&mut self) {
        if self.wifi_busy() || self.wifi.password_required {
            return;
        }
        self.wifi.field = match self.wifi.field {
            WifiConfigField::Networks => return,
            WifiConfigField::Ssid if self.wifi.ssid.is_empty() => {
                self.status = "Enter your Wi-Fi network name first.".to_string();
                return;
            }
            WifiConfigField::Ssid => {
                self.status =
                    "Enter the password, or leave it blank for an open network.".to_string();
                WifiConfigField::Password
            }
            WifiConfigField::Password => {
                self.status = "Enter your Wi-Fi network name.".to_string();
                WifiConfigField::Ssid
            }
        };
    }

    pub fn wifi_push(&mut self, ch: char) {
        if self.wifi_busy() || ch.is_control() {
            return;
        }
        match self.wifi.field {
            WifiConfigField::Ssid if self.wifi.ssid.len() + ch.len_utf8() <= 32 => {
                self.wifi.ssid.push(ch);
            }
            WifiConfigField::Password if self.wifi.password.len() + ch.len_utf8() <= 64 => {
                self.wifi.password.push(ch);
            }
            _ => self.status = "Wi-Fi input exceeds the maximum length.".to_string(),
        }
    }

    pub fn wifi_backspace(&mut self) {
        if self.wifi_busy() {
            return;
        }
        match self.wifi.field {
            WifiConfigField::Networks => {}
            WifiConfigField::Ssid => {
                self.wifi.ssid.pop();
            }
            WifiConfigField::Password => {
                self.wifi.password.pop();
            }
        }
    }

    pub fn set_serial_wifi_input(&mut self, input: &str) {
        if self.wifi_busy() {
            return;
        }
        let limit = match self.wifi.field {
            WifiConfigField::Networks => return,
            WifiConfigField::Ssid => 32,
            WifiConfigField::Password => 64,
        };
        if input.len() > limit || input.chars().any(char::is_control) {
            self.status = format!("The field accepts up to {limit} bytes of text.");
            return;
        }
        match self.wifi.field {
            WifiConfigField::Networks => return,
            WifiConfigField::Ssid => {
                self.wifi.ssid.clear();
                self.wifi.ssid.push_str(input);
            }
            WifiConfigField::Password => {
                self.wifi.password.zeroize();
                self.wifi.password.push_str(input);
            }
        }
        self.submit_wifi_config();
    }

    pub fn submit_wifi_config(&mut self) {
        if self.wifi_busy() {
            return;
        }
        match self.wifi.field {
            WifiConfigField::Networks => self.select_wifi_network(self.wifi.network_index),
            WifiConfigField::Ssid => self.next_wifi_field(),
            WifiConfigField::Password
                if self.wifi.password_required && self.wifi.password.is_empty() =>
            {
                self.status = "Enter the password for the selected network.".to_string();
            }
            WifiConfigField::Password => self.start_wifi_connection(),
        }
    }

    fn start_wifi_connection(&mut self) {
        let ssid = self.wifi.ssid.clone();
        let password = std::mem::take(&mut self.wifi.password);
        let run_mode = self.run_mode;
        let station = self.wifi.station.take();
        let retry_catalog = self.catalog_unavailable;
        let manifest_source = self.manifest_source.clone();
        let proxy = self.proxy_url.clone();
        let (sender, receiver) = mpsc::channel();
        let worker = std::thread::Builder::new().name("tobi-wifi".to_string());
        let started = worker.spawn(move || {
            let address = match run_mode {
                RunMode::Mock => Ok("192.0.2.2".to_string()),
                RunMode::Live => {
                    let secret = (!password.is_empty()).then_some(password.as_str());
                    wifi::connect(station, &ssid, secret)
                }
            };
            drop(password);
            let connection = address.map(|address| {
                if run_mode == RunMode::Live {
                    let _ = sender.send(WifiConnectEvent::SyncingClock);
                    // The initramfs helper tries network time with bounded waits.
                    let _ = Command::new(SYNC_CLOCK_HELPER)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
                let catalog = retry_catalog.then(|| {
                    let _ = sender.send(WifiConnectEvent::LoadingCatalog);
                    manifest::load_catalog_with_timeout(
                        &manifest_source,
                        proxy.as_deref(),
                        Some(Duration::from_secs(25)),
                    )
                });
                WifiConnection { address, catalog }
            });
            let _ = sender.send(WifiConnectEvent::Finished(connection));
        });
        match started {
            Ok(_) => {
                self.wifi.work = Some(WifiWork::Connect(receiver));
                self.status = "Connecting to Wi-Fi and requesting an IP address…".to_string();
            }
            Err(_) => self.status = "Could not start Wi-Fi setup. Try again.".to_string(),
        }
    }

    pub fn poll_wifi(&mut self) {
        match self.wifi.work.as_ref() {
            Some(WifiWork::Scan(receiver)) => {
                let Some(result) = poll_wifi_work(receiver) else {
                    return;
                };
                self.wifi.work = None;
                match result {
                    Ok((networks, station)) => {
                        self.wifi.station = station;
                        self.wifi.networks = networks;
                        self.wifi.network_index = 0;
                        self.status = wifi_scan_status(!self.wifi.networks.is_empty()).to_string();
                    }
                    Err(error) => {
                        self.status = format!(
                            "Wi-Fi scan failed. {error} Try again or enter an SSID manually."
                        );
                    }
                }
            }
            Some(WifiWork::Connect(receiver)) => match receiver.try_recv() {
                Ok(WifiConnectEvent::SyncingClock) => {
                    self.status = "Wi-Fi connected. Synchronizing UTC time…".to_string();
                }
                Ok(WifiConnectEvent::LoadingCatalog) => {
                    self.status = "Wi-Fi connected. Loading the online catalog…".to_string();
                }
                Ok(WifiConnectEvent::Finished(result)) => {
                    self.wifi.work = None;
                    self.finish_wifi_connection(result);
                }
                Err(TryRecvError::Disconnected) => {
                    self.wifi.work = None;
                    self.finish_wifi_connection(Err(anyhow::anyhow!("Wi-Fi setup stopped.")));
                }
                Err(TryRecvError::Empty) => {}
            },
            None => {}
        }
    }

    fn finish_wifi_connection(&mut self, result: anyhow::Result<WifiConnection>) {
        match result {
            Ok(connection) => {
                self.refresh_system_status_now();
                if let Some(Ok(catalog)) = connection.catalog {
                    self.replace_catalog(catalog);
                }
                self.continue_to_image_list();
                let notice = format!("Wi-Fi connected. IPv4 {}.", connection.address);
                if self.screen != Screen::UpdatePrompt {
                    self.status = if self.catalog_unavailable {
                        format!(
                            "{notice} Online catalog unavailable. Press T to set UTC time and retry."
                        )
                    } else {
                        notice.clone()
                    };
                }
                self.wifi.notice = Some(notice);
            }
            Err(error) => self.status = format!("Wi-Fi connection failed. {error}"),
        }
    }

    pub fn can_configure_catalog_time(&self) -> bool {
        self.catalog_unavailable && self.can_configure_proxy()
    }

    pub fn start_catalog_time_config(&mut self) {
        if !self.can_configure_catalog_time() {
            return;
        }
        self.start_proxy_config();
        self.catalog_time_only = true;
        self.status = "Enter UTC time to retry the online catalog.".to_string();
    }

    pub fn catalog_time_only(&self) -> bool {
        self.catalog_time_only
    }

    pub fn catalog_retry_in_progress(&self) -> bool {
        self.catalog_retry.is_some()
    }

    pub fn start_proxy_config(&mut self) {
        self.catalog_time_only = false;
        self.catalog_retry = None;
        self.warning = None;
        self.proxy_config_field = ProxyConfigField::Time;
        self.proxy_mode = ProxyMode::Ti;
        self.proxy_time_input.clear();
        self.proxy_input.clear();
        self.screen = Screen::ProxyConfig;
        self.status = "Enter UTC time first, then choose TI proxy or manual proxy.".to_string();
    }

    pub fn cancel_proxy_config(&mut self) {
        self.catalog_time_only = false;
        self.catalog_retry = None;
        self.warning = None;
        self.continue_to_image_list();
    }

    pub fn proxy_push(&mut self, ch: char) {
        if !ch.is_control() && !self.catalog_retry_in_progress() {
            match self.proxy_config_field {
                ProxyConfigField::Time => self.proxy_time_input.push(ch),
                ProxyConfigField::ProxyChoice => match ch {
                    't' | 'T' => self.select_ti_proxy(),
                    'm' | 'M' => self.select_manual_proxy(),
                    _ => {}
                },
                ProxyConfigField::Proxy => self.proxy_input.push(ch),
            }
        }
    }

    pub fn proxy_backspace(&mut self) {
        if self.catalog_retry_in_progress() {
            return;
        }
        match self.proxy_config_field {
            ProxyConfigField::Time => {
                self.proxy_time_input.pop();
            }
            ProxyConfigField::ProxyChoice => {}
            ProxyConfigField::Proxy => {
                self.proxy_input.pop();
            }
        }
    }

    pub fn set_proxy_time_input(&mut self, value: impl Into<String>) {
        self.proxy_time_input = value.into();
    }

    pub fn set_proxy_input(&mut self, value: impl Into<String>) {
        self.proxy_input = value.into();
    }

    pub fn select_ti_proxy(&mut self) {
        self.proxy_mode = ProxyMode::Ti;
        if self.proxy_config_field != ProxyConfigField::Time {
            self.proxy_config_field = ProxyConfigField::ProxyChoice;
            self.status = "TI proxy selected. Press Enter to retry the online catalog.".to_string();
        }
    }

    pub fn select_manual_proxy(&mut self) {
        self.proxy_mode = ProxyMode::Manual;
        if self.proxy_config_field != ProxyConfigField::Time {
            self.proxy_config_field = ProxyConfigField::Proxy;
            self.status =
                "Manual proxy selected. Enter proxy URL and press Enter to retry.".to_string();
        }
    }

    pub fn toggle_proxy_mode(&mut self) {
        if self.proxy_config_field != ProxyConfigField::ProxyChoice {
            return;
        }
        self.proxy_mode = match self.proxy_mode {
            ProxyMode::Ti => ProxyMode::Manual,
            ProxyMode::Manual => ProxyMode::Ti,
        };
        self.status = match self.proxy_mode {
            ProxyMode::Ti => "TI proxy selected. Press Enter to retry the online catalog.",
            ProxyMode::Manual => "Manual proxy selected. Press Enter to enter the proxy URL.",
        }
        .to_string();
    }

    pub fn warn_proxy_choice_command(&mut self) {
        self.warning =
            Some("Type 'ti' to use the TI proxy or 'manual' to enter a proxy URL.".to_string());
    }

    pub fn next_proxy_field(&mut self) {
        if self.catalog_time_only {
            return;
        }
        match self.proxy_config_field {
            ProxyConfigField::Time => {
                self.proxy_config_field = ProxyConfigField::ProxyChoice;
                self.status = "Choose TI proxy or manual proxy, then press Enter.".to_string();
            }
            ProxyConfigField::ProxyChoice => {
                self.select_manual_proxy();
            }
            ProxyConfigField::Proxy => {}
        }
    }

    pub fn previous_proxy_field(&mut self) {
        match self.proxy_config_field {
            ProxyConfigField::Time => {}
            ProxyConfigField::ProxyChoice => {
                self.proxy_config_field = ProxyConfigField::Time;
                self.status =
                    "Confirm or edit the UTC time before retrying the online catalog.".to_string();
            }
            ProxyConfigField::Proxy => {
                self.proxy_config_field = ProxyConfigField::ProxyChoice;
                self.status = "Choose TI proxy or manual proxy, then press Enter.".to_string();
            }
        }
    }

    pub fn submit_proxy_config(&mut self) {
        if self.catalog_time_only {
            self.retry_catalog_with_manual_time();
            return;
        }
        if self.proxy_config_field == ProxyConfigField::Time {
            match validate_utc_datetime_input(&self.proxy_time_input) {
                Ok(()) => self.next_proxy_field(),
                Err(error) => {
                    self.warning = Some(format!("{error:#}"));
                }
            }
            return;
        }

        if self.proxy_config_field == ProxyConfigField::ProxyChoice {
            match self.proxy_mode {
                ProxyMode::Ti => self.apply_proxy_config(),
                ProxyMode::Manual => self.select_manual_proxy(),
            }
            return;
        }

        self.apply_proxy_config();
    }

    fn apply_catalog_time(&mut self) -> bool {
        if let Err(error) = set_catalog_utc_time(self.run_mode, &self.proxy_time_input) {
            self.warning = Some(format!(
                "Could not set system time before retrying the online catalog.\n\n{error:#}"
            ));
            self.proxy_config_field = ProxyConfigField::Time;
            return false;
        }
        self.refresh_system_status_now();
        true
    }

    fn retry_catalog_with_manual_time(&mut self) {
        if self.catalog_retry_in_progress() || !self.apply_catalog_time() {
            return;
        }
        self.startup_catalog = None;
        match self.fetch_catalog_in_background() {
            Ok(receiver) => {
                self.catalog_retry = Some(receiver);
                self.warning = None;
                self.status = "Loading the online catalog…".to_string();
            }
            Err(_) => {
                self.warning = Some(
                    "Could not start the catalog request. Try again or press Esc for local images."
                        .to_string(),
                );
            }
        }
    }

    fn poll_time_catalog_retry(&mut self) {
        let Some(receiver) = &self.catalog_retry else {
            return;
        };
        let result = receiver.try_recv();
        if matches!(result, Err(TryRecvError::Empty)) {
            return;
        }
        self.catalog_retry = None;
        match result {
            Ok(Ok(catalog)) => {
                self.catalog_time_only = false;
                self.warning = None;
                self.replace_catalog(catalog);
                self.continue_to_image_list();
            }
            _ => {
                self.status = "Online catalog unavailable.".to_string();
                self.warning = Some("Check your network connection. Press Esc for the OS list. Configure a proxy there if your network requires one.".to_string());
            }
        }
    }

    pub fn apply_proxy_config(&mut self) {
        if !self.apply_catalog_time() {
            return;
        }
        let proxy = match self.proxy_mode {
            ProxyMode::Ti => Some(TI_PROXY_URL.to_string()),
            ProxyMode::Manual => {
                let proxy = self.proxy_input.trim().to_string();
                (!proxy.is_empty()).then_some(proxy)
            }
        };

        match manifest::load_catalog_with_proxy(&self.manifest_source, proxy.as_deref()) {
            Ok(catalog) => {
                self.proxy_url = proxy;
                self.replace_catalog(catalog);
                self.warning = None;
                self.continue_to_image_list();
            }
            Err(error) => {
                let attempted_proxy = proxy
                    .as_deref()
                    .map(proxy_url_for_display)
                    .unwrap_or_else(|| "no explicit proxy".to_string());
                self.warning = Some(format!(
                    "Could not load the online catalog via {attempted_proxy}. You can adjust the proxy and try again, or press Esc to continue with custom local images.\n\n{error:#}"
                ));
            }
        }
    }

    pub fn refresh_devices(&mut self) {
        if self.screen == Screen::CustomImageSelect {
            self.refresh_custom_images();
            return;
        }

        match list_devices(DeviceMode::from(self.run_mode), None) {
            Ok(devices) => {
                self.devices = devices;
                self.target_index = self.target_index.min(self.devices.len().saturating_sub(1));
                let target_ids = self
                    .devices
                    .iter()
                    .map(|target| target.id.clone())
                    .collect::<BTreeSet<_>>();
                self.expanded_targets
                    .retain(|target_id| target_ids.contains(target_id));
                self.status = "Storage targets refreshed.".to_string();
            }
            Err(error) => {
                self.status = format!("Could not refresh targets: {error:#}");
            }
        }
    }

    pub fn refresh_custom_images(&mut self) {
        match scan_custom_images(self.run_mode) {
            Ok(images) => {
                self.custom_images = images;
                self.custom_image_index = self
                    .custom_image_index
                    .min(self.custom_images.len().saturating_sub(1));
                self.status = if self.custom_images.is_empty() {
                    "No custom images found. Attach media and press R to rescan.".to_string()
                } else {
                    format!("Found {} custom image(s).", self.custom_images.len())
                };
            }
            Err(error) => {
                self.status = format!("Could not scan attached media: {error:#}");
            }
        }
    }

    pub fn poll_install_events(&mut self) {
        let Some(rx) = self.install_rx.take() else {
            return;
        };

        let mut keep_rx = true;
        while let Ok(event) = rx.try_recv() {
            match event {
                InstallEvent::Phase(phase) => {
                    self.status = phase;
                }
                InstallEvent::Progress {
                    phase,
                    current,
                    total,
                    source_current,
                    source_total,
                } => {
                    self.status = phase.clone();
                    self.progress = Some(ProgressState {
                        phase,
                        current,
                        total,
                        source_current,
                        source_total,
                    });
                }
                InstallEvent::Complete(message) => {
                    self.status = if self.active_image_is_update {
                        format!(
                            "TOBI update installed.\n\n{message}\n\nReboot is required to start the updated TOBI. Boot from the updated media."
                        )
                    } else {
                        message
                    };
                    self.screen = Screen::Complete;
                    self.success_completed_at = Some(Instant::now());
                    keep_rx = false;
                }
                InstallEvent::Failed(message) => {
                    self.status = if self.active_image_is_update {
                        format!(
                            "TOBI update failed.\n\n{message}\n\nThe selected media may be incomplete. Retry the installation or use a recovery SD card before booting it."
                        )
                    } else {
                        message
                    };
                    self.screen = Screen::Error;
                    self.success_completed_at = None;
                    keep_rx = false;
                }
            }
        }

        if keep_rx {
            self.install_rx = Some(rx);
        }
    }

    pub fn tick_runner(&mut self) {
        if self.screen == Screen::Installing {
            self.runner.tick();
        }
    }

    fn observe_network_ready(&mut self, ready: [Option<SystemTime>; 2]) {
        let new_uplink = ready
            .iter()
            .zip(self.network_ready)
            .any(|(new, old)| new.is_some() && *new != old);
        self.network_ready = ready;
        if new_uplink
            && self.catalog_unavailable
            && self.catalog_retry.is_none()
            && manifest::is_remote_source(&self.manifest_source)
        {
            self.startup_catalog = Some(StartupCatalog::WaitingForNetwork);
        }
    }

    /// Returns true when the console's displayed network information changes.
    pub fn refresh_system_status_if_due(&mut self) -> bool {
        if self.system_status_override.is_some() {
            self.refresh_system_status_now();
            return false;
        }

        let now = Instant::now();
        if self
            .system_status_refreshed_at
            .is_some_and(|last| now.duration_since(last) < Duration::from_secs(1))
        {
            return false;
        }

        let setup_ap = crate::portal::SetupAp::read(self.run_mode);
        let mut changed =
            self.setup_ap.as_ref().map(|ap| ap.address) != setup_ap.as_ref().map(|ap| ap.address);
        self.setup_ap = setup_ap;
        if self.run_mode == RunMode::Live {
            let station = crate::portal::station_address();
            changed |= station != self.station_address;
            self.station_address = station;
            self.observe_network_ready([WIRED_NETWORK_READY, PORTAL_NETWORK_READY].map(|path| {
                std::fs::metadata(path).and_then(|file| file.modified()).ok()
            }));
        }

        let status = read_system_status();
        changed |=
            self.system_status.ethernet != status.ethernet || self.system_status.ip != status.ip;
        self.system_status = status;
        self.system_status_refreshed_at = Some(now);
        changed
    }

    fn refresh_system_status_now(&mut self) {
        self.system_status = self
            .system_status_override
            .clone()
            .unwrap_or_else(read_system_status);
        self.system_status_refreshed_at = Some(Instant::now());
    }

    pub fn runner_jump_or_restart(&mut self) {
        if self.screen == Screen::Installing {
            self.runner.jump_or_restart();
        }
    }

    fn start_install(&mut self) {
        let Some(image) = self.selected_image().cloned() else {
            self.status = "No image selected.".to_string();
            return;
        };
        let Some(target) = self.selected_target().cloned() else {
            self.status = "No target selected.".to_string();
            return;
        };

        if self.active_image_is_update
            && let (Some(capacity), Some(required)) = (target.size_bytes, image.extract_size)
            && capacity < required
        {
            self.screen = Screen::Error;
            self.status = format!(
                "The selected target is too small for the TOBI update: {capacity} bytes available, {required} bytes required. No data was written. Choose larger media and retry."
            );
            return;
        }

        let memory = check_image_memory(&image);
        if memory.enough == Some(false) {
            self.screen = Screen::Error;
            self.status = format!(
                "Not enough available RAM for the installer working set. {}. TOBI streams images, so the full image does not need to fit in RAM.",
                memory.summary()
            );
            return;
        }

        self.screen = Screen::Installing;
        self.runner = RunnerGame::default();
        self.install_started_at = Some(Instant::now());
        self.status = "Starting install.".to_string();
        self.progress = Some(ProgressState {
            phase: "Starting".to_string(),
            current: 0,
            total: image.extract_size,
            source_current: Some(0),
            source_total: image.image_download_size,
        });
        let reboot_after_install = self.run_mode == RunMode::Live
            && !self.active_image_is_update
            && !matches!(target.kind, TargetKind::File | TargetKind::Emmc);
        self.install_rx = Some(start_install(InstallRequest {
            update_boot_media: self.active_image_is_update,
            boot_media_identity: self
                .active_image_is_update
                .then(|| self.update_target_identity.clone())
                .flatten(),
            board_id: self.board.id.clone(),
            image,
            target,
            run_mode: self.run_mode,
            allow_write: self.allow_write,
            proxy_url: self.proxy_url.clone(),
            reboot_after_install,
        }));
    }

    fn replace_catalog(&mut self, mut catalog: Catalog) {
        self.startup_catalog = None;
        if self.catalog_unavailable {
            self.catalog_unavailable = false;
            self.update_checked = false;
        }
        if self.board.id.is_none() {
            self.board = board::detect_board(self.run_mode, &catalog);
        }
        self.update_candidate = prepare_console_catalog(&mut catalog, &self.board);
        self.catalog = catalog;
        self.image_index = self
            .catalog
            .images
            .iter()
            .position(|image| image.recommended)
            .unwrap_or(0);
        self.active_image = None;
        self.active_image_is_custom = false;
        self.active_image_is_update = false;
    }
}

fn poll_wifi_work<T>(receiver: &Receiver<anyhow::Result<T>>) -> Option<anyhow::Result<T>> {
    match receiver.try_recv() {
        Ok(result) => Some(result),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!("Wi-Fi setup stopped."))),
    }
}

fn wifi_scan_status(found_networks: bool) -> &'static str {
    if found_networks {
        "Choose a Wi-Fi network."
    } else {
        "No Wi-Fi networks found. Try again or enter an SSID manually."
    }
}

impl Default for RunnerGame {
    fn default() -> Self {
        let mut game = Self {
            tick: 0,
            score: 0,
            runner_y: 0,
            velocity: 0,
            viewport_width: 80,
            obstacles: Vec::new(),
            next_obstacle: 0,
        };
        game.reset_obstacles();
        game
    }
}

impl RunnerObstacle {
    pub(crate) fn new(x: i16, kind: ObstacleKind) -> Self {
        Self { x, kind }
    }

    pub fn x(&self) -> i16 {
        self.x
    }

    pub fn kind(&self) -> ObstacleKind {
        self.kind
    }
}

impl RunnerGame {
    pub fn score(&self) -> u64 {
        self.score
    }

    pub fn runner_y(&self) -> i16 {
        self.runner_y
    }

    pub fn obstacles(&self) -> &[RunnerObstacle] {
        &self.obstacles
    }

    fn tick(&mut self) {
        self.tick = self.tick.saturating_add(1);
        self.score = self.score.saturating_add(1);

        for obstacle in &mut self.obstacles {
            obstacle.x -= 1;
        }
        self.recycle_obstacles();

        if self.runner_y > 0 || self.velocity > 0 {
            self.runner_y += self.velocity;
            self.velocity -= 1;
            if self.runner_y <= 0 {
                self.runner_y = 0;
                self.velocity = 0;
            }
        }
    }

    fn jump_or_restart(&mut self) {
        if self.runner_y == 0 {
            self.velocity = 5;
        }
    }

    fn set_viewport_width(&mut self, width: u16) {
        let install_popup_width = i16::try_from(width.saturating_mul(72) / 100).unwrap_or(80);
        self.viewport_width = install_popup_width.saturating_sub(4).max(32);
        if self.obstacles.is_empty() {
            self.reset_obstacles();
        }
    }

    fn reset_obstacles(&mut self) {
        self.next_obstacle = 0;
        let visible_start = (self.viewport_width / 2).max(18);
        self.obstacles = vec![
            self.next_runner_obstacle_at(visible_start + 4),
            self.next_runner_obstacle_at(self.viewport_width + 8),
            self.next_runner_obstacle_at(self.viewport_width + 34),
        ];
    }

    fn recycle_obstacles(&mut self) {
        let mut next_x = self
            .obstacles
            .iter()
            .map(|obstacle| obstacle.x)
            .max()
            .unwrap_or(self.viewport_width)
            .max(self.viewport_width)
            + 24;

        for index in 0..self.obstacles.len() {
            if self.obstacles[index].x >= -8 {
                continue;
            }

            self.obstacles[index] = self.next_runner_obstacle_at(next_x);
            next_x += 24;
        }
    }

    fn next_runner_obstacle_at(&mut self, x: i16) -> RunnerObstacle {
        let kind = if self.next_obstacle.is_multiple_of(2) {
            ObstacleKind::Cactus
        } else {
            ObstacleKind::Rock
        };
        self.next_obstacle = self.next_obstacle.saturating_add(1);
        RunnerObstacle::new(x, kind)
    }
}

fn next_index(current: usize, len: usize) -> usize {
    if len == 0 { 0 } else { (current + 1) % len }
}

fn previous_index(current: usize, len: usize) -> usize {
    if len == 0 {
        0
    } else {
        (current + len - 1) % len
    }
}

fn prepare_console_catalog(catalog: &mut Catalog, board: &DetectedBoard) -> Option<ImageEntry> {
    filter_catalog_for_board(catalog, board);
    let update = available_update(catalog, board.id.as_deref()).cloned();
    prepare_recovery_listing(catalog, board.id.as_deref());
    catalog.images.push(custom_placeholder());
    sort_images_for_display(&mut catalog.images);
    update
}

/// Prefer canonical install metadata when the catalog includes a flasher.
/// Private catalogs may also publish a standalone manual entry.
pub(crate) fn prepare_recovery_listing(catalog: &mut Catalog, board_id: Option<&str>) {
    let manual = crate::update::latest_stable_image(catalog, board_id)
        .map(|image| {
            let mut manual = image.clone();
            manual.id = image.id.replacen("tobi-flasher-", "tobi-recovery-", 1);
            manual.category = Some("Recovery".into());
            manual.name = "TOBI Recovery".into();
            manual.recommended = false;
            if let Some(alias) = catalog.images.iter().find(|entry| {
                entry.category_label() == "Recovery"
                    && entry.id == manual.id
                    && entry.devices == image.devices
                    && entry.version == image.version
                    && entry.url == image.url
            }) {
                manual.name.clone_from(&alias.name);
                manual.description.clone_from(&alias.description);
            }
            manual
        })
        .or_else(|| crate::update::standalone_recovery_alias(catalog, board_id).cloned());
    catalog
        .images
        .retain(|image| !crate::update::is_public_release_record(image));
    catalog.images.extend(manual);
}

pub(crate) fn filter_catalog_for_board(catalog: &mut Catalog, board: &DetectedBoard) {
    let mut device_ids = BTreeSet::new();
    if let Some(id) = board.id.as_ref().filter(|id| !id.trim().is_empty()) {
        device_ids.insert(id.clone());
    }
    if device_ids.is_empty() {
        for device in &catalog.devices {
            if device
                .compatible
                .iter()
                .any(|entry| board.compatible.iter().any(|detected| detected == entry))
            {
                device_ids.insert(device.id.clone());
            }
        }
    }

    if device_ids.is_empty() {
        return;
    }

    catalog.images.retain(|image| {
        image.devices.is_empty()
            || image
                .devices
                .iter()
                .any(|device| device_ids.contains(device))
    });
}

pub(crate) fn sort_images_for_display(images: &mut [ImageEntry]) {
    images.sort_by(|a, b| {
        category_rank(a.category_label())
            .cmp(&category_rank(b.category_label()))
            .then_with(|| a.category_label().cmp(b.category_label()))
            .then_with(|| b.recommended.cmp(&a.recommended))
            .then_with(|| a.name.cmp(&b.name))
    });
}

fn category_rank(category: &str) -> u8 {
    match category {
        "Yocto" => 0,
        "Edge AI" => 1,
        "Debian" => 2,
        "Community" => 3,
        "Virtualization" => 4,
        "Buildroot" => 5,
        "Custom" => 99,
        _ => 50,
    }
}

pub(crate) fn read_system_status() -> SystemStatus {
    let network = crate::network::read();
    let address = network
        .as_ref()
        .and_then(crate::network::NetworkSnapshot::address);
    let ip = address
        .as_ref()
        .map(|(iface, ip)| format!("{iface} {ip}"))
        .or_else(read_primary_ipv4)
        .unwrap_or_else(|| "no IPv4".to_string());
    let (ethernet, ethernet_link, ethernet_ip) = if let Some(network) = network {
        (network.summary(), network.link(), address.map(|(_, ip)| ip))
    } else {
        let ethernet = read_macos_ethernet_status().unwrap_or_else(|| {
            if ip == "no IPv4" {
                "status unavailable".to_string()
            } else {
                format!("network online ({ip})")
            }
        });
        let link = if ethernet.starts_with("connected") {
            crate::network::LinkState::Up
        } else if ethernet.starts_with("not connected") {
            crate::network::LinkState::Down
        } else {
            crate::network::LinkState::Unknown
        };
        let ethernet_ip = ethernet
            .split_whitespace()
            .find_map(|word| {
                word.trim_matches(['(', ')', ','])
                    .parse::<std::net::Ipv4Addr>()
                    .ok()
            })
            .map(|ip| ip.to_string());
        (ethernet, link, ethernet_ip)
    };
    SystemStatus {
        time: command_output("date", &["-u", "+%Y-%m-%d %H:%M:%S UTC"])
            .unwrap_or_else(|| "time unavailable".to_string()),
        ip,
        ethernet,
        ethernet_link,
        ethernet_ip,
    }
}

fn proxy_url_for_display(proxy: &str) -> String {
    let normalized = if proxy.contains("://") {
        proxy.trim().to_string()
    } else {
        format!("http://{}", proxy.trim())
    };
    let Ok(mut url) = reqwest::Url::parse(&normalized) else {
        return "invalid URL".to_string();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    // Proxy endpoints only need their scheme and authority in the status display.
    url.set_path("");
    url.to_string().trim_end_matches('/').to_string()
}

fn proxy_test_system_status() -> SystemStatus {
    let ip = "192.168.1.50".to_string();
    SystemStatus {
        time: format!("{} UTC", current_utc_datetime_input()),
        ethernet: format!("connected (eth0 {ip}, DHCP test)"),
        ethernet_link: crate::network::LinkState::Up,
        ethernet_ip: Some(ip.clone()),
        ip,
    }
}

fn current_utc_datetime_input() -> String {
    command_output("date", &["-u", "+%Y-%m-%d %H:%M:%S"])
        .unwrap_or_else(|| "2026-01-01 00:00:00".to_string())
}

fn set_catalog_utc_time(run_mode: RunMode, input: &str) -> anyhow::Result<()> {
    validate_utc_datetime_input(input)?;
    if run_mode == RunMode::Mock {
        return Ok(());
    }

    set_system_utc_time(input.trim())
}

fn validate_utc_datetime_input(input: &str) -> anyhow::Result<()> {
    let input = input.trim();
    if input.len() != 19 {
        bail!("UTC time must use YYYY-MM-DD HH:MM:SS format.");
    }

    let bytes = input.as_bytes();
    if bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || bytes.get(10) != Some(&b' ')
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
        || !bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7 | 10 | 13 | 16) || byte.is_ascii_digit())
    {
        bail!("UTC time must use YYYY-MM-DD HH:MM:SS format.");
    }

    let year = parse_datetime_part(input, 0..4, "year")?;
    let month = parse_datetime_part(input, 5..7, "month")?;
    let day = parse_datetime_part(input, 8..10, "day")?;
    let hour = parse_datetime_part(input, 11..13, "hour")?;
    let minute = parse_datetime_part(input, 14..16, "minute")?;
    let second = parse_datetime_part(input, 17..19, "second")?;

    if !(2020..=2099).contains(&year) {
        bail!("UTC year must be between 2020 and 2099.");
    }
    if !(1..=12).contains(&month) {
        bail!("UTC month must be between 01 and 12.");
    }
    if !(1..=days_in_month(year, month)).contains(&day) {
        bail!("UTC day is not valid for this month.");
    }
    if hour > 23 || minute > 59 || second > 59 {
        bail!("UTC time must be a valid 24-hour time.");
    }

    Ok(())
}

fn parse_datetime_part(
    input: &str,
    range: std::ops::Range<usize>,
    label: &str,
) -> anyhow::Result<u32> {
    input[range]
        .parse::<u32>()
        .with_context(|| format!("invalid UTC {label}"))
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn is_leap_year(year: u32) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

#[cfg(target_os = "linux")]
fn set_system_utc_time(input: &str) -> anyhow::Result<()> {
    let attempts: [&[&str]; 2] = [
        &["-u", "-s", input],
        &["-u", "-D", "%Y-%m-%d %H:%M:%S", "-s", input],
    ];
    let mut last_error = String::new();

    for args in attempts {
        let output = Command::new("date")
            .args(args)
            .output()
            .context("failed to run date to set system time")?;
        if output.status.success() {
            return Ok(());
        }
        last_error = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if last_error.is_empty() {
            last_error = format!("date exited with status {}", output.status);
        }
    }

    bail!("{last_error}");
}

#[cfg(not(target_os = "linux"))]
fn set_system_utc_time(_input: &str) -> anyhow::Result<()> {
    bail!("setting system time is supported only on live Linux targets");
}

fn command_output(command: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(command).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn read_primary_ipv4() -> Option<String> {
    read_primary_ipv4_from_ip().or_else(read_primary_ipv4_from_ifconfig)
}

fn read_primary_ipv4_from_ip() -> Option<String> {
    let output = Command::new("ip")
        .args(["-4", "-o", "addr", "show", "scope", "global"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    text.lines().find_map(|line| {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        let iface = fields.get(1)?.trim_end_matches(':');
        let addr = fields.get(3)?.split('/').next()?;
        Some(format!("{iface} {addr}"))
    })
}

fn read_primary_ipv4_from_ifconfig() -> Option<String> {
    let output = Command::new("ifconfig").output().ok()?;
    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut iface = None;
    for line in text.lines() {
        if !line.starts_with(char::is_whitespace) && line.contains(':') {
            iface = line.split(':').next().map(|value| value.to_string());
            continue;
        }

        let Some(current_iface) = iface.as_deref() else {
            continue;
        };
        if current_iface == "lo" || current_iface == "lo0" {
            continue;
        }

        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.first() == Some(&"inet") {
            let Some(addr) = fields.get(1) else {
                continue;
            };
            if !addr.starts_with("127.") {
                return Some(format!("{current_iface} {addr}"));
            }
        }
    }

    None
}

#[cfg(target_os = "macos")]
fn read_macos_ethernet_status() -> Option<String> {
    let ports = command_output("networksetup", &["-listallhardwareports"])?;
    let mut ethernet_seen = false;

    for block in ports.split("\n\n") {
        let is_ethernet = block
            .lines()
            .find_map(|line| line.strip_prefix("Hardware Port: "))
            .map(|port| port.contains("Ethernet"))
            .unwrap_or(false);
        if !is_ethernet {
            continue;
        }

        let Some(iface) = block
            .lines()
            .find_map(|line| line.strip_prefix("Device: "))
            .map(str::trim)
        else {
            continue;
        };
        ethernet_seen = true;

        if let Some(status) = read_macos_iface_status(iface) {
            return Some(status);
        }
    }

    ethernet_seen.then(|| "not connected".to_string())
}

#[cfg(not(target_os = "macos"))]
fn read_macos_ethernet_status() -> Option<String> {
    None
}

#[cfg(target_os = "macos")]
fn read_macos_iface_status(iface: &str) -> Option<String> {
    let text = command_output("ifconfig", &[iface])?;
    let active = text
        .lines()
        .any(|line| line.trim_start() == "status: active");
    if !active {
        return None;
    }

    let addr = text.lines().find_map(|line| {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.first() == Some(&"inet") {
            fields.get(1).copied()
        } else {
            None
        }
    });

    Some(match addr {
        Some(addr) => format!("connected ({iface} {addr})"),
        None => format!("connected ({iface}, waiting for DHCP)"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::{BoardSource, DetectedBoard};
    use crate::device::{InstallTarget, TargetKind};
    use crate::manifest::{Catalog, DeviceEntry, ImageEntry, ImageFormat};

    #[test]
    fn network_log_overlay_keeps_install_events_and_result_screen_alive() {
        let mut app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "../catalog.json".into(),
            None,
            None,
        );
        app.screen = Screen::Installing;
        app.network_log = Some(NetworkLogView {
            text: "header\nline two\nline three".into(),
            row: 0,
            column: 0,
        });
        app.scroll_network_log(100, 100);
        assert_eq!(app.network_log().unwrap().row, 2);
        assert_eq!(app.network_log().unwrap().column, 9);
        let (tx, rx) = std::sync::mpsc::channel();
        app.install_rx = Some(rx);
        tx.send(InstallEvent::Complete("Install succeeded".into()))
            .unwrap();
        app.poll_install_events();
        assert_eq!(app.screen(), Screen::Complete);
        assert!(app.network_log().is_some());
        app.close_network_log();
        assert_eq!(app.screen(), Screen::Complete);
        assert!(app.network_log().is_none());
        assert!(app.success_completed_at.unwrap().elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn starts_on_welcome() {
        let app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "../catalog.json".to_string(),
            None,
            None,
        );
        assert_eq!(app.screen(), Screen::Welcome);
    }

    #[test]
    fn enter_advances_from_welcome_to_image_list() {
        let mut app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "../catalog.json".to_string(),
            None,
            None,
        );
        app.activate_selected();
        assert_eq!(app.screen(), Screen::ImageSelect);
    }

    #[test]
    fn ethernet_lease_after_offline_boot_rearms_the_catalog_once_per_connection() {
        let mut app = App::new(
            manifest::fallback_catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "https://example.invalid/catalog.json".into(),
            None,
            None,
        );
        app.catalog_unavailable = true;
        let lease = Some(SystemTime::UNIX_EPOCH);
        app.observe_network_ready([lease, None]);
        assert_eq!(app.catalog_status(), "waiting for network");
        // Model a failed fetch. Polling the same lease must not retry continuously.
        app.startup_catalog = None;
        app.observe_network_ready([lease, None]);
        assert_eq!(app.catalog_status(), "unavailable (local images only)");
        app.observe_network_ready([None, None]);
        assert!(app.startup_catalog.is_none());
        app.observe_network_ready([lease, None]);
        assert_eq!(app.catalog_status(), "waiting for network");
        app.replace_catalog(catalog());
        app.observe_network_ready([lease, lease]);
        assert_eq!(app.catalog_status(), "loaded online");
    }

    #[test]
    fn late_startup_catalog_preserves_local_selection_and_leaves_update_on_welcome() {
        let mut app = App::new(
            manifest::fallback_catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "https://example.invalid/catalog.json".to_string(),
            None,
            None,
        );
        app.defer_startup_catalog();
        assert_eq!(app.catalog_status(), "waiting for network");
        app.activate_selected();
        assert_eq!(app.screen(), Screen::ImageSelect);
        assert!(is_custom_placeholder(app.selected_catalog_image().unwrap()));
        app.start_proxy_config();
        app.set_proxy_time_input("2026-12-02 16:00:00");
        let (sender, receiver) = mpsc::channel();
        app.startup_catalog = Some(StartupCatalog::Loading(receiver));
        sender.send(Ok(update_catalog())).unwrap();
        app.poll_startup_catalog();
        assert_eq!(app.screen(), Screen::ProxyConfig);
        assert_eq!(app.proxy_time_input(), "2026-12-02 16:00:00");
        assert_eq!(app.catalog.images.len(), 1);

        app.cancel_proxy_config();
        app.poll_startup_catalog();
        assert_eq!(app.screen(), Screen::ImageSelect);
        assert_eq!(app.catalog_status(), "loaded online");
        assert!(app.catalog.images.len() > 1);
        assert!(is_custom_placeholder(app.selected_catalog_image().unwrap()));
        assert!(app.update_image().is_none());
        app.back();
        app.activate_selected();
        assert_eq!(app.screen(), Screen::UpdatePrompt);
        assert!(app.install_rx.is_none());
    }

    #[test]
    fn wifi_catalog_failure_keeps_connection_and_opens_the_os_list() {
        let mut app = App::new(
            manifest::fallback_catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "https://example.invalid/catalog.json".to_string(),
            None,
            None,
        );
        app.defer_startup_catalog();
        app.screen = Screen::WifiConfig;
        let (sender, receiver) = mpsc::channel();
        app.wifi.work = Some(WifiWork::Connect(receiver));
        sender.send(WifiConnectEvent::SyncingClock).unwrap();
        sender.send(WifiConnectEvent::LoadingCatalog).unwrap();
        sender
            .send(WifiConnectEvent::Finished(Ok(WifiConnection {
                address: "192.0.2.2".to_string(),
                catalog: Some(Err(anyhow::anyhow!("unavailable"))),
            })))
            .unwrap();

        app.poll_wifi();
        assert!(app.status().contains("Synchronizing UTC"));
        app.poll_wifi();
        assert!(app.status().contains("Loading the online catalog"));
        app.poll_wifi();
        assert_eq!(app.screen(), Screen::ImageSelect);
        assert_eq!(app.wifi_notice(), Some("Wi-Fi connected. IPv4 192.0.2.2."));
        assert!(app.status().contains("Press T to set UTC time and retry"));
        assert!(app.can_configure_catalog_time());
        assert!(is_custom_placeholder(app.selected_catalog_image().unwrap()));
    }

    #[test]
    fn setting_utc_time_can_retry_the_catalog_with_the_existing_proxy() {
        let source = tempfile::NamedTempFile::new().unwrap();
        serde_json::to_writer(source.as_file(), &update_catalog()).unwrap();
        let proxy = "http://proxy.example.invalid:8080";
        let mut app = App::new(
            manifest::fallback_catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            source.path().to_string_lossy().into_owned(),
            Some(proxy.to_string()),
            None,
        );
        app.catalog_unavailable = true;
        app.start_catalog_time_config();
        assert!(app.catalog_time_only());
        app.next_proxy_field();
        assert_eq!(app.proxy_config_field(), ProxyConfigField::Time);
        app.set_proxy_time_input("2026-12-02 17:00:00");
        app.submit_proxy_config();
        assert!(app.catalog_retry_in_progress());
        let deadline = Instant::now() + Duration::from_secs(2);
        while app.catalog_retry_in_progress() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            app.poll_startup_catalog();
        }
        assert_eq!(app.screen(), Screen::UpdatePrompt);
        assert_eq!(app.configured_proxy_url(), Some(proxy));
        assert_eq!(app.catalog_status(), "loaded from local file");
    }

    #[test]
    fn wifi_catalog_supersedes_an_outstanding_wired_request() {
        let mut app = App::new(
            manifest::fallback_catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "https://example.invalid/catalog.json".to_string(),
            None,
            None,
        );
        app.defer_startup_catalog();
        let (sender, receiver) = mpsc::channel();
        app.startup_catalog = Some(StartupCatalog::Loading(receiver));
        app.finish_wifi_connection(Ok(WifiConnection {
            address: "192.0.2.2".to_string(),
            catalog: Some(Ok(catalog())),
        }));
        assert!(sender.send(Ok(update_catalog())).is_err());
        app.poll_startup_catalog();
        assert_eq!(app.screen(), Screen::ImageSelect);
        assert_eq!(app.catalog_status(), "loaded online");
        assert!(app.update_image().is_none());
    }

    #[test]
    fn newer_tobi_is_offered_after_welcome_before_os_list() {
        let mut app = update_app();
        assert_eq!(app.screen(), Screen::Welcome);
        assert!(app.update_image().is_none());

        app.activate_selected();

        assert_eq!(app.screen(), Screen::UpdatePrompt);
        assert_eq!(app.update_image().unwrap().version, "2099.1.1");
        assert!(app.status().contains("Reboot required"));
        assert!(app.install_rx.is_none());
    }

    #[test]
    fn public_recovery_is_a_manual_install_and_keeps_the_canonical_update_after_reload() {
        let mut catalog = update_catalog();
        let canonical = catalog.images.last_mut().unwrap();
        canonical.id = "tobi-flasher-sk-am62p-lp-2099.1.1".into();
        let mut alias = canonical.clone();
        alias.id = "tobi-recovery-sk-am62p-lp-2099.1.1".into();
        alias.category = Some("Recovery".into());
        alias.name = "TOBI Recovery".into();
        alias.description = "Manual recovery installation".into();
        catalog.images.push(alias.clone());

        let mut app = update_app();
        app.defer_startup_catalog();
        app.replace_catalog(catalog);
        app.activate_selected();
        assert_eq!(app.screen(), Screen::UpdatePrompt);
        assert_eq!(
            app.update_image().unwrap().id,
            "tobi-flasher-sk-am62p-lp-2099.1.1"
        );
        app.skip_update();
        assert_eq!(
            app.catalog
                .images
                .iter()
                .filter(|e| e.category_label() == "Recovery")
                .count(),
            1
        );
        assert!(
            !app.catalog
                .images
                .iter()
                .any(|e| e.category_label() == "TOBI")
        );
        app.image_index = app
            .catalog
            .images
            .iter()
            .position(|e| e.id == alias.id)
            .unwrap();
        assert_eq!(app.selected_image().unwrap().description, alias.description);
        app.activate_selected();
        assert_eq!(app.screen(), Screen::TargetSelect);
        assert!(!app.is_tobi_update());
        assert!(app.install_rx.is_none());
        app.next();
        app.activate_selected();
        assert_eq!(app.screen(), Screen::Confirm);
    }

    #[test]
    fn manual_recovery_uses_the_latest_public_flasher_only_for_a_known_board() {
        let mut legacy = update_catalog();
        let mut flasher = legacy.images.last().unwrap().clone();
        for version in ["2026.10.10", "2026.9.30"] {
            flasher.id = format!("tobi-flasher-sk-am62p-lp-{version}");
            flasher.version = version.into();
            legacy.images.push(flasher.clone());
        }
        let mut private = flasher.clone();
        private.id = "tobi-recovery-lab".into();
        private.category = Some("Recovery".into());
        legacy.images.push(private);

        let mut unknown = legacy.clone();
        prepare_recovery_listing(&mut unknown, None);
        assert!(
            !unknown
                .images
                .iter()
                .any(crate::update::is_public_release_record)
        );
        prepare_recovery_listing(&mut legacy, Some("sk-am62p-lp"));
        let ids: Vec<_> = legacy
            .images
            .iter()
            .map(|entry| entry.id.as_str())
            .collect();
        assert_eq!(
            ids,
            [
                "image",
                "tobi-update",
                "tobi-recovery-lab",
                "tobi-recovery-sk-am62p-lp-2026.10.10"
            ]
        );
    }

    #[test]
    fn private_catalog_can_publish_a_board_specific_recovery_alias_on_its_own() {
        let mut private = update_catalog();
        let alias = private.images.last_mut().unwrap();
        alias.id = "tobi-recovery-sk-am62p-lp-2099.1.1".into();
        alias.category = Some("Recovery".into());
        alias.name = "Lab rescue image".into();
        let id = alias.id.clone();
        let mut unknown = private.clone();
        prepare_recovery_listing(&mut unknown, None);
        assert!(!unknown.images.iter().any(|entry| entry.id == id));
        let mut wrong_board = private.clone();
        prepare_recovery_listing(&mut wrong_board, Some("sk-am64b"));
        assert!(!wrong_board.images.iter().any(|entry| entry.id == id));

        let mut app = update_app();
        app.replace_catalog(private);
        app.activate_selected();
        assert_eq!(app.screen(), Screen::ImageSelect);
        app.image_index = app.catalog.images.iter().position(|e| e.id == id).unwrap();
        assert_eq!(app.selected_image().unwrap().name, "Lab rescue image");
        app.activate_selected();
        assert_eq!(app.screen(), Screen::TargetSelect);
        assert!(!app.is_tobi_update());
    }

    #[test]
    fn skip_goes_to_os_list_and_does_not_repeat_this_session() {
        let mut app = update_app();
        app.activate_selected();
        app.next();
        assert_eq!(app.update_choice(), UpdateChoice::Skip);
        app.activate_selected();
        assert_eq!(app.screen(), Screen::ImageSelect);
        assert!(!app.is_tobi_update());
        assert!(app.install_rx.is_none());

        app.back();
        app.activate_selected();
        assert_eq!(app.screen(), Screen::ImageSelect);
        app.start_over();
        app.activate_selected();
        assert_eq!(app.screen(), Screen::ImageSelect);
    }

    #[test]
    fn update_install_automatically_uses_boot_sd_without_target_selection() {
        let mut app = update_app();
        app.activate_selected();
        assert_eq!(app.selected_target().unwrap().kind, TargetKind::Emmc);
        assert_eq!(
            app.update_target().unwrap().path,
            std::path::Path::new("/dev/mmcblk1")
        );
        app.install_update();
        assert_eq!(app.screen(), Screen::Installing);
        assert!(app.is_tobi_update());
        assert_eq!(app.selected_image().unwrap().version, "2099.1.1");
        assert_eq!(
            app.selected_target().unwrap().path,
            std::path::Path::new("/dev/mmcblk1")
        );
        assert!(app.install_rx.is_some());
    }

    #[test]
    fn unverified_boot_media_disables_install_but_allows_skip() {
        let mut app = update_app();
        app.devices.retain(|device| device.kind != TargetKind::Sd);
        app.activate_selected();
        assert_eq!(app.screen(), Screen::UpdatePrompt);
        assert_eq!(app.update_choice(), UpdateChoice::Skip);
        assert!(app.update_target().is_none());
        assert!(app.update_target_error().is_some());
        app.install_update();
        assert_eq!(app.screen(), Screen::UpdatePrompt);
        assert!(app.install_rx.is_none());
        app.skip_update();
        assert_eq!(app.screen(), Screen::ImageSelect);
    }

    #[test]
    fn changed_boot_card_identity_cannot_start_an_update() {
        let mut app = update_app();
        app.activate_selected();
        app.update_target_identity = Some("different card".to_string());
        app.install_update();
        assert_eq!(app.screen(), Screen::UpdatePrompt);
        assert!(app.update_target().is_none());
        assert_eq!(app.update_choice(), UpdateChoice::Skip);
        assert!(app.install_rx.is_none());
        app.skip_update();
        assert_eq!(app.screen(), Screen::ImageSelect);
    }

    #[test]
    fn successful_proxy_catalog_reload_checks_for_update_before_os_list() {
        let source = tempfile::NamedTempFile::new().unwrap();
        serde_json::to_writer(source.as_file(), &update_catalog()).unwrap();
        let mut app = App::new(
            manifest::fallback_catalog(),
            board(),
            list_devices(DeviceMode::Mock, None).unwrap(),
            RunMode::Mock,
            false,
            source.path().to_string_lossy().into_owned(),
            None,
            None,
        );
        app.start_proxy_config();
        app.set_proxy_time_input("2026-10-02 12:00:00");
        app.submit_proxy_config();
        app.submit_proxy_config();

        assert_eq!(app.screen(), Screen::UpdatePrompt);
        assert_eq!(app.configured_proxy_url(), Some(TI_PROXY_URL));
        assert_eq!(app.catalog_status(), "loaded from local file");
        assert!(
            app.proxy_status()
                .starts_with("TI (http://webproxy.ext.ti.com")
        );
        assert!(app.warning().is_none());
    }

    #[test]
    fn cancelling_offline_proxy_setup_allows_custom_images() {
        let mut app = App::new(
            manifest::fallback_catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "https://example.invalid/catalog.json".to_string(),
            None,
            None,
        );
        app.start_proxy_config();
        app.warning = Some("offline".to_string());
        app.cancel_proxy_config();
        assert_eq!(app.screen(), Screen::ImageSelect);
        assert!(app.update_image().is_none());
        assert!(!app.has_warning());
        assert_eq!(app.catalog.images.len(), 1);
    }

    #[test]
    fn too_small_update_target_is_rejected_before_install_starts() {
        let mut app = update_app();
        app.devices
            .iter_mut()
            .find(|target| target.kind == TargetKind::Sd)
            .unwrap()
            .size_bytes = Some(1);
        app.activate_selected();
        app.install_update();
        assert_eq!(app.screen(), Screen::Error);
        assert!(app.status().contains("No data was written"));
        assert!(app.install_rx.is_none());
        assert!(!app.can_reboot_after_complete());
    }

    #[test]
    fn successful_update_waits_for_manual_reboot_even_on_sd() {
        let mut app = update_app();
        app.activate_selected();
        app.install_update();
        app.run_mode = RunMode::Live;
        app.screen = Screen::Installing;
        let (tx, rx) = std::sync::mpsc::channel();
        app.install_rx = Some(rx);
        tx.send(InstallEvent::Complete("Install succeeded.".to_string()))
            .unwrap();
        app.poll_install_events();

        assert_eq!(app.screen(), Screen::Complete);
        assert!(app.status().contains("Reboot is required"));
        assert!(app.can_reboot_after_complete());
        app.success_completed_at = Some(Instant::now() - Duration::from_secs(20));
        assert_eq!(app.complete_auto_reboot_seconds(), None);
    }

    #[test]
    fn failed_update_does_not_reboot_or_report_success() {
        let mut app = update_app();
        app.activate_selected();
        app.install_update();
        app.screen = Screen::Installing;
        let (tx, rx) = std::sync::mpsc::channel();
        app.install_rx = Some(rx);
        tx.send(InstallEvent::Failed("Download interrupted.".to_string()))
            .unwrap();
        app.poll_install_events();

        assert_eq!(app.screen(), Screen::Error);
        assert!(app.status().contains("TOBI update failed"));
        assert!(app.status().contains("recovery SD card"));
        assert!(app.success_completed_at.is_none());
        assert!(!app.can_reboot_after_complete());
    }

    #[test]
    fn enter_advances_from_image_to_target() {
        let mut app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "../catalog.json".to_string(),
            None,
            None,
        );
        app.activate_selected();
        app.activate_selected();
        assert_eq!(app.screen(), Screen::TargetSelect);
    }

    #[test]
    fn recommended_image_is_selected_first() {
        let app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "../catalog.json".to_string(),
            None,
            None,
        );
        assert_eq!(app.selected_image().expect("image").name, "Image");
    }

    #[test]
    fn custom_placeholder_is_added() {
        let app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "../catalog.json".to_string(),
            None,
            None,
        );
        assert!(app.catalog().images.iter().any(is_custom_placeholder));
    }

    #[test]
    fn board_filter_hides_images_for_other_boards() {
        let mut catalog = catalog();
        catalog.images[0].devices = vec!["sk-am62p-lp".to_string()];
        let mut other_image = catalog.images[0].clone();
        other_image.id = "other-board-image".to_string();
        other_image.name = "Other Board Image".to_string();
        other_image.devices = vec!["sk-am64b".to_string()];
        catalog.images.push(other_image);

        let app = App::new(
            catalog,
            board(),
            targets(),
            RunMode::Mock,
            false,
            "../catalog.json".to_string(),
            None,
            None,
        );

        assert!(app.catalog().images.iter().any(|image| image.id == "image"));
        assert!(
            !app.catalog()
                .images
                .iter()
                .any(|image| image.id == "other-board-image")
        );
    }

    #[test]
    fn board_filter_uses_detected_id_before_generic_compatible_aliases() {
        let mut catalog = catalog();
        catalog.devices = vec![
            crate::manifest::DeviceEntry {
                id: "sk-am64b".to_string(),
                name: "SK-AM64B".to_string(),
                compatible: vec!["ti,am642-sk".to_string(), "ti,am642".to_string()],
            },
            crate::manifest::DeviceEntry {
                id: "tmds64evm".to_string(),
                name: "TMDS64EVM".to_string(),
                compatible: vec!["ti,am642-evm".to_string(), "ti,am642".to_string()],
            },
        ];
        catalog.images[0].devices = vec!["tmds64evm".to_string()];
        let mut sk_only = catalog.images[0].clone();
        sk_only.id = "sk-am64b-only".to_string();
        sk_only.name = "SK-AM64B Only".to_string();
        sk_only.devices = vec!["sk-am64b".to_string()];
        catalog.images.push(sk_only);

        let app = App::new(
            catalog,
            DetectedBoard {
                id: Some("tmds64evm".to_string()),
                name: "TMDS64EVM".to_string(),
                compatible: vec!["ti,am642-evm".to_string(), "ti,am642".to_string()],
                source: BoardSource::DeviceTree,
            },
            targets(),
            RunMode::Mock,
            false,
            "../catalog.json".to_string(),
            None,
            None,
        );

        assert!(app.catalog().images.iter().any(|image| image.id == "image"));
        assert!(
            !app.catalog()
                .images
                .iter()
                .any(|image| image.id == "sk-am64b-only")
        );
    }

    #[test]
    fn complete_screen_reboots_only_live_block_targets() {
        let mut live_app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Live,
            true,
            "../catalog.json".to_string(),
            None,
            None,
        );
        live_app.screen = Screen::Complete;
        assert!(live_app.can_reboot_after_complete());

        let mut mock_app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "../catalog.json".to_string(),
            None,
            None,
        );
        mock_app.screen = Screen::Complete;
        assert!(!mock_app.can_reboot_after_complete());
    }

    #[test]
    fn emmc_completion_waits_for_manual_boot_configuration() {
        let mut app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Live,
            true,
            "../catalog.json".to_string(),
            None,
            None,
        );
        app.screen = Screen::Complete;
        app.success_completed_at = Some(Instant::now() - Duration::from_secs(20));
        assert!(app.can_reboot_after_complete());
        assert_eq!(app.complete_auto_reboot_seconds(), None);
        app.auto_reboot_if_due();
        assert_eq!(app.screen, Screen::Complete);
    }

    #[test]
    fn live_complete_screen_counts_down_to_reboot() {
        let mut app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Live,
            true,
            "../catalog.json".to_string(),
            None,
            None,
        );
        app.devices[0].kind = TargetKind::Sd;
        app.screen = Screen::Complete;
        app.success_completed_at = Some(Instant::now());
        assert!(matches!(app.complete_auto_reboot_seconds(), Some(1..=10)));

        app.success_completed_at = Some(Instant::now() - Duration::from_secs(10));
        assert_eq!(app.complete_auto_reboot_seconds(), Some(0));
    }

    #[test]
    fn runner_tick_moves_obstacles_toward_runner() {
        let mut runner = RunnerGame::default();
        let before = runner
            .obstacles()
            .iter()
            .map(RunnerObstacle::x)
            .collect::<Vec<_>>();

        runner.tick();

        let after = runner
            .obstacles()
            .iter()
            .map(RunnerObstacle::x)
            .collect::<Vec<_>>();
        assert_eq!(before.len(), after.len());
        assert!(
            before
                .iter()
                .zip(after.iter())
                .all(|(before, after)| after < before)
        );
    }

    #[test]
    fn runner_jump_does_not_move_obstacles() {
        let mut runner = RunnerGame::default();
        let before = runner.obstacles().to_vec();

        runner.jump_or_restart();

        assert_eq!(runner.runner_y(), 0);
        assert_eq!(runner.obstacles(), before.as_slice());
    }

    #[test]
    fn proxy_config_prompts_for_time_before_proxy() {
        let mut app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "../catalog.json".to_string(),
            Some("http://proxy.example.com:8080".to_string()),
            None,
        );

        app.start_proxy_config();

        assert_eq!(app.proxy_config_field, ProxyConfigField::Time);
        assert_eq!(app.proxy_mode, ProxyMode::Ti);
        assert!(app.proxy_time_input.is_empty());
        assert!(app.proxy_input.is_empty());
    }

    #[test]
    fn proxy_config_enter_advances_after_valid_time_to_proxy_choice() {
        let mut app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "../catalog.json".to_string(),
            None,
            None,
        );
        app.start_proxy_config();
        app.proxy_time_input = "2026-05-08 12:34:56".to_string();

        app.submit_proxy_config();

        assert_eq!(app.proxy_config_field, ProxyConfigField::ProxyChoice);
        assert_eq!(app.proxy_mode, ProxyMode::Ti);
        assert!(app.warning.is_none());
    }

    #[test]
    fn proxy_config_uses_ti_proxy_by_default_after_time() {
        let mut app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "../catalog.json".to_string(),
            None,
            None,
        );
        app.start_proxy_config();
        app.proxy_time_input = "2026-05-08 12:34:56".to_string();

        app.submit_proxy_config();
        app.submit_proxy_config();

        assert_eq!(app.screen, Screen::ImageSelect);
        assert_eq!(app.configured_proxy_url(), Some(TI_PROXY_URL));
        assert!(app.warning.is_none());
    }

    #[test]
    fn proxy_config_manual_choice_prompts_for_proxy_url() {
        let mut app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "../catalog.json".to_string(),
            None,
            None,
        );
        app.start_proxy_config();
        app.proxy_time_input = "2026-05-08 12:34:56".to_string();

        app.submit_proxy_config();
        app.select_manual_proxy();

        assert_eq!(app.proxy_config_field, ProxyConfigField::Proxy);
        assert_eq!(app.proxy_mode, ProxyMode::Manual);
    }

    #[test]
    fn proxy_config_rejects_invalid_time_before_proxy() {
        let mut app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "../catalog.json".to_string(),
            None,
            None,
        );
        app.start_proxy_config();
        app.proxy_time_input = "2026-02-30 12:34:56".to_string();

        app.submit_proxy_config();

        assert_eq!(app.proxy_config_field, ProxyConfigField::Time);
        assert!(app.warning.is_some());
    }

    #[test]
    fn proxy_setup_test_starts_on_time_field_with_dhcp_status() {
        let mut app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "https://example.invalid/catalog.json".to_string(),
            None,
            None,
        );

        app.start_proxy_setup_test("test catalog failure".to_string());

        assert_eq!(app.screen, Screen::ProxyConfig);
        assert_eq!(app.proxy_config_field, ProxyConfigField::Time);
        assert_eq!(app.proxy_mode, ProxyMode::Ti);
        assert_eq!(app.system_status.ip, "192.168.1.50");
        assert!(app.system_status.ethernet.contains("DHCP test"));
        assert!(app.proxy_time_input.is_empty());
        assert!(app.proxy_input.is_empty());
        assert_eq!(app.warning.as_deref(), Some("test catalog failure"));
    }

    #[test]
    fn validates_utc_datetime_format() {
        assert!(validate_utc_datetime_input("2026-02-28 23:59:59").is_ok());
        assert!(validate_utc_datetime_input("2028-02-29 00:00:00").is_ok());
        assert!(validate_utc_datetime_input("2026-02-29 00:00:00").is_err());
        assert!(validate_utc_datetime_input("2026-05-08T12:00:00").is_err());
        assert!(validate_utc_datetime_input("2019-05-08 12:00:00").is_err());
    }

    #[test]
    fn proxy_status_redacts_credentials_and_url_secrets() {
        let app = App::new(
            catalog(),
            board(),
            targets(),
            RunMode::Mock,
            false,
            "../catalog.json".to_string(),
            Some(
                "http://user:secret@proxy.example.com:8080/private?token=hidden#secret".to_string(),
            ),
            None,
        );
        assert_eq!(app.proxy_status(), "manual (http://proxy.example.com:8080)");
        assert_eq!(proxy_url_for_display("http://["), "invalid URL");
    }

    fn update_app() -> App {
        App::new(
            update_catalog(),
            board(),
            list_devices(DeviceMode::Mock, None).unwrap(),
            RunMode::Mock,
            false,
            "../catalog.json".to_string(),
            None,
            None,
        )
    }

    fn update_catalog() -> Catalog {
        let mut catalog = catalog();
        let detected = board();
        let board_id = detected.id.unwrap();
        catalog.devices.push(DeviceEntry {
            id: board_id.clone(),
            name: detected.name,
            compatible: detected.compatible,
        });
        let mut update = catalog.images[0].clone();
        update.id = "tobi-update".to_string();
        update.name = "TOBI update".to_string();
        update.category = Some("TOBI".to_string());
        update.devices = vec![board_id];
        update.recommended = false;
        update.version = "2099.1.1".to_string();
        update.channel = "stable".to_string();
        update.url = "https://example.com/tobi.img.xz".to_string();
        update.format = ImageFormat::ImgXz;
        update.image_download_size = Some(512);
        update.extract_size = Some(1024);
        update.image_download_sha256 = Some("a".repeat(64));
        update.extract_sha256 = Some("b".repeat(64));
        catalog.images.push(update);
        catalog
    }

    fn catalog() -> Catalog {
        Catalog {
            schema_version: 1,
            generated_at: None,
            devices: vec![],
            images: vec![ImageEntry {
                id: "image".to_string(),
                name: "Image".to_string(),
                description: "Test image".to_string(),
                devices: vec![],
                category: Some("Yocto".to_string()),
                recommended: true,
                version: "1".to_string(),
                release_date: "2026-05-07".to_string(),
                channel: "dev".to_string(),
                url: "mock://image".to_string(),
                format: ImageFormat::Raw,
                image_download_sha256: None,
                extract_sha256: None,
                image_download_size: Some(1),
                extract_size: Some(1),
                decoder_memory_size: None,
                bmap_url: None,
                signature_url: None,
                install_profile: None,
            }],
        }
    }

    #[test]
    fn persistent_image_defaults_to_emmc_and_refuses_wrong_media_before_review() {
        let mut cat = catalog();
        let image = &mut cat.images[0];
        image.install_profile = Some(crate::manifest::InstallProfile::PersistentEmmcV1);
        image.devices = vec!["tmds62levm".into()];
        image.image_download_sha256 = Some("a".repeat(64));
        image.extract_sha256 = Some("b".repeat(64));
        let image = image.clone();
        let mut evm = board();
        evm.id = Some("tmds62levm".into());
        let mut devices = list_devices(DeviceMode::Mock, None).unwrap();
        devices.sort_by_key(|d| d.kind == TargetKind::Emmc);
        let mut app = App::new(cat, evm, devices, RunMode::Mock, false, String::new(), None, None);
        app.choose_install_target(image, false);
        assert_eq!(app.selected_target().unwrap().kind, TargetKind::Emmc);
        app.target_index = app.devices.iter().position(|d| d.kind == TargetKind::Sd).unwrap();
        app.activate_selected();
        assert_eq!(app.screen(), Screen::TargetSelect);
        assert!(app.warning.as_ref().unwrap().contains("onboard eMMC"));
    }

    fn board() -> DetectedBoard {
        DetectedBoard {
            id: Some("sk-am62p-lp".to_string()),
            name: "SK-AM62P-LP".to_string(),
            compatible: vec!["ti,am62pxx-evm".to_string()],
            source: BoardSource::Mock,
        }
    }

    fn targets() -> Vec<InstallTarget> {
        vec![InstallTarget {
            id: "target".to_string(),
            name: "Target".to_string(),
            path: "/dev/mmcblk0".into(),
            size_bytes: Some(1),
            kind: TargetKind::Emmc,
            removable: false,
            partitions: Vec::new(),
            warning: None,
        }]
    }
}
