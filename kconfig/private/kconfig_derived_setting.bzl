"""kconfig_derived_setting"""

load("@bazel_skylib//rules:common_settings.bzl", "BuildSettingInfo")

KconfigDerivedInfo = provider(
    doc = "A `CONFIG_*` symbol whose value is selected from other settings.",
    fields = {
        "empty": "bool: Whether the configuration writes the symbol without a value (`CONFIG_X=`): an `int` nothing gives one, in a tree of the kernels before 5.x. Its setting is `0`.",
        "written": "bool: Whether the configuration gives the symbol a value. One without is left out of `config.h` and `.config`.",
    },
)

# The value of a symbol the configuration gives none, by Kconfig type.
_EMPTY = {
    "bool": "n",
    "hex": "",
    "int": "0",
    "string": "",
    "tristate": "n",
}

def _kconfig_derived_setting_impl(ctx):
    kconfig_type = ctx.attr.type
    if len(ctx.attr.value) > 1:
        fail("{}: `value` holds at most one value".format(ctx.label))
    written = len(ctx.attr.value) == 1
    text = ctx.attr.value[0] if written else _EMPTY[kconfig_type]
    empty = written and kconfig_type == "int" and text == ""
    if kconfig_type == "bool":
        value = text == "y"
    elif kconfig_type == "int":
        value = 0 if empty else int(text)
    else:
        value = text
    return [
        BuildSettingInfo(value = value),
        KconfigDerivedInfo(empty = empty, written = written),
        config_common.FeatureFlagInfo(value = text),
    ]

kconfig_derived_setting = rule(
    doc = """\
A `CONFIG_*` symbol whose value follows the build settings given for other
symbols (`settings_labels`): a generated repository declares one with a
`select()` over those settings, where a symbol on its own is a flag.
""",
    implementation = _kconfig_derived_setting_impl,
    attrs = {
        "type": attr.string(
            doc = "The Kconfig type of the symbol.",
            mandatory = True,
            values = ["bool", "tristate", "int", "hex", "string"],
        ),
        "value": attr.string_list(
            doc = "The symbol's value as a `.config` writes it, without quotes, in a list; the empty list where the configuration gives the symbol no value.",
        ),
    },
    provides = [BuildSettingInfo, KconfigDerivedInfo],
)
