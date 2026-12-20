//! Embeds the Windows resources: app icon (id 32512), application manifest and version info.
//!
//! The `.res` file is written directly (no resource compiler needed) and handed to the MSVC
//! linker, for every target so test binaries also get the manifest (Common Controls v6 exports
//! such as `SetWindowSubclass` fail to resolve without it).

use std::env;
use std::fs;
use std::path::PathBuf;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const RT_MANIFEST: u16 = 24;
const APP_ICON_ID: u16 = 32512;
const LANG_EN_US: u16 = 0x0409;
const IDENTITY_MANIFEST: &str = include_str!("../packaging/identity/AppxManifest.xml");

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity name="Margin" version="1.0.0.0" />
  @PACKAGE_IDENTITY@
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
        processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#;

// Read the fixed, double-quoted attributes of our package manifest so an exe and its
// sparse package cannot be built with different identity strings.
fn manifest_attribute(tag: &str, attribute: &str) -> &'static str {
    let start = IDENTITY_MANIFEST
        .find(&format!("<{tag} "))
        .unwrap_or_else(|| panic!("identity manifest missing {tag}"));
    let (element, _) = IDENTITY_MANIFEST[start..]
        .split_once('>')
        .expect("identity manifest tag end");
    let (_, value) = element
        .split_once(&format!(" {attribute}=\""))
        .unwrap_or_else(|| panic!("identity manifest missing {tag}.{attribute}"));
    value.split_once('"').expect("identity manifest attribute end").0
}

fn application_manifest() -> String {
    let name = manifest_attribute("Identity", "Name");
    let publisher = manifest_attribute("Identity", "Publisher");
    let application_id = manifest_attribute("Application", "Id");
    println!("cargo:rustc-env=MARGIN_IDENTITY_NAME={name}");
    let identity = format!(
        r#"<msix xmlns="urn:schemas-microsoft-com:msix.v1" publisher="{publisher}" packageName="{name}" applicationId="{application_id}" />"#
    );
    MANIFEST.replace("@PACKAGE_IDENTITY@", &identity)
}

fn pad4(b: &mut Vec<u8>) {
    while !b.len().is_multiple_of(4) {
        b.push(0);
    }
}

fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// One `.res` entry with numeric type and name.
fn res_entry(out: &mut Vec<u8>, kind: u16, name: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes()); // header size
    out.extend([0xFF, 0xFF]);
    out.extend(kind.to_le_bytes());
    out.extend([0xFF, 0xFF]);
    out.extend(name.to_le_bytes());
    out.extend(0u32.to_le_bytes()); // data version
    out.extend(0x1030u16.to_le_bytes()); // MOVEABLE | PURE | DISCARDABLE
    out.extend(LANG_EN_US.to_le_bytes());
    out.extend(0u32.to_le_bytes()); // version
    out.extend(0u32.to_le_bytes()); // characteristics
    out.extend(data);
    pad4(out);
}

/// A `VS_VERSIONINFO` style node: header, key, value, children (each 4-byte aligned).
fn ver_node(key: &str, text: bool, value: &[u8], value_len: u16, children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0u8; 6];
    b.extend(utf16z(key));
    pad4(&mut b);
    b.extend(value);
    for c in children {
        pad4(&mut b);
        b.extend(c);
    }
    let len = b.len() as u16;
    b[0..2].copy_from_slice(&len.to_le_bytes());
    b[2..4].copy_from_slice(&value_len.to_le_bytes());
    b[4..6].copy_from_slice(&u16::from(text).to_le_bytes());
    b
}

fn ver_string(key: &str, value: &str) -> Vec<u8> {
    let v = utf16z(value);
    ver_node(key, true, &v, (v.len() / 2) as u16, &[])
}

