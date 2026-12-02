SUMMARY = "TOBI board-local onboarding portal"
LICENSE = "GPL-2.0-only & Apache-2.0 & CC-BY-4.0"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/GPL-2.0-only;md5=801f80980d171dd6425610833a22dbe6"
FILESEXTRAPATHS:prepend := "${THISDIR}/../../../prototypes:"
SRC_URI = "file://serve-portal file://web-onboarding"
S = "${UNPACKDIR}"
inherit allarch

do_install() {
    install -Dm0755 ${S}/serve-portal ${D}${datadir}/tobi/serve-portal
    install -d ${D}${datadir}/tobi/portal/assets
    install -m 0644 ${S}/web-onboarding/*.html ${S}/web-onboarding/*.css ${S}/web-onboarding/*.js ${D}${datadir}/tobi/portal/
    install -m 0644 ${S}/web-onboarding/assets/* ${D}${datadir}/tobi/portal/assets/
}
FILES:${PN} = "${datadir}/tobi"
