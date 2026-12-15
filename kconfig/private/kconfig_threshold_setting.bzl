"""kconfig_threshold_setting"""

load("@bazel_skylib//rules:common_settings.bzl", "BuildSettingInfo")

def _number(ctx, value):
    """The number of an `int` or `hex` build setting, as the Kconfig tools read its text."""
    if type(value) == "int":
        return value
    if type(value) == "string":
        if ctx.attr.hex:
            digits = value.lower().removeprefix("0x")
            if digits and not digits.strip("0123456789abcdef"):
                return int(digits, 16)
        else:
            digits = value.removeprefix("-")
            if digits and not digits.strip("0123456789"):
                number = int(digits.lstrip("0") or "0")
                return -number if value.startswith("-") else number
    fail("{}: the value of {} is no {}: {}".format(
        ctx.label,
        ctx.attr.setting.label,
        "hex" if ctx.attr.hex else "int",
        repr(value),
    ))

def _kconfig_threshold_setting_impl(ctx):
    value = _number(ctx, ctx.attr.setting[BuildSettingInfo].value)
    at_least = value >= int(ctx.attr.at_least)
    return [
        BuildSettingInfo(value = at_least),
        config_common.FeatureFlagInfo(value = "y" if at_least else "n"),
    ]

kconfig_threshold_setting = rule(
    doc = """\
Whether an `int` or `hex` build setting is at least a number, as `y` or `n`
for `config_setting.flag_values`.

A `select()` cannot compare numbers, and a Kconfig tree does
(`GCC_VERSION >= 110000`): a generated repository declares one of these for
every number its tree compares a build setting of `settings_labels` with,
and the symbols that follow the setting select on them.
""",
    implementation = _kconfig_threshold_setting_impl,
    attrs = {
        "at_least": attr.string(
            doc = "The number, in decimal. A string, as an `int` attribute holds 32 bits.",
            mandatory = True,
        ),
        "hex": attr.bool(
            doc = "Whether the symbol is a `hex`: the text of the setting is read in base 16, with or without `0x`. Otherwise in base 10.",
        ),
        "setting": attr.label(
            doc = "The build setting: an int, or the text of a number (`42`, or `0x1F` for a `hex`).",
            providers = [BuildSettingInfo],
            mandatory = True,
        ),
    },
    provides = [BuildSettingInfo],
)