fn version_info() -> Vec<u8> {
    let part = |k: &str| {
        env::var(k)
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(0)
    };
    let (major, minor, patch) = (
        part("CARGO_PKG_VERSION_MAJOR"),
        part("CARGO_PKG_VERSION_MINOR"),
        part("CARGO_PKG_VERSION_PATCH"),
    );
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let ms = (major << 16) | minor;
    let ls = patch << 16;
    let mut fixed = Vec::new();
    for v in [
        0xFEEF_04BDu32, // signature
        0x0001_0000,    // struct version
        ms,
        ls, // file version
        ms,
        ls,          // product version
        0x3F,        // flags mask
        0,           // flags
        0x0004_0004, // VOS_NT_WINDOWS32
        1,           // VFT_APP
        0,
        0,
        0,
    ] {
        fixed.extend(v.to_le_bytes());
    }
    // Same strings tauri-build wrote, so Task Manager keeps showing "Margin".
    let strings = [
        ("CompanyName", "margin"),
        ("FileDescription", "Margin"),
        ("FileVersion", version.as_str()),
        ("ProductName", "Margin"),
        ("ProductVersion", version.as_str()),
    ]
    .map(|(k, v)| ver_string(k, v));
    let table = ver_node("040904b0", true, &[], 0, &strings);
    let sfi = ver_node("StringFileInfo", true, &[], 0, &[table]);
    let translation: Vec<u8> = [LANG_EN_US, 0x04B0]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let var = ver_node("Translation", false, &translation, 4, &[]);
    let vfi = ver_node("VarFileInfo", true, &[], 0, &[var]);
    ver_node(
        "VS_VERSION_INFO",
        false,
        &fixed,
        fixed.len() as u16,
        &[sfi, vfi],
    )
}

/// Splits an `.ico` file into `RT_ICON` images plus the `RT_GROUP_ICON` directory.
fn icon_entries(out: &mut Vec<u8>, ico: &[u8]) {
    let u16_at = |o: usize| u16::from_le_bytes([ico[o], ico[o + 1]]);
    let u32_at = |o: usize| u32::from_le_bytes([ico[o], ico[o + 1], ico[o + 2], ico[o + 3]]);
    assert!(
        ico.len() >= 6 && u16_at(2) == 1,
        "icon.ico is not an icon file"
    );
    let count = u16_at(4) as usize;
    let mut group = Vec::new();
    group.extend(0u16.to_le_bytes());
    group.extend(1u16.to_le_bytes());
    group.extend((count as u16).to_le_bytes());
    for i in 0..count {
        let e = 6 + i * 16;
        let size = u32_at(e + 8) as usize;
        let offset = u32_at(e + 12) as usize;
        let id = (i + 1) as u16;
        res_entry(out, RT_ICON, id, &ico[offset..offset + size]);
        group.extend(&ico[e..e + 12]); // width, height, colours, reserved, planes, bit count, bytes
        group.extend(id.to_le_bytes());
    }
    res_entry(out, RT_GROUP_ICON, APP_ICON_ID, &group);
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-changed=../packaging/identity/AppxManifest.xml");
    let manifest = application_manifest();
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        println!("cargo:warning=Windows resources are only embedded for MSVC targets");
        return;
    }
    let ico = fs::read("icons/icon.ico").expect("read icons/icon.ico");
    let mut res = vec![0u8; 0];
    // A .res file starts with an empty entry.
    res.extend(0u32.to_le_bytes());
    res.extend(32u32.to_le_bytes());
    res.extend([0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0, 0]);
    res.extend([0u8; 16]);
    icon_entries(&mut res, &ico);
    res_entry(&mut res, RT_MANIFEST, 1, manifest.as_bytes());
    res_entry(&mut res, RT_VERSION, 1, &version_info());

    let path = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("margin.res");
    fs::write(&path, res).expect("write margin.res");
    // The static wallpaper mode never invokes these entry points. Delay loading keeps the
    // renderer and video decoder libraries out of a default process until the user opts in.
    // Static and delay-loaded imports resolve from System32 only (no DLL planting beside the exe).
    println!("cargo:rustc-link-arg=/DEPENDENTLOADFLAG:0x800");
    println!("cargo:rustc-link-lib=delayimp");
    // The unit-test linker discards unused rendering entry points.
    println!("cargo:rustc-link-arg=/IGNORE:4199");
    for library in [
        "d3d11.dll",
        "d3dcompiler_47.dll",
        "dcomp.dll",
        "mfplat.dll",
        "mfreadwrite.dll",
    ] {
        println!("cargo:rustc-link-arg=/DELAYLOAD:{library}");
    }
    println!("cargo:rustc-link-arg={}", path.display());
}
