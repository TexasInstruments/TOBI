//! Checks shared by the resident eMMC installer and its post-write verification.
use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};

use crate::installer::RunMode;

pub(crate) fn resident_boot(mode: RunMode) -> Result<bool> {
    if mode == RunMode::Mock {
        return Ok(false);
    }
    // The FIT packager checks the live executable in the cpio for this ABI
    // identifier before it declares that resident eMMC writes are guarded.
    let cmdline = fs::read_to_string("/proc/cmdline")
        .context("cannot verify the TOBI boot mode (TOBI_RESIDENT_ABI=persistent-emmc-v1)")?;
    parse_resident_boot(&cmdline)
}

fn parse_resident_boot(cmdline: &str) -> Result<bool> {
    let mut markers = cmdline
        .split_ascii_whitespace()
        .filter(|word| word.split('=').next() == Some("tobi.resident"));
    match (markers.next(), markers.next()) {
        (None, None) => Ok(false),
        (Some("tobi.resident=1"), None) => Ok(true),
        _ => bail!("invalid or repeated tobi.resident marker in the kernel command line"),
    }
}

/// Returns false only when the volume has neither part of a persistent installation.
/// An incomplete or mismatched persistent volume must never reach the legacy patcher.
pub(crate) fn verify_installed_volume(
    boot_dir: &Path,
    board_id: Option<&str>,
    required: bool,
) -> Result<bool> {
    verify_installed_volume_with(boot_dir, board_id, required, verify_fit_configuration)
}

fn verify_installed_volume_with(
    boot_dir: &Path,
    board_id: Option<&str>,
    required: bool,
    check_configuration: impl FnOnce(&Path, &str, &str) -> Result<()>,
) -> Result<bool> {
    let dir = boot_dir.join("tobi");
    let marker = dir.join("persistent.env");
    let fit = dir.join("recovery.itb");
    match fs::symlink_metadata(&dir) {
        Ok(metadata) => ensure!(metadata.is_dir(), "invalid TOBI boot directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !required => {
            return Ok(false);
        }
        Err(error) => return Err(error).context("missing or unreadable TOBI boot directory"),
    }
    let marker_meta = match fs::symlink_metadata(&marker) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !required => {
            match fs::symlink_metadata(&fit) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Ok(_) => bail!("recovery FIT has no persistent eMMC marker"),
                Err(error) => return Err(error).context("cannot inspect recovery FIT"),
            }
        }
        Err(error) => return Err(error).context("missing or unreadable persistent eMMC marker"),
    };
    ensure!(
        marker_meta.is_file() && marker_meta.len() <= 512,
        "invalid persistent eMMC marker"
    );
    let marker = fs::read_to_string(marker).context("cannot read persistent eMMC marker")?;
    let (mut version, mut board, mut digest) = (None, None, None);
    for line in marker.lines() {
        let (key, value) = line
            .split_once('=')
            .context("invalid persistent eMMC marker line")?;
        let field = match key {
            "format" => &mut version,
            "board" => &mut board,
            "fit_sha256" => &mut digest,
            _ => bail!("unknown field in persistent eMMC marker"),
        };
        ensure!(
            field.replace(value).is_none(),
            "duplicate persistent eMMC marker field"
        );
    }
    ensure!(
        version == Some("1"),
        "unsupported persistent eMMC marker format"
    );
    let board = board.context("missing board in persistent eMMC marker")?;
    let compatible = match board {
        "tmds62levm" => "ti,am62l3-evm",
        "tmds64evm" => "ti,am642-evm",
        _ => bail!("unsupported board in persistent eMMC marker"),
    };
    ensure!(
        Some(board) == board_id,
        "persistent image board does not match the detected EVM"
    );
    let digest = digest.context("persistent eMMC marker has no recovery FIT checksum")?;
    ensure!(
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid persistent recovery FIT checksum"
    );

    for loader in ["tiboot3.bin", "tispl.bin", "u-boot.img"] {
        let meta = fs::symlink_metadata(boot_dir.join(loader))
            .with_context(|| format!("missing persistent bootloader component {loader}"))?;
        ensure!(
            meta.is_file() && meta.len() > 0,
            "invalid persistent bootloader component {loader}"
        );
    }
    verify_menu_firmware(&boot_dir.join("u-boot.img"), board)?;
    let meta = fs::symlink_metadata(&fit).context("missing recovery FIT")?;
    ensure!(
        meta.is_file() && meta.len() <= 64 * 1024 * 1024,
        "invalid recovery FIT file or size"
    );
    let mut file = fs::File::open(&fit).context("cannot open recovery FIT")?;
    let mut header = [0; 8];
    file.read_exact(&mut header)
        .context("truncated recovery FIT")?;
    ensure!(
        header[..4] == [0xd0, 0x0d, 0xfe, 0xed]
            && meta.len() >= 40
            && u64::from(u32::from_be_bytes(header[4..8].try_into()?)) == meta.len(),
        "invalid or truncated inline recovery FIT"
    );
    let mut hash = Sha256::new();
    hash.write_all(&header)?;
    std::io::copy(&mut file, &mut hash).context("cannot read back recovery FIT")?;
    ensure!(
        hex::encode(hash.finalize()).eq_ignore_ascii_case(digest),
        "installed recovery FIT failed SHA-256 readback"
    );
    check_configuration(&fit, board, compatible)?;
    Ok(true)
}

