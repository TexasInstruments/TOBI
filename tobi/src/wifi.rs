use anyhow::Result;

pub const CAPTIVE_PORTAL_NOTE: &str = "Captive portal sign-in is unavailable in TOBI.";

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Security {
    Open,
    Personal,
    Unsupported,
}

impl Security {
    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Personal => "WPA2/WPA3 Personal",
            Self::Unsupported => "Unsupported",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Network {
    pub ssid: String,
    pub signal_dbm: i32,
    pub security: Security,
}

#[cfg(target_os = "linux")]
pub use linux::Station;

#[cfg(not(target_os = "linux"))]
pub struct Station;

// The scan worker hands this lease back to the menu. Keeping it across rescans
// and password entry avoids repeatedly disconnecting clients of the setup AP.
pub fn scan(station: Option<Station>) -> Result<(Vec<Network>, Station)> {
    #[cfg(target_os = "linux")]
    {
        let station = Station::acquire(station, "pause")?;
        Ok((station.scan()?, station))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = station;
        anyhow::bail!("Wi-Fi scanning requires Linux on the board.");
    }
}

pub fn scan_for_portal() -> Result<Vec<Network>> {
    #[cfg(target_os = "linux")]
    {
        // The browser is on the AP. Only scan if the supervisor can reserve a
        // separate station interface without disconnecting that browser.
        Station::acquire(None, "pause-concurrent")?.scan()
    }
    #[cfg(not(target_os = "linux"))]
    anyhow::bail!("Wi-Fi scanning requires Linux on the board.");
}

pub fn available() -> bool {
    #[cfg(target_os = "linux")]
    {
        linux::available()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

pub fn connect(station: Option<Station>, ssid: &str, password: Option<&str>) -> Result<String> {
    validate(ssid, password)?;
    #[cfg(target_os = "linux")]
    {
        Station::acquire(station, "pause")?.connect(ssid, password)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = station;
        anyhow::bail!("Wi-Fi setup requires Linux on the board.");
    }
}

pub(crate) fn validate(ssid: &str, password: Option<&str>) -> Result<()> {
    anyhow::ensure!(
        (1..=32).contains(&ssid.len()) && !ssid.chars().any(char::is_control),
        "Enter a Wi-Fi network name (SSID) of 1 to 32 bytes."
    );
    if let Some(password) = password {
        anyhow::ensure!(
            (8..=63).contains(&password.len())
                && password.bytes().all(|byte| (b' '..=b'~').contains(&byte)),
            "Enter a Wi-Fi password of 8 to 63 printable ASCII characters."
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{Network, parse_access_point, sort_and_dedup};
    use anyhow::{Context, Result, bail, ensure};
    use std::fs::{self, DirBuilder, File, OpenOptions};
    use std::io;
    use std::net::Ipv4Addr;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    use std::os::unix::net::UnixDatagram;
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};
    use zeroize::Zeroizing;

    const RUNTIME: &str = "/run/tobi-wifi";
    const AP_HELPER: &str = "/usr/share/tobi/tobi-ap";
    const DHCP_HOOK: &str = "/usr/share/tobi/wifi-udhcpc";
    const STARTUP: Duration = Duration::from_secs(5);
    const SCAN: Duration = Duration::from_secs(15);
    const READ_NETWORKS: Duration = Duration::from_secs(4);
    // wpa_ctrl.h bits for BSS ID, signal level, flags, and SSID.
    const BSS_FIELDS: u32 = (1 << 0) | (1 << 7) | (1 << 11) | (1 << 12);
    const ASSOCIATION: Duration = Duration::from_secs(30);
    const DHCP: Duration = Duration::from_secs(20);
    const POLL: Duration = Duration::from_millis(200);
    const CONTROL_TIMEOUT: Duration = Duration::from_millis(800);

    pub fn available() -> bool {
        Path::new(DHCP_HOOK).is_file()
            && interface().is_some()
            && std::env::var_os("PATH").is_some_and(|paths| {
                std::env::split_paths(&paths).any(|path| {
                    fs::metadata(path.join("wpa_supplicant"))
                        .is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
                })
            })
    }

    fn interface() -> Option<String> {
        fs::read_dir("/sys/class/net")
            .ok()?
            .filter_map(Result::ok)
            .filter(|entry| {
                let path = entry.path();
                path.join("phy80211").exists() || path.join("wireless").exists()
            })
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| {
                name != "tobi-ap0"
                    && !name.starts_with("p2p-")
                    && name
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_alphanumeric)
                    && name.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')
                    })
            })
            .min()
    }

