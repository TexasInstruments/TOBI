#!/bin/sh
# Compile the LED lifecycle and TPIC2810 driver shipped in 0008 against host I/O.
set -eu
repo=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
git apply --include='arch/arm/mach-k3/tobi-*' --include='drivers/gpio/tpic2810.c' \
    "$repo"/meta-tobi/recipes-bsp/u-boot/u-boot-ti-staging/0008-ti-k3-boot-led.patch
mkdir -p asm dm linux
for header in asm/global_data.h asm/gpio.h cyclic.h dm.h dm/ofnode.h i2c.h led.h tobi_boot_led.h linux/string.h; do
    touch "$header"
done
"${CC:-cc}" -std=c11 -Wall -Wextra -Werror -Wno-unused-parameter -I . \
    "$repo/tools/test-boot-led-runtime.c" -o check
./check
