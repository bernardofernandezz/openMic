//! Bundle the app icon and the program's own symbolic icons into a GResource,
//! so they show up even when the program is not installed.

use std::env;
use std::path::PathBuf;
use std::process::Command;

const PREFIX: &str = "/io/github/bernardofernandezz/OpenMic/icons/scalable";

/// (file relative to this crate, path under PREFIX)
const ICONS: [(&str, &str); 2] = [
    (
        "../../assets/icon.svg",
        "apps/io.github.bernardofernandezz.OpenMic.svg",
    ),
    (
        "data/openmic-auto-symbolic.svg",
        "actions/openmic-auto-symbolic.svg",
    ),
];

fn main() {
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<gresources>\n  <gresource prefix=\"{PREFIX}\">\n"
    );
    for (file, alias) in ICONS {
        println!("cargo:rerun-if-changed={file}");
        xml.push_str(&format!("    <file alias=\"{alias}\">{file}</file>\n"));
    }
    xml.push_str("  </gresource>\n</gresources>\n");
    let manifest = out.join("openmic.gresource.xml");
    std::fs::write(&manifest, xml).expect("write the resource list");
    println!("cargo:rerun-if-changed=build.rs");

    let status = Command::new("glib-compile-resources")
        .arg("--sourcedir")
        .arg(&dir)
        .arg("--target")
        .arg(out.join("openmic.gresource"))
        .arg(&manifest)
        .status()
        .expect("glib-compile-resources (from the GLib development tools) must be installed");
    assert!(status.success(), "glib-compile-resources failed");
}
