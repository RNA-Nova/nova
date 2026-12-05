"""随包二进制下载缓存、解包与摘要校验测试。"""

from __future__ import annotations

import hashlib
import json
import tarfile
import zipfile
from pathlib import Path

import pytest
from scripts.binary_dependencies import resolve_binary
from scripts.package_layout import target_spec


def _sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def test_wheel_is_verified_and_binary_is_extracted(tmp_path):
    archive = tmp_path / "rg.whl"
    with zipfile.ZipFile(archive, "w") as wheel:
        wheel.writestr("ripgrep/bin/rg", b"rg-binary")
    registry = tmp_path / "registry.json"
    registry.write_text(
        json.dumps(
            {
                "rg": {
                    "platforms": {
                        "aarch64-apple-darwin": {
                            "url": archive.as_uri(),
                            "sha256": _sha256(archive),
                        }
                    }
                }
            }
        ),
        encoding="utf-8",
    )

    binary = resolve_binary(
        "rg",
        target_spec("aarch64-apple-darwin"),
        version="15.1.0",
        registry_path=registry,
        cache_dir=tmp_path / "cache",
        override=None,
    )
    assert binary.read_bytes() == b"rg-binary"
    assert binary.stat().st_mode & 0o111


def test_tarball_is_verified_and_binary_is_extracted(tmp_path):
    source = tmp_path / "fd"
    source.write_bytes(b"fd-binary")
    archive = tmp_path / "fd.tar.gz"
    with tarfile.open(archive, "w:gz") as tar:
        tar.add(source, arcname="fd-v10.4.2/fd")
    registry = tmp_path / "registry.json"
    registry.write_text(
        json.dumps(
            {
                "fd": {
                    "platforms": {
                        "aarch64-apple-darwin": {
                            "url": archive.as_uri(),
                            "sha256": _sha256(archive),
                        }
                    }
                }
            }
        ),
        encoding="utf-8",
    )

    binary = resolve_binary(
        "fd",
        target_spec("aarch64-apple-darwin"),
        version="10.4.2",
        registry_path=registry,
        cache_dir=tmp_path / "cache",
        override=None,
    )
    assert binary.read_bytes() == b"fd-binary"


def test_checksum_mismatch_is_rejected(tmp_path):
    archive = tmp_path / "rg.whl"
    with zipfile.ZipFile(archive, "w") as wheel:
        wheel.writestr("rg", b"rg-binary")
    registry = tmp_path / "registry.json"
    registry.write_text(
        json.dumps(
            {
                "rg": {
                    "platforms": {
                        "aarch64-apple-darwin": {
                            "url": archive.as_uri(),
                            "sha256": "0" * 64,
                        }
                    }
                }
            }
        ),
        encoding="utf-8",
    )
    with pytest.raises(RuntimeError, match="checksum mismatch"):
        resolve_binary(
            "rg",
            target_spec("aarch64-apple-darwin"),
            version="15.1.0",
            registry_path=registry,
            cache_dir=tmp_path / "cache",
            override=None,
        )


def test_override_does_not_read_registry_or_network(tmp_path):
    override = tmp_path / "local-rg"
    override.write_bytes(b"local")
    resolved = resolve_binary(
        "rg",
        target_spec("aarch64-apple-darwin"),
        version="15.1.0",
        registry_path=tmp_path / "does-not-exist.json",
        cache_dir=tmp_path / "cache",
        override=override,
    )
    assert resolved == override.resolve()
