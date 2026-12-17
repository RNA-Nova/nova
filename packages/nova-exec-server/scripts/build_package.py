#!/usr/bin/env python3
"""构建独立 Exec 节点安装包。"""

from __future__ import annotations

import argparse
import os
import subprocess
import tomllib
from pathlib import Path

from scripts.dotslash import fetch_dotslash_executable
from scripts.package_layout import (
    PackageInputs,
    TargetSpec,
    build_package_dir,
    create_archive,
    default_target,
    prepare_package_dir,
    sha256_file,
    target_spec,
)
from scripts.source_build import build_fd_from_source

WORKSPACE_ROOT = Path(__file__).resolve().parents[1]
DOTSLASH_DIR = Path(__file__).with_name("dotslash")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", default=default_target())
    parser.add_argument("--version")
    parser.add_argument("--commit")
    parser.add_argument("--package-dir", type=Path)
    parser.add_argument("--entrypoint-bin", type=Path)
    parser.add_argument("--rg-bin", type=Path)
    parser.add_argument("--fd-bin", type=Path)
    parser.add_argument("--bwrap-bin", type=Path)
    parser.add_argument("--command-runner-bin", type=Path)
    parser.add_argument("--windows-sandbox-setup-bin", type=Path)
    parser.add_argument("--skip-cargo-build", action="store_true")
    parser.add_argument("--no-archive", action="store_true")
    args = parser.parse_args()

    spec = target_spec(args.target)
    version = args.version or _read_cli_version()
    commit = args.commit or os.environ.get("STABLE_GIT_COMMIT") or _git_commit()
    package_dir = args.package_dir or (
        WORKSPACE_ROOT
        / "target"
        / "packages"
        / f"nova-exec-node-{version}-{spec.target}"
    )
    prepare_package_dir(package_dir)

    if not args.skip_cargo_build:
        packages = ["nova-exec-server-cli"]
        if spec.is_linux:
            packages.append("nova-exec-server-linux-sandbox")
        if spec.is_windows:
            packages.extend(
                [
                    "nova-exec-server-windows-sandbox",
                    "nova-exec-server-windows-sandbox-service",
                ]
            )
        command = ["cargo", "build", "--release", "--target", spec.target]
        for package in packages:
            command.extend(["-p", package])
        subprocess.run(
            command,
            cwd=WORKSPACE_ROOT,
            env={**os.environ, "STABLE_GIT_COMMIT": commit},
            check=True,
        )

    def cargo_binary(stem: str) -> Path:
        return cargo_target_dir() / spec.target / "release" / spec.binary_name(stem)

    cache_dir = WORKSPACE_ROOT / "target" / "dotslash-cache"
    inputs = PackageInputs(
        entrypoint_bin=args.entrypoint_bin or cargo_binary("nova-exec-server"),
        rg_bin=resolve_packaged_binary("rg", spec, args.rg_bin, cache_dir),
        fd_bin=resolve_packaged_binary("fd", spec, args.fd_bin, cache_dir),
        bwrap_bin=(
            (args.bwrap_bin or cargo_binary("nova-linux-sandbox"))
            if spec.is_linux
            else None
        ),
        command_runner_bin=(
            args.command_runner_bin or cargo_binary("nova-command-runner")
            if spec.is_windows
            else None
        ),
        windows_sandbox_setup_bin=(
            args.windows_sandbox_setup_bin or cargo_binary("nova-windows-sandbox-setup")
            if spec.is_windows
            else None
        ),
    )
    build_package_dir(
        package_dir, version=version, target=spec, inputs=inputs, commit=commit
    )

    print(f"package directory: {package_dir}")
    if not args.no_archive:
        # Apple notarytool 不接受 tar.gz；macOS 与 Windows 均发布 zip。
        archive_name = (
            f"{package_dir.name}.tar.gz" if spec.is_linux else f"{package_dir.name}.zip"
        )
        archive_path = create_archive(package_dir, package_dir.parent / archive_name)
        print(f"archive: {archive_path}")
        print(f"sha256: {sha256_file(archive_path)}")


def cargo_target_dir() -> Path:
    """与 Cargo 一致解析 CARGO_TARGET_DIR；相对路径以 workspace 为基准。"""
    configured = os.environ.get("CARGO_TARGET_DIR")
    if configured is None:
        return WORKSPACE_ROOT / "target"
    path = Path(configured)
    return path if path.is_absolute() else WORKSPACE_ROOT / path


def resolve_packaged_binary(
    name: str,
    spec: TargetSpec,
    override: Path | None,
    cache_dir: Path,
) -> Path:
    if override is not None:
        return override.resolve()
    binary = fetch_dotslash_executable(
        spec,
        manifest_path=DOTSLASH_DIR / name,
        artifact_label=name,
        cache_dir=cache_dir / f"{spec.target}-{name}",
        dest_name=spec.binary_name(name),
        missing_ok=True,
    )
    if binary is not None:
        return binary
    if name == "fd" and spec.target == "x86_64-apple-darwin":
        return build_fd_from_source(spec, cache_dir / "source-build")
    raise RuntimeError(f"{name} is required for target {spec.target}")


def _read_cli_version() -> str:
    manifest = tomllib.loads(
        (WORKSPACE_ROOT / "crates" / "exec-server-cli" / "Cargo.toml").read_text(
            encoding="utf-8"
        )
    )
    return manifest["package"]["version"]


def _git_commit() -> str:
    return subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=WORKSPACE_ROOT, text=True
    ).strip()


if __name__ == "__main__":
    main()
