"""节点安装包布局与归档测试。"""

from __future__ import annotations

import json
import stat
import tarfile
import zipfile
from pathlib import Path

import pytest
from scripts.package_layout import (
    PackageInputs,
    build_package_dir,
    create_archive,
    prepare_package_dir,
    target_spec,
    validate_package_dir,
)


def _binary(path: Path, content: bytes = b"binary") -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(content)
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


def _inputs(tmp_path: Path, spec) -> PackageInputs:
    return PackageInputs(
        entrypoint_bin=_binary(tmp_path / "inputs" / "server"),
        rg_bin=_binary(tmp_path / "inputs" / "rg", b"rg"),
        fd_bin=_binary(tmp_path / "inputs" / "fd", b"fd"),
        bwrap_bin=(
            _binary(tmp_path / "inputs" / "bwrap", b"bwrap") if spec.is_linux else None
        ),
        command_runner_bin=(
            _binary(tmp_path / "inputs" / "runner") if spec.is_windows else None
        ),
        windows_sandbox_setup_bin=(
            _binary(tmp_path / "inputs" / "setup") if spec.is_windows else None
        ),
    )


def test_macos_layout_and_archive_are_deterministic(tmp_path):
    spec = target_spec("aarch64-apple-darwin")
    inputs = _inputs(tmp_path, spec)
    archives = []
    for name in ("one", "two"):
        package_dir = tmp_path / name / "nova-exec-node"
        prepare_package_dir(package_dir)
        build_package_dir(
            package_dir,
            version="0.1.0",
            target=spec,
            inputs=inputs,
            commit="0123456789abcdef0123456789abcdef01234567",
        )
        archives.append(create_archive(package_dir, package_dir.with_suffix(".zip")))

    assert archives[0].read_bytes() == archives[1].read_bytes()
    with zipfile.ZipFile(archives[0]) as archive:
        names = set(archive.namelist())
    assert names == {
        "SHA256SUMS",
        "bin/",
        "bin/nova-exec-server",
        "nova-package.json",
        "nova-path/",
        "nova-path/fd",
        "nova-path/rg",
        "nova-resources/",
    }

    assert "nova-resources/" in names


def test_tar_archive_preserves_empty_resources_dir(tmp_path):
    spec = target_spec("aarch64-apple-darwin")
    package_dir = tmp_path / "package"
    build_package_dir(
        package_dir,
        version="0.1.0",
        target=spec,
        inputs=_inputs(tmp_path, spec),
    )
    archive_path = create_archive(package_dir, tmp_path / "package.tar.gz")

    unpacked = tmp_path / "unpacked-tar"
    with tarfile.open(archive_path, "r:gz") as archive:
        archive.extractall(unpacked)
    validate_package_dir(unpacked, version="0.1.0", target=spec)


def test_windows_layout_uses_exe_suffix_and_helpers(tmp_path):
    spec = target_spec("x86_64-pc-windows-msvc")
    package_dir = tmp_path / "windows"
    prepare_package_dir(package_dir)
    build_package_dir(
        package_dir,
        version="0.1.0",
        target=spec,
        inputs=_inputs(tmp_path, spec),
    )

    assert (package_dir / "bin" / "nova-exec-server.exe").is_file()
    assert (package_dir / "nova-path" / "rg.exe").is_file()
    assert (package_dir / "nova-path" / "fd.exe").is_file()
    assert (package_dir / "nova-resources" / "nova-command-runner.exe").is_file()
    assert (package_dir / "nova-resources" / "nova-windows-sandbox-setup.exe").is_file()
    for filename in (
        "nova-exec-install.ps1",
        "nova-exec-uninstall.ps1",
        "start-nova-exec-agent.ps1",
        "start-nova-exec-agent.vbs",
    ):
        assert (package_dir / "install" / filename).is_file()


def test_windows_archive_roundtrips_with_installer(tmp_path):
    spec = target_spec("x86_64-pc-windows-msvc")
    package_dir = tmp_path / "windows"
    build_package_dir(
        package_dir,
        version="0.1.0",
        target=spec,
        inputs=_inputs(tmp_path, spec),
    )
    archive_path = create_archive(package_dir, tmp_path / "windows.zip")

    unpacked = tmp_path / "unpacked-windows"
    with zipfile.ZipFile(archive_path) as archive:
        archive.extractall(unpacked)
    validate_package_dir(unpacked, version="0.1.0", target=spec)
    assert (unpacked / "install" / "nova-exec-install.ps1").is_file()


def test_linux_requires_bwrap(tmp_path):
    spec = target_spec("x86_64-unknown-linux-gnu")
    inputs = _inputs(tmp_path, spec)
    inputs = PackageInputs(
        entrypoint_bin=inputs.entrypoint_bin,
        rg_bin=inputs.rg_bin,
        fd_bin=inputs.fd_bin,
    )
    with pytest.raises(RuntimeError, match="requires bwrap"):
        build_package_dir(
            tmp_path / "linux",
            version="0.1.0",
            target=spec,
            inputs=inputs,
        )


def test_nonempty_output_is_rejected(tmp_path):
    package_dir = tmp_path / "occupied"
    package_dir.mkdir()
    (package_dir / "keep").write_text("do not delete", encoding="utf-8")
    with pytest.raises(RuntimeError, match="not empty"):
        prepare_package_dir(package_dir)
    assert (package_dir / "keep").read_text(encoding="utf-8") == "do not delete"


def test_checksum_tampering_is_detected(tmp_path):
    spec = target_spec("aarch64-apple-darwin")
    package_dir = tmp_path / "package"
    build_package_dir(
        package_dir,
        version="0.1.0",
        target=spec,
        inputs=_inputs(tmp_path, spec),
    )
    (package_dir / "nova-path" / "rg").write_bytes(b"changed")
    with pytest.raises(RuntimeError, match="checksum mismatch"):
        validate_package_dir(package_dir, version="0.1.0", target=spec)


def test_manifest_contains_layout_and_commit(tmp_path):
    spec = target_spec("aarch64-apple-darwin")
    package_dir = tmp_path / "package"
    commit = "0123456789abcdef0123456789abcdef01234567"
    build_package_dir(
        package_dir,
        version="0.1.0",
        target=spec,
        inputs=_inputs(tmp_path, spec),
        commit=commit,
    )
    metadata = json.loads(
        (package_dir / "nova-package.json").read_text(encoding="utf-8")
    )
    assert metadata == {
        "layoutVersion": 1,
        "version": "0.1.0",
        "target": "aarch64-apple-darwin",
        "entrypoint": "bin/nova-exec-server",
        "resourcesDir": "nova-resources",
        "pathDir": "nova-path",
        "commit": commit,
    }
