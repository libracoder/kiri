//! Subprocess CLI checks for embedded `kiri hive` and `kiri fleet` commands.
//!
//! Runs on macOS, Windows, and Linux via `CARGO_BIN_EXE_kiri` so Cargo always builds the `kiri`
//! binary first and these assertions never silently skip.

use std::process::Command;

#[test]
fn hive_and_fleet_help_is_readonly_and_exit_codes_are_clean() {
    let bin = env!("CARGO_BIN_EXE_kiri");
    let tmp_home = std::env::temp_dir().join(format!(
        "kiri-hive-fleet-cli-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_home);
    std::fs::create_dir_all(&tmp_home).expect("create tmp home");
    let cfg_path = tmp_home.join("config.toml");
    let cfg_str = cfg_path.display().to_string();

    let login_help: Vec<&str> = vec![
        "fleet",
        "login",
        "https://127.0.0.1:8443",
        "--ca-fp",
        "0000000000000000000000000000000000000000000000000000000000000000",
        "--token",
        "secret-tok",
        "--out",
        &cfg_str,
        "--help",
    ];

    for argv in [
        &["hive", "--help"][..],
        &["hive", "-h"][..],
        &["hives", "--help"][..],
        &["hive", "deploy", "--help"][..],
        &["hive", "rm", "--help"][..],
        &["hive", "secret", "set", "--help"][..],
        &["hive", "login", "--help"][..],
        &["hive", "join-cmd", "--help"][..],
        &["hive", "approve", "--help"][..],
        &["fleet", "--help"][..],
        &["fleet", "-h"][..],
        &login_help[..],
        &["fleet", "install-cmd", "--help"][..],
        &["fleet", "use", "prod", "--help"][..],
        &["fleet", "whoami", "--help"][..],
        &["fleet", "kubeconfig", "--help"][..],
        &["fleet", "kubeconfig", "--socket", "/tmp/nonexistent.sock", "--help"][..],
        &["fleet", "deploy", "--help"][..],
        &["fleet", "k8s", "--help"][..],
        &["fleet", "cluster", "create", "--help"][..],
        &["fleet", "cluster", "ls", "--help"][..],
        &["fleet", "cluster", "destroy", "--help"][..],
        &["fleet", "logout", "--help"][..],
        &["fleet", "hive", "deploy", "--help"][..],
        &["fleet", "hive", "secret"][..],
    ] {
        let out = Command::new(bin)
            .args(argv)
            .env("HOME", &tmp_home)
            .env("USERPROFILE", &tmp_home)
            .env("KIRI_CONFIG", &cfg_path)
            .output()
            .expect("spawn kiri");
        assert!(
            out.status.success(),
            "`kiri {}` exited {:?}, stderr: {}",
            argv.join(" "),
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stderr.is_empty(),
            "`kiri {}` wrote stderr: {}",
            argv.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("kiri hive") || stdout.contains("kiri fleet"),
            "`kiri {}` stdout did not contain expected `kiri hive`/`kiri fleet` usage: {stdout}",
            argv.join(" ")
        );
        assert!(
            !stdout.contains("kirictl"),
            "`kiri {}` leaked `kirictl` in stdout: {stdout}",
            argv.join(" ")
        );
        assert!(
            !cfg_path.exists(),
            "`kiri {}` unexpectedly wrote config file {}",
            argv.join(" "),
            cfg_path.display()
        );
    }

    // Invalid `kiri fleet` subcommand exits 2 with usage on stderr and no duplicate `kiri:` prefix.
    let bad = Command::new(bin)
        .args(["fleet", "definitely-not-a-subcommand"])
        .env("HOME", &tmp_home)
        .env("USERPROFILE", &tmp_home)
        .env("KIRI_CONFIG", &cfg_path)
        .output()
        .expect("spawn kiri");
    assert_eq!(bad.status.code(), Some(2));
    assert!(
        bad.stdout.is_empty(),
        "expected empty stdout on exit 2, got: {}",
        String::from_utf8_lossy(&bad.stdout)
    );
    let bad_stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(bad_stderr.contains("kiri fleet"), "{bad_stderr}");
    assert!(!bad_stderr.contains("kiri: "), "{bad_stderr}");

    // Invalid `kiri hive` subcommand exits 1 and prints a clean error to stderr.
    let bad_hive = Command::new(bin)
        .args(["hive", "definitely-not-a-subcommand"])
        .env("HOME", &tmp_home)
        .env("USERPROFILE", &tmp_home)
        .env("KIRI_CONFIG", &cfg_path)
        .output()
        .expect("spawn kiri");
    assert_eq!(bad_hive.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&bad_hive.stderr).contains("kiri: "),
        "{}",
        String::from_utf8_lossy(&bad_hive.stderr)
    );

    let _ = std::fs::remove_dir_all(&tmp_home);
}
