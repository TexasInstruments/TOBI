# Include only in the OS image. All three files (FIT, marker and managed
# firmware) must be present on the actual first partition before publication.
TOBI_BOARD:am62lxx-evm = "tmds62levm"
TOBI_BOARD:am64xx-evm = "tmds64evm"
IMAGE_BASENAME:append = "-tobi-emmc"
TOBI_PERSISTENT_BOOT_FILES = "tobi-persistent-${TOBI_BOARD}.itb;tobi/recovery.itb tobi-persistent-${TOBI_BOARD}.env;tobi/persistent.env"
IMAGE_BOOT_FILES:append = " ${TOBI_PERSISTENT_BOOT_FILES}"

python () {
    if d.getVar("TOBI_PERSISTENT_EMMC") != "1" or not d.getVar("TOBI_BOARD"):
        bb.fatal("tobi-persistent-emmc requires managed eMMC firmware on TMDS62LEVM or TMDS64EVM")
    # TI's EFI list normally expands IMAGE_BOOT_FILES. Other EFI providers
    # may set an independent list that needs the same two additional files.
    efi_files = (d.getVar("IMAGE_EFI_BOOT_FILES") or "").split()
    for entry in d.getVar("TOBI_PERSISTENT_BOOT_FILES").split():
        if entry not in efi_files:
            d.appendVar("IMAGE_EFI_BOOT_FILES", " " + entry)
}

do_image_wic[depends] += "tobi-persistent-bootfiles:do_deploy virtual/bootloader:do_deploy parted-native:do_populate_sysroot mtools-native:do_populate_sysroot"
IMAGE_CMD:wic:append() {
    # Wic's bootimg-partition and bootimg-efi consume different file lists.
    # Inspect the assembled FAT filesystem before any compression or bmap.
    disk="$out.wic"
    start=$(parted -sm "$disk" unit B print | awk -F: '$1 == 1 { sub(/B$/, "", $2); print $2 }')
    [ -n "$start" ] || bbfatal "Missing eMMC user-area boot partition in $disk"
    fat="$disk@@$start"
    checkdir="${WORKDIR}/build-wic/tobi-readback"
    install -d "$checkdir"
    mcopy -o -i "$fat" ::/tobi/recovery.itb "$checkdir/recovery.itb" || bbfatal "Missing recovery FIT on FAT partition 1"
    mcopy -o -i "$fat" ::/tobi/persistent.env "$checkdir/persistent.env" || bbfatal "Missing persistent media marker"
    cmp "$checkdir/recovery.itb" "${DEPLOY_DIR_IMAGE}/tobi-persistent-${TOBI_BOARD}.itb" || bbfatal "Recovery FIT readback failed"
    cmp "$checkdir/persistent.env" "${DEPLOY_DIR_IMAGE}/tobi-persistent-${TOBI_BOARD}.env" || bbfatal "Persistent marker readback failed"
    mcopy -o -i "$fat" ::/u-boot.img "$checkdir/u-boot.img" || bbfatal "Missing U-Boot on FAT partition 1"
    LC_ALL=C grep -aFq "tobi_emmc_profile=persistent-emmc-v1-${TOBI_BOARD}" "$checkdir/u-boot.img" || \
        bbfatal "Image contains U-Boot without the ${TOBI_BOARD} eMMC recovery menu"
    LC_ALL=C grep -aFq "tobi_emmc_fit=0x90000000#conf-${TOBI_BOARD}" "$checkdir/u-boot.img" || \
        bbfatal "Image contains U-Boot with an incompatible recovery FIT configuration"
}
