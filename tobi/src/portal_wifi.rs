//! Asynchronous Wi-Fi operations for clients of the board's setup access point.
use std::io::Read;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::wifi::{self, Network, Security};

#[derive(Clone, Default)]
pub struct PortalWifi {
    job: Arc<Mutex<Job>>,
}

#[derive(Default)]
struct Job {
    phase: Phase,
    networks: Vec<Network>,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Scanning,
    Scanned,
    Joining,
    Ready,
    Error(String),
}

enum Completed {
    Scan(Vec<Network>),
    Join,
}

impl PortalWifi {
    pub fn status(&self) -> Value {
        let job = self.job.lock().unwrap_or_else(|poison| poison.into_inner());
        let state = match job.phase {
            Phase::Idle => "idle",
            Phase::Scanning => "scanning",
            Phase::Scanned => "scanned",
            Phase::Joining => "joining",
            Phase::Ready => "ready",
            Phase::Error(_) => "error",
        };
        let networks: Vec<_> = job
            .networks
            .iter()
            .map(|row| {
                let security = match row.security {
                    Security::Open => "open",
                    Security::Personal => "personal",
                    Security::Unsupported => "unsupported",
                };
                json!({ "ssid": row.ssid, "security": security, "signal": row.signal_dbm })
            })
            .collect();
        let mut status = json!({ "state": state, "networks": networks });
        if let Phase::Error(message) = &job.phase {
            status["message"] = json!(message);
        }
        if !matches!(job.phase, Phase::Joining) {
            let ip = std::fs::read_to_string("/run/tobi-station-address")
                .ok()
                .and_then(|raw| raw.trim().parse::<Ipv4Addr>().ok());
            if let Some(ip) = ip {
                status["address"] = json!(ip.to_string());
            }
        }
        status
    }

    pub fn scan(&self) -> Result<()> {
        ensure!(
            concurrent_ap(),
            "This adapter shares its radio with the setup AP. Enter the network name manually."
        );
        self.start(Phase::Scanning, || {
            wifi::scan_for_portal().map(Completed::Scan)
        })
    }

    pub fn join(&self, ssid: String, password: Zeroizing<String>, open: bool) -> Result<()> {
        ensure!(
            !open || password.is_empty(),
            "An open network does not use a password."
        );
        wifi::validate(&ssid, (!open).then_some(password.as_str()))?;
        self.start(Phase::Joining, move || {
            if !concurrent_ap() {
                // Let the HTTP handler send its response and reconnection instructions
                // before releasing an adapter that cannot host both roles.
                std::thread::sleep(Duration::from_secs(1));
            }
            wifi::connect(None, &ssid, (!open).then_some(password.as_str()))?;
            // Wake each local console's deferred catalog fetch after the normal
            // bounded clock sync. The DHCP address is visible during this step.
            let _ = std::process::Command::new("/usr/share/tobi/sync-clock").status();
            let _ = std::fs::write(crate::app::PORTAL_NETWORK_READY, b"ready\n");
            Ok(Completed::Join)
        })
    }

    fn start(
        &self,
        phase: Phase,
        work: impl FnOnce() -> Result<Completed> + Send + 'static,
    ) -> Result<()> {
        let mut job = self.job.lock().unwrap_or_else(|poison| poison.into_inner());
        ensure!(
            !matches!(job.phase, Phase::Scanning | Phase::Joining),
            "Another Wi-Fi operation is in progress."
        );
        job.phase = phase;
        let state = Arc::clone(&self.job);
        let worker = std::thread::Builder::new()
            .name("tobi-portal-wifi".into())
            .spawn(move || {
                let result = work();
                let mut job = state.lock().unwrap_or_else(|poison| poison.into_inner());
                job.phase = match result {
                    Ok(Completed::Scan(mut networks)) => {
                        // Results are already sorted by signal strength.
                        networks.truncate(256);
                        job.networks = networks;
                        Phase::Scanned
                    }
                    Ok(Completed::Join) => Phase::Ready,
                    Err(error) => Phase::Error(error.to_string()),
                };
            });
        if let Err(error) = worker {
            job.phase = Phase::Error("Could not start Wi-Fi setup.".into());
            return Err(error).context("Could not start Wi-Fi setup.");
        }
        Ok(())
    }
}

pub(crate) fn concurrent_ap() -> bool {
    // The supervisor writes the serving interface on the first line.
    let mut prefix = [0; 9];
    std::fs::File::open("/run/tobi-ap/active")
        .and_then(|mut file| file.read_exact(&mut prefix))
        .is_ok()
        && &prefix == b"tobi-ap0\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    fn wait_for(controller: &PortalWifi, state: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let value = controller.status();
            if value["state"] == state {
                return value;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {state}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn concurrent_requests_share_one_bounded_scan_and_recover_from_failure() -> Result<()> {
        let controller = PortalWifi::default();
        let (release, hold) = mpsc::channel();
        controller.start(Phase::Scanning, move || {
            hold.recv_timeout(Duration::from_secs(2))?;
            Ok(Completed::Scan(vec![
                Network {
                    ssid: "Lab".into(),
                    security: Security::Personal,
                    signal_dbm: -39,
                };
                300
            ]))
        })?;
        assert!(
            controller
                .clone()
                .start(Phase::Joining, || Ok(Completed::Join))
                .is_err()
        );
        release.send(())?;
        let scanned = wait_for(&controller, "scanned");
        assert_eq!(scanned["networks"].as_array().unwrap().len(), 256);
        assert_eq!(
            scanned["networks"][0],
            json!({"ssid":"Lab", "signal":-39, "security":"personal"})
        );
        controller.start(Phase::Joining, || anyhow::bail!("Association failed"))?;
        assert_eq!(
            wait_for(&controller, "error")["message"],
            "Association failed"
        );
        controller.start(Phase::Joining, || Ok(Completed::Join))?;
        wait_for(&controller, "ready");
        Ok(())
    }

    #[test]
    fn invalid_credentials_are_rejected_before_scheduling_and_never_echoed() {
        let controller = PortalWifi::default();
        for open in [false, true] {
            let secret = "sample";
            let error = controller
                .join("Lab".into(), Zeroizing::new(secret.into()), open)
                .unwrap_err();
            assert!(!error.to_string().contains(secret));
            assert_eq!(controller.status()["state"], "idle");
        }
    }
}
