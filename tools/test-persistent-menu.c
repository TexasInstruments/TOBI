/* Host fixture for the U-Boot command built by test-persistent-menu.sh. */
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef long long loff_t;
struct cmd_tbl { int unused; };
struct mmc { uint32_t cid[4]; bool sd; };
typedef struct { bool contaminated; } env_t;

#define IS_SD(mmc) ((mmc)->sd)
#define IS_ENABLED(option) (option)
#define CONFIG_TI_ICSSG_PRUETH (!CONFIG_TARGET_AM62L3_EVM)
#define FS_TYPE_FAT 1
#define CMD_RET_SUCCESS 0
#define CMD_RET_FAILURE 1
#define H_FORCE 2
#define U_BOOT_CMD(...)

enum scenario {
    RECOVERY, NORMAL_OS, NO_EMMC, SHORT_READ, OVERSIZED, FAILED_OS_THEN_RECOVERY,
    WRONG_MEDIA, MISSING_FIT, INVALID_FIT, EMPTY_FIT, SCENARIO_COUNT
};

static enum scenario scenario;
static struct mmc emmc = {{1,2,3,4}, false}, sd = {{5,6,7,8}, true};
static bool inserted;
static env_t environment;
static char choice[16], bootargs[256];
static unsigned menus, os_attempts, recovery_attempts, restores, scans, selections;
static bool verify, pru, mmcdev, user_root, targets;
static const char *fit = CONFIG_TARGET_AM62L3_EVM ? "0x90000000#conf-tmds62levm" : "0x90000000#conf-tmds64evm";

static int env_export(env_t *saved)
{
    *saved = environment;
    return 0;
}

static int env_import(const char *saved, int crc, int flags)
{
    assert(crc == 1 && flags == H_FORCE);
    environment = *(const env_t *)saved;
    restores++;
    return 0;
}

static int env_get_default_into(const char *key, char *buf, size_t len)
{
    assert(!strcmp(key, "tobi_emmc_fit"));
    return snprintf(buf, len, "%s", fit);
}

static const char *env_get(const char *key)
{
    assert(!strcmp(key, "tobi_choice"));
    return *choice ? choice : NULL;
}

static int env_set(const char *key, const char *val)
{
    if (!strcmp(key, "tobi_choice"))
        snprintf(choice, sizeof(choice), "%s", val ? val : "");
    else if (!strcmp(key, "bootargs"))
        snprintf(bootargs, sizeof(bootargs), "%s", val);
    else if (!strcmp(key, "mmcdev"))
        mmcdev = !strcmp(val, "0");
    else if (!strcmp(key, "bootpart"))
        user_root = !strcmp(val, "0:2");
    else if (!strcmp(key, "boot_targets"))
        targets = !strcmp(val, "mmc0");
    else if (!strcmp(key, "fw_dev_part"))
        pru = !strcmp(val, "0:2");
    else if (!strcmp(key, "verify"))
        verify = !strcmp(val, "yes");
    else if (!strcmp(key, "bootmenu_default"))
        assert(!strcmp(val, "0"));
    return 0;
}

static struct mmc *find_mmc_device(int dev)
{
    if (dev == 0)
        return &emmc;
    assert(dev == 1);
    return inserted ? &sd : NULL;
}

static int fs_set_blk_dev(const char *kind, const char *part, int fs)
{
    assert(!strcmp(kind, "mmc") && !strcmp(part, "0:1") && fs == FS_TYPE_FAT);
    return 0;
}

static int fs_size(const char *path, loff_t *size)
{
    assert(!strcmp(path, "/tobi/recovery.itb"));
    if (scenario == MISSING_FIT)
        return -1;
    *size = scenario == OVERSIZED ? 0x4000001 : scenario == EMPTY_FIT ? 0 : 50000000;
    return 0;
}

static int fs_read(const char *path, unsigned long addr, int offset, loff_t size, loff_t *actual)
{
    assert(!strcmp(path, "/tobi/recovery.itb") && addr == 0x90000000 && !offset);
    assert(size > 0 && size <= 0x4000000);
    *actual = size - (scenario == SHORT_READ);
    return 0;
}

static int run_command(const char *cmd, int flags)
{
    assert(!flags);
    if (!strcmp(cmd, "bootmenu 5")) {
        assert(menus++ == 0);
        strcpy(choice, scenario == NORMAL_OS || scenario == FAILED_OS_THEN_RECOVERY ? "os" : "recovery");
    } else if (!strcmp(cmd, "bootmenu -1")) {
        assert(!environment.contaminated);
        menus++;
        strcpy(choice, scenario == FAILED_OS_THEN_RECOVERY && menus == 2 ? "recovery" : "");
    } else if (!strcmp(cmd, "mmc dev 0 0 && mmc rescan")) {
        selections++;
        return scenario == NO_EMMC;
    } else if (!strcmp(cmd, "run envboot")) {
        assert(mmcdev && user_root && targets && (pru || CONFIG_TARGET_AM62L3_EVM));
        os_attempts++;
        environment.contaminated = true;
    } else if (!strcmp(cmd, "bootflow scan -lbG mmc0")) {
        scans++;
    } else {
        assert(!strcmp(cmd, "sleep 2"));
    }
    return 0;
}

static int run_commandf(const char *format, const char *config)
{
    assert(!strcmp(format, "bootm %s") && !strcmp(config, fit));
    assert(!environment.contaminated && verify);
    assert(strstr(bootargs, CONFIG_TARGET_AM62L3_EVM ? "console=ttyS0" : "console=ttyS2"));
    assert(strstr(bootargs, "tobi.resident=1 tobi.boot_cid=00000001:00000002:00000003:00000004"));
    recovery_attempts++;
    return scenario == INVALID_FIT;
}

/* Keep test output concise without modifying the dispatcher under test. */
#define puts(s) ((void)0)
#define printf(...) ((void)0)
#include "cmd/tobi_emmc_menu.c"
#undef printf
#undef puts

int main(void)
{
    for (unsigned present = 0; present < 2; present++) {
        inserted = present;
        for (scenario = RECOVERY; scenario < SCENARIO_COUNT; scenario++) {
            emmc.sd = scenario == WRONG_MEDIA;
            environment.contaminated = verify = pru = mmcdev = user_root = targets = false;
            menus = os_attempts = recovery_attempts = restores = scans = selections = 0;
            assert(!do_tobi_emmc_menu(NULL, 0, 1, NULL));
            assert(menus == (scenario == FAILED_OS_THEN_RECOVERY ? 3 : 2));
            assert(restores == menus - 1 && selections == restores);
            assert(os_attempts == (scenario == NORMAL_OS || scenario == FAILED_OS_THEN_RECOVERY));
            assert(recovery_attempts == (scenario == RECOVERY || scenario == INVALID_FIT ||
                                         scenario == FAILED_OS_THEN_RECOVERY));
            assert(scans == os_attempts);
        }
    }
    printf("%s: %u dispatcher fixtures passed\n", CONFIG_TARGET_AM62L3_EVM ? "AM62L" : "AM64", 2 * SCENARIO_COUNT);
    return 0;
}