/// The experimental, uncompressed U-Boot proper carries this board-specific
/// compiled environment entry. A stock loader with an otherwise valid FIT would
/// never expose the resident menu. Keep overlap for entries spanning reads.
fn verify_menu_firmware(path: &Path, board: &str) -> Result<()> {
    let entry = format!("tobi_emmc_profile=persistent-emmc-v1-{board}\0");
    let mut file = fs::File::open(path).context("cannot inspect managed U-Boot")?;
    let mut buffer = vec![0u8; 32 * 1024];
    let mut retained = 0;
    loop {
        let read = file.read(&mut buffer[retained..])?;
        ensure!(
            read > 0,
            "installed U-Boot lacks the {board} persistent eMMC menu"
        );
        let end = retained + read;
        if buffer[..end]
            .windows(entry.len())
            .any(|bytes| bytes == entry.as_bytes())
        {
            return Ok(());
        }
        retained = end.min(entry.len() - 1);
        buffer.copy_within(end - retained..end, 0);
    }
}

fn verify_fit_configuration(fit: &Path, board: &str, compatible: &str) -> Result<()> {
    // Query properties in one process so libfdt only loads this FIT once.
    let config = format!("/configurations/conf-{board}");
    let output = std::process::Command::new("fdtget")
        .args(["-t", "s"])
        .arg(fit)
        .args([
            config.as_str(),
            "compatible",
            &config,
            "tobi,resident-abi",
            &config,
            "kernel",
            &config,
            "ramdisk",
            &config,
            "fdt",
            "/images/kernel",
            "type",
            "/images/ramdisk",
            "type",
            "/images/fdt",
            "type",
        ])
        .output()
        .context("cannot inspect the installed FIT with fdtget")?;
    ensure!(
        output.status.success()
            && std::str::from_utf8(&output.stdout)?.lines().eq([
                compatible,
                "persistent-emmc-v1",
                "kernel",
                "ramdisk",
                "fdt",
                "kernel",
                "ramdisk",
                "flat_dt"
            ]),
        "recovery FIT is missing the expected {board} resident ABI or boot configuration"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_well_formed_resident_marker_is_accepted() {
        assert!(!parse_resident_boot("console=ttyS0 other=tobi.resident=1").unwrap());
        assert!(parse_resident_boot("console=ttyS0 tobi.resident=1").unwrap());
        for cmdline in [
            "tobi.resident",
            "tobi.resident=0",
            "tobi.resident=1 tobi.resident=0",
        ] {
            assert!(parse_resident_boot(cmdline).is_err());
        }
    }

    #[test]
    fn installed_payload_must_match_marker_board_and_checksum() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let board = Some("tmds62levm");
        assert!(!verify_installed_volume(root, board, false).unwrap());
        assert!(verify_installed_volume(root, board, true).is_err());
        let dir = root.join("tobi");
        fs::create_dir(&dir).unwrap();
        let mut fit = [0; 40];
        fit[..4].copy_from_slice(&[0xd0, 0x0d, 0xfe, 0xed]);
        fit[4..8].copy_from_slice(&40u32.to_be_bytes());
        fs::write(dir.join("recovery.itb"), fit).unwrap();
        assert!(verify_installed_volume(root, board, false).is_err());
        let marker = format!(
            "format=1\nboard=tmds62levm\nfit_sha256={:x}\n",
            Sha256::digest(fit)
        );
        fs::write(dir.join("persistent.env"), marker).unwrap();
        assert!(verify_installed_volume(root, board, true).is_err());
        for loader in ["tiboot3.bin", "tispl.bin", "u-boot.img"] {
            fs::write(root.join(loader), b"loader").unwrap();
        }
        assert!(verify_installed_volume_with(root, board, true, |_, _, _| Ok(())).is_err());
        let mut firmware = vec![0u8; 32 * 1024 - 5];
        firmware.extend_from_slice(b"tobi_emmc_profile=persistent-emmc-v1-tmds62levm\0");
        fs::write(root.join("u-boot.img"), firmware).unwrap();
        assert!(
            verify_installed_volume_with(root, board, true, |_, board, compatible| {
                assert_eq!((board, compatible), ("tmds62levm", "ti,am62l3-evm"));
                Ok(())
            })
            .unwrap()
        );
        // Matching file size and digest alone cannot turn a malformed tree into a FIT.
        assert!(verify_installed_volume(root, board, true).is_err());
        assert!(verify_installed_volume(root, Some("tmds64evm"), false).is_err());
        fit[39] = 99;
        fs::write(dir.join("recovery.itb"), fit).unwrap();
        assert!(verify_installed_volume(root, board, true).is_err());
    }
}
