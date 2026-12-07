SUMMARY = "Board-specific FIT containing the standalone TOBI recovery environment"
LICENSE = "GPL-2.0-only"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/GPL-2.0-only;md5=801f80980d171dd6425610833a22dbe6"

inherit deploy python3native

SRC_URI = "file://make-recovery-fit.py"
COMPATIBLE_MACHINE = "^(am62lxx-evm|am64xx-evm)$"
PACKAGE_ARCH = "${MACHINE_ARCH}"
DEPENDS = "dtc-native u-boot-tools-native"
S = "${UNPACKDIR}"
TOBI_BOARD:am62lxx-evm = "tmds62levm"
TOBI_BOARD:am64xx-evm = "tmds64evm"

# Run this recipe in the TOBI BSP build. The consuming OS imports the
# resulting pinned artifact even if it uses another kernel provider or an RT kernel.
do_compile[depends] += "virtual/kernel:do_deploy tobi-initramfs:do_image_complete"
do_compile() {
    ${PYTHON} "${S}/make-recovery-fit.py" --board "${TOBI_BOARD}" \
        --kernel "${DEPLOY_DIR_IMAGE}/Image" --dtb-dir "${DEPLOY_DIR_IMAGE}" \
        --initramfs "${DEPLOY_DIR_IMAGE}/tobi-initramfs-${MACHINE}.rootfs.cpio.xz" \
        --version "${TOBI_RECOVERY_VERSION}" --output "${B}/recovery.itb"
}

do_deploy() {
    name="tobi-recovery-${TOBI_BOARD}-${TOBI_RECOVERY_VERSION}.itb"
    install -Dm0644 "${B}/recovery.itb" "${DEPLOYDIR}/$name"
    (cd "${DEPLOYDIR}" && sha256sum "$name" > "$name.sha256")
}
addtask deploy after do_compile before do_build
