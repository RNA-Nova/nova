"""MSIX 清单与 Registered Core 布局的离线契约测试。"""

from __future__ import annotations

import struct
from dataclasses import replace
from pathlib import Path
from xml.etree import ElementTree

import pytest
from scripts.msix_package import (
    CORE_RUNNER_ALIAS,
    REGISTERED_TEST_RUNNER_ALIAS,
    MSIXInputs,
    build_msix_dir,
    msix_version,
    validate_msix_dir,
)


def _binary(path: Path) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b"binary")
    return path


def _inputs(tmp_path: Path) -> MSIXInputs:
    return MSIXInputs(
        entrypoint_bin=_binary(tmp_path / "inputs" / "server.exe"),
        sandbox_service_bin=_binary(tmp_path / "inputs" / "service.exe"),
        command_runner_bin=_binary(tmp_path / "inputs" / "runner.exe"),
        windows_sandbox_setup_bin=_binary(tmp_path / "inputs" / "setup.exe"),
        rg_bin=_binary(tmp_path / "inputs" / "rg.exe"),
        fd_bin=_binary(tmp_path / "inputs" / "fd.exe"),
    )


def test_msix_layout_and_manifest_match_registered_core_contract(tmp_path):
    package_dir = tmp_path / "package"
    build_msix_dir(
        package_dir,
        version="0.1.0",
        publisher="CN=RNA-Nova",
        inputs=_inputs(tmp_path),
    )

    for relative in (
        "app/resources/nova-exec-server.exe",
        "app/resources/nova-windows-sandbox-service.exe",
        "app/resources/nova-command-runner.exe",
        "app/resources/nova-windows-sandbox-setup.exe",
        "app/nova-resources/nova-command-runner.exe",
        "app/nova-resources/nova-windows-sandbox-setup.exe",
        "app/nova-path/rg.exe",
        "app/nova-path/fd.exe",
    ):
        assert (package_dir / relative).is_file()

    root = ElementTree.parse(package_dir / "AppxManifest.xml").getroot()
    ns = {
        "f": "http://schemas.microsoft.com/appx/manifest/foundation/windows10",
        "desktop": "http://schemas.microsoft.com/appx/manifest/desktop/windows10",
        "desktop6": "http://schemas.microsoft.com/appx/manifest/desktop/windows10/6",
        "uap": "http://schemas.microsoft.com/appx/manifest/uap/windows10",
    }
    for application in root.findall("f:Applications/f:Application", ns):
        assert application.find("uap:VisualElements", ns) is not None
    capabilities = root.find("f:Capabilities", ns)
    assert capabilities is not None
    capability_names = {element.attrib["Name"] for element in capabilities}
    assert {"packagedServices", "localSystemServices"} <= capability_names
    identity = root.find("f:Identity", ns)
    assert identity is not None
    assert identity.attrib["Name"] == "Nova.ExecServer"
    assert identity.attrib["Version"] == "0.1.0.0"
    alias = root.find(f".//desktop:ExecutionAlias[@Alias='{CORE_RUNNER_ALIAS}']", ns)
    assert alias is not None
    service_extension = root.find(".//desktop6:Extension", ns)
    assert service_extension is not None
    assert service_extension.attrib["Executable"] == (
        r"app\resources\nova-windows-sandbox-service.exe"
    )
    assert service_extension.attrib["EntryPoint"] == "Windows.FullTrustApplication"
    service = root.find(".//desktop6:Service", ns)
    assert service is not None
    assert service.attrib["Name"] == "NovaSandboxService.Nova.ExecServer"
    assert service.attrib["StartAccount"] == "localSystem"

    for filename, expected in (
        ("Square150x150Logo.png", 150),
        ("Square44x44Logo.png", 44),
    ):
        data = (package_dir / "Assets" / filename).read_bytes()
        assert data[:8] == b"\x89PNG\r\n\x1a\n"
        assert struct.unpack(">II", data[16:24]) == (expected, expected)


@pytest.mark.parametrize(
    ("source", "expected"),
    [
        ("0.1.0", "0.1.0.0"),
        ("1.2.3.4", "1.2.3.4"),
        ("1.2.0-alpha.1", "1.2.0.0"),
        ("1.2.3+local", "1.2.3.0"),
    ],
)
def test_msix_version(source, expected):
    assert msix_version(source) == expected


def test_missing_service_binary_is_rejected(tmp_path):
    package_dir = tmp_path / "package"
    build_msix_dir(
        package_dir,
        version="0.1.0",
        publisher="CN=RNA-Nova",
        inputs=_inputs(tmp_path),
    )
    (package_dir / "app" / "resources" / "nova-windows-sandbox-service.exe").unlink()

    with pytest.raises(RuntimeError, match="nova-windows-sandbox-service.exe"):
        validate_msix_dir(package_dir, version="0.1.0", publisher="CN=RNA-Nova")


def test_registered_test_runner_adds_packaged_test_alias(tmp_path):
    package_dir = tmp_path / "package"
    inputs = replace(
        _inputs(tmp_path),
        registered_test_bin=_binary(tmp_path / "inputs" / "registered-tests.exe"),
    )
    build_msix_dir(
        package_dir,
        version="0.1.0",
        publisher="CN=RNA-Nova MSIX Test",
        inputs=inputs,
    )

    assert (
        package_dir / "app" / "resources" / "nova-registered-core-tests.exe"
    ).is_file()
    root = ElementTree.parse(package_dir / "AppxManifest.xml").getroot()
    ns = {"desktop": "http://schemas.microsoft.com/appx/manifest/desktop/windows10"}
    alias = root.find(
        f".//desktop:ExecutionAlias[@Alias='{REGISTERED_TEST_RUNNER_ALIAS}']", ns
    )
    assert alias is not None
