#!/usr/bin/env python3
"""Check that U-Boot and Linux use the same physical heartbeat GPIO on a K3 board."""
import argparse
from pathlib import PurePosixPath
import subprocess
import sys


def node_paths(blob):
    # dtc validates the blob and prints one node delimiter per line. Fold its
    # node hierarchy back into paths, even when binman has removed __symbols__.
    dts = subprocess.check_output(["dtc", "-q", "-I", "dtb", "-O", "dts", blob], text=True)
    stack = []
    for raw in dts.splitlines():
        line = raw.strip()
        if line.endswith(" {"):
            name = line[:-2]
            stack.append(stack[-1] / name if stack else PurePosixPath("/"))
            yield stack[-1]
        elif line == "};":
            stack.pop()


def properties(blob, kind, prop, paths):
    args = ["fdtget", "-t", kind, "-d", "", blob]
    for path in paths:
        args.extend((str(path), prop))
    values = subprocess.check_output(args, text=True).splitlines()
    if len(paths) != len(values):
        raise ValueError(f"{blob}: could not read {prop} for every node")
    return dict(zip(paths, values))


def heartbeat(blob):
    paths = list(node_paths(blob))
    compatible = properties(blob, "s", "compatible", paths)
    status = properties(blob, "s", "status", paths)
    triggers = properties(blob, "s", "linux,default-trigger", paths)

    def enabled(path):
        return all(status[p] in ("", "ok", "okay") for p in (path, *path.parents))

    leds = [p for p in paths if triggers[p] == "heartbeat" and enabled(p)
            and "gpio-leds" in compatible[p.parent].split()]
    if len(leds) != 1:
        raise ValueError(f"{blob}: expected one enabled GPIO heartbeat LED, found {len(leds)}")

    led = leds[0]
    cells = properties(blob, "x", "gpios", [led])[led].split()
    if len(cells) != 3:
        raise ValueError(f"{blob}: expected a GPIO phandle, line and flags at {led}")
    handles = properties(blob, "x", "phandle", paths)
    providers = [p for p in paths if handles[p] == cells[0] and enabled(p)]
    if len(providers) != 1:
        raise ValueError(f"{blob}: missing or ambiguous enabled GPIO controller for {led}")
    provider = providers[0]
    if properties(blob, "u", "#gpio-cells", [provider])[provider] != "2":
        raise ValueError(f"{blob}: expected a two-cell GPIO specifier at {provider}")

    # Expander addresses are scoped to their parent I2C controller. Compare
    # the first reg tuple at each level and ignore local phandle numbering.
    chain = [p for p in reversed((provider, *provider.parents)) if p != PurePosixPath("/")]
    registers = properties(blob, "x", "reg", chain)
    address_cells = properties(blob, "u", "#address-cells", [p.parent for p in chain])
    addresses = []
    for p in chain:
        if registers[p]:
            count = int(address_cells[p.parent] or 2)
            words = registers[p].split()
            if count <= 0 or len(words) < count:
                raise ValueError(f"{blob}: invalid reg address at {p}")
            addresses.append(sum(int(cell, 16) << (32 * i) for i, cell in enumerate(reversed(words[:count]))))
    if not addresses or not registers[provider] or not compatible[provider]:
        raise ValueError(f"{blob}: missing GPIO controller identity at {provider}")
    board = compatible[PurePosixPath("/")].split()
    if not board:
        raise ValueError(f"{blob}: missing board compatible")
    return board[0], compatible[provider].split()[0], tuple(addresses), int(cells[1], 16), int(cells[2], 16)


def describe(identity):
    board, driver, addresses, gpio, flags = identity
    location = "/".join(hex(address) for address in addresses)
    return f"{board}, {driver} at {location}, GPIO {gpio}, flags 0x{flags:x}"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("uboot_dtb", metavar="UBOOT.dtb")
    parser.add_argument("linux_dtb", metavar="LINUX.dtb")
    args = parser.parse_args()
    try:
        firmware, kernel = heartbeat(args.uboot_dtb), heartbeat(args.linux_dtb)
        if firmware != kernel:
            raise ValueError(f"Heartbeat mismatch\nU-Boot: {describe(firmware)}\nLinux:  {describe(kernel)}")
        print(describe(firmware))
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