    pub struct Station {
        // Serialize both local consoles from the first scan through cancel/join.
        _lock: File,
        iface: String,
        control: Control,
        started: bool,
        joined: bool,
    }

    impl Station {
        pub fn acquire(previous: Option<Self>, mode: &str) -> Result<Self> {
            if let Some(station) = previous {
                return Ok(station);
            }
            let iface = interface().context("No Wi-Fi adapter was detected.")?;
            let runtime = Path::new(RUNTIME);
            let lock = lock_runtime(runtime)?;
            let result = ap_mode(mode, &iface).and_then(|()| supplicant(runtime, &iface));
            match result {
                Ok((control, started)) => Ok(Self {
                    _lock: lock,
                    iface,
                    control,
                    started,
                    joined: false,
                }),
                Err(error) => {
                    let _ = ap_mode("resume", &iface);
                    Err(error)
                }
            }
        }

        pub fn scan(&self) -> Result<Vec<Network>> {
            scan_networks(&self.control, Path::new(RUNTIME), &self.iface)
        }

        pub fn connect(mut self, ssid: &str, password: Option<&str>) -> Result<String> {
            ensure!(
                Path::new(DHCP_HOOK).is_file(),
                "The Wi-Fi DHCP hook is missing from this image."
            );
            let address = connect_network(&self.control, &self.iface, ssid, password)?;
            if let Err(error) = ap_mode("connected", &self.iface) {
                if self.started {
                    let _ = clear_address(&self.iface);
                }
                return Err(error);
            }
            self.joined = true;
            Ok(address.to_string())
        }
    }

