mod app;
mod board;
mod boot_guide;
mod boot_patch;
mod boot_source;
mod clock;
mod custom_image;
mod device;
mod installer;
mod manifest;
mod memory;
mod network;
mod network_log;
mod persistent;
mod portal;
mod portal_install;
mod portal_wifi;
mod qr;
mod status_display;
mod ui;
mod update;
mod wifi;

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;
use app::{App, Screen};
use clap::{Parser, ValueEnum};
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    Clear as TerminalClear, ClearType, EnterAlternateScreen, LeaveAlternateScreen,
    disable_raw_mode, enable_raw_mode,
};
use device::DeviceMode;
use installer::RunMode;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

const DEFAULT_MANIFEST_URL: &str =
    "https://raw.githubusercontent.com/TexasInstruments/TOBI/master/catalog.json";

#[derive(Debug, Parser)]
#[command(author, version, about)]
struct Args {
    #[arg(long, default_value = DEFAULT_MANIFEST_URL)]
    manifest: String,

    #[arg(long, value_enum, default_value_t = CliRunMode::Live)]
    mode: CliRunMode,

    #[arg(long)]
    target: Option<PathBuf>,

    #[arg(long)]
    allow_write: bool,

    #[arg(long, conflicts_with = "allow_write")]
    no_allow_write: bool,

    #[arg(long)]
    proxy: Option<String>,

    #[arg(long)]
    no_alt_screen: bool,

    #[arg(long)]
    serial_ui: bool,

    #[arg(long)]
    test_proxy_setup: bool,

    /// Let initramfs finish wired networking before fetching the online catalog.
    #[arg(long, hide = true)]
    defer_startup_catalog: bool,

    /// Print the local board's setup SSID without starting the installer.
    #[arg(long, hide = true)]
    ap_ssid: bool,

    /// Serve the board's local onboarding portal.
    #[arg(long, hide = true)]
    serve_portal: bool,

    /// Run the initramfs network clock helper.
    #[arg(long, hide = true)]
    sync_network_clock: bool,

    /// Run the optional OLED service (normally started by initramfs).
    #[arg(long, hide = true)]
    status_display: bool,

    /// Stop the optional OLED service and erase its display before reboot.
    #[arg(long, hide = true, conflicts_with = "status_display")]
    clear_status_display: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum CliRunMode {
    Mock,
    Live,
}

impl Args {
    fn write_allowed(&self) -> bool {
        !self.no_allow_write && (self.allow_write || self.mode == CliRunMode::Live)
    }

    fn defers_catalog(&self) -> bool {
        self.defer_startup_catalog
            && !self.test_proxy_setup
            && manifest::is_remote_source(&self.manifest)
    }
}

impl From<CliRunMode> for RunMode {
    fn from(value: CliRunMode) -> Self {
        match value {
            CliRunMode::Mock => Self::Mock,
            CliRunMode::Live => Self::Live,
        }
    }
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    if args.ap_ssid || args.serve_portal {
        let board = board::detect_board(args.mode.into(), &manifest::fallback_catalog());
        if args.ap_ssid {
            println!("{}", board.setup_ssid());
            return Ok(());
        }
        return portal::serve(board, args);
    }
    if args.sync_network_clock {
        return clock::synchronize();
    }
    if args.clear_status_display {
        return status_display::prepare_reboot();
    }
    if args.status_display {
        return status_display::run();
    }
    let run_mode = RunMode::from(args.mode);
    let mut status_display = status_display::StatusPublisher::start(run_mode);
    let serial_ui = args.serial_ui;
    let use_alt_screen = !args.no_alt_screen;
    let test_proxy_setup = args.test_proxy_setup;
    let defer_startup_catalog = args.defers_catalog();
    let (catalog, warning) = load_startup_catalog(&args)?;
    let board = board::detect_board(run_mode, &catalog);
    let devices = device::list_devices(DeviceMode::from(run_mode), args.target.as_deref())
        .context("failed to enumerate install targets")?;
    let mut app = App::new(
        catalog,
        board,
        devices,
        run_mode,
        args.write_allowed(),
        args.manifest,
        args.proxy,
        warning,
    );
    if test_proxy_setup {
        app.start_proxy_setup_test(proxy_setup_test_warning());
    } else if defer_startup_catalog {
        app.defer_startup_catalog();
    }
    status_display.update(&app);

    if serial_ui {
        return run_serial_app(app, status_display);
    }

    let mut terminal = setup_terminal(use_alt_screen)?;
    let app_result = run_app(&mut terminal, app, status_display);
    restore_terminal(&mut terminal, use_alt_screen)?;
    app_result
}

fn load_startup_catalog(args: &Args) -> anyhow::Result<(manifest::Catalog, Option<String>)> {
    if args.test_proxy_setup || args.defers_catalog() {
        return Ok((manifest::fallback_catalog(), None));
    }

    match manifest::load_catalog_with_proxy(&args.manifest, args.proxy.as_deref()) {
        Ok(catalog) => Ok((catalog, None)),
        Err(error) if manifest::is_remote_source(&args.manifest) => Ok((
            manifest::fallback_catalog(),
            Some(format!(
                "Could not fetch the online OS catalog. You can still flash a custom local image from attached media. Press P to set UTC time, choose TI proxy or manual proxy, and retry, or Enter to continue.\n\n{error:#}"
            )),
        )),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to load manifest {}", args.manifest));
        }
    }
}

