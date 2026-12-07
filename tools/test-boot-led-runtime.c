/* SPDX-License-Identifier: GPL-2.0+ */
/* Harness for the production U-Boot sources extracted by the shell runner. */
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

typedef unsigned char u8;
typedef unsigned int uint;
typedef int ofnode;

struct gpio_dev_priv { uint gpio_count; const char *bank_name; };
struct udevice { const char *name; u8 shadow; struct gpio_dev_priv bank; };
struct cyclic_info { void (*call)(struct cyclic_info *); };
struct dm_gpio_ops {
	int (*direction_output)(struct udevice *, uint, int);
	int (*get_function)(struct udevice *, uint);
	int (*get_value)(struct udevice *, uint);
	int (*set_value)(struct udevice *, uint, int);
};
struct udevice_id { const char *compatible; };
struct driver {
	const char *name;
	int id;
	const struct udevice_id *of_match;
	const struct dm_gpio_ops *ops;
	unsigned long priv_auto;
	int (*probe)(struct udevice *);
};
#define U_BOOT_DRIVER(name) struct driver name
#define BIT(pin) (1U << (pin))
#define min(a, b) ((a) < (b) ? (a) : (b))
enum { UCLASS_LED, UCLASS_GPIO, GPIOF_OUTPUT, GD_FLG_RELOC };
enum { LEDST_OFF, LEDST_ON };
static struct { unsigned int flags; } global;
#define DECLARE_GLOBAL_DATA_PTR static const void *unused_gd __attribute__((unused))
#define gd (&global)

static struct udevice device = { .name = "LED" };
static struct { bool enabled; const char *trigger; } tree[4];
static struct cyclic_info *current;
static unsigned long tick;
static int writes, output, io_error;
static u8 shift_register;
#define ofnode_null() 0
#define ofnode_valid(node) ((node) != 0)
#define ofnode_is_enabled(node) tree[node].enabled
#define ofnode_read_string(node, prop) tree[node].trigger
#define ofnode_for_each_compatible_node(bank, compat) for ((bank) = 1; (bank) == 1; ++(bank))
#define ofnode_for_each_subnode(node, bank) for ((node) = 2; (node) <= 3; ++(node))
static int uclass_get_device_by_ofnode(int kind, int node, struct udevice **out)
{
	assert(kind == UCLASS_LED && node == 2);
	*out = io_error ? NULL : &device;
	return io_error;
}
static void cyclic_register(struct cyclic_info *c, void (*cb)(struct cyclic_info *),
			    unsigned long period, const char *name)
{
	assert(!current && period <= 125);
	current = c;
	c->call = cb;
}
static void cyclic_unregister(struct cyclic_info *c)
{
	assert(current == c);
	current = NULL;
}
static void schedule(void) { if (current) current->call(current); }
static void __udelay(unsigned long us) { tick += us; }
static void udelay(unsigned long us) { tick += us; }
static unsigned long timer_get_us(void) { return tick; }
static int led_set_state(struct udevice *dev, int on)
{
	assert(dev == &device);
	writes++;
	if (!io_error)
		output = on;
	return io_error;
}
#define dev_get_priv(d) (&(d)->shadow)
#define dev_get_uclass_priv(d) (&(d)->bank)
static int dm_i2c_reg_read(struct udevice *dev, uint reg)
{
	assert(reg == 0x11);
	return io_error ? io_error : shift_register;
}
static int dm_i2c_reg_write(struct udevice *dev, uint reg, uint value)
{
	assert(reg == 0x44);
	if (!io_error)
		shift_register = value;
	return io_error;
}

#include "arch/arm/mach-k3/tobi-boot-led.c"
#include "drivers/gpio/tpic2810.c"

int main(void)
{
	tree[1].enabled = tree[2].enabled = tree[3].enabled = true;
	tree[2].trigger = "disk-activity";
	tobi_boot_led_start();
	assert(!current && !writes);
	tree[2].trigger = tree[3].trigger = "heartbeat";
	tobi_boot_led_start();
	assert(!current && !writes); /* ambiguous */
	tree[3].enabled = false;
	tree[1].enabled = false;
	tobi_boot_led_start();
	assert(!current); /* disabled container */
	tree[1].enabled = true;
	io_error = -1;
	tobi_boot_led_start();
	assert(!current && !writes); /* GPIO probe failed */
	io_error = 0;
	global.flags = GD_FLG_RELOC;
	tobi_boot_led_start();
	assert(current);
	schedule();
	schedule();
	assert(writes == 1 && output == LEDST_OFF);
	tick = 8192U * 128;
	tobi_boot_led_i2c_busy(true);
	tobi_boot_led_i2c_busy(true);
	schedule();
	tobi_boot_led_i2c_busy(false);
	schedule();
	assert(writes == 1);
	tobi_boot_led_i2c_busy(false);
	schedule();
	assert(writes == 2 && output == LEDST_ON);
	tick = 8192U * 256;
	tobi_boot_led_wait(10000);
	assert(tick == 8192U * 256 + 10000 && output == LEDST_OFF);
	tobi_boot_led_handoff();
	assert(!current && output == LEDST_ON);
	int before = writes;
	tobi_boot_led_wait(10000);
	schedule();
	assert(writes == before);
	tobi_boot_led_detach(&device);
	tobi_boot_led_start();
	io_error = -1;
	schedule();
	assert(!current); /* first failed edge cancels future transactions */
	io_error = 0;
	tobi_boot_led_handoff();
	assert(output == LEDST_ON); /* one final attempt */
	tobi_boot_led_detach(&device);
	tobi_boot_led_start();
	tobi_boot_led_detach(&device);
	assert(!current && !heartbeat);

	shift_register = 0x25; /* preserve 3 unrelated lights across warm boot */
	assert(!tpic2810_probe(&device) && device.bank.gpio_count == 8);
	assert(!tpic2810_set_value(&device, 7, 1) && shift_register == 0xa5);
	io_error = -1;
	assert(tpic2810_set_value(&device, 7, 0) < 0 && device.shadow == 0xa5);
	io_error = 0;
	assert(!tpic2810_set_value(&device, 7, 0) && shift_register == 0x25);
	puts("Boot LED discovery, PWM lifecycle, handoff and expander checks passed");
}
