#!/usr/bin/env python3
"""使用平台正式信任链签名 Exec 节点包，并生成签名归档。"""

from __future__ import annotations

import argparse
import json
import subprocess
from pathlib import Path
from typing import Sequence

from scripts.package_layout import (
    METADATA_FILENAME,
    create_archive,
    packaged_executable_files,
    sha256_file,
    target_spec,
    validate_package_dir,
    write_checksums,
)

DEFAULT_WINDOWS_TIMESTAMP_URL = "http://timestamp.acs.microsoft.com"


def sign_package(
    package_dir: Path,
    archive: Path,
    *,
    windows_dlib: Path | None = None,
    windows_metadata: Path | None = None,
    windows_timestamp_url: str = DEFAULT_WINDOWS_TIMESTAMP_URL,
    macos_identity: str | None = None,
    macos_notary_profile: str | None = None,
    cosign_bundle: Path | None = None,
    signtool: str = "signtool.exe",
    codesign: str = "codesign",
    xcrun: str = "xcrun",
    cosign: str = "cosign",
    runner=subprocess.run,
) -> Path:
    """签名全部执行文件，重算摘要、归档，再完成平台级发布验证。"""
    package_dir = package_dir.resolve()
    archive = archive.resolve()
    if archive.exists():
        raise RuntimeError(f"archive already exists: {archive}")
    if archive == package_dir or package_dir in archive.parents:
        raise RuntimeError("archive must be outside the package directory")

    metadata = json.loads((package_dir / METADATA_FILENAME).read_text(encoding="utf-8"))
    version = metadata["version"]
    target = target_spec(metadata["target"])
    bundle: Path | None = None
    if target.is_linux:
        bundle = (
            cosign_bundle.resolve()
            if cosign_bundle is not None
            else archive.with_name(f"{archive.name}.sigstore.json")
        )
        if bundle.exists():
            raise RuntimeError(f"cosign bundle already exists: {bundle}")
    elif cosign_bundle is not None:
        raise RuntimeError("--cosign-bundle is only valid for a Linux package")
    validate_package_dir(package_dir, version=version, target=target)
    executables = [package_dir / path for path in packaged_executable_files(target)]

    if target.is_windows:
        if windows_dlib is None or windows_metadata is None:
            raise RuntimeError(
                "Windows signing requires --windows-dlib and --windows-metadata"
            )
        if macos_identity is not None or macos_notary_profile is not None:
            raise RuntimeError(
                "macOS signing options are invalid for a Windows package"
            )
        for executable in executables:
            _run(
                runner,
                [
                    signtool,
                    "sign",
                    "/fd",
                    "SHA256",
                    "/td",
                    "SHA256",
                    "/tr",
                    windows_timestamp_url,
                    "/dlib",
                    str(windows_dlib),
                    "/dmdf",
                    str(windows_metadata),
                    str(executable),
                ],
            )
            _run(runner, [signtool, "verify", "/pa", str(executable)])
    elif target.is_linux:
        if (
            windows_dlib is not None
            or windows_metadata is not None
            or macos_identity is not None
            or macos_notary_profile is not None
        ):
            raise RuntimeError("Windows/macOS signing options are invalid for Linux")
    else:
        if macos_identity is None or macos_notary_profile is None:
            raise RuntimeError(
                "macOS signing requires --macos-identity and --macos-notary-profile"
            )
        if windows_dlib is not None or windows_metadata is not None:
            raise RuntimeError(
                "Windows signing options are invalid for a macOS package"
            )
        for executable in executables:
            _run(
                runner,
                [
                    codesign,
                    "--sign",
                    macos_identity,
                    "--options",
                    "runtime",
                    "--timestamp",
                    "--force",
                    str(executable),
                ],
            )
            _run(
                runner,
                [codesign, "--verify", "--strict", "--verbose=2", str(executable)],
            )

    # Authenticode/codesign 会改变二进制内容，摘要必须在签名后重算。
    write_checksums(package_dir)
    validate_package_dir(package_dir, version=version, target=target)
    create_archive(package_dir, archive)

    if target.is_linux:
        assert bundle is not None
        # GitHub Actions 的 OIDC 身份由 cosign 直接消费；不使用自签私钥。
        _run(
            runner,
            [
                cosign,
                "sign-blob",
                "--yes",
                "--bundle",
                str(bundle),
                str(archive),
            ],
        )
        print(f"cosign bundle: {bundle}")
    elif not target.is_windows:
        # zip 不是 stapler 支持的载体；notarytool 的在线票据覆盖整个归档。
        _run(
            runner,
            [
                xcrun,
                "notarytool",
                "submit",
                str(archive),
                "--keychain-profile",
                macos_notary_profile,
                "--wait",
            ],
        )

    print(f"signed archive: {archive}")
    print(f"sha256: {sha256_file(archive)}")
    return archive


def _run(runner, command: Sequence[str]) -> None:
    runner(list(command), check=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package-dir", type=Path, required=True)
    parser.add_argument("--archive", type=Path, required=True)
    parser.add_argument("--windows-dlib", type=Path)
    parser.add_argument("--windows-metadata", type=Path)
    parser.add_argument(
        "--windows-timestamp-url", default=DEFAULT_WINDOWS_TIMESTAMP_URL
    )
    parser.add_argument("--macos-identity")
    parser.add_argument("--macos-notary-profile")
    parser.add_argument("--cosign-bundle", type=Path)
    parser.add_argument("--signtool", default="signtool.exe")
    parser.add_argument("--codesign", default="codesign")
    parser.add_argument("--xcrun", default="xcrun")
    parser.add_argument("--cosign", default="cosign")
    args = parser.parse_args()
    sign_package(
        args.package_dir,
        args.archive,
        windows_dlib=args.windows_dlib,
        windows_metadata=args.windows_metadata,
        windows_timestamp_url=args.windows_timestamp_url,
        macos_identity=args.macos_identity,
        macos_notary_profile=args.macos_notary_profile,
        cosign_bundle=args.cosign_bundle,
        signtool=args.signtool,
        codesign=args.codesign,
        xcrun=args.xcrun,
        cosign=args.cosign,
    )


if __name__ == "__main__":
    main()
