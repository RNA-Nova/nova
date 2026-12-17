#!/usr/bin/env python3
"""从 Windows release 二进制生成 MSIX 安装包（签名由 sign_package 等后续步骤负责）。"""

from __future__ import annotations

import argparse
import shutil
import subprocess
from pathlib import Path

from scripts.msix_package import PACKAGE_NAME, MSIXInputs, build_msix_dir


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True)
    parser.add_argument("--publisher", required=True)
    parser.add_argument("--package-name", default=PACKAGE_NAME)
    parser.add_argument("--package-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--entrypoint-bin", type=Path, required=True)
    parser.add_argument("--sandbox-service-bin", type=Path, required=True)
    parser.add_argument("--command-runner-bin", type=Path, required=True)
    parser.add_argument("--windows-sandbox-setup-bin", type=Path, required=True)
    parser.add_argument("--rg-bin", type=Path, required=True)
    parser.add_argument("--fd-bin", type=Path, required=True)
    parser.add_argument("--registered-test-bin", type=Path)
    parser.add_argument("--makeappx")
    parser.add_argument("--no-pack", action="store_true")
    args = parser.parse_args()

    if args.output.exists():
        raise RuntimeError(f"MSIX output already exists: {args.output}")
    inputs = MSIXInputs(
        entrypoint_bin=args.entrypoint_bin,
        sandbox_service_bin=args.sandbox_service_bin,
        command_runner_bin=args.command_runner_bin,
        windows_sandbox_setup_bin=args.windows_sandbox_setup_bin,
        rg_bin=args.rg_bin,
        fd_bin=args.fd_bin,
        registered_test_bin=args.registered_test_bin,
    )
    build_msix_dir(
        args.package_dir,
        version=args.version,
        publisher=args.publisher,
        inputs=inputs,
        package_name=args.package_name,
    )
    print(f"MSIX staging directory: {args.package_dir}")
    if args.no_pack:
        return

    makeappx = args.makeappx or find_makeappx()
    subprocess.run(
        [
            makeappx,
            "pack",
            "/d",
            str(args.package_dir.resolve()),
            "/p",
            str(args.output.resolve()),
            "/v",
        ],
        check=True,
    )
    print(f"MSIX package: {args.output}")


def find_makeappx() -> str:
    """优先使用 PATH，其次选择 Windows SDK 中最新的 x64 makeappx。"""
    discovered = shutil.which("makeappx.exe") or shutil.which("makeappx")
    if discovered:
        return discovered
    candidates = sorted(
        Path("C:/Program Files (x86)/Windows Kits/10/bin").glob("*/x64/makeappx.exe"),
        reverse=True,
    )
    if not candidates:
        raise RuntimeError("makeappx.exe not found; pass --makeappx explicitly")
    return str(candidates[0])


if __name__ == "__main__":
    main()
