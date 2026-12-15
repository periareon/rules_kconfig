#include <stdio.h>

#include "config.h"

int main(void) {
    int failed = 0;

#if CONFIG_VERSION != 42
    fprintf(stderr, "FAIL: CONFIG_VERSION should be 42, got %d\n",
            CONFIG_VERSION);
    failed = 1;
#endif

#if CONFIG_ENABLED
    fprintf(stderr, "FAIL: CONFIG_ENABLED should be undefined (default n)\n");
    failed = 1;
#endif

#ifndef CONFIG_AT_LEAST_40
    fprintf(
        stderr,
        "FAIL: CONFIG_AT_LEAST_40 should be defined: CONFIG_VERSION is %d\n",
        CONFIG_VERSION);
    failed = 1;
#endif

#ifndef CONFIG_IN_THE_FORTIES
    fprintf(
        stderr,
        "FAIL: CONFIG_IN_THE_FORTIES should be defined: CONFIG_VERSION is %d\n",
        CONFIG_VERSION);
    failed = 1;
#endif

#ifdef CONFIG_PAST_FIFTY
    fprintf(
        stderr,
        "FAIL: CONFIG_PAST_FIFTY should be undefined: CONFIG_VERSION is %d\n",
        CONFIG_VERSION);
    failed = 1;
#endif

#if CONFIG_LEVEL != 100
    fprintf(stderr, "FAIL: CONFIG_LEVEL should be 100, got %d\n", CONFIG_LEVEL);
    failed = 1;
#endif

#ifdef CONFIG_LEVEL_PAST_200
    fprintf(
        stderr,
        "FAIL: CONFIG_LEVEL_PAST_200 should be undefined: CONFIG_LEVEL is %d\n",
        CONFIG_LEVEL);
    failed = 1;
#endif

#if CONFIG_MASK != 0x100
    fprintf(stderr, "FAIL: CONFIG_MASK should be 0x100, got 0x%x\n",
            CONFIG_MASK);
    failed = 1;
#endif

#ifndef CONFIG_MASK_PAST_200
    fprintf(
        stderr,
        "FAIL: CONFIG_MASK_PAST_200 should be defined: CONFIG_MASK is 0x%x\n",
        CONFIG_MASK);
    failed = 1;
#endif

    return failed;
}
