//! The CLI gate must use Cargo's executable, never a same-named installation on PATH.

#[test]
fn both_local_executables_match_the_goldens() {
    let Some(python) = std::env::var_os("TIDETABLE_PYTHON") else {
        eprintln!("skipped: TIDETABLE_PYTHON is not set");
        return;
    };
    let status = std::process::Command::new(python)
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/parity/run.py"
        ))
        .arg("--rust")
        .arg(env!("CARGO_BIN_EXE_tidetable"))
        .status()
        .expect("start the Python parity harness");
    assert!(status.success(), "CLI parity failed: {status}");
}
