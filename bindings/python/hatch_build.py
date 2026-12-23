"""Puts the generated module and the library into the wheel, and its platform
in the wheel's name."""

import os

from hatchling.builders.hooks.plugin.interface import BuildHookInterface


class PlatformWheel(BuildHookInterface):
    def initialize(self, version, build_data):
        build_data["pure_python"] = False
        build_data["tag"] = "py3-none-" + os.environ["WT_WHEEL_PLATFORM"]
        build_data["artifacts"] += [
            "src/webtransport_native/_ffi.py",
            "src/webtransport_native/*webtransport_uniffi.*",
        ]
