#!/usr/bin/env python3
"""Compose a digest-pinned TI/Armbian disk image for resident eMMC boot, without mounts."""

import argparse
from contextlib import contextmanager
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile
from urllib.parse import quote, urlsplit

SECTOR = 512
MIB = 1024 * 1024
BOARDS = {
    "tmds62levm": ("am62lxx", "ti,am62l3-evm"),
    "tmds64evm": ("am64xx", "ti,am642-evm"),
}
LOADERS = ("tiboot3.bin", "tispl.bin", "u-boot.img")
# Early filesystem-boot stages from the same board-specific TOBI 2026.12.3
# releases pinned by build-tobi-emmc-firmware.sh.
EARLY_STAGE_SHA256 = {
    "tmds62levm": {
        "tiboot3.bin": "f11396259da9ba71e3113b8f13a19ad28d87fe0eae09be47a3ba2e2f79125db2",
        "tispl.bin": "e3b7f2c855fda9f8499e9ecb00f28c39251443c2ac51f5d7f1c62f5bf61a372e",
    },
    "tmds64evm": {
        "tiboot3.bin": "681a5679b4b5c7cb50ca6f825a9c242a0015fd627e4cb62e4381f1495d887355",
        "tispl.bin": "23f97279fdaf9ff52c58ebfef0cb34f4add4a2bf14c3689325ab98ccdd6633a0",
    },
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def sha256(path):
    with path.open("rb") as stream:
        digest = hashlib.sha256()
        for chunk in iter(lambda: stream.read(MIB), b""):
            digest.update(chunk)
        return digest.hexdigest()


def known_family(entry, board):
    image_id = entry["id"]
    machine = BOARDS[board][0]
    sdk = "12.01.00.05.03"
    if entry.get("version") == sdk:
        for rt in ("", "-rt"):
            if image_id == f"tisdk-default{rt}-{machine}-{sdk}":
                return "sdk"
            if board == "tmds62levm" and image_id == f"tisdk-jailhouse{rt}-{machine}-{sdk}":
                return "sdk"
            if image_id == f"tisdk-buildroot{rt}-{machine}-{sdk}":
                return "buildroot"
            if image_id == f"tisdk-debian-trixie{rt}-{board}-{sdk}":
                return "debian"
    variants = {
        "26.11.3": ["trixie-minimal", "resolute-minimal"],
        "26.11.2": ["trixie-homeassistant", "trixie-omv"],
        "26.8.7": ["sid-kali"],
    }
    if board == "tmds62levm":
        variants["26.11.3"] += ["resolute-kde-plasma", "resolute-gnome"]
    if any(image_id == f"armbian-{variant}-{board}-{version}"
           for version, names in variants.items() for variant in names):
        return "debian"
    raise ValueError(f"No experimental eMMC boot profile for {image_id} on {board}")


def select_source(args):
    catalog = json.loads(args.catalog.read_text())
    entries = [e for e in catalog["images"] if e["id"] == args.image_id]
    require(len(entries) == 1, "Expected one publisher image with that ID")
    entry = entries[0]
    require(args.board in entry["devices"] and not entry.get("install_profile"),
            "Source entry must be an unmodified publisher image for this board")
    require(re.fullmatch(r"[0-9a-fA-F]{64}", entry.get("image_download_sha256") or "")
            and (entry.get("image_download_size") or 0) > 0, "Missing publisher checksum or size")
    return entry, known_family(entry, args.board)


def read_exact(stream, size):
    data = stream.read(size)
    require(len(data) == size, "Publisher image ended before the expected disk offset")
    return data


def partition_layout(mbr, family):
    require(len(mbr) == SECTOR and mbr[510:] == b"\x55\xaa", "Expected DOS MBR")
    parts = []
    for i in range(4):
        offset = 446 + 16 * i
        kind = mbr[offset + 4]
        start, length = struct.unpack_from("<II", mbr, offset + 8)
        parts.append((kind, start, length))
    (kind, boot, size), (linux_type, root, root_size), *rest = parts
    require(kind in (0x06, 0x0b, 0x0c, 0x0e) and boot > 0 and size > 0
            and linux_type == 0x83 and root >= boot + size and root_size * SECTOR >= 2048
            and rest == [(0, 0, 0), (0, 0, 0)], "Expected non-overlapping FAT p1 and Linux p2")
    expected = {"sdk": (128,), "buildroot": (64,), "debian": (256, 512, 1024)}
    require(size * SECTOR in [n * MIB for n in expected[family]],
            "Boot partition size differs from the release profile")
    return boot * SECTOR, size * SECTOR, root * SECTOR, (root + root_size) * SECTOR


def patch_uenv(original, family):
    lines = original.decode("ascii").splitlines()
    settings = {}
    for line in lines:
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        key, sep, value = line.partition("=")
        require(sep and key not in settings, "Unrecognized or duplicate uEnv setting")
        settings[key] = value
    if family != "debian":
        require(set(settings) <= {"optargs"} and
                settings.get("optargs", "") in ("", "vt.global_cursor_default=0", "vt.global_cursor_default=0 cma=64M"),
                "Unrecognized TI SDK/Buildroot uEnv")
        return original

    required = {
        "bootpart": "1:1", "bootdir": "", "name_rd": "uInitrd",
        "get_rd_mmc": "load mmc ${bootpart} ${rdaddr} ${bootdir}/${name_rd}",
    }
    require(all(settings.get(k) == v for k, v in required.items()), "Unrecognized distro MMC environment")
    uuid = settings.get("finduuid", "")
    require(uuid in (r"part uuid \${boot} 1:2 uuid", "part uuid ${boot} 1:2 uuid"),
            "Unrecognized distro root partition lookup")
    command = "run get_rd_${boot}; env set rd_spec ${rdaddr}:${filesize}; setexpr fdtfile sub ti/ti ti; run bootcmd_ti_mmc"
    badge = 'if test "${fdtfile}" = "ti/k3-am62l3-beaglebadge.dtb"; then setenv rdaddr 0x84900000; setenv name_overlays ti/k3-am62l3-badge-eink-gdey042t81.dtbo; fi'
    require(settings.get("uenvcmd") in (command, "run check_beaglebadge; " + command)
            and settings.get("check_beaglebadge", badge) == badge
            and ("check_beaglebadge;" not in settings["uenvcmd"] or "check_beaglebadge" in settings)
            and settings.get("optargs", "") in ("", "vt.global_cursor_default=0")
            and set(settings) <= set(required) | {"finduuid", "uenvcmd", "optargs", "check_beaglebadge"},
            "Unrecognized distro startup command or override")
    replacements = {
        b"bootpart=1:1": b"bootpart=0:1",
        ("finduuid=" + uuid).encode(): b"finduuid=part uuid mmc 0:2 uuid",
    }
    result = []
    for line in original.splitlines(keepends=True):
        setting = line.rstrip(b"\r\n")
        result.append(replacements.get(setting, setting) + line[len(setting):])
    return b"".join(result)


def firmware_hashes(board, manifest=None):
    if manifest is None:
        return EARLY_STAGE_SHA256[board]
    approved = json.loads(manifest.read_text())
    hashes = approved.get("sha256")
    require(approved.get("board") == board and isinstance(hashes, dict) and
            set(hashes) == set(LOADERS) and all(isinstance(value, str) and
            re.fullmatch(r"[0-9a-fA-F]{64}", value) for value in hashes.values()),
            "Expected a matching board and approved SHA-256 for all three firmware stages")
    return {name: value.lower() for name, value in hashes.items()}


def validate_payload(board, firmware, fit, approved_hashes):
    for name in LOADERS:
        path = firmware / name
        require(path.is_file() and path.stat().st_size > 0, f"Missing firmware component {path}")
    for name, expected in approved_hashes.items():
        require(sha256(firmware / name) == expected, f"{name} is not the approved {board} firmware")
    marker = f"tobi_emmc_profile=persistent-emmc-v1-{board}\0".encode()
    require(marker in (firmware / "u-boot.img").read_bytes(), "U-Boot lacks the matching resident menu")
    size = fit.stat().st_size
    with fit.open("rb") as stream:
        require(40 <= size <= 64 * MIB and read_exact(stream, 8) == struct.pack(">II", 0xd00dfeed, size),
                "Expected an inline FIT within the 64 MiB firmware load window")
    config = f"/configurations/conf-{board}"
    values = subprocess.check_output(["fdtget", "-t", "s", fit, config, "compatible",
                                     config, "tobi,resident-abi", config, "kernel",
                                     config, "ramdisk", config, "fdt", "/images/kernel", "type",
                                     "/images/ramdisk", "type", "/images/fdt", "type"], text=True).splitlines()
    require(values == [BOARDS[board][1], "persistent-emmc-v1", "kernel", "ramdisk", "fdt", "kernel", "ramdisk", "flat_dt"],
            "FIT does not contain a matching persistent-capable board configuration")


def modify_fat(path, board, inputs, family, work):
    def mtool(command, *params, capture=False):
        return subprocess.run([command, "-i", path, *params], capture_output=capture, check=True).stdout
    contents = {s.rstrip("/").rsplit("/", 1)[-1].lower()
                for s in mtool("mdir", "-b", "::/", capture=True).decode().splitlines()}
    require(set(LOADERS) <= contents and "tobi" not in contents and "recovery" not in contents,
            "Boot volume is missing its vendor firmware or is already a recovery image")
    if family == "debian":
        require({"armbianenv.txt", "uenv.txt", "uinitrd", "image"} <= contents, "Unrecognized distro boot volume")
    elif family == "sdk":
        require({"efi", "image", "uenv.txt"} <= contents, "Unrecognized TI SDK boot volume")
    if family == "buildroot" and "uenv.txt" not in contents:
        require(board == "tmds64evm", "Missing AM62L Buildroot environment")

    sources = {name: inputs / name for name in LOADERS}
    if "uenv.txt" in contents:
        uenv = work / "uEnv.txt"
        mtool("mcopy", "::/uEnv.txt", uenv)
        original = uenv.read_bytes()
        patched = patch_uenv(original, family)
        if patched != original:
            uenv.write_bytes(patched)
            sources["uEnv.txt"] = uenv
    marker = work / "persistent.env"
    fit = inputs / "recovery.itb"
    marker.write_text(f"format=1\nboard={board}\nfit_sha256={sha256(fit)}\n", encoding="ascii")
    mtool("mmd", "::/tobi")
    sources.update({"tobi/recovery.itb": fit, "tobi/persistent.env": marker})
    for name, source in sources.items():
        mtool("mcopy", "-o", source, "::/" + name)
        readback = work / "readback"
        mtool("mcopy", "-o", "::/" + name, readback)
        require(sha256(readback) == sha256(source), f"FAT readback mismatch for {name}")


@contextmanager
def decoded_image(source, fmt):
    if fmt == "raw":
        with source.open("rb") as stream:
            yield stream
        return
    programs = {"xz": "xz", "gz": "gzip", "zst": "zstd"}
    container, _, codec = fmt.partition(".")
    require(container in ("img", "wic") and codec in programs, f"Unsupported delivery format {fmt}")
    with source.open("rb") as compressed:
        with subprocess.Popen([programs[codec], "-dc"], stdin=compressed, stdout=subprocess.PIPE) as proc:
            try:
                yield proc.stdout
            finally:
                proc.stdout.close()
                if sys.exc_info()[0]:
                    proc.kill()
            require(proc.wait() == 0, "Source decompression failed")


def copy_bytes(source, write, count=None):
    while count is None or count:
        data = source.read(MIB if count is None else min(MIB, count))
        if not data:
            require(count is None, "Publisher image is truncated")
            break
        write(data)
        if count is not None:
            count -= len(data)


@dataclass
class Ext4:
    block_size: int
    blocks: int
    available: int
    uuid: bytes


def ext4_geometry(prefix, capacity):
    sb = prefix[1024:2048]
    require(len(sb) == 1024 and sb[56:58] == b"\x53\xef", "Invalid ext4 superblock")
    def uint(offset):
        return struct.unpack_from("<I", sb, offset)[0]
    incompat = uint(96)
    require(incompat & 0x40 and uint(24) <= 6, "Disk sizing requires an ext4 root with extents")
    block_size = 1024 << uint(24)
    def count(low, high):
        return uint(low) | ((uint(high) << 32) if incompat & 0x80 else 0)
    blocks, reserved, free = count(4, 336), count(8, 340), count(12, 344)
    require(0 < blocks * block_size <= capacity and reserved <= blocks and free <= blocks,
            "Invalid ext4 size or free block count")
    return Ext4(block_size, blocks, max(0, free - reserved) * block_size, sb[104:120])


def check_zero(data):
    require(data.count(0) == len(data), "Size cap would discard data outside the root filesystem")


def cap_root_partition(mbr, root, end, limit):
    if limit is None or limit >= end:
        return mbr, end
    require(limit >= root + 2048, "Disk cap leaves no space for the root filesystem")
    result = bytearray(mbr)
    struct.pack_into("<I", result, 446 + 16 + 12, (limit - root) // SECTOR)
    return result, limit


def resize_root(path, new_size, min_free):
    # The caller creates this private, unmounted regular file inside TemporaryDirectory.
    def tool(*args):
        result = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        require(result.returncode == 0, result.stdout.strip() or f"{args[0]} failed")
    def geometry():
        with path.open("rb") as stream:
            return ext4_geometry(read_exact(stream, 2048), path.stat().st_size)
    original = geometry()
    new_blocks = min(original.blocks, new_size // original.block_size)
    require(new_blocks > 0, "Disk cap leaves no root filesystem blocks")
    with path.open("rb") as stream:
        stream.seek(max(new_size, original.blocks * original.block_size))
        copy_bytes(stream, check_zero)
    tool("e2fsck", "-fn", path)
    if new_blocks < original.blocks:
        tool("e2fsck", "-fp", path)
        tool("resize2fs", path, str(new_blocks))
    with path.open("r+b") as stream:
        stream.truncate(new_size)
    result = geometry()
    require(result.uuid == original.uuid and result.block_size == original.block_size
            and result.blocks == new_blocks, "Resized ext4 geometry or UUID differs")
    require(result.available >= min_free, "Insufficient non-reserved free space in resized root")
    tool("e2fsck", "-fn", path)


def assemble(source, fmt, board, family, work, inputs, compressed, limit=None, min_free=0):
    digest = hashlib.sha256()
    total = 0
    with decoded_image(source, fmt) as stream, compressed.open("xb") as output:
        with subprocess.Popen(["zstd", "-q", "-3", "-c"], stdin=subprocess.PIPE, stdout=output) as enc:
            def write(data):
                nonlocal total
                enc.stdin.write(data)
                digest.update(data)
                total += len(data)
            try:
                mbr = read_exact(stream, SECTOR)
                start, size, root, minimum = partition_layout(mbr, family)
                mbr, new_end = cap_root_partition(mbr, root, minimum, limit)
                write(mbr)
                copy_bytes(stream, write, start - SECTOR)
                fat = work / "boot.fat"
                with fat.open("wb") as part:
                    copy_bytes(stream, part.write, size)
                modify_fat(fat, board, inputs, family, work)
                require(fat.stat().st_size == size, "Boot partition size changed")
                with fat.open("rb") as part:
                    copy_bytes(part, write)
                copy_bytes(stream, write, root - total)
                prefix = read_exact(stream, 2048)
                require(prefix[1080:1082] == b"\x53\xef", "Expected an ext-family filesystem on p2")
                if new_end < minimum:
                    scratch = work / "rootfs.ext4"
                    with scratch.open("xb") as part:
                        part.write(prefix)
                        copy_bytes(stream, part.write, minimum - root - len(prefix))
                    copy_bytes(stream, check_zero)
                    resize_root(scratch, new_end - root, min_free)
                    with scratch.open("rb") as part:
                        copy_bytes(part, write)
                else:
                    if limit is not None or min_free:
                        geom = ext4_geometry(prefix, minimum - root)
                        require(geom.available >= min_free, "Insufficient non-reserved free space in root")
                    write(prefix)
                    copy_bytes(stream, write, minimum - root - len(prefix))
                    def write_tail(data):
                        if limit is None:
                            write(data)
                        else:
                            keep = min(len(data), limit - total)
                            write(data[:keep])
                            check_zero(data[keep:])
                    copy_bytes(stream, write_tail)
                enc.stdin.close()
            except BaseException:
                enc.kill()
                enc.stdin.close()
                raise
            require(enc.wait() == 0, "Output compression failed")
    return total, digest.hexdigest()


def compose(args):
    entry, family = select_source(args)
    require(args.max_disk_mib is None or args.max_disk_mib > 0, "Disk cap must be positive")
    require(args.min_root_free_mib >= 0, "Root free space must be nonnegative")
    output = args.output
    sidecar = output.with_name(output.name + ".tobi.json")
    require(output.name.endswith(".img.zst"), "Output name must end in .img.zst")
    require(not os.path.lexists(output) and not os.path.lexists(sidecar), "Output or sidecar already exists")
    if args.base_url:
        url = urlsplit(args.base_url)
        require(url.scheme == "https" and url.hostname and not (url.username or url.password or url.query or url.fragment),
                "Base URL must be an HTTPS directory")
    with tempfile.TemporaryDirectory(prefix=".tobi-compose-", dir=output.parent) as tmp:
        work = Path(tmp)
        inputs = work / "inputs"
        inputs.mkdir()
        for name in LOADERS:
            shutil.copyfile(args.firmware_dir / name, inputs / name)
        shutil.copyfile(args.fit, inputs / "recovery.itb")
        validate_payload(args.board, inputs, inputs / "recovery.itb",
                         firmware_hashes(args.board, args.firmware_manifest))
        snapshot = work / "source"
        require(args.source.stat().st_size == entry["image_download_size"], "Publisher download size mismatch")
        shutil.copyfile(args.source, snapshot)
        require(sha256(snapshot) == entry["image_download_sha256"].lower(), "Publisher download SHA-256 mismatch")
        compressed = work / "image.zst"
        limit = None if args.max_disk_mib is None else args.max_disk_mib * MIB
        size, digest = assemble(snapshot, entry["format"], args.board, family, work, inputs, compressed,
                                limit, args.min_root_free_mib * MIB)
        metadata = {
            "id": entry["id"] + "-" + args.board + "-persistent-emmc-v1",
            "name": entry["name"] + " (persistent eMMC)",
            "description": f"{entry['name']} with resident TOBI recovery on {args.board} eMMC.",
            "devices": [args.board], "category": "Experimental", "recommended": False,
            "version": entry["version"], "release_date": entry["release_date"], "channel": "experimental",
            "url": (args.base_url.rstrip("/") + "/" + quote(output.name) if args.base_url else output.name),
            "format": "img.zst", "image_download_size": compressed.stat().st_size,
            "image_download_sha256": sha256(compressed), "extract_size": size, "extract_sha256": digest,
            "install_profile": "persistent-emmc-v1", "source_image_id": entry["id"],
            "source_image_download_sha256": entry["image_download_sha256"],
        }
        if args.firmware_manifest is None:
            metadata["firmware_preset"] = "tobi-2026.12.3"
        else:
            metadata["firmware_sha256"] = {name: sha256(inputs / name) for name in LOADERS}
        if args.max_disk_mib is not None:
            metadata["max_disk_mib"] = args.max_disk_mib
        if args.min_root_free_mib:
            metadata["min_root_free_mib"] = args.min_root_free_mib
        descriptor = work / "descriptor.json"
        descriptor.write_text(json.dumps(metadata, indent=2) + "\n")
        # Hard links publish complete files without overwriting a concurrent release.
        # Publish the descriptor first so discovery cannot find a half-published image.
        os.link(descriptor, sidecar)
        try:
            os.link(compressed, output)
        except BaseException:
            if descriptor.samefile(sidecar):
                sidecar.unlink()
            raise
    print(f"{output}\n{sidecar}")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--catalog", type=Path, required=True)
    cli.add_argument("--image-id", required=True)
    cli.add_argument("--board", choices=BOARDS, required=True)
    cli.add_argument("--source", type=Path, required=True)
    cli.add_argument("--firmware-dir", type=Path, required=True)
    firmware = cli.add_mutually_exclusive_group()
    firmware.add_argument("--firmware-preset", choices=["tobi-2026.12.3"],
                          help="Approved early-stage firmware set (default: tobi-2026.12.3)")
    firmware.add_argument("--firmware-manifest", type=Path,
                          help="Board-specific approved firmware hash manifest, in place of the release preset")
    cli.add_argument("--fit", type=Path, required=True)
    cli.add_argument("--output", type=Path, required=True)
    cli.add_argument("--base-url")
    cli.add_argument("--max-disk-mib", type=int, help="Cap the whole raw disk size, shrinking ext4 p2 offline if needed")
    cli.add_argument("--min-root-free-mib", type=int, default=0, help="Require this many non-reserved MiB free on ext4 p2")
    try:
        compose(cli.parse_args())
    except (ValueError, KeyError, OSError, subprocess.SubprocessError) as error:
        cli.exit(1, f"Composition failed: {error}\n")
