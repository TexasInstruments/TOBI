#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TISDK_DIR="${TISDK_DIR:-$REPO_ROOT/tisdk}"
SDK_CONFIG="${SDK_CONFIG:-processor-sdk-master-12.00.00.07.04-config.txt}"
MACHINE="${MACHINE:-am62pxx-evm}"
BITBAKE_TARGET="${1:-${BITBAKE_TARGET:-tobi-initramfs}}"

if [[ -z "${TOBI_PREBUILT:-}" && "${TOBI_PERSISTENT_EMMC:-0}" != "1" ]]; then
  echo "TOBI_PREBUILT must point to a target-architecture tobi binary" >&2
  exit 1
fi

if [[ ! -x "$TISDK_DIR/oe-layertool-setup.sh" ]]; then
  mkdir -p "$TISDK_DIR"
  find "$TISDK_DIR" -mindepth 1 -maxdepth 1 -exec rm -rf {} +
  git clone https://git.ti.com/git/arago-project/oe-layersetup.git "$TISDK_DIR"
fi

cd "$TISDK_DIR"
if [[ ! -d build ]]; then
  ./oe-layertool-setup.sh -f "configs/processor-sdk/$SDK_CONFIG"
fi

cd build
# shellcheck disable=SC1091
. conf/setenv
export BB_ENV_PASSTHROUGH_ADDITIONS="${BB_ENV_PASSTHROUGH_ADDITIONS:-} TOBI_DEFAULT_MANIFEST_URL"

if [[ -n "${TOBI_PREBUILT:-}" ]]; then
  grep -q '^TOBI_PREBUILT' conf/local.conf || \
    echo "TOBI_PREBUILT = \"$TOBI_PREBUILT\"" >> conf/local.conf
fi
if [[ -n "${DL_DIR:-}" ]]; then
  grep -q '^DL_DIR' conf/local.conf || \
    echo "DL_DIR = \"$DL_DIR\"" >> conf/local.conf
fi
if [[ -n "${SSTATE_DIR:-}" ]]; then
  grep -q '^SSTATE_DIR' conf/local.conf || \
    echo "SSTATE_DIR = \"$SSTATE_DIR\"" >> conf/local.conf
fi

# A native SDK consumer that imports a complete FIT does not build tobi-prebuilt.
bitbake-layers show-layers | grep -q "meta-tobi" || \
  bitbake-layers add-layer "$REPO_ROOT/meta-tobi"

build_args=("$BITBAKE_TARGET")
if [[ "${TOBI_PERSISTENT_EMMC:-0}" == "1" ]]; then
  case "$MACHINE" in
    am62lxx-evm|am64xx-evm) ;;
    *) echo "Persistent eMMC supports am62lxx-evm or am64xx-evm" >&2; exit 1 ;;
  esac
  case "$BITBAKE_TARGET" in
    u-boot-ti-staging) ;;
    tisdk-default-image|tisdk-jailhouse-image)
      if [[ ! -f "${TOBI_PERSISTENT_FIT:-}" || ! "${TOBI_PERSISTENT_FIT_SHA256:-}" =~ ^[0-9a-f]{64}$ ]]; then
        echo "Set TOBI_PERSISTENT_FIT and its expected TOBI_PERSISTENT_FIT_SHA256" >&2
        exit 1
      fi
      ;;
    *) echo "Use a TI SDK OS image or u-boot-ti-staging as the persistent eMMC target" >&2; exit 1 ;;
  esac
  export BB_ENV_PASSTHROUGH_ADDITIONS="${BB_ENV_PASSTHROUGH_ADDITIONS:-} TOBI_PERSISTENT_FIT TOBI_PERSISTENT_FIT_SHA256 ARAGO_RT_ENABLE TI_EXTRAS"
  build_args=(-R "$REPO_ROOT/yocto/config/persistent-emmc.conf" "$BITBAKE_TARGET")
elif [[ "${FORCE_TOBI_PREBUILT_REBUILD:-0}" == "1" ]]; then
  MACHINE="$MACHINE" bitbake -c cleansstate tobi-prebuilt
  MACHINE="$MACHINE" bitbake -c clean tobi-initramfs tobi-sd-image
fi

MACHINE="$MACHINE" bitbake "${build_args[@]}"

if [[ -n "${TOBI_EXPORT_DIR:-}" ]]; then
  mkdir -p "$TOBI_EXPORT_DIR"
  if [[ "${TOBI_PERSISTENT_EMMC:-0}" == "1" || "$BITBAKE_TARGET" == "tobi-recovery-fit" ]]; then
    # Get the current recipe's deploy path and stable link, rather than picking
    # up older release candidates or a different machine in a shared build.
    vars=$(MACHINE="$MACHINE" bitbake -e "${build_args[@]}" | sed -nE '/^(DEPLOY_DIR_IMAGE|IMAGE_LINK_NAME|TOBI_BOARD|TOBI_RECOVERY_VERSION)=/p')
    deploy_dir=$(sed -n 's/^DEPLOY_DIR_IMAGE="\(.*\)"/\1/p' <<< "$vars")
    if [[ ! -d "$deploy_dir" ]]; then
      echo "Cannot find deploy output for $MACHINE" >&2
      exit 1
    fi
    if [[ "$BITBAKE_TARGET" == "tobi-recovery-fit" ]]; then
      board=$(sed -n 's/^TOBI_BOARD="\(.*\)"/\1/p' <<< "$vars")
      version=$(sed -n 's/^TOBI_RECOVERY_VERSION="\(.*\)"/\1/p' <<< "$vars")
      fit="tobi-recovery-$board-$version.itb"
      cp -f "$deploy_dir/$fit" "$deploy_dir/$fit.sha256" "$TOBI_EXPORT_DIR/"
    else
      cp -f "$deploy_dir/u-boot.img" "$TOBI_EXPORT_DIR/u-boot-$MACHINE-persistent-emmc.img"
      if [[ "$BITBAKE_TARGET" != "u-boot-ti-staging" ]]; then
        image=$(sed -n 's/^IMAGE_LINK_NAME="\(.*\)"/\1/p' <<< "$vars")
        cp -f "$deploy_dir/$image.wic.xz" "$TOBI_EXPORT_DIR/"
        if [[ -f "$deploy_dir/$image.wic.bmap" ]]; then cp -f "$deploy_dir/$image.wic.bmap" "$TOBI_EXPORT_DIR/"; fi
      fi
    fi
  else
    find "$TISDK_DIR/build" -path "*deploy*images*" \
      \( -name "tobi-sd-image*.wic.xz" -o -name "tobi-sd-image*.wic.bmap" \
         -o -name "tobi-initramfs*.cpio.xz" \) -exec cp -f {} "$TOBI_EXPORT_DIR/" \;
  fi
fi
