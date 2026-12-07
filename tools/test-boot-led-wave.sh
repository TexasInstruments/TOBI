#!/bin/sh
# Exercise the same PWM code that is compiled into U-Boot, including timer wrap.
set -eu
repo=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
git apply --include=arch/arm/mach-k3/tobi-led-wave.h "$repo"/meta-tobi/recipes-bsp/u-boot/u-boot-ti-staging/0008-*.patch
cat >test.c <<'C'
#include <assert.h>
#include <limits.h>
#include <stdio.h>
#include "arch/arm/mach-k3/tobi-led-wave.h"

enum { frame_us = 8192, frames = 256, cycle_us = frame_us * frames };

int main(void)
{
    unsigned int duty[frames] = {0};
    unsigned int start = UINT_MAX - (unsigned int)frame_us * 4;

    for (unsigned int frame = 0; frame < frames; frame++) {
        for (unsigned int phase = 0; phase < frame_us; phase++) {
            unsigned int t = frame * frame_us + phase;
            int on = tobi_led_pulse_on(t);
            assert(on == tobi_led_pulse_on(t + cycle_us));
            assert(on == tobi_led_pulse_on((unsigned int)(start + t) - start));
            duty[frame] += on;
        }
    }

    assert(duty[0] == 0 && duty[frames / 2] == frame_us);
    for (unsigned int f = 1; f < frames / 2; f++) {
        assert(duty[f] >= duty[f - 1]);
        assert(duty[f] == duty[frames - f]);
        assert(duty[f] < frame_us);
    }
    puts("Boot LED fades to full brightness and back over a timer wrap");
}
C
"${CC:-cc}" -std=c11 -Wall -Wextra -Werror -O2 test.c -o test
./test
