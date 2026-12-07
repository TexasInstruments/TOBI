#!/usr/bin/env bash
# Build the eMMC menu into TI U-Boot proper. Reuse the released board's
# filesystem-boot early stages, verified before extracting them.
set -euo pipefail

if [[ $# -lt 2 || $# -gt 3 ]]; then
    echo "Usage: $0 {tmds62levm|tmds64evm} TOBI-2026.12.3-BOARD.img.xz [output-directory]" >&2
    exit 2
fi
board=$1
release=$2
repo=$(cd "$(dirname "$0")/../.." && pwd)
dest=${3:-"$repo/out/persistent/firmware/$board"}
case "$board" in
    tmds62levm)
        config=am62lx_evm_defconfig
        targets="-i custMpk -i custMpk-crt -i custMpk-key -i u-boot.img"
        release_sha=884f756ae9ea16ef8a61d559bf4534f29ce6528851760966eec3469e9e9d2215
        ;;
    tmds64evm)
        config=am64x_evm_a53_defconfig
        targets="-i custMpk -i u-boot"
        release_sha=39c2615765be8ffd0165886373f74b12bab0885b010f912685844c192b1b6ef5
        ;;
    *) echo "Unsupported board: $board" >&2; exit 2 ;;
esac

revision=2549829cc194ffd9e38b755d2e10c7fc4cd971eb
source_sha=510d54bda77f902e22ac5a16afd1193af8a5fd499b5154d75f2c94183b6835d0
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/src" "$work/output"

printf '%s  %s\n' "$release_sha" "$release" | sha256sum --check --status || {
    echo "Release image verification failed for $board" >&2; exit 1
}
xz -dc -- "$release" > "$work/release.img"
# Both pinned releases start FAT partition 1 at sector 2048.
for file in tiboot3.bin tispl.bin; do
    mcopy -i "$work/release.img@@1048576" "::/$file" "$work/output/$file"
done

source_archive=${UBOOT_SOURCE_ARCHIVE:-"$work/ti-u-boot.tar.gz"}
if [[ -z ${UBOOT_SOURCE_ARCHIVE:-} ]]; then
    curl -fLsS --retry 3 "https://codeload.github.com/TexasInstruments/ti-u-boot/tar.gz/$revision" -o "$source_archive"
fi
printf '%s  %s\n' "$source_sha" "$source_archive" | sha256sum --check --status || {
    echo "TI U-Boot source verification failed" >&2; exit 1
}
tar xzf "$source_archive" -C "$work/src" --strip-components=1
patchdir="$repo/meta-tobi/recipes-bsp/u-boot/u-boot-ti-staging"
for patch in "$patchdir"/000{3,4,5,7,8,9}-*.patch; do
    git -C "$work/src" apply --check "$patch"
    git -C "$work/src" apply "$patch"
done

export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-1774551508}
make -C "$work/src" O="$work/build" "$config"
if ! grep -qx 'CONFIG_TOBI_BOOT_LED=y' "$work/build/.config"; then
    echo "The $board U-Boot proper is missing its boot LED configuration" >&2
    exit 1
fi
# Request only the U-Boot proper packaging nodes. The other binman images
# require separate BL1/BL31/TIFS/TEE builds and are supplied by the release.
make -C "$work/src" -j"${JOBS:-$(nproc)}" O="$work/build" "BINMAN_.binman_stamp=$targets" .binman_stamp
cp "$work/build/u-boot.img" "$work/output/u-boot.img"
fdtget -l "$work/output/u-boot.img" /configurations >/dev/null
LC_ALL=C grep -aFq "tobi_emmc_profile=persistent-emmc-v1-$board" "$work/output/u-boot.img"

mkdir -p "$dest"
for file in tiboot3.bin tispl.bin u-boot.img; do
    install -m 0644 "$work/output/$file" "$dest/$file"
done
(cd "$dest" && sha256sum tiboot3.bin tispl.bin u-boot.img)
