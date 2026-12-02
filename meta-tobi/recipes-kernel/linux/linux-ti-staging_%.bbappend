FILESEXTRAPATHS:prepend := "${THISDIR}/files:"

# The AM64 GP EVM already describes its 96x16 OLED and reset GPIO in DT.
SRC_URI:append:am64xx-evm = " file://tobi-oled.cfg file://0001-fbdev-ssd1307fb-clear-and-disable-display-on-shutdown.patch"
KERNEL_CONFIG_FRAGMENTS:append:am64xx-evm = " ${UNPACKDIR}/tobi-oled.cfg"

do_configure:append:am64xx-evm() {
    grep -q '^CONFIG_FB_SSD1307=m$' ${B}/.config || \
        bbfatal "TOBI OLED status requires CONFIG_FB_SSD1307=m"
    grep -q '^# CONFIG_LOGO is not set$' ${B}/.config || \
        bbfatal "TOBI OLED must not display the kernel boot logo"
}
