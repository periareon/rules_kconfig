# rules_kconfig

Bazel rules for parsing [Kconfig](https://www.kernel.org/doc/html/latest/kbuild/kconfig-language.html)
files and generating equivalent Bazel build settings.

A kconfig repository exposes each `config` symbol as a Bazel
[build setting](https://bazel.build/extending/config) flag
(`bool_flag`, `int_flag`, or `string_flag`) whose default matches the
Kconfig-declared default. It also generates a `config.h` header (via
[rules_cc_autoconf](https://github.com/periareon/rules_cc_autoconf)) that
reflects the active flag values, so C/C++ code can consume the configuration
with `#include "config.h"`.

## Design goals

The goal is that every option of a Kconfig tree is something Bazel can
`select()` on, with the value the Kconfig tools would give it.

Most options are a function of the tree and its `.config`, and the
repository calculates them when it is generated. Some are not: a tree asks
its toolchain what it is by running a script (`CC`, `AR`, `GCC_VERSION`,
`CC_IS_CLANG`, whether `RUSTC` is a nightly), and the answer belongs to the
build, where Bazel resolves the toolchain. The repository rule runs no
script. For those the rules hold to three things:

- A value that cannot be determined is an error when the repository is
  generated, which names the symbols. It is never a guess.
- The user provides the replacement: a value where one answer is right for
  every build (`settings_values`), or a target that gives the build's answer
  (`settings_labels`).
- Everything calculated from such a symbol follows the target. A chain like
  `CC` to `CC_IS_GCC` to `GCC_VERSION` to the options that test the version
  is a `select()` at every step, or an error where no `select()` can say it.

See [The tree's `$(shell,...)` commands](#the-trees-shell-commands) for the
error and the two replacements,
[Build-time values with `settings_labels`](#build-time-values-with-settings_labels)
for the targets, and [`examples/toolchain_settings/`](../../examples/toolchain_settings/)
and [`examples/settings_labels/`](../../examples/settings_labels/) for a C
and a Rust toolchain and a version number followed that way.

## Setup

Add the dependency to your `MODULE.bazel`:

```python
bazel_dep(name = "rules_kconfig", version = "{version}")
```

Then register a kconfig repository via the module extension:

```python
kconfig = use_extension("@rules_kconfig//kconfig:extensions.bzl", "kconfig")
kconfig.repo(
    name = "my_kconfig",
    kconfig = "//:Kconfig",
)
use_repo(kconfig, "my_kconfig")
```

The tree is parsed by the Linux kernel's own Kconfig parser, which the
extension downloads for the host (see [Parser](#parser)). `menuconfig` is
the kernel's own `mconf` too, built from the same sources with bison, flex
and ncurses from the registry, launched by a small C++ program built from
source.

## Kconfig versions

Kconfig has no version of its own: the language is whatever the kernel's
`scripts/kconfig` accepts at a release, and that has changed over the years.
`kconfig_version` names the kernel release a tree is written for, and the
tree is then parsed and resolved exactly as that release's `conf` would:

- For a kernel tree, its release: `6.12`, or `6.12.7`.
- For a project with its own copy of the parser, the release the copy was
  synced from.
- A tree that uses `---help---`, `optional` choices or `option` needs a
  version before `6.10`, where the kernel dropped them.

Any `major.minor` or `major.minor.patch` is accepted; the default is `6.17`,
the newest release checked. `rules_kconfig` carries the parser of the
releases where the language changed, and a version is served by the newest
one at or below it:

| `kconfig_version` | parser |
| --- | --- |
| `6.12` and newer | Linux 6.12 |
| `4.19` to `6.11` | Linux 4.19 |

A version below `4.19` is an error. The version is recorded in the
generated repository's manifest, and the `kconfig.overrides` layered on the
repository use the same parser; they take no version of their own.

```python
kconfig.repo(
    name = "my_kconfig",
    kconfig = "@my_tree//:Kconfig",
    kconfig_version = "4.19",
)
```

## Parser

The parser is the Linux kernel's `scripts/kconfig`, of every release in
[Kconfig versions](#kconfig-versions), with this repository's generators,
in one program that a release of `rules_kconfig` ships in two builds. The
`kconfig` extension declares a repository for each, `kconfig_parser_wasm`
and `kconfig_parser_tool_<os>_<cpu>`, the same set on every host, and a
generated repository downloads only the one it runs, through Bazel's
repository cache, the first time. Both builds generate the same repository,
byte for byte.

`bazel fetch --all` and `bazel vendor --all` fetch every build, so an output
base, repository cache or vendor directory filled on one host serves another
offline.

### WebAssembly

On Bazel 9.3 or newer with

```text
common --experimental_repository_ctx_execute_wasm
```

in `.bazelrc`, the repository rules run the parser as a WebAssembly module
with `repository_ctx.execute_wasm`. The module cannot touch the filesystem,
the environment or a shell, so the rules read on its behalf: they read the
source tree ahead, every directory's listing and every `Kconfig*` file, and
hand it to the module, which asks for what that leaves, files with other
names and the variables a Kconfig names, in a further round. The rules run
no command either: a symbol defined with a `$(shell,...)` command takes its
value from `settings_values`
(see [The tree's `$(shell,...)` commands](#the-trees-shell-commands)).
Everything read is recorded as an input of the repository, environment
variables through `repository_ctx.getenv`, so a repository is reproducible
and Bazel may take it from the repo contents cache instead of generating it
again. With Bazel 10,
`--experimental_repository_ctx_wasm_compilation` compiles the module to JVM
bytecode, which is several times faster than interpreting it.

### Native

Where Bazel cannot run the module, Bazel 7 and 8 or without the flag, the
rules run the same program built natively for the host, with
`repository_ctx.execute` under the same protocol. A release has native builds
for Linux and Windows on x86_64 and aarch64 and for macOS on aarch64.

`--repo_env=RULES_KCONFIG_USE_WASM=0` takes the native build where Bazel
could run the module: interpreted, the module is many times slower than the
native build, which on a large tree is minutes against a second.

### A source checkout

A source checkout of `rules_kconfig` carries no builds. Name one with
`RULES_KCONFIG_WASM` or `RULES_KCONFIG_TOOL` through `--repo_env`: an
absolute path or a URL, for instance the outputs of
`bazel build --config=wasm32 @rules_kconfig//kconfig/private/parser:kconfig_wasm`
and `bazel build @rules_kconfig//kconfig/private/parser:kconfig_tool`.
`RULES_KCONFIG_WASM_INTEGRITY` and `RULES_KCONFIG_TOOL_INTEGRITY` may give
the integrity (`sha256-...`) of a URL.

## Generated repository

For a Kconfig file such as:

```text
config FOO
    bool "Enable FOO"
    default n

config COUNT
    int "Count"
    default 3
```

The generated repository `@my_kconfig` contains:

| Target                                 | Description                                   |
| -------------------------------------- | --------------------------------------------- |
| `@my_kconfig//:CONFIG_FOO`             | `bool_flag` (default `False`)                 |
| `@my_kconfig//:CONFIG_COUNT`           | `int_flag` (default `3`)                      |
| `@my_kconfig//:config`                 | `cc_library` providing `config.h`             |
| `@my_kconfig//:dot_config`             | the `.config` of the build, from the flags    |
| `@my_kconfig//settings.CONFIG_FOO_Y`   | `config_setting` matching `CONFIG_FOO = true`  |
| `@my_kconfig//settings.CONFIG_FOO_N`   | `config_setting` matching `CONFIG_FOO = false` |
| `@my_kconfig//settings.CONFIG_COUNT_3` | `config_setting` matching `CONFIG_COUNT = 3`   |

## Usage

### Setting flag values

Flags can be set on the command line or in `.bazelrc`:

```text
build --@my_kconfig//:CONFIG_FOO=true
build --@my_kconfig//:CONFIG_COUNT=7
```

### Consuming `config.h`

Depend on the generated `cc_library` to include the header:

```python
cc_library(
    name = "mylib",
    srcs = ["mylib.c"],
    deps = ["@my_kconfig//:config"],
)
```

```c
#include "config.h"

#if CONFIG_FOO
/* FOO is enabled */
#endif
```

The header follows the Kconfig tools' `autoconf.h`: `bool` and `tristate`
symbols set to `y` define `CONFIG_<name>` as `1`, a `tristate` set to `m`
defines `CONFIG_<name>_MODULE` instead, `int` and `hex` values are unquoted,
`string` values are quoted (an empty string is `""`), and a symbol that is `n`
is left undefined. So is a symbol the configuration gives no value because its
`depends on` is unmet: its flag still exists, with the falsey default of its
type, but `config.h` leaves it out so that `#ifdef` tells it apart from one
set to `0` or `""`, as the kernel's headers expect.

A tree of a kernel before 5.x writes an `int` that nothing gives a value
without one, `CONFIG_<name>=`, and defines it as nothing. Its flag is `0`,
and while it keeps that value `rendered.config`, `:dot_config` and `config.h`
have the symbol as those tools write it.

Some trees' sources expect a `CONFIG_<name>` for every symbol instead.
`write_invisible = True` on `kconfig.repo` writes every symbol, as BusyBox's
`conf` does: one the configuration gives no value goes to `rendered.config`,
in its place, as `# CONFIG_<name> is not set` or with the empty value of its
type (`CONFIG_<name>=""`, `CONFIG_<name>=0`), and `config.h` defines it so.

### The `.config` of the build

`@my_kconfig//:dot_config` is the `.config` of the configuration being
built: every flag's current value, as the Kconfig tools write it, in the
order of the menu. It reflects flags set on the command line and the
overlay of a `kconfig.overrides`, where `rendered.config` is the
configuration the repository was generated with. For a tree that embeds its
configuration or reads it back, use `$(location @my_kconfig//:dot_config)`.

The file agrees with `config.h`: a symbol the configuration gives no value
is left out of both. A flag set on the command line is written as set; the
tools' `olddefconfig` over the file settles what that shows or hides.

### Reacting to flags with `config_setting`

The generated repository includes a `settings/` subpackage with
`config_setting` targets for every flag. Bool flags produce two targets:
`CONFIG_<NAME>_Y` and `CONFIG_<NAME>_N`. Int and string flags produce a target matching their Kconfig
default value (named `CONFIG_<NAME>_<value>`; a character a target name may
not hold, such as `:`, is `_` in the name, while the value matched is the
value itself).

Use these directly in `select()`:

```python
cc_library(
    name = "mylib",
    srcs = ["mylib.c"],
    deps = select({
        "@my_kconfig//settings:kconfig.CONFIG_FOO_Y": ["//extras:foo_support"],
        "//conditions:default": [],
    }),
)
```

#### Custom values with `kconfig_config_settings`

To match non-default values or multiple values for an int/string flag,
load the generated `settings.bzl` macro and pass an `options` dict.
The `name` parameter prefixes every generated target:

```python
load("@my_kconfig//:settings.bzl", "kconfig_config_settings")

kconfig_config_settings(
    name = "settings",
    options = {
        "CONFIG_COUNT": ["1", "3", "5"],
    },
)
```

This produces `settings.CONFIG_FOO` (bool, auto), `settings.CONFIG_COUNT_1`,
`settings.CONFIG_COUNT_3`, and `settings.CONFIG_COUNT_5`. Flags not listed
in `options` fall back to their Kconfig default. Flags with neither are
simply skipped.

## Providing defaults via `.config`

You can supply a `.config` file to override Kconfig defaults. Pass the
`defaults` attribute when declaring the repository:

```python
kconfig.repo(
    name = "my_kconfig",
    kconfig = "//:Kconfig",
    defaults = "//:.config",
)
```

A symbol defined with a `$(shell,...)` command has the value
`settings_values` gives it (see [The tree's `$(shell,...)`
commands](#the-trees-shell-commands)), and where it has a prompt a `.config`
sets it like any other symbol.

## The tree's environment variables

A Kconfig tree may read variables with `$(NAME)` or `option env`. Give the
variables the tree expects with `env`, per repository, so that several
configurations of one tree can come out of a workspace:

```python
kconfig.repo(
    name = "my_kconfig_arm64",
    kconfig = "@my_tree//:Kconfig",
    defaults = "//configs:arm64_defconfig",
    env = {
        "ARCH": "arm64",
        "SRCARCH": "arm64",
    },
)
```

A variable `env` does not name is read from the repository rule's own
environment (`--repo_env`). The variables are recorded in the manifest and
apply to `kconfig.overrides` layered on the repository, and the generated
repository's `kconfig_library` carries them, with the version, for
`menuconfig`. The [upstream example](../../examples/upstream/) generates
repositories this way and checks them against the trees' own `conf`.

## Fixed values with `settings_values`

A `.config` sets the symbols that have a prompt. `settings_values` gives any
symbol a value, one without a prompt too, by its `CONFIG_*` name and as a
`.config` writes the value, without the quotes:

```python
kconfig.repo(
    name = "my_kconfig",
    kconfig = "//:Kconfig",
    settings_values = {
        "CONFIG_HAS_FPU": "y",
        "CONFIG_PAGE_SHIFT": "12",
    },
)
```

The value replaces the symbol's defaults and nothing else: the symbol's
dependencies still decide whether it has a value, what selects it still
does, and where it has a prompt a `.config` still sets it. The symbols that
depend on it are calculated from the value given. A value for a symbol the
tree does not have, or one the symbol's type cannot have, is an error. The
values are recorded in the manifest and apply to the `kconfig.overrides`
layered on the repository.

`settings_labels` is the same for a value only the build knows (see
[Build-time values with `settings_labels`](#build-time-values-with-settings_labels)).
See [`examples/settings_values/`](../../examples/settings_values/) for a
complete working example.

## The tree's `$(shell,...)` commands

A tree's Kconfig files may run commands while the tree is parsed, to probe
the compiler and linker named by `CC` and `LD`:

```text
config CC_IS_GCC
    def_bool $(success,test "$(cc-name)" = GCC)

config GCC_VERSION
    int
    default $(shell,$(srctree)/scripts/gcc-version.sh $(CC))
```

The repository rule runs none of them. A repository is a function of what
it is given, so a symbol defined with a command is given its value instead,
with `settings_values`:

```python
kconfig.repo(
    name = "my_kconfig_arm64",
    kconfig = "@my_tree//:Kconfig",
    env = {"ARCH": "arm64", "SRCARCH": "arm64", "CC": "gcc"},
    settings_values = {
        "CONFIG_CC_IS_GCC": "y",
        "CONFIG_GCC_VERSION": "130300",
    },
)
```

That goes for a command anywhere in the definition, in a condition as much
as in a default:

```text
config STACKPROTECTOR
    bool "Stack Protector buffer overflow detection"
    depends on $(cc-option,-fstack-protector)
    default y
```

Here the value given is the symbol's default, `"y"` with a toolchain that
supports the option and `"n"` with one that does not, and the condition
then holds: the symbol's other dependencies still apply, and a `.config`
still sets it. A symbol inside an `if` or a menu whose condition runs a
command is defined with it too.

A symbol defined with a command and given no value is an error that lists
every one, with its type and where it is defined, ready to fill in. The
values are what the tree's own build would calculate, so that the
configuration is the one it builds. A symbol named in `settings_labels`
needs no value: where the tree is calculated, a default that is a command's
output counts as unset (`n`, `0` or empty), unless `settings_values` names
the symbol as well.

A check the tree makes of the toolchain with `$(error-if,...)` over a
command decides no symbol, and never fails.

The [upstream example](../../examples/upstream/)
gives the kernel's and U-Boot's symbols their values this way.

## Interactive configuration with `menuconfig`

The `menuconfig` rule runs `mconf`, the `make menuconfig` terminal UI of
the kernel's `scripts/kconfig`, built from the parser version that serves
the release the tree is written for, so that what it accepts and writes is
what the repository rule reads. Add a target to your `BUILD.bazel`:

```python
load("@rules_kconfig//kconfig:menuconfig.bzl", "menuconfig")

menuconfig(
    name = "menuconfig",
    config = ".config",
    kconfig = "@my_kconfig//:lib",
)
```

Then run it:

```bash
bazel run //:menuconfig
```

The TUI reads and writes the file `config` names, relative to the root
module's workspace. The file must exist there: the launcher resolves the
path on disk and refuses one that leads outside the workspace or to no
file, so `menuconfig` edits a file of your own and nothing else. Everything
else comes from the `kconfig_library`: the files, the release
(`kconfig_version`) and the variables the tree reads (`env`, `env_labels`),
which the `lib` of a generated repository carries as its `kconfig.repo` was
given them. The target's own `env` is set over the library's, for a variable
of this run only: a tree variable with another value for this target, or
one `mconf` itself reads, such as `MENUCONFIG_COLOR`.

`mconf` runs over the library's files in the runfiles: the root's directory
there is `$(srctree)` and the working directory, as `conf` has them when a
tree's `$(shell,...)` commands run. A tree whose Kconfig files run its own
scripts lists them in the library's `srcs`; a generated repository has
them already: the repository rule copies the tree's files its Kconfig files
name through `$(srctree)` (the kernel's `scripts/cc-version.sh`, U-Boot's
`scripts/gcc-version.sh`), and what those name in turn, beside the Kconfig
files, read from the files and not from running anything. Everything is found through the runfiles and
`BUILD_WORKSPACE_DIRECTORY`; no path is absolute or resolved through
symlinks.

A repository generated with `defaults`, and a `kconfig.overrides` over a
`config`, have a `menuconfig` of their own over that file when it is the
root module's: `bazel run @my_kconfig//:menuconfig`. The next build after a
save is under the new configuration, as the repository reads the file.

`mconf` is a curses program over POSIX, so `menuconfig` is for Linux and
macOS. On Windows the target is incompatible: `bazel build //...` skips it,
and `bazel run` reports why.

## Build-time values with `settings_labels`

Some Kconfig symbols derive their default from the toolchain, through
`$(shell,...)`, for example a compiler version:

```text
config CLANG_VERSION
    int
    default $(shell,$(srctree)/scripts/clang-version.sh $(CC))
```

The repository rule runs no command, and `settings_values` gives such a symbol
one value for the repository, where the build's toolchain may be another.
Use `settings_labels` to replace the generated flag with a rule of your own
that supplies the value during the build, in place of a value in
`settings_values`:

```python
kconfig.repo(
    name = "my_kconfig",
    kconfig = "//:Kconfig",
    settings_labels = {
        "CONFIG_CLANG_VERSION": "//:clang_version",
    },
)
```

The label must point to a target that provides `BuildSettingInfo`. Since
Bazel does not allow `build_setting` rules to resolve toolchains
([bazelbuild/bazel#21545](https://github.com/bazelbuild/bazel/issues/21545)),
write a regular rule instead:

```python
load("@bazel_skylib//rules:common_settings.bzl", "BuildSettingInfo")

def _clang_version_impl(ctx):
    cc_toolchain = ctx.toolchains["@rules_cc//cc:toolchain_type"]
    # ... compute version from toolchain ...
    return [BuildSettingInfo(value = version)]

clang_version = rule(
    implementation = _clang_version_impl,
    toolchains = ["@rules_cc//cc:toolchain_type"],
)
```

For a value a toolchain already knows, a "Make" variable such as `$(CC)`,
`$(C_COMPILER)` or rules_rust's `$(RUSTC)`, `make_variable_setting` is that
rule, with the toolchain targets in its `toolchains` attribute:

```python
load("@rules_kconfig//kconfig:defs.bzl", "make_variable_setting")

make_variable_setting(
    name = "cc_path",
    expression = "$(CC)",
    toolchains = ["@rules_cc//cc:current_cc_toolchain"],
)

make_variable_setting(
    name = "cc_is_clang",
    equals = "clang",
    expression = "$(C_COMPILER)",
    toolchains = ["@rules_cc//cc:current_cc_toolchain"],
    type = "bool",
)
```

Named in `settings_labels`, these give `CONFIG_CC_VERSION_TEXT` or
`CONFIG_CC_IS_CLANG` the toolchain Bazel resolved for the build, in
`config.h` and `select()`, which an ordinary `cc_library` or `rust_library`
then consumes.

Settings provided via `settings_labels`:

- appear in the generated `config.h` with the correct value,
- have `config_setting` targets in `settings/` like any symbol (a bool's
  `CONFIG_<NAME>_Y` and `CONFIG_<NAME>_N`, the values of `settings_options`
  otherwise),
- cannot be set from the command line,
- are skipped by `kconfig.overrides` transitions: the value always
  comes from the user-provided rule. A line for one in the overrides'
  `.config` would change nothing and is an error, unless the symbol is named
  in `ignored_settings` of the `kconfig.overrides` (for a whole `.config`
  that sets every symbol).

See [`examples/settings_labels/`](../../examples/settings_labels/) for a
complete working example including an overrides layer.

### Symbols that depend on a labeled symbol

A symbol calculated from a labeled symbol follows it at build time. With
`CONFIG_CC_IS_GCC` labeled as above:

```kconfig
config HAVE_GCC_PLUGINS
	def_bool CC_IS_GCC

config INLINE_LIMIT
	int
	default 600 if HAVE_GCC_PLUGINS
	default 100
```

the repository generates both dependents as a `select()` over the labeled
setting, with the value the tree calculates for each value it can have:

```python
kconfig_derived_setting(
    name = "CONFIG_INLINE_LIMIT",
    type = "int",
    value = select({
        ":kconfig_when.CC_IS_GCC_y": ["600"],
        ":kconfig_when.CC_IS_GCC_n": ["100"],
    }),
)
```

So `config.h`, `:dot_config` and the `config_setting` targets of `settings/`
have the values of the toolchain in use, however many symbols lie between,
and a symbol that depends on several labeled ones selects on all of them.
Such a symbol is not a flag: it cannot be set from the command line and
`kconfig.overrides` transitions skip it. The repository's own `defaults`
still decide it where it has a prompt, within what the labeled symbols
allow.

A labeled `int` or `hex` is followed through the comparisons the tree makes
of it with numbers, which is how a tree asks about a version:

```kconfig
config GCC_VERSION
	int
	default $(shell,$(srctree)/scripts/gcc-version.sh $(CC))

config CC_HAS_ASM_GOTO_OUTPUT
	def_bool GCC_VERSION >= 110500
```

A `select()` cannot compare numbers, so the repository declares a target
per number the tree compares the setting with, which says whether the
build's value is at least that, and the dependents select on those:

```python
kconfig_threshold_setting(
    name = "kconfig_at_least.GCC_VERSION.110500",
    at_least = "110500",
    setting = ":CONFIG_GCC_VERSION",
)

kconfig_derived_setting(
    name = "CONFIG_CC_HAS_ASM_GOTO_OUTPUT",
    type = "bool",
    value = select({
        ":kconfig_when.GCC_VERSION_lt_110500": [],
        ":kconfig_when.GCC_VERSION_ge_110500": ["y"],
    }),
)
```

The setting gives the number as an int or as its text, read as the Kconfig
tools read it: in decimal for an `int`, in base 16 for a `hex` (`0x1F` or
`1F`). Text that is no such number is an error when the build is analyzed.

The tree's own conditions on a labeled symbol still apply: the build
setting stands in for the symbol's defaults, not for its `depends on`. A
symbol that follows `CC_HAS_RANDSTRUCT`, which itself
`depends on !CC_IS_CLANG || CLANG_VERSION >= 160000`, follows all three.

What has no `select()` is an error when the repository is generated, with
the symbols listed, and never a value quietly taken from somewhere else:

- a symbol that takes a labeled number's value (`default GCC_VERSION`, a
  `range` bound), or compares it with another symbol or a text;
- any symbol that depends on a labeled `string`;
- a symbol that follows more labeled symbols than the repository calculates
  cases for (1024 combinations of the values and ranges it follows).

Give such a symbol a build setting of its own in `settings_labels`, or its
value in `settings_values`.

Each symbol is calculated only for the labeled symbols it can follow as the
tree is configured, so the number of labeled symbols in a tree is not
limited. The result is checked before the repository is written: the tree
is calculated for labeled values picked at random, and every symbol has to
agree with its `select()`.

See [`examples/toolchain_settings/`](../../examples/toolchain_settings/) for
symbols that follow a C++ and a Rust toolchain.

### What labeling a symbol takes away

`settings_labels` is a decision of whoever declares the `kconfig.repo`, and
it binds everyone who builds on the repository. A labeled symbol, and every
symbol calculated from one, is fixed by the repository:

- No flag sets it. `--@my_kconfig//:CONFIG_X=...` is an error for a target
  that is not a build setting.
- No `kconfig.overrides` changes it. The overrides' transition sets flags,
  and the repository's targets are the same under it. A `.config` that
  would have such a symbol otherwise fails when the overrides repository is
  generated, with the symbols listed: by setting the symbol itself, or by
  setting a flag the symbol depends on as well, so that the repository's
  `select()` no longer holds. A line that only repeats what the repository
  has is an error too, as nothing reads it, unless `ignored_settings` of the
  `kconfig.overrides` names the symbol.
- A symbol with a prompt that depends on a labeled one has the answer of
  the repository's `defaults`, for every consumer.

One case is not caught. A flag given on the command line that a selected
symbol depends on changes the flag and not the symbol: the `select()` was
calculated with the flag as the repository's configuration has it.

So label a symbol where the build must decide it (what a compiler is, what
it supports) and no configuration should, and expect the symbols below it to
leave the reach of `.config` files. A consumer who needs a different answer
for one of them cannot get it from an overrides repository; the change
belongs where the `kconfig.repo` is declared, with its maintainers: another
`defaults`, a `settings_values` in place of the label, or a second
repository for the other configuration.


## Overriding configuration on external repositories

When a kconfig repository is declared by an external dependency, use
`kconfig.overrides` to overlay your own `.config` without modifying the
external module. If the source repository was itself created with a
`.config`, the overrides are stacked on top of those base values. The tree
is parsed again as the source repository parsed it, from what its manifest
records: the variables, the `kconfig_version`, the `write_invisible`, and
the `settings_values`, so that the overrides are that configuration with other
values:

```python
kconfig = use_extension("@rules_kconfig//kconfig:extensions.bzl", "kconfig")
kconfig.overrides(
    name = "my_board_config",
    kconfig = "@ext_kconfig//:ext_kconfig",
    config = "//:.config",
)
use_repo(kconfig, "my_board_config")
```

Then wrap targets that depend on kconfig flags with the generated
transition rule:

```python
load("@my_board_config//:defs.bzl", "with_kconfig_overrides")

with_kconfig_overrides(
    name = "ext_config_customized",
    actual = "@ext_kconfig//:config",
)
```

Values explicitly set on the command line take precedence over the
overlay. The overrides repository's `:config` and `:dot_config` are the
`config.h` and `.config` of the overlaid configuration.

The overrides change flags. A symbol the source repository has a build
setting for (`settings_labels`), and the symbols calculated from it, are not
theirs to change, and a `.config` that tries fails when the repository is
generated; see [What labeling a symbol takes
away](#what-labeling-a-symbol-takes-away).
