"""MSIX 安装包的清单、目录布局与结构校验。"""

from __future__ import annotations

import struct
import zlib
from dataclasses import dataclass
from pathlib import Path
from xml.etree import ElementTree
from xml.sax.saxutils import escape, quoteattr

from scripts.package_layout import copy_executable, prepare_package_dir

PACKAGE_NAME = "Nova.ExecServer"
PACKAGE_FAMILY_NAME = "Nova.ExecServer"
SANDBOX_SERVICE_NAME = f"NovaSandboxService.{PACKAGE_FAMILY_NAME}"
CORE_RUNNER_ALIAS = "nova-core-command-runner.exe"
REGISTERED_TEST_RUNNER_ALIAS = "nova-registered-core-tests.exe"

_NS = {
    "": "http://schemas.microsoft.com/appx/manifest/foundation/windows10",
    "uap": "http://schemas.microsoft.com/appx/manifest/uap/windows10",
    "uap3": "http://schemas.microsoft.com/appx/manifest/uap/windows10/3",
    "desktop": "http://schemas.microsoft.com/appx/manifest/desktop/windows10",
    "desktop6": "http://schemas.microsoft.com/appx/manifest/desktop/windows10/6",
    "rescap": "http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities",
}


@dataclass(frozen=True)
class MSIXInputs:
    entrypoint_bin: Path
    sandbox_service_bin: Path
    command_runner_bin: Path
    windows_sandbox_setup_bin: Path
    rg_bin: Path
    fd_bin: Path
    registered_test_bin: Path | None = None


def msix_version(version: str) -> str:
    """把 Python 版本号转换为 MSIX 要求的四段整数版本。"""
    numeric = version.split("-", 1)[0].split("+", 1)[0]
    parts = numeric.split(".")
    if not 1 <= len(parts) <= 4:
        raise ValueError(f"invalid package version: {version}")
    try:
        numbers = [int(part) for part in parts]
    except ValueError as error:
        raise ValueError(f"invalid package version: {version}") from error
    if any(number < 0 or number > 65535 for number in numbers):
        raise ValueError(f"MSIX version components must be in 0..65535: {version}")
    numbers.extend([0] * (4 - len(numbers)))
    return ".".join(str(number) for number in numbers)


