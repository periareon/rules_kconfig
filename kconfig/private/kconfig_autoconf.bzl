"""A rule that bridges Kconfig build settings to CcAutoconfInfo."""

load("@bazel_skylib//rules:common_settings.bzl", "BuildSettingInfo")
load("@rules_cc_autoconf//autoconf:cc_autoconf_info.bzl", "CcAutoconfInfo", "encode_result")
load(":kconfig_derived_setting.bzl", "KconfigDerivedInfo")

def _is_unquoted_value(value):
    """Return True if a string value should be rendered unquoted in C.

    The guess for settings whose Kconfig type is not known.
    """
    if not value:
        return False
    if value.startswith("0x") or value.startswith("0X"):
        return True
    if value.lstrip("-").isdigit():
        return True
    return False

def _define(name, value, kconfig_type):
    """What a setting defines, as the Kconfig tools write `autoconf.h`.

    Args:
        name: The `CONFIG_*` name of the setting.
        value: The build setting's value.
        kconfig_type: `bool`, `tristate`, `int`, `hex` or `string`; None to guess.

    Returns:
        tuple: The define's name, its value and whether it is unquoted, or
            None when the setting defines nothing (`n`).
    """
    if kconfig_type == None:
        # Older generated repositories do not record types.
        if type(value) == "bool":
            return (name, 1, True) if value else None
        if type(value) == "int":
            return (name, value, True)
        if not value or value == "n":
            return None
        if value == "y":
            return (name, 1, True)
        return (name, value, _is_unquoted_value(value))

    if kconfig_type == "bool":
        return (name, 1, True) if value else None
    if kconfig_type == "tristate":
        if value == "y":
            return (name, 1, True)
        if value == "m":
            return (name + "_MODULE", 1, True)
        return None
    if kconfig_type == "int":
        return (name, value, True)
    if kconfig_type == "hex":
        if not value:
            return None
        if not (value.startswith("0x") or value.startswith("0X")):
            value = "0x" + value
        return (name, value, True)
    if kconfig_type == "string":
        # Set to "" is set: the Kconfig tools write `#define CONFIG_X ""`.
        return (name, value, False)
    fail("Unknown Kconfig type for {}: {}".format(name, kconfig_type))

def _kconfig_autoconf_impl(ctx):
    define_results = {}
    unquoted = []

    unset = ctx.attr.unset
    empty = ctx.attr.empty
    for setting in ctx.attr.settings:
        info = setting[BuildSettingInfo]
        name = setting.label.name
        value = info.value
        if type(value) not in ("bool", "int", "string"):
            fail("Unsupported build setting type for {}: {}".format(name, type(value)))

        # `unset` is the generated configuration's view, with the value each
        # setting has nonetheless (the parser's calculation for a symbol
        # without one: `0`, or `0x0`, or a range's bound). A transition or
        # the command line can give the setting another value, and then it
        # defines as any other.
        if name in unset and str(value) == unset[name]:
            continue

        # A symbol that follows other settings knows whether it has a value.
        if KconfigDerivedInfo in setting and not setting[KconfigDerivedInfo].written:
            continue

        is_empty = (name in empty and str(value) == empty[name]) or (
            KconfigDerivedInfo in setting and setting[KconfigDerivedInfo].empty
        )
        define = (name, "", True) if is_empty else _define(name, value, ctx.attr.types.get(name))
        if define == None:
            continue
        define_name, define_value, is_unquoted = define
        if is_unquoted:
            unquoted.append(define_name)

        result_file = ctx.actions.declare_file("{}/{}.result.json".format(ctx.label.name, define_name))
        ctx.actions.write(
            output = result_file,
            content = encode_result(define_value),
        )
        define_results[define_name] = result_file

    return [
        CcAutoconfInfo(
            owner = ctx.label,
            define_results = define_results,
            unquoted_defines = unquoted,
        ),
    ]

kconfig_autoconf = rule(
    doc = """\
Reads Kconfig build setting flag values and produces CcAutoconfInfo for use with autoconf_hdr.

The defines follow the Kconfig tools' `autoconf.h`: `bool` and `tristate` `y`
define `CONFIG_X 1`, `tristate` `m` defines `CONFIG_X_MODULE 1`, `int` and
`hex` are unquoted (hex with its `0x` prefix), `string` is quoted, an empty
one included, and `n` defines nothing. Nor does a setting in `unset`: a
symbol the configuration gives no value, as its dependencies are unmet, which
the tools leave out of `autoconf.h` so that `#ifdef` can tell.
""",
    implementation = _kconfig_autoconf_impl,
    attrs = {
        "empty": attr.string_dict(
            doc = "The settings the configuration writes without a value, by `CONFIG_*` name, each with the value its setting has nonetheless, as a string (`0`): an `int` nothing gives a value, which the Kconfig tools of the kernels before 5.x define as nothing (`#define CONFIG_X`). Defined so while it has that value.",
            default = {},
        ),
        "settings": attr.label_list(
            doc = "The CONFIG_* build setting targets to read.",
            providers = [BuildSettingInfo],
        ),
        "types": attr.string_dict(
            doc = "The Kconfig type of each setting (`bool`, `tristate`, `int`, `hex`, `string`), by `CONFIG_*` name. A setting without one is rendered by the look of its value.",
            default = {},
        ),
        "unset": attr.string_dict(
            doc = "The settings the configuration gives no value, by `CONFIG_*` name, which define nothing: a build setting always has a value, so the generated repository lists the symbols the Kconfig tools would leave out of `autoconf.h` here, each with the value its setting has nonetheless, as a string (`False`, `0`, `0x0`, the empty string). One a transition or the command line gives another value defines it.",
            default = {},
        ),
    },
    provides = [CcAutoconfInfo],
)
