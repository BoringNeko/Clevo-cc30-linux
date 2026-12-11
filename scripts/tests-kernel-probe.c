/* Offline tests for generic fan_periods cross-check and tiered MUX probing. */
#include <assert.h>
#include <errno.h>
#include <limits.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>

typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;

#define BIT(n) (1U << (n))
#define CLEVO_PAYLOAD_LEN 256
#define CLEVO_CMD_SETTINGS 4
#define CLEVO_SUB_BIOS_FEATURES 0x08
#define CLEVO_BIOS_FEATURES_V1_HI 0x01
#define CLEVO_BIOS_FEATURES_V1_LO 0x00
#define CLEVO_BIOS_FEATURES_MUX_OFFSET 18
#define CLEVO_BIOS_FEATURES_MUX_BIT BIT(0)
#define CLEVO_SUB_MUX_READ 0x15
#define CLEVO_SUB_MUX_WRITE 0x16
#define CLEVO_MUX_INTEGRATED 1
#define CLEVO_MUX_HYBRID 3
#define CLEVO_MUX_SUPPORTED_BITS 0x07U
#define CLEVO_PERF_BOOST_BIT BIT(6)
#define CLEVO_EC_PERF_MODE_MASK 0x0D
#include "enums.c"
#include "ec_perf.c"

static unsigned int hweight8(u8 value)
{
    unsigned int count = 0;
    while (value) {
        count += value & 1U;
        value >>= 1;
    }
    return count;
}

struct clevo_cc {
    int mux_lock;
    bool mux_write_available;
    u8 mux_requested;
};

static u8 features_reply[CLEVO_PAYLOAD_LEN + 1];
static u8 mux_reply[CLEVO_PAYLOAD_LEN + 1];
static size_t features_len = CLEVO_PAYLOAD_LEN;
static size_t mux_len = CLEVO_PAYLOAD_LEN;
static int features_err, mux_read_err, mux_write_err;
static int features_calls, mux_read_calls, mux_write_calls;
static u8 last_written_mode;

static int clevo_cc_dsm_payload(struct clevo_cc *cc, u32 command,
                                const u8 *payload, u8 *out,
                                size_t cap, size_t *len)
{
    size_t i;
    (void)cc;
    assert(command == CLEVO_CMD_SETTINGS && cap == CLEVO_PAYLOAD_LEN + 1);

    if (payload[0] == CLEVO_SUB_BIOS_FEATURES) {
        features_calls++;
        for (i = 1; i < CLEVO_PAYLOAD_LEN; i++)
            assert(payload[i] == 0);
        memcpy(out, features_reply, features_len);
        *len = features_len;
        return features_err;
    }
    if (payload[0] == CLEVO_SUB_MUX_READ) {
        mux_read_calls++;
        for (i = 1; i < CLEVO_PAYLOAD_LEN; i++)
            assert(payload[i] == 0);
        memcpy(out, mux_reply, mux_len);
        *len = mux_len;
        return mux_read_err;
    }
    assert(payload[0] == CLEVO_SUB_MUX_WRITE);
    mux_write_calls++;
    last_written_mode = payload[1];
    for (i = 2; i < CLEVO_PAYLOAD_LEN; i++)
        assert(payload[i] == 0);
    memset(out, 0, CLEVO_PAYLOAD_LEN);
    *len = CLEVO_PAYLOAD_LEN;
    return mux_write_err;
}

#include "fan_periods.c"
#include "mux.c"

struct device { struct clevo_cc *cc; };
struct device_attribute { int unused; };
static void *dev_get_drvdata(struct device *dev) { return dev->cc; }
static void mutex_lock(int *lock) { assert(!*lock); *lock = 1; }
static void mutex_unlock(int *lock) { assert(*lock); *lock = 0; }
static int kstrtou8(const char *text, unsigned int base, u8 *value)
{
    unsigned long parsed;
    char *end;
    if (!*text || *text == '-')
        return -EINVAL;
    errno = 0;
    parsed = strtoul(text, &end, base);
    if (errno == ERANGE || parsed > 255)
        return -ERANGE;
    while (*end == '\n' || *end == '\r')
        end++;
    if (*end)
        return -EINVAL;
    *value = (u8)parsed;
    return 0;
}

