SUMMARY = "TOBI - TI Out of Box Installer"
DESCRIPTION = "Terminal OS installer for Texas Instruments Sitara starter kit evaluation modules."
HOMEPAGE = "https://github.com/TexasInstruments/TOBI"
LICENSE = "GPL-2.0-only"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/GPL-2.0-only;md5=801f80980d171dd6425610833a22dbe6"

PV = "${TOBI_RECOVERY_VERSION}"

TOBI_PREBUILT ?= ""
S = "${UNPACKDIR}"

python () {
    if not os.path.isfile(d.getVar("TOBI_PREBUILT") or ""):
        raise bb.parse.SkipRecipe("TOBI_PREBUILT must point to a target-architecture tobi binary")
}

do_configure[noexec] = "1"
do_compile[noexec] = "1"
do_install[file-checksums] += "${TOBI_PREBUILT}:True"

do_install() {
    install -d ${D}${bindir}
    install -m 0755 "${TOBI_PREBUILT}" ${D}${bindir}/tobi
    if LC_ALL=C grep -aFq 'TOBI_RESIDENT_ABI=persistent-emmc-v1' ${D}${bindir}/tobi; then
        install -d ${D}${sysconfdir}/tobi
        printf 'persistent-emmc-v1\n' > ${D}${sysconfdir}/tobi/resident-abi
    fi
}

FILES:${PN} += "${bindir}/tobi ${sysconfdir}/tobi/resident-abi"
RDEPENDS:${PN} += "liblzma"
INSANE_SKIP:${PN} += "already-stripped"
