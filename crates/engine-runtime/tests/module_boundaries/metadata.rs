//! Read the same offline package inventory for the architecture and docs tests.
use serde::de::DeserializeOwned;
use std::process::Command;

pub(crate) fn read<T: DeserializeOwned>() -> T {
    let output = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "metadata",
            "--no-deps",
            "--format-version=1",
            "--offline",
            "--locked",
        ])
        .output()
        .expect("read workspace dependency graph");
    assert!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("decode cargo metadata")
}
