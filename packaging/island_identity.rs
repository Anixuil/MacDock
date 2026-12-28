//! Optional identity package for an externally installed MacDock. This module runs at build time only.
//! Both manifests use the same identity. Nothing here installs, registers, signs or grants permission.
use std::{fs, io, path::Path};

const NAME: &str = "WinDock.DynamicIsland";
const APP: &str = "MacDock";
const ASSETS: [(&str, &[u8]); 3] = [
    ("island-44.png", include_bytes!("assets/island-44.png")),
    ("island-50.png", include_bytes!("assets/island-50.png")),
    ("island-150.png", include_bytes!("assets/island-150.png")),
];

fn invalid(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

fn manifests(base: &str, publisher: &str, version: &str) -> io::Result<(String, String)> {
    if publisher.trim().is_empty()
        || publisher.len() > 8192
        || publisher.chars().any(char::is_control)
        || !publisher.contains('=')
    {
        return Err(invalid(
            "Expected the public subject of the app signing certificate",
        ));
    }
    if version.split('.').count() != 4
        || version
            .split('.')
            .any(|v| v.is_empty() || !v.bytes().all(|c| c.is_ascii_digit()) || v.parse::<u16>().is_err())
    {
        return Err(invalid("Invalid WinDock package version"));
    }
    let publisher = publisher
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;");
    let assembly = base
        .trim_end()
        .strip_suffix("</assembly>")
        .ok_or_else(|| invalid("Missing desktop assembly manifest"))?;
    let desktop = format!(
        r#"{assembly}<msix xmlns="urn:schemas-microsoft-com:msix.v1" publisher="{publisher}" packageName="{NAME}" applicationId="{APP}"/></assembly>"#
    );
    let package = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
    xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
    xmlns:uap3="http://schemas.microsoft.com/appx/manifest/uap/windows10/3"
    xmlns:uap10="http://schemas.microsoft.com/appx/manifest/uap/windows10/10"
    xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
    IgnorableNamespaces="uap uap3 uap10 rescap">
  <Identity Name="{NAME}" Publisher="{publisher}" Version="{version}" ProcessorArchitecture="neutral"/>
  <Properties>
    <DisplayName>WinDock</DisplayName>
    <PublisherDisplayName>WinDock</PublisherDisplayName>
    <Logo>Assets\island-50.png</Logo>
    <uap10:AllowExternalContent>true</uap10:AllowExternalContent>
  </Properties>
  <Resources><Resource Language="en-US"/><Resource Language="zh-CN"/><Resource Language="id-ID"/></Resources>
  <Dependencies>
    <TargetDeviceFamily Name="Windows.Desktop" MinVersion="10.0.22000.0" MaxVersionTested="10.0.26100.0"/>
  </Dependencies>
  <Applications>
    <Application Id="{APP}" Executable="macdock.exe" uap10:TrustLevel="mediumIL" uap10:RuntimeBehavior="win32App">
      <uap:VisualElements AppListEntry="none" DisplayName="WinDock" Description="WinDock" BackgroundColor="transparent"
          Square44x44Logo="Assets\island-44.png" Square150x150Logo="Assets\island-150.png"/>
    </Application>
  </Applications>
  <Capabilities>
    <uap3:Capability Name="userNotificationListener"/>
    <rescap:Capability Name="runFullTrust"/>
    <rescap:Capability Name="unvirtualizedResources"/>
  </Capabilities>
</Package>
"#
    );
    Ok((desktop, package))
}

pub(crate) fn prepare(out: &Path, base: &str, publisher: &str, version: &str) -> io::Result<String> {
    let (desktop, package) = manifests(base, publisher, version)?;
    let root = out.join("island-identity");
    let dir = root.join("Assets");
    fs::create_dir_all(&dir)?;
    for (name, bytes) in ASSETS {
        fs::write(dir.join(name), bytes)?;
    }
    fs::write(root.join("AppxManifest.xml"), package)?;
    fs::write(out.join("macdock-island.manifest"), &desktop)?;
    Ok(desktop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publisher_is_escaped_in_both_manifests_and_never_changes_privileges() {
        let input = r#"<assembly><requestedExecutionLevel level="asInvoker"/></assembly>"#;
        let (desktop, package) = manifests(input, r#"CN=Test & "Tools""#, "49.8.0.0").unwrap();
        for doc in [&desktop, &package] {
            assert!(
                doc.contains("CN=Test &amp; &quot;Tools&quot;") && doc.contains(NAME) && doc.contains(APP)
            );
        }
        assert!(desktop.contains("asInvoker") && !desktop.contains("requireAdministrator"));
        assert_eq!(package.matches("userNotificationListener").count(), 1);
        assert!(!package.contains("broadFileSystemAccess"));
        for bad in ["", "Test", "CN=X\r\ninvalid"] {
            assert!(manifests(input, bad, "1.0.0.0").is_err());
        }
        assert!(manifests(input, "CN=Test", "1.0.0.65536").is_err());
    }

    #[test]
    fn identity_fixture_preserves_the_real_desktop_manifest_when_supplied() {
        let input = std::env::var_os("WINDOCK_TEST_BASE_MANIFEST");
        let out = std::env::var_os("WINDOCK_TEST_IDENTITY_DIR");
        let (Some(input), Some(out)) = (input, out) else {
            return;
        };
        let base = fs::read_to_string(input).unwrap();
        let text = prepare(Path::new(&out), &base, "CN=WinDock Local Fixture", "49.8.0.0").unwrap();
        assert!(text.starts_with(base.trim_end().strip_suffix("</assembly>").unwrap()));
        assert!(text.contains("permonitorv2") && text.contains("SegmentHeap"));
    }
}