fn proxy_setup_test_warning() -> String {
    "Connectivity test mode: DHCP and local IP are present, but the online catalog is treated as unreachable. Set UTC time, choose TI proxy or manual proxy, and submit to retry the configured catalog.".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_live_write_mode() {
        let args = Args::parse_from(["tobi"]);
        assert_eq!(args.mode, CliRunMode::Live);
        assert!(args.write_allowed());
    }

    #[test]
    fn mock_mode_is_still_available_for_safe_local_runs() {
        let args = Args::parse_from(["tobi", "--mode", "mock"]);
        assert_eq!(args.mode, CliRunMode::Mock);
        assert!(!args.write_allowed());
    }

    #[test]
    fn live_write_permission_can_be_disabled_explicitly() {
        let args = Args::parse_from(["tobi", "--mode", "live", "--no-allow-write"]);
        assert_eq!(args.mode, CliRunMode::Live);
        assert!(!args.write_allowed());
    }

    #[test]
    fn proxy_setup_test_mode_is_available() {
        let args = Args::parse_from(["tobi", "--mode", "mock", "--test-proxy-setup"]);
        assert_eq!(args.mode, CliRunMode::Mock);
        assert!(args.test_proxy_setup);
    }

    #[test]
    fn initramfs_defers_remote_catalog_without_deferring_local_manifests() {
        let remote = Args::parse_from(["tobi", "--defer-startup-catalog", "--manifest", "http://"]);
        let (catalog, warning) = load_startup_catalog(&remote).unwrap();
        assert!(remote.defers_catalog());
        assert!(catalog.images.is_empty());
        assert!(warning.is_none());

        let source = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(source.path(), include_bytes!("../../catalog.json")).unwrap();
        let local = Args::parse_from([
            "tobi",
            "--defer-startup-catalog",
            "--manifest",
            source.path().to_str().unwrap(),
        ]);
        let (catalog, warning) = load_startup_catalog(&local).unwrap();
        assert!(!local.defers_catalog());
        assert!(!catalog.images.is_empty());
        assert!(warning.is_none());
    }

    #[test]
    fn serial_offline_os_list_offers_time_setup_without_a_proxy_form() {
        let catalog = manifest::fallback_catalog();
        let board = board::detect_board(RunMode::Mock, &catalog);
        let mut app = App::new(
            catalog,
            board,
            Vec::new(),
            RunMode::Mock,
            false,
            "https://example.invalid/catalog.json".to_string(),
            None,
            None,
        );
        app.defer_startup_catalog();
        assert!(!serial_handle_command(&mut app, ""));
        let mut output = Vec::new();
        serial_render_to(&app, &mut output).unwrap();
        assert!(
            String::from_utf8(output)
                .unwrap()
                .contains("set UTC time and retry the catalog")
        );
        assert!(!serial_handle_command(&mut app, "T"));
        let mut output = Vec::new();
        serial_render_to(&app, &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("=== TOBI Set UTC Time ==="));
        assert!(output.contains("YYYY-MM-DD HH:MM:SS"));
        assert!(!output.contains("Proxy mode"));
        assert!(!serial_handle_command(&mut app, "b"));
        assert_eq!(app.screen(), Screen::ImageSelect);
    }

    #[test]
    fn serial_offline_diagnostics_and_proxy_setup_survive_warning_dismissal() {
        let catalog = manifest::fallback_catalog();
        let board = board::detect_board(RunMode::Mock, &catalog);
        let mut app = App::new(
            catalog,
            board,
            Vec::new(),
            RunMode::Mock,
            false,
            "https://example.invalid/catalog.json".to_string(),
            None,
            Some("Catalog access failed".to_string()),
        );
        let mut output = Vec::new();
        serial_render_to(&app, &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains(&format!("IP: {}", app.system_status().ip)));
        assert!(output.contains("Ethernet:"));
        assert!(output.contains("Proxy:"));
        assert!(output.contains("Catalog: unavailable (local images only)"));
        assert!(output.contains("WARNING:"));

        serial_handle_command(&mut app, "L");
        assert!(app.network_log().is_some());
        assert!(app.has_warning());
        let mut log_output = Vec::new();
        serial_render_to(&app, &mut log_output).unwrap();
        let log_output = String::from_utf8(log_output).unwrap();
        assert!(log_output.contains("Live network diagnostics"));
        assert!(log_output.contains("Boot network log:"));
        assert!(log_output.contains("Enter returns to TOBI"));
        assert!(!log_output.contains("Press Enter to choose an image"));
        serial_handle_command(&mut app, "");
        assert!(app.network_log().is_none());
        assert!(app.has_warning());
        assert_eq!(app.screen(), Screen::Welcome);

        serial_handle_command(&mut app, "");
        assert_eq!(app.screen(), Screen::Welcome);
        assert!(!app.has_warning());
        serial_handle_command(&mut app, "P");
        assert_eq!(app.screen(), Screen::ProxyConfig);
        serial_handle_command(&mut app, "cancel");
        assert_eq!(app.screen(), Screen::ImageSelect);
        serial_handle_command(&mut app, "P");
        assert_eq!(app.screen(), Screen::ImageSelect);

        let mut output = Vec::new();
        serial_render_to(&app, &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("Catalog: unavailable (local images only)"));
        assert!(output.contains("PROXY to configure proxy"));
        assert!(!output.contains("WARNING:"));
        serial_handle_command(&mut app, "PROXY");
        assert_eq!(app.screen(), Screen::ProxyConfig);
        serial_handle_command(&mut app, "L");
        assert!(app.network_log().is_some());
        assert!(!serial_handle_command(&mut app, "reload"));
        assert!(app.network_log().is_some());
        serial_handle_command(&mut app, "back");
        assert_eq!(app.screen(), Screen::ProxyConfig);
        assert!(serial_handle_command(&mut app, "quit"));
    }

    pub(crate) fn update_prompt_app() -> App {
        update_prompt_app_with_devices(device::list_devices(DeviceMode::Mock, None).unwrap())
    }

    pub(crate) fn update_prompt_app_without_target() -> App {
        update_prompt_app_with_devices(Vec::new())
    }

    pub(crate) fn update_prompt_app_with_devices(devices: Vec<device::InstallTarget>) -> App {
        let mut catalog: manifest::Catalog =
            serde_json::from_str(include_str!("../../catalog.json"))
                .expect("release catalog should parse");
        let image = catalog
            .images
            .iter_mut()
            .find(|image| {
                image.category_label() == "TOBI"
                    && image.devices.iter().any(|device| device == "sk-am62p-lp")
            })
            .expect("release catalog should contain a TOBI image for AM62P");
        image.version = "2099.1.1".to_string();
        image.name = "TOBI 2099.1.1 SK-AM62P-LP".to_string();
        let board = board::DetectedBoard {
            id: Some("sk-am62p-lp".to_string()),
            name: "SK-AM62P-LP".to_string(),
            compatible: vec!["ti,am62pxx-evm".to_string()],
            source: board::BoardSource::Mock,
        };
        let mut app = App::new(
            catalog,
            board,
            devices,
            RunMode::Mock,
            false,
            "catalog.json".to_string(),
            None,
            None,
        );
        app.activate_selected();
        assert_eq!(app.screen(), Screen::UpdatePrompt);
        app
    }

    pub(crate) fn completed_mock_emmc_app() -> App {
        let mut app = update_prompt_app();
        app.skip_update();
        app.activate_selected();
        assert_eq!(app.screen(), Screen::TargetSelect);
        assert_eq!(
            app.selected_target().unwrap().kind,
            device::TargetKind::Emmc
        );
        app.activate_selected();
        app.activate_selected();
        assert_eq!(app.screen(), Screen::Installing);
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.screen() == Screen::Installing && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
            app.poll_install_events();
        }
        assert_eq!(app.screen(), Screen::Complete, "{}", app.status());
        app
    }

    #[test]
    fn serial_emmc_completion_prints_the_matching_board_guide() {
        let app = completed_mock_emmc_app();
        let guide = app.boot_guide().expect("AM62P eMMC boot guide");
        let mut output = Vec::new();
        serial_render_to(&app, &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains(&guide.name));
        assert!(output.contains(&guide.summary));
        assert!(output.contains(&guide.url));
        for step in &guide.steps {
            assert!(output.contains(step), "missing step {step:?}");
        }
        assert!(!output.contains("G guide QR"));
    }

    #[test]
    fn serial_update_install_commands_start_simulation_on_current_boot_media() {
        for command in ["install", "I", "1", ""] {
            let mut app = update_prompt_app();
            assert!(!serial_handle_command(&mut app, command));
            assert_eq!(app.screen(), Screen::Installing, "command {command:?}");
            assert!(app.is_tobi_update());
            assert_eq!(app.selected_target().unwrap().id, "mock-sd");
            assert_eq!(app.selected_image().unwrap().version, "2099.1.1");
        }
    }

    #[test]
    fn serial_update_skip_commands_continue_to_os_list() {
        for command in ["skip", "S", "2", "back", "esc"] {
            let mut app = update_prompt_app();
            assert!(!serial_handle_command(&mut app, command));
            assert_eq!(app.screen(), Screen::ImageSelect, "command {command:?}");
            assert!(!app.is_tobi_update());
        }
    }

    #[test]
    fn serial_update_enter_uses_highlighted_choice() {
        let mut app = update_prompt_app();
        serial_handle_command(&mut app, "n");
        assert_eq!(app.update_choice(), app::UpdateChoice::Skip);
        serial_handle_command(&mut app, "");
        assert_eq!(app.screen(), Screen::ImageSelect);
    }

    #[test]
    fn serial_update_unverified_boot_media_disables_install() {
        let mut app = update_prompt_app_without_target();
        assert!(app.update_target().is_none());
        assert!(app.update_target_error().is_some());
        assert_eq!(app.update_choice(), app::UpdateChoice::Skip);
        serial_handle_command(&mut app, "install");
        assert_eq!(app.screen(), Screen::UpdatePrompt);
        assert!(app.progress().is_none());
        let mut output = Vec::new();
        serial_render_to(&app, &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("Install update (unavailable)"));
        assert!(output.contains(app.update_target_error().unwrap()));
        serial_handle_command(&mut app, "");
        assert_eq!(app.screen(), Screen::ImageSelect);
    }

    #[test]
    fn serial_update_prompt_explains_reboot_and_storage_overwrite() {
        let app = update_prompt_app();
        let mut output = Vec::new();
        serial_render_to(&app, &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        for text in [
            env!("CARGO_PKG_VERSION"),
            "2099.1.1",
            "SK-AM62P-LP",
            "SD card media",
            "/dev/mmcblk1",
            "reboot is required",
            "entire current boot storage device",
            "existing OS data",
            "Install update",
            "Skip and show OS list",
        ] {
            assert!(output.contains(text), "missing {text:?}: {output}");
        }
    }
}

