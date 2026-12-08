# TOBI

<img width="1366" height="907" alt="Web_UI" src="https://github.com/user-attachments/assets/6718f835-cbc7-420e-b34f-6a3c78864ce7" />

**TOBI** is the **Texas Instruments Out of Box Installer** for Texas Instruments Sitara starter kit evaluation modules. It boots a small RAM-resident Linux environment, presents a terminal UI, downloads a selected OS image, streams/decompresses it directly to target media, and prepares the installed image for boot.

TOBI supports these starter kits and EVMs:

| Board | Yocto `MACHINE` | Catalog SDK |
| --- | --- | --- |
| SK-AM62P-LP | `am62pxx-evm` | `PROCESSOR-SDK-LINUX-AM62P` |
| SK-AM62-LP | `am62xx-lp-evm` | `PROCESSOR-SDK-LINUX-AM62X` |
| SK-AM62-SIP | `am62xxsip-evm` | `PROCESSOR-SDK-LINUX-AM62X` |
| SK-AM62B | `am62xx-evm` | `PROCESSOR-SDK-LINUX-AM62X` |
| BeaglePlay | `beagleplay-ti` | `PROCESSOR-SDK-LINUX-AM62X` |
| SK-AM62A-LP | `am62axx-evm` | `PROCESSOR-SDK-LINUX-AM62A` |
| TMDS62LEVM | `am62lxx-evm` | `AM62L-LINUX-SDK` |
| SK-AM64B | `am64xx-evm` | `PROCESSOR-SDK-LINUX-AM64X` |
| TMDS64EVM | `am64xx-evm` | `PROCESSOR-SDK-LINUX-AM64X` |
| SK-AM68 | `am68-sk` | `PROCESSOR-SDK-LINUX-AM68` |
| SK-AM69 | `am69-sk` | `PROCESSOR-SDK-LINUX-AM69` |

The catalog also includes Armbian community downloads for supported boards that have matching Armbian board pages as a separate Community section.

## Experimental eMMC recovery

On the `Experimental` branch, TMDS62LEVM and TMDS64EVM can keep the installed OS and TOBI Recovery together on onboard eMMC. U-Boot starts the OS after five seconds. Select **TOBI Recovery (eMMC)** on the debug UART to start the installer from RAM, including when the OS filesystem no longer boots.

The standalone TOBI installer SD is about **37 MiB compressed** for either board. The independent recovery FIT occupies about **47 MiB** on eMMC. OS images are acquired separately.

1. Write the board-specific standalone TOBI installer image to microSD and power on in SD boot mode.
2. Select a persistent image from your publisher’s catalog, or attach a FAT32 USB volume labeled `TOBI_IMAGES` containing the managed image and descriptor. Select **Custom image from attached media** on the console or **Install from local media** on the web. Confirm the onboard eMMC target. This replaces its existing contents.
3. After completion, power off and set the board to **MMCSD port 0, filesystem mode**. Remove the SD and power on. Leave those settings in place for daily use of both the distro and TOBI.
4. To reinstall or switch distros, start TOBI from the eMMC boot menu. An optional combined provisioning SD or a FAT32 SD/USB volume labeled `TOBI_IMAGES` can supply image files. Keep each `.img.zst` and its `.img.zst.tobi.json` together. You can also use a catalog that publishes persistent entries.

The experimental installer rewrites the full eMMC user area when switching OS images. Keep the provisioning SD available for power loss during a write or damage to the eMMC boot partition. A Linux kernel hang after U-Boot hands off requires a reset and manual recovery selection. These builds need physical qualification on each EVM.

The build supports native TI Yocto WIC creation and a host composer for known TI SDK, TI Debian, Buildroot and Armbian layouts. Publishers can cap image size for smaller eMMC devices. The offline provisioner combines the installer SD and images for one board into a single card. [Design, board coverage and qualification](docs/persistent-recovery.md) · [Yocto build](yocto/README.md) · [Offline provisioner](tools/make-offline-provisioner.py)

## Boot status LED on Experimental

