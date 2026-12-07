FILESEXTRAPATHS:prepend := "${THISDIR}/${PN}:"

SRC_URI:append = " \
    file://0003-spl-tobi-boot-mmc-from-filesystem.patch \
    file://0004-env-find-tobi-emmc-without-sd.patch \
    file://0005-mmc-permit-read-only-sd-cid.patch \
    file://0008-ti-k3-boot-led.patch \
    file://0009-ti-am68-am69-user-heartbeat-leds.patch \
"

# Start with BeaglePlay while the menu and media mappings are hardware-tested.
SRC_URI:append:beagleplay-ti = " \
    file://0001-board-beagleplay-add-TOBI-recovery-boot-menu.patch \
    file://0002-board-beagleplay-enable-IT66121-HDMI-boot-menu.patch \
    file://0006-beagleplay-identify-recovery-boot-card.patch \
    file://recolor-ti-logo.py \
"

TOBI_PERSISTENT_EMMC ?= "0"
TOBI_EMMC_MENU_PATCH = "${@' file://0007-ti-evm-persistent-emmc-menu.patch' if d.getVar('TOBI_PERSISTENT_EMMC') == '1' else ''}"
SRC_URI:append:am62lxx-evm = "${TOBI_EMMC_MENU_PATCH}"
SRC_URI:append:am64xx-evm = "${TOBI_EMMC_MENU_PATCH}"

inherit python3native

# Both K3 SPL stages must load TOBI's boot files from partition 1. Check the
# generated configurations so a BSP change cannot silently restore raw boot.
do_configure:append() {
    for config_file in $(find ${B} -name .config -type f); do
        if grep -qx 'CONFIG_ARCH_K3=y' "$config_file" && grep -qx 'CONFIG_ARM64=y' "$config_file"; then
            grep -qx 'CONFIG_TOBI_BOOT_LED=y' "$config_file" || \
                bbfatal "The TOBI U-Boot proper must include the board boot LED in $config_file"
        fi
        if grep -q '^CONFIG_ARCH_K3=y$' "$config_file" && \
           grep -q '^CONFIG_SPL_MMC=y$' "$config_file"; then
            for option in SPL_TOBI_MMC_FS_BOOT SYS_MMCSD_FS_BOOT SPL_FS_FAT SPL_LIBDISK_SUPPORT; do
                grep -q "^CONFIG_$option=y$" "$config_file" || \
                    bbfatal "TOBI filesystem boot requires CONFIG_$option=y in $config_file"
            done
            grep -q '^CONFIG_SYS_MMCSD_FS_BOOT_PARTITION=1$' "$config_file" || \
                bbfatal "TOBI filesystem boot requires FAT partition 1 in $config_file"
        fi
        if [ "${TOBI_PERSISTENT_EMMC}" = "1" ] && \
           grep -Eq '^CONFIG_TARGET_(AM62L3_EVM|AM642_A53_EVM)=y$' "$config_file"; then
            for option in CMD_TOBI_EMMC_MENU CMD_BOOTMENU CMD_BOOTM FIT HUSH_PARSER CMD_MMC CMD_FAT CMD_BOOTFLOW_FULL; do
                grep -q "^CONFIG_$option=y$" "$config_file" || \
                    bbfatal "Persistent eMMC firmware requires CONFIG_$option=y in $config_file"
            done
            grep -q '^CONFIG_BOOTCOMMAND="tobi_emmc_menu"$' "$config_file" || \
                bbfatal "Persistent eMMC firmware must start the TOBI menu in $config_file"
        fi
    done
}

do_deploy:append:beagleplay-ti() {
    ${PYTHON} ${UNPACKDIR}/recolor-ti-logo.py \
        ${S}/tools/logos/ti_logo_414x97_32bpp.bmp \
        ${DEPLOYDIR}/ti_logo_414x97_32bpp.bmp.gz
}