    impl Drop for Station {
        fn drop(&mut self) {
            if self.joined {
                return;
            }
            // Scanning an established station connection reuses its supplicant.
            // Only stop a daemon that this session started for discovery or join.
            if self.started {
                let _ = self.control.request("TERMINATE");
                let path = Path::new(RUNTIME).join(&self.iface);
                let deadline = Instant::now() + STARTUP;
                while path.exists() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(50));
                }
            }
            let _ = ap_mode("resume", &self.iface);
        }
    }

    fn ap_mode(action: &str, iface: &str) -> Result<()> {
        // Older and standalone installations may have only the station tools.
        if !Path::new(AP_HELPER).is_file() {
            return Ok(());
        }
        run_bounded(
            Command::new(AP_HELPER).args([action, iface]),
            Duration::from_secs(15),
        )
        .with_context(|| format!("Could not coordinate Wi-Fi access point mode ({action})."))
    }

    fn supplicant(runtime: &Path, iface: &str) -> Result<(Control, bool)> {
        let control = Control::open(runtime, "client")?;
        if control.connect(runtime, iface).is_ok() {
            return Ok((control, false));
        }
        let mut supplicant = Command::new("wpa_supplicant");
        supplicant
            .args(["-B", "-q", "-D", "nl80211", "-i", iface, "-C"])
            .arg(runtime)
            .arg("-P")
            .arg(runtime.join(format!("{iface}.pid")));
        run_bounded(&mut supplicant, STARTUP).context("Could not start Wi-Fi authentication.")?;
        // Use a fresh reply socket in case the probe left a delayed reply.
        drop(control);
        let control = Control::open(runtime, "client")?;
        control
            .connect(runtime, iface)
            .context("Wi-Fi authentication control is unavailable.")?;
        Ok((control, true))
    }

    fn scan_networks(control: &Control, runtime: &Path, iface: &str) -> Result<Vec<Network>> {
        // Subscribe before requesting the scan so even an immediate result is delivered.
        let events = Control::open(runtime, "events")?;
        events.connect(runtime, iface)?;
        events.accept("ATTACH", "the scan event subscription")?;
        let deadline = Instant::now() + SCAN;
        let result = (|| {
            let scan_id = start_scan(control, deadline)?;
            wait_for_scan(&events, scan_id, deadline)?;
            read_networks(control)
        })();
        // A monitor socket can have unsolicited messages ahead of the reply.
        // Closing it after sending DETACH is sufficient to discard them.
        let _ = events.socket.send(b"DETACH");
        result
    }

    fn start_scan(control: &Control, deadline: Instant) -> Result<u32> {
        while Instant::now() < deadline {
            // TYPE=ONLY keeps this discovery scan out of network selection.
            let response = control.request("SCAN TYPE=ONLY use_id=1")?;
            let response = response.trim();
            if response != "FAIL-BUSY" {
                return response.parse().context("Wi-Fi scanning could not start.");
            }
            thread::sleep(POLL);
        }
        bail!("The Wi-Fi adapter stayed busy. Try rescanning.")
    }

    fn wait_for_scan(events: &Control, scan_id: u32, deadline: Instant) -> Result<()> {
        let mut message = [0; 4096];
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            ensure!(
                !remaining.is_zero(),
                "Wi-Fi scanning timed out. Try rescanning."
            );
            events.socket.set_read_timeout(Some(remaining))?;
            let count = match events.socket.recv(&mut message) {
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    bail!("Wi-Fi scanning timed out. Try rescanning.");
                }
                Err(error) => return Err(error).context("Could not read Wi-Fi scan events."),
            };
            let event = String::from_utf8_lossy(&message[..count]);
            if super::scan_completed(&event, scan_id) {
                return Ok(());
            }
        }
    }

    fn read_networks(control: &Control) -> Result<Vec<Network>> {
        // SCAN_RESULTS can truncate in crowded environments. Iterate the BSS table instead.
        let deadline = Instant::now() + READ_NETWORKS;
        let mut bss = String::from("FIRST");
        let mut networks = Vec::new();
        while Instant::now() < deadline {
            let response = control.request(&format!("BSS {bss} MASK={BSS_FIELDS:x}"))?;
            if response.is_empty() || response.trim() == "FAIL" {
                return Ok(sort_and_dedup(networks));
            }
            let id = response
                .lines()
                .find_map(|line| line.strip_prefix("id="))
                .and_then(|id| id.parse::<u32>().ok())
                .context("Wi-Fi returned an invalid scan result.")?;
            bss = format!("NEXT-{id}");
            networks.extend(parse_access_point(&response));
        }
        bail!("Reading the Wi-Fi scan results timed out. Try rescanning.")
    }

    fn lock_runtime(runtime: &Path) -> Result<File> {
        match DirBuilder::new().mode(0o700).create(runtime) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(error) => {
                return Err(error).context("Could not create the Wi-Fi runtime directory.");
            }
        }
        let metadata = fs::symlink_metadata(runtime)?;
        ensure!(
            metadata.is_dir()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o077 == 0,
            "The Wi-Fi runtime directory must be private."
        );
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o600)
            .open(runtime.join("connection.lock"))?;
        ensure!(
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
            "Another Wi-Fi operation is in progress."
        );
        // Both the framebuffer and serial consoles can run TOBI.
        Ok(lock)
    }

    struct Control {
        socket: UnixDatagram,
        path: PathBuf,
    }

    impl Control {
        fn open(runtime: &Path, name: &str) -> Result<Self> {
            let path = runtime.join(format!("{name}-{}", std::process::id()));
            // The runtime lock makes rebinding a stale socket safe.
            match fs::remove_file(&path) {
                Ok(()) => (),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => {
                    return Err(error).context("Could not clear the Wi-Fi control socket.");
                }
            }
            let control = Self {
                socket: UnixDatagram::bind(&path)?,
                path,
            };
            control.socket.set_read_timeout(Some(CONTROL_TIMEOUT))?;
            control.socket.set_write_timeout(Some(CONTROL_TIMEOUT))?;
            Ok(control)
        }

        fn connect(&self, runtime: &Path, iface: &str) -> Result<()> {
            self.socket.connect(runtime.join(iface))?;
            ensure!(
                self.request("PING")?.trim() == "PONG",
                "Wi-Fi authentication is unresponsive."
            );
            Ok(())
        }

        fn request(&self, command: &str) -> Result<String> {
            // Do not include command contents in errors. SET_NETWORK can contain a password.
            self.socket
                .send(command.as_bytes())
                .context("Could not send a Wi-Fi control request.")?;
            let mut response = [0; 4096];
            let count = self
                .socket
                .recv(&mut response)
                .context("Wi-Fi control stopped responding.")?;
            Ok(String::from_utf8_lossy(&response[..count]).into_owned())
        }

        fn accept(&self, command: &str, action: &str) -> Result<()> {
            ensure!(
                self.request(command)?.trim() == "OK",
                "Wi-Fi rejected {action}."
            );
            Ok(())
        }
    }

    impl Drop for Control {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
        }
    }

    fn connect_network(
        control: &Control,
        iface: &str,
        ssid: &str,
        password: Option<&str>,
    ) -> Result<Ipv4Addr> {
        let known = control.request("LIST_NETWORKS")?;
        let previous: Vec<_> = known
            .lines()
            .skip(1)
            .filter_map(|line| line.split('\t').next()?.parse::<u32>().ok())
            .collect();
        let active = known.lines().skip(1).find_map(|line| {
            if line.rsplit('\t').next()?.contains("[CURRENT]") {
                line.split('\t').next()?.parse::<u32>().ok()
            } else {
                None
            }
        });
        let id = control
            .request("ADD_NETWORK")?
            .trim()
            .parse::<u32>()
            .context("Could not create a Wi-Fi profile.")?;
        if let Err(error) = configure(control, id, ssid, password) {
            let _ = control.request(&format!("REMOVE_NETWORK {id}"));
            return Err(error);
        }

        let mut dhcp_started = false;
        let result = (|| {
            control.accept(&format!("SELECT_NETWORK {id}"), "the selected profile")?;
            wait_for_association(control, id, ASSOCIATION)?;
            // The DHCP hook deconfigures IPv4 before obtaining the new lease.
            dhcp_started = true;
            acquire_address(control, iface, id, DHCP)
        })();
        if result.is_ok() {
            for old in previous {
                let _ = control.request(&format!("REMOVE_NETWORK {old}"));
            }
        } else {
            let _ = control.request(&format!("REMOVE_NETWORK {id}"));
            if dhcp_started {
                let _ = clear_address(iface);
            }
            if let Some(old) = active {
                let restored =
                    control.accept(&format!("SELECT_NETWORK {old}"), "the previous profile");
                if restored.is_ok()
                    && dhcp_started
                    && wait_for_association(control, old, Duration::from_secs(8)).is_ok()
                {
                    let _ = acquire_address(control, iface, old, Duration::from_secs(12));
                }
            }
        }
        result
    }

    fn configure(control: &Control, id: u32, ssid: &str, password: Option<&str>) -> Result<()> {
        let set = |field: &str, value: &str, action: &str| {
            control.accept(&format!("SET_NETWORK {id} {field} {value}"), action)
        };
        set("ssid", &hex::encode(ssid), "the network name")?;
        set("scan_ssid", "1", "network discovery")?;
        let Some(password) = password else {
            return set("key_mgmt", "NONE", "open-network authentication");
        };
        set("proto", "RSN", "WPA2/WPA3 authentication")?;
        let algorithms = control.request("GET_CAPABILITY key_mgmt")?;
        let auth = control.request("GET_CAPABILITY auth_alg")?;
        if algorithms
            .split_ascii_whitespace()
            .chain(auth.split_ascii_whitespace())
            .any(|value| value == "SAE")
        {
            let _ = control.request("SET sae_pwe 2");
            set(
                "key_mgmt",
                "SAE WPA-PSK",
                "WPA2/WPA3 Personal authentication",
            )?;
            set("ieee80211w", "1", "protected management frame support")?;
        } else {
            set("key_mgmt", "WPA-PSK", "WPA2 Personal authentication")?;
        }
        // The control protocol's PSK parser takes the bytes between the first
        // and last quote literally. The validation above rejects line breaks.
        let command = Zeroizing::new(format!("SET_NETWORK {id} psk \"{password}\""));
        control.accept(&command, "the Wi-Fi password")
    }

    fn connected_status(control: &Control, id: u32) -> Result<Option<String>> {
        let response = control.request("STATUS")?;
        let completed = response.lines().any(|line| line == "wpa_state=COMPLETED");
        let selected = response.lines().any(|line| {
            line.strip_prefix("id=")
                .and_then(|id| id.parse::<u32>().ok())
                == Some(id)
        });
        Ok((completed && selected).then_some(response))
    }

    fn wait_for_association(control: &Control, id: u32, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if connected_status(control, id)?.is_some() {
                return Ok(());
            }
            thread::sleep(POLL);
        }
        bail!("Could not join Wi-Fi. Check the network name, password, and signal.")
    }

    fn acquire_address(
        control: &Control,
        iface: &str,
        id: u32,
        timeout: Duration,
    ) -> Result<Ipv4Addr> {
        // The supplicant keeps Wi-Fi associated after this initial DHCP request.
        let mut dhcp = Command::new("udhcpc");
        dhcp.args([
            "-f", "-i", iface, "-q", "-n", "-t", "5", "-T", "3", "-s", DHCP_HOOK,
        ]);
        run_bounded(&mut dhcp, timeout).context("Connected to Wi-Fi but DHCP did not complete.")?;
        connected_status(control, id)?
            .as_deref()
            .and_then(|status| {
                status
                    .lines()
                    .find_map(|line| line.strip_prefix("ip_address="))
            })
            .and_then(|ip| ip.parse::<Ipv4Addr>().ok())
            .filter(|ip| !ip.is_unspecified() && !ip.is_loopback() && !ip.is_link_local())
            .context("Connected to Wi-Fi but it has no usable IPv4 address.")
    }

    fn clear_address(iface: &str) -> Result<()> {
        run_bounded(
            Command::new(DHCP_HOOK)
                .arg("deconfig")
                .env("interface", iface),
            STARTUP,
        )
        .context("Could not clear the previous Wi-Fi address.")
    }

    #[cfg(test)]
    #[test]
    fn scan_joins_a_busy_adapter_and_waits_for_its_own_results() -> Result<()> {
        let runtime = tempfile::tempdir()?;
        let iface = "wlan0";
        let daemon = UnixDatagram::bind(runtime.path().join(iface))?;
        daemon.set_read_timeout(Some(Duration::from_secs(3)))?;
        let fake_daemon = thread::spawn(move || {
            let mut buffer = [0; 128];
            let mut request = |command: &str| {
                let (len, peer) = daemon.recv_from(&mut buffer).expect("control request");
                assert_eq!(&buffer[..len], command.as_bytes());
                peer.as_pathname()
                    .expect("control socket path")
                    .to_path_buf()
            };
            let send =
                |message: &str, peer: &Path| daemon.send_to(message.as_bytes(), peer).unwrap();
            let client = request("PING");
            send("PONG\n", &client);
            let events = request("PING");
            send("PONG\n", &events);
            assert_eq!(request("ATTACH"), events);
            send("OK\n", &events);
            assert_eq!(request("SCAN TYPE=ONLY use_id=1"), client);
            send("FAIL-BUSY\n", &client);
            send("<3>CTRL-EVENT-SCAN-RESULTS id=1", &events);
            assert_eq!(request("SCAN TYPE=ONLY use_id=1"), client);
            send("<3>CTRL-EVENT-SCAN-RESULTS id=2", &events);
            send("2\n", &client);
            assert_eq!(request("BSS FIRST MASK=1881"), client);
            send("id=20\nlevel=-48\nflags=[ESS]\nssid=Guest\n", &client);
            assert_eq!(request("BSS NEXT-20 MASK=1881"), client);
            send("FAIL\n", &client);
            assert_eq!(request("DETACH"), events);
        });
        let control = Control::open(runtime.path(), "client")?;
        control.connect(runtime.path(), iface)?;
        let networks = scan_networks(&control, runtime.path(), iface)?;
        fake_daemon.join().expect("mock supplicant fixture");
        assert_eq!(networks.len(), 1);
        assert_eq!(networks[0].ssid, "Guest");
        assert_eq!(networks[0].security, super::Security::Open);
        Ok(())
    }

    fn run_bounded(command: &mut Command, timeout: Duration) -> Result<()> {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()?;
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    ensure!(status.success(), "Network command exited with {status}.");
                    return Ok(());
                }
                Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
                _ => {
                    // Stop any DHCP hook along with its client before cleanup.
                    unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
                    let _ = child.wait();
                    bail!("Network command did not complete before its deadline.");
                }
            }
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn scan_completed(event: &str, scan_id: u32) -> bool {
    let Some((_, data)) = event.split_once('>') else {
        return false;
    };
    let mut fields = data.split_ascii_whitespace();
    fields.next() == Some("CTRL-EVENT-SCAN-RESULTS")
        && fields
            .any(|field| field.strip_prefix("id=").and_then(|id| id.parse().ok()) == Some(scan_id))
}

