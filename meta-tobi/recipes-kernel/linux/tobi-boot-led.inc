FILESEXTRAPATHS:prepend := "${THISDIR}/files:"

SRC_URI:append:k3 = " file://0003-arm64-dts-ti-keep-heartbeat-lit-at-handoff.patch file://tobi-heartbeat.cfg"
KERNEL_CONFIG_FRAGMENTS:append:k3 = " ${UNPACKDIR}/tobi-heartbeat.cfg"

# The two SK boards have dedicated user LEDs outside the vendor's LED nodes.
SRC_URI:append:am68-sk = " file://0002-ti-am68-am69-user-heartbeat-leds.patch"
SRC_URI:append:am69-sk = " file://0002-ti-am68-am69-user-heartbeat-leds.patch"
