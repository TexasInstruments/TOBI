#!/usr/bin/env sh
# Compile the actual dispatcher from the TI patch against host command, env and storage fixtures.
set -eu
repo=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
git apply --include=cmd/tobi_emmc_menu.c "$repo"/meta-tobi/recipes-bsp/u-boot/u-boot-ti-staging/0007-*.patch
mkdir -p linux
for header in command.h env.h env_internal.h fs.h linux/string.h malloc.h mmc.h search.h; do
    touch "$header"
done
for board in 0 1; do
    "${CC:-cc}" -std=c11 -I . "-DCONFIG_TARGET_AM62L3_EVM=$board" "$repo/tools/test-persistent-menu.c" -o menu-fixture
    ./menu-fixture
done
