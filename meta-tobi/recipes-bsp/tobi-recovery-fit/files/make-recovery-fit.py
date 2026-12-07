#!/usr/bin/env python3
"""Package a matching TOBI kernel, initramfs and EVM device tree for U-Boot."""

import argparse
import lzma
import os
from pathlib import Path
import re
import stat
import struct
import subprocess
import tempfile


# The menu loads a bounded FIT at 0x90000000. Destinations below it are
# disjoint, including the kernel's runtime extent from its ARM64 Image header.
FDT_ADDR = 0x87000000
RAMDISK_ADDR = 0x88000000
FIT_ADDR = 0x90000000
MAX_FIT_SIZE = 64 * 1024 * 1024
RESIDENT_ABI = "persistent-emmc-v1"

BOARDS = {
    "tmds62levm": ("k3-am62l3-evm", "ti,am62l3-evm", 0x82400000),
    "tmds64evm": ("k3-am642-evm", "ti,am642-evm", 0x82000000),
}


def validate_initramfs(path):
    """Check the actual installer executable and ABI stamp in the newc archive."""
    found = set()
    with lzma.open(path, format=lzma.FORMAT_XZ) as archive:
        while True:
            header = archive.read(110)
            if len(header) != 110 or header[:6] not in (b"070701", b"070702"):
                raise ValueError("expected a newc CPIO archive in the recovery initramfs")
            mode = int(header[14:22], 16)
            size = int(header[54:62], 16)
            namesize = int(header[94:102], 16)
            if not 1 <= namesize <= 4096:
                raise ValueError("invalid CPIO entry name")
            name = archive.read(namesize).removesuffix(b"\0").removeprefix(b"./")
            archive.read(-(110 + namesize) % 4)
            if name == b"TRAILER!!!":
                break
            if name in (b"usr/bin/tobi", b"etc/tobi/resident-abi"):
                if not stat.S_ISREG(mode) or size > MAX_FIT_SIZE or name in found:
                    raise ValueError("invalid or duplicate TOBI resident ABI archive entry")
                data = archive.read(size)
                if name == b"etc/tobi/resident-abi":
                    if data != (RESIDENT_ABI + "\n").encode():
                        raise ValueError("incorrect TOBI resident ABI stamp")
                elif (data[:6] != b"\x7fELF\x02\x01" or data[18:20] != b"\xb7\x00"
                      or ("TOBI_RESIDENT_ABI=" + RESIDENT_ABI).encode() not in data):
                    raise ValueError("TOBI executable lacks the AArch64 resident installer ABI")
                found.add(name)
            else:
                archive.seek(size, os.SEEK_CUR)
            archive.read(-size % 4)
    if len(found) != 2:
        raise ValueError("missing TOBI resident ABI stamp or installer executable in initramfs")


def build_fit(args):
    model, compatible, kernel_addr = BOARDS[args.board]
    dtb = args.dtb_dir / (model + ".dtb")
    compatibles = subprocess.check_output(
        ["fdtget", "-t", "s", dtb, "/", "compatible"], text=True
    ).split()
    if compatible not in compatibles:
        raise ValueError(f"{dtb} does not declare {compatible}")
    with args.kernel.open("rb") as kernel:
        header = kernel.read(64)
    if header[56:60] != b"ARM\x64":
        raise ValueError("expected an uncompressed AArch64 Linux Image")
    image_size = struct.unpack_from("<Q", header, 16)[0]
    if max(args.kernel.stat().st_size, image_size) > FDT_ADDR - kernel_addr:
        raise ValueError("recovery kernel exceeds its load region")
    if args.initramfs.stat().st_size > FIT_ADDR - RAMDISK_ADDR:
        raise ValueError("recovery initramfs exceeds its load region")
    validate_initramfs(args.initramfs)
    if not re.fullmatch(r"[A-Za-z0-9._+-]+", args.version):
        raise ValueError("invalid recovery version")

    output = args.output.resolve()
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        work = Path(temporary)
        (work / "Image").symlink_to(args.kernel.resolve())
        (work / "initramfs.xz").symlink_to(args.initramfs.resolve())
        tree = work / "board.dtb"
        if args.board == "tmds62levm":
            # Match the released AM62L recovery image's CC33xx M.2 support.
            subprocess.run(["fdtoverlay", "-i", dtb, "-o", tree,
                            args.dtb_dir / "k3-am62l3-evm-m2-cc3351.dtbo"], check=True)
        else:
            tree.symlink_to(dtb.resolve())
        if tree.stat().st_size > RAMDISK_ADDR - FDT_ADDR:
            raise ValueError("recovery device tree exceeds its load region")
        config = f"conf-{args.board}"
        (work / "recovery.its").write_text(f"""\
/dts-v1/;
/ {{
    description = "TOBI recovery {args.version} for {args.board}";
    #address-cells = <1>;
    images {{
        kernel {{
            description = "TOBI Linux kernel";
            data = /incbin/("Image");
            type = "kernel";
            arch = "arm64";
            os = "linux";
            compression = "none";
            load = <{kernel_addr:#x}>;
            entry = <{kernel_addr:#x}>;
            hash-1 {{ algo = "sha256"; }};
        }};
        ramdisk {{
            description = "TOBI initramfs (Linux unpacks XZ)";
            data = /incbin/("initramfs.xz");
            type = "ramdisk";
            arch = "arm64";
            os = "linux";
            compression = "none";
            load = <{RAMDISK_ADDR:#x}>;
            hash-1 {{ algo = "sha256"; }};
        }};
        fdt {{
            description = "{args.board} recovery device tree";
            data = /incbin/("board.dtb");
            type = "flat_dt";
            arch = "arm64";
            compression = "none";
            load = <{FDT_ADDR:#x}>;
            hash-1 {{ algo = "sha256"; }};
        }};
    }};
    configurations {{
        default = "{config}";
        {config} {{
            description = "TOBI Recovery";
            compatible = "{compatible}";
            tobi,resident-abi = "{RESIDENT_ABI}";
            kernel = "kernel";
            ramdisk = "ramdisk";
            fdt = "fdt";
        }};
    }};
}};
""", encoding="ascii")
        image = work / "recovery.itb"
        subprocess.run(["mkimage", "-f", "recovery.its", image.name], cwd=work, check=True)
        if image.stat().st_size > MAX_FIT_SIZE:
            raise ValueError("recovery FIT exceeds the firmware's 64 MiB load limit")
        os.replace(image, output)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--board", choices=BOARDS, required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--kernel", type=Path, required=True)
    parser.add_argument("--initramfs", type=Path, required=True)
    parser.add_argument("--dtb-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    try:
        build_fit(parser.parse_args())
    except (OSError, ValueError, EOFError, lzma.LZMAError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Recovery FIT build failed: {error}\n")
