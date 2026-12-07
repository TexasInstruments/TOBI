import hashlib
import importlib.util
import json
import lzma
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
import unittest

SPEC = importlib.util.spec_from_file_location("offline", Path(__file__).with_name("make-offline-provisioner.py"))
offline = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(offline)


def newc(name, mode, data=b""):
    name = name.encode() + b"\0"
    record = b"070701" + b"".join(f"{n:08x}".encode() for n in
                                 (1, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(name), 0)) + name
    return record + bytes(-len(record) % 4) + data + bytes(-len(data) % 4)


@unittest.skipUnless(all(shutil.which(tool) for tool in ("mformat", "mcopy", "mdir", "mtype", "dtc", "fdtget", "zstd")),
                     "requires mtools, zstd and device-tree-compiler")
class OfflineProvisionerTest(unittest.TestCase):
    def test_preserves_installer_and_rejects_bad_inputs(self):
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory)
            installer = tmp / "installer.wic"
            first = 2048
            sectors = 8192
            linux = first + sectors
            disk = bytearray((linux + 128) * 512)
            disk[440:446] = b"TOBI!!"
            disk[510:512] = b"\x55\xaa"
            struct.pack_into("<B3xB3xII", disk, 446, 0x80, 0x0c, first, sectors)
            struct.pack_into("<B3xB3xII", disk, 462, 0, 0x83, linux, 128)
            disk[linux * 512:] = b"r" * (128 * 512)
            disk[linux * 512 + 1080:linux * 512 + 1082] = b"\x53\xef"
            installer.write_bytes(disk)
            boot = f"{installer}@@{first * 512}"
            subprocess.run(["mformat", "-T", str(sectors), "-i", boot, "::"], check=True)
            tree = tmp / "recovery"
            dtb = tree / "dtb/ti/k3-am62l3-evm.dtb"
            dtb.parent.mkdir(parents=True)
            subprocess.run(["dtc", "-o", dtb], input=b'/dts-v1/; / { compatible = "ti,am62l3-evm"; };', check=True)
            (tree / "Image").write_bytes(bytes(56) + b"ARM\x64" + bytes(4))
            (tree / "uInitrd").write_bytes(lzma.compress(
                newc("usr/share/tobi/mount-image-source", 0o100755, b"mount TOBI_IMAGES")
                + newc("TRAILER!!!", 0)))
            subprocess.run(["mcopy", "-s", "-i", boot, tree, "::/"], check=True)
            for name in ("tispl.bin", "tiboot3.bin", "u-boot.img"):
                (tmp / name).write_bytes(b"boot")
                subprocess.run(["mcopy", "-i", boot, tmp / name, "::/" + name], check=True)
            original = installer.read_bytes()
            compressed = tmp / "installer.wic.xz"
            compressed.write_bytes(lzma.compress(original))
            payload = b"OS test image" * 512
            image = tmp / "Linux Demo.img.zst"
            image.write_bytes(subprocess.check_output(["zstd", "-q", "-c"], input=payload))
            sidecar = tmp / (image.name + ".tobi.json")
            metadata = dict.fromkeys(("id", "name", "description", "version", "release_date", "channel", "url"), "fixture")
            metadata.update({"devices": ["tmds62levm"], "format": "img.zst", "install_profile": "persistent-emmc-v1",
                             "image_download_size": image.stat().st_size, "extract_size": len(payload),
                             "image_download_sha256": hashlib.sha256(image.read_bytes()).hexdigest(),
                             "extract_sha256": hashlib.sha256(payload).hexdigest()})
            sidecar.write_text(json.dumps(metadata))

            output = tmp / "out.img"
            offline.build("tmds62levm", compressed, [image], output)
            with output.open("rb") as src:
                prefix = src.read(len(original))
            self.assertEqual(prefix[:478] + prefix[494:], original[:478] + original[494:])
            _, kind, start, length = struct.unpack_from("<B3xB3xII", prefix, 478)
            self.assertEqual((kind, start % 2048, output.stat().st_size), (0x0c, 0, (start + length) * 512))
            self.assertEqual(original, installer.read_bytes())
            fat = f"{output}@@{start * 512}"
            self.assertEqual(subprocess.check_output(["mtype", "-i", fat, "::/" + image.name]), image.read_bytes())

            with self.assertRaisesRegex(ValueError, "unused"):
                offline.build("tmds62levm", installer, [image], output)
            with self.assertRaisesRegex(ValueError, "managed"):
                offline.build("tmds64evm", installer, [image], tmp / "wrong-board.img")
            with self.assertRaisesRegex(ValueError, "Duplicate"):
                offline.build("tmds62levm", installer, [image, image], tmp / "duplicate.img")
            with self.assertRaisesRegex(ValueError, "empty MBR"):
                offline.build("tmds62levm", output, [image], tmp / "fourth-partition.img")
            metadata["extract_sha256"] = "0" * 64
            sidecar.write_text(json.dumps(metadata))
            failed = tmp / "bad-digest.img"
            with self.assertRaisesRegex(ValueError, "SHA-256"):
                offline.build("tmds62levm", installer, [image], failed)
            self.assertFalse(failed.exists())


if __name__ == "__main__":
    unittest.main()
