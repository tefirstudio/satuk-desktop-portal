#![forbid(unsafe_code)]

mod common;

use std::path::Path;
use std::process::Command;

use common::harness::fresh_dir;

fn run_stage(destdir: &Path, backends: &[&str]) -> std::process::Output {
    let repo = env!("CARGO_MANIFEST_DIR");
    let script = Path::new(repo).join("scripts").join("stage.sh");
    let mut command = Command::new("bash");
    command.arg(script).arg(destdir);
    for backend in backends {
        command.arg(backend);
    }
    let output = command.output().expect("run stage.sh");
    assert!(
        output.status.success(),
        "stage.sh failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn read(destdir: &Path, relative: &str) -> String {
    std::fs::read_to_string(destdir.join(relative)).expect(relative)
}

#[test]
fn stage_writes_the_portal_file_and_the_generated_conf() {
    let destdir = fresh_dir("stage");
    run_stage(&destdir, &["kde", "gnome"]);
    let portal = read(
        &destdir,
        "usr/share/xdg-desktop-portal/portals/satuk.portal",
    );
    let repo_portal = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("data/xdg-desktop-portal/portals/satuk.portal"),
    )
    .expect("repo portal file");
    assert_eq!(portal, repo_portal);
    assert!(portal.contains("Name=Satuk\n"));
    assert!(portal.contains("Interfaces=org.freedesktop.impl.portal.Screenshot;\n"));
    assert!(portal.contains("UseIn=Satuk;\n"));
    let conf = read(&destdir, "usr/share/xdg-desktop-portal/satuk-portals.conf");
    assert_eq!(
        conf,
        "[preferred]\ndefault=kde;gnome;\norg.freedesktop.impl.portal.Screenshot=satuk;\n"
    );
    let mode = std::fs::metadata(destdir.join("usr/share/xdg-desktop-portal/portals/satuk.portal"))
        .expect("portal metadata");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(mode.permissions().mode() & 0o777, 0o644);
    let _ = std::fs::remove_dir_all(&destdir);
}

#[test]
fn stage_without_backends_omits_the_default_line() {
    let destdir = fresh_dir("stage-empty");
    run_stage(&destdir, &[]);
    let conf = read(&destdir, "usr/share/xdg-desktop-portal/satuk-portals.conf");
    assert_eq!(
        conf,
        "[preferred]\norg.freedesktop.impl.portal.Screenshot=satuk;\n"
    );
    let _ = std::fs::remove_dir_all(&destdir);
}

#[test]
fn stage_without_a_destdir_fails() {
    let repo = env!("CARGO_MANIFEST_DIR");
    let script = Path::new(repo).join("scripts").join("stage.sh");
    let output = Command::new("bash")
        .arg(script)
        .output()
        .expect("run stage.sh");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("usage: stage.sh DESTDIR"));
}

#[test]
fn stage_keeps_the_repository_tree_untouched() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    let marker = repo.join("usr");
    assert!(!marker.exists(), "stage.sh must never write into the repo");
    let destdir = fresh_dir("stage-untouched");
    run_stage(&destdir, &["kde"]);
    assert!(!marker.exists(), "stage.sh wrote usr/ into the repository");
    let staged_conf = read(&destdir, "usr/share/xdg-desktop-portal/satuk-portals.conf");
    assert!(staged_conf.contains("default=kde;"));
    let _ = std::fs::remove_dir_all(&destdir);
}
