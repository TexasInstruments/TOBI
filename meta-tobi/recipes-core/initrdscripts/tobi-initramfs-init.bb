SUMMARY = "TOBI initramfs init script"
LICENSE = "GPL-2.0-only"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/GPL-2.0-only;md5=801f80980d171dd6425610833a22dbe6"

SRC_URI = "file://init file://wifi-udhcpc file://sync-clock file://tobi-ap file://wired-network file://wired-udhcpc file://dhcp-resolver"

S = "${UNPACKDIR}"

do_install() {
    install -d ${D}/
    install -m 0755 ${S}/init ${D}/init
    for script in wired-network wired-udhcpc dhcp-resolver; do
        install -Dm0755 ${S}/$script ${D}${datadir}/tobi/$script
    done
    install -Dm0755 ${S}/wifi-udhcpc ${D}${datadir}/tobi/wifi-udhcpc
    install -Dm0755 ${S}/tobi-ap ${D}${datadir}/tobi/tobi-ap
    install -Dm0755 ${S}/sync-clock ${D}${datadir}/tobi/sync-clock
}

FILES:${PN} += "/init ${datadir}/tobi/wifi-udhcpc ${datadir}/tobi/sync-clock ${datadir}/tobi/tobi-ap ${datadir}/tobi/wired-network ${datadir}/tobi/wired-udhcpc ${datadir}/tobi/dhcp-resolver"
