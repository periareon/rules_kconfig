"""What U-Boot's Makefile exports to Kconfig, as this example gives it."""

# U-Boot's tree probes `$(CC)` (scripts/Kconfig.include) and carries no
# dummy tools, so the oracle runs `dummy-gcc` here as `CC`, which answers as
# GCC 13.3 does on every host, and the repository is given the values that
# makes of the symbols (`settings_values` in MODULE.bazel); `CC` names the
# command as the tree's Makefile
# would. `CC_VERSION_TEXT` and `UBOOTVERSION` only reach a comment and the
# main menu's title. MODULE.bazel repeats this table for the `kconfig.repo`
# tags, as it cannot load this file.
U_BOOT_ENV = {
    "CC": "gcc",
    "CC_VERSION_TEXT": "gcc",
    "LD": "ld",
    "UBOOTVERSION": "2025.10",
}