#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wunused-parameter"
#pragma GCC diagnostic ignored "-Wsign-compare"
#include "mux_store.c"
#pragma GCC diagnostic pop

static void reset_mux(void)
{
    memset(features_reply, 0, sizeof(features_reply));
    memset(mux_reply, 0, sizeof(mux_reply));
    features_reply[0] = CLEVO_BIOS_FEATURES_V1_HI;
    features_reply[1] = CLEVO_BIOS_FEATURES_V1_LO;
    features_reply[CLEVO_BIOS_FEATURES_MUX_OFFSET] = CLEVO_BIOS_FEATURES_MUX_BIT;
    mux_reply[0] = 2; /* discrete */
    mux_reply[1] = 0x06; /* discrete | hybrid */
    features_len = CLEVO_PAYLOAD_LEN;
    mux_len = CLEVO_PAYLOAD_LEN;
    features_err = mux_read_err = mux_write_err = 0;
    features_calls = mux_read_calls = mux_write_calls = 0;
    last_written_mode = 0;
}

static void test_fan_periods_match(void)
{
    const u16 zeros[3] = {0, 0, 0};
    const u16 exact[3] = {1085, 0, 683};
    const u16 jitter_a[3] = {1085, 900, 0};
    const u16 jitter_b[3] = {1130, 860, 0};
    const u16 swapped_a[3] = {1080, 0, 0};
    const u16 swapped_b[3] = {14340, 0, 0};
    const u16 rpm_vs_period_a[3] = {2000, 0, 0};
    const u16 rpm_vs_period_b[3] = {1078, 0, 0};
    const u16 missing_rpm3_a[3] = {1085, 900, 0};
    const u16 missing_rpm3_b[3] = {1085, 900, 750};

    assert(clevo_cc_fan_periods_match(zeros, zeros));
    assert(clevo_cc_fan_periods_match(exact, exact));
    assert(clevo_cc_fan_periods_match(jitter_a, jitter_b));
    assert(!clevo_cc_fan_periods_match(swapped_a, swapped_b));
    assert(!clevo_cc_fan_periods_match(rpm_vs_period_a, rpm_vs_period_b));
    assert(!clevo_cc_fan_periods_match(zeros, exact));
    assert(!clevo_cc_fan_periods_match(exact, zeros));
    assert(!clevo_cc_fan_periods_match(missing_rpm3_a, missing_rpm3_b));
}

static void test_mux_probe(void)
{
    struct clevo_cc cc = {0};

    /* Standard P15 23 style reply (v1.0 + CCF0 bit24 + discrete/hybrid). */
    reset_mux();
    assert(clevo_cc_mux_probe(&cc));
    assert(features_calls == 1 && mux_read_calls == 1 && mux_write_calls == 0);

    /* Extra Dynamic bit in mask is ignored; remaining 2 modes still pass. */
    reset_mux();
    mux_reply[1] = 0x0E;
    assert(clevo_cc_mux_probe(&cc));

    /* Feature table lacks MUX bit: rejected before calling PK04/0x15. */
    reset_mux();
    features_reply[CLEVO_BIOS_FEATURES_MUX_OFFSET] = 0x00;
    assert(!clevo_cc_mux_probe(&cc));
    assert(features_calls == 1 && mux_read_calls == 0);

    /* Wrong feature table version (v0.0 or unknown). */
    reset_mux();
    features_reply[0] = 0x00;
    assert(!clevo_cc_mux_probe(&cc));
    reset_mux();
    features_reply[1] = 0x01;
    assert(!clevo_cc_mux_probe(&cc));

    /* Oversized feature table reply is rejected. */
    reset_mux();
    features_len = CLEVO_PAYLOAD_LEN + 1;
    assert(!clevo_cc_mux_probe(&cc));

    /* Single supported mode cannot switch. */
    reset_mux();
    mux_reply[0] = 3;
    mux_reply[1] = 0x04;
    assert(!clevo_cc_mux_probe(&cc));

    /* Boot mode outside supported mask is rejected. */
    reset_mux();
    mux_reply[0] = 1;
    mux_reply[1] = 0x06;
    assert(!clevo_cc_mux_probe(&cc));

    /* Mode 4 (Dynamic / Advanced Optimus) is not currently exposed. */
    reset_mux();
    mux_reply[0] = 4;
    mux_reply[1] = 0x0E;
    assert(!clevo_cc_mux_probe(&cc));

    /* Mode 0 is rejected. */
    reset_mux();
    mux_reply[0] = 0;
    assert(!clevo_cc_mux_probe(&cc));
}

