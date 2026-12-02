# TMDS62LEVM setup animations

The four guides use the same overhead photograph of the AM62L EVM. Illustrated cable tips slide behind the photographed jack shells. When the powered USB-C plug seats in J17, the green J17 input, negotiation and board power-good LEDs light on the photograph. The Linux heartbeat then blinks. All four LED positions come from [the shared indicator artwork](tmds62levm-indicators.svg). The LED guide enlarges two regions of that photograph so the reader can find the indicators on a powered board. [TI product gallery](https://www.ti.com/tool/TMDS62LEVM)

| Animation | What the reader sees |
| --- | --- |
| [Ethernet and power](tmds62levm-connections.svg) | Ethernet in J9 (lower RJ45) and USB-C PD power in J17. |
| [HDMI and keyboard](tmds62levm-hdmi-keyboard.svg) | Monitor in HDMI J13 on the left, wired keyboard in USB-A J15 on the right, then power at J17. |
| [USB serial](tmds62levm-usb-serial.svg) | Host data cable in UART J7 (upper Micro-B). Open the first FTDI port at 115200 baud, 8N1, with flow control off, then power J17. |
| [Power and heartbeat LEDs](tmds62levm-led-check.svg) | A powered cable plugs into J17. LD8 indicates input voltage, LD5 indicates successful power negotiation and LD6 indicates board power good. LD9 blinks when Linux enables its heartbeat. |

The [J19 close-up](tmds62levm-j19-leds.svg) shows the input LED LD11 and the power-negotiation LED LD10 for the alternate USB-C socket.

## Hardware references

Figure 2-1 of the EVM user’s guide shows the connector layout. Section 2.5.1 describes power-up. The component designators used here follow the PROC181E1-1 board in the photograph and the PROC181E1-1a design package. For example, the bill of materials identifies the HDMI socket as J13 and the rectangular USB-A host socket as J15. [AM62L EVM User’s Guide](https://www.ti.com/lit/ug/sprujg8b/sprujg8b.pdf) · [TMDS62LEVM schematic, BOM and assembly files](https://www.ti.com/lit/zip/SPRCAL6)

Cable alignment uses pixels measured from the top-left of the original 2000 × 1125 PNG, including its transparent margin. Approximate socket openings are (530, 564) for J13, (1504, 665) for J15, (534, 260) for J7, (1535, 359) for J9 and (534, 826) for J17.

On this revision the schematic connects the green user LED LD9 to GPIO0_123. TI’s Linux device tree assigns that GPIO the heartbeat trigger. The animation shows the three steady hardware indicators and an illustrative heartbeat cadence. Actual blink timing depends on the running kernel. [TMDS62LEVM design files](https://www.ti.com/lit/zip/SPRCAL6) · [AM62L3 EVM Linux device tree](https://github.com/TexasInstruments/ti-linux-kernel/blob/ti-linux-6.18.y/arch/arm64/boot/dts/ti/k3-am62l3-evm.dts)

## Regenerate the GIFs and posters

To create a guide for another board, use the [EVM Graphics Skill](https://github.com/TexasInstruments-Sandbox/EVM-Graphics-Skill). It includes the editable TMDS62LEVM examples, renderer and frame-inspection tools.

Run these commands from the repository root. The renderer checks the downloaded photo’s SHA-256, samples each SVG at 25 frames per second and writes a single-play GIF and a full-color final-frame PNG to `docs/media/`.

```sh
python3 -m venv /tmp/tobi-guide-tools
/tmp/tobi-guide-tools/bin/python -m pip install Pillow playwright
/tmp/tobi-guide-tools/bin/python -m playwright install chromium
curl -fL 'https://dam.ti.com/transform/e6d86f14-3a70-4db3-b1c6-157a132aa19c/TMDS62LEVM' -o /tmp/tmds62levm-top.png
/tmp/tobi-guide-tools/bin/python docs/artwork/render_connections.py /tmp/tmds62levm-top.png
```

To regenerate only the two console workflows, pass `--only` for each one. The other choices are `connections`, `led-check` and `j19-leds` (the static alternate-power close-up). To use an existing Chromium installation, pass its executable path with `--chrome`.

```sh
/tmp/tobi-guide-tools/bin/python docs/artwork/render_connections.py /tmp/tmds62levm-top.png \
    --only hdmi-keyboard --only usb-serial
```

[animations.json](animations.json) lists the duration and accessible description for each guide. The finished GIFs and posters ship with the static site.
