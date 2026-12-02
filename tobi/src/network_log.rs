use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::Command;

pub const NETWORK_LOG_PATH: &str = "/run/tobi-network.log";
const MAX_LOG_BYTES: u64 = 64 * 1024;

pub fn capture() -> String {
    let mut text = String::from("=== Live network diagnostics ===\n");
    if let Some(network) = crate::network::read() {
        text.push_str(&network.diagnostics());
    }
    for (title, args) in [
        ("Link details", vec!["-details", "link", "show"]),
        ("IPv4 addresses", vec!["-4", "addr", "show"]),
        ("Routes", vec!["route", "show"]),
    ] {
        text.push_str(&format!("\n{title}:\n"));
        match Command::new("ip").args(args).output() {
            Ok(output) => {
                text.push_str(&String::from_utf8_lossy(&output.stdout));
                text.push_str(&String::from_utf8_lossy(&output.stderr));
                if !output.status.success() {
                    text.push_str(&format!("ip exited with {}\n", output.status));
                }
            }
            Err(error) => text.push_str(&format!("ip unavailable: {error}\n")),
        }
    }
    text.push_str("\nDNS configuration:\n");
    match std::fs::read_to_string("/etc/resolv.conf") {
        Ok(dns) => text.push_str(&dns),
        Err(error) => text.push_str(&format!("DNS configuration unavailable: {error}\n")),
    }
    text.push_str(&format!("\n=== Boot network log: {NETWORK_LOG_PATH} ===\n"));
    text.push_str(&read_log(Path::new(NETWORK_LOG_PATH)));
    for (title, path) in [
        ("Wi-Fi driver startup", "/run/tobi-wifi-init.log"),
        ("Setup Wi-Fi AP log", "/run/tobi-ap.log"),
    ] {
        let path = Path::new(path);
        if path.metadata().is_ok_and(|metadata| metadata.len() > 0) {
            text.push_str(&format!("\n=== {title} ===\n"));
            text.push_str(&read_log(path));
        }
    }
    #[cfg(target_os = "linux")]
    if let Ok(output) = Command::new("dmesg").output() {
        let messages = String::from_utf8_lossy(&output.stdout);
        let relevant = messages
            .lines()
            .filter(|line| {
                let lower = line.to_ascii_lowercase();
                [
                    "cpsw", "mdio", "ethernet", "icssg", "phy", "eth0", "eth1", "end0", "link is",
                    "cc33", "sdio", "cfg80211", "wlan",
                ]
                .iter()
                .any(|word| lower.contains(word))
            })
            .collect::<Vec<_>>();
        if !relevant.is_empty() {
            text.push_str("\n=== Recent network kernel messages ===\n");
            for line in relevant.iter().skip(relevant.len().saturating_sub(80)) {
                text.push_str(line);
                text.push('\n');
            }
        }
    }
    sanitize(&text)
}

fn read_log(path: &Path) -> String {
    let result = (|| -> std::io::Result<String> {
        let mut file = File::open(path)?;
        let length = file.metadata()?.len();
        let truncated = length > MAX_LOG_BYTES;
        if truncated {
            file.seek(SeekFrom::Start(length - MAX_LOG_BYTES))?;
        }
        let mut bytes = Vec::new();
        file.take(MAX_LOG_BYTES).read_to_end(&mut bytes)?;
        let contents = String::from_utf8_lossy(&bytes);
        if truncated {
            // Skip the partial line at the beginning of the bounded tail.
            let tail = contents
                .split_once('\n')
                .map_or(contents.as_ref(), |(_, tail)| tail);
            Ok(format!("[Showing the last 64 KiB of the boot log]\n{tail}"))
        } else if contents.is_empty() {
            Ok("The boot network log is empty.\n".to_string())
        } else {
            Ok(contents.into_owned())
        }
    })();
    match result {
        Ok(text) => sanitize(&text),
        Err(error) => format!("Boot network log unavailable: {error}\n"),
    }
}

fn sanitize(text: &str) -> String {
    let mut clean = String::new();
    for ch in text.chars() {
        match ch {
            '\n' => clean.push('\n'),
            '\t' => clean.push_str("    "),
            '\r' => {}
            ch if ch.is_control() => clean.push_str(&format!("\\u{{{:x}}}", ch as u32)),
            ch => clean.push(ch),
        }
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_empty_and_large_logs_are_readable_without_a_shell() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("network.log");
        assert!(read_log(&path).contains("unavailable"));
        std::fs::write(&path, []).unwrap();
        assert!(read_log(&path).contains("empty"));
        std::fs::write(
            &path,
            format!("{}\nDHCP lease acquired\n", "old line\n".repeat(12000)),
        )
        .unwrap();
        let text = read_log(&path);
        assert!(text.contains("last 64 KiB"));
        assert!(text.ends_with("DHCP lease acquired\n"));
        assert!(text.len() < 66 * 1024);
    }

    #[test]
    fn log_control_sequences_cannot_clear_or_reprogram_the_terminal() {
        assert_eq!(
            sanitize("DHCP\tfailed\r\n\x1b[2J\x07"),
            "DHCP    failed\n\\u{1b}[2J\\u{7}"
        );
    }
}