#[cfg(any(target_os = "linux", test))]
fn parse_access_point(response: &str) -> Option<Network> {
    let field = |prefix| response.lines().find_map(|line| line.strip_prefix(prefix));
    let ssid = decode_ssid(field("ssid=")?)?;
    let signal_dbm = field("level=")?.parse().ok()?;
    let security = security_from_flags(field("flags=")?);
    Some(Network {
        ssid,
        signal_dbm,
        security,
    })
}

#[cfg(any(target_os = "linux", test))]
fn decode_ssid(encoded: &str) -> Option<String> {
    let mut bytes = encoded.bytes();
    let mut decoded = Vec::with_capacity(32);
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'\\' {
            match bytes.next()? {
                b'\\' => b'\\',
                b'"' => b'"',
                b'x' => {
                    let high = char::from(bytes.next()?).to_digit(16)? as u8;
                    let low = char::from(bytes.next()?).to_digit(16)? as u8;
                    high * 16 + low
                }
                _ => return None,
            }
        } else {
            byte
        };
        if decoded.len() == 32 {
            return None;
        }
        decoded.push(byte);
    }
    // Keep only names that the existing text input and terminal can represent safely.
    let ssid = String::from_utf8(decoded).ok()?;
    (!ssid.is_empty() && !ssid.chars().any(char::is_control)).then_some(ssid)
}