static void test_mux_write_gate(void)
{
    struct clevo_cc cc = {0};
    struct device dev = {&cc};
    struct device_attribute attr = {0};

    /* Read-only on unverified model: rejects before touching firmware. */
    reset_mux();
    cc.mux_write_available = false;
    assert(mux_mode_store(&dev, &attr, "3\n", 2) == -EOPNOTSUPP);
    assert(mux_read_calls == 0 && mux_write_calls == 0 && cc.mux_requested == 0);

    /* Verified model or force_mux=1: validates and submits PK04/0x16. */
    reset_mux();
    cc.mux_write_available = true;
    assert(mux_mode_store(&dev, &attr, "0\n", 2) == -EINVAL);
    assert(mux_mode_store(&dev, &attr, "4\n", 2) == -EINVAL);
    assert(mux_mode_store(&dev, &attr, "bad\n", 4) == -EINVAL);
    assert(mux_mode_store(&dev, &attr, "1\n", 2) == -EOPNOTSUPP);
    assert(mux_write_calls == 0);

    assert(mux_mode_store(&dev, &attr, "3\n", 2) == 2);
    assert(mux_write_calls == 1 && last_written_mode == 3 && cc.mux_requested == 3);
}

static void test_ec_perf_reg_decode(void)
{
    enum clevo_perf_mode mode = CLEVO_PERF_QUIET;

    /* Linux (0x8x) and Windows (0x9x) high-bit variants both decode via & 0x0D. */
    assert(clevo_cc_decode_ec_perf_reg(0x84, &mode) == 0 && mode == CLEVO_PERF_PERFORMANCE);
    assert(clevo_cc_decode_ec_perf_reg(0x94, &mode) == 0 && mode == CLEVO_PERF_PERFORMANCE);
    assert(clevo_cc_decode_ec_perf_reg(0x81, &mode) == 0 && mode == CLEVO_PERF_MODE4);
    assert(clevo_cc_decode_ec_perf_reg(0x91, &mode) == 0 && mode == CLEVO_PERF_MODE4);
    assert(clevo_cc_decode_ec_perf_reg(0x80, &mode) == 0 && mode == CLEVO_PERF_ENTERTAINMENT);
    assert(clevo_cc_decode_ec_perf_reg(0x90, &mode) == 0 && mode == CLEVO_PERF_ENTERTAINMENT);
    assert(clevo_cc_decode_ec_perf_reg(0x88, &mode) == 0 && mode == CLEVO_PERF_QUIET);
    assert(clevo_cc_decode_ec_perf_reg(0x8C, &mode) == 0 && mode == CLEVO_PERF_PWRSAVING);

    /* ECOK==0 fallback (0x00), unmapped bus (0xFF), and invalid masks are rejected. */
    assert(clevo_cc_decode_ec_perf_reg(0x00, &mode) == -ENODATA);
    assert(clevo_cc_decode_ec_perf_reg(0xFF, &mode) == -ENODATA);
    assert(clevo_cc_decode_ec_perf_reg(0x85, &mode) == -ENODATA);
    assert(clevo_cc_decode_ec_perf_reg(0x89, &mode) == -ENODATA);
}

int main(void)
{
    test_fan_periods_match();
    test_mux_probe();
    test_mux_write_gate();
    test_ec_perf_reg_decode();
    puts("kernel probe, MUX gating and EC H2RAM decode checks passed");
    return 0;
}
