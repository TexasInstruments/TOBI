# Experimental persistent TOBI on eMMC

Start with a small standalone TOBI installer SD and choose the distribution separately. The installer can fetch a managed OS image over the network or read it from attached media. That image places the distro and a small, independently built TOBI recovery FIT on eMMC. A publisher can reuse the same recovery FIT for every qualified distribution on that EVM.

| Experimental build | Standalone installer SD download | Standalone SD image when flashed | Recovery FIT on eMMC |
| --- | ---: | ---: | ---: |
| TMDS62LEVM | 36.86 MiB | 212.20 MiB | 47.40 MiB |
| TMDS64EVM | 37.05 MiB | 212.20 MiB | 47.03 MiB |

A managed TI U-Boot presents a five-second menu on the board UART. **Boot installed OS (eMMC)** is the default. **TOBI Recovery (eMMC)** starts the independent kernel and installer in RAM. Once provisioned, both choices work with the SD card removed. Recovery can start with a damaged distro kernel or root filesystem as long as the eMMC partition table, first-stage firmware, U-Boot and recovery files remain readable.

This branch targets MMCSD **filesystem boot from the eMMC user area**. Select the setting for the specific board revision. Hardware Boot0/Boot1 provisioning and customer-secured devices with owner-enforced keys require their own boot-chain qualification. The experimental builds use public development firmware and integrity hashes. [Board switch guide](boot-guide.json) · [Firmware build and boot behavior](../yocto/README-emmc-firmware.md)

## Provision and use the EVM

