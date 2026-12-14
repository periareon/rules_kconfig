"""kconfig_config"""

load("@bazel_skylib//rules:common_settings.bzl", "BuildSettingInfo")
load(":kconfig_derived_setting.bzl", "KconfigDerivedInfo")

# What `conf` writes before the symbols, but for the line naming the tree.
# Spelled with `\n`: a checkout with CRLF line endings puts a `\r` in a
# multi-line literal, and the file is LF whatever the checkout.
_HEADER = "#\n# Automatically generated file; DO NOT EDIT.\n#\n"

def _escape(value):
    """A string's text between the quotes, as `conf` writes it."""
    return value.replace("\\", "\\\\").replace('"', '\\"')

def _line(name, value, kconfig_type):
    """The line of a symbol, as `conf` writes it.

    Args:
        name: The `CONFIG_*` name of the setting.
        value: The build setting's value.
        kconfig_type: `bool`, `tristate`, `int`, `hex` or `string`.

    Returns:
        str: The line, without its newline.
    """
    if kconfig_type == "bool":
        return "{}=y".format(name) if value else "# {} is not set".format(name)
    if kconfig_type == "tristate":
        if value in ("y", "m"):
            return "{}={}".format(name, value)
        return "# {} is not set".format(name)
    if kconfig_type == "int":
        return "{}={}".format(name, value)
    if kconfig_type == "hex":
        # As given: the tools write the text a `.config` set, `0x` or not.
        return "{}={}".format(name, value)
    if kconfig_type == "string":
        return '{}="{}"'.format(name, _escape(value))
    fail("Unknown Kconfig type for {}: {}".format(name, kconfig_type))

def _kconfig_config_impl(ctx):
    unset = ctx.attr.unset
    empty = ctx.attr.empty
    lines = []
    for setting in ctx.attr.settings:
        name = setting.label.name
        value = setting[BuildSettingInfo].value
        if type(value) not in ("bool", "int", "string"):
            fail("Unsupported build setting type for {}: {}".format(name, type(value)))

        # As `kconfig_autoconf` has it: `unset` is the generated
        # configuration's view, and a transition or the command line can
        # give such a setting another value, which is then written like
        # any other.
        if name in unset and str(value) == unset[name]:
            continue
        if KconfigDerivedInfo in setting and not setting[KconfigDerivedInfo].written:
            continue
        kconfig_type = ctx.attr.types.get(name)
        if kconfig_type == None:
            fail("{} has no Kconfig type in `types`".format(name))

        # As `unset`: the generated configuration's view, until the setting
        # is given another value.
        if name in empty and str(value) == empty[name]:
            lines.append("{}=".format(name))
            continue
        if KconfigDerivedInfo in setting and setting[KconfigDerivedInfo].empty:
            lines.append("{}=".format(name))
            continue
        lines.append(_line(name, value, kconfig_type))

    output = ctx.actions.declare_file(ctx.attr.out)
    ctx.actions.write(
        output = output,
        content = _HEADER + "".join([line + "\n" for line in lines]),
    )
    return [DefaultInfo(files = depset([output]))]

kconfig_config = rule(
    doc = """\
Writes the `.config` of the configuration being built: every setting's
current value on a line, as the Kconfig tools write it (`CONFIG_X=y`,
`CONFIG_X=m`, `# CONFIG_X is not set`, `CONFIG_X=42`, `CONFIG_X="text"`),
in the menu's order. A generated repository declares it as `:dot_config`.
A setting in `unset`, a symbol the configuration gives no value, is left
out as `config.h` leaves it out, unless its flag was given another value.
One in `empty` is written without a value (`CONFIG_X=`) on the same terms.
""",
    implementation = _kconfig_config_impl,
    attrs = {
        "empty": attr.string_dict(
            doc = "The settings the configuration writes without a value (`CONFIG_X=`), by `CONFIG_*` name, each with the value its setting has nonetheless, as a string (`0`): an `int` nothing gives a value, as the kernels before 5.x write it. Written so while it has that value.",
            default = {},
        ),
        "out": attr.string(
            default = ".config",
            doc = "The name of the file written.",
        ),
        "settings": attr.label_list(
            doc = "The `CONFIG_*` build setting targets to write, in the menu's order.",
            providers = [BuildSettingInfo],
        ),
        "types": attr.string_dict(
            doc = "The Kconfig type of each setting (`bool`, `tristate`, `int`, `hex`, `string`), by `CONFIG_*` name; every setting needs one.",
            default = {},
        ),
        "unset": attr.string_dict(
            doc = "The settings the configuration gives no value, by `CONFIG_*` name, each with the value its setting has nonetheless, as a string (`False`, `0`, `0x0`, the empty string): left out while it has that value.",
            default = {},
        ),
    },
)