def render_appx_manifest(
    *,
    version: str,
    publisher: str,
    package_name: str = PACKAGE_NAME,
    display_name: str = "Nova Exec Server",
    publisher_display_name: str = "RNA-Nova",
    include_registered_test_runner: bool = False,
) -> str:
    """生成与 Registered Core 代码契约一致的 AppxManifest。"""
    identity_name = escape(package_name)
    display = escape(display_name)
    publisher_display = escape(publisher_display_name)
    service_name = f"NovaSandboxService.{package_name}"
    test_application = ""
    if include_registered_test_runner:
        test_application = rf"""    <Application Id="NovaRegisteredCoreTests" Executable="app\resources\nova-registered-core-tests.exe" EntryPoint="Windows.FullTrustApplication">
      <uap:VisualElements DisplayName="Nova Registered Core Tests"
                          Description="Nova Registered Core 验证工具"
                          Square150x150Logo="Assets\Square150x150Logo.png"
                          Square44x44Logo="Assets\Square44x44Logo.png"
                          BackgroundColor="transparent" />
      <Extensions>
        <uap3:Extension Category="windows.appExecutionAlias">
          <uap3:AppExecutionAlias>
            <desktop:ExecutionAlias Alias="{REGISTERED_TEST_RUNNER_ALIAS}" />
          </uap3:AppExecutionAlias>
        </uap3:Extension>
      </Extensions>
    </Application>
"""
    return rf"""<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="{_NS['']}"
         xmlns:uap="{_NS['uap']}"
         xmlns:uap3="{_NS['uap3']}"
         xmlns:desktop="{_NS['desktop']}"
         xmlns:desktop6="{_NS['desktop6']}"
         xmlns:rescap="{_NS['rescap']}"
         IgnorableNamespaces="uap uap3 desktop desktop6 rescap">
  <Identity Name="{identity_name}" Publisher={quoteattr(publisher)} Version="{msix_version(version)}" />
  <Properties>
    <DisplayName>{display}</DisplayName>
    <PublisherDisplayName>{publisher_display}</PublisherDisplayName>
    <Logo>Assets\Square150x150Logo.png</Logo>
  </Properties>
  <Resources>
    <Resource Language="en-US" />
  </Resources>
  <Dependencies>
    <TargetDeviceFamily Name="Windows.Desktop" MinVersion="10.0.18362.0" MaxVersionTested="10.0.26100.0" />
  </Dependencies>
  <Capabilities>
    <rescap:Capability Name="runFullTrust" />
    <rescap:Capability Name="packagedServices" />
    <rescap:Capability Name="localSystemServices" />
    <rescap:Capability Name="allowElevation" />
    <rescap:Capability Name="unvirtualizedResources" />
    <Capability Name="internetClient" />
    <Capability Name="internetClientServer" />
  </Capabilities>
  <Applications>
    <Application Id="NovaExecServer" Executable="app\resources\nova-exec-server.exe" EntryPoint="Windows.FullTrustApplication">
      <uap:VisualElements DisplayName={quoteattr(display_name)}
                          Description="Nova 通用执行后端"
                          Square150x150Logo="Assets\Square150x150Logo.png"
                          Square44x44Logo="Assets\Square44x44Logo.png"
                          BackgroundColor="transparent" />
    </Application>
    <Application Id="NovaCoreCommandRunner" Executable="app\resources\nova-command-runner.exe" EntryPoint="Windows.FullTrustApplication">
      <uap:VisualElements DisplayName="Nova Core Command Runner"
                          Description="Nova 沙箱命令执行器"
                          Square150x150Logo="Assets\Square150x150Logo.png"
                          Square44x44Logo="Assets\Square44x44Logo.png"
                          BackgroundColor="transparent" />
      <Extensions>
        <uap3:Extension Category="windows.appExecutionAlias">
          <uap3:AppExecutionAlias>
            <desktop:ExecutionAlias Alias="{CORE_RUNNER_ALIAS}" />
          </uap3:AppExecutionAlias>
        </uap3:Extension>
      </Extensions>
    </Application>
{test_application}    <Application Id="NovaSandboxService" Executable="app\resources\nova-windows-sandbox-service.exe" EntryPoint="Windows.FullTrustApplication">
      <uap:VisualElements DisplayName="Nova Sandbox Service"
                          Description="Nova Windows 沙箱服务"
                          Square150x150Logo="Assets\Square150x150Logo.png"
                          Square44x44Logo="Assets\Square44x44Logo.png"
                          BackgroundColor="transparent" />
      <Extensions>
        <desktop6:Extension Category="windows.service" Executable="app\resources\nova-windows-sandbox-service.exe" EntryPoint="Windows.FullTrustApplication">
          <desktop6:Service Name="{service_name}" StartupType="auto" StartAccount="localSystem" />
        </desktop6:Extension>
      </Extensions>
    </Application>
  </Applications>
</Package>
"""


def build_msix_dir(
    package_dir: Path,
    *,
    version: str,
    publisher: str,
    inputs: MSIXInputs,
    package_name: str = PACKAGE_NAME,
) -> None:
    """生成 makeappx 可直接打包的目录，不在此阶段签名。"""
    prepare_package_dir(package_dir)
    app_dir = package_dir / "app"
    resources_dir = app_dir / "resources"
    helper_dir = app_dir / "nova-resources"
    path_dir = app_dir / "nova-path"
    assets_dir = package_dir / "Assets"
    resources_dir.mkdir(parents=True)
    helper_dir.mkdir()
    path_dir.mkdir()
    assets_dir.mkdir()

    copy_executable(inputs.entrypoint_bin, resources_dir / "nova-exec-server.exe", True)
    copy_executable(
        inputs.sandbox_service_bin,
        resources_dir / "nova-windows-sandbox-service.exe",
        True,
    )
    copy_executable(
        inputs.command_runner_bin,
        resources_dir / "nova-command-runner.exe",
        True,
    )
    copy_executable(
        inputs.windows_sandbox_setup_bin,
        resources_dir / "nova-windows-sandbox-setup.exe",
        True,
    )
    # Registered runner 固定读 app/resources；setup helper 的发现逻辑则沿
    # 独立安装布局查找 app/nova-resources，两种运行时契约都必须满足。
    copy_executable(
        inputs.command_runner_bin,
        helper_dir / "nova-command-runner.exe",
        True,
    )
    copy_executable(
        inputs.windows_sandbox_setup_bin,
        helper_dir / "nova-windows-sandbox-setup.exe",
        True,
    )
    copy_executable(inputs.rg_bin, path_dir / "rg.exe", True)
    copy_executable(inputs.fd_bin, path_dir / "fd.exe", True)
    if inputs.registered_test_bin is not None:
        copy_executable(
            inputs.registered_test_bin,
            resources_dir / "nova-registered-core-tests.exe",
            True,
        )

    (assets_dir / "Square150x150Logo.png").write_bytes(_solid_png(150))
    (assets_dir / "Square44x44Logo.png").write_bytes(_solid_png(44))
    (package_dir / "AppxManifest.xml").write_text(
        render_appx_manifest(
            version=version,
            publisher=publisher,
            package_name=package_name,
            include_registered_test_runner=inputs.registered_test_bin is not None,
        ),
        encoding="utf-8",
    )
    validate_msix_dir(
        package_dir,
        version=version,
        publisher=publisher,
        package_name=package_name,
        include_registered_test_runner=inputs.registered_test_bin is not None,
    )


