#include <stdio.h>

#include "config.h"

int main(void) {
    int failed = 0;

    /* Defaults that are a command's output: the values given. */
#if CONFIG_GCC_VERSION != 13
    fprintf(stderr, "FAIL: CONFIG_GCC_VERSION should be 13, got %d\n",
            CONFIG_GCC_VERSION);
    failed = 1;
#endif

#if !CONFIG_CC_HAS_LTO
    fprintf(stderr, "FAIL: CONFIG_CC_HAS_LTO should be 1\n");
    failed = 1;
#endif

    /* A command in a condition: the value given is the default. */
#if !CONFIG_LTO
    fprintf(stderr, "FAIL: CONFIG_LTO should be 1\n");
    failed = 1;
#endif

    /* Calculated from the value given for CONFIG_GCC_VERSION. */
#if !CONFIG_NEW_INLINING
    fprintf(stderr, "FAIL: CONFIG_NEW_INLINING should be 1\n");
    failed = 1;
#endif

    /* A symbol that runs no command, given a value in place of 12. */
#if CONFIG_PAGE_SHIFT != 16
    fprintf(stderr, "FAIL: CONFIG_PAGE_SHIFT should be 16, got %d\n",
            CONFIG_PAGE_SHIFT);
    failed = 1;
#endif

    return failed;
}
