#include <stdio.h>

#include "config.h"

int main(void) {
    int failed = 0;

    /* The .config turns off the symbol a probe gates. */
#if CONFIG_LTO
    fprintf(stderr, "FAIL: CONFIG_LTO should be undefined (set to n)\n");
    failed = 1;
#endif

    /* The values given to the source repository still hold. */
#if CONFIG_GCC_VERSION != 13
    fprintf(stderr, "FAIL: CONFIG_GCC_VERSION should be 13, got %d\n",
            CONFIG_GCC_VERSION);
    failed = 1;
#endif

#if !CONFIG_CC_HAS_LTO
    fprintf(stderr, "FAIL: CONFIG_CC_HAS_LTO should be 1\n");
    failed = 1;
#endif

#if CONFIG_PAGE_SHIFT != 16
    fprintf(stderr, "FAIL: CONFIG_PAGE_SHIFT should be 16, got %d\n",
            CONFIG_PAGE_SHIFT);
    failed = 1;
#endif

    return failed;
}
