"""DotSlash manifest 获取、校验与解包测试。"""

from __future__ import annotations

import hashlib
import json
import tarfile
import zipfile
from pathlib import Path

import pytest
from scripts.dotslash import fetch_dotslash_executable, load_manifest
from scripts.package_layout import target_spec


def _sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _write_manifest(path: Path, archive: Path, *, member: str, fmt: str) -> None:
    path.write_text(
        "#!/usr/bin/env dotslash\n"
        + json.dumps(
            {
                "name": "tool",
                "platforms": {
                    "macos-aarch64": {
                        "size": archive.stat().st_size,
                        "hash": "sha256",
                        "digest": _sha256(archive),
                        "format": fmt,
                        "path": member,
                        "providers": [{"url": archive.as_uri()}],
                    }
                },
            }
        ),
        encoding="utf-8",
    )


def test_tar_gz_member_is_verified_and_extracted(tmp_path):
    source = tmp_path / "fd"
    source.write_bytes(b"fd-binary")
    archive = tmp_path / "fd.tar.gz"
    with tarfile.open(archive, "w:gz") as tar:
        tar.add(source, arcname="fd-v10.4.2/fd")
    manifest = tmp_path / "fd"
    _write_manifest(manifest, archive, member="fd-v10.4.2/fd", fmt="tar.gz")

    binary = fetch_dotslash_executable(
        target_spec("aarch64-apple-darwin"),
        manifest_path=manifest,
        artifact_label="fd",
        cache_dir=tmp_path / "cache",
        dest_name="fd",
    )

    assert binary is not None
    assert binary.read_bytes() == b"fd-binary"
    assert binary.stat().st_mode & 0o111


def test_zip_member_is_verified_and_extracted(tmp_path):
    archive = tmp_path / "rg.zip"
    with zipfile.ZipFile(archive, "w") as wheel:
        wheel.writestr("ripgrep/rg.exe", b"rg-binary")
    manifest = tmp_path / "rg"
    _write_manifest(manifest, archive, member="ripgrep/rg.exe", fmt="zip")

    binary = fetch_dotslash_executable(
        target_spec("aarch64-apple-darwin"),
        manifest_path=manifest,
        artifact_label="rg",
        cache_dir=tmp_path / "cache",
        dest_name="rg",
    )

    assert binary is not None
    assert binary.read_bytes() == b"rg-binary"


def test_size_mismatch_is_rejected(tmp_path):
    archive = tmp_path / "rg.zip"
    with zipfile.ZipFile(archive, "w") as wheel:
        wheel.writestr("rg", b"rg-binary")
    manifest = tmp_path / "rg"
    _write_manifest(manifest, archive, member="rg", fmt="zip")
    data = json.loads(manifest.read_text(encoding="utf-8").split("\n", 1)[1])
    data["platforms"]["macos-aarch64"]["size"] += 1
    manifest.write_text(json.dumps(data), encoding="utf-8")

    with pytest.raises(RuntimeError, match="has size"):
        fetch_dotslash_executable(
            target_spec("aarch64-apple-darwin"),
            manifest_path=manifest,
            artifact_label="rg",
            cache_dir=tmp_path / "cache",
            dest_name="rg",
        )


def test_sha256_mismatch_is_rejected(tmp_path):
    archive = tmp_path / "rg.zip"
    with zipfile.ZipFile(archive, "w") as wheel:
        wheel.writestr("rg", b"rg-binary")
    manifest = tmp_path / "rg"
    _write_manifest(manifest, archive, member="rg", fmt="zip")
    data = json.loads(manifest.read_text(encoding="utf-8").split("\n", 1)[1])
    data["platforms"]["macos-aarch64"]["digest"] = "0" * 64
    manifest.write_text(json.dumps(data), encoding="utf-8")

    with pytest.raises(RuntimeError, match="sha256"):
        fetch_dotslash_executable(
            target_spec("aarch64-apple-darwin"),
            manifest_path=manifest,
            artifact_label="rg",
            cache_dir=tmp_path / "cache",
            dest_name="rg",
        )


def test_missing_platform_is_rejected(tmp_path):
    manifest = tmp_path / "fd"
    manifest.write_text('{"name":"fd","platforms":{}}', encoding="utf-8")

    with pytest.raises(RuntimeError, match="missing platform"):
        fetch_dotslash_executable(
            target_spec("aarch64-apple-darwin"),
            manifest_path=manifest,
            artifact_label="fd",
            cache_dir=tmp_path / "cache",
            dest_name="fd",
        )


def test_load_manifest_skips_shebang(tmp_path):
    manifest = tmp_path / "rg"
    manifest.write_text('#!/usr/bin/env dotslash\n{"name":"rg"}', encoding="utf-8")
    assert load_manifest(manifest) == {"name": "rg"}
