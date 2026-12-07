SUMMARY = "Import a digest-pinned TOBI recovery FIT for a persistent eMMC OS image"
LICENSE = "GPL-2.0-only"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/GPL-2.0-only;md5=801f80980d171dd6425610833a22dbe6"

inherit deploy

COMPATIBLE_MACHINE = "^(am62lxx-evm|am64xx-evm)$"
PACKAGE_ARCH = "${MACHINE_ARCH}"
DEPENDS = "dtc-native"
TOBI_BOARD:am62lxx-evm = "tmds62levm"
TOBI_BOARD:am64xx-evm = "tmds64evm"
TOBI_COMPATIBLE:am62lxx-evm = "ti,am62l3-evm"
TOBI_COMPATIBLE:am64xx-evm = "ti,am642-evm"

TOBI_PERSISTENT_FIT ?= ""
TOBI_PERSISTENT_FIT_SHA256 ?= ""
do_deploy[file-checksums] += "${@d.getVar('TOBI_PERSISTENT_FIT') + ':True' if d.getVar('TOBI_PERSISTENT_FIT') else ''}"
do_deploy() {
    [ "${TOBI_PERSISTENT_EMMC}" = "1" ] || bbfatal "Set TOBI_PERSISTENT_EMMC = 1 for the managed firmware build"
    [ -f "${TOBI_PERSISTENT_FIT}" ] || bbfatal "Set TOBI_PERSISTENT_FIT to an independently built recovery FIT"
    install -d "${DEPLOYDIR}"
    fit="${DEPLOYDIR}/tobi-persistent-${TOBI_BOARD}.itb"
    install -m 0644 "${TOBI_PERSISTENT_FIT}" "$fit"
    digest=$(sha256sum "$fit" | cut -d' ' -f1)
    [ "$digest" = "${TOBI_PERSISTENT_FIT_SHA256}" ] || bbfatal "TOBI_PERSISTENT_FIT_SHA256 does not match the recovery FIT"
    [ "$(wc -c < "$fit")" -le 67108864 ] || bbfatal "Recovery FIT exceeds the 64 MiB staging limit"
    [ "$(fdtget -t s "$fit" /configurations/conf-${TOBI_BOARD} compatible)" = "${TOBI_COMPATIBLE}" ] || \
        bbfatal "Recovery FIT lacks the expected configuration for ${TOBI_BOARD}"
    [ "$(fdtget -t s "$fit" /configurations/conf-${TOBI_BOARD} tobi,resident-abi)" = "persistent-emmc-v1" ] || \
        bbfatal "Recovery FIT lacks the persistent eMMC installer ABI"
    printf 'format=1\nboard=%s\nfit_sha256=%s\n' "${TOBI_BOARD}" "$digest" > "${DEPLOYDIR}/tobi-persistent-${TOBI_BOARD}.env"
}
addtask deploy after do_prepare_recipe_sysroot before do_build
