//! Runs the real `ren` binary with an isolated environment.

use std::{
    error::Error,
    fs,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::Path,
    process::{Command, Output},
};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn ren(home: &Path, arguments: &[&str]) -> TestResult<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_ren"))
        .env_clear()
        .env("HOME", home)
        .args(arguments)
        .output()?)
}

fn text(output: &Output) -> TestResult<String> {
    Ok(String::from_utf8(
        [&output.stdout[..], &output.stderr[..]].concat(),
    )?)
}

fn write_config(home: &Path, contents: &str) -> TestResult {
    let directory = home.join(".config/ren");
    fs::create_dir_all(&directory)?;
    fs::write(directory.join("config.toml"), contents)?;
    Ok(())
}

#[test]
fn version_help_and_usage_errors() -> TestResult {
    let home = tempfile::tempdir()?;
    let version = ren(home.path(), &["--version"])?;
    assert!(version.status.success());
    assert_eq!(text(&version)?.trim(), format!("ren {}", protocol::VERSION));

    let help = ren(home.path(), &["--help"])?;
    assert!(help.status.success());
    assert!(text(&help)?.contains("doctor"));

    for arguments in [&[][..], &["--bogus"], &["memory", "bogus"]] {
        assert_eq!(ren(home.path(), arguments)?.status.code(), Some(2));
    }
    Ok(())
}

#[test]
fn doctor_on_a_clean_install_succeeds_and_creates_nothing() -> TestResult {
    let home = tempfile::tempdir()?;
    let output = ren(home.path(), &["doctor"])?;
    assert!(output.status.success(), "{}", text(&output)?);
    assert!(text(&output)?.contains("created when rend first starts"));
    assert_eq!(fs::read_dir(home.path())?.count(), 0);
    Ok(())
}

#[test]
fn doctor_reports_config_problems_without_printing_secrets() -> TestResult {
    let home = tempfile::tempdir()?;
    write_config(home.path(), "[model]\napi_key = \"sk-leak\"\n")?;
    let output = ren(home.path(), &["doctor"])?;
    assert_eq!(output.status.code(), Some(2));
    assert!(!text(&output)?.contains("sk-leak"));

    write_config(
        home.path(),
        "[model]\nprovider = \"openai-compatible\"\nname = \"m\"\n\
         endpoint = \"http://localhost:1/v1\"\n",
    )?;
    let unused = ren(home.path(), &["doctor"])?;
    assert!(unused.status.success(), "{}", text(&unused)?);
    assert!(text(&unused)?.contains("config.toml is ignored"));
    let listed = ren(home.path(), &["work", "--help"])?;
    assert!(!text(&listed)?.contains("is ignored"));
    Ok(())
}

#[test]
fn doctor_distinguishes_an_unresponsive_daemon() -> TestResult {
    let home = tempfile::tempdir()?;
    let data = home.path().join("data");
    fs::create_dir(&data)?;
    fs::set_permissions(&data, fs::Permissions::from_mode(0o700))?;
    // Accepts connections into the backlog but never answers.
    let _listener = UnixListener::bind(data.join("rend.sock"))?;

    let path = data.to_str().ok_or("non-UTF-8 temp path")?;
    let output = ren(home.path(), &["doctor", "--data-dir", path])?;
    assert_eq!(output.status.code(), Some(4), "{}", text(&output)?);
    Ok(())
}

#[test]
fn a_reader_that_stops_early_does_not_crash_ren() -> Result<(), Box<dyn std::error::Error>> {
    let data = tempfile::tempdir()?;
    let (reader, writer) = std::io::pipe()?;
    drop(reader);
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ren"))
        .arg("doctor")
        .env("REN_DATA_DIR", data.path().join("data"))
        .stdout(writer)
        .output()?;
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(!said.contains("panicked"), "{said}");
    Ok(())
}

#[test]
fn doctor_warns_when_the_disk_type_was_never_tested() -> TestResult {
    let temporary = tempfile::tempdir_in("/dev/shm")?;
    let data = temporary.path().join("not made yet/data");
    let path = data.to_str().ok_or("non-UTF-8 temp path")?;
    let output = ren(temporary.path(), &["doctor", "--data-dir", path])?;
    let said = text(&output)?;
    assert!(output.status.success(), "{said}");
    assert!(
        said.contains("warn  disk            Ren's saved data is on tmpfs"),
        "{said}"
    );
    assert!(said.contains("only tested on ext4 and btrfs"), "{said}");
    Ok(())
}
