use std::process::Command;

fn git(arguments: &[&str]) -> Option<String> {
    let output = Command::new("git").args(arguments).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| text.trim().to_owned())
}

fn main() {
    let revision =
        git(&["rev-parse", "--short=12", "HEAD"]).unwrap_or_else(|| "unknown".to_owned());
    let time = git(&["log", "-1", "--format=%ct"]).unwrap_or_else(|| "0".to_owned());
    let changed = git(&["status", "--porcelain", "--untracked-files=no"])
        .is_some_and(|status| !status.is_empty());
    let local = if changed { "+local" } else { "" };
    println!("cargo:rustc-env=REN_REVISION={revision}{local}");
    println!("cargo:rustc-env=REN_REVISION_TIME={time}");
    println!("cargo:rerun-if-changed=build.rs");
    if let Some(directory) = git(&["rev-parse", "--absolute-git-dir"]) {
        for file in ["HEAD", "logs/HEAD", "index"] {
            println!("cargo:rerun-if-changed={directory}/{file}");
        }
    }
}