def validate_msix_dir(
    package_dir: Path,
    *,
    version: str,
    publisher: str,
    package_name: str = PACKAGE_NAME,
    include_registered_test_runner: bool = False,
) -> None:
    """在打包前检查 Registered Core 依赖的文件与 XML 契约。"""
    required = [
        "app/resources/nova-exec-server.exe",
        "app/resources/nova-windows-sandbox-service.exe",
        "app/resources/nova-command-runner.exe",
        "app/resources/nova-windows-sandbox-setup.exe",
        "app/nova-resources/nova-command-runner.exe",
        "app/nova-resources/nova-windows-sandbox-setup.exe",
        "app/nova-path/rg.exe",
        "app/nova-path/fd.exe",
        "Assets/Square150x150Logo.png",
        "Assets/Square44x44Logo.png",
    ]
    if include_registered_test_runner:
        required.append("app/resources/nova-registered-core-tests.exe")
    for relative in required:
        if not (package_dir / relative).is_file():
            raise RuntimeError(f"missing MSIX package file: {relative}")

    root = ElementTree.parse(package_dir / "AppxManifest.xml").getroot()
    foundation = _NS[""]
    identity = root.find(f"{{{foundation}}}Identity")
    assert identity is not None
    if identity.attrib != {
        "Name": package_name,
        "Publisher": publisher,
        "Version": msix_version(version),
    }:
        raise RuntimeError("MSIX identity does not match the requested package")

    applications = root.findall(
        f"{{{foundation}}}Applications/{{{foundation}}}Application"
    )
    executables = {app.attrib["Id"]: app.attrib["Executable"] for app in applications}
    expected = {
        "NovaExecServer": r"app\resources\nova-exec-server.exe",
        "NovaCoreCommandRunner": r"app\resources\nova-command-runner.exe",
        "NovaSandboxService": r"app\resources\nova-windows-sandbox-service.exe",
    }
    if include_registered_test_runner:
        expected["NovaRegisteredCoreTests"] = (
            r"app\resources\nova-registered-core-tests.exe"
        )
    if executables != expected:
        raise RuntimeError(
            "MSIX application executables do not match the runtime layout"
        )

    alias = root.find(
        f".//{{{_NS['desktop']}}}ExecutionAlias[@Alias='{CORE_RUNNER_ALIAS}']"
    )
    if alias is None:
        raise RuntimeError("MSIX Core runner execution alias is missing")
    if include_registered_test_runner:
        test_alias = root.find(
            f".//{{{_NS['desktop']}}}ExecutionAlias"
            f"[@Alias='{REGISTERED_TEST_RUNNER_ALIAS}']"
        )
        if test_alias is None:
            raise RuntimeError("MSIX registered test runner alias is missing")
    service = root.find(f".//{{{_NS['desktop6']}}}Service")
    if service is None or service.attrib != {
        "Name": f"NovaSandboxService.{package_name}",
        "StartupType": "auto",
        "StartAccount": "localSystem",
    }:
        raise RuntimeError("MSIX sandbox service declaration is invalid")


def _solid_png(size: int) -> bytes:
    """生成合法、尺寸精确的占位图标；正式发布可替换为品牌资产。"""
    rgb = (36, 99, 176)
    rows = b"".join(b"\x00" + bytes(rgb) * size for _ in range(size))

    def chunk(kind: bytes, data: bytes) -> bytes:
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(rows))
        + chunk(b"IEND", b"")
    )