1. Boot the board’s standalone provisioning SD built with this branch. For online use, configure both the provisioning SD and resident FIT with the publisher’s persistent catalog using `TOBI_DEFAULT_MANIFEST_URL`. For offline use, supply a separate FAT32 USB or SD image-source volume labeled `TOBI_IMAGES` with a managed OS image and its adjacent `.tobi.json` descriptor. [Yocto build instructions](../yocto/README.md#experimental-persistent-emmc-builds)
2. Select the board’s **persistent eMMC** distribution and the onboard eMMC target. For an offline image, choose **Custom image from attached media** and select the managed image on `TOBI_IMAGES`. The installer mounts that image-source partition read-only. Confirm the target and let TOBI finish its write and recovery readback.
3. Power off, remove the SD, set MMCSD filesystem boot to eMMC port 0, and power on with the UART console connected. Let the menu time out for the distro, or select **TOBI Recovery (eMMC)**. The menu binds both branches to eMMC even when an SD card is inserted. Use the provisioning SD or a separately formatted image library for this test. An exact clone of the installed OS on an inserted SD can duplicate its root partition UUID and make Linux root selection ambiguous after U-Boot hands off.
4. To replace the distro, reboot into resident TOBI and choose another managed image for the same EVM. Supply it from the configured catalog or separate attached media containing the complete image and descriptor. The next distro carries its own verified copy of TOBI. The resident installer guards eMMC against ordinary whole-device OS images and disables whole-device TOBI self-update. Use the provisioning SD again to intentionally replace the entire disk with an ordinary image.

**Power loss during a reinstall can erase the only working recovery copy.** The installer writes a complete disk image. Retain a provisioning SD that can reflash the EVM if that write is interrupted, the shared boot filesystem is damaged, or a distro firmware update replaces the menu. A distro kernel that hangs after handoff requires a reset and manual recovery selection. A boot attempt that returns an error to U-Boot redisplays the menu.

For the convenience of a single offline card, optionally combine the standalone installer SD with one or more separate managed OS images. This example uses the AM62L TI Yocto SDK image. Run it in the directory containing the named inputs, specifying the path to the helper in your checkout. [Offline provisioning SD builder](../tools/make-offline-provisioner.py)

```sh
python3 /path/to/TOBI/tools/make-offline-provisioner.py \
  --board tmds62levm \
  --installer-sd TOBI-Experimental-TMDS62LEVM-installer-SD.img.xz \
  --image TI-Yocto-12.01.00.05.03-TMDS62LEVM-persistent-emmc.img.zst \
  --output TOBI-offline-TMDS62LEVM.img
```

Write the resulting disk image to SD. The helper adds a FAT32 image-source partition and verifies the descriptor and image data by reading them back. The FAT32 file-size limit applies separately to each compressed OS image. Supply larger images through the configured catalog.

## What a managed image contains

| Component | Responsibility |
| --- | --- |
| Board firmware | Compatible `tiboot3.bin`, `tispl.bin` and a board-specific `u-boot.img` on FAT partition 1. The menu runs before TI’s environment can launch Linux. The OS branch imports the distro’s eMMC boot environment and keeps its kernel, DTBs, initramfs, EFI or boot scripts. |
| Recovery | One FIT at `/tobi/recovery.itb` contains TOBI’s own matching kernel, modules in its initramfs, and board DTB. TMDS62LEVM uses the EVM DTB with the CC33xx M.2 overlay applied and UART `ttyS0`. TMDS64EVM uses its EVM DTB and UART `ttyS2`. |
| Boot contract | Firmware loads a FIT of at most 64 MiB at `0x90000000`, selects `conf-tmds62levm` or `conf-tmds64evm`, enables FIT verification, and passes the eMMC CID and `tobi.resident=1` to Linux. The producer checks load-region overlap, the actual AArch64 TOBI executable and its resident ABI stamp. |
| Media and installer checks | `/tobi/persistent.env` holds the marker format, exact board and SHA-256 of the entire FIT. The runtime checks downloaded and expanded image digests, board, target, size, firmware, marker, FIT configuration, resident ABI and checksum before reporting a successful managed install. Both terminal and web installs use the shared backend. |

Each board uses a single recovery FIT across its ordinary, RT and hypervisor OS images. This keeps the resident kernel, modules and device tree together while the distro maintains its own boot assets. The single copy also fits the current Buildroot boot partition. [Recovery FIT builder](../meta-tobi/recipes-bsp/tobi-recovery-fit/files/make-recovery-fit.py) · [Resident media verification](../tobi/src/persistent.rs)

## Build and publish a managed distribution

For a TI Yocto build, enable the eMMC configuration in a dedicated SDK build, supply the independently built FIT and its expected SHA-256, and build the appropriate stock image or RT/Jailhouse variant. The class adds the recovery files to WIC and reads back the actual FAT contents, including the compiled U-Boot profile and FIT selector. The provisioning SD uses its own firmware. [SDK recipes and exact commands](../yocto/README.md#experimental-persistent-emmc-builds) · [WIC image class](../meta-tobi/classes/tobi-persistent-emmc.bbclass)

For a prebuilt distribution, the offline composer consumes the exact publisher file, catalog entry, board firmware and recovery FIT. It validates the source download hash, partition layout, known boot environment and contents of the modified FAT. The output is a complete `.img.zst` and an adjacent `.img.zst.tobi.json` descriptor with `install_profile` set to `persistent-emmc-v1`, plus separate download, expanded and source digests. Use the descriptor in the experimental catalog, or keep it alongside the file for offline installation. A new board, unrecognized layout or changed boot environment requires a new publisher qualification. [Composer](../tools/compose-persistent-emmc.py) · [Board firmware and prerequisites](../yocto/README-emmc-firmware.md)

For nominal 16 GB eMMC the composer accepts `--max-disk-mib 14336 --min-root-free-mib 256`. When an image exceeds that cap it can shrink ext4 partition 2 offline, preserving both partition starts, the disk signature and filesystem UUID. The descriptor’s `extract_size` must fit the actual device. Native SDK builds can size their WIC directly. If the boot FAT cannot hold the recovery payload or the ext4 filesystem cannot fit the cap and free-space budget, the build fails.

## Catalog coverage and hardware qualification

The composer’s layout and boot-environment checks passed on the actual MBR and FAT boot data from **all 26 upstream OS entries** in the branch catalog. TMDS62LEVM has 15, TMDS64EVM has 11. The two standalone TOBI releases are provisioning sources. These range checks cover release layouts and distro boot commands. Physical boot, package upgrades and long-running OS behavior still require EVM testing. [Source catalog](../catalog.json)

| Current upstream family | TMDS62LEVM | TMDS64EVM | Boot details checked |
| --- | --- | --- | --- |
| TI Yocto SDK 12.01.00.05.03 | Default, RT, Jailhouse, Jailhouse RT | Default, RT | 128 MiB boot FAT. TI environment retained, including its distro arguments and subsequent loader selection. |
| TI Debian 12.01.00.05.03 | Debian, Debian RT | Debian, Debian RT | Original initramfs loading preserved. Boot and root lookups redirected from SD to eMMC. |
| TI Buildroot 12.01.00.05.03 | Buildroot, Buildroot RT | Buildroot, Buildroot RT | 64 MiB boot FAT begins at sector 1. Its position and the following root partition start are preserved. |
| Armbian | Trixie Minimal, Resolute Minimal, Home Assistant, OpenMediaVault, Kali, Resolute KDE Plasma, Resolute GNOME | Trixie Minimal, Resolute Minimal, Home Assistant, OpenMediaVault, Kali | Recognized Debian-style MMC environment and 256 MiB through 1 GiB FAT layouts. The distro retains its initramfs and OS boot command. |

Run the following acceptance cases on each exact EVM and silicon revision. Record the board revision, switch setting, firmware and image digests, and UART log. Re-run affected cases after a publisher boot-chain or layout change.

| Test | Expected observation |
| --- | --- |
| Provision from SD, power off, remove SD, cold boot | Timeout boots the installed distro from eMMC. A second cold boot with the SD inserted still takes the eMMC OS path when strapped for eMMC. |
| Select recovery with the network disconnected | TOBI starts from eMMC in RAM. `/proc/cmdline` contains the resident marker and the eMMC hardware CID. Verify the board UART, storage and AM62L M.2 connection where fitted. |
| Break the distro kernel or root filesystem on test media | Manual TOBI recovery still boots. A missing or invalid recovery FIT returns to the menu and permits OS selection when the OS is intact. |
| Install another managed distro from resident TOBI | Confirm both menu choices cold-boot again and the target eMMC matches the recorded CID. Try a wrong-board image, insufficient capacity and an ordinary image to exercise install guards. |
| Exercise each distro family | Confirm first-boot root expansion, distro kernel update and bootloader-package behavior. Verify the RT kernel, a Jailhouse cell, or the distro initramfs as applicable. |
| Interrupt a reinstall on expendable media | Reprovision with the retained SD and verify both entries on eMMC. |

A stronger power-loss guarantee would require independently protected boot/recovery storage and a partition-scoped OS writer. Resilient in-place recovery updates would also require two independently verified recovery copies and an interruption-safe selector. Those changes require a new layout profile and hardware tests, especially for 64 MiB Buildroot boot partitions and nearly full eMMC user areas.
