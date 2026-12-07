# Boot status LED

On a board running TOBI’s experimental firmware, watch its user LED from power-on through the first Linux heartbeat.

| What you see | Boot stage |
| --- | --- |
| LED begins fading up and down | Main U-Boot has initialized the board’s LED. A full fade takes about 2.1 seconds. It continues in the countdown, boot menu and interactive prompt. |
| LED stays on | U-Boot is handing control to the selected OS. Native Linux boot and EFI ExitBootServices both set the LED before shutting down firmware services. |
| Linux heartbeat | The kernel has registered the LED and its heartbeat trigger. This can precede the login prompt or TOBI UI. |

The ROM and earlier SPL stages can run before the first fade appears. The firmware uses software PWM because these LEDs are on digital outputs. U-Boot services it cooperatively, so a long storage read, signature check or other operation that does not call the scheduler can briefly pause the fade. [U-Boot cyclic callbacks](https://docs.u-boot.org/en/stable/develop/cyclic.html)

## Which LED to watch

| Board | Linux heartbeat LED and connection |
| --- | --- |
| SK-AM62P-LP, SK-AM62-LP, SK-AM62-SIP, SK-AM62B, SK-AM62A-LP | Green user LED on MAIN_GPIO1 line 49 |
| BeaglePlay | USR0 on MAIN_GPIO0 line 3 |
| TMDS62LEVM | Green LD9 on GPIO0 line 123 |
| TMDS64EVM | Red user heartbeat on TCA6424 I²C expander, output 16 |
| SK-AM64B | Amber user LED 8 on TPIC2810 I²C driver, output 7 |
| SK-AM68 | Red user LD3 on WKUP_GPIO0 line 29 with the board mux in its normal user-LED position |
| SK-AM69 | Red user LD5 on WKUP_GPIO0 line 55 |

The two AM64 boards share a firmware build. The active board device tree selects the expander and the correct output. The SK-AM68 and SK-AM69 device trees in this branch assign their dedicated user LED to Linux’s heartbeat. On the SK-AM68, the PROC125 baseboard schematic identifies the red user LED as **LD3**. LD2 indicates 5 V power. [AM64 EVM device tree](https://github.com/TexasInstruments/ti-linux-kernel/blob/12.00.00.07/arch/arm64/boot/dts/ti/k3-am642-evm.dts) · [AM64 SK device tree](https://github.com/TexasInstruments/ti-linux-kernel/blob/12.00.00.07/arch/arm64/boot/dts/ti/k3-am642-sk.dts) · [SK-AM68 schematics](https://www.ti.com/lit/zip/SPRR463) · [SK-AM69 user guide](https://www.ti.com/lit/ug/spruj70b/spruj70b.pdf)

## Media and verification

Build the standalone SD with this branch’s Yocto layer for any supported board. For resident eMMC on TMDS62LEVM or TMDS64EVM, build the managed firmware and supply it to the persistent image composer together with the board’s recovery FIT. The eMMC firmware controls the indicator for both the installed OS and TOBI Recovery. A vendor image that replaces U-Boot runs its own startup behavior. After handoff, a vendor kernel uses the heartbeat assignment and drivers in its own device tree and configuration. [Yocto build instructions](../yocto/README.md) · [Persistent eMMC builds](persistent-recovery.md)

For board qualification, connect the UART, interrupt the countdown, and watch at least two fades at the prompt. Boot the OS and observe the transition at the kernel handoff and then the Linux heartbeat. In Linux, check which LED has `[heartbeat]` in `/sys/class/leds/*/trigger`. On a resident EVM, repeat with both U-Boot menu entries and the SD removed. On an EFI distro, check the transition when the loader exits boot services. Record any visible gap or flicker with the board revision, OS, UART log and video. The host regressions check the waveform, device selection, I²C state preservation, failures and handoff. Electrical behavior and perceived smoothness require a physical board. [Waveform test](../tools/test-boot-led-wave.sh) · [Firmware lifecycle test](../tools/test-boot-led-runtime.sh)

To check a rebuilt pair before flashing, run `python3 tools/check-boot-led-dt.py UBOOT-CONTROL.dtb LINUX.dtb` with the device tree U-Boot actually selects from its firmware package. It verifies the board, GPIO controller address, output and polarity. The command requires `dtc` and `fdtget`.
