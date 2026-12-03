/* Checks the symbols that follow the C compiler against the compiler
 * building this file. */

#include "config.h"

#if defined(__GNUC__) && !defined(__clang__)
#define IS_GCC 1
#else
#define IS_GCC 0
#endif

#if IS_GCC != defined(CONFIG_CC_IS_GCC)
#error "CONFIG_CC_IS_GCC is not the compiler's answer"
#endif

#if defined(CONFIG_HAVE_GCC_PLUGINS) != defined(CONFIG_CC_IS_GCC)
#error "CONFIG_HAVE_GCC_PLUGINS does not follow CONFIG_CC_IS_GCC"
#endif

#if CONFIG_INLINE_LIMIT != (IS_GCC ? 600 : 100)
#error "CONFIG_INLINE_LIMIT does not follow CONFIG_HAVE_GCC_PLUGINS"
#endif

/* The `select()` of the BUILD file on the same symbol. */
#if defined(SELECTED_GCC_PLUGINS) != defined(CONFIG_HAVE_GCC_PLUGINS)
#error "a select() on CONFIG_HAVE_GCC_PLUGINS disagrees with config.h"
#endif

/* Follows both toolchains: on where the `.config` asks and both hold. */
#if defined(CONFIG_FAST_PATH) != \
    (defined(CONFIG_HAVE_GCC_PLUGINS) && defined(CONFIG_RUST_UNSTABLE))
#error "CONFIG_FAST_PATH does not follow its dependencies"
#endif

/* Follows neither: as the `.config` set it. */
#ifndef CONFIG_VERBOSE
#error "CONFIG_VERBOSE should be defined"
#endif

int main(void) { return 0; }