fn setup_terminal(
    use_alt_screen: bool,
) -> anyhow::Result<Terminal<CrosstermBackend<std::io::Stdout>>> {
    enable_raw_mode().context("failed to enable terminal raw mode")?;
    let mut stdout = std::io::stdout();
    if use_alt_screen {
        execute!(stdout, EnterAlternateScreen, TerminalClear(ClearType::All))
            .context("failed to enter alternate screen")?;
    } else {
        execute!(stdout, TerminalClear(ClearType::All)).context("failed to clear terminal")?;
    }
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).context("failed to create terminal")?;
    terminal.clear().context("failed to clear terminal")?;
    Ok(terminal)
}

fn restore_terminal(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    use_alt_screen: bool,
) -> anyhow::Result<()> {
    disable_raw_mode().context("failed to disable terminal raw mode")?;
    if use_alt_screen {
        execute!(terminal.backend_mut(), LeaveAlternateScreen)
            .context("failed to leave alternate screen")?;
    }
    terminal.show_cursor().context("failed to show cursor")
}

fn run_app(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    mut app: App,
    mut status_display: status_display::StatusPublisher,
) -> anyhow::Result<()> {
    let mut boot_guide_qr_visible = false;
    loop {
        app.poll_install_events();
        app.poll_wifi();
        app.poll_startup_catalog();
        app.tick_runner();
        app.refresh_system_status_if_due();
        status_display.update(&app);
        app.auto_reboot_if_due();
        if app.boot_guide().is_none() {
            boot_guide_qr_visible = false;
        }
        terminal.draw(|frame| {
            let area = frame.area();
            app.set_terminal_size(area.width, area.height);
            if boot_guide_qr_visible && app.network_log().is_none() {
                ui::render_boot_guide_qr(frame, &app);
            } else {
                ui::render(frame, &app);
            }
        })?;

        if event::poll(Duration::from_millis(80))? {
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind != KeyEventKind::Press {
                continue;
            }

            if key.code == KeyCode::F(2)
                || (matches!(key.code, KeyCode::Char('l') | KeyCode::Char('L'))
                    && (app.network_log().is_some()
                        || !matches!(app.screen(), Screen::ProxyConfig | Screen::WifiConfig)))
            {
                if app.network_log().is_some() {
                    app.close_network_log();
                } else {
                    app.open_network_log();
                }
                continue;
            }
            if app.network_log().is_some() {
                match key.code {
                    KeyCode::Enter | KeyCode::Esc => app.close_network_log(),
                    KeyCode::Up => app.scroll_network_log(-1, 0),
                    KeyCode::Down => app.scroll_network_log(1, 0),
                    KeyCode::PageUp => app.scroll_network_log(-20, 0),
                    KeyCode::PageDown => app.scroll_network_log(20, 0),
                    KeyCode::Left => app.scroll_network_log(0, -10),
                    KeyCode::Right => app.scroll_network_log(0, 10),
                    KeyCode::Home => app.jump_network_log(false),
                    KeyCode::End => app.jump_network_log(true),
                    KeyCode::Char('r') | KeyCode::Char('R') => app.open_network_log(),
                    KeyCode::Char('q') | KeyCode::Char('Q') if app.can_quit() => return Ok(()),
                    _ => {}
                }
                continue;
            }

            if app.screen() == Screen::WifiConfig {
                if !app.wifi_busy() {
                    match app.wifi_config_field() {
                        app::WifiConfigField::Networks => match key.code {
                            KeyCode::Up => app.move_wifi_network(false),
                            KeyCode::Down => app.move_wifi_network(true),
                            KeyCode::Enter => app.submit_wifi_config(),
                            KeyCode::Char('r') | KeyCode::Char('R') => app.rescan_wifi(),
                            KeyCode::Char('m') | KeyCode::Char('M') => app.start_manual_wifi(),
                            KeyCode::Esc | KeyCode::Backspace => app.back_wifi_config(),
                            _ => {}
                        },
                        app::WifiConfigField::Ssid | app::WifiConfigField::Password => {
                            match key.code {
                                KeyCode::Enter => app.submit_wifi_config(),
                                KeyCode::Esc => app.back_wifi_config(),
                                KeyCode::Tab | KeyCode::BackTab => app.next_wifi_field(),
                                KeyCode::Backspace => app.wifi_backspace(),
                                KeyCode::Char(ch)
                                    if !key.modifiers.intersects(
                                        event::KeyModifiers::CONTROL | event::KeyModifiers::ALT,
                                    ) =>
                                {
                                    app.wifi_push(ch)
                                }
                                _ => {}
                            }
                        }
                    }
                }
                continue;
            }

            if boot_guide_qr_visible
                && matches!(
                    key.code,
                    KeyCode::Enter
                        | KeyCode::Esc
                        | KeyCode::Backspace
                        | KeyCode::Char('g')
                        | KeyCode::Char('G')
                )
            {
                boot_guide_qr_visible = false;
                continue;
            }

            match key.code {
                KeyCode::Char('q') | KeyCode::Char('Q') if app.can_quit() => {
                    return Ok(());
                }
                KeyCode::Char('c')
                    if key.modifiers.contains(event::KeyModifiers::CONTROL) && app.can_quit() =>
                {
                    return Ok(());
                }
                _ if boot_guide_qr_visible => {}
                KeyCode::Char('t') | KeyCode::Char('T') if app.can_configure_catalog_time() => {
                    app.start_catalog_time_config();
                }
                KeyCode::Char('w') | KeyCode::Char('W') if app.can_configure_wifi() => {
                    app.start_wifi_config();
                }
                _ if app.has_warning() => match key.code {
                    KeyCode::Enter | KeyCode::Esc => app.dismiss_warning(),
                    KeyCode::Char('p') | KeyCode::Char('P') => app.start_proxy_config(),
                    _ => {}
                },
                _ if app.screen() == Screen::ProxyConfig => match key.code {
                    KeyCode::Enter => app.submit_proxy_config(),
                    KeyCode::Esc => app.cancel_proxy_config(),
                    KeyCode::Left | KeyCode::Right => app.toggle_proxy_mode(),
                    KeyCode::Tab | KeyCode::Down => app.next_proxy_field(),
                    KeyCode::BackTab | KeyCode::Up => app.previous_proxy_field(),
                    KeyCode::Backspace => app.proxy_backspace(),
                    KeyCode::Char(ch) => app.proxy_push(ch),
                    _ => {}
                },
                KeyCode::Char('p') | KeyCode::Char('P') if app.can_configure_proxy() => {
                    app.start_proxy_config();
                }
                _ if app.screen() == Screen::UpdatePrompt => match key.code {
                    KeyCode::Enter => app.activate_selected(),
                    KeyCode::Char('i') | KeyCode::Char('I') => app.install_update(),
                    KeyCode::Char('s') | KeyCode::Char('S') | KeyCode::Esc | KeyCode::Backspace => {
                        app.skip_update()
                    }
                    KeyCode::Up | KeyCode::Left | KeyCode::Char('k') | KeyCode::Char('K') => {
                        app.previous();
                    }
                    KeyCode::Down | KeyCode::Right | KeyCode::Char('j') | KeyCode::Char('J') => {
                        app.next();
                    }
                    _ => {}
                },
                _ if app.screen() == Screen::Installing => match key.code {
                    KeyCode::Char(' ') | KeyCode::Up | KeyCode::Char('w') | KeyCode::Char('W') => {
                        app.runner_jump_or_restart();
                    }
                    _ => {}
                },
                _ if matches!(app.screen(), Screen::Complete | Screen::Error) => match key.code {
                    KeyCode::Enter => app.activate_selected(),
                    KeyCode::Char('r') | KeyCode::Char('R') => app.start_over(),
                    KeyCode::Char('g') | KeyCode::Char('G') if app.boot_guide().is_some() => {
                        boot_guide_qr_visible = true;
                    }
                    _ => {}
                },
                KeyCode::Right if app.screen() == Screen::TargetSelect => app.expand_target(),
                KeyCode::Left if app.screen() == Screen::TargetSelect => app.collapse_target(),
                KeyCode::Up | KeyCode::Char('k') | KeyCode::Char('K') => app.previous(),
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Char('J') => app.next(),
                KeyCode::Enter => app.activate_selected(),
                KeyCode::Backspace => app.back(),
                KeyCode::Char('r') | KeyCode::Char('R') if app.screen() != Screen::Installing => {
                    app.refresh_devices()
                }
                KeyCode::Esc if app.can_quit() => return Ok(()),
                _ => {}
            }
        }
    }
}

