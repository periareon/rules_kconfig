#!/bin/sh
# The symbol lines of a `.config`, `CONFIG_<name>=...` and
# `# CONFIG_<name> is not set`, without the heading, the menus' titles and
# the blank lines between them, for comparing a `:dot_config` written from
# the build settings with what `conf` writes. `config_symbols` of defs.bzl
# runs this with `run_binary`.
#
#   config_symbols.sh IN OUT
set -e

grep -e '^CONFIG_' -e '^# CONFIG_.* is not set$' "$1" > "$2" || [ $? -eq 1 ]
