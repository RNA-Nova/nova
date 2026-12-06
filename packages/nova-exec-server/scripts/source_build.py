"""受控源码构建：官方未提供某个平台二进制时的 pinned fallback。"""

from __future__ import annotations

import subprocess
from pathlib import Path

from scripts.package_layout import TargetSpec

FD_FIND_VERSION = "10.4.2"


def build_fd_from_source(spec: TargetSpec, cache_dir: Path) -> Path:
    """为 fd 缺失平台构建 pinned fd-find；当前仅用于 x86_64-apple-darwin。"""
    if spec.target != "x86_64-apple-darwin":
        raise RuntimeError(f"fd source build is not supported for {spec.target}")

    install_root = cache_dir / f"fd-find-{FD_FIND_VERSION}-{spec.target}"
    binary = install_root / "bin" / spec.binary_name("fd")
    if binary.is_file():
        return binary

    install_root.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        [
            "cargo",
            "install",
            "fd-find",
            "--version",
            FD_FIND_VERSION,
            "--locked",
            "--target",
            spec.target,
            "--root",
            str(install_root),
        ],
        check=True,
    )
    if not binary.is_file():
        raise RuntimeError(f"fd source build did not produce {binary}")
    return binary