#[cfg(any(target_os = "linux", test))]
fn security_from_flags(flags: &str) -> Security {
    if !flags.contains("[ESS]") || flags.contains("[IBSS]") || flags.contains("[MESH]") {
        return Security::Unsupported;
    }
    let capabilities = || {
        flags
            .split_terminator(']')
            .filter_map(|part| part.strip_prefix('['))
    };
    if capabilities().any(|part| {
        part.strip_prefix("WPA2-").is_some_and(|suite| {
            suite.split('+').any(|component| {
                matches!(component, "PSK" | "SAE")
                    || component
                        .strip_prefix("PSK-")
                        .is_some_and(|rest| !rest.starts_with("SHA256"))
                    || component
                        .strip_prefix("SAE-")
                        .is_some_and(|rest| !rest.starts_with("EXT-KEY"))
            })
        })
    }) {
        Security::Personal
    } else if capabilities().all(|part| {
        matches!(
            part,
            "ESS" | "WPS" | "WPS-PBC" | "WPS-PIN" | "WPS-AUTH" | "P2P"
        )
    }) {
        Security::Open
    } else {
        Security::Unsupported
    }
}

#[cfg(any(target_os = "linux", test))]
fn sort_and_dedup(networks: Vec<Network>) -> Vec<Network> {
    use std::cmp::Reverse;
    use std::collections::BTreeMap;

    let mut strongest = BTreeMap::<_, i32>::new();
    for network in networks {
        strongest
            .entry((network.ssid, network.security))
            .and_modify(|signal| *signal = (*signal).max(network.signal_dbm))
            .or_insert(network.signal_dbm);
    }
    let mut known: Vec<_> = strongest
        .into_iter()
        .map(|((ssid, security), signal_dbm)| Network {
            ssid,
            signal_dbm,
            security,
        })
        .collect();
    // Map order provides a stable SSID/security tie-breaker.
    known.sort_by_key(|network| Reverse(network.signal_dbm));
    known
}

