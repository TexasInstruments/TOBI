//! Kernel link evidence, kept separate from DHCP/catalog reachability.
#[cfg(target_os = "linux")]
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkState {
    Up,
    Down,
    Unknown,
    Missing,
}

#[derive(Clone, Debug)]
pub struct EthernetPort {
    pub name: String,
    pub flags: Option<u32>,
    pub carrier: Option<bool>,
    pub operstate: Option<String>,
    pub ipv4: Option<String>,
    pub driver: Option<String>,
}

impl EthernetPort {
    pub fn admin_up(&self) -> Option<bool> {
        self.flags.map(|flags| flags & 1 != 0)
    }

    pub fn link(&self) -> LinkState {
        if self.carrier == Some(true) {
            return LinkState::Up;
        }
        // A disabled interface cannot report PHY carrier reliably. Do not
        // present this, or a failed read, as an unplugged Ethernet cable.
        if self.admin_up() == Some(false) {
            return LinkState::Unknown;
        }
        if let Some(carrier) = self.carrier {
            return if carrier {
                LinkState::Up
            } else {
                LinkState::Down
            };
        }
        if self.flags.is_some_and(|flags| flags & 0x10000 != 0) {
            return LinkState::Up;
        }
        match self.operstate.as_deref() {
            Some("up" | "dormant") => LinkState::Up,
            Some("down" | "lowerlayerdown") if self.admin_up() == Some(true) => LinkState::Down,
            _ => LinkState::Unknown,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct NetworkSnapshot {
    pub ports: Vec<EthernetPort>,
    pub errors: Vec<String>,
}

impl NetworkSnapshot {
    fn best_port(&self) -> Option<&EthernetPort> {
        self.ports.iter().max_by_key(|port| {
            let link = match port.link() {
                LinkState::Up => 2,
                LinkState::Unknown => 1,
                _ => 0,
            };
            (port.admin_up() != Some(false), link, port.ipv4.is_some())
        })
    }

    pub fn link(&self) -> LinkState {
        self.best_port().map_or_else(
            || {
                if self.errors.is_empty() {
                    LinkState::Missing
                } else {
                    LinkState::Unknown
                }
            },
            EthernetPort::link,
        )
    }

    pub fn address(&self) -> Option<(String, String)> {
        let port = self.best_port()?;
        if port.link() == LinkState::Down || port.admin_up() == Some(false) {
            return None;
        }
        Some((port.name.clone(), port.ipv4.clone()?))
    }

    pub fn summary(&self) -> String {
        let Some(port) = self.best_port() else {
            return if self.errors.is_empty() {
                "no Ethernet interface detected"
            } else {
                "Ethernet status unavailable"
            }
            .to_string();
        };
        match port.link() {
            LinkState::Up if port.admin_up() == Some(false) => {
                format!("link up ({}, interface disabled)", port.name)
            }
            LinkState::Up => match port.ipv4.as_deref() {
                Some(ip) => format!("connected ({} {ip})", port.name),
                None => format!("link up ({}, waiting for DHCP)", port.name),
            },
            LinkState::Down => format!(
                "not connected ({}, no carrier)",
                self.ports
                    .iter()
                    .map(|port| port.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            _ if port.admin_up() == Some(false) => {
                format!("link unknown ({}, interface disabled)", port.name)
            }
            _ => format!("link unknown ({}, carrier unavailable)", port.name),
        }
    }

    pub fn diagnostics(&self) -> String {
        let mut output = format!("Ethernet: {}\n", self.summary());
        for port in &self.ports {
            output.push_str(&format!(
                "{}: admin={} carrier={} operstate={} flags={} IPv4={} driver={}\n",
                port.name,
                match port.admin_up() {
                    Some(true) => "up",
                    Some(false) => "down",
                    None => "unavailable",
                },
                match port.carrier {
                    Some(true) => "1",
                    Some(false) => "0",
                    None => "unavailable",
                },
                port.operstate.as_deref().unwrap_or("unavailable"),
                port.flags
                    .map(|flags| format!("0x{flags:x}"))
                    .unwrap_or_else(|| "unavailable".into()),
                port.ipv4.as_deref().unwrap_or("none"),
                port.driver.as_deref().unwrap_or("unavailable"),
            ));
        }
        for error in &self.errors {
            output.push_str(&format!("{error}\n"));
        }
        output
    }
}

#[cfg(target_os = "linux")]
pub fn read() -> Option<NetworkSnapshot> {
    use std::ffi::CStr;
    use std::fs;
    use std::path::Path;

    #[derive(Default)]
    struct KernelInterface {
        flags: u32,
        ethernet: bool,
        ipv4: Option<String>,
    }
    struct Addresses(*mut libc::ifaddrs);
    impl Drop for Addresses {
        fn drop(&mut self) {
            unsafe { libc::freeifaddrs(self.0) };
        }
    }
    let mut interfaces = BTreeMap::<String, KernelInterface>::new();
    let mut snapshot = NetworkSnapshot::default();
    let mut head = std::ptr::null_mut();
    // getifaddrs obtains IFF_LOWER_UP from rtnetlink, independent of sysfs
    // carrier readability and of whether the ip command is installed.
    if unsafe { libc::getifaddrs(&mut head) } == 0 {
        let addresses = Addresses(head);
        let mut current = addresses.0;
        while !current.is_null() {
            let entry = unsafe { &*current };
            if !entry.ifa_name.is_null() {
                let name = unsafe { CStr::from_ptr(entry.ifa_name) }
                    .to_string_lossy()
                    .into_owned();
                let interface = interfaces.entry(name).or_default();
                interface.flags = entry.ifa_flags;
                if !entry.ifa_addr.is_null() {
                    match unsafe { (*entry.ifa_addr).sa_family } as i32 {
                        libc::AF_PACKET => {
                            let address = unsafe { &*entry.ifa_addr.cast::<libc::sockaddr_ll>() };
                            interface.ethernet = address.sll_hatype == 1;
                        }
                        libc::AF_INET => {
                            let address = unsafe { &*entry.ifa_addr.cast::<libc::sockaddr_in>() };
                            let ip =
                                std::net::Ipv4Addr::from(address.sin_addr.s_addr.to_ne_bytes());
                            if !ip.is_loopback() && !ip.is_unspecified() {
                                interface.ipv4 = Some(ip.to_string());
                            }
                        }
                        _ => {}
                    }
                }
            }
            current = entry.ifa_next;
        }
    } else {
        snapshot.errors.push(format!(
            "Kernel interface query failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut names = interfaces
        .keys()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    match fs::read_dir("/sys/class/net") {
        Ok(entries) => names.extend(
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned()),
        ),
        Err(error) => snapshot
            .errors
            .push(format!("Network sysfs unavailable: {error}")),
    }
    for name in names {
        let path = Path::new("/sys/class/net").join(&name);
        if path.join("wireless").exists()
            || path.join("phy80211").exists()
            || (!likely_ethernet(&name) && !path.join("device").exists())
        {
            continue;
        }
        let text = |attribute: &str| {
            fs::read_to_string(path.join(attribute))
                .ok()
                .map(|value| value.trim().to_string())
        };
        let kernel = interfaces.get(&name);
        if !kernel.is_some_and(|interface| interface.ethernet)
            && text("type").as_deref() != Some("1")
        {
            continue;
        }
        let flags = kernel
            .map(|interface| interface.flags)
            .or_else(|| u32::from_str_radix(text("flags")?.trim_start_matches("0x"), 16).ok());
        snapshot.ports.push(EthernetPort {
            name,
            flags,
            carrier: match text("carrier").as_deref() {
                Some("1") => Some(true),
                Some("0") => Some(false),
                _ => None,
            },
            operstate: text("operstate"),
            ipv4: kernel.and_then(|interface| interface.ipv4.clone()),
            driver: fs::read_link(path.join("device/driver"))
                .ok()
                .and_then(|path| {
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                }),
        });
    }
    Some(snapshot)
}

#[cfg(not(target_os = "linux"))]
pub fn read() -> Option<NetworkSnapshot> {
    None
}

#[cfg(any(target_os = "linux", test))]
fn likely_ethernet(name: &str) -> bool {
    name != "lo"
        && ![
            "wl", "docker", "veth", "br", "tun", "tap", "dummy", "gre", "erspan", "vxlan",
            "geneve", "ip6tnl",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port(
        name: &str,
        flags: u32,
        carrier: Option<bool>,
        state: &str,
        ip: Option<&str>,
    ) -> EthernetPort {
        EthernetPort {
            name: name.into(),
            flags: Some(flags),
            carrier,
            operstate: Some(state.into()),
            ipv4: ip.map(String::from),
            driver: None,
        }
    }

    #[test]
    fn kernel_lower_up_survives_unavailable_carrier_and_unknown_operstate() {
        let snapshot = NetworkSnapshot {
            ports: vec![port("end0", 0x10001, None, "unknown", Some("192.168.1.5"))],
            errors: vec![],
        };
        assert_eq!(snapshot.link(), LinkState::Up);
        assert_eq!(snapshot.summary(), "connected (end0 192.168.1.5)");
        assert!(snapshot.diagnostics().contains("carrier=unavailable"));
    }

    #[test]
    fn unknown_and_disabled_links_are_not_reported_as_unplugged() {
        for port in [
            port("eth0", 0, None, "down", None),
            port("eth1", 1, None, "unknown", None),
        ] {
            assert_eq!(port.link(), LinkState::Unknown);
            let snapshot = NetworkSnapshot {
                ports: vec![port],
                errors: vec![],
            };
            assert!(!snapshot.summary().starts_with("not connected"));
        }
        let mixed = NetworkSnapshot {
            ports: vec![
                port("eth0", 1, Some(false), "down", None),
                port("eth1", 0, None, "down", None),
            ],
            errors: vec![],
        };
        assert_eq!(mixed.link(), LinkState::Down);
        assert_eq!(mixed.best_port().unwrap().name, "eth0");
    }

    #[test]
    fn second_connected_port_with_ip_wins_over_first_without_address() {
        let snapshot = NetworkSnapshot {
            ports: vec![
                port("eth0", 1, Some(true), "up", None),
                port("eth1", 1, Some(true), "up", Some("10.1.2.3")),
            ],
            errors: vec![],
        };
        assert_eq!(snapshot.address(), Some(("eth1".into(), "10.1.2.3".into())));
        assert_eq!(snapshot.summary(), "connected (eth1 10.1.2.3)");
    }

    #[test]
    fn stale_ipv4_does_not_make_a_known_down_port_connected() {
        let snapshot = NetworkSnapshot {
            ports: vec![port("eth0", 1, Some(false), "down", Some("10.1.2.3"))],
            errors: vec![],
        };
        assert_eq!(snapshot.link(), LinkState::Down);
        assert_eq!(snapshot.address(), None);
    }

    #[test]
    fn missing_interfaces_and_up_without_dhcp_are_distinct() {
        assert_eq!(NetworkSnapshot::default().link(), LinkState::Missing);
        assert_eq!(
            NetworkSnapshot {
                ports: vec![],
                errors: vec!["query failed".into()]
            }
            .link(),
            LinkState::Unknown
        );
        assert_eq!(
            NetworkSnapshot::default().summary(),
            "no Ethernet interface detected"
        );
        let snapshot = NetworkSnapshot {
            ports: vec![port("eth0", 1, Some(true), "up", None)],
            errors: vec![],
        };
        assert_eq!(snapshot.link(), LinkState::Up);
        assert!(snapshot.summary().contains("waiting for DHCP"));
        assert!(likely_ethernet("end0"));
        assert!(!likely_ethernet("wlan0"));
        assert!(!likely_ethernet("veth0"));
        assert!(!likely_ethernet("gretap0"));
        assert!(!likely_ethernet("erspan0"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reads_live_kernel_interfaces_without_ip_command() {
        let snapshot = read().unwrap();
        assert!(snapshot.errors.is_empty(), "{:?}", snapshot.errors);
    }
}
