"""A build setting that reads the Rust toolchain."""

load("@bazel_skylib//rules:common_settings.bzl", "BuildSettingInfo")

def _rustc_is_nightly_impl(ctx):
    toolchain = ctx.toolchains["@rules_rust//rust:toolchain_type"]
    return [BuildSettingInfo(value = toolchain.channel == "nightly")]

rustc_is_nightly = rule(
    doc = "Whether the Rust toolchain of the build is a nightly, for `settings_labels`.",
    implementation = _rustc_is_nightly_impl,
    toolchains = ["@rules_rust//rust:toolchain_type"],
    provides = [BuildSettingInfo],
)
