SUMMARY = "TOBI initramfs init script"
LICENSE = "GPL-2.0-only"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/GPL-2.0-only;md5=801f80980d171dd6425610833a22dbe6"

SRC_URI = "file://init file://mount-image-source file://wifi-udhcpc file://sync-clock file://tobi-ap file://wired-network file://wired-udhcpc file://dhcp-resolver"

S = "${UNPACKDIR}"
TOBI_DEFAULT_MANIFEST_URL ?= ""

do_install() {
    install -d ${D}/
    install -m 0755 ${S}/init ${D}/init
    for script in mount-image-source wired-network wired-udhcpc dhcp-resolver; do
        install -Dm0755 ${S}/$script ${D}${datadir}/tobi/$script
    done
    install -Dm0755 ${S}/wifi-udhcpc ${D}${datadir}/tobi/wifi-udhcpc
    install -Dm0755 ${S}/tobi-ap ${D}${datadir}/tobi/tobi-ap
    install -Dm0755 ${S}/sync-clock ${D}${datadir}/tobi/sync-clock
}

FILES:${PN} += "/init ${datadir}/tobi/mount-image-source ${datadir}/tobi/wifi-udhcpc ${datadir}/tobi/sync-clock ${datadir}/tobi/tobi-ap ${datadir}/tobi/wired-network ${datadir}/tobi/wired-udhcpc ${datadir}/tobi/dhcp-resolver"

python tobi_install_catalog_default() {
    from pathlib import Path
    source = d.getVar("TOBI_DEFAULT_MANIFEST_URL") or ""
    if source:
        if len(source.splitlines()) != 1 or source.strip() != source:
            bb.fatal("TOBI_DEFAULT_MANIFEST_URL must be a single catalog source")
        path = Path(d.getVar("D")) / d.getVar("sysconfdir").lstrip("/") / "tobi/manifest-url"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(source + "\n", encoding="utf-8")
}
do_install[postfuncs] += "tobi_install_catalog_default"
