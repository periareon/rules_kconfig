#include "config.h"

#if !defined(CONFIG_MODULES) || CONFIG_MODULES != 1
#error "CONFIG_MODULES should be 1: `option modules` is accepted"
#endif

#if !defined(CONFIG_FEATURE) || CONFIG_FEATURE != 1
#error "CONFIG_FEATURE should be 1: a symbol with ---help--- is parsed"
#endif

#ifdef CONFIG_BACKEND_A
#error \
    "CONFIG_BACKEND_A should be undefined: the choice is optional and nothing chose"
#endif

#ifdef CONFIG_BACKEND_B
#error \
    "CONFIG_BACKEND_B should be undefined: the choice is optional and nothing chose"
#endif

#ifndef CONFIG_NAME
#error "CONFIG_NAME should be defined"
#endif

/* Nothing gives CONFIG_RETRIES a value, and the header defines it as
 * nothing, as `autoconf.h` of 4.19 does: pasted after a 1 it is still 1. */
#define PASTE_(a, b) a##b
#define PASTE(a, b) PASTE_(a, b)
#if !defined(CONFIG_RETRIES) || PASTE(1, CONFIG_RETRIES) != 1
#error "CONFIG_RETRIES should be defined as nothing"
#endif

int main(void) { return 0; }
