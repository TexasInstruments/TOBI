# Persistent eMMC firmware for TMDS62LEVM and TMDS64EVM

The experimental eMMC image needs three boot files for the same board and compatible silicon. The first two stages come from that board's TOBI 2026.12.3 filesystem-boot release. The build helper checks the published image digest and builds a new U-Boot proper (`u-boot.img`) from the same TI revision, `2549829cc194ffd9e38b755d2e10c7fc4cd971eb`. The menu patch applies after the existing filesystem-boot and MMC patches. Binman uses TI's public development signing material from that revision. Qualification on each EVM and silicon revision is still required. Customer-secured hardware requires the owner's compatible firmware and trust chain. [Release images](https://github.com/TexasInstruments/TOBI/releases/tag/v2026.12.3) · [TI U-Boot revision](https://github.com/TexasInstruments/ti-u-boot/tree/2549829cc194ffd9e38b755d2e10c7fc4cd971eb)

## Build

Use an ARM64 Linux host or a Linux container. The tested host tools ran on ARM64 Ubuntu 22.04. Install the build and image tools with the following command. On x86-64 Linux also install `gcc-aarch64-linux-gnu` and export `CROSS_COMPILE=aarch64-linux-gnu-`.

```sh
sudo apt-get install build-essential git curl xz-utils mtools device-tree-compiler \
    bison flex swig bc python3-dev python3-pyelftools python3-setuptools \
    python3-yaml python3-jsonschema python3-cryptography python3-pycryptodome \
    yamllint libgnutls28-dev libssl-dev libncurses-dev uuid-dev
```

From the repository root, pass the matching, compressed TOBI release to each command.

```sh
yocto/scripts/build-tobi-emmc-firmware.sh tmds62levm /path/to/TOBI-2026.12.3-TMDS62LEVM.img.xz
yocto/scripts/build-tobi-emmc-firmware.sh tmds64evm /path/to/TOBI-2026.12.3-TMDS64EVM.img.xz
```

Each command outputs `tiboot3.bin`, `tispl.bin` and `u-boot.img` under `out/persistent/firmware/<board>/` and prints their checksums. An optional third argument selects a different output directory. Set `UBOOT_SOURCE_ARCHIVE` to a local copy of the pinned GitHub codeload tarball for an offline build. The script verifies that archive as well. It runs Binman on just the required U-Boot proper and key nodes. The released, verified early images supply their own board firmware, TF-A and OP-TEE. When requalifying against a later BSP, build and validate the complete matching chain in Yocto.

The offline composer defaults to the `--firmware-preset tobi-2026.12.3` early stages for each EVM and verifies the menu marker in U-Boot proper. To use a separately approved chain, pass `--firmware-manifest PATH`. The JSON must contain the exact `board` and a `sha256` object mapping `tiboot3.bin`, `tispl.bin` and `u-boot.img` to their approved 64-digit digests. Obtain these values from the trusted board firmware build. The composer still checks the U-Boot menu and recovery FIT ABI. For an SDK-native WIC image, enable the managed eMMC configuration in a separate SDK build. Its image class takes the matching bootloader and boot files through the Yocto deploy tasks. [SDK build configuration](config/persistent-emmc.conf) · [WIC integration](../meta-tobi/classes/tobi-persistent-emmc.bbclass)

## Boot behavior

Once the EVM straps select **MMCSD filesystem boot from the eMMC user area**, U-Boot gives the user five seconds to select recovery on the board UART. The timeout starts the installed OS. The menu always selects eMMC hardware partition 0, even with an SD card inserted. Only the OS branch imports the installed eMMC distribution's environment. Its fallback limits standard bootflow discovery to eMMC. Imported distribution scripts must also address eMMC. The persistent image composer qualifies the OS environment separately. [Board boot-mode settings](../docs/boot-guide.json)

The recovery entry loads `/tobi/recovery.itb` from eMMC filesystem partition 1. It selects the compiled board-specific FIT configuration, limits staging to 64 MiB at `0x90000000`, and passes the current eMMC hardware CID and `tobi.resident=1` to Linux. A failed boot restores the initial U-Boot environment and redisplays the menu without a timeout. With a missing or unreadable eMMC, this firmware returns to its menu. A board strapped for SD boot starts the SD card's own firmware.

Bench acceptance includes booting the normal OS with and without an SD card, selecting recovery with a nonbootable OS, validating the eMMC CID in `/proc/cmdline`, and returning cleanly from an invalid recovery FIT. Run those cases separately on each EVM before offering a hardware-qualified image.
