#!/usr/bin/env python3
"""使用 Azure Trusted Signing 签名已生成的 MSIX 包。"""

from __future__ import annotations

import argparse
import subprocess
from pathlib import Path
from xml.etree import ElementTree

from scripts.build_msix_package import find_makeappx
from scripts.msix_package import PACKAGE_NAME, validate_msix_dir
from scripts.package_layout import sha256_file
from scripts.sign_package import DEFAULT_WINDOWS_TIMESTAMP_URL

_FOUNDATION = "http://schemas.microsoft.com/appx/manifest/foundation/windows10"


def sign_msix_archive(
    package_dir: Path,
    archive: Path,
    *,
    windows_dlib: Path,
    windows_metadata: Path,
    windows_timestamp_url: str = DEFAULT_WINDOWS_TIMESTAMP_URL,
    makeappx: str | None = None,
    signtool: str = "signtool.exe",
    runner=subprocess.run,
) -> Path:
    """打包 staging 目录，随后签名并验证 MSIX 文件。"""
    package_dir = package_dir.resolve()
    archive = archive.resolve()
    if archive.exists():
        raise RuntimeError(f"archive already exists: {archive}")
    if archive == package_dir or package_dir in archive.parents:
        raise RuntimeError("archive must be outside the package directory")

    root = ElementTree.parse(package_dir / "AppxManifest.xml").getroot()
    identity = root.find(f"{{{_FOUNDATION}}}Identity")
    if identity is None:
        raise RuntimeError("MSIX identity is missing")
    package_name = identity.attrib["Name"]
    publisher = identity.attrib["Publisher"]
    version = identity.attrib["Version"]
    validate_msix_dir(
        package_dir,
        version=version,
        publisher=publisher,
        package_name=package_name,
    )

    _run(
        runner,
        [
            makeappx or find_makeappx(),
            "pack",
            "/d",
            str(package_dir),
            "/p",
            str(archive),
            "/v",
        ],
    )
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
            str(archive),
        ],
    )
    _run(runner, [signtool, "verify", "/pa", str(archive)])
    print(f"signed MSIX: {archive}")
    print(f"sha256: {sha256_file(archive)}")
    return archive


def _run(runner, command: list[str]) -> None:
    runner(command, check=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package-dir", type=Path, required=True)
    parser.add_argument("--archive", type=Path, required=True)
    parser.add_argument("--windows-dlib", type=Path, required=True)
    parser.add_argument("--windows-metadata", type=Path, required=True)
    parser.add_argument(
        "--windows-timestamp-url", default=DEFAULT_WINDOWS_TIMESTAMP_URL
    )
    parser.add_argument("--makeappx")
    parser.add_argument("--signtool", default="signtool.exe")
    args = parser.parse_args()
    sign_msix_archive(
        args.package_dir,
        args.archive,
        windows_dlib=args.windows_dlib,
        windows_metadata=args.windows_metadata,
        windows_timestamp_url=args.windows_timestamp_url,
        makeappx=args.makeappx,
        signtool=args.signtool,
    )


if __name__ == "__main__":
    main()