fn run_serial_app(
    mut app: App,
    mut status_display: status_display::StatusPublisher,
) -> anyhow::Result<()> {
    let (tx, rx) = mpsc::channel::<String>();
    thread::spawn(move || {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else {
                break;
            };
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let mut echo = SerialInputEcho::default();
    let mut wifi_available = app.can_configure_wifi();
    serial_render(&app)?;
    let mut last_render = Instant::now();

    loop {
        let previous_screen = app.screen();
        let previous_catalog_status = app.catalog_status();
        let wifi_was_busy = app.wifi_busy();
        let previous_wifi_status = wifi_was_busy.then(|| app.status().to_string());
        app.poll_install_events();
        app.poll_wifi();
        app.poll_startup_catalog();
        let wifi_available_now = app.can_configure_wifi();
        let network_changed = app.refresh_system_status_if_due();
        status_display.update(&app);
        app.auto_reboot_if_due();

        let installing = app.screen() == Screen::Installing;
        if app.network_log().is_none()
            && (app.screen() != previous_screen
                || app.catalog_status() != previous_catalog_status
                || app.wifi_busy() != wifi_was_busy
                || previous_wifi_status
                    .as_deref()
                    .is_some_and(|previous| app.status() != previous)
                || (network_changed && matches!(app.screen(), Screen::Welcome | Screen::ImageSelect))
                || wifi_available != wifi_available_now
                || (installing && last_render.elapsed() >= Duration::from_secs(1)))
        {
            echo.set_hidden(serial_wifi_password_prompt(&app))?;
            serial_render(&app)?;
            last_render = Instant::now();
        }

        wifi_available = wifi_available_now;
        while let Ok(line) = rx.try_recv() {
            let line = zeroize::Zeroizing::new(line);
            if serial_handle_command(&mut app, &line) {
                return Ok(());
            }
            wifi_available = app.can_configure_wifi();
            echo.set_hidden(serial_wifi_password_prompt(&app))?;
            serial_render(&app)?;
            last_render = Instant::now();
        }

        thread::sleep(Duration::from_millis(100));
    }
}

fn serial_wifi_password_prompt(app: &App) -> bool {
    app.screen() == Screen::WifiConfig && app.wifi_config_field() == app::WifiConfigField::Password
}

#[derive(Default)]
struct SerialInputEcho {
    saved: Option<libc::termios>,
}

impl SerialInputEcho {
    fn set_hidden(&mut self, hidden: bool) -> io::Result<()> {
        if hidden == self.saved.is_some() || !io::stdin().is_terminal() {
            return Ok(());
        }
        if !hidden {
            return self.restore();
        }
        let mut settings = std::mem::MaybeUninit::uninit();
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, settings.as_mut_ptr()) } == -1 {
            return Err(io::Error::last_os_error());
        }
        let original = unsafe { settings.assume_init() };
        let mut hidden = original;
        // Keep canonical line input. Catch Ctrl-C as input so the guard can
        // restore the previous terminal settings before returning to TOBI.
        hidden.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ISIG);
        Self::apply(&hidden)?;
        self.saved = Some(original);
        Ok(())
    }

    fn apply(settings: &libc::termios) -> io::Result<()> {
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, settings) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn restore(&mut self) -> io::Result<()> {
        if let Some(original) = self.saved.as_ref() {
            Self::apply(original)?;
            self.saved = None;
        }
        Ok(())
    }
}

