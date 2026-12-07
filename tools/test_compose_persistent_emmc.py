import importlib.util
import json
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("compose-persistent-emmc.py")
SPEC = importlib.util.spec_from_file_location("compose_emmc", SCRIPT)
composer = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(composer)


class PersistentLayoutTests(unittest.TestCase):
    def test_buildroot_accepts_boot_at_sector_one_and_rejects_overlap(self):
        data = bytearray(512)
        data[510:] = b"\x55\xaa"
        for index, kind, start, length in [(0, 0x0c, 1, 131072), (1, 0x83, 131073, 524288)]:
            offset = 446 + 16 * index
            data[offset + 4] = kind
            struct.pack_into("<II", data, offset + 8, start, length)
        self.assertEqual(composer.partition_layout(data, "buildroot"), (512, 64 << 20, 67109376, 335544832))
        struct.pack_into("<I", data, 462 + 8, 131072)
        with self.assertRaises(ValueError):
            composer.partition_layout(data, "buildroot")

    def test_debian_keeps_native_initrd_and_custom_arguments_exactly(self):
        original = (b"bootpart=1:1\nbootdir=\nfinduuid=part uuid \\${boot} 1:2 uuid\n"
                    b"name_rd=uInitrd\nget_rd_mmc=load mmc ${bootpart} ${rdaddr} ${bootdir}/${name_rd}\n\n"
                    b"uenvcmd=run get_rd_${boot}; env set rd_spec ${rdaddr}:${filesize}; "
                    b"setexpr fdtfile sub ti/ti ti; run bootcmd_ti_mmc\n")
        changed = composer.patch_uenv(original, "debian")
        self.assertEqual(changed, original.replace(b"bootpart=1:1", b"bootpart=0:1")
                         .replace(b"finduuid=part uuid \\${boot} 1:2 uuid", b"finduuid=part uuid mmc 0:2 uuid"))
        comment = b"# bootpart=1:1 is the publisher SD setting\r\n"
        self.assertEqual(composer.patch_uenv(comment + original, "debian"), comment + changed)
        for extra in [b"bootpart=0:1\n", b"extra=bootflow scan\n"]:
            with self.assertRaises(ValueError):
                composer.patch_uenv(original + extra, "debian")

    def test_ti_options_and_comments_survive_byte_for_byte(self):
        original = b"# TI board options\r\n\r\noptargs=vt.global_cursor_default=0 cma=64M\r\n"
        self.assertEqual(composer.patch_uenv(original, "sdk"), original)
        with self.assertRaises(ValueError):
            composer.patch_uenv(original + b"uenvcmd=run different_flow\r\n", "sdk")

    def test_wrong_board_or_unknown_release_has_no_publishing_profile(self):
        entry = {"id": "tisdk-default-am64xx-12.01.00.05.03", "version": "12.01.00.05.03"}
        self.assertEqual(composer.known_family(entry, "tmds64evm"), "sdk")
        with self.assertRaises(ValueError):
            composer.known_family(entry, "tmds62levm")
        entry["version"] = "12.02"
        with self.assertRaises(ValueError):
            composer.known_family(entry, "tmds64evm")

    def test_disk_cap_only_changes_the_second_partition_length(self):
        mbr = bytes(range(256)) * 2
        root = 2 * composer.MIB
        end = root + 128 * composer.MIB
        limit = 64 * composer.MIB
        changed, length = composer.cap_root_partition(mbr, root, end, limit)
        self.assertEqual(length, limit)
        self.assertEqual(mbr[:474] + mbr[478:], changed[:474] + changed[478:])
        self.assertEqual(struct.unpack_from("<I", changed, 474)[0], (limit - root) // 512)
        self.assertEqual(composer.cap_root_partition(mbr, root, end, end), (mbr, end))
        with self.assertRaises(ValueError):
            composer.cap_root_partition(mbr, root, end, root)

    @unittest.skipUnless(shutil.which("dtc") and shutil.which("fdtget"), "requires device-tree-compiler")
    def test_firmware_and_fit_must_match_board_and_persistent_runtime(self):
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory)
            board = "tmds64evm"
            for name in composer.LOADERS:
                (tmp / name).write_bytes(f"tobi_emmc_profile=persistent-emmc-v1-{board}\0".encode())
            manifest = tmp / "approved.json"
            hashes = {name: composer.sha256(tmp / name) for name in composer.LOADERS}
            manifest.write_text(json.dumps({"board": board, "sha256": hashes}))
            approved = composer.firmware_hashes(board, manifest)
            with self.assertRaises(ValueError):
                composer.firmware_hashes("tmds62levm", manifest)
            fit = tmp / "fixture.itb"
            dts = """
                /dts-v1/;
                / {
                    images {
                        kernel { type = "kernel"; data = [01]; };
                        ramdisk { type = "ramdisk"; data = [01]; };
                        fdt { type = "flat_dt"; data = [01]; };
                    };
                    configurations {
                        conf-tmds64evm {
                            compatible = "ti,am642-evm";
                            tobi,resident-abi = "persistent-emmc-v1";
                            kernel = "kernel"; ramdisk = "ramdisk"; fdt = "fdt";
                        };
                    };
                };
            """
            def compile_fit(source):
                subprocess.run(["dtc", "-I", "dts", "-O", "dtb", "-o", fit], input=source, text=True, check=True)
            compile_fit(dts)
            composer.validate_payload(board, tmp, fit, approved)
            with self.assertRaisesRegex(ValueError, "approved"):
                composer.validate_payload(board, tmp, fit, composer.firmware_hashes(board))
            compile_fit(dts.replace("persistent-emmc-v1", "other"))
            with self.assertRaisesRegex(ValueError, "persistent-capable"):
                composer.validate_payload(board, tmp, fit, approved)
            compile_fit(dts.replace('tobi,resident-abi = "persistent-emmc-v1";', ""))
            with self.assertRaises(subprocess.CalledProcessError):
                composer.validate_payload(board, tmp, fit, approved)

    @unittest.skipUnless(all(shutil.which(t) for t in ("mke2fs", "e2fsck", "resize2fs", "debugfs")),
                         "set PATH to e2fsprogs to run the offline ext4 fixture")
    def test_ext4_shrink_preserves_content_and_uuid_and_rejects_unfit_cap(self):
        mib = composer.MIB
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory)
            fs = tmp / "root.ext4"
            files = tmp / "files"
            files.mkdir()
            (files / "probe").write_text("resident root fixture\n")
            with fs.open("xb") as stream:
                stream.truncate(128 * mib)
            subprocess.run(["mke2fs", "-t", "ext4", "-q", "-F", "-b", "4096", "-g", "1024",
                            "-d", files, fs], check=True)
            def geometry():
                with fs.open("rb") as stream:
                    return composer.ext4_geometry(stream.read(2048), fs.stat().st_size)
            original = geometry()
            composer.resize_root(fs, 64 * mib, 4 * mib)
            self.assertEqual(geometry().uuid, original.uuid)
            self.assertEqual(geometry().blocks * geometry().block_size, 64 * mib)
            data = subprocess.check_output(["debugfs", "-R", "cat /probe", fs], stderr=subprocess.DEVNULL)
            self.assertEqual(data, (files / "probe").read_bytes())
            with self.assertRaisesRegex(ValueError, "free space"):
                composer.resize_root(fs, 60 * mib, 64 * mib)
            with self.assertRaises(ValueError):
                composer.resize_root(fs, 128 * 1024, 0)


if __name__ == "__main__":
    unittest.main()
