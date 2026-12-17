"""MSIX 正式签名编排测试；外部工具使用记录器替代。"""

from __future__ import annotations

from pathlib import Path

import pytest
from scripts.msix_package import MSIXInputs, build_msix_dir
from scripts.sign_msix_package import sign_msix_archive


def _binary(path: Path) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b"binary")
    return path


def _package(tmp_path: Path) -> Path:
    package_dir = tmp_path / "package"
    build_msix_dir(
        package_dir,
        version="0.1.0",
        publisher="CN=RNA-Nova MSIX Test",
        inputs=MSIXInputs(
            entrypoint_bin=_binary(tmp_path / "inputs" / "server.exe"),
            sandbox_service_bin=_binary(tmp_path / "inputs" / "service.exe"),
            command_runner_bin=_binary(tmp_path / "inputs" / "runner.exe"),
            windows_sandbox_setup_bin=_binary(tmp_path / "inputs" / "setup.exe"),
            rg_bin=_binary(tmp_path / "inputs" / "rg.exe"),
            fd_bin=_binary(tmp_path / "inputs" / "fd.exe"),
        ),
    )
    return package_dir


def test_msix_is_packed_signed_and_verified_in_order(tmp_path):
    package_dir = _package(tmp_path)
    archive = tmp_path / "node.msix"
    commands = []

    def runner(command, check):
        assert check is True
        commands.append(command)
        if command[0] == "makeappx-test":
            archive.write_bytes(b"msix")

    sign_msix_archive(
        package_dir,
        archive,
        windows_dlib=tmp_path / "Azure.CodeSigning.Dlib.dll",
        windows_metadata=tmp_path / "trusted-signing.json",
        makeappx="makeappx-test",
        signtool="signtool-test",
        runner=runner,
    )

    assert commands[0][0] == "makeappx-test"
    assert commands[1][:2] == ["signtool-test", "sign"]
    assert commands[2] == ["signtool-test", "verify", "/pa", str(archive)]
    assert "/dlib" in commands[1]
    assert "/dmdf" in commands[1]


def test_existing_msix_is_rejected_before_external_command(tmp_path):
    package_dir = _package(tmp_path)
    archive = tmp_path / "node.msix"
    archive.write_bytes(b"keep")
    commands = []
    with pytest.raises(RuntimeError, match="archive already exists"):
        sign_msix_archive(
            package_dir,
            archive,
            windows_dlib=tmp_path / "dlib",
            windows_metadata=tmp_path / "metadata",
            runner=lambda command, check: commands.append(command),
        )
    assert archive.read_bytes() == b"keep"
    assert commands == []
