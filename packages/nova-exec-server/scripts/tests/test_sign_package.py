"""平台签名编排测试；外部签名工具全部使用记录器替代。"""

from __future__ import annotations

import stat
from pathlib import Path

import pytest
from scripts.package_layout import (
    PackageInputs,
    build_package_dir,
    target_spec,
    validate_package_dir,
)
from scripts.sign_package import sign_package


def _binary(path: Path, content: bytes = b"binary") -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(content)
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


def _package(tmp_path: Path, target: str) -> Path:
    spec = target_spec(target)
    inputs = PackageInputs(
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
    package_dir = tmp_path / "package"
    build_package_dir(package_dir, version="0.1.0", target=spec, inputs=inputs)
    return package_dir


def test_windows_signs_and_verifies_every_executable(tmp_path):
    package_dir = _package(tmp_path, "x86_64-pc-windows-msvc")
    commands = []

    def runner(command, check):
        assert check is True
        commands.append(command)

    archive = sign_package(
        package_dir,
        tmp_path / "windows.zip",
        windows_dlib=tmp_path / "Azure.CodeSigning.Dlib.dll",
        windows_metadata=tmp_path / "trusted-signing.json",
        runner=runner,
    )

    assert archive.is_file()
    sign_commands = [command for command in commands if command[1] == "sign"]
    verify_commands = [command for command in commands if command[1] == "verify"]
    assert len(sign_commands) == 5
    assert len(verify_commands) == 5
    assert all("/dmdf" in command for command in sign_commands)
    assert all("/td" in command for command in sign_commands)


def test_macos_signing_refreshes_checksums_then_notarizes_archive(tmp_path):
    package_dir = _package(tmp_path, "aarch64-apple-darwin")
    commands = []

    def runner(command, check):
        assert check is True
        commands.append(command)
        if command[:2] == ["codesign", "--sign"]:
            # 模拟真实签名改变二进制内容，验证摘要是在签名后重算的。
            with Path(command[-1]).open("ab") as executable:
                executable.write(b"signature")

    archive = sign_package(
        package_dir,
        tmp_path / "macos.zip",
        macos_identity="Developer ID Application: Example",
        macos_notary_profile="nova-release",
        runner=runner,
    )

    spec = target_spec("aarch64-apple-darwin")
    validate_package_dir(package_dir, version="0.1.0", target=spec)
    sign_commands = [
        command for command in commands if command[:2] == ["codesign", "--sign"]
    ]
    assert len(sign_commands) == 3
    assert all(
        "--options" in command and "runtime" in command for command in sign_commands
    )
    assert commands[-1][:3] == ["xcrun", "notarytool", "submit"]
    assert commands[-1][3] == str(archive)


def test_linux_archive_is_signed_with_keyless_cosign(tmp_path):
    package_dir = _package(tmp_path, "x86_64-unknown-linux-gnu")
    archive = tmp_path / "linux.tar.gz"
    commands = []

    def runner(command, check):
        assert check is True
        assert archive.is_file()
        commands.append(command)

    sign_package(package_dir, archive, runner=runner)

    assert commands == [
        [
            "cosign",
            "sign-blob",
            "--yes",
            "--bundle",
            f"{archive}.sigstore.json",
            str(archive),
        ]
    ]


def test_missing_platform_credentials_fail_before_external_command(tmp_path):
    package_dir = _package(tmp_path, "x86_64-pc-windows-msvc")
    commands = []
    with pytest.raises(RuntimeError, match="requires --windows-dlib"):
        sign_package(
            package_dir,
            tmp_path / "windows.zip",
            runner=lambda command, check: commands.append(command),
        )
    assert commands == []


def test_existing_archive_is_rejected_before_signing(tmp_path):
    package_dir = _package(tmp_path, "x86_64-unknown-linux-gnu")
    archive = tmp_path / "linux.tar.gz"
    archive.write_bytes(b"keep")
    commands = []
    with pytest.raises(RuntimeError, match="archive already exists"):
        sign_package(
            package_dir,
            archive,
            runner=lambda command, check: commands.append(command),
        )
    assert archive.read_bytes() == b"keep"
    assert commands == []
