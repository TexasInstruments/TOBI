//! One-shot network time bootstrap for the initramfs. The caller bounds the
//! whole process, including DNS resolution, before retrying HTTPS downloads.

use anyhow::Result;

#[cfg(target_os = "linux")]
pub fn synchronize() -> Result<()> {
    linux::synchronize()
}

#[cfg(not(target_os = "linux"))]
pub fn synchronize() -> Result<()> {
    anyhow::bail!("Network clock synchronization requires Linux.");
}

#[cfg(any(target_os = "linux", test))]
mod sntp {
    use anyhow::{Context, Result, ensure};
    use std::time::Duration;

    pub const PACKET_SIZE: usize = 48;
    const UNIX_EPOCH_IN_NTP: u64 = 2_208_988_800;
    const EARLIEST_UNIX: u64 = 1_704_067_200; // 2024-01-01 UTC
    const LATEST_UNIX: u64 = 4_102_444_800; // 2100-01-01 UTC

    fn timestamp(bytes: &[u8]) -> Option<Duration> {
        let raw = u64::from_be_bytes(bytes.try_into().ok()?);
        if raw == 0 {
            return None;
        }
        let mut seconds = raw >> 32;
        if seconds < UNIX_EPOCH_IN_NTP + EARLIEST_UNIX {
            seconds += 1 << 32; // NTP's seconds field wraps in 2036.
        }
        let unix = seconds.checked_sub(UNIX_EPOCH_IN_NTP)?;
        let nanoseconds = ((raw & u32::MAX as u64) * 1_000_000_000) >> 32;
        (EARLIEST_UNIX..LATEST_UNIX)
            .contains(&unix)
            .then(|| Duration::new(unix, nanoseconds as u32))
    }

    pub fn decode_reply(reply: &[u8], nonce: [u8; 8], round_trip: Duration) -> Result<Duration> {
        ensure!(reply.len() >= PACKET_SIZE, "Truncated network time reply");
        let header = reply[0];
        // RFC 4330 unicast response checks. The randomized transmit field is
        // echoed by the server so replies cannot be confused across requests.
        ensure!(
            header >> 6 != 3
                && (3..=4).contains(&((header >> 3) & 7))
                && header & 7 == 4
                && (1..=15).contains(&reply[1])
                && reply[24..32] == nonce,
            "Unusable or unmatched network time reply"
        );
        let received = timestamp(&reply[32..40]).context("Invalid server receive timestamp")?;
        let sent = timestamp(&reply[40..48]).context("Invalid server transmit timestamp")?;
        let processing = sent
            .checked_sub(received)
            .context("Server time moved backwards during the request")?;
        Ok(sent + round_trip.saturating_sub(processing) / 2)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn reply_at(seconds: u64, nonce: [u8; 8]) -> [u8; PACKET_SIZE] {
            let mut packet = [0; PACKET_SIZE];
            packet[0] = (4 << 3) | 4;
            packet[1] = 2;
            packet[24..32].copy_from_slice(&nonce);
            let wire = ((seconds + UNIX_EPOCH_IN_NTP) << 32).to_be_bytes();
            packet[32..40].copy_from_slice(&wire);
            packet[40..48].copy_from_slice(&wire);
            packet
        }

        #[test]
        fn converts_current_and_post_rollover_utc_with_delay_adjustment() {
            let nonce = [7; 8];
            for seconds in [1_796_000_000, 2_300_000_000] {
                let decoded =
                    decode_reply(&reply_at(seconds, nonce), nonce, Duration::from_millis(100))
                        .unwrap();
                assert_eq!(decoded, Duration::new(seconds, 50_000_000));
            }
        }

        #[test]
        fn rejects_truncated_replayed_unsynchronized_and_implausible_replies() {
            let nonce = [7; 8];
            let delay = Duration::ZERO;
            let mut packet = reply_at(1_796_000_000, nonce);
            assert!(decode_reply(&packet[..47], nonce, delay).is_err());
            assert!(decode_reply(&packet, [8; 8], delay).is_err());
            packet[1] = 0;
            assert!(decode_reply(&packet, nonce, delay).is_err());
            assert!(decode_reply(&reply_at(1_000_000_000, nonce), nonce, delay).is_err());
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::sntp::{PACKET_SIZE, decode_reply};
    use anyhow::{Context, Result, bail};
    use std::fs::File;
    use std::io::{self, Read};
    use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
    use std::time::{Duration, Instant};

    const SERVERS: [&str; 2] = ["time.cloudflare.com", "time.nist.gov"];
    const REPLY_TIMEOUT: Duration = Duration::from_millis(1100);

    pub fn synchronize() -> Result<()> {
        for server in SERVERS {
            let Ok(addrs) = (server, 123).to_socket_addrs() else {
                continue;
            };
            for addr in addrs.filter(SocketAddr::is_ipv4).take(2) {
                if let Ok(time) = request_time(addr) {
                    let value = libc::timespec {
                        tv_sec: time
                            .as_secs()
                            .try_into()
                            .context("Time is outside clock range")?,
                        tv_nsec: time.subsec_nanos().into(),
                    };
                    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &value) } != 0 {
                        return Err(io::Error::last_os_error()).context("Could not set system UTC");
                    }
                    return Ok(());
                }
            }
        }
        bail!("No usable network time reply")
    }

    fn request_time(addr: SocketAddr) -> Result<Duration> {
        let socket = UdpSocket::bind("0.0.0.0:0")?;
        socket.connect(addr)?;
        socket.set_read_timeout(Some(REPLY_TIMEOUT))?;
        socket.set_write_timeout(Some(REPLY_TIMEOUT))?;
        let mut nonce = [0; 8];
        File::open("/dev/urandom")?.read_exact(&mut nonce)?;
        let mut packet = [0; PACKET_SIZE];
        packet[0] = (4 << 3) | 3;
        packet[40..48].copy_from_slice(&nonce);
        let start = Instant::now();
        socket.send(&packet)?;
        let mut reply = [0; 512];
        let len = socket.recv(&mut reply)?;
        decode_reply(&reply[..len], nonce, start.elapsed())
    }

    #[cfg(test)]
    #[test]
    fn queries_the_time_peer_with_a_matching_nonce_without_setting_the_clock() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let address = server.local_addr().unwrap();
        let expected = 1_796_000_000u64;
        let peer = std::thread::spawn(move || {
            let mut request = [0; PACKET_SIZE];
            let (length, client) = server.recv_from(&mut request).unwrap();
            assert_eq!(length, PACKET_SIZE);
            assert_eq!(request[0], (4 << 3) | 3);
            let mut reply = [0; PACKET_SIZE];
            reply[0] = (4 << 3) | 4;
            reply[1] = 1;
            reply[24..32].copy_from_slice(&request[40..48]);
            let wire = ((expected + 2_208_988_800) << 32).to_be_bytes();
            reply[32..40].copy_from_slice(&wire);
            reply[40..48].copy_from_slice(&wire);
            server.send_to(&reply, client).unwrap();
        });
        assert_eq!(request_time(address).unwrap().as_secs(), expected);
        peer.join().unwrap();
    }
}