impl Drop for SerialInputEcho {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

fn serial_handle_command(app: &mut App, line: &str) -> bool {
    if app.screen() == Screen::WifiConfig {
        if line == "/cancel" || line == "\x1b" || line.contains('\x03') {
            app.back_wifi_config();
        } else if app.wifi_config_field() == app::WifiConfigField::Networks {
            match line.trim().to_ascii_lowercase().as_str() {
                "" | "enter" => app.submit_wifi_config(),
                "r" | "rescan" => app.rescan_wifi(),
                "m" | "manual" => app.start_manual_wifi(),
                "n" | "next" => app.move_wifi_network(true),
                "p" | "previous" => app.move_wifi_network(false),
                number => {
                    if let Some(index) = number.parse::<usize>().ok().and_then(|n| n.checked_sub(1))
                    {
                        app.select_wifi_network(index);
                    }
                }
            }
        } else {
            app.set_serial_wifi_input(line);
        }
        return false;
    }

    let command = line.trim();
    let lower = command.to_ascii_lowercase();

    if matches!(lower.as_str(), "q" | "quit") && app.can_quit() {
        return true;
    }

    if lower == "l" {
        app.open_network_log();
        return false;
    }
    if app.network_log().is_some() {
        match lower.as_str() {
            "" | "enter" | "back" | "close" | "cancel" => app.close_network_log(),
            "r" | "refresh" | "reload" => app.open_network_log(),
            _ => {}
        }
        return false;
    }

    if app.can_configure_catalog_time() && matches!(lower.as_str(), "t" | "time") {
        app.start_catalog_time_config();
        return false;
    }

    if app.can_configure_wifi() && matches!(lower.as_str(), "w" | "wifi" | "wi-fi") {
        app.start_wifi_config();
        return false;
    }

    if app.has_warning() {
        if matches!(lower.as_str(), "p" | "proxy" | "configure proxy") {
            app.start_proxy_config();
        } else {
            app.dismiss_warning();
        }
        return false;
    }

    if app.can_configure_proxy()
        && (matches!(lower.as_str(), "proxy" | "configure proxy")
            || (app.screen() == Screen::Welcome && lower == "p"))
    {
        app.start_proxy_config();
        return false;
    }

    match app.screen() {
        Screen::Welcome => {
            if command.is_empty() || matches!(lower.as_str(), "enter" | "next") {
                app.activate_selected();
            }
        }
        Screen::UpdatePrompt => match lower.as_str() {
            "install" | "i" | "1" => app.install_update(),
            "skip" | "s" | "2" | "esc" | "escape" | "b" | "back" => app.skip_update(),
            "left" => app.previous(),
            "right" => app.next(),
            _ => serial_handle_list_command(app, &lower),
        },
        Screen::ImageSelect => {
            if serial_select_index(
                command,
                app.catalog().images.len(),
                app.image_index(),
                || app.next(),
            ) {
                app.activate_selected();
            } else {
                serial_handle_list_command(app, &lower);
            }
        }
        Screen::CustomImageSelect => {
            if serial_select_index(
                command,
                app.custom_images().len(),
                app.custom_image_index(),
                || app.next(),
            ) {
                app.activate_selected();
            } else {
                serial_handle_list_command(app, &lower);
            }
        }
        Screen::TargetSelect => {
            if serial_select_index(command, app.devices().len(), app.target_index(), || {
                app.next()
            }) {
                app.activate_selected();
            } else {
                serial_handle_list_command(app, &lower);
            }
        }
        Screen::Confirm => match lower.as_str() {
            "" | "enter" | "y" | "yes" | "flash" => app.activate_selected(),
            "b" | "back" => app.back(),
            _ => {}
        },
        Screen::Installing => {}
        Screen::Complete | Screen::Error => match lower.as_str() {
            "" | "enter" => app.activate_selected(),
            "r" | "restart" => app.start_over(),
            _ => {}
        },
        Screen::ProxyConfig => serial_handle_proxy_config_command(app, command, &lower),
        Screen::WifiConfig => unreachable!("Wi-Fi input is handled before command parsing"),
    }

    false
}

fn serial_handle_proxy_config_command(app: &mut App, command: &str, lower: &str) {
    if app.catalog_time_only() {
        match lower {
            "b" | "back" | "esc" | "cancel" => app.cancel_proxy_config(),
            _ if app.catalog_retry_in_progress() => {}
            "" | "enter" => app.submit_proxy_config(),
            _ => {
                let time = command.strip_prefix("time ").unwrap_or(command);
                app.set_proxy_time_input(time.to_string());
                app.submit_proxy_config();
            }
        }
        return;
    }
    if let Some(time) = command.strip_prefix("time ") {
        app.set_proxy_time_input(time.trim().to_string());
        app.submit_proxy_config();
        return;
    }
    if matches!(lower, "ti" | "t" | "ti proxy" | "use ti proxy") {
        app.select_ti_proxy();
        if !matches!(app.proxy_config_field(), app::ProxyConfigField::Time) {
            app.submit_proxy_config();
        }
        return;
    }
    if matches!(lower, "manual" | "m" | "manual proxy") {
        app.select_manual_proxy();
        return;
    }
    if let Some(proxy) = command.strip_prefix("proxy ") {
        app.select_manual_proxy();
        app.set_proxy_input(proxy.trim().to_string());
        if !matches!(app.proxy_config_field(), app::ProxyConfigField::Time) {
            app.submit_proxy_config();
        }
        return;
    }

    match lower {
        "" | "enter" => app.submit_proxy_config(),
        "n" | "next" | "tab" | "down" => app.next_proxy_field(),
        "p" | "prev" | "previous" | "up" => app.previous_proxy_field(),
        "left" | "right" => app.toggle_proxy_mode(),
        "b" | "back" | "esc" | "cancel" => app.cancel_proxy_config(),
        _ => match app.proxy_config_field() {
            app::ProxyConfigField::Time => {
                app.set_proxy_time_input(command.to_string());
                app.submit_proxy_config();
            }
            app::ProxyConfigField::ProxyChoice => {
                app.warn_proxy_choice_command();
            }
            app::ProxyConfigField::Proxy => {
                app.set_proxy_input(command.to_string());
                app.submit_proxy_config();
            }
        },
    }
}

fn serial_select_index(
    command: &str,
    len: usize,
    mut current: usize,
    mut next: impl FnMut(),
) -> bool {
    let Ok(selected) = command.parse::<usize>() else {
        return false;
    };
    let Some(index) = selected.checked_sub(1) else {
        return false;
    };
    if index >= len {
        return false;
    }
    while current != index {
        next();
        current = (current + 1) % len;
    }
    true
}

fn serial_handle_list_command(app: &mut App, command: &str) {
    match command {
        "" | "enter" => app.activate_selected(),
        "n" | "next" | "j" | "down" => app.next(),
        "p" | "prev" | "previous" | "k" | "up" => app.previous(),
        "b" | "back" => app.back(),
        "r" | "refresh" => app.refresh_devices(),
        _ => {}
    }
}

fn serial_render(app: &App) -> anyhow::Result<()> {
    let mut out = io::stdout();
    serial_render_to(app, &mut out)
}

fn serial_render_to(app: &App, out: &mut impl Write) -> anyhow::Result<()> {
    if app.screen() == Screen::ProxyConfig && app.catalog_time_only() {
        write!(out, "\r\n\r\n=== TOBI Set UTC Time ===\r\n")?;
    } else {
        write!(out, "\r\n\r\n=== TOBI {:?} ===\r\n", app.screen())?;
    }
    if let Some(log) = app.network_log() {
        write!(out, "Network log (live readings and boot history):\r\n")?;
        for line in log.text.lines() {
            write!(out, "{line}\r\n")?;
        }
        write!(
            out,
            "\r\nEnter returns to TOBI | L/R refreshes | Q quits when idle\r\n"
        )?;
        out.flush()?;
        return Ok(());
    }
    write!(
        out,
        "Time: {}\r\nIP: {}\r\nEthernet: {}\r\nProxy: {}\r\nCatalog: {}\r\n",
        app.system_status().time,
        app.system_status().ip,
        app.system_status().ethernet,
        app.proxy_status(),
        app.catalog_status(),
    )?;
    if let Some(address) = app.station_address() {
        write!(out, "Wi-Fi address: http://{address}/\r\n")?;
    }
    if app.screen() == Screen::Welcome
        && let Some(ap) = app.setup_ap()
    {
        write!(
            out,
            "Setup Wi-Fi: {} (open)\r\nPortal: http://{}/\r\n",
            ap.ssid, ap.address
        )?;
    }
    if let Some(path) = app.network_log_path() {
        write!(out, "Network log: {path}\r\n")?;
    }
    if app.screen() != Screen::WifiConfig {
        write!(out, "L: print network diagnostics here | Enter returns\r\n")?;
    }
    if app.can_configure_wifi() {
        write!(out, "W: configure Wi-Fi\r\n")?;
    }
    if app.can_configure_catalog_time() {
        write!(out, "T: set UTC time and retry the catalog\r\n")?;
    }

    if app.has_warning() {
        let warning = app.warning().unwrap_or_default();
        write!(out, "\r\nWARNING:\r\n{}\r\n", warning)?;
        write!(
            out,
            "\r\nPress Enter to continue, P to configure proxy, or Q to quit.\r\n"
        )?;
        out.flush()?;
        return Ok(());
    }

    write!(out, "Status: {}\r\n", app.status())?;
    match app.screen() {
        Screen::Welcome => {
            write!(
                out,
                "\r\nPress Enter to choose an image, P to configure proxy, or Q to quit.\r\n"
            )?;
        }
        Screen::UpdatePrompt => {
            if let Some(image) = app.update_image() {
                write!(
                    out,
                    "\r\nTOBI update available for {}\r\nRunning version: {}\r\nLatest version: {}\r\n",
                    app.board().name,
                    env!("CARGO_PKG_VERSION"),
                    image.version
                )?;
            }
            if let Some(target) = app.update_target() {
                write!(
                    out,
                    "Current boot media: {}\r\nPath: {}\r\n",
                    target.name,
                    target.path.display()
                )?;
            } else {
                write!(
                    out,
                    "\r\nAutomatic installation unavailable: {}\r\n",
                    app.update_target_error()
                        .unwrap_or("The current boot media could not be verified.")
                )?;
            }
            write!(
                out,
                "\r\nA reboot is required to run the updated TOBI.\r\nInstalling rewrites the entire current boot storage device, including existing OS data.\r\n"
            )?;
            let install_label = if app.update_target().is_some() {
                write!(
                    out,
                    "Choose Install to begin updating this device immediately.\r\n"
                )?;
                "Install update"
            } else {
                write!(out, "Choose Skip to continue to the OS list.\r\n")?;
                "Install update (unavailable)"
            };
            for (choice, number, label) in [
                (app::UpdateChoice::Install, 1, install_label),
                (app::UpdateChoice::Skip, 2, "Skip and show OS list"),
            ] {
                let marker = if app.update_choice() == choice {
                    ">"
                } else {
                    " "
                };
                write!(out, "{} {}. {}\r\n", marker, number, label)?;
            }
            write!(
                out,
                "\r\nType INSTALL/I/1 or SKIP/S/2. Enter selects, N/P moves, B skips.\r\n"
            )?;
        }
        Screen::ImageSelect => {
            write!(out, "\r\nImages:\r\n")?;
            for (index, image) in app.catalog().images.iter().enumerate() {
                let marker = if index == app.image_index() { ">" } else { " " };
                write!(out, "{} {:2}. {}\r\n", marker, index + 1, image.name)?;
            }
            write!(
                out,
                "\r\nType a number, Enter to select, N/P to move, R to rescan, PROXY to configure proxy, Q to quit.\r\n"
            )?;
        }
        Screen::CustomImageSelect => {
            write!(out, "\r\nCustom images:\r\n")?;
            for (index, image) in app.custom_images().iter().enumerate() {
                let marker = if index == app.custom_image_index() {
                    ">"
                } else {
                    " "
                };
                write!(out, "{} {:2}. {}\r\n", marker, index + 1, image.name)?;
            }
            write!(
                out,
                "\r\nType a number, Enter to select, N/P to move, R to rescan.\r\n"
            )?;
        }
        Screen::TargetSelect => {
            write!(out, "\r\nTargets:\r\n")?;
            for (index, target) in app.devices().iter().enumerate() {
                let marker = if index == app.target_index() {
                    ">"
                } else {
                    " "
                };
                write!(
                    out,
                    "{} {:2}. {}  {}  {}\r\n",
                    marker,
                    index + 1,
                    target.name,
                    target.path.display(),
                    serial_format_bytes(target.size_bytes)
                )?;
            }
            write!(
                out,
                "\r\nType a number, Enter to select, N/P to move, R to rescan.\r\n"
            )?;
        }
        Screen::Confirm => {
            write!(out, "\r\nImage: {}\r\n", serial_selected_image_name(app))?;
            write!(out, "Target: {}\r\n", serial_selected_target_name(app))?;
            if app.selected_image().is_some_and(|image| image.is_persistent_emmc()) {
                write!(out, "All eMMC contents, including recovery, will be replaced. An interrupted write may require the installer SD.\r\n")?;
            }
            write!(
                out,
                "\r\nType YES or press Enter to flash. Type B to go back.\r\n"
            )?;
        }
        Screen::Installing => {
            if let Some(progress) = app.progress() {
                write!(out, "\r\nPhase: {}\r\n", progress.phase)?;
                write!(
                    out,
                    "Written: {}\r\n",
                    serial_format_progress(progress.current, progress.total)
                )?;
                if let Some(current) = progress.source_current {
                    write!(
                        out,
                        "Downloaded: {}\r\n",
                        serial_format_progress(current, progress.source_total)
                    )?;
                }
            }
            write!(
                out,
                "\r\nInstall is running. Ctrl-C exits this serial UI only.\r\n"
            )?;
        }
        Screen::Complete | Screen::Error => {
            if let Some(guide) = app.boot_guide() {
                write!(
                    out,
                    "\r\nBoot instructions for {}\r\nPower off before changing boot settings.\r\n{}\r\n",
                    guide.name, guide.summary
                )?;
                for (index, step) in guide.steps.iter().enumerate() {
                    write!(out, "{}. {}\r\n", index + 1, step)?;
                }
                write!(out, "Guide with images: {}\r\n", guide.url)?;
            }
            write!(out, "\r\n{}\r\n", app.status())?;
            if app.can_reboot_after_complete()
                && (app.is_tobi_update() || app.boot_guide().is_some())
            {
                write!(
                    out,
                    "\r\nPress Enter to reboot now, R to start over, or Q to quit.\r\n"
                )?;
            } else {
                write!(
                    out,
                    "\r\nPress Enter to continue, R to restart, or Q to quit.\r\n"
                )?;
            }
        }
        Screen::WifiConfig => {
            if !app.wifi_busy() {
                match app.wifi_config_field() {
                    app::WifiConfigField::Networks => {
                        for (index, network) in app.wifi_networks().iter().enumerate() {
                            let selected = if index == app.wifi_network_index() {
                                ">"
                            } else {
                                " "
                            };
                            write!(
                                out,
                                "{selected} {:2}. {} | {} | {} dBm\r\n",
                                index + 1,
                                network.ssid,
                                network.security.label(),
                                network.signal_dbm,
                            )?;
                        }
                        write!(
                            out,
                            "\r\nType a number to select, R to rescan, or M to enter an SSID manually.\r\n"
                        )?;
                        write!(out, "{}\r\n", wifi::CAPTIVE_PORTAL_NOTE)?;
                    }
                    app::WifiConfigField::Ssid => {
                        write!(out, "\r\nEnter the network name (SSID).\r\n")?;
                    }
                    app::WifiConfigField::Password => {
                        write!(
                            out,
                            "\r\nSSID: {}\r\nEnter the Wi-Fi password. Input is hidden.\r\n",
                            app.wifi_ssid()
                        )?;
                        if !app.wifi_password_required() {
                            write!(out, "Leave blank for an open network.\r\n")?;
                        }
                    }
                }
                write!(out, "Type /cancel to go back.\r\n")?;
            }
        }
        Screen::ProxyConfig if app.catalog_time_only() => {
            if let Some(warning) = app.warning() {
                write!(out, "\r\n{warning}\r\n")?;
            }
            if !app.catalog_retry_in_progress() {
                write!(
                    out,
                    "\r\nType UTC time as YYYY-MM-DD HH:MM:SS to retry the catalog.\r\n"
                )?;
            }
            write!(out, "Type B to return to the OS list.\r\n")?;
        }
        Screen::ProxyConfig => {
            if let Some(warning) = app.warning() {
                write!(out, "\r\nCatalog load failed:\r\n{}\r\n", warning)?;
            }
            write!(
                out,
                "\r\nUTC time: [{}]\r\nProxy mode: {}\r\nSelected proxy: [{}]\r\n",
                serial_input_display(app.proxy_time_input(), 19),
                match app.proxy_mode() {
                    app::ProxyMode::Ti => "TI proxy",
                    app::ProxyMode::Manual => "manual",
                },
                serial_input_display(app.active_proxy_url_for_display(), 36)
            )?;
            write!(
                out,
                "\r\nType 'time YYYY-MM-DD HH:MM:SS', then 'ti' or 'manual'. For manual, type 'proxy http://host:port'. Press Enter to submit the active field, N/P to switch fields, or B to cancel.\r\n"
            )?;
        }
    }

    out.flush()?;
    Ok(())
}

fn serial_input_display(value: &str, min_width: usize) -> String {
    if value.is_empty() {
        return " ".repeat(min_width);
    }

    let mut value = value.to_string();
    if value.len() < min_width {
        value.push_str(&" ".repeat(min_width - value.len()));
    }
    value
}

fn serial_selected_image_name(app: &App) -> String {
    app.selected_image()
        .map(|image| image.name.clone())
        .unwrap_or_else(|| "none".to_string())
}

fn serial_selected_target_name(app: &App) -> String {
    app.selected_target()
        .map(|target| format!("{} ({})", target.name, target.path.display()))
        .unwrap_or_else(|| "none".to_string())
}

fn serial_format_progress(current: u64, total: Option<u64>) -> String {
    match total {
        Some(total) => format!(
            "{} / {}",
            serial_format_bytes(Some(current)),
            serial_format_bytes(Some(total))
        ),
        None => serial_format_bytes(Some(current)),
    }
}

fn serial_format_bytes(bytes: Option<u64>) -> String {
    let Some(bytes) = bytes else {
        return "unknown".to_string();
    };
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}
