"""A rule that forwards BuildSettingInfo from another target while preserving its own label name."""

load("@bazel_skylib//rules:common_settings.bzl", "BuildSettingInfo")

def _kconfig_text(ctx, value):
    """The value as a `.config` writes it, for `config_setting.flag_values`."""
    if type(value) == "bool":
        return "y" if value else "n"
    if type(value) == "int":
        return str(value)
    if type(value) == "string":
        return value
    fail("{}: unsupported build setting type of {}: {}".format(
        ctx.label,
        ctx.attr.actual.label,
        type(value),
    ))

def _kconfig_setting_alias_impl(ctx):
    info = ctx.attr.actual[BuildSettingInfo]
    return [
        info,
        config_common.FeatureFlagInfo(value = _kconfig_text(ctx, info.value)),
    ]

kconfig_setting_alias = rule(
    doc = "Forwards BuildSettingInfo from ``actual``, preserving this target's label name for consumers like kconfig_autoconf, and offers the value to ``config_setting.flag_values`` as Kconfig spells it (``y``, ``n``, ``42``, the text of a string).",
    implementation = _kconfig_setting_alias_impl,
    attrs = {
        "actual": attr.label(
            doc = "The target providing BuildSettingInfo.",
            providers = [BuildSettingInfo],
            mandatory = True,
        ),
    },
    provides = [BuildSettingInfo],
)