#[cfg(test)]
mod tests {
    use super::{Security, parse_access_point, scan_completed, sort_and_dedup, validate};

    #[test]
    fn scan_rows_preserve_names_deduplicate_radio_entries_and_keep_detected_security() {
        let row = |signal, flags, ssid| {
            parse_access_point(&format!(
                "id=1\nlevel={signal}\nflags={flags}\nssid={ssid}\n"
            ))
        };
        let ssid = r#" Caf\xc3\xa9\x20\"lab\\ "#;
        let networks = sort_and_dedup(
            [
                row(-65, "[WPA2-PSK-CCMP][ESS]", ssid),
                row(-40, "[WPA2-PSK+SAE-CCMP][ESS]", ssid),
                row(-48, "[ESS][WPS-PBC]", ssid),
                row(-50, "[WPA2-EAP-CCMP][ESS]", "Enterprise"),
                row(-57, "[WPA2-OWE-CCMP][ESS]", "Enhanced open"),
                row(-70, "[OWE-TRANS-OPEN][ESS]", "Transition"),
                row(-80, "[WEP][ESS]", "Old"),
                row(-82, "[WPA-PSK-TKIP][ESS]", "Legacy WPA"),
                row(-35, "[ESS]", ""),
                row(-36, "[ESS]", r#"bad\x1b[2J"#),
                row(-37, "[ESS]", r#"bad\xff"#),
            ]
            .into_iter()
            .flatten()
            .collect(),
        );
        assert_eq!(networks.len(), 7);
        assert_eq!(networks[0].ssid, " Café \"lab\\ ");
        assert_eq!(networks[0].security, Security::Personal);
        assert_eq!(networks[0].signal_dbm, -40);
        assert_eq!(networks[1].ssid, networks[0].ssid);
        assert_eq!(networks[1].security, Security::Open);
        assert!(
            networks[2..]
                .iter()
                .all(|network| network.security == Security::Unsupported)
        );
    }

    #[test]
    fn only_completes_on_the_requested_scan_result() {
        assert!(scan_completed("<3>CTRL-EVENT-SCAN-RESULTS id=4\n", 4));
        assert!(!scan_completed("<3>CTRL-EVENT-SCAN-RESULTS id=41", 4));
        assert!(!scan_completed("<3>CTRL-EVENT-SCAN-RESULTS", 4));
        assert!(!scan_completed("<3>CTRL-EVENT-SCAN-STARTED id=4", 4));
    }

    #[test]
    fn wifi_credentials_are_checked_in_bytes_and_never_in_errors() {
        assert!(validate("café", Some(r#" leading\"password "#)).is_ok());
        assert!(validate("open network", None).is_ok());
        assert!(validate(&"é".repeat(17), None).is_err());
        let invalid = "password\nSET_NETWORK";
        let error = validate("network", Some(invalid)).unwrap_err().to_string();
        assert!(!error.contains(invalid));
        assert!(validate("", None).is_err());
    }
}
