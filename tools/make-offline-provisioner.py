#!/usr/bin/env python3
"""Add local persistent eMMC images to a bootable Experimental TOBI installer SD."""
import argparse
import hashlib
import json
import lzma
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile

SECTOR = 512
MIB = 1024 * 1024
MAX_FILE = (1 << 32) - 1
BOARDS = {"tmds62levm": "am62l3-evm", "tmds64evm": "am642-evm"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def align(size, block):
    return (size + block - 1) // block * block


def describe(image, board):
    require(image.is_file() and image.name.endswith(".img.zst"), f"Expected a regular .img.zst file: {image}")
    sidecar = image.with_name(image.name + ".tobi.json")
    require(sidecar.is_file() and sidecar.stat().st_size <= 65536, f"Missing or oversized descriptor: {sidecar}")
    raw = sidecar.read_bytes()
    data = json.loads(raw)
    require(isinstance(data, dict) and data.get("devices") == [board]
            and data.get("format") == "img.zst" and data.get("install_profile") == "persistent-emmc-v1",
            f"Descriptor does not describe a managed {board} eMMC image: {sidecar}")
    size = image.stat().st_size
    require(0 < size <= MAX_FILE, f"Compressed image exceeds the FAT32 file-size limit or is empty: {image}")
    require(type(data.get("image_download_size")) is int and data["image_download_size"] == size
            and type(data.get("extract_size")) is int and data["extract_size"] > 0,
            f"Invalid image sizes in {sidecar}")
    for field in ("image_download_sha256", "extract_sha256"):
        require(isinstance(data.get(field), str) and re.fullmatch(r"[0-9a-fA-F]{64}", data[field]),
                f"Invalid {field} in {sidecar}")
    for field in ("id", "name", "description", "version", "release_date", "channel", "url"):
        require(isinstance(data.get(field), str) and data[field], f"Missing {field} in {sidecar}")
    for name in (image.name, sidecar.name):
        require(len(name.encode("utf-16-le")) <= 510 and not re.search(r'[<>:"/\\|?*\x00-\x1f]', name)
                and name.partition(".")[0].upper() not in
                {"CON", "PRN", "AUX", "NUL", *(f"COM{i}" for i in range(1, 10)), *(f"LPT{i}" for i in range(1, 10))},
                f"Invalid FAT filename: {name}")
    return data, raw


def has_image_source_helper(initrd):
    # Walk the released xz/newc format without extracting archive paths.
    with lzma.open(initrd, "rb") as src:
        while True:
            header = src.read(110)
            require(len(header) == 110 and header[:6] in (b"070701", b"070702"),
                    "The installer initramfs must contain a newc archive")
            mode = int(header[14:22], 16)
            size = int(header[54:62], 16)
            name_size = int(header[94:102], 16)
            require(0 < name_size <= 4096, "Invalid initramfs filename")
            name = src.read(name_size)
            require(len(name) == name_size and name.endswith(b"\0"), "Truncated initramfs filename")
            src.read((-110 - name_size) % 4)
            if name == b"TRAILER!!!\0":
                return False
            if name.removeprefix(b"./") == b"usr/share/tobi/mount-image-source\0":
                return (mode & 0o170000 == 0o100000 and bool(mode & 0o111)
                        and b"TOBI_IMAGES" in src.read(min(size, MIB)))
            src.seek(align(size, 4), os.SEEK_CUR)


def check_installer(disk, work, board):
    size = disk.stat().st_size
    with disk.open("rb") as src:
        mbr = src.read(SECTOR)
        require(len(mbr) == SECTOR and mbr[510:] == b"\x55\xaa" and size % SECTOR == 0,
                "Expected an installer SD with a 512-byte MBR")
        p1, p2 = [struct.unpack_from("<B3xB3xII", mbr, 446 + i * 16) for i in range(2)]
        require(mbr[478:510] == bytes(32) and p1[0] == 0x80 and p1[1] in (0x0b, 0x0c)
                and p2[:2] == (0, 0x83) and p1[2] and p1[3] and p2[3]
                and p1[2] + p1[3] <= p2[2] and p2[2] + p2[3] <= size // SECTOR,
                "Expected bootable FAT partition 1, Linux partition 2 and two empty MBR entries")
        src.seek(p2[2] * SECTOR + 1024 + 56)
        require(src.read(2) == b"\x53\xef", "Installer partition 2 is missing its ext filesystem")
    boot = f"{disk}@@{p1[2] * SECTOR}"
    model = BOARDS[board]
    tree = work / "board.dtb"
    subprocess.run(["mcopy", "-i", boot, f"::/recovery/dtb/ti/k3-{model}.dtb", tree], check=True)
    compatible = subprocess.check_output(["fdtget", "-t", "s", tree, "/", "compatible"], text=True).split()
    require("ti," + model in compatible, f"The installer DTB does not match {board}")
    for name in ("tiboot3.bin", "tispl.bin", "u-boot.img"):
        subprocess.run(["mdir", "-b", "-i", boot, "::/" + name], check=True, stdout=subprocess.DEVNULL)
    kernel = work / "Image"
    subprocess.run(["mcopy", "-i", boot, "::/recovery/Image", kernel], check=True)
    with kernel.open("rb") as src:
        src.seek(56)
        require(src.read(4) == b"ARM\x64", "Missing ARM64 kernel header on the installer")
    initrd = work / "initramfs.xz"
    subprocess.run(["mcopy", "-i", boot, "::/recovery/uInitrd", initrd], check=True)
    require(has_image_source_helper(initrd),
            "This installer lacks the Experimental TOBI_IMAGES runtime. Supply the matching Experimental installer SD.")
    return size


def check_digest(stream, size, expected, name):
    digest = hashlib.sha256()
    count = 0
    while chunk := stream.read(MIB):
        count += len(chunk)
        require(count <= size, f"{name} exceeds the size in its descriptor")
        digest.update(chunk)
    require(count == size and digest.hexdigest() == expected.lower(), f"Size or SHA-256 mismatch for {name}")


def verify_copy(fat, image, metadata):
    cmd = ["mtype", "-i", fat, "::/" + image.name]
    with subprocess.Popen(cmd, stdout=subprocess.PIPE) as copied:
        check_digest(copied.stdout, metadata["image_download_size"], metadata["image_download_sha256"], image.name)
        require(copied.wait() == 0, f"Could not read back {image.name}")
    with subprocess.Popen(cmd, stdout=subprocess.PIPE) as copied:
        with subprocess.Popen(["zstd", "-dc"], stdin=copied.stdout, stdout=subprocess.PIPE) as decoded:
            copied.stdout.close()
            check_digest(decoded.stdout, metadata["extract_size"], metadata["extract_sha256"],
                         f"expanded {image.name}")
            require(decoded.wait() == 0 and copied.wait() == 0, f"Could not decode {image.name}")


def build(board, installer, images, output):
    require(installer.is_file() and installer.name.endswith((".img", ".img.xz", ".wic", ".wic.xz")),
            "Installer SD must be a regular .img or .wic file, optionally XZ-compressed")
    require(output.name.endswith(".img") and not os.path.lexists(output), "Provide an unused .img output path")
    entries = []
    names = set()
    for image in images:
        data, descriptor = describe(image, board)
        require(image.name.casefold() not in names, f"Duplicate FAT filename: {image.name}")
        names.add(image.name.casefold())
        entries.append((image, data, descriptor))
    with tempfile.TemporaryDirectory(prefix=".tobi-offline-", dir=output.parent) as tmp:
        work = Path(tmp)
        disk = work / "installer.img"
        opener = lzma.open if installer.name.endswith(".xz") else open
        with opener(installer, "rb") as src, disk.open("xb") as dst:
            shutil.copyfileobj(src, dst, length=MIB)
        size = check_installer(disk, work, board)
        start = align(size, MIB) // SECTOR
        used = sum(data["image_download_size"] + len(descriptor) for _, data, descriptor in entries)
        # Leave room for FATs, cluster rounding, long directory entries and alignment.
        length = align(max(64 * MIB, used + used // 20 + 8 * MIB + len(entries) * 65536), MIB) // SECTOR
        require(start + length <= 1 << 32, "Images exceed the MBR disk-size limit")
        with disk.open("r+b") as fp:
            fp.truncate((start + length) * SECTOR)
            fp.seek(478)
            # The saturated CHS fields identify an LBA-addressed FAT32 partition.
            fp.write(struct.pack("<B3sB3sII", 0, b"\xfe\xff\xff", 0x0c, b"\xfe\xff\xff", start, length))
        fat = f"{disk}@@{start * SECTOR}"
        subprocess.run(["mformat", "-i", fat, "-F", "-T", str(length), "-H", str(start),
                        "-v", "TOBI_IMAGES", "::"], check=True)
        with disk.open("rb") as src:
            src.seek(start * SECTOR + 71)
            require(src.read(19) == b"TOBI_IMAGESFAT32   ", "Invalid FAT32 source volume label")
        for image, data, descriptor in entries:
            name = image.name + ".tobi.json"
            desc_copy = work / "descriptor.json"
            desc_copy.write_bytes(descriptor)
            subprocess.run(["mcopy", "-i", fat, desc_copy, "::/" + name], stdin=subprocess.DEVNULL, check=True)
            subprocess.run(["mcopy", "-i", fat, image.resolve(), "::/" + image.name], stdin=subprocess.DEVNULL, check=True)
            require(subprocess.check_output(["mtype", "-i", fat, "::/" + name]) == descriptor,
                    f"Descriptor readback failed: {name}")
            verify_copy(fat, image, data)
        # Link a completed image atomically, preserving any concurrent writer's output.
        os.link(disk, output)
    print(f"{output} ({output.stat().st_size} bytes)")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--board", choices=BOARDS, required=True)
    parser.add_argument("--installer-sd", type=Path, required=True)
    parser.add_argument("--image", type=Path, action="append", required=True, help="managed .img.zst with sibling .tobi.json")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    try:
        build(args.board, args.installer_sd, args.image, args.output)
    except (ValueError, OSError, EOFError, lzma.LZMAError, subprocess.SubprocessError) as exc:
        sys.exit(str(exc))
