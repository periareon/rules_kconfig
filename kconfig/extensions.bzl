"""Module extension for declaring kconfig repositories."""

load("//kconfig:kconfig_overrides_repository.bzl", "kconfig_overrides_repository")
load("//kconfig:kconfig_repository.bzl", "kconfig_repository")
load("//kconfig/private:parser_backend.bzl", "kconfig_parser_repository", "parser_builds")
load("//kconfig/private:versions.bzl", "DEFAULT_KCONFIG_VERSION", "PARSER_VERSIONS", "parser_version")
load("//kconfig/private/parser/kernel:repository.bzl", "kernel_kconfig_repository", "kernel_kconfig_repository_name")

_KCONFIG_VERSION_DOC = """\
The kernel release the tree is written for: `{default}` (the default), `6.12.7`,
`4.19`. Kconfig has no version of its own, so this is the release of the
kernel tree, or the one a project's copy of `scripts/kconfig` was synced
from. The tree is parsed and resolved as that release's
`conf` would, by the newest parser rules_kconfig builds at or below the
version ({parsers}); a version below the oldest is an error. The version is
recorded in the manifest, and the overrides layered on the repository use
the same.
""".format(
    default = DEFAULT_KCONFIG_VERSION,
    parsers = ", ".join(["`{}`".format(v) for v in PARSER_VERSIONS]),
)

_REPO = tag_class(
    doc = "Declare a kconfig repository to be generated from a Kconfig file tree.",
    attrs = {
        "defaults": attr.label(
            doc = "Optional .config file providing default overrides for Kconfig symbols.",
        ),
        "env": attr.string_dict(
            doc = """\
Environment variables for the Kconfig tree: what `$(NAME)` and `option env`
read, over the repository rule's own environment (`--repo_env`). The kernel's tree reads `ARCH`,
`SRCARCH`, `CC`, `LD` and others its Makefile exports, so that several
architectures' repositories can be generated in one workspace.
""",
            default = {},
        ),
        "kconfig": attr.label(
            doc = "The root Kconfig file to parse. All files referenced via `source` directives are followed automatically.",
            mandatory = True,
        ),
        "kconfig_version": attr.string(
            doc = _KCONFIG_VERSION_DOC,
            default = DEFAULT_KCONFIG_VERSION,
        ),
        "name": attr.string(
            doc = "The name of the generated repository. Symbols are accessible as `@<name>//:CONFIG_<symbol>`.",
            mandatory = True,
        ),
        "settings_labels": attr.string_keyed_label_dict(
            doc = """\
Map of `CONFIG_*` names to the labels of user-provided rules that replace the
generated flags. Each label must point to a target that provides
BuildSettingInfo, and several names may share one. Use this for symbols
whose values depend on the build configuration (e.g. toolchain-derived values
like compiler version).
""",
            default = {},
        ),
        "settings_options": attr.string_list_dict(
            doc = "Optional map of CONFIG_* names to lists of string values for generated config_settings.",
            default = {},
        ),
        "settings_values": attr.string_dict(
            doc = """\
Map of `CONFIG_*` names to values that replace the symbols' defaults, as a
`.config` writes them without the quotes (`"CONFIG_CC_IS_GCC": "y"`,
`"CONFIG_GCC_VERSION": "130300"`). Any symbol may be named, one without a
prompt too, which a `.config` cannot set; its dependencies still apply, and
a `.config` still sets one with a prompt. The repository rule runs no
command, so a symbol defined with a `$(shell,...)`, as a default or in a
condition (`depends on`, `if`), needs a value here or a build setting in
`settings_labels`: one with neither is an error that lists them, ready to
fill in. The values apply to the `kconfig.overrides` layered
on the repository.
""",
            default = {},
        ),
        "write_invisible": attr.bool(
            doc = """\
Write the symbols the configuration makes invisible (no prompt applies and
no default does) too: to `rendered.config`, each in its place, as
`# CONFIG_X is not set` or with the type's empty value (`CONFIG_X=""`,
`CONFIG_X=0`), and to `config.h` as that value, so that a `string` or `int`
is defined, an empty one. The kernel's tools leave such a symbol out of
`.config` and `autoconf.h`, so that `#ifdef` can tell; for sources that
expect a `CONFIG_X` for every symbol, as BusyBox's `conf` writes it.
""",
            default = False,
        ),
    },
)

_OVERRIDES = tag_class(
    doc = "Overlay .config overrides onto an existing kconfig repository.",
    attrs = {
        "config": attr.label(
            doc = ".config file with override values.",
            mandatory = True,
        ),
        "ignored_settings": attr.string_list(
            doc = """\
The `CONFIG_*` symbols `config` may set to no effect. The overrides cannot
change a symbol the source repository has a build setting for
(`settings_labels`), nor one calculated from such a symbol, and a line of
`config` for one is an error unless the symbol is named here: for a whole
`.config` as the Kconfig tools write it, which sets every symbol.
""",
            default = [],
        ),
        "kconfig": attr.label(
            doc = "Label to the kconfig manifest from the source repository (e.g. `@ext_kconfig//:ext_kconfig`).",
            mandatory = True,
        ),
        "name": attr.string(
            doc = "The name of the generated overrides repository.",
            mandatory = True,
        ),
    },
)

def _kconfig_impl(module_ctx):
    # The kernel's parser of each release, for building the parser; fetched
    # only when it is.
    for version in PARSER_VERSIONS:
        kernel_kconfig_repository(
            name = kernel_kconfig_repository_name(version),
            version = version,
        )

    # The parser's builds of this release, a repository each, the same set on
    # every host, and the ones `RULES_KCONFIG_WASM` and `RULES_KCONFIG_TOOL`
    # name; a repository fetches only the one it runs, `bazel fetch --all`
    # every one.
    wasm_module = None
    tools = {}
    for build in parser_builds(module_ctx):
        kconfig_parser_repository(
            name = build.name,
            executable = build.executable,
            integrity = build.location.integrity,
            output = build.output,
            path = build.location.path,
            url = build.location.url,
        )
        label = "@{}//:{}".format(build.name, build.output)
        if build.key == None:
            wasm_module = label
        else:
            tools[label] = build.key

    for module in module_ctx.modules:
        for tag in getattr(module.tags, "repo", []):
            settings_labels = {name: str(label) for name, label in tag.settings_labels.items()}

            # Checked here, so that a version this release has no parser for
            # fails as the extension is evaluated.
            parser_version(tag.kconfig_version, "kconfig.repo `{}`".format(tag.name))

            kconfig_repository(
                name = tag.name,
                apparent_name = tag.name,
                defaults = tag.defaults,
                env = tag.env,
                kconfig = tag.kconfig,
                kconfig_version = tag.kconfig_version,
                settings_labels = settings_labels,
                settings_options = tag.settings_options,
                settings_values = tag.settings_values,
                tools = tools,
                write_invisible = tag.write_invisible,
                wasm_module = wasm_module,
            )

        for tag in getattr(module.tags, "overrides", []):
            kconfig_overrides_repository(
                name = tag.name,
                kconfig = tag.kconfig,
                config = tag.config,
                ignored_settings = tag.ignored_settings,
                tools = tools,
                wasm_module = wasm_module,
            )

    return module_ctx.extension_metadata(reproducible = True)

kconfig = module_extension(
    doc = "Configure kconfig repositories.",
    implementation = _kconfig_impl,
    tag_classes = {
        "overrides": _OVERRIDES,
        "repo": _REPO,
    },
)