All eleven board targets use their Linux heartbeat LED during boot. The LED fades up and down about once every two seconds while TOBI’s main U-Boot runs, stays on at OS handoff, and switches to the kernel’s heartbeat once Linux registers the LED. On TMDS62LEVM watch the green LD9. On TMDS64EVM watch the red heartbeat LED on its I²C expander.

This works on the standalone TOBI SD and on managed eMMC images that include the updated U-Boot. A distro that installs its own bootloader controls its own startup indication. [Board LEDs, firmware scope and verification](docs/boot-led.md)

## Install From A Release Image

Download the image for your board from [TOBI 2026.12.3](https://github.com/TexasInstruments/TOBI/releases/tag/v2026.12.3). The release includes eleven board images named `TOBI-2026.12.3-<BOARD>.img.xz` and a `SHA256SUMS` file. Match the board label to the table above and verify the compressed image before writing it.

The web installer now groups images by release category in the same order as the board console. During installation, it shows download and write speeds, byte counts, elapsed time, and estimated download time remaining when available. Reopening the page returns to the active job. The [TMDS62LEVM setup guide](https://texasinstruments.github.io/TOBI/boards/tmds62levm/#console-setup) shows the HDMI and serial workflows, powered USB-C insertion and status LEDs. Boards running an auto-update-capable TOBI version can select **Install** when the online catalog offers this release. Reboot manually after the update completes.

Write the image to a microSD card with an image-writing tool, select the board's SD boot mode, and power on with a debug UART connected. TOBI runs from its initramfs in RAM. Select a catalog OS and a target, then confirm the installation. You can reuse the unmounted MicroSD that booted TOBI. The installer streams the OS to the card, replacing TOBI and the other contents on it.

There are eleven board labels and ten Yocto machine builds. SK-AM64B and TMDS64EVM share `am64xx-evm`; their release filenames identify the intended board separately. The SK-AM62-SIP image uses the AM6254ATL BSP configuration.

After a successful eMMC installation, TOBI shows the detected board's switch settings and power-on instructions. Press **G** to display a QR code for the illustrated board guide; serial consoles print the same instructions and URL. Power off before changing switches or removing the recovery SD card, then reconnect power. Instructions remain available locally without a network connection.

The [board-guide source](docs/README.md) builds a GitHub Pages site at `https://texasinstruments.github.io/TOBI/`. A repository administrator must enable Pages with GitHub Actions before the QR destinations are live. The application and website share `docs/boot-guide.json`, so board IDs, settings, and URLs stay consistent. The centered diagrams use **zero-based BOOTMODE bit numbers**, with tables mapping them to the physical switch numbers printed on the board. ON means toward the physical switch's ON marking. Each guide includes an official TI board photo. The guide records official references and revision caveats, including incorrect switch labels in some AM62B/SIP manual figures.

TOBI writes partitioned images to the eMMC user data area. AM62 starter kits, TMDS62LEVM, and TMDS64EVM can select **MMCSD, port 0, filesystem (FS) mode** for this layout. Hardware **eMMC boot** reads Boot0/Boot1 instead and requires a separate bootstrap. SK-AM64B and SK-AM68 have no onboard eMMC; their guides say so explicitly. See the [TI filesystem boot explanation](https://software-dl.ti.com/processor-sdk-linux/esd/AM62X/latest/exports/docs/linux/How_to_Guides/Target/How_to_mmcsd_boot_emmc_uda.html) and each board guide's manual references.

BeaglePlay uses a USR button rather than configurable boot DIP switches. Its released-button straps select eMMC Boot0; pressing USR during power-on selects SD filesystem boot. SK-AM69's stock switches also require hardware eMMC boot instead of direct filesystem ROM boot. For TOBI recovery images on either board, TOBI provisions only the first-stage `tiboot3.bin` loader in Boot0 and verifies it by reading it back; the remaining stages load from the user-area filesystem. After success, remove the SD card while powered off. Leave BeaglePlay's USR released; on SK-AM69 set SW2.1 OFF, SW2.2 ON and SW2.3 ON, leaving SW2.4 unchanged. Third-party images require compatible bootloaders and cannot use this recovery-only bootstrap automatically. See [BeaglePlay's boot configuration](https://docs.beagleboard.org/books/beaglebone-cookbook/11misc/misc.html#the-play-s-boot-sequence) and [TI's AM69-SK eMMC preparation](https://software-dl.ti.com/jacinto7/esd/processor-sdk-linux-am69/10_01_08_01/exports/docs/linux/How_to_Guides/Host/Program_MMC_boot_media.html).

If eMMC boot preparation reports a warning, TOBI stops with an error even if the image write completed. Correct the reported problem before trying to boot, and keep the SD recovery card available. Successful eMMC installs wait on the completion screen without an automatic reboot countdown; Enter still provides a manual reboot, while the instructions call for powering off to remove the SD card and set boot mode. A successful download and write does not establish that every board, image, and boot-switch combination has been tested on hardware.

## TOBI Updates

After the welcome screen and any proxy setup, TOBI checks the loaded catalog for a newer stable TOBI release for the detected board. The update prompt shows the running and available versions, the current boot media, and **Install** / **Skip** choices.

**Install** rewrites the current boot media with the new board image, erasing all data on that device. TOBI verifies the boot source before writing and waits for a manual reboot after installation; the running RAM environment keeps its old version until reboot. **Skip** opens the OS list and suppresses another update prompt for the rest of that session.

New images pass the boot card's hardware CID from U-Boot to Linux so SD and eMMC copies can be distinguished even when their partition UUIDs match. Older boot environments can use a unique `root=PARTUUID` as a fallback. If the boot media cannot be identified uniquely, the system is not running from RAM, or that media is mounted, automatic installation is unavailable and Skip remains usable. This feature is available in images built from this change; previously published TOBI binaries cannot acquire it merely by refreshing their catalog.

## Layout

```text
catalog.json  board definitions and downloadable-image catalog
tobi/         standalone Rust TUI application
meta-tobi/    Yocto layer for packaging TOBI into a RAM installer image
yocto/        build notes and helper scripts for TI Processor SDK Linux
docs/         shared board boot instructions and GitHub Pages site builder
```

## Hosted Catalog

The public OS catalog is hosted from this GitHub repository:

```text
https://raw.githubusercontent.com/TexasInstruments/TOBI/master/catalog.json
```

Choose **Recovery → TOBI Recovery** to install the standalone recovery tool for your board. Select the destination and confirm the erase as you would for an OS image. This option is available even when you are already running the latest release.

When publishing new TOBI images, update each board’s `TOBI` self-update entry and its `Recovery` entry together. Both point to the same release asset and use the same sizes and checksums. Run `cargo test --locked --manifest-path tobi/Cargo.toml` to check the pairs.

TOBI uses that URL by default. For local testing or private catalogs, pass another source:

```sh
cargo run --manifest-path tobi/Cargo.toml -- --manifest /path/to/catalog.json --mode mock
cargo run --manifest-path tobi/Cargo.toml -- --manifest https://example.com/catalog.json --mode mock
```

The Yocto initramfs also uses the hosted catalog by default. It can be overridden at boot with:

```text
tobi.manifest=https://example.com/catalog.json
```

or by setting `TOBI_MANIFEST_URL` in the initramfs environment.

The production image does not embed a downloadable-image catalog. If the board cannot reach the hosted catalog, TOBI falls back to local-image flashing only and asks the user to attach FAT32 media with a compatible image file.

TOBI opens its menu while wired network setup and clock synchronization run in the background. Local images are available immediately. You can plug in or reconnect Ethernet after the menu appears. TOBI requests an IPv4 address from the LAN’s DHCP server, displays it on the console, and retries the online catalog when the connection is ready. Wi-Fi connections can also load the catalog. DHCP, link, route, and DNS diagnostics are available in `/run/tobi-network.log`. The log is kept in RAM and is lost on reboot.

Type **L** on serial or press **L** in the graphical terminal (use **F2** while editing proxy settings) to view network diagnostics inside TOBI. The view includes wired DHCP events, setup AP startup messages from `/run/tobi-ap.log`, current per-port carrier and IPv4 addresses, routes, DNS, and network kernel messages. **R** refreshes it; **Enter** returns to the current screen. Ethernet status distinguishes no carrier, unavailable readings, disabled interfaces, and link up without an IP, and checks all Ethernet ports before choosing an address. **Q** while idle quits TOBI to the same console shell. TOBI does not restart automatically, including after the shell exits.

TOBI displays its IPv4 address and configured proxy in the graphical terminal header and on every serial screen. Welcome and the image list also show whether the catalog was loaded or only local images are available. Proxy configuration remains optional: press **P** on Welcome or the graphical image list, or type **proxy** on the serial image list, even after dismissing the catalog warning. **P** still moves to the previous image in the serial list. TOBI prompts for UTC system time first so TLS validation can succeed even if automatic time sync failed. It then lets the user choose the TI proxy (`http://webproxy.ext.ti.com:80`) or enter a manual proxy URL. Proxy status identifies explicit TI/manual configuration or automatic environment settings; environment proxy selection depends on the request URL and `NO_PROXY`. A configured proxy is not proof of working connectivity; the catalog status shows whether loading succeeded.

The TMDS64EVM / TMDS64GPEVM image enables the onboard 96×16 I2C OLED. Its two lines show Ethernet link and IPv4 address while idle, or flashing percentage and target during installation. Syncing, image-checksum verification, boot preparation, success, and errors have separate messages. Success or error remains visible until dismissed. A separate display service keeps an idle console from hiding another console's install and keeps display failures from interrupting it. When this OLED is the only display, the interactive UI uses serial by default. OLED diagnostics are in `/run/tobi-oled.log`; mock mode does not access the panel. TOBI stops the display service, clears the pixels, and disables the panel before requesting reboot. The OLED driver also clears and disables it during kernel shutdown, and the AM64 image suppresses the kernel boot logo. The panel support still needs validation on a physical EVM.

## Wi-Fi on TMDS62LEVM

The AM62L EVM uses the same debug UART for U-Boot and TOBI at 115200 baud, 8 data bits, no parity, and 1 stop bit. Linux exposes it as `/dev/ttyS0`.

Build the TOBI recovery SD image for `MACHINE=am62lxx-evm` to include the CC33xx driver, firmware, and M.2 overlay. When TOBI detects a wireless adapter, press **W** on Welcome or the image list to scan for nearby networks. Select a network and enter its WPA2 or WPA3 Personal passphrase if prompted. Open networks connect without a password. Press **R** to scan again or **M** to enter an SSID manually, including a hidden network. TOBI hides password input and keeps the connection credentials in RAM for the installer session. After connecting, TOBI synchronizes UTC, retries the online catalog if needed, and opens the OS list. If automatic time sync fails, press **T** to enter UTC and retry the catalog with the current proxy settings.

The recovery image starts an open setup network when it detects an AP-capable Wi-Fi adapter. Its SSID is the detected board name followed by `-TOBI-AP`, for example `TMDS62LEVM-TOBI-AP`. The display and serial Welcome screen show the SSID and portal address. Join from a phone or laptop without a password. Open the network sign-in prompt or the displayed HTTP address (normally `http://192.168.4.1/`). The same portal is accessible at the board’s Ethernet IPv4 address. If you enter your router’s Wi-Fi password in the portal, it travels over the open setup network in plain text. You can also press **W** on the board console to enter it locally.

TOBI provides captive discovery on its own setup AP using local DNS and redirects plain HTTP requests on port 80. For HTTPS or an encrypted DNS configuration, enter the displayed HTTP address directly. Signing in to an upstream hotel, guest, or enterprise captive portal remains unsupported.

On adapters reporting concurrent station and AP support on two channels, TOBI uses a secondary AP interface. Scan from the portal, choose a network, and leave the page open until the **Wi-Fi** address appears. Join the same LAN and open that address. With a single-role adapter, enter the SSID before switching networks and read the DHCP-assigned address on the board display or serial console. If connecting fails, rejoin the board’s open setup network when it reappears. The board URL opens the installer. When Ethernet has an IPv4 address, the page skips Wi-Fi setup and opens the OS catalog, including when you reached the page over the setup AP. If the catalog is unreachable, open **Proxy settings**, choose the TI proxy or enter a manual proxy URL, and select **Save and retry catalog**. The web installer uses that proxy for image downloads too. Choose an image and storage device, review the device name and erase confirmation, then follow the write and verification progress through reboot. Anyone with access to the installer on the setup AP or LAN can confirm an installation.

CC3301 supports 2.4 GHz. TI documents the same overlay for CC3351, which also supports 5 GHz. CC3351 still needs physical testing in TOBI. [TI's AM62L Wi-Fi setup guide](https://software-dl.ti.com/processor-sdk-linux-rt/esd/AM62LX/12_01_00_05_03/exports/docs/linux/How_to_Guides/Target/How_To_Enable_M2CC3301_in_linux.html)

## Feature Roadmap

- CC3301 Wireless Support
- Onboarding via Ethernet/Wifi AP with Web GUI ([web installer](prototypes/web-onboarding/README.md))
- On-device Bootmode Switch Visualization
- AM64 PRU-ICSS Ethernet Port Support

## License

TOBI is licensed under GPL v2 only (`GPL-2.0-only`). See [LICENSE](LICENSE).

## Build The TUI On Linux

Ubuntu 22.04 is the recommended Linux host baseline for this project.

```sh
sudo apt-get update
sudo apt-get install -y build-essential ca-certificates curl git pkg-config libssl-dev liblzma-dev
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
. "$HOME/.cargo/env"
cd tobi
cargo test
cargo build --release
cargo run -- --mode mock
```

Running TOBI with no arguments starts the production path: `--mode live` with write permissions enabled. Use `--mode mock` for local UI testing; mock mode never writes to a real block device. Use `--no-allow-write` to inspect live device detection without allowing writes.

## Build With Docker

From the repository root, build and run the TUI app in Docker:

```sh
docker build -f tobi/Dockerfile -t tobi .
docker run --rm -it tobi
```

From the repository root, preview the UART interface using the local catalog:

```sh
cargo run --manifest-path tobi/Cargo.toml -- \
  --manifest catalog.json --mode mock --serial-ui
```

On an x86_64 Linux host, build natively and let Yocto cross-compile the ARM image:

```sh
./yocto/scripts/build-tobi-ubuntu-x86_64.sh
./yocto/scripts/build-tobi-sd-image-ubuntu-x86_64.sh
```

Build a specific board image by setting `MACHINE`:

```sh
MACHINE=am64xx-evm ./yocto/scripts/build-tobi-sd-image-ubuntu-x86_64.sh
```

Build all currently defined board images:

```sh
./yocto/scripts/build-tobi-all-sd-images-ubuntu-x86_64.sh
```

The x86_64 flow cross-compiles the standalone `tobi` binary to AArch64, then runs BitBake as a native x86_64 process. This is the preferred Docker flow for x86_64 hosts.

On Apple silicon, both the Rust app and the TI Yocto image can be built in native ARM64 Ubuntu Docker without Rosetta:

```sh
./yocto/scripts/build-tobi-ubuntu-arm64.sh
./yocto/scripts/build-tobi-sd-image-ubuntu-arm64.sh
```

Build a specific board image by setting `MACHINE`:

```sh
MACHINE=am64xx-evm ./yocto/scripts/build-tobi-sd-image-ubuntu-arm64.sh
```

Build all currently defined board images:

```sh
./yocto/scripts/build-tobi-all-sd-images-ubuntu-arm64.sh
```

The Yocto helper uses Docker named volumes for the TI SDK checkout, downloads, sstate cache, and build home so BitBake runs on a Linux filesystem instead of macOS' default case-insensitive filesystem.

## Build The Yocto Image On Linux

Build or provide an AArch64 Linux `tobi` binary first. On an ARM64 Linux host:

```sh
cd tobi
cargo build --release
mkdir -p ../out/aarch64-linux
cp target/release/tobi ../out/aarch64-linux/tobi
```

Then set up TI Processor SDK Linux and add `meta-tobi`:

```sh
git clone https://git.ti.com/git/arago-project/oe-layersetup.git tisdk
cd tisdk
./oe-layertool-setup.sh -f configs/processor-sdk/processor-sdk-master-12.00.00.07.04-config.txt
cd build
. conf/setenv
bitbake-layers add-layer /absolute/path/to/meta-tobi
echo 'TOBI_PREBUILT = "/absolute/path/to/out/aarch64-linux/tobi"' >> conf/local.conf
MACHINE=am62pxx-evm bitbake tobi-sd-image
```

The expected deploy artifacts are:

```text
tobi-initramfs-am62pxx-evm.rootfs.cpio.xz
tobi-sd-image-am62pxx-evm.rootfs.wic.xz
tobi-sd-image-am62pxx-evm.rootfs.wic.bmap
```

Replace `am62pxx-evm` with another supported machine to generate that board's TOBI image.

The SD image is user-flashable. It boots TOBI into RAM and leaves the target eMMC free to be overwritten by the installer.

When flashing to eMMC, TOBI runs a post-flash boot patcher before reboot. It mounts the installed boot partition, updates `uEnv.txt` for recognized TI Yocto, TI Debian, and Armbian layouts so U-Boot selects the eMMC MMC index and rootfs partition, and adds an `extlinux/extlinux.conf` eMMC bootflow fallback for Armbian-style images whose built-in U-Boot environment starts on SD. When installing a TOBI image, it preserves the `/recovery` kernel, initramfs, DTB paths, and TOBI boot arguments while selecting eMMC. The TUI shows this as an explicit install phase, and the success popup includes the patch result and changed boot settings.

TOBI's TI U-Boot environment keeps SD preferred while it is present, but selects eMMC before importing the first FAT partition's `uEnv.txt` when SD cannot be rescanned, allowing the installed TOBI recovery configuration to be found with the SD card removed.

## BeaglePlay U-Boot Menu And Recovery Bundle

The Yocto layer patches TI U-Boot 2026.01 for `MACHINE=beagleplay-ti` with a
centered TI-red splash for three seconds followed by a ten-second menu on both
the debug UART and HDMI:

1. Boot an OS from the SD card (`mmc1`, default).
2. Boot an OS from eMMC (`mmc0`).
3. Start TOBI Recovery, searching SD and then eMMC.

The regular OS entries support TI's legacy `uEnv.txt` path followed by standard U-Boot bootflow discovery for `boot.scr`, extlinux, and EFI. A missing device, filesystem, boot file, or recovery component reports the error and returns to the menu instead of dropping out of the boot flow.

TOBI SD images place the kernel, initramfs, and board DTB under the boot partition's `/recovery` directory. That directory normally appears as `/boot/recovery` after Linux mounts the boot partition. The root `uEnv.txt` remains compatible with an unmodified TI U-Boot and points it at the recovery payload.

To add the same payload to another WIC image from a layer that depends on `meta-tobi`, inherit the opt-in class in that image or its `.bbappend`:

```bitbake
inherit tobi-recovery
```

The class adds `recovery/Image`, `recovery/uInitrd`, and the machine DTBs to `IMAGE_BOOT_FILES`. Check the target WKS boot-partition size before enabling it. It is intentionally not injected into every TI image by default yet: TOBI is a write-capable recovery environment, adds meaningful image size, and needs a defined signing and update policy for secure production systems.

Build a BeaglePlay image with:

```sh
MACHINE=beagleplay-ti ./yocto/scripts/build-tobi-sd-image-ubuntu-x86_64.sh
```

The layer carries a video-only IT66121 bridge port and extends TI's TIDSS driver to activate the AM625 DPI pipeline. U-Boot reads the monitor EDID and falls back to 1280x720 at 60 Hz when EDID is unavailable. It emits DVI-compatible TMDS video over the HDMI connector; HDMI audio, HDCP, and runtime hot-plug handling are out of scope. Output remains multiplexed to the UART, so a missing or unsupported display does not remove serial access. Linux uses its normal DRM/TIDSS and IT66121 drivers after boot.

Directly chain-loading a second K3 `u-boot.img` is deliberately not part of this first version. On AM62x, ROM, `tiboot3.bin`, `tispl.bin`, TF-A/OP-TEE, and A53 U-Boot form a staged handoff, and a second U-Boot can depend on state supplied by the earlier stages. The supported path here is to let TOBI U-Boot boot the selected distro's normal OS configuration. Keeping a fully separate stock TI U-Boot should instead use a board-supported alternate boot source or bootloader slot and reboot into that chain.
