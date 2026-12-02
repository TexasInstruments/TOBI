SUMMARY = "TOBI boot partition configuration"
DESCRIPTION = "Deploys U-Boot environment overrides for TOBI SD-card images."
LICENSE = "GPL-2.0-only"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/GPL-2.0-only;md5=801f80980d171dd6425610833a22dbe6"

SRC_URI = "file://uEnv.txt"
S = "${UNPACKDIR}"

inherit deploy

do_deploy() {
    install -Dm0644 ${S}/uEnv.txt ${DEPLOYDIR}/tobi-uEnv.txt
}

do_deploy:append:am62lxx-evm() {
    # MAIN_UART0 is the AM62L EVM debug connector used by U-Boot.
    sed -i -e 's/console=ttyS2,/console=ttyS0,/' -e 's|/dev/ttyS2|/dev/ttyS0|' \
        "${DEPLOYDIR}/tobi-uEnv.txt"

    # TI U-Boot loads the initramfs before the FDT at 0x84f00000.
    # Place the TOBI initramfs above the FDT and overlay buffers.
    printf '\nrdaddr=0x88000000\nname_overlays=ti/k3-am62l3-evm-m2-cc3351.dtbo\n' \
        >> "${DEPLOYDIR}/tobi-uEnv.txt"
}

addtask deploy after do_install before do_build
